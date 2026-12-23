//! The app's JS functions Rust components render with
//! ([`crate::element::Renderer`]): which (prop, key) of which component's host
//! is placed where, the value JS rendered last for each, and the holder
//! view JS rendered it into.
//!
//! A placeholder is a view of a component's view whose element carries a
//! [`RenderPlace`] (`Attrs::render`), registered when the element is
//! applied and forgotten when it changes or goes. After each commit
//! ([`Core::flush_renders`]) the core asks JS to render each (prop, key)
//! placed with a value it did not render yet (`JsEvent::Render`), and
//! tells it when none is placed any more (`JsEvent::Unrender`). JS inserts
//! its holder (`componentRender`) into the component's host; the core
//! places it as the only child of the (prop, key)'s placeholder (the last
//! one placed, when the view places a key twice). Apps that render nothing
//! this way pay nothing: every path starts with a check of an empty map.

use std::{rc::Rc, sync::Arc};

use rustc_hash::FxHashMap;

use super::{Core, Key, NO_KEY};
use crate::{
    NodeId, Op, TextEngine,
    element::{
        JsEvent, RenderValue, SharedString,
        renderer::{RenderAt, RenderPlace},
    },
};

/// The renders of the components' views.
#[derive(Default)]
pub(super) struct Renders {
    /// Placeholders -> what they place.
    places: FxHashMap<NodeId, Rc<RenderPlace>>,
    /// (the component's host, the prop and key as JS names them) -> its
    /// state.
    slots: FxHashMap<(NodeId, Arc<str>), RenderSlot>,
    /// The holders JS made -> their (prop, key), and the host JS inserted
    /// them into (0: none yet).
    holders: FxHashMap<NodeId, (Arc<str>, NodeId)>,
    /// The slots whose places changed since the last flush.
    dirty: Vec<(NodeId, Arc<str>)>,
}

impl Renders {
    /// Whether no placeholder is placed.
    pub(super) fn is_empty(&self) -> bool {
        self.places.is_empty()
    }

    /// Whether view `id` is a placeholder.
    pub(super) fn is_place(&self, id: NodeId) -> bool {
        !self.places.is_empty() && self.places.contains_key(&id)
    }
}

impl Renders {
    /// The component host JS inserted holder `id` into, if `id` is a
    /// holder that was inserted.
    pub(super) fn holder_host(&self, id: NodeId) -> Option<NodeId> {
        if self.holders.is_empty() {
            return None;
        }
        self.holders
            .get(&id)
            .map(|&(_, host)| host)
            .filter(|&h| h != 0)
    }
}

/// A (prop, key) of a component's host.
struct RenderSlot {
    prop: &'static str,
    key: SharedString,
    /// The placeholders placing it, oldest first: the last one shows it.
    places: Vec<NodeId>,
    /// The value and inline mode JS was asked to render last.
    sent: Option<(Rc<dyn RenderValue>, bool)>,
    /// The function given in data it was sent with (its address), if any.
    sent_func: Option<usize>,
    /// JS's holder of what it rendered.
    holder: Option<NodeId>,
    /// The window root the holder was last mounted under (so a cross-window
    /// move via detach + re-insert still runs cross-window reparenting hygiene).
    last_window: Option<NodeId>,
}

impl<M: TextEngine> Core<M> {
    /// Element `id`'s render changed from `old` to `new` (its attributes
    /// were applied).
    pub(super) fn update_render(
        &mut self,
        id: NodeId,
        old: Option<&RenderAt>,
        new: Option<&RenderAt>,
    ) {
        // The same (prop, key) with another value: the holder stays.
        if let (Some(old), Some(new)) = (old, new)
            && old.0.host == new.0.host
            && old.0.prop == new.0.prop
            && old.0.key == new.0.key
        {
            let renders = &mut self.components.renders;
            renders.places.insert(id, new.0.clone());
            renders.dirty.push((new.0.host, new.0.slot()));
            return;
        }
        if old.is_some() {
            self.forget_render_place(id);
        }
        let Some(new) = new else { return };
        let slot = new.0.slot();
        let key = (new.0.host, slot.clone());
        let renders = &mut self.components.renders;
        renders.places.insert(id, new.0.clone());
        let entry = renders
            .slots
            .entry(key.clone())
            .or_insert_with(|| RenderSlot {
                prop: new.0.prop,
                key: new.0.key.clone(),
                places: Vec::new(),
                sent: None,
                sent_func: None,
                holder: None,
                last_window: None,
            });
        entry.places.retain(|&p| p != id);
        entry.places.push(id);
        renders.dirty.push(key);
    }

    /// Placeholder `id` no longer places its render (it changed or went):
    /// the holder leaves it.
    pub(super) fn forget_render_place(&mut self, id: NodeId) {
        let Some(place) = self.components.renders.places.remove(&id) else {
            return;
        };
        let key = (place.host, place.slot());
        let old_window = self.key(id).ok().map(|k| self.key_window(k));
        let mut leaves = None;
        if let Some(slot) = self.components.renders.slots.get(&key)
            && let Some(holder) = slot.holder
        {
            let held_here = self.key(holder).is_ok_and(|k| {
                let p = self.nodes[k as usize].parent;
                p != NO_KEY && self.nodes.get(p as usize).is_some_and(|n| n.id == id)
            });
            if held_here || slot.places.last() == Some(&id) {
                leaves = Some(holder);
            }
        }
        let renders = &mut self.components.renders;
        if let Some(slot) = renders.slots.get_mut(&key) {
            slot.places.retain(|&p| p != id);
            if leaves.is_some() && old_window.is_some() {
                slot.last_window = old_window;
            }
        }
        renders.dirty.push(key);
        if let Some(holder) = leaves {
            self.detach_id(holder);
        }
    }

    /// `componentRender` on a view: JS's holder of a render.
    pub(super) fn set_render_holder(&mut self, id: NodeId, slot: Arc<str>) {
        self.components.renders.holders.insert(id, (slot, 0));
    }

    /// Whether `id` is a render's holder.
    pub(super) fn is_render_holder(&self, id: NodeId) -> bool {
        !self.components.renders.holders.is_empty()
            && self.components.renders.holders.contains_key(&id)
    }

    /// JS inserts holder `holder` into component host `host`: it goes into
    /// its placeholder, replacing the holder rendered before; with none
    /// placed, it waits out of the tree for JS to release it (an
    /// `Unrender` is on its way).
    pub(super) fn insert_render_holder(&mut self, host: NodeId, holder: NodeId) {
        let renders = &mut self.components.renders;
        let Some(entry) = renders.holders.get_mut(&holder) else {
            return;
        };
        entry.1 = host;
        let key = (host, entry.0.clone());
        let place = self
            .components
            .renders
            .slots
            .get(&key)
            .and_then(|slot| slot.places.last().copied());
        let old = match self.components.renders.slots.get_mut(&key) {
            Some(slot) => slot.holder.replace(holder).filter(|&h| h != holder),
            None => None,
        };
        if let Some(old) = old {
            self.detach_id(old);
        }
        match place {
            Some(place) => {
                let win = self.key(place).ok().map(|k| self.key_window(k));
                if let Some(slot) = self.components.renders.slots.get_mut(&key) {
                    slot.last_window = win;
                }
                let _ = self.apply_op(Op::Insert {
                    parent: place,
                    child: holder,
                    before: None,
                });
            }
            None => self.detach_id(holder),
        }
    }

    /// JS removes holder `holder` from its host (or releases it).
    pub(super) fn remove_render_holder(&mut self, holder: NodeId, released: bool) {
        let renders = &mut self.components.renders;
        let entry = if released {
            renders.holders.remove(&holder)
        } else {
            renders.holders.get(&holder).cloned()
        };
        if let Some((slot, host)) = entry
            && let Some(slot) = renders.slots.get_mut(&(host, slot))
            && slot.holder == Some(holder)
        {
            slot.holder = None;
        }
        if !released {
            self.detach_id(holder);
        }
    }

    /// The list cells whose content waits for JS: they (or a cell inside
    /// them) hold the placeholder of a render whose holder has not arrived
    /// yet, into `out`, sorted. Their size is the size of empty
    /// placeholders until it does, so their lists do not measure them.
    pub(super) fn cells_awaiting_renders(&self, out: &mut Vec<Key>) {
        out.clear();
        let renders = &self.components.renders;
        if self.lists.is_empty() || renders.places.is_empty() {
            return;
        }
        for slot in renders.slots.values() {
            if slot.holder.is_some() {
                continue;
            }
            let Some(mut k) = (slot.places.last()).and_then(|&p| self.key(p).ok()) else {
                continue;
            };
            loop {
                let parent = self.nodes[k as usize].parent;
                if parent == NO_KEY {
                    break;
                }
                // A list's children are its cells.
                if self.nodes[parent as usize].list.is_some() {
                    out.push(k);
                }
                k = parent;
            }
        }
        out.sort_unstable();
        out.dedup();
    }

    /// After a commit's views: asks JS to render what is placed with a
    /// value it has not rendered, puts holders in their placeholders, and
    /// tells JS of the renders no longer placed.
    pub(super) fn flush_renders(&mut self) {
        if self.components.renders.dirty.is_empty() {
            return;
        }
        let dirty = std::mem::take(&mut self.components.renders.dirty);
        for key in dirty {
            let Some(slot) = self.components.renders.slots.get(&key) else {
                continue;
            };
            let Some(&place) = slot.places.last() else {
                let renders = &mut self.components.renders;
                let slot = renders.slots.remove(&key).expect("a slot");
                if slot.sent.is_some() {
                    self.events.push(JsEvent::Unrender {
                        host: key.0,
                        prop: slot.prop,
                        key: slot.key,
                    });
                }
                if let Some(holder) = slot.holder {
                    self.detach_id(holder);
                }
                continue;
            };
            let renders = &mut self.components.renders;
            let slot = renders.slots.get_mut(&key).expect("a slot");
            let placed = &renders.places[&place];
            let value = placed.value.clone();
            let inline = placed.inline;
            // A function called for each value (one given in data) that
            // is another one now renders again, though the value is equal.
            let func = placed
                .func
                .as_ref()
                .filter(|_| placed.call)
                .map(|f| Rc::as_ptr(f).cast::<()>() as usize);
            if !slot
                .sent
                .as_ref()
                .is_some_and(|(v, was_inline)| *was_inline == inline && v.same(&*value))
                || slot.sent_func != func
            {
                slot.sent = Some((value.clone(), inline));
                slot.sent_func = func;
                self.events.push(JsEvent::Render {
                    host: key.0,
                    prop: slot.prop,
                    key: slot.key.clone(),
                    value,
                    inline,
                    func: placed.func.clone(),
                    call: placed.call,
                });
            }
            // Its placeholder may be another one now.
            let prev_window = slot.last_window;
            let holder = slot.holder;
            if let Some(holder) = holder {
                let new_window = self.key(place).ok().map(|k| self.key_window(k));
                let was_detached = self
                    .key(holder)
                    .is_ok_and(|k| self.nodes[k as usize].parent == NO_KEY);
                let placed = self.key(holder).is_ok_and(|k| {
                    let parent = self.nodes[k as usize].parent;
                    parent != NO_KEY && self.nodes[parent as usize].id == place
                });
                if let Some(slot) = self.components.renders.slots.get_mut(&key) {
                    slot.last_window = new_window;
                }
                if !placed {
                    let _ = self.apply_op(Op::Insert {
                        parent: place,
                        child: holder,
                        before: None,
                    });
                    // When the holder was previously detached by `forget_render_place`
                    // from another window, `Core::insert` saw `from == NO_KEY`; run
                    // cross-window reparenting hygiene explicitly now.
                    if was_detached
                        && let (Some(old_win), Some(new_win)) = (prev_window, new_window)
                        && old_win != new_win
                        && let Ok(holder_key) = self.key(holder)
                    {
                        self.on_cross_window_move(holder_key, old_win, new_win);
                    }
                }
            }
        }
    }
}

/// What dev tools ask about renders (`core/inspect.rs`).
#[cfg(feature = "inspect")]
impl<M: TextEngine> Core<M> {
    /// The prop and human-readable render key of the render function that
    /// rendered into holder `id`.
    ///
    /// A render slot is formatted as `"{prop}\u{1f}{key}"` (`RenderPlace::slot`).
    /// Components that carry a unique reconciliation prefix alongside a
    /// human-readable label (e.g. `DataTable` cells) may format `key` as
    /// `"{unique}\u{1e}{label}"`, in which case `{label}` is returned as the
    /// render key.
    pub(super) fn dev_render_info(&self, id: NodeId) -> Option<(Arc<str>, Option<Arc<str>>)> {
        let (slot, _) = self.components.renders.holders.get(&id)?;
        // The prop, U+001F, the key (`RenderPlace::slot`).
        let mut parts = slot.splitn(2, '\u{1f}');
        let prop = Arc::from(parts.next()?);
        let raw_key = parts.next().unwrap_or("");
        let label = raw_key
            .rsplit_once('\u{1e}')
            .map_or(raw_key, |(_, label)| label);
        let render_key = (!label.is_empty()).then(|| Arc::from(label));
        Some((prop, render_key))
    }
}

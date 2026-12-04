//! The Rust owners tied to JS owners: where a synchronous call from JS runs
//! its Rust reactive code (`CallCx::with_owner`), and what the Rust
//! components JS makes see the context of.
//!
//! JS and Rust components each have their own reactive graph (JS's in this
//! VM, Rust's in the engine's core). A call under a JS owner (a component's
//! body, an effect, a root) gets a Rust owner of its own, made the first
//! time a call under that JS owner asks for it and disposed when the JS
//! owner goes (a JS cleanup on it). Its context's parent is the nearest
//! tied owner above (found by walking the JS owners up), so what one call
//! provides is seen by the calls under the JS owners below it; a Rust
//! component JS makes is made under the nearest one too.
//!
//! The JS children of a Rust component are made under a JS owner the
//! component's reader marks as their place. Lazy children are made once the
//! component placed them: the calls in them find the owner it placed them
//! under, its context. Eager children are made with the component, before
//! its view: the calls in them see the context around the component, and
//! the Rust components in them are left to the core, which makes their
//! views where the component placed them.

use std::{
    cell::{Cell, RefCell},
    ffi::c_int,
};

use nsh_core::{
    NodeId,
    element::{Owner, RuntimeHandle, create_root, reactive as rust},
};
use rquickjs::qjs;
use rustc_hash::FxHashMap;

use crate::reactive;

type JsContext = qjs::JSContext;
type JsValue = qjs::JSValue;

const UNDEFINED: JsValue = qjs::JS_UNDEFINED;

/// Walks up the JS owners at most this far (a guard: a root made under an
/// owner whose slot was reused could name it).
const MAX_DEPTH: usize = 4096;

/// A JS owner: its node and the node's generation.
type Key = (u32, u32);

/// A tied owner, and the nearest Rust component host whose eager children it
/// was made in (whose view was not made yet when this tie was created): Rust
/// components made directly under this tie are left to the core (since this
/// owner sits outside that component's `children_owner`), while new ties
/// created lazily after that host renders dynamically drop the eager marker
/// once `rust::children_owner(host)` becomes `Some`.
#[derive(Clone, Copy)]
struct Tie {
    owner: Owner,
    eager_host: Option<NodeId>,
}

/// The VM's ties: the core's Rust graph, the tied owners and the JS owners
/// the children of Rust components are made under.
#[derive(Default)]
pub(crate) struct Ties {
    runtime: RefCell<Option<RuntimeHandle>>,
    /// A call ran `with_owner` in this VM: from then on the children of
    /// Rust components mark their place (until then, nothing is tied and
    /// nothing pays for it).
    used: Cell<bool>,
    owners: RefCell<FxHashMap<Key, Tie>>,
    /// The JS owner a Rust component's children are made under, with the
    /// component's host.
    places: RefCell<FxHashMap<Key, NodeId>>,
}

impl Ties {
    /// Frees what is held (the VM goes; the core disposes its graph itself).
    pub(crate) fn free_all(&self) {
        self.owners.borrow_mut().clear();
        self.places.borrow_mut().clear();
        self.runtime.borrow_mut().take();
    }

    fn is_empty(&self) -> bool {
        self.owners.borrow().is_empty() && self.places.borrow().is_empty()
    }

    fn enter(&self) -> Option<nsh_core::element::reactive::Entered> {
        self.runtime
            .borrow()
            .as_ref()
            .and_then(RuntimeHandle::enter_call)
    }
}

fn ties<'a>(cx: *mut JsContext) -> &'a Ties {
    // SAFETY: a projection of the state's field, by shared reference.
    unsafe { &(*crate::state::state(cx)).ties }
}

/// [`ties`], unless the VM's state is gone (a cleanup run at its end).
fn try_ties<'a>(cx: *mut JsContext) -> Option<&'a Ties> {
    let state = crate::state::state(cx);
    // SAFETY: a projection of a live state's field, by shared reference.
    (!state.is_null()).then(|| unsafe { &(*state).ties })
}

/// The core's graph synchronous calls run their Rust reactive code in.
pub(crate) fn set_runtime(cx: *mut JsContext, runtime: Option<RuntimeHandle>) {
    *ties(cx).runtime.borrow_mut() = runtime;
}

/// The key of JS owner `id`.
fn key(cx: *mut JsContext, id: u32) -> Key {
    // SAFETY: a short read of the graph.
    (id, unsafe { reactive::graph(cx) }.generation(id))
}

/// Runs `f` in the core's Rust graph, under the Rust owner tied to the JS
/// owner of what runs now (made if it has none), else under no owner;
/// without a core's graph, as it is.
pub(crate) fn with_owner(cx: *mut JsContext, f: &mut dyn FnMut()) {
    let ties = ties(cx);
    let Some(_entered) = ties.enter() else {
        f();
        return;
    };
    ties.used.set(true);
    let owner = if reactive::has_owner(cx) {
        tied(cx, reactive::current_owner(cx)).owner
    } else {
        Owner::detached()
    };
    owner.run(f);
}

/// The nearest owner at or above JS owner `id` that the Rust code under it
/// sees the context of: a tied owner, or where a Rust component placed the
/// children made under it. Eager children of a Rust component (its place
/// known, its view not made yet) are passed, and the result records that host
/// (`eager_host`); with none found, no owner. In a call's entry.
fn nearest(cx: *mut JsContext, mut id: u32) -> Option<Tie> {
    let ties = ties(cx);
    let mut eager_host: Option<NodeId> = None;
    for _ in 0..MAX_DEPTH {
        // SAFETY: short reads of the graph.
        if !unsafe { reactive::graph(cx) }.is_live_owner(id) {
            break;
        }
        let k = key(cx, id);
        let tie = ties.owners.borrow().get(&k).copied();
        if let Some(tie) = tie.filter(|t| t.owner.is_live()) {
            return Some(Tie {
                owner: tie.owner,
                eager_host: eager_host.or(tie.eager_host),
            });
        }
        let place = ties.places.borrow().get(&k).copied();
        if let Some(host) = place {
            match rust::children_owner(host) {
                Some(owner) => return Some(Tie { owner, eager_host }),
                None => {
                    eager_host.get_or_insert(host);
                }
            }
        }
        // SAFETY: a short read of the graph.
        id = unsafe { reactive::graph(cx) }.parent(id);
    }
    eager_host.map(|host| Tie {
        owner: Owner::detached(),
        eager_host: Some(host),
    })
}

/// The Rust owner tied to JS owner `id` (live), made under the nearest
/// tied owner above it the first time. In a call's entry.
fn tied(cx: *mut JsContext, id: u32) -> Tie {
    let k = key(cx, id);
    let kept = ties(cx).owners.borrow().get(&k).copied();
    if let Some(tie) = kept.filter(|t| t.owner.is_live()) {
        return tie;
    }
    // From `id` itself: it may be where a component's children are made.
    let parent = nearest(cx, id).unwrap_or(Tie {
        owner: Owner::detached(),
        eager_host: None,
    });
    let (owner, ()) = parent.owner.run(|| create_root(|| ()));
    let tie = Tie {
        owner,
        // Re-check `children_owner` dynamically: once an enclosing eager host
        // has rendered its view, a new tie made later (e.g. inside a lazy
        // `renderPanel` callback) is no longer inside an unrendered eager
        // subtree, so components created under it inherit its context normally.
        eager_host: parent
            .eager_host
            .filter(|&host| rust::children_owner(host).is_none()),
    };
    ties(cx).owners.borrow_mut().insert(k, tie);
    // It goes with the JS owner (the one current: `id`).
    add_cleanup(cx, untie, k);
    tie
}

/// The native function a cleanup of [`add_cleanup`] runs.
type CleanupFn = unsafe extern "C" fn(
    *mut JsContext,
    JsValue,
    c_int,
    *mut JsValue,
    c_int,
    *mut JsValue,
) -> JsValue;

/// Adds `f`, with `k` as its data, to the cleanups of the JS owner current.
fn add_cleanup(cx: *mut JsContext, f: CleanupFn, k: Key) {
    let mut data = [
        qjs::JS_NewFloat64(f64::from(k.0)),
        qjs::JS_NewFloat64(f64::from(k.1)),
    ];
    // SAFETY: the function keeps dups of `data` (numbers); the owner takes
    // it.
    let cleanup = unsafe { qjs::JS_NewCFunctionData(cx, Some(f), 0, 0, 2, data.as_mut_ptr()) };
    reactive::add_cleanup(cx, cleanup);
}

/// The key a cleanup of [`add_cleanup`] holds.
///
/// # Safety
///
/// `data` holds two numbers.
unsafe fn cleanup_key(cx: *mut JsContext, data: *mut JsValue) -> Key {
    let (mut id, mut generation) = (0.0, 0.0);
    // SAFETY: as the caller promises.
    unsafe {
        qjs::JS_ToFloat64(cx, &mut id, *data);
        qjs::JS_ToFloat64(cx, &mut generation, *data.add(1));
    }
    (id as u32, generation as u32)
}

/// A JS owner goes: its tied owner goes too.
unsafe extern "C" fn untie(
    cx: *mut JsContext,
    _this: JsValue,
    _argc: c_int,
    _argv: *mut JsValue,
    _magic: c_int,
    data: *mut JsValue,
) -> JsValue {
    // SAFETY: `add_cleanup`'s data.
    let k = unsafe { cleanup_key(cx, data) };
    let Some(ties) = try_ties(cx) else {
        return UNDEFINED;
    };
    let tie = ties.owners.borrow_mut().remove(&k);
    if let (Some(tie), Some(_entered)) = (tie, ties.enter()) {
        tie.owner.dispose();
    }
    UNDEFINED
}

/// The Rust component on `host` is made now, under the JS owner current:
/// its view is made under the nearest tied owner, if there is one (not in
/// the eager children of another Rust component: the core places those).
pub(crate) fn place_component(cx: *mut JsContext, host: NodeId) {
    let ties = ties(cx);
    if ties.is_empty() || !reactive::has_owner(cx) {
        return;
    }
    let Some(_entered) = ties.enter() else {
        return;
    };
    if let Some(tie) = nearest(cx, reactive::current_owner(cx))
        && tie.eager_host.is_none()
        && tie.owner.is_live()
    {
        rust::set_component_owner(host, tie.owner);
    }
}

/// The reader of the JS children of the Rust component on `host` (owned):
/// `reader` (borrowed), run with the JS owner it runs under marked as the
/// place of the component's children. `lazy` children (made once the
/// component placed them) are always marked, whenever the calls that read
/// the place come, as they are what sees the component's context; eager
/// ones only once a call of this VM ran `with_owner` (`None` before), as
/// they only keep the Rust components made in them with the core's
/// placement, so a VM whose calls never use owners pays nothing for its
/// components' eager children.
pub(crate) fn placed_reader(
    cx: *mut JsContext,
    host: NodeId,
    reader: JsValue,
    lazy: bool,
) -> Option<JsValue> {
    if !lazy && !ties(cx).used.get() {
        return None;
    }
    let mut data = [reader, qjs::JS_NewFloat64(f64::from(host))];
    // SAFETY: the function keeps dups of `data` (the borrowed reader, a
    // number).
    Some(unsafe { qjs::JS_NewCFunctionData(cx, Some(read_placed), 0, 0, 2, data.as_mut_ptr()) })
}

/// Reads a component's children ([`placed_reader`]).
unsafe extern "C" fn read_placed(
    cx: *mut JsContext,
    _this: JsValue,
    _argc: c_int,
    _argv: *mut JsValue,
    _magic: c_int,
    data: *mut JsValue,
) -> JsValue {
    // SAFETY: two data values (`placed_reader`).
    let (reader, host) = unsafe { (*data, *data.add(1)) };
    if reactive::has_owner(cx) {
        let mut id = 0.0;
        // SAFETY: a number.
        unsafe { qjs::JS_ToFloat64(cx, &mut id, host) };
        let k = key(cx, reactive::current_owner(cx));
        let fresh = ties(cx)
            .places
            .borrow_mut()
            .insert(k, id as NodeId)
            .is_none();
        if fresh {
            add_cleanup(cx, unplace, k);
        }
    }
    // SAFETY: calls the children's reader.
    unsafe { qjs::JS_Call(cx, reader, UNDEFINED, 0, std::ptr::null_mut()) }
}

/// The JS owner a component's children were made under goes.
unsafe extern "C" fn unplace(
    cx: *mut JsContext,
    _this: JsValue,
    _argc: c_int,
    _argv: *mut JsValue,
    _magic: c_int,
    data: *mut JsValue,
) -> JsValue {
    // SAFETY: `add_cleanup`'s data.
    let k = unsafe { cleanup_key(cx, data) };
    if let Some(ties) = try_ties(cx) {
        ties.places.borrow_mut().remove(&k);
    }
    UNDEFINED
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use nsh_core::{
        ApproxTextEngine, Core, NodeId, Op, Prop, ROOT_ID, Tag,
        element::{
            Children, Component, IntoElement, NoEvent, ParentElement as _, Registry, Scope,
            provide_context, use_context, view,
        },
        geometry::{px, size},
    };

    use super::*;
    use crate::Host;

    #[derive(Clone, Debug, PartialEq, Eq)]
    struct ScopeLabel(&'static str);

    thread_local! {
        static PROBED_SCOPES: RefCell<Vec<(NodeId, Option<ScopeLabel>)>> =
            const { RefCell::new(Vec::new()) };
    }

    struct EagerScope;

    impl Component for EagerScope {
        type Props = ();
        type Event = NoEvent;

        fn view(_: (), _: Scope<NoEvent>) -> impl IntoElement {
            provide_context(ScopeLabel("eager-scope"));
            view().child(Children::default())
        }
    }

    struct ScopeProbe;

    impl Component for ScopeProbe {
        type Props = ();
        type Event = NoEvent;

        fn view(_: (), scope: Scope<NoEvent>) -> impl IntoElement {
            let label = use_context::<ScopeLabel>();
            PROBED_SCOPES.with(|s| s.borrow_mut().push((scope.__host(), label)));
            view()
        }
    }

    #[test]
    fn lazy_render_under_eager_parent_places_components_once_eager_host_renders() {
        PROBED_SCOPES.with(|s| s.borrow_mut().clear());

        let mut core = Core::new(ApproxTextEngine, size(px(800.0), px(600.0)));
        let mut registry = Registry::new();
        registry.register::<EagerScope>();
        registry.register::<ScopeProbe>();
        core.set_components(registry);

        let host = Host::new().unwrap();
        host.set_rust_runtime(Some(core.runtime_handle()));

        let eager_host: NodeId = 10;
        let dock_area_host: NodeId = 20;
        let floating_tab_bar_host: NodeId = 30;
        let resizable_group_host: NodeId = 40;

        // 1. Before `EagerScope` renders (`children_owner(eager_host) == None`):
        //    - JS `Studio` creates a tied owner (`studio`).
        //    - `EagerScope` marks `JS_EagerChildren` in `ties.places`.
        //    - `Workspace` calls `with_owner` synchronously under `JS_EagerChildren`,
        //      capturing `eager_host = Some(10)`.
        //    - Synchronously creating `<DockArea>` (`dock_area_host = 20`) under
        //      `JS_Workspace` skips `set_component_owner` so Core places it under
        //      `EagerScope` (`eager-scope`).
        let mut workspace_js_owner = 0u32;
        host.with_raw_cx(|cx| {
            let (_studio_root, ()) = reactive::with_root_under(cx, 0, || {
                with_owner(cx, &mut || {
                    provide_context(ScopeLabel("studio"));
                });
                let (_eager_children_root, ()) =
                    reactive::with_root_under(cx, reactive::current_owner(cx), || {
                        let k = key(cx, reactive::current_owner(cx));
                        ties(cx).places.borrow_mut().insert(k, eager_host);

                        let (ws_root, ()) =
                            reactive::with_root_under(cx, reactive::current_owner(cx), || {
                                with_owner(cx, &mut || {
                                    // `useViewModel` in Workspace before EagerScope renders.
                                });
                                place_component(cx, dock_area_host);
                            });
                        workspace_js_owner = ws_root;
                    });
            });
        });

        // 2. Mount and commit `EagerScope` with eager child `dock_area_host`.
        for op in [
            Op::Create {
                id: eager_host,
                tag: Tag::View,
            },
            Op::SetProp {
                id: eager_host,
                prop: Prop::Component(std::any::type_name::<EagerScope>().into()),
            },
            Op::Insert {
                parent: ROOT_ID,
                child: eager_host,
                before: None,
            },
            Op::Create {
                id: dock_area_host,
                tag: Tag::View,
            },
            Op::SetProp {
                id: dock_area_host,
                prop: Prop::Component(std::any::type_name::<ScopeProbe>().into()),
            },
            Op::Insert {
                parent: eager_host,
                child: dock_area_host,
                before: None,
            },
        ] {
            core.apply(op).unwrap();
        }
        let _ = core.commit().unwrap();

        // 3. After `EagerScope` has rendered (`children_owner(eager_host)` is `Some`):
        //    - A component created directly under `JS_Workspace` without a new
        //      `with_owner` (e.g. `<DockTabBar>` in `renderFloatingHeader`) STILL
        //      skips `set_component_owner` so it inherits `EagerScope`'s context.
        //    - A lazy `renderPanel` child (`DocumentWorkspace`) under `JS_Workspace`
        //      that calls `with_owner` (`useDocumentScreen()`) dynamically drops the
        //      stale `eager_host` marker and places `<ResizablePanelGroup>` under
        //      `DocumentWorkspace`'s own tied owner (`document-screen`)!
        host.with_raw_cx(|cx| {
            let (_header_root, ()) = reactive::with_root_under(cx, workspace_js_owner, || {
                place_component(cx, floating_tab_bar_host);
            });
            let (_panel_root, ()) = reactive::with_root_under(cx, workspace_js_owner, || {
                with_owner(cx, &mut || {
                    provide_context(ScopeLabel("document-screen"));
                });
                place_component(cx, resizable_group_host);
            });
        });

        for (id, parent) in [
            (floating_tab_bar_host, eager_host),
            (resizable_group_host, eager_host),
        ] {
            for op in [
                Op::Create { id, tag: Tag::View },
                Op::SetProp {
                    id,
                    prop: Prop::Component(std::any::type_name::<ScopeProbe>().into()),
                },
                Op::Insert {
                    parent,
                    child: id,
                    before: None,
                },
            ] {
                core.apply(op).unwrap();
            }
        }
        let _ = core.commit().unwrap();

        let mut probed = PROBED_SCOPES.with(|s| s.borrow().clone());
        probed.sort_by_key(|(id, _)| *id);
        assert_eq!(
            probed,
            vec![
                (dock_area_host, Some(ScopeLabel("eager-scope"))),
                (floating_tab_bar_host, Some(ScopeLabel("eager-scope"))),
                (resizable_group_host, Some(ScopeLabel("document-screen"))),
            ]
        );
    }
}

//! The keyboard focus on views that are not text fields: `focus()` moves
//! it to a stop ([`nsh_core::ViewProps::focus_stop`]), as on macOS, Linux
//! and the web. A focused stop reports `FOCUSED`, `onFocus` and `onBlur`;
//! its keys reach the app's keymap (bound while it has the focus) as with
//! no field focused, but for Return and Space, which only the focus' own
//! bindings take (`Keymap::find_at`); else they press it. A stop the newest
//! modal covers (the app left the focus there) is never pressed, and its
//! own bindings give way to the others (`Keymap::find_with`).
//!
//! The focus leaves the stop when a field takes it, on `blur()`, when the
//! pointer goes down outside the stop, or when the stop goes away.

use std::{cell::RefCell, rc::Rc};

use nsh_core::{EventKind, EventPayload, PointerEvents, ViewKind, tailwind::state};
use rustc_hash::FxHashMap;

use crate::{input::KeyEvent, surface::Surface, view::NshView};

thread_local! {
    /// The focused stop of each surface, by surface key.
    static FOCUSED: RefCell<FxHashMap<u64, NshView>> = RefCell::default();
}

/// Whether `view` can take the focus: it is a stop, attached and shown.
fn is_stop(view: &NshView) -> bool {
    {
        let s = view.state();
        if s.kind == ViewKind::Input || !s.props.focus_stop(s.events.contains(EventKind::Press)) {
            return false;
        }
    }
    let mut at = Some(view.clone());
    while let Some(v) = at {
        {
            let s = v.state();
            if s.style.hidden || s.concealed || s.props.pointer_events == PointerEvents::None {
                return false;
            }
        }
        at = v.parent_view();
        if at.is_none() && !v.attached() {
            return false;
        }
    }
    true
}

/// The stop that has the keyboard focus on `surface`.
pub(crate) fn focused(surface: &Surface) -> Option<NshView> {
    FOCUSED.with_borrow(|f| f.get(&surface.key()).cloned())
}

/// Whether the keyboard focus is on a stop the newest modal covers: a
/// focus the app left there (a popup closing gave it back to its trigger
/// as a dialog opened). That stop's own bindings take no keys
/// ([`nsh_core::keymap::KeyFocus::covered`]).
pub(crate) fn covered(surface: &Surface) -> bool {
    focused(surface).is_some_and(|view| !crate::navigation::in_focus_scope(surface, &view))
}

/// `focus()` on a view that is not an input: it takes the keyboard focus
/// if it is a stop (a field that had it lets go).
pub(crate) fn focus(surface: &Rc<Surface>, view: &NshView) {
    if !is_stop(view) || focused(surface).as_ref() == Some(view) {
        return;
    }
    crate::text_input::blur_all(surface);
    clear(surface);
    FOCUSED.with_borrow_mut(|f| f.insert(surface.key(), view.clone()));
    surface.window_focus_requested.set(true);
    crate::input::set_state(surface, view, state::FOCUSED, true);
    surface.event(view.id(), EventKind::Focus, EventPayload::None);
    crate::scroll::reveal(surface, view);
    view.changed();
    surface.invalidate();
}

/// `blur()` on a view that is not an input: true when it had the focus.
pub(crate) fn blur(surface: &Surface, view: &NshView) -> bool {
    if focused(surface).as_ref() != Some(view) {
        return false;
    }
    clear(surface);
    true
}

/// The focused stop, if any, lets go of the focus.
pub(crate) fn clear(surface: &Surface) {
    let Some(old) = FOCUSED.with_borrow_mut(|f| f.remove(&surface.key())) else {
        return;
    };
    crate::input::set_state(surface, &old, state::FOCUSED, false);
    surface.event(old.id(), EventKind::Blur, EventPayload::None);
    old.changed();
    surface.invalidate();
}

/// The pointer went down on `hit`: a focused stop it is not inside of lets
/// go of the focus.
pub(crate) fn pointer_down(surface: &Surface, hit: &NshView) {
    let Some(stop) = focused(surface) else {
        return;
    };
    let mut at = Some(hit.clone());
    while let Some(v) = at {
        if v == stop {
            return;
        }
        at = v.parent_view();
    }
    clear(surface);
}

/// A view was removed: if it holds the focused stop, the focus goes, at
/// once (a removal animation or a departing screen keeps it attached a
/// while, when Return and Space must not press it).
pub(crate) fn detached(surface: &Surface, view: &NshView) {
    let Some(stop) = focused(surface) else {
        return;
    };
    let mut at = Some(stop.clone());
    while let Some(v) = at {
        if v == *view {
            // Gone: no `onBlur` to a view that no longer exists. Its state
            // is cleared all the same: a kept node may be inserted again.
            FOCUSED.with_borrow_mut(|f| f.remove(&surface.key()));
            crate::input::set_state(surface, &stop, state::FOCUSED, false);
            return;
        }
        at = v.parent_view();
    }
}

/// Whether the focused stop is a control that Return and Space press (it
/// takes presses): the app's bindings of those keys then give way to it,
/// but for the focus' own (`Keymap::find_at`).
pub(crate) fn on_control(surface: &Surface) -> bool {
    control(surface).is_some()
}

/// The press sequence a keyboard activation emits, for whichever of them the
/// focused control listens to.
const PRESS: [EventKind; 3] = [EventKind::PressDown, EventKind::PressUp, EventKind::Press];

/// Whether `view`'s box intersects its input window (an off-screen focused
/// control is neither pressed by Return/Space nor keeps them from shortcuts).
fn in_window(surface: &Surface, view: &NshView) -> bool {
    let bounds = surface.input_root().state().frame.size;
    let (mut rw, mut rh) = (bounds.width.0, bounds.height.0);
    if rw <= 0.0 || rh <= 0.0 {
        (rw, rh) = surface.size();
    }
    if rw <= 0.0 || rh <= 0.0 {
        return true;
    }
    let size = view.state().frame.size;
    let (w, h) = (size.width.0, size.height.0);
    if w <= 0.0 || h <= 0.0 {
        return false;
    }
    let Some(m) = view.to_root() else {
        return false;
    };
    let mut min_x = f32::INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut max_y = f32::NEG_INFINITY;
    for (x, y) in [(0.0, 0.0), (w, 0.0), (0.0, h), (w, h)] {
        let Some((px, py)) = m.map(x, y) else {
            return false;
        };
        min_x = min_x.min(px);
        min_y = min_y.min(py);
        max_x = max_x.max(px);
        max_y = max_y.max(py);
    }
    max_x > 0.0 && max_y > 0.0 && min_x < rw && min_y < rh
}

/// The focused stop if Return and Space press it: it takes presses, is not
/// disabled, shows in its window and is in the newest modal over its window,
/// while no text field is edited. One the modal covers or outside its window
/// is not pressed, and the app's bindings (the dialog's Return) keep those
/// keys, as on macOS.
fn control(surface: &Surface) -> Option<NshView> {
    if crate::text_input::focused(surface).is_some() {
        return None;
    }
    focused(surface).filter(|view| {
        let takes_presses = {
            let state = view.state();
            state.events.contains(EventKind::Press) && !state.props.accessibility.state.disabled
        };
        takes_presses
            && crate::navigation::in_focus_scope(surface, view)
            && in_window(surface, view)
    })
}

/// Return or Space press the focused stop when it takes presses
/// ([`nsh_core::input::presses_focused_control`]), once the bindings of
/// the focus passed on them: a binding of Return elsewhere does not act
/// instead of the control the focus was moved to. Auto-repeats are consumed
/// without pressing again. True when handled.
pub(crate) fn key(surface: &Surface, event: &KeyEvent) -> bool {
    use nsh_core::keymap::{Key, Modifiers};

    use crate::keys::{VK_RETURN, VK_SPACE};
    let key = match event.vk {
        VK_RETURN => Key::Enter,
        VK_SPACE => Key::Char(' '),
        _ => return false,
    };
    let m = &event.modifiers;
    let held = Modifiers {
        ctrl: m.ctrl,
        alt: m.alt,
        shift: m.shift,
        cmd: m.meta,
        alt_graph: false,
    };
    if !event.down || !nsh_core::input::presses_focused_control(key, held) {
        return false;
    }
    let Some(view) = control(surface) else {
        return false;
    };
    if event.repeat {
        return true;
    }
    let events = view.state().events;
    for kind in PRESS {
        if events.contains(kind) {
            surface.event(view.id(), kind, EventPayload::None);
        }
    }
    true
}

/// The surface is gone.
pub(crate) fn forget(surface: &Surface) {
    FOCUSED.with_borrow_mut(|f| f.remove(&surface.key()));
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use nsh_core::{
        Bounds, EventKind, EventMask, NodeId, Points, ViewKind,
        geometry::{point, size},
        keymap::{KeyBinding, Keymap, Keystroke, When},
        platform::Environment,
    };

    use super::*;
    use crate::{
        input::{KeyEvent, Modifiers},
        keys::{VK_RETURN, VK_SPACE},
    };

    fn surface_with_button() -> (Rc<Surface>, NshView) {
        let surface = Surface::new(Environment::default());
        surface.root.state_mut().frame = Bounds::new(
            point(Points(0.0), Points(0.0)),
            size(Points(400.0), Points(300.0)),
        );
        let button = NshView::new(2, ViewKind::View);
        {
            let mut s = button.state_mut();
            s.frame = Bounds::new(
                point(Points(10.0), Points(10.0)),
                size(Points(80.0), Points(30.0)),
            );
            let mut mask = EventMask::default();
            mask.set(EventKind::PressDown, true);
            mask.set(EventKind::PressUp, true);
            mask.set(EventKind::Press, true);
            s.events = mask;
        }
        button.insert_before(&surface.root, None);
        (surface, button)
    }

    fn key_event(vk: u16, repeat: bool) -> KeyEvent {
        KeyEvent {
            vk,
            down: true,
            repeat,
            modifiers: Modifiers::default(),
        }
    }

    fn kinds(events: Vec<(NodeId, EventKind, EventPayload)>) -> Vec<(NodeId, EventKind)> {
        events.into_iter().map(|(id, kind, _)| (id, kind)).collect()
    }

    #[test]
    fn return_and_space_emit_press_sequence_once_without_repeat() {
        let (surface, button) = surface_with_button();
        focus(&surface, &button);
        surface.record_events();
        assert!(on_control(&surface));

        // Return emits PressDown, PressUp, Press in order.
        assert!(key(&surface, &key_event(VK_RETURN, false)));
        assert_eq!(
            kinds(surface.take_events()),
            vec![
                (2, EventKind::PressDown),
                (2, EventKind::PressUp),
                (2, EventKind::Press),
            ]
        );

        // Auto-repeat is consumed without firing another press.
        assert!(key(&surface, &key_event(VK_RETURN, true)));
        assert!(surface.take_events().is_empty());

        // Space emits the same sequence once and ignores auto-repeat.
        assert!(key(&surface, &key_event(VK_SPACE, false)));
        assert_eq!(
            kinds(surface.take_events()),
            vec![
                (2, EventKind::PressDown),
                (2, EventKind::PressUp),
                (2, EventKind::Press),
            ]
        );
        assert!(key(&surface, &key_event(VK_SPACE, true)));
        assert!(surface.take_events().is_empty());

        forget(&surface);
    }

    #[test]
    fn disabled_and_off_screen_controls_are_ignored() {
        let (surface, button) = surface_with_button();
        focus(&surface, &button);
        surface.record_events();

        // Disabled control does not take Return/Space.
        button.state_mut().props.accessibility.state.disabled = true;
        assert!(!on_control(&surface));
        assert!(!key(&surface, &key_event(VK_RETURN, false)));
        assert!(surface.take_events().is_empty());

        // Re-enabled, then moved off-screen: ignored so shortcuts keep Return/Space.
        button.state_mut().props.accessibility.state.disabled = false;
        button.state_mut().frame.origin.y = Points(500.0);
        assert!(!on_control(&surface));
        assert!(!key(&surface, &key_event(VK_SPACE, false)));
        assert!(surface.take_events().is_empty());

        forget(&surface);
    }

    #[test]
    fn keymap_yielding_follows_control_visibility_and_focus_bindings() {
        let (surface, button) = surface_with_button();
        focus(&surface, &button);
        surface.record_events();
        let enter = Keystroke::parse_with("enter", false).unwrap();
        let space = Keystroke::parse_with("space", false).unwrap();
        let map = Keymap::new(vec![
            KeyBinding::new(1, enter, When::NotEditing, false),
            KeyBinding::new(2, space, When::NotEditing, false).focus_keys(true),
        ]);
        crate::keymap::set(&surface, Arc::new(map));

        // On-screen control: plain Return yields to the control; the focus' own binding wins.
        assert!(!crate::keymap::key_stroke(
            &surface,
            &key_event(VK_RETURN, false),
            false,
            None,
        ));
        assert!(crate::keymap::key_stroke(
            &surface,
            &key_event(VK_SPACE, false),
            false,
            None,
        ));
        assert_eq!(
            kinds(surface.take_events()),
            vec![(nsh_core::ROOT_ID, EventKind::KeyCommand)]
        );

        // Once off-screen, on_control is false so the global Return binding fires.
        button.state_mut().frame.origin.y = Points(500.0);
        assert!(crate::keymap::key_stroke(
            &surface,
            &key_event(VK_RETURN, false),
            false,
            None,
        ));
        assert_eq!(
            kinds(surface.take_events()),
            vec![(nsh_core::ROOT_ID, EventKind::KeyCommand)]
        );

        forget(&surface);
    }
}

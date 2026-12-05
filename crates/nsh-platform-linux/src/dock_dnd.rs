//! In-process cross-window dock drag-and-drop bridge for Linux (GTK 4).
//!
//! GTK 4 hides global window positions on Wayland (and keeps coordinates
//! surface-local across backends), so dock tab drag & tear-off uses GTK 4's
//! native `gdk::Drag` + per-window `gtk::DropTarget` pipeline uniformly on
//! **both** Wayland and X11:
//!
//! - When `DockDragCoordinator` emits `DesktopCommand::StartDockDrag`, we
//!   start an in-process `gdk::Drag` carrying the coordinator's opaque token
//!   prefixed with a process-unique 64-bit nonce (`nsh-dock:<hex>:<token>`),
//!   plus a lightweight translucent rounded-rectangle `gtk::DragIcon` when
//!   `preview_size` is provided.
//! - Every app window root (`surface.root` and each `AppWindow`) owns a
//!   capture-phase `gtk::DropTarget` whose `accept` handler strictly requires
//!   both an in-process `gdk::Drop::drag()` matching our active dock drag
//!   *and* a matching process nonce prefix — strictly rejecting drops from
//!   external applications and leaving in-app text/file drops untouched.
//! - Hovering across windows emits `WindowEvent::DockDrag { Move }` with exact
//!   window-local coordinates; leaving a window clears its drop indicator
//!   without terminating the coordinator's active drag; dropping emits
//!   `DockDrag { End }`.
//! - Releasing outside every app window fires `gdk::Drag::cancel` with
//!   `DragCancelReason::NoTarget`, emitting `DockDrag { Cancel, local: None }`
//!   on the source window so `DockDragCoordinator` tears off a new floating
//!   `GtkWindow`. Pressing Escape (`DragCancelReason::UserCancelled`) or a
//!   protocol error emits `DockDrag { Cancel, local: Some((0, 0)) }` so the
//!   drag cancels cleanly without tearing off.

use std::{
    collections::hash_map::RandomState,
    hash::{BuildHasher, Hash, Hasher},
    sync::OnceLock,
    time::{SystemTime, UNIX_EPOCH},
};

/// Prefix identifying an NSH dock-drag payload on the DND string channel.
const PAYLOAD_PREFIX: &str = "nsh-dock:";
/// Width in ASCII hex characters of the 64-bit process-private nonce.
const NONCE_HEX_LEN: usize = 16;

/// Platform-independent classification of GTK's `GdkDragCancelReason`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CancelReason {
    /// Pointer released outside every accepting drop target.
    NoTarget,
    /// User explicitly cancelled the drag (e.g. Escape).
    UserCancelled,
    /// Compositor or protocol error.
    Error,
}

/// Action to take when a dock drag is cancelled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CancelOutcome {
    /// Emit `WindowEvent::DockDrag { phase: Cancel, local: None }` so the
    /// coordinator tears the dragged tab off into a new floating window.
    TearOff,
    /// Emit `WindowEvent::DockDrag { phase: Cancel, local: Some((0, 0)) }` so
    /// the coordinator aborts the drag cleanly without tearing off.
    CancelOnly,
}

/// Returns the 64-bit random nonce generated once for this process.
pub(crate) fn process_nonce() -> u64 {
    static NONCE: OnceLock<u64> = OnceLock::new();
    *NONCE.get_or_init(|| {
        let mut hasher = RandomState::new().build_hasher();
        std::process::id().hash(&mut hasher);
        let stack_marker: u8 = 0;
        std::ptr::from_ref(&stack_marker).hash(&mut hasher);
        if let Ok(elapsed) = SystemTime::now().duration_since(UNIX_EPOCH) {
            elapsed.as_nanos().hash(&mut hasher);
        }
        hasher.finish()
    })
}

/// Encodes an opaque coordinator drag `token` with `nonce` so drops from
/// external applications (or other NSH processes) cannot spoof a dock drag.
pub(crate) fn encode_token(nonce: u64, token: &str) -> String {
    format!("{PAYLOAD_PREFIX}{nonce:016x}:{token}")
}

/// Validates and extracts the coordinator drag token from a DND string
/// payload. Strictly rejects foreign strings, malformed prefixes, mismatched
/// nonces, non-ASCII hex bytes, and empty tokens.
pub(crate) fn decode_token(nonce: u64, raw: &str) -> Option<&str> {
    let rest = raw.strip_prefix(PAYLOAD_PREFIX)?;
    let bytes = rest.as_bytes();
    if bytes.len() <= NONCE_HEX_LEN + 1 || bytes[NONCE_HEX_LEN] != b':' {
        return None;
    }
    if !bytes[..NONCE_HEX_LEN].iter().all(u8::is_ascii_hexdigit) {
        return None;
    }
    // Safe: `0..NONCE_HEX_LEN` are ASCII hex digits and byte `NONCE_HEX_LEN` is ':'.
    let hex = &rest[..NONCE_HEX_LEN];
    let parsed = u64::from_str_radix(hex, 16).ok()?;
    if parsed != nonce {
        return None;
    }
    let token = &rest[NONCE_HEX_LEN + 1..];
    (!token.is_empty()).then_some(token)
}

/// Maps a drag cancellation reason to tear-off vs clean cancellation.
pub(crate) fn cancel_outcome(reason: CancelReason) -> CancelOutcome {
    match reason {
        CancelReason::NoTarget => CancelOutcome::TearOff,
        CancelReason::UserCancelled | CancelReason::Error => CancelOutcome::CancelOnly,
    }
}

/// Clamps an optional preview size hint (in points) for the translucent drag
/// icon, rejecting non-finite or non-positive dimensions.
pub(crate) fn clamp_preview_size(width: f32, height: f32) -> Option<(f32, f32)> {
    if !width.is_finite() || !height.is_finite() || width <= 0.0 || height <= 0.0 {
        return None;
    }
    Some((width.clamp(32.0, 480.0), height.clamp(24.0, 320.0)))
}

#[cfg(target_os = "linux")]
mod linux {
    use std::{cell::RefCell, rc::Rc};

    use gtk4::{self as gtk, gdk, glib, graphene, gsk, prelude::*};
    use nsh_core::{
        EventKind, EventPayload, NodeId, Points, ROOT_ID, Size,
        desktop::{DragPhase, WindowEvent},
        geometry::point,
    };
    use rustc_hash::FxHashMap;

    use super::{
        CancelOutcome, CancelReason, cancel_outcome, clamp_preview_size, decode_token,
        encode_token, process_nonce,
    };
    use crate::{surface::Surface, view::NshView};

    /// Out-of-bounds local coordinate sent on `DropTarget::leave` to clear any
    /// active drop highlight on the departed window without terminating the
    /// coordinator's cross-window drag session.
    const LEAVE_SENTINEL: nsh_core::geometry::Point<Points> = point(Points(-1.0e6), Points(-1.0e6));

    struct ActiveDrag {
        drag: gdk::Drag,
        source_window: NodeId,
        token: String,
        /// Window currently displaying hover drop-zone feedback for this drag.
        hover_window: Option<NodeId>,
    }

    #[derive(Default)]
    struct SurfaceDnd {
        active: Option<ActiveDrag>,
        controllers: Vec<(NodeId, glib::WeakRef<NshView>, gtk::DropTarget)>,
    }

    thread_local! {
        static DND: RefCell<FxHashMap<u64, SurfaceDnd>> = RefCell::default();
    }

    /// Attaches an in-process dock `DropTarget` to `root` (for `window_id`).
    /// Idempotent per root view.
    pub(crate) fn attach(surface: &Rc<Surface>, window_id: NodeId, root: &NshView) {
        let surface_key = surface.key();
        let already = DND.with(|dnd| {
            let mut map = dnd.borrow_mut();
            let state = map.entry(surface_key).or_default();
            state
                .controllers
                .retain(|(_, weak_root, _)| weak_root.upgrade().is_some());
            state.controllers.iter().any(|(id, weak_root, _)| {
                *id == window_id && weak_root.upgrade().as_ref() == Some(root)
            })
        });
        if already {
            return;
        }

        let controller = gtk::DropTarget::new(String::static_type(), gdk::DragAction::MOVE);
        controller.set_propagation_phase(gtk::PropagationPhase::Capture);
        controller.set_preload(true);

        // Strictly accept only our own in-process active dock `gdk::Drag`.
        // External application drops have `drop.drag() == None` and non-dock
        // text drags do not match `active.drag`, so neither is intercepted.
        controller.connect_accept(move |_, drop| {
            let Some(drag) = drop.drag() else {
                return false;
            };
            DND.with(|dnd| {
                dnd.borrow()
                    .get(&surface_key)
                    .and_then(|s| s.active.as_ref())
                    .is_some_and(|active| active.drag == drag)
            })
        });

        let weak = Rc::downgrade(surface);
        controller.connect_enter(move |controller, x, y| {
            let Some(surface) = weak.upgrade() else {
                return gdk::DragAction::empty();
            };
            handle_motion(&surface, window_id, controller, x, y)
        });

        let weak = Rc::downgrade(surface);
        controller.connect_motion(move |controller, x, y| {
            let Some(surface) = weak.upgrade() else {
                return gdk::DragAction::empty();
            };
            handle_motion(&surface, window_id, controller, x, y)
        });

        let weak = Rc::downgrade(surface);
        controller.connect_leave(move |controller| {
            let Some(surface) = weak.upgrade() else {
                return;
            };
            let leaving = DND.with(|dnd| {
                let mut map = dnd.borrow_mut();
                let active = map.get_mut(&surface_key)?.active.as_mut()?;
                if active.hover_window != Some(window_id) {
                    return None;
                }
                active.hover_window = None;
                Some((active.token.clone(), active.drag.display()))
            });
            if let Some((token, display)) = leaving {
                let modifiers =
                    current_modifiers(Some(&display), Some(controller.current_event_state()));
                emit_dock_drag(
                    &surface,
                    window_id,
                    DragPhase::Move,
                    token,
                    Some(LEAVE_SENTINEL),
                    modifiers,
                );
            }
        });

        let weak = Rc::downgrade(surface);
        controller.connect_drop(move |controller, value, x, y| {
            let Some(surface) = weak.upgrade() else {
                return false;
            };
            let Some(drop) = controller.current_drop() else {
                return false;
            };
            let Some(drag) = drop.drag() else {
                return false;
            };
            let Ok(raw) = value.get::<String>() else {
                return false;
            };
            let Some(decoded) = decode_token(process_nonce(), &raw) else {
                return false;
            };
            let finished = DND.with(|dnd| {
                let mut map = dnd.borrow_mut();
                let state = map.get_mut(&surface_key)?;
                let matches = state
                    .active
                    .as_ref()
                    .is_some_and(|active| active.drag == drag && active.token == decoded);
                if !matches {
                    return None;
                }
                state.active.take()
            });
            let Some(active) = finished else {
                return false;
            };
            let modifiers = current_modifiers(
                Some(&active.drag.display()),
                Some(controller.current_event_state()),
            );
            emit_dock_drag(
                &surface,
                window_id,
                DragPhase::End,
                active.token,
                Some(point(Points(x as f32), Points(y as f32))),
                modifiers,
            );
            crate::input::finish_dock_drag_handoff(&surface);
            true
        });

        root.add_controller(controller.clone());
        DND.with(|dnd| {
            dnd.borrow_mut()
                .entry(surface_key)
                .or_default()
                .controllers
                .push((window_id, root.downgrade(), controller));
        });
    }

    /// Removes the dock `DropTarget` attached to secondary window `window_id`.
    pub(crate) fn detach(surface: &Surface, window_id: NodeId) {
        let surface_key = surface.key();
        DND.with(|dnd| {
            let mut map = dnd.borrow_mut();
            let Some(state) = map.get_mut(&surface_key) else {
                return;
            };
            if let Some(active) = state.active.as_mut()
                && active.hover_window == Some(window_id)
            {
                active.hover_window = None;
            }
            let mut kept = Vec::with_capacity(state.controllers.len());
            for (id, weak_root, controller) in state.controllers.drain(..) {
                if id == window_id {
                    if let Some(root) = weak_root.upgrade() {
                        root.remove_controller(&controller);
                    }
                } else if weak_root.upgrade().is_some() {
                    kept.push((id, weak_root, controller));
                }
            }
            state.controllers = kept;
        });
    }

    /// Tears down all dock DND state and controllers for `surface` (on app stop).
    pub(crate) fn reset(surface: &Surface) {
        let surface_key = surface.key();
        let removed = DND.with(|dnd| dnd.borrow_mut().remove(&surface_key));
        if let Some(state) = removed {
            for (_, weak_root, controller) in state.controllers {
                if let Some(root) = weak_root.upgrade() {
                    root.remove_controller(&controller);
                }
            }
        }
    }

    /// Starts an in-process GTK 4 dock drag from window `source_id` carrying
    /// `token` with an optional translucent preview icon sized to `preview_size`.
    pub(crate) fn start(
        surface: &Rc<Surface>,
        source_id: NodeId,
        token: &str,
        preview_size: Option<Size<Points>>,
    ) {
        if token.is_empty() {
            return;
        }
        // Ensure every open window root has an accepting `DropTarget`.
        attach(surface, ROOT_ID, &surface.root);
        for (id, root) in crate::window::roots(surface) {
            attach(surface, id, &root);
        }

        let Some(window) = crate::window::gtk_window(surface, source_id) else {
            return;
        };
        let Some(gdk_surface) = window.surface() else {
            return;
        };
        // Require a real GDK pointer device from the active press: synthetic
        // `nsh test` drags (`input::simulate`) have no OS pointer grab, so
        // starting `gdk::Drag::begin` would park the synthetic pointer and
        // swallow its subsequent synthetic Move/Up events.
        let Some(device) = crate::input::last_pointer_device(surface) else {
            return;
        };

        let encoded = encode_token(process_nonce(), token);
        let content = gdk::ContentProvider::for_value(&encoded.to_value());

        // Park active pointer responders before starting the OS drag grab so
        // GTK's resulting `GrabBroken` does not prematurely emit `TouchPhase::Cancel`
        // and abort `DockDragCoordinator`'s active drag.
        crate::input::begin_dock_drag_handoff(surface);

        let Some(drag) = gdk::Drag::begin(
            &gdk_surface,
            &device,
            &content,
            gdk::DragAction::MOVE,
            0.0,
            0.0,
        ) else {
            crate::input::abort_dock_drag_handoff(surface);
            return;
        };

        if let Some(sz) = preview_size
            && let Some((w, h)) = clamp_preview_size(sz.width.0, sz.height.0)
            && let Some(paintable) = drag_icon_paintable(w, h, crate::window::main_dark(surface))
        {
            let hot_x = (w * 0.5).round() as i32;
            let hot_y = (h * 0.5).round().min(18.0) as i32;
            gtk::DragIcon::set_from_paintable(&drag, &paintable, hot_x, hot_y);
        }

        let surface_key = surface.key();
        DND.with(|dnd| {
            dnd.borrow_mut().entry(surface_key).or_default().active = Some(ActiveDrag {
                drag: drag.clone(),
                source_window: source_id,
                token: token.to_owned(),
                hover_window: None,
            });
        });

        let weak = Rc::downgrade(surface);
        drag.connect_cancel(move |drag, reason| {
            let Some(surface) = weak.upgrade() else {
                return;
            };
            let active = DND.with(|dnd| {
                let mut map = dnd.borrow_mut();
                let state = map.get_mut(&surface_key)?;
                let matches = state
                    .active
                    .as_ref()
                    .is_some_and(|active| active.drag == *drag);
                if !matches {
                    return None;
                }
                state.active.take()
            });
            let Some(active) = active else {
                crate::input::finish_dock_drag_handoff(&surface);
                return;
            };
            let mapped = match reason {
                gdk::DragCancelReason::NoTarget => CancelReason::NoTarget,
                gdk::DragCancelReason::UserCancelled => CancelReason::UserCancelled,
                _ => CancelReason::Error,
            };
            let local = match cancel_outcome(mapped) {
                CancelOutcome::TearOff => None,
                CancelOutcome::CancelOnly => Some(point(Points(0.0), Points(0.0))),
            };
            let modifiers = current_modifiers(Some(&drag.display()), None);
            emit_dock_drag(
                &surface,
                active.source_window,
                DragPhase::Cancel,
                active.token,
                local,
                modifiers,
            );
            crate::input::finish_dock_drag_handoff(&surface);
        });

        let weak = Rc::downgrade(surface);
        drag.connect_dnd_finished(move |drag| {
            DND.with(|dnd| {
                if let Some(state) = dnd.borrow_mut().get_mut(&surface_key)
                    && state.active.as_ref().is_some_and(|a| a.drag == *drag)
                {
                    state.active = None;
                }
            });
            if let Some(surface) = weak.upgrade() {
                crate::input::finish_dock_drag_handoff(&surface);
            }
        });
    }

    fn handle_motion(
        surface: &Surface,
        window_id: NodeId,
        controller: &gtk::DropTarget,
        x: f64,
        y: f64,
    ) -> gdk::DragAction {
        let Some(drop) = controller.current_drop() else {
            return gdk::DragAction::empty();
        };
        let Some(drag) = drop.drag() else {
            return gdk::DragAction::empty();
        };
        // If GTK already preloaded the string payload, validate its process
        // nonce prefix as defense-in-depth before emitting motion.
        let preloaded = controller.value().and_then(|v| v.get::<String>().ok());
        if let Some(raw) = preloaded.as_deref()
            && decode_token(process_nonce(), raw).is_none()
        {
            return gdk::DragAction::empty();
        }
        let surface_key = surface.key();
        let token = DND.with(|dnd| {
            let mut map = dnd.borrow_mut();
            let active = map.get_mut(&surface_key)?.active.as_mut()?;
            if active.drag != drag {
                return None;
            }
            if let Some(raw) = preloaded.as_deref()
                && decode_token(process_nonce(), raw) != Some(active.token.as_str())
            {
                return None;
            }
            active.hover_window = Some(window_id);
            Some(active.token.clone())
        });
        let Some(token) = token else {
            return gdk::DragAction::empty();
        };
        let modifiers = current_modifiers(
            Some(&drag.display()),
            Some(controller.current_event_state()),
        );
        emit_dock_drag(
            surface,
            window_id,
            DragPhase::Move,
            token,
            Some(point(Points(x as f32), Points(y as f32))),
            modifiers,
        );
        gdk::DragAction::MOVE
    }

    fn emit_dock_drag(
        surface: &Surface,
        window_id: NodeId,
        phase: DragPhase,
        token: String,
        local: Option<nsh_core::geometry::Point<Points>>,
        modifiers: nsh_core::keymap::Modifiers,
    ) {
        surface.event(
            window_id,
            EventKind::Window,
            EventPayload::Window(Box::new(WindowEvent::DockDrag {
                phase,
                token,
                local,
                modifiers,
            })),
        );
    }

    fn current_modifiers(
        display: Option<&gdk::Display>,
        event_state: Option<gdk::ModifierType>,
    ) -> nsh_core::keymap::Modifiers {
        let mut state = event_state.unwrap_or_else(gdk::ModifierType::empty);
        if let Some(kb) = display
            .and_then(|d| d.default_seat())
            .and_then(|seat| seat.keyboard())
        {
            state |= kb.modifier_state();
        }
        crate::input::modifiers(state)
    }

    /// Renders a lightweight translucent rounded pill as the drag preview icon.
    fn drag_icon_paintable(width: f32, height: f32, dark: bool) -> Option<gdk::Paintable> {
        let rect = graphene::Rect::new(0.0, 0.0, width, height);
        let outline = gsk::RoundedRect::from_rect(rect, 8.0);
        let (fill, border) = if dark {
            (
                gdk::RGBA::new(0.16, 0.18, 0.22, 0.82),
                gdk::RGBA::new(0.45, 0.62, 0.95, 0.90),
            )
        } else {
            (
                gdk::RGBA::new(0.95, 0.96, 0.98, 0.86),
                gdk::RGBA::new(0.22, 0.45, 0.88, 0.85),
            )
        };
        let snapshot = gtk::Snapshot::new();
        snapshot.push_rounded_clip(&outline);
        snapshot.append_color(&fill, &rect);
        snapshot.pop();
        snapshot.append_border(&outline, &[1.5; 4], &[border, border, border, border]);
        snapshot.to_paintable(Some(&graphene::Size::new(width, height)))
    }

    #[cfg(test)]
    pub(super) fn controller_count(surface: &Surface) -> usize {
        let surface_key = surface.key();
        DND.with(|dnd| {
            dnd.borrow()
                .get(&surface_key)
                .map_or(0, |s| s.controllers.len())
        })
    }
}

#[cfg(target_os = "linux")]
pub(crate) use linux::{attach, detach, reset, start};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_and_decodes_process_private_token() {
        let nonce = 0x0123_4567_89ab_cdef;
        let encoded = encode_token(nonce, "dock:workspace:42");
        assert_eq!(encoded, "nsh-dock:0123456789abcdef:dock:workspace:42");
        assert_eq!(decode_token(nonce, &encoded), Some("dock:workspace:42"));

        // Leading-zero nonces always pad to 16 hex digits.
        let small = encode_token(0x42, "tab-1");
        assert_eq!(small, "nsh-dock:0000000000000042:tab-1");
        assert_eq!(decode_token(0x42, &small), Some("tab-1"));
    }

    #[test]
    fn rejects_foreign_and_malformed_drag_strings() {
        let nonce = 0xdead_beef_cafe_babe;
        let other_nonce = 0x1111_2222_3333_4444;

        // Plain external text, URIs, and empty strings are rejected.
        for foreign in [
            "",
            "hello world",
            "file:///tmp/notes.txt",
            "dock:workspace:1",
            "nsh-dock:",
            "nsh-dock:short:token",
            "nsh-dock:deadbeefcafebabe:",
            "nsh-dock:zzzzzzzzzzzzzzzz:token",
            "nsh-dock:deadbeefcafebabe_token",
            // Multi-byte UTF-8 across the nonce boundary must never panic.
            "nsh-dock:🎉🎉🎉🎉🎉:token",
        ] {
            assert_eq!(
                decode_token(nonce, foreign),
                None,
                "foreign payload should be rejected: {foreign:?}"
            );
        }

        // Another NSH process with a different nonce is strictly rejected.
        let other_process = encode_token(other_nonce, "dock:workspace:7");
        assert_eq!(decode_token(nonce, &other_process), None);
    }

    #[test]
    fn process_nonce_is_stable_within_process() {
        let first = process_nonce();
        let second = process_nonce();
        assert_eq!(first, second);
        let encoded = encode_token(first, "dock:studio:1");
        assert_eq!(decode_token(second, &encoded), Some("dock:studio:1"));
    }

    #[test]
    fn maps_cancel_reason_to_tear_off_or_clean_cancel() {
        // Releasing outside every accepting app window triggers tear-off.
        assert_eq!(
            cancel_outcome(CancelReason::NoTarget),
            CancelOutcome::TearOff
        );
        // Pressing Escape or hitting a protocol error cancels without tearing off.
        assert_eq!(
            cancel_outcome(CancelReason::UserCancelled),
            CancelOutcome::CancelOnly
        );
        assert_eq!(
            cancel_outcome(CancelReason::Error),
            CancelOutcome::CancelOnly
        );
    }

    #[test]
    fn clamps_drag_preview_dimensions() {
        assert_eq!(clamp_preview_size(160.0, 36.0), Some((160.0, 36.0)));
        assert_eq!(clamp_preview_size(10.0, 8.0), Some((32.0, 24.0)));
        assert_eq!(clamp_preview_size(2000.0, 1200.0), Some((480.0, 320.0)));
        assert_eq!(clamp_preview_size(0.0, 36.0), None);
        assert_eq!(clamp_preview_size(-10.0, 36.0), None);
        assert_eq!(clamp_preview_size(f32::NAN, 36.0), None);
        assert_eq!(clamp_preview_size(160.0, f32::INFINITY), None);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn attaches_deduplicates_and_detaches_drop_targets() {
        crate::gtk_test::run(|| {
            let surface = crate::gtk_test::surface();
            let secondary = crate::view::NshView::new(42, nsh_core::ViewKind::View);

            attach(&surface, nsh_core::ROOT_ID, &surface.root);
            attach(&surface, nsh_core::ROOT_ID, &surface.root);
            assert_eq!(linux::controller_count(&surface), 1);

            attach(&surface, 42, &secondary);
            attach(&surface, 42, &secondary);
            assert_eq!(linux::controller_count(&surface), 2);

            detach(&surface, 42);
            assert_eq!(linux::controller_count(&surface), 1);

            reset(&surface);
            assert_eq!(linux::controller_count(&surface), 0);
        });
    }
}

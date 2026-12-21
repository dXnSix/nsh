//! Design mode on Linux (dev hosts): the platform's part of `nsh/design`
//! (`nsh_core::runtime::design`, which keeps the connection to the tool
//! and its protocol, `docs/dev/design-mode.md`).
//!
//! Under Wayland a design tool runs its own compositor and starts the app
//! against it with `NSH_DESIGN_WAYLAND=1`, `GDK_BACKEND=wayland` and
//! `WAYLAND_DISPLAY` set. Each window of the app's own (`Window.open`) gets a
//! monotonic number `n` (`1, 2, …`), sets its toplevel title to
//! `"nsh-design:<n>"` (kept across attribute updates), and stays undecorated
//! and shadowless so its toplevel geometry matches its content size.
//!
//! Offscreen picture-pool windows (`picture:*`) and passive `"mounted"` stay
//! mapped on Studio's embedded compositor with title `"nsh-design-offscreen:<n>"`
//! so GTK 4's `gtk_widget_snapshot_child` can capture child widgets offscreen,
//! while Studio's compositor releases their buffers immediately (`0` retained
//! texture/SHM bytes) and reports them absent (`[]`); non-stage app windows
//! (such as `"main"`) stay completely unmapped (`set_visible(false)`).
//! Only a non-pool window explicitly activated via `{ live: { id, active: true } }`
//! flips its title to `"nsh-design:<n>"` and is reported with handle
//! `("wayland", n)`. Window reporting is 100% event-driven (`report_now()`)
//! with zero background polling when idle. Pointer, wheel and keyboard input
//! arrive over Wayland directly rather than through the design socket. The
//! main window stays hidden.
//!
//! Without `NSH_DESIGN_WAYLAND=1` (or without a Wayland display), Linux design
//! mode logs once and reports no windows.
//!
//! Pictures (`design.settled`, `design.picture`): [`crate::picture`]. When
//! the tool's connection closes, the app stops with the dev session that runs
//! it (its process group).

use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, HashSet},
    rc::Rc,
};

use gtk4::{self as gtk, glib, prelude::*};
use nsh_core::{
    NodeId,
    runtime::design::{self as core, DesignWindow},
};
use serde_json::Value;

use crate::{surface::Surface, view::NshView};

/// The environment variable enabling Wayland design mode inside a tool's
/// compositor (`"1"`).
const WAYLAND: &str = "NSH_DESIGN_WAYLAND";

/// The prefix on each live design window's Wayland toplevel title
/// (`"nsh-design:<n>"`).
const TITLE_PREFIX: &str = "nsh-design:";

/// The prefix on offscreen/passive design windows' Wayland toplevel titles
/// (`"nsh-design-offscreen:<n>"`), telling Studio's embedded compositor to
/// discard their buffers and withhold frame callbacks until activated live.
const OFFSCREEN_TITLE_PREFIX: &str = "nsh-design-offscreen:";

unsafe extern "C" {
    fn kill(pid: i32, signal: i32) -> i32;
}

thread_local! {
    /// Whether the host is in design mode (the main thread's).
    static ACTIVE: Cell<bool> = const { Cell::new(false) };
    /// Next monotonic window number for Wayland design mode (`1, 2, …`).
    static NEXT_TAG: Cell<u64> = const { Cell::new(1) };
    /// The app's own windows by the id they opened with: their root node and
    /// Wayland window number.
    static NAMED: RefCell<HashMap<String, (NodeId, u64)>> = RefCell::new(HashMap::new());
    /// Design windows currently mapped for live interactive compositing
    /// (`"mounted"` only; starts empty so `"mounted"` opens unmapped).
    static LIVE_WINDOWS: RefCell<HashSet<String>> = RefCell::new(HashSet::new());
    /// Coalesces event-driven `report_now()` calls into a single GLib idle turn.
    static REPORT_PENDING: Cell<bool> = const { Cell::new(false) };
    /// Missing `NSH_DESIGN_WAYLAND=1` or non-Wayland display: logged once.
    static NOT_WAYLAND: Cell<bool> = const { Cell::new(false) };
}

/// Whether the app runs in a design tool ([`start`] connected).
pub(crate) fn active() -> bool {
    ACTIVE.get()
}

/// Whether design window `id` is an offscreen picture-pool window (`picture:*`)
/// that must never enter [`LIVE_WINDOWS`].
pub(crate) fn is_pool_window(id: &str) -> bool {
    id.starts_with("picture:")
}

/// Whether design window `id` belongs to Studio's stage (`picture:*` or
/// `"mounted"`), which maps onto Studio's embedded Wayland compositor so
/// GTK 4 can snapshot all child widgets offscreen (while non-stage app windows
/// such as `"main"` stay completely unmapped).
pub(crate) fn is_stage_window(id: &str) -> bool {
    is_pool_window(id) || id == "mounted"
}

/// Whether dialog root `node` belongs to a Studio stage window (`picture:*` or
/// `"mounted"`).
pub(crate) fn is_stage_node(node: NodeId) -> bool {
    NAMED.with_borrow(|named| {
        named
            .iter()
            .any(|(id, &(n, _))| n == node && is_stage_window(id))
    })
}

/// Whether design window `id` is currently active for live Wayland compositing.
pub(crate) fn is_window_live(id: &str) -> bool {
    LIVE_WINDOWS.with_borrow(|live| live.contains(id))
}

/// Schedules a single coalesced window-state report on the GLib main loop
/// (100% event-driven, zero idle polling).
pub(crate) fn report_now() {
    if !active() || REPORT_PENDING.replace(true) {
        return;
    }
    glib::idle_add_local_once(|| {
        REPORT_PENDING.set(false);
        tick();
    });
}

/// The toplevel title identifying live design window `tag`.
fn title_for(tag: u64) -> String {
    format!("{TITLE_PREFIX}{tag}")
}

/// The toplevel title for design window `tag` in live (`"nsh-design:<n>"`) or
/// offscreen/passive (`"nsh-design-offscreen:<n>"`) state.
fn title_for_state(tag: u64, live: bool) -> String {
    if live {
        title_for(tag)
    } else {
        format!("{OFFSCREEN_TITLE_PREFIX}{tag}")
    }
}

/// Whether Wayland design mode is enabled by the environment
/// (`NSH_DESIGN_WAYLAND=1` and a non-empty `WAYLAND_DISPLAY`).
fn wayland_env(flag: Option<&str>, display: Option<&str>) -> bool {
    flag == Some("1") && display.is_some_and(|d| !d.is_empty())
}

fn wayland_enabled() -> bool {
    let flag = std::env::var(WAYLAND).ok();
    let display = std::env::var("WAYLAND_DISPLAY").ok();
    wayland_env(flag.as_deref(), display.as_deref())
}

fn warn_not_wayland_once(reason: &str) {
    if !NOT_WAYLAND.replace(true) {
        log::warn!(target: "nsh::design", "{reason}");
    }
}

/// Window `root` opened as `id`, by which the tool names it: assigns its
/// Wayland tag, sets its toplevel title to `"nsh-design:<n>"` (live) or
/// `"nsh-design-offscreen:<n>"` (pool / passive), and strips client-side
/// decorations and shadow margins so toplevel pixels match content size.
pub(crate) fn name_window(id: &str, root: NodeId, window: &gtk::Window) {
    let tag = NEXT_TAG.with(|n| {
        let current = n.get();
        n.set(current.saturating_add(1));
        current
    });
    NAMED.with_borrow_mut(|named| named.insert(id.to_owned(), (root, tag)));
    let live = !is_pool_window(id) && is_window_live(id);
    window.set_title(Some(&title_for_state(tag, live)));
    window.set_decorated(false);
    window.add_css_class("nsh-no-shadow");
    if !is_stage_window(id) {
        window.set_visible(false);
    }
    report_now();
}

/// Activates (`active = true`) or deactivates (`active = false`) live Wayland
/// toplevel presentation for non-pool design window `id`.
pub(crate) fn set_window_live(id: &str, active: bool) {
    if id.is_empty() || is_pool_window(id) {
        return;
    }
    LIVE_WINDOWS.with_borrow_mut(|live| {
        if active {
            live.insert(id.to_owned());
        } else {
            live.remove(id);
        }
    });
    let tag = NAMED.with_borrow(|named| named.get(id).map(|&(_, tag)| tag));
    if let (Some(tag), Some((_, _, win))) = (tag, window(id)) {
        win.set_title(Some(&title_for_state(tag, active)));
        if active {
            // Re-mapping forces GTK 4's Wayland backend to attach a fresh
            // full-frame buffer immediately even when the passive mounted view's
            // content did not change since offscreen capture.
            if win.is_visible() {
                win.set_visible(false);
            }
            win.set_visible(true);
        }
    }
    report_now();
}

/// Starts design mode when a tool started the app (`NSH_DESIGN_SOCKET`):
/// the connection, pictures, and initial event-driven window report. Called
/// once on the main thread before the app runs.
pub(crate) fn start() {
    let Some(endpoint) = core::endpoint() else {
        return;
    };
    let hooks = core::DesignHooks {
        input: Box::new(|message| {
            glib::MainContext::default().invoke_with_priority(glib::Priority::DEFAULT, move || {
                input(&message);
            });
        }),
        // The tool went: nothing shows the app any more, so it stops with
        // the dev session that runs it.
        closed: Box::new(|| {
            // SAFETY: SIGTERM to this process's own group.
            unsafe { kill(0, 15) };
        }),
    };
    if !core::connect(endpoint, hooks) {
        return;
    }
    ACTIVE.set(true);
    crate::picture::install();
    // Initial report; all subsequent updates are event-driven via `report_now()`
    // (zero idle wakeups).
    report_now();
}

/// The app's surfaces, by the windows it has.
fn surfaces() -> Vec<Rc<Surface>> {
    Surface::all()
}

/// The window the tool calls `id`: the surface showing it, its root view, and
/// its `gtk::Window`.
pub(crate) fn window(id: &str) -> Option<(Rc<Surface>, NshView, gtk::Window)> {
    let (root, _) = NAMED.with_borrow(|named| named.get(id).copied())?;
    surfaces().into_iter().find_map(|s| {
        let window = crate::window::window_of(&s, root)?;
        let view = crate::window::root_view(&s, root)?;
        Some((s, view, window))
    })
}

/// Keeps the main window and non-live/pool windows unmapped, and tells the
/// tool which live Wayland design windows are currently mapped.
fn tick() {
    let surfaces = surfaces();
    for surface in &surfaces {
        if let Some(main) = crate::window::window_of(surface, nsh_core::ROOT_ID)
            && main.is_visible()
        {
            main.set_visible(false);
        }
    }
    if !wayland_enabled() {
        warn_not_wayland_once(
            "design mode on Linux requires NSH_DESIGN_WAYLAND=1 and WAYLAND_DISPLAY; reporting no windows",
        );
        prune_named(&surfaces);
        return;
    }
    let mut shown = Vec::new();
    let named: Vec<(String, NodeId, u64)> =
        NAMED.with_borrow(|named| named.iter().map(|(k, &(r, t))| (k.clone(), r, t)).collect());
    for surface in &surfaces {
        for (id, root, tag) in &named {
            let Some(window) = crate::window::window_of(surface, *root) else {
                continue;
            };
            if !is_stage_window(id) {
                if window.is_visible() {
                    window.set_visible(false);
                }
                continue;
            }
            if is_pool_window(id) || !is_window_live(id) {
                continue;
            }
            if !window.is_visible() {
                window.set_visible(true);
            }
            let Some(gdk_surface) = window.surface() else {
                continue;
            };
            if gdk_surface.display().type_().name() != "GdkWaylandDisplay" {
                warn_not_wayland_once(
                    "design mode on Linux requires a Wayland display (GdkWaylandDisplay); reporting no windows",
                );
                continue;
            }
            let (width, height) = if window.width() > 0 && window.height() > 0 {
                (window.width() as f32, window.height() as f32)
            } else if let Some(view) = crate::window::root_view(surface, *root) {
                let size = view.state().frame.size;
                (size.width.0, size.height.0)
            } else {
                continue;
            };
            if width <= 0.0 || height <= 0.0 {
                continue;
            }
            shown.push(DesignWindow {
                id: id.clone(),
                handle: ("wayland", *tag),
                size: nsh_core::geometry::size(
                    nsh_core::geometry::Points(width),
                    nsh_core::geometry::Points(height),
                ),
                scale: 1.0,
            });
        }
    }
    prune_named(&surfaces);
    core::report(&shown);
}

/// Forgets windows that have closed.
fn prune_named(surfaces: &[Rc<Surface>]) {
    NAMED.with_borrow_mut(|named| {
        named.retain(|_, (root, _)| {
            surfaces
                .iter()
                .any(|s| crate::window::window_of(s, *root).is_some())
        });
    });
}

fn input(message: &Value) {
    let Some((kind, body)) = core::INPUT
        .into_iter()
        .find_map(|kind| message.get(kind).map(|body| (kind, body)))
    else {
        return;
    };
    if kind == "live" {
        let id = body["id"].as_str().unwrap_or("");
        let active = body["active"].as_bool().unwrap_or(false);
        set_window_live(id, active);
        return;
    }
    if kind == "viewport" {
        // Under Wayland design mode, both `Cropped` and `ScaleOnly` viewport
        // sharpening requests parse cleanly as a no-op.
        let _ = core::parse_viewport_request(body);
        return;
    }
    // Under Wayland design mode, pointer, wheel and keyboard input arrive
    // through the tool's Wayland seat.
    if kind != "resize" {
        return;
    }
    let Some((_, _, window)) = window(body["id"].as_str().unwrap_or("")) else {
        return;
    };
    let width = body["width"]
        .as_f64()
        .filter(|v| v.is_finite() && *v > 0.0)
        .unwrap_or_else(|| f64::from(window.width().max(1)));
    let height = body["height"]
        .as_f64()
        .filter(|v| v.is_finite() && *v > 0.0)
        .unwrap_or_else(|| f64::from(window.height().max(1)));
    window.set_default_size(
        width.round().max(1.0) as i32,
        height.round().max(1.0) as i32,
    );
    report_now();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wayland_env_requires_flag_and_display() {
        assert!(wayland_env(Some("1"), Some("wayland-0")));
        assert!(!wayland_env(None, Some("wayland-0")));
        assert!(!wayland_env(Some("0"), Some("wayland-0")));
        assert!(!wayland_env(Some("true"), Some("wayland-0")));
        assert!(!wayland_env(Some("1"), None));
        assert!(!wayland_env(Some("1"), Some("")));
    }

    #[test]
    fn title_format_matches_protocol() {
        assert_eq!(title_for(1), "nsh-design:1");
        assert_eq!(title_for(42), "nsh-design:42");
    }

    #[test]
    fn live_input_toggles_non_pool_windows_and_ignores_pool_windows() {
        assert!(is_pool_window("picture:0"));
        assert!(!is_pool_window("mounted"));
        input(&serde_json::json!({ "live": { "id": "picture:0", "active": true } }));
        assert!(!is_window_live("picture:0"));

        input(&serde_json::json!({ "live": { "id": "mounted", "active": true } }));
        assert!(is_window_live("mounted"));
        input(&serde_json::json!({ "live": { "id": "mounted", "active": false } }));
        assert!(!is_window_live("mounted"));
    }

    #[test]
    fn scale_only_viewport_is_clean_noop_on_linux() {
        assert_eq!(
            core::parse_viewport_request(&serde_json::json!({
                "id": "mounted",
                "scale": 4.0,
                "maxPixels": 4096.0
            })),
            Some(core::DesignViewportRequest::ScaleOnly {
                scale: 4.0,
                max_pixels: 4096.0,
            })
        );
        input(&serde_json::json!({
            "viewport": { "id": "mounted", "scale": 4.0, "maxPixels": 4096.0 }
        }));
    }
}

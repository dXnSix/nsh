//! Design mode on Windows (dev hosts): the platform's part of `nsh/design`
//! (`nsh_core::runtime::design`, which keeps the connection to the tool
//! and its protocol, `docs/dev/design-mode.md`). A tool draws the app's
//! windows in its own (DirectComposition or DWM thumbnails), so each window's
//! `surface` line carries its `HWND` (`"hwnd"`) and, once its swap chain is
//! made, its shared DirectComposition surface handle (`"surface"`) and owning
//! process id (`"pid"`). The tool listens on the
//! loopback address (`NSH_DESIGN_SOCKET=tcp:127.0.0.1:<port>`) and gives
//! the run a token the hello carries (`NSH_DESIGN_TOKEN`).
//!
//! **Out of sight.** The app's main window never shows, and its own windows
//! stay hidden (`WS_VISIBLE == 0`, `DWMWA_CLOAK = 1`, `WS_EX_NOREDIRECTIONBITMAP`)
//! until Studio activates live compositing (`live: { active: true }`), at which
//! point only the active live window shows off-screen beside the virtual screen:
//! the window procedure keeps it there ([`window_message`]), not a timer. Each
//! gets the tool-window and no-activate styles before it first shows (no taskbar
//! button, no place in the window switcher, never the foreground window); every
//! `WM_WINDOWPOSCHANGING` of one, the one that changes its size included,
//! puts its whole rectangle beside the virtual screen (the union of every
//! display's), left of it where its origin stays in the range Windows keeps,
//! else right of it ([`out_of_sight`]); `WM_DISPLAYCHANGE` places them all
//! again. A window lays out at its content's size, which may be far larger than
//! a display; what its swap chain presents is cut to the device's largest
//! texture ([`crate::gfx::presentable`]), its pictures being drawn apart.
//! Window state reports to the tool are purely event-driven ([`report_now`])
//! with zero background polling when idle.
//!
//! **Pictures** (`design.settled`, `design.picture`): [`crate::picture`].
//!
//! **Input** from the tool goes through the handlers the windows' messages
//! go through ([`crate::input`], as the test agent's does), in the window
//! it names: a key as the same key event a real press gives, then its text
//! as the characters `TranslateMessage` would make ([`key`]). The
//! connection's thread hands it to the UI thread
//! ([`crate::window::UiThread`]). When the tool's connection closes, the
//! host ends; the dev session ends with it.

use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, HashSet},
    rc::Rc,
    sync::Mutex,
    time::Duration,
};

use nsh_core::{
    NodeId,
    runtime::design::{self as core, DesignWindow},
};
use serde_json::Value;
use windows::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
    UI::{
        HiDpi::AdjustWindowRectExForDpi,
        WindowsAndMessaging::{
            GWL_EXSTYLE, GWL_STYLE, GetClientRect, GetSystemMetrics, GetWindowLongPtrW,
            GetWindowLongW, GetWindowRect, IsWindow, IsWindowVisible, MINMAXINFO,
            SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, STYLESTRUCT, SWP_FRAMECHANGED, SWP_NOACTIVATE,
            SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW, SetWindowLongPtrW, SetWindowPos,
            WINDOW_EX_STYLE, WINDOW_STYLE, WINDOWPOS, WM_DISPLAYCHANGE, WM_GETMINMAXINFO,
            WM_STYLECHANGING, WM_WINDOWPOSCHANGING, WS_EX_APPWINDOW, WS_EX_NOACTIVATE,
            WS_EX_TOOLWINDOW,
        },
    },
};

use crate::{
    input::{KeyEvent, Modifiers, PointerKind, WheelEvent},
    surface::Surface,
    view::NshView,
    window::UiThread,
};

/// How far left of the virtual screen a design window is kept, in pixels.
const MARGIN: i32 = 200;

/// The largest a design window may be sized, a side in pixels: past any
/// content laid out at the natural-size limit at any scale. The system's
/// own ceiling (about the virtual screen's size) would cut it.
const LARGEST: i32 = 1 << 20;

thread_local! {
    /// Whether the host is in design mode (the UI thread's).
    static ACTIVE: Cell<bool> = const { Cell::new(false) };
    /// The app's own windows by the id they opened with: their root node.
    static NAMED: RefCell<HashMap<String, NodeId>> = RefCell::new(HashMap::new());
    /// Design windows currently uncloaked for live interactive compositing
    /// (`MOUNT_WINDOW` only; starts empty so `"mounted"` opens cloaked).
    static LIVE_WINDOWS: RefCell<HashSet<String>> = RefCell::new(HashSet::new());
    /// The native windows kept out of sight ([`window_message`]), the main
    /// one aside.
    static KEPT: RefCell<Vec<isize>> = const { RefCell::new(Vec::new()) };
    /// The virtual screen a test stands in, in place of the system's
    /// ([`stand_in_screen`]).
    static SCREEN: Cell<Option<RECT>> = const { Cell::new(None) };
    /// The pointer buttons the tool holds down.
    static HELD: Cell<u8> = const { Cell::new(0) };
    /// Whether a one-shot retired-swap-chain GC timer is currently armed.
    static RETIRED_GC_SCHEDULED: Cell<bool> = const { Cell::new(false) };
    /// Optional test trace recording live-activation sync steps in order.
    #[cfg(test)]
    static LIVE_SYNC_TRACE: RefCell<Option<Vec<&'static str>>> = const { RefCell::new(None) };
}

#[cfg(test)]
pub(crate) fn record_live_sync_step(step: &'static str) {
    LIVE_SYNC_TRACE.with_borrow_mut(|trace| {
        if let Some(steps) = trace.as_mut() {
            steps.push(step);
        }
    });
}

#[cfg(test)]
pub(crate) fn set_live_sync_trace(trace: Option<Vec<&'static str>>) -> Option<Vec<&'static str>> {
    LIVE_SYNC_TRACE.with_borrow_mut(|slot| std::mem::replace(slot, trace))
}

#[cfg(test)]
pub(crate) fn set_active_for_test(active: bool) -> bool {
    ACTIVE.replace(active)
}

#[cfg(test)]
pub(crate) fn set_window_live_for_test(id: &str, active: bool) {
    set_window_live(id, active);
}

/// Thread-safe mirror of HWNDs currently in [`LIVE_WINDOWS`], read by the
/// `nsh-ticker` worker thread before calling `DwmFlush`.
static LIVE_HWNDS: Mutex<Option<HashSet<isize>>> = Mutex::new(None);

fn set_hwnd_live(hwnd: HWND, live: bool) {
    let key = hwnd.0 as isize;
    if key == 0 {
        return;
    }
    let mut guard = LIVE_HWNDS.lock().unwrap_or_else(|e| e.into_inner());
    let set = guard.get_or_insert_with(HashSet::new);
    if live {
        set.insert(key);
    } else {
        set.remove(&key);
    }
}

/// Whether design window `id` is an offscreen picture-pool window (`picture:*`)
/// that must never allocate compositor resources or enter [`LIVE_WINDOWS`].
pub(crate) fn is_pool_window(id: &str) -> bool {
    id.starts_with("picture:")
}

/// Whether design window `id` is currently active for live compositing.
pub(crate) fn is_window_live(id: &str) -> bool {
    LIVE_WINDOWS.with_borrow(|live| live.contains(id))
}

/// Whether dialog root `node` belongs to a non-pool design window permitted to
/// allocate DirectComposition resources when live or hosting composed items.
pub(crate) fn is_mountable_node(node: NodeId) -> bool {
    NAMED.with_borrow(|named| {
        named
            .iter()
            .any(|(id, &n)| n == node && !is_pool_window(id))
    })
}

/// Whether dialog root `node` belongs to a design window currently marked
/// live in [`LIVE_WINDOWS`].
pub(crate) fn is_node_live(node: NodeId) -> bool {
    NAMED.with_borrow(|named| {
        LIVE_WINDOWS.with_borrow(|live| live.iter().any(|id| named.get(id.as_str()) == Some(&node)))
    })
}

/// Whether `hwnd` belongs to a design window currently marked live (callable
/// from any thread, including `nsh-ticker`).
pub(crate) fn is_hwnd_live(hwnd: isize) -> bool {
    LIVE_HWNDS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .is_some_and(|set| set.contains(&hwnd))
}

/// Whether the app runs in a design tool ([`start`] connected).
pub(crate) fn active() -> bool {
    ACTIVE.get()
}

/// Window `root` opened as `id`, by which the tool names it, in native
/// window `hwnd`, which has not shown yet: kept out of sight and cloaked
/// unless `id` is a non-pool window already marked live.
pub(crate) fn name_window(id: &str, root: NodeId, hwnd: HWND) {
    NAMED.with_borrow_mut(|named| named.insert(id.to_owned(), root));
    let live = !is_pool_window(id) && is_window_live(id);
    set_hwnd_live(hwnd, live);
    crate::gfx::set_cloaked(hwnd, !live);
    keep(hwnd);
}

/// Starts design mode when a tool started the app (`NSH_DESIGN_SOCKET`):
/// the connection, the pictures and the windows' report. Called once on the
/// UI thread before the app runs.
pub(crate) fn start() {
    let Some(endpoint) = core::endpoint() else {
        return;
    };
    let ui = UiThread::current();
    let hooks = core::DesignHooks {
        input: Box::new(move |message| ui.invoke(move || input(&message))),
        // The tool went: nothing shows the app any more.
        closed: Box::new(|| std::process::exit(0)),
    };
    if !core::connect(endpoint, hooks) {
        return;
    }
    ACTIVE.set(true);
    // Nothing of the app activates a window or takes the foreground: its
    // windows show without activating, and the one that would have the
    // keyboard is kept by the app ([`crate::window::run_in_background`]).
    crate::window::run_in_background();
    crate::picture::install(ui);
    // Initial empty report; all subsequent updates are event-driven via
    // `report_now()` / `schedule_retired_swap_gc()` (zero idle wakeups).
    ui.invoke(tick);
}

/// The window the tool calls `id`: the surface showing it, its root view
/// and its native window.
pub(crate) fn window(id: &str) -> Option<(Rc<Surface>, NshView, HWND)> {
    let root = NAMED.with_borrow(|named| named.get(id).copied())?;
    Surface::all().into_iter().find_map(|surface| {
        let hwnd = crate::app_window::hwnd_of(&surface, root)?;
        let view = crate::app_window::root_view(&surface, root)?;
        Some((surface, view, hwnd))
    })
}

/// The app's surface (one per process for a standalone app) and the root
/// of window `id`.
fn find(id: &str) -> Option<(Rc<Surface>, NodeId)> {
    let root = NAMED.with_borrow(|named| named.get(id).copied())?;
    Surface::all()
        .into_iter()
        .find(|s| crate::app_window::hwnd_of(s, root).is_some())
        .map(|s| (s, root))
}

/// Points per pixel of `hwnd`'s display.
fn scale(hwnd: HWND) -> f64 {
    f64::from(crate::window::dpi(hwnd)) / 96.0
}

/// The virtual screen: the bounds of every display, or what a test stands
/// in for it ([`stand_in_screen`]).
fn screen() -> RECT {
    if let Some(rect) = SCREEN.get() {
        return rect;
    }
    use windows::Win32::UI::WindowsAndMessaging::{SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN};
    // SAFETY: plain queries.
    unsafe {
        let (x, y) = (
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
        );
        RECT {
            left: x,
            top: y,
            right: x + GetSystemMetrics(SM_CXVIRTUALSCREEN),
            bottom: y + GetSystemMetrics(SM_CYVIRTUALSCREEN),
        }
    }
}

/// Stands `rect` in for the virtual screen (`None`: the system's again),
/// as a display change would make it, until `WM_DISPLAYCHANGE` places the
/// windows for it: a test's ([`crate::dev`]).
pub(crate) fn stand_in_screen(rect: Option<RECT>) {
    SCREEN.set(rect);
}

/// The range a window's origin may lie in, a coordinate in pixels:
/// Windows puts an origin outside it at its end (a window asked at x =
/// -52,000 lands at -32,768), as the 16 bits of `WM_MOVE` hold it.
const ORIGINS: std::ops::RangeInclusive<i32> = -32_768..=32_767;

/// Where a window `size` pixels large (outer) is out of sight: its top
/// left corner, by [`MARGIN`] left of the virtual screen, else right of it,
/// below it or above it, the first of them whose origin Windows keeps
/// ([`ORIGINS`]). A window may be far larger than the displays (16,384
/// points at 300 % are 49,152 pixels), and left of them its origin would
/// be cut to -32,768, bringing it back onto them.
fn out_of_sight(size: (i32, i32)) -> (i32, i32) {
    place_beside(screen(), size)
}

/// [`out_of_sight`] for virtual screen `screen`.
fn place_beside(screen: RECT, size: (i32, i32)) -> (i32, i32) {
    let (w, h) = (size.0.max(0), size.1.max(0));
    [
        (screen.left - w - MARGIN, screen.top),
        (screen.right + MARGIN, screen.top),
        (screen.left, screen.bottom + MARGIN),
        (screen.left, screen.top - h - MARGIN),
    ]
    .into_iter()
    .find(|(x, y)| ORIGINS.contains(x) && ORIGINS.contains(y))
    // Displays reaching both ends of the coordinates: right of them, as
    // far as an origin goes.
    .unwrap_or((
        *ORIGINS.end(),
        screen.top.clamp(*ORIGINS.start(), *ORIGINS.end()),
    ))
}

/// Keeps `hwnd`, a window of the app's own not shown yet, out of sight: its
/// styles now, and its place from its next position change on.
pub(crate) fn keep(hwnd: HWND) {
    let key = hwnd.0 as isize;
    KEPT.with_borrow_mut(|kept| {
        if !kept.contains(&key) {
            kept.push(key);
        }
    });
    // SAFETY: plain calls on a window of this thread. Setting the styles
    // sends `WM_STYLECHANGING`, which keeps them ([`window_message`]), and
    // the move sends `WM_WINDOWPOSCHANGING`, which places it.
    unsafe {
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, unseen_style(ex) as isize);
        let _ = SetWindowPos(
            hwnd,
            None,
            0,
            0,
            0,
            0,
            SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
        );
    }
}

/// Extended style `ex` of a window kept out of sight: a tool window (no
/// taskbar button, not in the window switcher) that never activates.
fn unseen_style(ex: u32) -> u32 {
    (ex | WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0) & !WS_EX_APPWINDOW.0
}

/// Whether `hwnd` is one of the windows kept out of sight.
fn kept(hwnd: HWND) -> bool {
    let key = hwnd.0 as isize;
    KEPT.with_borrow(|kept| kept.contains(&key))
}

/// Places every window kept out of sight again (the displays changed).
fn place_all() {
    let kept: Vec<isize> = KEPT.with_borrow_mut(|kept| {
        // SAFETY: a plain query; a handle that is no window answers false.
        kept.retain(|&h| unsafe { IsWindow(Some(HWND(h as *mut _))) }.as_bool());
        kept.clone()
    });
    let main = Surface::all().into_iter().map(|s| s.hwnd().0 as isize);
    for key in kept.into_iter().chain(main) {
        // SAFETY: plain calls on windows of this thread; the move sends
        // `WM_WINDOWPOSCHANGING`, which places it.
        let _ = unsafe {
            SetWindowPos(
                HWND(key as *mut _),
                None,
                0,
                0,
                0,
                0,
                SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
            )
        };
    }
}

/// Design mode's part of the window procedure of `hwnd` (`main`: the
/// surface's own window) before the rest of it: `Some` when it handled
/// `msg` itself. A window kept out of sight keeps its styles
/// (`WM_STYLECHANGING`) and its place (`WM_WINDOWPOSCHANGING`, the one that
/// changes its size included: its rectangle never lies on a display), may be
/// as large as its content (`WM_GETMINMAXINFO`), and the main window never
/// shows. `WM_DISPLAYCHANGE` places them all again.
pub(crate) fn window_message(
    hwnd: HWND,
    main: bool,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> Option<LRESULT> {
    if !active() {
        return None;
    }
    if msg == WM_DISPLAYCHANGE {
        place_all();
        return None;
    }
    let own = kept(hwnd);
    if !own && !main {
        return None;
    }
    match msg {
        WM_WINDOWPOSCHANGING => {
            // SAFETY: `lparam` is the change's WINDOWPOS, which the window
            // procedure may change.
            let pos = unsafe { &mut *(lparam.0 as *mut WINDOWPOS) };
            if main {
                // The main window shows nothing a tool draws.
                pos.flags &= !SWP_SHOWWINDOW;
            }
            pos.flags |= SWP_NOACTIVATE;
            let size = if pos.flags.contains(SWP_NOSIZE) {
                let mut rect = RECT::default();
                // SAFETY: a query with a local out value.
                let _ = unsafe { GetWindowRect(hwnd, &mut rect) };
                (rect.right - rect.left, rect.bottom - rect.top)
            } else {
                (pos.cx, pos.cy)
            };
            (pos.x, pos.y) = out_of_sight(size);
            pos.flags &= !SWP_NOMOVE;
            None
        }
        WM_STYLECHANGING if wparam.0 as i32 == GWL_EXSTYLE.0 => {
            // SAFETY: `lparam` is the change's STYLESTRUCT, which the window
            // procedure may change.
            let style = unsafe { &mut *(lparam.0 as *mut STYLESTRUCT) };
            style.styleNew = unseen_style(style.styleNew);
            None
        }
        WM_GETMINMAXINFO if own => {
            // SAFETY: `lparam` is the window's MINMAXINFO.
            let info = unsafe { &mut *(lparam.0 as *mut MINMAXINFO) };
            // As small and as large as its content: neither the system's
            // smallest window nor the size of the displays.
            info.ptMinTrackSize = POINT { x: 1, y: 1 };
            info.ptMaxTrackSize = POINT {
                x: LARGEST,
                y: LARGEST,
            };
            Some(LRESULT(0))
        }
        _ => None,
    }
}

/// Tells the tool at once when a window's shared surface, size, live state,
/// or presented viewport changed (event-driven, zero background polling).
pub(crate) fn report_now() {
    tick();
}

/// Schedules a single coalesced one-shot timer to release retired design-mode
/// swap chains after their grace window, re-arming only if newer retired swap
/// chains remain (zero timers or wakeups while idle).
pub(crate) fn schedule_retired_swap_gc() {
    if RETIRED_GC_SCHEDULED.replace(true) {
        return;
    }
    crate::input::after_precise(Duration::from_millis(420), run_retired_swap_gc);
}

fn run_retired_swap_gc() {
    RETIRED_GC_SCHEDULED.set(false);
    let mut any_remaining = false;
    for surface in Surface::all() {
        if crate::app_window::gc_retired_swaps(&surface) {
            any_remaining = true;
        }
    }
    if any_remaining {
        schedule_retired_swap_gc();
    }
}

/// A window [`tick`] reports: what it shows, its extra handles, the
/// live viewport it presents, and any open `beyond_root` overlay popups.
type Shown = (
    DesignWindow,
    Vec<(&'static str, u64)>,
    Option<core::DesignViewport>,
    Vec<core::DesignPopup>,
);

/// Tells the tool what the app's windows show: those visible, with their
/// handles (including their shared DirectComposition surface handle and
/// owning process id once their swap chain exists), content sizes, any
/// cropped/scaled live viewport currently presented, and any open
/// `beyond_root` overlay popups.
fn tick() {
    #[cfg(test)]
    record_live_sync_step("report");
    let mut shown: Vec<Shown> = Vec::new();
    let named: Vec<(String, NodeId)> =
        NAMED.with_borrow(|named| named.iter().map(|(k, v)| (k.clone(), *v)).collect());
    let pid = u64::from(std::process::id());
    for surface in Surface::all() {
        let _ = crate::app_window::gc_retired_swaps(&surface);
        for (id, root) in &named {
            if !is_window_live(id) {
                continue;
            }
            let Some(hwnd) = crate::app_window::hwnd_of(&surface, *root) else {
                continue;
            };
            // SAFETY: plain call.
            if !unsafe { IsWindowVisible(hwnd) }.as_bool() {
                continue;
            }
            let mut rect = RECT::default();
            // SAFETY: plain call.
            let _ = unsafe { GetClientRect(hwnd, &mut rect) };
            let s = scale(hwnd);
            let reported_scale = crate::app_window::presented_scale_of(&surface, *root)
                .map(f64::from)
                .unwrap_or(s);
            let extra = match crate::app_window::shared_surface_of(&surface, *root) {
                Some(h) => vec![("surface", h.0 as usize as u64), ("pid", pid)],
                None => Vec::new(),
            };
            let viewport = crate::app_window::presented_viewport_of(&surface, *root);
            let popups = crate::popup::design_popups_of(&surface, *root);
            shown.push((
                DesignWindow {
                    id: id.clone(),
                    handle: ("hwnd", hwnd.0 as isize as u64),
                    size: nsh_core::geometry::size(
                        nsh_core::geometry::Points((f64::from(rect.right - rect.left) / s) as f32),
                        nsh_core::geometry::Points((f64::from(rect.bottom - rect.top) / s) as f32),
                    ),
                    scale: reported_scale,
                },
                extra,
                viewport,
                popups,
            ));
        }
    }
    // Windows that went: forgotten.
    let surfaces = Surface::all();
    NAMED.with_borrow_mut(|named| {
        named.retain(|_, root| {
            surfaces
                .iter()
                .any(|s| crate::app_window::hwnd_of(s, *root).is_some())
        })
    });
    KEPT.with_borrow_mut(|kept| {
        // SAFETY: a plain query; a handle that is no window answers false.
        kept.retain(|&h| unsafe { IsWindow(Some(HWND(h as *mut _))) }.as_bool())
    });
    if let Some(set) = LIVE_HWNDS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_mut()
    {
        // SAFETY: a plain query; a handle that is no window answers false.
        set.retain(|&h| unsafe { IsWindow(Some(HWND(h as *mut _))) }.as_bool());
    }
    let entries: Vec<core::ReportedWindowWithPopups<'_>> = shown
        .iter()
        .map(|(w, extra, vp, popups)| (w, extra.as_slice(), *vp, popups.as_slice()))
        .collect();
    core::report_with_viewport_and_popups(&entries);
}

fn set_window_live(id: &str, active: bool) {
    if id.is_empty() || is_pool_window(id) {
        if !active {
            LIVE_WINDOWS.with_borrow_mut(|live| {
                live.remove(id);
            });
        }
        return;
    }
    if active {
        LIVE_WINDOWS.with_borrow_mut(|live| {
            live.insert(id.to_owned());
        });
        let reported = if let Some((surface, root)) = find(id) {
            if let Some(hwnd) = crate::app_window::hwnd_of(&surface, root) {
                set_hwnd_live(hwnd, true);
            }
            crate::app_window::activate_design_live(&surface, root)
        } else {
            false
        };
        if !reported {
            tick();
        }
    } else {
        LIVE_WINDOWS.with_borrow_mut(|live| {
            live.remove(id);
        });
        if let Some((surface, root)) = find(id) {
            if let Some(hwnd) = crate::app_window::hwnd_of(&surface, root) {
                set_hwnd_live(hwnd, false);
            }
            crate::app_window::deactivate_design_live(&surface, root);
        }
        tick();
    }
}

pub(crate) fn input(message: &Value) {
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
    let Some((surface, root)) = find(body["id"].as_str().unwrap_or("")) else {
        return;
    };
    let n = |name: &str| body[name].as_f64().unwrap_or(0.0) as f32;
    // The surface's input picks views in that window's root.
    let _root = crate::app_window::enter(&surface, root);
    match kind {
        "pointer" => {
            let raw_kind = body["kind"].as_str().unwrap_or("");
            let (kind, held) = match raw_kind {
                "down" => (PointerKind::Down, 1),
                "up" => (PointerKind::Up, 0),
                "drag" => (PointerKind::Move, 1),
                "leave" => (PointerKind::Move, 0),
                _ => (PointerKind::Move, HELD.get()),
            };
            HELD.set(held);
            let (x, y) = if raw_kind == "leave" {
                (-10_000.0, -10_000.0)
            } else {
                (n("x"), n("y"))
            };
            crate::synth::pointer(&surface, kind, x, y, 0, held);
        }
        "wheel" => crate::input::wheel(
            &surface,
            WheelEvent {
                x: n("x"),
                y: n("y"),
                dx: n("dx"),
                dy: n("dy"),
                precise: true,
                modifiers: Modifiers::default(),
                time: surface.clock(),
            },
        ),
        "key" => key(&surface, body),
        "viewport" => {
            let viewport = core::parse_viewport_request(body);
            crate::app_window::set_design_viewport(&surface, root, viewport);
        }
        _ => {
            if let Some(hwnd) = crate::app_window::hwnd_of(&surface, root) {
                resize(hwnd, n("width").max(1.0), n("height").max(1.0));
                if is_hwnd_live(hwnd.0 as isize) {
                    report_now();
                }
            }
        }
    }
}

/// Resizes `hwnd` so that its client area is `w` x `h` points.
fn resize(hwnd: HWND, w: f32, h: f32) {
    let dpi = crate::window::dpi(hwnd);
    let s = dpi as f32 / 96.0;
    let (pw, ph) = crate::window_state::content_pixels(w, h, s);
    let mut rect = RECT {
        left: 0,
        top: 0,
        right: pw,
        bottom: ph,
    };
    // SAFETY: plain calls on a window of this thread.
    unsafe {
        let style = WINDOW_STYLE(GetWindowLongW(hwnd, GWL_STYLE) as u32);
        let ex = WINDOW_EX_STYLE(GetWindowLongW(hwnd, GWL_EXSTYLE) as u32);
        let _ = AdjustWindowRectExForDpi(&mut rect, style, false, ex, dpi);
        let _ = SetWindowPos(
            hwnd,
            None,
            0,
            0,
            rect.right - rect.left,
            rect.bottom - rect.top,
            SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
        );
    }
}

/// A key as the DOM names it (`"Enter"`, `"a"`, `"!"`), as a real press
/// gives it: its virtual key on the US layout (none for a character no key
/// of it types), and the text `TranslateMessage` would make of it. `None`
/// for a name it does not give.
fn virtual_key(name: &str) -> Option<(u16, Option<String>)> {
    let named = |vk: u16| Some((vk, None));
    match name {
        "Enter" => Some((0x0D, Some("\r".into()))),
        "Tab" => Some((0x09, Some("\t".into()))),
        " " => Some((0x20, Some(" ".into()))),
        "Backspace" => named(0x08),
        "Escape" => named(0x1B),
        "PageUp" => named(0x21),
        "PageDown" => named(0x22),
        "End" => named(0x23),
        "Home" => named(0x24),
        "ArrowLeft" => named(0x25),
        "ArrowUp" => named(0x26),
        "ArrowRight" => named(0x27),
        "ArrowDown" => named(0x28),
        "Delete" => named(0x2E),
        _ => {
            if let Some(n) = name
                .strip_prefix('F')
                .and_then(|n| n.parse::<u16>().ok())
                .filter(|n| (1..=12).contains(n) && name.len() <= 3)
            {
                return named(0x6F + n);
            }
            let mut chars = name.chars();
            let c = chars.next()?;
            if chars.next().is_some() {
                return None;
            }
            Some((us_key(c).unwrap_or(0), Some(name.to_owned())))
        }
    }
}

/// The US layout's key that types `c`, with Shift or without (`a` and `A`
/// the A key, `!` the 1 key): `None` for a character none types.
fn us_key(c: char) -> Option<u16> {
    use nsh_core::keymap::{Key, shifted};
    if !c.is_ascii_graphic() {
        return None;
    }
    Key::Char(c.to_ascii_lowercase()).virtual_key().or_else(|| {
        (b'!'..=b'~')
            .map(char::from)
            .find(|&base| base != c && shifted(base) == c)
            .and_then(|base| Key::Char(base).virtual_key())
    })
}

/// A key going down or up, as a real press: the key event, then, going
/// down, the text it types where nothing took the key and neither Control
/// nor Alt is held.
fn key(surface: &Rc<Surface>, k: &Value) {
    let name = k["key"].as_str().unwrap_or("");
    let Some((vk, text)) = virtual_key(name) else {
        log::debug!(target: "nsh::design", "a design tool's key {name:?} is none a keyboard gives; dropped");
        return;
    };
    let held = |name: &str| k[name].as_bool().unwrap_or(false);
    let modifiers = Modifiers {
        shift: held("shift"),
        ctrl: held("control"),
        alt: held("alt"),
        meta: held("meta"),
    };
    let down = k["down"].as_bool().unwrap_or(true);
    let handled = vk != 0
        && crate::input::key(
            surface,
            KeyEvent {
                vk,
                down,
                repeat: held("repeat"),
                modifiers,
                scan: 0,
                extended: false,
                sys: modifiers.alt,
                translated: false,
                time: None,
            },
        );
    if down
        && !handled
        && !modifiers.ctrl
        && !modifiers.alt
        && let Some(text) = text
    {
        crate::text_input::char_input(surface, &text);
    }
}

#[cfg(test)]
pub(crate) struct TestDesignGuard {
    prev_active: bool,
}

#[cfg(test)]
impl TestDesignGuard {
    pub(crate) fn enter() -> Self {
        let prev_active = ACTIVE.replace(true);
        NAMED.with_borrow_mut(HashMap::clear);
        LIVE_WINDOWS.with_borrow_mut(HashSet::clear);
        KEPT.with_borrow_mut(Vec::clear);
        Self { prev_active }
    }
}

#[cfg(test)]
impl Drop for TestDesignGuard {
    fn drop(&mut self) {
        ACTIVE.set(self.prev_active);
        NAMED.with_borrow_mut(HashMap::clear);
        LIVE_WINDOWS.with_borrow_mut(HashSet::clear);
        KEPT.with_borrow_mut(Vec::clear);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Offscreen pool windows (`picture:0..3`) never allocate composition or
    /// swap-chain resources and stay `DWMWA_CLOAK`ed; `MOUNT_WINDOW` starts
    /// cloaked with zero swap chain, uncloaks and populates `shared_surface_of`
    /// synchronously on `{"live":{"id":"mounted","active":true}}`, and
    /// re-cloaks + retires any cropped viewport on `active: false`.
    #[test]
    fn pool_windows_stay_cloaked_and_mounted_toggles_live_surface() {
        use nsh_core::{
            Points, Size, ViewKind,
            desktop::{DesktopCommand, OpenWindow, WindowAttributes, WindowKind, WindowOptions},
        };

        if crate::gfx::get().is_err() {
            return;
        }
        let _design = TestDesignGuard::enter();
        let app = crate::app::AppView::new(
            None,
            crate::app::AppOptions {
                size: (120, 80),
                skip_taskbar: true,
                ..Default::default()
            },
        )
        .unwrap();
        let surface = app.surface().clone();

        let open_design_window = |node_id: NodeId, design_id: &str| {
            let root = NshView::new(node_id, ViewKind::Modal);
            root.insert_before(&surface.root, None);
            let child = NshView::new(node_id + 100, ViewKind::View);
            child.state_mut().frame = crate::geom::rect(0.0, 0.0, 80.0, 60.0);
            child.state_mut().style.background_color = nsh_core::Color::rgba(40, 120, 240, 255);
            child.insert_before(&root, None);

            let mut attributes = WindowAttributes::default();
            attributes.transparent = Some(true);
            attributes.taskbar = Some(false);
            attributes.activate = Some(false);
            attributes.shadow = Some(false);
            let mut options = WindowOptions::new(design_id);
            options.kind = WindowKind::Normal;
            options.default_size = Some(Size::new(Points(160.0), Points(120.0)));
            options.attributes = attributes;
            let mut open = OpenWindow::default();
            open.options = options;
            crate::app_window::command(
                &surface,
                node_id,
                Some(&root),
                &DesktopCommand::OpenWindow(Box::new(open)),
            );
            let hwnd = crate::app_window::hwnd_of(&surface, node_id).expect("opened HWND");
            // Trigger first_show as `WM_NSH_SHOW` does.
            let _ = crate::app_window::handle(
                &surface,
                node_id,
                hwnd,
                crate::window::WM_NSH_SHOW,
                WPARAM(0),
                LPARAM(0),
            );
            hwnd
        };

        let pic_id: NodeId = 10;
        let mount_id: NodeId = 20;
        let aux_id: NodeId = 30;
        let pic_hwnd = open_design_window(pic_id, "picture:0");
        let mount_hwnd = open_design_window(mount_id, core::MOUNT_WINDOW);
        let aux_hwnd = open_design_window(aux_id, "aux");

        // Pool window: hidden (WS_VISIBLE == 0), cloaked, no redirection bitmap,
        // no DirectComposition, no shared surface, never paintable or driving vsync.
        assert!(
            unsafe { !IsWindowVisible(pic_hwnd).as_bool() },
            "picture:0 must never be WS_VISIBLE in DWM"
        );
        assert_ne!(
            unsafe { GetWindowLongPtrW(pic_hwnd, GWL_EXSTYLE) as u32 }
                & windows::Win32::UI::WindowsAndMessaging::WS_EX_NOREDIRECTIONBITMAP.0,
            0,
            "picture:0 must carry WS_EX_NOREDIRECTIONBITMAP"
        );
        assert!(
            !crate::gfx::composed(pic_hwnd),
            "picture:0 must be DWMWA_CLOAKed"
        );
        assert!(!crate::window::is_paintable(pic_hwnd));
        assert!(crate::app_window::compose(&surface, pic_id).is_err());
        assert!(crate::app_window::shared_surface_of(&surface, pic_id).is_none());
        assert!(crate::app_window::presented_size(&surface, pic_hwnd).is_none());
        assert!(!crate::window::window_drives_vsync(pic_hwnd, false, true));

        // Non-`MOUNT_WINDOW` design window (`aux`): starts hidden & cloaked with zero
        // swap chain, then lazily attaches `Composition` + shared surface on `live: true`.
        assert!(!is_window_live("aux"));
        assert!(unsafe { !IsWindowVisible(aux_hwnd).as_bool() });
        assert!(!crate::gfx::composed(aux_hwnd));
        assert!(!crate::window::is_paintable(aux_hwnd));
        assert!(crate::app_window::shared_surface_of(&surface, aux_id).is_none());
        input(&serde_json::json!({ "live": { "id": "aux", "active": true } }));
        assert!(is_window_live("aux"));
        assert!(unsafe { IsWindowVisible(aux_hwnd).as_bool() });
        assert!(crate::gfx::composed(aux_hwnd));
        assert!(crate::app_window::shared_surface_of(&surface, aux_id).is_some());
        input(&serde_json::json!({ "live": { "id": "aux", "active": false } }));
        assert!(!is_window_live("aux"));
        assert!(unsafe { !IsWindowVisible(aux_hwnd).as_bool() });
        assert!(!crate::gfx::composed(aux_hwnd));
        assert!(crate::app_window::shared_surface_of(&surface, aux_id).is_none());

        // Attempting to mark a pool window live is ignored.
        input(&serde_json::json!({ "live": { "id": "picture:0", "active": true } }));
        assert!(!is_window_live("picture:0"));
        assert!(unsafe { !IsWindowVisible(pic_hwnd).as_bool() });
        assert!(!crate::gfx::composed(pic_hwnd));
        assert!(crate::app_window::shared_surface_of(&surface, pic_id).is_none());

        // Mounted window starts hidden & cloaked with `live = false` and zero swap chain.
        assert!(!is_window_live(core::MOUNT_WINDOW));
        assert!(unsafe { !IsWindowVisible(mount_hwnd).as_bool() });
        assert!(
            !crate::gfx::composed(mount_hwnd),
            "mounted must start DWMWA_CLOAKed until live: true"
        );
        assert!(!crate::window::is_paintable(mount_hwnd));
        assert!(crate::app_window::shared_surface_of(&surface, mount_id).is_none());
        assert!(!crate::window::window_drives_vsync(mount_hwnd, false, true));

        // Transition to `active: true` shows, uncloaks, paints & commits synchronously,
        // and populates `shared_surface_of` immediately!
        input(&serde_json::json!({ "live": { "id": "mounted", "active": true } }));
        assert!(is_window_live(core::MOUNT_WINDOW));
        assert!(unsafe { IsWindowVisible(mount_hwnd).as_bool() });
        assert!(crate::gfx::composed(mount_hwnd));
        assert!(crate::window::window_drives_vsync(mount_hwnd, false, true));
        assert!(
            crate::app_window::shared_surface_of(&surface, mount_id).is_some(),
            "shared DirectComposition surface handle must exist synchronously after live: true"
        );
        assert!(
            crate::app_window::presented_scale_of(&surface, mount_id)
                .is_some_and(|s| s > 0.0 && s.is_finite()),
            "presented_scale_of must reflect the presented backing scale after live: true"
        );

        // Apply a cropped live viewport while live, then transition to `active: false`.
        input(&serde_json::json!({
            "viewport": { "id": "mounted", "x": 8.0, "y": 8.0, "width": 64.0, "height": 48.0, "scale": 2.0 }
        }));
        let _ = crate::app_window::handle(
            &surface,
            mount_id,
            mount_hwnd,
            crate::window::WM_NSH_PAINT,
            WPARAM(0),
            LPARAM(0),
        );
        assert!(crate::app_window::presented_viewport_of(&surface, mount_id).is_some());
        assert_eq!(
            crate::app_window::presented_scale_of(&surface, mount_id),
            Some(2.0),
            "presented_scale_of must track the viewport rasterization scale"
        );

        // Switch to uncropped `ScaleOnly`: presented_viewport clears to None,
        // presented_scale reflects requested scale, and logical resize at the
        // same effective scale reuses the shared swap-chain handle in place.
        input(&serde_json::json!({
            "viewport": { "id": "mounted", "scale": 4.0, "maxPixels": 4096.0 }
        }));
        let _ = crate::app_window::handle(
            &surface,
            mount_id,
            mount_hwnd,
            crate::window::WM_NSH_PAINT,
            WPARAM(0),
            LPARAM(0),
        );
        assert_eq!(
            crate::app_window::presented_viewport_of(&surface, mount_id),
            None,
            "ScaleOnly must remain uncropped (presented_viewport == None)"
        );
        assert_eq!(
            crate::app_window::presented_scale_of(&surface, mount_id),
            Some(4.0),
            "ScaleOnly must report effective rasterization scale via presented_scale_of"
        );
        let shared_before_resize = crate::app_window::shared_surface_of(&surface, mount_id)
            .expect("ScaleOnly swap chain must expose shared surface handle");

        // Grow logical size while staying under maxPixels: swap chain is resized
        // in place with zero handle retirement.
        input(&serde_json::json!({
            "resize": { "id": "mounted", "width": 220.0, "height": 150.0 }
        }));
        let _ = crate::app_window::handle(
            &surface,
            mount_id,
            mount_hwnd,
            crate::window::WM_NSH_PAINT,
            WPARAM(0),
            LPARAM(0),
        );
        assert_eq!(
            crate::app_window::presented_viewport_of(&surface, mount_id),
            None
        );
        assert_eq!(
            crate::app_window::presented_scale_of(&surface, mount_id),
            Some(4.0)
        );
        assert_eq!(
            crate::app_window::shared_surface_of(&surface, mount_id),
            Some(shared_before_resize),
            "logical resize at constant eff_scale must reuse shared DXGI swap chain in place"
        );

        // Tighter maxPixels clamps eff_scale below requested 4.0.
        input(&serde_json::json!({
            "viewport": { "id": "mounted", "scale": 4.0, "maxPixels": 440.0 }
        }));
        let _ = crate::app_window::handle(
            &surface,
            mount_id,
            mount_hwnd,
            crate::window::WM_NSH_PAINT,
            WPARAM(0),
            LPARAM(0),
        );
        assert_eq!(
            crate::app_window::presented_viewport_of(&surface, mount_id),
            None
        );
        let clamped_scale = crate::app_window::presented_scale_of(&surface, mount_id)
            .expect("clamped ScaleOnly must still report presented_scale");
        assert!(
            clamped_scale < 4.0,
            "tight maxPixels must clamp eff_scale below 4.0, got {clamped_scale}"
        );

        input(&serde_json::json!({ "live": { "id": "mounted", "active": false } }));
        assert!(!is_window_live(core::MOUNT_WINDOW));
        assert!(
            unsafe { !IsWindowVisible(mount_hwnd).as_bool() },
            "mounted must hide (WS_VISIBLE == 0) immediately on live: false"
        );
        assert!(
            !crate::gfx::composed(mount_hwnd),
            "mounted must re-cloak immediately on live: false"
        );
        assert!(!crate::window::is_paintable(mount_hwnd));
        assert!(!crate::window::window_drives_vsync(mount_hwnd, false, true));
        assert!(
            crate::app_window::shared_surface_of(&surface, mount_id).is_none(),
            "shared swap chain must detach on live: false"
        );
        assert!(
            crate::app_window::presented_viewport_of(&surface, mount_id).is_none(),
            "cropped design viewport must clear on live: false"
        );
        assert!(
            crate::app_window::presented_scale_of(&surface, mount_id).is_none(),
            "presented scale must clear on live: false"
        );

        crate::app_window::close_all(&surface);
    }

    /// The keys a design tool sends map to the US layout's virtual keys, a
    /// character no key types to none, and other names to nothing.
    #[test]
    fn a_design_tools_keys_map_to_virtual_keys() {
        assert_eq!(virtual_key("a"), Some((0x41, Some("a".into()))));
        assert_eq!(virtual_key("A"), Some((0x41, Some("A".into()))));
        assert_eq!(virtual_key("!"), Some((0x31, Some("!".into()))));
        assert_eq!(virtual_key("?"), Some((0xBF, Some("?".into()))));
        assert_eq!(virtual_key("~"), Some((0xC0, Some("~".into()))));
        assert_eq!(virtual_key("F1"), Some((0x70, None)));
        assert_eq!(virtual_key("F12"), Some((0x7B, None)));
        assert_eq!(virtual_key("F13"), None);
        assert_eq!(virtual_key("PageDown"), Some((0x22, None)));
        assert_eq!(virtual_key("é"), Some((0, Some("é".into()))));
        assert_eq!(virtual_key("Hyper"), None);
        assert_eq!(virtual_key(""), None);
        for c in (b'!'..=b'~').map(char::from) {
            assert!(us_key(c).is_some(), "{c:?} has no key");
        }
    }

    /// A window is placed beside the displays where its origin stays in
    /// the range Windows keeps: left of them while it fits there, else
    /// right of them, and never on them.
    #[test]
    fn a_window_is_placed_where_its_origin_is_kept() {
        let screen = |left, right| RECT {
            left,
            top: 0,
            right,
            bottom: 1080,
        };
        let main = screen(0, 1920);
        assert_eq!(place_beside(main, (480, 360)), (-680, 0));
        // 16,384 points at 150 %, 200 %, 300 %.
        assert_eq!(place_beside(main, (24_576, 1500)), (-24_776, 0));
        assert_eq!(place_beside(main, (32_768, 2000)), (2120, 0));
        assert_eq!(place_beside(main, (49_152, 3000)), (2120, 0));
        // A display left of the main one.
        let wide = screen(-2560, 1920);
        assert_eq!(place_beside(wide, (32_768, 2000)), (2120, 0));
        assert_eq!(place_beside(wide, (480, 360)), (-3240, 0));
        for (screen, size) in [(main, (49_152, 3000)), (wide, (24_576, 1500))] {
            let (x, y) = place_beside(screen, size);
            assert!(ORIGINS.contains(&x) && ORIGINS.contains(&y));
            assert!(x + size.0 <= screen.left || x >= screen.right || y >= screen.bottom);
        }
    }
}

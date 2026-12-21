//! Design mode on macOS (dev hosts): the platform's part of `nsh/design`
//! (`nsh_core::runtime::design`, which keeps the connection to the tool
//! and its protocol). A tool draws the app's windows in its own through
//! Core Animation's `CALayerHost`, so each window's surface handle is its
//! layer's `CAContext` id (`"context"`).
//!
//! The app's main window stays hidden, and its own windows unseen:
//! transparent, click-through and still on screen, so that their display
//! links tick and animations run. The app has no Dock icon or menu bar and
//! no App Nap. Input from the tool is given to the views straight, as
//! AppKit gives it. When the tool's connection closes the app stops, with
//! the dev session that runs it (its process group). `NSH_DESIGN_ALPHA` (0
//! to 1) shows the windows, for looking at what the tool draws.
//!
//! Pictures (`design.settled`, `design.picture`): a window settles by the
//! core's rule ([`core::Settling`]) on what its surface applied and runs,
//! looked at every [`core::SETTLE_POLL`]; a picture waits until no batch
//! waits for a frame, and a frame more, and is drawn in process
//! ([`crate::picture`]) into the tool's file.

use std::{
    cell::{Cell, RefCell},
    collections::{HashSet, VecDeque},
    ffi::c_void,
    ptr::null_mut,
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicPtr, Ordering},
    },
};

use nsh_core::runtime::design::{self as core, DesignWindow};
use objc2::{MainThreadMarker, msg_send, rc::Retained, runtime::AnyObject};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSEvent, NSEventType, NSView, NSWindow,
};
use objc2_foundation::{NSPoint, NSProcessInfo, NSRect, NSSize, NSString};
use serde_json::Value;

/// Whether this host is in design mode (set once, at start).
static ACTIVE: AtomicBool = AtomicBool::new(false);

/// Whether the app runs in a design tool ([`start`] connected).
pub(crate) fn active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

/// A `CFRunLoopSourceContext` (version 0): only `perform` is used.
#[repr(C)]
struct SourceContext {
    version: isize,
    info: *mut c_void,
    unused: [*const c_void; 7],
    perform: extern "C" fn(*mut c_void),
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRunLoopGetMain() -> *mut c_void;
    fn CFRunLoopSourceCreate(
        allocator: *const c_void,
        order: isize,
        context: *mut SourceContext,
    ) -> *mut c_void;
    fn CFRunLoopAddSource(run_loop: *mut c_void, source: *mut c_void, mode: *const c_void);
    fn CFRunLoopSourceSignal(source: *mut c_void);
    fn CFRunLoopWakeUp(run_loop: *mut c_void);
    static kCFRunLoopCommonModes: *const c_void;
}

unsafe extern "C" {
    fn kill(pid: i32, signal: i32) -> i32;
}

/// The tool's input waiting for the main thread, and the run-loop source
/// that hands it over. A source in the common modes, not the main dispatch
/// queue: an AppKit control follows the mouse in a run loop of its own
/// inside `mouseDown:`, and that loop serves sources but not the dispatch
/// queue, so the drags and the release still get in.
static INBOX: Mutex<VecDeque<Value>> = Mutex::new(VecDeque::new());
static SOURCE: AtomicPtr<c_void> = AtomicPtr::new(null_mut());

/// Starts design mode when a tool started the app (`NSH_DESIGN_SOCKET`):
/// the connection, the input source and the windows' watch. Called once by
/// the host before the app runs.
pub(crate) fn start(mtm: MainThreadMarker) {
    let Some(endpoint) = core::endpoint() else {
        return;
    };
    // SAFETY: a source with a static perform function and no info, added
    // to the main run loop for the process's life, before the connection
    // can signal it.
    unsafe {
        let mut context = SourceContext {
            version: 0,
            info: null_mut(),
            unused: [std::ptr::null(); 7],
            perform: deliver,
        };
        let source = CFRunLoopSourceCreate(std::ptr::null(), 0, &raw mut context);
        CFRunLoopAddSource(CFRunLoopGetMain(), source, kCFRunLoopCommonModes);
        SOURCE.store(source, Ordering::SeqCst);
    }
    let hooks = core::DesignHooks {
        input: Box::new(|message| {
            INBOX
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push_back(message);
            // SAFETY: the source made above, never released.
            unsafe {
                CFRunLoopSourceSignal(SOURCE.load(Ordering::SeqCst));
                CFRunLoopWakeUp(CFRunLoopGetMain());
            }
        }),
        // The tool went (it quit, or closed the project): nothing shows the
        // app any more, so it stops with the dev session that runs it.
        closed: Box::new(|| {
            // SAFETY: SIGTERM to this process's own group.
            unsafe { kill(0, 15) };
        }),
    };
    if !core::connect(endpoint, hooks) {
        return;
    }
    core::set_picture_hooks(core::PictureHooks {
        settled: Box::new(|ask| {
            dispatch2::DispatchQueue::main().exec_async(move || {
                let start = std::time::Instant::now();
                match target(&ask.window).map(|(_, content, s)| {
                    let root = window_root_of(&content);
                    s.applied_for(root)
                }) {
                    Some(applied) => settle(ask, core::Settling::new(start, applied)),
                    None => {
                        let failure = no_window(&ask.window);
                        ask.reply.send(Err(failure));
                    }
                }
            });
        }),
        picture: Box::new(|ask| {
            dispatch2::DispatchQueue::main().exec_async(move || picture(ask, 0));
        }),
        picture_batch: Box::new(|ask| {
            dispatch2::DispatchQueue::main().exec_async(move || picture_batch(ask, 0));
        }),
    });
    ACTIVE.store(true, Ordering::Relaxed);
    treat_app(mtm);
    // Initial empty report; all subsequent updates are event-driven via
    // `report_now()` / `set_window_live` (zero idle wakeups so App Nap works).
    dispatch2::DispatchQueue::main().exec_async(tick);
}

/// Tells the tool at once when a design window opens, closes, resizes, or
/// changes live state (event-driven, zero idle polling).
pub(crate) fn report_now() {
    tick();
}

thread_local! {
    /// The windows already made unseen, by number.
    static TREATED: RefCell<HashSet<isize>> = RefCell::new(HashSet::new());
    /// Design windows (`MOUNT_WINDOW` only) currently ordered front unseen for
    /// live `CALayerHost` compositing; empty while idle so `WindowServer` sees
    /// zero level-25 all-Spaces windows and App Nap stays allowed.
    static LIVE_WINDOWS: RefCell<HashSet<String>> = RefCell::new(HashSet::new());
    /// App Nap suppression token (`NSActivityUserInitiated` without idle sleep
    /// prevention), held strictly while [`LIVE_WINDOWS`] is non-empty.
    static LIVE_ACTIVITY: RefCell<Option<Retained<AnyObject>>> = const { RefCell::new(None) };
    /// The view that took the press: drags and the release are its.
    static PRESSED: RefCell<Option<Retained<NSView>>> = const { RefCell::new(None) };
    /// The press has not returned: a control is following the mouse in a
    /// loop of its own, which takes the drags and the release from the
    /// app's event queue.
    static TRACKING: Cell<bool> = const { Cell::new(false) };
    /// True while [`pointer`] or [`wheel`] is delivering synthetic design-tool
    /// input; unsolicited AppKit tracking/pointer events are dropped in design
    /// mode so the real OS cursor never collides with the synthetic pointer.
    static DELIVERING: Cell<bool> = const { Cell::new(false) };
    /// Sub-pixel remainder carried across continuous synthetic wheel events so
    /// fractional deltas (`|dx|, |dy| < 1.0`) accumulate cleanly into integer
    /// CoreGraphics `PointDeltaAxis1/2` steps instead of rounding to zero.
    static WHEEL_REMAINDER: Cell<WheelRemainder> = const { Cell::new(WheelRemainder::ZERO) };
    /// Coalesced one-shot retry counter when a newly live window's `CAContext`
    /// has not been assigned by Core Animation's first commit yet.
    static CONTEXT_RETRY_ARMED: Cell<bool> = const { Cell::new(false) };
    static CONTEXT_RETRIES: Cell<u8> = const { Cell::new(0) };
}

/// Accumulates sub-pixel scroll deltas across continuous design wheel events.
///
/// On macOS, CoreGraphics stores `kCGScrollWheelEventPointDeltaAxis1/2` (which
/// `NSEvent.scrollingDeltaY/X` reads when `hasPreciseScrollingDeltas` is true)
/// as a 32-bit integer, so fractional deltas (`|dx|, |dy| < 1.0`, e.g. gentle
/// trackpad gestures or zoomed canvas scrolls) would otherwise be lost on every
/// tick. Carrying the fractional remainder forward preserves exact travel with
/// zero overshoot or drift.
#[derive(Clone, Copy, Default)]
struct WheelRemainder {
    x: f64,
    y: f64,
    last_at: f64,
}

impl WheelRemainder {
    const ZERO: Self = Self {
        x: 0.0,
        y: 0.0,
        last_at: 0.0,
    };

    /// Resets stale remainders after the 200 ms latch idle window and returns
    /// the whole-point scroll step to dispatch for `(dx, dy)` at `at` (seconds).
    fn take(&mut self, dx: f64, dy: f64, at: f64) -> (i32, i32) {
        fn take_whole(total: f64) -> (i32, f64) {
            let nearest = total.round();
            let step = if (total - nearest).abs() <= 1e-9 {
                nearest as i32
            } else {
                total.trunc() as i32
            };
            let rem = total - f64::from(step);
            (step, if rem.abs() <= 1e-9 { 0.0 } else { rem })
        }
        if !dx.is_finite() || !dy.is_finite() {
            *self = Self::ZERO;
            return (0, 0);
        }
        if self.last_at > 0.0 && (at < self.last_at || at - self.last_at > 0.2) {
            self.x = 0.0;
            self.y = 0.0;
        }
        self.last_at = at;
        let (step_x, rem_x) = take_whole(self.x + dx);
        let (step_y, rem_y) = take_whole(self.y + dy);
        self.x = rem_x;
        self.y = rem_y;
        (step_x, step_y)
    }
}

/// Whether design mode is currently delivering synthetic pointer or wheel input
/// on this thread.
pub(crate) fn delivering() -> bool {
    DELIVERING.get()
}

/// Whether a native AppKit control is currently tracking a synthetic mouse
/// press inside its own modal run loop (`postEvent:atStart:` re-posts).
pub(crate) fn tracking() -> bool {
    TRACKING.get()
}

/// Nesting-safe RAII guard marking synthetic design-tool delivery in progress
/// (restores the previous state on drop, including early returns and panics).
struct DeliveryGuard(bool);

impl DeliveryGuard {
    fn enter() -> Self {
        Self(DELIVERING.replace(true))
    }
}

impl Drop for DeliveryGuard {
    fn drop(&mut self) {
        DELIVERING.set(self.0);
    }
}

/// Whether design window `id` is an offscreen picture-pool window (`picture:*`)
/// that stays permanently ordered out and never enters [`LIVE_WINDOWS`].
fn is_pool_window(id: &str) -> bool {
    id.starts_with("picture:")
}

/// Whether design window `id` is currently active for live compositing.
pub(crate) fn is_window_live(id: &str) -> bool {
    LIVE_WINDOWS.with_borrow(|live| live.contains(id))
}

/// No Dock icon and no menu bar of its own; App Nap remains allowed until a
/// design window enters [`LIVE_WINDOWS`] ([`sync_activity_token`]).
/// Preserves `Prohibited` when the host runs in `--background` mode.
fn treat_app(mtm: MainThreadMarker) {
    let app = NSApplication::sharedApplication(mtm);
    if app.activationPolicy() != NSApplicationActivationPolicy::Prohibited {
        app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
        crate::window::set_activation_policy(NSApplicationActivationPolicy::Accessory);
    }
}

/// Holds an `NSActivityUserInitiated` token strictly while [`LIVE_WINDOWS`] is
/// non-empty, releasing it via `endActivity:` as soon as no window is live.
fn sync_activity_token() {
    let needed = LIVE_WINDOWS.with_borrow(|live| !live.is_empty());
    LIVE_ACTIVITY.with_borrow_mut(|slot| {
        if needed {
            if slot.is_some() {
                return;
            }
            let reason = NSString::from_str("Shown live in a design tool");
            // NSActivityUserInitiated without idle system sleep prevention
            // (`NSActivityIdleSystemSleepDisabled`, bit 20): timers and frames
            // run at full rate in the background while live.
            let options = 0x00FF_FFFFu64 & !(1u64 << 20);
            // SAFETY: `beginActivityWithOptions:reason:` returns an
            // autoreleased token retained by `Retained` until `endActivity:`.
            let token: Option<Retained<AnyObject>> = unsafe {
                msg_send![
                    &*NSProcessInfo::processInfo(),
                    beginActivityWithOptions: options,
                    reason: &*reason
                ]
            };
            *slot = token;
        } else if let Some(token) = slot.take() {
            // SAFETY: `token` was returned by `beginActivityWithOptions:reason:`.
            let _: () = unsafe { msg_send![&*NSProcessInfo::processInfo(), endActivity: &*token] };
        }
    });
}

/// The identifier design mode gives a window of the app's own: its `id`
/// ([`crate::window`] sets it as it opens one).
fn id_of(window: &NSWindow) -> Option<String> {
    // SAFETY: `-[NSWindow identifier]` (NSUserInterfaceItemIdentification)
    // returns an NSString or nil.
    let id: Option<Retained<NSString>> = unsafe { msg_send![window, identifier] };
    id.map(|id| id.to_string()).filter(|id| !id.is_empty())
}

/// Gives `window`, a window of the app's own opened as `id`, that id, by
/// which the tool names it, and keeps non-live windows ordered out of
/// `WindowServer`.
pub(crate) fn name_window(window: &NSWindow, id: &str) {
    let ns_id = NSString::from_str(id);
    // SAFETY: `-[NSWindow setIdentifier:]` (NSUserInterfaceItemIdentification).
    let _: () = unsafe { msg_send![window, setIdentifier: &*ns_id] };
    window.setAlphaValue(0.0);
    window.setIgnoresMouseEvents(true);
    window.setHasShadow(false);
    if is_pool_window(id) || !is_window_live(id) {
        window.orderOut(None);
    }
    tick();
}

/// Immediately orders out any main window (regardless of dimensions) and any
/// design window (`picture:*` permanently, or non-live windows) that AppKit or
/// `window::first_frame` ordered onto the screen.
pub(crate) fn sync_windows(mtm: MainThreadMarker) {
    for window in NSApplication::sharedApplication(mtm).windows().iter() {
        let Some(id) = id_of(&window) else {
            if window.isVisible() {
                window.setAlphaValue(0.0);
                window.setIgnoresMouseEvents(true);
                window.orderOut(None);
            }
            continue;
        };
        if (is_pool_window(&id) || !is_window_live(&id)) && window.isVisible() {
            TREATED.with_borrow_mut(|t| {
                t.remove(&window.windowNumber());
            });
            window.orderOut(None);
        }
    }
}

/// The app's window `id`, its content view and the content's frame.
fn window(
    mtm: MainThreadMarker,
    id: &str,
) -> Option<(Retained<NSWindow>, Retained<NSView>, NSRect)> {
    let windows = NSApplication::sharedApplication(mtm).windows();
    let window = windows.iter().find(|w| id_of(w).as_deref() == Some(id))?;
    let content = window.contentView()?;
    let frame = content.frame();
    Some((window, content, frame))
}

/// A window of the app's own stays on screen, unseen: macOS gives a
/// window's display link (the clock of the app's animations) frames only
/// while some of it is on a screen and not covered. So it is transparent,
/// lets every click through, floats above the other windows (nothing
/// covers it), is on every Space, and is left out of the window cycle and
/// Mission Control. No title bar: its context, which the tool draws, is
/// its content alone.
fn unseen(window: &NSWindow) {
    let raw = window
        .contentView()
        .map_or(NSSize::new(1.0, 1.0), |c| c.frame().size);
    let size = NSSize::new(raw.width.max(1.0), raw.height.max(1.0));
    window.setStyleMask(objc2_app_kit::NSWindowStyleMask::Borderless);
    window.setContentSize(size);
    let alpha = std::env::var("NSH_DESIGN_ALPHA")
        .ok()
        .and_then(|a| a.parse::<f64>().ok())
        .unwrap_or(0.0);
    window.setAlphaValue(alpha);
    window.setIgnoresMouseEvents(true);
    window.setHasShadow(false);
    // NSFloatingWindowLevel (3): sits above Studio's normal window so macOS
    // keeps its display link ticking while Studio is active, without claiming
    // system-wide NSStatusWindowLevel (25) or CanJoinAllSpaces across every
    // other Space. `MoveToActiveSpace | FullScreenAuxiliary` keeps `"mounted"`
    // on the single active Space — including macOS Fullscreen Spaces — when
    // ordered front, and `orderOut(None)` removes it when passive.
    window.setLevel(3);
    window.setCollectionBehavior(
        objc2_app_kit::NSWindowCollectionBehavior::MoveToActiveSpace
            | objc2_app_kit::NSWindowCollectionBehavior::Transient
            | objc2_app_kit::NSWindowCollectionBehavior::IgnoresCycle
            | objc2_app_kit::NSWindowCollectionBehavior::FullScreenAuxiliary,
    );
    window.orderFrontRegardless();
}

/// Finds the app's windows, keeps the main window and non-live pool windows
/// ordered out, ensures any live `MOUNT_WINDOW` is unseen, and reports only
/// live windows to the tool.
fn tick() {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    sync_windows(mtm);
    let mut shown = Vec::new();
    let mut waiting_for_context = false;
    for window in NSApplication::sharedApplication(mtm).windows().iter() {
        let Some(id) = id_of(&window) else {
            continue;
        };
        if is_pool_window(&id) || !is_window_live(&id) {
            continue;
        }
        let number = window.windowNumber();
        let became_unseen = !window.isVisible() || TREATED.with_borrow_mut(|t| t.insert(number));
        if became_unseen {
            unseen(&window);
        }
        let Some(content) = window.contentView() else {
            continue;
        };
        if became_unseen {
            content.layoutSubtreeIfNeeded();
            if let Some(surface) = crate::surface::Surface::showing(&content) {
                crate::sight::moved();
                crate::surface::quiet(|| surface.revisit());
                surface.follow_windows();
                surface.ensure_ticking();
            }
            if let Some(layer) = content.layer() {
                crate::synth::order_by_z(&layer);
                crate::shader::display_tree(&layer);
            }
        }
        let Some(context) = context_id(&content).filter(|c| *c != 0) else {
            waiting_for_context = true;
            continue;
        };
        let size = content.frame().size;
        shown.push(DesignWindow {
            id,
            handle: ("context", u64::from(context)),
            size: nsh_core::geometry::size(
                nsh_core::geometry::Points(size.width as f32),
                nsh_core::geometry::Points(size.height as f32),
            ),
            scale: 1.0,
        });
    }
    core::report(&shown);
    if waiting_for_context {
        if !CONTEXT_RETRY_ARMED.replace(true) && CONTEXT_RETRIES.get() < 30 {
            CONTEXT_RETRIES.set(CONTEXT_RETRIES.get() + 1);
            crate::surface::after(FRAME_MS, || {
                CONTEXT_RETRY_ARMED.set(false);
                tick();
            });
        }
    } else {
        CONTEXT_RETRIES.set(0);
    }
}

/// The Core Animation context of `content`'s layer, which another process
/// draws with `CALayerHost` (`CAContext`, private).
fn context_id(content: &NSView) -> Option<u32> {
    let layer = content.layer()?;
    // SAFETY: `-[CALayer context]` and `-[CAContext contextId]` are private
    // methods every layer-backed window's layer answers on macOS 10.5+.
    unsafe {
        let context: *mut AnyObject = msg_send![&*layer, context];
        if context.is_null() {
            return None;
        }
        let id: u32 = msg_send![context, contextId];
        Some(id)
    }
}

/// The window the tool calls `id`: its content and the surface showing it.
fn target(
    id: &str,
) -> Option<(
    Retained<NSWindow>,
    Retained<NSView>,
    std::rc::Rc<crate::surface::Surface>,
)> {
    let mtm = MainThreadMarker::new()?;
    let (window, content, _) = window(mtm, id)?;
    let surface = crate::surface::Surface::showing(&content)?;
    Some((window, content, surface))
}

fn no_window(id: &str) -> core::Failure {
    core::Failure::new(core::codes::NO_WINDOW, format!("no window {id:?} is open"))
}

/// The root node id of the window hosted inside `content`.
fn window_root_of(content: &NSView) -> nsh_core::NodeId {
    root_views(content)
        .first()
        .map(crate::view::NshView::id)
        .unwrap_or(nsh_core::ROOT_ID)
}

/// Looks at window `ask.window` again until it settles by `settling`.
fn settle(ask: core::SettleAsk, mut settling: core::Settling) {
    let Some((_, content, surface)) = target(&ask.window) else {
        let failure = no_window(&ask.window);
        ask.reply.send(Err(failure));
        return;
    };
    let window_root = window_root_of(&content);
    let now = std::time::Instant::now();
    match settling.step_with_images(
        now,
        surface.applied_for(window_root),
        surface.animating_for(window_root),
        surface.has_pending_images_for(window_root),
    ) {
        Some(settled) => ask.reply.send(Ok(settled)),
        None => crate::surface::after(core::SETTLE_POLL.as_millis() as u64, move || {
            settle(ask, settling)
        }),
    }
}

/// How many times a picture looks whether batches still wait for a frame
/// ([`core::SETTLE_POLL`] apart) before it draws anyway.
const PICTURE_WAITS: u32 = 200;

/// About a display frame, in milliseconds.
const FRAME_MS: u64 = 17;

/// Draws `ask`'s picture once the batches sent before it are applied (the
/// overrides it put on among them) and (only when batches were waiting or
/// new overrides changed) a frame has followed them.
fn picture(ask: core::PictureAsk, waited: u32) {
    let Some((_, content, surface)) = target(&ask.window) else {
        let failure = no_window(&ask.window);
        ask.reply.send(Err(failure));
        return;
    };
    if waited < PICTURE_WAITS {
        if surface.batches_waiting() {
            crate::surface::after(core::SETTLE_POLL.as_millis() as u64, move || {
                picture(ask, waited + 1)
            });
            return;
        }
        if waited > 0 || ask.overrides_changed {
            // A frame more: what the batches changed is laid out and shown.
            crate::surface::after(FRAME_MS, move || picture(ask, PICTURE_WAITS));
            return;
        }
    }
    let rect = ask.rect.map(|r| {
        NSRect::new(
            NSPoint::new(f64::from(r.origin.x.0), f64::from(r.origin.y.0)),
            NSSize::new(f64::from(r.size.width.0), f64::from(r.size.height.0)),
        )
    });
    let drawn = crate::picture::draw(&content, ask.scale, rect, Some(&surface))
        .map_err(|(code, message)| core::Failure::new(code, message))
        .and_then(|raw| {
            std::fs::write(&ask.path, &raw.pixels)
                .map_err(|e| {
                    core::Failure::new(
                        core::codes::PATH,
                        format!("cannot write the picture to {}: {e}", ask.path.display()),
                    )
                })
                .map(|()| core::Drawn {
                    width: raw.width,
                    height: raw.height,
                })
        });
    ask.reply.send(drawn);
}

/// Draws `ask`'s batch of tiles in one `CATransaction` per `<= 4096 x 4096`
/// union chunk and hands the pixel buffers to background worker threads for
/// parallel slicing and disk writing.
fn picture_batch(ask: core::PictureBatchAsk, waited: u32) {
    let Some((_, content, surface)) = target(&ask.window) else {
        let failure = no_window(&ask.window);
        ask.reply.send(Err(failure));
        return;
    };
    if waited < PICTURE_WAITS {
        if surface.batches_waiting() {
            crate::surface::after(core::SETTLE_POLL.as_millis() as u64, move || {
                picture_batch(ask, waited + 1)
            });
            return;
        }
        if waited > 0 || ask.overrides_changed {
            crate::surface::after(FRAME_MS, move || picture_batch(ask, PICTURE_WAITS));
            return;
        }
    }
    match crate::picture::draw_batch(&content, ask.scale, &ask.tiles, ask.format, Some(&surface)) {
        Ok(captured) => {
            let total_tiles = ask.tiles.len();
            core::finish_picture_batch(captured, total_tiles, ask.format, ask.format, ask.reply);
        }
        Err((code, message)) => {
            ask.reply.send(Err(core::Failure::new(code, message)));
        }
    }
}

/// The waiting input, one message at a time: handling one may run a
/// control's mouse loop, inside which this is called again for the next.
extern "C" fn deliver(_: *mut c_void) {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    loop {
        let next = INBOX.lock().unwrap_or_else(|e| e.into_inner()).pop_front();
        let Some(message) = next else { return };
        if let Err(payload) =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| input(mtm, &message)))
        {
            let msg = payload
                .downcast_ref::<&str>()
                .copied()
                .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
                .unwrap_or("unknown panic");
            eprintln!("nsh::design input delivery panicked: {msg}");
        }
    }
}

/// The root `NshView`(s) hosted inside `content`: either `content` itself or
/// its direct `NshView` subviews (an app window wraps its root `NshView` inside
/// a plain container `NSView` in `crate::window::open`).
fn root_views(content: &NSView) -> Vec<crate::view::NshView> {
    if let Some(view) = crate::view::NshView::from_ns(content) {
        return vec![view];
    }
    content
        .subviews()
        .iter()
        .filter_map(|sub| crate::view::NshView::from_ns(&sub))
        .collect()
}

fn set_window_live(mtm: MainThreadMarker, id: &str, active: bool) {
    if id.is_empty() || is_pool_window(id) {
        if !active {
            LIVE_WINDOWS.with_borrow_mut(|live| {
                live.remove(id);
            });
            sync_activity_token();
        }
        return;
    }
    if active {
        CONTEXT_RETRIES.set(0);
        LIVE_WINDOWS.with_borrow_mut(|live| {
            live.insert(id.to_owned());
        });
        sync_activity_token();
        if let Some((window, content, _)) = window(mtm, id) {
            unseen(&window);
            TREATED.with_borrow_mut(|t| {
                t.insert(window.windowNumber());
            });
            content.layoutSubtreeIfNeeded();
            if let Some(surface) = crate::surface::Surface::showing(&content) {
                crate::sight::moved();
                crate::surface::quiet(|| surface.revisit());
                surface.follow_windows();
                surface.ensure_ticking();
            }
            if let Some(layer) = content.layer() {
                crate::synth::order_by_z(&layer);
                crate::shader::display_tree(&layer);
            }
        }
    } else {
        LIVE_WINDOWS.with_borrow_mut(|live| {
            live.remove(id);
        });
        if let Some((window, content, frame)) = window(mtm, id) {
            TREATED.with_borrow_mut(|t| {
                t.remove(&window.windowNumber());
            });
            viewport(&content, frame, &Value::Null);
            if !TRACKING.get() {
                PRESSED.set(None);
            }
            WHEEL_REMAINDER.set(WheelRemainder::ZERO);
            let surface = crate::surface::Surface::showing(&content);
            if let Some(surface) = surface.as_ref() {
                for view in root_views(&content) {
                    crate::input::window_hidden(surface, view.id());
                }
            }
            window.orderOut(None);
            objc2_quartz_core::CATransaction::flush();
            crate::sight::moved();
            if let Some(surface) = surface {
                surface.follow_windows();
            }
        }
        sync_activity_token();
    }
    tick();
}

fn input(mtm: MainThreadMarker, message: &Value) {
    let Some((kind, body)) = core::INPUT
        .into_iter()
        .find_map(|kind| message.get(kind).map(|body| (kind, body)))
    else {
        return;
    };
    if kind == "live" {
        let id = body["id"].as_str().unwrap_or("");
        let active = body["active"].as_bool().unwrap_or(false);
        set_window_live(mtm, id, active);
        return;
    }
    let Some((window, content, frame)) = window(mtm, body["id"].as_str().unwrap_or("")) else {
        return;
    };
    let n = |name: &str| body[name].as_f64().unwrap_or(0.0);
    match kind {
        "pointer" => pointer(
            mtm,
            &window,
            &content,
            frame,
            body["kind"].as_str().unwrap_or(""),
            n("x"),
            n("y"),
        ),
        "wheel" => wheel(mtm, &content, frame, n("x"), n("y"), n("dx"), n("dy")),
        "key" => key(&window, body),
        "viewport" => viewport(&content, frame, body),
        _ => {
            // The window's size is the content's: it lays out at it.
            let width = body["width"].as_f64().unwrap_or(frame.size.width).max(1.0);
            let height = body["height"]
                .as_f64()
                .unwrap_or(frame.size.height)
                .max(1.0);
            if (width, height) != (frame.size.width, frame.size.height) {
                window.setContentSize(NSSize::new(width, height));
                if let Some(root_layer) = content.layer() {
                    let new_height = content.frame().size.height;
                    let flipped = content.isFlipped();
                    for view in root_views(&content) {
                        view.reapply_design_viewport(&root_layer, new_height, flipped);
                    }
                }
                tick();
            }
        }
    }
}

/// Converts a wire `"viewport"` body into macOS's `MacDesignViewport` target
/// (`ScaleOnly` or `Cropped` in `root_layer` coordinates).
fn resolve_macos_viewport(
    body: &Value,
    frame_height: f64,
    is_flipped: bool,
) -> Option<crate::view::MacDesignViewport> {
    let request = core::parse_viewport_request(body)?;
    Some(crate::view::MacDesignViewport::from_request(
        request,
        frame_height,
        is_flipped,
    ))
}

/// Sharpens visible content/overlay layers inside a zoomed live design window
/// (`ScaleOnly` uncropped or `Cropped` slice at `scale` pixels a point) without
/// resizing or cropping the hosted `NSWindow`, persisting the active viewport
/// on the root view across subsequent resizes/redraws, or restores normal
/// backing density when cleared.
fn viewport(content: &NSView, frame: NSRect, body: &Value) {
    let Some(root_layer) = content.layer() else {
        return;
    };
    let request = core::parse_viewport_request(body);
    let parsed = request.map(|req| {
        crate::view::MacDesignViewport::from_request(req, frame.size.height, content.isFlipped())
    });
    for view in root_views(content) {
        view.set_design_viewport(&root_layer, request, parsed);
    }
}

/// The window point corresponding to (`x`, `y`), measured from the content's
/// top left.
fn window_point(content: &NSView, frame: NSRect, x: f64, y: f64) -> NSPoint {
    let local = NSPoint::new(
        x,
        if content.isFlipped() {
            y
        } else {
            frame.size.height - y
        },
    );
    content.convertPoint_toView(local, None)
}

/// The window point and the view under (`x`, `y`), measured from the
/// content's top left.
fn locate(content: &NSView, frame: NSRect, x: f64, y: f64) -> (NSPoint, Option<Retained<NSView>>) {
    let in_window = window_point(content, frame, x, y);
    // SAFETY: the view's superview, read on the main thread.
    let parent = unsafe { content.superview() };
    let in_parent = parent.map_or(in_window, |parent| {
        parent.convertPoint_fromView(in_window, None)
    });
    (in_window, content.hitTest(in_parent))
}

fn now() -> f64 {
    NSProcessInfo::processInfo().systemUptime()
}

/// Creates a synthetic `MouseExited` tracking event. AppKit's
/// `NSEvent::mouseEventWithType:` rejects `MouseExited` with
/// `NSInternalInconsistencyException`, so enter/exit events must be built via
/// `enterExitEventWithType:`.
fn leave_event(in_window: NSPoint, window_number: isize) -> Option<Retained<NSEvent>> {
    // SAFETY: synthetic tracking event with no tracking user data.
    unsafe {
        NSEvent::enterExitEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_trackingNumber_userData(
            NSEventType::MouseExited,
            in_window,
            objc2_app_kit::NSEventModifierFlags::empty(),
            now(),
            window_number,
            None,
            0,
            0,
            null_mut(),
        )
    }
}

/// A mouse event given straight to a view: AppKit drops the mouse events
/// it is asked to route to a window that ignores the mouse. The view that
/// took the press gets the drags and the release, as AppKit would give
/// them.
fn pointer(
    mtm: MainThreadMarker,
    window: &NSWindow,
    content: &NSView,
    frame: NSRect,
    kind: &str,
    x: f64,
    y: f64,
) {
    let _delivering = DeliveryGuard::enter();
    let (in_window, hit) = locate(content, frame, x, y);
    if kind == "leave" {
        let Some(event) = leave_event(in_window, window.windowNumber()) else {
            return;
        };
        let roots = root_views(content);
        if roots.is_empty() {
            content.mouseExited(&event);
        } else {
            for view in roots {
                view.ns().mouseExited(&event);
            }
        }
        return;
    }
    let (event_type, pressure) = match kind {
        "down" => (NSEventType::LeftMouseDown, 1.0),
        "up" => (NSEventType::LeftMouseUp, 0.0),
        "drag" => (NSEventType::LeftMouseDragged, 1.0),
        _ => (NSEventType::MouseMoved, 0.0),
    };
    let Some(event) = NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(
        event_type,
        in_window,
        objc2_app_kit::NSEventModifierFlags::empty(),
        now(),
        window.windowNumber(),
        None,
        0,
        1,
        pressure,
    ) else {
        return;
    };
    match kind {
        "down" => {
            let Some(hit) = hit else { return };
            PRESSED.set(Some(hit.clone()));
            // An NSH view returns at once; an AppKit control (a text field,
            // its editor) stays in here, following the mouse, until its
            // release.
            TRACKING.set(true);
            hit.mouseDown(&event);
            let released_inside = !TRACKING.replace(false);
            if released_inside {
                PRESSED.set(None);
            }
        }
        "drag" | "up" if TRACKING.get() => {
            // Inside a control's own mouse loop: it reads the app's queue.
            NSApplication::sharedApplication(mtm).postEvent_atStart(&event, false);
            if kind == "up" {
                TRACKING.set(false);
            }
        }
        "drag" => {
            if let Some(view) = PRESSED.with_borrow(Clone::clone) {
                view.mouseDragged(&event);
            }
        }
        "up" => {
            if let Some(view) = PRESSED.take() {
                view.mouseUp(&event);
            }
        }
        _ => {
            if let Some(hit) = hit {
                hit.mouseMoved(&event);
            }
        }
    }
}

/// Builds a synthetic continuous/pixel `ScrollWheel` event at `in_window`
/// stamped `at` (seconds since system startup), with `-dy` / `-dx` matching
/// AppKit's content-movement sign convention.
fn wheel_event(
    screen_height: f64,
    in_window: NSPoint,
    dx: i32,
    dy: i32,
    at: f64,
) -> Option<Retained<NSEvent>> {
    use objc2_core_graphics::{CGEvent, CGScrollEventUnit};
    // AppKit's deltas move the content (positive: down / right); design
    // deltas move the scroll offset (positive `dy`: content moves up).
    let event = CGEvent::new_scroll_wheel_event2(None, CGScrollEventUnit::Pixel, 2, -dy, -dx, 0)?;
    // An event with no window reads its screen point as its window point:
    // place it so that the two are the same.
    CGEvent::set_location(
        Some(&event),
        objc2_core_foundation::CGPoint::new(in_window.x, screen_height - in_window.y),
    );
    // Nanoseconds since system startup, as `NSEvent.timestamp` reads it.
    CGEvent::set_timestamp(Some(&event), (at * 1e9) as u64);
    NSEvent::eventWithCGEvent(&event)
}

/// A scroll of (`dx`, `dy`) points (content moves up for a positive `dy`),
/// given to the view under the point.
fn wheel(mtm: MainThreadMarker, content: &NSView, frame: NSRect, x: f64, y: f64, dx: f64, dy: f64) {
    let at = now();
    let (step_x, step_y) = WHEEL_REMAINDER.with(|rem| {
        let mut state = rem.get();
        let step = state.take(dx, dy, at);
        rem.set(state);
        step
    });
    if step_x == 0 && step_y == 0 {
        return;
    }
    let in_window = window_point(content, frame, x, y);
    let screen_height = objc2_app_kit::NSScreen::screens(mtm)
        .firstObject()
        .map_or(frame.size.height, |s| s.frame().size.height);
    let Some(ns) = wheel_event(screen_height, in_window, step_x, step_y, at) else {
        return;
    };
    let _delivering = DeliveryGuard::enter();
    crate::view::scripted(&ns, || {
        let (_, hit) = locate(content, frame, x, y);
        if let Some(hit) = hit {
            hit.scrollWheel(&ns);
        }
    });
}

/// A key, as the DOM names it, given to the window, whose focused view
/// takes it.
fn key(window: &NSWindow, k: &Value) {
    let name = k["key"].as_str().unwrap_or("");
    let (characters, code): (String, u16) = match name {
        "Enter" => ("\r".into(), 36),
        "Backspace" => ("\u{7f}".into(), 51),
        "Tab" => ("\t".into(), 48),
        "Escape" => ("\u{1b}".into(), 53),
        "Delete" => ("\u{f728}".into(), 117),
        "ArrowUp" => ("\u{f700}".into(), 126),
        "ArrowDown" => ("\u{f701}".into(), 125),
        "ArrowLeft" => ("\u{f702}".into(), 123),
        "ArrowRight" => ("\u{f703}".into(), 124),
        "Home" => ("\u{f729}".into(), 115),
        "End" => ("\u{f72b}".into(), 119),
        " " => (" ".into(), 49),
        // A modifier alone, or a key with no text: nothing to give.
        other if other.chars().count() != 1 => return,
        other => (other.into(), 0),
    };
    use objc2_app_kit::NSEventModifierFlags as M;
    let mut flags = M::empty();
    for (name, flag) in [
        ("shift", M::Shift),
        ("control", M::Control),
        ("alt", M::Option),
        ("meta", M::Command),
    ] {
        if k[name].as_bool().unwrap_or(false) {
            flags |= flag;
        }
    }
    let down = k["down"].as_bool().unwrap_or(true);
    let text = NSString::from_str(&characters);
    let event = NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(
        if down { NSEventType::KeyDown } else { NSEventType::KeyUp },
        NSPoint::new(0.0, 0.0),
        flags,
        now(),
        window.windowNumber(),
        None,
        &text,
        &text,
        k["repeat"].as_bool().unwrap_or(false),
        code,
    );
    if let Some(event) = event {
        window.sendEvent(&event);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_windows_start_empty_and_ignore_pool_ids() {
        LIVE_WINDOWS.with_borrow_mut(HashSet::clear);
        assert!(!is_window_live(core::MOUNT_WINDOW));
        assert!(!is_window_live("picture:0"));
        if let Some(mtm) = MainThreadMarker::new() {
            set_window_live(mtm, "picture:0", true);
            assert!(!is_window_live("picture:0"));
        }
        LIVE_WINDOWS.with_borrow_mut(HashSet::clear);
    }

    #[test]
    fn leave_event_builds_mouse_exited_without_exception() {
        let event = leave_event(NSPoint::new(-10_000.0, -10_000.0), 0)
            .expect("synthetic MouseExited tracking event");
        assert_eq!(event.r#type(), NSEventType::MouseExited);
    }

    #[test]
    fn wheel_event_has_monotonic_timestamp_and_exact_sign() {
        let t0 = now();
        std::thread::sleep(std::time::Duration::from_millis(5));
        let t1 = now();
        let e0 = wheel_event(900.0, NSPoint::new(100.0, 200.0), 3, -5, t0)
            .expect("synthetic ScrollWheel event 0");
        let e1 = wheel_event(900.0, NSPoint::new(100.0, 200.0), -12, 42, t1)
            .expect("synthetic ScrollWheel event 1");

        assert_eq!(e0.r#type(), NSEventType::ScrollWheel);
        assert!(e0.hasPreciseScrollingDeltas());
        assert!(e0.timestamp() > 0.0, "timestamp must be non-zero");
        assert!(
            (e0.timestamp() - t0).abs() < 1e-3,
            "timestamp should match systemUptime: {} vs {t0}",
            e0.timestamp()
        );
        assert!(
            e1.timestamp() > e0.timestamp(),
            "timestamp must advance monotonically: {} vs {}",
            e0.timestamp(),
            e1.timestamp()
        );
        // AppKit scrollingDeltaY/X move content (-dy / -dx).
        assert_eq!(e0.scrollingDeltaY(), 5.0);
        assert_eq!(e0.scrollingDeltaX(), -3.0);
        assert_eq!(e1.scrollingDeltaY(), -42.0);
        assert_eq!(e1.scrollingDeltaX(), 12.0);
    }

    #[test]
    fn wheel_remainder_preserves_subpixel_deltas_and_resets_after_idle() {
        let mut rem = WheelRemainder::ZERO;
        // Continuous sub-pixel stream: 4 × 0.25 horizontal and 10 × -0.3 vertical.
        let mut total_x = 0;
        let mut total_y = 0;
        for i in 0..4 {
            let (sx, _) = rem.take(0.25, 0.0, 10.0 + f64::from(i) * 0.016);
            total_x += sx;
        }
        assert_eq!(total_x, 1, "4 × 0.25 must accumulate to 1pt");

        for i in 0..10 {
            let (_, sy) = rem.take(0.0, -0.3, 10.1 + f64::from(i) * 0.016);
            total_y += sy;
        }
        assert_eq!(total_y, -3, "10 × -0.3 must accumulate to -3pt");

        // Stale sub-pixel remainder clears after > 200 ms idle gap.
        let mut stale = WheelRemainder::ZERO;
        assert_eq!(stale.take(0.0, 0.7, 1.0), (0, 0));
        // 300 ms later: stale 0.7 is dropped, so +0.4 does not cross 1.0.
        assert_eq!(stale.take(0.0, 0.4, 1.3), (0, 0));
        // Within 16 ms: 0.4 + 0.6 crosses 1.0 cleanly.
        assert_eq!(stale.take(0.0, 0.6, 1.316), (0, 1));
    }

    #[test]
    fn wheel_event_timestamps_release_scroll_latch_after_idle() {
        let t0 = now();
        let e0 =
            wheel_event(900.0, NSPoint::new(100.0, 200.0), 0, 10, t0).expect("first wheel event");
        // 50 ms later: same direction stays latched (< 200 ms).
        let e_same = wheel_event(900.0, NSPoint::new(100.0, 200.0), 0, 10, t0 + 0.05)
            .expect("second wheel event");
        // 250 ms later: past the 200 ms latch window, cursor can switch scroll targets.
        let e_after = wheel_event(900.0, NSPoint::new(100.0, 200.0), 0, 10, t0 + 0.25)
            .expect("third wheel event");

        // SAFETY: a detached hierarchy with no windows, on this thread.
        let mtm = unsafe { objc2::MainThreadMarker::new_unchecked() };
        let surface =
            crate::surface::Surface::detached_for_tests(mtm, nsh_engine::Environment::default());
        let ms0 = crate::input::event_time(&surface, &e0);
        let ms_same = crate::input::event_time(&surface, &e_same);
        let ms_after = crate::input::event_time(&surface, &e_after);
        assert!(ms0 > 0.0);
        assert!(ms_same - ms0 < 200.0);
        assert!(ms_after - ms0 >= 200.0);
    }

    #[test]
    fn delivery_guard_nests_and_restores_on_drop_and_unwind() {
        assert!(!delivering());
        {
            let _outer = DeliveryGuard::enter();
            assert!(delivering());
            {
                let _inner = DeliveryGuard::enter();
                assert!(delivering());
            }
            // Inner drop must NOT clear outer guard (e.g. re-entrant drag/up
            // inside an AppKit control's modal mouse loop).
            assert!(delivering());
        }
        assert!(!delivering());

        // Panic unwind restores DELIVERING to false.
        let result = std::panic::catch_unwind(|| {
            let _guard = DeliveryGuard::enter();
            assert!(delivering());
            panic!("simulated panic during synthetic delivery");
        });
        assert!(result.is_err());
        assert!(!delivering());
    }

    #[test]
    fn resolve_macos_viewport_supports_scale_only_cropped_and_clear() {
        assert_eq!(
            resolve_macos_viewport(&serde_json::json!({ "id": "mounted" }), 600.0, true),
            None
        );
        assert_eq!(
            resolve_macos_viewport(
                &serde_json::json!({ "id": "mounted", "scale": 4.0, "maxPixels": 2048.0 }),
                600.0,
                true,
            ),
            Some(crate::view::MacDesignViewport::ScaleOnly {
                scale: 4.0,
                max_pixels: 2048.0,
            })
        );
        assert_eq!(
            resolve_macos_viewport(
                &serde_json::json!({
                    "id": "mounted",
                    "x": 10.0,
                    "y": 20.0,
                    "width": 100.0,
                    "height": 80.0,
                    "scale": 3.0
                }),
                600.0,
                false,
            ),
            Some(crate::view::MacDesignViewport::Cropped {
                rect: objc2_core_foundation::CGRect::new(
                    objc2_core_foundation::CGPoint::new(10.0, 500.0),
                    objc2_core_foundation::CGSize::new(100.0, 80.0),
                ),
                scale: 3.0,
            })
        );
    }

    #[test]
    fn scale_only_viewport_persists_across_resize_and_redraw_on_macos() {
        use nsh_core::{
            AttributedText, MountItem, Points, ROOT_ID, ResolvedTextStyle, Size, TextEngine,
            ViewKind,
            geometry::{Bounds, Point},
        };

        // SAFETY: detached surface hierarchy with no OS window, on this thread.
        let mtm = unsafe { objc2::MainThreadMarker::new_unchecked() };
        let surface =
            crate::surface::Surface::detached_for_tests(mtm, nsh_engine::Environment::default());
        surface.root.ns().setWantsLayer(true);
        let root_layer = surface.root.ns().layer().expect("root layer");

        let engine = crate::text::CoreTextEngine::default();
        let mut text = AttributedText::default();
        text.push(
            "Crisp",
            ResolvedTextStyle {
                font_size: Points(14.0),
                line_height: Points(20.0),
                ..ResolvedTextStyle::default()
            },
        );
        let text = std::sync::Arc::new(text);
        let prepared = engine.prepare(&text);
        let text_size = engine.measure(&prepared, Some(Points(100.0)));
        let text_layout = engine.layout(&prepared, text_size);

        let apply = |items: &[MountItem]| {
            let mut mounter = surface.mounter.borrow_mut();
            for item in items {
                mounter.apply(&surface, item);
            }
        };

        // Mount a text child inside a container (exercising leaf-layer text).
        apply(&[
            MountItem::Create {
                id: 10,
                kind: ViewKind::View,
            },
            MountItem::Create {
                id: 11,
                kind: ViewKind::Text,
            },
            MountItem::Insert {
                parent: ROOT_ID,
                child: 10,
                before: None,
            },
            MountItem::Insert {
                parent: 10,
                child: 11,
                before: None,
            },
            MountItem::Frame {
                id: 10,
                frame: Bounds::new(
                    Point::new(Points(0.0), Points(0.0)),
                    Size::new(Points(160.0), Points(80.0)),
                ),
            },
            MountItem::Frame {
                id: 11,
                frame: Bounds::new(
                    Point::new(Points(8.0), Points(8.0)),
                    Size::new(Points(100.0), Points(24.0)),
                ),
            },
            MountItem::Text {
                id: 11,
                text,
                layout: text_layout,
                content: Bounds::new(Point::default(), text_size),
            },
        ]);

        let text_view = surface
            .mounter
            .borrow()
            .views
            .get(&11)
            .cloned()
            .expect("mounted text view");
        text_view.redraw();

        // Initially at default backing scale (2.0 for detached view).
        let scale_of =
            |v: &crate::view::NshView| v.test_content_scale().expect("text content layer exists");
        assert!((scale_of(&text_view) - 2.0).abs() < 1e-3);

        // Apply `ScaleOnly` at 4.0× (uncropped, max_pixels = 4096).
        let req = core::DesignViewportRequest::ScaleOnly {
            scale: 4.0,
            max_pixels: 4096.0,
        };
        let resolved = crate::view::MacDesignViewport::from_request(req, 80.0, true);
        surface
            .root
            .set_design_viewport(&root_layer, Some(req), Some(resolved));
        assert!(
            (scale_of(&text_view) - 4.0).abs() < 1e-3,
            "ScaleOnly must raise text layer contentsScale to 4.0"
        );

        // Simulate a live drag-resize frame: grow frames, redraw, and run draw_zoomed.
        // The persisted ScaleOnly viewport must survive resize/redraw instead of
        // dropping back to 2.0 display backing scale.
        apply(&[
            MountItem::Frame {
                id: 10,
                frame: Bounds::new(
                    Point::new(Points(0.0), Points(0.0)),
                    Size::new(Points(240.0), Points(120.0)),
                ),
            },
            MountItem::Frame {
                id: 11,
                frame: Bounds::new(
                    Point::new(Points(8.0), Points(8.0)),
                    Size::new(Points(180.0), Points(32.0)),
                ),
            },
        ]);
        text_view.redraw();
        text_view.draw_zoomed(2.0, 1.0);
        assert!(
            (scale_of(&text_view) - 4.0).abs() < 1e-3,
            "ScaleOnly must persist across resize, redraw, and draw_zoomed (got {})",
            scale_of(&text_view)
        );

        // Re-applying after host setContentSize with tighter max_pixels clamps cleanly.
        let clamped_req = core::DesignViewportRequest::ScaleOnly {
            scale: 4.0,
            max_pixels: 540.0,
        };
        let clamped_resolved =
            crate::view::MacDesignViewport::from_request(clamped_req, 120.0, true);
        surface
            .root
            .set_design_viewport(&root_layer, Some(clamped_req), Some(clamped_resolved));
        assert!(
            (scale_of(&text_view) - 3.0).abs() < 1e-3,
            "540 / 180 = 3.0x clamped scale expected, got {}",
            scale_of(&text_view)
        );

        // Clearing the viewport restores display backing scale (2.0).
        surface.root.set_design_viewport(&root_layer, None, None);
        assert!(
            (scale_of(&text_view) - 2.0).abs() < 1e-3,
            "clearing viewport must restore backing scale 2.0, got {}",
            scale_of(&text_view)
        );
    }
}

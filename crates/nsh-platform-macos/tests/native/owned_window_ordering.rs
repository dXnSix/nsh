//! Owned non-dialog windows on macOS: app-scoped above-parent ordering without
//! `addChildWindow:ordered:`, collection behavior (`FullScreenAuxiliary`
//! without `MoveToActiveSpace`), app activation/deactivation level transitions,
//! modal dialogs staying above owned siblings, and parent miniaturize /
//! deminiaturize hide/restore.
//!
//! `NSH_OWNED_WINDOW_ORDERING_CHECK_ONLY=1` runs this check alone.

use std::{
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use dispatch2::DispatchQueue;
use nsh_core::{
    desktop::{WindowAttributes, WindowKind, WindowPosition},
    element::desktop::{WindowRef, open_window, window},
    geometry::{Points, point},
    prelude::*,
};
use nsh_platform_macos::{
    self as platform,
    objc2::{MainThreadMarker, MainThreadOnly, Message, rc::Retained},
    objc2_app_kit::{
        NSAccessibility, NSApplication, NSApplicationActivationPolicy,
        NSApplicationDidBecomeActiveNotification, NSApplicationDidResignActiveNotification,
        NSBackingStoreType, NSEventMask, NSNormalWindowLevel, NSView, NSWindow,
        NSWindowCollectionBehavior, NSWindowStyleMask,
    },
    objc2_foundation::{
        NSDate, NSDefaultRunLoopMode, NSInteger, NSNotificationCenter, NSPoint, NSRect, NSSize,
        NSString,
    },
};

static OPEN_OWNER: AtomicBool = AtomicBool::new(false);
static OPEN_A: AtomicBool = AtomicBool::new(false);
static OPEN_B: AtomicBool = AtomicBool::new(false);
static OPEN_MODAL: AtomicBool = AtomicBool::new(false);
static FOCUS_OWNER: AtomicUsize = AtomicUsize::new(0);

#[component]
fn OwnedWindows() -> impl IntoElement {
    let open_owner = signal(false);
    let open_a = signal(false);
    let open_b = signal(false);
    let open_modal = signal(false);
    let owner_ref: Rc<std::cell::RefCell<Option<WindowRef>>> = Rc::default();
    let handled_focus = signal(0usize);

    set_interval(Duration::from_millis(5), move || {
        let want_owner = OPEN_OWNER.load(Ordering::SeqCst);
        if open_owner.get_untracked() != want_owner {
            open_owner.set(want_owner);
            if want_owner {
                let mut attrs = WindowAttributes::default();
                attrs.title = Some("Owner".into());
                attrs.minimizable = Some(true);
                let w = open_window(
                    window()
                        .id("owner")
                        .default_size(nsh_core::Size::new(Points(420.0), Points(320.0)))
                        .default_position(WindowPosition::At(point(Points(140.0), Points(140.0))))
                        .attributes(attrs)
                        .content(|| {
                            view()
                                .test_id("owner-content")
                                .flex_1()
                                .child(text("Owner"))
                        }),
                );
                *owner_ref.borrow_mut() = w;
            } else if let Some(w) = owner_ref.borrow_mut().take() {
                w.close();
            }
        }
        let want_a = OPEN_A.load(Ordering::SeqCst);
        if open_a.get_untracked() != want_a {
            open_a.set(want_a);
        }
        let want_b = OPEN_B.load(Ordering::SeqCst);
        if open_b.get_untracked() != want_b {
            open_b.set(want_b);
        }
        let want_modal = OPEN_MODAL.load(Ordering::SeqCst);
        if open_modal.get_untracked() != want_modal {
            open_modal.set(want_modal);
        }
        let want_focus = FOCUS_OWNER.load(Ordering::SeqCst);
        if handled_focus.get_untracked() < want_focus {
            handled_focus.set(want_focus);
            if let Some(w) = owner_ref.borrow().as_ref() {
                w.focus();
            }
        }
    });

    view()
        .test_id("main-host")
        .flex_1()
        .child(text("Host"))
        .child(
            window()
                .id("owned-a")
                .parent("owner")
                .default_size(nsh_core::Size::new(Points(240.0), Points(180.0)))
                .default_position(WindowPosition::At(point(Points(180.0), Points(180.0))))
                .attributes({
                    let mut attrs = WindowAttributes::default();
                    attrs.title = Some("Owned A".into());
                    attrs.taskbar = Some(false);
                    attrs.minimizable = Some(false);
                    attrs.maximizable = Some(true);
                    attrs
                })
                .open(open_a)
                .on_open_change(move |e| {
                    if !e.open {
                        OPEN_A.store(false, Ordering::SeqCst);
                        open_a.set(false);
                    }
                })
                .content(|| {
                    view()
                        .test_id("owned-a-content")
                        .flex_1()
                        .child(text("Owned A"))
                }),
        )
        .child(
            window()
                .id("owned-b")
                .parent("owner")
                .default_size(nsh_core::Size::new(Points(240.0), Points(180.0)))
                .default_position(WindowPosition::At(point(Points(200.0), Points(200.0))))
                .attributes({
                    let mut attrs = WindowAttributes::default();
                    attrs.title = Some("Owned B".into());
                    attrs.taskbar = Some(false);
                    attrs.minimizable = Some(false);
                    attrs.maximizable = Some(true);
                    attrs
                })
                .open(open_b)
                .on_open_change(move |e| {
                    if !e.open {
                        OPEN_B.store(false, Ordering::SeqCst);
                        open_b.set(false);
                    }
                })
                .content(|| {
                    view()
                        .test_id("owned-b-content")
                        .flex_1()
                        .child(text("Owned B"))
                }),
        )
        .child(
            window()
                .id("owned-modal")
                .kind(WindowKind::Dialog)
                .parent("owner")
                .modal(true)
                .default_size(nsh_core::Size::new(Points(200.0), Points(140.0)))
                .default_position(WindowPosition::At(point(Points(210.0), Points(210.0))))
                .attributes({
                    let mut attrs = WindowAttributes::default();
                    attrs.title = Some("Modal".into());
                    attrs
                })
                .open(open_modal)
                .on_open_change(move |e| {
                    if !e.open {
                        OPEN_MODAL.store(false, Ordering::SeqCst);
                        open_modal.set(false);
                    }
                })
                .content(|| {
                    view()
                        .test_id("owned-modal-content")
                        .flex_1()
                        .child(text("Modal"))
                }),
        )
}

fn find_in(view: &NSView, id: &str) -> Option<Retained<NSView>> {
    if view
        .accessibilityIdentifier()
        .is_some_and(|value| value.to_string() == id)
    {
        return Some(view.retain());
    }
    view.subviews().iter().find_map(|child| find_in(&child, id))
}

fn find(mtm: MainThreadMarker, id: &str) -> Option<Retained<NSView>> {
    NSApplication::sharedApplication(mtm)
        .windows()
        .iter()
        .filter(|w| w.isVisible())
        .find_map(|w| find_in(&*w.contentView()?, id))
}

fn pump(app: &NSApplication) {
    // SAFETY: AppKit's immutable default run-loop mode.
    let mode = unsafe { NSDefaultRunLoopMode };
    if let Some(event) = app.nextEventMatchingMask_untilDate_inMode_dequeue(
        NSEventMask::Any,
        Some(&NSDate::dateWithTimeIntervalSinceNow(0.005)),
        mode,
        true,
    ) {
        app.sendEvent(&event);
    }
    app.updateWindows();
}

fn until(app: &NSApplication, what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !done() {
        assert!(Instant::now() < deadline, "{what} never happened");
        pump(app);
    }
}

fn settle(app: &NSApplication, seconds: f64) {
    let deadline = Instant::now() + Duration::from_secs_f64(seconds);
    while Instant::now() < deadline {
        pump(app);
    }
}

fn flush_main_queue(app: &NSApplication) {
    let flushed = Arc::new(AtomicBool::new(false));
    let flag = flushed.clone();
    DispatchQueue::main().exec_async(move || {
        flag.store(true, Ordering::SeqCst);
    });
    until(app, "main queue flush", || flushed.load(Ordering::SeqCst));
}

/// Returns the front-to-back OS z-order of `targets` at Cocoa screen point
/// `pt`, skipping unrelated windows from other applications.
fn z_order_at(mtm: MainThreadMarker, pt: NSPoint, targets: &[NSInteger]) -> Vec<NSInteger> {
    let mut found = Vec::new();
    let mut below: NSInteger = 0;
    for _ in 0..128 {
        let num = NSWindow::windowNumberAtPoint_belowWindowWithWindowNumber(pt, below, mtm);
        if num <= 0 || num == below {
            break;
        }
        if targets.contains(&num) && !found.contains(&num) {
            found.push(num);
            if found.len() == targets.len() {
                break;
            }
        }
        below = num;
    }
    found
}

pub(super) fn run() {
    let mtm = MainThreadMarker::new().expect("the checks run on the main thread");
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Regular);
    app.finishLaunching();

    OPEN_OWNER.store(false, Ordering::SeqCst);
    OPEN_A.store(false, Ordering::SeqCst);
    OPEN_B.store(false, Ordering::SeqCst);
    OPEN_MODAL.store(false, Ordering::SeqCst);
    FOCUS_OWNER.store(0, Ordering::SeqCst);

    // SAFETY: The window is created on the process main thread.
    let main = unsafe {
        NSWindow::initWithContentRect_styleMask_backing_defer(
            NSWindow::alloc(mtm),
            NSRect::new(NSPoint::new(40.0, 40.0), NSSize::new(240.0, 180.0)),
            NSWindowStyleMask::Titled | NSWindowStyleMask::Closable,
            NSBackingStoreType::Buffered,
            false,
        )
    };
    // SAFETY: This scope retains the window until after it closes.
    unsafe { main.setReleasedWhenClosed(false) };
    main.setTitle(&NSString::from_str("NSH owned window ordering check"));
    let options = platform::AppOptions {
        size: (240, 180),
        ..Default::default()
    };
    let surface: Rc<platform::AppView> = platform::AppView::new(mtm, options);
    main.setContentView(Some(&surface.view()));
    surface.load(platform::App::Rust(platform::Root::of::<OwnedWindows>()));
    main.orderFront(None);
    until(&app, "host content", || find(mtm, "main-host").is_some());

    // Open owner window and two owned non-dialog windows.
    OPEN_OWNER.store(true, Ordering::SeqCst);
    until(&app, "owner window", || {
        find(mtm, "owner-content").is_some()
    });
    OPEN_A.store(true, Ordering::SeqCst);
    until(&app, "owned A window", || {
        find(mtm, "owned-a-content").is_some()
    });
    OPEN_B.store(true, Ordering::SeqCst);
    until(&app, "owned B window", || {
        find(mtm, "owned-b-content").is_some()
    });
    settle(&app, 0.1);

    let win_owner = find(mtm, "owner-content").unwrap().window().unwrap();
    let win_a = find(mtm, "owned-a-content").unwrap().window().unwrap();
    let win_b = find(mtm, "owned-b-content").unwrap().window().unwrap();

    // 1. Owned non-dialog windows must NOT use `addChildWindow:ordered:` and
    //    must use `FullScreenAuxiliary` without `FullScreenPrimary` or
    //    `MoveToActiveSpace`.
    for (name, win) in [("owned-a", &win_a), ("owned-b", &win_b)] {
        assert!(
            win.parentWindow().is_none(),
            "{name} must not attach via addChildWindow:ordered:"
        );
        let behavior = win.collectionBehavior();
        assert!(
            behavior.contains(NSWindowCollectionBehavior::FullScreenAuxiliary),
            "{name} must have FullScreenAuxiliary: {behavior:?}"
        );
        assert!(
            behavior.contains(NSWindowCollectionBehavior::IgnoresCycle),
            "{name} with taskbar:false must have IgnoresCycle: {behavior:?}"
        );
        assert!(
            !behavior.contains(NSWindowCollectionBehavior::FullScreenPrimary),
            "{name} must not have FullScreenPrimary: {behavior:?}"
        );
        assert!(
            !behavior.contains(NSWindowCollectionBehavior::MoveToActiveSpace),
            "{name} must not have MoveToActiveSpace: {behavior:?}"
        );
    }

    // Center point shared by owner, owned-a, owned-b, and owned-modal.
    let frame_b = win_b.frame();
    let overlap_pt = NSPoint::new(
        frame_b.origin.x + frame_b.size.width * 0.5,
        frame_b.origin.y + frame_b.size.height * 0.5,
    );

    // 2. App-active transition elevates owned non-dialog windows to
    //    NSNormalWindowLevel + 1 while modal dialogs sit strictly above them.
    let center = NSNotificationCenter::defaultCenter();
    // SAFETY: immutable AppKit notification constant.
    unsafe {
        center.postNotificationName_object(NSApplicationDidBecomeActiveNotification, Some(&app));
    }
    flush_main_queue(&app);
    assert_eq!(win_owner.level(), NSNormalWindowLevel);
    assert_eq!(win_a.level(), NSNormalWindowLevel + 1);
    assert_eq!(win_b.level(), NSNormalWindowLevel + 1);

    OPEN_MODAL.store(true, Ordering::SeqCst);
    until(&app, "modal dialog", || {
        find(mtm, "owned-modal-content").is_some()
    });
    let win_modal = find(mtm, "owned-modal-content").unwrap().window().unwrap();
    assert!(
        win_modal.parentWindow().is_some(),
        "Dialog kind must still attach via addChildWindow:ordered:"
    );
    // Re-post BecomeActive to simulate active foreground state deterministically
    // even when running under an unfocused test terminal.
    // SAFETY: immutable AppKit notification constant.
    unsafe {
        center.postNotificationName_object(NSApplicationDidBecomeActiveNotification, Some(&app));
    }
    flush_main_queue(&app);
    assert_eq!(
        win_modal.level(),
        NSNormalWindowLevel + 2,
        "modal dialog must sit above owned non-dialog children while active"
    );
    let active_order = z_order_at(
        mtm,
        overlap_pt,
        &[
            win_owner.windowNumber(),
            win_a.windowNumber(),
            win_b.windowNumber(),
            win_modal.windowNumber(),
        ],
    );
    assert_eq!(
        active_order.first().copied(),
        Some(win_modal.windowNumber()),
        "modal dialog must be topmost while active: {active_order:?}"
    );
    assert_eq!(
        active_order.last().copied(),
        Some(win_owner.windowNumber()),
        "owner must be bottommost while active: {active_order:?}"
    );

    // 3. App-inactive transition drops all levels back to NSNormalWindowLevel
    //    while preserving owned windows visible and ordered above owner.
    // SAFETY: immutable AppKit notification constant.
    unsafe {
        center.postNotificationName_object(NSApplicationDidResignActiveNotification, Some(&app));
    }
    flush_main_queue(&app);
    assert_eq!(win_a.level(), NSNormalWindowLevel);
    assert_eq!(win_b.level(), NSNormalWindowLevel);
    assert_eq!(win_modal.level(), NSNormalWindowLevel);
    assert!(win_a.isVisible());
    assert!(win_b.isVisible());
    let inactive_order = z_order_at(
        mtm,
        overlap_pt,
        &[
            win_owner.windowNumber(),
            win_a.windowNumber(),
            win_b.windowNumber(),
            win_modal.windowNumber(),
        ],
    );
    assert_eq!(
        inactive_order.last().copied(),
        Some(win_owner.windowNumber()),
        "owner must remain beneath owned children and modal dialog when inactive: {inactive_order:?}"
    );

    // Close modal dialog, then focus owner while inactive: owned children must
    // stay strictly above owner in OS z-order.
    OPEN_MODAL.store(false, Ordering::SeqCst);
    until(&app, "modal dialog closes", || !win_modal.isVisible());
    FOCUS_OWNER.fetch_add(1, Ordering::SeqCst);
    settle(&app, 0.15);
    let after_focus_order = z_order_at(
        mtm,
        overlap_pt,
        &[
            win_owner.windowNumber(),
            win_a.windowNumber(),
            win_b.windowNumber(),
        ],
    );
    assert_eq!(
        after_focus_order.last().copied(),
        Some(win_owner.windowNumber()),
        "focusing owner must not bury owned children: {after_focus_order:?}"
    );

    // 4. Parent miniaturize / deminiaturize hides and restores owned children.
    win_owner.miniaturize(None);
    until(&app, "owner miniaturizes", || win_owner.isMiniaturized());
    until(&app, "owned children hide with miniaturized owner", || {
        !win_a.isVisible() && !win_b.isVisible()
    });

    win_owner.deminiaturize(None);
    until(&app, "owner deminiaturizes", || !win_owner.isMiniaturized());
    until(
        &app,
        "owned children restore with deminiaturized owner",
        || win_a.isVisible() && win_b.isVisible(),
    );
    settle(&app, 0.1);
    let after_restore_order = z_order_at(
        mtm,
        overlap_pt,
        &[
            win_owner.windowNumber(),
            win_a.windowNumber(),
            win_b.windowNumber(),
        ],
    );
    assert_eq!(
        after_restore_order.last().copied(),
        Some(win_owner.windowNumber()),
        "restored owned children must remain above owner: {after_restore_order:?}"
    );

    OPEN_B.store(false, Ordering::SeqCst);
    OPEN_A.store(false, Ordering::SeqCst);
    OPEN_OWNER.store(false, Ordering::SeqCst);
    settle(&app, 0.1);
    surface.stop();
    main.close();
    println!(
        "owned_window_ordering: verified no addChildWindow, FullScreenAuxiliary, active/inactive levels, modal ordering, and parent miniaturize/deminiaturize"
    );
}

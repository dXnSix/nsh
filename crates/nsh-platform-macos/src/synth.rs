//! Input as a user's hands give it, made in process: mouse and trackpad
//! events posted to the app as the system posts them, keys, and pictures
//! of the window. The agent of `nsh test --target macos` acts with them
//! ([`crate::agent`]).

use std::rc::Rc;

use objc2::{MainThreadMarker, rc::Retained};
use objc2_app_kit::{
    NSApplication, NSEvent, NSEventModifierFlags, NSEventType, NSMenu, NSMenuItem, NSWindow,
};
use objc2_core_foundation::CGFloat;
use objc2_foundation::{NSPoint, NSString};

use crate::surface::Surface;

/// A point of the content view (points from its top left) in window
/// coordinates (from its bottom left).
pub(crate) fn to_window(window: &NSWindow, x: f64, y: f64) -> NSPoint {
    let height = window.contentView().map_or(0.0, |v| v.frame().size.height);
    NSPoint::new(x as CGFloat, height - y as CGFloat)
}

/// How many of the agent's latest mouse events [`from_agent`] knows.
const AGENT_EVENTS: usize = 64;

thread_local! {
    /// The type and timestamp of the agent's latest mouse events: a test's
    /// window takes only these, so the user's own mouse, moving over it or
    /// resting elsewhere, never changes what a test hovers
    /// (`View::pointer`). AppKit hands the view a copy of a posted event and
    /// keeps 16 bits of its event number, which real events reach; the
    /// timestamp survives the copy to the nanosecond (rounded), and no
    /// real event shares it. With each, the window point it was made at
    /// ([`placed`]).
    static AGENT: std::cell::RefCell<std::collections::VecDeque<(NSEventType, i64, NSPoint)>> =
        const { std::cell::RefCell::new(std::collections::VecDeque::new()) };
}

/// Whether `event` is one of the agent's mouse events.
pub(crate) fn from_agent(event: &NSEvent) -> bool {
    made_at(event).is_some()
}

/// The window point the agent made `event` at, when it is one of its
/// mouse events.
fn made_at(event: &NSEvent) -> Option<NSPoint> {
    let (kind, at) = (event.r#type(), nanoseconds(event));
    AGENT.with_borrow(|events| {
        events
            .iter()
            .find(|&&(k, t, _)| k == kind && (t - at).abs() <= 1)
            .map(|&(_, _, p)| p)
    })
}

/// The agent's mouse `event` at the window point it was made at, when it
/// reaches its window somewhere else: AppKit reads a posted event's place
/// again from the window server as it takes it off the queue, and while
/// the screen is locked the window server shows the windows shrunk behind
/// the lock screen (to nine tenths, around the screen's middle), so a
/// press would land on another view than the one the agent aimed at.
/// `None` for the user's events and those where they were made.
pub(crate) fn placed(event: &NSEvent) -> Option<Retained<NSEvent>> {
    let p = made_at(event)?;
    let at = event.locationInWindow();
    if (at.x - p.x).abs() < 0.5 && (at.y - p.y).abs() < 0.5 {
        return None;
    }
    NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(
        event.r#type(),
        p,
        event.modifierFlags(),
        event.timestamp(),
        event.windowNumber(),
        None,
        event.eventNumber(),
        event.clickCount(),
        event.pressure(),
    )
}

/// `event`'s timestamp in whole nanoseconds.
fn nanoseconds(event: &NSEvent) -> i64 {
    (event.timestamp() * 1e9).round() as i64
}

#[allow(dead_code)]
pub(crate) fn mouse(window: &NSWindow, kind: NSEventType, x: f64, y: f64, clicks: isize) {
    mouse_with(window, kind, x, y, clicks, NSEventModifierFlags::empty());
}

/// A mouse event of `window` at `(x, y)` (content points).
pub(crate) fn mouse_event(
    window: &NSWindow,
    kind: NSEventType,
    x: f64,
    y: f64,
    clicks: isize,
    mods: NSEventModifierFlags,
) -> Option<Retained<NSEvent>> {
    let (window, at) = target_window(window, kind, to_window(window, x, y));
    NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(
        kind,
        at,
        mods,
        timestamp(),
        window.windowNumber(),
        None,
        0,
        clicks,
        if clicks > 0 { 1.0 } else { 0.0 },
    )
    .inspect(|event| remember(event))
}

thread_local! {
    /// The window the agent's latest button press went to, while a button
    /// is held: its drags and its release go there ([`target_window`]).
    static PRESSED: std::cell::RefCell<Option<Retained<NSWindow>>> =
        const { std::cell::RefCell::new(None) };
}

/// The window a mouse event of `kind` at `at` (a point of `window`'s, from
/// the bottom left) goes to, and the point there, as the window server
/// delivers it. A press (and a move) lands where the pointer is: over an
/// overlay's panel, the panel's. Its drags and its release stay with the
/// window the press went to, wherever the pointer is then, as the window
/// server keeps a held button's events with the window it went down in: a
/// drag preview's panel that follows the pointer never takes them (#6511).
fn target_window(
    window: &NSWindow,
    kind: NSEventType,
    at: NSPoint,
) -> (Retained<NSWindow>, NSPoint) {
    use NSEventType as T;
    match kind {
        T::LeftMouseDown | T::RightMouseDown | T::OtherMouseDown => {
            let (target, local) = crate::popup::window_at(window, at);
            PRESSED.set(Some(target.clone()));
            (target, local)
        }
        T::LeftMouseDragged
        | T::RightMouseDragged
        | T::OtherMouseDragged
        | T::LeftMouseUp
        | T::RightMouseUp
        | T::OtherMouseUp => {
            let held = if matches!(kind, T::LeftMouseUp | T::RightMouseUp | T::OtherMouseUp) {
                PRESSED.take()
            } else {
                PRESSED.with_borrow(Clone::clone)
            };
            // A panel the press closed (a menu's) is gone by the time a
            // drag's later events are made: the pointer's window takes them.
            match held.filter(|held| held.isVisible()) {
                Some(held) => {
                    let local = held.convertPointFromScreen(window.convertPointToScreen(at));
                    (held, local)
                }
                None => crate::popup::window_at(window, at),
            }
        }
        _ => crate::popup::window_at(window, at),
    }
}

/// Keeps `event` among the agent's latest ([`from_agent`], [`placed`]).
fn remember(event: &NSEvent) {
    AGENT.with_borrow_mut(|events| {
        if events.len() == AGENT_EVENTS {
            events.pop_front();
        }
        events.push_back((event.r#type(), nanoseconds(event), event.locationInWindow()));
    });
}

pub(crate) fn mouse_with(
    window: &NSWindow,
    kind: NSEventType,
    x: f64,
    y: f64,
    clicks: isize,
    mods: NSEventModifierFlags,
) {
    if let Some(event) = mouse_event(window, kind, x, y, clicks, mods) {
        // Through the event queue, as real clicks come: the event becomes
        // `NSApp.currentEvent` while it is handled (responders look at it).
        // The run loop handles it before the next step's timer.
        objc2_app_kit::NSApplication::sharedApplication(MainThreadMarker::from(window))
            .postEvent_atStart(&event, false);
    }
}

/// Seconds since the system started, as event timestamps are.
pub(crate) fn timestamp() -> f64 {
    objc2_foundation::NSProcessInfo::processInfo().systemUptime()
}

/// A scroll of `(dx, dy)`: points of a trackpad gesture in `phase` (a
/// `CGScrollPhase`), or lines of a mouse wheel (`None`), in a
/// `CGMomentumScrollPhase` (`0`: none), stamped `at` (seconds since the
/// system started).
#[allow(clippy::too_many_arguments)]
pub(crate) fn wheel_with(
    window: &NSWindow,
    x: f64,
    y: f64,
    dx: i32,
    dy: i32,
    phase: Option<i64>,
    momentum: i64,
    at: f64,
) {
    wheel_with_mods(
        window,
        x,
        y,
        dx,
        dy,
        phase,
        momentum,
        at,
        NSEventModifierFlags::empty(),
    );
}

/// Like [`wheel_with`], carrying modifier flags `mods` on the synthesized
/// scroll event.
#[allow(clippy::too_many_arguments)]
pub(crate) fn wheel_with_mods(
    window: &NSWindow,
    x: f64,
    y: f64,
    dx: i32,
    dy: i32,
    phase: Option<i64>,
    momentum: i64,
    at: f64,
    mods: NSEventModifierFlags,
) {
    use objc2_core_graphics::{CGEvent, CGEventField, CGEventFlags, CGScrollEventUnit};
    // Content follows the fingers (or the wheel), so a positive `dy`
    // (content up) is a negative delta.
    let unit = match phase {
        Some(_) => CGScrollEventUnit::Pixel,
        None => CGScrollEventUnit::Line,
    };
    let Some(event) = CGEvent::new_scroll_wheel_event2(None, unit, 2, -dy, -dx, 0) else {
        return;
    };
    let mut cg_flags = CGEventFlags(0);
    if mods.contains(NSEventModifierFlags::Shift) {
        cg_flags |= CGEventFlags::MaskShift;
    }
    if mods.contains(NSEventModifierFlags::Control) {
        cg_flags |= CGEventFlags::MaskControl;
    }
    if mods.contains(NSEventModifierFlags::Option) {
        cg_flags |= CGEventFlags::MaskAlternate;
    }
    if mods.contains(NSEventModifierFlags::Command) {
        cg_flags |= CGEventFlags::MaskCommand;
    }
    if cg_flags.0 != 0 {
        CGEvent::set_flags(Some(&event), cg_flags);
    }
    // A window-less event's `locationInWindow` is its screen point, which
    // `sendEvent:` takes as a window point: place it so that they match.
    let p = to_window(window, x, y);
    let main_height = objc2_app_kit::NSScreen::screens(MainThreadMarker::from(window))
        .firstObject()
        .map_or(0.0, |s| s.frame().size.height);
    CGEvent::set_location(
        Some(&event),
        objc2_core_foundation::CGPoint::new(p.x, main_height - p.y),
    );
    if let Some(phase) = phase {
        CGEvent::set_integer_value_field(
            Some(&event),
            CGEventField::ScrollWheelEventScrollPhase,
            phase,
        );
    }
    if momentum != 0 {
        CGEvent::set_integer_value_field(
            Some(&event),
            CGEventField::ScrollWheelEventMomentumPhase,
            momentum,
        );
    }
    // Nanoseconds, as `NSEvent.timestamp` reads it.
    CGEvent::set_timestamp(Some(&event), (at * 1e9) as u64);
    let Some(ns) = NSEvent::eventWithCGEvent(&event) else {
        return;
    };
    if momentum == 0 {
        crate::view::scripted(&ns, || window.sendEvent(&ns));
        return;
    }
    // The window drops synthesized momentum events (the system's go to
    // the view that took the gesture): hand them to the view under the
    // pointer, as AppKit would.
    let view = window.contentView().and_then(|content| {
        let local = content.convertPoint_fromView(ns.locationInWindow(), None);
        // SAFETY: a superview's point, as hitTest: takes.
        let outer = unsafe { content.superview() };
        let p = outer.map_or(local, |o| {
            o.convertPoint_fromView(ns.locationInWindow(), None)
        });
        content.hitTest(p)
    });
    if let Some(view) = view {
        crate::view::scripted(&ns, || view.scrollWheel(&ns));
    }
}

/// Posts a non-primary mouse button press or release (`button_number`: 2 =
/// middle, 3 = back, 4 = forward) at `(x, y)` in content points of `window`.
pub(crate) fn other_mouse_button(
    window: &NSWindow,
    x: f64,
    y: f64,
    button_number: i64,
    down: bool,
    mods: NSEventModifierFlags,
) {
    use objc2_core_graphics::{CGEvent, CGEventField, CGEventFlags, CGEventType, CGMouseButton};
    let kind = if down {
        NSEventType::OtherMouseDown
    } else {
        NSEventType::OtherMouseUp
    };
    let (target, at) = target_window(window, kind, to_window(window, x, y));
    let main_height = objc2_app_kit::NSScreen::screens(MainThreadMarker::from(&*target))
        .firstObject()
        .map_or(0.0, |s| s.frame().size.height);
    let screen_pt = target.convertPointToScreen(at);
    let cg_pt = objc2_core_foundation::CGPoint::new(screen_pt.x, main_height - screen_pt.y);
    let cg_type = if down {
        CGEventType::OtherMouseDown
    } else {
        CGEventType::OtherMouseUp
    };
    let Some(cg) = CGEvent::new_mouse_event(None, cg_type, cg_pt, CGMouseButton::Center) else {
        return;
    };
    CGEvent::set_integer_value_field(
        Some(&cg),
        CGEventField::MouseEventButtonNumber,
        button_number,
    );
    CGEvent::set_integer_value_field(
        Some(&cg),
        CGEventField::MouseEventWindowUnderMousePointer,
        target.windowNumber() as i64,
    );
    CGEvent::set_integer_value_field(Some(&cg), CGEventField::MouseEventClickState, 1);
    let mut cg_flags = CGEventFlags(0);
    if mods.contains(NSEventModifierFlags::Shift) {
        cg_flags |= CGEventFlags::MaskShift;
    }
    if mods.contains(NSEventModifierFlags::Control) {
        cg_flags |= CGEventFlags::MaskControl;
    }
    if mods.contains(NSEventModifierFlags::Option) {
        cg_flags |= CGEventFlags::MaskAlternate;
    }
    if mods.contains(NSEventModifierFlags::Command) {
        cg_flags |= CGEventFlags::MaskCommand;
    }
    if cg_flags.0 != 0 {
        CGEvent::set_flags(Some(&cg), cg_flags);
    }
    CGEvent::set_timestamp(Some(&cg), (timestamp() * 1e9) as u64);
    if let Some(ns) = NSEvent::eventWithCGEvent(&cg) {
        remember(&ns);
        NSApplication::sharedApplication(MainThreadMarker::from(&*target))
            .postEvent_atStart(&ns, false);
    }
}

pub(crate) fn type_text(surface: &Rc<Surface>, window: &NSWindow, text: &str) {
    for c in text.chars() {
        let s = c.to_string();
        key_event(surface, window, &s, 0, NSEventModifierFlags::empty());
    }
}

/// One modifier's flag.
pub(crate) fn modifier(name: &str) -> Option<NSEventModifierFlags> {
    Some(match name {
        "cmd" => NSEventModifierFlags::Command,
        "shift" => NSEventModifierFlags::Shift,
        "alt" => NSEventModifierFlags::Option,
        "ctrl" => NSEventModifierFlags::Control,
        _ => return None,
    })
}

/// The AppKit function character and the same virtual key code the
/// shortcut matcher reads from a physical keyboard.
fn function_key(name: &str) -> Option<(char, u16)> {
    // The test agent names Insert after the Help key on Apple keyboards.
    if name == "Help" {
        return Some(('\u{f746}', 114));
    }
    let n = name.strip_prefix('F')?.parse::<u8>().ok()?;
    let code = crate::keymap::function_key_code(n)?;
    Some((char::from_u32(0xf703 + u32::from(n))?, code))
}

pub(crate) fn key(surface: &Rc<Surface>, window: &NSWindow, name: &str) {
    let mut flags = NSEventModifierFlags::empty();
    let mut name = name;
    // `cmd++` is Command and `+`.
    while let Some((m, rest)) = name.split_once('+').filter(|(_, r)| !r.is_empty()) {
        let Some(flag) = modifier(m) else { break };
        flags |= flag;
        name = rest;
    }
    // (characters, virtual key code)
    let (chars, code): (String, u16) = match name {
        "Return" => ("\r".into(), 36),
        "Escape" => ("\u{1b}".into(), 53),
        // Shift+Tab types a backtab, which is what field editors read.
        "Tab" if flags.contains(NSEventModifierFlags::Shift) => ("\u{19}".into(), 48),
        "Tab" => ("\t".into(), 48),
        "BackSpace" => ("\u{7f}".into(), 51),
        "space" => (" ".into(), 49),
        "Up" => ("\u{f700}".into(), 126),
        "Down" => ("\u{f701}".into(), 125),
        "Left" => ("\u{f702}".into(), 123),
        "Right" => ("\u{f703}".into(), 124),
        "Page_Up" => ("\u{f72c}".into(), 116),
        "Page_Down" => ("\u{f72d}".into(), 121),
        "Home" => ("\u{f729}".into(), 115),
        "End" => ("\u{f72b}".into(), 119),
        "Delete" => ("\u{f728}".into(), 117),
        f if let Some((c, code)) = function_key(f) => {
            // With the Function flag, as a keyboard's function keys have it:
            // without it AppKit does not match one to a menu item's key
            // equivalent.
            flags |= NSEventModifierFlags::Function;
            (c.to_string(), code)
        }
        // Shift types the shifted character, which menus' key
        // equivalents match (`cmd+shift+z` is Redo's `Z`). A character's
        // key is the US layout's, as a real event's would be.
        other => {
            let mut chars = other.chars();
            let code = match (chars.next(), chars.next()) {
                (Some(c), None) => {
                    crate::input::us_typing_key(c).map_or(crate::input::NO_KEY, |(code, _)| code)
                }
                _ => crate::input::NO_KEY,
            };
            if flags.contains(NSEventModifierFlags::Shift) {
                let mut one = other.chars();
                let typed = match (one.next(), one.next()) {
                    (Some(c), None) => nsh_core::keymap::shifted(c).to_string(),
                    _ => other.to_uppercase(),
                };
                (typed, code)
            } else {
                (other.into(), code)
            }
        }
    };
    key_event(surface, window, &chars, code, flags);
}

pub(crate) fn key_event(
    surface: &Rc<Surface>,
    window: &NSWindow,
    chars: &str,
    code: u16,
    flags: NSEventModifierFlags,
) {
    // The window holding the focus: an overlay's panel ([`crate::popup`]).
    let window = &*crate::popup::focus_window(window);
    let s = NSString::from_str(chars);
    for kind in [NSEventType::KeyDown, NSEventType::KeyUp] {
        let event = NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(
            kind,
            NSPoint::new(0.0, 0.0),
            flags,
            timestamp(),
            window.windowNumber(),
            None,
            &s,
            &s,
            false,
            code,
        );
        let Some(event) = event else { continue };
        let app = NSApplication::sharedApplication(MainThreadMarker::from(window));
        // Key equivalents (menus) and key monitors (`nsh/keymap` and the
        // raw keys of focused views, `nsh/keyboard`) are the
        // application's, which hands the key to its key window.
        if window.isKeyWindow() {
            app.sendEvent(&event);
        } else if kind == NSEventType::KeyDown && crate::keymap::fires(surface, &event) {
            // The app's key monitor never sees a window's own events: it
            // gets the key first, as it would in the key window (the test
            // window often is not one, its app left in the background).
        } else if kind == NSEventType::KeyDown && crate::keyboard::key_down(surface, &event) {
            // The focused view captured the key: no menu, no default.
        } else if kind == NSEventType::KeyUp && crate::keyboard::key_up(surface, &event) {
            // The release of a captured key.
        } else if kind == NSEventType::KeyDown && key_equivalent(window, &app, &event) {
            // A key equivalent of the window's views (Command keys) or of
            // the main menu, sent where the application would send it to
            // its key window: this one is not (an app run in the
            // background has none).
        } else if flags.contains(NSEventModifierFlags::Command) {
            app.sendEvent(&event);
        } else {
            window.sendEvent(&event);
        }
    }
}

/// Whether a key equivalent took the key-down `event`: a Command key's, of
/// `window`'s views, else the main menu's item for it (any modifiers, as in
/// the key window), in the order the application tries them. A menu's
/// action goes to its item's target, else down `window`'s responder chain
/// from its first responder: AppKit's own search for a target starts at
/// the key window, which an app in the background has none of.
fn key_equivalent(window: &NSWindow, app: &NSApplication, event: &NSEvent) -> bool {
    if event
        .modifierFlags()
        .contains(NSEventModifierFlags::Command)
        && window.performKeyEquivalent(event)
    {
        return true;
    }
    let Some(item) = app.mainMenu().and_then(|menu| menu_item(&menu, event)) else {
        return false;
    };
    let Some(action) = item.action() else {
        return false;
    };
    // SAFETY: `action` is the item's own, and the item is its sender, as
    // when the menu sends it.
    unsafe {
        match item.target() {
            Some(target) => app.sendAction_to_from(action, Some(&target), Some(&item)),
            None => crate::popup::focus_window(window)
                .firstResponder()
                .is_some_and(|responder| responder.tryToPerform_with(action, Some(&item))),
        }
    }
}

/// The item of `menu` (or of its submenus) whose key equivalent key-down
/// `event` is. Not whether it is enabled: AppKit validates that against
/// the key window's responders, and with none every item looks disabled
/// once the menu has been validated; an item nothing answers does nothing
/// when sent, and one the app disabled has an action nothing answers.
fn menu_item(menu: &NSMenu, event: &NSEvent) -> Option<Retained<NSMenuItem>> {
    let flags =
        event.modifierFlags() & (key_equivalent_modifiers() | NSEventModifierFlags::Function);
    let key = event
        .charactersIgnoringModifiers()?
        .to_string()
        .to_lowercase();
    find_item(menu, flags, &key)
}

/// The modifiers a menu item's key equivalent can name.
fn key_equivalent_modifiers() -> NSEventModifierFlags {
    NSEventModifierFlags::Command
        | NSEventModifierFlags::Shift
        | NSEventModifierFlags::Option
        | NSEventModifierFlags::Control
}

/// [`menu_item`]'s search, for the event's `flags` (of those modifiers and Fn)
/// and lower-case `key`.
fn find_item(
    menu: &NSMenu,
    flags: NSEventModifierFlags,
    key: &str,
) -> Option<Retained<NSMenuItem>> {
    for item in menu.itemArray() {
        if let Some(submenu) = item.submenu() {
            if item.action() == Some(crate::chrome::disabled()) {
                continue;
            }
            if let Some(found) = find_item(&submenu, flags, key) {
                return Some(found);
            }
            continue;
        }
        let equivalent = item.keyEquivalent().to_string();
        if equivalent.is_empty() {
            continue;
        }
        let mask = item.keyEquivalentModifierMask();
        // An item of the Fn (Globe) key (Fn+D Dictation, Fn+F Full Screen)
        // wants it held; other items take a key with or without it, as the
        // keyboard's function keys and arrows carry it.
        if mask.contains(NSEventModifierFlags::Function)
            && !flags.contains(NSEventModifierFlags::Function)
        {
            continue;
        }
        // An upper-case equivalent means Shift with its lower case.
        let mut wanted = mask & key_equivalent_modifiers();
        if equivalent.chars().any(char::is_uppercase) {
            wanted |= NSEventModifierFlags::Shift;
        }
        if wanted == flags & key_equivalent_modifiers()
            && if equivalent.is_ascii() {
                equivalent.eq_ignore_ascii_case(key)
            } else {
                equivalent.to_lowercase() == key
            }
        {
            return Some(item);
        }
    }
    None
}

pub(crate) use crate::capture::{composited_image, front_to_back, order_by_z, shot};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn insert_sends_the_help_function_key() {
        assert_eq!(function_key("Help"), Some(('\u{f746}', 114)));
    }

    #[test]
    fn function_keys_use_the_keyboard_codes_through_f20() {
        assert_eq!(function_key("F1"), Some(('\u{f704}', 122)));
        assert_eq!(function_key("F12"), Some(('\u{f70f}', 111)));
        assert_eq!(function_key("F13"), Some(('\u{f710}', 105)));
        assert_eq!(function_key("F20"), Some(('\u{f717}', 90)));
        assert_eq!(function_key("F21"), None);
        assert_eq!(function_key("F"), None);
    }

    /// A left press at `(x, y)` (window points) stamped `at`.
    fn press(x: f64, y: f64, at: f64) -> Retained<NSEvent> {
        NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(
            NSEventType::LeftMouseDown,
            NSPoint::new(x, y),
            NSEventModifierFlags::empty(),
            at,
            0,
            None,
            0,
            1,
            1.0,
        )
        .expect("a mouse event")
    }

    #[test]
    fn an_agent_press_read_elsewhere_goes_back_where_it_was_made() {
        let made = press(119.5, 70.0, 1000.25);
        remember(&made);
        // The same press as AppKit took it off the queue on a locked screen.
        let read = press(52.8, 23.7, 1000.25);
        let back = placed(&read).expect("put back");
        let at = back.locationInWindow();
        assert_eq!((at.x, at.y), (119.5, 70.0));
        assert!(from_agent(&back));
        assert_eq!(back.clickCount(), 1);
        assert!(placed(&made).is_none(), "where it was made: as it is");
        assert!(
            placed(&press(52.8, 23.7, 1001.0)).is_none(),
            "the user's: as it is"
        );
    }
}

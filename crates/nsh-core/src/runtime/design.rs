//! `nsh/design`: an app shown in a design tool, which draws the app's
//! windows in its own and drives them (`docs/dev/design-mode.md`). The
//! tool starts the app with `NSH_DESIGN_SOCKET` set to where it listens: a
//! Unix socket's path, or `tcp:<host>:<port>` (any platform). The
//! platform's design host calls [`connect`] at start; this module keeps the
//! connection, one JSON object a line both ways:
//!
//! - `{"hello":{}}` once connected (`{"hello":{"token":…}}` when the tool
//!   gave the run a token, [`TOKEN`]); then for each window of the app's own
//!   (`Window.open`, named by its `id`) a `{"surface":{"id":…,"width":…,
//!   "height":…, <handle>}}` line whenever it changes, where the handle is
//!   what the tool draws the window with, the platform's
//!   ([`DesignWindow::handle`]: `"context"`, the Core Animation context, on
//!   macOS; `"hwnd"` on Windows; `"wayland"`, the window's number, on Linux), and
//!   `{"surface":{"id":…,"gone":true}}` when it closed ([`report`]).
//! - The tool's `pointer`, `wheel`, `key`, `resize`, `viewport` and `live`
//!   messages are the platform's input, delivered to that window ([`INPUT`]);
//!   every other message is the app's, taken with `design.next()`, and what
//!   the app sends (`design.send()`) goes to the tool.
//! - When the connection closes, the tool has gone: the platform stops the
//!   app.
//!
//! In a dev build (feature `inspect`) the module also reads what the
//! windows show for the tool: `design.layers()`, the live tree under each
//! view whose test id starts with a prefix the tool chose, with the
//! component instances that rendered it, a view that hosts a Rust
//! component as that component and under it what the app gave it;
//! `design.detail()`, one layer in full, a host with what its component
//! takes; and `design.setOverrides()`, classes and states put on every
//! element written at a place in the source, again whenever it is made
//! anew. Without the hooks they answer nothing.
//!
//! For a tool that shows the app's windows as pictures, a dev build with
//! the hooks also has [`settled`] (`design.settled()`: a window has
//! been quiet for [`SETTLE_QUIET`], at most [`SETTLE_LIMIT`]) and
//! [`picture`] (`design.picture()`: the window's content drawn into a
//! file the tool names, with its full layer tree and the source modules it
//! uses), both the platform's to answer ([`PictureHooks`]), and tells the
//! tool which modules each hot update ran again ([`hot_updated`]:
//! `{"hotUpdate":{"modules":[…]}}`). Elsewhere they reject ([`codes`]).
//!
//! One design host per process: a design tool starts the app for itself.

use std::{
    collections::{HashMap, VecDeque},
    io::{BufRead, BufReader, Write},
    path::PathBuf,
    sync::{
        Arc, Condvar, Mutex, OnceLock,
        atomic::{AtomicUsize, Ordering},
    },
    task::{Poll, Waker},
    time::{Duration, Instant},
};

use crate::{
    JsonValue,
    element::{JsError, module},
    geometry::{Bounds, Points},
};

/// The variable naming where the tool listens.
pub const SOCKET: &str = "NSH_DESIGN_SOCKET";

/// The variable holding the token the tool made for this run: when it is
/// set and not empty, the hello carries it (`{"hello":{"token":…}}`), so a
/// tool listening on a TCP port (any process of the machine can connect to
/// one) knows the connection is the app it started. It is never logged.
pub const TOKEN: &str = "NSH_DESIGN_TOKEN";

/// The id of the live mounted design window (`Window.open`'s `id`) targeted by
/// direct low-latency `design.overrideNode` and `design.mountedBoxes` RPCs.
pub const MOUNT_WINDOW: &str = "mounted";

/// Callback installed by `nsh-js` on the JS engine thread to apply or clear
/// reactive TSX component prop overrides for a source-stamped call site
/// (`"<module>:<line>:<column>"`). Passing `None` clears overrides for `stamp`.
/// Returns `true` when the override map accepted the update.
pub type JsPropOverrideHook =
    Box<dyn Fn(&str, Option<&serde_json::Map<String, JsonValue>>) -> bool>;

crate::pooled_thread_local! {
    static JS_PROP_OVERRIDE_HOOK: std::cell::RefCell<Option<JsPropOverrideHook>> =
        const { std::cell::RefCell::new(None) };
    static LIVE_JS_PROP_STAMPS: std::cell::RefCell<std::collections::HashSet<String>> =
        std::cell::RefCell::new(std::collections::HashSet::new());
}

/// Registers (or clears with `None`) the current thread's dev reactive TSX
/// prop-override handler invoked by `design.overrideJsProps(stamp, props)`.
/// Returns the previous handler, if any.
pub fn set_js_prop_override_hook(hook: Option<JsPropOverrideHook>) -> Option<JsPropOverrideHook> {
    LIVE_JS_PROP_STAMPS.with_borrow_mut(|stamps| stamps.clear());
    JS_PROP_OVERRIDE_HOOK.with_borrow_mut(|slot| std::mem::replace(slot, hook))
}

/// Dispatches a `design.overrideJsProps(stamp, props)` call to the registered
/// JS prop-override hook on the current thread. Returns `false` when no hook is
/// registered or in builds without feature `inspect`.
pub fn override_js_props(stamp: &str, props: Option<&serde_json::Map<String, JsonValue>>) -> bool {
    if !cfg!(feature = "inspect") {
        return false;
    }
    // Temporarily take the hook so re-entrant JS execution can never panic on
    // a held `RefCell` borrow.
    let hook = JS_PROP_OVERRIDE_HOOK.with_borrow_mut(Option::take);
    let Some(hook) = hook else {
        return false;
    };
    let applied = hook(stamp, props);
    JS_PROP_OVERRIDE_HOOK.with_borrow_mut(|slot| {
        if slot.is_none() {
            *slot = Some(hook);
        }
    });
    if applied {
        LIVE_JS_PROP_STAMPS.with_borrow_mut(|stamps| {
            if props.is_some() {
                stamps.insert(stamp.to_owned());
            } else {
                stamps.remove(stamp);
            }
        });
    }
    applied
}

#[cfg(feature = "inspect")]
fn has_live_js_prop_overrides() -> bool {
    LIVE_JS_PROP_STAMPS.with_borrow(|stamps| !stamps.is_empty())
}

/// The tool's messages that are a window's input, which the platform
/// delivers: `{"pointer":{"id","kind":"down|drag|up|move","x","y"}}` (points
/// from the window's content's top left), `{"wheel":{"id","x","y","dx",
/// "dy"}}` (content moves up for a positive `dy`), `{"key":{"id","down",
/// "key","shift","control","alt","meta","repeat"}}` (a key as the DOM names
/// it), `{"resize":{"id","width","height"}}`,
/// `{"viewport":{"id","x","y","width","height","scale"}}` (a cropped,
/// high-DPI live slice in content points, or `{"viewport":{"id"}}` to reset
/// to the full window at display backing scale), and
/// `{"live":{"id":"mounted","active":true|false}}` (attaches or detaches the
/// mounted design window in the OS compositor).
pub const INPUT: [&str; 6] = ["pointer", "wheel", "key", "resize", "viewport", "live"];

/// Optional environment variable overriding [`connect`]'s initial connection
/// deadline in milliseconds (default `30_000` ms, clamped `>= 200` ms).
pub const CONNECT_TIMEOUT: &str = "NSH_DESIGN_CONNECT_TIMEOUT_MS";

const DEFAULT_CONNECT_TIMEOUT_MS: u64 = 30_000;
const MIN_CONNECT_TIMEOUT_MS: u64 = 200;

fn parse_connect_timeout_ms(raw: Option<&str>) -> Duration {
    let ms = raw
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|s| s.parse::<u64>().ok())
        .map_or(DEFAULT_CONNECT_TIMEOUT_MS, |ms| {
            ms.max(MIN_CONNECT_TIMEOUT_MS)
        });
    Duration::from_millis(ms)
}

fn connect_timeout() -> Duration {
    parse_connect_timeout_ms(std::env::var(CONNECT_TIMEOUT).ok().as_deref())
}

#[cfg(unix)]
fn parent_orphaned() -> bool {
    // SAFETY: `getppid` is unconditionally safe and thread-safe on POSIX.
    unsafe { libc::getppid() == 1 }
}

#[cfg(not(unix))]
fn parent_orphaned() -> bool {
    false
}

/// What the platform does for the connection.
pub struct DesignHooks {
    /// Takes a message of [`INPUT`], from the connection's thread, to
    /// deliver on the platform's main thread in order.
    pub input: Box<dyn Fn(JsonValue) + Send + Sync>,
    /// The tool's connection closed: stop the app (and the dev session
    /// that runs it).
    pub closed: Box<dyn FnOnce() + Send>,
}

/// The connection's writing half.
trait Line: Write + Send {}
impl<T: Write + Send> Line for T {}

static LINE: Mutex<Option<Box<dyn Line>>> = Mutex::new(None);
static ATTACHED: OnceLock<()> = OnceLock::new();

/// The tool's messages the app has not taken yet, and the `next()` calls
/// waiting for one.
struct Inbox {
    messages: VecDeque<JsonValue>,
    waiting: Vec<Waker>,
}

static INBOX: Mutex<Inbox> = Mutex::new(Inbox {
    messages: VecDeque::new(),
    waiting: Vec::new(),
});

/// Where the tool listens ([`SOCKET`]), if this process was started as a
/// design host.
pub fn endpoint() -> Option<String> {
    std::env::var(SOCKET).ok().filter(|e| !e.is_empty())
}

/// Makes this process a design host connected to the tool at `endpoint`
/// ([`endpoint`]): a thread connects (the tool may start listening after
/// the app starts, up to [`CONNECT_TIMEOUT`]), says hello and hands on the
/// tool's messages. Called once, by the platform, before the app starts;
/// `false` when it was called before.
pub fn connect(endpoint: String, hooks: DesignHooks) -> bool {
    if ATTACHED.set(()).is_err() {
        return false;
    }
    spawn_connection(endpoint, connect_timeout(), hooks)
}

fn spawn_connection(endpoint: String, timeout: Duration, hooks: DesignHooks) -> bool {
    std::thread::Builder::new()
        .name("nsh-design".to_owned())
        .spawn(move || {
            let started = Instant::now();
            let reader = loop {
                let per_try = timeout
                    .saturating_sub(started.elapsed())
                    .clamp(Duration::from_millis(50), Duration::from_secs(1));
                match open(&endpoint, per_try) {
                    Ok((reader, writer)) => {
                        *LINE.lock().unwrap_or_else(|e| e.into_inner()) = Some(writer);
                        break reader;
                    }
                    Err(_) => {
                        if started.elapsed() >= timeout || parent_orphaned() {
                            log::warn!(
                                target: "nsh::design",
                                "design tool did not accept connection before timeout or parent exited; stopping"
                            );
                            (hooks.closed)();
                            return;
                        }
                        let sleep_for = timeout
                            .saturating_sub(started.elapsed())
                            .min(Duration::from_millis(200));
                        if !sleep_for.is_zero() {
                            std::thread::sleep(sleep_for);
                        }
                        if started.elapsed() >= timeout || parent_orphaned() {
                            log::warn!(
                                target: "nsh::design",
                                "design tool did not accept connection before timeout or parent exited; stopping"
                            );
                            (hooks.closed)();
                            return;
                        }
                    }
                }
            };
            log::info!(target: "nsh::design", "connected to the design tool");
            send_line(&hello(token().as_deref()));
            for line in reader.lines() {
                let Ok(line) = line else { break };
                match serde_json::from_str::<JsonValue>(&line) {
                    Ok(message) if is_input(&message) => (hooks.input)(message),
                    Ok(message) => deliver(message),
                    Err(_) => {
                        log::warn!(target: "nsh::design", "the design tool sent a line that is not JSON")
                    }
                }
            }
            log::info!(target: "nsh::design", "the design tool closed its connection; stopping");
            *LINE.lock().unwrap_or_else(|e| e.into_inner()) = None;
            (hooks.closed)();
        })
        .is_ok()
}

/// The token the tool gave for this run ([`TOKEN`]), if any: never logged.
fn token() -> Option<String> {
    std::env::var(TOKEN).ok().filter(|t| !t.is_empty())
}

/// The first line to the tool: `{"hello":{}}`, with the run's `token` when
/// the tool gave one (`{"hello":{"token":…}}`), so that a tool listening on
/// a TCP port takes only the app it started.
fn hello(token: Option<&str>) -> JsonValue {
    match token {
        Some(token) => serde_json::json!({ "hello": { "token": token } }),
        None => serde_json::json!({ "hello": {} }),
    }
}

/// A connection to `endpoint`: its reading and writing halves.
fn open(
    endpoint: &str,
    tcp_timeout: Duration,
) -> std::io::Result<(Box<dyn BufRead + Send>, Box<dyn Line>)> {
    if let Some(address) = endpoint.strip_prefix("tcp:") {
        use std::net::ToSocketAddrs as _;
        let mut last_err = None;
        for addr in address.to_socket_addrs()? {
            match std::net::TcpStream::connect_timeout(&addr, tcp_timeout) {
                Ok(stream) => {
                    let _ = stream.set_nodelay(true);
                    let writer = stream.try_clone()?;
                    return Ok((Box::new(BufReader::new(stream)), Box::new(writer)));
                }
                Err(err) => last_err = Some(err),
            }
        }
        return Err(last_err.unwrap_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::InvalidInput, "no socket addresses")
        }));
    }
    #[cfg(unix)]
    {
        let stream = std::os::unix::net::UnixStream::connect(endpoint)?;
        let writer = stream.try_clone()?;
        Ok((Box::new(BufReader::new(stream)), Box::new(writer)))
    }
    #[cfg(not(unix))]
    {
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "NSH_DESIGN_SOCKET: a Unix socket's path; name tcp:<host>:<port> here",
        ))
    }
}

/// Whether this process is a design host ([`connect`]): what the app's
/// script reads as `design.active()` and a Rust view as
/// [`crate::element::design_mode`].
pub fn attached() -> bool {
    ATTACHED.get().is_some()
}

/// Whether `message` is a window's input ([`INPUT`]).
pub fn is_input(message: &JsonValue) -> bool {
    INPUT.iter().any(|kind| message.get(kind).is_some())
}

fn send_line(message: &JsonValue) {
    if let Some(line) = LINE.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        let _ = line.write_all(format!("{message}\n").as_bytes());
        let _ = line.flush();
    }
}

/// Extracts the target item id from a `resizeMounted` message, if `message` is one.
fn resize_mounted_id(message: &JsonValue) -> Option<&str> {
    message
        .get("resizeMounted")
        .and_then(|v| v.get("id"))
        .and_then(JsonValue::as_str)
}

/// Pushes `message` into the design inbox, coalescing any superseded `resizeMounted` messages so
/// high-frequency drag-resize never builds up a FIFO backlog of stale intermediate sizes.
fn coalesce_inbox(queue: &mut VecDeque<JsonValue>, message: JsonValue) {
    if let Some(id) = resize_mounted_id(&message) {
        let target = id.to_owned();
        queue.retain(|existing| resize_mounted_id(existing) != Some(target.as_str()));
        queue.push_back(message);
        return;
    }
    if message.get("unmount").is_some() || message.get("reset").is_some() {
        queue.retain(|existing| resize_mounted_id(existing).is_none());
        queue.push_back(message);
        return;
    }
    let superseded_id = message
        .get("mount")
        .or_else(|| message.get("pictureBatch"))
        .or_else(|| message.get("picture"))
        .and_then(|v| v.get("spec"))
        .and_then(|s| s.get("id"))
        .and_then(JsonValue::as_str)
        .map(str::to_owned);
    if let Some(target) = superseded_id {
        queue.retain(|existing| resize_mounted_id(existing) != Some(target.as_str()));
    }
    queue.push_back(message);
}

/// Hands the app a message of the tool's, from any thread.
pub fn deliver(message: JsonValue) {
    let waiting = {
        let mut inbox = INBOX.lock().unwrap_or_else(|e| e.into_inner());
        coalesce_inbox(&mut inbox.messages, message);
        std::mem::take(&mut inbox.waiting)
    };
    for waker in waiting {
        waker.wake();
    }
}

/// A window of the app's own as the tool sees it.
#[derive(Debug, Clone, PartialEq)]
pub struct DesignWindow {
    /// Its `id` (`Window.open`).
    pub id: String,
    /// What the tool draws it with: `("context", <CAContext id>)` on macOS,
    /// `("hwnd", <HWND>)` on Windows, `("wayland", <window number>)` on Linux.
    pub handle: (&'static str, u64),
    /// Its content's size.
    pub size: crate::geometry::Size<crate::geometry::Points>,
    /// Backing pixels-per-point scale of the window's uncropped surface (`1.0` when point-scaled).
    pub scale: f64,
}

/// A cropped, scaled live view of a design window's content: what the
/// window's live surface actually presents when zoomed in past its
/// display's backing scale (in content points from the top left, at
/// `scale` pixels a point).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DesignViewport {
    /// Left edge of the presented slice in content points.
    pub x: f64,
    /// Top edge of the presented slice in content points.
    pub y: f64,
    /// Width of the presented slice in content points.
    pub width: f64,
    /// Height of the presented slice in content points.
    pub height: f64,
    /// Pixels per point the slice is rasterized at.
    pub scale: f64,
}

/// Default maximum backing pixel edge for uncropped [`DesignViewportRequest::ScaleOnly`]
/// live viewports when `maxPixels` is omitted from the wire payload.
pub const DEFAULT_VIEWPORT_MAX_PIXELS: f64 = 4096.0;

/// A parsed design-mode `"viewport"` wire command request:
/// - `ScaleOnly`: render the full uncropped window at a higher backing scale
///   bounded by `max_pixels` along the longest pixel edge.
/// - `Cropped`: render only a cropped content slice at `scale`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum DesignViewportRequest {
    /// Uncropped window at `scale` pixels/point, clamped so neither backing
    /// edge exceeds `max_pixels`.
    ScaleOnly {
        /// Requested backing pixels-per-point scale.
        scale: f64,
        /// Maximum backing pixels allowed along the longest surface edge.
        max_pixels: f64,
    },
    /// Cropped content slice at `scale` pixels/point.
    Cropped(DesignViewport),
}

/// Resolved render-target geometry for a design-mode window frame.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DesignViewportTarget {
    /// Backing swap-chain / render-target dimensions in physical pixels.
    pub size: (u32, u32),
    /// Backing pixels-per-point rasterization scale.
    pub scale: f32,
    /// Top-left draw origin in content points (`(0.0, 0.0)` for uncropped).
    pub origin: (f32, f32),
    /// Cropped viewport slice actually targeted (`None` when uncropped).
    pub wanted_viewport: Option<DesignViewport>,
}

/// Parses a `"viewport"` wire command body (`{ id, ... }`):
/// - Clear: `{ "id": "mounted" }` -> `None`
/// - `ScaleOnly`: `{ "id": "mounted", "scale": 4.0, "maxPixels": 4096 }` (with
///   `width`/`height` omitted; `maxPixels` defaults to [`DEFAULT_VIEWPORT_MAX_PIXELS`])
/// - `Cropped`: `{ "id": "mounted", "x": 0, "y": 0, "width": 200, "height": 80, "scale": 4.0 }`
pub fn parse_viewport_request(body: &JsonValue) -> Option<DesignViewportRequest> {
    let scale = body.get("scale")?.as_f64()?;
    if !(scale.is_finite() && scale > 0.0) {
        return None;
    }
    let scale = scale.clamp(0.01, 16.0);

    let has_width = body.get("width").is_some_and(|v| !v.is_null());
    let has_height = body.get("height").is_some_and(|v| !v.is_null());
    if has_width || has_height {
        let width = body.get("width")?.as_f64()?;
        let height = body.get("height")?.as_f64()?;
        let x = match body.get("x") {
            None | Some(JsonValue::Null) => 0.0,
            Some(v) => v.as_f64()?,
        };
        let y = match body.get("y") {
            None | Some(JsonValue::Null) => 0.0,
            Some(v) => v.as_f64()?,
        };
        if !(width.is_finite()
            && width > 0.0
            && height.is_finite()
            && height > 0.0
            && x.is_finite()
            && y.is_finite())
        {
            return None;
        }
        return Some(DesignViewportRequest::Cropped(DesignViewport {
            x: x.max(0.0),
            y: y.max(0.0),
            width,
            height,
            scale,
        }));
    }

    let max_pixels = match body.get("maxPixels") {
        None | Some(JsonValue::Null) => DEFAULT_VIEWPORT_MAX_PIXELS,
        Some(v) => {
            let px = v.as_f64()?;
            if !(px.is_finite() && px > 0.0) {
                return None;
            }
            px.max(1.0)
        }
    };
    Some(DesignViewportRequest::ScaleOnly { scale, max_pixels })
}

/// Computes the effective pixels-per-point backing scale for an uncropped
/// `ScaleOnly` design viewport: clamps `requested_scale` so neither logical
/// edge exceeds `max_pixels`, while never dropping below `min_scale`.
pub fn clamp_scale_only(
    requested_scale: f64,
    max_pixels: f64,
    logical_width: f64,
    logical_height: f64,
    min_scale: f64,
) -> f64 {
    let floor = if min_scale.is_finite() && min_scale > 0.0 {
        min_scale
    } else {
        1.0
    };
    let longest = logical_width.max(logical_height);
    if !(longest.is_finite() && longest > 0.0) {
        return floor;
    }
    let cap = if max_pixels.is_finite() && max_pixels > 0.0 {
        max_pixels / longest
    } else {
        requested_scale
    };
    requested_scale.min(cap).max(floor)
}

/// Resolves the render target size, rasterization scale, draw origin, and
/// reported cropped viewport for a design window frame.
pub fn resolve_design_viewport_target(
    request: Option<DesignViewportRequest>,
    window_pixels: (u32, u32),
    display_scale: f32,
) -> DesignViewportTarget {
    match request {
        Some(DesignViewportRequest::Cropped(vp)) => {
            let pw = (vp.width * vp.scale).round().max(1.0) as u32;
            let ph = (vp.height * vp.scale).round().max(1.0) as u32;
            DesignViewportTarget {
                size: (pw, ph),
                scale: vp.scale as f32,
                origin: (vp.x as f32, vp.y as f32),
                wanted_viewport: Some(DesignViewport {
                    x: vp.x,
                    y: vp.y,
                    width: f64::from(pw) / vp.scale,
                    height: f64::from(ph) / vp.scale,
                    scale: vp.scale,
                }),
            }
        }
        Some(DesignViewportRequest::ScaleOnly { scale, max_pixels }) => {
            let ds = f64::from(display_scale);
            if !(ds.is_finite() && ds > 0.0) || window_pixels.0 == 0 || window_pixels.1 == 0 {
                return DesignViewportTarget {
                    size: window_pixels,
                    scale: display_scale,
                    origin: (0.0, 0.0),
                    wanted_viewport: None,
                };
            }
            let lw = f64::from(window_pixels.0) / ds;
            let lh = f64::from(window_pixels.1) / ds;
            if !(lw > 0.0 && lh > 0.0) {
                return DesignViewportTarget {
                    size: window_pixels,
                    scale: display_scale,
                    origin: (0.0, 0.0),
                    wanted_viewport: None,
                };
            }
            let eff_scale = clamp_scale_only(scale, max_pixels, lw, lh, ds);
            let pw = (lw * eff_scale).round().max(1.0) as u32;
            let ph = (lh * eff_scale).round().max(1.0) as u32;
            DesignViewportTarget {
                size: (pw, ph),
                scale: eff_scale as f32,
                origin: (0.0, 0.0),
                wanted_viewport: None,
            }
        }
        None => DesignViewportTarget {
            size: window_pixels,
            scale: display_scale,
            origin: (0.0, 0.0),
            wanted_viewport: None,
        },
    }
}

/// Whether a design-mode window should retire its existing shared DXGI swap
/// chain before drawing the next frame instead of resizing it in place.
///
/// Retires only when switching viewport mode (`Cropped` vs uncropped), changing
/// the cropped slice, or changing effective backing scale — never on ordinary
/// logical window size growth during uncropped `ScaleOnly` live drag-resize.
pub fn should_retire_design_swap_chain(
    presented_viewport: Option<DesignViewport>,
    presented_scale: f32,
    wanted_viewport: Option<DesignViewport>,
    wanted_scale: f32,
) -> bool {
    if !(presented_scale > 0.0 && presented_scale.is_finite()) {
        return false;
    }
    wanted_viewport != presented_viewport || (wanted_scale - presented_scale).abs() > 1e-4
}

/// An open `beyond_root` overlay popup of a live design window, backed by its
/// own shared composition surface handle (Windows DirectComposition).
#[derive(Debug, Clone, PartialEq)]
pub struct DesignPopup {
    /// Shared DirectComposition surface handle in the design host process.
    pub surface: u64,
    /// Popup surface rectangle left edge in host window points.
    pub x: f32,
    /// Popup surface rectangle top edge in host window points.
    pub y: f32,
    /// Popup surface width in host window points.
    pub width: f32,
    /// Popup surface height in host window points.
    pub height: f32,
    /// Rasterization scale (pixels per point) of the popup swap chain.
    pub scale: f32,
    /// Overlay interactive hit rectangle left edge in host window points.
    pub hit_x: f32,
    /// Overlay interactive hit rectangle top edge in host window points.
    pub hit_y: f32,
    /// Overlay interactive hit rectangle width in host window points.
    pub hit_width: f32,
    /// Overlay interactive hit rectangle height in host window points.
    pub hit_height: f32,
}

type ToldEntry = (
    DesignWindow,
    Vec<(&'static str, u64)>,
    Option<DesignViewport>,
    Vec<DesignPopup>,
);

static TOLD: Mutex<Option<HashMap<String, ToldEntry>>> = Mutex::new(None);

fn surface_line(
    window: &DesignWindow,
    extra: &[(&'static str, u64)],
    viewport: Option<DesignViewport>,
    popups: &[DesignPopup],
) -> JsonValue {
    let mut surface = serde_json::json!({
        "id": window.id,
        "width": f64::from(window.size.width.0),
        "height": f64::from(window.size.height.0),
    });
    surface[window.handle.0] = window.handle.1.into();
    if window.scale > 0.0 && window.scale.is_finite() {
        surface["scale"] = window.scale.into();
    }
    for &(key, value) in extra {
        surface[key] = value.into();
    }
    if let Some(vp) = viewport {
        surface["viewport"] = serde_json::json!({
            "x": vp.x,
            "y": vp.y,
            "width": vp.width,
            "height": vp.height,
            "scale": vp.scale,
        });
    }
    if !popups.is_empty() {
        surface["popups"] = JsonValue::Array(
            popups
                .iter()
                .map(|p| {
                    serde_json::json!({
                        "surface": p.surface,
                        "x": f64::from(p.x),
                        "y": f64::from(p.y),
                        "width": f64::from(p.width),
                        "height": f64::from(p.height),
                        "scale": f64::from(p.scale),
                        "hitX": f64::from(p.hit_x),
                        "hitY": f64::from(p.hit_y),
                        "hitWidth": f64::from(p.hit_width),
                        "hitHeight": f64::from(p.hit_height),
                    })
                })
                .collect(),
        );
    }
    serde_json::json!({ "surface": surface })
}

/// The app's windows now (shown, with a handle the tool can draw): tells
/// the tool of those new or changed since the last call, and of those gone.
/// The platform calls it on a timer.
pub fn report(windows: &[DesignWindow]) {
    let entries: Vec<(&DesignWindow, &[(&'static str, u64)])> =
        windows.iter().map(|w| (w, &[][..])).collect();
    report_extra(&entries);
}

/// Like [`report`], with extra numeric fields added to each window's
/// `surface` line (such as a shared composition surface handle and owning
/// process id on Windows). A change in any extra field reports the window
/// again.
pub fn report_extra(windows: &[(&DesignWindow, &[(&'static str, u64)])]) {
    let entries: Vec<ReportedWindow<'_>> =
        windows.iter().map(|&(w, extra)| (w, extra, None)).collect();
    report_with_viewport(&entries);
}

/// A window [`report_with_viewport`] tells the tool of: the window, the
/// extra numeric fields of its `surface` line, and the cropped/scaled live
/// [`DesignViewport`] its surface presents, if any.
pub type ReportedWindow<'a> = (
    &'a DesignWindow,
    &'a [(&'static str, u64)],
    Option<DesignViewport>,
);

/// A window [`report_with_viewport_and_popups`] tells the tool of: the window,
/// the extra numeric fields of its `surface` line, the cropped/scaled live
/// [`DesignViewport`] its surface presents (if any), and its open
/// [`DesignPopup`] overlay surfaces.
pub type ReportedWindowWithPopups<'a> = (
    &'a DesignWindow,
    &'a [(&'static str, u64)],
    Option<DesignViewport>,
    &'a [DesignPopup],
);

/// Like [`report_extra`], also carrying the optional cropped/scaled live
/// [`DesignViewport`] each window's surface currently presents.
pub fn report_with_viewport(windows: &[ReportedWindow<'_>]) {
    let entries: Vec<ReportedWindowWithPopups<'_>> = windows
        .iter()
        .map(|&(w, extra, viewport)| (w, extra, viewport, &[][..]))
        .collect();
    report_with_viewport_and_popups(&entries);
}

fn collect_report_lines(
    told: &mut HashMap<String, ToldEntry>,
    windows: &[ReportedWindowWithPopups<'_>],
) -> Vec<JsonValue> {
    let mut lines = Vec::new();
    for &(window, extra, viewport, popups) in windows {
        let changed =
            told.get(&window.id)
                .is_none_or(|(prev, prev_extra, prev_viewport, prev_popups)| {
                    prev != window
                        || prev_extra.as_slice() != extra
                        || *prev_viewport != viewport
                        || prev_popups.as_slice() != popups
                });
        if changed {
            told.insert(
                window.id.clone(),
                (window.clone(), extra.to_vec(), viewport, popups.to_vec()),
            );
            lines.push(surface_line(window, extra, viewport, popups));
        }
    }
    let gone: Vec<String> = told
        .keys()
        .filter(|id| !windows.iter().any(|(w, _, _, _)| &w.id == *id))
        .cloned()
        .collect();
    for id in gone {
        told.remove(&id);
        lines.push(serde_json::json!({ "surface": { "id": id, "gone": true } }));
    }
    lines
}

/// Like [`report_with_viewport`], also carrying any open [`DesignPopup`]
/// overlay surfaces anchored to each window.
pub fn report_with_viewport_and_popups(windows: &[ReportedWindowWithPopups<'_>]) {
    let lines = {
        let mut told = TOLD.lock().unwrap_or_else(|e| e.into_inner());
        let told = told.get_or_insert_with(HashMap::new);
        collect_report_lines(told, windows)
    };
    for line in &lines {
        send_line(line);
    }
}

/// Explicit embedding role of a native foreign surface hosted by a design tool.
///
/// Replaces platform-specific title string signaling (such as Linux Wayland
/// `"nsh-design-offscreen:<tag>"`) with a typed, cross-platform protocol field.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ForeignSurfaceRole {
    /// Passive / offscreen capture surface (buffers may be discarded when idle).
    Offscreen,
    /// Interactive live-composited surface presented in the host canvas.
    InteractiveLive,
}

impl ForeignSurfaceRole {
    /// Wire string representation (`"offscreen"` or `"interactiveLive"`).
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Offscreen => "offscreen",
            Self::InteractiveLive => "interactiveLive",
        }
    }

    /// Parses a wire string representation into a [`ForeignSurfaceRole`].
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "offscreen" => Some(Self::Offscreen),
            "interactiveLive" => Some(Self::InteractiveLive),
            _ => None,
        }
    }
}

/// Typed frame-ready notification emitted by a foreign surface once a newly
/// committed frame has been presented to the OS compositor, retiring
/// platform-specific settle nudges (`probe_tick`, `LIVE_LATCH`).
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct ForeignSurfaceFrameReady {
    /// Window / surface identifier (`"mounted"`, `"picture:0"`, ...).
    pub id: String,
    /// Active role of the surface when the frame presented.
    pub role: ForeignSurfaceRole,
    /// Monotonic frame sequence number for this surface.
    pub frame_seq: u64,
    /// Content size in points.
    pub size: crate::geometry::Size<Points>,
    /// Backing pixel scale.
    pub scale: f32,
}

impl ForeignSurfaceFrameReady {
    /// Creates a new frame-ready payload.
    pub fn new(
        id: impl Into<String>,
        role: ForeignSurfaceRole,
        frame_seq: u64,
        size: crate::geometry::Size<Points>,
        scale: f32,
    ) -> Self {
        Self {
            id: id.into(),
            role,
            frame_seq,
            size,
            scale,
        }
    }
}

/// Full typed foreign-surface descriptor reported over the design link.
#[derive(Debug, Clone)]
pub struct ReportedForeignSurface<'a> {
    /// Underlying design window geometry and platform handle.
    pub window: &'a DesignWindow,
    /// Explicit embedding role (`Offscreen` vs `InteractiveLive`).
    pub role: ForeignSurfaceRole,
    /// Monotonic frame sequence number last presented on this surface.
    pub frame_seq: u64,
    /// Optional platform-specific numeric handle fields.
    pub extra: &'a [(&'static str, u64)],
    /// Optional cropped/scaled live viewport slice.
    pub viewport: Option<DesignViewport>,
    /// Open `beyond_root` overlay popup surfaces anchored to this window.
    pub popups: &'a [DesignPopup],
}

/// Builds the JSON line for a typed surface role transition.
pub fn surface_role_line(id: &str, role: ForeignSurfaceRole) -> JsonValue {
    serde_json::json!({
        "surfaceRole": {
            "id": id,
            "role": role.as_str(),
        }
    })
}

/// Emits a typed surface role transition over the active design link.
pub fn report_surface_role(id: &str, role: ForeignSurfaceRole) {
    send_line(&surface_role_line(id, role));
}

/// Parses an inbound `{"surfaceRole":{"id":...,"role":...}}` message.
pub fn parse_surface_role_message(msg: &JsonValue) -> Option<(String, ForeignSurfaceRole)> {
    let inner = msg.get("surfaceRole")?;
    let id = inner.get("id")?.as_str()?.to_owned();
    let role = ForeignSurfaceRole::parse(inner.get("role")?.as_str()?)?;
    Some((id, role))
}

/// Builds the JSON line for a typed frame-ready signal.
pub fn frame_ready_line(frame: &ForeignSurfaceFrameReady) -> JsonValue {
    serde_json::json!({
        "frameReady": {
            "id": frame.id,
            "role": frame.role.as_str(),
            "frameSeq": frame.frame_seq,
            "width": frame.size.width.0,
            "height": frame.size.height.0,
            "scale": frame.scale,
        }
    })
}

/// Emits a typed frame-ready signal over the active design link.
pub fn report_frame_ready(frame: &ForeignSurfaceFrameReady) {
    send_line(&frame_ready_line(frame));
}

/// Builds the JSON line for a [`ReportedForeignSurface`], embedding typed
/// `role` and `frameSeq` fields alongside the native surface handles.
pub fn foreign_surface_line(surface: &ReportedForeignSurface<'_>) -> JsonValue {
    let mut line = surface_line(
        surface.window,
        surface.extra,
        surface.viewport,
        surface.popups,
    );
    if let Some(obj) = line.get_mut("surface").and_then(JsonValue::as_object_mut) {
        obj.insert(
            "role".into(),
            JsonValue::String(surface.role.as_str().into()),
        );
        obj.insert("frameSeq".into(), surface.frame_seq.into());
    }
    line
}

/// Emits typed foreign-surface descriptors over the active design link.
pub fn report_foreign_surfaces(surfaces: &[ReportedForeignSurface<'_>]) {
    for surface in surfaces {
        send_line(&foreign_surface_line(surface));
    }
}

/// Emits a push notification whenever `Core::tree_revision()` advances on
/// commit, retiring 100 ms full-tree DevTools polling.
pub fn report_tree_revision(revision: u64) {
    send_line(&serde_json::json!({
        "treeRevision": { "revision": revision }
    }));
}

/// The `code`s [`settled`] and [`picture`] reject with. Tools branch on
/// them; the messages are for people and may change.
pub mod codes {
    /// No design tool started the app, or the build has no dev hooks
    /// (`inspect`): there is nothing to answer.
    pub const NOT_ACTIVE: &str = "ERR_NSH_DESIGN_NOT_ACTIVE";
    /// The platform draws no pictures (Node's).
    pub const UNAVAILABLE: &str = crate::element::codes::UNAVAILABLE;
    /// No window of the app's own is open with that id.
    pub const NO_WINDOW: &str = "ERR_NSH_DESIGN_NO_WINDOW";
    /// The `rect` asked for is not within the window's content.
    pub const RECT_OUTSIDE: &str = "ERR_NSH_DESIGN_RECT_OUTSIDE";
    /// The picture's file cannot be written at the path the tool gave.
    pub const PATH: &str = "ERR_NSH_DESIGN_PATH";
    /// An argument is not what the call takes (Node's).
    pub const INVALID: &str = "ERR_INVALID_ARG_VALUE";
}

/// How long a window must have been quiet to be settled ([`Settling`]):
/// no batch applied, no animation that ends by itself running, and no
/// in-flight `<Image>` load pending.
pub const SETTLE_QUIET: Duration = Duration::from_millis(50);
/// How long [`settled`] waits at most for non-image activity, then answers
/// that it timed out.
pub const SETTLE_LIMIT: Duration = Duration::from_millis(1000);
/// Extended ceiling for [`settled`] when one or more `<Image>` loads are
/// in flight on the window's surface.
pub const SETTLE_IMAGE_LIMIT: Duration = Duration::from_millis(4000);
/// How often a platform looks at its windows while one settles.
pub const SETTLE_POLL: Duration = Duration::from_millis(5);

/// The settle rule, which each platform applies to what it knows on its
/// main thread: a window is settled once, since the question, no batch has
/// been applied, no animation that ends by itself has run, and no in-flight
/// `<Image>` load has been pending for [`SETTLE_QUIET`]; animations that loop
/// with no end (a spinner) do not count, or nothing that shows one would
/// settle. Past [`SETTLE_LIMIT`] (or [`SETTLE_IMAGE_LIMIT`] once any pending
/// image load was observed) it is given up ([`Settled::timed_out`]).
#[derive(Debug, Clone, Copy)]
pub struct Settling {
    started: Instant,
    batches: u64,
    quiet_since: Instant,
    saw_pending_images: bool,
    last_pending_images: bool,
}

/// How [`settled`] ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Settled {
    /// It was still busy at [`SETTLE_LIMIT`] (or [`SETTLE_IMAGE_LIMIT`] when
    /// image loads were in flight).
    pub timed_out: bool,
}

impl Settling {
    /// Starts at `now`, with `batches` applied so far (a count the
    /// platform keeps).
    pub fn new(now: Instant, batches: u64) -> Self {
        Self {
            started: now,
            batches,
            quiet_since: now,
            saw_pending_images: false,
            last_pending_images: false,
        }
    }

    /// Looks again at `now`: `batches` applied so far, and whether an
    /// animation that ends by itself runs or batches wait for a frame
    /// (`busy`). `Some` once it is settled or given up.
    pub fn step(&mut self, now: Instant, batches: u64, busy: bool) -> Option<Settled> {
        self.step_with_images(now, batches, busy, false)
    }

    /// Like [`Settling::step`], also holding settle while `pending_images` is
    /// `true` and raising the hard timeout from [`SETTLE_LIMIT`] to
    /// [`SETTLE_IMAGE_LIMIT`] once pending images have been observed.
    pub fn step_with_images(
        &mut self,
        now: Instant,
        batches: u64,
        busy: bool,
        pending_images: bool,
    ) -> Option<Settled> {
        if pending_images {
            self.saw_pending_images = true;
        }
        if batches != self.batches || busy || pending_images || self.last_pending_images {
            self.batches = batches;
            self.quiet_since = now;
        }
        self.last_pending_images = pending_images;
        if now.duration_since(self.quiet_since) >= SETTLE_QUIET {
            return Some(Settled { timed_out: false });
        }
        let limit = if self.saw_pending_images {
            SETTLE_IMAGE_LIMIT
        } else {
            SETTLE_LIMIT
        };
        (now.duration_since(self.started) >= limit).then_some(Settled { timed_out: true })
    }
}

/// Per-window batch and in-flight `<Image>` accounting so a design host can
/// settle and capture one window independently of sibling windows on the same
/// surface.
#[derive(Debug, Default)]
pub struct WindowSettleTracker {
    /// Monotonic count of batches with a surface-wide visual effect (such as
    /// `Appearance` or `LayoutDirection`) that apply to every window.
    global_applied: u64,
    /// Monotonic count of batches that touched each window root `NodeId`.
    window_applied: HashMap<crate::NodeId, u64>,
    /// In-flight `<Image>` loads keyed by the image view's `NodeId` to its
    /// active guard count. Window membership is resolved dynamically at query
    /// time so loads started before `MountItem::Insert` still attribute to
    /// their target window.
    pending_images: HashMap<crate::NodeId, usize>,
    /// Total active image guards across the surface for O(1) surface queries.
    total_pending_images: usize,
}

impl WindowSettleTracker {
    /// Creates an empty tracker.
    pub fn new() -> Self {
        Self::default()
    }

    /// Monotonic count of applied batches that affected `window_root`
    /// (window-scoped batches plus surface-wide visual batches).
    pub fn applied(&self, window_root: crate::NodeId) -> u64 {
        self.global_applied
            .wrapping_add(self.window_applied.get(&window_root).copied().unwrap_or(0))
    }

    /// Records one batch whose items targeted `touched_windows` (deduplicated
    /// per batch) and optionally had a `global` surface-wide visual effect.
    pub fn record_batch(
        &mut self,
        touched_windows: impl IntoIterator<Item = crate::NodeId>,
        global: bool,
    ) {
        if global {
            self.global_applied = self.global_applied.wrapping_add(1);
            return;
        }
        let mut seen: Vec<crate::NodeId> = Vec::new();
        for root in touched_windows {
            if !seen.contains(&root) {
                seen.push(root);
                let count = self.window_applied.entry(root).or_insert(0);
                *count = count.wrapping_add(1);
            }
        }
    }

    /// Drops per-window batch counters for a closed window root.
    pub fn remove_window(&mut self, window_root: crate::NodeId) {
        self.window_applied.remove(&window_root);
    }

    /// Clears per-window batch counters when a surface stops its engine while
    /// keeping `global_applied` monotonic.
    pub fn reset_windows(&mut self) {
        self.window_applied.clear();
        self.global_applied = self.global_applied.wrapping_add(1);
    }

    /// Increments the in-flight image count for `view_id`.
    pub fn begin_pending_image(&mut self, view_id: crate::NodeId) {
        let entry = self.pending_images.entry(view_id).or_insert(0);
        *entry = entry.saturating_add(1);
        self.total_pending_images = self.total_pending_images.saturating_add(1);
    }

    /// Decrements the in-flight image count for `view_id` (saturating at 0).
    pub fn end_pending_image(&mut self, view_id: crate::NodeId) {
        if let Some(entry) = self.pending_images.get_mut(&view_id) {
            *entry = entry.saturating_sub(1);
            if *entry == 0 {
                self.pending_images.remove(&view_id);
            }
        }
        self.total_pending_images = self.total_pending_images.saturating_sub(1);
    }

    /// Whether any `<Image>` load is pending anywhere on the surface.
    pub fn has_any_pending_images(&self) -> bool {
        self.total_pending_images > 0
    }

    /// Exact total number of active `<Image>` guards tracked on the surface.
    pub fn total_pending_images(&self) -> usize {
        self.total_pending_images
    }

    /// Whether any pending `<Image>` load belongs to `window_root`, using
    /// `window_of_view` to map each image view's `NodeId` to its current
    /// window root.
    pub fn has_pending_images_for(
        &self,
        window_root: crate::NodeId,
        mut window_of_view: impl FnMut(crate::NodeId) -> Option<crate::NodeId>,
    ) -> bool {
        if self.total_pending_images == 0 {
            return false;
        }
        self.pending_images
            .keys()
            .any(|&view_id| window_of_view(view_id) == Some(window_root))
    }
}

/// Returns up to two node ids affected by `item` and whether `item` has a
/// surface-wide visual effect that applies to every window (`Appearance`,
/// `LayoutDirection`).
pub fn batch_item_targets(item: &crate::MountItem) -> ([Option<crate::NodeId>; 2], bool) {
    use crate::{Command, MountItem as M};
    match item {
        M::LayoutDirection { .. } | M::Appearance { .. } => ([None, None], true),
        M::Insert { parent, child, .. } => ([Some(*parent), Some(*child)], false),
        M::Create { id, .. }
        | M::TrackStates { id, .. }
        | M::ProjectStates { id, .. }
        | M::Remove { id }
        | M::Delete { id }
        | M::Frame { id, .. }
        | M::FrameContent { id, .. }
        | M::Overflow { id, .. }
        | M::ViewStyle { id, .. }
        | M::Text { id, .. }
        | M::Events { id, .. }
        | M::Image { id, .. }
        | M::ScrollConfig { id, .. }
        | M::ScrollContent { id, .. }
        | M::ScrollBy { id, .. }
        | M::StickyCells { id, .. }
        | M::ScrollBehavior { id, .. }
        | M::Refreshing { id, .. }
        | M::Canvas { id, .. }
        | M::Shader { id, .. }
        | M::GpuView { id, .. }
        | M::ShaderTransition { id, .. }
        | M::NavShader { id, .. }
        | M::ShaderInput { id }
        | M::AnimationBindings { id, .. }
        | M::Gestures { id, .. }
        | M::ViewProps { id, .. }
        | M::AccessibilityLabel { id, .. }
        | M::Input { id, .. }
        | M::InputValue { id, .. }
        | M::InputContent { id, .. }
        | M::ScreenConfig { id, .. }
        | M::NativeProps { id, .. }
        | M::ModalConfig { id, .. }
        | M::Component { id, .. }
        | M::ComponentPropSlots { id, .. }
        | M::ComponentProps { id, .. } => ([Some(*id), None], false),
        M::Command {
            command: Command::Notification(_),
            ..
        } => ([None, None], false),
        M::Command { id, .. } => ([Some(*id), None], false),
        M::TreeOrder(_) | M::Keymap(_) | M::LayoutAnimation(_) | M::Animation(_) => {
            ([None, None], false)
        }
    }
}

/// Why the platform could not answer a question of [`PictureHooks`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
    /// One of [`codes`].
    pub code: &'static str,
    /// For people.
    pub message: String,
}

impl Failure {
    /// A failure with `code` and `message`.
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

impl From<Failure> for JsError {
    fn from(failure: Failure) -> Self {
        JsError::Error(format!("nsh/design: {}", failure.message)).with_code(failure.code)
    }
}

/// Where the platform's answer goes: [`Reply::send`] it from any thread.
/// Dropped unsent, the question fails as [`codes::UNAVAILABLE`].
pub struct Reply<T> {
    pending: Arc<Mutex<Pending<T>>>,
}

struct Pending<T> {
    value: Option<T>,
    /// Sent, or dropped unsent.
    done: bool,
    waker: Option<Waker>,
}

impl<T> Reply<T> {
    fn pair() -> (Self, impl Future<Output = Option<T>>) {
        let pending = Arc::new(Mutex::new(Pending {
            value: None,
            done: false,
            waker: None,
        }));
        let waiting = pending.clone();
        let answer = std::future::poll_fn(move |cx| {
            let mut p = waiting.lock().unwrap_or_else(|e| e.into_inner());
            if p.done {
                return Poll::Ready(p.value.take());
            }
            p.waker = Some(cx.waker().clone());
            Poll::Pending
        });
        (Self { pending }, answer)
    }

    /// Answers the question.
    pub fn send(self, value: T) {
        self.finish(Some(value));
    }

    fn finish(&self, value: Option<T>) {
        let waker = {
            let mut p = self.pending.lock().unwrap_or_else(|e| e.into_inner());
            if p.done {
                return;
            }
            p.done = true;
            p.value = value;
            p.waker.take()
        };
        if let Some(waker) = waker {
            waker.wake();
        }
    }
}

impl<T> Drop for Reply<T> {
    fn drop(&mut self) {
        self.finish(None);
    }
}

/// [`settled`]'s question to the platform.
pub struct SettleAsk {
    /// The window's id (`Window.open`'s).
    pub window: String,
    /// Where [`Settling`]'s answer goes.
    pub reply: Reply<Result<Settled, Failure>>,
}

/// Pixel byte order of a captured picture (always 8 bits per channel,
/// premultiplied sRGB, rows from the top, no padding).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PictureFormat {
    /// Native premultiplied BGRA8 (`[B, G, R, A]` per pixel).
    #[default]
    Bgra,
    /// Legacy premultiplied RGBA8 (`[R, G, B, A]` per pixel).
    Rgba,
}

/// [`picture`]'s question to the platform: once the batches the core has
/// sent are applied and a frame has followed them, draw window `window`'s
/// content (only `rect` of it, in the content's points from its top left,
/// when given) at `scale` pixels a point into the file at `path`: raw
/// pixels, 4 bytes each (red, green, blue and alpha, premultiplied, sRGB),
/// rows from the top, no padding and nothing else, which a tool maps.
/// Animations that loop with no end stand at their first frame.
pub struct PictureAsk {
    /// The window's id (`Window.open`'s).
    pub window: String,
    /// Pixels a point.
    pub scale: f64,
    /// The part drawn; `None`: all of it.
    pub rect: Option<Bounds<Points>>,
    /// The file written.
    pub path: PathBuf,
    /// True when `design.setOverrides` changed any node immediately before
    /// this capture, so the platform must wait for the new layout/frame.
    pub overrides_changed: bool,
    /// The picture's size in pixels, or why there is none
    /// ([`codes::NO_WINDOW`], [`codes::RECT_OUTSIDE`], [`codes::PATH`]).
    pub reply: Reply<Result<Drawn, Failure>>,
}

/// One tile target of [`PictureBatchAsk`] and [`PictureBatchOptions`].
#[derive(Debug, Clone, PartialEq)]
pub struct PictureTileTarget {
    /// The part of the window's content to draw, in points from its top left.
    pub rect: Bounds<Points>,
    /// The absolute file path to write this tile's raw pixels to.
    pub path: PathBuf,
}

/// What a platform drew ([`PictureAsk`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Drawn {
    /// Its width in pixels.
    pub width: u32,
    /// Its height in pixels.
    pub height: u32,
}

/// One tile drawn by the platform ([`PictureBatchAsk`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DrawnTile {
    /// The file written (matching [`PictureTileTarget::path`]).
    pub path: PathBuf,
    /// Its width in pixels.
    pub width: u32,
    /// Its height in pixels.
    pub height: u32,
}

/// [`picture_batch`]'s question to the platform: draw every tile in `tiles`
/// of window `window` at `scale` pixels a point (in a single union-rect
/// capture chunked at `<= 4096 x 4096` pixels), write each tile's raw
/// premultiplied sRGB pixels in `format` to its `path` in parallel on
/// background worker threads, and answer with the drawn tile sizes in
/// request order.
pub struct PictureBatchAsk {
    /// The window's id (`Window.open`'s).
    pub window: String,
    /// Pixels a point.
    pub scale: f64,
    /// The tiles to draw and write, in request order.
    pub tiles: Vec<PictureTileTarget>,
    /// Output pixel byte order (`Bgra` by default, or `Rgba`).
    pub format: PictureFormat,
    /// True when `design.setOverrides` changed any node immediately before
    /// this capture, so the platform must wait for the new layout/frame.
    pub overrides_changed: bool,
    /// The drawn tiles in request order, or why the batch failed.
    pub reply: Reply<Result<Vec<DrawnTile>, Failure>>,
}

/// Maximum width or height (in pixels) of one union-rect capture chunk.
pub const MAX_BATCH_CHUNK_PX: u32 = 4096;

/// One requested tile positioned inside a [`TileChunk`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedTile {
    /// Original index in [`PictureBatchAsk::tiles`].
    pub index: usize,
    /// Output file path.
    pub path: PathBuf,
    /// Horizontal offset inside the chunk's pixel buffer (pixels).
    pub off_x: u32,
    /// Vertical offset inside the chunk's pixel buffer (pixels).
    pub off_y: u32,
    /// Width of this tile (pixels).
    pub width: u32,
    /// Height of this tile (pixels).
    pub height: u32,
}

/// A union-rect chunk of tiles to rasterize in a single UI-thread pass.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TileChunk {
    /// Chunk top-left in scaled window pixels (`(origin_x * scale, origin_y * scale)`).
    pub px_origin: (i64, i64),
    /// Chunk dimensions in pixels (`width`, `height`).
    pub px_size: (u32, u32),
    /// Tiles sliced out of this chunk.
    pub tiles: Vec<PlannedTile>,
}

/// Partitions `tiles` at `scale` into union-rect [`TileChunk`]s whose pixel
/// dimensions do not exceed `max_chunk_px` on either axis (unless a single
/// tile itself exceeds `max_chunk_px`, in which case it gets its own chunk).
pub fn plan_chunks(tiles: &[PictureTileTarget], scale: f64, max_chunk_px: u32) -> Vec<TileChunk> {
    if tiles.is_empty() {
        return Vec::new();
    }
    let max_side = i64::from(max_chunk_px.max(1));

    struct TileBox {
        index: usize,
        x0: i64,
        y0: i64,
        x1: i64,
        y1: i64,
        width: u32,
        height: u32,
    }

    let mut boxes: Vec<TileBox> = tiles
        .iter()
        .enumerate()
        .map(|(index, t)| {
            let x0 = (f64::from(t.rect.origin.x.0) * scale).round() as i64;
            let y0 = (f64::from(t.rect.origin.y.0) * scale).round() as i64;
            let width = (f64::from(t.rect.size.width.0) * scale).round().max(1.0) as u32;
            let height = (f64::from(t.rect.size.height.0) * scale).round().max(1.0) as u32;
            TileBox {
                index,
                x0,
                y0,
                x1: x0 + i64::from(width),
                y1: y0 + i64::from(height),
                width,
                height,
            }
        })
        .collect();
    boxes.sort_by_key(|b| (b.y0, b.x0, b.index));

    struct OpenChunk {
        x0: i64,
        y0: i64,
        x1: i64,
        y1: i64,
        items: Vec<TileBox>,
    }

    let mut chunks: Vec<OpenChunk> = Vec::new();
    for tb in boxes {
        let mut best: Option<(usize, i64)> = None;
        for (ci, c) in chunks.iter().enumerate() {
            let nx0 = c.x0.min(tb.x0);
            let ny0 = c.y0.min(tb.y0);
            let nx1 = c.x1.max(tb.x1);
            let ny1 = c.y1.max(tb.y1);
            let nw = nx1 - nx0;
            let nh = ny1 - ny0;
            if nw <= max_side && nh <= max_side {
                let prev_area = (c.x1 - c.x0) * (c.y1 - c.y0);
                let growth = nw * nh - prev_area;
                if best.is_none_or(|(_, best_growth)| growth < best_growth) {
                    best = Some((ci, growth));
                }
            }
        }
        if let Some((ci, _)) = best {
            let c = &mut chunks[ci];
            c.x0 = c.x0.min(tb.x0);
            c.y0 = c.y0.min(tb.y0);
            c.x1 = c.x1.max(tb.x1);
            c.y1 = c.y1.max(tb.y1);
            c.items.push(tb);
        } else {
            chunks.push(OpenChunk {
                x0: tb.x0,
                y0: tb.y0,
                x1: tb.x1,
                y1: tb.y1,
                items: vec![tb],
            });
        }
    }

    chunks
        .into_iter()
        .map(|c| {
            let px_w = (c.x1 - c.x0).max(1) as u32;
            let px_h = (c.y1 - c.y0).max(1) as u32;
            let planned = c
                .items
                .into_iter()
                .map(|tb| PlannedTile {
                    index: tb.index,
                    path: tiles[tb.index].path.clone(),
                    off_x: (tb.x0 - c.x0) as u32,
                    off_y: (tb.y0 - c.y0) as u32,
                    width: tb.width,
                    height: tb.height,
                })
                .collect();
            TileChunk {
                px_origin: (c.x0, c.y0),
                px_size: (px_w, px_h),
                tiles: planned,
            }
        })
        .collect()
}

/// Slices a single [`PlannedTile`] out of a chunk buffer and writes it to
/// `tile.path` in `dst_format`.
fn slice_and_write_tile(
    chunk_pixels: &[u8],
    chunk_size: (u32, u32),
    tile: &PlannedTile,
    src_format: PictureFormat,
    dst_format: PictureFormat,
) -> Result<DrawnTile, Failure> {
    let write_err = |e: std::io::Error| {
        Failure::new(
            codes::PATH,
            format!("cannot write the picture to {}: {e}", tile.path.display()),
        )
    };
    let (cw, ch) = chunk_size;
    // Fast path: the tile covers the entire chunk in the same pixel format.
    if tile.off_x == 0
        && tile.off_y == 0
        && tile.width == cw
        && tile.height == ch
        && src_format == dst_format
    {
        std::fs::write(&tile.path, chunk_pixels).map_err(write_err)?;
        return Ok(DrawnTile {
            path: tile.path.clone(),
            width: tile.width,
            height: tile.height,
        });
    }
    let row_bytes = (tile.width as usize) * 4;
    let chunk_stride = (cw as usize) * 4;
    let mut out = vec![0u8; row_bytes * (tile.height as usize)];
    if src_format == dst_format {
        for row in 0..(tile.height as usize) {
            let src_start =
                ((tile.off_y as usize) + row) * chunk_stride + (tile.off_x as usize) * 4;
            let dst_start = row * row_bytes;
            out[dst_start..dst_start + row_bytes]
                .copy_from_slice(&chunk_pixels[src_start..src_start + row_bytes]);
        }
    } else {
        for row in 0..(tile.height as usize) {
            let src_start =
                ((tile.off_y as usize) + row) * chunk_stride + (tile.off_x as usize) * 4;
            let dst_start = row * row_bytes;
            let src = &chunk_pixels[src_start..src_start + row_bytes];
            let dst = &mut out[dst_start..dst_start + row_bytes];
            for (to, from) in dst
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .zip(src.as_chunks::<4>().0)
            {
                *to = [from[2], from[1], from[0], from[3]];
            }
        }
    }
    std::fs::write(&tile.path, &out).map_err(write_err)?;
    Ok(DrawnTile {
        path: tile.path.clone(),
        width: tile.width,
        height: tile.height,
    })
}

type BatchReply = Reply<Result<Vec<DrawnTile>, Failure>>;

struct BatchCompletion {
    remaining: AtomicUsize,
    results: Mutex<Vec<Option<Result<DrawnTile, Failure>>>>,
    reply: Mutex<Option<BatchReply>>,
}

struct SliceJob {
    pixels: Arc<Vec<u8>>,
    chunk_size: (u32, u32),
    tile: PlannedTile,
    src_format: PictureFormat,
    dst_format: PictureFormat,
    completion: Arc<BatchCompletion>,
}

struct SlicePool {
    queue: Arc<(Mutex<VecDeque<SliceJob>>, Condvar)>,
}

impl SlicePool {
    fn global() -> &'static Self {
        static POOL: OnceLock<SlicePool> = OnceLock::new();
        POOL.get_or_init(|| {
            let queue = Arc::new((Mutex::new(VecDeque::<SliceJob>::new()), Condvar::new()));
            let workers = std::thread::available_parallelism().map_or(4, |n| n.get().clamp(2, 8));
            for i in 0..workers {
                let shared = queue.clone();
                let _ = std::thread::Builder::new()
                    .name(format!("nsh-picture-slice-{i}"))
                    .spawn(move || {
                        loop {
                            let job = {
                                let (lock, cvar) = &*shared;
                                let mut q = lock.lock().unwrap_or_else(|e| e.into_inner());
                                loop {
                                    if let Some(job) = q.pop_front() {
                                        break job;
                                    }
                                    q = cvar.wait(q).unwrap_or_else(|e| e.into_inner());
                                }
                            };
                            let res = slice_and_write_tile(
                                &job.pixels,
                                job.chunk_size,
                                &job.tile,
                                job.src_format,
                                job.dst_format,
                            );
                            {
                                let mut results = job
                                    .completion
                                    .results
                                    .lock()
                                    .unwrap_or_else(|e| e.into_inner());
                                results[job.tile.index] = Some(res);
                            }
                            if job.completion.remaining.fetch_sub(1, Ordering::AcqRel) == 1 {
                                let reply = job
                                    .completion
                                    .reply
                                    .lock()
                                    .unwrap_or_else(|e| e.into_inner())
                                    .take();
                                if let Some(reply) = reply {
                                    let mut results = job
                                        .completion
                                        .results
                                        .lock()
                                        .unwrap_or_else(|e| e.into_inner());
                                    let mut drawn = Vec::with_capacity(results.len());
                                    let mut err = None;
                                    for slot in results.iter_mut() {
                                        match slot.take() {
                                            Some(Ok(tile)) => drawn.push(tile),
                                            Some(Err(failure)) => {
                                                err = Some(failure);
                                                break;
                                            }
                                            None => {
                                                err = Some(Failure::new(
                                                    codes::UNAVAILABLE,
                                                    "missing tile result",
                                                ));
                                                break;
                                            }
                                        }
                                    }
                                    reply.send(match err {
                                        Some(e) => Err(e),
                                        None => Ok(drawn),
                                    });
                                }
                            }
                        }
                    });
            }
            SlicePool { queue }
        })
    }

    fn submit(&self, jobs: Vec<SliceJob>) {
        let (lock, cvar) = &*self.queue;
        {
            let mut q = lock.lock().unwrap_or_else(|e| e.into_inner());
            q.extend(jobs);
        }
        cvar.notify_all();
    }
}

/// Hands captured union-chunk pixel buffers to the background worker thread
/// pool to slice and write every tile in parallel without blocking the UI
/// thread, then sends the ordered results to `reply`.
pub fn finish_picture_batch(
    captured: Vec<(TileChunk, Vec<u8>)>,
    total_tiles: usize,
    src_format: PictureFormat,
    dst_format: PictureFormat,
    reply: Reply<Result<Vec<DrawnTile>, Failure>>,
) {
    if total_tiles == 0 {
        reply.send(Ok(Vec::new()));
        return;
    }
    let completion = Arc::new(BatchCompletion {
        remaining: AtomicUsize::new(total_tiles),
        results: Mutex::new((0..total_tiles).map(|_| None).collect()),
        reply: Mutex::new(Some(reply)),
    });
    let mut jobs = Vec::with_capacity(total_tiles);
    for (chunk, pixels) in captured {
        let shared = Arc::new(pixels);
        let chunk_size = chunk.px_size;
        for tile in chunk.tiles {
            jobs.push(SliceJob {
                pixels: shared.clone(),
                chunk_size,
                tile,
                src_format,
                dst_format,
                completion: completion.clone(),
            });
        }
    }
    SlicePool::global().submit(jobs);
}

/// The platform's part of [`settled`], [`picture`], and [`picture_batch`]:
/// each takes its question on the engine's thread and answers it later,
/// from its main thread or worker threads ([`Reply`]).
pub struct PictureHooks {
    /// Settles a window by [`Settling`]'s rule.
    pub settled: Box<dyn Fn(SettleAsk) + Send + Sync>,
    /// Draws a window ([`PictureAsk`]).
    pub picture: Box<dyn Fn(PictureAsk) + Send + Sync>,
    /// Draws a batch of tiles from one window ([`PictureBatchAsk`]).
    pub picture_batch: Box<dyn Fn(PictureBatchAsk) + Send + Sync>,
}

static PICTURES: OnceLock<PictureHooks> = OnceLock::new();

/// Gives design mode the platform's pictures ([`PictureHooks`]); once, by
/// a platform's design host that draws them, after [`connect`]. A
/// platform that never calls it rejects [`picture`] and [`settled`] with
/// [`codes::UNAVAILABLE`].
pub fn set_picture_hooks(hooks: PictureHooks) -> bool {
    PICTURES.set(hooks).is_ok()
}

/// A picture of a window ([`picture`]).
#[derive(Debug, Clone, PartialEq)]
pub struct Picture {
    /// Its width in pixels.
    pub width: u32,
    /// Its height in pixels.
    pub height: u32,
    /// The full tree of the window's root, in `design.layers`' node shape.
    pub layers: Vec<JsonValue>,
    /// The source modules the tree's layers were written in or rendered
    /// by, as stamps name them (`src/Card.tsx`, `@acme-ui/src/Card.tsx`).
    pub modules: Vec<String>,
}

/// How [`picture`] draws.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct PictureOptions {
    /// Pixels a point, above 0 (at most 16).
    pub scale: f64,
    /// The file to write (absolute): a path the tool chose, outside the
    /// app.
    pub path: PathBuf,
    /// Only this part of the content, in its points from its top left.
    pub rect: Option<Bounds<Points>>,
    /// Instances whose key or call site contains it are left out of the
    /// layers, as `design.layers`' `hide`.
    pub hide: Option<String>,
}

impl PictureOptions {
    /// `{ scale, path, rect?: { x, y, width, height }, hide? }`, as the
    /// script gives them.
    fn from_json(options: &JsonValue) -> Result<Self, JsError> {
        let invalid = |what: &str| {
            JsError::Type(format!("nsh/design: picture takes {what}")).with_code(codes::INVALID)
        };
        let scale = options["scale"]
            .as_f64()
            .ok_or_else(|| invalid("a scale (a number)"))?;
        let path = options["path"]
            .as_str()
            .ok_or_else(|| invalid("a path (a string)"))?;
        let rect = match &options["rect"] {
            JsonValue::Null => None,
            rect => {
                let n = |key: &str| {
                    rect[key]
                        .as_f64()
                        .ok_or_else(|| invalid("a rect of numbers: { x, y, width, height }"))
                };
                Some(crate::geometry::bounds(
                    crate::geometry::point(Points(n("x")? as f32), Points(n("y")? as f32)),
                    crate::geometry::size(Points(n("width")? as f32), Points(n("height")? as f32)),
                ))
            }
        };
        let hide = match &options["hide"] {
            JsonValue::Null => None,
            hide => Some(
                hide.as_str()
                    .ok_or_else(|| invalid("a hide that is a string"))?
                    .to_owned(),
            ),
        };
        Ok(Self {
            scale,
            path: PathBuf::from(path),
            rect,
            hide,
        })
    }

    /// The scale, path and rect checked.
    fn check(&self) -> Result<(), JsError> {
        let invalid =
            |what: String| JsError::Range(format!("nsh/design: {what}")).with_code(codes::INVALID);
        if !(self.scale.is_finite() && self.scale > 0.0 && self.scale <= 16.0) {
            return Err(invalid(format!(
                "a picture's scale is above 0 and at most 16, not {}",
                self.scale
            )));
        }
        if !self.path.is_absolute() {
            return Err(invalid("a picture's path is absolute".to_owned()));
        }
        if let Some(rect) = self.rect {
            let numbers = [
                rect.origin.x.0,
                rect.origin.y.0,
                rect.size.width.0,
                rect.size.height.0,
            ];
            if numbers.iter().any(|n| !n.is_finite())
                || rect.size.width.0 <= 0.0
                || rect.size.height.0 <= 0.0
            {
                return Err(invalid(
                    "a picture's rect has a size above 0 in finite points".to_owned(),
                ));
            }
        }
        Ok(())
    }
}

/// The platform's pictures, in a dev build a design tool started.
fn pictures() -> Result<&'static PictureHooks, JsError> {
    if !(cfg!(feature = "inspect") && attached()) {
        return Err(Failure::new(
            codes::NOT_ACTIVE,
            "pictures are a design tool's, in a dev build it started",
        )
        .into());
    }
    PICTURES
        .get()
        .ok_or_else(|| Failure::new(codes::UNAVAILABLE, "this platform draws no pictures").into())
}

#[cfg_attr(not(feature = "inspect"), allow(dead_code))]
fn no_window(window: &str) -> JsError {
    Failure::new(codes::NO_WINDOW, format!("no window {window:?} is open")).into()
}

fn unanswered() -> JsError {
    Failure::new(codes::UNAVAILABLE, "the platform did not answer").into()
}

/// Resolves once window `window` (`Window.open`'s `id`) has settled by
/// [`Settling`]'s rule, after what the app did before asking has been
/// sent: `timed_out` when it was still busy at [`SETTLE_LIMIT`]. Rejects
/// with [`codes`]: no tool started the app or no dev hooks, a platform
/// without pictures, no such window.
pub async fn settled(window: &str) -> Result<Settled, JsError> {
    let hooks = pictures()?;
    #[cfg(feature = "inspect")]
    if crate::element::dev_window(window).await.is_none() {
        return Err(no_window(window));
    }
    // When only live `MOUNT_WINDOW` overrides are active (no offscreen picture
    // batch overrides), the live window already committed above; skip the
    // 50 ms–1 s offscreen capture quiet delay.
    #[cfg(feature = "inspect")]
    if window == MOUNT_WINDOW && layers::only_live_mounted_overrides() {
        return Ok(Settled { timed_out: false });
    }
    let (reply, answer) = Reply::pair();
    (hooks.settled)(SettleAsk {
        window: window.to_owned(),
        reply,
    });
    answer.await.ok_or_else(unanswered)?.map_err(Into::into)
}

/// A batch of pictures of a window ([`picture_batch`]).
#[derive(Debug, Clone, PartialEq)]
pub struct PictureBatch {
    /// Drawn tiles in the same order as [`PictureBatchOptions::tiles`].
    pub tiles: Vec<DrawnTile>,
    /// The full tree of the window's root, or empty when `include_layers` is false.
    pub layers: Vec<JsonValue>,
    /// The source modules used by `layers`, or empty when `include_layers` is false.
    pub modules: Vec<String>,
}

/// How [`picture_batch`] draws.
#[derive(Debug, Clone, PartialEq)]
pub struct PictureBatchOptions {
    /// Pixels a point, above 0 (at most 16).
    pub scale: f64,
    /// Tiles to draw and write, in order.
    pub tiles: Vec<PictureTileTarget>,
    /// Instances whose key or call site contains it are left out of the
    /// layers, as `design.layers`' `hide`.
    pub hide: Option<String>,
    /// Whether to extract `layers` and `modules` (default `true`).
    pub include_layers: bool,
    /// Output pixel byte order (default [`PictureFormat::Bgra`]).
    pub format: PictureFormat,
}

impl PictureBatchOptions {
    /// `{ scale, tiles: [{ rect, path }], hide?, includeLayers?, format? }`,
    /// as the script gives them.
    fn from_json(options: &JsonValue) -> Result<Self, JsError> {
        let invalid = |what: &str| {
            JsError::Type(format!("nsh/design: pictureBatch takes {what}"))
                .with_code(codes::INVALID)
        };
        let scale = options["scale"]
            .as_f64()
            .ok_or_else(|| invalid("a scale (a number)"))?;
        let raw_tiles = options["tiles"]
            .as_array()
            .ok_or_else(|| invalid("tiles (an array of { rect, path })"))?;
        let mut tiles = Vec::with_capacity(raw_tiles.len());
        for tile in raw_tiles {
            let path = tile["path"]
                .as_str()
                .ok_or_else(|| invalid("each tile to have a path (a string)"))?;
            let rect = &tile["rect"];
            let n = |key: &str| {
                rect[key].as_f64().ok_or_else(|| {
                    invalid("each tile to have a rect of numbers: { x, y, width, height }")
                })
            };
            tiles.push(PictureTileTarget {
                rect: crate::geometry::bounds(
                    crate::geometry::point(Points(n("x")? as f32), Points(n("y")? as f32)),
                    crate::geometry::size(Points(n("width")? as f32), Points(n("height")? as f32)),
                ),
                path: PathBuf::from(path),
            });
        }
        let hide = match &options["hide"] {
            JsonValue::Null => None,
            hide => Some(
                hide.as_str()
                    .ok_or_else(|| invalid("a hide that is a string"))?
                    .to_owned(),
            ),
        };
        let include_layers = match &options["includeLayers"] {
            JsonValue::Null => true,
            value => value
                .as_bool()
                .ok_or_else(|| invalid("includeLayers to be a boolean"))?,
        };
        let format = match &options["format"] {
            JsonValue::Null => PictureFormat::Bgra,
            value => match value.as_str() {
                Some("bgra") => PictureFormat::Bgra,
                Some("rgba") => PictureFormat::Rgba,
                _ => return Err(invalid("format to be \"bgra\" or \"rgba\"")),
            },
        };
        Ok(Self {
            scale,
            tiles,
            hide,
            include_layers,
            format,
        })
    }

    /// Checks scale, paths, and rects of every tile.
    fn check(&self) -> Result<(), JsError> {
        let invalid =
            |what: String| JsError::Range(format!("nsh/design: {what}")).with_code(codes::INVALID);
        if !(self.scale.is_finite() && self.scale > 0.0 && self.scale <= 16.0) {
            return Err(invalid(format!(
                "a picture's scale is above 0 and at most 16, not {}",
                self.scale
            )));
        }
        for tile in &self.tiles {
            if !tile.path.is_absolute() {
                return Err(invalid("a picture's path is absolute".to_owned()));
            }
            let rect = tile.rect;
            let numbers = [
                rect.origin.x.0,
                rect.origin.y.0,
                rect.size.width.0,
                rect.size.height.0,
            ];
            if numbers.iter().any(|n| !n.is_finite())
                || rect.size.width.0 <= 0.0
                || rect.size.height.0 <= 0.0
            {
                return Err(invalid(
                    "a picture's rect has a size above 0 in finite points".to_owned(),
                ));
            }
        }
        Ok(())
    }
}

/// Draws window `window` (`Window.open`'s `id`) as [`PictureAsk`] says,
/// after putting on its layers the overrides the tool asked for
/// (`design.setOverrides`) and laying them out, and answers with the
/// picture's size, the full tree of the window's root as `design.layers`
/// lists a root (taken apart from `layers`' "since the last call", which it
/// leaves as it is) and the modules that tree uses. Rejects with
/// [`codes`]: no tool started the app or no dev hooks, a platform without
/// pictures, options it does not take, no such window, a `rect` outside the
/// content, a path it cannot write.
pub async fn picture(window: &str, options: &PictureOptions) -> Result<Picture, JsError> {
    let hooks = pictures()?;
    options.check()?;
    #[cfg(feature = "inspect")]
    {
        let root = crate::element::dev_window(window)
            .await
            .ok_or_else(|| no_window(window))?;
        let (layers, modules, overrides_changed) = layers::window(root, options.hide.as_deref())
            .await
            .ok_or_else(|| no_window(window))?;
        let (reply, answer) = Reply::pair();
        (hooks.picture)(PictureAsk {
            window: window.to_owned(),
            scale: options.scale,
            rect: options.rect,
            path: options.path.clone(),
            overrides_changed,
            reply,
        });
        let drawn = answer.await.ok_or_else(unanswered)??;
        Ok(Picture {
            width: drawn.width,
            height: drawn.height,
            layers,
            modules,
        })
    }
    #[cfg(not(feature = "inspect"))]
    {
        let _ = (hooks, window);
        Err(Failure::new(codes::NOT_ACTIVE, "pictures need the dev hooks").into())
    }
}

/// Draws a batch of tiles from window `window` (`Window.open`'s `id`) as
/// [`PictureBatchAsk`] says, rasterizing each `<= 4096 x 4096` union chunk
/// in one pass on the UI thread and slicing/writing all tiles in parallel on
/// background worker threads. When `options.include_layers` is `false`,
/// layer tree and module extraction are skipped completely.
pub async fn picture_batch(
    window: &str,
    options: &PictureBatchOptions,
) -> Result<PictureBatch, JsError> {
    let hooks = pictures()?;
    options.check()?;
    #[cfg(feature = "inspect")]
    {
        let root = crate::element::dev_window(window)
            .await
            .ok_or_else(|| no_window(window))?;
        let (layers, modules, overrides_changed) = if options.include_layers {
            layers::window(root, options.hide.as_deref())
                .await
                .ok_or_else(|| no_window(window))?
        } else {
            let changed = layers::apply_window_overrides(root)
                .await
                .ok_or_else(|| no_window(window))?;
            (Vec::new(), Vec::new(), changed)
        };
        if options.tiles.is_empty() {
            return Ok(PictureBatch {
                tiles: Vec::new(),
                layers,
                modules,
            });
        }
        let (reply, answer) = Reply::pair();
        (hooks.picture_batch)(PictureBatchAsk {
            window: window.to_owned(),
            scale: options.scale,
            tiles: options.tiles.clone(),
            format: options.format,
            overrides_changed,
            reply,
        });
        let tiles = answer.await.ok_or_else(unanswered)??;
        Ok(PictureBatch {
            tiles,
            layers,
            modules,
        })
    }
    #[cfg(not(feature = "inspect"))]
    {
        let _ = (hooks, window);
        Err(Failure::new(codes::NOT_ACTIVE, "pictures need the dev hooks").into())
    }
}

/// A hot update ran `modules` again (by their hot keys, as stamps name
/// them: `src/Card.tsx`): a dev build tells the design tool,
/// `{"hotUpdate":{"modules":[…]}}`, so that it draws again what they
/// show. Nothing outside design mode.
pub fn hot_updated(modules: &[String]) {
    if cfg!(feature = "inspect") && attached() {
        send_line(&serde_json::json!({ "hotUpdate": { "modules": modules } }));
    }
}

/// The app's side of a design tool's connection.
#[module]
pub(crate) struct Design;

#[module(name = "design")]
impl Design {
    /// Whether a design tool shows this app: the app was started as its
    /// design host (`NSH_DESIGN_SOCKET`). Without one, `next()` never
    /// resolves and `send()` does nothing. Rust: `design_mode()`.
    pub(crate) fn active() -> bool {
        attached()
    }

    /// The tool's next message, an object: the first one not taken yet, or
    /// the next to come. Messages arrive in the order the tool sent them.
    pub(crate) async fn next() -> JsonValue {
        std::future::poll_fn(|cx| {
            let mut inbox = INBOX.lock().unwrap_or_else(|e| e.into_inner());
            match inbox.messages.pop_front() {
                Some(message) => Poll::Ready(message),
                None => {
                    if !inbox.waiting.iter().any(|w| w.will_wake(cx.waker())) {
                        inbox.waiting.push(cx.waker().clone());
                    }
                    Poll::Pending
                }
            }
        })
        .await
    }

    /// Sends `message`, an object, to the tool.
    pub(crate) fn send(message: JsonValue) -> Result<(), JsError> {
        if !message.is_object() {
            return Err(JsError::Type("nsh/design: send takes an object".to_owned()));
        }
        send_line(&message);
        Ok(())
    }

    /// What changed under each view whose test id starts with `prefix`
    /// (a root), since the last call: `{ roots: { <the rest of its test
    /// id>: { nodes: [...] } }, gone: [<roots no longer there>] }`, or `null`
    /// when nothing changed or the build has no dev hooks. All roots again
    /// after `setOverrides`. A node is `{ id, parent, kind, name, class,
    /// testId, text, x, y, width, height, source, hidden, overridden,
    /// slot, place }`; a component instance (`kind: "component"`, `{ id, parent,
    /// name, key, source }`) sits between the nodes it rendered and their
    /// parent, its id above every node's ([`layers::INSTANCE_IDS`]).
    /// Instances whose key contains `hide` (the tool's own components) are
    /// left out.
    ///
    /// A view that hosts a Rust component is `kind: "host"`, its `name`
    /// the component's JS export and its `source` where the app wrote it
    /// (a registered native view stays `kind: "native"`). What the
    /// component draws inside its host is not listed, the components its
    /// view nests neither; what the app gave it is, under the host in the
    /// order the view placed it: its JSX children, and for each prop the
    /// app fills with content the node holding it, whose `slot` is the
    /// prop's JS name (a named slot's holder, the list of a rows prop, what
    /// a render function rendered: the glue's nodes, with no `source`; the
    /// app's own are under them). A row a component's list wraps lists
    /// only the app's row.
    ///
    /// A slot marker (a component whose view calls
    /// [`crate::element::design_slot`]) has `place`, its slot's name (every
    /// other layer `place: null`). One the component's view draws is listed
    /// under that component's host, empty or not, with what it holds under
    /// it; one a component nested in that view draws for its own slot is
    /// not.
    pub(crate) async fn layers(prefix: String, hide: Option<String>) -> JsonValue {
        layers::layers(&prefix, hide.as_deref()).await
    }

    /// Layer `id` in full: a node's style, box, states, events, role,
    /// label, source and component, or a component instance's props (`{
    /// props: [{ name, value: { kind, value } }] }`); `null` when it is
    /// gone or the build has no dev hooks. A host's `component` is what
    /// its Rust component takes, from its spec: `{ name, props: [{ name,
    /// kind: "value" | "renderer" | "slot" | "children" | "items", type,
    /// optional, value }], events: [{ name, type, value }] }` (an event's
    /// `name` is its handler's; `type` is TypeScript, `null` in a build
    /// without the text of declarations, as apps' hosts are). `value` is
    /// what the app passes, read as an instance's props are (a getter is
    /// `{ kind: "getter" }`, never called; rows by their data, `each`),
    /// `null` for what it leaves out; hot bundles keep it, so without one
    /// every `value` is `null`. Other nodes have `component: null`.
    pub(crate) async fn detail(id: f64) -> JsonValue {
        layers::detail(id).await
    }

    /// The overrides: `{ "<module>:<line>:<column>": { class, replace,
    /// states } }`. Every element written at one of those places gets its
    /// classes (over its own, or in their place with `replace`) and states
    /// (a `DevOverride`'s bits), and gets them again when it is made anew;
    /// the others none. Applied by the next `layers()`.
    pub(crate) fn set_overrides(overrides: JsonValue) {
        layers::set_overrides(&overrides);
    }

    /// Puts a live override on node `node_id` inside the mounted live window
    /// (`"mounted"`), or clears it when `layer` is `null` (restoring the node's
    /// authored classes, inline style, text and Rust host props). Never walks
    /// the layer tree or touches offscreen picture pool windows. Returns
    /// whether the node existed in the mounted window.
    pub(crate) async fn override_node(node_id: f64, layer: Option<JsonValue>) -> bool {
        layers::override_node(node_id, layer.as_ref()).await
    }

    /// Reads committed post-layout bounds (`{ id, x, y, width, height }[]`) for
    /// nodes inside the mounted live window (`"mounted"`), filtered to `ids`
    /// when provided (or all laid-out descendants when omitted or `null`).
    pub(crate) async fn mounted_boxes(ids: Option<Vec<f64>>) -> JsonValue {
        layers::mounted_boxes(ids.as_deref()).await
    }

    /// Updates or clears (`props === null`) the dev reactive prop-override map
    /// for an inner workspace TSX component call site identified by `stamp`
    /// (`"<module>:<line>:<column>"`). Runs synchronously on the JS engine
    /// thread and returns `false` when no JS prop-override hook is registered
    /// or in builds without `inspect`.
    pub(crate) fn override_js_props(stamp: String, props: Option<JsonValue>) -> bool {
        let map = match props {
            None | Some(JsonValue::Null) => None,
            Some(JsonValue::Object(map)) => Some(map),
            Some(_) => return false,
        };
        override_js_props(&stamp, map.as_ref())
    }

    /// Resolves once window `id` (`Window.open`'s) has been quiet for 50 ms
    /// (no batch applied, no animation that ends by itself running;
    /// animations that loop forever do not count), at most 1 s: `{
    /// timedOut }`, true when it was still busy then. Dev builds a design
    /// tool started; otherwise, and for a window that is not open, it
    /// rejects (`code`: `ERR_NSH_DESIGN_NOT_ACTIVE`,
    /// `ERR_FEATURE_UNAVAILABLE_ON_PLATFORM`, `ERR_NSH_DESIGN_NO_WINDOW`).
    pub(crate) async fn settled(id: String) -> Result<JsonValue, JsError> {
        let settled = settled(&id).await?;
        Ok(serde_json::json!({ "timedOut": settled.timed_out }))
    }

    /// Draws window `id`'s content, or `rect` of it (its points from the
    /// content's top left), at `scale` pixels a point into the file at
    /// `path` (absolute; a path the tool chose): raw pixels, RGBA with
    /// alpha premultiplied, sRGB, rows from the top, no padding. The
    /// overrides of `setOverrides` are put on first and laid out, and the
    /// picture waits for a frame after them; animations that loop forever
    /// stand at their first frame. Resolves to `{ width, height, layers,
    /// modules }`: the pixel size, every layer under the window's root in
    /// `layers()`' node shape (instances whose key or call site contains
    /// `hide` left out; `layers()`' own "since the last call" is not
    /// touched) and the source modules those layers use. Rejects with a
    /// `code`: `ERR_NSH_DESIGN_NOT_ACTIVE`,
    /// `ERR_FEATURE_UNAVAILABLE_ON_PLATFORM`, `ERR_INVALID_ARG_VALUE`,
    /// `ERR_NSH_DESIGN_NO_WINDOW`, `ERR_NSH_DESIGN_RECT_OUTSIDE`,
    /// `ERR_NSH_DESIGN_PATH`.
    pub(crate) async fn picture(id: String, options: JsonValue) -> Result<JsonValue, JsError> {
        let options = PictureOptions::from_json(&options)?;
        let picture = picture(&id, &options).await?;
        Ok(serde_json::json!({
            "width": picture.width,
            "height": picture.height,
            "layers": picture.layers,
            "modules": picture.modules,
        }))
    }

    /// Draws a batch of tiles of window `id`'s content at `scale` pixels a
    /// point into the files named in `options.tiles` (`{ rect, path }[]`) in
    /// one union-rect capture pass per `<= 4096 x 4096` pixel chunk, slicing
    /// and writing tiles in parallel on background worker threads. Pixels
    /// are raw 8-bit premultiplied sRGB (`format`: `"bgra"` by default, or
    /// `"rgba"`), rows from the top, no padding. Set `includeLayers: false`
    /// to skip layer tree and module extraction (returns empty `layers` and
    /// `modules`). Resolves to `{ tiles: [{ path, width, height }], layers,
    /// modules }`. Rejects with the same error `code`s as `picture()`.
    pub(crate) async fn picture_batch(
        id: String,
        options: JsonValue,
    ) -> Result<JsonValue, JsError> {
        let options = PictureBatchOptions::from_json(&options)?;
        let batch = picture_batch(&id, &options).await?;
        let tiles: Vec<JsonValue> = batch
            .tiles
            .into_iter()
            .map(|t| {
                serde_json::json!({
                    "path": t.path.to_string_lossy(),
                    "width": t.width,
                    "height": t.height,
                })
            })
            .collect();
        Ok(serde_json::json!({
            "tiles": tiles,
            "layers": batch.layers,
            "modules": batch.modules,
        }))
    }
}

pub(crate) mod layers {
    #[cfg(not(feature = "inspect"))]
    use crate::JsonValue;

    /// Where component instances' layer ids start: above every node id
    /// (`u32`).
    #[cfg(feature = "inspect")]
    pub(crate) const INSTANCE_IDS: u64 = 1 << 32;

    #[cfg(not(feature = "inspect"))]
    pub(crate) async fn layers(_prefix: &str, _hide: Option<&str>) -> JsonValue {
        JsonValue::Null
    }

    #[cfg(not(feature = "inspect"))]
    pub(crate) async fn detail(_id: f64) -> JsonValue {
        JsonValue::Null
    }

    #[cfg(not(feature = "inspect"))]
    pub(crate) fn set_overrides(_overrides: &JsonValue) {}

    #[cfg(not(feature = "inspect"))]
    pub(crate) async fn override_node(_node_id: f64, _layer: Option<&JsonValue>) -> bool {
        false
    }

    #[cfg(not(feature = "inspect"))]
    pub(crate) async fn mounted_boxes(_ids: Option<&[f64]>) -> JsonValue {
        JsonValue::Array(Vec::new())
    }

    #[cfg(feature = "inspect")]
    pub(crate) use shown::{
        apply_window_overrides, detail, layers, mounted_boxes, only_live_mounted_overrides,
        override_node, set_overrides, window,
    };
    #[cfg(all(feature = "inspect", test))]
    pub(crate) use shown::{parse_live_override, style_patch_from_json};

    #[cfg(feature = "inspect")]
    mod shown {
        use std::{
            cell::RefCell,
            collections::{HashMap, HashSet},
            hash::{Hash, Hasher},
        };

        use serde_json::{Map, Value, json};

        use super::INSTANCE_IDS;
        use crate::{
            NodeId,
            element::{
                PropKind, dev_facts_batch, dev_host_props, dev_instance_props, dev_node,
                dev_override, dev_override_in_window, dev_source, dev_tree, dev_window_boxes,
            },
            inspect::{
                DevComponent, DevDetail, DevInstance, DevNode, DevOverride, DevProp, DevSource,
            },
            runtime::design::MOUNT_WINDOW,
            tailwind::state,
        };

        /// Deserializes a JSON style object (or array of objects) into a
        /// [`crate::StylePatch`], supporting numeric, string, null, structured
        /// shadow arrays (`boxShadow`/`textShadow`), `transform` step arrays,
        /// and `fontVariant`/`transformOrigin` arrays.
        pub(crate) fn style_patch_from_json(value: &Value) -> crate::StylePatch {
            fn shadow_list(key: &str, items: &[Value]) -> Option<String> {
                let mut layers = Vec::with_capacity(items.len());
                for item in items {
                    let obj = item.as_object()?;
                    let x = obj.get("x").and_then(Value::as_f64).unwrap_or(0.0);
                    let y = obj.get("y").and_then(Value::as_f64).unwrap_or(0.0);
                    let mut parts = Vec::with_capacity(6);
                    if key == "boxShadow" && obj.get("inset").and_then(Value::as_bool) == Some(true)
                    {
                        parts.push("inset".to_owned());
                    }
                    parts.push(format!("{x}px"));
                    parts.push(format!("{y}px"));
                    if let Some(blur) = obj.get("blur").and_then(Value::as_f64) {
                        parts.push(format!("{blur}px"));
                        if key == "boxShadow"
                            && let Some(spread) = obj.get("spread").and_then(Value::as_f64)
                        {
                            parts.push(format!("{spread}px"));
                        }
                    } else if key == "boxShadow"
                        && let Some(spread) = obj.get("spread").and_then(Value::as_f64)
                    {
                        parts.push("0px".to_owned());
                        parts.push(format!("{spread}px"));
                    }
                    if let Some(color) = obj.get("color").and_then(Value::as_str) {
                        parts.push(color.to_owned());
                    }
                    layers.push(parts.join(" "));
                }
                Some(layers.join(", "))
            }

            fn transform_list(items: &[Value]) -> Option<String> {
                let mut steps = Vec::with_capacity(items.len());
                for item in items {
                    let obj = item.as_object()?;
                    for (name, arg) in obj {
                        match arg {
                            Value::String(s) => steps.push(format!("{name}({s})")),
                            Value::Number(n) => {
                                let num = n.as_f64()?;
                                if matches!(
                                    name.as_str(),
                                    "translateX" | "translateY" | "translateZ" | "perspective"
                                ) {
                                    steps.push(format!("{name}({num}px)"));
                                } else {
                                    steps.push(format!("{name}({num})"));
                                }
                            }
                            _ => return None,
                        }
                    }
                }
                Some(steps.join(" "))
            }

            fn walk(value: &Value, style: &mut crate::Style, patch: &mut crate::StylePatch) {
                use crate::StyleValue as V;
                match value {
                    Value::Object(entries) => {
                        for (key, val) in entries {
                            if (key == "boxShadow" || key == "textShadow")
                                && let Some(items) = val.as_array()
                            {
                                if let Some(css) = shadow_list(key, items)
                                    && let Err(e) = patch.set(style, key, V::Str(&css))
                                {
                                    log::warn!(target: "nsh::design", "override style `{key}`: {e:?}");
                                }
                                continue;
                            }
                            if key == "transform"
                                && let Some(items) = val.as_array()
                            {
                                if let Some(css) = transform_list(items)
                                    && let Err(e) = patch.set(style, key, V::Str(&css))
                                {
                                    log::warn!(target: "nsh::design", "override style `{key}`: {e:?}");
                                }
                                continue;
                            }
                            if (key == "fontVariant" || key == "transformOrigin")
                                && let Some(items) = val.as_array()
                            {
                                let mut words = Vec::with_capacity(items.len());
                                for item in items {
                                    if let Some(n) = item.as_f64() {
                                        words.push(format!("{n}px"));
                                    } else if let Some(s) = item.as_str() {
                                        words.push(s.to_owned());
                                    }
                                }
                                let joined = words.join(" ");
                                if let Err(e) = patch.set(style, key, V::Str(&joined)) {
                                    log::warn!(target: "nsh::design", "override style `{key}`: {e:?}");
                                }
                                continue;
                            }
                            let v = match val {
                                Value::Number(n) => V::Number(n.as_f64().unwrap_or(0.0) as f32),
                                Value::String(s) => V::Str(s),
                                Value::Null => V::Null,
                                _ => {
                                    log::warn!(
                                        target: "nsh::design",
                                        "override style `{key}`: unsupported JSON value type"
                                    );
                                    continue;
                                }
                            };
                            match patch.set(style, key, v) {
                                Ok(()) => {}
                                Err(crate::StyleError::UnknownProperty) => {
                                    log::warn!(
                                        target: "nsh::design",
                                        "unsupported override style property `{key}`"
                                    );
                                }
                                Err(crate::StyleError::InvalidValue) => {
                                    log::warn!(
                                        target: "nsh::design",
                                        "invalid override style value for `{key}`"
                                    );
                                }
                            }
                        }
                    }
                    Value::Array(items) => {
                        for item in items {
                            walk(item, style, patch);
                        }
                    }
                    _ => {}
                }
            }

            let mut style = crate::Style::default();
            let mut patch = crate::StylePatch::default();
            walk(value, &mut style, &mut patch);
            patch
        }

        fn parse_states(value: &Value) -> u16 {
            match value {
                Value::Number(n) => n.as_u64().unwrap_or(0) as u16,
                Value::Array(items) => {
                    let mut mask = 0u16;
                    for item in items {
                        let Some(name) = item.as_str() else {
                            continue;
                        };
                        mask |= match name {
                            "active" | "pressed" => state::PRESSED,
                            "hover" | "hovered" => state::HOVERED,
                            "focus" | "focused" => state::FOCUSED,
                            "disabled" => state::DISABLED,
                            "focus-within" | "focusWithin" => state::FOCUS_WITHIN,
                            "selected" => state::SELECTED,
                            "checked" => state::CHECKED,
                            "indeterminate" => state::INDETERMINATE,
                            "expanded" | "aria-expanded" => state::EXPANDED,
                            "aria-pressed" => state::ARIA_PRESSED,
                            "busy" | "aria-busy" => state::BUSY,
                            "focus-visible" | "focusVisible" => state::FOCUS_VISIBLE,
                            "invalid" | "aria-invalid" => state::INVALID,
                            _ => 0,
                        };
                    }
                    mask
                }
                _ => 0,
            }
        }

        /// Parses a `LiveNodeOverride` (or `setOverrides` entry) JSON object
        /// into a [`DevOverride`].
        pub(crate) fn parse_live_override(value: &Value) -> DevOverride {
            DevOverride {
                class: value["class"].as_str().unwrap_or("").to_owned(),
                replace_class: value
                    .get("replaceClass")
                    .or_else(|| value.get("replace"))
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                style: value
                    .get("style")
                    .map(style_patch_from_json)
                    .unwrap_or_default(),
                states: value.get("states").map(parse_states).unwrap_or(0),
                text: value.get("text").and_then(Value::as_str).map(str::to_owned),
                props: value.get("props").and_then(Value::as_object).cloned(),
            }
        }

        #[derive(Default)]
        struct State {
            /// Each root's fingerprint, as last reported.
            seen: HashMap<String, u64>,
            /// The overrides asked for, by where the element was written.
            wanted: HashMap<String, DevOverride>,
            /// The override on each node now (from `setOverrides`).
            applied: HashMap<NodeId, DevOverride>,
            /// Nodes with an active direct `MOUNT_WINDOW` live override
            /// (`design.overrideNode`).
            direct_overrides: HashSet<NodeId>,
            /// The overrides changed: every root is looked at again.
            dirty: bool,
        }

        crate::pooled_thread_local! {
            static STATE: RefCell<State> = RefCell::default();
        }

        /// True when only direct `MOUNT_WINDOW` live overrides (`overrideNode`
        /// or `overrideJsProps`) are active and no `setOverrides` batch
        /// overrides exist.
        pub(crate) fn only_live_mounted_overrides() -> bool {
            STATE.with_borrow(|s| {
                s.wanted.is_empty()
                    && (!s.direct_overrides.is_empty()
                        || super::super::has_live_js_prop_overrides())
            })
        }

        pub(crate) async fn override_node(node_id: f64, layer: Option<&Value>) -> bool {
            if !(node_id.is_finite() && node_id >= 0.0) {
                return false;
            }
            let Ok(id) = NodeId::try_from(node_id as u64) else {
                return false;
            };
            let parsed = layer.filter(|v| !v.is_null()).map(parse_live_override);
            let is_setting = parsed.is_some();
            let found = dev_override_in_window(MOUNT_WINDOW, id, parsed).await;
            STATE.with_borrow_mut(|s| {
                if is_setting && found {
                    s.direct_overrides.insert(id);
                } else if !is_setting {
                    s.direct_overrides.remove(&id);
                }
            });
            found
        }

        pub(crate) async fn mounted_boxes(ids: Option<&[f64]>) -> Value {
            let filter = ids.map(|list| {
                list.iter()
                    .copied()
                    .filter(|n| n.is_finite() && *n >= 0.0)
                    .filter_map(|n| NodeId::try_from(n as u64).ok())
                    .collect::<Vec<_>>()
            });
            let boxes = dev_window_boxes(MOUNT_WINDOW, filter).await;
            Value::Array(
                boxes
                    .into_iter()
                    .map(|(id, bounds)| {
                        json!({
                            "id": u64::from(id),
                            "x": finite(bounds.origin.x),
                            "y": finite(bounds.origin.y),
                            "width": finite(bounds.size.width),
                            "height": finite(bounds.size.height),
                        })
                    })
                    .collect(),
            )
        }

        /// The layers of a root: its nodes in tree order, and the node
        /// each is listed under where that is not the root.
        struct Shown<'a> {
            nodes: Vec<&'a DevNode>,
            parents: HashMap<NodeId, NodeId>,
        }

        /// What the core says of a node besides the tree.
        struct Facts {
            source: Option<DevSource>,
            instances: Vec<DevInstance>,
        }

        pub(crate) fn set_overrides(overrides: &Value) {
            let wanted = overrides
                .as_object()
                .into_iter()
                .flatten()
                .map(|(key, value)| (key.clone(), parse_live_override(value)))
                .collect();
            STATE.with_borrow_mut(|s| {
                s.wanted = wanted;
                s.dirty = true;
            });
        }

        pub(crate) async fn layers(prefix: &str, hide: Option<&str>) -> Value {
            let tree = dev_tree().await;
            let by_id: HashMap<NodeId, &DevNode> = tree.nodes.iter().map(|n| (n.id, n)).collect();
            let dirty = STATE.with_borrow_mut(|s| std::mem::take(&mut s.dirty));
            let mut roots = Map::new();
            let mut present = HashSet::new();
            for node in &tree.nodes {
                let Some(root) = node.test_id.as_deref().and_then(|t| t.strip_prefix(prefix))
                else {
                    continue;
                };
                present.insert(root.to_owned());
                let shown = below(node, &by_id);
                let nodes = &shown.nodes;
                let print = fingerprint(nodes);
                let unchanged = STATE.with_borrow(|s| s.seen.get(root) == Some(&print));
                if unchanged && !dirty {
                    continue;
                }
                STATE.with_borrow_mut(|s| s.seen.insert(root.to_owned(), print));
                let facts = facts(nodes).await;
                let _changed = apply(nodes, &facts).await;
                roots.insert(
                    root.to_owned(),
                    json!({ "nodes": list(&shown, &facts, hide) }),
                );
            }
            let gone: Vec<String> = STATE.with_borrow_mut(|s| {
                let gone: Vec<String> = s
                    .seen
                    .keys()
                    .filter(|k| !present.contains(*k))
                    .cloned()
                    .collect();
                for key in &gone {
                    s.seen.remove(key);
                }
                gone
            });
            if roots.is_empty() && gone.is_empty() {
                return Value::Null;
            }
            json!({ "roots": roots, "gone": gone })
        }

        /// Every layer under `root` (a window's root node), the overrides
        /// asked for put on first and laid out, listed as [`layers`] lists
        /// a root's, and the modules they use, as stamps name them: where
        /// each layer was written, and each component instance's module.
        /// Also reports whether any overrides actually changed (`bool`).
        /// The state of [`layers`]' "since the last call" stays as it is.
        /// `None` once the root is gone.
        pub(crate) async fn window(
            root: NodeId,
            hide: Option<&str>,
        ) -> Option<(Vec<Value>, Vec<String>, bool)> {
            window_with(root, hide, dev_tree, facts_by_ids, apply).await
        }

        /// Applies any pending `design.setOverrides` to `root` without
        /// extracting the layer tree or module list (`includeLayers: false`).
        /// When no overrides are configured or applied, returns `Some(false)`
        /// with zero engine round-trips.
        pub(crate) async fn apply_window_overrides(root: NodeId) -> Option<bool> {
            let has_overrides =
                STATE.with_borrow(|s| !s.wanted.is_empty() || !s.applied.is_empty());
            if !has_overrides {
                return Some(false);
            }
            let tree = dev_tree().await;
            let by_id: HashMap<NodeId, &DevNode> = tree.nodes.iter().map(|n| (n.id, n)).collect();
            let shown = below(by_id.get(&root)?, &by_id);
            let ids: Vec<NodeId> = shown.nodes.iter().map(|n| n.id).collect();
            let initial_facts = facts_by_ids(ids).await;
            let changed = apply(&shown.nodes, &initial_facts).await;
            Some(changed)
        }

        /// Parameterized core of [`window`]: when `apply_overrides` reports
        /// `changed == false`, reuses the already-fetched `shown` and `facts`
        /// instead of issuing a second `facts()` round-trip.
        async fn window_with<FT, FF, FA, TreeFut, FactsFut, ApplyFut>(
            root: NodeId,
            hide: Option<&str>,
            mut fetch_tree: FT,
            mut fetch_facts: FF,
            mut apply_overrides: FA,
        ) -> Option<(Vec<Value>, Vec<String>, bool)>
        where
            FT: FnMut() -> TreeFut,
            TreeFut: std::future::Future<Output = crate::inspect::DevTree>,
            FF: FnMut(Vec<NodeId>) -> FactsFut,
            FactsFut: std::future::Future<Output = HashMap<NodeId, Facts>>,
            FA: FnMut(&[&DevNode], &HashMap<NodeId, Facts>) -> ApplyFut,
            ApplyFut: std::future::Future<Output = bool>,
        {
            let tree = fetch_tree().await;
            let by_id: HashMap<NodeId, &DevNode> = tree.nodes.iter().map(|n| (n.id, n)).collect();
            let shown = below(by_id.get(&root)?, &by_id);
            let ids: Vec<NodeId> = shown.nodes.iter().map(|n| n.id).collect();
            let initial_facts = fetch_facts(ids).await;
            let apply_fut = apply_overrides(&shown.nodes, &initial_facts);
            let changed = apply_fut.await;
            if !changed {
                let layers = list(&shown, &initial_facts, hide);
                let mods = modules(&shown, &initial_facts, hide);
                return Some((layers, mods, false));
            }
            drop(shown);
            drop(by_id);
            drop(tree);
            // The tree as the commit after the overrides lays it out.
            let tree = fetch_tree().await;
            let by_id: HashMap<NodeId, &DevNode> = tree.nodes.iter().map(|n| (n.id, n)).collect();
            let shown = below(by_id.get(&root)?, &by_id);
            let ids: Vec<NodeId> = shown.nodes.iter().map(|n| n.id).collect();
            let updated_facts = fetch_facts(ids).await;
            let layers = list(&shown, &updated_facts, hide);
            Some((layers, modules(&shown, &updated_facts, hide), true))
        }

        /// The modules `shown`'s layers were written in, and those of the
        /// component instances that rendered them (where each was used, and
        /// where its component is), sorted.
        fn modules(
            shown: &Shown<'_>,
            facts: &HashMap<NodeId, Facts>,
            hide: Option<&str>,
        ) -> Vec<String> {
            let hidden = |key: &str| hide.is_some_and(|h| !h.is_empty() && key.contains(h));
            let mut modules = std::collections::BTreeSet::new();
            for node in &shown.nodes {
                let Some(f) = facts.get(&node.id) else {
                    continue;
                };
                if let Some(source) = &f.source {
                    modules.insert(source.module.to_string());
                }
                for instance in f.instances.iter().filter(|i| !hidden(&i.key)) {
                    if let Some((module, _)) = instance.key.rsplit_once(':') {
                        modules.insert(module.to_owned());
                    }
                    if let Some(site) = instance.call_site.as_ref().filter(|s| !hidden(&s.module)) {
                        modules.insert(site.module.to_string());
                    }
                }
            }
            modules.into_iter().collect()
        }

        pub(crate) async fn detail(id: f64) -> Value {
            if !(id.is_finite() && id >= 0.0) {
                return Value::Null;
            }
            let id = id as u64;
            if id >= INSTANCE_IDS {
                let Ok(instance) = u32::try_from(id - INSTANCE_IDS) else {
                    return Value::Null;
                };
                let props = dev_instance_props(instance).await;
                let props: Vec<Value> = props
                    .iter()
                    .map(|(name, value)| json!({ "name": name, "value": prop(value) }))
                    .collect();
                return json!({ "props": props });
            }
            let Ok(node) = NodeId::try_from(id) else {
                return Value::Null;
            };
            // All asked before any is awaited: one round trip.
            let (detail, source, passed) = (dev_node(node), dev_source(node), dev_host_props(node));
            let (detail, source, passed) = (detail.await, source.await, passed.await);
            let Some(detail) = detail else {
                return Value::Null;
            };
            let edges = |e: &crate::inspect::DevEdges| json!({ "top": finite(e.top), "right": finite(e.right), "bottom": finite(e.bottom), "left": finite(e.left) });
            json!({
                "style": style(&detail),
                "width": finite(detail.layout.size.width),
                "height": finite(detail.layout.size.height),
                "padding": edges(&detail.layout.padding),
                "border": edges(&detail.layout.border),
                "margin": edges(&detail.layout.margin),
                "states": detail.states,
                "events": events(&detail),
                "role": role(&detail),
                "label": detail.accessibility.as_ref().and_then(|a| a.label.as_deref()),
                "source": source.as_ref().map(stamp),
                "component": detail.component.as_ref().map(|c| component(c, &passed)),
            })
        }

        /// The nodes under `root`, in tree order, without `root`. Under a
        /// host only what the app gave its component is listed, wherever
        /// the component's view placed it, as the host's own, and the slot
        /// markers its view draws: what else the view draws is not.
        fn below<'a>(root: &'a DevNode, by_id: &HashMap<NodeId, &'a DevNode>) -> Shown<'a> {
            let mut shown = Shown {
                nodes: Vec::new(),
                parents: HashMap::new(),
            };
            // A node to look at: the layer it would be under, and whether
            // it is in that layer's component's view.
            let mut stack: Vec<(NodeId, Option<NodeId>, bool)> = Vec::new();
            let under = |stack: &mut Vec<_>, node: &DevNode, parent: Option<NodeId>| {
                let in_view = node.flags.host;
                stack.extend(
                    node.children
                        .iter()
                        .rev()
                        .map(|&child| (child, parent, in_view)),
                );
            };
            under(&mut stack, root, None);
            while let Some((id, parent, in_view)) = stack.pop() {
                let Some(node) = by_id.get(&id) else {
                    continue;
                };
                // A slot marker the host's own view drew (not one a component
                // it nests drew for its own slot) is the host's layer.
                let marks_slot = parent
                    .is_some_and(|host| node.place.as_ref().is_some_and(|p| p.of == Some(host)));
                if in_view && node.given.is_none() && !marks_slot {
                    // The view's own: looked through for what it places.
                    stack.extend(
                        node.children
                            .iter()
                            .rev()
                            .map(|&child| (child, parent, true)),
                    );
                    continue;
                }
                shown.nodes.push(*node);
                if let Some(parent) = parent {
                    shown.parents.insert(node.id, parent);
                }
                under(&mut stack, node, Some(node.id));
            }
            shown
        }

        /// What the nodes show: their shape, classes, text and frames.
        fn fingerprint(nodes: &[&DevNode]) -> u64 {
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            for node in nodes {
                node.id.hash(&mut hasher);
                node.kind.hash(&mut hasher);
                node.children.hash(&mut hasher);
                node.component.hash(&mut hasher);
                node.class.hash(&mut hasher);
                node.test_id.hash(&mut hasher);
                node.text.hash(&mut hasher);
                node.place.as_ref().map(|p| &p.name).hash(&mut hasher);
                if let Some(given) = &node.given {
                    given.slot.hash(&mut hasher);
                    given.renderer.hash(&mut hasher);
                    given.render_key.hash(&mut hasher);
                }
                let page = node.page.unwrap_or(node.frame.origin);
                for value in [
                    page.x,
                    page.y,
                    node.frame.size.width,
                    node.frame.size.height,
                ] {
                    finite(value).to_bits().hash(&mut hasher);
                }
                (node.flags.hidden || node.flags.culled).hash(&mut hasher);
            }
            hasher.finish()
        }

        /// Every node's source and instances, all asked before any is
        /// awaited: one round trip.
        async fn facts(nodes: &[&DevNode]) -> HashMap<NodeId, Facts> {
            let ids: Vec<NodeId> = nodes.iter().map(|n| n.id).collect();
            facts_by_ids(ids).await
        }

        async fn facts_by_ids(ids: Vec<NodeId>) -> HashMap<NodeId, Facts> {
            if ids.is_empty() {
                return HashMap::new();
            }
            let batch = dev_facts_batch(ids).await;
            let mut out = HashMap::with_capacity(batch.len());
            for (id, source, instances) in batch {
                out.insert(id, Facts { source, instances });
            }
            out
        }

        /// Puts on each node the override its source asks for, and takes
        /// it off the others; whether any changed.
        fn apply(
            nodes: &[&DevNode],
            facts: &HashMap<NodeId, Facts>,
        ) -> impl std::future::Future<Output = bool> + use<> {
            let changes: Vec<(NodeId, Option<DevOverride>)> = STATE.with_borrow_mut(|s| {
                let mut changes = Vec::new();
                for node in nodes {
                    if s.direct_overrides.contains(&node.id) {
                        continue;
                    }
                    let wanted = facts
                        .get(&node.id)
                        .and_then(|f| f.source.as_ref())
                        .and_then(|source| {
                            s.wanted
                                .get(&source.instance_id())
                                .or_else(|| s.wanted.get(&key(source)))
                        })
                        .cloned();
                    // A node made again has none, whatever was put on the
                    // node that had its id.
                    let on_node = if node.flags.overridden {
                        s.applied.get(&node.id).cloned()
                    } else {
                        None
                    };
                    if wanted != on_node {
                        match &wanted {
                            Some(layer) => s.applied.insert(node.id, layer.clone()),
                            None => s.applied.remove(&node.id),
                        };
                        changes.push((node.id, wanted));
                    }
                }
                changes
            });
            async move {
                let asked: Vec<_> = changes
                    .into_iter()
                    .map(|(id, layer)| dev_override(id, layer))
                    .collect();
                let changed = !asked.is_empty();
                for answer in asked {
                    answer.await;
                }
                changed
            }
        }

        /// The layers, parents before children: each node, and each
        /// component instance before the first node it rendered.
        fn list(
            shown: &Shown<'_>,
            facts: &HashMap<NodeId, Facts>,
            hide: Option<&str>,
        ) -> Vec<Value> {
            let hidden = |key: &str| hide.is_some_and(|h| !h.is_empty() && key.contains(h));
            let chain = |id: NodeId| -> Vec<&DevInstance> {
                facts.get(&id).map_or_else(Vec::new, |f| {
                    f.instances
                        .iter()
                        .rev()
                        .filter(|i| !hidden(&i.key))
                        .collect()
                })
            };
            let wanted: HashSet<String> = STATE.with_borrow(|s| s.wanted.keys().cloned().collect());
            let mut out = Vec::new();
            let mut made = HashSet::new();
            for node in &shown.nodes {
                let parent = shown.parents.get(&node.id).copied();
                let mine = chain(node.id);
                // A node the core made (odd ids: a slot marker a view drew)
                // renders in no instance: the chain to compare with is that
                // of the nearest layer above it that the script made.
                let mut script_parent = parent;
                while let Some(p) = script_parent.filter(|p| p % 2 == 1) {
                    script_parent = shown.parents.get(&p).copied();
                }
                let theirs = script_parent.map(chain).unwrap_or_default();
                let shared = mine
                    .iter()
                    .zip(theirs.iter())
                    .take_while(|(a, b)| a.id == b.id)
                    .count();
                let mut layer_parent = parent.map(u64::from);
                for instance in &mine[shared..] {
                    let pseudo = INSTANCE_IDS + u64::from(instance.id);
                    if made.insert(instance.id) {
                        let source = instance.call_site.as_ref().filter(|s| !hidden(&s.module));
                        out.push(json!({
                            "id": pseudo,
                            "parent": layer_parent,
                            "kind": "component",
                            "name": instance.key.rsplit(':').next().unwrap_or(&instance.key),
                            "key": instance.key,
                            "source": source.map(stamp),
                        }));
                    }
                    layer_parent = Some(pseudo);
                }
                let source = facts.get(&node.id).and_then(|f| f.source.as_ref());
                let page = node.page.unwrap_or(node.frame.origin);
                let mut layer = json!({
                    "id": u64::from(node.id),
                    "parent": layer_parent,
                    "kind": match node.component {
                        Some(_) if node.flags.host => "host",
                        Some(_) => "native",
                        None => node.kind,
                    },
                    "name": node.component.as_deref().map_or_else(|| title(node.kind), str::to_owned),
                    "class": node.class,
                    "testId": node.test_id.as_deref(),
                    "text": node.text,
                    "x": finite(page.x),
                    "y": finite(page.y),
                    "width": finite(node.frame.size.width),
                    "height": finite(node.frame.size.height),
                    "source": source.map(stamp),
                    "devId": source.map(DevSource::instance_id),
                    "hidden": node.flags.hidden || node.flags.culled,
                    "overridden": source.is_some_and(|s| wanted.contains(&s.instance_id()) || wanted.contains(&key(s))),
                    "slot": node.given.as_ref().and_then(|g| g.slot.as_deref()),
                    "place": node.place.as_ref().map(|p| &*p.name),
                });
                if let Some(given) = node.given.as_ref().filter(|g| g.renderer)
                    && let Some(obj) = layer.as_object_mut()
                {
                    obj.insert("renderer".to_owned(), Value::Bool(true));
                    if let Some(render_key) = given.render_key.as_deref() {
                        obj.insert("renderKey".to_owned(), Value::String(render_key.to_owned()));
                    }
                }
                out.push(layer);
            }
            out
        }

        fn key(source: &DevSource) -> String {
            format!("{}:{}:{}", source.module, source.line, source.column)
        }

        fn stamp(source: &DevSource) -> Value {
            let mut obj =
                json!({ "module": source.module, "line": source.line, "column": source.column });
            if let Some(instance_key) = &source.instance_key {
                obj["instanceKey"] = Value::String(instance_key.clone());
            }
            obj
        }

        /// `view` as `View`, `text-input` as `Text input`.
        fn title(kind: &str) -> String {
            let mut chars = kind.chars();
            chars.next().map_or_else(String::new, |first| {
                first
                    .to_uppercase()
                    .chain(chars)
                    .collect::<String>()
                    .replace('-', " ")
            })
        }

        fn lower_first(name: &str) -> String {
            let mut chars = name.chars();
            chars.next().map_or_else(String::new, |first| {
                first.to_lowercase().chain(chars).collect()
            })
        }

        /// A length as JSON carries it: a layout that has not run (a NaN)
        /// is 0.
        fn finite(points: crate::geometry::Points) -> f32 {
            let value = f32::from(points);
            if value.is_finite() { value } else { 0.0 }
        }

        fn style(detail: &DevDetail) -> Vec<Value> {
            detail
                .inline_style
                .iter()
                .map(|declaration| {
                    let text = format!("{declaration:?}");
                    let (name, value) = text.split_once('(').unwrap_or((&text, ""));
                    json!({ "name": lower_first(name), "value": value.trim_end_matches(')') })
                })
                .collect()
        }

        fn events(detail: &DevDetail) -> Vec<String> {
            crate::EventKind::ALL
                .iter()
                .filter(|event| detail.events.contains(**event))
                .map(|event| lower_first(&format!("{event:?}")))
                .collect()
        }

        fn role(detail: &DevDetail) -> Option<String> {
            let role = detail.accessibility.as_ref()?.role;
            let name = format!("{role:?}");
            (name != "None").then(|| lower_first(&name))
        }

        /// What a host's component takes, with what the app passes it.
        fn component(component: &DevComponent, passed: &[(String, DevProp)]) -> Value {
            let value = |name: &str| passed.iter().find(|(n, _)| n == name).map(|(_, v)| prop(v));
            let props: Vec<Value> = component
                .props
                .iter()
                .map(|p| {
                    let kind = match p.kind {
                        PropKind::Value => "value",
                        PropKind::Renderer => "renderer",
                        PropKind::Slot => "slot",
                        PropKind::Children => "children",
                        PropKind::Items => "items",
                    };
                    // Rows are passed as a list's: the data is `each`.
                    let passed = match p.kind {
                        PropKind::Items => value("each"),
                        _ => value(p.name),
                    };
                    json!({
                        "name": p.name,
                        "kind": kind,
                        "type": declared(&p.ts),
                        "optional": p.optional,
                        "value": passed,
                    })
                })
                .collect();
            let events: Vec<Value> = component
                .events
                .iter()
                .map(|e| {
                    json!({
                        "name": e.handler,
                        "type": declared(&e.data),
                        "value": value(&e.handler),
                    })
                })
                .collect();
            json!({ "name": component.name, "props": props, "events": events })
        }

        /// A spec's TypeScript, which only builds with declarations
        /// carry (`element::DECLARATIONS`).
        fn declared(ts: &str) -> Option<&str> {
            (!ts.is_empty()).then_some(ts)
        }

        fn prop(value: &DevProp) -> Value {
            match value {
                DevProp::Getter => json!({ "kind": "getter" }),
                DevProp::Function => json!({ "kind": "function" }),
                DevProp::Undefined => json!({ "kind": "undefined" }),
                DevProp::Null => json!({ "kind": "null" }),
                DevProp::Bool(b) => json!({ "kind": "boolean", "value": b }),
                DevProp::Number(n) => json!({ "kind": "number", "value": n }),
                DevProp::Text(t) => json!({ "kind": "string", "value": t }),
                DevProp::Object => json!({ "kind": "object" }),
            }
        }

        #[cfg(test)]
        mod window_tests {
            use std::sync::{
                Arc,
                atomic::{AtomicUsize, Ordering},
            };

            use super::*;
            use crate::{
                geometry::{Bounds, Points, point, size},
                inspect::{DevFlags, DevTree},
            };

            fn make_tree() -> DevTree {
                let root = DevNode {
                    id: 1,
                    kind: "view",
                    parent: None,
                    children: vec![2],
                    component: None,
                    given: None,
                    place: None,
                    class: None,
                    test_id: None,
                    text: None,
                    frame: Bounds::new(
                        point(Points(0.0), Points(0.0)),
                        size(Points(100.0), Points(80.0)),
                    ),
                    page: Some(point(Points(0.0), Points(0.0))),
                    flags: DevFlags::default(),
                };
                let child = DevNode {
                    id: 2,
                    kind: "view",
                    parent: Some(1),
                    children: vec![],
                    component: None,
                    given: None,
                    place: None,
                    class: Some("p-2".into()),
                    test_id: Some(Arc::from("card")),
                    text: None,
                    frame: Bounds::new(
                        point(Points(10.0), Points(10.0)),
                        size(Points(50.0), Points(40.0)),
                    ),
                    page: Some(point(Points(10.0), Points(10.0))),
                    flags: DevFlags::default(),
                };
                DevTree {
                    root: 1,
                    nodes: vec![root, child],
                }
            }

            #[test]
            fn window_reuses_facts_when_no_overrides_changed() {
                let rt = tokio::runtime::Builder::new_current_thread()
                    .build()
                    .unwrap();
                let tree_calls = Arc::new(AtomicUsize::new(0));
                let facts_calls = Arc::new(AtomicUsize::new(0));
                let tc = tree_calls.clone();
                let fc = facts_calls.clone();
                let result = rt.block_on(window_with(
                    1,
                    None,
                    move || {
                        tc.fetch_add(1, Ordering::SeqCst);
                        async { make_tree() }
                    },
                    move |ids| {
                        fc.fetch_add(1, Ordering::SeqCst);
                        async move {
                            ids.into_iter()
                                .map(|id| {
                                    (
                                        id,
                                        Facts {
                                            source: Some(DevSource {
                                                module: "src/Card.tsx".to_owned(),
                                                anchor: "Card".to_owned(),
                                                line: 4,
                                                column: 3,
                                                instance_key: None,
                                            }),
                                            instances: Vec::new(),
                                        },
                                    )
                                })
                                .collect()
                        }
                    },
                    |_nodes, _facts| async { false },
                ));
                let (layers, modules, changed) = result.expect("root exists");
                assert!(!changed);
                assert_eq!(layers.len(), 1);
                assert_eq!(modules, vec!["src/Card.tsx"]);
                assert_eq!(
                    tree_calls.load(Ordering::SeqCst),
                    1,
                    "tree must be fetched once"
                );
                assert_eq!(
                    facts_calls.load(Ordering::SeqCst),
                    1,
                    "facts must be fetched only once when apply() reports changed == false"
                );
            }

            #[test]
            fn window_refetches_tree_and_facts_when_overrides_changed() {
                let rt = tokio::runtime::Builder::new_current_thread()
                    .build()
                    .unwrap();
                let tree_calls = Arc::new(AtomicUsize::new(0));
                let facts_calls = Arc::new(AtomicUsize::new(0));
                let tc = tree_calls.clone();
                let fc = facts_calls.clone();
                let result = rt.block_on(window_with(
                    1,
                    None,
                    move || {
                        tc.fetch_add(1, Ordering::SeqCst);
                        async { make_tree() }
                    },
                    move |ids| {
                        fc.fetch_add(1, Ordering::SeqCst);
                        async move {
                            ids.into_iter()
                                .map(|id| {
                                    (
                                        id,
                                        Facts {
                                            source: Some(DevSource {
                                                module: "src/Card.tsx".to_owned(),
                                                anchor: "Card".to_owned(),
                                                line: 4,
                                                column: 3,
                                                instance_key: None,
                                            }),
                                            instances: Vec::new(),
                                        },
                                    )
                                })
                                .collect()
                        }
                    },
                    |_nodes, _facts| async { true },
                ));
                let (layers, modules, changed) = result.expect("root exists");
                assert!(changed);
                assert_eq!(layers.len(), 1);
                assert_eq!(modules, vec!["src/Card.tsx"]);
                assert_eq!(tree_calls.load(Ordering::SeqCst), 2);
                assert_eq!(facts_calls.load(Ordering::SeqCst), 2);
            }

            #[test]
            fn design_layers_emit_renderer_metadata_and_omit_on_static_slots() {
                use crate::inspect::{DevGiven, DevPlace};

                let bounds = Bounds::new(
                    point(Points(0.0), Points(0.0)),
                    size(Points(100.0), Points(40.0)),
                );
                let node = |id: NodeId, parent: Option<NodeId>, children: Vec<NodeId>| DevNode {
                    id,
                    kind: "view",
                    parent,
                    children,
                    component: None,
                    given: None,
                    place: None,
                    class: None,
                    test_id: None,
                    text: None,
                    frame: bounds,
                    page: Some(point(Points(0.0), Points(0.0))),
                    flags: DevFlags::default(),
                };

                let root = node(1, None, vec![2]);
                let mut host = node(2, Some(1), vec![4, 6, 8, 9, 10]);
                host.component = Some(Arc::from("DataTable"));
                host.flags.host = true;

                // Renderer callback holder with label (Contract A).
                let mut cell_holder = node(4, Some(2), vec![]);
                cell_holder.given = Some(DevGiven {
                    host: 2,
                    slot: Some(Arc::from("renderCell")),
                    renderer: true,
                    render_key: Some(Arc::from("Row 1 · Title")),
                });

                // Renderer callback holder without render_key.
                let mut unkeyed_renderer = node(6, Some(2), vec![]);
                unkeyed_renderer.given = Some(DevGiven {
                    host: 2,
                    slot: Some(Arc::from("renderEmpty")),
                    renderer: true,
                    render_key: None,
                });

                // Static named slot holder.
                let mut static_slot = node(8, Some(2), vec![]);
                static_slot.given = Some(DevGiven {
                    host: 2,
                    slot: Some(Arc::from("header")),
                    renderer: false,
                    render_key: None,
                });

                // Static `<Slot>` marker drawn by the host's own view (odd id).
                let mut slot_marker = node(9, Some(2), vec![]);
                slot_marker.place = Some(DevPlace {
                    name: Arc::from("footer"),
                    of: Some(2),
                });

                // Plain JSX child of the host.
                let mut jsx_child = node(10, Some(2), vec![]);
                jsx_child.given = Some(DevGiven {
                    host: 2,
                    slot: None,
                    renderer: false,
                    render_key: None,
                });

                let tree = DevTree {
                    root: 1,
                    nodes: vec![
                        root,
                        host,
                        cell_holder,
                        unkeyed_renderer,
                        static_slot,
                        slot_marker,
                        jsx_child,
                    ],
                };

                let rt = tokio::runtime::Builder::new_current_thread()
                    .build()
                    .unwrap();
                let (layers, _, _) = rt
                    .block_on(window_with(
                        1,
                        None,
                        move || {
                            let tree = tree.clone();
                            async move { tree }
                        },
                        |_ids| async { HashMap::new() },
                        |_nodes, _facts| async { false },
                    ))
                    .expect("root exists");

                let by_id = |id: u64| {
                    layers
                        .iter()
                        .find(|l| l["id"] == id)
                        .unwrap_or_else(|| panic!("missing layer {id}"))
                };

                let cell = by_id(4);
                assert_eq!(cell["slot"], "renderCell");
                assert_eq!(cell["renderer"], true);
                assert_eq!(cell["renderKey"], "Row 1 · Title");

                let unkeyed = by_id(6);
                assert_eq!(unkeyed["slot"], "renderEmpty");
                assert_eq!(unkeyed["renderer"], true);
                assert!(unkeyed.get("renderKey").is_none());

                let header = by_id(8);
                assert_eq!(header["slot"], "header");
                assert!(header.get("renderer").is_none());
                assert!(header.get("renderKey").is_none());

                let marker = by_id(9);
                assert_eq!(marker["place"], "footer");
                assert!(marker.get("renderer").is_none());
                assert!(marker.get("renderKey").is_none());

                let plain = by_id(10);
                assert!(plain["slot"].is_null());
                assert!(plain.get("renderer").is_none());
                assert!(plain.get("renderKey").is_none());
            }
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::{
        io::{BufRead, BufReader, Write},
        os::unix::net::UnixListener,
        sync::mpsc,
        time::Duration,
    };

    use serde_json::json;

    use super::*;

    /// One test: a process has one design host.
    #[test]
    fn a_design_host_talks_to_its_tool_one_line_at_a_time() {
        let path = std::env::temp_dir().join(format!("nsh-design-{}.sock", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let listener = UnixListener::bind(&path).unwrap();
        let (input_tx, input) = mpsc::channel();
        let (closed_tx, closed) = mpsc::channel();
        let input_tx = Mutex::new(input_tx);
        assert!(connect(
            path.to_string_lossy().into_owned(),
            DesignHooks {
                input: Box::new(move |m| input_tx.lock().unwrap().send(m).unwrap()),
                closed: Box::new(move || closed_tx.send(()).unwrap()),
            },
        ));
        assert!(attached());
        assert!(!connect(
            String::new(),
            DesignHooks {
                input: Box::new(|_| {}),
                closed: Box::new(|| {}),
            },
        ));
        let (mut tool, _) = listener.accept().unwrap();
        tool.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let mut lines = BufReader::new(tool.try_clone().unwrap()).lines();
        let mut next_line =
            || -> JsonValue { serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap() };
        assert_eq!(next_line(), json!({ "hello": {} }));

        // Input is the platform's, the rest the app's, in order.
        writeln!(
            tool,
            "{}",
            json!({ "pointer": { "id": "a", "kind": "down", "x": 1, "y": 2 } })
        )
        .unwrap();
        writeln!(tool, "{}", json!({ "open": { "id": "a" } })).unwrap();
        writeln!(tool, "not json").unwrap();
        writeln!(tool, "{}", json!({ "close": { "id": "a" } })).unwrap();
        let got = input.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(got["pointer"]["kind"], "down");
        let take = || {
            for _ in 0..500 {
                if let Some(m) = INBOX.lock().unwrap().messages.pop_front() {
                    return m;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            panic!("no message");
        };
        assert_eq!(take(), json!({ "open": { "id": "a" } }));
        assert_eq!(take(), json!({ "close": { "id": "a" } }));

        // Surfaces: new or changed ones, then the ones gone.
        let a = DesignWindow {
            id: "a".into(),
            handle: ("context", 7),
            size: crate::geometry::size(
                crate::geometry::Points(300.0),
                crate::geometry::Points(200.0),
            ),
            scale: 1.0,
        };
        report(std::slice::from_ref(&a));
        assert_eq!(
            next_line(),
            json!({ "surface": { "id": "a", "context": 7, "width": 300.0, "height": 200.0, "scale": 1.0 } })
        );
        report(std::slice::from_ref(&a));
        let b = DesignWindow {
            size: crate::geometry::size(
                crate::geometry::Points(320.0),
                crate::geometry::Points(200.0),
            ),
            ..a.clone()
        };
        report(std::slice::from_ref(&b));
        assert_eq!(next_line()["surface"]["width"], 320.0);
        // A change in backing scale triggers a fresh surface report.
        let c = DesignWindow { scale: 1.5, ..b };
        report(&[c]);
        assert_eq!(next_line()["surface"]["scale"], 1.5);
        report(&[]);
        assert_eq!(
            next_line(),
            json!({ "surface": { "id": "a", "gone": true } })
        );

        // What the app sends goes to the tool.
        Design::send(json!({ "called": { "id": "a" } })).unwrap();
        assert_eq!(next_line(), json!({ "called": { "id": "a" } }));
        assert!(Design::send(json!("text")).is_err());

        // The tool goes: the platform stops the app.
        drop(lines);
        drop(tool);
        closed.recv_timeout(Duration::from_secs(5)).unwrap();
        let _ = std::fs::remove_file(path);
    }

    /// The hello carries the run's token when the tool gave one, and is as
    /// it always was without one.
    #[test]
    fn hello_carries_the_token() {
        assert_eq!(hello(None), json!({ "hello": {} }));
        assert_eq!(
            hello(Some("a-token")),
            json!({ "hello": { "token": "a-token" } })
        );
    }
}

#[cfg(test)]
mod format_tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn surface_line_includes_extra_fields() {
        let window = DesignWindow {
            id: "a".into(),
            handle: ("hwnd", 0x1234),
            size: crate::geometry::size(
                crate::geometry::Points(393.0),
                crate::geometry::Points(852.0),
            ),
            scale: 1.5,
        };
        assert_eq!(
            surface_line(&window, &[], None, &[]),
            json!({ "surface": { "id": "a", "hwnd": 0x1234, "width": 393.0, "height": 852.0, "scale": 1.5 } })
        );
        assert_eq!(
            surface_line(&window, &[("surface", 0x99), ("pid", 4242)], None, &[]),
            json!({ "surface": { "id": "a", "hwnd": 0x1234, "width": 393.0, "height": 852.0, "scale": 1.5, "surface": 0x99, "pid": 4242 } })
        );
        assert_eq!(
            surface_line(
                &window,
                &[("surface", 0x99), ("pid", 4242)],
                Some(DesignViewport {
                    x: 100.0,
                    y: 200.0,
                    width: 250.0,
                    height: 150.0,
                    scale: 4.0,
                }),
                &[],
            ),
            json!({
                "surface": {
                    "id": "a",
                    "hwnd": 0x1234,
                    "width": 393.0,
                    "height": 852.0,
                    "scale": 1.5,
                    "surface": 0x99,
                    "pid": 4242,
                    "viewport": {
                        "x": 100.0,
                        "y": 200.0,
                        "width": 250.0,
                        "height": 150.0,
                        "scale": 4.0,
                    }
                }
            })
        );
        assert!(is_input(
            &json!({ "viewport": { "id": "mounted", "x": 0.0, "y": 0.0, "width": 100.0, "height": 100.0, "scale": 4.0 } })
        ));
    }

    #[test]
    fn surface_line_omits_non_positive_or_non_finite_scale() {
        let base = DesignWindow {
            id: "a".into(),
            handle: ("hwnd", 0x1234),
            size: crate::geometry::size(
                crate::geometry::Points(100.0),
                crate::geometry::Points(80.0),
            ),
            scale: 1.75,
        };
        assert_eq!(
            surface_line(&base, &[], None, &[])["surface"]["scale"],
            1.75
        );
        for invalid in [0.0, -1.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let w = DesignWindow {
                scale: invalid,
                ..base.clone()
            };
            assert!(
                surface_line(&w, &[], None, &[])["surface"]
                    .get("scale")
                    .is_none(),
                "invalid scale {invalid} must be omitted from surface JSON"
            );
        }
    }

    #[test]
    fn report_reemits_when_window_scale_changes() {
        let mut told = HashMap::new();
        let initial = DesignWindow {
            id: "mounted".into(),
            handle: ("hwnd", 0x1234),
            size: crate::geometry::size(
                crate::geometry::Points(320.0),
                crate::geometry::Points(200.0),
            ),
            scale: 1.0,
        };
        let first = collect_report_lines(&mut told, &[(&initial, &[], None, &[])]);
        assert_eq!(first.len(), 1);
        assert_eq!(first[0]["surface"]["scale"], 1.0);

        // Unchanged scale/geometry produces no duplicate report.
        assert!(collect_report_lines(&mut told, &[(&initial, &[], None, &[])]).is_empty());

        // Changing only `scale` triggers a fresh surface report with the new scale.
        let rescaled = DesignWindow {
            scale: 1.5,
            ..initial
        };
        let second = collect_report_lines(&mut told, &[(&rescaled, &[], None, &[])]);
        assert_eq!(second.len(), 1);
        assert_eq!(second[0]["surface"]["scale"], 1.5);
    }

    #[test]
    fn picture_batch_options_parsing_and_validation() {
        let abs = std::env::temp_dir().join("tile-0.raw");
        let abs_str = abs.to_string_lossy().into_owned();
        let parsed = PictureBatchOptions::from_json(&json!({
            "scale": 1.5,
            "tiles": [{
                "rect": { "x": 0, "y": 0, "width": 514, "height": 514 },
                "path": abs_str,
            }]
        }))
        .unwrap();
        assert_eq!(parsed.scale, 1.5);
        assert!(parsed.include_layers, "includeLayers defaults to true");
        assert_eq!(
            parsed.format,
            PictureFormat::Bgra,
            "format defaults to bgra"
        );
        assert_eq!(parsed.tiles.len(), 1);
        parsed.check().unwrap();

        let rgba_no_layers = PictureBatchOptions::from_json(&json!({
            "scale": 1.0,
            "includeLayers": false,
            "format": "rgba",
            "tiles": [{
                "rect": { "x": 10, "y": 20, "width": 40, "height": 30 },
                "path": abs_str,
            }]
        }))
        .unwrap();
        assert!(!rgba_no_layers.include_layers);
        assert_eq!(rgba_no_layers.format, PictureFormat::Rgba);
        rgba_no_layers.check().unwrap();

        // Invalid format rejected.
        assert!(
            PictureBatchOptions::from_json(&json!({
                "scale": 1.0,
                "format": "argb",
                "tiles": []
            }))
            .is_err()
        );
        // Relative path rejected on check().
        let rel = PictureBatchOptions::from_json(&json!({
            "scale": 1.0,
            "tiles": [{
                "rect": { "x": 0, "y": 0, "width": 10, "height": 10 },
                "path": "relative.raw"
            }]
        }))
        .unwrap();
        assert!(rel.check().is_err());
    }

    #[test]
    fn plan_chunks_merges_within_4096_and_splits_above() {
        let dir = std::env::temp_dir();
        let tile = |i: usize, x: f32, y: f32, w: f32, h: f32| PictureTileTarget {
            rect: crate::geometry::bounds(
                crate::geometry::point(Points(x), Points(y)),
                crate::geometry::size(Points(w), Points(h)),
            ),
            path: dir.join(format!("t-{i}.raw")),
        };
        // 2600x852 component tiled in 12 512px (+2px gutter) tiles at scale 1.0 -> 1 single chunk.
        let mut tiles = Vec::new();
        let xs = [
            (0.0, 514.0),
            (510.0, 516.0),
            (1022.0, 516.0),
            (1534.0, 516.0),
            (2046.0, 516.0),
            (2558.0, 42.0),
        ];
        let ys = [(0.0, 514.0), (510.0, 342.0)];
        for (ry, &(y, h)) in ys.iter().enumerate() {
            for (rx, &(x, w)) in xs.iter().enumerate() {
                tiles.push(tile(ry * xs.len() + rx, x, y, w, h));
            }
        }
        let chunks = plan_chunks(&tiles, 1.0, MAX_BATCH_CHUNK_PX);
        assert_eq!(chunks.len(), 1);
        assert_eq!(chunks[0].px_origin, (0, 0));
        assert_eq!(chunks[0].px_size, (2600, 852));
        assert_eq!(chunks[0].tiles.len(), 12);

        // At scale 2.0 -> 5200x1704 exceeds 4096 -> splits cleanly into 2 chunks, each <= 4096.
        let chunks_2x = plan_chunks(&tiles, 2.0, MAX_BATCH_CHUNK_PX);
        assert_eq!(chunks_2x.len(), 2);
        let mut seen = 0usize;
        for c in &chunks_2x {
            assert!(c.px_size.0 <= MAX_BATCH_CHUNK_PX);
            assert!(c.px_size.1 <= MAX_BATCH_CHUNK_PX);
            seen += c.tiles.len();
        }
        assert_eq!(seen, 12);
    }

    #[test]
    fn finish_picture_batch_slices_parallel_bgra_and_rgba() {
        let dir = std::env::temp_dir().join(format!("nsh-batch-slice-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        // 4x4 chunk in BGRA where each pixel is [x*10, y*20, 200, 255].
        let mut pixels = Vec::with_capacity(4 * 4 * 4);
        for y in 0..4u8 {
            for x in 0..4u8 {
                pixels.extend_from_slice(&[x * 10, y * 20, 200, 255]);
            }
        }
        let targets = vec![
            PictureTileTarget {
                rect: crate::geometry::bounds(
                    crate::geometry::point(Points(0.0), Points(0.0)),
                    crate::geometry::size(Points(2.0), Points(2.0)),
                ),
                path: dir.join("tl.raw"),
            },
            PictureTileTarget {
                rect: crate::geometry::bounds(
                    crate::geometry::point(Points(2.0), Points(2.0)),
                    crate::geometry::size(Points(2.0), Points(2.0)),
                ),
                path: dir.join("br.raw"),
            },
        ];

        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();

        // Native BGRA (no swizzle).
        let chunks = plan_chunks(&targets, 1.0, MAX_BATCH_CHUNK_PX);
        assert_eq!(chunks.len(), 1);
        let (reply, answer) = Reply::pair();
        finish_picture_batch(
            vec![(chunks[0].clone(), pixels.clone())],
            targets.len(),
            PictureFormat::Bgra,
            PictureFormat::Bgra,
            reply,
        );
        let drawn = rt.block_on(answer).unwrap().unwrap();
        assert_eq!(drawn.len(), 2);
        assert_eq!((drawn[0].width, drawn[0].height), (2, 2));
        let br_bgra = std::fs::read(&targets[1].path).unwrap();
        // Top-left pixel of BR tile is chunk (2, 2) -> [20, 40, 200, 255] in BGRA.
        assert_eq!(&br_bgra[0..4], &[20, 40, 200, 255]);

        // Swizzled RGBA.
        let (reply, answer) = Reply::pair();
        finish_picture_batch(
            vec![(chunks[0].clone(), pixels)],
            targets.len(),
            PictureFormat::Bgra,
            PictureFormat::Rgba,
            reply,
        );
        let _ = rt.block_on(answer).unwrap().unwrap();
        let br_rgba = std::fs::read(&targets[1].path).unwrap();
        assert_eq!(&br_rgba[0..4], &[200, 40, 20, 255]);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn coalesce_inbox_drops_stale_resize_mounted_backlog() {
        let mut queue = VecDeque::new();
        for width in 700..850 {
            coalesce_inbox(
                &mut queue,
                serde_json::json!({
                    "resizeMounted": { "id": "item-1", "width": width, "height": 560 }
                }),
            );
        }
        assert_eq!(queue.len(), 1);
        assert_eq!(queue[0]["resizeMounted"]["width"], 849);

        // Another item's resize does not clobber item-1's latest resize.
        coalesce_inbox(
            &mut queue,
            serde_json::json!({
                "resizeMounted": { "id": "item-2", "width": 300, "height": 200 }
            }),
        );
        assert_eq!(queue.len(), 2);

        // A post-drop `pictureBatch` for item-1 evicts its superseded `resizeMounted`.
        coalesce_inbox(
            &mut queue,
            serde_json::json!({
                "pictureBatch": { "request": "b1", "spec": { "id": "item-1" } }
            }),
        );
        assert_eq!(queue.len(), 2);
        assert_eq!(queue[0]["resizeMounted"]["id"], "item-2");
        assert!(queue[1].get("pictureBatch").is_some());

        // `unmount` / `reset` evicts all remaining queued `resizeMounted`.
        coalesce_inbox(&mut queue, serde_json::json!({ "unmount": {} }));
        assert_eq!(queue.len(), 2);
        assert!(queue[0].get("pictureBatch").is_some());
        assert!(queue[1].get("unmount").is_some());
    }

    #[cfg(feature = "inspect")]
    #[test]
    fn style_patch_and_live_override_json_parsing() {
        let patch = layers::style_patch_from_json(&json!({
            "opacity": 0.65,
            "width": 180,
            "height": "48px",
            "transform": "rotate(12deg)",
            "boxShadow": [{ "x": 0, "y": 4, "blur": 12, "color": "#000000" }],
            "backgroundImage": "linear-gradient(90deg, #ff0000, #0000ff)",
        }));
        let mut style = crate::Style::default();
        patch.apply(&mut style);
        assert!((style.view.opacity - 0.65).abs() < 1e-4);
        assert!(!style.view.transform.ops().is_empty());
        let effects = style
            .view
            .effects
            .as_ref()
            .expect("shadow & gradient effects");
        assert!(!effects.box_shadows.is_empty());
        assert!(!effects.background_images.is_empty());

        let parsed = layers::parse_live_override(&json!({
            "class": "w-[200px] p-4",
            "replaceClass": true,
            "style": { "opacity": 0.5 },
            "text": "Hello Live",
            "props": { "variant": "primary", "gap": 16 },
            "states": ["hover", "disabled"],
        }));
        assert_eq!(parsed.class, "w-[200px] p-4");
        assert!(parsed.replace_class);
        assert_eq!(parsed.text.as_deref(), Some("Hello Live"));
        assert_eq!(
            parsed.states,
            crate::tailwind::state::HOVERED | crate::tailwind::state::DISABLED
        );
        assert_eq!(
            parsed.props.as_ref().and_then(|m| m.get("variant")),
            Some(&json!("primary"))
        );
        let mut s2 = crate::Style::default();
        parsed.style.apply(&mut s2);
        assert!((s2.view.opacity - 0.5).abs() < 1e-4);
    }

    #[cfg(feature = "inspect")]
    #[test]
    fn override_js_props_hook_dispatches_and_tracks_live_state() {
        use std::sync::{Arc, Mutex};

        // Ensure clean slate.
        set_js_prop_override_hook(None);
        layers::set_overrides(&json!({}));

        // Without a registered hook, returns false cleanly.
        let mut props = serde_json::Map::new();
        props.insert("title".into(), json!("Porto"));
        assert!(!override_js_props("src/Sidebar.tsx:42:6", Some(&props)));
        assert!(!layers::only_live_mounted_overrides());

        // Register a hook and verify synchronous dispatch + clear.
        type Call = (String, Option<serde_json::Map<String, JsonValue>>);
        let calls: Arc<Mutex<Vec<Call>>> = Arc::new(Mutex::new(Vec::new()));
        let recorded = calls.clone();
        set_js_prop_override_hook(Some(Box::new(move |stamp, map| {
            recorded
                .lock()
                .unwrap()
                .push((stamp.to_owned(), map.cloned()));
            true
        })));

        assert!(override_js_props("src/Sidebar.tsx:42:6", Some(&props)));
        assert!(
            layers::only_live_mounted_overrides(),
            "live JS prop override activates fast-settle flag"
        );

        // If batch `setOverrides` is non-empty, `only_live_mounted_overrides` is false.
        layers::set_overrides(&json!({ "src/App.tsx:1:1": { "class": "p-2" } }));
        assert!(!layers::only_live_mounted_overrides());
        layers::set_overrides(&json!({}));
        assert!(layers::only_live_mounted_overrides());

        // Clearing the stamp clears the live-override flag.
        assert!(override_js_props("src/Sidebar.tsx:42:6", None));
        assert!(!layers::only_live_mounted_overrides());

        let log = calls.lock().unwrap();
        assert_eq!(log.len(), 2);
        assert_eq!(log[0].0, "src/Sidebar.tsx:42:6");
        assert_eq!(
            log[0].1.as_ref().and_then(|m| m.get("title")),
            Some(&json!("Porto"))
        );
        assert_eq!(log[1], ("src/Sidebar.tsx:42:6".to_owned(), None));

        // Clean up thread-local hook.
        set_js_prop_override_hook(None);
    }

    #[test]
    fn live_message_is_recognized_as_input() {
        assert_eq!(
            INPUT,
            ["pointer", "wheel", "key", "resize", "viewport", "live"]
        );
        assert!(is_input(
            &json!({ "live": { "id": "mounted", "active": true } })
        ));
        assert!(is_input(
            &json!({ "live": { "id": "mounted", "active": false } })
        ));
        assert!(!is_input(&json!({ "mount": { "id": "item-1" } })));
    }

    #[test]
    fn connect_timeout_parses_and_clamps_values() {
        assert_eq!(
            parse_connect_timeout_ms(None),
            Duration::from_millis(30_000)
        );
        assert_eq!(
            parse_connect_timeout_ms(Some("")),
            Duration::from_millis(30_000)
        );
        assert_eq!(
            parse_connect_timeout_ms(Some("invalid")),
            Duration::from_millis(30_000)
        );
        assert_eq!(
            parse_connect_timeout_ms(Some("0")),
            Duration::from_millis(200)
        );
        assert_eq!(
            parse_connect_timeout_ms(Some("50")),
            Duration::from_millis(200)
        );
        assert_eq!(
            parse_connect_timeout_ms(Some("250")),
            Duration::from_millis(250)
        );
    }

    #[test]
    fn connect_times_out_and_invokes_closed_hook_against_dead_tcp_port() {
        struct EnvGuard(Option<String>);
        impl Drop for EnvGuard {
            fn drop(&mut self) {
                // SAFETY: restores test-local timeout override on teardown.
                unsafe {
                    match &self.0 {
                        Some(prev) => std::env::set_var(CONNECT_TIMEOUT, prev),
                        None => std::env::remove_var(CONNECT_TIMEOUT),
                    }
                }
            }
        }

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let dead_port = listener.local_addr().unwrap().port();
        drop(listener);

        let _guard = EnvGuard(std::env::var(CONNECT_TIMEOUT).ok());
        // SAFETY: isolated timeout env var read synchronously below.
        unsafe { std::env::set_var(CONNECT_TIMEOUT, "250") };
        assert_eq!(connect_timeout(), Duration::from_millis(250));

        let (closed_tx, closed_rx) = std::sync::mpsc::channel();
        let endpoint = format!("tcp:127.0.0.1:{dead_port}");
        let hooks = DesignHooks {
            input: Box::new(|_| {}),
            closed: Box::new(move || {
                let _ = closed_tx.send(());
            }),
        };
        let started = Instant::now();
        #[cfg(not(unix))]
        let spawned = connect(endpoint, hooks);
        #[cfg(unix)]
        let spawned = spawn_connection(endpoint, connect_timeout(), hooks);
        assert!(spawned);
        closed_rx
            .recv_timeout(Duration::from_secs(3))
            .expect("closed hook must fire after NSH_DESIGN_CONNECT_TIMEOUT_MS elapses");
        assert!(
            started.elapsed() >= Duration::from_millis(180),
            "closed hook fired too early: {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn surface_report_tracks_design_popups_open_update_and_close() {
        let mut told: HashMap<String, ToldEntry> = HashMap::new();
        let window = DesignWindow {
            id: MOUNT_WINDOW.into(),
            handle: ("hwnd", 101),
            size: crate::geometry::size(Points(89.0), Points(32.0)),
            scale: 1.0,
        };
        let extra = [("surface", 555u64), ("pid", 42u64)];

        // Initial report with no popups omits `"popups"`.
        let lines = collect_report_lines(&mut told, &[(&window, &extra, None, &[])]);
        assert_eq!(lines.len(), 1);
        assert!(lines[0]["surface"].get("popups").is_none());

        // Identical report emits nothing.
        assert!(collect_report_lines(&mut told, &[(&window, &extra, None, &[])]).is_empty());

        // Opening a popup emits `"popups"` with exact camelCase keys.
        let popup = DesignPopup {
            surface: 999,
            x: -12.0,
            y: 24.0,
            width: 144.0,
            height: 164.0,
            scale: 1.5,
            hit_x: 0.0,
            hit_y: 36.0,
            hit_width: 120.0,
            hit_height: 140.0,
        };
        let lines = collect_report_lines(
            &mut told,
            &[(&window, &extra, None, std::slice::from_ref(&popup))],
        );
        assert_eq!(lines.len(), 1);
        let popups = lines[0]["surface"]["popups"]
            .as_array()
            .expect("popups array");
        assert_eq!(popups.len(), 1);
        assert_eq!(popups[0]["surface"], 999);
        assert_eq!(popups[0]["x"], -12.0);
        assert_eq!(popups[0]["y"], 24.0);
        assert_eq!(popups[0]["width"], 144.0);
        assert_eq!(popups[0]["height"], 164.0);
        assert_eq!(popups[0]["scale"], 1.5);
        assert_eq!(popups[0]["hitX"], 0.0);
        assert_eq!(popups[0]["hitY"], 36.0);
        assert_eq!(popups[0]["hitWidth"], 120.0);
        assert_eq!(popups[0]["hitHeight"], 140.0);

        // Identical popup emits nothing.
        assert!(
            collect_report_lines(
                &mut told,
                &[(&window, &extra, None, std::slice::from_ref(&popup))]
            )
            .is_empty()
        );

        // Changing hit rect emits a fresh surface line.
        let mut resized = popup.clone();
        resized.hit_height = 180.0;
        let lines = collect_report_lines(&mut told, &[(&window, &extra, None, &[resized])]);
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0]["surface"]["popups"][0]["hitHeight"], 180.0);

        // Closing popup back to empty emits a fresh surface line omitting `"popups"`.
        let lines = collect_report_lines(&mut told, &[(&window, &extra, None, &[])]);
        assert_eq!(lines.len(), 1);
        assert!(lines[0]["surface"].get("popups").is_none());
    }

    #[test]
    fn settling_waits_for_pending_images_and_uses_extended_limit() {
        let t0 = Instant::now();
        let mut s = Settling::new(t0, 1);

        // Pending images keep settling open well past SETTLE_QUIET and SETTLE_LIMIT.
        assert_eq!(
            s.step_with_images(t0 + Duration::from_millis(60), 1, false, true),
            None
        );
        assert_eq!(
            s.step_with_images(t0 + Duration::from_millis(1200), 1, false, true),
            None
        );

        // Once images finish at t = 1500ms, the extended limit stays in effect
        // so the trailing SETTLE_QUIET window does not falsely time out at 1000ms.
        assert_eq!(
            s.step_with_images(t0 + Duration::from_millis(1500), 1, false, false),
            None
        );
        assert_eq!(
            s.step_with_images(t0 + Duration::from_millis(1549), 1, false, false),
            None
        );
        assert_eq!(
            s.step_with_images(t0 + Duration::from_millis(1550), 1, false, false),
            Some(Settled { timed_out: false })
        );
    }

    #[test]
    fn settling_times_out_at_image_limit_when_images_never_finish() {
        let t0 = Instant::now();
        let mut s = Settling::new(t0, 1);
        assert_eq!(
            s.step_with_images(
                t0 + SETTLE_IMAGE_LIMIT - Duration::from_millis(1),
                1,
                false,
                true
            ),
            None
        );
        assert_eq!(
            s.step_with_images(t0 + SETTLE_IMAGE_LIMIT, 1, false, true),
            Some(Settled { timed_out: true })
        );
    }

    #[test]
    fn settling_without_pending_images_keeps_standard_limit() {
        let t0 = Instant::now();
        let mut s = Settling::new(t0, 1);
        assert_eq!(
            s.step_with_images(t0 + SETTLE_LIMIT - Duration::from_millis(1), 1, true, false),
            None
        );
        assert_eq!(
            s.step_with_images(t0 + SETTLE_LIMIT, 1, true, false),
            Some(Settled { timed_out: true })
        );
    }

    #[test]
    fn window_settle_tracker_settles_window_a_under_100ms_while_window_b_animates_every_280ms() {
        const WIN_A: crate::NodeId = 100;
        const WIN_B: crate::NodeId = 200;

        let mut tracker = WindowSettleTracker::new();
        tracker.record_batch([WIN_A], false);
        tracker.record_batch([WIN_B], false);

        let t0 = Instant::now();
        let mut settle_a = Settling::new(t0, tracker.applied(WIN_A));
        let mut settle_b = Settling::new(t0, tracker.applied(WIN_B));
        let mut a_settled_at: Option<Duration> = None;
        let mut b_result: Option<(Duration, Settled)> = None;

        // Simulate 1.2s at SETTLE_POLL (5ms) steps where window B mutates every
        // 280ms and runs a 200ms finite transition after each mutation, while
        // window A stays quiet.
        for step in 1..=240u64 {
            let elapsed = Duration::from_millis(step * 5);
            let now = t0 + elapsed;
            let phase = (step * 5) % 280;
            if phase == 0 {
                tracker.record_batch([WIN_B], false);
            }
            let b_animating = phase < 200;

            if a_settled_at.is_none()
                && let Some(res) = settle_a.step_with_images(
                    now,
                    tracker.applied(WIN_A),
                    false,
                    tracker.has_pending_images_for(WIN_A, |_| None),
                )
            {
                assert!(
                    !res.timed_out,
                    "window A must settle cleanly without timeout"
                );
                a_settled_at = Some(elapsed);
            }

            if b_result.is_none()
                && let Some(res) = settle_b.step_with_images(
                    now,
                    tracker.applied(WIN_B),
                    b_animating,
                    tracker.has_pending_images_for(WIN_B, |_| None),
                )
            {
                b_result = Some((elapsed, res));
            }
        }

        let settled_ms = a_settled_at
            .expect("window A must settle while window B animates continuously")
            .as_millis();
        assert!(
            settled_ms < 100,
            "window A must settle in < 100 ms, took {settled_ms} ms"
        );
        // Window B's 280ms period with 200ms transitions only leaves 80ms quiet
        // between mutations; wait — verify window B saw its own batches advance.
        assert!(tracker.applied(WIN_B) > tracker.applied(WIN_A));
        let _ = b_result;
    }

    #[test]
    fn window_settle_tracker_waits_for_target_window_images_and_ignores_sibling_images() {
        const WIN_A: crate::NodeId = 100;
        const WIN_B: crate::NodeId = 200;
        const IMG_A: crate::NodeId = 101;
        const IMG_B: crate::NodeId = 201;

        let window_of = |view_id: crate::NodeId| match view_id {
            IMG_A => Some(WIN_A),
            IMG_B => Some(WIN_B),
            _ => None,
        };

        let mut tracker = WindowSettleTracker::new();
        tracker.begin_pending_image(IMG_B);

        // Window B has a pending image; Window A has none and must settle in < 100ms.
        let t0 = Instant::now();
        let mut settle_a_no_img = Settling::new(t0, tracker.applied(WIN_A));
        assert_eq!(
            settle_a_no_img.step_with_images(
                t0 + SETTLE_QUIET,
                tracker.applied(WIN_A),
                false,
                tracker.has_pending_images_for(WIN_A, window_of),
            ),
            Some(Settled { timed_out: false })
        );

        // Now Window A also has a pending image: it must wait past SETTLE_LIMIT
        // up to SETTLE_IMAGE_LIMIT, then settle once IMG_A finishes even while
        // Window B mutates continuously and still holds IMG_B.
        tracker.begin_pending_image(IMG_A);
        let mut settle_a = Settling::new(t0, tracker.applied(WIN_A));
        assert_eq!(
            settle_a.step_with_images(
                t0 + Duration::from_millis(1200),
                tracker.applied(WIN_A),
                false,
                tracker.has_pending_images_for(WIN_A, window_of),
            ),
            None
        );

        // Sibling Window B mutates while Window A's image finishes at 1500ms.
        tracker.record_batch([WIN_B], false);
        tracker.end_pending_image(IMG_A);
        assert!(tracker.has_any_pending_images(), "IMG_B is still pending");
        assert!(!tracker.has_pending_images_for(WIN_A, window_of));

        assert_eq!(
            settle_a.step_with_images(
                t0 + Duration::from_millis(1500),
                tracker.applied(WIN_A),
                false,
                tracker.has_pending_images_for(WIN_A, window_of),
            ),
            None
        );
        assert_eq!(
            settle_a.step_with_images(
                t0 + Duration::from_millis(1500) + SETTLE_QUIET,
                tracker.applied(WIN_A),
                false,
                tracker.has_pending_images_for(WIN_A, window_of),
            ),
            Some(Settled { timed_out: false })
        );
    }

    #[test]
    fn window_settle_tracker_global_batch_affects_all_windows_while_local_stays_scoped() {
        const WIN_A: crate::NodeId = 100;
        const WIN_B: crate::NodeId = 200;

        let mut tracker = WindowSettleTracker::new();
        let a0 = tracker.applied(WIN_A);
        let b0 = tracker.applied(WIN_B);

        // Duplicate entries in the same batch increment the target window once.
        tracker.record_batch([WIN_B, WIN_B, WIN_B], false);
        assert_eq!(tracker.applied(WIN_A), a0);
        assert_eq!(tracker.applied(WIN_B), b0 + 1);

        // Global batch (Appearance / LayoutDirection) increments every window.
        let (_, global) = batch_item_targets(&crate::MountItem::LayoutDirection { rtl: true });
        assert!(global);
        tracker.record_batch([], global);
        assert_eq!(tracker.applied(WIN_A), a0 + 1);
        assert_eq!(tracker.applied(WIN_B), b0 + 2);
    }

    #[test]
    fn typed_foreign_surface_role_frame_ready_and_dev_id_protocol() {
        assert_eq!(ForeignSurfaceRole::Offscreen.as_str(), "offscreen");
        assert_eq!(
            ForeignSurfaceRole::InteractiveLive.as_str(),
            "interactiveLive"
        );
        assert_eq!(
            ForeignSurfaceRole::parse("offscreen"),
            Some(ForeignSurfaceRole::Offscreen)
        );
        assert_eq!(
            ForeignSurfaceRole::parse("interactiveLive"),
            Some(ForeignSurfaceRole::InteractiveLive)
        );
        assert_eq!(ForeignSurfaceRole::parse("unknown"), None);

        let role_msg = surface_role_line("mounted", ForeignSurfaceRole::InteractiveLive);
        assert_eq!(
            parse_surface_role_message(&role_msg),
            Some(("mounted".to_owned(), ForeignSurfaceRole::InteractiveLive))
        );

        let ready = ForeignSurfaceFrameReady::new(
            "mounted",
            ForeignSurfaceRole::InteractiveLive,
            42,
            crate::geometry::size_pt(800.0, 600.0),
            2.0,
        );
        let ready_json = frame_ready_line(&ready);
        assert_eq!(ready_json["frameReady"]["id"], "mounted");
        assert_eq!(ready_json["frameReady"]["role"], "interactiveLive");
        assert_eq!(ready_json["frameReady"]["frameSeq"], 42);

        let win = DesignWindow {
            id: "mounted".into(),
            handle: ("context", 77),
            size: crate::geometry::size_pt(800.0, 600.0),
            scale: 2.0,
        };
        let reported = ReportedForeignSurface {
            window: &win,
            role: ForeignSurfaceRole::Offscreen,
            frame_seq: 7,
            extra: &[],
            viewport: None,
            popups: &[],
        };
        let line = foreign_surface_line(&reported);
        assert_eq!(line["surface"]["role"], "offscreen");
        assert_eq!(line["surface"]["frameSeq"], 7);
        assert_eq!(line["surface"]["context"], 77);

        #[cfg(feature = "inspect")]
        {
            let src = crate::inspect::DevSource {
                module: "src/List.tsx".into(),
                anchor: "List".into(),
                line: 14,
                column: 6,
                instance_key: Some("row-3".into()),
            };
            assert_eq!(src.stamp_key(), "src/List.tsx:14:6");
            assert_eq!(src.instance_id(), "src/List.tsx:14:6@row-3");
        }
    }

    #[test]
    fn parse_viewport_request_handles_clear_scale_only_and_cropped() {
        // Clear payload (omitted scale) resets to FullDefault (`None`).
        assert_eq!(
            parse_viewport_request(&serde_json::json!({ "id": "mounted" })),
            None
        );
        assert_eq!(
            parse_viewport_request(&serde_json::json!({ "id": "mounted", "scale": 0.0 })),
            None
        );
        assert_eq!(
            parse_viewport_request(&serde_json::json!({ "id": "mounted", "scale": -2.0 })),
            None
        );

        // Uncropped ScaleOnly with explicit maxPixels.
        assert_eq!(
            parse_viewport_request(&serde_json::json!({
                "id": "mounted",
                "scale": 4.0,
                "maxPixels": 2048.0,
            })),
            Some(DesignViewportRequest::ScaleOnly {
                scale: 4.0,
                max_pixels: 2048.0,
            })
        );

        // Uncropped ScaleOnly with omitted or null maxPixels defaults to 4096.0.
        assert_eq!(
            parse_viewport_request(&serde_json::json!({
                "id": "mounted",
                "scale": 3.0,
            })),
            Some(DesignViewportRequest::ScaleOnly {
                scale: 3.0,
                max_pixels: DEFAULT_VIEWPORT_MAX_PIXELS,
            })
        );
        assert_eq!(
            parse_viewport_request(&serde_json::json!({
                "id": "mounted",
                "scale": 20.0,
                "maxPixels": null,
            })),
            Some(DesignViewportRequest::ScaleOnly {
                scale: 16.0,
                max_pixels: DEFAULT_VIEWPORT_MAX_PIXELS,
            })
        );
        // Invalid maxPixels rejects rather than silently defaulting.
        assert_eq!(
            parse_viewport_request(&serde_json::json!({
                "id": "mounted",
                "scale": 4.0,
                "maxPixels": 0.0,
            })),
            None
        );

        // Cropped payload with explicit origin and default origin.
        assert_eq!(
            parse_viewport_request(&serde_json::json!({
                "id": "mounted",
                "x": 12.0,
                "y": 24.0,
                "width": 200.0,
                "height": 80.0,
                "scale": 4.0,
            })),
            Some(DesignViewportRequest::Cropped(DesignViewport {
                x: 12.0,
                y: 24.0,
                width: 200.0,
                height: 80.0,
                scale: 4.0,
            }))
        );
        assert_eq!(
            parse_viewport_request(&serde_json::json!({
                "id": "mounted",
                "width": 100.0,
                "height": 50.0,
                "scale": 2.0,
            })),
            Some(DesignViewportRequest::Cropped(DesignViewport {
                x: 0.0,
                y: 0.0,
                width: 100.0,
                height: 50.0,
                scale: 2.0,
            }))
        );
        // Malformed cropped payload (e.g. non-positive width) must NOT fall back to ScaleOnly.
        assert_eq!(
            parse_viewport_request(&serde_json::json!({
                "id": "mounted",
                "width": 0.0,
                "height": 50.0,
                "scale": 2.0,
            })),
            None
        );
        assert_eq!(
            parse_viewport_request(&serde_json::json!({
                "id": "mounted",
                "width": 100.0,
                "scale": 2.0,
            })),
            None
        );
    }

    #[test]
    fn scale_only_clamps_against_max_pixels_and_avoids_swap_chain_retirement_on_resize() {
        // Below max_pixels cap: logical 200x100 at display_scale 1.5 with requested 4.0.
        let t1 = resolve_design_viewport_target(
            Some(DesignViewportRequest::ScaleOnly {
                scale: 4.0,
                max_pixels: 4096.0,
            }),
            (300, 150),
            1.5,
        );
        assert_eq!(t1.size, (800, 400));
        assert_eq!(t1.scale, 4.0);
        assert_eq!(t1.origin, (0.0, 0.0));
        assert_eq!(t1.wanted_viewport, None);

        // Logical size grows during drag from 200x100 -> 400x200 (still under 4096px cap):
        // effective scale stays 4.0 -> zero swap-chain retirement!
        let t2 = resolve_design_viewport_target(
            Some(DesignViewportRequest::ScaleOnly {
                scale: 4.0,
                max_pixels: 4096.0,
            }),
            (600, 300),
            1.5,
        );
        assert_eq!(t2.size, (1600, 800));
        assert_eq!(t2.scale, 4.0);
        assert_eq!(t2.origin, (0.0, 0.0));
        assert_eq!(t2.wanted_viewport, None);
        assert!(
            !should_retire_design_swap_chain(
                t1.wanted_viewport,
                t1.scale,
                t2.wanted_viewport,
                t2.scale
            ),
            "ordinary logical size growth at constant eff_scale must reuse swap chain in place"
        );

        // Growing past max_pixels cap (logical 1600x800, max_pixels 4096 -> eff_scale = 2.56):
        // target longest edge clamps to 4096 and eff_scale change triggers swap-chain retirement.
        let t3 = resolve_design_viewport_target(
            Some(DesignViewportRequest::ScaleOnly {
                scale: 4.0,
                max_pixels: 4096.0,
            }),
            (2400, 1200),
            1.5,
        );
        assert_eq!(t3.size, (4096, 2048));
        assert!((t3.scale - 2.56).abs() < 1e-4);
        assert_eq!(t3.origin, (0.0, 0.0));
        assert_eq!(t3.wanted_viewport, None);
        assert!(
            should_retire_design_swap_chain(
                t2.wanted_viewport,
                t2.scale,
                t3.wanted_viewport,
                t3.scale
            ),
            "eff_scale change under max_pixels clamping must retire swap chain"
        );

        // Never drops below display backing scale even when logical * display_scale > max_pixels.
        let t_floor = resolve_design_viewport_target(
            Some(DesignViewportRequest::ScaleOnly {
                scale: 4.0,
                max_pixels: 1024.0,
            }),
            (2000, 1000),
            2.0,
        );
        assert_eq!(t_floor.scale, 2.0);
        assert_eq!(t_floor.size, (2000, 1000));
        assert_eq!(t_floor.wanted_viewport, None);

        // Zero-sized window guards cleanly without NaN or panic.
        let t_zero = resolve_design_viewport_target(
            Some(DesignViewportRequest::ScaleOnly {
                scale: 4.0,
                max_pixels: 4096.0,
            }),
            (0, 0),
            1.5,
        );
        assert_eq!(t_zero.size, (0, 0));
        assert_eq!(t_zero.scale, 1.5);
        assert_eq!(t_zero.wanted_viewport, None);

        // Mode transitions: FullDefault -> ScaleOnly, ScaleOnly <-> Cropped at same scale,
        // and first-frame (presented_scale == 0.0) behavior.
        assert!(!should_retire_design_swap_chain(None, 0.0, None, 4.0));
        assert!(should_retire_design_swap_chain(None, 1.5, None, 4.0));
        let cropped = Some(DesignViewport {
            x: 10.0,
            y: 20.0,
            width: 100.0,
            height: 80.0,
            scale: 4.0,
        });
        assert!(
            should_retire_design_swap_chain(None, 4.0, cropped, 4.0),
            "switching from uncropped ScaleOnly to Cropped at same scale must retire"
        );
        assert!(
            should_retire_design_swap_chain(cropped, 4.0, None, 4.0),
            "switching from Cropped to uncropped ScaleOnly at same scale must retire"
        );
        assert!(
            !should_retire_design_swap_chain(cropped, 4.0, cropped, 4.0),
            "repainting the same Cropped slice must not retire"
        );
    }
}

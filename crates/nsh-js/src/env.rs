//! The surface's environment: one signal per part
//! (window, safe area, keyboard, color scheme, font scale, screen reader,
//! reduced motion, pixel ratio, locale, locale settings, lifecycle, the
//! wake count, the network, the
//! desktop window's state and the displays)
//! written when the platform reports a
//! change, read through read-only accessors; `nsh/device` (`platform`) and
//! `nsh/accessibility`; the layout direction, which follows the user's
//! language; the insets
//! context screens and modals provide (`safeAreaInsets`); the design
//! tokens the app is drawn with (`token()` of `nsh`).

use std::{
    cell::{Cell, RefCell},
    ffi::{CStr, c_int},
    ptr,
    sync::Arc,
};

use nsh_core::{
    desktop::Display,
    element::{ResolvedTokens, ScopeModifiers, Token, Tokens},
    platform::{Appearance, ColorScheme, Environment, Idiom, Os},
};
use rquickjs::qjs;
use rustc_hash::FxHashMap;

use crate::{
    modules::{Export, Item, Ts},
    reactive::{self, arg},
};

type JsValue = qjs::JSValue;
type JsContext = qjs::JSContext;

const UNDEFINED: JsValue = qjs::JS_UNDEFINED;

/// The parts of the environment, each a signal.
#[derive(Clone, Copy)]
enum Part {
    Window,
    SafeArea,
    Keyboard,
    ColorScheme,
    AccentColor,
    FontScale,
    ScreenReader,
    ReduceMotion,
    HighContrast,
    BoldText,
    InvertColors,
    SystemGestureInsets,
    PixelRatio,
    TitleBar,
    Locale,
    Lifecycle,
    LocaleSettings,
    WindowState,
    Displays,
    Fps,
    PerfStats,
    Shaders,
    WakeCount,
    Network,
    HorizontalSizeClass,
    VerticalSizeClass,
    ReservedRegions,
    InputModality,
}

const PARTS: usize = 28;

/// The environment's part of a context's state.
pub(crate) struct Env {
    /// What the platform reported last (`None`: nothing yet).
    current: RefCell<Option<Environment>>,
    /// One signal per part (owned).
    signals: [Cell<JsValue>; PARTS],
    /// Read-only accessors of the signals (owned memos).
    accessors: [Cell<JsValue>; PARTS],
    /// What names a `ThemeScope`'s appearance in the context of what it
    /// renders ([`provide_scope`]): an object of its own, made with the
    /// first scope.
    scope_key: Cell<JsValue>,
    /// What names a `ThemeScope`'s design tokens in the context of what it
    /// renders ([`provide_scope_tokens`]), as [`Env::scope_key`] names its
    /// appearance.
    scope_tokens_key: Cell<JsValue>,
    /// What names a `ThemeScope`'s merged DTCG modifiers in the context of what
    /// it renders ([`provide_scope_modifiers`]).
    scope_modifiers_key: Cell<JsValue>,
    /// The tokens each live `ThemeScope` draws with, by its slot
    /// ([`new_scope_slot`]); `None`: a free slot, or not made yet.
    scope_tokens: RefCell<Vec<Option<Arc<Tokens>>>>,
    /// The merged effective modifiers each live `ThemeScope` provides, by its
    /// slot (`(version, modifiers)`).
    scope_modifiers: RefCell<Vec<Option<(u32, ScopeModifiers)>>>,
    /// Set on every change of the surface's tokens, for the scopes: a
    /// scope's tokens are made over all of them, whichever `token()` reads
    /// by name. Made with the first scope.
    scopes_signal: Cell<JsValue>,
    /// The slots of scopes that are gone, to use again.
    scope_free: RefCell<Vec<usize>>,
    /// Counts the times a scope's tokens were made: its memo's value is new
    /// each time, so what read `token()` in it runs again.
    scope_versions: Cell<u32>,
    /// Counts the times a scope's effective modifiers changed.
    scope_modifiers_versions: Cell<u32>,
    /// Surface-level active theme modifiers ([`set_modifiers`]).
    surface_modifiers: RefCell<ScopeModifiers>,
    /// Reactive signal bumped when [`Env::surface_modifiers`] changes.
    surface_modifiers_signal: Cell<JsValue>,
    surface_modifiers_version: Cell<u32>,
    /// Per-modifier signals for granular `themeModifier(name)` tracking at the
    /// surface level.
    modifier_signals: RefCell<FxHashMap<Box<str>, JsValue>>,
    /// The app's appearance (`nsh.json`, `setColorScheme`, Rust's
    /// `set_color_scheme`).
    appearance: Cell<Appearance>,
    /// An appearance Rust set inside the synchronous call from JS running
    /// now (`set_color_scheme`, whose op went with the call's turn), shown
    /// when the call returns ([`show_appearance_set_in_call`]).
    appearance_in_call: Cell<Option<Appearance>>,
    /// The insets context (owned): screens and modals provide theirs.
    insets: Cell<JsValue>,
    /// The design tokens the app is drawn with, as the core resolved them
    /// ([`set_tokens`]).
    tokens: RefCell<Arc<Tokens>>,
    /// A signal of their version (owned), which every `token()` reads:
    /// set when most of the tokens read changed (a new theme).
    tokens_signal: Cell<JsValue>,
    /// A signal of the tokens' shape (owned): set when their names, their
    /// kinds or the modifiers' contexts change, which `tokens.names`,
    /// `entries`, `kind` and `modifier()` read.
    shape_signal: Cell<JsValue>,
    /// A signal (owned) that what reads a name past [`TOKEN_SIGNALS`] reads
    /// in place of a signal of its own (a name no theme has, of the many an
    /// app made up): set on every change of the tokens.
    overflow_signal: Cell<JsValue>,
    /// Whether a name was read past [`TOKEN_SIGNALS`] ([`Env::overflow_signal`]).
    overflowed: Cell<bool>,
    tokens_version: Cell<u32>,
    /// A signal per token `token()` read (owned), set when that token's
    /// value changes and few do: what read a token follows that token,
    /// and a change of another one runs nothing of it.
    token_signals: RefCell<FxHashMap<Box<str>, JsValue>>,
    /// The displays the platform reported last.
    displays: RefCell<Vec<Display>>,
    /// What `appInfo()` reports: the build's ([`set_app_info`]).
    app: RefCell<AppInfo>,
    /// The header of the verified package the bundle came from
    /// ([`set_package_app_info`]): its known fields win over the build's.
    package: RefCell<Option<nsh_core::platform::AppInfo>>,
    /// The release the bundle was built for ([`set_target`]); `None`: a
    /// bundle that names none, the first compatible release's.
    target: Cell<Option<Release>>,
}

/// A release of NSH: what a bundle is built for (`target`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Release(pub u32, pub u32, pub u32);

impl Release {
    /// The first compatible release: what a bundle that names no target
    /// is built for (docs/dev/compatibility.md).
    pub const FIRST_COMPATIBLE: Release = Release(0, 9, 0);

    /// `major.minor.patch`, a pre-release or build suffix left out.
    pub fn parse(text: &str) -> Option<Release> {
        let core = text.trim().split(['-', '+']).next()?;
        let mut parts = core.split('.').map(|p| p.parse::<u32>().ok());
        let release = Release(parts.next()??, parts.next()??, parts.next()??);
        parts.next().is_none().then_some(release)
    }
}

/// The release the VM's bundle was built for.
pub(crate) fn target(cx: *mut JsContext) -> Release {
    env(cx).target.get().unwrap_or(Release::FIRST_COMPATIBLE)
}

/// `target(release)` of `nsh:rt`: the release the bundle was built for, as
/// its compiler writes it before any module of the app runs. One this
/// runtime cannot read is left out (the first compatible release's).
pub(crate) unsafe extern "C" fn set_target(
    cx: *mut JsContext,
    _this: JsValue,
    argc: c_int,
    argv: *mut JsValue,
) -> JsValue {
    let release = crate::dom::string_arg(cx, arg(argc, argv, 0));
    match release.as_deref().and_then(Release::parse) {
        Some(release) => env(cx).target.set(Some(release)),
        None => log::warn!("target: {release:?} is no release, ignored"),
    }
    UNDEFINED
}

/// The app as it was built (`appInfo()`), from the JSON the bundler writes.
#[derive(Default, serde::Deserialize)]
#[serde(default)]
struct AppInfo {
    id: Option<String>,
    name: Option<String>,
    version: Option<String>,
    build: Option<f64>,
    development: bool,
}

impl Default for Env {
    fn default() -> Self {
        Env {
            current: RefCell::new(None),
            signals: std::array::from_fn(|_| Cell::new(UNDEFINED)),
            accessors: std::array::from_fn(|_| Cell::new(UNDEFINED)),
            scope_key: Cell::new(UNDEFINED),
            scope_tokens_key: Cell::new(UNDEFINED),
            scope_modifiers_key: Cell::new(UNDEFINED),
            scope_tokens: RefCell::default(),
            scope_modifiers: RefCell::default(),
            scopes_signal: Cell::new(UNDEFINED),
            scope_free: RefCell::default(),
            scope_versions: Cell::new(0),
            scope_modifiers_versions: Cell::new(0),
            surface_modifiers: RefCell::default(),
            surface_modifiers_signal: Cell::new(UNDEFINED),
            surface_modifiers_version: Cell::new(0),
            modifier_signals: RefCell::default(),
            appearance: Cell::new(Appearance::System),
            appearance_in_call: Cell::new(None),
            insets: Cell::new(UNDEFINED),
            tokens: RefCell::new(Arc::default()),
            tokens_signal: Cell::new(UNDEFINED),
            shape_signal: Cell::new(UNDEFINED),
            overflow_signal: Cell::new(UNDEFINED),
            overflowed: Cell::new(false),
            tokens_version: Cell::new(0),
            token_signals: RefCell::default(),
            displays: RefCell::default(),
            app: RefCell::default(),
            package: RefCell::default(),
            target: Cell::new(None),
        }
    }
}

/// Takes in the app's information as the build wrote it (`setup`'s fifth
/// argument); what this runtime cannot read is left out.
pub(crate) fn set_app_info(cx: *mut JsContext, json: &str) {
    match serde_json::from_str(json) {
        Ok(info) => *env(cx).app.borrow_mut() = info,
        Err(e) => log::warn!("appInfo: {e}, ignored"),
    }
}

/// Takes in the app as the verified package the bundle came from names it
/// (its signed header): its known fields win over what the build wrote,
/// which may be older (a bundle signed again under a new build number).
pub(crate) fn set_package_app_info(cx: *mut JsContext, info: nsh_core::platform::AppInfo) {
    *env(cx).package.borrow_mut() = Some(info);
}

/// `appInfo()`: the app as it was built, or as its verified package's
/// header names it.
unsafe extern "C" fn app_info(
    cx: *mut JsContext,
    _this: JsValue,
    _argc: c_int,
    _argv: *mut JsValue,
) -> JsValue {
    let e = env(cx);
    let app = e.app.borrow();
    let package = e.package.borrow();
    let signed = package.as_ref();
    // The header's known fields first, then the build's.
    let id = signed.and_then(|p| p.id.as_ref()).or(app.id.as_ref());
    let name = signed.and_then(|p| p.name.as_ref()).or(app.name.as_ref());
    let version = signed
        .and_then(|p| p.version.as_ref())
        .or(app.version.as_ref());
    let build = signed
        .and_then(|p| p.build)
        .map(|build| build as f64)
        .or(app.build);
    let text = |value: Option<&String>| match value {
        Some(value) => string(cx, value),
        None => qjs::JS_NULL,
    };
    object(
        cx,
        &[
            (c"id", text(id)),
            (c"name", text(name)),
            (c"version", text(version)),
            (c"build", build.map_or(qjs::JS_NULL, qjs::JS_NewFloat64)),
            (c"development", boolean(app.development)),
        ],
    )
}

/// `appInfo` of `nsh`.
pub(crate) const APP_INFO_EXPORT: crate::modules::Item = (
    "appInfo",
    Export::Function(app_info, 0),
    Ts::function(
        "The app as it was built: its id, name, version and build number\n(`nsh.json`'s; a signed package's as its verified header names and\nversions it, which `nsh package` and `nsh publish` write from `--id`,\n`--name`, `--version` and `--build`, with version `1.0.0` and build `1`\nwhere nothing gives them), and whether it\nis a development build (`nsh run`, `nsh dev`, `nsh test`, `nsh build`\nwithout `--release`). `nsh/updater`'s `shellInfo()` reports the\ninstalled app's.",
        &["(): AppInfo"],
    ),
);

fn env<'a>(cx: *mut JsContext) -> &'a Env {
    // SAFETY: a projection of the state's field, reached by shared
    // reference only.
    unsafe { &(*crate::state::state(cx)).env }
}

impl Env {
    /// Frees the values the environment holds (the state is unregistered).
    pub(crate) fn free_all(&mut self, raw: *mut JsContext) {
        // SAFETY: the environment's own values; no JS runs from here on.
        unsafe {
            for c in self.signals.iter().chain(&self.accessors) {
                qjs::JS_FreeValue(raw, c.replace(UNDEFINED));
            }
            qjs::JS_FreeValue(raw, self.insets.replace(UNDEFINED));
            qjs::JS_FreeValue(raw, self.scope_key.replace(UNDEFINED));
            qjs::JS_FreeValue(raw, self.scope_tokens_key.replace(UNDEFINED));
            qjs::JS_FreeValue(raw, self.scope_modifiers_key.replace(UNDEFINED));
            qjs::JS_FreeValue(raw, self.scopes_signal.replace(UNDEFINED));
            qjs::JS_FreeValue(raw, self.surface_modifiers_signal.replace(UNDEFINED));
            for (_, signal) in self.modifier_signals.get_mut().drain() {
                qjs::JS_FreeValue(raw, signal);
            }
            qjs::JS_FreeValue(raw, self.tokens_signal.replace(UNDEFINED));
            qjs::JS_FreeValue(raw, self.shape_signal.replace(UNDEFINED));
            qjs::JS_FreeValue(raw, self.overflow_signal.replace(UNDEFINED));
            for (_, signal) in self.token_signals.get_mut().drain() {
                qjs::JS_FreeValue(raw, signal);
            }
        }
    }
}

/// Makes the signals and accessors (after the graph and the renderer).
pub(crate) fn init(cx: *mut JsContext) -> rquickjs::Result<()> {
    let e = env(cx);
    for i in 0..PARTS {
        // The displays and the reserved regions are empty lists until the
        // platform reports any (displays off desktops, for good).
        let initial = if i == Part::Displays as usize || i == Part::ReservedRegions as usize {
            // SAFETY: a new array, borrowed by the signal and freed after.
            let array = unsafe { qjs::JS_NewArray(cx) };
            // SAFETY: inline tag check.
            if unsafe { qjs::JS_IsException(array) } {
                return Err(rquickjs::Error::Exception);
            }
            array
        } else if i == Part::Fps as usize {
            // No performance monitor until the platform installs one.
            boolean(false)
        } else if i == Part::PerfStats as usize || i == Part::InputModality as usize {
            // No stats until the monitor measured a second, no input
            // modality until the user gave any input.
            qjs::JS_NULL
        } else {
            UNDEFINED
        };
        let signal = reactive::new_signal(cx, initial);
        // SAFETY: the signal holds its own reference.
        unsafe { qjs::JS_FreeValue(cx, initial) };
        // SAFETY: inline tag check.
        if unsafe { qjs::JS_IsException(signal) } {
            return Err(rquickjs::Error::Exception);
        }
        e.signals[i].set(signal);
        let mut data = [signal];
        // SAFETY: the function keeps a dup of the signal.
        let func = unsafe { qjs::JS_NewCFunctionData(cx, Some(read), 0, 0, 1, data.as_mut_ptr()) };
        // SAFETY: inline tag check.
        if unsafe { qjs::JS_IsException(func) } {
            return Err(rquickjs::Error::Exception);
        }
        let accessor = reactive::memo(cx, func, false);
        // SAFETY: inline tag check.
        if unsafe { qjs::JS_IsException(accessor) } {
            return Err(rquickjs::Error::Exception);
        }
        e.accessors[i].set(accessor);
    }
    // The insets of the nearest screen or modal: the surface's safe area
    // outside of them.
    let safe_area = e.accessors[Part::SafeArea as usize].get();
    let mut args = [safe_area];
    // SAFETY: a context whose default is the accessor (borrowed).
    let insets = unsafe { crate::dom::context(cx, UNDEFINED, 1, args.as_mut_ptr()) };
    // SAFETY: inline tag check.
    if unsafe { qjs::JS_IsException(insets) } {
        return Err(rquickjs::Error::Exception);
    }
    e.insets.set(insets);
    for slot in [
        &e.tokens_signal,
        &e.shape_signal,
        &e.overflow_signal,
        &e.surface_modifiers_signal,
    ] {
        let signal = reactive::new_signal(cx, number(0.0));
        // SAFETY: inline tag check.
        if unsafe { qjs::JS_IsException(signal) } {
            return Err(rquickjs::Error::Exception);
        }
        slot.set(signal);
    }
    Ok(())
}

/// How many names no theme has get a signal of their own
/// ([`Env::token_signals`]): a theme's names always do (a design tool's
/// collection has thousands); past this many made-up names (an app's
/// without end), what reads another one follows every change of the tokens
/// ([`Env::overflow_signal`]).
const TOKEN_SIGNALS: usize = 1024;

/// Takes in the design tokens the core draws the app with: what read a
/// token whose value changed runs again ([`install`]).
pub(crate) fn set_tokens(cx: *mut JsContext, tokens: Arc<Tokens>) {
    install(cx, tokens);
}

/// Takes in the surface's active theme modifiers: what read `themeModifiers()`
/// or `themeModifier(name)` for a changed modifier runs again.
pub(crate) fn set_modifiers(cx: *mut JsContext, modifiers: ScopeModifiers) {
    let e = env(cx);
    let old = e.surface_modifiers.replace(modifiers.clone());
    if old == modifiers {
        return;
    }
    let version = e.surface_modifiers_version.get().wrapping_add(1);
    e.surface_modifiers_version.set(version);
    let changed: Vec<JsValue> = {
        let signals = e.modifier_signals.borrow();
        signals
            .iter()
            .filter(|(name, _)| old.get(name) != modifiers.get(name))
            .map(|(_, sig)| *sig)
            .collect()
    };
    reactive::batch_with(cx, || {
        reactive::set_signal(cx, e.surface_modifiers_signal.get(), number(version as f32));
        for signal in changed {
            reactive::set_signal(cx, signal, number(version as f32));
        }
    });
}

/// The per-modifier signal for `name` (borrowed) at the surface level.
fn modifier_signal(cx: *mut JsContext, e: &Env, name: &str) -> JsValue {
    if let Some(signal) = e.modifier_signals.borrow().get(name) {
        return *signal;
    }
    if e.modifier_signals.borrow().len() >= TOKEN_SIGNALS {
        return e.surface_modifiers_signal.get();
    }
    let signal = reactive::new_signal(cx, number(e.surface_modifiers_version.get() as f32));
    e.modifier_signals.borrow_mut().insert(name.into(), signal);
    signal
}

/// Converts `modifiers` into a plain JS object `{ [modifier]: context }`.
fn scope_modifiers_to_js(cx: *mut JsContext, modifiers: &ScopeModifiers) -> JsValue {
    // SAFETY: creates a fresh object and populates own string properties.
    unsafe {
        let obj = qjs::JS_NewObject(cx);
        for (name, value) in modifiers.iter() {
            let Ok(cname) = std::ffi::CString::new(name) else {
                continue;
            };
            qjs::JS_SetPropertyStr(cx, obj, cname.as_ptr(), string(cx, value));
        }
        obj
    }
}

/// `themeModifiers()`: the effective active theme modifiers at this point in
/// the component tree (nearest `ThemeScope` merged over ancestors and surface
/// root), reactive.
unsafe extern "C" fn theme_modifiers(
    cx: *mut JsContext,
    _this: JsValue,
    _argc: c_int,
    _argv: *mut JsValue,
) -> JsValue {
    let e = env(cx);
    let scoped = match scope_modifiers(cx) {
        Ok(scoped) => scoped,
        Err(exception) => return exception,
    };
    let mods = match scoped {
        Some(mods) => mods,
        None => {
            reactive::track(cx, e.surface_modifiers_signal.get());
            e.surface_modifiers.borrow().clone()
        }
    };
    scope_modifiers_to_js(cx, &mods)
}

/// `themeModifier(name)`: the active context for modifier `name` at this point
/// in the component tree (nearest `ThemeScope` merged over ancestors and
/// surface root), or `undefined` when unset. Reactive.
unsafe extern "C" fn theme_modifier(
    cx: *mut JsContext,
    _this: JsValue,
    argc: c_int,
    argv: *mut JsValue,
) -> JsValue {
    let name = crate::dom::string_arg(cx, arg(argc, argv, 0));
    let e = env(cx);
    let scoped = match scope_modifiers(cx) {
        Ok(scoped) => scoped,
        Err(exception) => return exception,
    };
    if let Some(mods) = scoped {
        return match name.as_deref().and_then(|n| mods.get(n)) {
            Some(v) => string(cx, v),
            None => UNDEFINED,
        };
    }
    let Some(name) = name else {
        return UNDEFINED;
    };
    reactive::track(cx, modifier_signal(cx, e, &name));
    match e.surface_modifiers.borrow().get(&name) {
        Some(v) => string(cx, v),
        None => UNDEFINED,
    }
}

/// `themeModifiers` of `nsh`.
pub(crate) const THEME_MODIFIERS_EXPORT: crate::modules::Item = (
    "themeModifiers",
    Export::Function(theme_modifiers, 0),
    Ts::function(
        "The effective active DTCG theme modifier contexts at this point in the\ntree (nearest `ThemeScope` merged over ancestors and the surface root),\nreactive.",
        &["(): Readonly<Record<string, string>>"],
    ),
);

/// `themeModifier` of `nsh`.
pub(crate) const THEME_MODIFIER_EXPORT: crate::modules::Item = (
    "themeModifier",
    Export::Function(theme_modifier, 1),
    Ts::function(
        "The active context for DTCG theme modifier `name` at this point in the\ntree (nearest `ThemeScope` merged over ancestors and the surface root),\nor `undefined` when unset. Reactive.",
        &["(name: string): string | undefined"],
    ),
);

/// Makes `tokens` what `token()` reads: what read a token whose value
/// changed runs again, once however many of the tokens it read changed.
fn install(cx: *mut JsContext, tokens: Arc<Tokens>) {
    let e = env(cx);
    let old = e.tokens.replace(tokens.clone());
    let values = *old != *tokens;
    let shape = !old.same_names(&tokens);
    if !values && !shape {
        return;
    }
    let version = e.tokens_version.get().wrapping_add(1);
    e.tokens_version.set(version);
    let differs = |name: &str| old.get(name) != tokens.get(name);
    // Collected first: a binding running again may read a new name.
    let (changed, names): (Vec<JsValue>, usize) = if values {
        let signals = e.token_signals.borrow();
        let changed = signals
            .iter()
            .filter(|(name, _)| differs(name))
            .map(|(_, signal)| *signal)
            .collect();
        (changed, signals.len())
    } else {
        (Vec::new(), 0)
    };
    // The scopes' tokens are made over these, whatever changed.
    let scopes = e.scopes_signal.get();
    // SAFETY: a value the environment owns.
    let scoped = !unsafe { qjs::JS_IsUndefined(scopes) };
    let whole = values && 2 * changed.len() > names;
    if whole && !scoped && !shape {
        return reactive::set_signal(cx, e.tokens_signal.get(), number(version as f32));
    }
    reactive::batch_with(cx, || {
        if shape {
            reactive::set_signal(cx, e.shape_signal.get(), number(version as f32));
        }
        if whole {
            reactive::set_signal(cx, e.tokens_signal.get(), number(version as f32));
        } else if values {
            for signal in changed {
                reactive::set_signal(cx, signal, number(version as f32));
            }
            if e.overflowed.get() {
                reactive::set_signal(cx, e.overflow_signal.get(), number(version as f32));
            }
        }
        if scoped {
            reactive::set_signal(cx, scopes, number(version as f32));
        }
    });
}

/// The signal of token `name` (borrowed), made the first time the name is
/// read: a theme's name always has one, a name no theme has none past
/// [`TOKEN_SIGNALS`] names, which reads [`Env::overflow_signal`] then.
fn token_signal(cx: *mut JsContext, e: &Env, name: &str) -> JsValue {
    if let Some(signal) = e.token_signals.borrow().get(name) {
        return *signal;
    }
    let named = e.tokens.borrow().kind_name(name).is_some();
    if e.token_signals.borrow().len() >= TOKEN_SIGNALS && !named {
        e.overflowed.set(true);
        return e.overflow_signal.get();
    }
    let signal = reactive::new_signal(cx, number(e.tokens_version.get() as f32));
    e.token_signals.borrow_mut().insert(name.into(), signal);
    signal
}

/// `v` as JSON, walked in Rust; `Err`: the exception thrown.
fn to_json(cx: *mut JsContext, v: JsValue) -> Result<serde_json::Value, JsValue> {
    // SAFETY: a context reference and a dup for the converter.
    let value = unsafe {
        let rcx = rquickjs::Ctx::from_raw(ptr::NonNull::new_unchecked(cx));
        rquickjs::Value::from_raw(rcx, qjs::JS_DupValue(cx, v))
    };
    crate::protocol::to_json(&value).map_err(|_| qjs::JS_EXCEPTION)
}

/// The tokens of the scope around what reads them, else the surface's,
/// their shape read tracked (the names and kinds).
fn tracked_tokens(cx: *mut JsContext) -> Result<Arc<Tokens>, JsValue> {
    let e = env(cx);
    let scoped = scope_tokens(cx)?;
    if scoped.is_none() {
        reactive::track(cx, e.shape_signal.get());
    }
    Ok(scoped.unwrap_or_else(|| e.tokens.borrow().clone()))
}

/// `tokens.get(name)`: token `name` as `{ kind, value }`, its value in the
/// canonical form (`Tokens::value_json`), tracked as `token()` tracks it.
unsafe extern "C" fn tokens_get(
    cx: *mut JsContext,
    _this: JsValue,
    argc: c_int,
    argv: *mut JsValue,
) -> JsValue {
    let name = crate::dom::string_arg(cx, arg(argc, argv, 0));
    let e = env(cx);
    let scoped = match scope_tokens(cx) {
        Ok(scoped) => scoped,
        Err(exception) => return exception,
    };
    if scoped.is_none() {
        reactive::track(cx, e.tokens_signal.get());
        if let Some(name) = name.as_deref() {
            reactive::track(cx, token_signal(cx, e, name));
        }
    }
    let tokens = scoped.unwrap_or_else(|| e.tokens.borrow().clone());
    match name.and_then(|name| tokens.value_json(&name)) {
        Some(value) => crate::host::json_to_js(cx, &value),
        None => UNDEFINED,
    }
}

/// `tokens.kind(name)`: the kind of token `name` (`Tokens::kind_name`).
unsafe extern "C" fn tokens_kind(
    cx: *mut JsContext,
    _this: JsValue,
    argc: c_int,
    argv: *mut JsValue,
) -> JsValue {
    let name = crate::dom::string_arg(cx, arg(argc, argv, 0));
    let tokens = match tracked_tokens(cx) {
        Ok(tokens) => tokens,
        Err(exception) => return exception,
    };
    match name.and_then(|name| tokens.kind_name(&name)) {
        Some(kind) => string(cx, kind),
        None => UNDEFINED,
    }
}

/// `tokens.names(filter?)`: every token's name, sorted, of the kind and with
/// the prefix `filter` gives.
unsafe extern "C" fn tokens_names(
    cx: *mut JsContext,
    _this: JsValue,
    argc: c_int,
    argv: *mut JsValue,
) -> JsValue {
    let filter = match to_json(cx, arg(argc, argv, 0)) {
        Ok(filter) => filter,
        Err(exception) => return exception,
    };
    let text = |key: &str| {
        filter
            .get(key)
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned)
    };
    let (kind, prefix) = (text("kind"), text("prefix"));
    let tokens = match tracked_tokens(cx) {
        Ok(tokens) => tokens,
        Err(exception) => return exception,
    };
    let names: Vec<serde_json::Value> = tokens
        .infos()
        .into_iter()
        .filter(|info| kind.as_deref().is_none_or(|k| info.kind == k))
        .filter(|info| prefix.as_deref().is_none_or(|p| info.name.starts_with(p)))
        .map(|info| (*info.name).into())
        .collect();
    crate::host::json_to_js(cx, &serde_json::Value::Array(names))
}

/// `tokens.entries()`: every token, sorted by name, with its kind and what
/// declares it (`Tokens::infos`).
unsafe extern "C" fn tokens_entries(
    cx: *mut JsContext,
    _this: JsValue,
    _argc: c_int,
    _argv: *mut JsValue,
) -> JsValue {
    let tokens = match tracked_tokens(cx) {
        Ok(tokens) => tokens,
        Err(exception) => return exception,
    };
    let list = tokens.infos().iter().map(|info| info.to_json()).collect();
    crate::host::json_to_js(cx, &serde_json::Value::Array(list))
}

/// The `tokens` object of `nsh`: the token dictionary by name.
fn make_tokens(cx: *mut JsContext) -> JsValue {
    use crate::web::js;
    let made = (|| -> js::R<js::V> {
        let obj = js::new_object(cx)?;
        for (name, key, f, length) in [
            (c"get", "get", tokens_get as js::Native, 1),
            (c"kind", "kind", tokens_kind as js::Native, 1),
            (c"names", "names", tokens_names as js::Native, 1),
            (c"entries", "entries", tokens_entries as js::Native, 0),
        ] {
            let function = js::function(cx, name, f, length)?;
            js::define(cx, obj.raw(), key, function, true)?;
        }
        Ok(obj)
    })();
    made.map_or(qjs::JS_EXCEPTION, js::V::take)
}

/// `tokens` of `nsh`.
pub(crate) const TOKENS_EXPORT: crate::modules::Item = (
    "tokens",
    Export::Value(make_tokens),
    Ts::value(
        "The app's design tokens by name, reactive, for code that does not know\ntheir names ahead (an editor, a tool, an agent): `get` a token as\n`{ kind, value }` (its value as `token()` gives it), `kind` of a token,\n`names` of every token (of a kind, with a prefix), `entries` with each\none's kind and what the document declares of it.",
        "TokenDictionary",
    ),
);

/// Throws a `TypeError` of `message`.
fn type_error(cx: *mut JsContext, message: &str) -> JsValue {
    let message = std::ffi::CString::new(message.replace('\0', "")).unwrap_or_default();
    // SAFETY: throws on a live context; `%s` reads the C string.
    unsafe { qjs::JS_ThrowTypeError(cx, c"%s".as_ptr(), message.as_ptr()) }
}

/// `setSnapToWindowMargin(points)`: the distance overlays without a `margin`
/// keep from the window's edges ([`nsh_core::element::set_snap_to_window_margin`]).
unsafe extern "C" fn set_snap_to_window_margin(
    cx: *mut JsContext,
    _this: JsValue,
    argc: c_int,
    argv: *mut JsValue,
) -> JsValue {
    let v = arg(argc, argv, 0);
    let mut n = 0.0f64;
    // SAFETY: an inline tag check, then a number read on a live context.
    let number = unsafe { qjs::JS_IsNumber(v) && qjs::JS_ToFloat64(cx, &mut n, v) == 0 };
    if !number || !n.is_finite() || n < 0.0 {
        return type_error(
            cx,
            "setSnapToWindowMargin: expected a number of points, 0 or more",
        );
    }
    let op = nsh_core::Op::SetProp {
        id: nsh_core::ROOT_ID,
        prop: nsh_core::Prop::SnapToWindowMargin(nsh_core::geometry::Points(n as f32)),
    };
    if let Err(err) = crate::dom::push_op(cx, op) {
        return err;
    }
    reactive::finish_value(cx, UNDEFINED)
}

/// `setSnapToWindowMargin` of `nsh`.
pub(crate) const SET_SNAP_TO_WINDOW_MARGIN_EXPORT: crate::modules::Item = (
    "setSnapToWindowMargin",
    Export::Function(set_snap_to_window_margin, 1),
    Ts::function(
        "Sets the distance, in points, that every overlay without a `margin` of its\nown (menus and their submenus, popovers, tooltips, hover cards, popups)\nkeeps from the edges of the window's safe area: it is placed, flipped and\nshrunk within it, so none touches the window's edge. The default is 8;\n`0` lets them reach the edges. A `TypeError` for a negative or non-finite\nnumber.",
        &["(points: number): void"],
    ),
);

/// `token(name)`: the design token `name` in the appearance shown (a
/// color as `#rrggbbaa`, a number, a font family), `undefined` when there
/// is none. Reading it tracks that token ([`token_signal`]), the signal
/// of all tokens and the appearance.
unsafe extern "C" fn token(
    cx: *mut JsContext,
    _this: JsValue,
    argc: c_int,
    argv: *mut JsValue,
) -> JsValue {
    read_token(cx, crate::dom::string_arg(cx, arg(argc, argv, 0)))
}

/// The token `name` in the appearance shown, tracked.
fn read_token(cx: *mut JsContext, name: Option<String>) -> JsValue {
    let e = env(cx);
    // The tokens of the scope around what reads them (tracked as one: a
    // change of any runs it again), else the surface's, by name.
    let scoped = match scope_tokens(cx) {
        Ok(scoped) => scoped,
        Err(exception) => return exception,
    };
    let tracked = scoped.is_none();
    let tokens = scoped.unwrap_or_else(|| e.tokens.borrow().clone());
    if tracked {
        reactive::track(cx, e.tokens_signal.get());
        if let Some(name) = name.as_deref() {
            reactive::track(cx, token_signal(cx, e, name));
        }
    }
    let Some(name) = name else {
        return UNDEFINED;
    };
    match tokens.json(&name) {
        Some(json) => token_value(cx, json),
        None => UNDEFINED,
    }
}

/// A token's canonical JSON form (`Tokens::json`) as JS (owned), a scalar
/// made at once.
fn token_value(cx: *mut JsContext, json: serde_json::Value) -> JsValue {
    match json {
        serde_json::Value::String(s) => string(cx, &s),
        serde_json::Value::Number(n) => qjs::JS_NewFloat64(n.as_f64().unwrap_or(0.0)),
        serde_json::Value::Bool(b) => boolean(b),
        json => crate::host::json_to_js(cx, &json),
    }
}

/// `token` of `nsh`.
pub(crate) const TOKEN_EXPORT: crate::modules::Item = (
    "token",
    Export::Function(token, 1),
    Ts::function(
        "The design token `name` of the app's active theme document, reactive, in\nthe theme format's canonical form with references resolved: a color as\n`#rrggbb` (`#rrggbbaa` below full opacity), a number, a font family, a\nstring, a boolean, a duration as `<n>ms`, an easing as it was read (a\nkeyword, `\"ease-in\"`, or its four control points), a text style, shadow,\ngradient, blur, border or transition as an object of its members;\n`undefined` when the document has none. Classes name the same tokens\n(`bg-primary`, `rounded-(--radius-card)`).",
        &["<K extends keyof Tokens>(name: K): Tokens[K]"],
    ),
);

/// An accessor's run: reads its signal (tracked).
unsafe extern "C" fn read(
    cx: *mut JsContext,
    _this: JsValue,
    _argc: c_int,
    _argv: *mut JsValue,
    _magic: c_int,
    data: *mut JsValue,
) -> JsValue {
    // SAFETY: one data value: a signal object.
    unsafe { qjs::JS_Call(cx, *data, UNDEFINED, 0, ptr::null_mut()) }
}

fn object(cx: *mut JsContext, fields: &[(&CStr, JsValue)]) -> JsValue {
    // SAFETY: a new object taking the field values.
    unsafe {
        let o = qjs::JS_NewObject(cx);
        for (k, v) in fields {
            qjs::JS_SetPropertyStr(cx, o, k.as_ptr(), *v);
        }
        o
    }
}

/// A number as JS shows it: the f32's shortest decimal (`51.809525`, not
/// the f64 widening `51.80952453613281`).
fn number(v: f32) -> JsValue {
    let shortest = v.to_string().parse::<f64>().unwrap_or(v as f64);
    qjs::JS_NewFloat64(shortest)
}

/// `reservedRegions()`'s list: `{ kind, bounds: { origin, size } }` each.
fn reserved_regions(cx: *mut JsContext, regions: &nsh_core::platform::ReservedRegions) -> JsValue {
    let mut items: Vec<JsValue> = regions
        .iter()
        .map(|r| {
            let b = r.bounds;
            let origin = object(
                cx,
                &[(c"x", number(b.origin.x.0)), (c"y", number(b.origin.y.0))],
            );
            let size = object(
                cx,
                &[
                    (c"width", number(b.size.width.0)),
                    (c"height", number(b.size.height.0)),
                ],
            );
            let bounds = object(cx, &[(c"origin", origin), (c"size", size)]);
            object(
                cx,
                &[(c"kind", string(cx, r.kind.name())), (c"bounds", bounds)],
            )
        })
        .collect();
    // SAFETY: the array takes the objects.
    unsafe { qjs::JS_NewArrayFrom(cx, items.len() as c_int, items.as_mut_ptr()) }
}

fn boolean(v: bool) -> JsValue {
    if v { qjs::JS_TRUE } else { qjs::JS_FALSE }
}

fn string(cx: *mut JsContext, s: &str) -> JsValue {
    // SAFETY: a new string.
    unsafe { qjs::JS_NewStringLen(cx, s.as_ptr().cast(), s.len() as _) }
}

/// The accessor of the appearance the nearest `ThemeScope` around the
/// current owner shows (owned), if there is one.
pub(crate) fn scope_scheme(cx: *mut JsContext) -> Option<JsValue> {
    let key = env(cx).scope_key.get();
    // No scope was made yet: nothing to look for.
    // SAFETY: a value the environment owns.
    if unsafe { qjs::JS_IsUndefined(key) } {
        return None;
    }
    reactive::lookup(cx, key)
}

/// What the current owner makes from now on is in a `ThemeScope` showing
/// what `scheme` (borrowed: an accessor of `"light"` or `"dark"`) says.
pub(crate) fn provide_scope(cx: *mut JsContext, scheme: JsValue) {
    let e = env(cx);
    // SAFETY: a new object the environment keeps, as the scopes' key.
    unsafe {
        if qjs::JS_IsUndefined(e.scope_key.get()) {
            e.scope_key.set(qjs::JS_NewObject(cx));
        }
    }
    reactive::provide(cx, e.scope_key.get(), scheme);
}

/// A scope's slot is the low part of its memo's value; the rest counts its
/// changes ([`Env::scope_versions`]).
const SCOPE_SLOTS: f64 = 1_048_576.0;

/// The accessor of the design tokens the nearest `ThemeScope` around the
/// current owner draws with (owned), if there is one with tokens.
pub(crate) fn scope_tokens_accessor(cx: *mut JsContext) -> Option<JsValue> {
    let key = env(cx).scope_tokens_key.get();
    // SAFETY: a value the environment owns.
    if unsafe { qjs::JS_IsUndefined(key) } {
        return None;
    }
    reactive::lookup(cx, key)
}

/// What the current owner makes from now on is in a `ThemeScope` drawn
/// with the tokens `accessor` (borrowed: [`make_scope_tokens`]'s memo)
/// names.
pub(crate) fn provide_scope_tokens(cx: *mut JsContext, accessor: JsValue) {
    let e = env(cx);
    // SAFETY: a new object the environment keeps, as the scopes' key.
    unsafe {
        if qjs::JS_IsUndefined(e.scope_tokens_key.get()) {
            e.scope_tokens_key.set(qjs::JS_NewObject(cx));
        }
    }
    reactive::provide(cx, e.scope_tokens_key.get(), accessor);
}

/// The accessor of the merged DTCG modifiers the nearest `ThemeScope` around
/// the current owner provides (owned), if there is one.
pub(crate) fn scope_modifiers_accessor(cx: *mut JsContext) -> Option<JsValue> {
    let key = env(cx).scope_modifiers_key.get();
    // SAFETY: a value the environment owns.
    if unsafe { qjs::JS_IsUndefined(key) } {
        return None;
    }
    reactive::lookup(cx, key)
}

/// What the current owner makes from now on is in a `ThemeScope` providing the
/// merged DTCG modifiers `accessor` (borrowed: [`make_scope_modifiers`]'s memo)
/// names.
pub(crate) fn provide_scope_modifiers(cx: *mut JsContext, accessor: JsValue) {
    let e = env(cx);
    // SAFETY: a new object the environment keeps, as the scopes' key.
    unsafe {
        if qjs::JS_IsUndefined(e.scope_modifiers_key.get()) {
            e.scope_modifiers_key.set(qjs::JS_NewObject(cx));
        }
    }
    reactive::provide(cx, e.scope_modifiers_key.get(), accessor);
}

/// A slot for a new `ThemeScope`'s tokens and modifiers ([`free_scope_slot`]
/// gives it back).
pub(crate) fn new_scope_slot(cx: *mut JsContext) -> usize {
    let e = env(cx);
    // SAFETY: a value the environment owns; the signal borrows the number.
    if unsafe { qjs::JS_IsUndefined(e.scopes_signal.get()) } {
        e.scopes_signal.set(reactive::new_signal(
            cx,
            number(e.tokens_version.get() as f32),
        ));
    }
    if let Some(slot) = e.scope_free.borrow_mut().pop() {
        return slot;
    }
    let mut slots = e.scope_tokens.borrow_mut();
    slots.push(None);
    e.scope_modifiers.borrow_mut().push(None);
    slots.len() - 1
}

/// The scope of `slot` is gone (its memo with it): the slot is free for a
/// scope made later.
pub(crate) fn free_scope_slot(cx: *mut JsContext, slot: usize) {
    let e = env(cx);
    if let Some(mods) = e.scope_modifiers.borrow_mut().get_mut(slot) {
        *mods = None;
    }
    if let Some(tokens) = e.scope_tokens.borrow_mut().get_mut(slot) {
        *tokens = None;
        e.scope_free.borrow_mut().push(slot);
    }
}

/// The merged modifiers the memo value `named` (borrowed: a scope's
/// modifiers accessor's) names.
fn scope_modifiers_named(cx: *mut JsContext, named: JsValue) -> Option<ScopeModifiers> {
    let mut value = 0f64;
    // SAFETY: a number conversion of a live value.
    if unsafe { qjs::JS_ToFloat64(cx, &mut value, named) } != 0 || !value.is_finite() {
        return None;
    }
    let slot = (value % SCOPE_SLOTS) as usize;
    env(cx)
        .scope_modifiers
        .borrow()
        .get(slot)
        .and_then(|entry| entry.as_ref().map(|(_, m)| m.clone()))
}

/// The merged modifiers the nearest `ThemeScope` around the current owner
/// provides, tracked; `None` when outside any `ThemeScope`.
fn scope_modifiers(cx: *mut JsContext) -> Result<Option<ScopeModifiers>, JsValue> {
    let Some(accessor) = scope_modifiers_accessor(cx) else {
        return Ok(None);
    };
    // SAFETY: calls the scope's accessor, ours until freed.
    unsafe {
        let named = qjs::JS_Call(cx, accessor, UNDEFINED, 0, ptr::null_mut());
        qjs::JS_FreeValue(cx, accessor);
        if qjs::JS_IsException(named) {
            return Err(named);
        }
        let mods = scope_modifiers_named(cx, named);
        qjs::JS_FreeValue(cx, named);
        Ok(mods)
    }
}

/// Computes the merged effective modifiers of the `ThemeScope` at `slot`:
/// parent scope's effective modifiers (or surface root modifiers) merged with
/// `modifiers` prop. Returns a memo-stable number that changes only when the
/// merged modifier set actually changes.
pub(crate) fn make_scope_modifiers(
    cx: *mut JsContext,
    slot: usize,
    modifiers: JsValue,
    outer: JsValue,
) -> JsValue {
    let e = env(cx);
    // SAFETY: inline tag checks.
    let has_outer = unsafe { qjs::JS_IsFunction(cx, outer) };
    let has_modifiers = unsafe { qjs::JS_IsObject(modifiers) };
    let around = if has_outer {
        // SAFETY: calls the outer scope's accessor; its value is ours.
        unsafe {
            let named = qjs::JS_Call(cx, outer, UNDEFINED, 0, ptr::null_mut());
            if qjs::JS_IsException(named) {
                return named;
            }
            let mods = scope_modifiers_named(cx, named);
            qjs::JS_FreeValue(cx, named);
            mods
        }
    } else {
        None
    };
    let base = around.unwrap_or_else(|| {
        reactive::track(cx, e.surface_modifiers_signal.get());
        e.surface_modifiers.borrow().clone()
    });
    let merged = if has_modifiers {
        let json = match to_json(cx, modifiers) {
            Ok(json) => json,
            Err(exception) => return exception,
        };
        let picks: Vec<(String, String)> = json
            .as_object()
            .map(|o| {
                o.iter()
                    .filter_map(|(n, c)| Some((n.clone(), c.as_str()?.to_owned())))
                    .collect()
            })
            .unwrap_or_default();
        if picks.is_empty() {
            base
        } else {
            base.merge(&ScopeModifiers::new(picks))
        }
    } else {
        base
    };
    let mut slots = e.scope_modifiers.borrow_mut();
    let Some(held) = slots.get_mut(slot) else {
        return UNDEFINED;
    };
    let version = match held {
        Some((ver, existing)) if *existing == merged => *ver,
        _ => {
            let ver = e.scope_modifiers_versions.get().wrapping_add(1);
            e.scope_modifiers_versions.set(ver);
            *held = Some((ver, merged));
            ver
        }
    };
    qjs::JS_NewFloat64(f64::from(version) * SCOPE_SLOTS + slot as f64)
}

/// The tokens the memo value `named` (borrowed: a scope's accessor's)
/// names.
fn scope_tokens_named(cx: *mut JsContext, named: JsValue) -> Option<Arc<Tokens>> {
    let mut value = 0f64;
    // SAFETY: a number conversion of a live value.
    if unsafe { qjs::JS_ToFloat64(cx, &mut value, named) } != 0 || !value.is_finite() {
        return None;
    }
    let slot = (value % SCOPE_SLOTS) as usize;
    env(cx).scope_tokens.borrow().get(slot).cloned().flatten()
}

/// The tokens the nearest `ThemeScope` around the current owner draws
/// with, tracked; `None`: no scope with tokens around. The exception when
/// reading them throws.
fn scope_tokens(cx: *mut JsContext) -> Result<Option<Arc<Tokens>>, JsValue> {
    let Some(accessor) = scope_tokens_accessor(cx) else {
        return Ok(None);
    };
    // SAFETY: calls the scope's accessor, ours until freed.
    unsafe {
        let named = qjs::JS_Call(cx, accessor, UNDEFINED, 0, ptr::null_mut());
        qjs::JS_FreeValue(cx, accessor);
        if qjs::JS_IsException(named) {
            return Err(named);
        }
        let tokens = scope_tokens_named(cx, named);
        qjs::JS_FreeValue(cx, named);
        Ok(tokens)
    }
}

/// Makes the tokens of the `ThemeScope` of `slot`: the values `theme`
/// (borrowed: its `theme` prop, a theme file's object) sets over the
/// tokens around it, those `outer` (borrowed: the accessor of the scope
/// around it, else `undefined`) names or the surface's. Without a theme
/// they are the ones around it. Returns the scope's memo value (a number),
/// new when the tokens are; an exception when reading throws.
pub(crate) fn make_scope_tokens(
    cx: *mut JsContext,
    slot: usize,
    theme: JsValue,
    modifiers: JsValue,
    outer: JsValue,
) -> JsValue {
    let e = env(cx);
    // SAFETY: an inline tag check.
    let has_outer = unsafe { qjs::JS_IsFunction(cx, outer) };
    // SAFETY: inline tag checks.
    let (has_theme, has_modifiers) =
        unsafe { (qjs::JS_IsObject(theme), qjs::JS_IsObject(modifiers)) };
    if !has_theme && !has_modifiers {
        // No tokens of its own: the ones around it, by their own value
        // (`undefined`: the surface's, which `token()` follows by name).
        if let Some(held) = e.scope_tokens.borrow_mut().get_mut(slot) {
            *held = None;
        }
        return if has_outer {
            // SAFETY: calls the outer scope's accessor.
            unsafe { qjs::JS_Call(cx, outer, UNDEFINED, 0, ptr::null_mut()) }
        } else {
            UNDEFINED
        };
    }
    let around = if has_outer {
        // SAFETY: calls the outer scope's accessor; its value is ours.
        unsafe {
            let named = qjs::JS_Call(cx, outer, UNDEFINED, 0, ptr::null_mut());
            if qjs::JS_IsException(named) {
                return named;
            }
            let tokens = scope_tokens_named(cx, named);
            qjs::JS_FreeValue(cx, named);
            tokens
        }
    } else {
        None
    };
    let around = around.unwrap_or_else(|| {
        reactive::track(cx, e.scopes_signal.get());
        e.tokens.borrow().clone()
    });
    // Its modifiers' contexts first, its theme patch over them; what it
    // leaves out is said once, by the component in the core.
    let picks = if has_modifiers {
        let picks = match to_json(cx, modifiers) {
            Ok(json) => json,
            Err(exception) => return exception,
        };
        let picks: Vec<(String, String)> = picks
            .as_object()
            .map(|o| {
                o.iter()
                    .filter_map(|(n, c)| Some((n.clone(), c.as_str()?.to_owned())))
                    .collect()
            })
            .unwrap_or_default();
        Some(ScopeModifiers::new(picks))
    } else {
        None
    };
    let direct = if has_theme {
        let json = match to_json(cx, theme) {
            Ok(json) => json,
            Err(exception) => return exception,
        };
        json.as_object().map(|obj| {
            let mut map = ResolvedTokens::new();
            for (path, val) in obj {
                let tok = match val {
                    serde_json::Value::Bool(b) => Some(Token::Boolean(*b)),
                    serde_json::Value::Number(n) => n.as_f64().map(|v| Token::Number(v as f32)),
                    serde_json::Value::String(s) => s
                        .parse::<nsh_core::Hsla>()
                        .ok()
                        .map(Token::Color)
                        .or_else(|| Some(Token::String(s.clone()))),
                    _ => None,
                };
                if let Some(tok) = tok {
                    map.insert(path.as_str(), tok);
                }
            }
            Arc::new(map)
        })
    } else {
        None
    };
    let tokens = nsh_core::element::resolve_scoped_tokens(&around, direct.as_ref(), picks.as_ref());
    let mut slots = e.scope_tokens.borrow_mut();
    let Some(held) = slots.get_mut(slot) else {
        return UNDEFINED;
    };
    // The same tokens as before: the memo keeps its value.
    let same = held.as_ref().is_some_and(|held| **held == *tokens);
    if !same {
        *held = Some(tokens);
        e.scope_versions.set(e.scope_versions.get().wrapping_add(1));
    }
    qjs::JS_NewFloat64(f64::from(e.scope_versions.get()) * SCOPE_SLOTS + slot as f64)
}

/// The appearance the surface shows (owned: `"light"` or `"dark"`),
/// whatever scope is around. Reading it tracks it.
pub(crate) fn surface_scheme(cx: *mut JsContext) -> JsValue {
    let accessor = env(cx).accessors[Part::ColorScheme as usize].get();
    // SAFETY: calls an accessor the environment owns.
    unsafe { qjs::JS_Call(cx, accessor, UNDEFINED, 0, ptr::null_mut()) }
}

/// The appearance shown where it is read (owned: `"light"` or `"dark"`):
/// the nearest `ThemeScope`'s, else the surface's. Reading it tracks it.
fn shown_scheme(cx: *mut JsContext) -> JsValue {
    match scope_scheme(cx) {
        // SAFETY: calls the scope's accessor, ours until freed.
        Some(scope) => unsafe {
            let shown = qjs::JS_Call(cx, scope, UNDEFINED, 0, ptr::null_mut());
            qjs::JS_FreeValue(cx, scope);
            shown
        },
        None => surface_scheme(cx),
    }
}

/// `colorScheme()`.
unsafe extern "C" fn color_scheme(
    cx: *mut JsContext,
    _this: JsValue,
    _argc: c_int,
    _argv: *mut JsValue,
) -> JsValue {
    shown_scheme(cx)
}

/// `colorScheme` itself (owned): a function, called as the accessors are.
fn color_scheme_export(cx: *mut JsContext) -> JsValue {
    // SAFETY: a new function.
    unsafe {
        qjs::JS_NewCFunction2(
            cx,
            Some(color_scheme),
            c"colorScheme".as_ptr(),
            0,
            qjs::JSCFunctionEnum_JS_CFUNC_generic,
            0,
        )
    }
}

/// The color scheme shown: the app's, else the system's.
fn scheme(e: &Env, env: &Environment) -> &'static str {
    match e.appearance.get().resolve(env.color_scheme) {
        ColorScheme::Light => "light",
        ColorScheme::Dark => "dark",
    }
}

/// Shows the surface in `appearance` (`nsh.json` `"appearance"`,
/// `setColorScheme`): `colorScheme()` follows it at once, the core
/// (`dark:` classes, the components' theme) and the platform's controls
/// with the root's `appearance` prop.
pub(crate) fn set_appearance(cx: *mut JsContext, appearance: Appearance) -> JsValue {
    let e = env(cx);
    e.appearance.set(appearance);
    let op = nsh_core::Op::SetProp {
        id: nsh_core::ROOT_ID,
        prop: nsh_core::Prop::Appearance(appearance),
    };
    if let Err(err) = crate::dom::push_op(cx, op) {
        return err;
    }
    let env = current(cx);
    let value = string(cx, scheme(e, &env));
    reactive::set_signal(cx, e.signals[Part::ColorScheme as usize].get(), value);
    // The accent's shade follows the appearance shown.
    let value = accent(cx, e, &env);
    reactive::set_signal(cx, e.signals[Part::AccentColor as usize].get(), value);
    reactive::finish_value(cx, UNDEFINED)
}

/// Takes in an appearance set on the core (from Rust's `set_color_scheme`):
/// `colorScheme()` and `accentColor()` follow it without sending the root
/// prop back.
pub(crate) fn apply_appearance(cx: *mut JsContext, appearance: Appearance) -> Result<(), ()> {
    let e = env(cx);
    if e.appearance.replace(appearance) == appearance {
        return Ok(());
    }
    let env = current(cx);
    let color_scheme = string(cx, scheme(e, &env));
    let accent_color = accent(cx, e, &env);
    reactive::batch_with(cx, || {
        reactive::set_signal(
            cx,
            e.signals[Part::ColorScheme as usize].get(),
            color_scheme,
        );
        reactive::set_signal(
            cx,
            e.signals[Part::AccentColor as usize].get(),
            accent_color,
        );
    });
    let failed = reactive::finish_value(cx, UNDEFINED);
    // SAFETY: an inline tag check.
    if unsafe { qjs::JS_IsException(failed) } {
        Err(())
    } else {
        Ok(())
    }
}

/// Rust set `appearance` inside the synchronous call from JS running now
/// (`set_color_scheme`): its op goes with the call's turn, and
/// `colorScheme()` and `accentColor()` follow when the call returns
/// ([`show_appearance_set_in_call`]).
pub(crate) fn appearance_set_in_call(cx: *mut JsContext, appearance: Appearance) {
    env(cx).appearance_in_call.set(Some(appearance));
}

/// As a synchronous call from JS returns `value` (owned, or the
/// exception): an appearance Rust set in it shows in `colorScheme()` and
/// `accentColor()` now, as JS's `setColorScheme` shows its own, and what
/// read them runs (an error of theirs is the call's).
pub(crate) fn show_appearance_set_in_call(cx: *mut JsContext, value: JsValue) -> JsValue {
    let Some(appearance) = env(cx).appearance_in_call.take() else {
        return value;
    };
    if apply_appearance(cx, appearance).is_err() {
        // SAFETY: `value` is owned by the caller (`JS_EXCEPTION` is a no-op).
        unsafe { qjs::JS_FreeValue(cx, value) };
        return qjs::JS_EXCEPTION;
    }
    value
}

/// The system's accent in the shade of the appearance shown, as `#RRGGBB`;
/// `null` where the system reports none.
fn accent(cx: *mut JsContext, e: &Env, env: &Environment) -> JsValue {
    match env.accent_color {
        Some(color) => {
            let shade = match e.appearance.get().resolve(env.color_scheme) {
                ColorScheme::Light => color.light,
                ColorScheme::Dark => color.dark,
            };
            string(cx, &shade.to_hex())
        }
        None => qjs::JS_NULL,
    }
}

/// `"light"` / `"dark"` / `"system"`.
pub(crate) fn parse_appearance(name: &str) -> Option<Appearance> {
    match name {
        "system" => Some(Appearance::System),
        "light" => Some(Appearance::Light),
        "dark" => Some(Appearance::Dark),
        _ => None,
    }
}

/// `setColorScheme(scheme)`.
unsafe extern "C" fn set_color_scheme(
    cx: *mut JsContext,
    _this: JsValue,
    argc: c_int,
    argv: *mut JsValue,
) -> JsValue {
    let name = crate::dom::string_arg(cx, arg(argc, argv, 0)).unwrap_or_default();
    match parse_appearance(&name) {
        Some(appearance) => set_appearance(cx, appearance),
        // SAFETY: throws on a live context.
        None => unsafe {
            qjs::JS_ThrowTypeError(
                cx,
                c"setColorScheme: expected \"light\", \"dark\" or \"system\"".as_ptr(),
            )
        },
    }
}

/// `setFontScale(scale)`: a number above 0, or `"system"`.
unsafe extern "C" fn set_font_scale(
    cx: *mut JsContext,
    _this: JsValue,
    argc: c_int,
    argv: *mut JsValue,
) -> JsValue {
    let value = arg(argc, argv, 0);
    // SAFETY: inline tag checks, then a conversion of a number.
    let scale = unsafe {
        if qjs::JS_IsNumber(value) {
            let mut n = 0f64;
            qjs::JS_ToFloat64(cx, &mut n, value);
            // Checked as the f32 the core keeps: 1e300 is no scale.
            Some(n as f32)
                .filter(|s| s.is_finite() && *s > 0.0)
                .map(Some)
        } else if qjs::JS_IsString(value) {
            crate::dom::string_arg(cx, value)
                .filter(|name| name == "system")
                .map(|_| None)
        } else {
            None
        }
    };
    let Some(scale) = scale else {
        // SAFETY: throws on a live context.
        return unsafe {
            qjs::JS_ThrowTypeError(
                cx,
                c"setFontScale: expected a finite number above 0 or \"system\"".as_ptr(),
            )
        };
    };
    if let Some(scale) = scale {
        show_font_scale(cx, scale);
    }
    // The engine keeps it over what the platform reports, and gives the
    // core and JS the system's again for `"system"`.
    let op = nsh_core::Op::Rust(nsh_core::element::RustOp {
        call: 0,
        run: nsh_core::element::RustCall::Op(Box::new(move |_| {
            nsh_core::element::set_font_scale(scale);
            Ok(Box::new(()))
        })),
    });
    if let Err(err) = crate::dom::push_op(cx, op) {
        return err;
    }
    reactive::finish_value(cx, UNDEFINED)
}

/// Takes in what the platform reports: writes the parts that changed.
pub(crate) fn set_environment(cx: *mut JsContext, next: &Environment) -> Result<(), ()> {
    let e = env(cx);
    let previous = e.current.replace(Some(*next));
    let changed = |f: &dyn Fn(&Environment) -> bool| match &previous {
        Some(p) => !f(p),
        None => true,
    };
    let insets = |i: &nsh_core::Edges<nsh_core::Points>| {
        [
            (c"top", number(i.top.0)),
            (c"right", number(i.right.0)),
            (c"bottom", number(i.bottom.0)),
            (c"left", number(i.left.0)),
        ]
    };
    let mut writes: Vec<(Part, JsValue)> = Vec::new();
    if changed(&|p| p.window == next.window) {
        let (w, h) = (next.window.width.0, next.window.height.0);
        writes.push((
            Part::Window,
            object(cx, &[(c"width", number(w)), (c"height", number(h))]),
        ));
    }
    if changed(&|p| p.horizontal_size_class() == next.horizontal_size_class()) {
        writes.push((
            Part::HorizontalSizeClass,
            string(cx, next.horizontal_size_class().name()),
        ));
    }
    if changed(&|p| p.vertical_size_class() == next.vertical_size_class()) {
        writes.push((
            Part::VerticalSizeClass,
            string(cx, next.vertical_size_class().name()),
        ));
    }
    if changed(&|p| p.safe_area == next.safe_area) {
        writes.push((Part::SafeArea, object(cx, &insets(&next.safe_area))));
    }
    if changed(&|p| p.reserved_regions == next.reserved_regions) {
        writes.push((
            Part::ReservedRegions,
            reserved_regions(cx, &next.reserved_regions),
        ));
    }
    if changed(&|p| p.title_bar == next.title_bar) {
        let t = next.title_bar;
        writes.push((
            Part::TitleBar,
            object(
                cx,
                &[
                    (c"height", number(t.top.0)),
                    (c"left", number(t.left.0)),
                    (c"right", number(t.right.0)),
                ],
            ),
        ));
    }
    if changed(&|p| {
        p.keyboard_height == next.keyboard_height && p.keyboard_duration == next.keyboard_duration
    }) {
        writes.push((
            Part::Keyboard,
            object(
                cx,
                &[
                    (c"height", number(next.keyboard_height.0)),
                    (c"duration", number(next.keyboard_duration)),
                ],
            ),
        ));
    }
    if changed(&|p| p.color_scheme == next.color_scheme) {
        writes.push((Part::ColorScheme, string(cx, scheme(e, next))));
    }
    if changed(&|p| p.accent_color == next.accent_color && p.color_scheme == next.color_scheme) {
        writes.push((Part::AccentColor, accent(cx, e, next)));
    }
    if changed(&|p| p.font_scale == next.font_scale) {
        writes.push((Part::FontScale, number(next.font_scale)));
    }
    if changed(&|p| p.locale == next.locale) {
        writes.push((Part::Locale, string(cx, next.locale.as_str())));
    }
    if changed(&|p| p.locale_settings == next.locale_settings) {
        let settings = &next.locale_settings;
        let mut tags: Vec<JsValue> = settings
            .languages
            .iter()
            .map(|l| string(cx, l.as_str()))
            .collect();
        // SAFETY: the array takes the strings.
        let languages = unsafe { qjs::JS_NewArrayFrom(cx, tags.len() as c_int, tags.as_mut_ptr()) };
        let first_day_of_week = f32::from(settings.first_day_of_week.number());
        writes.push((
            Part::LocaleSettings,
            object(
                cx,
                &[
                    (c"languages", languages),
                    (c"timeZone", string(cx, settings.time_zone.as_str())),
                    (c"hourCycle", string(cx, settings.hour_cycle.name())),
                    (
                        c"shortDatePattern",
                        string(cx, settings.short_date_pattern.as_str()),
                    ),
                    (c"firstDayOfWeek", number(first_day_of_week)),
                    (
                        c"measurementSystem",
                        string(cx, settings.measurement_system.name()),
                    ),
                    (
                        c"temperatureUnit",
                        string(cx, settings.temperature_unit.name()),
                    ),
                ],
            ),
        ));
    }
    if changed(&|p| p.screen_reader == next.screen_reader) {
        writes.push((Part::ScreenReader, boolean(next.screen_reader)));
    }
    if changed(&|p| p.reduce_motion == next.reduce_motion) {
        writes.push((Part::ReduceMotion, boolean(next.reduce_motion)));
    }
    if changed(&|p| p.high_contrast == next.high_contrast) {
        writes.push((Part::HighContrast, boolean(next.high_contrast)));
    }
    if changed(&|p| p.bold_text == next.bold_text) {
        writes.push((Part::BoldText, boolean(next.bold_text)));
    }
    if changed(&|p| p.invert_colors == next.invert_colors) {
        writes.push((Part::InvertColors, boolean(next.invert_colors)));
    }
    if changed(&|p| p.system_gesture_insets == next.system_gesture_insets) {
        writes.push((
            Part::SystemGestureInsets,
            object(cx, &insets(&next.system_gesture_insets)),
        ));
    }
    if changed(&|p| p.pixel_ratio == next.pixel_ratio) {
        writes.push((Part::PixelRatio, number(next.pixel_ratio)));
    }
    if changed(&|p| p.lifecycle == next.lifecycle) {
        writes.push((Part::Lifecycle, string(cx, next.lifecycle.name())));
    }
    if changed(&|p| p.wake_count == next.wake_count) {
        writes.push((Part::WakeCount, number(next.wake_count as f32)));
    }
    if changed(&|p| p.network == next.network) {
        let network = &next.network;
        writes.push((
            Part::Network,
            object(
                cx,
                &[
                    (c"online", boolean(network.online())),
                    (c"kind", string(cx, network.kind.name())),
                    (c"expensive", boolean(network.expensive)),
                    (c"constrained", boolean(network.constrained)),
                    (c"cellularData", string(cx, network.cellular_data.name())),
                ],
            ),
        ));
    }
    if changed(&|p| p.shaders == next.shaders) {
        writes.push((Part::Shaders, boolean(next.shaders)));
    }
    if changed(&|p| p.window_state == next.window_state) {
        writes.push((
            Part::WindowState,
            crate::window::state_value(cx, next.window_state.as_ref()),
        ));
    }
    // The layout direction follows the user's language.
    // SAFETY: the state's renderer, by shared reference.
    unsafe { &(*crate::state::state(cx)).dom }.set_direction(next.rtl);
    reactive::batch_with(cx, || {
        for (part, value) in writes {
            reactive::set_signal(cx, e.signals[part as usize].get(), value);
        }
    });
    let failed = reactive::finish_value(cx, UNDEFINED);
    // SAFETY: an inline tag check.
    if unsafe { qjs::JS_IsException(failed) } {
        Err(())
    } else {
        Ok(())
    }
}

/// Takes in the displays the platform reports.
pub(crate) fn set_displays(cx: *mut JsContext, displays: &[Display]) -> Result<(), ()> {
    *env(cx).displays.borrow_mut() = displays.to_vec();
    let value = to_js(cx, &displays.to_vec());
    let state = current(cx).window_state;
    reactive::batch_with(cx, || {
        reactive::set_signal(cx, env(cx).signals[Part::Displays as usize].get(), value);
        // The windows' states name their displays: those objects change too.
        let main = crate::window::state_value(cx, state.as_ref());
        reactive::set_signal(cx, env(cx).signals[Part::WindowState as usize].get(), main);
        crate::window::displays_changed(cx);
    });
    let failed = reactive::finish_value(cx, UNDEFINED);
    // SAFETY: an inline tag check.
    if unsafe { qjs::JS_IsException(failed) } {
        Err(())
    } else {
        Ok(())
    }
}

/// Takes in whether the platform's performance monitor measures
/// (`fpsEnabled()`).
pub(crate) fn set_fps_enabled(cx: *mut JsContext, enabled: bool) -> Result<(), ()> {
    reactive::set_signal(
        cx,
        env(cx).signals[Part::Fps as usize].get(),
        boolean(enabled),
    );
    let failed = reactive::finish_value(cx, UNDEFINED);
    // SAFETY: an inline tag check.
    if unsafe { qjs::JS_IsException(failed) } {
        Err(())
    } else {
        Ok(())
    }
}

/// Takes in what the performance monitor measured last (`perfStats()`):
/// `None` while it does not measure.
pub(crate) fn set_perf_stats(
    cx: *mut JsContext,
    stats: Option<&nsh_core::platform::PerfStats>,
) -> Result<(), ()> {
    let value = stats.map_or(qjs::JS_NULL, |stats| to_js(cx, stats));
    reactive::set_signal(cx, env(cx).signals[Part::PerfStats as usize].get(), value);
    let failed = reactive::finish_value(cx, UNDEFINED);
    // SAFETY: an inline tag check.
    if unsafe { qjs::JS_IsException(failed) } {
        Err(())
    } else {
        Ok(())
    }
}

/// Takes in what the user last gave the surface input with
/// (`inputModality()`).
pub(crate) fn set_input_modality(
    cx: *mut JsContext,
    modality: nsh_core::platform::InputModality,
) -> Result<(), ()> {
    let name = match modality {
        nsh_core::platform::InputModality::Keyboard => "keyboard",
        nsh_core::platform::InputModality::Pointer => "pointer",
    };
    let value = string(cx, name);
    reactive::set_signal(
        cx,
        env(cx).signals[Part::InputModality as usize].get(),
        value,
    );
    let failed = reactive::finish_value(cx, UNDEFINED);
    // SAFETY: an inline tag check.
    if unsafe { qjs::JS_IsException(failed) } {
        Err(())
    } else {
        Ok(())
    }
}

/// `value` as JS (owned): what Rust's conversion makes of it, `undefined`
/// when it fails (it does not for the environment's plain objects).
pub(crate) fn to_js<T: nsh_core::element::JsValue>(cx: *mut JsContext, value: &T) -> JsValue {
    let host = crate::classes::host_outside_calls(cx);
    let converted = value
        .to_js(&host)
        .map(|v| crate::classes::from_raw(v.into_raw()));
    host.clear_pending();
    converted.unwrap_or(UNDEFINED)
}

fn accessor(cx: *mut JsContext, part: Part) -> JsValue {
    // SAFETY: a dup of an accessor the environment owns.
    unsafe { qjs::JS_DupValue(cx, env(cx).accessors[part as usize].get()) }
}

/// The displays the platform reported last.
pub(crate) fn display_list(cx: *mut JsContext) -> Vec<Display> {
    env(cx).displays.borrow().clone()
}

/// `displays()` (`nsh/desktop`): the displays (owned).
pub(crate) fn displays(cx: *mut JsContext) -> JsValue {
    accessor(cx, Part::Displays)
}

pub(crate) fn current(cx: *mut JsContext) -> Environment {
    (*env(cx).current.borrow()).unwrap_or_default()
}

/// The user's locale and preferred languages, read so that what reads them
/// (`nsh/i18n`'s `t`) runs again when they change.
pub(crate) fn tracked_languages(
    cx: *mut JsContext,
) -> (nsh_core::platform::Locale, nsh_core::platform::Languages) {
    for part in [Part::Locale, Part::LocaleSettings] {
        let accessor = env(cx).accessors[part as usize].get();
        // SAFETY: calling the accessor reads (and tracks) the signal; its
        // value is freed at once.
        unsafe {
            let value = qjs::JS_Call(cx, accessor, UNDEFINED, 0, ptr::null_mut());
            qjs::JS_FreeValue(cx, value);
        }
    }
    let current = current(cx);
    (current.locale, current.locale_settings.languages)
}

/// Shows the app in `locale` at once (`setLocale`): `locale()`, `t` and
/// `Intl` read it from now on; the engine keeps it in the environment it
/// reports after.
pub(crate) fn show_locale(cx: *mut JsContext, locale: nsh_core::platform::Locale) {
    let e = env(cx);
    let mut current = e.current.borrow_mut();
    let mut next = current.unwrap_or_default();
    if next.locale == locale {
        return;
    }
    // `localeSettings()` follows when the engine reports it.
    next.locale = locale;
    next.locale_settings.languages = next.locale_settings.languages.preferring(locale);
    *current = Some(next);
    drop(current);
    reactive::set_signal(
        cx,
        e.signals[Part::Locale as usize].get(),
        string(cx, locale.as_str()),
    );
}

/// Shows the app's text at `scale` at once (`setFontScale`):
/// `fontScale()` reads it from now on; the engine keeps it in the
/// environment it reports after.
fn show_font_scale(cx: *mut JsContext, scale: f32) {
    let e = env(cx);
    let mut current = e.current.borrow_mut();
    let mut next = current.unwrap_or_default();
    if next.font_scale == scale {
        return;
    }
    next.font_scale = scale;
    *current = Some(next);
    drop(current);
    reactive::set_signal(cx, e.signals[Part::FontScale as usize].get(), number(scale));
}

/// The user's locale (`Intl`'s default), read where it is used: a change
/// applies to what is formatted next.
pub(crate) fn locale(cx: *mut JsContext) -> nsh_core::platform::Locale {
    current(cx).locale
}

/// The device's time zone (`Intl`'s default, `localeSettings().timeZone`),
/// read where it is used as the locale is; `None` until the platform
/// reports one.
pub(crate) fn time_zone(cx: *mut JsContext) -> Option<nsh_core::platform::TimeZone> {
    env(cx)
        .current
        .borrow()
        .as_ref()
        .map(|e| e.locale_settings.time_zone)
}

/// `safeAreaInsets()`: the insets of the nearest screen or modal (an
/// accessor).
unsafe extern "C" fn safe_area_insets(
    cx: *mut JsContext,
    _this: JsValue,
    _argc: c_int,
    _argv: *mut JsValue,
) -> JsValue {
    let insets = env(cx).insets.get();
    // SAFETY: calling the context reads its nearest value.
    unsafe { qjs::JS_Call(cx, insets, UNDEFINED, 0, ptr::null_mut()) }
}

/// The insets context (borrowed), which screens and modals provide.
pub(crate) fn insets_context(cx: *mut JsContext) -> JsValue {
    env(cx).insets.get()
}

/// The values registries re-export as they are (`Registry::reexport`):
/// the environment's accessors and hooks the UI sets export.
pub(crate) const REEXPORTS: &[Item] = &[
    (
        "safeArea",
        Export::Value(|cx| accessor(cx, Part::SafeArea)),
        Ts::value(
            "Insets of the surface not covered by system UI (notch, home indicator,\ntitle bar), in points (reactive).",
            "Accessor<Edges>",
        ),
    ),
    (
        "keyboardFrame",
        Export::Value(|cx| accessor(cx, Part::Keyboard)),
        Ts::value(
            "Height of the software keyboard over the surface (0 when hidden) and the\nduration of its animation in milliseconds (reactive).",
            "Accessor<{ height: number; duration: number }>",
        ),
    ),
    (
        "safeAreaInsets",
        Export::Function(safe_area_insets, 0),
        Ts::function(
            "Insets not covered by system UI or headers where this component renders:\nthe surface's safe area, a dialog's, or a page's (below its header).",
            &["(): Accessor<Edges>"],
        ),
    ),
    (
        "nextTick",
        Export::Function(crate::standard::process::next_tick, 1),
        Ts::function(
            "Calls `callback` with `args` as a JS job, after the current one and before timers.",
            &["<A extends unknown[]>(callback: (...args: A) => void, ...args: A): void"],
        ),
    ),
];

/// The host elements a UI set exports (`Registry::native_values`):
/// `nsh/base`'s `Input`, a base component the platforms make natively.
pub(crate) const ELEMENTS: &[Item] = &[(
    "Input",
    Export::Value(|cx| crate::dom::host_component(cx, "input", true)),
    Ts::function(
        "A native text input (UITextField / UITextView, EditText); `ref` has\n`focus()`, `blur()`, `setSelection(start, end)`, `insertText(text)` and
`commitComposition()`.",
        &["(props: InputProps): JSX.Element"],
    ),
)];

/// Whether `name` is one of the environment / navigation / base-element re-exports
/// handled directly by [`reexport`].
pub(crate) fn has_reexport(name: &str) -> bool {
    REEXPORTS
        .iter()
        .chain(ELEMENTS)
        .chain(crate::navigation::EXPORTS)
        .any(|(n, ..)| *n == name)
}

/// Value `name` a registry re-exports or names as native
/// (`Registry::native_values`): [`REEXPORTS`], [`ELEMENTS`] and
/// navigation's.
pub(crate) fn reexport(cx: *mut JsContext, name: &str) -> JsValue {
    let item = REEXPORTS
        .iter()
        .chain(ELEMENTS)
        .chain(crate::navigation::EXPORTS)
        .find(|(n, ..)| *n == name);
    match item {
        Some((n, Export::Function(f, length), _)) => {
            let cname = std::ffi::CString::new(*n).unwrap_or_default();
            reactive::new_function(cx, &cname, *f, *length)
        }
        Some((_, Export::Value(make), _)) => make(cx),
        None => {
            let message =
                std::ffi::CString::new(format!("nsh: the runtime has no native `{name}`"))
                    .unwrap_or_default();
            // SAFETY: throws on a live context.
            unsafe { qjs::JS_ThrowReferenceError(cx, c"%s".as_ptr(), message.as_ptr()) }
        }
    }
}

// --- nsh/device ---------------------------------------------------------------------

/// The OS version as a string: `"17.5"` (iOS, desktops), the API level on
/// Android (`"35"`), `"0.0"` on the web.
fn os_version(env: &Environment) -> String {
    let (major, minor) = env.os_version;
    if env.os == Os::Android {
        major.to_string()
    } else {
        format!("{major}.{minor}")
    }
}

/// `platform.idiom`: `"terminal"` in a terminal, else `"desktop"` exactly
/// where desktop behavior applies
/// ([`nsh_core::platform::Idiom::reported_on`]).
fn idiom(env: &Environment) -> &'static str {
    match env.reported_idiom() {
        Idiom::Phone => "phone",
        Idiom::Pad => "pad",
        Idiom::Mac => "mac",
        Idiom::Tv => "tv",
        Idiom::Desktop => "desktop",
        Idiom::Terminal => "terminal",
    }
}

/// `platform`: the OS and form factor, constant while the app runs.
fn platform(cx: *mut JsContext) -> JsValue {
    let e = current(cx);
    let select = reactive::new_function(cx, c"select", platform_select, 1);
    object(
        cx,
        &[
            (c"name", string(cx, e.platform_name())),
            (c"os", string(cx, e.os.name())),
            (c"version", string(cx, &os_version(&e))),
            (c"idiom", string(cx, idiom(&e))),
            (c"desktop", boolean(e.desktop())),
            (c"tv", boolean(e.tv())),
            (c"catalyst", boolean(e.os.is_catalyst())),
            (c"select", select),
        ],
    )
}

/// `platform.select(spec)`: this platform's name (when built outside NSH),
/// else its OS, else `tv` (on a TV), else `mobile` / `desktop`, else
/// `native` (not on the web), else `default`.
unsafe extern "C" fn platform_select(
    cx: *mut JsContext,
    _this: JsValue,
    argc: c_int,
    argv: *mut JsValue,
) -> JsValue {
    let spec = arg(argc, argv, 0);
    // SAFETY: an inline check, then property reads of a live object.
    if !unsafe { qjs::JS_IsObject(spec) } {
        return UNDEFINED;
    }
    let env = current(cx);
    let kind = if env.desktop() { "desktop" } else { "mobile" };
    let external = env.platform.filter(|&name| name != env.os.name());
    let rest = [env.os.name(), "tv", kind, "native", "default"];
    for key in external
        .into_iter()
        .chain(rest)
        .filter(|k| *k != "native" || env.os != Os::Web)
        .filter(|k| *k != "tv" || env.tv())
    {
        let Ok(key) = std::ffi::CString::new(key) else {
            continue;
        };
        let v = unsafe { qjs::JS_GetPropertyStr(cx, spec, key.as_ptr()) };
        if !unsafe { qjs::JS_IsUndefined(v) } {
            return v;
        }
    }
    UNDEFINED
}

/// The exports of `nsh/device`.
pub(crate) const DEVICE_EXPORTS: &[Item] = &[
    (
        "horizontalSizeClass",
        Export::Value(|cx| accessor(cx, Part::HorizontalSizeClass)),
        Ts::value(
            "Horizontal space (reactive): UIKit's trait on iOS; elsewhere compact below 600pt of window width, regular at 600pt and above.",
            "Accessor<SizeClass>",
        ),
    ),
    (
        "verticalSizeClass",
        Export::Value(|cx| accessor(cx, Part::VerticalSizeClass)),
        Ts::value(
            "Vertical space (reactive): UIKit's trait on iOS; elsewhere compact below 600pt of window height, regular at 600pt and above.",
            "Accessor<SizeClass>",
        ),
    ),
    (
        "reservedRegions",
        Export::Value(|cx| accessor(cx, Part::ReservedRegions)),
        Ts::value(
            "The parts of the surface the device reserves inside the safe area, in\nthe surface's points (reactive): the fold of a partly folded display\n(`\"division\"`, iPhone Duo's inner display while it is partly open), a\ncamera that shows through it (`\"occlusion\"`). Keep what matters clear of\nthem, with small adjustments rather than a new layout; the system's own\ncontrols (alerts, menus, sheets) move by themselves. Empty where the\nplatform reports none.",
            "Accessor<readonly ReservedRegion[]>",
        ),
    ),
    (
        "windowSize",
        Export::Value(|cx| accessor(cx, Part::Window)),
        Ts::value(
            "Size of the surface in points (reactive).",
            "Accessor<Size>",
        ),
    ),
    (
        "colorScheme",
        Export::Value(color_scheme_export),
        Ts::value(
            "The appearance shown (reactive): the system's, unless the app set its\nown (`nsh.json` `\"appearance\"`, `setColorScheme`). In a `ThemeScope`\nwith an appearance, the scope's.",
            "Accessor<\"light\" | \"dark\">",
        ),
    ),
    (
        "accentColor",
        Export::Value(|cx| accessor(cx, Part::AccentColor)),
        Ts::value(
            "The accent color the user chose in the system's settings, as `#RRGGBB`\nin the shade of the appearance shown (reactive): macOS's accent color,\nWindows' accent color, the desktop portal's `accent-color`, Android's\ndynamic colors, a browser's `AccentColor`. `null` where the system has\nnone (iOS, the terminal) or does not say.",
            "Accessor<string | null>",
        ),
    ),
    (
        "setColorScheme",
        Export::Function(set_color_scheme, 1),
        Ts::function(
            "Shows the app in `scheme` whatever the system's appearance, at once:\n`colorScheme()`, `dark:` classes, the components' theme and the\nplatform's controls (alerts, the status bar's default style) follow it;\n`\"system\"` follows the system again. `nsh.json` `\"appearance\"` sets it\nfrom the start.",
            &["(scheme: \"light\" | \"dark\" | \"system\"): void"],
        ),
    ),
    (
        "fpsEnabled",
        Export::Value(|cx| accessor(cx, Part::Fps)),
        Ts::value(
            "Whether the performance monitor measures (reactive): on with `--fps`,\n`NSH_FPS=1` or `setFpsEnabled(true)` where the platform has one.",
            "Accessor<boolean>",
        ),
    ),
    (
        "perfStats",
        Export::Value(|cx| accessor(cx, Part::PerfStats)),
        Ts::value(
            "What the performance monitor measured over the last second (reactive):\nits frame rate and more, read once a second while it measures\n(`fpsEnabled()`), `null` while it does not and until its first second.",
            "Accessor<PerfStats | null>",
        ),
    ),
    (
        "inputModality",
        Export::Value(|cx| accessor(cx, Part::InputModality)),
        Ts::value(
            "What the user last gave the surface input with (reactive): `\"keyboard\"`\nafter a key that is not a modifier alone, `\"pointer\"` after a mouse\nbutton, a pen or a finger went down, `null` before either; the input\n`focus-visible:` follows. The platform reports each input before it acts\non it, so a handler reads the input that caused its event: a menu that\ncloses on a choice gives the focus back to its trigger when the keyboard\nchose, and where the app wants it when a pointer did. On phones and\ntablets a finger is a pointer and a hardware keyboard's keys are the\nkeyboard; whether an on-screen keyboard's keys count is the platform's\n(a browser counts every `keydown`).",
            "Accessor<\"keyboard\" | \"pointer\" | null>",
        ),
    ),
    (
        "fontScale",
        Export::Value(|cx| accessor(cx, Part::FontScale)),
        Ts::value(
            "The user's preferred text size relative to the default (reactive):\nthe system's, unless the embedding app set its own; the app's own while\nit sets one (`setFontScale`).",
            "Accessor<number>",
        ),
    ),
    (
        "setFontScale",
        Export::Function(set_font_scale, 1),
        Ts::function(
            "Shows the app's text at `scale` times its size whatever the user's text\nsize, at once: `fontScale()` reads it and every text that allows font\nscaling is laid out again, as when the user changes the setting; lengths\nand `rem` stay as they are. It holds when the system's setting changes\nand over an embedding app's text size; `\"system\"` follows them again.\nA desktop app gives its users a text size of its own with it. A scale\nthat is not a finite number above 0 throws a `TypeError`.",
            &["(scale: number | \"system\"): void"],
        ),
    ),
    (
        "pixelRatio",
        Export::Value(|cx| accessor(cx, Part::PixelRatio)),
        Ts::value(
            "Device pixels per point (reactive): it changes when the window moves to\na screen of another density. A length on whole device pixels is\n`Math.round(x * pixelRatio()) / pixelRatio()`.",
            "Accessor<number>",
        ),
    ),
    (
        "locale",
        Export::Value(|cx| accessor(cx, Part::Locale)),
        Ts::value(
            "The user's locale as a BCP 47 tag (`\"en-US\"`, `\"zh-Hans-CN\"`), which\n`Intl` formats for by default (reactive): the system's, unless the\nembedding app set its own. `Intl` formats a language other than English\nonly when the app carries its data (`nsh.json` `locales`, or its\ntranslations); otherwise it falls back to `en-US`, and\n`resolvedOptions().locale` tells which one it used.",
            "Accessor<string>",
        ),
    ),
    (
        "localeSettings",
        Export::Value(|cx| accessor(cx, Part::LocaleSettings)),
        Ts::value(
            "The user's locale settings beside the locale (reactive): the preferred\nlanguages, the device's time zone and the regional preferences, the\nsystem's settings, which change together. Their names and values are\n`Intl`'s, so they pass into its options as they are\n(`new Intl.DateTimeFormat(locale(), { timeZone, hourCycle })`). Read the\none a view shows in a `computed` to follow only it. In headless tests they\nare the locale's (it alone as the languages, its region's preferences)\nin UTC, unless `open` sets `localeSettings`.",
            "Accessor<LocaleSettings>",
        ),
    ),
    (
        "lifecycle",
        Export::Value(|cx| accessor(cx, Part::Lifecycle)),
        Ts::value(
            "Whether the app is in use (reactive): `\"active\"` in the foreground,\n`\"inactive\"` while visible without the focus (another app or window has\nit, or the system shows something over it), `\"background\"` while not\nvisible (in the background, minimized or hidden). An embedded app\nfollows the embedding app's.",
            "Accessor<\"active\" | \"inactive\" | \"background\">",
        ),
    ),
    (
        "wakeCount",
        Export::Value(|cx| accessor(cx, Part::WakeCount)),
        Ts::value(
            "How many times the system woke from sleep while the app ran, 0 until\nthe first wake (reactive): an effect that reads it runs again after each\nwake. A sleep may leave `lifecycle()` as it was (a laptop's lid closed\nand opened with the app in front), while network connections and timers\ndid not live through it: check or open them again there. macOS, Windows\nand Linux count wakes; on iOS and Android a sleeping device takes the\napp to the background, which `lifecycle()` reports.",
            "Accessor<number>",
        ),
    ),
    (
        "network",
        Export::Value(|cx| accessor(cx, Part::Network)),
        Ts::value(
            "How the device reaches the network now (reactive): whether it is\n`online`, the `kind` of link its default route takes, whether that link\nis `expensive` or `constrained` (Low Data Mode, Data Saver), and on iOS\nwhether the user lets the app use cellular data (`cellularData`). An\neffect that reads it runs again when the route changes: a request that\nfailed offline waits for `online` and tries again at once, one refused\nwhile `cellularData` is `\"restricted\"` points the user to the system's\nsettings. iOS and macOS follow the system's path monitor, Android its\ndefault network, the web `navigator.onLine` and `navigator.connection`;\nelsewhere `kind` stays `\"unknown\"`, which counts as online.",
            "Accessor<NetworkState>",
        ),
    ),
    (
        "platform",
        Export::Value(platform),
        Ts::value(
            "The platform the app runs on, constant while it runs.",
            "PlatformInfo",
        ),
    ),
    (
        "shadersAvailable",
        Export::Value(|cx| accessor(cx, Part::Shaders)),
        Ts::value(
            "Whether the platform draws shader views (`Shader`, `ShaderEffect`,\n`ShaderTransition`, `ScreenEffect`, `ScreenTransition`) (reactive).\n`false` where the platform was built without a renderer or draws in a\nterminal's cells; elsewhere `true` until the first shader mounts on a\nmachine without a GPU (WebGL 2 in a browser), when it turns `false` for\ngood. Show a shader while it holds and the app's own drawing (a `Canvas`,\nan image) otherwise.",
            "Accessor<boolean>",
        ),
    ),
    (
        "systemGestureInsets",
        Export::Value(|cx| accessor(cx, Part::SystemGestureInsets)),
        Ts::value(
            "Insets reserved for OS edge swipe / navigation gestures, in points\n(reactive): Android's `WindowInsets.Type.systemGestures()`, iOS's\nsafe/edge gesture insets, and zero on desktops and web.",
            "Accessor<Edges>",
        ),
    ),
];

/// `nsh/device`'s types.
pub(crate) const DEVICE_TYPES: &str = r#"/** Space available along one axis of the surface. */
export type SizeClass = "compact" | "regular";

/** A part of the surface the device reserves (`reservedRegions()`). */
export interface ReservedRegion {
  /** What it asks of the content in it: `"occlusion"`, something covers it
   * (a camera); `"division"`, the display divides there (a fold), so keep
   * content on either side of it. */
  readonly kind: "occlusion" | "division";
  /** Where it is, in the surface's points (as layout places views), with
   * the margin interactive content keeps from it. */
  readonly bounds: Bounds;
}

export interface PlatformSelectSpec<T> {
  ios?: T;
  android?: T;
  macos?: T;
  windows?: T;
  linux?: T;
  web?: T;
  /** A native Tizen app (`platform.os` is `"tizen"`, a TV); a Tizen web
   * app (`.wgt`) looks for `web`. */
  tizen?: T;
  /** Where `platform.tv` is true: the TV idiom, on any OS (Android TV, a
   * TV's browser); looked up after the OS's own key, before `mobile`. */
  tv?: T;
  /** Where `platform.desktop` is false: iOS (Mac Catalyst included),
   * Android, browsers in the phone or tablet idiom, and TVs (Tizen
   * included). */
  mobile?: T;
  /** Where `platform.desktop` is true: macOS, Windows, Linux, browsers in
   * the desktop idiom, and terminals. */
  desktop?: T;
  /** Every platform but the web. */
  native?: T;
  default?: T;
  /** A platform built outside NSH, by its `platform.name` (`"miniprogram"`, ...). */
  [platform: string]: T | undefined;
}

/** What the performance monitor measured over the last second
 * (`perfStats()`). */
export interface PerfStats {
  /** Frames shown per second: display refreshes in which the app changed
   * something. An idle app reads low, which is not slowness. */
  readonly fps: number;
  /** The rate the display refreshes at (Hz), once the monitor saw it
   * refresh. */
  readonly refreshRate: number | null;
  /** The share of recent frames that took longer than one refresh, from 0
   * to 1 (`0.05` is 5%), as Rust's `dropped` (a `Percentage`) reads it. */
  readonly dropped: number;
  /** Memory the process owns, in bytes: the physical footprint on Apple
   * platforms (Activity Monitor's Memory column), the resident set
   * elsewhere; `null` where the platform does not say, and on the web. */
  readonly memory: number | null;
}

/** The kind of link the device's default route takes (`network().kind`):
 * `"none"` offline, `"unknown"` where the platform does not say. */
export type NetworkKind = "unknown" | "none" | "wifi" | "cellular" | "wired" | "other";

/** Whether the user lets the app use cellular data
 * (`network().cellularData`): iOS's `CTCellularData`. `"unknown"` until the
 * user decides (the first launch on a device that asks for wireless data)
 * and on every platform but iOS; `"restricted"` while the user keeps
 * cellular data (or, where the system asks for wireless data, all data)
 * from the app, which only the system's settings change. */
export type CellularDataState = "unknown" | "restricted" | "notRestricted";

/** How the device reaches the network (`network()`). */
export interface NetworkState {
  /** A route to the network exists: false only when the platform knows
   * there is none (`kind` `"none"`). */
  readonly online: boolean;
  /** The kind of link the default route takes. */
  readonly kind: NetworkKind;
  /** The link costs the user: cellular data, a phone's hotspot, a metered
   * network. */
  readonly expensive: boolean;
  /** The user asked to use less data on this link: Low Data Mode (iOS,
   * macOS), Data Saver (Android), the browser's `saveData`. */
  readonly constrained: boolean;
  /** Whether the user lets the app use cellular data (iOS). */
  readonly cellularData: CellularDataState;
}

/** The user's locale settings beside the locale (`localeSettings()`). */
export interface LocaleSettings {
  /** The preferred languages as BCP 47 tags, most preferred first: the
   * system's list (`["de-DE", "en-US"]`), with the embedding app's own
   * language first when it sets one. Show the app's text in the first it
   * has, the others are its fallbacks. */
  readonly languages: readonly string[];
  /** The device's time zone as the system names it: an IANA name
   * (`"Europe/Berlin"`, `"America/New_York"`), `"UTC"`, or an offset zone
   * where the system has one (`"GMT+01:00"` on Android). It changes with the
   * system's setting, as the user travels; `Intl` formats local time in it. */
  readonly timeZone: string;
  /** 12- or 24-hour time, as `Intl` names its hour cycles: `"h12"`
   * (`12:30 PM`), `"h23"` (`00:30`), and the rarer `"h11"` (`0:30 PM`) and
   * `"h24"` (`24:30`). The system's setting, else the region's; pass it as
   * `Intl.DateTimeFormat`'s `hourCycle` to write times as the user reads
   * them. `TimeField`'s and `DatePicker`'s `hourCycle` is `"h12"` for
   * `"h11"` and `"h12"`, `"h23"` for the others. */
  readonly hourCycle: "h11" | "h12" | "h23" | "h24";
  /** How the user writes a short date, as an ICU / CLDR date pattern
   * (Unicode TR 35's field letters: `"M/d/yy"`, `"dd.MM.y"`, `"y-MM-dd"`;
   * text in single quotes is literal). The system's short date format with
   * the user's change to it, on macOS, iOS, Windows and Android; the
   * region's elsewhere (CLDR's for common languages, else `"y-MM-dd"`).
   * Use it to write dates in the order and form the user set, which
   * `Intl`'s `dateStyle: "short"` (the locale's own) does not follow. */
  readonly shortDatePattern: string;
  /** The day weeks start on, as ISO 8601 numbers days (and `Intl.Locale`'s
   * `firstDay`): 1 for Monday to 7 for Sunday. A calendar's first column.
   * The system's setting, else the region's (7 in the US, 1 in Germany).
   * `Calendar`'s and `DatePicker`'s `firstDayOfWeek` count from 0 for
   * Sunday: pass `firstDayOfWeek % 7`. */
  readonly firstDayOfWeek: 1 | 2 | 3 | 4 | 5 | 6 | 7;
  /** The units of lengths, weights and volumes: `"metric"`, `"us"` (feet,
   * miles, pounds, gallons) or `"uk"` (metric, with miles and pints). The
   * system's setting, else the region's. */
  readonly measurementSystem: "metric" | "us" | "uk";
  /** The unit of temperatures: `"celsius"` or `"fahrenheit"`. The system's
   * setting, else the region's. */
  readonly temperatureUnit: "celsius" | "fahrenheit";
}

export interface PlatformInfo {
  /** The platform the app runs on: the OS's name on NSH's own platforms
   * (`"ios"`, `"android"`, `"macos"`, `"windows"`, `"linux"`, `"web"`,
   * `"tizen"`), or
   * the name of a platform built outside NSH (`"miniprogram"`), whose OS is
   * `os`: handle a name you do not know. */
  readonly name: OS | (string & {});
  /** The operating system (`"ios"`, `"android"`, `"macos"`, `"windows"`,
   * `"linux"`, `"web"`, `"tizen"`). A native Tizen app is `"tizen"`, in
   * the TV idiom; a Tizen web app (`.wgt`) is `"web"`, a TV by what its
   * page tells the player. */
  readonly os: OS;
  /** iOS and desktops: the OS version (`"17.5"`); Android: the API level
   * (`"35"`); the web: `"0.0"`. */
  readonly version: string;
  /** The kind of device. `"terminal"` in a terminal: drawn on a grid of
   * character cells, with desktop behavior (`desktop` true; `os` is still
   * the machine's). Elsewhere `"desktop"` exactly where `desktop` is true,
   * else the idiom the system reports: `"phone"`, `"pad"`, `"tv"` (on any
   * OS: `tv` is true), and `"mac"`, UIKit's Mac idiom under Mac Catalyst (a
   * mobile idiom). */
  readonly idiom: "phone" | "pad" | "mac" | "tv" | "desktop" | "terminal";
  /** Desktop behavior applies, NSH's one definition of desktop: macOS,
   * Windows, Linux, browsers in the desktop idiom (a mouse and a wide
   * viewport), and terminals; never a TV. `desktop={{…}}` props and
   * `select({ desktop })` follow it. Mac Catalyst runs the iOS backend and
   * is mobile. `nsh/desktop`'s `isAvailable` is narrower: its window and
   * menu APIs work on the desktop OSes, not in browsers. */
  readonly desktop: boolean;
  /** The app runs on a TV: the TV idiom (`idiom` is `"tv"`), on any OS
   * (Android TV, Tizen, a TV's browser, whose page says so). `tv={{…}}` props and
   * `select({ tv })` follow it. A TV is not a desktop (`desktop` is false),
   * so the rest behaves as on mobile. */
  readonly tv: boolean;
  /** The app runs under Mac Catalyst, in the Mac or the iPad idiom
   * (`os` is `"ios"`, `desktop` false). */
  readonly catalyst: boolean;
  /** The value for this platform: its `name` (`"miniprogram"`, ...),
   * else its OS (`ios`, `macos`, `web`, `tizen`, ...), else `tv` on a TV
   * (`platform.tv`), else `desktop` / `mobile` (by `platform.desktop`),
   * else `native` (not on the web), else `default`. */
  select<T>(spec: PlatformSelectSpec<T>): T | undefined;
}
"#;

// --- nsh/accessibility --------------------------------------------------------------

/// The exports of `nsh/accessibility` (with the runtime registry's).
pub(crate) const ACCESSIBILITY_EXPORTS: &[Item] = &[
    (
        "reduceMotion",
        Export::Value(|cx| accessor(cx, Part::ReduceMotion)),
        Ts::value(
            "Whether the user asked for less motion (reactive; also `motion-reduce:`).",
            "Accessor<boolean>",
        ),
    ),
    (
        "screenReaderEnabled",
        Export::Value(|cx| accessor(cx, Part::ScreenReader)),
        Ts::value(
            "Whether a screen reader (VoiceOver, TalkBack, Narrator, NVDA) runs (reactive). On Windows it follows the system's screen reader flag (`SPI_GETSCREENREADER`), which Narrator, NVDA and JAWS set; an assistive tool that only reads UI Automation without setting it is not counted.",
            "Accessor<boolean>",
        ),
    ),
    (
        "highContrast",
        Export::Value(|cx| accessor(cx, Part::HighContrast)),
        Ts::value(
            "Whether the user asked for higher visual contrast (reactive): macOS\nIncrease Contrast, Windows High Contrast, Linux XDG portal contrast, iOS\nDarker System Colors, Android high text contrast, web\n`prefers-contrast: more`.",
            "Accessor<boolean>",
        ),
    ),
    (
        "boldText",
        Export::Value(|cx| accessor(cx, Part::BoldText)),
        Ts::value(
            "Whether the user asked for bolder text (reactive): iOS Bold Text,\nAndroid `fontWeightAdjustment > 0`.",
            "Accessor<boolean>",
        ),
    ),
    (
        "invertColors",
        Export::Value(|cx| accessor(cx, Part::InvertColors)),
        Ts::value(
            "Whether display color inversion is enabled (reactive): macOS Invert\nColors, Windows inverted color filter, iOS Invert Colors, Android\ndisplay inversion, web `inverted-colors: inverted`.",
            "Accessor<boolean>",
        ),
    ),
];

#[cfg(test)]
mod tests;

//! Floating windows for [`DockArea`](super::DockArea):
//! - **Native Desktop Host:** opens real OS windows via
//!   [`nsh_core::element::desktop::window`] directly inside `DockArea` so every
//!   panel's `RenderSlot` keeps the same `host: NodeId` (zero unmount, full
//!   state and `ScreenScope` preservation).
//! - **Inline Fake Window Host:** renders z-ordered, draggable, 8-way
//!   resizable, maximizable, closable floating frames inside the `DockArea`
//!   surface on Web, Mobile, Terminal fallback, or when `mode: "inline"` is
//!   requested.
//! - **Option A Tear-Off Ghost Preview:** renders a translucent preview
//!   following the pointer across monitors (desktop) or in-surface (inline)
//!   before materializing the floating window on drop.

use std::{fmt, rc::Rc};

use nsh_core::{
    Cursor,
    desktop::{
        Display, DisplayId, TitleBarOptions, TitleBarStyle, WindowAttributes, WindowCloseCause,
        WindowFrame, WindowFrameStyle, WindowKind, WindowLevel, WindowMode, WindowPlacement,
        WindowPosition,
    },
    element::{
        Callback, JsHost, JsIn, JsKind, JsObject, JsOwned, JsValue, PropEnum, PropError, TsTypes,
        desktop::{self, OpenChange, WindowRef},
    },
    geometry::{Bounds, Edges, Point, Points, Size, point, px, size},
    prelude::*,
};

use super::{
    coordinator::{
        self, ActiveDragPreview, SurfaceId, SurfaceRegistration, clamp_inline_bounds,
        display_id_to_string, parse_display_id,
    },
    dock_area::{
        AreaCx, DockTarget, DockTitleBarOptions, SurfaceTitleBarContext, drag_preview_for_surface,
        node_view,
    },
    layout::PanelId,
    state::DockPlacement,
    tab_group::{DRAG_SLOP, drop_indicator_for_surface, drop_line_for_surface},
};

/// Default tear-off distance outside dock/window bounds, in points.
pub(crate) const DEFAULT_TEAR_OFF_THRESHOLD: Points = px(28.0);
/// Default size of a newly detached floating window.
pub(crate) const DEFAULT_FLOATING_SIZE: Size<Points> = size(px(640.0), px(480.0));
/// Default minimum size of a floating window.
pub(crate) const DEFAULT_FLOATING_MIN_SIZE: Size<Points> = size(px(260.0), px(180.0));
/// Default hidden titlebar height for detached floating windows.
pub(crate) const DEFAULT_FLOATING_HEADER_HEIGHT: Points = px(32.0);
/// Edge thickness for inline fake window resize bands.
const RESIZE_EDGE_THICKNESS: Points = px(6.0);
/// Corner box size for inline fake window diagonal resize bands.
const RESIZE_CORNER_SIZE: Points = px(10.0);
/// Enlarged touch hit slop on touchscreens for inline resize handles.
const RESIZE_TOUCH_SLOP: Points = px(10.0);

// --- Public Contract B Types ------------------------------------------------

/// How detached floating windows are hosted (`"auto"` default).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PropEnum)]
pub enum DockFloatingMode {
    /// Real OS windows on desktop when permitted, inline fake windows on
    /// Web/Mobile/Terminal or when desktop window creation is unavailable.
    #[default]
    Auto,
    /// Prefer real OS windows (falls back to inline with a warning if
    /// native windows cannot be opened).
    Native,
    /// Always render in-surface fake windows inside the `DockArea`.
    Inline,
}

/// Resolved runtime floating host mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EffectiveFloatingMode {
    Native,
    Inline,
}

/// Hidden titlebar insets reported to `renderFloatingHeader(win)` and
/// `windowOptions(win)` (compatible with both `{ height, left, right }` and
/// `{ top, left, right }`).
#[derive(Clone, Copy, Debug, Default, PartialEq, JsObject)]
#[non_exhaustive]
pub struct DockTitleBarInsets {
    /// Height of the hidden title bar area, in points.
    pub height: Points,
    /// Same as `height`, provided for edge-based layouts.
    pub top: Points,
    /// Width occupied by leading native window controls (macOS traffic lights).
    pub left: Points,
    /// Width occupied by trailing native window controls (Windows/Linux caption buttons).
    pub right: Points,
}

impl From<Edges<Points>> for DockTitleBarInsets {
    fn from(area: Edges<Points>) -> Self {
        Self {
            height: area.top,
            top: area.top,
            left: area.left,
            right: area.right,
        }
    }
}

/// Metadata describing one detached floating window, handed to
/// `renderFloatingHeader(win)` and `floating.windowOptions(win)`.
#[derive(Clone, Debug, Default, PartialEq, JsObject)]
#[non_exhaustive]
pub struct DockFloatingWindowInfo {
    /// Stable floating window id (e.g. `"float-1"`).
    pub id: SharedString,
    /// Panel keys inside this floating window, in tree order.
    pub panels: Vec<PanelId>,
    /// Active panel of the window's primary tab group, if any.
    pub active_panel: Option<PanelId>,
    /// Current screen bounds (native) or area-local bounds (inline).
    pub bounds: Option<Bounds<Points>>,
    /// `true` when hosted in a real OS window; `false` for an inline fake window.
    pub is_native: bool,
    /// Whether this window floats globally above other windows (`WindowLevel::Floating`),
    /// rather than only staying above its owner window via default parent ownership.
    pub always_on_top: bool,
    /// Whether this window is maximized.
    pub maximized: bool,
    /// Hidden titlebar insets (`{ height, top, left, right }`).
    pub title_bar_insets: DockTitleBarInsets,
}

/// Partial desktop window overrides returned by `floating.windowOptions(win)`.
#[derive(Clone, Debug, Default, PartialEq)]
#[non_exhaustive]
pub struct DockFloatingWindowOptions {
    /// Window kind override (default `WindowKind::Normal`).
    pub kind: Option<WindowKind>,
    /// Owner window id override: `Some(None)` forces unowned, `Some(Some(id))` sets owner.
    pub parent: Option<Option<String>>,
    /// Modal flag override.
    pub modal: Option<bool>,
    /// Initial content size override.
    pub default_size: Option<Size<Points>>,
    /// Initial position override.
    pub default_position: Option<WindowPosition>,
    /// Initial display override.
    pub display: Option<DisplayId>,
    /// Initial mode override.
    pub default_mode: Option<WindowMode>,
    /// Whether bounds restore is enabled.
    pub restore_bounds: Option<bool>,
    /// Any `WindowAttributes` fields to merge over the defaults.
    pub attributes: WindowAttributes,
}

impl JsValue for DockFloatingWindowOptions {
    fn ts_type(_types: &mut TsTypes) -> String {
        "Partial<import(\"nsh/desktop\").WindowOptions>".into()
    }

    fn from_js(value: JsIn<'_>) -> Result<Self, PropError> {
        if value.is_nullish() {
            return Ok(Self::default());
        }
        if value.kind() != JsKind::Object {
            return Err(value.expected("partial window options"));
        }
        fn get<T: JsValue>(object: JsIn<'_>, key: &str) -> Result<Option<T>, PropError> {
            let v = object.field(key)?;
            let v = v.get();
            if v.is_nullish() {
                return Ok(None);
            }
            T::from_js(v)
                .map(Some)
                .map_err(|e| PropError(format!("`{key}`: {e}")))
        }
        let parent_field = value.field("parent")?;
        let parent_in = parent_field.get();
        let parent = match parent_in.kind() {
            JsKind::Undefined => None,
            JsKind::Null => Some(None),
            JsKind::String => Some(parent_in.as_string()),
            JsKind::Object => Some(get::<String>(parent_in, "id")?),
            _ => return Err(PropError("`parent`: a WindowRef, string, or null".into())),
        };
        Ok(Self {
            kind: get(value, "kind")?,
            parent,
            modal: get(value, "modal")?,
            default_size: get(value, "defaultSize")?,
            default_position: get(value, "defaultPosition")?,
            display: get(value, "display")?,
            default_mode: get(value, "defaultMode")?,
            restore_bounds: get(value, "restoreBounds")?,
            attributes: WindowAttributes::from_js(value)?,
        })
    }

    fn to_js<'a>(&self, host: &'a dyn JsHost) -> Result<JsOwned<'a>, PropError> {
        self.attributes.to_js(host)
    }
}

/// Callback returning per-floating-window desktop `WindowOptions` overrides.
#[derive(Clone)]
pub enum FloatingWindowOptionsFn {
    /// A JS callback `(win: DockFloatingWindowInfo) => Partial<WindowOptions>`.
    Js(Callback<DockFloatingWindowInfo, DockFloatingWindowOptions>),
    /// A Rust closure for Rust-built components.
    Rust(Rc<dyn Fn(&DockFloatingWindowInfo) -> DockFloatingWindowOptions>),
}

impl FloatingWindowOptionsFn {
    /// Wraps a Rust function.
    pub fn from_fn(
        f: impl Fn(&DockFloatingWindowInfo) -> DockFloatingWindowOptions + 'static,
    ) -> Self {
        Self::Rust(Rc::new(f))
    }

    pub(crate) fn invoke(
        &self,
        info: &DockFloatingWindowInfo,
    ) -> Option<DockFloatingWindowOptions> {
        match self {
            Self::Rust(f) => Some(f(info)),
            Self::Js(cb) => {
                if cb.can_run_now() {
                    match cb.call(info.clone()) {
                        Ok(opts) => Some(opts),
                        Err(err) => {
                            log::warn!("DockArea floating.windowOptions threw: {err}");
                            None
                        }
                    }
                } else {
                    None
                }
            }
        }
    }
}

impl fmt::Debug for FloatingWindowOptionsFn {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Js(_) => f.write_str("FloatingWindowOptionsFn::Js"),
            Self::Rust(_) => f.write_str("FloatingWindowOptionsFn::Rust"),
        }
    }
}

impl PartialEq for FloatingWindowOptionsFn {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Rust(a), Self::Rust(b)) => Rc::ptr_eq(a, b),
            _ => false,
        }
    }
}

impl JsValue for FloatingWindowOptionsFn {
    fn ts_type(types: &mut TsTypes) -> String {
        let info = DockFloatingWindowInfo::ts_type(types);
        let opts = DockFloatingWindowOptions::ts_type(types);
        format!("(win: {info}) => {opts}")
    }

    fn from_js(value: JsIn<'_>) -> Result<Self, PropError> {
        match value.kind() {
            JsKind::Function => {
                <Callback<DockFloatingWindowInfo, DockFloatingWindowOptions> as nsh_core::element::Arg>::from_js(value)
                    .map(Self::Js)
            }
            _ => Err(value.expected("a function returning partial WindowOptions")),
        }
    }

    fn to_js<'a>(&self, host: &'a dyn JsHost) -> Result<JsOwned<'a>, PropError> {
        Ok(JsOwned::new(host, host.undefined()))
    }
}

/// Configuration for detachable floating windows on [`DockArea`](super::DockArea).
#[derive(Clone, Debug, Default, PartialEq, JsObject)]
#[non_exhaustive]
pub struct DockFloatingOptions {
    /// Enable tab tear-off and floating windows (default `false`; when passing
    /// an options object without `enabled`, defaults to `true`).
    #[prop(skip_none)]
    pub enabled: Option<bool>,
    /// Hosting mode: `"auto"` (default), `"native"`, or `"inline"`.
    #[prop(skip_none)]
    pub mode: Option<DockFloatingMode>,
    /// Points outside dock/window bounds before entering tear-off (default `28`).
    #[prop(skip_none)]
    pub tear_off_threshold: Option<Points>,
    /// Default size of newly detached floating windows (default `640 x 480`).
    #[prop(skip_none)]
    pub default_size: Option<Size<Points>>,
    /// Minimum size of floating windows (default `260 x 180`).
    #[prop(skip_none)]
    pub min_size: Option<Size<Points>>,
    /// Optional maximum size of floating windows.
    #[prop(skip_none)]
    pub max_size: Option<Size<Points>>,
    /// Per-floating-window desktop `WindowOptions` override callback.
    #[prop(skip_none)]
    pub window_options: Option<FloatingWindowOptionsFn>,
    /// Whether dragging a floating window by its OS titlebar activates
    /// cross-window redocking (default `false`: dragging the window moves it
    /// freely; dragging a tab docks across windows).
    #[prop(skip_none)]
    pub window_drag_redock: Option<bool>,
}

impl DockFloatingOptions {
    /// Options with floating enabled (`mode: Auto`).
    pub fn enabled() -> Self {
        Self {
            enabled: Some(true),
            ..Default::default()
        }
    }

    /// Sets the floating mode.
    pub fn with_mode(mut self, mode: DockFloatingMode) -> Self {
        self.mode = Some(mode);
        self
    }

    /// Sets the tear-off threshold in points.
    pub fn with_tear_off_threshold(mut self, threshold: Points) -> Self {
        self.tear_off_threshold = Some(threshold);
        self
    }

    /// Sets the default floating window size.
    pub fn with_default_size(mut self, size: Size<Points>) -> Self {
        self.default_size = Some(size);
        self
    }

    /// Sets the minimum floating window size.
    pub fn with_min_size(mut self, size: Size<Points>) -> Self {
        self.min_size = Some(size);
        self
    }

    /// Sets the maximum floating window size.
    pub fn with_max_size(mut self, size: Size<Points>) -> Self {
        self.max_size = Some(size);
        self
    }

    /// Sets the desktop `windowOptions` override callback.
    pub fn with_window_options(
        mut self,
        f: impl Fn(&DockFloatingWindowInfo) -> DockFloatingWindowOptions + 'static,
    ) -> Self {
        self.window_options = Some(FloatingWindowOptionsFn::from_fn(f));
        self
    }

    /// Sets whether dragging a floating window by its titlebar triggers
    /// cross-window redocking (default `false`).
    pub fn with_window_drag_redock(mut self, enabled: bool) -> Self {
        self.window_drag_redock = Some(enabled);
        self
    }

    pub(crate) fn is_enabled(&self) -> bool {
        self.enabled.unwrap_or(true)
    }

    pub(crate) fn allows_window_drag_redock(&self) -> bool {
        self.window_drag_redock.unwrap_or(false)
    }
}

/// The `floating` prop value of [`DockArea`](super::DockArea): either a
/// shorthand `boolean` or a full [`DockFloatingOptions`] object.
#[derive(Clone, Debug, PartialEq)]
pub enum DockFloating {
    /// Enable (`true`) or disable (`false`) floating windows with defaults.
    Bool(bool),
    /// Detailed floating window options.
    Options(DockFloatingOptions),
}

impl Default for DockFloating {
    fn default() -> Self {
        Self::Bool(false)
    }
}

impl DockFloating {
    pub(crate) fn is_enabled(&self) -> bool {
        match self {
            Self::Bool(b) => *b,
            Self::Options(opts) => opts.is_enabled(),
        }
    }

    pub(crate) fn options(&self) -> DockFloatingOptions {
        match self {
            Self::Bool(b) => DockFloatingOptions {
                enabled: Some(*b),
                ..Default::default()
            },
            Self::Options(opts) => opts.clone(),
        }
    }
}

impl From<bool> for DockFloating {
    fn from(value: bool) -> Self {
        Self::Bool(value)
    }
}

impl From<DockFloatingOptions> for DockFloating {
    fn from(value: DockFloatingOptions) -> Self {
        Self::Options(value)
    }
}

impl JsValue for DockFloating {
    fn ts_type(types: &mut TsTypes) -> String {
        let opts = DockFloatingOptions::ts_type(types);
        format!("boolean | {opts}")
    }

    fn from_js(value: JsIn<'_>) -> Result<Self, PropError> {
        if let Some(b) = value.as_bool() {
            return Ok(Self::Bool(b));
        }
        DockFloatingOptions::from_js(value).map(Self::Options)
    }

    fn to_js<'a>(&self, host: &'a dyn JsHost) -> Result<JsOwned<'a>, PropError> {
        match self {
            Self::Bool(b) => b.to_js(host),
            Self::Options(opts) => opts.to_js(host),
        }
    }
}

/// Options passed to `DockAreaApi::float_panel` / `float_group`.
#[derive(Clone, Debug, Default, PartialEq, JsObject)]
#[non_exhaustive]
pub struct DockFloatOptions {
    /// Initial window bounds.
    #[prop(skip_none)]
    pub bounds: Option<Bounds<Points>>,
    /// Target display id for desktop restoration.
    #[prop(skip_none)]
    pub display: Option<SharedString>,
    /// Whether the floating window floats globally above other windows (`WindowLevel::Floating`).
    /// When `false` (default), native floating windows still stay above their owner window via
    /// default parent ownership while remaining at `WindowLevel::Normal`.
    #[prop(skip_none)]
    pub always_on_top: Option<bool>,
}

/// Target passed to `DockAreaApi::dock_panel` / `dock_window`: either a
/// [`DockTarget`] (specific group/split) or a [`DockPlacement`] region.
#[derive(Clone, Debug, PartialEq)]
pub enum DockBackTarget {
    /// Dock into or beside a specific container.
    Target(DockTarget),
    /// Dock into an edge dock or the center region.
    Placement(DockPlacement),
}

impl From<DockTarget> for DockBackTarget {
    fn from(target: DockTarget) -> Self {
        Self::Target(target)
    }
}

impl From<DockPlacement> for DockBackTarget {
    fn from(placement: DockPlacement) -> Self {
        Self::Placement(placement)
    }
}

impl JsValue for DockBackTarget {
    fn ts_type(types: &mut TsTypes) -> String {
        let target = DockTarget::ts_type(types);
        let placement = DockPlacement::ts_type(types);
        format!("{target} | {placement}")
    }

    fn from_js(value: JsIn<'_>) -> Result<Self, PropError> {
        if value.kind() == JsKind::String {
            return DockPlacement::from_js(value).map(Self::Placement);
        }
        DockTarget::from_js(value).map(Self::Target)
    }

    fn to_js<'a>(&self, host: &'a dyn JsHost) -> Result<JsOwned<'a>, PropError> {
        match self {
            Self::Target(t) => t.to_js(host),
            Self::Placement(p) => p.to_js(host),
        }
    }
}

// --- Context & Surface Resolution -------------------------------------------

/// Provided inside every floating window (native or inline) so `tab_group()`
/// and `<DockTabBar window={...}>` register under that floating window's
/// [`SurfaceId`].
#[derive(Clone)]
pub(crate) struct FloatingSurfaceContext {
    pub(crate) area: AreaCx,
    pub(crate) window_id: SharedString,
    pub(crate) surface_id: SurfaceId,
}

/// Returns the active [`SurfaceId`] for the current reactive render scope.
pub(crate) fn current_surface_id(a: AreaCx) -> SurfaceId {
    if let Some(ctx) = use_context::<FloatingSurfaceContext>()
        && ctx.area.id == a.id
    {
        return ctx.surface_id;
    }
    SurfaceId::Main(a.id)
}

/// Resolves the effective floating host mode for `a`.
pub(crate) fn resolve_effective_mode(a: AreaCx) -> Option<EffectiveFloatingMode> {
    let floating = a.props.floating.get()?;
    if !floating.is_enabled() {
        return None;
    }
    let mode = floating.options().mode.unwrap_or_default();
    match mode {
        DockFloatingMode::Inline => Some(EffectiveFloatingMode::Inline),
        DockFloatingMode::Native => {
            if desktop::can_open_windows() {
                Some(EffectiveFloatingMode::Native)
            } else {
                if !a.warned_inline_fallback.get() {
                    a.warned_inline_fallback.replace(true);
                    log::warn!(
                        "DockArea: floating mode \"native\" requested, but desktop windows cannot be opened here; falling back to inline floating windows"
                    );
                }
                Some(EffectiveFloatingMode::Inline)
            }
        }
        DockFloatingMode::Auto => {
            if desktop::can_open_windows() {
                Some(EffectiveFloatingMode::Native)
            } else {
                if is_desktop()
                    && !crate::terminal::is_terminal()
                    && !a.warned_inline_fallback.get()
                {
                    a.warned_inline_fallback.replace(true);
                    log::warn!(
                        "DockArea: capabilities.windows does not allow opening native floating windows; falling back to inline floating windows"
                    );
                }
                Some(EffectiveFloatingMode::Inline)
            }
        }
    }
}

/// Builds a [`DockFloatingWindowInfo`] for floating window `window_id` (tracked).
pub(crate) fn floating_window_info(
    a: AreaCx,
    window_id: &str,
    is_native: bool,
    live_bounds: Option<Bounds<Points>>,
    title_bar_insets: DockTitleBarInsets,
) -> Option<DockFloatingWindowInfo> {
    a.area.with(|area| {
        let win = area.floating(window_id)?;
        let panels: Vec<PanelId> = win.tree.panels().collect();
        let active_panel = area
            .floating_groups(window_id)
            .into_iter()
            .find_map(|g| g.active().cloned());
        Some(DockFloatingWindowInfo {
            id: win.id.clone(),
            panels,
            active_panel,
            bounds: live_bounds.or(win.bounds),
            is_native,
            always_on_top: win.always_on_top,
            maximized: win.mode == WindowMode::Maximized,
            title_bar_insets,
        })
    })
}

/// Renders the `PaneTree` root of floating window `window_id`.
fn floating_region(a: AreaCx, window_id: SharedString, is_top_edge: Memo<bool>) -> AnyElement {
    let win_id = window_id.clone();
    let root = computed(move || {
        a.area
            .with(|area| area.floating(win_id.as_str()).map(|w| w.tree.root().id()))
    });
    view()
        .flex_1()
        .min_w(px(0.0))
        .min_h(px(0.0))
        .child(dynamic(move || {
            root.get().map(|r| node_view(a, r, is_top_edge))
        }))
        .into_element()
}

// --- Top-level Floating Hosts Mounted inside DockArea -----------------------

/// Whether the compact tab drag preview should render inside a click-through
/// transparent native desktop popup window (rather than an in-surface overlay).
pub(crate) fn should_use_native_preview_popup(a: AreaCx, preview: &ActiveDragPreview) -> bool {
    is_desktop()
        && !crate::terminal::is_terminal()
        && desktop::can_open_windows()
        && a.effective_floating_mode() != Some(EffectiveFloatingMode::Inline)
        && preview.screen_point.is_some()
        && !preview.tear_off
}

/// Mounts the lightweight click-through transparent native popup window that
/// carries the compact tab drag preview across desktop window boundaries while
/// `!tear_off`.
pub(crate) fn drag_preview_popup_host(a: AreaCx) -> AnyElement {
    let preview = computed(move || coordinator::active_drag_preview_for(a.id));
    let shown = computed(move || {
        if a.props.render_drag_preview.with(Option::is_none) {
            return false;
        }
        preview.with(|p| {
            p.as_ref()
                .is_some_and(|p| should_use_native_preview_popup(a, p))
        })
    });
    let popup_win_ref = stored(None::<WindowRef>);
    let chip_size = signal(size(px(220.0), px(44.0)));

    effect(move || {
        if let Some(p) = preview.get()
            && should_use_native_preview_popup(a, &p)
            && let Some(screen_pt) = p.screen_point
            && let Some(win_ref) = popup_win_ref.get()
        {
            let sz = chip_size.get();
            win_ref.set_bounds(WindowFrame {
                x: Some(screen_pt.x + px(10.0)),
                y: Some(screen_pt.y + px(10.0)),
                width: Some(sz.width),
                height: Some(sz.height),
                animated: Some(false),
            });
        }
    });

    when(
        move || shown.get(),
        move || {
            let initial = preview.get_untracked();
            let sz = chip_size.get_untracked();
            let pos = initial
                .as_ref()
                .and_then(|p| p.screen_point)
                .map(|pt| WindowPosition::At(point(pt.x + px(10.0), pt.y + px(10.0))));
            let mut attrs = WindowAttributes::default();
            attrs.frame = Some(WindowFrameStyle::None);
            attrs.resizable = Some(false);
            attrs.movable = Some(false);
            attrs.minimizable = Some(false);
            attrs.maximizable = Some(false);
            attrs.closable = Some(false);
            attrs.focusable = Some(false);
            attrs.activate = Some(false);
            attrs.close_on_escape = Some(false);
            attrs.close_on_blur = Some(false);
            attrs.level = Some(WindowLevel::Floating);
            attrs.taskbar = Some(false);
            attrs.transparent = Some(true);
            attrs.shadow = Some(false);

            let mut win = desktop::window()
                .id(format!("__dock-drag-preview-{}", a.id))
                .kind(WindowKind::Popup)
                .default_size(sz)
                .attributes(attrs)
                .open(true);
            if let Some(pos) = pos {
                win = win.default_position(pos);
            }
            win.content(move || {
                let win_ref = desktop::current_window();
                popup_win_ref.replace(Some(win_ref.clone()));
                coordinator::set_preview_window(a.id, Some(win_ref.clone()));
                cleanup(move || {
                    popup_win_ref.try_with(|slot| *slot = None);
                    coordinator::set_preview_window(a.id, None);
                });
                view()
                    .flex_1()
                    .flex_row()
                    .items_start()
                    .pointer_events(PointerEvents::None)
                    .focusable(false)
                    .child(
                        view()
                            .flex_shrink_0()
                            .on_layout(move |frame: &Bounds<Points>| {
                                let w = frame.size.width.0.ceil().clamp(40.0, 480.0);
                                let h = frame.size.height.0.ceil().clamp(24.0, 200.0);
                                let next = size(px(w), px(h));
                                if untracked(|| chip_size.try_get()) != Some(next) {
                                    chip_size.try_set(next);
                                }
                            })
                            .child(dynamic(move || {
                                let p = preview.get()?;
                                let tab = untracked(|| super::tab_group::tab_value(a, &p.panel))?;
                                a.props
                                    .render_drag_preview
                                    .get()
                                    .map(|r| r.render("drag-preview-popup", tab))
                            })),
                    )
            })
        },
    )
    .into_element()
}

/// Mounts the active floating window host (native desktop `<Window>`s or
/// inline fake window frames) inside `DockArea`.
pub(crate) fn floating_host(a: AreaCx) -> AnyElement {
    let mode = computed(move || resolve_effective_mode(a));
    dynamic(move || match mode.get() {
        Some(EffectiveFloatingMode::Native) => Some(native_floating_host(a)),
        Some(EffectiveFloatingMode::Inline) => Some(inline_floating_host(a)),
        None => None,
    })
    .into_element()
}

/// Mounts the Option A tear-off drag-ghost preview (native desktop overlay
/// window or in-surface inline overlay).
pub(crate) fn tear_off_ghost_host(a: AreaCx) -> AnyElement {
    let mode = computed(move || resolve_effective_mode(a));
    dynamic(move || match mode.get() {
        Some(EffectiveFloatingMode::Native) => Some(native_tear_off_ghost(a)),
        Some(EffectiveFloatingMode::Inline) => Some(inline_tear_off_ghost(a)),
        None => None,
    })
    .into_element()
}

// --- Native Desktop Floating Window Host ------------------------------------

fn native_floating_host(a: AreaCx) -> AnyElement {
    let ids = computed(move || {
        a.area.with(|area| {
            area.floating
                .iter()
                .map(|w| w.id.clone())
                .collect::<Vec<_>>()
        })
    });
    let owner_window_id: String = desktop::current_window().id().to_owned();
    each(
        move || ids.get(),
        |id: &SharedString| id.clone(),
        move |win_id_sig, _| {
            let win_id = win_id_sig.get_untracked();
            native_floating_window(a, win_id, owner_window_id.clone())
        },
    )
    .into_element()
}

/// Minimum intersection of a floating window's top strip with a display's
/// visible bounds required to treat the window as grabbable (mirrors
/// `nsh_core::desktop::WindowPlacement::fit_on_displays`).
const FLOATING_GRAB: Size<Points> = size(px(100.0), px(20.0));
/// Height of the top title-bar strip checked for grabbability.
const FLOATING_TITLE_STRIP: Points = px(40.0);

fn is_valid_length(v: Points) -> bool {
    v.0.is_finite() && v.0 > 0.0
}

fn is_finite_point(p: Point<Points>) -> bool {
    p.x.0.is_finite() && p.y.0.is_finite()
}

fn is_finite_positive_bounds(b: Bounds<Points>) -> bool {
    is_finite_point(b.origin) && is_valid_length(b.size.width) && is_valid_length(b.size.height)
}

fn floating_grabbable(bounds: Bounds<Points>, area: Bounds<Points>) -> bool {
    let strip = Bounds::new(
        bounds.origin,
        Size {
            width: bounds.size.width,
            height: bounds.size.height.min(FLOATING_TITLE_STRIP),
        },
    );
    if !strip.intersects(&area) {
        return false;
    }
    let on = strip.intersect(&area);
    on.size.width >= FLOATING_GRAB.width.min(strip.size.width)
        && on.size.height >= FLOATING_GRAB.height.min(strip.size.height)
}

fn fit_size_to_area(
    saved: Size<Points>,
    default_size: Size<Points>,
    area: Bounds<Points>,
) -> Size<Points> {
    let pick = |v: Points, fallback: Points, max: Points| {
        let base = if is_valid_length(v) {
            v
        } else if is_valid_length(fallback) {
            fallback
        } else {
            max
        };
        if is_valid_length(max) {
            base.min(max)
        } else {
            base
        }
    };
    size(
        pick(saved.width, default_size.width, area.size.width),
        pick(saved.height, default_size.height, area.size.height),
    )
}

/// Resolves a floating window's saved bounds and display against the currently
/// connected `displays` so monitor rearrangement translates relative to the
/// original monitor and disconnected monitors never strand windows off-screen.
pub(crate) fn fit_floating_bounds(
    bounds: Option<Bounds<Points>>,
    display: Option<DisplayId>,
    display_bounds: Option<Bounds<Points>>,
    default_size: Size<Points>,
    displays: &[Display],
) -> (Option<Bounds<Points>>, Option<DisplayId>) {
    let Some(saved) = bounds else {
        if displays.is_empty() {
            return (None, display);
        }
        let resolved_display = display.and_then(|id| {
            if displays.iter().any(|d| d.id == id) {
                Some(id)
            } else {
                displays
                    .iter()
                    .find(|d| d.primary)
                    .or_else(|| displays.first())
                    .map(|d| d.id)
            }
        });
        return (None, resolved_display);
    };

    if displays.is_empty() {
        return (is_finite_positive_bounds(saved).then_some(saved), display);
    }

    // 1. Matching connected display: translate monitor-relative offset when
    //    `display_bounds` was saved, fit size to `visible_bounds`, and clamp
    //    into `visible_bounds` if not grabbable.
    if let Some(target_id) = display
        && let Some(d) = displays.iter().find(|d| d.id == target_id)
    {
        let area = d.visible_bounds;
        let fitted_size = fit_size_to_area(saved.size, default_size, area);
        let cand_origin = if is_finite_point(saved.origin) {
            if let Some(prev) = display_bounds
                && is_finite_point(prev.origin)
            {
                let rel_x = saved.origin.x - prev.origin.x;
                let rel_y = saved.origin.y - prev.origin.y;
                point(d.bounds.origin.x + rel_x, d.bounds.origin.y + rel_y)
            } else {
                saved.origin
            }
        } else {
            point(
                area.origin.x + (area.size.width - fitted_size.width) / 2.0,
                area.origin.y + (area.size.height - fitted_size.height) / 2.0,
            )
        };
        let candidate = Bounds::new(cand_origin, fitted_size);
        let resolved = if floating_grabbable(candidate, area) {
            candidate
        } else {
            let max_x = (area.right() - fitted_size.width).max(area.left());
            let max_y = (area.bottom() - fitted_size.height).max(area.top());
            Bounds::new(
                point(
                    cand_origin.x.clamp(area.left(), max_x),
                    cand_origin.y.clamp(area.top(), max_y),
                ),
                fitted_size,
            )
        };
        return (Some(resolved), Some(d.id));
    }

    // 2. Missing or disconnected display: keep `saved` if grabbable on any
    //    connected display's visible area; otherwise clamp size and center on
    //    the primary display's visible area.
    if is_finite_positive_bounds(saved)
        && let Some(d) = displays
            .iter()
            .find(|d| floating_grabbable(saved, d.visible_bounds))
    {
        return (Some(saved), Some(d.id));
    }

    let primary = displays
        .iter()
        .find(|d| d.primary)
        .or_else(|| displays.first())
        .expect("displays is non-empty");
    let area = primary.visible_bounds;
    let fitted_size = fit_size_to_area(saved.size, default_size, area);
    let centered = Bounds::new(
        point(
            area.origin.x + (area.size.width - fitted_size.width) / 2.0,
            area.origin.y + (area.size.height - fitted_size.height) / 2.0,
        ),
        fitted_size,
    );
    (Some(centered), Some(primary.id))
}

fn native_floating_window(a: AreaCx, win_id: SharedString, owner_window_id: String) -> AnyElement {
    let surface_id = SurfaceId::Floating(a.id, win_id.clone());
    let initial_info = untracked(|| {
        floating_window_info(
            a,
            win_id.as_str(),
            true,
            None,
            DockTitleBarInsets {
                height: DEFAULT_FLOATING_HEADER_HEIGHT,
                top: DEFAULT_FLOATING_HEADER_HEIGHT,
                left: Points::ZERO,
                right: Points::ZERO,
            },
        )
    })
    .unwrap_or_else(|| DockFloatingWindowInfo {
        id: win_id.clone(),
        is_native: true,
        ..Default::default()
    });

    let opts = untracked(|| a.floating_options());
    let custom = opts
        .window_options
        .as_ref()
        .and_then(|cb| cb.invoke(&initial_info));

    let min_size = opts.min_size.unwrap_or(DEFAULT_FLOATING_MIN_SIZE);
    let max_size = opts.max_size;
    let default_size = opts.default_size.unwrap_or(DEFAULT_FLOATING_SIZE);

    let title_str = initial_info
        .active_panel
        .as_ref()
        .map(|p| p.to_string())
        .unwrap_or_else(|| win_id.to_string());

    let mut attrs = WindowAttributes::default();
    attrs.title = Some(title_str);
    attrs.taskbar = Some(false);
    attrs.resizable = Some(true);
    attrs.maximizable = Some(true);
    attrs.closable = Some(true);
    let title_bar_height = untracked(|| a.props.title_bar.get())
        .map(|tb| tb.height)
        .filter(|h| h.0.is_finite() && *h > Points::ZERO)
        .unwrap_or(DEFAULT_FLOATING_HEADER_HEIGHT);
    let mut title_bar = TitleBarOptions::default();
    title_bar.style = TitleBarStyle::Hidden;
    title_bar.height = Some(title_bar_height);
    attrs.title_bar = Some(title_bar);
    attrs.min_size = Some(Some(min_size));
    if let Some(max) = max_size {
        attrs.max_size = Some(Some(max));
    }
    attrs.level = Some(if initial_info.always_on_top {
        WindowLevel::Floating
    } else {
        WindowLevel::Normal
    });

    let saved_pane = untracked(|| {
        a.area.with(|area| {
            area.floating(win_id.as_str()).map(|w| {
                (
                    w.bounds,
                    w.display.as_deref().and_then(parse_display_id),
                    w.display_bounds,
                    w.mode,
                )
            })
        })
    });
    let (saved_bounds, saved_display, saved_display_bounds, saved_mode) =
        saved_pane.unwrap_or((initial_info.bounds, None, None, WindowMode::Normal));
    let live_displays = untracked(desktop::displays);
    let (resolved_bounds, resolved_display) = fit_floating_bounds(
        saved_bounds,
        saved_display,
        saved_display_bounds,
        default_size,
        &live_displays,
    );

    let mut kind = WindowKind::Normal;
    let mut parent: Option<String> = Some(owner_window_id);
    let mut modal = false;
    let mut win_default_size = resolved_bounds.map(|b| b.size).unwrap_or(default_size);
    let mut win_default_pos = resolved_bounds.map(|b| WindowPosition::At(b.origin));
    let mut win_display = resolved_display;
    let mut win_default_mode = Some(saved_mode);
    let mut restore_bounds = false;
    let mut custom_overrode_geometry = false;

    let custom_attrs = if let Some(over) = custom {
        if let Some(k) = over.kind {
            kind = k;
        }
        if let Some(p) = over.parent {
            parent = p;
        }
        if let Some(m) = over.modal {
            modal = m;
        }
        if let Some(s) = over.default_size {
            win_default_size = s;
            custom_overrode_geometry = true;
        }
        if let Some(pos) = over.default_position {
            win_default_pos = Some(pos);
            custom_overrode_geometry = true;
        }
        if let Some(d) = over.display {
            win_display = Some(d);
        }
        if let Some(mode) = over.default_mode {
            win_default_mode = Some(mode);
        }
        if let Some(rb) = over.restore_bounds {
            restore_bounds = rb;
        }
        Some(over.attributes)
    } else {
        None
    };

    attrs.minimizable = Some(parent.is_none());
    if let Some(over_attrs) = custom_attrs {
        attrs.merge(&over_attrs);
    }

    let initial_placement = if custom_overrode_geometry || restore_bounds {
        None
    } else {
        resolved_bounds
            .map(|b| WindowPlacement::new(win_default_mode.unwrap_or(WindowMode::Normal), b))
    };

    let mut w = desktop::window()
        .id(format!("dock-floating-{}-{}", a.id, win_id.as_str()))
        .kind(kind)
        .modal(modal)
        .default_size(win_default_size)
        .restore_bounds(restore_bounds)
        .attributes(attrs)
        .open(true);
    if let Some(p) = parent {
        w = w.parent(p);
    }
    if let Some(pos) = win_default_pos {
        w = w.default_position(pos);
    }
    if let Some(d) = win_display {
        w = w.display(d);
    }
    if let Some(mode) = win_default_mode {
        w = w.default_mode(mode);
    }

    let close_id = win_id.clone();
    let move_id = win_id.clone();
    let dock_surface = surface_id.clone();
    let content_id = win_id.clone();
    let content_surface = surface_id.clone();

    w.on_open_change(move |change: &OpenChange| {
        if !change.open && change.reason != WindowCloseCause::ParentClose {
            let exists = a.latest(|area| area.floating(close_id.as_str()).is_some());
            if exists {
                a.close_floating_window(close_id.as_str());
            }
        }
    })
    .on_move_drag(move |event| {
        if untracked(|| a.floating_options().allows_window_drag_redock()) {
            coordinator::handle_native_move_drag(a, move_id.as_str(), event);
        }
    })
    .on_dock_drag(move |event| {
        coordinator::handle_window_dock_drag(dock_surface.clone(), event);
    })
    .content(move || {
        let win_ref = desktop::current_window();
        a.register_native_window(content_id.clone(), win_ref.clone());

        // Apply resolved outer-frame placement + mode once on mount so desktop
        // platforms restore exact outer bounds without outer-vs-content drift.
        let placement_applied = stored(false);
        if !placement_applied.replace(true)
            && let Some(placement) = initial_placement
        {
            win_ref.set_placement(placement);
        }

        // Sync settled OS placement (normal bounds, mode, display, and display
        // bounds) back into `Area` — including the initial settled report after
        // opening — in a single atomic edit.
        {
            let id = content_id.clone();
            let sync_ref = win_ref.clone();
            effect(move || {
                let Some(state) = sync_ref.state() else {
                    return;
                };
                let normal_bounds = if is_finite_positive_bounds(state.placement.bounds) {
                    state.placement.bounds
                } else if is_finite_positive_bounds(state.bounds) {
                    state.bounds
                } else {
                    return;
                };
                let display_str = state.display.map(display_id_to_string);
                let display_bounds = state.display.and_then(|display_id| {
                    untracked(desktop::displays)
                        .into_iter()
                        .find(|d| d.id == display_id)
                        .map(|d| d.bounds)
                        .filter(|b| is_finite_positive_bounds(*b))
                });
                untracked(|| {
                    a.edit(|area| {
                        area.set_floating_window_state(
                            id.as_str(),
                            normal_bounds,
                            state.mode,
                            display_str.clone(),
                            display_bounds,
                        )
                    });
                });
            });
        }

        let root_ref = element_ref();
        let win_size = signal(Size::<Points>::default());
        coordinator::register_surface(SurfaceRegistration {
            surface_id: content_surface.clone(),
            area: a,
            owner_window: win_ref.clone(),
            root: root_ref,
            center_el: None,
            is_native_window: true,
        });

        provide_context(FloatingSurfaceContext {
            area: a,
            window_id: content_id.clone(),
            surface_id: content_surface.clone(),
        });

        let tb_win_ref = win_ref.clone();
        let floating_title_bar = computed(move || {
            if a.props.render_floating_header.with(Option::is_some) {
                return None;
            }
            let main_tb = a
                .props
                .title_bar
                .get()
                .filter(|tb| tb.height.0.is_finite() && tb.height > Points::ZERO)?;
            let insets = tb_win_ref.title_bar();
            let height = if insets.top > Points::ZERO {
                insets.top
            } else {
                main_tb.height
            };
            Some(DockTitleBarOptions {
                height,
                left_inset: (insets.left > Points::ZERO).then_some(insets.left),
                right_inset: (insets.right > Points::ZERO).then_some(insets.right),
            })
        });
        provide_context(SurfaceTitleBarContext {
            root: root_ref,
            surface_size: win_size,
            options: floating_title_bar,
        });

        let info_id = content_id.clone();
        let info_ref = win_ref.clone();
        let info = computed(move || {
            let insets = DockTitleBarInsets::from(info_ref.title_bar());
            let live_bounds = info_ref.state().map(|s| s.bounds);
            floating_window_info(a, info_id.as_str(), true, live_bounds, insets)
        });

        let header_id = content_id.clone();
        let header = dynamic(move || {
            let info = info.get()?;
            match a.props.render_floating_header.get() {
                Some(r) => Some(
                    view()
                        .flex_shrink(0.0)
                        .app_class(a.props.floating_header_class)
                        .inline_style(a.props.floating_header_style)
                        .child(r.render(header_id.clone(), info))
                        .into_element(),
                ),
                None if floating_title_bar.with(Option::is_some) => None,
                None => Some(default_native_floating_header(a, info).into_element()),
            }
        });

        let region_top_edge = computed(move || floating_title_bar.with(Option::is_some));

        view()
            .relative()
            .flex_1()
            .flex_col()
            .min_w(px(0.0))
            .min_h(px(0.0))
            .overflow_hidden()
            .element_ref(&root_ref)
            .on_layout(move |frame: &Bounds<Points>| win_size.set(frame.size))
            .app_class(a.props.floating_window_class)
            .inline_style(a.props.floating_window_style)
            .child(header)
            .child(floating_region(a, content_id.clone(), region_top_edge))
            .child(drop_indicator_for_surface(a, content_surface.clone()))
            .child(drop_line_for_surface(a, content_surface.clone()))
            .child(drag_preview_for_surface(a, content_surface.clone()))
    })
    .into_element()
}

fn default_native_floating_header(a: AreaCx, info: DockFloatingWindowInfo) -> View {
    let title = info
        .active_panel
        .as_ref()
        .map(|p| p.to_string())
        .unwrap_or_else(|| info.id.to_string());
    let height = if info.title_bar_insets.height > Points::ZERO {
        info.title_bar_insets.height
    } else {
        DEFAULT_FLOATING_HEADER_HEIGHT
    };
    let dock_id = info.id.clone();
    view()
        .flex_row()
        .items_center()
        .flex_shrink(0.0)
        .h(height)
        .pl(info.title_bar_insets.left + px(8.0))
        .pr(info.title_bar_insets.right + px(8.0))
        .window_drag(true)
        .app_class(a.props.floating_header_class)
        .inline_style(a.props.floating_header_style)
        .child(view().flex_1().child(text(title)))
        .child(
            view()
                .test_id(&format!("floating-dock-{}", info.id))
                .window_drag(false)
                .on_press(move || a.dock_window(dock_id.as_str(), None))
                .child(text("Dock")),
        )
}

fn native_tear_off_ghost(a: AreaCx) -> AnyElement {
    let ghost = computed(move || coordinator::tear_off_ghost_for(a.id));
    let shown = computed(move || ghost.with(|g| g.as_ref().is_some_and(|g| g.screen.is_some())));
    let ghost_win_ref = stored(None::<WindowRef>);

    effect(move || {
        if let Some(g) = ghost.get()
            && let Some(screen_pt) = g.screen
            && let Some(win_ref) = ghost_win_ref.get()
        {
            let w = (g.size.width * 0.5).clamp(px(180.0), px(360.0));
            let h = (g.size.height * 0.5).clamp(px(120.0), px(240.0));
            win_ref.set_bounds(WindowFrame {
                x: Some(screen_pt.x - w * 0.5),
                y: Some(screen_pt.y - px(16.0)),
                width: Some(w),
                height: Some(h),
                animated: Some(false),
            });
        }
    });

    when(
        move || shown.get(),
        move || {
            let initial = ghost.get_untracked();
            let w = initial
                .as_ref()
                .map(|g| (g.size.width * 0.5).clamp(px(180.0), px(360.0)))
                .unwrap_or(px(240.0));
            let h = initial
                .as_ref()
                .map(|g| (g.size.height * 0.5).clamp(px(120.0), px(240.0)))
                .unwrap_or(px(160.0));
            let pos = initial
                .as_ref()
                .and_then(|g| g.screen)
                .map(|pt| WindowPosition::At(point(pt.x - w * 0.5, pt.y - px(16.0))));
            let mut attrs = WindowAttributes::default();
            attrs.frame = Some(WindowFrameStyle::None);
            attrs.resizable = Some(false);
            attrs.movable = Some(false);
            attrs.minimizable = Some(false);
            attrs.maximizable = Some(false);
            attrs.closable = Some(false);
            attrs.focusable = Some(false);
            attrs.activate = Some(false);
            attrs.close_on_escape = Some(false);
            attrs.close_on_blur = Some(false);
            attrs.level = Some(WindowLevel::Floating);
            attrs.taskbar = Some(false);
            attrs.transparent = Some(true);
            attrs.shadow = Some(true);

            let mut win = desktop::window()
                .id(format!("__dock-ghost-{}", a.id))
                .kind(WindowKind::Popup)
                .default_size(size(w, h))
                .attributes(attrs)
                .open(true);
            if let Some(pos) = pos {
                win = win.default_position(pos);
            }
            win.content(move || {
                let win_ref = desktop::current_window();
                ghost_win_ref.replace(Some(win_ref.clone()));
                coordinator::set_ghost_window(a.id, Some(win_ref.clone()));
                cleanup(move || {
                    ghost_win_ref.try_with(|slot| *slot = None);
                    coordinator::set_ghost_window(a.id, None);
                });
                view()
                    .flex_1()
                    .opacity(0.75)
                    .pointer_events(PointerEvents::None)
                    .focusable(false)
                    .app_class(a.props.floating_drag_preview_class)
                    .inline_style(a.props.floating_drag_preview_style)
                    .child(dynamic(move || {
                        let g = ghost.get()?;
                        let tab = untracked(|| super::tab_group::tab_value(a, &g.panel));
                        match (a.props.render_drag_preview.get(), tab) {
                            (Some(r), Some(tab)) => Some(r.render("ghost", tab).into_element()),
                            _ => Some(text(g.panel.key().clone()).into_element()),
                        }
                    }))
            })
        },
    )
    .into_element()
}

// --- Web / Mobile / Fallback Inline Fake Window Host ------------------------

/// Live move/resize drag state for an inline fake window.
#[derive(Clone, Debug, PartialEq)]
struct InlineDragState {
    window_id: SharedString,
    bounds: Bounds<Points>,
}

/// Which edge or corner of an inline fake window is being resized.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ResizeDir {
    N,
    S,
    E,
    W,
    NE,
    NW,
    SE,
    SW,
}

impl ResizeDir {
    const ALL: [Self; 8] = [
        Self::N,
        Self::S,
        Self::E,
        Self::W,
        Self::NE,
        Self::NW,
        Self::SE,
        Self::SW,
    ];

    fn name(self) -> &'static str {
        match self {
            Self::N => "n",
            Self::S => "s",
            Self::E => "e",
            Self::W => "w",
            Self::NE => "ne",
            Self::NW => "nw",
            Self::SE => "se",
            Self::SW => "sw",
        }
    }

    fn cursor(self) -> Cursor {
        match self {
            Self::N | Self::S => Cursor::RowResize,
            Self::E | Self::W => Cursor::ColResize,
            Self::NW | Self::SE => Cursor::NwseResize,
            Self::NE | Self::SW => Cursor::NeswResize,
        }
    }

    /// Computes resized bounds given `start` bounds, pointer `delta`, and
    /// `min`/`max` size constraints (keeping the opposite edge anchored).
    fn apply(
        self,
        start: Bounds<Points>,
        delta: Point<Points>,
        min: Size<Points>,
        max: Option<Size<Points>>,
    ) -> Bounds<Points> {
        let mut left = start.left();
        let mut right = start.right();
        let mut top = start.top();
        let mut bottom = start.bottom();

        let clamp_w = |w: Points| {
            let w = w.max(min.width);
            max.map_or(w, |m| w.min(m.width))
        };
        let clamp_h = |h: Points| {
            let h = h.max(min.height);
            max.map_or(h, |m| h.min(m.height))
        };

        match self {
            Self::E | Self::NE | Self::SE => {
                let w = clamp_w(start.size.width + delta.x);
                right = left + w;
            }
            Self::W | Self::NW | Self::SW => {
                let w = clamp_w(start.size.width - delta.x);
                left = right - w;
            }
            Self::N | Self::S => {}
        }

        match self {
            Self::S | Self::SE | Self::SW => {
                let h = clamp_h(start.size.height + delta.y);
                bottom = top + h;
            }
            Self::N | Self::NE | Self::NW => {
                let h = clamp_h(start.size.height - delta.y);
                top = bottom - h;
            }
            Self::E | Self::W => {}
        }

        Bounds {
            origin: point(left, top),
            size: size(right - left, bottom - top),
        }
    }
}

fn inline_floating_host(a: AreaCx) -> AnyElement {
    let ids = computed(move || {
        a.area.with(|area| {
            area.floating
                .iter()
                .map(|w| w.id.clone())
                .collect::<Vec<_>>()
        })
    });
    // Keep z-order list synchronized with existing floating windows.
    effect(move || {
        let current_ids = ids.get();
        untracked(|| {
            a.inline_z_order.update(|order| {
                order.retain(|id| current_ids.contains(id));
                for id in &current_ids {
                    if !order.contains(id) {
                        order.push(id.clone());
                    }
                }
            });
        });
    });

    let live_drag = signal(None::<InlineDragState>);
    let owner_window = desktop::current_window();

    each(
        move || ids.get(),
        |id: &SharedString| id.clone(),
        move |win_id_sig, _| {
            let win_id = win_id_sig.get_untracked();
            inline_floating_window(a, win_id, live_drag, owner_window.clone())
        },
    )
    .into_element()
}

fn inline_floating_window(
    a: AreaCx,
    win_id: SharedString,
    live_drag: Signal<Option<InlineDragState>>,
    owner_window: WindowRef,
) -> AnyElement {
    let surface_id = SurfaceId::Floating(a.id, win_id.clone());
    let root_ref = element_ref();
    coordinator::register_surface(SurfaceRegistration {
        surface_id: surface_id.clone(),
        area: a,
        owner_window,
        root: root_ref,
        center_el: None,
        is_native_window: false,
    });

    provide_context(FloatingSurfaceContext {
        area: a,
        window_id: win_id.clone(),
        surface_id: surface_id.clone(),
    });

    let bounds_id = win_id.clone();
    let effective_bounds = computed(move || {
        let area_size = a.size.get();
        let min_size = a.floating_min_size();
        let max_size = a.floating_max_size();
        let default_size = a.floating_default_size();

        let (stored_bounds, maximized) = a.area.with(|area| {
            area.floating(bounds_id.as_str())
                .map(|w| (w.bounds, w.mode == WindowMode::Maximized))
                .unwrap_or((None, false))
        });

        if maximized && area_size.width > Points::ZERO && area_size.height > Points::ZERO {
            return Bounds {
                origin: Point::default(),
                size: area_size,
            };
        }

        let raw = live_drag
            .get()
            .filter(|d| d.window_id == bounds_id)
            .map(|d| d.bounds)
            .or(stored_bounds)
            .unwrap_or_else(|| {
                let x = ((area_size.width - default_size.width) * 0.5).max(px(16.0));
                let y = ((area_size.height - default_size.height) * 0.5).max(px(16.0));
                Bounds {
                    origin: point(x, y),
                    size: default_size,
                }
            });

        clamp_inline_bounds(raw, area_size, min_size, max_size)
    });

    let z_id = win_id.clone();
    let z_index = computed(move || {
        let order = a.inline_z_order.get();
        let pos = order.iter().position(|id| id == &z_id).unwrap_or(0);
        100i32 + pos as i32
    });

    let max_id = win_id.clone();
    let is_maximized = computed(move || {
        a.area.with(|area| {
            area.floating(max_id.as_str())
                .is_some_and(|w| w.mode == WindowMode::Maximized)
        })
    });

    let info_id = win_id.clone();
    let info = computed(move || {
        floating_window_info(
            a,
            info_id.as_str(),
            false,
            Some(effective_bounds.get()),
            DockTitleBarInsets::default(),
        )
    });

    // Header drag responder (moves window with clamping + live re-dock unless Alt/Ctrl held).
    let drag_start = stored(None::<Bounds<Points>>);
    let drag_id_grant = win_id.clone();
    let drag_id_move = win_id.clone();
    let drag_id_end = win_id.clone();
    let drag_id_cancel = win_id.clone();
    let raise_id_header = win_id.clone();

    let header_id = win_id.clone();
    let header_content = dynamic(move || {
        let info = info.get()?;
        Some(match a.props.render_floating_header.get() {
            Some(r) => r.render(header_id.clone(), info).into_element(),
            None => default_inline_floating_header(a, info).into_element(),
        })
    });

    let header = view()
        .test_id(&format!("floating-header-{}", win_id))
        .flex_row()
        .items_center()
        .flex_shrink(0.0)
        .min_h(DEFAULT_FLOATING_HEADER_HEIGHT)
        .app_class(a.props.floating_header_class)
        .inline_style(a.props.floating_header_style)
        .on_press_down(move || a.raise_inline_window(raise_id_header.as_str()))
        .claim_touches(TouchClaim::on_move().ask(move |request: &ClaimRequest| {
            if is_maximized.get_untracked() || a.props.locked.get_untracked() {
                return;
            }
            let moved = request.event.gesture.delta;
            if moved.x.0.hypot(moved.y.0) >= DRAG_SLOP.0 {
                request.claim();
            }
        }))
        .keep_touches(true)
        .on_responder_grant(move |e: &ResponderEvent| {
            a.raise_inline_window(drag_id_grant.as_str());
            let start = effective_bounds.get_untracked();
            drag_start.replace(Some(start));
            live_drag.set(Some(InlineDragState {
                window_id: drag_id_grant.clone(),
                bounds: start,
            }));
            if untracked(|| a.floating_options().allows_window_drag_redock()) {
                coordinator::start_inline_window_drag(a, drag_id_grant.as_str(), e.page);
            }
        })
        .on_responder_move(move |e: &ResponderEvent| {
            let Some(start) = drag_start.get() else {
                return;
            };
            let next = clamp_inline_bounds(
                Bounds {
                    origin: point(
                        start.origin.x + e.gesture.delta.x,
                        start.origin.y + e.gesture.delta.y,
                    ),
                    size: start.size,
                },
                a.size.get_untracked(),
                untracked(|| a.floating_min_size()),
                untracked(|| a.floating_max_size()),
            );
            live_drag.set(Some(InlineDragState {
                window_id: drag_id_move.clone(),
                bounds: next,
            }));
            if untracked(|| a.floating_options().allows_window_drag_redock()) {
                coordinator::move_inline_window_drag(a, drag_id_move.as_str(), e.page, e.modifiers);
            }
        })
        .on_responder_release(move |e: &ResponderEvent| {
            let start = drag_start.replace(None);
            let final_bounds = live_drag
                .get_untracked()
                .filter(|d| d.window_id == drag_id_end)
                .map(|d| d.bounds)
                .or(start);
            live_drag.set(None);
            let docked = if untracked(|| a.floating_options().allows_window_drag_redock()) {
                coordinator::end_inline_window_drag(a, drag_id_end.as_str(), e.page, e.modifiers)
            } else {
                false
            };
            if !docked && let Some(bounds) = final_bounds {
                a.edit(|area| area.set_floating_bounds(drag_id_end.as_str(), bounds));
            }
        })
        .on_responder_terminate(move |_: &ResponderEvent| {
            drag_start.replace(None);
            live_drag.set(None);
            coordinator::cancel_inline_window_drag(a, drag_id_cancel.as_str());
        })
        .child(header_content);

    let raise_id_frame = win_id.clone();
    let resize_win_id = win_id.clone();

    let mut frame = view()
        .test_id(&format!("floating-window-{}", win_id))
        .absolute()
        .flex_col()
        .overflow_hidden()
        .element_ref(&root_ref)
        .style_with(move |s| {
            let b = effective_bounds.get();
            s.left(b.origin.x)
                .top(b.origin.y)
                .w(b.size.width)
                .h(b.size.height)
                .z_index(z_index.get())
        })
        .app_class(a.props.floating_window_class)
        .inline_style(a.props.floating_window_style)
        .on_press_down(move || a.raise_inline_window(raise_id_frame.as_str()))
        .child(header)
        .child(floating_region(a, win_id.clone(), computed(|| false)))
        .child(drag_preview_for_surface(a, surface_id.clone()));

    // 8-way resize bands (hidden while maximized).
    for dir in ResizeDir::ALL {
        frame = frame.child(inline_resize_band(
            a,
            resize_win_id.clone(),
            dir,
            effective_bounds,
            is_maximized,
            live_drag,
        ));
    }

    frame.into_element()
}

fn default_inline_floating_header(a: AreaCx, info: DockFloatingWindowInfo) -> View {
    let title = info
        .active_panel
        .as_ref()
        .map(|p| p.to_string())
        .unwrap_or_else(|| info.id.to_string());
    let dock_id = info.id.clone();
    let max_id = info.id.clone();
    let close_id = info.id.clone();
    view()
        .flex_1()
        .flex_row()
        .items_center()
        .pl(px(8.0))
        .pr(px(4.0))
        .gap(px(4.0))
        .child(view().flex_1().child(text(title)))
        .child(
            view()
                .test_id(&format!("floating-dock-{}", info.id))
                .on_press(move || a.dock_window(dock_id.as_str(), None))
                .child(text("Dock")),
        )
        .child(
            view()
                .test_id(&format!("floating-maximize-{}", info.id))
                .on_press(move || a.toggle_floating_maximize(max_id.as_str()))
                .child(text(if info.maximized { "Restore" } else { "Max" })),
        )
        .child(
            view()
                .test_id(&format!("floating-close-{}", info.id))
                .on_press(move || a.close_floating_window(close_id.as_str()))
                .child(text("×")),
        )
}

fn inline_resize_band(
    a: AreaCx,
    win_id: SharedString,
    dir: ResizeDir,
    effective_bounds: Memo<Bounds<Points>>,
    is_maximized: Memo<bool>,
    live_drag: Signal<Option<InlineDragState>>,
) -> View {
    let start_bounds = stored(None::<Bounds<Points>>);
    let id_grant = win_id.clone();
    let id_move = win_id.clone();
    let id_end = win_id.clone();

    view()
        .test_id(&format!("floating-resize-{}-{}", dir.name(), win_id))
        .absolute()
        .cursor(dir.cursor())
        .style_when(move || is_maximized.get(), |s| s.hidden())
        .map(|v| match dir {
            ResizeDir::N => v
                .top_0()
                .left(RESIZE_CORNER_SIZE)
                .right(RESIZE_CORNER_SIZE)
                .h(RESIZE_EDGE_THICKNESS),
            ResizeDir::S => v
                .bottom_0()
                .left(RESIZE_CORNER_SIZE)
                .right(RESIZE_CORNER_SIZE)
                .h(RESIZE_EDGE_THICKNESS),
            ResizeDir::W => v
                .left_0()
                .top(RESIZE_CORNER_SIZE)
                .bottom(RESIZE_CORNER_SIZE)
                .w(RESIZE_EDGE_THICKNESS),
            ResizeDir::E => v
                .right_0()
                .top(RESIZE_CORNER_SIZE)
                .bottom(RESIZE_CORNER_SIZE)
                .w(RESIZE_EDGE_THICKNESS),
            ResizeDir::NW => v
                .top_0()
                .left_0()
                .w(RESIZE_CORNER_SIZE)
                .h(RESIZE_CORNER_SIZE),
            ResizeDir::NE => v
                .top_0()
                .right_0()
                .w(RESIZE_CORNER_SIZE)
                .h(RESIZE_CORNER_SIZE),
            ResizeDir::SW => v
                .bottom_0()
                .left_0()
                .w(RESIZE_CORNER_SIZE)
                .h(RESIZE_CORNER_SIZE),
            ResizeDir::SE => v
                .bottom_0()
                .right_0()
                .w(RESIZE_CORNER_SIZE)
                .h(RESIZE_CORNER_SIZE),
        })
        .when(!is_desktop(), |v| v.hit_slop(Edges::all(RESIZE_TOUCH_SLOP)))
        .claim_touches(TouchClaim::on_start().ask(move |request: &ClaimRequest| {
            if !is_maximized.get_untracked() && !a.props.locked.get_untracked() {
                request.claim();
            }
        }))
        .keep_touches(true)
        .on_responder_grant(move |_: &ResponderEvent| {
            a.raise_inline_window(id_grant.as_str());
            let start = effective_bounds.get_untracked();
            start_bounds.replace(Some(start));
            live_drag.set(Some(InlineDragState {
                window_id: id_grant.clone(),
                bounds: start,
            }));
        })
        .on_responder_move(move |e: &ResponderEvent| {
            let Some(start) = start_bounds.get() else {
                return;
            };
            let min = untracked(|| a.floating_min_size());
            let max = untracked(|| a.floating_max_size());
            let resized = dir.apply(start, e.gesture.delta, min, max);
            let clamped = clamp_inline_bounds(resized, a.size.get_untracked(), min, max);
            live_drag.set(Some(InlineDragState {
                window_id: id_move.clone(),
                bounds: clamped,
            }));
        })
        .on_responder_release(move |_: &ResponderEvent| {
            let start = start_bounds.replace(None);
            let final_bounds = live_drag
                .get_untracked()
                .filter(|d| d.window_id == id_end)
                .map(|d| d.bounds)
                .or(start);
            live_drag.set(None);
            if let Some(bounds) = final_bounds {
                a.edit(|area| area.set_floating_bounds(id_end.as_str(), bounds));
            }
        })
        .on_responder_terminate(move |_: &ResponderEvent| {
            start_bounds.replace(None);
            live_drag.set(None);
        })
}

fn inline_tear_off_ghost(a: AreaCx) -> AnyElement {
    let ghost = computed(move || coordinator::tear_off_ghost_for(a.id));
    when(
        move || ghost.with(Option::is_some),
        move || {
            overlay()
                .test_id("dock-tear-off-ghost")
                .pointer_events(PointerEvents::None)
                .focusable(false)
                .opacity(0.75)
                .style_with(move |s| match ghost.get() {
                    Some(g) => {
                        let w = (g.size.width * 0.4).clamp(px(140.0), px(280.0));
                        let h = (g.size.height * 0.4).clamp(px(90.0), px(180.0));
                        s.left(g.local.x - w * 0.5)
                            .top(g.local.y - px(16.0))
                            .w(w)
                            .h(h)
                    }
                    None => s,
                })
                .app_class(a.props.floating_drag_preview_class)
                .inline_style(a.props.floating_drag_preview_style)
                .child(dynamic(move || {
                    let g = ghost.get()?;
                    let tab = untracked(|| super::tab_group::tab_value(a, &g.panel));
                    match (a.props.render_drag_preview.get(), tab) {
                        (Some(r), Some(tab)) => Some(r.render("inline-ghost", tab).into_element()),
                        _ => Some(text(g.panel.key().clone()).into_element()),
                    }
                }))
        },
    )
    .into_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn eight_way_resize_preserves_opposite_edges_and_enforces_min_max() {
        let start = Bounds {
            origin: point(px(100.0), px(100.0)),
            size: size(px(300.0), px(200.0)),
        };
        let min = size(px(260.0), px(180.0));
        let max = Some(size(px(500.0), px(400.0)));

        // SE grows right and bottom, pinning top-left.
        let se = ResizeDir::SE.apply(start, point(px(50.0), px(40.0)), min, max);
        assert_eq!(se.origin, point(px(100.0), px(100.0)));
        assert_eq!(se.size, size(px(350.0), px(240.0)));

        // NW shrinks toward bottom-right, clamped to min while pinning bottom-right (400, 300).
        let nw = ResizeDir::NW.apply(start, point(px(200.0), px(200.0)), min, max);
        assert_eq!(nw.size, min);
        assert_eq!(nw.right(), px(400.0));
        assert_eq!(nw.bottom(), px(300.0));

        // E clamped to max width.
        let e = ResizeDir::E.apply(start, point(px(400.0), px(0.0)), min, max);
        assert_eq!(e.size.width, px(500.0));
        assert_eq!(e.origin, point(px(100.0), px(100.0)));
    }

    #[test]
    fn compact_inline_clamping_keeps_header_inside_area() {
        let raw = Bounds {
            origin: point(px(-500.0), px(-40.0)),
            size: size(px(640.0), px(480.0)),
        };
        let clamped = clamp_inline_bounds(
            raw,
            size(px(400.0), px(600.0)),
            DEFAULT_FLOATING_MIN_SIZE,
            None,
        );
        // Compact (< 600pt): width <= 400 - 24 = 376, height <= 600 - 48 = 552.
        assert_eq!(clamped.size.width, px(376.0));
        assert_eq!(clamped.size.height, px(480.0));
        assert!(clamped.right() >= px(32.0));
        assert!(clamped.top() >= px(0.0));
    }

    fn rect(x: f32, y: f32, w: f32, h: f32) -> Bounds<Points> {
        Bounds::new(point(px(x), px(y)), size(px(w), px(h)))
    }

    fn dual_displays() -> Vec<Display> {
        vec![
            Display::new(
                DisplayId(1),
                rect(0.0, 0.0, 1440.0, 900.0),
                rect(0.0, 25.0, 1440.0, 875.0),
                true,
            ),
            Display::new(
                DisplayId(2),
                rect(1440.0, 0.0, 1920.0, 1080.0),
                rect(1440.0, 0.0, 1920.0, 1080.0),
                false,
            ),
        ]
    }

    #[test]
    fn fit_floating_bounds_preserves_exact_bounds_on_unchanged_connected_monitor() {
        let displays = dual_displays();
        let saved = rect(1600.0, 140.0, 640.0, 480.0);
        let saved_display_bounds = rect(1440.0, 0.0, 1920.0, 1080.0);
        let (bounds, display) = fit_floating_bounds(
            Some(saved),
            Some(DisplayId(2)),
            Some(saved_display_bounds),
            DEFAULT_FLOATING_SIZE,
            &displays,
        );
        assert_eq!(bounds, Some(saved));
        assert_eq!(display, Some(DisplayId(2)));
    }

    #[test]
    fn fit_floating_bounds_translates_relative_offset_when_connected_monitor_moves() {
        // Secondary display (id=2) was originally to the right at x=1440, now moved to the left at x=-1920.
        let moved_displays = vec![
            Display::new(
                DisplayId(1),
                rect(0.0, 0.0, 1440.0, 900.0),
                rect(0.0, 25.0, 1440.0, 875.0),
                true,
            ),
            Display::new(
                DisplayId(2),
                rect(-1920.0, 0.0, 1920.0, 1080.0),
                rect(-1920.0, 0.0, 1920.0, 1080.0),
                false,
            ),
        ];
        // Window was at (+160, +140) relative to DisplayId(2)'s old origin (1440, 0).
        let saved = rect(1600.0, 140.0, 640.0, 480.0);
        let prev_monitor = rect(1440.0, 0.0, 1920.0, 1080.0);
        let (bounds, display) = fit_floating_bounds(
            Some(saved),
            Some(DisplayId(2)),
            Some(prev_monitor),
            DEFAULT_FLOATING_SIZE,
            &moved_displays,
        );
        assert_eq!(bounds, Some(rect(-1760.0, 140.0, 640.0, 480.0)));
        assert_eq!(display, Some(DisplayId(2)));
    }

    #[test]
    fn fit_floating_bounds_clamps_onto_connected_monitor_when_resolution_shrinks() {
        let smaller = vec![Display::new(
            DisplayId(2),
            rect(0.0, 0.0, 1280.0, 720.0),
            rect(0.0, 25.0, 1280.0, 695.0),
            true,
        )];
        // Previously near bottom-right of a 2560x1440 monitor.
        let saved = rect(2100.0, 900.0, 600.0, 500.0);
        let prev_monitor = rect(0.0, 0.0, 2560.0, 1440.0);
        let (bounds, display) = fit_floating_bounds(
            Some(saved),
            Some(DisplayId(2)),
            Some(prev_monitor),
            DEFAULT_FLOATING_SIZE,
            &smaller,
        );
        // Clamped into visible_bounds [0..=680, 25..=220].
        assert_eq!(bounds, Some(rect(680.0, 220.0, 600.0, 500.0)));
        assert_eq!(display, Some(DisplayId(2)));
    }

    #[test]
    fn fit_floating_bounds_centers_and_shrinks_on_primary_when_monitor_disconnected() {
        let primary_only = vec![Display::new(
            DisplayId(1),
            rect(0.0, 0.0, 1440.0, 900.0),
            rect(0.0, 25.0, 1440.0, 875.0),
            true,
        )];
        // Window was on disconnected DisplayId(2) at (1800, 100), 800x600.
        let (bounds, display) = fit_floating_bounds(
            Some(rect(1800.0, 100.0, 800.0, 600.0)),
            Some(DisplayId(2)),
            Some(rect(1440.0, 0.0, 1920.0, 1080.0)),
            DEFAULT_FLOATING_SIZE,
            &primary_only,
        );
        assert_eq!(bounds, Some(rect(320.0, 162.5, 800.0, 600.0)));
        assert_eq!(display, Some(DisplayId(1)));

        // Larger than primary display's visible area: shrinks to fit primary visible_bounds.
        let (shrunk, display) = fit_floating_bounds(
            Some(rect(2000.0, 100.0, 2000.0, 1200.0)),
            Some(DisplayId(2)),
            Some(rect(1440.0, 0.0, 2560.0, 1440.0)),
            DEFAULT_FLOATING_SIZE,
            &primary_only,
        );
        assert_eq!(shrunk, Some(rect(0.0, 25.0, 1440.0, 875.0)));
        assert_eq!(display, Some(DisplayId(1)));
    }
}

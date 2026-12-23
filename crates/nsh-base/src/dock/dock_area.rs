//! `DockArea`: a dockable workspace (`gpui-base`'s `DockArea` with its
//! `TabGroup`s), nested splits of tab groups in the center and docks on the
//! left, right and bottom edges, which the user rearranges by dragging
//! tabs, with no look of its own.
//!
//! # The layout is the app's
//!
//! The area renders a [`DockAreaLayout`] (`layout`, controlled, or
//! `defaultLayout`) and reports every edit as the whole new layout
//! (`onLayoutChange`): a tab dragged to another group or to the edge of
//! one, a tab selected, a split or dock resized, a dock opened or closed, a
//! panel added, moved or closed through the ref's methods. A controlled
//! area shows the edit once the app passes the layout back; an
//! uncontrolled one keeps it itself. Edits run on the layout algebra of
//! [`super::PaneTree`] in the core ([`super::area`]: across the trees of the
//! center and the docks), so a drag never waits for JS.
//!
//! # What it renders
//!
//! Each split is a [`crate::ResizablePanelGroup`] of its children (their
//! handles are the `handle` part), each tab group a group frame
//! (`group`) holding its tab bar (`tabBar`, one `tab` per visible panel)
//! and its content frame (`content`), where every panel of the group is
//! placed and only the displayed one shown; each dock a frame (`dock`)
//! across its edge with a [`crate::ResizeHandle`] (`handle` too) on the
//! side facing the center. Every part takes the app's `<part>Class` and
//! `<part>Style`; what is drawn is the app's render functions':
//!
//! - `renderPanel(panel)`: a panel's content, keyed by its id. The core
//!   keeps what the app's function rendered for a key while any element
//!   places it (`core/renders.rs`), so a panel moved to another group or
//!   region, or a tab switched away from, keeps its JS state: its content
//!   moves rather than being made again.
//! - `renderTab(tab)`: what a tab shows; the area wraps it (a press
//!   selects it, a drag moves it; the `tab` role, selected for screen
//!   readers and `selected:` classes). Without one a tab shows the
//!   panel's key.
//! - `renderDropIndicator`, `renderDock`, `renderEmpty`,
//!   `renderDragPreview`: the placeholder where a drag would land, a dock's
//!   own chrome before its layout, what an empty center shows, and what
//!   follows the pointer during a drag.
//!
//! # Drag and drop
//!
//! A tab is dragged with the core's touch responder (`tab_group.rs`): by
//! a pointer (a mouse, a trackpad, a pen; any press on the desktops) once
//! it moves a few points, by a finger after a long press (as iPadOS's drag
//! and drop), so a tab strip still scrolls under a swipe; an iPad with a
//! trackpad or a phone-width browser window driven by a mouse drags as a
//! desktop does. On the desktop OSes every press counts as a pointer's (a
//! mouse pressed before the hover is picked again, as Linux and Windows do
//! only on the next move, still drags at once), so a finger on a
//! touchscreen laptop drags without the long press. When the drag starts the area measures every group's tab bar,
//! tabs and content frame in the root view's coordinates; each move
//! resolves the target from them (the tab strip inserts at the slot under
//! the pointer, a content frame merges in its middle and splits at its
//! edges: [`super::DropPlaceholderBounds`], `split_placement_at`), shows
//! the drop indicator part over that group (an overlay above the area, so
//! the handles' lines never cover it), and the release applies one
//! move. A locked area, a zoomed one, and the center's last panel when
//! nothing sits beside its group drag nothing.
//!
//! # Docking at an edge
//!
//! A tool panel docks at any edge, as in Visual Studio or Rider. A dock's
//! last panel can be dragged out (or closed): the dock it empties stays in
//! the layout closed and empty, keeping its size (`super::area`), and opens
//! again when a panel comes back. While a tab is dragged, each edge of the
//! area (left, right, bottom) where no open dock with panels is offers a
//! band [`EDGE_DROP_BAND`] deep along it: there the drop indicator covers
//! what the dock would take (its kept size, or the default one, beside the
//! docks that show), `renderDropIndicator` hears the edge (`dock`), and
//! the release makes or reopens that dock with the panel. A tab bar under
//! the pointer comes before the bands, the bands before the groups'
//! content frames.
//!
//! # Where a panel may go
//!
//! A panel's `placements` (`DockPanelOptions`, default every region)
//! limits the regions it may be dropped in or moved to: over a group of a
//! region it may not enter, or an edge whose dock it may not join, a drag
//! shows no indicator and its release does nothing; `addPanel`,
//! `movePanel` and `splitAt` refuse such a move, logged. Taking a panel out
//! is not a placement: `removePanel` and `closePanel` do not check it, nor
//! does a layout the app passes (the app's own word on where panels are).
//!
//! # Its bounds
//!
//! The area is as big as its parent makes it and never more: its root
//! clips and takes no minimum from its content, a dock shows at its size
//! clamped to what the area leaves it (`DockSizing::clamp`, the center's
//! minimum kept) and shrinks with the rest when even that does not fit, and
//! the splits' minimum sizes yield to a group smaller than their sum.
//!
//! # Compact width
//!
//! Below 600 points of the area's own width, as it is laid out (phones,
//! narrow split views, windows and containers: NSH is embedded, so a dock
//! in a narrow pane of a wide window is compact too; the window's width
//! stands in until the area is laid out; `compact` decides instead when
//! set) the layout keeps its data
//! and changes its presentation (`compact.rs`): the center shows one tab
//! group at a time, its tab bar listing every center panel; the side docks
//! are drawers over the center from their edge and the bottom dock a sheet,
//! one presented at a time (none at first: `toggleDock` presents one),
//! dismissed by a press on its backdrop, Escape or back, or when its last
//! panel closes; the layout's `open` stays the full presentation's. A drag
//! there only reorders tabs: no edge docks.

use std::{cell::RefCell, collections::HashMap, rc::Rc};

use nsh_core::{
    desktop::{WindowFrame, WindowMode},
    element::{
        Renderer, Style,
        desktop::{self, WindowRef, current_window},
        watch_measure,
    },
    geometry::{Axis, Bounds, Edges, Point, Points, Size},
    prelude::*,
};

use super::{
    PANEL_MIN_SIZE,
    area::{Area, AreaDockTarget, AreaRegion, Shape},
    coordinator::{self, SurfaceId, SurfaceRegistration},
    dock_placement::DockSizing,
    floating::{
        DEFAULT_FLOATING_MIN_SIZE, DEFAULT_FLOATING_SIZE, DEFAULT_TEAR_OFF_THRESHOLD,
        DockBackTarget, DockFloatOptions, DockFloating, DockFloatingOptions,
        DockFloatingWindowInfo, EffectiveFloatingMode,
    },
    layout::{InsertTarget, NodeId, PanelId},
    state::DockPlacement,
    tab_bar::{DockSlotEntry, ExternalBarReg},
    value::DockAreaLayout,
};
use crate::resizable::{
    HANDLE_SIZE, HandleEdge, ResizeHandleContext, ShowHandles, resizable_panel,
    resizable_panel_group, resize_handle,
};

/// Below this width of its own the area presents itself compactly.
const COMPACT_WIDTH: Points = px(600.0);

// --- The values JS exchanges ------------------------------------------------

/// A panel, as `renderPanel` renders it.
#[derive(Clone, Debug, Default, PartialEq, JsObject)]
#[non_exhaustive]
pub struct DockPanel {
    /// The panel's key, as the layout lists it.
    pub id: PanelId,
}

/// A tab, as `renderTab`, `renderDragPreview`, `renderToolbar` and
/// `renderTabBarPrefix` render it.
#[derive(Clone, Debug, Default, PartialEq, JsObject)]
#[non_exhaustive]
pub struct DockTab {
    /// The panel's key.
    pub panel: PanelId,
    /// The id of the tab group it is in.
    pub group: u64,
    /// Its place among the group's visible tabs.
    pub index: usize,
    /// It is the group's displayed tab.
    pub active: bool,
    /// The area would close it (`closePanel`): it is closable, and its
    /// group may give it away.
    pub closable: bool,
    /// Its group is zoomed.
    pub zoomed: bool,
}

/// Where a drag would land, as `renderDropIndicator` renders it.
#[derive(Clone, Debug, Default, PartialEq, JsObject)]
#[non_exhaustive]
pub struct DockDropIndicator {
    /// The id of the tab group it lands on. A drop at an edge (`dock`)
    /// lands in that dock's first tab group; when the dock has none yet
    /// (it is made, or was emptied) this is 0 and names no group.
    pub group: u64,
    /// The edge of the group it splits off (`null`: into the group).
    #[prop(skip_none)]
    pub side: Option<Placement>,
    /// The slot in the group's tab bar it goes to, when dropped on the bar.
    /// A drag over a tab bar shows the area's insertion line rather than
    /// the indicator, so `renderDropIndicator` is not called for one and
    /// this is kept for compatibility.
    #[prop(skip_none)]
    pub index: Option<usize>,
    /// The edge it docks at (`null`: onto a group): the release makes or
    /// reopens the dock there with the panel, and the indicator covers what
    /// the dock would take.
    #[prop(skip_none)]
    pub dock: Option<DockPlacement>,
}

/// A dock, as `renderDock` renders it.
#[derive(Clone, Debug, PartialEq, JsObject)]
#[non_exhaustive]
pub struct DockInfo {
    /// Its edge.
    pub placement: DockPlacement,
    /// Whether it is open.
    pub open: bool,
    /// Its size across its edge, in points.
    pub size: Points,
    /// Whether dragging its edge below its minimum closes it.
    pub collapsible: bool,
}

impl Default for DockInfo {
    fn default() -> Self {
        Self {
            placement: DockPlacement::Left,
            open: true,
            size: super::Dock::DEFAULT_SIZE,
            collapsible: true,
        }
    }
}

/// What a panel allows (`panels`), the app's counterpart of `gpui-base`'s
/// `Panel` hooks; a panel not listed allows everything.
#[derive(Clone, Debug, Default, PartialEq, JsObject)]
#[non_exhaustive]
pub struct DockPanelOptions {
    /// The panel's key.
    pub id: PanelId,
    /// It may be closed (default true).
    #[prop(skip_none)]
    pub closable: Option<bool>,
    /// Its group may zoom while it is displayed (default true).
    #[prop(skip_none)]
    pub zoomable: Option<bool>,
    /// It shows (default true): a hidden panel keeps its place and comes
    /// back there; a group or split whose panels are all hidden takes no
    /// space.
    #[prop(skip_none)]
    pub visible: Option<bool>,
    /// The regions it may be dropped in or moved to (default every one):
    /// a drag shows no drop indicator over a region not listed (a group
    /// there, or the edge of its dock) and its release does nothing there;
    /// `addPanel`, `movePanel` and `splitAt` refuse it, logged. `["center"]`
    /// keeps a document in the center, `["left", "right", "bottom"]` a tool
    /// panel on the edges. Removing a panel (`removePanel`, `closePanel`)
    /// and the layout the app passes are not checked.
    #[prop(skip_none)]
    pub placements: Option<Vec<DockPlacement>>,
    /// Whether this panel may be torn off into a floating window (default
    /// `true` when floating is enabled, orthogonal to `placements`).
    #[prop(skip_none)]
    pub floatable: Option<bool>,
    /// Whether this panel should be persisted across sessions (default
    /// `true`). Set to `false` for transient panels such as settings or
    /// keymap editors.
    #[prop(skip_none)]
    pub persist: Option<bool>,
    /// Whether this panel may dock into any `DockArea` (default `true`). When
    /// `false`, the panel is floating-only and rejects all docked placements,
    /// drag-over highlights, and programmatic docking.
    #[prop(skip_none)]
    pub dockable: Option<bool>,
    /// Optional allow-list of `DockArea` `dockId`s this panel may dock into
    /// (default: any `DockArea` in its group).
    #[prop(skip_none)]
    pub allowed_docks: Option<Vec<SharedString>>,
}

impl DockPanelOptions {
    /// The options of panel `id`, everything allowed.
    pub fn new(id: impl Into<PanelId>) -> Self {
        Self {
            id: id.into(),
            ..Default::default()
        }
    }

    /// The options with the panel kept to `placements`.
    pub fn with_placements(mut self, placements: impl IntoIterator<Item = DockPlacement>) -> Self {
        self.placements = Some(placements.into_iter().collect());
        self
    }

    /// Sets whether this panel may be torn off into a floating window.
    pub fn with_floatable(mut self, floatable: bool) -> Self {
        self.floatable = Some(floatable);
        self
    }

    /// Sets whether this panel should be persisted across sessions.
    pub fn with_persist(mut self, persist: bool) -> Self {
        self.persist = Some(persist);
        self
    }

    /// Sets whether this panel may dock into any `DockArea`.
    pub fn with_dockable(mut self, dockable: bool) -> Self {
        self.dockable = Some(dockable);
        self
    }

    /// Restricts docking of this panel to `DockArea`s whose `dockId` is in
    /// `docks`.
    pub fn with_allowed_docks(
        mut self,
        docks: impl IntoIterator<Item = impl Into<SharedString>>,
    ) -> Self {
        self.allowed_docks = Some(docks.into_iter().map(Into::into).collect());
        self
    }

    /// Whether the panel may be dropped in or moved to region `placement`.
    pub fn allows(&self, placement: DockPlacement) -> bool {
        self.placements
            .as_ref()
            .is_none_or(|placements| placements.contains(&placement))
    }

    /// Whether the panel may be torn off into a floating window.
    pub fn is_floatable(&self) -> bool {
        self.floatable.unwrap_or(true)
    }

    /// Whether the panel should be persisted across sessions (default `true`).
    pub fn is_persistent(&self) -> bool {
        self.persist.unwrap_or(true)
    }

    /// Whether the panel may dock into any `DockArea` (default `true`).
    pub fn is_dockable(&self) -> bool {
        self.dockable.unwrap_or(true)
    }

    /// Whether the panel may dock into a `DockArea` with `dock_id`.
    pub fn allows_dock(&self, dock_id: &str) -> bool {
        if !self.is_dockable() {
            return false;
        }
        self.allowed_docks
            .as_ref()
            .is_none_or(|docks| docks.iter().any(|id| id.as_str() == dock_id))
    }
}

/// Where `movePanel` puts a panel.
#[derive(Clone, Debug, Default, PartialEq, JsObject)]
#[non_exhaustive]
pub struct DockTarget {
    /// The id of the container it goes to or beside (a tab group's for
    /// `index`).
    pub group: u64,
    /// The edge of `group` it splits off into a new tab group (`null`:
    /// into the tab group).
    #[prop(skip_none)]
    pub side: Option<Placement>,
    /// Its slot among the group's tabs (default: last).
    #[prop(skip_none)]
    pub index: Option<usize>,
    /// It becomes the displayed tab (default true).
    #[prop(skip_none)]
    pub activate: Option<bool>,
    /// Its slot along the new split, in points, when it splits (default:
    /// half of what it lands beside).
    #[prop(skip_none)]
    pub size: Option<Points>,
}

impl DockTarget {
    fn insert_target(&self) -> InsertTarget {
        let node = NodeId::from_u64(self.group);
        match self.side {
            Some(placement) => InsertTarget::Split {
                node,
                placement,
                size: self.size,
            },
            None => InsertTarget::Tabs {
                node,
                ix: self.index,
                activate: self.activate.unwrap_or(true),
            },
        }
    }
}

/// Configuration for integrated Obsidian-style `y = 0` top-edge tab bars on
/// [`DockArea`].
#[derive(Clone, Copy, Debug, Default, PartialEq, JsObject)]
#[non_exhaustive]
pub struct DockTitleBarOptions {
    /// Height in points for top-edge tab bars (typically `win.titleBar().height`).
    pub height: Points,
    /// Reserved top-left inset in points relative to the `DockArea`'s own left edge
    /// (e.g. macOS traffic lights minus any leading sidebar/rail width).
    #[prop(skip_none)]
    pub left_inset: Option<Points>,
    /// Reserved top-right inset in points relative to the `DockArea`'s own right edge
    /// (e.g. Windows/Linux caption buttons).
    #[prop(skip_none)]
    pub right_inset: Option<Points>,
}

impl DockTitleBarOptions {
    /// Creates title-bar options with `height` and no corner insets.
    pub fn new(height: Points) -> Self {
        Self {
            height,
            left_inset: None,
            right_inset: None,
        }
    }

    /// Sets the reserved top-left inset in points.
    pub fn with_left_inset(mut self, inset: Points) -> Self {
        self.left_inset = Some(inset);
        self
    }

    /// Sets the reserved top-right inset in points.
    pub fn with_right_inset(mut self, inset: Points) -> Self {
        self.right_inset = Some(inset);
        self
    }
}

/// Surface-scoped title-bar geometry context provided by `area_view` (main
/// surface) and `native_floating_window` (each floating OS window) so top-edge
/// tab bars compute exact corner-inset avoidance relative to their own surface.
#[derive(Clone, Copy)]
pub(crate) struct SurfaceTitleBarContext {
    pub(crate) root: ElementRef,
    pub(crate) surface_size: Signal<Size<Points>>,
    pub(crate) options: Memo<Option<DockTitleBarOptions>>,
}

// --- The component ----------------------------------------------------------

/// The props of [`DockArea`].
#[derive(Debug, Clone, Copy, PartialEq, Props)]
pub struct DockAreaProps {
    /// The layout (controlled): the app owns it, passing back what
    /// `onLayoutChange` reports. Without it the area keeps its own,
    /// starting from `defaultLayout`.
    pub layout: Prop<Option<DockAreaLayout>>,
    /// The layout at first, while `layout` is not set.
    pub default_layout: Prop<Option<DockAreaLayout>>,
    /// Nothing is rearranged: no drags, no drops, no closes.
    #[prop(default)]
    pub locked: Prop<bool>,
    /// The compact presentation (one group in the center, the docks as
    /// drawers and a sheet) when true, the full one when false; by default
    /// compact below 600 points of the area's own width.
    pub compact: Prop<Option<bool>>,
    /// What each panel allows (closable, zoomable, visible, the regions it
    /// may go to), by key.
    #[prop(default)]
    pub panels: Prop<Vec<DockPanelOptions>>,
    /// A panel's content, keyed by its id: it keeps its state as the panel
    /// moves between groups and docks.
    pub render_panel: Prop<Option<Renderer<DockPanel>>>,
    /// What a tab shows (the panel's key without one); the area makes it
    /// the tab: a press selects it, a drag moves it. It is one view inside
    /// the tab, so a row of a title and a close button is a `flex-row` view
    /// of them.
    pub render_tab: Prop<Option<Renderer<DockTab>>>,
    /// The toolbar at the end of a tab group's tab bar, given its displayed
    /// tab: that panel's actions (as a GPUI dock panel's toolbar buttons).
    pub render_toolbar: Prop<Option<Renderer<DockTab>>>,
    /// What a tab group's tab bar starts with, before its tabs, given its
    /// displayed tab: room or controls that stay put while the tabs scroll
    /// (`TabBar::prefix` in GPUI Kit).
    pub render_tab_bar_prefix: Prop<Option<Renderer<DockTab>>>,
    /// What shows where a drag would land, placed over the part of the
    /// group it would take (at an edge: over what the dock would take). Not
    /// called for a tab bar's slot: there the area draws an insertion line
    /// between the tabs instead.
    pub render_drop_indicator: Prop<Option<Renderer<DockDropIndicator>>>,
    /// A dock's own chrome (a title strip, a collapse button), before its
    /// layout.
    pub render_dock: Prop<Option<Renderer<DockInfo>>>,
    /// What an empty center shows.
    pub render_empty: Prop<Option<Renderer<DockPlacement>>>,
    /// What follows the pointer while a tab is dragged.
    pub render_drag_preview: Prop<Option<Renderer<DockTab>>>,
    /// The classes of each tab group's frame.
    pub group_class: Prop<Option<SharedString>>,
    /// The style of each tab group's frame.
    #[prop(default)]
    pub group_style: Prop<Style>,
    /// The classes of each tab bar: its height, surface and border. Its
    /// tabs are a row in a horizontal scroll view inside it, so tabs that
    /// do not fit scroll; space them with `tab_class`.
    pub tab_bar_class: Prop<Option<SharedString>>,
    /// The style of each tab bar.
    #[prop(default)]
    pub tab_bar_style: Prop<Style>,
    /// The classes of each tab (`selected:` for the displayed one).
    pub tab_class: Prop<Option<SharedString>>,
    /// The style of each tab.
    #[prop(default)]
    pub tab_style: Prop<Style>,
    /// The classes of each group's content frame, where its panels show.
    pub content_class: Prop<Option<SharedString>>,
    /// The style of each group's content frame.
    #[prop(default)]
    pub content_style: Prop<Style>,
    /// The classes of the drop indicator.
    pub drop_indicator_class: Prop<Option<SharedString>>,
    /// The style of the drop indicator.
    #[prop(default)]
    pub drop_indicator_style: Prop<Style>,
    /// The classes of the indicator of each handle, between the groups of
    /// a split and at each dock's edge (`group-hover:` and `group-active:`
    /// restyle it while the pointer is over the handle and while it is
    /// dragged).
    pub handle_class: Prop<Option<SharedString>>,
    /// The style of the indicator of each handle.
    #[prop(default)]
    pub handle_style: Prop<Style>,
    /// The classes of the thumb of each handle: a grip centered on its
    /// indicator, drawn upright as on a vertical line and turned a quarter
    /// on a horizontal one (`ResizablePanelGroup`'s `handleThumbClass`).
    pub handle_thumb_class: Prop<Option<SharedString>>,
    /// The style of the thumb of each handle.
    #[prop(default)]
    pub handle_thumb_style: Prop<Style>,
    /// What is inside the indicator of each handle between the groups of a
    /// split, drawn again when the handle's state changes: a grip, an icon
    /// (`ResizablePanelGroup`'s `renderHandle`). The handles at the docks'
    /// edges keep the indicator the classes style.
    pub render_handle: Prop<Option<Renderer<ResizeHandleContext>>>,
    /// What screen readers say for each handle (an `adjustable` element):
    /// what dragging it resizes.
    pub handle_accessibility_label: Prop<Option<SharedString>>,
    /// The classes of each dock's frame.
    pub dock_class: Prop<Option<SharedString>>,
    /// The style of each dock's frame.
    #[prop(default)]
    pub dock_style: Prop<Style>,
    /// Compact: the classes of the side docks' drawers.
    pub drawer_class: Prop<Option<SharedString>>,
    /// Compact: the style of the side docks' drawers.
    #[prop(default)]
    pub drawer_style: Prop<Style>,
    /// Compact: the classes of the bottom dock's sheet.
    pub sheet_class: Prop<Option<SharedString>>,
    /// Compact: the style of the bottom dock's sheet.
    #[prop(default)]
    pub sheet_style: Prop<Style>,
    /// Compact: the classes of the backdrop behind an open drawer or
    /// sheet, which takes the presses that close it.
    pub backdrop_class: Prop<Option<SharedString>>,
    /// Compact: the style of the backdrop.
    #[prop(default)]
    pub backdrop_style: Prop<Style>,
    /// Shared drag-and-drop group id coordinating two or more `<DockArea>`
    /// instances (even across separate desktop `<Window>`s) and their floating
    /// windows.
    pub group: Prop<Option<SharedString>>,
    /// Optional identifier matching an external `<DockTabBar>` inside a
    /// `<DockScope>` (default `"default"`).
    pub dock_id: Prop<Option<SharedString>>,
    /// Enable detachable floating windows (`true` / `false` or a
    /// [`DockFloatingOptions`] object; default disabled).
    pub floating: Prop<Option<DockFloating>>,
    /// Custom header renderer for each detached floating window (both native
    /// desktop hidden-titlebar windows and inline fake windows).
    pub render_floating_header: Prop<Option<Renderer<DockFloatingWindowInfo>>>,
    /// Classes applied to each detached floating window's container frame.
    pub floating_window_class: Prop<Option<SharedString>>,
    /// Inline style applied to each detached floating window's container frame.
    #[prop(default)]
    pub floating_window_style: Prop<Style>,
    /// Classes applied to each detached floating window's header bar.
    pub floating_header_class: Prop<Option<SharedString>>,
    /// Inline style applied to each detached floating window's header bar.
    #[prop(default)]
    pub floating_header_style: Prop<Style>,
    /// Classes applied to the Option A tear-off drag-ghost preview.
    pub floating_drag_preview_class: Prop<Option<SharedString>>,
    /// Inline style applied to the Option A tear-off drag-ghost preview.
    #[prop(default)]
    pub floating_drag_preview_style: Prop<Style>,
    /// Integrated top-edge titlebar configuration: top-row tab bars sit at
    /// `y = 0` with height `titleBar.height`, window-drag on empty bar space,
    /// and dynamic corner-inset avoidance (`leftInset`, `rightInset`).
    pub title_bar: Prop<Option<DockTitleBarOptions>>,
}

/// The events of a [`DockArea`].
#[derive(Debug, Clone, PartialEq, Event)]
#[allow(
    clippy::large_enum_variant,
    reason = "one event per edit, handed on as it is"
)]
pub enum DockAreaEvent {
    /// The layout changed (a drag, a selection, a resize, a dock opened or
    /// closed, a method of the ref): the whole new layout, every id in it.
    /// Pass it back as `layout` (and save it, debounced: it comes on every
    /// edit).
    #[args(layout)]
    LayoutChange(DockAreaLayout),
    /// A panel became, or stopped being, the displayed tab of its group
    /// (a closed dock displays none). Once per change; a panel that leaves
    /// is not told `false`: `onPanelRemove` is its end.
    #[args(panel, active)]
    PanelActiveChange(PanelId, bool),
    /// A panel left the area for good (closed or removed, or not in a new
    /// layout); one moved never hears it.
    #[args(panel)]
    PanelRemove(PanelId),
    /// A group zoomed in (with the panel it displays) or out (`null`).
    #[args(panel)]
    ZoomChange(Option<PanelId>),
    /// A dock opened or closed, as it shows: in the full presentation its
    /// `open` changed; at compact width it was presented as a drawer (a
    /// sheet at the bottom) or dismissed. At first it reports where what
    /// shows differs from the layout's `open` (a compact area presents no
    /// dock), so an app that starts from the layout follows it with this
    /// event alone.
    #[args(placement, open)]
    DockOpenChange(DockPlacement, bool),
    /// Desktop only (macOS, Windows, Linux): a tab was dragged out of the
    /// area's window and released there, outside it. The layout does not
    /// change: to tear the panel off, open a window (`Window.open`, placed
    /// at `screen_point` when there is one) and move the panel into an
    /// area there. `screen_point` is where the pointer lifted, in screen
    /// coordinates (`Window.open`'s `defaultPosition`); `None` where the platform
    /// does not tell a window where it is on screen (Linux). An area in a
    /// modal (a `Dialog`) reports nothing.
    #[args(panel, screen_point)]
    PanelDropOutside(PanelId, Option<Point<Points>>),
}

/// The methods of a [`DockArea`]'s ref.
pub struct DockAreaApi {
    a: AreaCx,
}

#[methods]
impl DockAreaApi {
    /// The layout shown.
    pub fn layout(&self) -> DockAreaLayout {
        self.a.area.get_untracked().to_layout()
    }

    /// Adds panel `panel` to region `placement` (default the center): into
    /// its first tab group, displayed; a dock missing there is made,
    /// `size` across, and an empty one (its last panel left) opens again. A
    /// panel the area holds moves there. A region the panel's `placements`
    /// leave out refuses it.
    pub fn add_panel(
        &self,
        panel: PanelId,
        placement: Option<DockPlacement>,
        size: Option<Points>,
    ) {
        let placement = placement.unwrap_or(DockPlacement::Center);
        if self.a.may_enter("addPanel", &panel, Some(placement)) {
            self.a.edit(|area| area.add_panel(panel, placement, size));
        }
    }

    /// Removes panel `panel`, whatever its options say (a dock it empties
    /// closes).
    pub fn remove_panel(&self, panel: PanelId) {
        if self.a.has_panel("removePanel", &panel) {
            self.a.edit(|area| area.remove_panel(panel.as_str()));
        }
    }

    /// Closes panel `panel` as its tab would: unless the area is locked,
    /// the panel is not closable, or it is the center's last panel, in a
    /// group with nothing beside it (a dock it empties closes).
    pub fn close_panel(&self, panel: PanelId) {
        if self.a.has_panel("closePanel", &panel) {
            self.a.close(&panel);
        }
    }

    /// Moves panel `panel` to `target` (a panel the area does not hold yet
    /// is added there), unless the panel's `placements` leave out the
    /// target's region. A dock it empties closes.
    pub fn move_panel(&self, panel: PanelId, target: DockTarget) {
        let target = target.insert_target();
        let (known, node) = match target {
            InsertTarget::Tabs { node, .. } => (self.a.has_group("movePanel", node), node),
            InsertTarget::Split { node, .. } => (self.a.has_node("movePanel", node), node),
        };
        if known && self.a.may_enter_node("movePanel", &panel, node) {
            self.a.edit(|area| area.move_panel(panel, target));
        }
    }

    /// Puts panel `panel` in a new tab group on the `side` of container
    /// `group`, unless the panel's `placements` leave out its region.
    pub fn split_at(&self, group: u64, panel: PanelId, side: Placement) {
        let node = NodeId::from_u64(group);
        if self.a.has_node("splitAt", node) && self.a.may_enter_node("splitAt", &panel, node) {
            self.a.edit(|area| area.split_at(node, panel, side, None));
        }
    }

    /// Displays panel `panel` in its group.
    pub fn select_panel(&self, panel: PanelId) {
        if self.a.has_panel("selectPanel", &panel) {
            self.a.select(&panel);
        }
    }

    /// Displays tab `index` of tab group `group`.
    pub fn select_tab(&self, group: u64, index: usize) {
        let node = NodeId::from_u64(group);
        if !self.a.has_group("selectTab", node) {
            return;
        }
        let count = self
            .a
            .latest(|area| area.group(node).map_or(0, |group| group.panels.len()));
        if index >= count {
            log::warn!(
                "DockArea.selectTab: tab {index} out of range (group {group} has {count} tabs)"
            );
            return;
        }
        self.a.edit(|area| area.set_active(node, index));
    }

    /// Opens the dock at `placement` when it is closed, closes it when it
    /// is open (unless it is not collapsible). At compact width it
    /// presents the dock as a drawer (a sheet at the bottom), dismissing
    /// the one presented, or dismisses it; the layout stays as it is.
    pub fn toggle_dock(&self, placement: DockPlacement) {
        if self.a.has_dock("toggleDock", placement) {
            let open = self.a.is_dock_open_untracked(placement);
            self.a.set_dock_open(placement, !open);
        }
    }

    /// Opens (`true`) or closes the dock at `placement` (at compact width:
    /// presents or dismisses it, as `toggleDock`).
    pub fn set_dock_open(&self, placement: DockPlacement, open: bool) {
        if self.a.has_dock("setDockOpen", placement) {
            self.a.set_dock_open(placement, open);
        }
    }

    /// Sets the size of the dock at `placement` across its edge (never
    /// below 100 points).
    pub fn set_dock_size(&self, placement: DockPlacement, size: Points) {
        if self.a.has_dock("setDockSize", placement) {
            self.a.edit(|area| area.set_dock_size(placement, size));
        }
    }

    /// Zooms tab group `group` in (it fills the area) or, when it is
    /// zoomed, out; without `group`, the zoomed group out.
    pub fn toggle_zoom(&self, group: Option<u64>) {
        match group {
            Some(group) => {
                let node = NodeId::from_u64(group);
                if self.a.has_group("toggleZoom", node) {
                    self.a.toggle_zoom(node);
                }
            }
            None => self.a.set_zoom(None),
        }
    }

    /// The zoomed tab group's id (`null`: none).
    pub fn zoomed_group(&self) -> Option<u64> {
        self.a.zoomed.get_untracked().map(NodeId::as_u64)
    }

    /// The id of the tab group holding panel `panel`.
    pub fn group_of(&self, panel: PanelId) -> Option<u64> {
        self.a
            .area
            .with_untracked(|area| area.group_of_panel(panel.as_str()))
            .map(NodeId::as_u64)
    }

    /// Detaches panel `panel` into a new floating window (remembering its
    /// prior dock location in `lastDocked`).
    pub fn float_panel(&self, panel: PanelId, options: Option<DockFloatOptions>) {
        if !self.a.has_panel("floatPanel", &panel) {
            return;
        }
        if !untracked(|| self.a.floatable(&panel)) {
            log::warn!("DockArea.floatPanel: panel `{panel}` is not floatable");
            return;
        }
        let opts = options.unwrap_or_default();
        let mut created = None;
        self.a.edit(|area| {
            created = area.detach_panel(
                panel,
                opts.bounds,
                opts.display,
                opts.always_on_top.unwrap_or(false),
            );
            created.is_some()
        });
        if let Some(id) = created {
            self.a.raise_inline_window(id.as_str());
        }
    }

    /// Detaches tab group `group` into a new floating window, preserving its
    /// tabs and active tab.
    pub fn float_group(&self, group: u64, options: Option<DockFloatOptions>) {
        let node = NodeId::from_u64(group);
        if !self.a.has_group("floatGroup", node) {
            return;
        }
        let all_floatable = untracked(|| {
            self.a.latest(|area| {
                area.group(node)
                    .is_some_and(|g| g.panels.iter().all(|p| self.a.floatable(p)))
            })
        });
        if !all_floatable {
            log::warn!("DockArea.floatGroup: group {group} contains a non-floatable panel");
            return;
        }
        let opts = options.unwrap_or_default();
        let mut created = None;
        self.a.edit(|area| {
            created = area.detach_group(
                node,
                opts.bounds,
                opts.display,
                opts.always_on_top.unwrap_or(false),
            );
            created.is_some()
        });
        if let Some(id) = created {
            self.a.raise_inline_window(id.as_str());
        }
    }

    /// Docks panel `panel` back into `target` (or its remembered `lastDocked`
    /// location when `target` is omitted).
    pub fn dock_panel(&self, panel: PanelId, target: Option<DockBackTarget>) {
        if self.a.has_panel("dockPanel", &panel) {
            self.a.dock_panel_back(&panel, target);
        }
    }

    /// Docks every panel of floating window `windowId` back into `target` (or
    /// its remembered `lastDocked` location when `target` is omitted) and
    /// removes the floating window.
    pub fn dock_window(&self, window_id: SharedString, target: Option<DockBackTarget>) {
        if self.a.has_floating("dockWindow", window_id.as_str()) {
            self.a.dock_window(window_id.as_str(), target);
        }
    }

    /// Closes floating window `windowId` and removes its panels.
    pub fn close_floating_window(&self, window_id: SharedString) {
        if self
            .a
            .has_floating("closeFloatingWindow", window_id.as_str())
        {
            self.a.close_floating_window(window_id.as_str());
        }
    }

    /// Brings floating window `windowId` to the front and focuses it.
    pub fn focus_floating_window(&self, window_id: SharedString) {
        if self
            .a
            .has_floating("focusFloatingWindow", window_id.as_str())
        {
            self.a.focus_floating_window(window_id.as_str());
        }
    }

    /// Updates floating window `windowId`'s bounds.
    pub fn set_floating_bounds(&self, window_id: SharedString, bounds: Bounds<Points>) {
        if self.a.has_floating("setFloatingBounds", window_id.as_str()) {
            self.a.set_floating_bounds(window_id.as_str(), bounds);
        }
    }

    /// Toggles maximized mode on floating window `windowId`.
    pub fn toggle_floating_maximize(&self, window_id: SharedString) {
        if self
            .a
            .has_floating("toggleFloatingMaximize", window_id.as_str())
        {
            self.a.toggle_floating_maximize(window_id.as_str());
        }
    }
}

/// A dockable workspace (`gpui-base`'s `DockArea`): splits of tab groups in
/// the center and docks on its left, right and bottom edges, which the
/// user rearranges by dragging tabs between groups, to the edges of a
/// group (a new split), onto a tab bar or to an edge of the area (a dock
/// there, as in Visual Studio or Rider), resizes by dragging the splits'
/// and docks' handles, and closes and zooms through the ref. It owns the
/// behavior (the drags, run natively, resizing, selection, the rules of
/// what may move and close, focus of the tab role) and draws nothing: the
/// app's render functions draw the panels and tabs (`renderPanel`, keyed by
/// panel, so a panel keeps its state wherever it moves; `renderTab`) and
/// the optional parts (`renderDropIndicator`, `renderDock`, `renderEmpty`,
/// `renderDragPreview`), and its `<part>Class` / `<part>Style` props style
/// every part. The layout is controlled (`layout` with `onLayoutChange`,
/// or `defaultLayout`). Below 600 points of its own width (or with
/// `compact`) it shows one group at a time and its docks as drawers and a
/// sheet.
#[component(methods = DockAreaApi)]
pub fn DockArea(props: DockAreaProps, cx: Scope<DockAreaEvent>) -> impl IntoElement {
    let a = AreaCx::new(props, move |event| cx.emit(event), true);
    cx.methods(DockAreaApi { a });
    area_view(a)
}

/// The view of area `a`: what `DockArea` renders, and what another
/// component of `nsh/base` built on the area renders in its own view
/// (`SplitView`), so the slots it places in the panels are its own.
pub(crate) fn area_view(a: AreaCx) -> View {
    a.watch();
    let owner_window = desktop::current_window();
    let main_surface = SurfaceId::Main(a.id);
    coordinator::register_surface(SurfaceRegistration {
        surface_id: main_surface.clone(),
        area: a,
        owner_window: owner_window.clone(),
        root: a.root,
        center_el: Some(a.center_el),
        is_native_window: is_desktop() && !crate::terminal::is_terminal(),
    });
    owner_window.on_dock_drag(move |event| {
        coordinator::handle_window_dock_drag(main_surface.clone(), event);
    });
    let main_title_bar = computed(move || {
        a.props
            .title_bar
            .get()
            .filter(|tb| tb.height.0.is_finite() && tb.height > Points::ZERO)
    });
    provide_context(SurfaceTitleBarContext {
        root: a.root,
        surface_size: a.size,
        options: main_title_bar,
    });
    super::tab_group::cancel_drag_on_escape(a);
    // Where it is in its root view, in the batch that moves it (also when
    // a container around it moved it without changing its frame).
    watch_measure(
        move || a.root.node(),
        move |m: &Measurement, root: Size<Points>| {
            a.root_size.replace(root);
            // A terminal sizes the area by its content (a row or two), not
            // its parent: the drawers keep the window's edges there, or the
            // sheet would sit above the area's top, off the screen.
            if crate::terminal::is_terminal() {
                return;
            }
            a.insets.set(Edges {
                top: m.page.y,
                right: root.width - (m.page.x + m.frame.size.width),
                bottom: root.height - (m.page.y + m.frame.size.height),
                left: m.page.x,
            });
        },
    );
    // Its size is its parent's: what it holds never makes it bigger (no
    // minimum from its content), and what does not fit is clipped.
    view()
        .relative()
        .flex_row()
        .overflow_hidden()
        .min_w(px(0.0))
        .min_h(px(0.0))
        // A terminal keeps no percentage height for a box of content: the
        // area grows into its parent's room instead.
        .when(crate::terminal::is_terminal(), |v| v.flex_grow(1.0))
        .element_ref(&a.root)
        .on_layout(move |frame: &Bounds<Points>| a.size.set(frame.size))
        .child(
            when(
                move || a.compact.get(),
                move || super::compact::compact_view(a),
            )
            .otherwise(move || regular_view(a)),
        )
        .child(super::floating::floating_host(a))
        .child(super::tab_group::drop_indicator(a))
        .child(super::tab_group::drop_line(a))
        .child(drag_preview_for_surface(a, SurfaceId::Main(a.id)))
        .child(super::floating::drag_preview_popup_host(a))
        .child(super::floating::tear_off_ghost_host(a))
}

// --- The area's state -------------------------------------------------------

/// What a drag of a tab is about, and where it would land.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct TabDrag {
    pub(crate) panel: PanelId,
    /// The group it came from (`None`: the compact strip's).
    pub(crate) source: Option<NodeId>,
    /// The pointer, in the root view's coordinates.
    pub(crate) pointer: Point<Points>,
    pub(crate) target: Option<DropAt>,
}

/// Where a drag would land.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct DropAt {
    /// The tab group it lands on (`None`: at an edge whose dock has none).
    pub(crate) group: Option<NodeId>,
    pub(crate) side: Option<Placement>,
    pub(crate) index: Option<usize>,
    /// The group's content frame (at an edge: what the dock would take),
    /// in the root view's coordinates.
    pub(crate) content: Bounds<Points>,
    /// The edge it docks at.
    pub(crate) edge: Option<DockPlacement>,
    /// Over a tab bar (`index` some): the insertion line at the slot, in
    /// the root view's coordinates, drawn instead of the drop indicator
    /// (`tab_group.rs` `slot_line`).
    pub(crate) line: Option<Bounds<Points>>,
}

/// The views of a tab group a drag measures: its tab bar, its tabs and
/// its content frame (`None` group: the compact strip).
#[derive(Clone)]
pub(crate) struct GroupRefs {
    pub(crate) surface: SurfaceId,
    pub(crate) group: Option<NodeId>,
    pub(crate) bar: Option<ElementRef>,
    pub(crate) content: Option<ElementRef>,
    pub(crate) tabs: Rc<RefCell<Vec<(PanelId, ElementRef)>>>,
}

/// A group's measured views, in the root view's coordinates.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Zone {
    pub(crate) group: Option<NodeId>,
    pub(crate) bar: Option<Bounds<Points>>,
    pub(crate) content: Option<Bounds<Points>>,
    pub(crate) tabs: Vec<(PanelId, Bounds<Points>)>,
}

/// A dock's size while its handle is dragged.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct DockDrag {
    placement: DockPlacement,
    from: Points,
    raw: Points,
}

/// Where an area's events go: the `DockArea`'s scope, or the component of
/// `nsh/base` that renders the area in its own view (`SplitView`).
pub(crate) type AreaEmit = Rc<dyn Fn(DockAreaEvent)>;

/// Per-column min/max size constraints for components built on [`AreaCx`]
/// (`SplitView`). Plain `DockArea` leaves bounds unset.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct SizeBounds {
    pub(crate) min: Points,
    pub(crate) max: Option<Points>,
}

impl Default for SizeBounds {
    fn default() -> Self {
        Self {
            min: PANEL_MIN_SIZE,
            max: None,
        }
    }
}

/// Optional per-column bounds for [`AreaCx`]: the left dock, and the center
/// split's child that holds only the named panel. The owner names the panel,
/// so the area knows nothing of what its panels are.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct AreaBounds {
    pub(crate) left: SizeBounds,
    pub(crate) center_panel: Option<(&'static str, SizeBounds)>,
}

/// What the area's views and listeners share (`Copy`: handles).
#[derive(Clone, Copy)]
pub(crate) struct AreaCx {
    /// Unique identifier for this `DockArea` instance in the coordinator.
    pub(crate) id: u64,
    pub(crate) props: DockAreaProps,
    emit: Stored<AreaEmit>,
    /// The user resizes the splits and the docks by their handles. Off for
    /// an area whose sizes its owner keeps (`SplitView`): its splits and
    /// docks have no handles (`ShowHandles`).
    pub(crate) resizable: bool,
    /// The layout shown: the app's, or the area's own.
    pub(crate) area: Memo<Area>,
    own: Signal<Area>,
    pub(crate) zoomed: Signal<Option<NodeId>>,
    pub(crate) drag: Signal<Option<TabDrag>>,
    pub(crate) zones: Stored<Vec<Zone>>,
    pub(crate) refs: Stored<Vec<GroupRefs>>,
    /// The area's root view, which a drag measures for its edges.
    pub(crate) root: ElementRef,
    /// The area's frame in the root view's coordinates, as the drag
    /// measured it (`None`: not yet).
    pub(crate) frame: Stored<Option<Bounds<Points>>>,
    /// The center region's container view, measured alongside `root` for
    /// full-edge center splits (splitting across the whole center rather than
    /// a single leaf tab group).
    pub(crate) center_el: ElementRef,
    /// The center region's frame in the root view's coordinates, as the drag
    /// measured it (`None`: not yet).
    pub(crate) center_frame: Stored<Option<Bounds<Points>>>,
    pub(crate) compact: Memo<bool>,
    /// Compact: the center group shown.
    pub(crate) current: Signal<Option<NodeId>>,
    /// Compact: the dock presented as a drawer or the sheet, at most one;
    /// none whenever the area becomes compact. The layout's `open` is the
    /// full presentation's and compact leaves it alone.
    pub(crate) presented: Signal<Option<DockPlacement>>,
    /// The area's size.
    pub(crate) size: Signal<Size<Points>>,
    /// How far the area's edges are from those of its root view (the
    /// window's content, a modal, the surface): what the compact
    /// presentation's drawers and backdrops, laid out against the root
    /// view, keep inside the area by. Zero until it is laid out.
    pub(crate) insets: Signal<Edges<Points>>,
    pub(crate) dock_drag: Signal<Option<DockDrag>>,
    /// Bumped each time the drop indicator's or the insertion line's
    /// overlay is first laid out (a commit after it opened): the key of the
    /// drag preview's row, which mounts the preview again, above them.
    pub(crate) indicator_shown: Signal<u32>,
    /// The last edit of a controlled area, until the app passes a layout.
    pending: Stored<Option<Area>>,
    /// Scope slot entry when mounted inside a `<DockScope>`.
    pub(crate) scope_entry: Option<Signal<Option<DockSlotEntry>>>,
    /// Enclosing `<DockScope>` default `dockId`, when mounted inside one.
    scope_default_id: Option<Signal<SharedString>>,
    /// External `<DockTabBar>`s mounted inside this area's floating headers.
    pub(crate) floating_bars: Signal<Vec<ExternalBarReg>>,
    /// Live content `ElementRef` per tab group (for `<DockTabBar>`'s `accessibility_controls`).
    pub(crate) content_refs: Signal<HashMap<NodeId, ElementRef>>,
    /// Content `ElementRef` for the compact center tab panel.
    pub(crate) compact_content_ref: ElementRef,
    /// Z-order stack (bottom -> top) for inline fake floating windows.
    pub(crate) inline_z_order: Signal<Vec<SharedString>>,
    /// Saved pre-maximize bounds for inline fake floating windows.
    pub(crate) inline_restore_bounds: Stored<HashMap<SharedString, Bounds<Points>>>,
    /// Live `WindowRef` per native desktop floating window id.
    pub(crate) native_windows: Stored<HashMap<SharedString, WindowRef>>,
    /// Ensures the native->inline capability fallback warning is emitted at most once.
    pub(crate) warned_inline_fallback: Stored<bool>,
    /// A dock opened in the full presentation in this turn: presented if
    /// the area becomes compact in the same turn (#5386).
    opened: Stored<Option<DockPlacement>>,
    /// The size of the area's root view (the window's content, a modal),
    /// whose coordinates a drag's pointer is in: a release past it is
    /// outside the window. Zero until it is laid out.
    pub(crate) root_size: Stored<Size<Points>>,
    /// The window the area renders in, kept while rendering: where a tab
    /// released outside it lands on screen.
    window: Stored<WindowRef>,
    /// Monotonic edit revision incremented whenever [`Self::edit`] commits a
    /// layout mutation (used to detect whether a tab drag drop was claimed by
    /// a dock/transfer/tear-off before emitting `PanelDropOutside`).
    pub(crate) edit_rev: Stored<u64>,
    /// Optional per-column min/max bounds (`SplitView`).
    bounds: Option<Memo<AreaBounds>>,
}

impl PartialEq for AreaCx {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}

impl AreaCx {
    /// An area of `props` reporting its events to `emit`; `resizable` lets
    /// the user resize its splits and docks.
    pub(crate) fn new(
        props: DockAreaProps,
        emit: impl Fn(DockAreaEvent) + 'static,
        resizable: bool,
    ) -> Self {
        Self::with_bounds(props, emit, resizable, None)
    }

    /// Like [`Self::new`], with reactive min/max bounds for the left dock
    /// and `"content"` split column (`SplitView`).
    pub(crate) fn with_bounds(
        props: DockAreaProps,
        emit: impl Fn(DockAreaEvent) + 'static,
        resizable: bool,
        bounds: Option<Memo<AreaBounds>>,
    ) -> Self {
        let id = coordinator::next_area_id();
        let dock_min = move |placement: DockPlacement| match (bounds, placement) {
            (Some(b), DockPlacement::Left) => b.get().left.min,
            _ => PANEL_MIN_SIZE,
        };
        let own = signal(untracked(|| {
            Area::from_layout_with_dock_min(
                &props.default_layout.get().unwrap_or_default(),
                dock_min,
            )
        }));
        // The last layout the app passed, as the area read it: ids and all.
        let passed = stored(None::<DockAreaLayout>);
        let area = computed(move || match props.layout.get() {
            Some(layout) => {
                // A layout written without ids keeps the identity of the
                // containers it continues, not a new one on every pass.
                let layout = match passed.with(|prior| prior.clone()) {
                    Some(prior) => layout.keeping_ids_of(&prior),
                    None => layout,
                };
                let area = Area::from_layout_with_dock_min(&layout, dock_min);
                passed.replace(Some(area.to_layout()));
                area
            }
            None => own.get(),
        });
        let size = signal(Size::<Points>::default());
        // The area's own width (NSH is embedded: a dock in a narrow
        // container is compact too); the window's until it is laid out.
        let compact = computed(move || {
            props.compact.get().unwrap_or_else(|| {
                let width = size.get().width;
                let width = if width > Points::ZERO {
                    width
                } else {
                    window().width
                };
                width < COMPACT_WIDTH
            })
        });
        let emit: AreaEmit = Rc::new(emit);
        let mut this = Self {
            id,
            props,
            emit: stored(emit),
            resizable,
            area,
            own,
            zoomed: signal(None),
            drag: signal(None),
            zones: stored(Vec::new()),
            refs: stored(Vec::new()),
            root: element_ref(),
            frame: stored(None),
            center_el: element_ref(),
            center_frame: stored(None),
            compact,
            current: signal(None),
            presented: signal(None),
            size,
            insets: signal(Edges::default()),
            dock_drag: signal(None),
            indicator_shown: signal(0),
            pending: stored(None),
            scope_entry: None,
            scope_default_id: super::tab_bar::current_scope_default_id(),
            floating_bars: signal(Vec::new()),
            content_refs: signal(HashMap::new()),
            compact_content_ref: element_ref(),
            inline_z_order: signal(Vec::new()),
            inline_restore_bounds: stored(HashMap::new()),
            native_windows: stored(HashMap::new()),
            warned_inline_fallback: stored(false),
            opened: stored(None),
            root_size: stored(Size::default()),
            window: stored(current_window()),
            edit_rev: stored(0),
            bounds,
        };
        this.scope_entry = super::tab_bar::register_area_in_scope(this);
        this
    }

    /// Where `pointer` (in the root view's coordinates) is on screen: the
    /// window's content origin plus it. `None` where the platform does not
    /// tell a window its position (Linux: GTK on Wayland, and GTK 4 on X11
    /// too, reports its content at the origin) or the window has not
    /// reported its state yet.
    pub(crate) fn screen_point(self, pointer: Point<Points>) -> Option<Point<Points>> {
        if !matches!(
            os(),
            nsh_core::platform::Os::MacOs | nsh_core::platform::Os::Windows
        ) {
            return None;
        }
        let state = self.window.with(|w| untracked(|| w.state()))?;
        Some(state.content_bounds.origin + pointer)
    }

    /// The size of the area's window's content, as the window last
    /// reported it; `None` before it has.
    pub(crate) fn window_content_size(self) -> Option<Size<Points>> {
        let state = self.window.with(|w| untracked(|| w.state()))?;
        Some(state.content_bounds.size)
    }

    fn dock_bounds(self, placement: DockPlacement) -> SizeBounds {
        match (self.bounds, placement) {
            (Some(bounds), DockPlacement::Left) => bounds.get().left,
            _ => SizeBounds::default(),
        }
    }

    fn center_panel_bounds(self) -> Option<(&'static str, SizeBounds)> {
        self.bounds.and_then(|bounds| bounds.get().center_panel)
    }

    /// Reports `event` to whoever renders the area.
    pub(crate) fn emit(self, event: DockAreaEvent) {
        // Called outside the stored value's borrow: a listener may reach the
        // area again.
        let emit = self.emit.get();
        emit(event);
    }

    /// Reads the layout the next edit builds on: the one waiting for the
    /// app to pass it back, else the one shown.
    pub(crate) fn latest<R>(self, f: impl FnOnce(&Area) -> R) -> R {
        match self.pending.with(|p| p.clone()) {
            Some(area) => f(&area),
            None => self.area.with_untracked(f),
        }
    }

    // A ref's command runs when called and cannot throw: an id the layout
    // does not hold does nothing and is logged, never a silent no-op.

    fn has_panel(self, method: &str, panel: &PanelId) -> bool {
        let has = self.latest(|area| area.region_of_panel(panel.as_str()).is_some());
        if !has {
            log::warn!("DockArea.{method}: no panel `{panel}` in the layout");
        }
        has
    }

    fn has_node(self, method: &str, node: NodeId) -> bool {
        let has = self.latest(|area| area.region_of_node(node).is_some());
        if !has {
            log::warn!(
                "DockArea.{method}: no group {} in the layout",
                node.as_u64()
            );
        }
        has
    }

    fn has_group(self, method: &str, node: NodeId) -> bool {
        let has = self.latest(|area| area.group(node).is_some());
        if !has {
            log::warn!(
                "DockArea.{method}: no tab group {} in the layout",
                node.as_u64()
            );
        }
        has
    }

    fn has_floating(self, method: &str, window_id: &str) -> bool {
        let has = self.latest(|area| area.floating(window_id).is_some());
        if !has {
            log::warn!("DockArea.{method}: no floating window `{window_id}` in the layout");
        }
        has
    }

    /// Whether panel `panel` may go to region `placement` (`None`: the
    /// layout has no such region, which the move itself then refuses).
    fn may_enter(self, method: &str, panel: &PanelId, placement: Option<DockPlacement>) -> bool {
        let Some(placement) = placement else {
            return true;
        };
        if !untracked(|| self.is_dockable(panel)) {
            log::warn!("DockArea.{method}: panel `{panel}` is not dockable");
            return false;
        }
        let dock_id = untracked(|| self.dock_id());
        if !untracked(|| self.allows_dock_id(panel, dock_id.as_str())) {
            log::warn!(
                "DockArea.{method}: panel `{panel}` may not dock into `{}`",
                dock_id.as_str()
            );
            return false;
        }
        let allowed = untracked(|| self.allows(panel, placement));
        if !allowed {
            log::warn!("DockArea.{method}: panel `{panel}` may not go to {placement:?}");
        }
        allowed
    }

    fn may_enter_node(self, method: &str, panel: &PanelId, node: NodeId) -> bool {
        match self.latest(|area| area.region_of_node(node)) {
            Some(AreaRegion::Docked(placement)) => self.may_enter(method, panel, Some(placement)),
            Some(AreaRegion::Floating(_)) => {
                let allowed = untracked(|| self.floatable(panel));
                if !allowed {
                    log::warn!("DockArea.{method}: panel `{panel}` is not floatable");
                }
                allowed
            }
            None => true,
        }
    }

    fn has_dock(self, method: &str, placement: DockPlacement) -> bool {
        let has = self.latest(|area| area.dock(placement).is_some());
        if !has {
            log::warn!("DockArea.{method}: the layout has no dock at {placement:?}");
        }
        has
    }

    /// Applies `f` to the layout; when it changed something, reports the
    /// new layout (and the panels that left), keeping it when the app does
    /// not control it.
    pub(crate) fn edit(self, f: impl FnOnce(&mut Area) -> bool) -> bool {
        // Edits made before the app passes the last one back build on it,
        // so several in one turn (a method called in a loop) all count.
        let before = self
            .pending
            .with(|p| p.clone())
            .unwrap_or_else(|| self.area.get_untracked());
        let mut next = before.clone();
        if !f(&mut next) || next == before {
            return false;
        }
        self.edit_rev.replace(self.edit_rev.get().wrapping_add(1));
        if self.props.layout.get_untracked().is_none() {
            self.own.set(next.clone());
        } else {
            self.pending.replace(Some(next.clone()));
            // An app that does not take it back leaves the layout it has.
            let pending = self.pending;
            set_timeout(std::time::Duration::ZERO, move || {
                pending.replace(None);
            });
        }
        self.emit(DockAreaEvent::LayoutChange(next.to_layout()));
        for panel in before.removed_in(&next) {
            self.emit(DockAreaEvent::PanelRemove(panel));
        }
        true
    }

    /// Panel `panel`'s flag `flag` (tracked): on unless `panels` lists the
    /// panel with it off. Read in place, so the checks (several per panel
    /// whenever a group renders) clone nothing.
    fn panel_flag(
        self,
        panel: &PanelId,
        flag: impl FnOnce(&DockPanelOptions) -> Option<bool>,
    ) -> bool {
        self.props.panels.with(|panels| {
            panels
                .iter()
                .find(|options| options.id == *panel)
                .and_then(flag)
                .unwrap_or(true)
        })
    }

    /// Whether panel `panel` shows (tracked).
    pub(crate) fn visible(self, panel: &PanelId) -> bool {
        self.panel_flag(panel, |options| options.visible)
    }

    /// Effective `dockId` of this `DockArea` (its own `dock_id` prop, else its
    /// enclosing `<DockScope>` default id, else `"default"`).
    pub(crate) fn dock_id(self) -> SharedString {
        if let Some(id) = self.props.dock_id.get()
            && !id.is_empty()
        {
            return id;
        }
        if let Some(default_id) = self.scope_default_id
            && let Some(id) = default_id.try_get()
            && !id.is_empty()
        {
            return id;
        }
        SharedString::new_static(super::tab_bar::DEFAULT_DOCK_ID)
    }

    /// Whether panel `panel` may dock into any `DockArea` (tracked).
    pub(crate) fn is_dockable(self, panel: &PanelId) -> bool {
        self.props.panels.with(|panels| {
            panels
                .iter()
                .find(|options| options.id == *panel)
                .is_none_or(DockPanelOptions::is_dockable)
        })
    }

    /// Whether panel `panel` may dock into a `DockArea` with `dock_id`
    /// according to this area's `panels` options (tracked).
    pub(crate) fn allows_dock_id(self, panel: &PanelId, dock_id: &str) -> bool {
        self.props.panels.with(|panels| {
            panels
                .iter()
                .find(|options| options.id == *panel)
                .is_none_or(|options| options.allows_dock(dock_id))
        })
    }

    /// Whether panel `panel` may dock into this `DockArea` (tracked).
    pub(crate) fn allows_dock_here(self, panel: &PanelId) -> bool {
        let dock_id = self.dock_id();
        self.allows_dock_id(panel, dock_id.as_str())
    }

    /// Whether panel `panel` may be dropped in or moved to region
    /// `placement` (tracked).
    pub(crate) fn allows(self, panel: &PanelId, placement: DockPlacement) -> bool {
        self.allows_dock_here(panel)
            && self.props.panels.with(|panels| {
                panels
                    .iter()
                    .find(|options| options.id == *panel)
                    .is_none_or(|options| options.allows(placement))
            })
    }

    /// Whether panel `panel` may be torn off into a floating window (tracked).
    pub(crate) fn floatable(self, panel: &PanelId) -> bool {
        self.props.panels.with(|panels| {
            panels
                .iter()
                .find(|options| options.id == *panel)
                .is_none_or(DockPanelOptions::is_floatable)
        })
    }

    /// Whether floating windows are enabled on this `DockArea` (tracked).
    pub(crate) fn floating_enabled(self) -> bool {
        self.props
            .floating
            .with(|f| f.as_ref().is_some_and(DockFloating::is_enabled))
    }

    /// Resolved `DockFloatingOptions` (tracked).
    pub(crate) fn floating_options(self) -> DockFloatingOptions {
        self.props
            .floating
            .with(|f| f.as_ref().map(DockFloating::options).unwrap_or_default())
    }

    /// Resolved runtime floating mode (tracked).
    pub(crate) fn effective_floating_mode(self) -> Option<EffectiveFloatingMode> {
        super::floating::resolve_effective_mode(self)
    }

    pub(crate) fn tear_off_threshold(self) -> Points {
        self.floating_options()
            .tear_off_threshold
            .filter(|v| v.is_finite() && *v > Points::ZERO)
            .unwrap_or(DEFAULT_TEAR_OFF_THRESHOLD)
    }

    pub(crate) fn floating_default_size(self) -> Size<Points> {
        self.floating_options()
            .default_size
            .filter(|s| {
                s.width.is_finite()
                    && s.height.is_finite()
                    && s.width > Points::ZERO
                    && s.height > Points::ZERO
            })
            .unwrap_or(DEFAULT_FLOATING_SIZE)
    }

    pub(crate) fn floating_min_size(self) -> Size<Points> {
        self.floating_options()
            .min_size
            .filter(|s| {
                s.width.is_finite()
                    && s.height.is_finite()
                    && s.width > Points::ZERO
                    && s.height > Points::ZERO
            })
            .unwrap_or(DEFAULT_FLOATING_MIN_SIZE)
    }

    pub(crate) fn floating_max_size(self) -> Option<Size<Points>> {
        self.floating_options().max_size.filter(|s| {
            s.width.is_finite()
                && s.height.is_finite()
                && s.width > Points::ZERO
                && s.height > Points::ZERO
        })
    }

    /// Registers a tab group's content `ElementRef` for external `<DockTabBar>`
    /// `accessibility_controls` linking.
    pub(crate) fn register_content_ref(self, node: NodeId, content: ElementRef) {
        let refs = self.content_refs;
        // Register after the tab group's body runs (matching roving's #6364
        // bookkeeping pattern) so mounting a DockArea does not write a signal
        // directly inside a component body or cleanup effect.
        effect(move || {
            untracked(|| {
                refs.update(|map| {
                    map.insert(node, content);
                });
            });
        });
        cleanup(move || {
            untracked(|| {
                if let Some(mut map) = refs.try_get()
                    && map.get(&node) == Some(&content)
                {
                    map.remove(&node);
                    refs.try_set(map);
                }
            });
        });
    }

    /// Returns the content `ElementRef` for tab group `node` (tracked).
    pub(crate) fn content_ref_of(self, node: NodeId) -> Option<ElementRef> {
        self.content_refs.with(|map| map.get(&node).copied())
    }

    /// Registers a native floating window's `WindowRef` while mounted.
    pub(crate) fn register_native_window(self, id: SharedString, win: WindowRef) {
        let key = id.clone();
        self.native_windows.try_with(|map| {
            map.insert(id, win);
        });
        cleanup(move || {
            self.native_windows.try_with(|map| {
                map.remove(&key);
            });
        });
    }

    pub(crate) fn native_window_ref(self, id: &str) -> Option<WindowRef> {
        self.native_windows.with(|map| map.get(id).cloned())
    }

    /// Raises an inline fake window to the top of the z-order focus stack.
    pub(crate) fn raise_inline_window(self, id: &str) {
        let target = SharedString::from(id.to_owned());
        self.inline_z_order.update(|order| {
            order.retain(|x| x != &target);
            order.push(target);
        });
    }

    pub(crate) fn inline_z_of(self, id: &str) -> usize {
        self.inline_z_order
            .with_untracked(|order| order.iter().position(|x| x.as_str() == id).unwrap_or(0))
    }

    fn may_dock_to_target(self, method: &str, panel: &PanelId, target: AreaDockTarget) -> bool {
        if !untracked(|| self.is_dockable(panel)) {
            log::warn!("DockArea.{method}: panel `{panel}` is not dockable");
            return false;
        }
        match target {
            AreaDockTarget::Placement(placement) => self.may_enter(method, panel, Some(placement)),
            AreaDockTarget::Insert(InsertTarget::Tabs { node, .. })
            | AreaDockTarget::Insert(InsertTarget::Split { node, .. }) => {
                self.may_enter_node(method, panel, node)
            }
        }
    }

    pub(crate) fn dock_window(self, window_id: &str, target: Option<DockBackTarget>) {
        let area_target = target.map(|t| match t {
            DockBackTarget::Target(dt) => AreaDockTarget::Insert(dt.insert_target()),
            DockBackTarget::Placement(p) => AreaDockTarget::Placement(p),
        });
        let check = self.latest(|area| {
            let win = area.floating(window_id)?;
            let panels: Vec<PanelId> = win.tree.panels().collect();
            let resolved = area_target
                .unwrap_or_else(|| area.resolve_anchor_target(win.last_docked, Some(window_id)));
            Some((panels, resolved))
        });
        if let Some((panels, resolved)) = check {
            for panel in &panels {
                if !self.may_dock_to_target("dockWindow", panel, resolved) {
                    return;
                }
            }
        }
        self.edit(|area| area.dock_window(window_id, area_target));
    }

    pub(crate) fn dock_panel_back(self, panel: &PanelId, target: Option<DockBackTarget>) {
        let area_target = target.map(|t| match t {
            DockBackTarget::Target(dt) => AreaDockTarget::Insert(dt.insert_target()),
            DockBackTarget::Placement(p) => AreaDockTarget::Placement(p),
        });
        let resolved = self.latest(|area| {
            let region = area.region_of_panel(panel.as_str())?;
            let (last_docked, source_win) = match &region {
                AreaRegion::Floating(id) => (
                    area.floating(id.as_str()).and_then(|w| w.last_docked),
                    Some(id.as_str()),
                ),
                AreaRegion::Docked(_) => (None, None),
            };
            Some(area_target.unwrap_or_else(|| area.resolve_anchor_target(last_docked, source_win)))
        });
        if let Some(resolved) = resolved
            && !self.may_dock_to_target("dockPanel", panel, resolved)
        {
            return;
        }
        self.edit(|area| area.dock_panel_back(panel.as_str(), area_target));
    }

    pub(crate) fn close_floating_window(self, window_id: &str) {
        self.edit(|area| area.remove_floating_window(window_id));
    }

    pub(crate) fn focus_floating_window(self, window_id: &str) {
        self.raise_inline_window(window_id);
        if let Some(win) = self.native_window_ref(window_id) {
            win.focus();
        }
    }

    pub(crate) fn set_floating_bounds(self, window_id: &str, bounds: Bounds<Points>) {
        self.edit(|area| area.set_floating_bounds(window_id, bounds));
        if let Some(win) = self.native_window_ref(window_id) {
            win.set_bounds(WindowFrame {
                x: Some(bounds.origin.x),
                y: Some(bounds.origin.y),
                width: Some(bounds.size.width),
                height: Some(bounds.size.height),
                animated: Some(false),
            });
        }
    }

    pub(crate) fn toggle_floating_maximize(self, window_id: &str) {
        let current = self.latest(|area| area.floating(window_id).map(|w| (w.mode, w.bounds)));
        let Some((mode, bounds)) = current else {
            return;
        };
        let next = if mode == WindowMode::Maximized {
            WindowMode::Normal
        } else {
            WindowMode::Maximized
        };
        if next == WindowMode::Maximized {
            if let Some(b) = bounds {
                self.inline_restore_bounds.with(|map| {
                    map.insert(SharedString::from(window_id.to_owned()), b);
                });
            }
        } else {
            let restored = self.inline_restore_bounds.with(|map| map.remove(window_id));
            if let Some(b) = restored {
                self.edit(|area| area.set_floating_bounds(window_id, b));
            }
        }
        self.edit(|area| area.set_floating_mode(window_id, next));
        if let Some(win) = self.native_window_ref(window_id) {
            win.set_mode(next);
        }
    }
    /// Whether tab group `node`'s tabs can be dragged out of it (tracked).
    pub(crate) fn draggable(self, node: NodeId) -> bool {
        let locked = self.props.locked.get() || self.zoomed.get().is_some();
        let floating = self.floating_enabled();
        self.area.with(|area| {
            area.rules_with_floating(
                node,
                locked,
                floating,
                |p| self.visible(p),
                |p| self.floatable(p),
            )
            .draggable
        })
    }

    /// Whether the area would close panel `panel` (tracked).
    pub(crate) fn closable(self, panel: &PanelId) -> bool {
        let Some(node) = self.area.with(|area| area.group_of_panel(panel.as_str())) else {
            return false;
        };
        let locked = self.props.locked.get();
        self.panel_flag(panel, |options| options.closable)
            && !locked
            && self.area.with(|area| {
                area.rules_with_floating(node, locked, false, |p| self.visible(p), |_| false)
                    .closable
            })
    }

    pub(crate) fn close(self, panel: &PanelId) {
        if untracked(|| self.closable(panel)) {
            self.edit(|area| area.remove_panel(panel.as_str()));
        }
    }

    pub(crate) fn select(self, panel: &PanelId) {
        if let Some(node) = self
            .area
            .with_untracked(|area| area.group_of_panel(panel.as_str()))
        {
            self.current.set(Some(node));
        }
        self.edit(|area| area.select_panel(panel.as_str()));
    }

    /// Whether the dock at `placement` shows (tracked): open in the layout,
    /// or at compact width presented.
    pub(crate) fn is_dock_open(self, placement: DockPlacement) -> bool {
        if !self.area.with(|area| area.dock(placement).is_some()) {
            return false;
        }
        match self.compact.get() {
            true => self.presented.get() == Some(placement),
            false => self.area.with(|area| area.is_dock_open(placement)),
        }
    }

    /// Whether the dock at `placement` shows no panel (tracked): it takes
    /// no room and presents nothing (`Area::is_dock_empty`).
    pub(crate) fn is_dock_empty(self, placement: DockPlacement) -> bool {
        self.area
            .with(|area| area.is_dock_empty(placement, |p| self.visible(p)))
    }

    pub(crate) fn is_dock_open_untracked(self, placement: DockPlacement) -> bool {
        untracked(|| self.is_dock_open(placement))
    }

    /// Opens or closes the dock at `placement`: an edit of the layout, or
    /// at compact width the presented dock.
    pub(crate) fn set_dock_open(self, placement: DockPlacement, open: bool) {
        if !self.compact.get_untracked() {
            if self.edit(|area| area.set_dock_open(placement, open)) {
                // An app whose `compact` follows the dock being open
                // flips it in this turn: carry the open across.
                self.opened.replace(open.then_some(placement));
                if open {
                    let opened = self.opened;
                    set_timeout(std::time::Duration::ZERO, move || {
                        opened.replace(None);
                    });
                }
            }
            return;
        }
        let has = self
            .area
            .with_untracked(|area| area.dock(placement).is_some());
        let presented = self.presented.get_untracked();
        match open {
            true if has => self.presented.set(Some(placement)),
            false if presented == Some(placement) => self.presented.set(None),
            _ => {}
        }
    }

    pub(crate) fn toggle_zoom(self, node: NodeId) {
        if self.zoomed.get_untracked() == Some(node) {
            self.set_zoom(None);
            return;
        }
        let zoomable = untracked(|| {
            self.area
                .with(|area| area.group(node))
                .is_some_and(|group| {
                    group
                        .active()
                        .is_some_and(|panel| self.panel_flag(panel, |options| options.zoomable))
                })
        });
        if zoomable {
            self.set_zoom(Some(node));
        }
    }

    pub(crate) fn set_zoom(self, node: Option<NodeId>) {
        if self.zoomed.get_untracked() == node {
            return;
        }
        self.zoomed.set(node);
        let panel = node.and_then(|node| {
            self.area
                .with_untracked(|area| area.group(node))
                .and_then(|group| group.active().cloned())
        });
        self.emit(DockAreaEvent::ZoomChange(panel));
    }

    /// The effects that follow the layout: which panels are displayed
    /// (each edge once, deactivations first), the zoom ending with its
    /// group, and active tab drags cancelling when the area locks or zooms.
    fn watch(self) {
        effect(move || {
            self.area.with(|_| ());
            self.pending.replace(None);
        });
        // Entering or leaving the compact presentation presents nothing,
        // but a dock opened in the turn it becomes compact (#5386).
        let was_compact = stored(None::<bool>);
        effect(move || {
            let compact = self.compact.get();
            if was_compact
                .replace(Some(compact))
                .is_some_and(|was| was != compact)
            {
                let carried = self.opened.replace(None).filter(|placement| {
                    compact
                        && self
                            .area
                            .with_untracked(|area| area.dock(*placement).is_some())
                });
                untracked(|| self.presented.set(carried));
            }
        });
        // A presented drawer or sheet whose last panel left (closed through
        // the ref) is dismissed, as the full presentation closes the dock.
        effect(move || {
            if let Some(placement) = self.presented.get()
                && self.is_dock_empty(placement)
            {
                untracked(|| self.presented.set(None));
            }
        });
        // Each dock's shown state, reported as it changes.
        let shown = stored(None::<[bool; 3]>);
        effect(move || {
            let now = DockPlacement::DOCKS.map(|p| self.is_dock_open(p));
            // At first, against what the layout says (`open`): an app
            // that starts from the layout hears where the area differs
            // (compact from the start shows no dock).
            let before = shown.replace(Some(now)).unwrap_or_else(|| {
                untracked(|| {
                    DockPlacement::DOCKS.map(|p| self.area.with(|area| area.is_dock_open(p)))
                })
            });
            {
                untracked(|| {
                    for (ix, placement) in DockPlacement::DOCKS.into_iter().enumerate() {
                        if before[ix] != now[ix] {
                            self.emit(DockAreaEvent::DockOpenChange(placement, now[ix]));
                        }
                    }
                });
            }
        });
        let told = stored(HashMap::<PanelId, bool>::new());
        effect(move || {
            let now = self.area.with(Area::displayed);
            untracked(|| {
                let mut off = Vec::new();
                let mut on = Vec::new();
                told.with(|told| {
                    let mut ids: Vec<&PanelId> = now.keys().collect();
                    crate::sort::sort_by(&mut ids, |a, b| a.cmp(b));
                    for panel in ids {
                        let active = now[panel];
                        match told.get(panel) {
                            Some(was) if *was == active => {}
                            None if !active => {}
                            _ if active => on.push(panel.clone()),
                            _ => off.push(panel.clone()),
                        }
                    }
                });
                told.replace(now);
                for panel in off {
                    self.emit(DockAreaEvent::PanelActiveChange(panel, false));
                }
                for panel in on {
                    self.emit(DockAreaEvent::PanelActiveChange(panel, true));
                }
            });
        });
        effect(move || {
            let gone = self
                .zoomed
                .get()
                .is_some_and(|node| !self.area.with(|area| area.group(node).is_some()));
            if gone {
                untracked(|| self.set_zoom(None));
            }
        });
        // Locking or zooming the area cancels any active tab drag.
        effect(move || {
            let locked = self.props.locked.get();
            let zoomed = self.zoomed.get().is_some();
            if (locked || zoomed) && self.drag.with_untracked(Option::is_some) {
                untracked(|| self.cancel_drag());
            }
        });
    }
}

// --- The full presentation --------------------------------------------------

fn regular_view(a: AreaCx) -> impl IntoElement {
    let zoomed = move || a.zoomed.get();
    view()
        .flex_1()
        .flex_row()
        .min_w(px(0.0))
        .min_h(px(0.0))
        .child(
            // The layout stays placed while a group is zoomed, so what it
            // shows keeps its state; the zoomed group's own view places
            // that group's panels last, which shows them there.
            //
            // Outer docks (Right, Left, Bottom) are painted before Center
            // while keeping the exact same visual layout via `flex_row_reverse`
            // / `flex_col_reverse`: when Center hosts a composed native view
            // (such as a DirectComposition canvas on Windows), Right and Bottom
            // docks stay in the opaque base swap chain alongside Left instead
            // of being pushed into a transparent overlay layer above Center.
            view()
                .flex_1()
                .flex_row_reverse()
                .min_w(px(0.0))
                .min_h(px(0.0))
                .style_when(move || zoomed().is_some(), |s| s.hidden())
                .child(dock_frame(a, DockPlacement::Right))
                .child(
                    view()
                        .flex_1()
                        .flex_row()
                        .min_w(px(0.0))
                        .min_h(px(0.0))
                        .child(dock_frame(a, DockPlacement::Left))
                        .child(
                            view()
                                .flex_1()
                                .flex_col_reverse()
                                .min_w(px(0.0))
                                .min_h(px(0.0))
                                .child(dock_frame(a, DockPlacement::Bottom))
                                .child(
                                    view()
                                        .element_ref(&a.center_el)
                                        .flex_1()
                                        .min_h(px(0.0))
                                        .child(region_with_top_edge(
                                            a,
                                            DockPlacement::Center,
                                            computed(|| {
                                                placement_is_top_edge(DockPlacement::Center)
                                            }),
                                        )),
                                ),
                        ),
                ),
        )
        .child(dynamic(move || {
            zoomed().map(|node| {
                view()
                    .flex_1()
                    .min_w(px(0.0))
                    .min_h(px(0.0))
                    .child(super::tab_group::tab_group(a, node, computed(|| true)))
            })
        }))
}

/// Whether `placement` starts along the top (`y = 0`) edge of a [`DockArea`].
pub(crate) fn placement_is_top_edge(placement: DockPlacement) -> bool {
    matches!(
        placement,
        DockPlacement::Center | DockPlacement::Left | DockPlacement::Right
    )
}

/// Whether a child inside a split along `axis` sits along the top (`y = 0`)
/// edge given its parent's `parent_top_edge` and whether it is the first
/// visible child (`is_first_visible`).
pub(crate) fn child_top_edge(parent_top_edge: bool, axis: Axis, is_first_visible: bool) -> bool {
    if !parent_top_edge {
        return false;
    }
    match axis {
        Axis::Horizontal => true,
        Axis::Vertical => is_first_visible,
    }
}

/// The layout of region `placement` (non-top-edge default, e.g. compact drawers).
pub(crate) fn region(a: AreaCx, placement: DockPlacement) -> AnyElement {
    region_with_top_edge(a, placement, computed(|| false))
}

/// The layout of region `placement`: its root container, made again when
/// the root is another one, propagating `is_top_edge` down to top-row tab bars.
pub(crate) fn region_with_top_edge(
    a: AreaCx,
    placement: DockPlacement,
    is_top_edge: Memo<bool>,
) -> AnyElement {
    let root = computed(move || {
        a.area
            .with(|area| area.tree(placement).map(|tree| tree.root().id()))
    });
    let empty = computed(move || {
        a.area.with(|area| {
            area.tree(placement)
                .is_none_or(|tree| tree.panels().next().is_none())
        })
    });
    view()
        .flex_1()
        .min_w(px(0.0))
        .min_h(px(0.0))
        .child(
            when(
                move || empty.get(),
                move || {
                    dynamic(move || {
                        let r = a.props.render_empty.get();
                        r.filter(|_| placement == DockPlacement::Center)
                            .map(|r| r.render("empty", placement).flex_1())
                    })
                },
            )
            .otherwise(move || {
                dynamic(move || root.get().map(|root| node_view(a, root, is_top_edge)))
            }),
        )
        .into_element()
}

/// Container `node`: a split of its children, or a tab group. A container
/// is one or the other for as long as its id lives.
pub(crate) fn node_view(a: AreaCx, node: NodeId, is_top_edge: Memo<bool>) -> AnyElement {
    match untracked(|| a.area.with(|area| area.shape(node))) {
        Some(Shape::Split(_)) => split_view(a, node, is_top_edge),
        Some(Shape::Tabs) => super::tab_group::tab_group(a, node, is_top_edge),
        None => view().into_element(),
    }
}

/// One child of a split: its container, slot size and whether anything in
/// it shows.
#[derive(Clone, Debug, PartialEq)]
struct Slot {
    node: NodeId,
    size: Option<Points>,
    min_size: Points,
    max_size: Option<Points>,
    /// It takes the room the others leave.
    grows: bool,
    visible: bool,
    /// Whether this child sits along the top (`y = 0`) edge of its surface.
    top_edge: bool,
}

fn split_view(a: AreaCx, node: NodeId, is_top_edge: Memo<bool>) -> AnyElement {
    let axis = computed(move || match a.area.with(|area| area.shape(node)) {
        Some(Shape::Split(split)) => split.axis,
        _ => Axis::Horizontal,
    });
    let slots = computed(move || {
        let shape = a.area.with(|area| area.shape(node));
        let Some(Shape::Split(split)) = shape else {
            return Vec::new();
        };
        let parent_top_edge = is_top_edge.get();
        let mut first_visible_seen = false;
        let center_panel = a.center_panel_bounds();
        let mut slots: Vec<Slot> = split
            .children
            .iter()
            .zip(&split.sizes)
            .map(|(&child, &size)| {
                let (visible, bounds) = a.area.with(|area| {
                    let panels = area.panels_under(child);
                    let visible = panels.iter().any(|panel| a.visible(panel));
                    let bounds = match (center_panel, panels.as_slice()) {
                        (Some((id, bounds)), [panel]) if panel.as_str() == id => bounds,
                        _ => SizeBounds::default(),
                    };
                    (visible, bounds)
                });
                let is_first_visible = if visible && !first_visible_seen {
                    first_visible_seen = true;
                    true
                } else {
                    false
                };
                Slot {
                    node: child,
                    size,
                    min_size: bounds.min,
                    max_size: bounds.max,
                    grows: false,
                    visible,
                    top_edge: child_top_edge(parent_top_edge, split.axis, is_first_visible),
                }
            })
            .collect();
        // The last shown slot takes what the others leave, whatever its
        // size: with every slot sized, the split would end short of its
        // frame once that grows (`gpui-base`'s rule).
        if let Some(last) = slots.iter_mut().rev().find(|slot| slot.visible) {
            last.grows = true;
        }
        slots
    });
    if !a.resizable {
        // The group made next has no handles: nothing drags, adjusts or
        // focuses a boundary the owner keeps (it provides handles again to
        // the panels' content).
        provide_context(ShowHandles(false));
    }
    let mut group = resizable_panel_group();
    // The app's style prop as it is (the setter takes typed styles).
    group.__element().__props_mut().handle_style = a.props.handle_style;
    group.__element().__props_mut().render_handle = a.props.render_handle;
    group.__element().__props_mut().handle_thumb_style = a.props.handle_thumb_style;
    let group = group
        .axis(move || axis.get())
        .handle_class(a.props.handle_class)
        .handle_thumb_class(a.props.handle_thumb_class)
        .handle_accessibility_label(a.props.handle_accessibility_label)
        .on_resize(move |sizes: &Vec<Points>| {
            // The sizes of the visible children, in order: the hidden ones
            // keep theirs.
            let slots = slots.get_untracked();
            let mut sizes = sizes.iter();
            let next: Vec<Option<Points>> = slots
                .iter()
                .map(|slot| match slot.visible {
                    true => sizes.next().copied().or(slot.size),
                    false => slot.size,
                })
                .collect();
            a.edit(|area| area.set_split_sizes(node, next));
        })
        .child(each(
            move || slots.get(),
            |slot: &Slot| slot.node,
            move |slot, _| {
                let child = slot.get_untracked().node;
                let child_top = computed(move || slot.with(|s| s.top_edge));
                resizable_panel()
                    .size(move || slot.with(|s| s.size.filter(|_| !s.grows)))
                    .min_size(move || {
                        slot.with(|s| if s.grows { PANEL_MIN_SIZE } else { s.min_size })
                    })
                    .max_size(move || slot.with(|s| s.max_size.filter(|_| !s.grows)))
                    .visible(move || slot.get().visible)
                    .child(node_view(a, child, child_top))
            },
        ));
    group.into_element()
}

// --- Docks ------------------------------------------------------------------

/// The dock at `placement`, while the area has one: a frame as wide (or
/// tall) as the dock, its chrome and its layout, and the handle that
/// resizes it on the side facing the center. A closed dock takes no space
/// and stays placed, hidden, so its panels keep their state.
fn dock_frame(a: AreaCx, placement: DockPlacement) -> AnyElement {
    let has = computed(move || a.area.with(|area| area.dock(placement).is_some()));
    when(
        move || has.get(),
        move || {
            let info = computed(move || {
                a.area.with(|area| {
                    area.dock(placement).map(|pane| DockInfo {
                        placement,
                        open: pane.dock.is_open(),
                        size: pane.dock.size(),
                        collapsible: pane.dock.is_collapsible(),
                    })
                })
            });
            let size = move || match a.dock_drag.get() {
                Some(drag) if drag.placement == placement => {
                    shown_dock_size(a, placement, drag.raw)
                }
                _ => info
                    .get()
                    .map_or(Points::ZERO, |info| fit_dock(a, placement, info.size)),
            };
            // A dock whose last panel left it takes no room until one
            // comes back, open or not.
            let empty = computed(move || a.is_dock_empty(placement));
            let open = move || info.get().is_some_and(|info| info.open) && !empty.get();
            let terminal = crate::terminal::is_terminal();
            let (axis, edge) = match placement {
                DockPlacement::Left => (Axis::Horizontal, HandleEdge::Trailing),
                DockPlacement::Right => (Axis::Horizontal, HandleEdge::Leading),
                _ => (Axis::Vertical, HandleEdge::Leading),
            };
            let sign = if placement == DockPlacement::Left {
                1.0
            } else {
                -1.0
            };
            view()
                .relative()
                // Its size, unless the area is too small for it and the
                // center's minimum: then it shrinks with the rest.
                .flex_grow(0.0)
                .flex_shrink(1.0)
                .min_w(px(0.0))
                .min_h(px(0.0))
                .flex_col()
                .overflow_hidden()
                .style_with(move |s| match placement {
                    // A terminal keeps no explicit height for a box of
                    // content: the dock's rows are its basis in the column.
                    // Its handle's line takes a Cell of its own on the
                    // edge it hugs, not one of the dock's tabs or content.
                    DockPlacement::Bottom if terminal => s.basis(size()).pt(px(24.0)),
                    DockPlacement::Left if terminal => s.w(size()).pr(px(8.0)),
                    DockPlacement::Right if terminal => s.w(size()).pl(px(8.0)),
                    DockPlacement::Bottom => s.h(size()),
                    _ => s.w(size()),
                })
                .style_when(move || !open(), |s| s.hidden())
                .app_class(a.props.dock_class)
                .inline_style(a.props.dock_style)
                .child(dynamic(move || {
                    let info = info.get()?;
                    a.props
                        .render_dock
                        .get()
                        .map(|r| r.render(dock_key(placement), info))
                }))
                .child(
                    view()
                        .flex_1()
                        .min_h(px(0.0))
                        .min_w(px(0.0))
                        .child(region_with_top_edge(
                            a,
                            placement,
                            computed(move || placement_is_top_edge(placement)),
                        )),
                )
                // An area whose sizes its owner keeps has no handle here.
                .when(a.resizable, |v| {
                    v.child(
                        {
                            let mut handle = resize_handle();
                            // The app's style prop as it is (the setter takes
                            // typed styles).
                            handle.__element().__props_mut().thumb_style =
                                a.props.handle_thumb_style;
                            handle
                        }
                        .axis(axis)
                        .edge(edge)
                        .thumb_class(a.props.handle_thumb_class)
                        .accessibility_label(a.props.handle_accessibility_label)
                        .on_drag_start(move || {
                            let from = info.get_untracked().map_or(Points::ZERO, |i| i.size);
                            a.dock_drag.set(Some(DockDrag {
                                placement,
                                from,
                                raw: from,
                            }));
                        })
                        .on_drag_move(move |offset: &Points| {
                            a.dock_drag.update(|drag| {
                                if let Some(drag) = drag {
                                    drag.raw = drag.from + *offset * sign;
                                }
                            });
                        })
                        .on_drag_end(move |offset: &Points| {
                            let Some(drag) = a.dock_drag.get_untracked() else {
                                return;
                            };
                            a.dock_drag.set(None);
                            end_dock_drag(a, placement, drag.from + *offset * sign);
                        })
                        .child(
                            // The indicator is the band's line, 1 point
                            // across (the band stretches it along): the
                            // app's class colors it, or makes it thicker.
                            view()
                                .map(|v| match axis {
                                    Axis::Horizontal => v.w(HANDLE_SIZE),
                                    Axis::Vertical => v.h(HANDLE_SIZE),
                                })
                                .app_class(a.props.handle_class)
                                .inline_style(a.props.handle_style),
                        ),
                    )
                })
        },
    )
    .into_element()
}

pub(crate) fn dock_key(placement: DockPlacement) -> &'static str {
    match placement {
        DockPlacement::Left => "left",
        DockPlacement::Right => "right",
        DockPlacement::Bottom => "bottom",
        DockPlacement::Center => "center",
    }
}

/// How big the dock at `placement` may be in this area (tracked).
fn dock_sizing(a: AreaCx, placement: DockPlacement) -> DockSizing {
    let size = a.size.get();
    let opposite = match placement {
        DockPlacement::Left => Some(DockPlacement::Right),
        DockPlacement::Right => Some(DockPlacement::Left),
        _ => None,
    };
    let opposite = opposite
        .and_then(|p| {
            a.area.with(|area| {
                area.dock(p)
                    .filter(|pane| pane.dock.is_open())
                    .map(|pane| pane.dock.size())
            })
        })
        .unwrap_or(Points::ZERO);
    let bounds = a.dock_bounds(placement);
    DockSizing::new(placement)
        .with_area_width(size.width)
        .with_area_height(size.height)
        .with_opposite_dock_size(opposite)
        .with_size_bounds(bounds.min, bounds.max)
}

/// The size the dock at `placement` shows at for its `size` (tracked):
/// within what the area leaves it (`DockSizing::clamp`, as `gpui-base`'s
/// area clamps it to its bounds), and never more than the area, once the
/// area is laid out.
fn fit_dock(a: AreaCx, placement: DockPlacement, size: Points) -> Points {
    let area = a.size.get();
    let across = match placement {
        DockPlacement::Bottom => area.height,
        _ => area.width,
    };
    if across <= Points::ZERO {
        return size;
    }
    dock_sizing(a, placement).clamp(size).min(across)
}

/// How deep the band along each edge of the area is where a drag docks
/// the panel at that edge.
pub(crate) const EDGE_DROP_BAND: Points = px(32.0);

/// Where a drop at edge `placement` of the area (its frame `frame`, in the
/// root view's coordinates) would dock the panel: the band the pointer is
/// in for it, and what the dock would take (its kept size, or the default
/// one, fitted as the dock frame fits it; the bottom dock between the side
/// docks that show). `None` when an open dock with panels is there already
/// (its groups take the drop), or the area is not laid out.
pub(crate) fn edge_drop(
    a: AreaCx,
    placement: DockPlacement,
    frame: Bounds<Points>,
) -> Option<(Bounds<Points>, Bounds<Points>)> {
    if frame.size.width <= Points::ZERO || frame.size.height <= Points::ZERO {
        return None;
    }
    let (taken, size) = a.area.with(|area| match area.dock(placement) {
        Some(pane) => (
            pane.dock.is_open() && pane.tree.panels().next().is_some(),
            pane.dock.size(),
        ),
        None => (false, super::Dock::DEFAULT_SIZE),
    });
    if taken {
        return None;
    }
    let shown = |p: DockPlacement| {
        a.area
            .with(|area| {
                area.dock(p)
                    .filter(|pane| pane.dock.is_open())
                    .map(|pane| pane.dock.size())
            })
            .map_or(Points::ZERO, |size| fit_dock(a, p, size))
    };
    let size = fit_dock(a, placement, size);
    let band = EDGE_DROP_BAND.min(
        match placement {
            DockPlacement::Bottom => frame.size.height,
            _ => frame.size.width,
        } * 0.25,
    );
    let (x, y) = (frame.origin.x, frame.origin.y);
    let (w, h) = (frame.size.width, frame.size.height);
    let rect = |x: Points, y: Points, w: Points, h: Points| Bounds {
        origin: Point::new(x, y),
        size: Size::new(w.max(Points::ZERO), h.max(Points::ZERO)),
    };
    Some(match placement {
        DockPlacement::Left => (rect(x, y, band, h), rect(x, y, size, h)),
        DockPlacement::Right => (
            rect(x + w - band, y, band, h),
            rect(x + w - size, y, size, h),
        ),
        DockPlacement::Bottom => {
            let left = shown(DockPlacement::Left);
            let right = shown(DockPlacement::Right);
            let across = w - left - right;
            (
                rect(x + left, y + h - band, across, band),
                rect(x + left, y + h - size, across, size),
            )
        }
        DockPlacement::Center => return None,
    })
}

fn collapsible(a: AreaCx, placement: DockPlacement) -> bool {
    a.area.with_untracked(|area| {
        area.dock(placement)
            .is_some_and(|pane| pane.dock.is_collapsible())
    })
}

/// The size a dock shows while its handle is dragged to `raw`: within its
/// range, or (a collapsible one) following the pointer below its minimum,
/// towards closing.
fn shown_dock_size(a: AreaCx, placement: DockPlacement, raw: Points) -> Points {
    let min = a.dock_bounds(placement).min;
    if raw < min && collapsible(a, placement) {
        return raw.max(Points::ZERO);
    }
    dock_sizing(a, placement).clamp(raw)
}

/// A drag of a dock's handle ended at `raw`: a collapsible dock let go
/// nearer closed than its minimum closes (keeping its size for when it
/// opens), otherwise it takes the size within its range.
fn end_dock_drag(a: AreaCx, placement: DockPlacement, raw: Points) {
    let min = a.dock_bounds(placement).min;
    if collapsible(a, placement) && raw < min * 0.5 {
        a.edit(|area| area.set_dock_open(placement, false));
        return;
    }
    let size = dock_sizing(a, placement).clamp(raw);
    a.edit(|area| area.set_dock_size_with_min(placement, size, min));
}

// --- The drag preview -------------------------------------------------------

/// What follows the pointer while a tab is dragged: the app's
/// `renderDragPreview`, in an overlay at the pointer that takes no touches.
/// It moves by a transform, not its frame, so the drop indicator's layout
/// animation (`tab_group.rs`) leaves it at the pointer.
///
/// Overlays stack in the order they open, and the drop indicator opens
/// once the drag has a target, after the preview: the preview is mounted
/// again each time the indicator opens, a row keyed by
/// [`AreaCx::indicator_shown`] (a region run again would keep its node and
/// its place), so it stays on top (the indicator's outline would cross the
/// dragged tab's label in a terminal).
/// In-surface drag preview fallback for `surface` (main `DockArea` or a
/// floating window): visible only when no native desktop popup is hosting the
/// compact tab chip AND `surface` is the currently active preview surface
/// (`hovered_surface.unwrap_or(source_surface)`), rendered at that surface's
/// local pointer coordinates.
pub(crate) fn drag_preview_for_surface(a: AreaCx, surface: SurfaceId) -> AnyElement {
    let preview_state = computed(move || coordinator::active_drag_preview_for(a.id));
    let shown = computed(move || {
        if a.props.render_drag_preview.with(Option::is_none) {
            return false;
        }
        preview_state.with(|p| {
            let Some(p) = p.as_ref() else {
                return false;
            };
            if p.tear_off || super::floating::should_use_native_preview_popup(a, p) {
                return false;
            }
            coordinator::preview_target_surface(p) == &surface
        })
    });
    let dragged = computed(move || preview_state.with(|p| p.as_ref().map(|p| p.panel.clone())));
    let x = animated_value(0.0);
    let y = animated_value(0.0);
    effect(move || {
        if let Some(at) = preview_state.with(|p| p.as_ref().map(|p| p.local_pointer)) {
            x.set(at.x.0);
            y.set(at.y.0);
        }
    });
    // One row while the drag shows its preview, keyed by the indicator's
    // openings: a new key is a new row, so the old preview's node goes and
    // a new one opens, in the same commit.
    each(
        move || match shown.get() {
            true => vec![a.indicator_shown.get()],
            false => Vec::new(),
        },
        |&opened: &u32| opened,
        move |_, _| preview(a, dragged, x, y),
    )
}

/// The drag preview's overlay, at the pointer by `x` and `y`.
fn preview(
    a: AreaCx,
    dragged: Memo<Option<PanelId>>,
    x: AnimatedValue,
    y: AnimatedValue,
) -> impl IntoElement {
    overlay()
        .pointer_events(PointerEvents::None)
        .focusable(false)
        .left(Points::ZERO)
        .top(Points::ZERO)
        .bind_translate_x(&x)
        .bind_translate_y(&y)
        .child(dynamic(move || {
            let panel = dragged.get()?;
            let tab = untracked(|| super::tab_group::tab_value(a, &panel))?;
            a.props
                .render_drag_preview
                .get()
                .map(|r| r.render("preview", tab))
        }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn placement_top_edge_marks_center_left_right_but_not_bottom() {
        assert!(placement_is_top_edge(DockPlacement::Center));
        assert!(placement_is_top_edge(DockPlacement::Left));
        assert!(placement_is_top_edge(DockPlacement::Right));
        assert!(!placement_is_top_edge(DockPlacement::Bottom));
    }

    #[test]
    fn split_top_edge_propagation_handles_horizontal_vertical_and_mixed_nesting() {
        // Horizontal split at top edge: every child inherits top-edge.
        assert!(child_top_edge(true, Axis::Horizontal, true));
        assert!(child_top_edge(true, Axis::Horizontal, false));
        // Horizontal split NOT at top edge: no child is top-edge.
        assert!(!child_top_edge(false, Axis::Horizontal, true));
        assert!(!child_top_edge(false, Axis::Horizontal, false));

        // Vertical split at top edge: ONLY the first visible child inherits top-edge.
        assert!(child_top_edge(true, Axis::Vertical, true));
        assert!(!child_top_edge(true, Axis::Vertical, false));

        // Nested Horizontal containing Vertical:
        // Left column (top_edge = true) -> Vertical child 0 is true, child 1 is false.
        let left_col = child_top_edge(true, Axis::Horizontal, true);
        assert!(child_top_edge(left_col, Axis::Vertical, true));
        assert!(!child_top_edge(left_col, Axis::Vertical, false));
        // Right column (top_edge = true) -> Vertical child 0 is true, child 1 is false.
        let right_col = child_top_edge(true, Axis::Horizontal, false);
        assert!(child_top_edge(right_col, Axis::Vertical, true));
        assert!(!child_top_edge(right_col, Axis::Vertical, false));

        // Nested Vertical containing Horizontal:
        // Top row (top_edge = true) -> all horizontal children are top-edge.
        let top_row = child_top_edge(true, Axis::Vertical, true);
        assert!(child_top_edge(top_row, Axis::Horizontal, true));
        assert!(child_top_edge(top_row, Axis::Horizontal, false));
        // Bottom row (top_edge = false) -> no horizontal child is top-edge.
        let bottom_row = child_top_edge(true, Axis::Vertical, false);
        assert!(!child_top_edge(bottom_row, Axis::Horizontal, true));
        assert!(!child_top_edge(bottom_row, Axis::Horizontal, false));
    }

    #[test]
    fn panel_options_persist_defaults_to_true_and_round_trips_false() {
        let default_opts = DockPanelOptions::new("editor");
        assert_eq!(default_opts.persist, None);
        assert!(default_opts.is_persistent());

        let transient = DockPanelOptions::new("settings").with_persist(false);
        assert_eq!(transient.persist, Some(false));
        assert!(!transient.is_persistent());

        let explicit_true = transient.clone().with_persist(true);
        assert_eq!(explicit_true.persist, Some(true));
        assert!(explicit_true.is_persistent());
    }

    #[test]
    fn panel_options_dockable_and_allowed_docks_control_targets() {
        let default_opts = DockPanelOptions::new("tool");
        assert_eq!(default_opts.dockable, None);
        assert_eq!(default_opts.allowed_docks, None);
        assert!(default_opts.is_dockable());
        assert!(default_opts.allows_dock("default"));
        assert!(default_opts.allows_dock("dock-a"));

        let floating_only = DockPanelOptions::new("tool")
            .with_dockable(false)
            .with_allowed_docks(["dock-a"]);
        assert_eq!(floating_only.dockable, Some(false));
        assert!(!floating_only.is_dockable());
        assert!(!floating_only.allows_dock("dock-a"));
        assert!(!floating_only.allows_dock("default"));

        let scoped = DockPanelOptions::new("tool").with_allowed_docks(["dock-a"]);
        assert!(scoped.is_dockable());
        assert!(scoped.allows_dock("dock-a"));
        assert!(!scoped.allows_dock("dock-b"));
        assert!(!scoped.allows_dock("default"));
    }

    #[test]
    fn dock_panel_options_declares_dockable_and_allowed_docks_in_ts() {
        let declarations = nsh_core::element::declarations(&crate::registry(), &[]);
        let iface = declarations
            .split_once("export interface DockPanelOptions")
            .expect("DockPanelOptions interface must be declared")
            .1
            .split_once("\n}")
            .unwrap()
            .0;
        assert!(iface.contains("dockable?: boolean | null;"), "{iface}");
        assert!(
            iface.contains("allowedDocks?: (string)[] | null;"),
            "{iface}"
        );
    }
}

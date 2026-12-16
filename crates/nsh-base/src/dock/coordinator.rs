//! Engine-scoped drag coordinator across participating [`DockArea`](super::DockArea)
//! instances (sharing a `group`) and their native or inline floating windows.
//!
//! Coordinates:
//! - Concurrent zone measurement across every surface in a drag group.
//! - Exact OS z-order hit-testing via [`desktop::window_at_screen_point`] when
//!   global screen coordinates are available (Windows, macOS, Linux X11, and
//!   headless tests), plus z-order hit-testing across inline fake windows.
//! - Option A tear-off: dragging a tab past `tearOffThreshold` outside dock
//!   bounds with no drop target shows a translucent ghost preview and
//!   materializes a floating window on release.
//! - Multi-`<DockArea group="...">` atomic panel transfers across areas.
//! - Linux Wayland in-process cross-window drag (`StartDockDrag` +
//!   `WindowEvent::DockDrag`).
//! - Floating window titlebar drag-to-redock with `Alt`/`Ctrl` snap
//!   suppression.

use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    rc::Rc,
};

use nsh_core::{
    desktop::{Display, DisplayId, DragPhase, WindowDockDragEvent, WindowMoveDragEvent},
    element::desktop::{self, WindowRef},
    geometry::{Bounds, Point, Points, Size, point, px},
    keymap::Modifiers,
    prelude::*,
};

use super::{
    area::AreaDockTarget,
    dock_area::{AreaCx, DropAt, GroupRefs, TabDrag, Zone},
    floating::EffectiveFloatingMode,
    layout::{InsertTarget, NodeId, PanelId},
    tab_group::page_bounds,
};

/// Identifies a single dockable surface (an area's main surface or one of its
/// floating windows) within the engine-scoped [`DockDragCoordinator`].
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum SurfaceId {
    Main(u64),
    Floating(u64, SharedString),
}

impl SurfaceId {
    pub(crate) fn area_id(&self) -> u64 {
        match self {
            Self::Main(id) | Self::Floating(id, _) => *id,
        }
    }

    pub(crate) fn floating_id(&self) -> Option<&str> {
        match self {
            Self::Main(_) => None,
            Self::Floating(_, id) => Some(id.as_str()),
        }
    }
}

/// Active drop target currently lit on a specific surface.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ActiveSurfaceDrop {
    pub(crate) surface: SurfaceId,
    pub(crate) panel: PanelId,
    pub(crate) target: DropAt,
}

/// Option A drag-ghost preview state while a tab drag is in Tear-Off state.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct TearOffGhost {
    pub(crate) source_area_id: u64,
    pub(crate) panel: PanelId,
    /// Global screen pointer when available (desktop native ghost window).
    pub(crate) screen: Option<Point<Points>>,
    /// Source-window local pointer (inline ghost overlay).
    pub(crate) local: Point<Points>,
    /// Preview dimensions.
    pub(crate) size: Size<Points>,
}

/// Active tab drag preview state tracked by [`DockDragCoordinator`] so desktop
/// popups and per-surface fallback overlays always render on the correct window
/// at the pointer's exact coordinates.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ActiveDragPreview {
    pub(crate) area_id: u64,
    pub(crate) panel: PanelId,
    pub(crate) source_surface: SurfaceId,
    /// Surface currently under the pointer, if any.
    pub(crate) hovered_surface: Option<SurfaceId>,
    /// Pointer in the active surface's local (`page`) coordinates.
    pub(crate) local_pointer: Point<Points>,
    /// Global screen pointer when available (desktop native popup window).
    pub(crate) screen_point: Option<Point<Points>>,
    /// Whether the drag is currently in Option A tear-off state.
    pub(crate) tear_off: bool,
}

/// Returns the surface that should host the in-surface fallback drag preview:
/// the currently hovered surface when known, otherwise the surface where the
/// drag began (never blindly routing a floating window drag to `Main`).
pub(crate) fn preview_target_surface(preview: &ActiveDragPreview) -> &SurfaceId {
    preview
        .hovered_surface
        .as_ref()
        .unwrap_or(&preview.source_surface)
}

/// Registered surface in the coordinator.
#[derive(Clone)]
pub(crate) struct SurfaceRegistration {
    pub(crate) surface_id: SurfaceId,
    pub(crate) area: AreaCx,
    pub(crate) owner_window: WindowRef,
    pub(crate) root: ElementRef,
    pub(crate) center_el: Option<ElementRef>,
    pub(crate) is_native_window: bool,
}

#[derive(Clone)]
struct MeasuredSurface {
    surface_id: SurfaceId,
    area: AreaCx,
    window_node_id: Option<nsh_core::NodeId>,
    window_content_origin: Option<Point<Points>>,
    window_content_bounds: Option<Bounds<Points>>,
    frame: Option<Bounds<Points>>,
    center_frame: Option<Bounds<Points>>,
    zones: Vec<Zone>,
    is_native_window: bool,
    inline_z: usize,
}

#[derive(Clone)]
enum ActiveDragKind {
    Tab {
        source_area: AreaCx,
        source_surface: SurfaceId,
        panel: PanelId,
        source_group: Option<NodeId>,
        floatable: bool,
        tear_off_threshold: Points,
    },
    WindowHeader {
        source_area: AreaCx,
        floating_window_id: SharedString,
        panels: Vec<PanelId>,
        /// For native floating windows: the window node id to exclude from
        /// `window_at_screen_point`.
        native_window_node: Option<nsh_core::NodeId>,
    },
}

struct ActiveDrag {
    id: u64,
    token: String,
    kind: ActiveDragKind,
    measured: Vec<MeasuredSurface>,
    measured_ready: bool,
    last_pointer: Point<Points>,
    last_screen: Option<Point<Points>>,
    last_modifiers: Modifiers,
    /// Monotonic counter so stale `window_at_screen_point` answers are ignored.
    hit_seq: u64,
    /// Most recent OS z-order hit window from `window_at_screen_point`.
    last_hit_window: Option<Option<nsh_core::NodeId>>,
    /// Currently resolved drop destination.
    active_target: Option<(SurfaceId, AreaCx, DropAt)>,
    /// Whether the tab drag is currently in Tear-Off state (open space past threshold).
    tear_off: bool,
    /// Whether `StartDockDrag` was initiated for Linux Wayland.
    wayland_started: bool,
}

#[derive(Default)]
struct CoordinatorInner {
    next_area_id: u64,
    next_drag_id: u64,
    surfaces: Vec<SurfaceRegistration>,
    /// Drag-ghost windows to exclude from `window_at_screen_point` (resolved lazily
    /// via `WindowRef::node_id()` because `win.content(...)` runs before mount).
    ghost_windows: HashMap<u64, WindowRef>,
    /// Compact drag-preview popup windows to exclude from `window_at_screen_point`.
    preview_windows: HashMap<u64, WindowRef>,
    active_drag: Option<ActiveDrag>,
}

/// Reactive signals exposed to views without cloning the coordinator inner map.
#[derive(Clone)]
struct CoordinatorSignals {
    inner: Rc<RefCell<CoordinatorInner>>,
    active_drop: Signal<Option<ActiveSurfaceDrop>>,
    tear_off_ghost: Signal<Option<TearOffGhost>>,
    active_preview: Signal<Option<ActiveDragPreview>>,
    surfaces_version: Signal<u64>,
}

impl Default for CoordinatorSignals {
    fn default() -> Self {
        Self {
            inner: Rc::default(),
            active_drop: signal(None),
            tear_off_ghost: signal(None),
            active_preview: signal(None),
            surfaces_version: signal(0),
        }
    }
}

#[derive(Default, Clone)]
struct DockCoordinatorGlobal(CoordinatorSignals);

fn coordinator() -> CoordinatorSignals {
    nsh_core::element::global::<DockCoordinatorGlobal>()
        .get_untracked()
        .0
}

/// Allocates a unique area id within the current engine.
pub(crate) fn next_area_id() -> u64 {
    let c = coordinator();
    let mut inner = c.inner.borrow_mut();
    inner.next_area_id += 1;
    inner.next_area_id
}

/// The drag coordination group key for `area`: its explicit `group` prop if
/// non-empty, otherwise a private key unique to that `DockArea`.
pub(crate) fn group_key_of(area: AreaCx) -> SharedString {
    if let Some(group) = area.props.group.get_untracked()
        && !group.is_empty()
    {
        return group;
    }
    SharedString::from(format!("__private-dock-area-{}", area.id))
}

/// Registers a dockable surface (main `DockArea` or a floating window) for the
/// lifetime of the current reactive owner.
pub(crate) fn register_surface(reg: SurfaceRegistration) {
    let c = coordinator();
    let surface_id = reg.surface_id.clone();
    {
        let mut inner = c.inner.borrow_mut();
        inner.surfaces.retain(|s| s.surface_id != surface_id);
        inner.surfaces.push(reg);
    }
    // Bump `surfaces_version` after the component body runs (matching roving's
    // #6364 bookkeeping pattern) so mounting a DockArea does not write a signal
    // owned by the coordinator directly inside a component body or cleanup.
    let surfaces_version = c.surfaces_version;
    effect(move || {
        untracked(|| {
            if let Some(v) = surfaces_version.try_get() {
                surfaces_version.try_set(v.wrapping_add(1));
            }
        });
    });
    cleanup(move || {
        let Some(global) = nsh_core::element::try_global::<DockCoordinatorGlobal>() else {
            return;
        };
        let Some(c) = untracked(|| global.try_get()).map(|g| g.0) else {
            return;
        };
        let mut inner = c.inner.borrow_mut();
        inner.surfaces.retain(|s| s.surface_id != surface_id);
        drop(inner);
        untracked(|| {
            if let Some(v) = c.surfaces_version.try_get() {
                c.surfaces_version.try_set(v.wrapping_add(1));
            }
        });
    });
}

/// Finds the registered [`AreaCx`] that currently owns floating window
/// `win_id` across all mounted `DockArea` surfaces (tracked).
pub(crate) fn find_area_for_floating(win_id: &str) -> Option<AreaCx> {
    let global = nsh_core::element::try_global::<DockCoordinatorGlobal>()?;
    let c = global.try_get()?.0;
    let _ = c.surfaces_version.try_get();
    let candidates: Vec<(SurfaceId, AreaCx)> = c
        .inner
        .borrow()
        .surfaces
        .iter()
        .map(|s| (s.surface_id.clone(), s.area))
        .collect();
    if let Some((_, area)) = candidates
        .iter()
        .find(|(sid, _)| sid.floating_id() == Some(win_id))
    {
        return Some(*area);
    }
    let mut seen = HashSet::new();
    for (_, area) in candidates {
        if !seen.insert(area.id) {
            continue;
        }
        if area
            .area
            .try_get()
            .is_some_and(|a| a.floating(win_id).is_some())
        {
            return Some(area);
        }
    }
    None
}

/// Records or clears the native ghost window so `window_at_screen_point` excludes it.
pub(crate) fn set_ghost_window(area_id: u64, win: Option<WindowRef>) {
    let Some(global) = nsh_core::element::try_global::<DockCoordinatorGlobal>() else {
        return;
    };
    let Some(c) = untracked(|| global.try_get()).map(|g| g.0) else {
        return;
    };
    let mut inner = c.inner.borrow_mut();
    match win {
        Some(w) => {
            inner.ghost_windows.insert(area_id, w);
        }
        None => {
            inner.ghost_windows.remove(&area_id);
        }
    }
}

/// Records or clears the compact drag-preview popup window so
/// `window_at_screen_point` excludes it.
pub(crate) fn set_preview_window(area_id: u64, win: Option<WindowRef>) {
    let Some(global) = nsh_core::element::try_global::<DockCoordinatorGlobal>() else {
        return;
    };
    let Some(c) = untracked(|| global.try_get()).map(|g| g.0) else {
        return;
    };
    let mut inner = c.inner.borrow_mut();
    match win {
        Some(w) => {
            inner.preview_windows.insert(area_id, w);
        }
        None => {
            inner.preview_windows.remove(&area_id);
        }
    }
}

/// Reactive drop target currently active on `surface` (tracked).
pub(crate) fn active_drop_for(surface: &SurfaceId) -> Option<ActiveSurfaceDrop> {
    let c = coordinator();
    c.active_drop
        .with(|drop| drop.as_ref().filter(|d| &d.surface == surface).cloned())
}

/// Reactive tear-off ghost state originating from `area_id` (tracked).
pub(crate) fn tear_off_ghost_for(area_id: u64) -> Option<TearOffGhost> {
    let c = coordinator();
    c.tear_off_ghost.with(|ghost| {
        ghost
            .as_ref()
            .filter(|g| g.source_area_id == area_id)
            .cloned()
    })
}

/// Reactive active tab drag preview originating from `area_id` (tracked).
pub(crate) fn active_drag_preview_for(area_id: u64) -> Option<ActiveDragPreview> {
    let c = coordinator();
    c.active_preview
        .with(|preview| preview.as_ref().filter(|p| p.area_id == area_id).cloned())
}

type PendingTabMeasure = (
    PanelId,
    nsh_core::element::Answer<Option<nsh_core::Measurement>>,
);
type PendingZoneMeasure = (
    Option<NodeId>,
    Option<nsh_core::element::Answer<Option<nsh_core::Measurement>>>,
    Option<nsh_core::element::Answer<Option<nsh_core::Measurement>>>,
    Vec<PendingTabMeasure>,
);

struct PendingSurfaceMeasure {
    reg: SurfaceRegistration,
    frame: nsh_core::element::Answer<Option<nsh_core::Measurement>>,
    center_frame: Option<nsh_core::element::Answer<Option<nsh_core::Measurement>>>,
    zones: Vec<PendingZoneMeasure>,
}

/// Starts every `measure()` call for `reg` synchronously (before any `.await`)
/// so all surfaces in a drag group resolve together in one commit.
fn start_measure_surface(reg: SurfaceRegistration) -> PendingSurfaceMeasure {
    let compact = reg.area.compact.get_untracked();
    let is_main = matches!(reg.surface_id, SurfaceId::Main(_));
    let refs: Vec<GroupRefs> = reg.area.refs.with(|all| {
        all.iter()
            .filter(|r| r.surface == reg.surface_id && (!is_main || r.group.is_none() == compact))
            .cloned()
            .collect()
    });

    let frame = reg.root.measure();
    let center_frame = reg.center_el.map(|el| el.measure());
    let mut zones = Vec::with_capacity(refs.len());
    for r in &refs {
        let tabs: Vec<PendingTabMeasure> = r
            .tabs
            .borrow()
            .iter()
            .map(|(p, e)| (p.clone(), e.measure()))
            .collect();
        zones.push((
            r.group,
            r.bar.map(|b| b.measure()),
            r.content.map(|c| c.measure()),
            tabs,
        ));
    }

    PendingSurfaceMeasure {
        reg,
        frame,
        center_frame,
        zones,
    }
}

/// Awaits the measurements started by [`start_measure_surface`] and merges
/// `GroupRefs` sharing the same `group: Option<NodeId>` (e.g. an external
/// `<DockTabBar>` providing `bar`+`tabs` and a `tab_group` providing `content`).
async fn finish_measure_surface(pending: PendingSurfaceMeasure) -> MeasuredSurface {
    let reg = pending.reg;
    let frame = pending.frame.await.map(page_bounds);
    let center_frame = match pending.center_frame {
        Some(f) => f.await.map(page_bounds),
        None => None,
    };

    let mut zones: Vec<Zone> = Vec::with_capacity(pending.zones.len());
    for (group, bar, content, tabs) in pending.zones {
        let bar = match bar {
            Some(f) => f.await.map(page_bounds),
            None => None,
        };
        let content = match content {
            Some(f) => f.await.map(page_bounds),
            None => None,
        };
        let mut measured_tabs = Vec::with_capacity(tabs.len());
        for (panel, tab_f) in tabs {
            if let Some(m) = tab_f.await {
                measured_tabs.push((panel, page_bounds(m)));
            }
        }
        if let Some(existing) = zones.iter_mut().find(|z| z.group == group) {
            if bar.is_some() {
                existing.bar = bar;
            }
            if content.is_some() {
                existing.content = content;
            }
            if !measured_tabs.is_empty() {
                existing.tabs = measured_tabs;
            }
        } else {
            zones.push(Zone {
                group,
                bar,
                content,
                tabs: measured_tabs,
            });
        }
    }

    let win_state = reg.owner_window.state();
    let inline_z = match &reg.surface_id {
        SurfaceId::Floating(_, id) if !reg.is_native_window => reg.area.inline_z_of(id.as_str()),
        _ => 0,
    };

    MeasuredSurface {
        surface_id: reg.surface_id,
        area: reg.area,
        window_node_id: reg.owner_window.node_id(),
        window_content_origin: win_state.map(|s| s.content_bounds.origin),
        window_content_bounds: win_state.map(|s| s.content_bounds),
        frame,
        center_frame,
        zones,
        is_native_window: reg.is_native_window,
        inline_z,
    }
}

fn measure_group_surfaces(c: CoordinatorSignals, drag_id: u64, group_key: SharedString) {
    let regs: Vec<SurfaceRegistration> = {
        let inner = c.inner.borrow();
        inner
            .surfaces
            .iter()
            .filter(|s| group_key_of(s.area) == group_key)
            .cloned()
            .collect()
    };

    spawn(async move {
        let pending_all: Vec<PendingSurfaceMeasure> =
            regs.into_iter().map(start_measure_surface).collect();
        let mut measured = Vec::with_capacity(pending_all.len());
        for pending in pending_all {
            let m = finish_measure_surface(pending).await;
            if let SurfaceId::Main(_) = m.surface_id {
                m.area.frame.replace(m.frame);
                m.area.center_frame.replace(m.center_frame);
                m.area.zones.replace(m.zones.clone());
            }
            measured.push(m);
        }
        let re_eval = {
            let mut inner = c.inner.borrow_mut();
            if let Some(drag) = inner.active_drag.as_mut()
                && drag.id == drag_id
            {
                drag.measured = measured;
                drag.measured_ready = true;
                Some((drag.last_pointer, drag.last_screen, drag.last_modifiers))
            } else {
                None
            }
        };
        if let Some((pointer, screen, modifiers)) = re_eval {
            update_drag_resolution(&c, drag_id, pointer, screen, modifiers, true);
        }
    });
}

/// Begins a coordinated tab drag across every surface in `area`'s group.
pub(crate) fn start_tab_drag(
    area: AreaCx,
    source_surface: SurfaceId,
    panel: PanelId,
    source_group: Option<NodeId>,
    pointer: Point<Points>,
    screen: Option<Point<Points>>,
) {
    let c = coordinator();
    let group_key = group_key_of(area);
    let floatable = untracked(|| area.floating_enabled() && area.floatable(&panel));
    let tear_off_threshold = untracked(|| area.tear_off_threshold());

    area.drag.set(Some(TabDrag {
        panel: panel.clone(),
        source: source_group,
        pointer,
        target: None,
    }));
    area.zones.replace(Vec::new());
    area.frame.replace(None);
    area.center_frame.replace(None);

    let initial_preview = ActiveDragPreview {
        area_id: area.id,
        panel: panel.clone(),
        source_surface: source_surface.clone(),
        hovered_surface: Some(source_surface.clone()),
        local_pointer: pointer,
        screen_point: screen,
        tear_off: false,
    };

    let drag_id = {
        let mut inner = c.inner.borrow_mut();
        inner.next_drag_id += 1;
        let id = inner.next_drag_id;
        let token = format!("dock:{}:{id}", group_key.as_str());
        inner.active_drag = Some(ActiveDrag {
            id,
            token,
            kind: ActiveDragKind::Tab {
                source_area: area,
                source_surface,
                panel,
                source_group,
                floatable,
                tear_off_threshold,
            },
            measured: Vec::new(),
            measured_ready: false,
            last_pointer: pointer,
            last_screen: screen,
            last_modifiers: Modifiers::default(),
            hit_seq: 0,
            last_hit_window: None,
            active_target: None,
            tear_off: false,
            wayland_started: false,
        });
        id
    };
    c.active_drop.set(None);
    c.tear_off_ghost.set(None);
    c.active_preview.set(Some(initial_preview));

    measure_group_surfaces(c, drag_id, group_key);
}

/// Updates an active tab drag on pointer move.
pub(crate) fn move_tab_drag(
    area: AreaCx,
    pointer: Point<Points>,
    screen: Option<Point<Points>>,
    modifiers: Modifiers,
) {
    let c = coordinator();
    let (drag_id, measured_ready) = {
        let mut inner = c.inner.borrow_mut();
        let Some(drag) = inner.active_drag.as_mut() else {
            return;
        };
        if !matches!(&drag.kind, ActiveDragKind::Tab { source_area, .. } if source_area.id == area.id)
        {
            return;
        }
        drag.last_pointer = pointer;
        drag.last_screen = screen;
        drag.last_modifiers = modifiers;
        (drag.id, drag.measured_ready)
    };
    // Update the source area's pointer for its inline drag preview immediately.
    area.drag.update(|d| {
        if let Some(d) = d {
            d.pointer = pointer;
        }
    });
    if !measured_ready {
        c.active_preview.update(|p| {
            if let Some(p) = p
                && p.area_id == area.id
            {
                p.local_pointer = pointer;
                p.screen_point = screen;
            }
        });
    }
    update_drag_resolution(&c, drag_id, pointer, screen, modifiers, true);
}

/// Finishes an active tab drag on pointer release.
pub(crate) fn drop_tab_drag(
    area: AreaCx,
    pointer: Point<Points>,
    screen: Option<Point<Points>>,
    modifiers: Modifiers,
) {
    let c = coordinator();
    let drag_id = {
        let mut inner = c.inner.borrow_mut();
        let Some(drag) = inner.active_drag.as_mut() else {
            return;
        };
        if !matches!(&drag.kind, ActiveDragKind::Tab { source_area, .. } if source_area.id == area.id)
        {
            return;
        }
        drag.last_pointer = pointer;
        drag.last_screen = screen;
        drag.last_modifiers = modifiers;
        drag.id
    };

    // Perform synchronous resolution with the latest pointer/screen before committing.
    update_drag_resolution(&c, drag_id, pointer, screen, modifiers, false);

    let finished = {
        let mut inner = c.inner.borrow_mut();
        inner.active_drag.take()
    };
    clear_drag_ui(&c, Some(area));

    let Some(drag) = finished else {
        return;
    };
    let ActiveDragKind::Tab {
        source_area,
        panel,
        floatable,
        ..
    } = drag.kind
    else {
        return;
    };

    if let Some((_target_surface, target_area, at)) = drag.active_target {
        commit_tab_drop(source_area, target_area, panel, at);
    } else if drag.tear_off && floatable {
        commit_tear_off(source_area, panel, pointer, screen);
    }
}

/// Cancels an active tab drag without mutating layouts.
pub(crate) fn cancel_tab_drag(area: AreaCx) {
    let c = coordinator();
    {
        let mut inner = c.inner.borrow_mut();
        if let Some(drag) = &inner.active_drag
            && matches!(&drag.kind, ActiveDragKind::Tab { source_area, .. } if source_area.id == area.id)
        {
            inner.active_drag = None;
        }
    }
    clear_drag_ui(&c, Some(area));
}

fn clear_drag_ui(c: &CoordinatorSignals, source_area: Option<AreaCx>) {
    c.active_drop.set(None);
    c.tear_off_ghost.set(None);
    c.active_preview.set(None);
    if let Some(area) = source_area {
        area.drag.set(None);
        area.zones.replace(Vec::new());
        area.frame.replace(None);
        area.center_frame.replace(None);
    }
}

/// Commits a tab drop onto `target_area` (same area or cross-area in same group).
fn commit_tab_drop(source_area: AreaCx, target_area: AreaCx, panel: PanelId, at: DropAt) {
    if source_area.id == target_area.id {
        if let Some(edge) = at.edge {
            target_area.edit(|area| area.dock_panel(panel, edge));
            return;
        }
        let Some(group) = at.group else {
            return;
        };
        let target = match at.side {
            Some(placement) => InsertTarget::Split {
                node: group,
                placement,
                size: None,
            },
            None => InsertTarget::Tabs {
                node: group,
                ix: at.index,
                activate: true,
            },
        };
        if target_area.compact.get_untracked() {
            target_area.current.set(Some(group));
        }
        target_area.edit(|area| area.move_panel(panel, target));
        return;
    }

    // Cross-`<DockArea group="...">` transfer: insert into destination and
    // remove from source atomically.
    let inserted = if let Some(edge) = at.edge {
        target_area.edit(|area| area.dock_panel(panel.clone(), edge))
    } else if let Some(group) = at.group {
        let target = match at.side {
            Some(placement) => InsertTarget::Split {
                node: group,
                placement,
                size: None,
            },
            None => InsertTarget::Tabs {
                node: group,
                ix: at.index,
                activate: true,
            },
        };
        if target_area.compact.get_untracked() {
            target_area.current.set(Some(group));
        }
        target_area.edit(|area| area.move_panel(panel.clone(), target))
    } else {
        false
    };
    if inserted {
        source_area.edit(|area| area.remove_panel(panel.as_str()));
    }
}

/// Materializes a new floating window for `panel` at the drop location.
fn commit_tear_off(
    source_area: AreaCx,
    panel: PanelId,
    local: Point<Points>,
    screen: Option<Point<Points>>,
) {
    let default_size = untracked(|| source_area.floating_default_size());
    let mode = untracked(|| source_area.effective_floating_mode());
    let (bounds, display) = match mode {
        Some(EffectiveFloatingMode::Native) => {
            if let Some(screen_pt) = screen {
                let raw = Bounds {
                    origin: point(
                        screen_pt.x - default_size.width * 0.5,
                        screen_pt.y - px(16.0),
                    ),
                    size: default_size,
                };
                clamp_to_displays(raw, screen_pt)
            } else {
                // Wayland or no global screen coordinates: size only, let OS position.
                (
                    Bounds {
                        origin: point(px(120.0), px(120.0)),
                        size: default_size,
                    },
                    None,
                )
            }
        }
        _ => {
            let area_size = source_area.size.get_untracked();
            let area_origin = source_area
                .frame
                .get()
                .map_or(Point::default(), |f| f.origin);
            let local_in_area = point(local.x - area_origin.x, local.y - area_origin.y);
            let raw = Bounds {
                origin: point(
                    local_in_area.x - default_size.width * 0.5,
                    local_in_area.y - px(16.0),
                ),
                size: default_size,
            };
            (
                clamp_inline_bounds(
                    raw,
                    area_size,
                    untracked(|| source_area.floating_min_size()),
                    untracked(|| source_area.floating_max_size()),
                ),
                None,
            )
        }
    };
    let mut created_id = None;
    source_area.edit(|area| {
        created_id = area.detach_panel(panel, Some(bounds), display.clone(), false);
        created_id.is_some()
    });
    if let Some(win_id) = created_id {
        source_area.raise_inline_window(win_id.as_str());
    }
}

/// Clamps `bounds` to the display containing `cursor` (or the primary display),
/// returning the clamped bounds and that display's hex id string.
pub(crate) fn clamp_to_displays(
    bounds: Bounds<Points>,
    cursor: Point<Points>,
) -> (Bounds<Points>, Option<SharedString>) {
    let displays = desktop::displays();
    let display = displays
        .iter()
        .find(|d| d.bounds.contains(&cursor))
        .or_else(|| displays.iter().find(|d| d.primary))
        .or_else(|| displays.first());
    let Some(display) = display else {
        return (bounds, None);
    };
    let clamped = clamp_to_work_area(bounds, display);
    (clamped, Some(display_id_to_string(display.id)))
}

fn clamp_to_work_area(bounds: Bounds<Points>, display: &Display) -> Bounds<Points> {
    let work = display.visible_bounds;
    if work.size.width <= Points::ZERO || work.size.height <= Points::ZERO {
        return bounds;
    }
    let width = bounds.size.width.min(work.size.width);
    let height = bounds.size.height.min(work.size.height);
    let max_x = (work.right() - width).max(work.left());
    let max_y = (work.bottom() - height).max(work.top());
    Bounds {
        origin: point(
            bounds.origin.x.clamp(work.left(), max_x),
            bounds.origin.y.clamp(work.top(), max_y),
        ),
        size: Size::new(width, height),
    }
}

pub(crate) fn display_id_to_string(id: DisplayId) -> SharedString {
    SharedString::from(format!("{:016x}", id.0))
}

pub(crate) fn parse_display_id(s: &str) -> Option<DisplayId> {
    u64::from_str_radix(s, 16).ok().map(DisplayId)
}

/// Clamps inline fake window bounds inside `area_size` so at least 32pt of the
/// header always stays grabbable, applying mobile compact limits below 600pt.
pub(crate) fn clamp_inline_bounds(
    bounds: Bounds<Points>,
    area_size: Size<Points>,
    min_size: Size<Points>,
    max_size: Option<Size<Points>>,
) -> Bounds<Points> {
    let mut width = bounds.size.width.max(min_size.width);
    let mut height = bounds.size.height.max(min_size.height);
    if let Some(max) = max_size {
        width = width.min(max.width);
        height = height.min(max.height);
    }
    if area_size.width > Points::ZERO && area_size.height > Points::ZERO {
        if area_size.width < px(600.0) {
            let max_w = (area_size.width - px(24.0)).max(min_size.width.min(area_size.width));
            let max_h = (area_size.height - px(48.0)).max(min_size.height.min(area_size.height));
            width = width.min(max_w);
            height = height.min(max_h);
        } else {
            width = width.min(area_size.width);
            height = height.min(area_size.height);
        }
        let min_x = px(32.0) - width;
        let max_x = (area_size.width - px(32.0)).max(min_x);
        let max_y = (area_size.height - px(32.0)).max(px(0.0));
        Bounds {
            origin: point(
                bounds.origin.x.clamp(min_x, max_x),
                bounds.origin.y.clamp(px(0.0), max_y),
            ),
            size: Size::new(width, height),
        }
    } else {
        Bounds {
            origin: bounds.origin,
            size: Size::new(width, height),
        }
    }
}

// --- Native & Inline Floating Window Titlebar Drag-to-Redock ----------------

/// Routes `WindowEvent::MoveDrag` from a native floating window to live
/// re-dock target resolution (with `Alt`/`Ctrl` snap suppression).
pub(crate) fn handle_native_move_drag(
    area: AreaCx,
    floating_window_id: &str,
    event: &WindowMoveDragEvent,
) {
    if !untracked(|| area.floating_options().allows_window_drag_redock()) {
        return;
    }
    let c = coordinator();
    match event.phase {
        DragPhase::Start => {
            let panels = area.latest(|a| {
                a.floating(floating_window_id)
                    .map(|w| w.tree.panels().collect::<Vec<_>>())
                    .unwrap_or_default()
            });
            if panels.is_empty() {
                return;
            }
            let group_key = group_key_of(area);
            let native_window_node = area
                .native_window_ref(floating_window_id)
                .and_then(|w| w.node_id());
            let drag_id = {
                let mut inner = c.inner.borrow_mut();
                inner.next_drag_id += 1;
                let id = inner.next_drag_id;
                let token = format!("dock-win:{}:{id}", group_key.as_str());
                inner.active_drag = Some(ActiveDrag {
                    id,
                    token,
                    kind: ActiveDragKind::WindowHeader {
                        source_area: area,
                        floating_window_id: SharedString::from(floating_window_id.to_owned()),
                        panels,
                        native_window_node,
                    },
                    measured: Vec::new(),
                    measured_ready: false,
                    last_pointer: Point::default(),
                    last_screen: Some(event.cursor),
                    last_modifiers: event.modifiers,
                    hit_seq: 0,
                    last_hit_window: None,
                    active_target: None,
                    tear_off: false,
                    wayland_started: false,
                });
                id
            };
            c.active_drop.set(None);
            c.tear_off_ghost.set(None);
            measure_group_surfaces(c, drag_id, group_key);
        }
        DragPhase::Move => {
            let drag_id = {
                let mut inner = c.inner.borrow_mut();
                let Some(drag) = inner.active_drag.as_mut() else {
                    return;
                };
                if !matches!(
                    &drag.kind,
                    ActiveDragKind::WindowHeader {
                        source_area,
                        floating_window_id: id,
                        ..
                    } if source_area.id == area.id && id.as_str() == floating_window_id
                ) {
                    return;
                }
                drag.last_screen = Some(event.cursor);
                drag.last_modifiers = event.modifiers;
                drag.id
            };
            update_drag_resolution(
                &c,
                drag_id,
                Point::default(),
                Some(event.cursor),
                event.modifiers,
                true,
            );
        }
        DragPhase::End => {
            let drag_id = {
                let mut inner = c.inner.borrow_mut();
                let Some(drag) = inner.active_drag.as_mut() else {
                    return;
                };
                if !matches!(
                    &drag.kind,
                    ActiveDragKind::WindowHeader {
                        source_area,
                        floating_window_id: id,
                        ..
                    } if source_area.id == area.id && id.as_str() == floating_window_id
                ) {
                    return;
                }
                drag.last_screen = Some(event.cursor);
                drag.last_modifiers = event.modifiers;
                drag.id
            };
            update_drag_resolution(
                &c,
                drag_id,
                Point::default(),
                Some(event.cursor),
                event.modifiers,
                false,
            );
            let finished = {
                let mut inner = c.inner.borrow_mut();
                inner.active_drag.take()
            };
            clear_drag_ui(&c, None);
            if let Some(drag) = finished
                && !(event.modifiers.alt || event.modifiers.ctrl)
                && let Some((_surface, target_area, at)) = drag.active_target
                && let ActiveDragKind::WindowHeader {
                    source_area,
                    floating_window_id,
                    panels,
                    ..
                } = drag.kind
            {
                commit_window_redock(source_area, target_area, &floating_window_id, panels, at);
            }
        }
        DragPhase::Cancel => {
            {
                let mut inner = c.inner.borrow_mut();
                if let Some(drag) = &inner.active_drag
                    && matches!(
                        &drag.kind,
                        ActiveDragKind::WindowHeader {
                            source_area,
                            floating_window_id: id,
                            ..
                        } if source_area.id == area.id && id.as_str() == floating_window_id
                    )
                {
                    inner.active_drag = None;
                }
            }
            clear_drag_ui(&c, None);
        }
    }
}

/// Starts an inline fake window header drag for live re-docking.
pub(crate) fn start_inline_window_drag(
    area: AreaCx,
    floating_window_id: &str,
    pointer: Point<Points>,
) {
    if !untracked(|| area.floating_options().allows_window_drag_redock()) {
        return;
    }
    let c = coordinator();
    let panels = area.latest(|a| {
        a.floating(floating_window_id)
            .map(|w| w.tree.panels().collect::<Vec<_>>())
            .unwrap_or_default()
    });
    if panels.is_empty() {
        return;
    }
    let group_key = group_key_of(area);
    let drag_id = {
        let mut inner = c.inner.borrow_mut();
        inner.next_drag_id += 1;
        let id = inner.next_drag_id;
        let token = format!("dock-inline:{}:{id}", group_key.as_str());
        inner.active_drag = Some(ActiveDrag {
            id,
            token,
            kind: ActiveDragKind::WindowHeader {
                source_area: area,
                floating_window_id: SharedString::from(floating_window_id.to_owned()),
                panels,
                native_window_node: None,
            },
            measured: Vec::new(),
            measured_ready: false,
            last_pointer: pointer,
            last_screen: None,
            last_modifiers: Modifiers::default(),
            hit_seq: 0,
            last_hit_window: None,
            active_target: None,
            tear_off: false,
            wayland_started: false,
        });
        id
    };
    c.active_drop.set(None);
    c.tear_off_ghost.set(None);
    measure_group_surfaces(c, drag_id, group_key);
}

/// Moves an inline fake window header drag, showing live drop zones unless
/// `Alt` or `Ctrl` is held.
pub(crate) fn move_inline_window_drag(
    area: AreaCx,
    floating_window_id: &str,
    pointer: Point<Points>,
    modifiers: Modifiers,
) {
    let c = coordinator();
    let drag_id = {
        let mut inner = c.inner.borrow_mut();
        let Some(drag) = inner.active_drag.as_mut() else {
            return;
        };
        if !matches!(
            &drag.kind,
            ActiveDragKind::WindowHeader {
                source_area,
                floating_window_id: id,
                ..
            } if source_area.id == area.id && id.as_str() == floating_window_id
        ) {
            return;
        }
        drag.last_pointer = pointer;
        drag.last_screen = None;
        drag.last_modifiers = modifiers;
        drag.id
    };
    update_drag_resolution(&c, drag_id, pointer, None, modifiers, false);
}

/// Finishes an inline fake window header drag. Returns `true` if the floating
/// window was docked into a target (so the caller should not commit bounds).
pub(crate) fn end_inline_window_drag(
    area: AreaCx,
    floating_window_id: &str,
    pointer: Point<Points>,
    modifiers: Modifiers,
) -> bool {
    let c = coordinator();
    let drag_id = {
        let mut inner = c.inner.borrow_mut();
        let Some(drag) = inner.active_drag.as_mut() else {
            return false;
        };
        if !matches!(
            &drag.kind,
            ActiveDragKind::WindowHeader {
                source_area,
                floating_window_id: id,
                ..
            } if source_area.id == area.id && id.as_str() == floating_window_id
        ) {
            return false;
        }
        drag.last_pointer = pointer;
        drag.last_screen = None;
        drag.last_modifiers = modifiers;
        drag.id
    };
    update_drag_resolution(&c, drag_id, pointer, None, modifiers, false);
    let finished = {
        let mut inner = c.inner.borrow_mut();
        inner.active_drag.take()
    };
    clear_drag_ui(&c, None);
    let Some(drag) = finished else {
        return false;
    };
    if modifiers.alt || modifiers.ctrl {
        return false;
    }
    if let Some((_surface, target_area, at)) = drag.active_target
        && let ActiveDragKind::WindowHeader {
            source_area,
            floating_window_id,
            panels,
            ..
        } = drag.kind
    {
        return commit_window_redock(source_area, target_area, &floating_window_id, panels, at);
    }
    false
}

/// Cancels an inline fake window header drag.
pub(crate) fn cancel_inline_window_drag(area: AreaCx, floating_window_id: &str) {
    let c = coordinator();
    {
        let mut inner = c.inner.borrow_mut();
        if let Some(drag) = &inner.active_drag
            && matches!(
                &drag.kind,
                ActiveDragKind::WindowHeader {
                    source_area,
                    floating_window_id: id,
                    ..
                } if source_area.id == area.id && id.as_str() == floating_window_id
            )
        {
            inner.active_drag = None;
        }
    }
    clear_drag_ui(&c, None);
}

fn commit_window_redock(
    source_area: AreaCx,
    target_area: AreaCx,
    floating_window_id: &str,
    panels: Vec<PanelId>,
    at: DropAt,
) -> bool {
    if source_area.id == target_area.id {
        let dock_target = if let Some(edge) = at.edge {
            AreaDockTarget::Placement(edge)
        } else if let Some(group) = at.group {
            AreaDockTarget::Insert(match at.side {
                Some(placement) => InsertTarget::Split {
                    node: group,
                    placement,
                    size: None,
                },
                None => InsertTarget::Tabs {
                    node: group,
                    ix: at.index,
                    activate: true,
                },
            })
        } else {
            return false;
        };
        return target_area.edit(|area| area.dock_window(floating_window_id, Some(dock_target)));
    }

    // Cross-area window redock: move all panels into destination and remove the
    // floating window from source.
    let inserted = target_area.edit(|area| {
        let mut changed = false;
        if let Some(edge) = at.edge {
            for panel in &panels {
                changed |= area.dock_panel(panel.clone(), edge);
            }
        } else if let Some(group) = at.group {
            match at.side {
                Some(placement) => {
                    if let Some(first) = panels.first()
                        && area.move_panel(
                            first.clone(),
                            InsertTarget::Split {
                                node: group,
                                placement,
                                size: None,
                            },
                        )
                    {
                        changed = true;
                        if let Some(new_group) = area.group_of_panel(first.as_str()) {
                            for panel in panels.iter().skip(1) {
                                area.move_panel(
                                    panel.clone(),
                                    InsertTarget::Tabs {
                                        node: new_group,
                                        ix: None,
                                        activate: false,
                                    },
                                );
                            }
                        }
                    }
                }
                None => {
                    for (offset, panel) in panels.iter().enumerate() {
                        let ix = at.index.map(|base| base + offset);
                        changed |= area.move_panel(
                            panel.clone(),
                            InsertTarget::Tabs {
                                node: group,
                                ix,
                                activate: offset == 0,
                            },
                        );
                    }
                }
            }
        }
        changed
    });
    if inserted {
        source_area.edit(|area| area.remove_floating_window(floating_window_id));
    }
    inserted
}

// --- Linux Wayland Cross-Window DockDrag Routing ----------------------------

/// Handles `WindowEvent::DockDrag` delivered to a window hosting `surface`.
pub(crate) fn handle_window_dock_drag(surface: SurfaceId, event: &WindowDockDragEvent) {
    let c = coordinator();
    match event.phase {
        DragPhase::Start | DragPhase::Move => {
            let Some(local) = event.local else {
                return;
            };
            let (resolved, preview_update) = {
                let mut inner = c.inner.borrow_mut();
                let Some(drag) = inner.active_drag.as_mut() else {
                    return;
                };
                if drag.token != event.token {
                    return;
                }
                drag.last_modifiers = event.modifiers;
                let surfaces: Vec<MeasuredSurface> = drag
                    .measured
                    .iter()
                    .filter(|s| s.surface_id == surface)
                    .cloned()
                    .collect();
                let hit = resolve_among_surfaces(&drag.kind, &surfaces, local, event.modifiers);
                drag.active_target = hit.clone();
                drag.tear_off = false;
                let panel = drag_representative_panel(&drag.kind);
                let preview = match &drag.kind {
                    ActiveDragKind::Tab {
                        source_area,
                        source_surface,
                        panel,
                        ..
                    } => Some(ActiveDragPreview {
                        area_id: source_area.id,
                        panel: panel.clone(),
                        source_surface: source_surface.clone(),
                        hovered_surface: Some(surface.clone()),
                        local_pointer: local,
                        screen_point: None,
                        tear_off: false,
                    }),
                    ActiveDragKind::WindowHeader { .. } => None,
                };
                let drop = hit.map(|(s, _area, at)| ActiveSurfaceDrop {
                    surface: s,
                    panel,
                    target: at,
                });
                (drop, preview)
            };
            c.active_drop.set(resolved);
            c.tear_off_ghost.set(None);
            if preview_update.is_some() {
                c.active_preview.set(preview_update);
            }
        }
        DragPhase::End => {
            let finished = {
                let mut inner = c.inner.borrow_mut();
                let matches = inner
                    .active_drag
                    .as_ref()
                    .is_some_and(|d| d.token == event.token);
                if !matches {
                    return;
                }
                if let Some(local) = event.local
                    && let Some(drag) = inner.active_drag.as_mut()
                {
                    let surfaces: Vec<MeasuredSurface> = drag
                        .measured
                        .iter()
                        .filter(|s| s.surface_id == surface)
                        .cloned()
                        .collect();
                    drag.active_target =
                        resolve_among_surfaces(&drag.kind, &surfaces, local, event.modifiers);
                }
                inner.active_drag.take()
            };
            let Some(drag) = finished else {
                return;
            };
            let source_area = match &drag.kind {
                ActiveDragKind::Tab { source_area, .. } => Some(*source_area),
                ActiveDragKind::WindowHeader { .. } => None,
            };
            clear_drag_ui(&c, source_area);
            match drag.kind {
                ActiveDragKind::Tab {
                    source_area,
                    panel,
                    floatable,
                    ..
                } => {
                    if let Some((_s, target_area, at)) = drag.active_target {
                        commit_tab_drop(source_area, target_area, panel, at);
                    } else if event.local.is_none() && floatable {
                        commit_tear_off(source_area, panel, Point::default(), None);
                    }
                }
                ActiveDragKind::WindowHeader {
                    source_area,
                    floating_window_id,
                    panels,
                    ..
                } => {
                    if !(event.modifiers.alt || event.modifiers.ctrl)
                        && let Some((_s, target_area, at)) = drag.active_target
                    {
                        commit_window_redock(
                            source_area,
                            target_area,
                            &floating_window_id,
                            panels,
                            at,
                        );
                    }
                }
            }
        }
        DragPhase::Cancel => {
            let finished = {
                let mut inner = c.inner.borrow_mut();
                let matches = inner
                    .active_drag
                    .as_ref()
                    .is_some_and(|d| d.token == event.token);
                if !matches {
                    return;
                }
                inner.active_drag.take()
            };
            let Some(drag) = finished else {
                return;
            };
            let source_area = match &drag.kind {
                ActiveDragKind::Tab { source_area, .. } => Some(*source_area),
                ActiveDragKind::WindowHeader { .. } => None,
            };
            clear_drag_ui(&c, source_area);
            // Wayland `NoTarget` (cancelled outside every app window): detach!
            if event.local.is_none()
                && let ActiveDragKind::Tab {
                    source_area,
                    panel,
                    floatable: true,
                    ..
                } = drag.kind
            {
                commit_tear_off(source_area, panel, Point::default(), None);
            }
        }
    }
}

// --- Core Resolution Engine -------------------------------------------------

fn drag_representative_panel(kind: &ActiveDragKind) -> PanelId {
    match kind {
        ActiveDragKind::Tab { panel, .. } => panel.clone(),
        ActiveDragKind::WindowHeader { panels, .. } => {
            panels.first().cloned().unwrap_or_else(|| PanelId::from(""))
        }
    }
}

fn update_drag_resolution(
    c: &CoordinatorSignals,
    drag_id: u64,
    pointer: Point<Points>,
    screen: Option<Point<Points>>,
    modifiers: Modifiers,
    allow_async_hit_test: bool,
) {
    // 1. Check if Wayland needs `StartDockDrag` initiated (desktop with no global screen coords).
    let start_wayland: Option<(WindowRef, String, Size<Points>)> = {
        let mut inner = c.inner.borrow_mut();
        let CoordinatorInner {
            active_drag,
            surfaces,
            ..
        } = &mut *inner;
        let Some(drag) = active_drag.as_mut() else {
            return;
        };
        if drag.id != drag_id || !drag.measured_ready {
            return;
        }
        let mut trigger = None;
        if screen.is_none()
            && is_desktop()
            && !crate::terminal::is_terminal()
            && !drag.wayland_started
            && let ActiveDragKind::Tab {
                source_area,
                source_surface,
                source_group,
                ..
            } = &drag.kind
        {
            // Initiate OS-managed Wayland drag once leaving the source tab bar
            // (and there are other windows or floating is enabled).
            let has_other_windows = drag
                .measured
                .iter()
                .map(|m| m.window_node_id)
                .collect::<HashSet<_>>()
                .len()
                > 1;
            let floating_on = untracked(|| source_area.floating_enabled());
            if has_other_windows || floating_on {
                let left_bar = drag
                    .measured
                    .iter()
                    .find(|m| m.surface_id == *source_surface)
                    .and_then(|m| m.zones.iter().find(|z| z.group == *source_group))
                    .and_then(|z| z.bar)
                    .is_some_and(|bar| !bar.contains(&pointer));
                if left_bar
                    && let Some(reg) = surfaces.iter().find(|s| s.surface_id == *source_surface)
                {
                    drag.wayland_started = true;
                    trigger = Some((
                        reg.owner_window.clone(),
                        drag.token.clone(),
                        Size::new(px(160.0), px(36.0)),
                    ));
                }
            }
        }
        trigger
    };
    if let Some((win, token, preview_size)) = start_wayland {
        win.start_dock_drag(token, Some(preview_size));
    }

    // 2. If global screen coordinates are present and async OS hit-testing is
    //    allowed, ask `window_at_screen_point` for exact z-order across OS windows.
    let hit_query = if allow_async_hit_test
        && let Some(screen_pt) = screen
        && is_desktop()
        && !crate::terminal::is_terminal()
    {
        let mut inner = c.inner.borrow_mut();
        let exclude: Vec<nsh_core::NodeId> = {
            let mut ex: Vec<nsh_core::NodeId> = inner
                .ghost_windows
                .values()
                .chain(inner.preview_windows.values())
                .filter_map(WindowRef::node_id)
                .collect();
            if let Some(drag) = &inner.active_drag
                && let ActiveDragKind::WindowHeader {
                    native_window_node: Some(node),
                    ..
                } = &drag.kind
            {
                ex.push(*node);
            }
            ex
        };
        inner.active_drag.as_mut().and_then(|drag| {
            if drag.id != drag_id {
                return None;
            }
            drag.hit_seq += 1;
            Some((drag.hit_seq, screen_pt, exclude))
        })
    } else {
        None
    };

    if let Some((seq, screen_pt, exclude)) = hit_query {
        let c_async = c.clone();
        spawn(async move {
            let hit = desktop::window_at_screen_point(screen_pt, exclude).await;
            let apply = {
                let mut inner = c_async.inner.borrow_mut();
                if let Some(drag) = inner.active_drag.as_mut()
                    && drag.id == drag_id
                    && drag.hit_seq == seq
                {
                    drag.last_hit_window = Some(hit);
                    Some((drag.last_pointer, drag.last_screen, drag.last_modifiers))
                } else {
                    None
                }
            };
            if let Some((p, s, m)) = apply {
                apply_resolution_now(&c_async, drag_id, p, s, m);
            }
        });
    }

    // 3. Apply immediate synchronous resolution (using last OS hit or local/screen bounds).
    apply_resolution_now(c, drag_id, pointer, screen, modifiers);
}

fn apply_resolution_now(
    c: &CoordinatorSignals,
    drag_id: u64,
    pointer: Point<Points>,
    screen: Option<Point<Points>>,
    modifiers: Modifiers,
) {
    let outcome = {
        let mut inner = c.inner.borrow_mut();
        let aux_nodes: Vec<nsh_core::NodeId> = inner
            .ghost_windows
            .values()
            .chain(inner.preview_windows.values())
            .filter_map(WindowRef::node_id)
            .collect();
        let Some(drag) = inner.active_drag.as_mut() else {
            return;
        };
        if drag.id != drag_id || !drag.measured_ready {
            return;
        }

        // Window header drag with Alt/Ctrl suppresses all snapping immediately.
        let suppressed = matches!(drag.kind, ActiveDragKind::WindowHeader { .. })
            && (modifiers.alt || modifiers.ctrl);

        let resolved: Option<(SurfaceId, AreaCx, DropAt)> = if suppressed {
            None
        } else if let Some(screen_pt) = screen
            && is_desktop()
            && !crate::terminal::is_terminal()
        {
            resolve_with_screen(drag, pointer, screen_pt, modifiers, &aux_nodes)
        } else {
            resolve_local(drag, pointer, modifiers)
        };

        let tear_off = if resolved.is_some() {
            false
        } else {
            compute_tear_off(drag, pointer, screen)
        };

        drag.active_target = resolved.clone();
        drag.tear_off = tear_off;

        let panel = drag_representative_panel(&drag.kind);
        let active_drop = resolved.map(|(surface, _area, target)| ActiveSurfaceDrop {
            surface,
            panel: panel.clone(),
            target,
        });
        let source_area_for_tab = match &drag.kind {
            ActiveDragKind::Tab {
                source_area,
                source_surface,
                ..
            } => Some((*source_area, source_surface.clone())),
            ActiveDragKind::WindowHeader { .. } => None,
        };
        let preview = match &drag.kind {
            ActiveDragKind::Tab {
                source_area,
                source_surface,
                panel,
                ..
            } => {
                let (hovered_surface, local_pointer) = resolve_preview_surface_and_local(
                    drag,
                    active_drop.as_ref().map(|d| &d.surface),
                    pointer,
                    screen,
                    &aux_nodes,
                );
                Some(ActiveDragPreview {
                    area_id: source_area.id,
                    panel: panel.clone(),
                    source_surface: source_surface.clone(),
                    hovered_surface,
                    local_pointer,
                    screen_point: screen,
                    tear_off,
                })
            }
            ActiveDragKind::WindowHeader { .. } => None,
        };
        let ghost = if tear_off
            && let ActiveDragKind::Tab {
                source_area, panel, ..
            } = &drag.kind
        {
            let size = untracked(|| source_area.floating_default_size());
            Some(TearOffGhost {
                source_area_id: source_area.id,
                panel: panel.clone(),
                screen,
                local: pointer,
                size,
            })
        } else {
            None
        };
        (active_drop, ghost, preview, source_area_for_tab)
    };

    let (active_drop, ghost, preview, source_area_for_tab) = outcome;
    c.active_drop.set(active_drop.clone());
    c.tear_off_ghost.set(ghost);
    c.active_preview.set(preview);

    // Mirror the target on `source_area.drag` when the target is on the source's
    // main surface so existing `DockArea` consumers/tests stay 100% in sync.
    if let Some((source_area, source_surface)) = source_area_for_tab {
        let local_target = active_drop
            .as_ref()
            .filter(|d| d.surface == source_surface)
            .map(|d| d.target);
        source_area.drag.update(|d| {
            if let Some(d) = d {
                d.target = local_target;
            }
        });
    }
}

fn resolve_with_screen(
    drag: &ActiveDrag,
    pointer: Point<Points>,
    screen_pt: Point<Points>,
    modifiers: Modifiers,
    aux_nodes: &[nsh_core::NodeId],
) -> Option<(SurfaceId, AreaCx, DropAt)> {
    // If no participating surface has reported desktop window bounds, fall back
    // to window-local resolution (e.g. non-windowed or single-surface roots).
    if drag
        .measured
        .iter()
        .all(|m| m.window_content_bounds.is_none())
    {
        return resolve_local(drag, pointer, modifiers);
    }
    // Exclude dragged native window if this is a WindowHeader drag.
    let excluded_node = match &drag.kind {
        ActiveDragKind::WindowHeader {
            native_window_node, ..
        } => *native_window_node,
        ActiveDragKind::Tab { .. } => None,
    };

    // 1. Prefer exact OS z-order hit window when `window_at_screen_point` has answered.
    let target_window_node: Option<nsh_core::NodeId> = match drag.last_hit_window {
        Some(Some(hit)) if Some(hit) != excluded_node && !aux_nodes.contains(&hit) => {
            // Confirm `screen_pt` is still inside that hit window's bounds if known
            // (or accept if bounds weren't reported yet).
            let still_inside = drag
                .measured
                .iter()
                .find(|m| m.window_node_id == Some(hit))
                .and_then(|m| m.window_content_bounds)
                .is_none_or(|b| b.contains(&screen_pt));
            if still_inside {
                Some(hit)
            } else {
                find_window_containing_screen(drag, screen_pt, excluded_node)
            }
        }
        Some(None) => {
            // OS reported no app window (another OS app covers cursor or open desktop).
            // Double check if `screen_pt` moved back into a known participating window
            // before the next async hit-test completes.
            find_window_containing_screen(drag, screen_pt, excluded_node)
        }
        _ => find_window_containing_screen(drag, screen_pt, excluded_node),
    };

    let win_node = target_window_node?;

    let candidates: Vec<MeasuredSurface> = drag
        .measured
        .iter()
        .filter(|m| m.window_node_id == Some(win_node))
        .cloned()
        .collect();
    if candidates.is_empty() {
        return None;
    }

    // Convert global screen coordinates into the target window's local (`page`)
    // coordinates, or reuse `pointer` directly if this is the source window and
    // content_origin is unavailable.
    let local = candidates
        .first()
        .and_then(|m| m.window_content_origin)
        .map(|origin| point(screen_pt.x - origin.x, screen_pt.y - origin.y))
        .unwrap_or(pointer);

    resolve_among_surfaces(&drag.kind, &candidates, local, modifiers)
}

fn find_window_containing_screen(
    drag: &ActiveDrag,
    screen_pt: Point<Points>,
    excluded_node: Option<nsh_core::NodeId>,
) -> Option<nsh_core::NodeId> {
    // Prefer floating windows (higher visual z-order in typical use), then main windows.
    for prefer_floating in [true, false] {
        for m in &drag.measured {
            let is_floating = matches!(m.surface_id, SurfaceId::Floating(_, _));
            if is_floating != prefer_floating {
                continue;
            }
            if m.window_node_id == excluded_node {
                continue;
            }
            if let Some(bounds) = m.window_content_bounds
                && bounds.contains(&screen_pt)
            {
                return m.window_node_id;
            }
        }
    }
    None
}

fn resolve_local(
    drag: &ActiveDrag,
    pointer: Point<Points>,
    modifiers: Modifiers,
) -> Option<(SurfaceId, AreaCx, DropAt)> {
    let source_window = match &drag.kind {
        ActiveDragKind::Tab { source_surface, .. } => drag
            .measured
            .iter()
            .find(|m| m.surface_id == *source_surface)
            .and_then(|m| m.window_node_id),
        ActiveDragKind::WindowHeader { source_area, .. } => drag
            .measured
            .iter()
            .find(|m| m.surface_id == SurfaceId::Main(source_area.id))
            .and_then(|m| m.window_node_id),
    };
    let candidates: Vec<MeasuredSurface> = drag
        .measured
        .iter()
        .filter(|m| source_window.is_none() || m.window_node_id == source_window)
        .cloned()
        .collect();
    resolve_among_surfaces(&drag.kind, &candidates, pointer, modifiers)
}

/// Resolves a drop target among `surfaces` (sharing one OS window) at window-local `at`.
fn resolve_among_surfaces(
    kind: &ActiveDragKind,
    surfaces: &[MeasuredSurface],
    at: Point<Points>,
    _modifiers: Modifiers,
) -> Option<(SurfaceId, AreaCx, DropAt)> {
    let excluded_floating: Option<(u64, &str)> = match kind {
        ActiveDragKind::WindowHeader {
            source_area,
            floating_window_id,
            ..
        } => Some((source_area.id, floating_window_id.as_str())),
        ActiveDragKind::Tab { .. } => None,
    };

    // 1. Check inline fake windows first in descending z-order (front-most wins
    //    and occludes lower windows / main content behind it).
    let mut inline_floating: Vec<&MeasuredSurface> = surfaces
        .iter()
        .filter(|s| {
            !s.is_native_window
                && matches!(s.surface_id, SurfaceId::Floating(_, _))
                && excluded_floating
                    != Some((
                        s.surface_id.area_id(),
                        s.surface_id.floating_id().unwrap_or(""),
                    ))
        })
        .collect();
    inline_floating.sort_by_key(|a| std::cmp::Reverse(a.inline_z));

    for surface in inline_floating {
        if surface_covers_point(surface, at) {
            return resolve_on_surface(kind, surface, at)
                .map(|drop| (surface.surface_id.clone(), surface.area, drop));
        }
    }

    // 2. Check native floating windows or main surfaces.
    for surface in surfaces {
        if !surface.is_native_window && matches!(surface.surface_id, SurfaceId::Floating(_, _)) {
            continue;
        }
        if let Some((ex_area, ex_win)) = excluded_floating
            && surface.surface_id.area_id() == ex_area
            && surface.surface_id.floating_id() == Some(ex_win)
        {
            continue;
        }
        if surface_covers_point(surface, at)
            && let Some(drop) = resolve_on_surface(kind, surface, at)
        {
            return Some((surface.surface_id.clone(), surface.area, drop));
        }
    }
    None
}

fn surface_covers_point(surface: &MeasuredSurface, at: Point<Points>) -> bool {
    if surface.frame.is_some_and(|f| f.contains(&at)) {
        return true;
    }
    // External `<DockTabBar>` (e.g. inside `<TitleBar>`) sits above `DockArea`'s
    // root frame, so check measured tab bars too!
    surface
        .zones
        .iter()
        .any(|z| z.bar.is_some_and(|bar| bar.contains(&at)))
}

fn panel_allows_dock_surface(source_area: AreaCx, target_area: AreaCx, panel: &PanelId) -> bool {
    let target_dock_id = target_area.dock_id();
    source_area.allows_dock_id(panel, target_dock_id.as_str())
        && (source_area.id == target_area.id
            || target_area.allows_dock_id(panel, target_dock_id.as_str()))
}

fn resolve_on_surface(
    kind: &ActiveDragKind,
    surface: &MeasuredSurface,
    at: Point<Points>,
) -> Option<DropAt> {
    let is_floating_surface = matches!(surface.surface_id, SurfaceId::Floating(_, _));
    match kind {
        ActiveDragKind::Tab {
            source_area,
            source_surface,
            panel,
            source_group,
            ..
        } => {
            let same_floating = is_floating_surface && *source_surface == surface.surface_id;
            if !same_floating
                && !untracked(|| panel_allows_dock_surface(*source_area, surface.area, panel))
            {
                return None;
            }
            let source = if source_area.id == surface.area.id {
                *source_group
            } else {
                None
            };
            let drag = TabDrag {
                panel: panel.clone(),
                source,
                pointer: at,
                target: None,
            };
            untracked(|| {
                surface.area.resolve_in_surface(
                    &drag,
                    &surface.zones,
                    surface.frame,
                    surface.center_frame,
                    !is_floating_surface,
                    at,
                )
            })
        }
        ActiveDragKind::WindowHeader {
            source_area,
            panels,
            ..
        } => {
            let first = panels.first()?;
            if !untracked(|| {
                panels
                    .iter()
                    .all(|panel| panel_allows_dock_surface(*source_area, surface.area, panel))
            }) {
                return None;
            }
            let drag = TabDrag {
                panel: first.clone(),
                source: None,
                pointer: at,
                target: None,
            };
            let candidate = untracked(|| {
                surface.area.resolve_in_surface(
                    &drag,
                    &surface.zones,
                    surface.frame,
                    surface.center_frame,
                    !is_floating_surface,
                    at,
                )
            })?;
            // Verify EVERY panel in the floating window is permitted at the destination.
            let all_allowed = untracked(|| {
                panels.iter().all(|panel| {
                    if let Some(edge) = candidate.edge {
                        surface.area.allows(panel, edge)
                    } else if let Some(group) = candidate.group {
                        surface.area.may_land_panel(panel, group)
                    } else {
                        false
                    }
                })
            });
            all_allowed.then_some(candidate)
        }
    }
}

/// Computes the hovered surface and surface-local pointer for the active tab
/// drag preview so fallback overlays always render on the surface under the
/// pointer in that surface's coordinate space.
fn resolve_preview_surface_and_local(
    drag: &ActiveDrag,
    resolved_surface: Option<&SurfaceId>,
    pointer: Point<Points>,
    screen: Option<Point<Points>>,
    aux_nodes: &[nsh_core::NodeId],
) -> (Option<SurfaceId>, Point<Points>) {
    if let Some(target_sid) = resolved_surface {
        let local = if let Some(screen_pt) = screen
            && let Some(origin) = drag
                .measured
                .iter()
                .find(|m| &m.surface_id == target_sid)
                .and_then(|m| m.window_content_origin)
        {
            point(screen_pt.x - origin.x, screen_pt.y - origin.y)
        } else {
            pointer
        };
        return (Some(target_sid.clone()), local);
    }

    if let Some(screen_pt) = screen
        && is_desktop()
        && !crate::terminal::is_terminal()
        && !drag
            .measured
            .iter()
            .all(|m| m.window_content_bounds.is_none())
    {
        let hit_node = match drag.last_hit_window {
            Some(Some(hit)) if !aux_nodes.contains(&hit) => {
                let still_inside = drag
                    .measured
                    .iter()
                    .find(|m| m.window_node_id == Some(hit))
                    .and_then(|m| m.window_content_bounds)
                    .is_none_or(|b| b.contains(&screen_pt));
                if still_inside {
                    Some(hit)
                } else {
                    find_window_containing_screen(drag, screen_pt, None)
                }
            }
            _ => find_window_containing_screen(drag, screen_pt, None),
        };
        if let Some(win_node) = hit_node
            && let Some(surface) = drag
                .measured
                .iter()
                .find(|m| m.window_node_id == Some(win_node))
        {
            let local = surface
                .window_content_origin
                .map(|origin| point(screen_pt.x - origin.x, screen_pt.y - origin.y))
                .unwrap_or(pointer);
            return (Some(surface.surface_id.clone()), local);
        }
        return (None, pointer);
    }

    // Inline / no global screen coords: prefer topmost inline floating window
    // covering `pointer`, then any other covering surface in the same window.
    let mut inline_floating: Vec<&MeasuredSurface> = drag
        .measured
        .iter()
        .filter(|s| !s.is_native_window && matches!(s.surface_id, SurfaceId::Floating(_, _)))
        .collect();
    inline_floating.sort_by_key(|a| std::cmp::Reverse(a.inline_z));
    for surface in inline_floating {
        if surface_covers_point(surface, pointer) {
            return (Some(surface.surface_id.clone()), pointer);
        }
    }
    if let Some(surface) = drag
        .measured
        .iter()
        .find(|s| surface_covers_point(s, pointer))
    {
        return (Some(surface.surface_id.clone()), pointer);
    }
    (None, pointer)
}

/// Pure geometric decision for Option A tear-off when no docking drop target is
/// active (`resolved.is_none()`).
///
/// Enters tear-off when `floatable` is enabled, the dragged tab is not the sole
/// panel of an already-floating window, and `pt` is EITHER at least `threshold`
/// outside `dock_rect` OR at least `threshold` away from `source_bar_rect`.
pub(crate) fn should_tear_off(
    floatable: bool,
    sole_floating_panel: bool,
    dock_rect: Option<Bounds<Points>>,
    source_bar_rect: Option<Bounds<Points>>,
    pt: Point<Points>,
    threshold: Points,
) -> bool {
    if !floatable || sole_floating_panel {
        return false;
    }
    if let Some(rect) = dock_rect
        && distance_outside(rect, pt) >= threshold
    {
        return true;
    }
    if let Some(bar) = source_bar_rect
        && distance_outside(bar, pt) >= threshold
    {
        return true;
    }
    false
}

fn shift_bounds(b: Bounds<Points>, origin: Point<Points>) -> Bounds<Points> {
    Bounds {
        origin: point(origin.x + b.origin.x, origin.y + b.origin.y),
        size: b.size,
    }
}

fn compute_tear_off(
    drag: &ActiveDrag,
    pointer: Point<Points>,
    screen: Option<Point<Points>>,
) -> bool {
    let ActiveDragKind::Tab {
        source_area,
        source_surface,
        source_group,
        floatable,
        tear_off_threshold,
        ..
    } = &drag.kind
    else {
        return false;
    };
    if !*floatable
        || untracked(|| source_area.props.locked.get() || source_area.zoomed.get().is_some())
    {
        return false;
    }
    let Some(source) = drag
        .measured
        .iter()
        .find(|m| m.surface_id == *source_surface)
    else {
        return false;
    };
    let is_native =
        untracked(|| source_area.effective_floating_mode() == Some(EffectiveFloatingMode::Native));

    // If the tab came from a floating window that only has 1 panel, tearing it
    // off into open space is a no-op (it's already in its own floating window!).
    let sole_floating_panel = match source_surface {
        SurfaceId::Floating(_, win_id) => source_area.latest(|a| {
            a.floating(win_id.as_str())
                .map_or(0, |w| w.tree.panels().count())
                <= 1
        }),
        SurfaceId::Main(_) => false,
    };

    let source_bar_local = source
        .zones
        .iter()
        .find(|z| z.group == *source_group)
        .and_then(|z| z.bar);

    if is_native && let (Some(screen_pt), Some(win_bounds)) = (screen, source.window_content_bounds)
    {
        let dock_rect = Some(
            source
                .frame
                .map(|f| shift_bounds(f, win_bounds.origin))
                .unwrap_or(win_bounds),
        );
        let bar_rect = source_bar_local.map(|bar| shift_bounds(bar, win_bounds.origin));
        return should_tear_off(
            *floatable,
            sole_floating_panel,
            dock_rect,
            bar_rect,
            screen_pt,
            *tear_off_threshold,
        );
    }

    should_tear_off(
        *floatable,
        sole_floating_panel,
        source.frame,
        source_bar_local,
        pointer,
        *tear_off_threshold,
    )
}

/// Euclidean distance from `pt` to the nearest point of `rect` (`0` if inside).
pub(crate) fn distance_outside(rect: Bounds<Points>, pt: Point<Points>) -> Points {
    let dx = if pt.x < rect.left() {
        rect.left().0 - pt.x.0
    } else if pt.x > rect.right() {
        pt.x.0 - rect.right().0
    } else {
        0.0
    };
    let dy = if pt.y < rect.top() {
        rect.top().0 - pt.y.0
    } else if pt.y > rect.bottom() {
        pt.y.0 - rect.bottom().0
    } else {
        0.0
    };
    px(dx.hypot(dy))
}

#[cfg(test)]
mod tests {
    use nsh_core::geometry::size;

    use super::*;

    fn rect(x: f32, y: f32, w: f32, h: f32) -> Bounds<Points> {
        Bounds {
            origin: point(px(x), px(y)),
            size: size(px(w), px(h)),
        }
    }

    #[test]
    fn should_tear_off_triggers_in_inner_non_dock_zone_past_threshold() {
        let dock = Some(rect(0.0, 0.0, 800.0, 600.0));
        let bar = Some(rect(0.0, 0.0, 800.0, 34.0));
        let threshold = px(28.0);

        // Inside the source tab bar or within 28pt below it: do NOT tear off.
        assert!(!should_tear_off(
            true,
            false,
            dock,
            bar,
            point(px(120.0), px(16.0)),
            threshold
        ));
        assert!(!should_tear_off(
            true,
            false,
            dock,
            bar,
            point(px(120.0), px(61.0)),
            threshold
        ));

        // 28pt+ away from the source tab bar inside an inner non-dock zone: DO tear off!
        assert!(should_tear_off(
            true,
            false,
            dock,
            bar,
            point(px(400.0), px(62.0)),
            threshold
        ));
        assert!(should_tear_off(
            true,
            false,
            dock,
            bar,
            point(px(400.0), px(300.0)),
            threshold
        ));

        // Outside the dock rect by >= 28pt: DO tear off even without bar rect.
        assert!(should_tear_off(
            true,
            false,
            dock,
            None,
            point(px(830.0), px(10.0)),
            threshold
        ));

        // Guardrails: non-floatable panel or sole panel of an already-floating window never tears off.
        assert!(!should_tear_off(
            false,
            false,
            dock,
            bar,
            point(px(400.0), px(300.0)),
            threshold
        ));
        assert!(!should_tear_off(
            true,
            true,
            dock,
            bar,
            point(px(400.0), px(300.0)),
            threshold
        ));
        assert!(!should_tear_off(
            true,
            true,
            dock,
            bar,
            point(px(900.0), px(300.0)),
            threshold
        ));
    }

    #[test]
    fn preview_target_surface_prefers_hovered_and_never_routes_floating_to_main() {
        let main = SurfaceId::Main(1);
        let float_1 = SurfaceId::Floating(1, SharedString::from("float-1"));

        // Dragging a tab inside a floating window with hovered = float_1 -> renders on float_1.
        let p_in_float = ActiveDragPreview {
            area_id: 1,
            panel: PanelId::from("a"),
            source_surface: float_1.clone(),
            hovered_surface: Some(float_1.clone()),
            local_pointer: point(px(40.0), px(40.0)),
            screen_point: None,
            tear_off: false,
        };
        assert_eq!(preview_target_surface(&p_in_float), &float_1);
        assert_ne!(preview_target_surface(&p_in_float), &main);

        // When hovered_surface is None, falls back to source_surface (float_1), NOT main.
        let p_open = ActiveDragPreview {
            hovered_surface: None,
            ..p_in_float.clone()
        };
        assert_eq!(preview_target_surface(&p_open), &float_1);

        // Once pointer moves over main window, hovered_surface switches cleanly to main.
        let p_over_main = ActiveDragPreview {
            hovered_surface: Some(main.clone()),
            ..p_in_float
        };
        assert_eq!(preview_target_surface(&p_over_main), &main);
    }
}

//! External tab-bar projection: [`DockScope`] and [`DockTabBar`].
//!
//! Lets any NSH app project a [`DockArea`](super::DockArea)'s primary center
//! tab strip (or a detached floating window's tab strip) into an external
//! container such as a custom OS `<TitleBar>` or `renderFloatingHeader(win)`.
//!
//! - Under `whenSplit: "inline"` (the default), while the target has 1 tab
//!   group (or in compact mode), `<DockTabBar>` renders the live tab strip
//!   externally and `DockArea` hides that group's redundant inline tab bar. As
//!   soon as the target splits into 2+ groups, `<DockTabBar>` collapses cleanly
//!   and every pane shows its own inline tab bar until merged back to 1 group.
//! - Under `whenSplit: "keepPrimary"`, `<DockTabBar>` continues hosting the
//!   primary (first) group while additional split panes show inline tab bars.

use std::{
    cell::RefCell,
    collections::HashMap,
    rc::Rc,
    sync::atomic::{AtomicU64, Ordering},
};

use nsh_core::{
    element::{PropEnum, Style},
    prelude::*,
};

use super::{
    area::Group,
    coordinator::{self, SurfaceId},
    dock_area::{AreaCx, DockTab, GroupRefs},
    floating::FloatingSurfaceContext,
    layout::{NodeId, PanelId},
    tab_group::{prefix, shown_of, tab_strip, tab_value, tab_with_options, toolbar},
};

/// Default `dockId` shared by `<DockScope>`, `<DockArea>`, and `<DockTabBar>`
/// when none is specified.
pub(crate) const DEFAULT_DOCK_ID: &str = "default";

static NEXT_BAR_REG_ID: AtomicU64 = AtomicU64::new(1);

/// How [`DockTabBar`] behaves when its target region splits into 2 or more tab
/// groups.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PropEnum)]
pub enum DockTabBarSplitBehavior {
    /// Collapse `<DockTabBar>` when 2+ groups exist and show inline tab bars on
    /// every pane (default).
    #[default]
    Inline,
    /// Keep hosting the primary (first) group in `<DockTabBar>` while other
    /// split panes show their own inline tab bars.
    KeepPrimary,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ExternalBarReg {
    pub(crate) id: u64,
    pub(crate) window: Option<SharedString>,
    pub(crate) when_split: DockTabBarSplitBehavior,
}

/// Shared reactive registry entry for one `dockId`.
#[derive(Clone, Copy, PartialEq)]
pub(crate) struct DockSlotEntry {
    pub(crate) area: Signal<Option<AreaCx>>,
    pub(crate) bars: Signal<Vec<ExternalBarReg>>,
}

impl DockSlotEntry {
    fn new() -> Self {
        Self {
            area: signal(None),
            bars: signal(Vec::new()),
        }
    }
}

/// Map of `dockId -> DockSlotEntry` shared inside a [`DockScope`].
#[derive(Clone)]
pub(crate) struct DockSlotRegistry {
    /// Reactive owner of the [`DockScope`] that created this registry, so
    /// lazily created [`DockSlotEntry`] signals outlive inner `computed` /
    /// `effect` re-runs in descendant `<DockTabBar>` and `<DockArea>` views.
    owner: Owner,
    entries: Rc<RefCell<HashMap<SharedString, DockSlotEntry>>>,
    /// Bumped whenever a new `dockId` entry is inserted, so tracked lookups
    /// re-run when a `<DockArea>` with another `dockId` registers later.
    version: Signal<u64>,
}

impl DockSlotRegistry {
    pub(crate) fn new() -> Self {
        let owner = Owner::current();
        let version = owner.run(|| signal(0u64));
        Self {
            owner,
            entries: Rc::default(),
            version,
        }
    }

    pub(crate) fn get(&self, dock_id: &SharedString) -> Option<DockSlotEntry> {
        self.entries.borrow().get(dock_id).copied()
    }

    pub(crate) fn get_tracked(&self, dock_id: &SharedString) -> Option<DockSlotEntry> {
        let _ = self.version.try_get();
        self.entries.borrow().get(dock_id).copied()
    }

    pub(crate) fn entry(&self, dock_id: &SharedString) -> DockSlotEntry {
        {
            let map = self.entries.borrow();
            if let Some(&existing) = map.get(dock_id) {
                return existing;
            }
        }
        let created = self.owner.run(DockSlotEntry::new);
        self.entries.borrow_mut().insert(dock_id.clone(), created);
        if let Some(v) = untracked(|| self.version.try_get()) {
            self.version.try_set(v.wrapping_add(1));
        }
        created
    }

    /// Finds the registered `(DockSlotEntry, AreaCx)` whose `DockArea` owns
    /// floating window `win_id` (tracked).
    pub(crate) fn find_floating_owner(&self, win_id: &str) -> Option<(DockSlotEntry, AreaCx)> {
        let _ = self.version.try_get();
        let entries: Vec<DockSlotEntry> = self.entries.borrow().values().copied().collect();
        for entry in entries {
            let Some(area) = entry.area.try_get().flatten() else {
                continue;
            };
            if area_owns_floating(area, win_id) {
                return Some((entry, area));
            }
        }
        None
    }
}

fn area_owns_floating(area: AreaCx, win_id: &str) -> bool {
    area.area
        .try_get()
        .is_some_and(|a| a.floating(win_id).is_some())
}

/// Context provided by [`DockScope`] to descendant `<DockTabBar>` and
/// `<DockArea>` elements.
#[derive(Clone)]
pub(crate) struct DockScopeContext {
    pub(crate) default_id: Signal<SharedString>,
    pub(crate) registry: DockSlotRegistry,
}

fn resolve_dock_id(
    explicit: Option<SharedString>,
    scope: Option<&DockScopeContext>,
) -> SharedString {
    if let Some(id) = explicit
        && !id.is_empty()
    {
        return id;
    }
    if let Some(scope) = scope
        && let Some(id) = scope.default_id.try_get()
    {
        return id;
    }
    SharedString::new_static(DEFAULT_DOCK_ID)
}

/// Returns the enclosing [`DockScope`]'s default `dockId` signal, if any.
pub(crate) fn current_scope_default_id() -> Option<Signal<SharedString>> {
    use_context::<DockScopeContext>().map(|scope| scope.default_id)
}

/// Registers `area` in the enclosing [`DockScope`]'s registry (if any) under
/// its `dockId` (or the scope's default id), returning the [`DockSlotEntry`]
/// so `DockArea` can reactively check which groups are hosted externally.
pub(crate) fn register_area_in_scope(area: AreaCx) -> Option<Signal<Option<DockSlotEntry>>> {
    let scope = use_context::<DockScopeContext>()?;
    let active_entry = signal(None::<DockSlotEntry>);
    let registered_key: Rc<RefCell<Option<SharedString>>> = Rc::default();

    let scope_effect = scope.clone();
    let key_effect = registered_key.clone();
    effect(move || {
        let dock_id = resolve_dock_id(area.props.dock_id.get(), Some(&scope_effect));
        let prev = key_effect.borrow_mut().replace(dock_id.clone());
        untracked(|| {
            if let Some(old_key) = prev
                && old_key != dock_id
            {
                let old_entry = scope_effect.registry.entry(&old_key);
                if untracked(|| old_entry.area.try_get())
                    .flatten()
                    .is_some_and(|a| a.id == area.id)
                {
                    old_entry.area.try_set(None);
                }
            }
            let entry = scope_effect.registry.entry(&dock_id);
            entry.area.try_set(Some(area));
            active_entry.try_set(Some(entry));
        });
    });

    cleanup(move || {
        if let Some(key) = registered_key.borrow_mut().take()
            && let Some(entry) = scope.registry.get(&key)
            && untracked(|| entry.area.try_get())
                .flatten()
                .is_some_and(|a| a.id == area.id)
        {
            entry.area.try_set(None);
        }
    });

    Some(active_entry)
}

/// Returns whether tab group `node` of `area` is currently hosted by an
/// external [`DockTabBar`] (tracked).
pub(crate) fn is_group_hosted_externally(a: AreaCx, node: NodeId) -> bool {
    let group = a.area.with(|area| area.group(node));
    let Some(group) = group else {
        return false;
    };
    let target_window = group.floating.as_deref();
    if target_window.is_none() && group.placement != super::state::DockPlacement::Center {
        return false;
    }

    let bars = external_bars_for(a);
    let matching_behavior = bars
        .iter()
        .find(|b| b.window.as_deref() == target_window)
        .map(|b| b.when_split);
    let Some(behavior) = matching_behavior else {
        return false;
    };

    let groups: Vec<Group> = a.area.with(|area| match target_window {
        Some(win_id) => area.floating_groups(win_id),
        None => area.center_groups(),
    });
    match (behavior, groups.as_slice()) {
        (_, []) => false,
        (_, [only]) => only.node == node,
        (DockTabBarSplitBehavior::Inline, _) => false,
        (DockTabBarSplitBehavior::KeepPrimary, [first, ..]) => first.node == node,
    }
}

/// Returns whether the compact center tab strip of `area` is currently hosted
/// by an external [`DockTabBar`] (tracked).
pub(crate) fn is_compact_hosted_externally(a: AreaCx) -> bool {
    let bars = external_bars_for(a);
    bars.iter().any(|b| b.window.is_none())
}

fn external_bars_for(a: AreaCx) -> Vec<ExternalBarReg> {
    let mut out = a.floating_bars.try_get().unwrap_or_default();
    if let Some(entry_sig) = a.scope_entry
        && let Some(Some(entry)) = entry_sig.try_get()
        && let Some(bars) = entry.bars.try_get()
    {
        out.extend(bars);
    }
    out
}

// --- <DockScope> ------------------------------------------------------------

/// The props of [`DockScope`].
#[derive(Debug, Clone, PartialEq, Props)]
pub struct DockScopeProps {
    /// Default dock identifier linking descendant `<DockTabBar>` and
    /// `<DockArea>` elements (default `"default"`).
    pub dock_id: Prop<Option<SharedString>>,
    /// Descendant elements (typically `<TitleBar>` containing `<DockTabBar>`
    /// and `<DockArea>`).
    pub children: Prop<Children>,
}

/// Connects an external [`DockTabBar`] (for example inside a custom OS
/// `<TitleBar>`) to a [`DockArea`](super::DockArea) within the same subtree.
#[component]
pub fn DockScope(props: DockScopeProps, _cx: Scope<NoEvent>) -> impl IntoElement {
    let initial = untracked(|| {
        props
            .dock_id
            .get()
            .filter(|id| !id.is_empty())
            .unwrap_or_else(|| SharedString::new_static(DEFAULT_DOCK_ID))
    });
    let default_id = signal(initial);
    effect(move || {
        let next = props
            .dock_id
            .get()
            .filter(|id| !id.is_empty())
            .unwrap_or_else(|| SharedString::new_static(DEFAULT_DOCK_ID));
        if default_id.get_untracked() != next {
            default_id.set(next);
        }
    });
    // Inherit parent scope registry when nested so cross-id lookups still work,
    // or create a fresh registry owned by this `<DockScope>`.
    let registry = use_context::<DockScopeContext>()
        .map(|parent| parent.registry)
        .unwrap_or_else(DockSlotRegistry::new);
    provide_context(DockScopeContext {
        default_id,
        registry,
    });
    view()
        .flex_1()
        .flex_col()
        .min_w(px(0.0))
        .min_h(px(0.0))
        .child(props.children)
}

// --- <DockTabBar> -----------------------------------------------------------

/// The props of [`DockTabBar`].
#[derive(Debug, Clone, Copy, PartialEq, Props)]
pub struct DockTabBarProps {
    /// Matches enclosing `<DockScope dockId>` or `<DockArea dockId>`
    /// (default `"default"`).
    pub dock_id: Prop<Option<SharedString>>,
    /// When placed inside `renderFloatingHeader(win)`, targets that floating
    /// window's id.
    pub window: Prop<Option<SharedString>>,
    /// Behavior when the target region splits into 2+ tab groups: `"inline"`
    /// (default) collapses `<DockTabBar>` and shows inline tab bars on each
    /// pane; `"keepPrimary"` keeps hosting the primary group.
    #[prop(default)]
    pub when_split: Prop<DockTabBarSplitBehavior>,
    /// Additional classes applied to each projected tab (merged with
    /// `DockArea`'s `tabClass`).
    pub tab_class: Prop<Option<SharedString>>,
    /// Additional inline style applied to each projected tab (merged with
    /// `DockArea`'s `tabStyle`).
    #[prop(default)]
    pub tab_style: Prop<Style>,
}

#[derive(Clone, Copy, PartialEq)]
enum HostedMode {
    None,
    Compact,
    Group(NodeId),
}

#[derive(Clone, Copy, PartialEq)]
enum ResolvedTarget {
    /// Bound directly to an `AreaCx` (via `FloatingSurfaceContext` or the
    /// coordinator fallback when rendered outside `<DockScope>`): register in
    /// `area.floating_bars`.
    FloatingArea(AreaCx),
    /// Bound via a `<DockScope>` registry entry: register in `entry.bars` and
    /// host from `area`.
    ScopeEntry(DockSlotEntry, Option<AreaCx>),
}

/// Projects a [`DockArea`](super::DockArea)'s primary tab strip (or a floating
/// window's tab strip) into an external container such as a custom OS
/// `<TitleBar>` or `renderFloatingHeader`.
#[component]
pub fn DockTabBar(props: DockTabBarProps, _cx: Scope<NoEvent>) -> impl IntoElement {
    let scope = use_context::<DockScopeContext>();
    let floating_ctx = use_context::<FloatingSurfaceContext>();
    let reg_id = NEXT_BAR_REG_ID.fetch_add(1, Ordering::Relaxed);

    let target_window = computed({
        let floating_ctx = floating_ctx.clone();
        move || -> Option<SharedString> {
            if let Some(w) = props.window.get()
                && !w.is_empty()
            {
                return Some(w);
            }
            floating_ctx.as_ref().map(|ctx| ctx.window_id.clone())
        }
    });

    // Resolve the target `AreaCx` (and its scope entry, if any). When `window`
    // is set — e.g. `<DockTabBar window={win.id} />` rendered inside a JS
    // `renderFloatingHeader` outside Rust's `FloatingSurfaceContext` — fall
    // back to scanning `DockScopeContext.registry` (and then the engine-scoped
    // coordinator) for whichever `DockArea` owns floating window `win.id`.
    let resolved_target = computed({
        let scope = scope.clone();
        let floating_ctx = floating_ctx.clone();
        move || -> Option<ResolvedTarget> {
            let win_prop = props.window.get().filter(|w| !w.is_empty());
            if let Some(ctx) = &floating_ctx
                && (win_prop.is_none() || win_prop.as_deref() == Some(ctx.window_id.as_str()))
            {
                return Some(ResolvedTarget::FloatingArea(ctx.area));
            }

            let win = target_window.get();
            if let Some(win_id) = win {
                if let Some(scope) = scope.as_ref() {
                    let dock_id = resolve_dock_id(props.dock_id.get(), Some(scope));
                    if let Some(entry) = scope.registry.get_tracked(&dock_id)
                        && let Some(area) = entry.area.try_get().flatten()
                        && area_owns_floating(area, win_id.as_str())
                    {
                        return Some(ResolvedTarget::ScopeEntry(entry, Some(area)));
                    }
                    if let Some((entry, area)) = scope.registry.find_floating_owner(win_id.as_str())
                    {
                        return Some(ResolvedTarget::ScopeEntry(entry, Some(area)));
                    }
                }
                if let Some(area) = coordinator::find_area_for_floating(win_id.as_str()) {
                    return Some(ResolvedTarget::FloatingArea(area));
                }
                return None;
            }

            let scope = scope.as_ref()?;
            let dock_id = resolve_dock_id(props.dock_id.get(), Some(scope));
            let entry = scope.registry.get_tracked(&dock_id)?;
            Some(ResolvedTarget::ScopeEntry(
                entry,
                entry.area.try_get().flatten(),
            ))
        }
    });

    let target_area = computed(move || match resolved_target.get()? {
        ResolvedTarget::FloatingArea(area) => Some(area),
        ResolvedTarget::ScopeEntry(_, area) => area,
    });

    // Register bar on the resolved `DockSlotEntry` or `AreaCx.floating_bars` so
    // `DockArea` hides the redundant inline tab bar while hosted here.
    {
        let scope_reg = scope.clone();
        let last_entry: Rc<RefCell<Option<DockSlotEntry>>> = Rc::default();
        let last_area: Rc<RefCell<Option<AreaCx>>> = Rc::default();

        let last_entry_eff = last_entry.clone();
        let last_area_eff = last_area.clone();
        effect(move || {
            let when_split = props.when_split.get();
            let window = target_window.get();
            let dock_id_prop = props.dock_id.get();
            let target = resolved_target.get();
            let fallback_dock_id = if target.is_none() && window.is_none() {
                scope_reg
                    .as_ref()
                    .map(|scope| resolve_dock_id(dock_id_prop.clone(), Some(scope)))
            } else {
                None
            };
            let reg = ExternalBarReg {
                id: reg_id,
                window,
                when_split,
            };

            untracked(|| match target {
                Some(ResolvedTarget::FloatingArea(area)) => {
                    if let Some(old_entry) = last_entry_eff.borrow_mut().take()
                        && let Some(mut bars) = old_entry.bars.try_get()
                    {
                        bars.retain(|b| b.id != reg_id);
                        old_entry.bars.try_set(bars);
                    }
                    if let Some(old_a) = last_area_eff.borrow_mut().replace(area)
                        && old_a.id != area.id
                        && let Some(mut bars) = old_a.floating_bars.try_get()
                    {
                        bars.retain(|b| b.id != reg_id);
                        old_a.floating_bars.try_set(bars);
                    }
                    if let Some(mut bars) = area.floating_bars.try_get() {
                        bars.retain(|b| b.id != reg_id);
                        bars.push(reg);
                        area.floating_bars.try_set(bars);
                    }
                }
                Some(ResolvedTarget::ScopeEntry(entry, _)) => {
                    if let Some(old_a) = last_area_eff.borrow_mut().take()
                        && let Some(mut bars) = old_a.floating_bars.try_get()
                    {
                        bars.retain(|b| b.id != reg_id);
                        old_a.floating_bars.try_set(bars);
                    }
                    if let Some(old_entry) = last_entry_eff.borrow_mut().replace(entry)
                        && old_entry != entry
                        && let Some(mut bars) = old_entry.bars.try_get()
                    {
                        bars.retain(|b| b.id != reg_id);
                        old_entry.bars.try_set(bars);
                    }
                    if let Some(mut bars) = entry.bars.try_get() {
                        bars.retain(|b| b.id != reg_id);
                        bars.push(reg);
                        entry.bars.try_set(bars);
                    }
                }
                None => {
                    if let Some(old_a) = last_area_eff.borrow_mut().take()
                        && let Some(mut bars) = old_a.floating_bars.try_get()
                    {
                        bars.retain(|b| b.id != reg_id);
                        old_a.floating_bars.try_set(bars);
                    }
                    if let (Some(scope), Some(dock_id)) = (&scope_reg, fallback_dock_id) {
                        let entry = scope.registry.entry(&dock_id);
                        if let Some(old_entry) = last_entry_eff.borrow_mut().replace(entry)
                            && old_entry != entry
                            && let Some(mut bars) = old_entry.bars.try_get()
                        {
                            bars.retain(|b| b.id != reg_id);
                            old_entry.bars.try_set(bars);
                        }
                        if let Some(mut bars) = entry.bars.try_get() {
                            bars.retain(|b| b.id != reg_id);
                            bars.push(reg);
                            entry.bars.try_set(bars);
                        }
                    } else if let Some(old_entry) = last_entry_eff.borrow_mut().take()
                        && let Some(mut bars) = old_entry.bars.try_get()
                    {
                        bars.retain(|b| b.id != reg_id);
                        old_entry.bars.try_set(bars);
                    }
                }
            });
        });

        cleanup(move || {
            if let Some(entry) = last_entry.borrow_mut().take()
                && let Some(mut bars) = untracked(|| entry.bars.try_get())
            {
                bars.retain(|b| b.id != reg_id);
                entry.bars.try_set(bars);
            }
            if let Some(area) = last_area.borrow_mut().take()
                && let Some(mut bars) = untracked(|| area.floating_bars.try_get())
            {
                bars.retain(|b| b.id != reg_id);
                area.floating_bars.try_set(bars);
            }
        });
    }

    let hosted = computed(move || -> Option<(AreaCx, HostedMode, SurfaceId)> {
        let a = target_area.get()?;
        let win = target_window.get();
        let when_split = props.when_split.get();
        let surface = match &win {
            Some(id) => SurfaceId::Floating(a.id, id.clone()),
            None => SurfaceId::Main(a.id),
        };
        if win.is_none() && a.compact.get() {
            return Some((a, HostedMode::Compact, surface));
        }
        let groups = a.area.with(|area| match &win {
            Some(win_id) => area.floating_groups(win_id.as_str()),
            None => area.center_groups(),
        });
        let mode = match (when_split, groups.as_slice()) {
            (_, []) => HostedMode::None,
            (_, [only]) => HostedMode::Group(only.node),
            (DockTabBarSplitBehavior::Inline, _) => HostedMode::None,
            (DockTabBarSplitBehavior::KeepPrimary, [first, ..]) => HostedMode::Group(first.node),
        };
        Some((a, mode, surface))
    });

    view()
        .flex_row()
        .items_stretch()
        .self_stretch()
        .h_full()
        .min_w(px(0.0))
        .style_when(
            move || matches!(hosted.get(), None | Some((_, HostedMode::None, _))),
            |s| s.hidden(),
        )
        .child(dynamic(move || {
            let (a, mode, surface) = hosted.get()?;
            match mode {
                HostedMode::None => None,
                HostedMode::Group(node) => Some(projected_group_bar(
                    a,
                    node,
                    surface,
                    props.tab_class,
                    props.tab_style,
                )),
                HostedMode::Compact => Some(projected_compact_bar(
                    a,
                    surface,
                    props.tab_class,
                    props.tab_style,
                )),
            }
        }))
}

fn projected_group_bar(
    a: AreaCx,
    node: NodeId,
    surface: SurfaceId,
    extra_tab_class: Prop<Option<SharedString>>,
    extra_tab_style: Prop<Style>,
) -> AnyElement {
    let group = computed(move || a.area.with(|area| area.group(node)));
    let tabs = computed(move || {
        group.with(|g| {
            g.as_ref()
                .map(|g| {
                    g.panels
                        .iter()
                        .filter(|p| a.visible(p))
                        .cloned()
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default()
        })
    });

    let bar_ref = element_ref();
    let tab_refs: Rc<RefCell<Vec<(PanelId, ElementRef)>>> = Rc::default();
    a.register(GroupRefs {
        surface: surface.clone(),
        group: Some(node),
        bar: Some(bar_ref),
        content: None,
        tabs: tab_refs.clone(),
    });

    let content_ref = a.content_ref_of(node);
    let strip = signal(None::<Points>);

    view()
        .role(AccessibilityRole::Tablist)
        .flex_row()
        .items_stretch()
        .self_stretch()
        .h_full()
        .min_w(px(0.0))
        .element_ref(&bar_ref)
        .child(prefix(a, group))
        .child(tab_strip(
            strip,
            each(
                move || tabs.get(),
                |panel: &PanelId| panel.clone(),
                move |panel, _| {
                    let id = panel.get_untracked();
                    let value = {
                        let id = id.clone();
                        computed(move || tab_value(a, &id))
                    };
                    tab_with_options(
                        a,
                        id,
                        Some(node),
                        surface.clone(),
                        value,
                        content_ref,
                        tab_refs.clone(),
                        strip,
                        Some(extra_tab_class),
                        Some(extra_tab_style),
                        true,
                    )
                },
            ),
        ))
        .child(toolbar(a, group))
        .into_element()
}

fn projected_compact_bar(
    a: AreaCx,
    surface: SurfaceId,
    extra_tab_class: Prop<Option<SharedString>>,
    extra_tab_style: Prop<Style>,
) -> AnyElement {
    let groups = computed(move || a.area.with(|area| area.center_groups()));
    let current = computed(move || {
        let pick = a.current.get();
        groups.with(|groups| {
            groups
                .iter()
                .find(|g| Some(g.node) == pick)
                .or(groups.first())
                .cloned()
        })
    });
    let shown = computed(move || current.with(|g| g.as_ref().and_then(|g| shown_of(a, g))));
    let tabs = computed(move || {
        groups.with(|groups| {
            groups
                .iter()
                .flat_map(|g| g.panels.iter().filter(|p| a.visible(p)).cloned())
                .collect::<Vec<_>>()
        })
    });

    let bar_ref = element_ref();
    let tab_refs: Rc<RefCell<Vec<(PanelId, ElementRef)>>> = Rc::default();
    a.register(GroupRefs {
        surface: surface.clone(),
        group: None,
        bar: Some(bar_ref),
        content: None,
        tabs: tab_refs.clone(),
    });

    let content_ref = a.compact_content_ref;
    let strip = signal(None::<Points>);

    view()
        .role(AccessibilityRole::Tablist)
        .flex_row()
        .items_stretch()
        .self_stretch()
        .h_full()
        .min_w(px(0.0))
        .element_ref(&bar_ref)
        .child(prefix(a, current))
        .child(tab_strip(
            strip,
            each(
                move || tabs.get(),
                |panel: &PanelId| panel.clone(),
                move |panel, index| {
                    let id = panel.get_untracked();
                    let value = {
                        let id = id.clone();
                        computed(move || {
                            tab_value(a, &id).map(|tab| DockTab {
                                index: index.get(),
                                active: shown.with(|s| s.as_ref() == Some(&id)),
                                ..tab
                            })
                        })
                    };
                    tab_with_options(
                        a,
                        id,
                        None,
                        surface.clone(),
                        value,
                        Some(content_ref),
                        tab_refs.clone(),
                        strip,
                        Some(extra_tab_class),
                        Some(extra_tab_style),
                        true,
                    )
                },
            ),
        ))
        .child(toolbar(a, current))
        .into_element()
}

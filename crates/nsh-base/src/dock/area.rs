//! A whole dock area as one value: the center's tree and each dock's tree
//! and state, and the edits a `DockArea` makes to them, across trees.
//!
//! [`PaneTree`]'s edits work within one tree; an area holds up to four
//! (the center and a dock per edge), and a panel dragged from a dock into
//! the center leaves one tree for another. [`Area`] is where that happens,
//! as `gpui-base`'s `DockArea` does it: a move across trees is a detach
//! from the source and an insert into the destination, and a panel never
//! leaves the area on the way (it is not told it was removed). Every edit
//! returns whether it changed anything; the component reports the new
//! layout when it did. Like the trees, it is plain data, tested without an
//! engine.
//!
//! The rules a tab group's chrome follows are here too ([`Area::rules`]):
//! a group of the center with nothing beside it and one visible panel
//! cannot give that panel away (dragging or closing it would empty the
//! center), and a locked or zoomed area rearranges nothing. A dock's last
//! panel can leave, as in Visual Studio or Rider.
//!
//! # An emptied dock closes
//!
//! A dock whose last panel leaves (dragged out, closed, removed) stays in
//! the area as a closed, empty dock: its [`Dock`] keeps its size (and
//! `collapsible`), the layout reports it (`open: false`, an empty layout),
//! and a panel docked there again ([`Area::dock_panel`], an edge drop, or
//! [`Area::add_panel`]) reopens it at that size. Keeping it, rather than
//! dropping the dock, is what the model already holds: a dock is its
//! state paired with its tree, the layout and the persisted format carry an
//! empty one, and its size needs no other place to wait in. It closes
//! whether it is collapsible or not: `collapsible` is about dragging its
//! edge, and an empty dock has nothing to show.

use std::collections::{HashMap, HashSet};

use nsh_core::{
    desktop::WindowMode,
    element::{Placement, SharedString},
    geometry::{Axis, Bounds, Points},
};

use super::{
    dock_placement::Dock,
    layout::{DockLayout, InsertTarget, NodeId, PaneNode, PaneRef, PaneTree, PanelId, RootKind},
    state::{DockAnchor, DockPlacement},
    value::DockAreaLayout,
};

/// One dock of an [`Area`]: where it is, its layout and its state.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct DockPane {
    pub(crate) placement: DockPlacement,
    pub(crate) tree: PaneTree,
    pub(crate) dock: Dock,
}

/// One detached floating window of an [`Area`]: a full `PaneTree` (`RootKind::Any`)
/// plus its bounds, display, mode, z-order preference and remembered dock anchor.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct FloatingPane {
    pub(crate) id: SharedString,
    pub(crate) tree: PaneTree,
    pub(crate) bounds: Option<Bounds<Points>>,
    pub(crate) display: Option<SharedString>,
    pub(crate) display_bounds: Option<Bounds<Points>>,
    pub(crate) mode: WindowMode,
    pub(crate) always_on_top: bool,
    pub(crate) last_docked: Option<DockAnchor>,
}

/// Which region of an [`Area`] owns a tree, node or panel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum AreaRegion {
    Docked(DockPlacement),
    Floating(SharedString),
}

/// Where `dock_window` / `dock_panel_back` should dock panels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum AreaDockTarget {
    Insert(InsertTarget),
    Placement(DockPlacement),
}

/// A dock area's layout as the component holds it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Area {
    pub(crate) center: PaneTree,
    /// The docks it has, in [`DockPlacement::DOCKS`]' order.
    pub(crate) docks: Vec<DockPane>,
    /// Detached floating windows, each holding a full `PaneTree` (`RootKind::Any`).
    pub(crate) floating: Vec<FloatingPane>,
}

impl Default for Area {
    fn default() -> Self {
        Self {
            center: PaneTree::new(RootKind::Split),
            docks: Vec::new(),
            floating: Vec::new(),
        }
    }
}

/// What a tab group's chrome may do, from its place in the area.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct GroupRules {
    /// Nothing sits beside it in its tree.
    pub(crate) alone: bool,
    /// Its tabs can be dragged out (`gpui-base`'s `TabGroup::draggable`):
    /// not locked, and not the last visible panel of a group alone in the
    /// center (unless floating is allowed for the drag). A dock's or
    /// floating window's last panel may always leave.
    pub(crate) draggable: bool,
    /// Its tabs can be closed: not locked, and not the last visible panel
    /// of a group alone in the center.
    pub(crate) closable: bool,
    /// Panels can be dropped on it.
    pub(crate) droppable: bool,
}

/// A tab group of an area, as the views show it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Group {
    pub(crate) node: NodeId,
    pub(crate) placement: DockPlacement,
    /// The floating window id if this group lives inside a floating window.
    pub(crate) floating: Option<SharedString>,
    pub(crate) panels: Vec<PanelId>,
    pub(crate) active_ix: usize,
    pub(crate) alone: bool,
}

impl Group {
    /// The displayed panel.
    pub(crate) fn active(&self) -> Option<&PanelId> {
        self.panels.get(self.active_ix)
    }
}

impl Area {
    /// The area `layout` describes, ids assigned and every tree normalized.
    #[cfg(test)]
    pub(crate) fn from_layout(layout: &DockAreaLayout) -> Self {
        Self::from_layout_with_dock_min(layout, |_| super::PANEL_MIN_SIZE)
    }

    pub(crate) fn from_layout_with_dock_min(
        layout: &DockAreaLayout,
        dock_min: impl Fn(DockPlacement) -> Points,
    ) -> Self {
        let (center, docks, floating) = layout.to_area_trees_with_dock_min(dock_min);
        Self {
            center,
            docks: docks
                .into_iter()
                .map(|(placement, tree, dock)| DockPane {
                    placement,
                    tree,
                    dock,
                })
                .collect(),
            floating,
        }
    }

    /// The layout as JS sees it.
    pub(crate) fn to_layout(&self) -> DockAreaLayout {
        DockAreaLayout::from_area_trees(
            &self.center,
            self.docks
                .iter()
                .map(|pane| (pane.placement, &pane.tree, &pane.dock)),
            &self.floating,
        )
    }

    pub(crate) fn dock(&self, placement: DockPlacement) -> Option<&DockPane> {
        self.docks.iter().find(|pane| pane.placement == placement)
    }

    fn dock_mut(&mut self, placement: DockPlacement) -> Option<&mut DockPane> {
        self.docks
            .iter_mut()
            .find(|pane| pane.placement == placement)
    }

    pub(crate) fn floating(&self, id: &str) -> Option<&FloatingPane> {
        self.floating.iter().find(|win| win.id.as_str() == id)
    }

    fn floating_mut(&mut self, id: &str) -> Option<&mut FloatingPane> {
        self.floating.iter_mut().find(|win| win.id.as_str() == id)
    }

    pub(crate) fn tree(&self, placement: DockPlacement) -> Option<&PaneTree> {
        match placement {
            DockPlacement::Center => Some(&self.center),
            _ => self.dock(placement).map(|pane| &pane.tree),
        }
    }

    fn tree_in_region_mut(&mut self, region: &AreaRegion) -> Option<&mut PaneTree> {
        match region {
            AreaRegion::Docked(DockPlacement::Center) => Some(&mut self.center),
            AreaRegion::Docked(placement) => self.dock_mut(*placement).map(|pane| &mut pane.tree),
            AreaRegion::Floating(id) => self.floating_mut(id.as_str()).map(|win| &mut win.tree),
        }
    }

    /// Every docked tree, the center first.
    fn docked_trees(&self) -> impl Iterator<Item = (DockPlacement, &PaneTree)> {
        std::iter::once((DockPlacement::Center, &self.center))
            .chain(self.docks.iter().map(|pane| (pane.placement, &pane.tree)))
    }

    /// Every tree across the whole area: center, edge docks, and floating windows.
    fn all_trees(&self) -> impl Iterator<Item = (AreaRegion, &PaneTree)> {
        self.docked_trees()
            .map(|(placement, tree)| (AreaRegion::Docked(placement), tree))
            .chain(
                self.floating
                    .iter()
                    .map(|win| (AreaRegion::Floating(win.id.clone()), &win.tree)),
            )
    }

    /// The region (docked or floating) holding container `node`.
    pub(crate) fn region_of_node(&self, node: NodeId) -> Option<AreaRegion> {
        self.all_trees()
            .find(|(_, tree)| tree.find_node(node).is_some())
            .map(|(region, _)| region)
    }

    /// The region (docked or floating) holding `panel`.
    pub(crate) fn region_of_panel(&self, panel: &str) -> Option<AreaRegion> {
        self.all_trees()
            .find(|(_, tree)| tree.contains_panel(panel))
            .map(|(region, _)| region)
    }

    /// The docked region holding container `node` (`None` if floating or absent).
    pub(crate) fn placement_of_node(&self, node: NodeId) -> Option<DockPlacement> {
        match self.region_of_node(node)? {
            AreaRegion::Docked(placement) => Some(placement),
            AreaRegion::Floating(_) => None,
        }
    }

    /// The docked region holding `panel` (`None` if floating or absent).
    #[allow(dead_code)]
    pub(crate) fn placement_of_panel(&self, panel: &str) -> Option<DockPlacement> {
        match self.region_of_panel(panel)? {
            AreaRegion::Docked(placement) => Some(placement),
            AreaRegion::Floating(_) => None,
        }
    }

    /// The floating window holding `panel`, if any.
    #[allow(dead_code)]
    pub(crate) fn floating_of_panel(&self, panel: &str) -> Option<&FloatingPane> {
        self.floating
            .iter()
            .find(|win| win.tree.contains_panel(panel))
    }

    /// Every panel, in tree order (center, docks, then floating windows).
    pub(crate) fn panels(&self) -> Vec<PanelId> {
        self.all_trees()
            .flat_map(|(_, tree)| tree.panels())
            .collect()
    }

    /// The tab group holding `panel`.
    pub(crate) fn group_of_panel(&self, panel: &str) -> Option<NodeId> {
        self.all_trees()
            .find_map(|(_, tree)| tree.find_panel_node(panel))
    }

    /// Every tab group, in tree order (center, docks, then floating windows).
    pub(crate) fn groups(&self) -> Vec<Group> {
        let mut out = Vec::new();
        for (placement, tree) in self.docked_trees() {
            collect_groups(tree.root(), placement, None, true, &mut out);
        }
        for win in &self.floating {
            collect_groups(
                win.tree.root(),
                DockPlacement::Center,
                Some(&win.id),
                true,
                &mut out,
            );
        }
        out
    }

    /// Tab groups in the docked center only.
    pub(crate) fn center_groups(&self) -> Vec<Group> {
        let mut out = Vec::new();
        collect_groups(
            self.center.root(),
            DockPlacement::Center,
            None,
            true,
            &mut out,
        );
        out
    }

    /// Tab groups inside floating window `window_id`.
    pub(crate) fn floating_groups(&self, window_id: &str) -> Vec<Group> {
        let Some(win) = self.floating(window_id) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        collect_groups(
            win.tree.root(),
            DockPlacement::Center,
            Some(&win.id),
            true,
            &mut out,
        );
        out
    }

    /// Tab group `node`.
    pub(crate) fn group(&self, node: NodeId) -> Option<Group> {
        self.groups().into_iter().find(|group| group.node == node)
    }

    /// What tab group `node`'s chrome may do: `visible` says which panels
    /// show, `locked` whether the area forbids rearranging.
    #[allow(dead_code)]
    pub(crate) fn rules(
        &self,
        node: NodeId,
        locked: bool,
        visible: impl Fn(&PanelId) -> bool,
    ) -> GroupRules {
        self.rules_with_floating(node, locked, false, visible, |_| false)
    }

    /// What tab group `node`'s chrome may do, taking floating tear-off rules
    /// into account: a lone center panel can still be dragged when `floating`
    /// is enabled and `floatable` allows it (while closing the lone center
    /// panel remains forbidden).
    pub(crate) fn rules_with_floating(
        &self,
        node: NodeId,
        locked: bool,
        floating: bool,
        visible: impl Fn(&PanelId) -> bool,
        floatable: impl Fn(&PanelId) -> bool,
    ) -> GroupRules {
        let Some(group) = self.group(node) else {
            return GroupRules::default();
        };
        let visible_panels: Vec<&PanelId> = group.panels.iter().filter(|p| visible(p)).collect();
        let shown = visible_panels.len();
        let is_lone_center = group.floating.is_none()
            && group.placement == DockPlacement::Center
            && group.alone
            && shown <= 1;
        let can_float_lone = floating && visible_panels.iter().any(|p| floatable(p));
        GroupRules {
            alone: group.alone,
            draggable: !locked && (!is_lone_center || can_float_lone),
            closable: !locked && !is_lone_center,
            droppable: !locked,
        }
    }

    fn next_floating_id(&self) -> SharedString {
        let mut n: usize = 1;
        loop {
            let candidate = SharedString::from(format!("float-{n}"));
            if !self.floating.iter().any(|w| w.id == candidate) {
                return candidate;
            }
            n += 1;
        }
    }

    /// Drops any floating windows that hold no panels.
    fn prune_empty_floating(&mut self) {
        self.floating
            .retain(|win| win.tree.panels().next().is_some());
    }

    /// Adds `panel` to region `placement`, into its first tab group or a
    /// new one when the region has none (a dock is made for it, `size`
    /// across, when the area has none there; an empty dock, one its last
    /// panel left, opens again). A panel the area holds already moves
    /// there instead.
    pub(crate) fn add_panel(
        &mut self,
        panel: PanelId,
        placement: DockPlacement,
        size: Option<Points>,
    ) -> bool {
        let created = placement != DockPlacement::Center && self.dock(placement).is_none();
        let emptied = self
            .dock(placement)
            .is_some_and(|pane| pane.tree.panels().next().is_none());
        if created {
            let mut dock = Dock::default();
            if let Some(size) = size {
                dock.set_size(size);
            }
            let at = DockPlacement::DOCKS
                .iter()
                .position(|p| *p == placement)
                .unwrap_or(0);
            let index = self
                .docks
                .iter()
                .position(|pane| {
                    DockPlacement::DOCKS
                        .iter()
                        .position(|p| *p == pane.placement)
                        .unwrap_or(0)
                        > at
                })
                .unwrap_or(self.docks.len());
            self.docks.insert(
                index,
                DockPane {
                    placement,
                    tree: PaneTree::new(RootKind::Any),
                    dock,
                },
            );
        }
        let Some(tree) = self.tree(placement) else {
            return false;
        };
        let target = match first_tab_group(tree.root()) {
            Some(node) => InsertTarget::Tabs {
                node,
                ix: None,
                activate: true,
            },
            // An empty region has no group to merge into: the panel makes
            // one beside the root, which normalization then folds away.
            None => InsertTarget::Split {
                node: tree.root().id(),
                placement: Placement::Right,
                size: None,
            },
        };
        let changed = self.move_panel(panel, target);
        // A dock made for a panel that landed nowhere goes again.
        if created && !changed {
            self.docks.retain(|pane| pane.placement != placement);
        }
        if emptied
            && changed
            && let Some(pane) = self.dock_mut(placement)
        {
            pane.dock.set_open(true);
        }
        changed
    }

    /// Docks `panel` at edge `placement`, as a drop on that edge of the
    /// area does: into the dock's first tab group (a dock is made when the
    /// area has none there, at its default size), and the dock opens (an
    /// emptied or closed one at the size it kept).
    pub(crate) fn dock_panel(&mut self, panel: PanelId, placement: DockPlacement) -> bool {
        if placement == DockPlacement::Center {
            return false;
        }
        let changed = self.add_panel(panel, placement, None);
        if changed && let Some(pane) = self.dock_mut(placement) {
            pane.dock.set_open(true);
        }
        changed
    }

    /// Removes `panel` wherever it is (a dock it empties closes; a floating
    /// window it empties is removed automatically).
    pub(crate) fn remove_panel(&mut self, panel: &str) -> bool {
        let Some(region) = self.region_of_panel(panel) else {
            return false;
        };
        let removed = self
            .tree_in_region_mut(&region)
            .is_some_and(|tree| tree.remove_panel(panel).changed());
        if removed {
            match region {
                AreaRegion::Docked(placement) => self.close_if_emptied(placement),
                AreaRegion::Floating(_) => self.prune_empty_floating(),
            }
        }
        removed
    }

    /// Closes the dock at `placement` when it holds no panel any more: an
    /// emptied dock stays, closed, keeping its size for when a panel comes
    /// back.
    fn close_if_emptied(&mut self, placement: DockPlacement) {
        if let Some(pane) = self.dock_mut(placement)
            && pane.tree.panels().next().is_none()
        {
            pane.dock.set_open(false);
        }
    }

    /// Moves `panel` to `target`, in its tree or another (a panel the area
    /// does not hold yet is added there). Across trees it is a detach and
    /// an insert, and both count: an insert the target cannot take leaves
    /// the panel where it was rather than nowhere. A dock the move empties
    /// closes; a floating window the move empties is removed.
    pub(crate) fn move_panel(&mut self, panel: PanelId, target: InsertTarget) -> bool {
        let Some(destination) = self.region_of_node(target_node(&target)) else {
            return false;
        };
        match self.region_of_panel(panel.as_str()) {
            Some(source) if source == destination => self
                .tree_in_region_mut(&destination)
                .is_some_and(|tree| tree.move_panel(panel, target).changed()),
            source => {
                let before = self.clone();
                let detached = source
                    .as_ref()
                    .and_then(|source| self.tree_in_region_mut(source))
                    .is_some_and(|tree| tree.remove_panel(panel.as_str()).changed());
                let inserted = self
                    .tree_in_region_mut(&destination)
                    .is_some_and(|tree| tree.insert_panel(panel, target).changed());
                if detached && !inserted {
                    *self = before;
                    return false;
                }
                if detached && let Some(source) = source {
                    match source {
                        AreaRegion::Docked(placement) => self.close_if_emptied(placement),
                        AreaRegion::Floating(_) => self.prune_empty_floating(),
                    }
                }
                detached || inserted
            }
        }
    }

    /// Detaches `panel` into a new floating window, remembering its previous
    /// docked location in `last_docked`. Returns the new floating window's id,
    /// or `None` if the panel does not exist or is already the sole panel of a
    /// floating window.
    pub(crate) fn detach_panel(
        &mut self,
        panel: PanelId,
        bounds: Option<Bounds<Points>>,
        display: Option<SharedString>,
        always_on_top: bool,
    ) -> Option<SharedString> {
        let source = self.region_of_panel(panel.as_str())?;
        let last_docked = match &source {
            AreaRegion::Docked(placement) => {
                let group = self
                    .group_of_panel(panel.as_str())
                    .and_then(|node| self.group(node));
                let index = group
                    .as_ref()
                    .and_then(|g| g.panels.iter().position(|p| p == &panel));
                Some(DockAnchor {
                    placement: *placement,
                    group: group.map(|g| g.node.as_u64()),
                    index,
                })
            }
            AreaRegion::Floating(win_id) => {
                let win = self.floating(win_id.as_str())?;
                if win.tree.panels().count() <= 1 {
                    return None;
                }
                win.last_docked
            }
        };
        let removed = self
            .tree_in_region_mut(&source)
            .is_some_and(|tree| tree.remove_panel(panel.as_str()).changed());
        if !removed {
            return None;
        }
        match source {
            AreaRegion::Docked(placement) => self.close_if_emptied(placement),
            AreaRegion::Floating(_) => self.prune_empty_floating(),
        }
        let id = self.next_floating_id();
        let tree = PaneTree::from_layout(DockLayout::tabs().panel(panel), RootKind::Any);
        self.floating.push(FloatingPane {
            id: id.clone(),
            tree,
            bounds,
            display,
            display_bounds: None,
            mode: WindowMode::Normal,
            always_on_top,
            last_docked,
        });
        Some(id)
    }

    /// Detaches an entire tab group `node` into a new floating window,
    /// preserving its tabs and active tab. Returns the new floating window's
    /// id, or `None` if `node` is not a non-empty tab group or already occupies
    /// a floating window by itself.
    pub(crate) fn detach_group(
        &mut self,
        node: NodeId,
        bounds: Option<Bounds<Points>>,
        display: Option<SharedString>,
        always_on_top: bool,
    ) -> Option<SharedString> {
        let group = self.group(node)?;
        if group.panels.is_empty() {
            return None;
        }
        let source = self.region_of_node(node)?;
        let last_docked = match &source {
            AreaRegion::Docked(placement) => Some(DockAnchor {
                placement: *placement,
                group: Some(node.as_u64()),
                index: Some(0),
            }),
            AreaRegion::Floating(win_id) => {
                let win = self.floating(win_id.as_str())?;
                if win.tree.panels().count() == group.panels.len() {
                    return None;
                }
                win.last_docked
            }
        };
        for panel in &group.panels {
            if let Some(tree) = self.tree_in_region_mut(&source) {
                tree.remove_panel(panel.as_str());
            }
        }
        match source {
            AreaRegion::Docked(placement) => self.close_if_emptied(placement),
            AreaRegion::Floating(_) => self.prune_empty_floating(),
        }
        let mut builder = DockLayout::tabs();
        for panel in &group.panels {
            builder = builder.panel(panel.clone());
        }
        builder = builder.active_index(group.active_ix);
        let id = self.next_floating_id();
        let tree = PaneTree::from_layout(builder, RootKind::Any);
        self.floating.push(FloatingPane {
            id: id.clone(),
            tree,
            bounds,
            display,
            display_bounds: None,
            mode: WindowMode::Normal,
            always_on_top,
            last_docked,
        });
        Some(id)
    }

    /// Docks every panel of floating window `window_id` back into `target`
    /// (or into its remembered `last_docked` anchor when `target` is `None`,
    /// falling back to `DockPlacement::Center`), removing the floating window
    /// without removing any panel from the area.
    pub(crate) fn dock_window(&mut self, window_id: &str, target: Option<AreaDockTarget>) -> bool {
        let Some(win) = self.floating(window_id) else {
            return false;
        };
        let panels: Vec<PanelId> = win.tree.panels().collect();
        if panels.is_empty() {
            self.prune_empty_floating();
            return true;
        }
        let active_panel = self
            .floating_groups(window_id)
            .into_iter()
            .find_map(|g| g.active().cloned());
        let last_docked = win.last_docked;

        let resolved = match target {
            Some(target) => target,
            None => self.resolve_anchor_target(last_docked, Some(window_id)),
        };

        let mut changed = false;
        match resolved {
            AreaDockTarget::Insert(InsertTarget::Tabs { node, ix, activate }) => {
                // Reject docking a floating window into a node inside itself.
                if matches!(
                    self.region_of_node(node),
                    Some(AreaRegion::Floating(ref id)) if id.as_str() == window_id
                ) {
                    return false;
                }
                for (offset, panel) in panels.iter().enumerate() {
                    let slot = ix.map(|base| base + offset);
                    changed |= self.move_panel(
                        panel.clone(),
                        InsertTarget::Tabs {
                            node,
                            ix: slot,
                            activate,
                        },
                    );
                }
                if activate && let Some(active) = active_panel {
                    self.select_panel(active.as_str());
                }
            }
            AreaDockTarget::Insert(InsertTarget::Split {
                node,
                placement,
                size,
            }) => {
                if matches!(
                    self.region_of_node(node),
                    Some(AreaRegion::Floating(ref id)) if id.as_str() == window_id
                ) {
                    return false;
                }
                let first = panels[0].clone();
                if !self.move_panel(
                    first.clone(),
                    InsertTarget::Split {
                        node,
                        placement,
                        size,
                    },
                ) {
                    return false;
                }
                changed = true;
                if let Some(new_group) = self.group_of_panel(first.as_str()) {
                    for panel in panels.iter().skip(1) {
                        self.move_panel(
                            panel.clone(),
                            InsertTarget::Tabs {
                                node: new_group,
                                ix: None,
                                activate: false,
                            },
                        );
                    }
                }
                if let Some(active) = active_panel {
                    self.select_panel(active.as_str());
                }
            }
            AreaDockTarget::Placement(placement) => {
                for panel in &panels {
                    if placement == DockPlacement::Center {
                        changed |= self.add_panel(panel.clone(), DockPlacement::Center, None);
                    } else {
                        changed |= self.dock_panel(panel.clone(), placement);
                    }
                }
                if let Some(active) = active_panel {
                    self.select_panel(active.as_str());
                }
            }
        }
        self.prune_empty_floating();
        changed
    }

    /// Docks a single `panel` back into `target` (or its floating window's
    /// `last_docked` anchor when `target` is `None`).
    pub(crate) fn dock_panel_back(&mut self, panel: &str, target: Option<AreaDockTarget>) -> bool {
        let Some(region) = self.region_of_panel(panel) else {
            return false;
        };
        let (last_docked, source_win) = match &region {
            AreaRegion::Floating(id) => (
                self.floating(id.as_str()).and_then(|w| w.last_docked),
                Some(id.as_str()),
            ),
            AreaRegion::Docked(_) => (None, None),
        };
        let resolved = match target {
            Some(target) => target,
            None => self.resolve_anchor_target(last_docked, source_win),
        };
        let panel_id = PanelId::new(panel.to_owned());
        match resolved {
            AreaDockTarget::Insert(insert) => self.move_panel(panel_id, insert),
            AreaDockTarget::Placement(DockPlacement::Center) => {
                self.add_panel(panel_id, DockPlacement::Center, None)
            }
            AreaDockTarget::Placement(placement) => self.dock_panel(panel_id, placement),
        }
    }

    pub(crate) fn resolve_anchor_target(
        &self,
        anchor: Option<DockAnchor>,
        exclude_window: Option<&str>,
    ) -> AreaDockTarget {
        if let Some(anchor) = anchor {
            if let Some(group_raw) = anchor.group {
                let node = NodeId::from_u64(group_raw);
                let valid = self
                    .group(node)
                    .is_some_and(|g| g.floating.as_deref() != exclude_window);
                if valid {
                    return AreaDockTarget::Insert(InsertTarget::Tabs {
                        node,
                        ix: anchor.index,
                        activate: true,
                    });
                }
            }
            return AreaDockTarget::Placement(anchor.placement);
        }
        AreaDockTarget::Placement(DockPlacement::Center)
    }

    /// Updates a floating window's bounds.
    pub(crate) fn set_floating_bounds(&mut self, window_id: &str, bounds: Bounds<Points>) -> bool {
        let Some(win) = self.floating_mut(window_id) else {
            return false;
        };
        if win.bounds == Some(bounds) {
            return false;
        }
        win.bounds = Some(bounds);
        true
    }

    /// Updates a floating window's mode.
    pub(crate) fn set_floating_mode(&mut self, window_id: &str, mode: WindowMode) -> bool {
        let Some(win) = self.floating_mut(window_id) else {
            return false;
        };
        if win.mode == mode {
            return false;
        }
        win.mode = mode;
        true
    }

    /// Updates a floating window's display id.
    #[allow(dead_code)]
    pub(crate) fn set_floating_display(
        &mut self,
        window_id: &str,
        display: Option<SharedString>,
    ) -> bool {
        let Some(win) = self.floating_mut(window_id) else {
            return false;
        };
        if win.display == display {
            return false;
        }
        win.display = display;
        true
    }

    /// Atomically updates a floating window's normal bounds, mode, display id,
    /// and saved display bounds in one edit so `AreaCx::edit` emits a single
    /// `onLayoutChange` event instead of separate per-field events.
    pub(crate) fn set_floating_window_state(
        &mut self,
        window_id: &str,
        bounds: Bounds<Points>,
        mode: WindowMode,
        display: Option<SharedString>,
        display_bounds: Option<Bounds<Points>>,
    ) -> bool {
        let Some(win) = self.floating_mut(window_id) else {
            return false;
        };
        let next_bounds = Some(bounds);
        if win.bounds == next_bounds
            && win.mode == mode
            && win.display == display
            && win.display_bounds == display_bounds
        {
            return false;
        }
        win.bounds = next_bounds;
        win.mode = mode;
        win.display = display;
        win.display_bounds = display_bounds;
        true
    }

    /// Removes floating window `window_id` and all its panels from the area.
    pub(crate) fn remove_floating_window(&mut self, window_id: &str) -> bool {
        let before = self.floating.len();
        self.floating.retain(|win| win.id.as_str() != window_id);
        self.floating.len() != before
    }

    /// Shows `panel` in the tab group holding it.
    pub(crate) fn select_panel(&mut self, panel: &str) -> bool {
        let Some(node) = self.group_of_panel(panel) else {
            return false;
        };
        let Some(ix) = self
            .group(node)
            .and_then(|group| group.panels.iter().position(|p| p.as_str() == panel))
        else {
            return false;
        };
        self.set_active(node, ix)
    }

    /// Shows tab `ix` of tab group `node`.
    pub(crate) fn set_active(&mut self, node: NodeId, ix: usize) -> bool {
        let Some(region) = self.region_of_node(node) else {
            return false;
        };
        self.tree_in_region_mut(&region)
            .is_some_and(|tree| tree.set_active(node, ix).changed())
    }

    /// Puts `panel` in a new tab group on the `side` of container `node`
    /// (moving it there when the area holds it).
    pub(crate) fn split_at(
        &mut self,
        node: NodeId,
        panel: PanelId,
        side: Placement,
        size: Option<Points>,
    ) -> bool {
        self.move_panel(
            panel,
            InsertTarget::Split {
                node,
                placement: side,
                size,
            },
        )
    }

    /// Sets the slot sizes of split `node`.
    pub(crate) fn set_split_sizes(&mut self, node: NodeId, sizes: Vec<Option<Points>>) -> bool {
        let Some(region) = self.region_of_node(node) else {
            return false;
        };
        self.tree_in_region_mut(&region)
            .is_some_and(|tree| tree.set_sizes(node, sizes).changed())
    }

    /// Opens or closes the dock at `placement`; a dock that is not
    /// collapsible refuses to close.
    pub(crate) fn set_dock_open(&mut self, placement: DockPlacement, open: bool) -> bool {
        let Some(pane) = self.dock_mut(placement) else {
            return false;
        };
        if pane.dock.is_open() == open || (!open && !pane.dock.is_collapsible()) {
            return false;
        }
        pane.dock.set_open(open);
        true
    }

    /// Sets the size of the dock at `placement` across its edge.
    pub(crate) fn set_dock_size(&mut self, placement: DockPlacement, size: Points) -> bool {
        self.set_dock_size_with_min(placement, size, super::PANEL_MIN_SIZE)
    }

    pub(crate) fn set_dock_size_with_min(
        &mut self,
        placement: DockPlacement,
        size: Points,
        min: Points,
    ) -> bool {
        let Some(pane) = self.dock_mut(placement) else {
            return false;
        };
        let before = pane.dock;
        pane.dock.set_size_with_min(size, min);
        pane.dock != before
    }

    /// Whether the dock at `placement` shows no panel (its last visible
    /// one was dragged out or removed; `visible` says which panels show):
    /// it then takes no room, whether open or not, until one comes back.
    pub(crate) fn is_dock_empty(
        &self,
        placement: DockPlacement,
        visible: impl Fn(&PanelId) -> bool,
    ) -> bool {
        self.tree(placement)
            .is_none_or(|tree| !tree.panels().any(|p| visible(&p)))
    }

    /// Whether the dock at `placement` is open (a dock the area does not
    /// have never is).
    pub(crate) fn is_dock_open(&self, placement: DockPlacement) -> bool {
        self.dock(placement).is_some_and(|pane| pane.dock.is_open())
    }

    /// Which panels are displayed: each group's active one, across the center,
    /// open docks, and every floating window (never a closed dock's).
    pub(crate) fn displayed(&self) -> HashMap<PanelId, bool> {
        let mut out = HashMap::new();
        for group in self.groups() {
            let open = group.floating.is_some()
                || group.placement == DockPlacement::Center
                || self.is_dock_open(group.placement);
            for (ix, panel) in group.panels.iter().enumerate() {
                out.insert(panel.clone(), open && ix == group.active_ix);
            }
        }
        out
    }

    /// The panels in `self` that `next` no longer holds.
    pub(crate) fn removed_in(&self, next: &Area) -> Vec<PanelId> {
        let kept: HashSet<PanelId> = next.panels().into_iter().collect();
        self.panels()
            .into_iter()
            .filter(|panel| !kept.contains(panel))
            .collect()
    }
}

fn collect_groups(
    node: &PaneNode,
    placement: DockPlacement,
    floating: Option<&SharedString>,
    alone: bool,
    out: &mut Vec<Group>,
) {
    match node.kind() {
        PaneRef::Split { children, .. } => {
            let alone = children.len() <= 1;
            for child in children {
                collect_groups(child, placement, floating, alone, out);
            }
        }
        PaneRef::Tabs { panels, active_ix } => out.push(Group {
            node: node.id(),
            placement,
            floating: floating.cloned(),
            panels: panels.to_vec(),
            active_ix,
            alone,
        }),
    }
}

fn first_tab_group(node: &PaneNode) -> Option<NodeId> {
    match node.kind() {
        PaneRef::Tabs { .. } => Some(node.id()),
        PaneRef::Split { children, .. } => children.iter().find_map(first_tab_group),
    }
}

fn target_node(target: &InsertTarget) -> NodeId {
    match target {
        InsertTarget::Tabs { node, .. } | InsertTarget::Split { node, .. } => *node,
    }
}

/// A split's view of its children, for rendering: its axis, each child's
/// id and slot size.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct SplitShape {
    pub(crate) axis: Axis,
    pub(crate) children: Vec<NodeId>,
    pub(crate) sizes: Vec<Option<Points>>,
}

/// What container `node` of `area` is, for the view that renders it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Shape {
    Split(SplitShape),
    Tabs,
}

impl Area {
    /// The shape of container `node` (`None`: not in the area).
    pub(crate) fn shape(&self, node: NodeId) -> Option<Shape> {
        self.all_trees()
            .find_map(|(_, tree)| tree.find_node(node))
            .map(|n| match n.kind() {
                PaneRef::Split {
                    axis,
                    children,
                    sizes,
                } => Shape::Split(SplitShape {
                    axis,
                    children: children.iter().map(PaneNode::id).collect(),
                    sizes: sizes.to_vec(),
                }),
                PaneRef::Tabs { .. } => Shape::Tabs,
            })
    }

    /// The panels under container `node`.
    pub(crate) fn panels_under(&self, node: NodeId) -> Vec<PanelId> {
        let mut out = Vec::new();
        if let Some(n) = self.all_trees().find_map(|(_, tree)| tree.find_node(node)) {
            n.walk(&mut |n| {
                if let PaneRef::Tabs { panels, .. } = n.kind() {
                    out.extend(panels.iter().cloned());
                }
            });
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use nsh_core::geometry::px;

    use super::*;
    use crate::dock::{DockLayout, DockRegion, PanelKeys};

    fn area() -> Area {
        Area::from_layout(
            &DockAreaLayout::new(
                DockLayout::h_split()
                    .child(DockLayout::tabs().panel("a").panel("b"), None)
                    .child(DockLayout::tabs().panel("c"), None),
            )
            .with_dock(
                DockPlacement::Left,
                DockRegion::new(DockLayout::tabs().panel("files")),
            ),
        )
    }

    fn group_of(area: &Area, panel: &str) -> NodeId {
        area.group_of_panel(panel).unwrap()
    }

    #[test]
    fn a_layout_round_trips_with_its_ids() {
        let area = area();
        let again = Area::from_layout(&area.to_layout());
        assert_eq!(again, area);
    }

    #[test]
    fn a_panel_moves_between_the_center_and_a_dock() {
        let mut area = area();
        let files = group_of(&area, "files");
        let target = InsertTarget::Tabs {
            node: files,
            ix: None,
            activate: true,
        };
        assert!(area.move_panel("c".into(), target));
        assert_eq!(area.placement_of_panel("c"), Some(DockPlacement::Left));
        let group = area.group(files).unwrap();
        assert_eq!(group.panels, ["files", "c"].map(PanelId::from));
        assert_eq!(group.active_ix, 1);
        // The center's emptied group went, and its split with it.
        assert_eq!(area.groups().len(), 2);
    }

    #[test]
    fn a_move_onto_an_unknown_node_changes_nothing() {
        let mut area = area();
        let before = area.clone();
        let target = InsertTarget::Tabs {
            node: NodeId::from_u64(u64::MAX),
            ix: None,
            activate: true,
        };
        assert!(!area.move_panel("c".into(), target));
        assert_eq!(area, before);
    }

    #[test]
    fn splitting_off_a_panel_makes_a_group_beside_its_target() {
        let mut area = area();
        let c = group_of(&area, "c");
        assert!(area.split_at(c, "a".into(), Placement::Bottom, None));
        let a = group_of(&area, "a");
        assert_ne!(a, c);
        assert_eq!(area.group(a).unwrap().panels, [PanelId::from("a")]);
    }

    #[test]
    fn the_center_s_last_panel_of_a_lone_group_stays_and_a_dock_s_can_leave() {
        let mut area = area();
        // A dock's only panel may leave: the dock closes.
        let files = group_of(&area, "files");
        let rules = area.rules(files, false, |_| true);
        assert!(rules.alone);
        assert!(rules.draggable);
        assert!(rules.closable);
        assert!(!area.rules(files, true, |_| true).draggable);
        let ab = group_of(&area, "a");
        assert!(area.rules(ab, false, |_| true).draggable);
        assert!(area.rules(ab, false, |_| true).closable);
        assert!(!area.rules(ab, true, |_| true).draggable);
        // The center's last panel, its group alone, stays.
        assert!(area.remove_panel("c"));
        assert!(area.remove_panel("b"));
        let a = group_of(&area, "a");
        let rules = area.rules(a, false, |_| true);
        assert!(rules.alone);
        assert!(!rules.draggable);
        assert!(!rules.closable);
    }

    #[test]
    fn a_dock_its_last_panel_leaves_stays_closed_and_empty_keeping_its_size() {
        let mut area = area();
        area.set_dock_size(DockPlacement::Left, px(260.));
        let c = group_of(&area, "c");
        let target = InsertTarget::Tabs {
            node: c,
            ix: None,
            activate: true,
        };
        assert!(area.move_panel("files".into(), target));
        let left = area.dock(DockPlacement::Left).expect("the dock stays");
        assert!(left.tree.panels().next().is_none());
        assert!(!left.dock.is_open());
        assert_eq!(left.dock.size(), px(260.));
        // It round-trips as it is: closed, empty, its size kept, through
        // the layout and the persisted format.
        assert_eq!(Area::from_layout(&area.to_layout()), area);
        let state = area.to_layout().to_state(&PanelKeys);
        let back = Area::from_layout(&DockAreaLayout::from_state(&state, &mut PanelKeys));
        let left = back.dock(DockPlacement::Left).expect("the persisted dock");
        assert!(left.tree.panels().next().is_none());
        assert!(!left.dock.is_open());
        assert_eq!(left.dock.size(), px(260.));
        // Closing (removing) a dock's last panel closes it too, collapsible
        // or not.
        let mut area = self::area();
        area.dock_mut(DockPlacement::Left)
            .unwrap()
            .dock
            .set_collapsible(false);
        assert!(area.remove_panel("files"));
        assert!(!area.is_dock_open(DockPlacement::Left));
    }

    #[test]
    fn a_panel_docked_at_an_edge_makes_or_reopens_the_dock_there() {
        let mut area = area();
        // No dock on the right: one is made, open, at the default size.
        assert!(area.dock_panel("c".into(), DockPlacement::Right));
        let right = area.dock(DockPlacement::Right).unwrap();
        assert!(right.dock.is_open());
        assert_eq!(right.dock.size(), Dock::DEFAULT_SIZE);
        assert_eq!(
            right.tree.panels().collect::<Vec<_>>(),
            [PanelId::from("c")]
        );
        let order: Vec<_> = area.docks.iter().map(|pane| pane.placement).collect();
        assert_eq!(order, [DockPlacement::Left, DockPlacement::Right]);
        // The left dock emptied (closed, 260 kept) opens again at its size.
        area.set_dock_size(DockPlacement::Left, px(260.));
        let right_group = group_of(&area, "c");
        let target = InsertTarget::Tabs {
            node: right_group,
            ix: None,
            activate: true,
        };
        assert!(area.move_panel("files".into(), target));
        assert!(!area.is_dock_open(DockPlacement::Left));
        assert!(area.dock_panel("a".into(), DockPlacement::Left));
        let left = area.dock(DockPlacement::Left).unwrap();
        assert!(left.dock.is_open());
        assert_eq!(left.dock.size(), px(260.));
        assert_eq!(left.tree.panels().collect::<Vec<_>>(), [PanelId::from("a")]);
        // A closed dock with panels opens with the panel in its group.
        assert!(area.set_dock_open(DockPlacement::Left, false));
        assert!(area.dock_panel("b".into(), DockPlacement::Left));
        let left = area.dock(DockPlacement::Left).unwrap();
        assert!(left.dock.is_open());
        assert_eq!(
            area.group(group_of(&area, "a")).unwrap().panels,
            ["a", "b"].map(PanelId::from)
        );
        // The center is no edge.
        assert!(!area.dock_panel("a".into(), DockPlacement::Center));
    }

    #[test]
    fn adding_to_an_emptied_dock_reopens_it_and_to_a_closed_one_keeps_it_closed() {
        let mut area = area();
        assert!(area.remove_panel("files"));
        assert!(!area.is_dock_open(DockPlacement::Left));
        assert!(area.add_panel("terminal".into(), DockPlacement::Left, None));
        assert!(area.is_dock_open(DockPlacement::Left));
        assert!(area.set_dock_open(DockPlacement::Left, false));
        assert!(area.add_panel("search".into(), DockPlacement::Left, None));
        assert!(!area.is_dock_open(DockPlacement::Left));
    }

    #[test]
    fn adding_to_a_missing_dock_makes_it() {
        let mut area = area();
        assert!(area.add_panel("terminal".into(), DockPlacement::Bottom, Some(px(150.))));
        let bottom = area.dock(DockPlacement::Bottom).unwrap();
        assert_eq!(bottom.dock.size(), px(150.));
        assert!(bottom.tree.contains_panel("terminal"));
        let order: Vec<_> = area.docks.iter().map(|pane| pane.placement).collect();
        assert_eq!(order, [DockPlacement::Left, DockPlacement::Bottom]);
    }

    #[test]
    fn a_dock_that_is_not_collapsible_stays_open() {
        let mut area = area();
        assert!(area.set_dock_open(DockPlacement::Left, false));
        assert!(!area.is_dock_open(DockPlacement::Left));
        assert!(!area.displayed()[&PanelId::from("files")]);
        assert!(area.set_dock_open(DockPlacement::Left, true));
        let pane = area.dock_mut(DockPlacement::Left).unwrap();
        pane.dock.set_collapsible(false);
        assert!(!area.set_dock_open(DockPlacement::Left, false));
    }

    #[test]
    fn removing_reports_the_panels_that_left() {
        let mut area = area();
        let before = area.clone();
        assert!(area.remove_panel("b"));
        assert_eq!(before.removed_in(&area), [PanelId::from("b")]);
        // A move removes nothing.
        let mut moved = before.clone();
        let c = group_of(&moved, "c");
        let target = InsertTarget::Tabs {
            node: c,
            ix: Some(0),
            activate: false,
        };
        assert!(moved.move_panel("a".into(), target));
        assert!(before.removed_in(&moved).is_empty());
    }

    #[test]
    fn detaching_and_docking_back_preserves_panels_without_removing_them() {
        let mut area = area();
        let before = area.clone();
        let ab = group_of(&area, "a");
        let win_id = area
            .detach_panel(
                "b".into(),
                Some(Bounds::new(
                    nsh_core::geometry::point(px(100.), px(80.)),
                    nsh_core::geometry::size(px(400.), px(300.)),
                )),
                Some("0000000000000001".into()),
                true,
            )
            .expect("panel b detaches");
        assert_eq!(win_id.as_str(), "float-1");
        // Zero panels removed on detach.
        assert!(before.removed_in(&area).is_empty());
        // Active panel inside floating window counts as displayed.
        assert_eq!(area.displayed().get(&PanelId::from("b")), Some(&true));
        // Remembered anchor points back to group ab at index 1.
        let win = area.floating("float-1").unwrap();
        assert_eq!(
            win.last_docked,
            Some(DockAnchor {
                placement: DockPlacement::Center,
                group: Some(ab.as_u64()),
                index: Some(1),
            })
        );
        assert!(win.always_on_top);
        // Layout round-trip and persisted state round-trip preserve floating windows.
        let layout = area.to_layout();
        assert_eq!(Area::from_layout(&layout), area);
        let state = layout.to_state(&PanelKeys);
        assert_eq!(state.floating.len(), 1);
        let json = serde_json::to_string(&state).unwrap();
        let decoded: crate::dock::DockAreaState = serde_json::from_str(&json).unwrap();
        let restored = Area::from_layout(&DockAreaLayout::from_state(&decoded, &mut PanelKeys));
        assert_eq!(restored.floating.len(), 1);
        assert_eq!(restored.floating[0].id.as_str(), "float-1");
        assert_eq!(restored.floating[0].bounds, win.bounds);
        assert!(restored.floating[0].always_on_top);
        assert_eq!(restored.floating[0].last_docked, win.last_docked);

        // One-click dock_window restores panel b to group ab and removes the floating window.
        let before_dock = area.clone();
        assert!(area.dock_window("float-1", None));
        assert!(area.floating.is_empty());
        assert!(before_dock.removed_in(&area).is_empty());
        assert_eq!(
            area.group(ab).unwrap().panels,
            ["a", "b"].map(PanelId::from)
        );
    }

    #[test]
    fn floating_window_supports_multi_tab_splits_and_auto_removes_when_emptied() {
        let mut area = area();
        let win_id = area
            .detach_panel("b".into(), None, None, false)
            .expect("detach b");
        let float_group = area.group_of_panel("b").unwrap();
        // Split panel c inside the floating window.
        assert!(area.split_at(float_group, "c".into(), Placement::Right, None));
        assert_eq!(area.floating_groups(win_id.as_str()).len(), 2);
        // Move both panels back to center; floating window disappears automatically.
        let a_group = group_of(&area, "a");
        assert!(area.move_panel(
            "b".into(),
            InsertTarget::Tabs {
                node: a_group,
                ix: None,
                activate: false
            }
        ));
        assert_eq!(area.floating.len(), 1);
        assert!(area.move_panel(
            "c".into(),
            InsertTarget::Tabs {
                node: a_group,
                ix: None,
                activate: false
            }
        ));
        assert!(area.floating.is_empty());
    }

    #[test]
    fn lone_center_panel_is_draggable_only_when_floating_and_floatable() {
        let mut area = area();
        assert!(area.remove_panel("c"));
        assert!(area.remove_panel("b"));
        let a = group_of(&area, "a");
        // Floating off: not draggable, not closable.
        let off = area.rules_with_floating(a, false, false, |_| true, |_| true);
        assert!(!off.draggable);
        assert!(!off.closable);
        // Floating on & floatable: draggable, still not closable.
        let on = area.rules_with_floating(a, false, true, |_| true, |_| true);
        assert!(on.draggable);
        assert!(!on.closable);
        // Floating on & floatable=false: not draggable.
        let pinned = area.rules_with_floating(a, false, true, |_| true, |_| false);
        assert!(!pinned.draggable);
        assert!(!pinned.closable);
    }

    #[test]
    fn unique_panel_keys_and_empty_floating_pruning_on_install() {
        let layout = DockAreaLayout::new(DockLayout::tabs().panel("a"))
            .with_floating(crate::dock::DockFloatingWindow::new(
                DockLayout::tabs().panel("a"), // duplicate of center
            ))
            .with_floating(crate::dock::DockFloatingWindow::new(
                DockLayout::tabs().panel("f1"),
            ));
        let area = Area::from_layout(&layout);
        // The duplicate-only floating window normalized to empty and was pruned.
        assert_eq!(area.floating.len(), 1);
        assert_eq!(area.floating[0].id.as_str(), "float-1");
        assert_eq!(
            area.floating[0].tree.panels().collect::<Vec<_>>(),
            vec![PanelId::from("f1")]
        );
    }

    #[test]
    fn detach_group_preserves_tabs_and_active_index_and_fallback_anchor() {
        let mut area = area();
        let ab = group_of(&area, "a");
        assert!(area.set_active(ab, 1));
        let win_id = area.detach_group(ab, None, None, false).unwrap();
        let fg = area.floating_groups(win_id.as_str());
        assert_eq!(fg.len(), 1);
        assert_eq!(fg[0].panels, ["a", "b"].map(PanelId::from));
        assert_eq!(fg[0].active_ix, 1);
        // Original group `ab` collapsed; docking back falls back to Center placement.
        assert!(area.dock_window(win_id.as_str(), None));
        assert!(area.floating.is_empty());
        assert_eq!(area.placement_of_panel("a"), Some(DockPlacement::Center));
        assert_eq!(area.placement_of_panel("b"), Some(DockPlacement::Center));
    }

    #[test]
    fn floating_display_bounds_round_trips_through_layout_area_and_state_json() {
        let win_bounds = Bounds::new(
            nsh_core::geometry::point(px(1600.0), px(120.0)),
            nsh_core::geometry::size(px(500.0), px(360.0)),
        );
        let mon_bounds = Bounds::new(
            nsh_core::geometry::point(px(1440.0), px(0.0)),
            nsh_core::geometry::size(px(1920.0), px(1080.0)),
        );
        let layout = DockAreaLayout::new(DockLayout::tabs().panel("a")).with_floating(
            crate::dock::DockFloatingWindow::new(DockLayout::tabs().panel("b"))
                .with_id("float-1")
                .with_bounds(win_bounds)
                .with_display("0000000000000002")
                .with_display_bounds(mon_bounds)
                .with_mode(WindowMode::Maximized),
        );

        let area = Area::from_layout(&layout);
        let pane = area.floating("float-1").unwrap();
        assert_eq!(pane.bounds, Some(win_bounds));
        assert_eq!(pane.display.as_deref(), Some("0000000000000002"));
        assert_eq!(pane.display_bounds, Some(mon_bounds));
        assert_eq!(pane.mode, WindowMode::Maximized);

        // Round-trip through DockAreaLayout and DockAreaState JSON.
        let reported = area.to_layout();
        assert_eq!(reported.floating()[0].display_bounds, Some(mon_bounds));
        let state = reported.to_state(&PanelKeys);
        let json = serde_json::to_string(&state).unwrap();
        let decoded_state: crate::dock::DockAreaState = serde_json::from_str(&json).unwrap();
        let restored = DockAreaLayout::from_state(&decoded_state, &mut PanelKeys);
        assert_eq!(restored.floating()[0].bounds, Some(win_bounds));
        assert_eq!(restored.floating()[0].display_bounds, Some(mon_bounds));
        assert_eq!(restored.floating()[0].mode, Some(WindowMode::Maximized));

        // Invalid (non-positive / non-finite) display_bounds are filtered out.
        let invalid = DockAreaLayout::new(DockLayout::tabs().panel("a")).with_floating(
            crate::dock::DockFloatingWindow::new(DockLayout::tabs().panel("b"))
                .with_display_bounds(Bounds::new(
                    nsh_core::geometry::point(px(0.0), px(0.0)),
                    nsh_core::geometry::size(px(0.0), px(1080.0)),
                )),
        );
        let invalid_area = Area::from_layout(&invalid);
        assert_eq!(invalid_area.floating[0].display_bounds, None);
    }

    #[test]
    fn set_floating_window_state_updates_atomically_and_deduplicates() {
        let mut area = area();
        let win_id = area.detach_panel("b".into(), None, None, false).unwrap();
        let bounds = Bounds::new(
            nsh_core::geometry::point(px(200.0), px(150.0)),
            nsh_core::geometry::size(px(480.0), px(320.0)),
        );
        let monitor = Bounds::new(
            nsh_core::geometry::point(px(0.0), px(0.0)),
            nsh_core::geometry::size(px(1920.0), px(1080.0)),
        );
        assert!(area.set_floating_window_state(
            win_id.as_str(),
            bounds,
            WindowMode::Normal,
            Some("0000000000000001".into()),
            Some(monitor),
        ));
        // Identical update returns false (no redundant onLayoutChange).
        assert!(!area.set_floating_window_state(
            win_id.as_str(),
            bounds,
            WindowMode::Normal,
            Some("0000000000000001".into()),
            Some(monitor),
        ));
        // Maximizing updates mode while keeping normal bounds intact.
        assert!(area.set_floating_window_state(
            win_id.as_str(),
            bounds,
            WindowMode::Maximized,
            Some("0000000000000001".into()),
            Some(monitor),
        ));
        let win = area.floating(win_id.as_str()).unwrap();
        assert_eq!(win.bounds, Some(bounds));
        assert_eq!(win.mode, WindowMode::Maximized);
        assert_eq!(win.display_bounds, Some(monitor));
    }
}

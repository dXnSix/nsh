//! A `DockArea`'s tab groups (`gpui-base`'s `TabGroup`): the tab bar, the
//! tabs the area wraps around the app's `renderTab`, the content frame
//! where every panel of the group is placed and the displayed one shown;
//! the drop indicator; and the drag of a tab, which runs in the core.
//!
//! For assistive technologies the bar is a tab list and the content frame
//! the tab panel, which every tab of the bar names as the element it
//! controls: the frame shows the selected tab's panel, the others hidden.
//!
//! # A drag
//!
//! A tab claims the touches of a gesture with the core's responder
//! (`claim_touches(on_move)`) once it has moved [`DRAG_SLOP`] from where
//! it went down, when the press armed it: a pointer's press (a mouse, a
//! trackpad, a pen: what hovered the tab before pressing it, as a finger
//! never does) and any press on the desktops arm it at once, a finger's
//! only after a long press, so a swipe over the tabs is no drag. The core's
//! touches do not say which input made them, so hovering tells. It keeps them
//! (`keep_touches`) against the scroll views around it. The grant starts
//! the drag ([`AreaCx::start_drag`]): every registered group's tab bar,
//! tabs and content frame are measured in the root view's coordinates (the
//! touches' `page`), in one task whose answers come with the next commit.
//! Each move resolves the target from those bounds
//! ([`AreaCx::drag_to`]): over a tab bar, the slot between the tabs the
//! pointer is past (counted without the dragged tab, which is where
//! [`super::PaneTree::move_panel`] puts it after taking it out); over a
//! content frame, its middle merges and its edges split
//! (`split_placement_at`), except back onto its own group when that would
//! change nothing. Between the two, a band along each edge of the area
//! where no open dock with panels is docks the panel there
//! ([`super::dock_area::edge_drop`]; the area's own frame is measured with
//! the groups). A target in a region the panel's `placements` leave out is
//! no target. The drop indicator part, an overlay above the area, covers
//! what the panel would take in the group the target names
//! ([`super::DropPlaceholderBounds::for_placement`]), or at an edge what
//! the dock would take; over a tab bar an insertion line between the tabs
//! shows the slot instead ([`drop_line`]). The release applies one move
//! ([`AreaCx::drop_at`]); a gesture the system takes away drops nothing.

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

use nsh_core::{
    AccessibilityState, PropertyValue, RevealOptions, ScrollAlignment, StyleDecl, StyleKey,
    StyleValue,
    element::{LayoutAnimation, LayoutCurve, LayoutTransition, Renderer, Style},
    geometry::{Bounds, Point, Points, Size},
    keymap::{OverFocused, When},
    prelude::*,
};

use super::{
    area::{AreaRegion, Group, Shape},
    coordinator::{self, SurfaceId},
    dock_area::{
        AreaCx, DockAreaEvent, DockDropIndicator, DockPanel, DockTab, DropAt, GroupRefs,
        SurfaceTitleBarContext, TabDrag, Zone, dock_key, edge_drop,
    },
    drag::{DropPlaceholderBounds, split_placement_at},
    floating::current_surface_id,
    layout::{NodeId, PanelId},
    state::DockPlacement,
};

/// How far the pointer moves on a tab before it drags it.
pub(crate) const DRAG_SLOP: Points = px(4.0);

/// How deep the outer band along each edge of the center region is where a drag
/// splits across the entire center (rather than only the hovered tab group).
const CENTER_EDGE_DROP_BAND: Points = px(32.0);

/// The panel group `group` shows: its displayed one when visible, else
/// its first visible one (tracked).
pub(crate) fn shown_of(a: AreaCx, group: &Group) -> Option<PanelId> {
    match group.active() {
        Some(panel) if a.visible(panel) => Some(panel.clone()),
        _ => group.panels.iter().find(|p| a.visible(p)).cloned(),
    }
}

/// What `renderTab` gets for panel `panel` (tracked).
pub(crate) fn tab_value(a: AreaCx, panel: &PanelId) -> Option<DockTab> {
    let group = a.area.with(|area| {
        let node = area.group_of_panel(panel.as_str())?;
        area.group(node)
    })?;
    let index = group
        .panels
        .iter()
        .filter(|p| a.visible(p))
        .position(|p| p == panel)
        .unwrap_or(0);
    Some(DockTab {
        panel: panel.clone(),
        group: group.node.as_u64(),
        index,
        active: shown_of(a, &group).as_ref() == Some(panel),
        closable: a.closable(panel),
        zoomed: a.zoomed.get() == Some(group.node),
    })
}

/// The toolbar at the end of the tab bar of `group`: what `renderToolbar`
/// draws for its displayed tab, nothing without the prop or a shown panel.
/// It takes the room the tabs leave in the bar, so what it draws can fill
/// it (`flex-1`) or sit at its end (`ml-auto`).
pub(crate) fn toolbar(a: AreaCx, group: Memo<Option<Group>>) -> AnyElement {
    bar_part(a, group, true, None, |a| a.props.render_toolbar.get())
}

/// The content at the start of the tab bar of `group`, before its tabs:
/// what `renderTabBarPrefix` draws for its displayed tab, nothing without
/// the prop or a shown panel.
pub(crate) fn prefix(a: AreaCx, group: Memo<Option<Group>>) -> AnyElement {
    bar_part(a, group, false, None, |a| {
        a.props.render_tab_bar_prefix.get()
    })
}

fn prefix_in_bar(a: AreaCx, group: Memo<Option<Group>>, in_title_bar: Memo<bool>) -> AnyElement {
    bar_part(a, group, false, Some(in_title_bar), |a| {
        a.props.render_tab_bar_prefix.get()
    })
}

/// The render of `group`'s displayed tab by `renderer`, in a view of its
/// own; with `grow`, that view takes the room left in the bar.
fn bar_part(
    a: AreaCx,
    group: Memo<Option<Group>>,
    grow: bool,
    disable_window_drag: Option<Memo<bool>>,
    renderer: impl Fn(AreaCx) -> Option<Renderer<DockTab>> + 'static,
) -> AnyElement {
    let value = computed(move || {
        let shown = group.with(|g| g.as_ref().and_then(|g| shown_of(a, g)))?;
        tab_value(a, &shown)
    });
    dynamic(move || {
        let render = renderer(a)?;
        let value = value.get()?;
        let mut part = render.render(value.panel.to_string(), value);
        if let Some(in_tb) = disable_window_drag
            && in_tb.get()
        {
            part = part.window_drag(false);
        }
        Some(match grow {
            // From what it draws, it grows into the room the tabs leave
            // and never shrinks below it: the tabs scroll first. Not
            // `flex-1`, whose zero basis lets it collapse to nothing
            // and its content draw over the tabs.
            true => part.flex_grow(1.0).flex_shrink_0(),
            false => part,
        })
    })
}

/// The tabs of a tab bar: `tabs` in a row in a horizontal scroll view, so
/// tabs that do not fit scroll instead of running past the bar's end. The
/// scroll view is as wide as its tabs and shrinks to the room the bar
/// leaves it. Its laid-out width goes to `width`, for the displayed tab
/// to come back into view when the bar narrows.
pub(crate) fn tab_strip(width: Signal<Option<Points>>, tabs: impl IntoElement) -> AnyElement {
    scroll()
        .horizontal()
        .scrollbar(false)
        .flex_shrink(1.0)
        .self_stretch()
        .h_full()
        .min_w(px(0.0))
        .on_layout(move |frame: &Bounds<Points>| width.set(Some(frame.size.width)))
        .child(view().flex_row().items_stretch().h_full().child(tabs))
        .into_element()
}

fn merge_classes(base: Option<SharedString>, extra: Option<SharedString>) -> Option<SharedString> {
    let base = base.filter(|s| !s.trim().is_empty());
    let extra = extra.filter(|s| !s.trim().is_empty());
    match (base, extra) {
        (Some(a), Some(b)) => Some(SharedString::from(format!("{a} {b}"))),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    }
}

/// Computes `(pad_left, pad_right)` for a top-edge tab bar spanning
/// `[x0, x0 + bar_width]` relative to a surface root of width `surface_width`
/// with reserved top-corner insets `left_inset` and `right_inset`.
pub(crate) fn top_edge_corner_insets(
    x0: Points,
    bar_width: Points,
    surface_width: Points,
    left_inset: Points,
    right_inset: Points,
) -> (Points, Points) {
    if !bar_width.0.is_finite()
        || !surface_width.0.is_finite()
        || bar_width.0 <= 0.0
        || surface_width.0 <= 0.0
    {
        return (Points::ZERO, Points::ZERO);
    }
    let left = if left_inset.0.is_finite() {
        left_inset.0.max(0.0)
    } else {
        0.0
    };
    let right = if right_inset.0.is_finite() {
        right_inset.0.max(0.0)
    } else {
        0.0
    };
    let x0 = x0.0;
    let x1 = x0 + bar_width.0;
    let pad_left = (left - x0).clamp(0.0, bar_width.0);
    let pad_right = (x1 - (surface_width.0 - right)).clamp(0.0, bar_width.0);
    (px(pad_left), px(pad_right))
}

/// Tab group `node`: its frame, tab bar (hidden when projected into an
/// external `<DockTabBar>`) and content frame.
pub(crate) fn tab_group(a: AreaCx, node: NodeId, is_top_edge: Memo<bool>) -> AnyElement {
    let surface = current_surface_id(a);
    let title_bar_ctx = use_context::<SurfaceTitleBarContext>();
    let title_bar_opts = computed(move || {
        if !is_top_edge.get() {
            return None;
        }
        title_bar_ctx.and_then(|ctx| ctx.options.get())
    });
    let in_title_bar = computed(move || title_bar_opts.with(Option::is_some));

    let group = computed(move || a.area.with(|area| area.group(node)));
    let panels =
        computed(move || group.with(|g| g.as_ref().map(|g| g.panels.clone()).unwrap_or_default()));
    let tabs = computed(move || {
        panels
            .get()
            .into_iter()
            .filter(|p| a.visible(p))
            .collect::<Vec<_>>()
    });
    let shown = computed(move || group.with(|g| g.as_ref().and_then(|g| shown_of(a, g))));
    let hosted = computed(move || super::tab_bar::is_group_hosted_externally(a, node));

    let content = element_ref();
    a.register_content_ref(node, content);
    a.register(GroupRefs {
        surface: surface.clone(),
        group: Some(node),
        bar: None,
        content: Some(content),
        tabs: Rc::default(),
    });

    let strip = signal(None::<Points>);
    let bar_surface = surface.clone();
    let disable_tab_window_drag = title_bar_ctx.is_some();
    view()
        .flex_1()
        .flex_col()
        .min_w(px(0.0))
        .min_h(px(0.0))
        .app_class(a.props.group_class)
        .inline_style(a.props.group_style)
        .child(when(
            move || !hosted.get(),
            move || {
                let bar_ref = element_ref();
                let tab_refs: Rc<RefCell<Vec<(PanelId, ElementRef)>>> = Rc::default();
                a.register(GroupRefs {
                    surface: bar_surface.clone(),
                    group: Some(node),
                    bar: Some(bar_ref),
                    content: None,
                    tabs: tab_refs.clone(),
                });

                // Measure `[x0, bar_width]` relative to the surface root so
                // top-edge corner-inset padding (`pad_left`, `pad_right`) stays
                // exact across window resizes, splitter drags, and dock toggles.
                let bar_span = signal((Points::ZERO, Points::ZERO, Points::ZERO));
                let measure_bar = move || {
                    if !untracked(|| in_title_bar.get()) {
                        return;
                    }
                    let Some(ctx) = title_bar_ctx else {
                        return;
                    };
                    let bar_f = bar_ref.measure();
                    let root_f = ctx.root.measure();
                    spawn(async move {
                        let (bar_m, root_m) = (bar_f.await, root_f.await);
                        if let (Some(bar_m), Some(root_m)) = (bar_m, root_m) {
                            let next = (
                                bar_m.page.x - root_m.page.x,
                                bar_m.frame.size.width,
                                root_m.frame.size.width,
                            );
                            if untracked(|| bar_span.try_get()) != Some(next) {
                                bar_span.try_set(next);
                            }
                        }
                    });
                };
                effect(move || {
                    let active = in_title_bar.get();
                    if let Some(ctx) = title_bar_ctx {
                        let _ = (
                            ctx.surface_size.get(),
                            ctx.options.get(),
                            a.area.with(|_| ()),
                        );
                    }
                    if active {
                        untracked(measure_bar);
                    }
                });

                let bar_style = move || {
                    let base = a.props.tab_bar_style.get();
                    let Some(tb) = title_bar_opts.get() else {
                        return base;
                    };
                    let (x0, bar_w, root_w) = bar_span.get();
                    let surface_w = if root_w > Points::ZERO {
                        root_w
                    } else {
                        title_bar_ctx
                            .map(|ctx| ctx.surface_size.get().width)
                            .unwrap_or(Points::ZERO)
                    };
                    let (pad_left, pad_right) = top_edge_corner_insets(
                        x0,
                        bar_w,
                        surface_w,
                        tb.left_inset.unwrap_or(Points::ZERO),
                        tb.right_inset.unwrap_or(Points::ZERO),
                    );
                    let mut decls = Vec::with_capacity(4);
                    if let Ok(v) = StyleKey::Height.parse_value(StyleValue::Number(tb.height.0)) {
                        decls.push(StyleDecl::Set(StyleKey::Height, v));
                    }
                    decls.push(StyleDecl::Set(
                        StyleKey::Overflow,
                        PropertyValue::Bool(true),
                    ));
                    if pad_left > Points::ZERO
                        && let Ok(v) =
                            StyleKey::PaddingLeft.parse_value(StyleValue::Number(pad_left.0))
                    {
                        decls.push(StyleDecl::Set(StyleKey::PaddingLeft, v));
                    }
                    if pad_right > Points::ZERO
                        && let Ok(v) =
                            StyleKey::PaddingRight.parse_value(StyleValue::Number(pad_right.0))
                    {
                        decls.push(StyleDecl::Set(StyleKey::PaddingRight, v));
                    }
                    base.then(&Style::from_decls(decls))
                };

                let tab_surface = bar_surface.clone();
                view()
                    .role(AccessibilityRole::Tablist)
                    .element_ref(&bar_ref)
                    .window_drag(move || in_title_bar.get())
                    .on_layout(move |_: &Bounds<Points>| measure_bar())
                    .app_class(a.props.tab_bar_class)
                    .state_inline_style(bar_style)
                    .child(prefix_in_bar(a, group, in_title_bar))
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
                                    tab_surface.clone(),
                                    value,
                                    Some(content),
                                    tab_refs.clone(),
                                    strip,
                                    None,
                                    None,
                                    disable_tab_window_drag,
                                )
                            },
                        ),
                    ))
                    .child(toolbar(a, group))
            },
        ))
        .child(
            view()
                .role(AccessibilityRole::TabPanel)
                .relative()
                .flex_1()
                .min_h(px(0.0))
                .overflow_hidden()
                .element_ref(&content)
                .app_class(a.props.content_class)
                .inline_style(a.props.content_style)
                .child(each(
                    move || panels.get(),
                    |panel: &PanelId| panel.clone(),
                    move |panel, _| {
                        let id = panel.get_untracked();
                        let me = id.clone();
                        panel_slot(a, id, move || shown.with(|s| s.as_ref() == Some(&me)))
                    },
                )),
        )
        .into_element()
}

/// Where panel `id` is placed: over its content frame, hidden while
/// `shown` does not hold (so its content keeps its state), its content the
/// app's `renderPanel`. The placeholder is a grid of one cell, so what JS
/// renders into it fills it.
pub(crate) fn panel_slot(a: AreaCx, id: PanelId, shown: impl Fn() -> bool + 'static) -> View {
    view()
        .absolute()
        .inset_0()
        .style_when(move || !shown(), |s| s.hidden())
        .child(dynamic(move || {
            a.props.render_panel.get().map(|r| {
                r.render(id.key().clone(), DockPanel { id: id.clone() })
                    .flex_1()
                    .grid()
                    .grid_cols(1)
                    .grid_rows(1)
            })
        }))
}

/// How long the drop indicator takes to move to another place or to fade
/// in or out, in milliseconds.
const INDICATOR_MOTION_MS: f32 = 160.0;

/// Animates the next commit's layout changes for the drop indicator: its
/// frame eases to the new place, and it fades in as it appears and out as
/// it goes. During a drag nothing else changes its frame there (the drag
/// preview moves by a transform), so only the indicator moves. Nothing
/// when the user asked for less motion.
fn animate_indicator(fade: bool) {
    if untracked(reduce_motion) {
        return;
    }
    let transition = LayoutTransition::new(LayoutCurve::EaseOut, INDICATOR_MOTION_MS);
    animate_layout(LayoutAnimation {
        create: fade.then_some(transition),
        update: Some(transition),
        delete: fade.then_some(transition),
    });
}

/// The alpha of the accent band under a terminal's drop indicator: as
/// faint as the terminal's bands go.
const DROP_WASH: f32 = 0.12;

/// The drop indicator: while a drag would land on a group's content
/// frame, over the part of it the panel would take (all of it to merge, a
/// half to split); at an edge, over what the dock there would take. It is an overlay in the root view, under the drag preview
/// (mounted again after it, `dock_area.rs` `drag_preview`), placed with
/// the frame the drag measured, so it is drawn above everything in the
/// area: the handles' lines, which lie over the edges of the groups beside
/// them, never cover its edges, and no frame clips it. It moves from place to
/// place, across groups too. The compact presentation has none, and a drag
/// over a tab bar shows the insertion line ([`drop_line`]) instead: it is
/// not drawn, nor `renderDropIndicator` called, for a tab bar's slot.
///
/// In a terminal it is the region's outline, one Cell in the accent (the
/// hue of the focus ring) around it, over a faint band of the accent: a
/// mark laid over what the region shows, whose text stays readable under
/// it, not a surface. None of the app's parts are drawn, and it jumps from
/// Cell to Cell.
pub(crate) fn drop_indicator(a: AreaCx) -> AnyElement {
    drop_indicator_for_surface(a, SurfaceId::Main(a.id))
}

/// Drop indicator overlay for a specific surface (main `DockArea` or a
/// floating window).
pub(crate) fn drop_indicator_for_surface(a: AreaCx, surface: SurfaceId) -> AnyElement {
    let terminal = crate::terminal::is_terminal();
    let is_main = matches!(surface, SurfaceId::Main(_));
    let target = computed(move || {
        if is_main && a.compact.get() {
            return None;
        }
        coordinator::active_drop_for(&surface)
            .map(|d| d.target)
            .filter(|t| t.line.is_none())
    });
    when(
        move || target.with(Option::is_some),
        move || {
            let place = move || {
                target.get().map(|t| {
                    let p = DropPlaceholderBounds::for_placement(t.content, t.side);
                    Bounds {
                        origin: t.content.origin + p.origin(),
                        size: p.size(),
                    }
                })
            };
            indicator_overlay(a, place)
                .map(|v| match terminal {
                    true => v
                        .border(px(1.0))
                        .border_color(crate::terminal::ACCENT)
                        .bg(crate::terminal::ACCENT.alpha(DROP_WASH))
                        .rounded(px(4.0)),
                    false => v
                        .app_class(a.props.drop_indicator_class)
                        .inline_style(a.props.drop_indicator_style),
                })
                .child(dynamic(move || {
                    if terminal {
                        return None;
                    }
                    let target = target.get()?;
                    let value = DockDropIndicator {
                        group: target.group.map_or(0, NodeId::as_u64),
                        side: target.side,
                        index: target.index,
                        dock: target.edge,
                    };
                    // Keyed by where it lands, so an edge's and a group's
                    // never share what the app rendered.
                    let key = match (target.edge, target.group) {
                        (Some(edge), _) => format!("dock-{}", dock_key(edge)),
                        (None, Some(group)) => group.as_u64().to_string(),
                        (None, None) => return None,
                    };
                    a.props
                        .render_drop_indicator
                        .get()
                        .map(|r| r.render(key, value).flex_1())
                }))
        },
    )
    .into_element()
}

/// How thick the insertion line is: two points (one Cell in a terminal,
/// `resolve_bar`).
const LINE_THICKNESS: Points = px(2.0);

/// The insertion line: while a drag would land on a slot of a tab bar
/// (the compact strip's too), a thin line across the bar at the boundary
/// between the tabs before and after the slot ([`slot_line`]), as the
/// editors draw it; the content frame is not tinted then. An overlay as the
/// drop indicator is, with its ordering under the drag preview and its
/// motion, in the theme's focus-ring color (the accent in a terminal,
/// where it jumps from Cell to Cell).
pub(crate) fn drop_line(a: AreaCx) -> AnyElement {
    drop_line_for_surface(a, SurfaceId::Main(a.id))
}

/// Insertion line overlay for a specific surface (main `DockArea` or a
/// floating window).
pub(crate) fn drop_line_for_surface(a: AreaCx, surface: SurfaceId) -> AnyElement {
    let terminal = crate::terminal::is_terminal();
    let line = computed(move || coordinator::active_drop_for(&surface).and_then(|d| d.target.line));
    when(
        move || line.with(Option::is_some),
        move || {
            indicator_overlay(a, move || line.get()).map(|v| match terminal {
                // A terminal draws no fills: the line is a Cell's border
                // in the accent, `│` across a row of tabs (`─` down a
                // column of them).
                true => match line.with(|l| l.is_some_and(|l| l.size.width > l.size.height)) {
                    true => v.border_t(px(1.0)),
                    false => v.border_l(px(1.0)),
                }
                .border_color(crate::terminal::ACCENT),
                false => v
                    .bg(move || crate::theme::theme().ring)
                    .rounded(LINE_THICKNESS * 0.5),
            })
        },
    )
    .into_element()
}

/// The overlay of the drop indicator or the insertion line, at `place`:
/// it takes no touches, eases from place to place (fading in as it
/// appears) outside a terminal, and once laid out bumps
/// [`AreaCx::indicator_shown`], so the drag preview is mounted again above
/// it.
fn indicator_overlay(
    a: AreaCx,
    place: impl Fn() -> Option<Bounds<Points>> + Copy + 'static,
) -> Overlay {
    let terminal = crate::terminal::is_terminal();
    // The first place is where it appears; a later one, where it moves to.
    let shown = Cell::new(None);
    effect(move || {
        let now = place();
        let before = shown.replace(now);
        if before != now && !terminal {
            animate_indicator(before.is_none());
        }
    });
    // Once its overlay is shown (laid out, so opened in a commit before):
    // the drag preview is mounted again, in a later commit, above it.
    let opened = Cell::new(false);
    overlay()
        .on_layout(move |_: &Bounds<Points>| {
            if !opened.replace(true) {
                a.indicator_shown.update(|n| *n = n.wrapping_add(1));
            }
        })
        .pointer_events(PointerEvents::None)
        .focusable(false)
        .style_with(move |s| match place() {
            Some(p) => s
                .left(p.origin.x)
                .top(p.origin.y)
                .w(p.size.width)
                .h(p.size.height),
            None => s,
        })
}

/// The tab of panel `panel` (in group `source`; `None`: the compact
/// strip): the app's `renderTab` inside, the tab role and its selected
/// state, the tab panel `content` as what it controls, a press that
/// selects it and a drag that moves it. It registers its view in `tabs`
/// for the drags to measure.
pub(crate) fn tab(
    a: AreaCx,
    panel: PanelId,
    source: Option<NodeId>,
    value: Memo<Option<DockTab>>,
    content: ElementRef,
    tabs: Rc<RefCell<Vec<(PanelId, ElementRef)>>>,
    strip: Signal<Option<Points>>,
) -> View {
    tab_with_options(
        a,
        panel,
        source,
        current_surface_id(a),
        value,
        Some(content),
        tabs,
        strip,
        None,
        None,
        false,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn tab_with_options(
    a: AreaCx,
    panel: PanelId,
    source: Option<NodeId>,
    surface: SurfaceId,
    value: Memo<Option<DockTab>>,
    content: Option<ElementRef>,
    tabs: Rc<RefCell<Vec<(PanelId, ElementRef)>>>,
    strip: Signal<Option<Points>>,
    extra_tab_class: Option<Prop<Option<SharedString>>>,
    extra_tab_style: Option<Prop<Style>>,
    in_title_bar: bool,
) -> View {
    let me = element_ref();
    tabs.borrow_mut().push((panel.clone(), me));
    {
        let panel = panel.clone();
        cleanup(move || {
            tabs.borrow_mut()
                .retain(|(p, r)| !(*p == panel && *r == me));
        });
    }
    // A terminal's pointer is a mouse: it has no fingers.
    let desktop = is_desktop() || crate::terminal::is_terminal();
    // A pointer (a mouse, a trackpad, a pen over the screen) hovers the
    // tab before it presses it, and a finger never does: a press of a
    // hovering pointer, or any press on the desktops, arms the drag at
    // once; a finger's needs a long press first.
    let hovered = stored(false);
    let armed = stored(false);
    let can_drag = move || {
        untracked(|| match source {
            Some(node) => a.draggable(node),
            None => !a.props.locked.get(),
        })
    };
    let selected = move || value.with(|v| v.as_ref().is_some_and(|v| v.active));
    // The tab that becomes the displayed one (a press in another group,
    // the ref's `selectPanel`, a panel added) comes into view in its bar's
    // scroll view, by as little as shows it; and again when that scroll
    // view changes width, so a bar that narrows keeps it in view (#4713).
    // A bar that widens leaves the strip where it is: the user may have
    // scrolled it.
    let last = Cell::new((false, None::<Points>));
    effect(move || {
        let width = strip.get();
        let now = selected();
        let (was, before) = last.replace((now, width));
        let narrowed = matches!((before, width), (Some(b), Some(w)) if w < b);
        if now && (!was || narrowed || before.is_none()) {
            me.reveal(RevealOptions::default().vertical(ScrollAlignment::Nearest));
        }
    });
    let pressed = panel.clone();
    let dragged = panel.clone();
    let drag_surface = surface.clone();
    let is_main_surface = matches!(drag_surface, SurfaceId::Main(_));
    let mut v = view()
        .role(AccessibilityRole::Tab)
        .accessibility_state(move || AccessibilityState {
            selected: selected(),
            ..AccessibilityState::default()
        })
        .accessibility_controls(content);
    v = match extra_tab_class {
        Some(extra) => v.app_class(move || merge_classes(a.props.tab_class.get(), extra.get())),
        None => v.app_class(a.props.tab_class),
    };
    v = match extra_tab_style {
        Some(extra) => v.state_inline_style(move || a.props.tab_style.get().then(&extra.get())),
        None => v.inline_style(a.props.tab_style),
    };
    if in_title_bar {
        v = v.window_drag(false);
    }
    v.element_ref(&me)
        .on_press(move || a.select(&pressed))
        .on_mouse_enter(move |_: &MouseEvent| {
            hovered.replace(true);
        })
        .on_mouse_leave(move |_: &MouseEvent| {
            hovered.replace(false);
        })
        .on_press_down(move || {
            armed.replace(false);
        })
        .on_long_press(move || {
            armed.replace(true);
        })
        .claim_touches(TouchClaim::on_move().ask(move |request: &ClaimRequest| {
            // The desktops' rule is decided here, from the touches alone:
            // a platform may report no press for a gesture its responder
            // takes.
            if !(desktop || hovered.get() || armed.get()) || !can_drag() {
                return;
            }
            let moved = request.event.gesture.delta;
            if moved.x.0.hypot(moved.y.0) >= DRAG_SLOP.0 {
                request.claim();
            }
        }))
        // A terminal's pointer scrolls a scroll view by dragging it, and
        // would take the tabs' before the claim above is answered: there
        // the platform itself recognizes the tab's drag, as a pan.
        .when(crate::terminal::is_terminal(), |tab| {
            tab.claim_touches(TouchClaim::on_pan(PanActivation::default()).ask(
                move |request: &ClaimRequest| {
                    if can_drag() {
                        request.claim();
                    }
                },
            ))
        })
        .keep_touches(true)
        .on_responder_grant(move |e: &ResponderEvent| {
            coordinator::start_tab_drag(
                a,
                drag_surface.clone(),
                dragged.clone(),
                source,
                e.page,
                e.screen,
            )
        })
        .on_responder_move(move |e: &ResponderEvent| {
            coordinator::move_tab_drag(a, e.page, e.screen, e.modifiers)
        })
        .on_responder_release(move |e: &ResponderEvent| {
            let panel = a.drag.with_untracked(|d| d.as_ref().map(|d| d.panel.clone()));
            let before_edits = a.edit_rev.get();
            coordinator::drop_tab_drag(a, e.page, e.screen, e.modifiers);
            if let Some(panel) = panel
                && a.edit_rev.get() == before_edits
                && is_main_surface
                && a.outside_window(e.page)
            {
                let screen = a.screen_point(e.page);
                a.emit(DockAreaEvent::PanelDropOutside(panel, screen));
            }
        })
        .on_responder_terminate(move |_: &ResponderEvent| coordinator::cancel_tab_drag(a))
        .child(dynamic(move || {
            let value = value.get()?;
            Some(match a.props.render_tab.get() {
                Some(r) => r.render(value.panel.key().clone(), value).into_element(),
                None => text(value.panel.key().clone()).into_element(),
            })
        }))
}

/// A measured view's bounds in the root view's coordinates.
pub(crate) fn page_bounds(m: nsh_core::Measurement) -> Bounds<Points> {
    Bounds {
        origin: m.page,
        size: m.frame.size,
    }
}

/// Whether tab bar `bar` lists its tabs top to bottom: it is taller than
/// wide.
fn is_vertical(bar: Bounds<Points>) -> bool {
    bar.size.height > bar.size.width
}

/// The slot among `tabs` (left to right, or top to bottom when `bar` is
/// taller than wide) that `at` is past, `panel` left out, and the others
/// in that order.
fn slot_at<'t>(
    bar: Bounds<Points>,
    tabs: &'t [(PanelId, Bounds<Points>)],
    panel: &PanelId,
    at: Point<Points>,
) -> (usize, Vec<&'t (PanelId, Bounds<Points>)>) {
    let across = is_vertical(bar);
    let mut others: Vec<&(PanelId, Bounds<Points>)> =
        tabs.iter().filter(|(p, _)| p != panel).collect();
    let key = |b: &Bounds<Points>| if across { b.center().y } else { b.center().x };
    crate::sort::sort_by(&mut others, |x, y| key(&x.1).0.total_cmp(&key(&y.1).0));
    let pointer = if across { at.y } else { at.x };
    let index = others.iter().filter(|(_, b)| key(b) < pointer).count();
    (index, others)
}

/// The insertion line at slot `index` of tab bar `bar` whose tabs (the
/// dragged one left out) are `others`, in the order [`slot_at`] gives:
/// `thickness` across, the bar's height (its width for a vertical bar)
/// long, centered on the boundary between the tab before the slot and the
/// one after it (the first tab's start for the first slot, the last one's
/// end for the last; the bar's start with no tabs), kept inside the bar.
fn slot_line(
    bar: Bounds<Points>,
    others: &[Bounds<Points>],
    index: usize,
    thickness: Points,
) -> Bounds<Points> {
    let vertical = is_vertical(bar);
    // A frame's start and end along the bar.
    let span = |b: &Bounds<Points>| match vertical {
        true => (b.origin.y, b.origin.y + b.size.height),
        false => (b.origin.x, b.origin.x + b.size.width),
    };
    let (bar_start, bar_end) = span(&bar);
    let before = index
        .checked_sub(1)
        .and_then(|i| others.get(i))
        .map(|b| span(b).1);
    let after = others.get(index).map(|b| span(b).0);
    let boundary = match (before, after) {
        (Some(end), Some(start)) => (end + start) * 0.5,
        (Some(end), None) => end,
        (None, Some(start)) => start,
        (None, None) => bar_start,
    };
    let along = (boundary - thickness * 0.5)
        .max(bar_start)
        .min(bar_end - thickness);
    match vertical {
        true => Bounds {
            origin: Point {
                x: bar.origin.x,
                y: along,
            },
            size: Size {
                width: bar.size.width,
                height: thickness,
            },
        },
        false => Bounds {
            origin: Point {
                x: along,
                y: bar.origin.y,
            },
            size: Size {
                width: thickness,
                height: bar.size.height,
            },
        },
    }
}

/// Escape cancels a drag of one of `a`'s tabs, as a desktop's own drags
/// do: the drop indicator goes and the release moves nothing. The key is
/// the area's only while a drag runs (in a text field, or over a focused
/// control's own Escape, too); otherwise it goes on to what else takes it,
/// such as a compact drawer's dismissal. An open overlay's Escape comes
/// before every binding: the compact drawer's cancels the drag itself
/// (`compact`), while an area inside another overlay with `onCancel` (a
/// dialog, a sheet) loses Escape to it, which closes it and drops nothing.
pub(crate) fn cancel_drag_on_escape(a: AreaCx) {
    let dragging = computed(move || a.drag.with(|d| d.is_some()));
    effect(move || {
        if !dragging.get() {
            return;
        }
        on_key_with(
            "escape",
            KeyOptions {
                when: When::Always,
                over_focused: OverFocused::Always,
                ..Default::default()
            },
            move |_| a.cancel_drag(),
        );
    });
}

impl AreaCx {
    /// Cancels an active tab drag without mutating layouts.
    pub(crate) fn cancel_drag(self) {
        super::coordinator::cancel_tab_drag(self);
    }

    /// Registers the views of a group for drags to measure, while the view
    /// making them lives.
    pub(crate) fn register(self, refs: GroupRefs) {
        let mine = refs.tabs.clone();
        self.refs.try_with(|all| all.push(refs));
        cleanup(move || {
            self.refs
                .try_with(|all| all.retain(|r| !Rc::ptr_eq(&r.tabs, &mine)));
        });
    }

    /// Whether panels may be dropped (tracked).
    fn droppable(self) -> bool {
        !self.props.locked.get() && self.zoomed.get().is_none()
    }

    /// Whether `panel` may land in tab group `group`'s region (docked checks
    /// `placements`; floating checks `floatable`).
    pub(crate) fn may_land_panel(self, panel: &PanelId, group: NodeId) -> bool {
        match self.area.with(|area| area.region_of_node(group)) {
            Some(AreaRegion::Docked(placement)) => self.allows(panel, placement),
            Some(AreaRegion::Floating(_)) => self.floatable(panel),
            None => false,
        }
    }

    /// Whether `drag`'s panel may land in tab group `group`'s region.
    fn may_land(self, drag: &TabDrag, group: NodeId) -> bool {
        self.may_land_panel(&drag.panel, group)
    }

    /// Whether a tab released at `pointer` (in the root view's
    /// coordinates) left the area's window: on the desktops (not a
    /// terminal, whose window is the terminal's), the pointer past the root
    /// view's edges, that root view being the window's content. A modal's
    /// (a `Dialog` shown in the window) starts its own coordinates: past
    /// its edges may still be in the window, so an area in one reports
    /// nothing. The window's content is as wide as its root view whatever
    /// its title bar takes; a modal on the desktops is narrower.
    fn outside_window(self, pointer: Point<Points>) -> bool {
        if !os().is_desktop() || crate::terminal::is_terminal() {
            return false;
        }
        let root = self.root_size.get();
        if root.width <= Points::ZERO || root.height <= Points::ZERO {
            return false;
        }
        if let Some(content) = self.window_content_size()
            && (content.width - root.width).0.abs() > 1.0
        {
            return false;
        }
        pointer.x < Points::ZERO
            || pointer.y < Points::ZERO
            || pointer.x >= root.width
            || pointer.y >= root.height
    }

    /// At an edge of the area: the dock there the panel would join, when
    /// the pointer is in that edge's band (the full presentation only).
    fn resolve_edge(
        self,
        drag: &TabDrag,
        frame: Option<Bounds<Points>>,
        at: Point<Points>,
    ) -> Option<DropAt> {
        if self.compact.get() {
            return None;
        }
        let frame = frame?;
        DockPlacement::DOCKS.into_iter().find_map(|edge| {
            let (band, takes) = edge_drop(self, edge, frame)?;
            if !band.contains(&at) || !self.allows(&drag.panel, edge) {
                return None;
            }
            let group = self.area.with(|area| {
                area.tree(edge)
                    .and_then(|tree| tree.panels().next())
                    .and_then(|panel| area.group_of_panel(panel.as_str()))
            });
            Some(DropAt {
                group,
                side: None,
                index: None,
                content: takes,
                edge: Some(edge),
                line: None,
            })
        })
    }

    /// Along an outer edge of the center region when multiple center tab groups
    /// share that edge: splits across the entire center root rather than only
    /// the hovered leaf tab group (e.g., docking a tab full-width below two
    /// side-by-side center tabs, or full-height beside two stacked center tabs).
    fn resolve_center_edge(
        self,
        drag: &TabDrag,
        zones: &[Zone],
        center_frame: Option<Bounds<Points>>,
        at: Point<Points>,
    ) -> Option<DropAt> {
        if self.compact.get() || !self.allows(&drag.panel, DockPlacement::Center) {
            return None;
        }
        let center_frame = center_frame?;
        if center_frame.size.width <= Points::ZERO
            || center_frame.size.height <= Points::ZERO
            || !center_frame.contains(&at)
        {
            return None;
        }
        let root = self.area.with(|area| {
            let root = area.tree(DockPlacement::Center)?.root().id();
            matches!(area.shape(root), Some(Shape::Split(_))).then_some(root)
        })?;

        let band_y = CENTER_EDGE_DROP_BAND.min(center_frame.size.height * 0.15);
        let band_x = CENTER_EDGE_DROP_BAND.min(center_frame.size.width * 0.15);
        let is_center_zone = |z: &&Zone| {
            z.group.is_some_and(|g| {
                self.area
                    .with(|area| area.placement_of_node(g) == Some(DockPlacement::Center))
            })
        };
        let group_height = |z: &Zone, c: Bounds<Points>| {
            c.size.height + z.bar.map_or(Points::ZERO, |b| b.size.height)
        };

        let side = if at.y >= center_frame.bottom() - band_y
            && zones.iter().filter(is_center_zone).any(|z| {
                z.content.is_some_and(|c| {
                    c.bottom() + px(8.0) >= center_frame.bottom()
                        && c.size.width + px(4.0) < center_frame.size.width
                })
            }) {
            Placement::Bottom
        } else if at.y <= center_frame.top() + band_y
            && zones.iter().filter(is_center_zone).any(|z| {
                let top = z
                    .bar
                    .map(|b| b.top())
                    .or_else(|| z.content.map(|c| c.top()));
                top.is_some_and(|t| t <= center_frame.top() + px(8.0))
                    && z.content
                        .is_some_and(|c| c.size.width + px(4.0) < center_frame.size.width)
            })
        {
            Placement::Top
        } else if at.x <= center_frame.left() + band_x
            && zones.iter().filter(is_center_zone).any(|z| {
                z.content.is_some_and(|c| {
                    c.left() <= center_frame.left() + px(8.0)
                        && group_height(z, c) + px(4.0) < center_frame.size.height
                })
            })
        {
            Placement::Left
        } else if at.x >= center_frame.right() - band_x
            && zones.iter().filter(is_center_zone).any(|z| {
                z.content.is_some_and(|c| {
                    c.right() + px(8.0) >= center_frame.right()
                        && group_height(z, c) + px(4.0) < center_frame.size.height
                })
            })
        {
            Placement::Right
        } else {
            return None;
        };

        Some(DropAt {
            group: Some(root),
            side: Some(side),
            index: None,
            content: center_frame,
            edge: None,
            line: None,
        })
    }

    /// Where `drag` would land on a specific surface with measured `zones`,
    /// `frame`, and `center_frame` when the pointer is at `at`.
    pub(crate) fn resolve_in_surface(
        self,
        drag: &TabDrag,
        zones: &[Zone],
        frame: Option<Bounds<Points>>,
        center_frame: Option<Bounds<Points>>,
        allow_edges: bool,
        at: Point<Points>,
    ) -> Option<DropAt> {
        if self.props.locked.get() {
            return None;
        }
        if let Some(zone) = zones
            .iter()
            .find(|z| z.bar.is_some_and(|bar| bar.contains(&at)))
        {
            return self
                .resolve_bar(drag, zone, at)
                .filter(|t| !self.is_own_slot(drag, t));
        }
        if !self.droppable() {
            return None;
        }
        if allow_edges {
            if let Some(edge) = self.resolve_edge(drag, frame, at) {
                return Some(edge);
            }
            if let Some(center_edge) = self.resolve_center_edge(drag, zones, center_frame, at) {
                return Some(center_edge);
            }
        }
        zones.iter().find_map(|zone| {
            let (group, content) = (zone.group?, zone.content?);
            if !content.contains(&at) {
                return None;
            }
            let side = split_placement_at(content, at);
            let alone = self
                .area
                .with(|area| area.group(group).is_some_and(|g| g.panels.len() == 1));
            if drag.source == Some(group) && (side.is_none() || alone) {
                return None;
            }
            if !self.may_land(drag, group) {
                return None;
            }
            Some(DropAt {
                group: Some(group),
                side,
                index: None,
                content,
                edge: None,
                line: None,
            })
        })
    }

    /// Whether `target` is the slot `drag`'s panel already holds: a drop
    /// there moves nothing, so it shows no insertion line (as the source
    /// group's own content shows no indicator) and drops nothing.
    fn is_own_slot(self, drag: &TabDrag, target: &DropAt) -> bool {
        let Some(group) = target.group else {
            return false;
        };
        target.side.is_none()
            && self.area.with(|area| {
                area.group_of_panel(drag.panel.as_str()) == Some(group)
                    && area.group(group).is_some_and(|g| {
                        g.panels.iter().position(|p| *p == drag.panel) == target.index
                    })
            })
    }

    /// Over a tab bar: the slot the pointer is at. The compact strip lists
    /// several groups' panels; its slot is the place before (or after the
    /// last) panel there, in that panel's group.
    fn resolve_bar(self, drag: &TabDrag, zone: &Zone, at: Point<Points>) -> Option<DropAt> {
        let bar = zone.bar?;
        let (index, others) = slot_at(bar, &zone.tabs, &drag.panel, at);
        // One Cell in a terminal: a Cell is wider and taller than a point,
        // and a thinner line covers no Cell at all.
        let thickness = match (crate::terminal::is_terminal(), is_vertical(bar)) {
            (true, true) => crate::terminal::cell_height(),
            (true, false) => crate::terminal::cell_width(),
            (false, _) => LINE_THICKNESS,
        };
        let frames: Vec<Bounds<Points>> = others.iter().map(|(_, b)| *b).collect();
        let line = Some(slot_line(bar, &frames, index, thickness));
        let others: Vec<PanelId> = others.into_iter().map(|(p, _)| p.clone()).collect();
        match zone.group {
            Some(group) => {
                if !self.droppable() || !self.may_land(drag, group) {
                    return None;
                }
                Some(DropAt {
                    group: Some(group),
                    side: None,
                    index: Some(index),
                    content: zone.content.unwrap_or(bar),
                    edge: None,
                    line,
                })
            }
            None => {
                let (neighbor, after) = match others.get(index) {
                    Some(next) => (next.clone(), false),
                    None => (others.last()?.clone(), true),
                };
                let target = self.area.with(|area| {
                    let group = area.group(area.group_of_panel(neighbor.as_str())?)?;
                    let kept: Vec<&PanelId> =
                        group.panels.iter().filter(|p| **p != drag.panel).collect();
                    let at = kept.iter().position(|p| **p == neighbor)? + usize::from(after);
                    Some(DropAt {
                        group: Some(group.node),
                        side: None,
                        index: Some(at),
                        content: bar,
                        edge: None,
                        line,
                    })
                })?;
                target
                    .group
                    .is_some_and(|group| self.may_land(drag, group))
                    .then_some(target)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use nsh_core::geometry::{point, size};

    use super::*;

    fn frame(x: f32, y: f32, w: f32, h: f32) -> Bounds<Points> {
        Bounds {
            origin: point(px(x), px(y)),
            size: size(px(w), px(h)),
        }
    }

    /// A bar at (100, 50), 400 × 24, with tabs a, b and c 80 wide from its
    /// start, 4 apart.
    fn bar_of_three() -> (Bounds<Points>, Vec<(PanelId, Bounds<Points>)>) {
        let bar = frame(100.0, 50.0, 400.0, 24.0);
        let tabs = ["a", "b", "c"]
            .iter()
            .enumerate()
            .map(|(i, p)| {
                (
                    PanelId::from(*p),
                    frame(100.0 + 84.0 * i as f32, 50.0, 80.0, 24.0),
                )
            })
            .collect();
        (bar, tabs)
    }

    /// The line where dragging `panel` over the bar of three at `x` lands.
    fn line_at(panel: &'static str, x: f32) -> (usize, Bounds<Points>) {
        let (bar, tabs) = bar_of_three();
        let (index, others) = slot_at(bar, &tabs, &panel.into(), point(px(x), px(60.0)));
        let frames: Vec<_> = others.iter().map(|(_, b)| *b).collect();
        (index, slot_line(bar, &frames, index, px(2.0)))
    }

    #[test]
    fn the_first_slot_s_line_is_at_the_first_tab_s_start() {
        // c dragged before a: the bar's start, kept inside it.
        assert_eq!(line_at("c", 110.0), (0, frame(100.0, 50.0, 2.0, 24.0)));
        // a dragged before b (where it was): b's start, centered on it.
        assert_eq!(line_at("a", 150.0), (0, frame(183.0, 50.0, 2.0, 24.0)));
    }

    #[test]
    fn a_middle_slot_s_line_is_centered_between_its_tabs() {
        // c dragged between a (ending at 180) and b (starting at 184).
        assert_eq!(line_at("c", 190.0), (1, frame(181.0, 50.0, 2.0, 24.0)));
    }

    #[test]
    fn the_last_slot_s_line_is_at_the_last_tab_s_end() {
        // a dragged past c, which ends at 348.
        assert_eq!(line_at("a", 450.0), (2, frame(347.0, 50.0, 2.0, 24.0)));
    }

    #[test]
    fn a_bar_with_no_other_tab_has_its_line_at_its_start() {
        let bar = frame(0.0, 0.0, 300.0, 24.0);
        assert_eq!(slot_line(bar, &[], 0, px(2.0)), frame(0.0, 0.0, 2.0, 24.0));
    }

    #[test]
    fn a_vertical_bar_s_line_is_horizontal() {
        // A bar 30 wide and 300 tall, tabs 30 × 40 down it, 10 apart.
        let bar = frame(10.0, 100.0, 30.0, 300.0);
        let tabs: Vec<(PanelId, Bounds<Points>)> = ["a", "b", "c"]
            .iter()
            .enumerate()
            .map(|(i, p)| {
                (
                    PanelId::from(*p),
                    frame(10.0, 100.0 + 50.0 * i as f32, 30.0, 40.0),
                )
            })
            .collect();
        let line = |y: f32| {
            let (index, others) = slot_at(bar, &tabs, &"a".into(), point(px(25.0), px(y)));
            let frames: Vec<_> = others.iter().map(|(_, b)| *b).collect();
            (index, slot_line(bar, &frames, index, px(2.0)))
        };
        // Before b (starting at 150), between b (ending at 190) and c
        // (starting at 200), after c (ending at 240).
        assert_eq!(line(120.0), (0, frame(10.0, 149.0, 30.0, 2.0)));
        assert_eq!(line(180.0), (1, frame(10.0, 194.0, 30.0, 2.0)));
        assert_eq!(line(300.0), (2, frame(10.0, 239.0, 30.0, 2.0)));
    }

    #[test]
    fn top_edge_corner_insets_cascade_when_edge_column_is_narrower_than_inset() {
        let w = px(1000.0);
        // Full-width bar gets both insets directly.
        assert_eq!(
            top_edge_corner_insets(px(0.0), w, w, px(78.0), px(138.0)),
            (px(78.0), px(138.0))
        );
        // Two equal columns on Windows (`right_inset = 138`): only right column pads.
        assert_eq!(
            top_edge_corner_insets(px(0.0), px(500.0), w, px(0.0), px(138.0)),
            (px(0.0), px(0.0))
        );
        assert_eq!(
            top_edge_corner_insets(px(500.0), px(500.0), w, px(0.0), px(138.0)),
            (px(0.0), px(138.0))
        );
        // Rightmost column dragged narrower than `right_inset` (100 < 138):
        // rightmost column pads its full 100pt and the column to its left picks up 38pt!
        assert_eq!(
            top_edge_corner_insets(px(900.0), px(100.0), w, px(0.0), px(138.0)),
            (px(0.0), px(100.0))
        );
        assert_eq!(
            top_edge_corner_insets(px(400.0), px(500.0), w, px(0.0), px(138.0)),
            (px(0.0), px(38.0))
        );
        // Leftmost column dragged narrower than macOS `left_inset` (50 < 78):
        // leftmost column pads 50pt and the adjacent column picks up 28pt!
        assert_eq!(
            top_edge_corner_insets(px(0.0), px(50.0), w, px(78.0), px(0.0)),
            (px(50.0), px(0.0))
        );
        assert_eq!(
            top_edge_corner_insets(px(50.0), px(950.0), w, px(78.0), px(0.0)),
            (px(28.0), px(0.0))
        );
        // Zero / unmeasured width yields zero padding.
        assert_eq!(
            top_edge_corner_insets(px(0.0), px(0.0), w, px(78.0), px(138.0)),
            (px(0.0), px(0.0))
        );
    }
}

//! Headless integration tests for `DockArea` floating windows (native & inline
//! fake windows), Option A tear-off, multi-`<DockArea group>` cross-area
//! transfers, `<DockScope>` + `<DockTabBar>` (`inline` and `keepPrimary`),
//! titlebar drag-to-redock with `Alt`/`Ctrl` suppression, and panel state
//! preservation across dock -> float -> dock round-trips.

use nsh_base::{
    TitleBar,
    dock::{
        DockArea, DockAreaApi, DockAreaLayout, DockBackTarget, DockDropIndicator, DockFloatOptions,
        DockFloating, DockFloatingMode, DockFloatingOptions, DockFloatingWindow,
        DockFloatingWindowInfo, DockFloatingWindowOptions, DockLayout, DockNode, DockPanel,
        DockPanelOptions, DockPlacement, DockTab, DockTabBarSplitBehavior, DockTitleBarOptions,
        PanelId, dock_area, dock_scope, dock_tab_bar,
    },
    title_bar,
};
use nsh_core::{
    Command, EventKind, EventPayload, NodeId, PointerType, ROOT_ID, Size, TouchEvent, TouchPhase,
    TouchPoint,
    desktop::{
        DesktopCommand, DragPhase, OpenWindow, WindowAttributes, WindowCloseCause, WindowEvent,
        WindowLevel, WindowMode,
    },
    element::Root,
    geometry::{Axis, Bounds, Point, point, size},
    keymap::Modifiers,
    platform::{Idiom, Os},
    prelude::*,
};
use nsh_engine::EngineConfig;
use nsh_testing::{DragOptions, Headless};

fn node_text(node: &DockNode) -> String {
    match node {
        DockNode::Split { axis, children, .. } => {
            let axis = if *axis == Axis::Horizontal { "h" } else { "v" };
            let kids: Vec<String> = children.iter().map(node_text).collect();
            format!("{axis}({})", kids.join(" "))
        }
        DockNode::Tabs {
            panels,
            active_index,
            ..
        } => {
            let tabs: Vec<String> = panels
                .iter()
                .enumerate()
                .map(|(ix, p)| {
                    if ix == *active_index {
                        format!("*{p}")
                    } else {
                        p.to_string()
                    }
                })
                .collect();
            format!("[{}]", tabs.join(" "))
        }
    }
}

fn layout_summary(layout: &DockAreaLayout) -> String {
    let mut out = format!("Center={}", node_text(&layout.center));
    let floats: Vec<String> = layout
        .floating()
        .iter()
        .map(|f| {
            let id = f.id.as_deref().unwrap_or("?");
            let mode = f.mode.map(|m| format!("{m:?}")).unwrap_or_default();
            format!("{id}:{}:{mode}", node_text(&f.layout))
        })
        .collect();
    if !floats.is_empty() {
        out.push_str(&format!(" Float={}", floats.join(",")));
    }
    out
}

fn start_web(root: nsh_core::element::Root, width: f32, height: f32) -> Headless {
    let mut config = EngineConfig {
        viewport: Size::new(px(width), px(height)),
        ..EngineConfig::new(root)
    };
    config.environment.os = Os::Web;
    config.environment.idiom = Idiom::Desktop;
    let mut app = Headless::start(config).expect("engine starts");
    app.wait_for("Tab a").unwrap();
    app
}

fn start_desktop(root: nsh_core::element::Root, width: f32, height: f32) -> Headless {
    let mut config = EngineConfig {
        viewport: Size::new(px(width), px(height)),
        ..EngineConfig::new(root)
    };
    config.environment.os = Os::Windows;
    config.environment.idiom = Idiom::Desktop;
    let mut app = Headless::start(config).expect("engine starts");
    app.wait_for("Tab a").unwrap();
    app
}

fn bounds_of(app: &Headless, test_id: &str) -> Bounds<Points> {
    app.screen()
        .layout_nodes()
        .into_iter()
        .find(|n| n.test_id.as_deref() == Some(test_id))
        .unwrap_or_else(|| panic!("missing test_id `{test_id}`"))
        .bounds
}

fn has_test_id(app: &Headless, test_id: &str) -> bool {
    app.screen()
        .layout_nodes()
        .into_iter()
        .any(|n| n.test_id.as_deref() == Some(test_id))
}

fn drag_with_modifiers(
    app: &mut Headless,
    selector: &str,
    from: Point<Points>,
    to: Point<Points>,
    modifiers: Modifiers,
) {
    let target = app.screen().id(selector).unwrap_or(ROOT_ID);
    let send = |app: &mut Headless, phase: TouchPhase, pt: Point<Points>, ts: f64| {
        let payload = EventPayload::Touch(Box::new(TouchEvent {
            phase,
            timestamp: ts,
            window_id: None,
            points: vec![TouchPoint {
                id: 1,
                target,
                path: if phase == TouchPhase::Start {
                    vec![target]
                } else {
                    Vec::new()
                },
                page: pt,
                location: point(px(4.0), px(4.0)),
                changed: true,
                pointer_type: PointerType::Mouse,
                pressure: 0.5,
                tilt_x: 0.0,
                tilt_y: 0.0,
                coalesced: Vec::new(),
                eraser: false,
                barrel: false,
                screen: None,
            }],
            modifiers,
            activated: None,
        }));
        app.engine()
            .control()
            .dispatch_event(ROOT_ID, EventKind::Touch, payload);
        app.wait(std::time::Duration::from_millis(16)).unwrap();
    };
    send(app, TouchPhase::Start, from, 0.0);
    let steps = 8;
    for i in 1..=steps {
        let t = i as f32 / steps as f32;
        let pt = point(
            px(from.x.0 + (to.x.0 - from.x.0) * t),
            px(from.y.0 + (to.y.0 - from.y.0) * t),
        );
        send(app, TouchPhase::Move, pt, (i as f64) * 16.0);
    }
    send(app, TouchPhase::End, to, ((steps + 1) as f64) * 16.0);
}

// --- 1. Inline Fake Windows: tear-off, move+clamp, 8-way resize, z-order,
//        maximize/restore, tab drag back, header drag back with/without Alt ---

#[derive(Clone, PartialEq, Props)]
struct InlineFloatingProps {
    layout: DockAreaLayout,
    area_w: f32,
    area_h: f32,
    panels: Vec<DockPanelOptions>,
    window_drag_redock: bool,
}

#[component]
fn InlineFloatingApp(props: InlineFloatingProps) -> impl IntoElement {
    let layout = signal(props.layout.clone());
    let removed = signal(Vec::<String>::new());
    // Per-panel state keyed by panel id, cleared ONLY when `onPanelRemove` fires
    // (mirroring JS `RenderSlot` lifecycle where panels stay mounted until removed).
    let counts = signal(std::collections::BTreeMap::<String, u32>::new());
    let area = component_ref::<DockArea>();
    let panels = props.panels.clone();
    let (area_w, area_h) = (props.area_w, props.area_h);

    let float_opts = DockFloating::Options(
        DockFloatingOptions::enabled()
            .with_mode(DockFloatingMode::Inline)
            .with_default_size(size(px(320.0), px(220.0)))
            .with_min_size(size(px(200.0), px(140.0)))
            .with_window_drag_redock(props.window_drag_redock),
    );

    let btn = move |id: &str, f: Box<dyn Fn(&DockAreaApi)>| {
        view()
            .test_id(id)
            .w(px(20.0))
            .h(px(20.0))
            .on_press(move || {
                if let Some(api) = area.api::<DockAreaApi>() {
                    f(&api);
                }
            })
    };

    view()
        .flex_col()
        .child(
            view().w(px(area_w)).h(px(area_h)).child(
                dock_area()
                    .layout(move || layout.get())
                    .panels(panels)
                    .floating(float_opts)
                    .tab_bar_class("flex-row h-6")
                    .render_tab(|tab: &DockTab| {
                        view()
                            .test_id(&format!("tab-{}", tab.panel))
                            .w(px(80.0))
                            .h(px(24.0))
                            .child(text(format!("Tab {}", tab.panel)))
                    })
                    .render_panel(move |panel: &DockPanel| {
                        let id = panel.id.to_string();
                        let inc_id = id.clone();
                        let read_id = id.clone();
                        view()
                            .flex_1()
                            .flex_col()
                            .child(text(format!("Panel {id}")))
                            .child(
                                view()
                                    .test_id(&format!("inc-{id}"))
                                    .w(px(40.0))
                                    .h(px(20.0))
                                    .on_press(move || {
                                        counts.update(|m| {
                                            *m.entry(inc_id.clone()).or_insert(0) += 1;
                                        });
                                    })
                                    .child(text(move || {
                                        let v =
                                            counts.with(|m| m.get(&read_id).copied().unwrap_or(0));
                                        format!("Count {read_id}={v}")
                                    })),
                            )
                    })
                    .render_drop_indicator(|drop: &DockDropIndicator| {
                        view()
                            .test_id("drop-indicator")
                            .flex_1()
                            .child(text(format!("Drop {:?}", drop.side)))
                    })
                    .on_layout_change(move |next: &DockAreaLayout| layout.set(next.clone()))
                    .on_panel_remove(move |panel: &PanelId| {
                        counts.update(|m| {
                            m.remove(panel.as_str());
                        });
                        removed.update(|v| v.push(panel.to_string()));
                    })
                    .component_ref(&area)
                    .size_full(),
            ),
        )
        .child(text(move || {
            format!("State {}", layout_summary(&layout.get()))
        }))
        .child(text(move || {
            let r = removed.get();
            if r.is_empty() {
                "Removed none".to_owned()
            } else {
                format!("Removed {}", r.join(","))
            }
        }))
        .child(
            view()
                .flex_row()
                .child(btn(
                    "float-b",
                    Box::new(|api| {
                        let mut opts = DockFloatOptions::default();
                        opts.bounds = Some(Bounds::new(
                            point(px(240.0), px(120.0)),
                            size(px(320.0), px(220.0)),
                        ));
                        api.float_panel("b".into(), Some(opts));
                    }),
                ))
                .child(btn(
                    "float-c",
                    Box::new(|api| {
                        let mut opts = DockFloatOptions::default();
                        opts.bounds = Some(Bounds::new(
                            point(px(280.0), px(150.0)),
                            size(px(320.0), px(220.0)),
                        ));
                        api.float_panel("c".into(), Some(opts));
                    }),
                ))
                .child(btn(
                    "dock-f1",
                    Box::new(|api| api.dock_window("float-1".into(), None)),
                ))
                .child(btn(
                    "max-f1",
                    Box::new(|api| api.toggle_floating_maximize("float-1".into())),
                ))
                .child(btn(
                    "close-f2",
                    Box::new(|api| api.close_floating_window("float-2".into())),
                ))
                .child(btn(
                    "focus-f1",
                    Box::new(|api| api.focus_floating_window("float-1".into())),
                )),
        )
}

#[test]
fn inline_tear_off_drag_materializes_floating_window_without_panel_remove() {
    let layout = DockAreaLayout::new(
        DockLayout::h_split().child(DockLayout::tabs().panel("a").panel("b"), None),
    );
    // Area is 600x400 inside a 900x600 viewport so dragging to x=720 exits area past 28pt threshold.
    let mut app = start_web(
        nsh_testing::windowed_root_with::<InlineFloatingApp>(move || InlineFloatingProps {
            layout: layout.clone(),
            area_w: 600.0,
            area_h: 400.0,
            panels: Vec::new(),
            window_drag_redock: false,
        }),
        900.0,
        600.0,
    );

    // Drag tab `b` (at x~120, y~12) outside the 600px dock area to (720, 200).
    let tab_b = bounds_of(&app, "tab-b").center();
    app.drag(
        "id:tab-b",
        point(px(720.0) - tab_b.x, px(200.0) - tab_b.y),
        DragOptions::default(),
    )
    .unwrap();

    app.wait_for("text:State Center=h([*a]) Float=float-1:[*b]:Normal")
        .unwrap();
    app.wait_for("text:Removed none").unwrap();
    assert!(has_test_id(&app, "floating-window-float-1"));
}

#[test]
fn inline_fake_window_resize_maximize_z_order_and_header_redock_with_alt_suppression() {
    let layout = DockAreaLayout::new(
        DockLayout::h_split().child(DockLayout::tabs().panel("a").panel("b").panel("c"), None),
    );
    let mut app = start_web(
        nsh_testing::windowed_root_with::<InlineFloatingApp>(move || InlineFloatingProps {
            layout: layout.clone(),
            area_w: 800.0,
            area_h: 500.0,
            panels: Vec::new(),
            window_drag_redock: true,
        }),
        900.0,
        700.0,
    );

    // Float b -> float-1 at (240, 120) 320x220.
    app.press("id:float-b").unwrap();
    app.wait_for("text:State Center=h([*a c]) Float=float-1:[*b]:Normal")
        .unwrap();

    // 1. 8-way resize SE by (+60, +40) -> 380x260.
    app.drag(
        "id:floating-resize-se-float-1",
        point(px(60.0), px(40.0)),
        DragOptions::default(),
    )
    .unwrap();
    let resized = bounds_of(&app, "floating-window-float-1");
    assert!(
        (resized.size.width.0 - 380.0).abs() <= 4.0 && (resized.size.height.0 - 260.0).abs() <= 4.0,
        "expected ~380x260 after SE resize, got {:?}",
        resized.size
    );

    // 2. Maximize fills 800x500; toggling again restores ~380x260.
    app.press("id:max-f1").unwrap();
    app.wait_for("text:State Center=h([*a c]) Float=float-1:[*b]:Maximized")
        .unwrap();
    let maxed = bounds_of(&app, "floating-window-float-1");
    assert_eq!(maxed.size, size(px(800.0), px(500.0)));

    app.press("id:max-f1").unwrap();
    app.wait_for("text:State Center=h([*a c]) Float=float-1:[*b]:Normal")
        .unwrap();
    let restored = bounds_of(&app, "floating-window-float-1");
    assert!(
        (restored.size.width.0 - 380.0).abs() <= 4.0,
        "expected restored width ~380, got {:?}",
        restored.size
    );

    // 3. Float c -> float-2 (now on top of float-1). Focus float-1 raises it above float-2
    //    so pressing where float-2 sits is covered by float-1!
    app.press("id:float-c").unwrap();
    app.wait_for("text:State Center=h([*a]) Float=float-1:[*b]:Normal,float-2:[*c]:Normal")
        .unwrap();
    app.press("id:focus-f1").unwrap();
    assert!(
        app.press("id:floating-close-float-2").is_err(),
        "focusing float-1 should raise it above float-2 in z-order"
    );
    // Close float-2 via API -> reports panel `c` removed.
    app.press("id:close-f2").unwrap();
    app.wait_for("text:Removed c").unwrap();

    // 4. Drag float-1's header over center WITH Alt held -> moves window, suppresses snapping!
    let before_alt = bounds_of(&app, "floating-window-float-1").origin;
    let header_center = bounds_of(&app, "floating-header-float-1").center();
    drag_with_modifiers(
        &mut app,
        "id:floating-header-float-1",
        header_center,
        point(header_center.x - px(80.0), header_center.y + px(80.0)),
        Modifiers {
            alt: true,
            ..Modifiers::default()
        },
    );
    app.wait_for("text:State Center=h([*a]) Float=float-1:[*b]:Normal")
        .unwrap();
    let after_alt = bounds_of(&app, "floating-window-float-1").origin;
    assert_ne!(
        after_alt, before_alt,
        "Alt-drag should move the inline floating window without snapping"
    );

    // 5. Drag float-1's header over center WITHOUT Alt -> snaps & re-docks into center!
    let header_center = bounds_of(&app, "floating-header-float-1").center();
    app.drag(
        "id:floating-header-float-1",
        point(px(400.0) - header_center.x, px(250.0) - header_center.y),
        DragOptions::default(),
    )
    .unwrap();
    app.wait_for("text:State Center=h([a *b])").unwrap();
    assert!(!has_test_id(&app, "floating-window-float-1"));
}

#[test]
fn inline_panel_state_survives_dock_float_dock_round_trip() {
    let layout = DockAreaLayout::new(
        DockLayout::h_split().child(DockLayout::tabs().panel("a").panel("b"), None),
    );
    let mut app = start_web(
        nsh_testing::windowed_root_with::<InlineFloatingApp>(move || InlineFloatingProps {
            layout: layout.clone(),
            area_w: 800.0,
            area_h: 500.0,
            panels: Vec::new(),
            window_drag_redock: false,
        }),
        900.0,
        700.0,
    );

    // Select tab b and increment its local signal counter twice.
    app.press("id:tab-b").unwrap();
    app.wait_for("text:Count b=0").unwrap();
    app.press("id:inc-b").unwrap();
    app.press("id:inc-b").unwrap();
    app.wait_for("text:Count b=2").unwrap();

    // Float b -> counter must stay at 2 (zero unmount, zero panel remove).
    app.press("id:float-b").unwrap();
    app.wait_for("text:State Center=h([*a]) Float=float-1:[*b]:Normal")
        .unwrap();
    app.wait_for("text:Count b=2").unwrap();
    app.wait_for("text:Removed none").unwrap();

    // Dock float-1 back -> counter must still be 2!
    app.press("id:dock-f1").unwrap();
    app.wait_for("text:State Center=h([a *b])").unwrap();
    app.wait_for("text:Count b=2").unwrap();
    app.wait_for("text:Removed none").unwrap();
}

// --- 2. Multi-<DockArea group="ws"> Cross-Area Transfer ---------------------

#[component]
fn TwoGroupedAreas() -> impl IntoElement {
    let left_layout = signal(DockAreaLayout::new(
        DockLayout::h_split().child(DockLayout::tabs().panel("a").panel("b"), None),
    ));
    let right_layout = signal(DockAreaLayout::new(
        DockLayout::h_split().child(DockLayout::tabs().panel("x"), None),
    ));
    let left_removed = signal(String::from("none"));

    view()
        .flex_col()
        .child(
            view()
                .flex_row()
                .w(px(800.0))
                .h(px(300.0))
                .child(
                    view().w(px(400.0)).h(px(300.0)).child(
                        dock_area()
                            .group("ws")
                            .compact(Some(false))
                            .layout(move || left_layout.get())
                            .tab_bar_class("flex-row h-6")
                            .render_tab(|tab: &DockTab| {
                                view()
                                    .test_id(&format!("tab-{}", tab.panel))
                                    .w(px(80.0))
                                    .h(px(24.0))
                                    .child(text(format!("Tab {}", tab.panel)))
                            })
                            .render_panel(|p: &DockPanel| {
                                view().flex_1().child(text(format!("Panel {}", p.id)))
                            })
                            .on_layout_change(move |n: &DockAreaLayout| left_layout.set(n.clone()))
                            .on_panel_remove(move |p: &PanelId| left_removed.set(p.to_string()))
                            .size_full(),
                    ),
                )
                .child(
                    view().w(px(400.0)).h(px(300.0)).child(
                        dock_area()
                            .group("ws")
                            .compact(Some(false))
                            .layout(move || right_layout.get())
                            .tab_bar_class("flex-row h-6")
                            .render_tab(|tab: &DockTab| {
                                view()
                                    .test_id(&format!("tab-{}", tab.panel))
                                    .w(px(80.0))
                                    .h(px(24.0))
                                    .child(text(format!("Tab {}", tab.panel)))
                            })
                            .render_panel(|p: &DockPanel| {
                                view().flex_1().child(text(format!("Panel {}", p.id)))
                            })
                            .on_layout_change(move |n: &DockAreaLayout| right_layout.set(n.clone()))
                            .size_full(),
                    ),
                ),
        )
        .child(text(move || {
            format!(
                "Left={} Right={} LeftRemoved={}",
                node_text(&left_layout.get().center),
                node_text(&right_layout.get().center),
                left_removed.get()
            )
        }))
}

#[test]
fn multi_dock_area_group_transfers_tab_across_areas() {
    let mut app = start_web(
        nsh_testing::windowed_root::<TwoGroupedAreas>(),
        800.0,
        400.0,
    );
    let tab_b = bounds_of(&app, "tab-b").center();
    // Drag tab `b` from the left DockArea into the center of the right DockArea (x=600, y=150).
    app.drag(
        "id:tab-b",
        point(px(600.0) - tab_b.x, px(150.0) - tab_b.y),
        DragOptions::default(),
    )
    .unwrap();

    app.wait_for("text:Left=h([*a]) Right=h([x *b]) LeftRemoved=b")
        .unwrap();
}

// --- 3. <DockScope> + <DockTabBar> (whenSplit="inline" & "keepPrimary") -----

#[derive(Clone, PartialEq, Props)]
struct TitleBarTabsProps {
    when_split: DockTabBarSplitBehavior,
}

#[component]
fn TitleBarTabsApp(props: TitleBarTabsProps) -> impl IntoElement {
    let layout = signal(DockAreaLayout::new(
        DockLayout::h_split().child(DockLayout::tabs().panel("a").panel("b"), None),
    ));
    let area = component_ref::<DockArea>();
    let when_split = props.when_split;

    let btn = move |id: &str, f: Box<dyn Fn(&DockAreaApi)>| {
        view()
            .test_id(id)
            .w(px(20.0))
            .h(px(20.0))
            .on_press(move || {
                if let Some(api) = area.api::<DockAreaApi>() {
                    f(&api);
                }
            })
    };

    view().w(px(800.0)).h(px(600.0)).flex_col().child(
        dock_scope()
            .child(
                title_bar().test_id("titlebar").h(px(32.0)).child(
                    dock_tab_bar()
                        .test_id("external-tabbar")
                        .when_split(when_split)
                        .h(px(32.0)),
                ),
            )
            .child(
                dock_area()
                    .layout(move || layout.get())
                    .tab_bar_class("flex-row h-6")
                    .render_tab(|tab: &DockTab| {
                        view()
                            .test_id(&format!("tab-{}", tab.panel))
                            .w(px(80.0))
                            .h(px(24.0))
                            .child(text(format!("Tab {}", tab.panel)))
                    })
                    .render_panel(|p: &DockPanel| {
                        view().flex_1().child(text(format!("Panel {}", p.id)))
                    })
                    .on_layout_change(move |n: &DockAreaLayout| layout.set(n.clone()))
                    .component_ref(&area)
                    .flex_1(),
            )
            .child(text(move || {
                format!("Layout {}", node_text(&layout.get().center))
            }))
            .child(
                view()
                    .flex_row()
                    .child(btn(
                        "split-b",
                        Box::new(|api| {
                            if let Some(g) = api.group_of("a".into()) {
                                api.split_at(g, "b".into(), Placement::Right);
                            }
                        }),
                    ))
                    .child(btn(
                        "merge-b",
                        Box::new(|api| {
                            if let Some(g) = api.group_of("a".into()) {
                                let mut target = nsh_base::dock::DockTarget::default();
                                target.group = g;
                                api.move_panel("b".into(), target);
                            }
                        }),
                    )),
            ),
    )
}

#[test]
fn dock_tab_bar_inline_hides_inline_bar_on_single_group_and_collapses_on_split() {
    let mut app = start_web(
        nsh_testing::windowed_root_with::<TitleBarTabsApp>(|| TitleBarTabsProps {
            when_split: DockTabBarSplitBehavior::Inline,
        }),
        800.0,
        600.0,
    );

    // Single center group: tabs are projected inside the titlebar (y < 32),
    // and DockArea hides the inline tab bar (only 1 tab-a node in tree).
    let tab_a = bounds_of(&app, "tab-a");
    assert!(
        tab_a.origin.y < px(32.0),
        "tab-a should be projected inside titlebar (y < 32), got {:?}",
        tab_a
    );
    let tab_a_count = app
        .screen()
        .layout_nodes()
        .into_iter()
        .filter(|n| n.test_id.as_deref() == Some("tab-a"))
        .count();
    assert_eq!(tab_a_count, 1, "no duplicate inline tab bar");

    // Split into 2 center groups -> external tab bar collapses, both groups show inline bars (y >= 32).
    app.press("id:split-b").unwrap();
    app.wait_for("text:Layout h([*a] [*b])").unwrap();
    let tab_a_split = bounds_of(&app, "tab-a");
    let tab_b_split = bounds_of(&app, "tab-b");
    assert!(
        tab_a_split.origin.y >= px(32.0) && tab_b_split.origin.y >= px(32.0),
        "both tabs should render inline below titlebar on split: a={tab_a_split:?}, b={tab_b_split:?}"
    );

    // Merge back to 1 group -> tabs project back into the titlebar (y < 32)!
    app.press("id:merge-b").unwrap();
    app.wait_for("text:Layout h([a *b])").unwrap();
    let tab_a_merged = bounds_of(&app, "tab-a");
    assert!(
        tab_a_merged.origin.y < px(32.0),
        "tab-a should project back into titlebar after merge, got {:?}",
        tab_a_merged
    );
}

#[test]
fn dock_tab_bar_keep_primary_keeps_first_group_projected_on_split() {
    let mut app = start_web(
        nsh_testing::windowed_root_with::<TitleBarTabsApp>(|| TitleBarTabsProps {
            when_split: DockTabBarSplitBehavior::KeepPrimary,
        }),
        800.0,
        600.0,
    );

    app.press("id:split-b").unwrap();
    app.wait_for("text:Layout h([*a] [*b])").unwrap();

    // Primary group (`a`) stays in the external titlebar (y < 32); second group (`b`) renders inline (y >= 32).
    let tab_a = bounds_of(&app, "tab-a");
    let tab_b = bounds_of(&app, "tab-b");
    assert!(
        tab_a.origin.y < px(32.0),
        "primary group tab-a stays in titlebar: {tab_a:?}"
    );
    assert!(
        tab_b.origin.y >= px(32.0),
        "secondary group tab-b renders inline: {tab_b:?}"
    );
}

#[component]
fn DynamicDockScopeApp() -> impl IntoElement {
    let layout = signal(DockAreaLayout::new(
        DockLayout::h_split().child(DockLayout::tabs().panel("a").panel("b"), None),
    ));
    let dock_id = signal(SharedString::new_static("main"));
    let when_split = signal(DockTabBarSplitBehavior::Inline);
    let show_bar = signal(true);

    view().w(px(800.0)).h(px(600.0)).flex_col().child(
        dock_scope()
            .dock_id(move || Some(dock_id.get()))
            .child(title_bar().test_id("titlebar").h(px(32.0)).child(when(
                move || show_bar.get(),
                move || {
                    dock_tab_bar()
                        .test_id("external-tabbar")
                        .dock_id(move || Some(dock_id.get()))
                        .when_split(move || when_split.get())
                        .h(px(32.0))
                },
            )))
            .child(
                dock_area()
                    .dock_id(move || Some(dock_id.get()))
                    .layout(move || layout.get())
                    .tab_bar_class("flex-row h-6")
                    .render_tab(|tab: &DockTab| {
                        view()
                            .test_id(&format!("tab-{}", tab.panel))
                            .w(px(80.0))
                            .h(px(24.0))
                            .child(text(format!("Tab {}", tab.panel)))
                    })
                    .render_panel(|p: &DockPanel| {
                        view().flex_1().child(text(format!("Panel {}", p.id)))
                    })
                    .on_layout_change(move |n: &DockAreaLayout| layout.set(n.clone()))
                    .flex_1(),
            )
            .child(text(move || {
                format!(
                    "Mode {}:{:?}:{}",
                    dock_id.get(),
                    when_split.get(),
                    show_bar.get()
                )
            }))
            .child(
                view()
                    .flex_row()
                    .child(
                        view()
                            .test_id("toggle-split-mode")
                            .w(px(20.0))
                            .h(px(20.0))
                            .on_press(move || {
                                when_split.update(|m| {
                                    *m = match *m {
                                        DockTabBarSplitBehavior::Inline => {
                                            DockTabBarSplitBehavior::KeepPrimary
                                        }
                                        DockTabBarSplitBehavior::KeepPrimary => {
                                            DockTabBarSplitBehavior::Inline
                                        }
                                    };
                                });
                            }),
                    )
                    .child(
                        view()
                            .test_id("switch-dock-id")
                            .w(px(20.0))
                            .h(px(20.0))
                            .on_press(move || {
                                dock_id.update(|id| {
                                    *id = if id.as_str() == "main" {
                                        SharedString::new_static("alt")
                                    } else {
                                        SharedString::new_static("main")
                                    };
                                });
                            }),
                    )
                    .child(
                        view()
                            .test_id("toggle-bar")
                            .w(px(20.0))
                            .h(px(20.0))
                            .on_press(move || show_bar.update(|s| *s = !*s)),
                    ),
            ),
    )
}

#[test]
fn dock_scope_registry_survives_tab_bar_and_area_effect_reruns() {
    let mut app = start_web(
        nsh_testing::windowed_root::<DynamicDockScopeApp>(),
        800.0,
        600.0,
    );
    assert!(
        bounds_of(&app, "tab-a").origin.y < px(32.0),
        "initially projected into titlebar"
    );

    // 1. Re-run DockTabBar's effect/computed by toggling `whenSplit`.
    app.press("id:toggle-split-mode").unwrap();
    app.wait_for("text:Mode main:KeepPrimary:true").unwrap();
    assert!(
        bounds_of(&app, "tab-a").origin.y < px(32.0),
        "still projected after whenSplit re-run"
    );

    // 2. Re-run BOTH DockTabBar and DockArea registration effects by switching `dockId`
    //    to a new id and back again (previously panicked with disposed Signal owner!).
    app.press("id:switch-dock-id").unwrap();
    app.wait_for("text:Mode alt:KeepPrimary:true").unwrap();
    assert!(
        bounds_of(&app, "tab-a").origin.y < px(32.0),
        "projected under switched dockId `alt`"
    );

    app.press("id:switch-dock-id").unwrap();
    app.wait_for("text:Mode main:KeepPrimary:true").unwrap();
    assert!(
        bounds_of(&app, "tab-a").origin.y < px(32.0),
        "projected back under `main`"
    );

    // 3. Unmount DockTabBar -> inline tab bar restores; remount -> projects back into titlebar!
    app.press("id:toggle-bar").unwrap();
    app.wait_for("text:Mode main:KeepPrimary:false").unwrap();
    assert!(
        bounds_of(&app, "tab-a").origin.y >= px(32.0),
        "inline tab bar restored when DockTabBar unmounts"
    );

    app.press("id:toggle-bar").unwrap();
    app.wait_for("text:Mode main:KeepPrimary:true").unwrap();
    assert!(
        bounds_of(&app, "tab-a").origin.y < px(32.0),
        "projected back into titlebar when DockTabBar remounts"
    );
}

#[component]
fn UnmountableDockScopeApp() -> impl IntoElement {
    let mounted = signal(true);
    let layout = signal(DockAreaLayout::new(
        DockLayout::h_split().child(DockLayout::tabs().panel("a").panel("b"), None),
    ));

    view()
        .w(px(800.0))
        .h(px(600.0))
        .flex_col()
        .child(when(
            move || mounted.get(),
            move || {
                dock_scope()
                    .child(
                        title_bar()
                            .test_id("titlebar")
                            .h(px(32.0))
                            .child(dock_tab_bar().test_id("external-tabbar").h(px(32.0))),
                    )
                    .child(
                        dock_area()
                            .layout(move || layout.get())
                            .tab_bar_class("flex-row h-6")
                            .render_tab(|tab: &DockTab| {
                                view()
                                    .test_id(&format!("tab-{}", tab.panel))
                                    .w(px(80.0))
                                    .h(px(24.0))
                                    .child(text(format!("Tab {}", tab.panel)))
                            })
                            .render_panel(|p: &DockPanel| {
                                view().flex_1().child(text(format!("Panel {}", p.id)))
                            })
                            .on_layout_change(move |n: &DockAreaLayout| layout.set(n.clone()))
                            .flex_1(),
                    )
            },
        ))
        .child(text(move || {
            if mounted.get() {
                "Scope mounted"
            } else {
                "Scope unmounted"
            }
        }))
        .child(
            view()
                .test_id("toggle-scope")
                .w(px(40.0))
                .h(px(20.0))
                .on_press(move || mounted.update(|m| *m = !*m)),
        )
}

#[test]
fn unmounting_dock_scope_with_tab_bar_and_area_does_not_panic() {
    let mut app = start_web(
        nsh_testing::windowed_root::<UnmountableDockScopeApp>(),
        800.0,
        600.0,
    );
    assert!(
        bounds_of(&app, "tab-a").origin.y < px(32.0),
        "projected before unmount"
    );

    // Unmount entire `<DockScope>` + `<DockTabBar>` + `<DockArea>` subtree:
    // `DockArea`'s owner disposes `self.refs` before `<DockTabBar>`'s cleanup runs.
    app.press("id:toggle-scope").unwrap();
    app.wait_for("text:Scope unmounted").unwrap();

    // Remount cleanly and verify projection works again.
    app.press("id:toggle-scope").unwrap();
    app.wait_for("text:Scope mounted").unwrap();
    app.wait_for("Tab a").unwrap();
    assert!(
        bounds_of(&app, "tab-a").origin.y < px(32.0),
        "projected again after remount"
    );
}

// --- 4. Native Desktop Floating Window + MoveDrag (with/without Alt) --------

#[derive(Clone, PartialEq, Props)]
struct NativeDesktopFloatingProps {
    window_drag_redock: bool,
}

#[component]
fn NativeDesktopFloatingApp(props: NativeDesktopFloatingProps) -> impl IntoElement {
    let layout = signal(DockAreaLayout::new(
        DockLayout::h_split().child(DockLayout::tabs().panel("a").panel("b"), None),
    ));
    let area = component_ref::<DockArea>();
    let float_opts = if props.window_drag_redock {
        DockFloating::Options(DockFloatingOptions::enabled().with_window_drag_redock(true))
    } else {
        DockFloating::Bool(true)
    };

    nsh_core::element::desktop::window()
        .id("main")
        .default_size(size(px(800.0), px(600.0)))
        .default_position(nsh_core::desktop::WindowPosition::At(point(
            px(0.0),
            px(0.0),
        )))
        .content(move || {
            view()
                .w(px(800.0))
                .h(px(600.0))
                .flex_col()
                .child(
                    dock_area()
                        .layout(move || layout.get())
                        .floating(float_opts.clone())
                        .tab_bar_class("flex-row h-6")
                        .render_floating_header(|win: &DockFloatingWindowInfo| {
                            view()
                                .flex_row()
                                .h(px(32.0))
                                .child(dock_tab_bar().window(win.id.clone()))
                        })
                        .render_tab(|tab: &DockTab| {
                            view()
                                .test_id(&format!("tab-{}", tab.panel))
                                .w(px(80.0))
                                .h(px(24.0))
                                .child(text(format!("Tab {}", tab.panel)))
                        })
                        .render_panel(|p: &DockPanel| {
                            view().flex_1().child(text(format!("Panel {}", p.id)))
                        })
                        .on_layout_change(move |n: &DockAreaLayout| layout.set(n.clone()))
                        .component_ref(&area)
                        .flex_1(),
                )
                .child(text(move || {
                    format!("State {}", layout_summary(&layout.get()))
                }))
                .child(
                    view()
                        .test_id("float-b")
                        .w(px(20.0))
                        .h(px(20.0))
                        .on_press(move || {
                            if let Some(api) = area.api::<DockAreaApi>() {
                                let mut opts = DockFloatOptions::default();
                                opts.bounds = Some(Bounds::new(
                                    point(px(900.0), px(100.0)),
                                    size(px(320.0), px(240.0)),
                                ));
                                api.float_panel("b".into(), Some(opts));
                            }
                        }),
                )
        })
}

#[test]
fn native_desktop_floating_window_redocks_on_move_drag_and_alt_suppresses() {
    let mut app = start_desktop(
        Root::new::<NativeDesktopFloatingApp>(|| NativeDesktopFloatingProps {
            window_drag_redock: true,
        }),
        800.0,
        600.0,
    );
    app.press("id:float-b").unwrap();
    app.wait_for("text:State Center=h([*a]) Float=float-1:[*b]:Normal")
        .unwrap();

    // Find the opened native floating window id ("dock-floating-<area_id>-float-1").
    let float_win_id = app
        .window_ids()
        .unwrap()
        .into_iter()
        .find(|id| id.ends_with("-float-1"))
        .expect("native floating window opened");

    let start_bounds = Bounds::new(point(px(900.0), px(100.0)), size(px(320.0), px(240.0)));
    let over_center = point(px(400.0), px(300.0));
    let moved_bounds = Bounds::new(point(px(240.0), px(284.0)), size(px(320.0), px(240.0)));

    // 1. MoveDrag over main center WITH Alt held -> suppresses re-dock!
    let alt = Modifiers {
        alt: true,
        ..Modifiers::default()
    };
    app.window_move_drag(
        &float_win_id,
        DragPhase::Start,
        point(px(950.0), px(116.0)),
        start_bounds,
        alt,
    )
    .unwrap();
    app.window_move_drag(
        &float_win_id,
        DragPhase::Move,
        over_center,
        moved_bounds,
        alt,
    )
    .unwrap();
    app.window_move_drag(
        &float_win_id,
        DragPhase::End,
        over_center,
        moved_bounds,
        alt,
    )
    .unwrap();
    app.wait_for("text:State Center=h([*a]) Float=float-1:[*b]:Normal")
        .unwrap();

    // 2. MoveDrag over main center WITHOUT Alt -> re-docks into main center!
    let none = Modifiers::default();
    app.window_move_drag(
        &float_win_id,
        DragPhase::Start,
        point(px(950.0), px(116.0)),
        start_bounds,
        none,
    )
    .unwrap();
    app.window_move_drag(
        &float_win_id,
        DragPhase::Move,
        over_center,
        moved_bounds,
        none,
    )
    .unwrap();
    app.window_move_drag(
        &float_win_id,
        DragPhase::End,
        over_center,
        moved_bounds,
        none,
    )
    .unwrap();
    app.wait_for("text:State Center=h([a *b])").unwrap();
}

// --- 5. Dragging a Tab from Floating Window Back to Dock --------------------

#[test]
fn dragging_tab_from_inline_floating_window_back_to_dock_auto_removes_window() {
    let layout = DockAreaLayout::new(
        DockLayout::h_split().child(DockLayout::tabs().panel("a").panel("b"), None),
    );
    let mut app = start_web(
        nsh_testing::windowed_root_with::<InlineFloatingApp>(move || InlineFloatingProps {
            layout: layout.clone(),
            area_w: 800.0,
            area_h: 500.0,
            panels: Vec::new(),
            window_drag_redock: false,
        }),
        900.0,
        700.0,
    );
    app.press("id:float-b").unwrap();
    app.wait_for("text:State Center=h([*a]) Float=float-1:[*b]:Normal")
        .unwrap();

    // Drag tab `b` from the floating window onto the left/center of the main dock area (x=100, y=250).
    let tab_b = bounds_of(&app, "tab-b").center();
    app.drag(
        "id:tab-b",
        point(px(100.0) - tab_b.x, px(250.0) - tab_b.y),
        DragOptions::default(),
    )
    .unwrap();

    // Floating window empties and auto-removes with zero `onPanelRemove`!
    app.wait_for("text:Removed none").unwrap();
    assert!(!has_test_id(&app, "floating-window-float-1"));
}

#[component]
fn NativeCrossWindowTabDragApp() -> impl IntoElement {
    let layout = signal(DockAreaLayout::new(
        DockLayout::h_split().child(DockLayout::tabs().panel("a").panel("b"), None),
    ));
    let area = component_ref::<DockArea>();
    let float_opts = DockFloating::Options(
        DockFloatingOptions::enabled()
            .with_default_size(size(px(820.0), px(560.0)))
            .with_window_drag_redock(false),
    );

    nsh_core::element::desktop::window()
        .id("main")
        .default_size(size(px(1440.0), px(900.0)))
        .default_position(nsh_core::desktop::WindowPosition::At(point(
            px(8.0),
            px(1.0),
        )))
        .content(move || {
            view()
                .w(px(1440.0))
                .h(px(900.0))
                .flex_col()
                .child(
                    dock_area()
                        .layout(move || layout.get())
                        .title_bar(Some(DockTitleBarOptions::new(px(34.0))))
                        .floating(float_opts.clone())
                        .tab_bar_class("flex-row h-6")
                        .render_tab(|tab: &DockTab| {
                            view()
                                .test_id(&format!("tab-{}", tab.panel))
                                .w(px(93.0))
                                .h(px(33.0))
                                .child(text(format!("Tab {}", tab.panel)))
                        })
                        .render_drag_preview(|tab: &DockTab| {
                            view()
                                .test_id(&format!("drag-preview-{}", tab.panel))
                                .w(px(73.0))
                                .h(px(30.0))
                                .child(text(format!("Preview {}", tab.panel)))
                        })
                        .render_panel(|p: &DockPanel| {
                            view().flex_1().child(text(format!("Panel {}", p.id)))
                        })
                        .on_layout_change(move |n: &DockAreaLayout| layout.set(n.clone()))
                        .component_ref(&area)
                        .flex_1(),
                )
                .child(text(move || {
                    format!("State {}", layout_summary(&layout.get()))
                }))
                .child(
                    view()
                        .test_id("float-b")
                        .w(px(20.0))
                        .h(px(20.0))
                        .on_press(move || {
                            if let Some(api) = area.api::<DockAreaApi>() {
                                let mut opts = DockFloatOptions::default();
                                opts.bounds = Some(Bounds::new(
                                    point(px(339.0), px(436.0)),
                                    size(px(820.0), px(560.0)),
                                ));
                                api.float_panel("b".into(), Some(opts));
                            }
                        }),
                )
        })
}

#[test]
fn dragging_tab_from_native_floating_window_onto_main_titlebar_redocks_and_closes_preview() {
    let mut app = start_desktop(
        Root::new::<NativeCrossWindowTabDragApp>(|| ()),
        1440.0,
        900.0,
    );
    app.press("id:float-b").unwrap();
    app.wait_for("text:State Center=h([*a]) Float=float-1:[*b]:Normal")
        .unwrap();
    app.wait(std::time::Duration::from_millis(50)).unwrap();

    let float_win_id = app
        .window_ids()
        .unwrap()
        .into_iter()
        .find(|id| id.ends_with("-float-1"))
        .expect("native floating window opened");

    let float_bounds = app
        .window_state(&float_win_id)
        .unwrap()
        .unwrap()
        .content_bounds;
    let main_bounds = app.window_state("main").unwrap().unwrap().content_bounds;
    let tab_b = bounds_of(&app, "tab-b").center();
    let tab_a = bounds_of(&app, "tab-a");

    let target_main_screen = point(
        main_bounds.origin.x + tab_a.right() + px(24.0),
        main_bounds.origin.y + tab_a.origin.y + tab_a.size.height * 0.5,
    );
    let tab_b_screen = point(
        float_bounds.origin.x + tab_b.x,
        float_bounds.origin.y + tab_b.y,
    );
    let delta = point(
        target_main_screen.x - tab_b_screen.x,
        target_main_screen.y - tab_b_screen.y,
    );

    // 7a: short drag inside floating window opens preview popup and drop closes it cleanly.
    app.drag_and_hold("id:tab-b", point(px(48.0), px(6.0)), DragOptions::default())
        .unwrap();
    app.wait(std::time::Duration::from_millis(50)).unwrap();
    assert!(
        app.window_ids()
            .unwrap()
            .iter()
            .any(|id| id.starts_with("__dock-drag-preview-")),
        "expected drag preview popup during 7a, windows={:?}",
        app.window_ids().unwrap()
    );
    app.drop_held().unwrap();
    app.wait(std::time::Duration::from_millis(50)).unwrap();
    assert!(
        !app.window_ids()
            .unwrap()
            .iter()
            .any(|id| id.starts_with("__dock-drag-preview-")),
        "drag preview popup must close after 7a drop, windows={:?}",
        app.window_ids().unwrap()
    );

    // 7b: cross-window drag from floating window onto main y=0 top tab bar.
    app.drag_and_hold("id:tab-b", delta, DragOptions::default())
        .unwrap();
    app.wait(std::time::Duration::from_millis(50)).unwrap();
    assert!(
        app.window_ids()
            .unwrap()
            .iter()
            .any(|id| id.starts_with("__dock-drag-preview-")),
        "expected drag preview popup during 7b, windows={:?}",
        app.window_ids().unwrap()
    );
    app.drop_held().unwrap();
    app.wait(std::time::Duration::from_millis(50)).unwrap();

    let after_ids = app.window_ids().unwrap();
    assert!(
        !after_ids
            .iter()
            .any(|id| id.starts_with("__dock-drag-preview-")),
        "drag preview popup must close after 7b drop, windows={after_ids:?}"
    );
    app.wait_for("text:State Center=h([a *b])").unwrap();
    assert_eq!(
        app.window_ids().unwrap(),
        vec!["main".to_string()],
        "emptied floating window must close after 7b redock"
    );
}

// --- 6. Live Verification Regressions (#48 / #49) ---------------------------

#[component]
fn TitleBarMergedTabStyleApp() -> impl IntoElement {
    let layout = signal(DockAreaLayout::new(
        DockLayout::h_split().child(DockLayout::tabs().panel("a").panel("b"), None),
    ));

    view().w(px(800.0)).h(px(600.0)).flex_col().child(
        dock_scope()
            .child(
                // Mimics `<TitleBar class="h-8">` whose cross-axis is `items_center`.
                view()
                    .test_id("fake-titlebar")
                    .flex_row()
                    .items_center()
                    .h(px(32.0))
                    .child(
                        dock_tab_bar()
                            .dock_id("studio-main")
                            .tab_class("h-[31px]")
                            .tab_style(|s| s.pt(px(2.0))),
                    ),
            )
            .child(
                dock_area()
                    .dock_id("studio-main")
                    .layout(move || layout.get())
                    .compact(Some(false))
                    .tab_bar_class("flex-row h-8")
                    // `w-[120px]` must survive `DockTabBar.tab_class="h-[31px]"`.
                    .tab_class("flex-row items-stretch w-[120px]")
                    .tab_style(|s| s.pl(px(14.0)))
                    .render_tab(|tab: &DockTab| {
                        view()
                            .test_id(&format!("tab-{}", tab.panel))
                            .flex_1()
                            .h_full()
                            .child(text(format!("Tab {}", tab.panel)))
                    })
                    .render_panel(|p: &DockPanel| {
                        view().flex_1().child(text(format!("Panel {}", p.id)))
                    })
                    .on_layout_change(move |n: &DockAreaLayout| layout.set(n.clone()))
                    .flex_1(),
            ),
    )
}

#[test]
fn dock_tab_bar_merges_tab_class_and_style_and_stretches_in_titlebar() {
    let app = start_web(
        nsh_testing::windowed_root::<TitleBarMergedTabStyleApp>(),
        800.0,
        600.0,
    );
    let nodes = app.screen().layout_nodes();
    let tab_a_node = nodes
        .iter()
        .find(|n| n.test_id.as_deref() == Some("tab-a"))
        .expect("tab-a present");
    let tab_a = tab_a_node.bounds;
    let tab_b = bounds_of(&app, "tab-b");
    // Walk up from `tab-a` -> `RenderSlot` -> `role(Tab)` outer tab view.
    let slot_node = nodes
        .iter()
        .find(|n| n.id == tab_a_node.parent)
        .expect("RenderSlot parent");
    let tab_outer = nodes
        .iter()
        .find(|n| n.id == slot_node.parent)
        .expect("role(Tab) outer view")
        .bounds;

    assert!(
        tab_outer.origin.y < px(32.0),
        "projected tab should sit inside the 32pt titlebar, got y={:?}",
        tab_outer.origin.y
    );
    // `DockTabBar.tab_class("h-[31px]")` must stretch to 31pt inside an
    // `items_center` 32pt titlebar (never collapsing to 18pt).
    assert!(
        (tab_outer.size.height.0 - 31.0).abs() <= 0.5,
        "projected outer tab should fill h-[31px] inside items-center 32pt titlebar, got height={:?}",
        tab_outer.size.height
    );
    // `DockArea.tab_class("w-[120px]")` must survive `DockTabBar.tab_class("h-[31px]")`.
    assert!(
        (tab_outer.size.width.0 - 120.0).abs() <= 0.5,
        "DockArea base tab_class w-[120px] must not be wiped by DockTabBar.tab_class, got width={:?}",
        tab_outer.size.width
    );
    // Both `DockArea.tab_style(pl(14))` AND `DockTabBar.tab_style(pt(2))` must apply.
    assert!(
        (tab_a.origin.x.0 - 14.0).abs() <= 0.5,
        "DockArea base tab_style pl(14) should be preserved, got x={:?}",
        tab_a.origin.x
    );
    assert!(
        (tab_a.origin.y.0 - 2.0).abs() <= 0.5,
        "DockTabBar extra tab_style pt(2) should merge over base tab_style, got y={:?}",
        tab_a.origin.y
    );
    assert!(
        (tab_a.size.height.0 - 29.0).abs() <= 0.5,
        "inner h_full tab should stretch to 31 - pt(2) = 29, got height={:?}",
        tab_a.size.height
    );
    assert!(
        (tab_b.origin.x.0 - 134.0).abs() <= 0.5,
        "second 120px tab should start at 120 + pl(14) = 134, got x={:?}",
        tab_b.origin.x
    );
}

#[component]
fn FloatingWindowFallbackDockTabBarApp() -> impl IntoElement {
    let layout = signal(DockAreaLayout::new(
        DockLayout::h_split().child(DockLayout::tabs().panel("a").panel("b"), None),
    ));
    let area = component_ref::<DockArea>();
    let floated = signal(false);

    view()
        .w(px(800.0))
        .h(px(600.0))
        .flex_col()
        .child(
            // Notice: `<DockScope>` uses default `dockId = "default"`, while
            // `<DockArea>` uses `dockId = "studio-main"`.
            dock_scope()
                .child(
                    // Sibling `<DockTabBar window="float-1">` rendered OUTSIDE
                    // `FloatingSurfaceContext` and WITHOUT `dockId="studio-main"`,
                    // matching a JS `renderFloatingHeader` evaluated in `<DockArea>`'s
                    // JS owner.
                    view()
                        .test_id("external-floating-header")
                        .flex_row()
                        .items_center()
                        .h(px(32.0))
                        .child(when(
                            move || floated.get(),
                            move || dock_tab_bar().window("float-1").tab_class("h-[31px]"),
                        )),
                )
                .child(
                    dock_area()
                        .dock_id("studio-main")
                        .layout(move || layout.get())
                        .floating(DockFloating::Options({
                            let mut opts = DockFloatingOptions::default();
                            opts.enabled = Some(true);
                            opts.mode = Some(DockFloatingMode::Inline);
                            opts
                        }))
                        .compact(Some(false))
                        .tab_bar_class("flex-row h-8")
                        .tab_class("flex-row items-stretch w-[90px]")
                        .render_tab(|tab: &DockTab| {
                            view()
                                .test_id(&format!("tab-{}", tab.panel))
                                .flex_1()
                                .h_full()
                                .child(text(format!("Tab {}", tab.panel)))
                        })
                        .render_panel(|p: &DockPanel| {
                            view().flex_1().child(text(format!("Panel {}", p.id)))
                        })
                        .on_layout_change(move |n: &DockAreaLayout| layout.set(n.clone()))
                        .component_ref(&area)
                        .flex_1(),
                ),
        )
        .child(
            view()
                .test_id("float-b")
                .w(px(20.0))
                .h(px(20.0))
                .on_press(move || {
                    if let Some(api) = area.api::<DockAreaApi>() {
                        let mut opts = DockFloatOptions::default();
                        opts.bounds = Some(Bounds::new(
                            point(px(120.0), px(120.0)),
                            size(px(320.0), px(220.0)),
                        ));
                        api.float_panel("b".into(), Some(opts));
                        floated.set(true);
                    }
                }),
        )
}

#[test]
fn dock_tab_bar_window_resolves_owner_area_without_matching_dock_id_or_floating_context() {
    let mut app = start_web(
        nsh_testing::windowed_root::<FloatingWindowFallbackDockTabBarApp>(),
        800.0,
        600.0,
    );
    app.press("id:float-b").unwrap();
    app.wait_for("id:floating-window-float-1").unwrap();

    // `tab-b` must be projected into the top 32pt external header (`y < 32`)
    // even though `<DockTabBar window="float-1">` had neither `dockId="studio-main"`
    // nor `FloatingSurfaceContext`!
    let tab_b = bounds_of(&app, "tab-b");
    assert!(
        tab_b.origin.y < px(32.0),
        "floating tab-b should project into external DockTabBar at y < 32, got y={:?}",
        tab_b.origin.y
    );
    assert!(
        (tab_b.size.height.0 - 31.0).abs() <= 0.5,
        "projected floating tab-b should fill h-[31px], got height={:?}",
        tab_b.size.height
    );
    // And there must be ONLY ONE `tab-b` node (the floating window's redundant
    // inline tab bar was hidden because ExternalBarReg registered on `studio-main`!).
    let tab_b_count = app
        .screen()
        .layout_nodes()
        .into_iter()
        .filter(|n| n.test_id.as_deref() == Some("tab-b"))
        .count();
    assert_eq!(
        tab_b_count, 1,
        "floating window inline tab bar must be hidden when externally hosted"
    );
}

#[component]
fn StandaloneFloatingFallbackApp() -> impl IntoElement {
    let layout = signal(DockAreaLayout::new(
        DockLayout::h_split().child(DockLayout::tabs().panel("a").panel("b"), None),
    ));
    let area = component_ref::<DockArea>();
    let floated = signal(false);

    // No `<DockScope>` at all: `<DockTabBar window="float-1">` must still
    // resolve via the engine-scoped coordinator fallback.
    view()
        .w(px(800.0))
        .h(px(600.0))
        .flex_col()
        .child(view().flex_row().items_center().h(px(32.0)).child(when(
            move || floated.get(),
            move || dock_tab_bar().window("float-1"),
        )))
        .child(
            dock_area()
                .layout(move || layout.get())
                .floating(DockFloating::Options({
                    let mut opts = DockFloatingOptions::default();
                    opts.enabled = Some(true);
                    opts.mode = Some(DockFloatingMode::Inline);
                    opts
                }))
                .compact(Some(false))
                .tab_bar_class("flex-row h-8")
                .render_tab(|tab: &DockTab| {
                    view()
                        .test_id(&format!("tab-{}", tab.panel))
                        .w(px(80.0))
                        .h(px(24.0))
                        .child(text(format!("Tab {}", tab.panel)))
                })
                .render_panel(|p: &DockPanel| {
                    view().flex_1().child(text(format!("Panel {}", p.id)))
                })
                .on_layout_change(move |n: &DockAreaLayout| layout.set(n.clone()))
                .component_ref(&area)
                .flex_1(),
        )
        .child(
            view()
                .test_id("float-b")
                .w(px(20.0))
                .h(px(20.0))
                .on_press(move || {
                    if let Some(api) = area.api::<DockAreaApi>() {
                        let mut opts = DockFloatOptions::default();
                        opts.bounds = Some(Bounds::new(
                            point(px(120.0), px(120.0)),
                            size(px(320.0), px(220.0)),
                        ));
                        api.float_panel("b".into(), Some(opts));
                        floated.set(true);
                    }
                }),
        )
}

#[test]
fn dock_tab_bar_window_resolves_via_coordinator_without_dock_scope() {
    let mut app = start_web(
        nsh_testing::windowed_root::<StandaloneFloatingFallbackApp>(),
        800.0,
        600.0,
    );
    app.press("id:float-b").unwrap();
    app.wait_for("id:floating-window-float-1").unwrap();

    let tab_b = bounds_of(&app, "tab-b");
    assert!(
        tab_b.origin.y < px(32.0),
        "standalone floating tab-b should project into external DockTabBar at y < 32, got y={:?}",
        tab_b.origin.y
    );
    let tab_b_count = app
        .screen()
        .layout_nodes()
        .into_iter()
        .filter(|n| n.test_id.as_deref() == Some("tab-b"))
        .count();
    assert_eq!(
        tab_b_count, 1,
        "standalone floating window inline tab bar must be hidden"
    );
}

// --- 7. Obsidian y = 0 TitleBar, Rider windowDragRedock=false, Inner Tear-Off ---

#[test]
fn native_desktop_floating_window_ignores_move_drag_by_default() {
    let mut app = start_desktop(
        Root::new::<NativeDesktopFloatingApp>(|| NativeDesktopFloatingProps {
            window_drag_redock: false,
        }),
        800.0,
        600.0,
    );
    app.press("id:float-b").unwrap();
    app.wait_for("text:State Center=h([*a]) Float=float-1:[*b]:Normal")
        .unwrap();

    let float_win_id = app
        .window_ids()
        .unwrap()
        .into_iter()
        .find(|id| id.ends_with("-float-1"))
        .expect("native floating window opened");

    let start_bounds = Bounds::new(point(px(900.0), px(100.0)), size(px(320.0), px(240.0)));
    let over_center = point(px(400.0), px(300.0));
    let moved_bounds = Bounds::new(point(px(240.0), px(284.0)), size(px(320.0), px(240.0)));
    let none = Modifiers::default();

    // With default `windowDragRedock: false`, dragging the OS floating window
    // directly over the main center does NOT auto-dock it!
    app.window_move_drag(
        &float_win_id,
        DragPhase::Start,
        point(px(950.0), px(116.0)),
        start_bounds,
        none,
    )
    .unwrap();
    app.window_move_drag(
        &float_win_id,
        DragPhase::Move,
        over_center,
        moved_bounds,
        none,
    )
    .unwrap();
    app.window_move_drag(
        &float_win_id,
        DragPhase::End,
        over_center,
        moved_bounds,
        none,
    )
    .unwrap();
    app.wait_for("text:State Center=h([*a]) Float=float-1:[*b]:Normal")
        .unwrap();
}

#[test]
fn inline_floating_window_moves_freely_by_default_without_redocking() {
    let layout = DockAreaLayout::new(
        DockLayout::h_split().child(DockLayout::tabs().panel("a").panel("b"), None),
    );
    let mut app = start_web(
        nsh_testing::windowed_root_with::<InlineFloatingApp>(move || InlineFloatingProps {
            layout: layout.clone(),
            area_w: 800.0,
            area_h: 500.0,
            panels: Vec::new(),
            window_drag_redock: false,
        }),
        900.0,
        700.0,
    );
    app.press("id:float-b").unwrap();
    app.wait_for("text:State Center=h([*a]) Float=float-1:[*b]:Normal")
        .unwrap();

    // Drag header right over center -> moves freely, does NOT redock.
    let before = bounds_of(&app, "floating-window-float-1").origin;
    let header_center = bounds_of(&app, "floating-header-float-1").center();
    app.drag(
        "id:floating-header-float-1",
        point(px(400.0) - header_center.x, px(250.0) - header_center.y),
        DragOptions::default(),
    )
    .unwrap();
    app.wait_for("text:State Center=h([*a]) Float=float-1:[*b]:Normal")
        .unwrap();
    let after = bounds_of(&app, "floating-window-float-1").origin;
    assert_ne!(
        after, before,
        "inline floating window should still move freely"
    );
    assert!(!has_test_id(&app, "drop-indicator"));

    // Dragging the tab itself STILL docks cleanly back into main center!
    // Drop onto main center's tab bar to the right of `tab-a` (x=120, y=12)
    // so it merges directly into `h([a *b])`.
    let tab_b = bounds_of(&app, "tab-b").center();
    app.drag(
        "id:tab-b",
        point(px(120.0) - tab_b.x, px(12.0) - tab_b.y),
        DragOptions::default(),
    )
    .unwrap();
    app.wait_for("text:State Center=h([a *b])").unwrap();
    assert!(!has_test_id(&app, "floating-window-float-1"));
}

#[test]
fn inner_non_dock_zone_tear_off_detaches_without_modifier_and_guards_sole_floating() {
    let layout = DockAreaLayout::new(
        DockLayout::h_split().child(DockLayout::tabs().panel("a").panel("b"), None),
    );
    let mut app = start_web(
        nsh_testing::windowed_root_with::<InlineFloatingApp>(move || InlineFloatingProps {
            layout: layout.clone(),
            area_w: 800.0,
            area_h: 500.0,
            panels: Vec::new(),
            window_drag_redock: false,
        }),
        900.0,
        700.0,
    );

    // 1. Small wobble inside / near the source tab bar (own slot) selects `b`
    //    without detaching a floating window!
    app.drag("id:tab-b", point(px(8.0), px(4.0)), DragOptions::default())
        .unwrap();
    app.wait_for("text:State Center=h([a *b])").unwrap();
    assert!(!has_test_id(&app, "floating-window-float-1"));

    // 2. Drag tab `b` into the central non-docking area of its own group (400, 250)
    //    which is inside the 800x500 DockArea but >= 28pt below the tab bar -> tears off!
    let tab_b = bounds_of(&app, "tab-b").center();
    app.drag(
        "id:tab-b",
        point(px(400.0) - tab_b.x, px(250.0) - tab_b.y),
        DragOptions::default(),
    )
    .unwrap();
    app.wait_for("text:State Center=h([*a]) Float=float-1:[*b]:Normal")
        .unwrap();
    assert!(has_test_id(&app, "floating-window-float-1"));

    // 3. Dragging the sole tab `b` of `float-1` into its own inner center must NOT
    //    spawn a second floating window!
    let float_b = bounds_of(&app, "floating-window-float-1");
    let tab_b = bounds_of(&app, "tab-b").center();
    app.drag(
        "id:tab-b",
        point(float_b.center().x - tab_b.x, float_b.center().y - tab_b.y),
        DragOptions::default(),
    )
    .unwrap();
    app.wait_for("text:State Center=h([*a]) Float=float-1:[*b]:Normal")
        .unwrap();
    assert!(!has_test_id(&app, "floating-window-float-2"));
}

#[derive(Clone, PartialEq, Props)]
struct TitleBarDockProps {
    layout: DockAreaLayout,
    rail_w: f32,
    dock_w: f32,
    left_inset: f32,
    right_inset: f32,
}

#[component]
fn TitleBarDockApp(props: TitleBarDockProps) -> impl IntoElement {
    let layout = signal(props.layout.clone());
    let tb = DockTitleBarOptions::new(px(34.0))
        .with_left_inset(px(props.left_inset))
        .with_right_inset(px(props.right_inset));
    view()
        .w(px(props.rail_w + props.dock_w))
        .h(px(500.0))
        .flex_row()
        .child(view().w(px(props.rail_w)).h_full())
        .child(
            dock_area()
                .w(px(props.dock_w))
                .h_full()
                .layout(move || layout.get())
                .compact(Some(false))
                .title_bar(Some(tb))
                .tab_bar_class("flex-row h-6")
                .tab_class("flex-row items-stretch")
                .render_tab(|tab: &DockTab| {
                    view()
                        .test_id(&format!("tab-{}", tab.panel))
                        .w(px(60.0))
                        .h_full()
                        .child(text(format!("Tab {}", tab.panel)))
                })
                .render_toolbar(|tab: &DockTab| {
                    view().flex_1().flex_row().justify_end().child(
                        view()
                            .test_id(&format!("tb-end-{}", tab.panel))
                            .w(px(10.0))
                            .h_full(),
                    )
                })
                .render_panel(|p: &DockPanel| view().flex_1().child(text(format!("P {}", p.id))))
                .on_layout_change(move |n: &DockAreaLayout| layout.set(n.clone())),
        )
}

#[test]
fn title_bar_aligns_top_row_tabs_at_y0_keeps_vertical_split_inline_and_cascades_insets() {
    // 1. Horizontal split: left col = [a], right col = Vertical([b], [c])
    //    with a 40pt left rail, 800pt DockArea, leftInset = 30, rightInset = 138.
    let layout = DockAreaLayout::new(
        DockLayout::h_split()
            .child(DockLayout::tabs().panel("a"), Some(px(400.0)))
            .child(
                DockLayout::v_split()
                    .child(DockLayout::tabs().panel("b"), Some(px(250.0)))
                    .child(DockLayout::tabs().panel("c"), None),
                None,
            ),
    );
    let mut app = start_web(
        nsh_testing::windowed_root_with::<TitleBarDockApp>(move || TitleBarDockProps {
            layout: layout.clone(),
            rail_w: 40.0,
            dock_w: 800.0,
            left_inset: 30.0,
            right_inset: 138.0,
        }),
        840.0,
        500.0,
    );
    app.wait_for("id:tab-a").unwrap();
    app.wait_for("id:tab-b").unwrap();
    app.wait_for("id:tab-c").unwrap();
    // Allow async `measure()` tasks for top-edge bars to settle.
    app.wait(std::time::Duration::from_millis(32)).unwrap();

    let tab_a = bounds_of(&app, "tab-a");
    let tab_b = bounds_of(&app, "tab-b");
    let tab_c = bounds_of(&app, "tab-c");
    let end_b = bounds_of(&app, "tb-end-b");
    let end_c = bounds_of(&app, "tb-end-c");

    // Top-row tabs (`a` and `b`) sit at y = 0 with height = 34.
    assert!(
        tab_a.origin.y.0.abs() <= 0.5,
        "tab-a y={:?}",
        tab_a.origin.y
    );
    assert!(
        (tab_a.size.height.0 - 34.0).abs() <= 0.5,
        "tab-a h={:?}",
        tab_a.size.height
    );
    assert!(
        tab_b.origin.y.0.abs() <= 0.5,
        "tab-b y={:?}",
        tab_b.origin.y
    );
    assert!(
        (tab_b.size.height.0 - 34.0).abs() <= 0.5,
        "tab-b h={:?}",
        tab_b.size.height
    );

    // `tab-a` starts after rail (40) + leftInset (30) = 70.
    assert!(
        (tab_a.origin.x.0 - 70.0).abs() <= 1.0,
        "tab-a should respect leftInset=30 past 40pt rail (x=70), got {:?}",
        tab_a.origin.x
    );
    // Top-right toolbar end stops 138pt before the right edge (840 - 138 = 702).
    assert!(
        (end_b.right().0 - 702.0).abs() <= 2.0,
        "top-right bar should reserve rightInset=138 (right=702), got {:?}",
        end_b.right()
    );
    // Lower vertical-split tab `c` stays inline (y >= 240, height = 24, full width right = 840).
    assert!(
        tab_c.origin.y.0 >= 240.0,
        "tab-c should sit below vertical split, got y={:?}",
        tab_c.origin.y
    );
    assert!(
        (tab_c.size.height.0 - 24.0).abs() <= 0.5,
        "lower vertical-split tab bar should keep h-6 (24pt), got {:?}",
        tab_c.size.height
    );
    assert!(
        (end_c.right().0 - 840.0).abs() <= 2.0,
        "lower vertical-split tab bar should NOT apply rightInset, got right={:?}",
        end_c.right()
    );

    // 2. Cascading corner inset: rightmost column is 100pt wide (< rightInset = 138pt),
    //    so the column immediately to its left picks up the remaining 38pt!
    let narrow_right = DockAreaLayout::new(
        DockLayout::h_split()
            .child(DockLayout::tabs().panel("a"), Some(px(700.0)))
            .child(DockLayout::tabs().panel("b"), None),
    );
    let mut app2 = start_web(
        nsh_testing::windowed_root_with::<TitleBarDockApp>(move || TitleBarDockProps {
            layout: narrow_right.clone(),
            rail_w: 0.0,
            dock_w: 800.0,
            left_inset: 0.0,
            right_inset: 138.0,
        }),
        800.0,
        500.0,
    );
    app2.wait_for("id:tb-end-a").unwrap();
    app2.wait(std::time::Duration::from_millis(32)).unwrap();

    let end_a = bounds_of(&app2, "tb-end-a");
    // Left column spans [0, ~700] while right corner occupies [662, 800], so left
    // column must reserve ~38pt on its right and end at x <= 662!
    assert!(
        end_a.right().0 <= 664.0,
        "adjacent left column must cascade remaining rightInset (right <= 662), got {:?}",
        end_a.right()
    );
}

// --- 8. Native Floating Geometry Capture & Monitor-Safe Restoration ---------

fn fmt_bounds(b: Option<Bounds<Points>>) -> String {
    match b {
        Some(b) => format!(
            "{},{},{},{}",
            b.origin.x.0 as i32, b.origin.y.0 as i32, b.size.width.0 as i32, b.size.height.0 as i32,
        ),
        None => "none".to_owned(),
    }
}

fn floating_geometry_summary(layout: &DockAreaLayout) -> String {
    let Some(win) = layout.floating().first() else {
        return "none".to_owned();
    };
    format!(
        "{}:{:?}:b={}:d={}:db={}",
        win.id.as_deref().unwrap_or("?"),
        win.mode.unwrap_or(WindowMode::Normal),
        fmt_bounds(win.bounds),
        win.display.as_deref().unwrap_or("none"),
        fmt_bounds(win.display_bounds),
    )
}

#[derive(Clone, PartialEq, Props)]
struct NativeFloatingGeometryProps {
    initial_layout: DockAreaLayout,
}

#[component]
fn NativeFloatingGeometryApp(props: NativeFloatingGeometryProps) -> impl IntoElement {
    let layout = signal(props.initial_layout.clone());
    let area = component_ref::<DockArea>();

    nsh_core::element::desktop::window()
        .id("main")
        .default_size(size(px(800.0), px(600.0)))
        .default_position(nsh_core::desktop::WindowPosition::At(point(
            px(0.0),
            px(0.0),
        )))
        .content(move || {
            view()
                .w(px(800.0))
                .h(px(600.0))
                .flex_col()
                .child(
                    dock_area()
                        .layout(move || layout.get())
                        .panels(vec![
                            DockPanelOptions::new("a"),
                            DockPanelOptions::new("b").with_persist(false),
                        ])
                        .floating(DockFloating::Bool(true))
                        .tab_bar_class("flex-row h-6")
                        .render_tab(|tab: &DockTab| {
                            view()
                                .test_id(&format!("tab-{}", tab.panel))
                                .w(px(80.0))
                                .h(px(24.0))
                                .child(text(format!("Tab {}", tab.panel)))
                        })
                        .render_panel(|p: &DockPanel| {
                            view().flex_1().child(text(format!("Panel {}", p.id)))
                        })
                        .on_layout_change(move |n: &DockAreaLayout| layout.set(n.clone()))
                        .component_ref(&area)
                        .flex_1(),
                )
                .child(text(move || {
                    format!("Geom {}", floating_geometry_summary(&layout.get()))
                }))
                .child(
                    view()
                        .flex_row()
                        .child(view().test_id("float-b").w(px(20.0)).h(px(20.0)).on_press(
                            move || {
                                if let Some(api) = area.api::<DockAreaApi>() {
                                    let mut opts = DockFloatOptions::default();
                                    opts.bounds = Some(Bounds::new(
                                        point(px(200.0), px(120.0)),
                                        size(px(480.0), px(320.0)),
                                    ));
                                    api.float_panel("b".into(), Some(opts));
                                }
                            },
                        ))
                        .child(view().test_id("max-f1").w(px(20.0)).h(px(20.0)).on_press(
                            move || {
                                if let Some(api) = area.api::<DockAreaApi>() {
                                    api.toggle_floating_maximize("float-1".into());
                                }
                            },
                        )),
                )
        })
}

#[test]
fn native_floating_initial_state_and_maximize_preserve_normal_bounds() {
    let initial = DockAreaLayout::new(
        DockLayout::h_split().child(DockLayout::tabs().panel("a").panel("b"), None),
    );
    let mut app = start_desktop(
        Root::new::<NativeFloatingGeometryApp>(move || NativeFloatingGeometryProps {
            initial_layout: initial.clone(),
        }),
        800.0,
        600.0,
    );

    // Detach `b`: the FIRST settled WindowState report must populate bounds,
    // display, and display_bounds in Area / onLayoutChange.
    app.press("id:float-b").unwrap();
    app.wait_for("text:Geom float-1:Normal:b=200,120,480,320:d=0000000000000001:db=0,0,1920,1080")
        .unwrap();

    let float_win_id = app
        .window_ids()
        .unwrap()
        .into_iter()
        .find(|id| id.ends_with("-float-1"))
        .expect("native floating window opened");

    // Maximize: OS bounds grow to 1920x1080, while Area / onLayoutChange MUST
    // keep the normal placement bounds (200,120,480,320) alongside mode=Maximized.
    app.press("id:max-f1").unwrap();
    app.wait_for(
        "text:Geom float-1:Maximized:b=200,120,480,320:d=0000000000000001:db=0,0,1920,1080",
    )
    .unwrap();
    let maxed_state = app.window_state(&float_win_id).unwrap().unwrap();
    assert_eq!(maxed_state.mode, WindowMode::Maximized);
    assert_eq!(maxed_state.bounds.size, size(px(1920.0), px(1080.0)));
    assert_eq!(
        maxed_state.placement.bounds,
        Bounds::new(point(px(200.0), px(120.0)), size(px(480.0), px(320.0)))
    );

    // Un-maximize: returns cleanly to Normal at (200,120,480,320).
    app.press("id:max-f1").unwrap();
    app.wait_for("text:Geom float-1:Normal:b=200,120,480,320:d=0000000000000001:db=0,0,1920,1080")
        .unwrap();
    let restored_state = app.window_state(&float_win_id).unwrap().unwrap();
    assert_eq!(restored_state.mode, WindowMode::Normal);
    assert_eq!(
        restored_state.bounds,
        Bounds::new(point(px(200.0), px(120.0)), size(px(480.0), px(320.0)))
    );
}

#[test]
fn native_floating_restore_fits_disconnected_monitor_and_restores_maximized_placement() {
    // 1. Disconnected monitor at x=2560..4480: restoring centers on headless primary (1920x1080).
    let offscreen_layout =
        DockAreaLayout::new(DockLayout::h_split().child(DockLayout::tabs().panel("a"), None))
            .with_floating(
                DockFloatingWindow::new(DockLayout::tabs().panel("b"))
                    .with_id("float-1")
                    .with_bounds(Bounds::new(
                        point(px(3200.0), px(200.0)),
                        size(px(600.0), px(400.0)),
                    ))
                    .with_display("deadbeef00000002")
                    .with_display_bounds(Bounds::new(
                        point(px(2560.0), px(0.0)),
                        size(px(1920.0), px(1080.0)),
                    )),
            );
    let mut app = start_desktop(
        Root::new::<NativeFloatingGeometryApp>(move || NativeFloatingGeometryProps {
            initial_layout: offscreen_layout.clone(),
        }),
        800.0,
        600.0,
    );
    // Centered on (0,0,1920,1080): x = (1920-600)/2 = 660, y = (1080-400)/2 = 340.
    app.wait_for("text:Geom float-1:Normal:b=660,340,600,400:d=0000000000000001:db=0,0,1920,1080")
        .unwrap();

    // 2. Restoring a Maximized floating window applies outer placement + mode via set_placement
    //    and preserves its saved normal bounds (220,140,500,360).
    let maxed_layout =
        DockAreaLayout::new(DockLayout::h_split().child(DockLayout::tabs().panel("a"), None))
            .with_floating(
                DockFloatingWindow::new(DockLayout::tabs().panel("b"))
                    .with_id("float-1")
                    .with_bounds(Bounds::new(
                        point(px(220.0), px(140.0)),
                        size(px(500.0), px(360.0)),
                    ))
                    .with_display("0000000000000001")
                    .with_display_bounds(Bounds::new(
                        point(px(0.0), px(0.0)),
                        size(px(1920.0), px(1080.0)),
                    ))
                    .with_mode(WindowMode::Maximized),
            );
    let mut app2 = start_desktop(
        Root::new::<NativeFloatingGeometryApp>(move || NativeFloatingGeometryProps {
            initial_layout: maxed_layout.clone(),
        }),
        800.0,
        600.0,
    );
    app2.wait_for(
        "text:Geom float-1:Maximized:b=220,140,500,360:d=0000000000000001:db=0,0,1920,1080",
    )
    .unwrap();
    let float_win_id = app2
        .window_ids()
        .unwrap()
        .into_iter()
        .find(|id| id.ends_with("-float-1"))
        .expect("restored floating window opened");
    let state = app2.window_state(&float_win_id).unwrap().unwrap();
    assert_eq!(state.mode, WindowMode::Maximized);
    assert_eq!(state.bounds.size, size(px(1920.0), px(1080.0)));
    assert_eq!(
        state.placement.bounds,
        Bounds::new(point(px(220.0), px(140.0)), size(px(500.0), px(360.0)))
    );
}

// --- 9. Generated TypeScript Declarations Sanity Check ----------------------

#[test]
fn generated_ts_declarations_export_dock_scope_tab_bar_and_floating_apis() {
    let dts = nsh_core::element::declarations(&nsh_base::registry(), &[]);
    for expected in [
        "export interface DockScopeProps",
        "export interface DockTabBarProps",
        "export type DockTabBarSplitBehavior = \"inline\" | \"keepPrimary\";",
        "export interface DockTitleBarOptions",
        "export interface DockFloatingOptions",
        "export interface DockFloatingWindow",
        "export interface DockFloatingWindowInfo",
        "export interface DockAnchor",
        "titleBar?: DockTitleBarOptions | null;",
        "leftInset?: number | null;",
        "rightInset?: number | null;",
        "windowDragRedock?: boolean | null;",
        "persist?: boolean | null;",
        "displayBounds?: Bounds | null;",
        "floatPanel(",
        "floatGroup(",
        "dockPanel(",
        "dockWindow(",
        "closeFloatingWindow(",
        "focusFloatingWindow(",
        "setFloatingBounds(",
        "toggleFloatingMaximize(",
    ] {
        assert!(
            dts.contains(expected),
            "expected `{expected}` in nsh/base declarations"
        );
    }
    assert!(
        !dts.contains("Tinto") && !dts.contains("TintoStudio"),
        "nsh/base declarations must contain zero Tinto/Studio-specific symbols"
    );
    let _ = TitleBar;
}

// --- 10. Native Floating Ownership Defaults, Overrides & ParentClose --------

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, nsh_core::element::PropEnum)]
enum FloatingWindowOptionsMode {
    #[default]
    Default,
    UnownedTaskbar,
    OwnedMinimizable,
    UnownedNotMinimizableAndFloatingLevel,
}

#[derive(Clone, PartialEq, Props)]
struct NativeFloatingOwnershipProps {
    always_on_top: bool,
    window_options: FloatingWindowOptionsMode,
}

#[component]
fn NativeFloatingOwnershipApp(props: NativeFloatingOwnershipProps) -> impl IntoElement {
    let layout = signal(DockAreaLayout::new(
        DockLayout::h_split().child(DockLayout::tabs().panel("a").panel("b"), None),
    ));
    let removed = signal(Vec::<String>::new());
    let area = component_ref::<DockArea>();
    let always_on_top = props.always_on_top;

    let mut float_opts = DockFloatingOptions::enabled();
    match props.window_options {
        FloatingWindowOptionsMode::Default => {}
        FloatingWindowOptionsMode::UnownedTaskbar => {
            float_opts = float_opts.with_window_options(|_| {
                let mut opts = DockFloatingWindowOptions::default();
                opts.parent = Some(None);
                let mut attrs = WindowAttributes::default();
                attrs.taskbar = Some(true);
                opts.attributes = attrs;
                opts
            });
        }
        FloatingWindowOptionsMode::OwnedMinimizable => {
            float_opts = float_opts.with_window_options(|_| {
                let mut opts = DockFloatingWindowOptions::default();
                let mut attrs = WindowAttributes::default();
                attrs.minimizable = Some(true);
                opts.attributes = attrs;
                opts
            });
        }
        FloatingWindowOptionsMode::UnownedNotMinimizableAndFloatingLevel => {
            float_opts = float_opts.with_window_options(|_| {
                let mut opts = DockFloatingWindowOptions::default();
                opts.parent = Some(None);
                let mut attrs = WindowAttributes::default();
                attrs.minimizable = Some(false);
                attrs.level = Some(WindowLevel::Floating);
                opts.attributes = attrs;
                opts
            });
        }
    }

    nsh_core::element::desktop::window()
        .id("main")
        .default_size(size(px(800.0), px(600.0)))
        .default_position(nsh_core::desktop::WindowPosition::At(point(
            px(0.0),
            px(0.0),
        )))
        .content(move || {
            view()
                .w(px(800.0))
                .h(px(600.0))
                .flex_col()
                .child(
                    dock_area()
                        .layout(move || layout.get())
                        .floating(DockFloating::Options(float_opts.clone()))
                        .tab_bar_class("flex-row h-6")
                        .render_tab(|tab: &DockTab| {
                            view()
                                .test_id(&format!("tab-{}", tab.panel))
                                .w(px(80.0))
                                .h(px(24.0))
                                .child(text(format!("Tab {}", tab.panel)))
                        })
                        .render_panel(|p: &DockPanel| {
                            view().flex_1().child(text(format!("Panel {}", p.id)))
                        })
                        .on_layout_change(move |n: &DockAreaLayout| layout.set(n.clone()))
                        .on_panel_remove(move |panel: &PanelId| {
                            removed.update(|v| v.push(panel.to_string()));
                        })
                        .component_ref(&area)
                        .flex_1(),
                )
                .child(text(move || {
                    format!("State {}", layout_summary(&layout.get()))
                }))
                .child(text(move || {
                    let r = removed.get();
                    if r.is_empty() {
                        "Removed none".to_owned()
                    } else {
                        format!("Removed {}", r.join(","))
                    }
                }))
                .child(
                    view()
                        .test_id("float-b")
                        .w(px(20.0))
                        .h(px(20.0))
                        .on_press(move || {
                            if let Some(api) = area.api::<DockAreaApi>() {
                                let mut opts = DockFloatOptions::default();
                                opts.bounds = Some(Bounds::new(
                                    point(px(200.0), px(120.0)),
                                    size(px(400.0), px(300.0)),
                                ));
                                opts.always_on_top = Some(always_on_top);
                                api.float_panel("b".into(), Some(opts));
                            }
                        }),
                )
        })
}

fn find_opened_window(app: &Headless, id_suffix: &str) -> (NodeId, OpenWindow) {
    app.screen()
        .commands()
        .iter()
        .find_map(|(node_id, cmd)| match cmd {
            Command::Desktop(desktop) => match desktop.as_ref() {
                DesktopCommand::OpenWindow(open) if open.options.id.ends_with(id_suffix) => {
                    Some((*node_id, (**open).clone()))
                }
                _ => None,
            },
            _ => None,
        })
        .unwrap_or_else(|| panic!("expected OpenWindow command ending with `{id_suffix}`"))
}

#[test]
fn native_floating_defaults_are_owned_normal_and_non_minimizable() {
    let mut app = start_desktop(
        Root::new::<NativeFloatingOwnershipApp>(|| NativeFloatingOwnershipProps {
            always_on_top: false,
            window_options: FloatingWindowOptionsMode::Default,
        }),
        800.0,
        600.0,
    );
    app.press("id:float-b").unwrap();
    app.wait_for("text:State Center=h([*a]) Float=float-1:[*b]:Normal")
        .unwrap();

    let (main_root, _) = find_opened_window(&app, "main");
    let (_, open) = find_opened_window(&app, "-float-1");

    assert_eq!(open.options.parent.as_deref(), Some("main"));
    assert_eq!(open.parent, Some(main_root));
    assert_eq!(open.options.attributes.level, Some(WindowLevel::Normal));
    assert_eq!(open.options.attributes.minimizable, Some(false));
    assert_eq!(open.options.attributes.maximizable, Some(true));
    assert_eq!(open.options.attributes.closable, Some(true));
    assert_eq!(open.options.attributes.resizable, Some(true));
    assert_eq!(open.options.attributes.taskbar, Some(false));
}

#[test]
fn native_floating_always_on_top_keeps_owner_and_sets_floating_level() {
    let mut app = start_desktop(
        Root::new::<NativeFloatingOwnershipApp>(|| NativeFloatingOwnershipProps {
            always_on_top: true,
            window_options: FloatingWindowOptionsMode::Default,
        }),
        800.0,
        600.0,
    );
    app.press("id:float-b").unwrap();
    app.wait_for("text:State Center=h([*a]) Float=float-1:[*b]:Normal")
        .unwrap();

    let (main_root, _) = find_opened_window(&app, "main");
    let (_, open) = find_opened_window(&app, "-float-1");

    assert_eq!(open.options.parent.as_deref(), Some("main"));
    assert_eq!(open.parent, Some(main_root));
    assert_eq!(open.options.attributes.level, Some(WindowLevel::Floating));
    assert_eq!(open.options.attributes.minimizable, Some(false));
    assert_eq!(open.options.attributes.maximizable, Some(true));
    assert_eq!(open.options.attributes.closable, Some(true));
    assert_eq!(open.options.attributes.taskbar, Some(false));
}

#[test]
fn native_floating_window_options_overrides_parent_taskbar_minimizable_and_level() {
    // 1. `{ parent: null, taskbar: true }` -> unowned, taskbar: true, minimizable defaults to true.
    let mut unowned = start_desktop(
        Root::new::<NativeFloatingOwnershipApp>(|| NativeFloatingOwnershipProps {
            always_on_top: false,
            window_options: FloatingWindowOptionsMode::UnownedTaskbar,
        }),
        800.0,
        600.0,
    );
    unowned.press("id:float-b").unwrap();
    unowned
        .wait_for("text:State Center=h([*a]) Float=float-1:[*b]:Normal")
        .unwrap();
    let (_, open_unowned) = find_opened_window(&unowned, "-float-1");
    assert_eq!(open_unowned.options.parent, None);
    assert_eq!(open_unowned.parent, None);
    assert_eq!(open_unowned.options.attributes.taskbar, Some(true));
    assert_eq!(open_unowned.options.attributes.minimizable, Some(true));
    assert_eq!(
        open_unowned.options.attributes.level,
        Some(WindowLevel::Normal)
    );

    // 2. `{ minimizable: true }` -> keeps default owner, overrides minimizable to true.
    let mut owned_min = start_desktop(
        Root::new::<NativeFloatingOwnershipApp>(|| NativeFloatingOwnershipProps {
            always_on_top: false,
            window_options: FloatingWindowOptionsMode::OwnedMinimizable,
        }),
        800.0,
        600.0,
    );
    owned_min.press("id:float-b").unwrap();
    owned_min
        .wait_for("text:State Center=h([*a]) Float=float-1:[*b]:Normal")
        .unwrap();
    let (main_root, _) = find_opened_window(&owned_min, "main");
    let (_, open_owned_min) = find_opened_window(&owned_min, "-float-1");
    assert_eq!(open_owned_min.options.parent.as_deref(), Some("main"));
    assert_eq!(open_owned_min.parent, Some(main_root));
    assert_eq!(open_owned_min.options.attributes.minimizable, Some(true));
    assert_eq!(open_owned_min.options.attributes.taskbar, Some(false));

    // 3. `{ parent: null, minimizable: false, level: Floating }` -> explicit overrides win.
    let mut custom = start_desktop(
        Root::new::<NativeFloatingOwnershipApp>(|| NativeFloatingOwnershipProps {
            always_on_top: false,
            window_options: FloatingWindowOptionsMode::UnownedNotMinimizableAndFloatingLevel,
        }),
        800.0,
        600.0,
    );
    custom.press("id:float-b").unwrap();
    custom
        .wait_for("text:State Center=h([*a]) Float=float-1:[*b]:Normal")
        .unwrap();
    let (_, open_custom) = find_opened_window(&custom, "-float-1");
    assert_eq!(open_custom.options.parent, None);
    assert_eq!(open_custom.parent, None);
    assert_eq!(open_custom.options.attributes.minimizable, Some(false));
    assert_eq!(
        open_custom.options.attributes.level,
        Some(WindowLevel::Floating)
    );
}

#[test]
fn native_floating_ignores_parent_close_and_removes_on_close_press() {
    // 1. WindowCloseCause::ParentClose must NOT remove the floating window from DockAreaLayout.
    let mut app_parent_close = start_desktop(
        Root::new::<NativeFloatingOwnershipApp>(|| NativeFloatingOwnershipProps {
            always_on_top: false,
            window_options: FloatingWindowOptionsMode::Default,
        }),
        800.0,
        600.0,
    );
    app_parent_close.press("id:float-b").unwrap();
    app_parent_close
        .wait_for("text:State Center=h([*a]) Float=float-1:[*b]:Normal")
        .unwrap();
    let (float_root, _) = find_opened_window(&app_parent_close, "-float-1");

    app_parent_close.engine().control().dispatch_event(
        float_root,
        EventKind::Window,
        EventPayload::Window(Box::new(WindowEvent::Closed {
            cause: WindowCloseCause::ParentClose,
        })),
    );
    app_parent_close
        .wait(std::time::Duration::from_millis(50))
        .unwrap();

    assert!(
        app_parent_close
            .screen()
            .shows("State Center=h([*a]) Float=float-1:[*b]:Normal"),
        "ParentClose must preserve floating window in DockAreaLayout; texts={:?}",
        app_parent_close.screen().texts()
    );
    assert!(
        app_parent_close.screen().shows("Removed none"),
        "ParentClose must not emit onPanelRemove; texts={:?}",
        app_parent_close.screen().texts()
    );

    // 2. WindowCloseCause::ClosePress MUST close and remove the floating window from DockAreaLayout.
    let mut app_close_press = start_desktop(
        Root::new::<NativeFloatingOwnershipApp>(|| NativeFloatingOwnershipProps {
            always_on_top: false,
            window_options: FloatingWindowOptionsMode::Default,
        }),
        800.0,
        600.0,
    );
    app_close_press.press("id:float-b").unwrap();
    app_close_press
        .wait_for("text:State Center=h([*a]) Float=float-1:[*b]:Normal")
        .unwrap();
    let (float_root2, _) = find_opened_window(&app_close_press, "-float-1");

    app_close_press.engine().control().dispatch_event(
        float_root2,
        EventKind::Window,
        EventPayload::Window(Box::new(WindowEvent::Closed {
            cause: WindowCloseCause::ClosePress,
        })),
    );
    app_close_press
        .wait_for("text:State Center=h([*a])")
        .unwrap();
    app_close_press.wait_for("text:Removed b").unwrap();
}

// --- Dock-target constraints: `dockable: false` and `allowed_docks` ---------

#[component]
fn DockableFalseApp() -> impl IntoElement {
    let mut initial =
        DockAreaLayout::new(DockLayout::h_split().child(DockLayout::tabs().panel("a"), None));
    initial = initial.with_floating(
        DockFloatingWindow::new(DockLayout::tabs().panel("tool"))
            .with_id("float-tool")
            .with_bounds(Bounds::new(
                point(px(420.0), px(40.0)),
                size(px(260.0), px(180.0)),
            )),
    );
    let layout = signal(initial);
    let area = component_ref::<DockArea>();
    let float_opts = DockFloating::Options(
        DockFloatingOptions::enabled()
            .with_mode(DockFloatingMode::Inline)
            .with_window_drag_redock(true),
    );

    view()
        .flex_col()
        .child(
            view().w(px(800.0)).h(px(400.0)).child(
                dock_area()
                    .dock_id("dock-a")
                    .layout(move || layout.get())
                    .panels(vec![
                        DockPanelOptions::new("a"),
                        DockPanelOptions::new("tool").with_dockable(false),
                    ])
                    .floating(float_opts)
                    .tab_bar_class("flex-row h-6")
                    .render_tab(|tab: &DockTab| {
                        view()
                            .test_id(&format!("tab-{}", tab.panel))
                            .w(px(80.0))
                            .h(px(24.0))
                            .child(text(format!("Tab {}", tab.panel)))
                    })
                    .render_panel(|p: &DockPanel| {
                        view().flex_1().child(text(format!("Panel {}", p.id)))
                    })
                    .render_drop_indicator(|drop: &DockDropIndicator| {
                        view()
                            .test_id("drop-indicator")
                            .flex_1()
                            .child(text(format!("Drop {:?}", drop.side)))
                    })
                    .on_layout_change(move |n: &DockAreaLayout| layout.set(n.clone()))
                    .component_ref(&area)
                    .size_full(),
            ),
        )
        .child(text(move || {
            format!("State {}", layout_summary(&layout.get()))
        }))
        .child(
            view()
                .flex_row()
                .child(
                    view()
                        .test_id("dock-panel")
                        .w(px(20.0))
                        .h(px(20.0))
                        .on_press(move || {
                            if let Some(api) = area.api::<DockAreaApi>() {
                                api.dock_panel("tool".into(), None);
                            }
                        }),
                )
                .child(
                    view()
                        .test_id("dock-panel-left")
                        .w(px(20.0))
                        .h(px(20.0))
                        .on_press(move || {
                            if let Some(api) = area.api::<DockAreaApi>() {
                                api.dock_panel(
                                    "tool".into(),
                                    Some(DockBackTarget::Placement(DockPlacement::Left)),
                                );
                            }
                        }),
                )
                .child(
                    view()
                        .test_id("dock-win")
                        .w(px(20.0))
                        .h(px(20.0))
                        .on_press(move || {
                            if let Some(api) = area.api::<DockAreaApi>() {
                                api.dock_window("float-tool".into(), None);
                            }
                        }),
                )
                .child(
                    view()
                        .test_id("add-tool")
                        .w(px(20.0))
                        .h(px(20.0))
                        .on_press(move || {
                            if let Some(api) = area.api::<DockAreaApi>() {
                                api.add_panel("tool".into(), Some(DockPlacement::Center), None);
                            }
                        }),
                ),
        )
}

#[test]
fn dockable_false_blocks_drag_highlights_drops_and_programmatic_docking() {
    let mut app = start_web(
        nsh_testing::windowed_root::<DockableFalseApp>(),
        800.0,
        500.0,
    );
    let expected = "State Center=[*a] Float=float-tool:[*tool]:";
    app.wait_for(&format!("text:{expected}")).unwrap();

    // 1. Dragging `tool`'s tab over the center of the main DockArea shows no drop indicator and does not dock.
    let tab_tool = bounds_of(&app, "tab-tool").center();
    app.drag_and_hold(
        "id:tab-tool",
        point(px(200.0) - tab_tool.x, px(200.0) - tab_tool.y),
        DragOptions::default(),
    )
    .unwrap();
    app.wait(std::time::Duration::from_millis(80)).unwrap();
    assert!(
        !app.shows("Drop "),
        "dockable:false tab drag must not show a drop indicator; texts={:?}",
        app.screen().texts()
    );
    app.drop_held().unwrap();
    app.wait(std::time::Duration::from_millis(50)).unwrap();
    assert!(
        app.shows(expected),
        "dockable:false tab drop must not dock; texts={:?}",
        app.screen().texts()
    );

    // 2. Dragging the floating window header over the main DockArea shows no drop indicator and does not dock.
    let header = bounds_of(&app, "floating-header-float-tool").center();
    app.drag_and_hold(
        "id:floating-header-float-tool",
        point(px(200.0) - header.x, px(200.0) - header.y),
        DragOptions::default(),
    )
    .unwrap();
    app.wait(std::time::Duration::from_millis(80)).unwrap();
    assert!(
        !app.shows("Drop "),
        "dockable:false header drag must not show a drop indicator; texts={:?}",
        app.screen().texts()
    );
    app.drop_held().unwrap();
    // Moving the floating window updates its bounds without docking `tool`.
    let after_move = "State Center=h([*a]) Float=float-tool:[*tool]:Normal";
    app.wait_for(&format!("text:{after_move}")).unwrap();

    // 3. Programmatic dockPanel, dockWindow, and addPanel are all rejected.
    app.press("id:dock-panel").unwrap();
    app.press("id:dock-panel-left").unwrap();
    app.press("id:dock-win").unwrap();
    app.press("id:add-tool").unwrap();
    app.wait(std::time::Duration::from_millis(80)).unwrap();
    assert!(
        app.shows(after_move),
        "dockable:false panel must reject programmatic docking; texts={:?}",
        app.screen().texts()
    );
}

#[component]
fn AllowedDocksApp() -> impl IntoElement {
    let mut left_initial =
        DockAreaLayout::new(DockLayout::h_split().child(DockLayout::tabs().panel("a"), None));
    left_initial = left_initial.with_floating(
        DockFloatingWindow::new(DockLayout::tabs().panel("tool"))
            .with_id("float-tool")
            .with_bounds(Bounds::new(
                point(px(40.0), px(220.0)),
                size(px(220.0), px(110.0)),
            )),
    );
    let left_layout = signal(left_initial);
    let right_layout = signal(DockAreaLayout::new(
        DockLayout::h_split().child(DockLayout::tabs().panel("x"), None),
    ));
    let left_area = component_ref::<DockArea>();
    let right_area = component_ref::<DockArea>();

    let panels = vec![DockPanelOptions::new("tool").with_allowed_docks(["dock-a"])];
    let float_opts = DockFloating::Options(
        DockFloatingOptions::enabled()
            .with_mode(DockFloatingMode::Inline)
            .with_window_drag_redock(true),
    );

    view()
        .flex_col()
        .child(
            view()
                .flex_row()
                .w(px(800.0))
                .h(px(340.0))
                .child(
                    view().w(px(400.0)).h(px(340.0)).child(
                        dock_area()
                            .group("ws-allowed")
                            .dock_id("dock-a")
                            .compact(Some(false))
                            .layout(move || left_layout.get())
                            .panels(panels.clone())
                            .floating(float_opts.clone())
                            .tab_bar_class("flex-row h-6")
                            .render_tab(|tab: &DockTab| {
                                view()
                                    .test_id(&format!("tab-{}", tab.panel))
                                    .w(px(80.0))
                                    .h(px(24.0))
                                    .child(text(format!("Tab {}", tab.panel)))
                            })
                            .render_panel(|p: &DockPanel| {
                                view().flex_1().child(text(format!("Panel {}", p.id)))
                            })
                            .render_drop_indicator(|drop: &DockDropIndicator| {
                                view()
                                    .test_id("drop-indicator-a")
                                    .flex_1()
                                    .child(text(format!("DropA {:?}", drop.side)))
                            })
                            .on_layout_change(move |n: &DockAreaLayout| left_layout.set(n.clone()))
                            .component_ref(&left_area)
                            .size_full(),
                    ),
                )
                .child(
                    view().w(px(400.0)).h(px(340.0)).child(
                        dock_area()
                            .group("ws-allowed")
                            .dock_id("dock-b")
                            .compact(Some(false))
                            .layout(move || right_layout.get())
                            .panels(panels)
                            .floating(float_opts)
                            .tab_bar_class("flex-row h-6")
                            .render_tab(|tab: &DockTab| {
                                view()
                                    .test_id(&format!("tab-{}", tab.panel))
                                    .w(px(80.0))
                                    .h(px(24.0))
                                    .child(text(format!("Tab {}", tab.panel)))
                            })
                            .render_panel(|p: &DockPanel| {
                                view().flex_1().child(text(format!("Panel {}", p.id)))
                            })
                            .render_drop_indicator(|drop: &DockDropIndicator| {
                                view()
                                    .test_id("drop-indicator-b")
                                    .flex_1()
                                    .child(text(format!("DropB {:?}", drop.side)))
                            })
                            .on_layout_change(move |n: &DockAreaLayout| right_layout.set(n.clone()))
                            .component_ref(&right_area)
                            .size_full(),
                    ),
                ),
        )
        .child(text(move || {
            format!(
                "A=[{}] B=[{}]",
                layout_summary(&left_layout.get()),
                layout_summary(&right_layout.get())
            )
        }))
        .child(
            view()
                .flex_row()
                .child(
                    view()
                        .test_id("add-to-b")
                        .w(px(20.0))
                        .h(px(20.0))
                        .on_press(move || {
                            if let Some(api) = right_area.api::<DockAreaApi>() {
                                api.add_panel("tool".into(), Some(DockPlacement::Center), None);
                            }
                        }),
                )
                .child(
                    view()
                        .test_id("dock-to-a")
                        .w(px(20.0))
                        .h(px(20.0))
                        .on_press(move || {
                            if let Some(api) = left_area.api::<DockAreaApi>() {
                                api.dock_panel("tool".into(), None);
                            }
                        }),
                ),
        )
}

#[test]
fn allowed_docks_permits_listed_dock_a_and_rejects_dock_b() {
    let mut app = start_web(
        nsh_testing::windowed_root::<AllowedDocksApp>(),
        800.0,
        440.0,
    );
    let initial = "A=[Center=[*a] Float=float-tool:[*tool]:] B=[Center=[*x]]";
    app.wait_for(&format!("text:{initial}")).unwrap();

    // 1. Dragging `tool` over `dock-b` (x=600, y=120) must NOT show DropB and must NOT drop into `dock-b`.
    let tab_tool = bounds_of(&app, "tab-tool").center();
    app.drag_and_hold(
        "id:tab-tool",
        point(px(600.0) - tab_tool.x, px(120.0) - tab_tool.y),
        DragOptions::default(),
    )
    .unwrap();
    app.wait(std::time::Duration::from_millis(80)).unwrap();
    assert!(
        !app.shows("DropB"),
        "dock-b must not highlight for allowed_docks=[dock-a]; texts={:?}",
        app.screen().texts()
    );
    app.drop_held().unwrap();
    app.wait(std::time::Duration::from_millis(50)).unwrap();
    assert!(
        app.shows(initial),
        "dropping onto disallowed dock-b must leave layout unchanged; texts={:?}",
        app.screen().texts()
    );

    // 2. Programmatic addPanel onto `dock-b` is rejected.
    app.press("id:add-to-b").unwrap();
    app.wait(std::time::Duration::from_millis(50)).unwrap();
    assert!(
        app.shows(initial),
        "programmatic addPanel onto disallowed dock-b must be rejected; texts={:?}",
        app.screen().texts()
    );

    // 3. Dragging `tool` onto `dock-a`'s center (x=200, y=150) highlights DropA and docks into `dock-a`.
    let tab_tool = bounds_of(&app, "tab-tool").center();
    app.drag_and_hold(
        "id:tab-tool",
        point(px(200.0) - tab_tool.x, px(150.0) - tab_tool.y),
        DragOptions::default(),
    )
    .unwrap();
    app.wait_for("DropA None").unwrap();
    app.drop_held().unwrap();
    app.wait_for("text:A=[Center=h([a *tool])] B=[Center=[*x]]")
        .unwrap();
}

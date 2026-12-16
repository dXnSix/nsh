use super::*;

mod cross_window_drag_and_reparenting {
    use std::cell::RefCell;

    use nsh_macros::component;

    use super::*;
    use crate::{
        Command, EventKind, EventPayload, MountItem, Op, Prop, ROOT_ID, Tag, TouchEvent,
        TouchPhase, TouchPoint,
        desktop::{
            DesktopCommand, DragPhase, WindowDockDragEvent, WindowEvent, WindowMoveDragEvent,
        },
        element::{
            AnyValue, Environment, Interactive as _, IntoElement, JsEvent, ParentElement as _,
            Props, Registry, Rendered, Renderer, ResponderEvent, Root, Signal, TouchClaim,
            desktop::{
                can_open_windows, current_window, main_window, window, window_at_screen_point,
            },
            dynamic, on_key, signal, view, when,
        },
        geometry::{Bounds, point, px, size},
        keymap::{KeyMatch, Keystroke, Modifiers},
        platform::{Idiom, Os},
        tailwind::state,
    };

    thread_local! {
        static FLOAT_SIGNAL: RefCell<Option<Signal<bool>>> = const { RefCell::new(None) };
        static PANEL_KEY_HITS: RefCell<u32> = const { RefCell::new(0) };
        static DRAG_LOG: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
        static RESPONDER_SCREEN: RefCell<Option<Option<Point<Points>>>> = const { RefCell::new(None) };
    }

    #[component]
    fn PanelShortcut() -> impl IntoElement {
        on_key("ctrl+s", |_| {
            PANEL_KEY_HITS.with(|h| *h.borrow_mut() += 1);
        });
        view()
    }

    #[derive(Clone, PartialEq, Props)]
    struct CrossWindowHostProps {
        render_panel: crate::element::Prop<Option<Renderer<String>>>,
    }

    #[component]
    fn CrossWindowHost(props: CrossWindowHostProps) -> impl IntoElement {
        let floated = signal(false);
        FLOAT_SIGNAL.with(|slot| *slot.borrow_mut() = Some(floated));
        let docked_renderer = props.render_panel;
        let floated_renderer = props.render_panel;
        view()
            .child(when(
                move || !floated.get(),
                move || {
                    view().child(dynamic(move || -> Option<Rendered> {
                        docked_renderer
                            .get()
                            .map(|r| r.render("panel-a", "A".to_owned()))
                    }))
                },
            ))
            .child(
                window()
                    .id("float-1")
                    .default_size(size(px(320.0), px(240.0)))
                    .open(floated)
                    .content(move || {
                        view().child(dynamic(move || -> Option<Rendered> {
                            floated_renderer
                                .get()
                                .map(|r| r.render("panel-a", "A".to_owned()))
                        }))
                    }),
            )
    }

    #[test]
    fn render_slot_reparenting_across_windows_preserves_node_clears_state_and_rebinds_keymap() {
        PANEL_KEY_HITS.with(|h| *h.borrow_mut() = 0);
        FLOAT_SIGNAL.with(|s| *s.borrow_mut() = None);

        let mut c = core();
        c.set_environment(Environment {
            os: Os::Windows,
            ..Default::default()
        });
        let mut registry = Registry::new();
        registry.register::<CrossWindowHost>();
        registry.register::<PanelShortcut>();
        c.set_components(registry);

        apply(
            &mut c,
            vec![
                Op::Create {
                    id: 2,
                    tag: Tag::View,
                },
                Op::SetProp {
                    id: 2,
                    prop: Prop::Component(std::any::type_name::<CrossWindowHost>().into()),
                },
                Op::SetProp {
                    id: 2,
                    prop: Prop::RustProp(
                        "renderPanel",
                        Some(AnyValue::new(Some(Renderer::<String>::__js_of(
                            "renderPanel",
                            2,
                        )))),
                    ),
                },
                Op::Insert {
                    parent: ROOT_ID,
                    child: 2,
                    before: None,
                },
            ],
        );
        let _ = c.commit().unwrap();
        let mut events = Vec::new();
        c.take_events(&mut events);
        assert!(
            events.iter().any(
                |e| matches!(e, JsEvent::Render { host: 2, key, .. } if key.as_ref() == "panel-a")
            ),
            "expected initial Render event for panel-a, got {events:?}"
        );

        // JS creates holder 100 containing a focusable view 102 and a nested
        // Rust component 104 that registers a window-scoped `ctrl+s` shortcut.
        let holder: NodeId = 100;
        let inner_input: NodeId = 102;
        let shortcut_host: NodeId = 104;
        apply(
            &mut c,
            vec![
                Op::Create {
                    id: holder,
                    tag: Tag::View,
                },
                Op::SetProp {
                    id: holder,
                    prop: Prop::ComponentRender("renderPanel\u{1f}panel-a".into()),
                },
                Op::Create {
                    id: inner_input,
                    tag: Tag::View,
                },
                Op::Insert {
                    parent: holder,
                    child: inner_input,
                    before: None,
                },
                Op::Create {
                    id: shortcut_host,
                    tag: Tag::View,
                },
                Op::SetProp {
                    id: shortcut_host,
                    prop: Prop::Component(std::any::type_name::<PanelShortcut>().into()),
                },
                Op::Insert {
                    parent: holder,
                    child: shortcut_host,
                    before: None,
                },
                Op::Insert {
                    parent: 2,
                    child: holder,
                    before: None,
                },
            ],
        );
        let batch = c.commit().unwrap();
        let holder_key = c.key(holder).unwrap();
        assert_eq!(c.key_window(holder_key), ROOT_ID);

        // Confirm `ctrl+s` is bound in ROOT_ID initially.
        let ctrl_s = Keystroke::parse("ctrl+s", Os::Windows).unwrap();
        let initial_keymap = batch
            .items
            .iter()
            .rev()
            .find_map(|item| match item {
                MountItem::Keymap(k) => Some(k.clone()),
                _ => None,
            })
            .expect("initial keymap mounted");
        assert!(
            matches!(
                initial_keymap.find_at(ROOT_ID, ctrl_s, false, false, false),
                KeyMatch::Fire(_)
            ),
            "ctrl+s should match in ROOT_ID before float"
        );

        // Put focus, hover, and pressed state on `inner_input` while docked in Window A.
        c.set_states(
            inner_input,
            state::FOCUSED | state::HOVERED | state::PRESSED,
        );
        let _ = c.commit();
        assert!(c.focus.is_some());
        let inner_key = c.key(inner_input).unwrap();
        assert_ne!(c.nodes[inner_key as usize].states & state::FOCUSED, 0);
        assert_ne!(c.nodes[inner_key as usize].states & state::HOVERED, 0);
        assert_ne!(c.nodes[inner_key as usize].states & state::PRESSED, 0);

        // Tear off: move panel-a into floating window "float-1".
        {
            let _entered = c.components.runtime.enter();
            FLOAT_SIGNAL.with(|s| s.borrow().unwrap().set(true));
        }
        let move_batch = c.commit().unwrap();

        // 1. Zero Unrender events emitted!
        events.clear();
        c.take_events(&mut events);
        assert!(
            !events.iter().any(|e| matches!(e, JsEvent::Unrender { .. })),
            "moving a RenderSlot across windows must never emit Unrender: {events:?}"
        );

        // 2. Floating window opened and holder 100 preserved inside it!
        let float_win_id = move_batch
            .items
            .iter()
            .find_map(|item| match item {
                MountItem::Command {
                    id,
                    command: Command::Desktop(cmd),
                } if matches!(cmd.as_ref(), DesktopCommand::OpenWindow(_)) => Some(*id),
                _ => None,
            })
            .expect("float-1 window opened");
        let holder_key = c.key(holder).unwrap();
        assert_eq!(c.key_window(holder_key), float_win_id);

        // 3. Stale focus, hover, and press were cleared on the moved subtree, and Blur sent!
        assert!(
            c.focus.is_none(),
            "stale focus must be cleared on cross-window move"
        );
        assert_eq!(c.nodes[inner_key as usize].states & state::FOCUSED, 0);
        assert_eq!(c.nodes[inner_key as usize].states & state::HOVERED, 0);
        assert_eq!(c.nodes[inner_key as usize].states & state::PRESSED, 0);
        assert!(
            move_batch.items.iter().any(|item| matches!(
                item,
                MountItem::Command {
                    id,
                    command: Command::Blur
                } if *id == inner_input
            )),
            "expected Command::Blur for moved focused node"
        );

        // 4. Both old window root (ROOT_ID) and new window root (float_win_id) laid out cleanly.
        assert!(
            !c.layout.dirty(c.nodes[c.root as usize].layout.unwrap()),
            "old window root should have been laid out"
        );
        let float_key = c.key(float_win_id).unwrap();
        assert!(
            !c.layout.dirty(c.nodes[float_key as usize].layout.unwrap()),
            "new window root should have been laid out"
        );

        // 5. Window-scoped `ctrl+s` keymap binding followed PanelShortcut into float_win_id!
        let moved_keymap = move_batch
            .items
            .iter()
            .rev()
            .find_map(|item| match item {
                MountItem::Keymap(k) => Some(k.clone()),
                _ => None,
            })
            .expect("updated keymap mounted after cross-window move");
        assert!(
            matches!(
                moved_keymap.find_at(float_win_id, ctrl_s, false, false, false),
                KeyMatch::Fire(_)
            ),
            "ctrl+s must match inside floating window {float_win_id}"
        );
        assert!(
            matches!(
                moved_keymap.find_at(ROOT_ID, ctrl_s, false, false, false),
                KeyMatch::None
            ),
            "ctrl+s must no longer match in ROOT_ID after moving to {float_win_id}"
        );

        // 6. Dock back into Window A: zero Unrender, keymap follows back to ROOT_ID!
        {
            let _entered = c.components.runtime.enter();
            FLOAT_SIGNAL.with(|s| s.borrow().unwrap().set(false));
        }
        let back_batch = c.commit().unwrap();
        events.clear();
        c.take_events(&mut events);
        assert!(
            !events.iter().any(|e| matches!(e, JsEvent::Unrender { .. })),
            "docking back must never emit Unrender: {events:?}"
        );
        assert_eq!(c.key_window(c.key(holder).unwrap()), ROOT_ID);
        let back_keymap = back_batch
            .items
            .iter()
            .rev()
            .find_map(|item| match item {
                MountItem::Keymap(k) => Some(k.clone()),
                _ => None,
            })
            .expect("updated keymap mounted after docking back");
        assert!(
            matches!(
                back_keymap.find_at(ROOT_ID, ctrl_s, false, false, false),
                KeyMatch::Fire(_)
            ),
            "ctrl+s must follow panel back to ROOT_ID"
        );
    }

    #[test]
    fn render_slot_dock_back_with_released_focus_in_closing_window_does_not_panic() {
        PANEL_KEY_HITS.with(|h| *h.borrow_mut() = 0);
        FLOAT_SIGNAL.with(|s| *s.borrow_mut() = None);

        let mut c = core();
        c.set_environment(Environment {
            os: Os::Windows,
            ..Default::default()
        });
        let mut registry = Registry::new();
        registry.register::<CrossWindowHost>();
        registry.register::<PanelShortcut>();
        c.set_components(registry);

        apply(
            &mut c,
            vec![
                Op::Create {
                    id: 2,
                    tag: Tag::View,
                },
                Op::SetProp {
                    id: 2,
                    prop: Prop::Component(std::any::type_name::<CrossWindowHost>().into()),
                },
                Op::SetProp {
                    id: 2,
                    prop: Prop::RustProp(
                        "renderPanel",
                        Some(AnyValue::new(Some(Renderer::<String>::__js_of(
                            "renderPanel",
                            2,
                        )))),
                    ),
                },
                Op::Insert {
                    parent: ROOT_ID,
                    child: 2,
                    before: None,
                },
            ],
        );
        let _ = c.commit().unwrap();
        let holder: NodeId = 100;
        apply(
            &mut c,
            vec![
                Op::Create {
                    id: holder,
                    tag: Tag::View,
                },
                Op::SetProp {
                    id: holder,
                    prop: Prop::ComponentRender("renderPanel\u{1f}panel-a".into()),
                },
                Op::Insert {
                    parent: 2,
                    child: holder,
                    before: None,
                },
            ],
        );
        let _ = c.commit().unwrap();

        // Tear off into floating window "float-1".
        {
            let _entered = c.components.runtime.enter();
            FLOAT_SIGNAL.with(|s| s.borrow().unwrap().set(true));
        }
        let move_batch = c.commit().unwrap();
        let float_win_id = move_batch
            .items
            .iter()
            .find_map(|item| match item {
                MountItem::Command {
                    id,
                    command: Command::Desktop(cmd),
                } if matches!(cmd.as_ref(), DesktopCommand::OpenWindow(_)) => Some(*id),
                _ => None,
            })
            .expect("float-1 window opened");
        assert_eq!(c.key_window(c.key(holder).unwrap()), float_win_id);

        // Focus a node belonging to the floating window itself (not inside `holder`)
        // so closing the floating window releases the focused node before `flush_renders`
        // runs `on_cross_window_move` for `holder`.
        let float_content_id = c.nodes[c.key(float_win_id).unwrap() as usize]
            .children
            .first()
            .map(|&k| c.nodes[k as usize].id)
            .expect("floating window content node");
        c.set_states(float_content_id, state::FOCUSED | state::PRESSED);
        let _ = c.commit();
        assert!(c.focus.is_some());

        // Dock back into main window: must not panic on the released focus key,
        // must detach & move `holder` cleanly back to ROOT_ID, and emit zero Unrender.
        {
            let _entered = c.components.runtime.enter();
            FLOAT_SIGNAL.with(|s| s.borrow().unwrap().set(false));
        }
        let back_batch = c.commit().unwrap();
        let mut events = Vec::new();
        c.take_events(&mut events);
        assert!(
            !events.iter().any(|e| matches!(e, JsEvent::Unrender { .. })),
            "docking back must never emit Unrender: {events:?}"
        );
        assert!(
            c.focus.is_none(),
            "stale focus from closed floating window must be cleared"
        );
        assert_eq!(c.key_window(c.key(holder).unwrap()), ROOT_ID);
        assert!(
            back_batch
                .items
                .iter()
                .any(|item| matches!(item, MountItem::Delete { id } if *id == float_win_id)),
            "closing floating window must emit MountItem::Delete for float_win_id"
        );
    }

    #[component]
    fn DragEventsHost() -> impl IntoElement {
        main_window().on_move_drag(|e: &WindowMoveDragEvent| {
            DRAG_LOG.with(|log| {
                log.borrow_mut()
                    .push(format!("main:move:{:?}:alt={}", e.phase, e.modifiers.alt))
            });
        });
        main_window().on_dock_drag(|e: &WindowDockDragEvent| {
            DRAG_LOG.with(|log| {
                log.borrow_mut()
                    .push(format!("main:dock:{:?}:{}", e.phase, e.token))
            });
        });
        view().child(
            window()
                .id("floater")
                .on_move_drag(|e| {
                    DRAG_LOG.with(|log| {
                        log.borrow_mut().push(format!(
                            "builder:move:{:?}:{:.0},{:.0}:alt={}",
                            e.phase, e.cursor.x.0, e.cursor.y.0, e.modifiers.alt
                        ))
                    });
                })
                .on_dock_drag(|e| {
                    DRAG_LOG.with(|log| {
                        log.borrow_mut()
                            .push(format!("builder:dock:{:?}:{}", e.phase, e.token))
                    });
                })
                .content(|| {
                    let this = current_window();
                    this.on_move_drag(|e| {
                        DRAG_LOG
                            .with(|log| log.borrow_mut().push(format!("ref:move:{:?}", e.phase)));
                    });
                    this.on_dock_drag(|e| {
                        DRAG_LOG.with(|log| {
                            log.borrow_mut()
                                .push(format!("ref:dock:{:?}:{}", e.phase, e.token))
                        });
                    });
                    view()
                }),
        )
    }

    #[test]
    fn move_drag_dock_drag_and_window_at_screen_point_route_cleanly() {
        DRAG_LOG.with(|log| log.borrow_mut().clear());

        let mut c = core();
        c.set_environment(Environment {
            os: Os::Windows,
            ..Default::default()
        });
        c.mount_root(&Root::of::<DragEventsHost>());
        let batch = c.commit().unwrap();
        let floater = batch
            .items
            .iter()
            .find_map(|item| match item {
                MountItem::Command {
                    id,
                    command: Command::Desktop(cmd),
                } if matches!(cmd.as_ref(), DesktopCommand::OpenWindow(_)) => Some(*id),
                _ => None,
            })
            .expect("floater opened");

        let bounds = Bounds::new(point(px(100.0), px(120.0)), size(px(300.0), px(200.0)));
        let alt_mods = Modifiers {
            alt: true,
            ..Default::default()
        };

        // Route MoveDrag and DockDrag on own window.
        c.component_event(
            floater,
            EventKind::Window,
            &EventPayload::Window(Box::new(WindowEvent::MoveDrag {
                phase: DragPhase::Move,
                cursor: point(px(150.0), px(130.0)),
                bounds,
                modifiers: alt_mods,
            })),
        );
        c.component_event(
            floater,
            EventKind::Window,
            &EventPayload::Window(Box::new(WindowEvent::DockDrag {
                phase: DragPhase::End,
                token: "dock:ws:1".into(),
                local: Some(point(px(40.0), px(50.0))),
                modifiers: Modifiers::default(),
            })),
        );
        // Route MoveDrag and DockDrag on main window (ROOT_ID).
        c.component_event(
            ROOT_ID,
            EventKind::Window,
            &EventPayload::Window(Box::new(WindowEvent::MoveDrag {
                phase: DragPhase::Start,
                cursor: point(px(10.0), px(10.0)),
                bounds,
                modifiers: Modifiers::default(),
            })),
        );
        c.component_event(
            ROOT_ID,
            EventKind::Window,
            &EventPayload::Window(Box::new(WindowEvent::DockDrag {
                phase: DragPhase::Cancel,
                token: "dock:ws:2".into(),
                local: None,
                modifiers: Modifiers::default(),
            })),
        );
        let _ = c.commit();

        assert_eq!(
            DRAG_LOG.with(|log| log.borrow().clone()),
            vec![
                "builder:move:Move:150,130:alt=true",
                "ref:move:Move",
                "builder:dock:End:dock:ws:1",
                "ref:dock:End:dock:ws:1",
                "main:move:Start:alt=false",
                "main:dock:Cancel:dock:ws:2",
            ]
        );

        // Query WindowAtScreenPoint and settle with WindowEvent::WindowAtScreenPoint.
        let answer = {
            let _entered = c.components.runtime.enter();
            main_window().start_dock_drag("dock:ws:3", Some(size(px(200.0), px(120.0))));
            assert_eq!(main_window().node_id(), Some(ROOT_ID));
            window_at_screen_point(point(px(180.0), px(160.0)), vec![floater])
        };
        c.run_component_tasks();
        let query_batch = c.commit().unwrap();
        let mut call_id = None;
        let mut saw_start_dock_drag = false;
        for item in &query_batch.items {
            if let MountItem::Command {
                id,
                command: Command::Desktop(cmd),
            } = item
            {
                match cmd.as_ref() {
                    DesktopCommand::WindowAtScreenPoint {
                        call,
                        point: pt,
                        exclude,
                    } => {
                        assert_eq!(*id, ROOT_ID);
                        assert_eq!(*pt, point(px(180.0), px(160.0)));
                        assert_eq!(exclude, &[floater]);
                        call_id = Some(*call);
                    }
                    DesktopCommand::StartDockDrag {
                        token,
                        preview_size,
                    } => {
                        assert_eq!(token, "dock:ws:3");
                        assert_eq!(*preview_size, Some(size(px(200.0), px(120.0))));
                        saw_start_dock_drag = true;
                    }
                    _ => {}
                }
            }
        }
        assert!(saw_start_dock_drag);
        let call = call_id.expect("WindowAtScreenPoint command emitted");
        assert!(c.component_event(
            ROOT_ID,
            EventKind::Window,
            &EventPayload::Window(Box::new(WindowEvent::WindowAtScreenPoint {
                call,
                window: Some(ROOT_ID),
            })),
        ));
        let waker = std::task::Waker::noop();
        let mut cx = std::task::Context::from_waker(waker);
        match std::pin::pin!(answer).poll(&mut cx) {
            std::task::Poll::Ready(found) => assert_eq!(found, Some(ROOT_ID)),
            std::task::Poll::Pending => panic!("WindowAtScreenPoint answer should be ready"),
        }
    }

    #[test]
    fn desktop_ordered_windows_emits_command_deduplicates_and_settles_js_and_rust() {
        use std::future::Future as _;

        use crate::{
            desktop::{DesktopCommand, OpenWindow, WindowEvent, WindowOptions},
            element::desktop::ordered_windows,
        };

        let mut c = core();
        c.set_environment(Environment {
            os: Os::Windows,
            ..Default::default()
        });
        let win1: NodeId = 20;
        let win2: NodeId = 22;
        for (id, name) in [(win1, "main"), (win2, "panel")] {
            let open = OpenWindow {
                options: WindowOptions::new(name),
                ..Default::default()
            };
            for op in [
                Op::Create {
                    id,
                    tag: Tag::Modal,
                },
                Op::Insert {
                    parent: ROOT_ID,
                    child: id,
                    before: None,
                },
                Op::Command {
                    id,
                    command: Command::Desktop(Box::new(DesktopCommand::OpenWindow(Box::new(open)))),
                },
            ] {
                c.apply(op).expect("open window");
            }
        }
        let _ = c.commit();

        // 1. Rust `ordered_windows()` emits DesktopCommand::OrderedWindows on ROOT_ID.
        let answer = {
            let _entered = c.components.runtime.enter();
            ordered_windows()
        };
        c.run_component_tasks();
        let batch = c.commit().expect("commit ordered_windows");
        let rust_call = batch
            .items
            .iter()
            .find_map(|item| match item {
                MountItem::Command {
                    id: ROOT_ID,
                    command: Command::Desktop(cmd),
                } => match cmd.as_ref() {
                    DesktopCommand::OrderedWindows { call } => Some(*call),
                    _ => None,
                },
                _ => None,
            })
            .expect("DesktopCommand::OrderedWindows emitted on ROOT_ID");
        assert!(c.component_event(
            ROOT_ID,
            EventKind::Window,
            &EventPayload::Window(Box::new(WindowEvent::OrderedWindows {
                call: rust_call,
                windows: vec![win2, win1, win2],
            })),
        ));
        let waker = std::task::Waker::noop();
        let mut cx = std::task::Context::from_waker(waker);
        match std::pin::pin!(answer).poll(&mut cx) {
            std::task::Poll::Ready(ids) => assert_eq!(ids, vec![win2, win1]),
            std::task::Poll::Pending => panic!("ordered_windows answer should be ready"),
        }

        // 2. JS `Op::OrderedWindows` emits DesktopCommand::OrderedWindows and settles JsEvent::Reply.
        c.apply(Op::OrderedWindows { call: 99 }).expect("apply op");
        let js_batch = c.commit().expect("commit js ordered_windows");
        let js_call = js_batch
            .items
            .iter()
            .find_map(|item| match item {
                MountItem::Command {
                    id: ROOT_ID,
                    command: Command::Desktop(cmd),
                } => match cmd.as_ref() {
                    DesktopCommand::OrderedWindows { call } => Some(*call),
                    _ => None,
                },
                _ => None,
            })
            .expect("JS DesktopCommand::OrderedWindows emitted");
        assert!(c.component_event(
            ROOT_ID,
            EventKind::Window,
            &EventPayload::Window(Box::new(WindowEvent::OrderedWindows {
                call: js_call,
                windows: vec![win1, win2],
            })),
        ));
        c.run_component_tasks();
        let _ = c.commit();
        let mut events = Vec::new();
        c.take_events(&mut events);
        assert!(
            events.iter().any(|e| matches!(
                e,
                crate::element::JsEvent::Reply {
                    call: 99,
                    result: Ok(_)
                }
            )),
            "expected Reply Ok for call 99, got {events:?}"
        );
    }

    #[test]
    fn desktop_ordered_windows_non_desktop_and_timeout_fallback() {
        use std::future::Future as _;

        use crate::{
            desktop::{DesktopCommand, OpenWindow, WindowOptions},
            element::desktop::ordered_windows,
        };

        // 1. Non-desktop settles immediately with [ROOT_ID] and emits no DesktopCommand.
        let mut mobile = core();
        mobile.set_environment(Environment {
            os: Os::Ios,
            ..Default::default()
        });
        let mobile_answer = {
            let _entered = mobile.components.runtime.enter();
            ordered_windows()
        };
        mobile.run_component_tasks();
        let batch = mobile.commit();
        let emitted = batch.is_some_and(|b| {
            b.items.iter().any(|item| {
                matches!(
                    item,
                    MountItem::Command {
                        command: Command::Desktop(cmd),
                        ..
                    } if matches!(cmd.as_ref(), DesktopCommand::OrderedWindows { .. })
                )
            })
        });
        assert!(
            !emitted,
            "non-desktop must not emit DesktopCommand::OrderedWindows"
        );
        let waker = std::task::Waker::noop();
        let mut cx = std::task::Context::from_waker(waker);
        match std::pin::pin!(mobile_answer).poll(&mut cx) {
            std::task::Poll::Ready(ids) => assert_eq!(ids, vec![ROOT_ID]),
            std::task::Poll::Pending => {
                panic!("non-desktop ordered_windows must resolve immediately")
            }
        }

        // 2. Desktop timeout falls back to currently open windows in opening order.
        let mut desktop = core();
        desktop.set_environment(Environment {
            os: Os::Windows,
            ..Default::default()
        });
        let first: NodeId = 30;
        let second: NodeId = 32;
        for (id, name) in [(first, "main"), (second, "floater")] {
            let open = OpenWindow {
                options: WindowOptions::new(name),
                ..Default::default()
            };
            for op in [
                Op::Create {
                    id,
                    tag: Tag::Modal,
                },
                Op::Insert {
                    parent: ROOT_ID,
                    child: id,
                    before: None,
                },
                Op::Command {
                    id,
                    command: Command::Desktop(Box::new(DesktopCommand::OpenWindow(Box::new(open)))),
                },
            ] {
                desktop.apply(op).expect("open window");
            }
        }
        let _ = desktop.commit();

        let timed_out_answer = {
            let _entered = desktop.components.runtime.enter();
            ordered_windows()
        };
        desktop.run_component_tasks();
        let batch = desktop.commit().expect("commit ordered_windows");
        let call = batch
            .items
            .iter()
            .find_map(|item| match item {
                MountItem::Command {
                    id: ROOT_ID,
                    command: Command::Desktop(cmd),
                } => match cmd.as_ref() {
                    DesktopCommand::OrderedWindows { call } => Some(*call),
                    _ => None,
                },
                _ => None,
            })
            .expect("OrderedWindows command emitted");
        desktop.timeout_ordered_windows(call);
        match std::pin::pin!(timed_out_answer).poll(&mut cx) {
            std::task::Poll::Ready(ids) => assert_eq!(ids, vec![first, second]),
            std::task::Poll::Pending => panic!("timed out ordered_windows must settle"),
        }
    }

    #[test]
    fn desktop_native_window_emits_js_lifecycle_and_forwards_window_events() {
        use std::cell::RefCell;

        use crate::{
            desktop::{DesktopCommand, WindowEvent, WindowMode, WindowPlacement, WindowState},
            element::desktop::window,
        };

        thread_local! {
            static OPEN_SIG: RefCell<Option<Signal<bool>>> = const { RefCell::new(None) };
            static RUST_SAW_STATE: Cell<bool> = const { Cell::new(false) };
        }
        RUST_SAW_STATE.with(|f| f.set(false));

        #[component]
        fn RustFloaterHost() -> impl IntoElement {
            let open = signal(true);
            OPEN_SIG.with(|slot| *slot.borrow_mut() = Some(open));
            view().child(
                window()
                    .id("dock-floating-test-1")
                    .open(move || open.get())
                    .content(|| {
                        let win = current_window();
                        crate::element::effect(move || {
                            if win.state().is_some() {
                                RUST_SAW_STATE.with(|f| f.set(true));
                            }
                        });
                        view()
                    }),
            )
        }

        let mut c = core();
        c.set_environment(Environment {
            os: Os::Windows,
            ..Default::default()
        });
        c.mount_root(&Root::of::<RustFloaterHost>());
        let batch = c.commit().unwrap();
        let floater = batch
            .items
            .iter()
            .find_map(|item| match item {
                MountItem::Command {
                    id,
                    command: Command::Desktop(cmd),
                } if matches!(cmd.as_ref(), DesktopCommand::OpenWindow(_)) => Some(*id),
                _ => None,
            })
            .expect("Rust window opened");
        assert_eq!(floater % 2, 1, "Rust window node id must be odd");

        // Opening emits JsEvent::NativeWindowOpened with the window's id and string key.
        let mut events = Vec::new();
        c.take_events(&mut events);
        assert!(
            events.iter().any(|e| matches!(
                e,
                crate::element::JsEvent::NativeWindowOpened {
                    id,
                    key,
                    parent: None,
                } if *id == floater && key == "dock-floating-test-1"
            )),
            "expected NativeWindowOpened for {floater}, got {events:?}"
        );

        // Platform WindowEvent::State updates Rust listeners AND returns false so
        // nsh-engine forwards the event to JS proxy handles too.
        let bounds = Bounds::new(point(px(120.0), px(80.0)), size(px(400.0), px(300.0)));
        let state = WindowState::new(bounds, WindowPlacement::new(WindowMode::Normal, bounds));
        let handled = c.component_event(
            floater,
            EventKind::Window,
            &EventPayload::Window(Box::new(WindowEvent::State(Box::new(state)))),
        );
        assert!(
            !handled,
            "WindowEvent::State on a Rust-opened window must also forward to JS"
        );
        assert!(
            RUST_SAW_STATE.with(|f| f.get()),
            "Rust window listener must still receive WindowEvent::State"
        );

        // Closing the Rust window emits JsEvent::NativeWindowClosed.
        {
            let _entered = c.components.runtime.enter();
            OPEN_SIG.with(|slot| slot.borrow().unwrap().set(false));
        }
        let _ = c.commit();
        events.clear();
        c.take_events(&mut events);
        assert!(
            events.iter().any(|e| matches!(
                e,
                crate::element::JsEvent::NativeWindowClosed { id } if *id == floater
            )),
            "expected NativeWindowClosed for {floater}, got {events:?}"
        );
    }

    #[test]
    fn can_open_windows_respects_platform_and_access_policy() {
        // Desktop unrestricted -> true.
        let mut c = core();
        c.set_environment(Environment {
            os: Os::Windows,
            ..Default::default()
        });
        {
            let _entered = c.components.runtime.enter();
            assert!(can_open_windows());
        }

        // Desktop with restricted access (no `windows` capability) -> false.
        let denied = std::sync::Arc::new(crate::access::Access {
            declared: crate::access::Capabilities::from_json(&serde_json::json!({})).unwrap(),
            granted: None,
        });
        c.set_access(denied);
        {
            let _entered = c.components.runtime.enter();
            assert!(!can_open_windows());
        }

        // Desktop with `windows: true` capability -> true.
        let granted = std::sync::Arc::new(crate::access::Access {
            declared: crate::access::Capabilities::from_json(&serde_json::json!({
                "windows": true
            }))
            .unwrap(),
            granted: None,
        });
        c.set_access(granted);
        {
            let _entered = c.components.runtime.enter();
            assert!(can_open_windows());
        }

        // Terminal idiom on desktop -> false.
        c.set_environment(Environment {
            os: Os::Linux,
            idiom: Idiom::Terminal,
            ..Default::default()
        });
        {
            let _entered = c.components.runtime.enter();
            assert!(!can_open_windows());
        }

        // Mobile OS -> false.
        c.set_environment(Environment {
            os: Os::Ios,
            ..Default::default()
        });
        {
            let _entered = c.components.runtime.enter();
            assert!(!can_open_windows());
        }
    }

    #[component]
    fn ScreenTouchTarget() -> impl IntoElement {
        view()
            .claim_touches(TouchClaim::on_start())
            .on_responder_grant(|e: &ResponderEvent| {
                RESPONDER_SCREEN.with(|slot| *slot.borrow_mut() = Some(e.screen));
            })
    }

    #[test]
    fn touch_point_screen_propagates_to_responder_event() {
        RESPONDER_SCREEN.with(|s| *s.borrow_mut() = None);
        let mut c = core();
        c.mount_root(&Root::of::<ScreenTouchTarget>());
        let batch = c.commit().unwrap();
        let target = batch
            .items
            .iter()
            .find_map(|item| match item {
                MountItem::Events { id, events } if events.contains(EventKind::Touch) => Some(*id),
                _ => None,
            })
            .expect("touch listener mounted");

        let screen_pt = point(px(320.0), px(240.0));
        let touch = EventPayload::Touch(Box::new(TouchEvent {
            phase: TouchPhase::Start,
            timestamp: 1.0,
            modifiers: Modifiers::default(),
            activated: None,
            window_id: None,
            points: vec![TouchPoint {
                id: 1,
                target,
                path: vec![target],
                page: point(px(20.0), px(40.0)),
                location: point(px(20.0), px(40.0)),
                changed: true,
                pointer_type: crate::PointerType::Mouse,
                pressure: 0.5,
                tilt_x: 0.0,
                tilt_y: 0.0,
                coalesced: Vec::new(),
                eraser: false,
                barrel: false,
                screen: Some(screen_pt),
            }],
        }));
        c.component_event(ROOT_ID, EventKind::Touch, &touch);
        assert_eq!(
            RESPONDER_SCREEN.with(|s| *s.borrow()),
            Some(Some(screen_pt))
        );
    }

    #[derive(Clone, Debug, PartialEq, Eq)]
    struct ScreenScopeTag(&'static str);

    type WindowCtxProbe = Option<(Option<ScreenScopeTag>, String, Option<NodeId>)>;

    thread_local! {
        static WINDOW_CTX_PROBE: RefCell<WindowCtxProbe> = const { RefCell::new(None) };
        static WINDOW_CTX_DOCK_DRAG: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    }

    #[component]
    fn WindowAndContextProbe() -> impl IntoElement {
        let tag = crate::element::use_context::<ScreenScopeTag>();
        let win = current_window();
        WINDOW_CTX_PROBE.with(|slot| {
            *slot.borrow_mut() = Some((tag, win.id().to_owned(), win.node_id()));
        });
        win.on_dock_drag(|e| {
            WINDOW_CTX_DOCK_DRAG.with(|log| log.borrow_mut().push(e.token.clone()));
        });
        view()
    }

    #[test]
    fn js_window_adopted_live_owner_receives_window_ref_while_preserving_context() {
        WINDOW_CTX_PROBE.with(|slot| *slot.borrow_mut() = None);
        WINDOW_CTX_DOCK_DRAG.with(|log| log.borrow_mut().clear());

        let mut c = core();
        c.set_environment(Environment {
            os: Os::Windows,
            ..Default::default()
        });
        let mut registry = Registry::new();
        registry.register::<WindowAndContextProbe>();
        c.set_components(registry);

        let studio_win: NodeId = 10;
        let comp_host: NodeId = 20;

        // Open a JS-managed `<Window id="studio">` at `studio_win`.
        let open = crate::desktop::OpenWindow {
            options: crate::desktop::WindowOptions::new("studio"),
            ..Default::default()
        };
        apply(
            &mut c,
            vec![
                Op::Create {
                    id: studio_win,
                    tag: Tag::Modal,
                },
                Op::Insert {
                    parent: ROOT_ID,
                    child: studio_win,
                    before: None,
                },
                Op::Command {
                    id: studio_win,
                    command: Command::Desktop(Box::new(DesktopCommand::OpenWindow(Box::new(open)))),
                },
            ],
        );
        let _ = c.commit().unwrap();

        // Simulate JS `useScreenScope()` creating a live detached owner with
        // custom context and no `WindowRef`, then placing a Rust component
        // (`<DockArea>`) under that tied owner inside `studio_win`.
        let tied_owner = {
            let _entered = c.components.runtime.enter();
            let (owner, ()) = crate::element::Owner::detached().run(|| {
                crate::element::create_root(|| {
                    crate::element::provide_context(ScreenScopeTag("studio-scope"));
                })
            });
            crate::element::reactive::set_component_owner(comp_host, owner);
            owner
        };

        apply(
            &mut c,
            vec![
                Op::Create {
                    id: comp_host,
                    tag: Tag::View,
                },
                Op::SetProp {
                    id: comp_host,
                    prop: Prop::Component(std::any::type_name::<WindowAndContextProbe>().into()),
                },
                Op::Insert {
                    parent: studio_win,
                    child: comp_host,
                    before: None,
                },
            ],
        );
        let _ = c.commit().unwrap();

        assert_eq!(
            WINDOW_CTX_PROBE.with(|slot| slot.borrow().clone()),
            Some((
                Some(ScreenScopeTag("studio-scope")),
                "studio".to_owned(),
                Some(studio_win),
            )),
            "component adopted under a live tied owner inside a JS <Window> must see both its existing context and the JS window's WindowRef"
        );

        // Verify `WindowEvent::DockDrag` dispatched on `studio_win` reaches
        // `current_window().on_dock_drag(...)` registered by the component.
        c.component_event(
            studio_win,
            EventKind::Window,
            &EventPayload::Window(Box::new(WindowEvent::DockDrag {
                phase: DragPhase::Move,
                token: "dock:studio-main:1".into(),
                local: Some(point(px(24.0), px(12.0))),
                modifiers: Modifiers::default(),
            })),
        );
        assert_eq!(
            WINDOW_CTX_DOCK_DRAG.with(|log| log.borrow().clone()),
            vec!["dock:studio-main:1"]
        );

        let _entered = c.components.runtime.enter();
        tied_owner.dispose();
    }
}

#[test]
fn measure_reports_window_id_and_screen_position_including_after_reparent() {
    use crate::desktop::{
        DesktopCommand, OpenWindow, WindowEvent, WindowMode, WindowOptions, WindowPlacement,
        WindowState,
    };

    let mut c = core();
    let main_bounds = rect(100.0, 50.0, 800.0, 600.0);
    let main_state = WindowState::new(
        main_bounds,
        WindowPlacement::new(WindowMode::Normal, main_bounds),
    );
    c.set_environment(crate::element::Environment {
        os: crate::platform::Os::Windows,
        window_state: Some(main_state),
        ..Default::default()
    });

    // Main window child at (10, 20) inside ROOT_ID.
    let box_id: NodeId = 10;
    add(
        &mut c,
        box_id,
        Tag::View,
        ROOT_ID,
        &[
            ("marginLeft", StyleValue::Number(10.0)),
            ("marginTop", StyleValue::Number(20.0)),
            ("width", StyleValue::Number(120.0)),
            ("height", StyleValue::Number(40.0)),
        ],
    );

    // Secondary floating window opened on a Modal root.
    let float_win: NodeId = 20;
    apply(
        &mut c,
        vec![
            Op::Create {
                id: float_win,
                tag: Tag::Modal,
            },
            Op::Insert {
                parent: ROOT_ID,
                child: float_win,
                before: None,
            },
            Op::Command {
                id: float_win,
                command: Command::Desktop(Box::new(DesktopCommand::OpenWindow(Box::new(
                    OpenWindow {
                        options: WindowOptions::new("dock-floating-1-float-1"),
                        ..OpenWindow::default()
                    },
                )))),
            },
        ],
    );
    c.set_root_size(float_win, size_pt(400.0, 300.0), Default::default());
    let float_bounds = rect(500.0, 200.0, 400.0, 300.0);
    let float_state = WindowState::new(
        float_bounds,
        WindowPlacement::new(WindowMode::Normal, float_bounds),
    );
    c.component_event(
        float_win,
        EventKind::Window,
        &EventPayload::Window(Box::new(WindowEvent::State(Box::new(float_state)))),
    );
    c.commit().unwrap();

    // Measure while inside main window.
    let m_main = c.measure(box_id).expect("measured in main");
    assert_eq!(m_main.window_id.as_deref(), Some("main"));
    assert_eq!(m_main.page, point(px(10.0), px(20.0)));
    assert_eq!(m_main.screen, Some(point(px(110.0), px(70.0))));

    // Command::Measure serializes windowId and screenPosition.
    c.apply(Op::Command {
        id: box_id,
        command: Command::Measure { call: 11 },
    })
    .unwrap();
    let _ = c.commit();
    let json_main = js_events(&mut c)
        .into_iter()
        .find_map(|(_, _, payload)| match payload {
            EventPayload::Native { name, data } if &*name == "$return" && data["c"] == 11 => {
                Some(data["v"].clone())
            }
            _ => None,
        })
        .expect("measure answer");
    assert_eq!(json_main["windowId"], serde_json::json!("main"));
    assert_eq!(
        json_main["screenPosition"],
        serde_json::json!({ "x": 110.0, "y": 70.0 })
    );

    // stamp_touch_window stamps "main" before reparenting.
    let mut touch = crate::TouchEvent {
        phase: crate::TouchPhase::Start,
        timestamp: 0.0,
        points: vec![crate::TouchPoint {
            id: 1,
            target: box_id,
            path: vec![box_id],
            page: point(px(15.0), px(25.0)),
            location: point(px(5.0), px(5.0)),
            changed: true,
            pointer_type: crate::PointerType::Mouse,
            pressure: 0.5,
            tilt_x: 0.0,
            tilt_y: 0.0,
            coalesced: Vec::new(),
            eraser: false,
            barrel: false,
            screen: Some(point(px(115.0), px(75.0))),
        }],
        activated: None,
        modifiers: Default::default(),
        window_id: None,
    };
    c.stamp_touch_window(&mut touch);
    assert_eq!(touch.window_id.as_deref(), Some("main"));

    // Reparent box_id into float_win without unmounting/recreating it.
    apply(
        &mut c,
        vec![
            Op::Remove {
                parent: ROOT_ID,
                child: box_id,
            },
            Op::Insert {
                parent: float_win,
                child: box_id,
                before: None,
            },
        ],
    );
    c.commit().unwrap();

    // Measure immediately reflects the floating window's id and screen origin.
    let m_float = c.measure(box_id).expect("measured in floating window");
    assert_eq!(
        m_float.window_id.as_deref(),
        Some("dock-floating-1-float-1")
    );
    assert_eq!(m_float.page, point(px(10.0), px(20.0)));
    assert_eq!(m_float.screen, Some(point(px(510.0), px(220.0))));

    // stamp_touch_window immediately reflects the floating window id too.
    touch.window_id = None;
    c.stamp_touch_window(&mut touch);
    assert_eq!(touch.window_id.as_deref(), Some("dock-floating-1-float-1"));
}

#[test]
fn window_at_screen_point_js_command_resolves_exclusions_and_answers_string_id() {
    use crate::desktop::{DesktopCommand, OpenWindow, WindowEvent, WindowOptions};

    let mut c = core();
    c.set_environment(crate::element::Environment {
        os: crate::platform::Os::Windows,
        ..Default::default()
    });

    let float_win: NodeId = 30;
    let popup_win: NodeId = 31;
    apply(
        &mut c,
        vec![
            Op::Create {
                id: float_win,
                tag: Tag::Modal,
            },
            Op::Insert {
                parent: ROOT_ID,
                child: float_win,
                before: None,
            },
            Op::Command {
                id: float_win,
                command: Command::Desktop(Box::new(DesktopCommand::OpenWindow(Box::new(
                    OpenWindow {
                        options: WindowOptions::new("dock-floating-1-float-1"),
                        ..OpenWindow::default()
                    },
                )))),
            },
            Op::Create {
                id: popup_win,
                tag: Tag::Modal,
            },
            Op::Insert {
                parent: ROOT_ID,
                child: popup_win,
                before: None,
            },
            Op::Command {
                id: popup_win,
                command: Command::Desktop(Box::new(DesktopCommand::OpenWindow(Box::new(
                    OpenWindow {
                        options: WindowOptions::new("preview-popup"),
                        ..OpenWindow::default()
                    },
                )))),
            },
        ],
    );
    c.commit().unwrap();

    // Ask for the window at (300, 250), excluding popup and main.
    c.apply(Op::Command {
        id: ROOT_ID,
        command: Command::WindowAtScreenPoint {
            call: 42,
            point: point(px(300.0), px(250.0)),
            exclude: vec!["preview-popup".into(), "main".into()],
        },
    })
    .unwrap();
    let batch = c.commit().unwrap();
    let (req_call, req_pt, req_exclude) = batch
        .items
        .iter()
        .find_map(|item| match item {
            MountItem::Command {
                id: ROOT_ID,
                command: Command::Desktop(cmd),
            } => match cmd.as_ref() {
                DesktopCommand::WindowAtScreenPoint {
                    call,
                    point,
                    exclude,
                } => Some((*call, *point, exclude.clone())),
                _ => None,
            },
            _ => None,
        })
        .expect("DesktopCommand::WindowAtScreenPoint emitted");
    assert_eq!(req_pt, point(px(300.0), px(250.0)));
    assert_eq!(req_exclude, vec![popup_win, ROOT_ID]);

    // Platform answers with float_win -> settles JS promise with its string id.
    assert!(c.component_event(
        ROOT_ID,
        EventKind::Window,
        &EventPayload::Window(Box::new(WindowEvent::WindowAtScreenPoint {
            call: req_call,
            window: Some(float_win),
        })),
    ));
    let answer = js_events(&mut c)
        .into_iter()
        .find_map(|(_, _, payload)| match payload {
            EventPayload::Native { name, data } if &*name == "$return" && data["c"] == 42 => {
                Some(data["v"].clone())
            }
            _ => None,
        })
        .expect("JS reply settled");
    assert_eq!(answer, serde_json::json!("dock-floating-1-float-1"));

    // Platform answers with None -> settles JS promise with null.
    c.apply(Op::Command {
        id: ROOT_ID,
        command: Command::WindowAtScreenPoint {
            call: 43,
            point: point(px(10.0), px(10.0)),
            exclude: Vec::new(),
        },
    })
    .unwrap();
    let batch = c.commit().unwrap();
    let req_call = batch
        .items
        .iter()
        .find_map(|item| match item {
            MountItem::Command {
                command: Command::Desktop(cmd),
                ..
            } => match cmd.as_ref() {
                DesktopCommand::WindowAtScreenPoint { call, .. } => Some(*call),
                _ => None,
            },
            _ => None,
        })
        .expect("second WindowAtScreenPoint emitted");
    assert!(c.component_event(
        ROOT_ID,
        EventKind::Window,
        &EventPayload::Window(Box::new(WindowEvent::WindowAtScreenPoint {
            call: req_call,
            window: None,
        })),
    ));
    let answer = js_events(&mut c)
        .into_iter()
        .find_map(|(_, _, payload)| match payload {
            EventPayload::Native { name, data } if &*name == "$return" && data["c"] == 43 => {
                Some(data["v"].clone())
            }
            _ => None,
        })
        .expect("null JS reply settled");
    assert_eq!(answer, serde_json::Value::Null);

    // Non-desktop OS resolves immediately to null without emitting a command.
    c.set_environment(crate::element::Environment {
        os: crate::platform::Os::Ios,
        ..Default::default()
    });
    c.apply(Op::Command {
        id: ROOT_ID,
        command: Command::WindowAtScreenPoint {
            call: 44,
            point: point(px(50.0), px(50.0)),
            exclude: Vec::new(),
        },
    })
    .unwrap();
    let answer = js_events(&mut c)
        .into_iter()
        .find_map(|(_, _, payload)| match payload {
            EventPayload::Native { name, data } if &*name == "$return" && data["c"] == 44 => {
                Some(data["v"].clone())
            }
            _ => None,
        })
        .expect("non-desktop immediate null reply");
    assert_eq!(answer, serde_json::Value::Null);
}

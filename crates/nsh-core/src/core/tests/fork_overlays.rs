use super::*;

#[test]
fn a_passive_overlay_dismisses_on_secondary_click_without_blocking_context_menus() {
    use StyleValue::Number;
    let mut c = core();
    // 2: trigger/anchor, 14: child inside trigger, 4: passive hover overlay,
    // 12: child inside passive overlay, 8: unrelated outside view.
    add(&mut c, 2, Tag::View, ROOT_ID, &[("height", Number(40.0))]);
    add(&mut c, 14, Tag::View, 2, &[]);
    add(&mut c, 4, Tag::Overlay, 2, &[]);
    add(&mut c, 12, Tag::View, 4, &[]);
    add(&mut c, 8, Tag::View, ROOT_ID, &[("height", Number(40.0))]);
    apply(
        &mut c,
        vec![
            overlay_prop(
                4,
                crate::OverlayProp::Anchor(crate::overlay::OverlayAnchor::Content(2)),
            ),
            overlay_prop(4, crate::OverlayProp::Passive(true)),
            Op::Listen {
                id: 4,
                event: EventKind::PressOutside,
                enabled: true,
            },
        ],
    );
    let batch = c.commit().unwrap();
    // Passive overlays do not add `PressOutside` to the host root and do not
    // consume secondary clicks as dismiss-only.
    assert!(!c.closes_on_press_outside(4));
    assert!(!batch.items.iter().any(|i| matches!(
        i,
        MountItem::Events { id: ROOT_ID, events } if events.contains(EventKind::PressOutside)
    )));

    let menu = crate::ContextMenuEvent::new(
        point(px(1.0), px(2.0)),
        point(px(5.0), px(10.0)),
        Default::default(),
        Some(crate::PointerType::Mouse),
    );
    // Right-clicking outside (8) OR on the trigger (2) / trigger child (14)
    // still notifies the passive overlay to dismiss, while right-clicking
    // inside the passive overlay itself (4, 12) leaves it open.
    for (id, expects_press_outside) in [(8, true), (2, true), (14, true), (4, false), (12, false)] {
        let events = c.context_menu_presses_outside(id, &menu);
        let dismissed = events.iter().any(|(at, _)| *at == 4);
        assert_eq!(dismissed, expects_press_outside, "node {id}");
        // None of the passive overlay events mark the secondary click as
        // dismiss-only, so the underlying view still receives `onContextMenu`.
        assert!(
            !events
                .iter()
                .any(|&(overlay, _)| c.closes_on_press_outside(overlay)),
            "passive overlay must not block context menu on node {id}"
        );
    }

    // Adding a normal non-passive overlay marks the root and blocks context
    // menus again (dismiss-only), while still notifying both overlays.
    add(&mut c, 20, Tag::Overlay, 8, &[]);
    apply(
        &mut c,
        vec![
            overlay_prop(
                20,
                crate::OverlayProp::Anchor(crate::overlay::OverlayAnchor::Node(8)),
            ),
            Op::Listen {
                id: 20,
                event: EventKind::PressOutside,
                enabled: true,
            },
        ],
    );
    let batch = c.commit().unwrap();
    assert!(c.closes_on_press_outside(20));
    assert!(!c.closes_on_press_outside(4));
    assert!(batch.items.iter().any(|i| matches!(
        i,
        MountItem::Events { id: ROOT_ID, events } if events.contains(EventKind::PressOutside)
    )));
    let events = c.context_menu_presses_outside(ROOT_ID, &menu);
    assert!(events.iter().any(|(at, _)| *at == 4));
    assert!(events.iter().any(|(at, _)| *at == 20));
    assert!(
        events
            .iter()
            .any(|&(overlay, _)| c.closes_on_press_outside(overlay))
    );
}

#[test]
fn overlays_anchor_to_statically_translated_ancestor_while_measure_stays_layout_only() {
    use StyleValue::Number;

    use crate::{StyleDecl, TransformKind};
    let mut c = core();
    let mut container_style = Box::<Style>::default();
    let mut container_patch = StylePatch::default();
    container_patch
        .set(&mut container_style, "width", Number(320.0))
        .unwrap();
    container_patch
        .set(&mut container_style, "height", Number(480.0))
        .unwrap();
    container_patch
        .push(
            &mut container_style,
            StyleDecl::Transform(TransformKind::TranslateX, -128.0, None),
        )
        .unwrap();
    container_patch
        .push(
            &mut container_style,
            StyleDecl::Transform(TransformKind::TranslateY, -128.0, None),
        )
        .unwrap();
    apply(
        &mut c,
        vec![
            Op::Create {
                id: 2,
                tag: Tag::View,
            },
            Op::SetStyle {
                id: 2,
                style: container_style,
                patch: container_patch,
            },
            Op::Insert {
                parent: ROOT_ID,
                child: 2,
                before: None,
            },
        ],
    );
    add(
        &mut c,
        4,
        Tag::View,
        2,
        &[
            ("position", StyleValue::Str("absolute")),
            ("left", Number(250.0)),
            ("top", Number(200.0)),
            ("width", Number(20.0)),
            ("height", Number(20.0)),
        ],
    );
    add(&mut c, 8, Tag::Overlay, 4, &[]);
    add(
        &mut c,
        10,
        Tag::View,
        8,
        &[("width", Number(60.0)), ("height", Number(24.0))],
    );
    apply(
        &mut c,
        vec![
            overlay_prop(
                8,
                crate::OverlayProp::Anchor(crate::overlay::OverlayAnchor::Node(4)),
            ),
            overlay_prop(
                8,
                crate::OverlayProp::Placement(crate::overlay::Placement::Top),
            ),
            overlay_prop(8, crate::OverlayProp::Align(crate::overlay::Align::Center)),
            overlay_prop(8, crate::OverlayProp::Offset(px(4.0))),
        ],
    );
    let batch = c.commit().unwrap();
    // `Core::measure()` preserves its documented layout-only contract (no transforms).
    assert_eq!(
        c.measure(4).map(|m| m.page),
        Some(point(px(250.0), px(200.0)))
    );
    // Visual root bounds of node 4 are (122, 72, 20, 20), so the 60x24 tooltip
    // sits directly above it: x = 122 + (20 - 60) / 2 = 102, y = 72 - 4 - 24 = 44.
    assert_eq!(frame_of(&batch, 8), Some(rect(102.0, 44.0, 60.0, 24.0)));

    // `OverlayAnchor::Beside` inside the translated ancestor also uses transformed bounds.
    add(
        &mut c,
        6,
        Tag::View,
        2,
        &[
            ("position", StyleValue::Str("absolute")),
            ("left", Number(228.0)),
            ("top", Number(188.0)),
            ("width", Number(80.0)),
            ("height", Number(60.0)),
        ],
    );
    apply(
        &mut c,
        vec![
            overlay_prop(
                8,
                crate::OverlayProp::Anchor(crate::overlay::OverlayAnchor::Beside {
                    node: 4,
                    edges: 6,
                }),
            ),
            overlay_prop(
                8,
                crate::OverlayProp::Placement(crate::overlay::Placement::Right),
            ),
            overlay_prop(8, crate::OverlayProp::Align(crate::overlay::Align::Start)),
            overlay_prop(8, crate::OverlayProp::Offset(px(4.0))),
            overlay_prop(8, crate::OverlayProp::Margin(px(0.0))),
        ],
    );
    let batch = c.commit().unwrap();
    // Visual edges of node 6: x = 100..180; visual y of node 4: 72.
    assert_eq!(frame_of(&batch, 8), Some(rect(184.0, 72.0, 60.0, 24.0)));
}

#[test]
fn overlays_anchor_to_animated_value_translated_ancestor_via_set_and_start() {
    use StyleValue::Number;

    use crate::{StyleDecl, TransformKind};
    let mut c = core();
    let mut cam_style = Box::<Style>::default();
    let mut cam_patch = StylePatch::default();
    cam_patch
        .set(&mut cam_style, "width", Number(320.0))
        .unwrap();
    cam_patch
        .set(&mut cam_style, "height", Number(480.0))
        .unwrap();
    cam_patch
        .push(
            &mut cam_style,
            StyleDecl::Transform(TransformKind::TranslateX, 0.0, Some(100)),
        )
        .unwrap();
    cam_patch
        .push(
            &mut cam_style,
            StyleDecl::Transform(TransformKind::TranslateY, 0.0, Some(101)),
        )
        .unwrap();
    apply(
        &mut c,
        vec![
            Op::Animation(AnimationOp::CreateValue {
                node: 100,
                value: 0.0,
            }),
            Op::Animation(AnimationOp::CreateValue {
                node: 101,
                value: 0.0,
            }),
            Op::Create {
                id: 2,
                tag: Tag::View,
            },
            Op::SetStyle {
                id: 2,
                style: cam_style,
                patch: cam_patch,
            },
            Op::Insert {
                parent: ROOT_ID,
                child: 2,
                before: None,
            },
        ],
    );
    // Button laid out far off-screen at (420, 600), panned into view by camX/camY.
    add(
        &mut c,
        4,
        Tag::View,
        2,
        &[
            ("position", StyleValue::Str("absolute")),
            ("left", Number(420.0)),
            ("top", Number(600.0)),
            ("width", Number(20.0)),
            ("height", Number(20.0)),
        ],
    );
    add(&mut c, 8, Tag::Overlay, 4, &[]);
    add(
        &mut c,
        10,
        Tag::View,
        8,
        &[("width", Number(60.0)), ("height", Number(24.0))],
    );
    apply(
        &mut c,
        vec![
            overlay_prop(
                8,
                crate::OverlayProp::Anchor(crate::overlay::OverlayAnchor::Node(4)),
            ),
            overlay_prop(
                8,
                crate::OverlayProp::Placement(crate::overlay::Placement::Top),
            ),
            overlay_prop(8, crate::OverlayProp::Align(crate::overlay::Align::Center)),
            overlay_prop(8, crate::OverlayProp::Offset(px(4.0))),
            // Pan camera via AnimationOp::Set so visual bounds become (120, 150, 20, 20).
            Op::Animation(AnimationOp::Set {
                node: 100,
                value: -300.0,
            }),
            Op::Animation(AnimationOp::Set {
                node: 101,
                value: -450.0,
            }),
        ],
    );
    let batch = c.commit().unwrap();
    // `Core::measure()` remains layout-only (420, 600).
    assert_eq!(
        c.measure(4).map(|m| m.page),
        Some(point(px(420.0), px(600.0)))
    );
    // Tooltip lands directly above (120, 150, 20, 20), NOT clamped to bottom-left.
    assert_eq!(frame_of(&batch, 8), Some(rect(100.0, 122.0, 60.0, 24.0)));

    // Updating camX via Spring Start and camY via Timing Start updates anchor target.
    apply(
        &mut c,
        vec![
            start(
                100,
                crate::animation::Driver::Spring {
                    to: -260.0,
                    stiffness: 180.0,
                    damping: 20.0,
                    mass: 1.0,
                    velocity: None,
                    frame_rate: None,
                },
            ),
            start(101, timing_to(-400.0)),
        ],
    );
    let batch = c.commit().unwrap();
    // Visual bounds: (160, 200, 20, 20) -> tooltip at (140, 172, 60, 24).
    assert_eq!(frame_of(&batch, 8), Some(rect(140.0, 172.0, 60.0, 24.0)));
}

#[test]
fn overlays_anchor_to_scaled_ancestor_with_transform_origin() {
    use StyleValue::Number;

    use crate::{StyleDecl, TransformKind};
    let mut c = core();
    let mut scaled_style = Box::<Style>::default();
    let mut scaled_patch = StylePatch::default();
    scaled_patch
        .set(&mut scaled_style, "position", StyleValue::Str("absolute"))
        .unwrap();
    scaled_patch
        .set(&mut scaled_style, "left", Number(20.0))
        .unwrap();
    scaled_patch
        .set(&mut scaled_style, "top", Number(30.0))
        .unwrap();
    scaled_patch
        .set(&mut scaled_style, "width", Number(200.0))
        .unwrap();
    scaled_patch
        .set(&mut scaled_style, "height", Number(200.0))
        .unwrap();
    scaled_patch
        .set(
            &mut scaled_style,
            "transformOrigin",
            StyleValue::Str("left top"),
        )
        .unwrap();
    scaled_patch
        .push(
            &mut scaled_style,
            StyleDecl::Transform(TransformKind::Scale, 2.0, None),
        )
        .unwrap();
    apply(
        &mut c,
        vec![
            Op::Create {
                id: 2,
                tag: Tag::View,
            },
            Op::SetStyle {
                id: 2,
                style: scaled_style,
                patch: scaled_patch,
            },
            Op::Insert {
                parent: ROOT_ID,
                child: 2,
                before: None,
            },
        ],
    );
    add(
        &mut c,
        4,
        Tag::View,
        2,
        &[
            ("position", StyleValue::Str("absolute")),
            ("left", Number(30.0)),
            ("top", Number(40.0)),
            ("width", Number(20.0)),
            ("height", Number(10.0)),
        ],
    );
    add(&mut c, 8, Tag::Overlay, 4, &[]);
    add(
        &mut c,
        10,
        Tag::View,
        8,
        &[("width", Number(60.0)), ("height", Number(20.0))],
    );
    apply(
        &mut c,
        vec![
            overlay_prop(
                8,
                crate::OverlayProp::Anchor(crate::overlay::OverlayAnchor::Node(4)),
            ),
            overlay_prop(
                8,
                crate::OverlayProp::Placement(crate::overlay::Placement::Top),
            ),
            overlay_prop(8, crate::OverlayProp::Align(crate::overlay::Align::Center)),
            overlay_prop(8, crate::OverlayProp::Offset(px(4.0))),
        ],
    );
    let batch = c.commit().unwrap();
    // Visual bounds of node 4 under scale(2) around top-left of (20, 30):
    // origin = (20 + 30*2, 30 + 40*2) = (80, 110), size = (40, 20).
    // Tooltip (60x20) centered above: x = 80 + (40 - 60)/2 = 70, y = 110 - 4 - 20 = 86.
    assert_eq!(frame_of(&batch, 8), Some(rect(70.0, 86.0, 60.0, 20.0)));

    // Switch transformOrigin to center (50% 50% = (100, 100)):
    // (30, 40) scaled 2x around (100, 100) -> (-40, -20), + (20, 30) = (-20, 10), size (40, 20).
    // Near top-left edge: flips to Bottom (y = 10 + 20 + 4 = 34) and clamps x to margin (8).
    let mut center_style = Box::<Style>::default();
    let mut center_patch = StylePatch::default();
    center_patch
        .set(&mut center_style, "position", StyleValue::Str("absolute"))
        .unwrap();
    center_patch
        .set(&mut center_style, "left", Number(20.0))
        .unwrap();
    center_patch
        .set(&mut center_style, "top", Number(30.0))
        .unwrap();
    center_patch
        .set(&mut center_style, "width", Number(200.0))
        .unwrap();
    center_patch
        .set(&mut center_style, "height", Number(200.0))
        .unwrap();
    center_patch
        .set(
            &mut center_style,
            "transformOrigin",
            StyleValue::Str("center"),
        )
        .unwrap();
    center_patch
        .push(
            &mut center_style,
            StyleDecl::Transform(TransformKind::Scale, 2.0, None),
        )
        .unwrap();
    apply(
        &mut c,
        vec![Op::SetStyle {
            id: 2,
            style: center_style,
            patch: center_patch,
        }],
    );
    let batch = c.commit().unwrap();
    assert_eq!(frame_of(&batch, 8), Some(rect(8.0, 34.0, 60.0, 20.0)));
}

#[test]
fn overlays_flip_and_clamp_at_viewport_edges_under_transforms() {
    use StyleValue::Number;

    use crate::{StyleDecl, TransformKind};
    let mut c = core();
    let mut style = Box::<Style>::default();
    let mut patch = StylePatch::default();
    patch.set(&mut style, "width", Number(320.0)).unwrap();
    patch.set(&mut style, "height", Number(480.0)).unwrap();
    patch
        .push(
            &mut style,
            StyleDecl::Transform(TransformKind::TranslateX, 0.0, Some(200)),
        )
        .unwrap();
    patch
        .push(
            &mut style,
            StyleDecl::Transform(TransformKind::TranslateY, 0.0, Some(201)),
        )
        .unwrap();
    apply(
        &mut c,
        vec![
            Op::Animation(AnimationOp::CreateValue {
                node: 200,
                value: -124.0,
            }),
            Op::Animation(AnimationOp::CreateValue {
                node: 201,
                value: -112.0,
            }),
            Op::Create {
                id: 2,
                tag: Tag::View,
            },
            Op::SetStyle {
                id: 2,
                style,
                patch,
            },
            Op::Insert {
                parent: ROOT_ID,
                child: 2,
                before: None,
            },
        ],
    );
    // Raw layout (128, 128, 20, 20); with (-124, -112) -> visual (4, 16, 20, 20).
    add(
        &mut c,
        4,
        Tag::View,
        2,
        &[
            ("position", StyleValue::Str("absolute")),
            ("left", Number(128.0)),
            ("top", Number(128.0)),
            ("width", Number(20.0)),
            ("height", Number(20.0)),
        ],
    );
    add(&mut c, 8, Tag::Overlay, 4, &[]);
    add(
        &mut c,
        10,
        Tag::View,
        8,
        &[("width", Number(80.0)), ("height", Number(24.0))],
    );
    apply(
        &mut c,
        vec![
            overlay_prop(
                8,
                crate::OverlayProp::Anchor(crate::overlay::OverlayAnchor::Node(4)),
            ),
            overlay_prop(
                8,
                crate::OverlayProp::Placement(crate::overlay::Placement::Top),
            ),
            overlay_prop(8, crate::OverlayProp::Align(crate::overlay::Align::Center)),
            overlay_prop(8, crate::OverlayProp::Offset(px(4.0))),
            overlay_prop(8, crate::OverlayProp::Margin(px(8.0))),
            Op::Listen {
                id: 8,
                event: EventKind::Position,
                enabled: true,
            },
        ],
    );
    let batch = c.commit().unwrap();
    // Near top-left edge: flips to Bottom (y = 16 + 20 + 4 = 40) and clamps left to 8.
    assert_eq!(frame_of(&batch, 8), Some(rect(8.0, 40.0, 80.0, 24.0)));
    let events = js_events(&mut c);
    assert!(events.iter().any(|(id, kind, payload)| *id == 8
        && *kind == EventKind::Position
        && matches!(payload, EventPayload::Map(m) if m.contains(&("placement", PayloadValue::Str("bottom".into()))))));

    // Pan to near top-right edge: visual (300, 16, 20, 20).
    apply(
        &mut c,
        vec![Op::Animation(AnimationOp::Set {
            node: 200,
            value: 172.0,
        })],
    );
    let batch = c.commit().unwrap();
    // Clamps horizontally inside right margin: 320 - 8 - 80 = 232, stays below at y = 40.
    assert_eq!(frame_of(&batch, 8), Some(rect(232.0, 40.0, 80.0, 24.0)));
}

#[test]
fn overlays_in_view_passes_for_offscreen_anchor_panned_into_view_by_transform() {
    use StyleValue::Number;

    use crate::{StyleDecl, TransformKind};
    let clock = crate::time::Clock::manual(std::time::SystemTime::UNIX_EPOCH);
    let _clock = clock.enter();
    let mut c = core();
    c.set_environment(crate::element::Environment {
        os: crate::platform::Os::Linux,
        idiom: crate::platform::Idiom::Desktop,
        ..crate::element::Environment::default()
    });
    // A culling Scroll view (height 480) holding a translated wrapper whose child
    // sits at raw layout y = 2000 but is panned into view via translateY(-1950).
    add(
        &mut c,
        2,
        Tag::Scroll,
        ROOT_ID,
        &[("width", Number(320.0)), ("height", Number(480.0))],
    );
    let mut pan_style = Box::<Style>::default();
    let mut pan_patch = StylePatch::default();
    pan_patch
        .set(&mut pan_style, "width", Number(320.0))
        .unwrap();
    pan_patch
        .set(&mut pan_style, "height", Number(2400.0))
        .unwrap();
    pan_patch
        .push(
            &mut pan_style,
            StyleDecl::Transform(TransformKind::TranslateY, 0.0, Some(300)),
        )
        .unwrap();
    apply(
        &mut c,
        vec![
            Op::Animation(AnimationOp::CreateValue {
                node: 300,
                value: -1950.0,
            }),
            Op::Create {
                id: 4,
                tag: Tag::View,
            },
            Op::SetStyle {
                id: 4,
                style: pan_style,
                patch: pan_patch,
            },
            Op::Insert {
                parent: 2,
                child: 4,
                before: None,
            },
        ],
    );
    add(
        &mut c,
        6,
        Tag::View,
        4,
        &[
            ("position", StyleValue::Str("absolute")),
            ("left", Number(100.0)),
            ("top", Number(2000.0)),
            ("width", Number(80.0)),
            ("height", Number(40.0)),
        ],
    );
    apply(
        &mut c,
        vec![
            Op::Create {
                id: 8,
                tag: Tag::Text,
            },
            Op::CreateText {
                id: 10,
                text: "Panned tip".into(),
            },
            Op::Insert {
                parent: 8,
                child: 10,
                before: None,
            },
            Op::SetProp {
                id: 6,
                prop: Prop::Tooltip(crate::overlay::TooltipContent::Node(8)),
            },
        ],
    );
    c.commit();
    // Tooltip overlay is in view despite raw layout y = 2000 because translateY(-1950)
    // brings visual y to 50.
    let tip_key = *c.overlays.first().expect("tooltip overlay");
    assert!(c.overlay_is_in_view(tip_key));

    c.component_event(
        6,
        EventKind::MouseEnter,
        &EventPayload::Mouse(crate::MouseEvent::default()),
    );
    c.run_component_tasks();
    clock.advance_to(crate::time::now() + std::time::Duration::from_millis(500));
    c.run_component_tasks();
    let batch = c.commit().unwrap();
    assert_eq!(texts_of(&batch), ["Panned tip"]);
    let overlay_id = c.nodes[tip_key as usize].id;
    let frame = frame_of(&batch, overlay_id).expect("tooltip frame");
    // Visual anchor top is 2000 - 1950 = 50; tooltip sits directly above (bottom = 46).
    assert_eq!(frame.bottom(), px(46.0));
}

#[test]
fn overlays_prefer_live_platform_target_bounds_on_hover_and_fallback_cleanly() {
    use StyleValue::Number;

    use crate::{StyleDecl, TransformKind};
    let clock = crate::time::Clock::manual(std::time::SystemTime::UNIX_EPOCH);
    let _clock = clock.enter();
    let mut c = core();
    c.set_environment(crate::element::Environment {
        os: crate::platform::Os::Linux,
        idiom: crate::platform::Idiom::Desktop,
        ..crate::element::Environment::default()
    });
    let mut style = Box::<Style>::default();
    let mut patch = StylePatch::default();
    patch.set(&mut style, "width", Number(320.0)).unwrap();
    patch.set(&mut style, "height", Number(480.0)).unwrap();
    patch
        .push(
            &mut style,
            StyleDecl::Transform(TransformKind::TranslateX, 0.0, Some(400)),
        )
        .unwrap();
    apply(
        &mut c,
        vec![
            Op::Animation(AnimationOp::CreateValue {
                node: 400,
                value: -100.0,
            }),
            Op::Create {
                id: 2,
                tag: Tag::View,
            },
            Op::SetStyle {
                id: 2,
                style,
                patch,
            },
            Op::Insert {
                parent: ROOT_ID,
                child: 2,
                before: None,
            },
        ],
    );
    add(
        &mut c,
        4,
        Tag::View,
        2,
        &[
            ("position", StyleValue::Str("absolute")),
            ("left", Number(250.0)),
            ("top", Number(150.0)),
            ("width", Number(20.0)),
            ("height", Number(20.0)),
        ],
    );
    apply(
        &mut c,
        vec![
            Op::Create {
                id: 6,
                tag: Tag::Text,
            },
            Op::CreateText {
                id: 8,
                text: "Live".into(),
            },
            Op::Insert {
                parent: 6,
                child: 8,
                before: None,
            },
            Op::SetProp {
                id: 4,
                prop: Prop::Tooltip(crate::overlay::TooltipContent::Node(6)),
            },
        ],
    );
    c.commit();
    let tip_key = *c.overlays.first().expect("tooltip overlay");
    let overlay_id = c.nodes[tip_key as usize].id;

    // Platform reports live mid-spring bounds (80, 120, 20, 20) on MouseEnter.
    let live_mouse =
        crate::MouseEvent::default().with_target_bounds(Some(rect(80.0, 120.0, 20.0, 20.0)));
    c.component_event(4, EventKind::MouseEnter, &EventPayload::Mouse(live_mouse));
    c.run_component_tasks();
    clock.advance_to(crate::time::now() + std::time::Duration::from_millis(500));
    c.run_component_tasks();
    let batch = c.commit().unwrap();
    let frame = frame_of(&batch, overlay_id).expect("tooltip frame");
    assert_eq!(frame.bottom(), px(116.0));
    let center_x = frame.origin.x.0 + frame.size.width.0 / 2.0;
    assert!(
        (center_x - 90.0).abs() <= 1.0,
        "expected center ~90, got {center_x}"
    );

    // JS-side AnimationOp::Set clears stale live bounds and falls back to transformed_bounds_in_root:
    // (250 - 50, 150, 20, 20) = (200, 150, 20, 20), bottom = 146, center = 210.
    apply(
        &mut c,
        vec![Op::Animation(AnimationOp::Set {
            node: 400,
            value: -50.0,
        })],
    );
    let batch = c.commit().unwrap();
    let frame = frame_of(&batch, overlay_id).expect("repositioned tooltip frame");
    assert_eq!(frame.bottom(), px(146.0));
    let center_x = frame.origin.x.0 + frame.size.width.0 / 2.0;
    assert!(
        (center_x - 210.0).abs() <= 1.0,
        "expected center ~210, got {center_x}"
    );
}

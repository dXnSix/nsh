//! Regression tests for scroll content-culling frame emission across
//! reparented created subtrees (`cull.rs`) and slot target bookkeeping when
//! an adopted target moves to another slot holder (`components.rs`).

use super::*;
use crate::{Prop, element::Registry, prelude::*};

fn frames_for(batch: &MountBatch, id: NodeId) -> Vec<Bounds<Points>> {
    batch
        .items
        .iter()
        .filter_map(|item| match item {
            MountItem::Frame { id: fid, frame } if *fid == id => Some(*frame),
            _ => None,
        })
        .collect()
}

fn assert_valid_non_zero(frame: Bounds<Points>, label: &str) {
    assert!(
        frame.origin.x.0.is_finite()
            && frame.origin.y.0.is_finite()
            && frame.size.width.0.is_finite()
            && frame.size.height.0.is_finite(),
        "{label} frame must be finite, got {frame:?}"
    );
    assert!(
        frame.size.width.0 > 0.0 && frame.size.height.0 > 0.0,
        "{label} frame must be non-zero, got {frame:?}"
    );
}

/// Reparenting an already-created node `T` into a newly created culled
/// container `C2 -> H2` inside a culling-enabled `<Scroll>` while inserting
/// new uncreated descendants `L2 -> L2_child` under `T` in the same commit
/// must still frame `T`, `L2`, and `L2_child`.
#[test]
fn reparented_created_node_under_culled_container_frames_new_descendants() {
    let mut c = core();
    c.set_content_culling(true);

    // Scroll(2) -> C1(4) -> H1(6) -> T(8) -> L1(10)
    apply(
        &mut c,
        vec![
            Op::Create {
                id: 2,
                tag: Tag::Scroll,
            },
            style_op(
                2,
                &[
                    ("width", StyleValue::Number(200.0)),
                    ("height", StyleValue::Number(200.0)),
                ],
            ),
            Op::Insert {
                parent: ROOT_ID,
                child: 2,
                before: None,
            },
            Op::Create {
                id: 4,
                tag: Tag::View,
            },
            Op::Insert {
                parent: 2,
                child: 4,
                before: None,
            },
            Op::Create {
                id: 6,
                tag: Tag::View,
            },
            Op::Insert {
                parent: 4,
                child: 6,
                before: None,
            },
            Op::Create {
                id: 8,
                tag: Tag::View,
            },
            // Flex auto-width trigger T(8) (not a relayout boundary, matching real rows).
            style_op(8, &[("height", StyleValue::Number(24.0))]),
            Op::Insert {
                parent: 6,
                child: 8,
                before: None,
            },
            Op::Create {
                id: 10,
                tag: Tag::View,
            },
            style_op(
                10,
                &[
                    ("width", StyleValue::Number(100.0)),
                    ("height", StyleValue::Number(20.0)),
                ],
            ),
            Op::Insert {
                parent: 8,
                child: 10,
                before: None,
            },
        ],
    );
    let _ = c.commit().unwrap();
    assert!(c.nodes[c.key(8).unwrap() as usize].created, "T created");
    assert!(c.nodes[c.key(10).unwrap() as usize].created, "L1 created");

    // Same commit:
    // 1. Replace L1(10) with new uncreated L2(20) -> L2_child(22) under T(8)
    //    while T is still inside the culling scroll scope (so L2 is held back).
    // 2. Create C2(14, padding=4) -> H2(16), reparent T(8) into H2(16),
    //    remove C1(4), and insert C2(14) into Scroll(2).
    apply(
        &mut c,
        vec![
            Op::Remove {
                parent: 8,
                child: 10,
            },
            Op::Create {
                id: 20,
                tag: Tag::View,
            },
            style_op(
                20,
                &[
                    ("width", StyleValue::Number(120.0)),
                    ("height", StyleValue::Number(20.0)),
                ],
            ),
            Op::Create {
                id: 22,
                tag: Tag::View,
            },
            style_op(
                22,
                &[
                    ("width", StyleValue::Number(80.0)),
                    ("height", StyleValue::Number(16.0)),
                ],
            ),
            Op::Insert {
                parent: 20,
                child: 22,
                before: None,
            },
            Op::Insert {
                parent: 8,
                child: 20,
                before: None,
            },
            Op::Create {
                id: 14,
                tag: Tag::View,
            },
            style_op(14, &[("padding", StyleValue::Number(4.0))]),
            Op::Create {
                id: 16,
                tag: Tag::View,
            },
            style_op(16, &[("padding", StyleValue::Number(2.0))]),
            Op::Insert {
                parent: 14,
                child: 16,
                before: None,
            },
            Op::Insert {
                parent: 16,
                child: 8,
                before: None,
            },
            Op::Remove {
                parent: 2,
                child: 4,
            },
            Op::Insert {
                parent: 2,
                child: 14,
                before: None,
            },
        ],
    );

    let batch = c.commit().unwrap();
    for (id, label) in [
        (14, "C2"),
        (16, "H2"),
        (8, "T"),
        (20, "L2"),
        (22, "L2_child"),
    ] {
        let node = &c.nodes[c.key(id).unwrap() as usize];
        assert!(node.created, "{label}({id}) should be created");
        assert_valid_non_zero(node.frame, label);
    }

    let l2_frames = frames_for(&batch, 20);
    assert!(
        !l2_frames.is_empty(),
        "L2 must receive MountItem::Frame in commit batch: {:?}",
        batch.items
    );
    let l2_last = *l2_frames.last().unwrap();
    assert_valid_non_zero(l2_last, "L2 MountItem::Frame");
    assert_eq!(l2_last.size.width.0, 120.0);
    assert_eq!(l2_last.size.height.0, 20.0);

    let l2_child_frames = frames_for(&batch, 22);
    assert!(
        !l2_child_frames.is_empty(),
        "L2_child must receive MountItem::Frame in commit batch: {:?}",
        batch.items
    );
    let l2_child_last = *l2_child_frames.last().unwrap();
    assert_valid_non_zero(l2_child_last, "L2_child MountItem::Frame");
    assert_eq!(l2_child_last.size.width.0, 80.0);
    assert_eq!(l2_child_last.size.height.0, 16.0);

    // T moved from (0, 0) in H1 to (2, 2) inside padded H2: T must also get an updated Frame.
    let t_frames = frames_for(&batch, 8);
    assert!(
        !t_frames.is_empty(),
        "reparented T whose relative frame changed must receive MountItem::Frame: {:?}",
        batch.items
    );
    let t_last = *t_frames.last().unwrap();
    assert_eq!(t_last.origin.x.0, 2.0);
    assert_eq!(t_last.origin.y.0, 2.0);
}

/// Same reparenting scenario when `T` is moved into detached `H2` first and
/// `L2 -> L2_child` are inserted into `T` before `C2` joins `<Scroll>`:
/// `L2` is created immediately before layout, so `cull_frames_in` must walk
/// through created `T` to emit frames for `L2` and `L2_child`.
#[test]
fn reparented_created_node_in_detached_culled_container_frames_created_descendants() {
    let mut c = core();
    c.set_content_culling(true);

    apply(
        &mut c,
        vec![
            Op::Create {
                id: 2,
                tag: Tag::Scroll,
            },
            style_op(
                2,
                &[
                    ("width", StyleValue::Number(200.0)),
                    ("height", StyleValue::Number(200.0)),
                ],
            ),
            Op::Insert {
                parent: ROOT_ID,
                child: 2,
                before: None,
            },
            Op::Create {
                id: 4,
                tag: Tag::View,
            },
            Op::Insert {
                parent: 2,
                child: 4,
                before: None,
            },
            Op::Create {
                id: 8,
                tag: Tag::View,
            },
            // Flex auto-width trigger T(8) (not a relayout boundary, matching real rows).
            style_op(8, &[("height", StyleValue::Number(24.0))]),
            Op::Insert {
                parent: 4,
                child: 8,
                before: None,
            },
        ],
    );
    let _ = c.commit().unwrap();
    assert!(c.nodes[c.key(8).unwrap() as usize].created);

    apply(
        &mut c,
        vec![
            Op::Create {
                id: 14,
                tag: Tag::View,
            },
            Op::Create {
                id: 16,
                tag: Tag::View,
            },
            Op::Insert {
                parent: 14,
                child: 16,
                before: None,
            },
            // Move created T(8) into detached H2(16) FIRST.
            Op::Insert {
                parent: 16,
                child: 8,
                before: None,
            },
            // Insert L2(20) -> L2_child(22) into T(8) while detached.
            Op::Create {
                id: 20,
                tag: Tag::View,
            },
            style_op(
                20,
                &[
                    ("width", StyleValue::Number(110.0)),
                    ("height", StyleValue::Number(18.0)),
                ],
            ),
            Op::Create {
                id: 22,
                tag: Tag::View,
            },
            style_op(
                22,
                &[
                    ("width", StyleValue::Number(70.0)),
                    ("height", StyleValue::Number(12.0)),
                ],
            ),
            Op::Insert {
                parent: 20,
                child: 22,
                before: None,
            },
            Op::Insert {
                parent: 8,
                child: 20,
                before: None,
            },
            Op::Remove {
                parent: 2,
                child: 4,
            },
            Op::Insert {
                parent: 2,
                child: 14,
                before: None,
            },
        ],
    );

    let batch = c.commit().unwrap();
    for (id, label) in [(20, "L2"), (22, "L2_child")] {
        let node = &c.nodes[c.key(id).unwrap() as usize];
        assert!(node.created, "{label}({id}) should be created");
        assert_valid_non_zero(node.frame, label);
        let frames = frames_for(&batch, id);
        assert!(
            !frames.is_empty(),
            "{label}({id}) must receive MountItem::Frame: {:?}",
            batch.items
        );
        assert_valid_non_zero(*frames.last().unwrap(), label);
    }
}

/// Even while the reparented container `C2` stays culled offscreen,
/// `cull_frames_in` computes finite non-zero frames for `L2` and `L2_child`
/// under created `T`, and scrolling into view materializes them with valid
/// `MountItem::Frame`s.
#[test]
fn reparented_created_node_in_offscreen_culled_container_computes_descendant_frames() {
    let mut c = core();
    c.set_content_culling(true);

    apply(
        &mut c,
        vec![
            Op::Create {
                id: 2,
                tag: Tag::Scroll,
            },
            style_op(
                2,
                &[
                    ("width", StyleValue::Number(200.0)),
                    ("height", StyleValue::Number(100.0)),
                ],
            ),
            Op::Insert {
                parent: ROOT_ID,
                child: 2,
                before: None,
            },
            Op::Create {
                id: 4,
                tag: Tag::View,
            },
            Op::Insert {
                parent: 2,
                child: 4,
                before: None,
            },
            Op::Create {
                id: 8,
                tag: Tag::View,
            },
            // Flex auto-width trigger T(8) (not a relayout boundary, matching real rows).
            style_op(8, &[("height", StyleValue::Number(24.0))]),
            Op::Insert {
                parent: 4,
                child: 8,
                before: None,
            },
        ],
    );
    let _ = c.commit().unwrap();
    assert!(c.nodes[c.key(8).unwrap() as usize].created);

    // Insert culled child L2(20) -> L2_child(22) under T(8), then move T(8)
    // into offscreen C2(14) -> H2(16) below a 2000px spacer(12).
    apply(
        &mut c,
        vec![
            Op::Create {
                id: 20,
                tag: Tag::View,
            },
            style_op(
                20,
                &[
                    ("width", StyleValue::Number(120.0)),
                    ("height", StyleValue::Number(20.0)),
                ],
            ),
            Op::Create {
                id: 22,
                tag: Tag::View,
            },
            style_op(
                22,
                &[
                    ("width", StyleValue::Number(80.0)),
                    ("height", StyleValue::Number(16.0)),
                ],
            ),
            Op::Insert {
                parent: 20,
                child: 22,
                before: None,
            },
            Op::Insert {
                parent: 8,
                child: 20,
                before: None,
            },
            Op::Create {
                id: 12,
                tag: Tag::View,
            },
            style_op(
                12,
                &[
                    ("width", StyleValue::Number(200.0)),
                    ("height", StyleValue::Number(2000.0)),
                ],
            ),
            Op::Insert {
                parent: 2,
                child: 12,
                before: None,
            },
            Op::Create {
                id: 14,
                tag: Tag::View,
            },
            Op::Create {
                id: 16,
                tag: Tag::View,
            },
            Op::Insert {
                parent: 14,
                child: 16,
                before: None,
            },
            Op::Insert {
                parent: 16,
                child: 8,
                before: None,
            },
            Op::Remove {
                parent: 2,
                child: 4,
            },
            Op::Insert {
                parent: 2,
                child: 14,
                before: None,
            },
        ],
    );
    let _ = c.commit().unwrap();

    // C2 is offscreen so C2/H2/L2/L2_child are still culled, yet L2 and
    // L2_child already have valid non-zero frames from cull_frames_in.
    assert!(!c.nodes[c.key(14).unwrap() as usize].created);
    assert!(!c.nodes[c.key(20).unwrap() as usize].created);
    assert_valid_non_zero(c.nodes[c.key(20).unwrap() as usize].frame, "offscreen L2");
    assert_valid_non_zero(
        c.nodes[c.key(22).unwrap() as usize].frame,
        "offscreen L2_child",
    );

    // Scroll to C2 and materialize.
    c.set_scroll_offset(2, point(Points::ZERO, Points(2000.0)), 0);
    let batch = c.commit().unwrap();
    for (id, label) in [(14, "C2"), (16, "H2"), (20, "L2"), (22, "L2_child")] {
        assert!(c.nodes[c.key(id).unwrap() as usize].created, "{label}");
        let frames = frames_for(&batch, id);
        assert!(!frames.is_empty(), "{label} should emit Frame on scroll");
        assert_valid_non_zero(*frames.last().unwrap(), label);
    }
}

#[derive(Clone, Copy, PartialEq, Props)]
struct TriggerMenuProps {
    trigger: crate::element::Prop<Option<Slot>>,
}

#[component]
fn TriggerMenu(props: TriggerMenuProps) -> impl IntoElement {
    let presses = signal(0);
    view()
        .child(
            props
                .trigger
                .place(move |t| t.on_press(move || presses.update(|n| *n += 1))),
        )
        .child(text(move || format!("pressed {}", presses.get())))
}

/// Moving an adopted slot target `T` from old slot holder `H1` (of `C1`) into
/// a newly created unattached slot holder `H2` (of `C2`) must clean up `H1`'s
/// `slot_targets` / `adopted` bookkeeping so delayed destruction of `C1`/`H1`
/// does not strip `C2`'s listeners from `T`.
#[test]
fn reparenting_slot_target_to_unattached_holder_keeps_new_listeners_after_old_destroy() {
    let mut c = core();
    let mut registry = Registry::new();
    registry.register::<TriggerMenu>();
    c.set_components(registry);
    let comp_name: std::sync::Arc<str> = std::any::type_name::<TriggerMenu>().into();

    // Mount C1(2) with trigger slot holder H1(4) containing target T(6).
    apply(
        &mut c,
        vec![
            Op::Create {
                id: 2,
                tag: Tag::View,
            },
            Op::SetProp {
                id: 2,
                prop: Prop::Component(comp_name.clone()),
            },
            Op::Create {
                id: 4,
                tag: Tag::View,
            },
            Op::SetProp {
                id: 4,
                prop: Prop::ComponentSlot("trigger".into()),
            },
            Op::Create {
                id: 6,
                tag: Tag::View,
            },
            Op::Insert {
                parent: 4,
                child: 6,
                before: None,
            },
            Op::Insert {
                parent: 2,
                child: 4,
                before: None,
            },
            Op::Insert {
                parent: ROOT_ID,
                child: 2,
                before: None,
            },
        ],
    );
    let _ = c.commit().unwrap();
    assert_eq!(c.adopted_host(6), Some(2));
    assert!(
        c.nodes[c.key(6).unwrap() as usize]
            .events
            .contains(EventKind::Press)
    );

    // Create C2(12) and unattached slot holder H2(14); move T(6) directly from
    // H1(4) into unattached H2(14) without Op::Remove on H1(4). Detach C1(2)
    // but do NOT release C1(2)/H1(4) yet (delayed GC/destruction).
    apply(
        &mut c,
        vec![
            Op::Create {
                id: 12,
                tag: Tag::View,
            },
            Op::SetProp {
                id: 12,
                prop: Prop::Component(comp_name),
            },
            Op::Create {
                id: 14,
                tag: Tag::View,
            },
            Op::SetProp {
                id: 14,
                prop: Prop::ComponentSlot("trigger".into()),
            },
            Op::Insert {
                parent: 14,
                child: 6,
                before: None,
            },
            Op::Insert {
                parent: 12,
                child: 14,
                before: None,
            },
            Op::Remove {
                parent: ROOT_ID,
                child: 2,
            },
            Op::Insert {
                parent: ROOT_ID,
                child: 12,
                before: None,
            },
        ],
    );
    let _ = c.commit().unwrap();
    assert_eq!(c.adopted_host(6), Some(12));
    assert!(
        c.nodes[c.key(6).unwrap() as usize]
            .events
            .contains(EventKind::Press)
    );

    // Now release old host C1(2) and old holder H1(4).
    apply(&mut c, vec![Op::Release { id: 2 }, Op::Release { id: 4 }]);
    let _ = c.commit();

    // T(6) must still belong to C2(12) and keep its Press listener.
    assert_eq!(
        c.adopted_host(6),
        Some(12),
        "releasing old host C1 must not clear C2's adoption of T"
    );
    assert!(
        c.nodes[c.key(6).unwrap() as usize]
            .events
            .contains(EventKind::Press),
        "releasing old host C1 must not strip C2's Press listener from T"
    );

    assert!(
        c.listens(6, EventKind::Press),
        "releasing old host C1 must not strip C2's mounted Press listener from T"
    );

    // Pressing T(6) must invoke C2(12)'s handler (adopted JS elements return
    // false from `component_event` so JS handlers can also run).
    c.component_event(6, EventKind::Press, &EventPayload::None);
    let batch = c.commit().unwrap();
    assert!(
        batch
            .items
            .iter()
            .any(|i| matches!(i, MountItem::Text { text, .. } if text.text == "pressed 1")),
        "C2 should handle Press on T after C1 is destroyed: {:?}",
        batch.items
    );
}

/// Moving an adopted slot target `T` directly from attached holder `H1` into
/// already-attached holder `H2` must also clean up `H1` before `H2` adopts `T`.
#[test]
fn reparenting_slot_target_between_attached_holders_keeps_new_listeners_after_old_destroy() {
    let mut c = core();
    let mut registry = Registry::new();
    registry.register::<TriggerMenu>();
    c.set_components(registry);
    let comp_name: std::sync::Arc<str> = std::any::type_name::<TriggerMenu>().into();

    // Mount both C1(2)/H1(4) (holding T(6)) and C2(12)/H2(14) (initially empty).
    apply(
        &mut c,
        vec![
            Op::Create {
                id: 2,
                tag: Tag::View,
            },
            Op::SetProp {
                id: 2,
                prop: Prop::Component(comp_name.clone()),
            },
            Op::Create {
                id: 4,
                tag: Tag::View,
            },
            Op::SetProp {
                id: 4,
                prop: Prop::ComponentSlot("trigger".into()),
            },
            Op::Create {
                id: 6,
                tag: Tag::View,
            },
            Op::Insert {
                parent: 4,
                child: 6,
                before: None,
            },
            Op::Insert {
                parent: 2,
                child: 4,
                before: None,
            },
            Op::Insert {
                parent: ROOT_ID,
                child: 2,
                before: None,
            },
            Op::Create {
                id: 12,
                tag: Tag::View,
            },
            Op::SetProp {
                id: 12,
                prop: Prop::Component(comp_name),
            },
            Op::Create {
                id: 14,
                tag: Tag::View,
            },
            Op::SetProp {
                id: 14,
                prop: Prop::ComponentSlot("trigger".into()),
            },
            Op::Insert {
                parent: 12,
                child: 14,
                before: None,
            },
            Op::Insert {
                parent: ROOT_ID,
                child: 12,
                before: None,
            },
        ],
    );
    let _ = c.commit().unwrap();
    assert_eq!(c.adopted_host(6), Some(2));

    // Move T(6) directly from attached H1(4) to attached H2(14).
    apply(
        &mut c,
        vec![Op::Insert {
            parent: 14,
            child: 6,
            before: None,
        }],
    );
    let _ = c.commit();
    assert_eq!(c.adopted_host(6), Some(12));
    assert!(
        c.nodes[c.key(6).unwrap() as usize]
            .events
            .contains(EventKind::Press)
    );

    // Release C1(2) and H1(4).
    apply(
        &mut c,
        vec![
            Op::Remove {
                parent: ROOT_ID,
                child: 2,
            },
            Op::Release { id: 2 },
            Op::Release { id: 4 },
        ],
    );
    let _ = c.commit();

    assert_eq!(c.adopted_host(6), Some(12));
    assert!(
        c.nodes[c.key(6).unwrap() as usize]
            .events
            .contains(EventKind::Press)
    );
    assert!(c.listens(6, EventKind::Press));
    c.component_event(6, EventKind::Press, &EventPayload::None);
    let batch = c.commit().unwrap();
    assert!(
        batch
            .items
            .iter()
            .any(|i| matches!(i, MountItem::Text { text, .. } if text.text == "pressed 1")),
        "C2 should handle Press on T after C1 is destroyed: {:?}",
        batch.items
    );
}

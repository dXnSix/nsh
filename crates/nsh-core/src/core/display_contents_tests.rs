//! Scoped unit tests for `Display::Contents` layout flattening, mount-tree
//! transparency, dynamic display transitions, Rust builder API, and `dev_tree`
//! union bounding boxes.

use super::*;
use crate::{
    Display, Op, Prop, ROOT_ID, StyleValue, Tag,
    element::Registry,
    geometry::{Points, point, rect},
    mount::MountItem,
    prelude::*,
};

/// Tracks the simulated native view parent -> children hierarchy emitted by
/// `MountBatch` items so tests assert exact platform mount trees and order.
#[derive(Default)]
struct NativeTree {
    created: std::collections::HashSet<NodeId>,
    children: std::collections::HashMap<NodeId, Vec<NodeId>>,
    parent: std::collections::HashMap<NodeId, NodeId>,
    frames: std::collections::HashMap<NodeId, Bounds<Points>>,
}

impl NativeTree {
    fn new() -> Self {
        let mut t = Self::default();
        t.created.insert(ROOT_ID);
        t
    }

    fn apply(&mut self, batch: &MountBatch) {
        for item in &batch.items {
            match item {
                MountItem::Create { id, .. } => {
                    assert!(self.created.insert(*id), "duplicate Create for {id}");
                }
                MountItem::Insert {
                    parent,
                    child,
                    before,
                } => {
                    assert!(
                        self.created.contains(parent),
                        "Insert into uncreated parent {parent}"
                    );
                    assert!(
                        self.created.contains(child),
                        "Insert of uncreated child {child}"
                    );
                    if let Some(old_parent) = self.parent.insert(*child, *parent)
                        && let Some(list) = self.children.get_mut(&old_parent)
                    {
                        list.retain(|&c| c != *child);
                    }
                    let list = self.children.entry(*parent).or_default();
                    if let Some(b) = before {
                        let pos = list.iter().position(|&c| c == *b).unwrap_or_else(|| {
                            panic!("before anchor {b} not found in parent {parent}: {list:?}")
                        });
                        list.insert(pos, *child);
                    } else {
                        list.push(*child);
                    }
                }
                MountItem::Remove { id } => {
                    if let Some(old_parent) = self.parent.remove(id)
                        && let Some(list) = self.children.get_mut(&old_parent)
                    {
                        list.retain(|&c| c != *id);
                    }
                }
                MountItem::Delete { id } => {
                    assert!(self.created.remove(id), "Delete of uncreated {id}");
                    if let Some(old_parent) = self.parent.remove(id)
                        && let Some(list) = self.children.get_mut(&old_parent)
                    {
                        list.retain(|&c| c != *id);
                    }
                    self.children.remove(id);
                    self.frames.remove(id);
                }
                MountItem::Frame { id, frame } => {
                    assert!(
                        self.created.contains(id),
                        "Frame emitted for uncreated {id}"
                    );
                    self.frames.insert(*id, *frame);
                }
                _ => {}
            }
        }
    }

    fn children_of(&self, id: NodeId) -> &[NodeId] {
        self.children.get(&id).map_or(&[], Vec::as_slice)
    }
}

fn make_box(id: NodeId, w: f32, h: f32) -> Vec<Op> {
    vec![
        Op::Create { id, tag: Tag::View },
        style_op(
            id,
            &[
                ("width", StyleValue::Number(w)),
                ("height", StyleValue::Number(h)),
            ],
        ),
    ]
}

fn insert(parent: NodeId, child: NodeId) -> Op {
    Op::Insert {
        parent,
        child,
        before: None,
    }
}

#[test]
fn display_contents_flattens_into_flex_row_with_gap_and_mount_tree() {
    let mut c = core();
    let mut native = NativeTree::new();

    // Parent 2: flex-row, gap 10, offset (20, 15) inside root.
    let mut ops = vec![
        Op::Create {
            id: 2,
            tag: Tag::View,
        },
        style_op(
            2,
            &[
                ("display", StyleValue::Str("flex")),
                ("flexDirection", StyleValue::Str("row")),
                ("gap", StyleValue::Number(10.0)),
                ("marginLeft", StyleValue::Number(20.0)),
                ("marginTop", StyleValue::Number(15.0)),
            ],
        ),
        insert(ROOT_ID, 2),
    ];
    // Child A (4): 40x20
    ops.extend(make_box(4, 40.0, 20.0));
    ops.push(insert(2, 4));
    // Display::Contents wrapper S (6) holding C (8: 30x20) and D (10: 50x30)
    ops.push(Op::Create {
        id: 6,
        tag: Tag::View,
    });
    ops.push(style_op(6, &[("display", StyleValue::Str("contents"))]));
    ops.extend(make_box(8, 30.0, 20.0));
    ops.extend(make_box(10, 50.0, 30.0));
    ops.push(insert(6, 8));
    ops.push(insert(6, 10));
    ops.push(insert(2, 6));
    // Child B (12): 20x20
    ops.extend(make_box(12, 20.0, 20.0));
    ops.push(insert(2, 12));

    apply(&mut c, ops);
    let batch = c.commit().unwrap();
    native.apply(&batch);

    // S (6) must never be created natively; C (8) and D (10) mount directly in 2.
    assert!(
        !native.created.contains(&6),
        "contents node must not create native view"
    );
    assert_eq!(native.children_of(2), &[4, 8, 10, 12]);

    // Flex-row + 10px gap: A@0 (w=40), C@50 (w=30), D@90 (w=50), B@150 (w=20).
    assert_eq!(native.frames[&4], rect(0.0, 0.0, 40.0, 20.0));
    assert_eq!(native.frames[&8], rect(50.0, 0.0, 30.0, 20.0));
    assert_eq!(native.frames[&10], rect(90.0, 0.0, 50.0, 30.0));
    assert_eq!(native.frames[&12], rect(150.0, 0.0, 20.0, 20.0));

    // `measure()` returns accurate page positions for children (not double-counting S)
    // and the union bounding box for S itself.
    let m_c = c.measure(8).expect("measure C");
    assert_eq!(m_c.page, point(Points(70.0), Points(15.0)));
    let m_s = c.measure(6).expect("measure S");
    assert_eq!(m_s.frame, rect(50.0, 0.0, 90.0, 30.0));
    assert_eq!(m_s.page, point(Points(70.0), Points(15.0)));

    #[cfg(feature = "inspect")]
    {
        let tree = c.dev_tree();
        let s_node = tree
            .nodes
            .iter()
            .find(|n| n.id == 6)
            .expect("S in dev_tree");
        assert_eq!(s_node.children, vec![8, 10]);
        assert_eq!(s_node.frame, rect(50.0, 0.0, 90.0, 30.0));
        assert_eq!(s_node.page, Some(point(Points(70.0), Points(15.0))));

        // Picking inside D hits D first, then S, then parent 2.
        let picked = c.dev_pick(point(Points(120.0), Points(25.0)), None);
        assert_eq!(picked[0], 10);
        assert_eq!(picked[1], 6);
        assert_eq!(picked[2], 2);
    }
}

#[test]
fn display_contents_flattens_into_flex_col_and_css_grid() {
    let mut c = core();
    let mut native = NativeTree::new();

    // Flex column with gap 8
    let mut ops = vec![
        Op::Create {
            id: 2,
            tag: Tag::View,
        },
        style_op(
            2,
            &[
                ("display", StyleValue::Str("flex")),
                ("flexDirection", StyleValue::Str("column")),
                ("gap", StyleValue::Number(8.0)),
            ],
        ),
        insert(ROOT_ID, 2),
        Op::Create {
            id: 4,
            tag: Tag::View,
        },
        Op::SetProp {
            id: 4,
            prop: Prop::Class("contents".into()),
        },
        insert(2, 4),
    ];
    ops.extend(make_box(6, 100.0, 20.0));
    ops.extend(make_box(8, 100.0, 30.0));
    ops.push(insert(4, 6));
    ops.push(insert(4, 8));

    // CSS Grid: 2 columns of 50px, gap 10px
    ops.extend([
        Op::Create {
            id: 20,
            tag: Tag::View,
        },
        style_op(
            20,
            &[
                ("display", StyleValue::Str("grid")),
                ("gridTemplateColumns", StyleValue::Str("50px 50px")),
                ("gap", StyleValue::Number(10.0)),
            ],
        ),
        insert(ROOT_ID, 20),
        Op::Create {
            id: 22,
            tag: Tag::View,
        },
        style_op(22, &[("display", StyleValue::Str("contents"))]),
        insert(20, 22),
    ]);
    ops.extend(make_box(24, 50.0, 20.0));
    ops.extend(make_box(26, 50.0, 20.0));
    ops.extend(make_box(28, 50.0, 20.0));
    ops.push(insert(22, 24));
    ops.push(insert(22, 26));
    ops.push(insert(22, 28));

    apply(&mut c, ops);
    let batch = c.commit().unwrap();
    native.apply(&batch);

    // Flex-col assertions
    assert!(!native.created.contains(&4));
    assert_eq!(native.children_of(2), &[6, 8]);
    assert_eq!(native.frames[&6], rect(0.0, 0.0, 100.0, 20.0));
    assert_eq!(native.frames[&8], rect(0.0, 28.0, 100.0, 30.0));

    // CSS Grid assertions: 3 flattened items fill (0,0), (60,0), (0,30).
    assert!(!native.created.contains(&22));
    assert_eq!(native.children_of(20), &[24, 26, 28]);
    assert_eq!(native.frames[&24], rect(0.0, 0.0, 50.0, 20.0));
    assert_eq!(native.frames[&26], rect(60.0, 0.0, 50.0, 20.0));
    assert_eq!(native.frames[&28], rect(0.0, 30.0, 50.0, 20.0));

    #[cfg(feature = "inspect")]
    {
        let tree = c.dev_tree();
        let grid_slot = tree.nodes.iter().find(|n| n.id == 22).unwrap();
        assert_eq!(grid_slot.frame, rect(0.0, 0.0, 110.0, 50.0));
    }
}

#[test]
fn nested_display_contents_and_empty_contents_take_zero_gap() {
    let mut c = core();
    let mut native = NativeTree::new();

    let mut ops = vec![
        Op::Create {
            id: 2,
            tag: Tag::View,
        },
        style_op(
            2,
            &[
                ("display", StyleValue::Str("flex")),
                ("flexDirection", StyleValue::Str("row")),
                ("gap", StyleValue::Number(10.0)),
            ],
        ),
        insert(ROOT_ID, 2),
    ];
    ops.extend(make_box(4, 30.0, 20.0));
    ops.push(insert(2, 4));

    // Empty contents node (6) between 4 and nested contents (8 -> 10 -> [12, 14])
    ops.push(Op::Create {
        id: 6,
        tag: Tag::View,
    });
    ops.push(style_op(6, &[("display", StyleValue::Str("contents"))]));
    ops.push(insert(2, 6));

    ops.push(Op::Create {
        id: 8,
        tag: Tag::View,
    });
    ops.push(style_op(8, &[("display", StyleValue::Str("contents"))]));
    ops.push(Op::Create {
        id: 10,
        tag: Tag::View,
    });
    ops.push(style_op(10, &[("display", StyleValue::Str("contents"))]));
    ops.extend(make_box(12, 40.0, 25.0));
    ops.extend(make_box(14, 20.0, 35.0));
    ops.push(insert(10, 12));
    ops.push(insert(10, 14));
    ops.push(insert(8, 10));
    ops.push(insert(2, 8));

    apply(&mut c, ops);
    let batch = c.commit().unwrap();
    native.apply(&batch);

    assert!(!native.created.contains(&6));
    assert!(!native.created.contains(&8));
    assert!(!native.created.contains(&10));
    assert_eq!(native.children_of(2), &[4, 12, 14]);
    // Empty contents (6) contributes zero gap: 12 starts at 30 + 10 = 40.
    assert_eq!(native.frames[&4], rect(0.0, 0.0, 30.0, 20.0));
    assert_eq!(native.frames[&12], rect(40.0, 0.0, 40.0, 25.0));
    assert_eq!(native.frames[&14], rect(90.0, 0.0, 20.0, 35.0));

    #[cfg(feature = "inspect")]
    {
        let tree = c.dev_tree();
        let empty_s = tree.nodes.iter().find(|n| n.id == 6).unwrap();
        assert_eq!(empty_s.frame, Bounds::default());
        let outer_s = tree.nodes.iter().find(|n| n.id == 8).unwrap();
        let inner_s = tree.nodes.iter().find(|n| n.id == 10).unwrap();
        assert_eq!(inner_s.frame, rect(40.0, 0.0, 70.0, 35.0));
        assert_eq!(outer_s.frame, rect(40.0, 0.0, 70.0, 35.0));
    }
}

#[test]
fn display_transitions_none_contents_flex_reparent_and_relayout_cleanly() {
    let mut c = core();
    let mut native = NativeTree::new();

    // Parent 2: flex-row, gap 10. Siblings: before (4: 20x20), slot (6), after (12: 20x20).
    let mut ops = vec![
        Op::Create {
            id: 2,
            tag: Tag::View,
        },
        style_op(
            2,
            &[
                ("display", StyleValue::Str("flex")),
                ("flexDirection", StyleValue::Str("row")),
                ("gap", StyleValue::Number(10.0)),
            ],
        ),
        insert(ROOT_ID, 2),
    ];
    ops.extend(make_box(4, 20.0, 20.0));
    ops.push(insert(2, 4));
    // Start slot 6 as display: none (empty in production).
    ops.push(Op::Create {
        id: 6,
        tag: Tag::View,
    });
    ops.push(style_op(6, &[("display", StyleValue::Str("none"))]));
    ops.push(insert(2, 6));
    ops.extend(make_box(12, 20.0, 20.0));
    ops.push(insert(2, 12));

    apply(&mut c, ops);
    let batch = c.commit().unwrap();
    native.apply(&batch);
    assert_eq!(native.frames[&4], rect(0.0, 0.0, 20.0, 20.0));
    assert_eq!(native.frames[&12], rect(30.0, 0.0, 20.0, 20.0));

    // 1. Transition None -> Contents and insert children 8 (30x20) and 10 (40x20).
    let mut ops = vec![style_op(6, &[("display", StyleValue::Str("contents"))])];
    ops.extend(make_box(8, 30.0, 20.0));
    ops.extend(make_box(10, 40.0, 20.0));
    ops.push(insert(6, 8));
    ops.push(insert(6, 10));
    apply(&mut c, ops);
    let batch = c.commit().unwrap();
    native.apply(&batch);

    assert!(!native.created.contains(&6));
    assert_eq!(native.children_of(2), &[4, 8, 10, 12]);
    assert_eq!(native.frames[&4], rect(0.0, 0.0, 20.0, 20.0));
    assert_eq!(native.frames[&8], rect(30.0, 0.0, 30.0, 20.0));
    assert_eq!(native.frames[&10], rect(70.0, 0.0, 40.0, 20.0));
    assert_eq!(native.frames[&12], rect(120.0, 0.0, 20.0, 20.0));

    // 2. Transition Contents -> Flex (column with padding 5).
    apply(
        &mut c,
        vec![style_op(
            6,
            &[
                ("display", StyleValue::Str("flex")),
                ("flexDirection", StyleValue::Str("column")),
                ("padding", StyleValue::Number(5.0)),
            ],
        )],
    );
    let batch = c.commit().unwrap();
    native.apply(&batch);

    assert!(native.created.contains(&6));
    assert_eq!(native.children_of(2), &[4, 6, 12]);
    assert_eq!(native.children_of(6), &[8, 10]);
    // 6 is at x=30, width = 5 + 40 + 5 = 50, height = 5 + 20 + 20 + 5 = 50.
    assert_eq!(native.frames[&6], rect(30.0, 0.0, 50.0, 50.0));
    assert_eq!(native.frames[&8], rect(5.0, 5.0, 30.0, 20.0));
    assert_eq!(native.frames[&10], rect(5.0, 25.0, 40.0, 20.0));
    assert_eq!(native.frames[&12], rect(90.0, 0.0, 20.0, 20.0));

    // 3. Transition Flex -> Contents again: children return to 2 in exact order, 6 is deleted.
    apply(
        &mut c,
        vec![style_op(6, &[("display", StyleValue::Str("contents"))])],
    );
    let batch = c.commit().unwrap();
    native.apply(&batch);

    assert!(!native.created.contains(&6));
    assert_eq!(native.children_of(2), &[4, 8, 10, 12]);
    assert_eq!(native.frames[&8], rect(30.0, 0.0, 30.0, 20.0));
    assert_eq!(native.frames[&10], rect(70.0, 0.0, 40.0, 20.0));
    assert_eq!(native.frames[&12], rect(120.0, 0.0, 20.0, 20.0));

    // 4. Transition Contents -> None: gap closes and children hide.
    apply(
        &mut c,
        vec![style_op(6, &[("display", StyleValue::Str("none"))])],
    );
    let batch = c.commit().unwrap();
    native.apply(&batch);

    assert!(native.created.contains(&6));
    assert_eq!(native.children_of(2), &[4, 6, 12]);
    assert_eq!(native.frames[&12], rect(30.0, 0.0, 20.0, 20.0));
    assert_eq!(native.frames[&8], Bounds::default());
}

#[derive(Clone, PartialEq, Props)]
struct TransparentSlotProps {
    name: crate::element::Prop<SharedString>,
    children: crate::element::Prop<Children>,
}

#[component]
fn TransparentSlot(props: TransparentSlotProps) -> impl IntoElement {
    design_slot(props.name);
    view()
        .style_with(move |s| {
            if props.children.get().is_empty() {
                s.hidden()
            } else {
                s.contents()
            }
        })
        .children_each(props.children, |child, _| child)
}

#[derive(Clone, PartialEq, Props)]
struct DisplayEnumSlotProps {
    children: crate::element::Prop<Children>,
}

#[component]
fn DisplayEnumSlot(props: DisplayEnumSlotProps) -> impl IntoElement {
    view()
        .display(Display::Contents)
        .children_each(props.children, |child, _| child)
}

#[test]
fn rust_component_slot_builder_contents_and_display_enum_preserve_dev_place() {
    let mut c = core();
    let mut registry = Registry::new();
    registry
        .register::<TransparentSlot>()
        .register::<DisplayEnumSlot>();
    c.set_components(registry);
    let mut native = NativeTree::new();

    // Flex-row container 2 with gap 12 hosting TransparentSlot (4) with two children (6, 8)
    // and DisplayEnumSlot (10) with one child (12).
    let mut ops = vec![
        Op::Create {
            id: 2,
            tag: Tag::View,
        },
        style_op(
            2,
            &[
                ("display", StyleValue::Str("flex")),
                ("flexDirection", StyleValue::Str("row")),
                ("gap", StyleValue::Number(12.0)),
            ],
        ),
        insert(ROOT_ID, 2),
        Op::Create {
            id: 4,
            tag: Tag::View,
        },
        Op::SetProp {
            id: 4,
            prop: Prop::Component(std::any::type_name::<TransparentSlot>().into()),
        },
        Op::SetProp {
            id: 4,
            prop: Prop::RustProp(
                "name",
                Some(crate::element::AnyValue::new(SharedString::from("items"))),
            ),
        },
    ];
    ops.extend(make_box(6, 30.0, 20.0));
    ops.extend(make_box(8, 40.0, 24.0));
    ops.push(insert(4, 6));
    ops.push(insert(4, 8));
    ops.push(insert(2, 4));

    ops.push(Op::Create {
        id: 10,
        tag: Tag::View,
    });
    ops.push(Op::SetProp {
        id: 10,
        prop: Prop::Component(std::any::type_name::<DisplayEnumSlot>().into()),
    });
    ops.extend(make_box(12, 25.0, 20.0));
    ops.push(insert(10, 12));
    ops.push(insert(2, 10));

    apply(&mut c, ops);
    let batch = c.commit().unwrap();
    native.apply(&batch);

    assert!(!native.created.contains(&4));
    assert!(!native.created.contains(&10));
    assert_eq!(native.children_of(2), &[6, 8, 12]);
    // 6@0 (w=30), 8@42 (w=40), 12@94 (w=25)
    assert_eq!(native.frames[&6], rect(0.0, 0.0, 30.0, 20.0));
    assert_eq!(native.frames[&8], rect(42.0, 0.0, 40.0, 24.0));
    assert_eq!(native.frames[&12], rect(94.0, 0.0, 25.0, 20.0));

    #[cfg(feature = "inspect")]
    {
        let tree = c.dev_tree();
        let slot_node = tree
            .nodes
            .iter()
            .find(|n| n.id == 4)
            .expect("slot in dev_tree");
        assert_eq!(slot_node.frame, rect(0.0, 0.0, 82.0, 24.0));
        let place = slot_node.place.as_ref().expect("slot keeps DevPlace");
        assert_eq!(place.name.as_ref(), "items");
    }
}

#[test]
fn overlay_inside_display_contents_resolves_host_positions_and_tab_order() {
    let mut c = core();
    let mut native = NativeTree::new();

    // Outer container 2 (e.g. Collapsible) -> Display::Contents slot 4 ->
    // trigger button 6 (80x24 at (10, 20)) and anchored Popover overlay 8
    // containing content box 10 (120x60).
    let mut ops = vec![
        Op::Create {
            id: 2,
            tag: Tag::View,
        },
        style_op(
            2,
            &[
                ("paddingLeft", StyleValue::Number(10.0)),
                ("paddingTop", StyleValue::Number(20.0)),
            ],
        ),
        insert(ROOT_ID, 2),
        Op::Create {
            id: 4,
            tag: Tag::View,
        },
        style_op(4, &[("display", StyleValue::Str("contents"))]),
        insert(2, 4),
    ];
    ops.extend(make_box(6, 80.0, 24.0));
    ops.push(insert(4, 6));

    // Nested Display::Contents wrapper 12 holding the overlay 8 (tests recursive
    // contents ancestors for `overlay_host`, `overlay_in_view_live`, and
    // `last_native_in`).
    ops.extend([
        Op::Create {
            id: 12,
            tag: Tag::View,
        },
        style_op(12, &[("display", StyleValue::Str("contents"))]),
        insert(4, 12),
        Op::Create {
            id: 8,
            tag: Tag::Overlay,
        },
        overlay_prop(
            8,
            crate::OverlayProp::Anchor(crate::overlay::OverlayAnchor::Node(6)),
        ),
        overlay_prop(
            8,
            crate::OverlayProp::Placement(crate::overlay::Placement::Bottom),
        ),
        insert(12, 8),
    ]);
    ops.extend(make_box(10, 120.0, 60.0));
    ops.push(insert(8, 10));

    apply(&mut c, ops);
    let batch = c.commit().unwrap();
    native.apply(&batch);

    // Contents nodes never mount natively; overlay 8 resolves ROOT_ID as host,
    // mounts in ROOT_ID, is live in view, and positions below trigger 6 (y = 20 + 24 = 44).
    assert!(!native.created.contains(&4));
    assert!(!native.created.contains(&12));
    assert!(native.created.contains(&8), "overlay must be created");
    assert!(
        native.children_of(ROOT_ID).contains(&8),
        "overlay must mount in ROOT_ID: {:?}",
        native.children_of(ROOT_ID)
    );
    let overlay_key = c.key(8).unwrap();
    let overlay_state = c.overlay(overlay_key).expect("overlay state");
    assert_eq!(overlay_state.host, Some(ROOT_ID));
    assert!(
        overlay_state.in_view,
        "overlay must stay in_view under Display::Contents"
    );
    // `last_native_in` must descend through Display::Contents to find trigger 6 as tab predecessor.
    assert_eq!(overlay_state.tab_after, Some(6));
    let overlay_frame = native.frames.get(&8).expect("overlay frame emitted");
    assert_eq!(overlay_frame.size, size_pt(120.0, 60.0));
    assert!(
        (overlay_frame.origin.y.0 - 44.0).abs() < 1.0,
        "overlay should sit directly below trigger at y=44, got {:?}",
        overlay_frame
    );

    // Hiding the outer container 2 (`display: none`) must still take the overlay out of view.
    apply(
        &mut c,
        vec![style_op(2, &[("display", StyleValue::Str("none"))])],
    );
    let batch = c.commit().unwrap();
    native.apply(&batch);
    let overlay_state = c.overlay(overlay_key).expect("overlay state");
    assert_eq!(overlay_state.host, None);
    assert!(!overlay_state.in_view);
    assert!(!native.children_of(ROOT_ID).contains(&8));

    // Restoring container 2 brings the overlay back with host = ROOT_ID and valid position.
    apply(
        &mut c,
        vec![style_op(
            2,
            &[
                ("display", StyleValue::Str("flex")),
                ("paddingLeft", StyleValue::Number(10.0)),
                ("paddingTop", StyleValue::Number(20.0)),
            ],
        )],
    );
    let batch = c.commit().unwrap();
    native.apply(&batch);
    let overlay_state = c.overlay(overlay_key).expect("overlay state");
    assert_eq!(overlay_state.host, Some(ROOT_ID));
    assert!(overlay_state.in_view);
    assert!(native.children_of(ROOT_ID).contains(&8));
}

use super::*;

/// What the core does for the TV's focus (`directional.rs`): the views
/// focus props name, found in every commit, and a list scrolled to the row
/// an arrow went to before that row was mounted.
mod directional_focus {
    use std::collections::HashMap;

    use super::*;
    use crate::{
        element::{FocusGroupTargets, FocusTarget},
        focus::{Direction, GroupConfig, NextFocus},
    };

    fn view(id: NodeId) -> Vec<Op> {
        vec![
            Op::Create { id, tag: Tag::View },
            style_op(id, &[("height", StyleValue::Number(20.0))]),
            Op::Insert {
                parent: ROOT_ID,
                child: id,
                before: None,
            },
        ]
    }

    fn props_of(batch: &MountBatch, id: NodeId) -> Option<ViewProps> {
        batch.items.iter().rev().find_map(|item| match item {
            MountItem::ViewProps { id: of, props } if *of == id => Some((**props).clone()),
            _ => None,
        })
    }

    fn set(c: &mut Core<FakeEngine>, id: NodeId, prop: Prop) {
        c.apply(Op::SetProp { id, prop }).unwrap();
    }

    #[test]
    fn auto_and_preferred_focus_reach_the_view_s_props() {
        let mut c = core();
        apply(&mut c, view(2));
        c.commit();
        set(&mut c, 2, Prop::AutoFocus(true));
        set(&mut c, 2, Prop::PreferredFocus(true));
        let props = props_of(&c.commit().unwrap(), 2).expect("props sent");
        assert!(props.auto_focus && props.preferred_focus);
        // An input's is its config's, as before.
        let mut c = input_core();
        c.commit();
        set(&mut c, 2, Prop::AutoFocus(true));
        let batch = c.commit().unwrap();
        assert!(props_of(&batch, 2).is_none_or(|p| !p.auto_focus));
        assert!(batch.items.iter().any(|item| matches!(
            item,
            MountItem::Input { id: 2, config } if config.auto_focus
        )));
    }

    #[test]
    fn a_route_names_its_view_once_it_is_made() {
        let mut c = core();
        apply(&mut c, view(2));
        c.commit();
        set(&mut c, 2, Prop::NextFocusDown(Some(FocusTarget::Node(4))));
        set(&mut c, 2, Prop::NextFocusRight(Some(FocusTarget::Node(2))));
        // Node 4 is not made yet: Down names nothing.
        let props = props_of(&c.commit().unwrap(), 2).expect("props sent");
        let mut expected = NextFocus {
            right: Some(2),
            ..NextFocus::default()
        };
        assert_eq!(props.next_focus, expected);
        // Made later, it is found without the route being set again.
        apply(&mut c, view(4));
        let props = props_of(&c.commit().unwrap(), 2).expect("props sent again");
        expected.down = Some(4);
        assert_eq!(props.next_focus, expected);
        // Nothing it names changed: nothing is sent.
        c.apply(style_op(4, &[("height", StyleValue::Number(30.0))]))
            .unwrap();
        assert!(c.commit().is_none_or(|b| props_of(&b, 2).is_none()));
        // Cleared, it goes.
        set(&mut c, 2, Prop::NextFocusDown(None));
        set(&mut c, 2, Prop::NextFocusRight(None));
        let props = props_of(&c.commit().unwrap(), 2).expect("props sent");
        assert!(props.next_focus.is_empty());
        assert!(c.focus_refs.is_empty());
    }

    #[test]
    fn a_focus_group_carries_its_trap_and_the_destinations_found() {
        let mut c = core();
        apply(&mut c, view(2));
        apply(&mut c, view(4));
        c.commit();
        let group = FocusGroupTargets {
            trap: true,
            destinations: vec![FocusTarget::Node(98), FocusTarget::Node(4)],
        };
        set(&mut c, 2, Prop::FocusGroup(Some(group)));
        let props = props_of(&c.commit().unwrap(), 2).expect("props sent");
        let expected = GroupConfig {
            trap: true,
            destinations: vec![4],
        };
        assert_eq!(props.focus_group, Some(expected));
        set(&mut c, 2, Prop::FocusGroup(None));
        let props = props_of(&c.commit().unwrap(), 2).expect("props sent");
        assert_eq!(props.focus_group, None);
    }

    /// The cells take presses: each row is a stop of the keyboard focus.
    fn pressable(c: &mut Core<FakeEngine>, cells: &[u32]) {
        for &id in cells {
            c.apply(Op::Listen {
                id,
                event: EventKind::Press,
                enabled: true,
            })
            .unwrap();
        }
    }

    /// A list of 1000 rows of 100 points that take presses, its window
    /// rendered: the cell showing each item.
    fn rendered_list(c: &mut Core<FakeEngine>) -> (u32, Vec<u32>, HashMap<u32, NodeId>) {
        thousand_rows(c);
        c.commit();
        let (mut next_id, mut cells) = (100, Vec::new());
        render_binds(c, &mut next_id, &mut cells, 100.0);
        pressable(c, &cells);
        c.commit();
        let shown = shown(c, &cells);
        (next_id, cells, shown)
    }

    /// The items the cells show, from the core's own slots.
    fn shown(c: &Core<FakeEngine>, cells: &[u32]) -> HashMap<u32, NodeId> {
        let list = c.key(2).unwrap();
        let state = c.nodes[list as usize].list.as_ref().unwrap();
        cells
            .iter()
            .filter_map(|&id| {
                let key = c.key(id).ok()?;
                let index = state.slots.iter().find(|s| s.cell == key)?.ready()?;
                Some((index, id))
            })
            .collect()
    }

    /// The cell a batch sends `Command::Focus`, if any.
    fn focus_command(batch: Option<MountBatch>) -> Option<NodeId> {
        batch?.items.iter().find_map(|item| match item {
            MountItem::Command {
                id,
                command: Command::Focus,
            } => Some(*id),
            _ => None,
        })
    }

    #[test]
    fn an_arrow_past_the_mounted_rows_scrolls_the_list_and_focuses_the_row() {
        let mut c = core();
        let (mut next_id, mut cells, shown_now) = rendered_list(&mut c);
        let last = *shown_now.keys().max().unwrap();
        assert!(c.focus_past(shown_now[&last], Direction::Down));
        let batch = c.commit().unwrap();
        // The list scrolls to the next row, by index: its end at the
        // viewport's (400 points tall).
        let y = (last + 2) as f32 * 100.0 - 400.0;
        assert!(batch.items.iter().any(|item| matches!(
            item,
            MountItem::Command { id: 2, command: Command::ScrollTo { y: to, animated: true, .. } }
                if to.0 == y
        )));
        assert_eq!(focus_command(Some(batch)), None);
        // Once the row shows in a cell, the cell takes the focus, once.
        c.set_scroll_offset(2, point(px(0.0), px(y)), u32::MAX);
        let mut focused = focus_command(c.commit());
        render_binds(&mut c, &mut next_id, &mut cells, 100.0);
        pressable(&mut c, &cells);
        focused = focused.or(focus_command(c.commit()));
        assert!(focused.is_some());
        assert_eq!(focused, shown(&c, &cells).get(&(last + 1)).copied());
        assert!(c.pending_row.is_none());
        assert_eq!(focus_command(c.commit()), None);
    }

    #[test]
    fn the_first_stop_inside_a_row_takes_the_focus() {
        let mut c = core();
        apply(&mut c, view(2));
        apply(
            &mut c,
            vec![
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
                Op::Listen {
                    id: 6,
                    event: EventKind::Press,
                    enabled: true,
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
                Op::SetProp {
                    id: 8,
                    prop: Prop::Focusable(Some(true)),
                },
                Op::Insert {
                    parent: 2,
                    child: 8,
                    before: Some(4),
                },
            ],
        );
        c.commit();
        let key = c.key(2).unwrap();
        // In tree order: the focusable view before the pressable's parent.
        assert_eq!(c.first_stop_in(key), c.key(8).ok());
        c.apply(Op::SetProp {
            id: 8,
            prop: Prop::Focusable(Some(false)),
        })
        .unwrap();
        assert_eq!(c.first_stop_in(key), c.key(6).ok());
        // None at all.
        assert_eq!(c.first_stop_in(c.key(8).unwrap()), None);
    }

    #[test]
    fn an_arrow_that_leaves_the_list_or_its_end_scrolls_nothing() {
        let mut c = core();
        let (_, _, shown) = rendered_list(&mut c);
        // Across a list of one column, and before its first row.
        assert!(!c.focus_past(shown[&0], Direction::Right));
        assert!(!c.focus_past(shown[&0], Direction::Up));
        // A view in no list.
        apply(&mut c, view(4));
        c.commit();
        assert!(!c.focus_past(4, Direction::Down));
        assert!(!c.focus_past(999, Direction::Down));
        assert!(c.pending_row.is_none());
    }

    #[test]
    fn a_row_waiting_is_forgotten_when_the_focus_moves_elsewhere() {
        let mut c = core();
        let (_, _, shown) = rendered_list(&mut c);
        let last = *shown.keys().max().unwrap();
        assert!(c.focus_past(shown[&last], Direction::Down));
        c.commit();
        assert!(c.pending_row.is_some());
        // Another view reports the focus.
        apply(&mut c, view(4));
        c.set_states(4, crate::tailwind::state::FOCUSED);
        c.commit();
        assert!(c.pending_row.is_none());
    }

    /// A list of 1000 items of 100 points along its axis (vertical: 400
    /// tall; horizontal: 400 wide) that take presses, with `props` set
    /// (and the root's with `rtl`), its window rendered: the cell showing
    /// each item.
    fn list_with(
        c: &mut Core<FakeEngine>,
        props: &[Prop],
        horizontal: bool,
        rtl: bool,
    ) -> (u32, Vec<u32>, HashMap<u32, NodeId>) {
        let n = StyleValue::Number;
        let mut ops = Vec::new();
        if rtl {
            ops.push(Op::SetProp {
                id: ROOT_ID,
                prop: Prop::LayoutDirection(true),
            });
        }
        ops.push(Op::Create {
            id: 2,
            tag: Tag::List,
        });
        ops.push(if horizontal {
            style_op(2, &[("width", n(400.0)), ("height", n(100.0))])
        } else {
            style_op(2, &[("height", n(400.0))])
        });
        for prop in [
            Prop::Horizontal(horizontal),
            Prop::EstimatedItemSize(px(50.0)),
            Prop::Count(1000),
        ]
        .into_iter()
        .chain(props.iter().cloned())
        {
            ops.push(Op::SetProp { id: 2, prop });
        }
        ops.push(Op::Insert {
            parent: ROOT_ID,
            child: 2,
            before: None,
        });
        apply(c, ops);
        c.commit();
        let (mut next_id, mut cells) = (100, Vec::new());
        bind_rows(c, &mut next_id, &mut cells, horizontal);
        pressable(c, &cells);
        c.commit();
        let shown = shown(c, &cells);
        (next_id, cells, shown)
    }

    /// The list's binds, each cell 100 points along the list's axis.
    fn bind_rows(
        c: &mut Core<FakeEngine>,
        next_id: &mut u32,
        cells: &mut Vec<u32>,
        horizontal: bool,
    ) {
        let main = if horizontal { "width" } else { "height" };
        let mut binds = Vec::new();
        c.take_list_binds(&mut binds);
        c.take_paced_list_binds(usize::MAX, &mut binds);
        for bind in binds {
            for (slot, index) in bind.binds {
                while cells.len() <= slot as usize {
                    let id = *next_id;
                    *next_id += 1;
                    apply(
                        c,
                        vec![
                            Op::Create { id, tag: Tag::Cell },
                            Op::SetProp {
                                id,
                                prop: Prop::Slot(CellSlot::Item(cells.len() as u32)),
                            },
                            Op::Insert {
                                parent: bind.list,
                                child: id,
                                before: None,
                            },
                        ],
                    );
                    cells.push(id);
                }
                let cell = cells[slot as usize];
                c.apply(style_op(cell, &[(main, StyleValue::Number(100.0))]))
                    .unwrap();
                c.apply(Op::SetProp {
                    id: cell,
                    prop: Prop::CellIndex(index),
                })
                .unwrap();
            }
        }
    }

    /// The list's scroll commands followed (each offset reported back, the
    /// rows it brings rendered) until it rests: its offset along its axis
    /// then, and where along it the row of `index` is in the viewport
    /// (its start and end).
    fn rest_at(
        c: &mut Core<FakeEngine>,
        next_id: &mut u32,
        cells: &mut Vec<u32>,
        horizontal: bool,
        index: u32,
    ) -> (f32, f32, f32) {
        let mut frames = HashMap::new();
        let mut offset = None;
        for _ in 0..8 {
            let Some(batch) = c.commit() else { break };
            let mut moved = false;
            for item in &batch.items {
                match item {
                    MountItem::Frame { id, frame } => {
                        frames.insert(*id, *frame);
                    }
                    MountItem::Command {
                        id: 2,
                        command: Command::ScrollTo { x, y, .. },
                    } => {
                        c.set_scroll_offset(2, point(*x, *y), u32::MAX);
                        offset = Some(if horizontal { x.0 } else { y.0 });
                        moved = true;
                    }
                    _ => {}
                }
            }
            bind_rows(c, next_id, cells, horizontal);
            pressable(c, cells);
            if !moved && c.pending_row.is_none() {
                break;
            }
        }
        let offset = offset.expect("the list scrolled");
        let cell = shown(c, cells)[&index];
        let frame = frames[&cell];
        let (start, size) = if horizontal {
            (frame.origin.x.0, frame.size.width.0)
        } else {
            (frame.origin.y.0, frame.size.height.0)
        };
        (offset, start - offset, start + size - offset)
    }

    #[test]
    fn an_inverted_list_brings_its_next_row_in_at_the_top() {
        let mut c = core();
        let (mut next_id, mut cells, shown) =
            list_with(&mut c, &[Prop::Inverted(true)], false, false);
        let last = *shown.keys().max().unwrap();
        // Item 0 is at the bottom: Down from it is past the list's start.
        assert!(!c.focus_past(shown[&0], Direction::Down));
        // Up goes on to the next item, above.
        assert!(c.focus_past(shown[&last], Direction::Up));
        assert_eq!(c.pending_row.map(|(row, _)| row.index), Some(last + 1));
        let (_, start, end) = rest_at(&mut c, &mut next_id, &mut cells, false, last + 1);
        assert_eq!((start, end), (0.0, 100.0), "at the top of the viewport");
    }

    #[test]
    fn a_right_to_left_list_brings_its_next_row_in_at_the_left() {
        let mut c = core();
        let (mut next_id, mut cells, shown) = list_with(&mut c, &[], true, true);
        let last = *shown.keys().max().unwrap();
        // Item 0 is at the right: Right from it is past the list's start.
        assert!(!c.focus_past(shown[&0], Direction::Right));
        assert!(c.focus_past(shown[&last], Direction::Left));
        assert_eq!(c.pending_row.map(|(row, _)| row.index), Some(last + 1));
        // The list's offsets run left to right as laid out (the platform
        // mirrors it): the end of its viewport shows at the left.
        let (_, start, end) = rest_at(&mut c, &mut next_id, &mut cells, true, last + 1);
        assert_eq!((start, end), (300.0, 400.0), "at the left of the viewport");
    }

    #[test]
    fn an_inverted_right_to_left_list_brings_its_next_row_in_at_the_right() {
        let mut c = core();
        let (mut next_id, mut cells, shown) =
            list_with(&mut c, &[Prop::Inverted(true)], true, true);
        let last = *shown.keys().max().unwrap();
        // Inverted and mirrored: item 0 at the left, the next ones to its
        // right.
        assert!(!c.focus_past(shown[&0], Direction::Left));
        assert!(c.focus_past(shown[&last], Direction::Right));
        assert_eq!(c.pending_row.map(|(row, _)| row.index), Some(last + 1));
        // The start of its viewport as laid out shows at the right.
        let (_, start, end) = rest_at(&mut c, &mut next_id, &mut cells, true, last + 1);
        assert_eq!((start, end), (0.0, 100.0), "at the right of the viewport");
    }

    #[test]
    fn a_grid_steps_a_row_of_columns_at_a_time() {
        let mut c = core();
        let (mut next_id, mut cells, shown) = list_with(&mut c, &[Prop::Columns(4)], false, false);
        let last = *shown.keys().max().unwrap();
        let from = last - last % 4;
        // Across: along the row, not past the list.
        assert!(!c.focus_past(shown[&from], Direction::Left));
        assert!(c.focus_past(shown[&from], Direction::Down));
        assert_eq!(c.pending_row.map(|(row, _)| row.index), Some(from + 4));
        let (_, start, end) = rest_at(&mut c, &mut next_id, &mut cells, false, from + 4);
        assert_eq!(
            (start, end),
            (300.0, 400.0),
            "at the bottom of the viewport"
        );
    }
}

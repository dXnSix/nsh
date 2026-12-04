//! A component JS made, taken out of the component it was placed in and
//! placed in another one: its view goes on there, whenever the first one
//! goes.

use super::*;
use crate::{
    Prop,
    element::{Component, Registry},
    prelude::*,
};

#[derive(Clone, Copy, PartialEq, Props)]
struct HolderProps {
    children: Children,
}

/// Places the app's children.
#[component]
fn Holder(props: HolderProps) -> impl IntoElement {
    view().child(props.children)
}

#[derive(Default, Clone)]
struct Count(u32);

#[derive(Clone, Copy, PartialEq, Props)]
struct NoProps {}

thread_local! {
    /// The runs of [`Counter`]'s text, and the counters that went.
    static RUNS: std::cell::Cell<(u32, u32)> = const { std::cell::Cell::new((0, 0)) };
}

/// Shows a global and its own state: a press counts both.
#[component]
fn Counter(_props: NoProps) -> impl IntoElement {
    let shared = global::<Count>();
    let own = signal(0);
    cleanup(|| RUNS.with(|r| r.set((r.get().0, r.get().1 + 1))));
    view()
        .on_press(move |_: &()| {
            shared.update(|c| c.0 += 1);
            own.update(|n| *n += 1);
        })
        .child(text(move || {
            RUNS.with(|r| r.set((r.get().0 + 1, r.get().1)));
            format!("shared {} own {}", shared.with(|c| c.0), own.get())
        }))
}

const FIRST: NodeId = 2;
const SECOND: NodeId = 4;
const COUNTER: NodeId = 6;
const WRAP: NodeId = 8;

fn component<C: Component>(id: NodeId) -> Vec<Op> {
    vec![
        Op::Create { id, tag: Tag::View },
        Op::SetProp {
            id,
            prop: Prop::Component(std::any::type_name::<C>().into()),
        },
    ]
}

fn insert(parent: NodeId, child: NodeId) -> Op {
    Op::Insert {
        parent,
        child,
        before: None,
    }
}

fn remove(parent: NodeId, child: NodeId) -> Op {
    Op::Remove { parent, child }
}

/// `<Holder><View><Counter/></View></Holder>` beside an empty `<Holder/>`,
/// the counter pressed once.
fn started() -> Core<FakeEngine> {
    let mut c = core();
    let mut registry = Registry::new();
    registry.register::<Holder>().register::<Counter>();
    c.set_components(registry);
    let mut ops = component::<Holder>(FIRST);
    ops.extend(component::<Holder>(SECOND));
    ops.extend(component::<Counter>(COUNTER));
    ops.push(Op::Create {
        id: WRAP,
        tag: Tag::View,
    });
    ops.extend([
        insert(WRAP, COUNTER),
        insert(FIRST, WRAP),
        insert(ROOT_ID, FIRST),
        insert(ROOT_ID, SECOND),
    ]);
    apply(&mut c, ops);
    c.commit().unwrap();
    press(&mut c, "shared 1 own 1");
    c
}

/// The texts `batch` sets.
fn texts(batch: &MountBatch) -> Vec<String> {
    batch
        .items
        .iter()
        .filter_map(|i| match i {
            MountItem::Text { text, .. } => Some(text.text.clone()),
            _ => None,
        })
        .collect()
}

/// A press on the counter shows `text`.
#[track_caller]
fn press(c: &mut Core<FakeEngine>, text: &str) {
    assert!(c.component_event(COUNTER, EventKind::Press, &EventPayload::None));
    assert_eq!(texts(&c.commit().unwrap()), [text]);
}

#[test]
fn moved_and_the_first_one_released_in_one_batch() {
    let mut c = started();
    apply(
        &mut c,
        vec![
            remove(FIRST, WRAP),
            insert(SECOND, WRAP),
            remove(ROOT_ID, FIRST),
            Op::Release { id: FIRST },
        ],
    );
    c.commit().unwrap();
    press(&mut c, "shared 2 own 2");
}

#[test]
fn moved_before_the_first_one_is_released() {
    let mut c = started();
    apply(&mut c, vec![remove(FIRST, WRAP), insert(SECOND, WRAP)]);
    c.commit().unwrap();
    press(&mut c, "shared 2 own 2");
    apply(
        &mut c,
        vec![remove(ROOT_ID, FIRST), Op::Release { id: FIRST }],
    );
    c.commit().unwrap();
    press(&mut c, "shared 3 own 3");
}

#[test]
fn kept_out_of_the_tree_while_the_first_one_is_released() {
    let mut c = started();
    apply(&mut c, vec![remove(FIRST, WRAP)]);
    c.commit().unwrap();
    apply(
        &mut c,
        vec![remove(ROOT_ID, FIRST), Op::Release { id: FIRST }],
    );
    c.commit().unwrap();
    apply(&mut c, vec![insert(SECOND, WRAP)]);
    c.commit().unwrap();
    press(&mut c, "shared 2 own 2");
}

#[test]
fn released_around_it_then_placed_again() {
    let mut c = started();
    apply(
        &mut c,
        vec![remove(ROOT_ID, FIRST), Op::Release { id: FIRST }],
    );
    c.commit().unwrap();
    apply(&mut c, vec![insert(SECOND, WRAP)]);
    c.commit().unwrap();
    press(&mut c, "shared 2 own 2");
}

/// Out of the tree nothing in it runs once the one it was in went; what
/// changed meanwhile shows when it is placed again, once.
#[test]
fn what_changed_while_it_was_out_shows_when_it_is_placed_again() {
    let mut c = started();
    apply(
        &mut c,
        vec![remove(ROOT_ID, FIRST), Op::Release { id: FIRST }],
    );
    c.commit().unwrap();
    let (runs, _) = RUNS.with(std::cell::Cell::get);
    for _ in 0..3 {
        c.component_event(COUNTER, EventKind::Press, &EventPayload::None);
        let _ = c.commit();
    }
    assert_eq!(RUNS.with(std::cell::Cell::get), (runs, 0));
    apply(&mut c, vec![insert(SECOND, WRAP)]);
    assert_eq!(texts(&c.commit().unwrap()), ["shared 4 own 4"]);
    assert_eq!(RUNS.with(std::cell::Cell::get), (runs + 1, 0));
}

/// Released while it is out, it goes.
#[test]
fn released_out_of_the_tree_it_goes() {
    let mut c = started();
    apply(
        &mut c,
        vec![remove(ROOT_ID, FIRST), Op::Release { id: FIRST }],
    );
    c.commit().unwrap();
    assert_eq!(RUNS.with(std::cell::Cell::get).1, 0);
    apply(
        &mut c,
        vec![Op::Release { id: WRAP }, Op::Release { id: COUNTER }],
    );
    let _ = c.commit();
    assert_eq!(RUNS.with(std::cell::Cell::get).1, 1);
}

//! `Styled::outline` takes a binding, as `Styled::ring` and
//! `Styled::outline_offset` do: an outline whose width reads a signal or a
//! closure is drawn again at the new width when it changes, while keeping the
//! outline's style (solid by default, or an explicit dashed/dotted style).

use std::cell::Cell;

use super::*;
use crate::{BorderStyle, MountBatch, MountItem, effects::Outline, element::Root, prelude::*};

/// The last outline a batch sets.
fn last_outline(batch: &MountBatch) -> Option<Outline> {
    batch.items.iter().rev().find_map(|i| match i {
        MountItem::ViewStyle { style, .. } if style.outline != Outline::NONE => Some(style.outline),
        _ => None,
    })
}

thread_local! {
    static WIDTH: Cell<Option<Signal<AbsoluteLength>>> = const { Cell::new(None) };
    static SCALE: Cell<Option<Signal<f32>>> = const { Cell::new(None) };
}

#[component]
fn SignalOutline() -> impl IntoElement {
    let width = signal(AbsoluteLength::from(px(1.0)));
    WIDTH.with(|w| w.set(Some(width)));
    view().size_10().outline(width)
}

#[test]
fn an_outline_bound_to_a_signal_follows_it() {
    let mut c = core();
    c.mount_root(&Root::of::<SignalOutline>());
    let outline = last_outline(&c.commit().unwrap()).unwrap();
    assert_eq!(
        (outline.width, outline.style),
        (px(1.0), BorderStyle::Solid)
    );
    let width = WIDTH.with(Cell::get).unwrap();
    {
        let _entered = c.components.runtime.enter();
        width.set(px(5.0).into());
    }
    let outline = last_outline(&c.commit().unwrap()).unwrap();
    assert_eq!(
        (outline.width, outline.style),
        (px(5.0), BorderStyle::Solid)
    );
}

#[component]
fn ClosureOutline() -> impl IntoElement {
    let scale = signal(1.0_f32);
    SCALE.with(|s| s.set(Some(scale)));
    view()
        .size_10()
        .outline_dashed()
        .outline(move || px(2.0 * scale.get()))
}

#[test]
fn an_outline_bound_to_a_closure_follows_it_and_keeps_explicit_style() {
    let mut c = core();
    c.mount_root(&Root::of::<ClosureOutline>());
    let outline = last_outline(&c.commit().unwrap()).unwrap();
    assert_eq!(
        (outline.width, outline.style),
        (px(2.0), BorderStyle::Dashed)
    );
    let scale = SCALE.with(Cell::get).unwrap();
    {
        let _entered = c.components.runtime.enter();
        scale.set(2.5);
    }
    let outline = last_outline(&c.commit().unwrap()).unwrap();
    assert_eq!(
        (outline.width, outline.style),
        (px(5.0), BorderStyle::Dashed)
    );
}

#[component]
fn FixedOutline() -> impl IntoElement {
    view().size_10().outline(px(2.0))
}

#[test]
fn a_fixed_outline_is_set_once_as_before() {
    let mut c = core();
    c.mount_root(&Root::of::<FixedOutline>());
    let outline = last_outline(&c.commit().unwrap()).unwrap();
    assert_eq!(
        (outline.width, outline.style),
        (px(2.0), BorderStyle::Solid)
    );
}

//! `Styled::outline` takes a binding, as `Styled::ring` does: an outline
//! whose width reads a theme token or a signal is drawn again at the new
//! width when it changes, and stays solid.

use std::sync::Arc;

use crate::{
    BorderStyle, Core, MountBatch, MountItem,
    core::tests::FakeEngine,
    effects::Outline,
    element::{ResolvedTokens, Root, Token, TokenKey},
    prelude::*,
};

const FOCUS_RING: TokenKey<Points> = TokenKey::new("theme.styles.focusRing.width");

fn tokens_with(width: f32) -> Arc<ResolvedTokens> {
    let mut t = ResolvedTokens::new();
    t.insert(FOCUS_RING.name(), Token::Number(width));
    Arc::new(t)
}

fn themed() -> Core<FakeEngine> {
    let mut c = crate::core::tests::core();
    c.set_tokens(tokens_with(2.0));
    c.commit();
    c
}

/// The last outline a batch sets.
fn last_outline(batch: &MountBatch) -> Option<Outline> {
    batch.items.iter().rev().find_map(|i| match i {
        MountItem::ViewStyle { style, .. } if style.outline != Outline::NONE => Some(style.outline),
        _ => None,
    })
}

#[component]
fn TokenOutline() -> impl IntoElement {
    view()
        .size_10()
        .outline(move || FOCUS_RING.get().unwrap_or(px(1.0)))
}

#[test]
fn an_outline_bound_to_a_token_takes_its_width() {
    let mut c = themed();
    c.mount_root(&Root::of::<TokenOutline>());
    let outline = last_outline(&c.commit().unwrap()).unwrap();
    assert_eq!(outline.width, px(2.0));
    assert_eq!(outline.style, BorderStyle::Solid);
}

#[test]
fn updating_resolved_tokens_redraws_the_outline_at_its_new_width() {
    let mut c = themed();
    c.mount_root(&Root::of::<TokenOutline>());
    c.commit();
    assert!(c.set_tokens(tokens_with(3.0)));
    let outline = last_outline(&c.commit().unwrap()).unwrap();
    assert_eq!(outline.width, px(3.0));
    assert_eq!(outline.style, BorderStyle::Solid);
}

crate::pooled_thread_local! {
    static WIDTH: std::cell::Cell<Option<Signal<AbsoluteLength>>> = const { std::cell::Cell::new(None) };
}

#[component]
fn SignalOutline() -> impl IntoElement {
    let width = signal(AbsoluteLength::from(px(1.0)));
    WIDTH.with(|w| w.set(Some(width)));
    view().size_10().outline(width)
}

#[test]
fn an_outline_bound_to_a_signal_follows_it() {
    let mut c = themed();
    c.mount_root(&Root::of::<SignalOutline>());
    assert_eq!(last_outline(&c.commit().unwrap()).unwrap().width, px(1.0));
    let width = WIDTH.with(|w| w.get()).unwrap();
    {
        let _entered = c.test_runtime().enter();
        width.set(px(5.0).into());
    }
    assert_eq!(last_outline(&c.commit().unwrap()).unwrap().width, px(5.0));
}

#[component]
fn FixedOutline() -> impl IntoElement {
    view().size_10().outline(px(2.0))
}

#[test]
fn a_fixed_outline_is_set_once_as_before() {
    let mut c = themed();
    c.mount_root(&Root::of::<FixedOutline>());
    let outline = last_outline(&c.commit().unwrap()).unwrap();
    assert_eq!(
        (outline.width, outline.style),
        (px(2.0), BorderStyle::Solid)
    );
}

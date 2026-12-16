use std::sync::{Arc, Mutex};

use super::*;
use crate::{
    color::rgb,
    element::{
        Registry, ResolvedTokens, ScopeModifiers, ScopeTokenResolver, ThemeScope, Token,
        set_scope_token_resolver,
    },
};

type ResolverCall = (Option<String>, Vec<(String, String)>);

struct TwoAxisResolver {
    calls: Mutex<Vec<ResolverCall>>,
}

impl TwoAxisResolver {
    fn new() -> Self {
        Self {
            calls: Mutex::new(Vec::new()),
        }
    }
}

impl ScopeTokenResolver for TwoAxisResolver {
    fn resolve_scope(
        &self,
        base: &Arc<ResolvedTokens>,
        modifiers: &[(String, String)],
    ) -> Arc<ResolvedTokens> {
        let base_accent = base
            .color("brand.accent")
            .map(|c| format!("{:#08x}", crate::Color::from(c).to_srgb_u32() >> 8));
        self.calls
            .lock()
            .unwrap()
            .push((base_accent, modifiers.to_vec()));
        let mut next = (**base).clone();
        for (k, v) in modifiers {
            if k == "accent" && v == "wrappedViolet" {
                next.insert("brand.accent", Token::Color(rgb(0x8b5cf6).into()));
            } else if k == "density" && v == "desktop" {
                next.insert("spacing.unit", Token::Number(8.0));
            }
        }
        Arc::new(next)
    }
}

fn setup_core_with_resolver() -> (Core<FakeEngine>, Arc<TwoAxisResolver>) {
    let resolver = Arc::new(TwoAxisResolver::new());
    let trait_obj: Arc<dyn ScopeTokenResolver> = resolver.clone();
    set_scope_token_resolver(Some(trait_obj));

    let mut base = ResolvedTokens::new();
    base.insert("brand.accent", Token::Color(rgb(0x1db954).into()));
    base.insert("spacing.unit", Token::Number(4.0));

    let mut c = core();
    let mut reg = Registry::new();
    reg.register::<ThemeScope>();
    c.set_components(reg);
    c.set_tokens(Arc::new(base));
    (c, resolver)
}

fn leaf_bg(c: &Core<FakeEngine>, id: NodeId) -> Option<u32> {
    let key = c.key(id).ok()?;
    Some(
        c.nodes[key as usize]
            .view_style
            .background_color
            .to_srgb_u32()
            >> 8,
    )
}

#[test]
fn nested_theme_scope_with_outer_inserted_first_and_intermediate_view() {
    let (mut c, resolver) = setup_core_with_resolver();

    let outer: NodeId = 10;
    let mid: NodeId = 15;
    let inner: NodeId = 20;
    let leaf: NodeId = 30;

    let outer_mods = ScopeModifiers::new([("accent", "wrappedViolet")]);
    let inner_mods = ScopeModifiers::new([("density", "desktop")]);

    // Exact JS mount order: outer created & inserted into root, then mid View inserted into outer,
    // then inner ThemeScope created & inserted into mid, then leaf inserted into inner.
    apply(
        &mut c,
        vec![
            Op::Create {
                id: outer,
                tag: Tag::View,
            },
            Op::SetProp {
                id: outer,
                prop: Prop::Component(crate::element::component::name_of::<ThemeScope>().into()),
            },
            Op::SetProp {
                id: outer,
                prop: Prop::RustProp(
                    "modifiers",
                    Some(crate::element::AnyValue::new(Some(outer_mods))),
                ),
            },
            Op::Insert {
                parent: ROOT_ID,
                child: outer,
                before: None,
            },
            Op::Create {
                id: mid,
                tag: Tag::View,
            },
            Op::Insert {
                parent: outer,
                child: mid,
                before: None,
            },
            Op::Create {
                id: inner,
                tag: Tag::View,
            },
            Op::SetProp {
                id: inner,
                prop: Prop::Component(crate::element::component::name_of::<ThemeScope>().into()),
            },
            Op::SetProp {
                id: inner,
                prop: Prop::RustProp(
                    "modifiers",
                    Some(crate::element::AnyValue::new(Some(inner_mods))),
                ),
            },
            Op::Insert {
                parent: mid,
                child: inner,
                before: None,
            },
            Op::Create {
                id: leaf,
                tag: Tag::View,
            },
            Op::SetProp {
                id: leaf,
                prop: Prop::Class("bg-(--brand.accent)".into()),
            },
            Op::Insert {
                parent: inner,
                child: leaf,
                before: None,
            },
        ],
    );
    let _ = c.commit();
    let calls = resolver.calls.lock().unwrap().clone();
    set_scope_token_resolver(None);
    assert_eq!(leaf_bg(&c, leaf), Some(0x8b5cf6), "calls={calls:?}");
}

#[test]
fn nested_theme_scope_with_tied_owner_on_both_outer_and_inner() {
    let (mut c, resolver) = setup_core_with_resolver();

    let outer: NodeId = 10;
    let inner: NodeId = 20;
    let leaf: NodeId = 30;

    let _tied = {
        let _entered = c.components.runtime.enter();
        let (owner, ()) =
            crate::element::Owner::detached().run(|| crate::element::create_root(|| ()));
        crate::element::reactive::set_component_owner(outer, owner);
        crate::element::reactive::set_component_owner(inner, owner);
        owner
    };

    let outer_mods = ScopeModifiers::new([("accent", "wrappedViolet")]);
    let inner_mods = ScopeModifiers::new([("density", "desktop")]);

    apply(
        &mut c,
        vec![
            Op::Create {
                id: outer,
                tag: Tag::View,
            },
            Op::SetProp {
                id: outer,
                prop: Prop::Component(crate::element::component::name_of::<ThemeScope>().into()),
            },
            Op::SetProp {
                id: outer,
                prop: Prop::RustProp(
                    "modifiers",
                    Some(crate::element::AnyValue::new(Some(outer_mods))),
                ),
            },
            Op::Create {
                id: inner,
                tag: Tag::View,
            },
            Op::SetProp {
                id: inner,
                prop: Prop::Component(crate::element::component::name_of::<ThemeScope>().into()),
            },
            Op::SetProp {
                id: inner,
                prop: Prop::RustProp(
                    "modifiers",
                    Some(crate::element::AnyValue::new(Some(inner_mods))),
                ),
            },
            Op::Create {
                id: leaf,
                tag: Tag::View,
            },
            Op::SetProp {
                id: leaf,
                prop: Prop::Class("bg-(--brand.accent)".into()),
            },
            Op::Insert {
                parent: inner,
                child: leaf,
                before: None,
            },
            Op::Insert {
                parent: outer,
                child: inner,
                before: None,
            },
            Op::Insert {
                parent: ROOT_ID,
                child: outer,
                before: None,
            },
        ],
    );
    let _ = c.commit();
    let calls = resolver.calls.lock().unwrap().clone();
    set_scope_token_resolver(None);
    assert_eq!(leaf_bg(&c, leaf), Some(0x8b5cf6), "calls={calls:?}");
}

#[test]
fn nested_theme_scope_where_inner_inserted_before_outer_becomes_component() {
    let (mut c, resolver) = setup_core_with_resolver();

    let outer: NodeId = 10;
    let inner: NodeId = 20;
    let leaf: NodeId = 30;

    let outer_mods = ScopeModifiers::new([("accent", "wrappedViolet")]);
    let inner_mods = ScopeModifiers::new([("density", "desktop")]);

    // What if both outer and inner are ALREADY in the DOM tree when render_dirty runs
    // (e.g., outer had children inserted before Prop::Component)?
    apply(
        &mut c,
        vec![
            Op::Create {
                id: outer,
                tag: Tag::View,
            },
            Op::Create {
                id: inner,
                tag: Tag::View,
            },
            Op::Create {
                id: leaf,
                tag: Tag::View,
            },
            Op::SetProp {
                id: leaf,
                prop: Prop::Class("bg-(--brand.accent)".into()),
            },
            Op::Insert {
                parent: inner,
                child: leaf,
                before: None,
            },
            Op::Insert {
                parent: outer,
                child: inner,
                before: None,
            },
            Op::Insert {
                parent: ROOT_ID,
                child: outer,
                before: None,
            },
            Op::SetProp {
                id: outer,
                prop: Prop::Component(crate::element::component::name_of::<ThemeScope>().into()),
            },
            Op::SetProp {
                id: outer,
                prop: Prop::RustProp(
                    "modifiers",
                    Some(crate::element::AnyValue::new(Some(outer_mods))),
                ),
            },
            Op::SetProp {
                id: inner,
                prop: Prop::Component(crate::element::component::name_of::<ThemeScope>().into()),
            },
            Op::SetProp {
                id: inner,
                prop: Prop::RustProp(
                    "modifiers",
                    Some(crate::element::AnyValue::new(Some(inner_mods))),
                ),
            },
        ],
    );
    let _ = c.commit();
    let calls = resolver.calls.lock().unwrap().clone();
    set_scope_token_resolver(None);
    assert_eq!(leaf_bg(&c, leaf), Some(0x8b5cf6), "calls={calls:?}");
}

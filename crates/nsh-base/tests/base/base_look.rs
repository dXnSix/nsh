//! `BaseLookProvider` and `nsh_base::theme()`: installing a provider on
//! `Root::look_provider` or a subtree overrides `theme()` for all `nsh/base`
//! components (including `DiffView`, `TextView`, `Editor`, and syntax
//! highlighting) and updates reactively when the provider's state changes.

use std::{sync::Arc, time::Duration};

use nsh_base::{
    BaseLook, BaseLookProvider, DiffIndicators, DiffLayout, diff_view, text_view, theme,
};
use nsh_core::{
    Color, Size,
    element::{ResolvedTokens, Root, Token, TokenKey, provide_look_provider, set_tokens},
    platform::{Idiom, Os},
    prelude::*,
};
use nsh_engine::EngineConfig;
use nsh_testing::Headless;

struct FixedBaseLook(Arc<BaseLook>);

impl BaseLookProvider for FixedBaseLook {
    fn base(&self) -> Arc<BaseLook> {
        self.0.clone()
    }
}

fn hex(c: nsh_core::Hsla) -> String {
    format!("#{:08x}", Color::from(c).to_srgb_u32())
}

#[component]
fn ShowsFields() -> impl IntoElement {
    text(move || {
        let t = theme();
        format!(
            "popover {} primary {} selection {} radius {} font {}",
            hex(t.popover),
            hex(t.primary),
            hex(t.selection()),
            t.radius.0,
            t.font_sans.as_deref().unwrap_or("system"),
        )
    })
}

#[test]
fn root_base_look_provider_overrides_theme_fields() {
    let look = BaseLook {
        popover: rgb(0x123456).into(),
        primary: rgb(0xabcdef).into(),
        selection: Some(rgb(0x00ff00).into()),
        radius: px(6.0),
        font_sans: Some(SharedString::from("Inter")),
        ..BaseLook::default()
    };

    let root = Root::of::<ShowsFields>()
        .look_provider::<dyn BaseLookProvider>(Arc::new(FixedBaseLook(Arc::new(look))));
    let config = EngineConfig {
        viewport: Size::new(px(390.0), px(844.0)),
        ui_sets: vec![nsh_base::registry()],
        ..EngineConfig::new(root)
    };
    let mut app = Headless::start(config).unwrap();
    app.first_render().unwrap();
    app.wait_for(
        "text:popover #123456ff primary #abcdefff selection #00ff00ff radius 6 font Inter",
    )
    .unwrap();
}

#[component]
fn SubtreeOverride() -> impl IntoElement {
    let sub = BaseLook {
        primary: rgb(0x224466).into(),
        ..BaseLook::default()
    };
    provide_look_provider::<dyn BaseLookProvider>(Arc::new(FixedBaseLook(Arc::new(sub))));
    text(move || format!("sub {}", hex(theme().primary)))
}

#[component]
fn TreeWithSubtree() -> impl IntoElement {
    view()
        .child(text(move || format!("outer {}", hex(theme().primary))))
        .child(subtree_override())
}

#[test]
fn subtree_look_provider_overrides_outer_provider() {
    let outer = BaseLook {
        primary: rgb(0x990000).into(),
        ..BaseLook::default()
    };
    let root = Root::of::<TreeWithSubtree>()
        .look_provider::<dyn BaseLookProvider>(Arc::new(FixedBaseLook(Arc::new(outer))));
    let config = EngineConfig {
        viewport: Size::new(px(390.0), px(844.0)),
        ui_sets: vec![nsh_base::registry()],
        ..EngineConfig::new(root)
    };
    let mut app = Headless::start(config).unwrap();
    app.first_render().unwrap();
    app.wait_for("text:outer #990000ff").unwrap();
    app.wait_for("text:sub #224466ff").unwrap();
}

#[component]
fn ComponentLooks() -> impl IntoElement {
    view()
        .child(
            view()
                .test_id("warning")
                .child(text_view().markdown("> [!WARNING]\n> w")),
        )
        .child(
            view()
                .test_id("tip")
                .child(text_view().markdown("> [!TIP]\n> t")),
        )
        .child(
            view().test_id("diff").w(px(800.0)).h(px(200.0)).child(
                diff_view()
                    .old_value("keep\nold line\nkeep")
                    .new_value("keep\nnew line\nkeep")
                    .layout(DiffLayout::Split)
                    .indicators(DiffIndicators::Classic)
                    .size_full(),
            ),
        )
        .child(
            view()
                .test_id("code")
                .child(text_view().markdown("```rust\nlet alpha = 1;\n```")),
        )
        .child(text("Ready"))
}

#[test]
fn base_look_provider_colors_text_view_diff_and_syntax() {
    let look = BaseLook {
        warning: Some(rgb(0xb45309).into()),
        success: Some(rgb(0x15803d).into()),
        diff_added: Some(rgb(0x0f766e).into()),
        syntax_keyword: Some(rgb(0x7c3aed).into()),
        ..BaseLook::default()
    };

    let root = nsh_testing::windowed_root::<ComponentLooks>()
        .look_provider::<dyn BaseLookProvider>(Arc::new(FixedBaseLook(Arc::new(look))));
    let mut config = EngineConfig {
        viewport: Size::new(px(900.0), px(700.0)),
        ui_sets: vec![nsh_base::registry()],
        ..EngineConfig::new(root)
    };
    config.environment.os = Os::Linux;
    config.environment.idiom = Idiom::Desktop;
    let mut app = Headless::start(config).expect("the engine starts");
    app.wait_for("text:Ready").unwrap();

    let expected = [
        Some(Color::from_srgb_u32(0xb453_09ff)),
        Some(Color::from_srgb_u32(0x1580_3dff)),
        Some(Color::from_srgb_u32(0x0f76_6eff)),
        Some(Color::from_srgb_u32(0x7c3a_edff)),
    ];
    let seen = app.wait_until("base look colors", Duration::from_secs(10), move |s| {
        let color = |sel: &str| s.span_style(sel).ok().map(|st| st.color);
        [
            color("id:warning >> text:!"),
            color("id:tip >> text:✓"),
            color("id:diff >> text:+"),
            color("id:code >> text:let"),
        ] == expected
    });
    assert!(seen.is_ok(), "{seen:?}");
}

/// A look made of the theme's tokens follows them.
struct TokenLook;

impl BaseLookProvider for TokenLook {
    fn base(&self) -> Arc<BaseLook> {
        const ACTION: TokenKey<Hsla> = TokenKey::new("action");
        Arc::new(BaseLook {
            primary: ACTION.get().unwrap_or_default(),
            ..BaseLook::default()
        })
    }
}

#[component]
fn ChangesAction() -> impl IntoElement {
    set_timeout(Duration::from_millis(50), || {
        let mut updated = ResolvedTokens::new();
        updated.insert("action", Token::Color(Hsla::from(rgb(0x00ff00))));
        set_tokens(Arc::new(updated));
    });
    text(move || format!("primary {}", hex(theme().primary)))
}

#[test]
fn a_look_provider_made_of_tokens_follows_them() {
    let mut initial = ResolvedTokens::new();
    initial.insert("action", Token::Color(Hsla::from(rgb(0x112233))));
    let root = Root::of::<ChangesAction>()
        .tokens(Arc::new(initial))
        .look_provider::<dyn BaseLookProvider>(Arc::new(TokenLook));
    let config = EngineConfig {
        viewport: Size::new(px(390.0), px(844.0)),
        ui_sets: vec![nsh_base::registry()],
        ..EngineConfig::new(root)
    };
    let mut app = Headless::start(config).unwrap();
    app.first_render().unwrap();
    // The updated `action` reached `theme()` through the provider.
    app.wait_for("text:primary #00ff00ff").unwrap();
}

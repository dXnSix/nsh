use super::*;

/// What the core itself draws with reads roles (`Role`): the mobile tab
/// bar's tint, the default font; and the core says whether the app has a
/// theme of its own on the tokens it sends the platform.
mod theme_roles {
    use super::*;
    use crate::{
        Prop,
        element::{Root, Tokens},
        platform::Os,
        prelude::*,
    };

    #[component]
    fn Bar() -> impl IntoElement {
        crate::mobile::TabBar::element(crate::mobile::TabBarProps {
            items: vec![crate::mobile::TabBarItem::new("Home")].into(),
            selected_index: 0.into(),
            hidden: false.into(),
            label_visibility: Default::default(),
        })
    }

    /// The `tint` the tab bar sent last in the batches committed now.
    fn tint(c: &mut Core<FakeEngine>) -> Option<serde_json::Value> {
        let mut last = None;
        while let Some(batch) = c.commit() {
            for item in batch.items {
                if let MountItem::ComponentProps { props, .. } = item {
                    for (name, value) in props {
                        if &*name == "tint" {
                            last = value;
                        }
                    }
                }
            }
        }
        last
    }

    #[test]
    fn the_tab_bar_takes_the_color_from_core_look_provider() {
        struct CustomLook;
        impl crate::element::CoreLookProvider for CustomLook {
            fn core(&self) -> crate::element::CoreLook {
                crate::element::CoreLook {
                    primary: rgb(0x123456).into(),
                    ..Default::default()
                }
            }
        }
        let mut c = core();
        c.set_environment(crate::element::Environment {
            os: Os::Ios,
            ..Default::default()
        });
        c.set_look_provider::<dyn crate::element::CoreLookProvider>(Arc::new(CustomLook));
        c.mount_root(&Root::of::<Bar>());
        assert_eq!(tint(&mut c), Some(serde_json::json!("#123456")));
    }

    #[test]
    fn text_takes_the_font_from_core_look_provider() {
        struct CustomFont;
        impl crate::element::CoreLookProvider for CustomFont {
            fn core(&self) -> crate::element::CoreLook {
                crate::element::CoreLook {
                    font_sans: Some(Arc::from("Inter")),
                    ..Default::default()
                }
            }
        }
        let mut c = core();
        c.set_look_provider::<dyn crate::element::CoreLookProvider>(Arc::new(CustomFont));
        apply(
            &mut c,
            vec![
                Op::Create {
                    id: 2,
                    tag: Tag::Text,
                },
                Op::CreateText {
                    id: 3,
                    text: "hello".into(),
                },
                Op::Insert {
                    parent: 2,
                    child: 3,
                    before: None,
                },
                Op::Insert {
                    parent: ROOT_ID,
                    child: 2,
                    before: None,
                },
            ],
        );
        c.commit();
        let mut tokens = crate::element::tokens::sample();
        tokens.set_font(crate::element::FONT_SANS, "Helvetica");
        c.set_test_tokens(tokens);
        let text = text_item(&c.commit().unwrap()).unwrap();
        assert_eq!(
            text.spans[0].style.font_family,
            Some(crate::style::FontFamily::new("Inter"))
        );
    }

    /// The tokens each `Command::Tokens` committed now sent.
    fn sent(c: &mut Core<FakeEngine>) -> Vec<Arc<Tokens>> {
        let mut sent = Vec::new();
        while let Some(batch) = c.commit() {
            sent.extend(batch.items.into_iter().filter_map(|i| match i {
                MountItem::Command {
                    id: crate::ROOT_ID,
                    command: Command::Tokens(tokens),
                } => Some(tokens),
                _ => None,
            }));
        }
        sent
    }

    #[test]
    fn the_core_says_whether_the_app_has_a_theme_of_its_own() {
        let mut c = Core::new(FakeEngine::default(), size_pt(320.0, 480.0));
        assert!(!c.tokens().is_themed());
        let mut tokens = crate::element::ResolvedTokens::new();
        tokens.set_color("primary", rgb(0x0000ff));
        apply(
            &mut c,
            vec![Op::SetProp {
                id: ROOT_ID,
                prop: Prop::UiTokens(Arc::new(tokens)),
            }],
        );
        assert!(sent(&mut c).last().is_some_and(|t| t.is_themed()));
        // Clearing back to empty tokens reports unthemed.
        c.set_tokens(Arc::new(crate::element::ResolvedTokens::new()));
        assert!(sent(&mut c).last().is_some_and(|t| !t.is_themed()));
    }

    /// No UI set reads themes: tokens of any kind are the app's theme.
    #[test]
    fn without_a_ui_set_any_tokens_are_a_theme() {
        let mut c = Core::new(FakeEngine::default(), size_pt(320.0, 480.0));
        c.set_test_tokens(crate::element::tokens::sample());
        assert!(sent(&mut c).last().is_some_and(|t| t.is_themed()));
    }
}

/// `.adaptive_shadow()`: box shadows per appearance, reactive, as `.bg`
/// is; `.shadow(layers)` stays static. A token holds one value, so a
/// shadow per appearance reads two.
mod reactive_shadow {
    use super::*;
    use crate::{
        BoxShadow,
        element::{AdaptiveShadow, Root, Token},
        prelude::*,
    };

    fn layer(y: f32, rgba: u32) -> BoxShadow {
        BoxShadow {
            offset_y: px(y),
            blur: px(2.0 * y),
            color: Color::from_srgb_u32(rgba),
            ..Default::default()
        }
    }

    #[component]
    fn Raised() -> impl IntoElement {
        view().size_10().adaptive_shadow(move || {
            let tokens = tokens();
            let layers = |name| tokens.shadow(name).map(|s| s.to_vec()).unwrap_or_default();
            AdaptiveShadow::new(layers("shadow-raised"), layers("shadow-raised-dark"))
        })
    }

    #[component]
    fn Still() -> impl IntoElement {
        view().size_10().shadow([layer(3.0, 0x0000_ffff)])
    }

    /// The shadows of the batch's views.
    fn shadows(batch: &MountBatch) -> Vec<Vec<BoxShadow>> {
        batch
            .items
            .iter()
            .filter_map(|i| match i {
                MountItem::ViewStyle { style, .. } => {
                    style.effects.as_ref().map(|e| e.box_shadows.clone())
                }
                _ => None,
            })
            .collect()
    }

    /// The sample's tokens with `shadow-raised` and `shadow-raised-dark`.
    fn themed(light: BoxShadow, dark: BoxShadow) -> Arc<crate::element::ResolvedTokens> {
        let mut t = crate::element::tokens::sample();
        t.insert("shadow-raised", Token::Shadow(Arc::from([light])));
        t.insert("shadow-raised-dark", Token::Shadow(Arc::from([dark])));
        Arc::new(t)
    }

    #[test]
    fn an_adaptive_shadow_follows_the_appearance_and_the_theme() {
        let mut c = core();
        c.set_tokens(themed(layer(1.0, 0x0000_001a), layer(2.0, 0xffff_ff33)));
        c.mount_root(&Root::of::<Raised>());
        let batch = c.commit().unwrap();
        assert_eq!(shadows(&batch), [vec![layer(1.0, 0x0000_001a)]]);
        c.set_class_environment(crate::tailwind::ClassEnvironment {
            dark: true,
            ..Default::default()
        });
        let batch = c.commit().unwrap();
        assert_eq!(shadows(&batch), [vec![layer(2.0, 0xffff_ff33)]]);
        // A new theme's shadow reaches the binding that read it.
        c.set_tokens(themed(layer(4.0, 0x0000_001a), layer(5.0, 0xffff_ff33)));
        let mut seen = Vec::new();
        while let Some(batch) = c.commit() {
            seen.extend(shadows(&batch));
        }
        assert_eq!(
            seen.last(),
            Some(&vec![layer(5.0, 0xffff_ff33)]),
            "{seen:?}"
        );
    }

    #[test]
    fn static_layers_stay_the_same_in_both() {
        let mut c = core();
        c.mount_root(&Root::of::<Still>());
        let batch = c.commit().unwrap();
        assert_eq!(shadows(&batch), [vec![layer(3.0, 0x0000_ffff)]]);
        c.set_class_environment(crate::tailwind::ClassEnvironment {
            dark: true,
            ..Default::default()
        });
        assert!(c.commit().is_none_or(|b| shadows(&b).is_empty()));
    }
}

/// A change of some tokens' values resolves again only what reads one of
/// them (`Tailwind::set_tokens`): the nodes with classes, the Rust
/// components' hosts and the elements carrying the app's classes
/// (`app_class`). The others keep the very class lists they had.
mod token_classes_by_name {
    use std::rc::Rc;

    use serde_json::json;

    use super::*;
    use crate::{
        Prop,
        element::{Props, Registry, Tokens},
        prelude::*,
        tailwind::ClassList,
    };

    fn tokens(brand: u32, accent: u32) -> Tokens {
        tokens_with(&[("brand", rgb(brand).into()), ("accent", rgb(accent).into())])
    }

    fn themed_core() -> Core<FakeEngine> {
        let mut c = core();
        c.set_test_tokens(tokens(0x111111, 0x222222));
        c
    }

    /// The class list view `id` is styled with.
    fn classes(c: &Core<FakeEngine>, id: NodeId) -> Rc<ClassList> {
        let key = c.key(id).unwrap();
        c.nodes[key as usize].classes.clone().expect("classes")
    }

    #[test]
    fn a_token_resolves_again_only_the_nodes_reading_it() {
        let mut c = themed_core();
        view_with_classes(&mut c, 2, "w-10 h-10 bg-brand");
        view_with_classes(&mut c, 4, "w-10 h-10 bg-accent");
        view_with_classes(&mut c, 6, "w-10 h-10");
        c.commit().unwrap();
        let before = [2, 4, 6].map(|id| classes(&c, id));
        let mut updated = tokens(0x111111, 0x222222);
        updated.set_color("brand", rgb(0x0000ff));
        c.set_test_tokens(updated);
        let batch = c.commit().unwrap();
        assert_eq!(
            view_style_of(&batch, 2).unwrap().background_color,
            Color::from(rgb(0x0000ff))
        );
        assert!(view_style_of(&batch, 4).is_none() && view_style_of(&batch, 6).is_none());
        let after = [2, 4, 6].map(|id| classes(&c, id));
        assert!(!Rc::ptr_eq(&before[0], &after[0]));
        assert!(Rc::ptr_eq(&before[1], &after[1]));
        assert!(Rc::ptr_eq(&before[2], &after[2]));
    }

    #[test]
    fn every_changed_token_reaches_its_readers() {
        let mut c = themed_core();
        view_with_classes(&mut c, 2, "w-10 h-10 bg-brand");
        view_with_classes(&mut c, 4, "w-10 h-10 border-2 border-accent/50");
        c.commit().unwrap();
        c.set_test_tokens(tokens(0x00ff00, 0xff0000));
        let batch = c.commit().unwrap();
        assert_eq!(
            view_style_of(&batch, 2).unwrap().background_color,
            Color::from(rgb(0x00ff00))
        );
        assert!(view_style_of(&batch, 4).is_some());
    }

    #[test]
    fn a_new_name_resolves_the_classes_that_were_unknown() {
        let mut c = themed_core();
        view_with_classes(&mut c, 2, "w-10 h-10 bg-extra");
        view_with_classes(&mut c, 4, "w-10 h-10 bg-accent");
        c.commit().unwrap();
        let accent = classes(&c, 4);
        let mut with_extra = tokens(0x111111, 0x222222);
        with_extra.set_color("extra", rgb(0x0000ff));
        c.set_test_tokens(with_extra);
        let batch = c.commit().unwrap();
        assert_eq!(
            view_style_of(&batch, 2).unwrap().background_color,
            Color::from(rgb(0x0000ff))
        );
        // Every class was resolved again: the names changed.
        assert!(!Rc::ptr_eq(&accent, &classes(&c, 4)));
    }

    /// A view styling a part with the app's classes.
    #[derive(Clone, PartialEq, Props)]
    struct CardProps {
        #[prop(default)]
        heading_class: crate::element::Prop<Option<SharedString>>,
    }

    #[component]
    fn Card(props: CardProps) -> impl IntoElement {
        view().child(view().border_2().app_class(props.heading_class))
    }

    /// A `Card` hosted by view 2, with the app's classes `host` on the
    /// host and `heading` on its heading.
    fn core_with_card(host: &str, heading: &str) -> Core<FakeEngine> {
        let mut c = themed_core();
        let mut registry = Registry::new();
        registry.register::<Card>();
        c.set_components(registry);
        // The registry has no tokens of its own: the app's stay.
        c.set_test_tokens(tokens(0x111111, 0x222222));
        apply(
            &mut c,
            vec![
                Op::Create {
                    id: 2,
                    tag: Tag::View,
                },
                Op::SetProp {
                    id: 2,
                    prop: Prop::Component(std::any::type_name::<Card>().into()),
                },
                Op::SetProp {
                    id: 2,
                    prop: rust_prop::<CardProps>("headingClass", Some(json!(heading))),
                },
                class_op(2, host),
                Op::Insert {
                    parent: ROOT_ID,
                    child: 2,
                    before: None,
                },
            ],
        );
        c
    }

    /// The heading's view: the host's only child.
    fn heading(c: &Core<FakeEngine>) -> NodeId {
        let key = c.key(2).unwrap();
        let child = c.nodes[key as usize].children[0];
        c.nodes[child as usize].id
    }

    #[test]
    fn the_apps_classes_on_an_element_follow_the_tokens_they_read() {
        let mut c = core_with_card("p-2", "bg-brand");
        c.commit().unwrap();
        let id = heading(&c);
        let before = classes(&c, id);
        // Another token: the element keeps its list.
        let mut t = tokens(0x111111, 0x222222);
        t.set_color("accent", rgb(0x00ff00));
        c.set_test_tokens(t.clone());
        if let Some(batch) = c.commit() {
            assert!(view_style_of(&batch, id).is_none());
        }
        assert!(Rc::ptr_eq(&before, &classes(&c, id)));
        // Its own: resolved again, with its own border still there.
        t.set_color("brand", rgb(0x0000ff));
        c.set_test_tokens(t);
        let batch = c.commit().unwrap();
        let style = view_style_of(&batch, id).unwrap();
        assert_eq!(style.background_color, Color::from(rgb(0x0000ff)));
        assert_eq!(style.borders.widths.to_array().map(|w| w.0), [2.0; 4]);
    }

    #[test]
    fn the_apps_classes_on_a_host_follow_the_tokens_they_read() {
        let mut c = core_with_card("bg-accent", "p-2");
        c.commit().unwrap();
        let user = |c: &Core<FakeEngine>| c.components.instances[&2].user.clone().expect("classes");
        let before = user(&c);
        let mut t = tokens(0x111111, 0x222222);
        t.set_color("brand", rgb(0x0000ff));
        c.set_test_tokens(t.clone());
        if let Some(batch) = c.commit() {
            assert!(view_style_of(&batch, 2).is_none());
        }
        assert!(Rc::ptr_eq(&before, &user(&c)));
        t.set_color("accent", rgb(0x00ff00));
        c.set_test_tokens(t);
        let batch = c.commit().unwrap();
        assert_eq!(
            view_style_of(&batch, 2).unwrap().background_color,
            Color::from(rgb(0x00ff00))
        );
        assert!(!Rc::ptr_eq(&before, &user(&c)));
    }
}

/// A view with an appearance of its own (`Prop::Appearance` on a view that
/// is not the root: a `ThemeScope`'s): it and the views in it are shown
/// light or dark whatever the surface shows.
mod scope_appearance {
    use super::*;
    use crate::{platform::Appearance, tailwind::ClassEnvironment};

    const WHITE: Color = Color::from_srgb_u32(0xffff_ffff);
    const BLACK: Color = Color::from_srgb_u32(0x0000_00ff);

    fn child(c: &mut Core<FakeEngine>, parent: NodeId, id: NodeId, classes: &str) {
        apply(
            c,
            vec![
                Op::Create { id, tag: Tag::View },
                class_op(id, classes),
                Op::Insert {
                    parent,
                    child: id,
                    before: None,
                },
            ],
        );
    }

    fn appearance(c: &mut Core<FakeEngine>, id: NodeId, appearance: Appearance) {
        apply(
            c,
            vec![Op::SetProp {
                id,
                prop: Prop::Appearance(appearance),
            }],
        );
    }

    fn background(batch: &MountBatch, id: NodeId) -> Option<Color> {
        view_style_of(batch, id).map(|s| s.background_color)
    }

    fn system_dark(c: &mut Core<FakeEngine>, dark: bool) {
        c.set_class_environment(ClassEnvironment {
            dark,
            ..Default::default()
        });
    }

    /// A scope (2) with a view in it (3), and a view beside it (4).
    fn scoped() -> Core<FakeEngine> {
        let mut c = core();
        child(&mut c, ROOT_ID, 2, "bg-white dark:bg-black");
        child(&mut c, 2, 3, "bg-white dark:bg-black");
        child(&mut c, ROOT_ID, 4, "bg-white dark:bg-black");
        c.commit().unwrap();
        c
    }

    #[test]
    fn a_views_appearance_is_its_own_and_its_subtrees() {
        let mut c = scoped();
        appearance(&mut c, 2, Appearance::Dark);
        let batch = c.commit().unwrap();
        assert_eq!(background(&batch, 2), Some(BLACK));
        assert_eq!(background(&batch, 3), Some(BLACK));
        // The view beside it is the surface's, and is not styled again.
        assert_eq!(background(&batch, 4), None);
        // The surface is not told another appearance: the view is.
        assert!(
            !batch
                .items
                .iter()
                .any(|i| matches!(i, MountItem::Appearance { .. }))
        );
        assert!(batch.items.iter().any(|i| matches!(
            i,
            MountItem::ViewProps { id: 2, props } if props.appearance == Appearance::Dark
        )));
        // Without one of its own again, it is shown as the surface.
        appearance(&mut c, 2, Appearance::System);
        let batch = c.commit().unwrap();
        assert_eq!(background(&batch, 2), Some(WHITE));
        assert_eq!(background(&batch, 3), Some(WHITE));
        assert!(batch.items.iter().any(|i| matches!(
            i,
            MountItem::ViewProps { id: 2, props } if props.appearance == Appearance::System
        )));
    }

    #[test]
    fn the_surfaces_appearance_leaves_a_scope_as_it_is() {
        let mut c = scoped();
        appearance(&mut c, 2, Appearance::Light);
        // Light in a light surface: nothing to show again.
        assert!(c.commit().is_none_or(|b| background(&b, 2).is_none()));
        system_dark(&mut c, true);
        let batch = c.commit().unwrap();
        assert_eq!(background(&batch, 4), Some(BLACK));
        assert_eq!(background(&batch, 2), None);
        assert_eq!(background(&batch, 3), None);
        // The app's own appearance does not reach into it either.
        appearance(&mut c, ROOT_ID, Appearance::Light);
        appearance(&mut c, ROOT_ID, Appearance::Dark);
        assert!(c.commit().is_none_or(|b| background(&b, 3).is_none()));
    }

    #[test]
    fn the_nearest_appearance_wins() {
        let mut c = scoped();
        child(&mut c, 3, 5, "bg-white dark:bg-black");
        c.commit().unwrap();
        appearance(&mut c, 3, Appearance::Light);
        appearance(&mut c, 2, Appearance::Dark);
        let batch = c.commit().unwrap();
        assert_eq!(background(&batch, 2), Some(BLACK));
        // Light before and after: shown as it was.
        assert_eq!(background(&batch, 3), None);
        assert_eq!(background(&batch, 5), None);
        // The inner one gone: the outer one's.
        appearance(&mut c, 3, Appearance::System);
        let batch = c.commit().unwrap();
        assert_eq!(background(&batch, 3), Some(BLACK));
        assert_eq!(background(&batch, 5), Some(BLACK));
    }

    #[test]
    fn a_view_moved_into_a_scope_takes_its_appearance() {
        let mut c = scoped();
        appearance(&mut c, 2, Appearance::Dark);
        c.commit().unwrap();
        // A new view made in it.
        child(&mut c, 3, 5, "bg-white dark:bg-black");
        assert_eq!(background(&c.commit().unwrap(), 5), Some(BLACK));
        // The view beside the scope moves in, then out again.
        apply(
            &mut c,
            vec![
                Op::Remove {
                    parent: ROOT_ID,
                    child: 4,
                },
                Op::Insert {
                    parent: 2,
                    child: 4,
                    before: None,
                },
            ],
        );
        assert_eq!(background(&c.commit().unwrap(), 4), Some(BLACK));
        apply(
            &mut c,
            vec![
                Op::Remove {
                    parent: 2,
                    child: 4,
                },
                Op::Insert {
                    parent: ROOT_ID,
                    child: 4,
                    before: None,
                },
            ],
        );
        assert_eq!(background(&c.commit().unwrap(), 4), Some(WHITE));
    }

    /// The appearance picks a token class's `dark:` variant; it never
    /// changes a token's value (a theme's dark values are its light/dark
    /// modifier's).
    #[test]
    fn token_classes_take_the_scopes_appearance() {
        let mut c = core();
        child(&mut c, ROOT_ID, 2, "bg-background");
        child(
            &mut c,
            2,
            3,
            "bg-primary dark:bg-foreground border border-border",
        );
        c.commit().unwrap();
        appearance(&mut c, 2, Appearance::Dark);
        let batch = c.commit().unwrap();
        // `background` reads the same value in either appearance.
        assert_eq!(background(&batch, 2), None);
        let inner = view_style_of(&batch, 3).unwrap();
        assert_eq!(inner.background_color, Color::from(token("foreground")));
        assert_eq!(inner.borders.colors[0], Color::from(token("border")));
    }

    #[test]
    fn a_view_whose_classes_ignore_the_appearance_is_left_alone() {
        let mut c = core();
        child(&mut c, ROOT_ID, 2, "p-2");
        child(&mut c, 2, 3, "bg-white");
        c.commit().unwrap();
        appearance(&mut c, 2, Appearance::Dark);
        let batch = c.commit().unwrap();
        assert_eq!(view_style_of(&batch, 2), None);
        assert_eq!(view_style_of(&batch, 3), None);
    }
}

/// [`crate::element::ThemeScope`]: what reads the appearance in Rust reads
/// the scope's, and a component's theme colors take its side.
mod theme_scope {
    use super::*;
    use crate::{
        element::{Environment, Root},
        platform::ColorScheme,
        prelude::*,
    };

    thread_local! {
        static SCHEME: Cell<Option<Signal<Option<ColorScheme>>>> = const { Cell::new(None) };
    }

    /// A text saying the appearance it reads, on a theme color.
    #[component]
    fn Reader() -> impl IntoElement {
        view()
            .bg(AdaptiveColor::rgb(0xffffff, 0x000000))
            .child(text(|| if dark() { "dark" } else { "light" }))
    }

    /// A reader beside a scope with a reader, and a scope in the scope.
    #[component]
    fn App() -> impl IntoElement {
        let scheme = signal(Some(ColorScheme::Dark));
        SCHEME.with(|saved| saved.set(Some(scheme)));
        view().child(reader()).child(
            theme_scope()
                .appearance(scheme)
                .child(reader())
                .child(theme_scope().child(reader())),
        )
    }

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

    fn backgrounds(batch: &MountBatch) -> Vec<Color> {
        batch
            .items
            .iter()
            .filter_map(|i| match i {
                MountItem::ViewStyle { style, .. }
                    if style.background_color != Color::from_srgb_u32(0) =>
                {
                    Some(style.background_color)
                }
                _ => None,
            })
            .collect()
    }

    fn scheme(c: &mut Core<FakeEngine>, scheme: Option<ColorScheme>) {
        let _entered = c.components.runtime.enter();
        SCHEME.with(Cell::get).unwrap().set(scheme);
    }

    const WHITE: Color = Color::from_srgb_u32(0xffff_ffff);
    const BLACK: Color = Color::from_srgb_u32(0x0000_00ff);

    #[test]
    fn what_a_scope_holds_reads_and_draws_its_appearance() {
        let mut c = core();
        c.mount_root(&Root::of::<App>());
        let batch = c.commit().unwrap();
        // Outside, in the scope, and in the scope without an appearance
        // of its own inside it.
        assert_eq!(texts(&batch), ["light", "dark", "dark"]);
        assert_eq!(backgrounds(&batch), [WHITE, BLACK, BLACK]);
    }

    #[test]
    fn a_scopes_appearance_changes_under_what_it_holds() {
        let mut c = core();
        c.mount_root(&Root::of::<App>());
        c.commit().unwrap();
        scheme(&mut c, Some(ColorScheme::Light));
        let batch = c.commit().unwrap();
        assert_eq!(texts(&batch), ["light", "light"]);
        assert_eq!(backgrounds(&batch), [WHITE, WHITE]);
        // The surface turns dark: only the reader outside follows.
        c.set_environment(Environment {
            dark: true,
            ..Default::default()
        });
        c.set_class_environment(crate::tailwind::ClassEnvironment {
            dark: true,
            ..Default::default()
        });
        let batch = c.commit().unwrap();
        assert_eq!(texts(&batch), ["dark"]);
        assert_eq!(backgrounds(&batch), [BLACK]);
        // Without an appearance of its own, the scope is the surface's.
        scheme(&mut c, None);
        let batch = c.commit().unwrap();
        assert_eq!(texts(&batch), ["dark", "dark"]);
        assert_eq!(backgrounds(&batch), [BLACK, BLACK]);
    }
}

/// A view with design tokens of its own (`Prop::ScopeTokens`, a
/// `ThemeScope`'s): the classes of theme tokens in it resolve with its
/// values, and only those that read a token it changes.
mod scope_tokens {
    use std::sync::Arc;

    use super::*;
    use crate::element::{AdaptiveColor, Tokens};

    const VIOLET: Color = Color::from_srgb_u32(0x7c3a_edff);
    const PINK: Color = Color::from_srgb_u32(0xdb27_77ff);
    /// The sample theme's `primary`, light.
    const PRIMARY: Color = Color::from_srgb_u32(0x1717_17ff);

    fn child(c: &mut Core<FakeEngine>, parent: NodeId, id: NodeId, classes: &str) {
        apply(
            c,
            vec![
                Op::Create { id, tag: Tag::View },
                class_op(id, classes),
                Op::Insert {
                    parent,
                    child: id,
                    before: None,
                },
            ],
        );
    }

    /// The surface's tokens with `primary` a color of the scope's own.
    fn with_primary(c: &Core<FakeEngine>, color: Color) -> Option<Arc<Tokens>> {
        let mut tokens = (**c.tokens()).clone();
        let rgb = color.to_srgb_u32() >> 8;
        tokens.set_color("primary", AdaptiveColor::rgb(rgb, rgb));
        Some(Arc::new(tokens))
    }

    fn scope(c: &mut Core<FakeEngine>, id: NodeId, tokens: Option<Arc<Tokens>>) {
        apply(
            c,
            vec![Op::SetProp {
                id,
                prop: Prop::ScopeTokens(tokens),
            }],
        );
    }

    fn background(batch: &MountBatch, id: NodeId) -> Option<Color> {
        view_style_of(batch, id).map(|s| s.background_color)
    }

    /// A scope (2) with a view reading `primary` (3) and one reading
    /// `border` (4) in it, and a view reading `primary` beside it (5).
    fn scoped() -> Core<FakeEngine> {
        let mut c = core();
        child(&mut c, ROOT_ID, 2, "bg-primary");
        child(&mut c, 2, 3, "bg-primary");
        child(&mut c, 2, 4, "bg-border");
        child(&mut c, ROOT_ID, 5, "bg-primary");
        c.commit().unwrap();
        c
    }

    #[test]
    fn classes_in_a_scope_resolve_with_its_tokens() {
        let mut c = scoped();
        let violet = with_primary(&c, VIOLET);
        scope(&mut c, 2, violet);
        let batch = c.commit().unwrap();
        // The scope itself and the view in it; not the view beside it, and
        // not the one reading a token the scope leaves as it is.
        assert_eq!(background(&batch, 2), Some(VIOLET));
        assert_eq!(background(&batch, 3), Some(VIOLET));
        assert_eq!(background(&batch, 4), None);
        assert_eq!(background(&batch, 5), None);
        // A list that reads nothing the scope changes is the surface's own.
        let (shared, _) = c.tailwind.get("bg-border");
        let key = c.key(4).unwrap() as usize;
        assert!(Rc::ptr_eq(c.nodes[key].classes.as_ref().unwrap(), &shared));
        // Without tokens of its own again: the surface's.
        scope(&mut c, 2, None);
        let batch = c.commit().unwrap();
        assert_eq!(background(&batch, 2), Some(PRIMARY));
        assert_eq!(background(&batch, 3), Some(PRIMARY));
        assert_eq!(background(&batch, 5), None);
    }

    #[test]
    fn a_scopes_new_values_restyle_only_what_reads_them() {
        let mut c = scoped();
        let violet = with_primary(&c, VIOLET);
        scope(&mut c, 2, violet);
        c.commit().unwrap();
        let pink = with_primary(&c, PINK);
        scope(&mut c, 2, pink.clone());
        let batch = c.commit().unwrap();
        assert_eq!(background(&batch, 3), Some(PINK));
        assert_eq!(background(&batch, 4), None);
        assert_eq!(background(&batch, 5), None);
        // The same values again: nothing to show.
        scope(&mut c, 2, pink);
        assert!(c.commit().is_none_or(|b| background(&b, 3).is_none()));
    }

    #[test]
    fn the_nearest_scope_wins_and_a_moved_view_takes_the_scope_it_is_in() {
        let mut c = scoped();
        let violet = with_primary(&c, VIOLET);
        let pink = with_primary(&c, PINK);
        scope(&mut c, 2, violet);
        scope(&mut c, 3, pink);
        let batch = c.commit().unwrap();
        assert_eq!(background(&batch, 2), Some(VIOLET));
        assert_eq!(background(&batch, 3), Some(PINK));
        // A view made in the inner scope, and the one beside the scopes
        // moved into the outer one, then out again.
        child(&mut c, 3, 6, "bg-primary");
        assert_eq!(background(&c.commit().unwrap(), 6), Some(PINK));
        let moved = |c: &mut Core<FakeEngine>, from, to| {
            apply(
                c,
                vec![
                    Op::Remove {
                        parent: from,
                        child: 5,
                    },
                    Op::Insert {
                        parent: to,
                        child: 5,
                        before: None,
                    },
                ],
            );
            background(&c.commit().unwrap(), 5)
        };
        assert_eq!(moved(&mut c, ROOT_ID, 2), Some(VIOLET));
        assert_eq!(moved(&mut c, 2, ROOT_ID), Some(PRIMARY));
    }

    #[test]
    fn the_surfaces_tokens_reach_what_a_scope_leaves_alone() {
        let mut c = scoped();
        let violet = with_primary(&c, VIOLET);
        scope(&mut c, 2, violet);
        c.commit().unwrap();
        // The app's theme changes `border` and `primary`. The scope's
        // component gives its tokens again, its own `primary` over the new
        // ones: the view reading `border` in it follows the app, the one
        // reading `primary` keeps the scope's.
        let mut theme = (**c.tokens()).clone();
        theme.set_color("border", AdaptiveColor::rgb(0x00ff00, 0x00ff00));
        theme.set_color("primary", AdaptiveColor::rgb(0x0000ff, 0x0000ff));
        c.set_test_tokens(theme);
        let violet = with_primary(&c, VIOLET);
        scope(&mut c, 2, violet);
        let batch = c.commit().unwrap();
        assert_eq!(
            background(&batch, 5),
            Some(Color::from_srgb_u32(0x0000_ffff))
        );
        assert_eq!(
            background(&batch, 4),
            Some(Color::from_srgb_u32(0x00ff_00ff))
        );
        assert!(background(&batch, 3).is_none_or(|color| color == VIOLET));
        // `border` is the surface's again in the scope: its list is shared.
        let (shared, _) = c.tailwind.get("bg-border");
        let key = c.key(4).unwrap() as usize;
        assert!(Rc::ptr_eq(c.nodes[key].classes.as_ref().unwrap(), &shared));
    }

    #[test]
    fn a_scope_resolves_variants_and_the_appearance_with_its_values() {
        let mut c = core();
        child(&mut c, ROOT_ID, 2, "p-2");
        child(
            &mut c,
            2,
            3,
            "bg-white hover:bg-primary/50 border border-primary dark:border-accent",
        );
        c.commit().unwrap();
        let mut tokens = (**c.tokens()).clone();
        tokens.set_color("primary", crate::color::rgb(0x7c3aed));
        tokens.set_color("accent", crate::color::rgb(0xdb2777));
        scope(&mut c, 2, Some(Arc::new(tokens)));
        let batch = c.commit().unwrap();
        assert_eq!(view_style_of(&batch, 3).unwrap().borders.colors[0], VIOLET);
        // Dark in the scope: its `dark:` variant, with the scope's value.
        apply(
            &mut c,
            vec![Op::SetProp {
                id: 2,
                prop: Prop::Appearance(crate::platform::Appearance::Dark),
            }],
        );
        let batch = c.commit().unwrap();
        assert_eq!(view_style_of(&batch, 3).unwrap().borders.colors[0], PINK);
    }
}

/// [`crate::element::ThemeScope`] with a theme: what reads the tokens in
/// Rust reads the scope's, and the app's classes on its elements resolve
/// with them.
mod theme_scope_tokens {
    use super::*;
    use crate::{
        element::{ResolvedTokens, Root, ScopeModifiers, ScopeTokenResolver, Tokens},
        prelude::*,
    };

    thread_local! {
        static MODS: Cell<Option<Signal<Option<ScopeModifiers>>>> = const { Cell::new(None) };
    }

    struct TestResolver;

    impl ScopeTokenResolver for TestResolver {
        fn resolve_scope(
            &self,
            base: &Arc<ResolvedTokens>,
            modifiers: &[(String, String)],
        ) -> Arc<ResolvedTokens> {
            let mut next = (**base).clone();
            for (axis, value) in modifiers {
                if axis == "accent" {
                    match value.as_str() {
                        "violet" => next.set_color("primary", rgb(0x7c3aed)),
                        "pink" => next.set_color("primary", rgb(0xdb2777)),
                        _ => {}
                    }
                }
                if axis == "outline" && value == "green" {
                    next.set_color("border", rgb(0x00ff00));
                }
            }
            Arc::new(next)
        }
    }

    fn hex(tokens: &Tokens, name: &str) -> String {
        tokens.color(name).map_or_else(
            || "none".into(),
            |c| format!("{:06x}", Color::from(c).to_srgb_u32() >> 8),
        )
    }

    /// A view in the app's `bg-primary`, saying the tokens it reads.
    #[component]
    fn Reader() -> impl IntoElement {
        view().app_class(Some("bg-primary".into())).child(text(|| {
            let tokens = tokens();
            format!(
                "{} {} {}",
                hex(&tokens, "primary"),
                hex(&tokens, "border"),
                hex(&tokens, "nope")
            )
        }))
    }

    fn mods(entries: &[(&str, &str)]) -> ScopeModifiers {
        ScopeModifiers::new(entries.iter().copied())
    }

    /// A reader beside a scope with its own `accent` modifier, and in it a scope
    /// with its own `outline` modifier.
    #[component]
    fn App() -> impl IntoElement {
        let outer = signal(Some(mods(&[("accent", "violet")])));
        MODS.with(|saved| saved.set(Some(outer)));
        view().child(reader()).child(
            theme_scope().modifiers(outer).child(reader()).child(
                theme_scope()
                    .modifiers(Some(mods(&[("outline", "green")])))
                    .child(reader()),
            ),
        )
    }

    /// The texts the batch shows, sorted (which reader runs first is no
    /// contract).
    fn texts(batch: &MountBatch) -> Vec<String> {
        let mut texts: Vec<String> = batch
            .items
            .iter()
            .filter_map(|i| match i {
                MountItem::Text { text, .. } => Some(text.text.clone()),
                _ => None,
            })
            .collect();
        texts.sort();
        texts
    }

    fn backgrounds(batch: &MountBatch) -> Vec<Color> {
        batch
            .items
            .iter()
            .filter_map(|i| match i {
                MountItem::ViewStyle { style, .. }
                    if style.background_color != Color::from_srgb_u32(0) =>
                {
                    Some(style.background_color)
                }
                _ => None,
            })
            .collect()
    }

    fn set_outer(c: &mut Core<FakeEngine>, value: Option<ScopeModifiers>) -> MountBatch {
        {
            let _entered = c.components.runtime.enter();
            MODS.with(Cell::get).unwrap().set(value);
        }
        c.commit().unwrap()
    }

    const PRIMARY: Color = Color::from_srgb_u32(0x1717_17ff);
    const VIOLET: Color = Color::from_srgb_u32(0x7c3a_edff);
    const PINK: Color = Color::from_srgb_u32(0xdb27_77ff);

    #[test]
    fn what_a_scope_holds_reads_and_draws_its_tokens() {
        let mut c = core();
        c.mount_root(&Root::of::<App>().scope_token_resolver(Arc::new(TestResolver)));
        let batch = c.commit().unwrap();
        // Outside; in the scope; in the nested scope, which resolves over the outer one's.
        assert_eq!(
            texts(&batch),
            [
                "171717 e5e5e5 none",
                "7c3aed 00ff00 none",
                "7c3aed e5e5e5 none"
            ]
        );
        assert_eq!(backgrounds(&batch), [PRIMARY, VIOLET, VIOLET]);
    }

    #[test]
    fn a_scopes_theme_changes_under_what_it_holds() {
        let mut c = core();
        c.mount_root(&Root::of::<App>().scope_token_resolver(Arc::new(TestResolver)));
        c.commit().unwrap();
        let batch = set_outer(&mut c, Some(mods(&[("accent", "pink")])));
        assert_eq!(texts(&batch), ["db2777 00ff00 none", "db2777 e5e5e5 none"]);
        assert_eq!(backgrounds(&batch), [PINK, PINK]);
        // Without modifiers of its own it is drawn with the app's.
        let batch = set_outer(&mut c, None);
        assert_eq!(texts(&batch), ["171717 00ff00 none", "171717 e5e5e5 none"]);
        assert_eq!(backgrounds(&batch), [PRIMARY, PRIMARY]);
    }

    #[test]
    fn the_apps_theme_reaches_the_tokens_a_scope_leaves_alone() {
        let mut c = core();
        c.mount_root(&Root::of::<App>().scope_token_resolver(Arc::new(TestResolver)));
        c.commit().unwrap();
        let mut app = (**c.tokens()).clone();
        app.set_color("primary", AdaptiveColor::rgb(0x0000ff, 0x0000ff));
        app.set_color("border", AdaptiveColor::rgb(0xff0000, 0xff0000));
        c.set_test_tokens(app);
        let batch = c.commit().unwrap();
        // The app's `border` in the outer scope, which keeps its `primary`;
        // the inner one sets both and says nothing new.
        assert_eq!(texts(&batch), ["0000ff ff0000 none", "7c3aed ff0000 none"]);
        // Only the reader outside is drawn in another color.
        assert_eq!(backgrounds(&batch), [Color::from_srgb_u32(0x0000_ffff)]);
    }
}

/// `Styled::adaptive_gradient`: gradients per appearance as a view's
/// background, a theme's gradient token among them.
mod reactive_gradient {
    use super::*;
    use crate::{
        effects::Gradient,
        element::{AdaptiveGradient, Root, Token},
        prelude::*,
    };

    fn css(css: &str) -> Vec<Gradient> {
        crate::css::gradients(css).unwrap()
    }

    /// A gradient per appearance: a token holds one value, so it reads
    /// two.
    #[component]
    fn Hero() -> impl IntoElement {
        view().size_10().adaptive_gradient(move || {
            let tokens = tokens();
            let layers = |name| tokens.gradient(name).cloned();
            AdaptiveGradient::new(
                layers("background-image-hero"),
                layers("background-image-hero-dark"),
            )
        })
    }

    #[component]
    fn Still() -> impl IntoElement {
        view().size_10().adaptive_gradient(
            AdaptiveGradient::parse("linear-gradient(to right, #ff0000, #0000ff)").unwrap(),
        )
    }

    /// The background gradients of the batch's views.
    fn images(batch: &MountBatch) -> Vec<Vec<Gradient>> {
        batch
            .items
            .iter()
            .filter_map(|i| match i {
                MountItem::ViewStyle { style, .. } => {
                    style.effects.as_ref().map(|e| e.background_images.clone())
                }
                _ => None,
            })
            .collect()
    }

    /// The sample's tokens with `background-image-hero` and
    /// `background-image-hero-dark`.
    fn themed(light: &str, dark: &str) -> Arc<crate::element::ResolvedTokens> {
        let mut t = crate::element::tokens::sample();
        let [light, dark] = [light, dark].map(|g| css(g).remove(0));
        t.insert("background-image-hero", Token::Gradient(light));
        t.insert("background-image-hero-dark", Token::Gradient(dark));
        Arc::new(t)
    }

    const LIGHT: &str = "linear-gradient(135deg, #7c3aed, #db2777)";
    const DARK: &str = "linear-gradient(135deg, #a78bfa, #f472b6)";

    #[test]
    fn an_adaptive_gradient_follows_the_appearance_and_the_theme() {
        let mut c = core();
        c.set_tokens(themed(LIGHT, DARK));
        c.mount_root(&Root::of::<Hero>());
        let batch = c.commit().unwrap();
        assert_eq!(images(&batch), [css(LIGHT)]);
        c.set_class_environment(crate::tailwind::ClassEnvironment {
            dark: true,
            ..Default::default()
        });
        let batch = c.commit().unwrap();
        assert_eq!(images(&batch), [css(DARK)]);
        // A new theme's gradient reaches the binding that read it.
        c.set_tokens(themed(LIGHT, "radial-gradient(#ffffff, #000000)"));
        let mut seen = Vec::new();
        while let Some(batch) = c.commit() {
            seen.extend(images(&batch));
        }
        assert_eq!(seen.last(), Some(&css("radial-gradient(#ffffff, #000000)")));
    }

    #[test]
    fn gradients_given_once_are_the_same_in_both_appearances() {
        let mut c = core();
        c.mount_root(&Root::of::<Still>());
        let batch = c.commit().unwrap();
        let still = css("linear-gradient(to right, #ff0000, #0000ff)");
        assert_eq!(images(&batch), [still]);
        c.set_class_environment(crate::tailwind::ClassEnvironment {
            dark: true,
            ..Default::default()
        });
        // Nothing depends on the appearance: nothing is sent.
        assert!(c.commit().is_none_or(|b| images(&b).is_empty()));
    }

    #[test]
    fn a_token_class_and_token_draw_the_same_gradient() {
        let mut c = core();
        c.set_tokens(themed(LIGHT, DARK));
        apply(
            &mut c,
            vec![
                Op::Create {
                    id: 2,
                    tag: Tag::View,
                },
                class_op(2, "bg-(--background-image-hero)"),
                Op::Insert {
                    parent: ROOT_ID,
                    child: 2,
                    before: None,
                },
            ],
        );
        let batch = c.commit().unwrap();
        assert_eq!(images(&batch), [css(LIGHT)]);
        // A change of the token restyles the class that reads it.
        c.set_tokens(themed("radial-gradient(#ffffff, #000000)", DARK));
        let batch = c.commit().unwrap();
        assert_eq!(images(&batch), [css("radial-gradient(#ffffff, #000000)")]);
    }
}

/// A part's classes (a page's `headerClass`, a list's `contentClass`) are
/// resolved with the design tokens of the `ThemeScope` their view is in.
mod scope_part_classes {
    use std::sync::Arc;

    use super::*;
    use crate::element::{AdaptiveColor, Tokens};

    const VIOLET: Color = Color::from_srgb_u32(0x7c3a_edff);
    const PINK: Color = Color::from_srgb_u32(0xdb27_77ff);
    /// The sample theme's `primary`, light.
    const PRIMARY: Color = Color::from_srgb_u32(0x1717_17ff);

    /// The surface's tokens with `primary` a color of the scope's own.
    fn with_primary(c: &Core<FakeEngine>, color: Color) -> Option<Arc<Tokens>> {
        let mut tokens = (**c.tokens()).clone();
        let rgb = color.to_srgb_u32() >> 8;
        tokens.set_color("primary", AdaptiveColor::rgb(rgb, rgb));
        Some(Arc::new(tokens))
    }

    fn scope(c: &mut Core<FakeEngine>, tokens: Option<Arc<Tokens>>) {
        apply(
            c,
            vec![Op::SetProp {
                id: 2,
                prop: Prop::ScopeTokens(tokens),
            }],
        );
    }

    /// View 2, to be a scope, around a stack (3) with screen 4, its
    /// header's classes `names`.
    fn page(names: &str) -> Core<FakeEngine> {
        let mut c = core();
        apply(
            &mut c,
            vec![
                Op::Create {
                    id: 2,
                    tag: Tag::View,
                },
                style_op(2, &[("flex", StyleValue::Number(1.0))]),
                Op::Create {
                    id: 3,
                    tag: Tag::Stack,
                },
                style_op(3, &[("flex", StyleValue::Number(1.0))]),
                Op::Create {
                    id: 4,
                    tag: Tag::Screen,
                },
                Op::SetProp {
                    id: 4,
                    prop: Prop::HeaderClass(names.into()),
                },
                Op::Insert {
                    parent: 3,
                    child: 4,
                    before: None,
                },
                Op::Insert {
                    parent: 2,
                    child: 3,
                    before: None,
                },
                Op::Insert {
                    parent: ROOT_ID,
                    child: 2,
                    before: None,
                },
            ],
        );
        c
    }

    /// The header's background a batch sends for screen 4.
    fn header(batch: Option<MountBatch>) -> Option<Option<Color>> {
        batch?.items.iter().find_map(|i| match i {
            MountItem::ScreenConfig { id: 4, config } => Some(config.background_color),
            _ => None,
        })
    }

    #[test]
    fn a_header_in_a_scope_takes_its_tokens() {
        let mut c = page("bg-primary");
        assert_eq!(header(c.commit()), Some(Some(PRIMARY)));
        // The view around it becomes a scope with a `primary` of its own.
        let violet = with_primary(&c, VIOLET);
        scope(&mut c, violet);
        assert_eq!(header(c.commit()), Some(Some(VIOLET)));
        // The scope's value changes.
        let pink = with_primary(&c, PINK);
        scope(&mut c, pink);
        assert_eq!(header(c.commit()), Some(Some(PINK)));
        // The surface's `border` changes: the header reads `primary`, which
        // is the scope's.
        let mut tokens = (**c.tokens()).clone();
        tokens.set_color("border", AdaptiveColor::rgb(0x00ff00, 0x00ff00));
        c.set_test_tokens(tokens);
        assert_eq!(header(c.commit()), None);
        // No scope any more: the surface's again.
        scope(&mut c, None);
        assert_eq!(header(c.commit()), Some(Some(PRIMARY)));
    }

    #[test]
    fn a_header_set_in_a_scope_starts_with_its_tokens() {
        let mut c = page("bg-border");
        let violet = with_primary(&c, VIOLET);
        scope(&mut c, violet);
        c.commit();
        apply(
            &mut c,
            vec![Op::SetProp {
                id: 4,
                prop: Prop::HeaderClass("bg-primary".into()),
            }],
        );
        assert_eq!(header(c.commit()), Some(Some(VIOLET)));
    }

    #[test]
    fn a_header_reading_what_the_scope_leaves_is_not_sent_again() {
        let mut c = page("bg-border");
        c.commit();
        let violet = with_primary(&c, VIOLET);
        scope(&mut c, violet);
        assert_eq!(header(c.commit()), None);
    }

    #[test]
    fn a_lists_content_in_a_scope_takes_its_tokens() {
        let mut c = core();
        apply(
            &mut c,
            vec![
                Op::Create {
                    id: 2,
                    tag: Tag::View,
                },
                style_op(2, &[("flex", StyleValue::Number(1.0))]),
                Op::Create {
                    id: 3,
                    tag: Tag::List,
                },
                Op::SetProp {
                    id: 3,
                    prop: Prop::ListContentClass("p-(--radius)".into()),
                },
                Op::Insert {
                    parent: 2,
                    child: 3,
                    before: None,
                },
                Op::Insert {
                    parent: ROOT_ID,
                    child: 2,
                    before: None,
                },
            ],
        );
        c.commit();
        let padding = |c: &Core<FakeEngine>| {
            let key = c.key(3).unwrap();
            c.nodes[key as usize]
                .list
                .as_ref()
                .unwrap()
                .content
                .padding
                .top
        };
        assert_eq!(padding(&c), px(12.0));
        let mut tokens = (**c.tokens()).clone();
        tokens.set_number("radius", 20.0);
        scope(&mut c, Some(Arc::new(tokens)));
        c.commit();
        assert_eq!(padding(&c), px(20.0));
        scope(&mut c, None);
        c.commit();
        assert_eq!(padding(&c), px(12.0));
    }
}

#[test]
fn inline_rem_layout_resolves_against_default_and_custom_theme_rem() {
    let mut c = core();
    apply(
        &mut c,
        vec![
            Op::Create {
                id: 2,
                tag: Tag::View,
            },
            Op::Create {
                id: 3,
                tag: Tag::View,
            },
            Op::Create {
                id: 4,
                tag: Tag::View,
            },
            Op::Insert {
                parent: ROOT_ID,
                child: 2,
                before: None,
            },
            Op::Insert {
                parent: 2,
                child: 3,
                before: None,
            },
            Op::Insert {
                parent: 2,
                child: 4,
                before: None,
            },
            style_op(
                2,
                &[
                    ("padding", StyleValue::Str("1.5rem")),
                    ("width", StyleValue::Str("10rem")),
                    ("gap", StyleValue::Str("0.5rem")),
                ],
            ),
            style_op(3, &[("height", StyleValue::Number(10.0))]),
            style_op(4, &[("height", StyleValue::Number(10.0))]),
        ],
    );
    let batch = c.commit().expect("default rem layout");
    let frame_of = |batch: &MountBatch, target: NodeId| {
        batch.items.iter().find_map(|item| match item {
            MountItem::Frame { id, frame } if *id == target => Some(*frame),
            _ => None,
        })
    };
    let box_frame = frame_of(&batch, 2).expect("box frame");
    let child1 = frame_of(&batch, 3).expect("child 1 frame");
    let child2 = frame_of(&batch, 4).expect("child 2 frame");
    // Default theme.rem = 16pt -> width=160, padding=24, gap=8.
    assert_eq!(box_frame.size.width, Points(160.0));
    assert_eq!(child1.origin, point(px(24.0), px(24.0)));
    assert_eq!(child2.origin, point(px(24.0), px(24.0 + 10.0 + 8.0)));

    // Custom theme.rem = 20pt -> width=200, padding=30, gap=10.
    c.set_tailwind_theme(r#"{"rem": 20}"#);
    let batch2 = c.commit().expect("custom rem layout");
    let box_frame2 = frame_of(&batch2, 2).expect("box frame 2");
    let child1_2 = frame_of(&batch2, 3).expect("child 1 frame 2");
    let child2_2 = frame_of(&batch2, 4).expect("child 2 frame 2");
    assert_eq!(box_frame2.size.width, Points(200.0));
    assert_eq!(child1_2.origin, point(px(30.0), px(30.0)));
    assert_eq!(child2_2.origin, point(px(30.0), px(30.0 + 10.0 + 10.0)));
}

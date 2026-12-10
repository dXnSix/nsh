//! Tailwind `(--<exact.dtcg.path>)` class resolution over flat
//! [`ResolvedTokens`]: colors (with `/alpha`), numbers/dimensions (spacing,
//! sizing, radii, border-width, outline-width), fonts, typography composites
//! (with `/line-height`), shadows (with `/alpha`), blurs & backdrop blurs,
//! durations & delays, easings, gradients, borders, and transitions.

use std::{sync::Arc, time::Duration};

use super::*;
use crate::{
    BoxShadow,
    color::rgb,
    effects::{ColorStop, Filter, Gradient, GradientKind},
    element::{
        Blur, BlurKind, Border, CubicBezier, ResolvedTokens, Token, TransitionToken, Typography,
    },
    geometry::{DefiniteLength, Percentage, deg, px},
    style::{BorderStyle, Color, FontFamily, LineHeight, Style},
};

fn theme_of(tokens: &ResolvedTokens) -> Theme {
    let mut theme = Theme::default();
    theme.set_tokens(tokens);
    theme
}

fn list(tokens: &ResolvedTokens, classes: &str) -> ClassList {
    let list = parse(&theme_of(tokens), classes);
    assert!(list.unknown().is_empty(), "{classes}: {:?}", list.unknown());
    list
}

fn styled(tokens: &ResolvedTokens, classes: &str, dark: bool) -> Style {
    let theme = theme_of(tokens);
    let list = parse(&theme, classes);
    assert!(list.unknown().is_empty(), "{classes}: {:?}", list.unknown());
    let mut style = Style::default();
    let group = |_: &str| 0;
    let context = Context {
        env: ClassEnvironment {
            dark,
            ..Default::default()
        },
        window: crate::geometry::size_pt(390.0, 844.0),
        rtl: false,
        states: 0,
        position: 0,
        group: &group,
    };
    list.apply(
        &context,
        &theme,
        &mut style,
        &mut ClassProps::default(),
        |_| {},
    );
    style
}

fn same(tokens: &ResolvedTokens, named: &str, arbitrary: &str) {
    assert_eq!(
        format!("{:?}", styled(tokens, named, false)),
        format!("{:?}", styled(tokens, arbitrary, false)),
        "{named} as {arbitrary}"
    );
}

fn effects(style: &Style) -> crate::effects::Effects {
    style.view.effects.as_deref().cloned().unwrap_or_default()
}

fn dtcg_tokens() -> ResolvedTokens {
    let mut t = ResolvedTokens::new();
    t.insert(
        "theme.colors.surfaces.app",
        Token::Color(rgb(0x18181b).into()),
    );
    t.insert(
        "theme.colors.intents.primary.bg",
        Token::Color(rgb(0x0891b2).into()),
    );
    t.insert(
        "theme.colors.intents.primary.border",
        Token::Color(rgb(0x0e7490).into()),
    );
    t.insert("platform.density.gap", Token::Number(12.0));
    t.insert("platform.density.padding", Token::Number(16.0));
    t.insert("platform.density.radius.default", Token::Number(8.0));
    t.insert("platform.density.border.width", Token::Number(2.0));
    t.insert("theme.fonts.sans", Token::Font(Arc::from("Inter")));
    t.insert(
        "theme.styles.text.heading",
        Token::Typography(
            Typography::new(px(20.0))
                .with_font_family("Inter")
                .with_font_weight(600.0)
                .with_line_height(LineHeight::Multiple(1.4))
                .with_letter_spacing(px(-0.5)),
        ),
    );
    let shadow_layers: Arc<[BoxShadow]> = vec![
        BoxShadow {
            offset_x: px(0.0),
            offset_y: px(2.0),
            blur: px(6.0),
            spread: px(0.0),
            color: Color::from_srgb_u32(0x0000_0033),
            inset: false,
        },
        BoxShadow {
            offset_x: px(0.0),
            offset_y: px(1.0),
            blur: px(2.0),
            spread: px(0.0),
            color: Color::from_srgb_u32(0xffff_ff80),
            inset: true,
        },
    ]
    .into();
    t.insert("theme.styles.shadow.raised", Token::Shadow(shadow_layers));
    t.insert(
        "theme.styles.blur.layer",
        Token::Blur(Blur::new(BlurKind::Layer, px(6.0))),
    );
    t.insert(
        "theme.styles.bgBlur.glass",
        Token::Blur(Blur::new(BlurKind::Background, px(12.0))),
    );
    t.insert("theme.styles.blur.numeric", Token::Number(4.0));
    t.insert(
        "theme.motion.duration.fast",
        Token::Duration(Duration::from_millis(120)),
    );
    t.insert(
        "theme.motion.easing.snappy",
        Token::Easing(CubicBezier([0.2, 0.0, 0.0, 1.0])),
    );
    t.insert(
        "theme.styles.gradient.hero",
        Token::Gradient(Gradient {
            kind: GradientKind::Linear { angle: deg(90.0) },
            stops: vec![
                ColorStop {
                    color: Color::from_srgb_u32(0x7c3a_edff),
                    position: Some(DefiniteLength::Fraction(Percentage(0.0))),
                },
                ColorStop {
                    color: Color::from_srgb_u32(0xdb27_77ff),
                    position: Some(DefiniteLength::Fraction(Percentage(1.0))),
                },
            ],
            repeating: false,
        }),
    );
    t.insert(
        "theme.styles.border.card",
        Token::Border(Border::new(rgb(0x3f3f46), px(1.5), BorderStyle::Dashed)),
    );
    t.insert(
        "theme.motion.transition.panel",
        Token::Transition(
            TransitionToken::new(Duration::from_millis(180))
                .with_delay(Duration::from_millis(20))
                .with_easing(CubicBezier([0.16, 1.0, 0.3, 1.0])),
        ),
    );
    t
}

#[test]
fn dtcg_color_paths_and_alpha_modifiers_resolve() {
    let t = dtcg_tokens();
    same(&t, "bg-(--theme.colors.surfaces.app)", "bg-[#18181b]");
    same(
        &t,
        "bg-(--theme.colors.intents.primary.bg)/50",
        "bg-[#0891b2]/50",
    );
    same(
        &t,
        "text-(--theme.colors.intents.primary.bg)",
        "text-[#0891b2]",
    );
    same(
        &t,
        "border-(--theme.colors.intents.primary.border)",
        "border-[#0e7490]",
    );
    same(
        &t,
        "outline-(--theme.colors.intents.primary.border)",
        "outline-[#0e7490]",
    );
    same(
        &t,
        "ring-(--theme.colors.intents.primary.bg)",
        "ring-[#0891b2]",
    );
    same(
        &t,
        "fill-(--theme.colors.intents.primary.bg)",
        "fill-[#0891b2]",
    );
    same(
        &t,
        "stroke-(--theme.colors.intents.primary.border)",
        "stroke-[#0e7490]",
    );
    assert!(
        list(&t, "bg-(--theme.colors.intents.primary.bg)/50")
            .reads_token("theme.colors.intents.primary.bg")
    );
}

#[test]
fn dtcg_number_paths_resolve_for_spacing_sizing_radius_border_and_outline() {
    let t = dtcg_tokens();
    same(&t, "gap-(--platform.density.gap)", "gap-[12px]");
    same(&t, "p-(--platform.density.padding)", "p-[16px]");
    same(&t, "px-(--platform.density.padding)", "px-[16px]");
    same(&t, "py-(--platform.density.gap)", "py-[12px]");
    same(&t, "m-(--platform.density.gap)", "m-[12px]");
    same(&t, "w-(--platform.density.padding)", "w-[16px]");
    same(&t, "h-(--platform.density.padding)", "h-[16px]");
    same(&t, "min-w-(--platform.density.gap)", "min-w-[12px]");
    same(&t, "min-h-(--platform.density.gap)", "min-h-[12px]");
    same(&t, "max-w-(--platform.density.padding)", "max-w-[16px]");
    same(&t, "max-h-(--platform.density.padding)", "max-h-[16px]");
    same(&t, "size-(--platform.density.padding)", "size-[16px]");
    same(
        &t,
        "rounded-(--platform.density.radius.default)",
        "rounded-[8px]",
    );
    same(
        &t,
        "rounded-t-(--platform.density.radius.default)",
        "rounded-t-[8px]",
    );
    same(
        &t,
        "border-(--platform.density.border.width)",
        "border-[2px]",
    );
    same(
        &t,
        "outline-(--platform.density.border.width)",
        "outline-[2px]",
    );
}

#[test]
fn dtcg_font_and_typography_composite_paths_resolve() {
    let t = dtcg_tokens();
    let font_style = styled(&t, "font-(--theme.fonts.sans)", false);
    assert_eq!(font_style.text.font_family, Some(FontFamily::new("Inter")));

    let heading = styled(&t, "text-(--theme.styles.text.heading)", false);
    assert_eq!(heading.text.font_size, Some(px(20.0)));
    assert_eq!(heading.text.font_weight, Some(600));
    assert_eq!(heading.text.line_height_multiple, Some(1.4));
    assert_eq!(heading.text.letter_spacing, Some(px(-0.5)));
    assert_eq!(heading.text.font_family, Some(FontFamily::new("Inter")));

    // Line-height modifier overrides the composite's line height.
    let overridden = styled(&t, "text-(--theme.styles.text.heading)/8", false);
    assert_eq!(overridden.text.font_size, Some(px(20.0)));
    assert_eq!(overridden.text.line_height, Some(px(32.0)));
}

#[test]
fn dtcg_shadow_blur_duration_easing_gradient_border_and_transition_paths_resolve() {
    let t = dtcg_tokens();

    // Shadow + /alpha
    let s = styled(&t, "shadow-(--theme.styles.shadow.raised)", false);
    assert_eq!(effects(&s).box_shadows.len(), 2);
    assert!(effects(&s).box_shadows[1].inset);

    let s_alpha = styled(&t, "shadow-(--theme.styles.shadow.raised)/50", false);
    assert_eq!(effects(&s_alpha).box_shadows.len(), 2);

    // Blur & backdrop-blur (Token::Blur and Token::Number)
    let layer_blur = styled(&t, "blur-(--theme.styles.blur.layer)", false);
    assert_eq!(effects(&layer_blur).filters, vec![Filter::Blur(px(6.0))]);
    let bg_blur = styled(&t, "backdrop-blur-(--theme.styles.bgBlur.glass)", false);
    assert_eq!(
        effects(&bg_blur).backdrop_filters,
        vec![Filter::Blur(px(12.0))]
    );
    let num_blur = styled(&t, "blur-(--theme.styles.blur.numeric)", false);
    assert_eq!(effects(&num_blur).filters, vec![Filter::Blur(px(4.0))]);

    // Duration, delay, and easing
    let motion = styled(
        &t,
        "transition duration-(--theme.motion.duration.fast) delay-(--theme.motion.duration.fast) ease-(--theme.motion.easing.snappy)",
        false,
    );
    let tr = motion.view.transition.expect("transition");
    assert_eq!(tr.duration, 120.0);
    assert_eq!(tr.delay, 120.0);
    assert_eq!(tr.easing, [0.2, 0.0, 0.0, 1.0]);

    // Gradient
    let grad = styled(&t, "bg-(--theme.styles.gradient.hero)", false);
    assert_eq!(effects(&grad).background_images.len(), 1);
    assert_eq!(effects(&grad).background_images[0].stops.len(), 2);

    // Border composite
    let bordered = styled(&t, "border-(--theme.styles.border.card)", false);
    assert_eq!(bordered.view.borders.widths.top, px(1.5));
    assert_eq!(bordered.view.borders.style, BorderStyle::Dashed);
    assert_eq!(bordered.view.borders.colors[0], Color::from(rgb(0x3f3f46)));

    // Transition composite
    let trans = styled(&t, "transition-(--theme.motion.transition.panel)", false);
    let tr = trans.view.transition.expect("transition composite");
    assert_eq!(tr.duration, 180.0);
    assert_eq!(tr.delay, 20.0);
    assert_eq!(tr.easing, [0.16, 1.0, 0.3, 1.0]);
}

#[test]
fn tailwind_tracks_changed_dtcg_tokens_granularly() {
    let mut tailwind = Tailwind::default();
    let mut tokens = dtcg_tokens();
    tailwind.set_tokens(&tokens);

    let (bg, _) = tailwind.get("bg-(--theme.colors.surfaces.app)");
    let (gap, _) = tailwind.get("gap-(--platform.density.gap)");
    assert!(bg.reads_token("theme.colors.surfaces.app"));
    assert!(gap.reads_token("platform.density.gap"));

    tokens.insert(
        "theme.colors.surfaces.app",
        Token::Color(rgb(0xfafafa).into()),
    );
    let changed = tailwind.set_tokens(&tokens).expect("a change");
    assert!(bg.reads(&changed));
    assert!(!gap.reads(&changed));
}

#[test]
fn deferred_token_class_validation_accepts_valid_and_rejects_invalid() {
    let theme = Theme::default();
    assert!(!theme.has_tokens());

    let mut with_tokens = Theme::default();
    with_tokens.set_tokens(&dtcg_tokens());
    assert!(with_tokens.has_tokens());

    let valid = [
        "bg-(--theme.colors.interaction.focusRing)",
        "active:bg-(--theme.colors.intents.neutral.bgSelected)",
        "bg-(--theme.colors.surfaces.surface)/95",
        "hover:bg-(--a.b)/[0.5]",
        "text-(--design.typography.section)",
        "text-(--design.typography.section)/6",
        "text-(--design.typography.section)/snug",
        "border-(--theme.colors.surfaces.borderMuted)",
        "border-(--theme.colors.surfaces.borderMuted)/50",
        "p-(--platform.density.inset.md)",
        "-ml-(--platform.density.inset.sm)",
        "rounded-t-(--r)",
        "shadow-(--s)/20",
        "blur-(--b)",
        "backdrop-blur-(--b)",
        "duration-(--d)",
        "delay-(--d)",
        "ease-(--e)",
        "transition-(--t)",
        "scale-(--press)",
        "-scale-(--press)",
        "focus-visible:outline-(length:--design.ringWidth)",
        "focus-within:outline-(length:--design.ringWidth)",
        "border-(length:--tinto.blocks.keymapEditor.outlineWidth)",
        "bg-(color:--c)",
        "bg-(color:--c)/50",
        "font-(family-name:--f)",
        "bg-(image:--g)",
        "bg-[image:var(--g)]",
        "bg-[color:var(--c)]/50",
        "bg-[var(--brand/primary)]",
        "p-[var(--space.md)]",
        "placeholder:text-(--c)",
        "placeholder:text-(color:--c)",
        "placeholder:text-[var(--c)]",
        "selection:bg-(--c)",
        "selection:bg-(color:--c)",
        "caret-(--c)",
        "group-hover:bg-(--c)",
        "group-active:bg-(--c)",
        "selected:bg-(--c)",
        "checked:bg-(--c)",
        "last:border-(--c)",
        "!bg-(--c)",
        "bg-(--c)!",
    ];
    for class in valid {
        assert!(
            is_valid_deferred_token_class(&theme, class),
            "expected valid deferred token class: {class}"
        );
    }

    let invalid = [
        "bgg-(--c)",
        "activ:bg-(--c)",
        "bg-(--c)/bogus",
        "text-(--t)/bogus",
        "shadow-(--s)/bogus",
        "border-(--c)/bogus",
        "p-(--s)/50",
        "blur-(--b)/50",
        "transition-(--t)/50",
        "bg-(--)",
        "bg-(--a b)",
        "bg-(--a:b)",
        "bg-(--a(b))",
        "bg-(foo)",
        "bg-(bogus:--c)",
        "bg-(:--c)",
        "bg-[bogus:var(--c)]",
        "bg-(color:foo)",
        "bg-(color:--c)garbage",
        "bg-(--c))",
        "p-(color:--c)",
        "bg-(length:--x)",
        "bg-(family-name:--f)",
        "-bg-(--c)",
        "-p-(--s)",
        "-border-(--c)",
        "-font-(--f)",
        "placeholder:bg-(--c)",
        "placeholder:bg-(color:--c)",
        "placeholder:text-(length:--x)",
        "selection:text-(--c)",
        "bg-[rgb(not_a_color)]",
        "(--c)",
        "bg-blu-500",
        "nope",
        "",
    ];
    for class in invalid {
        assert!(
            !is_valid_deferred_token_class(&theme, class),
            "expected invalid deferred token class: {class}"
        );
    }
}

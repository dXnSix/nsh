//! What a class token sets ([`describe`]): for a properties panel's
//! dropdowns and for writing an edit back to source, which needs to know
//! which classes of a node a change replaces. It parses the token exactly
//! as the node's classes are parsed.

use super::{
    Theme, Token, parse_token, split_variants,
    utilities::{Decl, Len, Part, PropDecl},
};
use crate::{
    StyleDecl, StyleKey,
    effects::Filter,
    style::{Color, LineHeight, PropertyValue, SvgPaint},
};

/// What one class token does.
#[derive(Debug, Clone, PartialEq)]
pub struct ClassInfo {
    /// Its variants, outermost first (`dark`, `hover`, `md`, ...).
    pub variants: Vec<String>,
    /// The utility after the variants, without `!`.
    pub utility: String,
    /// `!p-4` or `p-4!`: applied after every other rule.
    pub important: bool,
    /// What it sets, in its declarations' order (none for `group` and the
    /// utilities that do nothing natively).
    pub targets: Vec<ClassTarget>,
    /// It reads the theme (`bg-primary`, `rounded-card`): its value
    /// follows the theme's tokens.
    pub reads_theme: bool,
    /// The design tokens it reads, by name, sorted (`bg-primary` reads
    /// `primary`, `rounded-card` reads `radius-card` or `card`, a variable
    /// `p-(--acme.space.md)` reads `acme.space.md`). What an editor shows as a
    /// class's tokens, and what a change of them restyles.
    pub tokens: Vec<String>,
}

/// One thing a class sets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClassTarget {
    /// A style property.
    Style(StyleKey),
    /// A step of the `transform` property.
    Transform,
    /// A part of a composed value: a shadow, a ring, a filter, a gradient
    /// stop, a transform's part (`ShadowColor`, `RingWidth`, `From`, ...).
    Part(String),
    /// A node property a class sets: `noWrap`, `caretColor`, `spaceX`,
    /// `spaceY`, `spaceXReverse`, `spaceYReverse`.
    Prop(&'static str),
}

impl ClassTarget {
    /// The canonical property, part, or node-prop name for this target.
    pub fn name(&self) -> &str {
        match self {
            ClassTarget::Style(key) => key.name(),
            ClassTarget::Transform => "transform",
            ClassTarget::Part(name) => name.as_str(),
            ClassTarget::Prop(name) => name,
        }
    }
}

/// [`ClassInfo`] paired with the concrete values resolved by the runtime parser
/// for a single class token.
#[derive(Debug, Clone, PartialEq)]
pub struct ClassResolution {
    /// Parsed variants, utility, targets, and theme token references.
    pub info: ClassInfo,
    /// Canonical names of each target property/part/prop in declaration order.
    pub properties: Vec<String>,
    /// Concrete point/pixel length resolved for this token, when applicable
    /// (e.g. `gap-4` -> `Some(16.0)`, `rounded-lg` -> `Some(8.0)`).
    pub resolved_px: Option<f32>,
    /// Concrete color resolved for this token, when applicable
    /// (e.g. `bg-red-500`, `bg-primary`, `text-white/50`).
    pub resolved_color: Option<Color>,
    /// Concrete unitless numeric value resolved for this token, when applicable
    /// (e.g. `opacity-50` -> `Some(0.5)`, `font-bold` -> `Some(700.0)`).
    pub resolved_number: Option<f32>,
    /// Primary theme token name read by this class, when it resolves from the
    /// active theme's `Tokens` (e.g. `"surface-panel1"`, `"gap2"`, `"acme.space.md"`).
    pub token_name: Option<String>,
}

/// What `token` (one class, variants included: `md:hover:p-4!`) does with
/// `theme`; `None` for a token the parser rejects.
pub fn describe(theme: &Theme, token: &str) -> Option<ClassInfo> {
    describe_resolved(theme, token).map(|r| r.info)
}

/// Like [`describe`], also returning the resolved concrete point length, color,
/// or numeric value produced by the runtime parser.
pub fn describe_resolved(theme: &Theme, token: &str) -> Option<ClassResolution> {
    let split = split_variants(token);
    let mut important = false;
    let mut utility = split.utility;
    if let Some(u) = utility.strip_prefix('!') {
        utility = u;
        important = true;
    } else if let Some(u) = utility.strip_suffix('!') {
        utility = u;
        important = true;
    }
    let mut read = Vec::new();
    let (targets, reads_theme, resolved_px, resolved_color, resolved_number) =
        match parse_token(theme, token, &mut read)? {
            Token::Rule(rule) => {
                let (px, color, num) = resolved_values(&rule.decls);
                (targets(&rule.decls), false, px, color, num)
            }
            Token::Themed(rule) => {
                let (px, color, num) = resolved_values(&rule.decls);
                (targets(&rule.decls), true, px, color, num)
            }
            Token::Group(_) | Token::Container(_) | Token::Ignored => {
                (Vec::new(), false, None, None, None)
            }
            Token::UnknownThemed => return None,
        };
    // The class keeps the tokens it reads by key; the theme has their names.
    let mut tokens: Vec<String> = theme
        .tokens()
        .names()
        .filter(|name| read.contains(&super::theme::token_key(name)))
        .map(str::to_owned)
        .collect();
    tokens.sort_unstable();
    tokens.dedup();
    let properties = targets.iter().map(|t| t.name().to_owned()).collect();
    let info = ClassInfo {
        variants: split.variants.map(str::to_owned).collect(),
        utility: utility.to_owned(),
        important,
        targets,
        reads_theme,
        tokens,
    };
    let token_name = info.tokens.first().cloned();
    Some(ClassResolution {
        info,
        properties,
        resolved_px,
        resolved_color,
        resolved_number,
        token_name,
    })
}

fn value_px(v: &PropertyValue) -> Option<f32> {
    match v {
        PropertyValue::Points(p) => Some(p.0),
        PropertyValue::OptPoints(Some(p)) => Some(p.0),
        PropertyValue::FontSize(Some(p), _) => Some(p.0),
        PropertyValue::LetterSpacing(Some(p), _) => Some(p.0),
        PropertyValue::LineHeight(LineHeight::Points(p)) => Some(p.0),
        PropertyValue::Dimension(d) if d.into_raw().tag() == taffy::CompactLength::LENGTH_TAG => {
            Some(d.into_raw().value())
        }
        PropertyValue::Lp(d) if d.into_raw().tag() == taffy::CompactLength::LENGTH_TAG => {
            Some(d.into_raw().value())
        }
        PropertyValue::Lpa(d) if d.into_raw().tag() == taffy::CompactLength::LENGTH_TAG => {
            Some(d.into_raw().value())
        }
        PropertyValue::OptLp(Some(d)) if d.into_raw().tag() == taffy::CompactLength::LENGTH_TAG => {
            Some(d.into_raw().value())
        }
        PropertyValue::OptLpa(Some(d))
            if d.into_raw().tag() == taffy::CompactLength::LENGTH_TAG =>
        {
            Some(d.into_raw().value())
        }
        _ => None,
    }
}

fn value_color(v: &PropertyValue) -> Option<Color> {
    match v {
        PropertyValue::Color(Some(c)) => Some(*c),
        PropertyValue::Paint(Some(SvgPaint::Color(c))) => Some(*c),
        _ => None,
    }
}

fn value_number(v: &PropertyValue) -> Option<f32> {
    match v {
        PropertyValue::Number(n) => Some(n.0),
        PropertyValue::OptNumber(Some(n)) => Some(n.0),
        PropertyValue::FontWeight(Some(w)) => Some(f32::from(*w)),
        _ => None,
    }
}

fn resolved_values(decls: &[Decl]) -> (Option<f32>, Option<Color>, Option<f32>) {
    let mut px = None;
    let mut color = None;
    let mut number = None;
    for decl in decls {
        match decl {
            Decl::Set(_, v) | Decl::Style(StyleDecl::Set(_, v)) | Decl::Adaptive(_, [v, _]) => {
                px = px.or_else(|| value_px(v));
                color = color.or_else(|| value_color(v));
                number = number.or_else(|| value_number(v));
            }
            Decl::Part(part) => match part {
                Part::Filter {
                    filter: Some(Filter::Blur(p)),
                    ..
                } => {
                    px = px.or(Some(p.0));
                }
                Part::TranslateX(Len::Points(p)) | Part::TranslateY(Len::Points(p)) => {
                    px = px.or(Some(*p));
                }
                Part::Ring(w) | Part::RingOffset(w) | Part::InsetRing(w) => {
                    px = px.or(Some(*w));
                }
                Part::ShadowColor(c)
                | Part::InsetShadowColor(c)
                | Part::RingColor(c)
                | Part::RingOffsetColor(c)
                | Part::InsetRingColor(c)
                | Part::DropShadowColor(c)
                | Part::TextShadowColor(c)
                | Part::From(c, _)
                | Part::Via(c, _)
                | Part::To(c, _) => {
                    color = color.or(Some(*c));
                }
                Part::Rotate(d)
                | Part::RotateX(d)
                | Part::RotateY(d)
                | Part::RotateZ(d)
                | Part::SkewX(d)
                | Part::SkewY(d)
                | Part::ScaleX(d)
                | Part::ScaleY(d)
                | Part::Duration(d)
                | Part::Delay(d) => {
                    number = number.or(Some(*d));
                }
                _ => {}
            },
            Decl::Prop(PropDecl::Caret(c)) => {
                color = color.or(Some(*c));
            }
            Decl::Prop(PropDecl::Space(_, v)) => {
                px = px.or_else(|| value_px(v));
            }
            _ => {}
        }
    }
    (px, color, number)
}

/// The name of a part: its variant's (`ShadowColor`).
fn part_name(part: &impl std::fmt::Debug) -> String {
    let text = format!("{part:?}");
    text.split(['(', ' ', '{'])
        .next()
        .unwrap_or_default()
        .to_owned()
}

fn targets(decls: &[Decl]) -> Vec<ClassTarget> {
    use super::utilities::PropDecl;
    let mut out = Vec::new();
    for decl in decls {
        let target = match decl {
            Decl::Set(key, _)
            | Decl::Default(key, _)
            | Decl::Screen(key, ..)
            | Decl::Adaptive(key, _)
            | Decl::CurrentColor(key)
            | Decl::SetCurrentColor(key, _)
            | Decl::Ch(key, _) => ClassTarget::Style(*key),
            Decl::Style(style) => match style {
                StyleDecl::Set(key, _)
                | StyleDecl::Default(key, _)
                | StyleDecl::CurrentColor(key) => ClassTarget::Style(*key),
                StyleDecl::SetTransform(..) | StyleDecl::Transform(..) => ClassTarget::Transform,
                StyleDecl::Animated(..) => ClassTarget::Part("Animated".to_owned()),
                StyleDecl::Typography(..) | StyleDecl::TypographyToken(..) => {
                    ClassTarget::Part("Typography".to_owned())
                }
            },
            Decl::Part(part) => ClassTarget::Part(part_name(part)),
            Decl::AdaptivePart(pair) => ClassTarget::Part(part_name(&pair[0])),
            Decl::CurrentPart(slot, _) => ClassTarget::Part(format!("{}Color", part_name(slot))),
            Decl::Prop(prop) => ClassTarget::Prop(match prop {
                PropDecl::NoWrap(_) => "noWrap",
                PropDecl::Pretty => "pretty",
                PropDecl::Caret(_) => "caretColor",
                PropDecl::Space(false, _) => "spaceX",
                PropDecl::Space(true, _) => "spaceY",
                PropDecl::SpaceReverse(false) => "spaceXReverse",
                PropDecl::SpaceReverse(true) => "spaceYReverse",
            }),
        };
        if !out.contains(&target) {
            out.push(target);
        }
    }
    out
}

#[cfg(test)]
mod describe_tests {
    use super::{ClassTarget, describe};
    use crate::{StyleKey as K, tailwind::Theme};

    fn themed() -> Theme {
        let mut theme = Theme::default();
        theme.set_tokens(&crate::tokens::sample());
        theme
    }

    #[test]
    fn variants_utility_importance_and_style_keys() {
        let theme = Theme::default();
        let info = describe(&theme, "md:hover:p-4!").unwrap();
        assert_eq!(info.variants, ["md", "hover"]);
        assert_eq!(info.utility, "p-4");
        assert!(info.important);
        assert_eq!(info.targets, [ClassTarget::Style(K::Padding)]);
        assert!(!info.reads_theme);
        let info = describe(&theme, "!mx-2").unwrap();
        assert!(info.important && info.utility == "mx-2");
        assert_eq!(info.targets, [ClassTarget::Style(K::MarginHorizontal)]);
        // `flex` sets the display and implies a row.
        let flex = describe(&theme, "flex").unwrap().targets;
        assert!(flex.contains(&ClassTarget::Style(K::Display)));
        assert!(flex.contains(&ClassTarget::Style(K::FlexDirection)));
    }

    #[test]
    fn parts_props_and_the_theme() {
        let theme = themed();
        let shadow = describe(&theme, "shadow-md").unwrap();
        assert!(
            shadow
                .targets
                .iter()
                .any(|t| matches!(t, ClassTarget::Part(_))),
            "{shadow:?}"
        );
        assert_eq!(
            describe(&theme, "whitespace-nowrap").unwrap().targets,
            [ClassTarget::Prop("noWrap")]
        );
        assert_eq!(
            describe(&theme, "space-x-4").unwrap().targets,
            [ClassTarget::Prop("spaceX")]
        );
        let primary = describe(&theme, "bg-primary").unwrap();
        assert!(primary.reads_theme);
        assert_eq!(primary.targets, [ClassTarget::Style(K::BackgroundColor)]);
        assert!(!describe(&theme, "bg-red-500").unwrap().reads_theme);
    }

    /// The tokens a class reads, by name: by its utility or by a variable;
    /// none for a class of no token.
    #[test]
    fn the_tokens_a_class_reads_by_name() {
        use crate::Tokens;
        let mut tokens = Tokens::default();
        tokens.set_color("primary", crate::color::rgb(0x111111));
        tokens.set_color("surface", crate::color::rgb(0xffffff));
        tokens.set_number("radius-card", 12.0);
        tokens.set_number("acme.space.md", 16.0);
        tokens.set_shadow("shadow-raised", [crate::BoxShadow::default()]);
        let mut theme = Theme::default();
        theme.set_tokens(&tokens);
        let read = |class: &str| describe(&theme, class).unwrap().tokens;
        assert_eq!(read("bg-primary"), ["primary"]);
        assert_eq!(read("md:hover:rounded-(--radius-card)"), ["radius-card"]);
        assert_eq!(read("border-x-primary/50"), ["primary"]);
        assert_eq!(read("shadow-(--shadow-raised)"), ["shadow-raised"]);
        assert_eq!(read("bg-(--surface)"), ["surface"]);
        assert_eq!(read("p-(--acme.space.md)"), ["acme.space.md"]);
        assert_eq!(
            super::describe_resolved(&theme, "p-(--acme.space.md)")
                .unwrap()
                .token_name
                .as_deref(),
            Some("acme.space.md")
        );
        assert!(read("p-4").is_empty());
        assert!(read("bg-red-500").is_empty());
    }

    #[test]
    fn rejected_tokens_have_no_description() {
        let theme = Theme::default();
        for token in ["nope-xyz", "p-", "zz:p-4", "bg-[notacolor]x"] {
            assert_eq!(describe(&theme, token), None, "{token}");
        }
        // Accepted, and nothing to set.
        assert!(describe(&theme, "group").unwrap().targets.is_empty());
        assert!(describe(&theme, "@container").unwrap().targets.is_empty());
        assert!(
            describe(&theme, "isolation-auto")
                .unwrap()
                .targets
                .is_empty()
        );
    }

    /// The utilities table (`utilities.rs`: its keywords and its prefixes)
    /// walked: every utility the parser accepts is described with what it
    /// sets.
    #[test]
    fn every_utility_the_parser_accepts_is_described() {
        let theme = themed();
        let keywords = super::super::utilities::KEYWORDS;
        let prefixes: Vec<&str> = super::super::utilities::PREFIXES
            .iter()
            .map(|(p, _)| *p)
            .collect();
        assert!(
            keywords.len() > 50 && prefixes.len() > 50,
            "{} {}",
            keywords.len(),
            prefixes.len()
        );
        let mut missing = Vec::new();
        let mut accepted = 0;
        let mut check = |utility: String| {
            if let Some(decls) = super::super::utilities::parse(&theme, &utility) {
                accepted += 1;
                // Described, with targets exactly when it declares something
                // (`transform`, `transform-gpu`: accepted, nothing to set).
                match describe(&theme, &utility) {
                    Some(info) if info.targets.is_empty() == decls.is_empty() => {}
                    other => missing.push(format!("{utility}: {decls:?} -> {other:?}")),
                }
            }
        };
        for &keyword in keywords {
            check(keyword.to_owned());
        }
        let samples = [
            "4",
            "2",
            "1",
            "0",
            "full",
            "auto",
            "none",
            "sm",
            "md",
            "red-500",
            "black",
            "[4px]",
            "[#ff0000]",
            "50",
            "x",
            "y",
            "1/2",
            "px",
        ];
        for prefix in prefixes {
            for sample in samples {
                check(format!("{prefix}-{sample}"));
            }
        }
        assert!(accepted > 200, "only {accepted} utilities accepted");
        assert!(
            missing.is_empty(),
            "accepted without a description: {missing:#?}"
        );
    }

    #[test]
    fn describe_resolved_reports_properties_and_values() {
        let theme = themed();
        let gap = super::describe_resolved(&theme, "gap-4").unwrap();
        assert_eq!(gap.properties, ["gap"]);
        assert_eq!(gap.resolved_px, Some(16.0));
        assert_eq!(gap.resolved_color, None);

        let bg = super::describe_resolved(&theme, "bg-red-500").unwrap();
        assert_eq!(bg.properties, ["backgroundColor"]);
        assert_eq!(bg.resolved_px, None);
        assert_eq!(bg.resolved_color, theme.color("red-500"));

        let rounded = super::describe_resolved(&theme, "rounded-lg").unwrap();
        assert_eq!(rounded.properties, ["borderRadius"]);
        assert_eq!(rounded.resolved_px, Some(8.0));

        let opacity = super::describe_resolved(&theme, "opacity-50").unwrap();
        assert_eq!(opacity.properties, ["opacity"]);
        assert_eq!(opacity.resolved_number, Some(0.5));
    }
}

//! The Rust types of resolved design tokens, their canonical JSON
//! serialization, and their TypeScript types: the one mapping used by
//! [`crate::Token`], [`crate::TokenKey`], and [`crate::ResolvedTokens::get_as`].
//!
//! | Value kind | Rust type |
//! | --- | --- |
//! | color | [`Hsla`] |
//! | number | `f32` (points, or unitless) |
//! | font | `Arc<str>` (the whole family list) |
//! | string | `String` |
//! | boolean | `bool` |
//! | duration | [`Duration`] |
//! | easing | [`CubicBezier`] |
//! | typography | [`Typography`] |
//! | shadow | `Arc<[BoxShadow]>` |
//! | gradient | [`Gradient`] |
//! | blur | [`Blur`] |
//! | border | [`Border`] |
//! | transition | [`TransitionToken`] |

use std::{sync::Arc, time::Duration};

use crate::{
    Color, JsonValue,
    color::Hsla,
    effects::GradientKind,
    geometry::{DefiniteLength, Points},
    style::{BorderStyle, LineHeight},
    tokens::{CubicBezier, Token, TokenKind},
};

/// The TypeScript type of a resolved value of `kind` as TS reads it
/// (`token()`, `tokens.get`).
pub fn token_ts_type(kind: TokenKind) -> &'static str {
    macro_rules! duration {
        () => {
            "`${number}ms`"
        };
    }
    macro_rules! easing {
        () => {
            "[number, number, number, number] | \"linear\" | \"ease\" | \"ease-in\" | \"ease-out\" | \"ease-in-out\""
        };
    }
    match kind {
        TokenKind::Number => "number",
        TokenKind::Boolean => "boolean",
        TokenKind::Duration => duration!(),
        TokenKind::Easing => easing!(),
        TokenKind::Typography => {
            "{ fontFamily?: string; fontSize: number; fontWeight?: number; lineHeight?: `${number}` | `${number}px`; letterSpacing?: number; fontFeatureSettings?: string }"
        }
        TokenKind::Shadow => {
            "{ color: string; x?: number; y?: number; blur?: number; spread?: number; inset?: boolean }[]"
        }
        TokenKind::Gradient => {
            "{ type: \"linear\" | \"radial\" | \"conic\"; angle?: number; stops: { color: string; position?: number }[] }"
        }
        TokenKind::Blur => "{ type: \"layer\" | \"background\"; radius: number }",
        TokenKind::Border => {
            "{ color: string; width: number; style: \"solid\" | \"dashed\" | \"dotted\" }"
        }
        TokenKind::Transition => concat!(
            "{ duration: ",
            duration!(),
            "; delay?: ",
            duration!(),
            "; easing?: ",
            easing!(),
            " }"
        ),
        TokenKind::Color | TokenKind::Font | TokenKind::String => "string",
    }
}

/// A text style as one token (`typography`): its font size with its font
/// family, line height, letter spacing and weight.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Typography {
    /// The font family (a CSS family list), when it sets one.
    pub font_family: Option<Arc<str>>,
    /// The font size.
    pub size: Points,
    /// The line height: a multiple of the font size
    /// ([`LineHeight::Multiple`]) or points ([`LineHeight::Points`]).
    pub line_height: Option<LineHeight>,
    /// The letter spacing.
    pub letter_spacing: Option<Points>,
    /// The font weight (`1`…`1000`).
    pub font_weight: Option<f32>,
    /// OpenType font feature settings (CSS `font-feature-settings`), when set.
    pub font_feature_settings: Option<Arc<str>>,
}

impl Typography {
    /// A text style of this size and nothing else.
    pub fn new(size: impl Into<Points>) -> Self {
        Self {
            size: size.into(),
            ..Self::default()
        }
    }

    /// With this font family.
    #[must_use]
    pub fn with_font_family(mut self, family: impl Into<Arc<str>>) -> Self {
        self.font_family = Some(family.into());
        self
    }

    /// With this line height.
    #[must_use]
    pub fn with_line_height(mut self, line_height: LineHeight) -> Self {
        self.line_height = Some(line_height);
        self
    }

    /// With this letter spacing.
    #[must_use]
    pub fn with_letter_spacing(mut self, spacing: impl Into<Points>) -> Self {
        self.letter_spacing = Some(spacing.into());
        self
    }

    /// With this font weight.
    #[must_use]
    pub fn with_font_weight(mut self, weight: f32) -> Self {
        self.font_weight = Some(weight);
        self
    }

    /// With these OpenType font feature settings.
    #[must_use]
    pub fn with_font_feature_settings(mut self, settings: impl Into<Arc<str>>) -> Self {
        self.font_feature_settings = Some(settings.into());
        self
    }
}

/// What a [`Blur`] blurs.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum BlurKind {
    /// The view itself (`layer`).
    #[default]
    Layer,
    /// What is behind the view (`background`).
    Background,
}

/// A blur token: what it blurs and its radius.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Blur {
    /// What it blurs.
    pub kind: BlurKind,
    /// The radius.
    pub radius: Points,
}

impl Blur {
    /// A blur of this kind and radius.
    pub fn new(kind: BlurKind, radius: impl Into<Points>) -> Self {
        Self {
            kind,
            radius: radius.into(),
        }
    }
}

/// A border token: its color, width and style.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Border {
    /// The color.
    pub color: Hsla,
    /// The width.
    pub width: Points,
    /// The line style.
    pub style: BorderStyle,
}

impl Border {
    /// A border of this color, width and style.
    pub fn new(color: impl Into<Hsla>, width: impl Into<Points>, style: BorderStyle) -> Self {
        Self {
            color: color.into(),
            width: width.into(),
            style,
        }
    }
}

/// A transition token: its duration, delay and easing. A theme's value,
/// not a style's transition ([`crate::effects::Transition`]).
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TransitionToken {
    /// How long it runs.
    pub duration: Duration,
    /// How long it waits first.
    pub delay: Duration,
    /// Its curve.
    pub easing: CubicBezier,
}

impl TransitionToken {
    /// A transition of this duration, no delay and CSS's `ease`.
    pub fn new(duration: Duration) -> Self {
        Self {
            duration,
            delay: Duration::ZERO,
            easing: CubicBezier::EASE,
        }
    }

    /// With this delay.
    #[must_use]
    pub fn with_delay(mut self, delay: Duration) -> Self {
        self.delay = delay;
        self
    }

    /// With this easing.
    #[must_use]
    pub fn with_easing(mut self, easing: CubicBezier) -> Self {
        self.easing = easing;
        self
    }
}

impl Default for TransitionToken {
    fn default() -> Self {
        Self::new(Duration::ZERO)
    }
}

/// `d` in milliseconds.
#[doc(hidden)]
pub fn millis(d: Duration) -> f64 {
    d.as_nanos() as f64 / 1e6
}

/// `v` as the shortest decimal that reads back as it (`0.1`, not the
/// widening `0.10000000149011612`).
fn decimal(v: f32) -> f64 {
    v.to_string().parse().unwrap_or(f64::from(v))
}

/// An angle of `v` degrees, rounded to a ten-thousandth of a degree.
fn degrees(v: f32) -> f64 {
    (f64::from(v) * 1e4).round() / 1e4
}

fn color_hex(color: Color) -> String {
    let c = color.to_srgb_u32();
    let (r, g, b, a) = ((c >> 24) as u8, (c >> 16) as u8, (c >> 8) as u8, c as u8);
    if a == 255 {
        format!("#{r:02x}{g:02x}{b:02x}")
    } else {
        format!("#{r:02x}{g:02x}{b:02x}{a:02x}")
    }
}

fn duration_str(d: Duration) -> String {
    let ms = millis(d);
    if ms.fract() == 0.0 && ms.is_finite() {
        format!("{}ms", ms as u64)
    } else {
        format!("{ms}ms")
    }
}

fn json_number(n: f64) -> JsonValue {
    if n.fract() == 0.0 && n.is_finite() && n >= i64::MIN as f64 && n <= i64::MAX as f64 {
        JsonValue::from(n as i64)
    } else {
        serde_json::Number::from_f64(n)
            .map(JsonValue::Number)
            .unwrap_or(JsonValue::Null)
    }
}

/// Serializes `token` into canonical JSON for JS/TS consumers.
pub(crate) fn token_to_json(token: &Token) -> JsonValue {
    match token {
        Token::Color(c) => JsonValue::String(color_hex(Color::from(*c))),
        Token::Number(n) => json_number(decimal(*n)),
        Token::Font(f) => JsonValue::String(f.to_string()),
        Token::String(s) => JsonValue::String(s.clone()),
        Token::Boolean(b) => JsonValue::Bool(*b),
        Token::Duration(d) => JsonValue::String(duration_str(*d)),
        Token::Easing(e) => {
            let [a, b, c, d] = e.0;
            JsonValue::Array(vec![
                json_number(decimal(a)),
                json_number(decimal(b)),
                json_number(decimal(c)),
                json_number(decimal(d)),
            ])
        }
        Token::Typography(t) => {
            let mut out = serde_json::Map::new();
            if let Some(family) = &t.font_family {
                out.insert("fontFamily".into(), JsonValue::String(family.to_string()));
            }
            out.insert("fontSize".into(), json_number(decimal(t.size.0)));
            if let Some(weight) = t.font_weight {
                out.insert("fontWeight".into(), json_number(decimal(weight)));
            }
            match t.line_height {
                Some(LineHeight::Multiple(m)) => {
                    let v = decimal(m);
                    let text = if v.fract() == 0.0 {
                        format!("{}", v as i64)
                    } else {
                        v.to_string()
                    };
                    out.insert("lineHeight".into(), JsonValue::String(text));
                }
                Some(LineHeight::Points(p)) => {
                    let v = decimal(p.0);
                    let text = if v.fract() == 0.0 {
                        format!("{}px", v as i64)
                    } else {
                        format!("{v}px")
                    };
                    out.insert("lineHeight".into(), JsonValue::String(text));
                }
                _ => {}
            }
            if let Some(spacing) = t.letter_spacing {
                out.insert("letterSpacing".into(), json_number(decimal(spacing.0)));
            }
            if let Some(features) = &t.font_feature_settings {
                out.insert(
                    "fontFeatureSettings".into(),
                    JsonValue::String(features.to_string()),
                );
            }
            JsonValue::Object(out)
        }
        Token::Shadow(layers) => JsonValue::Array(
            layers
                .iter()
                .map(|l| {
                    let mut out = serde_json::Map::new();
                    out.insert("color".into(), JsonValue::String(color_hex(l.color)));
                    if l.offset_x.0 != 0.0 {
                        out.insert("x".into(), json_number(decimal(l.offset_x.0)));
                    }
                    if l.offset_y.0 != 0.0 {
                        out.insert("y".into(), json_number(decimal(l.offset_y.0)));
                    }
                    if l.blur.0 != 0.0 {
                        out.insert("blur".into(), json_number(decimal(l.blur.0)));
                    }
                    if l.spread.0 != 0.0 {
                        out.insert("spread".into(), json_number(decimal(l.spread.0)));
                    }
                    if l.inset {
                        out.insert("inset".into(), JsonValue::Bool(true));
                    }
                    JsonValue::Object(out)
                })
                .collect(),
        ),
        Token::Gradient(g) => {
            let mut out = serde_json::Map::new();
            match g.kind {
                GradientKind::Linear { angle } => {
                    out.insert("type".into(), JsonValue::String("linear".into()));
                    let deg = degrees(angle.to_degrees());
                    if deg != 180.0 {
                        out.insert("angle".into(), json_number(deg));
                    }
                }
                GradientKind::LinearCorner { .. } => {
                    out.insert("type".into(), JsonValue::String("linear".into()));
                }
                GradientKind::Radial { .. } => {
                    out.insert("type".into(), JsonValue::String("radial".into()));
                }
                GradientKind::Conic { from, .. } => {
                    out.insert("type".into(), JsonValue::String("conic".into()));
                    let deg = degrees(from.to_degrees());
                    if deg != 0.0 {
                        out.insert("angle".into(), json_number(deg));
                    }
                }
            }
            let stops = g
                .stops
                .iter()
                .map(|stop| {
                    let mut s = serde_json::Map::new();
                    s.insert("color".into(), JsonValue::String(color_hex(stop.color)));
                    if let Some(DefiniteLength::Fraction(p)) = stop.position {
                        s.insert("position".into(), json_number(decimal(p.0)));
                    }
                    JsonValue::Object(s)
                })
                .collect();
            out.insert("stops".into(), JsonValue::Array(stops));
            JsonValue::Object(out)
        }
        Token::Blur(b) => {
            let mut out = serde_json::Map::new();
            out.insert(
                "type".into(),
                JsonValue::String(
                    match b.kind {
                        BlurKind::Layer => "layer",
                        BlurKind::Background => "background",
                    }
                    .into(),
                ),
            );
            out.insert("radius".into(), json_number(decimal(b.radius.0)));
            JsonValue::Object(out)
        }
        Token::Border(b) => {
            let mut out = serde_json::Map::new();
            out.insert(
                "color".into(),
                JsonValue::String(color_hex(Color::from(b.color))),
            );
            out.insert("width".into(), json_number(decimal(b.width.0)));
            out.insert(
                "style".into(),
                JsonValue::String(
                    match b.style {
                        BorderStyle::Solid => "solid",
                        BorderStyle::Dashed => "dashed",
                        BorderStyle::Dotted => "dotted",
                    }
                    .into(),
                ),
            );
            JsonValue::Object(out)
        }
        Token::Transition(t) => {
            let mut out = serde_json::Map::new();
            out.insert(
                "duration".into(),
                JsonValue::String(duration_str(t.duration)),
            );
            if !t.delay.is_zero() {
                out.insert("delay".into(), JsonValue::String(duration_str(t.delay)));
            }
            if t.easing != CubicBezier::EASE {
                out.insert("easing".into(), token_to_json(&Token::Easing(t.easing)));
            }
            JsonValue::Object(out)
        }
    }
}

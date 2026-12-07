//! Flat resolved design token store: concrete values keyed by exact DTCG
//! dot-path (`theme.colors.surfaces.app`, `tinto.components.button.primary.bg`,
//! `tinto.nodeeditor.node.bg`).
//!
//! `nsh-core` knows nothing about DTCG documents, JSON parsing, aliases,
//! modifiers, or expressions. An app's theme service resolves its DTCG theme
//! into an immutable [`Arc<ResolvedTokens>`] and installs it via [`set_tokens`]
//! (and registers a [`ScopeTokenResolver`] via [`set_scope_token_resolver`] for
//! `<ThemeScope modifiers={...}>`).
//!
//! Tailwind classes read tokens directly via `(--<exact.dtcg.path>)`
//! (`tailwind/theme.rs`), TS reads them with `nsh`'s `token()`, and Rust
//! components read them with [`tokens`], [`super::token`], [`super::TokenKey`],
//! and look providers ([`super::use_look_provider`]).

use std::{sync::Arc, time::Duration};

use rustc_hash::FxHashMap;

use super::{Blur, Border, TransitionToken, Typography};
pub use super::{
    ambient::{set_tokens, tokens},
    theme_scope::{ScopeTokenResolver, set_scope_token_resolver},
};
use crate::{BoxShadow, color::Hsla, effects::Gradient};

/// The app's default font family's token: Tailwind's `--font-sans`.
pub const FONT_SANS: &str = "font-sans";

/// The monospaced font family's token: Tailwind's `--font-mono`.
pub const FONT_MONO: &str = "font-mono";

/// Value kind of a resolved [`Token`].
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum TokenKind {
    /// A color (`Hsla`).
    Color,
    /// A number: a length in points, or a unitless quantity (`f32`).
    Number,
    /// A font family list (`Arc<str>`).
    Font,
    /// A string (`String`).
    String,
    /// A boolean (`bool`).
    Boolean,
    /// A duration (`Duration`).
    Duration,
    /// A cubic Bézier easing curve (`CubicBezier`).
    Easing,
    /// A typography composite (`Typography`).
    Typography,
    /// Box shadow layers (`Arc<[BoxShadow]>`).
    Shadow,
    /// A gradient (`Gradient`).
    Gradient,
    /// A layer or background blur (`Blur`).
    Blur,
    /// A border composite (`Border`).
    Border,
    /// A transition composite (`TransitionToken`).
    Transition,
}

impl TokenKind {
    /// Every [`TokenKind`] variant, in canonical order.
    pub const ALL: &[TokenKind] = &[
        TokenKind::Color,
        TokenKind::Number,
        TokenKind::Font,
        TokenKind::String,
        TokenKind::Boolean,
        TokenKind::Duration,
        TokenKind::Easing,
        TokenKind::Typography,
        TokenKind::Shadow,
        TokenKind::Gradient,
        TokenKind::Blur,
        TokenKind::Border,
        TokenKind::Transition,
    ];

    /// Lowercase canonical kind name (`"color"`, `"number"`, etc.).
    pub const fn name(self) -> &'static str {
        match self {
            TokenKind::Color => "color",
            TokenKind::Number => "number",
            TokenKind::Font => "font",
            TokenKind::String => "string",
            TokenKind::Boolean => "boolean",
            TokenKind::Duration => "duration",
            TokenKind::Easing => "easing",
            TokenKind::Typography => "typography",
            TokenKind::Shadow => "shadow",
            TokenKind::Gradient => "gradient",
            TokenKind::Blur => "blur",
            TokenKind::Border => "border",
            TokenKind::Transition => "transition",
        }
    }
}

/// A concrete resolved design token value.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum Token {
    /// A color.
    Color(Hsla),
    /// A number: a length in points, or a unitless quantity.
    Number(f32),
    /// A font family list, whole.
    Font(Arc<str>),
    /// A string.
    String(String),
    /// A boolean.
    Boolean(bool),
    /// A duration.
    Duration(Duration),
    /// An easing curve.
    Easing(CubicBezier),
    /// A text style.
    Typography(Typography),
    /// Box shadows, the first on top.
    Shadow(Arc<[BoxShadow]>),
    /// A gradient.
    Gradient(Gradient),
    /// A blur.
    Blur(Blur),
    /// A border.
    Border(Border),
    /// A transition.
    Transition(TransitionToken),
}

impl Token {
    /// Its value kind.
    pub fn kind(&self) -> TokenKind {
        match self {
            Token::Color(_) => TokenKind::Color,
            Token::Number(_) => TokenKind::Number,
            Token::Font(_) => TokenKind::Font,
            Token::String(_) => TokenKind::String,
            Token::Boolean(_) => TokenKind::Boolean,
            Token::Duration(_) => TokenKind::Duration,
            Token::Easing(_) => TokenKind::Easing,
            Token::Typography(_) => TokenKind::Typography,
            Token::Shadow(_) => TokenKind::Shadow,
            Token::Gradient(_) => TokenKind::Gradient,
            Token::Blur(_) => TokenKind::Blur,
            Token::Border(_) => TokenKind::Border,
            Token::Transition(_) => TokenKind::Transition,
        }
    }

    /// Its value in canonical JSON form as TS's `token()` and `tokens.get`
    /// return it: a color as `#rrggbb` (`#rrggbbaa` below full opacity), a
    /// number, a font family, a string, a boolean, a duration as `<n>ms`, an
    /// easing as `[x1, y1, x2, y2]`, and compounds as objects (a shadow as an
    /// array of layers) with default fields omitted.
    ///
    /// ```
    /// use nsh_core::{color::rgb, element::Token};
    ///
    /// let token = Token::Color(rgb(0x3e63dd).into());
    /// assert_eq!(token.to_json(), serde_json::json!("#3e63dd"));
    /// assert_eq!(Token::Number(12.5).to_json(), serde_json::json!(12.5));
    /// ```
    pub fn to_json(&self) -> crate::JsonValue {
        super::theme_values::token_to_json(self)
    }
}

/// An easing curve: a cubic Bézier `x1, y1, x2, y2`, as CSS's
/// `cubic-bezier()` and a transition's easing ([`crate::effects::Transition`]).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CubicBezier(pub [f32; 4]);

impl CubicBezier {
    /// CSS `linear`.
    pub const LINEAR: CubicBezier = CubicBezier([0.0, 0.0, 1.0, 1.0]);
    /// CSS `ease`.
    pub const EASE: CubicBezier = CubicBezier([0.25, 0.1, 0.25, 1.0]);
    /// CSS `ease-in`.
    pub const EASE_IN: CubicBezier = CubicBezier([0.42, 0.0, 1.0, 1.0]);
    /// CSS `ease-out`.
    pub const EASE_OUT: CubicBezier = CubicBezier([0.0, 0.0, 0.58, 1.0]);
    /// CSS `ease-in-out`.
    pub const EASE_IN_OUT: CubicBezier = CubicBezier([0.42, 0.0, 0.58, 1.0]);

    /// A CSS easing: `linear`, `ease`, `ease-in`, `ease-out`, `ease-in-out`
    /// or `cubic-bezier(x1, y1, x2, y2)` (`x1` and `x2` in `0..=1`).
    pub fn parse(css: &str) -> Option<CubicBezier> {
        let css = css.trim();
        Some(match css {
            "linear" => Self::LINEAR,
            "ease" => Self::EASE,
            "ease-in" => Self::EASE_IN,
            "ease-out" => Self::EASE_OUT,
            "ease-in-out" => Self::EASE_IN_OUT,
            _ => {
                let args = css.strip_prefix("cubic-bezier(")?.strip_suffix(')')?;
                let n: Vec<f32> = args
                    .split(',')
                    .map(|a| a.trim().parse::<f32>().ok().filter(|n| n.is_finite()))
                    .collect::<Option<_>>()?;
                let [x1, y1, x2, y2] = n.as_slice() else {
                    return None;
                };
                if !(0.0..=1.0).contains(x1) || !(0.0..=1.0).contains(x2) {
                    return None;
                }
                CubicBezier([*x1, *y1, *x2, *y2])
            }
        })
    }

    /// As CSS writes it: `cubic-bezier(x1, y1, x2, y2)`.
    pub fn css(self) -> String {
        let [a, b, c, d] = self.0;
        format!("cubic-bezier({a}, {b}, {c}, {d})")
    }
}

/// Immutable flat resolved token map keyed by exact DTCG dot-path
/// (e.g. `"theme.colors.surfaces.app"`, `"tinto.components.button.primary.bg"`,
/// `"tinto.nodeeditor.node.bg"`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ResolvedTokens {
    values: FxHashMap<Box<str>, Token>,
}

/// Compatibility type alias for [`ResolvedTokens`].
pub type Tokens = ResolvedTokens;

impl ResolvedTokens {
    /// Creates an empty token map.
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a token map from an existing map of paths to concrete tokens.
    pub fn from_map(values: FxHashMap<Box<str>, Token>) -> Self {
        Self { values }
    }

    /// Inserts or replaces the token at `path`.
    pub fn insert(&mut self, path: impl Into<Box<str>>, value: Token) {
        self.values.insert(path.into(), value);
    }

    /// Removes the token at `path`, returning its previous value if any.
    pub fn remove(&mut self, path: &str) -> Option<Token> {
        self.values.remove(path)
    }

    /// The token at `path`, borrowed.
    pub fn get(&self, path: &str) -> Option<&Token> {
        self.values.get(path)
    }

    /// The color at `path`.
    pub fn color(&self, path: &str) -> Option<Hsla> {
        match self.values.get(path)? {
            Token::Color(c) => Some(*c),
            _ => None,
        }
    }

    /// The number at `path`.
    pub fn number(&self, path: &str) -> Option<f32> {
        match self.values.get(path)? {
            Token::Number(n) => Some(*n),
            _ => None,
        }
    }

    /// The font family at `path` ([`FONT_SANS`], [`FONT_MONO`], ...).
    pub fn font(&self, path: &str) -> Option<&Arc<str>> {
        match self.values.get(path)? {
            Token::Font(f) => Some(f),
            _ => None,
        }
    }

    /// The string at `path`.
    pub fn string(&self, path: &str) -> Option<&str> {
        match self.values.get(path)? {
            Token::String(s) => Some(s),
            _ => None,
        }
    }

    /// The boolean at `path`.
    pub fn boolean(&self, path: &str) -> Option<bool> {
        match self.values.get(path)? {
            Token::Boolean(b) => Some(*b),
            _ => None,
        }
    }

    /// The duration at `path`.
    pub fn duration(&self, path: &str) -> Option<Duration> {
        match self.values.get(path)? {
            Token::Duration(d) => Some(*d),
            _ => None,
        }
    }

    /// The easing curve at `path`.
    pub fn easing(&self, path: &str) -> Option<CubicBezier> {
        match self.values.get(path)? {
            Token::Easing(e) => Some(*e),
            _ => None,
        }
    }

    /// The typography composite at `path`.
    pub fn typography(&self, path: &str) -> Option<&Typography> {
        match self.values.get(path)? {
            Token::Typography(t) => Some(t),
            _ => None,
        }
    }

    /// The box shadow layers at `path`.
    pub fn shadow(&self, path: &str) -> Option<&Arc<[BoxShadow]>> {
        match self.values.get(path)? {
            Token::Shadow(s) => Some(s),
            _ => None,
        }
    }

    /// The gradient at `path`.
    pub fn gradient(&self, path: &str) -> Option<&Gradient> {
        match self.values.get(path)? {
            Token::Gradient(g) => Some(g),
            _ => None,
        }
    }

    /// The blur at `path`.
    pub fn blur(&self, path: &str) -> Option<&Blur> {
        match self.values.get(path)? {
            Token::Blur(b) => Some(b),
            _ => None,
        }
    }

    /// The border at `path`.
    pub fn border(&self, path: &str) -> Option<&Border> {
        match self.values.get(path)? {
            Token::Border(b) => Some(b),
            _ => None,
        }
    }

    /// The transition at `path`.
    pub fn transition(&self, path: &str) -> Option<&TransitionToken> {
        match self.values.get(path)? {
            Token::Transition(t) => Some(t),
            _ => None,
        }
    }

    /// Iterates over every `(path, token)` pair in arbitrary order.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &Token)> {
        self.values.iter().map(|(path, token)| (&**path, token))
    }

    /// Number of tokens in the map.
    pub fn len(&self) -> usize {
        self.values.len()
    }

    /// Whether the map contains no tokens.
    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }

    /// The value kind of the token at `path`.
    pub fn kind_of(&self, path: &str) -> Option<TokenKind> {
        self.values.get(path).map(Token::kind)
    }

    /// Every token path in the map, in arbitrary order.
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.values.keys().map(|path| &**path)
    }

    /// Token `path`'s value in canonical JSON form ([`Token::to_json`]).
    pub fn json(&self, path: &str) -> Option<crate::JsonValue> {
        self.values.get(path).map(Token::to_json)
    }

    /// Whether the app has resolved tokens installed (non-empty token map).
    pub fn is_themed(&self) -> bool {
        !self.values.is_empty()
    }

    /// Returns the paths whose values were added, removed, or changed between
    /// `self` and `other`.
    pub(crate) fn changed_keys(&self, other: &ResolvedTokens) -> Vec<String> {
        let mut changed = Vec::new();
        for (path, value) in &self.values {
            if other.values.get(path) != Some(value) {
                changed.push(path.to_string());
            }
        }
        for path in other.values.keys() {
            if !self.values.contains_key(path) {
                changed.push(path.to_string());
            }
        }
        changed
    }
}

/// Test-only shorthand mutators for constructing [`ResolvedTokens`] fixtures.
#[cfg(test)]
impl ResolvedTokens {
    pub(crate) fn set_color(&mut self, path: &str, color: impl Into<super::AdaptiveColor>) {
        self.insert(path, Token::Color(color.into().light));
    }

    pub(crate) fn set_number(&mut self, path: &str, value: f32) {
        self.insert(path, Token::Number(value));
    }

    pub(crate) fn set_font(&mut self, path: &str, family: impl Into<Arc<str>>) {
        self.insert(path, Token::Font(family.into()));
    }

    pub(crate) fn set_shadow(&mut self, path: &str, layers: impl Into<super::AdaptiveShadow>) {
        self.insert(path, Token::Shadow(layers.into().light));
    }

    pub(crate) fn set_gradient(
        &mut self,
        path: &str,
        gradient: impl Into<super::AdaptiveGradient>,
    ) {
        match gradient.into().light.first() {
            Some(g) => self.insert(path, Token::Gradient(g.clone())),
            None => {
                self.remove(path);
            }
        }
    }

    pub(crate) fn set_easing(&mut self, path: &str, value: CubicBezier) {
        self.insert(path, Token::Easing(value));
    }

    pub(crate) fn set_typography(&mut self, path: &str, value: Typography) {
        self.insert(path, Token::Typography(value));
    }

    /// `self` with the tokens of `base` it does not have, its own winning.
    pub(crate) fn over(&self, base: &ResolvedTokens) -> ResolvedTokens {
        let mut out = base.clone();
        for (path, token) in &self.values {
            out.values.insert(path.clone(), token.clone());
        }
        out
    }
}

/// Sample tokens for core tests.
#[cfg(test)]
pub(crate) fn sample() -> ResolvedTokens {
    let mut tokens = ResolvedTokens::new();
    for (key, value) in SAMPLE_COLORS {
        tokens.set_color(key, crate::color::rgb(*value));
    }
    for (key, n) in [
        ("radius", 12.0),
        ("radius-panel", 16.0),
        ("body-size", 16.0),
    ] {
        tokens.set_number(key, n);
    }
    tokens
}

#[cfg(test)]
const SAMPLE_COLORS: &[(&str, u32)] = &[
    ("background", 0xffffff),
    ("foreground", 0x0a0a0a),
    ("border", 0xe5e5e5),
    ("ring", 0xa3a3a3),
    ("muted", 0xf5f5f5),
    ("muted-foreground", 0x737373),
    ("accent", 0xf5f5f5),
    ("primary", 0x171717),
    ("primary-active", 0x0a0a0a),
    ("primary-foreground", 0xfafafa),
    ("popover", 0xffffff),
    ("popover-foreground", 0x0a0a0a),
];

#[cfg(test)]
mod resolved_tokens_tests {
    use super::*;
    use crate::{
        color::rgb,
        element::{BlurKind, Runtime, computed, create_root},
        geometry::px,
        style::BorderStyle,
    };

    #[test]
    fn resolved_tokens_stores_and_reads_all_token_kinds() {
        let mut map = ResolvedTokens::new();
        assert!(map.is_empty());
        assert_eq!(map.len(), 0);

        let bg: Hsla = rgb(0x112233).into();
        let typography = Typography::new(px(14.0))
            .with_font_family("Inter")
            .with_font_weight(500.0);
        let blur = Blur::new(BlurKind::Background, px(12.0));
        let border = Border::new(bg, px(1.0), BorderStyle::Solid);
        let transition = TransitionToken::new(Duration::from_millis(150))
            .with_delay(Duration::from_millis(25))
            .with_easing(CubicBezier::EASE_OUT);

        map.insert("theme.colors.surfaces.app", Token::Color(bg));
        map.insert("platform.density.gap", Token::Number(8.0));
        map.insert("theme.fonts.sans", Token::Font(Arc::from("Inter")));
        map.insert("theme.meta.name", Token::String("Tinto".into()));
        map.insert("theme.flags.compact", Token::Boolean(true));
        map.insert(
            "theme.motion.fast",
            Token::Duration(Duration::from_millis(120)),
        );
        map.insert("theme.motion.ease", Token::Easing(CubicBezier::EASE_IN_OUT));
        map.insert(
            "theme.styles.text.body",
            Token::Typography(typography.clone()),
        );
        map.insert("theme.styles.bgBlur.panel", Token::Blur(blur));
        map.insert("theme.styles.border.card", Token::Border(border));
        map.insert("theme.motion.default", Token::Transition(transition));

        assert_eq!(map.len(), 11);
        assert!(!map.is_empty());
        assert!(map.is_themed());
        assert_eq!(map.color("theme.colors.surfaces.app"), Some(bg));
        assert_eq!(map.number("platform.density.gap"), Some(8.0));
        assert_eq!(map.font("theme.fonts.sans").map(|s| &**s), Some("Inter"));
        assert_eq!(map.string("theme.meta.name"), Some("Tinto"));
        assert_eq!(map.boolean("theme.flags.compact"), Some(true));
        assert_eq!(
            map.duration("theme.motion.fast"),
            Some(Duration::from_millis(120))
        );
        assert_eq!(
            map.easing("theme.motion.ease"),
            Some(CubicBezier::EASE_IN_OUT)
        );
        assert_eq!(map.typography("theme.styles.text.body"), Some(&typography));
        assert_eq!(map.blur("theme.styles.bgBlur.panel"), Some(&blur));
        assert_eq!(map.border("theme.styles.border.card"), Some(&border));
        assert_eq!(map.transition("theme.motion.default"), Some(&transition));
        assert_eq!(
            map.kind_of("theme.colors.surfaces.app"),
            Some(TokenKind::Color)
        );
        assert_eq!(
            map.get("theme.colors.surfaces.app").map(Token::kind),
            Some(TokenKind::Color)
        );
    }

    #[test]
    fn set_tokens_notifies_reactive_readers_for_changed_paths_only() {
        let rt = Runtime::default();
        let _entered = rt.enter();

        let mut initial = ResolvedTokens::new();
        initial.insert(
            "theme.colors.surfaces.app",
            Token::Color(rgb(0xffffff).into()),
        );
        initial.insert("platform.density.gap", Token::Number(8.0));
        set_tokens(Arc::new(initial));

        let color_runs = std::rc::Rc::new(std::cell::Cell::new(0usize));
        let gap_runs = std::rc::Rc::new(std::cell::Cell::new(0usize));
        let color_runs_c = color_runs.clone();
        let gap_runs_c = gap_runs.clone();

        let (_owner, (color_memo, gap_memo)) = create_root(move || {
            let color_memo = computed(move || {
                color_runs_c.set(color_runs_c.get() + 1);
                crate::element::token("theme.colors.surfaces.app")
            });
            let gap_memo = computed(move || {
                gap_runs_c.set(gap_runs_c.get() + 1);
                crate::element::token("platform.density.gap")
            });
            (color_memo, gap_memo)
        });

        assert_eq!(color_memo.get(), Some(Token::Color(rgb(0xffffff).into())));
        assert_eq!(gap_memo.get(), Some(Token::Number(8.0)));
        assert_eq!(color_runs.get(), 1);
        assert_eq!(gap_runs.get(), 1);

        let mut next = ResolvedTokens::new();
        next.insert(
            "theme.colors.surfaces.app",
            Token::Color(rgb(0x111111).into()),
        );
        next.insert("platform.density.gap", Token::Number(8.0));
        set_tokens(Arc::new(next));

        assert_eq!(color_memo.get(), Some(Token::Color(rgb(0x111111).into())));
        assert_eq!(gap_memo.get(), Some(Token::Number(8.0)));
        assert_eq!(color_runs.get(), 2);
        assert_eq!(gap_runs.get(), 1);
    }
}

//! Design tokens: the values of the active theme document, resolved, by
//! name (`muted-foreground`, `radius-card`, `font-sans`). The core gives no
//! name a meaning but `font-sans`, the app's default font (as Tailwind's
//! `--font-sans` is a page's), and has none of its own: a theme document
//! declares them (`docs/dev/theme-format.md`), a UI set or the app brings it
//! ([`super::Registry::theme_document`], [`super::Root::theme`]).
//!
//! [`Tokens`] is one map, name → [`Token`], of one value per name, typed by
//! its declaration: a name decides nothing about a type. The core makes it
//! with `nsh_theme::resolve` once per change, never per read: the document's
//! values, the picked modifier contexts, the app's and the host's overrides
//! ([`super::Patch`]), references last.
//!
//! Tailwind classes name every token directly (`bg-muted`,
//! `rounded-(--radius)`; `tailwind/theme.rs`), TS reads them with `nsh`'s
//! `token()`, and Rust components with [`super::token`], typed keys
//! ([`super::TokenKey`]), and look providers ([`super::use_look_provider`]).

use std::{sync::Arc, time::Duration};

use nsh_theme::{Patch, Resolved, Selection, ThemeDocument, ValueType};
use rustc_hash::FxHashMap;

use super::{Blur, Border, TransitionToken, Typography};
use crate::{BoxShadow, color::Hsla, effects::Gradient};

/// The app's default font family's token: Tailwind's `--font-sans`.
pub const FONT_SANS: &str = "font-sans";

/// The monospaced font family's token: Tailwind's `--font-mono`.
pub const FONT_MONO: &str = "font-mono";

/// What a [`Tokens`] was resolved from: the active document, the selection
/// and the patches over it (the app's, the host's, outer scopes'), so a
/// [`super::ThemeScope`] resolves its subtree with the same stack.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ThemeLayers {
    pub(crate) document: Arc<ThemeDocument>,
    pub(crate) selection: Selection,
    pub(crate) patches: Vec<Arc<Patch>>,
}

impl ThemeLayers {
    /// The layers' patches as `resolve` takes them.
    pub(crate) fn patch_refs(&self) -> Vec<&Patch> {
        self.patches.iter().map(|p| &**p).collect()
    }
}

/// The design tokens: one resolved value per token name and the active
/// document's declarations ([`Tokens::kind_of`], [`Tokens::path_of`],
/// [`Tokens::names`]). The default has none.
#[derive(Debug, Clone, Default)]
pub struct Tokens {
    values: FxHashMap<Box<str>, Token>,
    /// What they were resolved from (`None`: made of values alone).
    layers: Option<Arc<ThemeLayers>>,
    /// What resolving the layers gave, shared with the core: each value in
    /// nsh-theme's form, which keeps what the typed values drop (an
    /// easing's keyword), for [`Tokens::json`]. Not compared: the values
    /// are made of it.
    resolved: Option<Arc<Resolved>>,
    /// Whether the app has a theme of its own ([`Tokens::is_themed`]): not
    /// a token, so not compared.
    themed: bool,
}

impl PartialEq for Tokens {
    fn eq(&self, other: &Self) -> bool {
        self.values == other.values
            && self.layers.as_ref().map(|l| &l.selection)
                == other.layers.as_ref().map(|l| &l.selection)
    }
}

/// A token's value: one variant per value type
/// ([`nsh_theme::ValueType`]), each in its Rust type
/// (`element/theme_values.rs`' table).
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
    /// Its value in the theme format's JSON form
    /// (`docs/dev/theme-format.md`, "Value types"; `nsh_theme::Value::to_json`)
    /// as this typed value holds it: a color as `#rrggbb` (`#rrggbbaa`
    /// below full opacity), a number, a font family, a string, a boolean, a
    /// duration as `<n>ms`, an easing as `[x1, y1, x2, y2]` (the typed
    /// value keeps no keyword), a compound as an object of its members (a
    /// shadow as an array of layers) with those at their default left out.
    /// A value is resolved: it holds no reference. TS's reads give
    /// [`Tokens::json`], which keeps the form the value was read in.
    ///
    /// ```
    /// use nsh_core::{color::rgb, element::Token};
    ///
    /// let token = Token::Color(rgb(0x3e63dd).into());
    /// assert_eq!(token.to_json(), serde_json::json!("#3e63dd"));
    /// assert_eq!(Token::Number(12.5).to_json(), serde_json::json!(12.5));
    /// ```
    pub fn to_json(&self) -> crate::JsonValue {
        super::theme_values::value_of(self).to_json()
    }

    /// Its value type.
    pub fn value_type(&self) -> ValueType {
        match self {
            Token::Color(_) => ValueType::Color,
            Token::Number(_) => ValueType::Number,
            Token::Font(_) => ValueType::Font,
            Token::String(_) => ValueType::String,
            Token::Boolean(_) => ValueType::Boolean,
            Token::Duration(_) => ValueType::Duration,
            Token::Easing(_) => ValueType::Easing,
            Token::Typography(_) => ValueType::Typography,
            Token::Shadow(_) => ValueType::Shadow,
            Token::Gradient(_) => ValueType::Gradient,
            Token::Blur(_) => ValueType::Blur,
            Token::Border(_) => ValueType::Border,
            Token::Transition(_) => ValueType::Transition,
        }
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

/// A modifier of the active theme document, as [`super::modifiers`] lists
/// it (TS's `modifiers()`, `ModifierAxis`).
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ModifierAxis {
    /// Its name (`brand`).
    pub name: Box<str>,
    /// Its contexts (`ocean`, `forest`), in the document's order.
    pub contexts: Vec<Box<str>>,
    /// The context picked when nothing else is.
    pub default: Box<str>,
    /// The context it shows: the one picked, else its default.
    pub selected: Box<str>,
}

impl Tokens {
    /// The tokens of `document` under `selection` and `patches` (a later
    /// patch winning), with references resolved: what the core draws with
    /// when that document is active. The diagnostics of resolving are
    /// returned, not logged.
    pub fn resolve(
        document: Arc<ThemeDocument>,
        selection: Selection,
        patches: Vec<Arc<Patch>>,
    ) -> (Tokens, Vec<nsh_theme::Diagnostic>) {
        let layers = Arc::new(ThemeLayers {
            document,
            selection,
            patches,
        });
        let (tokens, resolved) = Tokens::resolve_layers(layers);
        (tokens, resolved.diagnostics.clone())
    }

    /// Resolves `[Layer 1: module_defaults (base + module modifiers)]` →
    /// `[Layer 2: workspace base tokens & module overrides]` →
    /// `[Layer 3: workspace modifiers]`, wrapping [`nsh_theme::resolve_layered`].
    pub fn resolve_layered(
        module_defaults: &[&ThemeDocument],
        workspace: &ThemeDocument,
        selection: &std::collections::HashMap<String, String>,
        color_mode_hint: Option<(&str, &str, &str)>,
    ) -> (Tokens, Vec<nsh_theme::Diagnostic>) {
        let (resolved, diagnostics) =
            nsh_theme::resolve_layered(module_defaults, workspace, selection, color_mode_hint);
        let composed = Arc::new(ThemeDocument::compose_layered(
            module_defaults,
            workspace,
            selection,
            color_mode_hint,
        ));
        let mut sel = Selection::new();
        let mut keys: Vec<&String> = selection.keys().collect();
        keys.sort();
        for key in keys {
            if let Some(value) = selection.get(key) {
                sel.set(key.clone(), value.clone());
            }
        }
        let layers = Arc::new(ThemeLayers {
            document: composed,
            selection: sel,
            patches: Vec::new(),
        });
        let tokens = Tokens::from_resolved(&Arc::new(resolved), layers, None);
        (tokens, diagnostics)
    }

    /// The tokens of `layers`, and what resolving them gave.
    pub(crate) fn resolve_layers(layers: Arc<ThemeLayers>) -> (Tokens, Arc<Resolved>) {
        let resolved = Arc::new(nsh_theme::resolve(
            &layers.document,
            &layers.selection,
            &layers.patch_refs(),
        ));
        let tokens = Tokens::from_resolved(&resolved, layers, None);
        (tokens, resolved)
    }

    /// The tokens of `resolved`, made from `layers`. With `previous` (the
    /// tokens before and what changed since), only the changed names are
    /// converted; the others are taken from `previous`.
    pub(crate) fn from_resolved(
        resolved: &Arc<Resolved>,
        layers: Arc<ThemeLayers>,
        previous: Option<(&Tokens, &nsh_theme::Changes)>,
    ) -> Tokens {
        let values = match previous {
            Some((before, changes)) => {
                let mut values = before.values.clone();
                for name in &changes.tokens {
                    match resolved
                        .values
                        .get(name)
                        .and_then(super::theme_values::token_of)
                    {
                        Some(token) => {
                            values.insert(name.as_str().into(), token);
                        }
                        None => {
                            values.remove(name.as_str());
                        }
                    }
                }
                values
            }
            None => resolved
                .values
                .iter()
                .filter_map(|(name, value)| {
                    Some((name.into(), super::theme_values::token_of(value)?))
                })
                .collect(),
        };
        Tokens {
            values,
            layers: Some(layers),
            resolved: Some(resolved.clone()),
            themed: false,
        }
    }

    /// What they were resolved from.
    pub(crate) fn layers(&self) -> Option<&Arc<ThemeLayers>> {
        self.layers.as_ref()
    }

    /// The token named `name`.
    pub fn get(&self, name: &str) -> Option<Token> {
        self.values.get(name).cloned()
    }

    /// The token named `name`, borrowed.
    pub fn value(&self, name: &str) -> Option<&Token> {
        self.values.get(name)
    }

    /// Each token with its value, in no order.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &Token)> {
        self.values.iter().map(|(name, token)| (&**name, token))
    }

    /// The value type token `name` is declared with in the active
    /// document (made of values alone: its value's type).
    pub fn kind_of(&self, name: &str) -> Option<ValueType> {
        match self.document() {
            Some(document) => document.token(name).map(|t| t.value_type),
            None => self.values.get(name).map(Token::value_type),
        }
    }

    /// The path token `name` is declared at in the active document.
    pub fn path_of(&self, name: &str) -> Option<&str> {
        self.document()?.token(name)?.path.as_deref()
    }

    /// The doc token `name` is declared with in the active document.
    pub fn doc_of(&self, name: &str) -> Option<&str> {
        self.document()?.token(name)?.doc.as_deref()
    }

    /// The declared token at `path` in the active document.
    pub fn name_at(&self, path: &str) -> Option<&str> {
        self.document()?
            .tokens
            .iter()
            .find(|(_, token)| token.path.as_deref() == Some(path))
            .map(|(name, _)| name)
    }

    /// Each token's name: the active document's, in its order (made of
    /// values alone: theirs, in no order).
    pub fn names(&self) -> Box<dyn Iterator<Item = &str> + '_> {
        match self.document() {
            Some(document) => Box::new(document.tokens.keys()),
            None => Box::new(self.values.keys().map(|name| &**name)),
        }
    }

    /// Whether it has no token.
    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }

    /// The active document they were resolved from.
    pub fn document(&self) -> Option<&ThemeDocument> {
        self.layers.as_deref().map(|l| &*l.document)
    }

    /// The modifier contexts they were resolved with.
    pub fn selection(&self) -> Option<&Selection> {
        self.layers.as_deref().map(|l| &l.selection)
    }

    /// The context modifier `name` shows: the one picked, else its
    /// default. `None`: the active document has no such modifier.
    pub fn modifier(&self, name: &str) -> Option<&str> {
        let layers = self.layers.as_deref()?;
        let modifier = layers.document.modifiers.get(name)?;
        Some(
            layers
                .selection
                .get(name)
                .filter(|context| modifier.contexts.contains_key(context))
                .unwrap_or(modifier.default.as_str()),
        )
    }

    /// The active document's modifiers, each with its contexts, its
    /// default and the context it shows, in `resolutionOrder` (the order
    /// their contexts apply in).
    pub fn modifiers(&self) -> Vec<ModifierAxis> {
        let Some(document) = self.document() else {
            return Vec::new();
        };
        document
            .resolution_order
            .iter()
            .filter_map(|name| {
                let modifier = document.modifiers.get(name)?;
                Some(ModifierAxis {
                    name: name.as_str().into(),
                    contexts: modifier.contexts.keys().map(Into::into).collect(),
                    default: modifier.default.as_str().into(),
                    selected: self.modifier(name)?.into(),
                })
            })
            .collect()
    }

    /// The color named `name`.
    pub fn color(&self, name: &str) -> Option<Hsla> {
        match self.values.get(name)? {
            Token::Color(c) => Some(*c),
            _ => None,
        }
    }

    /// The number named `name`.
    pub fn number(&self, name: &str) -> Option<f32> {
        match self.values.get(name)? {
            Token::Number(n) => Some(*n),
            _ => None,
        }
    }

    /// The font family named `name` ([`FONT_SANS`], [`FONT_MONO`], ...).
    pub fn font(&self, name: &str) -> Option<&Arc<str>> {
        match self.values.get(name)? {
            Token::Font(f) => Some(f),
            _ => None,
        }
    }

    /// The string named `name`.
    pub fn string(&self, name: &str) -> Option<&str> {
        match self.values.get(name)? {
            Token::String(s) => Some(s),
            _ => None,
        }
    }

    /// The boolean named `name`.
    pub fn boolean(&self, name: &str) -> Option<bool> {
        match self.values.get(name)? {
            Token::Boolean(b) => Some(*b),
            _ => None,
        }
    }

    /// The duration named `name`.
    pub fn duration(&self, name: &str) -> Option<Duration> {
        match self.values.get(name)? {
            Token::Duration(d) => Some(*d),
            _ => None,
        }
    }

    /// The easing curve named `name`.
    pub fn easing(&self, name: &str) -> Option<CubicBezier> {
        match self.values.get(name)? {
            Token::Easing(e) => Some(*e),
            _ => None,
        }
    }

    /// The text style named `name`.
    pub fn typography(&self, name: &str) -> Option<&Typography> {
        match self.values.get(name)? {
            Token::Typography(t) => Some(t),
            _ => None,
        }
    }

    /// The box shadows named `name`.
    pub fn shadow(&self, name: &str) -> Option<&Arc<[BoxShadow]>> {
        match self.values.get(name)? {
            Token::Shadow(s) => Some(s),
            _ => None,
        }
    }

    /// The gradient named `name`.
    pub fn gradient(&self, name: &str) -> Option<&Gradient> {
        match self.values.get(name)? {
            Token::Gradient(g) => Some(g),
            _ => None,
        }
    }

    /// The blur named `name`.
    pub fn blur(&self, name: &str) -> Option<Blur> {
        match self.values.get(name)? {
            Token::Blur(b) => Some(*b),
            _ => None,
        }
    }

    /// The border named `name`.
    pub fn border(&self, name: &str) -> Option<Border> {
        match self.values.get(name)? {
            Token::Border(b) => Some(*b),
            _ => None,
        }
    }

    /// The transition named `name`.
    pub fn transition(&self, name: &str) -> Option<TransitionToken> {
        match self.values.get(name)? {
            Token::Transition(t) => Some(*t),
            _ => None,
        }
    }

    /// Token `name`'s value in the theme format's canonical JSON form
    /// (`docs/dev/theme-format.md`, "Value types"), as TS's `token()` and
    /// `tokens.get` give it on every script runtime: the value as the
    /// core resolved it (references resolved, a compound as an object of
    /// its members, those at their default left out), in the form it was
    /// read (an easing's keyword stays a keyword, a transition's easing
    /// too), from nsh-theme's resolved value; tokens made of values alone
    /// give their typed value's ([`Token::to_json`]). `None`: there is
    /// none.
    pub fn json(&self, name: &str) -> Option<crate::JsonValue> {
        let token = self.values.get(name)?;
        let resolved = self.resolved.as_deref().and_then(|r| r.values.get(name));
        Some(resolved.map_or_else(|| token.to_json(), nsh_theme::Value::to_json))
    }

    /// Whether the app is drawn with a theme of its own: a document of the
    /// app's or of a UI set (not only a fallback), or overrides. The core
    /// says so on the tokens it draws with, which the platforms get
    /// (`Command::Tokens`): their own controls take the theme's colors only
    /// then (iOS's and Android's alerts), and keep the system's for an app
    /// without one. `false` on tokens made elsewhere.
    pub fn is_themed(&self) -> bool {
        self.themed
    }

    /// Says whether the app has a theme of its own ([`Tokens::is_themed`]):
    /// the core does on the tokens it draws with, and a host's test or a
    /// tool does on tokens it resolved itself ([`Tokens::resolve`]).
    pub fn set_themed(&mut self, themed: bool) {
        self.themed = themed;
    }
}

/// Setting values directly: for the core's tests, which make tokens
/// without a document. A value given per appearance (`AdaptiveColor`,
/// `AdaptiveShadow`, `AdaptiveGradient`, as the tests written before the
/// theme format give them) sets its light value: a token has one.
#[cfg(test)]
impl Tokens {
    pub(crate) fn insert(&mut self, name: &str, token: Token) {
        // Values set by hand: their JSON is the typed values'.
        self.resolved = None;
        self.values.insert(name.into(), token);
    }

    pub(crate) fn remove_named(&mut self, name: &str) {
        self.resolved = None;
        self.values.remove(name);
    }

    pub(crate) fn set_color(&mut self, name: &str, color: impl Into<super::AdaptiveColor>) {
        self.insert(name, Token::Color(color.into().light));
    }

    /// `self` with the tokens of `base` it does not have, its own winning.
    pub(crate) fn over(&self, base: &Tokens) -> Tokens {
        let mut out = base.clone();
        for (name, token) in &self.values {
            out.values.insert(name.clone(), token.clone());
        }
        out
    }

    pub(crate) fn set_number(&mut self, name: &str, value: f32) {
        self.insert(name, Token::Number(value));
    }

    pub(crate) fn set_font(&mut self, name: &str, family: impl Into<Arc<str>>) {
        self.insert(name, Token::Font(family.into()));
    }

    pub(crate) fn set_shadow(&mut self, name: &str, layers: impl Into<super::AdaptiveShadow>) {
        self.insert(name, Token::Shadow(layers.into().light));
    }

    pub(crate) fn set_gradient(
        &mut self,
        name: &str,
        gradient: impl Into<super::AdaptiveGradient>,
    ) {
        match gradient.into().light.first() {
            Some(g) => self.insert(name, Token::Gradient(g.clone())),
            None => self.remove_named(name),
        }
    }

    pub(crate) fn set_easing(&mut self, name: &str, value: CubicBezier) {
        self.insert(name, Token::Easing(value));
    }

    pub(crate) fn set_typography(&mut self, name: &str, value: Typography) {
        self.insert(name, Token::Typography(value));
    }

    /// A patch of these tokens' values: how a test overrides.
    pub(crate) fn to_patch(&self) -> Patch {
        let mut patch = Patch::new();
        let mut names: Vec<&str> = self.values.keys().map(|n| &**n).collect();
        names.sort_unstable();
        for name in names {
            patch.set(name, &super::theme_values::value_of(&self.values[name]));
        }
        patch
    }

    /// A theme document that declares each of these tokens with its value:
    /// how a test hands values to a core.
    pub(crate) fn to_document(&self) -> ThemeDocument {
        let mut names: Vec<&str> = self.values.keys().map(|n| &**n).collect();
        names.sort_unstable();
        let mut document = ThemeDocument::new();
        for name in names {
            let token = &self.values[name];
            document.insert_token(
                name,
                nsh_theme::Token::new(token.value_type(), super::theme_values::value_of(token)),
            );
        }
        document
    }
}

/// Tokens as apps have them (`nsh-base`'s default theme's light values and
/// a few of an app's own), for the core's tests.
#[cfg(test)]
pub(crate) fn sample() -> Tokens {
    let mut tokens = Tokens::default();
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

/// The sample's colors: name and value.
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
mod layered_tests {
    use std::collections::HashMap;

    use super::*;

    #[test]
    fn tokens_resolve_layered_merges_module_and_workspace_layers() {
        let module = nsh_theme::read(
            r##"{
                "name": "mod-kit",
                "tokens": {
                    "kit.bg": { "kind": "color", "value": "#ffffff", "hidden": true },
                    "kit.fg": { "kind": "color", "value": "#111111", "hidden": true }
                },
                "modifiers": {
                    "colorMode": {
                        "default": "light",
                        "contexts": {
                            "light": {},
                            "dark": { "kit.bg": "#18181b", "kit.fg": "#fafafa" }
                        }
                    }
                },
                "resolutionOrder": ["colorMode"]
            }"##,
        )
        .document;
        let workspace = nsh_theme::read(
            r##"{
                "name": "App",
                "tokens": {
                    "surface": { "kind": "color", "value": "#f4f4f5" },
                    "kit.bg": { "kind": "color", "value": "{surface}", "hidden": true }
                },
                "modifiers": {
                    "theme": {
                        "default": "light",
                        "contexts": {
                            "light": {},
                            "dark": { "surface": "#09090b" }
                        }
                    }
                },
                "resolutionOrder": ["theme"]
            }"##,
        )
        .document;

        let mut selection = HashMap::new();
        selection.insert("theme".to_owned(), "dark".to_owned());

        let (tokens, diags) = Tokens::resolve_layered(
            &[&module],
            &workspace,
            &selection,
            Some(("theme", "light", "dark")),
        );
        assert!(diags.is_empty(), "{diags:#?}");
        assert_eq!(
            tokens.color("kit.bg"),
            Some(crate::color::rgb(0x09090b).into())
        );
        assert_eq!(
            tokens.color("kit.fg"),
            Some(crate::color::rgb(0xfafafa).into())
        );
        assert_eq!(tokens.kind_of("kit.fg"), Some(ValueType::Color));
        assert_eq!(tokens.modifier("theme"), Some("dark"));
    }
}

//! Flat resolved design token store: concrete values keyed by exact DTCG
//! dot-path (`theme.colors.surfaces.app`, `tinto.components.button.primary.bg`,
//! `tinto.nodeeditor.node.bg`).
//!
//! `nsh-core` knows nothing about DTCG documents, JSON parsing, aliases,
//! modifiers, or expressions. An app's theme service resolves its DTCG theme
//! into an immutable [`std::sync::Arc<ResolvedTokens>`] and installs it via
//! [`set_tokens`] (and registers a [`ScopeTokenResolver`] via
//! [`set_scope_token_resolver`] for `<ThemeScope modifiers={...}>`).

pub use nsh_tailwind::tokens::{
    CubicBezier, FONT_MONO, FONT_SANS, ResolvedTokens, Token, TokenKind, Tokens,
};

use super::{TokenKey, TokenValue};
pub use super::{
    ambient::{set_tokens, tokens},
    theme_scope::{ScopeTokenResolver, set_scope_token_resolver},
};

/// Reactive reader extension for [`TokenKey`].
pub trait TokenKeyExt<V> {
    /// Its token's value where it is read: the nearest [`super::ThemeScope`]'s,
    /// as [`super::token`] reads it. Reading it subscribes to that token alone
    /// outside a scope, and to the scope's tokens inside one.
    fn get(self) -> Option<V>;
}

impl<V: TokenValue> TokenKeyExt<V> for TokenKey<V> {
    fn get(self) -> Option<V> {
        super::ambient::with_token(self.name(), |token| token.and_then(V::from_token))
    }
}

/// Test-only shorthand mutators for constructing [`ResolvedTokens`] fixtures
/// inside `nsh-core` unit tests.
#[cfg(test)]
pub(crate) trait ResolvedTokensTestExt {
    fn set_color(&mut self, path: &str, color: impl Into<super::AdaptiveColor>);
    fn set_number(&mut self, path: &str, value: f32);
    fn set_font(&mut self, path: &str, family: impl Into<std::sync::Arc<str>>);
}

#[cfg(test)]
impl ResolvedTokensTestExt for ResolvedTokens {
    fn set_color(&mut self, path: &str, color: impl Into<super::AdaptiveColor>) {
        self.insert(path, Token::Color(color.into().light));
    }

    fn set_number(&mut self, path: &str, value: f32) {
        self.insert(path, Token::Number(value));
    }

    fn set_font(&mut self, path: &str, family: impl Into<std::sync::Arc<str>>) {
        self.insert(path, Token::Font(family.into()));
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
    use std::sync::Arc;

    use super::*;
    use crate::{
        color::rgb,
        element::{Runtime, computed, create_root},
    };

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

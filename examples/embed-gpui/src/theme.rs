//! GPUI Kit's theme as NSH's: flat resolved design tokens for embedded apps.

use std::sync::Arc;

use gpui_kit::{
    Hsla,
    component::{Theme, ThemeMode},
};
use nsh_platform_gpui::{Appearance, ResolvedTokens, Token};

/// A GPUI color as NSH's: the same `Hsla`, channel for channel.
fn color(c: Hsla) -> nsh_platform_gpui::Hsla {
    nsh_platform_gpui::Hsla {
        h: c.h,
        s: c.s,
        l: c.l,
        a: c.a,
    }
}

/// The host's light or dark mode, for [`nsh_platform_gpui::AppView::set_appearance`].
pub fn appearance(mode: ThemeMode) -> Appearance {
    if mode.is_dark() {
        Appearance::Dark
    } else {
        Appearance::Light
    }
}

/// `theme` (GPUI Kit's active theme, in its current mode) as flat resolved
/// design tokens for [`nsh_platform_gpui::AppView::set_tokens`].
pub fn host_tokens(theme: &Theme) -> Arc<ResolvedTokens> {
    let colors = &theme.colors;
    let mut tokens = ResolvedTokens::new();
    for (name, c) in [
        ("background", colors.background),
        ("foreground", colors.foreground),
        ("card", colors.group_box),
        ("card-foreground", colors.group_box_foreground),
        ("popover", colors.popover),
        ("popover-foreground", colors.popover_foreground),
        ("primary", colors.primary),
        ("primary-foreground", colors.primary_foreground),
        ("secondary", colors.secondary),
        ("secondary-foreground", colors.secondary_foreground),
        ("muted", colors.muted),
        ("muted-foreground", colors.muted_foreground),
        ("accent", colors.accent),
        ("accent-foreground", colors.accent_foreground),
        ("destructive", colors.danger),
        ("border", colors.border),
        ("input", colors.input),
        ("ring", colors.ring),
        ("chart-1", colors.chart_1),
        ("chart-2", colors.chart_2),
        ("chart-3", colors.chart_3),
        ("chart-4", colors.chart_4),
        ("chart-5", colors.chart_5),
        ("sidebar", colors.sidebar),
        ("sidebar-foreground", colors.sidebar_foreground),
        ("sidebar-primary", colors.sidebar_primary),
        (
            "sidebar-primary-foreground",
            colors.sidebar_primary_foreground,
        ),
        ("sidebar-accent", colors.sidebar_accent),
        (
            "sidebar-accent-foreground",
            colors.sidebar_accent_foreground,
        ),
        ("sidebar-border", colors.sidebar_border),
        ("sidebar-ring", colors.ring),
    ] {
        tokens.insert(name, Token::Color(color(c)));
    }
    tokens.insert("radius", Token::Number(f32::from(theme.radius)));
    Arc::new(tokens)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_current_modes_resolved_colors_are_the_tokens_values() {
        let mut theme = Theme::default();
        theme.mode = ThemeMode::Dark;
        theme.radius = gpui_kit::px(6.0);
        theme.colors.primary = gpui_kit::rgb(0x7c3aed).into();
        let tokens = host_tokens(&theme);
        assert_eq!(tokens.color("primary"), Some(color(theme.colors.primary)));
        assert_eq!(tokens.number("radius"), Some(6.0));
    }
}

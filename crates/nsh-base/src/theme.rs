//! The visual look of `nsh/base`'s built-in components (`Editor`, `TextView`,
//! `RichEditor`, `DiffView`, `Terminal`, `Toast`, `Scrollbar`, and terminal
//! looks of the controls).
//!
//! Components read [`theme()`], which queries the active
//! [`BaseLookProvider`] via [`nsh_core::element::use_look_provider`]. When no
//! `BaseLookProvider` is installed, [`theme()`] falls back to reading matching
//! token names from the active [`Tokens`] store (with [`BaseLook::default()`]
//! — clean neutral shadcn-light defaults — for any unset field).

use std::{
    cell::{OnceCell, RefCell},
    rc::Rc,
    sync::{Arc, LazyLock},
};

use nsh_core::{
    color::{Hsla, rgb, rgba},
    element::{
        ComponentLookSchema, LookFieldSchema, LookFieldType, Memo, Owner, SharedString, Token,
        Tokens, computed, scope_tokens, token, try_global, use_look_provider,
    },
    geometry::{Points, px},
};

/// The default theme document (`docs/dev/theme-format.md`): shadcn/ui's
/// `neutral` theme, light by default, with its dark values in the
/// `colorMode` modifier's `dark` context. `nsh/base` registers it as the
/// fallback theme document.
pub const DEFAULT_THEME: &str = include_str!("default-theme.json");

/// A theme file that does not parse.
#[derive(Debug, Clone, PartialEq)]
pub struct ThemeError(pub String);

impl std::fmt::Display for ThemeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ThemeError {}

/// Compatibility alias for [`BaseLook`].
pub type Theme = BaseLook;

/// Provider trait for `nsh/base`'s visual look (`nsh/base::Base`).
///
/// Design systems (such as a custom look runtime) implement this trait and
/// register an `Arc<dyn BaseLookProvider>` with
/// [`nsh_core::element::provide_look_provider`] or
/// [`nsh_core::element::Root::look_provider`].
pub trait BaseLookProvider: Send + Sync + 'static {
    /// Returns the current [`BaseLook`] for `nsh/base` components.
    fn base(&self) -> Arc<BaseLook>;
}

/// The visual look of `nsh/base`'s built-in components: shadcn/ui's semantic
/// palette, corner radius, font families, and optional editor/diff/syntax
/// accent colors.
#[derive(Debug, Clone, PartialEq)]
pub struct BaseLook {
    /// The app's background.
    pub background: Hsla,
    /// Text and icons on [`BaseLook::background`].
    pub foreground: Hsla,
    /// Cards.
    pub card: Hsla,
    /// Text on [`BaseLook::card`].
    pub card_foreground: Hsla,
    /// Popovers, menus, tooltips.
    pub popover: Hsla,
    /// Text on [`BaseLook::popover`].
    pub popover_foreground: Hsla,
    /// The main action.
    pub primary: Hsla,
    /// Text on [`BaseLook::primary`].
    pub primary_foreground: Hsla,
    /// Secondary actions.
    pub secondary: Hsla,
    /// Text on [`BaseLook::secondary`].
    pub secondary_foreground: Hsla,
    /// Muted surfaces.
    pub muted: Hsla,
    /// Secondary text: hints, captions, placeholders.
    pub muted_foreground: Hsla,
    /// What is hovered or focused: menu items, list rows.
    pub accent: Hsla,
    /// Text on [`BaseLook::accent`].
    pub accent_foreground: Hsla,
    /// Destructive actions and errors.
    pub destructive: Hsla,
    /// Borders and dividers.
    pub border: Hsla,
    /// The borders of inputs.
    pub input: Hsla,
    /// Focus rings.
    pub ring: Hsla,
    /// A chart's first series.
    pub chart_1: Hsla,
    /// A chart's second series.
    pub chart_2: Hsla,
    /// A chart's third series.
    pub chart_3: Hsla,
    /// A chart's fourth series.
    pub chart_4: Hsla,
    /// A chart's fifth series.
    pub chart_5: Hsla,
    /// The sidebar.
    pub sidebar: Hsla,
    /// Text on [`BaseLook::sidebar`].
    pub sidebar_foreground: Hsla,
    /// The sidebar's main action.
    pub sidebar_primary: Hsla,
    /// Text on [`BaseLook::sidebar_primary`].
    pub sidebar_primary_foreground: Hsla,
    /// What is hovered or focused in the sidebar.
    pub sidebar_accent: Hsla,
    /// Text on [`BaseLook::sidebar_accent`].
    pub sidebar_accent_foreground: Hsla,
    /// The sidebar's borders.
    pub sidebar_border: Hsla,
    /// Focus rings in the sidebar.
    pub sidebar_ring: Hsla,
    /// The corner radius.
    pub radius: Points,
    /// The app's default sans font family (`None`: system default).
    pub font_sans: Option<SharedString>,
    /// The monospaced font family (`None`: system default).
    pub font_mono: Option<SharedString>,
    /// The highlight of a selection ([`BaseLook::selection`] draws `primary` at 22 % when `None`).
    pub selection: Option<Hsla>,
    /// Status color for success (`[!TIP]` alerts in `TextView`).
    pub success: Option<Hsla>,
    /// Status color for warnings (`Editor` warning diagnostics, `[!WARNING]` alerts).
    pub warning: Option<Hsla>,
    /// Status color for info (`Editor` info diagnostics, `[!NOTE]` alerts).
    pub info: Option<Hsla>,
    /// Search match and `<mark>` highlight color.
    pub highlight: Option<Hsla>,
    /// Diff added lines color.
    pub diff_added: Option<Hsla>,
    /// Diff deleted lines color.
    pub diff_deleted: Option<Hsla>,
    /// Syntax highlighting color for comments.
    pub syntax_comment: Option<Hsla>,
    /// Syntax highlighting color for keywords.
    pub syntax_keyword: Option<Hsla>,
    /// Syntax highlighting color for strings.
    pub syntax_string: Option<Hsla>,
    /// Syntax highlighting color for numbers and constants.
    pub syntax_number: Option<Hsla>,
    /// Syntax highlighting color for functions and classes.
    pub syntax_function: Option<Hsla>,
    /// Syntax highlighting color for properties and attributes.
    pub syntax_property: Option<Hsla>,
    /// Syntax highlighting color for types and tags.
    pub syntax_type: Option<Hsla>,
}

/// Neutral shadcn-light default look.
static DEFAULT: LazyLock<Arc<BaseLook>> = LazyLock::new(|| Arc::new(BaseLook::neutral_light()));

impl Default for BaseLook {
    /// Clean neutral shadcn-light defaults.
    fn default() -> Self {
        Self::neutral_light()
    }
}

impl BaseLook {
    /// Clean neutral shadcn-light palette (matching `default-theme.json` light mode).
    pub fn neutral_light() -> Self {
        Self {
            background: rgb(0xffffff).into(),
            foreground: rgb(0x0a0a0a).into(),
            card: rgb(0xffffff).into(),
            card_foreground: rgb(0x0a0a0a).into(),
            popover: rgb(0xffffff).into(),
            popover_foreground: rgb(0x0a0a0a).into(),
            primary: rgb(0x171717).into(),
            primary_foreground: rgb(0xfafafa).into(),
            secondary: rgb(0xf5f5f5).into(),
            secondary_foreground: rgb(0x171717).into(),
            muted: rgb(0xf5f5f5).into(),
            muted_foreground: rgb(0x737373).into(),
            accent: rgb(0xf5f5f5).into(),
            accent_foreground: rgb(0x171717).into(),
            destructive: rgb(0xe7000b).into(),
            border: rgb(0xe5e5e5).into(),
            input: rgb(0xe5e5e5).into(),
            ring: rgb(0xa1a1a1).into(),
            chart_1: rgb(0xd4d4d4).into(),
            chart_2: rgb(0x737373).into(),
            chart_3: rgb(0x525252).into(),
            chart_4: rgb(0x404040).into(),
            chart_5: rgb(0x262626).into(),
            sidebar: rgb(0xfafafa).into(),
            sidebar_foreground: rgb(0x0a0a0a).into(),
            sidebar_primary: rgb(0x171717).into(),
            sidebar_primary_foreground: rgb(0xfafafa).into(),
            sidebar_accent: rgb(0xf5f5f5).into(),
            sidebar_accent_foreground: rgb(0x171717).into(),
            sidebar_border: rgb(0xe5e5e5).into(),
            sidebar_ring: rgb(0xa1a1a1).into(),
            radius: px(10.0),
            font_sans: None,
            font_mono: None,
            selection: None,
            success: None,
            warning: None,
            info: None,
            highlight: None,
            diff_added: None,
            diff_deleted: None,
            syntax_comment: None,
            syntax_keyword: None,
            syntax_string: None,
            syntax_number: None,
            syntax_function: None,
            syntax_property: None,
            syntax_type: None,
        }
    }

    /// Clean neutral shadcn-dark palette (matching `default-theme.json` dark mode).
    pub fn neutral_dark() -> Self {
        Self {
            background: rgb(0x0a0a0a).into(),
            foreground: rgb(0xfafafa).into(),
            card: rgb(0x171717).into(),
            card_foreground: rgb(0xfafafa).into(),
            popover: rgb(0x171717).into(),
            popover_foreground: rgb(0xfafafa).into(),
            primary: rgb(0xe5e5e5).into(),
            primary_foreground: rgb(0x171717).into(),
            secondary: rgb(0x262626).into(),
            secondary_foreground: rgb(0xfafafa).into(),
            muted: rgb(0x262626).into(),
            muted_foreground: rgb(0xa1a1a1).into(),
            accent: rgb(0x262626).into(),
            accent_foreground: rgb(0xfafafa).into(),
            destructive: rgb(0xff6467).into(),
            border: rgba(0xffffff1a).into(),
            input: rgba(0xffffff26).into(),
            ring: rgb(0x737373).into(),
            chart_1: rgb(0xd4d4d4).into(),
            chart_2: rgb(0x737373).into(),
            chart_3: rgb(0x525252).into(),
            chart_4: rgb(0x404040).into(),
            chart_5: rgb(0x262626).into(),
            sidebar: rgb(0x171717).into(),
            sidebar_foreground: rgb(0xfafafa).into(),
            sidebar_primary: rgb(0x1447e6).into(),
            sidebar_primary_foreground: rgb(0xfafafa).into(),
            sidebar_accent: rgb(0x262626).into(),
            sidebar_accent_foreground: rgb(0xfafafa).into(),
            sidebar_border: rgba(0xffffff1a).into(),
            sidebar_ring: rgb(0x737373).into(),
            radius: px(10.0),
            font_sans: None,
            font_mono: None,
            selection: None,
            success: None,
            warning: None,
            info: None,
            highlight: None,
            diff_added: None,
            diff_deleted: None,
            syntax_comment: None,
            syntax_keyword: None,
            syntax_string: None,
            syntax_number: None,
            syntax_function: None,
            syntax_property: None,
            syntax_type: None,
        }
    }

    /// Reads a [`BaseLook`] directly from matching token names in `tokens`,
    /// falling back to [`BaseLook::default()`] for any field not declared in
    /// `tokens`.
    pub fn from_tokens(tokens: &Tokens) -> Self {
        Self::read(
            |name| tokens.color(name),
            |name| tokens.number(name),
            |name| tokens.font(name).cloned(),
        )
    }

    /// Reads a [`BaseLook`] through reactive per-token reads
    /// ([`nsh_core::element::token`]), subscribing only to the token names
    /// that `BaseLook` uses.
    fn from_ambient_tokens() -> Self {
        Self::read(
            |name| match token(name) {
                Some(Token::Color(c)) => Some(c),
                _ => None,
            },
            |name| match token(name) {
                Some(Token::Number(n)) => Some(n),
                _ => None,
            },
            |name| match token(name) {
                Some(Token::Font(f)) => Some(f),
                _ => None,
            },
        )
    }

    fn read(
        color: impl Fn(&str) -> Option<Hsla>,
        number: impl Fn(&str) -> Option<f32>,
        font: impl Fn(&str) -> Option<Arc<str>>,
    ) -> Self {
        let base = Self::default();
        Self {
            background: color("background").unwrap_or(base.background),
            foreground: color("foreground").unwrap_or(base.foreground),
            card: color("card").unwrap_or(base.card),
            card_foreground: color("card-foreground").unwrap_or(base.card_foreground),
            popover: color("popover").unwrap_or(base.popover),
            popover_foreground: color("popover-foreground").unwrap_or(base.popover_foreground),
            primary: color("primary").unwrap_or(base.primary),
            primary_foreground: color("primary-foreground").unwrap_or(base.primary_foreground),
            secondary: color("secondary").unwrap_or(base.secondary),
            secondary_foreground: color("secondary-foreground").unwrap_or(base.secondary_foreground),
            muted: color("muted").unwrap_or(base.muted),
            muted_foreground: color("muted-foreground").unwrap_or(base.muted_foreground),
            accent: color("accent").unwrap_or(base.accent),
            accent_foreground: color("accent-foreground").unwrap_or(base.accent_foreground),
            destructive: color("destructive").unwrap_or(base.destructive),
            border: color("border").unwrap_or(base.border),
            input: color("input").unwrap_or(base.input),
            ring: color("ring").unwrap_or(base.ring),
            chart_1: color("chart-1").unwrap_or(base.chart_1),
            chart_2: color("chart-2").unwrap_or(base.chart_2),
            chart_3: color("chart-3").unwrap_or(base.chart_3),
            chart_4: color("chart-4").unwrap_or(base.chart_4),
            chart_5: color("chart-5").unwrap_or(base.chart_5),
            sidebar: color("sidebar").unwrap_or(base.sidebar),
            sidebar_foreground: color("sidebar-foreground").unwrap_or(base.sidebar_foreground),
            sidebar_primary: color("sidebar-primary").unwrap_or(base.sidebar_primary),
            sidebar_primary_foreground: color("sidebar-primary-foreground")
                .unwrap_or(base.sidebar_primary_foreground),
            sidebar_accent: color("sidebar-accent").unwrap_or(base.sidebar_accent),
            sidebar_accent_foreground: color("sidebar-accent-foreground")
                .unwrap_or(base.sidebar_accent_foreground),
            sidebar_border: color("sidebar-border").unwrap_or(base.sidebar_border),
            sidebar_ring: color("sidebar-ring").unwrap_or(base.sidebar_ring),
            radius: number("radius").map(px).unwrap_or(base.radius),
            font_sans: font("font-sans").map(SharedString::from),
            font_mono: font("font-mono").map(SharedString::from),
            selection: color("selection"),
            success: color("success"),
            warning: color("warning"),
            info: color("info"),
            highlight: color("highlight"),
            diff_added: color("diff-added"),
            diff_deleted: color("diff-deleted"),
            syntax_comment: color("syntax-comment"),
            syntax_keyword: color("syntax-keyword"),
            syntax_string: color("syntax-string"),
            syntax_number: color("syntax-number"),
            syntax_function: color("syntax-function"),
            syntax_property: color("syntax-property"),
            syntax_type: color("syntax-type"),
        }
    }

    /// The highlight of a selection: [`BaseLook::selection`] if set, else
    /// `primary` at 22 %.
    pub fn selection(&self) -> Hsla {
        self.selection.unwrap_or_else(|| self.primary.opacity(0.22))
    }
}

/// The active [`BaseLook`] for `nsh/base` components.
///
/// Reads [`use_look_provider::<dyn BaseLookProvider>()`] first. When no
/// provider is installed, falls back to matching token names in the active
/// [`Tokens`] store (scoped under [`nsh_core::element::ThemeScope`] when
/// present), else [`BaseLook::default()`].
pub fn theme() -> Arc<BaseLook> {
    if let Some(provider) = use_look_provider::<dyn BaseLookProvider>() {
        return provider.base();
    }
    let Some(surface) = surface_theme() else {
        return DEFAULT.clone();
    };
    match scope_tokens() {
        Some(tokens) => scoped(tokens),
        None => surface.get(),
    }
}

/// The surface's fallback look memo, made on its first read (`None` outside an
/// engine).
#[derive(Default)]
struct SurfaceTheme(Rc<OnceCell<Memo<Arc<BaseLook>>>>);

fn surface_theme() -> Option<Memo<Arc<BaseLook>>> {
    let cell = try_global::<SurfaceTheme>()?.with_untracked(|g| g.0.clone());
    Some(*cell.get_or_init(|| {
        Owner::detached().run(|| computed(|| Arc::new(BaseLook::from_ambient_tokens())))
    }))
}

thread_local! {
    /// Cached `(tokens, look)` for the most recent `ThemeScope` fallback read.
    static SCOPED: RefCell<Option<(Arc<Tokens>, Arc<BaseLook>)>> = const { RefCell::new(None) };
}

fn scoped(tokens: Arc<Tokens>) -> Arc<BaseLook> {
    SCOPED.with_borrow_mut(|current| match current {
        Some((prev, look)) if Arc::ptr_eq(prev, &tokens) => look.clone(),
        _ => {
            let look = Arc::new(BaseLook::from_tokens(&tokens));
            *current = Some((tokens, look.clone()));
            look
        }
    })
}

/// The component look schema exported by `nsh/base` (`"nsh/base"`, `"Base"`).
pub fn look_schemas() -> Vec<ComponentLookSchema> {
    let field = |name: &str, field_type: LookFieldType, doc: &str| LookFieldSchema {
        name: name.into(),
        field_type,
        doc: Some(doc.into()),
    };
    vec![ComponentLookSchema {
        library: crate::SPECIFIER.into(),
        component: "Base".into(),
        axes: Vec::new(),
        fields: vec![
            field("background", LookFieldType::Color, "The app's background."),
            field("foreground", LookFieldType::Color, "Text and icons on background."),
            field("card", LookFieldType::Color, "Card surfaces."),
            field("cardForeground", LookFieldType::Color, "Text on card surfaces."),
            field("popover", LookFieldType::Color, "Popovers, menus, and tooltips."),
            field("popoverForeground", LookFieldType::Color, "Text on popover surfaces."),
            field("primary", LookFieldType::Color, "Primary action surface."),
            field("primaryForeground", LookFieldType::Color, "Text on primary surfaces."),
            field("secondary", LookFieldType::Color, "Secondary action surface."),
            field("secondaryForeground", LookFieldType::Color, "Text on secondary surfaces."),
            field("muted", LookFieldType::Color, "Muted surfaces."),
            field("mutedForeground", LookFieldType::Color, "Secondary text, hints, and captions."),
            field("accent", LookFieldType::Color, "Hovered or focused surfaces."),
            field("accentForeground", LookFieldType::Color, "Text on accented surfaces."),
            field("destructive", LookFieldType::Color, "Destructive actions and errors."),
            field("border", LookFieldType::Color, "Borders and dividers."),
            field("input", LookFieldType::Color, "Input borders."),
            field("ring", LookFieldType::Color, "Focus rings."),
            field("chart1", LookFieldType::Color, "Chart first series."),
            field("chart2", LookFieldType::Color, "Chart second series."),
            field("chart3", LookFieldType::Color, "Chart third series."),
            field("chart4", LookFieldType::Color, "Chart fourth series."),
            field("chart5", LookFieldType::Color, "Chart fifth series."),
            field("sidebar", LookFieldType::Color, "Sidebar background."),
            field("sidebarForeground", LookFieldType::Color, "Text on sidebar surfaces."),
            field("sidebarPrimary", LookFieldType::Color, "Sidebar primary action."),
            field("sidebarPrimaryForeground", LookFieldType::Color, "Text on sidebar primary."),
            field("sidebarAccent", LookFieldType::Color, "Sidebar hovered or focused surface."),
            field("sidebarAccentForeground", LookFieldType::Color, "Text on sidebar accent."),
            field("sidebarBorder", LookFieldType::Color, "Sidebar borders."),
            field("sidebarRing", LookFieldType::Color, "Sidebar focus rings."),
            field("radius", LookFieldType::Number, "Base corner radius."),
            field("fontSans", LookFieldType::Font, "Default sans font family."),
            field("fontMono", LookFieldType::Font, "Monospaced font family."),
            field("selection", LookFieldType::Color, "Text selection highlight."),
            field("success", LookFieldType::Color, "Success status color."),
            field("warning", LookFieldType::Color, "Warning status color."),
            field("info", LookFieldType::Color, "Informational status color."),
            field("highlight", LookFieldType::Color, "Search match and mark highlight."),
            field("diffAdded", LookFieldType::Color, "Diff added lines color."),
            field("diffDeleted", LookFieldType::Color, "Diff deleted lines color."),
            field("syntaxComment", LookFieldType::Color, "Syntax comment color."),
            field("syntaxKeyword", LookFieldType::Color, "Syntax keyword color."),
            field("syntaxString", LookFieldType::Color, "Syntax string color."),
            field("syntaxNumber", LookFieldType::Color, "Syntax number color."),
            field("syntaxFunction", LookFieldType::Color, "Syntax function color."),
            field("syntaxProperty", LookFieldType::Color, "Syntax property color."),
            field("syntaxType", LookFieldType::Color, "Syntax type color."),
        ],
    }]
}

#[cfg(test)]
mod tests {
    use nsh_core::element::description::SetDescription;

    use super::*;

    #[test]
    fn base_look_schema_is_registered_on_registry() {
        let described = SetDescription::of(&crate::registry()).unwrap();
        assert_eq!(described.look_schemas.len(), 1);
        let schema = &described.look_schemas[0];
        assert_eq!(schema.library, "nsh/base");
        assert_eq!(schema.component, "Base");
        assert!(schema.axes.is_empty());
        assert_eq!(schema.fields.len(), 31 + 3 + 1 + 13);
        assert!(schema.fields.iter().any(|f| f.name == "background" && f.field_type == LookFieldType::Color));
        assert!(schema.fields.iter().any(|f| f.name == "radius" && f.field_type == LookFieldType::Number));
        assert!(schema.fields.iter().any(|f| f.name == "fontSans" && f.field_type == LookFieldType::Font));
        assert!(schema.fields.iter().any(|f| f.name == "fontMono" && f.field_type == LookFieldType::Font));
    }

    #[test]
    fn default_base_look_has_neutral_shadcn_light_values() {
        let look = BaseLook::default();
        assert_eq!(look.background, rgb(0xffffff).into());
        assert_eq!(look.primary, rgb(0x171717).into());
        assert_eq!(look.radius, px(10.0));
        assert_eq!(look.selection(), look.primary.opacity(0.22));
    }
}

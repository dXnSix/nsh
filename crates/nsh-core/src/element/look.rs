//! Component look providers and machine-readable look schemas.
//!
//! Component libraries (`nsh/core`, `nsh/base`, `my-lib/components`, etc.) define
//! typed `*Look` structs of concrete values with sensible neutral `Default`
//! implementations, plus a `*LookProvider` trait and a list of
//! [`ComponentLookSchema`] entries registered via [`super::Registry::look_schemas`].
//!
//! Apps and workspaces bind their design tokens to those looks by installing a
//! provider:
//!
//! - for a subtree (e.g. inside a `ThemeScope` or custom component), via
//!   [`provide_look_provider`];
//! - surface-wide (e.g. from a theme service or [`super::Root::look_provider`]),
//!   via [`set_look_provider`] or [`provide_look_provider`] outside an owner;
//! - engine-wide, via [`super::EngineContext::with_look_provider`].
//!
//! Components read their provider with [`use_look_provider`], which checks the
//! reactive subtree context first, then the surface's reactive provider slot,
//! then the engine context.

use std::sync::Arc;

use serde::{Deserialize, Serialize};

use super::{
    Tokens, engine_context,
    reactive::{try_provide_context, try_use_context},
    tokens, try_global,
};
use crate::color::{Hsla, rgb};

/// The kind of value a [`LookFieldSchema`] accepts in a `*.look.json` mapping.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LookFieldType {
    /// A color (`Hsla` / `#RRGGBB` / `#RRGGBBAA`).
    Color,
    /// A numeric length or unitless number (`f32`).
    Number,
    /// A typography style (`Typography`).
    Typography,
    /// A font family list (`Arc<str>`).
    Font,
    /// A box shadow stack (`Arc<[BoxShadow]>`).
    Shadow,
    /// A blur radius/kind (`Blur`).
    Blur,
    /// A border color/width/style (`Border`).
    Border,
}

/// One style axis a component's look varies across (e.g. `variant`, `size`,
/// `outlined`, `disabled`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LookAxisSchema {
    /// The axis key used in `when` predicates (e.g. `"variant"`, `"size"`).
    pub name: String,
    /// Allowed values for this axis (e.g. `["neutral", "primary"]` or `["false", "true"]`).
    pub values: Vec<String>,
}

impl LookAxisSchema {
    /// Creates an axis schema with `name` and allowed `values`.
    pub fn new(
        name: impl Into<String>,
        values: impl IntoIterator<Item = impl Into<String>>,
    ) -> Self {
        Self {
            name: name.into(),
            values: values.into_iter().map(Into::into).collect(),
        }
    }
}

/// One field of a component's `*Look` struct.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LookFieldSchema {
    /// The camelCase JSON key in `set` (e.g. `"bg"`, `"bgHover"`, `"borderWidth"`).
    pub name: String,
    /// The expected value kind for this field.
    pub field_type: LookFieldType,
    /// Optional human-readable documentation for tooling and agents.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub doc: Option<String>,
}

impl LookFieldSchema {
    /// Creates a field schema with `name` and `field_type`.
    pub fn new(name: impl Into<String>, field_type: LookFieldType) -> Self {
        Self {
            name: name.into(),
            field_type,
            doc: None,
        }
    }

    /// Attaches documentation to this field schema.
    #[must_use]
    pub fn with_doc(mut self, doc: impl Into<String>) -> Self {
        self.doc = Some(doc.into());
        self
    }
}

/// Machine-readable description of a component's look axes and fields, exported
/// in `.nsh/rust/description.json` under `"lookSchemas"`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ComponentLookSchema {
    /// The library specifier (e.g. `"nsh/core"`, `"nsh/base"`, `"my-lib/components"`).
    pub library: String,
    /// The component name (e.g. `"Core"`, `"Base"`, `"Button"`, `"Select"`).
    pub component: String,
    /// Style axes queried when computing the component's look.
    pub axes: Vec<LookAxisSchema>,
    /// Concrete visual fields on the component's look struct.
    pub fields: Vec<LookFieldSchema>,
}

impl ComponentLookSchema {
    /// Creates a component look schema.
    pub fn new(
        library: impl Into<String>,
        component: impl Into<String>,
        axes: Vec<LookAxisSchema>,
        fields: Vec<LookFieldSchema>,
    ) -> Self {
        Self {
            library: library.into(),
            component: component.into(),
            axes,
            fields,
        }
    }
}

/// Sized wrapper around `Arc<P>` (supporting `?Sized` trait objects like
/// `dyn CoreLookProvider`) for storage in reactive context and `EngineContext`.
pub(crate) struct LookProviderSlot<P: ?Sized + Send + Sync + 'static>(Arc<P>);

impl<P: ?Sized + Send + Sync + 'static> LookProviderSlot<P> {
    pub(crate) fn new(provider: Arc<P>) -> Self {
        Self(provider)
    }

    pub(crate) fn get(&self) -> Arc<P> {
        Arc::clone(&self.0)
    }
}

impl<P: ?Sized + Send + Sync + 'static> Clone for LookProviderSlot<P> {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

/// Surface-level reactive storage for a look provider of type `P`.
struct SurfaceLookSlot<P: ?Sized + Send + Sync + 'static>(Option<Arc<P>>);

impl<P: ?Sized + Send + Sync + 'static> Default for SurfaceLookSlot<P> {
    fn default() -> Self {
        Self(None)
    }
}

impl<P: ?Sized + Send + Sync + 'static> Clone for SurfaceLookSlot<P> {
    fn clone(&self) -> Self {
        Self(self.0.as_ref().map(Arc::clone))
    }
}

/// Provides a library's look provider for the current subtree (when called inside
/// a component/reactive owner) or for the entire surface (when called on the
/// engine thread outside a component owner, e.g. in `Registry::setup`).
pub fn provide_look_provider<P: ?Sized + Send + Sync + 'static>(provider: Arc<P>) {
    if let Err(slot) = try_provide_context(LookProviderSlot::new(provider)) {
        set_look_provider::<P>(slot.0);
    }
}

/// Sets a surface-wide look provider `P` on the currently entered reactive
/// runtime, notifying any reactive readers of [`use_look_provider`].
pub fn set_look_provider<P: ?Sized + Send + Sync + 'static>(provider: Arc<P>) {
    if let Some(signal) = try_global::<SurfaceLookSlot<P>>() {
        signal.set(SurfaceLookSlot(Some(provider)));
    }
}

/// Clears the surface-wide look provider `P` on the currently entered reactive
/// runtime.
pub fn clear_look_provider<P: ?Sized + Send + Sync + 'static>() {
    if let Some(signal) = try_global::<SurfaceLookSlot<P>>() {
        signal.set(SurfaceLookSlot(None));
    }
}

/// Reads the nearest look provider `P`: checks the reactive subtree context
/// first, then the surface's reactive provider slot, then [`engine_context`].
/// Returns `None` if no provider of type `P` is installed.
pub fn use_look_provider<P: ?Sized + Send + Sync + 'static>() -> Option<Arc<P>> {
    if let Some(slot) = try_use_context::<LookProviderSlot<P>>() {
        return Some(slot.0);
    }
    if let Some(signal) = try_global::<SurfaceLookSlot<P>>()
        && let Some(provider) = signal.with(|s| s.0.as_ref().map(Arc::clone))
    {
        return Some(provider);
    }
    engine_context::<LookProviderSlot<P>>().map(|slot| slot.get())
}

// ---------------------------------------------------------------------------
// Core look (`nsh/core::Core`)

/// Visual look values used by NSH core and platform chrome (menus, popovers,
/// dialogs, default fonts).
#[derive(Clone, Debug, PartialEq)]
pub struct CoreLook {
    /// Popovers, menus, tooltips, alerts.
    pub popover: Hsla,
    /// Text on popovers.
    pub popover_foreground: Hsla,
    /// Primary accent / tint color (tab bars, alert buttons).
    pub primary: Hsla,
    /// Highlighted or hovered item background (menus, list rows).
    pub accent: Hsla,
    /// Text on highlighted items.
    pub accent_foreground: Hsla,
    /// Secondary text (hints, shortcuts, disabled items, alert messages).
    pub muted_foreground: Hsla,
    /// Borders and dividers.
    pub border: Hsla,
    /// Destructive actions and errors.
    pub destructive: Hsla,
    /// Default sans-serif font family (`None`: system default).
    pub font_sans: Option<Arc<str>>,
    /// Default monospaced font family (`None`: system default).
    pub font_mono: Option<Arc<str>>,
}

impl Default for CoreLook {
    fn default() -> Self {
        Self {
            popover: rgb(0xffffff).into(),
            popover_foreground: rgb(0x0a0a0a).into(),
            primary: rgb(0x171717).into(),
            accent: rgb(0xf5f5f5).into(),
            accent_foreground: rgb(0x171717).into(),
            muted_foreground: rgb(0x737373).into(),
            border: rgb(0xe5e5e5).into(),
            destructive: rgb(0xe7000b).into(),
            font_sans: None,
            font_mono: None,
        }
    }
}

impl CoreLook {
    /// Builds a [`CoreLook`] from matching token names in `tokens`, falling
    /// back to [`CoreLook::default`] for any token not present.
    pub fn from_tokens(tokens: &Tokens) -> Self {
        let defaults = Self::default();
        Self {
            popover: tokens.color("popover").unwrap_or(defaults.popover),
            popover_foreground: tokens
                .color("popover-foreground")
                .unwrap_or(defaults.popover_foreground),
            primary: tokens.color("primary").unwrap_or(defaults.primary),
            accent: tokens.color("accent").unwrap_or(defaults.accent),
            accent_foreground: tokens
                .color("accent-foreground")
                .unwrap_or(defaults.accent_foreground),
            muted_foreground: tokens
                .color("muted-foreground")
                .unwrap_or(defaults.muted_foreground),
            border: tokens.color("border").unwrap_or(defaults.border),
            destructive: tokens.color("destructive").unwrap_or(defaults.destructive),
            font_sans: tokens.font(super::FONT_SANS).cloned().or(defaults.font_sans),
            font_mono: tokens.font(super::FONT_MONO).cloned().or(defaults.font_mono),
        }
    }
}

/// Trait implemented by workspaces/themes to supply NSH core's [`CoreLook`].
pub trait CoreLookProvider: Send + Sync + 'static {
    /// Returns the active [`CoreLook`].
    fn core(&self) -> CoreLook;
}

/// Reads the active [`CoreLook`] from [`use_look_provider::<dyn CoreLookProvider>()`],
/// falling back to matching tokens (`font-sans`, `font-mono`, etc.) in the
/// active surface/scope [`Tokens`] when inside an engine, or [`CoreLook::default`]
/// otherwise.
pub fn core_look() -> CoreLook {
    if let Some(provider) = use_look_provider::<dyn CoreLookProvider>() {
        let mut look = provider.core();
        if (look.font_sans.is_none() || look.font_mono.is_none())
            && super::reactive::try_with_data(|_| ()).is_some()
        {
            let active = tokens();
            if look.font_sans.is_none() {
                look.font_sans = active.font(super::FONT_SANS).cloned();
            }
            if look.font_mono.is_none() {
                look.font_mono = active.font(super::FONT_MONO).cloned();
            }
        }
        return look;
    }
    if super::reactive::try_with_data(|_| ()).is_some() {
        CoreLook::from_tokens(&tokens())
    } else {
        CoreLook::default()
    }
}

/// Reads [`CoreLook`] for an explicit [`Tokens`] snapshot (used by platform
/// chrome handling `Command::Tokens`): checks [`use_look_provider::<dyn CoreLookProvider>()`]
/// first (filling missing fonts from `tokens`), else reads matching tokens from
/// `tokens` with [`CoreLook::default`] fallbacks.
pub fn core_look_for(tokens: &Tokens) -> CoreLook {
    if let Some(provider) = use_look_provider::<dyn CoreLookProvider>() {
        let mut look = provider.core();
        if look.font_sans.is_none() {
            look.font_sans = tokens.font(super::FONT_SANS).cloned();
        }
        if look.font_mono.is_none() {
            look.font_mono = tokens.font(super::FONT_MONO).cloned();
        }
        return look;
    }
    CoreLook::from_tokens(tokens)
}

/// Machine-readable look schema for NSH core (`nsh/core::Core`).
pub fn core_look_schemas() -> Vec<ComponentLookSchema> {
    vec![ComponentLookSchema::new(
        "nsh/core",
        "Core",
        Vec::new(),
        vec![
            LookFieldSchema::new("popover", LookFieldType::Color)
                .with_doc("Popovers, menus, tooltips, alerts."),
            LookFieldSchema::new("popoverForeground", LookFieldType::Color)
                .with_doc("Text on popovers."),
            LookFieldSchema::new("primary", LookFieldType::Color)
                .with_doc("The main action: buttons, the tab bar's and alerts' tint."),
            LookFieldSchema::new("accent", LookFieldType::Color)
                .with_doc("What is hovered or highlighted: menu items, list rows."),
            LookFieldSchema::new("accentForeground", LookFieldType::Color)
                .with_doc("Text on what is highlighted."),
            LookFieldSchema::new("mutedForeground", LookFieldType::Color)
                .with_doc("Secondary text: hints, captions, an alert's message."),
            LookFieldSchema::new("border", LookFieldType::Color)
                .with_doc("Borders and dividers."),
            LookFieldSchema::new("destructive", LookFieldType::Color)
                .with_doc("Destructive actions and errors."),
            LookFieldSchema::new("fontSans", LookFieldType::Font)
                .with_doc("The app's default font family."),
            LookFieldSchema::new("fontMono", LookFieldType::Font)
                .with_doc("The app's monospaced font family."),
        ],
    )]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::element::{EngineContext, Runtime, computed, create_root};

    struct FixedCore(CoreLook);
    impl CoreLookProvider for FixedCore {
        fn core(&self) -> CoreLook {
            self.0.clone()
        }
    }

    #[test]
    fn look_schema_serializes_with_contract_casing() {
        let schemas = core_look_schemas();
        assert_eq!(schemas.len(), 1);
        let json = serde_json::to_value(&schemas[0]).unwrap();
        assert_eq!(json["library"], "nsh/core");
        assert_eq!(json["component"], "Core");
        assert_eq!(json["axes"], serde_json::json!([]));
        assert_eq!(json["fields"][0]["name"], "popover");
        assert_eq!(json["fields"][0]["fieldType"], "color");
        assert_eq!(json["fields"][1]["name"], "popoverForeground");
        assert_eq!(json["fields"][8]["name"], "fontSans");
        assert_eq!(json["fields"][8]["fieldType"], "font");

        let round_trip: ComponentLookSchema = serde_json::from_value(json).unwrap();
        assert_eq!(round_trip, schemas[0]);
    }

    #[test]
    fn engine_context_and_subtree_providers_resolve_in_precedence_order() {
        let engine_color: Hsla = rgb(0x112233).into();
        let surface_color: Hsla = rgb(0x445566).into();
        let subtree_color: Hsla = rgb(0x778899).into();

        let ctx = EngineContext::default().with_look_provider::<dyn CoreLookProvider>(Arc::new(
            FixedCore(CoreLook {
                primary: engine_color,
                ..CoreLook::default()
            }),
        ));
        let _guard = ctx.enter();

        // EngineContext works even outside a reactive runtime.
        assert_eq!(core_look().primary, engine_color);

        let rt = Runtime::default();
        let _entered = rt.enter();
        assert_eq!(core_look().primary, engine_color);

        // Surface-level provider overrides EngineContext reactively.
        let (_owner, memo) = create_root(|| computed(|| core_look().primary));
        assert_eq!(memo.get(), engine_color);

        set_look_provider::<dyn CoreLookProvider>(Arc::new(FixedCore(CoreLook {
            primary: surface_color,
            ..CoreLook::default()
        })));
        assert_eq!(memo.get(), surface_color);

        // Subtree provider overrides surface provider within its owner.
        let _sub = create_root(|| {
            provide_look_provider::<dyn CoreLookProvider>(Arc::new(FixedCore(CoreLook {
                primary: subtree_color,
                ..CoreLook::default()
            })));
            assert_eq!(core_look().primary, subtree_color);
        });
        assert_eq!(core_look().primary, surface_color);
    }
}

//! Component look providers and module default tokens.
//!
//! Component libraries (`nsh/core`, `nsh/base`, `my-lib/components`, etc.) define
//! typed `*Look` structs of concrete values with sensible neutral `Default`
//! implementations, plus a `*LookProvider` trait. Libraries that ship default
//! component design tokens register [`ModuleTokens`] entries via
//! [`super::Registry::module_tokens`].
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

/// Default design tokens shipped by a component library / module, registered
/// via [`super::Registry::module_tokens`] and serialized in
/// `.nsh/rust/description.json` under `"moduleTokens"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModuleTokens {
    /// Package / library identifier (e.g. `"my-components"`, `"my-editor"`).
    pub module: String,
    /// Human-readable label shown in token tools (e.g. `"My Components"`).
    pub label: String,
    /// Default `nsh-theme` `ThemeDocument` JSON string (base + optional light/dark/density modifiers).
    pub theme_json: String,
}

impl ModuleTokens {
    /// Creates a module default token registration.
    pub fn new(
        module: impl Into<String>,
        label: impl Into<String>,
        theme_json: impl Into<String>,
    ) -> Self {
        Self {
            module: module.into(),
            label: label.into(),
            theme_json: theme_json.into(),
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
            font_sans: tokens
                .font(super::FONT_SANS)
                .cloned()
                .or(defaults.font_sans),
            font_mono: tokens
                .font(super::FONT_MONO)
                .cloned()
                .or(defaults.font_mono),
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
    fn module_tokens_serializes_with_contract_casing() {
        let entry = ModuleTokens::new(
            "example-kit",
            "Example Kit",
            r##"{ "tokens": { "kit.bg": { "kind": "color", "value": "#ffffff" } } }"##,
        );
        let json = serde_json::to_value(&entry).unwrap();
        assert_eq!(json["module"], "example-kit");
        assert_eq!(json["label"], "Example Kit");
        assert_eq!(json["themeJson"], entry.theme_json);

        let round_trip: ModuleTokens = serde_json::from_value(json).unwrap();
        assert_eq!(round_trip, entry);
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

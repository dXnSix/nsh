//! [`ThemeScope`]: a view that shows itself and the views in it in a color
//! scheme of its own, with scoped modifier overrides (resolved via
//! [`ScopeTokenResolver`]), or with direct [`ResolvedTokens`] overrides,
//! whatever the surface shows.
//!
//! The core resolves both by node (`core/classes.rs`): the color scheme
//! (`Core::dark_at`: `dark:` variants and the adaptive styles of Rust
//! components pick the scope's side) and the tokens (`Core::classes_at`: a
//! class list that reads a token the scope changes is parsed with the scope's
//! values, once). Code inside the scope reads the nearest scope's values
//! through [`super::dark`], [`super::color`], [`super::tokens`],
//! [`super::token`], and [`super::TokenKey::get`].

use std::{cell::RefCell, sync::Arc};

use crate::{
    JsonValue,
    element::{
        JsHost, JsIn, JsOwned, JsValue, Memo, NoEvent, PropError, ResolvedTokens, Token, Tokens,
        TsTypes, computed, engine_context, provide_context, reactive::with_data, try_global,
        use_context,
    },
    platform::{Appearance, ColorScheme},
    prelude::*,
};

/// Hook registered by a theme service so `<ThemeScope modifiers={...}>`
/// resolves scoped modifier overrides via the theme service's cache without
/// `nsh-core` knowing about DTCG.
pub trait ScopeTokenResolver: Send + Sync + 'static {
    /// Resolves the token map for a scope over `base` with modifier overrides
    /// `modifiers` (each a `(modifier_name, context_name)` pair).
    fn resolve_scope(
        &self,
        base: &Arc<ResolvedTokens>,
        modifiers: &[(String, String)],
    ) -> Arc<ResolvedTokens>;

    /// Optional color-scheme derivation when modifiers include a color-mode axis.
    fn appearance_for(&self, _modifiers: &[(String, String)]) -> Option<ColorScheme> {
        None
    }
}

/// Sized wrapper around `Arc<dyn ScopeTokenResolver>` for storage in
/// [`super::EngineContext`].
pub(crate) struct ScopeTokenResolverSlot(Arc<dyn ScopeTokenResolver>);

impl ScopeTokenResolverSlot {
    pub(crate) fn new(resolver: Arc<dyn ScopeTokenResolver>) -> Self {
        Self(resolver)
    }

    pub(crate) fn get(&self) -> Arc<dyn ScopeTokenResolver> {
        Arc::clone(&self.0)
    }
}

crate::pooled_thread_local! {
    /// Thread-local active [`ScopeTokenResolver`] for the engine running on
    /// this thread (accessible to both Rust components and JS `ThemeScope`
    /// rendering).
    static SCOPE_TOKEN_RESOLVER: RefCell<Option<Arc<dyn ScopeTokenResolver>>> =
        const { RefCell::new(None) };
}

/// Reactive version counter bumped when [`set_scope_token_resolver`] is called
/// inside a reactive runtime so mounted [`ThemeScope`] memos re-evaluate.
#[derive(Default, Clone, Copy)]
struct ScopeResolverVersion(u64);

/// Registers or clears the active [`ScopeTokenResolver`] used by
/// [`ThemeScope`] when resolving `modifiers` overrides.
pub fn set_scope_token_resolver(resolver: Option<Arc<dyn ScopeTokenResolver>>) {
    let mirrored = resolver.clone();
    SCOPE_TOKEN_RESOLVER.with(|cell| {
        *cell.borrow_mut() = resolver;
    });
    let _ = super::reactive::try_with_data(|d| d.scope_token_resolver = mirrored);
    if let Some(version) = try_global::<ScopeResolverVersion>() {
        version.update(|v| v.0 = v.0.wrapping_add(1));
    }
}

/// Returns the currently registered [`ScopeTokenResolver`], if any.
/// When called inside a reactive runtime, subscribes to resolver updates.
pub(crate) fn scope_token_resolver() -> Option<Arc<dyn ScopeTokenResolver>> {
    if let Some(version) = try_global::<ScopeResolverVersion>() {
        let _ = version.get();
    }
    super::reactive::try_with_data(|d| d.scope_token_resolver.clone())
        .flatten()
        .or_else(|| SCOPE_TOKEN_RESOLVER.with(|cell| cell.borrow().clone()))
        .or_else(|| engine_context::<ScopeTokenResolverSlot>().map(|slot| slot.get()))
}

/// Resolves scoped tokens for a [`ThemeScope`] from `around`, optional direct
/// `tokens` override, and optional `modifiers` overrides.
pub fn resolve_scoped_tokens(
    around: &Arc<ResolvedTokens>,
    direct: Option<&Arc<ResolvedTokens>>,
    modifiers: Option<&ScopeModifiers>,
) -> Arc<ResolvedTokens> {
    let base = direct.unwrap_or(around);
    let Some(modifiers) = modifiers else {
        return Arc::clone(base);
    };
    if modifiers.0.is_empty() {
        return Arc::clone(base);
    }
    let Some(resolver) = scope_token_resolver() else {
        return Arc::clone(base);
    };
    let pairs = modifiers.to_pairs();
    resolver.resolve_scope(base, &pairs)
}

/// Resolves the [`ColorScheme`] implied by `modifiers` via the registered
/// [`ScopeTokenResolver::appearance_for`], if any.
pub fn resolve_scope_appearance(modifiers: &ScopeModifiers) -> Option<ColorScheme> {
    if modifiers.0.is_empty() {
        return None;
    }
    let resolver = scope_token_resolver()?;
    let pairs = modifiers.to_pairs();
    resolver.appearance_for(&pairs)
}

/// Extension trait resolving scoped tokens for a [`ThemeScope`].
pub trait ResolvedTokensScopeExt {
    /// Resolves the tokens a [`ThemeScope`] with optional `modifiers` picks
    /// and optional direct `tokens` override draws with inside `self`.
    /// Falls back to `self` (or `direct`) when no [`ScopeTokenResolver`] is
    /// registered.
    fn scoped(
        self: &Arc<Self>,
        modifiers: Option<&ScopeModifiers>,
        direct: Option<&Arc<Self>>,
    ) -> Arc<Self>;
}

impl ResolvedTokensScopeExt for ResolvedTokens {
    fn scoped(
        self: &Arc<Self>,
        modifiers: Option<&ScopeModifiers>,
        direct: Option<&Arc<Self>>,
    ) -> Arc<Self> {
        resolve_scoped_tokens(self, direct, modifiers)
    }
}

/// The contexts a [`ThemeScope`] picks of the theme's modifiers: each
/// modifier's name and context (TS: `{ accent: "sky" }`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ScopeModifiers(pub Arc<[(Box<str>, Box<str>)]>);

impl ScopeModifiers {
    /// `picks`, each a modifier's name and a context's.
    pub fn new<N: Into<Box<str>>, C: Into<Box<str>>>(
        picks: impl IntoIterator<Item = (N, C)>,
    ) -> Self {
        Self(
            picks
                .into_iter()
                .map(|(n, c)| (n.into(), c.into()))
                .collect(),
        )
    }

    /// These picks and context `context` of another modifier. A context of a
    /// modifier these pick already takes its place.
    #[must_use]
    pub fn and<C: ModifierContext>(self, context: C) -> Self {
        let mut picks: Vec<(Box<str>, Box<str>)> = self
            .0
            .iter()
            .filter(|(name, _)| **name != *C::MODIFIER)
            .cloned()
            .collect();
        picks.push((C::MODIFIER.into(), context.context().into()));
        Self(picks.into())
    }

    /// Converts picks into `(String, String)` pairs for [`ScopeTokenResolver`].
    pub fn to_pairs(&self) -> Vec<(String, String)> {
        self.0
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    /// Returns whether no modifier contexts are selected.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Returns the number of modifier picks.
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Looks up the active context for modifier `name`.
    pub fn get(&self, name: &str) -> Option<&str> {
        self.0
            .iter()
            .rev()
            .find(|(k, _)| &**k == name)
            .map(|(_, v)| &**v)
    }

    /// Iterates over `(modifier, context)` pairs.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &str)> {
        self.0.iter().map(|(k, v)| (&**k, &**v))
    }

    /// Merges `overrides` on top of `self`: keys present in `overrides` replace
    /// inherited values; omitted keys are inherited from `self`.
    #[must_use]
    pub fn merge(&self, overrides: &ScopeModifiers) -> ScopeModifiers {
        if overrides.0.is_empty() {
            return self.clone();
        }
        let mut picks: Vec<(Box<str>, Box<str>)> =
            Vec::with_capacity(self.0.len() + overrides.0.len());
        for (name, ctx) in self.0.iter() {
            if let Some(existing) = picks.iter_mut().find(|(k, _)| *k == *name) {
                existing.1 = ctx.clone();
            } else {
                picks.push((name.clone(), ctx.clone()));
            }
        }
        for (name, ctx) in overrides.0.iter() {
            if let Some(existing) = picks.iter_mut().find(|(k, _)| *k == *name) {
                existing.1 = ctx.clone();
            } else {
                picks.push((name.clone(), ctx.clone()));
            }
        }
        ScopeModifiers(picks.into())
    }
}

/// A context of a theme modifier as a typed value.
pub trait ModifierContext: Copy {
    /// The modifier's name (`accent`).
    const MODIFIER: &'static str;
    /// The context's name (`sky`).
    fn context(self) -> &'static str;
}

/// A scope that picks context `context`.
impl<C: ModifierContext> From<C> for ScopeModifiers {
    fn from(context: C) -> Self {
        Self::new([(C::MODIFIER, context.context())])
    }
}

/// In TS an object of modifiers' names and contexts' (`{ accent: "sky" }`).
impl JsValue for ScopeModifiers {
    fn ts_type(_types: &mut TsTypes) -> String {
        "Record<string, string>".into()
    }

    fn from_js(value: JsIn<'_>) -> Result<Self, PropError> {
        let json = JsonValue::from_js(value)?;
        let Some(object) = json.as_object() else {
            return Err(PropError::expected("modifiers' contexts", &json));
        };
        let mut picks = Vec::new();
        for (name, context) in object {
            let Some(context) = context.as_str() else {
                return Err(PropError::expected("a context's name", context));
            };
            picks.push((name.as_str(), context));
        }
        Ok(Self::new(picks))
    }

    fn to_js<'a>(&self, host: &'a dyn JsHost) -> Result<JsOwned<'a>, PropError> {
        let object: serde_json::Map<String, JsonValue> = self
            .0
            .iter()
            .map(|(n, c)| (n.to_string(), JsonValue::from(&**c)))
            .collect();
        JsonValue::Object(object).to_js(host)
    }
}

/// In TS a direct token map `{ [path: string]: unknown }`; in Rust an
/// immutable [`Arc<ResolvedTokens>`] passed directly with zero copying.
impl JsValue for Arc<ResolvedTokens> {
    fn ts_type(_types: &mut TsTypes) -> String {
        "Record<string, unknown>".into()
    }

    fn from_js(value: JsIn<'_>) -> Result<Self, PropError> {
        let json = JsonValue::from_js(value)?;
        let Some(object) = json.as_object() else {
            return Err(PropError::expected("a resolved tokens object", &json));
        };
        let mut tokens = ResolvedTokens::new();
        for (path, val) in object {
            if let Some(tok) = json_to_token(val) {
                tokens.insert(path.as_str(), tok);
            }
        }
        Ok(Arc::new(tokens))
    }

    fn to_js<'a>(&self, host: &'a dyn JsHost) -> Result<JsOwned<'a>, PropError> {
        let object: serde_json::Map<String, JsonValue> = self
            .iter()
            .map(|(k, v)| (k.to_owned(), v.to_json()))
            .collect();
        JsonValue::Object(object).to_js(host)
    }
}

/// Best-effort conversion of a JSON literal from JS into a concrete [`Token`].
fn json_to_token(val: &JsonValue) -> Option<Token> {
    match val {
        JsonValue::Bool(b) => Some(Token::Boolean(*b)),
        JsonValue::Number(n) => n.as_f64().map(|v| Token::Number(v as f32)),
        JsonValue::String(s) => {
            if let Some(c) = crate::css::color(s) {
                Some(Token::Color(c.into()))
            } else {
                Some(Token::String(s.clone()))
            }
        }
        _ => None,
    }
}

/// The props of a [`ThemeScope`].
#[derive(Debug, Clone, PartialEq, Props)]
pub struct ThemeScopeProps {
    /// The color scheme the scope and what is in it are shown in, whatever
    /// the app's or the system's: `"light"` or `"dark"`. Drives `dark:`
    /// variants, `colorScheme()`, adaptive style values, and platform
    /// controls.
    #[prop(default)]
    pub appearance: Prop<Option<ColorScheme>>,
    /// The contexts the scope picks of the theme's modifiers
    /// (`{ accent: "sky" }`), resolved via the registered
    /// [`ScopeTokenResolver`].
    #[prop(default)]
    pub modifiers: Prop<Option<ScopeModifiers>>,
    /// Direct [`ResolvedTokens`] override for the scope's subtree.
    #[prop(default)]
    pub tokens: Prop<Option<Arc<ResolvedTokens>>>,
    /// What the scope holds.
    pub children: Prop<Children>,
}

/// Whether the component registered as `name` ([`super::ComponentSpec`]'s)
/// is [`ThemeScope`]: its JS face provides the scope to what it renders
/// (`nsh-js`).
#[doc(hidden)]
pub fn is_theme_scope(name: &str) -> bool {
    name == super::component::name_of::<ThemeScope>()
}

/// Dark or light as the nearest [`ThemeScope`] shows, for what reads the
/// appearance in code ([`super::dark`]).
#[derive(Clone, Copy)]
pub(crate) struct ScopeAppearance(Memo<bool>);

impl ScopeAppearance {
    /// The nearest scope's appearance, if a scope is around the current
    /// owner. Reading it subscribes.
    pub(crate) fn dark() -> Option<bool> {
        if !with_data(|d| d.ambient.scoped()) {
            return None;
        }
        use_context::<ScopeAppearance>().map(|scope| scope.0.get())
    }
}

/// The design tokens the nearest [`ThemeScope`] draws with, for what reads
/// them in code ([`super::tokens`]).
#[derive(Clone, Copy)]
pub(crate) struct ScopeTokens(Memo<Arc<Tokens>>);

impl ScopeTokens {
    /// The nearest scope's tokens, if a scope is around the current owner.
    /// Reading them subscribes.
    pub(crate) fn nearest() -> Option<Arc<Tokens>> {
        if !with_data(|d| d.ambient.scoped()) {
            return None;
        }
        use_context::<ScopeTokens>().map(|scope| scope.0.get())
    }
}

/// The effective DTCG modifiers of the nearest [`ThemeScope`] (merging
/// ancestor scopes and surface root modifiers), for code reading
/// [`super::active_modifiers`] / [`super::active_modifier`].
#[derive(Clone, Copy)]
pub(crate) struct ScopeActiveModifiers(Memo<ScopeModifiers>);

impl ScopeActiveModifiers {
    /// The nearest scope's effective modifiers, if a scope is around the
    /// current owner. Reading them subscribes.
    pub(crate) fn nearest() -> Option<ScopeModifiers> {
        if !with_data(|d| d.ambient.scoped()) {
            return None;
        }
        use_context::<ScopeActiveModifiers>().map(|scope| scope.0.get())
    }
}

/// A view that shows itself and everything in it in an appearance of its
/// own, with scoped modifier overrides (resolved via [`ScopeTokenResolver`]),
/// or with direct [`ResolvedTokens`] overrides, whatever the surface shows.
/// It is a view: its `class` and `style` lay it out and draw it.
#[component]
pub fn ThemeScope(props: ThemeScopeProps, _cx: Scope<NoEvent>) -> impl IntoElement {
    let outer = use_context::<ScopeAppearance>();
    let appearance = props.appearance;
    let modifiers = props.modifiers;
    let effective_appearance = computed(move || {
        appearance
            .get()
            .or_else(|| modifiers.get().as_ref().and_then(resolve_scope_appearance))
    });
    let dark = computed(move || match effective_appearance.get() {
        Some(ColorScheme::Dark) => true,
        Some(ColorScheme::Light) => false,
        None => outer.map_or_else(super::ambient::surface_dark, |scope| scope.0.get()),
    });
    let parent_modifiers = use_context::<ScopeActiveModifiers>();
    let effective_modifiers = computed(move || {
        let base =
            parent_modifiers.map_or_else(super::ambient::surface_modifiers, |scope| scope.0.get());
        match modifiers.get() {
            Some(own) if !own.is_empty() => base.merge(&own),
            _ => base,
        }
    });
    let around = use_context::<ScopeTokens>();
    let direct = props.tokens;
    let own = computed(move || {
        let (direct, modifiers) = (direct.get(), modifiers.get());
        if direct.is_none() && modifiers.is_none() {
            return None;
        }
        let parent = around.map_or_else(super::ambient::surface_tokens, |scope| scope.0.get());
        Some(resolve_scoped_tokens(
            &parent,
            direct.as_ref(),
            modifiers.as_ref(),
        ))
    });
    let tokens = computed(move || {
        own.get().unwrap_or_else(|| {
            around.map_or_else(super::ambient::surface_tokens, |scope| scope.0.get())
        })
    });
    with_data(|d| d.ambient.set_scoped());
    provide_context(ScopeAppearance(dark));
    provide_context(ScopeTokens(tokens));
    provide_context(ScopeActiveModifiers(effective_modifiers));
    let mut scope = view();
    scope.node().bind_attr(
        move || own.get(),
        |attrs, tokens| attrs.rare_mut().scope_tokens = tokens,
    );
    scope.node().bind_attr(
        move || effective_appearance.get(),
        |attrs, appearance| {
            attrs.rare_mut().appearance = match appearance {
                Some(ColorScheme::Dark) => Appearance::Dark,
                Some(ColorScheme::Light) => Appearance::Light,
                None => Appearance::System,
            }
        },
    );
    scope.child(props.children)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::color::rgb;

    struct AccentResolver;

    impl ScopeTokenResolver for AccentResolver {
        fn resolve_scope(
            &self,
            base: &Arc<ResolvedTokens>,
            modifiers: &[(String, String)],
        ) -> Arc<ResolvedTokens> {
            let mut next = (**base).clone();
            for (k, v) in modifiers {
                if k == "accent" && v == "sky" {
                    next.insert(
                        "theme.colors.intents.primary.bg",
                        Token::Color(rgb(0x0284c7).into()),
                    );
                }
            }
            Arc::new(next)
        }
    }

    #[test]
    fn scope_token_resolver_resolves_modifiers_and_falls_back_when_unset() {
        let mut base = ResolvedTokens::new();
        base.insert(
            "theme.colors.intents.primary.bg",
            Token::Color(rgb(0x0891b2).into()),
        );
        let base = Arc::new(base);
        let mods = ScopeModifiers::new([("accent", "sky")]);

        // Without resolver: falls back to parent tokens.
        set_scope_token_resolver(None);
        let unresolved = resolve_scoped_tokens(&base, None, Some(&mods));
        assert!(Arc::ptr_eq(&unresolved, &base));

        // With resolver: invokes ScopeTokenResolver::resolve_scope.
        set_scope_token_resolver(Some(Arc::new(AccentResolver)));
        let resolved = resolve_scoped_tokens(&base, None, Some(&mods));
        assert_eq!(
            resolved.color("theme.colors.intents.primary.bg"),
            Some(rgb(0x0284c7).into())
        );

        // Direct tokens override replaces base without mutating parent.
        let mut override_tokens = ResolvedTokens::new();
        override_tokens.insert(
            "theme.colors.surfaces.app",
            Token::Color(rgb(0x18181b).into()),
        );
        let override_tokens = Arc::new(override_tokens);
        let direct = resolve_scoped_tokens(&base, Some(&override_tokens), None);
        assert!(Arc::ptr_eq(&direct, &override_tokens));

        set_scope_token_resolver(None);
    }

    #[test]
    fn scope_modifiers_merge_inherits_and_overrides() {
        let base = ScopeModifiers::new([("colorMode", "light"), ("density", "comfortable")]);
        let child = ScopeModifiers::new([("density", "compact"), ("accent", "sky")]);
        let merged = base.merge(&child);
        assert_eq!(merged.get("colorMode"), Some("light"));
        assert_eq!(merged.get("density"), Some("compact"));
        assert_eq!(merged.get("accent"), Some("sky"));
        assert_eq!(merged.len(), 3);
    }

    #[test]
    fn scope_token_resolver_appearance_for_default_and_custom() {
        let mods = ScopeModifiers::new([("colorMode", "dark")]);

        // Default trait method returns None.
        set_scope_token_resolver(Some(Arc::new(AccentResolver)));
        assert_eq!(resolve_scope_appearance(&mods), None);

        struct ModeResolver;
        impl ScopeTokenResolver for ModeResolver {
            fn resolve_scope(
                &self,
                base: &Arc<ResolvedTokens>,
                _modifiers: &[(String, String)],
            ) -> Arc<ResolvedTokens> {
                Arc::clone(base)
            }

            fn appearance_for(&self, modifiers: &[(String, String)]) -> Option<ColorScheme> {
                modifiers
                    .iter()
                    .rev()
                    .find(|(k, _)| k == "colorMode")
                    .and_then(|(_, v)| match v.as_str() {
                        "dark" => Some(ColorScheme::Dark),
                        "light" => Some(ColorScheme::Light),
                        _ => None,
                    })
            }
        }

        set_scope_token_resolver(Some(Arc::new(ModeResolver)));
        assert_eq!(resolve_scope_appearance(&mods), Some(ColorScheme::Dark));
        assert_eq!(
            resolve_scope_appearance(&ScopeModifiers::new([("density", "compact")])),
            None
        );
        set_scope_token_resolver(None);
    }

    #[test]
    fn nested_theme_scope_inherits_and_overrides_modifiers_reactively() {
        use std::cell::Cell;
        use std::rc::Rc;

        use crate::element::{
            Runtime, active_modifier, active_modifiers, create_root, effect, set_surface_modifiers,
            signal, surface_modifiers,
        };

        let runtime = Runtime::default();
        let _entered = runtime.enter();
        runtime.set_environment(crate::element::Environment::default());
        set_surface_modifiers(ScopeModifiers::new([
            ("colorMode", "light"),
            ("density", "comfortable"),
            ("os", "macos"),
        ]));

        let root_density_runs = Rc::new(Cell::new(0u32));
        let root_density_value = Rc::new(RefCell::new(None::<String>));
        let outer_mods = Rc::new(RefCell::new(ScopeModifiers::default()));
        let inner_mods = Rc::new(RefCell::new(ScopeModifiers::default()));
        let inner_density = signal(ScopeModifiers::new([("density", "compact")]));

        let _root = create_root(|| {
            // Surface-level granular subscription to `density`.
            let runs = Rc::clone(&root_density_runs);
            let value = Rc::clone(&root_density_value);
            effect(move || {
                runs.set(runs.get() + 1);
                *value.borrow_mut() = active_modifier("density");
            });

            // Outer scope overrides `colorMode`, inherits `density` and `os`.
            let _outer = create_root(|| {
                let outer_base = computed(move || {
                    surface_modifiers().merge(&ScopeModifiers::new([("colorMode", "dark")]))
                });
                with_data(|d| d.ambient.set_scoped());
                provide_context(ScopeActiveModifiers(outer_base));

                let out_ref = Rc::clone(&outer_mods);
                effect(move || {
                    *out_ref.borrow_mut() = active_modifiers();
                });

                // Inner scope overrides `density` reactively and adds `accent`,
                // inheriting `colorMode: dark` from outer and `os: macos` from surface.
                let _inner = create_root(|| {
                    let parent = use_context::<ScopeActiveModifiers>();
                    let merged = computed(move || {
                        let base = parent.map_or_else(surface_modifiers, |s| s.0.get());
                        base.merge(&inner_density.get())
                    });
                    provide_context(ScopeActiveModifiers(merged));
                    let in_ref = Rc::clone(&inner_mods);
                    effect(move || {
                        *in_ref.borrow_mut() = active_modifiers();
                    });
                });
            });
        });

        assert_eq!(root_density_runs.get(), 1);
        assert_eq!(root_density_value.borrow().as_deref(), Some("comfortable"));
        assert_eq!(outer_mods.borrow().get("colorMode"), Some("dark"));
        assert_eq!(outer_mods.borrow().get("density"), Some("comfortable"));
        assert_eq!(outer_mods.borrow().get("os"), Some("macos"));
        assert_eq!(inner_mods.borrow().get("colorMode"), Some("dark"));
        assert_eq!(inner_mods.borrow().get("density"), Some("compact"));
        assert_eq!(inner_mods.borrow().get("os"), Some("macos"));

        // Changing an unrelated surface modifier (`os`) does NOT re-run the
        // granular `active_modifier("density")` subscriber at the root, while
        // both nested scopes see the new inherited `os` value.
        set_surface_modifiers(ScopeModifiers::new([
            ("colorMode", "light"),
            ("density", "comfortable"),
            ("os", "windows"),
        ]));
        assert_eq!(root_density_runs.get(), 1);
        assert_eq!(outer_mods.borrow().get("os"), Some("windows"));
        assert_eq!(inner_mods.borrow().get("os"), Some("windows"));

        // Updating the inner scope's reactive modifier signal updates only the inner scope.
        inner_density.set(ScopeModifiers::new([
            ("density", "spacious"),
            ("accent", "sky"),
        ]));
        assert_eq!(outer_mods.borrow().get("density"), Some("comfortable"));
        assert_eq!(inner_mods.borrow().get("density"), Some("spacious"));
        assert_eq!(inner_mods.borrow().get("accent"), Some("sky"));
    }
}

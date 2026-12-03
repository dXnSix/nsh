//! Runtime reflection over NSH's Tailwind parser tables.
//!
//! Exposes the namespaces, utility prefixes, static keywords, and variants
//! accepted by the runtime parser directly from its own tables so tooling,
//! autocomplete, and inspector dropdowns stay in sync with the engine.

use std::sync::LazyLock;

use super::{GROUP_VARIANT_STATES, IGNORED_KEYWORDS, STATIC_VARIANTS, Theme, theme, utilities};

/// Metadata for a Tailwind theme namespace (e.g. `"spacing-"` -> `["gap-", "p-", ...]`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NamespaceMeta {
    /// Optional token prefix stripped for this namespace (always ends with `-`, e.g. `"spacing-"`).
    pub prefix: &'static str,
    /// The utility prefixes served by this namespace (each ends with `-`, e.g. `"gap-"`).
    pub utilities: &'static [&'static str],
    /// The token value types accepted by this namespace.
    pub accepts: &'static [nsh_theme::ValueType],
}

/// Metadata for a prefixed Tailwind utility (e.g. `"gap-"`, `"bg-"`, `"rounded-"`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UtilityPrefixMeta {
    /// The utility prefix including its trailing hyphen (e.g. `"gap-"`).
    pub prefix: &'static str,
    /// The primary theme namespace serving this utility, if any (e.g. `Some("spacing-")`).
    pub namespace: Option<&'static str>,
    /// Whether this utility accepts color values (e.g. `bg-red-500`, `text-primary`).
    pub accepts_color: bool,
    /// Whether this utility accepts spacing steps (e.g. `gap-4`, `p-2`, `w-16`).
    pub accepts_spacing: bool,
}

fn leak_str(s: String) -> &'static str {
    Box::leak(s.into_boxed_str())
}

fn leak_with_dash(raw: &str) -> &'static str {
    leak_str(format!("{raw}-"))
}

static NAMESPACE_META: LazyLock<Vec<NamespaceMeta>> = LazyLock::new(|| {
    theme::NAMESPACES
        .iter()
        .map(|ns| {
            let utilities: Vec<&'static str> =
                ns.utilities.iter().map(|u| leak_with_dash(u)).collect();
            NamespaceMeta {
                prefix: ns.prefix,
                utilities: Box::leak(utilities.into_boxed_slice()),
                accepts: ns.accepts,
            }
        })
        .collect()
});

static UTILITY_PREFIX_META: LazyLock<Vec<UtilityPrefixMeta>> = LazyLock::new(|| {
    let default_theme = Theme::default();
    let mut out = Vec::with_capacity(utilities::PREFIXES.len());
    for &(raw_prefix, _) in utilities::PREFIXES {
        let prefix = leak_with_dash(raw_prefix);
        let namespace = theme::NAMESPACES
            .iter()
            .find(|ns| ns.utilities.contains(&raw_prefix))
            .map(|ns| ns.prefix);
        let accepts_color =
            utilities::parse(&default_theme, &format!("{raw_prefix}-red-500")).is_some();
        let accepts_spacing = namespace == Some("spacing-")
            || utilities::parse(&default_theme, &format!("{raw_prefix}-px")).is_some();
        out.push(UtilityPrefixMeta {
            prefix,
            namespace,
            accepts_color,
            accepts_spacing,
        });
    }
    out
});

static STATIC_KEYWORDS_LIST: LazyLock<Vec<&'static str>> = LazyLock::new(|| {
    let mut out: Vec<&'static str> = Vec::with_capacity(
        utilities::KEYWORDS.len() + utilities::BARE_KEYWORDS.len() + IGNORED_KEYWORDS.len() + 3,
    );
    let mut push_unique = |kw: &'static str| {
        if !out.contains(&kw) {
            out.push(kw);
        }
    };
    for &kw in utilities::KEYWORDS {
        push_unique(kw);
    }
    for &kw in &["grow-0", "shrink-0", "group"] {
        push_unique(kw);
    }
    for &kw in utilities::BARE_KEYWORDS {
        push_unique(kw);
    }
    for &kw in IGNORED_KEYWORDS {
        push_unique(kw);
    }
    out
});

static VARIANTS_LIST: LazyLock<Vec<&'static str>> = LazyLock::new(|| {
    let default_theme = Theme::default();
    let mut out: Vec<&'static str> = Vec::with_capacity(
        STATIC_VARIANTS.len() + default_theme.breakpoints.len() * 2 + GROUP_VARIANT_STATES.len(),
    );
    let mut push_unique = |v: &'static str| {
        if !out.contains(&v) {
            out.push(v);
        }
    };
    for &v in STATIC_VARIANTS {
        push_unique(v);
    }
    for (bp, _, _) in &default_theme.breakpoints {
        push_unique(leak_str(bp.to_string()));
        push_unique(leak_str(format!("max-{bp}")));
    }
    for &(state_name, _, _) in GROUP_VARIANT_STATES {
        push_unique(leak_str(format!("group-{state_name}")));
    }
    out
});

/// Every theme namespace and the utility prefixes it serves, derived directly
/// from the runtime namespace table.
pub fn namespaces() -> &'static [NamespaceMeta] {
    &NAMESPACE_META
}

/// Every prefixed utility supported by the runtime parser, with its theme
/// namespace and value-kind capabilities.
pub fn utility_prefixes() -> &'static [UtilityPrefixMeta] {
    &UTILITY_PREFIX_META
}

/// Every static (valueless) utility keyword accepted by the runtime parser.
pub fn static_keywords() -> &'static [&'static str] {
    &STATIC_KEYWORDS_LIST
}

/// Every built-in state, structural, device, platform, group, and breakpoint
/// variant accepted by the runtime parser.
pub fn variants() -> &'static [&'static str] {
    &VARIANTS_LIST
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tailwind::{Theme, parse};

    #[test]
    fn every_static_keyword_parses_with_zero_unknowns() {
        let theme = Theme::default();
        let keywords = static_keywords();
        assert!(
            keywords.len() > 100,
            "expected >100 keywords, got {}",
            keywords.len()
        );
        for expected in [
            "flex",
            "flex-row",
            "flex-col",
            "items-center",
            "justify-between",
            "shrink-0",
            "truncate",
            "hidden",
            "relative",
            "absolute",
            "overflow-hidden",
            "group",
            "border",
            "rounded",
        ] {
            assert!(
                keywords.contains(&expected),
                "missing static keyword `{expected}`"
            );
        }
        let mut seen = std::collections::HashSet::new();
        for &kw in keywords {
            assert!(seen.insert(kw), "duplicate static keyword `{kw}`");
            let parsed = parse(&theme, kw);
            assert!(
                parsed.unknown().is_empty(),
                "static keyword `{kw}` produced unknown tokens: {:?}",
                parsed.unknown()
            );
        }
    }

    #[test]
    fn namespaces_match_runtime_table_and_include_core_families() {
        let ns = namespaces();
        assert_eq!(ns.len(), theme::NAMESPACES.len());

        let find = |prefix: &str| {
            ns.iter()
                .find(|n| n.prefix == prefix)
                .unwrap_or_else(|| panic!("missing namespace `{prefix}`"))
        };

        let spacing = find("spacing-");
        for u in ["gap-", "p-", "px-", "py-", "w-", "h-"] {
            assert!(
                spacing.utilities.contains(&u),
                "spacing- missing `{u}`: {:?}",
                spacing.utilities
            );
        }
        assert!(find("radius-").utilities.contains(&"rounded-"));
        assert!(find("text-").utilities.contains(&"text-"));
        assert!(find("shadow-").utilities.contains(&"shadow-"));
        assert!(find("blur-").utilities.contains(&"blur-"));

        for entry in ns {
            assert!(
                entry.prefix.ends_with('-'),
                "namespace prefix must end with `-`: {}",
                entry.prefix
            );
            for &u in entry.utilities {
                assert!(u.ends_with('-'), "utility must end with `-`: {u}");
            }
        }
    }

    #[test]
    fn utility_prefixes_report_namespaces_and_capabilities() {
        let prefixes = utility_prefixes();
        assert_eq!(prefixes.len(), utilities::PREFIXES.len());

        let find = |prefix: &str| {
            prefixes
                .iter()
                .find(|p| p.prefix == prefix)
                .unwrap_or_else(|| panic!("missing utility prefix `{prefix}`"))
        };

        let gap = find("gap-");
        assert_eq!(gap.namespace, Some("spacing-"));
        assert!(!gap.accepts_color);
        assert!(gap.accepts_spacing);

        let bg = find("bg-");
        assert_eq!(bg.namespace, Some("background-image-"));
        assert!(bg.accepts_color);
        assert!(!bg.accepts_spacing);

        let text = find("text-");
        assert_eq!(text.namespace, Some("text-"));
        assert!(text.accepts_color);
        assert!(!text.accepts_spacing);

        let rounded = find("rounded-");
        assert_eq!(rounded.namespace, Some("radius-"));
        assert!(!rounded.accepts_color);
        assert!(!rounded.accepts_spacing);

        let border = find("border-");
        assert_eq!(border.namespace, None);
        assert!(border.accepts_color);
        assert!(!border.accepts_spacing);

        let p = find("p-");
        assert_eq!(p.namespace, Some("spacing-"));
        assert!(!p.accepts_color);
        assert!(p.accepts_spacing);
    }

    #[test]
    fn variants_include_core_variants_and_parse_cleanly() {
        let theme = Theme::default();
        let all = variants();
        for expected in [
            "hover",
            "active",
            "focus",
            "focus-visible",
            "disabled",
            "selected",
            "checked",
            "dark",
            "sm",
            "md",
            "lg",
            "xl",
            "2xl",
            "group-hover",
        ] {
            assert!(all.contains(&expected), "missing variant `{expected}`");
        }
        let mut seen = std::collections::HashSet::new();
        for &v in all {
            assert!(seen.insert(v), "duplicate variant `{v}`");
            let utility = match v {
                "selection" => "bg-red-500",
                "placeholder" => "text-red-500",
                _ => "flex",
            };
            let class = format!("{v}:{utility}");
            let parsed = parse(&theme, &class);
            assert!(
                parsed.unknown().is_empty(),
                "variant `{v}` failed to parse `{class}`: {:?}",
                parsed.unknown()
            );
        }
    }
}

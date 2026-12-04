//! Token `hidden` / `scopes` metadata and 3-layer resolution (`resolve_layered`).

use std::collections::HashMap;

use nsh_theme::{
    Color, ThemeDocument, Token, Value, ValueType, code, read, resolve_layered, write,
};

use super::{clean, codes, one};

fn hex(text: &str) -> Value {
    Value::Color(Color::from_hex(text).unwrap())
}

fn sel(pairs: &[(&str, &str)]) -> HashMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect()
}

// ---------------------------------------------------------------------------
// Token `hidden` & `scopes`

#[test]
fn hidden_and_scopes_round_trip_and_omit_defaults() {
    let mut doc = ThemeDocument::new();
    doc.insert_token(
        "plain",
        Token::new(ValueType::Color, hex("#ffffff")),
    );
    doc.insert_token(
        "primitive.gray.900",
        Token::new(ValueType::Color, hex("#111827")).with_hidden(true),
    );
    doc.insert_token(
        "surface.panel",
        Token::new(ValueType::Color, Value::Reference("primitive.gray.900".into()))
            .with_scopes(["FRAME_FILL", "SHAPE_FILL"]),
    );
    doc.insert_token(
        "design.surface.panel",
        Token::new(ValueType::Color, Value::Reference("surface.panel".into()))
            .with_hidden(true)
            .with_scopes(["FRAME_FILL"]),
    );

    let json = write(&doc);
    let parsed: serde_json::Value = serde_json::from_str(&json).unwrap();

    // Defaults (`hidden: false`, `scopes: []`) are omitted in JSON.
    assert!(parsed["tokens"]["plain"].get("hidden").is_none());
    assert!(parsed["tokens"]["plain"].get("scopes").is_none());

    assert_eq!(parsed["tokens"]["primitive.gray.900"]["hidden"], true);
    assert!(parsed["tokens"]["primitive.gray.900"].get("scopes").is_none());

    assert!(parsed["tokens"]["surface.panel"].get("hidden").is_none());
    assert_eq!(
        parsed["tokens"]["surface.panel"]["scopes"],
        serde_json::json!(["FRAME_FILL", "SHAPE_FILL"])
    );

    assert_eq!(parsed["tokens"]["design.surface.panel"]["hidden"], true);
    assert_eq!(
        parsed["tokens"]["design.surface.panel"]["scopes"],
        serde_json::json!(["FRAME_FILL"])
    );

    let back = clean(&json).document;
    assert_eq!(back, doc);
    assert!(!back.token("plain").unwrap().hidden);
    assert!(back.token("plain").unwrap().scopes.is_empty());
    assert!(back.token("primitive.gray.900").unwrap().hidden);
    assert_eq!(
        back.token("surface.panel").unwrap().scopes,
        vec!["FRAME_FILL".to_owned(), "SHAPE_FILL".to_owned()]
    );
}

#[test]
fn hidden_false_in_existing_json_reads_cleanly_and_omits_on_write() {
    let text = r##"{
        "tokens": {
            "ink": { "kind": "color", "value": "#111111", "hidden": false, "scopes": [] }
        }
    }"##;
    let doc = clean(text).document;
    let tok = doc.token("ink").unwrap();
    assert!(!tok.hidden);
    assert!(tok.scopes.is_empty());

    let out = write(&doc);
    assert!(!out.contains("\"hidden\""));
    assert!(!out.contains("\"scopes\""));
}

#[test]
fn invalid_hidden_or_scopes_produces_bad_value_diagnostic() {
    let r = one(
        r##"{ "tokens": { "a": { "kind": "color", "value": "#111111", "hidden": "yes" } } }"##,
        code::BAD_VALUE,
        "/tokens/a",
    );
    assert!(r.document.tokens.is_empty());

    let r = one(
        r##"{ "tokens": { "a": { "kind": "color", "value": "#111111", "scopes": "FRAME_FILL" } } }"##,
        code::BAD_VALUE,
        "/tokens/a",
    );
    assert!(r.document.tokens.is_empty());

    let r = one(
        r##"{ "tokens": { "a": { "kind": "color", "value": "#111111", "scopes": ["FRAME_FILL", 42] } } }"##,
        code::BAD_VALUE,
        "/tokens/a/scopes/1",
    );
    assert!(r.document.tokens.is_empty());
}

// ---------------------------------------------------------------------------
// 3-Layer Resolution (`resolve_layered`)

const MODULE_DESIGN: &str = r##"{
    "name": "design",
    "tokens": {
        "design.surface.panel": { "kind": "color", "value": "#ffffff", "hidden": true },
        "design.text.primary": { "kind": "color", "value": "#111111", "hidden": true },
        "design.accent": { "kind": "color", "value": "#2563eb", "hidden": true },
        "design.gap": { "kind": "number", "value": 8, "hidden": true }
    },
    "modifiers": {
        "colorMode": {
            "default": "light",
            "contexts": {
                "light": {},
                "dark": {
                    "design.surface.panel": "#18181b",
                    "design.text.primary": "#fafafa",
                    "design.accent": "#60a5fa"
                }
            }
        },
        "density": {
            "default": "regular",
            "contexts": {
                "regular": { "design.gap": 8 },
                "compact": { "design.gap": 4 }
            }
        }
    },
    "resolutionOrder": ["colorMode", "density"]
}"##;

const WORKSPACE_BASE_ALIAS: &str = r##"{
    "name": "App",
    "tokens": {
        "surface.panel": { "kind": "color", "value": "#f4f4f5" },
        "brand.blue": { "kind": "color", "value": "#0ea5e9" },
        "brand.emerald": { "kind": "color", "value": "#10b981" },
        "intent.accent": { "kind": "color", "value": "{brand.blue}" },
        "design.surface.panel": { "kind": "color", "value": "{surface.panel}", "hidden": true },
        "design.accent": { "kind": "color", "value": "{intent.accent}", "hidden": true }
    },
    "modifiers": {
        "colorMode": {
            "default": "light",
            "contexts": {
                "light": {},
                "dark": {
                    "surface.panel": "#09090b",
                    "brand.blue": "#38bdf8",
                    "brand.emerald": "#34d399"
                }
            }
        },
        "accent": {
            "default": "blue",
            "contexts": {
                "blue": { "intent.accent": "{brand.blue}" },
                "emerald": { "intent.accent": "{brand.emerald}" }
            }
        }
    },
    "resolutionOrder": ["colorMode", "accent"]
}"##;

#[test]
fn unoverridden_module_switches_between_light_and_dark() {
    let module = clean(MODULE_DESIGN).document;
    let workspace = ThemeDocument::new();

    let (light, diags) = resolve_layered(&[&module], &workspace, &sel(&[("colorMode", "light")]), None);
    assert!(diags.is_empty(), "{diags:#?}");
    assert_eq!(light.get("design.surface.panel"), Some(&hex("#ffffff")));
    assert_eq!(light.get("design.text.primary"), Some(&hex("#111111")));

    let (dark, diags) = resolve_layered(&[&module], &workspace, &sel(&[("colorMode", "dark")]), None);
    assert!(diags.is_empty(), "{diags:#?}");
    assert_eq!(dark.get("design.surface.panel"), Some(&hex("#18181b")));
    assert_eq!(dark.get("design.text.primary"), Some(&hex("#fafafa")));
}

#[test]
fn single_workspace_base_alias_tracks_workspace_light_dark_and_accent_without_module_clobber() {
    let module = clean(MODULE_DESIGN).document;
    let workspace = clean(WORKSPACE_BASE_ALIAS).document;

    // Light + blue
    let (res, diags) = resolve_layered(
        &[&module],
        &workspace,
        &sel(&[("colorMode", "light"), ("accent", "blue")]),
        None,
    );
    assert!(diags.is_empty(), "{diags:#?}");
    assert_eq!(res.get("design.surface.panel"), Some(&hex("#f4f4f5")));
    assert_eq!(res.get("design.accent"), Some(&hex("#0ea5e9")));
    // Un-overridden module token stays module's light default.
    assert_eq!(res.get("design.text.primary"), Some(&hex("#111111")));

    // Dark + emerald:
    // Layer 1 module dark sets design.surface.panel = #18181b and design.accent = #60a5fa,
    // BUT Layer 2 workspace base aliases {surface.panel} / {intent.accent} sit ABOVE Layer 1
    // and resolve against Layer 3 workspace dark + emerald!
    let (res, diags) = resolve_layered(
        &[&module],
        &workspace,
        &sel(&[("colorMode", "dark"), ("accent", "emerald")]),
        None,
    );
    assert!(diags.is_empty(), "{diags:#?}");
    assert_eq!(res.get("design.surface.panel"), Some(&hex("#09090b")));
    assert_eq!(res.get("design.accent"), Some(&hex("#34d399")));
    // Un-overridden module token still switches via Layer 1 dark!
    assert_eq!(res.get("design.text.primary"), Some(&hex("#fafafa")));
}

#[test]
fn per_mode_workspace_override_wins_over_base_alias() {
    let module = clean(MODULE_DESIGN).document;
    let mut workspace = clean(WORKSPACE_BASE_ALIAS).document;
    // Add an explicit Layer 3 dark override for `design.surface.panel`.
    workspace
        .modifiers
        .get_mut("colorMode")
        .unwrap()
        .contexts
        .get_mut("dark")
        .unwrap()
        .set("design.surface.panel", hex("#27272a"));

    let (light, diags) = resolve_layered(&[&module], &workspace, &sel(&[("colorMode", "light")]), None);
    assert!(diags.is_empty(), "{diags:#?}");
    assert_eq!(light.get("design.surface.panel"), Some(&hex("#f4f4f5")));

    let (dark, diags) = resolve_layered(&[&module], &workspace, &sel(&[("colorMode", "dark")]), None);
    assert!(diags.is_empty(), "{diags:#?}");
    assert_eq!(dark.get("design.surface.panel"), Some(&hex("#27272a")));
}

#[test]
fn unmatched_module_modifier_falls_back_to_default_context() {
    let module = clean(MODULE_DESIGN).document;
    let workspace = ThemeDocument::new();

    // No density picked -> uses module default ("regular" => 8).
    let (res, diags) = resolve_layered(&[&module], &workspace, &sel(&[]), None);
    assert!(diags.is_empty(), "{diags:#?}");
    assert_eq!(res.get("design.gap"), Some(&Value::Number(8.0)));

    // Exact match -> picks "compact" => 4.
    let (res, diags) = resolve_layered(&[&module], &workspace, &sel(&[("density", "compact")]), None);
    assert!(diags.is_empty(), "{diags:#?}");
    assert_eq!(res.get("design.gap"), Some(&Value::Number(4.0)));

    // Unknown context for module modifier -> falls back cleanly to default ("regular" => 8), no error.
    let (res, diags) = resolve_layered(&[&module], &workspace, &sel(&[("density", "ultra")]), None);
    assert!(diags.is_empty(), "{diags:#?}");
    assert_eq!(res.get("design.gap"), Some(&Value::Number(8.0)));
}

#[test]
fn color_mode_hint_matches_workspace_theme_modifier_to_module_color_mode() {
    let module = clean(MODULE_DESIGN).document;
    let workspace = clean(
        r##"{
            "name": "CustomThemeMod",
            "tokens": {
                "surface.app": { "kind": "color", "value": "#ffffff" }
            },
            "modifiers": {
                "theme": {
                    "default": "daylight",
                    "contexts": {
                        "daylight": {},
                        "midnight": { "surface.app": "#050505" }
                    }
                }
            },
            "resolutionOrder": ["theme"]
        }"##,
    )
    .document;

    let hint = Some(("theme", "daylight", "midnight"));

    let (light, diags) = resolve_layered(&[&module], &workspace, &sel(&[("theme", "daylight")]), hint);
    assert!(diags.is_empty(), "{diags:#?}");
    assert_eq!(light.get("surface.app"), Some(&hex("#ffffff")));
    assert_eq!(light.get("design.surface.panel"), Some(&hex("#ffffff")));

    let (dark, diags) = resolve_layered(&[&module], &workspace, &sel(&[("theme", "midnight")]), hint);
    assert!(diags.is_empty(), "{diags:#?}");
    assert_eq!(dark.get("surface.app"), Some(&hex("#050505")));
    // Module's `colorMode: dark` activated via `color_mode_hint`!
    assert_eq!(dark.get("design.surface.panel"), Some(&hex("#18181b")));
    assert_eq!(dark.get("design.text.primary"), Some(&hex("#fafafa")));
}

#[test]
fn layered_reports_cycles_and_missing_references() {
    let module = clean(MODULE_DESIGN).document;
    let mut workspace = ThemeDocument::new();
    // Create a cross-layer cycle: a -> {b}, b -> {a}
    workspace.insert_token(
        "a",
        Token::new(ValueType::Color, Value::Reference("b".into())),
    );
    workspace.insert_token(
        "b",
        Token::new(ValueType::Color, Value::Reference("a".into())),
    );
    // Missing reference on an override falls back to Layer 1 module default and reports diagnostic.
    workspace.insert_token(
        "design.text.primary",
        Token::new(ValueType::Color, Value::Reference("no.such.token".into())),
    );

    let (resolved, diags) = resolve_layered(&[&module], &workspace, &sel(&[]), None);
    let diag_codes = codes(&diags);
    assert!(diag_codes.contains(&code::REFERENCE_MISSING), "{diags:#?}");
    assert!(diag_codes.contains(&code::REFERENCE_CYCLE), "{diags:#?}");
    assert_eq!(resolved.diagnostics, diags);
    // Because Layer 2 override had a missing ref, Layer 1 module default survives underneath.
    assert_eq!(resolved.get("design.text.primary"), Some(&hex("#111111")));
}

#[test]
fn read_legacy_document_without_hidden_or_scopes_stays_backward_compatible() {
    let doc = read(
        r##"{
            "tokens": {
                "bg": { "kind": "color", "value": "#ffffff", "doc": "App background." }
            }
        }"##,
    );
    assert!(doc.diagnostics.is_empty(), "{:#?}", doc.diagnostics);
    let tok = doc.document.token("bg").unwrap();
    assert!(!tok.hidden);
    assert!(tok.scopes.is_empty());
    assert_eq!(tok.doc.as_deref(), Some("App background."));
}

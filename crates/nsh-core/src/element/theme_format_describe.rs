//! Describe in the theme format (TOOL-TYPES): `FORMAT` 9 carries each set's
//! theme documents with the fallback marked and its component look schemas;
//! the toolchain takes the active document as the core does; a `FORMAT` 6
//! description is refused, naming both formats.

use serde_json::Value;

use super::description::{
    Description, FORMAT, SetDescription, ThemeDocumentDescription, VERSION, look_schemas,
};
use crate::element::{ComponentLookSchema, LookFieldSchema, LookFieldType, Registry};

const OWN: &str = r##"{ "tokens": { "panel": { "kind": "color", "value": "#222222" } } }"##;

const FALLBACK: &str = r##"{
    "tokens": { "surface": { "kind": "color", "value": "#ffffff" } }
}"##;

fn kit_schema() -> ComponentLookSchema {
    ComponentLookSchema {
        library: "ds/native".into(),
        component: "Banner".into(),
        axes: Vec::new(),
        fields: vec![
            LookFieldSchema {
                name: "banner".into(),
                field_type: LookFieldType::Color,
                doc: Some("A banner's surface.".into()),
            },
            LookFieldSchema {
                name: "chipRadius".into(),
                field_type: LookFieldType::Number,
                doc: None,
            },
        ],
    }
}

fn set(
    specifier: &'static str,
    own: Option<&'static str>,
    fallback: Option<&'static str>,
) -> Registry {
    let mut registry = Registry::ui_set(specifier);
    if let Some(own) = own {
        registry.theme_document(own);
    }
    if let Some(fallback) = fallback {
        registry.fallback_theme_document(fallback);
    }
    registry
}

#[test]
fn the_format_is_9() {
    assert_eq!(FORMAT, 9);
    let text = Description::of(&[set("ds/native", Some(OWN), None)]).to_json();
    let value: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(value["format"], 9);
}

#[test]
fn a_format_6_description_is_refused_naming_both_formats() {
    let text = Description::of(&[set("ds/native", Some(OWN), None)]).to_json();
    let mut value: Value = serde_json::from_str(&text).unwrap();
    value["format"] = 6.into();
    let error = Description::from_json(&value.to_string()).unwrap_err();
    assert!(error.contains("format 6"), "{error}");
    assert!(error.contains(&format!("format {FORMAT}")), "{error}");
    // A format 6 set's documents were plain strings: no reader of a later
    // format takes them for documents.
    value["format"] = FORMAT.into();
    value["sets"][0]["theme_documents"] = serde_json::json!([OWN]);
    let error = Description::from_json(&value.to_string()).unwrap_err();
    assert!(
        error.contains("theme_documents[0] is not an object"),
        "{error}"
    );
}

#[test]
fn a_sets_documents_are_described_with_the_fallback_marked() {
    let registry = set("ds/native", Some(OWN), Some(FALLBACK));
    let described = SetDescription::of(&registry).unwrap();
    assert_eq!(
        described.theme_documents,
        [
            ThemeDocumentDescription::new(OWN, false),
            ThemeDocumentDescription::new(FALLBACK, true),
        ]
    );
    let sets = vec![described];
    let description = Description {
        nsh: VERSION.into(),
        look_schemas: look_schemas(&sets),
        sets,
    };
    let text = description.to_json();
    let value: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(value["sets"][0]["theme_documents"][1]["fallback"], true);
    assert_eq!(Description::from_json(&text).unwrap(), description);
    // A set with a fallback alone, as `nsh/base` is, describes it so.
    let base = SetDescription::of(&nsh_base_like()).unwrap();
    assert!(base.theme_documents.iter().all(|d| d.fallback));
}

/// A set that registers only a fallback, as `nsh/base` does.
fn nsh_base_like() -> Registry {
    set("base/native", None, Some(FALLBACK))
}

#[test]
fn look_schemas_carry_fields_and_round_trip() {
    let mut registry = Registry::ui_set("ds/native");
    registry.look_schemas([kit_schema()]);
    let described = SetDescription::of(&registry).unwrap();
    assert_eq!(described.look_schemas, [kit_schema()]);
    let text = Description::of(std::slice::from_ref(&registry)).to_json();
    let value: Value = serde_json::from_str(&text).unwrap();
    let schemas = &value["sets"][0]["lookSchemas"];
    assert_eq!(schemas[0]["library"], "ds/native");
    assert_eq!(schemas[0]["component"], "Banner");
    assert_eq!(schemas[0]["fields"][0]["fieldType"], "color");
    assert_eq!(schemas[0]["fields"][1]["fieldType"], "number");
    assert!(value["lookSchemas"].as_array().unwrap().len() >= 2);
    let read = Description::from_json(&text).unwrap();
    assert_eq!(read.sets[0].look_schemas, described.look_schemas);
}

#[test]
fn the_toolchain_takes_a_sets_own_document_before_any_fallback() {
    let described = |sets: &[Registry]| -> Vec<SetDescription> {
        sets.iter().map(SetDescription::from).collect()
    };
    // The fallback set comes first in the host's order; a set's own
    // document is active all the same.
    let sets = described(&[nsh_base_like(), set("ds/native", Some(OWN), None)]);
    let (document, said) = super::description::theme_document(&sets);
    let document = document.unwrap();
    assert!(document.token("panel").is_some());
    assert!(document.token("surface").is_none());
    assert!(said.is_empty(), "{said:?}");
    // Without a set's own, the fallback.
    let (document, _) = super::description::theme_document(&described(&[nsh_base_like()]));
    assert!(document.unwrap().token("surface").is_some());
    // Without either, none.
    let (none, _) = super::description::theme_document(&described(&[set("x/native", None, None)]));
    assert!(none.is_none());
}

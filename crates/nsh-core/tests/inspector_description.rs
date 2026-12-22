//! Round-trip and backward-compatibility tests for `PropInspectorMeta` inside `SetDescription`
//! (`description.json`) and `declarations()` (`.d.ts`) (`REQ-02`).

use nsh_core::element::{
    DECLARATIONS, IntoElement, NoEvent, PropEditor, PropInspectorMeta, Props, Registry, Scope,
    VisibleWhen, VisibleWhenValue, component, declarations,
    description::{Description, SetDescription},
    view,
};

#[derive(Clone, PartialEq, Props)]
struct MeterProps {
    /// Internal key.
    #[inspector(hidden)]
    internal_key: String,
    /// Progress value.
    #[inspector(editor = "slider", min = 0.0, max = 1.0, step = 0.1, group = "Value")]
    value: f64,
    /// Optional caption shown when value is truthy.
    #[inspector(editor = "input", visible_when(prop = "value", truthy))]
    caption: Option<String>,
}

/// Simple meter component.
#[component]
fn Meter(_props: MeterProps, _cx: Scope<NoEvent>) -> impl IntoElement {
    view()
}

#[test]
fn set_description_serializes_inspector_metadata_and_stays_backward_compatible() {
    let mut reg = Registry::ui_set("test/meter");
    reg.register::<Meter>();

    let set = SetDescription::of(&reg).expect("set description");
    assert_eq!(set.component_types.len(), 1);
    let meter = &set.component_types[0];
    assert_eq!(meter.name, "Meter");
    if !DECLARATIONS {
        assert!(meter.inspector.is_empty());
        return;
    }
    assert_eq!(
        meter.inspector.get("value"),
        Some(&PropInspectorMeta {
            editor: Some(PropEditor::Slider {
                min: 0.0,
                max: 1.0,
                soft_min: None,
                soft_max: None,
                step: Some(0.1),
                unit: None,
            }),
            group: Some("Value".into()),
            ..PropInspectorMeta::default()
        })
    );
    assert_eq!(
        meter.inspector.get("caption"),
        Some(&PropInspectorMeta {
            editor: Some(PropEditor::Input),
            visible_when: Some(VisibleWhen::Truthy {
                prop: "value".into(),
                truthy: true,
            }),
            ..PropInspectorMeta::default()
        })
    );

    let desc = Description::of(&[reg.clone()]);
    let json_text = desc.to_json();
    let parsed = Description::from_json(&json_text).expect("round-trip JSON");
    assert_eq!(parsed, desc);

    // Older format-10 descriptions without `"inspector"` still parse cleanly.
    let mut raw: serde_json::Value = serde_json::from_str(&json_text).expect("json value");
    raw["sets"][0]["componentTypes"][0]
        .as_object_mut()
        .expect("componentTypes object")
        .remove("inspector");
    let legacy = Description::from_json(&raw.to_string()).expect("legacy format-10 parses");
    assert!(legacy.sets[0].component_types[0].inspector.is_empty());

    // `.d.ts` fallback emits equivalent `Hidden<T>` and `Inspector<T, ...>` declarations.
    let dts = declarations(&reg, &[]);
    assert!(dts.contains("internalKey: Hidden<string>;"), "{dts}");
    assert!(
        dts.contains(r#"value: Inspector<number, { readonly editor: "slider"; readonly min: 0; readonly max: 1; readonly step: 0.1; readonly group: "Value" }>;"#),
        "{dts}"
    );
    assert!(
        dts.contains(r#"caption?: Inspector<string | null, { readonly editor: "input"; readonly visibleWhen: { readonly prop: "value"; readonly truthy: true } }>;"#),
        "{dts}"
    );
    let _ = VisibleWhenValue::Bool(true);
}

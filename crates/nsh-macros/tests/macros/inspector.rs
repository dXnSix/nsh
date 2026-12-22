//! Integration tests for `#[inspector(...)]` on `#[derive(Props)]`, `SetDescription` JSON
//! serialization, and generated `.d.ts` declarations (`REQ-01`, `REQ-02`).

use nsh_core::element::{
    Children, DECLARATIONS, DeprecatedMeta, ExposeProps, IntoElement, NoEvent, Prop, PropEditor,
    PropEnum, PropInspectorMeta, Props, Registry, Scope, Slot, SlotConstraintMeta,
    SlotConstraintMode, VisibleWhen, VisibleWhenValue, component, declarations,
    description::{Description, SetDescription},
    view,
};

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, PropEnum)]
enum SampleTone {
    #[default]
    Neutral,
    Primary,
    Danger,
}

/// Props exercising every `#[inspector(...)]` key.
#[derive(Clone, PartialEq, Props)]
struct AnnotatedCardProps {
    /// Internal tracking id.
    #[inspector(hidden)]
    internal_id: Prop<String>,
    /// Visual tone.
    #[prop(default)]
    #[inspector(editor = "segmented", group = "Appearance", order = 1, label = "Tone")]
    tone: Prop<SampleTone>,
    /// Opacity percentage.
    #[inspector(
        editor = "slider",
        min = 0,
        max = 100,
        soft_min = 10,
        soft_max = 90,
        step = 5,
        unit = "%",
        group = "Appearance/Effects",
        order = 2
    )]
    opacity: Prop<Option<f64>>,
    /// Preview hover simulation.
    #[prop(default)]
    #[inspector(
        editor = "checkbox",
        design_only,
        advanced,
        visible_when(prop = "tone", not_equals = "neutral")
    )]
    force_hover: bool,
    /// Legacy label.
    #[inspector(
        editor = "textarea",
        deprecated = "Use title instead",
        read_only,
        visible_when(prop = "tone", in = ["primary", "danger"])
    )]
    legacy_note: Option<String>,
    /// Tint color token.
    #[inspector(editor = "colorToken", token_prefix = "theme.colors.")]
    tint: Option<String>,
    /// Header slot.
    #[inspector(
        group = "Slots",
        accepts = ["Button", "group:Actions"],
        rejects = ["Tooltip"],
        constraint_mode = "preferred",
        max_count = 1,
        required,
        placeholder = "Drop action",
        accepts_hint = "Only action buttons",
        expose_props = ["text", "variant"]
    )]
    header: Option<Slot>,
    /// Main children.
    #[inspector(accepts = ["View", "tag:card"], expose_props = true)]
    children: Children,
}

/// Annotated card component.
#[component]
fn AnnotatedCard(_props: AnnotatedCardProps, _cx: Scope<NoEvent>) -> impl IntoElement {
    view()
}

#[test]
fn inspector_metadata_round_trips_through_specs_description_json_and_dts() {
    let mut registry = Registry::ui_set("test/inspector");
    registry.register::<AnnotatedCard>();

    let specs = registry.specs();
    assert_eq!(specs.len(), 1);
    let comp = &specs[0];
    let prop = |name: &str| comp.props.iter().find(|p| p.name == name).expect(name);

    if !DECLARATIONS {
        assert!(comp.props.iter().all(|p| p.inspector.is_none()));
        return;
    }

    assert_eq!(
        prop("internalId").inspector,
        Some(PropInspectorMeta {
            hidden: true,
            ..PropInspectorMeta::default()
        })
    );

    assert_eq!(
        prop("tone").inspector,
        Some(PropInspectorMeta {
            editor: Some(PropEditor::Segmented),
            group: Some("Appearance".into()),
            order: Some(1),
            label: Some("Tone".into()),
            ..PropInspectorMeta::default()
        })
    );

    assert_eq!(
        prop("opacity").inspector,
        Some(PropInspectorMeta {
            editor: Some(PropEditor::Slider {
                min: 0.0,
                max: 100.0,
                soft_min: Some(10.0),
                soft_max: Some(90.0),
                step: Some(5.0),
                unit: Some("%".into()),
            }),
            group: Some("Appearance/Effects".into()),
            order: Some(2),
            ..PropInspectorMeta::default()
        })
    );

    assert_eq!(
        prop("forceHover").inspector,
        Some(PropInspectorMeta {
            editor: Some(PropEditor::Checkbox),
            advanced: true,
            design_only: true,
            visible_when: Some(VisibleWhen::NotEquals {
                prop: "tone".into(),
                not_equals: VisibleWhenValue::String("neutral".into()),
            }),
            ..PropInspectorMeta::default()
        })
    );

    assert_eq!(
        prop("legacyNote").inspector,
        Some(PropInspectorMeta {
            editor: Some(PropEditor::Textarea),
            deprecated: Some(DeprecatedMeta::Message("Use title instead".into())),
            read_only: true,
            visible_when: Some(VisibleWhen::In {
                prop: "tone".into(),
                values: vec![
                    VisibleWhenValue::String("primary".into()),
                    VisibleWhenValue::String("danger".into()),
                ],
            }),
            ..PropInspectorMeta::default()
        })
    );

    assert_eq!(
        prop("tint").inspector,
        Some(PropInspectorMeta {
            editor: Some(PropEditor::ColorToken {
                token_prefix: Some("theme.colors.".into()),
            }),
            ..PropInspectorMeta::default()
        })
    );

    assert_eq!(
        prop("header").inspector,
        Some(PropInspectorMeta {
            group: Some("Slots".into()),
            slot: Some(SlotConstraintMeta {
                accepts: Some(vec!["Button".into(), "group:Actions".into()]),
                rejects: Some(vec!["Tooltip".into()]),
                constraint_mode: Some(SlotConstraintMode::Preferred),
                max_count: Some(1),
                required: Some(true),
                placeholder: Some("Drop action".into()),
                accepts_hint: Some("Only action buttons".into()),
                expose_props: Some(ExposeProps::Only(vec!["text".into(), "variant".into()])),
            }),
            ..PropInspectorMeta::default()
        })
    );

    assert_eq!(
        prop("children").inspector,
        Some(PropInspectorMeta {
            slot: Some(SlotConstraintMeta {
                accepts: Some(vec!["View".into(), "tag:card".into()]),
                expose_props: Some(ExposeProps::All(true)),
                ..SlotConstraintMeta::default()
            }),
            ..PropInspectorMeta::default()
        })
    );

    // 1. SetDescription / Description JSON round-trip preserves structured inspector map.
    let set = SetDescription::of(&registry).expect("ui set");
    assert_eq!(set.component_types.len(), 1);
    assert_eq!(set.component_types[0].inspector.len(), 8);
    let desc = Description::of(&[registry.clone()]);
    let json_text = desc.to_json();
    let round_tripped = Description::from_json(&json_text).expect("parse description JSON");
    assert_eq!(round_tripped, desc);

    // 2. Generated .d.ts emits Hidden<T> and Inspector<T, { ... }> with local helper aliases.
    let dts = declarations(&registry, &[]);
    assert!(dts.contains("type Hidden<T> = T;"), "{dts}");
    assert!(dts.contains("type Inspector<T, _Attr> = T;"), "{dts}");
    assert!(dts.contains("internalId: Hidden<string>;"), "{dts}");
    assert!(
        dts.contains(r#"tone?: Inspector<SampleTone, { readonly editor: "segmented"; readonly group: "Appearance"; readonly order: 1; readonly label: "Tone" }>;"#),
        "{dts}"
    );
    assert!(
        dts.contains(r#"opacity?: Inspector<number | null, { readonly editor: "slider"; readonly min: 0; readonly max: 100; readonly softMin: 10; readonly softMax: 90; readonly step: 5; readonly unit: "%"; readonly group: "Appearance/Effects"; readonly order: 2 }>;"#),
        "{dts}"
    );
    assert!(
        dts.contains(r#"header?: Inspector<JSX.Element, { readonly group: "Slots"; readonly accepts: readonly ["Button", "group:Actions"]; readonly rejects: readonly ["Tooltip"]; readonly constraintMode: "preferred"; readonly maxCount: 1; readonly required: true; readonly placeholder: "Drop action"; readonly acceptsHint: "Only action buttons"; readonly exposeProps: readonly ["text", "variant"] }>;"#),
        "{dts}"
    );
}

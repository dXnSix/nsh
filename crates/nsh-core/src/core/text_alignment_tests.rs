use super::*;
use crate::{
    StyleKey, StyleValue, TextBoxEdge, TextBoxTrim,
    element::{StyleRefinement, Styled, TextAlignVertical, WritingDirection},
    geometry::percentage,
    tailwind,
};

fn parse_tw(classes: &str) -> Style {
    let theme = tailwind::Theme::default();
    let list = tailwind::parse(&theme, classes);
    assert!(
        list.unknown().is_empty(),
        "unknown classes for {classes:?}: {:?}",
        list.unknown()
    );
    let mut style = Style::default();
    let mut props = tailwind::ClassProps::default();
    let group = |_: &str| 0;
    let cx = tailwind::Context {
        env: tailwind::ClassEnvironment::default(),
        window: crate::geometry::size_pt(390.0, 844.0),
        rtl: false,
        states: 0,
        position: 0,
        group: &group,
    };
    list.apply(&cx, &theme, &mut style, &mut props, |_| {});
    style
}

fn lower_rs(f: impl FnOnce(StyleRefinement) -> StyleRefinement) -> Style {
    let list = f(StyleRefinement::default()).lower();
    let theme = tailwind::Theme::default();
    let mut style = Style::default();
    let mut props = tailwind::ClassProps::default();
    let group = |_: &str| 0;
    let cx = tailwind::Context {
        env: tailwind::ClassEnvironment::default(),
        window: crate::geometry::size_pt(390.0, 844.0),
        rtl: false,
        states: 0,
        position: 0,
        group: &group,
    };
    list.apply(&cx, &theme, &mut style, &mut props, |_| {});
    style
}

fn parse_inline(key: StyleKey, value: StyleValue<'_>) -> Style {
    let mut style = Style::default();
    style.set_key(key, value).expect("valid inline value");
    style
}

#[test]
fn three_way_parity_for_text_align_vertical() {
    let cases = [
        (
            "auto",
            "text-valign-auto",
            TextAlignVertical::Auto,
            Some(percentage(0.0)),
        ),
        (
            "top",
            "text-valign-top",
            TextAlignVertical::Top,
            Some(percentage(0.0)),
        ),
        (
            "center",
            "text-valign-center",
            TextAlignVertical::Center,
            Some(percentage(0.5)),
        ),
        (
            "bottom",
            "text-valign-bottom",
            TextAlignVertical::Bottom,
            Some(percentage(1.0)),
        ),
    ];
    for (tsx, tw, rs_val, expected) in cases {
        assert_eq!(
            parse_inline(StyleKey::TextAlignVertical, StyleValue::Str(tsx))
                .text
                .align_vertical,
            expected,
            "tsx {tsx}"
        );
        assert_eq!(parse_tw(tw).text.align_vertical, expected, "tw {tw}");
        assert_eq!(
            lower_rs(|s| s.text_align_vertical(rs_val))
                .text
                .align_vertical,
            expected,
            "rs {rs_val:?}"
        );
    }
    assert_eq!(
        lower_rs(|s| s.text_valign_top()).text.align_vertical,
        Some(percentage(0.0))
    );
    assert_eq!(
        lower_rs(|s| s.text_valign_center()).text.align_vertical,
        Some(percentage(0.5))
    );
    assert_eq!(
        lower_rs(|s| s.text_valign_bottom()).text.align_vertical,
        Some(percentage(1.0))
    );
    // Default remains unset (top / 0%).
    assert_eq!(Style::default().text.align_vertical, None);
    // Existing `align-*` utilities keep mapping to `VerticalAlign` (no collision).
    let va = parse_tw("align-middle");
    assert_eq!(va.vertical_align, crate::VerticalAlign::Middle);
    assert_eq!(va.text.align_vertical, None);
}

#[test]
fn three_way_parity_for_writing_direction() {
    let cases = [
        ("auto", "writing-auto", WritingDirection::Auto, None),
        ("ltr", "writing-ltr", WritingDirection::Ltr, Some(false)),
        ("rtl", "writing-rtl", WritingDirection::Rtl, Some(true)),
    ];
    for (tsx, tw, rs_val, expected) in cases {
        assert_eq!(
            parse_inline(StyleKey::WritingDirection, StyleValue::Str(tsx))
                .text
                .writing_direction,
            expected,
            "tsx {tsx}"
        );
        assert_eq!(parse_tw(tw).text.writing_direction, expected, "tw {tw}");
        assert_eq!(
            lower_rs(|s| s.writing_direction(rs_val))
                .text
                .writing_direction,
            expected,
            "rs {rs_val:?}"
        );
    }
}

#[test]
fn three_way_parity_for_text_box_trim_and_edge() {
    let trim_cases = [
        ("none", "text-box-trim-none", TextBoxTrim::None),
        ("trim-start", "text-box-trim-start", TextBoxTrim::TrimStart),
        ("trim-end", "text-box-trim-end", TextBoxTrim::TrimEnd),
        ("trim-both", "text-box-trim-both", TextBoxTrim::TrimBoth),
        ("optical", "text-box-optical", TextBoxTrim::Optical),
    ];
    for (tsx, tw, expected) in trim_cases {
        assert_eq!(
            parse_inline(StyleKey::TextBoxTrim, StyleValue::Str(tsx))
                .text
                .text_box_trim,
            Some(expected),
            "tsx {tsx}"
        );
        assert_eq!(parse_tw(tw).text.text_box_trim, Some(expected), "tw {tw}");
        assert_eq!(
            lower_rs(|s| s.text_box_trim(expected)).text.text_box_trim,
            Some(expected),
            "rs {expected:?}"
        );
    }
    assert!(
        StyleKey::TextBoxTrim
            .parse_value(StyleValue::Str("bogus"))
            .is_err()
    );

    let edge_cases = [
        ("auto", "text-box-edge-auto", TextBoxEdge::Auto),
        (
            "cap alphabetic",
            "text-box-edge-cap-alphabetic",
            TextBoxEdge::CapAlphabetic,
        ),
        (
            "ex alphabetic",
            "text-box-edge-ex-alphabetic",
            TextBoxEdge::ExAlphabetic,
        ),
        ("text", "text-box-edge-text", TextBoxEdge::Text),
    ];
    for (tsx, tw, expected) in edge_cases {
        assert_eq!(
            parse_inline(StyleKey::TextBoxEdge, StyleValue::Str(tsx))
                .text
                .text_box_edge,
            Some(expected),
            "tsx {tsx}"
        );
        assert_eq!(parse_tw(tw).text.text_box_edge, Some(expected), "tw {tw}");
        assert_eq!(
            lower_rs(|s| s.text_box_edge(expected)).text.text_box_edge,
            Some(expected),
            "rs {expected:?}"
        );
    }
    assert!(
        StyleKey::TextBoxEdge
            .parse_value(StyleValue::Str("cap"))
            .is_err()
    );

    // Shorthands: text-box-optical, text-box-cap, text-box-normal.
    assert_eq!(
        lower_rs(|s| s.text_box_optical()).text.text_box_trim,
        Some(TextBoxTrim::Optical)
    );
    let cap_tw = parse_tw("text-box-cap");
    let cap_rs = lower_rs(|s| s.text_box_cap());
    assert_eq!(cap_tw.text.text_box_trim, Some(TextBoxTrim::TrimBoth));
    assert_eq!(cap_tw.text.text_box_edge, Some(TextBoxEdge::CapAlphabetic));
    assert_eq!(cap_rs.text.text_box_trim, Some(TextBoxTrim::TrimBoth));
    assert_eq!(cap_rs.text.text_box_edge, Some(TextBoxEdge::CapAlphabetic));

    let normal_tw = parse_tw("text-box-normal");
    let normal_rs = lower_rs(|s| s.text_box_normal());
    assert_eq!(normal_tw.text.text_box_trim, Some(TextBoxTrim::None));
    assert_eq!(normal_tw.text.text_box_edge, Some(TextBoxEdge::Auto));
    assert_eq!(normal_rs.text.text_box_trim, Some(TextBoxTrim::None));
    assert_eq!(normal_rs.text.text_box_edge, Some(TextBoxEdge::Auto));

    // Generated `.d.ts` exposes both keys with exact unions.
    let dts = crate::js::style::declarations();
    assert!(dts.contains(
        "textBoxTrim?: \"none\" | \"trim-start\" | \"trim-end\" | \"trim-both\" | \"optical\";"
    ));
    assert!(
        dts.contains("textBoxEdge?: \"auto\" | \"cap alphabetic\" | \"ex alphabetic\" | \"text\";")
    );
}

#[test]
fn toggling_text_box_trim_invalidates_layout_and_reaches_engine() {
    let mut c = Core::new(crate::ApproxTextEngine, size_pt(320.0, 480.0));
    apply(
        &mut c,
        vec![
            Op::Create {
                id: 2,
                tag: Tag::Text,
            },
            Op::CreateText {
                id: 3,
                text: "Hello".into(),
            },
            style_op(
                2,
                &[
                    ("fontSize", StyleValue::Number(14.0)),
                    ("lineHeight", StyleValue::Number(18.0)),
                ],
            ),
            Op::Insert {
                parent: 2,
                child: 3,
                before: None,
            },
            Op::Insert {
                parent: ROOT_ID,
                child: 2,
                before: None,
            },
        ],
    );
    let initial = c.commit().unwrap();
    let h_none = frame_of(&initial, 2).expect("text frame").size.height.0;
    assert!((h_none - 18.0).abs() < 0.01, "none height {h_none}");

    // Toggle to `trim-both` + `cap alphabetic` -> height shrinks to cap (9.8pt in ApproxTextEngine).
    apply(
        &mut c,
        vec![style_op(
            2,
            &[
                ("fontSize", StyleValue::Number(14.0)),
                ("lineHeight", StyleValue::Number(18.0)),
                ("textBoxTrim", StyleValue::Str("trim-both")),
                ("textBoxEdge", StyleValue::Str("cap alphabetic")),
            ],
        )],
    );
    let trimmed = c.commit().unwrap();
    let h_cap = frame_of(&trimmed, 2).expect("trimmed frame").size.height.0;
    // ApproxTextEngine measures 14 * 0.7 = 9.8pt; Taffy rounds to device pixels (10pt at 1x).
    assert!(
        (h_cap - 10.0).abs() < 0.01 || (h_cap - 9.8).abs() < 0.05,
        "cap height {h_cap}"
    );

    // Toggle to `optical` -> restores full 18pt height while remounting the text layout.
    apply(
        &mut c,
        vec![style_op(
            2,
            &[
                ("fontSize", StyleValue::Number(14.0)),
                ("lineHeight", StyleValue::Number(18.0)),
                ("textBoxTrim", StyleValue::Str("optical")),
            ],
        )],
    );
    let optical = c.commit().unwrap();
    let h_opt = frame_of(&optical, 2).expect("optical frame").size.height.0;
    assert!((h_opt - 18.0).abs() < 0.01, "optical height {h_opt}");
    assert!(
        optical
            .items
            .iter()
            .any(|item| matches!(item, MountItem::Text { id: 2, .. })),
        "optical toggle must remount text layout"
    );

    // Toggling `optical` -> `none` keeps height 18pt AND still remounts layout (baseline shifts).
    apply(
        &mut c,
        vec![style_op(
            2,
            &[
                ("fontSize", StyleValue::Number(14.0)),
                ("lineHeight", StyleValue::Number(18.0)),
                ("textBoxTrim", StyleValue::Str("none")),
            ],
        )],
    );
    let reset = c.commit().unwrap();
    assert!(
        reset
            .items
            .iter()
            .any(|item| matches!(item, MountItem::Text { id: 2, .. })),
        "resetting optical -> none must remount text layout"
    );
}

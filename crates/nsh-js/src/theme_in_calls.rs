//! Rust's theme writes inside a synchronous call from JS, headless:
//! `set_tokens` and `set_color_scheme` called from a `#[class]` member
//! go as the root's ops with the call's turn, after what JS sent before
//! the call. The reactive runtime is not entered in the call.

use std::sync::Arc;

use nsh_core::{
    Op, Prop, ROOT_ID,
    element::{Registry, ResolvedTokens, Token, runtime_entered, set_color_scheme, set_tokens},
    platform::Appearance,
    prelude::*,
};

use crate::{Host, HostOptions};

/// Writes the theme from its calls.
#[class]
pub(crate) struct Picker;

#[class]
impl Picker {
    /// Installs resolved tokens; returns whether the runtime was entered.
    pub(crate) fn apply(path: String, value: f32) -> bool {
        let mut tokens = ResolvedTokens::new();
        tokens.insert(path, Token::Number(value));
        set_tokens(Arc::new(tokens));
        runtime_entered()
    }

    /// Shows the surface dark.
    pub(crate) fn dark() {
        set_color_scheme(Appearance::Dark);
    }
}

fn host() -> Host {
    let mut r = Registry::ui_set("test/theme-in-calls");
    r.class::<Picker>();
    Host::with_options(HostOptions {
        ui_sets: vec![r],
        ..HostOptions::default()
    })
    .unwrap()
}

fn sent(code: &str) -> Vec<String> {
    let host = host();
    host.eval_source(&format!(
        "import {{ text as show }} from \"nsh:rt\";\nimport {{ Picker }} from \"test/theme-in-calls\";\n{code}"
    ))
    .unwrap();
    let mut ops = Vec::new();
    ops.extend(host.take_ops().ops);
    ops.into_iter()
        .filter_map(|op| match op {
            Op::CreateText { text, .. } => Some(text.to_string()),
            Op::SetProp {
                id: ROOT_ID,
                prop: Prop::UiTokens(t),
            } => Some(format!("UiTokens({})", t.len())),
            Op::SetProp {
                id: ROOT_ID,
                prop: prop @ Prop::Appearance(_),
            } => Some(format!("{prop:?}")),
            _ => None,
        })
        .collect()
}

#[test]
fn a_write_goes_with_the_turn_in_order_with_what_js_sent_before_the_call() {
    let sent = sent(
        r#"
        show("before");
        show(String(Picker.apply("platform.density.gap", 8)));
        Picker.dark();
        show("after");
        "#,
    );
    assert_eq!(
        sent,
        [
            "before",
            "UiTokens(1)",
            "false",
            "Appearance(Dark)",
            "after"
        ]
    );
}

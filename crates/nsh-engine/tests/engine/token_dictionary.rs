//! The token dictionary from TSX (`tokens` of `nsh`): a token as
//! `{ kind, value }`, the kind alone, the names (of a kind, with a prefix)
//! and the entries, reactive to a name added while the app runs.

use std::{sync::Arc, time::Duration};

use nsh_core::{
    element::{CubicBezier, ResolvedTokens, Token, Typography},
    geometry::px,
};
use nsh_engine::Environment;

use crate::components::{shows, start_with_tokens, until};

const APP: &str = r##"import { mount, Text, tokens, View } from "nsh";

const entry = () => tokens.entries().find((e) => e.name === "page") ?? {};

mount(() => (
  <View>
    <Text>{`get ${tokens.get("page")?.kind} ${tokens.get("page")?.value}`}</Text>
    <Text>{`kind ${tokens.kind("radius-card")} ${tokens.kind("nothing")}`}</Text>
    <Text>{`radii ${tokens.names({ kind: "number", prefix: "radius" }).join(",")}`}</Text>
    <Text>{`entry ${entry().kind} ${entry().name}`}</Text>
  </View>
));
"##;

#[test]
fn tokens_reads_the_dictionary_and_follows_a_name_added() {
    let mut initial = ResolvedTokens::new();
    initial.insert("page", Token::Color(nsh_core::color::rgb(0xffffff).into()));
    initial.insert("radius-card", Token::Number(12.0));
    let (engine, rx) =
        start_with_tokens(APP, Environment::default(), None, Arc::new(initial.clone()));
    let batches = until(&rx, |b| shows(b, "radii radius-card"));
    let said = |text: &str| batches.iter().any(|b| shows(b, text));
    assert!(said("get color #ffffff"), "{batches:?}");
    assert!(said("kind number undefined"), "{batches:?}");
    assert!(said("radii radius-card"), "{batches:?}");
    assert!(said("entry color page"), "{batches:?}");

    // Adding a token updates `tokens.names`.
    let mut next = initial;
    next.insert("radius-chip", Token::Number(4.0));
    engine.control().set_tokens(Arc::new(next));
    let batches = until(&rx, |b| shows(b, "radii radius-card,radius-chip"));
    assert!(
        batches
            .iter()
            .any(|b| shows(b, "radii radius-card,radius-chip")),
        "{batches:?}"
    );
}

const KINDS_APP: &str = r##"import { mount, Text, token, tokens, View } from "nsh";

const title = () => tokens.get("title") ?? { value: {} };

mount(() => (
  <View>
    <Text>{`string ${JSON.stringify(token("brand-name"))}`}</Text>
    <Text>{`boolean ${JSON.stringify(token("feature-beta"))}`}</Text>
    <Text>{`duration ${JSON.stringify(token("fast"))}`}</Text>
    <Text>{`easing ${JSON.stringify(token("snappy"))}`}</Text>
    <Text>{`typography ${title().kind} ${title().value.fontSize} ${title().value.fontWeight} ${title().value.lineHeight}`}</Text>
    <Text class="transition-colors duration-fast ease-snappy text-title">styled</Text>
  </View>
));
"##;

/// String, boolean, duration, easing and typography tokens from TSX:
/// `token()` gives each in its canonical form, `tokens.get` a text style
/// as an object of its members, and their classes apply.
#[test]
fn token_reads_strings_booleans_durations_easings_and_text_styles() {
    let mut tokens = ResolvedTokens::new();
    tokens.insert("brand-name", Token::String("Acme".into()));
    tokens.insert("feature-beta", Token::Boolean(true));
    tokens.insert("fast", Token::Duration(Duration::from_millis(120)));
    tokens.insert("snappy", Token::Easing(CubicBezier([0.2, 0.0, 0.0, 1.0])));
    tokens.insert(
        "title",
        Token::Typography(Typography {
            font_family: None,
            size: px(24.0),
            line_height: None,
            letter_spacing: None,
            font_weight: Some(650.0),
            font_feature_settings: None,
        }),
    );
    let (_engine, rx) =
        start_with_tokens(KINDS_APP, Environment::default(), None, Arc::new(tokens));
    let batches = until(&rx, |b| shows(b, "styled"));
    let said = |text: &str| batches.iter().any(|b| shows(b, text));
    for text in [
        "string \"Acme\"",
        "boolean true",
        "duration \"120ms\"",
        "easing [0.2,0,0,1]",
        "typography typography 24 650 undefined",
    ] {
        assert!(said(text), "{text}: {batches:?}");
    }
    let styled = batches.iter().flat_map(|b| &b.items).any(|i| matches!(
        i,
        nsh_core::MountItem::ViewStyle { style, .. }
            if style.transition.is_some_and(|t| t.duration == 120.0 && t.easing == [0.2, 0.0, 0.0, 1.0])
    ));
    assert!(styled, "{batches:?}");
}

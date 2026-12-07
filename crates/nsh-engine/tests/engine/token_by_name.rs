//! `token(name)` follows its token: a binding that read a token runs again
//! when that token's value changes, and a change of another token, or of
//! the appearance (which no token follows), runs nothing of it. A binding
//! that read two tokens runs once when both change. A change of most of
//! the tokens read runs every reader once.

use std::sync::Arc;

use nsh_core::{
    MountBatch, MountItem,
    element::{ResolvedTokens, Token},
};
use nsh_engine::Environment;

use crate::components::{shows, start_with_tokens, until};

const READERS: &str = r##"import { mount, Text, token, View } from "nsh";

const runs = { brand: 0, accent: 0, both: 0, extra: 0, others: 0 };

mount(() => (
  <View>
    <Text>{`brand ${token("brand")} run ${++runs.brand}`}</Text>
    <Text>{`accent ${token("accent")} run ${++runs.accent}`}</Text>
    <Text>{`both ${token("brand")} ${token("accent")} run ${++runs.both}`}</Text>
    <Text>{`extra ${token("extra")} run ${++runs.extra}`}</Text>
    <Text>{`others ${token("one")} ${token("two")} ${token("three")} run ${++runs.others}`}</Text>
  </View>
));
"##;

fn base_tokens() -> ResolvedTokens {
    let mut t = ResolvedTokens::new();
    t.insert("brand", Token::Color(nsh_core::color::rgb(0x123456).into()));
    t.insert(
        "accent",
        Token::Color(nsh_core::color::rgb(0x222222).into()),
    );
    t.insert("one", Token::Color(nsh_core::color::rgb(0x111111).into()));
    t.insert("two", Token::Color(nsh_core::color::rgb(0x222222).into()));
    t.insert("three", Token::Color(nsh_core::color::rgb(0x333333).into()));
    t.insert("radius", Token::Number(8.0));
    t
}

/// The texts the batches show that start with `prefix`, in order.
fn texts<'a>(batches: &'a [MountBatch], prefix: &str) -> Vec<&'a str> {
    batches
        .iter()
        .flat_map(|b| &b.items)
        .filter_map(|item| match item {
            MountItem::Text { text, .. } if text.text.starts_with(prefix) => Some(&*text.text),
            _ => None,
        })
        .collect()
}

#[test]
fn a_binding_runs_again_only_for_the_tokens_it_read() {
    let mut current = base_tokens();
    let (engine, rx) = start_with_tokens(
        READERS,
        Environment::default(),
        None,
        Arc::new(current.clone()),
    );
    let mut all = until(&rx, |b| shows(b, "brand #123456 run 1"));

    // Step 1: only `brand` changes.
    current.insert("brand", Token::Color(nsh_core::color::rgb(0x00ff00).into()));
    engine.control().set_tokens(Arc::new(current.clone()));
    all.extend(until(&rx, |b| shows(b, "brand #00ff00 run 2")));

    // Step 2: only `accent` changes.
    current.insert(
        "accent",
        Token::Color(nsh_core::color::rgb(0x0000ff).into()),
    );
    engine.control().set_tokens(Arc::new(current.clone()));
    all.extend(until(&rx, |b| shows(b, "accent #0000ff run 2")));

    // Step 3: both `brand` and `accent` change at once (`both` runs once).
    current.insert("brand", Token::Color(nsh_core::color::rgb(0x111111).into()));
    current.insert(
        "accent",
        Token::Color(nsh_core::color::rgb(0x333333).into()),
    );
    engine.control().set_tokens(Arc::new(current.clone()));
    all.extend(until(&rx, |b| shows(b, "both #111111 #333333 run 4")));

    // Step 4: a name the initial map lacked (`extra`) is added.
    current.insert("extra", Token::Color(nsh_core::color::rgb(0xff0000).into()));
    engine.control().set_tokens(Arc::new(current.clone()));
    all.extend(until(&rx, |b| shows(b, "extra #ff0000 run 2")));

    // Step 5: an unread token (`radius`) changes, then most tokens change.
    current.insert("radius", Token::Number(4.0));
    engine.control().set_tokens(Arc::new(current.clone()));
    current.insert("brand", Token::Color(nsh_core::color::rgb(0xaaaaaa).into()));
    current.insert(
        "accent",
        Token::Color(nsh_core::color::rgb(0xbbbbbb).into()),
    );
    current.insert("one", Token::Color(nsh_core::color::rgb(0x010101).into()));
    current.insert("two", Token::Color(nsh_core::color::rgb(0x020202).into()));
    engine.control().set_tokens(Arc::new(current));
    all.extend(until(&rx, |b| {
        shows(b, "others #010101 #020202 #333333 run 2")
    }));

    assert_eq!(
        texts(&all, "brand "),
        [
            "brand #123456 run 1",
            "brand #00ff00 run 2",
            "brand #111111 run 3",
            "brand #aaaaaa run 4"
        ]
    );
    assert_eq!(
        texts(&all, "accent "),
        [
            "accent #222222 run 1",
            "accent #0000ff run 2",
            "accent #333333 run 3",
            "accent #bbbbbb run 4"
        ]
    );
    assert_eq!(
        texts(&all, "both "),
        [
            "both #123456 #222222 run 1",
            "both #00ff00 #222222 run 2",
            "both #00ff00 #0000ff run 3",
            "both #111111 #333333 run 4",
            "both #aaaaaa #bbbbbb run 5"
        ]
    );
    assert_eq!(
        texts(&all, "extra "),
        [
            "extra undefined run 1",
            "extra #ff0000 run 2",
            "extra #ff0000 run 3"
        ]
    );
    assert_eq!(
        texts(&all, "others "),
        [
            "others #111111 #222222 #333333 run 1",
            "others #010101 #020202 #333333 run 2"
        ]
    );
}

/// More names than get a signal of their own: every one still follows its
/// token (through the signal of all of them).
const MANY_NAMES: &str = r##"import { mount, Text, token, View } from "nsh";

for (let i = 0; i < 1100; i++) token(`made-up-${i}`);

mount(() => (
  <View>
    <Text>{`late ${token("late")}`}</Text>
  </View>
));
"##;

#[test]
fn a_name_past_the_bound_still_follows_its_token() {
    let mut tokens = ResolvedTokens::new();
    tokens.insert("late", Token::Color(nsh_core::color::rgb(0x123456).into()));
    let (engine, rx) = start_with_tokens(
        MANY_NAMES,
        Environment::default(),
        None,
        Arc::new(tokens.clone()),
    );
    let mut all = until(&rx, |b| shows(b, "late #123456"));
    tokens.insert("late", Token::Color(nsh_core::color::rgb(0x00ff00).into()));
    engine.control().set_tokens(Arc::new(tokens));
    all.extend(until(&rx, |b| shows(b, "late #00ff00")));
    assert_eq!(texts(&all, "late "), ["late #123456", "late #00ff00"]);
}

/// 1 200 readers of a theme's 1 200 colors, and 1 100 readers of names no
/// theme has, each counting its runs.
const MANY: &str = r##"import { mount, Text, token, View } from "nsh";

let runs = 0;
let made_up = 0;

const theme = Array.from({ length: 1200 }, (_, i) => i);
const madeUp = Array.from({ length: 1100 }, (_, i) => i);

mount(() => (
  <View>
    {theme.map((i) => <Text>{`c-${i} ${token(`c-${i}` as never)} ${++runs}`}</Text>)}
    {madeUp.map((i) => <Text>{`made-${i} ${token(`made-${i}` as never)} ${++made_up}`}</Text>)}
  </View>
));
"##;

/// A theme of more than 1 024 names gives each name read a signal of its
/// own: a change of one token runs its reader alone. Names no theme has get
/// one up to the limit; past it they follow every change, and one another
/// token map adds reaches its reader.
#[test]
fn a_large_themes_names_each_keep_a_signal() {
    let mut tokens = ResolvedTokens::new();
    for i in 0..1200_u32 {
        tokens.insert(
            format!("c-{i}"),
            Token::Color(nsh_core::color::rgb(0x100000 + i).into()),
        );
    }
    let (engine, rx) =
        start_with_tokens(MANY, Environment::default(), None, Arc::new(tokens.clone()));
    let _init = until(&rx, |b| shows(b, "c-0 #100000 1"));

    // One token changed: its reader ran, no other theme reader did.
    tokens.insert("c-0", Token::Color(nsh_core::color::rgb(0xabcdef).into()));
    engine.control().set_tokens(Arc::new(tokens.clone()));
    let batches = until(&rx, |b| shows(b, "c-0 #abcdef 1201"));
    let one: Vec<String> = batches
        .iter()
        .flat_map(|b| &b.items)
        .filter_map(|i| match i {
            MountItem::Text { text, .. } => Some(text.text.to_string()),
            _ => None,
        })
        .collect();
    assert!(one.iter().any(|t| t == "c-0 #abcdef 1201"), "{one:?}");
    assert_eq!(
        one.iter().filter(|t| t.starts_with("c-")).count(),
        1,
        "{one:?}"
    );

    // The made-up name past the limit that the token map gains reaches its reader.
    tokens.insert(
        "made-1099",
        Token::Color(nsh_core::color::rgb(0x123123).into()),
    );
    engine.control().set_tokens(Arc::new(tokens));
    let batches = until(&rx, |b| {
        b.items.iter().any(|i| match i {
            MountItem::Text { text, .. } => text.text.starts_with("made-1099 #123123 "),
            _ => false,
        })
    });
    let gained: Vec<String> = batches
        .iter()
        .flat_map(|b| &b.items)
        .filter_map(|i| match i {
            MountItem::Text { text, .. } => Some(text.text.to_string()),
            _ => None,
        })
        .collect();
    assert!(
        gained.iter().any(|t| t.starts_with("made-1099 #123123 ")),
        "{gained:?}"
    );
    assert_eq!(
        gained.iter().filter(|t| t.starts_with("c-")).count(),
        0,
        "{gained:?}"
    );
}

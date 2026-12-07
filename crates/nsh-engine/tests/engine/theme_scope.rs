//! `ThemeScope` from TSX: a view whose content is shown in an appearance
//! of its own, with modifier contexts and a patch of its own. `dark:`
//! classes take the scope's side in the core; `colorScheme()` and
//! `token()` read the scope around what calls them, and a Rust component in
//! a scope reads it too. The appearance alone changes no token: a scope
//! shows the theme's dark values by picking its `colorMode`.

use std::sync::Arc;

use nsh_core::{
    Color, MountBatch, MountItem,
    element::{ResolvedTokens, Token},
};
use nsh_engine::Environment;

use crate::components::{shows, start_with, start_with_tokens, until};

const SCOPES: &str = r#"import { colorScheme, mount, setColorScheme, signal, Text, ThemeScope, token, View } from "nsh";

const scheme = signal<"light" | "dark" | undefined>("dark");
const step = signal(0);
setTimeout(() => { scheme.set("light"); step.set(1); }, 30);
setTimeout(() => { setColorScheme("dark"); step.set(2); }, 60);
setTimeout(() => { scheme.set(undefined); step.set(3); }, 90);

function Reader(props: { name: string }) {
  return (
    <View class="bg-white dark:bg-black">
      <Text>{`${props.name} ${colorScheme()} ${token("up")}`}</Text>
    </View>
  );
}

mount(() => (
  <View>
    <Text>{`step ${step()}`}</Text>
    <Reader name="out" />
    <ThemeScope appearance={scheme()} class="p-2">
      <Text>{`inline ${colorScheme()}`}</Text>
      <Reader name="in" />
      <ThemeScope>
        <Reader name="nested" />
      </ThemeScope>
    </ThemeScope>
  </View>
));
"#;

/// The texts shown once `step` is, by all the batches up to it, sorted.
fn texts_at(rx: &crossbeam_channel::Receiver<MountBatch>, step: &str) -> Vec<String> {
    let batches = until(rx, |b| shows(b, step));
    assert!(batches.iter().any(|b| shows(b, step)), "{batches:?}");
    let mut texts: Vec<String> = batches
        .iter()
        .flat_map(|b| &b.items)
        .filter_map(|i| match i {
            MountItem::Text { text, .. } if !text.text.starts_with("step") => {
                Some(text.text.clone())
            }
            _ => None,
        })
        .collect();
    // Which reader runs first is no contract.
    texts.sort();
    texts
}

#[test]
fn what_a_scope_renders_reads_its_appearance() {
    let mut tokens = ResolvedTokens::new();
    tokens.insert("up", Token::Color(nsh_core::color::rgb(0x00ff00).into()));
    let (_engine, rx) = start_with_tokens(SCOPES, Environment::default(), None, Arc::new(tokens));
    // The scope is dark in a light app, and so is the scope inside it;
    // `up` is the document's, whatever the appearance.
    assert_eq!(
        texts_at(&rx, "step 0"),
        [
            "in dark #00ff00",
            "inline dark",
            "nested dark #00ff00",
            "out light #00ff00"
        ]
    );
    // The scope turns light: only what it holds reads again.
    assert_eq!(
        texts_at(&rx, "step 1"),
        ["in light #00ff00", "inline light", "nested light #00ff00"]
    );
    // The app turns dark: the scope stays as it says.
    assert_eq!(texts_at(&rx, "step 2"), ["out dark #00ff00"]);
    // Without an appearance of its own it is shown as the app.
    assert_eq!(
        texts_at(&rx, "step 3"),
        ["in dark #00ff00", "inline dark", "nested dark #00ff00"]
    );
}

const CLASSES: &str = r#"import { mount, Text, ThemeScope, View } from "nsh";

mount(() => (
  <View class="bg-white dark:bg-black">
    <ThemeScope appearance="dark" class="bg-white dark:bg-black">
      <View class="bg-white dark:bg-black" />
    </ThemeScope>
    <Text>shown</Text>
  </View>
));
"#;

#[test]
fn classes_in_a_scope_take_its_appearance() {
    let (_engine, rx) = start_with(CLASSES, Environment::default(), None, None);
    let batches = until(&rx, |b| shows(b, "shown"));
    let backgrounds: Vec<Color> = batches
        .iter()
        .flat_map(|b| &b.items)
        .filter_map(|i| match i {
            MountItem::ViewStyle { style, .. } if style.background_color.alpha() >= 1.0 => {
                Some(style.background_color)
            }
            _ => None,
        })
        .collect();
    // The view around the scope, the scope, the view in it.
    assert_eq!(
        backgrounds,
        [
            Color::from_srgb_u32(0xffff_ffff),
            Color::from_srgb_u32(0x0000_00ff),
            Color::from_srgb_u32(0x0000_00ff)
        ]
    );
    // The platform shows its own controls in the scope's view dark.
    assert!(batches.iter().flat_map(|b| &b.items).any(|i| matches!(
        i,
        MountItem::ViewProps { props, .. }
            if props.appearance == nsh_core::platform::Appearance::Dark
    )));
}

const RUST_INSIDE: &str = r#"import { mount, Text, ThemeScope, View } from "nsh";
import { Swatch } from "test/ui";

mount(() => (
  <View>
    <Swatch />
    <ThemeScope appearance="dark">
      <Swatch />
    </ThemeScope>
    <Text>shown</Text>
  </View>
));
"#;

#[test]
fn a_rust_component_in_a_scope_reads_its_appearance() {
    let (_engine, rx) = start_with(RUST_INSIDE, Environment::default(), None, None);
    let batches = until(&rx, |b| shows(b, "shown"));
    let said: Vec<&str> = batches
        .iter()
        .flat_map(|b| &b.items)
        .filter_map(|i| match i {
            MountItem::Text { text, .. } if text.text.starts_with("swatch") => {
                Some(text.text.as_str())
            }
            _ => None,
        })
        .collect();
    assert_eq!(said, ["swatch light", "swatch dark"]);
}

const TOKENS: &str = r##"import { mount, Text, ThemeScope, token, View } from "nsh";
import { TokenSwatch } from "test/ui";

function Reader(props: { name: string }) {
  return (
    <View class="bg-up">
      <Text>{`${props.name} ${token("up")} ${token("down")}`}</Text>
    </View>
  );
}

mount(() => (
  <View>
    <Reader name="out" />
    <ThemeScope appearance="dark">
      <Reader name="in" />
      <TokenSwatch />
    </ThemeScope>
  </View>
));
"##;

#[test]
fn what_a_scope_renders_reads_and_draws_its_tokens() {
    let make = |up: u32, down: u32| {
        let mut tokens = ResolvedTokens::new();
        tokens.insert("up", Token::Color(nsh_core::color::rgb(up).into()));
        tokens.insert("down", Token::Color(nsh_core::color::rgb(down).into()));
        Arc::new(tokens)
    };
    let (engine, rx) = start_with_tokens(
        TOKENS,
        Environment::default(),
        None,
        make(0x7c3aed, 0xff0000),
    );
    let batches = until(&rx, |b| shows(b, "swatch 7c3aed"));
    let has = |batches: &[MountBatch], text: &str| batches.iter().any(|b| shows(b, text));
    let bg_colors = |batches: &[MountBatch]| {
        let mut colors: Vec<Color> = batches
            .iter()
            .flat_map(|b| &b.items)
            .filter_map(|i| match i {
                MountItem::ViewStyle { style, .. } if style.background_color.alpha() >= 1.0 => {
                    Some(style.background_color)
                }
                _ => None,
            })
            .collect();
        colors.sort_by_key(|c| c.to_srgb_u32());
        colors
    };
    assert!(has(&batches, "out #7c3aed #ff0000"), "{batches:?}");
    assert!(has(&batches, "in #7c3aed #ff0000"), "{batches:?}");
    assert!(has(&batches, "swatch 7c3aed"), "{batches:?}");
    assert_eq!(
        bg_colors(&batches),
        [
            Color::from_srgb_u32(0x7c3a_edff),
            Color::from_srgb_u32(0x7c3a_edff)
        ]
    );

    // Updating surface tokens reaches both outside and inside ThemeScope,
    // including Tailwind classes and Rust components (`TokenSwatch`).
    engine.control().set_tokens(make(0xdb2777, 0x111111));
    let batches = until(&rx, |b| shows(b, "swatch db2777"));
    assert!(has(&batches, "out #db2777 #111111"), "{batches:?}");
    assert!(has(&batches, "in #db2777 #111111"), "{batches:?}");
    assert!(has(&batches, "swatch db2777"), "{batches:?}");
    assert_eq!(
        bg_colors(&batches),
        [
            Color::from_srgb_u32(0xdb27_77ff),
            Color::from_srgb_u32(0xdb27_77ff)
        ]
    );
}

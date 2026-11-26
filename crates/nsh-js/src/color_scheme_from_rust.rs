//! Rust's `set_color_scheme` and JS's `colorScheme()`, headless: an
//! appearance the core shows (`Host::set_appearance`, which the engine calls
//! when Rust sets it from a task or a component) reaches `colorScheme()` with
//! no op sent back, and a reset to `Appearance::System` shows the system's
//! scheme again.

use nsh_core::{
    Op, Prop, ROOT_ID,
    platform::{Appearance, ColorScheme, Environment},
};

use crate::Host;

/// A host under a dark system.
fn host() -> Host {
    let host = Host::new().unwrap();
    host.set_environment(&Environment {
        color_scheme: ColorScheme::Dark,
        ..Environment::default()
    });
    host
}

/// What the ops sent since the last call hold, in order: a text's content, a
/// root appearance's debug form.
fn sent(host: &Host) -> Vec<String> {
    let mut ops = Vec::new();
    host.take_ops(&mut ops);
    ops.into_iter()
        .filter_map(|op| match op {
            Op::CreateText { text, .. } => Some(text.to_string()),
            Op::SetProp {
                id: ROOT_ID,
                prop: prop @ Prop::Appearance(_),
            } => Some(format!("{prop:?}")),
            _ => None,
        })
        .collect()
}

/// The app: an effect that shows `colorScheme()` whenever it changes.
fn run() -> (Host, Vec<String>) {
    let host = host();
    host.eval_source(
        r#"import { text as show } from "nsh:rt";
import { colorScheme, effect } from "nsh";
effect(() => show(`effect ${colorScheme()}`));"#,
    )
    .unwrap();
    let sent = sent(&host);
    (host, sent)
}

#[test]
fn an_appearance_the_core_shows_reaches_color_scheme_with_no_op_back() {
    let (host, initial) = run();
    assert_eq!(initial, ["effect dark"]);
    assert!(host.set_appearance(Appearance::Light));
    assert_eq!(sent(&host), ["effect light"]);
    // Already JS's: nothing runs.
    assert!(!host.set_appearance(Appearance::Light));
    assert_eq!(sent(&host), Vec::<String>::new());
    // Back to the system's.
    assert!(host.set_appearance(Appearance::System));
    assert_eq!(sent(&host), ["effect dark"]);
}

#[test]
fn the_system_s_scheme_changing_after_a_reset_shows() {
    let (host, _) = run();
    assert!(host.set_appearance(Appearance::Light));
    let _ = sent(&host);
    // System changing while pinned to Light does not override it.
    host.set_environment(&Environment {
        color_scheme: ColorScheme::Dark,
        ..Environment::default()
    });
    assert_eq!(sent(&host), Vec::<String>::new());
    // Reset to System, then change system scheme to Light.
    assert!(host.set_appearance(Appearance::System));
    assert_eq!(sent(&host), ["effect dark"]);
    host.set_environment(&Environment {
        color_scheme: ColorScheme::Light,
        ..Environment::default()
    });
    assert_eq!(sent(&host), ["effect light"]);
}

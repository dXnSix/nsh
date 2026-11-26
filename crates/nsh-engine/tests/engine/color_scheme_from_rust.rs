//! Rust's `set_color_scheme` and JS's `colorScheme()` through an engine,
//! under a dark system: an appearance a Rust task sets reaches JS's
//! `colorScheme()` as `setColorScheme` does, and a reset to `System` shows
//! the system's scheme again.

use std::time::Duration;

use crossbeam_channel::Receiver;
use nsh_core::{
    ApproxTextEngine, MountBatch, MountItem,
    element::{CallCx, Registry, set_color_scheme},
    geometry::{Size, px},
    platform::{Appearance, ColorScheme},
    prelude::*,
};
use nsh_engine::{Bundle, Engine, EngineConfig, Environment};

use crate::ChannelSink;

/// `"light"`, `"dark"`, else `System`.
fn appearance_named(name: &str) -> Appearance {
    match name {
        "light" => Appearance::Light,
        "dark" => Appearance::Dark,
        _ => Appearance::System,
    }
}

/// Sets the app's appearance from Rust.
#[module]
pub(crate) struct Scheme;

#[module]
impl Scheme {
    /// Starts a task that shows the app in `name` after `ms` milliseconds.
    pub(crate) fn later(name: String, ms: u32, cx: CallCx<'_>) {
        cx.start(async move {
            timer(Duration::from_millis(u64::from(ms))).await;
            set_color_scheme(appearance_named(&name));
        });
    }
}

fn sets() -> Vec<Registry> {
    let mut scheme = Registry::ui_set("host/scheme");
    scheme.module::<Scheme>();
    vec![scheme]
}

/// The app: `setup` at the top level, then a text reading `colorScheme()`.
fn app(setup: &str) -> String {
    format!(
        r#"import {{ colorScheme, mount, Text, View }} from "nsh";
import {{ Scheme }} from "host/scheme";

void Scheme;
{setup}
mount(() => (
  <View>
    <Text>{{`scheme ${{colorScheme()}}`}}</Text>
  </View>
));
"#
    )
}

/// Starts the app under a dark system.
fn start(setup: &str) -> (Engine, Receiver<MountBatch>) {
    static APPS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "nsh-color-scheme-from-rust-{}-{}",
        std::process::id(),
        APPS.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let entry = dir.join("App.tsx");
    std::fs::write(&entry, app(setup)).unwrap();
    let ui_sets = sets();
    let described: Vec<nsh_core::element::description::SetDescription> = ui_sets
        .iter()
        .flat_map(Registry::sets)
        .map(Into::into)
        .collect();
    let bundle = nsh_bundler::bundle(&nsh_bundler::BundleOptions {
        entry,
        minify: false,
        split: false,
        ui_sets: described.clone(),
        ..Default::default()
    })
    .unwrap();
    let bytecode = nsh_js::compile_bytecode_with(&bundle.code, false, &described).unwrap();
    let (tx, rx) = crossbeam_channel::unbounded();
    let config = EngineConfig {
        // SAFETY: compiled just now by this runtime.
        app: nsh_engine::App::Js(unsafe { Bundle::bytecode(bytecode) }),
        viewport: Size::new(px(390.0), px(844.0)),
        trace: false,
        content_culling: false,
        network: None,
        websocket: None,
        refuse_connections: None,
        filesystem: None,
        assets: None,
        environment: Environment {
            color_scheme: ColorScheme::Dark,
            ..Environment::default()
        },
        header_heights: (nsh_core::Points(44.0), nsh_core::Points(96.0)),
        limits: nsh_engine::Limits::default(),
        ui_sets,
        runtime: None,
        support_dir: None,
        cache: nsh_engine::CacheOptions::off(),
        storage: None,
        clock: Default::default(),
        context: Default::default(),
        pinned: Default::default(),
        clipboard: None,
        host: Default::default(),
        picker: None,
        audio: None,
        windows: None,
        login_item: None,
        data_dir: None,
    };
    (
        Engine::start(config, || ApproxTextEngine, ChannelSink(tx)).unwrap(),
        rx,
    )
}

/// The texts `batch` shows.
fn texts(batch: &MountBatch) -> Vec<String> {
    batch
        .items
        .iter()
        .filter_map(|item| match item {
            MountItem::Text { text, .. } => Some(text.text.to_string()),
            _ => None,
        })
        .collect()
}

/// The appearances `batch` sets.
fn appearances(batch: &MountBatch) -> Vec<Appearance> {
    batch
        .items
        .iter()
        .filter_map(|item| match item {
            MountItem::Appearance { appearance } => Some(*appearance),
            _ => None,
        })
        .collect()
}

/// The texts and appearances of the batches within a moment.
fn collect(rx: &Receiver<MountBatch>) -> (Vec<String>, Vec<Appearance>) {
    let (mut shown, mut set) = (Vec::new(), Vec::new());
    while let Ok(batch) = rx.recv_timeout(Duration::from_millis(500)) {
        shown.extend(texts(&batch));
        set.extend(appearances(&batch));
    }
    (shown, set)
}

#[test]
fn a_task_that_sets_light_reaches_color_scheme_and_a_reset_the_system_s() {
    let (_engine, rx) = start(r#"Scheme.later("light", 50); Scheme.later("system", 250);"#);
    let (shown, set) = collect(&rx);
    assert_eq!(shown, ["scheme dark", "scheme light", "scheme dark"]);
    assert_eq!(set, [Appearance::Light, Appearance::System]);
}

#[test]
fn repeating_the_same_appearance_does_not_re_render() {
    let (_engine, rx) = start(r#"Scheme.later("light", 50); Scheme.later("light", 150);"#);
    let (shown, set) = collect(&rx);
    assert_eq!(shown, ["scheme dark", "scheme light"]);
    assert_eq!(set, [Appearance::Light]);
}

//! The engine's integration tests, one test binary: every module links the
//! bundler, QuickJS and the core, so separate binaries would each carry
//! their own copy (about a gigabyte of objects apiece in debug builds).
//!
//! Benchmarks are `#[ignore]`d tests, run in release one at a time (in
//! parallel they skew each other): `cargo test --release -p nsh-engine
//! --test engine bench_components -- --ignored --nocapture
//! --test-threads=1` (or `bench_gallery_scroll`).

use crossbeam_channel::Sender;
use nsh_core::MountBatch;
use nsh_engine::MountSink;

mod assets;
mod call_owners;
mod canvas;
mod class_bench;
mod class_extensions;
mod clock;
mod color_scheme_from_rust;
mod compiled;
mod component_bench;
mod components;
mod counter;
#[cfg(feature = "inspect")]
mod design_layers;
mod design_mode;
#[cfg(feature = "inspect")]
mod design_pictures;
#[cfg(feature = "inspect")]
mod design_slot_places;
#[cfg(feature = "inspect")]
mod dev_sources;
mod engine_thread;
mod errors;
mod external_wake;
mod fetch;
mod first_poll;
mod focus;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod fs;
mod gc_bench;
mod gradient_tokens;
mod handle_bench;
mod host;
mod host_channel;
mod host_modules;
mod hot;
mod hover;
mod idle_gc;
mod images;
mod js_touch;
mod keyboard;
mod keymap;
mod lazy_each;
mod list;
mod list_bench;
mod login_item;
mod logs;
mod native;
mod nested_slot_place;
mod net;
mod notifications;
mod open_url;
mod package;
mod parity;
mod platform;
mod process;
mod replaced_component;
mod runtime;
mod rust_animation;
mod rust_app;
mod rust_classes;
mod rust_host;
mod rust_inputs;
mod rust_lists;
mod rust_media;
mod rust_platform;
mod rust_popups;
mod rust_renderers;
mod rust_scrolling;
mod rust_signals;
mod rust_styles;
mod rust_touch;
mod served_assets;
mod shader;
mod shutdown;
mod slot_target_through;
mod split;
mod split_view;
mod start_panic;
mod storage;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod system;
mod test_ui;
mod theme;
mod theme_document;
mod theme_format_host;
mod theme_format_ts;
mod theme_in_calls;
mod theme_modifiers;
mod theme_overrides;
mod theme_root;
mod theme_scope;
mod theme_update;
mod token_by_name;
mod token_dictionary;
mod url_scheme;
mod websocket;

/// Hands the engine's batches to the test.
struct ChannelSink(Sender<MountBatch>);

impl MountSink for ChannelSink {
    fn submit(&self, batch: MountBatch) {
        let _ = self.0.send(batch);
    }
}

/// Where tests make their files: `TMPDIR`, or `~/.cache/nsh-benchs-test-tmp`
/// where none is set (CI's runners), never `/tmp`.
fn temporary_root() -> std::path::PathBuf {
    let root = std::env::var_os("TMPDIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| {
            // Windows names the home `USERPROFILE`.
            std::path::PathBuf::from(
                std::env::var_os("HOME")
                    .or_else(|| std::env::var_os("USERPROFILE"))
                    .expect("HOME or USERPROFILE"),
            )
            .join(".cache/nsh-benchs-test-tmp")
        });
    assert!(root.is_absolute() && !root.starts_with("/tmp"));
    root
}

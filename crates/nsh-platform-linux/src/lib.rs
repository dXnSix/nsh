//! Linux backend for nsh: GTK 4 widgets for views, Pango for text.
//!
//! - Each node is an [`view::NshView`] (a `gtk::Widget` subclass) placed
//!   at the frame the core laid out and drawn with GSK render nodes
//!   (background, borders, shadows, text glyphs, images); text fields,
//!   web views and videos are GTK widgets hosted in their node's view.
//! - The engine runs on its own thread ([`nsh_engine::Engine`]); each
//!   commit is one hop to the GTK main loop ([`surface`]).
//! - Text is shaped and broken into lines by Pango on the engine thread;
//!   the main thread only draws the glyph runs it produced ([`text`]).
//! - Native animations run on the root's frame clock ([`animation`]).
//!
//! [`AppView`] is one surface as a widget (for embedding); [`run_app`]
//! opens one in a window. Off Linux this crate is empty.

#![cfg(any(target_os = "linux", test))]

#[cfg(target_os = "linux")]
mod access;
#[cfg(all(target_os = "linux", feature = "dev"))]
mod agent;
#[cfg(target_os = "linux")]
mod animation;
#[cfg(target_os = "linux")]
mod app;
#[cfg(target_os = "linux")]
mod audio;
#[cfg(target_os = "linux")]
mod canvas;
#[cfg(target_os = "linux")]
mod capture;
#[cfg(target_os = "linux")]
mod chrome;
#[cfg(target_os = "linux")]
mod decor;
#[cfg(all(target_os = "linux", feature = "dev"))]
mod design;
#[cfg(target_os = "linux")]
mod desktop_file;
#[cfg(all(target_os = "linux", feature = "dev"))]
pub mod dev;
mod dock_dnd;
#[cfg(target_os = "linux")]
mod file_drop;
#[cfg(target_os = "linux")]
mod file_requests;
#[cfg(target_os = "linux")]
mod fps;
#[cfg(target_os = "linux")]
mod global_shortcut;
#[cfg(target_os = "linux")]
mod gpu;
#[cfg(all(target_os = "linux", test))]
mod gtk_test;
#[cfg(target_os = "linux")]
mod image;
#[cfg(target_os = "linux")]
mod input;
#[cfg(target_os = "linux")]
mod key_focus;
#[cfg(target_os = "linux")]
mod keyboard;
#[cfg(target_os = "linux")]
mod keymap;
#[cfg(target_os = "linux")]
mod links;
#[cfg(target_os = "linux")]
mod login_item;
#[cfg(target_os = "linux")]
mod media_session;
#[cfg(target_os = "linux")]
mod menu_style;
#[cfg(target_os = "linux")]
mod mount;
#[cfg(target_os = "linux")]
mod native;
#[cfg(target_os = "linux")]
mod navigation;
#[cfg(target_os = "linux")]
mod notifications;
#[cfg(all(target_os = "linux", feature = "dev"))]
mod picture;
#[cfg(target_os = "linux")]
mod popup;
#[cfg(target_os = "linux")]
mod presenting;
#[cfg(target_os = "linux")]
mod quit_request;
#[cfg(target_os = "linux")]
mod scroll;
#[cfg(target_os = "linux")]
mod selectable_view;
#[cfg(target_os = "linux")]
mod session;
#[cfg(target_os = "linux")]
mod shader;
// Without GStreamer (the feature `sound`), a stand-in whose loads fail
// as not supported.
#[cfg(all(target_os = "linux", feature = "sound"))]
mod gst;
#[cfg(target_os = "linux")]
#[cfg_attr(not(feature = "sound"), path = "sound_off.rs")]
mod sound;
#[cfg(target_os = "linux")]
mod surface;
#[cfg(all(target_os = "linux", feature = "dev"))]
mod synth;
#[cfg(target_os = "linux")]
mod system;
#[cfg(target_os = "linux")]
mod text;
#[cfg(target_os = "linux")]
mod text_input;
#[cfg(target_os = "linux")]
mod transition;
#[cfg(target_os = "linux")]
mod tray;
#[cfg(target_os = "linux")]
mod view;
#[cfg(target_os = "linux")]
mod window;
#[cfg(all(target_os = "linux", feature = "dev"))]
mod xtest;

#[cfg(target_os = "linux")]
pub use gtk4;
#[cfg(target_os = "linux")]
pub use nsh_core::{
    FocusDirection, file_type,
    platform::{Appearance, Locale},
};
#[cfg(target_os = "linux")]
pub use nsh_engine::{
    App, Bundle, ByteSize, CacheLocation, CacheOptions, CachePolicy, Limits, Root,
};

#[cfg(all(target_os = "linux", feature = "js"))]
pub use crate::app::host_profile;
#[cfg(all(target_os = "linux", feature = "dev"))]
pub use crate::app::set_root;
#[cfg(target_os = "linux")]
pub use crate::{
    app::{AppOptions, AppSource, AppView, run_app, set_components, set_ui_sets},
    image::AssetBase,
    links::set_exec_args,
    native::{ComponentContext, ComponentFactory, Components, NativeComponent},
    presenting::{native_view, presenting_window},
};

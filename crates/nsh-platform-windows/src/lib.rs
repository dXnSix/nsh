//! Windows backend for nsh: a Win32 window per surface, the views drawn
//! with Direct2D, text laid out with DirectWrite.
//!
//! - Each node is an [`view::NshView`], a retained view the core placed at
//!   its frame. A surface's window draws the whole tree with Direct2D into
//!   a flip-model swap chain ([`render`]): shadows and background, the
//!   content (text, image, canvas), the children, the border, then the
//!   items the view hosts (text editors, headers). nsh content needs no
//!   child windows. A window with web views composes them with
//!   DirectComposition between layers of what nsh draws before and after
//!   each one ([`compose`]), so nsh content drawn over a page covers it.
//! - The engine runs on its own thread ([`nsh_engine::Engine`]); each
//!   commit is one message posted to the window ([`surface`]).
//! - Text is shaped and broken into lines by DirectWrite on the engine
//!   thread; the main thread draws the layout it produced ([`text`]).
//! - Native animations and JS frame requests run on a frame ticker paced
//!   by the compositor (`DwmFlush`, [`window`]).
//!
//! [`AppView`] is one surface as a window (top-level or a child of the
//! embedding app's window); [`run_app`] opens one and runs the message
//! loop. Off Windows this crate is empty.

/// Pure-Rust overlay compositing helper tested across platforms.
pub mod capture_overlay;
/// DPI-aware custom cursor rasterizer (and Win32 `CreateIconIndirect` cache on Windows).
pub mod cursors;

#[cfg(windows)]
mod access;
#[cfg(all(windows, feature = "dev"))]
mod agent;
#[cfg(windows)]
mod animation;
#[cfg(windows)]
mod app;
#[cfg(windows)]
mod app_window;
#[cfg(windows)]
#[cfg_attr(not(feature = "media"), path = "audio_off.rs")]
mod audio;
#[cfg(windows)]
mod backdrop;
#[cfg(windows)]
mod box_none;
#[cfg(windows)]
mod canvas;
#[cfg(windows)]
mod capture;
#[cfg(windows)]
mod chrome;
#[cfg(windows)]
mod compose;
#[cfg(windows)]
mod cxx_guard;
#[cfg(windows)]
mod decor;
#[cfg(all(windows, feature = "dev"))]
mod design;
#[cfg(all(windows, feature = "dev"))]
pub mod dev;
#[cfg(windows)]
mod file_drop;
#[cfg(windows)]
mod file_requests;
#[cfg(windows)]
mod focus;
#[cfg(windows)]
mod fps;
#[cfg(windows)]
mod geom;
#[cfg(windows)]
mod gfx;
#[cfg(windows)]
mod global_shortcut;
#[cfg(windows)]
mod gpu_view;
#[cfg(windows)]
mod headless;
#[cfg(windows)]
mod image;
#[cfg(windows)]
mod input;
#[cfg(windows)]
mod keyboard;
#[cfg(windows)]
mod keymap;
#[cfg(windows)]
mod linking;
#[cfg(windows)]
mod login_item;
#[cfg(windows)]
mod media_session;
#[cfg(windows)]
mod mount;
#[cfg(windows)]
mod native;
#[cfg(windows)]
mod navigation;
#[cfg(windows)]
mod network;
#[cfg(windows)]
mod notifications;
#[cfg(windows)]
mod picker;
#[cfg(all(windows, feature = "dev"))]
mod picture;
#[cfg(windows)]
mod popup;
#[cfg(windows)]
mod presence;
#[cfg(windows)]
mod presenting;
#[cfg(windows)]
mod quit_request;
#[cfg(windows)]
mod render;
#[cfg(windows)]
mod richedit;
#[cfg(windows)]
mod scroll;
#[cfg(windows)]
mod selectable_view;
#[cfg(windows)]
mod session;
#[cfg(windows)]
mod shader;
#[cfg(windows)]
mod shell;
#[cfg(windows)]
mod surface;
#[cfg(all(windows, feature = "dev"))]
mod synth;
#[cfg(windows)]
mod system;
#[cfg(windows)]
mod text;
#[cfg(windows)]
mod text_input;
#[cfg(windows)]
mod transition;
#[cfg(windows)]
mod tray;
#[cfg(windows)]
mod view;
#[cfg(windows)]
mod window;
#[cfg(windows)]
mod window_close;
#[cfg(windows)]
mod window_state;

#[cfg(windows)]
pub use nsh_core::{
    Cursor, FocusDirection, file_type,
    platform::{Appearance, Locale},
};
#[cfg(windows)]
pub use nsh_engine::{
    App, Bundle, ByteSize, CacheLocation, CacheOptions, CachePolicy, Limits, Root,
};
#[cfg(windows)]
pub use windows;

#[cfg(all(windows, feature = "js"))]
pub use crate::app::host_profile;
#[cfg(all(windows, feature = "dev"))]
pub use crate::app::set_root;
#[cfg(windows)]
pub use crate::{
    app::{
        AppOptions, AppSource, AppView, debug_output, fatal_error, run_app, set_components,
        set_ui_sets,
    },
    compose::Placement,
    image::AssetBase,
    native::{
        ComponentContext, ComponentFactory, Components, NativeComponent, Pointer, PointerKind,
        Wheel, WindowPlacement,
    },
    presenting::{ElementBounds, element_bounds, presenting_window},
    text::DWriteTextEngine,
};

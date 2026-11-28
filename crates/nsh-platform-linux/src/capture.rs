//! Capturing a GTK 4 window's content area as a PNG: shared between the public
//! `WindowRef.capture` API ([`capture_command`]) and the development/test
//! agent ([`shot`], called by [`crate::synth`]).

use gtk4::{self as gtk, gdk, prelude::*};
use nsh_core::{
    EventKind, EventPayload, NodeId,
    desktop::{WindowCaptureFailure, WindowCaptureImage, WindowEvent, capture_crop_rect},
    geometry::{Bounds, Points},
    platform::clipboard,
};

use crate::surface::Surface;

/// Renders the window's content offscreen at its scale, as a PNG,
/// whatever covers the window on screen. Used by the dev test agent (`synth::shot`).
#[cfg(feature = "dev")]
pub(crate) fn shot(window: &gtk::Window) -> Result<Vec<u8>, String> {
    let (png, _, _, _) = render_window_png(window, None)?;
    Ok(png)
}

/// Carries out `DesktopCommand::CaptureWindow` on `window`, answering on
/// `window_id` with [`WindowEvent::Capture`].
pub(crate) fn capture_command(
    surface: &Surface,
    window_id: NodeId,
    window: Option<gtk::Window>,
    req_id: u32,
    rect: Option<Bounds<Points>>,
) {
    let result = match window {
        Some(window) => capture_window_image(&window, rect),
        None => Err(WindowCaptureFailure::Failed(
            "the window is not open".into(),
        )),
    };
    surface.event(
        window_id,
        EventKind::Window,
        EventPayload::Window(Box::new(WindowEvent::Capture { id: req_id, result })),
    );
}

fn capture_window_image(
    window: &gtk::Window,
    rect: Option<Bounds<Points>>,
) -> Result<WindowCaptureImage, WindowCaptureFailure> {
    if !window.is_visible() {
        return Err(WindowCaptureFailure::Failed(
            "the window is not visible".into(),
        ));
    }
    let (png, width, height, scale) =
        render_window_png(window, rect).map_err(WindowCaptureFailure::Failed)?;
    Ok(WindowCaptureImage {
        url: clipboard::data_uri("image/png", &png),
        width,
        height,
        scale_factor: scale,
    })
}

fn render_window_png(
    window: &gtk::Window,
    rect: Option<Bounds<Points>>,
) -> Result<(Vec<u8>, u32, u32, f32), String> {
    let child = window.child().ok_or("the window shows nothing")?;
    // A resize queued since that frame leaves the widgets without a current
    // allocation, which GTK does not snapshot: lay the window out again at
    // its size first (what its next frame would do).
    window.allocate(window.width(), window.height(), -1, None);
    let (w, h) = (child.width(), child.height());
    let scale = window.scale_factor().max(1) as f32;
    let pw = (f64::from(w.max(0)) * f64::from(scale)).round() as u32;
    let ph = (f64::from(h.max(0)) * f64::from(scale)).round() as u32;
    let (cx, cy, cw, ch) = match rect {
        Some(rect) => capture_crop_rect(rect, scale, pw, ph)?,
        None => {
            if pw == 0 || ph == 0 {
                return Err("the window has no content area".into());
            }
            (0, 0, pw, ph)
        }
    };
    let snapshot = gtk::Snapshot::new();
    snapshot.scale(scale, scale);
    // Through the window, not a `GtkWidgetPaintable`: that only draws the
    // nodes widgets kept from their last frame, and a window in the
    // background may get no frame from the compositor (none came since
    // `after_paint` queued a draw, which dropped them): the shot came out
    // empty. Snapshotting the child draws again what has no node.
    let origin = child
        .compute_point(window, &gtk::graphene::Point::zero())
        .unwrap_or_else(gtk::graphene::Point::zero);
    snapshot.translate(&gtk::graphene::Point::new(-origin.x(), -origin.y()));
    window.snapshot_child(&child, &snapshot);
    let full_bounds = gtk::graphene::Rect::new(0.0, 0.0, pw as f32, ph as f32);
    // An empty surface renders no node: a blank picture all the same.
    let node = snapshot.to_node().unwrap_or_else(|| {
        gtk::gsk::ColorNode::new(&gdk::RGBA::TRANSPARENT, &full_bounds).upcast()
    });
    let renderer = window.renderer().ok_or("the window has no renderer")?;
    let crop_bounds = gtk::graphene::Rect::new(cx as f32, cy as f32, cw as f32, ch as f32);
    let texture = renderer.render_texture(&node, Some(&crop_bounds));
    let out_w = texture.width().max(0) as u32;
    let out_h = texture.height().max(0) as u32;
    Ok((texture.save_to_png_bytes().to_vec(), out_w, out_h, scale))
}

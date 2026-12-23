//! Capturing a window's content area as a PNG: shared between the public
//! `WindowRef.capture` API ([`capture_command`]) and the development/test
//! agent ([`window_png`], called by [`crate::synth`]).

use std::rc::Rc;

use nsh_core::{
    EventKind, EventPayload, NodeId,
    desktop::{WindowCaptureFailure, WindowCaptureImage, WindowEvent, capture_crop_rect},
    geometry::{Bounds, Points},
    platform::clipboard,
};
use windows::Win32::{Foundation::HWND, UI::WindowsAndMessaging::IsWindowVisible};

use crate::{surface::Surface, view::NshView};

/// A PNG of native window `hwnd`, which shows `root` (`None`: the main
/// window's tree). Used by the dev test agent (`synth::screenshot`).
#[cfg(feature = "dev")]
pub(crate) fn window_png(
    surface: &Rc<Surface>,
    hwnd: HWND,
    root: Option<&NshView>,
) -> Result<Vec<u8>, String> {
    let (rgba, w, h) = capture_or_drawn(surface, hwnd, root)?;
    encode_png(&rgba, w, h)
}

/// Carries out `DesktopCommand::CaptureWindow` on `hwnd`, answering on
/// `window_id` with [`WindowEvent::Capture`].
pub(crate) fn capture_command(
    surface: &Rc<Surface>,
    window_id: NodeId,
    hwnd: HWND,
    root: Option<&NshView>,
    req_id: u32,
    rect: Option<Bounds<Points>>,
) {
    let result = capture_window_image(surface, hwnd, root, rect);
    surface.event(
        window_id,
        EventKind::Window,
        EventPayload::Window(Box::new(WindowEvent::Capture { id: req_id, result })),
    );
}

/// Sends a failed [`WindowEvent::Capture`] answer for `req_id` on `window_id`.
pub(crate) fn answer_error(
    surface: &Surface,
    window_id: NodeId,
    req_id: u32,
    message: impl Into<String>,
) {
    surface.event(
        window_id,
        EventKind::Window,
        EventPayload::Window(Box::new(WindowEvent::Capture {
            id: req_id,
            result: Err(WindowCaptureFailure::Failed(message.into())),
        })),
    );
}

fn capture_window_image(
    surface: &Rc<Surface>,
    hwnd: HWND,
    root: Option<&NshView>,
    rect: Option<Bounds<Points>>,
) -> Result<WindowCaptureImage, WindowCaptureFailure> {
    if hwnd.is_invalid() {
        return Err(WindowCaptureFailure::Failed(
            "the window is not available".into(),
        ));
    }
    // SAFETY: a plain visibility query on a live HWND.
    if !unsafe { IsWindowVisible(hwnd) }.as_bool() {
        return Err(WindowCaptureFailure::Failed(
            "the window is not visible".into(),
        ));
    }
    let scale = (crate::window::dpi(hwnd) as f32 / 96.0).max(f32::EPSILON);
    let (rgba, w, h) =
        capture_or_drawn(surface, hwnd, root).map_err(WindowCaptureFailure::Failed)?;
    let (pixels, out_w, out_h) = match rect {
        Some(rect) => {
            let (cx, cy, cw, ch) =
                capture_crop_rect(rect, scale, w, h).map_err(WindowCaptureFailure::Failed)?;
            let cropped =
                crop_rgba(&rgba, w, h, cx, cy, cw, ch).map_err(WindowCaptureFailure::Failed)?;
            (cropped, cw, ch)
        }
        None => (rgba, w, h),
    };
    let png = encode_png(&pixels, out_w, out_h).map_err(WindowCaptureFailure::Failed)?;
    Ok(WindowCaptureImage {
        url: clipboard::data_uri("image/png", &png),
        width: out_w,
        height: out_h,
        scale_factor: scale,
    })
}

fn capture_or_drawn(
    surface: &Rc<Surface>,
    hwnd: HWND,
    root: Option<&NshView>,
) -> Result<(Vec<u8>, u32, u32), String> {
    // In headless/offscreen mode (`--mode offscreen` / `--headless`), render
    // directly via the in-process Direct2D/D3D11 (WARP-capable) offscreen
    // surface instead of calling `PrintWindow` against DWM, avoiding any
    // desktop-session or foreground focus dependency.
    if crate::headless::is_enabled() {
        let (mut rgba, w, h) = drawn_rgba(surface, hwnd, root)?;
        overlays(surface, hwnd, &mut rgba, w, h);
        return Ok((rgba, w, h));
    }
    match capture_rgba(hwnd) {
        Ok((mut rgba, w, h)) => {
            // What shows over the window out of its own picture: the popups
            // of its overlays shown beyond it.
            overlays(surface, hwnd, &mut rgba, w, h);
            Ok((rgba, w, h))
        }
        Err(err) => {
            log::debug!("windows: PrintWindow: {err}; drawing the window offscreen");
            let (mut rgba, w, h) = drawn_rgba(surface, hwnd, root)?;
            overlays(surface, hwnd, &mut rgba, w, h);
            Ok((rgba, w, h))
        }
    }
}

/// Into the picture of window `hwnd`'s client area (`rgba`: `w × h` pixels
/// of straight RGBA rows), what shows over it from outside the window: the
/// popups of its overlays shown beyond it ([`crate::popup`]), each as its
/// window shows it, over the part of it that lies over the window (the rest
/// is past the picture).
fn overlays(surface: &Rc<Surface>, hwnd: HWND, rgba: &mut [u8], w: u32, h: u32) {
    let popups = crate::popup::shown_past(surface, hwnd);
    if popups.is_empty() {
        return;
    }
    let origin = crate::popup::client_origin(hwnd);
    for (over, rect) in popups {
        // The popup's top left in the picture's pixels.
        compose(rgba, w, h, &over, rect.left - origin.x, rect.top - origin.y);
    }
}

/// `over` (a popup's picture: premultiplied BGRA) over the picture `rgba`
/// (`w × h` pixels of straight RGBA rows), with its top left `dx` and `dy`
/// pixels from the picture's: as the system composes the popup's window over
/// the window the picture is of. What lies past the picture is left out.
pub(crate) fn compose(
    rgba: &mut [u8],
    w: u32,
    h: u32,
    over: &crate::render::Pixels,
    dx: i32,
    dy: i32,
) {
    crate::capture_overlay::compose_bgra_over_rgba(
        rgba,
        w,
        h,
        &over.data,
        over.width,
        over.height,
        dx,
        dy,
    );
}

/// The window's client area as DWM composes it: straight RGBA rows.
fn capture_rgba(hwnd: HWND) -> Result<(Vec<u8>, u32, u32), String> {
    use windows::Win32::{
        Foundation::RECT,
        Graphics::Gdi::{
            BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, CreateDIBSection,
            DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, ReleaseDC, SelectObject,
        },
        Storage::Xps::{PRINT_WINDOW_FLAGS, PrintWindow},
        UI::WindowsAndMessaging::GetClientRect,
    };
    // PW_CLIENTONLY | PW_RENDERFULLCONTENT.
    const FLAGS: u32 = 0x1 | 0x2;
    let mut rect = RECT::default();
    // SAFETY: plain GDI calls on this thread's window and the objects made
    // here, released before returning; the DIB's bits are read while it is
    // alive.
    unsafe {
        if !IsWindowVisible(hwnd).as_bool() {
            return Err("the window is hidden".into());
        }
        GetClientRect(hwnd, &mut rect).map_err(|e| e.to_string())?;
        let (w, h) = (rect.right - rect.left, rect.bottom - rect.top);
        if w <= 0 || h <= 0 {
            return Err("the window has no client area".into());
        }
        let screen = GetDC(None);
        let dc = CreateCompatibleDC(Some(screen));
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                // Top-down rows.
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits = std::ptr::null_mut();
        let bitmap = CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0);
        let result = match bitmap {
            Ok(bitmap) => {
                let old = SelectObject(dc, bitmap.into());
                let printed = PrintWindow(hwnd, dc, PRINT_WINDOW_FLAGS(FLAGS)).as_bool();
                let mut rgba =
                    std::slice::from_raw_parts(bits as *const u8, (w * h * 4) as usize).to_vec();
                SelectObject(dc, old);
                let _ = DeleteObject(bitmap.into());
                if printed {
                    for px in rgba.as_chunks_mut::<4>().0 {
                        px.swap(0, 2);
                        px[3] = 255;
                    }
                    Ok((rgba, w as u32, h as u32))
                } else {
                    Err("PrintWindow failed".into())
                }
            }
            Err(err) => Err(err.to_string()),
        };
        let _ = DeleteDC(dc);
        ReleaseDC(None, screen);
        result
    }
}

/// The surface drawn offscreen at the window's scale: straight RGBA rows
/// (no web views: the system composes their pages).
fn drawn_rgba(
    surface: &Rc<Surface>,
    hwnd: HWND,
    root: Option<&NshView>,
) -> Result<(Vec<u8>, u32, u32), String> {
    let scale = crate::window::dpi(hwnd) as f32 / 96.0;
    let pixels = crate::render::snapshot(surface, scale, root).map_err(|e| e.to_string())?;
    let mut rgba = pixels.data;
    for px in rgba.as_chunks_mut::<4>().0 {
        // Premultiplied BGRA to straight RGBA.
        let a = px[3];
        let un = |c: u8| {
            if a == 0 {
                0
            } else {
                ((c as u32 * 255 + a as u32 / 2) / a as u32).min(255) as u8
            }
        };
        let (b, g, r) = (un(px[0]), un(px[1]), un(px[2]));
        px[0] = r;
        px[1] = g;
        px[2] = b;
    }
    Ok((rgba, pixels.width, pixels.height))
}

/// Copies the sub-rectangle `(x, y, crop_w, crop_h)` out of straight-RGBA
/// `rgba` of dimensions `(width, height)`.
pub(crate) fn crop_rgba(
    rgba: &[u8],
    width: u32,
    height: u32,
    x: u32,
    y: u32,
    crop_w: u32,
    crop_h: u32,
) -> Result<Vec<u8>, String> {
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|px| px.checked_mul(4))
        .ok_or("image dimensions overflow")?;
    if rgba.len() < expected {
        return Err("source RGBA buffer is smaller than its dimensions".into());
    }
    if crop_w == 0
        || crop_h == 0
        || x.saturating_add(crop_w) > width
        || y.saturating_add(crop_h) > height
    {
        return Err("crop rectangle is out of bounds".into());
    }
    let src_stride = (width as usize) * 4;
    let dst_stride = (crop_w as usize) * 4;
    let mut out = vec![0u8; dst_stride * (crop_h as usize)];
    for row in 0..(crop_h as usize) {
        let src_start = ((y as usize) + row) * src_stride + (x as usize) * 4;
        let dst_start = row * dst_stride;
        out[dst_start..dst_start + dst_stride]
            .copy_from_slice(&rgba[src_start..src_start + dst_stride]);
    }
    Ok(out)
}

fn encode_png(rgba: &[u8], w: u32, h: u32) -> Result<Vec<u8>, String> {
    let image = image::RgbaImage::from_raw(w, h, rgba.to_vec()).ok_or("a picture of no size")?;
    let mut png = std::io::Cursor::new(Vec::new());
    image
        .write_to(&mut png, image::ImageFormat::Png)
        .map_err(|e| e.to_string())?;
    Ok(png.into_inner())
}

#[cfg(test)]
mod tests {
    use nsh_core::geometry::{point, px, size};

    use super::*;

    #[test]
    fn capture_crop_rect_handles_fractional_dpi_and_clamping() {
        // 1.25x DPI (120 DPI): 800x600 logical -> 1000x750 physical.
        let rect = Bounds::new(point(px(10.0), px(20.0)), size(px(100.0), px(80.0)));
        assert_eq!(
            capture_crop_rect(rect, 1.25, 1000, 750),
            Ok((13, 25, 125, 100))
        );

        // 1.5x DPI (144 DPI): 1000x800 logical -> 1500x1200 physical.
        let rect = Bounds::new(point(px(10.0), px(15.0)), size(px(200.0), px(100.0)));
        assert_eq!(
            capture_crop_rect(rect, 1.5, 1500, 1200),
            Ok((15, 23, 300, 150))
        );

        // 2.0x DPI (Retina / 192 DPI).
        let rect = Bounds::new(point(px(12.5), px(7.5)), size(px(50.0), px(40.0)));
        assert_eq!(
            capture_crop_rect(rect, 2.0, 1600, 1200),
            Ok((25, 15, 100, 80))
        );

        // Negative origin and overflow beyond bottom-right clamp cleanly.
        let overflow = Bounds::new(point(px(-20.0), px(50.0)), size(px(100.0), px(500.0)));
        assert_eq!(
            capture_crop_rect(overflow, 1.5, 600, 300),
            Ok((0, 75, 120, 225))
        );

        // Completely out-of-bounds or zero/negative/NaN rects are rejected.
        let outside = Bounds::new(point(px(500.0), px(0.0)), size(px(100.0), px(100.0)));
        assert!(capture_crop_rect(outside, 1.0, 400, 300).is_err());

        let zero_w = Bounds::new(point(px(10.0), px(10.0)), size(px(0.0), px(50.0)));
        assert!(capture_crop_rect(zero_w, 1.0, 400, 300).is_err());

        let neg_h = Bounds::new(point(px(10.0), px(10.0)), size(px(50.0), px(-5.0)));
        assert!(capture_crop_rect(neg_h, 1.0, 400, 300).is_err());

        let nan_rect = Bounds::new(point(px(f32::NAN), px(0.0)), size(px(50.0), px(50.0)));
        assert!(capture_crop_rect(nan_rect, 1.0, 400, 300).is_err());
    }

    #[test]
    fn capture_crop_rgba_copies_exact_subrect_pixels() {
        // 4x3 image where each pixel encodes (x, y, 100, 255).
        let mut src = Vec::with_capacity(4 * 3 * 4);
        for y in 0u8..3 {
            for x in 0u8..4 {
                src.extend_from_slice(&[x, y, 100, 255]);
            }
        }
        let cropped = crop_rgba(&src, 4, 3, 1, 1, 2, 2).expect("valid crop");
        assert_eq!(
            cropped,
            vec![
                1, 1, 100, 255, 2, 1, 100, 255, // row y=1: x=1, x=2
                1, 2, 100, 255, 2, 2, 100, 255, // row y=2: x=1, x=2
            ]
        );
        // Encodes to a valid 2x2 PNG.
        let png = encode_png(&cropped, 2, 2).expect("valid png");
        assert_eq!(
            nsh_core::platform::clipboard::image_size(&png),
            Some((2, 2))
        );
    }
}

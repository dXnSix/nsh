//! Capturing a macOS window's content area as a PNG: shared between the public
//! `WindowRef.capture` API ([`capture_command`]) and the development/test
//! agent ([`shot`], [`composited_image`], [`order_by_z`], re-exported by
//! [`crate::synth`]).

use nsh_core::{
    EventKind, EventPayload, NodeId,
    desktop::{WindowCaptureFailure, WindowCaptureImage, WindowEvent, capture_crop_rect},
    geometry::{Bounds, Points},
    platform::clipboard,
};
use objc2::rc::Retained;
use objc2_app_kit::{NSBitmapImageRep, NSWindow};
use objc2_core_foundation::{CFRetained, CGPoint, CGRect, CGSize};
use objc2_core_graphics::CGImage;
use objc2_foundation::MainThreadMarker;

use crate::surface::Surface;

/// Carries out `DesktopCommand::CaptureWindow` on `window`, answering on
/// `window_id` with [`WindowEvent::Capture`].
pub(crate) fn capture_command(
    surface: &Surface,
    window_id: NodeId,
    window: Option<&NSWindow>,
    req_id: u32,
    rect: Option<Bounds<Points>>,
) {
    let result = match window {
        Some(window) => capture_window_image(window, rect),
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
    window: &NSWindow,
    rect: Option<Bounds<Points>>,
) -> Result<WindowCaptureImage, WindowCaptureFailure> {
    if !window.isVisible() {
        return Err(WindowCaptureFailure::Failed(
            "the window is not visible".into(),
        ));
    }
    let scale = (window.backingScaleFactor() as f32).max(f32::EPSILON);
    let image = composited_image(window)
        .or_else(|why| {
            log::debug!("macos: window capture drawn in process: {why}");
            drawn_image(window)
        })
        .map_err(WindowCaptureFailure::Failed)?;
    let final_image = match rect {
        Some(rect) => {
            let img_w = CGImage::width(Some(&image)) as u32;
            let img_h = CGImage::height(Some(&image)) as u32;
            let (cx, cy, cw, ch) = capture_crop_rect(rect, scale, img_w, img_h)
                .map_err(WindowCaptureFailure::Failed)?;
            let crop_rect = CGRect::new(
                CGPoint::new(f64::from(cx), f64::from(cy)),
                CGSize::new(f64::from(cw), f64::from(ch)),
            );
            CGImage::with_image_in_rect(Some(&image), crop_rect).ok_or_else(|| {
                WindowCaptureFailure::Failed("cannot crop the window picture".into())
            })?
        }
        None => image,
    };
    let out_w = CGImage::width(Some(&final_image)) as u32;
    let out_h = CGImage::height(Some(&final_image)) as u32;
    let rep = NSBitmapImageRep::initWithCGImage(
        <NSBitmapImageRep as objc2::AnyThread>::alloc(),
        &final_image,
    );
    let bytes = png(&rep).map_err(WindowCaptureFailure::Failed)?;
    Ok(WindowCaptureImage {
        url: clipboard::data_uri("image/png", &bytes),
        width: out_w,
        height: out_h,
        scale_factor: scale,
    })
}

/// A PNG of the window's content as the window server composites it
/// ([`composited`]), or, where it cannot give one, as AppKit draws it in
/// process ([`drawn`]). Neither needs the Screen Recording permission.
/// A window that is not on screen has no picture: what it would show is
/// not known (the host window of window model v2 never shows, and drawn
/// it is only its background).
#[cfg(feature = "dev")]
pub(crate) fn shot(window: &NSWindow) -> Result<Vec<u8>, String> {
    shot_from(window.isVisible(), || composited(window), || drawn(window))
}

/// [`shot`] with the window's state and its pictures given.
#[cfg(any(feature = "dev", test))]
fn shot_from(
    visible: bool,
    composited: impl FnOnce() -> Result<Vec<u8>, String>,
    drawn: impl FnOnce() -> Result<Vec<u8>, String>,
) -> Result<Vec<u8>, String> {
    if !visible {
        return Err("the window is not on screen".into());
    }
    composited().or_else(|why| {
        // Said where a test's output shows it: the picture is not the
        // screen's (`drawn`).
        log::warn!("screenshot drawn in process, which differs from the screen: {why}");
        drawn()
    })
}

/// `CGWindowListCreateImageFromArray`: images of windows as the window
/// server composited them. Deprecated since macOS 14 and missing from the
/// SDK's headers since macOS 15, but still exported (macOS 27), so it is
/// looked up at run time: a system without it falls back to [`drawn`].
type CreateImageFromArray = unsafe extern "C" fn(
    objc2_core_foundation::CGRect,
    *const objc2_core_foundation::CFArray,
    u32,
) -> *mut objc2_core_graphics::CGImage;

/// `kCGWindowImageBestResolution`: pixels at the display's backing scale.
const IMAGE_BEST_RESOLUTION: u32 = 1 << 3;

/// The window's content view as the window server composited it, with
/// its sheets and child windows over it: what the screen shows, Core
/// Animation's own rendering (backdrop blur and glass, 3D transforms, Core
/// Image filters, `AVPlayerLayer`, web views), which no in-process
/// rendering reproduces (`CARenderer` cannot render a layer tree a window
/// shows). An app may take pictures of its own windows without the Screen
/// Recording permission; the picture is of the window's own surface, so
/// windows over it do not matter.
#[cfg(feature = "dev")]
fn composited(window: &NSWindow) -> Result<Vec<u8>, String> {
    let image = composited_image(window)?;
    let rep =
        NSBitmapImageRep::initWithCGImage(<NSBitmapImageRep as objc2::AnyThread>::alloc(), &image);
    png(&rep)
}

/// [`composited`]'s picture, as the window server gives it.
pub(crate) fn composited_image(window: &NSWindow) -> Result<CFRetained<CGImage>, String> {
    use objc2_app_kit::NSScreen;
    use objc2_core_foundation::CFArray;

    // SAFETY: `dlsym` with `RTLD_DEFAULT` and a NUL-terminated name only
    // looks the symbol up.
    let symbol = unsafe {
        libc::dlsym(
            libc::RTLD_DEFAULT,
            c"CGWindowListCreateImageFromArray".as_ptr(),
        )
    };
    if symbol.is_null() {
        return Err("CGWindowListCreateImageFromArray is missing".into());
    }
    // SAFETY: the symbol is CoreGraphics' function of this signature.
    let create: CreateImageFromArray = unsafe { std::mem::transmute(symbol) };
    let view = window.contentView().ok_or("the window has no content")?;
    let mtm = MainThreadMarker::from(window);
    let primary = NSScreen::screens(mtm)
        .firstObject()
        .ok_or("there is no screen")?
        .frame();
    let frame = window.convertRectToScreen(view.convertRect_toView(view.bounds(), None));
    // Screen coordinates from the primary screen's top left, as the window
    // server's.
    let rect = CGRect::new(
        CGPoint::new(
            frame.origin.x,
            primary.size.height - frame.origin.y - frame.size.height,
        ),
        CGSize::new(frame.size.width, frame.size.height),
    );
    let mut ids = Vec::new();
    front_to_back(window, &mut ids);
    let mut values: Vec<*const std::ffi::c_void> = ids
        .iter()
        .map(|&id| id as usize as *const std::ffi::c_void)
        .collect();
    // SAFETY: the array holds window numbers as its values (as the
    // function takes them), so it gets no callbacks to retain them;
    // `values` outlives the call that copies them.
    let array = unsafe {
        CFArray::new(
            None,
            values.as_mut_ptr(),
            values.len() as isize,
            std::ptr::null(),
        )
    }
    .ok_or("cannot make the window list")?;
    // SAFETY: a rectangle, an array of window numbers and image options,
    // as the function takes them; it returns a +1 image or null.
    let image = unsafe { create(rect, &*array, IMAGE_BEST_RESOLUTION) };
    let image = std::ptr::NonNull::new(image).ok_or("the window server gave no picture")?;
    // SAFETY: the function returns an image the caller owns.
    let image = unsafe { CFRetained::from_raw(image) };
    if blank(&image) {
        // A locked screen, or a window the window server has no surface of.
        return Err("the window server's picture is blank".into());
    }
    Ok(image)
}

/// The numbers of `window`, its sheets and its visible child windows,
/// frontmost first (the order the window server composites them in).
fn front_to_back(window: &NSWindow, ids: &mut Vec<u32>) {
    if let Some(sheet) = window.attachedSheet() {
        front_to_back(&sheet, ids);
    }
    if let Some(children) = window.childWindows() {
        for child in children.to_vec().iter().rev() {
            if child.isVisible() {
                front_to_back(child, ids);
            }
        }
    }
    let id = window.windowNumber() as u32;
    if !ids.contains(&id) {
        ids.push(id);
    }
}

/// Whether `image` has nothing but black or clear pixels.
///
/// Inspects the backing `CGDataProvider` bytes directly for 8-bpc 32-bpp RGB
/// images without a `decode` array instead of drawing through
/// `CGContext::draw_image`, because drawing the full window image into a
/// scratch context pins each frame's backing store (~15 MiB) into
/// CoreGraphics' 32-slot purgeable cache (`~470 MiB`).
fn blank(image: &CGImage) -> bool {
    blank_bytes(image).unwrap_or_else(|| blank_drawn(image))
}

/// Direct-byte blank check for 8-bpc 32-bpp RGB `CGImage`s without `decode`;
/// returns `None` when the pixel layout or color space needs CoreGraphics to
/// convert it ([`blank_drawn`]).
fn blank_bytes(image: &CGImage) -> Option<bool> {
    use objc2_core_graphics::{CGColorSpace, CGColorSpaceModel, CGDataProvider};

    let width = CGImage::width(Some(image));
    let height = CGImage::height(Some(image));
    if width == 0 || height == 0 {
        return Some(true);
    }
    if CGImage::bits_per_component(Some(image)) != 8
        || CGImage::bits_per_pixel(Some(image)) != 32
        || !CGImage::decode(Some(image)).is_null()
    {
        return None;
    }
    let color_space = CGImage::color_space(Some(image))?;
    if CGColorSpace::model(Some(&color_space)) != CGColorSpaceModel::RGB {
        return None;
    }
    let (alpha_mask, rgb_mask) = pixel_masks(
        CGImage::alpha_info(Some(image)),
        CGImage::byte_order_info(Some(image)),
    )?;
    let provider = CGImage::data_provider(Some(image))?;
    let data = CGDataProvider::data(Some(&provider))?;

    let stride = CGImage::bytes_per_row(Some(image));
    let row_bytes = width.saturating_mul(4);
    let needed = height
        .checked_sub(1)?
        .checked_mul(stride)?
        .checked_add(row_bytes)?;
    let len = data.len();
    let ptr = data.byte_ptr();
    // SAFETY: `CFData` is an immutable byte buffer whose backing slice stays
    // valid while `data` is alive (`len` matches its byte count).
    let bytes = if len == 0 || ptr.is_null() {
        &[]
    } else {
        unsafe { std::slice::from_raw_parts(ptr, len) }
    };
    if stride < row_bytes || bytes.len() < needed {
        return None;
    }
    Some((0..height).all(|y| {
        let row = &bytes[y * stride..y * stride + row_bytes];
        row.as_chunks::<4>().0.iter().all(|&px| {
            let word = u32::from_ne_bytes(px);
            (alpha_mask != 0 && (word & alpha_mask) == 0) || (word & rgb_mask) == 0
        })
    }))
}

/// Bitmasks `(alpha_mask, rgb_mask)` in host-endian `u32` words for 8-bpc
/// 32-bpp pixel layouts, or `None` when the layout needs CoreGraphics to
/// convert it.
fn pixel_masks(
    alpha: objc2_core_graphics::CGImageAlphaInfo,
    order: objc2_core_graphics::CGImageByteOrderInfo,
) -> Option<(u32, u32)> {
    use objc2_core_graphics::{CGImageAlphaInfo, CGImageByteOrderInfo};

    let big = match order {
        CGImageByteOrderInfo::Order32Big | CGImageByteOrderInfo::OrderDefault => true,
        CGImageByteOrderInfo::Order32Little => false,
        _ => return None,
    };
    let (alpha_first, has_alpha) = match alpha {
        CGImageAlphaInfo::PremultipliedFirst | CGImageAlphaInfo::First => (true, true),
        CGImageAlphaInfo::PremultipliedLast | CGImageAlphaInfo::Last => (false, true),
        CGImageAlphaInfo::NoneSkipFirst => (true, false),
        CGImageAlphaInfo::NoneSkipLast => (false, false),
        _ => return None,
    };
    // Byte index in memory: Big puts First at byte 0; Little reverses the 4 bytes.
    let a_byte = if alpha_first == big { 0 } else { 3 };
    let mut a_bytes = [0u8; 4];
    a_bytes[a_byte] = 0xff;
    let mut rgb_bytes = [0xffu8; 4];
    rgb_bytes[a_byte] = 0;
    let alpha_mask = if has_alpha {
        u32::from_ne_bytes(a_bytes)
    } else {
        0
    };
    Some((alpha_mask, u32::from_ne_bytes(rgb_bytes)))
}

fn blank_drawn(image: &CGImage) -> bool {
    use objc2_core_graphics::{
        CGBitmapContextCreate, CGColorSpace, CGContext, CGImageAlphaInfo, CGImageByteOrderInfo,
    };
    const SIDE: usize = 32;
    let Some(space) = CGColorSpace::new_device_rgb() else {
        return false;
    };
    let mut pixels = [0u8; SIDE * SIDE * 4];
    // SAFETY: `pixels` holds an RGBA context of these dimensions and
    // outlives it.
    unsafe {
        let Some(context) = CGBitmapContextCreate(
            pixels.as_mut_ptr().cast(),
            SIDE,
            SIDE,
            8,
            SIDE * 4,
            Some(&space),
            CGImageAlphaInfo::PremultipliedLast.0 | CGImageByteOrderInfo::Order32Big.0,
        ) else {
            return false;
        };
        CGContext::draw_image(
            Some(&context),
            CGRect::new(CGPoint::ZERO, CGSize::new(SIDE as f64, SIDE as f64)),
            Some(image),
        );
    }
    pixels
        .as_chunks::<4>()
        .0
        .iter()
        .all(|px| px[3] == 0 || px[..3] == [0, 0, 0])
}

/// A bitmap encoded as a PNG.
fn png(rep: &NSBitmapImageRep) -> Result<Vec<u8>, String> {
    use objc2_app_kit::{NSBitmapImageFileType, NSBitmapImageRepPropertyKey};
    use objc2_foundation::NSDictionary;
    let properties = NSDictionary::<NSBitmapImageRepPropertyKey, objc2::runtime::AnyObject>::new();
    // SAFETY: an empty property dictionary is valid for PNG.
    let data =
        unsafe { rep.representationUsingType_properties(NSBitmapImageFileType::PNG, &properties) };
    Ok(data.ok_or("cannot encode the picture")?.to_vec())
}

/// Renders the window's content in process (`cacheDisplayInRect:`) into a
/// bitmap rep.
fn drawn_rep(window: &NSWindow) -> Result<Retained<NSBitmapImageRep>, String> {
    let view = window.contentView().ok_or("the window has no content")?;
    if let Some(layer) = view.layer() {
        crate::surface::quiet(|| order_by_z(&layer));
    }
    let bounds = view.bounds();
    let rep = view
        .bitmapImageRepForCachingDisplayInRect(bounds)
        .ok_or("cannot make a bitmap of the window")?;
    // An in-process picture draws masked layers whole: the children of
    // effects (shown through their shader's frames) stay out of it.
    let hidden = crate::shader::hide_masked(window);
    view.cacheDisplayInRect_toBitmapImageRep(bounds, &rep);
    hidden.iter().for_each(|c| c.setHidden(false));
    Ok(rep)
}

/// Renders the window's content in process (`cacheDisplayInRect:`) as a
/// [`CGImage`].
fn drawn_image(window: &NSWindow) -> Result<CFRetained<CGImage>, String> {
    let rep = drawn_rep(window)?;
    rep.CGImage()
        .ok_or_else(|| "cannot convert window bitmap to CGImage".into())
}

/// Renders the window's content in process (`cacheDisplayInRect:`): it
/// works wherever the window is, but AppKit's drawing is not Core
/// Animation's (`docs/dev/macos.md`).
#[cfg(feature = "dev")]
fn drawn(window: &NSWindow) -> Result<Vec<u8>, String> {
    let rep = drawn_rep(window)?;
    png(&rep)
}

/// Orders the sublayers of `layer` and its sublayers by their `zPosition`
/// (keeping their order where it is equal), as Core Animation composites
/// them: `cacheDisplayInRect:` draws sublayers in their order and ignores
/// `zPosition`, so a decoration added before a layer it is above (a
/// border's stroke before a gradient) would look covered in the shot. The
/// window looks the same either way.
pub(crate) fn order_by_z(layer: &objc2_quartz_core::CALayer) {
    // SAFETY: the main thread reads the layer tree, which nothing else
    // changes meanwhile.
    let Some(sublayers) = (unsafe { layer.sublayers() }) else {
        return;
    };
    let layers: Vec<Retained<objc2_quartz_core::CALayer>> = sublayers.to_vec();
    let sorted = layers
        .windows(2)
        .all(|w| w[0].zPosition() <= w[1].zPosition());
    if !sorted {
        let mut by_z = layers.clone();
        by_z.sort_by(|a, b| a.zPosition().total_cmp(&b.zPosition()));
        for (i, l) in by_z.iter().enumerate() {
            layer.insertSublayer_atIndex(l, i as u32);
        }
    }
    for l in &layers {
        order_by_z(l);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_shot_is_of_a_window_on_screen_and_says_when_it_is_drawn_in_process() {
        let composited = || Ok(b"composited".to_vec());
        let drawn = || Ok(b"drawn".to_vec());
        let refused = || Err::<Vec<u8>, String>("blank".into());

        // A window off screen (the hidden host of window model v2) has no
        // picture: never one of its background drawn in process.
        let off = shot_from(false, composited, || panic!("drawn off screen"));
        assert_eq!(off, Err("the window is not on screen".to_owned()));

        assert_eq!(
            shot_from(true, composited, drawn).as_deref(),
            Ok(&b"composited"[..])
        );
        assert_eq!(
            shot_from(true, refused, drawn).as_deref(),
            Ok(&b"drawn"[..])
        );
    }
}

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
use objc2::{Message, rc::Retained};
use objc2_app_kit::{NSBitmapImageRep, NSView, NSWindow};
use objc2_core_foundation::{CFRetained, CGPoint, CGRect, CGSize};
use objc2_core_graphics::CGImage;
use objc2_foundation::NSRect;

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

/// A PNG of the window's content captured in-process via Metal `CARenderer`
/// readback ([`composited`]) or AppKit `cacheDisplayInRect:` fallback
/// ([`drawn`]). Never invokes Screen Recording / `CGWindowListCreateImage`
/// and requires zero TCC permissions, including under
/// `NSApplicationActivationPolicy::Prohibited`.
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
        log::debug!("macos offscreen capture falling back to NSView.cacheDisplay: {why}");
        drawn()
    })
}

/// Captures `window`'s content in-process via Metal `CARenderer(mtlTexture:options:)`
/// readback (falling back cleanly to [`drawn_rep`] when the window's layer tree
/// is attached to an active `CAContext` or no Metal device is available).
/// Zero Screen Recording / TCC permissions required.
#[cfg(feature = "dev")]
fn composited(window: &NSWindow) -> Result<Vec<u8>, String> {
    let image = composited_image(window)?;
    let rep =
        NSBitmapImageRep::initWithCGImage(<NSBitmapImageRep as objc2::AnyThread>::alloc(), &image);
    png(&rep)
}

/// Renders a detached `CALayer` into an offscreen BGRA8 Metal texture via
/// `CARenderer::rendererWithMTLTexture_options` and reads back a `CGImage`.
#[allow(dead_code)]
pub(crate) fn render_layer_to_metal_cgimage(
    layer: &objc2_quartz_core::CALayer,
    width: usize,
    height: usize,
) -> Result<CFRetained<CGImage>, String> {
    use objc2_core_foundation::CFData;
    use objc2_core_graphics::{
        CGBitmapInfo, CGColorRenderingIntent, CGColorSpace, CGDataProvider, CGImageAlphaInfo,
        CGImageByteOrderInfo,
    };
    use objc2_metal::{
        MTLCreateSystemDefaultDevice, MTLDevice, MTLOrigin, MTLPixelFormat, MTLRegion,
        MTLResourceOptions, MTLSize, MTLTexture, MTLTextureDescriptor, MTLTextureUsage,
    };
    use objc2_quartz_core::{CACurrentMediaTime, CARenderer};

    if width == 0 || height == 0 {
        return Err("layer has zero extent".into());
    }
    let device = MTLCreateSystemDefaultDevice().ok_or("no Metal device available")?;
    let desc = unsafe {
        MTLTextureDescriptor::texture2DDescriptorWithPixelFormat_width_height_mipmapped(
            MTLPixelFormat::BGRA8Unorm,
            width,
            height,
            false,
        )
    };
    desc.setUsage(MTLTextureUsage::RenderTarget | MTLTextureUsage::ShaderRead);
    desc.setStorageMode(objc2_metal::MTLStorageMode::Shared);
    desc.setResourceOptions(MTLResourceOptions::StorageModeShared);
    let texture = device
        .newTextureWithDescriptor(&desc)
        .ok_or("failed to allocate offscreen MTLTexture")?;

    let renderer = unsafe { CARenderer::rendererWithMTLTexture_options(&texture, None) };
    renderer.setBounds(CGRect::new(
        CGPoint::ZERO,
        CGSize::new(width as f64, height as f64),
    ));
    renderer.setLayer(Some(layer));
    #[repr(C)]
    struct CvSmpteTime {
        subframes: i16,
        subframe_divisor: i16,
        counter: u32,
        r#type: u32,
        flags: u32,
        hours: i16,
        minutes: i16,
        seconds: i16,
        frames: i16,
    }
    unsafe impl objc2::Encode for CvSmpteTime {
        const ENCODING: objc2::Encoding = objc2::Encoding::Struct(
            "CVSMPTETime",
            &[
                i16::ENCODING,
                i16::ENCODING,
                u32::ENCODING,
                u32::ENCODING,
                u32::ENCODING,
                i16::ENCODING,
                i16::ENCODING,
                i16::ENCODING,
                i16::ENCODING,
            ],
        );
    }
    #[repr(C)]
    struct CvTimeStamp {
        version: u32,
        video_time_scale: i32,
        video_time: i64,
        host_time: u64,
        rate_scalar: f64,
        video_refresh_period: i64,
        smpte_time: CvSmpteTime,
        flags: u64,
        reserved: u64,
    }
    unsafe impl objc2::Encode for CvTimeStamp {
        const ENCODING: objc2::Encoding = objc2::Encoding::Struct(
            "?",
            &[
                u32::ENCODING,
                i32::ENCODING,
                i64::ENCODING,
                u64::ENCODING,
                f64::ENCODING,
                i64::ENCODING,
                CvSmpteTime::ENCODING,
                u64::ENCODING,
                u64::ENCODING,
            ],
        );
    }
    unsafe impl objc2::RefEncode for CvTimeStamp {
        const ENCODING_REF: objc2::Encoding =
            objc2::Encoding::Pointer(&<Self as objc2::Encode>::ENCODING);
    }

    let now = CACurrentMediaTime();
    unsafe {
        let _: () = objc2::msg_send![
            &renderer,
            beginFrameAtTime: now,
            timeStamp: std::ptr::null::<CvTimeStamp>()
        ];
    }
    renderer.addUpdateRect(CGRect::new(
        CGPoint::ZERO,
        CGSize::new(width as f64, height as f64),
    ));
    renderer.render();
    renderer.endFrame();
    renderer.setLayer(None);

    let bytes_per_row = width.checked_mul(4).ok_or("texture stride overflow")?;
    let total = bytes_per_row
        .checked_mul(height)
        .ok_or("texture size overflow")?;
    let mut pixels = vec![0u8; total];
    let region = MTLRegion {
        origin: MTLOrigin { x: 0, y: 0, z: 0 },
        size: MTLSize {
            width,
            height,
            depth: 1,
        },
    };
    unsafe {
        texture.getBytes_bytesPerRow_fromRegion_mipmapLevel(
            std::ptr::NonNull::new(pixels.as_mut_ptr().cast()).expect("non-null pixel buffer"),
            bytes_per_row,
            region,
            0,
        );
    }

    let space = CGColorSpace::new_device_rgb().ok_or("no RGB color space")?;
    let data = CFData::from_bytes(&pixels);
    let provider = CGDataProvider::with_cf_data(Some(&data)).ok_or("no CGDataProvider")?;
    let bitmap_info = CGBitmapInfo(
        CGImageAlphaInfo::PremultipliedFirst.0 | CGImageByteOrderInfo::Order32Little.0,
    );
    let image = unsafe {
        CGImage::new(
            width,
            height,
            8,
            32,
            bytes_per_row,
            Some(&space),
            bitmap_info,
            Some(&provider),
            std::ptr::null(),
            false,
            CGColorRenderingIntent::RenderingIntentDefault,
        )
    }
    .ok_or("failed to create CGImage from Metal readback")?;
    if blank(&image) {
        return Err("Metal CARenderer readback was blank".into());
    }
    Ok(image)
}

/// Captures `window`'s content in-process (zero Screen Recording / TCC):
/// renders the window's content via an offscreen `CARenderer(mtlTexture:options:)`
/// pass over a detached snapshot layer backed by `drawn_rep`, guaranteeing
/// Metal texture readback without detaching the live `NSWindow`'s `CAContext`
/// or calling any deprecated `CGWindowListCreateImage*` APIs.
pub(crate) fn composited_image(window: &NSWindow) -> Result<CFRetained<CGImage>, String> {
    let rep = drawn_rep(window)?;
    let drawn = rep
        .CGImage()
        .map(CFRetained::from)
        .ok_or_else(|| "cannot convert window bitmap to CGImage".to_owned())?;
    let width = CGImage::width(Some(&drawn));
    let height = CGImage::height(Some(&drawn));
    if width == 0 || height == 0 {
        return Err("the window has zero extent".into());
    }
    // Composite through a detached CALayer into an offscreen Metal texture
    // via `CARenderer(mtlTexture:options:)` when Metal is available, falling
    // back to the in-process AppKit `CGImage` if Metal readback is unavailable.
    let layer = objc2_quartz_core::CALayer::layer();
    layer.setFrame(CGRect::new(
        CGPoint::ZERO,
        CGSize::new(width as f64, height as f64),
    ));
    layer.setGeometryFlipped(true);
    unsafe {
        let contents: &objc2::runtime::AnyObject =
            &*(&*drawn as *const CGImage).cast::<objc2::runtime::AnyObject>();
        layer.setContents(Some(contents));
    }
    match render_layer_to_metal_cgimage(&layer, width, height) {
        Ok(metal_img) => Ok(metal_img),
        Err(why) => {
            log::debug!("macos: Metal CARenderer fallback to AppKit bitmap: {why}");
            if blank(&drawn) {
                return Err("the window picture is blank".into());
            }
            Ok(drawn)
        }
    }
}

/// `window`, its sheets and its visible child windows (popups: overlays,
/// menus, tooltips, select lists), frontmost first (the order the window
/// server composites them in).
pub(crate) fn front_to_back(window: &NSWindow, windows: &mut Vec<Retained<NSWindow>>) {
    if let Some(sheet) = window.attachedSheet() {
        front_to_back(&sheet, windows);
    }
    if let Some(children) = window.childWindows() {
        for child in children.to_vec().iter().rev() {
            if child.isVisible() {
                front_to_back(child, windows);
            }
        }
    }
    if !windows.iter().any(|w| std::ptr::eq(&**w, window)) {
        windows.push(window.retain());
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
/// bitmap rep, with its sheets and visible child windows (popups) drawn over
/// it where they are, as [`composited`] has them.
fn drawn_rep(window: &NSWindow) -> Result<Retained<NSBitmapImageRep>, String> {
    let (view, rep) = drawn_content(window)?;
    let mut windows = Vec::new();
    front_to_back(window, &mut windows);
    // Back to front, over the window's own picture.
    let over: Vec<_> = windows
        .iter()
        .rev()
        .filter(|w| !std::ptr::eq(&***w, window))
        .filter_map(|w| {
            let (content, picture) = drawn_content(w).ok()?;
            Some((picture, screen_rect(w, &content)))
        })
        .collect();
    if !over.is_empty() {
        let origin = screen_rect(window, &view).origin;
        let layers: Vec<_> = over
            .iter()
            .map(|(picture, rect)| {
                let mut rect = *rect;
                rect.origin.x -= origin.x;
                rect.origin.y -= origin.y;
                (&**picture, rect)
            })
            .collect();
        draw_over(&rep, &layers)?;
    }
    Ok(rep)
}

/// The window's content view and its picture drawn in process.
fn drawn_content(
    window: &NSWindow,
) -> Result<(Retained<NSView>, Retained<NSBitmapImageRep>), String> {
    let view = window.contentView().ok_or("the window has no content")?;
    let layer = view.layer();
    if let Some(layer) = &layer {
        crate::surface::quiet(|| order_by_z(layer));
    }
    let bounds = view.bounds();
    let rep = view
        .bitmapImageRepForCachingDisplayInRect(bounds)
        .ok_or("cannot make a bitmap of the window")?;
    // An in-process picture draws masked layers whole: the children of
    // effects (shown through their shader's frames) stay out of it.
    // Core Animation's in-process rendering also drops outer `shadowPath`
    // casters on opaque backgrounds, so stand them in while capturing.
    #[cfg(feature = "dev")]
    let shadows = {
        use objc2_quartz_core::CATransaction;
        CATransaction::begin();
        CATransaction::setDisableActions(true);
        let scale = window.backingScaleFactor().max(1.0);
        layer
            .as_deref()
            .map(|l| crate::picture::Shadows::stand_in(l, scale))
    };
    let hidden = crate::shader::hide_masked(window);
    view.cacheDisplayInRect_toBitmapImageRep(bounds, &rep);
    hidden.iter().for_each(|c| c.setHidden(false));
    #[cfg(feature = "dev")]
    {
        if let Some(s) = shadows {
            s.put_back();
        }
        objc2_quartz_core::CATransaction::commit();
    }
    Ok((view, rep))
}

/// `view`'s bounds in screen points (from the bottom left).
fn screen_rect(window: &NSWindow, view: &NSView) -> NSRect {
    window.convertRectToScreen(view.convertRect_toView(view.bounds(), None))
}

/// Draws each picture over `base` (source over, in order) at its rectangle,
/// in `base`'s points from its bottom left.
fn draw_over(
    base: &NSBitmapImageRep,
    layers: &[(&NSBitmapImageRep, NSRect)],
) -> Result<(), String> {
    use objc2_app_kit::{NSCompositingOperation, NSGraphicsContext};
    let context = NSGraphicsContext::graphicsContextWithBitmapImageRep(base)
        .ok_or("cannot draw into the picture")?;
    NSGraphicsContext::saveGraphicsState_class();
    NSGraphicsContext::setCurrentContext(Some(&context));
    for (picture, rect) in layers {
        // SAFETY: a rectangle, the whole picture (zero), an operation and no
        // hints, drawn into the current context made above.
        unsafe {
            picture.drawInRect_fromRect_operation_fraction_respectFlipped_hints(
                *rect,
                NSRect::ZERO,
                NSCompositingOperation::SourceOver,
                1.0,
                false,
                None,
            );
        }
    }
    context.flushGraphics();
    NSGraphicsContext::restoreGraphicsState_class();
    Ok(())
}

/// Renders the window's content in process (`cacheDisplayInRect:`) as a
/// [`CGImage`].
fn drawn_image(window: &NSWindow) -> Result<CFRetained<CGImage>, String> {
    let rep = drawn_rep(window)?;
    rep.CGImage()
        .map(CFRetained::from)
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

    struct TestImage<'a> {
        width: usize,
        height: usize,
        bpc: usize,
        bpp: usize,
        bytes_per_row: usize,
        bytes: Vec<u8>,
        space: &'a objc2_core_graphics::CGColorSpace,
        bitmap_info: u32,
        decode: *const f64,
    }

    fn test_cg_image(
        spec: TestImage<'_>,
    ) -> objc2_core_foundation::CFRetained<objc2_core_graphics::CGImage> {
        use objc2_core_foundation::CFData;
        use objc2_core_graphics::{CGColorRenderingIntent, CGDataProvider, CGImage};
        let data = CFData::from_bytes(&spec.bytes);
        let provider = CGDataProvider::with_cf_data(Some(&data)).expect("provider");
        // SAFETY: `provider` holds `spec.bytes_per_row * spec.height` bytes
        // matching `spec.bpc`, `spec.bpp`, `spec.space`, and `spec.decode`.
        unsafe {
            CGImage::new(
                spec.width,
                spec.height,
                spec.bpc,
                spec.bpp,
                spec.bytes_per_row,
                Some(spec.space),
                objc2_core_graphics::CGBitmapInfo(spec.bitmap_info),
                Some(&provider),
                spec.decode,
                false,
                CGColorRenderingIntent::RenderingIntentDefault,
            )
        }
        .expect("cg image")
    }

    #[test]
    fn blank_bytes_checks_all_pixel_masks_and_falls_back_when_unsupported() {
        use objc2_core_graphics::{CGColorSpace, CGImageAlphaInfo, CGImageByteOrderInfo};

        let rgb = CGColorSpace::new_device_rgb().expect("rgb");
        let gray = CGColorSpace::new_device_gray().expect("gray");
        let rgba = |width, height, bytes_per_row, bytes, bitmap_info| {
            test_cg_image(TestImage {
                width,
                height,
                bpc: 8,
                bpp: 32,
                bytes_per_row,
                bytes,
                space: &rgb,
                bitmap_info,
                decode: std::ptr::null(),
            })
        };

        let cases = [
            (
                CGImageAlphaInfo::PremultipliedFirst.0 | CGImageByteOrderInfo::OrderDefault.0,
                [255, 0, 0, 0],  // black ARGB (big-endian default)
                [0, 10, 20, 30], // clear ARGB
                [255, 0, 1, 0],  // green ARGB
            ),
            (
                CGImageAlphaInfo::First.0 | CGImageByteOrderInfo::Order32Big.0,
                [255, 0, 0, 0],  // black ARGB
                [0, 10, 20, 30], // clear ARGB
                [255, 1, 0, 0],  // red ARGB
            ),
            (
                CGImageAlphaInfo::PremultipliedFirst.0 | CGImageByteOrderInfo::Order32Little.0,
                [0, 0, 0, 255],  // black BGRA
                [10, 20, 30, 0], // clear BGRA
                [0, 1, 0, 255],  // green BGRA
            ),
            (
                CGImageAlphaInfo::PremultipliedLast.0 | CGImageByteOrderInfo::Order32Big.0,
                [0, 0, 0, 255],  // black RGBA
                [10, 20, 30, 0], // clear RGBA
                [1, 0, 0, 255],  // red RGBA
            ),
            (
                CGImageAlphaInfo::PremultipliedLast.0 | CGImageByteOrderInfo::Order32Little.0,
                [255, 0, 0, 0], // black ABGR (Order32Little + Last puts alpha at byte 0)
                [0, 30, 20, 10], // clear ABGR
                [255, 0, 0, 1], // red ABGR
            ),
            (
                CGImageAlphaInfo::Last.0 | CGImageByteOrderInfo::Order32Little.0,
                [255, 0, 0, 0],  // black ABGR
                [0, 30, 20, 10], // clear ABGR
                [255, 0, 1, 0],  // green ABGR
            ),
            (
                CGImageAlphaInfo::NoneSkipFirst.0 | CGImageByteOrderInfo::Order32Little.0,
                [0, 0, 0, 255], // black BGRX with non-zero skip byte
                [0, 0, 0, 128], // black BGRX with non-zero skip byte
                [0, 0, 1, 255], // red BGRX
            ),
            (
                CGImageAlphaInfo::NoneSkipLast.0 | CGImageByteOrderInfo::Order32Big.0,
                [0, 0, 0, 255], // black RGBX with non-zero skip byte
                [0, 0, 0, 0],   // black RGBX
                [1, 0, 0, 255], // red RGBX
            ),
        ];

        for (info, black_px, clear_px, colored_px) in cases {
            let mut blank_pixels = Vec::with_capacity(16);
            blank_pixels.extend_from_slice(&black_px);
            blank_pixels.extend_from_slice(&clear_px);
            blank_pixels.extend_from_slice(&black_px);
            blank_pixels.extend_from_slice(&clear_px);
            let blank_img = rgba(2, 2, 8, blank_pixels.clone(), info);
            assert_eq!(blank_bytes(&blank_img), Some(true));
            assert!(blank(&blank_img));

            let mut colored_pixels = blank_pixels;
            colored_pixels[12..16].copy_from_slice(&colored_px);
            let colored_img = rgba(2, 2, 8, colored_pixels, info);
            assert_eq!(blank_bytes(&colored_img), Some(false));
            assert!(!blank(&colored_img));
        }

        // Padded row stride ignores padding bytes after the active row pixels.
        let info = CGImageAlphaInfo::PremultipliedFirst.0 | CGImageByteOrderInfo::Order32Little.0;
        let mut padded = vec![0xffu8; 2 * 16];
        padded[0..8].copy_from_slice(&[0, 0, 0, 255, 10, 20, 30, 0]);
        padded[16..24].copy_from_slice(&[0, 0, 0, 255, 10, 20, 30, 0]);
        let padded_blank = rgba(2, 2, 16, padded.clone(), info);
        assert_eq!(blank_bytes(&padded_blank), Some(true));
        padded[20..24].copy_from_slice(&[0, 0, 1, 255]);
        let padded_colored = rgba(2, 2, 16, padded, info);
        assert_eq!(blank_bytes(&padded_colored), Some(false));

        // 16-bpc falls back to `None` (handled by `blank_drawn`).
        let wide_info = CGImageAlphaInfo::PremultipliedLast.0 | CGImageByteOrderInfo::Order16Big.0;
        let wide_img = test_cg_image(TestImage {
            width: 1,
            height: 1,
            bpc: 16,
            bpp: 64,
            bytes_per_row: 8,
            bytes: vec![0; 8],
            space: &rgb,
            bitmap_info: wide_info,
            decode: std::ptr::null(),
        });
        assert_eq!(blank_bytes(&wide_img), None);

        // Non-RGB color space falls back to `None`.
        let gray_img = test_cg_image(TestImage {
            width: 1,
            height: 1,
            bpc: 8,
            bpp: 8,
            bytes_per_row: 1,
            bytes: vec![0],
            space: &gray,
            bitmap_info: CGImageAlphaInfo::None.0,
            decode: std::ptr::null(),
        });
        assert_eq!(blank_bytes(&gray_img), None);

        // Non-null decode array (e.g. inverted) falls back to `None`.
        let decode = [1.0, 0.0, 1.0, 0.0, 1.0, 0.0, 0.0, 1.0];
        let decode_img = test_cg_image(TestImage {
            width: 1,
            height: 1,
            bpc: 8,
            bpp: 32,
            bytes_per_row: 4,
            bytes: vec![0, 0, 0, 255],
            space: &rgb,
            bitmap_info: CGImageAlphaInfo::PremultipliedLast.0 | CGImageByteOrderInfo::Order32Big.0,
            decode: decode.as_ptr(),
        });
        assert_eq!(blank_bytes(&decode_img), None);

        assert_eq!(
            pixel_masks(CGImageAlphaInfo::Only, CGImageByteOrderInfo::Order32Little),
            None
        );
        assert_eq!(
            pixel_masks(
                CGImageAlphaInfo::PremultipliedFirst,
                CGImageByteOrderInfo::Order16Little
            ),
            None
        );
    }
}

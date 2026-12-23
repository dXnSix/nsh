//! Pictures of a window's content drawn in the app's process, for a design
//! tool (`nsh/design`'s `picture`, [`crate::design`]): Core Animation's
//! `renderInContext:` of the content's layers at any scale and of any part,
//! into raw sRGB pixels. It needs neither the Screen Recording permission
//! nor the window shown, and the window shows nothing different meanwhile:
//! what the picture changes in the layers is put back in the same Core
//! Animation transaction, so the window server never sees it.
//!
//! Two things are drawn for the picture as the screen shows them, not as
//! an in-process rendering would:
//!
//! - **Outer box shadows** (`crate::visual`'s casters): an in-process
//!   rendering draws no shadow from a `shadowPath`, and cuts a masked
//!   layer off at its bounds. Each shadow holder's shadows are drawn here
//!   into an image from its casters' paths, offsets, blur and colours
//!   (the box left out where the holder's mask leaves it out), shown in
//!   their place while the picture is taken.
//! - **Animations that loop with no end** (a spinner) stand at the start of
//!   the run they are in ([`nsh_core::animation::Animator::at_loop_starts`]).

use std::rc::Rc;

use objc2::{MainThreadMarker, rc::Retained};
use objc2_app_kit::{NSScreen, NSView, NSWindow};
use objc2_core_foundation::{CFRetained, CGFloat, CGPoint, CGRect, CGSize};
use objc2_core_graphics::{CGColor, CGContext, CGImage, CGPath};
use objc2_foundation::ns_string;
use objc2_quartz_core::{CALayer, CAShapeLayer, CATransaction};

use crate::surface::Surface;

/// The name `crate::visual` gives the layer holding a view's outer box
/// shadows' casters.
pub(crate) const SHADOWS: &str = "nsh.shadows";

/// How a CSS-like blur is drawn by Core Graphics for Core Animation's
/// `shadowRadius` (close to the Gaussian's deviation): its blur is twice it.
const BLUR_PER_RADIUS: CGFloat = 2.0;

/// A picture: premultiplied RGBA, 8 bits a channel, sRGB, rows from the top,
/// no padding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Raw {
    /// Its width in pixels.
    pub width: u32,
    /// Its height in pixels.
    pub height: u32,
    /// `width * height * 4` bytes.
    pub pixels: Vec<u8>,
}

/// Why there is no picture: a code of `nsh_core::runtime::design::codes`
/// and a message.
pub(crate) type Failed = (&'static str, String);

thread_local! {
    /// Ordered-out or offscreen `NSWindow` pointers currently undergoing a
    /// synchronous [`draw`] / [`draw_batch`] capture, so [`crate::view::Views`]
    /// treats their subtree as visible during `revisit()`.
    static CAPTURING: std::cell::RefCell<Vec<usize>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Whether `window` is actively being captured synchronously by [`draw`] or
/// [`draw_batch`].
pub(crate) fn is_capturing(window: &NSWindow) -> bool {
    let ptr = (window as *const NSWindow).addr();
    CAPTURING.with_borrow(|c| c.contains(&ptr))
}

struct CapturingGuard(Option<usize>);

impl CapturingGuard {
    fn enter(window: Option<&NSWindow>) -> Self {
        let ptr = window.map(|w| (w as *const NSWindow).addr());
        if let Some(p) = ptr {
            CAPTURING.with_borrow_mut(|c| c.push(p));
            crate::sight::moved();
        }
        Self(ptr)
    }
}

impl Drop for CapturingGuard {
    fn drop(&mut self) {
        if let Some(p) = self.0 {
            CAPTURING.with_borrow_mut(|c| {
                if let Some(pos) = c.iter().rposition(|&x| x == p) {
                    c.remove(pos);
                }
            });
            crate::sight::moved();
        }
    }
}

/// `content` (a window's content view, laid out) drawn at `scale` pixels a
/// point: all of it, or `rect` (its points from its top left), which must
/// lie within it. `surface`, the surface whose views it shows, stands its
/// endless animations at their first frame for the picture.
pub(crate) fn draw(
    content: &NSView,
    scale: f64,
    rect: Option<CGRect>,
    surface: Option<&Rc<Surface>>,
) -> Result<Raw, Failed> {
    use nsh_core::runtime::design::codes;
    let bounds = content.bounds();
    let (width, height) = (bounds.size.width, bounds.size.height);
    let rect = rect.unwrap_or(CGRect::new(CGPoint::ZERO, CGSize::new(width, height)));
    // A hair over, from points that went through `f32`.
    const SLACK: CGFloat = 0.01;
    if rect.origin.x < -SLACK
        || rect.origin.y < -SLACK
        || rect.origin.x + rect.size.width > width + SLACK
        || rect.origin.y + rect.size.height > height + SLACK
        || rect.size.width <= 0.0
        || rect.size.height <= 0.0
    {
        return Err((
            codes::RECT_OUTSIDE,
            format!(
                "the rect {:?} is not within the window's content ({width} x {height} points)",
                (
                    rect.origin.x,
                    rect.origin.y,
                    rect.size.width,
                    rect.size.height
                )
            ),
        ));
    }
    let pw = (rect.size.width * scale).round().max(1.0) as usize;
    let ph = (rect.size.height * scale).round().max(1.0) as usize;
    let layer = content.layer().ok_or((
        codes::NO_WINDOW,
        "the window's content has no layer".to_owned(),
    ))?;
    content.layoutSubtreeIfNeeded();
    let flipped = content.isFlipped();
    let mut pixels = vec![0u8; pw * ph * 4];
    let resolved_surface;
    let capture_surface = match surface {
        Some(s) => Some(s),
        None => {
            resolved_surface = crate::surface::Surface::showing(content);
            resolved_surface.as_ref()
        }
    };
    let capture_window = content.window();
    let _capturing = CapturingGuard::enter(capture_window.as_deref());
    // One transaction: what the picture changes is put back before it
    // commits.
    CATransaction::begin();
    CATransaction::setDisableActions(true);
    if let Some(s) = capture_surface {
        crate::surface::quiet(|| s.revisit());
    }
    crate::synth::order_by_z(&layer);
    crate::shader::display_tree(&layer);
    if let Some(s) = capture_surface {
        let now = objc2_quartz_core::CACurrentMediaTime();
        let mut still = s.anim.borrow().at_loop_starts(now);
        still.write(&s.mounter.borrow());
        crate::surface::quiet(|| s.revisit());
        crate::shader::display_tree(&layer);
    }
    let shadows = Shadows::stand_in(&layer, scale);
    let high_scale = HighScale::stand_in(content, &layer, rect, height, flipped, scale);
    let hidden = content
        .window()
        .map(|w| crate::shader::hide_masked(&w))
        .unwrap_or_default();
    render(&layer, &mut pixels, (pw, ph), scale, flipped, rect, height);
    hidden.iter().for_each(|c| c.setHidden(false));
    high_scale.put_back();
    shadows.put_back();
    // The animations' values now, as the window shows them.
    if let Some(s) = capture_surface {
        s.anim.borrow_mut().write(&s.mounter.borrow());
    }
    CATransaction::commit();
    drop(_capturing);
    Ok(Raw {
        width: pw as u32,
        height: ph as u32,
        pixels,
    })
}

/// Renders `layer` (of a view `flipped` or not, `height` points tall) into
/// `pixels`, `rect` of it at `scale`, top row first, in `format`.
#[allow(clippy::too_many_arguments)]
fn render_with_format(
    layer: &CALayer,
    pixels: &mut [u8],
    (pw, ph): (usize, usize),
    scale: f64,
    flipped: bool,
    rect: CGRect,
    height: CGFloat,
    format: nsh_core::runtime::design::PictureFormat,
) {
    let Some(context) = bitmap_context(pixels, pw, ph, format) else {
        return;
    };
    let c = Some(&*context);
    if flipped {
        CGContext::translate_ctm(c, 0.0, ph as CGFloat);
        CGContext::scale_ctm(c, scale, -scale);
        CGContext::translate_ctm(c, -rect.origin.x, -rect.origin.y);
    } else {
        CGContext::scale_ctm(c, scale, scale);
        CGContext::translate_ctm(
            c,
            -rect.origin.x,
            -(height - rect.origin.y - rect.size.height),
        );
    }
    layer.renderInContext(&context);
}

/// Renders `layer` (of a view `flipped` or not, `height` points tall) into
/// `pixels`, `rect` of it at `scale`, top row first (premultiplied RGBA).
fn render(
    layer: &CALayer,
    pixels: &mut [u8],
    (pw, ph): (usize, usize),
    scale: f64,
    flipped: bool,
    rect: CGRect,
    height: CGFloat,
) {
    render_with_format(
        layer,
        pixels,
        (pw, ph),
        scale,
        flipped,
        rect,
        height,
        nsh_core::runtime::design::PictureFormat::Rgba,
    );
}

/// Draws a batch of tiles of `content` at `scale` in one `CATransaction` with
/// one `Shadows::stand_in` and one `CALayer::renderInContext:` per
/// `<= 4096 x 4096` union chunk, directly into `format` (native premultiplied
/// BGRA when `PictureFormat::Bgra`).
pub(crate) fn draw_batch(
    content: &NSView,
    scale: f64,
    tiles: &[nsh_core::runtime::design::PictureTileTarget],
    format: nsh_core::runtime::design::PictureFormat,
    surface: Option<&Rc<Surface>>,
) -> Result<Vec<(nsh_core::runtime::design::TileChunk, Vec<u8>)>, Failed> {
    use nsh_core::runtime::design::{self as core, codes};
    let bounds = content.bounds();
    let (width, height) = (bounds.size.width, bounds.size.height);
    const SLACK: CGFloat = 0.01;
    for tile in tiles {
        let (x, y, w, h) = (
            f64::from(tile.rect.origin.x.0),
            f64::from(tile.rect.origin.y.0),
            f64::from(tile.rect.size.width.0),
            f64::from(tile.rect.size.height.0),
        );
        if x < -SLACK
            || y < -SLACK
            || x + w > width + SLACK
            || y + h > height + SLACK
            || w <= 0.0
            || h <= 0.0
        {
            return Err((
                codes::RECT_OUTSIDE,
                format!(
                    "the rect {:?} is not within the window's content ({width} x {height} points)",
                    (x, y, w, h)
                ),
            ));
        }
    }
    let chunks = core::plan_chunks(tiles, scale, core::MAX_BATCH_CHUNK_PX);
    if chunks.is_empty() {
        return Ok(Vec::new());
    }
    let layer = content.layer().ok_or((
        codes::NO_WINDOW,
        "the window's content has no layer".to_owned(),
    ))?;
    content.layoutSubtreeIfNeeded();
    let flipped = content.isFlipped();

    let resolved_surface;
    let capture_surface = match surface {
        Some(s) => Some(s),
        None => {
            resolved_surface = crate::surface::Surface::showing(content);
            resolved_surface.as_ref()
        }
    };
    let capture_window = content.window();
    let _capturing = CapturingGuard::enter(capture_window.as_deref());
    // One transaction for all union chunks: animations, shadow stand-ins, and
    // masked shader views are prepared and restored once.
    CATransaction::begin();
    CATransaction::setDisableActions(true);
    if let Some(s) = capture_surface {
        crate::surface::quiet(|| s.revisit());
    }
    crate::synth::order_by_z(&layer);
    crate::shader::display_tree(&layer);
    if let Some(s) = capture_surface {
        let now = objc2_quartz_core::CACurrentMediaTime();
        let mut still = s.anim.borrow().at_loop_starts(now);
        still.write(&s.mounter.borrow());
        crate::surface::quiet(|| s.revisit());
        crate::shader::display_tree(&layer);
    }
    let shadows = Shadows::stand_in(&layer, scale);
    let hidden = content
        .window()
        .map(|w| crate::shader::hide_masked(&w))
        .unwrap_or_default();

    let mut captured = Vec::with_capacity(chunks.len());
    for chunk in chunks {
        let pw = chunk.px_size.0 as usize;
        let ph = chunk.px_size.1 as usize;
        let chunk_rect = CGRect::new(
            CGPoint::new(
                chunk.px_origin.0 as CGFloat / scale,
                chunk.px_origin.1 as CGFloat / scale,
            ),
            CGSize::new(pw as CGFloat / scale, ph as CGFloat / scale),
        );
        let high_scale = HighScale::stand_in(content, &layer, chunk_rect, height, flipped, scale);
        let mut pixels = vec![0u8; pw * ph * 4];
        render_with_format(
            &layer,
            &mut pixels,
            (pw, ph),
            scale,
            flipped,
            chunk_rect,
            height,
            format,
        );
        high_scale.put_back();
        captured.push((chunk, pixels));
    }

    hidden.iter().for_each(|c| c.setHidden(false));
    shadows.put_back();
    if let Some(s) = capture_surface {
        s.anim.borrow_mut().write(&s.mounter.borrow());
    }
    CATransaction::commit();
    drop(_capturing);
    Ok(captured)
}

/// An sRGB bitmap context over `pixels` (`pw * ph * 4` bytes, rows from the
/// top) in `format`, which must outlive it.
fn bitmap_context(
    pixels: &mut [u8],
    pw: usize,
    ph: usize,
    format: nsh_core::runtime::design::PictureFormat,
) -> Option<CFRetained<CGContext>> {
    use objc2_core_graphics::{
        CGBitmapContextCreate, CGColorSpace, CGImageAlphaInfo, CGImageByteOrderInfo,
        kCGColorSpaceSRGB,
    };
    debug_assert_eq!(pixels.len(), pw * ph * 4);
    // SAFETY: a constant of CoreGraphics.
    let space = CGColorSpace::with_name(Some(unsafe { kCGColorSpaceSRGB }))?;
    let bitmap_info = match format {
        nsh_core::runtime::design::PictureFormat::Bgra => {
            CGImageAlphaInfo::PremultipliedFirst.0 | CGImageByteOrderInfo::Order32Little.0
        }
        nsh_core::runtime::design::PictureFormat::Rgba => {
            CGImageAlphaInfo::PremultipliedLast.0 | CGImageByteOrderInfo::Order32Big.0
        }
    };
    // SAFETY: `pixels` holds `pw * ph` 32-bit pixels and outlives the context,
    // which the callers drop first.
    unsafe {
        CGBitmapContextCreate(
            pixels.as_mut_ptr().cast(),
            pw,
            ph,
            8,
            pw * 4,
            Some(&space),
            bitmap_info,
        )
    }
}

/// An sRGB RGBA context over `pixels` (`pw * ph * 4` bytes, rows from the
/// top), which must outlive it.
fn rgba_context(pixels: &mut [u8], pw: usize, ph: usize) -> Option<CFRetained<CGContext>> {
    bitmap_context(
        pixels,
        pw,
        ph,
        nsh_core::runtime::design::PictureFormat::Rgba,
    )
}

/// `image` as sRGB RGBA pixels (colour matched), for comparing with a
/// picture.
pub(crate) fn rgba(image: &CGImage) -> Raw {
    let (pw, ph) = (CGImage::width(Some(image)), CGImage::height(Some(image)));
    let mut pixels = vec![0u8; pw * ph * 4];
    if let Some(context) = rgba_context(&mut pixels, pw, ph) {
        CGContext::draw_image(
            Some(&context),
            CGRect::new(CGPoint::ZERO, CGSize::new(pw as CGFloat, ph as CGFloat)),
            Some(image),
        );
    }
    Raw {
        width: pw as u32,
        height: ph as u32,
        pixels,
    }
}

/// Content/overlay layers temporarily redrawn at `scale` when capturing above
/// the window's backing scale (discarding lower-res prerendered text
/// `IOSurface`s for the duration of `renderInContext:`), then restored inside
/// the same Core Animation transaction.
struct HighScale(Vec<crate::view::SavedContentScale>);

impl HighScale {
    fn stand_in(
        content: &NSView,
        root_layer: &CALayer,
        rect: CGRect,
        height: CGFloat,
        flipped: bool,
        scale: f64,
    ) -> Self {
        let backing = match content.window() {
            Some(w) => match w.screen() {
                Some(s) => s.backingScaleFactor(),
                None => NSScreen::mainScreen(MainThreadMarker::from(&*w))
                    .map(|s| s.backingScaleFactor())
                    .unwrap_or(2.0),
            },
            None => MainThreadMarker::new()
                .and_then(NSScreen::mainScreen)
                .map(|s| s.backingScaleFactor())
                .unwrap_or(2.0),
        }
        .max(1.0);
        if scale <= backing + 1e-3 {
            return Self(Vec::new());
        }
        let root_rect = if flipped {
            rect
        } else {
            CGRect::new(
                CGPoint::new(rect.origin.x, height - rect.origin.y - rect.size.height),
                rect.size,
            )
        };
        let mut saved = Vec::new();
        if let Some(view) = crate::view::NshView::from_ns(content) {
            view.prepare_picture_scale(root_layer, root_rect, scale, &mut saved);
        } else {
            for sub in content.subviews().iter() {
                if let Some(view) = crate::view::NshView::from_ns(&sub) {
                    view.prepare_picture_scale(root_layer, root_rect, scale, &mut saved);
                }
            }
        }
        Self(saved)
    }

    fn put_back(self) {
        for entry in self.0 {
            entry.restore();
        }
    }
}

/// The shadow holders of a layer tree, standing in for the picture: their
/// casters hidden and their masks lifted, an image of their shadows in
/// their place.
pub(crate) struct Shadows(Vec<StandIn>);

struct StandIn {
    holder: Retained<CALayer>,
    mask: Option<Retained<CALayer>>,
    casters: Vec<Retained<CALayer>>,
    image: Retained<CALayer>,
}

impl Shadows {
    pub(crate) fn stand_in(layer: &CALayer, scale: f64) -> Shadows {
        let mut found = Vec::new();
        holders(layer, &mut found);
        Shadows(
            found
                .into_iter()
                .filter_map(|holder| StandIn::new(holder, scale))
                .collect(),
        )
    }

    pub(crate) fn put_back(self) {
        for s in self.0 {
            s.image.removeFromSuperlayer();
            for c in &s.casters {
                c.setHidden(false);
            }
            if let Some(mask) = &s.mask {
                // SAFETY: the holder's own mask, given back.
                unsafe { s.holder.setMask(Some(mask)) };
            }
        }
    }
}

/// The visible shadow holders under `layer`.
fn holders(layer: &CALayer, out: &mut Vec<Retained<CALayer>>) {
    if layer.isHidden() {
        return;
    }
    // SAFETY: a getter; the sublayers are retained while they are read.
    let Some(sublayers) = (unsafe { layer.sublayers() }) else {
        return;
    };
    for sublayer in sublayers.iter() {
        if sublayer.name().is_some_and(|n| n.to_string() == SHADOWS) {
            if !sublayer.isHidden() {
                out.push(sublayer.clone());
            }
        } else {
            holders(&sublayer, out);
        }
    }
}

/// A point of `layer`'s space in its superlayer's.
fn in_parent(layer: &CALayer) -> (CGFloat, CGFloat) {
    let (frame, bounds) = (layer.frame(), layer.bounds());
    (
        frame.origin.x - bounds.origin.x,
        frame.origin.y - bounds.origin.y,
    )
}

impl StandIn {
    fn new(holder: Retained<CALayer>, scale: f64) -> Option<StandIn> {
        // SAFETY: a getter; the sublayers are retained while they are read.
        let sublayers = unsafe { holder.sublayers() }?;
        let casters: Vec<Retained<CALayer>> = sublayers
            .iter()
            .filter(|l| !l.isHidden() && l.shadowOpacity() > 0.0 && l.shadowPath().is_some())
            .collect();
        if casters.is_empty() {
            return None;
        }
        // What the shadows cover, in the holder's space.
        let mut region: Option<CGRect> = None;
        for c in &casters {
            let path = c.shadowPath()?;
            let b = CGPath::bounding_box(Some(&path));
            let (dx, dy) = in_parent(c);
            let offset = c.shadowOffset();
            let reach = c.shadowRadius() * 3.0 + 2.0;
            let r = CGRect::new(
                CGPoint::new(
                    b.origin.x + dx + offset.width - reach,
                    b.origin.y + dy + offset.height - reach,
                ),
                CGSize::new(b.size.width + 2.0 * reach, b.size.height + 2.0 * reach),
            );
            region = Some(region.map_or(r, |u| union(u, r)));
        }
        let region = region?;
        let pw = (region.size.width * scale).ceil().clamp(1.0, 8192.0) as usize;
        let ph = (region.size.height * scale).ceil().clamp(1.0, 8192.0) as usize;
        // The image's top row is at the holder's top as it shows: its
        // smallest y where its contents are flipped (y grows down).
        let down = holder.contentsAreFlipped();
        let mask = holder.mask();
        let image = shadow_image(&casters, mask.as_deref(), region, (pw, ph), down)?;
        let stand_in = CALayer::new();
        stand_in.setFrame(region);
        stand_in.setContentsScale(scale);
        // SAFETY: a CGImage is what a layer's contents take.
        unsafe { stand_in.setContents(Some(as_object(&image))) };
        stand_in.setName(Some(ns_string!("nsh.shadows.picture")));
        for c in &casters {
            c.setHidden(true);
        }
        if mask.is_some() {
            // SAFETY: taken off for the picture, given back by `put_back`.
            unsafe { holder.setMask(None) };
        }
        holder.addSublayer(&stand_in);
        Some(StandIn {
            holder,
            mask,
            casters,
            image: stand_in,
        })
    }
}

fn as_object(image: &CGImage) -> &objc2::runtime::AnyObject {
    // SAFETY: a CGImage is a CoreFoundation object, toll-free an ObjC one.
    unsafe { &*(image as *const CGImage).cast::<objc2::runtime::AnyObject>() }
}

fn union(a: CGRect, b: CGRect) -> CGRect {
    let x0 = a.origin.x.min(b.origin.x);
    let y0 = a.origin.y.min(b.origin.y);
    let x1 = (a.origin.x + a.size.width).max(b.origin.x + b.size.width);
    let y1 = (a.origin.y + a.size.height).max(b.origin.y + b.size.height);
    CGRect::new(CGPoint::new(x0, y0), CGSize::new(x1 - x0, y1 - y0))
}

/// The shadows of `casters` (sublayers of `holder`) over `region` of the
/// holder's space, `pw` x `ph` pixels, top row at the region's smallest y
/// when `down`: each caster's `shadowPath` shadowed by its offset, radius,
/// colour and opacity, without the shape itself, and nothing where `mask`
/// (the holder's) hides (even-odd).
fn shadow_image(
    casters: &[Retained<CALayer>],
    mask: Option<&CALayer>,
    region: CGRect,
    (pw, ph): (usize, usize),
    down: bool,
) -> Option<CFRetained<CGImage>> {
    use objc2_core_graphics::{
        CGBitmapContextCreate, CGColorSpace, CGImageAlphaInfo, CGImageByteOrderInfo,
        kCGColorSpaceSRGB,
    };
    let scale = pw as CGFloat / region.size.width;
    // SAFETY: a constant of CoreGraphics.
    let space = CGColorSpace::with_name(Some(unsafe { kCGColorSpaceSRGB }))?;
    // SAFETY: CoreGraphics allocates the pixels (null data) and keeps them
    // for the image made from them.
    let context = unsafe {
        CGBitmapContextCreate(
            std::ptr::null_mut(),
            pw,
            ph,
            8,
            pw * 4,
            Some(&space),
            CGImageAlphaInfo::PremultipliedLast.0 | CGImageByteOrderInfo::Order32Big.0,
        )
    }?;
    let c = Some(&*context);
    // Holder points to pixels: y down (as the image is read) or up.
    let y_sign: CGFloat = if down {
        CGContext::translate_ctm(c, 0.0, ph as CGFloat);
        CGContext::scale_ctm(c, scale, -scale);
        -1.0
    } else {
        CGContext::scale_ctm(c, scale, scale);
        1.0
    };
    CGContext::translate_ctm(c, -region.origin.x, -region.origin.y);
    if let Some(mask) = mask.and_then(|m| {
        let path = m.downcast_ref::<CAShapeLayer>()?.path()?;
        Some((m, path))
    }) {
        let (m, path) = mask;
        let (dx, dy) = in_parent(m);
        CGContext::translate_ctm(c, dx, dy);
        CGContext::add_path(c, Some(&path));
        CGContext::translate_ctm(c, -dx, -dy);
        CGContext::eo_clip(c);
    }
    // The shape is drawn this far to the left, out of the image; its shadow
    // is moved back by as much.
    let far = region.size.width + 1000.0;
    for caster in casters {
        let Some(path) = caster.shadowPath() else {
            continue;
        };
        let opacity = caster.shadowOpacity() as CGFloat;
        let Some(color) = caster
            .shadowColor()
            .and_then(|c| CGColor::new_copy_with_alpha(Some(&c), opacity))
        else {
            continue;
        };
        let offset = caster.shadowOffset();
        let (dx, dy) = in_parent(caster);
        CGContext::save_g_state(c);
        // Shadow offsets and blur are in pixels, not the drawing's points.
        CGContext::set_shadow_with_color(
            c,
            CGSize::new((offset.width + far) * scale, offset.height * scale * y_sign),
            caster.shadowRadius() * BLUR_PER_RADIUS * scale,
            Some(&color),
        );
        CGContext::translate_ctm(c, dx - far, dy);
        CGContext::add_path(c, Some(&path));
        CGContext::fill_path(c);
        CGContext::restore_g_state(c);
    }
    objc2_core_graphics::CGBitmapContextCreateImage(Some(&context))
}

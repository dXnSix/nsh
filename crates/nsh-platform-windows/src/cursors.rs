//! DPI-aware synthesized native cursors for shapes Win32 has no built-in
//! `IDC_*` resource for: open hand (`Grab`), closed fist (`Grabbing`,
//! replacing `IDC_SIZEALL` four-way arrows), and the overlapping dual-arrow
//! duplicate pointer (`Copy`).
//!
//! Pixel rasterization lives outside `#[cfg(windows)]` so unit tests verify
//! every cursor's dimensions, hotspots, alpha masks, and distinct silhouettes
//! on macOS, Linux, and Windows alike.

/// A synthesized cursor shape created via Win32 `CreateIconIndirect`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CustomCursor {
    /// Open palm hand (`cursor: grab`).
    Grab,
    /// Closed grabbing fist (`cursor: grabbing`).
    Grabbing,
    /// Overlapping black-over-white dual-arrow duplicate pointer (`cursor: copy`).
    Copy,
}

/// Top-down 32-bpp straight-alpha BGRA bitmap + hotspot for a cursor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CursorBitmap {
    /// Width of the bitmap in device pixels.
    pub width: u32,
    /// Height of the bitmap in device pixels.
    pub height: u32,
    /// Horizontal hotspot coordinate in device pixels.
    pub hotspot_x: u32,
    /// Vertical hotspot coordinate in device pixels.
    pub hotspot_y: u32,
    /// `width * height * 4` bytes in BGRA8 straight-alpha order (top-down).
    pub bgra: Vec<u8>,
}

/// Logical cursor size in physical pixels for display `dpi` (`96` = 100%).
pub fn cursor_size_for_dpi(dpi: u32) -> u32 {
    let dpi = dpi.max(96);
    ((32 * dpi + 48) / 96).clamp(32, 128)
}

/// Renders a crisp 4×4 supersampled BGRA8 cursor bitmap for `kind` at `size × size` pixels.
pub fn rasterize(kind: CustomCursor, size: u32) -> CursorBitmap {
    let side = size.clamp(16, 128);
    let scale = side as f32 / 32.0;
    let (hx, hy) = match kind {
        CustomCursor::Grab => (15.5, 15.5),
        CustomCursor::Grabbing => (15.5, 16.0),
        CustomCursor::Copy => (3.0, 2.0),
    };
    let hotspot_x = (hx * scale).round().clamp(0.0, (side - 1) as f32) as u32;
    let hotspot_y = (hy * scale).round().clamp(0.0, (side - 1) as f32) as u32;

    let mut bgra = vec![0u8; (side * side * 4) as usize];
    const SAMPLES: usize = 4;
    const INV_SAMPLES_SQ: f32 = 1.0 / ((SAMPLES * SAMPLES) as f32);

    for py in 0..side {
        for px in 0..side {
            let mut acc_r = 0.0f32;
            let mut acc_g = 0.0f32;
            let mut acc_b = 0.0f32;
            let mut acc_a = 0.0f32;

            for sy in 0..SAMPLES {
                let y = ((py as f32 + (sy as f32 + 0.5) / SAMPLES as f32) / side as f32) * 32.0;
                for sx in 0..SAMPLES {
                    let x = ((px as f32 + (sx as f32 + 0.5) / SAMPLES as f32) / side as f32) * 32.0;
                    let (r, g, b, a) = sample_cursor(kind, x, y);
                    // Accumulate premultiplied for clean anti-aliased edges.
                    acc_r += r * a;
                    acc_g += g * a;
                    acc_b += b * a;
                    acc_a += a;
                }
            }

            let a = (acc_a * INV_SAMPLES_SQ).clamp(0.0, 1.0);
            let idx = ((py * side + px) * 4) as usize;
            if a > 1e-4 {
                let inv_a = 1.0 / (a * (SAMPLES * SAMPLES) as f32);
                let r = (acc_r * inv_a).clamp(0.0, 1.0);
                let g = (acc_g * inv_a).clamp(0.0, 1.0);
                let b = (acc_b * inv_a).clamp(0.0, 1.0);
                bgra[idx] = (b * 255.0).round() as u8;
                bgra[idx + 1] = (g * 255.0).round() as u8;
                bgra[idx + 2] = (r * 255.0).round() as u8;
                bgra[idx + 3] = (a * 255.0).round() as u8;
            }
        }
    }

    CursorBitmap {
        width: side,
        height: side,
        hotspot_x,
        hotspot_y,
        bgra,
    }
}

/// Converts a top-down 32-bpp BGRA bitmap into a 1-bpp monochrome Win32 AND mask
/// (bit = 1 where alpha == 0, row stride padded to 16-bit WORD boundaries as required
/// by `CreateBitmap`).
pub fn build_and_mask(width: u32, height: u32, bgra: &[u8]) -> Vec<u8> {
    let row_bytes = ((width as usize).div_ceil(16) * 2).max(2);
    let mut mask = vec![0u8; row_bytes * height as usize];
    for y in 0..height as usize {
        for x in 0..width as usize {
            let alpha = bgra[(y * width as usize + x) * 4 + 3];
            if alpha == 0 {
                mask[y * row_bytes + (x / 8)] |= 0x80 >> (x % 8);
            }
        }
    }
    mask
}

/// Samples a cursor in 32×32 design coordinates, returning straight-alpha `(r, g, b, a)`.
fn sample_cursor(kind: CustomCursor, x: f32, y: f32) -> (f32, f32, f32, f32) {
    match kind {
        CustomCursor::Copy => sample_copy(x, y),
        CustomCursor::Grab => sample_grab(x, y),
        CustomCursor::Grabbing => sample_grabbing(x, y),
    }
}

/// Overlapping dual-arrow duplicate cursor (front black arrow with white border
/// over a rear white arrow with black border, offset down-right).
fn sample_copy(x: f32, y: f32) -> (f32, f32, f32, f32) {
    const PRIMARY: [(f32, f32); 4] = [(3.0, 2.0), (3.0, 17.5), (6.8, 13.8), (13.8, 13.8)];
    const SECONDARY: [(f32, f32); 4] = [(9.5, 7.5), (9.5, 23.0), (13.3, 19.3), (20.3, 19.3)];
    const BORDER: f32 = 1.35;

    let d_primary = sdf_polygon(&PRIMARY, x, y);
    if d_primary <= 0.0 {
        return (0.07, 0.07, 0.07, 1.0);
    }
    if d_primary <= BORDER {
        return (1.0, 1.0, 1.0, 1.0);
    }
    let d_secondary = sdf_polygon(&SECONDARY, x, y);
    if d_secondary <= 0.0 {
        return (1.0, 1.0, 1.0, 1.0);
    }
    if d_secondary <= BORDER {
        return (0.07, 0.07, 0.07, 1.0);
    }
    (0.0, 0.0, 0.0, 0.0)
}

/// Open palm hand (`grab`): white fill, crisp dark outline, extended fingers.
fn sample_grab(x: f32, y: f32) -> (f32, f32, f32, f32) {
    // 4 extended upright fingers + angled left thumb + rounded palm.
    let index = sdf_capsule(x, y, 11.4, 7.5, 11.6, 15.5, 1.75);
    let middle = sdf_capsule(x, y, 15.0, 5.8, 15.0, 15.5, 1.75);
    let ring = sdf_capsule(x, y, 18.6, 6.8, 18.5, 15.5, 1.75);
    let pinky = sdf_capsule(x, y, 22.0, 9.6, 21.6, 16.5, 1.6);
    let thumb = sdf_capsule(x, y, 6.8, 14.5, 11.0, 20.5, 1.85);
    let palm = sdf_rounded_box(x - 16.2, y - 20.0, 5.7, 5.2, 3.8);

    let d = index.min(middle).min(ring).min(pinky).min(thumb).min(palm);
    const BORDER: f32 = 1.35;
    if d <= 0.0 {
        // Subtle finger-gap separator lines on upper half of the hand.
        let sep1 = sdf_capsule(x, y, 13.2, 9.5, 13.3, 15.0, 0.42);
        let sep2 = sdf_capsule(x, y, 16.8, 9.0, 16.8, 15.0, 0.42);
        let sep3 = sdf_capsule(x, y, 20.3, 10.8, 20.1, 15.5, 0.42);
        if sep1.min(sep2).min(sep3) <= 0.0 {
            return (0.12, 0.12, 0.12, 1.0);
        }
        return (1.0, 1.0, 1.0, 1.0);
    }
    if d <= BORDER {
        return (0.07, 0.07, 0.07, 1.0);
    }
    (0.0, 0.0, 0.0, 0.0)
}

/// Closed grabbing fist (`grabbing`): compact curled fingers + tucked thumb.
fn sample_grabbing(x: f32, y: f32) -> (f32, f32, f32, f32) {
    // Curled knuckles sitting low and tight across the palm.
    let k1 = sdf_capsule(x, y, 11.4, 12.2, 11.6, 16.2, 1.85);
    let k2 = sdf_capsule(x, y, 14.9, 11.5, 14.9, 16.2, 1.85);
    let k3 = sdf_capsule(x, y, 18.4, 12.0, 18.4, 16.4, 1.85);
    let k4 = sdf_capsule(x, y, 21.7, 13.4, 21.5, 17.0, 1.7);
    let thumb = sdf_capsule(x, y, 8.2, 15.2, 10.8, 19.6, 1.85);
    let palm = sdf_rounded_box(x - 16.0, y - 19.0, 5.9, 4.4, 3.6);

    let d = k1.min(k2).min(k3).min(k4).min(thumb).min(palm);
    const BORDER: f32 = 1.35;
    if d <= 0.0 {
        let sep1 = sdf_capsule(x, y, 13.15, 12.6, 13.15, 16.4, 0.45);
        let sep2 = sdf_capsule(x, y, 16.65, 12.2, 16.65, 16.4, 0.45);
        let sep3 = sdf_capsule(x, y, 20.05, 13.0, 20.0, 16.8, 0.45);
        if sep1.min(sep2).min(sep3) <= 0.0 {
            return (0.12, 0.12, 0.12, 1.0);
        }
        return (1.0, 1.0, 1.0, 1.0);
    }
    if d <= BORDER {
        return (0.07, 0.07, 0.07, 1.0);
    }
    (0.0, 0.0, 0.0, 0.0)
}

fn sdf_capsule(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32, r: f32) -> f32 {
    let pax = px - ax;
    let pay = py - ay;
    let bax = bx - ax;
    let bay = by - ay;
    let denom = bax * bax + bay * bay;
    let h = if denom > 0.0 {
        ((pax * bax + pay * bay) / denom).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let dx = pax - bax * h;
    let dy = pay - bay * h;
    (dx * dx + dy * dy).sqrt() - r
}

fn sdf_rounded_box(px: f32, py: f32, bx: f32, by: f32, r: f32) -> f32 {
    let qx = px.abs() - bx + r;
    let qy = py.abs() - by + r;
    let outside = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt();
    let inside = qx.max(qy).min(0.0);
    outside + inside - r
}

fn sdf_polygon(verts: &[(f32, f32)], px: f32, py: f32) -> f32 {
    let n = verts.len();
    let mut min_dist_sq = f32::INFINITY;
    let mut inside = false;
    let mut j = n - 1;
    for i in 0..n {
        let (xi, yi) = verts[i];
        let (xj, yj) = verts[j];
        let ex = xj - xi;
        let ey = yj - yi;
        let wx = px - xi;
        let wy = py - yi;
        let denom = ex * ex + ey * ey;
        let t = if denom > 0.0 {
            ((wx * ex + wy * ey) / denom).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let dx = wx - ex * t;
        let dy = wy - ey * t;
        min_dist_sq = min_dist_sq.min(dx * dx + dy * dy);
        let intersects = ((yi > py) != (yj > py)) && (px < (xj - xi) * (py - yi) / (yj - yi) + xi);
        if intersects {
            inside = !inside;
        }
        j = i;
    }
    let d = min_dist_sq.sqrt();
    if inside { -d } else { d }
}

#[cfg(windows)]
mod win32 {
    use std::{cell::RefCell, mem::size_of};

    use rustc_hash::FxHashMap;
    use windows::Win32::{
        Graphics::Gdi::{
            BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateBitmap, CreateDIBSection, DIB_RGB_COLORS,
            DeleteObject, HGDIOBJ,
        },
        UI::{
            HiDpi::GetSystemMetricsForDpi,
            WindowsAndMessaging::{CreateIconIndirect, HCURSOR, ICONINFO, SM_CXCURSOR},
        },
    };

    use super::{CustomCursor, build_and_mask, cursor_size_for_dpi, rasterize};

    thread_local! {
        /// Cached custom `HCURSOR` handles keyed by `(cursor, pixel_size)`,
        /// kept alive for the UI thread's lifetime.
        static CACHE: RefCell<FxHashMap<(CustomCursor, u32), isize>> =
            RefCell::new(FxHashMap::default());
    }

    /// Returns a cached DPI-aware `HCURSOR` for `kind` at `dpi`.
    pub(crate) fn custom_cursor(kind: CustomCursor, dpi: u32) -> Option<HCURSOR> {
        let dpi = dpi.max(96);
        // SAFETY: plain query for the system cursor width at `dpi`.
        let metric = unsafe { GetSystemMetricsForDpi(SM_CXCURSOR, dpi) };
        let size = if metric > 0 {
            (metric as u32).clamp(16, 128)
        } else {
            cursor_size_for_dpi(dpi)
        };
        if let Some(raw) = CACHE.with(|c| c.borrow().get(&(kind, size)).copied()) {
            return Some(HCURSOR(raw as *mut _));
        }
        let cursor = create_cursor(kind, size)?;
        CACHE.with(|c| c.borrow_mut().insert((kind, size), cursor.0 as isize));
        Some(cursor)
    }

    fn create_cursor(kind: CustomCursor, size: u32) -> Option<HCURSOR> {
        let bmp = rasterize(kind, size);
        let mask_bits = build_and_mask(bmp.width, bmp.height, &bmp.bgra);
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: bmp.width as i32,
                // Top-down DIB matching `bmp.bgra`.
                biHeight: -(bmp.height as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits = std::ptr::null_mut();
        // SAFETY: `info` describes a top-down 32-bpp DIB matching `bmp.bgra`;
        // `mask_bits` is a WORD-aligned 1-bpp AND mask; both temporary HBITMAPs
        // are deleted immediately after `CreateIconIndirect` copies them.
        unsafe {
            let color = CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut bits, None, 0).ok()?;
            if bits.is_null() {
                let _ = DeleteObject(HGDIOBJ(color.0));
                return None;
            }
            std::slice::from_raw_parts_mut(bits.cast::<u8>(), bmp.bgra.len())
                .copy_from_slice(&bmp.bgra);
            let mask = CreateBitmap(
                bmp.width as i32,
                bmp.height as i32,
                1,
                1,
                Some(mask_bits.as_ptr().cast()),
            );
            let icon = CreateIconIndirect(&ICONINFO {
                fIcon: false.into(),
                xHotspot: bmp.hotspot_x,
                yHotspot: bmp.hotspot_y,
                hbmMask: mask,
                hbmColor: color,
            });
            let _ = DeleteObject(HGDIOBJ(mask.0));
            let _ = DeleteObject(HGDIOBJ(color.0));
            icon.ok().map(|h| HCURSOR(h.0))
        }
    }
}

#[cfg(windows)]
pub(crate) use win32::custom_cursor;

#[cfg(test)]
mod tests {
    use super::*;

    fn opaque_count(bmp: &CursorBitmap) -> usize {
        bmp.bgra
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|px| px[3] > 200)
            .count()
    }

    fn dark_and_light_counts(bmp: &CursorBitmap) -> (usize, usize) {
        let mut dark = 0;
        let mut light = 0;
        for px in bmp.bgra.as_chunks::<4>().0 {
            if px[3] > 200 {
                let luma = (u16::from(px[0]) + u16::from(px[1]) + u16::from(px[2])) / 3;
                if luma < 60 {
                    dark += 1;
                } else if luma > 200 {
                    light += 1;
                }
            }
        }
        (dark, light)
    }

    #[test]
    fn custom_cursors_rasterize_cleanly_across_dpis() {
        assert_eq!(cursor_size_for_dpi(96), 32);
        assert_eq!(cursor_size_for_dpi(144), 48);
        assert_eq!(cursor_size_for_dpi(192), 64);

        for kind in [
            CustomCursor::Grab,
            CustomCursor::Grabbing,
            CustomCursor::Copy,
        ] {
            for dpi in [96, 144, 192] {
                let size = cursor_size_for_dpi(dpi);
                let bmp = rasterize(kind, size);
                assert_eq!(bmp.width, size);
                assert_eq!(bmp.height, size);
                assert_eq!(bmp.bgra.len(), (size * size * 4) as usize);
                assert!(bmp.hotspot_x < size && bmp.hotspot_y < size);
                let (dark, light) = dark_and_light_counts(&bmp);
                assert!(
                    dark > 20 && light > 20,
                    "{kind:?} at {dpi}dpi must have contrasting dark ({dark}) and light ({light}) pixels"
                );
                let mask = build_and_mask(bmp.width, bmp.height, &bmp.bgra);
                let expected_row_bytes = ((size as usize).div_ceil(16) * 2).max(2);
                assert_eq!(mask.len(), expected_row_bytes * size as usize);
            }
        }
    }

    #[test]
    fn grab_grabbing_and_copy_have_distinct_silhouettes_and_hotspots() {
        let grab = rasterize(CustomCursor::Grab, 32);
        let grabbing = rasterize(CustomCursor::Grabbing, 32);
        let copy = rasterize(CustomCursor::Copy, 32);

        // Open hand is taller than closed fist; copy cursor is distinct from both.
        assert_ne!(grab.bgra, grabbing.bgra);
        assert_ne!(grab.bgra, copy.bgra);
        assert_ne!(grabbing.bgra, copy.bgra);
        assert!(
            opaque_count(&grab) > opaque_count(&grabbing),
            "open hand ({}) should cover more pixels than closed fist ({})",
            opaque_count(&grab),
            opaque_count(&grabbing)
        );
        // Copy hotspot is near the top-left primary arrow tip, not center palm.
        assert!(copy.hotspot_x <= 4 && copy.hotspot_y <= 4);
        assert!(grab.hotspot_x >= 12 && grab.hotspot_y >= 12);
        assert!(grabbing.hotspot_x >= 12 && grabbing.hotspot_y >= 12);
    }
}

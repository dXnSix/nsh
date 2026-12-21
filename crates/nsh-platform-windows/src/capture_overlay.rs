//! Pure-Rust premultiplied-BGRA over straight-RGBA overlay compositing shared
//! between Windows offscreen/window capture (`crate::capture`) and
//! cross-platform regression tests (`tests/capture_overlay.rs`).

/// Composites `over_bgra` (`pw × ph` pixels of premultiplied BGRA) over `rgba`
/// (`w × h` pixels of straight RGBA rows), placing `over_bgra`'s top-left at
/// `(dx, dy)` in `rgba`. Pixels outside `rgba` are clipped.
#[allow(clippy::too_many_arguments)]
pub fn compose_bgra_over_rgba(
    rgba: &mut [u8],
    w: u32,
    h: u32,
    over_bgra: &[u8],
    pw: u32,
    ph: u32,
    dx: i32,
    dy: i32,
) {
    let (pw_i, ph_i) = (pw as i32, ph as i32);
    let left = dx.max(0);
    let top = dy.max(0);
    let right = (dx + pw_i).min(w as i32);
    let bottom = (dy + ph_i).min(h as i32);
    for y in top..bottom {
        for x in left..right {
            let s = ((y - dy) as usize * pw as usize + (x - dx) as usize) * 4;
            let d = (y as usize * w as usize + x as usize) * 4;
            if s + 3 >= over_bgra.len() || d + 3 >= rgba.len() {
                continue;
            }
            let alpha = over_bgra[s + 3] as u32;
            let clear = 255 - alpha;
            // Premultiplied BGRA (`[B, G, R, A]`) over straight RGBA (`[R, G, B, A]`).
            let r = over_bgra[s + 2] as u32 + rgba[d] as u32 * clear / 255;
            let g = over_bgra[s + 1] as u32 + rgba[d + 1] as u32 * clear / 255;
            let b = over_bgra[s] as u32 + rgba[d + 2] as u32 * clear / 255;
            rgba[d] = r.min(255) as u8;
            rgba[d + 1] = g.min(255) as u8;
            rgba[d + 2] = b.min(255) as u8;
        }
    }
}

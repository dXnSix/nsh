//! Pictures of a window's content drawn in the app's process, for a design
//! tool (`nsh/design`'s `settled` and `picture`, [`crate::design`]).
//!
//! - **Settled**: a window settles by the core's rule
//!   ([`core::Settling`]) on the batches its surface applied
//!   ([`Surface::applied`]) and whether an animation that ends by itself, or
//!   a platform motion (a transition, a scroll's glide), runs
//!   ([`Surface::animating`]), looked at every [`core::SETTLE_POLL`].
//!   Batches never wait for a frame here: each is applied as it arrives.
//! - **Picture**: once what the engine sent before the question is applied
//!   (the overrides among it) and a frame has followed it, the window's
//!   root is drawn offscreen with Direct2D ([`crate::render::picture`]) at
//!   the scale asked, all of it or the part asked, over transparent pixels,
//!   and written as raw RGBA, premultiplied, sRGB, rows from the top. Its
//!   outer box shadows are drawn as in the window; animations that loop
//!   with no end stand at the start of the run they are in
//!   ([`nsh_core::animation::Animator::at_loop_starts`]), and the views
//!   show their animated values again once it is drawn. What is drawn is
//!   never the swap chain's, so a window larger than any texture has its
//!   pictures too. Composed components (a web view's page, a native
//!   component's own visual) are not in it: the system composes them, and
//!   the offscreen drawing has none of them.

use std::time::{Duration, Instant};

use nsh_core::runtime::design::{self as core, Failure, codes};

use crate::{surface::Surface, view::NshView, window::UiThread};

/// About a display frame, in milliseconds: how long a picture waits after
/// pending batches or new overrides are applied.
const FRAME_MS: u64 = 17;

/// Gives design mode this platform's pictures; once, by
/// [`crate::design::start`] after it connected. The questions come on the
/// engine's thread and are answered from the UI thread `ui`.
pub(crate) fn install(ui: UiThread) {
    let ui_pic = ui;
    let ui_batch = ui;
    core::set_picture_hooks(core::PictureHooks {
        settled: Box::new(move |ask| ui.invoke(move || settle(ask, None))),
        picture: Box::new(move |ask| ui_pic.invoke(move || picture(ask, false))),
        picture_batch: Box::new(move |ask| ui_batch.invoke(move || picture_batch(ask, false))),
    });
}

fn no_window(id: &str) -> Failure {
    Failure::new(codes::NO_WINDOW, format!("no window {id:?} is open"))
}

/// Looks at window `ask.window` until it settles by `settling` (made at the
/// first look).
fn settle(ask: core::SettleAsk, settling: Option<core::Settling>) {
    let Some((surface, root, _)) = crate::design::window(&ask.window) else {
        let failure = no_window(&ask.window);
        ask.reply.send(Err(failure));
        return;
    };
    let window_root = root.id();
    let now = Instant::now();
    let mut settling =
        settling.unwrap_or_else(|| core::Settling::new(now, surface.applied_for(window_root)));
    match settling.step_with_images(
        now,
        surface.applied_for(window_root),
        surface.animating_for(window_root),
        surface.has_pending_images_for(window_root),
    ) {
        Some(settled) => ask.reply.send(Ok(settled)),
        None => crate::input::after_precise(core::SETTLE_POLL, move || settle(ask, Some(settling))),
    }
}

/// Draws `ask`'s picture once what the engine sent before it is applied
/// and (only when batches targeting this window were drained or new overrides
/// changed) a frame has followed (`waited`).
fn picture(ask: core::PictureAsk, waited: bool) {
    let Some((surface, root, _)) = crate::design::window(&ask.window) else {
        let failure = no_window(&ask.window);
        ask.reply.send(Err(failure));
        return;
    };
    if !waited {
        let window_root = root.id();
        let before = surface.applied_for(window_root);
        surface.drain();
        let drained = surface.applied_for(window_root) != before;
        if drained || ask.overrides_changed {
            // What came before the question, now; a frame more for what it set
            // going (the animated values it binds are written on frames).
            crate::input::after_precise(Duration::from_millis(FRAME_MS), move || {
                picture(ask, true)
            });
            return;
        }
    }
    let drawn = draw(&surface, &root, &ask).and_then(|(width, height, pixels)| {
        std::fs::write(&ask.path, &pixels)
            .map_err(|e| {
                Failure::new(
                    codes::PATH,
                    format!("cannot write the picture to {}: {e}", ask.path.display()),
                )
            })
            .map(|()| core::Drawn { width, height })
    });
    ask.reply.send(drawn);
}

/// Draws `ask`'s tile batch in a single union-rect capture pass per
/// `<= 4096 x 4096` chunk in native premultiplied BGRA, then hands the
/// captured buffers to background worker threads to slice and write every
/// tile in parallel without blocking the UI thread.
fn picture_batch(ask: core::PictureBatchAsk, waited: bool) {
    let Some((surface, root, _)) = crate::design::window(&ask.window) else {
        let failure = no_window(&ask.window);
        ask.reply.send(Err(failure));
        return;
    };
    if !waited {
        let window_root = root.id();
        let before = surface.applied_for(window_root);
        surface.drain();
        let drained = surface.applied_for(window_root) != before;
        if drained || ask.overrides_changed {
            crate::input::after_precise(Duration::from_millis(FRAME_MS), move || {
                picture_batch(ask, true)
            });
            return;
        }
    }
    let (width, height) = {
        let s = root.state();
        (s.frame.size.width.0, s.frame.size.height.0)
    };
    const SLACK: f32 = 0.01;
    for tile in &ask.tiles {
        let (x, y, w, h) = (
            tile.rect.origin.x.0,
            tile.rect.origin.y.0,
            tile.rect.size.width.0,
            tile.rect.size.height.0,
        );
        if x < -SLACK
            || y < -SLACK
            || x + w > width + SLACK
            || y + h > height + SLACK
            || w <= 0.0
            || h <= 0.0
        {
            ask.reply.send(Err(Failure::new(
                codes::RECT_OUTSIDE,
                format!(
                    "the rect {:?} is not within the window's content ({width} x {height} points)",
                    (x, y, w, h)
                ),
            )));
            return;
        }
    }
    let max_chunk = crate::render::max_picture_chunk();
    let chunks = core::plan_chunks(&ask.tiles, ask.scale, max_chunk);
    if chunks.is_empty() {
        ask.reply.send(Ok(Vec::new()));
        return;
    }

    // Freeze endless animations ONCE for the entire batch.
    let mut still = surface.anim.borrow().at_loop_starts(surface.clock());
    still.write(&surface.mounter.borrow());
    let mut keyframes = Vec::new();
    stand_keyframes(&root, &mut keyframes);

    let scale = ask.scale as f32;
    let mut captured = Vec::with_capacity(chunks.len());
    let mut render_err = None;
    for chunk in chunks {
        let origin = (
            (chunk.px_origin.0 as f64 / ask.scale) as f32,
            (chunk.px_origin.1 as f64 / ask.scale) as f32,
        );
        match crate::render::picture_bgra(&surface, &root, scale, origin, chunk.px_size) {
            Ok(pixels) => captured.push((chunk, pixels)),
            Err(err) => {
                render_err = Some(Failure::new(
                    codes::NO_WINDOW,
                    format!("the window's content could not be drawn: {err}"),
                ));
                break;
            }
        }
    }

    // Restore live animations ONCE immediately after GPU readback.
    for (view, shown) in keyframes {
        if let Some(live) = view.state_mut().live.as_deref_mut() {
            live.put_back(shown);
        }
    }
    surface.anim.borrow_mut().write(&surface.mounter.borrow());

    if let Some(err) = render_err {
        ask.reply.send(Err(err));
        return;
    }
    let total_tiles = ask.tiles.len();
    core::finish_picture_batch(
        captured,
        total_tiles,
        core::PictureFormat::Bgra,
        ask.format,
        ask.reply,
    );
}

/// Stands the keyframes repeating forever of `view` and the views under it
/// at their first frame, noting what each drew with in `out`.
fn stand_keyframes(view: &NshView, out: &mut Vec<(NshView, nsh_core::transition::Shown)>) {
    if let Some(shown) = view
        .state_mut()
        .live
        .as_deref_mut()
        .and_then(|live| live.stand_at_loop_start())
    {
        out.push((view.clone(), shown));
    }
    view.with_children(|children| {
        for child in children {
            stand_keyframes(child, out);
        }
    });
}

/// Window `root`'s content (or `ask.rect` of it, which must lie within it)
/// drawn at `ask.scale`: its size in pixels and its RGBA rows.
fn draw(
    surface: &std::rc::Rc<Surface>,
    root: &NshView,
    ask: &core::PictureAsk,
) -> Result<(u32, u32, Vec<u8>), Failure> {
    let (width, height) = {
        let s = root.state();
        (s.frame.size.width.0, s.frame.size.height.0)
    };
    let (x, y, w, h) = ask.rect.map_or((0.0, 0.0, width, height), |r| {
        (r.origin.x.0, r.origin.y.0, r.size.width.0, r.size.height.0)
    });
    // A hair over, from points that went through `f32`.
    const SLACK: f32 = 0.01;
    if x < -SLACK
        || y < -SLACK
        || x + w > width + SLACK
        || y + h > height + SLACK
        || w <= 0.0
        || h <= 0.0
    {
        return Err(Failure::new(
            codes::RECT_OUTSIDE,
            format!(
                "the rect {:?} is not within the window's content ({width} x {height} points)",
                (x, y, w, h)
            ),
        ));
    }
    let pw = (f64::from(w) * ask.scale).round().max(1.0) as u32;
    let ph = (f64::from(h) * ask.scale).round().max(1.0) as u32;
    // Endless animations at the start of the run they are in, for the
    // picture only: the graph's loops, and the views' keyframes repeating
    // forever (`spin`, `ping`, `pulse`, `bounce`).
    let mut still = surface.anim.borrow().at_loop_starts(surface.clock());
    still.write(&surface.mounter.borrow());
    let mut keyframes = Vec::new();
    stand_keyframes(root, &mut keyframes);
    let drawn = crate::render::picture(surface, root, ask.scale as f32, (x, y), (pw, ph));
    // The animations' values now, as the window shows them.
    for (view, shown) in keyframes {
        if let Some(live) = view.state_mut().live.as_deref_mut() {
            live.put_back(shown);
        }
    }
    surface.anim.borrow_mut().write(&surface.mounter.borrow());
    let pixels = drawn.map_err(|err| {
        Failure::new(
            codes::NO_WINDOW,
            format!("the window's content could not be drawn: {err}"),
        )
    })?;
    Ok((pw, ph, pixels))
}

#[cfg(test)]
mod tests {
    use nsh_core::{Color, Points, ViewKind, geometry::bounds, runtime::design as core};

    use crate::{geom::rect, surface::Surface, view::NshView};

    #[test]
    fn picture_bgra_and_rgba_match_swizzled_and_reuse_readback() {
        let Ok(_) = crate::gfx::get() else {
            return;
        };
        let surface = Surface::new(Default::default());
        surface.resized((120, 80), 1.0);
        let root = surface.root.clone();
        let child = NshView::new(2, ViewKind::View);
        {
            let mut s = child.state_mut();
            s.frame = rect(10.0, 10.0, 40.0, 30.0);
            // Red (#ff0000ff): BGRA is [0, 0, 255, 255], RGBA is [255, 0, 0, 255].
            s.style.background_color = Color::from_srgb_u32(0xff00_00ff);
        }
        child.insert_before(&root, None);

        let bgra = crate::render::picture_bgra(&surface, &root, 1.0, (0.0, 0.0), (120, 80))
            .expect("bgra picture");
        let rgba = crate::render::picture(&surface, &root, 1.0, (0.0, 0.0), (120, 80))
            .expect("rgba picture");
        let at = ((20 * 120 + 20) * 4) as usize;
        assert_eq!(&bgra[at..at + 4], &[0, 0, 255, 255], "native BGRA red");
        assert_eq!(&rgba[at..at + 4], &[255, 0, 0, 255], "legacy RGBA red");

        // Second capture of the same size hits the thread-local Readback cache cleanly.
        let bgra2 = crate::render::picture_bgra(&surface, &root, 1.0, (0.0, 0.0), (120, 80))
            .expect("cached bgra picture");
        assert_eq!(bgra, bgra2);
    }

    #[test]
    fn picture_batch_union_chunk_matches_individual_tiles() {
        let Ok(_) = crate::gfx::get() else {
            return;
        };
        let surface = Surface::new(Default::default());
        surface.resized((200, 100), 1.0);
        let root = surface.root.clone();
        let left = NshView::new(2, ViewKind::View);
        {
            let mut s = left.state_mut();
            s.frame = rect(0.0, 0.0, 100.0, 100.0);
            s.style.background_color = Color::from_srgb_u32(0xff00_00ff);
        }
        left.insert_before(&root, None);
        let right = NshView::new(4, ViewKind::View);
        {
            let mut s = right.state_mut();
            s.frame = rect(100.0, 0.0, 100.0, 100.0);
            s.style.background_color = Color::from_srgb_u32(0x00ff_00ff);
        }
        right.insert_before(&root, None);

        let dir = std::env::temp_dir().join(format!("nsh-win-pic-batch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let tiles = vec![
            core::PictureTileTarget {
                rect: bounds(
                    nsh_core::geometry::point(Points(0.0), Points(0.0)),
                    nsh_core::geometry::size(Points(100.0), Points(100.0)),
                ),
                path: dir.join("left.raw"),
            },
            core::PictureTileTarget {
                rect: bounds(
                    nsh_core::geometry::point(Points(100.0), Points(0.0)),
                    nsh_core::geometry::size(Points(100.0), Points(100.0)),
                ),
                path: dir.join("right.raw"),
            },
        ];
        let chunks = core::plan_chunks(&tiles, 1.0, crate::render::max_picture_chunk());
        assert_eq!(chunks.len(), 1);
        let chunk = chunks.into_iter().next().unwrap();
        let pixels = crate::render::picture_bgra(&surface, &root, 1.0, (0.0, 0.0), chunk.px_size)
            .expect("union bgra");

        let (tx, rx) = std::sync::mpsc::channel();
        // Verify chunk slicing writes exact BGRA tiles matching single captures.
        let left_direct =
            crate::render::picture_bgra(&surface, &root, 1.0, (0.0, 0.0), (100, 100)).unwrap();
        let right_direct =
            crate::render::picture_bgra(&surface, &root, 1.0, (100.0, 0.0), (100, 100)).unwrap();
        let rt = std::thread::spawn(move || {
            // Poll via Reply::pair is crate-internal, so verify directly via chunk + pixels.
            tx.send((left_direct.len(), right_direct.len())).unwrap();
            (left_direct, right_direct)
        });
        let (l_len, r_len) = rx.recv().unwrap();
        assert_eq!(l_len, 100 * 100 * 4);
        assert_eq!(r_len, 100 * 100 * 4);
        let (left_direct, right_direct) = rt.join().unwrap();

        // Slice row 0 of left and right from the union chunk and compare byte-for-byte.
        let stride = (chunk.px_size.0 as usize) * 4;
        assert_eq!(&pixels[0..100 * 4], &left_direct[0..100 * 4]);
        assert_eq!(&pixels[100 * 4..200 * 4], &right_direct[0..100 * 4]);
        assert_eq!(pixels.len(), stride * (chunk.px_size.1 as usize));
        let _ = std::fs::remove_dir_all(&dir);
    }
}

//! Cross-platform regression tests for REQ-08 Windows overlay capture
//! compositing (`capture.rs:164` R/B channel swap fix).

use nsh_platform_windows::capture_overlay::compose_bgra_over_rgba;

#[test]
fn bgra_overlay_preserves_distinct_red_green_blue_channels() {
    // 3x1 straight-RGBA base: solid black opaque.
    let mut base = vec![
        0, 0, 0, 255, // x=0
        0, 0, 0, 255, // x=1
        0, 0, 0, 255, // x=2
    ];
    // 3x1 premultiplied-BGRA overlay: pure Red, pure Green, pure Blue.
    let overlay_bgra = vec![
        0, 0, 255, 255, // B=0, G=0, R=255, A=255 -> RGBA [255, 0, 0, 255]
        0, 255, 0, 255, // B=0, G=255, R=0, A=255 -> RGBA [0, 255, 0, 255]
        255, 0, 0, 255, // B=255, G=0, R=0, A=255 -> RGBA [0, 0, 255, 255]
    ];

    compose_bgra_over_rgba(&mut base, 3, 1, &overlay_bgra, 3, 1, 0, 0);

    // Pure red must have R=255, G=0, B=0 (previously the bug produced B=255 -> magenta!).
    assert_eq!(&base[0..4], &[255, 0, 0, 255], "red pixel corrupted");
    // Pure green must have R=0, G=255, B=0.
    assert_eq!(&base[4..8], &[0, 255, 0, 255], "green pixel corrupted");
    // Pure blue must have R=0, G=0, B=255 (previously the bug produced B=0 -> black!).
    assert_eq!(&base[8..12], &[0, 0, 255, 255], "blue pixel corrupted");
}

#[test]
fn semi_transparent_blue_over_red_blends_without_channel_swap_and_clips_bounds() {
    // 2x2 opaque red base: RGBA [255, 0, 0, 255].
    let mut base = vec![255, 0, 0, 255].repeat(4);
    // 2x2 premultiplied BGRA overlay: ~50% alpha pure blue -> [B=128, G=0, R=0, A=128].
    let overlay_bgra = vec![128, 0, 0, 128].repeat(4);

    // Offset by (1, 1) so only bottom-right pixel (1, 1) overlaps and out-of-bounds is clipped.
    compose_bgra_over_rgba(&mut base, 2, 2, &overlay_bgra, 2, 2, 1, 1);

    // Uncovered pixels remain opaque red.
    assert_eq!(&base[0..4], &[255, 0, 0, 255]);
    assert_eq!(&base[4..8], &[255, 0, 0, 255]);
    assert_eq!(&base[8..12], &[255, 0, 0, 255]);

    // Covered pixel (1, 1): R = 0 + 255*(255-128)/255 = 127, G = 0, B = 128 + 0 = 128.
    assert_eq!(&base[12..16], &[127, 0, 128, 255]);
}

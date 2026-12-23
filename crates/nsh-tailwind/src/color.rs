//! Colors of the Rust API, after GPUI's `color` module: [`Hsla`] is the
//! color Rust code holds, passes and computes with (theme colors, typed
//! styles, components' props), [`Rgba`] is for conversions, and the free
//! functions build them (`rgb(0x2563eb)`, `hsla(0.6, 0.8, 0.5, 1.0)`,
//! `black()`). Adjusting a color is a method on [`Hsla`]: GPUI's (`opacity`,
//! `alpha`, `fade_out`, `blend`, `grayscale`) and gpui-kit's `Colorize`
//! (`lighten`, `darken`, `mix`, `invert`, `to_hex`, ...), plus a few of
//! NSH's own (`saturate`, `desaturate`, `spin`, `contrast_ratio`,
//! `readable_text`).
//!
//! The packed [`Color`] (`0xRRGGBBAA`) is the form styles are stored,
//! diffed and sent to the platforms in; colors become packed where they
//! enter a style, a prop or an operation, and nowhere earlier.
//!
//! # Rounding
//!
//! - Packed to float: each 8-bit channel `c` is `c / 255`.
//! - Float to packed: each channel is clamped to `0..=1`, scaled by 255
//!   and rounded to the nearest integer, halves away from zero
//!   (`f32::round`); the same rule CSS colors (`rgb()`, `hsl()`,
//!   `oklch()`) are packed with. GPUI truncates instead; rounding is what
//!   makes every packed color survive a round trip through [`Hsla`]
//!   unchanged.
//! - HSL to RGB uses the formula of CSS Color 4 (the one `hsl()` in CSS
//!   uses), so `hsla(h, s, l, a)` and `hsl(h·360 s·100% l·100% / a)` pack to
//!   the same color.
//!
//! # Deviations from GPUI
//!
//! - `From<Rgba> for u32` and the packed [`Color`] round, as above.
//! - Parsing (`"…".parse::<Hsla>()`, `Rgba::try_from(&str)`) accepts every
//!   CSS color NSH reads (hex, `rgb()`, `hsl()`, `oklch()`, `oklab()`,
//!   names, `color-mix()`), not only hex, with [`ColorParseError`] instead of `anyhow`.
//! - gpui-kit's `Colorize` methods are inherent methods of [`Hsla`], so no
//!   trait import is needed; its `divide` (which sets the alpha) is left
//!   out for [`Hsla::alpha`], and `lighten` / `darken` clamp the lightness
//!   to `0..=1`.
//! - No serde, schemars or proptest implementations.

use std::{
    fmt::{self, Display, Formatter},
    hash::{Hash, Hasher},
    str::FromStr,
};

use crate::style::Color;

/// Converts an RGB hex color code number (`0xRRGGBB`) to an opaque
/// [`Rgba`].
pub const fn rgb(hex: u32) -> Rgba {
    Rgba::from_packed(hex << 8 | 0xff)
}

/// Converts an RGBA hex color code number (`0xRRGGBBAA`) to an [`Rgba`].
pub const fn rgba(hex: u32) -> Rgba {
    Rgba::from_packed(hex)
}

/// An RGBA color, each channel in `0.0..=1.0`.
#[derive(PartialEq, Clone, Copy, Default)]
#[repr(C)]
pub struct Rgba {
    /// The red component of the color, in the range 0.0 to 1.0.
    pub r: f32,
    /// The green component of the color, in the range 0.0 to 1.0.
    pub g: f32,
    /// The blue component of the color, in the range 0.0 to 1.0.
    pub b: f32,
    /// The alpha component of the color, in the range 0.0 to 1.0.
    pub a: f32,
}

impl fmt::Debug for Rgba {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(f, "rgba({:#010x})", u32::from(*self))
    }
}

impl Rgba {
    const fn from_packed(c: u32) -> Self {
        Rgba {
            r: (c >> 24) as f32 / 255.0,
            g: ((c >> 16) & 0xff) as f32 / 255.0,
            b: ((c >> 8) & 0xff) as f32 / 255.0,
            a: (c & 0xff) as f32 / 255.0,
        }
    }

    /// Blends `other` over this color by `other`'s alpha, keeping this
    /// color's alpha (source over, in sRGB).
    pub fn blend(&self, other: Rgba) -> Self {
        if other.a >= 1.0 {
            other
        } else if other.a <= 0.0 {
            *self
        } else {
            Rgba {
                r: (self.r * (1.0 - other.a)) + (other.r * other.a),
                g: (self.g * (1.0 - other.a)) + (other.g * other.a),
                b: (self.b * (1.0 - other.a)) + (other.b * other.a),
                a: self.a,
            }
        }
    }

    /// The same red, green and blue with alpha `a` (clamped to `0..=1`).
    pub fn alpha(&self, a: f32) -> Self {
        Rgba {
            a: a.clamp(0., 1.),
            ..*self
        }
    }

    /// The same red, green and blue with the alpha multiplied by `factor`
    /// (clamped to `0..=1`).
    pub fn opacity(&self, factor: f32) -> Self {
        Rgba {
            a: self.a * factor.clamp(0., 1.),
            ..*self
        }
    }

    /// The packed form styles store (`From<Rgba> for Color`, usable in
    /// `const`s: the color of a `BoxShadow` constant).
    pub const fn to_packed(self) -> Color {
        Color::rgba(byte(self.r), byte(self.g), byte(self.b), 255).with_alpha_value(self.a)
    }

    /// The color in HSLA (`From<Rgba> for Hsla`, usable in `const`s:
    /// `const C: Hsla = rgb(0x2563eb).to_hsla();`).
    pub const fn to_hsla(self) -> Hsla {
        let Rgba { r, g, b, a } = self;
        let max = r.max(g.max(b));
        let min = r.min(g.min(b));
        let delta = max - min;
        let l = (max + min) / 2.0;
        let s = if l == 0.0 || l == 1.0 {
            0.0
        } else if l < 0.5 {
            delta / (2.0 * l)
        } else {
            delta / (2.0 - 2.0 * l)
        };
        let h = if delta == 0.0 {
            0.0
        } else if max == r {
            let x = (g - b) / delta;
            // `rem_euclid(6.0)`, which is not `const`.
            (if x < 0.0 { x + 6.0 } else { x }) / 6.0
        } else if max == g {
            ((b - r) / delta + 2.0) / 6.0
        } else {
            ((r - g) / delta + 4.0) / 6.0
        };
        Hsla { h, s, l, a }
    }
}

/// The CSS Color 4 conversion `hsl()` uses: hue in degrees, saturation and
/// lightness in `0..=1`, channels unclamped.
pub(crate) fn hsl_to_rgb(h: f32, s: f32, l: f32) -> (f32, f32, f32) {
    let k = |n: f32| (n + h / 30.0) % 12.0;
    let q = s * l.min(1.0 - l);
    let f = |n: f32| l - q * (k(n) - 3.0).min(9.0 - k(n)).clamp(-1.0, 1.0);
    (f(0.0), f(8.0), f(4.0))
}

/// A float channel in `0..=1` as a byte: clamped, scaled, rounded.
#[inline]
pub(crate) const fn byte(v: f32) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0).round() as u8
}

impl From<Hsla> for Rgba {
    fn from(color: Hsla) -> Self {
        let (r, g, b) = hsl_to_rgb(color.h.rem_euclid(1.0) * 360.0, color.s, color.l);
        Rgba {
            r: r.clamp(0., 1.),
            g: g.clamp(0., 1.),
            b: b.clamp(0., 1.),
            a: color.a,
        }
    }
}

/// `0xRRGGBBAA`, rounded (GPUI truncates).
impl From<Rgba> for u32 {
    fn from(c: Rgba) -> Self {
        Color::from(c).to_srgb_u32()
    }
}

impl From<Rgba> for Color {
    fn from(c: Rgba) -> Self {
        c.to_packed()
    }
}

impl From<Color> for Rgba {
    fn from(c: Color) -> Self {
        Rgba::from_packed(c.to_srgb_u32())
    }
}

impl From<Hsla> for Color {
    fn from(c: Hsla) -> Self {
        Rgba::from(c).into()
    }
}

impl From<Color> for Hsla {
    fn from(c: Color) -> Self {
        Rgba::from_packed(c.to_srgb_u32()).to_hsla()
    }
}

/// A string that is not a CSS color.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColorParseError(pub String);

impl Display for ColorParseError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(f, "not a color: `{}`", self.0)
    }
}

impl std::error::Error for ColorParseError {}

impl TryFrom<&'_ str> for Rgba {
    type Error = ColorParseError;

    /// A CSS color: hex (`#rgb`, `#rgba`, `#rrggbb`, `#rrggbbaa`),
    /// `rgb()`, `hsl()`, `oklch()`, `oklab()` or a name.
    fn try_from(value: &str) -> Result<Self, Self::Error> {
        Color::parse(value)
            .map(Rgba::from)
            .ok_or_else(|| ColorParseError(value.into()))
    }
}

impl FromStr for Rgba {
    type Err = ColorParseError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Rgba::try_from(s)
    }
}

/// An HSLA color: hue, saturation, lightness and alpha, each in
/// `0.0..=1.0` (the hue in turns: 0.5 is 180°).
#[derive(Default, Copy, Clone, Debug)]
#[repr(C)]
pub struct Hsla {
    /// Hue, in a range from 0 to 1.
    pub h: f32,
    /// Saturation, in a range from 0 to 1.
    pub s: f32,
    /// Lightness, in a range from 0 to 1.
    pub l: f32,
    /// Alpha, in a range from 0 to 1.
    pub a: f32,
}

// Compared, ordered and hashed by the bits of the channels (`total_cmp`),
// as in GPUI: colors are parts of style keys.
impl PartialEq for Hsla {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other).is_eq()
    }
}

impl PartialOrd for Hsla {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Hsla {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.h
            .total_cmp(&other.h)
            .then(self.s.total_cmp(&other.s))
            .then(self.l.total_cmp(&other.l).then(self.a.total_cmp(&other.a)))
    }
}

impl Eq for Hsla {}

impl Hash for Hsla {
    fn hash<H: Hasher>(&self, state: &mut H) {
        state.write_u32(self.h.to_bits());
        state.write_u32(self.s.to_bits());
        state.write_u32(self.l.to_bits());
        state.write_u32(self.a.to_bits());
    }
}

impl Display for Hsla {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "hsla({:.2}, {:.2}%, {:.2}%, {:.2})",
            self.h * 360.,
            self.s * 100.,
            self.l * 100.,
            self.a
        )
    }
}

/// An [`Hsla`] from plain values, each clamped to `0..=1`.
pub const fn hsla(h: f32, s: f32, l: f32, a: f32) -> Hsla {
    Hsla {
        h: h.clamp(0., 1.),
        s: s.clamp(0., 1.),
        l: l.clamp(0., 1.),
        a: a.clamp(0., 1.),
    }
}

/// An opaque [`Hsla`] in CSS's units (gpui-kit's `hsl`): hue in degrees
/// (`0..360`), saturation and lightness in percent (`0..=100`).
pub const fn hsl(h: f32, s: f32, l: f32) -> Hsla {
    hsla(h / 360., s / 100.0, l / 100.0, 1.0)
}

/// Pure black.
pub const fn black() -> Hsla {
    Hsla {
        h: 0.,
        s: 0.,
        l: 0.,
        a: 1.,
    }
}

/// Transparent black.
pub const fn transparent_black() -> Hsla {
    Hsla {
        h: 0.,
        s: 0.,
        l: 0.,
        a: 0.,
    }
}

/// Transparent white.
pub const fn transparent_white() -> Hsla {
    Hsla {
        h: 0.,
        s: 0.,
        l: 1.,
        a: 0.,
    }
}

/// A gray of `lightness` with alpha `opacity`, both clamped to `0..=1`.
pub const fn opaque_grey(lightness: f32, opacity: f32) -> Hsla {
    Hsla {
        h: 0.,
        s: 0.,
        l: lightness.clamp(0., 1.),
        a: opacity.clamp(0., 1.),
    }
}

/// Pure white.
pub const fn white() -> Hsla {
    Hsla {
        h: 0.,
        s: 0.,
        l: 1.,
        a: 1.,
    }
}

/// Red (`#ff0000`).
pub const fn red() -> Hsla {
    Hsla {
        h: 0.,
        s: 1.,
        l: 0.5,
        a: 1.,
    }
}

/// Blue (`#0000ff`).
pub const fn blue() -> Hsla {
    Hsla {
        h: 0.666_666_7,
        s: 1.,
        l: 0.5,
        a: 1.,
    }
}

/// Green (`#008000`, CSS's `green`).
pub const fn green() -> Hsla {
    Hsla {
        h: 0.333_333_34,
        s: 1.,
        l: 0.25,
        a: 1.,
    }
}

/// Yellow (`#ffff00`).
pub const fn yellow() -> Hsla {
    Hsla {
        h: 0.166_666_67,
        s: 1.,
        l: 0.5,
        a: 1.,
    }
}

/// WCAG's relative luminance of one sRGB channel.
fn linear(c: f32) -> f32 {
    if c <= 0.039_28 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

impl Hsla {
    /// This color in RGBA.
    pub fn to_rgb(self) -> Rgba {
        self.into()
    }

    /// Red.
    pub const fn red() -> Self {
        red()
    }

    /// Green.
    pub const fn green() -> Self {
        green()
    }

    /// Blue.
    pub const fn blue() -> Self {
        blue()
    }

    /// Black.
    pub const fn black() -> Self {
        black()
    }

    /// White.
    pub const fn white() -> Self {
        white()
    }

    /// Transparent black.
    pub const fn transparent_black() -> Self {
        transparent_black()
    }

    /// Whether it is fully transparent.
    pub fn is_transparent(&self) -> bool {
        self.a == 0.0
    }

    /// Whether it is fully opaque.
    pub fn is_opaque(&self) -> bool {
        self.a == 1.0
    }

    /// `other` drawn over this color by `other`'s alpha (source over, in
    /// sRGB), keeping this color's alpha: `other` when it is opaque, this
    /// color when `other` is transparent.
    pub fn blend(self, other: Hsla) -> Hsla {
        if other.a >= 1.0 {
            other
        } else if other.a <= 0.0 {
            self
        } else {
            Rgba::from(self).blend(Rgba::from(other)).into()
        }
    }

    /// The same hue and lightness with no saturation.
    pub fn grayscale(&self) -> Self {
        Hsla { s: 0., ..*self }
    }

    /// Fades the color out by `factor`: 0 leaves it, 1 makes it
    /// transparent.
    pub fn fade_out(&mut self, factor: f32) {
        self.a *= 1.0 - factor.clamp(0., 1.);
    }

    /// The alpha multiplied by `factor` (clamped to `0..=1`): a hover or
    /// selected state of a color from elsewhere.
    pub fn opacity(&self, factor: f32) -> Self {
        Hsla {
            a: self.a * factor.clamp(0., 1.),
            ..*self
        }
    }

    /// The same hue, saturation and lightness with alpha `a`.
    pub fn alpha(&self, a: f32) -> Self {
        Hsla {
            a: a.clamp(0., 1.),
            ..*self
        }
    }

    /// The opposite color: each RGB channel subtracted from 1, so red
    /// becomes cyan; the alpha is kept (gpui-kit's `invert`).
    pub fn invert(&self) -> Self {
        // Inverting every RGB channel turns the hue half way round, keeps
        // the saturation and mirrors the lightness.
        Hsla {
            h: (self.h + 0.5).rem_euclid(1.0),
            s: self.s,
            l: 1.0 - self.l,
            a: self.a,
        }
    }

    /// The lightness inverted (`1 - l`): a light color's dark counterpart.
    pub fn invert_l(&self) -> Self {
        Hsla {
            l: 1.0 - self.l,
            ..*self
        }
    }

    /// The lightness raised by `factor` of itself (`l · (1 + factor)`,
    /// `factor` in `0..=1`, at most 1).
    pub fn lighten(&self, factor: f32) -> Self {
        Hsla {
            l: (self.l * (1.0 + factor.clamp(0.0, 1.0))).min(1.0),
            ..*self
        }
    }

    /// The lightness lowered by `factor` of itself (`l · (1 - factor)`,
    /// `factor` in `0..=1`).
    pub fn darken(&self, factor: f32) -> Self {
        Hsla {
            l: self.l * (1.0 - factor.clamp(0.0, 1.0)),
            ..*self
        }
    }

    /// The saturation raised by `factor` of itself (`s · (1 + factor)`, at
    /// most 1), as [`Self::lighten`] does the lightness.
    pub fn saturate(&self, factor: f32) -> Self {
        Hsla {
            s: (self.s * (1.0 + factor.clamp(0.0, 1.0))).min(1.0),
            ..*self
        }
    }

    /// The saturation lowered by `factor` of itself (`s · (1 - factor)`).
    pub fn desaturate(&self, factor: f32) -> Self {
        Hsla {
            s: self.s * (1.0 - factor.clamp(0.0, 1.0)),
            ..*self
        }
    }

    /// The hue rotated by `degrees` (either way, wrapping around).
    pub fn spin(&self, degrees: f32) -> Self {
        Hsla {
            h: (self.h + degrees / 360.0).rem_euclid(1.0),
            ..*self
        }
    }

    /// `base`'s hue and saturation with this color's lightness and alpha
    /// (gpui-kit's `apply`).
    pub fn apply(&self, base: Hsla) -> Self {
        Hsla {
            h: base.h,
            s: base.s,
            ..*self
        }
    }

    /// This color with hue `hue` (`0..=1`).
    pub fn hue(&self, hue: f32) -> Self {
        Hsla {
            h: hue.clamp(0., 1.),
            ..*self
        }
    }

    /// This color with saturation `saturation` (`0..=1`).
    pub fn saturation(&self, saturation: f32) -> Self {
        Hsla {
            s: saturation.clamp(0., 1.),
            ..*self
        }
    }

    /// This color with lightness `lightness` (`0..=1`).
    pub fn lightness(&self, lightness: f32) -> Self {
        Hsla {
            l: lightness.clamp(0., 1.),
            ..*self
        }
    }

    /// This color and `other` mixed in HSL, `factor` (`0..=1`) of this one
    /// (gpui-kit's `mix`): the hue goes the short way around.
    pub fn mix(&self, other: Hsla, factor: f32) -> Self {
        let factor = factor.clamp(0.0, 1.0);
        let inv = 1.0 - factor;
        let lerp_hue = |a: f32, b: f32, t: f32| {
            let diff = (b - a + 180.0).rem_euclid(360.) - 180.;
            (a + diff * t).rem_euclid(360.0)
        };
        Hsla {
            h: lerp_hue(self.h * 360., other.h * 360., inv) / 360.,
            s: self.s * factor + other.s * inv,
            l: self.l * factor + other.l * inv,
            a: self.a * factor + other.a * inv,
        }
    }

    /// This color and `other` mixed in Oklab with premultiplied alpha,
    /// `factor` (`0..=1`) of this one: CSS's `color-mix(in oklab, self
    /// factor%, other)`.
    pub fn mix_oklab(&self, other: Hsla, factor: f32) -> Self {
        let factor = factor.clamp(0.0, 1.0);
        let inv = 1.0 - factor;
        let alpha = self.a * factor + other.a * inv;
        if alpha == 0.0 {
            return transparent_black();
        }
        let (l1, a1, b1) = rgb_to_oklab(self.to_rgb());
        let (l2, a2, b2) = rgb_to_oklab(other.to_rgb());
        let (w1, w2) = (self.a * factor / alpha, other.a * inv / alpha);
        let (r, g, b) = oklab_to_rgb(l1 * w1 + l2 * w2, a1 * w1 + a2 * w2, b1 * w1 + b2 * w2);
        Rgba { r, g, b, a: alpha }.into()
    }

    /// WCAG's relative luminance (`0` black to `1` white), alpha ignored.
    pub fn luminance(&self) -> f32 {
        let c = self.to_rgb();
        0.2126 * linear(c.r) + 0.7152 * linear(c.g) + 0.0722 * linear(c.b)
    }

    /// WCAG's contrast ratio of this color and `other`, `1` to `21`
    /// (4.5 is AA for body text).
    pub fn contrast_ratio(&self, other: Hsla) -> f32 {
        let (a, b) = (self.luminance(), other.luminance());
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    /// White or black, whichever reads better on this color: a
    /// foreground for a background chosen at run time.
    pub fn readable_text(&self) -> Hsla {
        if self.contrast_ratio(white()) >= self.contrast_ratio(black()) {
            white()
        } else {
            black()
        }
    }

    /// `#RRGGBB`, or `#RRGGBBAA` when not opaque (gpui-kit's `to_hex`;
    /// rounded).
    pub fn to_hex(&self) -> String {
        let c = Color::from(*self).to_srgb_u32();
        if c & 0xff == 0xff {
            format!("#{:06X}", c >> 8)
        } else {
            format!("#{c:08X}")
        }
    }

    /// A hex color, `#` optional: `rgb`, `rgba`, `rrggbb` or `rrggbbaa`
    /// (gpui-kit's `parse_hex`; it took only the long forms).
    pub fn parse_hex(hex: &str) -> Result<Self, ColorParseError> {
        let digits = hex.trim().trim_start_matches('#');
        if !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(ColorParseError(hex.into()));
        }
        Color::parse(&format!("#{digits}"))
            .map(Hsla::from)
            .ok_or_else(|| ColorParseError(hex.into()))
    }
}

impl From<Rgba> for Hsla {
    fn from(color: Rgba) -> Self {
        color.to_hsla()
    }
}

impl FromStr for Hsla {
    type Err = ColorParseError;

    /// A CSS color, as [`Rgba::try_from`] takes it.
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Rgba::try_from(s).map(Hsla::from)
    }
}

impl TryFrom<&'_ str> for Hsla {
    type Error = ColorParseError;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        value.parse()
    }
}

/// Exact linear-light sRGB lookup table for every 8-bit sRGB channel `0..=255`,
/// enabling `const fn Color::rgba` and `const fn Color::from_srgb_u32`.
#[allow(clippy::excessive_precision)]
pub(crate) const SRGB_U8_TO_LINEAR: [f32; 256] = [
    0.0_f32,
    0.0003035269910469651_f32,
    0.0006070539820939302_f32,
    0.0009105809731408954_f32,
    0.0012141079641878605_f32,
    0.0015176349552348256_f32,
    0.0018211619462817907_f32,
    0.002124688820913434_f32,
    0.002428215928375721_f32,
    0.002731743035838008_f32,
    0.0030352699104696512_f32,
    0.0033465358428657055_f32,
    0.0036765073891729116_f32,
    0.004024717025458813_f32,
    0.0043914420530200005_f32,
    0.004776953719556332_f32,
    0.005181516986340284_f32,
    0.005605392158031464_f32,
    0.0060488334856927395_f32,
    0.006512091029435396_f32,
    0.006995410658419132_f32,
    0.007499032188206911_f32,
    0.00802319310605526_f32,
    0.008568125776946545_f32,
    0.009134058840572834_f32,
    0.009721217676997185_f32,
    0.01032982300966978_f32,
    0.010960094630718231_f32,
    0.011612244881689548_f32,
    0.012286488898098469_f32,
    0.012983032502233982_f32,
    0.013702083379030228_f32,
    0.014443844556808472_f32,
    0.015208516269922256_f32,
    0.01599629409611225_f32,
    0.016807377338409424_f32,
    0.017641955986618996_f32,
    0.018500221893191338_f32,
    0.019382363185286522_f32,
    0.020288564264774323_f32,
    0.021219011396169662_f32,
    0.022173885256052017_f32,
    0.02315336838364601_f32,
    0.024157634004950523_f32,
    0.02518686093389988_f32,
    0.026241222396492958_f32,
    0.027320893481373787_f32,
    0.028426039963960648_f32,
    0.02955683507025242_f32,
    0.03071344457566738_f32,
    0.03189603239297867_f32,
    0.03310476616024971_f32,
    0.03433980792760849_f32,
    0.03560131415724754_f32,
    0.0368894524872303_f32,
    0.0382043719291687_f32,
    0.039546236395835876_f32,
    0.040915198624134064_f32,
    0.0423114113509655_f32,
    0.04373503103852272_f32,
    0.045186202973127365_f32,
    0.04666508734226227_f32,
    0.04817182570695877_f32,
    0.04970656707882881_f32,
    0.05126946419477463_f32,
    0.052860651165246964_f32,
    0.054480280727148056_f32,
    0.05612849444150925_f32,
    0.057805437594652176_f32,
    0.05951124429702759_f32,
    0.06124605983495712_f32,
    0.06301002204418182_f32,
    0.06480327248573303_f32,
    0.06662594527006149_f32,
    0.06847817450761795_f32,
    0.07036010175943375_f32,
    0.07227185368537903_f32,
    0.07421357184648514_f32,
    0.07618539035320282_f32,
    0.07818742841482162_f32,
    0.0802198275923729_f32,
    0.08228271454572678_f32,
    0.08437621593475342_f32,
    0.08650046586990356_f32,
    0.08865559101104736_f32,
    0.09084171801805496_f32,
    0.09305896610021591_f32,
    0.09530746936798096_f32,
    0.09758735448122025_f32,
    0.09989873319864273_f32,
    0.10224173963069916_f32,
    0.10461649298667908_f32,
    0.10702310502529144_f32,
    0.1094617173075676_f32,
    0.1119324341416359_f32,
    0.11443538218736649_f32,
    0.11697067320346832_f32,
    0.11953843384981155_f32,
    0.12213877588510513_f32,
    0.12477181851863861_f32,
    0.12743768095970154_f32,
    0.13013647496700287_f32,
    0.13286831974983215_f32,
    0.13563333451747894_f32,
    0.1384316235780716_f32,
    0.14126329123973846_f32,
    0.1441284716129303_f32,
    0.14702726900577545_f32,
    0.14995978772640228_f32,
    0.15292616188526154_f32,
    0.15592646598815918_f32,
    0.15896083414554596_f32,
    0.16202938556671143_f32,
    0.16513219475746155_f32,
    0.16826939582824707_f32,
    0.17144110798835754_f32,
    0.17464740574359894_f32,
    0.177888423204422_f32,
    0.18116424977779388_f32,
    0.18447498977184296_f32,
    0.18782077729701996_f32,
    0.19120168685913086_f32,
    0.1946178376674652_f32,
    0.19806931912899017_f32,
    0.2015562504529953_f32,
    0.20507873594760895_f32,
    0.20863686501979828_f32,
    0.21223075687885284_f32,
    0.2158605307340622_f32,
    0.2195262312889099_f32,
    0.22322797775268555_f32,
    0.22696590423583984_f32,
    0.23074007034301758_f32,
    0.2345506101846695_f32,
    0.23839759826660156_f32,
    0.24228115379810333_f32,
    0.24620135128498077_f32,
    0.25015830993652344_f32,
    0.2541521191596985_f32,
    0.2581828832626343_f32,
    0.262250691652298_f32,
    0.26635563373565674_f32,
    0.2704978287220001_f32,
    0.2746773362159729_f32,
    0.278894305229187_f32,
    0.28314876556396484_f32,
    0.28744086623191833_f32,
    0.29177066683769226_f32,
    0.29613828659057617_f32,
    0.30054381489753723_f32,
    0.3049873411655426_f32,
    0.30946895480155945_f32,
    0.31398874521255493_f32,
    0.3185468018054962_f32,
    0.32314324378967285_f32,
    0.3277781307697296_f32,
    0.33245155215263367_f32,
    0.33716365694999695_f32,
    0.34191444516181946_f32,
    0.3467040956020355_f32,
    0.35153263807296753_f32,
    0.35640016198158264_f32,
    0.3613068163394928_f32,
    0.3662526309490204_f32,
    0.37123769521713257_f32,
    0.3762621581554413_f32,
    0.3813260495662689_f32,
    0.38642945885658264_f32,
    0.391572505235672_f32,
    0.39675524830818176_f32,
    0.4019778072834015_f32,
    0.40724024176597595_f32,
    0.4125426411628723_f32,
    0.41788509488105774_f32,
    0.4232676923274994_f32,
    0.42869052290916443_f32,
    0.43415367603302_f32,
    0.43965721130371094_f32,
    0.44520121812820435_f32,
    0.4507858157157898_f32,
    0.4564110338687897_f32,
    0.4620770215988159_f32,
    0.4677838087081909_f32,
    0.4735315144062042_f32,
    0.4793201982975006_f32,
    0.48514994978904724_f32,
    0.49102088809013367_f32,
    0.4969330132007599_f32,
    0.5028864741325378_f32,
    0.5088813304901123_f32,
    0.5149176716804504_f32,
    0.5209956169128418_f32,
    0.5271151661872864_f32,
    0.5332764387130737_f32,
    0.5394794940948486_f32,
    0.5457245111465454_f32,
    0.5520114302635193_f32,
    0.5583404302597046_f32,
    0.5647115111351013_f32,
    0.5711248517036438_f32,
    0.577580451965332_f32,
    0.5840784311294556_f32,
    0.5906188488006592_f32,
    0.5972018241882324_f32,
    0.6038273572921753_f32,
    0.6104955673217773_f32,
    0.6172065734863281_f32,
    0.6239604353904724_f32,
    0.6307571530342102_f32,
    0.6375969052314758_f32,
    0.6444796919822693_f32,
    0.6514056324958801_f32,
    0.6583748459815979_f32,
    0.6653873324394226_f32,
    0.672443151473999_f32,
    0.6795424818992615_f32,
    0.68668532371521_f32,
    0.693871796131134_f32,
    0.7011018991470337_f32,
    0.7083758115768433_f32,
    0.7156935334205627_f32,
    0.7230551242828369_f32,
    0.7304607629776001_f32,
    0.7379104495048523_f32,
    0.7454042434692383_f32,
    0.7529422044754028_f32,
    0.7605245113372803_f32,
    0.7681511640548706_f32,
    0.7758222222328186_f32,
    0.7835378050804138_f32,
    0.791297972202301_f32,
    0.7991027235984802_f32,
    0.8069522976875305_f32,
    0.8148465752601624_f32,
    0.8227857351303101_f32,
    0.8307698965072632_f32,
    0.838798999786377_f32,
    0.8468732237815857_f32,
    0.8549926280975342_f32,
    0.8631572127342224_f32,
    0.8713670969009399_f32,
    0.8796223998069763_f32,
    0.8879231214523315_f32,
    0.8962693810462952_f32,
    0.9046611785888672_f32,
    0.9130986332893372_f32,
    0.9215818643569946_f32,
    0.9301108717918396_f32,
    0.9386857151985168_f32,
    0.9473065137863159_f32,
    0.9559733271598816_f32,
    0.9646862745285034_f32,
    0.9734452962875366_f32,
    0.9822505712509155_f32,
    0.9911020994186401_f32,
    1.0_f32,
];

type Vec3 = [f64; 3];
type Mat3 = [[f64; 3]; 3];

#[inline]
fn mat3_mul(m: &Mat3, v: Vec3) -> Vec3 {
    [
        m[0][0] * v[0] + m[0][1] * v[1] + m[0][2] * v[2],
        m[1][0] * v[0] + m[1][1] * v[1] + m[1][2] * v[2],
        m[2][0] * v[0] + m[2][1] * v[1] + m[2][2] * v[2],
    ]
}

const SRGB_TO_XYZ: Mat3 = [
    [506752.0 / 1228815.0, 87881.0 / 245763.0, 12673.0 / 70218.0],
    [87098.0 / 409605.0, 175762.0 / 245763.0, 12673.0 / 175545.0],
    [7918.0 / 409605.0, 87881.0 / 737289.0, 1001167.0 / 1053270.0],
];

const XYZ_TO_SRGB: Mat3 = [
    [12831.0 / 3959.0, -329.0 / 214.0, -1974.0 / 3959.0],
    [
        -851781.0 / 878810.0,
        1648619.0 / 878810.0,
        36519.0 / 878810.0,
    ],
    [705.0 / 12673.0, -2585.0 / 12673.0, 705.0 / 667.0],
];

const P3_TO_XYZ: Mat3 = [
    [
        608311.0 / 1250200.0,
        189793.0 / 714400.0,
        198249.0 / 1000160.0,
    ],
    [
        35783.0 / 156275.0,
        247089.0 / 357200.0,
        198249.0 / 2500400.0,
    ],
    [0.0, 32229.0 / 714400.0, 5220557.0 / 5000800.0],
];

const XYZ_TO_P3: Mat3 = [
    [
        446124.0 / 178915.0,
        -333277.0 / 357830.0,
        -72051.0 / 178915.0,
    ],
    [-14852.0 / 17905.0, 63121.0 / 35810.0, 423.0 / 17905.0],
    [11844.0 / 330415.0, -50337.0 / 660830.0, 316169.0 / 330415.0],
];

const A98_TO_XYZ: Mat3 = [
    [
        573536.0 / 994567.0,
        263643.0 / 1420810.0,
        187206.0 / 994567.0,
    ],
    [
        591459.0 / 1989134.0,
        6239551.0 / 9945670.0,
        374412.0 / 4972835.0,
    ],
    [
        53769.0 / 1989134.0,
        351524.0 / 4972835.0,
        4929758.0 / 4972835.0,
    ],
];

const REC2020_TO_XYZ: Mat3 = [
    [
        63426534.0 / 99577255.0,
        20160776.0 / 139408157.0,
        47086771.0 / 278816314.0,
    ],
    [
        26158966.0 / 99577255.0,
        472592308.0 / 697040785.0,
        8267143.0 / 139408157.0,
    ],
    [0.0, 19567812.0 / 697040785.0, 295819943.0 / 278816314.0],
];

const PROPHOTO_TO_XYZ_D50: Mat3 = [
    [
        0.797_760_489_672_052_6,
        0.135_185_837_175_740_3,
        0.031_349_349_581_525_7,
    ],
    [
        0.288_071_128_229_293_2,
        0.711_843_217_810_102_6,
        0.000_085_653_960_605_1,
    ],
    [0.0, 0.0, 0.825_104_6],
];

const D50_TO_D65: Mat3 = [
    [
        0.955_473_421_488_075,
        -0.023_098_454_948_764_9,
        0.063_259_243_200_570_1,
    ],
    [
        -0.028_369_709_333_863_7,
        1.009_995_398_081_304_3,
        0.021_041_441_191_917_3,
    ],
    [
        0.012_314_014_864_481_998,
        -0.020_507_649_298_898_964,
        1.330_365_926_242_124,
    ],
];

const D50_WHITE: Vec3 = [0.3457 / 0.3585, 1.0, (1.0 - 0.3457 - 0.3585) / 0.3585];

/// Extended sRGB transfer function undone (signed, preserving out-of-range values).
#[inline]
pub(crate) fn srgb_decode_extended_f64(c: f64) -> f64 {
    let abs = c.abs();
    if abs <= 0.040_45 {
        c / 12.92
    } else {
        c.signum() * ((abs + 0.055) / 1.055).powf(2.4)
    }
}

/// Extended sRGB transfer function applied (signed, preserving out-of-range values).
#[inline]
pub(crate) fn srgb_encode_extended_f64(x: f64) -> f64 {
    let abs = x.abs();
    if abs <= 0.003_130_8 {
        12.92 * x
    } else {
        x.signum() * (1.055 * abs.powf(1.0 / 2.4) - 0.055)
    }
}

/// Linear light as an sRGB channel in `0..=1` (clamped before the
/// transfer function).
pub(crate) fn linear_to_srgb(x: f32) -> f32 {
    let x = x.clamp(0.0, 1.0);
    srgb_encode_extended_f64(x as f64) as f32
}

#[inline]
fn signed_gamma(c: f64, exp: f64) -> f64 {
    c.signum() * c.abs().powf(exp)
}

fn rec2020_decode(c: f64) -> f64 {
    const ALPHA: f64 = 1.099_296_826_809_44;
    const BETA: f64 = 0.018_053_968_510_807;
    let abs = c.abs();
    if abs < BETA * 4.5 {
        c / 4.5
    } else {
        c.signum() * ((abs + ALPHA - 1.0) / ALPHA).powf(1.0 / 0.45)
    }
}

fn prophoto_decode(c: f64) -> f64 {
    if c.abs() <= 16.0 / 512.0 {
        c / 16.0
    } else {
        signed_gamma(c, 1.8)
    }
}

fn lab_to_xyz_d50([l, a, b]: Vec3) -> Vec3 {
    const K: f64 = 24389.0 / 27.0;
    const E: f64 = 216.0 / 24389.0;
    let f1 = (l + 16.0) / 116.0;
    let f0 = a / 500.0 + f1;
    let f2 = f1 - b / 200.0;
    let x = if f0.powi(3) > E {
        f0.powi(3)
    } else {
        (116.0 * f0 - 16.0) / K
    };
    let y = if l > K * E {
        ((l + 16.0) / 116.0).powi(3)
    } else {
        l / K
    };
    let z = if f2.powi(3) > E {
        f2.powi(3)
    } else {
        (116.0 * f2 - 16.0) / K
    };
    [x * D50_WHITE[0], y * D50_WHITE[1], z * D50_WHITE[2]]
}

/// CSS Color 4 HWB (hue in degrees, whiteness and blackness in `0..=1`) to sRGB.
pub(crate) fn hwb_to_srgb(h_deg: f32, w: f32, b: f32) -> (f32, f32, f32) {
    let sum = w + b;
    if sum >= 1.0 {
        let gray = w / sum;
        return (gray, gray, gray);
    }
    let (r, g, bl) = hsl_to_rgb(h_deg.rem_euclid(360.0), 1.0, 0.5);
    let scale = 1.0 - sum;
    (r * scale + w, g * scale + w, bl * scale + w)
}

/// Linear sRGB (`scRGB`) to OKLab (Björn Ottosson's matrices, in `f64`).
#[inline]
pub(crate) fn linear_srgb_to_oklab_f64(r: f64, g: f64, b: f64) -> (f64, f64, f64) {
    let l = (0.412_221_470_8 * r + 0.536_332_536_3 * g + 0.051_445_992_9 * b).cbrt();
    let m = (0.211_903_498_2 * r + 0.680_699_545_1 * g + 0.107_396_956_6 * b).cbrt();
    let s = (0.088_302_461_9 * r + 0.281_718_837_6 * g + 0.629_978_700_5 * b).cbrt();
    (
        0.210_454_255_3 * l + 0.793_617_785_0 * m - 0.004_072_046_8 * s,
        1.977_998_495_1 * l - 2.428_592_205_0 * m + 0.450_593_709_9 * s,
        0.025_904_037_1 * l + 0.782_771_766_2 * m - 0.808_675_766_0 * s,
    )
}

/// OKLab to linear sRGB (`scRGB`, unclamped, in `f64`).
#[inline]
pub(crate) fn oklab_to_linear_srgb_f64(l: f64, a: f64, b: f64) -> (f64, f64, f64) {
    let l_ = l + 0.396_337_777_4 * a + 0.215_803_757_3 * b;
    let m_ = l - 0.105_561_345_8 * a - 0.063_854_172_8 * b;
    let s_ = l - 0.089_484_177_5 * a - 1.291_485_548_0 * b;
    let (l3, m3, s3) = (l_ * l_ * l_, m_ * m_ * m_, s_ * s_ * s_);
    (
        4.076_741_662_1 * l3 - 3.307_711_591_3 * m3 + 0.230_969_929_2 * s3,
        -1.268_438_004_6 * l3 + 2.609_757_401_1 * m3 - 0.341_319_396_5 * s3,
        -0.004_196_086_3 * l3 - 0.703_418_614_7 * m3 + 1.707_614_701_0 * s3,
    )
}

/// Display P3 (gamma-encoded) to extended linear sRGB (`scRGB`).
pub(crate) fn display_p3_to_linear_srgb(r: f32, g: f32, b: f32) -> (f32, f32, f32) {
    let lin = [
        srgb_decode_extended_f64(r as f64),
        srgb_decode_extended_f64(g as f64),
        srgb_decode_extended_f64(b as f64),
    ];
    let xyz = mat3_mul(&P3_TO_XYZ, lin);
    let srgb = mat3_mul(&XYZ_TO_SRGB, xyz);
    (srgb[0] as f32, srgb[1] as f32, srgb[2] as f32)
}

/// Extended linear sRGB (`scRGB`) to Display P3 (gamma-encoded).
pub(crate) fn linear_srgb_to_display_p3(r: f32, g: f32, b: f32) -> (f32, f32, f32) {
    let xyz = mat3_mul(&SRGB_TO_XYZ, [r as f64, g as f64, b as f64]);
    let p3_lin = mat3_mul(&XYZ_TO_P3, xyz);
    (
        srgb_encode_extended_f64(p3_lin[0]) as f32,
        srgb_encode_extended_f64(p3_lin[1]) as f32,
        srgb_encode_extended_f64(p3_lin[2]) as f32,
    )
}

/// Converts a CSS Color 4 `color(<space> ...)` space or `lab` / `lch` to
/// extended linear sRGB (`scRGB`).
pub(crate) fn css_space_to_linear_srgb(space: &str, c: Vec3) -> Option<(f32, f32, f32)> {
    let lin = match space {
        "srgb" => [
            srgb_decode_extended_f64(c[0]),
            srgb_decode_extended_f64(c[1]),
            srgb_decode_extended_f64(c[2]),
        ],
        "srgb-linear" => c,
        "display-p3" => {
            let p3 = c.map(srgb_decode_extended_f64);
            mat3_mul(&XYZ_TO_SRGB, mat3_mul(&P3_TO_XYZ, p3))
        }
        "a98-rgb" => {
            let a98 = c.map(|v| signed_gamma(v, 563.0 / 256.0));
            mat3_mul(&XYZ_TO_SRGB, mat3_mul(&A98_TO_XYZ, a98))
        }
        "prophoto-rgb" => {
            let pp = c.map(prophoto_decode);
            let xyz_d50 = mat3_mul(&PROPHOTO_TO_XYZ_D50, pp);
            mat3_mul(&XYZ_TO_SRGB, mat3_mul(&D50_TO_D65, xyz_d50))
        }
        "rec2020" => {
            let r2020 = c.map(rec2020_decode);
            mat3_mul(&XYZ_TO_SRGB, mat3_mul(&REC2020_TO_XYZ, r2020))
        }
        "xyz" | "xyz-d65" => mat3_mul(&XYZ_TO_SRGB, c),
        "xyz-d50" => mat3_mul(&XYZ_TO_SRGB, mat3_mul(&D50_TO_D65, c)),
        "lab" => {
            let xyz_d50 = lab_to_xyz_d50(c);
            mat3_mul(&XYZ_TO_SRGB, mat3_mul(&D50_TO_D65, xyz_d50))
        }
        "lch" => {
            let rad = c[2].to_radians();
            let xyz_d50 = lab_to_xyz_d50([c[0], c[1] * rad.cos(), c[1] * rad.sin()]);
            mat3_mul(&XYZ_TO_SRGB, mat3_mul(&D50_TO_D65, xyz_d50))
        }
        _ => return None,
    };
    Some((lin[0] as f32, lin[1] as f32, lin[2] as f32))
}

#[inline]
fn in_srgb_gamut(r: f64, g: f64, b: f64) -> bool {
    (0.0..=1.0).contains(&r) && (0.0..=1.0).contains(&g) && (0.0..=1.0).contains(&b)
}

#[inline]
fn delta_e_ok(a: (f64, f64, f64), b: (f64, f64, f64)) -> f64 {
    let dl = a.0 - b.0;
    let da = a.1 - b.1;
    let db = a.2 - b.2;
    (dl * dl + da * da + db * db).sqrt()
}

/// CSS Color 4 perceptual OKLCH chroma-reduction gamut mapping from extended
/// linear sRGB (`scRGB`) to gamma-encoded sRGB in `0.0..=1.0`.
///
/// Colors already inside sRGB (`[0.0, 1.0]^3`) take a zero-iteration fast path.
/// Out-of-gamut P3 / Rec. 2020 / OKLCH colors reduce OKLCH chroma while
/// preserving perceptual lightness and hue.
pub(crate) fn gamut_map_to_srgb_f64(lr: f32, lg: f32, lb: f32) -> (f64, f64, f64) {
    let (r, g, b) = (lr as f64, lg as f64, lb as f64);
    if in_srgb_gamut(r, g, b) {
        return (
            srgb_encode_extended_f64(r).clamp(0.0, 1.0),
            srgb_encode_extended_f64(g).clamp(0.0, 1.0),
            srgb_encode_extended_f64(b).clamp(0.0, 1.0),
        );
    }

    let origin = linear_srgb_to_oklab_f64(r, g, b);
    let l = origin.0;
    if l <= 0.0 {
        return (0.0, 0.0, 0.0);
    }
    if l >= 1.0 {
        return (1.0, 1.0, 1.0);
    }

    const JND: f64 = 0.02;
    const EPSILON: f64 = 1e-4;

    let clip_lin =
        |cr: f64, cg: f64, cb: f64| (cr.clamp(0.0, 1.0), cg.clamp(0.0, 1.0), cb.clamp(0.0, 1.0));
    let encode = |cr: f64, cg: f64, cb: f64| {
        (
            srgb_encode_extended_f64(cr).clamp(0.0, 1.0),
            srgb_encode_extended_f64(cg).clamp(0.0, 1.0),
            srgb_encode_extended_f64(cb).clamp(0.0, 1.0),
        )
    };

    let c_clipped = clip_lin(r, g, b);
    if delta_e_ok(
        origin,
        linear_srgb_to_oklab_f64(c_clipped.0, c_clipped.1, c_clipped.2),
    ) < JND
    {
        return encode(c_clipped.0, c_clipped.1, c_clipped.2);
    }

    let chroma = origin.1.hypot(origin.2);
    if chroma <= EPSILON {
        let (gr, gg, gb) = oklab_to_linear_srgb_f64(l, 0.0, 0.0);
        let (cr, cg, cb) = clip_lin(gr, gg, gb);
        return encode(cr, cg, cb);
    }
    let cos_h = origin.1 / chroma;
    let sin_h = origin.2 / chroma;

    let mut min = 0.0_f64;
    let mut max = chroma;
    let mut min_in_gamut = true;
    let mut best = c_clipped;

    while max - min > EPSILON {
        let mid = 0.5 * (min + max);
        let cand_lab = (l, mid * cos_h, mid * sin_h);
        let (cr, cg, cb) = oklab_to_linear_srgb_f64(cand_lab.0, cand_lab.1, cand_lab.2);
        if min_in_gamut && in_srgb_gamut(cr, cg, cb) {
            min = mid;
            best = (cr, cg, cb);
            continue;
        }
        let clipped = clip_lin(cr, cg, cb);
        let e = delta_e_ok(
            cand_lab,
            linear_srgb_to_oklab_f64(clipped.0, clipped.1, clipped.2),
        );
        if e < JND {
            best = clipped;
            if JND - e < EPSILON {
                return encode(clipped.0, clipped.1, clipped.2);
            }
            min_in_gamut = false;
            min = mid;
        } else {
            max = mid;
        }
    }

    if min_in_gamut {
        let (cr, cg, cb) = oklab_to_linear_srgb_f64(l, min * cos_h, min * sin_h);
        let (cr, cg, cb) = clip_lin(cr, cg, cb);
        encode(cr, cg, cb)
    } else {
        encode(best.0, best.1, best.2)
    }
}

/// sRGB to OKLab (Björn Ottosson's matrices).
pub(crate) fn rgb_to_oklab(c: Rgba) -> (f32, f32, f32) {
    let (l, a, b) = linear_srgb_to_oklab_f64(
        srgb_decode_extended_f64(c.r as f64),
        srgb_decode_extended_f64(c.g as f64),
        srgb_decode_extended_f64(c.b as f64),
    );
    (l as f32, a as f32, b as f32)
}

/// OKLab to sRGB channels in `0..=1` (clamped before the transfer
/// function, used by `Hsla::mix_oklab`).
pub(crate) fn oklab_to_rgb(l: f32, a: f32, b: f32) -> (f32, f32, f32) {
    let (r, g, bl) = oklab_to_linear_srgb_f64(l as f64, a as f64, b as f64);
    (
        linear_to_srgb(r as f32),
        linear_to_srgb(g as f32),
        linear_to_srgb(bl as f32),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn packed(c: impl Into<Color>) -> u32 {
        c.into().to_srgb_u32()
    }

    #[test]
    fn every_packed_color_survives_a_round_trip() {
        // Every 24-bit color through HSLA and back (alpha is a plain
        // division and multiplication; checked on its own below).
        for rgb in 0..=0xff_ffffu32 {
            let c = Color::from_srgb_u32(rgb << 8 | 0xff);
            assert_eq!(packed(Hsla::from(c)), c.to_srgb_u32(), "{c:?}");
        }
        for a in 0..=0xffu32 {
            let c = Color::from_srgb_u32(0x3366_9900 | a);
            assert_eq!(packed(Hsla::from(c)), c.to_srgb_u32());
            assert_eq!(packed(Rgba::from(c)), c.to_srgb_u32());
        }
    }

    #[test]
    fn constructors() {
        assert_eq!(packed(rgb(0x2563eb)), 0x2563_ebff);
        assert_eq!(packed(rgba(0x2563eb80)), 0x2563_eb80);
        assert_eq!(packed(black()), 0x0000_00ff);
        assert_eq!(packed(white()), 0xffff_ffff);
        assert_eq!(packed(transparent_black()), 0);
        assert_eq!(packed(transparent_white()), 0xffff_ff00);
        assert_eq!(packed(opaque_grey(0.5, 1.0)), 0x8080_80ff);
        assert_eq!(packed(red()), 0xff00_00ff);
        assert_eq!(packed(green()), 0x0080_00ff);
        assert_eq!(packed(blue()), 0x0000_ffff);
        assert_eq!(packed(yellow()), 0xffff_00ff);
        assert_eq!(packed(hsl(217.2, 91.2, 59.8)), 0x3b82_f6ff);
        assert_eq!(hsla(2.0, -1.0, 0.5, 1.0), hsla(1.0, 0.0, 0.5, 1.0));
        const C: Hsla = rgb(0xff0000).to_hsla();
        assert_eq!(C, red());
    }

    #[test]
    fn hsla_packs_as_css_hsl_does() {
        for (h, s, l, a) in [
            (0.0, 100.0, 50.0, 1.0),
            (200.0, 50.0, 50.0, 1.0),
            (30.0, 80.0, 60.0, 0.4),
            (222.2, 84.0, 4.9, 1.0),
            (300.0, 76.0, 72.0, 1.0),
            (45.0, 93.0, 47.0, 1.0),
            (160.0, 84.0, 39.0, 0.5),
        ] {
            let css = Color::parse(&format!("hsl({h} {s}% {l}% / {a})")).unwrap();
            assert_eq!(
                packed(hsla(h / 360.0, s / 100.0, l / 100.0, a)),
                css.to_srgb_u32(),
                "{h} {s} {l} {a}"
            );
        }
    }

    /// `opacity` on an `Hsla` packs as the packed alpha scaled by the
    /// factor did before (`Color::with_alpha`, `AdaptiveColor::opacity`):
    /// exactly for opaque colors, and within one alpha step otherwise
    /// (where `alpha · factor` is a half, float rounding may fall either
    /// way).
    #[test]
    fn opacity_packs_as_the_packed_alpha_did() {
        for a in 0..=0xffu32 {
            let c = Color::from_srgb_u32(0x3366_9900 | a);
            for step in 0..=100 {
                let f = step as f32 / 100.0;
                let (now, before) = (Color::from(Hsla::from(c).opacity(f)), c.with_alpha(f));
                let (now_u, before_u) = (now.to_srgb_u32(), before.to_srgb_u32());
                assert_eq!(now_u >> 8, before_u >> 8);
                if a == 0xff {
                    assert_eq!(now_u, before_u, "{f}");
                } else {
                    assert!((now_u & 0xff).abs_diff(before_u & 0xff) <= 1, "{c:?} {f}");
                }
            }
        }
    }

    #[test]
    fn equality_and_hash_follow_the_bits() {
        use std::collections::HashSet;
        let set: HashSet<Hsla> = [red(), red(), blue()].into_iter().collect();
        assert_eq!(set.len(), 2);
        assert!(black() < white());
        // Bitwise: 0 and -0 differ (they pack the same).
        assert_ne!(black(), Hsla { l: -0.0, ..black() });
    }

    #[test]
    fn opacity_alpha_fade() {
        let c = rgb(0x3399ff).to_hsla();
        assert_eq!(c.opacity(0.5).a, 0.5);
        assert_eq!(c.opacity(2.0).a, 1.0);
        assert_eq!(c.alpha(0.25).a, 0.25);
        assert_eq!(packed(c.alpha(0.5)), 0x3399_ff80);
        let mut f = c;
        f.fade_out(0.25);
        assert_eq!(f.a, 0.75);
        assert!(c.alpha(0.0).is_transparent());
        assert!(c.is_opaque());
        assert_eq!(rgb(0x3399ff).opacity(0.5).a, 0.5);
        assert_eq!(rgba(0x3399ffcc).alpha(1.0).a, 1.0);
    }

    #[test]
    fn blend_is_source_over() {
        let base = white();
        assert_eq!(base.blend(red()), red());
        assert_eq!(base.blend(red().alpha(0.0)), base);
        // Half black over white: middle gray, white's alpha.
        assert_eq!(packed(base.blend(black().alpha(0.5))), 0x8080_80ff);
        assert_eq!(
            packed(rgb(0x7c3aed).to_hsla().blend(opaque_grey(0.0, 0.12))),
            0x6d33_d1ff
        );
    }

    #[test]
    fn lightness_saturation_hue() {
        let c = hsl(210.0, 40.0, 50.0);
        assert_eq!(c.lighten(0.2).l, 0.6);
        assert_eq!(c.lighten(1.0).l, 1.0);
        assert_eq!(white().lighten(0.5).l, 1.0);
        assert_eq!(c.darken(0.2).l, 0.4);
        assert_eq!(c.darken(1.0).l, 0.0);
        assert!((c.saturate(0.5).s - 0.6).abs() < 1e-6);
        assert_eq!(hsl(0.0, 80.0, 50.0).saturate(1.0).s, 1.0);
        assert!((c.desaturate(0.5).s - 0.2).abs() < 1e-6);
        assert_eq!(c.grayscale().s, 0.0);
        assert_eq!(packed(red().grayscale()), 0x8080_80ff);
        assert_eq!(packed(red().spin(120.0)), 0x00ff_00ff);
        assert_eq!(packed(red().spin(-120.0)), 0x0000_ffff);
        assert_eq!(packed(red().spin(720.0)), 0xff00_00ff);
        assert_eq!(c.hue(0.5).h, 0.5);
        assert_eq!(c.saturation(2.0).s, 1.0);
        assert_eq!(c.lightness(0.1).l, 0.1);
        assert_eq!(
            c.apply(red()),
            Hsla {
                h: 0.0,
                s: 1.0,
                ..c
            }
        );
    }

    #[test]
    fn invert() {
        assert_eq!(packed(white().invert()), 0x0000_00ff);
        assert_eq!(packed(black().invert_l()), 0xffff_ffff);
        let c = hsl(90.0, 30.0, 20.0);
        assert_eq!(packed(c.invert().invert()), packed(c));
        assert!((c.invert_l().l - 0.8).abs() < 1e-6);
        // The RGB complement: red becomes cyan, #336699 becomes #cc9966.
        assert_eq!(packed(red().invert()), 0x00ff_ffff);
        assert_eq!(
            packed(Hsla::from(Color::from_srgb_u32(0x3366_99ff)).invert()),
            0xcc99_66ff
        );
        assert_eq!(packed(black().invert()), 0xffff_ffff);
    }

    #[test]
    fn mix() {
        let (r, b) = (red(), blue());
        assert_eq!(r.mix(b, 1.0), r);
        assert_eq!(packed(r.mix(b, 0.0)), packed(b));
        // Halfway the short way around: magenta.
        assert_eq!(packed(r.mix(b, 0.5)), 0xff00_ffff);
        assert_eq!(packed(white().mix(black(), 0.5)), 0x8080_80ff);
        assert_eq!(
            packed(white().mix(black().alpha(0.0), 0.5)),
            packed(opaque_grey(0.5, 0.5))
        );
        assert_eq!(packed(r.mix_oklab(b, 1.0)), packed(r));
        assert_eq!(packed(r.mix_oklab(b, 0.0)), packed(b));
        assert_eq!(packed(white().mix_oklab(white(), 0.3)), 0xffff_ffff);
        // CSS: color-mix(in oklab, white, black) is rgb(99 99 99).
        assert_eq!(packed(white().mix_oklab(black(), 0.5)), 0x6363_63ff);
        assert_eq!(
            packed(red().alpha(0.0).mix_oklab(blue().alpha(0.0), 0.5)),
            0
        );
    }

    #[test]
    fn contrast() {
        assert_eq!(white().luminance(), 1.0);
        assert_eq!(black().luminance(), 0.0);
        assert!((white().contrast_ratio(black()) - 21.0).abs() < 1e-4);
        assert_eq!(red().contrast_ratio(red()), 1.0);
        assert_eq!(rgb(0x171717).to_hsla().readable_text(), white());
        assert_eq!(rgb(0xfafafa).to_hsla().readable_text(), black());
        assert_eq!(yellow().readable_text(), black());
    }

    #[test]
    fn hex_and_parsing() {
        assert_eq!(rgb(0xf8fafc).to_hsla().to_hex(), "#F8FAFC");
        assert_eq!(rgba(0xf8fafc80).to_hsla().to_hex(), "#F8FAFC80");
        for hex in ["#F8FAFC", "#3399FFCC", "#000000", "#FFFFFF00"] {
            assert_eq!(Hsla::parse_hex(hex).unwrap().to_hex(), hex);
        }
        assert_eq!(Hsla::parse_hex("f8fafc"), Ok(rgb(0xf8fafc).into()));
        assert_eq!(Hsla::parse_hex("#fff"), Ok(white()));
        assert!(Hsla::parse_hex("red").is_err());
        assert!(Hsla::parse_hex("#12345").is_err());
        assert_eq!("red".parse::<Hsla>(), Ok(red()));
        assert_eq!(
            packed("hsl(200 50% 50%)".parse::<Hsla>().unwrap()),
            0x4095_bfff
        );
        assert_eq!(Rgba::try_from("#2563eb"), Ok(rgb(0x2563eb)));
        assert!("nope".parse::<Rgba>().is_err());
        assert_eq!(format!("{:?}", rgb(0x2563eb)), "rgba(0x2563ebff)");
        assert_eq!(format!("{}", red()), "hsla(0.00, 100.00%, 50.00%, 1.00)");
    }
}

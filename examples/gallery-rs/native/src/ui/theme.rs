//! The gallery's look (as the TSX gallery's `ui.tsx`): a graphite page (or
//! a paper one in light appearance), cards with an inset surface, tabular
//! numbers and one citrus accent. Sizes are for phones: 16 pt gutters,
//! 44 pt touch targets, 15 pt body text.
//!
//! Palette roles, tints, and corner radii are derived directly from the
//! shared W3C DTCG 2025.10 gallery token pack (`examples/nsh-gallery-ui/`)
//! and installed reactively into `nsh_core::element::set_tokens(...)` so
//! `gallery-rs` matches the TSX gallery identically with zero shadow palette.
//! Finishes ([`Finish`]) carry their shadows for both appearances
//! (`.dark(..)` variants: native too).

use std::{
    collections::BTreeMap,
    sync::{Arc, OnceLock},
};

use nsh_core::{
    animation::{Curve, EaseMode},
    element::{
        AdaptiveColor, AdaptiveShadow, BoxShadow, Easing, ResolvedTokens, Rgba, Spring, Styled,
        Timing, Token, dark, effect, percentage, rgba, set_tokens,
    },
    geometry::px,
};
use serde_json::Value;

const BASE_TOKENS_JSON: &str =
    include_str!("../../../../nsh-gallery-ui/gallery.base.tokens.json");
const LIGHT_TOKENS_JSON: &str =
    include_str!("../../../../nsh-gallery-ui/gallery.light.tokens.json");
const DARK_TOKENS_JSON: &str =
    include_str!("../../../../nsh-gallery-ui/gallery.dark.tokens.json");

fn load_dtcg_entries(raw: &str) -> BTreeMap<String, Value> {
    let parsed: Value = serde_json::from_str(raw).expect("valid DTCG 2025.10 gallery tokens");
    parsed
        .as_object()
        .expect("DTCG token document must be a JSON object")
        .iter()
        .filter(|(key, _)| !key.starts_with('$'))
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect()
}

fn dtcg_color_rgba(value: &Value) -> Rgba {
    let obj = value.as_object().expect("DTCG color value must be object");
    let hex = obj
        .get("hex")
        .and_then(Value::as_str)
        .expect("DTCG color value must carry hex");
    let rgb_bits = u32::from_str_radix(hex.trim_start_matches('#'), 16)
        .unwrap_or_else(|err| panic!("invalid DTCG hex {hex}: {err}"));
    let alpha = obj
        .get("alpha")
        .and_then(Value::as_f64)
        .map(|a| (a.clamp(0.0, 1.0) * 255.0).round() as u32)
        .unwrap_or(0xff);
    rgba((rgb_bits << 8) | alpha)
}

fn resolve_dtcg_value<'a>(
    name: &str,
    entries: &'a BTreeMap<String, Value>,
    depth: usize,
) -> (&'a str, &'a Value) {
    assert!(depth < 16, "DTCG alias cycle while resolving `{name}`");
    let entry = entries
        .get(name)
        .unwrap_or_else(|| panic!("missing DTCG token `{name}`"));
    let kind = entry.get("$type").and_then(Value::as_str).unwrap_or("");
    let value = entry
        .get("$value")
        .unwrap_or_else(|| panic!("DTCG token `{name}` missing $value"));
    if let Some(s) = value.as_str()
        && let Some(target) = s.strip_prefix('{').and_then(|rest| rest.strip_suffix('}'))
    {
        return resolve_dtcg_value(target, entries, depth + 1);
    }
    (kind, value)
}

fn build_resolved_tokens(is_dark: bool) -> Arc<ResolvedTokens> {
    let mut entries = load_dtcg_entries(BASE_TOKENS_JSON);
    let overlay = if is_dark {
        DARK_TOKENS_JSON
    } else {
        LIGHT_TOKENS_JSON
    };
    entries.extend(load_dtcg_entries(overlay));

    let mut tokens = ResolvedTokens::new();
    for key in entries.keys() {
        let (kind, value) = resolve_dtcg_value(key, &entries, 0);
        match kind {
            "color" => {
                tokens.insert(key.as_str(), Token::Color(dtcg_color_rgba(value).to_hsla()));
            }
            "number" => {
                if let Some(n) = value.as_f64() {
                    tokens.insert(key.as_str(), Token::Number(n as f32));
                }
            }
            _ => {}
        }
    }
    Arc::new(tokens)
}

/// Returns the cached [`ResolvedTokens`] for the shared W3C DTCG 2025.10
/// gallery token pack in `light` or `dark` mode.
pub(crate) fn resolved_tokens(is_dark: bool) -> Arc<ResolvedTokens> {
    static LIGHT: OnceLock<Arc<ResolvedTokens>> = OnceLock::new();
    static DARK: OnceLock<Arc<ResolvedTokens>> = OnceLock::new();
    let slot = if is_dark { &DARK } else { &LIGHT };
    Arc::clone(slot.get_or_init(|| build_resolved_tokens(is_dark)))
}

/// Installs the shared W3C DTCG 2025.10 gallery tokens onto the surface and
/// updates them reactively whenever the active appearance changes.
pub(crate) fn install_theme_tokens() {
    effect(move || {
        set_tokens(resolved_tokens(dark()));
    });
}

/// `#rrggbb` at opacity `alpha` (CSS's `rgba(r, g, b, alpha)`).
pub(crate) const fn rgb_a(hex: u32, alpha: f32) -> Rgba {
    rgba(hex << 8 | (alpha * 255.0 + 0.5) as u32)
}

/// A color for each appearance: `light`, `dark`.
const fn tone(light: Rgba, dark: Rgba) -> AdaptiveColor {
    AdaptiveColor {
        light: light.to_hsla(),
        dark: dark.to_hsla(),
    }
}

include!(concat!(env!("OUT_DIR"), "/gallery_tokens.rs"));

/// What a mark says: its color and its tint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, nsh_core::element::PropEnum)]
pub(crate) enum Tone {
    /// No meaning: muted.
    #[default]
    Neutral,
    /// The accent.
    Accent,
    /// Information.
    Info,
    /// A warning.
    Warn,
    /// Danger.
    Danger,
    /// Rising.
    Up,
    /// Falling.
    Down,
}

nsh_core::static_reactive!(Tone: Tone);

impl Tone {
    /// Its color (TS `toneColor`).
    pub(crate) const fn color(self) -> AdaptiveColor {
        match self {
            Tone::Neutral => colors::MUTED,
            Tone::Accent => colors::ACCENT,
            Tone::Info => colors::INFO,
            Tone::Warn => colors::WARN,
            Tone::Danger => colors::DANGER,
            Tone::Up => colors::UP,
            Tone::Down => colors::DOWN,
        }
    }

    /// Its tint (TS `toneTint`).
    pub(crate) const fn tint(self) -> AdaptiveColor {
        match self {
            Tone::Neutral => colors::RAISED,
            Tone::Accent => tints::ACCENT,
            Tone::Info => tints::INFO,
            Tone::Warn => tints::WARN,
            Tone::Danger => tints::DANGER,
            Tone::Up => tints::UP,
            Tone::Down => tints::DOWN,
        }
    }
}

/// The monospaced family, for code (API names, identifiers). Figures use
/// the system font with tabular numbers instead.
pub(crate) const MONO: &str = "monospace";

/// The motion every control shares: quick, slightly springy.
pub(crate) mod motion {
    use super::{Curve, EaseMode, Easing, Spring, Timing};

    /// Sinking under the finger and back.
    pub(crate) const PRESS: Spring = Spring {
        stiffness: 520.0,
        damping: 34.0,
        mass: 1.0,
        velocity: None,
        frame_rate: None,
    };
    /// Knobs and indicators settling at their place.
    pub(crate) const SETTLE: Spring = Spring {
        stiffness: 320.0,
        damping: 30.0,
        mass: 1.0,
        velocity: None,
        frame_rate: None,
    };
    /// Content coming in.
    pub(crate) const ENTER: Timing = Timing::new(420.0, Easing::Curve(Curve::Cubic, EaseMode::Out));
}

/// A box shadow outside the box.
const fn drop(y: f32, blur: f32, color: Rgba) -> BoxShadow {
    BoxShadow {
        offset_x: px(0.0),
        offset_y: px(y),
        blur: px(blur),
        spread: px(0.0),
        color: color.to_packed(),
        inset: false,
    }
}

/// A box shadow under the box, pulled in by `spread` (negative): it lifts the
/// surface without hazing around its edge.
const fn lift(y: f32, blur: f32, spread: f32, color: Rgba) -> BoxShadow {
    BoxShadow {
        offset_x: px(0.0),
        offset_y: px(y),
        blur: px(blur),
        spread: px(spread),
        color: color.to_packed(),
        inset: false,
    }
}

/// A box shadow inside the box (`spread`: a rim all around).
const fn inner(y: f32, blur: f32, spread: f32, color: Rgba) -> BoxShadow {
    BoxShadow {
        offset_x: px(0.0),
        offset_y: px(y),
        blur: px(blur),
        spread: px(spread),
        color: color.to_packed(),
        inset: true,
    }
}

const WHITE: u32 = 0xffffff;
const BLACK: u32 = 0x000000;
/// The light theme's shadows: a warm black.
const INK: u32 = 0x14140a;

/// A surface's finish (TS `finish`): a gradient over its color, its
/// shadows, a rim, a blur behind it. Light and depth: gentle top-to-bottom
/// gradients, a highlight along top edges and soft shadows, so cards,
/// controls and buttons read as surfaces.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Finish {
    /// A card.
    Card,
    /// A surface sunk into a card.
    Inset,
    /// A control on a card.
    Raised,
    /// The main action's button ([`colors::LIGHT`]).
    Light,
    /// A citrus button.
    Accent,
    /// A switch's or a slider's track.
    Track,
    /// A knob or handle over a track.
    Knob,
    /// Lit glass: a pill that floats over a track (the selected segment, a
    /// small round button), a specular top, a faint inner edge, a lower rim.
    Pill,
    /// A tinted capsule's rim and highlight (badges).
    Chip,
    /// A bar floating over content: translucent, blurred, rimmed.
    Glass,
    /// A floating panel (menus, the composer): glass, denser for reading.
    Menu,
}

/// What a [`Finish`] sets.
struct Look {
    /// The background color under the gradient.
    fill: Option<AdaptiveColor>,
    /// The gradient's stops, top to bottom (2 or 3), at fractions of the
    /// height.
    stops: &'static [(AdaptiveColor, f32)],
    /// The shadows in light appearance.
    light: &'static [BoxShadow],
    /// The shadows in dark appearance.
    dark: &'static [BoxShadow],
    /// The rim's color (the caller sets its width).
    border: Option<AdaptiveColor>,
    /// The blur behind it.
    backdrop_blur: f32,
}

const fn stop(light: Rgba, dark: Rgba, at: f32) -> (AdaptiveColor, f32) {
    (tone(light, dark), at)
}

use nsh_core::element::rgb;

const CARD: Look = Look {
    fill: None,
    stops: &[
        stop(rgb(0xffffff), rgb(0x1b1c20), 0.0),
        stop(rgb(0xfdfdfc), rgb(0x191a1d), 1.0),
    ],
    light: &[
        inner(1.0, 0.0, 0.0, rgb(WHITE)),
        drop(1.0, 1.0, rgb_a(INK, 0.04)),
        lift(14.0, 32.0, -18.0, rgb_a(INK, 0.2)),
    ],
    dark: &[
        inner(1.0, 0.0, 0.0, rgb_a(WHITE, 0.04)),
        lift(16.0, 36.0, -20.0, rgb_a(BLACK, 0.75)),
    ],
    border: None,
    backdrop_blur: 0.0,
};

const INSET: Look = Look {
    fill: None,
    stops: &[],
    light: &[inner(1.0, 2.0, 0.0, rgb_a(INK, 0.07))],
    dark: &[inner(1.0, 3.0, 0.0, rgb_a(BLACK, 0.55))],
    border: None,
    backdrop_blur: 0.0,
};

const RAISED: Look = Look {
    fill: None,
    stops: &[
        stop(rgb(0xffffff), rgb(0x2b2d32), 0.0),
        stop(rgb(0xf6f6f2), rgb(0x24262a), 1.0),
    ],
    light: &[
        inner(1.0, 0.0, 0.0, rgb(WHITE)),
        drop(1.0, 1.0, rgb_a(INK, 0.06)),
        lift(5.0, 12.0, -6.0, rgb_a(INK, 0.18)),
    ],
    dark: &[
        inner(1.0, 0.0, 0.0, rgb_a(WHITE, 0.07)),
        drop(1.0, 1.0, rgb_a(BLACK, 0.4)),
        lift(6.0, 14.0, -7.0, rgb_a(BLACK, 0.7)),
    ],
    border: None,
    backdrop_blur: 0.0,
};

const LIGHT: Look = Look {
    fill: None,
    stops: &[
        stop(rgb(0x2e3035), rgb(0xfbfbfc), 0.0),
        stop(rgb(0x1b1c20), rgb(0xe3e5e8), 1.0),
    ],
    light: &[
        inner(1.0, 0.0, 0.0, rgb_a(WHITE, 0.16)),
        drop(1.0, 1.0, rgb_a(INK, 0.2)),
        lift(7.0, 14.0, -7.0, rgb_a(INK, 0.5)),
    ],
    dark: &[
        inner(1.0, 0.0, 0.0, rgb(WHITE)),
        drop(1.0, 1.0, rgb_a(BLACK, 0.4)),
        lift(8.0, 18.0, -8.0, rgb_a(BLACK, 0.75)),
    ],
    border: None,
    backdrop_blur: 0.0,
};

const ACCENT: Look = Look {
    fill: None,
    stops: &[
        stop(rgb(0xd6f78a), rgb(0xd6f78a), 0.0),
        stop(rgb(0xc1ea5c), rgb(0xc1ea5c), 1.0),
    ],
    light: &[
        inner(1.0, 0.0, 0.0, rgb_a(WHITE, 0.6)),
        drop(1.0, 1.0, rgb_a(0x506e0a, 0.2)),
        lift(7.0, 14.0, -7.0, rgb_a(0x6e9614, 0.55)),
    ],
    dark: &[
        inner(1.0, 0.0, 0.0, rgb_a(WHITE, 0.55)),
        drop(1.0, 1.0, rgb_a(BLACK, 0.4)),
        lift(8.0, 20.0, -9.0, rgb_a(0xc8f26d, 0.4)),
    ],
    border: None,
    backdrop_blur: 0.0,
};

const TRACK: Look = Look {
    fill: None,
    stops: &[],
    light: &[inner(1.0, 2.0, 0.0, rgb_a(INK, 0.08))],
    dark: &[inner(1.0, 2.0, 0.0, rgb_a(BLACK, 0.5))],
    border: None,
    backdrop_blur: 0.0,
};

const KNOB: Look = Look {
    fill: None,
    stops: &[],
    light: &[
        inner(1.0, 0.0, 0.0, rgb(WHITE)),
        drop(1.0, 4.0, rgb_a(INK, 0.28)),
    ],
    dark: &[
        inner(1.0, 0.0, 0.0, rgb_a(WHITE, 0.35)),
        drop(2.0, 6.0, rgb_a(BLACK, 0.45)),
    ],
    border: None,
    backdrop_blur: 0.0,
};

const PILL: Look = Look {
    fill: Some(tone(rgb(0xffffff), rgb(0x2b2d32))),
    stops: &[
        stop(rgb(0xffffff), rgb(0x2f3136), 0.0),
        stop(rgb(0xf6f6f2), rgb(0x2a2c30), 1.0),
    ],
    light: &[
        inner(1.0, 0.0, 0.0, rgb(WHITE)),
        drop(1.0, 1.0, rgb_a(INK, 0.06)),
        lift(5.0, 12.0, -6.0, rgb_a(INK, 0.18)),
    ],
    dark: &[
        inner(1.0, 0.0, 0.0, rgb_a(WHITE, 0.08)),
        drop(1.0, 1.0, rgb_a(BLACK, 0.4)),
        lift(6.0, 14.0, -7.0, rgb_a(BLACK, 0.7)),
    ],
    border: Some(tone(rgb_a(INK, 0.14), rgb_a(WHITE, 0.08))),
    backdrop_blur: 0.0,
};

const CHIP: Look = Look {
    fill: None,
    stops: &[],
    light: &[
        inner(1.0, 0.0, 0.0, rgb_a(WHITE, 0.65)),
        inner(-1.0, 0.0, 0.0, rgb_a(INK, 0.04)),
    ],
    dark: &[
        inner(1.0, 0.0, 0.0, rgb_a(WHITE, 0.07)),
        inner(-1.0, 0.0, 0.0, rgb_a(BLACK, 0.18)),
    ],
    border: None,
    backdrop_blur: 0.0,
};

const GLASS: Look = Look {
    fill: Some(tone(rgb_a(0xfafaf8, 0.66), rgb_a(0x16171a, 0.62))),
    stops: &[
        stop(rgb_a(WHITE, 0.7), rgb_a(WHITE, 0.06), 0.0),
        stop(rgb_a(WHITE, 0.0), rgb_a(WHITE, 0.0), 0.6),
    ],
    light: &[
        inner(1.0, 0.0, 0.0, rgb_a(WHITE, 0.9)),
        drop(-6.0, 20.0, rgb_a(INK, 0.06)),
    ],
    dark: &[
        inner(1.0, 0.0, 0.0, rgb_a(WHITE, 0.09)),
        drop(-8.0, 24.0, rgb_a(BLACK, 0.28)),
    ],
    border: Some(tone(rgb_a(INK, 0.07), rgb_a(WHITE, 0.07))),
    backdrop_blur: 20.0,
};

const MENU: Look = Look {
    fill: Some(tone(rgb_a(WHITE, 0.84), rgb_a(0x1e2024, 0.82))),
    stops: &[
        stop(rgb_a(WHITE, 0.8), rgb_a(WHITE, 0.07), 0.0),
        stop(rgb_a(WHITE, 0.2), rgb_a(WHITE, 0.015), 0.4),
        stop(rgb_a(WHITE, 0.0), rgb_a(WHITE, 0.0), 1.0),
    ],
    light: &[
        inner(1.0, 0.0, 0.0, rgb(WHITE)),
        inner(-1.0, 0.0, 0.0, rgb_a(INK, 0.05)),
        drop(12.0, 32.0, rgb_a(INK, 0.12)),
    ],
    dark: &[
        inner(1.0, 0.0, 0.0, rgb_a(WHITE, 0.11)),
        inner(-1.0, 0.0, 0.0, rgb_a(BLACK, 0.25)),
        drop(12.0, 32.0, rgb_a(BLACK, 0.42)),
    ],
    border: Some(tone(rgb_a(INK, 0.08), rgb_a(WHITE, 0.08))),
    backdrop_blur: 24.0,
};

impl Finish {
    fn look(self) -> &'static Look {
        match self {
            Finish::Card => &CARD,
            Finish::Inset => &INSET,
            Finish::Raised => &RAISED,
            Finish::Light => &LIGHT,
            Finish::Accent => &ACCENT,
            Finish::Track => &TRACK,
            Finish::Knob => &KNOB,
            Finish::Pill => &PILL,
            Finish::Chip => &CHIP,
            Finish::Glass => &GLASS,
            Finish::Menu => &MENU,
        }
    }

    /// Its shadows in light and in dark appearance (to add layers of one's
    /// own: [`Finished::adaptive_shadow`]).
    pub(crate) fn shadows(self) -> (&'static [BoxShadow], &'static [BoxShadow]) {
        let look = self.look();
        (look.light, look.dark)
    }

    /// Its rim's color, for the finishes that have one (pill, glass, menu).
    pub(crate) fn border_color(self) -> Option<AdaptiveColor> {
        self.look().border
    }
}

/// Styling with the gallery's [`Finish`]es; every [`Styled`] element has it.
pub(crate) trait Finished: Styled + Sized {
    /// The whole finish: its color and gradient, shadows, rim color and
    /// backdrop blur (TS `...finish.card`).
    fn finish(self, finish: Finish) -> Self {
        let look = finish.look();
        let mut this = self.finish_fill(finish).finish_shadow(finish);
        if let Some(border) = look.border {
            this = this.border_color(border);
        }
        if look.backdrop_blur > 0.0 {
            this = this.backdrop_blur(look.backdrop_blur);
        }
        this
    }

    /// Its background color and gradient only (TS
    /// `finish.card.backgroundImage`).
    fn finish_fill(self, finish: Finish) -> Self {
        let look = finish.look();
        let mut this = self;
        if let Some(fill) = look.fill {
            this = this.bg(fill);
        }
        match look.stops {
            [(from, from_at), rest @ ..] if !rest.is_empty() => {
                this = this
                    .bg_linear_to_b()
                    .gradient_from(*from)
                    .gradient_from_position(percentage(*from_at));
                if let [(via, via_at), _] = rest {
                    this = this
                        .gradient_via(*via)
                        .gradient_via_position(percentage(*via_at));
                }
                let (to, to_at) = rest[rest.len() - 1];
                this.gradient_to(to).gradient_to_position(percentage(to_at))
            }
            _ => this,
        }
    }

    /// Its shadows only (TS `finish.card.boxShadow`).
    fn finish_shadow(self, finish: Finish) -> Self {
        let (light, dark) = finish.shadows();
        self.adaptive_shadow(AdaptiveShadow::new(
            light.iter().copied(),
            dark.iter().copied(),
        ))
    }
}

impl<T: Styled + Sized> Finished for T {}

/// A shadow layer inside the box, for [`Styled::adaptive_shadow`].
pub(crate) const fn inset_shadow(y: f32, blur: f32, color: Rgba) -> BoxShadow {
    inner(y, blur, 0.0, color)
}

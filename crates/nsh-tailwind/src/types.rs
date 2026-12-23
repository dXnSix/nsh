//! Pure value types shared by styles, effects, and Tailwind utilities:
//! [`Spring`], [`PointerEvents`], [`ResizeMode`], [`AnimationProp`],
//! [`NodeId`], and [`lerp_color`].

use crate::{
    geometry::{Bounds, Point, Points, Size},
    style::{Color, ObjectPosition},
};

/// Identifier of an animation node, assigned by JS.
pub type NodeId = u32;

/// Which areas a path fills (`fill` / `clip`'s rule).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum FillRule {
    /// `nonzero`.
    #[default]
    NonZero,
    /// `evenodd`.
    EvenOdd,
}

/// A view property that an animation node can drive.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AnimationProp {
    /// `opacity`, 0..1.
    Opacity,
    /// `backgroundColor`, from a color interpolation.
    BackgroundColor,
    /// `borderColor`: the color of every side.
    BorderColor,
    /// `color` of a text: the whole text takes it.
    Color,
    /// The value of entry `n` of the view's `transform` list (translations
    /// in points, rotations and skews in degrees).
    Transform(u8),
    /// Animated value slot `n` of a canvas drawing, or of a shader's layer:
    /// the canvas or the shader draws again with it (a number or a color).
    CanvasArg(u16),
    /// `top` of a `position: sticky` view: how far from the viewport's
    /// start of a vertical scroll view it sticks. The core hands it to the
    /// scroll view's sticky cells, never to the view's bindings.
    StickyTop,
    /// `left`: the same in a horizontal scroll view.
    StickyLeft,
    /// Animated prop slot `n` of a registered native component: the platform
    /// hands the value to the component under the slot's name, a number or
    /// a color.
    ComponentSlot(u16),
}

impl AnimationProp {
    /// Parses a style key (transform entries are addressed by position).
    pub fn from_name(name: &str) -> Option<AnimationProp> {
        Some(match name {
            "opacity" => AnimationProp::Opacity,
            "backgroundColor" => AnimationProp::BackgroundColor,
            "borderColor" => AnimationProp::BorderColor,
            "color" => AnimationProp::Color,
            "top" => AnimationProp::StickyTop,
            "left" => AnimationProp::StickyLeft,
            _ => return None,
        })
    }
}

/// Which touches a view and its children receive (`pointerEvents`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PointerEvents {
    /// The view and its children receive touches (default).
    #[default]
    Auto,
    /// Neither the view nor its children receive touches.
    None,
    /// Only the children receive touches; the view itself is transparent to them.
    BoxNone,
    /// Only the view receives touches, never its children.
    BoxOnly,
}

/// How an image fits its box.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ResizeMode {
    /// Fill the box, cropping (default).
    #[default]
    Cover,
    /// Fit inside the box, letterboxing.
    Contain,
    /// Stretch to the box.
    Stretch,
    /// Center at natural size, cropped where larger than the box (CSS's
    /// `object-fit: none`).
    Center,
    /// Center at natural size, shrunk to fit the box where larger (CSS's
    /// `object-fit: scale-down`, React Native's `center`).
    ScaleDown,
}

impl ResizeMode {
    /// Where content of `natural` size goes in a box of `size`: scaled as
    /// the mode scales it (`Center` keeps the natural size, as CSS's
    /// `none`; `ScaleDown` shrinks content larger than the box, as CSS's
    /// `scale-down`), then placed at `position`. The rectangle
    /// may reach outside the box (a covering image), which crops it.
    /// Content without a size fills the box.
    pub fn fit(
        self,
        natural: Size<Points>,
        size: Size<Points>,
        position: ObjectPosition,
    ) -> Bounds<Points> {
        let (nw, nh) = (natural.width.0, natural.height.0);
        if nw <= 0.0 || nh <= 0.0 || self == ResizeMode::Stretch {
            return Bounds {
                origin: Point::default(),
                size,
            };
        }
        let contain = (size.width.0 / nw).min(size.height.0 / nh);
        let scale = match self {
            ResizeMode::Cover => (size.width.0 / nw).max(size.height.0 / nh),
            ResizeMode::Contain => contain,
            ResizeMode::Center => 1.0,
            ResizeMode::ScaleDown => contain.min(1.0),
            ResizeMode::Stretch => 1.0,
        };
        let content = Size {
            width: Points(nw * scale),
            height: Points(nh * scale),
        };
        Bounds {
            origin: position.place(size, content),
            size: content,
        }
    }
}

/// How a spring animation moves (damped harmonic oscillator physics).
///
/// ```
/// use nsh_tailwind::Spring;
///
/// // `gpui-component`'s `spring_move`: a 280 ms response, a little springy.
/// let spring = Spring::new(280.0).damping_ratio(0.85);
/// assert!((spring.settle_ms() - 362.2).abs() < 0.1);
/// // Material 3 Expressive's fast spatial spring.
/// let spring = Spring::from_stiffness(800.0).damping_ratio(0.6);
/// assert!((spring.settle_ms() - 407.0).abs() < 0.1);
/// ```
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Spring {
    /// Stiffness `k`.
    pub stiffness: f32,
    /// Damping coefficient `c` (not a ratio: the ratio is `c / (2 √(k m))`,
    /// [`Spring::damping_ratio`] sets it).
    pub damping: f32,
    /// Mass `m`.
    pub mass: f32,
    /// The velocity it starts with (per second); `None` keeps the current
    /// one.
    pub velocity: Option<f32>,
    /// The highest frame rate it needs, in Hz (TS's `frameRate`); `None`:
    /// the screen's highest.
    pub frame_rate: Option<f32>,
}

impl Default for Spring {
    fn default() -> Self {
        Self {
            stiffness: 170.0,
            damping: 26.0,
            mass: 1.0,
            velocity: None,
            frame_rate: None,
        }
    }
}

impl Spring {
    /// `gpui-base`'s `Spring::new(response)`: a mass of 1 that would swing
    /// once in `response_ms` undamped, critically damped (no overshoot).
    /// The response is the scale the motion is felt at, not when it stops
    /// ([`Spring::settle_ms`]).
    pub fn new(response_ms: f32) -> Self {
        let omega = std::f32::consts::TAU / (response_ms / 1000.0);
        Self {
            stiffness: omega * omega,
            damping: 2.0 * omega,
            mass: 1.0,
            velocity: None,
            frame_rate: None,
        }
    }

    /// A mass of 1 on a spring of `stiffness`, critically damped: a design
    /// system's stiffness token, its damping ratio set with
    /// [`Spring::damping_ratio`].
    pub fn from_stiffness(stiffness: f32) -> Self {
        Self {
            stiffness,
            damping: 2.0 * stiffness.max(0.0).sqrt(),
            mass: 1.0,
            velocity: None,
            frame_rate: None,
        }
    }

    /// Damped at `ratio` (`gpui-base`'s `with_damping`): 1 does not
    /// overshoot, below 1 it passes its target and comes back, above 1 it
    /// approaches slowly. Sets [`Spring::damping`] from the stiffness and
    /// mass it has, so set those first.
    pub fn damping_ratio(mut self, ratio: f32) -> Self {
        self.damping = 2.0 * ratio * (self.stiffness * self.mass).max(0.0).sqrt();
        self
    }

    /// How far it has gone, from 0 to 1, `ms` milliseconds after it was
    /// released at rest: the damped oscillator's closed form, past 1 when
    /// it is underdamped. A spring that never settles (no damping, or a
    /// stiffness or mass that is not positive) is at 1 at once.
    pub fn progress(self, ms: f32) -> f32 {
        let Some((zeta, omega)) = self.oscillator() else {
            return 1.0;
        };
        if ms <= 0.0 {
            return 0.0;
        }
        let t = ms / 1000.0;
        if (zeta - 1.0).abs() < CRITICAL {
            return 1.0 - (1.0 + omega * t) * (-omega * t).exp();
        }
        if zeta < 1.0 {
            let decay = zeta * omega;
            let wd = omega * (1.0 - zeta * zeta).sqrt();
            return 1.0 - (-decay * t).exp() * ((wd * t).cos() + decay / wd * (wd * t).sin());
        }
        let root = omega * (zeta * zeta - 1.0).sqrt();
        let (slow, fast) = (zeta * omega - root, zeta * omega + root);
        1.0 - (fast * (-slow * t).exp() - slow * (-fast * t).exp()) / (fast - slow)
    }

    /// How long it takes, in milliseconds, released at rest, to stay within
    /// a thousandth of its travel: how long a layout animation on it lasts.
    /// 0 for a spring that never settles.
    pub fn settle_ms(self) -> f32 {
        let Some((zeta, omega)) = self.oscillator() else {
            return 0.0;
        };
        let seconds = if (zeta - 1.0).abs() < CRITICAL {
            // (1 + ω t) e^(-ω t) falls to 1/1000 at ω t = 9.233.
            9.233 / omega
        } else if zeta < 1.0 {
            SETTLE / (zeta * omega)
        } else {
            // The slow root's term, whose weight is above 1, outlasts the fast one's.
            let root = (zeta * zeta - 1.0).sqrt();
            let weight = (zeta + root) / (2.0 * root);
            (SETTLE + weight.ln()) / (omega * (zeta - root))
        };
        seconds * 1000.0
    }

    /// The damping ratio and the natural angular frequency (radians per
    /// second); `None` when it never settles.
    fn oscillator(self) -> Option<(f32, f32)> {
        let Spring {
            stiffness,
            damping,
            mass,
            ..
        } = self;
        if !(stiffness > 0.0 && mass > 0.0 && damping > 0.0)
            || !(stiffness.is_finite() && mass.is_finite() && damping.is_finite())
        {
            return None;
        }
        let zeta = damping / (2.0 * (stiffness * mass).sqrt());
        Some((zeta, (stiffness / mass).sqrt()))
    }

    /// Needing at most `hz` frames per second (a small, slow spring: 60).
    pub const fn frame_rate(mut self, hz: f32) -> Self {
        self.frame_rate = Some(hz);
        self
    }
}

/// ln(1000): a decay of e^(-x) falls to a thousandth at this x.
const SETTLE: f32 = 6.907_755;

/// How close to 1 a damping ratio is taken as critical, where the
/// underdamped and overdamped forms divide by almost 0.
const CRITICAL: f32 = 1e-3;

/// Interpolates colors in premultiplied RGBA, as CSS does, so that
/// transparent ends do not pass through black.
#[doc(hidden)]
pub fn lerp_color(a: Color, b: Color, t: f32) -> Color {
    if a == b {
        return a;
    }
    let t = t.clamp(0.0, 1.0);
    let parts = |c: Color| {
        let (r, g, b, a) = c.to_f64();
        let a = a as f32;
        [r as f32 * a, g as f32 * a, b as f32 * a, a]
    };
    let (pa, pb) = (parts(a), parts(b));
    let p: [f32; 4] = std::array::from_fn(|i| pa[i] + (pb[i] - pa[i]) * t);
    let alpha = p[3];
    if alpha <= 0.0 {
        return Color::TRANSPARENT;
    }
    let channel = |v: f32| (v * 255.0).round().clamp(0.0, 255.0) as u8;
    Color::rgba(
        channel(p[0] / alpha),
        channel(p[1] / alpha),
        channel(p[2] / alpha),
        channel(alpha),
    )
}

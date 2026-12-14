//! Units and geometry, typed as GPUI's `gpui::geometry`: a length is
//! [`Points`] (GPUI's `Pixels`), [`Rems`], a [`Percentage`] (a fraction:
//! `0.5` is 50%) or one of the lengths styles give
//! ([`AbsoluteLength`], [`DefiniteLength`], [`Length`]); an angle is
//! [`Radians`]; shapes are generic over their unit ([`Point`], [`Size`],
//! [`Bounds`], [`Edges`], [`Corners`]). Public API takes and returns these,
//! never a bare `f32` for a length, an angle or a fraction (held by the
//! `unit_types` test; docs/dev/geometry.md).
//!
//! NSH lays out in points; [`DevicePixels`] and [`ScaledPixels`] exist
//! only where a platform draws or reports pixels. Conversions happen at
//! the boundaries: taffy here, the platforms where they hand values to
//! their toolkits, `nsh-js` where it decodes JS numbers.

pub use nsh_tailwind::geometry::{
    AbsoluteLength, Along, Axis, Bounds, Corners, DefiniteLength, DevicePixels, Edges, Half,
    IsZero, Length, Percentage, Point, Points, REM_SIZE, Radians, Rems, ScaledPixels, Size, auto,
    bounds, deg, grad, percentage, point, px, radians, relative, rems, size, turn,
};
pub(crate) use nsh_tailwind::geometry::{rect, size_pt};

#[cfg(test)]
mod unit_scan;
#[cfg(test)]
mod unit_types;

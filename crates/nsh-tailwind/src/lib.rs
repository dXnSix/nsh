//! Pure-Rust CSS, Tailwind v4, design tokens, colors, geometry, and style
//! engine for nsh.
//!
//! This leaf crate has zero dependency on `nsh-core`, `tokio`, or any platform
//! backend, allowing tools and pure C-ABI plugins (such as design inspectors
//! and language servers) to parse Tailwind classes, resolve design tokens,
//! convert wide-gamut CSS Color 4 values, and evaluate styles directly.

pub mod color;
#[doc(hidden)]
pub mod css;
mod css_named;
pub mod effects;
pub mod geometry;
#[doc(hidden)]
pub mod grid;
#[doc(hidden)]
pub mod lru;
pub mod shape;
pub mod style;
pub mod tailwind;
pub mod theme_values;
pub mod token_info;
pub mod token_keys;
pub mod tokens;
pub mod transform;
pub mod types;

/// Whether this build carries TypeScript declaration metadata for style
/// properties (`STYLE_TYPES`, `OBJECT_STYLE_TYPES`).
#[doc(hidden)]
pub const DECLARATIONS: bool = cfg!(any(test, feature = "declarations"));

/// Canonical JSON value type used by resolved tokens and style serialization.
pub use serde_json::Value as JsonValue;

pub use crate::{
    color::{
        ColorParseError, Hsla, Rgba, black, blue, green, hsl, hsla, opaque_grey, red, rgb, rgba,
        transparent_black, transparent_white, white, yellow,
    },
    effects::{
        BackdropMaterial, BlendMode, BoxShadow, ClipInset, ClipPath, ColorStop, Cursor, Effects,
        Filter, Glass, GlassEffect, Gradient, GradientKind, GradientSize, KeyframeAnimation,
        Keyframes, MacOsBackdrop, MacOsBackdropBlending, MacOsBackdropMaterial, MacOsBackdropState,
        Outline, Transition, TransitionProps, WindowsBackdrop, WindowsBackdropMaterial,
        blur_radius, compose_color_matrices,
    },
    geometry::{
        AbsoluteLength, Along, Axis, Bounds, Corners, DefiniteLength, DevicePixels, Edges, Half,
        IsZero, Length, Percentage, Point, Points, REM_SIZE, Radians, Rems, ScaledPixels, Size,
        auto, bounds, deg, grad, percentage, point, px, radians, relative, rems, size, turn,
    },
    style::{
        BorderStyle, Borders, Color, CornerRadii, DecorationDashes, DecorationStyle, Display,
        EllipsizeMode, EnvVar, FamilyName, FontFamily, FontFeatureSettings, FontSmoothing,
        FontVariant, FontVariationSettings, GridTemplateValue, ImageRendering, LineHeight,
        ObjectPosition, PaintStyle, PositionAxis, PropertyValue, Style, StyleDecl, StyleError,
        StyleKey, StylePatch, StyleValue, SvgPaint, TextAlign, TextBoxEdge, TextBoxTrim,
        TextDecoration, TextShadow, TextStyle, TextTransform, TransformOrigin, TransformProperty,
        VerticalAlign, ViewStyle, css_font_families, decoration_strokes, font_families,
        for_each_font_family,
    },
    theme_values::{Blur, BlurKind, Border, TransitionToken, Typography, token_ts_type},
    token_info::TokenInfo,
    token_keys::{TokenError, TokenKey, TokenValue},
    tokens::{CubicBezier, FONT_MONO, FONT_SANS, ResolvedTokens, Token, TokenKind, Tokens},
    transform::{
        Decomposed, MAX_TRANSFORMS, Matrix, Transform, TransformKind, TransformOp, translation,
    },
    types::{AnimationProp, FillRule, NodeId, PointerEvents, ResizeMode, Spring, lerp_color},
};

//! Gradient tokens from TSX: a resolved `gradient` token, `token()` giving it
//! as an object of its members, and its class `bg-*` drawing it.

use std::sync::Arc;

use nsh_core::{
    Gradient, GradientKind, GradientSize, MountBatch, MountItem,
    element::{ResolvedTokens, Token},
    geometry::{Percentage, deg},
};
use nsh_engine::Environment;

use crate::components::{shows, start_with_tokens, until};

const APP: &str = r##"import { mount, Text, token, View } from "nsh";

const shown = (name: string) => {
  const g = token(name);
  return g === undefined ? "undefined" : `${g.type} ${g.angle} ${g.stops.map((s) => s.color).join(",")}`;
};

mount(() => (
  <View>
    <Text>{`hero ${shown("hero")}`}</Text>
    <Text>{`brand ${shown("brand")}`}</Text>
    <View class="h-4 bg-hero" />
    <View class="h-4 bg-brand" />
  </View>
));
"##;

fn linear(angle_deg: f32, a: u32, b: u32) -> Gradient {
    Gradient {
        kind: GradientKind::Linear {
            angle: deg(angle_deg),
        },
        stops: vec![
            nsh_core::Hsla::from(nsh_core::color::rgb(a)).into(),
            nsh_core::Hsla::from(nsh_core::color::rgb(b)).into(),
        ],
        repeating: false,
    }
}

fn radial(a: u32, b: u32) -> Gradient {
    Gradient {
        kind: GradientKind::Radial {
            circle: false,
            size: GradientSize::FarthestCorner,
            x: Percentage(0.5),
            y: Percentage(0.5),
        },
        stops: vec![
            nsh_core::Hsla::from(nsh_core::color::rgb(a)).into(),
            nsh_core::Hsla::from(nsh_core::color::rgb(b)).into(),
        ],
        repeating: false,
    }
}

/// The gradients the batches gave views as backgrounds, in order.
fn images(batches: &[MountBatch]) -> Vec<String> {
    batches
        .iter()
        .flat_map(|b| &b.items)
        .filter_map(|i| match i {
            MountItem::ViewStyle { style, .. } => style
                .effects
                .as_ref()
                .filter(|e| !e.background_images.is_empty())
                .map(|e| {
                    e.background_images
                        .iter()
                        .map(Gradient::css)
                        .collect::<Vec<_>>()
                        .join(", ")
                }),
            _ => None,
        })
        .collect()
}

#[test]
fn a_gradient_token_is_read_and_drawn_in_the_context_picked() {
    for (mode, hero_colors, brand_colors, hero_text, brand_text, hero_css, brand_css) in [
        (
            "light",
            (0x7c3aed, 0xdb2777),
            (0x00ff00, 0x000000),
            "hero linear 135 #7c3aed,#db2777",
            "brand linear 90 #00ff00,#000000",
            "linear-gradient(135deg, #7c3aedff, #db2777ff)",
            "linear-gradient(90deg, #00ff00ff, #000000ff)",
        ),
        (
            "dark",
            (0xa78bfa, 0xf472b6),
            (0x004400, 0x000000),
            "hero linear 135 #a78bfa,#f472b6",
            "brand linear 90 #004400,#000000",
            "linear-gradient(135deg, #a78bfaff, #f472b6ff)",
            "linear-gradient(90deg, #004400ff, #000000ff)",
        ),
    ] {
        let mut initial = ResolvedTokens::new();
        initial.insert(
            "hero",
            Token::Gradient(linear(135.0, hero_colors.0, hero_colors.1)),
        );
        initial.insert(
            "brand",
            Token::Gradient(linear(90.0, brand_colors.0, brand_colors.1)),
        );
        let (engine, rx) = start_with_tokens(APP, Environment::default(), None, Arc::new(initial));
        let batches = until(&rx, |b| shows(b, hero_text));
        assert!(
            batches.iter().any(|b| shows(b, hero_text)),
            "{mode}: {batches:?}"
        );
        assert!(
            batches.iter().any(|b| shows(b, brand_text)),
            "{mode}: {batches:?}"
        );
        assert_eq!(images(&batches), [hero_css, brand_css], "{mode}");

        // Replacing tokens updates what read the token and class; missing token becomes undefined.
        let mut next = ResolvedTokens::new();
        next.insert("hero", Token::Gradient(radial(0xffffff, 0x000000)));
        engine.control().set_tokens(Arc::new(next));
        let batches = until(&rx, |b| shows(b, "hero radial undefined #ffffff,#000000"));
        assert!(
            batches
                .iter()
                .any(|b| shows(b, "hero radial undefined #ffffff,#000000")),
            "{mode}: {batches:?}"
        );
        assert!(
            batches.iter().any(|b| shows(b, "brand undefined")),
            "{mode}: {batches:?}"
        );
        let radial_css =
            "radial-gradient(ellipse farthest-corner at 50% 50%, #ffffffff, #000000ff)";
        assert_eq!(images(&batches), [radial_css], "{mode}");
    }
}

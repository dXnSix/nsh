//! Deterministic 2ms Set-of-Mark (SoM) SVG layout wireframe renderer for
//! one-shot agent [`crate::failure_packet::FailurePacket`] diagnostics.
//!
//! Renders a lightweight structural blueprint directly from settled
//! [`LayoutNode`] geometry without invoking any platform rasterizer:
//! - Visible layout boxes are drawn in tree order (capped at [`MAX_SVG_NODES`]).
//! - Interactive or named nodes (`test_id`, inputs, scroll views, text labels)
//!   receive numbered Set-of-Mark badges (`[1]`, `[2]`, …).
//! - An optional `target_box` is highlighted in green (`#22c55e`).
//! - An optional `covering_box` (for `Covered` failures) is highlighted in red
//!   (`#ef4444`).

use std::fmt::Write as _;

use nsh_core::ViewKind;

use crate::{failure_packet::PacketRect, screen::LayoutNode};

/// Maximum number of layout boxes rendered into a single wireframe SVG so
/// rendering completes in under 2 ms and stays compact for agent inspection.
pub const MAX_SVG_NODES: usize = 200;

/// Options controlling Set-of-Mark wireframe SVG rendering.
#[derive(Debug, Clone, Default)]
pub struct WireframeOptions {
    /// Viewport width in points (inferred from root bounds when zero).
    pub width: f32,
    /// Viewport height in points (inferred from root bounds when zero).
    pub height: f32,
    /// Target element rectangle highlighted in green when present.
    pub target_box: Option<PacketRect>,
    /// Covering element rectangle highlighted in red (`Covered` failure) when present.
    pub covering_box: Option<PacketRect>,
    /// Optional human-readable selector label for the target box.
    pub target_label: Option<String>,
    /// Optional human-readable label for the covering box.
    pub covering_label: Option<String>,
}

/// Renders a deterministic Set-of-Mark SVG layout blueprint from `nodes`.
pub fn render_wireframe_svg(nodes: &[LayoutNode], options: &WireframeOptions) -> String {
    let (vw, vh) = resolve_viewport(nodes, options.width, options.height);
    let mut svg = String::with_capacity(4096);
    let _ = writeln!(
        svg,
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {vw:.1} {vh:.1}" width="{vw:.0}" height="{vh:.0}" font-family="monospace" font-size="10">"#
    );
    let _ = writeln!(
        svg,
        r##"  <rect x="0" y="0" width="{vw:.1}" height="{vh:.1}" fill="#0f172a"/>"##
    );

    let mut mark_index = 0usize;
    for node in nodes.iter().filter(|n| !n.hidden).take(MAX_SVG_NODES) {
        let x = node.bounds.origin.x.0;
        let y = node.bounds.origin.y.0;
        let w = node.bounds.size.width.0.max(0.0);
        let h = node.bounds.size.height.0.max(0.0);
        if w <= 0.0 && h <= 0.0 {
            continue;
        }
        let (stroke, fill) = match node.kind {
            ViewKind::Text => ("#94a3b8", "rgba(148,163,184,0.08)"),
            ViewKind::Input => ("#38bdf8", "rgba(56,189,248,0.12)"),
            ViewKind::Scroll => ("#a78bfa", "rgba(167,139,250,0.06)"),
            _ => ("#475569", "rgba(71,85,105,0.08)"),
        };
        let label = node
            .test_id
            .as_deref()
            .or_else(|| node.text.as_ref().map(|t| t.text.text.as_str()));
        let show_mark = label.is_some() || matches!(node.kind, ViewKind::Input | ViewKind::Scroll);

        let id_attr = node
            .test_id
            .as_deref()
            .map(|id| format!(r#" data-test-id="{}""#, escape_xml(id)))
            .unwrap_or_default();
        let _ = writeln!(
            svg,
            r#"  <rect data-node-id="{}" data-kind="{:?}"{id_attr} x="{x:.1}" y="{y:.1}" width="{w:.1}" height="{h:.1}" fill="{fill}" stroke="{stroke}" stroke-width="1"/>"#,
            node.id, node.kind
        );

        if show_mark {
            mark_index += 1;
            let badge = format!("[{mark_index}]");
            let caption = match label {
                Some(text) => {
                    let short = truncate_label(text, 24);
                    format!("{badge} {}", escape_xml(&short))
                }
                None => badge.clone(),
            };
            let tx = (x + 3.0).clamp(2.0, (vw - 20.0).max(2.0));
            let ty = (y + 11.0).clamp(11.0, (vh - 2.0).max(11.0));
            let _ = writeln!(
                svg,
                r##"  <text data-som-mark="{mark_index}" x="{tx:.1}" y="{ty:.1}" fill="#e2e8f0">{caption}</text>"##
            );
        }
    }

    if let Some(target) = options.target_box {
        let _ = writeln!(
            svg,
            r##"  <rect data-som-role="target" x="{:.1}" y="{:.1}" width="{:.1}" height="{:.1}" fill="rgba(34,197,94,0.18)" stroke="#22c55e" stroke-width="2.5"/>"##,
            target.x, target.y, target.width, target.height
        );
        let label = options
            .target_label
            .as_deref()
            .map(|s| format!("TARGET: {}", escape_xml(&truncate_label(s, 32))))
            .unwrap_or_else(|| "TARGET".to_owned());
        let ty = (target.y - 4.0).max(12.0);
        let _ = writeln!(
            svg,
            r##"  <text data-som-role="target-label" x="{:.1}" y="{ty:.1}" fill="#22c55e" font-weight="bold">{label}</text>"##,
            target.x.max(2.0)
        );
    }

    if let Some(covering) = options.covering_box {
        let _ = writeln!(
            svg,
            r##"  <rect data-som-role="covering" x="{:.1}" y="{:.1}" width="{:.1}" height="{:.1}" fill="rgba(239,68,68,0.22)" stroke="#ef4444" stroke-width="2.5" stroke-dasharray="4 2"/>"##,
            covering.x, covering.y, covering.width, covering.height
        );
        let label = options
            .covering_label
            .as_deref()
            .map(|s| format!("COVERING: {}", escape_xml(&truncate_label(s, 32))))
            .unwrap_or_else(|| "COVERING".to_owned());
        let ty = (covering.y + 13.0).clamp(13.0, (vh - 2.0).max(13.0));
        let _ = writeln!(
            svg,
            r##"  <text data-som-role="covering-label" x="{:.1}" y="{ty:.1}" fill="#ef4444" font-weight="bold">{label}</text>"##,
            (covering.x + 3.0).max(2.0)
        );
    }

    svg.push_str("</svg>\n");
    svg
}

fn resolve_viewport(nodes: &[LayoutNode], width: f32, height: f32) -> (f32, f32) {
    if width > 0.0 && height > 0.0 {
        return (width, height);
    }
    let mut max_x = width.max(390.0);
    let mut max_y = height.max(200.0);
    for node in nodes {
        max_x = max_x.max(node.bounds.origin.x.0 + node.bounds.size.width.0);
        max_y = max_y.max(node.bounds.origin.y.0 + node.bounds.size.height.0);
    }
    (max_x, max_y)
}

fn truncate_label(text: &str, max_chars: usize) -> String {
    let clean: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    if clean.chars().count() <= max_chars {
        clean
    } else {
        let mut out: String = clean.chars().take(max_chars.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

fn escape_xml(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c => out.push(c),
        }
    }
    out
}

//! Geometry Silent Oracle: checks settled layout geometry for sibling overlaps,
//! zero-size interactive elements, off-viewport items, and clipped text.

use std::collections::HashMap;

use nsh_core::ViewKind;
use serde_json::json;

use super::{AdvisoryWarning, WarningCategory, advisory_warning};
use crate::screen::LayoutNode;

/// Evaluates settled layout geometry rules on `nodes` within `viewport`.
pub fn evaluate(
    nodes: &[LayoutNode],
    viewport: (f32, f32),
    target_path: Option<&str>,
) -> Vec<AdvisoryWarning> {
    let mut out = Vec::new();
    let by_id: HashMap<u32, &LayoutNode> = nodes.iter().map(|n| (n.id, n)).collect();
    let (vw, vh) = viewport;

    // Group visible nodes by parent to detect sibling overlaps cleanly.
    let mut siblings: HashMap<u32, Vec<&LayoutNode>> = HashMap::new();

    for node in nodes.iter().filter(|n| !n.hidden) {
        let w = node.bounds.size.width.0;
        let h = node.bounds.size.height.0;
        let x = node.bounds.origin.x.0;
        let y = node.bounds.origin.y.0;
        let selector = node_selector(node);

        // 1. Zero-size interactive or explicitly test-ID-tagged leaf controls.
        let is_interactive = matches!(node.kind, ViewKind::Input)
            || (node.test_id.is_some() && node.scroll.is_none());
        if is_interactive && (w <= 0.0 || h <= 0.0) {
            out.push(advisory_warning(
                WarningCategory::Geometry,
                "geometry.zero_size_interactive",
                format!("visible node `{selector}` has zero layout area ({w:.1}x{h:.1})"),
                target_path,
                Some(&selector),
                json!({ "width": w, "height": h }),
                Some("Ensure the element or its container provides a non-zero width and height."),
            ));
        }

        // 2. Out-of-viewport interactive elements without a scroll ancestor.
        if vw > 0.0
            && vh > 0.0
            && w > 0.0
            && h > 0.0
            && is_interactive
            && !has_scroll_ancestor(node, &by_id)
            && (x + w <= 0.0 || y + h <= 0.0 || x >= vw || y >= vh)
        {
            out.push(advisory_warning(
                WarningCategory::Geometry,
                "geometry.out_of_viewport",
                format!(
                    "node `{selector}` ({x:.1},{y:.1} {w:.1}x{h:.1}) lies completely outside viewport ({vw:.1}x{vh:.1})"
                ),
                target_path,
                Some(&selector),
                json!({ "x": x, "y": y, "width": w, "height": h, "viewportWidth": vw, "viewportHeight": vh }),
                Some("Place the control inside a ScrollView or constrain layout within the viewport."),
            ));
        }

        // 3. Text overflowing a clipping ancestor.
        if node.kind == ViewKind::Text
            && w > 0.0
            && h > 0.0
            && let Some(clipper) = nearest_clipping_ancestor(node, &by_id)
        {
            let cx = clipper.bounds.origin.x.0;
            let cy = clipper.bounds.origin.y.0;
            let cw = clipper.bounds.size.width.0;
            let ch = clipper.bounds.size.height.0;
            if x < cx - 0.5 || y < cy - 0.5 || x + w > cx + cw + 0.5 || y + h > cy + ch + 0.5 {
                out.push(advisory_warning(
                    WarningCategory::Geometry,
                    "geometry.clipped_text",
                    format!(
                        "text `{selector}` overflows its clipping ancestor `view:{}`",
                        clipper.id
                    ),
                    target_path,
                    Some(&selector),
                    json!({
                        "textFrame": { "x": x, "y": y, "width": w, "height": h },
                        "clipFrame": { "x": cx, "y": cy, "width": cw, "height": ch }
                    }),
                    Some(
                        "Allow text wrapping, ellipsis truncation, or widen the clipping container.",
                    ),
                ));
            }
        }

        if w > 0.0 && h > 0.0 && (node.test_id.is_some() || matches!(node.kind, ViewKind::Input)) {
            siblings.entry(node.parent).or_default().push(node);
        }
    }

    // 4. Overlapping sibling controls.
    for mut group in siblings.into_values() {
        group.sort_by_key(|n| n.id);
        for i in 0..group.len() {
            for j in (i + 1)..group.len() {
                let a = group[i];
                let b = group[j];
                if let Some((ox, oy)) = overlap_size(a, b)
                    && ox > 1.0
                    && oy > 1.0
                {
                    let sel_a = node_selector(a);
                    let sel_b = node_selector(b);
                    let pair = format!("{sel_a}<->{sel_b}");
                    out.push(advisory_warning(
                        WarningCategory::Geometry,
                        "geometry.overlap",
                        format!(
                            "sibling nodes `{sel_a}` and `{sel_b}` overlap by {ox:.1}x{oy:.1} pt"
                        ),
                        target_path,
                        Some(&pair),
                        json!({ "overlapWidth": ox, "overlapHeight": oy }),
                        Some("Adjust spacing, flex gap, or positioning so sibling controls do not overlap."),
                    ));
                }
            }
        }
    }

    out
}

fn has_scroll_ancestor(node: &LayoutNode, by_id: &HashMap<u32, &LayoutNode>) -> bool {
    let mut cur = node.parent;
    let mut steps = 0;
    while cur != 0 && steps < 64 {
        let Some(&parent) = by_id.get(&cur) else {
            break;
        };
        if parent.scroll.is_some() {
            return true;
        }
        if parent.parent == cur {
            break;
        }
        cur = parent.parent;
        steps += 1;
    }
    false
}

fn nearest_clipping_ancestor<'a>(
    node: &LayoutNode,
    by_id: &HashMap<u32, &'a LayoutNode>,
) -> Option<&'a LayoutNode> {
    let mut cur = node.parent;
    let mut steps = 0;
    while cur != 0 && steps < 64 {
        let &parent = by_id.get(&cur)?;
        if parent.clips && parent.scroll.is_none() {
            return Some(parent);
        }
        if parent.parent == cur {
            break;
        }
        cur = parent.parent;
        steps += 1;
    }
    None
}

fn overlap_size(a: &LayoutNode, b: &LayoutNode) -> Option<(f32, f32)> {
    let ax1 = a.bounds.origin.x.0;
    let ay1 = a.bounds.origin.y.0;
    let ax2 = ax1 + a.bounds.size.width.0;
    let ay2 = ay1 + a.bounds.size.height.0;
    let bx1 = b.bounds.origin.x.0;
    let by1 = b.bounds.origin.y.0;
    let bx2 = bx1 + b.bounds.size.width.0;
    let by2 = by1 + b.bounds.size.height.0;
    let ox = ax2.min(bx2) - ax1.max(bx1);
    let oy = ay2.min(by2) - ay1.max(by1);
    (ox > 0.0 && oy > 0.0).then_some((ox, oy))
}

fn node_selector(node: &LayoutNode) -> String {
    if let Some(id) = &node.test_id {
        format!("id:{id}")
    } else if let Some(text) = &node.text {
        format!("text:{}", text.text.text)
    } else {
        format!("view:{}", node.id)
    }
}

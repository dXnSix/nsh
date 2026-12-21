//! Accessibility Silent Oracle: checks settled trees for unnamed interactive
//! roles, duplicate visible `testID`s, and undersized touch targets.

use std::collections::BTreeMap;

use nsh_core::ViewKind;
use nsh_dev::protocol::AccessibilityNode;
use serde_json::json;

use super::{AdvisoryWarning, WarningCategory, advisory_warning};
use crate::screen::LayoutNode;

/// Minimum recommended interactive target side length in logical points (WCAG 2.2 AA).
pub const MIN_TARGET_POINTS: f32 = 24.0;

const INTERACTIVE_ROLES: &[&str] = &[
    "button",
    "link",
    "textbox",
    "checkbox",
    "switch",
    "radio",
    "tab",
    "menuitem",
    "combobox",
    "slider",
];

/// Evaluates accessibility rules on the settled accessibility and layout trees.
pub fn evaluate(
    accessibility: Option<&AccessibilityNode>,
    layout_nodes: &[LayoutNode],
    target_path: Option<&str>,
) -> Vec<AdvisoryWarning> {
    let mut out = Vec::new();
    if let Some(root) = accessibility {
        walk_a11y(root, "root", target_path, &mut out);
    }

    let mut test_id_counts: BTreeMap<&str, usize> = BTreeMap::new();
    for node in layout_nodes.iter().filter(|n| !n.hidden) {
        if let Some(id) = node.test_id.as_deref() {
            *test_id_counts.entry(id).or_insert(0) += 1;
        }
        let w = node.bounds.size.width.0;
        let h = node.bounds.size.height.0;
        if matches!(node.kind, ViewKind::Input)
            && w > 0.0
            && h > 0.0
            && (w < MIN_TARGET_POINTS || h < MIN_TARGET_POINTS)
        {
            let selector = node
                .test_id
                .as_deref()
                .map(|id| format!("id:{id}"))
                .unwrap_or_else(|| format!("view:{}", node.id));
            out.push(advisory_warning(
                WarningCategory::A11y,
                "a11y.small_touch_target",
                format!(
                    "interactive control `{selector}` is {w:.1}x{h:.1} pt (minimum recommended {MIN_TARGET_POINTS:.0}x{MIN_TARGET_POINTS:.0} pt)"
                ),
                target_path,
                Some(&selector),
                json!({ "width": w, "height": h, "minPoints": MIN_TARGET_POINTS }),
                Some("Increase target sizing or hitSlop to at least 24x24 pt."),
            ));
        }
    }

    for (id, count) in test_id_counts {
        if count > 1 {
            let selector = format!("id:{id}");
            out.push(advisory_warning(
                WarningCategory::A11y,
                "a11y.duplicate_test_id",
                format!("visible testID `{id}` appears {count} times on screen"),
                target_path,
                Some(&selector),
                json!({ "count": count }),
                Some("Give each visible interactive element a unique `testID`."),
            ));
        }
    }

    out
}

fn walk_a11y(
    node: &AccessibilityNode,
    path: &str,
    target_path: Option<&str>,
    out: &mut Vec<AdvisoryWarning>,
) {
    if let Some(role) = node.role.as_deref()
        && INTERACTIVE_ROLES.contains(&role)
        && !node.disabled
        && node.name.trim().is_empty()
        && node
            .label
            .as_deref()
            .is_none_or(|label| label.trim().is_empty())
    {
        let token = format!("role:{role}@{path}");
        out.push(advisory_warning(
            WarningCategory::A11y,
            "a11y.missing_name",
            format!("interactive `{role}` node at `{path}` has no accessible label or text"),
            target_path,
            Some(&token),
            json!({ "role": role, "nodePath": path }),
            Some("Provide visible text or an `accessibilityLabel` on interactive controls."),
        ));
    }
    for (idx, child) in node.children.iter().enumerate() {
        let child_path = format!("{path}/{idx}");
        walk_a11y(child, &child_path, target_path, out);
    }
}

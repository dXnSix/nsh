//! Reactivity Silent Oracle: flags excessive ops, layouts, or commit churn
//! within a single settled test step via `WorkCountsDelta`.

use serde_json::json;

use super::{AdvisoryWarning, WarningCategory, advisory_warning};
use crate::failure_packet::WorkCountsDelta;

/// Default threshold for core ops (`builds`) in a single settled step.
pub const MAX_STEP_BUILDS: u64 = 500;
/// Default threshold for layout recomputations in a single settled step.
pub const MAX_STEP_LAYOUTS: u64 = 200;
/// Default threshold for commit churn in a single settled step.
pub const MAX_STEP_COMMITS: u64 = 15;

/// Evaluates reactivity budget heuristics against `delta`.
pub fn evaluate(delta: WorkCountsDelta, target_path: Option<&str>) -> Vec<AdvisoryWarning> {
    let mut out = Vec::new();
    if delta.builds > MAX_STEP_BUILDS {
        out.push(advisory_warning(
            WarningCategory::Reactivity,
            "reactivity.excessive_builds",
            format!(
                "single settled step applied {} core ops (advisory budget <= {MAX_STEP_BUILDS})",
                delta.builds
            ),
            target_path,
            Some("workCounts.ops"),
            json!({
                "builds": delta.builds,
                "layouts": delta.layouts,
                "commits": delta.commits,
                "frames": delta.frames,
                "budget": MAX_STEP_BUILDS,
            }),
            Some("Batch signal updates or memoize derived computations to avoid reactive fan-out."),
        ));
    }
    if delta.layouts > MAX_STEP_LAYOUTS {
        out.push(advisory_warning(
            WarningCategory::Reactivity,
            "reactivity.excessive_layouts",
            format!(
                "single settled step triggered {} layout passes (advisory budget <= {MAX_STEP_LAYOUTS})",
                delta.layouts
            ),
            target_path,
            Some("workCounts.layouts"),
            json!({
                "builds": delta.builds,
                "layouts": delta.layouts,
                "commits": delta.commits,
                "frames": delta.frames,
                "budget": MAX_STEP_LAYOUTS,
            }),
            Some("Avoid invalidating layout-affecting styles across large subtrees per interaction."),
        ));
    }
    if delta.commits > MAX_STEP_COMMITS {
        out.push(advisory_warning(
            WarningCategory::Reactivity,
            "reactivity.render_churn",
            format!(
                "single settled step produced {} commits (advisory budget <= {MAX_STEP_COMMITS})",
                delta.commits
            ),
            target_path,
            Some("workCounts.commits"),
            json!({
                "builds": delta.builds,
                "layouts": delta.layouts,
                "commits": delta.commits,
                "frames": delta.frames,
                "budget": MAX_STEP_COMMITS,
            }),
            Some("Check for reactive effect feedback loops or unbatched state writes."),
        ));
    }
    out
}

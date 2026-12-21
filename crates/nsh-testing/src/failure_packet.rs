//! Bounded, secret-redacted one-shot agent [`FailurePacket`] builder and writer.
//!
//! Matches the canonical `tinto_devtools_protocol` v1.1 `FailurePacket` JSON
//! schema (`schemaVersion = 1`) while remaining zero-cost on passing tests:
//! packets and Set-of-Mark SVG wireframes are constructed and written ONLY when
//! a test fails.

use std::{
    collections::{BTreeMap, HashMap},
    path::{Path, PathBuf},
    sync::OnceLock,
};

use nsh_dev::protocol::{RuntimeDiagnostic, TestErrorKind};
use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::{
    screen::LayoutNode,
    wireframe_svg::{WireframeOptions, render_wireframe_svg},
};

/// Canonical schema version for emitted [`FailurePacket`] JSON artifacts.
pub const FAILURE_PACKET_SCHEMA_VERSION: u32 = 1;

/// Hard upper bound on changed nodes in [`FailurePacket::tree_diff`].
pub const MAX_DIFF_NODES: usize = 60;

/// Hard upper bound on serialized [`FailurePacket`] JSON size in bytes (`32 KiB`).
pub const MAX_PACKET_BYTES: usize = 32 * 1024;

/// Maximum number of nearest selector hints included per packet.
pub const MAX_SELECTOR_HINTS: usize = 5;

/// Maximum number of recent [`DiagnosticRecord`] logs included per packet.
pub const MAX_DIAGNOSTICS: usize = 25;

fn is_false(value: &bool) -> bool {
    !*value
}

/// Axis-aligned rectangle in logical points.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PacketRect {
    /// Left edge in logical points.
    pub x: f32,
    /// Top edge in logical points.
    pub y: f32,
    /// Width in logical points.
    pub width: f32,
    /// Height in logical points.
    pub height: f32,
}

impl From<nsh_core::geometry::Bounds<nsh_core::geometry::Points>> for PacketRect {
    fn from(bounds: nsh_core::geometry::Bounds<nsh_core::geometry::Points>) -> Self {
        Self {
            x: bounds.origin.x.0,
            y: bounds.origin.y.0,
            width: bounds.size.width.0,
            height: bounds.size.height.0,
        }
    }
}

/// A fuzzy-matched candidate selector surfaced when an action target is missing or ambiguous.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SelectorHint {
    /// Suggested selector (`id:...`, `text:...`, `role:...`).
    pub selector: String,
    /// Optional accessibility role.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    /// Optional visible text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// Optional `testID`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub test_id: Option<String>,
    /// Edit distance from the failing query selector.
    pub distance: u32,
}

/// Kind of structural change in a minimal before/after layout tree diff.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TreeDiffKind {
    /// Node exists in `after` only.
    Added,
    /// Node existed in `before` only.
    Removed,
    /// Node geometry, visibility, or text changed between `before` and `after`.
    Changed,
}

/// One bounded layout-tree diff entry included inside a [`FailurePacket`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TreeDiffEntry {
    /// Node identifier.
    pub node_id: u64,
    /// Change classification.
    pub kind: TreeDiffKind,
    /// Node kind/tag (`view`, `text`, `input`, …).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tag: Option<String>,
    /// Summary before the failing step.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<String>,
    /// Summary after the failing step.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after: Option<String>,
    /// Current node frame in logical points.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame: Option<PacketRect>,
}

/// One captured runtime diagnostic attached to a [`FailurePacket`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiagnosticRecord {
    /// Severity (`"error"` or `"warn"`).
    pub level: String,
    /// Diagnostic source (`"console.error"`, `"unhandled_rejection"`, …).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// Redacted message body.
    pub message: String,
}

/// Delta of engine work counters over the failing window.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkCountsDelta {
    /// Core ops applied during the step.
    #[serde(default)]
    pub builds: u64,
    /// Node layouts computed during the step.
    #[serde(default)]
    pub layouts: u64,
    /// Commits produced during the step.
    #[serde(default)]
    pub commits: u64,
    /// Mount items / frames emitted during the step.
    #[serde(default)]
    pub frames: u64,
}

impl WorkCountsDelta {
    /// Computes the delta between two [`nsh_core::WorkCounts`] snapshots.
    pub fn between(before: nsh_core::WorkCounts, after: nsh_core::WorkCounts) -> Self {
        let diff = after.since(before);
        Self {
            builds: diff.ops,
            layouts: diff.layouts,
            commits: diff.commits,
            frames: diff.mount_items,
        }
    }
}

/// Bounded, secret-redacted one-shot diagnostic packet emitted on test failure.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FailurePacket {
    /// Schema version (`1`).
    pub schema_version: u32,
    /// Test identifier or full name.
    pub test_id: String,
    /// Closed failure kind slug (`"not_found"`, `"covered"`, `"timed_out"`, …).
    pub error_kind: String,
    /// Redacted human-readable failure message.
    pub message: String,
    /// Failing selector when applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selector: Option<String>,
    /// Fuzzy-matched nearest visible selectors.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub nearest_selectors: Vec<SelectorHint>,
    /// Target bounding rectangle in logical points.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_box: Option<PacketRect>,
    /// Covering culprit bounding rectangle on `Covered` failures.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub covering_box: Option<PacketRect>,
    /// Bounded minimal before/after `LayoutTree` diff (`<= 60` entries).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tree_diff: Vec<TreeDiffEntry>,
    /// Relative path to the companion Set-of-Mark SVG wireframe when written.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub som_wireframe_path: Option<String>,
    /// Last `N` redacted runtime diagnostics.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub diagnostics: Vec<DiagnosticRecord>,
    /// Engine work counters delta over the failing step.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_counts_delta: Option<WorkCountsDelta>,
    /// True when diff nodes or payload size hit the hard cap.
    #[serde(default, skip_serializing_if = "is_false")]
    pub truncated: bool,
}

/// Inputs used to construct a [`FailurePacket`] and its companion SoM SVG.
#[derive(Debug, Clone, Default)]
pub struct FailurePacketInput<'a> {
    /// Test identifier or name.
    pub test_id: &'a str,
    /// Closed failure classification.
    pub error_kind: Option<TestErrorKind>,
    /// Raw failure message (redacted automatically).
    pub message: &'a str,
    /// Failing selector, if any.
    pub selector: Option<&'a str>,
    /// Layout nodes captured before the failing step (empty if unavailable).
    pub before_nodes: &'a [LayoutNode],
    /// Layout nodes captured at the moment of failure.
    pub after_nodes: &'a [LayoutNode],
    /// Target view bounds if resolved.
    pub target_box: Option<PacketRect>,
    /// Covering view bounds on `Covered` failures.
    pub covering_box: Option<PacketRect>,
    /// Covering view description/selector on `Covered` failures.
    pub covering_label: Option<&'a str>,
    /// Runtime diagnostics captured prior to failure.
    pub diagnostics: &'a [RuntimeDiagnostic],
    /// Engine work counts delta over the failing step.
    pub work_counts_delta: Option<WorkCountsDelta>,
    /// Relative path to the companion SVG wireframe, if written.
    pub som_wireframe_path: Option<String>,
    /// Viewport width in points.
    pub viewport_width: f32,
    /// Viewport height in points.
    pub viewport_height: f32,
}

impl FailurePacket {
    /// Builds a bounded, secret-redacted [`FailurePacket`] and its companion
    /// Set-of-Mark wireframe SVG.
    pub fn build_with_svg(input: &FailurePacketInput<'_>) -> (Self, String) {
        let (tree_diff, mut truncated) =
            diff_layout_trees(input.before_nodes, input.after_nodes, MAX_DIFF_NODES);

        let nearest_selectors = input
            .selector
            .map(|sel| nearest_selectors(sel, input.after_nodes, MAX_SELECTOR_HINTS))
            .unwrap_or_default();

        let diag_start = input.diagnostics.len().saturating_sub(MAX_DIAGNOSTICS);
        let diagnostics = input.diagnostics[diag_start..]
            .iter()
            .map(|d| DiagnosticRecord {
                level: d.level.as_str().to_owned(),
                source: Some(d.source.clone()),
                message: redact_secrets(&d.message),
            })
            .collect();
        if diag_start > 0 {
            truncated = true;
        }

        let mut packet = Self {
            schema_version: FAILURE_PACKET_SCHEMA_VERSION,
            test_id: redact_secrets(input.test_id),
            error_kind: input
                .error_kind
                .unwrap_or(TestErrorKind::AppUncaught)
                .as_str()
                .to_owned(),
            message: redact_secrets(input.message),
            selector: input.selector.map(redact_secrets),
            nearest_selectors,
            target_box: input.target_box,
            covering_box: input.covering_box,
            tree_diff,
            som_wireframe_path: input.som_wireframe_path.clone(),
            diagnostics,
            work_counts_delta: input.work_counts_delta,
            truncated,
        };
        packet.enforce_size_cap();

        let svg = render_wireframe_svg(
            input.after_nodes,
            &WireframeOptions {
                width: input.viewport_width,
                height: input.viewport_height,
                target_box: input.target_box,
                covering_box: input.covering_box,
                target_label: packet.selector.clone(),
                covering_label: input.covering_label.map(redact_secrets),
            },
        );
        (packet, svg)
    }

    /// Serializes this packet to compact JSON guaranteed to stay within [`MAX_PACKET_BYTES`].
    pub fn to_bounded_json(&mut self) -> Result<String, serde_json::Error> {
        self.enforce_size_cap();
        serde_json::to_string(self)
    }

    /// Progressively trims `tree_diff`, `diagnostics`, and `message` until the
    /// serialized JSON fits within [`MAX_PACKET_BYTES`].
    pub fn enforce_size_cap(&mut self) {
        let len = |p: &Self| serde_json::to_string(p).map_or(usize::MAX, |s| s.len());
        if len(self) <= MAX_PACKET_BYTES {
            return;
        }
        self.truncated = true;
        while len(self) > MAX_PACKET_BYTES && !self.tree_diff.is_empty() {
            let keep = self.tree_diff.len() / 2;
            self.tree_diff.truncate(keep);
        }
        while len(self) > MAX_PACKET_BYTES && !self.diagnostics.is_empty() {
            let drop_n = (self.diagnostics.len() / 2).max(1);
            self.diagnostics.drain(..drop_n);
        }
        if len(self) > MAX_PACKET_BYTES && self.message.len() > 2048 {
            let mut cut = 2048;
            while !self.message.is_char_boundary(cut) {
                cut -= 1;
            }
            self.message.truncate(cut);
            self.message.push('…');
        }
    }
}

/// Files written for a failed test inside `--failure-dir`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WrittenFailureArtifacts {
    /// Path to `<slug>.failure.json`.
    pub packet_path: PathBuf,
    /// Path to `<slug>.svg`.
    pub svg_path: PathBuf,
}

/// Writes `<slug>.failure.json` and `<slug>.svg` into `dir`, creating `dir` on demand.
pub fn write_failure_artifacts(
    dir: &Path,
    test_name: &str,
    packet: &mut FailurePacket,
    svg: &str,
) -> std::io::Result<WrittenFailureArtifacts> {
    std::fs::create_dir_all(dir)?;
    let slug = slugify(test_name);
    let svg_name = format!("{slug}.svg");
    let packet_name = format!("{slug}.failure.json");
    let svg_path = dir.join(&svg_name);
    let packet_path = dir.join(&packet_name);
    if packet.som_wireframe_path.is_none() {
        packet.som_wireframe_path = Some(svg_name);
    }
    let json = packet
        .to_bounded_json()
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    std::fs::write(&svg_path, svg)?;
    std::fs::write(&packet_path, json)?;
    Ok(WrittenFailureArtifacts {
        packet_path,
        svg_path,
    })
}

/// Produces a stable filesystem-safe slug for `test_name`.
pub fn slugify(test_name: &str) -> String {
    let mut out = String::with_capacity(test_name.len().min(64));
    let mut prev_dash = false;
    for ch in test_name.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
        if out.len() >= 64 {
            break;
        }
    }
    let trimmed = out.trim_end_matches('-');
    if trimmed.is_empty() {
        "test-failure".to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// Redacts secrets, credentials, bearer tokens, JWTs, and API keys from `text`.
pub fn redact_secrets(text: &str) -> String {
    static PATTERNS: OnceLock<Vec<Regex>> = OnceLock::new();
    let patterns = PATTERNS.get_or_init(|| {
        vec![
            // Bearer tokens (including JWTs or opaque tokens).
            Regex::new(r"(?i)\b(Bearer\s+)[A-Za-z0-9._\-~+/=]{8,}").expect("valid regex"),
            // Standalone JWTs (`header.payload.signature`).
            Regex::new(r"\beyJ[A-Za-z0-9_\-]{6,}\.[A-Za-z0-9_\-]{6,}\.[A-Za-z0-9_\-]{6,}\b")
                .expect("valid regex"),
            // Well-known secret key prefixes (OpenAI/Stripe/GitHub/AWS/Slack/Anthropic).
            Regex::new(r"\b(?:sk-[A-Za-z0-9_\-]{12,}|gh[pousr]_[A-Za-z0-9]{12,}|AKIA[0-9A-Z]{16}|xox[baprs]-[A-Za-z0-9\-]{10,})\b")
                .expect("valid regex"),
            // Key/value assignments (`token=...`, `secret:...`, `api_key=...`, `password=...`, `authorization:...`).
            Regex::new(r#"(?i)(\b(?:api[_-]?key|access[_-]?token|refresh[_-]?token|auth[_-]?token|secret|password|passwd|authorization|x-api-key)\b\s*[:=]\s*["']?)([^\s"',;}\]]+)"#)
                .expect("valid regex"),
        ]
    });

    let mut out = text.to_owned();
    // Pattern 0: preserve `Bearer ` prefix.
    out = patterns[0].replace_all(&out, "${1}[REDACTED]").into_owned();
    // Pattern 1: JWT.
    out = patterns[1].replace_all(&out, "[REDACTED]").into_owned();
    // Pattern 2: prefixed API keys.
    out = patterns[2].replace_all(&out, "[REDACTED]").into_owned();
    // Pattern 3: key=value / header: value.
    out = patterns[3].replace_all(&out, "${1}[REDACTED]").into_owned();
    out
}

/// Computes a minimal structural diff between `before` and `after` layout trees,
/// capped at `max_nodes` entries. Returns `(entries, truncated)`.
pub fn diff_layout_trees(
    before: &[LayoutNode],
    after: &[LayoutNode],
    max_nodes: usize,
) -> (Vec<TreeDiffEntry>, bool) {
    let before_map: HashMap<u32, &LayoutNode> = before.iter().map(|n| (n.id, n)).collect();
    let after_map: BTreeMap<u32, &LayoutNode> = after.iter().map(|n| (n.id, n)).collect();
    let mut diffs = Vec::new();
    let mut truncated = false;

    for (&id, &node) in &after_map {
        match before_map.get(&id) {
            None => {
                if diffs.len() >= max_nodes {
                    truncated = true;
                    break;
                }
                diffs.push(TreeDiffEntry {
                    node_id: u64::from(id),
                    kind: TreeDiffKind::Added,
                    tag: Some(format!("{:?}", node.kind).to_ascii_lowercase()),
                    before: None,
                    after: Some(summarize_node(node)),
                    frame: Some(PacketRect::from(node.bounds)),
                });
            }
            Some(&prev) => {
                let before_summary = summarize_node(prev);
                let after_summary = summarize_node(node);
                if before_summary != after_summary {
                    if diffs.len() >= max_nodes {
                        truncated = true;
                        break;
                    }
                    diffs.push(TreeDiffEntry {
                        node_id: u64::from(id),
                        kind: TreeDiffKind::Changed,
                        tag: Some(format!("{:?}", node.kind).to_ascii_lowercase()),
                        before: Some(before_summary),
                        after: Some(after_summary),
                        frame: Some(PacketRect::from(node.bounds)),
                    });
                }
            }
        }
    }

    if !truncated {
        let mut removed_ids: Vec<u32> = before
            .iter()
            .filter(|n| !after_map.contains_key(&n.id))
            .map(|n| n.id)
            .collect();
        removed_ids.sort_unstable();
        for id in removed_ids {
            if diffs.len() >= max_nodes {
                truncated = true;
                break;
            }
            if let Some(&prev) = before_map.get(&id) {
                diffs.push(TreeDiffEntry {
                    node_id: u64::from(id),
                    kind: TreeDiffKind::Removed,
                    tag: Some(format!("{:?}", prev.kind).to_ascii_lowercase()),
                    before: Some(summarize_node(prev)),
                    after: None,
                    frame: Some(PacketRect::from(prev.bounds)),
                });
            }
        }
    }

    (diffs, truncated)
}

fn summarize_node(node: &LayoutNode) -> String {
    let mut parts = Vec::new();
    if let Some(id) = &node.test_id {
        parts.push(format!("id={}", redact_secrets(id)));
    }
    if let Some(text) = &node.text {
        parts.push(format!("text={:?}", redact_secrets(&text.text.text)));
    }
    parts.push(format!(
        "frame=({:.0},{:.0},{:.0}x{:.0})",
        node.bounds.origin.x.0,
        node.bounds.origin.y.0,
        node.bounds.size.width.0,
        node.bounds.size.height.0
    ));
    if node.hidden {
        parts.push("hidden".into());
    }
    if node.clips {
        parts.push("clips".into());
    }
    parts.join(" ")
}

/// Finds up to `limit` fuzzy-matched nearest visible selectors in `nodes` for `query`.
pub fn nearest_selectors(query: &str, nodes: &[LayoutNode], limit: usize) -> Vec<SelectorHint> {
    if limit == 0 {
        return Vec::new();
    }
    let clean_query = strip_selector_prefix(query).to_ascii_lowercase();
    let mut hints = Vec::new();
    let mut seen = std::collections::HashSet::new();

    for node in nodes.iter().filter(|n| !n.hidden) {
        if let Some(test_id) = &node.test_id {
            let selector = format!("id:{}", redact_secrets(test_id));
            if seen.insert(selector.clone()) {
                let dist = fuzzy_distance(&clean_query, &test_id.to_ascii_lowercase());
                hints.push(SelectorHint {
                    selector,
                    role: None,
                    text: node.text.as_ref().map(|t| redact_secrets(&t.text.text)),
                    test_id: Some(redact_secrets(test_id)),
                    distance: dist,
                });
            }
        }
        if let Some(text) = &node.text
            && !text.text.text.trim().is_empty()
        {
            let clean_text = redact_secrets(&text.text.text);
            let selector = format!("text:{clean_text}");
            if seen.insert(selector.clone()) {
                let dist = fuzzy_distance(&clean_query, &text.text.text.to_ascii_lowercase());
                hints.push(SelectorHint {
                    selector,
                    role: None,
                    text: Some(clean_text),
                    test_id: node.test_id.as_deref().map(redact_secrets),
                    distance: dist,
                });
            }
        }
    }

    hints.sort_by(|a, b| {
        a.distance
            .cmp(&b.distance)
            .then_with(|| a.selector.cmp(&b.selector))
    });
    hints.truncate(limit);
    hints
}

fn strip_selector_prefix(selector: &str) -> &str {
    let last = selector.rsplit(">>").next().unwrap_or(selector).trim();
    for prefix in ["id:", "text:", "label:", "role:", "view:"] {
        if let Some(rest) = last.strip_prefix(prefix) {
            return rest.trim();
        }
    }
    last
}

fn fuzzy_distance(a: &str, b: &str) -> u32 {
    if a == b {
        return 0;
    }
    if !a.is_empty() && (b.contains(a) || a.contains(b)) {
        return (a.chars().count().abs_diff(b.chars().count()) as u32).min(2);
    }
    levenshtein(a, b) as u32
}

fn levenshtein(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    if a.is_empty() {
        return b.len();
    }
    if b.is_empty() {
        return a.len();
    }
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut curr = vec![0; b.len() + 1];
    for (i, &ac) in a.iter().enumerate() {
        curr[0] = i + 1;
        for (j, &bc) in b.iter().enumerate() {
            let cost = usize::from(ac != bc);
            curr[j + 1] = (prev[j + 1] + 1).min(curr[j] + 1).min(prev[j] + cost);
        }
        std::mem::swap(&mut prev, &mut curr);
    }
    prev[b.len()]
}

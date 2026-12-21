//! Always-on advisory Silent Oracles running automatically after settled steps.
//!
//! Emits canonical [`AdvisoryWarning`] JSONL records (matching
//! `tinto_devtools_protocol` v1.1) with deterministic SHA-256 fingerprints to
//! `TINTO_TEST_WARNINGS_FILE` without failing passing functional tests (`exit 0`
//! under [`WarningPolicyMode::Advisory`]).

pub mod a11y;
pub mod geometry;
pub mod hygiene;
pub mod reactivity;

use std::{
    collections::BTreeSet,
    fmt::Write as _,
    fs::OpenOptions,
    io::Write as _,
    path::{Path, PathBuf},
};

use nsh_dev::protocol::{AccessibilityNode, RuntimeDiagnostic};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest as _, Sha256};

use crate::{failure_packet::WorkCountsDelta, screen::LayoutNode};

/// Canonical schema version for [`AdvisoryWarning`] records.
pub const WARNING_SCHEMA_VERSION: u32 = 1;

/// Environment variable naming the JSONL file where Silent Oracles append findings.
pub const WARNINGS_FILE_ENV: &str = "TINTO_TEST_WARNINGS_FILE";

/// Closed taxonomy of always-on Silent Oracle warning categories.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WarningCategory {
    /// Layout overlap, zero-size interactive views, off-viewport, or clipped text.
    Geometry,
    /// Color contrast findings.
    Contrast,
    /// Excessive rebuild/layout/commit churn in settled steps.
    Reactivity,
    /// Missing accessible names, duplicate test IDs, undersized touch targets.
    A11y,
    /// Unhandled promise rejections, `console.error`, and `console.warn`.
    Hygiene,
    /// Surviving diff-scoped mutants.
    Mutation,
}

impl WarningCategory {
    /// Stable wire slug for this warning category.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Geometry => "geometry",
            Self::Contrast => "contrast",
            Self::Reactivity => "reactivity",
            Self::A11y => "a11y",
            Self::Hygiene => "hygiene",
            Self::Mutation => "mutation",
        }
    }
}

/// Closed enforcement policy mode configured under `[test.warnings]`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WarningPolicyMode {
    /// Oracle disabled.
    Off,
    /// Record warnings without failing functional tests (`exit 0`).
    #[default]
    Advisory,
    /// Fail only on warnings whose baseline state is `New`.
    RatchetNew,
    /// Fail on any warning.
    Error,
}

/// Closed comparison state of an advisory warning against a baseline ledger.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BaselineState {
    /// Finding is new compared to the baseline.
    New,
    /// Finding already existed in the baseline.
    Unchanged,
    /// Previously baselined finding is no longer present.
    Absent,
}

/// One immutable advisory warning finding keyed by its deterministic SHA-256 fingerprint.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AdvisoryWarning {
    /// Schema version (`1`).
    pub schema_version: u32,
    /// Deterministic identifier (`"sha256:<hex>"`).
    pub fingerprint: String,
    /// Closed warning category.
    pub category: WarningCategory,
    /// Stable rule identifier (e.g. `"geometry.overlap"`, `"hygiene.unhandled_rejection"`).
    pub rule_id: String,
    /// Enforcement policy (`advisory` by default).
    pub policy: WarningPolicyMode,
    /// Optional baseline comparison state.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseline_state: Option<BaselineState>,
    /// Human-readable description.
    pub message: String,
    /// Repo-relative file path or test name/selector where the finding occurred.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_path: Option<String>,
    /// Selector, component, or token identifier.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_or_component: Option<String>,
    /// Structured numeric/key-value measurements.
    #[serde(default)]
    pub metrics: Value,
    /// Optional actionable fix hint.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suggested_fix: Option<String>,
}

/// Computes the deterministic warning fingerprint:
/// `sha256(category + ruleId + targetPath + tokenOrSelector)`.
pub fn compute_fingerprint(
    category: WarningCategory,
    rule_id: &str,
    target_path: &str,
    token_or_selector: &str,
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(category.as_str().as_bytes());
    hasher.update(b"\0");
    hasher.update(rule_id.as_bytes());
    hasher.update(b"\0");
    hasher.update(target_path.as_bytes());
    hasher.update(b"\0");
    hasher.update(token_or_selector.as_bytes());
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(7 + digest.len() * 2);
    hex.push_str("sha256:");
    for byte in digest {
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

/// Helper for constructing a canonical advisory warning with deterministic fingerprint.
#[allow(clippy::too_many_arguments)]
pub fn advisory_warning(
    category: WarningCategory,
    rule_id: &str,
    message: impl Into<String>,
    target_path: Option<&str>,
    token_or_component: Option<&str>,
    metrics: Value,
    suggested_fix: Option<&str>,
) -> AdvisoryWarning {
    let fingerprint = compute_fingerprint(
        category,
        rule_id,
        target_path.unwrap_or(""),
        token_or_component.unwrap_or(""),
    );
    AdvisoryWarning {
        schema_version: WARNING_SCHEMA_VERSION,
        fingerprint,
        category,
        rule_id: rule_id.to_owned(),
        policy: WarningPolicyMode::Advisory,
        baseline_state: None,
        message: message.into(),
        target_path: target_path.map(str::to_owned),
        token_or_component: token_or_component.map(str::to_owned),
        metrics,
        suggested_fix: suggested_fix.map(str::to_owned),
    }
}

/// Snapshot of a settled step inspected by [`OracleRunner`].
#[derive(Debug, Clone, Default)]
pub struct SettledSnapshot<'a> {
    /// Test file path or test identifier.
    pub target_path: Option<&'a str>,
    /// Current layout tree nodes.
    pub layout_nodes: &'a [LayoutNode],
    /// Root viewport size `(width, height)` in points.
    pub viewport: (f32, f32),
    /// Optional accessibility tree root.
    pub accessibility: Option<&'a AccessibilityNode>,
    /// Engine work counts delta across the settled step.
    pub work_counts_delta: Option<WorkCountsDelta>,
    /// Runtime diagnostics emitted during the step.
    pub diagnostics: &'a [RuntimeDiagnostic],
}

/// Runs all always-on Silent Oracles (`geometry`, `reactivity`, `a11y`, `hygiene`),
/// deduplicating by deterministic `fingerprint` and appending JSONL to
/// `TINTO_TEST_WARNINGS_FILE` when configured.
#[derive(Debug, Default)]
pub struct OracleRunner {
    policy: WarningPolicyMode,
    output_file: Option<PathBuf>,
    seen: BTreeSet<String>,
    warnings: Vec<AdvisoryWarning>,
}

impl OracleRunner {
    /// Creates an advisory-mode runner reading `TINTO_TEST_WARNINGS_FILE` from the environment.
    pub fn from_env() -> Self {
        let output_file = std::env::var_os(WARNINGS_FILE_ENV)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from);
        Self {
            policy: WarningPolicyMode::Advisory,
            output_file,
            seen: BTreeSet::new(),
            warnings: Vec::new(),
        }
    }

    /// Creates a runner writing JSONL findings to `output_file` under `policy`.
    pub fn with_output(output_file: Option<PathBuf>, policy: WarningPolicyMode) -> Self {
        Self {
            policy,
            output_file,
            seen: BTreeSet::new(),
            warnings: Vec::new(),
        }
    }

    /// Evaluates all 4 Silent Oracles on a settled snapshot and appends any new
    /// warnings to the configured JSONL file.
    pub fn evaluate_settled(&mut self, snapshot: &SettledSnapshot<'_>) -> Vec<AdvisoryWarning> {
        if self.policy == WarningPolicyMode::Off {
            return Vec::new();
        }
        let mut found = Vec::new();
        found.extend(geometry::evaluate(
            snapshot.layout_nodes,
            snapshot.viewport,
            snapshot.target_path,
        ));
        if let Some(delta) = snapshot.work_counts_delta {
            found.extend(reactivity::evaluate(delta, snapshot.target_path));
        }
        found.extend(a11y::evaluate(
            snapshot.accessibility,
            snapshot.layout_nodes,
            snapshot.target_path,
        ));
        found.extend(hygiene::evaluate(
            snapshot.diagnostics,
            snapshot.target_path,
        ));

        let mut fresh = Vec::new();
        for mut warning in found {
            warning.policy = self.policy;
            if self.seen.insert(warning.fingerprint.clone()) {
                fresh.push(warning.clone());
                self.warnings.push(warning);
            }
        }
        if !fresh.is_empty()
            && let Some(path) = &self.output_file
        {
            let _ = append_warnings_jsonl(path, &fresh);
        }
        fresh
    }

    /// All deduplicated warnings collected by this runner so far.
    pub fn warnings(&self) -> &[AdvisoryWarning] {
        &self.warnings
    }

    /// Whether these warnings should fail a test run (`false` under `Advisory` and `Off`).
    pub fn should_fail(&self) -> bool {
        match self.policy {
            WarningPolicyMode::Off | WarningPolicyMode::Advisory => false,
            WarningPolicyMode::RatchetNew => self
                .warnings
                .iter()
                .any(|w| w.baseline_state == Some(BaselineState::New)),
            WarningPolicyMode::Error => !self.warnings.is_empty(),
        }
    }
}

/// Appends `warnings` as newline-delimited JSON records to `path`.
pub fn append_warnings_jsonl(path: &Path, warnings: &[AdvisoryWarning]) -> std::io::Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    for warning in warnings {
        let line = serde_json::to_string(warning)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        writeln!(file, "{line}")?;
    }
    Ok(())
}

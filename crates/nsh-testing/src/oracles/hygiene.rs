//! Runtime Hygiene Silent Oracle: flags unhandled promise rejections,
//! `console.error`, and `console.warn` diagnostics without failing passing
//! functional tests under `advisory` mode.

use nsh_dev::protocol::{DiagnosticLevel, RuntimeDiagnostic};
use serde_json::json;

use super::{AdvisoryWarning, WarningCategory, advisory_warning};
use crate::failure_packet::redact_secrets;

/// Evaluates runtime hygiene diagnostics captured during a settled step.
pub fn evaluate(
    diagnostics: &[RuntimeDiagnostic],
    target_path: Option<&str>,
) -> Vec<AdvisoryWarning> {
    let mut out = Vec::new();
    for diag in diagnostics {
        let (rule_id, fix) = match diag.source.as_str() {
            "unhandled_rejection" => (
                "hygiene.unhandled_rejection",
                "Handle rejected promises with `.catch(...)` or `try/catch` around `await`.",
            ),
            "console.error" => (
                "hygiene.console_error",
                "Resolve the underlying error or suppress expected test error logs explicitly.",
            ),
            "console.warn" => (
                "hygiene.console_warn",
                "Address the runtime warning so tests stay noise-free.",
            ),
            _ if diag.level == DiagnosticLevel::Error => (
                "hygiene.runtime_error",
                "Investigate the runtime error logged during the test.",
            ),
            _ => continue,
        };
        let redacted = redact_secrets(&diag.message);
        let key = format!("{}:{}", diag.source, normalized_key(&redacted));
        out.push(advisory_warning(
            WarningCategory::Hygiene,
            rule_id,
            format!("[{}] {}", diag.source, redacted),
            target_path,
            Some(&key),
            json!({
                "level": diag.level.as_str(),
                "source": diag.source,
            }),
            Some(fix),
        ));
    }
    out
}

fn normalized_key(message: &str) -> String {
    let first_line = message.lines().next().unwrap_or(message).trim();
    first_line.chars().take(96).collect()
}

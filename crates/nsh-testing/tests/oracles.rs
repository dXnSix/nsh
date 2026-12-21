//! Integration tests for REQ-07: always-on Silent Oracles (`geometry`,
//! `reactivity`, `a11y`, `hygiene`), deterministic SHA-256 fingerprints,
//! JSONL output, and `exit 0` (`TestStatus::Passed`) under `advisory`.

use nsh_core::{
    Points, ViewKind,
    geometry::{Bounds, Size, point},
};
use nsh_dev::protocol::{AccessibilityNode, DiagnosticLevel, RuntimeDiagnostic};
use nsh_testing::{
    LayoutNode,
    failure_packet::WorkCountsDelta,
    oracles::{
        AdvisoryWarning, OracleRunner, SettledSnapshot, WARNING_SCHEMA_VERSION, WarningCategory,
        WarningPolicyMode,
    },
};

fn box_node(
    id: u32,
    kind: ViewKind,
    test_id: Option<&str>,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
) -> LayoutNode {
    let mut n = LayoutNode::default();
    n.id = id;
    n.parent = 0;
    n.kind = kind;
    n.bounds = Bounds::new(point(Points(x), Points(y)), Size::new(Points(w), Points(h)));
    n.test_id = test_id.map(std::sync::Arc::from);
    n
}

#[test]
fn silent_oracles_detect_all_four_categories_with_deterministic_fingerprints() {
    let dir =
        std::env::temp_dir().join(format!("nsh-testing-req07-oracles-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let jsonl = dir.join("warnings.jsonl");

    // 1. Geometry: overlapping siblings + zero-size interactive + off-viewport + undersized touch target.
    let nodes = vec![
        box_node(0, ViewKind::View, Some("root"), 0.0, 0.0, 390.0, 844.0),
        box_node(1, ViewKind::View, Some("dup-id"), 10.0, 10.0, 100.0, 40.0),
        box_node(2, ViewKind::View, Some("dup-id"), 30.0, 20.0, 100.0, 40.0),
        box_node(
            3,
            ViewKind::Input,
            Some("zero-input"),
            10.0,
            100.0,
            0.0,
            0.0,
        ),
        box_node(
            4,
            ViewKind::View,
            Some("offscreen-btn"),
            500.0,
            100.0,
            80.0,
            32.0,
        ),
        box_node(
            5,
            ViewKind::Input,
            Some("tiny-input"),
            10.0,
            160.0,
            16.0,
            16.0,
        ),
    ];

    // 2. A11y: interactive button missing accessible name.
    let mut unnamed_btn = AccessibilityNode::default();
    unnamed_btn.role = Some("button".into());
    let mut a11y_tree = AccessibilityNode::default();
    a11y_tree.role = Some("group".into());
    a11y_tree.label = Some("Root".into());
    a11y_tree.name = "Root".into();
    a11y_tree.children = vec![unnamed_btn];

    // 3. Reactivity: excessive layout/commit churn.
    let churn = WorkCountsDelta {
        builds: 150,
        layouts: 64,
        commits: 24,
        frames: 40,
    };

    // 4. Hygiene: console.error + unhandled rejection.
    let diagnostics = vec![
        RuntimeDiagnostic {
            level: DiagnosticLevel::Error,
            source: "console.error".into(),
            message: "Unexpected state".into(),
        },
        RuntimeDiagnostic {
            level: DiagnosticLevel::Error,
            source: "unhandled_rejection".into(),
            message: "Promise failed".into(),
        },
    ];

    let snapshot = SettledSnapshot {
        target_path: Some("tests/checkout.test.ts"),
        layout_nodes: &nodes,
        viewport: (390.0, 844.0),
        accessibility: Some(&a11y_tree),
        work_counts_delta: Some(churn),
        diagnostics: &diagnostics,
    };

    let mut runner1 = OracleRunner::with_output(Some(jsonl.clone()), WarningPolicyMode::Advisory);
    let first = runner1.evaluate_settled(&snapshot);
    assert!(!first.is_empty());

    // Re-running on identical snapshot deduplicates inside the same runner.
    let dup = runner1.evaluate_settled(&snapshot);
    assert!(
        dup.is_empty(),
        "same runner must deduplicate by fingerprint"
    );

    // Independent runner produces bit-identical SHA-256 fingerprints.
    let mut runner2 = OracleRunner::with_output(None, WarningPolicyMode::Advisory);
    let second = runner2.evaluate_settled(&snapshot);
    let fp1: Vec<&str> = first.iter().map(|w| w.fingerprint.as_str()).collect();
    let fp2: Vec<&str> = second.iter().map(|w| w.fingerprint.as_str()).collect();
    assert_eq!(fp1, fp2, "fingerprints must be deterministic");
    assert!(
        fp1.iter()
            .all(|fp| fp.starts_with("sha256:") && fp.len() == 71)
    );

    // Verify all 4 categories fired.
    assert!(
        first
            .iter()
            .any(|w| w.category == WarningCategory::Geometry)
    );
    assert!(
        first
            .iter()
            .any(|w| w.category == WarningCategory::Reactivity)
    );
    assert!(first.iter().any(|w| w.category == WarningCategory::A11y));
    assert!(first.iter().any(|w| w.category == WarningCategory::Hygiene));

    // Verify JSONL file contents match canonical schema and advisory policy.
    let raw = std::fs::read_to_string(&jsonl).expect("read jsonl");
    let decoded: Vec<AdvisoryWarning> = raw
        .lines()
        .map(|line| serde_json::from_str(line).expect("valid warning JSONL"))
        .collect();
    assert_eq!(decoded.len(), first.len());
    assert!(
        decoded
            .iter()
            .all(|w| w.schema_version == WARNING_SCHEMA_VERSION
                && w.policy == WarningPolicyMode::Advisory)
    );

    let _ = std::fs::remove_dir_all(&dir);
}

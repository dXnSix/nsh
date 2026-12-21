//! Integration tests for REQ-06: bounded, secret-redacted `FailurePacket`,
//! Set-of-Mark SVG wireframes, and zero files written on passing tests.

use nsh_core::{
    Points, ViewKind,
    geometry::{Bounds, Size, point},
};
use nsh_dev::protocol::{DiagnosticLevel, RuntimeDiagnostic, TestErrorKind};
use nsh_testing::{
    LayoutNode, TestRun, TestStatus,
    failure_packet::{
        FailurePacket, FailurePacketInput, MAX_DIFF_NODES, MAX_PACKET_BYTES, PacketRect,
        WorkCountsDelta, redact_secrets, write_failure_artifacts,
    },
    run_file, set_artifact_dirs,
};

fn node(id: u32, test_id: Option<&str>, x: f32, y: f32, w: f32, h: f32) -> LayoutNode {
    let mut n = LayoutNode::default();
    n.id = id;
    n.parent = 0;
    n.kind = ViewKind::View;
    n.bounds = Bounds::new(point(Points(x), Points(y)), Size::new(Points(w), Points(h)));
    n.test_id = test_id.map(std::sync::Arc::from);
    n
}

#[test]
fn failure_packet_bounds_diff_redacts_secrets_and_renders_som_svg() {
    let before: Vec<LayoutNode> = (1..=80)
        .map(|i| {
            node(
                i,
                Some(&format!("item-{i}")),
                10.0,
                (i as f32) * 10.0,
                80.0,
                20.0,
            )
        })
        .collect();
    let mut after: Vec<LayoutNode> = (1..=80)
        .map(|i| {
            node(
                i,
                Some(&format!("item-{i}")),
                12.0,
                (i as f32) * 10.0,
                80.0,
                20.0,
            )
        })
        .collect();
    after.push(node(999, Some("submit-button"), 20.0, 300.0, 120.0, 40.0));
    after.push(node(1000, Some("modal-backdrop"), 0.0, 0.0, 390.0, 844.0));

    let diagnostics = vec![RuntimeDiagnostic {
        level: DiagnosticLevel::Error,
        source: "console.error".into(),
        message: "Authorization: Bearer eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjMifQ.sig1234567890 failed with api_key=sk-live-secret1234567890".into(),
    }];

    let (mut packet, svg) = FailurePacket::build_with_svg(&FailurePacketInput {
        test_id: "checkout/submit",
        error_kind: Some(TestErrorKind::Covered),
        message: "id:submit-btn covered while using password=supersecretvalue",
        selector: Some("id:submit-btn"),
        before_nodes: &before,
        after_nodes: &after,
        target_box: Some(PacketRect {
            x: 20.0,
            y: 300.0,
            width: 120.0,
            height: 40.0,
        }),
        covering_box: Some(PacketRect {
            x: 0.0,
            y: 0.0,
            width: 390.0,
            height: 844.0,
        }),
        covering_label: Some("id:modal-backdrop"),
        diagnostics: &diagnostics,
        work_counts_delta: Some(WorkCountsDelta {
            builds: 12,
            layouts: 4,
            commits: 2,
            frames: 3,
        }),
        som_wireframe_path: None,
        viewport_width: 390.0,
        viewport_height: 844.0,
    });

    assert!(packet.tree_diff.len() <= MAX_DIFF_NODES);
    assert!(
        packet.truncated,
        "80+ changed nodes must mark truncated=true"
    );
    assert_eq!(packet.error_kind, "covered");
    assert!(
        packet
            .nearest_selectors
            .iter()
            .any(|h| h.selector == "id:submit-button"),
        "expected fuzzy selector match for id:submit-btn, got {:?}",
        packet.nearest_selectors
    );

    let json = packet.to_bounded_json().expect("bounded json");
    assert!(
        json.len() <= MAX_PACKET_BYTES,
        "packet exceeded 32 KiB: {} bytes",
        json.len()
    );
    assert!(
        !json.contains("supersecretvalue"),
        "password leaked: {json}"
    );
    assert!(!json.contains("sk-live-secret"), "api key leaked: {json}");
    assert!(!json.contains("eyJhbGciOi"), "JWT leaked: {json}");
    assert!(redact_secrets("Bearer abcdefghijklmnop").contains("[REDACTED]"));

    // SoM wireframe SVG checks: numbered marks + green target + red covering box.
    assert!(svg.starts_with("<svg "));
    assert!(svg.contains("data-som-mark=\"1\""));
    assert!(svg.contains("data-som-role=\"target\""));
    assert!(svg.contains("#22c55e"));
    assert!(svg.contains("data-som-role=\"covering\""));
    assert!(svg.contains("#ef4444"));

    let out_dir = std::env::temp_dir().join(format!(
        "nsh-testing-req06-artifacts-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&out_dir);
    let written = write_failure_artifacts(&out_dir, "checkout/submit", &mut packet, &svg).unwrap();
    assert!(written.packet_path.is_file());
    assert!(written.svg_path.is_file());
    let _ = std::fs::remove_dir_all(&out_dir);
}

#[test]
fn passing_test_writes_zero_failure_artifacts() {
    let dir = std::env::temp_dir().join(format!(
        "nsh-testing-req06-zero-on-pass-{}",
        std::process::id()
    ));
    let failure_dir = dir.join("failures");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let test_file = dir.join("pass.test.ts");
    std::fs::write(
        &test_file,
        r#"
import { test, expect } from "nsh/test";
test("passes cleanly", () => {
  expect(1 + 1).toBe(2);
});
"#,
    )
    .unwrap();

    set_artifact_dirs(Some(failure_dir.clone()), None);
    let run = TestRun {
        ui_sets: Vec::new(),
        compile: nsh_testing::compiler(Vec::new()),
        work_dir: dir.join(".nsh/test"),
        filters: Vec::new(),
        only_tests: None,
        bail: None,
        retry: 0,
        trace: None,
        host: None,
        target: None,
        page_host: None,
    };
    let results = run_file(&run, &test_file, &mut |_| {}).expect("run_file");
    set_artifact_dirs(None, None);

    assert_eq!(results.len(), 1);
    assert_eq!(results[0].status, TestStatus::Passed);
    assert!(
        !failure_dir.exists(),
        "passing tests must write 0 files into --failure-dir"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

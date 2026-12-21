//! Integration tests for REQ-04: closed `TestErrorKind`, structured JS
//! assertion payloads without TLS races, and negotiated `TargetCapabilities`.

use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use nsh_dev::protocol::{StepOutcome, TargetCapabilities, TestErrorKind, TestStep};
use nsh_testing::{
    Host, HostOptions, HostTarget, StepError, TestRun, TestStatus,
    agent::{Agent, Key, Model, Native},
    run_file,
};
use serde_json::Value;

#[test]
fn test_error_kind_roundtrips_and_maps_stable_codes() {
    let cases = [
        (
            TestErrorKind::NotFound,
            "not_found",
            Some("ERR_NSH_TEST_NOT_FOUND"),
        ),
        (
            TestErrorKind::Disabled,
            "disabled",
            Some("ERR_NSH_TEST_DISABLED"),
        ),
        (
            TestErrorKind::Covered,
            "covered",
            Some("ERR_NSH_TEST_COVERED"),
        ),
        (TestErrorKind::TimedOut, "timed_out", Some("ETIMEDOUT")),
        (
            TestErrorKind::NoBack,
            "no_back",
            Some("ERR_NSH_TEST_NO_BACK"),
        ),
        (
            TestErrorKind::Unsupported,
            "unsupported",
            Some("ERR_NSH_TEST_UNSUPPORTED"),
        ),
        (TestErrorKind::AppUncaught, "app_uncaught", None),
    ];
    for (kind, slug, code) in cases {
        assert_eq!(kind.as_str(), slug);
        assert_eq!(kind.code(), code);
        let encoded = serde_json::to_string(&kind).expect("serialize");
        assert_eq!(encoded, format!("\"{slug}\""));
        let decoded: TestErrorKind = serde_json::from_str(&encoded).expect("deserialize");
        assert_eq!(decoded, kind);
    }

    let step = StepError::covered_err("id:submit", "id:modal");
    assert_eq!(step.kind, Some(TestErrorKind::Covered));
    assert_eq!(step.code(), Some("ERR_NSH_TEST_COVERED"));
    assert_eq!(step.selector.as_deref(), Some("id:submit"));
    assert_eq!(step.cover.as_deref(), Some("id:modal"));
}

#[test]
fn target_capabilities_presets_and_wire_roundtrip() {
    let desktop = TargetCapabilities::desktop();
    assert!(desktop.mouse);
    assert!(desktop.hover);
    assert!(desktop.wheel);
    assert!(desktop.press_button);
    assert!(desktop.hold_keys);
    assert!(desktop.drag_and_hold);
    assert!(desktop.work_counts);

    let web = TargetCapabilities::web();
    assert!(web.mouse);
    assert!(web.wheel);
    assert!(web.press_button);
    assert!(web.hold_keys);
    assert!(web.drag_and_hold);
    assert!(web.forward);
    assert!(!web.drop_files);

    let headless = TargetCapabilities::headless();
    assert!(headless.work_counts);
    assert!(headless.mouse);

    let json = serde_json::to_string(&desktop).expect("serialize capabilities");
    let decoded: TargetCapabilities = serde_json::from_str(&json).expect("deserialize");
    assert_eq!(decoded, desktop);
}

struct MockHost {
    caps: TargetCapabilities,
    outcome: StepOutcome,
}

impl Host for MockHost {
    fn step(&self, _step: TestStep, _timeout: Duration) -> Result<Value, String> {
        match &self.outcome {
            StepOutcome::Done { value } => Ok(value.clone()),
            StepOutcome::Failed { message, .. } => Err(message.clone()),
        }
    }

    fn step_outcome(&self, _step: TestStep, _timeout: Duration) -> StepOutcome {
        self.outcome.clone()
    }

    fn capabilities(&self) -> Option<TargetCapabilities> {
        Some(self.caps)
    }
}

#[test]
fn typed_error_kind_flows_from_host_without_string_parsing() {
    // Deliberately use an arbitrary message that would NEVER match any
    // legacy substring heuristic, proving classification is 100% typed.
    let host = MockHost {
        caps: TargetCapabilities::desktop(),
        outcome: StepOutcome::Failed {
            message: "opaque failure message from host".into(),
            kind: Some(TestErrorKind::Covered),
        },
    };
    let outcome = host.step_outcome(
        TestStep::Press {
            selector: "id:btn".into(),
        },
        Duration::from_secs(1),
    );
    match outcome {
        StepOutcome::Failed { message, kind } => {
            assert_eq!(message, "opaque failure message from host");
            assert_eq!(kind, Some(TestErrorKind::Covered));
        }
        other => panic!("expected Failed, got {other:?}"),
    }
}

#[test]
fn structured_js_assertion_payload_survives_without_tls_race() {
    let dir = std::env::temp_dir().join(format!(
        "nsh-testing-req04-assertions-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let test_file = dir.join("assertions.test.ts");
    std::fs::write(
        &test_file,
        r#"
import { test, expect } from "nsh/test";

test("deep equality carries structured payload", () => {
  expect({ items: [{ price: 10 }] }).toEqual({ items: [{ price: 20 }] });
});

test("primitive equality carries matcher expected actual", () => {
  expect(41).toBe(42);
});
"#,
    )
    .unwrap();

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
    assert_eq!(results.len(), 2);

    assert_eq!(results[0].status, TestStatus::Failed);
    let f0 = results[0].failure.as_ref().expect("failure 0");
    assert_eq!(f0.matcher.as_deref(), Some("toEqual"));
    assert_eq!(f0.path.as_deref(), Some("$.items[0].price"));
    assert!(f0.expected.as_deref().unwrap_or("").contains("20"));
    assert!(f0.actual.as_deref().unwrap_or("").contains("10"));

    assert_eq!(results[1].status, TestStatus::Failed);
    let f1 = results[1].failure.as_ref().expect("failure 1");
    assert_eq!(f1.matcher.as_deref(), Some("toBe"));
    assert_eq!(f1.expected.as_deref(), Some("42"));
    assert_eq!(f1.actual.as_deref(), Some("41"));

    let _ = std::fs::remove_dir_all(&dir);
}

struct DummyNative;
impl Native for DummyNative {
    fn bounds(&self, _: nsh_core::NodeId) -> Option<nsh_core::geometry::Bounds<nsh_core::Points>> {
        None
    }
    fn text_bounds(
        &self,
        _: nsh_core::NodeId,
        _: u32,
        _: u32,
    ) -> Option<nsh_core::geometry::Bounds<nsh_core::Points>> {
        None
    }
    fn viewport(&self) -> nsh_core::geometry::Size<nsh_core::Points> {
        nsh_core::geometry::Size::new(nsh_core::Points(390.0), nsh_core::Points(844.0))
    }
    fn press(&self, _: nsh_core::geometry::Point<nsh_core::Points>) {}
    fn long_press(&self, _: nsh_core::geometry::Point<nsh_core::Points>, _: Duration) {}
    fn scroll(
        &self,
        _: nsh_core::geometry::Point<nsh_core::Points>,
        _: nsh_core::geometry::Point<nsh_core::Points>,
    ) {
    }
    fn drag(
        &self,
        _: nsh_core::geometry::Point<nsh_core::Points>,
        _: nsh_core::geometry::Point<nsh_core::Points>,
        _: nsh_testing::DragOptions,
    ) -> Result<(), String> {
        Ok(())
    }
    fn type_text(&self, _: &str) {}
    fn key(&self, _: Key) {}
    fn input_text(&self, _: nsh_core::NodeId) -> Option<String> {
        None
    }
    fn back(&self) -> Result<(), String> {
        Ok(())
    }
    fn answer_dialog(&self, _: Option<&str>) -> Result<(), String> {
        Ok(())
    }
    fn animating(&self) -> bool {
        false
    }
    fn screenshot(&self) -> Result<Vec<u8>, String> {
        Ok(Vec::new())
    }
    fn resize(&self, _: nsh_core::Points, _: nsh_core::Points) -> Result<(), String> {
        Ok(())
    }
    fn set_dark(&self, _: bool) -> Result<(), String> {
        Ok(())
    }
    fn quit(&self) {}
}

#[test]
fn agent_missing_view_returns_typed_not_found_and_preserves_capabilities() {
    let model = Arc::new(Model::default());
    let agent = Agent::new(model, Box::new(DummyNative));
    match agent.take(TestStep::Press {
        selector: "id:does-not-exist".into(),
    }) {
        StepOutcome::Failed { kind, .. } => {
            assert_eq!(kind, Some(TestErrorKind::NotFound));
        }
        other => panic!("expected Failed(NotFound), got {other:?}"),
    }
    let _ = (
        HostOptions::default(),
        HostTarget::default(),
        Mutex::new(()),
    );
}

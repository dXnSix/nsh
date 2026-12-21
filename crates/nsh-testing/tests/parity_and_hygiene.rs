//! Integration tests for REQ-05: `TestStep::WorkCounts`, `Native` parity
//! (`hold_keys`, `wheel`, `press_button`, `drag_and_hold`/`drop_at`), and
//! runtime hygiene diagnostics (`console.error`/`warn` + unhandled rejections).

use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use nsh_core::{
    EventKind, EventMask, MountBatch, MountItem, MouseButton, NodeId, Points, ROOT_ID, ViewKind,
    ViewProps,
    geometry::{Bounds, Point, Size, point},
};
use nsh_dev::protocol::{
    DiagnosticLevel, RuntimeDiagnostic, StepOutcome, TargetCapabilities, TestMouseButton, TestStep,
    TestWorkCounts,
};
use nsh_testing::{
    DragOptions, TestRun, TestStatus,
    agent::{Agent, Key, Model, Native},
    run_file,
};

struct RecordingNative {
    events: Arc<Mutex<Vec<String>>>,
}

impl RecordingNative {
    fn new() -> (Self, Arc<Mutex<Vec<String>>>) {
        let events = Arc::new(Mutex::new(Vec::new()));
        (
            Self {
                events: events.clone(),
            },
            events,
        )
    }

    fn record(&self, entry: impl Into<String>) {
        self.events.lock().unwrap().push(entry.into());
    }
}

impl Native for RecordingNative {
    fn capabilities(&self) -> TargetCapabilities {
        TargetCapabilities::desktop()
    }
    fn mouse(&self) -> bool {
        true
    }
    fn bounds(&self, id: NodeId) -> Option<Bounds<Points>> {
        if id == 10 {
            Some(Bounds::new(
                point(Points(10.0), Points(10.0)),
                Size::new(Points(100.0), Points(40.0)),
            ))
        } else if id == 11 {
            Some(Bounds::new(
                point(Points(10.0), Points(80.0)),
                Size::new(Points(100.0), Points(40.0)),
            ))
        } else {
            None
        }
    }
    fn text_bounds(&self, _: NodeId, _: u32, _: u32) -> Option<Bounds<Points>> {
        None
    }
    fn viewport(&self) -> Size<Points> {
        Size::new(Points(400.0), Points(600.0))
    }
    fn press(&self, at: Point<Points>) {
        self.record(format!("press:{:.0},{:.0}", at.x.0, at.y.0));
    }
    fn long_press(&self, _: Point<Points>, _: Duration) {}
    fn scroll(&self, _: Point<Points>, _: Point<Points>) {}
    fn drag(&self, _: Point<Points>, _: Point<Points>, _: DragOptions) -> Result<(), String> {
        Ok(())
    }
    fn drag_and_hold(
        &self,
        from: Point<Points>,
        to: Point<Points>,
        _: DragOptions,
    ) -> Result<(), String> {
        self.record(format!(
            "drag_and_hold:{:.0},{:.0}->{:.0},{:.0}",
            from.x.0, from.y.0, to.x.0, to.y.0
        ));
        Ok(())
    }
    fn drop_at(&self, at: Point<Points>) -> Result<(), String> {
        self.record(format!("drop_at:{:.0},{:.0}", at.x.0, at.y.0));
        Ok(())
    }
    fn hold_keys(&self, keys: &str, down: bool) -> Result<(), String> {
        self.record(format!("hold_keys:{keys}:{down}"));
        Ok(())
    }
    fn wheel(&self, at: Point<Points>, delta: Point<Points>) -> Result<(), String> {
        self.record(format!(
            "wheel:{:.0},{:.0}:{:.0},{:.0}",
            at.x.0, at.y.0, delta.x.0, delta.y.0
        ));
        Ok(())
    }
    fn press_button(&self, at: Point<Points>, button: MouseButton) -> Result<(), String> {
        self.record(format!(
            "press_button:{button:?}:{:.0},{:.0}",
            at.x.0, at.y.0
        ));
        Ok(())
    }
    fn type_text(&self, _: &str) {}
    fn key(&self, _: Key) {}
    fn input_text(&self, _: NodeId) -> Option<String> {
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
    fn resize(&self, _: Points, _: Points) -> Result<(), String> {
        Ok(())
    }
    fn set_dark(&self, _: bool) -> Result<(), String> {
        Ok(())
    }
    fn quit(&self) {}
}

#[test]
fn agent_routes_desktop_parity_steps_and_diagnostics() {
    let model = Arc::new(Model::default());
    let mut events = EventMask::default();
    events.set(EventKind::Press, true);
    let props1 = ViewProps {
        test_id: Some("source".into()),
        ..Default::default()
    };
    let props2 = ViewProps {
        test_id: Some("target".into()),
        ..Default::default()
    };
    model.apply(&MountBatch {
        items: vec![
            MountItem::Create {
                id: 10,
                kind: ViewKind::View,
            },
            MountItem::Create {
                id: 11,
                kind: ViewKind::View,
            },
            MountItem::Insert {
                parent: ROOT_ID,
                child: 10,
                before: None,
            },
            MountItem::Insert {
                parent: ROOT_ID,
                child: 11,
                before: None,
            },
            MountItem::Frame {
                id: 10,
                frame: Bounds::new(
                    point(Points(10.0), Points(10.0)),
                    Size::new(Points(100.0), Points(40.0)),
                ),
            },
            MountItem::Frame {
                id: 11,
                frame: Bounds::new(
                    point(Points(10.0), Points(80.0)),
                    Size::new(Points(100.0), Points(40.0)),
                ),
            },
            MountItem::ViewProps {
                id: 10,
                props: Box::new(props1),
            },
            MountItem::ViewProps {
                id: 11,
                props: Box::new(props2),
            },
            MountItem::Events { id: 10, events },
            MountItem::Events { id: 11, events },
        ],
    });
    model.diagnostic(log::Level::Warn, "console.warn", "deprecated token");
    model.diagnostic(log::Level::Error, "unhandled_rejection", "boom");

    let (native, events) = RecordingNative::new();
    let agent = Agent::new(model, Box::new(native));

    assert!(matches!(
        agent.take(TestStep::HoldKeys {
            keys: "shift".into(),
            down: true,
        }),
        StepOutcome::Done { .. }
    ));
    assert!(matches!(
        agent.take(TestStep::Wheel {
            selector: "id:source".into(),
            x: 0.0,
            y: 120.0,
        }),
        StepOutcome::Done { .. }
    ));
    assert!(matches!(
        agent.take(TestStep::PressButton {
            selector: "id:source".into(),
            button: TestMouseButton::Middle,
            x: None,
            y: None,
        }),
        StepOutcome::Done { .. }
    ));
    assert!(matches!(
        agent.take(TestStep::DragAndHold {
            selector: "id:source".into(),
            x: 0.0,
            y: 70.0,
            hold_ms: None,
        }),
        StepOutcome::Done { .. }
    ));
    assert!(matches!(
        agent.take(TestStep::Drop),
        StepOutcome::Done { .. }
    ));
    assert!(matches!(
        agent.take(TestStep::HoldKeys {
            keys: "shift".into(),
            down: false,
        }),
        StepOutcome::Done { .. }
    ));

    let log = events.lock().unwrap().clone();
    assert_eq!(
        log,
        vec![
            "hold_keys:shift:true",
            "wheel:60,30:0,120",
            "press_button:Middle:60,30",
            "drag_and_hold:60,30->60,100",
            "drop_at:60,100",
            "hold_keys:shift:false",
        ]
    );

    match agent.take(TestStep::Diagnostics) {
        StepOutcome::Done { value } => {
            let diags: Vec<RuntimeDiagnostic> = serde_json::from_value(value).unwrap();
            assert_eq!(diags.len(), 2);
            assert_eq!(diags[0].level, DiagnosticLevel::Warn);
            assert_eq!(diags[0].source, "console.warn");
            assert_eq!(diags[1].level, DiagnosticLevel::Error);
            assert_eq!(diags[1].source, "unhandled_rejection");
        }
        other => panic!("expected Diagnostics Done, got {other:?}"),
    }

    // Verify TestWorkCounts wire serialization round-trip.
    let mut wc = TestWorkCounts::default();
    wc.ops = 14;
    wc.commits = 3;
    wc.layouts = 5;
    let encoded = serde_json::to_value(wc).unwrap();
    let decoded: TestWorkCounts = serde_json::from_value(encoded).unwrap();
    assert_eq!(decoded, wc);
}

#[test]
fn headless_captures_work_counts_and_runtime_diagnostics() {
    let dir =
        std::env::temp_dir().join(format!("nsh-testing-req05-hygiene-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("nsh.json"), "{}").unwrap();

    let app_file = dir.join("App.tsx");
    std::fs::write(
        &app_file,
        r#"
import { mount, signal, Text, View } from "nsh";

function App() {
  const count = signal(0);
  return (
    <View testID="root">
      <View
        testID="bump"
        onPress={() => {
          count.set(count() + 1);
          console.warn("warn-from-press");
          console.error("error-from-press");
          Promise.reject(new Error("unhandled-from-press"));
        }}
      >
        <Text testID="label">{() => `Count ${count()}`}</Text>
      </View>
    </View>
  );
}

mount(App);
"#,
    )
    .unwrap();

    let test_file = dir.join("App.test.ts");
    std::fs::write(
        &test_file,
        r#"
import { test, expect, open } from "nsh/test";

test("workCounts increments and failure collects runtime diagnostics", async () => {
  const app = await open("./App.tsx");
  const before = await app.workCounts();
  await app.press("id:bump");
  const after = await app.workCounts();
  expect(after.commits).toBeGreaterThanOrEqual(before.commits);
  expect(after.ops).toBeGreaterThan(before.ops);
  // Trigger a controlled failure so `Failure.diagnostics` is inspected.
  expect("seen").toBe("force-failure");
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
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].status, TestStatus::Failed);
    let failure = results[0].failure.as_ref().expect("failure");
    let sources: Vec<&str> = failure
        .diagnostics
        .iter()
        .map(|d| d.source.as_str())
        .collect();
    assert!(
        sources.contains(&"console.warn"),
        "expected console.warn in {sources:?} (failure: {})",
        failure.message
    );
    assert!(
        sources.contains(&"console.error"),
        "expected console.error in {sources:?}"
    );
    assert!(
        sources.contains(&"unhandled_rejection"),
        "expected unhandled_rejection in {sources:?}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

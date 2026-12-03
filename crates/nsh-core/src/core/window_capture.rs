//! Window captures in the core ([`crate::desktop::DesktopCommand::CaptureWindow`]):
//! each request is validated, sent to the platform on the target window's node,
//! and answered once by its reply ([`crate::desktop::WindowEvent::Capture`]) or
//! its deadline ([`TIMEOUT`]).
//!
//! Request ids are unique in the process, not per core: a platform may still
//! answer a capture a replaced core (a hot reload's) asked for, and that
//! answer must not settle a new core's request of the same number.

use std::{
    rc::Rc,
    sync::atomic::{AtomicU32, Ordering},
    time::Duration,
};

use rustc_hash::FxHashMap;

use super::Core;
use crate::{
    Command, NodeId,
    desktop::{DesktopCommand, WindowCaptureFailure, WindowCaptureImage},
    element::{
        JsError, codes,
        task::{self, Action, AnswerSlot, Task},
    },
    geometry::{Bounds, Points},
    platform::Idiom,
};

/// How long a platform has to answer a [`DesktopCommand::CaptureWindow`]
/// before the core rejects the request with `ERR_TIMED_OUT`.
const TIMEOUT: Duration = Duration::from_secs(15);

/// Maximum number of concurrent in-flight window captures.
const MAX_PENDING: usize = 16;

type Slot = AnswerSlot<Result<WindowCaptureImage, JsError>>;

struct Pending {
    answer: Slot,
    _deadline: Task<()>,
}

#[derive(Default)]
pub(super) struct Captures {
    pending: FxHashMap<u32, Pending>,
}

impl Captures {
    #[cfg(test)]
    pub(super) fn is_empty(&self) -> bool {
        self.pending.is_empty()
    }
}

/// The next request id, never 0.
fn next_id() -> u32 {
    static NEXT: AtomicU32 = AtomicU32::new(1);
    loop {
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        if id != 0 {
            return id;
        }
    }
}

impl<M: crate::TextEngine> Core<M> {
    /// `WindowRef.capture`: settles JS promise `call` with the captured PNG
    /// metadata or rejects with an error.
    pub(super) fn start_js_window_capture(
        &mut self,
        window: NodeId,
        call: u32,
        rect: Option<Bounds<Points>>,
    ) {
        use crate::element::{Answer, IntoThrown, ToJs};
        let (answer, slot) = Answer::new();
        self.start_window_capture(window, rect, slot);
        let executor = Rc::downgrade(&self.components.executor);
        task::spawn_raw(
            &self.components.executor,
            crate::ROOT_ID,
            Box::pin(async move {
                let result = answer
                    .await
                    .map(|image| Box::new(image) as Box<dyn ToJs>)
                    .map_err(IntoThrown::into_thrown);
                if let Some(executor) = executor.upgrade() {
                    executor.act(Action::Return(call, result));
                }
            }),
        );
    }

    /// Checks `window` and `rect`, then queues [`DesktopCommand::CaptureWindow`];
    /// `answer` gets the captured image or why there is none.
    pub(super) fn start_window_capture(
        &mut self,
        window: NodeId,
        rect: Option<Bounds<Points>>,
        answer: Slot,
    ) {
        let env = &self.components.environment;
        if !env.os.is_desktop() || env.idiom == Idiom::Terminal {
            answer.borrow_mut().deliver(Err(JsError::Error(
                "window capture is only available on desktops".into(),
            )
            .with_code(codes::UNAVAILABLE)));
            return;
        }
        if let Some(rect) = rect {
            let x = rect.origin.x.0;
            let y = rect.origin.y.0;
            let w = rect.size.width.0;
            let h = rect.size.height.0;
            if !x.is_finite() || !y.is_finite() || !w.is_finite() || !h.is_finite() {
                answer.borrow_mut().deliver(Err(JsError::Error(
                    "capture rect must have finite coordinates".into(),
                )));
                return;
            }
            if w <= 0.0 || h <= 0.0 {
                answer.borrow_mut().deliver(Err(JsError::Error(
                    "capture rect must have positive width and height".into(),
                )));
                return;
            }
        }
        if window != crate::ROOT_ID {
            let alive = self
                .key(window)
                .is_ok_and(|k| self.nodes[k as usize].parent != super::NO_KEY);
            if !alive {
                answer
                    .borrow_mut()
                    .deliver(Err(JsError::Error("the window is closed".into())));
                return;
            }
        }
        if self.components.window_captures.pending.len() >= MAX_PENDING {
            answer.borrow_mut().deliver(Err(JsError::Error(
                "too many window captures at once".into(),
            )
            .with_code(codes::QUOTA_EXCEEDED)));
            return;
        }
        let id = next_id();
        let deadline = task::act_after(
            &self.components.executor,
            crate::ROOT_ID,
            TIMEOUT,
            Action::WindowCaptureTimeout(id),
        );
        self.components.window_captures.pending.insert(
            id,
            Pending {
                answer,
                _deadline: deadline,
            },
        );
        self.commands.push((
            window,
            Command::Desktop(Box::new(DesktopCommand::CaptureWindow { id, rect })),
        ));
    }

    /// The platform's reply to a [`DesktopCommand::CaptureWindow`].
    pub(super) fn answer_window_capture(
        &mut self,
        id: u32,
        result: &Result<WindowCaptureImage, WindowCaptureFailure>,
    ) {
        if let Some(pending) = self.components.window_captures.pending.remove(&id) {
            pending
                .answer
                .borrow_mut()
                .deliver(result.clone().map_err(WindowCaptureFailure::into_error));
        }
    }

    /// A capture the platform has not answered in time fails; its answer,
    /// if it ever comes, is dropped.
    pub(super) fn timeout_window_capture(&mut self, id: u32) {
        if let Some(pending) = self.components.window_captures.pending.remove(&id) {
            pending.answer.borrow_mut().deliver(Err(JsError::Error(
                "the platform did not capture the window in time".into(),
            )
            .with_code(codes::TIMED_OUT)));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        Core, EventKind, EventPayload, MountItem, Op, ROOT_ID, Tag,
        core::tests::FakeEngine,
        desktop::{OpenWindow, WindowEvent, WindowOptions},
        element::{Environment, JsEvent, Thrown},
        geometry::{point, px, size},
        platform::Os,
    };

    fn desktop_core() -> Core<FakeEngine> {
        let mut core = Core::new(FakeEngine::default(), size(px(800.0), px(600.0)));
        core.set_environment(Environment {
            os: Os::Windows,
            ..Environment::default()
        });
        core
    }

    #[test]
    fn desktop_window_capture_dispatches_and_settles_js_promise() {
        let mut core = desktop_core();
        let win: NodeId = 10;
        let open = OpenWindow {
            options: WindowOptions::new("studio"),
            ..OpenWindow::default()
        };
        for op in [
            Op::Create {
                id: win,
                tag: Tag::Modal,
            },
            Op::Insert {
                parent: ROOT_ID,
                child: win,
                before: None,
            },
            Op::Command {
                id: win,
                command: Command::Desktop(Box::new(DesktopCommand::OpenWindow(Box::new(open)))),
            },
        ] {
            core.apply(op).expect("open window");
        }
        let _ = core.commit();

        let rect = Bounds::new(point(px(10.0), px(20.0)), size(px(100.0), px(50.0)));
        core.apply(Op::CaptureWindow {
            id: win,
            call: 42,
            rect: Some(rect),
        })
        .expect("capture op");
        let batch = core.commit().expect("commit capture");
        let captured: Vec<_> = batch
            .items
            .iter()
            .filter_map(|item| match item {
                MountItem::Command {
                    id,
                    command: Command::Desktop(desktop),
                } => match desktop.as_ref() {
                    DesktopCommand::CaptureWindow {
                        id: req_id,
                        rect: req_rect,
                    } => Some((*id, *req_id, *req_rect)),
                    _ => None,
                },
                _ => None,
            })
            .collect();
        assert_eq!(captured.len(), 1);
        let (target_node, req_id, req_rect) = captured[0];
        assert_eq!(target_node, win);
        assert_eq!(req_rect, Some(rect));

        let image = WindowCaptureImage {
            url: "data:image/png;base64,AAAA".into(),
            width: 150,
            height: 75,
            scale_factor: 1.5,
        };
        assert!(core.component_event(
            win,
            EventKind::Window,
            &EventPayload::Window(Box::new(WindowEvent::Capture {
                id: req_id,
                result: Ok(image),
            })),
        ));
        assert!(core.components.window_captures.is_empty());
        core.run_component_tasks();
        let _ = core.commit();

        let mut events = Vec::new();
        core.take_events(&mut events);
        assert!(
            events.iter().any(|e| matches!(
                e,
                JsEvent::Reply {
                    call: 42,
                    result: Ok(_)
                }
            )),
            "expected Reply Ok for call 42, got {events:?}"
        );
    }

    #[test]
    fn desktop_window_capture_rejects_closed_window_and_non_desktop() {
        let mut core = desktop_core();
        // Node 999 does not exist (closed window): rejects immediately without queuing a command.
        core.apply(Op::CaptureWindow {
            id: 999,
            call: 7,
            rect: None,
        })
        .expect("apply closed capture");
        let batch = core.commit();
        let has_capture_cmd = batch.is_some_and(|b| {
            b.items.iter().any(|item| {
                matches!(
                    item,
                    MountItem::Command {
                        command: Command::Desktop(d),
                        ..
                    } if matches!(d.as_ref(), DesktopCommand::CaptureWindow { .. })
                )
            })
        });
        assert!(!has_capture_cmd);
        core.run_component_tasks();
        let mut events = Vec::new();
        core.take_events(&mut events);
        assert!(
            events.iter().any(|e| matches!(
                e,
                JsEvent::Reply {
                    call: 7,
                    result: Err(err)
                } if err.message().contains("closed")
            )),
            "expected closed-window rejection, got {events:?}"
        );

        // Non-desktop OS rejects with ERR_FEATURE_UNAVAILABLE_ON_PLATFORM.
        let mut mobile = Core::new(FakeEngine::default(), size(px(400.0), px(800.0)));
        mobile.set_environment(Environment {
            os: Os::Ios,
            ..Environment::default()
        });
        mobile
            .apply(Op::CaptureWindow {
                id: ROOT_ID,
                call: 8,
                rect: None,
            })
            .expect("apply mobile capture");
        mobile.run_component_tasks();
        let _ = mobile.commit();
        let mut events = Vec::new();
        mobile.take_events(&mut events);
        assert!(
            events.iter().any(|e| matches!(
                e,
                JsEvent::Reply {
                    call: 8,
                    result: Err(Thrown::Fields(fields))
                } if fields.fields.iter().any(|(k, v)| *k == "code" && v == codes::UNAVAILABLE)
            )),
            "expected ERR_FEATURE_UNAVAILABLE_ON_PLATFORM, got {events:?}"
        );
    }
}

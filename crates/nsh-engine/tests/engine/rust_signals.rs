//! A JS signal Rust makes and writes (`CallCx::signal`, `JsSignal`),
//! through an engine: a synchronous call returns it, JS reads it tracked
//! (an effect follows it), and Rust writes it inside a call (on the spot),
//! from a core task between JS's turns, and from the drop of a value JS
//! disposes (`dispose()` runs as a call from JS: what the drop calls back
//! runs on the spot).

use std::{cell::RefCell, time::Duration};

use nsh_core::{element::Registry, prelude::*};

use crate::rust_classes::{shown, start};

thread_local! {
    /// The signal `Counter.make` made.
    static COUNT: RefCell<Option<JsSignal<f64>>> = const { RefCell::new(None) };
}

fn write(value: f64) {
    COUNT.with_borrow(|count| {
        if let Some(count) = count {
            count.set(value);
        }
    });
}

/// A count Rust keeps for JS.
#[module]
pub(crate) struct Counter;

#[module]
impl Counter {
    /// A new signal holding `start`, kept to write.
    pub(crate) fn make(start: f64, cx: CallCx) -> Result<JsSignal<f64>, String> {
        let count = cx.signal(start).map_err(|error| error.0)?;
        COUNT.with_borrow_mut(|kept| *kept = Some(count.clone()));
        Ok(count)
    }

    /// Writes `value` inside this call.
    pub(crate) fn set_now(value: f64) {
        write(value);
    }

    /// Writes `value` from a core task, after a timer.
    pub(crate) fn set_later(value: f64) {
        let started = start_task(async move {
            timer(Duration::from_millis(1)).await;
            write(value);
        });
        assert!(started.is_ok(), "the task starts in a call");
    }
}

/// Writes the count when it goes.
#[class]
pub(crate) struct Writer {
    value: f64,
}

impl Drop for Writer {
    fn drop(&mut self) {
        write(self.value);
    }
}

#[class]
impl Writer {
    /// A writer of `value`, written when it goes.
    pub(crate) fn new(value: f64) -> Self {
        Self { value }
    }
}

fn set() -> Registry {
    let mut r = Registry::ui_set("test/rust-signals");
    r.module::<Counter>().class::<Writer>();
    r
}

const APP: &str = r#"import { effect, mount, signal, Text } from "nsh";
import { Counter, Writer } from "test/rust-signals";

const shown = signal("waiting");
const seen = [];
const count = Counter.make(1);
effect(() => seen.push(count()));
Counter.setNow(2);
Counter.setLater(3);
setTimeout(() => {
  new Writer(4).dispose();
  const disposed = count();
  shown.set(`done ${seen.join(",")} ${disposed}`);
}, 50);
mount(() => <Text>{shown()}</Text>);
"#;

#[test]
fn rust_writes_a_signal_it_made_for_js() {
    let (_engine, rx) = start(APP, vec![set()]);
    assert_eq!(shown(&rx, "done"), "done 1,2,3,4 4");
}

#[derive(Debug, Clone, PartialEq, Props)]
pub(crate) struct MirrorScopeProps {
    pub width: Prop<f64>,
    #[prop(lazy)]
    pub children: Prop<Children>,
}

#[derive(Clone, Copy)]
struct ScopedWidth(Signal<f64>);

#[component]
pub(crate) fn MirrorScope(props: MirrorScopeProps, _cx: Scope<NoEvent>) -> impl IntoElement {
    let current = signal(props.width.get_untracked());
    let width = props.width;
    effect(move || {
        current.set(width.get());
    });
    provide_context(ScopedWidth(current));
    view().child(props.children)
}

#[module]
pub(crate) struct MirrorHooks;

#[module]
impl MirrorHooks {
    pub(crate) fn use_scoped_width(cx: CallCx) -> Result<JsSignal<f64>, String> {
        let initial =
            cx.with_owner(|| untracked(|| use_context::<ScopedWidth>().map_or(0.0, |s| s.0.get())));
        let js_sig = cx.signal(initial).map_err(|e| e.0)?;
        let mirror = js_sig.clone();
        let prev = RefCell::new(initial);
        cx.with_owner(move || {
            let source = use_context::<ScopedWidth>().map(|s| s.0);
            if let Some(source) = source {
                effect(move || {
                    let next = source.get();
                    let mut last = prev.borrow_mut();
                    if *last != next {
                        *last = next;
                        mirror.set(next);
                    }
                });
            }
        });
        Ok(js_sig)
    }
}

#[test]
fn js_signal_set_synchronously_during_core_apply_drains_ops_in_same_turn() {
    use nsh_core::{EventKind, EventPayload, MountItem};

    let mut r = Registry::ui_set("test/mirror-scope");
    r.register::<MirrorScope>().module::<MirrorHooks>();

    let app = r#"import { mount, signal, Text, View } from "nsh";
import { MirrorHooks, MirrorScope } from "test/mirror-scope";

const simWidth = signal(480);

function Child() {
  const w = MirrorHooks.useScopedWidth();
  return <Text>{`width=${w()}`}</Text>;
}

mount(() => (
  <View testID="toggle" onPress={() => simWidth.set(1024)}>
    <MirrorScope width={simWidth()}>
      <Child />
    </MirrorScope>
  </View>
));
"#;

    let (engine, rx) = start(app, vec![r]);
    let mut toggle_id = None;
    let mut saw_initial = false;
    while !saw_initial {
        let batch = rx
            .recv_timeout(Duration::from_secs(5))
            .expect("initial mount batch");
        for item in &batch.items {
            if let MountItem::ViewProps { id, props } = item
                && props.test_id.as_deref() == Some("toggle")
            {
                toggle_id = Some(*id);
            }
            if let MountItem::Text { text, .. } = item
                && text.text == "width=480"
            {
                saw_initial = true;
            }
        }
    }
    let toggle_id = toggle_id.expect("toggle view id");

    // Dispatch a single Press event with no timers or follow-up turns:
    // JS sets `simWidth(1024)` -> `core.apply` updates `MirrorScope` prop ->
    // Rust effect calls `JsSignal::set(1024)` synchronously -> JS updates
    // `<Text>` and enqueues DOM `Op`s which MUST drain in the same turn.
    engine
        .control()
        .dispatch_event(toggle_id, EventKind::Press, EventPayload::None);
    assert_eq!(shown(&rx, "width=1024"), "width=1024");
}

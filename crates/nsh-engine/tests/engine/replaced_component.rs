//! A Rust component of a TSX app placed again somewhere else goes on with
//! its state, though the component it was in is gone: a dock's panel when a
//! new layout makes the split around it again, and an element the app keeps
//! while the component around it hides.

use std::time::{Duration, Instant};

use crossbeam_channel::Receiver;
use nsh_core::{
    EventKind, EventPayload, MountBatch, MountItem, NodeId, element::Registry, prelude::*,
};
use nsh_engine::{Engine, Environment};

use crate::components::start_with_sets;

/// What a [`Tally`] shows before its count.
#[derive(Debug, Clone, PartialEq, Props)]
pub(crate) struct TallyProps {
    /// Shown before the count.
    #[prop(default)]
    pub(crate) label: Prop<SharedString>,
}

/// Counts its presses.
#[component]
pub(crate) fn Tally(props: TallyProps) -> impl IntoElement {
    let count = signal(0);
    view()
        .on_press(move |_: &()| count.update(|n| *n += 1))
        .child(text(move || {
            format!("{} {}", props.label.get(), count.get())
        }))
}

/// What a [`Frame`] holds.
#[derive(Debug, Clone, PartialEq, Props)]
pub(crate) struct FrameProps {
    /// Placed in it.
    pub(crate) children: Children,
}

/// Places its children.
#[component]
pub(crate) fn Frame(props: FrameProps) -> impl IntoElement {
    view().child(props.children)
}

fn set() -> Registry {
    let mut r = Registry::ui_set("test/replaced");
    r.register::<Tally>().register::<Frame>();
    r
}

struct App {
    engine: Engine,
    rx: Receiver<MountBatch>,
    items: Vec<MountItem>,
}

impl App {
    fn start(source: &str) -> Self {
        let (engine, rx) = start_with_sets(source, Environment::default(), None, None, vec![set()]);
        Self {
            engine,
            rx,
            items: Vec::new(),
        }
    }

    /// The texts shown last, by node.
    fn shows(&self, wanted: &str) -> bool {
        let mut seen = Vec::new();
        self.items.iter().rev().any(|i| match i {
            MountItem::Text { id, text, .. } if !seen.contains(id) => {
                seen.push(*id);
                text.text == wanted
            }
            _ => false,
        })
    }

    #[track_caller]
    fn wait(&mut self, wanted: &str) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !self.shows(wanted) {
            let Ok(batch) = self.rx.recv_deadline(deadline) else {
                panic!("{wanted:?} never showed");
            };
            self.items.extend(batch.items);
        }
    }

    fn view(&self, test_id: &str) -> NodeId {
        self.items
            .iter()
            .rev()
            .find_map(|i| match i {
                MountItem::ViewProps { id, props } if props.test_id.as_deref() == Some(test_id) => {
                    Some(*id)
                }
                _ => None,
            })
            .unwrap_or_else(|| panic!("no view {test_id}"))
    }

    fn press(&self, test_id: &str) {
        self.engine.control().dispatch_event(
            self.view(test_id),
            EventKind::Press,
            EventPayload::None,
        );
    }
}

const DOCK: &str = r#"import { mount, signal, Text, View } from "nsh";
import { DockArea } from "nsh/base";
import { Frame, Tally } from "test/replaced";

const doc = { type: "tabs", panels: ["doc"] };
const settings = { type: "tabs", panels: ["settings"] };
const split = (...children) => ({ center: { type: "split", axis: "horizontal", children } });
const label = signal("en");
const layout = signal(split(doc));

mount(() => (
  <View style={{ width: 800, height: 600 }}>
    <View testID="label" onPress={() => label.set(label() === "en" ? "hr" : "en")} />
    <View testID="open" onPress={() => layout.set(split(doc, settings))} />
    <View testID="close" onPress={() => layout.set(split(doc))} />
    <Text>{`panels ${layout().center.children.length}`}</Text>
    <DockArea
      style={{ flex: 1 }}
      layout={layout()}
      renderPanel={(panel) => (
        <View>
          <Tally testID={`${panel.id}-tally`} label={`${panel.id} ${label()}`} />
          <Frame><Tally testID={`${panel.id}-framed`} label={`${panel.id} framed ${label()}`} /></Frame>
        </View>
      )}
    />
  </View>
));
"#;

/// A whole new layout makes the splits of the dock again; a panel in both
/// keeps its content, whose components follow the app's signals and keep
/// their state.
#[test]
fn a_docks_panel_goes_on_in_the_split_a_new_layout_makes() {
    let mut app = App::start(DOCK);
    app.wait("doc en 0");
    app.wait("doc framed en 0");
    app.press("doc-tally");
    app.press("doc-framed");
    app.wait("doc en 1");
    app.wait("doc framed en 1");
    app.press("open");
    app.wait("settings framed en 0");
    app.press("label");
    app.wait("settings hr 0");
    app.wait("doc hr 1");
    app.wait("doc framed hr 1");
    app.press("doc-framed");
    app.wait("doc framed hr 2");
    app.press("close");
    app.wait("panels 1");
    app.press("label");
    app.wait("doc en 1");
    app.wait("doc framed en 2");
}

const KEPT: &str = r#"import { mount, signal, Text, View } from "nsh";
import { Frame, Tally } from "test/replaced";

const label = signal("en");
const open = signal(true);

function App() {
  const kept = <Tally testID="kept" label={label()} />;
  return (
    <View>
      <View testID="label" onPress={() => label.set(label() === "en" ? "hr" : "en")} />
      <View testID="toggle" onPress={() => open.set(!open())} />
      <Text>{`open ${open()}`}</Text>
      <If when={open()}><Frame>{kept}</Frame></If>
    </View>
  );
}

mount(App);
"#;

/// An element the app keeps, in a component that hides: shown in the next
/// one, it has its state and what changed meanwhile.
#[test]
fn an_element_the_app_keeps_goes_on_in_the_next_component_around_it() {
    let mut app = App::start(KEPT);
    app.wait("en 0");
    app.press("kept");
    app.wait("en 1");
    app.press("toggle");
    app.wait("open false");
    app.press("label");
    app.press("toggle");
    app.wait("open true");
    app.wait("hr 1");
    app.press("label");
    app.wait("en 1");
}

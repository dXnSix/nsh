//! `<Each>` in a scroll view that culls its content: the rows far from the
//! viewport are rendered as they come near, and changes of the array
//! reach rows rendered and rows waiting alike.

use std::{
    collections::HashMap,
    sync::mpsc,
    time::{Duration, Instant},
};

use nsh_core::{ApproxTextEngine, MountBatch, MountItem, NodeId, Size, ViewKind, geometry::px};
use nsh_engine::{Bundle, Engine, EngineConfig, MountSink};

/// Sends batches to the test, and answers a request for a display frame
/// at once.
struct Sink(
    mpsc::Sender<MountBatch>,
    std::sync::Arc<std::sync::OnceLock<nsh_engine::EngineControl>>,
);

impl MountSink for Sink {
    fn submit(&self, batch: MountBatch) {
        let _ = self.0.send(batch);
    }

    fn request_frame(&self) {
        if let Some(control) = self.1.get() {
            control.frame();
        }
    }
}

/// 2000 rows of 50 counting their renders; scrolled past 20 005 the first
/// time, the array loses item 402, gains `fresh` at 401 and swaps items
/// 1500 and 1501 (not rendered yet).
const APP: &str = r#"
import { mount, Scroll, signal, Text, View } from "nsh";
const items = signal(Array.from({ length: 2000 }, (_, i) => `item ${i}`));
const rendered = signal(0);
let updated = false;
function App() {
  return (
    <View style={{ flex: 1 }}>
      <Text>{`rendered ${rendered()}`}</Text>
      <Scroll
        style={{ flex: 1 }}
        onScroll={(e) => {
          if (updated || e.offset.y < 20005) return;
          updated = true;
          items.update((a) => {
            const b = a.slice();
            b.splice(402, 1);
            b.splice(401, 0, "fresh");
            [b[1500], b[1501]] = [b[1501], b[1500]];
            return b;
          });
        }}
      >
        <Each of={items()}>
          {(item) => {
            rendered.update((n) => n + 1);
            return <Text style={{ height: 50 }}>{item()}</Text>;
          }}
        </Each>
      </Scroll>
    </View>
  );
}
mount(App);
"#;

/// What the batches so far showed: each text view's text and frame, the
/// views taken out or deleted, and the last count of renders.
#[derive(Default)]
struct Seen {
    texts: HashMap<NodeId, String>,
    frames: HashMap<NodeId, f32>,
    deleted: Vec<NodeId>,
    rendered: usize,
    scroll: Option<NodeId>,
}

impl Seen {
    /// Takes batches until the row showing `text` is laid out, which a busy
    /// machine takes long over, then the ones that follow it.
    fn take(&mut self, rx: &mpsc::Receiver<MountBatch>, text: &str) {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let wait = if self.y(text).is_some() {
                Duration::from_millis(500)
            } else {
                deadline.saturating_duration_since(Instant::now())
            };
            let Ok(batch) = rx.recv_timeout(wait) else {
                break;
            };
            for item in batch.items {
                match item {
                    MountItem::Create {
                        id,
                        kind: ViewKind::Scroll,
                    } => {
                        self.scroll.get_or_insert(id);
                    }
                    MountItem::Text { id, text, .. } => {
                        if let Some(n) = text.text.strip_prefix("rendered ") {
                            self.rendered = n.parse().unwrap();
                        } else {
                            self.texts.insert(id, text.text.clone());
                        }
                    }
                    MountItem::Frame { id, frame } => {
                        self.frames.insert(id, frame.origin.y.0);
                    }
                    MountItem::Delete { id } | MountItem::Remove { id } => self.deleted.push(id),
                    _ => {}
                }
            }
        }
    }

    /// The text view showing `text`.
    fn view(&self, text: &str) -> Option<NodeId> {
        self.texts
            .iter()
            .find_map(|(&id, t)| (t == text).then_some(id))
    }

    /// Where the text view showing `text` is in the content.
    fn y(&self, text: &str) -> Option<f32> {
        self.view(text).and_then(|id| self.frames.get(&id).copied())
    }
}

fn start_with(app: &str) -> (Engine, mpsc::Receiver<MountBatch>, std::path::PathBuf) {
    static APPS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let dir = crate::temporary_root().join(format!(
        "nsh-lazy-each-{}-{}",
        std::process::id(),
        APPS.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let entry = dir.join("App.tsx");
    std::fs::write(&entry, app).unwrap();
    let bundle = nsh_bundler::bundle(&nsh_bundler::BundleOptions {
        entry,
        minify: false,
        split: false,
        ui_sets: vec![nsh_base::registry().into()],
        ..Default::default()
    })
    .unwrap();
    let bytecode = nsh_js::compile_bytecode(&bundle.code, false).unwrap();
    let mut config = EngineConfig::new(nsh_engine::App::Js(
        // SAFETY: compiled just now by this runtime.
        unsafe { Bundle::bytecode(bytecode) },
    ));
    config.viewport = Size::new(px(320.0), px(500.0));
    config.content_culling = true;
    let (tx, rx) = mpsc::channel();
    let control = std::sync::Arc::new(std::sync::OnceLock::new());
    let engine = Engine::start(config, || ApproxTextEngine, Sink(tx, control.clone())).unwrap();
    let _ = control.set(engine.control());
    engine.control().frame();
    (engine, rx, dir)
}

fn start() -> (Engine, mpsc::Receiver<MountBatch>, std::path::PathBuf) {
    start_with(APP)
}

#[test]
fn each_in_a_culling_scroll_view_renders_rows_as_they_come_near() {
    let (engine, rx, dir) = start();
    let mut seen = Seen::default();
    seen.take(&rx, "item 9");
    // The first rows only, not 2000.
    assert!(
        seen.rendered >= 10 && seen.rendered <= 64,
        "{}",
        seen.rendered
    );
    assert_eq!(seen.y("item 0"), Some(0.0));
    assert!(seen.view("item 9").is_some());
    assert!(seen.view("item 400").is_none());
    let scroll = seen.scroll.expect("a scroll view");

    // Down to row 400: the rows there are rendered, a window of them.
    let before = seen.rendered;
    let to = |y: f32| nsh_core::geometry::point(px(0.0), px(y));
    engine.control().scroll(scroll, to(20_000.0), u32::MAX);
    seen.take(&rx, "item 402");
    assert!(
        seen.rendered > before && seen.rendered < before + 100,
        "{before} then {}",
        seen.rendered
    );
    let removed = seen.view("item 402").expect("item 402 is shown");
    assert!(seen.view("fresh").is_none());

    // A little further, the array changes: the new row is rendered in its
    // place, the one removed goes.
    engine.control().scroll(scroll, to(20_010.0), u32::MAX);
    seen.take(&rx, "fresh");
    assert_eq!(seen.y("fresh"), Some(401.0 * 50.0));
    assert_eq!(seen.y("item 401"), Some(402.0 * 50.0));
    assert!(seen.deleted.contains(&removed));
    assert_eq!(seen.y("item 403"), Some(403.0 * 50.0));

    // Far down, the two rows swapped before they were rendered come in
    // the array's order.
    engine.control().scroll(scroll, to(1499.0 * 50.0), u32::MAX);
    seen.take(&rx, "item 1500");
    assert_eq!(seen.y("item 1501"), Some(1500.0 * 50.0));
    assert_eq!(seen.y("item 1500"), Some(1501.0 * 50.0));
    assert!(seen.rendered < 300, "{}", seen.rendered);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Virtualized container inside `<Scroll>` whose `<Each>` rows are all
/// `position: "absolute"`: once scrolled past `viewportHeight`, newly created
/// rows past `EAGER_ROWS` (32) start as in-flow `Op::Placeholder` children at
/// `y = 0`, and must still materialize instead of starving off-screen.
const ABSOLUTE_VIRTUALIZED_APP: &str = r#"
import { mount, Scroll, signal, Text, View } from "nsh";
interface Row { id: string; y: number; }
const rows = signal<Row[]>(
  Array.from({ length: 16 }, (_, i) => ({ id: `init ${i}`, y: i * 24 }))
);
const rendered = signal(0);
let expanded = false;
function App() {
  return (
    <View style={{ flex: 1 }}>
      <Text>{`rendered ${rendered()}`}</Text>
      <Scroll
        style={{ flex: 1 }}
        onScroll={(e) => {
          if (expanded || e.offset.y < 1900) return;
          expanded = true;
          rows.set(
            Array.from({ length: 70 }, (_, i) => ({
              id: `abs ${i}`,
              y: 1800 + i * 24,
            }))
          );
        }}
      >
        <View style={{ position: "relative", height: 6000 }}>
          <Each of={rows()} key={(r) => r.id}>
            {(item) => {
              rendered.update((n) => n + 1);
              return (
                <View
                  style={{
                    position: "absolute",
                    left: 0,
                    right: 0,
                    top: item().y,
                    height: 24,
                  }}
                >
                  <Text>{item().id}</Text>
                </View>
              );
            }}
          </Each>
        </View>
      </Scroll>
    </View>
  );
}
mount(App);
"#;

#[test]
fn each_in_all_absolute_container_materializes_placeholders_when_scrolled() {
    let (engine, rx, dir) = start_with(ABSOLUTE_VIRTUALIZED_APP);
    let mut seen = Seen::default();
    seen.take(&rx, "init 0");
    assert_eq!(seen.rendered, 16);
    assert!(seen.view("init 0").is_some());
    let scroll = seen.scroll.expect("a scroll view");

    // Scroll well past viewportHeight (500): window.top = 2000 - 500 = 1500,
    // which triggers replacing `rows` with 70 absolute-positioned items
    // (> EAGER_ROWS = 32 and > COLUMN_MIN = 64) positioned at y = 1800..3480.
    let to = |y: f32| nsh_core::geometry::point(px(0.0), px(y));
    engine.control().scroll(scroll, to(2000.0), u32::MAX);
    seen.take(&rx, "abs 69");

    // Every new row (indices 0..70, including 32..70 that started as
    // Op::Placeholder at y = 0) must materialize with zero stranded placeholders.
    assert_eq!(
        seen.rendered,
        16 + 70,
        "all 70 absolute rows must materialize without stranding placeholders"
    );
    assert!(seen.view("abs 0").is_some());
    assert!(seen.view("abs 31").is_some());
    assert!(
        seen.view("abs 32").is_some(),
        "first post-EAGER_ROWS row must render"
    );
    assert!(
        seen.view("abs 45").is_some(),
        "scrolled-into-view post-EAGER_ROWS row must render"
    );
    assert!(
        seen.view("abs 49").is_some(),
        "near-bottom viewport post-EAGER_ROWS row must render"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

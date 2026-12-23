//! Where nodes were written and who rendered them, for dev tools (hot
//! bundles only).
//!
//! The JSX compiler stamps hot bundles (`nsh-bundler`'s `jsx.rs`): each
//! top-level statement with JSX registers an anchor, `anchor(module,
//! statement, line)`, every time its module runs, and every element and
//! component use carries `(anchor, lineDelta, column)`. A node keeps its
//! stamp; its line is computed when asked, from its anchor's line now, so a
//! hot update that moves a statement leaves the nodes of components it did
//! not render again with their right lines.
//!
//! A component use sets the call site it was written at as pending while
//! its component starts: a native component's host node, made with
//! [`crate::dom::create_host_element`], takes it, and so does the instance
//! of a hot component, so nothing else made in its body (slots, rows'
//! placeholders, other nodes) gets it.
//!
//! Each render of a hot component (the bundler's proxies, `hot.rs`) is an
//! instance: its `module:name` key, its call site and its props, provided
//! to what it renders as a context value and gone with the owner that
//! rendered it. A node made under an instance keeps its id, so
//! [`node_instances`] answers with the chain that rendered a node. Before a
//! hot component has rendered, nodes look nothing up.
//!
//! A native component's stamped host also keeps the props its use passes,
//! until the owner that rendered it goes ([`host_props`]).
//!
//! Nothing here sends an op or touches the core.

use std::cell::{Cell, RefCell};

use nsh_core::NodeId;
use rquickjs::qjs;
use rustc_hash::FxHashMap;

use crate::reactive::arg;

type JsValue = qjs::JSValue;
type JsContext = qjs::JSContext;

const UNDEFINED: JsValue = qjs::JS_UNDEFINED;

/// Where an element was written: its anchor, its line relative to the
/// anchor's and its column.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Stamp {
    anchor: u32,
    delta: i32,
    column: u32,
}

/// Where a node or a component use was written, as the source says now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NodeSource {
    /// The module's key in the hot runtime (its path in the app).
    pub module: String,
    /// The top-level statement it was written in: the name it declares,
    /// `default`, or `#<n>` for the `n`th statement with JSX that names
    /// nothing.
    pub anchor: String,
    /// 1-based line.
    pub line: u32,
    /// 1-based column, in characters.
    pub column: u32,
    /// Per-instance `<Each>` iteration key path (e.g. `"row-2"`), if rendered inside `<Each>`.
    pub instance_key: Option<String>,
}

/// An instance of a hot component that rendered a node.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstanceRef {
    /// The instance's id, live while it is rendered.
    pub id: u32,
    /// The component's `module:name` key.
    pub key: String,
    /// Where the component was used, when the use was stamped.
    pub call_site: Option<NodeSource>,
}

/// A recorded prop of an instance, read without running anything.
#[derive(Clone, Debug, PartialEq)]
pub enum PropValue {
    /// A getter: a prop that follows what it reads (never called here).
    Getter,
    /// A function (a handler, a render prop).
    Function,
    /// `undefined`.
    Undefined,
    /// `null`.
    Null,
    /// A boolean.
    Bool(bool),
    /// A number, unitless as JS has it.
    Number(f64),
    /// A string.
    Text(String),
    /// An object or an array.
    Object,
}

/// The anchors of a context's modules.
#[derive(Default)]
struct Anchors {
    /// (module, statement) -> anchor id.
    ids: FxHashMap<(String, String), u32>,
    /// By id: module, statement, line now.
    entries: Vec<(String, String, u32)>,
}

struct Instance {
    key: String,
    call_site: Option<Stamp>,
    /// Per-instance `<Each>` key path active at the call site.
    instance_key: Option<String>,
    /// The instance that rendered this one's use (0: none).
    parent: u32,
    /// The props object (owned).
    props: JsValue,
}

/// One prop's reactive override signal under a stamped JSX component call site.
struct PropSlot {
    /// QuickJS signal holding either the overridden `JsValue` or `unset_sentinel` (owned).
    signal: JsValue,
    /// Last applied JSON override value (`None`: unset / fall back to authored prop).
    last_json: Option<nsh_core::JsonValue>,
}

/// All live proxies and reactive prop slots for one resolved source stamp
/// (`"<module>:<line>:<column>"`).
#[derive(Default)]
struct StampOverrides {
    /// Last known `(anchor, delta, column)` for this stamp so HMR anchor line
    /// shifts migrate the key without losing subscriptions.
    stamp: Option<Stamp>,
    /// Number of mounted prop-override proxies referencing this stamp.
    live_proxies: usize,
    /// Prop name -> reactive override slot.
    props: FxHashMap<String, PropSlot>,
}

impl StampOverrides {
    fn all_unset(&self) -> bool {
        self.props.values().all(|slot| slot.last_json.is_none())
    }
}

/// A context's stamps and instances.
pub(crate) struct DevSource {
    anchors: RefCell<Anchors>,
    /// The call site of the component use running now.
    pending: Cell<Option<Stamp>>,
    instances: RefCell<FxHashMap<u32, Instance>>,
    /// The props native components' stamped hosts were rendered with
    /// (owned), by host node.
    hosts: RefCell<FxHashMap<NodeId, JsValue>>,
    /// The last instance id given (0: none yet, and nodes look nothing up).
    last_instance: Cell<u32>,
    /// The context key instances are provided under (owned).
    key: Cell<JsValue>,
    /// Reactive prop override signals keyed by `"<module>:<line>:<column>"`.
    prop_overrides: RefCell<FxHashMap<String, StampOverrides>>,
    /// Private sentinel JS object meaning "no prop override active" (owned).
    unset_sentinel: Cell<JsValue>,
    /// Private symbol read by `read_props` to unwrap a prop-override proxy (owned).
    unwrap_symbol: Cell<JsValue>,
    /// Cached `globalThis.Proxy` constructor (owned).
    proxy_ctor: Cell<JsValue>,
    /// Active `<Each>` iteration key stack (outermost to innermost).
    each_keys: RefCell<Vec<String>>,
}

impl DevSource {
    pub(crate) fn new() -> DevSource {
        DevSource {
            anchors: RefCell::default(),
            pending: Cell::new(None),
            instances: RefCell::default(),
            hosts: RefCell::default(),
            last_instance: Cell::new(0),
            key: Cell::new(UNDEFINED),
            prop_overrides: RefCell::default(),
            unset_sentinel: Cell::new(UNDEFINED),
            unwrap_symbol: Cell::new(UNDEFINED),
            proxy_ctor: Cell::new(UNDEFINED),
            each_keys: RefCell::default(),
        }
    }

    /// Frees the values it holds (the context goes).
    pub(crate) fn free_all(&self, cx: *mut JsContext) {
        for (_, instance) in self.instances.take() {
            // SAFETY: values it owned.
            unsafe { qjs::JS_FreeValue(cx, instance.props) };
        }
        for (_, props) in self.hosts.take() {
            // SAFETY: values it owned.
            unsafe { qjs::JS_FreeValue(cx, props) };
        }
        for (_, entry) in self.prop_overrides.take() {
            for (_, slot) in entry.props {
                // SAFETY: signal values it owned.
                unsafe { qjs::JS_FreeValue(cx, slot.signal) };
            }
        }
        // SAFETY: owned sentinel/symbol/constructor/context-key values.
        unsafe {
            qjs::JS_FreeValue(cx, self.key.replace(UNDEFINED));
            qjs::JS_FreeValue(cx, self.unset_sentinel.replace(UNDEFINED));
            qjs::JS_FreeValue(cx, self.unwrap_symbol.replace(UNDEFINED));
            qjs::JS_FreeValue(cx, self.proxy_ctor.replace(UNDEFINED));
        }
    }
}

fn dev<'a>(cx: *mut JsContext) -> &'a DevSource {
    crate::dom::dev_source(cx)
}

fn number(cx: *mut JsContext, v: JsValue) -> Option<f64> {
    let mut n = 0f64;
    // SAFETY: a borrowed value.
    (unsafe { qjs::JS_IsNumber(v) } && unsafe { qjs::JS_ToFloat64(cx, &mut n, v) } == 0)
        .then_some(n)
}

/// The stamp in arguments `first..first + 3` of a call, if they are one.
pub(crate) fn stamp_args(
    cx: *mut JsContext,
    argc: std::ffi::c_int,
    argv: *mut JsValue,
    first: usize,
) -> Option<Stamp> {
    if (argc as usize) < first + 3 {
        return None;
    }
    let anchor = number(cx, arg(argc, argv, first))?;
    let delta = number(cx, arg(argc, argv, first + 1))?;
    let column = number(cx, arg(argc, argv, first + 2))?;
    let anchors = dev(cx).anchors.borrow();
    ((anchor as usize) < anchors.entries.len()).then_some(Stamp {
        anchor: anchor as u32,
        delta: delta as i32,
        column: column.max(0.0) as u32,
    })
}

/// `anchor(module, statement, line)`: the id of a top-level statement's
/// anchor, its line now `line`.
pub(crate) unsafe extern "C" fn anchor(
    cx: *mut JsContext,
    _this: JsValue,
    argc: std::ffi::c_int,
    argv: *mut JsValue,
) -> JsValue {
    let (Some(module), Some(statement), Some(line)) = (
        crate::dom::string_arg(cx, arg(argc, argv, 0)),
        crate::dom::string_arg(cx, arg(argc, argv, 1)),
        number(cx, arg(argc, argv, 2)),
    ) else {
        // SAFETY: a live context.
        return unsafe {
            qjs::JS_ThrowTypeError(cx, c"nsh: anchor(module, statement, line)".as_ptr())
        };
    };
    let line = line.max(1.0) as u32;
    crate::hot::learn_key(cx, &module);
    let (id, moved) = {
        let mut anchors = dev(cx).anchors.borrow_mut();
        let anchors = &mut *anchors;
        match anchors.ids.get(&(module.clone(), statement.clone())) {
            Some(&id) => {
                let prev = anchors.entries[id as usize].2;
                anchors.entries[id as usize].2 = line;
                (id, (prev != line).then_some((module, line)))
            }
            None => {
                let id = anchors.entries.len() as u32;
                anchors
                    .entries
                    .push((module.clone(), statement.clone(), line));
                anchors.ids.insert((module, statement), id);
                (id, None)
            }
        }
    };
    if let Some((module, new_line)) = moved {
        migrate_anchor_overrides(cx, id, &module, new_line);
    }
    qjs::JS_NewFloat64(f64::from(id))
}

/// Pushes an `<Each>` row key onto the active per-instance dev ID stack.
pub(crate) fn enter_each_key(cx: *mut JsContext, key: String) {
    dev(cx).each_keys.borrow_mut().push(key);
}

/// Pops the innermost `<Each>` row key from the active per-instance dev ID stack.
pub(crate) fn leave_each_key(cx: *mut JsContext) {
    dev(cx).each_keys.borrow_mut().pop();
}

/// Returns the current `<Each>` iteration key path (`"k1/k2"`), or `None` outside `<Each>`.
pub(crate) fn current_each_key(cx: *mut JsContext) -> Option<String> {
    let keys = dev(cx).each_keys.borrow();
    if keys.is_empty() {
        None
    } else {
        Some(keys.join("/"))
    }
}

/// Starts a component use written at `site`: pending until a host node
/// takes it or the use returns. Returns what to restore (`None`: an
/// unstamped use changes nothing).
pub(crate) fn enter_use(cx: *mut JsContext, site: Option<Stamp>) -> Option<Option<Stamp>> {
    site.map(|site| dev(cx).pending.replace(Some(site)))
}

/// Ends a component use: what was pending before it is again.
pub(crate) fn leave_use(cx: *mut JsContext, before: Option<Option<Stamp>>) {
    if let Some(before) = before {
        dev(cx).pending.set(before);
    }
}

/// The pending call site, taken (a native component's host node).
pub(crate) fn take_pending(cx: *mut JsContext) -> Option<Stamp> {
    dev(cx).pending.take()
}

/// Keeps `site` on `holder` (a native component's own state object,
/// borrowed) for a host node it makes later ([`kept_site`]).
pub(crate) fn keep_site(cx: *mut JsContext, holder: JsValue, site: Option<Stamp>) {
    let Some(site) = site else { return };
    for (name, value) in [
        (c"__nsh_site_a", f64::from(site.anchor)),
        (c"__nsh_site_d", f64::from(site.delta)),
        (c"__nsh_site_c", f64::from(site.column)),
    ] {
        // SAFETY: a live object; the number is moved in.
        unsafe { qjs::JS_SetPropertyStr(cx, holder, name.as_ptr(), qjs::JS_NewFloat64(value)) };
    }
}

/// The site [`keep_site`] kept on `holder` (borrowed).
pub(crate) fn kept_site(cx: *mut JsContext, holder: JsValue) -> Option<Stamp> {
    let read = |name: &std::ffi::CStr| {
        // SAFETY: a read of a live object; the value is freed.
        unsafe {
            let v = qjs::JS_GetPropertyStr(cx, holder, name.as_ptr());
            let n = number(cx, v);
            qjs::JS_FreeValue(cx, v);
            n
        }
    };
    Some(Stamp {
        anchor: read(c"__nsh_site_a")? as u32,
        delta: read(c"__nsh_site_d")? as i32,
        column: read(c"__nsh_site_c")? as u32,
    })
}

/// The instance a node made now belongs to (0: none).
pub(crate) fn current_instance(cx: *mut JsContext) -> u32 {
    let d = dev(cx);
    if d.last_instance.get() == 0 {
        return 0;
    }
    let Some(value) = crate::reactive::lookup(cx, d.key.get()) else {
        return 0;
    };
    let id = number(cx, value).unwrap_or(0.0);
    // SAFETY: an owned value.
    unsafe { qjs::JS_FreeValue(cx, value) };
    id as u32
}

/// Records an instance of the hot component `key` rendered with `props`
/// (borrowed), used at the pending call site.
pub(crate) fn begin_instance(cx: *mut JsContext, key: &str, props: JsValue) -> u32 {
    let parent = current_instance(cx);
    let d = dev(cx);
    // SAFETY: a type check of an owned value.
    if unsafe { qjs::JS_IsUndefined(d.key.get()) } {
        // SAFETY: a new object, owned by the state.
        d.key.set(unsafe { qjs::JS_NewObject(cx) });
    }
    let id = d.last_instance.get() + 1;
    d.last_instance.set(id);
    let inst_key = current_each_key(cx);
    d.instances.borrow_mut().insert(
        id,
        Instance {
            key: key.to_owned(),
            // Taken: the component's body is not at its use's site.
            call_site: d.pending.take(),
            instance_key: inst_key,
            parent,
            // SAFETY: kept until the instance goes.
            props: unsafe { qjs::JS_DupValue(cx, props) },
        },
    );
    id
}

/// Provides instance `id` to what renders under the current owner.
pub(crate) fn provide_instance(cx: *mut JsContext, id: u32) {
    crate::reactive::provide(cx, dev(cx).key.get(), qjs::JS_NewFloat64(f64::from(id)));
}

/// Forgets instance `id` (its owner went).
pub(crate) fn end_instance(cx: *mut JsContext, id: u32) {
    let removed = dev(cx).instances.borrow_mut().remove(&id);
    if let Some(instance) = removed {
        // SAFETY: a value it owned.
        unsafe { qjs::JS_FreeValue(cx, instance.props) };
    }
}

fn resolve(cx: *mut JsContext, stamp: Stamp, instance_key: Option<String>) -> Option<NodeSource> {
    let anchors = dev(cx).anchors.borrow();
    let (module, anchor, base) = anchors.entries.get(stamp.anchor as usize)?;
    Some(NodeSource {
        module: module.clone(),
        anchor: anchor.clone(),
        line: (i64::from(*base) + i64::from(stamp.delta)).max(1) as u32,
        column: stamp.column,
        instance_key,
    })
}

/// Where node `id` was written; `None` for text nodes, nodes made natively
/// and unknown ids.
pub(crate) fn node_source(cx: *mut JsContext, id: NodeId) -> Option<NodeSource> {
    let stamp = crate::dom::node_stamp(cx, id)?;
    let inst_key = crate::dom::node_instance_key(cx, id);
    resolve(cx, stamp, inst_key)
}

/// The instances that rendered node `id`, innermost first.
pub(crate) fn node_instances(cx: *mut JsContext, id: NodeId) -> Vec<InstanceRef> {
    let mut out = Vec::new();
    let mut next = crate::dom::node_instance(cx, id);
    while next != 0 && out.len() < 1024 {
        let found = dev(cx)
            .instances
            .borrow()
            .get(&next)
            .map(|i| (i.key.clone(), i.call_site, i.instance_key.clone(), i.parent));
        let Some((key, site, inst_key, parent)) = found else {
            break;
        };
        out.push(InstanceRef {
            id: next,
            key,
            call_site: site.and_then(|s| resolve(cx, s, inst_key)),
        });
        next = parent;
    }
    out
}

/// Keeps the props (borrowed) the native component hosted by node `id` was
/// rendered with, for [`host_props`], until the current owner goes (the
/// one that rendered the host; with no owner, until the context goes).
pub(crate) fn keep_host_props(cx: *mut JsContext, id: NodeId, props: JsValue) {
    // SAFETY: kept until the cleanup below runs, or the context goes.
    let kept = unsafe { qjs::JS_DupValue(cx, props) };
    let old = dev(cx).hosts.borrow_mut().insert(id, kept);
    if let Some(old) = old {
        // SAFETY: a value it owned.
        unsafe { qjs::JS_FreeValue(cx, old) };
    }
    let mut data = [qjs::JS_NewFloat64(f64::from(id))];
    // SAFETY: the function keeps a dup of `data`; the owner takes it.
    let cleanup = unsafe {
        qjs::JS_NewCFunctionData(cx, Some(forget_host_props), 0, 0, 1, data.as_mut_ptr())
    };
    crate::reactive::add_cleanup(cx, cleanup);
}

/// The cleanup of [`keep_host_props`]: the host's props go.
unsafe extern "C" fn forget_host_props(
    cx: *mut JsContext,
    _this: JsValue,
    _argc: std::ffi::c_int,
    _argv: *mut JsValue,
    _magic: std::ffi::c_int,
    data: *mut JsValue,
) -> JsValue {
    // SAFETY: one data value, the host's id as a number.
    let id = number(cx, unsafe { *data }).unwrap_or(0.0) as NodeId;
    let removed = dev(cx).hosts.borrow_mut().remove(&id);
    if let Some(props) = removed {
        // SAFETY: a value it owned.
        unsafe { qjs::JS_FreeValue(cx, props) };
    }
    UNDEFINED
}

/// The props the native component hosted by node `id` was rendered with,
/// read as [`instance_props`] reads an instance's; none for another node
/// and for a host whose use was not stamped.
pub(crate) fn host_props(cx: *mut JsContext, id: NodeId) -> Vec<(String, PropValue)> {
    let props = match dev(cx).hosts.borrow().get(&id) {
        // SAFETY: kept alive while read.
        Some(props) => unsafe { qjs::JS_DupValue(cx, *props) },
        None => return Vec::new(),
    };
    read_props(cx, props)
}

/// The props instance `id` was rendered with, by name, read from their
/// descriptors: a getter is reported, never called.
pub(crate) fn instance_props(cx: *mut JsContext, id: u32) -> Vec<(String, PropValue)> {
    let props = match dev(cx).instances.borrow().get(&id) {
        // SAFETY: kept alive while read.
        Some(i) => unsafe { qjs::JS_DupValue(cx, i.props) },
        None => return Vec::new(),
    };
    read_props(cx, props)
}

/// The own properties of props object `props` (owned), by name, read from
/// their descriptors: a getter is reported, never called.
fn read_props(cx: *mut JsContext, props: JsValue) -> Vec<(String, PropValue)> {
    let raw = unwrap_prop_override(cx, props);
    // SAFETY: `props` was owned by the caller; `raw` is our owned handle.
    unsafe { qjs::JS_FreeValue(cx, props) };
    let props = raw;
    let mut out = Vec::new();
    // SAFETY: an enumeration of a live object; every value read is freed.
    unsafe {
        if qjs::JS_IsObject(props) {
            let mut tab: *mut qjs::JSPropertyEnum = std::ptr::null_mut();
            let mut len = 0u32;
            if qjs::JS_GetOwnPropertyNames(
                cx,
                &mut tab,
                &mut len,
                props,
                qjs::JS_GPN_STRING_MASK as i32,
            ) >= 0
            {
                for i in 0..len as usize {
                    let atom = (*tab.add(i)).atom;
                    let name = qjs::JS_AtomToCStringLen(cx, std::ptr::null_mut(), atom);
                    if name.is_null() {
                        continue;
                    }
                    let key = std::ffi::CStr::from_ptr(name)
                        .to_string_lossy()
                        .into_owned();
                    qjs::JS_FreeCString(cx, name);
                    let mut desc = qjs::JSPropertyDescriptor {
                        flags: 0,
                        value: UNDEFINED,
                        getter: UNDEFINED,
                        setter: UNDEFINED,
                    };
                    if qjs::JS_GetOwnProperty(cx, &mut desc, props, atom) <= 0 {
                        continue;
                    }
                    let value = if desc.flags & qjs::JS_PROP_GETSET as std::ffi::c_int != 0 {
                        PropValue::Getter
                    } else {
                        describe(cx, desc.value)
                    };
                    qjs::JS_FreeValue(cx, desc.value);
                    qjs::JS_FreeValue(cx, desc.getter);
                    qjs::JS_FreeValue(cx, desc.setter);
                    out.push((key, value));
                }
                qjs::JS_FreePropertyEnum(cx, tab, len);
            }
        }
        qjs::JS_FreeValue(cx, props);
    }
    out
}

/// A value as a [`PropValue`], read without running anything.
fn describe(cx: *mut JsContext, v: JsValue) -> PropValue {
    // SAFETY: a borrowed value; only type checks and primitive reads.
    unsafe {
        if qjs::JS_IsUndefined(v) {
            PropValue::Undefined
        } else if qjs::JS_IsNull(v) {
            PropValue::Null
        } else if qjs::JS_IsBool(v) {
            PropValue::Bool(qjs::JS_ToBool(cx, v) == 1)
        } else if qjs::JS_IsNumber(v) {
            PropValue::Number(number(cx, v).unwrap_or(f64::NAN))
        } else if qjs::JS_IsString(v) {
            PropValue::Text(crate::dom::string_arg(cx, v).unwrap_or_default())
        } else if qjs::JS_IsFunction(cx, v) {
            PropValue::Function
        } else {
            PropValue::Object
        }
    }
}

// --- Dev reactive prop override bridge (`__nsh_prop_override` / `design.overrideJsProps`) ---

nsh_core::pooled_thread_local! {
    /// Active QuickJS contexts on this thread (most recently installed last)
    /// so `nsh_core::runtime::design::override_js_props` dispatches into the
    /// live engine's reactive signal map synchronously on the JS thread.
    static ACTIVE_CONTEXTS: RefCell<Vec<*mut JsContext>> = const { RefCell::new(Vec::new()) };
}

/// Registers this thread's `nsh_core::runtime::design` JS prop-override hook
/// while at least one QuickJS context is alive on the thread.
pub(crate) fn register_prop_override_hook(cx: *mut JsContext) {
    let install_hook = ACTIVE_CONTEXTS.with_borrow_mut(|list| {
        list.push(cx);
        list.len() == 1
    });
    if install_hook {
        nsh_core::runtime::design::set_js_prop_override_hook(Some(Box::new(|stamp, props| {
            let active = ACTIVE_CONTEXTS.with_borrow(|list| list.last().copied());
            let Some(cx) = active else {
                return false;
            };
            apply_js_prop_overrides(cx, stamp, props)
        })));
    }
}

/// Removes `cx` from the active hook stack, clearing the thread-local hook
/// once the last context on this thread tears down.
pub(crate) fn unregister_prop_override_hook(cx: *mut JsContext) {
    let clear_hook = ACTIVE_CONTEXTS.with_borrow_mut(|list| {
        if let Some(pos) = list.iter().rposition(|&p| p == cx) {
            list.remove(pos);
        }
        list.is_empty()
    });
    if clear_hook {
        nsh_core::runtime::design::set_js_prop_override_hook(None);
    }
}

/// Formats `stamp` into the canonical `"<module>:<line>:<column>"` key used by
/// `design.overrideJsProps`.
fn resolve_key(cx: *mut JsContext, stamp: Stamp) -> Option<String> {
    let src = resolve(cx, stamp, None)?;
    Some(format!("{}:{}:{}", src.module, src.line, src.column))
}

/// Formats `(stamp, instance_key)` into `(optional per-instance key, shared stamp key)`.
fn resolve_override_keys(
    cx: *mut JsContext,
    stamp: Stamp,
    instance_key: Option<&str>,
) -> Option<(Option<String>, String)> {
    let stamp_key = resolve_key(cx, stamp)?;
    let inst = instance_key
        .filter(|k| !k.is_empty())
        .map(|k| format!("{stamp_key}@{k}"));
    Some((inst, stamp_key))
}

/// Extracts optional per-instance key string from `data[offset]`.
fn instance_key_from_data(cx: *mut JsContext, data: *mut JsValue, offset: usize) -> Option<String> {
    // SAFETY: caller created C function with `offset + 1` data slots.
    let v = unsafe { *data.add(offset) };
    // SAFETY: inline tag check.
    if unsafe { qjs::JS_IsString(v) } {
        crate::dom::string_arg(cx, v)
    } else {
        None
    }
}

/// When an HMR update moves top-level statement anchor `anchor_id` to
/// `new_line`, migrate any tracked prop-override entries whose `Stamp` uses
/// that anchor (including per-instance `@<key>` entries) so mounted components
/// keep their live signal subscriptions.
fn migrate_anchor_overrides(cx: *mut JsContext, anchor_id: u32, module: &str, new_line: u32) {
    let mut table = dev(cx).prop_overrides.borrow_mut();
    let moved_keys: Vec<(String, Stamp)> = table
        .iter()
        .filter_map(|(k, v)| {
            let s = v.stamp?;
            (s.anchor == anchor_id).then(|| (k.clone(), s))
        })
        .collect();
    for (old_key, stamp) in moved_keys {
        let resolved_line = (i64::from(new_line) + i64::from(stamp.delta)).max(1) as u32;
        let suffix = old_key.split_once('@').map(|(_, rest)| rest);
        let new_key = match suffix {
            Some(inst) => format!("{module}:{resolved_line}:{}@{inst}", stamp.column),
            None => format!("{module}:{resolved_line}:{}", stamp.column),
        };
        if new_key == old_key {
            continue;
        }
        let Some(entry) = table.remove(&old_key) else {
            continue;
        };
        if let Some(existing) = table.get_mut(&new_key) {
            existing.stamp = Some(stamp);
            existing.live_proxies += entry.live_proxies;
            for (prop, slot) in entry.props {
                if let Some(old_slot) = existing.props.insert(prop, slot) {
                    // SAFETY: replaced signal owned by the table.
                    unsafe { qjs::JS_FreeValue(cx, old_slot.signal) };
                }
            }
        } else {
            table.insert(new_key, entry);
        }
    }
}

/// Unique private JS object representing "prop is not overridden" (owned by `DevSource`).
fn unset_sentinel(cx: *mut JsContext) -> JsValue {
    let d = dev(cx);
    let v = d.unset_sentinel.get();
    // SAFETY: inline tag check.
    if !unsafe { qjs::JS_IsUndefined(v) } {
        return v;
    }
    // SAFETY: a live context; owned by `DevSource` until `free_all`.
    let obj = unsafe { qjs::JS_NewObject(cx) };
    d.unset_sentinel.set(obj);
    obj
}

/// Unique private JS `Symbol` used to unwrap a prop-override Proxy back to its
/// raw target object in `read_props` without calling any getters.
fn unwrap_symbol(cx: *mut JsContext) -> JsValue {
    let d = dev(cx);
    let v = d.unwrap_symbol.get();
    // SAFETY: inline tag check.
    if !unsafe { qjs::JS_IsUndefined(v) } {
        return v;
    }
    // SAFETY: calls built-in `Symbol(...)`; all temporary values are freed.
    unsafe {
        let global = qjs::JS_GetGlobalObject(cx);
        let sym_fn = qjs::JS_GetPropertyStr(cx, global, c"Symbol".as_ptr());
        qjs::JS_FreeValue(cx, global);
        let desc = qjs::JS_NewStringLen(
            cx,
            c"nsh:propOverrideTarget".as_ptr(),
            "nsh:propOverrideTarget".len() as _,
        );
        let mut args = [desc];
        let sym = qjs::JS_Call(cx, sym_fn, UNDEFINED, 1, args.as_mut_ptr());
        qjs::JS_FreeValue(cx, desc);
        qjs::JS_FreeValue(cx, sym_fn);
        if qjs::JS_IsException(sym) {
            let ex = qjs::JS_GetException(cx);
            qjs::JS_FreeValue(cx, ex);
            return UNDEFINED;
        }
        d.unwrap_symbol.set(sym);
        sym
    }
}

/// Cached `globalThis.Proxy` constructor (owned by `DevSource`).
fn proxy_ctor(cx: *mut JsContext) -> JsValue {
    let d = dev(cx);
    let v = d.proxy_ctor.get();
    // SAFETY: inline tag check.
    if !unsafe { qjs::JS_IsUndefined(v) } {
        return v;
    }
    // SAFETY: reads `Proxy` from global object.
    unsafe {
        let global = qjs::JS_GetGlobalObject(cx);
        let ctor = qjs::JS_GetPropertyStr(cx, global, c"Proxy".as_ptr());
        qjs::JS_FreeValue(cx, global);
        d.proxy_ctor.set(ctor);
        ctor
    }
}

/// Returns the underlying raw props object if `props` is a prop-override Proxy,
/// or a dup of `props` otherwise (always returns an owned `JsValue`).
fn unwrap_prop_override(cx: *mut JsContext, props: JsValue) -> JsValue {
    let sym = dev(cx).unwrap_symbol.get();
    // SAFETY: inline tag checks and property lookup with private symbol.
    unsafe {
        if qjs::JS_IsUndefined(sym) || !qjs::JS_IsObject(props) {
            return qjs::JS_DupValue(cx, props);
        }
        let atom = qjs::JS_ValueToAtom(cx, sym);
        if atom == qjs::JS_ATOM_NULL {
            return qjs::JS_DupValue(cx, props);
        }
        let inner = qjs::JS_GetProperty(cx, props, atom);
        qjs::JS_FreeAtom(cx, atom);
        if qjs::JS_IsException(inner) {
            let ex = qjs::JS_GetException(cx);
            qjs::JS_FreeValue(cx, ex);
            return qjs::JS_DupValue(cx, props);
        }
        if qjs::JS_IsObject(inner) {
            inner
        } else {
            qjs::JS_FreeValue(cx, inner);
            qjs::JS_DupValue(cx, props)
        }
    }
}

/// Extracts a [`Stamp`] from 3 numeric `data` slots starting at `offset`.
fn stamp_from_data(cx: *mut JsContext, data: *mut JsValue, offset: usize) -> Option<Stamp> {
    // SAFETY: caller created the C function with at least `offset + 3` data slots.
    unsafe {
        let anchor = number(cx, *data.add(offset))? as u32;
        let delta = number(cx, *data.add(offset + 1))? as i32;
        let column = number(cx, *data.add(offset + 2))?.max(0.0) as u32;
        Some(Stamp {
            anchor,
            delta,
            column,
        })
    }
}

/// Reads one override key's reactive signal for `prop_name`, subscribing when
/// `tracking` is true. Returns `Some(owned_val)` if overridden, `None` if unset.
unsafe fn read_override_key(
    cx: *mut JsContext,
    key: String,
    site: Stamp,
    prop_name: &str,
    sentinel: JsValue,
    tracking: bool,
) -> Option<JsValue> {
    let sig = {
        let mut table = dev(cx).prop_overrides.borrow_mut();
        if let Some(entry) = table.get_mut(&key) {
            if let Some(slot) = entry.props.get(prop_name) {
                Some(unsafe { qjs::JS_DupValue(cx, slot.signal) })
            } else if tracking {
                let s = crate::reactive::new_signal(cx, sentinel);
                let dup = unsafe { qjs::JS_DupValue(cx, s) };
                entry.props.insert(
                    prop_name.to_owned(),
                    PropSlot {
                        signal: s,
                        last_json: None,
                    },
                );
                Some(dup)
            } else {
                None
            }
        } else if tracking {
            let s = crate::reactive::new_signal(cx, sentinel);
            let dup = unsafe { qjs::JS_DupValue(cx, s) };
            let mut entry = StampOverrides {
                stamp: Some(site),
                live_proxies: 0,
                props: FxHashMap::default(),
            };
            entry.props.insert(
                prop_name.to_owned(),
                PropSlot {
                    signal: s,
                    last_json: None,
                },
            );
            table.insert(key, entry);
            Some(dup)
        } else {
            None
        }
    };
    if let Some(sig) = sig {
        let current = crate::reactive::read_signal(cx, sig);
        unsafe { qjs::JS_FreeValue(cx, sig) };
        if let Some(val) = current {
            if !unsafe { qjs::JS_IsStrictEqual(cx, val, sentinel) } {
                return Some(val);
            }
            unsafe { qjs::JS_FreeValue(cx, val) };
        }
    }
    None
}

/// Reads `target[prop]` through the reactive prop-override signal map for `site`
/// (preferring per-instance overrides `<stamp>@<instance_key>` over shared `<stamp>`).
fn read_prop_with_override(
    cx: *mut JsContext,
    target: JsValue,
    prop: JsValue,
    site: Stamp,
    instance_key: Option<&str>,
) -> JsValue {
    // SAFETY: inline checks and owned value management.
    unsafe {
        let sym = dev(cx).unwrap_symbol.get();
        if !qjs::JS_IsUndefined(sym) && qjs::JS_IsStrictEqual(cx, prop, sym) {
            return qjs::JS_DupValue(cx, target);
        }
        if !qjs::JS_IsString(prop) {
            let atom = qjs::JS_ValueToAtom(cx, prop);
            if atom == qjs::JS_ATOM_NULL {
                return qjs::JS_EXCEPTION;
            }
            let val = qjs::JS_GetProperty(cx, target, atom);
            qjs::JS_FreeAtom(cx, atom);
            return val;
        }
        let Some(prop_name) = crate::dom::string_arg(cx, prop) else {
            return qjs::JS_EXCEPTION;
        };
        if prop_name != "ref"
            && let Some((inst_key, stamp_key)) = resolve_override_keys(cx, site, instance_key)
        {
            let sentinel = unset_sentinel(cx);
            let tracking = crate::reactive::is_tracking(cx);
            if let Some(ik) = inst_key
                && let Some(val) = read_override_key(cx, ik, site, &prop_name, sentinel, tracking)
            {
                return val;
            }
            if let Some(val) =
                read_override_key(cx, stamp_key, site, &prop_name, sentinel, tracking)
            {
                return val;
            }
        }
        let atom = qjs::JS_ValueToAtom(cx, prop);
        if atom == qjs::JS_ATOM_NULL {
            return qjs::JS_EXCEPTION;
        }
        let val = qjs::JS_GetProperty(cx, target, atom);
        qjs::JS_FreeAtom(cx, atom);
        val
    }
}

/// Whether `prop_name` currently has an active override under `site` (instance or stamp).
fn has_active_override(
    cx: *mut JsContext,
    site: Stamp,
    instance_key: Option<&str>,
    prop_name: &str,
) -> bool {
    let Some((inst_key, stamp_key)) = resolve_override_keys(cx, site, instance_key) else {
        return false;
    };
    let table = dev(cx).prop_overrides.borrow();
    if let Some(ik) = inst_key
        && table
            .get(&ik)
            .and_then(|e| e.props.get(prop_name))
            .is_some_and(|slot| slot.last_json.is_some())
    {
        return true;
    }
    table
        .get(&stamp_key)
        .and_then(|e| e.props.get(prop_name))
        .is_some_and(|slot| slot.last_json.is_some())
}

/// Proxy `get(target, prop, receiver)` trap.
unsafe extern "C" fn proxy_get(
    cx: *mut JsContext,
    _this: JsValue,
    argc: std::ffi::c_int,
    argv: *mut JsValue,
    _magic: std::ffi::c_int,
    data: *mut JsValue,
) -> JsValue {
    let target = arg(argc, argv, 0);
    let prop = arg(argc, argv, 1);
    let Some(site) = stamp_from_data(cx, data, 0) else {
        // SAFETY: fallback direct property lookup.
        unsafe {
            let atom = qjs::JS_ValueToAtom(cx, prop);
            if atom == qjs::JS_ATOM_NULL {
                return qjs::JS_EXCEPTION;
            }
            let val = qjs::JS_GetProperty(cx, target, atom);
            qjs::JS_FreeAtom(cx, atom);
            return val;
        }
    };
    let inst_key = instance_key_from_data(cx, data, 3);
    read_prop_with_override(cx, target, prop, site, inst_key.as_deref())
}

/// Proxy `has(target, prop)` trap.
unsafe extern "C" fn proxy_has(
    cx: *mut JsContext,
    _this: JsValue,
    argc: std::ffi::c_int,
    argv: *mut JsValue,
    _magic: std::ffi::c_int,
    data: *mut JsValue,
) -> JsValue {
    let target = arg(argc, argv, 0);
    let prop = arg(argc, argv, 1);
    // SAFETY: live JS values and atom.
    unsafe {
        if qjs::JS_IsString(prop)
            && let Some(site) = stamp_from_data(cx, data, 0)
            && let Some(name) = crate::dom::string_arg(cx, prop)
            && name != "ref"
            && has_active_override(
                cx,
                site,
                instance_key_from_data(cx, data, 3).as_deref(),
                &name,
            )
        {
            return qjs::JS_TRUE;
        }
        let atom = qjs::JS_ValueToAtom(cx, prop);
        if atom == qjs::JS_ATOM_NULL {
            return qjs::JS_EXCEPTION;
        }
        let found = qjs::JS_HasProperty(cx, target, atom);
        qjs::JS_FreeAtom(cx, atom);
        if found < 0 {
            qjs::JS_EXCEPTION
        } else if found != 0 {
            qjs::JS_TRUE
        } else {
            qjs::JS_FALSE
        }
    }
}

/// Proxy `ownKeys(target)` trap: own keys of `target` union active override keys.
unsafe extern "C" fn proxy_own_keys(
    cx: *mut JsContext,
    _this: JsValue,
    argc: std::ffi::c_int,
    argv: *mut JsValue,
    _magic: std::ffi::c_int,
    data: *mut JsValue,
) -> JsValue {
    let target = arg(argc, argv, 0);
    // SAFETY: live target object; enumerates own keys into a fresh JS array.
    unsafe {
        let arr = qjs::JS_NewArray(cx);
        let mut out_len = 0u32;
        let mut seen = std::collections::HashSet::<String>::new();
        let mut tab: *mut qjs::JSPropertyEnum = std::ptr::null_mut();
        let mut len = 0u32;
        let flags = (qjs::JS_GPN_STRING_MASK | qjs::JS_GPN_SYMBOL_MASK) as std::ffi::c_int;
        if qjs::JS_GetOwnPropertyNames(cx, &mut tab, &mut len, target, flags) < 0 {
            qjs::JS_FreeValue(cx, arr);
            return qjs::JS_EXCEPTION;
        }
        for i in 0..len as usize {
            let atom = (*tab.add(i)).atom;
            let key_val = qjs::JS_AtomToValue(cx, atom);
            if qjs::JS_IsString(key_val)
                && let Some(s) = crate::dom::string_arg(cx, key_val)
            {
                seen.insert(s);
            }
            qjs::JS_DefinePropertyValueUint32(
                cx,
                arr,
                out_len,
                key_val,
                qjs::JS_PROP_C_W_E as std::ffi::c_int,
            );
            out_len += 1;
        }
        qjs::JS_FreePropertyEnum(cx, tab, len);

        if let Some(site) = stamp_from_data(cx, data, 0)
            && let Some((inst_key, stamp_key)) =
                resolve_override_keys(cx, site, instance_key_from_data(cx, data, 3).as_deref())
        {
            let extras: Vec<String> = {
                let table = dev(cx).prop_overrides.borrow();
                let mut out = Vec::new();
                for k in inst_key.iter().chain(std::iter::once(&stamp_key)) {
                    if let Some(entry) = table.get(k) {
                        for (prop, slot) in &entry.props {
                            if slot.last_json.is_some() && seen.insert(prop.clone()) {
                                out.push(prop.clone());
                            }
                        }
                    }
                }
                out
            };
            for key in extras {
                let s = qjs::JS_NewStringLen(cx, key.as_ptr().cast(), key.len() as _);
                qjs::JS_DefinePropertyValueUint32(
                    cx,
                    arr,
                    out_len,
                    s,
                    qjs::JS_PROP_C_W_E as std::ffi::c_int,
                );
                out_len += 1;
            }
        }
        arr
    }
}

/// Getter function returned by `getOwnPropertyDescriptor` so `split(props, keys)`
/// and `merge(defaults, props)` copy a reactive getter instead of a frozen value.
unsafe extern "C" fn copied_prop_getter(
    cx: *mut JsContext,
    _this: JsValue,
    _argc: std::ffi::c_int,
    _argv: *mut JsValue,
    _magic: std::ffi::c_int,
    data: *mut JsValue,
) -> JsValue {
    // SAFETY: 6 data slots: `[target, prop, anchor, delta, column, instance_key]`.
    let (target, prop) = unsafe { (*data, *data.add(1)) };
    let Some(site) = stamp_from_data(cx, data, 2) else {
        return UNDEFINED;
    };
    let inst_key = instance_key_from_data(cx, data, 5);
    read_prop_with_override(cx, target, prop, site, inst_key.as_deref())
}

/// Converts a QuickJS `JSPropertyDescriptor` into a JS descriptor object (consuming its fields).
unsafe fn descriptor_to_object(cx: *mut JsContext, desc: qjs::JSPropertyDescriptor) -> JsValue {
    // SAFETY: creates a plain JS object and transfers descriptor fields into it.
    unsafe {
        let obj = qjs::JS_NewObject(cx);
        let flag = |mask: u32| {
            if desc.flags & mask as std::ffi::c_int != 0 {
                qjs::JS_TRUE
            } else {
                qjs::JS_FALSE
            }
        };
        if desc.flags & qjs::JS_PROP_GETSET as std::ffi::c_int != 0 {
            qjs::JS_SetPropertyStr(cx, obj, c"get".as_ptr(), desc.getter);
            qjs::JS_SetPropertyStr(cx, obj, c"set".as_ptr(), desc.setter);
            qjs::JS_FreeValue(cx, desc.value);
        } else {
            qjs::JS_SetPropertyStr(cx, obj, c"value".as_ptr(), desc.value);
            qjs::JS_SetPropertyStr(cx, obj, c"writable".as_ptr(), flag(qjs::JS_PROP_WRITABLE));
            qjs::JS_FreeValue(cx, desc.getter);
            qjs::JS_FreeValue(cx, desc.setter);
        }
        qjs::JS_SetPropertyStr(
            cx,
            obj,
            c"enumerable".as_ptr(),
            flag(qjs::JS_PROP_ENUMERABLE),
        );
        qjs::JS_SetPropertyStr(
            cx,
            obj,
            c"configurable".as_ptr(),
            flag(qjs::JS_PROP_CONFIGURABLE),
        );
        obj
    }
}

/// Proxy `getOwnPropertyDescriptor(target, prop)` trap: exposes configurable
/// string props as reactive getters so `split` and `merge` preserve live overrides.
unsafe extern "C" fn proxy_get_own_property_descriptor(
    cx: *mut JsContext,
    _this: JsValue,
    argc: std::ffi::c_int,
    argv: *mut JsValue,
    _magic: std::ffi::c_int,
    data: *mut JsValue,
) -> JsValue {
    let target = arg(argc, argv, 0);
    let prop = arg(argc, argv, 1);
    // SAFETY: inspects `target`'s descriptor and respects ECMAScript Proxy invariants.
    unsafe {
        let atom = qjs::JS_ValueToAtom(cx, prop);
        if atom == qjs::JS_ATOM_NULL {
            return qjs::JS_EXCEPTION;
        }
        let mut desc = qjs::JSPropertyDescriptor {
            flags: 0,
            value: UNDEFINED,
            getter: UNDEFINED,
            setter: UNDEFINED,
        };
        let has_target = qjs::JS_GetOwnProperty(cx, &mut desc, target, atom);
        qjs::JS_FreeAtom(cx, atom);
        if has_target < 0 {
            return qjs::JS_EXCEPTION;
        }
        let is_non_configurable =
            has_target > 0 && (desc.flags & qjs::JS_PROP_CONFIGURABLE as std::ffi::c_int == 0);
        if !qjs::JS_IsString(prop) || is_non_configurable {
            return if has_target > 0 {
                descriptor_to_object(cx, desc)
            } else {
                UNDEFINED
            };
        }
        let Some(name) = crate::dom::string_arg(cx, prop) else {
            if has_target > 0 {
                qjs::JS_FreeValue(cx, desc.value);
                qjs::JS_FreeValue(cx, desc.getter);
                qjs::JS_FreeValue(cx, desc.setter);
            }
            return qjs::JS_EXCEPTION;
        };
        let Some(site) = stamp_from_data(cx, data, 0) else {
            return if has_target > 0 {
                descriptor_to_object(cx, desc)
            } else {
                UNDEFINED
            };
        };
        if name == "ref" {
            return if has_target > 0 {
                descriptor_to_object(cx, desc)
            } else {
                UNDEFINED
            };
        }
        let inst_val = *data.add(3);
        let inst_key = instance_key_from_data(cx, data, 3);
        let overridden = has_active_override(cx, site, inst_key.as_deref(), &name);
        if has_target == 0 && (!overridden || qjs::JS_IsExtensible(cx, target) != 1) {
            return UNDEFINED;
        }
        let enumerable = if has_target > 0 {
            let e = desc.flags & qjs::JS_PROP_ENUMERABLE as std::ffi::c_int != 0;
            qjs::JS_FreeValue(cx, desc.value);
            qjs::JS_FreeValue(cx, desc.getter);
            qjs::JS_FreeValue(cx, desc.setter);
            e
        } else {
            true
        };
        let mut gdata = [
            target,
            prop,
            qjs::JS_NewFloat64(f64::from(site.anchor)),
            qjs::JS_NewFloat64(f64::from(site.delta)),
            qjs::JS_NewFloat64(f64::from(site.column)),
            inst_val,
        ];
        let getter =
            qjs::JS_NewCFunctionData(cx, Some(copied_prop_getter), 0, 0, 6, gdata.as_mut_ptr());
        let obj = qjs::JS_NewObject(cx);
        qjs::JS_SetPropertyStr(cx, obj, c"get".as_ptr(), getter);
        qjs::JS_SetPropertyStr(
            cx,
            obj,
            c"enumerable".as_ptr(),
            if enumerable {
                qjs::JS_TRUE
            } else {
                qjs::JS_FALSE
            },
        );
        qjs::JS_SetPropertyStr(cx, obj, c"configurable".as_ptr(), qjs::JS_TRUE);
        obj
    }
}

/// Cleanup registered on the reactive owner that created a prop-override proxy:
/// decrements `live_proxies` and reclaims unused entries when no overrides remain.
unsafe extern "C" fn release_prop_override_proxy(
    cx: *mut JsContext,
    _this: JsValue,
    _argc: std::ffi::c_int,
    _argv: *mut JsValue,
    _magic: std::ffi::c_int,
    data: *mut JsValue,
) -> JsValue {
    let Some(site) = stamp_from_data(cx, data, 0) else {
        return UNDEFINED;
    };
    let inst_key = instance_key_from_data(cx, data, 3);
    let Some((inst_id, stamp_key)) = resolve_override_keys(cx, site, inst_key.as_deref()) else {
        return UNDEFINED;
    };
    let mut table = dev(cx).prop_overrides.borrow_mut();
    for key in inst_id.into_iter().chain(std::iter::once(stamp_key)) {
        let remove = if let Some(entry) = table.get_mut(&key) {
            entry.live_proxies = entry.live_proxies.saturating_sub(1);
            entry.live_proxies == 0 && entry.all_unset()
        } else {
            false
        };
        if remove && let Some(entry) = table.remove(&key) {
            for (_, slot) in entry.props {
                // SAFETY: signal value owned by the table.
                unsafe { qjs::JS_FreeValue(cx, slot.signal) };
            }
        }
    }
    UNDEFINED
}

/// `propOverride(props, anchor, lineDelta, column)` (`__nsh_prop_override` in
/// hot/dev bundles): wraps a stamped component's props object in a lightweight
/// reactive Proxy that delegates each property read to the per-instance
/// (`<stamp>@<eachKey>`) and stamp override signal maps before falling back to
/// the authored prop.
pub(crate) unsafe extern "C" fn prop_override(
    cx: *mut JsContext,
    _this: JsValue,
    argc: std::ffi::c_int,
    argv: *mut JsValue,
) -> JsValue {
    let raw_props = arg(argc, argv, 0);
    // SAFETY: inline tag check and dup when non-object or unstamped.
    if !unsafe { qjs::JS_IsObject(raw_props) } {
        return unsafe { qjs::JS_DupValue(cx, raw_props) };
    }
    let Some(site) = stamp_args(cx, argc, argv, 1) else {
        return unsafe { qjs::JS_DupValue(cx, raw_props) };
    };
    let inst_key = current_each_key(cx);
    let Some((inst_id, stamp_key)) = resolve_override_keys(cx, site, inst_key.as_deref()) else {
        return unsafe { qjs::JS_DupValue(cx, raw_props) };
    };
    // Ensure unwrap symbol is initialized before `read_props` runs.
    let _ = unwrap_symbol(cx);

    {
        let mut table = dev(cx).prop_overrides.borrow_mut();
        for key in inst_id.into_iter().chain(std::iter::once(stamp_key)) {
            let entry = table.entry(key).or_default();
            entry.stamp = Some(site);
            entry.live_proxies += 1;
        }
    }

    // SAFETY: creates optional JS string for `inst_key`, freed after CFunctionData copies it.
    let inst_val = match inst_key {
        Some(ref k) => unsafe { qjs::JS_NewStringLen(cx, k.as_ptr().cast(), k.len() as _) },
        None => UNDEFINED,
    };
    let mut sdata = [
        qjs::JS_NewFloat64(f64::from(site.anchor)),
        qjs::JS_NewFloat64(f64::from(site.delta)),
        qjs::JS_NewFloat64(f64::from(site.column)),
        inst_val,
    ];
    if crate::reactive::has_owner(cx) {
        // SAFETY: `sdata` holds plain numbers + optional string; owner takes the cleanup function.
        let cleanup = unsafe {
            qjs::JS_NewCFunctionData(
                cx,
                Some(release_prop_override_proxy),
                0,
                0,
                4,
                sdata.as_mut_ptr(),
            )
        };
        crate::reactive::add_cleanup(cx, cleanup);
    }

    let ctor = proxy_ctor(cx);
    // SAFETY: constructs `new Proxy(raw_props, handler)` and frees the temporary handler & string.
    unsafe {
        let handler = qjs::JS_NewObject(cx);
        let traps: [(&std::ffi::CStr, qjs::JSCFunctionData, std::ffi::c_int); 4] = [
            (c"get", Some(proxy_get), 3),
            (c"has", Some(proxy_has), 2),
            (c"ownKeys", Some(proxy_own_keys), 1),
            (
                c"getOwnPropertyDescriptor",
                Some(proxy_get_own_property_descriptor),
                2,
            ),
        ];
        for (name, func, length) in traps {
            let f = qjs::JS_NewCFunctionData(cx, func, length, 0, 4, sdata.as_mut_ptr());
            qjs::JS_SetPropertyStr(cx, handler, name.as_ptr(), f);
        }
        qjs::JS_FreeValue(cx, inst_val);
        let mut ctor_args = [raw_props, handler];
        let proxy = qjs::JS_CallConstructor(cx, ctor, 2, ctor_args.as_mut_ptr());
        qjs::JS_FreeValue(cx, handler);
        proxy
    }
}

/// Applies or clears (`None`) live reactive JS prop overrides for `stamp`
/// (`"<module>:<line>:<column>"`) synchronously on the JS engine thread.
pub(crate) fn apply_js_prop_overrides(
    cx: *mut JsContext,
    stamp: &str,
    props: Option<&serde_json::Map<String, nsh_core::JsonValue>>,
) -> bool {
    let sentinel = unset_sentinel(cx);
    let mut updates: Vec<(JsValue, JsValue)> = Vec::new();
    {
        let mut table = dev(cx).prop_overrides.borrow_mut();
        match props {
            Some(map) => {
                let entry = table.entry(stamp.to_owned()).or_default();
                for (key, value) in map {
                    if let Some(slot) = entry.props.get_mut(key) {
                        if slot.last_json.as_ref() == Some(value) {
                            continue;
                        }
                        slot.last_json = Some(value.clone());
                        let js_val = crate::host::json_to_js(cx, value);
                        // SAFETY: dup signal handle for writing outside the borrow.
                        let sig = unsafe { qjs::JS_DupValue(cx, slot.signal) };
                        updates.push((sig, js_val));
                    } else {
                        let js_val = crate::host::json_to_js(cx, value);
                        let sig = crate::reactive::new_signal(cx, js_val);
                        // SAFETY: `new_signal` dups `js_val`; release our temporary ref.
                        unsafe { qjs::JS_FreeValue(cx, js_val) };
                        entry.props.insert(
                            key.clone(),
                            PropSlot {
                                signal: sig,
                                last_json: Some(value.clone()),
                            },
                        );
                    }
                }
                for (key, slot) in &mut entry.props {
                    if !map.contains_key(key) && slot.last_json.is_some() {
                        slot.last_json = None;
                        // SAFETY: dup signal + sentinel for writing outside the borrow.
                        let sig = unsafe { qjs::JS_DupValue(cx, slot.signal) };
                        let unset = unsafe { qjs::JS_DupValue(cx, sentinel) };
                        updates.push((sig, unset));
                    }
                }
            }
            None => {
                if let Some(entry) = table.get_mut(stamp) {
                    for slot in entry.props.values_mut() {
                        if slot.last_json.is_some() {
                            slot.last_json = None;
                            // SAFETY: dup signal + sentinel for writing outside the borrow.
                            let sig = unsafe { qjs::JS_DupValue(cx, slot.signal) };
                            let unset = unsafe { qjs::JS_DupValue(cx, sentinel) };
                            updates.push((sig, unset));
                        }
                    }
                }
            }
        }
    }
    if !updates.is_empty() {
        crate::reactive::batch_with(cx, || {
            for (sig, next_val) in updates {
                crate::reactive::set_signal(cx, sig, next_val);
                // SAFETY: temporary dup created above.
                unsafe { qjs::JS_FreeValue(cx, sig) };
            }
        });
        let done = crate::reactive::finish_value(cx, UNDEFINED);
        // SAFETY: inline tag check and error reporting.
        unsafe {
            if qjs::JS_IsException(done) {
                crate::web::js::report_exception(cx);
            } else {
                qjs::JS_FreeValue(cx, done);
            }
        }
    }
    if props.is_none() {
        let mut table = dev(cx).prop_overrides.borrow_mut();
        let remove = table
            .get(stamp)
            .is_some_and(|e| e.live_proxies == 0 && e.all_unset());
        if remove && let Some(entry) = table.remove(stamp) {
            for (_, slot) in entry.props {
                // SAFETY: signal value owned by the table.
                unsafe { qjs::JS_FreeValue(cx, slot.signal) };
            }
        }
    }
    true
}

#[cfg(test)]
mod test_support {
    use nsh_core::NodeId;
    use rquickjs::qjs;

    use crate::Host;

    /// The id of the node in global `name`, if it holds one.
    pub(super) fn global_node(host: &Host, name: &str) -> Option<NodeId> {
        host.with_raw(|cx| {
            let name = std::ffi::CString::new(name).unwrap();
            // SAFETY: a live context; the values read are freed.
            unsafe {
                let global = qjs::JS_GetGlobalObject(cx);
                let v = qjs::JS_GetPropertyStr(cx, global, name.as_ptr());
                let id = crate::dom::node_id(cx, v);
                qjs::JS_FreeValue(cx, v);
                qjs::JS_FreeValue(cx, global);
                id
            }
        })
    }
}

/// Stamps per node and `node_source`, through a hot update.
#[cfg(test)]
mod stamp_tests {
    use super::{NodeSource, test_support::global_node};
    use crate::Host;

    fn source(module: &str, anchor: &str, line: u32, column: u32) -> Option<NodeSource> {
        Some(NodeSource {
            module: module.to_owned(),
            anchor: anchor.to_owned(),
            line,
            column,
            instance_key: None,
        })
    }

    #[test]
    fn stamped_elements_say_where_they_were_written() {
        let host = Host::new().unwrap();
        host.eval_source(
            r#"
            import { element, text, anchor } from "nsh:rt";
            const a0 = anchor("src/App.tsx", "App", 3);
            const a1 = anchor("src/App.tsx", "Footer", 12);
            globalThis.view = element("view", a0, 2, 7);
            globalThis.footer = element("text", a1, 0, 30);
            globalThis.label = text("hi");
            globalThis.plain = element("view");
            "#,
        )
        .unwrap();
        let id = |name| global_node(&host, name).unwrap();
        assert_eq!(
            host.node_source(id("view")),
            source("src/App.tsx", "App", 5, 7)
        );
        assert_eq!(
            host.node_source(id("footer")),
            source("src/App.tsx", "Footer", 12, 30)
        );
        // Text nodes and nodes made without a stamp say nothing.
        assert_eq!(host.node_source(id("label")), None);
        assert_eq!(host.node_source(id("plain")), None);
        assert_eq!(host.node_source(nsh_core::NodeId::MAX - 1), None);
    }

    #[test]
    fn an_anchor_run_again_moves_its_nodes() {
        let host = Host::new().unwrap();
        host.eval_source(
            r#"
            import { element, anchor } from "nsh:rt";
            globalThis.anchor = anchor;
            const a0 = anchor("m", "List", 4);
            globalThis.row = element("view", a0, 3, 9);
            "#,
        )
        .unwrap();
        let row = global_node(&host, "row").unwrap();
        assert_eq!(host.node_source(row), source("m", "List", 7, 9));
        // The module runs again with its statement two lines lower: same anchor.
        host.eval_script("again.js", r#"anchor("m", "List", 6) === 0"#)
            .unwrap();
        assert_eq!(host.node_source(row), source("m", "List", 9, 9));
    }

    /// A hot update that edits one component: the other component's live
    /// nodes, which it does not render again, report their new lines.
    #[test]
    fn untouched_components_report_their_new_lines_after_a_hot_update() {
        let host = Host::new().unwrap();
        host.eval_source(
            r#"
            import "nsh:hot";
            import { mount } from "nsh";
            import { element, insert, anchor, component } from "nsh:rt";
            // The module as the compiler writes it, `Header` growing by `grow`
            // lines and pushing `Footer` and `App` down.
            const run = (label, grow) => (module, exports, require) => {
                const a0 = anchor("main", "Header", 3);
                const a1 = anchor("main", "Footer", 10 + grow);
                const a2 = anchor("main", "App", 14 + grow);
                const Header = __nsh_hot.component("main", "Header", () => {
                    const v = element("text", a0, 1, 10);
                    insert(v, label);
                    globalThis.header = v;
                    return v;
                }, "header-" + label);
                const Footer = __nsh_hot.component("main", "Footer", () => {
                    const v = element("view", a1, 1, 10);
                    globalThis.footer = v;
                    return v;
                }, "footer");
                const App = __nsh_hot.component("main", "App", () => {
                    const v = element("view", a2, 1, 10);
                    insert(v, [component(Header, {}, a2, 2, 5), component(Footer, {}, a2, 3, 5)]);
                    return v;
                }, "app");
                mount(App);
            };
            globalThis.run = run;
            __nsh_hot.define("main", run("one", 0), false);
            __nsh_hot.start("main", {});
            "#,
        )
        .unwrap();
        let footer = global_node(&host, "footer").unwrap();
        assert_eq!(host.node_source(footer), source("main", "Footer", 11, 10));
        let header = global_node(&host, "header").unwrap();
        assert_eq!(host.node_source(header), source("main", "Header", 4, 10));
        host.eval_source(r#"__nsh_hot.update({ main: run("two", 3) });"#)
            .unwrap();
        // The header rendered again; the footer's node is the same one.
        let new_header = global_node(&host, "header").unwrap();
        assert_ne!(new_header, header);
        assert_eq!(global_node(&host, "footer"), Some(footer));
        assert_eq!(host.node_source(footer), source("main", "Footer", 14, 10));
        assert_eq!(
            host.node_source(new_header),
            source("main", "Header", 4, 10)
        );
    }
}

/// Instances of hot components, their call sites, props and cleanup.
#[cfg(test)]
mod instance_tests {
    use super::{InstanceRef, NodeSource, PropValue, test_support::global_node};
    use crate::Host;

    const MODULE: &str = r#"
        import "nsh:hot";
        import { mount, signal } from "nsh";
        import { element, insert, anchor, component, cond, list } from "nsh:rt";
        globalThis.renders = 0;
        globalThis.shown = signal(true);
        const run = (module, exports, require) => {
            const a0 = anchor("main", "Card", 2);
            const a1 = anchor("main", "App", 9);
            const Card = __nsh_hot.component("main", "Card", (props) => {
                const v = element("view", a0, 1, 10);
                globalThis.card = v;
                // A nested, anonymous component folds into Card.
                insert(v, component((p) => {
                    const inner = element("text");
                    globalThis.inner = inner;
                    return inner;
                }, {}));
                return v;
            }, "card");
            const App = __nsh_hot.component("main", "App", () => {
                const v = element("view", a1, 1, 10);
                globalThis.app = v;
                insert(v, cond(() => shown(), () => component(Card, {
                    title: "Hello",
                    count: 3,
                    on: true,
                    none: null,
                    onPress() {},
                    get children() { globalThis.renders++; return element("text"); },
                }, a1, 2, 7)));
                insert(v, component(list, { each: [], children: () => element("view") }, a1, 4, 7));
                return v;
            }, "app");
            mount(App);
        };
        __nsh_hot.define("main", run, false);
        __nsh_hot.start("main", {});
    "#;

    fn site(line: u32, column: u32) -> Option<NodeSource> {
        Some(NodeSource {
            module: "main".to_owned(),
            anchor: "App".to_owned(),
            line,
            column,
            instance_key: None,
        })
    }

    #[test]
    fn nodes_name_the_instances_that_rendered_them_innermost_first() {
        let host = Host::new().unwrap();
        host.eval_source(MODULE).unwrap();
        let card = global_node(&host, "card").unwrap();
        let chain: Vec<(String, Option<NodeSource>)> = host
            .node_instances(card)
            .into_iter()
            .map(|i: InstanceRef| (i.key, i.call_site))
            .collect();
        assert_eq!(
            chain,
            [
                ("main:Card".to_owned(), site(11, 7)),
                ("main:App".to_owned(), None),
            ]
        );
        // The nested component's node belongs to Card's instance.
        let inner = global_node(&host, "inner").unwrap();
        assert_eq!(host.node_instances(inner)[0].key, "main:Card");
        let app = global_node(&host, "app").unwrap();
        assert_eq!(host.node_instances(app).len(), 1);
    }

    #[test]
    fn a_native_components_host_node_takes_its_call_site() {
        let host = Host::new().unwrap();
        host.eval_source(MODULE).unwrap();
        let mut ops = Vec::new();
        ops.extend(host.take_ops().ops);
        let list = ops
            .iter()
            .find_map(|op| match op {
                nsh_core::Op::Create {
                    id,
                    tag: nsh_core::Tag::List,
                } => Some(*id),
                _ => None,
            })
            .unwrap();
        assert_eq!(host.node_source(list), site(13, 7));
    }

    #[test]
    fn props_are_read_without_calling_getters() {
        let host = Host::new().unwrap();
        host.eval_source(MODULE).unwrap();
        let card = global_node(&host, "card").unwrap();
        let instance = host.node_instances(card)[0].id;
        let renders = |host: &Host| host.eval_script("r.js", "renders === 0").unwrap();
        assert!(renders(&host));
        let props = host.instance_props(instance);
        assert_eq!(
            props,
            [
                ("title".to_owned(), PropValue::Text("Hello".to_owned())),
                ("count".to_owned(), PropValue::Number(3.0)),
                ("on".to_owned(), PropValue::Bool(true)),
                ("none".to_owned(), PropValue::Null),
                ("onPress".to_owned(), PropValue::Function),
                ("children".to_owned(), PropValue::Getter),
            ]
        );
        // Listing them ran no getter.
        assert!(renders(&host));
    }

    /// Only a native component's host node takes its use's site: not the
    /// placeholders of rows rendered later, nor what the body of a hot
    /// component makes, nor a second native component used without a stamp.
    #[test]
    fn only_host_nodes_take_a_use_s_call_site() {
        let host = Host::new().unwrap();
        host.set_lazy_rows(true);
        host.eval_source(
            r#"
            import "nsh:hot";
            import { mount } from "nsh";
            import { element, insert, anchor, component, each, list } from "nsh:rt";
            const run = (module, exports, require) => {
                const a0 = anchor("main", "Rows", 2);
                const a1 = anchor("main", "App", 20);
                const Rows = __nsh_hot.component("main", "Rows", () => {
                    const v = element("view", a0, 1, 10);
                    const items = Array.from({ length: 200 }, (_, i) => i);
                    insert(v, each(() => items, (i) => element("view")));
                    insert(v, component(list, { each: [], children: () => element("view") }, a0, 2, 5));
                    insert(v, component(list, { each: [], children: () => element("view") }, a0, 3, 5));
                    insert(v, component(list, { each: [], children: () => element("view") }));
                    return v;
                }, "rows");
                const App = __nsh_hot.component("main", "App", () => {
                    const v = element("view", a1, 1, 10);
                    insert(v, component(Rows, {}, a1, 2, 7));
                    return v;
                }, "app");
                mount(App);
            };
            __nsh_hot.define("main", run, false);
            __nsh_hot.start("main", {});
            "#,
        )
        .unwrap();
        let mut ops = Vec::new();
        ops.extend(host.take_ops().ops);
        let placeholders: Vec<nsh_core::NodeId> = ops
            .iter()
            .filter_map(|op| match op {
                nsh_core::Op::Placeholder { id } => Some(*id),
                _ => None,
            })
            .collect();
        assert!(!placeholders.is_empty(), "lazy rows made placeholders");
        for id in placeholders {
            assert_eq!(host.node_source(id), None, "placeholder {id}");
        }
        let lists: Vec<nsh_core::NodeId> = ops
            .iter()
            .filter_map(|op| match op {
                nsh_core::Op::Create {
                    id,
                    tag: nsh_core::Tag::List,
                } => Some(*id),
                _ => None,
            })
            .collect();
        let rows = |line| {
            Some(NodeSource {
                module: "main".to_owned(),
                anchor: "Rows".to_owned(),
                line,
                column: 5,
                instance_key: None,
            })
        };
        assert_eq!(lists.len(), 3);
        assert_eq!(host.node_source(lists[0]), rows(4));
        assert_eq!(host.node_source(lists[1]), rows(5));
        // Unstamped: neither the hot component's use nor a sibling's site.
        assert_eq!(host.node_source(lists[2]), None);
    }

    /// The native components of `nsh` and `nsh/native` give their host
    /// nodes their uses' sites: a stack, its page, a registered native
    /// component and a dialog (whose modal is made when it opens).
    #[test]
    fn native_components_hosts_report_their_own_call_sites() {
        let host = Host::with_options(crate::HostOptions {
            ui_sets: vec![nsh_base::registry()],
            ..Default::default()
        })
        .unwrap();
        host.eval_source(
            r#"
            import "nsh:hot";
            import { mount, nativeComponent } from "nsh";
            import { NavStack, NavPage, createNavStack, Dialog } from "nsh/base";
            import { element, insert, anchor, component } from "nsh:rt";
            const run = (module, exports, require) => {
                const a0 = anchor("main", "App", 1);
                const Map = nativeComponent("com.example.map", { props: [] });
                const App = __nsh_hot.component("main", "App", () => {
                    const v = element("view", a0, 1, 3);
                    insert(v, component(NavStack, {
                        state: createNavStack(["home"]),
                        children: (route) => component(NavPage, { title: "Home" }, a0, 3, 9),
                    }, a0, 2, 5));
                    insert(v, component(Map, {}, a0, 4, 5));
                    insert(v, component(Dialog, { open: true }, a0, 5, 5));
                    return v;
                }, "app");
                mount(App);
            };
            __nsh_hot.define("main", run, false);
            __nsh_hot.start("main", {});
            "#,
        )
        .unwrap();
        let mut ops = Vec::new();
        ops.extend(host.take_ops().ops);
        let made = |tag: nsh_core::Tag| {
            ops.iter()
                .find_map(|op| match op {
                    nsh_core::Op::Create { id, tag: t } if *t == tag => Some(*id),
                    _ => None,
                })
                .unwrap_or_else(|| panic!("no {tag:?} made"))
        };
        let site = |line, column| {
            Some(NodeSource {
                module: "main".to_owned(),
                anchor: "App".to_owned(),
                line,
                column,
                instance_key: None,
            })
        };
        assert_eq!(host.node_source(made(nsh_core::Tag::Stack)), site(3, 5));
        assert_eq!(
            host.node_source(made(nsh_core::Tag::Screen)),
            Some(NodeSource {
                module: "main".to_owned(),
                anchor: "App".to_owned(),
                line: 4,
                column: 9,
                instance_key: Some("0".to_owned()),
            })
        );
        assert_eq!(host.node_source(made(nsh_core::Tag::Native)), site(5, 5));
        assert_eq!(host.node_source(made(nsh_core::Tag::Modal)), site(6, 5));
    }

    #[test]
    fn an_instance_goes_with_its_owner() {
        let host = Host::new().unwrap();
        host.eval_source(MODULE).unwrap();
        let card = global_node(&host, "card").unwrap();
        let instance = host.node_instances(card)[0].id;
        assert!(!host.instance_props(instance).is_empty());
        host.eval_script("hide.js", "shown.set(false)").unwrap();
        assert!(host.instance_props(instance).is_empty());
    }
}

/// Dev reactive prop-override bridge (`__nsh_prop_override` + `design.overrideJsProps`).
#[cfg(test)]
mod prop_override_tests {
    use super::{PropValue, test_support::global_node};
    use crate::Host;

    fn text_ops(host: &Host) -> Vec<String> {
        let mut ops = Vec::new();
        ops.extend(host.take_ops().ops);
        ops.into_iter()
            .filter_map(|op| match op {
                nsh_core::Op::CreateText { text, .. } | nsh_core::Op::SetText { text, .. } => {
                    Some(text)
                }
                _ => None,
            })
            .collect()
    }

    #[test]
    fn override_js_props_updates_fine_grained_without_remount_and_reverts_on_null() {
        let host = Host::new().unwrap();
        host.eval_source(
            r#"
            import "nsh:hot";
            import { mount, signal } from "nsh";
            import {
                element, insert, anchor, component, cond, propOverride as __nsh_prop_override
            } from "nsh:rt";
            import { design } from "nsh/design";
            globalThis.design = design;
            globalThis.cardMounts = 0;
            globalThis.titleReads = 0;
            globalThis.featuredReads = 0;

            const run = (module, exports, require) => {
                const a0 = anchor("src/Card.tsx", "Card", 2);
                const a1 = anchor("src/Sidebar.tsx", "Sidebar", 10);
                const Card = __nsh_hot.component("src/Card.tsx", "Card", (props) => {
                    globalThis.cardMounts++;
                    const localState = signal(42);
                    globalThis.localState = localState;
                    const root = element("view", a0, 1, 5);
                    globalThis.cardNode = root;
                    const titleEl = element("text", a0, 2, 7);
                    insert(titleEl, () => {
                        globalThis.titleReads++;
                        return props.title;
                    });
                    insert(root, titleEl);
                    insert(root, cond(() => {
                        globalThis.featuredReads++;
                        return Boolean(props.featured);
                    }, () => {
                        const badge = element("text", a0, 3, 9);
                        insert(badge, "FEATURED");
                        return badge;
                    }));
                    return root;
                }, "card-1");

                const Sidebar = __nsh_hot.component("src/Sidebar.tsx", "Sidebar", () => {
                    const v = element("view", a1, 1, 5);
                    insert(v, component(
                        Card,
                        __nsh_prop_override({ title: "Lisbon" }, a1, 2, 6),
                        a1, 2, 6
                    ));
                    return v;
                }, "sidebar-1");
                mount(Sidebar);
            };
            __nsh_hot.define("main", run, false);
            __nsh_hot.start("main", {});
            "#,
        )
        .unwrap();

        let initial = text_ops(&host);
        assert!(initial.contains(&"Lisbon".to_owned()), "{initial:?}");
        assert!(!initial.contains(&"FEATURED".to_owned()), "{initial:?}");
        assert!(
            host.eval_script(
                "c0.js",
                "cardMounts === 1 && titleReads === 1 && featuredReads === 1"
            )
            .unwrap()
        );

        // `instance_props` unwraps the Proxy transparently and reports authored static props.
        let card_node = global_node(&host, "cardNode").unwrap();
        let inst_id = host.node_instances(card_node)[0].id;
        assert_eq!(
            host.instance_props(inst_id),
            [("title".to_owned(), PropValue::Text("Lisbon".to_owned()))]
        );

        // Mutate local state inside Card to prove no remount occurs on override.
        host.eval_script("state.js", "localState.set(99)").unwrap();

        // Override ONLY `title` via `design.overrideJsProps` -> updates <Text> synchronously,
        // does NOT remount Card, does NOT re-evaluate `featured`, preserves localState === 99.
        assert!(
            host.eval_script(
                "o1.js",
                r#"design.overrideJsProps("src/Sidebar.tsx:12:6", { title: "Porto" }) === true"#
            )
            .unwrap()
        );
        let ops = text_ops(&host);
        assert!(ops.contains(&"Porto".to_owned()), "{ops:?}");
        assert!(!ops.contains(&"FEATURED".to_owned()), "{ops:?}");
        assert!(
            host.eval_script(
                "c1.js",
                "cardMounts === 1 && localState() === 99 && titleReads === 2 && featuredReads === 1"
            )
            .unwrap()
        );

        // Override previously unauthored `featured: true` alongside unchanged `title: "Porto"`:
        // ONLY `featured` re-evaluates; `title` does not even re-read!
        assert!(
            host.eval_script(
                "o2.js",
                r#"design.overrideJsProps("src/Sidebar.tsx:12:6", { title: "Porto", featured: true }) === true"#
            )
            .unwrap()
        );
        let ops = text_ops(&host);
        assert!(ops.contains(&"FEATURED".to_owned()), "{ops:?}");
        assert!(
            host.eval_script(
                "c2.js",
                "cardMounts === 1 && localState() === 99 && titleReads === 2 && featuredReads === 2"
            )
            .unwrap()
        );

        // Clear overrides with `null` -> reverts both `title` and `featured` to authored values.
        assert!(
            host.eval_script(
                "o3.js",
                r#"design.overrideJsProps("src/Sidebar.tsx:12:6", null) === true"#
            )
            .unwrap()
        );
        let ops = text_ops(&host);
        assert!(ops.contains(&"Lisbon".to_owned()), "{ops:?}");
        assert!(
            host.eval_script(
                "c3.js",
                "cardMounts === 1 && localState() === 99 && titleReads === 3 && featuredReads === 3"
            )
            .unwrap()
        );
    }

    #[test]
    fn split_props_and_hmr_anchor_shift_preserve_reactive_overrides_and_cleanup() {
        let mut host = Host::new().unwrap();
        host.set_error_handler(Box::new(|err| panic!("unexpected JS error: {err}")));
        host.eval_source(
            r#"
            import "nsh:hot";
            import { mount, signal, split } from "nsh";
            import {
                element, insert, anchor, component, cond, propOverride as __nsh_prop_override
            } from "nsh:rt";
            import { design } from "nsh/design";
            globalThis.design = design;
            globalThis.shown = signal(true);

            const makeRun = (sidebarLine) => (module, exports, require) => {
                const a0 = anchor("src/Card.tsx", "Card", 2);
                const a1 = anchor("src/Sidebar.tsx", "Sidebar", sidebarLine);
                const Card = __nsh_hot.component("src/Card.tsx", "Card", (props) => {
                    const [local] = split(props, ["title"]);
                    const el = element("text", a0, 1, 5);
                    insert(el, () => local.title);
                    return el;
                }, "card-split");
                const Sidebar = __nsh_hot.component("src/Sidebar.tsx", "Sidebar", () => {
                    const root = element("view", a1, 1, 5);
                    insert(root, cond(() => shown(), () => component(
                        Card,
                        __nsh_prop_override({ title: "Alpha" }, a1, 2, 4),
                        a1, 2, 4
                    )));
                    return root;
                }, "sidebar-stable");
                mount(Sidebar);
            };
            globalThis.makeRun = makeRun;
            __nsh_hot.define("main", makeRun(10), false);
            __nsh_hot.start("main", {});
            "#,
        )
        .unwrap();

        let initial = text_ops(&host);
        assert!(initial.contains(&"Alpha".to_owned()), "initial={initial:?}");
        // `split(props, ["title"])` stays reactive!
        assert!(
            host.eval_script(
                "s1.js",
                r#"design.overrideJsProps("src/Sidebar.tsx:12:4", { title: "Beta" }) === true"#
            )
            .unwrap()
        );
        let ops = text_ops(&host);
        assert!(ops.contains(&"Beta".to_owned()), "{ops:?}");

        // Hot update shifts Sidebar anchor from line 10 -> 15 without remounting Card.
        host.eval_source(r#"__nsh_hot.update({ main: makeRun(15) });"#)
            .unwrap();
        let _ = text_ops(&host);

        // New stamp line (15 + 2 = 17) drives the same live signal!
        assert!(
            host.eval_script(
                "s2.js",
                r#"design.overrideJsProps("src/Sidebar.tsx:17:4", { title: "Gamma" }) === true"#
            )
            .unwrap()
        );
        let ops = text_ops(&host);
        assert!(ops.contains(&"Gamma".to_owned()), "{ops:?}");

        // Unmount Card and clear override -> map entry reclaimed with zero leaks.
        host.eval_script("u1.js", "shown.set(false)").unwrap();
        assert!(
            host.eval_script(
                "u2.js",
                r#"design.overrideJsProps("src/Sidebar.tsx:17:4", null) === true"#
            )
            .unwrap()
        );
        let remaining = host.with_raw(|cx| super::dev(cx).prop_overrides.borrow().len());
        assert_eq!(remaining, 0, "unmounted cleared stamp should be reclaimed");
    }

    #[test]
    fn per_instance_each_dev_ids_isolate_prop_overrides_from_siblings() {
        let host = Host::new().unwrap();
        host.eval_source(
            r#"
            import "nsh:hot";
            import { mount } from "nsh";
            import { design } from "nsh/design";
            import {
                element, insert, anchor, component, each, propOverride as __nsh_prop_override
            } from "nsh:rt";
            globalThis.design = design;
            globalThis.reads = { a: 0, b: 0 };

            const run = () => {
                const a0 = anchor("src/List.tsx", "List", 10);
                const Card = __nsh_hot.component("src/List.tsx", "Card", (props) => {
                    const box = element("view", a0, 1, 4);
                    const lbl = element("text", a0, 2, 6);
                    insert(lbl, () => {
                        globalThis.reads[props.id] = (globalThis.reads[props.id] || 0) + 1;
                        return props.title;
                    });
                    insert(box, lbl);
                    globalThis["node_" + props.id] = box;
                    return box;
                }, "card");
                const App = __nsh_hot.component("src/List.tsx", "App", () => {
                    const root = element("view", a0, 0, 2);
                    insert(root, each(
                        () => [{ id: "a", title: "Alpha" }, { id: "b", title: "Beta" }],
                        (item) => component(
                            Card,
                            __nsh_prop_override(
                                { get id() { return item().id; }, get title() { return item().title; } },
                                a0,
                                5,
                                8,
                            ),
                            a0,
                            5,
                            8,
                        ),
                        (item) => item.id,
                    ));
                    return root;
                }, "app");
                mount(App);
            };
            __nsh_hot.define("main", run, false);
            __nsh_hot.start("main", {});
            "#,
        )
        .unwrap();

        let node_a = global_node(&host, "node_a").unwrap();
        let node_b = global_node(&host, "node_b").unwrap();
        let src_a = host.node_source(node_a).expect("node a stamped");
        let src_b = host.node_source(node_b).expect("node b stamped");
        assert_eq!(src_a.instance_key.as_deref(), Some("a"));
        assert_eq!(src_b.instance_key.as_deref(), Some("b"));

        let _ = text_ops(&host);
        assert!(
            host.eval_script(
                "ra0",
                "(globalThis.__ra0 = globalThis.reads.a, globalThis.__ra0 >= 1)"
            )
            .unwrap()
        );
        // Override ONLY instance `@b` (NOT sibling `@a`!).
        assert!(
            host.eval_script(
                "ov_b",
                r#"design.overrideJsProps("src/List.tsx:15:8@b", { title: "Beta Edited" }) === true"#
            )
            .unwrap()
        );
        let ops = text_ops(&host);
        assert!(ops.contains(&"Beta Edited".to_owned()), "{ops:?}");
        assert!(!ops.contains(&"Alpha".to_owned()), "{ops:?}");
        assert!(
            host.eval_script("ra1", "globalThis.reads.a === globalThis.__ra0")
                .unwrap(),
            "sibling instance @a must NOT re-evaluate when @b is overridden"
        );
    }
}

//! Isolated, hardened QuickJS sandbox for one-shot async script execution.
//!
//! [`ScriptSandbox`] builds a fresh QuickJS runtime per call with strict
//! memory, stack, and execution-time ceilings, an external cancellation flag,
//! language hardening ([`crate::sandbox::harden`]), captured `console` output,
//! `crypto.randomUUID()`, and a single synchronous host bridge function
//! (`__hostCall`). No DOM, filesystem, network, process, or module loader APIs
//! are installed.

use std::{
    cell::{Cell, RefCell},
    fmt,
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use nsh_core::js::Limits;
use rquickjs::{
    CatchResultExt, CaughtError, Context, Ctx, Exception, Function, Object, Persistent, Promise,
    Runtime, Value,
    context::EvalOptions,
    function::{Opt, Rest},
};
use serde::{Deserialize, Serialize};

use crate::{
    console,
    sandbox::{self, Budget, HeapAllocator, Phase},
};

/// Upper bound applied to [`SandboxLimits::wall_budget`].
const MAX_WALL_BUDGET: Duration = Duration::from_secs(60);

/// Resource limits for a [`ScriptSandbox`] execution.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SandboxLimits {
    /// QuickJS heap ceiling in bytes (default: 64 MiB; 0 disables the cap).
    pub memory_bytes: usize,
    /// QuickJS interpreter stack ceiling in bytes (default: 1 MiB).
    pub stack_bytes: usize,
    /// Maximum execution time budget (default: 10 s; clamped to at most 60 s).
    pub wall_budget: Duration,
    /// Maximum total bytes captured across `console.*` entries (default: 64 KiB).
    pub max_console_bytes: usize,
}

impl Default for SandboxLimits {
    fn default() -> Self {
        Self {
            memory_bytes: 64 * 1024 * 1024,
            stack_bytes: 1024 * 1024,
            wall_budget: Duration::from_secs(10),
            max_console_bytes: 64 * 1024,
        }
    }
}

/// One captured `console.*` log entry emitted during sandbox execution.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SandboxLogEntry {
    /// Console severity level (`"log"`, `"info"`, `"warn"`, or `"error"`).
    pub level: String,
    /// Formatted message text.
    pub message: String,
}

/// Structured error returned when a sandboxed script fails or is terminated.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SandboxError {
    /// Machine-readable error code (`"SYNTAX_ERROR"`, `"RUNTIME_ERROR"`,
    /// `"TIMEOUT"`, `"CANCELLED"`, `"OUT_OF_MEMORY"`, `"REFUSAL"`, or a
    /// bridge-supplied code).
    pub code: String,
    /// Human-readable error message.
    pub message: String,
    /// Optional actionable hint associated with the error.
    pub hint: Option<String>,
    /// Optional target node identifier associated with the error.
    pub node_id: Option<String>,
    /// Optional 1-based source line number where the error occurred.
    pub line: Option<u32>,
    /// Optional 1-based source column number where the error occurred.
    pub column: Option<u32>,
    /// Optional formatted JavaScript stack trace.
    pub stack: Option<String>,
}

impl SandboxError {
    fn simple(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            hint: None,
            node_id: None,
            line: None,
            column: None,
            stack: None,
        }
    }
}

impl fmt::Display for SandboxError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "[{}] {}", self.code, self.message)
    }
}

impl std::error::Error for SandboxError {}

/// Output of running a script through [`ScriptSandbox::run_async`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SandboxRunOutput {
    /// Whether the script settled without error, timeout, cancellation, or OOM.
    pub ok: bool,
    /// JSON-serialized resolved value when `ok` is `true` (`None` for
    /// `undefined` or on failure).
    pub value: Option<serde_json::Value>,
    /// Structured error details when `ok` is `false`.
    pub error: Option<SandboxError>,
    /// Console entries captured during execution, in emission order.
    pub logs: Vec<SandboxLogEntry>,
    /// Total elapsed wall-clock duration of the run, in milliseconds.
    pub duration_ms: f64,
}

/// Synchronous host dispatch called from inside the QuickJS worker thread.
///
/// `method` is a bridge RPC name and the second argument is the parsed JSON
/// parameters value.
pub type SandboxBridgeFn =
    Box<dyn Fn(&str, serde_json::Value) -> Result<serde_json::Value, SandboxError> + Send + Sync>;

/// Isolated, hardened QuickJS runtime for one-shot async script execution.
pub struct ScriptSandbox;

impl ScriptSandbox {
    /// Evaluates `prelude_js` (which may wrap and hide `__hostCall(method, paramsJson)`),
    /// then executes `user_js` wrapped as an async IIFE `(async () => { ...user_js... })()`
    /// inside an isolated, hardened QuickJS runtime on the calling thread, draining
    /// promises until settled, timed out, out of memory, or `cancel` becomes `true`.
    pub fn run_async(
        prelude_js: &str,
        user_js: &str,
        filename: &str,
        limits: SandboxLimits,
        cancel: Arc<AtomicBool>,
        bridge: SandboxBridgeFn,
    ) -> SandboxRunOutput {
        let started_at = Instant::now();
        let wall_budget = limits.wall_budget.min(MAX_WALL_BUDGET);

        if cancel.load(Ordering::Relaxed) {
            return SandboxRunOutput {
                ok: false,
                value: None,
                error: Some(SandboxError::simple(
                    "CANCELLED",
                    "script execution was cancelled",
                )),
                logs: Vec::new(),
                duration_ms: started_at.elapsed().as_secs_f64() * 1000.0,
            };
        }

        let (allocator, exhausted) = HeapAllocator::new(limits.memory_bytes);
        let rt = match Runtime::new_with_alloc(allocator) {
            Ok(rt) => rt,
            Err(err) => {
                let error = if exhausted.load(Ordering::Relaxed) {
                    oom_error(limits.memory_bytes)
                } else {
                    SandboxError::simple(
                        "RUNTIME_ERROR",
                        format!("failed to initialize JS runtime: {err}"),
                    )
                };
                return SandboxRunOutput {
                    ok: false,
                    value: None,
                    error: Some(error),
                    logs: Vec::new(),
                    duration_ms: started_at.elapsed().as_secs_f64() * 1000.0,
                };
            }
        };

        rt.set_max_stack_size(limits.stack_bytes);

        let nsh_limits = Limits {
            memory_bytes: limits.memory_bytes,
            stack_bytes: limits.stack_bytes,
            load_budget: wall_budget,
            call_budget: wall_budget,
            ..Limits::default()
        };
        let budget = Budget::new(nsh_limits);
        let cancelled_tripped = Rc::new(Cell::new(false));
        let wall_timed_out = Rc::new(Cell::new(false));

        {
            let mut budget_interrupt = budget.interrupt_handler(None);
            let cancel_ih = cancel.clone();
            let cancelled_ih = cancelled_tripped.clone();
            let wall_ih = wall_timed_out.clone();
            rt.set_interrupt_handler(Some(Box::new(move || {
                if cancel_ih.load(Ordering::Relaxed) {
                    cancelled_ih.set(true);
                    return true;
                }
                if budget_interrupt() {
                    return true;
                }
                if started_at.elapsed() > wall_budget {
                    wall_ih.set(true);
                    return true;
                }
                false
            })));
        }

        let logs = Rc::new(RefCell::new(ConsoleCapture::new(limits.max_console_bytes)));

        let outcome = run_in_runtime(
            &rt,
            prelude_js,
            user_js,
            filename,
            limits,
            wall_budget,
            started_at,
            &budget,
            &exhausted,
            &cancel,
            &cancelled_tripped,
            &wall_timed_out,
            &logs,
            bridge,
        );

        // Clear the interrupt handler before dropping the runtime so no closure
        // captures outlive local state.
        rt.set_interrupt_handler(None);
        drop(rt);

        let captured_logs = logs.borrow_mut().take();
        let duration_ms = started_at.elapsed().as_secs_f64() * 1000.0;

        match outcome {
            Ok(value) => SandboxRunOutput {
                ok: true,
                value,
                error: None,
                logs: captured_logs,
                duration_ms,
            },
            Err(error) => SandboxRunOutput {
                ok: false,
                value: None,
                error: Some(*error),
                logs: captured_logs,
                duration_ms,
            },
        }
    }
}

type SandboxResult<T> = Result<T, Box<SandboxError>>;

#[allow(clippy::too_many_arguments)]
fn run_in_runtime(
    rt: &Runtime,
    prelude_js: &str,
    user_js: &str,
    filename: &str,
    limits: SandboxLimits,
    wall_budget: Duration,
    started_at: Instant,
    budget: &Budget,
    exhausted: &Arc<AtomicBool>,
    cancel: &Arc<AtomicBool>,
    cancelled_tripped: &Rc<Cell<bool>>,
    wall_timed_out: &Rc<Cell<bool>>,
    logs: &Rc<RefCell<ConsoleCapture>>,
    bridge: SandboxBridgeFn,
) -> SandboxResult<Option<serde_json::Value>> {
    let cx = match Context::full(rt) {
        Ok(cx) => cx,
        Err(err) => {
            if exhausted.load(Ordering::Relaxed) {
                return Err(Box::new(oom_error(limits.memory_bytes)));
            }
            return Err(Box::new(SandboxError::simple(
                "RUNTIME_ERROR",
                format!("failed to create JS context: {err}"),
            )));
        }
    };

    let _running = budget.run(Phase::Call);

    // 1. Install minimal globals (`console`, `crypto.randomUUID`, `__hostCall`)
    //    and apply language hardening before evaluating any JS.
    let setup = cx.with(|cx| -> SandboxResult<()> {
        install_console(&cx, logs.clone()).map_err(|err| {
            Box::new(classify_engine_error(
                &cx,
                err,
                filename,
                limits,
                wall_budget,
                budget,
                exhausted,
                cancel,
                cancelled_tripped,
                wall_timed_out,
            ))
        })?;
        install_crypto(&cx).map_err(|err| {
            Box::new(classify_engine_error(
                &cx,
                err,
                filename,
                limits,
                wall_budget,
                budget,
                exhausted,
                cancel,
                cancelled_tripped,
                wall_timed_out,
            ))
        })?;
        install_host_call(&cx, bridge, cancel.clone(), cancelled_tripped.clone()).map_err(
            |err| {
                Box::new(classify_engine_error(
                    &cx,
                    err,
                    filename,
                    limits,
                    wall_budget,
                    budget,
                    exhausted,
                    cancel,
                    cancelled_tripped,
                    wall_timed_out,
                ))
            },
        )?;
        sandbox::harden(&cx).map_err(|err| {
            Box::new(classify_engine_error(
                &cx,
                err,
                filename,
                limits,
                wall_budget,
                budget,
                exhausted,
                cancel,
                cancelled_tripped,
                wall_timed_out,
            ))
        })?;
        Ok(())
    });
    setup?;
    check_terminations(
        limits,
        wall_budget,
        started_at,
        budget,
        exhausted,
        cancel,
        cancelled_tripped,
        wall_timed_out,
    )?;

    // 2. Evaluate trusted prelude (if non-empty).
    if !prelude_js.trim().is_empty() {
        cx.with(|cx| -> SandboxResult<()> {
            let mut opts = EvalOptions::default();
            opts.global = true;
            opts.strict = true;
            opts.filename = Some("<prelude>".to_owned());
            cx.eval_with_options::<(), _>(prelude_js, opts)
                .catch(&cx)
                .map_err(|err| {
                    Box::new(classify_caught_error(
                        err,
                        "<prelude>",
                        limits,
                        wall_budget,
                        budget,
                        exhausted,
                        cancel,
                        cancelled_tripped,
                        wall_timed_out,
                    ))
                })
        })?;
        check_terminations(
            limits,
            wall_budget,
            started_at,
            budget,
            exhausted,
            cancel,
            cancelled_tripped,
            wall_timed_out,
        )?;
    }

    // 3. Wrap `user_js` as an async IIFE without shifting line numbers:
    //    line 1 of `user_js` remains line 1 in QuickJS diagnostics, and the
    //    trailing newline guards against a trailing `//` line comment.
    let wrapped = format!("(async () => {{{user_js}\n}})()");
    let promise: Persistent<Promise<'static>> = cx.with(|cx| -> SandboxResult<_> {
        let mut opts = EvalOptions::default();
        opts.global = true;
        opts.strict = true;
        opts.filename = Some(filename.to_owned());
        let promise: Promise<'_> =
            cx.eval_with_options(wrapped, opts)
                .catch(&cx)
                .map_err(|err| {
                    Box::new(classify_caught_error(
                        err,
                        filename,
                        limits,
                        wall_budget,
                        budget,
                        exhausted,
                        cancel,
                        cancelled_tripped,
                        wall_timed_out,
                    ))
                })?;
        Ok(Persistent::save(&cx, promise))
    })?;

    // 4. Drain QuickJS pending jobs / microtasks until empty or terminated.
    let mut stray_job_error: Option<Box<SandboxError>> = None;
    loop {
        if cancel.load(Ordering::Relaxed) {
            cancelled_tripped.set(true);
            break;
        }
        if exhausted.load(Ordering::Relaxed) {
            break;
        }
        if started_at.elapsed() > wall_budget {
            wall_timed_out.set(true);
            break;
        }
        if !rt.is_job_pending() {
            break;
        }
        match rt.execute_pending_job() {
            Ok(true) => {}
            Ok(false) => break,
            Err(err_cx) => {
                let err = err_cx.0.with(|cx| {
                    let caught = CaughtError::from_error(&cx, rquickjs::Error::Exception);
                    classify_caught_error(
                        caught,
                        filename,
                        limits,
                        wall_budget,
                        budget,
                        exhausted,
                        cancel,
                        cancelled_tripped,
                        wall_timed_out,
                    )
                });
                if stray_job_error.is_none() {
                    stray_job_error = Some(Box::new(err));
                }
                if cancelled_tripped.get()
                    || wall_timed_out.get()
                    || exhausted.load(Ordering::Relaxed)
                {
                    break;
                }
            }
        }
    }

    // 5. Inspect the settled promise and serialize its resolved value.
    let result = cx.with(|cx| -> SandboxResult<Option<serde_json::Value>> {
        let restored = promise.restore(&cx).map_err(|err| {
            Box::new(classify_engine_error(
                &cx,
                err,
                filename,
                limits,
                wall_budget,
                budget,
                exhausted,
                cancel,
                cancelled_tripped,
                wall_timed_out,
            ))
        })?;

        if let Some(term) = termination_error(
            limits,
            wall_budget,
            started_at,
            budget,
            exhausted,
            cancel,
            cancelled_tripped,
            wall_timed_out,
            false,
        ) {
            return Err(Box::new(term));
        }

        match restored.result::<Value<'_>>() {
            Some(Ok(value)) => {
                // Even if the script caught an internal OOM, `exhausted` is authoritative.
                if exhausted.load(Ordering::Relaxed) {
                    return Err(Box::new(oom_error(limits.memory_bytes)));
                }
                if let Some(err) = stray_job_error.take() {
                    return Err(err);
                }
                serialize_return_value(
                    &cx,
                    &value,
                    filename,
                    limits,
                    wall_budget,
                    budget,
                    exhausted,
                    cancel,
                    cancelled_tripped,
                    wall_timed_out,
                )
            }
            Some(Err(err)) => Err(Box::new(classify_engine_error(
                &cx,
                err,
                filename,
                limits,
                wall_budget,
                budget,
                exhausted,
                cancel,
                cancelled_tripped,
                wall_timed_out,
            ))),
            None => {
                if let Some(err) = stray_job_error.take() {
                    return Err(err);
                }
                Err(Box::new(SandboxError::simple(
                    "RUNTIME_ERROR",
                    "script ended with an unsettled top-level promise",
                )))
            }
        }
    });

    // Drop `Context` explicitly before returning so `cx` is freed before `rt`.
    drop(cx);

    // Final safety check in case serialization or teardown hit OOM / timeout / cancel.
    if result.is_ok()
        && let Some(term) = termination_error(
            limits,
            wall_budget,
            started_at,
            budget,
            exhausted,
            cancel,
            cancelled_tripped,
            wall_timed_out,
            false,
        )
    {
        return Err(Box::new(term));
    }

    result
}

/// Bounded buffer for captured `console.*` messages.
struct ConsoleCapture {
    entries: Vec<SandboxLogEntry>,
    bytes_used: usize,
    max_bytes: usize,
    truncated: bool,
}

impl ConsoleCapture {
    fn new(max_bytes: usize) -> Self {
        Self {
            entries: Vec::new(),
            bytes_used: 0,
            max_bytes,
            truncated: false,
        }
    }

    fn push(&mut self, level: &str, message: String) {
        if self.truncated {
            return;
        }
        let len = message.len();
        if self.bytes_used.saturating_add(len) <= self.max_bytes {
            self.bytes_used += len;
            self.entries.push(SandboxLogEntry {
                level: level.to_owned(),
                message,
            });
            return;
        }

        let remaining = self.max_bytes.saturating_sub(self.bytes_used);
        if remaining > 0 {
            let cut = floor_char_boundary(&message, remaining);
            if cut > 0 {
                self.bytes_used += cut;
                self.entries.push(SandboxLogEntry {
                    level: level.to_owned(),
                    message: message[..cut].to_owned(),
                });
            }
        }
        self.truncated = true;
        self.entries.push(SandboxLogEntry {
            level: "warn".to_owned(),
            message: format!(
                "[console output truncated: exceeded {} byte limit]",
                self.max_bytes
            ),
        });
    }

    fn take(&mut self) -> Vec<SandboxLogEntry> {
        std::mem::take(&mut self.entries)
    }
}

fn floor_char_boundary(s: &str, max_bytes: usize) -> usize {
    if max_bytes >= s.len() {
        return s.len();
    }
    let mut idx = max_bytes;
    while idx > 0 && !s.is_char_boundary(idx) {
        idx -= 1;
    }
    idx
}

fn install_console(cx: &Ctx<'_>, logs: Rc<RefCell<ConsoleCapture>>) -> rquickjs::Result<()> {
    let console_obj = Object::new(cx.clone())?;
    for level in ["log", "info", "warn", "error"] {
        let capture = logs.clone();
        let f = Function::new(cx.clone(), move |args: Rest<Value<'_>>| {
            let mut line = String::new();
            for (i, arg) in args.0.iter().enumerate() {
                if i > 0 {
                    line.push(' ');
                }
                console::format_value(arg, &mut line);
            }
            capture.borrow_mut().push(level, line);
        })?;
        console_obj.set(level, f)?;
    }
    cx.globals().set("console", console_obj)
}

fn install_crypto(cx: &Ctx<'_>) -> rquickjs::Result<()> {
    let crypto_obj = Object::new(cx.clone())?;
    let random_uuid = Function::new(cx.clone(), |cx: Ctx<'_>| -> rquickjs::Result<String> {
        random_uuid_v4().map_err(|msg| Exception::throw_internal(&cx, &msg))
    })?;
    crypto_obj.set("randomUUID", random_uuid)?;
    cx.globals().set("crypto", crypto_obj)
}

fn install_host_call(
    cx: &Ctx<'_>,
    bridge: SandboxBridgeFn,
    cancel: Arc<AtomicBool>,
    cancelled_tripped: Rc<Cell<bool>>,
) -> rquickjs::Result<()> {
    let bridge = Rc::new(bridge);
    let host_call = Function::new(
        cx.clone(),
        move |cx: Ctx<'_>, method: String, params_json: Opt<String>| -> rquickjs::Result<String> {
            if cancel.load(Ordering::Relaxed) {
                cancelled_tripped.set(true);
                return Err(Exception::throw_internal(
                    &cx,
                    "script execution was cancelled",
                ));
            }
            let params: serde_json::Value = match params_json.0.as_deref() {
                None | Some("") => serde_json::Value::Null,
                Some(raw) => match serde_json::from_str(raw) {
                    Ok(v) => v,
                    Err(err) => {
                        let se = SandboxError::simple(
                            "INVALID_PARAMS",
                            format!("invalid JSON params for '{method}': {err}"),
                        );
                        return Err(throw_sandbox_error(&cx, &se));
                    }
                },
            };

            match (bridge)(&method, params) {
                Ok(value) => {
                    if cancel.load(Ordering::Relaxed) {
                        cancelled_tripped.set(true);
                        return Err(Exception::throw_internal(
                            &cx,
                            "script execution was cancelled",
                        ));
                    }
                    let envelope = serde_json::json!({ "ok": true, "value": value });
                    serde_json::to_string(&envelope).map_err(|err| {
                        let se = SandboxError::simple(
                            "RUNTIME_ERROR",
                            format!("failed to serialize host call response: {err}"),
                        );
                        throw_sandbox_error(&cx, &se)
                    })
                }
                Err(err) => Err(throw_sandbox_error(&cx, &err)),
            }
        },
    )?;
    cx.globals().set("__hostCall", host_call)
}

fn throw_sandbox_error<'js>(cx: &Ctx<'js>, err: &SandboxError) -> rquickjs::Error {
    let _ = Exception::throw_message(cx, &err.message);
    let thrown = cx.catch();
    if let Some(obj) = thrown.as_object() {
        let _ = obj.set("code", err.code.as_str());
        if let Some(hint) = &err.hint {
            let _ = obj.set("hint", hint.as_str());
        }
        if let Some(node_id) = &err.node_id {
            let _ = obj.set("nodeId", node_id.as_str());
        }
        if let Some(line) = err.line {
            let _ = obj.set("line", line);
        }
        if let Some(column) = err.column {
            let _ = obj.set("column", column);
        }
    }
    cx.throw(thrown)
}

#[allow(clippy::too_many_arguments)]
fn serialize_return_value<'js>(
    cx: &Ctx<'js>,
    value: &Value<'js>,
    filename: &str,
    limits: SandboxLimits,
    wall_budget: Duration,
    budget: &Budget,
    exhausted: &Arc<AtomicBool>,
    cancel: &Arc<AtomicBool>,
    cancelled_tripped: &Rc<Cell<bool>>,
    wall_timed_out: &Rc<Cell<bool>>,
) -> SandboxResult<Option<serde_json::Value>> {
    if value.is_undefined() {
        return Ok(None);
    }
    if value.is_null() {
        return Ok(Some(serde_json::Value::Null));
    }
    if value.is_function() || value.is_symbol() {
        return Err(Box::new(SandboxError::simple(
            "RUNTIME_ERROR",
            "script return value is not JSON-serializable",
        )));
    }
    match cx.json_stringify(value.clone()).catch(cx) {
        Ok(Some(json_str)) => {
            let text = json_str.to_string().map_err(|err| {
                Box::new(SandboxError::simple(
                    "RUNTIME_ERROR",
                    format!("failed to read serialized return value: {err}"),
                ))
            })?;
            serde_json::from_str(&text).map(Some).map_err(|err| {
                Box::new(SandboxError::simple(
                    "RUNTIME_ERROR",
                    format!("failed to parse serialized return value: {err}"),
                ))
            })
        }
        Ok(None) => Err(Box::new(SandboxError::simple(
            "RUNTIME_ERROR",
            "script return value is not JSON-serializable",
        ))),
        Err(caught) => {
            let mut err = classify_caught_error(
                caught,
                filename,
                limits,
                wall_budget,
                budget,
                exhausted,
                cancel,
                cancelled_tripped,
                wall_timed_out,
            );
            if err.code == "RUNTIME_ERROR" {
                err.message = format!("failed to serialize return value: {}", err.message);
            }
            Err(Box::new(err))
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn check_terminations(
    limits: SandboxLimits,
    wall_budget: Duration,
    started_at: Instant,
    budget: &Budget,
    exhausted: &Arc<AtomicBool>,
    cancel: &Arc<AtomicBool>,
    cancelled_tripped: &Rc<Cell<bool>>,
    wall_timed_out: &Rc<Cell<bool>>,
) -> SandboxResult<()> {
    if let Some(err) = termination_error(
        limits,
        wall_budget,
        started_at,
        budget,
        exhausted,
        cancel,
        cancelled_tripped,
        wall_timed_out,
        false,
    ) {
        Err(Box::new(err))
    } else {
        Ok(())
    }
}

#[allow(clippy::too_many_arguments)]
fn termination_error(
    limits: SandboxLimits,
    wall_budget: Duration,
    started_at: Instant,
    budget: &Budget,
    exhausted: &Arc<AtomicBool>,
    cancel: &Arc<AtomicBool>,
    cancelled_tripped: &Rc<Cell<bool>>,
    wall_timed_out: &Rc<Cell<bool>>,
    in_error_path: bool,
) -> Option<SandboxError> {
    if cancelled_tripped.get() || (in_error_path && cancel.load(Ordering::Relaxed)) {
        return Some(SandboxError::simple(
            "CANCELLED",
            "script execution was cancelled",
        ));
    }
    if budget.take_trip().is_some()
        || wall_timed_out.get()
        || (in_error_path && started_at.elapsed() > wall_budget)
    {
        return Some(SandboxError::simple(
            "TIMEOUT",
            format!(
                "script execution exceeded time budget of {} ms",
                wall_budget.as_millis()
            ),
        ));
    }
    if exhausted.load(Ordering::Relaxed) {
        return Some(oom_error(limits.memory_bytes));
    }
    None
}

fn oom_error(memory_bytes: usize) -> SandboxError {
    SandboxError::simple(
        "OUT_OF_MEMORY",
        format!("script exceeded memory limit of {memory_bytes} bytes"),
    )
}

#[allow(clippy::too_many_arguments)]
fn classify_engine_error<'js>(
    cx: &Ctx<'js>,
    err: rquickjs::Error,
    filename: &str,
    limits: SandboxLimits,
    wall_budget: Duration,
    budget: &Budget,
    exhausted: &Arc<AtomicBool>,
    cancel: &Arc<AtomicBool>,
    cancelled_tripped: &Rc<Cell<bool>>,
    wall_timed_out: &Rc<Cell<bool>>,
) -> SandboxError {
    let caught = CaughtError::from_error(cx, err);
    classify_caught_error(
        caught,
        filename,
        limits,
        wall_budget,
        budget,
        exhausted,
        cancel,
        cancelled_tripped,
        wall_timed_out,
    )
}

#[allow(clippy::too_many_arguments)]
fn classify_caught_error<'js>(
    caught: CaughtError<'js>,
    filename: &str,
    limits: SandboxLimits,
    wall_budget: Duration,
    budget: &Budget,
    exhausted: &Arc<AtomicBool>,
    cancel: &Arc<AtomicBool>,
    cancelled_tripped: &Rc<Cell<bool>>,
    wall_timed_out: &Rc<Cell<bool>>,
) -> SandboxError {
    if cancelled_tripped.get() {
        return SandboxError::simple("CANCELLED", "script execution was cancelled");
    }
    if budget.take_trip().is_some() || wall_timed_out.get() {
        return SandboxError::simple(
            "TIMEOUT",
            format!(
                "script execution exceeded time budget of {} ms",
                wall_budget.as_millis()
            ),
        );
    }
    if exhausted.load(Ordering::Relaxed) {
        return oom_error(limits.memory_bytes);
    }

    let mut extracted = match caught {
        CaughtError::Exception(exc) => {
            extract_from_object(exc.as_object(), exc.message(), exc.stack(), filename)
        }
        CaughtError::Value(val) => {
            if val.is_null() && exhausted.load(Ordering::Relaxed) {
                return oom_error(limits.memory_bytes);
            }
            if let Some(obj) = val.as_object() {
                extract_from_object(obj, None, None, filename)
            } else {
                let mut msg = String::new();
                console::format_value(&val, &mut msg);
                if msg.is_empty() {
                    msg = "uncaught exception".to_owned();
                }
                SandboxError::simple("RUNTIME_ERROR", msg)
            }
        }
        CaughtError::Error(err) => SandboxError::simple("RUNTIME_ERROR", err.to_string()),
    };

    // Secondary classification for interrupt / OOM exceptions when raised
    // directly by QuickJS without tripping our outer flags first.
    if extracted.code == "RUNTIME_ERROR" {
        let lower = extracted.message.to_ascii_lowercase();
        if lower.contains("interrupted") {
            if cancel.load(Ordering::Relaxed) {
                extracted.code = "CANCELLED".to_owned();
            } else {
                extracted.code = "TIMEOUT".to_owned();
            }
        } else if lower.contains("out of memory") {
            extracted.code = "OUT_OF_MEMORY".to_owned();
        }
    }

    extracted
}

fn extract_from_object(
    obj: &Object<'_>,
    fallback_message: Option<String>,
    fallback_stack: Option<String>,
    filename: &str,
) -> SandboxError {
    let name = get_non_empty_string(obj, "name");
    let explicit_code = get_non_empty_string(obj, "code");
    let message = get_non_empty_string(obj, "message")
        .or(fallback_message)
        .unwrap_or_else(|| {
            name.clone()
                .unwrap_or_else(|| "uncaught exception".to_owned())
        });
    let hint = get_non_empty_string(obj, "hint");
    let node_id =
        get_non_empty_string(obj, "nodeId").or_else(|| get_non_empty_string(obj, "node_id"));
    let stack = get_non_empty_string(obj, "stack").or(fallback_stack);

    let mut line = get_u32(obj, "lineNumber").or_else(|| get_u32(obj, "line"));
    let mut column = get_u32(obj, "columnNumber").or_else(|| get_u32(obj, "column"));

    if (line.is_none() || column.is_none())
        && let Some(stack_text) = stack.as_deref()
        && let Some((parsed_line, parsed_col)) = parse_stack_location(stack_text, filename)
    {
        if line.is_none() {
            line = Some(parsed_line);
        }
        if column.is_none() {
            column = parsed_col;
        }
    }

    let code = if let Some(code) = explicit_code {
        code
    } else if name.as_deref() == Some("SyntaxError") {
        "SYNTAX_ERROR".to_owned()
    } else {
        "RUNTIME_ERROR".to_owned()
    };

    SandboxError {
        code,
        message,
        hint,
        node_id,
        line,
        column,
        stack,
    }
}

fn get_non_empty_string(obj: &Object<'_>, key: &str) -> Option<String> {
    obj.get::<_, Option<String>>(key)
        .ok()
        .flatten()
        .filter(|s| !s.is_empty())
}

fn get_u32(obj: &Object<'_>, key: &str) -> Option<u32> {
    obj.get::<_, Value<'_>>(key).ok().and_then(|v| {
        if let Some(i) = v.as_int() {
            u32::try_from(i).ok()
        } else if let Some(f) = v.as_float()
            && f.is_finite()
            && f >= 0.0
            && f <= u32::MAX as f64
        {
            Some(f as u32)
        } else {
            None
        }
    })
}

/// Parses `(line, Option<column>)` from a QuickJS stack trace, preferring a
/// frame referencing `filename`.
fn parse_stack_location(stack: &str, filename: &str) -> Option<(u32, Option<u32>)> {
    let mut fallback: Option<(u32, Option<u32>)> = None;
    for raw_line in stack.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            continue;
        }
        // Extract the location segment inside `(...)` if present, else after `at `.
        let loc = if let Some(open) = trimmed.rfind('(')
            && let Some(close) = trimmed.rfind(')')
            && open < close
        {
            &trimmed[open + 1..close]
        } else if let Some(rest) = trimmed.strip_prefix("at ") {
            rest.trim()
        } else {
            trimmed
        };

        if let Some((path, line, col)) = split_path_line_col(loc) {
            if !filename.is_empty() && path == filename {
                return Some((line, col));
            }
            if fallback.is_none() {
                fallback = Some((line, col));
            }
        }
    }
    fallback
}

/// Splits `path:line:col` or `path:line` from the right.
fn split_path_line_col(loc: &str) -> Option<(&str, u32, Option<u32>)> {
    let (prefix, last) = loc.rsplit_once(':')?;
    let last_num: u32 = last.parse().ok()?;
    if let Some((path, prev)) = prefix.rsplit_once(':')
        && let Ok(line_num) = prev.parse::<u32>()
    {
        return Some((path, line_num, Some(last_num)));
    }
    Some((prefix, last_num, None))
}

/// Generates an RFC 4122 version-4 UUID backed by the OS CSPRNG.
fn random_uuid_v4() -> Result<String, String> {
    let mut bytes = [0u8; 16];
    fill_os_random(&mut bytes)?;
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    Ok(format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        bytes[0],
        bytes[1],
        bytes[2],
        bytes[3],
        bytes[4],
        bytes[5],
        bytes[6],
        bytes[7],
        bytes[8],
        bytes[9],
        bytes[10],
        bytes[11],
        bytes[12],
        bytes[13],
        bytes[14],
        bytes[15],
    ))
}

#[cfg(windows)]
fn fill_os_random(buf: &mut [u8]) -> Result<(), String> {
    const BCRYPT_USE_SYSTEM_PREFERRED_RNG: u32 = 0x0000_0002;
    #[link(name = "bcrypt")]
    unsafe extern "system" {
        fn BCryptGenRandom(
            h_algorithm: *mut core::ffi::c_void,
            pb_buffer: *mut u8,
            cb_buffer: u32,
            dw_flags: u32,
        ) -> i32;
    }
    let len = u32::try_from(buf.len()).map_err(|_| "random buffer too large".to_owned())?;
    // SAFETY: `buf` is a valid writable byte slice of `len` bytes; passing null
    // algorithm handle with `BCRYPT_USE_SYSTEM_PREFERRED_RNG` is documented by Win32.
    let status = unsafe {
        BCryptGenRandom(
            std::ptr::null_mut(),
            buf.as_mut_ptr(),
            len,
            BCRYPT_USE_SYSTEM_PREFERRED_RNG,
        )
    };
    if status >= 0 {
        Ok(())
    } else {
        Err(format!("OS random generator failed (status {status:#x})"))
    }
}

#[cfg(all(not(target_arch = "wasm32"), target_vendor = "apple"))]
fn fill_os_random(buf: &mut [u8]) -> Result<(), String> {
    // SAFETY: `buf` is a valid writable byte slice of `buf.len()` bytes.
    unsafe {
        libc::arc4random_buf(buf.as_mut_ptr().cast(), buf.len());
    }
    Ok(())
}

#[cfg(all(
    not(target_arch = "wasm32"),
    not(windows),
    not(target_vendor = "apple")
))]
fn fill_os_random(buf: &mut [u8]) -> Result<(), String> {
    use std::io::Read;
    let mut file = std::fs::File::open("/dev/urandom")
        .map_err(|e| format!("failed to open /dev/urandom: {e}"))?;
    file.read_exact(buf)
        .map_err(|e| format!("failed to read /dev/urandom: {e}"))
}

#[cfg(target_arch = "wasm32")]
fn fill_os_random(buf: &mut [u8]) -> Result<(), String> {
    getrandom_stdlib::fill(buf).map_err(|e| format!("OS random generator failed: {e}"))
}

#[cfg(test)]
#[allow(clippy::result_large_err)]
mod tests {
    use serde_json::json;

    use super::*;

    fn noop_bridge() -> SandboxBridgeFn {
        Box::new(|method, _params| {
            Err(SandboxError::simple(
                "UNIMPLEMENTED",
                format!("unexpected bridge call: {method}"),
            ))
        })
    }

    #[test]
    fn sync_and_async_return_values_and_console_capture_with_truncation() {
        let cancel = Arc::new(AtomicBool::new(false));
        let out = ScriptSandbox::run_async(
            "",
            r#"
            console.log("hello", 42, { ok: true });
            console.info("info line");
            console.warn("warn line");
            console.error("err line");
            const id = crypto.randomUUID();
            const doubled = await Promise.resolve(21).then((n) => n * 2);
            return { doubled, uuidLen: id.length, hasDashes: id.split("-").length === 5 };
            "#,
            "basic.js",
            SandboxLimits::default(),
            cancel,
            noop_bridge(),
        );

        assert!(out.ok, "unexpected error: {:?}", out.error);
        assert!(out.error.is_none());
        assert_eq!(
            out.value,
            Some(json!({ "doubled": 42, "uuidLen": 36, "hasDashes": true }))
        );
        assert_eq!(out.logs.len(), 4);
        assert_eq!(out.logs[0].level, "log");
        assert_eq!(out.logs[0].message, r#"hello 42 {"ok":true}"#);
        assert_eq!(out.logs[1].level, "info");
        assert_eq!(out.logs[2].level, "warn");
        assert_eq!(out.logs[3].level, "error");
        assert!(out.duration_ms >= 0.0);

        // `undefined` return serializes to `None`.
        let undef = ScriptSandbox::run_async(
            "",
            "const x = 1 + 1;",
            "undef.js",
            SandboxLimits::default(),
            Arc::new(AtomicBool::new(false)),
            noop_bridge(),
        );
        assert!(undef.ok);
        assert_eq!(undef.value, None);

        // Console byte cap truncates cleanly and appends a truncation notice once.
        let capped = ScriptSandbox::run_async(
            "",
            r#"
            for (let i = 0; i < 20; i++) {
                console.log("0123456789");
            }
            return "done";
            "#,
            "cap.js",
            SandboxLimits {
                max_console_bytes: 35,
                ..SandboxLimits::default()
            },
            Arc::new(AtomicBool::new(false)),
            noop_bridge(),
        );
        assert!(capped.ok);
        assert_eq!(capped.value, Some(json!("done")));
        let last = capped.logs.last().expect("truncation notice");
        assert_eq!(last.level, "warn");
        assert!(last.message.contains("truncated"));
        let non_notice_bytes: usize = capped.logs[..capped.logs.len() - 1]
            .iter()
            .map(|e| e.message.len())
            .sum();
        assert!(non_notice_bytes <= 35);

        // Circular return value yields a clear error rather than panicking.
        let circular = ScriptSandbox::run_async(
            "",
            "const o = {}; o.self = o; return o;",
            "circular.js",
            SandboxLimits::default(),
            Arc::new(AtomicBool::new(false)),
            noop_bridge(),
        );
        assert!(!circular.ok);
        let err = circular.error.expect("circular error");
        assert_eq!(err.code, "RUNTIME_ERROR");
        assert!(err.message.contains("serialize"));
    }

    #[test]
    fn bridge_rpc_round_trip_and_structured_error_catch_and_propagate() {
        let bridge: SandboxBridgeFn = Box::new(|method, params| match method {
            "echo" => Ok(json!({ "echoed": params })),
            "refuse" => Err(SandboxError {
                code: "REFUSAL".to_owned(),
                message: "node is locked".to_owned(),
                hint: Some("unlock before editing".to_owned()),
                node_id: Some("node-42".to_owned()),
                line: None,
                column: None,
                stack: None,
            }),
            other => Err(SandboxError::simple("UNKNOWN_METHOD", other)),
        });

        // Prelude hides `__hostCall` behind a closure and exposes a safe API.
        let prelude = r#"
        (() => {
            const rawCall = globalThis.__hostCall;
            delete globalThis.__hostCall;
            globalThis.api = Object.freeze({
                call(method, params) {
                    return JSON.parse(rawCall(method, JSON.stringify(params ?? null))).value;
                },
            });
        })();
        "#;

        let out = ScriptSandbox::run_async(
            prelude,
            r#"
            const hidden = typeof globalThis.__hostCall === "undefined";
            const echoed = api.call("echo", { x: 7 });
            let caught = null;
            try {
                api.call("refuse", {});
            } catch (e) {
                caught = {
                    isError: e instanceof Error,
                    code: e.code,
                    message: e.message,
                    hint: e.hint,
                    nodeId: e.nodeId,
                };
            }
            return { hidden, echoed, caught };
            "#,
            "bridge.js",
            SandboxLimits::default(),
            Arc::new(AtomicBool::new(false)),
            bridge,
        );

        assert!(out.ok, "unexpected error: {:?}", out.error);
        assert_eq!(
            out.value,
            Some(json!({
                "hidden": true,
                "echoed": { "echoed": { "x": 7 } },
                "caught": {
                    "isError": true,
                    "code": "REFUSAL",
                    "message": "node is locked",
                    "hint": "unlock before editing",
                    "nodeId": "node-42",
                }
            }))
        );

        // Uncaught bridge refusal propagates structured fields back to Rust.
        let bridge2: SandboxBridgeFn = Box::new(|_, _| {
            Err(SandboxError {
                code: "REFUSAL".to_owned(),
                message: "cannot mutate locked item".to_owned(),
                hint: Some("detach or unlock first".to_owned()),
                node_id: Some("item-9".to_owned()),
                line: None,
                column: None,
                stack: None,
            })
        });
        let uncaught = ScriptSandbox::run_async(
            "",
            "\n\n__hostCall('fail', '{}');",
            "uncaught.js",
            SandboxLimits::default(),
            Arc::new(AtomicBool::new(false)),
            bridge2,
        );
        assert!(!uncaught.ok);
        let err = uncaught.error.expect("structured error");
        assert_eq!(err.code, "REFUSAL");
        assert_eq!(err.message, "cannot mutate locked item");
        assert_eq!(err.hint.as_deref(), Some("detach or unlock first"));
        assert_eq!(err.node_id.as_deref(), Some("item-9"));
        assert_eq!(err.line, Some(3));
    }

    #[test]
    fn hardening_blocks_eval_function_constructors_prototype_pollution_and_host_apis() {
        let out = ScriptSandbox::run_async(
            "",
            r#"
            const blocked = (fn) => {
                try { fn(); return false; } catch (e) { return true; }
            };
            return {
                noEval: typeof eval === "undefined",
                noFunction: blocked(() => new Function("return 1")),
                noAsyncFunction: blocked(() => (async () => {}).constructor("return 1")),
                noGeneratorFunction: blocked(() => (function* () {}).constructor("return 1")),
                noProtoPollute: blocked(() => { Object.prototype.polluted = 123; }),
                noArrayPollute: blocked(() => { Array.prototype.evil = 1; }),
                noFetch: typeof fetch === "undefined",
                noProcess: typeof process === "undefined",
                noBuffer: typeof Buffer === "undefined",
            };
            "#,
            "harden.js",
            SandboxLimits::default(),
            Arc::new(AtomicBool::new(false)),
            noop_bridge(),
        );

        assert!(out.ok, "unexpected error: {:?}", out.error);
        assert_eq!(
            out.value,
            Some(json!({
                "noEval": true,
                "noFunction": true,
                "noAsyncFunction": true,
                "noGeneratorFunction": true,
                "noProtoPollute": true,
                "noArrayPollute": true,
                "noFetch": true,
                "noProcess": true,
                "noBuffer": true,
            }))
        );
    }

    #[test]
    fn infinite_loop_terminates_with_timeout() {
        let out = ScriptSandbox::run_async(
            "",
            "while (true) {}",
            "loop.js",
            SandboxLimits {
                wall_budget: Duration::from_millis(80),
                ..SandboxLimits::default()
            },
            Arc::new(AtomicBool::new(false)),
            noop_bridge(),
        );

        assert!(!out.ok);
        let err = out.error.expect("timeout error");
        assert_eq!(err.code, "TIMEOUT");
        assert!(
            out.duration_ms < 5000.0,
            "took too long: {} ms",
            out.duration_ms
        );
    }

    #[test]
    fn external_cancel_flag_terminates_running_script() {
        let cancel = Arc::new(AtomicBool::new(false));
        let trigger = cancel.clone();
        let handle = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            trigger.store(true, Ordering::Relaxed);
        });

        let out = ScriptSandbox::run_async(
            "",
            "let n = 0; while (true) { n++; }",
            "cancel.js",
            SandboxLimits {
                wall_budget: Duration::from_secs(10),
                ..SandboxLimits::default()
            },
            cancel,
            noop_bridge(),
        );

        handle.join().expect("trigger thread");
        assert!(!out.ok);
        let err = out.error.expect("cancelled error");
        assert_eq!(err.code, "CANCELLED");
        assert!(
            out.duration_ms < 5000.0,
            "cancel took too long: {} ms",
            out.duration_ms
        );
    }

    #[test]
    fn memory_bomb_terminates_cleanly_with_out_of_memory() {
        let out = ScriptSandbox::run_async(
            "",
            "const a = []; while (true) { a.push(new Array(100000).fill(1)); }",
            "oom.js",
            SandboxLimits {
                memory_bytes: 8 * 1024 * 1024,
                wall_budget: Duration::from_secs(10),
                ..SandboxLimits::default()
            },
            Arc::new(AtomicBool::new(false)),
            noop_bridge(),
        );

        assert!(!out.ok);
        let err = out.error.expect("oom error");
        assert_eq!(err.code, "OUT_OF_MEMORY");
    }

    #[test]
    fn syntax_error_reports_code_and_line() {
        let out = ScriptSandbox::run_async(
            "",
            "const ok = 1;\nconst bad = (;\n",
            "syntax.js",
            SandboxLimits::default(),
            Arc::new(AtomicBool::new(false)),
            noop_bridge(),
        );

        assert!(!out.ok);
        let err = out.error.expect("syntax error");
        assert_eq!(err.code, "SYNTAX_ERROR");
        assert_eq!(err.line, Some(2));
    }

    #[test]
    fn caught_oom_still_reports_out_of_memory() {
        let out = ScriptSandbox::run_async(
            "",
            "try { const a = []; while (true) a.push(new Array(100000).fill(1)); } catch (e) { return 'escaped'; }",
            "caught_oom.js",
            SandboxLimits {
                memory_bytes: 8 * 1024 * 1024,
                wall_budget: Duration::from_secs(10),
                ..SandboxLimits::default()
            },
            Arc::new(AtomicBool::new(false)),
            noop_bridge(),
        );

        assert!(!out.ok);
        let err = out.error.expect("oom error");
        assert_eq!(err.code, "OUT_OF_MEMORY");
    }

    #[test]
    fn infinite_microtask_loop_terminates_with_timeout() {
        let out = ScriptSandbox::run_async(
            "",
            // Holds no chain of promises: one that grew would end at the memory limit.
            "for (;;) await null;",
            "microtask.js",
            SandboxLimits {
                wall_budget: Duration::from_millis(80),
                ..SandboxLimits::default()
            },
            Arc::new(AtomicBool::new(false)),
            noop_bridge(),
        );

        assert!(!out.ok);
        let err = out.error.expect("timeout error");
        assert_eq!(err.code, "TIMEOUT");
    }

    #[test]
    fn unsettled_top_level_promise_fails_cleanly() {
        let out = ScriptSandbox::run_async(
            "",
            "await new Promise(() => {});",
            "unsettled.js",
            SandboxLimits::default(),
            Arc::new(AtomicBool::new(false)),
            noop_bridge(),
        );

        assert!(!out.ok);
        let err = out.error.expect("unsettled error");
        assert_eq!(err.code, "RUNTIME_ERROR");
        assert!(err.message.contains("unsettled"));
    }

    #[test]
    fn pre_cancelled_flag_aborts_immediately() {
        let out = ScriptSandbox::run_async(
            "",
            "return 123;",
            "precancel.js",
            SandboxLimits::default(),
            Arc::new(AtomicBool::new(true)),
            noop_bridge(),
        );

        assert!(!out.ok);
        let err = out.error.expect("cancelled error");
        assert_eq!(err.code, "CANCELLED");
    }
}

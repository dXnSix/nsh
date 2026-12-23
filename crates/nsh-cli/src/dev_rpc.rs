//! Structured JSON-RPC 2.0 embedding protocol for `nsh dev --protocol json-rpc`
//! (and `nsh run --protocol json-rpc`).
//!
//! Emits newline-delimited JSON-RPC 2.0 notifications on `stdout` (`dev/ready`,
//! `dev/state`, `dev/built`, `dev/compileError`, `dev/client`) and accepts
//! newline-delimited JSON-RPC 2.0 requests on `stdin` (`dev/notifyFiles`,
//! `dev/rebuild`, `dev/status`, `dev/shutdown`) so embedding tools such as
//! Studio never scrape terminal stdout or read private `dev-sessions/*.attach`
//! files.

use std::{
    io::{self, Write as _},
    path::{Path, PathBuf},
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

use serde_json::{Value, json};

/// Output/control protocol selected by `--protocol`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, clap::ValueEnum)]
pub(crate) enum DevProtocol {
    /// Default human-readable CLI output on stderr.
    #[default]
    Text,
    /// Machine-readable newline-delimited JSON-RPC 2.0 over stdout/stdin.
    #[value(name = "json-rpc")]
    JsonRpc,
}

static JSON_RPC_ENABLED: AtomicBool = AtomicBool::new(false);
static STDOUT_LOCK: Mutex<()> = Mutex::new(());

/// Enables or disables structured JSON-RPC 2.0 dev-session output.
pub(crate) fn set_protocol(protocol: DevProtocol) {
    JSON_RPC_ENABLED.store(protocol == DevProtocol::JsonRpc, Ordering::SeqCst);
}

/// Returns whether structured JSON-RPC 2.0 dev-session output is active.
pub(crate) fn is_json_rpc() -> bool {
    JSON_RPC_ENABLED.load(Ordering::Relaxed)
}

/// Snapshot returned by `dev/status`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DevStatusSnapshot {
    pub(crate) port: u16,
    pub(crate) ws_url: String,
    pub(crate) http_url: String,
    pub(crate) attach_token: Option<String>,
    pub(crate) builds: u32,
    pub(crate) build_failed: bool,
    pub(crate) clients: usize,
}

/// Side effect requested by an inbound JSON-RPC 2.0 command on stdin.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum RpcAction {
    /// No watcher action required (e.g. `dev/status` or an error response).
    None,
    /// Immediately rebuild the given files with zero watcher debounce.
    NotifyFiles(Vec<PathBuf>),
    /// Trigger an immediate full rebuild.
    Rebuild,
    /// Shut down the dev session cleanly.
    Shutdown,
}

/// Writes one JSON-RPC 2.0 line to `stdout` atomically under `STDOUT_LOCK`.
pub(crate) fn write_frame(frame: &Value) {
    let Ok(line) = serde_json::to_string(frame) else {
        return;
    };
    let _guard = STDOUT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut out = io::stdout().lock();
    let _ = writeln!(out, "{line}");
    let _ = out.flush();
}

/// Builds a JSON-RPC 2.0 notification object.
pub(crate) fn notification(method: &str, params: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "method": method,
        "params": params,
    })
}

/// Emits a JSON-RPC 2.0 notification when `--protocol json-rpc` is active.
pub(crate) fn emit(method: &str, params: Value) {
    if !is_json_rpc() {
        return;
    }
    write_frame(&notification(method, params));
}

/// Emits `dev/ready` once the dev server has bound its listening port.
pub(crate) fn emit_ready(
    port: u16,
    ws_url: &str,
    http_url: &str,
    attach_token: Option<&str>,
    app_dir: &Path,
    entry: &Path,
) {
    emit(
        "dev/ready",
        json!({
            "port": port,
            "wsUrl": ws_url,
            "httpUrl": http_url,
            "attachToken": attach_token,
            "appDir": app_dir.to_string_lossy(),
            "entry": entry.to_string_lossy(),
        }),
    );
}

/// Emits `dev/state` lifecycle transition (`building`, `ready`, `rebuilding`, `error`, `stopped`).
pub(crate) fn emit_state(state: &str, phase: &str, message: &str) {
    emit(
        "dev/state",
        json!({
            "state": state,
            "phase": phase,
            "message": message,
        }),
    );
}

/// Emits `dev/built` when a build or hot update publishes cleanly.
pub(crate) fn emit_built(
    build: u32,
    kind: &str,
    duration_ms: u64,
    code_bytes: usize,
    bytecode_bytes: usize,
    clients: usize,
) {
    emit(
        "dev/built",
        json!({
            "build": build,
            "kind": kind,
            "durationMs": duration_ms,
            "codeBytes": code_bytes,
            "bytecodeBytes": bytecode_bytes,
            "clients": clients,
        }),
    );
}

/// Emits `dev/compileError` when bundling or bytecode compilation fails.
pub(crate) fn emit_compile_error(message: &str) {
    emit(
        "dev/compileError",
        json!({
            "message": message,
        }),
    );
}

/// Emits `dev/client` when a host connects or disconnects.
pub(crate) fn emit_client(event: &str, platform: &str, clients: usize) {
    emit(
        "dev/client",
        json!({
            "event": event,
            "platform": platform,
            "clients": clients,
        }),
    );
}

fn error_response(id: Value, code: i64, message: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": code,
            "message": message,
        },
    })
}

fn ok_response(id: Value, result: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result,
    })
}

/// Parses and dispatches one newline-delimited JSON-RPC 2.0 stdin frame.
/// Returns `(optional response frame, watcher action)`. Notifications (frames
/// without an `"id"` field) suppress success responses per JSON-RPC 2.0, while
/// parse/request errors always emit an error response.
pub(crate) fn handle_rpc_line(
    line: &str,
    status: impl FnOnce() -> DevStatusSnapshot,
) -> (Option<Value>, RpcAction) {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return (None, RpcAction::None);
    }
    let parsed: Value = match serde_json::from_str(trimmed) {
        Ok(v) => v,
        Err(err) => {
            return (
                Some(error_response(
                    Value::Null,
                    -32700,
                    &format!("Parse error: {err}"),
                )),
                RpcAction::None,
            );
        }
    };
    let Some(obj) = parsed.as_object() else {
        return (
            Some(error_response(
                Value::Null,
                -32600,
                "Invalid Request: expected JSON object",
            )),
            RpcAction::None,
        );
    };
    let id = obj.get("id").cloned();
    let reply_id = id.clone().unwrap_or(Value::Null);
    if obj.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return (
            Some(error_response(
                reply_id,
                -32600,
                "Invalid Request: jsonrpc must be \"2.0\"",
            )),
            RpcAction::None,
        );
    }
    let Some(method) = obj.get("method").and_then(Value::as_str) else {
        return (
            Some(error_response(
                reply_id,
                -32600,
                "Invalid Request: missing string method",
            )),
            RpcAction::None,
        );
    };
    let params = obj.get("params");
    match method {
        "dev/notifyFiles" => {
            let files_val = params
                .and_then(|p| p.get("files"))
                .and_then(Value::as_array);
            let Some(arr) = files_val else {
                return (
                    Some(error_response(
                        reply_id,
                        -32602,
                        "Invalid params: expected { files: string[] }",
                    )),
                    RpcAction::None,
                );
            };
            let mut paths = Vec::with_capacity(arr.len());
            for item in arr {
                let Some(s) = item.as_str() else {
                    return (
                        Some(error_response(
                            reply_id,
                            -32602,
                            "Invalid params: every entry in files must be a string",
                        )),
                        RpcAction::None,
                    );
                };
                if !s.is_empty() {
                    paths.push(PathBuf::from(s));
                }
            }
            let count = paths.len();
            let resp = id.map(|id| ok_response(id, json!({ "accepted": true, "count": count })));
            (resp, RpcAction::NotifyFiles(paths))
        }
        "dev/rebuild" => {
            let resp = id.map(|id| ok_response(id, json!({ "ok": true })));
            (resp, RpcAction::Rebuild)
        }
        "dev/status" => {
            let snap = status();
            let resp = id.map(|id| {
                ok_response(
                    id,
                    json!({
                        "port": snap.port,
                        "wsUrl": snap.ws_url,
                        "httpUrl": snap.http_url,
                        "attachToken": snap.attach_token,
                        "builds": snap.builds,
                        "buildFailed": snap.build_failed,
                        "clients": snap.clients,
                    }),
                )
            });
            (resp, RpcAction::None)
        }
        "dev/shutdown" => {
            let resp = id.map(|id| ok_response(id, json!({ "ok": true })));
            (resp, RpcAction::Shutdown)
        }
        _ => (
            Some(error_response(
                reply_id,
                -32601,
                &format!("Method not found: {method}"),
            )),
            RpcAction::None,
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_status() -> DevStatusSnapshot {
        DevStatusSnapshot {
            port: 8791,
            ws_url: "ws://127.0.0.1:8791/nsh".into(),
            http_url: "http://127.0.0.1:8791/".into(),
            attach_token: Some("tok-secret-123".into()),
            builds: 2,
            build_failed: false,
            clients: 1,
        }
    }

    #[test]
    fn json_rpc_handles_valid_commands_and_status() {
        let (resp, action) = handle_rpc_line(
            r#"{"jsonrpc":"2.0","id":1,"method":"dev/notifyFiles","params":{"files":["src/App.tsx","src/Theme.ts"]}}"#,
            sample_status,
        );
        assert_eq!(
            action,
            RpcAction::NotifyFiles(vec![
                PathBuf::from("src/App.tsx"),
                PathBuf::from("src/Theme.ts")
            ])
        );
        let resp = resp.expect("response for id=1");
        assert_eq!(resp["jsonrpc"], "2.0");
        assert_eq!(resp["id"], 1);
        assert_eq!(resp["result"]["accepted"], true);
        assert_eq!(resp["result"]["count"], 2);

        let (resp, action) = handle_rpc_line(
            r#"{"jsonrpc":"2.0","id":"s1","method":"dev/status"}"#,
            sample_status,
        );
        assert_eq!(action, RpcAction::None);
        let resp = resp.expect("status response");
        assert_eq!(resp["id"], "s1");
        assert_eq!(resp["result"]["port"], 8791);
        assert_eq!(resp["result"]["attachToken"], "tok-secret-123");
        assert_eq!(resp["result"]["builds"], 2);

        let (resp, action) = handle_rpc_line(
            r#"{"jsonrpc":"2.0","id":2,"method":"dev/rebuild"}"#,
            sample_status,
        );
        assert_eq!(action, RpcAction::Rebuild);
        assert_eq!(resp.unwrap()["result"]["ok"], true);

        let (resp, action) = handle_rpc_line(
            r#"{"jsonrpc":"2.0","id":3,"method":"dev/shutdown"}"#,
            sample_status,
        );
        assert_eq!(action, RpcAction::Shutdown);
        assert_eq!(resp.unwrap()["result"]["ok"], true);
    }

    #[test]
    fn json_rpc_rejects_malformed_frames_with_standard_error_codes() {
        // Malformed JSON -> -32700 Parse error
        let (resp, action) = handle_rpc_line("{not valid json", sample_status);
        assert_eq!(action, RpcAction::None);
        assert_eq!(resp.unwrap()["error"]["code"], -32700);

        // Wrong jsonrpc version -> -32600 Invalid Request
        let (resp, action) = handle_rpc_line(
            r#"{"jsonrpc":"1.0","id":4,"method":"dev/status"}"#,
            sample_status,
        );
        assert_eq!(action, RpcAction::None);
        let resp = resp.unwrap();
        assert_eq!(resp["id"], 4);
        assert_eq!(resp["error"]["code"], -32600);

        // Unknown method -> -32601 Method not found
        let (resp, action) = handle_rpc_line(
            r#"{"jsonrpc":"2.0","id":5,"method":"dev/doesNotExist"}"#,
            sample_status,
        );
        assert_eq!(action, RpcAction::None);
        let resp = resp.unwrap();
        assert_eq!(resp["id"], 5);
        assert_eq!(resp["error"]["code"], -32601);

        // Bad params -> -32602 Invalid params
        let (resp, action) = handle_rpc_line(
            r#"{"jsonrpc":"2.0","id":6,"method":"dev/notifyFiles","params":{"files":[123]}}"#,
            sample_status,
        );
        assert_eq!(action, RpcAction::None);
        let resp = resp.unwrap();
        assert_eq!(resp["id"], 6);
        assert_eq!(resp["error"]["code"], -32602);
    }
}

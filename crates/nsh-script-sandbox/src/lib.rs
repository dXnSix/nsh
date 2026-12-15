//! Isolated, hardened QuickJS sandbox for one-shot async script execution,
//! plus the VM resource-limit primitives (`HeapAllocator`, `Budget`, `harden`)
//! and console value formatter shared with `nsh-js`.

mod console;
mod sandbox;
mod script_sandbox;
mod time;

pub use self::{
    console::format_value,
    sandbox::{Budget, HeapAllocator, Phase, Running, harden},
    script_sandbox::{
        SandboxBridgeFn, SandboxError, SandboxLimits, SandboxLogEntry, SandboxRunOutput,
        ScriptSandbox,
    },
};

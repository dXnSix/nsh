// A signal Rust makes in a synchronous call and writes later
// (`CallCx::signal`, `JsSignal`) in the web player: JS reads what the call
// returns, tracked, and follows writes made inside another call and with no
// call running (as a core task's). It runs in the wasm built with
// `browser-tests` (`NSH_BROWSER_WASM`).
import test from "node:test";
import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import { createModules } from "./modules.js";
import { Values } from "./values.js";
import { createReactive } from "./reactive.js";
import { createDom } from "./dom.js";
import { createComponents } from "./components.js";

const path = process.env.NSH_BROWSER_WASM;

async function wasm() {
  const module = await WebAssembly.compile(await readFile(path));
  let bridge;
  const imports = {};
  for (const entry of WebAssembly.Module.imports(module)) (imports[entry.module] ??= {})[entry.name] = () => 0;
  imports.nsh_browser = { value: (...args) => bridge.value(...args) };
  const raw = (await WebAssembly.instantiate(module, imports)).exports;
  for (const name of Object.keys(raw)) if (/^nsh_(part|std|feature)_/.test(name)) raw[name]();
  const values = new Values();
  bridge = values.imports(() => raw.memory);
  const wasm = values.bind(raw);
  wasm.nsh_browser_initialize();
  let live = true;
  const invoke = (op, args) => values.boundary(() => values.with([args], ([id]) => values.result(wasm.nsh_browser_call(op, id))), () => raw.nsh_browser_trace());
  const api = createReactive(invoke, () => live, values);
  const dom = createDom(invoke, values, api, () => live, () => {});
  const components = createComponents(invoke, values, api, dom);
  const modules = createModules(invoke, values, () => live, () => {}, components.make);
  const close = () => { modules.dispose(); if (live) { wasm.nsh_browser_dispose(); live = false; values.dispose(); } };
  return { api, Counter: modules.exports.get("test/browser").Counter, write: value => wasm.nsh_browser_test_write_signal(value), close };
}

test("JS follows a signal Rust made in a call and writes", { skip: !path }, async () => {
  const { api, Counter, write, close } = await wasm();
  const seen = [];
  let stop;
  const count = Counter.make(1);
  // Read-only for JS: Rust writes it.
  assert.equal(count.set, undefined);
  assert.equal(count(), 1);
  api.root(dispose => { stop = dispose; api.effect(() => { seen.push(count()); }); });
  // Inside another call, then with none running.
  Counter.setNow(2);
  assert.equal(count(), 2);
  write(3);
  assert.equal(count(), 3);
  // The same value runs no reader.
  write(3);
  assert.deepEqual(seen, [1, 2, 3]);
  stop();
  write(4);
  assert.equal(count(), 4);
  assert.deepEqual(seen, [1, 2, 3]);
  close();
  // The app is gone: a write does nothing.
  write(5);
});

test("a signal Rust keeps outlives JS's own hold of it", { skip: !path || !global.gc }, async () => {
  const { api, Counter, write, close } = await wasm();
  const seen = [];
  let stop;
  // Only the effect's reader reaches the signal from JS, through a weak reference.
  const held = new WeakRef(Counter.make(1));
  for (let i = 0; i < 20; i++) { await new Promise(resolve => setTimeout(resolve, 5)); global.gc(); }
  assert.ok(held.deref(), "Rust keeps the accessor it returned");
  api.root(dispose => { stop = dispose; api.effect(() => { seen.push(held.deref()()); }); });
  write(2);
  assert.deepEqual(seen, [1, 2]);
  stop();
  Counter.forget();
  for (let i = 0; i < 20; i++) { await new Promise(resolve => setTimeout(resolve, 5)); global.gc(); }
  assert.equal(held.deref(), undefined);
  close();
});

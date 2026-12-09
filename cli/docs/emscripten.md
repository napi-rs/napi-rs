# Emscripten (`wasm32-unknown-emscripten`)

`@napi-rs/cli`, `napi`, and `napi-build` support compiling NAPI-RS addons to the
`wasm32-unknown-emscripten` target, producing modular ES6 WebAssembly bindings
that run on Node.js, browsers, and serverless JavaScript runtimes such as
Cloudflare Workers (`workerd`).

## Why `wasm32-unknown-emscripten`?

Compared to `wasm32-wasip1`, the Emscripten target provides:

- **Native stack unwinding (`panic = "unwind"`) via Wasm exceptions** —
  `std::panic::catch_unwind` and `#[napi(catch_unwind)]` unwind Rust panics
  cleanly across the JS/Wasm boundary instead of trapping and poisoning the
  WebAssembly instance (defaults to legacy Wasm EH matching rustc's prebuilt
  `std`; standardized `exnref` is available via `exnref: true`).
- **Standard POSIX libc, filesystem, environment, and socket shims** — enabled
  by default when targeting `node` (including Node.js and Cloudflare Workers
  with `nodejs_compat`): `-sNODERAWFS=1` maps `std::fs` directly onto
  `node:fs`, `-sNODERAWSOCKETS=1` (Emscripten 6.0.12+) maps POSIX sockets and
  `epoll` onto `node:net`, and `-sNODE_HOST_ENV=1` exposes `process.env` as
  `std::env`.
- **Single-threaded host-loop Tokio integration** — optional hosted Tokio
  `LocalEventLoop` support (`--cfg=tokio_unstable --cfg=napi_unstable_emscripten_tokio`)
  attaches Tokio directly to Emscripten's JavaScript host loop (timers,
  immediates, and `epoll` readiness listeners) without requiring worker threads
  or `SharedArrayBuffer`.
- **Zero duplicate binding layers** — existing NAPI-RS crates keep the exact
  same `#[napi]` Rust API for native `.node` addons and WebAssembly builds.

## Prerequisites

1. Install the Rust target:

   ```bash
   rustup target add wasm32-unknown-emscripten
   ```

2. Install and activate the Emscripten SDK (`emsdk`) so `emcc` is on `PATH` (or
   set `EMSDK` to your emsdk root directory). Emscripten 6.0.12 or later is
   recommended (required for the default `-sNODERAWSOCKETS=1` setting;
   `-sNODE_HOST_ENV=1` requires Emscripten 4.0.21+. Set `"nodeRawSockets": false`
   — and `"nodeHostEnv": false` on Emscripten older than 4.0.21 — when building
   with older Emscripten releases).

3. Call `napi_build::setup()` (or `napi_build::setup_with(...)`) from your
   crate's `build.rs`, and include `@emnapi/runtime` in your dependencies.

## Configuration

Add `wasm32-unknown-emscripten` to `napi.targets` in `package.json`:

```json
{
  "napi": {
    "binaryName": "my-addon",
    "targets": [
      "x86_64-unknown-linux-gnu",
      "aarch64-apple-darwin",
      "wasm32-unknown-emscripten"
    ],
    "wasm": {
      "emscripten": {
        "environment": "node",
        "stackSizeBytes": 1048576,
        "exnref": false,
        "nodeRawFs": true,
        "nodeRawSockets": true,
        "nodeHostEnv": true,
        "jspi": false,
        "tokioHostedEventLoop": false
      }
    }
  }
}
```

### Options under `napi.wasm.emscripten`

| Option                 | Default                               | Description                                                                                                                                                                                                                                                                                                                               |
| ---------------------- | ------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `environment`          | `'node'`                              | Passed to `-sENVIRONMENT=...`. Defaults to `'node'` (covering Node.js and Cloudflare Workers with `nodejs_compat`). Set `'web,worker'` (or `'web,worker,node'`) to also emit browser loaders (`-browser.js` and `browser.js`).                                                                                                            |
| `stackSizeBytes`       | `1048576` (1 MiB)                     | Linear-memory stack size (`-sSTACK_SIZE`) in bytes. Must be a positive 16-byte multiple below 4 GiB. Emscripten's default 64 KiB is too small for typical Rust async state machines.                                                                                                                                                      |
| `exnref`               | `false`                               | Opt into standardized `exnref` Wasm exception handling (`-C llvm-args=-wasm-use-legacy-eh=false`, `-fwasm-exceptions`, `-sWASM_LEGACY_EXCEPTIONS=0`, `-sBINARYEN_EXTRA_PASSES=--translate-to-exnref` to translate prebuilt legacy-EH `std`). Defaults to `false` to match rustc's prebuilt `std` without forcing Binaryen on debug links. |
| `nodeRawFs`            | `true` when `environment` is `'node'` | Enables `-sNODERAWFS=1` to map Rust `std::fs` directly onto `node:fs`.                                                                                                                                                                                                                                                                    |
| `nodeRawSockets`       | `true` when `environment` is `'node'` | Enables `-sNODERAWSOCKETS=1` to map POSIX sockets and `epoll` directly onto `node:net` (requires Emscripten 6.0.12+).                                                                                                                                                                                                                     |
| `nodeHostEnv`          | `true` when `environment` is `'node'` | Enables `-sNODE_HOST_ENV=1` to expose host `process.env` through POSIX `environ` (`std::env`; requires Emscripten 4.0.21+).                                                                                                                                                                                                               |
| `jspi`                 | `false`                               | Experimental: enables `-sJSPI=1` (JavaScript Promise Integration). Pair with `-Cpanic=abort` (unwinding across suspended activations is untested); concurrent activations require per-activation C stacks.                                                                                                                                |
| `tokioHostedEventLoop` | `false`                               | Passes `--cfg=tokio_unstable --cfg=napi_unstable_emscripten_tokio` so `napi` attaches Tokio's `LocalEventLoop` (`Builder::build_local_event_loop`, tokio-rs/tokio#8479) to Emscripten's host loop. Single-threaded only (no `atomics`).                                                                                                   |

## Building

```bash
napi build --platform --release --target wasm32-unknown-emscripten
```

The build emits:

- `<binaryName>.wasm32-emscripten.wasm` — compiled WebAssembly module
- `<binaryName>.wasm32-emscripten.mjs` — Emscripten ES6 modular glue factory
- `<binaryName>.emscripten.mjs` / `.d.mts` — Node.js ESM loader (top-level `await`, exporting `__napiModule` and `__napiDispose`)
- `<binaryName>.emscripten-browser.js` and `browser.js` — browser ESM loaders (emitted only when `environment` includes `web`, `webview`, or `worker`, since the default `'node'` build strips browser glue)
- `<binaryName>.emscripten-deferred.js` / `.d.ts` — deferred loader exporting `instantiate(wasmModule)`, `createInstance(wasmModule)`, and `dispose()` for Cloudflare Workers (`workerd`) and other hosts that provide pre-compiled `WebAssembly.Module` imports

## Using in Cloudflare Workers (`workerd`)

Import the pre-compiled `.wasm` module and pass it to the deferred loader's
`instantiate` (singleton) or `createInstance` (isolated per-instance):

```js
import wasmModule from './my-addon.wasm32-emscripten.wasm'
import {
  instantiate,
  createInstance,
  dispose,
} from './my-addon.emscripten-deferred.js'

const apiPromise = instantiate(wasmModule)

export default {
  async fetch(request) {
    const api = await apiPromise
    return Response.json({ value: api.add(20, 22) })
  },
}
```

With the default `node` environment (`NODERAWFS`, `NODERAWSOCKETS`,
`NODE_HOST_ENV`), enable `nodejs_compat` in your `wrangler.toml` /
`wrangler.jsonc`. For Workers without `nodejs_compat` or browser-only builds,
set `"environment": "web,worker"` under `napi.wasm.emscripten` (and omit
`nodeRawFs`, `nodeRawSockets`, and `nodeHostEnv`, or set them to `false`, if
they were explicitly enabled).

## Async execution on Emscripten

1. **`AsyncTask` and `ThreadsafeFunction`**: Supported out of the box via
   `emnapi`'s single-threaded JavaScript host implementations (`library_async_work.js`
   and `library_threadsafe_function.js`).
2. **Hosted Tokio `LocalEventLoop`**: When compiling against a Tokio build
   that implements `Builder::build_local_event_loop` (tokio-rs/tokio#8479) for
   single-threaded `wasm32-unknown-emscripten`, set `"tokioHostedEventLoop": true`
   (or pass `--cfg=tokio_unstable --cfg=napi_unstable_emscripten_tokio` in
   rustflags). `napi` attaches Tokio's `LocalEventLoop` directly to
   Emscripten's timers, immediates, keepalive, and epoll readiness listeners
   and detaches cleanly on `__napiDispose()` / `dispose()`. For multiplexed
   hosts (such as concurrent Workers requests or per-instance Durable Objects
   sharing an isolate), use `napi::bindgen_prelude::EmscriptenEventLoop::new()`,
   `event_loop.enter(|| ...)`, and `event_loop.spawn_local(...)` to isolate
   each context's loop and keep it alive until its work settles. Does not
   support `target_feature = "atomics"`.
3. **Custom `napi-async-runtime`**: Enable `napi.wasm.asyncRuntime: true` and
   register a `CurrentThread` `AsyncRuntime` backend as on `wasm32-wasip1`.

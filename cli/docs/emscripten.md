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
  `node:fs`, `-sNODERAWSOCKETS=1` (Emscripten 6.0.8+) maps POSIX sockets and
  `epoll` onto `node:net`, and `-sNODE_HOST_ENV=1` exposes `process.env` as
  `std::env`.
- **Single-threaded host-loop Tokio integration (experimental)** — optional
  hosted Tokio `LocalEventLoop` support. It needs Tokio from git
  (tokio-rs/tokio#8479, merged but not released yet), which CI patches in to
  run the `examples/napi` suite on it. See
  [Async execution](#async-execution-on-emscripten).
- **Zero duplicate binding layers** — existing NAPI-RS crates keep the exact
  same `#[napi]` Rust API for native `.node` addons and WebAssembly builds.

## Prerequisites

1. Install the Rust target:

   ```bash
   rustup target add wasm32-unknown-emscripten
   ```

2. Install and activate the Emscripten SDK (`emsdk`) so `emcc` is on `PATH` (or
   set `EMSDK` to your emsdk root directory). CI tests Emscripten 7.0.4. The
   default `-sNODERAWSOCKETS=1` needs Emscripten 6.0.2+ (6.0.8+ for `epoll`);
   on older releases set `"nodeRawSockets": false`. Releases before 4.0.21
   have no `NODE_HOST_ENV` setting, and `napi-build` passes one whenever
   `nodeHostEnv` or `nodeRawFs` is on, so there also set
   `"nodeHostEnv": false` and `"nodeRawFs": false`.

3. Call `napi_build::setup()` (or `napi_build::setup_with(...)`) from your
   crate's `build.rs`. Install `emnapi` (its C archive and JS libraries are
   linked into the `.wasm`) and add `@emnapi/runtime` of the same version to
   your dependencies; `napi build` stops when the two versions differ.
   This target needs emnapi `>= 2.0.0-beta.2`; the CLI and `napi-build` stop
   with an error on emnapi 1.x.

`napi new` does not offer `wasm32-unknown-emscripten` (also not with
`--enable-all-targets`), because the project template has no CI job for it.
Add it to `napi.targets` by hand.

## Limitations

- A plain `#[napi] async fn` (built-in Tokio, `tokio_rt`) rejects with an
  error. Use `napi.wasm.asyncRuntime` with a `CurrentThread` backend, or the
  experimental hosted Tokio loop below. `AsyncTask` works.
- No threads: `std::thread::spawn` fails at run time, and an `AsyncTask` runs
  on the JavaScript thread.
- `ThreadsafeFunction` works only when called from the JavaScript thread.
- Tokio `net`, `process`, `signal` and `rt-multi-thread` do not compile for
  this target (so `tokio_full` and `tokio_net` cannot be used with released
  Tokio).
- The linear memory is not shared, so a `Buffer` made from Rust data is a copy.
- The loaders are ESM only (top-level `await`). The root `index.js` /
  `index.cjs` does not fall back to the Emscripten package; import
  `<package>-wasm32-emscripten` directly. So the root package does not list it
  in `optionalDependencies`, and it has no `cpu` field.
- The loaders do not polyfill `Buffer`. Where there is no global `Buffer`
  (workerd without `nodejs_compat`, browsers), set one before the addon loads.
- The link writes the `.mjs` and `.wasm` where `napi build` reads them, not
  where Cargo looks for the addon's output, so every build links the addon
  again, even with no change.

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
| `environment`          | `'node'`                              | Passed to `-sENVIRONMENT=...`. Defaults to `'node'` (covering Node.js and Cloudflare Workers with `nodejs_compat`). Set `'web,worker'` (or `'web,worker,node'`) to also emit the browser loader (`-browser.js`).                                                                                                                          |
| `stackSizeBytes`       | `1048576` (1 MiB)                     | Linear-memory stack size (`-sSTACK_SIZE`) in bytes. Must be a positive 16-byte multiple below 4 GiB. Emscripten's default 64 KiB is too small for typical Rust async state machines.                                                                                                                                                      |
| `exnref`               | `false`                               | Opt into standardized `exnref` Wasm exception handling (`-C llvm-args=-wasm-use-legacy-eh=false`, `-fwasm-exceptions`, `-sWASM_LEGACY_EXCEPTIONS=0`, `-sBINARYEN_EXTRA_PASSES=--translate-to-exnref` to translate prebuilt legacy-EH `std`). Defaults to `false` to match rustc's prebuilt `std` without forcing Binaryen on debug links. |
| `nodeRawFs`            | `true` when `environment` is `'node'` | Enables `-sNODERAWFS=1` to map Rust `std::fs` directly onto `node:fs`.                                                                                                                                                                                                                                                                    |
| `nodeRawSockets`       | `true` when `environment` is `'node'` | Enables `-sNODERAWSOCKETS=1` to map POSIX sockets and `epoll` directly onto `node:net` (requires Emscripten 6.0.8+).                                                                                                                                                                                                                      |
| `nodeHostEnv`          | `true` when `environment` is `'node'` | Enables `-sNODE_HOST_ENV=1` to expose host `process.env` through POSIX `environ` (`std::env`; requires Emscripten 4.0.21+).                                                                                                                                                                                                               |
| `jspi`                 | `false`                               | Experimental: enables `-sJSPI=1` (JavaScript Promise Integration). Pair with `-Cpanic=abort` (unwinding across suspended activations is untested); concurrent activations require per-activation C stacks.                                                                                                                                |
| `tokioHostedEventLoop` | `false`                               | Experimental. Passes `--cfg=tokio_unstable --cfg=napi_unstable_emscripten_tokio` so `napi` attaches Tokio's `LocalEventLoop` to Emscripten's host loop. Needs Tokio from git (tokio-rs/tokio#8479) and Emscripten 6.0.12+. Single-threaded only (no `atomics`).                                                                           |

`NAPI_EMSCRIPTEN_ENVIRONMENT`, `NAPI_EMSCRIPTEN_EXNREF` and
`NAPI_EMSCRIPTEN_JSPI` override `environment`, `exnref` and `jspi` for both the
CLI and `napi-build`. `napi build` rejects a `NAPI_EMSCRIPTEN_ENVIRONMENT` that
adds or drops browser support (`web`, `webview` or `worker`) compared to
`environment`, because `create-npm-dirs`, `artifacts` and `pre-publish` read only
the config; change `environment` in the config for that. When `exnref` or
`tokioHostedEventLoop` needs extra rustflags and no `RUSTFLAGS` is set, the CLI
sets `CARGO_TARGET_WASM32_UNKNOWN_EMSCRIPTEN_RUSTFLAGS`, which makes Cargo
ignore `[build] rustflags` for this target.

The build runs on one thread and grows its memory on demand, like the
threadless WASI loaders. So `-sINITIAL_MEMORY` comes from
`napi.wasm.threadlessInitialMemory` (or `napi.wasm.initialMemory` when it is
not set), and `-sMAXIMUM_MEMORY` from `napi.wasm.maximumMemory`, all in 64 KiB
pages. `NAPI_EMSCRIPTEN_INITIAL_MEMORY` and `NAPI_EMSCRIPTEN_MAXIMUM_MEMORY`
(in bytes) override them.

## Building

```bash
napi build --platform --release --target wasm32-unknown-emscripten
```

The build emits:

- `<binaryName>.wasm32-emscripten.wasm` — compiled WebAssembly module
- `<binaryName>.wasm32-emscripten.debug.wasm` — the same module with its DWARF and names, only when the profile has debug info (the `.wasm` above ships without them, as on WASI)
- `<binaryName>.wasm32-emscripten.mjs` — Emscripten ES6 modular glue factory
- `<binaryName>.emscripten.mjs` / `.d.mts` — Node.js ESM loader (top-level `await`, exporting `__napiModule` and `__napiDispose`)
- `<binaryName>.emscripten-browser.js` — browser ESM loader (emitted only when `environment` includes `web`, `webview`, or `worker`, since the default `'node'` build strips browser glue)
- `<binaryName>.emscripten-deferred.js` / `.d.ts` — deferred loader exporting `instantiate(wasmModule)`, `createInstance(wasmModule)`, and `dispose()` for Cloudflare Workers (`workerd`) and other hosts that provide pre-compiled `WebAssembly.Module` imports

In Node.js the loaders run the addon's env cleanup hooks at the end of a normal
exit, after the `exit` listeners, so those listeners can still call the addon.
The exception is an `exit` listener that a `beforeExit` listener adds: it can
run after the cleanup.

When CI builds in one job and publishes in another, upload the glue and the
loaders together with the `.wasm`: `napi artifacts` reads them from the
`.wasm`'s directory, also with `--build-output-dir`, and stops when one is
missing.

Dependencies that use `wasm-bindgen` or `js-sys` on every `wasm32` target do
not work here. `wasm-bindgen` also targets Emscripten, so the module imports
`__wbindgen_*` functions that no loader provides: emcc fails on the undefined
symbols, or with `-sERROR_ON_UNDEFINED_SYMBOLS=0` the instantiation fails.
Such a crate has to gate them on `not(target_os = "emscripten")`.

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

Both take Emscripten `Module` options as a second argument. A custom
`instantiateWasm(imports, receiveInstance)` there reports an asynchronous
failure by returning a promise that rejects; the loader then rejects too.

With the default `node` environment (`NODERAWFS`, `NODERAWSOCKETS`,
`NODE_HOST_ENV`), enable `nodejs_compat` in your `wrangler.toml` /
`wrangler.jsonc`. For Workers without `nodejs_compat` or browser-only builds,
set `"environment": "web,worker"` under `napi.wasm.emscripten` (and omit
`nodeRawFs`, `nodeRawSockets`, and `nodeHostEnv`, or set them to `false`, if
they were explicitly enabled).

The glue imports `node:*` modules only when it runs on Node.js. A bundler that
does not know them (for example esbuild with `platform: 'browser'`) must mark
`node:*` as external.

## Async execution on Emscripten

1. **`AsyncTask` and `ThreadsafeFunction`**: Supported via `emnapi`'s
   single-threaded JavaScript host implementations (`library_async_work.js`
   and `library_threadsafe_function.js`). Both run on the JavaScript thread.
2. **Custom `napi-async-runtime`**: Enable `napi.wasm.asyncRuntime: true` and
   register a `CurrentThread` `AsyncRuntime` backend as on `wasm32-wasip1`.
   This is the supported way to run `#[napi] async fn` on this target. The
   addon must export the seven host exports of the `napi-async-runtime`
   crate; `napi build` and the loaders check them as on WASI (see
   [Shared async runtime hosts](./wasi.md#shared-async-runtime-hosts)).
3. **Hosted Tokio `LocalEventLoop` (experimental)**: needs Tokio from git
   with `Builder::build_local_event_loop` (tokio-rs/tokio#8479, merged but not
   released yet) and Emscripten 6.0.12+. CI patches that Tokio in and runs the
   `examples/napi` suite on the hosted loop. Set
   `"tokioHostedEventLoop": true` (or pass
   `--cfg=tokio_unstable --cfg=napi_unstable_emscripten_tokio` in rustflags).
   `napi` then attaches Tokio's `LocalEventLoop` to Emscripten's timers,
   immediates and epoll readiness listeners, and detaches on
   `__napiDispose()` / `dispose()`. To keep one loop per context (for example
   concurrent Workers requests), use the hidden
   `napi::bindgen_prelude::EmscriptenEventLoop` API (`new()`, `enter(...)`,
   `spawn_local(...)`). Does not support `target_feature = "atomics"`.
   Differences from native:
   - Spawned tasks never run before `spawn` returns; the loop only runs from
     host callbacks.
   - `napi::block_on` only accepts a future that is ready on the first poll,
     and panics otherwise.
   - `napi::spawn_blocking` runs the closure as a task on the loop, and blocks
     the loop while it runs.
   - `tokio::task::spawn_blocking` panics, because Tokio's blocking pool needs
     a thread. Call `napi::spawn_blocking` instead, or spawn the closure as a
     task (`tokio::spawn(async move { f() })`).
   - A sleeping background `napi::spawn` task keeps Node.js alive.
   - `create_custom_tokio_runtime` has no effect; use
     `EmscriptenEventLoop::from_builder`.

// End-to-end Emscripten (wasm32-unknown-emscripten) smoke test run in CI.
//
// Builds a self-contained NAPI-RS addon in a temporary directory against the
// workspace crates and built CLI, then verifies:
//   1. Default `node` environment (`--release --strip`):
//      - Legacy Wasm EH panic unwinding (`catch_unwind` and `#[napi(catch_unwind)]`
//        without poisoning the module)
//      - `NODERAWFS` (`std::fs` against the host filesystem)
//      - `NODERAWSOCKETS` (`std::net::TcpListener` bound through `node:net`)
//      - `NODE_HOST_ENV` (`std::env::var` reading host `process.env`)
//      - `AsyncTask` and `ThreadsafeFunction` via emnapi JS libraries
//      - Addon export named `dispose()` alongside eager `__napiDispose()`
//      - Eager Node loader, deferred loader (`instantiate`/`createInstance`),
//        invalid Wasm rejection, and generated `.d.mts` / `-deferred.d.ts`
//      - Execution inside a real `workerd` (`Miniflare`) isolate with
//        `nodejs_compat`
//   2. Non-node (`environment: "web,worker"`, opt-in `exnref: true`) build:
//      - `NODERAWFS`/`NODERAWSOCKETS`/`NODE_HOST_ENV` default off cleanly
//      - Emits `-browser.js` and `browser.js`
//      - Execution inside `workerd` (`Miniflare`) without `nodejs_compat`

import assert from 'node:assert/strict'
import { execFileSync } from 'node:child_process'
import { existsSync } from 'node:fs'
import {
  mkdir,
  mkdtemp,
  readFile,
  rm,
  symlink,
  writeFile,
} from 'node:fs/promises'
import { createRequire } from 'node:module'
import { createConnection } from 'node:net'
import os from 'node:os'
import { dirname, join, resolve } from 'node:path'
import { fileURLToPath, pathToFileURL } from 'node:url'

const repoRoot = resolve(dirname(fileURLToPath(import.meta.url)), '..')
const cliBin = join(repoRoot, 'cli', 'dist', 'cli.js')
const cargoTargetDir = join(repoRoot, 'target', 'emscripten-ci')

// Resolve `esbuild` and `miniflare` from the workspace examples that already
// depend on them so this script needs no extra root dependencies.
const exampleRequire = createRequire(
  join(repoRoot, 'examples', 'custom-async-runtime', 'package.json'),
)
const { build: esbuild } = exampleRequire('esbuild')
const { Miniflare } = exampleRequire('miniflare')

const CRATE_LIB_RS = `use std::net::TcpListener;
use std::sync::Mutex;

use napi::bindgen_prelude::*;
use napi::threadsafe_function::{ThreadsafeFunction, ThreadsafeFunctionCallMode};
use napi_derive::napi;

static LISTENER: Mutex<Option<TcpListener>> = Mutex::new(None);

#[napi]
pub fn add(a: i32, b: i32) -> i32 {
  a + b
}

// Verify an addon export named \`dispose\` does not collide with eager loaders.
#[napi]
pub fn dispose() -> String {
  "addon-dispose".to_string()
}

#[napi]
pub fn catch_panic() -> String {
  let result = std::panic::catch_unwind(|| {
    panic!("emscripten unwind");
  });
  match result {
    Ok(()) => "no-panic".to_string(),
    Err(_) => "caught-panic".to_string(),
  }
}

#[napi(catch_unwind)]
pub fn napi_catch_unwind_panic() -> String {
  panic!("napi-catch-unwind-boom");
}

#[napi]
pub fn read_host_env(key: String) -> Option<String> {
  std::env::var(key).ok()
}

#[napi]
pub fn write_and_read_file(path: String, content: String) -> Result<String> {
  std::fs::write(&path, &content)
    .map_err(|err| Error::from_reason(format!("write failed: {err}")))?;
  std::fs::read_to_string(&path)
    .map_err(|err| Error::from_reason(format!("read failed: {err}")))
}

#[napi]
pub fn bind_tcp_loopback() -> Result<u16> {
  let listener = TcpListener::bind("127.0.0.1:0")
    .map_err(|err| Error::from_reason(format!("bind failed: {err}")))?;
  listener
    .set_nonblocking(true)
    .map_err(|err| Error::from_reason(format!("set_nonblocking failed: {err}")))?;
  let port = listener
    .local_addr()
    .map_err(|err| Error::from_reason(format!("local_addr failed: {err}")))?
    .port();
  *LISTENER.lock().unwrap() = Some(listener);
  Ok(port)
}

#[napi]
pub fn close_tcp_loopback() {
  *LISTENER.lock().unwrap() = None;
}

pub struct DoubleTask {
  input: i32,
}

#[napi]
impl Task for DoubleTask {
  type Output = i32;
  type JsValue = i32;

  fn compute(&mut self) -> Result<Self::Output> {
    Ok(self.input * 2)
  }

  fn resolve(&mut self, _env: Env, output: Self::Output) -> Result<Self::JsValue> {
    Ok(output)
  }
}

#[napi]
pub fn async_double(input: i32) -> AsyncTask<DoubleTask> {
  AsyncTask::new(DoubleTask { input })
}

#[napi]
pub fn call_tsfn(
  #[napi(ts_arg_type = "(err: Error | null, value: number) => void")]
  callback: ThreadsafeFunction<i32>,
  value: i32,
) -> Result<()> {
  let status = callback.call(Ok(value), ThreadsafeFunctionCallMode::NonBlocking);
  if status != Status::Ok {
    return Err(Error::from_reason(format!("tsfn call failed: {status:?}")));
  }
  Ok(())
}
`

function crateCargoToml(crateName) {
  return `[package]
name = "${crateName}"
version = "0.1.0"
edition = "2021"

[lib]
crate-type = ["cdylib"]

[dependencies]
napi = { path = ${JSON.stringify(join(repoRoot, 'crates', 'napi'))}, default-features = false, features = ["napi9", "async"] }
napi-derive = { path = ${JSON.stringify(join(repoRoot, 'crates', 'macro'))}, features = ["type-def"] }

[build-dependencies]
napi-build = { path = ${JSON.stringify(join(repoRoot, 'crates', 'build'))} }
`
}

async function setupCrate(dir, crateName, packageJson) {
  await mkdir(join(dir, 'src'), { recursive: true })
  await writeFile(join(dir, 'Cargo.toml'), crateCargoToml(crateName))
  await writeFile(
    join(dir, 'build.rs'),
    'fn main() {\n  napi_build::setup();\n}\n',
  )
  await writeFile(join(dir, 'src', 'lib.rs'), CRATE_LIB_RS)
  await writeFile(
    join(dir, 'package.json'),
    JSON.stringify(packageJson, null, 2),
  )
  await symlink(join(repoRoot, 'node_modules'), join(dir, 'node_modules'))
}

function buildEmscriptenCrate(dir, extraArgs = []) {
  execFileSync(
    process.execPath,
    [
      cliBin,
      'build',
      '--platform',
      '--release',
      '--strip',
      '--target',
      'wasm32-unknown-emscripten',
      '--target-dir',
      cargoTargetDir,
      ...extraArgs,
    ],
    {
      cwd: dir,
      stdio: 'inherit',
      env: {
        ...process.env,
        NAPI_EMSCRIPTEN_CI_ENV: 'hello-from-host-env',
      },
    },
  )
}

async function verifyInWorkerd({
  dir,
  binaryName,
  compatibilityFlags,
  expectAsyncTask,
}) {
  const workerEntry = join(dir, 'worker-entry.mjs')
  const workerBundle = join(dir, 'worker-bundle.mjs')
  await writeFile(
    workerEntry,
    `import wasmModule from './${binaryName}.wasm32-emscripten.wasm'
import { instantiate, dispose } from './${binaryName}.emscripten-deferred.js'

export default {
  async fetch() {
    const api = await instantiate(wasmModule)
    const result = {
      add: api.add(20, 22),
      dispose: api.dispose(),
      panic: api.catchPanic(),
      asyncDouble: ${expectAsyncTask ? 'await api.asyncDouble(21)' : 'null'},
    }
    await dispose()
    return Response.json(result)
  },
}
`,
  )

  await esbuild({
    entryPoints: [workerEntry],
    bundle: true,
    format: 'esm',
    platform: 'neutral',
    mainFields: ['module', 'main'],
    external: ['*.wasm', 'node:*'],
    outfile: workerBundle,
  })

  const bundleCode = await readFile(workerBundle, 'utf8')
  const wasmBytes = await readFile(
    join(dir, `${binaryName}.wasm32-emscripten.wasm`),
  )

  const mf = new Miniflare({
    compatibilityDate: '2026-06-30',
    compatibilityFlags,
    modules: [
      {
        type: 'ESModule',
        path: 'worker.mjs',
        contents: bundleCode,
      },
      {
        type: 'CompiledWasm',
        path: `${binaryName}.wasm32-emscripten.wasm`,
        contents: wasmBytes,
      },
    ],
  })

  try {
    const res = await mf.dispatchFetch('http://localhost/')
    assert.equal(res.status, 200, await res.clone().text())
    const body = await res.json()
    assert.equal(body.add, 42)
    assert.equal(body.dispose, 'addon-dispose')
    assert.equal(body.panic, 'caught-panic')
    if (expectAsyncTask) {
      assert.equal(body.asyncDouble, 42)
    }
  } finally {
    await mf.dispose()
  }
}

async function runNodeDefaultTest(baseDir) {
  const dir = join(baseDir, 'node-default')
  await setupCrate(dir, 'emscripten_ci_node', {
    name: 'emscripten-ci-node',
    version: '0.1.0',
    type: 'module',
    napi: {
      binaryName: 'smoke',
      targets: ['wasm32-unknown-emscripten'],
    },
  })

  console.log('Building default node Emscripten crate (--release --strip)...')
  buildEmscriptenCrate(dir)

  process.env.NAPI_EMSCRIPTEN_CI_ENV = 'hello-from-host-env'

  // 1. Eager Node ESM loader
  const eager = await import(
    pathToFileURL(join(dir, 'smoke.emscripten.mjs')).href
  )
  assert.equal(eager.add(20, 22), 42)
  assert.equal(eager.dispose(), 'addon-dispose')
  assert.equal(eager.catchPanic(), 'caught-panic')
  assert.throws(
    () => eager.napiCatchUnwindPanic(),
    /napi-catch-unwind-boom/,
    '#[napi(catch_unwind)] must convert Rust panic into JS Error without poisoning instance',
  )
  assert.equal(
    eager.add(1, 2),
    3,
    'module must stay healthy after caught panic',
  )
  assert.equal(
    eager.readHostEnv('NAPI_EMSCRIPTEN_CI_ENV'),
    'hello-from-host-env',
  )
  assert.equal(eager.__napiBindingTarget, 'wasm32-emscripten')
  assert.equal(typeof eager.__napiModule, 'object')
  assert.equal(typeof eager.__napiDispose, 'function')

  // NODERAWFS round-trip on host filesystem
  const rawFsFile = join(dir, 'noderawfs-check.txt')
  assert.equal(
    eager.writeAndReadFile(rawFsFile, 'hello-noderawfs'),
    'hello-noderawfs',
  )
  assert.equal(await readFile(rawFsFile, 'utf8'), 'hello-noderawfs')

  // NODERAWSOCKETS: bind a real loopback socket via node:net and connect to it
  const port = eager.bindTcpLoopback()
  assert.ok(port > 0, `expected ephemeral TCP port > 0, got ${port}`)
  await new Promise((resolveConnect, rejectConnect) => {
    const client = createConnection({ host: '127.0.0.1', port }, () => {
      client.end()
      resolveConnect()
    })
    client.on('error', rejectConnect)
  })
  eager.closeTcpLoopback()

  // AsyncTask via emnapi library_async_work.js
  assert.equal(await eager.asyncDouble(21), 42)

  // ThreadsafeFunction via emnapi library_threadsafe_function.js
  const tsfnValue = await new Promise((resolveTsfn, rejectTsfn) => {
    eager.callTsfn((err, val) => {
      if (err) {
        rejectTsfn(err)
      } else {
        resolveTsfn(val)
      }
    }, 99)
  })
  assert.equal(tsfnValue, 99)

  await eager.__napiDispose()

  // 2. Deferred loader in Node (instantiate + createInstance + error rejection)
  const deferred = await import(
    pathToFileURL(join(dir, 'smoke.emscripten-deferred.js')).href
  )
  const wasmBytes = await readFile(join(dir, 'smoke.wasm32-emscripten.wasm'))
  const wasmModule = new WebAssembly.Module(wasmBytes)

  const singletonApi = await deferred.instantiate(wasmModule)
  assert.equal(singletonApi.add(10, 5), 15)
  assert.equal(singletonApi.dispose(), 'addon-dispose')
  assert.equal(singletonApi.catchPanic(), 'caught-panic')
  assert.equal(await singletonApi.asyncDouble(7), 14)
  await deferred.dispose()

  const isolated = await deferred.createInstance(wasmModule)
  assert.equal(isolated.exports.add(3, 4), 7)
  await isolated.dispose()

  await assert.rejects(
    () => deferred.createInstance(new Uint8Array([0, 1, 2, 3])),
    WebAssembly.CompileError,
  )

  // 3. Generated declarations and environment-gated browser loaders
  assert.equal(
    existsSync(join(dir, 'smoke.emscripten-browser.js')),
    false,
    'node-only build must not emit smoke.emscripten-browser.js',
  )
  assert.equal(
    existsSync(join(dir, 'browser.js')),
    false,
    'node-only build must not emit browser.js',
  )
  const dts = await readFile(join(dir, 'smoke.emscripten.d.mts'), 'utf8')
  assert.match(dts, /export declare const __napiModule:/)
  assert.match(dts, /export declare function __napiDispose\(\): Promise<void>/)
  const deferredDts = await readFile(
    join(dir, 'smoke.emscripten-deferred.d.ts'),
    'utf8',
  )
  assert.match(
    deferredDts,
    /Omit<typeof import\('\.\/smoke\.emscripten\.mjs'\), '__napiModule' \| '__napiDispose' \| '__napiBindingTarget'>/,
  )

  // 4. workerd (Miniflare) with nodejs_compat
  console.log(
    'Verifying node-default Emscripten build in workerd (nodejs_compat)...',
  )
  await verifyInWorkerd({
    dir,
    binaryName: 'smoke',
    compatibilityFlags: ['nodejs_compat'],
    expectAsyncTask: true,
  })
}

async function runWebWorkerTest(baseDir) {
  const dir = join(baseDir, 'web-worker')
  await setupCrate(dir, 'emscripten_ci_web', {
    name: 'emscripten-ci-web',
    version: '0.1.0',
    type: 'module',
    napi: {
      binaryName: 'web_smoke',
      targets: ['wasm32-unknown-emscripten'],
      wasm: {
        emscripten: {
          environment: 'web,worker',
          exnref: true,
        },
      },
    },
  })

  console.log('Building web,worker Emscripten crate (--release --strip)...')
  buildEmscriptenCrate(dir)

  assert.equal(
    existsSync(join(dir, 'web_smoke.emscripten-browser.js')),
    true,
    'web,worker build must emit web_smoke.emscripten-browser.js',
  )
  assert.equal(
    existsSync(join(dir, 'browser.js')),
    true,
    'web,worker build must emit browser.js',
  )

  // Verify the pure web,worker build runs in workerd WITHOUT nodejs_compat
  // (confirming NODERAWFS/NODERAWSOCKETS/NODE_HOST_ENV defaulted off and the
  // setTimeout emSetImmediate fallback works).
  console.log(
    'Verifying web,worker Emscripten build in workerd (no nodejs_compat)...',
  )
  await verifyInWorkerd({
    dir,
    binaryName: 'web_smoke',
    compatibilityFlags: [],
    expectAsyncTask: true,
  })
}

const tempRoot = await mkdtemp(join(os.tmpdir(), 'napi-rs-emscripten-ci-'))
try {
  await runNodeDefaultTest(tempRoot)
  await runWebWorkerTest(tempRoot)
  console.log('All Emscripten CI checks passed!')
} finally {
  await rm(tempRoot, { recursive: true, force: true })
}

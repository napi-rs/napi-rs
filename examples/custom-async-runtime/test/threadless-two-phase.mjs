import assert from 'node:assert/strict'
import { access, readFile } from 'node:fs/promises'
import { createRequire } from 'node:module'
import { dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'

const require = createRequire(import.meta.url)

export async function testThreadlessTwoPhase() {
  // The two-phase split of threaded-dispose.mjs on the threadless artifact,
  // where it is inert by construction: this build has no thread to join, the
  // example backend does not implement the two-phase hooks there, and napi's
  // default `begin_shutdown` performs the whole teardown and reports nothing
  // pending.
  //
  // So the exports must exist, `…_begin` must answer 0, the poll must answer 0
  // and `…_finish` must return — which together are what make the loader's
  // handshake collapse back to one synchronous call, with no turn spent on a
  // disposal that had nothing to wait for. Driven against the exports directly,
  // because that is the only place the answers are observable.
  const { WASI } = require('node:wasi')
  const { createContext } = require('@emnapi/runtime')
  const {
    emnapiAsyncWorkPlugin,
    emnapiTSFNPlugin,
    instantiateNapiModuleSync,
  } = require('@napi-rs/wasm-runtime')
  const packageDirectory = dirname(dirname(fileURLToPath(import.meta.url)))
  const wasmPath = join(
    packageDirectory,
    'custom_async_runtime.wasm32-wasip1.wasm',
  )
  await access(wasmPath)

  const splitContext = createContext({ autoDestroy: false })
  splitContext.suppressDestroy()
  let splitInstance
  const { napiModule: splitModule } = instantiateNapiModuleSync(
    await readFile(wasmPath),
    {
      context: splitContext,
      asyncWorkPoolSize: 0,
      plugins: [emnapiAsyncWorkPlugin, emnapiTSFNPlugin],
      wasi: new WASI({ version: 'preview1', env: process.env }),
      overwriteImports(importObject) {
        importObject.env = {
          ...importObject.env,
          ...importObject.napi,
          ...importObject.emnapi,
          memory: new WebAssembly.Memory({ initial: 4000, maximum: 65536 }),
        }
        return importObject
      },
      beforeInit({ instance }) {
        splitInstance = instance
        for (const name of Object.keys(instance.exports)) {
          if (name.startsWith('__napi_register__')) {
            instance.exports[name]()
          }
        }
      },
    },
  )
  const splitExports = splitInstance.exports
  for (const exportName of [
    'napi_prepare_wasm_env_cleanup_begin',
    'napi_wasm_runtime_work_pending',
    'napi_prepare_wasm_env_cleanup_finish',
  ]) {
    assert.equal(
      typeof splitExports[exportName],
      'function',
      `the threadless artifact must export ${exportName} too, or its loader silently keeps the single blocking call`,
    )
  }

  let splitTask = 'PENDING'
  splitModule.exports.asyncNever().then(
    () => {
      splitTask = 'RESOLVED'
    },
    (error) => {
      splitTask = `REJECTED: ${error.message}`
    },
  )
  assert.equal(
    splitExports.napi_wasm_runtime_work_pending(),
    0,
    'the poll must be answerable before any teardown, and this backend never owns work off this thread',
  )
  assert.equal(
    splitExports.napi_prepare_wasm_env_cleanup_begin(),
    0,
    'a backend that does not split reports no pending work, so the loader spends no turn here',
  )
  assert.equal(
    splitExports.napi_wasm_runtime_work_pending(),
    0,
    'nothing can be pending once phase 1 has performed the whole teardown',
  )
  assert.equal(
    splitExports.napi_prepare_wasm_env_cleanup_finish(),
    undefined,
    'phase 2 must return, not wait',
  )
  assert.equal(
    splitExports.napi_wasm_env_cleanup_pending(),
    0,
    'the barrier spans both halves, so the cancellation settled on this thread and nothing was queued for a dispatch destroy() would discard',
  )
  // The settle itself was synchronous; its handler is a microtask.
  await Promise.resolve()
  assert.match(
    splitTask,
    /^REJECTED: /,
    'the cancelled task must still be rejected when the teardown is driven as two calls',
  )
  splitContext.destroy()

  // A host that abandons the split — `…_begin` with no `…_finish` — and then registers a new
  // environment over the same image. Registration is the only place napi can unwind what
  // phase 1 left behind: the backend is stopped and `begin_deactivate` leaves the registry
  // phase `Started`, so nothing would ever start it again, and the cleanup barrier phase 1
  // raised would stay raised for the rest of the process. Driven on a fresh instance, because
  // the state under test is exactly the state a *completed* teardown does not leave.
  const abandonedContext = createContext({ autoDestroy: false })
  abandonedContext.suppressDestroy()
  // The env emnapi creates for this instance, captured so the re-registration below can go
  // through `napi_register_wasm_v1` exactly the way emnapi's own module init does.
  let abandonedEnv
  const abandonedCreateEnv = abandonedContext.createEnv.bind(abandonedContext)
  abandonedContext.createEnv = (...environmentArguments) =>
    (abandonedEnv = abandonedCreateEnv(...environmentArguments))
  let abandonedInstance
  const { napiModule: abandonedModule } = instantiateNapiModuleSync(
    await readFile(wasmPath),
    {
      context: abandonedContext,
      asyncWorkPoolSize: 0,
      plugins: [emnapiAsyncWorkPlugin, emnapiTSFNPlugin],
      wasi: new WASI({ version: 'preview1', env: process.env }),
      overwriteImports(importObject) {
        importObject.env = {
          ...importObject.env,
          ...importObject.napi,
          ...importObject.emnapi,
          memory: new WebAssembly.Memory({ initial: 4000, maximum: 65536 }),
        }
        return importObject
      },
      beforeInit({ instance }) {
        abandonedInstance = instance
        for (const name of Object.keys(instance.exports)) {
          if (name.startsWith('__napi_register__')) {
            instance.exports[name]()
          }
        }
      },
    },
  )
  const abandonedExports = abandonedInstance.exports
  const startCallsBeforeAbandon =
    abandonedModule.exports.getRuntimeMetrics().startCalls
  // Phase 1, and then the host walks away.
  abandonedExports.napi_prepare_wasm_env_cleanup_begin()
  const abandonedScope = abandonedContext.openScope(abandonedEnv)
  try {
    abandonedEnv.callIntoModule(() => {
      abandonedExports.napi_register_wasm_v1(
        // See threaded-dispose.mjs: `Env.address` since emnapi 2.0.0-alpha.6.
        abandonedEnv.address ?? abandonedEnv.bridge.address,
        abandonedScope.add({}),
      )
    })
  } finally {
    abandonedContext.closeScope(abandonedEnv, abandonedScope)
  }
  assert.equal(
    abandonedModule.exports.getRuntimeMetrics().startCalls,
    startCallsBeforeAbandon + 1,
    'registration must complete the abandoned teardown, or the registry phase stays `Started` over a backend that already stopped and the new environment never starts one',
  )
  abandonedModule.exports.rejectNextSpawn()
  let abandonedDeclined = 'PENDING'
  abandonedModule.exports.asyncNever().then(
    () => {
      abandonedDeclined = 'RESOLVED'
    },
    (error) => {
      abandonedDeclined = `REJECTED: ${error.message}`
    },
  )
  assert.equal(
    abandonedExports.napi_wasm_env_cleanup_pending(),
    1,
    'the barrier phase 1 raised must be down again: a settle made on this thread with no teardown outstanding has to go into the threadsafe-function queue, where a loader drain can see it',
  )
  let abandonedTask = 'PENDING'
  abandonedModule.exports.asyncNever().then(
    () => {
      abandonedTask = 'RESOLVED'
    },
    (error) => {
      abandonedTask = `REJECTED: ${error.message}`
    },
  )
  await Promise.resolve()
  assert.equal(
    abandonedTask,
    'PENDING',
    'the re-registered environment must reach a live backend; a task rejected on the spot means the abandoned teardown was inherited',
  )
  // And the new environment's own disposal still works, both phases of it.
  abandonedExports.napi_prepare_wasm_env_cleanup_begin()
  abandonedExports.napi_prepare_wasm_env_cleanup_finish()
  await Promise.resolve()
  assert.match(
    abandonedTask,
    /^REJECTED: /,
    'the task the re-registered environment submitted must be cancelled by its own teardown',
  )
  // `abandonedTask` settled on this thread because the barrier was up for its
  // teardown. The declined spawn settled with the barrier down, so its
  // rejection went into the threadsafe-function queue instead and needs real
  // event-loop turns — @emnapi/core coalesces and dispatches that queue from a
  // macrotask, two turns later even for a call made on this thread. Polled and
  // bounded, exactly like the loader's disposal drain, which yields these same
  // turns before `Context.destroy()` discards whatever is still queued.
  for (
    let index = 0;
    index < 128 && abandonedExports.napi_wasm_env_cleanup_pending() !== 0;
    index++
  ) {
    await new Promise((resolve) => setImmediate(resolve))
  }
  assert.equal(
    abandonedDeclined,
    'REJECTED: custom runtime rejected the async task',
    'the spawn the re-registered environment refused must reject through the queue it was parked in; a promise still pending here is one the disposal drain can never deliver',
  )
  assert.equal(
    abandonedExports.napi_wasm_env_cleanup_pending(),
    0,
    'the queued settlement must leave the counter, or every later disposal drain waits out its bound over a queue that is already empty',
  )
  abandonedContext.destroy()
}

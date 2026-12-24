import {
  BINDING_TARGET_STAMP_HELPER,
  NAPI_BINDING_TARGET_EXPORT,
  NAPI_BINDING_TARGET_STAMP_FN,
} from '../binding-target.js'
import { createWasiThreadCrashLatch } from './crash-latch.js'
import { createEmnapiContextLifecycle } from './eager-lifecycle.js'
import { supportsContextAutoDestroyOptionHelper } from './emnapi-context.js'
import { WASI_WORKER_CREATION } from './node/create-worker.js'
import {
  CONFIGURE_ASYNC_RUNTIME_RECONCILE,
  THREAD_POOL_RECONCILE,
} from './node/pool-reconcile.js'
import { WASI_ROLLBACK_REGISTRY_SYMBOL } from './symbols.js'

export const createWasiBinding = (
  wasmFileName: string,
  packageName: string,
  initialMemory = 4000,
  maximumMemory = 65536,
  threads = true,
  // `platformArchABI` of the flavor this loader belongs to; the fallback
  // package (`<packageName>-<platformArchABI>`) must ship the same flavor's
  // wasm artifact.
  platformArchABI = 'wasm32-wasi',
  packageWasmFileName = wasmFileName,
  asyncRuntime = false,
) => {
  const asyncRuntimeImport = asyncRuntime
    ? `const {
  installCurrentThreadHosts: __installCurrentThreadHosts,
} = require('@napi-rs/async-runtime')
`
    : ''
  // The threaded loader has the thread crash latch, whose disposal releases
  // the host timers it tracks. See \`__trackCurrentThreadHostTimers\`.
  const installAsyncRuntimeHosts = asyncRuntime
    ? `  __currentThreadHostsDisposer = __installCurrentThreadHosts(
    ${threads ? '__trackCurrentThreadHostTimers(__napiModule.exports)' : '__napiModule.exports'},
  )
`
    : ''
  const workerImports = threads
    ? `const { Worker } = require('node:worker_threads')
`
    : ''
  const workerExecArgv = threads ? WASI_WORKER_CREATION : ''
  // The host timeouts a CurrentThread sleep armed, released without entering
  // wasm on every crash path. See `__trackCurrentThreadHostTimers`.
  const releaseCurrentThreadHostTimers = (indent: string) =>
    threads && asyncRuntime
      ? `${indent}__releaseCurrentThreadHostTimers()\n`
      : ''
  // The threaded context defers emnapi's calls into wasm through
  // `__wasiSetImmediate`, which a crash disposal closes.
  const emnapiContextOptions = threads
    ? '{ autoDestroy: false, features: { setImmediate: __wasiSetImmediate } }'
    : '{ autoDestroy: false }'
  // Only the threaded flavor has pool workers whose wasm thread can die under
  // this one. See `__disposeWasiBindingAtExit`.
  const threadCrashLatch = threads
    ? createWasiThreadCrashLatch('node', asyncRuntime)
    : ''
  const skipTeardownAfterThreadCrash = threads
    ? `  if (__hasWasiThreadCrashed()) {
    // Never re-enter wasm after a thread died: the environment cleanup joins
    // the dead thread's work and would hang the exit forever — SIGTERM
    // included, since its JavaScript listener never gets a turn. Stop the
    // workers and leave.
${releaseCurrentThreadHostTimers('    ')}\
    try {
      void Promise.resolve(__terminateWasiWorkers()).catch(() => {})
    } catch {}
    return
  }
`
    : ''
  const threadPoolReconcile = threads
    ? THREAD_POOL_RECONCILE +
      (asyncRuntime ? CONFIGURE_ASYNC_RUNTIME_RECONCILE : '')
    : ''
  const workerRuntimeImport = threads
    ? `  createOnMessage: __wasmCreateOnMessageForFsProxy,\n`
    : ''
  const memoryName = threads ? '__sharedMemory' : '__wasmMemory'
  const asyncWorkOptions = threads
    ? `    asyncWorkPoolSize: (function () {
      const threadsSizeFromEnv = Number(process.env.NAPI_RS_ASYNC_WORK_POOL_SIZE ?? process.env.UV_THREADPOOL_SIZE)
      // NaN > 0 is false
      if (threadsSizeFromEnv > 0) {
        return threadsSizeFromEnv
      } else {
        return 4
      }
    })(),
    reuseWorker: true,
    plugins: [
      __captureWasiThreadManager,
      __emnapiAsyncWorkPlugin,
      __emnapiTSFNPlugin,
    ],
`
    : `    asyncWorkPoolSize: 0,
    plugins: [
      __captureWasiThreadManager,
      __emnapiAsyncWorkPlugin,
      __emnapiTSFNPlugin,
    ],
`
  // Which archive a build links decides who implements async work and
  // threadsafe functions — see `emnapi_link_library` in
  // `crates/build/src/wasi.rs`. Without threads it is `emnapi-basic-napi-rs`,
  // the "basic" model: both stay wasm imports, and the `@emnapi/core`
  // JavaScript plugins below are what resolves them; without the plugins
  // instantiation fails with a LinkError naming the missing import. With
  // threads it is `emnapi-napi-rs-mt`, the full composition, whose C
  // `async_work.c` / `threadsafe_function.c` run on the uv threadpool inside
  // the wasm — it imports none of those symbols, so the plugins are inert
  // there. They are passed in both modes because only the archive knows which
  // applies, and a plugin nothing imports costs nothing.
  //
  // This is why the async-work drain on the disposal path cannot live here:
  // with threads there is no JavaScript seam at all, so `__drainWasiAsyncWork`
  // asks the addon instead.
  const emnapiPluginRequire = `  emnapiAsyncWorkPlugin: __emnapiAsyncWorkPlugin,\n  emnapiTSFNPlugin: __emnapiTSFNPlugin,\n`
  const captureAddonCrashFlag = threads
    ? '      __captureWasiAddonCrashFlag(instance)\n'
    : ''
  const workerOption = threads
    ? `    onCreateWorker() {
      const worker = __createWasiWorker(__nodePath.join(__dirname, 'wasi-worker.mjs'))
      __wasiWorkers.add(worker)
      // Registered before emnapi's own listeners, which rethrow the error.
      worker.on('error', (error) => {
        __wasiThreadCrashed = true
        __recordWasiThreadCrashError(error, worker.threadId)
      })
      worker.onmessage = ({ data }) => {
        __wasmCreateOnMessageForFsProxy(__nodeFs)(data)
      }

      // The main thread of Node.js waits for all the active handles before exiting.
      // But Rust threads are never waited without \`thread::join\`.
      // So here we hack the code of Node.js to prevent the workers from being referenced (active).
      // According to https://github.com/nodejs/node/blob/19e0d472728c79d418b74bddff588bea70a403d0/lib/internal/worker.js#L415,
      // a worker is consist of two handles: kPublicPort and kHandle.
      {
        const kPublicPort = Object.getOwnPropertySymbols(worker).find((s) =>
          s.toString().includes('kPublicPort'),
        )
        if (kPublicPort) {
          worker[kPublicPort].ref = () => {}
        }

        const kHandle = Object.getOwnPropertySymbols(worker).find((s) =>
          s.toString().includes('kHandle'),
        )
        if (kHandle) {
          worker[kHandle].ref = () => {}
        }

        worker.unref()
        // These stubs stay in place for the worker's whole life, disposal
        // included: \`__keepEventLoopAliveUntil\` is what holds the process open
        // while a termination is pending, precisely because a worker's own
        // references cannot be relied on for it.
      }
      return worker
    },
`
    : ''

  return `/* eslint-disable */
/* auto-generated by NAPI-RS */

const __napiBindingTarget = '${platformArchABI}'
${BINDING_TARGET_STAMP_HELPER}

const __nodeFs = require('node:fs')
const __nodePath = require('node:path')
const { WASI: __nodeWASI } = require('node:wasi')
${workerImports}\

const {
${emnapiPluginRequire}\
${workerRuntimeImport}\
  instantiateNapiModuleSync: __emnapiInstantiateNapiModuleSync,
} = require('@napi-rs/wasm-runtime')
const { createContext: __emnapiCreateContext } = require('@emnapi/runtime')
${asyncRuntimeImport}\
${workerExecArgv}\
${threadCrashLatch}\
${threadPoolReconcile}\

const __cwd = process.cwd()
const __rootDir = __nodePath.parse(__cwd).root
const __hostRoot =
  process.platform === 'android' ? __cwd : __rootDir

const __wasi = new __nodeWASI({
  version: 'preview1',
  env: process.env,
  preopens: {
    [__rootDir]: __hostRoot,
    [__hostRoot]: __hostRoot,
  },
})

const ${memoryName} = new WebAssembly.Memory({
  initial: ${initialMemory},
  maximum: ${maximumMemory},
${threads ? '  shared: true,\n' : ''}\
})

let __wasmFilePath = __nodePath.join(__dirname, '${wasmFileName}.wasm')
const __wasmDebugFilePath = __nodePath.join(__dirname, '${wasmFileName}.debug.wasm')

if (__nodeFs.existsSync(__wasmDebugFilePath)) {
  __wasmFilePath = __wasmDebugFilePath
} else if (!__nodeFs.existsSync(__wasmFilePath)) {
  const __wasiPackageEntry = require.resolve('${packageName}-${platformArchABI}')
  const __packagedWasmFilePath = __nodePath.join(
    __nodePath.dirname(__wasiPackageEntry),
    '${packageWasmFileName}.wasm',
  )
  if (!__nodeFs.existsSync(__packagedWasmFilePath)) {
    throw new Error(
      '${packageName}-${platformArchABI} is installed but is missing ${packageWasmFileName}.wasm.',
    )
  }
  __wasmFilePath = __packagedWasmFilePath
}

const __wasmFile = __nodeFs.readFileSync(__wasmFilePath)
let __emnapiContext
${createEmnapiContextLifecycle(asyncRuntime, threads)}
const __wasiRollbackRegistrySymbol = Symbol.for('${WASI_ROLLBACK_REGISTRY_SYMBOL}')
const __wasiRollbackRegistryKey =
  typeof __filename === 'string' ? __filename : __wasmFilePath

function __getWasiRollbackRegistry() {
  const existing = process[__wasiRollbackRegistrySymbol]
  if (existing !== undefined) {
    if (!(existing instanceof Map)) {
      throw new TypeError(
        'The process-wide NAPI-RS WASI rollback registry is invalid',
      )
    }
    return existing
  }
  const registry = new Map()
  Object.defineProperty(process, __wasiRollbackRegistrySymbol, {
    configurable: false,
    enumerable: false,
    value: registry,
    writable: false,
  })
  return registry
}

const __wasiRollbackRegistry = __getWasiRollbackRegistry()

function __completeWasiInitializationRollback(record, cleanupErrors) {
  try {
    if (cleanupErrors.length === 0) {
      if (
        __wasiRollbackRegistry.get(__wasiRollbackRegistryKey) === record
      ) {
        __wasiRollbackRegistry.delete(__wasiRollbackRegistryKey)
      }
      return
    }
    record.error = __attachCleanupErrors(record.error, cleanupErrors)
  } catch (cleanupError) {
    try {
      record.error = __createCleanupError(
        [record.error, cleanupError],
        'WASI binding initialization and cleanup failed',
      )
    } catch {}
  } finally {
    record.active = false
    record.promise = undefined
  }
}

function __runWasiInitializationRollback(record) {
  if (record.active) {
    return
  }
  record.active = true

  let rollbackResult
  try {
    rollbackResult = record.rollback()
  } catch (cleanupError) {
    __completeWasiInitializationRollback(record, [cleanupError])
    return
  }

  if (!__isThenable(rollbackResult)) {
    __completeWasiInitializationRollback(record, rollbackResult)
    return
  }

  record.promise = Promise.resolve(rollbackResult).then(
    (cleanupErrors) => {
      __completeWasiInitializationRollback(record, cleanupErrors)
    },
    (cleanupError) => {
      __completeWasiInitializationRollback(record, [cleanupError])
    },
  )
}

const __pendingWasiRollback = __wasiRollbackRegistry.get(
  __wasiRollbackRegistryKey,
)
if (__pendingWasiRollback !== undefined) {
  __runWasiInitializationRollback(__pendingWasiRollback)
  throw __pendingWasiRollback.error
}

let __wasiModule
let __napiModule
let __wasiExitListenerRegistered = false

function __removeWasiExitListener() {
  if (
    __wasiExitListenerRegistered &&
    typeof process.removeListener === 'function'
  ) {
    process.removeListener('exit', __disposeWasiBindingAtExit)
  }
  __wasiExitListenerRegistered = false
}

function __disposeWasiBindingAtExit() {
  __wasiExitListenerRegistered = false
${skipTeardownAfterThreadCrash}\
  // An 'exit' handler cannot yield, so it cannot wait for queued promise
  // settlements the way __startWasiDisposal does — the process is leaving and
  // those promises have no observer left anyway. Run the synchronous teardown
  // directly. Every step is idempotent, which also makes this the synchronous
  // finish for a disposal that is still waiting for its drain — and, through
  // __prepareWasmEnvCleanup, for one still parked between the two halves of
  // the environment cleanup barrier: there are no turns left to poll with, so
  // this closes that handshake with \`…_finish\`, which joins.
  try {
    __destroyEmnapiContext()
  } catch {}
  try {
    const workerResult = __terminateWasiWorkers()
    if (__isThenable(workerResult)) {
      void Promise.resolve(workerResult).catch(() => {})
    }
  } catch {}
}

function __registerWasiExitListener() {
  if (
    !__wasiExitListenerRegistered &&
    typeof process.once === 'function'
  ) {
    process.once('exit', __disposeWasiBindingAtExit)
    __wasiExitListenerRegistered = true
  }
}

__completeWasiDisposal = __removeWasiExitListener
// A rollback that could not reach the queued settlements keeps the context so
// the registry replay above can retry it. Nothing forces that replay to happen,
// so hand the context to the same synchronous teardown a successful load uses:
// a process that exits without ever retrying still runs the cleanup hooks. The
// handler cannot yield, so it does not settle anything — but by then the process
// is leaving and those promises have no observer left anyway.
__retainWasiRollbackForRetry = __registerWasiExitListener
${supportsContextAutoDestroyOptionHelper}
function __captureEmnapiAutoDestroyListener() {
  if (
    typeof process.prependListener !== 'function' ||
    typeof process.removeListener !== 'function'
  ) {
    return
  }
  let __autoDestroyListener
  const __captureListener = (__event, __listener) => {
    if (__event === 'beforeExit' && __autoDestroyListener === undefined) {
      __autoDestroyListener = __listener
    }
  }
  try {
    // Run before existing newListener hooks so a hook that registers its own
    // beforeExit listener cannot be mistaken for emnapi's registration.
    process.prependListener('newListener', __captureListener)
  } catch {
    return
  }
  return (__shouldRemove) => {
    try {
      process.removeListener('newListener', __captureListener)
    } catch {}
    if (__shouldRemove && __autoDestroyListener !== undefined) {
      try {
        process.removeListener('beforeExit', __autoDestroyListener)
      } catch {}
    }
  }
}

try {
  const __releaseAutoDestroyListener = __captureEmnapiAutoDestroyListener()
  try {
    __emnapiContext = __wrapEmnapiContextDestroyForSettlement(
      __emnapiCreateContext(${emnapiContextOptions}),
      __prepareWasmEnvCleanup,
      __isPreparingWasmEnvCleanup,
    )
    // On @emnapi/runtime >= 2.0.0-beta.4, \`{ autoDestroy: false }\` skips
    // registering a process.once('beforeExit') listener altogether, and
    // suppressDestroy() removes any registered listener. Older emnapi releases
    // (1.x, 2.0.0-beta.2/beta.3) ignore \`autoDestroy: false\` and leave the
    // listener attached after suppressDestroy(); only for those runtimes do we
    // remove the captured listener, so an app listener registered during
    // beta.4+ setup (e.g. from an async_hooks init callback) is never removed.
    __emnapiContext.suppressDestroy()
  } finally {
    __releaseAutoDestroyListener?.(
      __emnapiContext !== undefined &&
        !__supportsContextAutoDestroyOption(__emnapiContext),
    )
  }

  ;({
    instance: __napiInstance,
    module: __wasiModule,
    napiModule: __napiModule,
  } = __emnapiInstantiateNapiModuleSync(__wasmFile, {
    context: __emnapiContext,
${asyncWorkOptions}\
    wasi: __wasi,
${workerOption}\
    overwriteImports(importObject) {
      importObject.env = {
        ...importObject.env,
        ...importObject.napi,
        ...importObject.emnapi,
        memory: ${memoryName},
      }
      return importObject
    },
    beforeInit({ instance }) {
      __napiInstance = instance
${captureAddonCrashFlag}\
      for (const name of Object.keys(instance.exports)) {
        if (name.startsWith('__napi_register__')) {
          instance.exports[name]()
        }
      }
    },
  }))
  __publishWasiDispose(__napiModule.exports)
${threads ? '  __publishWasiThreadPoolReconcile(__napiModule.exports)\n' : ''}\
${installAsyncRuntimeHosts}\
${threads && asyncRuntime ? '  __wrapWasiConfigureAsyncRuntime(__napiModule.exports)\n' : ''}\
  // The CommonJS tail below aliases \`__napiModule.exports\`; a named module
  // export does not travel with it, so carry the marker on the binding itself
  // too. Three things pin the stamp to exactly this spot:
  //   - inside this \`try\`, because the guard throws on a
  //     \`#[napi(module_exports)]\` hook that claimed the name, and only the
  //     catch below tears the environment — context, workers, exit listener —
  //     back down;
  //   - after the async runtime host install, which hands this same object to
  //     addon-provided registration functions that may put anything on it;
  //   - assigning onto the loader's own \`module.exports\`, which is still the
  //     original object here, so an addon accessor with a refusing setter is
  //     never written through. \`cjs-module-lexer\` — Node's CJS -> ESM named
  //     export detection — reads the static \`module.exports.<name> =\` either
  //     way, and the later \`module.exports = __napiModule.exports\` does not
  //     undo that.
  module.exports.${NAPI_BINDING_TARGET_EXPORT} = ${NAPI_BINDING_TARGET_STAMP_FN}(__napiModule.exports, __napiBindingTarget)
  __registerWasiExitListener()
} catch (error) {
  const rollback = {
    active: false,
    error,
    promise: undefined,
    rollback: __rollbackWasiInitialization,
  }
  __wasiRollbackRegistry.set(__wasiRollbackRegistryKey, rollback)
  __runWasiInitializationRollback(rollback)
  throw rollback.error
}
${
  threads
    ? `// Preload the pool for the count the addon configured during registration.
// See \`__reconcileWasiThreadPool\`.
try {
  __reconcileWasiThreadPool()
} catch {}
`
    : ''
}`
}

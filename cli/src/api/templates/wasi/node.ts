import {
  BINDING_TARGET_STAMP_HELPER,
  NAPI_BINDING_TARGET_EXPORT,
  NAPI_BINDING_TARGET_STAMP_FN,
} from '../binding-target.js'
import { createWasiThreadCrashLatch } from './crash-latch.js'
import { createEmnapiContextLifecycle } from './eager-lifecycle.js'
import { supportsContextAutoDestroyOptionHelper } from './emnapi-context.js'
import {
  WASI_ROLLBACK_REGISTRY_SYMBOL,
  WASI_THREAD_POOL_RECONCILE_SYMBOL,
} from './symbols.js'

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
  const workerExecArgv = threads
    ? `
function __getWasiWorkerExecArgv() {
  const __workerExecArgv = []
  for (let __index = 0; __index < process.execArgv.length; __index += 1) {
    const __arg = process.execArgv[__index]
    if (
      __arg === '--input-type' ||
      __arg === '--eval' ||
      __arg === '-e' ||
      __arg === '--print' ||
      __arg === '-p'
    ) {
      __index += 1
      continue
    }
    if (
      __arg.startsWith('--input-type=') ||
      __arg.startsWith('--eval=') ||
      __arg.startsWith('--print=')
    ) {
      continue
    }
    __workerExecArgv.push(__arg)
  }
  return __workerExecArgv
}

function __isInvalidWasiWorkerExecArgv(errorMessage, argument) {
  const __equalsIndex = argument.indexOf('=')
  const __argumentName =
    __equalsIndex === -1 ? argument : argument.slice(0, __equalsIndex)
  return (
    errorMessage.includes(': ' + __argumentName + ',') ||
    errorMessage.includes(': ' + __argumentName + '=') ||
    errorMessage.endsWith(': ' + __argumentName) ||
    errorMessage.includes(', ' + __argumentName + ',') ||
    errorMessage.includes(', ' + __argumentName + '=') ||
    errorMessage.endsWith(', ' + __argumentName)
  )
}

function __removeInvalidWasiWorkerExecArgv(execArgv, error) {
  if (typeof error.message !== 'string') {
    return
  }
  const __workerExecArgv = []
  let __removed = false
  for (let __index = 0; __index < execArgv.length; __index += 1) {
    const __arg = execArgv[__index]
    if (
      __arg.startsWith('-') &&
      __isInvalidWasiWorkerExecArgv(error.message, __arg)
    ) {
      __removed = true
      if (
        !__arg.includes('=') &&
        __index + 1 < execArgv.length &&
        !execArgv[__index + 1].startsWith('-')
      ) {
        __index += 1
      }
      continue
    }
    __workerExecArgv.push(__arg)
  }
  return __removed ? __workerExecArgv : undefined
}

function __createWasiWorker(filename) {
  let __workerExecArgv = __getWasiWorkerExecArgv()
  while (true) {
    try {
      return new Worker(filename, {
        env: process.env,
        execArgv: __workerExecArgv,
        workerData: {
          hostRoot: __hostRoot,
          rootDir: __rootDir,
          crashFlag: __wasiThreadCrashFlag,
          crashReport: __wasiThreadCrashReport,
          addonCrashFlag: __wasiAddonCrashFlag,
        },
      })
    } catch (error) {
      if (!error || error.code !== 'ERR_WORKER_INVALID_EXEC_ARGV') {
        throw error
      }
      const __nextWorkerExecArgv =
        __removeInvalidWasiWorkerExecArgv(__workerExecArgv, error)
      if (!__nextWorkerExecArgv) {
        throw error
      }
      __workerExecArgv = __nextWorkerExecArgv
    }
  }
}
`
    : ''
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
  // Threaded flavor only: keeps emnapi's idle reuse pool at the addon's
  // configured MultiThread worker count. See docs/wasi.md, "Thread pool
  // preload".
  const threadPoolReconcile = threads
    ? `
const __wasiThreadPoolReconcileSymbol = Symbol.for('${WASI_THREAD_POOL_RECONCILE_SYMBOL}')

/**
 * Takes a Worker out of emnapi's reuse pool, if it is still there. emnapi
 * terminates a pooled Worker that failed to load but (up to
 * @emnapi/wasi-threads 2.1.0) leaves it in the pool, where the next thread
 * spawn would pop it. A newer emnapi removes it itself, so this is a no-op
 * then.
 */
function __removeWasiPoolWorker(manager, worker) {
  const index = manager.unusedWorkers.indexOf(worker)
  if (index !== -1) {
    manager.unusedWorkers.splice(index, 1)
  }
}

/**
 * Takes a Worker the thread manager just terminated out of \`__wasiWorkers\`
 * once it has exited, not before. \`terminateWorker\` only starts Node's
 * asynchronous \`worker.terminate()\`, so a disposal that begins before the
 * exit has to find this Worker in the set and wait for it like any other.
 *
 * \`terminating\` is what \`terminateWorker\` returned: the promise of that
 * \`terminate()\` from \`@emnapi/wasi-threads\` 2.3.0 on. Older releases drop it
 * and return nothing; then a second \`terminate()\` settles when the Worker
 * has exited, the way \`__terminateWasiWorkers\` waits.
 */
function __untrackWasiWorkerOnExit(worker, terminating) {
  const terminated = __isThenable(terminating)
    ? terminating
    : worker.terminate()
  if (__isThenable(terminated)) {
    Promise.resolve(terminated).then(
      () => {
        __wasiWorkers.delete(worker)
      },
      // Left tracked: disposal terminates it again and reports the error.
      () => {},
    )
  } else {
    __wasiWorkers.delete(worker)
  }
}

/**
 * Matches emnapi's idle reuse pool to the addon's configured MultiThread worker
 * count, which the addon exports as \`napi_wasm_runtime_pool_workers\`
 * (napi-async-runtime; 0 under CurrentThread). \`reuseWorker: true\` starts the
 * pool empty, so without this every pool thread the first async call spawns
 * boots a Worker and loads the wasm into it first. Here each missing Worker is
 * created and starts loading now; a spawn later pops one that is already
 * booting. Idle Workers above the count are terminated, last in first out,
 * the way a spawn takes them. A Worker a spawn already took is not in the pool
 * and is left alone.
 *
 * Runs once after a successful load and, when the loader wraps it, after every
 * successful \`configureAsyncRuntime\`. Also reachable as
 * binding[Symbol.for('${WASI_THREAD_POOL_RECONCILE_SYMBOL}')]().
 * It never throws and never waits on a Worker: a Worker whose load fails is
 * dropped from the pool when its load rejects. Nothing at all happens after a
 * thread crash, once disposal started, or for an addon without the export.
 */
function __reconcileWasiThreadPool() {
  try {
    if (__wasiDisposed || __wasiDisposePromise || __hasWasiThreadCrashed()) {
      return
    }
    const read = __napiInstance?.exports?.napi_wasm_runtime_pool_workers
    if (typeof read !== 'function') {
      return
    }
    const count = read() >>> 0
    const manager = __getWasiThreadManager()
    if (
      !manager ||
      !Array.isArray(manager.unusedWorkers) ||
      typeof manager.allocateUnusedWorker !== 'function' ||
      typeof manager.loadWasmModuleToWorker !== 'function'
    ) {
      return
    }
    // Both loops are bounded by the difference they start from, so a manager
    // that does not update \`unusedWorkers\` the way emnapi does cannot spin.
    for (let excess = manager.unusedWorkers.length - count; excess > 0; excess--) {
      const worker = manager.unusedWorkers[manager.unusedWorkers.length - 1]
      const terminating = manager.terminateWorker(worker)
      __removeWasiPoolWorker(manager, worker)
      __untrackWasiWorkerOnExit(worker, terminating)
      // Compatibility with @emnapi/wasi-threads 2.1.0 and older:
      // \`terminateWorker\` installs a reporter that logs every emnapi message
      // still queued on the port, so a Worker that finished loading just
      // before it was terminated prints 'received "loaded" command from
      // terminated worker'. Nothing listens for that Worker any more, and a
      // newer emnapi ignores the late 'loaded' itself, so this is harmless
      // there. \`__terminateWasiWorkers\` does the same.
      worker.onmessage = undefined
    }
    for (let missing = count - manager.unusedWorkers.length; missing > 0; missing--) {
      let worker
      try {
        // Through \`onCreateWorker\`: tracked in \`__wasiWorkers\`, unref'd, and
        // handed the crash flags like any pool Worker.
        worker = manager.allocateUnusedWorker()
        manager
          .loadWasmModuleToWorker(worker)
          .then(undefined, () => __removeWasiPoolWorker(manager, worker))
      } catch {
        if (worker !== undefined) {
          __removeWasiPoolWorker(manager, worker)
          try {
            __untrackWasiWorkerOnExit(worker, manager.terminateWorker(worker))
          } catch {}
        }
        return
      }
    }
  } catch {}
}

function __publishWasiThreadPoolReconcile(exports) {
  Object.defineProperty(exports, __wasiThreadPoolReconcileSymbol, {
    configurable: false,
    enumerable: false,
    value: __reconcileWasiThreadPool,
    writable: false,
  })
}
${
  asyncRuntime
    ? `
/**
 * Replaces the addon's \`configureAsyncRuntime\` export, if it has one, with a
 * wrapper that reconciles the pool after every successful call: a configure
 * changes the count the pool was preloaded for. A configure that throws changed
 * nothing, so its error propagates and the pool stays as it is. Matched by
 * name, like the CurrentThread host install: it is the export
 * napi-async-runtime's adapter defines, and an addon that defines its own under
 * that name gets the same reconcile. Never fails the load.
 */
function __wrapWasiConfigureAsyncRuntime(binding) {
  let configure
  try {
    configure = binding.configureAsyncRuntime
  } catch {
    return
  }
  if (typeof configure !== 'function') {
    return
  }
  try {
    binding.configureAsyncRuntime = function configureAsyncRuntime(...args) {
      const result = Reflect.apply(configure, this, args)
      try {
        __reconcileWasiThreadPool()
      } catch {}
      return result
    }
  } catch {}
}
`
    : ''
}`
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

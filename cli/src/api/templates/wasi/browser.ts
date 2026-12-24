import {
  BINDING_TARGET_STAMP_HELPER,
  NAPI_BINDING_TARGET_STAMP_FN,
} from '../binding-target.js'
import { createWasiThreadCrashLatch } from './crash-latch.js'
import { createEmnapiContextLifecycle } from './eager-lifecycle.js'

export const createWasiBrowserBinding = (
  wasiFilename: string,
  initialMemory = 4000,
  maximumMemory = 65536,
  fs = false,
  asyncInit = false,
  buffer = false,
  errorEvent = false,
  threads = true,
  // `platformArchABI` of the flavor this loader belongs to. Defaults from
  // `threads` so callers that predate the parameter keep their identity.
  platformArchABI = threads ? 'wasm32-wasi' : 'wasm32-wasip1',
  asyncRuntime = false,
) => {
  // Threaded builds always get a pre-created worker pool (see
  // `reuseWorkerOption` below), and pool pre-creation is asynchronous, so
  // they always initialize asynchronously.
  const effectiveAsyncInit = asyncInit || threads
  const asyncRuntimeImport = asyncRuntime
    ? `import { installCurrentThreadHosts as __installCurrentThreadHosts } from '@napi-rs/async-runtime'\n`
    : ''
  const installAsyncRuntimeHosts = asyncRuntime
    ? `  __currentThreadHostsDisposer = __installCurrentThreadHosts(
    ${threads ? '__trackCurrentThreadHostTimers(__napiModule.exports)' : '__napiModule.exports'},
  )
`
    : ''
  const fsImport = fs
    ? buffer
      ? `import { memfs, Buffer } from '@napi-rs/wasm-runtime/fs'`
      : `import { memfs } from '@napi-rs/wasm-runtime/fs'`
    : ''
  const bufferImport = buffer && !fs ? `import { Buffer } from 'buffer'` : ''
  const wasiCreation = fs
    ? `
export const { fs: __fs, vol: __volume } = memfs()

const __wasi = new __WASI({
  version: 'preview1',
  fs: __fs,
  preopens: {
    '/': '/',
  },
})`
    : `
const __wasi = new __WASI({
  version: 'preview1',
})`

  const workerFsHandler = fs
    ? `      worker.addEventListener('message', __wasmCreateOnMessageForFsProxy(__fs))\n`
    : ''

  const workerErrorHandler = errorEvent
    ? `      worker.addEventListener('message', (event) => {
        if (event.data && typeof event.data === 'object' && event.data.type === 'error') {
          const __CustomEvent = globalThis.CustomEvent
          if (
            typeof globalThis.dispatchEvent === 'function' &&
            typeof __CustomEvent === 'function'
          ) {
            globalThis.dispatchEvent(
              new __CustomEvent('napi-rs-worker-error', { detail: event.data }),
            )
          }
        }
      })
`
    : ''

  const emnapiInjectBuffer = buffer
    ? '  __emnapiContext.features.Buffer = Buffer\n'
    : ''
  const emnapiInstantiateImport = effectiveAsyncInit
    ? `instantiateNapiModule as __emnapiInstantiateNapiModule`
    : `instantiateNapiModuleSync as __emnapiInstantiateNapiModuleSync`
  const emnapiInstantiateCall = effectiveAsyncInit
    ? `await __emnapiInstantiateNapiModule`
    : `__emnapiInstantiateNapiModuleSync`
  // The `reuseWorker` pool is what lets addon Rust code spawn threads while
  // the calling thread is blocked inside the wasm call: a browser cannot
  // start a worker until the blocking thread returns to its event loop, so
  // a thread spawned mid-call can never boot and the caller deadlocks
  // waiting for it. With a pre-created pool, spawning is only a message to
  // an already-running worker.
  //
  // Its size comes from `navigator.hardwareConcurrency` at runtime (logical
  // cores, floored at 2, with a fallback for privacy-fuzzed or missing
  // values): a constant undersizes both ends of the range — big desktops
  // leave parallelism on the table, and a fuzzed "2 cores" would
  // oversubscribe.
  //
  // The reuse pool is sized as `__asyncWorkPoolSize + __workerPoolSize`
  // because emnapi's async-work pool draws its workers from the SAME reuse
  // pool: the async reservation must be included or async-work
  // initialization can starve the reuse pool before addon threads spawn.
  //
  // `strict` is deliberately NOT set. Review suggested it so exhaustion
  // errors instead of allocating a fresh worker, but it breaks
  // spawn-and-return workloads (e.g. `testWorkers` in examples/napi, which
  // spawns workers and joins them on a helper thread): at exhaustion their
  // `std::thread::spawn` panics on EAGAIN. Without `strict` the fallback
  // allocates a fresh worker, which boots normally once the spawning
  // parent returns to its event loop — and for joins inside a blocked
  // call, the pre-created pool is what those calls draw from anyway.
  const workerPoolSizeBinding = threads
    ? `const __asyncWorkPoolSize = 4
const __workerPoolSize = Math.max(
  2,
  globalThis.navigator?.hardwareConcurrency ?? 4,
)

`
    : ''
  const reuseWorkerOption = threads
    ? `    reuseWorker: { size: __asyncWorkPoolSize + __workerPoolSize },\n`
    : ''
  const workerRuntimeImport = threads
    ? `  createOnMessage as __wasmCreateOnMessageForFsProxy,\n`
    : ''
  const memoryName = threads ? '__sharedMemory' : '__wasmMemory'
  const asyncWorkPoolOption = `    asyncWorkPoolSize: ${threads ? '__asyncWorkPoolSize' : 0},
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
  const emnapiPluginImport = `  emnapiAsyncWorkPlugin as __emnapiAsyncWorkPlugin,\n  emnapiTSFNPlugin as __emnapiTSFNPlugin,\n`
  const emnapiPluginOption = `    plugins: [
      __captureWasiThreadManager,
      __emnapiAsyncWorkPlugin,
      __emnapiTSFNPlugin,
    ],\n`
  const emnapiContextOptions = threads
    ? '{ autoDestroy: false, features: { setImmediate: __wasiSetImmediate } }'
    : '{ autoDestroy: false }'
  const workerOption = threads
    ? `    onCreateWorker() {
      const worker = new Worker(new URL('./wasi-worker-browser.mjs', import.meta.url), {
        type: 'module',
      })
      __wasiWorkers.add(worker)
      worker.addEventListener('error', (event) => {
        __wasiThreadCrashed = true
        if (event && event.error !== undefined && event.error !== null) {
          __recordWasiThreadCrashError(event.error)
          return
        }
        // A browser gives the Worker's 'error' event only the message (its
        // \`error\` is null). The worker wrote the full error, with its name and
        // stack, to the shared report before this event was sent, so that one
        // stays the cause.
        const report = __readWasiThreadCrashReport()
        if (report && report.error !== undefined) {
          __fillWasiThreadCrashError()
          return
        }
        __recordWasiThreadCrashError(
          event && typeof event.message === 'string' && event.message.length > 0
            ? new Error(event.message)
            : new Error('WASI browser worker crashed'),
        )
      })
      worker.addEventListener('messageerror', () => {
        __wasiThreadCrashed = true
        __recordWasiThreadCrashError(
          new Error('WASI browser worker message deserialization failed'),
        )
      })
      __shareWasiCrashFlags(worker)
${workerFsHandler}
${workerErrorHandler}
      return worker
    },
`
    : ''
  // The pool is created before the wasm is instantiated, so each worker gets
  // the loader's crash flag and shared crash report right in `onCreateWorker`,
  // and receives the addon's crash flag view in `beforeInit` (or together in
  // `onCreateWorker` for workers created later). A message rather than worker
  // options: a browser Worker has no `workerData`.
  const threadCrashLatch = threads
    ? `${createWasiThreadCrashLatch('browser', asyncRuntime)}
function __shareWasiCrashFlags(worker) {
  try {
    const message = {
      __napiRsCrashFlag: __wasiThreadCrashFlag,
      __napiRsCrashReport: __wasiThreadCrashReport,
    }
    if (__wasiAddonCrashFlag !== undefined) {
      message.__napiRsAddonCrashFlag = __wasiAddonCrashFlag
    }
    worker.postMessage(message)
  } catch {}
}

function __shareWasiAddonCrashFlag(worker) {
  if (__wasiAddonCrashFlag === undefined) {
    return
  }
  try {
    worker.postMessage({ __napiRsAddonCrashFlag: __wasiAddonCrashFlag })
  } catch {}
}

`
    : ''
  const captureAddonCrashFlag = threads
    ? `      __captureWasiAddonCrashFlag(instance)
      for (const worker of __wasiWorkers) {
        __shareWasiAddonCrashFlag(worker)
      }
`
    : ''

  return `import {
${emnapiPluginImport}\
${workerRuntimeImport}\
  ${emnapiInstantiateImport},
  WASI as __WASI,
} from '@napi-rs/wasm-runtime'
import { createContext as __emnapiCreateContext } from '@emnapi/runtime'
${asyncRuntimeImport}\
${fsImport}
${bufferImport}
export const __napiBindingTarget = '${platformArchABI}'
${BINDING_TARGET_STAMP_HELPER}
${wasiCreation}

const __wasmUrl = new URL('./${wasiFilename}.wasm', import.meta.url).href
const __wasmResponse = await globalThis.fetch(__wasmUrl)
if (!__wasmResponse.ok) {
  throw new Error(
    'Failed to fetch WASI module ' +
      __wasmUrl +
      ': ' +
      __wasmResponse.status +
      ' ' +
      (__wasmResponse.statusText || 'Unknown Status'),
  )
}
const __wasmFile = await __wasmResponse.arrayBuffer()

const ${memoryName} = new WebAssembly.Memory({
  initial: ${initialMemory},
  maximum: ${maximumMemory},
${threads ? '  shared: true,\n' : ''}\
})
${workerPoolSizeBinding}\
let __emnapiContext
${createEmnapiContextLifecycle(asyncRuntime, threads)}
${threadCrashLatch}\
let __wasiModule
let __napiModule

try {
  __emnapiContext = __wrapEmnapiContextDestroyForSettlement(
    __emnapiCreateContext(${emnapiContextOptions}),
    __prepareWasmEnvCleanup,
    __isPreparingWasmEnvCleanup,
  )
  __emnapiContext.suppressDestroy()
  ${emnapiInjectBuffer}
  ;({
    instance: __napiInstance,
    module: __wasiModule,
    napiModule: __napiModule,
  } = ${emnapiInstantiateCall}(__wasmFile, {
    context: __emnapiContext,
${asyncWorkPoolOption}\
${reuseWorkerOption}\
${emnapiPluginOption}\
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
${installAsyncRuntimeHosts}\
  // The default export hands out this object; a named module export does not
  // travel with it, so carry the marker on the binding itself too. After the
  // host install, which hands the same object to addon-provided registration
  // functions that may put anything on it, and inside this \`try\`, so a claimed
  // name fails the load through the rollback below rather than past it.
  ${NAPI_BINDING_TARGET_STAMP_FN}(__napiModule.exports, __napiBindingTarget)
} catch (error) {
  const cleanupErrors = await __rollbackWasiInitialization()
  throw __attachCleanupErrors(error, cleanupErrors)
}
`
}

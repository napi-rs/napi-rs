import { BINDING_TARGET_STAMP_HELPER } from '../binding-target.js'
import {
  DEFERRED_ASYNC_WORK_DRAIN,
  DEFERRED_RUNTIME_WORK_POLL,
  DEFERRED_SETTLEMENT_DRAIN,
} from './deferred/drains.js'
import { createInstanceFactory } from './deferred/instance.js'
import {
  createManagedContexts,
  DEFERRED_CONTEXT_HELPERS,
} from './deferred/managed-context.js'
import { DEFERRED_MEMORY_PREAMBLE } from './deferred/memory.js'
import { createModuleResolver } from './deferred/module.js'
import { DEFERRED_SINGLETON } from './deferred/singleton.js'
import {
  emnapiContextDestroyWrapper,
  supportsContextAutoDestroyOptionHelper,
} from './emnapi-context.js'
import {
  createMacrotaskScheduler,
  createTimerScheduler,
  createWasmRuntimePollPacing,
} from './scheduling.js'

export const createWasiDeferredBrowserBinding = (
  wasiFilename: string,
  // Fed by `napi.wasm.threadlessInitialMemory ?? napi.wasm.initialMemory`.
  // 64 MiB leaves headroom for JS/runtime state under workerd's 128 MiB
  // isolate limit. The regular Node/browser loaders retain their historical
  // 4,000-page default.
  initialMemory = 1024,
  maximumMemory = 65536,
  buffer = false,
  // Deferred loaders are only emitted for non-threaded flavors, so the
  // default matches the only flavor `napi build` generates one for.
  platformArchABI = 'wasm32-wasip1',
  asyncRuntime = false,
) => {
  const bufferImport = buffer ? `import { Buffer } from 'buffer'` : ''
  // This flavor creates N independent instances per realm, each with its own
  // emnapi context and its own `napiModule.exports`, so it uses the
  // per-instance helpers rather than `installCurrentThreadHosts`: those return
  // exact, idempotent disposers with no realm-global dedup, roll themselves
  // back on a setup failure, and degrade to a no-op disposer when the realm has
  // no `setTimeout`/`clearTimeout`.
  // The `/workerd` subpath, not the barrel: the barrel's `index.cjs` also
  // requires `current-thread-hosts.cjs`, whose realm-global registry and Node
  // timer-handle bookkeeping this flavor never executes, and a CJS barrel is
  // not tree-shakeable out of a worker bundle.
  const asyncRuntimeImport = asyncRuntime
    ? `import {
  registerWorkerdCurrentThreadTaskHost as __registerWorkerdCurrentThreadTaskHost,
  registerWorkerdTimerHost as __registerWorkerdTimerHost,
} from '@napi-rs/async-runtime/workerd'
`
    : ''
  const loaderHeader = `import {
  emnapiAsyncWorkPlugin as __emnapiAsyncWorkPlugin,
  emnapiTSFNPlugin as __emnapiTSFNPlugin,
  instantiateNapiModule as __emnapiInstantiateNapiModule,
  WASI as __WASI,
} from '@napi-rs/wasm-runtime'
import { createContext as __emnapiCreateContext } from '@emnapi/runtime'
${asyncRuntimeImport}\
${bufferImport}
${DEFERRED_MEMORY_PREAMBLE(initialMemory, maximumMemory)}
export const __napiBindingTarget = '${platformArchABI}'
${BINDING_TARGET_STAMP_HELPER}
`

  // The fragments share one module scope; each starts and ends with a newline.
  return [
    loaderHeader,
    createModuleResolver(wasiFilename),
    emnapiContextDestroyWrapper,
    supportsContextAutoDestroyOptionHelper,
    DEFERRED_CONTEXT_HELPERS,
    createMacrotaskScheduler('deferred'),
    DEFERRED_SETTLEMENT_DRAIN,
    createTimerScheduler('deferred'),
    createWasmRuntimePollPacing('deferred'),
    DEFERRED_RUNTIME_WORK_POLL,
    DEFERRED_ASYNC_WORK_DRAIN,
    createManagedContexts(asyncRuntime),
    createInstanceFactory(buffer, asyncRuntime),
    DEFERRED_SINGLETON,
  ].join('')
}

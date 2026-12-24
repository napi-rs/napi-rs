import { ASYNC_RUNTIME_DEFERRED_IMPORT } from '../async-runtime-imports.js'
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
  {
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
  }: {
    initialMemory?: number
    maximumMemory?: number
    buffer?: boolean
    platformArchABI?: string
    asyncRuntime?: boolean
  } = {},
) => {
  const bufferImport = buffer ? `import { Buffer } from 'buffer'` : ''
  const asyncRuntimeImport = asyncRuntime ? ASYNC_RUNTIME_DEFERRED_IMPORT : ''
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

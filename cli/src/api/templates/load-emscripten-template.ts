import {
  assertBindingTargetIdentFree,
  BINDING_TARGET_STAMP_HELPER,
  NAPI_BINDING_TARGET_EXPORT,
  NAPI_BINDING_TARGET_STAMP_FN,
} from './binding-target.js'

const ASYNC_RUNTIME_BOOTSTRAP_IMPORT = `import { installCurrentThreadHosts as __installCurrentThreadHosts } from '@napi-rs/async-runtime'\n`

// Deferred loaders create N instances per realm, so they use the per-instance
// workerd hosts (no realm-global dedup), like the WASI deferred loader.
const ASYNC_RUNTIME_DEFERRED_IMPORT = `import {
  registerWorkerdCurrentThreadTaskHost as __registerWorkerdCurrentThreadTaskHost,
  registerWorkerdTimerHost as __registerWorkerdTimerHost,
} from '@napi-rs/async-runtime/workerd'
`

/**
 * Module-scope names of the eager loaders. Each ident becomes an
 * `export const`, so an addon export with one of these names would make the
 * loader a SyntaxError.
 */
const EMSCRIPTEN_LOADER_RESERVED_IDENTS = [
  NAPI_BINDING_TARGET_STAMP_FN,
  '__EmnapiContext',
  '__installCurrentThreadHosts',
  '__createEmscriptenModule',
  '__readFileSync',
  '__EMSCRIPTEN_POLL_INTERVAL_MS',
  '__emnapiContextOptions',
  '__scheduleTimer',
  '__reportHostDisposalError',
  '__drainEmscriptenWasmExports',
  '__instantiateWasmSource',
  '__loadEmscriptenModule',
  '__wasmBytes',
  '__wasmUrl',
  '__emnapiContext',
  '__disposed',
  '__disposePromise',
  '__currentThreadHostsDisposer',
  '__disposeCurrentThreadHosts',
  '__emscriptenModule',
  '__napiExports',
  '__napiModule',
  '__napiDispose',
]

// Replaces `emSetImmediate` when the glue found no `setImmediate` and no
// window, and in workerd. One channel serves every call; each message runs the
// oldest pending callback. The port listens only while a callback is pending,
// so an idle channel does not keep a host such as Deno alive.
const EMSCRIPTEN_SET_IMMEDIATE_FALLBACK = `if (!emSetImmediate || globalThis.navigator?.userAgent === 'Cloudflare-Workers') {
  const __siPending = new Map()
  let __siNextId = 1
  if (typeof MessageChannel === 'function') {
    const __siChannel = new MessageChannel()
    const __siListen = (on) => {
      __siChannel.port1.onmessage = on ? __siRun : null
    }
    const __siRun = () => {
      for (const [id, func] of __siPending) {
        __siPending.delete(id)
        if (__siPending.size === 0) __siListen(false)
        func()
        return
      }
    }
    emSetImmediate = (func) => {
      const id = __siNextId++
      if (__siPending.size === 0) __siListen(true)
      __siPending.set(id, func)
      __siChannel.port2.postMessage(0)
      return id
    }
    if (typeof emClearImmediate !== 'undefined') {
      emClearImmediate = (id) => {
        if (!__siPending.delete(id)) return false
        if (__siPending.size === 0) __siListen(false)
        return true
      }
    }
  } else {
    emSetImmediate = (func) => {
      const id = __siNextId++
      __siPending.set(id, setTimeout(() => {
        __siPending.delete(id)
        func()
      }, 0))
      return id
    }
    if (typeof emClearImmediate !== 'undefined') {
      emClearImmediate = (id) => {
        const handle = __siPending.get(id)
        if (handle === undefined) return false
        __siPending.delete(id)
        clearTimeout(handle)
        return true
      }
    }
  }
}`

/** Reject addon exports that clash with the Emscripten loader's own names. */
export function assertEmscriptenLoaderIdentsFree(idents: string[]): void {
  assertBindingTargetIdentFree(idents)
  const clash = idents.find((ident) =>
    EMSCRIPTEN_LOADER_RESERVED_IDENTS.includes(ident),
  )
  if (clash !== undefined) {
    throw new Error(
      `\`${clash}\` is reserved by the generated Emscripten binding loader. Rename the napi export, e.g. #[napi(js_name = "...")].`,
    )
  }
}

function createEmscriptenCleanupHelper(): string {
  return `const __EMSCRIPTEN_POLL_INTERVAL_MS = 1

// workerd's \`setImmediate\` (with \`nodejs_compat\`) is a timer of about 0.2 ms,
// so emnapi's threadsafe-function and async-work turns use a MessageChannel there.
function __emnapiContextOptions() {
  if (
    globalThis.navigator?.userAgent !== 'Cloudflare-Workers' ||
    typeof globalThis.MessageChannel !== 'function'
  ) {
    return undefined
  }
  const queue = []
  const channel = new globalThis.MessageChannel()
  channel.port1.onmessage = () => queue.shift()?.()
  return {
    features: {
      setImmediate(callback, ...args) {
        queue.push(() => callback(...args))
        channel.port2.postMessage(0)
      },
    },
  }
}

function __scheduleTimer(fn, delayMs) {
  if (typeof globalThis.setTimeout === 'function') {
    return globalThis.setTimeout(fn, delayMs)
  }
  return Promise.resolve().then(fn)
}

function __reportHostDisposalError(error) {
  try {
    const consoleHost = globalThis.console
    if (consoleHost && typeof consoleHost.error === 'function') {
      consoleHost.error(error)
    }
  } catch {}
}

// Release builds minify wasm export names, but Emscripten still sets
// \`Module._<name>\` for every exported symbol, so read that first.
async function __drainEmscriptenWasmExports(emscriptenModule) {
  if (!emscriptenModule) {
    return
  }
  const hook = (name) =>
    emscriptenModule['_' + name] ??
    (emscriptenModule.wasmExports && emscriptenModule.wasmExports[name])
  const readCount = (fn) => {
    if (typeof fn !== 'function') {
      return 0
    }
    try {
      return fn()
    } catch (error) {
      if (error instanceof globalThis.WebAssembly.RuntimeError) {
        return 0
      }
      throw error
    }
  }
  const pendingAsyncWork = hook('napi_wasm_async_work_pending')
  const cancelAsyncWork = hook('napi_wasm_cancel_pending_async_work')
  const drainAsyncWork = async () => {
    if (readCount(pendingAsyncWork) > 0) {
      if (typeof cancelAsyncWork === 'function') {
        try {
          cancelAsyncWork()
        } catch {}
      }
      while (readCount(pendingAsyncWork) > 0) {
        await new Promise((resolve) => __scheduleTimer(resolve, __EMSCRIPTEN_POLL_INTERVAL_MS))
      }
    }
  }
  await drainAsyncWork()
  const prepareBegin = hook('napi_prepare_wasm_env_cleanup_begin')
  const prepareFinish = hook('napi_prepare_wasm_env_cleanup_finish')
  const prepareCleanup = hook('napi_prepare_wasm_env_cleanup')
  const runtimeWorkPending = hook('napi_wasm_runtime_work_pending')
  if (typeof prepareBegin === 'function' && typeof prepareFinish === 'function') {
    try {
      const needsTurn = prepareBegin()
      if (needsTurn) {
        if (typeof runtimeWorkPending === 'function') {
          while (readCount(runtimeWorkPending) !== 0) {
            await new Promise((resolve) => __scheduleTimer(resolve, 0))
          }
        } else {
          await new Promise((resolve) => __scheduleTimer(resolve, 0))
        }
      }
      prepareFinish()
    } catch (error) {
      if (!(error instanceof globalThis.WebAssembly.RuntimeError)) {
        throw error
      }
    }
  } else if (typeof prepareCleanup === 'function') {
    try {
      prepareCleanup()
    } catch (error) {
      if (!(error instanceof globalThis.WebAssembly.RuntimeError)) {
        throw error
      }
    }
  }
  const pendingCleanup = hook('napi_wasm_env_cleanup_pending')
  // Re-drain async work as well as deferred cleanup in case a JS callback
  // running during the disposal yield queued additional work.
  while (readCount(pendingAsyncWork) > 0 || readCount(pendingCleanup) > 0) {
    if (readCount(pendingAsyncWork) > 0) {
      await drainAsyncWork()
    }
    if (readCount(pendingCleanup) > 0) {
      await new Promise((resolve) => __scheduleTimer(resolve, __EMSCRIPTEN_POLL_INTERVAL_MS))
    }
  }
}

function __instantiateWasmSource(wasmSource, imports) {
  if (wasmSource instanceof WebAssembly.Module) {
    return WebAssembly.instantiate(wasmSource, imports).then((instance) => ({
      instance,
      module: wasmSource,
    }))
  }
  return WebAssembly.instantiate(wasmSource, imports)
}

async function __loadEmscriptenModule(
  factory,
  instantiateWasm,
  moduleOverrides,
) {
  let rejectWasm
  const wasmFailed = new Promise((_, reject) => {
    rejectWasm = reject
  })
  const overrides = moduleOverrides ? { ...moduleOverrides } : {}
  if (!overrides.instantiateWasm) {
    overrides.instantiateWasm = (imports, receiveInstance) => {
      Promise.resolve()
        .then(() => instantiateWasm(imports))
        .then(
          (result) => {
            receiveInstance(result.instance, result.module)
          },
          (error) => {
            rejectWasm(error)
          },
        )
      return {}
    }
  }
  return Promise.race([factory(overrides), wasmFailed])
}
`
}

/**
 * Patch the generated Emscripten ES6 glue module so it works cleanly across
 * Node.js, browsers, bundlers, and serverless runtimes such as Cloudflare
 * Workers (`workerd`) with or without `nodejs_compat` / `new_module_registry`.
 */
export function patchEmscriptenGlueJs(
  source: string,
  originalWasmFileName: string,
  targetWasmFileName: string,
  warn: (message: string) => void = () => {},
): string {
  let patched = source
    .replace(
      /createRequire\(\s*import\.meta\.url\s*\)/,
      "createRequire(import.meta.url || 'file:///')",
    )
    .replace(
      /var _scriptName\s*=\s*import\.meta\.url\b/,
      "var _scriptName = import.meta.url || ''",
    )

  // Emscripten's browser setImmediate fallback registers a capturing
  // `addEventListener('message', ..., true)` + `postMessage('*', ...)` which
  // only works on Window globals and throws in ServiceWorker/workerd
  // runtimes when `setImmediate` is absent (e.g. without `nodejs_compat`).
  // Scope the postMessage path to `globalThis.window` and fall back to a
  // `MessageChannel` (or `setTimeout(..., 0)` without one), so
  // `emscripten_set_immediate` works everywhere. Browsers clamp nested
  // `setTimeout(..., 0)` calls to 4 ms, and workerd's `setImmediate` (with
  // `nodejs_compat`) is a timer of about 0.2 ms, while a `MessageChannel`
  // hop takes microseconds, so workerd uses the channel too.
  // The glue only has this code when `emscripten_set_immediate` is linked.
  if (patched.includes('setImmediateWrapped')) {
    const setImmediatePatches: Array<[RegExp, string]> = [
      [
        /\}\s*else if\s*\(\s*globalThis\.addEventListener\s*\)\s*\{/,
        '} else if (globalThis.window && globalThis.addEventListener) {',
      ],
      [
        /setImmediateWrapped\.pending\s*=\s*new Map(?:\(\))?/,
        // `emClearImmediate` may be removed by JSDCE when unused, so guard it.
        EMSCRIPTEN_SET_IMMEDIATE_FALLBACK +
          '\nsetImmediateWrapped.pending = new Map()',
      ],
    ]
    for (const [pattern, replacement] of setImmediatePatches) {
      if (pattern.test(patched)) {
        patched = patched.replace(pattern, replacement)
      } else {
        warn(
          `Emscripten glue patch anchor ${pattern} not found; emscripten_set_immediate may fail in runtimes without setImmediate (e.g. workerd without nodejs_compat). The emcc output format may have changed.`,
        )
      }
    }
  }

  if (originalWasmFileName !== targetWasmFileName) {
    patched = patched
      .replaceAll(`'${originalWasmFileName}'`, `'${targetWasmFileName}'`)
      .replaceAll(`"${originalWasmFileName}"`, `"${targetWasmFileName}"`)
  }
  return patched
}

function createEmscriptenEagerBinding(options: {
  wasmFileStem: string
  idents: string[]
  platformArchABI: string
  asyncRuntime: boolean
  extraImports: string
  wasmSetup: string
  instantiateExpr: string
}): string {
  const {
    wasmFileStem,
    idents,
    platformArchABI,
    asyncRuntime,
    extraImports,
    wasmSetup,
    instantiateExpr,
  } = options
  assertEmscriptenLoaderIdentsFree(idents)
  const asyncRuntimeImport = asyncRuntime ? ASYNC_RUNTIME_BOOTSTRAP_IMPORT : ''
  const asyncRuntimeState = asyncRuntime
    ? `let __currentThreadHostsDisposer

// Never throws: a host unregister failure must not skip Context.destroy().
function __disposeCurrentThreadHosts() {
  const dispose = __currentThreadHostsDisposer
  if (dispose === undefined) {
    return
  }
  __currentThreadHostsDisposer = undefined
  try {
    dispose()
  } catch (error) {
    __reportHostDisposalError(error)
  }
}
`
    : ''
  const installAsyncRuntime = asyncRuntime
    ? `  __currentThreadHostsDisposer = __installCurrentThreadHosts(__napiExports)\n`
    : ''
  const disposeAsyncRuntime = (indent: string) =>
    asyncRuntime ? `${indent}__disposeCurrentThreadHosts()\n` : ''
  const namedExports = idents
    .map((ident) => `export const ${ident} = __napiExports.${ident}`)
    .join('\n')

  return `/* eslint-disable */
/* prettier-ignore */
/* auto-generated by NAPI-RS */

${extraImports}import { Context as __EmnapiContext } from '@emnapi/runtime'
${asyncRuntimeImport}import __createEmscriptenModule from './${wasmFileStem}.mjs'

${BINDING_TARGET_STAMP_HELPER}
${createEmscriptenCleanupHelper()}
${wasmSetup}
const __emnapiContext = new __EmnapiContext(__emnapiContextOptions())
let __disposed = false
let __disposePromise
${asyncRuntimeState}let __emscriptenModule
let __napiExports
try {
  __emscriptenModule = await __loadEmscriptenModule(
    __createEmscriptenModule,
    ${instantiateExpr},
  )
  __napiExports = __emscriptenModule.emnapiInit({
    context: __emnapiContext,
  })
${installAsyncRuntime}  ${NAPI_BINDING_TARGET_STAMP_FN}(__napiExports, '${platformArchABI}')
} catch (error) {
${disposeAsyncRuntime('  ')}  try {
    __emnapiContext.destroy()
  } catch {}
  throw error
}

export const ${NAPI_BINDING_TARGET_EXPORT} = '${platformArchABI}'
export const __napiModule = __emscriptenModule
export async function __napiDispose() {
  if (__disposed) {
    return
  }
  if (__disposePromise) {
    return __disposePromise
  }
  __disposePromise = (async () => {
    try {
      await __drainEmscriptenWasmExports(__emscriptenModule)
    } finally {
${disposeAsyncRuntime('      ')}      __emnapiContext.destroy()
      __disposed = true
    }
  })()
  return __disposePromise
}
export default __napiExports
${namedExports ? `${namedExports}\n` : ''}`
}

export function createEmscriptenNodeBinding(
  wasmFileStem: string,
  idents: string[],
  platformArchABI = 'wasm32-emscripten',
  asyncRuntime = false,
): string {
  return createEmscriptenEagerBinding({
    wasmFileStem,
    idents,
    platformArchABI,
    asyncRuntime,
    extraImports: "import { readFileSync as __readFileSync } from 'node:fs'\n",
    wasmSetup: `const __wasmBytes = __readFileSync(new URL('./${wasmFileStem}.wasm', import.meta.url))`,
    instantiateExpr: `(imports) => WebAssembly.instantiate(__wasmBytes, imports)`,
  })
}

export function createEmscriptenBrowserBinding(
  wasmFileStem: string,
  idents: string[],
  platformArchABI = 'wasm32-emscripten',
  asyncRuntime = false,
): string {
  return createEmscriptenEagerBinding({
    wasmFileStem,
    idents,
    platformArchABI,
    asyncRuntime,
    extraImports: '',
    wasmSetup: `const __wasmUrl = new URL('./${wasmFileStem}.wasm', import.meta.url)`,
    instantiateExpr: `async (imports) => {
    const response = await fetch(__wasmUrl)
    if (!response.ok) {
      throw new Error(
        'Failed to fetch Emscripten module ' +
          __wasmUrl.href +
          ': ' +
          response.status +
          ' ' +
          (response.statusText || 'Unknown Status'),
      )
    }
    if (typeof WebAssembly.instantiateStreaming !== 'function') {
      return WebAssembly.instantiate(await response.arrayBuffer(), imports)
    }
    const fallback = response.clone()
    try {
      return await WebAssembly.instantiateStreaming(response, imports)
    } catch (error) {
      // Only a wrong Content-Type (TypeError) falls back to bytes.
      if (!(error instanceof TypeError)) {
        throw error
      }
      return WebAssembly.instantiate(await fallback.arrayBuffer(), imports)
    }
  }`,
  })
}

export function createEmscriptenDeferredBinding(
  wasmFileStem: string,
  platformArchABI = 'wasm32-emscripten',
  asyncRuntime = false,
): string {
  const asyncRuntimeImport = asyncRuntime ? ASYNC_RUNTIME_DEFERRED_IMPORT : ''
  const instanceHostState = asyncRuntime
    ? `  let disposeInstanceHosts
  // Never throws, so Context.destroy() always runs.
  const disposeHosts = () => {
    const dispose = disposeInstanceHosts
    if (dispose === undefined) {
      return
    }
    disposeInstanceHosts = undefined
    dispose()
  }
`
    : ''
  const installAsyncRuntime = asyncRuntime
    ? `    const disposeTaskHost = __registerWorkerdCurrentThreadTaskHost(exports)
    try {
      const disposeTimerHost = __registerWorkerdTimerHost(exports)
      disposeInstanceHosts = () => {
        try {
          disposeTimerHost()
        } catch (error) {
          __reportHostDisposalError(error)
        }
        try {
          disposeTaskHost()
        } catch (error) {
          __reportHostDisposalError(error)
        }
      }
    } catch (error) {
      try {
        disposeTaskHost()
      } catch (cleanupError) {
        __reportHostDisposalError(cleanupError)
      }
      throw error
    }
`
    : ''
  const disposeAsyncRuntime = (indent: string) =>
    asyncRuntime ? `${indent}disposeHosts()\n` : ''

  return `/* eslint-disable */
/* prettier-ignore */
/* auto-generated by NAPI-RS */

import { Context as __EmnapiContext } from '@emnapi/runtime'
${asyncRuntimeImport}import __createEmscriptenModule from './${wasmFileStem}.mjs'

${BINDING_TARGET_STAMP_HELPER}
${createEmscriptenCleanupHelper()}
export const ${NAPI_BINDING_TARGET_EXPORT} = '${platformArchABI}'

/**
 * Create an independent, isolated Emscripten N-API instance from a compiled
 * \`WebAssembly.Module\` or \`BufferSource\`.
 */
export async function createInstance(wasmSource, moduleOverrides) {
  if (wasmSource == null) {
    throw new TypeError(
      'createInstance(wasmSource) requires a WebAssembly.Module or BufferSource',
    )
  }
  const emnapiContext = new __EmnapiContext(__emnapiContextOptions())
${instanceHostState}  let emscriptenModule
  let disposed = false
  let disposePromise

  try {
    emscriptenModule = await __loadEmscriptenModule(
      __createEmscriptenModule,
      (imports) => __instantiateWasmSource(wasmSource, imports),
      moduleOverrides,
    )
    const exports = emscriptenModule.emnapiInit({
      context: emnapiContext,
    })
${installAsyncRuntime}    ${NAPI_BINDING_TARGET_STAMP_FN}(exports, '${platformArchABI}')

    const disposeInstance = async () => {
      if (disposed) {
        return
      }
      if (disposePromise) {
        return disposePromise
      }
      disposePromise = (async () => {
        try {
          await __drainEmscriptenWasmExports(emscriptenModule)
        } finally {
${disposeAsyncRuntime('          ')}          emnapiContext.destroy()
          disposed = true
        }
      })()
      return disposePromise
    }

    return {
      exports,
      emscriptenModule,
      dispose: disposeInstance,
    }
  } catch (error) {
${disposeAsyncRuntime('    ')}    try {
      emnapiContext.destroy()
    } catch {}
    throw error
  }
}

let __singletonInstance
let __singletonPromise

/**
 * Instantiate (or return the active singleton) Emscripten N-API binding from a
 * compiled \`WebAssembly.Module\` or \`BufferSource\`.
 *
 * Suitable for Cloudflare Workers (\`workerd\`) and other runtimes where
 * WebAssembly compilation is static (\`import wasmModule from '.../wasm.wasm'\`).
 */
export function instantiate(wasmSource, moduleOverrides) {
  if (__singletonInstance) {
    return Promise.resolve(__singletonInstance.exports)
  }
  if (__singletonPromise) {
    return __singletonPromise
  }
  // Defer createInstance to a microtask so __singletonPromise is recorded
  // before any getter on moduleOverrides can invoke dispose().
  const currentPromise = Promise.resolve()
    .then(() => createInstance(wasmSource, moduleOverrides))
    .then(
      async (instance) => {
        if (__singletonPromise !== currentPromise) {
          await instance.dispose()
          throw new Error(
            'Emscripten binding was disposed during instantiation',
          )
        }
        __singletonInstance = instance
        return instance.exports
      },
      (error) => {
        if (__singletonPromise === currentPromise) {
          __singletonPromise = undefined
        }
        throw error
      },
    )
  __singletonPromise = currentPromise
  return currentPromise
}

/**
 * Dispose the active singleton instance created by \`instantiate()\`.
 * Subsequent calls to \`instantiate()\` will create a fresh instance.
 */
export async function dispose() {
  const pending = __singletonPromise
  const instance = __singletonInstance
  __singletonInstance = undefined
  __singletonPromise = undefined
  if (instance) {
    await instance.dispose()
    return
  }
  if (pending) {
    try {
      await pending
    } catch {}
  }
}
`
}

export function appendEmscriptenLoaderDeclarations(
  typeDef: string,
  selfSpecifier: string,
): string {
  const declarations: string[] = []
  if (!/\bdeclare\s+(?:const|let|var)\s+__napiModule\b/.test(typeDef)) {
    declarations.push(
      'export declare const __napiModule: Record<string, unknown>',
    )
  }
  if (!/\bdeclare\s+function\s+__napiDispose\b/.test(typeDef)) {
    declarations.push('export declare function __napiDispose(): Promise<void>')
  }
  // The loader's default export is the addon exports object.
  if (!/^\s*export\s+(?:default\b|\{[^}]*\bdefault\b)/m.test(typeDef)) {
    declarations.push(
      `declare const __napiDefault: Omit<typeof import('${selfSpecifier}'), '__napiModule' | '__napiDispose' | 'default'>`,
      'export default __napiDefault',
    )
  }
  if (declarations.length === 0) {
    return typeDef
  }
  const separator = typeDef.endsWith('\n') ? '' : '\n'
  return `${typeDef}${separator}${declarations.join('\n')}\n`
}

export function createEmscriptenDeferredBindingTypeDef(
  bindingEntrySpecifier: string,
  enableTypeDef: boolean,
  platformArchABI = 'wasm32-emscripten',
): string {
  const addonExportsType = enableTypeDef
    ? `Omit<typeof import('${bindingEntrySpecifier}'), '__napiModule' | '__napiDispose' | '${NAPI_BINDING_TARGET_EXPORT}'> & { readonly ${NAPI_BINDING_TARGET_EXPORT}?: '${platformArchABI}' }`
    : `Record<string, unknown> & { readonly ${NAPI_BINDING_TARGET_EXPORT}?: '${platformArchABI}' }`
  return `/* auto-generated by NAPI-RS */
/* eslint-disable */

export declare const ${NAPI_BINDING_TARGET_EXPORT}: '${platformArchABI}'

export type EmscriptenWasmSource = WebAssembly.Module | BufferSource

export type EmscriptenAddonExports = ${addonExportsType}

export interface EmscriptenInstance {
  readonly exports: EmscriptenAddonExports
  readonly emscriptenModule: Record<string, unknown>
  dispose(): Promise<void>
}

export declare function createInstance(
  wasmSource: EmscriptenWasmSource,
  moduleOverrides?: Record<string, unknown>,
): Promise<EmscriptenInstance>

export declare function instantiate(
  wasmSource: EmscriptenWasmSource,
  moduleOverrides?: Record<string, unknown>,
): Promise<EmscriptenAddonExports>

export declare function dispose(): Promise<void>
`
}

export function createEmscriptenBrowserEntry(
  packageName: string,
  platformArchABI: string,
): string {
  const packageSpecifier = `${packageName}-${platformArchABI}`
  return `/* auto-generated by NAPI-RS */
/* eslint-disable */

export * from '${packageSpecifier}'
export { default } from '${packageSpecifier}'
`
}

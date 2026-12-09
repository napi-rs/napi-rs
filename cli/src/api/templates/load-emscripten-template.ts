import {
  assertBindingTargetIdentFree,
  BINDING_TARGET_STAMP_HELPER,
  NAPI_BINDING_TARGET_EXPORT,
  NAPI_BINDING_TARGET_STAMP_FN,
} from './binding-target.js'

const ASYNC_RUNTIME_BOOTSTRAP_IMPORT = `import { installAsyncRuntimeHosts as __installAsyncRuntimeHosts } from '@napi-rs/async-runtime'\n`

function createEmscriptenCleanupHelper(): string {
  return `const __EMSCRIPTEN_POLL_INTERVAL_MS = 1

function __scheduleTimer(fn, delayMs) {
  if (typeof globalThis.setTimeout === 'function') {
    return globalThis.setTimeout(fn, delayMs)
  }
  return Promise.resolve().then(fn)
}

async function __drainEmscriptenWasmExports(wasmExports) {
  if (!wasmExports) {
    return
  }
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
  const pendingAsyncWork = wasmExports.napi_wasm_async_work_pending
  const cancelAsyncWork = wasmExports.napi_wasm_cancel_pending_async_work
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
  const prepareBegin = wasmExports.napi_prepare_wasm_env_cleanup_begin
  const prepareFinish = wasmExports.napi_prepare_wasm_env_cleanup_finish
  const prepareCleanup = wasmExports.napi_prepare_wasm_env_cleanup
  const runtimeWorkPending = wasmExports.napi_wasm_runtime_work_pending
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
  const pendingCleanup = wasmExports.napi_wasm_env_cleanup_pending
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
    // Emscripten's NODEFS.staticInit() reads legacy `process.binding('constants')['fs']`,
    // which throws in Node.js-compatible runtimes (e.g. workerd nodejs_compat)
    // that expose `fs.constants` without `process.binding`.
    .replace(
      /process\.binding\((['"])constants\1\)\[\1fs\1\]/,
      "(fs.constants || process.binding('constants')['fs'])",
    )
    // Emscripten's browser setImmediate fallback registers a capturing
    // `addEventListener('message', ..., true)` + `postMessage('*', ...)` which
    // only works on Window globals and throws in ServiceWorker/workerd
    // runtimes when `setImmediate` is absent (e.g. without `nodejs_compat`).
    // Scope the postMessage path to `globalThis.window` and fall back to
    // `setTimeout(..., 0)` so `emscripten_set_immediate` works everywhere.
    .replace(
      /\}\s*else if\s*\(\s*globalThis\.addEventListener\s*\)\s*\{/,
      '} else if (globalThis.window && globalThis.addEventListener) {',
    )
    .replace(
      /setImmediateWrapped\.pending\s*=\s*new Map(?:\(\))?/,
      'if (!emSetImmediate) { const __stPending = new Map(); let __stNextId = 1; emSetImmediate = (func) => { const id = __stNextId++; __stPending.set(id, setTimeout(() => { __stPending.delete(id); func(); }, 0)); return id; }; emClearImmediate = (id) => { const h = __stPending.get(id); if (h === undefined) return false; __stPending.delete(id); clearTimeout(h); return true; }; }\nsetImmediateWrapped.pending = new Map()',
    )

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
  assertBindingTargetIdentFree(idents)
  const asyncRuntimeImport = asyncRuntime ? ASYNC_RUNTIME_BOOTSTRAP_IMPORT : ''
  const installAsyncRuntime = asyncRuntime
    ? `  __asyncRuntimeHandle = __installAsyncRuntimeHosts(__napiExports)\n`
    : ''
  const disposeAsyncRuntime = asyncRuntime
    ? `  if (__asyncRuntimeHandle) {\n    __asyncRuntimeHandle.dispose()\n    __asyncRuntimeHandle = undefined\n  }\n`
    : ''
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
const __emnapiContext = new __EmnapiContext()
let __disposed = false
let __disposePromise
${asyncRuntime ? 'let __asyncRuntimeHandle\n' : ''}let __emscriptenModule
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
${disposeAsyncRuntime}  try {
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
      await __drainEmscriptenWasmExports(__emscriptenModule.wasmExports)
    } finally {
${disposeAsyncRuntime}      __emnapiContext.destroy()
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
    extraImports: "import { readFileSync } from 'node:fs'\n",
    wasmSetup: `const __wasmBytes = readFileSync(new URL('./${wasmFileStem}.wasm', import.meta.url))`,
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
    instantiateExpr: `(imports) => {
    const responsePromise = fetch(__wasmUrl)
    return typeof WebAssembly.instantiateStreaming === 'function'
      ? WebAssembly.instantiateStreaming(responsePromise, imports).catch(
          async () =>
            WebAssembly.instantiate(
              await (await fetch(__wasmUrl)).arrayBuffer(),
              imports,
            ),
        )
      : responsePromise
          .then((response) => response.arrayBuffer())
          .then((bytes) => WebAssembly.instantiate(bytes, imports))
  }`,
  })
}

export function createEmscriptenDeferredBinding(
  wasmFileStem: string,
  platformArchABI = 'wasm32-emscripten',
  asyncRuntime = false,
): string {
  const asyncRuntimeImport = asyncRuntime ? ASYNC_RUNTIME_BOOTSTRAP_IMPORT : ''
  const installAsyncRuntime = asyncRuntime
    ? `    asyncRuntimeHandle = __installAsyncRuntimeHosts(exports)\n`
    : ''
  const disposeAsyncRuntime = asyncRuntime
    ? `        if (asyncRuntimeHandle) {\n          asyncRuntimeHandle.dispose()\n          asyncRuntimeHandle = undefined\n        }\n`
    : ''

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
  const emnapiContext = new __EmnapiContext()
  let asyncRuntimeHandle
  let emscriptenModule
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
          await __drainEmscriptenWasmExports(emscriptenModule.wasmExports)
        } finally {
${disposeAsyncRuntime}          emnapiContext.destroy()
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
${disposeAsyncRuntime}    try {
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

export function appendEmscriptenLoaderDeclarations(typeDef: string): string {
  const declarations: string[] = []
  if (!/\bdeclare\s+(?:const|let|var)\s+__napiModule\b/.test(typeDef)) {
    declarations.push(
      'export declare const __napiModule: Record<string, unknown>',
    )
  }
  if (!/\bdeclare\s+function\s+__napiDispose\b/.test(typeDef)) {
    declarations.push('export declare function __napiDispose(): Promise<void>')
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
  idents: string[],
): string {
  const namedExports = idents
    .map((ident) => `export const ${ident} = __binding.${ident}`)
    .join('\n')
  return `/* auto-generated by NAPI-RS */
/* eslint-disable */

import __binding from '${packageName}-${platformArchABI}'

export const ${NAPI_BINDING_TARGET_EXPORT} = '${platformArchABI}'
export default __binding
${namedExports ? `${namedExports}\n` : ''}`
}

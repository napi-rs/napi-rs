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
 * The eager loaders' own export names. Addon exports are exported through
 * aliases, so they never shadow a name the loader uses, such as `URL`.
 */
const EMSCRIPTEN_LOADER_RESERVED_EXPORTS = [
  '__napiModule',
  '__napiDispose',
  'default',
  // The declaration file's name for the default export.
  '__napiDefault',
]

// Replaces `emSetImmediate` when the host has no `setImmediate`, and in
// workerd. One channel serves every call; each message runs the oldest pending
// callback. The port listens only while a callback is pending, so an idle
// channel does not keep a host such as Deno alive. The glue declares
// `emClearImmediate` only when something clears an immediate, so declare it
// here too; a repeated `var` changes nothing.
const EMSCRIPTEN_SET_IMMEDIATE_FALLBACK = `var emClearImmediate
if (!emSetImmediate || globalThis.navigator?.userAgent === 'Cloudflare-Workers') {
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
    emClearImmediate = (id) => {
      if (!__siPending.delete(id)) return false
      if (__siPending.size === 0) __siListen(false)
      return true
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
    emClearImmediate = (id) => {
      const handle = __siPending.get(id)
      if (handle === undefined) return false
      __siPending.delete(id)
      clearTimeout(handle)
      return true
    }
  }
}`

export function assertEmscriptenLoaderIdentsFree(idents: string[]): void {
  assertBindingTargetIdentFree(idents)
  const clash = idents.find((ident) =>
    EMSCRIPTEN_LOADER_RESERVED_EXPORTS.includes(ident),
  )
  if (clash !== undefined) {
    throw new Error(
      `\`${clash}\` is reserved by the generated Emscripten binding loader. Rename the napi export, e.g. #[napi(js_name = "...")].`,
    )
  }
}

const EMSCRIPTEN_LOADER_HELPERS = `const __EMSCRIPTEN_POLL_INTERVAL_MS = 1

// emnapi runs threadsafe-function and async-work turns through \`setImmediate\`.
// Where the glue's immediates use a channel (see \`patchEmscriptenGlueJs\`),
// emnapi gets one channel per instance too: without one, it opens a channel
// per call.
function __emnapiContextOptions() {
  if (
    (typeof globalThis.setImmediate === 'function' &&
      globalThis.navigator?.userAgent !== 'Cloudflare-Workers') ||
    typeof globalThis.MessageChannel !== 'function'
  ) {
    return undefined
  }
  const queue = []
  const channel = new globalThis.MessageChannel()
  const run = () => {
    const callback = queue.shift()
    if (queue.length === 0) channel.port1.onmessage = null
    callback?.()
  }
  return {
    features: {
      setImmediate(callback, ...args) {
        if (queue.length === 0) channel.port1.onmessage = run
        queue.push(() => callback(...args))
        channel.port2.postMessage(0)
      },
    },
  }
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
// \`Module._<name>\` for every exported symbol.
async function __drainEmscriptenWasmExports(emscriptenModule) {
  // A trapped instance never runs again, so it has nothing left to drain.
  let trapped = false
  const call = (name) => {
    if (trapped) {
      return 0
    }
    try {
      return emscriptenModule['_' + name]()
    } catch (error) {
      if (error instanceof globalThis.WebAssembly.RuntimeError) {
        trapped = true
        return 0
      }
      throw error
    }
  }
  const sleep = (delayMs) =>
    new Promise((resolve) => globalThis.setTimeout(resolve, delayMs))
  const drainAsyncWork = async () => {
    if (call('napi_wasm_async_work_pending') > 0) {
      call('napi_wasm_cancel_pending_async_work')
      while (call('napi_wasm_async_work_pending') > 0) {
        await sleep(__EMSCRIPTEN_POLL_INTERVAL_MS)
      }
    }
  }
  await drainAsyncWork()
  if (call('napi_prepare_wasm_env_cleanup_begin')) {
    while (call('napi_wasm_runtime_work_pending') > 0) {
      await sleep(__EMSCRIPTEN_POLL_INTERVAL_MS)
    }
  }
  call('napi_prepare_wasm_env_cleanup_finish')
  // A JS callback that ran during the waits above can queue more work. A count
  // that never reaches zero fails the disposal instead of holding it forever.
  for (
    let turn = 0;
    call('napi_wasm_async_work_pending') > 0 ||
    call('napi_wasm_env_cleanup_pending') > 0;
    turn++
  ) {
    if (turn === 128) {
      throw new Error(
        'Work was still pending after 128 turns when the addon was disposed',
      )
    }
    await drainAsyncWork()
    if (call('napi_wasm_env_cleanup_pending') > 0) {
      await sleep(__EMSCRIPTEN_POLL_INTERVAL_MS)
    }
  }
  return trapped
}

// emnapi destroys a context at \`beforeExit\`, but an \`exit\` listener can still
// call the addon, and emnapi frees the env once the context is destroyed.
// Node.js runs native cleanup hooks after the \`exit\` listeners, so the loaders
// suppress that destroy and destroy their live contexts in an \`exit\` listener
// added at \`beforeExit\`, which runs after the ones added before it. One
// listener serves every context: one per context makes Node.js warn past 10.
const __liveContexts = new Set()
function __destroyLiveContexts() {
  for (const context of __liveContexts) {
    try {
      context.destroy()
    } catch {}
  }
  __liveContexts.clear()
}
function __destroyLiveContextsAtExit() {
  globalThis.process.once('exit', __destroyLiveContexts)
}
function __setContextLive(context, live) {
  const process = globalThis.process
  if (typeof process?.once !== 'function') {
    return
  }
  if (live) {
    if (__liveContexts.size === 0) {
      process.once('beforeExit', __destroyLiveContextsAtExit)
    }
    __liveContexts.add(context)
  } else if (__liveContexts.delete(context) && __liveContexts.size === 0) {
    process.removeListener('beforeExit', __destroyLiveContextsAtExit)
    process.removeListener('exit', __destroyLiveContexts)
  }
}
function __createEmnapiContext() {
  const context = new __EmnapiContext(__emnapiContextOptions())
  context.suppressDestroy()
  __setContextLive(context, true)
  return context
}

// \`destroy()\` runs the cleanup hooks inside the instance, and a trapped
// instance must not run again. \`abort()\` (emnapi 2.0.0-beta.5+) runs none.
function __releaseEmnapiContext(context, trapped) {
  __setContextLive(context, false)
  if (!trapped) {
    context.destroy()
  } else if (typeof context.abort === 'function') {
    context.abort()
  } else {
    context.suppressDestroy?.()
  }
}

// Emscripten does not see an asynchronous instantiation failure, so a custom
// \`moduleOverrides.instantiateWasm\` reports one by returning a promise that
// rejects. A throw from \`receiveInstance\` fails the load too.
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
  const instantiate =
    overrides.instantiateWasm ??
    ((imports, receiveInstance) =>
      instantiateWasm(imports).then((result) => {
        receiveInstance(result.instance, result.module)
      }))
  overrides.instantiateWasm = (imports, receiveInstance) => {
    Promise.resolve()
      .then(() => instantiate(imports, receiveInstance))
      .catch(rejectWasm)
    return {}
  }
  const module = await Promise.race([factory(overrides), wasmFailed])
  // As on WASI, every \`#[napi]\` item exports a register function, called here.
  // An export keeps its crate in the link. A static constructor does not: the
  // link drops a crate that nothing calls, constructors included.
  for (const name of Object.keys(module)) {
    if (name.startsWith('___napi_register__')) {
      module[name]()
    }
  }
  return module
}
`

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

  // Without `setImmediate`, Emscripten's glue posts `message` events to a
  // capturing listener on the global. That throws outside a window (workerd
  // without `nodejs_compat`), and in a page the listener is never removed, so
  // it keeps every disposed instance alive. Turn that branch off and use a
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
        '} else if (false) {',
      ],
      [
        /setImmediateWrapped\.pending\s*=\s*new Map(?:\(\))?/,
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
  const namedExports = idents.length
    ? `${idents
        .map((ident, i) => `const __napiExport${i} = __napiExports.${ident}`)
        .join('\n')}
export {
${idents.map((ident, i) => `  __napiExport${i} as ${ident},`).join('\n')}
}`
    : ''

  return `/* eslint-disable */
/* prettier-ignore */
/* auto-generated by NAPI-RS */

${extraImports}import { Context as __EmnapiContext } from '@emnapi/runtime'
${asyncRuntimeImport}import __createEmscriptenModule from './${wasmFileStem}.mjs'

${BINDING_TARGET_STAMP_HELPER}
${EMSCRIPTEN_LOADER_HELPERS}
${wasmSetup}const __emnapiContext = __createEmnapiContext()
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
    __releaseEmnapiContext(
      __emnapiContext,
      error instanceof globalThis.WebAssembly.RuntimeError,
    )
  } catch {}
  throw error
}

export const ${NAPI_BINDING_TARGET_EXPORT} = '${platformArchABI}'
export const __napiModule = __emscriptenModule
export function __napiDispose() {
  __disposePromise ??= (async () => {
    let trapped = false
    try {
      trapped = await __drainEmscriptenWasmExports(__emscriptenModule)
    } finally {
${disposeAsyncRuntime('      ')}      __releaseEmnapiContext(__emnapiContext, trapped)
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
    wasmSetup: '',
    // Read inside, so the bytes are not kept after instantiation.
    instantiateExpr: `(imports) =>
      WebAssembly.instantiate(
        __readFileSync(new URL('./${wasmFileStem}.wasm', import.meta.url)),
        imports,
      )`,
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
    wasmSetup: `const __wasmUrl = new URL('./${wasmFileStem}.wasm', import.meta.url)\n`,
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
    // Streaming needs this exact Content-Type. Checking it here, instead of
    // keeping a clone of the response for a retry, does not buffer the body twice.
    if (
      typeof WebAssembly.instantiateStreaming === 'function' &&
      response.headers.get('Content-Type')?.trim().toLowerCase() ===
        'application/wasm'
    ) {
      return WebAssembly.instantiateStreaming(response, imports)
    }
    return WebAssembly.instantiate(await response.arrayBuffer(), imports)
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
${EMSCRIPTEN_LOADER_HELPERS}
// \`instantiate\` gives an Instance for a Module, also one from another realm,
// and \`{ instance, module }\` for bytes.
function __instantiateWasmSource(wasmSource, imports) {
  return WebAssembly.instantiate(wasmSource, imports).then((result) =>
    result.instance ? result : { instance: result, module: wasmSource },
  )
}

export const ${NAPI_BINDING_TARGET_EXPORT} = '${platformArchABI}'

/**
 * Create an independent, isolated Emscripten N-API instance from a compiled
 * \`WebAssembly.Module\` or \`BufferSource\`.
 */
export async function createInstance(wasmSource, moduleOverrides) {
  const emnapiContext = __createEmnapiContext()
${instanceHostState}  let emscriptenModule
  let disposePromise

  try {
    emscriptenModule = await __loadEmscriptenModule(
      __createEmscriptenModule,
      (imports) => __instantiateWasmSource(wasmSource, imports),
      moduleOverrides,
    )
    // Do not keep the bytes for the life of the instance.
    wasmSource = undefined
    const exports = emscriptenModule.emnapiInit({
      context: emnapiContext,
    })
${installAsyncRuntime}    ${NAPI_BINDING_TARGET_STAMP_FN}(exports, '${platformArchABI}')

    const disposeInstance = () => {
      disposePromise ??= (async () => {
        let trapped = false
        try {
          trapped = await __drainEmscriptenWasmExports(emscriptenModule)
        } finally {
${disposeAsyncRuntime('          ')}          __releaseEmnapiContext(emnapiContext, trapped)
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
      __releaseEmnapiContext(
        emnapiContext,
        error instanceof globalThis.WebAssembly.RuntimeError,
      )
    } catch {}
    throw error
  }
}

let __singletonInstance
let __singletonPromise
let __singletonDisposal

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
  const currentPromise = createInstance(wasmSource, moduleOverrides).then(
    async (instance) => {
      if (__singletonPromise !== currentPromise) {
        await instance.dispose()
        throw new Error('Emscripten binding was disposed during instantiation')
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
 * A call while a disposal runs waits for it.
 */
export async function dispose() {
  const pending = __singletonPromise
  const instance = __singletonInstance
  __singletonInstance = undefined
  __singletonPromise = undefined
  if (instance || pending) {
    const current = instance
      ? instance.dispose()
      : pending.then(
          () => {},
          () => {},
        )
    // Also wait for an earlier disposal that still runs. Its error belongs to
    // the call that started it.
    const disposal = __singletonDisposal
      ? Promise.all([__singletonDisposal.catch(() => {}), current]).then(
          () => {},
        )
      : current
    const settle = () => {
      if (__singletonDisposal === disposal) {
        __singletonDisposal = undefined
      }
    }
    disposal.then(settle, settle)
    __singletonDisposal = disposal
  }
  await __singletonDisposal
}
`
}

export function appendEmscriptenLoaderDeclarations(
  typeDef: string,
  selfSpecifier: string,
  platformArchABI = 'wasm32-emscripten',
): string {
  const declarations = [
    'export declare const __napiModule: Record<string, unknown>',
    'export declare function __napiDispose(): Promise<void>',
  ]
  // The loader's default export is the addon exports object, which has no
  // `__napiBindingTarget` when a `module_exports` hook froze it.
  if (!/^\s*export\s+(?:default\b|\{[^}]*\bdefault\b)/m.test(typeDef)) {
    declarations.push(
      `declare const __napiDefault: Omit<typeof import('${selfSpecifier}'), '__napiModule' | '__napiDispose' | 'default' | '${NAPI_BINDING_TARGET_EXPORT}'> & { readonly ${NAPI_BINDING_TARGET_EXPORT}?: '${platformArchABI}' }`,
      'export default __napiDefault',
    )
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
    ? `Omit<typeof import('${bindingEntrySpecifier}'), '__napiModule' | '__napiDispose' | 'default' | '${NAPI_BINDING_TARGET_EXPORT}'> & { readonly ${NAPI_BINDING_TARGET_EXPORT}?: '${platformArchABI}' }`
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

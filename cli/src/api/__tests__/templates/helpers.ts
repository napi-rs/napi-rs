import type { ExecutionContext } from 'ava'
import { parseSync } from 'oxc-parser'

import {
  createWasiBinding,
  createWasiBrowserBinding,
  createWasiDeferredBrowserBinding,
} from '../../templates/load-wasi-template.js'
import { createWasiBrowserWorkerBinding } from '../../templates/wasi-worker-template.js'

export function assertValidJS(
  t: ExecutionContext,
  code: string,
  label: string,
) {
  const { errors } = parseSync('test.mjs', code, { sourceType: 'module' })
  t.deepEqual(
    errors,
    [],
    `${label}: generated code should have no syntax errors`,
  )
}

// `napi.wasm.asyncRuntime` output. The seven-export / contract-v4 / liveness /
// rollback checks all live in `@napi-rs/async-runtime`; the loader only has to
// call it at the right moment and tear it down at the right moment.
export const asyncRuntimeLoaderCases: Array<{
  name: string
  code: string
  install: string
}> = [
  {
    name: 'node cjs',
    code: createWasiBinding('test', '@scope/test', {
      threads: true,
      asyncRuntime: true,
    }),
    install: "require('@napi-rs/async-runtime')",
  },
  {
    name: 'node cjs threadless',
    code: createWasiBinding('test', '@scope/test', {
      threads: false,
      platformArchABI: 'wasm32-wasip1',
      asyncRuntime: true,
    }),
    install: "require('@napi-rs/async-runtime')",
  },
  {
    name: 'browser esm',
    code: createWasiBrowserBinding('test', {
      threads: true,
      asyncRuntime: true,
    }),
    install: "from '@napi-rs/async-runtime'",
  },
]

export const asyncRuntimeDeferredCode = createWasiDeferredBrowserBinding(
  'test',
  { asyncRuntime: true },
)

export const WASI_STAMP_CALL =
  '__napiStampBindingTarget(__napiModule.exports, __napiBindingTarget)'
// The CJS loaders assign the guard's return value instead of calling it as a
// statement: `cjs-module-lexer` only reports `__napiBindingTarget` as a named
// export when it can see `module.exports.<name> =`, and Node's CJS->ESM named
// export detection is that lexer.
export const ROOT_CJS_STAMP_CALL =
  'module.exports.__napiBindingTarget = __napiStampBindingTarget(nativeBinding, __napiLoadedBindingTarget)'
// The node WASI loader stamps the emnapi exports object — the one the CommonJS
// tail then aliases — while assigning through `module.exports` for the lexer.
export const WASI_CJS_STAMP_LINE = `module.exports.__napiBindingTarget = ${WASI_STAMP_CALL}`

/**
 * A top-level `function <name>(` of generated code, through its closing brace
 * at column zero.
 */
export function generatedFunction(code: string, name: string): string {
  const start = code.indexOf(`function ${name}(`)
  if (start === -1) {
    return ''
  }
  return code.slice(start, code.indexOf('\n}\n', start) + 2)
}

/** The same for a list of functions. Throws on a name the code does not have. */
export function generatedFunctions(code: string, names: string[]): string {
  return names
    .map((name) => {
      const source = generatedFunction(code, name)
      if (source === '') {
        throw new Error(`the generated code has no function ${name}`)
      }
      return source
    })
    .join('\n')
}

/** The text from `start` through the next `end`, or '' without a `start`. */
export function sliceThrough(code: string, start: string, end: string): string {
  const from = code.indexOf(start)
  return from === -1
    ? ''
    : code.slice(from, code.indexOf(end, from) + end.length)
}

/** The crash latch's variables, which its functions close over. */
export const crashLatchState = (code: string) =>
  sliceThrough(
    code,
    'const __wasiThreadCrashFlag = ',
    'let __wasiThreadCrashed = false\n',
  )

/** The generated functions that build the crash error. */
export const CRASH_ERROR_FUNCTIONS = [
  '__getWasiThreadManagerFatalError',
  '__readWasiThreadCrashReport',
  '__recordWasiThreadCrashError',
  '__getWasiThreadCrashError',
  '__fillWasiThreadCrashError',
]

/**
 * Installs the crash hook of a generated browser worker on `handler`. Returns
 * the worker's `onmessage`, taking the message data.
 */
export function installBrowserWorkerCrashHook(
  handler: object,
  workerCode = createWasiBrowserWorkerBinding(false, false),
): (data: unknown) => void {
  const globals: { onmessage?: (event: { data: unknown }) => void } = {}
  new Function(
    'handler',
    'globalThis',
    workerCode.slice(workerCode.indexOf('let __crashFlag\n')),
  )(handler, globals)
  return (data) => globals.onmessage!({ data })
}

export const CRASH_DISPOSAL_MESSAGE =
  'napi-rs: WASI binding cannot be disposed after a worker thread crashed'

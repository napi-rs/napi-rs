import { mkdir, mkdtemp, rm, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { Worker } from 'node:worker_threads'

import test from 'ava'

import {
  createWasiBinding,
  createWasiBrowserBinding,
} from '../../templates/load-wasi-template.js'
import {
  createWasiBrowserWorkerBinding,
  WASI_WORKER_TEMPLATE,
} from '../../templates/wasi-worker-template.js'
import {
  assertValidJS,
  CRASH_DISPOSAL_MESSAGE,
  generatedFunction,
} from './helpers.js'

test('Node WASI loader uses an accessible host root on Android', (t) => {
  const code = createWasiBinding('test', '@scope/test')
  assertValidJS(t, code, 'Node WASI loader')
  t.true(code.includes('const __cwd = process.cwd()'))
  t.true(code.includes("process.platform === 'android' ? __cwd : __rootDir"))
  t.true(code.includes('[__rootDir]: __hostRoot'))
  t.true(code.includes('[__hostRoot]: __hostRoot'))
  t.true(
    code.includes(
      'workerData: {\n          hostRoot: __hostRoot,\n          rootDir: __rootDir,\n',
    ),
  )
  t.false(code.includes('[__rootDir]: __rootDir'))
})

test('Node WASI worker uses an accessible host root on Android', (t) => {
  assertValidJS(t, WASI_WORKER_TEMPLATE, 'Node WASI worker')
  t.true(
    WASI_WORKER_TEMPLATE.includes(
      "workerData && typeof workerData.rootDir === 'string' && workerData.rootDir",
    ),
  )
  t.true(
    WASI_WORKER_TEMPLATE.includes(
      "workerData && typeof workerData.hostRoot === 'string' && workerData.hostRoot",
    ),
  )
  t.true(WASI_WORKER_TEMPLATE.includes('[__rootDir]: __hostRoot'))
  t.true(WASI_WORKER_TEMPLATE.includes('[__hostRoot]: __hostRoot'))
  t.false(WASI_WORKER_TEMPLATE.includes('[__rootDir]: __rootDir'))
})

test('WASI worker template matches the CJS/ESM quote and semicolon dialect', (t) => {
  t.true(WASI_WORKER_TEMPLATE.includes("import fs from 'node:fs'"))
  t.false(WASI_WORKER_TEMPLATE.includes('from "node:fs"'))
  t.false(WASI_WORKER_TEMPLATE.includes("from 'node:fs';"))
  t.true(WASI_WORKER_TEMPLATE.includes('memory: wasmMemory,'))
})

/**
 * The column-zero `if` of the Node worker that wraps emnapi's
 * `beforeReportError`, with the helpers it calls: a function body over
 * `workerData`, `handler` and `threadId`.
 */
function wasiWorkerCrashHook(): string {
  const start =
    WASI_WORKER_TEMPLATE.indexOf(
      '\nif (workerData && workerData.crashFlag instanceof Int32Array) {\n',
    ) + 1
  return (
    WASI_WORKER_TEMPLATE.slice(
      start,
      WASI_WORKER_TEMPLATE.indexOf('\n}\n', start) + 2,
    ) +
    generatedFunction(WASI_WORKER_TEMPLATE, '__raiseWasiThreadCrashFlags') +
    generatedFunction(WASI_WORKER_TEMPLATE, '__writeCrashReport')
  )
}

test('WASI worker sets the crash flag before emnapi reports the error', (t) => {
  assertValidJS(t, WASI_WORKER_TEMPLATE, 'Node WASI worker')
  const start = WASI_WORKER_TEMPLATE.indexOf(
    '\nif (workerData && workerData.crashFlag instanceof Int32Array) {',
  )
  t.true(start > 0)
  t.true(
    start < WASI_WORKER_TEMPLATE.indexOf('globalThis.onmessage = function'),
    'the hook has to be in place before the first message is handled',
  )
  const latch = wasiWorkerCrashHook()

  const run = (workerData: { crashFlag?: Int32Array } & object) => {
    const reports: string[] = []
    const handler = {
      // emnapi's own hook, which lets the main thread start exiting.
      beforeReportError(this: unknown, error: Error, type: string) {
        const flag = workerData.crashFlag
          ? Atomics.load(workerData.crashFlag, 0)
          : 'none'
        reports.push(
          `${error.message} ${type} flag=${flag} ${this === handler}`,
        )
      },
    }
    const original = handler.beforeReportError
    new Function('workerData', 'handler', 'threadId', latch)(
      workerData,
      handler,
      1,
    )
    return { handler, original, reports }
  }

  const crashFlag = new Int32Array(new SharedArrayBuffer(4))
  const crashed = run({ crashFlag })
  t.not(crashed.handler.beforeReportError, crashed.original)
  crashed.handler.beforeReportError(new Error('trap'), 'start')
  // Set before emnapi's hook runs, and emnapi's hook still runs on the handler.
  t.deepEqual(crashed.reports, ['trap start flag=1 true'])
  t.is(Atomics.load(crashFlag, 0), 1)

  // A loader that predates the flag passes none: the hook stays emnapi's own.
  const legacy = run({ hostRoot: '/', rootDir: '/' } as object)
  t.is(legacy.handler.beforeReportError, legacy.original)
})

// The loader thread can be inside a wasm cleanup call that waits on the dead
// thread. The addon's flag makes those waits trap; the loader must already see
// its own flag when the trap reaches it.
test('WASI worker raises the addon crash flag after the loader flag', (t) => {
  const latch = wasiWorkerCrashHook()
  const crash = (
    instance: unknown,
    workerData: { crashFlag: Int32Array; addonCrashFlag?: unknown },
  ) => {
    const calls: string[] = []
    const handler = {
      instance,
      beforeReportError() {
        calls.push(`emnapi flag=${Atomics.load(workerData.crashFlag, 0)}`)
      },
    }
    new Function('workerData', 'handler', 'threadId', latch)(
      workerData,
      handler,
      1,
    )
    ;(handler.beforeReportError as (...args: unknown[]) => void)(
      new Error('trap'),
      'start',
    )
    return calls
  }

  // The loader's view of the addon's flag: one word of the shared wasm memory,
  // at an offset. A worker that failed while loading has no instance.
  const memory = new WebAssembly.Memory({
    initial: 1,
    maximum: 1,
    shared: true,
  })
  const word = new Int32Array(memory.buffer, 64, 1)
  const crashFlag = new Int32Array(new SharedArrayBuffer(4))
  const calls: string[] = []
  const workerData = {
    crashFlag,
    get addonCrashFlag() {
      calls.push(`view read, loader flag=${Atomics.load(crashFlag, 0)}`)
      return word
    },
  }
  calls.push(...crash(undefined, workerData))
  t.deepEqual(calls, ['view read, loader flag=1', 'emnapi flag=1'])
  t.is(Atomics.load(new Int32Array(memory.buffer), 16), 1)
  t.is(Atomics.load(new Int32Array(memory.buffer), 15), 0)
  t.is(Atomics.load(new Int32Array(memory.buffer), 17), 0)

  // With a view the export is not needed: it is not called.
  const exported: string[] = []
  const withInstance = crash(
    {
      exports: {
        napi_wasm_thread_crashed() {
          exported.push('napi')
        },
      },
    },
    {
      crashFlag: new Int32Array(new SharedArrayBuffer(4)),
      addonCrashFlag: new Int32Array(new SharedArrayBuffer(4)),
    },
  )
  t.deepEqual(withInstance, ['emnapi flag=1'])
  t.deepEqual(exported, [])

  // No view (an addon built with an older napi): the export, when the worker
  // has an instance, after the loader flag.
  const noViewFlag = new Int32Array(new SharedArrayBuffer(4))
  const noView: string[] = []
  noView.push(
    ...crash(
      {
        exports: {
          napi_wasm_thread_crashed() {
            noView.push(`napi flag=${Atomics.load(noViewFlag, 0)}`)
          },
        },
      },
      { crashFlag: noViewFlag },
    ),
  )
  t.deepEqual(noView, ['napi flag=1', 'emnapi flag=1'])

  // A worker that never loaded, an addon without the export, an export that
  // throws, a view that is not an Int32Array: emnapi's hook still runs.
  for (const [instance, addonCrashFlag] of [
    [undefined, undefined],
    [{ exports: {} }, undefined],
    [
      {
        exports: {
          napi_wasm_thread_crashed() {
            throw new Error('boom')
          },
        },
      },
      undefined,
    ],
    [undefined, new Uint8Array(new SharedArrayBuffer(4))],
  ]) {
    t.deepEqual(
      crash(instance, {
        crashFlag: new Int32Array(new SharedArrayBuffer(4)),
        addonCrashFlag,
      }),
      ['emnapi flag=1'],
    )
  }
})

/**
 * A shared wasm memory with a view of one word at `offset`, the way the loaders
 * build the addon's crash flag view.
 */
function addonCrashFlagView(offset = 64) {
  const memory = new WebAssembly.Memory({
    initial: 1,
    maximum: 1,
    shared: true,
  })
  return { memory, word: new Int32Array(memory.buffer, offset, 1) }
}

// A worker whose setup throws before the crash hook exists (here: the runtime
// package cannot be resolved) never gets to emnapi's beforeReportError. Its
// thread spawn has already returned, so the loader may be waiting on it inside
// wasm: it has to raise both flags itself, then fail as before.
test('WASI worker raises both crash flags when its setup throws', async (t) => {
  const anchor = '\nlet handler\ntry {\n'
  const start = WASI_WORKER_TEMPLATE.indexOf(anchor) + 1
  t.true(start > 0)
  const catchStart = WASI_WORKER_TEMPLATE.indexOf('} catch (error) {\n', start)
  const setup =
    WASI_WORKER_TEMPLATE.slice(
      start,
      WASI_WORKER_TEMPLATE.indexOf('\n}\n', catchStart) + 2,
    ) +
    generatedFunction(WASI_WORKER_TEMPLATE, '__raiseWasiThreadCrashFlags') +
    generatedFunction(WASI_WORKER_TEMPLATE, '__writeCrashReport')
  t.true(
    setup.indexOf("await import('@napi-rs/wasm-runtime')") <
      setup.indexOf('handler = new MessageHandler('),
  )
  const missing = new Error("Cannot find package '@napi-rs/wasm-runtime'")
  const AsyncFunction = Object.getPrototypeOf(async function () {}).constructor
  const rewrittenSetup = setup.replace(
    "await import('@napi-rs/wasm-runtime')",
    'await __importRuntime()',
  )
  const run = (workerData: object | undefined) =>
    new AsyncFunction(
      '__importRuntime',
      'workerData',
      'threadId',
      rewrittenSetup,
    )(
      async () => {
        throw missing
      },
      workerData,
      3,
    )

  const { memory, word } = addonCrashFlagView()
  const crashFlag = new Int32Array(new SharedArrayBuffer(4))
  const crashReport = new SharedArrayBuffer(4096)
  const order: number[] = []
  const workerData = {
    crashFlag,
    crashReport,
    get addonCrashFlag() {
      order.push(Atomics.load(crashFlag, 0))
      return word
    },
  }
  t.is(await t.throwsAsync(() => run(workerData)), missing)
  t.is(Atomics.load(crashFlag, 0), 1)
  t.deepEqual(order, [1], 'the loader flag goes up before the addon flag')
  t.is(Atomics.load(new Int32Array(memory.buffer), 16), 1)
  const header = new Int32Array(crashReport, 0, 3)
  t.is(Atomics.load(header, 0), 2)
  t.is(Atomics.load(header, 2), 3)

  // A loader that predates the flags: the error is only rethrown.
  t.is(await t.throwsAsync(() => run({ hostRoot: '/', rootDir: '/' })), missing)
  t.is(await t.throwsAsync(() => run(undefined)), missing)
})

// The same through a real worker thread: the generated worker, written where
// '@napi-rs/wasm-runtime' cannot be resolved, gets the view in workerData — a
// structured clone that keeps sharing the wasm memory — and raises the word.
test('WASI worker that fails to load raises the flags from a real thread', async (t) => {
  const directory = await mkdtemp(join(tmpdir(), 'napi-rs-wasi-worker-'))
  t.teardown(() => rm(directory, { recursive: true, force: true }))
  const workerPath = join(directory, 'wasi-worker.mjs')
  await writeFile(workerPath, WASI_WORKER_TEMPLATE)
  const { memory, word } = addonCrashFlagView(128)
  const crashFlag = new Int32Array(new SharedArrayBuffer(4))
  const crashReport = new SharedArrayBuffer(4096)
  const worker = new Worker(workerPath, {
    workerData: { crashFlag, crashReport, addonCrashFlag: word },
  })
  const error = await new Promise<Error>((resolve, reject) => {
    worker.once('error', resolve)
    worker.once('exit', (code) =>
      reject(new Error(`the worker exited with ${code} and no error`)),
    )
  })
  t.regex(error.message, /@napi-rs\/wasm-runtime/)
  t.is(Atomics.load(crashFlag, 0), 1)
  t.is(Atomics.load(new Int32Array(memory.buffer), 32), 1)
  t.is(Atomics.load(new Int32Array(crashReport, 0, 1), 0), 2)
})

test('browser WASI worker writes crash report and raises loader + addon crash flags', (t) => {
  for (const [fs, errorEvent] of [
    [false, false],
    [true, true],
  ]) {
    const code = createWasiBrowserWorkerBinding(fs, errorEvent)
    const start = code.indexOf('let __crashFlag\n')
    t.true(start > 0)
    const bridge = code.slice(start)
    const calls: string[] = []
    const { memory, word } = addonCrashFlagView(256)
    const crashFlag = new Int32Array(new SharedArrayBuffer(4))
    const crashReport = new SharedArrayBuffer(4096)
    const handler: {
      instance?: unknown
      beforeReportError: (...args: unknown[]) => unknown
      handle: (event: { data: unknown }) => void
    } = {
      instance: undefined,
      beforeReportError(this: unknown, error: unknown) {
        calls.push(
          `emnapi ${(error as Error).message} flag=${Atomics.load(crashFlag, 0)} word=${Atomics.load(word, 0)} ${this === handler}`,
        )
      },
      handle(event) {
        calls.push(`handle ${JSON.stringify(event.data)}`)
      },
    }
    const globals: { onmessage?: (event: { data: unknown }) => void } = {}
    new Function('handler', 'globalThis', bridge)(handler, globals)

    // No control messages yet: emnapi's hook still runs, nothing is raised.
    handler.beforeReportError(new Error('early'), 'load')
    // Control messages are consumed, not forwarded to handler.handle.
    globals.onmessage!({
      data: {
        __napiRsCrashFlag: crashFlag,
        __napiRsCrashReport: crashReport,
      },
    })
    globals.onmessage!({ data: { __napiRsAddonCrashFlag: word } })
    globals.onmessage!({ data: { __emnapi__: { type: 'load' } } })
    // A wasm thread that died writes report, raises loader flag, raises addon flag.
    const trapErr = new RangeError('trap in browser worker')
    handler.beforeReportError(trapErr, 'start')
    t.deepEqual(calls, [
      'emnapi early flag=0 word=0 true',
      'handle {"__emnapi__":{"type":"load"}}',
      'emnapi trap in browser worker flag=1 word=1 true',
    ])
    t.is(Atomics.load(crashFlag, 0), 1)
    t.is(Atomics.load(new Int32Array(memory.buffer), 64), 1)
    const header = new Int32Array(crashReport, 0, 3)
    t.is(Atomics.load(header, 0), 2)
    t.true(Atomics.load(header, 1) > 0)
    t.is(Atomics.load(header, 2), 0, 'browser workers record threadId 0')
    const decoded = JSON.parse(
      new TextDecoder().decode(
        new Uint8Array(crashReport, 12, Atomics.load(header, 1)).slice(),
      ),
    )
    t.is(decoded.name, 'RangeError')
    t.is(decoded.message, 'trap in browser worker')

    // Fallback: without addonCrashFlag view, calls instance.exports.napi_wasm_thread_crashed().
    const fallbackCalls: string[] = []
    const fallbackHandler = {
      instance: {
        exports: {
          napi_wasm_thread_crashed() {
            fallbackCalls.push('export')
          },
        },
      },
      beforeReportError() {
        fallbackCalls.push('emnapi')
      },
      handle() {},
    }
    const fallbackGlobals: { onmessage?: (event: { data: unknown }) => void } =
      {}
    new Function('handler', 'globalThis', bridge)(
      fallbackHandler,
      fallbackGlobals,
    )
    fallbackHandler.beforeReportError(new Error('trap'), 'start')
    t.deepEqual(fallbackCalls, ['export', 'emnapi'])
  }
})

// A browser fires the Worker's 'error' event with `error: null` and only a
// message ("Uncaught RuntimeError: unreachable"). The worker has already written
// the full error to the shared report in `beforeReportError`, so a message-only
// Error from the event must not become the crash error's cause.
test('browser WASI loader keeps the worker report over a message-only error event', (t) => {
  const code = createWasiBrowserBinding(
    'test-wasi',
    4000,
    65536,
    false,
    false,
    false,
    false,
    true,
  )
  const latchStart = code.indexOf('const __wasiThreadCrashFlag = ')
  const latchState = code.slice(
    latchStart,
    code.indexOf('let __wasiThreadCrashed = false\n', latchStart) +
      'let __wasiThreadCrashed = false\n'.length,
  )
  const listenerStart = code.indexOf(
    "      worker.addEventListener('error', (event) => {\n",
  )
  t.true(listenerStart > 0)
  const listener = code.slice(
    listenerStart,
    code.indexOf('\n      })\n', listenerStart) + '\n      })\n'.length,
  )
  const workerCode = createWasiBrowserWorkerBinding(false, false)
  const bridge = workerCode.slice(workerCode.indexOf('let __crashFlag\n'))

  type Loader = {
    report: SharedArrayBuffer
    crashFlag: Int32Array
    fire: (event: unknown) => void
    crashError: () => any
    crashed: () => boolean
  }
  const makeLoader = () =>
    new Function(`
${latchState}
function __getWasiThreadManager() {
  return undefined
}
${generatedFunction(code, '__getWasiThreadManagerFatalError')}
${generatedFunction(code, '__readWasiThreadCrashReport')}
${generatedFunction(code, '__recordWasiThreadCrashError')}
${generatedFunction(code, '__getWasiThreadCrashError')}
${generatedFunction(code, '__fillWasiThreadCrashError')}
const worker = {
  addEventListener(type, fn) {
    if (type === 'error') this.fire = fn
  },
}
${listener}
return {
  report: __wasiThreadCrashReport,
  crashFlag: __wasiThreadCrashFlag,
  fire: worker.fire,
  crashError: __getWasiThreadCrashError,
  crashed: () => __wasiThreadCrashed,
}
`)() as Loader
  // The browser worker's `beforeReportError` hook, given the loader's flag
  // and report over its control message.
  const crashWorker = (loader: Loader, error: unknown) => {
    const handler = {
      instance: undefined,
      beforeReportError() {},
      handle() {},
    }
    const globals: { onmessage?: (event: { data: unknown }) => void } = {}
    new Function('handler', 'globalThis', bridge)(handler, globals)
    globals.onmessage!({
      data: {
        __napiRsCrashFlag: loader.crashFlag,
        __napiRsCrashReport: loader.report,
      },
    })
    ;(handler.beforeReportError as (...args: unknown[]) => void)(error, 'start')
  }
  const browserEvent = {
    error: null,
    message: 'Uncaught RuntimeError: unreachable',
  }

  // Report first, then the event: the report's error is the cause.
  const trap = new WebAssembly.RuntimeError('unreachable')
  const reported = makeLoader()
  crashWorker(reported, trap)
  reported.fire(browserEvent)
  t.true(reported.crashed())
  const cause = reported.crashError().cause
  t.is(cause.name, 'RuntimeError')
  t.is(cause.message, 'unreachable')
  t.is(cause.stack, trap.stack)

  // The crash error was built before the report was complete: the event
  // still fills its cause from the report.
  const early = makeLoader()
  const earlyError = early.crashError()
  t.is(earlyError.cause, undefined)
  crashWorker(early, trap)
  early.fire(browserEvent)
  t.is(earlyError.cause.name, 'RuntimeError')
  t.is(earlyError.cause.stack, trap.stack)

  // No report (the worker failed before its hook ran): the event's message.
  const unreported = makeLoader()
  unreported.fire(browserEvent)
  t.true(unreported.crashed())
  t.is(
    unreported.crashError().cause.message,
    'Uncaught RuntimeError: unreachable',
  )
  const silent = makeLoader()
  silent.fire({ error: null, message: '' })
  t.is(silent.crashError().cause.message, 'WASI browser worker crashed')

  // A real error object on the event is still kept as it is.
  const withObject = makeLoader()
  crashWorker(withObject, trap)
  const eventError = new Error('from the event')
  withObject.fire({ error: eventError, message: 'from the event' })
  t.is(withObject.crashError().cause, eventError)
})

/**
 * Wires the worker's crash hook to the loader's crash error over one shared
 * report, the way `__createWasiWorker` passes it, and returns both ends.
 */
function createWasiCrashReportPair() {
  const code = createWasiBinding('test', '@scope/test')
  const latchStart = code.indexOf('const __wasiThreadCrashFlag = ')
  const latchState = code.slice(
    latchStart,
    code.indexOf('let __wasiThreadCrashed = false\n', latchStart) +
      'let __wasiThreadCrashed = false\n'.length,
  )
  const loader = new Function(`
${latchState}
function __getWasiThreadManager() {
  return {}
}
${generatedFunction(code, '__readWasiThreadCrashReport')}
${generatedFunction(code, '__recordWasiThreadCrashError')}
${generatedFunction(code, '__getWasiThreadCrashError')}
${generatedFunction(code, '__fillWasiThreadCrashError')}
${generatedFunction(code, '__getWasiThreadManagerFatalError')}
return {
  workerData: {
    crashFlag: __wasiThreadCrashFlag,
    crashReport: __wasiThreadCrashReport,
  },
  crashError: __getWasiThreadCrashError,
  workerError: __recordWasiThreadCrashError,
}
`)() as {
    workerData: { crashFlag: Int32Array; crashReport: SharedArrayBuffer }
    crashError: () => any
    workerError: (error: unknown, threadId: number) => void
  }
  const hook = wasiWorkerCrashHook()
  const reportStates: number[] = []
  const crashWorker = (error: unknown, threadId: number) => {
    const handler = {
      beforeReportError() {
        reportStates.push(
          Atomics.load(new Int32Array(loader.workerData.crashReport, 0, 1), 0),
        )
      },
    }
    new Function('workerData', 'handler', 'threadId', hook)(
      loader.workerData,
      handler,
      threadId,
    )
    ;(handler.beforeReportError as (...args: unknown[]) => void)(error, 'start')
  }
  return { ...loader, crashWorker, reportStates }
}

// The 'error' event is dropped when the loader terminates the worker first, so
// the crash error lost its cause in most crash runs. The worker now writes its
// error into shared memory before it raises the flag, and the loader rebuilds
// it from there without waiting for any event.
test('WASI worker hands its error to the loader through the shared crash report', (t) => {
  const pair = createWasiCrashReportPair()
  const trap = new WebAssembly.RuntimeError('forced trap')
  pair.crashWorker(trap, 5)
  // Complete before emnapi's hook runs, and so before the flag is seen.
  t.deepEqual(pair.reportStates, [2])
  t.is(Atomics.load(pair.workerData.crashFlag, 0), 1)
  // A second crash does not overwrite the first report.
  pair.crashWorker(new Error('second worker'), 6)
  const crashError = pair.crashError()
  t.is(crashError.message, CRASH_DISPOSAL_MESSAGE)
  t.true(crashError.cause instanceof Error)
  t.is(crashError.cause.name, 'RuntimeError')
  t.is(crashError.cause.message, 'forced trap')
  t.is(crashError.cause.stack, trap.stack)
  t.is(crashError.workerThreadId, 5)
  // One shared error: a later event does not replace the cause.
  pair.workerError(new Error('late event'), 7)
  t.is(pair.crashError(), crashError)
  t.is(crashError.cause.message, 'forced trap')

  // The listener's error, when it came first, is the original object.
  const withEvent = createWasiCrashReportPair()
  withEvent.crashWorker(trap, 5)
  const eventError = new Error('from the error event')
  withEvent.workerError(eventError, 5)
  t.is(withEvent.crashError().cause, eventError)

  // A value that is not an error, and a message too large for the report.
  const thrownString = createWasiCrashReportPair()
  thrownString.crashWorker('boom', 3)
  t.is(thrownString.crashError().cause.message, 'boom')
  const huge = createWasiCrashReportPair()
  huge.crashWorker(new Error('x'.repeat(10_000)), 4)
  const hugeCause = huge.crashError().cause
  t.true(hugeCause.message.length > 0)
  t.true(hugeCause.message.length < 10_000)
  t.is(huge.crashError().workerThreadId, 4)
})

test('WASI_WORKER_TEMPLATE uses dynamic import and registers parentPort message handler after globalThis.onmessage', async (t) => {
  assertValidJS(t, WASI_WORKER_TEMPLATE, 'Node WASI worker')
  t.true(WASI_WORKER_TEMPLATE.includes("await import('@napi-rs/wasm-runtime')"))
  t.false(WASI_WORKER_TEMPLATE.includes("require('@napi-rs/wasm-runtime')"))
  t.true(
    WASI_WORKER_TEMPLATE.includes(
      'const require = createRequire(import.meta.url)',
    ),
  )
  t.true(WASI_WORKER_TEMPLATE.includes('require,'))

  const onMessageIdx = WASI_WORKER_TEMPLATE.indexOf(
    'globalThis.onmessage = function (e) {',
  )
  const parentPortOnIdx = WASI_WORKER_TEMPLATE.indexOf(
    "parentPort.on('message',",
  )
  const beforeReportIdx = WASI_WORKER_TEMPLATE.indexOf(
    'handler.beforeReportError = function',
  )
  t.true(beforeReportIdx > 0 && onMessageIdx > beforeReportIdx)
  t.true(
    parentPortOnIdx > onMessageIdx,
    'parentPort.on(message) must be registered AFTER handler, beforeReportError, and globalThis.onmessage',
  )

  // Real Worker thread: send a message synchronously right after `new Worker(...)`
  // before `await import('@napi-rs/wasm-runtime')` resolves and verify it is
  // buffered and delivered cleanly to `handler.handle`.
  const directory = await mkdtemp(join(tmpdir(), 'napi-rs-wasi-worker-esm-'))
  t.teardown(() => rm(directory, { recursive: true, force: true }))
  const runtimeDir = join(directory, 'node_modules', '@napi-rs', 'wasm-runtime')
  await mkdir(runtimeDir, { recursive: true })
  await writeFile(
    join(runtimeDir, 'package.json'),
    JSON.stringify({
      name: '@napi-rs/wasm-runtime',
      version: '0.0.0',
      type: 'module',
      exports: { '.': './index.js' },
    }),
  )
  await writeFile(
    join(runtimeDir, 'index.js'),
    `import { parentPort } from 'node:worker_threads'
export const emnapiAsyncWorkPlugin = () => {}
export const emnapiTSFNPlugin = () => {}
export const getDefaultContext = () => ({})
export const instantiateNapiModuleSync = () => ({})
export class MessageHandler {
  beforeReportError() {}
  handle(event) {
    parentPort.postMessage({ received: event.data })
  }
}
`,
  )
  const workerPath = join(directory, 'wasi-worker.mjs')
  await writeFile(workerPath, WASI_WORKER_TEMPLATE)
  const worker = new Worker(workerPath)
  t.teardown(() => worker.terminate())
  // Post synchronously right after construction (while worker is still awaiting dynamic import).
  worker.postMessage({ ping: 'early-message' })
  const received = await new Promise((resolve, reject) => {
    worker.once('message', resolve)
    worker.once('error', reject)
  })
  t.deepEqual(received, { received: { ping: 'early-message' } })
})

test('WASI worker __writeCrashReport bounds oversized error.name and waits for an in-progress writer', async (t) => {
  const writeCrashReportSrc = generatedFunction(
    WASI_WORKER_TEMPLATE,
    '__writeCrashReport',
  )
  const browserWorkerCode = createWasiBrowserWorkerBinding(false, false)
  t.true(
    browserWorkerCode.includes(
      'name: name.slice(0, Math.min(128, body.length >> 5))',
    ),
  )
  t.true(browserWorkerCode.includes('Atomics.wait(header, 0, 1, 50)'))
  t.true(browserWorkerCode.includes('Atomics.notify(header, 0)'))

  const makeWriter = (threadIdValue = 7) =>
    new Function(
      'threadId',
      `${writeCrashReportSrc}\nreturn __writeCrashReport`,
    )(threadIdValue) as (report: SharedArrayBuffer, error: unknown) => void

  // 1. Oversized error.name (5,000 bytes) must be truncated cleanly instead of
  //    falling back to an empty length-0 report.
  {
    const writeCrashReport = makeWriter(11)
    const report = new SharedArrayBuffer(4096)
    const header = new Int32Array(report, 0, 3)
    const oversized = Object.assign(new Error('worker boom'), {
      name: 'N'.repeat(5000),
    })
    writeCrashReport(report, oversized)
    t.is(Atomics.load(header, 0), 2)
    const length = Atomics.load(header, 1)
    t.true(length > 0 && length <= report.byteLength - 12)
    t.is(Atomics.load(header, 2), 11)
    const parsed = JSON.parse(
      new TextDecoder().decode(new Uint8Array(report, 12, length).slice()),
    )
    t.true(typeof parsed.name === 'string' && parsed.name.length <= 128)
    t.is(parsed.message, 'worker boom')
  }

  // 2. When even the truncated JSON (e.g. control chars escaping to \u0000)
  //    overflows a tight buffer, the fixed short fallback JSON is written.
  {
    const writeCrashReport = makeWriter(13)
    const report = new SharedArrayBuffer(12 + 52)
    const header = new Int32Array(report, 0, 3)
    const escaped = Object.assign(new Error('\u0000'.repeat(100)), {
      name: '\u0000'.repeat(100),
    })
    writeCrashReport(report, escaped)
    t.is(Atomics.load(header, 0), 2)
    const length = Atomics.load(header, 1)
    t.is(length, 43)
    const parsed = JSON.parse(
      new TextDecoder().decode(new Uint8Array(report, 12, length).slice()),
    )
    t.deepEqual(parsed, { name: 'Error', message: 'Worker crashed' })
  }

  // 3. Primary writer notifies waiting threads in `finally`, and a second
  //    worker seeing `header[0] === 1` waits until `header[0]` flips to `2`.
  //    Subscribe to worker `message`, `error`, and `exit` immediately upon
  //    creation so scheduler delays can never lose the worker's reply.
  //    The worker's `Atomics.wait` on the report records the 50 ms bound but
  //    waits up to 10 s, and tells the main thread when it starts waiting, so
  //    a busy main thread cannot make the worker give up before the primary
  //    report is published. Case 4 covers the 50 ms timeout itself.
  {
    const report = new SharedArrayBuffer(4096)
    const header = new Int32Array(report, 0, 3)
    Atomics.store(header, 0, 1)

    const worker = new Worker(
      `
const { parentPort, workerData } = require('node:worker_threads')
const threadId = 22
${writeCrashReportSrc}
const waits = []
const originalWait = Atomics.wait
Atomics.wait = (typedArray, index, value, timeout) => {
  if (typedArray.buffer !== workerData.report) {
    return originalWait(typedArray, index, value, timeout)
  }
  parentPort.postMessage({ type: 'waiting' })
  const result = originalWait(typedArray, index, value, 10000)
  waits.push({ index, value, timeout, result })
  return result
}
__writeCrashReport(workerData.report, new Error('second-writer'))
parentPort.postMessage({
  type: 'done',
  stateAfter: Atomics.load(new Int32Array(workerData.report, 0, 3), 0),
  waits,
})
`,
      { eval: true, workerData: { report } },
    )
    t.teardown(() => worker.terminate())

    let resolveWaiting!: () => void
    let rejectWaiting!: (err: Error) => void
    const waitingPromise = new Promise<void>((resolve, reject) => {
      resolveWaiting = resolve
      rejectWaiting = reject
    })
    let doneSettled = false
    const resultPromise = new Promise<{
      stateAfter: number
      waits: Array<{
        index: number
        value: number
        timeout: number
        result: string
      }>
    }>((resolve, reject) => {
      worker.on('message', (msg: any) => {
        if (msg?.type === 'waiting') {
          resolveWaiting()
          return
        }
        if (msg?.type === 'done' && !doneSettled) {
          doneSettled = true
          // A writer that returns without waiting fails the asserts below
          // instead of leaving the test waiting for 'waiting'.
          resolveWaiting()
          resolve(msg)
        }
      })
      worker.once('error', (err) => {
        rejectWaiting(err)
        if (!doneSettled) {
          doneSettled = true
          reject(err)
        }
      })
      worker.once('exit', (exitCode) => {
        const err = new Error(
          `worker exited (${exitCode}) before posting completion`,
        )
        rejectWaiting(err)
        if (!doneSettled) {
          doneSettled = true
          reject(err)
        }
      })
    })

    // The worker found `header[0] === 1` and is in its bounded wait. Publish
    // the primary report so the notify wakes it.
    await waitingPromise
    const primaryBytes = new TextEncoder().encode(
      JSON.stringify({ name: 'Primary', message: 'first-writer' }),
    )
    new Uint8Array(report, 12).set(primaryBytes)
    Atomics.store(header, 2, 19)
    Atomics.store(header, 1, primaryBytes.length)
    Atomics.store(header, 0, 2)
    Atomics.notify(header, 0)

    const result = await resultPromise
    t.is(result.stateAfter, 2)
    t.is(result.waits.length, 1)
    t.like(result.waits[0], { index: 0, value: 1, timeout: 50 })
    // Woken by the notify, or the state was already `2` when it started.
    t.not(result.waits[0].result, 'timed-out')
    t.is(Atomics.load(header, 2), 19)
    const parsed = JSON.parse(
      new TextDecoder().decode(
        new Uint8Array(report, 12, Atomics.load(header, 1)).slice(),
      ),
    )
    t.deepEqual(parsed, { name: 'Primary', message: 'first-writer' })
  }

  // 4. Primary writer calls `Atomics.notify(header, 0)` on completion, and a
  //    worker encountering a stalled `header[0] === 1` wakes after the 50ms
  //    bounded wait instead of returning immediately or hanging forever.
  {
    const report = new SharedArrayBuffer(4096)
    const header = new Int32Array(report, 0, 3)
    const notifyCalls: Array<{ sameBuffer: boolean; index: number }> = []
    const originalNotify = Atomics.notify
    Atomics.notify = ((
      typedArray: Int32Array,
      index: number,
      count?: number,
    ) => {
      notifyCalls.push({
        sameBuffer: typedArray.buffer === report,
        index,
      })
      return originalNotify(typedArray, index, count)
    }) as typeof Atomics.notify
    try {
      makeWriter(31)(report, new Error('primary'))
    } finally {
      Atomics.notify = originalNotify
    }
    t.deepEqual(notifyCalls, [{ sameBuffer: true, index: 0 }])
    t.is(Atomics.load(header, 0), 2)

    const stalledReport = new SharedArrayBuffer(4096)
    const stalledHeader = new Int32Array(stalledReport, 0, 3)
    Atomics.store(stalledHeader, 0, 1)
    const stalledWorker = new Worker(
      `
const { parentPort, workerData } = require('node:worker_threads')
const threadId = 32
${writeCrashReportSrc}
const startedAt = Date.now()
__writeCrashReport(workerData.report, new Error('stalled-second'))
parentPort.postMessage({
  elapsedMs: Date.now() - startedAt,
  stateAfter: Atomics.load(new Int32Array(workerData.report, 0, 3), 0),
})
`,
      { eval: true, workerData: { report: stalledReport } },
    )
    t.teardown(() => stalledWorker.terminate())
    const stalledResult = await new Promise<{
      elapsedMs: number
      stateAfter: number
    }>((resolve, reject) => {
      let settled = false
      stalledWorker.once('message', (msg) => {
        settled = true
        resolve(msg)
      })
      stalledWorker.once('error', (err) => {
        if (!settled) {
          settled = true
          reject(err)
        }
      })
      stalledWorker.once('exit', (exitCode) => {
        if (!settled) {
          settled = true
          reject(new Error(`stalled worker exited (${exitCode}) early`))
        }
      })
    })
    t.is(stalledResult.stateAfter, 1)
    t.true(
      stalledResult.elapsedMs >= 30 && stalledResult.elapsedMs < 2000,
      `expected bounded ~50ms wait, got ${stalledResult.elapsedMs}ms`,
    )
  }

  // 5. Error serialization runs BEFORE claiming `header[0] = 1`, so a slow
  //    `.stack` getter on Worker A never holds the SAB lock and lets Worker B
  //    publish its complete crash report cleanly.
  {
    const report = new SharedArrayBuffer(4096)
    const header = new Int32Array(report, 0, 3)
    const writeA = makeWriter(41)
    const writeB = makeWriter(42)
    let stateDuringSlowGetter = -1
    let stackReads = 0
    const slowError = {
      name: 'SlowError',
      message: 'slow-worker-a',
      get stack() {
        stackReads += 1
        stateDuringSlowGetter = Atomics.load(header, 0)
        // Simulate Worker B crashing while Worker A is still reading `.stack`.
        writeB(report, new Error('fast-worker-b'))
        return 'SlowError: slow-worker-a\n    at workerA'
      },
    }
    writeA(report, slowError)
    t.is(stackReads, 1, 'error.stack getter must be read strictly once')
    t.is(
      stateDuringSlowGetter,
      0,
      'SAB slot must remain unclaimed (0) while reading error properties',
    )
    t.is(Atomics.load(header, 0), 2)
    t.is(Atomics.load(header, 2), 42)
    const parsed = JSON.parse(
      new TextDecoder().decode(
        new Uint8Array(report, 12, Atomics.load(header, 1)).slice(),
      ),
    )
    t.is(parsed.name, 'Error')
    t.is(parsed.message, 'fast-worker-b')
  }
})

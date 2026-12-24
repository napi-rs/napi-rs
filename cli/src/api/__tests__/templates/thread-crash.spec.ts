import test from 'ava'

import {
  createWasiBinding,
  createWasiBrowserBinding,
} from '../../templates/load-wasi-template.js'
import { createWasiBrowserWorkerBinding } from '../../templates/wasi-worker-template.js'
import {
  assertValidJS,
  asyncRuntimeLoaderCases,
  CRASH_DISPOSAL_MESSAGE,
  generatedFunction,
} from './helpers.js'

/**
 * Runs the node loader's 'exit' listener against stubbed teardown steps, with
 * the crash latch in the given state, and returns the steps it took.
 */
function runWasiExitListener(
  code: string,
  crash: { flag?: boolean; errorEvent?: boolean; fatalError?: boolean },
): string[] {
  const latchStart = code.indexOf('const __wasiThreadCrashFlag = ')
  const latchState = code.slice(
    latchStart,
    code.indexOf('let __wasiThreadCrashed = false\n', latchStart) +
      'let __wasiThreadCrashed = false\n'.length,
  )
  const steps: string[] = []
  const run = new Function(
    'steps',
    'crash',
    `
let __wasiExitListenerRegistered = true
${latchState}
function __getWasiThreadManager() {
  return {
    terminateWorker() {},
    _fatalError: crash.fatalError ? new Error('worker died') : undefined,
  }
}
function __isThenable(value) {
  return value !== null && typeof value === 'object' && typeof value.then === 'function'
}
function __destroyEmnapiContext() {
  steps.push('destroy')
}
function __terminateWasiWorkers() {
  steps.push('terminate')
}
// Only an asyncRuntime loader calls it.
function __releaseCurrentThreadHostTimers() {
  steps.push('release host timers')
}
${generatedFunction(code, '__hasWasiThreadCrashed')}
${generatedFunction(code, '__getWasiThreadManagerFatalError')}
${generatedFunction(code, '__disposeWasiBindingAtExit')}
if (crash.flag) Atomics.store(__wasiThreadCrashFlag, 0, 1)
if (crash.errorEvent) __wasiThreadCrashed = true
__disposeWasiBindingAtExit()
if (__wasiExitListenerRegistered) steps.push('still registered')
`,
  )
  run(steps, crash)
  return steps
}

// A wasm thread that died can leave the shared state half-updated: a lock it
// held stays held, and the async runtime's shutdown waits for its work to go
// idle. The 'exit' teardown re-enters wasm on the JavaScript thread and blocks
// there in a raw atomic wait that no signal can interrupt, so the process hangs
// for good. After a crash the listener must only stop the workers.
test('node WASI loader skips the wasm teardown at exit after a thread crash', (t) => {
  const code = createWasiBinding('test', '@scope/test')
  assertValidJS(t, code, 'node cjs')
  t.true(code.includes('function __hasWasiThreadCrashed() {'))

  // No crash: the teardown is exactly what it was.
  t.deepEqual(runWasiExitListener(code, {}), ['destroy', 'terminate'])

  // Each of the three signals is enough on its own: the flag the worker sets
  // before it reports, the worker's 'error' event, and emnapi's fatal error.
  for (const crash of [
    { flag: true },
    { errorEvent: true },
    { fatalError: true },
  ]) {
    t.deepEqual(
      runWasiExitListener(code, crash),
      ['terminate'],
      JSON.stringify(crash),
    )
  }
})

// @emnapi/wasi-threads 2.3.0 (pinned by @emnapi/core 2.0.0-beta.5) exposes the
// error the thread manager latched as a public `fatalError` getter. The crash
// latch reads it there, and falls back to the private `_fatalError` field only
// for a manager that has no getter (@emnapi/core 1.x and 2.0.0-beta.2..4).
test('threaded WASI crash latch reads ThreadManager.fatalError, else _fatalError', (t) => {
  for (const [label, code] of [
    ['node cjs', createWasiBinding('test', '@scope/test')],
    ['browser esm', createWasiBrowserBinding('test')],
  ] as const) {
    const latchStart = code.indexOf('const __wasiThreadCrashFlag = ')
    const latchState = code.slice(
      latchStart,
      code.indexOf('let __wasiThreadCrashed = false\n', latchStart) +
        'let __wasiThreadCrashed = false\n'.length,
    )
    t.true(latchStart > 0, label)
    t.false(
      generatedFunction(code, '__hasWasiThreadCrashed').includes('_fatalError'),
      label,
    )
    const check = new Function(
      'manager',
      `
${latchState}
function __getWasiThreadManager() {
  return manager
}
${generatedFunction(code, '__hasWasiThreadCrashed')}
${generatedFunction(code, '__getWasiThreadManagerFatalError')}
${generatedFunction(code, '__readWasiThreadCrashReport')}
${generatedFunction(code, '__getWasiThreadCrashError')}
${generatedFunction(code, '__fillWasiThreadCrashError')}
const crashed = __hasWasiThreadCrashed()
return { crashed, cause: crashed ? __getWasiThreadCrashError().cause : undefined }
`,
    ) as (manager: unknown) => { crashed: boolean; cause?: unknown }

    // A beta.5 manager: the getter is on the prototype, the field is private.
    class PublicManager {
      #error: Error | undefined
      constructor(error?: Error) {
        this.#error = error
      }
      get fatalError() {
        return this.#error
      }
      terminateWorker() {}
    }
    const publicError = new Error('public fatal error')
    t.deepEqual(check(new PublicManager()), {
      crashed: false,
      cause: undefined,
    })
    const fromGetter = check(new PublicManager(publicError))
    t.true(fromGetter.crashed, label)
    t.is(fromGetter.cause, publicError, label)
    // With a getter, a stale private field is not read.
    const stale = Object.assign(new PublicManager(), {
      _fatalError: new Error('private field'),
    })
    t.false(check(stale).crashed, label)

    // An older manager: only the private field.
    const privateError = new Error('private fatal error')
    const fromField = check({ terminateWorker() {}, _fatalError: privateError })
    t.true(fromField.crashed, label)
    t.is(fromField.cause, privateError, label)
    t.false(check({ terminateWorker() {} }).crashed, label)
    // No manager at all.
    t.false(check(undefined).crashed, label)
  }
})

/**
 * Runs the node loader's public disposer, and then its 'exit' listener, against
 * stubbed wasm steps with the crash latch in the given state. Every stub
 * records its name, so the steps show exactly what re-entered wasm.
 *
 * `__emnapiContext` is a stub shaped like emnapi's Node `Context`: its
 * `refCounter.refHandle` records 'port ref' / 'port unref', and every other
 * member records its name, so a step that touched the context shows up too.
 * `context` picks a context without a counter, one whose counter getter
 * throws, or no context at all, or an emnapi 2.0.0-beta.5 context whose
 * `abort()` records 'context.abort()' (or throws, with 'abort throws'). Reading
 * `abort` itself is the feature check and is not recorded.
 */
async function runWasiPublicDisposer(
  code: string,
  crash: {
    flag?: boolean
    errorEvent?: boolean
    fatalError?: boolean
    terminateThrows?: boolean
    context?:
      | 'no counter'
      | 'throwing counter'
      | 'none'
      | 'abort'
      | 'abort throws'
  },
  calls = 1,
): Promise<{
  steps: string[]
  results: Array<{ value?: unknown; error?: any }>
  samePromise: boolean
  exitError?: unknown
  count?: number
}> {
  const latchStart = code.indexOf('const __wasiThreadCrashFlag = ')
  const latchState = code.slice(
    latchStart,
    code.indexOf('let __wasiThreadCrashed = false\n', latchStart) +
      'let __wasiThreadCrashed = false\n'.length,
  )
  const steps: string[] = []
  const fatalError = new Error('worker died')
  // Two requests still in flight on the dead thread.
  const refCounter = {
    count: 2,
    refHandle: {
      ref() {
        steps.push('port ref')
      },
      unref() {
        steps.push('port unref')
      },
    },
  }
  let context: object | undefined
  if (crash.context === 'no counter') {
    context = {}
  } else if (crash.context === 'throwing counter') {
    context = {
      get refCounter() {
        throw new Error('private field')
      },
    }
  } else if (crash.context === 'abort') {
    context = {
      refCounter,
      abort() {
        steps.push('context.abort()')
      },
    }
  } else if (crash.context === 'abort throws') {
    context = {
      refCounter,
      abort() {
        steps.push('context.abort() threw')
        throw new Error('abort failed')
      },
    }
  } else if (crash.context !== 'none') {
    context = { refCounter }
  }
  if (context) {
    // Anything but the counter port touching the context is a wasm re-entry
    // (destroy runs the cleanup hooks) or a JS state change this path must not
    // make; record it.
    context = new Proxy(context, {
      get(target, key, receiver) {
        if (key !== 'refCounter' && key !== 'abort') {
          steps.push(`context.${String(key)}`)
        }
        return Reflect.get(target, key, receiver)
      },
    })
  }
  const run = new Function(
    'steps',
    'crash',
    'fatalError',
    'calls',
    '__emnapiContext',
    `
let __wasiExitListenerRegistered = true
let __wasiDisposed = false
let __wasiDisposePromise
let __wasiThreadCrashDisposePromise
let __wasiReentryClosed = false
// The loader sets this to __removeWasiExitListener.
let __completeWasiDisposal = function () {
  steps.push('complete')
  __wasiExitListenerRegistered = false
}
${latchState}
function __getWasiThreadManager() {
  return {
    terminateWorker() {},
    _fatalError: crash.fatalError ? fatalError : undefined,
  }
}
function __isThenable(value) {
  return value !== null && typeof value === 'object' && typeof value.then === 'function'
}
function __drainWasiAsyncWork() {
  steps.push('async work')
}
function __prepareWasmEnvCleanupWithTurns() {
  steps.push('prepare')
}
function __drainWasmEnvCleanup() {
  steps.push('drain')
}
function __destroyEmnapiContext() {
  steps.push('destroy')
}
function __terminateWasiWorkers() {
  steps.push('terminate')
  if (crash.terminateThrows) throw new Error('terminate failed')
  return Promise.resolve()
}
// Only an asyncRuntime loader calls it.
function __releaseCurrentThreadHostTimers() {
  steps.push('release host timers')
}
${generatedFunction(code, '__createCleanupError')}
${generatedFunction(code, '__attachCleanupErrors')}
${generatedFunction(code, '__hasWasiThreadCrashed')}
${generatedFunction(code, '__getWasiThreadManagerFatalError')}
${generatedFunction(code, '__readWasiThreadCrashReport')}
${generatedFunction(code, '__recordWasiThreadCrashError')}
${generatedFunction(code, '__getWasiThreadCrashError')}
${generatedFunction(code, '__fillWasiThreadCrashError')}
${generatedFunction(code, '__releaseEmnapiWaitingRequestHandle')}
${generatedFunction(code, '__abortEmnapiContextAfterThreadCrash')}
${generatedFunction(code, '__disposeWasiBindingAfterThreadCrash')}
${generatedFunction(code, '__abortWasiDisposalIfThreadCrashed')}
${generatedFunction(code, '__settleWasiDisposalAfterThreadCrash')}
${generatedFunction(code, '__finishWasiDisposal')}
${generatedFunction(code, '__continueWasiDisposal')}
${generatedFunction(code, '__drainWasmEnvForWasiDisposal')}
${generatedFunction(code, '__cleanUpWasmEnvForWasiDisposal')}
${generatedFunction(code, '__startWasiDisposal')}
${generatedFunction(code, '__disposeWasiBinding')}
${generatedFunction(code, '__disposeWasiBindingAtExit')}
if (crash.flag) Atomics.store(__wasiThreadCrashFlag, 0, 1)
if (crash.errorEvent) __wasiThreadCrashed = true
return (async () => {
  const promises = []
  for (let i = 0; i < calls; i += 1) {
    promises.push(__disposeWasiBinding())
  }
  const results = []
  for (const promise of promises) {
    try {
      results.push({ value: await promise })
    } catch (error) {
      results.push({ error })
    }
  }
  let exitError
  try {
    if (__wasiExitListenerRegistered) __disposeWasiBindingAtExit()
  } catch (error) {
    exitError = error
  }
  return {
    results,
    samePromise: promises.every((promise) => promise === promises[0]),
    exitError,
  }
})()
`,
  )
  const outcome = await run(steps, crash, fatalError, calls, context)
  return { steps, ...outcome, count: refCounter.count }
}

// The published disposer runs the same wasm teardown as the 'exit' listener,
// behind an async-work drain. An app that handled the rethrown worker error
// and then disposed blocked in the same raw atomic wait. After a crash it only
// stops the workers and rejects, since nothing was cleaned up.
test('node WASI public disposer skips the wasm teardown after a thread crash', async (t) => {
  const code = createWasiBinding('test', '@scope/test')
  assertValidJS(t, code, 'node cjs')
  t.true(code.includes('let __wasiThreadCrashDisposePromise\n'))
  t.true(
    generatedFunction(code, '__disposeWasiBinding').includes(
      '  if (!__wasiDisposed && __hasWasiThreadCrashed()) {\n    return __disposeWasiBindingAfterThreadCrash()\n  }\n',
    ),
  )

  // No crash: the disposal chain is exactly what it was, and it removes the
  // 'exit' listener when it completes.
  const clean = await runWasiPublicDisposer(code, {})
  t.deepEqual(clean.steps, [
    'async work',
    'prepare',
    'drain',
    'destroy',
    'terminate',
    'complete',
  ])
  t.deepEqual(clean.results, [{ value: undefined }])

  for (const crash of [
    { flag: true },
    { errorEvent: true },
    { fatalError: true },
  ]) {
    const label = JSON.stringify(crash)
    // Three calls: every one settles the same way, and the workers are
    // terminated once by the disposer and once more by the 'exit' listener,
    // which still takes its short path and does not throw.
    const crashed = await runWasiPublicDisposer(code, crash, 3)
    t.deepEqual(crashed.steps, ['port unref', 'terminate', 'terminate'], label)
    t.true(crashed.samePromise, label)
    t.is(crashed.exitError, undefined, label)
    for (const result of crashed.results) {
      t.true(result.error instanceof Error, label)
      t.is(
        result.error.message,
        'napi-rs: WASI binding cannot be disposed after a worker thread crashed',
        label,
      )
    }
    if (crash.fatalError) {
      t.is(crashed.results[0].error.cause.message, 'worker died')
    }
  }

  // A termination failure is attached, not swallowed, and the disposer still
  // does not fall through to the wasm teardown.
  const failed = await runWasiPublicDisposer(code, {
    flag: true,
    terminateThrows: true,
  })
  t.deepEqual(failed.steps, ['port unref', 'terminate', 'terminate'])
  t.regex(failed.results[0].error.message, /worker thread crashed/)
  t.is(failed.results[0].error.cause.message, 'terminate failed')
  t.is(failed.exitError, undefined)
})

// emnapi's Node Context refs a MessagePort (refCounter.refHandle) while async
// work or threadsafe-function requests are in flight. The dead thread's requests
// never finish, so after the crash disposal rejected nothing else was left
// running and the port alone kept the process from exiting. On emnapi before
// 2.0.0-beta.5 (no Context.abort()) the crash path unrefs it without touching
// anything else on the context; the no-crash path never touches it.
test('node WASI crash disposal releases the waiting-request port', async (t) => {
  const code = createWasiBinding('test', '@scope/test')
  const release = generatedFunction(code, '__releaseEmnapiWaitingRequestHandle')
  t.true(release.length > 0)
  t.true(
    generatedFunction(code, '__disposeWasiBindingAfterThreadCrash').includes(
      '  __abortEmnapiContextAfterThreadCrash()\n  // No call into wasm after this: see `__wasiSetImmediate`.\n  __wasiReentryClosed = true\n  let workerResult\n',
    ),
    'released before the workers are terminated',
  )
  // It must not destroy the context: that runs the cleanup hooks in wasm.
  t.false(release.includes('destroy'))

  // No crash: the port is left to emnapi's own count.
  const clean = await runWasiPublicDisposer(code, {})
  t.false(clean.steps.includes('port unref'))
  t.false(clean.steps.includes('port ref'))
  t.is(clean.count, 2)

  // Crash: unrefed exactly once across three disposer calls and the 'exit'
  // listener, never re-refed, and the count is left above zero so a later
  // request cannot ref the port again. No other context member is read.
  const crashed = await runWasiPublicDisposer(code, { flag: true }, 3)
  t.deepEqual(
    crashed.steps.filter((step) => step.startsWith('port ')),
    ['port unref'],
  )
  t.false(crashed.steps.some((step) => step.startsWith('context.')))
  t.is(crashed.count, 2)

  // A context without the counter (a non-Node host, a future emnapi), one
  // whose field cannot be read, or no context at all: the disposer still
  // rejects with the crash error and terminates the workers.
  for (const context of ['no counter', 'throwing counter', 'none'] as const) {
    const outcome = await runWasiPublicDisposer(code, { flag: true, context })
    t.deepEqual(outcome.steps, ['terminate', 'terminate'], context)
    t.regex(outcome.results[0].error.message, /worker thread crashed/, context)
    t.is(outcome.exitError, undefined, context)
  }
})

// emnapi 2.0.0-beta.5 added Context.abort(): it gates every deferred call emnapi
// makes into wasm (FinalizationRegistry frees, setImmediate / nextTick work,
// threadsafe-function dispatch, the finalizer queue) and releases the
// waiting-request port itself, without running a cleanup hook. The crash
// disposal calls it once, before the workers are terminated, and then leaves
// the private counter alone. A context without it, or whose abort() throws,
// keeps the older port release.
test('threaded WASI crash disposal aborts an emnapi 2.0.0-beta.5 context', async (t) => {
  const code = createWasiBinding('test', '@scope/test')
  const abort = generatedFunction(code, '__abortEmnapiContextAfterThreadCrash')
  t.true(abort.includes("typeof context.abort === 'function'"))
  t.false(abort.includes('destroy'))
  // Both threaded loaders share it.
  t.is(
    generatedFunction(
      createWasiBrowserBinding('test'),
      '__abortEmnapiContextAfterThreadCrash',
    ),
    abort,
  )
  t.true(
    generatedFunction(
      createWasiBrowserBinding('test'),
      '__disposeWasiBindingAfterThreadCrash',
    ).includes('  __abortEmnapiContextAfterThreadCrash()\n'),
  )

  // No crash: abort() is never called.
  const clean = await runWasiPublicDisposer(code, { context: 'abort' })
  t.false(clean.steps.includes('context.abort()'))
  t.deepEqual(clean.results, [{ value: undefined }])

  // Crash: aborted exactly once across three disposer calls and the 'exit'
  // listener, before the workers are terminated; the private port is not
  // touched, and nothing else on the context is read.
  const crashed = await runWasiPublicDisposer(
    code,
    { flag: true, context: 'abort' },
    3,
  )
  t.deepEqual(crashed.steps, ['context.abort()', 'terminate', 'terminate'])
  t.is(crashed.count, 2)
  t.true(crashed.samePromise)
  for (const result of crashed.results) {
    t.regex(result.error.message, /worker thread crashed/)
  }
  t.is(crashed.exitError, undefined)

  // An abort() that throws falls back to the port release, and the disposer
  // still rejects with the crash error.
  const thrown = await runWasiPublicDisposer(code, {
    flag: true,
    context: 'abort throws',
  })
  t.deepEqual(thrown.steps, [
    'context.abort() threw',
    'port unref',
    'terminate',
    'terminate',
  ])
  t.regex(thrown.results[0].error.message, /worker thread crashed/)
})

// The same against the real @emnapi/runtime this package is tested with: after
// the crash disposal the context is aborted, a deferred task it had scheduled
// never runs, and a later destroy() is a no-op.
test('threaded WASI crash disposal aborts a real @emnapi/runtime context', async (t) => {
  const emnapiRuntime: any = await import('@emnapi/runtime')
  const code = createWasiBinding('test', '@scope/test')
  const context = emnapiRuntime.createContext({ autoDestroy: false })
  context.suppressDestroy()
  t.is(typeof context.abort, 'function', emnapiRuntime.version)
  const ran: string[] = []
  context.scheduleImmediate(() => ran.push('deferred task'))
  t.true(context.hasPendingWork())
  const latchStart = code.indexOf('const __wasiThreadCrashFlag = ')
  const latchState = code.slice(
    latchStart,
    code.indexOf('let __wasiThreadCrashed = false\n', latchStart) +
      'let __wasiThreadCrashed = false\n'.length,
  )
  const dispose = new Function(
    '__emnapiContext',
    `
let __wasiThreadCrashDisposePromise
let __wasiReentryClosed = false
${latchState}
function __getWasiThreadManager() {
  return undefined
}
function __terminateWasiWorkers() {}
${generatedFunction(code, '__createCleanupError')}
${generatedFunction(code, '__attachCleanupErrors')}
${generatedFunction(code, '__readWasiThreadCrashReport')}
${generatedFunction(code, '__getWasiThreadCrashError')}
${generatedFunction(code, '__fillWasiThreadCrashError')}
${generatedFunction(code, '__getWasiThreadManagerFatalError')}
${generatedFunction(code, '__releaseEmnapiWaitingRequestHandle')}
${generatedFunction(code, '__abortEmnapiContextAfterThreadCrash')}
${generatedFunction(code, '__disposeWasiBindingAfterThreadCrash')}
return __disposeWasiBindingAfterThreadCrash
`,
  )(context) as () => Promise<unknown>
  await t.throwsAsync(dispose(), { message: /worker thread crashed/ })
  t.true(context.isAborted())
  t.false(context.hasPendingWork())
  t.false(context.canCallIntoJs())
  // destroy() after abort() runs nothing.
  context.destroy()
  await new Promise((resolve) => setImmediate(resolve))
  await new Promise((resolve) => setImmediate(resolve))
  t.deepEqual(ran, [])
})

// A CurrentThread sleep arms a referenced host timeout through the
// `@napi-rs/async-runtime` timer host. Only `__disposeCurrentThreadHosts`
// released it, from `__destroyEmnapiContext`, which the crash paths never
// reach: its unregister calls enter wasm. A dispose() that rejected after a
// crash left the process alive until the longest sleep ended. The threaded
// asyncRuntime loader now clears those timeouts itself on every crash path.
const threadedAsyncRuntimeCode = createWasiBinding(
  'test',
  '@scope/test',
  4000,
  65536,
  true,
  'wasm32-wasi',
  'test',
  true,
)

test('node WASI crash paths release the CurrentThread host timers', async (t) => {
  const code = threadedAsyncRuntimeCode
  assertValidJS(t, code, 'node cjs + asyncRuntime')
  t.true(
    code.includes(
      '__currentThreadHostsDisposer = __installCurrentThreadHosts(\n    __trackCurrentThreadHostTimers(__napiModule.exports),\n  )\n',
    ),
  )
  t.true(
    generatedFunction(code, '__disposeWasiBindingAfterThreadCrash').includes(
      '  __abortEmnapiContextAfterThreadCrash()\n  __releaseCurrentThreadHostTimers()\n  // No call into wasm after this: see `__wasiSetImmediate`.\n  __wasiReentryClosed = true\n  let workerResult\n',
    ),
    'released before the workers are terminated',
  )
  const exitListener = generatedFunction(code, '__disposeWasiBindingAtExit')
  const crashBranch = exitListener.slice(
    exitListener.indexOf('if (__hasWasiThreadCrashed()) {'),
    exitListener.indexOf('    return\n  }\n'),
  )
  t.true(crashBranch.includes('    __releaseCurrentThreadHostTimers()\n'))
  // JavaScript only: nothing that unregisters, destroys or reaches the addon.
  const release = generatedFunction(code, '__releaseCurrentThreadHostTimers')
  t.true(release.length > 0)
  for (const forbidden of [
    'unregister',
    '__disposeCurrentThreadHosts',
    '__emnapiContext',
    '__napiModule',
  ]) {
    t.false(release.includes(forbidden), forbidden)
  }

  // The disposer releases once per crash disposal, and the 'exit' listener's
  // short path releases again (idempotent); without a crash neither does.
  const clean = await runWasiPublicDisposer(code, {})
  t.false(clean.steps.includes('release host timers'))
  const crashed = await runWasiPublicDisposer(code, { flag: true }, 3)
  t.deepEqual(crashed.steps, [
    'port unref',
    'release host timers',
    'terminate',
    'release host timers',
    'terminate',
  ])
  t.deepEqual(runWasiExitListener(code, {}), ['destroy', 'terminate'])
  t.deepEqual(runWasiExitListener(code, { flag: true }), [
    'release host timers',
    'terminate',
  ])

  // Threaded loaders (Node and browser) with asyncRuntime track and release host timers.
  for (const { name, code: other } of [
    { name: 'node cjs', code: createWasiBinding('test', '@scope/test') },
    { name: 'browser esm', code: createWasiBrowserBinding('test') },
    ...asyncRuntimeLoaderCases.filter(
      ({ name }) => name !== 'node cjs' && name !== 'browser esm',
    ),
  ]) {
    t.false(other.includes('__releaseCurrentThreadHostTimers'), name)
    t.false(other.includes('__trackCurrentThreadHostTimers'), name)
  }
  const browserAsyncRuntime = asyncRuntimeLoaderCases.find(
    ({ name }) => name === 'browser esm',
  )
  t.truthy(browserAsyncRuntime)
  t.true(
    browserAsyncRuntime!.code.includes('__releaseCurrentThreadHostTimers'),
    'threaded browser + asyncRuntime releases host timers after a crash',
  )
  t.true(
    browserAsyncRuntime!.code.includes(
      '__trackCurrentThreadHostTimers(__napiModule.exports)',
    ),
    'threaded browser + asyncRuntime tracks host timers',
  )
})

// emnapi defers its calls back into wasm (`_emnapi_set_immediate` for libuv
// handle closes and threadsafe-function finalizers, threadsafe-function
// dispatch, the finalizer queue) through the context's `features.setImmediate`.
// One queued before the crash disposal ran after it, on the main thread, while a
// terminated pool worker still held napi's heap-sync allocator lock: the free in
// the finalizer spun on that lock forever. The threaded loader gates that
// callback; the crash disposal closes the gate before it terminates the
// workers.
test('node WASI crash disposal drops emnapi deferred calls into wasm', async (t) => {
  for (const [label, code] of [
    ['node cjs', createWasiBinding('test', '@scope/test')],
    ['node cjs + asyncRuntime', threadedAsyncRuntimeCode],
  ] as const) {
    const latchStart = code.indexOf('const __wasiThreadCrashFlag = ')
    const latchState = code.slice(
      latchStart,
      code.indexOf('let __wasiThreadCrashed = false\n', latchStart) +
        'let __wasiThreadCrashed = false\n'.length,
    )
    const gate = generatedFunction(code, '__wasiSetImmediate')
    t.true(gate.length > 0, label)
    const steps: string[] = []
    const queued: Array<() => void> = []
    // A stubbed host `setImmediate`: the test decides when each turn fires.
    const hostSetImmediate = (callback: () => void) => {
      queued.push(callback)
      return { handle: queued.length }
    }
    const binding = new Function(
      'setImmediate',
      'steps',
      `
let __emnapiContext
let __wasiThreadCrashDisposePromise
let __wasiReentryClosed = false
${latchState}
function __getWasiThreadManager() {
  return undefined
}
function __terminateWasiWorkers() {
  steps.push('terminate (gate closed: ' + __wasiReentryClosed + ')')
  return Promise.resolve()
}
function __releaseCurrentThreadHostTimers() {}
${generatedFunction(code, '__createCleanupError')}
${generatedFunction(code, '__attachCleanupErrors')}
${generatedFunction(code, '__hasWasiThreadCrashed')}
${generatedFunction(code, '__getWasiThreadManagerFatalError')}
${generatedFunction(code, '__readWasiThreadCrashReport')}
${generatedFunction(code, '__recordWasiThreadCrashError')}
${generatedFunction(code, '__getWasiThreadCrashError')}
${generatedFunction(code, '__fillWasiThreadCrashError')}
${generatedFunction(code, '__releaseEmnapiWaitingRequestHandle')}
${generatedFunction(code, '__abortEmnapiContextAfterThreadCrash')}
${generatedFunction(code, '__disposeWasiBindingAfterThreadCrash')}
${gate}
return {
  setImmediate: __wasiSetImmediate,
  dispose: __disposeWasiBindingAfterThreadCrash,
  crash() {
    Atomics.store(__wasiThreadCrashFlag, 0, 1)
  },
}
`,
    )(hostSetImmediate, steps) as {
      setImmediate: (callback: () => void) => unknown
      dispose: () => Promise<unknown>
      crash: () => void
    }

    // The host's handle is passed through to emnapi.
    t.deepEqual(
      binding.setImmediate(() => steps.push('call fired before disposal')),
      { handle: 1 },
      label,
    )
    binding.setImmediate(() => steps.push('call queued before disposal'))
    t.is(queued.length, 2, label)
    // The first turn fires before any crash: it still reaches wasm.
    queued[0]()

    // Queue another callback BEFORE the worker sets the shared crash flag and
    // BEFORE disposal starts (`__wasiReentryClosed` is still false): once the
    // crash flag is raised, the queued turn must NOT enter wasm.
    binding.setImmediate(() =>
      steps.push('call queued before crash fired before disposal'),
    )
    binding.crash()
    queued[2]()

    const disposal = binding.dispose()
    // Queued after the disposal started: dropped as well.
    binding.setImmediate(() => steps.push('call queued after disposal'))
    // The remaining turns fire after the disposal: dropped.
    queued[1]()
    queued[3]()

    const error = await disposal.then(
      () => undefined,
      (reason: unknown) => reason,
    )
    t.true(error instanceof Error, label)
    t.regex((error as Error).message, /worker thread crashed/, label)
    t.deepEqual(
      steps,
      ['call fired before disposal', 'terminate (gate closed: true)'],
      label,
    )
  }

  // The threadless loaders have no pool workers to terminate, so no gate.
  for (const [label, code] of [
    [
      'node cjs threadless',
      createWasiBinding('test', '@scope/test', 4000, 65536, false),
    ],
    [
      'node cjs threadless + asyncRuntime',
      createWasiBinding(
        'test',
        '@scope/test',
        4000,
        65536,
        false,
        'wasm32-wasip1',
        'test',
        true,
      ),
    ],
  ] as const) {
    t.false(code.includes('__wasiSetImmediate'), label)
    t.false(code.includes('__wasiReentryClosed'), label)
    t.true(
      code.includes('__emnapiCreateContext({ autoDestroy: false })'),
      label,
    )
  }
})

test('node WASI crash release clears the host timeouts without settling them', async (t) => {
  const code = threadedAsyncRuntimeCode
  const stateStart = code.indexOf('const __currentThreadHostTimerCancels = ')
  const state = code.slice(
    stateStart,
    code.indexOf(
      'let __currentThreadHostTimersReleased = false\n',
      stateStart,
    ) + 'let __currentThreadHostTimersReleased = false\n'.length,
  )
  t.true(stateStart > 0)
  const { track, release } = new Function(`
${state}
// No thread died in this test: see the crash-before-dispose test below.
function __hasWasiThreadCrashed() {
  return false
}
${generatedFunction(code, '__isThenable')}
${generatedFunction(code, '__scheduleCurrentThreadHostTimer')}
${generatedFunction(code, '__trackCurrentThreadHostTimers')}
${generatedFunction(code, '__releaseCurrentThreadHostTimers')}
return {
  track: __trackCurrentThreadHostTimers,
  release: __releaseCurrentThreadHostTimers,
}
`)()

  // A binding the package would reject is passed through untouched.
  const incomplete = { other: 1 }
  t.is(track(incomplete), incomplete)
  const throwing = {
    get registerTimerHost() {
      throw new Error('accessor')
    },
  }
  t.is(track(throwing), throwing)

  // What the addon receives from `registerTimerHost`.
  let registered: any
  const binding = {
    reserveCurrentThreadHostRegistration() {},
    registerTimerHost(...args: any[]) {
      registered = args
      return 'registered'
    },
  }
  const view = track(binding)
  t.is(
    view.reserveCurrentThreadHostRegistration,
    binding.reserveCurrentThreadHostRegistration,
  )

  // The package's timer host, armed timeouts by id. `cancel` clears one and
  // resolves its promise, as `installCurrentThreadHosts` does.
  const armed = new Map<
    number,
    { resolve: () => void; reject: (e: Error) => void }
  >()
  const log: string[] = []
  let failCancel = false
  const schedule = (id: number) =>
    new Promise<void>((resolve, reject) => {
      log.push(`arm ${id}`)
      armed.set(id, { resolve, reject })
    })
  const cancel = (id: number) => {
    const timer = armed.get(id)
    if (!timer) return
    armed.delete(id)
    log.push(`clear ${id}`)
    if (failCancel) {
      const error = new Error(`cancel ${id} failed`)
      timer.reject(error)
      throw error
    }
    timer.resolve()
  }
  t.is(view.registerTimerHost(1, 2, schedule, cancel), 'registered')
  t.is(registered.length, 4)
  t.deepEqual(registered.slice(0, 2), [1, 2])
  t.not(registered[2], schedule)
  t.is(registered[3], cancel, 'cancel is handed to the addon as is')
  const addonSchedule = registered[2]

  // No crash: settlements pass through.
  const fired = addonSchedule(1, 10)
  armed.get(1)!.resolve()
  t.is(await fired, undefined)
  const failed = addonSchedule(2, 10)
  armed.get(2)!.reject(new Error('host failed'))
  await t.throwsAsync(failed, { message: 'host failed' })
  const cancelled = addonSchedule(3, 10)
  cancel(3)
  t.is(await cancelled, undefined)

  // After a crash: every armed timeout is cleared, and the addon's promise
  // never settles, so nothing is handed back to wasm.
  const settled: number[] = []
  const long = addonSchedule(4, 60_000)
  long.then(
    () => settled.push(4),
    () => settled.push(4),
  )
  failCancel = true
  const failing = addonSchedule(5, 60_000)
  failing.then(
    () => settled.push(5),
    () => settled.push(5),
  )
  log.length = 0
  t.notThrows(() => release())
  t.deepEqual(log, ['clear 4', 'clear 5'])
  t.false(armed.has(4))
  t.false(armed.has(5))
  // Idempotent, and a sleep armed afterwards is never armed.
  release()
  const late = addonSchedule(6, 10)
  late.then(
    () => settled.push(6),
    () => settled.push(6),
  )
  t.deepEqual(log, ['clear 4', 'clear 5'])
  await new Promise((resolve) => setImmediate(resolve))
  t.deepEqual(settled, [])
})

// The crash latch is up as soon as a worker raises the shared flag, reports an
// 'error', or emnapi records a fatal error, which is often well before the app
// calls dispose(). A CurrentThread sleep that fired in that window still
// settled the addon's promise, so its wasm callback ran on this thread after a
// thread died. Both threaded asyncRuntime loaders (Node and browser) now treat
// the latch as a release: the timeout is dropped when it settles, and a sleep
// armed after the crash is never armed.
test('threaded WASI loaders drop CurrentThread host timers once a thread crashed, before dispose()', async (t) => {
  const browserAsyncRuntime = asyncRuntimeLoaderCases.find(
    ({ name }) => name === 'browser esm',
  )
  t.truthy(browserAsyncRuntime)
  for (const [label, code] of [
    ['node cjs + asyncRuntime', threadedAsyncRuntimeCode],
    ['browser esm + asyncRuntime', browserAsyncRuntime!.code],
  ] as const) {
    for (const crash of [
      { flag: true },
      { errorEvent: true },
      { fatalError: true },
    ]) {
      const name = `${label} ${JSON.stringify(crash)}`
      const latchStart = code.indexOf('const __wasiThreadCrashFlag = ')
      const latchState = code.slice(
        latchStart,
        code.indexOf('let __wasiThreadCrashed = false\n', latchStart) +
          'let __wasiThreadCrashed = false\n'.length,
      )
      const stateStart = code.indexOf(
        'const __currentThreadHostTimerCancels = ',
      )
      const timerState = code.slice(
        stateStart,
        code.indexOf(
          'let __currentThreadHostTimersReleased = false\n',
          stateStart,
        ) + 'let __currentThreadHostTimersReleased = false\n'.length,
      )
      t.true(latchStart > 0 && stateStart > 0, name)
      const sandbox = new Function(
        'crash',
        `
${latchState}
${timerState}
const manager = { terminateWorker() {}, _fatalError: undefined }
function __getWasiThreadManager() {
  return manager
}
${generatedFunction(code, '__isThenable')}
${generatedFunction(code, '__hasWasiThreadCrashed')}
${generatedFunction(code, '__getWasiThreadManagerFatalError')}
${generatedFunction(code, '__scheduleCurrentThreadHostTimer')}
${generatedFunction(code, '__trackCurrentThreadHostTimers')}
${generatedFunction(code, '__releaseCurrentThreadHostTimers')}
return {
  track: __trackCurrentThreadHostTimers,
  release: __releaseCurrentThreadHostTimers,
  crash() {
    if (crash.flag) Atomics.store(__wasiThreadCrashFlag, 0, 1)
    if (crash.errorEvent) __wasiThreadCrashed = true
    if (crash.fatalError) manager._fatalError = new Error('worker died')
  },
}
`,
      )(crash) as {
        track: (binding: object) => any
        release: () => void
        crash: () => void
      }

      let addonSchedule: any
      // A host whose timeouts the test fires by hand.
      const armed = new Map<
        number,
        { resolve: () => void; reject: (e: Error) => void }
      >()
      const log: string[] = []
      const schedule = (id: number) =>
        new Promise<void>((resolve, reject) => {
          log.push(`arm ${id}`)
          armed.set(id, { resolve, reject })
        })
      const cancel = (id: number) => {
        log.push(`clear ${id}`)
        armed.get(id)?.resolve()
        armed.delete(id)
      }
      sandbox
        .track({
          registerTimerHost(...args: any[]) {
            addonSchedule = args[2]
          },
        })
        .registerTimerHost(1, 2, schedule, cancel)
      t.is(typeof addonSchedule, 'function', name)

      const settled: string[] = []
      const record = (promise: Promise<unknown>, id: number) =>
        promise.then(
          () => settled.push(`${id} fulfilled`),
          () => settled.push(`${id} rejected`),
        )
      // Armed before the crash; they fire after it, with no dispose() yet.
      record(addonSchedule(1, 10), 1)
      record(addonSchedule(2, 10), 2)
      t.deepEqual(log, ['arm 1', 'arm 2'], name)
      sandbox.crash()
      armed.get(1)!.resolve()
      armed.get(2)!.reject(new Error('host failed'))
      // Armed after the crash: the host is never asked.
      record(addonSchedule(3, 10), 3)
      await new Promise((resolve) => setImmediate(resolve))
      t.deepEqual(settled, [], name)
      t.deepEqual(log, ['arm 1', 'arm 2'], name)
      // The fired timeouts left the set, so the later release clears nothing.
      sandbox.release()
      t.deepEqual(log, ['arm 1', 'arm 2'], name)
      await new Promise((resolve) => setImmediate(resolve))
      t.deepEqual(settled, [], name)
    }
  }
})

/**
 * Runs the node loader's real disposal chain — the async-work drain, its
 * keep-alive interval, the barrier's two-phase poll, the step boundaries and
 * the public disposer — against a stubbed addon on real timers, so a crash can
 * land while a poll is waiting. The stubs record every wasm entry and every
 * keep-alive interval, and the counters report how often each poll read.
 */
function createInflightWasiDisposal(
  code: string,
  addon: {
    asyncWorkPending: number
    runtimeWorkPending: number
    onRuntimeWorkRead?: () => void
  },
) {
  const latchStart = code.indexOf('const __wasiThreadCrashFlag = ')
  const latchState = code.slice(
    latchStart,
    code.indexOf('let __wasiThreadCrashed = false\n', latchStart) +
      'let __wasiThreadCrashed = false\n'.length,
  )
  const steps: string[] = []
  const reads = { asyncWork: 0, runtimeWork: 0 }
  const intervals = new Set<ReturnType<typeof setInterval>>()
  // Stands in for the loader's global: timers are real, keep-alive intervals
  // are recorded.
  const host = {
    setTimeout,
    clearTimeout,
    WebAssembly,
    setInterval(callback: () => void, delay: number) {
      const timer = setInterval(callback, delay)
      intervals.add(timer)
      steps.push('interval set')
      return timer
    },
    clearInterval(timer: ReturnType<typeof setInterval>) {
      clearInterval(timer)
      if (intervals.delete(timer)) {
        steps.push('interval cleared')
      }
    },
  }
  const exports = {
    napi_wasm_async_work_pending() {
      reads.asyncWork += 1
      return addon.asyncWorkPending
    },
    napi_wasm_cancel_pending_async_work() {
      steps.push('cancel')
    },
    napi_prepare_wasm_env_cleanup_begin() {
      steps.push('begin')
      return 1
    },
    napi_prepare_wasm_env_cleanup_finish() {
      steps.push('finish')
    },
    napi_wasm_runtime_work_pending() {
      reads.runtimeWork += 1
      addon.onRuntimeWorkRead?.()
      return addon.runtimeWorkPending
    },
  }
  const context = {
    refCounter: {
      refHandle: {
        ref() {
          steps.push('port ref')
        },
        unref() {
          steps.push('port unref')
        },
      },
    },
  }
  const loader = new Function(
    'globalThis',
    'steps',
    '__napiInstance',
    '__emnapiContext',
    `
let __wasiDisposed = false
let __wasiDisposePromise
let __wasiThreadCrashDisposePromise
let __wasiReentryClosed = false
let __wasiAsyncWorkDrainPromise
let __emnapiWasmEnvCleanupPrepared = false
let __emnapiWasmEnvCleanupPreparing = false
let __emnapiWasmEnvCleanupYielding = false
let __emnapiWasmEnvCleanupRan = false
let __finishParkedWasmEnvCleanup
let __completeWasiDisposal = function () {
  steps.push('complete')
}
let __retainWasiRollbackForRetry = function () {
  steps.push('retain')
}
const __wasiRollbackRegistry = new Map()
const __wasiRollbackRegistryKey = 'test.cjs'
${latchState}
const __WASI_ASYNC_WORK_POLL_INTERVAL_MS = 1
function __getWasiThreadManager() {
  return { terminateWorker() {} }
}
function __isThenable(value) {
  return value !== null && typeof value === 'object' && typeof value.then === 'function'
}
function __scheduleMacrotask(callback) {
  setImmediate(callback)
}
function __prepareWasmEnvCleanup() {
  steps.push('prepare (single call)')
}
function __createWasmRuntimePollPace() {
  return {}
}
function __yieldWasmRuntimePollTurn() {
  return new Promise((resolve) => globalThis.setTimeout(resolve, 1))
}
function __drainWasmEnvCleanup() {
  steps.push('drain')
}
function __destroyEmnapiContext() {
  steps.push('destroy')
}
function __terminateWasiWorkers() {
  steps.push('terminate')
  return Promise.resolve()
}
${generatedFunction(code, '__createCleanupError')}
${generatedFunction(code, '__attachCleanupErrors')}
${generatedFunction(code, '__hasWasiThreadCrashed')}
${generatedFunction(code, '__getWasiThreadManagerFatalError')}
${generatedFunction(code, '__readWasiThreadCrashReport')}
${generatedFunction(code, '__recordWasiThreadCrashError')}
${generatedFunction(code, '__getWasiThreadCrashError')}
${generatedFunction(code, '__fillWasiThreadCrashError')}
${generatedFunction(code, '__releaseEmnapiWaitingRequestHandle')}
${generatedFunction(code, '__abortEmnapiContextAfterThreadCrash')}
${generatedFunction(code, '__disposeWasiBindingAfterThreadCrash')}
${generatedFunction(code, '__abortWasiDisposalIfThreadCrashed')}
${generatedFunction(code, '__settleWasiDisposalAfterThreadCrash')}
${generatedFunction(code, '__scheduleTimer')}
${generatedFunction(code, '__keepEventLoopAliveUntil')}
${generatedFunction(code, '__drainWasiAsyncWork')}
${generatedFunction(code, '__prepareWasmEnvCleanupWithTurns')}
${generatedFunction(code, '__finishWasiDisposal')}
${generatedFunction(code, '__continueWasiDisposal')}
${generatedFunction(code, '__drainWasmEnvForWasiDisposal')}
${generatedFunction(code, '__cleanUpWasmEnvForWasiDisposal')}
${generatedFunction(code, '__startWasiDisposal')}
${generatedFunction(code, '__disposeWasiBinding')}
${generatedFunction(code, '__finishWasiInitializationRollback')}
${generatedFunction(code, '__destroyContextForWasiRollback')}
${generatedFunction(code, '__retainFailedWasiRollback')}
${generatedFunction(code, '__runWasiInitializationRollbackSteps')}
${generatedFunction(code, '__rollbackWasiInitialization')}
${generatedFunction(code, '__rollbackWasiInitializationAfterThreadCrash')}
${generatedFunction(code, '__completeWasiInitializationRollback')}
${generatedFunction(code, '__runWasiInitializationRollback')}
return {
  dispose: __disposeWasiBinding,
  drainAsyncWork: __drainWasiAsyncWork,
  rollback: __rollbackWasiInitialization,
  // What the loader's catch does when instantiation fails: start the rollback
  // and throw the initialization error itself.
  failInitialization(error) {
    const record = {
      active: false,
      error,
      promise: undefined,
      rollback: __rollbackWasiInitialization,
    }
    __wasiRollbackRegistry.set(__wasiRollbackRegistryKey, record)
    __runWasiInitializationRollback(record)
    return record
  },
  registered() {
    return __wasiRollbackRegistry.has(__wasiRollbackRegistryKey)
  },
  // The loader's own 'error' listener.
  workerError(error, threadId) {
    __wasiThreadCrashed = true
    __recordWasiThreadCrashError(error, threadId)
  },
  crash() {
    Atomics.store(__wasiThreadCrashFlag, 0, 1)
  },
  parked() {
    return __finishParkedWasmEnvCleanup !== undefined
  },
}
`,
  )(host, steps, { exports }, context)
  return {
    ...(loader as {
      dispose: () => Promise<unknown>
      drainAsyncWork: () => Promise<unknown> | undefined
      rollback: () => unknown
      failInitialization: (error: unknown) => {
        active: boolean
        error: any
        promise: Promise<void> | undefined
      }
      registered: () => boolean
      workerError: (error: unknown, threadId: number) => void
      crash: () => void
      parked: () => boolean
    }),
    steps,
    reads,
    liveIntervals: () => intervals.size,
  }
}

async function waitUntil(condition: () => boolean, label: string) {
  const deadline = Date.now() + 5000
  while (!condition()) {
    if (Date.now() > deadline) {
      throw new Error(`timed out waiting for ${label}`)
    }
    await new Promise((resolve) => setTimeout(resolve, 1))
  }
}

async function settleWithin(promise: Promise<unknown>, ms = 2000) {
  let timer: ReturnType<typeof setTimeout> | undefined
  const timeout = new Promise((resolve) => {
    timer = setTimeout(() => resolve({ pending: true }), ms)
  })
  try {
    return await Promise.race([
      promise.then(
        (value) => ({ value }),
        (error) => ({ error }),
      ),
      timeout,
    ])
  } finally {
    clearTimeout(timer)
  }
}

// The entry check only sees a crash that came first. A worker that dies while
// dispose() is waiting leaves the async-work drain polling a count the dead
// thread never releases, and its 1 ms timer plus the 50 ms keep-alive interval
// held the process open for good with the promise pending. The drain now stops
// on the next turn and the disposer rejects through the crash disposal.
test('node WASI disposal stops the async-work drain when a worker crashes mid-flight', async (t) => {
  const code = createWasiBinding('test', '@scope/test')
  const binding = createInflightWasiDisposal(code, {
    asyncWorkPending: 1,
    runtimeWorkPending: 0,
  })
  const first = binding.dispose()
  await waitUntil(() => binding.reads.asyncWork >= 5, 'the drain to poll')
  t.is(binding.liveIntervals(), 1, 'the keep-alive interval is armed')
  binding.crash()
  // A caller that arrives before the poll notices joins the same disposal.
  const joined = binding.dispose()
  const outcome: any = await settleWithin(first)
  t.falsy(outcome.pending, 'the original promise settles')
  t.true(outcome.error instanceof Error)
  t.is(outcome.error.message, CRASH_DISPOSAL_MESSAGE)
  t.is(joined, first)
  // Every later call gets the same promise, and it stays rejected.
  const later = binding.dispose()
  t.is(later, first)
  t.is(((await settleWithin(later)) as any).error, outcome.error)

  t.is(binding.liveIntervals(), 0, 'the keep-alive interval is cleared')
  const readsAfter = binding.reads.asyncWork
  await new Promise((resolve) => setTimeout(resolve, 20))
  t.is(binding.reads.asyncWork, readsAfter, 'the drain stopped polling')
  // Nothing re-entered the barrier, the context or the addon after the crash;
  // the port is released and the workers terminated exactly once.
  t.deepEqual(binding.steps, [
    'cancel',
    'interval set',
    'interval cleared',
    'port unref',
    'terminate',
  ])
})

// Same race one step later: the drain passed, the barrier's two-phase form
// began, and its poll waits for runtime work the dead thread still counts.
// `…_finish` would join that work and block this thread for good, so the
// barrier is left parked and never finished.
test('node WASI disposal stops the barrier poll when a worker crashes mid-flight', async (t) => {
  const code = createWasiBinding('test', '@scope/test')
  for (const workDrainsWithCrash of [false, true]) {
    const label = `work drains in the crash turn: ${workDrainsWithCrash}`
    const addon: Parameters<typeof createInflightWasiDisposal>[1] = {
      asyncWorkPending: 0,
      runtimeWorkPending: 1,
    }
    const binding = createInflightWasiDisposal(code, addon)
    const first = binding.dispose()
    await waitUntil(() => binding.reads.runtimeWork >= 5, 'the barrier to poll')
    t.true(binding.parked(), label)
    if (workDrainsWithCrash) {
      // The thread dies while the poll is reading, and the count it reads is
      // zero: the poll returns normally and would go straight on to
      // `…_finish`.
      await new Promise<void>((resolve) => {
        addon.onRuntimeWorkRead = () => {
          addon.onRuntimeWorkRead = undefined
          binding.crash()
          addon.runtimeWorkPending = 0
          resolve()
        }
      })
    } else {
      binding.crash()
    }
    const outcome: any = await settleWithin(first)
    t.falsy(outcome.pending, label)
    t.is(outcome.error?.message, CRASH_DISPOSAL_MESSAGE, label)
    t.is(binding.dispose(), first, label)
    t.false(binding.parked(), label)
    const readsAfter = binding.reads.runtimeWork
    await new Promise((resolve) => setTimeout(resolve, 20))
    t.is(binding.reads.runtimeWork, readsAfter, label)
    t.is(binding.liveIntervals(), 0, label)
    t.deepEqual(binding.steps, ['begin', 'port unref', 'terminate'], label)
  }
})

// Without a crash the same chain runs every step exactly as before and
// resolves; the keep-alive interval lives only as long as the drain.
test('node WASI disposal without a crash runs the whole chain on real timers', async (t) => {
  const code = createWasiBinding('test', '@scope/test')
  const addon = { asyncWorkPending: 1, runtimeWorkPending: 1 }
  const binding = createInflightWasiDisposal(code, addon)
  const first = binding.dispose()
  await waitUntil(() => binding.reads.asyncWork >= 3, 'the drain to poll')
  addon.asyncWorkPending = 0
  await waitUntil(() => binding.reads.runtimeWork >= 3, 'the barrier to poll')
  addon.runtimeWorkPending = 0
  t.deepEqual(await settleWithin(first), { value: undefined })
  t.deepEqual(binding.steps, [
    'cancel',
    'interval set',
    'interval cleared',
    'begin',
    'finish',
    'drain',
    'destroy',
    'terminate',
    'complete',
  ])
  t.is(binding.liveIntervals(), 0)
})

// The crash check fires only while a public disposal or the initialization
// rollback is in flight. A poll started by neither keeps polling.
test('node WASI crash abort leaves a poll outside disposal and rollback alone', async (t) => {
  const code = createWasiBinding('test', '@scope/test')
  const addon = { asyncWorkPending: 1, runtimeWorkPending: 0 }
  const binding = createInflightWasiDisposal(code, addon)
  const drain = binding.drainAsyncWork()
  t.truthy(drain)
  binding.crash()
  const readsAtCrash = binding.reads.asyncWork
  await waitUntil(
    () => binding.reads.asyncWork >= readsAtCrash + 5,
    'the drain to keep polling',
  )
  addon.asyncWorkPending = 0
  t.deepEqual(await settleWithin(drain!), { value: undefined })
  t.false(binding.steps.includes('terminate'))
  t.false(binding.steps.includes('port unref'))
})

// The initialization rollback runs the same drain as dispose(). A worker that
// died while it polled left the count above zero, and the rollback polled it
// forever with its timers holding the process open. It now stops, skips the
// barrier and the destroy, and lets the initialization error through with the
// crash attached.
test('node WASI initialization rollback stops its async-work drain when a worker crashes', async (t) => {
  const code = createWasiBinding('test', '@scope/test')
  const binding = createInflightWasiDisposal(code, {
    asyncWorkPending: 1,
    runtimeWorkPending: 0,
  })
  const initError = new Error('instantiate failed')
  const record = binding.failInitialization(initError)
  const rollback = record.promise
  t.truthy(rollback, 'the rollback waits for the drain')
  await waitUntil(() => binding.reads.asyncWork >= 5, 'the rollback to poll')
  t.is(binding.liveIntervals(), 1)
  binding.crash()
  t.falsy(((await settleWithin(rollback!)) as any).pending)

  // The error the loader threw is the initialization error, and the crash is
  // its cause.
  t.is(record.error, initError)
  t.true(record.error.cause instanceof Error)
  t.is(record.error.cause.message, CRASH_DISPOSAL_MESSAGE)
  t.false(record.active)
  t.true(binding.registered(), 'kept: the context was not destroyed')

  t.is(binding.liveIntervals(), 0, 'the keep-alive interval is cleared')
  const readsAfter = binding.reads.asyncWork
  await new Promise((resolve) => setTimeout(resolve, 20))
  t.is(binding.reads.asyncWork, readsAfter, 'the drain stopped polling')
  // No barrier, no settlement drain, no destroy: the port is released and the
  // workers are terminated once.
  t.deepEqual(binding.steps, [
    'cancel',
    'interval set',
    'interval cleared',
    'retain',
    'port unref',
    'terminate',
  ])

  // The worker's 'error' event arrives after the rollback ended: the crash
  // error it already attached gets the worker's error as its cause.
  t.is(record.error.cause.cause, undefined)
  const workerError = new Error('trap in worker')
  binding.workerError(workerError, 7)
  t.is(record.error.cause.cause, workerError)
  t.is(record.error.cause.workerThreadId, 7)
})

// Same race one step later: the barrier began and its poll waits for runtime
// work the dead thread still counts. `…_finish` would join that work, so the
// barrier stays parked and is never finished.
test('node WASI initialization rollback stops the barrier poll when a worker crashes', async (t) => {
  const code = createWasiBinding('test', '@scope/test')
  const binding = createInflightWasiDisposal(code, {
    asyncWorkPending: 0,
    runtimeWorkPending: 1,
  })
  const initError = new Error('instantiate failed')
  const record = binding.failInitialization(initError)
  const rollback = record.promise
  t.truthy(rollback)
  await waitUntil(() => binding.reads.runtimeWork >= 5, 'the barrier to poll')
  t.true(binding.parked())
  binding.crash()
  t.falsy(((await settleWithin(rollback!)) as any).pending)
  t.is(record.error, initError)
  t.is(record.error.cause?.message, CRASH_DISPOSAL_MESSAGE)
  t.false(binding.parked())
  const readsAfter = binding.reads.runtimeWork
  await new Promise((resolve) => setTimeout(resolve, 20))
  t.is(binding.reads.runtimeWork, readsAfter)
  t.deepEqual(binding.steps, ['begin', 'retain', 'port unref', 'terminate'])
})

// A thread that died before instantiation failed: the rollback does not enter
// wasm at all, and it stays synchronous, so the error the loader throws right
// away already carries the crash.
test('node WASI initialization rollback after an earlier crash skips wasm', (t) => {
  const code = createWasiBinding('test', '@scope/test')
  const binding = createInflightWasiDisposal(code, {
    asyncWorkPending: 1,
    runtimeWorkPending: 1,
  })
  binding.crash()
  const initError = new Error('instantiate failed')
  const record = binding.failInitialization(initError)
  t.is(record.promise, undefined, 'settled synchronously')
  t.is(record.error, initError)
  t.is(record.error.cause?.message, CRASH_DISPOSAL_MESSAGE)
  t.is(binding.reads.asyncWork, 0)
  t.is(binding.reads.runtimeWork, 0)
  t.deepEqual(binding.steps, ['port unref', 'terminate'])

  // An initialization error that already has a cause keeps it; the crash is
  // listed with the cleanup errors instead. The crash error is shared, and the
  // workers are not terminated a second time.
  const withCause = new Error('instantiate failed', {
    cause: new Error('link error'),
  })
  const second = binding.failInitialization(withCause)
  t.is(second.error, withCause)
  t.is(second.error.cause.message, 'link error')
  t.is(second.error.cleanupErrors[0], record.error.cause)
  t.deepEqual(binding.steps, ['port unref', 'terminate'])
})

// Without a crash the rollback runs every step exactly as before, resolves
// with no cleanup errors and leaves the initialization error untouched.
test('node WASI initialization rollback without a crash is unchanged', async (t) => {
  const code = createWasiBinding('test', '@scope/test')
  const addon = { asyncWorkPending: 1, runtimeWorkPending: 1 }
  const binding = createInflightWasiDisposal(code, addon)
  const initError = new Error('instantiate failed')
  const record = binding.failInitialization(initError)
  const rollback = record.promise
  t.truthy(rollback)
  await waitUntil(() => binding.reads.asyncWork >= 3, 'the drain to poll')
  addon.asyncWorkPending = 0
  await waitUntil(() => binding.reads.runtimeWork >= 3, 'the barrier to poll')
  addon.runtimeWorkPending = 0
  t.deepEqual(await settleWithin(rollback!), { value: undefined })
  t.is(record.error, initError)
  t.is(record.error.cause, undefined)
  t.is(record.error.cleanupErrors, undefined)
  t.false(binding.registered(), 'a clean rollback is not kept')
  t.deepEqual(binding.steps, [
    'cancel',
    'interval set',
    'interval cleared',
    'begin',
    'finish',
    'drain',
    'destroy',
    'terminate',
  ])
  t.is(binding.liveIntervals(), 0)
})

// The shared flag is raised before this thread has processed the worker's
// 'error' event, and once the workers are terminated emnapi ignores that event,
// so `_fatalError` was often still unset when the crash error was built and
// the cause was lost. The loader's own listener keeps the first error, and the
// crash error picks it up whenever it arrives.
test('node WASI crash error takes its cause from the worker error listener', async (t) => {
  const code = createWasiBinding('test', '@scope/test')

  // The event lands while the crash disposal is terminating the workers.
  {
    const binding = createInflightWasiDisposal(code, {
      asyncWorkPending: 1,
      runtimeWorkPending: 0,
    })
    const first = binding.dispose()
    await waitUntil(() => binding.reads.asyncWork >= 3, 'the drain to poll')
    binding.crash()
    const workerError = new Error('trap in worker')
    binding.workerError(workerError, 3)
    // Only the first error is kept.
    binding.workerError(new Error('second worker'), 4)
    const outcome: any = await settleWithin(first)
    t.is(outcome.error?.message, CRASH_DISPOSAL_MESSAGE)
    t.is(outcome.error.cause, workerError)
    t.is(outcome.error.workerThreadId, 3)
  }

  // The event lands after the disposal already rejected: the one shared crash
  // error is completed in place, so every holder of it sees the cause.
  {
    const binding = createInflightWasiDisposal(code, {
      asyncWorkPending: 1,
      runtimeWorkPending: 0,
    })
    const first = binding.dispose()
    await waitUntil(() => binding.reads.asyncWork >= 3, 'the drain to poll')
    binding.crash()
    const outcome: any = await settleWithin(first)
    t.is(outcome.error?.message, CRASH_DISPOSAL_MESSAGE)
    t.is(outcome.error.cause, undefined)
    const workerError = new Error('trap in worker')
    binding.workerError(workerError, 9)
    t.is(outcome.error.cause, workerError)
    t.is(outcome.error.workerThreadId, 9)
    const later: any = await settleWithin(binding.dispose())
    t.is(later.error, outcome.error)
  }
})

test('WASI loaders without the crash latch keep their disposal polls unchanged', (t) => {
  const loaders = {
    'threadless node': createWasiBinding(
      'test',
      '@scope/test',
      4000,
      65536,
      false,
    ),
    'threadless browser': createWasiBrowserBinding(
      'test-wasi',
      4000,
      65536,
      false,
      false,
      false,
      false,
      false,
    ),
  }
  for (const [label, code] of Object.entries(loaders)) {
    t.false(code.includes('__abortWasiDisposalIfThreadCrashed'), label)
    t.false(code.includes('__settleWasiDisposalAfterThreadCrash'), label)
    t.false(code.includes('finishCleanupUnlessCrashed'), label)
    t.false(code.includes('__wasiInitializationRollbackActive'), label)
    t.false(code.includes('__runWasiInitializationRollbackSteps'), label)
    t.false(
      code.includes('__rollbackWasiInitializationAfterThreadCrash'),
      label,
    )
    t.false(code.includes('__getWasiThreadCrashError'), label)
    t.false(code.includes('__recordWasiThreadCrashError'), label)
    t.false(code.includes('__readWasiThreadCrashReport'), label)
    t.true(code.includes('function __rollbackWasiInitialization() {\n'), label)
    t.true(
      generatedFunction(code, '__prepareWasmEnvCleanupWithTurns').includes(
        '  })().then(finishCleanup, finishCleanup)\n',
      ),
      label,
    )
  }
  // Both threaded loaders (Node and browser) check the latch in every disposal
  // poll and step, and in the rollback's steps.
  for (const [label, threaded] of [
    ['threaded node', createWasiBinding('test', '@scope/test')],
    ['threaded browser', createWasiBrowserBinding('test-wasi')],
  ] as const) {
    for (const name of [
      '__drainWasiAsyncWork',
      '__prepareWasmEnvCleanupWithTurns',
      '__cleanUpWasmEnvForWasiDisposal',
      '__drainWasmEnvForWasiDisposal',
      '__continueWasiDisposal',
      '__destroyContextForWasiRollback',
    ]) {
      t.true(
        generatedFunction(threaded, name).includes(
          '__abortWasiDisposalIfThreadCrashed()',
        ),
        `${label}: ${name}`,
      )
    }
    const steps = generatedFunction(
      threaded,
      '__runWasiInitializationRollbackSteps',
    )
    t.is(
      steps.split('    __abortWasiDisposalIfThreadCrashed()\n').length - 1,
      2,
      `${label}: before the barrier and before the settlement drain`,
    )
  }
})

test('node WASI loader shares the crash flag with its pool workers', (t) => {
  const code = createWasiBinding('test', '@scope/test')
  const createWorker = generatedFunction(code, '__createWasiWorker')
  t.true(createWorker.includes('crashFlag: __wasiThreadCrashFlag,'))
  t.true(createWorker.includes('crashReport: __wasiThreadCrashReport,'))
  const onCreateWorker = code.slice(
    code.indexOf('onCreateWorker() {'),
    code.indexOf('return worker\n', code.indexOf('onCreateWorker() {')),
  )
  t.true(
    onCreateWorker.includes("worker.on('error', (error) => {"),
    'the loader has to see a worker error even when the worker never set the flag',
  )
  t.true(onCreateWorker.includes('__wasiThreadCrashed = true'))
  t.true(
    onCreateWorker.includes(
      '__recordWasiThreadCrashError(error, worker.threadId)',
    ),
    'and keeps the error it carries for the crash error',
  )
})

// The threadless flavor has no pool workers and must not reference the latch:
// a name the exit listener cannot resolve would throw on every process exit.
test('threadless node WASI loader keeps its exit teardown unconditional', (t) => {
  const code = createWasiBinding('test', '@scope/test', 4000, 65536, false)
  t.false(code.includes('__hasWasiThreadCrashed'))
  t.false(code.includes('__wasiThreadCrash'))
  t.false(code.includes('SharedArrayBuffer'))
  t.true(generatedFunction(code, '__disposeWasiBindingAtExit').length > 0)
  t.false(code.includes('__disposeWasiBindingAfterThreadCrash'))
  t.false(code.includes('__releaseEmnapiWaitingRequestHandle'))
  t.true(
    generatedFunction(code, '__disposeWasiBinding').startsWith(
      'function __disposeWasiBinding() {\n  if (__wasiDisposePromise) {\n',
    ),
  )
})

// Threaded browser loader has the full crash latch; threadless browser loader
// stays completely free of SharedArrayBuffer, Worker, and crash-latch identifiers.
test('browser WASI loader crash latch is present only when threads=true', (t) => {
  const threaded = createWasiBrowserBinding(
    'test-wasi',
    4000,
    65536,
    false,
    false,
    false,
    false,
    true,
  )
  t.true(threaded.includes('__hasWasiThreadCrashed'))
  t.true(threaded.includes('__disposeWasiBindingAfterThreadCrash'))
  t.true(threaded.includes('__wasiSetImmediate'))
  t.true(
    generatedFunction(threaded, '__wasiSetImmediate').includes(
      '__scheduleMacrotask(',
    ),
  )
  t.false(
    generatedFunction(threaded, '__wasiSetImmediate').includes('setImmediate('),
    'browser __wasiSetImmediate must never call bare setImmediate',
  )

  const threadless = createWasiBrowserBinding(
    'test-wasi',
    4000,
    65536,
    false,
    false,
    false,
    false,
    false,
  )
  t.false(threadless.includes('__hasWasiThreadCrashed'))
  t.false(threadless.includes('__disposeWasiBindingAfterThreadCrash'))
  t.false(threadless.includes('__wasiThreadCrash'))
  t.false(threadless.includes('__wasiSetImmediate'))
  t.false(threadless.includes('__wasiReentryClosed'))
  t.false(threadless.includes('SharedArrayBuffer'))
  t.false(threadless.includes('new Worker('))
})

test('threaded browser WASI loader supports crash-latch disposal, rollback, macrotask __wasiSetImmediate, timer release, and crash report round-trip', async (t) => {
  const code = createWasiBrowserBinding(
    'test-wasi',
    4000,
    65536,
    false,
    false,
    false,
    false,
    true,
    'wasm32-wasi',
    true,
  )
  assertValidJS(t, code, 'threaded browser + asyncRuntime')

  // 1. In-flight disposal crash abort during async-work drain
  {
    const latchStart = code.indexOf('const __wasiThreadCrashFlag = ')
    const latchState = code.slice(
      latchStart,
      code.indexOf('let __wasiThreadCrashed = false\n', latchStart) +
        'let __wasiThreadCrashed = false\n'.length,
    )
    const steps: string[] = []
    const reads = { asyncWork: 0 }
    const addon = { asyncWorkPending: 1 }
    const browserBinding = new Function(
      'steps',
      'reads',
      'addon',
      `
let __wasiDisposed = false
let __wasiDisposePromise
let __wasiThreadCrashDisposePromise
let __wasiReentryClosed = false
let __wasiAsyncWorkDrainPromise
let __emnapiWasmEnvCleanupPrepared = false
let __emnapiWasmEnvCleanupPreparing = false
let __emnapiWasmEnvCleanupYielding = false
let __emnapiWasmEnvCleanupRan = false
let __finishParkedWasmEnvCleanup
let __completeWasiDisposal = function () {}
let __retainWasiRollbackForRetry = function () { steps.push('retain') }
const __napiInstance = {
  exports: {
    napi_wasm_async_work_pending() { reads.asyncWork++; return addon.asyncWorkPending },
    napi_wasm_cancel_pending_async_work() { steps.push('cancel') },
  },
}
let __emnapiContext
${latchState}
const __WASI_ASYNC_WORK_POLL_INTERVAL_MS = 1
function __getWasiThreadManager() { return { terminateWorker() {} } }
function __isThenable(v) { return v !== null && typeof v === 'object' && typeof v.then === 'function' }
function __scheduleMacrotask(cb) { setTimeout(cb, 0) }
function __scheduleTimer(cb, ms) { setTimeout(cb, ms) }
function __keepEventLoopAliveUntil(p) { return p }
function __prepareWasmEnvCleanupWithTurns() { steps.push('prepare') }
function __drainWasmEnvCleanup() { steps.push('drain') }
function __destroyEmnapiContext() { steps.push('destroy') }
function __releaseCurrentThreadHostTimers() { steps.push('release host timers') }
function __terminateWasiWorkers() { steps.push('terminate'); return Promise.resolve() }
${generatedFunction(code, '__createCleanupError')}
${generatedFunction(code, '__attachCleanupErrors')}
${generatedFunction(code, '__hasWasiThreadCrashed')}
${generatedFunction(code, '__getWasiThreadManagerFatalError')}
${generatedFunction(code, '__readWasiThreadCrashReport')}
${generatedFunction(code, '__recordWasiThreadCrashError')}
${generatedFunction(code, '__getWasiThreadCrashError')}
${generatedFunction(code, '__fillWasiThreadCrashError')}
${generatedFunction(code, '__releaseEmnapiWaitingRequestHandle')}
${generatedFunction(code, '__abortEmnapiContextAfterThreadCrash')}
${generatedFunction(code, '__disposeWasiBindingAfterThreadCrash')}
${generatedFunction(code, '__abortWasiDisposalIfThreadCrashed')}
${generatedFunction(code, '__settleWasiDisposalAfterThreadCrash')}
${generatedFunction(code, '__drainWasiAsyncWork')}
${generatedFunction(code, '__finishWasiDisposal')}
${generatedFunction(code, '__continueWasiDisposal')}
${generatedFunction(code, '__drainWasmEnvForWasiDisposal')}
${generatedFunction(code, '__cleanUpWasmEnvForWasiDisposal')}
${generatedFunction(code, '__startWasiDisposal')}
${generatedFunction(code, '__disposeWasiBinding')}
${generatedFunction(code, '__finishWasiInitializationRollback')}
${generatedFunction(code, '__destroyContextForWasiRollback')}
${generatedFunction(code, '__retainFailedWasiRollback')}
${generatedFunction(code, '__runWasiInitializationRollbackSteps')}
${generatedFunction(code, '__rollbackWasiInitialization')}
${generatedFunction(code, '__rollbackWasiInitializationAfterThreadCrash')}
return {
  dispose: __disposeWasiBinding,
  rollback: __rollbackWasiInitialization,
  crashFlag: __wasiThreadCrashFlag,
  crashReport: __wasiThreadCrashReport,
  crashError: __getWasiThreadCrashError,
}
`,
    )(steps, reads, addon)

    // Wire real browser worker crash hook to the browser loader's crashFlag & crashReport.
    const workerCode = createWasiBrowserWorkerBinding(false, false)
    const workerBridge = workerCode.slice(
      workerCode.indexOf('let __crashFlag\n'),
    )
    const workerGlobals: { onmessage?: (e: { data: unknown }) => void } = {}
    const workerHandler = {
      beforeReportError() {},
      handle() {},
    }
    new Function('handler', 'globalThis', workerBridge)(
      workerHandler,
      workerGlobals,
    )
    workerGlobals.onmessage!({
      data: {
        __napiRsCrashFlag: browserBinding.crashFlag,
        __napiRsCrashReport: browserBinding.crashReport,
      },
    })

    const disposePromise = browserBinding.dispose()
    await waitUntil(() => reads.asyncWork >= 3, 'browser drain to poll')
    // Simulate browser worker dying mid-disposal
    workerHandler.beforeReportError(new Error('browser worker panic'), 'start')
    const err = await t.throwsAsync(() => disposePromise)
    t.is(err?.message, CRASH_DISPOSAL_MESSAGE)
    t.is((err?.cause as Error | undefined)?.message, 'browser worker panic')
    t.is(
      (err as Error & { workerThreadId?: number }).workerThreadId,
      undefined,
      'browser worker threadId 0 leaves workerThreadId undefined',
    )
    t.deepEqual(steps, ['cancel', 'release host timers', 'terminate'])

    // Initialization rollback after crash skips wasm and returns [crashError].
    const rollbackErrors = browserBinding.rollback()
    t.true(Array.isArray(rollbackErrors))
    t.is(rollbackErrors.length, 1)
    t.is(rollbackErrors[0], browserBinding.crashError())
  }

  // 2. Browser __wasiSetImmediate runs via __scheduleMacrotask when setImmediate is undefined
  {
    const scheduleDeclStart = code.indexOf('const __scheduleMacrotask = ')
    const scheduleDecl = code.slice(
      scheduleDeclStart,
      code.indexOf('\n})()\n', scheduleDeclStart) + '\n})()\n'.length,
    )
    const gate = generatedFunction(code, '__wasiSetImmediate')
    const ran: string[] = []
    const runGate = new Function(
      'setImmediate',
      'globalThis',
      'ran',
      `
let __wasiReentryClosed = false
let __crashed = false
function __hasWasiThreadCrashed() { return __crashed }
${scheduleDecl}
${gate}
return {
  schedule: __wasiSetImmediate,
  crash() { __crashed = true },
  close() { __wasiReentryClosed = true },
}
`,
    )(undefined, { setTimeout }, ran)

    await new Promise<void>((resolve) => {
      runGate.schedule(() => {
        ran.push('before-close')
        resolve()
      })
    })
    // Callback queued before worker raises shared crash flag (even while
    // __wasiReentryClosed is still false) must be dropped on its turn.
    runGate.schedule(() => {
      ran.push('after-crash-before-close')
    })
    runGate.crash()
    await new Promise((resolve) => setTimeout(resolve, 15))
    runGate.close()
    runGate.schedule(() => {
      ran.push('after-close')
    })
    await new Promise((resolve) => setTimeout(resolve, 15))
    t.deepEqual(ran, ['before-close'])
  }
})

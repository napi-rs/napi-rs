import { EventEmitter } from 'node:events'

import test from 'ava'

import {
  createWasiBinding,
  createWasiBrowserBinding,
  createWasiDeferredBrowserBinding,
} from '../../templates/load-wasi-template.js'
import {
  assertValidJS,
  asyncRuntimeDeferredCode,
  asyncRuntimeLoaderCases,
  generatedFunction,
} from './helpers.js'

const wasiLoaderCases: Array<{ name: string; code: string }> = [
  { name: 'node cjs', code: createWasiBinding('test', '@scope/test') },
  {
    name: 'node cjs threadless',
    code: createWasiBinding('test', '@scope/test', 4000, 65536, false),
  },
  { name: 'browser esm', code: createWasiBrowserBinding('test') },
  { name: 'deferred/workerd', code: createWasiDeferredBrowserBinding('test') },
  ...asyncRuntimeLoaderCases.map(({ name, code }) => ({
    name: `${name} + asyncRuntime`,
    code,
  })),
  {
    name: 'deferred/workerd + asyncRuntime',
    code: asyncRuntimeDeferredCode,
  },
]

// The flag is off by default, so every existing generated loader keeps its
// current bytes when a project bumps the CLI. The six template snapshots are
// the byte-level proof; this is the cheap named regression net.
for (const { name, code } of [
  { name: 'node cjs', code: createWasiBinding('test', '@scope/test') },
  { name: 'browser esm', code: createWasiBrowserBinding('test') },
  { name: 'deferred/workerd', code: createWasiDeferredBrowserBinding('test') },
]) {
  test(`asyncRuntime is off by default: ${name}`, (t) => {
    t.false(code.includes('@napi-rs/async-runtime'))
    t.false(code.includes('__disposeCurrentThreadHosts'))
    t.false(code.includes('installCurrentThreadHosts'))
  })
}

for (const { name, code, install } of asyncRuntimeLoaderCases) {
  test(`asyncRuntime loader installs and tears down the hosts: ${name}`, (t) => {
    assertValidJS(t, code, name)
    t.true(code.includes(install))
    // The package owns the seven-export / contract-v4 / liveness / rollback
    // checks; the loader must not re-implement any of them.
    t.true(code.includes('__installCurrentThreadHosts('))
    t.false(code.includes('reserveCurrentThreadHostRegistration'))
    t.false(code.includes('getCurrentThreadTaskHostContractVersion'))

    // Install runs after the dispose symbol is published and INSIDE the try,
    // so a mismatch throw reaches the existing rollback.
    const installIndex = code.indexOf(
      '__currentThreadHostsDisposer = __installCurrentThreadHosts(',
    )
    t.true(
      installIndex > code.indexOf('__publishWasiDispose(__napiModule.exports)'),
    )
    t.true(
      installIndex < code.indexOf('\n} catch (error) {\n', installIndex - 1),
    )

    // Teardown runs before the context is destroyed, on every path, because
    // __destroyEmnapiContext is the single funnel dispose()/rollback/'exit'
    // all reach.
    const destroyBody = code.slice(
      code.indexOf('function __destroyEmnapiContext() {'),
      code.indexOf('function __terminateWasiWorkers() {'),
    )
    t.true(destroyBody.includes('__disposeCurrentThreadHosts()'))
    t.true(
      destroyBody.indexOf('__disposeCurrentThreadHosts()') <
        destroyBody.indexOf('__emnapiContext.destroy()'),
    )
    // …and after the drain: __startWasiDisposal prepares + drains before it
    // ever calls __continueWasiDisposal -> __destroyEmnapiContext.
    t.false(destroyBody.includes('__drainWasmEnvCleanup'))
  })
}

// `@emnapi/wasi-threads` records a worker exit as expected only when ITS thread
// manager performed the termination. A bare `worker.terminate()` reaches the
// manager's own 'exit' listener, which reports the exit as a worker failure and
// rethrows inside the emit — aborting the `once('exit')` that backs the
// terminate promise, so `dispose()` never settles.
for (const { name, code } of [
  { name: 'node cjs', code: createWasiBinding('test', '@scope/test') },
  { name: 'browser esm', code: createWasiBrowserBinding('test') },
]) {
  test(`pool workers are terminated through the thread manager: ${name}`, (t) => {
    const start = code.indexOf('function __terminateWasiWorkers() {')
    t.true(start > 0)
    const body = code.slice(
      start,
      code.indexOf('function __finishWasiDisposal() {'),
    )
    const mark = body.indexOf('result = threadManager.terminateWorker(worker)')
    const terminate = body.indexOf('result = worker.terminate()')
    t.true(terminate > 0)
    t.true(mark > 0, 'the termination has to be marked on the thread manager')
    t.true(mark < terminate, 'and marked before the worker is terminated')
    // Terminated a second time only when the manager returned no promise
    // (@emnapi/wasi-threads before 2.3.0).
    t.true(
      body.includes(
        '      if (!__isThenable(result)) {\n        result = worker.terminate()\n      }\n',
      ),
    )
    // Not `terminateAllThreads()`: it recreates the pool it just shut down.
    t.false(body.includes('terminateAllThreads'))
    // `terminateWorker` leaves a reporter behind that logs every message still
    // queued on the port, which Node flushes on exit.
    t.true(body.includes('worker.onmessage = undefined'))
    // The manager is resolved through the helper, not read off `__napiModule`:
    // the rollback runs on the one path where that binding was never assigned.
    t.true(body.includes('const threadManager = __getWasiThreadManager()'))
    t.false(body.includes('__napiModule.PThread'))
  })
}

// The pool workers are unreferenced on purpose, and emnapi unreferences them
// again when one reports `async-thread-ready`, so a pending termination has no
// handle of its own to hold the loop open with.
for (const { name, code } of [
  { name: 'node cjs', code: createWasiBinding('test', '@scope/test') },
  { name: 'browser esm', code: createWasiBrowserBinding('test') },
]) {
  test(`a pending termination holds the event loop open: ${name}`, (t) => {
    const body = code.slice(
      code.indexOf('function __terminateWasiWorkers() {'),
      code.indexOf('function __finishWasiDisposal() {'),
    )
    t.true(
      body.includes(
        '__keepEventLoopAliveUntil(Promise.all(pending)).then(finish)',
      ),
      'the terminate promises have to be awaited under a keep-alive',
    )
    // …and the keep-alive is released the moment the work settles, so it can
    // never outlive the disposal that asked for it.
    const keepAlive = code.slice(
      code.indexOf('function __keepEventLoopAliveUntil(work) {'),
    )
    t.true(keepAlive.indexOf('clearTimer(timer)') > 0)
    t.true(keepAlive.indexOf('release()') < keepAlive.indexOf('return value'))
    // Nothing puts the stubbed `ref` functions back: doing so is what raced
    // emnapi's own unreference.
    t.false(code.includes('__wasiWorkerRefRestorers'))
    t.false(code.includes('__restoreWasiWorkerRef'))
  })
}

test('the node loader keeps its pool workers unreferenced for life', (t) => {
  const code = createWasiBinding('test', '@scope/test')
  t.true(code.includes('worker[kPublicPort].ref = () => {}'))
  t.true(code.includes('worker[kHandle].ref = () => {}'))
  t.true(code.includes('worker.unref()'))
  // An idle binding must not hold the process open, and disposal does not
  // reverse that — `__keepEventLoopAliveUntil` covers the termination instead.
  t.false(code.includes('.ref = publicPortRef'))
  t.false(code.includes('.ref = handleRef'))
})

// `examples/custom-async-runtime` asserts a threadless loader never mentions
// `Worker`, so nothing in the *shared* prelude may name the class — comments
// included. That lane needs a wasm build to fail; this does not.
for (const { name, code } of [
  {
    name: 'node cjs threadless',
    code: createWasiBinding('test', '@scope/test', 4000, 65536, false),
  },
  {
    name: 'browser esm threadless',
    code: createWasiBrowserBinding(
      'test',
      4000,
      65536,
      false,
      false,
      false,
      false,
      false,
    ),
  },
  { name: 'deferred/workerd', code: createWasiDeferredBrowserBinding('test') },
]) {
  test(`threadless loaders never name Worker: ${name}`, (t) => {
    t.notRegex(code, /\bWorker\b/)
    t.notRegex(code, /node:worker_threads/)
  })
}

// `napi_prepare_wasm_env_cleanup` only *queues* the promise settlements of the
// tasks it cancels: `napi_call_threadsafe_function` appends to the
// threadsafe-function queue, and @emnapi/core dispatches that queue from a
// macrotask two coalescing turns later. `Context.destroy()` then drains the
// queue with a null env and discards it. Measured against @emnapi/core
// 2.0.0-alpha.3: zero microtask checkpoints ever deliver the settlement, and it
// takes exactly two macrotask turns.
//
// So a loader that emits the barrier and `destroy()` back to back strands
// exactly the promises the barrier exists to settle, and it does so silently.
// `examples/custom-async-runtime` covers the hand-written loader and the two
// emitted flavors it builds (node cjs threadless, deferred/workerd)
// behaviorally; the other flavors are never instantiated by any test, so assert
// the shape here as well.
for (const { name, code } of wasiLoaderCases) {
  test(`WASI loader waits for queued settlements before destroy: ${name}`, (t) => {
    t.true(
      code.includes('napi_prepare_wasm_env_cleanup'),
      'loader must run the pre-teardown barrier',
    )
    t.true(
      code.includes('napi_wasm_env_cleanup_pending'),
      'loader must poll napi_wasm_env_cleanup_pending; without it the barrier queues settlements that Context.destroy() then discards',
    )
    t.true(
      code.includes('__drainWasmEnvCleanup'),
      'loader must call the settlement drain on its disposal path',
    )
    t.true(
      code.includes('__scheduleMacrotask'),
      'the drain must yield real macrotask turns; microtask checkpoints never let the emnapi dispatch run',
    )
    // Initialization rollback is the same hazard, one step earlier. Registration
    // runs with a live environment, so a module-init hook can start a task and
    // *then* return an error; the barrier cancels the task and queues its
    // rejection, and a rollback that destroys the context in the same turn
    // discards it — stranding a promise that already escaped into JavaScript.
    t.true(
      initializationRollbackBody(code).includes(
        DRAIN_CALL_BY_ROLLBACK_FLAVOR[
          code.includes(EAGER_ROLLBACK_SIGNATURE) ? 'eager' : 'deferred'
        ],
      ),
      'initialization rollback must drain queued settlements before destroying the context',
    )
  })
}

const EAGER_ROLLBACK_SIGNATURE = 'function __rollbackWasiInitialization() {'
// The threaded node loader keeps the rollback's body under this name and makes
// `__rollbackWasiInitialization` the wrapper that stops it after a crash.
const LATCHED_ROLLBACK_SIGNATURE =
  'function __runWasiInitializationRollbackSteps() {'
const DEFERRED_ROLLBACK_SIGNATURE = "__lifecycleState = 'failed'"
const DRAIN_CALL_BY_ROLLBACK_FLAVOR = {
  eager: '__drainWasmEnvCleanup',
  deferred: '__prepareForDisposal',
} as const

/**
 * The body of a loader's initialization-failure path: `__rollbackWasiInitialization`
 * (its steps, in the threaded node loader) for the eager loaders, `__createInstance`'s catch for the deferred one.
 * Sliced rather than searched whole-file, so a drain that only runs on the
 * ordinary disposal path cannot satisfy the assertion.
 */
function initializationRollbackBody(code: string): string {
  const latchedStart = code.indexOf(LATCHED_ROLLBACK_SIGNATURE)
  const eagerStart =
    latchedStart !== -1 ? latchedStart : code.indexOf(EAGER_ROLLBACK_SIGNATURE)
  if (eagerStart !== -1) {
    return code.slice(eagerStart, code.indexOf('\n}', eagerStart))
  }
  const deferredStart = code.indexOf(DEFERRED_ROLLBACK_SIGNATURE)
  return code.slice(deferredStart, code.indexOf('throw error', deferredStart))
}

/**
 * The body of `__startWasiDisposal`, sliced so that "the drain runs on the
 * disposal path" cannot be satisfied by a call somewhere else in the file.
 */
function disposalStartBody(code: string): string {
  const start = code.indexOf(DISPOSAL_START_SIGNATURE)
  return start === -1 ? '' : code.slice(start, code.indexOf('\n}', start))
}

const DISPOSAL_START_SIGNATURE = 'function __startWasiDisposal() {'

/**
 * `napi_async_work` is the one thing the settlement barrier above does not
 * cover. The eager loaders drain it from the shared prelude; the
 * deferred/workerd loader carries its own per-instance lifecycle and drains it
 * there, so both are asserted — just against different function names.
 */
const eagerWasiLoaderCases = wasiLoaderCases.filter(({ code }) =>
  code.includes(EAGER_ROLLBACK_SIGNATURE),
)
const deferredWasiLoaderCases = wasiLoaderCases.filter(
  ({ code }) => !code.includes(EAGER_ROLLBACK_SIGNATURE),
)

test('every WASI loader case is either eager or deferred', (t) => {
  t.is(
    eagerWasiLoaderCases.length + deferredWasiLoaderCases.length,
    wasiLoaderCases.length,
  )
  t.true(deferredWasiLoaderCases.length >= 2)
})

for (const { name, code } of deferredWasiLoaderCases) {
  test(`deferred WASI loader drains outstanding async work before teardown: ${name}`, (t) => {
    t.true(
      code.includes('napi_wasm_async_work_pending'),
      'the deferred loader instantiates the same async-work plugin, so it strands the same work',
    )
    t.true(
      code.includes('napi_wasm_cancel_pending_async_work'),
      'threadless work is always queued rather than executing, so cancellation is what bounds the wait',
    )
    t.regex(
      code,
      /typeof __pending !== 'function' \|\|\s*typeof __cancelPending !== 'function'/,
      'loader must feature-detect both exports',
    )
    // Per instance, from that instance's own exports: two instances have
    // separate registries and must not wait on each other.
    t.true(
      code.includes('__drainInstanceAsyncWork(__napiInstance)'),
      'the drain must read the disposing instance, not a module-global one',
    )
    // Both teardown paths destroy the environment those completions need.
    const disposal = code.slice(
      code.indexOf('const __runInstanceDisposal'),
      code.indexOf('let __instanceDisposePromise'),
    )
    t.true(
      disposal.includes('__drainInstanceAsyncWork'),
      'per-instance disposal must drain outstanding async work',
    )
    t.true(
      initializationRollbackBody(code).includes('__drainInstanceAsyncWork'),
      'the initialization-failure path must drain it too',
    )
  })
}

test('the eager loader cases are the ones that share the disposal prelude', (t) => {
  // Guards the filter above: a prelude change that stopped emitting the eager
  // rollback would silently empty the loop below instead of failing.
  t.true(eagerWasiLoaderCases.length >= 4)
})

for (const { name, code } of eagerWasiLoaderCases) {
  test(`WASI loader drains outstanding async work before teardown: ${name}`, (t) => {
    t.true(
      code.includes('napi_wasm_async_work_pending'),
      'loader must poll the addon for outstanding async work; nothing about it is observable from JavaScript in a threaded build',
    )
    t.true(
      code.includes('napi_wasm_cancel_pending_async_work'),
      'loader must cancel work that has not started, or disposal waits for the whole queue instead of only what is running',
    )
    // Both exports are optional, exactly like the settlement handshake: an
    // addon built against a napi crate that predates them must keep loading and
    // disposing as it does today.
    t.regex(
      code,
      /typeof pending !== 'function' \|\| typeof cancelPending !== 'function'/,
      'loader must feature-detect both exports',
    )
    // The wait is a real referenced timer, not a macrotask spin: the addon is
    // polled, so a zero-delay turn would burn the loop instead of yielding it.
    t.true(
      code.includes(
        '__scheduleTimer(resolve, __WASI_ASYNC_WORK_POLL_INTERVAL_MS)',
      ),
      'the async-work wait must yield with a real timer',
    )
    t.true(
      disposalStartBody(code).includes('__drainWasiAsyncWork'),
      'disposal must drain outstanding async work',
    )
    // Ordering is the whole point: the completion callbacks run addon code, and
    // the barrier, `Context.destroy()` and the termination each take that away.
    t.false(
      disposalStartBody(code).includes('__prepareWasmEnvCleanup'),
      'the async-work drain must run before the barrier, not beside it',
    )
    t.true(
      initializationRollbackBody(code).includes('__drainWasiAsyncWork'),
      'initialization rollback tears down the same things and needs the same drain',
    )
  })
}

// `napi_prepare_wasm_env_cleanup` waits: it returns only once the addon's async
// runtime has quiesced, and on a threaded artifact the work it waits for can be
// waiting for a JavaScript turn from the very thread the export runs on — which
// never comes, because that thread is inside the export. The addon exposes the
// same teardown as `…_begin` / `napi_wasm_runtime_work_pending` / `…_finish` so
// a loader can put real turns in the middle. Every shape that can yield has to
// use it, and every shape has to keep working against an addon that has no such
// exports.
const TWO_PHASE_BARRIER_BY_FLAVOR = {
  eager: {
    detect:
      /if \(typeof begin !== 'function' \|\|\s*typeof finish !== 'function'\) \{/,
    poll: '}, __WASM_RUNTIME_WORK_POLL_INTERVAL_MS)',
    finish: '.then(finishCleanup, finishCleanup)',
    fallback: '__prepareWasmEnvCleanup()',
    report: '__reportUnreachedWasmEnvSettlements()',
    // The closer a caller that cannot yield uses to end a parked handshake,
    // and the point at which the poll publishes it.
    parked: '__finishParkedWasmEnvCleanup',
    publishParked: '__finishParkedWasmEnvCleanup = finishCleanup',
    clearParked: '__finishParkedWasmEnvCleanup = undefined',
  },
  deferred: {
    detect:
      /if \(typeof __begin !== 'function' \|\|\s*typeof __finish !== 'function'\) \{/,
    poll: '}, __WASM_RUNTIME_WORK_POLL_INTERVAL_MS)',
    finish: `return __pollWasmRuntimeWork(__workPending).then(
      __finishEnvCleanup,
      __finishEnvCleanup,
    )`,
    fallback: '__prepareEnvCleanup()',
    report: '__reportUnreachedSettlements()',
    parked: '__finishParkedEnvCleanup',
    publishParked: '__finishParkedEnvCleanup = __finishEnvCleanup',
    clearParked: '__finishParkedEnvCleanup = undefined',
  },
} as const

for (const { name, code } of wasiLoaderCases) {
  const barrier =
    TWO_PHASE_BARRIER_BY_FLAVOR[
      code.includes(EAGER_ROLLBACK_SIGNATURE) ? 'eager' : 'deferred'
    ]
  test(`WASI loader polls the two-phase wasm env cleanup: ${name}`, (t) => {
    t.true(
      code.includes('napi_prepare_wasm_env_cleanup_begin'),
      'loader must start the teardown without joining',
    )
    t.true(
      code.includes('napi_wasm_runtime_work_pending'),
      'loader must poll the runtime between the two halves; without it there is nothing to wait on',
    )
    t.true(
      code.includes('napi_prepare_wasm_env_cleanup_finish'),
      'loader must still join: finish is the call that owes quiescence',
    )
    // Optional, exactly like every other export in this teardown: an addon
    // built against a napi crate that predates the split keeps the single
    // blocking call.
    t.regex(code, barrier.detect, 'the split must be feature-detected')
    t.true(
      code.includes(barrier.fallback),
      'a loader that finds no split must fall back to the single call',
    )
    // Unbounded, and deliberately so. The only way to end the poll early is to
    // call `…_finish`, which joins on the JavaScript thread — the very thread
    // the work it joins may be waiting for a turn from — so a budget would not
    // end that wait, it would only move it somewhere the thread can no longer
    // be reached. Same reason the async-work drain has no deadline. A host that
    // breaks the "no blocking closure may wait on a JavaScript turn" rule keeps
    // its disposal promise pending instead of wedging the thread.
    t.false(
      code.includes('__WASM_RUNTIME_DRAIN_TURNS'),
      'the poll must not carry a turn budget',
    )
    t.is(
      code.split('for (;;) {').length - 1,
      1,
      'the poll must be an unbounded loop',
    )
    t.true(
      code.includes(barrier.poll),
      'the poll must yield with a real referenced timer, not a macrotask spin',
    )
    // `__scheduleTimer` falls back to the macrotask scheduler when `setTimeout`
    // is missing or throws — but not when it is present, returns a handle and
    // never fires (fake timers; a host whose timers belong to an IO context
    // that is gone). With no budget left to bail the poll out, that host would
    // park it forever. Arm both until timers have actually arrived, then pace
    // on the timer alone rather than spinning the zero-delay queue.
    //
    // Whether they arrive is a property of the poll, never of the module: a
    // host can lose its timers between two disposals, and in the deferred
    // shape every instance shares this module — one healthy instance must not
    // disarm the fallback for the next one.
    t.false(
      code.includes('let __wasmRuntimePollTimerArrived'),
      'the pacing state must not outlive the poll that learned it',
    )
    t.is(
      code.split('function __createWasmRuntimePollPace()').length - 1,
      1,
      'one definition of the pacing state',
    )
    t.is(
      code.split('__createWasmRuntimePollPace()').length - 1,
      2,
      'and exactly one caller: the poll loop, which owns it for its own run',
    )
    const yieldStart = code.indexOf('function __yieldWasmRuntimePollTurn(')
    t.true(yieldStart > 0, 'the poll must yield through one shared turn helper')
    const yieldTurn = code.slice(yieldStart, code.indexOf('\n}\n', yieldStart))
    t.true(
      yieldTurn.includes('__scheduleTimer(') &&
        yieldTurn.includes('__scheduleMacrotask('),
      'an undecided turn must arm both primitives, so an inert setTimeout cannot park the poll',
    )
    t.true(
      yieldTurn.includes('pace.arrivals++'),
      'the timer callback must count that timers work on this host',
    )
    t.true(
      yieldTurn.includes(
        'pace.arrivals < __WASM_RUNTIME_WORK_POLL_TRUSTED_ARRIVALS',
      ),
      'and one arrival must not be enough: it can be a timer armed before the host stopped running them',
    )
    // A poll that has settled onto the timer alone has nothing left to fall
    // back on if the timers stop mid-poll — the turn that armed the dead timer
    // is the turn that parks, and a parked poll schedules nothing that could
    // notice. Every turn keeps a longer timer outstanding for that.
    t.true(
      yieldTurn.includes('__armWasmRuntimePollStallBackup('),
      'every turn must keep a stall backup outstanding, armed while the timers still work',
    )
    const backupStart = code.indexOf(
      'function __armWasmRuntimePollStallBackup(',
    )
    t.true(backupStart > 0, 'the backup must be one shared helper')
    const stallBackup = code.slice(
      backupStart,
      code.indexOf('\n}\n', backupStart),
    )
    t.true(
      stallBackup.includes('pace.arrivals = 0'),
      'a turn the backup has to end proves the timers stopped: the poll goes back to arming both',
    )
    t.true(
      stallBackup.includes('pace.settleTurn'),
      'and the backup must end whichever turn is parked, not the one that armed it',
    )
    // By due time, never by how long the parked turn has been waiting. A host
    // runs its timers in due order, so a backup that runs while a turn due a
    // window earlier is still parked proves that turn's timer was dropped —
    // and a healthy turn, whose timer runs first and clears `settleTurn`, is
    // never touched. Measuring the wait instead has a phase hole: arms spaced
    // further apart than the window leave the turn that parks between them
    // with no backup young enough to rescue it.
    t.regex(
      stallBackup,
      /pace\.turnTimerDueAt > (?:__)?dueAt - __WASM_RUNTIME_WORK_POLL_STALL_MS/,
      'the backup must judge by due time, so there is no phase to fall through',
    )
    t.false(
      stallBackup.includes('Date.now() -'),
      'and it must not measure how long the parked turn has waited',
    )
    t.true(
      yieldTurn.includes('pace.settleTurn = undefined'),
      'a turn that ends must stop being the parked one, or a later backup reads a due time already answered',
    )
    t.regex(
      yieldTurn,
      /if \(__settled\??\) \{\s*return\s*\}|if \(settled\) \{\s*return\s*\}/,
      'whichever primitive loses the race must resolve nothing: one poll per turn',
    )
    // The threaded node loader routes the poll's end through a crash check
    // first: after a worker died, `…_finish` would join the dead thread's work.
    // See `node WASI disposal stops the barrier poll when a worker crashes
    // mid-flight`.
    const crashLatched = code.includes('finishCleanupUnlessCrashed')
    t.true(
      code.includes(
        crashLatched
          ? '.then(finishCleanupUnlessCrashed, finishCleanupUnlessCrashed)'
          : barrier.finish,
      ),
      'finish must run whether the poll ended, timed out or could not run at all',
    )
    // The one caller that cannot yield is the raw `Context.destroy()` the
    // wrapper intercepts, and the queue it leaves behind is discarded by the
    // destroy that follows. Say so, once, without throwing.
    t.true(
      code.includes(barrier.report),
      'the single-call barrier must report settlements nothing can reach any more',
    )
    // The window between the halves spans real event-loop turns, so a caller
    // that cannot yield — the CJS 'exit' teardown, the managed beforeExit one —
    // can land in the middle of one. It cannot wait for the poll; it has to
    // close the handshake itself, because `…_finish` is the call that joins and
    // lowers the barrier. Without this the context is destroyed with the
    // barrier still raised, the runtime never joined and the destroy recorded
    // as done.
    t.is(
      code.split(barrier.publishParked).length - 1,
      1,
      'the poll must publish a closer before it yields',
    )
    t.is(
      code.split(barrier.clearParked).length - 1,
      // Plus the crash abort, which retracts it instead of finishing.
      crashLatched ? 2 : 1,
      'finishing the handshake must retract that closer exactly once',
    )
    const parkedIndex = code.indexOf(`const ${barrier.parked}`)
    t.true(
      parkedIndex > 0 || code.includes(`let ${barrier.parked}`),
      'the closer must live outside the barrier, where a non-yielding caller can reach it',
    )
    // And the single call is where it is reached: every teardown path runs the
    // barrier through it before destroying, so closing a parked handshake there
    // covers all of them at once.
    const isEager = barrier.parked === '__finishParkedWasmEnvCleanup'
    const prepareStart = code.indexOf(
      isEager
        ? `function ${barrier.fallback.replace('()', '')}() {`
        : `const ${barrier.fallback.replace('()', '')} = () => {`,
    )
    t.true(prepareStart > 0, 'the single-call barrier must be one function')
    const prepareBody = code.slice(
      prepareStart,
      code.indexOf(isEager ? '\n}\n' : '\n  }\n', prepareStart),
    )
    const closerIndex = prepareBody.indexOf(barrier.parked)
    t.true(
      closerIndex > 0,
      'the single call must close a parked handshake instead of skipping the barrier',
    )
    t.true(
      closerIndex < prepareBody.indexOf('napi_prepare_wasm_env_cleanup'),
      'and it must close it before looking the single-call export up: a parked handshake is already begun',
    )
  })
}

// The loaders order their own teardown barrier-then-destroy, but the emnapi
// context is a live object: an embedder or test harness holding it, or emnapi's
// own `beforeExit` auto-destroy on a host where `suppressDestroy()` is absent,
// can call `Context.destroy()` directly. `destroy()` disables JavaScript calls
// before it runs cleanup hooks, so a raw call discards the very settlements the
// barrier exists to cancel and deliver. Own the ordering on the object: every
// flavor shadows `destroy` once, at creation, before anything can reach it.
const CONTEXT_DESTROY_WRAP_SIGNATURE =
  'function __wrapEmnapiContextDestroyForSettlement('

// The shared barrier's own in-flight flag, and the probe the wrapper reads it
// through. It cannot live in the wrapper: `dispose()` runs the barrier itself
// and only then calls `destroy()`, so a wrapper-local flag would still be clear
// while the barrier is running and would let a reentrant destroy through.
const preparingBarrierGuards = {
  shared: {
    probe: '__isPreparingWasmEnvCleanup',
    // Both barrier entry points read it: the single call and the two-phase
    // form, which keeps it raised across the turns it yields. The single call
    // splits the check in two, because a handshake parked between the halves is
    // one it closes rather than refuses — see the two-phase test above — so the
    // shape below is the reentrancy half alone.
    entryGuard: `  if (__emnapiWasmEnvCleanupPreparing) {
    return
  }`,
    twoPhaseEntryGuard: `  if (__emnapiWasmEnvCleanupPrepared || __emnapiWasmEnvCleanupPreparing) {
    return
  }`,
    snippets: [
      'let __emnapiWasmEnvCleanupPreparing = false',
      `function __isPreparingWasmEnvCleanup() {
  return __emnapiWasmEnvCleanupPreparing
}`,
      `    __emnapiWasmEnvCleanupPreparing = true
    try {
      prepare()
    } finally {
      __emnapiWasmEnvCleanupPreparing = false
    }`,
    ],
  },
  deferred: {
    probe: '__isPreparingEnvCleanup',
    entryGuard: `    if (__wasmEnvCleanupPreparing) {
      return
    }`,
    twoPhaseEntryGuard: `    if (__wasmEnvCleanupPrepared || __wasmEnvCleanupPreparing) {
      return
    }`,
    snippets: [
      'let __wasmEnvCleanupPreparing = false',
      'const __isPreparingEnvCleanup = () => __wasmEnvCleanupPreparing',
      `      __wasmEnvCleanupPreparing = true
      try {
        __prepareWasmEnvCleanup()
      } finally {
        __wasmEnvCleanupPreparing = false
      }`,
    ],
  },
} as const

// A nested `destroy()` must answer `undefined` without touching the real one:
// no fallthrough, no deferral. `Context.destroy()` is typed `void`, so nothing
// observable is lost, and the frame that started the barrier destroys the
// moment it returns.
const NESTED_DESTROY_NO_OP = `        if (isPreparingEnvCleanup?.()) {
          return
        }
        prepareEnvCleanup?.()`

// The threaded loaders (Node and browser) hand emnapi a gated `setImmediate`,
// see `__wasiSetImmediate`; every threadless loader creates the context as before.
const PLAIN_CONTEXT_OPTIONS = '{ autoDestroy: false }'
const THREADED_CONTEXT_OPTIONS =
  '{ autoDestroy: false, features: { setImmediate: __wasiSetImmediate } }'

const wrappedContextCreationCases: Array<{
  name: string
  code: string
  prepare: string
  guard: (typeof preparingBarrierGuards)[keyof typeof preparingBarrierGuards]
  contextOptions?: string
}> = [
  {
    name: 'node cjs',
    code: createWasiBinding('test', '@scope/test'),
    prepare: '__prepareWasmEnvCleanup',
    guard: preparingBarrierGuards.shared,
    contextOptions: THREADED_CONTEXT_OPTIONS,
  },
  {
    name: 'node cjs threadless',
    code: createWasiBinding('test', '@scope/test', 4000, 65536, false),
    prepare: '__prepareWasmEnvCleanup',
    guard: preparingBarrierGuards.shared,
  },
  {
    name: 'browser esm',
    code: createWasiBrowserBinding('test'),
    prepare: '__prepareWasmEnvCleanup',
    guard: preparingBarrierGuards.shared,
    contextOptions: THREADED_CONTEXT_OPTIONS,
  },
  {
    name: 'browser esm threadless',
    code: createWasiBrowserBinding(
      'test',
      4000,
      65536,
      false,
      false,
      false,
      false,
      false,
    ),
    prepare: '__prepareWasmEnvCleanup',
    guard: preparingBarrierGuards.shared,
  },
  {
    name: 'deferred/workerd',
    code: createWasiDeferredBrowserBinding('test'),
    prepare: '__prepareEnvCleanup',
    guard: preparingBarrierGuards.deferred,
  },
]

for (const {
  name,
  code,
  prepare,
  guard,
  contextOptions = PLAIN_CONTEXT_OPTIONS,
} of wrappedContextCreationCases) {
  test(`WASI loader runs the barrier on a raw context.destroy(): ${name}`, (t) => {
    assertValidJS(t, code, name)
    t.is(
      code.split(CONTEXT_DESTROY_WRAP_SIGNATURE).length - 1,
      1,
      'loader must define the destroy wrapper exactly once',
    )
    // No unwrapped context may escape: there is exactly one createContext call
    // and it is the wrapper's argument.
    t.is(
      code.split('__emnapiCreateContext(').length - 1,
      1,
      'loader must create exactly one emnapi context',
    )
    t.true(code.includes(`__emnapiCreateContext(${contextOptions})`))
    t.true(
      code
        .replace(/\s+/g, ' ')
        .includes(
          '__emnapiContext = __wrapEmnapiContextDestroyForSettlement( ' +
            `__emnapiCreateContext(${contextOptions}), ${prepare}, ${guard.probe}, )`,
        ),
      'the createContext result must be wrapped before anything can reach it',
    )
    // Ordering is the whole point: barrier first, real destroy second.
    const wrapperStart = code.indexOf(CONTEXT_DESTROY_WRAP_SIGNATURE)
    const wrapper = code.slice(
      wrapperStart,
      code.indexOf('\n}\n', wrapperStart),
    )
    t.true(
      wrapper.indexOf('prepareEnvCleanup?.()') <
        wrapper.indexOf('Reflect.apply(destroy, this, arguments)'),
      'the barrier must run before the real destroy, while the env can still call into JavaScript',
    )
  })

  // The barrier settles the promises it cancels *synchronously*, under a
  // lifecycle mutex the addon cannot acquire twice. A `promiseHooks.onSettled`
  // handler — or the `async_hooks` hook `AsyncLocalStorage` installs — that
  // calls `destroy()` therefore re-enters the wrapper from inside the barrier,
  // and a second trip into the export aborts the wasm instance outright. The
  // flag lives in the barrier, not in the wrapper, so the same guard covers the
  // `dispose()` path, where the barrier runs before `destroy()` is ever called.
  test(`WASI loader makes a destroy reentered from the barrier a no-op: ${name}`, (t) => {
    for (const snippet of guard.snippets) {
      t.is(
        code.split(snippet).length - 1,
        1,
        `barrier must carry its in-flight guard exactly once: ${snippet}`,
      )
    }
    // Both barrier entry points — the single call and the two-phase form —
    // refuse to re-enter a barrier already in flight. The two-phase form still
    // tests the pair in one condition; the single call tests the reentrancy
    // half on its own, after it has dealt with a parked handshake.
    t.is(
      code.split(guard.entryGuard).length - 1,
      1,
      'the single call must refuse to re-enter a barrier already in flight',
    )
    t.is(
      code.split(guard.twoPhaseEntryGuard).length - 1,
      1,
      'the two-phase barrier must refuse to re-enter a barrier already in flight',
    )
    t.is(
      code.split(NESTED_DESTROY_NO_OP).length - 1,
      1,
      'a destroy reentered while the barrier is in flight must return without running the barrier or the real destroy',
    )
    const wrapperStart = code.indexOf(CONTEXT_DESTROY_WRAP_SIGNATURE)
    const wrapper = code.slice(
      wrapperStart,
      code.indexOf('\n}\n', wrapperStart),
    )
    t.true(
      wrapper.indexOf('isPreparingEnvCleanup?.()') <
        wrapper.indexOf('Reflect.apply(destroy, this, arguments)'),
      'the reentry check must come before the real destroy',
    )
  })
}

// The nested-destroy no-op above is only safe because the frame that started
// the barrier destroys as soon as the barrier returns. The deferred loader's
// instance `dispose()` is the one frame that does not: it runs the barrier and
// then yields for the settlement drain. So a promise hook firing inside that
// barrier can call the same instance's `dispose()` again, reach the context
// destroyer while the outer frame is still parked in its drain, and have the
// wrapper's no-op recorded as a completed destroy — after which the outer frame
// skips the real one and the context is retained with its cleanup hooks unrun.
// dispose() has to coalesce, the way the eager loaders' `__disposeWasiBinding`
// does, and the memo has to be in place *before* the barrier runs.
test('deferred WASI loader coalesces a reentrant instance dispose()', (t) => {
  const code = createWasiDeferredBrowserBinding('test')
  assertValidJS(t, code, 'deferred/workerd')
  t.is(
    code.split('let __instanceDisposePromise').length - 1,
    1,
    'the instance must carry exactly one disposal memo',
  )
  const disposeStart = code.indexOf('const __disposeInstance = () => {')
  t.true(disposeStart > 0, 'dispose() must go through a coalescing wrapper')
  const disposeWrapper = code.slice(
    disposeStart,
    code.indexOf('\n  }\n', disposeStart),
  )
  t.true(
    disposeWrapper.includes(`    if (__instanceDisposePromise) {
      return __instanceDisposePromise
    }`),
    'a reentrant dispose() must join the disposal already running',
  )
  // The memo has to be published before the disposal body — and therefore
  // before the barrier — runs, or a hook that fires inside the barrier still
  // finds it unset and starts a second frame.
  t.true(
    disposeWrapper.indexOf('__instanceDisposePromise = __disposePromise') <
      disposeWrapper.indexOf('__runInstanceDisposal()'),
    'the memo must be published before the disposal body runs',
  )
  // Still retryable: the drain can reject on its own (a host `setImmediate`
  // that throws), and dispose() has to be callable again after that.
  t.true(
    disposeWrapper.includes(`      __instanceDisposePromise = undefined
      __rejectDispose(__error)`),
    'a failed disposal must clear the memo so dispose() stays retryable',
  )
  // No second entry point into the disposal body: the instance exposes the
  // coalescing wrapper itself, not an inline method that re-runs it.
  t.true(
    code.includes('      dispose: __disposeInstance,'),
    'the instance must expose the coalescing wrapper as its dispose()',
  )
  t.false(
    code.includes('      async dispose() {'),
    'the instance must not carry a second inline dispose() method',
  )
  t.is(
    code.split('__prepareForDisposal()').length - 1,
    2,
    'only the disposal body and the initialization rollback may prepare for disposal',
  )
})

// Belt and braces for any caller that still reaches the managed destroyer from
// inside the barrier: a `Context.destroy()` the wrapper skipped must never be
// recorded as a completed destroy, or every later destroy — the outer disposal
// frame's and managed beforeExit cleanup's alike — is skipped with it.
test('deferred WASI loader never records a skipped destroy as completed', (t) => {
  const code = createWasiDeferredBrowserBinding('test')
  const destroyStart = code.indexOf('const __destroy = (')
  t.true(destroyStart > 0, 'deferred loader must define a managed destroyer')
  const destroyer = code.slice(
    destroyStart,
    code.indexOf('\n  const __destroyForModuleLifecycle', destroyStart),
  )
  t.true(
    destroyer.includes(`      if (__isPreparingEnvCleanup?.()) {`),
    'the managed destroyer must detect that the barrier is in flight',
  )
  const guardIndex = destroyer.indexOf('if (__isPreparingEnvCleanup?.()) {')
  const destroyIndex = destroyer.indexOf('__result = __emnapiContext.destroy()')
  t.true(
    guardIndex < destroyIndex,
    'the in-flight check must come before the destroy it would skip',
  )
  t.true(
    destroyer
      .slice(guardIndex, destroyIndex)
      .includes(`throw __createLifecycleReentryError('dispose')`),
    'a destroy the wrapper would skip must fail loudly instead of flagging the context disposed',
  )
  t.true(
    destroyIndex < destroyer.indexOf('__disposed = true'),
    'nothing may be flagged disposed before the real destroy is attempted',
  )
})

test('Node CJS and deferred WASI loaders only remove legacy emnapi beforeExit listeners and never remove app listeners on beta.4+', async (t) => {
  const nodeLoader = createWasiBinding('test', '@scope/test')
  const deferredLoader = createWasiDeferredBrowserBinding('test')

  for (const [label, code] of [
    ['node cjs', nodeLoader],
    ['deferred', deferredLoader],
  ] as const) {
    t.true(
      code.includes('__captureEmnapiAutoDestroyListener'),
      `${label} must capture emnapi auto-destroy listeners by identity`,
    )
    t.true(
      code.includes('__supportsContextAutoDestroyOption'),
      `${label} must detect emnapi >= 2.0.0-beta.4 autoDestroy support`,
    )
    t.false(
      code.includes('__beforeExitCount'),
      `${label} must not track beforeExit listeners by length`,
    )
  }

  // Verify `__supportsContextAutoDestroyOption` semver & method detection directly.
  const supportsFn = new Function(
    `${generatedFunction(deferredLoader, '__supportsContextAutoDestroyOption')}\nreturn __supportsContextAutoDestroyOption`,
  )() as (ctx: unknown) => boolean
  t.false(supportsFn(undefined))
  // @emnapi/runtime 2.0.0-beta.5: the public abort() is enough on its own.
  t.true(supportsFn({ abort() {} }))
  t.true(supportsFn({ _removeBeforeExitListener() {} }))
  t.false(supportsFn({ abort: undefined }))
  t.false(supportsFn({ getRuntimeVersions: () => ({ version: '1.7.1' }) }))
  t.false(
    supportsFn({ getRuntimeVersions: () => ({ version: '2.0.0-alpha.5' }) }),
  )
  t.false(
    supportsFn({ getRuntimeVersions: () => ({ version: '2.0.0-beta.3' }) }),
  )
  t.true(
    supportsFn({ getRuntimeVersions: () => ({ version: '2.0.0-beta.4' }) }),
  )
  t.true(supportsFn({ getRuntimeVersions: () => ({ version: '2.0.0-rc.1' }) }))
  t.true(supportsFn({ getRuntimeVersions: () => ({ version: '2.0.0' }) }))
  t.true(
    supportsFn({ getRuntimeVersions: () => ({ version: '2.1.0-alpha.1' }) }),
  )
  t.true(supportsFn({ getRuntimeVersions: () => ({ version: '3.0.0' }) }))

  // Deferred loader runner using a real Node EventEmitter as `process`.
  const deferredFnSource =
    generatedFunction(
      deferredLoader,
      '__wrapEmnapiContextDestroyForSettlement',
    ) +
    '\n' +
    generatedFunction(deferredLoader, '__supportsContextAutoDestroyOption') +
    '\n' +
    generatedFunction(deferredLoader, '__captureEmnapiAutoDestroyListener') +
    '\n' +
    generatedFunction(deferredLoader, '__attachCleanupError') +
    '\nasync ' +
    generatedFunction(deferredLoader, '__createManagedEmnapiContext')

  const runDeferred = (
    proc: EventEmitter,
    createContext: (opts: unknown) => unknown,
  ) =>
    new Function(
      'process',
      '__emnapiCreateContext',
      `
let __moduleLifecycleDestroyDepth = 0
function __createLifecycleReentryError(op) { return new Error(op) }
function __registerManagedEmnapiContext() { return () => {} }
function __registerManagedBeforeExitListener() {}
${deferredFnSource}
return __createManagedEmnapiContext(undefined, undefined)
`,
    )(proc, createContext)

  // Node CJS loader runner using the emitted helpers and context setup block.
  const nodeStart = nodeLoader.indexOf(
    '  const __releaseAutoDestroyListener = __captureEmnapiAutoDestroyListener()\n',
  )
  t.true(nodeStart > 0)
  const nodeEnd = nodeLoader.indexOf(
    '\n  ;({\n    instance: __napiInstance,',
    nodeStart,
  )
  t.true(nodeEnd > nodeStart)
  const nodeFnSource =
    generatedFunction(nodeLoader, '__supportsContextAutoDestroyOption') +
    '\n' +
    generatedFunction(nodeLoader, '__captureEmnapiAutoDestroyListener') +
    '\nlet __emnapiContext\n' +
    nodeLoader.slice(nodeStart, nodeEnd)

  const runNodeCjs = (
    proc: EventEmitter,
    createContext: (opts: unknown) => unknown,
  ) =>
    new Function(
      'process',
      '__emnapiCreateContext',
      '__wrapEmnapiContextDestroyForSettlement',
      '__prepareWasmEnvCleanup',
      '__isPreparingWasmEnvCleanup',
      '__wasiSetImmediate',
      nodeFnSource,
    )(
      proc,
      createContext,
      (ctx: unknown) => ctx,
      undefined,
      undefined,
      () => {},
    )

  for (const [label, runLoader] of [
    ['deferred', runDeferred],
    ['node cjs', runNodeCjs],
  ] as const) {
    // Case 1: beta.4+ (`_removeBeforeExitListener` or version >= 2.0.0-beta.4):
    // if an async_hooks / MessageChannel init callback replaces or adds an app
    // `beforeExit` listener during context creation, it must NEVER be removed.
    for (const beta4Marker of [
      { _removeBeforeExitListener() {} },
      { getRuntimeVersions: () => ({ version: '2.0.0-beta.4' }) },
    ]) {
      const proc = new EventEmitter()
      const oldAppListener = () => {}
      const replacedAppListener = () => {}
      proc.on('beforeExit', oldAppListener)
      await runLoader(proc, (opts: any) => {
        t.is(opts.autoDestroy, false, `${label}: passes autoDestroy: false`)
        // Simulate an async_hooks init callback replacing an app beforeExit
        // listener while `new Context({ autoDestroy: false })` creates its
        // MessageChannel (emnapi beta.4 itself registers zero beforeExit hooks).
        proc.removeListener('beforeExit', oldAppListener)
        proc.on('beforeExit', replacedAppListener)
        return {
          ...beta4Marker,
          suppressDestroy() {},
          destroy() {},
        }
      })
      t.deepEqual(
        proc.listeners('beforeExit'),
        [replacedAppListener],
        `${label}: beta.4+ must not remove app beforeExit listener registered during context setup`,
      )
      t.is(
        proc.listenerCount('newListener'),
        0,
        `${label}: newListener capture hook must always be cleaned up`,
      )
    }

    // Case 2: older emnapi (1.x / 2.0.0-beta.3) ignores autoDestroy: false and
    // registers a beforeExit listener -> captured and removed.
    {
      const proc = new EventEmitter()
      const appListener = () => {}
      proc.on('beforeExit', appListener)
      await runLoader(proc, () => {
        proc.once('beforeExit', () => {})
        return {
          getRuntimeVersions: () => ({ version: '2.0.0-beta.3' }),
          suppressDestroy() {},
          destroy() {},
        }
      })
      t.deepEqual(
        proc.listeners('beforeExit'),
        [appListener],
        `${label}: legacy emnapi beforeExit listener must be removed`,
      )
      t.is(proc.listenerCount('newListener'), 0)
    }

    // Case 3: older emnapi registers a listener and suppressDestroy throws ->
    // still removed in finally.
    {
      const proc = new EventEmitter()
      const appListener = () => {}
      proc.on('beforeExit', appListener)
      await t.throwsAsync(
        async () =>
          runLoader(proc, () => {
            proc.once('beforeExit', () => {})
            return {
              suppressDestroy() {
                throw new Error('suppress failed')
              },
              destroy() {},
            }
          }),
        { message: 'suppress failed' },
      )
      t.deepEqual(
        proc.listeners('beforeExit'),
        [appListener],
        `${label}: legacy listener must be removed even when suppressDestroy throws`,
      )
      t.is(proc.listenerCount('newListener'), 0)
    }

    // Case 4: older emnapi + existing `newListener` hook that drops an app
    // listener (constant count) AND registers a secondary app listener ->
    // only emnapi's listener is removed while remaining app listeners stay.
    {
      const proc = new EventEmitter()
      const appListener1 = () => {}
      const appListener2 = () => {}
      const hookAppListener = () => {}
      proc.on('beforeExit', appListener1)
      proc.on('beforeExit', appListener2)
      let hookRan = false
      proc.on('newListener', (event: string) => {
        if (event === 'beforeExit' && !hookRan) {
          hookRan = true
          proc.removeListener('beforeExit', appListener1)
          proc.on('beforeExit', hookAppListener)
        }
      })
      await runLoader(proc, () => {
        proc.once('beforeExit', () => {})
        return {
          suppressDestroy() {},
          destroy() {},
        }
      })
      t.deepEqual(
        proc.listeners('beforeExit'),
        [appListener2, hookAppListener],
        `${label}: only emnapi's exact listener must be removed`,
      )
      t.is(proc.listenerCount('newListener'), 1)
    }

    // Case 5: createContext throws (e.g. MessageChannel error on beta.4) after
    // an async_hooks callback added an app beforeExit listener -> since
    // `__emnapiContext` is undefined, the app listener must NOT be removed.
    {
      const proc = new EventEmitter()
      const appAddedDuringInit = () => {}
      await t.throwsAsync(
        async () =>
          runLoader(proc, () => {
            proc.on('beforeExit', appAddedDuringInit)
            throw new Error('MessageChannel init failed')
          }),
        { message: 'MessageChannel init failed' },
      )
      t.deepEqual(
        proc.listeners('beforeExit'),
        [appAddedDuringInit],
        `${label}: failed context creation must not remove app beforeExit listener`,
      )
      t.is(proc.listenerCount('newListener'), 0)
    }
  }
})

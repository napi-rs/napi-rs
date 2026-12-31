// Reaches an aborted signal, or a cancelled task, again from JavaScript that runs while the addon
// is still handling it.
// Usage: node <this file> <mode>, where <mode> is one of
// * convert-in-callback: a Rust `on_abort` callback runs JavaScript that converts the same signal,
//   which grows the list of entries the abort listener is walking;
// * event-in-completion: a second `abort` event while the cancelled task's completion callback
//   runs, which must not cancel the task's work again: it would complete twice;
// * event-in-completion-pre-aborted: the same for a signal that was aborted before its conversion;
// * cancel-in-completion: the same through `AsyncWorkPromise::cancel`.
import assert from 'node:assert'

import native from '../index.cjs'

const {
  abortSignalCallOnAbort,
  asyncTaskAbortProbe,
  asyncTaskAbortProbeComputes,
  spawnAsyncTask,
} = native

const mode = process.argv[2]

const outcome = (promise) =>
  promise.then(
    (value) => `fulfilled ${value}`,
    (error) => `rejected ${error.name}`,
  )

// Runs `callback` inside the completion callback of the next cancelled task: it names its
// `AbortError` there, through this setter.
function onceInCompletion(callback) {
  let calls = 0
  Object.defineProperty(Error.prototype, 'name', {
    configurable: true,
    get: () => 'Error',
    set(value) {
      Object.defineProperty(this, 'name', { configurable: true, value })
      if (value === 'AbortError' && calls++ === 0) {
        callback()
      }
    },
  })
  return () => calls
}

if (mode === 'convert-in-callback') {
  const controller = new AbortController()
  const { signal } = controller
  const nested = []
  let calls = 0
  abortSignalCallOnAbort(signal, () => {
    calls++
    for (let i = 0; i < 64; i++) {
      nested.push(outcome(asyncTaskAbortProbe(signal, false)))
    }
  })
  controller.abort()
  signal.dispatchEvent(new Event('abort'))
  assert.strictEqual(calls, 1)
  assert.deepStrictEqual(
    await Promise.all(nested),
    Array.from({ length: 64 }, () => 'rejected AbortError'),
  )
  assert.strictEqual(asyncTaskAbortProbeComputes(), 0)
} else {
  // Every pool thread is taken by a blocker queued first, so the task under test is still queued
  // when it is cancelled.
  const poolSize = Number(process.env.UV_THREADPOOL_SIZE) || 4
  const blockers = Array.from({ length: poolSize }, () => spawnAsyncTask(1))
  let task
  let completions
  if (mode === 'cancel-in-completion') {
    const spawned = spawnAsyncTask(2)
    task = spawned.promise
    completions = onceInCompletion(() => assert(spawned.task.cancel()))
    assert(spawned.task.cancel())
  } else {
    const controller = new AbortController()
    // The addon only names an `AbortError` of its own when the signal has no `reason`.
    Object.defineProperty(controller.signal, 'reason', { value: undefined })
    if (mode === 'event-in-completion-pre-aborted') {
      controller.abort()
    } else {
      assert.strictEqual(mode, 'event-in-completion')
    }
    completions = onceInCompletion(() =>
      controller.signal.dispatchEvent(new Event('abort')),
    )
    task = asyncTaskAbortProbe(controller.signal, false)
    controller.abort()
  }
  assert.strictEqual(await outcome(task), 'rejected AbortError')
  // A work completed a second time has crashed by the time the blockers finish.
  blockers[0].task.release()
  await Promise.all(blockers.map(({ promise }) => promise))
  assert.strictEqual(completions(), 1)
}

console.log(`abort re-entrancy ok (${mode})`)

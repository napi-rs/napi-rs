import { spawnSync } from 'node:child_process'
import { dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'

import test from 'ava'

// Imported for its side effect: it loads the addon that `loadedAddon` finds.
import '../index.cjs'
import { loadedAddon } from './multi-env-helpers.js'

const __dirname = dirname(fileURLToPath(import.meta.url))

// napi-rs#3748: terminating a worker must not free a class instance that a pending
// `#[napi] async fn` still borrows (`&self`, `&mut self`, a `&T` argument). The env teardown
// drops each pending future first, on the worker thread, and the instance is then finalized
// there as usual. No future body runs after that. Each case runs in a child process: before the
// fix the futures resumed on freed memory.
const N = 50

function run(mode: string) {
  const result = spawnSync(
    process.execPath,
    [
      join(__dirname, 'issue-3748-worker-teardown.js'),
      loadedAddon(),
      mode,
      String(N),
    ],
    { encoding: 'utf8', env: process.env, timeout: 60_000 },
  )
  const output = `${result.stdout}\n${result.stderr}`
  const line = result.stdout
    .split('\n')
    .find((text) => text.startsWith('issue-3748 '))
  return {
    result,
    output,
    report: line ? JSON.parse(line.slice('issue-3748 '.length)) : undefined,
  }
}

const NOTHING_RAN_AFTER = {
  started: true,
  settled: true,
  futuresDroppedAfterInstance: 0,
  resumed: 0,
  resumedAfterDrop: 0,
  tagMismatch: 0,
  bumpFailures: 0,
  spawnedCleanups: 0,
  spawnInDropPanicked: 0,
  disposeFinalizedAtTerminate: 0,
  disposeHandlesMadeAtTerminate: 0,
}

const EXPECTED = {
  // 3 * N futures wait at a gate: each is dropped, then its instance is finalized.
  pending: {
    ...NOTHING_RAN_AFTER,
    droppedAtTerminate: 3 * N,
    finalizedOnOwnerThread: 3 * N,
    futuresDroppedAtTerminate: 3 * N,
  },
  // A runtime thread is inside a poll of the future: the teardown waits for it (see
  // `MID_POLL_GAVE_UP` for a machine too slow to return the poll within the wait).
  'mid-poll': {
    ...NOTHING_RAN_AFTER,
    droppedAtTerminate: 1,
    finalizedOnOwnerThread: 1,
    futuresDroppedAtTerminate: 1,
  },
  // The futures hold a value whose drop spawns a task: the teardown drops them inside the async
  // runtime, so every spawn works.
  'spawn-on-drop': {
    ...NOTHING_RAN_AFTER,
    droppedAtTerminate: N,
    finalizedOnOwnerThread: N,
    futuresDroppedAtTerminate: N,
    spawnedCleanups: N,
  },
  // The instances were disposed during the call: the teardown drops each future, then releases
  // its borrow from the cleanup hook, which runs the deferred finalize. It makes a handle, or
  // returns an error that is thrown: both need a handle scope, or Node aborts the process.
  'dispose-handle': {
    ...NOTHING_RAN_AFTER,
    droppedAtTerminate: 0,
    finalizedOnOwnerThread: 0,
    futuresDroppedAtTerminate: N,
    disposeFinalizedAtTerminate: N,
    disposeHandlesMadeAtTerminate: N,
  },
  'dispose-err': {
    ...NOTHING_RAN_AFTER,
    droppedAtTerminate: 0,
    finalizedOnOwnerThread: 0,
    futuresDroppedAtTerminate: N,
    disposeFinalizedAtTerminate: N,
  },
  // K stuck polls share the env's one wait: the teardown hooks take about one wait, not K.
  'stuck-polls': {
    teardownWaitBounded: true,
    ...NOTHING_RAN_AFTER,
    droppedAtTerminate: 0,
    finalizedOnOwnerThread: 0,
    futuresDroppedAtTerminate: 0,
  },
  // The poll does not return within the wait: the instance is kept (leaked), and the poll
  // drops the future when it returns.
  'stuck-poll': {
    ...NOTHING_RAN_AFTER,
    droppedAtTerminate: 0,
    finalizedOnOwnerThread: 0,
    futuresDroppedAtTerminate: 0,
  },
  // N futures borrow `External`s (`&External<T>`): each is dropped, then its payload is freed.
  'external-pending': {
    droppedAtEnd: N,
    ...NOTHING_RAN_AFTER,
    droppedAtTerminate: N,
    finalizedOnOwnerThread: N,
    futuresDroppedAtTerminate: N,
  },
  // The poll that borrows an `External` returns only after the teardown stopped waiting: the
  // external is finalized meanwhile, but its payload is kept (leaked), so the poll's late read
  // sees it alive. Before #3748 the finalizer freed it under the borrow.
  'external-stuck': {
    droppedAtEnd: 0,
    ...NOTHING_RAN_AFTER,
    resumed: 1,
    droppedAtTerminate: 0,
    finalizedOnOwnerThread: 0,
    futuresDroppedAtTerminate: 0,
  },
  // N instances each hold an `ExternalRef` to a newer external. Node finalizes newest first, so
  // the teardown finalizes the external while the `ExternalRef` still borrows it: the payload is
  // kept, and the instance's finalizer then drops it on the worker thread (not leaked).
  'external-ref': {
    droppedAtEnd: N,
    ...NOTHING_RAN_AFTER,
    droppedAtTerminate: N,
    finalizedOnOwnerThread: N,
    futuresDroppedAtTerminate: 0,
  },
} as const

// mid-poll on a machine that does not run the poll's thread for the teardown's whole 100 ms
// wait: the teardown gives up as in stuck-poll. The poll then drops the future, before or after
// the terminate returned. Safe all the same; the wait itself is covered by the unit test
// `teardown_waits_for_a_poll_on_another_thread`.
const MID_POLL_GAVE_UP = {
  ...NOTHING_RAN_AFTER,
  droppedAtTerminate: 0,
  finalizedOnOwnerThread: 0,
}

for (const [mode, expected] of Object.entries(EXPECTED)) {
  test.skipIf(Boolean(process.env.WASI_TEST))(
    `worker teardown cancels async fns that borrow class instances or externals: ${mode}`,
    (t) => {
      const { result, output, report } = run(mode)
      t.is(result.error, undefined, result.error?.stack)
      t.is(result.signal, null, output)
      t.is(result.status, 0, output)
      if (mode === 'mid-poll' && report?.droppedAtTerminate === 0) {
        t.log('the poll ran past the teardown wait: the teardown gave up')
        const { futuresDroppedAtTerminate, ...rest } = report
        t.true([0, 1].includes(futuresDroppedAtTerminate), output)
        t.deepEqual(rest, MID_POLL_GAVE_UP, output)
        return
      }
      t.deepEqual(report, expected, output)
    },
  )
}

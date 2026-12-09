import test from 'ava'

import { tsfnQueueCallsThenAbort, tsfnQueuedPayloads } from '../index.cjs'

const sleep = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms))

// Calls still queued when a threadsafe function is torn down come back to
// `call_js_cb` with a null env, for their data to be freed: their payloads
// must be dropped, and not delivered. The counts are the process's, so the
// cases run one after another and compare with what they started from.
for (const calleeHandled of [false, true]) {
  test.serial(
    `the payloads of calls queued when aborted are dropped: CalleeHandled = ${calleeHandled}`,
    async (t) => {
      const [droppedBefore, deliveredBefore] = tsfnQueuedPayloads()
      tsfnQueueCallsThenAbort(() => {}, 3, calleeHandled)
      // The threadsafe function is torn down on a later turn of the event
      // loop. Counts, not time: the deadline only bounds a failure.
      const deadline = Date.now() + 10_000
      while (
        tsfnQueuedPayloads()[0] - droppedBefore < 3 &&
        Date.now() < deadline
      ) {
        await sleep(10)
      }
      const [dropped, delivered] = tsfnQueuedPayloads()
      t.is(dropped - droppedBefore, 3)
      t.is(delivered - deliveredBefore, 0)
    },
  )
}

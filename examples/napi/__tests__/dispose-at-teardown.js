// A worker disposes `#[napi(disposable, custom_finalize)]` instances that something still holds,
// then it is terminated. The env teardown lets go of them inside an env cleanup hook, where Node
// has no handle scope open, and the finalize that waited for that runs there. Without a scope of
// its own, the first handle it makes, or the error it returns (which is thrown), aborts the
// process.
// Usage: node <this file> <addon> <holder> <finalize>
// Holders:
// * async-block: a pending `AsyncBlock`. The async runtime drops it when the last env that has the
//   addon loaded is torn down, so the main thread loads the addon only after the worker is gone.
// * async-fn: a pending `async fn(&self)` whose poll returns ready during the teardown. Whether
//   the call's own teardown hook (which has a scope) or a runtime thread then releases the
//   instance is a race that goes either way about as often, so this runs several workers.
// * async-fn-output: the finished output of an `async fn(&self)`, which still borrows the instance
//   and is queued to JavaScript when the teardown starts. An env cleanup hook that runs right
//   before the calls' own hooks lets the futures finish and waits until their outputs are queued.
//   The outputs must drop before the instances.
// * reference: a `Reference<T>` that an env cleanup hook drops.
// Finalize:
// * handle: makes a handle.
// * err: returns an error.
// Prints one line, `dispose-at-teardown <json>`.
import { writeSync } from 'node:fs'
import {
  Worker,
  isMainThread,
  parentPort,
  workerData,
} from 'node:worker_threads'

// [workers, instances per worker]
const RUNS = {
  'async-block': [1, 10],
  'async-fn': [10, 1],
  'async-fn-output': [1, 10],
  reference: [1, 10],
}

function load(addon) {
  const module = { exports: {} }
  process.dlopen(module, addon)
  return module.exports
}

if (!isMainThread) {
  const { addon, holder, finalize, instances } = workerData
  const native = load(addon)
  const before = native.issue3748Counters()
  for (let i = 0; i < instances; i++) {
    const instance = new native.Issue3748Disposable(finalize === 'err')
    if (holder === 'async-block') {
      void instance.waitInBlock()
    } else if (holder === 'async-fn') {
      void instance.completeInTeardown()
      instance.markTeardownStart()
    } else if (holder === 'async-fn-output') {
      void instance.lease()
    } else {
      instance.holdUntilTeardown()
    }
    instance[Symbol.dispose]()
  }
  if (holder !== 'reference') {
    // Every call holds its instance now, on a runtime thread.
    while (native.issue3748Counters().started < before.started + instances) {
      await new Promise((resolve) => setTimeout(resolve, 1))
    }
  }
  if (holder === 'async-fn-output') {
    native.Issue3748Disposable.queueLeasesInTeardown(instances)
  }
  parentPort.postMessage(
    native.issue3748Counters().disposeFinalized - before.disposeFinalized,
  )
  setInterval(() => {}, 1000)
} else {
  const [addon, holder, finalize] = process.argv.slice(2)
  const [workers, instances] = RUNS[holder]
  if (holder !== 'async-block') load(addon)
  let finalizedBefore = 0
  for (let i = 0; i < workers; i++) {
    const worker = new Worker(new URL(import.meta.url), {
      workerData: { addon, holder, finalize, instances },
    })
    finalizedBefore += await new Promise((resolve, reject) => {
      worker.once('message', resolve)
      worker.once('error', reject)
    })
    await worker.terminate()
  }
  const native = load(addon)
  const { disposeFinalized: finalized, disposeHandlesMade: handlesMade } =
    native.issue3748Counters()
  writeSync(
    1,
    `dispose-at-teardown ${JSON.stringify({
      instances: workers * instances,
      finalizedBefore,
      finalized,
      handlesMade,
      outputsDroppedOnJsThread:
        native.Issue3748Disposable.leasesDroppedOnJsThread(),
      outputsDroppedAfterInstance:
        native.Issue3748Disposable.leasesDroppedAfterInstance(),
    })}\n`,
  )
}

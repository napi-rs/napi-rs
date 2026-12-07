// napi-rs#3748: a worker is terminated while `#[napi] async fn` calls on class instances
// (`&self`, `&mut self`, a `&T` argument) are pending. Env teardown runs the instances' wrap
// finalizers. Before the fix they freed the instances, so the futures resumed on freed memory
// (`resumedAfterDrop`), and their borrows stayed in the address-keyed borrow map, so a new
// instance at a reused address could fail a `&mut self` call (`bumpFailures`, allocator
// dependent). Now the env teardown cancels (drops) each future first, on the worker thread, and
// the finalizer then frees the instance there.
// Usage: node <this file> <addon> <mode> [calls per kind]
// * pending: the futures wait at a gate, opened after the terminate.
// * mid-poll: one future blocks a runtime thread inside a poll at the terminate; the poll
//   returns 20 ms after the worker's teardown started, and the teardown waits for it (it waits
//   up to 100 ms per env teardown; a machine too slow for that gives up as in stuck-poll).
// * stuck-poll: the same, but the poll returns only after the teardown stopped waiting: the
//   instance is kept (leaked), and the poll drops the future when it returns.
// * stuck-polls: K = min(8, runtime worker threads) such polls. They share the env's one wait,
//   so the teardown hooks take about 100 ms in total, not K * 100 ms.
// * spawn-on-drop: the futures hold a value whose drop spawns a task on the async runtime (a
//   pooled connection returning to its pool); the teardown drops them with the runtime entered.
// * dispose-handle, dispose-err: the futures borrow instances disposed (`[Symbol.dispose]()`)
//   during the call, so their finalize waits for the borrows; the teardown releases them from
//   its cleanup hook, where the finalize makes a handle, or returns an error that is thrown.
// * external-pending: the futures borrow `External`s (`&External<T>`) and wait at the gate; the
//   teardown drops them, then frees each payload.
// * external-stuck: one future borrows an `External` and blocks inside a poll that reads the
//   payload once it returns, after the teardown stopped waiting: the payload is kept (leaked),
//   and the late read sees it alive.
// * external-ref: class instances each hold an `ExternalRef` made after them, so the teardown
//   finalizes the external while the `ExternalRef` still borrows it; the instance's finalizer
//   then drops the payload on the worker thread.
// Prints one line, `issue-3748 <json>`.
import { writeSync } from 'node:fs'
import {
  Worker,
  isMainThread,
  parentPort,
  workerData,
} from 'node:worker_threads'

const KINDS = 3
const MODES = [
  'pending',
  'mid-poll',
  'stuck-poll',
  'stuck-polls',
  'spawn-on-drop',
  'dispose-handle',
  'dispose-err',
  'external-pending',
  'external-stuck',
  'external-ref',
]
const EXTERNAL_MODES = ['external-pending', 'external-stuck', 'external-ref']
// The teardown hooks wait at most this long per env teardown, for all polls together.
const TEARDOWN_BUDGET_MS = 100
const NEW_INSTANCES = 5000

function load(addon) {
  const module = { exports: {} }
  process.dlopen(module, addon)
  return module.exports
}

const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms))

async function until(done) {
  const deadline = Date.now() + 20_000
  while (!done()) {
    if (Date.now() > deadline) return false
    await sleep(1)
  }
  return true
}

if (!isMainThread) {
  const { addon, mode, n, k } = workerData
  const native = load(addon)
  // Runs after the teardown hooks of the calls below.
  native.issue3748MarkTeardown(true)
  // Kept unhandled on purpose: the worker is terminated before any of them settles.
  if (mode === 'spawn-on-drop') {
    for (let i = 0; i < n; i++) {
      void new native.Issue3748Pending().waitSpawningOnDrop()
    }
  } else if (mode === 'dispose-handle' || mode === 'dispose-err') {
    for (let i = 0; i < n; i++) {
      const disposable = new native.Issue3748Disposable(mode === 'dispose-err')
      void disposable.wait()
      disposable[Symbol.dispose]()
    }
  } else if (mode === 'external-pending') {
    for (let i = 0; i < n; i++) {
      void native.issue3748WaitExternal(native.issue3748CreateExternal())
    }
  } else if (mode === 'external-stuck') {
    void native.issue3748ReadExternalInPoll(native.issue3748CreateExternal())
  } else if (mode === 'external-ref') {
    globalThis.holders = []
    for (let i = 0; i < n; i++) {
      const holder = new native.Issue3748ExternalHolder()
      holder.hold()
      globalThis.holders.push(holder)
    }
  } else if (mode === 'pending') {
    for (let i = 0; i < n; i++) {
      void new native.Issue3748Pending().wait()
      void new native.Issue3748Pending().waitMut()
      void native.issue3748WaitArg(new native.Issue3748Pending())
    }
  } else {
    const polls = mode === 'stuck-polls' ? k : 1
    for (let i = 0; i < polls; i++) {
      void new native.Issue3748Pending().waitInPoll()
    }
    if (mode === 'mid-poll') {
      native.issue3748ReleasePollOnTeardown()
    }
  }
  // Runs before the teardown hooks of the calls above.
  native.issue3748MarkTeardown(false)
  parentPort.postMessage('calls made')
  setInterval(() => {}, 1000)
} else {
  const [addon, mode, nArg] = process.argv.slice(2, 5)
  if (!MODES.includes(mode)) {
    throw new Error(`unknown mode ${mode}, expected one of ${MODES.join(', ')}`)
  }
  const n = Number(nArg ?? 1)
  const native = load(addon)
  const k = Math.min(8, await native.issue3748RuntimeWorkers())
  const total =
    mode === 'pending'
      ? KINDS * n
      : mode === 'spawn-on-drop' ||
          mode.startsWith('dispose-') ||
          mode === 'external-pending' ||
          mode === 'external-ref'
        ? n
        : mode === 'stuck-polls'
          ? k
          : 1
  // How many futures the mode starts: external-ref starts none.
  const futures = mode === 'external-ref' ? 0 : total
  const counters = () => native.issue3748Counters()

  const worker = new Worker(new URL(import.meta.url), {
    workerData: { addon, mode, n, k },
  })
  await new Promise((resolve, reject) => {
    worker.once('message', resolve)
    worker.once('error', reject)
  })
  // Every future holds its borrow now.
  let started = await until(() => counters().started >= total)
  if (
    mode === 'pending' ||
    mode === 'spawn-on-drop' ||
    mode.startsWith('dispose-') ||
    mode === 'external-pending' ||
    mode === 'external-ref'
  ) {
    await worker.terminate()
  } else {
    // Every poll blocks now.
    started = started && (await until(() => native.issue3748InPoll() >= total))
    // mid-poll: the poll returns while the teardown waits for it. stuck-poll(s): the teardown
    // stops waiting, and the worker exits.
    await worker.terminate()
  }
  const atTerminate = counters()
  const hooksMs = native.issue3748TeardownHooksMs()
  native.issue3748ReleasePoll()

  // New instances on this thread may get the addresses of freed ones.
  const keep = []
  let bumpFailures = 0
  for (let i = 0; i < NEW_INSTANCES; i++) {
    const instance = new native.Issue3748Pending()
    keep.push(instance)
    try {
      instance.bump()
    } catch {
      bumpFailures++
    }
  }

  // No future may run on: open the gate and give them time.
  native.issue3748OpenGate(total)
  const settled = await until(() => counters().futuresDropped >= futures)
  if (mode === 'spawn-on-drop') {
    await until(
      () =>
        counters().spawnedCleanups + counters().spawnInDropPanicked >= total,
    )
  }
  await sleep(50)
  const after = counters()
  writeSync(2, `issue-3748 teardown hooks: ${hooksMs.toFixed(1)} ms, k ${k}\n`)
  const report = {}
  if (mode === 'stuck-polls') {
    // One wait for all K polls (about 100 ms), never K waits. Checked only where K waits are
    // clearly longer than one (K >= 4: at least 300 ms of room for a slow machine).
    report.teardownWaitBounded =
      hooksMs >= 0 && (k < 4 || hooksMs < k * TEARDOWN_BUDGET_MS)
  }
  if (EXTERNAL_MODES.includes(mode)) {
    // Payloads dropped by the end; the new class instances above are all kept.
    report.droppedAtEnd = after.dropped
  }
  writeSync(
    1,
    `issue-3748 ${JSON.stringify({
      ...report,
      started,
      settled,
      droppedAtTerminate: atTerminate.dropped,
      finalizedOnOwnerThread: atTerminate.finalizedOnOwnerThread,
      futuresDroppedAtTerminate: atTerminate.futuresDropped,
      futuresDroppedAfterInstance: after.futuresDroppedAfterInstance,
      resumed: after.resumed,
      resumedAfterDrop: after.resumedAfterDrop,
      tagMismatch: after.tagMismatch,
      bumpFailures,
      spawnedCleanups: after.spawnedCleanups,
      spawnInDropPanicked: after.spawnInDropPanicked,
      disposeFinalizedAtTerminate: atTerminate.disposeFinalized,
      disposeHandlesMadeAtTerminate: atTerminate.disposeHandlesMade,
    })}\n`,
  )
  process.exit(0)
}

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
//   returns 100 ms after the worker's teardown started, and the teardown waits for it.
// * stuck-poll: the same, but the poll returns only after the teardown stopped waiting (1 s):
//   the instance is kept (leaked), and the poll drops the future when it returns.
// * spawn-on-drop: the futures hold a value whose drop spawns a task on the async runtime (a
//   pooled connection returning to its pool); the teardown drops them with the runtime entered.
// Prints one line, `issue-3748 <json>`.
import { writeSync } from 'node:fs'
import {
  Worker,
  isMainThread,
  parentPort,
  workerData,
} from 'node:worker_threads'

const KINDS = 3
const MODES = ['pending', 'mid-poll', 'stuck-poll', 'spawn-on-drop']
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
  const { addon, mode, n } = workerData
  const native = load(addon)
  // Kept unhandled on purpose: the worker is terminated before any of them settles.
  if (mode === 'spawn-on-drop') {
    for (let i = 0; i < n; i++) {
      void new native.Issue3748Pending().waitSpawningOnDrop()
    }
  } else if (mode === 'pending') {
    for (let i = 0; i < n; i++) {
      void new native.Issue3748Pending().wait()
      void new native.Issue3748Pending().waitMut()
      void native.issue3748WaitArg(new native.Issue3748Pending())
    }
  } else {
    void new native.Issue3748Pending().waitInPoll()
    if (mode === 'mid-poll') {
      native.issue3748ReleasePollOnTeardown()
    }
  }
  parentPort.postMessage('calls made')
  setInterval(() => {}, 1000)
} else {
  const [addon, mode, nArg] = process.argv.slice(2, 5)
  if (!MODES.includes(mode)) {
    throw new Error(`unknown mode ${mode}, expected one of ${MODES.join(', ')}`)
  }
  const n = Number(nArg ?? 1)
  const total =
    mode === 'pending' ? KINDS * n : mode === 'spawn-on-drop' ? n : 1
  const native = load(addon)
  const counters = () => native.issue3748Counters()

  const worker = new Worker(new URL(import.meta.url), {
    workerData: { addon, mode, n },
  })
  await new Promise((resolve, reject) => {
    worker.once('message', resolve)
    worker.once('error', reject)
  })
  // Every future holds its borrow now.
  let started = await until(() => counters().started >= total)
  if (mode === 'pending' || mode === 'spawn-on-drop') {
    await worker.terminate()
  } else if (mode === 'mid-poll') {
    started = started && (await until(() => native.issue3748InPoll()))
    // The poll returns while the teardown waits for it.
    await worker.terminate()
  } else {
    started = started && (await until(() => native.issue3748InPoll()))
    // The teardown stops waiting for the poll after 1 s, and the worker exits.
    await worker.terminate()
  }
  const atTerminate = counters()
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
  const settled = await until(() => counters().futuresDropped >= total)
  if (mode === 'spawn-on-drop') {
    await until(
      () =>
        counters().spawnedCleanups + counters().spawnInDropPanicked >= total,
    )
  }
  await sleep(50)
  const after = counters()
  writeSync(
    1,
    `issue-3748 ${JSON.stringify({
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
    })}\n`,
  )
  process.exit(0)
}

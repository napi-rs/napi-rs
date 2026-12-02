// napi-rs#3748: a worker is terminated while `#[napi] async fn` calls on class instances
// (`&self`, `&mut self`, a `&T` argument) are pending. Env teardown runs the instances' wrap
// finalizers. Before the fix they freed the instances, so the futures resumed on freed memory
// (`resumedAfterDrop`), and their borrows stayed in the address-keyed borrow map, so a new
// instance at a reused address could fail a `&mut self` call (`bumpFailures`, allocator
// dependent).
// Usage: node <this file> <addon> <calls per kind>
// Prints one line, `issue-3748 <json>`.
import { writeSync } from 'node:fs'
import {
  Worker,
  isMainThread,
  parentPort,
  workerData,
} from 'node:worker_threads'

const KINDS = 3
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
  const { addon, n } = workerData
  const native = load(addon)
  for (let i = 0; i < n; i++) {
    // Kept unhandled on purpose: the worker is terminated before any of them settles.
    void new native.Issue3748Pending().wait()
    void new native.Issue3748Pending().waitMut()
    void native.issue3748WaitArg(new native.Issue3748Pending())
  }
  parentPort.postMessage('calls made')
  setInterval(() => {}, 1000)
} else {
  const [addon, nArg] = process.argv.slice(2, 4)
  const n = Number(nArg)
  const total = KINDS * n
  const native = load(addon)
  const counters = () => native.issue3748Counters()

  const worker = new Worker(new URL(import.meta.url), {
    workerData: { addon, n },
  })
  await new Promise((resolve, reject) => {
    worker.once('message', resolve)
    worker.once('error', reject)
  })
  // Every future is waiting at the gate: it holds its borrow.
  const started = await until(() => counters().started >= total)
  await worker.terminate()
  const droppedAtTerminate = counters().dropped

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

  native.issue3748OpenGate(total)
  const resumed = await until(() => {
    const now = counters()
    return now.resumed + now.resumedAfterDrop >= total
  })
  const after = counters()
  writeSync(
    1,
    `issue-3748 ${JSON.stringify({
      started,
      resumed,
      resumedAfterDrop: after.resumedAfterDrop,
      resumedAlive: after.resumed,
      tagMismatch: after.tagMismatch,
      droppedAtTerminate,
      bumpFailures,
    })}\n`,
  )
  process.exit(0)
}

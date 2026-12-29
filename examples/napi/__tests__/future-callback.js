// Futures whose task never completes in a live env: their callbacks must still be dropped on the
// JavaScript thread that made them, and a `dispose` must run if the promise is rejected.
// Usage: node <this file> <addon> <case>
// * shutdown: the async runtime shuts down and drops the tasks, on its threads. The promises are
//   rejected.
// * terminate: a worker is terminated while its futures are pending. The promises never settle.
// * terminate-queued: a worker blocks, its futures complete and queue their output to it, and it
//   is terminated. The promises never settle.
// Prints one line, `future-callback <json>`: the events of each call, and the rejections.
import { writeSync } from 'node:fs'
import {
  Worker,
  isMainThread,
  parentPort,
  workerData,
} from 'node:worker_threads'

const { addon, kase } = isMainThread
  ? { addon: process.argv[2], kase: process.argv[3] }
  : workerData

const module = { exports: {} }
process.dlopen(module, addon)
const native = module.exports

const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms))
const CALLS = {
  callback: (id, end) => native.futureCallbackSpawn(id, end, false),
  map: (id, end) => native.futureCallbackMap(id, end),
  dispose: (id, end) => native.futureCallbackDispose(id, end, 'ok'),
}
const spawnAll = (end) => Object.values(CALLS).map((call, id) => call(id, end))

const events = Object.fromEntries(Object.keys(CALLS).map((name) => [name, []]))
function readEvents() {
  Object.keys(CALLS).forEach((name, id) =>
    events[name].push(...native.futureCallbackTakeEvents(id)),
  )
}
async function untilAll(count) {
  const deadline = Date.now() + 10_000
  while (Object.values(events).some(({ length }) => length < count)) {
    if (Date.now() > deadline) return
    await sleep(1)
    readEvents()
  }
}

if (!isMainThread) {
  if (kase === 'terminate') {
    spawnAll('pending')
    setInterval(() => {}, 1000)
  } else {
    parentPort.postMessage('spawned')
    spawnAll('resolve')
    Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0)
  }
} else {
  const rejections = []
  if (kase === 'shutdown') {
    const promises = spawnAll('pending')
    await untilAll(1)
    const settled = Promise.allSettled(promises)
    native.shutdownAsyncRuntimeNow()
    for (const { reason } of await settled) rejections.push(reason?.message)
    readEvents()
  } else {
    const worker = new Worker(new URL(import.meta.url), {
      workerData: { addon, kase },
    })
    // The future of each call is pending, or done.
    await untilAll(1)
    // Its output is queued by now.
    if (kase === 'terminate-queued') await sleep(200)
    await worker.terminate()
    readEvents()
  }
  // A drop on a runtime thread may come later.
  await sleep(100)
  readEvents()
  writeSync(1, `future-callback ${JSON.stringify({ events, rejections })}\n`)
}

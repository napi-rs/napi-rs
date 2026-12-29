// A worker exits while a native thread drops the last handles of its threadsafe functions.
// Before the fix, a finalizer that ran during such a drop didn't wait for the release, and Node
// freed the threadsafe function under it: the process died on a signal. This needs a Node that
// frees the threadsafe function in that state, e.g. 22 and 24.13; newer releases (24.14, 25.4)
// keep it alive for the release.
// Usage: node <this file> <addon> <workers> <threadsafe functions per worker>
// Prints one line, `threadsafe-function-teardown <json>`.
import { writeSync } from 'node:fs'
import { Worker, isMainThread, workerData } from 'node:worker_threads'

function load(addon) {
  const module = { exports: {} }
  process.dlopen(module, addon)
  return module.exports
}

if (!isMainThread) {
  const { addon, count } = workerData
  load(addon).threadsafeFunctionTeardownStart(() => {}, count)
} else {
  const [addon, workers, count] = [
    process.argv[2],
    Number(process.argv[3]),
    Number(process.argv[4]),
  ]
  const native = load(addon)
  const total = { workers: 0, dropped: 0, finalized: 0 }
  for (let i = 0; i < workers; i++) {
    const worker = new Worker(new URL(import.meta.url), {
      workerData: { addon, count },
    })
    await new Promise((resolve, reject) => {
      worker.once('error', reject)
      worker.once('exit', resolve)
    })
    const [dropped, finalized] = native.threadsafeFunctionTeardownFinish()
    total.workers += 1
    total.dropped += dropped
    total.finalized += finalized
  }
  writeSync(1, `threadsafe-function-teardown ${JSON.stringify(total)}\n`)
}

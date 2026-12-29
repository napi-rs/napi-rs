// Workers read a `Uint8Array` field of a class in a loop and are terminated in the middle of it, so
// the conversion of the field to JavaScript fails at any of its steps. Before the fix, the field
// and the finalizer of the `ArrayBuffer` then both freed the data, and the process died on a signal.
// Usage: node <this file> <addon>
// Prints one line, `typed-array-getter-teardown <number of workers that exited>`.
import { writeSync } from 'node:fs'
import { setTimeout } from 'node:timers/promises'
import {
  Worker,
  isMainThread,
  parentPort,
  workerData,
} from 'node:worker_threads'

function load(addon) {
  const module = { exports: {} }
  process.dlopen(module, addon)
  return module.exports
}

const WORKERS = 32
const PARALLEL = 4

async function terminateWhileReading(addon, delay) {
  const worker = new Worker(new URL(import.meta.url), { workerData: addon })
  // Also rejects when the worker throws after it started to read.
  const exited = new Promise((resolve, reject) => {
    worker.once('exit', resolve)
    worker.once('error', reject)
  })
  const reading = new Promise((resolve) => worker.once('message', resolve))
  await Promise.race([reading, exited])
  await setTimeout(delay)
  await worker.terminate()
  await exited
}

if (!isMainThread) {
  const { Context } = load(workerData)
  parentPort.postMessage('reading')
  for (;;) void new Context().buffer
} else {
  const addon = process.argv[2]
  // Keeps the addon loaded after the last worker exits.
  load(addon)
  let exited = 0
  await Promise.all(
    Array.from({ length: PARALLEL }, async (_, lane) => {
      for (let i = lane; i < WORKERS; i += PARALLEL) {
        await terminateWhileReading(addon, i % 10)
        exited++
      }
    }),
  )
  writeSync(1, `typed-array-getter-teardown ${exited}\n`)
}

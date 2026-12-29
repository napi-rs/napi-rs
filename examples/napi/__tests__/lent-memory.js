// Rust still views memory that the addon lent to JavaScript when a worker exits, or after
// JavaScript transferred the memory. Before the fix, the finalizer of the memory freed it under the
// view: the process died on a signal, or the view read other bytes.
// Usage: node <this file> <addon> <case>
// Prints one line, `lent-memory <json>`.
import { writeSync } from 'node:fs'
import { setTimeout } from 'node:timers/promises'
import { setFlagsFromString } from 'node:v8'
import { runInNewContext } from 'node:vm'
import { Worker, isMainThread, workerData } from 'node:worker_threads'

function load(addon) {
  const module = { exports: {} }
  process.dlopen(module, addon)
  return module.exports
}

// Held until the env is torn down.
const held = []

const view = (kind, part = (value) => value) => ({
  lend: (native) =>
    held.push(native.lentMemoryView(part(native.lentMemoryLend(kind)))),
})
const viewWords = (kind) => ({
  lend: (native) =>
    held.push(native.lentMemoryViewWords(native.lentMemoryLend(kind))),
})
const viewOffThread = (name) => ({
  offThread: true,
  lend: (native) => void native[name](native.lentMemoryLend('Buffer')),
})

const cases = {
  Buffer: view('Buffer'),
  'a part of a Buffer': view('Buffer', (buffer) =>
    buffer.subarray(buffer.length / 2),
  ),
  BufferSlice: view('BufferSlice'),
  ArrayBuffer: view('ArrayBuffer', (buffer) => Buffer.from(buffer)),
  Uint8Array: view('Uint8Array'),
  'Uint8Array from_string': view('Uint8Array from_string'),
  'Uint8Array with_external_data': view('Uint8Array with_external_data'),
  Uint8ClampedSlice: view('Uint8ClampedSlice'),
  Uint32Array: viewWords('Uint32Array'),
  Uint32ArraySlice: viewWords('Uint32ArraySlice'),
  'Buffer on a native thread': viewOffThread('lentMemoryViewOnThread'),
  'Buffer in an async fn': viewOffThread('lentMemoryViewAsync'),
  '&[u8] in an async fn': viewOffThread('lentMemoryViewAsyncSlice'),
}

async function exitWorker(native, addon, name) {
  const worker = new Worker(new URL(import.meta.url), {
    workerData: { addon, name },
  })
  const exited = new Promise((resolve, reject) => {
    worker.once('error', reject)
    worker.once('exit', resolve)
  })
  if (cases[name].offThread) {
    // The worker waits for the pending promise of an `async fn`.
    const deadline = Date.now() + 30_000
    while (!native.lentMemoryIsViewed() && Date.now() < deadline)
      await setTimeout(1)
    await worker.terminate()
  }
  await exited
}

function viewAndTransfer(native) {
  const buffer = native.lentMemoryLend('Buffer')
  held.push(native.lentMemoryView(buffer))
  // The memory now belongs to an `ArrayBuffer` that nothing holds.
  buffer.buffer.transfer()
}

async function transfer(native) {
  setFlagsFromString('--expose-gc')
  const gc = runInNewContext('gc')
  const collect = async () => {
    // The finalizers run in later turns, and V8 frees the memory on another thread.
    for (let i = 0; i < 20; i++) {
      gc()
      await setTimeout(5)
    }
  }
  viewAndTransfer(native)
  await collect()
  // Now the view, which reads the memory.
  held.length = 0
  await collect()
}

if (!isMainThread) {
  const { addon, name } = workerData
  cases[name].lend(load(addon))
} else {
  const [addon, name] = process.argv.slice(2)
  const native = load(addon)
  await (name === 'transfer'
    ? transfer(native)
    : exitWorker(native, addon, name))
  const [read, intact, notified] = native.lentMemoryFinish()
  writeSync(1, `lent-memory ${JSON.stringify({ read, intact, notified })}\n`)
}

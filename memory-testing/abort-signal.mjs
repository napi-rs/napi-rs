import { createRequire } from 'node:module'

import prettyBytes from 'pretty-bytes'

import { displayMemoryUsageFromNode } from './util.mjs'

const require = createRequire(import.meta.url)
const { abortSignalTask } = require('./index.node')
const initialMemoryUsage = process.memoryUsage()

const WARMUP_CALLS = 200_000
const MEASURED_CALLS = 1_000_000
// A leaked `napi_ref` costs about 80 bytes, so a leak of one per signal grows
// RSS by about 80 MB over the measured calls. Without a leak it stays flat.
const MAX_GROWTH = 32 * 1024 * 1024

async function run(calls) {
  for (let i = 0; i < calls; i++) {
    await abortSignalTask(new AbortController().signal)
  }
}

// Node runs `napi_wrap` finalizers after the GC, from the event loop.
async function settledRss() {
  for (let i = 0; i < 3; i++) {
    global.gc()
    await new Promise((resolve) => setImmediate(resolve))
  }
  return process.memoryUsage().rss
}

await run(WARMUP_CALLS)
const rssBefore = await settledRss()
await run(MEASURED_CALLS)
const growth = (await settledRss()) - rssBefore
console.info(
  `RSS growth over ${MEASURED_CALLS} calls: ${prettyBytes(growth, { signed: true })}`,
)
if (growth > MAX_GROWTH) {
  console.error(
    `Potential memory leak: RSS grew more than ${prettyBytes(MAX_GROWTH)}`,
  )
  process.exit(1)
}

// The harness stops the container when its time is up, and fails if the
// container has already exited, so keep running until then.
while (true) {
  await run(100_000)
  displayMemoryUsageFromNode(initialMemoryUsage)
}

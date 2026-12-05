import { setTimeout } from 'node:timers/promises'
import { createRequire } from 'node:module'

import { displayMemoryUsageFromNode } from './util.mjs'

const require = createRequire(import.meta.url)
const { abortSignalTask } = require('./index.node')
const initialMemoryUsage = process.memoryUsage()
const iterations = Number(
  process.env.ABORT_SIGNAL_ITERATIONS ?? Number.POSITIVE_INFINITY,
)

for (let i = 1; i <= iterations; i++) {
  await abortSignalTask(new AbortController().signal)
  if (i % 10000 === 0) {
    displayMemoryUsageFromNode(initialMemoryUsage)
    await setTimeout(1000)
    global.gc()
  }
}

global.gc()
const finalMemoryUsage = process.memoryUsage()
console.info(
  JSON.stringify({
    iterations,
    rssDelta: finalMemoryUsage.rss - initialMemoryUsage.rss,
    heapUsedDelta: finalMemoryUsage.heapUsed - initialMemoryUsage.heapUsed,
    externalDelta: finalMemoryUsage.external - initialMemoryUsage.external,
  }),
)

// Composite signals, each made from one signal that lives on, passed to functions of the addon.
// Node.js keeps an `AbortSignal.any()` signal alive while it has an `abort` listener and a live
// source, so before the fix every signal here stayed alive.
// Usage: node --expose-gc <this file> <addon> <case>
// Prints `abort-signal-release <json>` with how many of the `total` signals are still alive.
import { writeSync } from 'node:fs'

const N = 200
const [addon, kase] = process.argv.slice(2)
const module = { exports: {} }
process.dlopen(module, addon)
const native = module.exports

const turn = () => new Promise((resolve) => setImmediate(resolve))
const alive = (refs) => refs.filter((ref) => ref.deref() !== undefined).length

const longLived = new AbortController()
const refs = []
const outcomes = {}
const count = (outcome) => {
  outcomes[outcome] = (outcomes[outcome] ?? 0) + 1
}

// Each gets a composite signal and the controller of its other source.
const cases = {
  fulfilled: (signal) => native.asyncTaskAbortProbe(signal, false),
  rejected: (signal) => native.asyncTaskAbortFailing(signal),
  cancelled: (signal, controller) =>
    native.asyncTaskAbortProbeAfter(signal, () => controller.abort()),
  'already-aborted': (signal, controller) => {
    controller.abort()
    return native.asyncTaskAbortProbe(signal, false)
  },
  // The second argument fails to convert after the signal.
  argument: (signal) => native.asyncTaskAbortProbe(signal, 'not a boolean'),
  // The function fails after the signal was converted.
  throws: (signal) =>
    native.asyncTaskAbortProbeAfter(signal, () => {
      throw new Error('before the task was queued')
    }),
  unused: (signal) => native.abortSignalUnused(signal),
  'on-abort-task': (signal) => native.asyncTaskCountOnAbort(signal),
  // A callback without a task is kept until the signal aborts.
  'on-abort': (signal, controller) => {
    native.abortSignalCountOnAbort(signal)
    controller.abort()
  },
}

async function run() {
  const settled = []
  for (let i = 0; i < N; i++) {
    const controller = new AbortController()
    const signal = AbortSignal.any([longLived.signal, controller.signal])
    refs.push(new WeakRef(signal))
    try {
      settled.push(
        Promise.resolve(cases[kase](signal, controller)).then(
          () => count('fulfilled'),
          (error) => count(error.message),
        ),
      )
    } catch (error) {
      count(`threw ${error.message}`)
    }
  }
  await Promise.all(settled)
}

await run()
// `deref` keeps a live signal alive until its job ends, so each round starts with a new turn.
// The last signal can stay in a register or a stack slot, so one may survive.
for (let i = 0; i < 20 && alive(refs) > 1; i++) {
  await turn()
  globalThis.gc()
  await turn()
}
writeSync(
  1,
  `abort-signal-release ${JSON.stringify({ outcomes, total: refs.length, alive: alive(refs), sourceAborted: longLived.signal.aborted })}\n`,
)

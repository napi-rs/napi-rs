import { spawnSync } from 'node:child_process'
import { getEventListeners } from 'node:events'
import { dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'

import test from 'ava'

import {
  abortSignalCountOnAbort,
  abortSignalOnAbortCalls,
  abortSignalUnused,
  asyncTaskAbortFailing,
  asyncTaskAbortProbe,
  asyncTaskAbortProbeAfter,
  asyncTaskCountOnAbort,
} from '../index.cjs'
import { loadedAddon } from './multi-env-helpers.js'

const __dirname = dirname(fileURLToPath(import.meta.url))

const listeners = (signal: AbortSignal) =>
  getEventListeners(signal, 'abort').length

// `AbortSignal.any()` came with Node.js 20.3.
for (const [kase, outcomes] of Object.entries({
  fulfilled: { fulfilled: 200 },
  rejected: { 'compute failed': 200 },
  cancelled: { AbortError: 200 },
  'already-aborted': { AbortError: 200 },
  argument: {
    'threw Failed to convert napi value into rust type `bool`': 200,
  },
  throws: { 'threw before the task was queued': 200 },
  unused: { fulfilled: 200 },
  'on-abort-task': { fulfilled: 200 },
  'on-abort': { fulfilled: 200 },
})) {
  test.skipIf(
    Boolean(process.env.WASI_TEST) || typeof AbortSignal.any !== 'function',
  )(`a signal is released when the addon is done with it (${kase})`, (t) => {
    const result = spawnSync(
      process.execPath,
      [
        '--expose-gc',
        join(__dirname, 'abort-signal-release.js'),
        loadedAddon(),
        kase,
      ],
      { encoding: 'utf8', env: process.env, timeout: 60_000 },
    )
    const output = `${result.stdout}\n${result.stderr}`
    t.is(result.status, 0, output)
    const line = result.stdout
      .split('\n')
      .find((text) => text.startsWith('abort-signal-release '))
    t.truthy(line, output)
    const report = JSON.parse(line!.slice('abort-signal-release '.length))
    t.deepEqual(report.outcomes, outcomes)
    t.is(report.total, 200)
    t.true(report.alive <= 1, output)
  })
}

test.serial(
  'a completed AsyncTask leaves no listener on its signal',
  async (t) => {
    const { signal } = new AbortController()
    const fulfilled = asyncTaskAbortProbe(signal, false)
    t.is(listeners(signal), 1)
    t.is(await fulfilled, 1)
    t.is(listeners(signal), 0)
    await t.throwsAsync(asyncTaskAbortFailing(signal), {
      message: 'compute failed',
    })
    t.is(listeners(signal), 0)
    // And none when no task was made from the signal.
    t.throws(() => asyncTaskAbortProbe(signal, 'not a boolean' as never))
    t.is(listeners(signal), 0)
    abortSignalUnused(signal)
    t.is(listeners(signal), 0)
    t.throws(
      () =>
        asyncTaskAbortProbeAfter(signal, () => {
          throw new Error('before the task was queued')
        }),
      { message: 'before the task was queued' },
    )
    t.is(listeners(signal), 0)
  },
)

test.serial(
  'tasks that share a signal keep its listener until the last one',
  async (t) => {
    const controller = new AbortController()
    const { signal } = controller
    await asyncTaskAbortProbe(signal, false)
    const tasks = Array.from({ length: 20 }, () =>
      asyncTaskAbortProbe(signal, false).then(() => listeners(signal)),
    )
    t.is(listeners(signal), 1)
    const counts = await Promise.all(tasks)
    t.true(
      counts.every((count) => count <= 1),
      String(counts),
    )
    t.is(listeners(signal), 0)
    // The signal still cancels a task that comes later.
    const late = asyncTaskAbortProbeAfter(signal, () => controller.abort())
    await t.throwsAsync(late, { name: 'AbortError', message: 'AbortError' })
    t.is(listeners(signal), 0)
  },
)

test.serial(
  'an aborted signal keeps no listener, and gets none from later tasks',
  async (t) => {
    const controller = new AbortController()
    const { signal } = controller
    abortSignalCountOnAbort(signal)
    t.is(listeners(signal), 1)
    controller.abort()
    t.is(listeners(signal), 0)
    await t.throwsAsync(asyncTaskAbortProbe(signal, false), {
      name: 'AbortError',
    })
    t.is(listeners(signal), 0)
  },
)

// The callback belongs to the task, so an abort after the task has completed must not run it.
// Without a task nothing tells when it is done, so it stays.
test.serial(
  'an abort runs on_abort callbacks only of unfinished work',
  async (t) => {
    const controller = new AbortController()
    const { signal } = controller
    const before = abortSignalOnAbortCalls()
    t.is(await asyncTaskCountOnAbort(signal), 1)
    abortSignalCountOnAbort(signal)
    t.is(await asyncTaskCountOnAbort(signal), 1)
    t.is(listeners(signal), 1)
    controller.abort()
    t.is(abortSignalOnAbortCalls(), before + 1)

    const aborted = new AbortController()
    const task = asyncTaskCountOnAbort(aborted.signal)
    aborted.abort()
    t.is(abortSignalOnAbortCalls(), before + 2)
    // The pool may have started it before the abort.
    await task.catch(() => {})
  },
)

// What `removeEventListener` does is up to JavaScript. It must not change how the task or the
// call ends, and the signal must keep working.
test.serial(
  'a signal whose removeEventListener is missing or throws still works',
  async (t) => {
    for (const value of [
      undefined,
      () => {
        throw new Error('removeEventListener failed')
      },
    ]) {
      const controller = new AbortController()
      const { signal } = controller
      Object.defineProperty(signal, 'removeEventListener', { value })
      t.is(await asyncTaskAbortProbe(signal, false), 1)
      t.throws(() => asyncTaskAbortProbe(signal, 'not a boolean' as never), {
        message: 'Failed to convert napi value into rust type `bool`',
      })
      t.is(await asyncTaskAbortProbe(signal, false), 1)
      // The listener could not be removed, so it is used again rather than joined by more.
      t.is(listeners(signal), 1)
      const task = asyncTaskAbortProbeAfter(signal, () => controller.abort())
      await t.throwsAsync(task, { name: 'AbortError' })
    }
  },
)

test.serial(
  'a signal can be used again from inside removeEventListener',
  async (t) => {
    const controller = new AbortController()
    const { signal } = controller
    const nested: Promise<number>[] = []
    Object.defineProperty(signal, 'removeEventListener', {
      configurable: true,
      value(type: string, listener: () => void) {
        Reflect.deleteProperty(signal, 'removeEventListener')
        nested.push(asyncTaskAbortProbe(signal, false))
        signal.removeEventListener(type, listener)
      },
    })
    t.is(await asyncTaskAbortProbe(signal, false), 1)
    t.is(nested.length, 1)
    t.is(await nested[0], 1)
    t.is(listeners(signal), 0)
    const late = asyncTaskAbortProbeAfter(signal, () => controller.abort())
    await t.throwsAsync(late, { name: 'AbortError' })
  },
)

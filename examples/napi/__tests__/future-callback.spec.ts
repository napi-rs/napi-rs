import { spawnSync } from 'node:child_process'
import { createRequire } from 'node:module'
import { dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'

import test from 'ava'

import { loadedAddon } from './multi-env-helpers.js'

const __dirname = dirname(fileURLToPath(import.meta.url))

type End = 'resolve' | 'reject' | 'panic'

// These exports are not in the typings.
const native: {
  futureCallbackTakeEvents(id: number): string[]
  futureCallbackSpawn(
    id: number,
    end: End,
    capturePanics: boolean,
  ): Promise<number>
  futureCallbackMap(id: number, end: End): Promise<number>
  futureCallbackDispose(
    id: number,
    end: End,
    how: 'ok' | 'throw' | 'fail' | 'panic',
  ): Promise<number>
  futureCallbackDisposeInconvertible(id: number): Promise<never>
} = createRequire(import.meta.url)('../index.cjs')

// A panic aborts a WASI addon. The Emscripten lanes set WASI_TEST too, but they unwind.
const noUnwind = Boolean(process.env.WASI_TEST && !process.env.EMSCRIPTEN_TEST)

// wasm32-unknown-emscripten: without the hosted event loop, a call that spawns a future on the
// built-in Tokio rejects.
const noTokioAsync =
  Boolean(process.env.EMSCRIPTEN_TEST) && !process.env.EMSCRIPTEN_HOSTED_TOKIO

let nextId = 1000

// How the promise of a call settled, and what happened to its callback by then.
async function run(call: (id: number) => Promise<number>) {
  const id = nextId++
  let settled: unknown
  try {
    settled =
      (await call(id)) === id ? 'resolved' : 'resolved with another value'
  } catch (error) {
    settled = (error as Error).message
  }
  return [settled, ...native.futureCallbackTakeEvents(id)]
}

const { futureCallbackSpawn, futureCallbackMap, futureCallbackDispose } = native
const panicked = /the future panicked/

test.skipIf(!noTokioAsync)(
  'the callback of a future that the runtime refuses is dropped on the JavaScript thread',
  async (t) => {
    for (const [call, expected] of [
      [(id) => futureCallbackSpawn(id, 'resolve', false), ['dropped']],
      [(id) => futureCallbackMap(id, 'resolve'), ['dropped']],
      [
        (id) => futureCallbackDispose(id, 'resolve', 'ok'),
        ['disposed', 'dropped'],
      ],
    ] as [(id: number) => Promise<number>, string[]][]) {
      const [settled, ...events] = await run(call)
      t.regex(String(settled), /hosted Tokio LocalEventLoop/)
      t.deepEqual(events, expected)
    }
  },
)

for (const [name, call] of Object.entries({
  spawn_future_with_callback: (id: number, end: End) =>
    futureCallbackSpawn(id, end, false),
  build_with_map: futureCallbackMap,
})) {
  test.skipIf(noTokioAsync)(
    `${name}: the callback of a future that resolves is called and dropped on the JavaScript thread`,
    async (t) => {
      t.deepEqual(await run((id) => call(id, 'resolve')), [
        'resolved',
        'future done',
        'called',
        'dropped',
      ])
    },
  )

  test.skipIf(noTokioAsync)(
    `${name}: the callback of a future that fails is dropped on the JavaScript thread`,
    async (t) => {
      t.deepEqual(await run((id) => call(id, 'reject')), [
        'the future failed',
        'dropped',
      ])
    },
  )

  test.skipIf(noUnwind || noTokioAsync)(
    `${name}: the callback of a future that panics is dropped on the JavaScript thread`,
    async (t) => {
      const [settled, ...events] = await run((id) => call(id, 'panic'))
      t.regex(String(settled), panicked)
      t.deepEqual(events, ['dropped'])
    },
  )
}

test.skipIf(noUnwind || noTokioAsync)(
  'spawn_future_with_callback: a callback that panics when it is dropped keeps the error of the future',
  async (t) => {
    t.deepEqual(await run((id) => futureCallbackSpawn(id, 'reject', true)), [
      'the future failed',
      'dropped',
    ])
  },
)

test.skipIf(noTokioAsync)(
  'with_dispose: dispose runs once on the JavaScript thread, however the future ends',
  async (t) => {
    t.deepEqual(await run((id) => futureCallbackDispose(id, 'resolve', 'ok')), [
      'resolved',
      'future done',
      'disposed',
      'dropped',
    ])
    t.deepEqual(await run((id) => futureCallbackDispose(id, 'reject', 'ok')), [
      'the future failed',
      'disposed',
      'dropped',
    ])
    t.deepEqual(await run(native.futureCallbackDisposeInconvertible), [
      'the conversion failed',
      'disposed',
      'dropped',
    ])
  },
)

test.skipIf(noUnwind || noTokioAsync)(
  'with_dispose: dispose runs once on the JavaScript thread when the future panics',
  async (t) => {
    const [settled, ...events] = await run((id) =>
      futureCallbackDispose(id, 'panic', 'ok'),
    )
    t.regex(String(settled), panicked)
    t.deepEqual(events, ['disposed', 'dropped'])
  },
)

for (const how of ['throw', 'fail', 'panic'] as const) {
  test.skipIf(noTokioAsync || (noUnwind && how === 'panic'))(
    `with_dispose: a future that fails keeps its error when dispose goes wrong too: ${how}`,
    async (t) => {
      t.deepEqual(await run((id) => futureCallbackDispose(id, 'reject', how)), [
        'the future failed',
        'disposed',
        'dropped',
      ])
    },
  )
}

// Each case shuts the async runtime down or terminates a worker, so it runs in a child process.
// The WASI lanes have no native teardown.
const CANCELLED = 'task was cancelled before completion'
for (const [kase, started, disposed, rejections] of [
  ['shutdown', 'future pending', ['disposed'], Array(3).fill(CANCELLED)],
  ['terminate', 'future pending', [], []],
  ['terminate-queued', 'future done', [], []],
] as const) {
  test.skipIf(Boolean(process.env.WASI_TEST))(
    `the callback of a future that never completes is dropped on the JavaScript thread: ${kase}`,
    (t) => {
      const result = spawnSync(
        process.execPath,
        [join(__dirname, 'future-callback.js'), loadedAddon(), kase],
        { encoding: 'utf8', env: process.env, timeout: 60_000 },
      )
      const output = `${result.stdout}\n${result.stderr}`
      t.is(result.error, undefined, result.error?.stack)
      t.is(result.signal, null, output)
      t.is(result.status, 0, output)
      const line = result.stdout.match(/^future-callback (.*)$/m)
      t.truthy(line, output)
      const report = JSON.parse(line![1])
      if (kase === 'terminate-queued') {
        // Node may still deliver a queued output while it tears the env down.
        for (const [name, events] of Object.entries<string[]>(report.events))
          report.events[name] = events.filter(
            (event) => event !== 'called' && event !== 'disposed',
          )
      }
      t.deepEqual(report, {
        events: {
          callback: [started, 'dropped'],
          map: [started, 'dropped'],
          dispose: [started, ...disposed, 'dropped'],
        },
        rejections,
      })
    },
  )
}

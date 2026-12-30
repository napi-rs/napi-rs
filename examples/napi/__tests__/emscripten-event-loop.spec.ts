import { readFileSync } from 'node:fs'

import test from 'ava'

import {
  asyncMultiTwo,
  callInNewEventLoop,
  eventLoopIdAfterSleep,
  shutdownRuntime,
} from '../index.cjs'

test.after(() => {
  shutdownRuntime()
})

// `EmscriptenEventLoop` exists only with the hosted Tokio event loop on
// wasm32-unknown-emscripten.
const hostedTokio = Boolean(process.env.EMSCRIPTEN_HOSTED_TOKIO)

test.skipIf(!process.env.EMSCRIPTEN_TEST || hostedTokio)(
  'a built-in Tokio async fn rejects without the hosted loop',
  async (t) => {
    await t.throwsAsync(() => asyncMultiTwo(2), {
      message: /require the experimental hosted Tokio LocalEventLoop/,
    })
  },
)

test.skipIf(!hostedTokio)(
  'an async fn called inside EmscriptenEventLoop::enter runs on that loop',
  async (t) => {
    const ambient = await eventLoopIdAfterSleep(1)
    // Each call drops its loop when it returns. The pending async fn keeps
    // that loop alive until it settles.
    const [first, second] = await Promise.all([
      callInNewEventLoop(() => eventLoopIdAfterSleep(5)),
      callInNewEventLoop(() => eventLoopIdAfterSleep(5)),
    ])
    t.not(first, ambient)
    t.not(second, ambient)
    t.not(first, second)
    // Leaving `enter` restores the ambient loop.
    t.is(await eventLoopIdAfterSleep(1), ambient)
  },
)

// A separate instance, so disposing it leaves the suite's binding alone.
async function createIsolatedInstance() {
  const loader = new URL('../example.emscripten-deferred.js', import.meta.url)
  const { createInstance } = await import(loader.href)
  return createInstance(
    readFileSync(new URL('../example.wasm32-emscripten.wasm', import.meta.url)),
  )
}

test.skipIf(!hostedTokio)(
  'dispose drops a sleeping task instead of waiting for it',
  async (t) => {
    const instance = await createIsolatedInstance()
    const { asyncFnSleep, asyncTaskSettleCounters } = instance.exports
    // Its promise stays pending, as on every wasm target: a dropped task does
    // not reject there.
    asyncFnSleep(60_000)
    // The task first runs on a later host tick. Wait until it sleeps.
    while (asyncTaskSettleCounters().asyncFnSleepsStarted === 0) {
      await new Promise((resolve) => setTimeout(resolve, 1))
    }
    const start = performance.now()
    await instance.dispose()
    // Waiting for the sleep would take 60 s. Dropping it takes milliseconds.
    t.true(performance.now() - start < 5_000)
  },
)

test.skipIf(!hostedTokio)(
  'Tokio starts again on the next use after shutdownRuntime',
  async (t) => {
    const instance = await createIsolatedInstance()
    try {
      const { asyncFnSleep, shutdownRuntime } = instance.exports
      t.is(await asyncFnSleep(1), 1)
      shutdownRuntime()
      t.is(await asyncFnSleep(1), 1)
    } finally {
      await instance.dispose()
    }
  },
)

test.skipIf(!hostedTokio)(
  'a shutdown from inside a task finishes after the tick',
  async (t) => {
    const instance = await createIsolatedInstance()
    try {
      const { asyncFnSleep, shutdownRuntimeInTask } = instance.exports
      await shutdownRuntimeInTask()
      t.is(await asyncFnSleep(1), 1)
    } finally {
      await instance.dispose()
    }
  },
)

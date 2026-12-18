import { readFileSync } from 'node:fs'

import test from 'ava'

import {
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
    // Its promise stays pending, as on every wasm target: a dropped task does
    // not reject there.
    instance.exports.asyncFnSleep(60_000)
    await instance.dispose()
    t.pass()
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

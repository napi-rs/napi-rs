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

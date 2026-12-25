import { constants } from 'node:buffer'
import { once } from 'node:events'
import { createRequire } from 'node:module'
import { Worker } from 'node:worker_threads'

import test from 'ava'

// @ts-expect-error
import bindings from '../../index.node'

test('should resolve deferred from background thread', async (t) => {
  const promise = bindings.testDeferred(false)
  t.assert(promise instanceof Promise)

  const result = await promise
  t.is(result, 15)
})

test('should reject deferred from background thread', async (t) => {
  await t.throwsAsync(() => bindings.testDeferred(true), { message: 'Fail' })
})

// napi cannot build this rejection. This addon has no `deferred_trace`, so the error comes from
// another place than in `@examples/napi`. A worker settles in another way than the main thread.
const TOO_LONG = constants.MAX_STRING_LENGTH + 1

test('should reject with a fallback error when the rejection cannot be built', async (t) => {
  await t.throwsAsync(() => bindings.testDeferredLongMessage(TOO_LONG), {
    message: 'Rejection failed',
  })
})

test('should reject with a fallback error in a worker', async (t) => {
  const worker = new Worker(
    `
      const { parentPort, workerData } = require('node:worker_threads')
      require(workerData).testDeferredLongMessage(${TOO_LONG}).then(
        () => parentPort.postMessage('fulfilled'),
        (error) => parentPort.postMessage(error.message),
      )
    `,
    {
      eval: true,
      workerData: createRequire(import.meta.url).resolve('../../index.node'),
    },
  )
  const [message] = await once(worker, 'message')
  t.is(message, 'Rejection failed')
})

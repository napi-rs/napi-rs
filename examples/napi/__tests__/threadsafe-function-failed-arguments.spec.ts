import { spawnSync } from 'node:child_process'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'

import test from 'ava'

import {
  tsfnCatchFailingCallback,
  tsfnCatchNestedJson,
  tsfnCatchNestedJsonHandled,
  tsfnCatchThrowingConversion,
  tsfnCatchThrowingConversionHandled,
  tsfnReturnValueOfNestedJson,
  tsfnReturnValueOfNestedJsonHandled,
} from '../index.cjs'

// The arguments of a `ThreadsafeFunction` call are converted on the JavaScript thread, after the
// call was queued. When that failed, the Rust code that waits for the call used to be dropped: the
// error ended the process, or was replaced by one that only said that the sender was gone.

const __dirname = fileURLToPath(new URL('.', import.meta.url))

// Tokio futures don't run on the Emscripten targets without a hosted runtime.
const noTokioAsync =
  Boolean(process.env.EMSCRIPTEN_TEST) && !process.env.EMSCRIPTEN_HOSTED_TOKIO
const asyncTest = test.skipIf(noTokioAsync)

// The deepest JSON that converts has 128 levels.
const DEEPEST = 128
const TOO_DEEP = DEEPEST + 1
const tooDeep = {
  code: 'InvalidArg',
  message: 'Exceeded maximum JSON nesting depth',
}

function neverCalled(): never {
  throw new Error('The callback must not be called')
}

asyncTest(
  'call_async_catch still calls the callback at the limit',
  async (t) => {
    t.is(await tsfnCatchNestedJson(() => 1, DEEPEST), 1)
    t.is(await tsfnCatchNestedJsonHandled(() => 2, DEEPEST), 2)
  },
)

asyncTest(
  'call_async_catch returns the error of an argument that does not convert',
  async (t) => {
    await t.throwsAsync(tsfnCatchNestedJson(neverCalled, TOO_DEEP), tooDeep)
  },
)

asyncTest(
  'call_async_catch with CalleeHandled gives the error to the callback too',
  async (t) => {
    const errors: (Error | null)[] = []
    await t.throwsAsync(
      tsfnCatchNestedJsonHandled((err) => {
        errors.push(err)
        return 1
      }, TOO_DEEP),
      tooDeep,
    )
    t.is(errors.length, 1)
    t.like(errors[0], tooDeep)
  },
)

asyncTest(
  'a callback that throws the error it got does not end the process',
  async (t) => {
    await t.throwsAsync(
      tsfnCatchNestedJsonHandled((err) => {
        if (err) {
          throw err
        }
        return 1
      }, TOO_DEEP),
      tooDeep,
    )
    // Not what the callback throws because it ignores the error.
    await t.throwsAsync(
      tsfnCatchNestedJsonHandled((_err, value) => value.length, TOO_DEEP),
      tooDeep,
    )
  },
)

asyncTest(
  'call_with_return_value gives the error to its Rust callback',
  async (t) => {
    await t.throwsAsync(
      tsfnReturnValueOfNestedJson(neverCalled, TOO_DEEP),
      tooDeep,
    )
  },
)

asyncTest(
  'a Rust callback that hands back an error JavaScript already got does not end the process',
  async (t) => {
    const errors: (Error | null)[] = []
    const reason = await tsfnReturnValueOfNestedJsonHandled((err) => {
      errors.push(err)
      return 1
    }, TOO_DEEP)
    t.is(reason, tooDeep.message)
    t.is(errors.length, 1)
    t.like(errors[0], tooDeep)
  },
)

asyncTest('an exception a conversion throws is the error', async (t) => {
  const thrown = { message: 'thrown by the conversion' }
  await t.throwsAsync(tsfnCatchThrowingConversion(neverCalled), thrown)

  const errors: (Error | null)[] = []
  await t.throwsAsync(
    tsfnCatchThrowingConversionHandled((err) => {
      errors.push(err)
      throw err
    }),
    thrown,
  )
  t.is(errors.length, 1)
  t.true(errors[0] instanceof RangeError)
  t.like(errors[0], thrown)
})

asyncTest(
  'an error of the closure that makes the arguments is returned',
  async (t) => {
    await t.throwsAsync(tsfnCatchFailingCallback(neverCalled), {
      code: 'InvalidArg',
      message: 'no arguments today',
    })
  },
)

// `call` has nobody to give the error to, and `call_async` says that it ends the process.
for (const name of ['tsfnCallNestedJson', 'tsfnCallAsyncNestedJson']) {
  test.skipIf(Boolean(process.env.WASI_TEST))(
    `${name} still ends the process with the error`,
    (t) => {
      const { status, signal, stdout, stderr } = spawnSync(
        process.execPath,
        [join(__dirname, 'threadsafe-function-failed-arguments.js'), name],
        { encoding: 'utf8', timeout: 60_000 },
      )
      t.is(signal, null, stderr)
      t.is(status, 1, stderr)
      t.regex(stderr, /Exceeded maximum JSON nesting depth/)
      t.notRegex(stdout, /called/)
    },
  )
}

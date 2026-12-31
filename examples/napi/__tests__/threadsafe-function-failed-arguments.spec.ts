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

// Counts its calls: what a callback throws is ignored after a failed conversion.
function countCalls() {
  const callback = () => {
    callback.calls += 1
    return 0
  }
  callback.calls = 0
  return callback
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
    const callback = countCalls()
    await t.throwsAsync(tsfnCatchNestedJson(callback, TOO_DEEP), tooDeep)
    t.is(callback.calls, 0)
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
    const callback = countCalls()
    await t.throwsAsync(
      tsfnReturnValueOfNestedJson(callback, TOO_DEEP),
      tooDeep,
    )
    t.is(callback.calls, 0)
  },
)

asyncTest(
  'a Rust callback that fails after JavaScript got the error does not end the process',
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
  const callback = countCalls()
  await t.throwsAsync(tsfnCatchThrowingConversion(callback), thrown)
  t.is(callback.calls, 0)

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
    const callback = countCalls()
    await t.throwsAsync(tsfnCatchFailingCallback(callback), {
      code: 'InvalidArg',
      message: 'no arguments today',
    })
    t.is(callback.calls, 0)
  },
)

function runInChild(name: string, ...execArgv: string[]) {
  return spawnSync(
    process.execPath,
    [
      ...execArgv,
      join(__dirname, 'threadsafe-function-failed-arguments.js'),
      name,
    ],
    { encoding: 'utf8', timeout: 60_000 },
  )
}

// Node ends the process with this flag, and only warns without it, when an exception is still
// pending after the call.
test.skipIf(Boolean(process.env.WASI_TEST))(
  'a Rust callback that fails after JavaScript got the error leaves no exception pending',
  (t) => {
    const { status, signal, stdout, stderr } = runInChild(
      'tsfnReturnValueOfNestedJsonHandled',
      '--force-node-api-uncaught-exceptions-policy',
    )
    t.is(signal, null, stderr)
    t.is(status, 0, stderr)
    t.regex(stdout, /called/)
    t.notRegex(stderr, /DEP0168/)
  },
)

// `call` has nobody to give the error to, and `call_async` says that it ends the process.
for (const name of ['tsfnCallNestedJson', 'tsfnCallAsyncNestedJson']) {
  test.skipIf(Boolean(process.env.WASI_TEST))(
    `${name} still ends the process with the error`,
    (t) => {
      const { status, signal, stdout, stderr } = runInChild(name)
      t.is(signal, null, stderr)
      t.is(status, 1, stderr)
      t.regex(stderr, /Exceeded maximum JSON nesting depth/)
      t.notRegex(stdout, /called/)
    },
  )
}

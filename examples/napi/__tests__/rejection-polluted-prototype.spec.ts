import test from 'ava'

import { readReport, runChild } from './child-process-helpers.js'
import { noTokioAsync } from './test-env.js'

// With `deferred_trace`, napi-rs puts the message and the code of a rejection on a trace error.
// A polluted prototype must not leave the promise pending for ever with the exception reported
// as uncaught. Each case runs in a child process, because it pollutes a prototype of the whole
// realm. The child loads the same binding as this lane (native or WASI).
function run(kind: string) {
  const child = runChild('rejection-polluted-prototype.js', [kind], {
    timeout: 60_000,
  })
  const report = readReport(child.result, 'rejection')
  // Not compared: 'native', or the WASI flavor of the lane.
  delete report?.target
  return { ...child, report }
}

const OWN_ERROR = {
  settled: 'rejected',
  name: 'Error',
  message: 'Async Error',
  code: 'InvalidArg',
  uncaught: [],
}

// The code is an own data property: an assignment ran the setter, and the promise stayed pending.
test.skipIf(noTokioAsync)(
  'a throwing setter on Error.prototype.code does not stop a rejection',
  (t) => {
    const { result, output, report } = run('code-setter')
    t.is(result.status, 0, output)
    t.deepEqual(report, OWN_ERROR, output)
  },
)

// An `AsyncTask` has no trace error. On WASI the code of its error is assigned, so the promise is
// rejected with what the setter throws.
test('a throwing setter on Error.prototype.code does not stop the rejection of an AsyncTask', (t) => {
  const { result, output, report } = run('task-code-setter')
  t.is(result.status, 0, output)
  t.deepEqual(
    report,
    process.env.WASI_TEST
      ? {
          settled: 'rejected',
          name: 'Error',
          message: 'thrown by the code setter',
          uncaught: [],
        }
      : {
          settled: 'rejected',
          name: 'Error',
          message: '\0',
          code: 'GenericFailure',
          uncaught: [],
        },
    output,
  )
})

// Node, Bun and Deno define the property natively. emnapi (WASI) builds a JavaScript descriptor
// object, which inherits `get` and is then invalid: the define call throws, and the promise is
// rejected with that `TypeError`. A WASI flavor that builds the rejection inside the call, before
// the prototype is polluted, rejects with its own error.
test('an accessor key on Object.prototype does not leave a rejection pending', (t) => {
  const { result, output, report } = run('descriptor-get')
  t.is(result.status, 0, output)
  if (process.env.WASI_TEST) {
    t.is(report?.settled, 'rejected', output)
    t.true(['TypeError', 'Error'].includes(report?.name), output)
    t.deepEqual(report?.uncaught, [], output)
  } else {
    t.deepEqual(report, OWN_ERROR, output)
  }
})

// No `Error` is built around a value thrown during conversion, so the pollution cannot replace it.
test.skipIf(noTokioAsync)(
  'a value thrown while an async fn result is converted survives a polluted Object.prototype',
  (t) => {
    const { result, output, report } = run('conversion-descriptor-get')
    t.is(result.status, 0, output)
    t.deepEqual(
      report,
      { settled: 'rejected', value: 'thrown in conversion', uncaught: [] },
      output,
    )
  },
)

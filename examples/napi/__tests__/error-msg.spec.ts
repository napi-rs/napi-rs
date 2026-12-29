import { spawnSync } from 'node:child_process'
import { fileURLToPath } from 'node:url'

import test from 'ava'

import {
  acceptSlice,
  acceptUint8ArraySlice,
  acceptUint8ClampedSlice,
  receiveString,
  shutdownRuntime,
} from '../index.cjs'

test.after(() => {
  shutdownRuntime()
})

test('Function message', (t) => {
  // @ts-expect-error
  t.throws(() => receiveString(function a() {}), {
    message:
      'Failed to convert JavaScript value `function a(..) ` into rust type `String`',
  })
  // @ts-expect-error
  t.throws(() => receiveString(() => {}), {
    message:
      'Failed to convert JavaScript value `function anonymous(..) ` into rust type `String`',
  })
  // @ts-expect-error
  t.throws(() => receiveString(1), {
    message:
      'Failed to convert JavaScript value `Number 1 ` into rust type `String`',
  })
  t.throws(
    () =>
      // @ts-expect-error
      receiveString({
        a: 1,
        b: {
          foo: 'bar',
          s: false,
        },
      }),
    {
      message:
        'Failed to convert JavaScript value `Object {"a":1,"b":{"foo":"bar","s":false}}` into rust type `String`',
    },
  )
  // @ts-expect-error
  t.throws(() => receiveString(Symbol('1')), {
    message:
      'Failed to convert JavaScript value `Symbol` into rust type `String`',
  })

  // @ts-expect-error
  t.throws(() => receiveString(), {
    message:
      'Failed to convert JavaScript value `Undefined` into rust type `String`',
  })

  // @ts-expect-error
  t.throws(() => receiveString(null), {
    message:
      'Failed to convert JavaScript value `Null` into rust type `String`',
  })

  // @ts-expect-error
  t.throws(() => receiveString(100n), {
    message:
      'Failed to convert JavaScript value `BigInt 100 ` into rust type `String`',
  })
})

test('TypedArray slice message', (t) => {
  // @ts-expect-error
  t.throws(() => acceptSlice(new Uint16Array(1)), {
    message: 'Expected Uint8Array, got Uint16Array',
  })
  // @ts-expect-error
  t.throws(() => acceptUint8ArraySlice(new Float64Array(1)), {
    message: 'Expected Uint8Array, got Float64Array',
  })
  // @ts-expect-error
  t.throws(() => acceptUint8ClampedSlice(new Uint8Array(1)), {
    message: 'Expected Uint8ClampedArray, got Uint8Array',
  })
})

test('Message for a reference dropped without unref', (t) => {
  const { stderr, status } = spawnSync(
    process.execPath,
    [
      '-e',
      `require(process.argv[1]).dropRefsWithoutUnref({}, Symbol(), {})
       process.exit(0)`,
      fileURLToPath(new URL('../index.cjs', import.meta.url)),
    ],
    { encoding: 'utf8' },
  )
  t.is(status, 0, stderr)
  t.deepEqual(stderr.match(/^\w+(?= is not unref)/gm)?.sort(), [
    'ObjectRef',
    'SymbolRef',
    'UnknownRef',
  ])
})

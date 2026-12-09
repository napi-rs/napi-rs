import { Buffer } from 'node:buffer'

import test from 'ava'

import {
  acceptOptionalU8Slice,
  acceptSlice,
  acceptUint8ArraySlice,
  acceptUint8ClampedSlice,
  appendBuffer,
  getBuffer,
  u16ArrayToArray,
  validateBufferSlice,
} from '../index.cjs'

// emnapi reports the `byteOffset` of a view over the addon's own wasm memory
// as the view's data address, so a non-empty view that starts at byte 0 of
// that memory reaches Rust with a null data pointer. The converters below
// must reject it: building a slice from it aborts in a debug build and is
// undefined behavior in a release build (`Buffer` read from address 1).
//
// Only wasm32-wasip1-threads hands JS that memory: there a `Buffer` that the
// addon builds from a `Vec` is an external view over the shared memory. On
// the threadless flavor it is a JS-owned copy, and native has no wasm memory.
// `index.cjs` loads the threadless flavor only when NAPI_RS_WASI_FLAVOR names
// it, same as in values.spec.ts.
// wasm32-unknown-emscripten memory is not shared either.
const isWasiThreads =
  Boolean(process.env.WASI_TEST) &&
  process.env.NAPI_RS_WASI_FLAVOR !== 'wasm32-wasip1' &&
  !process.env.EMSCRIPTEN_TEST

function wasmMemory(): SharedArrayBuffer {
  const { buffer } = getBuffer()
  if (!(buffer instanceof SharedArrayBuffer)) {
    throw new TypeError('getBuffer() is not a view over the shared wasm memory')
  }
  return buffer
}

// A `memory.grow(0)` on another thread gives the shared memory a new `buffer`
// object. emnapi then takes a view over the old object for a JS buffer and
// passes a copy, which has a real address. Try again when that happened.
function errorFromViewAtZero(call: (memory: SharedArrayBuffer) => unknown) {
  for (let attempt = 0; attempt < 3; attempt += 1) {
    const memory = wasmMemory()
    try {
      call(memory)
    } catch (error) {
      return error as Error & { code?: string }
    }
    if (wasmMemory() === memory) {
      break
    }
  }
  return undefined
}

const cases: [string, string, (memory: SharedArrayBuffer) => unknown][] = [
  [
    '&[u8]',
    'Uint8Array',
    (memory) => acceptSlice(new Uint8Array(memory, 0, 4)),
  ],
  [
    '&[u16]',
    'Uint16Array',
    (memory) => u16ArrayToArray(new Uint16Array(memory, 0, 2)),
  ],
  [
    'Option<&[u8]>',
    'Uint8Array',
    (memory) => acceptOptionalU8Slice(new Uint8Array(memory, 0, 4)),
  ],
  [
    'Uint8ArraySlice',
    'Uint8Array',
    (memory) => acceptUint8ArraySlice(new Uint8Array(memory, 0, 4)),
  ],
  [
    'Uint8ClampedSlice',
    'Uint8ClampedArray',
    (memory) => acceptUint8ClampedSlice(new Uint8ClampedArray(memory, 0, 4)),
  ],
  ['Buffer', 'Buffer', (memory) => appendBuffer(Buffer.from(memory, 0, 4))],
  [
    'BufferSlice',
    'Buffer',
    (memory) => validateBufferSlice(Buffer.from(memory, 0, 4)),
  ],
]

for (const [argument, kind, call] of cases) {
  test.skipIf(!isWasiThreads)(
    `${argument} argument rejects a non-empty view at byte 0 of the wasm memory`,
    (t) => {
      const error = errorFromViewAtZero(call)
      t.truthy(error, 'the conversion did not fail')
      t.is(error?.code, 'InvalidArg')
      t.regex(
        error?.message ?? '',
        new RegExp(`^${kind} of length \\d+ has a null data pointer`),
      )
    },
  )
}

test.skipIf(!isWasiThreads)(
  'an empty view at byte 0 and views past byte 0 still convert',
  (t) => {
    const memory = wasmMemory()
    t.is(acceptSlice(new Uint8Array(memory, 0, 0)), 0n)
    t.is(acceptUint8ArraySlice(new Uint8Array(memory, 0, 0)), 0n)
    t.is(acceptUint8ClampedSlice(new Uint8ClampedArray(memory, 0, 0)), 0n)
    t.is(appendBuffer(Buffer.from(memory, 0, 0)).length, 1)
    t.is(validateBufferSlice(Buffer.from(memory, 0, 0)), 0)
    t.is(validateBufferSlice(Buffer.from(memory, 8, 4)), 4)

    t.is(acceptSlice(new Uint8Array(memory, 8, 4)), 4n)
    t.is(acceptOptionalU8Slice(new Uint8Array(memory, 8, 4)), 4)
    t.is(acceptUint8ArraySlice(new Uint8Array(memory, 8, 4)), 4n)
    t.is(acceptUint8ClampedSlice(new Uint8ClampedArray(memory, 8, 4)), 4n)
    t.deepEqual(
      u16ArrayToArray(new Uint16Array(memory, 8, 2)),
      Array.from(new Uint16Array(memory, 8, 2)),
    )
    t.deepEqual(Array.from(appendBuffer(Buffer.from(memory, 8, 4))), [
      ...new Uint8Array(memory, 8, 4),
      0x21,
    ])
  },
)

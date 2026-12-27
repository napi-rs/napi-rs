import test from 'ava'

import {
  appendBuffer,
  convertExternalTypedArray,
  convertOversizedExternalTypedArray,
  convertU32Array,
  eitherUint16OrFloat64Array,
  externalTypedArraysReleased,
  refuseBorrowedBytes,
  refuseOwnedBytes,
} from '../index.cjs'
import { getGc } from './gc-helpers.js'

// Pins that a typed array argument which fails conversion (wrong element
// type, or not a typed array at all) is not kept alive by the native side.
// `FromNapiValue` for `Uint32Array` and its siblings takes a strong reference
// before it checks the type, and the error paths used to return without
// deleting it, so the value was never collected (and on wasm emnapi's copy of
// its buffer was never freed). Through `Either<Uint16Array, Float64Array>`
// that happened on calls that succeed.

async function collect(gc: () => void, collected: Set<string>, count: number) {
  for (let i = 0; i < 50 && collected.size < count; i++) {
    gc()
    // FinalizationRegistry callbacks need a task turn.
    await new Promise((resolve) => setImmediate(resolve))
  }
}

test('a typed array argument that fails conversion can be collected', async (t) => {
  const gc = await getGc()
  if (!gc) {
    t.pass('gc not exposed; skipping')
    return
  }
  const collected = new Set<string>()
  const registry = new FinalizationRegistry<string>((name) => {
    collected.add(name)
  })
  const errors: string[] = []
  // Keep the inputs inside this function so nothing else holds them.
  ;(() => {
    const matching = new Uint32Array([1, 2])
    registry.register(matching, 'matching Uint32Array')
    t.deepEqual(convertU32Array(matching), [1, 2])
    const wrongType = new Float64Array(2)
    registry.register(wrongType, 'Float64Array')
    try {
      convertU32Array(wrongType as unknown as Uint32Array)
    } catch (e) {
      errors.push((e as Error).message)
    }
    const notTypedArray = [1, 2]
    registry.register(notTypedArray, 'plain Array')
    try {
      convertU32Array(notTypedArray as unknown as Uint32Array)
    } catch (e) {
      errors.push((e as Error).message)
    }
    const notBuffer = { length: 1 }
    registry.register(notBuffer, 'plain object')
    try {
      appendBuffer(notBuffer as unknown as Buffer)
    } catch (e) {
      errors.push((e as Error).message)
    }
  })()
  t.deepEqual(errors, [
    'Expected Uint32Array, got Float64Array',
    'Get TypedArray info failed',
    'Failed to get Buffer pointer and length',
  ])
  const expected = [
    'Float64Array',
    'matching Uint32Array',
    'plain Array',
    'plain object',
  ]
  await collect(gc, collected, expected.length)
  // 'matching Uint32Array' shows GC ran; the others leaked before the fix.
  t.deepEqual([...collected].sort(), expected)
})

test('a typed array argument that a failed Either variant saw can be collected', async (t) => {
  const gc = await getGc()
  if (!gc) {
    t.pass('gc not exposed; skipping')
    return
  }
  const collected = new Set<string>()
  const registry = new FinalizationRegistry<string>((name) => {
    collected.add(name)
  })
  ;(() => {
    const uint16 = new Uint16Array([1, 2])
    registry.register(uint16, 'Uint16Array')
    t.is(eitherUint16OrFloat64Array(uint16), 'Uint16Array [1, 2]')
    // `Uint16Array` is tried first and fails, then `Float64Array` succeeds.
    const float64 = new Float64Array([1.5, 2.5])
    registry.register(float64, 'Float64Array')
    t.is(eitherUint16OrFloat64Array(float64), 'Float64Array [1.5, 2.5]')
  })()
  const expected = ['Float64Array', 'Uint16Array']
  await collect(gc, collected, expected.length)
  // 'Uint16Array' shows GC ran; the Float64Array leaked before the fix.
  t.deepEqual([...collected].sort(), expected)
})

// The other direction: the data of a typed array converted to JS is released exactly once, after
// JS dropped the value, or at once when the conversion fails or there is no data to hand over.
for (const byMutRef of [false, true]) {
  const how = byMutRef ? 'through &mut' : 'by value'

  for (const length of [4, 0]) {
    test.serial(
      `${length} external bytes converted ${how} are released`,
      async (t) => {
        const gc = await getGc()
        if (!gc) {
          t.pass('gc not exposed; skipping')
          return
        }
        const before = externalTypedArraysReleased()
        ;(() => {
          t.deepEqual(
            convertExternalTypedArray(length, byMutRef, false),
            new Uint8Array(length).fill(7),
          )
          t.is(externalTypedArraysReleased(), length ? before : before + 1)
        })()
        for (let i = 0; i < 50; i++) {
          gc()
          await new Promise((resolve) => setImmediate(resolve))
        }
        t.is(externalTypedArraysReleased(), before + 1)
      },
    )
  }

  test.serial(
    `oversized external bytes converted ${how} are released once`,
    (t) => {
      const before = externalTypedArraysReleased()
      t.throws(() => convertOversizedExternalTypedArray(byMutRef))
      t.is(externalTypedArraysReleased(), before + 1)
    },
  )

  test.serial(
    `external bytes that fail to convert ${how} are released`,
    (t) => {
      const before = externalTypedArraysReleased()
      t.throws(() => convertExternalTypedArray(4, byMutRef, true), {
        message: 'already pending',
      })
      t.is(externalTypedArraysReleased(), before + 1)
    },
  )
}

for (const asArrayBuffer of [false, true]) {
  for (const oversized of [false, true]) {
    test.serial(
      `${oversized ? 'oversized ' : ''}external bytes refused for ${
        asArrayBuffer ? 'an ArrayBuffer' : 'a BufferSlice'
      } are released once`,
      (t) => {
        const before = externalTypedArraysReleased()
        t.throws(
          () => refuseBorrowedBytes(asArrayBuffer, oversized),
          oversized ? undefined : { message: 'already pending' },
        )
        t.is(externalTypedArraysReleased(), before + 1)
      },
    )
  }
}

// Nothing reports the release of a plain `Vec`, so this measures the process.
for (const asSlice of [false, true]) {
  test.serial(
    `a Vec that fails to convert to a ${asSlice ? 'BufferSlice' : 'Buffer'} is freed`,
    (t) => {
      const size = 8 * 1024 * 1024
      const before = process.memoryUsage().rss
      for (let i = 0; i < 64; i++) {
        t.throws(() => refuseOwnedBytes(size, asSlice), {
          message: 'already pending',
        })
      }
      // Far below the 512 MiB of a leak, above the 256 MiB that ASan keeps.
      t.true(process.memoryUsage().rss - before < 384 * 1024 * 1024)
    },
  )
}

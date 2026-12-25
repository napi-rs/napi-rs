import test from 'ava'

// @ts-expect-error
import bindings from '../index.node'

test('should get buffer length', (t) => {
  const fixture = Buffer.from('wow, hello')
  t.is(bindings.getBufferLength(fixture), fixture.length)
})

test('should stringify buffer', (t) => {
  const fixture = 'wow, hello'
  t.is(bindings.bufferToString(Buffer.from(fixture)), fixture)
})

test('should copy', (t) => {
  const fixture = Buffer.from('wow, hello')
  const copyBuffer = bindings.copyBuffer(fixture)
  t.deepEqual(copyBuffer, fixture)
  t.not(fixture, copyBuffer)
})

test('should create borrowed buffer with noop finalize', (t) => {
  t.deepEqual(
    bindings.createBorrowedBufferWithNoopFinalize(),
    Buffer.from([1, 2, 3]),
  )
})

test('should create borrowed buffer with finalize', (t) => {
  t.deepEqual(
    bindings.createBorrowedBufferWithFinalize(),
    Buffer.from([1, 2, 3]),
  )
})

test('should create empty borrowed buffer with finalize', (t) => {
  t.throws(() => bindings.createEmptyBorrowedBufferWithFinalize().toString(), {
    message: 'Borrowed data should not be null',
  })
  t.throws(() => bindings.createEmptyBorrowedBufferWithFinalize().toString(), {
    message: 'Borrowed data should not be null',
  })
})

test('should create empty buffer', (t) => {
  t.is(bindings.createEmptyBuffer().toString(), '')
  t.is(bindings.createEmptyBuffer().toString(), '')
})

test('should be able to mutate buffer', (t) => {
  const fixture = Buffer.from([0, 1])
  bindings.mutateBuffer(fixture)
  t.is(fixture[1], 42)
})

for (const asArrayBuffer of [false, true]) {
  const kind = asArrayBuffer ? 'ArrayBuffer' : 'Buffer'

  for (const oversized of [false, true]) {
    test.serial(
      `should release ${oversized ? 'oversized ' : ''}borrowed bytes once when no ${kind} can be created`,
      (t) => {
        const before = bindings.borrowedBytesReleased()
        t.throws(
          () => bindings.refuseBorrowedBytes(asArrayBuffer, oversized),
          oversized ? undefined : { message: 'already pending' },
        )
        t.is(bindings.borrowedBytesReleased(), before + 1)
      },
    )
  }

  // Electron, where the bytes are copied, does the same in `examples/napi/electron.cjs`.
  test(`should write to the bytes of a Vec converted to a ${kind}`, (t) => {
    const value = bindings.convertVec(asArrayBuffer, 3, false)
    t.deepEqual([...new Uint8Array(value)], [42, 7, 7])
    t.throws(() => bindings.convertVec(asArrayBuffer, 3, true), {
      message: 'already pending',
    })
  })

  test.serial(
    `should free the allocation of an empty Vec converted to a ${kind}`,
    (t) => {
      const before = process.memoryUsage().rss
      for (let i = 0; i < 64; i++) {
        const value = bindings.convertClearedVec(asArrayBuffer, 8 * 1024 * 1024)
        t.is(value.byteLength, 0)
      }
      // Far below the 512 MiB of a leak, above the 256 MiB that ASan keeps.
      t.true(process.memoryUsage().rss - before < 384 * 1024 * 1024)
    },
  )
}

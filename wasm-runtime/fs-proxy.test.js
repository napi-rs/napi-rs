import assert from 'node:assert'
import { test } from 'node:test'
import { Worker, isMainThread, parentPort } from 'node:worker_threads'
import { fileURLToPath } from 'node:url'

import * as memfs from 'memfs'

import { createFsProxy, createOnMessage } from './fs-proxy.js'

const __filename = fileURLToPath(import.meta.url)

// larger than the 10 KiB fast-path response buffer
const LARGE_FILE_CONTENT = 'x'.repeat(64 * 1024)
const LARGE_DIR_FILES = 200
const largeDirFiles = Object.fromEntries(
  Array.from({ length: LARGE_DIR_FILES }, (_, i) => [
    `/large-dir/file_with_a_fairly_long_name_${String(i).padStart(4, '0')}.txt`,
    '',
  ]),
)

await test(`fs-proxy between main and worker (${isMainThread ? 'main' : 'worker'})`, async () => {
  const fs = isMainThread
    ? memfs.createFsFromVolume(
        memfs.Volume.fromJSON({
          '/test.txt': 'test',
          '/test.json': JSON.stringify({ a: 'b' }),
          '/large.txt': LARGE_FILE_CONTENT,
          ...largeDirFiles,
        }),
      )
    : createFsProxy(memfs)

  if (isMainThread) {
    fs.__custom1__ = () => {
      throw null
    }
    fs.__customUnsupported__ = () => {
      throw function unsupported() {}
    }
    fs.__custom2__ = (x) => x
    fs.__bigError__ = () => 'y'.repeat(64 * 1024)
    fs.__bigThrow__ = () => {
      throw new Error('z'.repeat(64 * 1024))
    }

    const worker = new Worker(__filename)

    const onMessage = createOnMessage(fs)
    await new Promise((resolve, reject) => {
      worker.on('message', (data) => {
        if (data === 'pass') {
          resolve()
          return
        }
        onMessage({ data })
      })
      worker.on('error', (error) => {
        reject(error)
      })
      worker.on('exit', (code) => {
        reject(new Error(`worker exited with code ${code} before passing`))
      })
    })
  } else {
    Object.assign(globalThis, {
      postMessage: (data) => {
        parentPort.postMessage(data)
      },
    })
    const buffer = fs.readFileSync('/test.txt')
    assert.ok(Buffer.isBuffer(buffer))
    assert.ok(buffer.equals(Buffer.from('test')))
    assert.strictEqual(fs.readFileSync('/test.txt', 'utf8'), 'test')
    assert.strictEqual(fs.readFileSync('/test.json', 'utf8'), '{"a":"b"}')
    assert.throws(() => fs.readFileSync('/notexist', 'utf8'), /ENOENT/)
    assert.throws(
      () => fs.__custom1__(),
      (err) => {
        return err === null
      },
    )
    assert.throws(() => fs.__customUnsupported__(), /function unsupported/)
    assert.throws(() => fs.__notexist__(), TypeError)

    const primitives = [undefined, null, true, false, 1, 1.1, 'string']
    primitives.forEach((primitive) => {
      assert.strictEqual(fs.__custom2__(primitive), primitive)
    })

    const bigints = [1n, 2n ** 63n, -(2n ** 63n) - 1n, 2n ** 64n - 1n]
    bigints.forEach((value) => {
      assert.strictEqual(fs.__custom2__(value), value)
      assert.deepStrictEqual(fs.__custom2__({ value }), { value })
    })

    // responses larger than the initial shared buffer
    const largeBuffer = fs.readFileSync('/large.txt')
    assert.ok(Buffer.isBuffer(largeBuffer))
    assert.strictEqual(largeBuffer.length, LARGE_FILE_CONTENT.length)
    assert.strictEqual(
      fs.readFileSync('/large.txt', 'utf8'),
      LARGE_FILE_CONTENT,
    )
    const entries = fs.readdirSync('/large-dir', { withFileTypes: true })
    assert.strictEqual(entries.length, LARGE_DIR_FILES)
    assert.ok(entries.every((entry) => entry.isFile()))
    assert.strictEqual(fs.readdirSync('/large-dir').length, LARGE_DIR_FILES)
    // large error payloads
    const bigError = fs.__bigError__()
    assert.throws(
      () => fs.__bigThrow__(),
      (err) => err instanceof Error && err.message.length === 64 * 1024,
    )
    assert.strictEqual(bigError.length, 64 * 1024)
    // small calls still work after a large one
    assert.strictEqual(fs.readFileSync('/test.txt', 'utf8'), 'test')

    postMessage('pass')
  }
})

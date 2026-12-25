import fs from 'node:fs'
import path from 'node:path'
import { fileURLToPath } from 'node:url'

import test from 'ava'

// @ts-expect-error
import bindings from '../../index.node'

const __dirname = path.dirname(fileURLToPath(import.meta.url))

const filepath = path.resolve(__dirname, './example.txt')

test('should read a file and return its a buffer', async (t) => {
  await new Promise<void>((resolve, reject) => {
    bindings.testTokioReadfile(filepath, (err: Error | null, value: Buffer) => {
      try {
        t.is(err, null)
        t.is(Buffer.isBuffer(value), true)
        t.is(value.toString(), fs.readFileSync(filepath, 'utf8'))
        resolve()
      } catch (err) {
        reject(err)
      }
    })
  })
})

import { execFileSync } from 'node:child_process'
import { join, dirname } from 'node:path'
import { fileURLToPath } from 'node:url'

import test from 'ava'

// @ts-expect-error
import bindings from '../../index.node'

const __dirname = dirname(fileURLToPath(import.meta.url))

test('should get js function called from a thread', async (t) => {
  let called = 0

  await new Promise<void>((resolve, reject) => {
    bindings.testThreadsafeFunction((...args: any[]) => {
      called += 1
      try {
        if (args[1][0] === 0) {
          t.deepEqual(args, [null, [0, 1, 2, 3]])
        } else {
          t.deepEqual(args, [null, [3, 2, 1, 0]])
        }
      } catch (err) {
        reject(err)
      }

      if (called === 2) {
        resolve()
      }
    })
  })
})

test('should be able to throw error in tsfn', (t) => {
  t.throws(() => {
    execFileSync(process.execPath, [
      '--import',
      '@oxc-node/core/register',
      join(__dirname, 'tsfn-throw.js'),
    ])
  })
})

test('tsfn dua instance', (t) => {
  t.notThrows(() => {
    execFileSync(process.execPath, [
      '--import',
      '@oxc-node/core/register',
      join(__dirname, 'tsfn-dua-instance.js'),
    ])
  })
})

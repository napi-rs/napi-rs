import { execFileSync } from 'node:child_process'
import { join, dirname } from 'node:path'
import { fileURLToPath } from 'node:url'

import test from 'ava'

// @ts-expect-error
import bindings from '../../index.node'

const __dirname = dirname(fileURLToPath(import.meta.url))

test('should be able to add async cleanup hook', (t) => {
  const output = execFileSync(process.execPath, [
    '--import',
    '@oxc-node/core/register',
    join(__dirname, 'sub-process.js'),
  ]).toString()
  t.is(output.trim(), 'Exit from sub process')
})

test('should be able to add removable async cleanup hook', (t) => {
  const output = execFileSync(process.execPath, [
    '--import',
    '@oxc-node/core/register',
    join(__dirname, 'sub-process-removable.js'),
  ]).toString()
  t.is(output.trim(), 'Exit from sub process')
})

test('should be able to remove cleanup hook after added', (t) => {
  t.notThrows(() => bindings.testRemoveAsyncCleanupHook())
})

import { spawnSync } from 'node:child_process'
import { dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'

import test, { type ExecutionContext } from 'ava'

import '../index.cjs'

import { loadedAddon } from './multi-env-helpers.js'

const __dirname = dirname(fileURLToPath(import.meta.url))

// The failure is a crash of the whole process, so each case runs in a child process. The WASI lanes
// have no native teardown.
function run(t: ExecutionContext, name: string, notified = 0) {
  const result = spawnSync(
    process.execPath,
    [join(__dirname, 'lent-memory.js'), loadedAddon(), name],
    { encoding: 'utf8', env: process.env, timeout: 120_000 },
  )
  const output = `${result.stdout}\n${result.stderr}`
  t.is(result.error, undefined, result.error?.stack)
  t.is(result.signal, null, output)
  t.is(result.status, 0, output)
  const line = result.stdout.match(/^lent-memory (.*)$/m)
  t.truthy(line, output)
  t.deepEqual(JSON.parse(line![1]), { read: 1, intact: 1, notified })
}

for (const name of [
  'Buffer',
  'a part of a Buffer',
  'BufferSlice',
  'ArrayBuffer',
  'Uint8Array',
  'Uint8Array from_string',
  'Uint8Array with_external_data',
  'Uint8ClampedSlice',
  'Uint32Array',
  'Uint32ArraySlice',
  'Buffer on a native thread',
  'Buffer in an async fn',
  '&[u8] in an async fn',
]) {
  test.skipIf(Boolean(process.env.WASI_TEST))(
    `lent memory outlives the env of a worker while Rust views it: ${name}`,
    run,
    name,
    name === 'Uint8Array with_external_data' ? 1 : 0,
  )
}

// Node.js 20 has no `ArrayBuffer.prototype.transfer`.
test.skipIf(
  Boolean(process.env.WASI_TEST) || !('transfer' in ArrayBuffer.prototype),
)(
  'lent memory outlives the ArrayBuffer it was transferred to while Rust views it',
  run,
  'transfer',
)

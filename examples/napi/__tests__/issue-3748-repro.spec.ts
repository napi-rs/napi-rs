import { spawnSync } from 'node:child_process'
import { dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'

import test from 'ava'

// Imported for its side effect: it loads the addon that `loadedAddon` finds.
import '../index.cjs'
import { loadedAddon } from './multi-env-helpers.js'

const __dirname = dirname(fileURLToPath(import.meta.url))

// napi-rs#3748: terminating a worker must not free a class instance that a pending
// `#[napi] async fn` still borrows (`&self`, `&mut self`, a `&T` argument). The instance is
// kept (leaked, its env is gone) until the future ends, and its borrow is released then.
// Runs in a child process: before the fix the futures resumed on freed memory.
const N = 50

test.skipIf(Boolean(process.env.WASI_TEST))(
  'worker teardown keeps class instances borrowed by pending async fns',
  (t) => {
    const result = spawnSync(
      process.execPath,
      [
        join(__dirname, 'issue-3748-worker-teardown.js'),
        loadedAddon(),
        String(N),
      ],
      { encoding: 'utf8', env: process.env, timeout: 60_000 },
    )
    const output = `${result.stdout}\n${result.stderr}`
    t.is(result.error, undefined, result.error?.stack)
    t.is(result.signal, null, output)
    t.is(result.status, 0, output)
    const line = result.stdout
      .split('\n')
      .find((text) => text.startsWith('issue-3748 '))
    t.truthy(line, output)
    const report = JSON.parse(line!.slice('issue-3748 '.length))
    t.deepEqual(
      report,
      {
        started: true,
        resumed: true,
        resumedAfterDrop: 0,
        resumedAlive: 3 * N,
        tagMismatch: 0,
        droppedAtTerminate: 0,
        bumpFailures: 0,
      },
      output,
    )
  },
)

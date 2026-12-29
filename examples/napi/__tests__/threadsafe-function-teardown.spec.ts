import { spawnSync } from 'node:child_process'
import { dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'

import test from 'ava'

import '../index.cjs'

import { loadedAddon } from './multi-env-helpers.js'

const __dirname = dirname(fileURLToPath(import.meta.url))

const WORKERS = 8
const THREADSAFE_FUNCTIONS = 2000

// The failure is a crash of the whole process, so it runs in a child process. The WASI lanes have
// no native teardown.
test.skipIf(Boolean(process.env.WASI_TEST))(
  'dropping the last handle of a ThreadsafeFunction while its worker exits does not crash',
  (t) => {
    const result = spawnSync(
      process.execPath,
      [
        join(__dirname, 'threadsafe-function-teardown.js'),
        loadedAddon(),
        String(WORKERS),
        String(THREADSAFE_FUNCTIONS),
      ],
      { encoding: 'utf8', env: process.env, timeout: 120_000 },
    )
    const output = `${result.stdout}\n${result.stderr}`
    t.is(result.error, undefined, result.error?.stack)
    t.is(result.signal, null, output)
    t.is(result.status, 0, output)
    const line = result.stdout.match(/^threadsafe-function-teardown (.*)$/m)
    t.truthy(line, output)
    t.deepEqual(JSON.parse(line![1]), {
      workers: WORKERS,
      dropped: WORKERS * THREADSAFE_FUNCTIONS,
      finalized: WORKERS * THREADSAFE_FUNCTIONS,
    })
  },
)

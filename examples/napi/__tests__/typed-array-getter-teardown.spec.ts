import { spawnSync } from 'node:child_process'
import { dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'

import test from 'ava'

import '../index.cjs'

import { loadedAddon } from './multi-env-helpers.js'

const __dirname = dirname(fileURLToPath(import.meta.url))

// The failure is a crash of the whole process, so this runs in a child process. The WASI lanes have
// no native teardown.
test.skipIf(Boolean(process.env.WASI_TEST))(
  'a typed array field is freed once when a worker is terminated while it reads the field',
  (t) => {
    const result = spawnSync(
      process.execPath,
      [join(__dirname, 'typed-array-getter-teardown.js'), loadedAddon()],
      { encoding: 'utf8', env: process.env, timeout: 120_000 },
    )
    const output = `${result.stdout}\n${result.stderr}`
    t.is(result.error, undefined, result.error?.stack)
    t.is(result.signal, null, output)
    t.is(result.status, 0, output)
    t.regex(result.stdout, /^typed-array-getter-teardown 32$/m, output)
  },
)

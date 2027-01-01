import { spawnSync } from 'node:child_process'
import { dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'

import test from 'ava'

// Imported for its side effect: it loads the addon that `loadedAddon` finds.
import '../index.cjs'
import { loadedAddon } from './multi-env-helpers.js'

const __dirname = dirname(fileURLToPath(import.meta.url))

const N = 200

// `ObjectRef`, `UnknownRef` and `SymbolRef` must release their value however Rust lets go of
// them. Each case runs in a child process, so nothing else holds a value.
for (const [kase, expected] of Object.entries({
  // A later argument fails to convert, and the generated code drops the earlier ones.
  argument: { errors: N, total: 3 * N },
  'argument-unchecked': { errors: N, total: 3 * N },
  nested: { errors: N, total: 3 * N },
  field: { errors: N, total: 2 * N },
  // The function drops them itself, on the JavaScript thread or on another one.
  dropped: { errors: 0, total: 3 * N },
  thread: { errors: 0, total: 2 * N },
  // Ways that released the reference before: they must not do it twice.
  returned: { errors: 0, total: 2 * N },
  unref: { errors: 0, total: N },
})) {
  test.skipIf(Boolean(process.env.WASI_TEST))(
    `a value reference releases its value (${kase})`,
    (t) => {
      const result = spawnSync(
        process.execPath,
        [
          '--expose-gc',
          join(__dirname, 'value-ref-release.js'),
          loadedAddon(),
          kase,
        ],
        { encoding: 'utf8', env: process.env, timeout: 60_000 },
      )
      const output = `${result.stdout}\n${result.stderr}`
      t.is(result.status, 0, output)
      const line = result.stdout
        .split('\n')
        .find((text) => text.startsWith('value-ref-release '))
      t.truthy(line, output)
      const report = JSON.parse(line!.slice('value-ref-release '.length))
      t.is(report.calls, N)
      t.is(report.errors, expected.errors)
      t.is(report.total, expected.total)
      t.true(report.alive <= 1, output)
      t.notRegex(result.stderr, /memory leak/)
    },
  )
}

import { spawnSync } from 'node:child_process'
import { dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'

import test from 'ava'

// Imported for its side effect: it loads the addon that `loadedAddon` finds.
import '../index.cjs'
import { loadedAddon } from './multi-env-helpers.js'

const __dirname = dirname(fileURLToPath(import.meta.url))

// A `#[napi(disposable, custom_finalize)]` instance that is still held when it is disposed is
// finalized once it is released. An env teardown (a terminated worker) releases it inside an env
// cleanup hook, where Node has no handle scope open: the finalize needs one, for the handles it
// makes and for the error it returns, or Node aborts the process. Hence a child process per case.
function run(holder: string, finalize: string) {
  const result = spawnSync(
    process.execPath,
    [
      join(__dirname, 'dispose-at-teardown.js'),
      loadedAddon(),
      holder,
      finalize,
    ],
    { encoding: 'utf8', env: process.env, timeout: 60_000 },
  )
  const line = result.stdout
    .split('\n')
    .find((text) => text.startsWith('dispose-at-teardown '))
  return {
    result,
    output: `${result.stdout}\n${result.stderr}`,
    report: line
      ? JSON.parse(line.slice('dispose-at-teardown '.length))
      : undefined,
  }
}

// Only the `Reference` route throws the error that a finalize returns: the other two finalize from
// the env's own teardown, which drops it.
for (const [holder, finalize] of [
  ['async-block', 'handle'],
  ['async-fn', 'handle'],
  ['async-fn-output', 'handle'],
  ['reference', 'handle'],
  ['reference', 'err'],
]) {
  // The wasm build has no addon file that a worker could load.
  test.skipIf(Boolean(process.env.WASI_TEST))(
    `an env teardown finalizes a disposed instance it releases: ${holder}, ${finalize}`,
    (t) => {
      const { result, output, report } = run(holder, finalize)
      t.is(result.error, undefined, result.error?.stack)
      t.is(result.signal, null, output)
      t.is(result.status, 0, output)
      t.is(report.finalizedBefore, 0, output)
      if (holder === 'async-fn') {
        // On a loaded machine a runtime thread can let go of its instance only after the env is
        // gone: that instance is leaked, not finalized.
        t.true(report.finalized <= report.instances, output)
      } else {
        t.is(report.finalized, report.instances, output)
      }
      t.is(
        report.handlesMade,
        finalize === 'handle' ? report.finalized : 0,
        output,
      )
      // The output of a call may borrow the instance: it goes first.
      t.is(
        report.outputsDroppedOnJsThread,
        holder === 'async-fn-output' ? report.instances : 0,
        output,
      )
      t.is(report.outputsDroppedAfterInstance, 0, output)
    },
  )
}

import test from 'ava'

import { assertExit, runChild } from './child-process-helpers.js'

// A thread inside `block_on` holds the Tokio runtime lock until its future is
// done. Module registration in a new `worker_threads` env must not wait for that
// lock when the runtime already exists. Before the fix, the reproducer never
// returned, so it runs in a child process with a timeout. On WASI, each load is a
// new wasm instance with its own runtime, so the two envs never share the lock.
test.skipIf(Boolean(process.env.WASI_TEST))(
  'a worker can load the addon while another thread is in block_on',
  (t) => {
    const { result, output } = runChild('block-on-worker-register.js', [], {
      timeout: 60_000,
    })
    assertExit(t, { result, output })
    t.regex(
      result.stdout,
      /worker loaded the addon during block_on \(exit \d+\), asyncMultiTwo = 42/,
      output,
    )
  },
)

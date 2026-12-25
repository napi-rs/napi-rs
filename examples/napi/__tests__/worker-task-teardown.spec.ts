import test from 'ava'

import { assertExit, runChild } from './child-process-helpers.js'

// A teardown abort is fatal to the whole process, so the reproducer is spawned
// instead of run in-process: pre-fix it dies on a signal (134/SIGABRT) in debug
// builds; post-fix every worker exits cleanly. WASI lanes settle deferreds
// through the emnapi loader instead, so the native teardown path does not apply.
test.skipIf(Boolean(process.env.WASI_TEST))(
  'terminating a Worker with a pending AsyncTask does not abort the process',
  (t) => {
    const { result, output } = runChild('worker-task-teardown.js', [], {
      timeout: 120_000,
    })
    assertExit(t, { result, output })
    t.regex(
      result.stdout,
      /survived AsyncTask settlement during worker teardown/,
    )
  },
)

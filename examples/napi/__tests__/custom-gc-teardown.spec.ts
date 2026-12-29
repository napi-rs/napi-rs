import test from 'ava'

import { assertExit, runChild } from './child-process-helpers.js'

// The failure this guards against aborts the whole process, so the reproducer
// runs in a child process (as in worker-task-teardown.spec.ts), which loads
// the native addon; WASI lanes do not run it.
test.skipIf(Boolean(process.env.WASI_TEST))(
  'FunctionRefs dropped off-thread during worker teardown do not abort the process',
  (t) => {
    const { result, output } = runChild('custom-gc-teardown.js', [], {
      timeout: 120_000,
    })
    assertExit(t, { result, output })
    t.notRegex(result.stderr, /Call custom GC/, output)
    // 3 workers x 3 references: every drop ran, after the threadsafe function
    // was closed.
    t.regex(
      result.stdout,
      /dropped 9 function references during worker teardown/,
      output,
    )
  },
)

import test from 'ava'

import { assertExit, runChild } from './child-process-helpers.js'

const isThreadlessWasiBufferTest = Boolean(
  process.env.NAPI_RS_TEST_THREADLESS_WASI_BUFFER,
)

test.skipIf(!isThreadlessWasiBufferTest)(
  'deferred WASI preserves explicit instances and replaces the singleton when work resumes',
  (t) => {
    const { result, output } = runChild('wasi-deferred-before-exit.js', [], {
      timeout: 30_000,
    })
    assertExit(t, { result, output })
    t.regex(result.stdout, /deferred beforeExit lifecycle passed/)
  },
)

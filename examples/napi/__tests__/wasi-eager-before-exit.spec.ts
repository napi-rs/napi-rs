import test from 'ava'

import { assertExit, runChild } from './child-process-helpers.js'

const isWasi = Boolean(process.env.WASI_TEST)
const wasiLoaderSuffix =
  process.env.WASI_FLAVOR === 'wasm32-wasip1' ? 'wasip1' : 'wasi'

test.skipIf(!isWasi)(
  'eager WASI binding remains usable when beforeExit resumes work',
  (t) => {
    const { result, output } = runChild(
      'wasi-eager-before-exit.js',
      [wasiLoaderSuffix],
      { timeout: 30_000 },
    )
    assertExit(t, { result, output })
    t.regex(result.stdout, /eager beforeExit lifecycle passed/)
  },
)

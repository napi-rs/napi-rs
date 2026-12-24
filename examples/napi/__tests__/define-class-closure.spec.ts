import test from 'ava'

import { assertExit, runChild } from './child-process-helpers.js'

// A double drop or a use-after-free can crash the process, so each scenario of
// define-class-closure.js runs in a child process.
function run(scenario: string, execArgv?: string[]) {
  const child = runChild('define-class-closure.js', [scenario], {
    execArgv,
    timeout: 120_000,
  })
  return { ...child, drops: /drops (\d+)/.exec(child.result.stdout)?.[1] }
}

// The worker scenarios count drops at worker teardown. On WASI the closures
// are never dropped, because emnapi runs env cleanup hooks while JavaScript
// can still call the accessors.
test.skipIf(Boolean(process.env.WASI_TEST))(
  'closure accessors passed to Env::define_class are dropped at env teardown',
  (t) => {
    const { result, output, drops } = run('class')
    assertExit(t, { result, output })
    t.is(drops, '20', output)
  },
)

test.skipIf(Boolean(process.env.WASI_TEST))(
  'a reused property slice drops each closure once',
  (t) => {
    for (const scenario of ['class-twice', 'object-twice']) {
      const { result, output, drops } = run(scenario)
      assertExit(t, { result, output: `${scenario}: ${output}` })
      t.is(drops, '2', `${scenario}: ${output}`)
    }
  },
)

test('define_class accessors keep their closures after the constructor is collected', (t) => {
  const { result, output, drops } = run('gc', ['--expose-gc'])
  assertExit(t, { result, output })
  t.regex(result.stdout, /kept 1500\/1500/, output)
  t.is(drops, '0', output)
})

test('define_class accessors still work after env cleanup', (t) => {
  for (const scenario of ['exit', 'dispose']) {
    const { result, output, drops } = run(scenario)
    assertExit(t, { result, output: `${scenario}: ${output}` })
    t.regex(result.stdout, /get 42 42\b/, `${scenario}: ${output}`)
    t.is(drops, '0', `${scenario}: ${output}`)
  }
})

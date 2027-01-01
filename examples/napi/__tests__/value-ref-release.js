// Calls that drop an `ObjectRef`, `UnknownRef` or `SymbolRef` without `unref`. Before the fix each
// such drop kept its JavaScript value alive until the env was torn down, and printed a warning.
// Usage: node --expose-gc <this file> <addon> <case>
// Prints `value-ref-release <json>` with how many of the `total` values are still alive.
import { writeSync } from 'node:fs'

const N = 200
const [addon, kase] = process.argv.slice(2)
const module = { exports: {} }
process.dlopen(module, addon)
const native = module.exports

const turn = () => new Promise((resolve) => setImmediate(resolve))
const alive = (refs) => refs.filter((ref) => ref.deref() !== undefined).length

const refs = []
const track = (value) => {
  refs.push(new WeakRef(value))
  return value
}
let calls = 0
let errors = 0
const attempt = (call) => {
  calls += 1
  try {
    call()
  } catch {
    errors += 1
  }
}

const cases = {
  argument: () =>
    native.valueRefArgs(track({}), track({}), track(Symbol('s')), 'bad'),
  'argument-unchecked': () =>
    native.valueRefArgsUnchecked(
      track({}),
      track({}),
      track(Symbol('s')),
      'bad',
    ),
  nested: () =>
    native.valueRefNestedArgs(track({}), [track({}), track({})], 'bad'),
  field: () =>
    native.valueRefFields({ first: track({}), second: track({}), last: 'bad' }),
  dropped: () =>
    native.valueRefArgs(track({}), track({}), track(Symbol('s')), 1),
  returned: () => {
    const value = track({})
    const symbol = track(Symbol('s'))
    if (
      native.valueRefReturnUnknown(value) !== value ||
      native.valueRefReturnObject(value) !== value ||
      native.valueRefReturnSymbol(symbol) !== symbol
    ) {
      process.exit(3)
    }
  },
  unref: () => native.valueRefUnref(track({})),
  thread: () => native.dropValueRefsOffThread([track({}), track({})]),
}

// A function of its own, so no value stays on this frame.
function run() {
  for (let i = 0; i < N; i++) attempt(cases[kase])
}

run()
if (kase === 'thread') {
  const deadline = Date.now() + 10_000
  while (native.valueRefsDroppedOffThread() < refs.length) {
    if (Date.now() > deadline) process.exit(4)
    await turn()
  }
}
// `deref` keeps a live value alive until its job ends, so each round starts with a new turn.
// The last value can stay in a register or a stack slot, so one may survive.
for (let i = 0; i < 20 && alive(refs) > 1; i++) {
  await turn()
  globalThis.gc()
  await turn()
}
writeSync(
  1,
  `value-ref-release ${JSON.stringify({ calls, errors, total: refs.length, alive: alive(refs) })}\n`,
)

import { setFlagsFromString } from 'node:v8'
import { runInNewContext } from 'node:vm'

import test from 'ava'

// @ts-expect-error
import bindings from '../index.node'

setFlagsFromString('--expose-gc')
const gc = runInNewContext('gc') as () => void

const turn = () => new Promise((resolve) => setImmediate(resolve))

async function alive(use: (value: object) => void) {
  const refs: WeakRef<object>[] = []
  const call = () => {
    const value = {}
    refs.push(new WeakRef(value))
    use(value)
  }
  for (let i = 0; i < 100; i++) {
    call()
  }
  // `new WeakRef` keeps its value alive until the job ends.
  await turn()
  gc()
  return refs.filter((ref) => ref.deref() !== undefined).length
}

test('a dropped Ref releases its value', async (t) => {
  // The last value can stay in a register or a stack slot.
  t.true((await alive((value) => bindings.dropValueRef(value))) <= 1)
})

test('a Ref can not be used after unref', async (t) => {
  t.true(bindings.valueRefFailsAfterUnref({}))
  t.true((await alive((value) => bindings.valueRefFailsAfterUnref(value))) <= 1)
})

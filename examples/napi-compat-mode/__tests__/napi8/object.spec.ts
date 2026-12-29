import test from 'ava'

// @ts-expect-error
import bindings from '../../index.node'

test('should be able to freeze object', (t) => {
  const obj: any = {}
  bindings.testFreezeObject(obj)
  t.true(Object.isFrozen(obj))
  t.throws(() => {
    obj.a = 1
  })
})

test('should be able to seal object', (t) => {
  const obj: any = {}
  bindings.testSealObject(obj)
  t.true(Object.isSealed(obj))
  t.throws(() => {
    obj.a = 1
  })
})

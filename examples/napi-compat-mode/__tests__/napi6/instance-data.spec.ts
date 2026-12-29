import test from 'ava'

// @ts-expect-error
import bindings from '../../index.node'

test('should set and get instance data', (t) => {
  t.is(bindings.getInstanceData(), undefined)
  bindings.setInstanceData()
  t.is(bindings.getInstanceData(), 1024)
})

test('should throw if get instance data type mismatched', (t) => {
  t.throws(bindings.getWrongTypeInstanceData)
})

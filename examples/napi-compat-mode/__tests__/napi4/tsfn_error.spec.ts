import test from 'ava'

// @ts-expect-error
import bindings from '../../index.node'

test('should call callback with the first arguments as an Error', async (t) => {
  await new Promise<void>((resolve, reject) => {
    bindings.testTsfnError((err: Error) => {
      try {
        t.is(err instanceof Error, true)
        t.is(err.message, 'invalid')
        resolve()
      } catch (err) {
        reject(err)
      }
    })
  })
})

import test from 'ava'

import {
  inheritance,
  InheritanceBase,
  InheritanceChild,
  InheritanceCopyBase,
  InheritanceCopyChild,
  InheritanceGrandchild,
  InheritanceOverride,
  InheritanceReadonlyBase,
  InheritanceReadonlyChild,
  InheritanceSibling,
  inheritanceCopyChildSum,
  inheritanceDropCounts,
  inheritanceExactArgument,
} from '../index.cjs'
import { LOAD_IN_WORKER, runInWorker } from './multi-env-helpers.js'

// `#[napi(extends = Parent)]` v1: instance prototype chains and inherited
// borrowed (`&self` / `&mut self`) members. Constructors and statics are not
// inherited, and ownership-sensitive paths (a `Reference` to the class itself, `&Parent`
// arguments) keep exact-class checks.

test('instance prototype chains are wired parent-first', (t) => {
  const child = InheritanceChild.create(3, 7)
  const grandchild = InheritanceGrandchild.create(1, 2, 9)
  t.is(
    Object.getPrototypeOf(InheritanceChild.prototype),
    InheritanceBase.prototype,
  )
  t.is(
    Object.getPrototypeOf(InheritanceGrandchild.prototype),
    InheritanceChild.prototype,
  )
  t.true(child instanceof InheritanceChild)
  t.true(child instanceof InheritanceBase)
  t.true(grandchild instanceof InheritanceChild)
  t.true(grandchild instanceof InheritanceBase)
  t.false(InheritanceSibling.create(1) instanceof InheritanceChild)
})

test('inherited field accessors and getters/setters read the embedded parent', (t) => {
  const child = InheritanceChild.create(3, 7)
  t.is(child.value, 3)
  t.is(child.amount, 3)
  child.amount = 10
  t.is(child.value, 10)
  child.value = 11
  t.is(child.amount, 11)
  t.is(child.extra, 7)
  // The embedded parent field is never exposed as an accessor.
  t.false('parent' in child)
})

test('inherited methods work across a multilevel chain', (t) => {
  const child = InheritanceChild.create(3, 7)
  t.is(child.doubled(), 6)
  child.increment()
  t.is(child.value, 4)
  t.is(+child, 4)
  t.is(child.ownValue(), 7)
  // `Omit` turns the declared `this` into `InheritanceBase`.
  t.is<unknown, unknown>(child.sameObject(), child)

  const grandchild = InheritanceGrandchild.create(1, 2, 9)
  t.is(grandchild.doubled(), 2)
  t.is(grandchild.ownValue(), 2)
  t.is(grandchild.leaf, 9)
  t.is(grandchild.extra, 2)
  t.is(grandchild.value, 1)
})

test('a child overrides members of its parent and grandparent', (t) => {
  const child = InheritanceOverride.create(3, 7, 'a')
  t.is(child.value, 'a')
  t.is(child.doubled('-'), 'a-a')
  t.is(child.ownValue(), 'a')
  // Members that are not overridden still use the embedded parents.
  t.is(child.amount, 3)
  t.is(child.extra, 7)
  // The overridden ones stay reachable through the parents' prototypes.
  t.is(InheritanceBase.prototype.doubled.call(child as any), 6)
  t.is(InheritanceChild.prototype.ownValue.call(child as any), 7)
})

test('exact-only members reject descendants', (t) => {
  const child = InheritanceChild.create(3, 7)
  const base = new InheritanceBase(4)
  // Methods taking a `Reference` to their own class stay bound to it.
  t.is(base.exactValue(), 4)
  // Native: V8's method signature (`Illegal invocation`). wasm: the exact
  // class-identity check in the callback.
  t.throws(() => (child as any).exactValue())
  // A typed `This<&Parent>` argument converts with the exact check too.
  t.is(base.thisValue(), 8)
  t.throws(() => (child as any).thisValue())
  // `&Parent` arguments are not receivers and keep the exact check.
  t.is(inheritanceExactArgument(base), 4)
  t.throws(() => inheritanceExactArgument(child as any), {
    message: /not an instance of class `InheritanceRoot`/,
  })
})

test('a method taking a `Reference` to another class is inherited', (t) => {
  const other = new InheritanceCopyBase(10)
  t.is(new InheritanceBase(4).addOther(other), 14)
  t.is(InheritanceChild.create(3, 7).addOther(other), 13)
  t.is(InheritanceGrandchild.create(1, 2, 9).addOther(other), 11)
  // The argument itself still has to be the class it names.
  t.throws(
    () => new InheritanceBase(4).addOther(new InheritanceBase(1) as any),
    { message: /not an instance of class `.*InheritanceCopyBase`/ },
  )
})

test('a `Reference` argument cannot be its own receiver', (t) => {
  const child = InheritanceChild.create(3, 7)
  t.is(new InheritanceBase(1).absorb(child), 8)
  t.is(child.absorb(InheritanceChild.create(0, 5)), 8)
  t.throws(() => child.absorb(child), {
    message: /cannot be the receiver/,
  })
  t.is(child.value, 8)
  // A wrong class is reported as such, not as an alias of the receiver.
  const base = new InheritanceBase(1)
  t.throws(() => base.absorb(base as any), {
    message: /not an instance of class `.*InheritanceChild`/,
  })
  // A shared receiver is rejected too: `Reference` hands out `&mut T`.
  t.throws(() => child.peek(child), { message: /cannot be the receiver/ })
  t.is(child.peek(InheritanceChild.create(0, 1)), 9)
  // The accessor path is guarded the same way.
  t.throws(
    () => {
      child.absorbed = child
    },
    { message: /cannot be the receiver/ },
  )
  t.is(child.value, 8)
  child.absorbed = InheritanceChild.create(0, 2)
  t.is(child.value, 10)
})

test('an exact-only setter leaves the inherited getter readable', (t) => {
  const base = new InheritanceReadonlyBase(1)
  base.amount = 2
  t.is(base.amount, 2)

  const child = InheritanceReadonlyChild.create(3)
  t.is(child.amount, 3)
  t.throws(
    () => {
      ;(child as any).amount = 4
    },
    { message: /not an instance of class `InheritanceReadonlyBase`/ },
  )
  t.is(child.amount, 3)
})

test('receivers outside the hierarchy are rejected', (t) => {
  const base = new InheritanceBase(4)
  const sibling = InheritanceSibling.create(5)
  t.is(sibling.doubled(), 10)
  t.throws(() => InheritanceChild.prototype.ownValue.call(sibling), {
    message: /not an instance of class `InheritanceChild`/,
  })
  t.throws(() => InheritanceChild.prototype.ownValue.call(base), {
    message: /not an instance of class `InheritanceChild`/,
  })
  t.throws(() => InheritanceBase.prototype.doubled.call({}), {
    message: /InheritanceRoot/,
  })
  const amount = Object.getOwnPropertyDescriptor(
    InheritanceBase.prototype,
    'amount',
  )!
  t.throws(() => amount.get!.call({}), { message: /InheritanceRoot/ })
})

test('inherited methods keep their names', (t) => {
  if (process.env.WASI_TEST) {
    // emnapi's napi_define_class leaves every class method unnamed.
    t.pass()
    return
  }
  t.is(InheritanceBase.prototype.doubled.name, 'doubled')
  t.is(InheritanceChild.prototype.ownValue.name, 'ownValue')
})

test('statics and constructors are not inherited', (t) => {
  t.is(typeof InheritanceBase.fromValue, 'function')
  t.is(
    (InheritanceChild as unknown as Record<string, unknown>).fromValue,
    undefined,
  )
  t.not(Object.getPrototypeOf(InheritanceChild), InheritanceBase)
  t.throws(() => new (InheritanceChild as any)(1))
})

test('inherited receivers keep the native borrow guard', (t) => {
  const child = InheritanceChild.create(3, 7)
  t.throws(() => child.reenter(() => child.increment()), {
    message: /cannot be borrowed mutably while another borrow is active/,
  })
  t.is(child.value, 3)
})

test('a parent borrow conflicts with the child’s own members', (t) => {
  const child = InheritanceChild.create(3, 7)
  // `reenter` borrows the embedded parent mutably. The child starts at the same
  // address, so even a shared borrow of the whole child is refused.
  const conflict = {
    message: /cannot be borrowed mutably while another borrow is active/,
  }
  t.throws(() => child.reenter(() => void child.ownValue()), conflict)
  t.throws(() => child.reenter(() => void child.extra), conflict)
  t.is(child.ownValue(), 7)
  t.is(child.extra, 7)
})

test('inherited async methods hold the borrow until they settle', async (t) => {
  const child = InheritanceChild.create(3, 7)
  const doubled = child.doubledLater()
  t.throws(() => child.increment(), {
    message: /cannot be borrowed mutably while another borrow is active/,
  })
  t.is(await doubled, 6)
  child.increment()
  t.is(child.value, 4)
})

test('a namespaced child inherits from a parent outside its namespace', (t) => {
  const child = inheritance.nested.InheritanceNamespaced.create(5)
  t.true(child instanceof InheritanceBase)
  t.is(child.doubled(), 10)
})

test('copy classes keep by-value conversion exact', (t) => {
  const child = InheritanceCopyChild.create(1, 2)
  const base = new InheritanceCopyBase(10)
  // The child is copied as a child, and its `&mut self` receiver is inherited.
  t.is(inheritanceCopyChildSum(child), 3)
  child.addAssign(base)
  t.is(child.x, 11)
  t.is(inheritanceCopyChildSum(child), 13)
  // A by-value parent argument is not a receiver, so a child is not sliced.
  t.throws(() => base.addAssign(child), {
    message: /InheritanceCopyBase/,
  })
  t.is(base.x, 10)
})

test('prototype chains are wired in every environment', async (t) => {
  if (process.env.WASI_TEST) {
    t.pass()
    return
  }
  const result = await runInWorker(`
    ${LOAD_IN_WORKER}
    const first = load()
    const second = load()
    parentPort.postMessage([first, second].map((m) => {
      const child = m.InheritanceChild.create(2, 3)
      return [
        Object.getPrototypeOf(m.InheritanceChild.prototype) === m.InheritanceBase.prototype,
        child instanceof m.InheritanceBase,
        child.doubled(),
      ]
    }))
  `)
  t.deepEqual(result, [
    [true, true, 4],
    [true, true, 4],
  ])
})

/** Returns V8's `gc`, without needing `--expose-gc` on the command line. */
async function exposeGc(): Promise<undefined | (() => void)> {
  const { setFlagsFromString } = await import('node:v8')
  const { runInNewContext } = await import('node:vm')
  // setFlagsFromString does not update the current context's global; the
  // exposed gc must be pulled out of a freshly created context.
  setFlagsFromString('--expose-gc')
  return runInNewContext('gc') as undefined | (() => void)
}

test.serial(
  'a child is finalized once, dropping its embedded parent',
  async (t) => {
    if (process.env.WASI_TEST) {
      t.pass()
      return
    }
    const gc = await exposeGc()
    if (!gc) {
      t.pass()
      return
    }
    const [baseDrops, childDrops] = inheritanceDropCounts()
    ;(() => {
      InheritanceChild.create(1, 2)
    })()
    for (let i = 0; i < 20; i++) {
      gc()
      await new Promise((resolve) => setImmediate(resolve))
      if (inheritanceDropCounts()[1] > childDrops) break
    }
    const after = inheritanceDropCounts()
    const childDelta = after[1] - childDrops
    t.true(childDelta >= 1)
    // Each finalized child drops exactly one embedded parent.
    t.is(after[0] - baseDrops, childDelta)
  },
)

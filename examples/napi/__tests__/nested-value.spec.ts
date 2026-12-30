import test from 'ava'

import {
  call0,
  countNestedArray,
  countNestedEither,
  countNestedEnum,
  countNestedMap,
  countNestedObject,
  countNestedSerdeEnum,
  countNestedSerdeStruct,
  countNestedTransparent,
  thrownReasons,
} from '../index.cjs'

// JavaScript decides how deep a value of a type that contains itself is nested, and how
// long a `cause` chain is. The refused values below used to overflow the native stack,
// which ends the process.

const MAX_DEPTH = 128

// There is no reference to a thrown value on wasm, only a copy made of its `message` and
// `cause`.
const isWasm = Boolean(process.env.WASI_TEST || process.env.EMSCRIPTEN_TEST)

interface NestedValue {
  count: (value: any) => number
  leaf: unknown
  /** The empty value that `nest` fills. */
  empty: () => any
  /** Puts `inner` into `outer`. */
  nest: (outer: any, inner: unknown) => void
  /** How many wrapped values the limit allows around `leaf`. */
  maxWraps: number
  message: RegExp
}

const nestedValues: Record<string, NestedValue> = {
  '#[napi(object)]': {
    count: countNestedObject,
    leaf: { children: [] },
    empty: () => ({ children: [] }),
    nest: (outer, inner) => outer.children.push(inner),
    maxWraps: MAX_DEPTH - 1,
    message: /^Exceeded maximum nesting depth of 128$/,
  },
  '#[napi(object)] with a HashMap field': {
    count: countNestedMap,
    leaf: { entries: {} },
    empty: () => ({ entries: {} }),
    nest: (outer, inner) => (outer.entries.inner = inner),
    maxWraps: MAX_DEPTH - 1,
    message: /^Exceeded maximum nesting depth of 128$/,
  },
  '#[napi(object)] with an Either field': {
    count: countNestedEither,
    leaf: {},
    empty: () => ({ children: [] }),
    nest: (outer, inner) => outer.children.push(inner),
    maxWraps: MAX_DEPTH - 1,
    message: /^Value is none of these types/,
  },
  '#[napi(array)]': {
    count: countNestedArray,
    leaf: [[]],
    empty: () => [[]],
    nest: (outer, inner) => outer[0].push(inner),
    maxWraps: MAX_DEPTH - 1,
    message: /^Exceeded maximum nesting depth of 128$/,
  },
  '#[napi(transparent)]': {
    count: countNestedTransparent,
    leaf: [],
    empty: () => [],
    nest: (outer, inner) => outer.push(inner),
    maxWraps: MAX_DEPTH - 1,
    message: /^Exceeded maximum nesting depth of 128$/,
  },
  'structured enum': {
    count: countNestedEnum,
    leaf: { type: 'Leaf' },
    empty: () => ({ type: 'Node', children: [] }),
    nest: (outer, inner) => outer.children.push(inner),
    maxWraps: MAX_DEPTH - 1,
    message: /^Exceeded maximum nesting depth of 128$/,
  },
  'from_js_value struct': {
    count: countNestedSerdeStruct,
    leaf: {},
    empty: () => ({}),
    nest: (outer, inner) => (outer.next = inner),
    maxWraps: MAX_DEPTH - 1,
    message: /^Exceeded maximum JSON nesting depth$/,
  },
  'from_js_value enum, newtype variant': {
    count: countNestedSerdeEnum,
    leaf: 'Leaf',
    empty: () => ({}),
    nest: (outer, inner) => (outer.Newtype = inner),
    maxWraps: MAX_DEPTH,
    message: /^Exceeded maximum JSON nesting depth$/,
  },
  'from_js_value enum, tuple variant': {
    count: countNestedSerdeEnum,
    leaf: 'Leaf',
    empty: () => ({ Tuple: [1] }),
    nest: (outer, inner) => outer.Tuple.push(inner),
    // The object and the array in it are a level each, as in `serde_json`.
    maxWraps: MAX_DEPTH / 2,
    message: /^Exceeded maximum JSON nesting depth$/,
  },
  'from_js_value enum, struct variant': {
    count: countNestedSerdeEnum,
    leaf: 'Leaf',
    empty: () => ({ Struct: {} }),
    nest: (outer, inner) => (outer.Struct.next = inner),
    maxWraps: MAX_DEPTH / 2,
    message: /^Exceeded maximum JSON nesting depth$/,
  },
}

function wrapped({ leaf, empty, nest }: NestedValue, wraps: number) {
  let value = leaf
  for (let i = 0; i < wraps; i++) {
    const outer = empty()
    nest(outer, value)
    value = outer
  }
  return value
}

for (const [name, nestedValue] of Object.entries(nestedValues)) {
  const { count, empty, nest, maxWraps, message } = nestedValue

  test(`${name}: nesting is limited to ${MAX_DEPTH} levels`, (t) => {
    const expected = { code: 'InvalidArg', message }

    t.is(count(wrapped(nestedValue, 0)), 1)
    t.is(count(wrapped(nestedValue, maxWraps)), maxWraps + 1)

    t.throws(() => count(wrapped(nestedValue, maxWraps + 1)), expected)
    t.throws(() => count(wrapped(nestedValue, 100_000)), expected)

    const cyclic = empty()
    nest(cyclic, cyclic)
    t.throws(() => count(cyclic), expected)

    // A refused value has no effect on the next one.
    t.is(count(wrapped(nestedValue, maxWraps)), maxWraps + 1)
  })
}

test('the nesting depth is counted per path, not in total', (t) => {
  const leaves = Array.from({ length: 1000 }, () => ({ children: [] }))
  t.is(countNestedObject({ children: leaves }), 1001)
})

test('a conversion error in a nested value still names the fields', (t) => {
  const value: any = { children: [{ children: [{ children: 1 }] }] }
  const field = ' on NestedObject.children'
  t.throws(() => countNestedObject(value), {
    message: `Failed to get Array length${field}${field}${field}`,
  })
})

function thrown(value: unknown) {
  return thrownReasons(() => {
    throw value
  })
}

/** 2^40 elements when joined, from 41 arrays. */
function sharedArrays() {
  let value: unknown[] = ['x']
  for (let i = 0; i < 40; i++) {
    value = [value, value]
  }
  return value
}

test('an error from a callback keeps up to eight causes', (t) => {
  const chain = (length: number) => {
    let error = new Error(`${length}`)
    for (let i = length - 1; i >= 0; i--) {
      error = new Error(`${i}`, { cause: error })
    }
    return error
  }
  const reasons = (length: number) =>
    thrown(chain(length)).map((reason) => reason.replace(/^Error: /, ''))

  t.deepEqual(reasons(2), ['0', '1', '2'])
  t.deepEqual(reasons(8), ['0', '1', '2', '3', '4', '5', '6', '7', '8'])
  t.deepEqual(reasons(9), reasons(8))
  t.deepEqual(reasons(100_000), reasons(8))

  const cyclic = new Error('a')
  cyclic.cause = new Error('b', { cause: cyclic })
  t.is(thrown(cyclic).length, 9)

  const plain: Record<string, unknown> = {}
  plain.cause = plain
  t.is(thrown(plain).length, 9)
})

test('a throwing cause getter leaves the error without a cause', (t) => {
  // What the getter throws has such a getter as well, without end.
  const create = () => ({
    message: 'thrown',
    toString: () => 'thrown',
    get cause() {
      throw create()
    },
  })
  t.deepEqual(thrown(create()), ['thrown'])
})

test('a thrown error is rethrown unchanged', (t) => {
  let error = new Error('innermost')
  for (let i = 0; i < 1000; i++) {
    error = new Error('outer', { cause: error })
  }
  const callback = () => {
    throw error
  }
  const rethrown = t.throws(() => call0(callback))
  if (isWasm) {
    t.is(rethrown?.message, 'outer')
  } else {
    t.is(rethrown, error)
  }
})

test('a thrown array is only joined when that is cheap', (t) => {
  const reason = (value: unknown[]) =>
    thrown(isWasm ? { message: value } : value)[0]

  t.is(reason([1, 'b', null, true]), '1,b,,true')
  t.is(reason(Array(64).fill(1)), Array(64).fill(1).join())

  t.is(reason(Array(65).fill(1)), '[object Array]')
  t.is(reason([[1, 2]]), '[object Array]')
  t.is(reason(sharedArrays()), '[object Array]')
  // A symbol can't be joined, but that must not hide the nested array after it.
  t.is(reason([Symbol('x'), []]), '[object Array]')
  t.is(reason([[], Symbol('x')]), '[object Array]')
  const sparse: unknown[] = []
  sparse.length = 2 ** 32 - 1
  t.is(reason(sparse), '[object Array]')

  // Like a join, reads every element once: a second read could return something else.
  let reads = 0
  const element = { get: () => (reads++ ? sharedArrays() : 'first') }
  t.is(reason(Object.defineProperty([0, 1], 0, element)), 'first,1')
  t.is(reads, 1)

  t.deepEqual(
    thrown({ toString: () => 'E: disk full', message: 'E: disk full' }),
    ['E: disk full'],
  )
  const cause = isWasm ? { message: sharedArrays() } : sharedArrays()
  t.is(thrown(new Error('x', { cause }))[1], '[object Array]')
})

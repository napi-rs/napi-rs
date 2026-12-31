import test from 'ava'

import {
  btreeMapFromEntries,
  hashMapFromEntries,
  indexMapFromEntries,
  jsonFromEntries,
  serializeEntries,
  serializeFlattened,
} from '../index.cjs'

// The keys of a Rust map can come from outside. Each one must become an own property of the
// object that JavaScript gets, as in `JSON.parse` and `Object.fromEntries`. An assignment
// would call a setter of `Object.prototype` instead: `__proto__` is one.

type Entries = [string, unknown][]
type Convert = (entries: Entries) => Record<string, any>

const converters: Record<string, Convert> = {
  HashMap: hashMapFromEntries,
  BTreeMap: btreeMapFromEntries,
  IndexMap: indexMapFromEntries,
  'serde_json::Value': jsonFromEntries,
  'Env::to_js_value': (entries) => serializeEntries(entries, false) as any,
  'Env::to_js_value with separate keys and values': (entries) =>
    serializeEntries(entries, true) as any,
}

/** Every own property with its attributes. The order of the keys is not compared. */
function ownProperties(object: object) {
  return Reflect.ownKeys(object)
    .map((key) => [key, Object.getOwnPropertyDescriptor(object, key)] as const)
    .sort(([a], [b]) => (String(a) < String(b) ? -1 : 1))
}

/** As many keys on both sides of `__proto__`, also when the map sorts its keys. */
function entriesAround(key: string, value: unknown, index: number): Entries {
  return Array.from({ length: 48 }, (_, i): Entries[number] =>
    i === index
      ? [key, value]
      : [`${i < index ? 'A' : 'z'}${String(i).padStart(2, '0')}`, i],
  )
}

for (const [name, convert] of Object.entries(converters)) {
  test(`${name}: a __proto__ key does not change the prototype`, (t) => {
    const entries = Object.entries(
      JSON.parse('{"user":"guest","__proto__":{"isAdmin":true}}'),
    )
    const object = convert(entries)

    t.is(object.isAdmin, undefined)
    t.is(Object.getPrototypeOf(object), Object.prototype)
    t.deepEqual(
      ownProperties(object),
      ownProperties(Object.fromEntries(entries)),
    )
  })

  test(`${name}: a __proto__ key does not change the prototype of a nested object`, (t) => {
    const object = convert([
      ['nested', JSON.parse('[{"__proto__":{"isAdmin":true}}]')],
    ])
    const [nested] = object.nested

    t.is(nested.isAdmin, undefined)
    t.is(Object.getPrototypeOf(nested), Object.prototype)
    t.deepEqual(Object.keys(nested), ['__proto__'])
  })

  test(`${name}: __proto__ is an own property at every position`, (t) => {
    for (let index = 0; index < 48; index++) {
      const entries = entriesAround('__proto__', { isAdmin: true }, index)
      const object = convert(entries)

      t.is(Object.getPrototypeOf(object), Object.prototype, `at ${index}`)
      t.deepEqual(
        ownProperties(object),
        ownProperties(Object.fromEntries(entries)),
        `at ${index}`,
      )
    }
  })

  test(`${name}: other keys are own properties`, (t) => {
    const entries: Entries = [
      '',
      '0',
      '1',
      '01',
      '-1',
      '4294967295',
      'nul\0byte',
      'é😀',
      'constructor',
      'toString',
      'hasOwnProperty',
      'length',
    ].map((key, index) => [key, index])

    t.deepEqual(
      ownProperties(convert(entries)),
      ownProperties(Object.fromEntries(entries)),
    )
  })

  test(`${name}: a large map keeps every entry`, (t) => {
    const entries: Entries = Array.from({ length: 1000 }, (_, i) => [
      `key ${i}`,
      i,
    ])
    t.deepEqual(convert(entries), Object.fromEntries(entries))
  })

  // `serial`, because these tests change `Object.prototype` for a moment.
  test.serial(`${name}: setters of Object.prototype do not run`, (t) => {
    const keys: unknown[] = []
    const objects = Array.from({ length: 48 }, (_, index) => {
      Object.defineProperty(Object.prototype, 'inherited', {
        configurable: true,
        set(value) {
          keys.push(value)
        },
      })
      try {
        return convert(entriesAround('inherited', 'own', index))
      } finally {
        delete (Object.prototype as any).inherited
      }
    })

    t.deepEqual(keys, [])
    t.true(objects.every((object) => object.inherited === 'own'))
  })

  test.serial(
    `${name}: a read-only property of Object.prototype does not hide an entry`,
    (t) => {
      const objects = Array.from({ length: 48 }, (_, index) => {
        Object.defineProperty(Object.prototype, 'inherited', {
          configurable: true,
          value: 'inherited',
        })
        try {
          return convert(entriesAround('inherited', 'own', index))
        } finally {
          delete (Object.prototype as any).inherited
        }
      })

      t.true(objects.every((object) => object.inherited === 'own'))
    },
  )
}

test('Env::to_js_value: #[serde(flatten)] does not change the prototype', (t) => {
  const object = serializeFlattened(
    1,
    JSON.parse('{"name":"guest","__proto__":{"isAdmin":true}}'),
  ) as any

  t.is(object.isAdmin, undefined)
  t.is(Object.getPrototypeOf(object), Object.prototype)
  t.deepEqual(Object.keys(object), ['id', '__proto__', 'name'])
})

for (const split of [false, true]) {
  test(`Env::to_js_value: keys that are not strings become strings, split: ${split}`, (t) => {
    const entries: [unknown, unknown][] = [
      [1, 'number'],
      [1.5, 'fraction'],
      [-1, 'negative'],
      [9007199254740993n, 'bigint'],
      [true, 'boolean'],
      [null, 'null'],
      [['a', 'b'], 'array'],
      [['__proto__'], { isAdmin: true }],
    ]
    const object = serializeEntries(entries, split) as any

    t.is(object.isAdmin, undefined)
    t.is(Object.getPrototypeOf(object), Object.prototype)
    t.deepEqual(
      ownProperties(object),
      ownProperties(Object.fromEntries(entries as Entries)),
    )
  })

  test(`Env::to_js_value: the last of two equal keys wins, split: ${split}`, (t) => {
    for (const between of [0, 17, 18, 40]) {
      const entries: [unknown, unknown][] = [
        ['1', 'first'],
        ['__proto__', 'first'],
        ...Array.from({ length: between }, (_, i): [string, number] => [
          `key ${i}`,
          i,
        ]),
        [1, 'last'],
        ['__proto__', { isAdmin: true }],
      ]
      const object = serializeEntries(entries, split) as any

      t.is(Object.getPrototypeOf(object), Object.prototype)
      t.deepEqual(
        ownProperties(object),
        ownProperties(Object.fromEntries(entries as Entries)),
      )
    }
  })
}

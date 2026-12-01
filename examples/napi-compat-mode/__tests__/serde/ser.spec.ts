import test from 'ava'

import { napiVersion } from '../napi-version'

// @ts-expect-error
import bindings from '../../index.node'

const testFunc = [
  'make_num_77',
  'make_num_32',
  'make_str_hello',
  'make_num_array',
  'make_buff',
  'make_obj',
  'make_map',
  'make_bytes_struct',
]

if (napiVersion >= 6) {
  // bigint inside
  testFunc.push('make_object')
}

for (const func of testFunc) {
  test(`serialize ${func} from bindings`, (t) => {
    t.snapshot(bindings[func]())
  })
}

test('serialize make_bytes_struct', (t) => {
  t.deepEqual(bindings.make_bytes_struct(), {
    code: Buffer.from([0, 1, 2, 3]),
    map: 'source map',
  })
})

test('serialize serde_json::Value safe integers via Env::to_js_value', (t) => {
  for (const value of [
    0,
    2 ** 32 - 1,
    2 ** 32,
    -(2 ** 31),
    -(2 ** 31) - 1,
    Number.MAX_SAFE_INTEGER,
    Number.MIN_SAFE_INTEGER,
    2 ** 53,
    -(2 ** 53),
  ]) {
    const serialized = bindings.serde_value_to_js_value(value)
    t.is(serialized, value)
    t.is(typeof serialized, 'number')
    t.is(JSON.parse(JSON.stringify(serialized)), value)
  }

  if (typeof bindings.make_object().q === 'bigint') {
    t.is(bindings.make_u64_above_safe_int(), 9007199254740992n)
  } else {
    t.throws(() => bindings.make_u64_above_safe_int(), {
      message: /u64 is too large to serialize/,
    })
  }
})

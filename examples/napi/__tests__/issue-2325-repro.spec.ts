import test from 'ava'

import {
  eitherStringOrNumber,
  issue2325I32OrF64,
  issue2325I32OrNestedPromise,
  issue2325I32OrNestedU32,
  issue2325I32OrUnknown,
  issue2325I64OrF64,
  issue2325NestedI32OrF64,
  issue2325OptionI32OrF64,
  issue2325StringOrNestedF64,
  issue2325U32I32OrF64,
  issue2325U32OrPromise,
} from '../index.cjs'

// Regression test for issue #2325.
//
// `Either` takes the first variant whose `validate()` passes, and an integer type only checks
// that the value is a number. Node-API then truncates or wraps it, so before the fix
// `Either<i32, f64>` turned `2.21` into `A(2)`. An integer variant now gives way to a later
// variant that holds the number as it is.

test('Either<i32, f64> keeps a fractional number as f64', (t) => {
  t.is(issue2325I32OrF64(2.21), 'as f64: 2.21')
  t.is(issue2325I32OrF64(-0.5), 'as f64: -0.5')
})

test('Either<i32, f64> keeps an integer as i32', (t) => {
  t.is(issue2325I32OrF64(2), 'as i32: 2')
  t.is(issue2325I32OrF64(2.0), 'as i32: 2')
  t.is(issue2325I32OrF64(-2), 'as i32: -2')
  // `Number.isInteger(-0)` is true, and i32 has no negative zero.
  t.is(issue2325I32OrF64(-0), 'as i32: 0')
  t.is(issue2325I32OrF64(2 ** 31 - 1), 'as i32: 2147483647')
  t.is(issue2325I32OrF64(-(2 ** 31)), 'as i32: -2147483648')
})

test('Either<i32, f64> keeps NaN, infinities and numbers outside i32 as f64', (t) => {
  t.is(issue2325I32OrF64(Number.NaN), 'as f64: NaN')
  t.is(issue2325I32OrF64(Number.POSITIVE_INFINITY), 'as f64: inf')
  t.is(issue2325I32OrF64(Number.NEGATIVE_INFINITY), 'as f64: -inf')
  t.is(issue2325I32OrF64(2 ** 31), 'as f64: 2147483648')
  t.is(issue2325I32OrF64(-(2 ** 31) - 1), 'as f64: -2147483649')
})

test('Either3<u32, i32, f64> picks the first variant that holds the number', (t) => {
  t.is(issue2325U32I32OrF64(7), 'as u32: 7')
  t.is(issue2325U32I32OrF64(-1), 'as i32: -1')
  t.is(issue2325U32I32OrF64(2 ** 31), 'as u32: 2147483648')
  t.is(issue2325U32I32OrF64(2 ** 32 - 1), 'as u32: 4294967295')
  t.is(issue2325U32I32OrF64(2 ** 32), 'as f64: 4294967296')
  t.is(issue2325U32I32OrF64(1.5), 'as f64: 1.5')
})

test('Either<i64, f64> keeps integers up to 2^63 - 1 as i64', (t) => {
  t.is(issue2325I64OrF64(2 ** 53), 'as i64: 9007199254740992')
  t.is(issue2325I64OrF64(2 ** 53 + 2), 'as i64: 9007199254740994')
  t.is(issue2325I64OrF64(-(2 ** 63)), 'as i64: -9223372036854775808')
  t.is(issue2325I64OrF64(2 ** 63), 'as f64: 9223372036854776000')
  t.is(issue2325I64OrF64(0.5), 'as f64: 0.5')
})

test('Either<Option<i32>, f64> passes the check on to i32', (t) => {
  t.is(issue2325OptionI32OrF64(2.5), 'as f64: 2.5')
  t.is(issue2325OptionI32OrF64(2), 'as Option<i32>: 2')
  t.is(issue2325OptionI32OrF64(null), 'as Option<i32>: None')
  t.is(issue2325OptionI32OrF64(undefined), 'as Option<i32>: None')
})

test('Either<i32, Unknown> keeps a fractional number as Unknown', (t) => {
  t.is(issue2325I32OrUnknown(2.5), 'as Unknown: 2.5')
  t.is(issue2325I32OrUnknown(2), 'as i32: 2')
})

// Replacing `Promise.prototype.catch` affects every Promise in this process, so the test runs
// serially and puts it back before anything else can run.
test.serial(
  'Either<u32, Promise<u32>> keeps the u32 fallback without checking the Promise',
  (t) => {
    const prototype = Promise.prototype as unknown as Record<string, unknown>
    const original = prototype.catch
    prototype.catch = function () {
      throw new Error('replaced catch')
    }
    try {
      t.is(issue2325U32OrPromise(2.5), 'as u32: 2')
    } finally {
      prototype.catch = original
    }
    t.is(issue2325U32OrPromise(7), 'as u32: 7')
    t.is(issue2325U32OrPromise(Promise.resolve(7)), 'as Promise')
  },
)

test('a nested Either that would truncate again leaves the number to i32', (t) => {
  t.is(issue2325I32OrNestedU32(2.5), 'A(2)')
  t.is(issue2325I32OrNestedU32(2), 'A(2)')
  t.is(issue2325I32OrNestedU32('x'), 'B(B(x))')
})

test('a nested Either picks its own variant when nothing was kept before it', (t) => {
  t.is(issue2325StringOrNestedF64(2.5), 'B(B(2.5))')
  t.is(issue2325StringOrNestedF64(2), 'B(A(2))')
  t.is(issue2325StringOrNestedF64('x'), 'A(x)')
})

test('a later f64 takes the number that a nested Either would truncate', (t) => {
  t.is(issue2325NestedI32OrF64(2.5), 'B(2.5)')
  t.is(issue2325NestedI32OrF64(2), 'A(A(2))')
  t.is(issue2325NestedI32OrF64('x'), 'A(B(x))')
})

// Replacing `Promise.prototype.catch` affects every Promise in this process, so the test runs
// serially and puts it back before anything else can run.
test.serial(
  'a nested Either with a Promise is not validated after i32 kept the number',
  (t) => {
    const prototype = Promise.prototype as unknown as Record<string, unknown>
    const original = prototype.catch
    prototype.catch = function () {
      throw new Error('replaced catch')
    }
    try {
      t.is(issue2325I32OrNestedPromise(2.5), 'A(2)')
    } finally {
      prototype.catch = original
    }
    t.is(issue2325I32OrNestedPromise('x'), 'B(A(x))')
    t.is(issue2325I32OrNestedPromise(Promise.resolve(7)), 'B(B(Promise))')
  },
)

test('Either still truncates when no variant holds the number', (t) => {
  // `Either<String, u32>`: nothing holds 2.5, so u32 takes it as before.
  t.is(eitherStringOrNumber(2.5), 2)
})

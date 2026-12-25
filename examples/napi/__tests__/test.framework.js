import { readFileSync } from 'node:fs'
import { createRequire } from 'node:module'
import { basename, dirname, join } from 'node:path'
import { isNativeError } from 'node:util/types'

const { bun } = process.versions

/**@type {import('ava').TestFn} */
let testRunner

if (bun) {
  const { test, expect, afterAll, afterEach, beforeAll, beforeEach } =
    await import('./bun-test.js')
  // The working directory AVA runs the specs in.
  process.chdir(join(import.meta.dirname, '..'))
  // The library AVA compares and formats values with. `toStrictEqual` differs:
  // it takes a `Buffer` and a `Uint8Array` for equal.
  const concordance = createRequire(import.meta.resolve('ava'))('concordance')

  // `toMatch` starts at `lastIndex`, which a `g` regex keeps from its last match.
  const expectMatch = (actual, regex, message) => {
    regex.lastIndex = 0
    expect(actual, message).toMatch(regex)
  }

  const checkError = (error, expectations = {}, message) => {
    if (!expectations.any) {
      expect(isNativeError(error), message ?? 'not an error').toBe(true)
    }
    if ('is' in expectations) {
      expect(error, message).toBe(expectations.is)
    }
    if (expectations.instanceOf) {
      expect(error, message).toBeInstanceOf(expectations.instanceOf)
    }
    if (expectations.name !== undefined) {
      expect(error.name, message).toBe(expectations.name)
    }
    if (expectations.code !== undefined) {
      expect(error.code, message).toBe(expectations.code)
    }
    if (expectations.message instanceof RegExp) {
      expectMatch(error.message, expectations.message, message)
    } else if (typeof expectations.message === 'function') {
      expect(expectations.message(error.message), message).not.toBe(false)
    } else if (expectations.message !== undefined) {
      expect(error.message, message).toBe(expectations.message)
    }
    return error
  }

  // The binary `.snap` file is AVA's own format. The Markdown report next to it
  // holds the same values as concordance formats them.
  const readSnapshot = (title, index) => {
    const spec = Bun.main
    const report = readFileSync(
      join(dirname(spec), '__snapshots__', `${basename(spec)}.md`),
      'utf8',
    )
    const section = report.split(`\n## ${title}\n`)[1]?.split('\n## ')[0]
    return section
      ?.split(/\n> .*\n/)
      [index]?.trim()
      .replaceAll('\n    ', '\n')
  }

  // The assertions of AVA's `t`, with `finish` for what AVA checks after the
  // test function returned.
  const createTestContext = (title) => {
    const failures = []
    let assertions = 0
    let pending = 0
    let snapshots = 0

    // The caller of a callback can swallow what an assertion throws, so each
    // failure is also recorded for `finish`.
    const fail = (error) => {
      failures.push(error)
      throw error
    }
    const assert = (run) => {
      assertions += 1
      try {
        return run()
      } catch (error) {
        return fail(error)
      }
    }
    const assertAsync = async (run) => {
      assertions += 1
      pending += 1
      try {
        return await run()
      } catch (error) {
        return fail(error)
      } finally {
        pending -= 1
      }
    }

    const t = {
      is: (actual, expected, message) =>
        assert(() => expect(actual, message).toBe(expected)),
      not: (actual, expected, message) =>
        assert(() => expect(actual, message).not.toBe(expected)),
      deepEqual: (actual, expected, message = 'not deeply equal') =>
        assert(() => {
          if (!concordance.compare(actual, expected).pass) {
            throw new Error(`${message}\n${concordance.diff(actual, expected)}`)
          }
        }),
      throws: (fn, expectations, message) =>
        assert(() => {
          expect(fn, message).toBeFunction()
          let value
          try {
            value = fn()
          } catch (error) {
            return checkError(error, expectations, message)
          }
          // A returned promise fails only this assertion, not also as unhandled.
          Promise.resolve(value).catch(() => {})
          throw new Error(
            message ?? `did not throw, returned ${concordance.format(value)}`,
          )
        }),
      notThrows: (fn, message = 'threw') =>
        assert(() => {
          try {
            fn()
          } catch (error) {
            throw new Error(message, { cause: error })
          }
        }),
      throwsAsync: (thrower, expectations, message) =>
        assertAsync(async () => {
          // Outside the `try`: AVA fails when the function itself throws.
          const promise = typeof thrower === 'function' ? thrower() : thrower
          let value
          try {
            value = await promise
          } catch (error) {
            return checkError(error, expectations, message)
          }
          throw new Error(
            message ?? `did not reject, got ${concordance.format(value)}`,
          )
        }),
      notThrowsAsync: (nonThrower, message = 'threw or rejected') =>
        assertAsync(async () => {
          try {
            const promise =
              typeof nonThrower === 'function' ? nonThrower() : nonThrower
            expect(promise?.then, 'not a promise').toBeFunction()
            await promise
          } catch (error) {
            throw new Error(message, { cause: error })
          }
        }),
      true: (actual, message) =>
        assert(() => expect(actual, message).toBe(true)),
      false: (actual, message) =>
        assert(() => expect(actual, message).toBe(false)),
      truthy: (actual, message) =>
        assert(() => expect(actual, message).toBeTruthy()),
      falsy: (actual, message) =>
        assert(() => expect(actual, message).toBeFalsy()),
      pass: () => assert(() => {}),
      fail: (message = 'Test failed via `t.fail()`') =>
        assert(() => {
          throw new Error(message)
        }),
      regex: (actual, regex, message) =>
        assert(() => expectMatch(actual, regex, message)),
      snapshot: (value) =>
        assert(() => {
          snapshots += 1
          expect(
            concordance.format(value),
            'does not match the AVA snapshot',
          ).toBe(readSnapshot(title, snapshots))
        }),
    }

    const finish = () => {
      if (failures.length > 0) {
        throw failures[0]
      }
      if (pending > 0) {
        throw new Error('Test finished, but an assertion was not awaited')
      }
      if (assertions === 0) {
        throw new Error('Test finished without running any assertions')
      }
    }

    return { t, finish }
  }

  testRunner = (title, spec) => {
    test(title, async () => {
      const { t, finish } = createTestContext(title)
      const result = spec(t)
      // AVA also waits for an Observable.
      await (typeof result?.subscribe === 'function'
        ? new Promise((resolve, reject) => {
            result.subscribe({ error: reject, complete: resolve })
          })
        : result)
      finish()
    })
  }
  testRunner.skip = (title, spec) => {
    test.skip(title, spec)
  }
  testRunner.skipIf = (condition) => (condition ? testRunner.skip : testRunner)
  testRunner.after = (fn) => {
    afterAll(fn)
  }
  testRunner.before = (fn) => {
    beforeAll(fn)
  }
  testRunner.afterEach = (fn) => {
    afterEach(fn)
  }
  testRunner.beforeEach = (fn) => {
    beforeEach(fn)
  }
} else {
  const test = (await import('ava')).default
  testRunner = test
}

export { testRunner as test }

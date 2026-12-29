import { mkdir, mkdtemp } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'

/** Creates `napi-rs-test/<prefix>-<random>` in the system temp directory. */
export async function createTempDir(prefix: string) {
  const parent = join(tmpdir(), 'napi-rs-test')
  await mkdir(parent, { recursive: true })
  return mkdtemp(join(parent, `${prefix}-`))
}

/**
 * Sets environment variables, or deletes those that are `undefined`, and
 * returns a function that restores the previous values. Unless the restore
 * happens in the same tick, the test has to be `test.serial`.
 */
export function overrideEnv(env: Record<string, string | undefined>) {
  const previous = Object.keys(env).map(
    (name) => [name, process.env[name]] as const,
  )
  const apply = (entries: Iterable<readonly [string, string | undefined]>) => {
    for (const [name, value] of entries) {
      if (value === undefined) {
        delete process.env[name]
      } else {
        process.env[name] = value
      }
    }
  }
  apply(Object.entries(env))
  return () => apply(previous)
}

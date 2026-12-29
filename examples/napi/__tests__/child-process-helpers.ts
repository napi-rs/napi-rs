import { spawnSync, type SpawnSyncReturns } from 'node:child_process'
import { dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'

import type { ExecutionContext } from 'ava'

const __dirname = dirname(fileURLToPath(import.meta.url))

interface Child {
  result: SpawnSyncReturns<string>
  output: string
}

interface ChildOptions {
  timeout: number
  execArgv?: string[]
  env?: NodeJS.ProcessEnv
}

// Runs a script of this folder in a child process.
export function runChild(
  script: string,
  args: string[],
  { timeout, execArgv = [], env = process.env }: ChildOptions,
): Child {
  const result = spawnSync(
    process.execPath,
    [...execArgv, join(__dirname, script), ...args],
    { encoding: 'utf8', env, timeout },
  )
  return { result, output: `${result.stdout}\n${result.stderr}` }
}

// The JSON of the first `<prefix> <json>` line that the child printed.
export function readReport(result: Child['result'], prefix: string) {
  const line = result.stdout
    .split('\n')
    .find((text) => text.startsWith(`${prefix} `))
  return line ? JSON.parse(line.slice(prefix.length + 1)) : undefined
}

export function assertExit(
  t: ExecutionContext,
  { result, output }: Child,
  status = 0,
) {
  t.is(result.error, undefined, result.error?.stack)
  t.is(result.signal, null, output)
  t.is(result.status, status, output)
}

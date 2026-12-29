import assert from 'node:assert/strict'
import { spawnSync } from 'node:child_process'

/**
 * Runs Node with `args`, asserts that it exits by itself with status 0, and
 * returns its output. `signalReason` and `statusReason` say what it means when
 * the matching assertion fails.
 */
export function runNode(args, { signalReason, statusReason, ...options }) {
  const result = spawnSync(process.execPath, args, {
    encoding: 'utf8',
    ...options,
  })
  const output = `${result.stdout}\n${result.stderr}`
  const explain = (reason) => (reason ? `${reason}:\n${output}` : output)
  assert.equal(result.error, undefined, result.error?.stack)
  assert.equal(result.signal, null, explain(signalReason))
  assert.equal(result.status, 0, explain(statusReason))
  return output
}

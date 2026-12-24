import { performance } from 'node:perf_hooks'
import { setTimeout as delay } from 'node:timers/promises'

export interface ReconciliationLockDeadline {
  expiresAt: number
  timeout: number
  signal?: AbortSignal
}

export function assertReconciliationLockAcquisitionTimeRemaining(
  acquisitionDeadline: ReconciliationLockDeadline,
  key: string,
) {
  acquisitionDeadline.signal?.throwIfAborted()
  if (performance.now() < acquisitionDeadline.expiresAt) {
    return
  }
  const error = new Error(
    `Timed out after ${acquisitionDeadline.timeout}ms waiting for filesystem reconciliation lock: ${key}`,
  ) as NodeJS.ErrnoException
  error.code = 'ETIMEDOUT'
  throw error
}

export async function delayReconciliationLockRetry(
  acquisitionDeadline: ReconciliationLockDeadline,
  key: string,
) {
  assertReconciliationLockAcquisitionTimeRemaining(acquisitionDeadline, key)
  await delayReconciliationPoll(
    Math.max(
      0,
      Math.min(20, acquisitionDeadline.expiresAt - performance.now()),
    ),
    acquisitionDeadline.signal,
  )
}

// Waits between lock polls. An abort ends the wait and rejects with the
// signal's reason, as every other abort check in acquisition does.
export async function delayReconciliationPoll(
  ms: number,
  signal?: AbortSignal,
) {
  try {
    await delay(ms, undefined, { signal })
  } catch (error) {
    signal?.throwIfAborted()
    throw error
  }
}

export function createReconciliationLockDeadline(
  timeout: number,
  signal?: AbortSignal,
): ReconciliationLockDeadline {
  return {
    expiresAt: performance.now() + timeout,
    timeout,
    signal,
  }
}

// Settles with `task`, or rejects with the abort reason as soon as `signal`
// aborts. `task` keeps running; callers only stop waiting for it.
export function rejectOnReconciliationAbort<T>(
  task: Promise<T>,
  signal: AbortSignal | undefined,
): Promise<T> {
  if (!signal) {
    return task
  }
  return new Promise<T>((resolveTask, rejectTask) => {
    const onAbort = () => rejectTask(signal.reason)
    if (signal.aborted) {
      task.catch(() => {})
      onAbort()
      return
    }
    signal.addEventListener('abort', onAbort, { once: true })
    task.then(
      (value) => {
        signal.removeEventListener('abort', onAbort)
        resolveTask(value)
      },
      (error) => {
        signal.removeEventListener('abort', onAbort)
        rejectTask(error)
      },
    )
  })
}

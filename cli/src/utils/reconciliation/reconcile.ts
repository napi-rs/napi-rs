import { AsyncLocalStorage } from 'node:async_hooks'
import type { FileHandle } from 'node:fs/promises'
import { resolve } from 'node:path'

import {
  createReconciliationLockDeadline,
  rejectOnReconciliationAbort,
} from './deadline.js'
import { resolveReconciliationLockIdentities } from './lock-identity.js'
import { acquireReconciliationLock } from './lock.js'
import {
  fileSystemReconciliationCapabilityRoot,
  getPackageReconciliationRoots,
  resolvePackageReconciliationPaths,
} from './paths.js'
import {
  getCurrentProcessExecutionIdentity,
  getCurrentProcessIncarnation,
  type ProcessExecutionIdentity,
  type ProcessExecutionIdentityResolution,
  resolveDefaultProcessExecutionIdentityForLocking,
  resolveProcessExecutionIdentityForLocking,
} from './process-identity.js'
import { recoverFileSystemTransaction } from './transaction-recovery.js'

const reconciliationTails = new Map<string, Promise<void>>()
const reconciliationLockAcquisitionTimeout = 120_000
// Bounds how long acquisition rides out fast probe failures before degrading
// to lock-free operation. Slow-but-working probes are unaffected: a read that
// returns a complete identity always wins, regardless of this budget.
const reconciliationIdentityWaitTimeout = 10_000

export interface FileSystemReconciliationOptions {
  getProcessExecutionIdentity?: () => Promise<ProcessExecutionIdentity>
  getProcessIncarnation?: () => Promise<string | null>
  identityWaitTimeout?: number
  lockAcquisitionTimeout?: number
  // Aborting stops lock acquisition: polling ends, locks acquired so far are
  // released, and the operation never runs. A running operation is not
  // affected.
  signal?: AbortSignal
}

interface FileSystemReconciliationCapability {
  roots: ReadonlySet<string>
}

export const fileSystemReconciliationCapability =
  new AsyncLocalStorage<FileSystemReconciliationCapability>()

export async function withFileSystemReconciliation<T>(
  path: string,
  operation: () => Promise<T>,
  options?: FileSystemReconciliationOptions,
): Promise<T> {
  options?.signal?.throwIfAborted()
  const localKey = resolve(path)
  const previous = reconciliationTails.get(localKey) ?? Promise.resolve()
  let release!: () => void
  const current = new Promise<void>((resolveCurrent) => {
    release = resolveCurrent
  })
  const tail = previous.catch(() => {}).then(() => current)
  reconciliationTails.set(localKey, tail)

  const releaseCrossProcessLocks: Array<() => Promise<void>> = []
  const pinnedDirectories: FileHandle[] = []
  let previousSettled = false
  let lockAcquisitionDegraded = false
  let operationFailed = false
  let operationError: unknown
  let result!: T
  try {
    await rejectOnReconciliationAbort(
      previous.catch(() => {}),
      options?.signal,
    )
    previousSettled = true
    const identities = await resolveReconciliationLockIdentities(
      path,
      pinnedDirectories,
    )
    const injectedIdentityGetter = options?.getProcessExecutionIdentity
    const identityWaitTimeout =
      options?.identityWaitTimeout ?? reconciliationIdentityWaitTimeout
    // Injected getters bypass the degraded-decision memo entirely; only the
    // default singleton path memoizes so one build pays the wait once.
    const resolveExecutionIdentity =
      (): Promise<ProcessExecutionIdentityResolution> =>
        injectedIdentityGetter === undefined
          ? resolveDefaultProcessExecutionIdentityForLocking(
              identityWaitTimeout,
              options?.signal,
            )
          : resolveProcessExecutionIdentityForLocking(
              injectedIdentityGetter,
              createReconciliationLockDeadline(
                identityWaitTimeout,
                options?.signal,
              ),
            )
    const getProcessExecutionIdentity =
      injectedIdentityGetter ?? getCurrentProcessExecutionIdentity
    const getProcessIncarnation =
      options?.getProcessIncarnation ?? getCurrentProcessIncarnation
    const acquisitionDeadline = createReconciliationLockDeadline(
      options?.lockAcquisitionTimeout ?? reconciliationLockAcquisitionTimeout,
      options?.signal,
    )
    for (const identity of identities) {
      const acquisition = await acquireReconciliationLock(
        identity,
        acquisitionDeadline,
        resolveExecutionIdentity,
        getProcessExecutionIdentity,
        getProcessIncarnation,
      )
      releaseCrossProcessLocks.push(acquisition.release)
      lockAcquisitionDegraded ||= acquisition.degraded
    }
    if (!lockAcquisitionDegraded) {
      // Recovery assumes cross-process exclusivity: without a verifiable lock
      // it could roll back a live transaction, so degraded (lock-free) hosts
      // keep pre-3.8.0 behavior and skip it. A genuinely crashed journal then
      // fails the next transaction publish loudly and is recovered by the
      // next run whose identity probes succeed.
      await recoverFileSystemTransaction(identities[0].anchorPath)
    }
    options?.signal?.throwIfAborted()
    const currentCapability = fileSystemReconciliationCapability.getStore()
    const roots = new Set(currentCapability?.roots)
    roots.add(fileSystemReconciliationCapabilityRoot(identities[0].anchorPath))
    result = await fileSystemReconciliationCapability.run({ roots }, operation)
  } catch (error) {
    operationFailed = true
    operationError = error
  }

  const releaseErrors: unknown[] = []
  for (let index = releaseCrossProcessLocks.length - 1; index >= 0; index--) {
    try {
      await releaseCrossProcessLocks[index]()
    } catch (error) {
      releaseErrors.push(error)
    }
  }
  await Promise.allSettled(pinnedDirectories.map((handle) => handle.close()))
  release()
  if (previousSettled) {
    if (reconciliationTails.get(localKey) === tail) {
      reconciliationTails.delete(localKey)
    }
  } else {
    // Aborted while the predecessor was still pending: keep later callers
    // ordered behind `previous` (critical on degraded hosts without lock
    // files) and remove the entry only after `previous` settles.
    if (reconciliationTails.get(localKey) === tail) {
      reconciliationTails.set(localKey, previous)
    }
    void previous.finally(() => {
      if (reconciliationTails.get(localKey) === previous) {
        reconciliationTails.delete(localKey)
      }
    })
  }

  if (operationFailed) {
    if (releaseErrors.length > 0) {
      throw new AggregateError(
        [operationError, ...releaseErrors],
        'Filesystem reconciliation operation and lock release both failed',
        { cause: operationError },
      )
    }
    throw operationError
  }
  if (releaseErrors.length === 1) {
    throw releaseErrors[0]
  }
  if (releaseErrors.length > 1) {
    throw new AggregateError(
      releaseErrors,
      'Multiple filesystem reconciliation locks could not be released',
      { cause: releaseErrors[0] },
    )
  }
  return result
}

export async function withPackageFileSystemReconciliation<T>(
  paths: Pick<
    ReturnType<typeof resolvePackageReconciliationPaths>,
    'boundary' | 'cwd' | 'packageRoot'
  >,
  operation: () => Promise<T>,
  options?: FileSystemReconciliationOptions,
): Promise<T> {
  const roots = getPackageReconciliationRoots(paths)
  const acquire = (index: number): Promise<T> => {
    if (index === roots.length) {
      return operation()
    }
    return withFileSystemReconciliation(
      roots[index],
      () => acquire(index + 1),
      options,
    )
  }

  // Build takes the package lock before widening to its transaction root.
  // Preserve that semantic order even when cwd is below the package root.
  return acquire(0)
}

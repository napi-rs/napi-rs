import { readFile } from 'node:fs/promises'
import type { BigIntStats } from 'node:fs'
import { randomUUID } from 'node:crypto'
import { performance } from 'node:perf_hooks'
import { setTimeout as scheduleTimeout } from 'node:timers'

import { errnoError, errorMessage, pathExistsAsync } from '../fs.js'
import { debug } from '../log.js'
import {
  assertReconciliationLockAcquisitionTimeRemaining,
  createReconciliationLockDeadline,
  delayReconciliationLockRetry,
  type ReconciliationLockDeadline,
  rejectOnReconciliationAbort,
} from './deadline.js'
import {
  assertReconciliationAnchorUnchanged,
  assertReconciliationLockRootUnchanged,
  assertReconciliationRequestedPathUnchanged,
  isReconciliationAnchorChangedError,
  isReconciliationPathCollisionError,
  reconciliationCandidatePath,
  type ReconciliationLockIdentity,
  reconciliationLockPath,
  reconciliationReclaimPath,
} from './lock-identity.js'
import {
  createExclusiveReconciliationMetadata,
  createReconciliationOwner,
  isReconciliationCandidateCollisionError,
  reconciliationLockCleanupRetryInterval,
  reconciliationLockCleanupTimeout,
  reconciliationLockRole,
  reconciliationMetadataAlreadyExists,
  reconciliationReclaimRole,
  removeReconciliationCandidateBestEffort,
  retireOwnedReconciliationMetadata,
  retireReconciliationPathIfMatches,
} from './lock-metadata.js'
import {
  inspectReconciliationMetadata,
  reconciliationMetadataIsOwnedBy,
  type ReconciliationMetadataState,
  reconciliationMetadataStatesMatch,
  removeStaleReconciliationCandidates,
  removeStaleReconciliationReclaim,
  waitForReconciliationReclaim,
  waitForUnverifiableReconciliationOwner,
} from './lock-state.js'
import {
  clearDegradedProcessExecutionIdentityMemo,
  isCompleteProcessExecutionIdentity,
  missingProcessExecutionIdentityComponents,
  type ProcessExecutionIdentity,
  type ProcessExecutionIdentityResolution,
  resolveProcessExecutionIdentityForLocking,
} from './process-identity.js'

export async function acquireReconciliationLock(
  identity: ReconciliationLockIdentity,
  acquisitionDeadline: ReconciliationLockDeadline,
  resolveExecutionIdentity: () => Promise<ProcessExecutionIdentityResolution>,
  getProcessExecutionIdentity: () => Promise<ProcessExecutionIdentity>,
  getProcessIncarnation: () => Promise<string | null>,
) {
  const { key } = identity
  acquisitionDeadline.signal?.throwIfAborted()
  const [incarnation, identityResolution] = await rejectOnReconciliationAbort(
    Promise.all([getProcessIncarnation(), resolveExecutionIdentity()]),
    acquisitionDeadline.signal,
  )
  const lockPath = reconciliationLockPath(identity)
  await assertReconciliationAnchorUnchanged(identity)
  await assertReconciliationRequestedPathUnchanged(identity)
  await assertReconciliationLockRootUnchanged(identity)
  await removeStaleReconciliationCandidates(
    identity,
    lockPath,
    reconciliationLockRole,
    acquisitionDeadline.signal,
  )
  await removeStaleReconciliationCandidates(
    identity,
    reconciliationReclaimPath(identity),
    reconciliationReclaimRole,
    acquisitionDeadline.signal,
  )

  let executionIdentity = identityResolution.identity
  if (!identityResolution.complete) {
    // Degraded (lock-free) wait: on hosts that cannot provide a complete
    // execution identity (FreeBSD, containers without /etc/machine-id,
    // policy-blocked Windows tools), skipping the owner write preserves
    // pre-reconciliation (3.7.4) behavior for uncontended builds; an owner we
    // cannot write verifiably could never be reclaimed. An existing lock is
    // still respected fail-closed: never bypassed, and an error only if it
    // outlives the acquisition deadline.
    while (true) {
      acquisitionDeadline.signal?.throwIfAborted()
      await waitForReconciliationReclaim(identity, acquisitionDeadline)
      const state = await inspectReconciliationMetadata(
        identity,
        lockPath,
        reconciliationLockRole,
        acquisitionDeadline.signal,
      )
      if (state === undefined) {
        debug.warn(
          `Skipping cross-process filesystem reconciliation lock for ${key}: the system did not provide a complete machine, boot-session, and process-namespace identity (missing: ${missingProcessExecutionIdentityComponents(executionIdentity)})`,
        )
        return { release: async () => {}, degraded: true }
      }
      // Re-probe with the raw getter every iteration: a transient probe
      // failure heals here, and the existing lock can then be evaluated and
      // reclaimed through the normal path instead of failing at the deadline.
      const healedIdentity = await rejectOnReconciliationAbort(
        getProcessExecutionIdentity(),
        acquisitionDeadline.signal,
      )
      if (isCompleteProcessExecutionIdentity(healedIdentity)) {
        clearDegradedProcessExecutionIdentityMemo()
        executionIdentity = healedIdentity
        break
      }
      if (performance.now() >= acquisitionDeadline.expiresAt) {
        throw reconciliationExecutionIdentityUnavailableError(
          key,
          healedIdentity,
        )
      }
      try {
        await delayReconciliationLockRetry(acquisitionDeadline, key)
      } catch (error) {
        if ((error as NodeJS.ErrnoException).code === 'ETIMEDOUT') {
          throw reconciliationExecutionIdentityUnavailableError(
            key,
            healedIdentity,
          )
        }
        throw error
      }
    }
  }

  while (true) {
    assertReconciliationLockAcquisitionTimeRemaining(acquisitionDeadline, key)
    await assertReconciliationAnchorUnchanged(identity)
    await assertReconciliationRequestedPathUnchanged(identity)
    await assertReconciliationLockRootUnchanged(identity)
    await waitForReconciliationReclaim(identity, acquisitionDeadline)

    const token = randomUUID()
    const owner = createReconciliationOwner(
      reconciliationLockRole,
      lockPath,
      key,
      token,
      incarnation,
      executionIdentity,
    )
    let lockStats: BigIntStats
    try {
      lockStats = await createExclusiveReconciliationMetadata(
        identity,
        lockPath,
        owner,
      )
    } catch (error) {
      if (isReconciliationCandidateCollisionError(error)) {
        continue
      }
      if (!(await reconciliationMetadataAlreadyExists(lockPath, error))) {
        throw error
      }
      const state = await inspectReconciliationMetadata(
        identity,
        lockPath,
        reconciliationLockRole,
        acquisitionDeadline.signal,
      )
      if (state?.unverifiableReason) {
        await waitForUnverifiableReconciliationOwner(
          identity,
          lockPath,
          reconciliationLockRole,
          state,
          acquisitionDeadline,
        )
        continue
      }
      if (
        state?.stale &&
        (await tryReclaimStaleReconciliationLock(
          identity,
          lockPath,
          state,
          getProcessExecutionIdentity,
          getProcessIncarnation,
          acquisitionDeadline,
        ))
      ) {
        continue
      }
      await delayReconciliationLockRetry(acquisitionDeadline, key)
      continue
    }

    try {
      await waitForReconciliationReclaim(identity, acquisitionDeadline)
      if (
        !(await reconciliationMetadataIsOwnedBy(
          identity,
          lockPath,
          reconciliationLockRole,
          lockStats,
          token,
        ))
      ) {
        throw new Error(
          `Lost filesystem reconciliation lock ownership before initialization: ${key}`,
        )
      }
      return {
        release: maintainReconciliationLock(
          identity,
          lockPath,
          lockStats,
          token,
        ),
        degraded: false,
      }
    } catch (error) {
      await cleanupFailedReconciliationLock(
        identity,
        lockPath,
        lockStats,
        token,
      )
      throw error
    }
  }
}

async function cleanupFailedReconciliationLock(
  identity: ReconciliationLockIdentity,
  lockPath: string,
  lockStats: BigIntStats,
  token: string,
) {
  try {
    await waitForReconciliationReclaim(
      identity,
      createReconciliationLockDeadline(reconciliationLockCleanupTimeout),
    )
  } catch (cleanupError) {
    debug.warn(
      `Failed to wait for filesystem reconciliation reclaim during acquisition cleanup: ${errorMessage(cleanupError)}`,
    )
    if (
      isReconciliationAnchorChangedError(cleanupError) ||
      isReconciliationPathCollisionError(cleanupError)
    ) {
      return
    }
    scheduleFailedReconciliationLockCleanup(
      identity,
      lockPath,
      lockStats,
      token,
    )
    return
  }

  try {
    if (
      (await removeOwnedReconciliationLock(
        identity,
        lockPath,
        lockStats,
        token,
      )) === 'blocked'
    ) {
      scheduleFailedReconciliationLockCleanup(
        identity,
        lockPath,
        lockStats,
        token,
      )
    }
  } catch (cleanupError) {
    debug.warn(
      `Failed to clean up filesystem reconciliation lock after acquisition failure: ${errorMessage(cleanupError)}`,
    )
    if (
      !isReconciliationAnchorChangedError(cleanupError) &&
      !isReconciliationPathCollisionError(cleanupError)
    ) {
      scheduleFailedReconciliationLockCleanup(
        identity,
        lockPath,
        lockStats,
        token,
      )
    }
  }
}

function scheduleFailedReconciliationLockCleanup(
  identity: ReconciliationLockIdentity,
  lockPath: string,
  lockStats: BigIntStats,
  token: string,
) {
  const timer = scheduleTimeout(() => {
    void retryFailedReconciliationLockCleanup(
      identity,
      lockPath,
      lockStats,
      token,
    )
      .then((complete) => {
        if (!complete) {
          scheduleFailedReconciliationLockCleanup(
            identity,
            lockPath,
            lockStats,
            token,
          )
        }
      })
      .catch((cleanupError) => {
        debug.warn(
          `Failed to retry filesystem reconciliation lock cleanup: ${errorMessage(cleanupError)}`,
        )
        if (
          !isReconciliationAnchorChangedError(cleanupError) &&
          !isReconciliationPathCollisionError(cleanupError)
        ) {
          scheduleFailedReconciliationLockCleanup(
            identity,
            lockPath,
            lockStats,
            token,
          )
        }
      })
  }, reconciliationLockCleanupRetryInterval)
  timer.unref()
}

async function retryFailedReconciliationLockCleanup(
  identity: ReconciliationLockIdentity,
  lockPath: string,
  lockStats: BigIntStats,
  token: string,
) {
  await assertReconciliationLockRootUnchanged(identity)
  if (await pathExistsAsync(reconciliationReclaimPath(identity))) {
    await removeStaleReconciliationReclaim(identity)
    if (await pathExistsAsync(reconciliationReclaimPath(identity))) {
      return false
    }
  }
  return (
    (await removeOwnedReconciliationLock(
      identity,
      lockPath,
      lockStats,
      token,
    )) !== 'blocked'
  )
}

function maintainReconciliationLock(
  identity: ReconciliationLockIdentity,
  lockPath: string,
  lockStats: BigIntStats,
  token: string,
) {
  const { key } = identity
  return async () => {
    let anchorError: unknown
    if (identity.reportTopologyChange) {
      try {
        await assertReconciliationAnchorUnchanged(identity)
        await assertReconciliationRequestedPathUnchanged(identity)
      } catch (error) {
        anchorError = error
      }
    }
    await assertReconciliationLockRootUnchanged(identity)
    try {
      await waitForReconciliationReclaim(
        identity,
        createReconciliationLockDeadline(reconciliationLockCleanupTimeout),
      )
    } catch (error) {
      if (
        !isReconciliationAnchorChangedError(error) &&
        !isReconciliationPathCollisionError(error)
      ) {
        scheduleFailedReconciliationLockCleanup(
          identity,
          lockPath,
          lockStats,
          token,
        )
      }
      throw error
    }
    let cleanupResult: 'blocked' | 'not-owned' | 'removed'
    try {
      cleanupResult = await removeOwnedReconciliationLock(
        identity,
        lockPath,
        lockStats,
        token,
      )
    } catch (error) {
      if (
        !isReconciliationAnchorChangedError(error) &&
        !isReconciliationPathCollisionError(error)
      ) {
        scheduleFailedReconciliationLockCleanup(
          identity,
          lockPath,
          lockStats,
          token,
        )
      }
      throw error
    }
    if (cleanupResult === 'blocked') {
      scheduleFailedReconciliationLockCleanup(
        identity,
        lockPath,
        lockStats,
        token,
      )
      throw errnoError(
        `Filesystem reconciliation lock cleanup was blocked by a reclaimer: ${key}`,
        { code: 'EBUSY' },
      )
    }
    if (anchorError !== undefined) {
      throw anchorError
    }
  }
}

async function removeOwnedReconciliationLock(
  identity: ReconciliationLockIdentity,
  lockPath: string,
  lockStats: BigIntStats,
  token: string,
): Promise<'blocked' | 'not-owned' | 'removed'> {
  const ownsLock = () =>
    reconciliationMetadataIsOwnedBy(
      identity,
      lockPath,
      reconciliationLockRole,
      lockStats,
      token,
    )
  await assertReconciliationLockRootUnchanged(identity)
  if (await pathExistsAsync(reconciliationReclaimPath(identity))) {
    return 'blocked'
  }
  if (!(await ownsLock())) {
    return 'not-owned'
  }
  if (await pathExistsAsync(reconciliationReclaimPath(identity))) {
    return 'blocked'
  }
  if (!(await ownsLock())) {
    return 'not-owned'
  }

  const retired = await retireOwnedReconciliationMetadata(
    identity,
    lockPath,
    reconciliationLockRole,
    lockStats,
    token,
  )
  if (!retired) {
    return 'not-owned'
  }
  await removeReconciliationCandidateBestEffort(
    identity,
    reconciliationCandidatePath(lockPath, token),
    lockStats,
  )
  return 'removed'
}

async function tryReclaimStaleReconciliationLock(
  identity: ReconciliationLockIdentity,
  lockPath: string,
  expectedState: ReconciliationMetadataState,
  getProcessExecutionIdentity: () => Promise<ProcessExecutionIdentity>,
  getProcessIncarnation: () => Promise<string | null>,
  acquisitionDeadline: ReconciliationLockDeadline,
) {
  const reclaimPath = reconciliationReclaimPath(identity)
  const token = randomUUID()
  acquisitionDeadline.signal?.throwIfAborted()
  const [incarnation, identityResolution] = await rejectOnReconciliationAbort(
    Promise.all([
      getProcessIncarnation(),
      resolveProcessExecutionIdentityForLocking(
        getProcessExecutionIdentity,
        acquisitionDeadline,
      ),
    ]),
    acquisitionDeadline.signal,
  )
  // Never publish a reclaim owner with incomplete identity; an unverifiable
  // reclaim owner could never be reclaimed itself. Reachable in practice only
  // when the current side already proved complete (state.stale requires it).
  if (!identityResolution.complete) {
    return false
  }
  const reclaimOwner = createReconciliationOwner(
    reconciliationReclaimRole,
    reclaimPath,
    identity.key,
    token,
    incarnation,
    identityResolution.identity,
  )
  let reclaimStats: BigIntStats
  try {
    reclaimStats = await createExclusiveReconciliationMetadata(
      identity,
      reclaimPath,
      reclaimOwner,
    )
  } catch (error) {
    if (isReconciliationCandidateCollisionError(error)) {
      return false
    }
    if (!(await reconciliationMetadataAlreadyExists(reclaimPath, error))) {
      throw error
    }
    await removeStaleReconciliationReclaim(identity, acquisitionDeadline.signal)
    return false
  }

  const ownsReclaim = () =>
    reconciliationMetadataIsOwnedBy(
      identity,
      reclaimPath,
      reconciliationReclaimRole,
      reclaimStats,
      token,
    )
  const inspectLock = () =>
    inspectReconciliationMetadata(
      identity,
      lockPath,
      reconciliationLockRole,
      acquisitionDeadline.signal,
    )
  try {
    if (!(await ownsReclaim())) {
      return false
    }
    const currentState = await inspectLock()
    if (
      !currentState?.stale ||
      !reconciliationMetadataStatesMatch(expectedState, currentState)
    ) {
      return false
    }
    if (!(await ownsReclaim())) {
      return false
    }
    const finalState = await inspectLock()
    if (
      !finalState?.stale ||
      !reconciliationMetadataStatesMatch(currentState, finalState)
    ) {
      return false
    }

    const retired = await retireReconciliationPathIfMatches(
      identity,
      lockPath,
      finalState.stats,
      async (retiredPath) =>
        (await readFile(retiredPath, 'utf8')) === finalState.ownerContent,
    )
    if (!retired) {
      return false
    }
    await removeReconciliationCandidateBestEffort(
      identity,
      reconciliationCandidatePath(lockPath, currentState.owner.token),
      currentState.stats,
    )
    return true
  } finally {
    try {
      if (await ownsReclaim()) {
        await retireOwnedReconciliationMetadata(
          identity,
          reclaimPath,
          reconciliationReclaimRole,
          reclaimStats,
          token,
        )
        await removeReconciliationCandidateBestEffort(
          identity,
          reconciliationCandidatePath(reclaimPath, token),
          reclaimStats,
        )
      }
    } catch (cleanupError) {
      if (!isReconciliationAnchorChangedError(cleanupError)) {
        debug.warn(
          `Failed to release filesystem reconciliation reclaim guard: ${errorMessage(cleanupError)}`,
        )
      }
    }
  }
}

function reconciliationExecutionIdentityUnavailableError(
  key: string,
  identity: ProcessExecutionIdentity,
) {
  return errnoError(
    `Filesystem reconciliation lock was not created for ${key}: the system did not provide a complete machine, boot-session, and process-namespace identity (missing: ${missingProcessExecutionIdentityComponents(identity)}), and an existing reconciliation lock cannot be evaluated without it. On Windows this means reg.exe or powershell.exe was blocked or too slow; retry the build or unblock those tools`,
    { code: 'EAGAIN' },
  )
}

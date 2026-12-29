import { readFile, readdir } from 'node:fs/promises'
import type { BigIntStats } from 'node:fs'
import { basename, dirname, extname, join } from 'node:path'
import { performance } from 'node:perf_hooks'

import {
  errnoError,
  errorMessage,
  pathExistsAsync,
  statIdentitiesMatch,
} from '../fs.js'
import { debug } from '../log.js'
import {
  assertReconciliationLockAcquisitionTimeRemaining,
  delayReconciliationLockRetry,
  delayReconciliationPoll,
  type ReconciliationLockDeadline,
  rejectOnReconciliationAbort,
} from './deadline.js'
import {
  assertReconciliationLockRootUnchanged,
  isReconciliationAnchorChangedError,
  isReconciliationPathCollisionError,
  reconciliationCandidateMarker,
  reconciliationCandidateName,
  reconciliationCandidatePath,
  type ReconciliationLockIdentity,
  reconciliationMetadataExtension,
  reconciliationPathCollisionError,
  reconciliationReclaimPath,
} from './lock-identity.js'
import {
  isReconciliationOwner,
  readReconciliationMetadata,
  reconciliationLockCleanupTimeout,
  type ReconciliationOwner,
  reconciliationReclaimRole,
  type ReconciliationRole,
  removeReconciliationCandidateBestEffort,
  removeReconciliationCandidateIfMatches,
  retireReconciliationPathIfMatches,
} from './lock-metadata.js'
import { isReconciliationLockToken } from './paths.js'
import {
  getCurrentProcessExecutionIdentity,
  observeProcessIncarnation,
  type ProcessExecutionIdentity,
  processExists,
  processIncarnationFormat,
} from './process-identity.js'

export interface ReconciliationMetadataState {
  owner: ReconciliationOwner
  ownerContent: string
  stats: BigIntStats
  stale: boolean
  unverifiableReason?: string
}

interface ProcessOwnerState {
  stale: boolean
  unverifiableReason?: string
}

export async function reconciliationMetadataIsOwnedBy(
  identity: ReconciliationLockIdentity,
  path: string,
  role: ReconciliationRole,
  expectedStats: BigIntStats,
  token: string,
) {
  try {
    const metadata = await readReconciliationMetadata(path, role.label)
    if (!statIdentitiesMatch(expectedStats, metadata.stats)) {
      return false
    }
    const owner: unknown = JSON.parse(metadata.content)
    return (
      isReconciliationOwner(owner, identity.key, path, role) &&
      owner.token === token
    )
  } catch (error) {
    if (
      (error as NodeJS.ErrnoException).code === 'ENOENT' ||
      error instanceof SyntaxError
    ) {
      return false
    }
    throw error
  }
}

export async function inspectReconciliationMetadata(
  identity: ReconciliationLockIdentity,
  path: string,
  role: ReconciliationRole,
  signal?: AbortSignal,
): Promise<ReconciliationMetadataState | undefined> {
  signal?.throwIfAborted()
  await assertReconciliationLockRootUnchanged(identity)
  let metadata: Awaited<ReturnType<typeof readReconciliationMetadata>>
  try {
    metadata = await readReconciliationMetadata(path, role.label)
  } catch (error) {
    const code = (error as NodeJS.ErrnoException).code
    if (code === 'ENOENT') {
      return
    }
    if (isReconciliationPathCollisionError(error)) {
      throw error
    }
    throw reconciliationPathCollisionError(
      path,
      `cannot be read as ${role.noun}: ${errorMessage(error)}`,
    )
  }

  let owner: unknown
  try {
    owner = JSON.parse(metadata.content)
  } catch {
    throw reconciliationPathCollisionError(
      path,
      `contains malformed ${role.noun}`,
    )
  }
  if (!isReconciliationOwner(owner, identity.key, path, role)) {
    throw reconciliationPathCollisionError(
      path,
      `contains unrecognized ${role.noun}`,
    )
  }
  const ownerState = await processOwnerState(owner, signal)
  return {
    owner,
    ownerContent: metadata.content,
    stats: metadata.stats,
    ...ownerState,
  }
}

export function reconciliationMetadataStatesMatch(
  expected: ReconciliationMetadataState,
  current: ReconciliationMetadataState,
) {
  return (
    statIdentitiesMatch(expected.stats, current.stats) &&
    expected.ownerContent === current.ownerContent
  )
}

export async function waitForUnverifiableReconciliationOwner(
  identity: ReconciliationLockIdentity,
  path: string,
  role: ReconciliationRole,
  expected: ReconciliationMetadataState,
  acquisitionDeadline: ReconciliationLockDeadline,
) {
  acquisitionDeadline.signal?.throwIfAborted()
  const timeout = Math.min(
    reconciliationLockCleanupTimeout,
    Math.max(0, acquisitionDeadline.expiresAt - performance.now()),
  )
  const expiresAt = performance.now() + timeout
  let current = expected
  while (performance.now() < expiresAt) {
    await delayReconciliationPoll(
      Math.max(0, Math.min(20, expiresAt - performance.now())),
      acquisitionDeadline.signal,
    )
    const observed = await inspectReconciliationMetadata(
      identity,
      path,
      role,
      acquisitionDeadline.signal,
    )
    if (
      !observed ||
      !reconciliationMetadataStatesMatch(expected, observed) ||
      !observed.unverifiableReason
    ) {
      return
    }
    current = observed
  }
  throw reconciliationOwnerCannotBeVerifiedError(
    path,
    current.owner,
    `${current.unverifiableReason}; it did not release the state within ${timeout}ms`,
  )
}

export async function waitForReconciliationReclaim(
  identity: ReconciliationLockIdentity,
  acquisitionDeadline: ReconciliationLockDeadline,
) {
  await assertReconciliationLockRootUnchanged(identity)
  const reclaimPath = reconciliationReclaimPath(identity)
  while (await pathExistsAsync(reclaimPath)) {
    assertReconciliationLockAcquisitionTimeRemaining(
      acquisitionDeadline,
      identity.key,
    )
    await assertReconciliationLockRootUnchanged(identity)
    const state = await inspectReconciliationMetadata(
      identity,
      reclaimPath,
      reconciliationReclaimRole,
      acquisitionDeadline.signal,
    )
    if (state?.unverifiableReason) {
      await waitForUnverifiableReconciliationOwner(
        identity,
        reclaimPath,
        reconciliationReclaimRole,
        state,
        acquisitionDeadline,
      )
      continue
    }
    await removeStaleReconciliationReclaim(identity, acquisitionDeadline.signal)
    if (await pathExistsAsync(reclaimPath)) {
      await delayReconciliationLockRetry(acquisitionDeadline, identity.key)
    }
  }
}

export async function removeStaleReconciliationReclaim(
  identity: ReconciliationLockIdentity,
  signal?: AbortSignal,
) {
  const reclaimPath = reconciliationReclaimPath(identity)
  const inspect = () =>
    inspectReconciliationMetadata(
      identity,
      reclaimPath,
      reconciliationReclaimRole,
      signal,
    )
  const expectedState = await inspect()
  if (expectedState?.unverifiableReason) {
    throw reconciliationOwnerCannotBeVerifiedError(
      reclaimPath,
      expectedState.owner,
      expectedState.unverifiableReason,
    )
  }
  if (!expectedState?.stale) {
    return false
  }

  const currentState = await inspect()
  if (currentState?.unverifiableReason) {
    throw reconciliationOwnerCannotBeVerifiedError(
      reclaimPath,
      currentState.owner,
      currentState.unverifiableReason,
    )
  }
  if (
    !currentState?.stale ||
    !reconciliationMetadataStatesMatch(expectedState, currentState)
  ) {
    return false
  }

  const retired = await retireReconciliationPathIfMatches(
    identity,
    reclaimPath,
    currentState.stats,
    async (retiredPath) =>
      (await readFile(retiredPath, 'utf8')) === currentState.ownerContent,
  )
  if (!retired) {
    return false
  }
  try {
    await removeReconciliationCandidateIfMatches(
      identity,
      reconciliationCandidatePath(reclaimPath, currentState.owner.token),
      currentState.stats,
    )
  } catch (cleanupError) {
    if (!isReconciliationAnchorChangedError(cleanupError)) {
      debug.warn(
        `Failed to remove stale filesystem reconciliation reclaim state: ${errorMessage(cleanupError)}`,
      )
    }
  }
  return true
}

export async function removeStaleReconciliationCandidates(
  identity: ReconciliationLockIdentity,
  path: string,
  role: ReconciliationRole,
  signal?: AbortSignal,
) {
  signal?.throwIfAborted()
  await assertReconciliationLockRootUnchanged(identity)
  const prefix = `${basename(path, extname(path))}${reconciliationCandidateMarker}`
  const names = await readdir(identity.lockRootPath)
  for (const name of names) {
    signal?.throwIfAborted()
    if (
      !name.startsWith(prefix) ||
      !name.endsWith(reconciliationMetadataExtension)
    ) {
      continue
    }
    const token = name.slice(
      prefix.length,
      -reconciliationMetadataExtension.length,
    )
    if (
      !isReconciliationLockToken(token) ||
      name !== reconciliationCandidateName(path, token)
    ) {
      continue
    }
    const candidatePath = join(identity.lockRootPath, name)
    const expectedState = await inspectReconciliationCandidate(
      identity,
      path,
      candidatePath,
      role,
      signal,
    )
    if (!expectedState?.stale) {
      continue
    }
    const currentState = await inspectReconciliationCandidate(
      identity,
      path,
      candidatePath,
      role,
      signal,
    )
    if (
      !currentState?.stale ||
      !reconciliationMetadataStatesMatch(expectedState, currentState)
    ) {
      continue
    }
    await removeReconciliationCandidateBestEffort(
      identity,
      candidatePath,
      currentState.stats,
    )
  }
}

async function inspectReconciliationCandidate(
  identity: ReconciliationLockIdentity,
  path: string,
  candidatePath: string,
  role: ReconciliationRole,
  signal?: AbortSignal,
): Promise<ReconciliationMetadataState | undefined> {
  signal?.throwIfAborted()
  await assertReconciliationLockRootUnchanged(identity)
  let metadata: Awaited<ReturnType<typeof readReconciliationMetadata>>
  try {
    metadata = await readReconciliationMetadata(
      candidatePath,
      'publication-candidate',
    )
  } catch {
    return
  }

  let owner: unknown
  try {
    owner = JSON.parse(metadata.content)
  } catch {
    return
  }
  if (
    !isReconciliationOwner(owner, identity.key, path, role) ||
    owner.candidate !== basename(candidatePath)
  ) {
    return
  }
  const ownerState = await processOwnerState(owner, signal)
  return {
    owner,
    ownerContent: metadata.content,
    ...ownerState,
    stats: metadata.stats,
  }
}

function reconciliationOwnerCannotBeVerifiedError(
  path: string,
  owner: ReconciliationOwner,
  reason: string,
) {
  const candidatePath = join(dirname(path), owner.candidate)
  return errnoError(
    `Filesystem reconciliation state at ${path} cannot be safely reclaimed: ${reason}. Verify on the owner system that PID ${owner.pid} no longer uses this filesystem, then manually remove ${path} and, if it still exists, ${candidatePath}`,
    { code: 'ENOTRECOVERABLE', path },
  )
}

// Reclamation is permitted only when execution identities are comparable and
// prove a prior boot, a dead PID, or PID reuse. Legacy, foreign-machine, and
// foreign-namespace states require explicit operator verification instead of a
// local PID guess that can destroy a live shared-volume owner's lock.
async function processOwnerState(
  owner: ReconciliationOwner,
  signal?: AbortSignal,
): Promise<ProcessOwnerState> {
  if (
    typeof owner.machine !== 'string' ||
    typeof owner.boot !== 'string' ||
    typeof owner.namespace !== 'string'
  ) {
    return {
      stale: false,
      unverifiableReason:
        'the owner predates complete machine, boot-session, and process-namespace identity metadata',
    }
  }
  signal?.throwIfAborted()
  const current = await rejectOnReconciliationAbort(
    getCurrentProcessExecutionIdentity(),
    signal,
  )
  if (
    current.machine === null ||
    current.boot === null ||
    current.namespace === null
  ) {
    return {
      stale: false,
      unverifiableReason:
        'the current system cannot determine a complete machine, boot-session, and process-namespace identity',
    }
  }
  if (current.machine !== owner.machine) {
    return {
      stale: false,
      unverifiableReason: `the owner machine identity (${owner.machine}) differs from this machine (${current.machine}), so this may be a live owner on a shared volume`,
    }
  }
  if (!processBootIdentitiesMatch(current, owner)) {
    return { stale: true }
  }
  if (current.namespace !== owner.namespace) {
    return {
      stale: false,
      unverifiableReason: `the owner process namespace (${owner.namespace}) differs from this process namespace (${current.namespace}), so local PID checks are not authoritative`,
    }
  }
  if (!processExists(owner.pid)) {
    return { stale: true }
  }
  if (owner.incarnation === undefined) {
    return {
      stale: false,
      unverifiableReason:
        'the live owner has no process-incarnation identity, so PID reuse cannot be ruled out',
    }
  }
  // A null observation means this platform could not capture an incarnation.
  // Unknown newer formats remain live and block normally; only comparable
  // identities can prove that a PID was reused.
  if (owner.incarnation === null) {
    return { stale: false }
  }
  const expectedFormat = processIncarnationFormat(owner.incarnation)
  if (expectedFormat === undefined) {
    return { stale: false }
  }
  signal?.throwIfAborted()
  const observedIncarnation = await rejectOnReconciliationAbort(
    observeProcessIncarnation(owner.pid, owner.incarnation),
    signal,
  )
  return {
    stale:
      observedIncarnation !== null &&
      processIncarnationFormat(observedIncarnation) === expectedFormat &&
      observedIncarnation !== owner.incarnation,
  }
}

function processBootIdentitiesMatch(
  current: ProcessExecutionIdentity,
  owner: ReconciliationOwner,
) {
  if (
    typeof current.bootSession === 'string' &&
    typeof owner.bootSession === 'string'
  ) {
    return current.bootSession === owner.bootSession
  }
  if (current.boot === owner.boot) {
    return true
  }
  if (process.platform !== 'darwin') {
    return false
  }
  const currentBoots = new Set(
    [current.boot, current.bootSession].filter(
      (value): value is string => typeof value === 'string',
    ),
  )
  return [owner.boot, owner.bootSession].some(
    (value) => typeof value === 'string' && currentBoots.has(value),
  )
}

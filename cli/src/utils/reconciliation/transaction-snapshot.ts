import { mkdir, rename, link, open, type FileHandle } from 'node:fs/promises'
import { constants, type BigIntStats } from 'node:fs'
import { createHash } from 'node:crypto'
import { dirname } from 'node:path'

import {
  atomicTemporaryPath,
  lstatIfExists,
  statIdentitiesMatch,
  syncDirectory,
  unlinkFileIfExists,
} from '../fs.js'
import { debug } from '../log.js'
import {
  fileSystemTransactionConflictError,
  type FileSystemTransactionFileIdentity,
  fileSystemTransactionFileState,
  type FileSystemTransactionJournalFileState,
  fileSystemTransactionModesMatch,
  fileSystemTransactionOperationError,
} from './transaction-file-state.js'

/**
 * True when the file currently at a failed snapshot's destination pathname is
 * the exact inode this transaction created with `open(..., 'wx')`, so the
 * cleanup guard may safely unlink it. Compares the decimal strings of a bigint
 * stat, see statIdentitiesMatch.
 */
export function snapshotLeftoverIsTransactionOwned(
  currentStats: BigIntStats | undefined,
  identity: FileSystemTransactionFileIdentity,
): boolean {
  return (
    currentStats?.isFile() === true &&
    String(currentStats.dev) === identity.dev &&
    String(currentStats.ino) === identity.ino
  )
}

/**
 * How the failed-snapshot cleanup must treat the leftover at the destination
 * pathname:
 *
 * - `'unlink'`: the fstat failed, so there is no identity to check. The
 *   pathname is transaction-owned and unpredictable: unlink it best-effort.
 * - `'preserve'`: the created entry was not a regular file, so no identity was
 *   captured and ownership cannot be proven. Never destroy such an entry; leave
 *   it for the sibling scavenger.
 * - `'verify-identity'`: the identity is known, see
 *   retireFailedSnapshotLeftover.
 */
export function failedSnapshotLeftoverCleanupAction(
  destinationStats: BigIntStats | undefined,
  destinationIdentity: FileSystemTransactionFileIdentity | undefined,
): 'unlink' | 'preserve' | 'verify-identity' {
  if (destinationStats === undefined) {
    return 'unlink'
  }
  if (destinationIdentity === undefined) {
    return 'preserve'
  }
  return 'verify-identity'
}

/**
 * Removes the leftover at a failed snapshot's destination pathname only when it
 * is still the exact inode this transaction created. Checking the pathname and
 * then unlinking it would delete a successor swapped in between the two calls,
 * so the leftover is first renamed to a unique sibling name, and deleted only
 * when the renamed entry has the recorded identity. Any other entry is
 * hard-linked back to the destination or, when an even newer successor already
 * occupies that, preserved at the retired name (mirroring
 * restoreUnexpectedFileSystemTransactionRetirement).
 *
 * Returns `'removed'` (owned inode deleted), `'missing'` (nothing at the
 * pathname), `'kept'` (a non-owned successor is at the destination), or
 * `'preserved'` (a non-owned successor remains at the returned retired path).
 *
 * `onBeforeRetire` is a test seam that runs after the ownership pre-check and
 * before the retirement rename, the window that renaming first closes.
 */
export async function retireFailedSnapshotLeftover(
  destination: string,
  identity: FileSystemTransactionFileIdentity,
  onBeforeRetire?: () => Promise<void>,
): Promise<
  | { outcome: 'removed' | 'missing' | 'kept' }
  | { outcome: 'preserved'; retiredPath: string }
> {
  const currentStats = await lstatIfExists(destination, { bigint: true })
  if (currentStats === undefined) {
    return { outcome: 'missing' }
  }
  if (!snapshotLeftoverIsTransactionOwned(currentStats, identity)) {
    return { outcome: 'kept' }
  }
  await onBeforeRetire?.()

  const retiredPath = atomicTemporaryPath(destination)
  try {
    await rename(destination, retiredPath)
  } catch (error) {
    if ((error as NodeJS.ErrnoException).code === 'ENOENT') {
      return { outcome: 'missing' }
    }
    throw error
  }

  const retiredStats = await lstatIfExists(retiredPath, { bigint: true })
  if (snapshotLeftoverIsTransactionOwned(retiredStats, identity)) {
    // The unique retired name is process-private, so this unlink cannot race
    // with another writer: it deletes exactly the inode revalidated above.
    await unlinkFileIfExists(retiredPath)
    return { outcome: 'removed' }
  }

  // A successor was swapped onto the pathname between the pre-check and the
  // rename. It was never ours to delete: put it back without clobbering an
  // even newer occupant of the destination.
  try {
    await link(retiredPath, destination)
  } catch (error) {
    if ((error as NodeJS.ErrnoException).code !== 'EEXIST') {
      throw fileSystemTransactionOperationError(
        `Failed to restore a non-owned leftover from ${retiredPath} to ${destination}`,
        error,
      )
    }
    debug.warn(
      `A non-owned leftover of a failed transaction snapshot was preserved at ${retiredPath} because a successor already occupies ${destination}`,
    )
    return { outcome: 'preserved', retiredPath }
  }
  await unlinkFileIfExists(retiredPath)
  return { outcome: 'kept' }
}

interface FileSystemTransactionSourceDrift {
  /**
   * Differences that make the copy an unfaithful image of the opened file, or
   * that mean the path no longer names it. Always fatal.
   */
  hard: string[]
  /**
   * Differences a re-copy can settle: an inode attribute re-stamp on an
   * otherwise identical file, or content that has not stopped moving yet.
   * Retryable.
   */
  soft: string[]
}

/**
 * Compare the source as it was before the copy against the pinned descriptor
 * and the path after it, and name every field that moved, so the message alone
 * is enough to diagnose a failure on a platform the author cannot reach.
 */
function describeFileSystemTransactionSourceDrift(
  before: BigIntStats,
  after: BigIntStats,
  bytesRead: number,
  pathStats: BigIntStats | undefined,
): FileSystemTransactionSourceDrift {
  const hard: string[] = []
  const soft: string[] = []
  const note = (
    into: string[],
    field: string,
    beforeValue: bigint,
    afterValue: bigint,
  ) => {
    if (beforeValue !== afterValue) {
      into.push(`${field} ${beforeValue} -> ${afterValue}`)
    }
  }
  note(hard, 'dev', before.dev, after.dev)
  note(hard, 'ino', before.ino, after.ino)
  note(hard, 'size', before.size, after.size)
  if (after.size !== BigInt(bytesRead)) {
    hard.push(`bytesRead ${bytesRead} != size ${after.size}`)
  }
  note(soft, 'mode', before.mode, after.mode)
  note(soft, 'mtimeNs', before.mtimeNs, after.mtimeNs)
  note(soft, 'ctimeNs', before.ctimeNs, after.ctimeNs)
  if (pathStats === undefined) {
    hard.push('path identity vanished')
  } else if (!pathStats.isFile()) {
    hard.push('path identity is no longer a regular file')
  } else if (!statIdentitiesMatch(before, pathStats)) {
    hard.push(
      `path identity ${before.dev}/${before.ino} -> ${pathStats.dev}/${pathStats.ino}`,
    )
  }
  return { hard, soft }
}

/**
 * How many times a snapshot re-copies a source that moved underneath it before
 * giving up. See the drift classification comment inside
 * {@link snapshotFileSystemTransactionInput}.
 */
const fileSystemTransactionSnapshotAttempts = 3

/**
 * Exported for unit tests; not part of the supported `@napi-rs/cli` surface.
 *
 * @param onAfterCopy test seam invoked with the 1-based attempt number after
 * each copy pass and before the post-copy re-verification, so a test can mutate
 * the source deterministically instead of racing a timer against the copy.
 */
export async function snapshotFileSystemTransactionInput(
  source: string,
  destination: string,
  mode?: number,
  expectedStats?: BigIntStats,
  destinationMode = 0o400,
  createDestinationParent = true,
  assertDestinationParentUnchanged?: () => Promise<void>,
  recordDestinationIdentity?: (
    identity: FileSystemTransactionFileIdentity,
  ) => Promise<void>,
  onAfterCopy?: (attempt: number) => Promise<void>,
): Promise<FileSystemTransactionJournalFileState> {
  // All stats in this flow are bigint, see statIdentitiesMatch.
  const initialPathStats = await lstatIfExists(source, { bigint: true })
  if (!initialPathStats?.isFile()) {
    throw new Error(
      `Filesystem transaction source is not a regular file: ${source}`,
    )
  }
  if (expectedStats && !statIdentitiesMatch(expectedStats, initialPathStats)) {
    throw fileSystemTransactionConflictError(
      source,
      'changed before it could be snapshotted',
    )
  }
  let sourceHandle
  try {
    sourceHandle = await open(
      source,
      constants.O_RDONLY | (constants.O_NOFOLLOW ?? 0),
    )
  } catch (error) {
    throw fileSystemTransactionOperationError(
      `Failed to open transaction source ${source}`,
      error,
    )
  }
  try {
    const sourceStats = await sourceHandle.stat({ bigint: true })
    if (
      !sourceStats.isFile() ||
      !statIdentitiesMatch(initialPathStats, sourceStats)
    ) {
      throw new Error(
        `Filesystem transaction source changed while it was opened: ${source}`,
      )
    }
    // `open` pins whatever inode is at the path *now*; a successor swapped into
    // the pre-open window must be raised as a conflict instead of being
    // snapshotted and recorded as the original.
    if (expectedStats && !statIdentitiesMatch(expectedStats, sourceStats)) {
      throw fileSystemTransactionConflictError(
        source,
        'changed before it could be snapshotted',
      )
    }
    if (createDestinationParent) {
      await mkdir(dirname(destination), { recursive: true })
    }
    await assertDestinationParentUnchanged?.()
    let destinationHandle
    try {
      destinationHandle = await open(destination, 'wx', 0o600)
    } catch (error) {
      throw fileSystemTransactionOperationError(
        `Failed to create transaction snapshot ${destination}`,
        error,
      )
    }
    let destinationStats: BigIntStats | undefined
    let destinationIdentity: FileSystemTransactionFileIdentity | undefined
    let committed = false
    try {
      destinationStats = await destinationHandle.stat({ bigint: true })
      if (!destinationStats.isFile()) {
        throw new Error(
          `Filesystem transaction snapshot is not a regular file: ${destination}`,
        )
      }
      // The open descriptor pins the transaction-owned inode, so this identity
      // is authoritative for the recorded journal entry and for the
      // failed-snapshot cleanup.
      destinationIdentity = {
        dev: String(destinationStats.dev),
        ino: String(destinationStats.ino),
      }
      await assertDestinationParentUnchanged?.()
      if (recordDestinationIdentity) {
        const destinationPathStats = await lstatIfExists(destination, {
          bigint: true,
        })
        if (
          destinationPathStats?.isFile() !== true ||
          !statIdentitiesMatch(destinationStats, destinationPathStats)
        ) {
          throw new Error(
            `Filesystem transaction snapshot path changed before its identity was recorded: ${destination}`,
          )
        }
        await recordDestinationIdentity(destinationIdentity)
      }
      const buffer = Buffer.allocUnsafe(64 * 1024)
      // A snapshot must record a *consistent* copy, so the source is compared
      // after each copy with the stats taken before it. Hard drift (dev, ino,
      // size, bytes read, path identity) means that the copy is not a faithful
      // image of the opened file, or that the path no longer names it: fail.
      // Soft drift (mode, mtimeNs, ctimeNs) is a metadata re-stamp, which a
      // kernel, a permission normalization or a stray `utimes` routinely does
      // to a file this process has just written: copy again.
      //
      // A retry must also reproduce the hash of the attempt before it. An
      // in-place rewrite of the same length within one tick of the filesystem
      // clock moves none of these fields, so a copy that mixes two versions
      // would look settled, and nothing downstream reads the source again to
      // notice. A hash that keeps moving is named as `contentHash` drift.
      //
      // The source descriptor is deliberately *not* re-opened between attempts:
      // it pins the inode validated on the way in, so a retry can never adopt a
      // successor swapped into the path.
      let baselineStats = sourceStats
      let sourceHash = ''
      let previousHash: string | undefined
      let position = 0
      let drift: FileSystemTransactionSourceDrift | undefined
      for (
        let attempt = 1;
        attempt <= fileSystemTransactionSnapshotAttempts;
        attempt++
      ) {
        if (attempt > 1) {
          // Discard the previous attempt's bytes. The destination inode is
          // transaction-owned and unpublished, and its identity — already
          // recorded above — is unaffected by a truncate.
          await destinationHandle.truncate(0)
        }
        const hash = createHash('sha256')
        position = 0
        while (true) {
          const { bytesRead } = await sourceHandle.read(
            buffer,
            0,
            buffer.length,
            position,
          )
          if (bytesRead === 0) {
            break
          }
          hash.update(buffer.subarray(0, bytesRead))
          let written = 0
          while (written < bytesRead) {
            const result = await destinationHandle.write(
              buffer,
              written,
              bytesRead - written,
              position + written,
            )
            written += result.bytesWritten
          }
          position += bytesRead
        }
        sourceHash = hash.digest('hex')
        await onAfterCopy?.(attempt)
        const [finalSourceStats, finalPathStats] = await Promise.all([
          sourceHandle.stat({ bigint: true }),
          lstatIfExists(source, { bigint: true }),
        ])
        drift = describeFileSystemTransactionSourceDrift(
          baselineStats,
          finalSourceStats,
          position,
          finalPathStats,
        )
        // Rebase on what was just observed either way: on success it is the
        // settled metadata the journal should record, and on soft drift it is
        // the baseline the next attempt has to hold still against.
        baselineStats = finalSourceStats
        if (previousHash !== undefined && previousHash !== sourceHash) {
          drift.soft.push(`contentHash ${previousHash} -> ${sourceHash}`)
        }
        previousHash = sourceHash
        if (drift.hard.length > 0 || drift.soft.length === 0) {
          break
        }
      }
      if (drift && (drift.hard.length > 0 || drift.soft.length > 0)) {
        const reasons = [...drift.hard, ...drift.soft]
        if (drift.hard.length === 0) {
          reasons.push(
            `still drifting after ${fileSystemTransactionSnapshotAttempts} snapshot attempts`,
          )
        }
        throw new Error(
          `Filesystem transaction source changed while it was snapshotted: ${source} (${reasons.join('; ')})`,
        )
      }
      const finalMode = mode ?? Number(baselineStats.mode & 0o7777n)
      await applyFileSystemTransactionMode(destinationHandle, destinationMode)
      await destinationHandle.sync()
      const finalDestinationStats = await destinationHandle.stat({
        bigint: true,
      })
      if (
        !finalDestinationStats.isFile() ||
        !statIdentitiesMatch(destinationStats, finalDestinationStats)
      ) {
        throw new Error(
          `Filesystem transaction snapshot changed while it was written: ${destination}`,
        )
      }
      await assertDestinationParentUnchanged?.()
      const finalDestinationPathStats = await lstatIfExists(destination, {
        bigint: true,
      })
      if (
        finalDestinationPathStats?.isFile() !== true ||
        !statIdentitiesMatch(destinationStats, finalDestinationPathStats)
      ) {
        throw new Error(
          `Filesystem transaction snapshot path changed while it was written: ${destination}`,
        )
      }
      await destinationHandle.close()
      await syncDirectory(dirname(destination))
      committed = true
      const sourceIdentityStats = await sourceHandle.stat({ bigint: true })
      return {
        dev: String(sourceIdentityStats.dev),
        hash: sourceHash,
        ino: String(sourceIdentityStats.ino),
        mode: finalMode,
      }
    } finally {
      await destinationHandle.close().catch(() => {})
      if (!committed) {
        const cleanup = failedSnapshotLeftoverCleanupAction(
          destinationStats,
          destinationIdentity,
        )
        if (cleanup === 'unlink') {
          // open('wx') created this unpredictable transaction-owned pathname.
          // There is no inode identity after a failed first fstat, so close the
          // handle first and make the best cleanup Node's pathname API permits.
          await unlinkFileIfExists(destination)
        } else if (
          cleanup === 'verify-identity' &&
          destinationIdentity !== undefined
        ) {
          await retireFailedSnapshotLeftover(destination, destinationIdentity)
        }
        // cleanup === 'preserve': the created entry was not a regular file. It
        // is left for the sibling scavenger.
      }
    }
  } finally {
    await sourceHandle.close()
  }
}

async function applyFileSystemTransactionMode(
  handle: FileHandle,
  mode: number,
) {
  // Node exposes only the owner write bit on Windows. Preserve that meaningful
  // read-only/writable distinction instead of silently ignoring requested mode.
  await handle.chmod(
    process.platform === 'win32' ? (mode & 0o200 ? 0o600 : 0o400) : mode,
  )
}

export async function prepareFileSystemTransactionReplacement(
  source: string,
  prepared: string,
  expected: FileSystemTransactionJournalFileState,
  assertParentUnchanged: () => Promise<void>,
  recordPreparedIdentity: (
    identity: FileSystemTransactionFileIdentity,
  ) => Promise<void>,
): Promise<FileSystemTransactionJournalFileState> {
  await assertParentUnchanged()
  const sourceState = await snapshotFileSystemTransactionInput(
    source,
    prepared,
    expected.mode,
    undefined,
    expected.mode,
    false,
    assertParentUnchanged,
    recordPreparedIdentity,
  )
  if (
    sourceState.hash !== expected.hash ||
    !fileSystemTransactionModesMatch(sourceState.mode, expected.mode)
  ) {
    throw new Error(
      `Filesystem transaction input changed before replacement preparation: ${source}`,
    )
  }
  await assertParentUnchanged()
  const state = await fileSystemTransactionFileState(prepared)
  if (
    state.hash !== expected.hash ||
    !fileSystemTransactionModesMatch(state.mode, expected.mode)
  ) {
    throw new Error(
      `Filesystem transaction replacement changed while it was prepared: ${prepared}`,
    )
  }
  return state
}

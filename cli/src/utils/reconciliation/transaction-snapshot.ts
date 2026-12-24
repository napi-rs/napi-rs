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
 * cleanup guard may safely unlink it. Identity is compared on the exact decimal
 * strings captured from a bigint stat, never the lossy Number dev/ino fields:
 * on Windows two distinct NTFS inodes past 2 ** 53 collapse onto a single JS
 * double, so a Number match would let the guard delete a successor file that
 * replaced our pathname and that the transaction never owned.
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
 * Decides how the failed-snapshot cleanup `finally` must treat the leftover at a
 * transaction-owned destination pathname, from the two identity observations
 * captured on the exclusively created ('wx') handle:
 *
 * - `'unlink'` — the first fstat never succeeded (`destinationStats` undefined),
 *   so no inode identity exists at all; the pathname is transaction-owned and
 *   unpredictable, so best-effort unlink it.
 * - `'preserve'` — the fstat succeeded but no identity was captured (the created
 *   entry was not a regular file), so the leftover's ownership cannot be
 *   proven. Never destroy an entry we cannot prove we created; leave it for the
 *   sibling scavenger. Without this fail-closed case the cleanup would
 *   unconditionally unlink a possibly non-owned successor.
 * - `'verify-identity'` — both observations exist, so the caller retires the
 *   pathname by rename, revalidates the retired entry against the recorded
 *   identity, and deletes only a revalidated match
 *   (see retireFailedSnapshotLeftover).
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
 * is still the exact inode this transaction created, without the
 * check-then-unlink pathname race: a successor swapped in between an lstat and
 * an unlink of the same pathname would be deleted even though the transaction
 * never owned it. Instead the leftover is first retired to a unique sibling
 * name with an atomic rename, the retired entry is revalidated against the
 * recorded 64-bit identity, and only a revalidated match is deleted. A
 * mismatched (non-owned) entry is hard-linked back to the destination pathname
 * — or, when the pathname was already reoccupied by an even newer successor,
 * preserved at the retired name (mirroring
 * restoreUnexpectedFileSystemTransactionRetirement).
 *
 * Returns what happened to the leftover: `'removed'` (owned inode deleted),
 * `'missing'` (nothing at the pathname), `'kept'` (a non-owned successor was
 * left at — or restored to — the destination), or `'preserved'` (a non-owned
 * successor could not be restored and remains at the returned retired path).
 *
 * `onBeforeRetire` is a deterministic test seam invoked after the ownership
 * pre-check and before the retirement rename — the window the retire pattern
 * exists to close.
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
 * and the path after it, and name every field that moved.
 *
 * One message used to stand for eight independent conditions, which made a
 * failure from a platform the author cannot reach (a FreeBSD CI VM, say)
 * impossible to diagnose: a truncated read, a chmod, a timestamp re-stamp and a
 * replaced path all read identically.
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
  // All stats in this flow are bigint so every path-vs-handle continuity check
  // below compares exact 64-bit identity, never the lossy Number dev/ino: a
  // Number-colliding external replacement (two distinct inodes past 2 ** 53
  // sharing one double) must be detected as a conflict rather than silently
  // adopted and snapshotted as if it were the expected file.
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
    // snapshotted and recorded as the original. `sourceStats` is the pinned
    // descriptor's exact 64-bit identity, so this gate cannot be defeated by a
    // Number-colliding successor (two distinct inodes past 2 ** 53 share one JS
    // double).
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
      // The exact 64-bit identity of the transaction-owned inode, captured from
      // the open handle. The open descriptor pins the inode, so this is the
      // authoritative identity both for the recorded journal entry and for the
      // failed-snapshot cleanup guard that must not unlink a colliding successor.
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
      // A snapshot's job is to record a *consistent* copy, so the source is
      // re-verified after the copy against the stats taken before it. Drift
      // splits in two:
      //
      //   hard — dev, ino, size, bytes-read, path identity. The copy is not a
      //     faithful image of the file that was opened, or the path no longer
      //     names it. Never tolerated.
      //   soft — mode, mtimeNs, ctimeNs on an otherwise identical inode. This
      //     is a metadata re-stamp: a kernel, a permission normalization or a
      //     stray `utimes` moves these without touching a byte, and it is a
      //     routine thing to happen to a file this process itself just wrote
      //     into its own staging directory. Failing a release build over it is
      //     wrong — the recorded sha256 plus dev/ino/size already guarantee the
      //     content — so redo the snapshot instead.
      //
      // Metadata alone cannot decide that, though, so a retry also has to
      // reproduce the bytes. Each attempt rebases the baseline on what it just
      // observed, and a timestamp only moves as far as its filesystem can
      // express: where the clock is coarse, or where several writes land in one
      // tick, a writer that rewrites the file in place at the same length moves
      // no field this function compares. Metadata would read as settled while
      // the copy mixed two versions of the file, and the hash of that mixture
      // would be recorded as the authoritative one — nothing downstream ever
      // reads the source again to notice. So an attempt that follows drift is
      // accepted only when it hashes to exactly what the attempt before it
      // hashed to: two passes in a row agreeing on the content is the evidence
      // the source is settled. A hash that keeps moving is named as
      // `contentHash` drift and spends the attempt bound like any other.
      //
      // The source descriptor is deliberately *not* re-opened between attempts
      // — it pins the inode validated on the way in, so a retry can never adopt
      // a successor swapped into the path.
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
          // Delete the leftover only when it is still the exact inode this
          // transaction created. The retire-by-rename pattern (unique-name
          // rename, then revalidation of the retired inode, then unlink of the
          // process-private retired name) closes the between-syscall pathname
          // window an identity-check-then-unlink would leave open, and the
          // identity match is on decimal-string dev/ino (see
          // snapshotLeftoverIsTransactionOwned), never lossy Number fields, so
          // a Number-colliding successor past 2 ** 53 is restored or
          // preserved, not destroyed.
          await retireFailedSnapshotLeftover(destination, destinationIdentity)
        }
        // cleanup === 'preserve': the first fstat succeeded but the bigint
        // identity fstat failed, so ownership cannot be proven — leave the
        // leftover for the sibling scavenger rather than delete a possibly
        // non-owned file.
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

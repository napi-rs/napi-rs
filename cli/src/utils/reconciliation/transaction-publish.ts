import { rename, link } from 'node:fs/promises'
import { dirname } from 'node:path'

import { lstatIfExists, syncDirectory } from '../fs.js'
import {
  assertFileSystemTransactionPathMatches,
  fileSystemTransactionConflictError,
  fileSystemTransactionFileStateIfExists,
  fileSystemTransactionFileStatesExactlyMatch,
  type FileSystemTransactionJournalFileState,
  fileSystemTransactionOperationError,
  openFileSystemTransactionIdentity,
} from './transaction-file-state.js'
import {
  assertTransactionParentUnchanged,
  type TransactionParentIdentity,
} from './transaction-paths.js'

async function restoreUnexpectedFileSystemTransactionRetirement(
  retired: string,
  destination: string,
  assertParentUnchanged: () => Promise<void>,
) {
  await assertParentUnchanged()
  try {
    await link(retired, destination)
    await syncDirectory(dirname(destination))
    return true
  } catch (error) {
    if ((error as NodeJS.ErrnoException).code === 'EEXIST') {
      return false
    }
    throw fileSystemTransactionOperationError(
      `Failed to restore unexpected transaction entry from ${retired} to ${destination}`,
      error,
    )
  }
}

export async function retireExactFileSystemTransactionPath(
  path: string,
  expected: FileSystemTransactionJournalFileState | undefined,
  retired: string,
  stage: string,
  assertParentUnchanged: () => Promise<void>,
) {
  await assertParentUnchanged()
  await assertFileSystemTransactionPathMatches(path, expected, stage)
  if (expected === undefined) {
    return
  }
  if ((await lstatIfExists(retired)) !== undefined) {
    throw fileSystemTransactionConflictError(
      retired,
      `the retirement path was occupied ${stage}`,
    )
  }

  const identity = await openFileSystemTransactionIdentity(path)
  if (!fileSystemTransactionFileStatesExactlyMatch(identity.state, expected)) {
    await identity.handle.close()
    throw fileSystemTransactionConflictError(path, stage)
  }
  try {
    await assertParentUnchanged()
    await assertFileSystemTransactionPathMatches(path, expected, stage)
    if ((await lstatIfExists(retired)) !== undefined) {
      throw fileSystemTransactionConflictError(
        retired,
        `the retirement path was occupied ${stage}`,
      )
    }

    // Node has no renameat2(RENAME_NOREPLACE) or directory-handle-relative
    // mutation. The random predeclared retirement pathname and the post-rename
    // inode check contain every race except this irreducible pathname interval.
    await rename(path, retired)
    await assertParentUnchanged()
    const retiredState = await fileSystemTransactionFileStateIfExists(retired)
    if (
      !fileSystemTransactionFileStatesExactlyMatch(retiredState, identity.state)
    ) {
      const restored = await restoreUnexpectedFileSystemTransactionRetirement(
        retired,
        path,
        assertParentUnchanged,
      )
      throw fileSystemTransactionConflictError(
        path,
        restored
          ? `${stage}; an unexpected entry was retired and restored`
          : `${stage}; an unexpected entry was preserved at ${retired} because a successor already occupies the destination`,
      )
    }
    await syncDirectory(dirname(path))
  } finally {
    await identity.handle.close()
  }
}

async function publishPreparedFileSystemTransactionReplacement(
  destination: string,
  expectedDestination: FileSystemTransactionJournalFileState | undefined,
  prepared: string,
  expectedPrepared: FileSystemTransactionJournalFileState,
  retired: string,
  assertParentUnchanged: () => Promise<void>,
) {
  if (expectedDestination !== undefined) {
    await retireExactFileSystemTransactionPath(
      destination,
      expectedDestination,
      retired,
      'before replacement',
      assertParentUnchanged,
    )
  } else {
    await assertParentUnchanged()
    await assertFileSystemTransactionPathMatches(
      destination,
      undefined,
      'the destination changed before publication',
    )
  }

  const identity = await openFileSystemTransactionIdentity(prepared)
  if (
    !fileSystemTransactionFileStatesExactlyMatch(
      identity.state,
      expectedPrepared,
    )
  ) {
    await identity.handle.close()
    throw fileSystemTransactionConflictError(
      prepared,
      'the transaction-owned prepared replacement changed before publication',
    )
  }
  try {
    await assertParentUnchanged()
    try {
      // link() is the no-replace publication primitive available in Node. The
      // prepared pathname remains as an identity anchor until the transaction
      // has committed or rolled back, preventing inode-number ABA.
      await link(prepared, destination)
    } catch (error) {
      if ((error as NodeJS.ErrnoException).code === 'EEXIST') {
        throw fileSystemTransactionConflictError(
          destination,
          'a successor appeared before transaction publication',
          error,
        )
      }
      throw fileSystemTransactionOperationError(
        `Failed to publish transaction replacement at ${destination}`,
        error,
      )
    }
    await assertParentUnchanged()
    await syncDirectory(dirname(destination))
    await assertFileSystemTransactionPathMatches(
      destination,
      identity.state,
      'the published destination does not contain the transaction output',
    )
  } finally {
    await identity.handle.close()
  }
}

export async function commitFileSystemTransactionReplacement(
  root: string,
  destination: string,
  parentIdentities: Map<string, TransactionParentIdentity>,
  expectedDestination: FileSystemTransactionJournalFileState | undefined,
  prepared: string,
  expectedPrepared: FileSystemTransactionJournalFileState,
  retired: string,
) {
  await publishPreparedFileSystemTransactionReplacement(
    destination,
    expectedDestination,
    prepared,
    expectedPrepared,
    retired,
    () => assertTransactionParentUnchanged(root, destination, parentIdentities),
  )
}

export async function removeFileSystemTransactionPath(
  root: string,
  path: string,
  parentIdentities: Map<string, TransactionParentIdentity>,
  expected: FileSystemTransactionJournalFileState | undefined,
  retired: string,
  stage: string,
) {
  await retireExactFileSystemTransactionPath(
    path,
    expected,
    retired,
    stage,
    () => assertTransactionParentUnchanged(root, path, parentIdentities),
  )
}

export async function publishFileSystemTransactionIdentityAnchor(
  source: string,
  destination: string,
  expected: FileSystemTransactionJournalFileState,
  assertParentUnchanged: () => Promise<void>,
) {
  const identity = await openFileSystemTransactionIdentity(source)
  if (!fileSystemTransactionFileStatesExactlyMatch(identity.state, expected)) {
    await identity.handle.close()
    throw fileSystemTransactionConflictError(
      source,
      'the transaction identity anchor changed before restoration',
    )
  }
  try {
    await assertParentUnchanged()
    try {
      await link(source, destination)
    } catch (error) {
      if ((error as NodeJS.ErrnoException).code === 'EEXIST') {
        throw fileSystemTransactionConflictError(
          destination,
          'a successor appeared before transaction restoration',
          error,
        )
      }
      throw fileSystemTransactionOperationError(
        `Failed to restore transaction identity anchor at ${destination}`,
        error,
      )
    }
    await assertParentUnchanged()
    await syncDirectory(dirname(destination))
    await assertFileSystemTransactionPathMatches(
      destination,
      identity.state,
      'the restored destination does not contain the original transaction entry',
    )
  } finally {
    await identity.handle.close()
  }
}

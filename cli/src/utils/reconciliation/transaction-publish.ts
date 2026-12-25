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

async function openExpectedFileSystemTransactionIdentity(
  path: string,
  expected: FileSystemTransactionJournalFileState,
  mismatchMessage: string,
) {
  const identity = await openFileSystemTransactionIdentity(path)
  if (!fileSystemTransactionFileStatesExactlyMatch(identity.state, expected)) {
    await identity.handle.close()
    throw fileSystemTransactionConflictError(path, mismatchMessage)
  }
  return identity
}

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

  const identity = await openExpectedFileSystemTransactionIdentity(
    path,
    expected,
    stage,
  )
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

async function linkFileSystemTransactionIdentity(
  source: string,
  destination: string,
  expected: FileSystemTransactionJournalFileState,
  assertParentUnchanged: () => Promise<void>,
  messages: {
    sourceChanged: string
    destinationOccupied: string
    linkFailed: string
    destinationMismatch: string
  },
) {
  const identity = await openExpectedFileSystemTransactionIdentity(
    source,
    expected,
    messages.sourceChanged,
  )
  try {
    await assertParentUnchanged()
    try {
      // link() is the no-replace publication primitive available in Node.
      await link(source, destination)
    } catch (error) {
      if ((error as NodeJS.ErrnoException).code === 'EEXIST') {
        throw fileSystemTransactionConflictError(
          destination,
          messages.destinationOccupied,
          error,
        )
      }
      throw fileSystemTransactionOperationError(messages.linkFailed, error)
    }
    await assertParentUnchanged()
    await syncDirectory(dirname(destination))
    await assertFileSystemTransactionPathMatches(
      destination,
      identity.state,
      messages.destinationMismatch,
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
  const assertParentUnchanged = () =>
    assertTransactionParentUnchanged(root, destination, parentIdentities)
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

  // The prepared pathname remains as an identity anchor until the transaction
  // has committed or rolled back, preventing inode-number ABA.
  await linkFileSystemTransactionIdentity(
    prepared,
    destination,
    expectedPrepared,
    assertParentUnchanged,
    {
      sourceChanged:
        'the transaction-owned prepared replacement changed before publication',
      destinationOccupied:
        'a successor appeared before transaction publication',
      linkFailed: `Failed to publish transaction replacement at ${destination}`,
      destinationMismatch:
        'the published destination does not contain the transaction output',
    },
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
  await linkFileSystemTransactionIdentity(
    source,
    destination,
    expected,
    assertParentUnchanged,
    {
      sourceChanged:
        'the transaction identity anchor changed before restoration',
      destinationOccupied:
        'a successor appeared before transaction restoration',
      linkFailed: `Failed to restore transaction identity anchor at ${destination}`,
      destinationMismatch:
        'the restored destination does not contain the original transaction entry',
    },
  )
}

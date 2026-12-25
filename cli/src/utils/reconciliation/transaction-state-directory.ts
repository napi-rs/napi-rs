import { mkdir, rename, rm, lstat, type FileHandle } from 'node:fs/promises'
import type { BigIntStats } from 'node:fs'
import { randomUUID } from 'node:crypto'
import { performance } from 'node:perf_hooks'
import { setTimeout as delay } from 'node:timers/promises'

import { lstatIfExists, statIdentitiesMatch, syncDirectory } from '../fs.js'
import { pinReconciliationDirectories } from './paths.js'
import { readFileSystemTransactionOwnerAt } from './transaction-journal.js'
import {
  fileSystemTransactionCandidateMarker,
  fileSystemTransactionJournalPath,
  fileSystemTransactionRetiredPath,
  fileSystemTransactionSiblingPath,
} from './transaction-paths.js'

const fileSystemTransactionCleanupTimeout = 5_000
const fileSystemTransactionCleanupInitialRetryDelay = 10
const fileSystemTransactionCleanupMaximumRetryDelay = 250

export async function createFileSystemTransactionCandidate(
  root: string,
  pinnedDirectories: FileHandle[],
) {
  while (true) {
    const token = randomUUID()
    const path = fileSystemTransactionSiblingPath(
      root,
      fileSystemTransactionCandidateMarker,
      token,
    )
    try {
      await mkdir(path, { mode: 0o700 })
    } catch (error) {
      if ((error as NodeJS.ErrnoException).code === 'EEXIST') {
        continue
      }
      throw error
    }
    await pinReconciliationDirectories(pinnedDirectories, [path])
    const stats = await lstat(path, { bigint: true })
    if (!stats.isDirectory() || stats.isSymbolicLink()) {
      throw new Error(
        `Filesystem transaction candidate is not a directory: ${path}`,
      )
    }
    return { path, stats, token }
  }
}

export function fileSystemTransactionStateMatches(
  left: BigIntStats,
  right: BigIntStats | undefined,
) {
  return (
    right?.isDirectory() === true &&
    !right.isSymbolicLink() &&
    statIdentitiesMatch(left, right)
  )
}

export async function retireFileSystemTransactionState(
  root: string,
  path: string,
  expectedStats: BigIntStats,
  expectedToken?: string,
) {
  const currentStats = await lstatIfExists(path, { bigint: true })
  if (!fileSystemTransactionStateMatches(expectedStats, currentStats)) {
    throw new Error(`Filesystem transaction recovery state changed: ${path}`)
  }
  if (expectedToken !== undefined) {
    const owner = await readFileSystemTransactionOwnerAt(path)
    if (owner.token !== expectedToken) {
      throw new Error(
        `Filesystem transaction recovery state owner changed: ${path}`,
      )
    }
  }

  let retiredPath: string
  while (true) {
    retiredPath = fileSystemTransactionRetiredPath(root, expectedToken)
    if (await lstatIfExists(retiredPath)) {
      continue
    }
    try {
      await retryWindowsFileSystemTransactionCleanup(() =>
        rename(path, retiredPath),
      )
      break
    } catch (error) {
      if ((error as NodeJS.ErrnoException).code === 'EEXIST') {
        continue
      }
      throw error
    }
  }
  await syncDirectory(root)

  const retiredStats = await lstatIfExists(retiredPath, { bigint: true })
  if (!fileSystemTransactionStateMatches(expectedStats, retiredStats)) {
    throw new Error(
      `Filesystem transaction recovery state changed while it was retired: ${retiredPath}`,
    )
  }
  if (expectedToken !== undefined) {
    const owner = await readFileSystemTransactionOwnerAt(retiredPath)
    if (owner.token !== expectedToken) {
      throw new Error(
        `Filesystem transaction recovery state owner changed while it was retired: ${retiredPath}`,
      )
    }
  }
  return retiredPath
}

async function retryWindowsFileSystemTransactionCleanup<T>(
  operation: () => Promise<T>,
) {
  const deadline = performance.now() + fileSystemTransactionCleanupTimeout
  let retryDelay = fileSystemTransactionCleanupInitialRetryDelay
  while (true) {
    try {
      return await operation()
    } catch (error) {
      const code = (error as NodeJS.ErrnoException).code
      if (
        process.platform !== 'win32' ||
        !['EACCES', 'EBUSY', 'EMFILE', 'ENFILE', 'ENOTEMPTY', 'EPERM'].includes(
          code ?? '',
        ) ||
        performance.now() >= deadline
      ) {
        throw error
      }
      await delay(
        Math.max(0, Math.min(retryDelay, deadline - performance.now())),
      )
      retryDelay = Math.min(
        retryDelay * 2,
        fileSystemTransactionCleanupMaximumRetryDelay,
      )
    }
  }
}

export async function removeFileSystemTransactionStateTree(path: string) {
  await retryWindowsFileSystemTransactionCleanup(async () => {
    try {
      await rm(path, { force: true, recursive: true })
    } catch (error) {
      if ((error as NodeJS.ErrnoException).code !== 'ENOENT') {
        throw error
      }
    }
  })
}

export async function removeFileSystemTransactionCandidate(
  root: string,
  candidateRoot: string,
  candidateStats: BigIntStats,
) {
  const retiredPath = await retireFileSystemTransactionState(
    root,
    candidateRoot,
    candidateStats,
  )
  await removeFileSystemTransactionStateTree(retiredPath)
  await syncDirectory(root)
}

export async function removeFileSystemTransactionJournal(
  root: string,
  token: string,
  journalStats: BigIntStats,
) {
  const journalRoot = fileSystemTransactionJournalPath(root)
  const retiredPath = await retireFileSystemTransactionState(
    root,
    journalRoot,
    journalStats,
    token,
  )
  await removeFileSystemTransactionStateTree(retiredPath)
  await syncDirectory(root)
}

import { chmod, cp, lstat, readdir, rm } from 'node:fs/promises'
import { join } from 'node:path'

import { debug } from './shared.js'

export async function removePreparedSnapshot(
  snapshotRoot: string,
  phase: 'preparation' | 'publication',
  primaryFailed: boolean,
  primaryError?: unknown,
) {
  try {
    await removeOwnedTemporaryTree(snapshotRoot)
  } catch (cleanupError) {
    if (primaryFailed) {
      throw new AggregateError(
        [primaryError, cleanupError],
        `Pre-publish ${phase} failed and its prepared snapshot could not be removed from ${snapshotRoot}`,
        { cause: primaryError },
      )
    }
    debug.warn(
      `Pre-publish ${phase} completed, but its prepared snapshot could not be removed from ${snapshotRoot}: ${String(cleanupError)}`,
    )
    return
  }
  if (primaryFailed) {
    throw primaryError
  }
}

export async function removeOwnedTemporaryTree(root: string) {
  try {
    await rm(root, { recursive: true, force: true })
    return
  } catch (initialError) {
    if (
      !['EACCES', 'EPERM'].includes(
        (initialError as NodeJS.ErrnoException).code ?? '',
      )
    ) {
      throw initialError
    }
    try {
      await makeOwnedTemporaryDirectoriesWritable(root)
      await rm(root, { recursive: true, force: true })
      return
    } catch (retryError) {
      throw new AggregateError(
        [initialError, retryError],
        `Prepared snapshot could not be removed from ${root} after restoring directory permissions`,
        { cause: initialError },
      )
    }
  }
}

async function makeOwnedTemporaryDirectoriesWritable(root: string) {
  let stats
  try {
    stats = await lstat(root)
  } catch (error) {
    if ((error as NodeJS.ErrnoException).code === 'ENOENT') return
    throw error
  }
  if (!stats.isDirectory()) {
    throw new Error(`Prepared snapshot path is not a directory: ${root}`)
  }

  try {
    await chmod(root, stats.mode | 0o700)
  } catch (error) {
    if ((error as NodeJS.ErrnoException).code === 'ENOENT') return
    throw error
  }
  let entries
  try {
    entries = await readdir(root, { withFileTypes: true })
  } catch (error) {
    if ((error as NodeJS.ErrnoException).code === 'ENOENT') return
    throw error
  }
  for (const entry of entries) {
    if (entry.isDirectory()) {
      await makeOwnedTemporaryDirectoriesWritable(join(root, entry.name))
    }
  }
}

export async function copyOwnedTemporaryPath(
  source: string,
  destination: string,
) {
  await cp(source, destination, { recursive: true })
  const stats = await lstat(destination)
  if (stats.isDirectory()) {
    await makeOwnedTemporaryDirectoriesWritable(destination)
  }
}

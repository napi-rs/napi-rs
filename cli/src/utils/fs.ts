import {
  readFile,
  writeFile,
  unlink,
  copyFile,
  mkdir,
  stat,
  readdir,
  access,
  chmod,
  rename,
  lstat,
  open,
} from 'node:fs/promises'
import { constants, type BigIntStats, type Stats } from 'node:fs'
import { randomUUID } from 'node:crypto'
import { basename, dirname, join } from 'node:path'

export const readFileAsync = readFile
export const writeFileAsync = writeFile
export const unlinkAsync = unlink
export const copyFileAsync = copyFile
export const mkdirAsync = mkdir
export const statAsync = stat
export const readdirAsync = readdir

export async function writeFileAtomic(
  path: string,
  data: Parameters<typeof writeFile>[1],
  options?: Parameters<typeof writeFile>[2],
) {
  await mkdir(dirname(path), { recursive: true })
  while (true) {
    const temporaryPath = atomicTemporaryPath(path)
    const exclusiveOptions =
      typeof options === 'string'
        ? { encoding: options, flag: 'wx' as const }
        : { ...options, flag: 'wx' as const }
    try {
      await writeFile(temporaryPath, data, exclusiveOptions)
    } catch (error) {
      if ((error as NodeJS.ErrnoException).code === 'EEXIST') {
        continue
      }
      throw error
    }
    let committed = false
    try {
      await syncFile(temporaryPath)
      await rename(temporaryPath, path)
      await syncDirectory(dirname(path))
      committed = true
      return
    } finally {
      if (!committed) {
        await unlinkFileIfExists(temporaryPath)
      }
    }
  }
}

export async function copyFileAtomic(
  source: string,
  destination: string,
  mode?: number,
) {
  await mkdir(dirname(destination), { recursive: true })
  while (true) {
    const temporaryPath = atomicTemporaryPath(destination)
    try {
      await copyFile(source, temporaryPath, constants.COPYFILE_EXCL)
    } catch (error) {
      if ((error as NodeJS.ErrnoException).code === 'EEXIST') {
        continue
      }
      throw error
    }
    let committed = false
    try {
      if (mode !== undefined) {
        await chmod(temporaryPath, mode)
      }
      await syncFile(temporaryPath)
      await rename(temporaryPath, destination)
      await syncDirectory(dirname(destination))
      committed = true
      return
    } finally {
      if (!committed) {
        await unlinkFileIfExists(temporaryPath)
      }
    }
  }
}

export async function lstatIfExists(path: string): Promise<Stats | undefined>
export async function lstatIfExists(
  path: string,
  options: { bigint: true },
): Promise<BigIntStats | undefined>
export async function lstatIfExists(path: string, options?: { bigint: true }) {
  try {
    return options?.bigint
      ? await lstat(path, { bigint: true })
      : await lstat(path)
  } catch (error) {
    if ((error as NodeJS.ErrnoException).code === 'ENOENT') {
      return
    }
    throw error
  }
}

/**
 * Exact 64-bit dev/ino identity equality between two bigint stat observations.
 * Every ownership or continuity decision in the reconciliation and transaction
 * subsystems must compare identity through this helper (or on the decimal
 * strings derived from a bigint stat), never on the lossy Number
 * `Stats.dev`/`Stats.ino` fields: Windows NTFS file IDs and volume serials
 * exceed Number.MAX_SAFE_INTEGER, so two distinct filesystem objects can
 * collapse onto the same JS double and defeat the check.
 */
export function statIdentitiesMatch(
  expected: Pick<BigIntStats, 'dev' | 'ino'>,
  current: Pick<BigIntStats, 'dev' | 'ino'> | undefined,
): boolean {
  return (
    current !== undefined &&
    expected.dev === current.dev &&
    expected.ino === current.ino
  )
}

export function atomicTemporaryPath(path: string) {
  return join(
    dirname(path),
    `.${basename(path)}.${process.pid}.${randomUUID()}.tmp`,
  )
}

async function syncFile(path: string) {
  let restoreMode: number | undefined
  if (process.platform === 'win32') {
    const mode = (await stat(path)).mode & 0o7777
    if ((mode & 0o200) === 0) {
      // FlushFileBuffers requires a write-capable handle. This path is owned
      // by the atomic operation, so make it writable only for the flush. If
      // flushing fails, leave it writable so the caller can remove it.
      await chmod(path, mode | 0o200)
      restoreMode = mode
    }
  }
  const handle = await open(path, process.platform === 'win32' ? 'r+' : 'r')
  try {
    await handle.sync()
  } finally {
    await handle.close()
  }
  if (restoreMode !== undefined) {
    await chmod(path, restoreMode)
  }
}

export async function syncDirectory(path: string) {
  if (process.platform === 'win32') {
    // Node cannot open and fsync Windows directories. File data is synced and
    // the journal handles process termination, but this does not claim durable
    // directory-entry ordering across sudden power loss on Windows.
    return
  }
  const handle = await open(path, constants.O_RDONLY)
  try {
    await handle.sync()
  } finally {
    await handle.close()
  }
}

export async function pathExistsAsync(path: string) {
  return (await lstatIfExists(path)) !== undefined
}

export async function unlinkFileIfExists(path: string) {
  try {
    await unlink(path)
    return true
  } catch (error) {
    if ((error as NodeJS.ErrnoException).code === 'ENOENT') {
      return false
    }
    throw error
  }
}

export function errorMessage(error: unknown) {
  return error instanceof Error ? error.message : String(error)
}

export function errnoError(
  message: string,
  { cause, code, path }: { cause?: unknown; code: string; path?: string },
): NodeJS.ErrnoException {
  const error = new Error(
    message,
    cause === undefined ? undefined : { cause },
  ) as NodeJS.ErrnoException
  error.code = code
  if (path !== undefined) {
    error.path = path
  }
  return error
}

export function fileExists(path: string): Promise<boolean> {
  return access(path).then(
    () => true,
    () => false,
  )
}

export async function dirExistsAsync(path: string) {
  try {
    const stats = await statAsync(path)
    return stats.isDirectory()
  } catch {
    return false
  }
}

import { lstatSync, realpathSync } from 'node:fs'
import { realpath } from 'node:fs/promises'
import {
  basename,
  dirname,
  isAbsolute,
  join,
  relative,
  resolve,
  sep,
} from 'node:path'

import type { applyDefaultRenameOptions } from '../../def/rename.js'
import { resolvePackageReconciliationPaths } from '../../utils/index.js'

export function pathExists(path: string) {
  try {
    lstatSync(path)
    return true
  } catch (error) {
    if ((error as NodeJS.ErrnoException).code === 'ENOENT') {
      return false
    }
    throw error
  }
}

export function assertRegularFile(path: string, description: string) {
  const stats = lstatSync(path)
  if (!stats.isFile()) {
    throw new Error(`${description} must be a regular file: ${path}`)
  }
  return stats
}

export function fileMode(path: string, description: string) {
  return assertRegularFile(path, description).mode & 0o7777
}

function isPathWithin(root: string, path: string, allowRoot: boolean) {
  const relativePath = relative(root, path)
  return (
    (allowRoot && relativePath === '') ||
    (relativePath !== '' &&
      relativePath !== '..' &&
      !relativePath.startsWith(`..${sep}`) &&
      !isAbsolute(relativePath))
  )
}

function assertPathWithin(
  root: string,
  path: string,
  description: string,
  allowRoot = false,
) {
  if (!isPathWithin(root, path, allowRoot)) {
    throw new Error(`${description} escapes project root ${root}: ${path}`)
  }
}

export function assertRenamePathIdentity(
  expected: string,
  actual: string,
  description: string,
) {
  if (relative(expected, actual) === '' && relative(actual, expected) === '') {
    return
  }
  const error = new Error(
    `${description} changed after package reconciliation paths were resolved: ${expected} -> ${actual}`,
  ) as NodeJS.ErrnoException
  error.code = 'ESTALE'
  error.path = actual
  throw error
}

export function revalidateRenameReconciliationPaths(
  options: ReturnType<typeof applyDefaultRenameOptions>,
  expected: ReturnType<typeof resolvePackageReconciliationPaths>,
) {
  let actual: ReturnType<typeof resolvePackageReconciliationPaths>
  try {
    actual = resolvePackageReconciliationPaths(
      options.cwd,
      options.packageJsonPath,
      [options.npmDir],
    )
  } catch (cause) {
    const error = new Error(
      'Package reconciliation paths changed after their locks were acquired',
      { cause },
    ) as NodeJS.ErrnoException
    error.code = 'ESTALE'
    error.path = expected.boundary
    throw error
  }

  assertRenamePathIdentity(
    expected.boundary,
    actual.boundary,
    'Package reconciliation boundary',
  )
  assertRenamePathIdentity(expected.cwd, actual.cwd, 'Project root')
  assertRenamePathIdentity(
    expected.packageRoot,
    actual.packageRoot,
    'Package root',
  )
  assertRenamePathIdentity(
    expected.packageJsonPath,
    actual.packageJsonPath,
    'Package manifest',
  )
  if (expected.managedPaths.length !== actual.managedPaths.length) {
    const error = new Error(
      'Managed package paths changed after their locks were acquired',
    ) as NodeJS.ErrnoException
    error.code = 'ESTALE'
    error.path = actual.cwd
    throw error
  }
  for (let index = 0; index < expected.managedPaths.length; index++) {
    assertRenamePathIdentity(
      expected.managedPaths[index],
      actual.managedPaths[index],
      `Managed package path ${index + 1}`,
    )
  }
  return actual
}

async function canonicalizePath(path: string) {
  let current = resolve(path)
  const missingSegments: string[] = []
  while (true) {
    try {
      return join(await realpath(current), ...missingSegments)
    } catch (error) {
      if ((error as NodeJS.ErrnoException).code !== 'ENOENT') {
        throw error
      }
      const parent = dirname(current)
      if (parent === current) {
        return join(current, ...missingSegments)
      }
      missingSegments.unshift(basename(current))
      current = parent
    }
  }
}

export async function resolveCanonicalRoot(
  projectRoot: string,
  path: string,
  description: string,
) {
  const lexicalPath = resolve(path)
  assertPathWithin(projectRoot, lexicalPath, description, true)
  const canonicalPath = await canonicalizePath(lexicalPath)
  assertPathWithin(projectRoot, canonicalPath, description, true)
  return canonicalPath
}

export async function resolveCanonicalFile(
  projectRoot: string,
  path: string,
  description: string,
) {
  const lexicalPath = resolve(path)
  assertPathWithin(projectRoot, lexicalPath, description)
  const canonicalParent = await canonicalizePath(dirname(lexicalPath))
  assertPathWithin(projectRoot, canonicalParent, `${description} parent`, true)
  const canonicalPath = join(canonicalParent, basename(lexicalPath))
  assertPathWithin(projectRoot, canonicalPath, description)
  if (pathExists(canonicalPath)) {
    assertRegularFile(canonicalPath, description)
  }
  return canonicalPath
}

export function resolveManagedPath(
  directory: string,
  entry: string,
  description: string,
) {
  if (!entry || isAbsolute(entry)) {
    throw new Error(
      `${description} must be a non-empty relative path: ${entry}`,
    )
  }
  const root = resolve(directory)
  const path = resolve(root, entry)
  assertPathWithin(root, path, description)
  return path
}

export async function resolveProjectEntry(
  projectRoot: string,
  entry: string,
  description: string,
) {
  const path = resolve(projectRoot, entry)
  if (!isPathWithin(projectRoot, path, false)) {
    return
  }
  return resolveCanonicalFile(projectRoot, path, description)
}

export function pathsReferToSameFile(left: string, right: string) {
  try {
    const leftStats = lstatSync(left)
    const rightStats = lstatSync(right)
    if (!leftStats.isFile() || !rightStats.isFile()) {
      return false
    }
    const leftPath = realpathSync.native(left)
    const rightPath = realpathSync.native(right)
    if (
      leftPath === rightPath ||
      (process.platform === 'win32' &&
        leftPath.toLowerCase() === rightPath.toLowerCase())
    ) {
      return true
    }
    return (
      (process.platform === 'darwin' || process.platform === 'win32') &&
      resolve(left).toLowerCase() === resolve(right).toLowerCase() &&
      leftStats.dev === rightStats.dev &&
      leftStats.ino === rightStats.ino
    )
  } catch (error) {
    if ((error as NodeJS.ErrnoException).code === 'ENOENT') {
      return false
    }
    throw error
  }
}

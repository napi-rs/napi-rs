import { isAbsolute, relative, resolve } from 'node:path'

import pkgJson from '../../package.json' with { type: 'json' }
import { fileExists, readFileAsync, writeFileAsync } from './fs.js'
import { debug } from './log.js'
import { managedPackagePathIsWithin } from './reconciliation/paths.js'
import { serializeJson } from './serialize.js'

export {
  copyFileAtomic,
  dirExistsAsync,
  fileExists,
  mkdirAsync,
  readdirAsync,
  readFileAsync,
  statAsync,
  statIdentitiesMatch,
  unlinkAsync,
  writeFileAsync,
  writeFileAtomic,
} from './fs.js'
export {
  canonicalizeManagedPackagePath,
  getPackageReconciliationRoot,
  getPackageReconciliationRoots,
  managedPackagePathIsWithin,
  resolvePackageReconciliationPaths,
} from './reconciliation/paths.js'
export {
  createProcessExecutionIdentityGetter,
  createProcessIncarnationGetter,
  executeProcessIncarnationCommand,
  getCurrentProcessExecutionIdentity,
  type ProcessExecutionIdentity,
  resolveProcessExecutionIdentityForLocking,
} from './reconciliation/process-identity.js'
export {
  type FileSystemReconciliationOptions,
  withFileSystemReconciliation,
  withPackageFileSystemReconciliation,
} from './reconciliation/reconcile.js'
export {
  commitFileSystemTransaction,
  type FileSystemTransactionWrite,
} from './reconciliation/transaction-commit.js'
export {
  failedSnapshotLeftoverCleanupAction,
  retireFailedSnapshotLeftover,
  snapshotFileSystemTransactionInput,
  snapshotLeftoverIsTransactionOwned,
} from './reconciliation/transaction-snapshot.js'
export { fileSystemTransactionStateMatches } from './reconciliation/transaction-state-directory.js'

export function pick<O, K extends keyof O>(o: O, ...keys: K[]): Pick<O, K> {
  return keys.reduce((acc, key) => {
    acc[key] = o[key]
    return acc
  }, {} as O)
}

function isPlainObject(value: unknown): value is Record<string, any> {
  return value !== null && typeof value === 'object' && !Array.isArray(value)
}

/** `value` when it is a JSON object, otherwise `undefined`. */
export function asRecord(value: unknown): Record<string, unknown> | undefined {
  return isPlainObject(value) ? value : undefined
}

function mergePackageJson(
  old: Record<string, any>,
  partial: Record<string, any>,
): Record<string, any> {
  const merged = { ...old }

  for (const [key, value] of Object.entries(partial)) {
    if (isPlainObject(merged[key]) && isPlainObject(value)) {
      merged[key] = mergePackageJson(merged[key], value)
    } else {
      merged[key] = value
    }
  }

  return merged
}

export async function updatePackageJson(
  path: string,
  partial: Record<string, any>,
) {
  const exists = await fileExists(path)
  if (!exists) {
    debug(`File not exists ${path}`)
    return
  }
  const old = JSON.parse(await readFileAsync(path, 'utf8'))
  await writeFileAsync(path, serializeJson(mergePackageJson(old, partial)))
}

/** Resolve `entry` inside `root` and reject an entry that leaves it. */
export function resolveArtifactRelativePath(
  root: string,
  entry: string,
  description: string,
) {
  if (!entry || isAbsolute(entry)) {
    throw new Error(
      `${description} must be a non-empty relative path: ${entry}`,
    )
  }
  const absolute = resolve(root, entry)
  const relativePath = relative(root, absolute)
  if (relativePath === '' || !managedPackagePathIsWithin(root, absolute)) {
    throw new Error(`${description} escapes its output directory: ${entry}`)
  }
  return { absolute, relative: relativePath }
}

export const CLI_VERSION = pkgJson.version

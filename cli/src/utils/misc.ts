import pkgJson from '../../package.json' with { type: 'json' }
import { fileExists, readFileAsync, writeFileAsync } from './fs.js'
import { debug } from './log.js'
import { serializeJson } from './serialize.js'

export {
  copyFileAsync,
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

export const CLI_VERSION = pkgJson.version

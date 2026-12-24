import type { FileHandle } from 'node:fs/promises'
import { randomUUID } from 'node:crypto'
import {
  basename,
  dirname,
  extname,
  isAbsolute,
  join,
  relative,
  resolve,
  sep,
} from 'node:path'

import { lstatIfExists } from '../fs.js'
import {
  canonicalizeReconciliationPath,
  fileSystemTransactionPlatformPathKey,
  isReconciliationLockToken,
  pathsHaveEquivalentPlatformSpelling,
  pinReconciliationDirectories,
} from './paths.js'

const fileSystemTransactionJournalName = '.napi-rs-filesystem-transaction.swp'
export const fileSystemTransactionCandidateMarker = '.candidate.'
const fileSystemTransactionRetiredMarker = '.retired.'

export interface TransactionParentIdentity {
  canonicalParent: string
  // 64-bit filesystem identifiers are captured from a bigint stat() and stored
  // as decimal strings so values above Number.MAX_SAFE_INTEGER (common for
  // Windows NTFS file references and volume serials) round-trip losslessly.
  dev: string
  identityPath: string
  ino: string
}

export function resolveTransactionPath(root: string, path: string) {
  const resolved = resolve(path)
  const relativePath = relative(root, resolved)
  if (
    relativePath === '' ||
    relativePath === '..' ||
    relativePath.startsWith(`..${sep}`) ||
    relativePath.startsWith('../') ||
    isAbsolute(relativePath)
  ) {
    if (relativePath === '') {
      throw new Error(
        `A filesystem transaction cannot replace its root: ${path}`,
      )
    }
    throw new Error(`Filesystem transaction path escapes ${root}: ${path}`)
  }
  return resolved
}

export async function resolveCanonicalTransactionPath(
  requestedRoot: string,
  canonicalRoot: string,
  path: string,
) {
  const requestedPath = resolveTransactionPath(requestedRoot, path)
  const canonicalParent = await canonicalizeReconciliationPath(
    dirname(requestedPath),
  )
  return resolveTransactionPath(
    canonicalRoot,
    join(canonicalParent, basename(requestedPath)),
  )
}

export async function captureTransactionParentIdentity(
  root: string,
  parent: string,
  pinnedDirectories: FileHandle[],
): Promise<TransactionParentIdentity> {
  const canonicalParent = await canonicalizeReconciliationPath(parent)
  resolveTransactionPath(root, join(canonicalParent, '.napi-parent-check'))

  let identityPath = canonicalParent
  await pinReconciliationDirectories(pinnedDirectories, [identityPath])
  let identityStats = await lstatIfExists(identityPath, { bigint: true })
  while (!identityStats) {
    const next = dirname(identityPath)
    if (next === identityPath) {
      throw new Error(
        `Could not resolve filesystem transaction parent identity: ${parent}`,
      )
    }
    identityPath = next
    await pinReconciliationDirectories(pinnedDirectories, [identityPath])
    identityStats = await lstatIfExists(identityPath, { bigint: true })
  }
  if (!identityStats.isDirectory()) {
    throw new Error(
      `Filesystem transaction parent is not a directory: ${identityPath}`,
    )
  }
  return {
    canonicalParent,
    dev: String(identityStats.dev),
    identityPath,
    ino: String(identityStats.ino),
  }
}

export async function assertTransactionParentUnchanged(
  root: string,
  path: string,
  parentIdentities: Map<string, TransactionParentIdentity>,
) {
  const parent = dirname(path)
  const expected = parentIdentities.get(parent)
  if (!expected) {
    throw new Error(
      `Filesystem transaction parent identity was not captured: ${parent}`,
    )
  }
  const canonicalParent = await canonicalizeReconciliationPath(parent)
  if (
    !pathsHaveEquivalentPlatformSpelling(
      expected.canonicalParent,
      canonicalParent,
    )
  ) {
    throw new Error(
      `Filesystem transaction parent changed from ${expected.canonicalParent} to ${canonicalParent}`,
    )
  }
  const identityStats = await lstatIfExists(expected.identityPath, {
    bigint: true,
  })
  if (
    !identityStats?.isDirectory() ||
    String(identityStats.dev) !== expected.dev ||
    String(identityStats.ino) !== expected.ino
  ) {
    throw new Error(
      `Filesystem transaction parent identity changed: ${expected.identityPath}`,
    )
  }
  resolveTransactionPath(root, join(canonicalParent, basename(path)))
}

export function fileSystemTransactionJournalPath(root: string) {
  return join(root, fileSystemTransactionJournalName)
}

export function fileSystemTransactionSiblingPath(
  root: string,
  marker: string,
  token: string,
) {
  return join(
    root,
    `${basename(
      fileSystemTransactionJournalName,
      extname(fileSystemTransactionJournalName),
    )}${marker}${token}${extname(fileSystemTransactionJournalName)}`,
  )
}

export function fileSystemTransactionRetiredPath(
  root: string,
  excludedToken?: string,
) {
  let token: string
  do {
    token = randomUUID()
  } while (
    excludedToken !== undefined &&
    fileSystemTransactionTokensMatch(token, excludedToken)
  )
  return fileSystemTransactionSiblingPath(
    root,
    fileSystemTransactionRetiredMarker,
    token,
  )
}

export function fileSystemTransactionTokensMatch(left: string, right: string) {
  return left.toLowerCase() === right.toLowerCase()
}

export function parseFileSystemTransactionSiblingName(name: string) {
  const journalExtension = extname(fileSystemTransactionJournalName)
  const journalBase = basename(
    fileSystemTransactionJournalName,
    journalExtension,
  )
  const normalizedName = fileSystemTransactionPlatformPathKey(name)
  for (const [kind, marker] of [
    ['candidate', fileSystemTransactionCandidateMarker],
    ['retired', fileSystemTransactionRetiredMarker],
  ] as const) {
    const prefix = `${journalBase}${marker}`
    const normalizedPrefix = fileSystemTransactionPlatformPathKey(prefix)
    const normalizedExtension =
      fileSystemTransactionPlatformPathKey(journalExtension)
    if (
      !normalizedName.startsWith(normalizedPrefix) ||
      !normalizedName.endsWith(normalizedExtension)
    ) {
      continue
    }
    const token = name.slice(prefix.length, -journalExtension.length)
    if (
      isReconciliationLockToken(token) &&
      normalizedName ===
        fileSystemTransactionPlatformPathKey(
          `${prefix}${token}${journalExtension}`,
        )
    ) {
      return { kind, token }
    }
  }
}

export function fileSystemTransactionRelativePath(
  root: string,
  path: string,
  label: string,
  allowRoot = false,
) {
  const resolvedPath = resolve(path)
  const relativePath = relative(root, resolvedPath)
  if (relativePath === '') {
    if (allowRoot) {
      return '.'
    }
    throw new Error(`${label} cannot be the transaction root: ${path}`)
  }
  if (
    relativePath === '..' ||
    relativePath.startsWith(`..${sep}`) ||
    isAbsolute(relativePath)
  ) {
    throw new Error(`${label} escapes ${root}: ${path}`)
  }
  return relativePath
}

export function resolveFileSystemTransactionRelativePath(
  root: string,
  relativePath: string,
  label: string,
  allowRoot = false,
) {
  if (
    typeof relativePath !== 'string' ||
    relativePath.length === 0 ||
    relativePath.length > 8_192 ||
    relativePath.includes('\0')
  ) {
    throw new Error(`Invalid ${label.toLowerCase()} in transaction journal`)
  }
  const resolvedPath = resolve(root, relativePath)
  fileSystemTransactionRelativePath(root, resolvedPath, label, allowRoot)
  return resolvedPath
}

export function assertFileSystemTransactionPathIsNotReserved(
  root: string,
  path: string,
) {
  const relativePath = relative(root, path)
  const firstSegment = relativePath.split(sep, 1)[0]
  const journalBase = basename(
    fileSystemTransactionJournalName,
    extname(fileSystemTransactionJournalName),
  )
  const segmentKey = fileSystemTransactionPlatformPathKey(firstSegment)
  const journalNameKey = fileSystemTransactionPlatformPathKey(
    fileSystemTransactionJournalName,
  )
  const candidatePrefixKey = fileSystemTransactionPlatformPathKey(
    `${journalBase}${fileSystemTransactionCandidateMarker}`,
  )
  const retiredPrefixKey = fileSystemTransactionPlatformPathKey(
    `${journalBase}${fileSystemTransactionRetiredMarker}`,
  )
  const extensionKey = fileSystemTransactionPlatformPathKey(
    extname(fileSystemTransactionJournalName),
  )
  const reserved =
    segmentKey === journalNameKey ||
    ((segmentKey.startsWith(candidatePrefixKey) ||
      segmentKey.startsWith(retiredPrefixKey)) &&
      segmentKey.endsWith(extensionKey))
  if (reserved) {
    throw new Error(
      `Filesystem transaction path overlaps reserved recovery state: ${path}`,
    )
  }
}

export function fileSystemTransactionArtifactPath(
  path: string,
  token: string,
  index: number,
  kind: 'prepared' | 'retired' | 'rollback',
) {
  return join(dirname(path), `.${basename(path)}.${token}.${index}.${kind}.tmp`)
}

export function isOwnedFileSystemTransactionArtifactPath(
  path: string,
  artifact: string,
  token: string,
  kind: 'prepared' | 'retired' | 'rollback',
) {
  if (
    !pathsHaveEquivalentPlatformSpelling(dirname(artifact), dirname(path)) ||
    pathsHaveEquivalentPlatformSpelling(artifact, path)
  ) {
    return false
  }
  const artifactName = fileSystemTransactionPlatformPathKey(basename(artifact))
  const prefix = fileSystemTransactionPlatformPathKey(
    `.${basename(path)}.${token}.`,
  )
  const suffix = fileSystemTransactionPlatformPathKey(`.${kind}.tmp`)
  if (
    !artifactName.startsWith(prefix) ||
    !artifactName.endsWith(suffix) ||
    artifactName.length <= prefix.length + suffix.length
  ) {
    return false
  }
  return /^(?:0|[1-9]\d*)$/.test(
    artifactName.slice(prefix.length, -suffix.length),
  )
}

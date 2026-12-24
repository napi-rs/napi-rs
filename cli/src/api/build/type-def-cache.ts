import { createHash } from 'node:crypto'
import { join } from 'node:path'

import {
  CLI_VERSION,
  readFileAsync,
  unlinkAsync,
  writeFileAtomic,
  readdirAsync,
} from '../../utils/index.js'

import {
  compareCodeUnits,
  toWorkspaceRelativePath,
} from './cargo-fingerprint.js'
import { debug } from './log.js'

export type CargoConfigFingerprint = readonly [path: string, hash: string]

export const FORCE_BUILD_TOKENS_FILE = '.napi-force-build.json'
export const FORCE_BUILD_INVALIDATED_FILE = '.napi-type-def-invalidated.json'
export const OBSERVED_EMITTED_CRATES_FILE = '.napi-observed-crates.json'

export async function readObservedEmittedCrates(
  typeDefTmpFolder: string,
): Promise<Set<string>> {
  const filePath = join(typeDefTmpFolder, OBSERVED_EMITTED_CRATES_FILE)
  try {
    const raw = await readFileAsync(filePath, 'utf8')
    const parsed: unknown = JSON.parse(raw)
    if (!Array.isArray(parsed)) {
      return new Set()
    }
    return new Set(
      parsed.filter(
        (entry): entry is string =>
          typeof entry === 'string' &&
          entry.length > 0 &&
          !entry.startsWith('.'),
      ),
    )
  } catch {
    return new Set()
  }
}

export function getArtifactLockDir({
  targetDir,
  cargoTriple,
  profile,
  srcName,
}: {
  targetDir: string
  cargoTriple: string
  profile: string
  srcName: string
}): string {
  const hash = createHash('sha256')
    .update(JSON.stringify({ cargoTriple, profile, srcName }))
    .digest('hex')
    .slice(0, 16)
  return join(targetDir, 'napi-rs', '.artifact-locks', hash)
}

export function getTypeDefCacheFolder(options: {
  targetDir: string
  crateName: string
  manifestPath: string
  workspaceRoot?: string
  targetTriple: string
  profile: string
  features?: string[]
  allFeatures?: boolean
  noDefaultFeatures?: boolean
  cargoOptions?: string[]
  rustFlags?: Record<string, string | undefined>
  cargoProfileEnv?: Record<string, string | undefined>
  cargoConfig?: CargoConfigFingerprint[]
  cargoDependencyGraph?: string
}) {
  const features = [
    ...new Set(
      (options.features ?? []).flatMap((feature) =>
        feature.split(/[,\s]+/).filter(Boolean),
      ),
    ),
  ].sort(compareCodeUnits)
  const rustFlags = Object.entries(options.rustFlags ?? {})
    .filter((entry): entry is [string, string] => entry[1] !== undefined)
    .sort(([left], [right]) => compareCodeUnits(left, right))
  const cargoConfig = (options.cargoConfig ?? [])
    .map(
      ([path, hash]) =>
        [toWorkspaceRelativePath(path, options.workspaceRoot), hash] as const,
    )
    .sort(([left], [right]) => compareCodeUnits(left, right))
  const cargoProfileEnv = Object.entries(options.cargoProfileEnv ?? {})
    .filter((entry): entry is [string, string] => entry[1] !== undefined)
    .sort(([left], [right]) => compareCodeUnits(left, right))
  const identity = JSON.stringify({
    version: 6,
    cliVersion: CLI_VERSION,
    manifestPath: toWorkspaceRelativePath(
      options.manifestPath,
      options.workspaceRoot,
    ),
    cargoDependencyGraph: options.cargoDependencyGraph,
    targetTriple: options.targetTriple,
    profile: options.profile,
    features: {
      selected: features,
      all: options.allFeatures === true,
      noDefault: options.noDefaultFeatures === true,
    },
    cargoOptions: options.cargoOptions ?? [],
    rustFlags,
    cargoProfileEnv,
    cargoConfig,
  })
  const hash = createHash('sha256')
    .update(identity)
    .digest('hex')
    .substring(0, 16)

  return join(options.targetDir, 'napi-rs', `${options.crateName}-${hash}`)
}

export function forceBuildEnvKey(crateName: string): string {
  return `NAPI_FORCE_BUILD_${crateName.replace(/-/g, '_').toUpperCase()}`
}

export async function readForceBuildTokens(typeDefTmpFolder: string): Promise<{
  tokens: Record<string, string>
  fileExists: boolean
  corrupt: boolean
}> {
  const tokenPath = join(typeDefTmpFolder, FORCE_BUILD_TOKENS_FILE)
  let raw: string
  try {
    raw = await readFileAsync(tokenPath, 'utf8')
  } catch (error) {
    if ((error as NodeJS.ErrnoException).code === 'ENOENT') {
      return { tokens: {}, fileExists: false, corrupt: false }
    }
    debug.warn(`Failed to read ${tokenPath}: ${(error as Error).message}`)
    return { tokens: {}, fileExists: true, corrupt: true }
  }
  try {
    const parsed: unknown = JSON.parse(raw)
    if (
      typeof parsed !== 'object' ||
      parsed === null ||
      Array.isArray(parsed)
    ) {
      return { tokens: {}, fileExists: true, corrupt: true }
    }
    const tokens: Record<string, string> = {}
    let corrupt = false
    for (const [key, value] of Object.entries(
      parsed as Record<string, unknown>,
    )) {
      if (typeof value === 'string' && value.length > 0) {
        tokens[key] = value
      } else {
        corrupt = true
      }
    }
    return { tokens, fileExists: true, corrupt }
  } catch (error) {
    debug.warn(`Failed to parse ${tokenPath}: ${(error as Error).message}`)
    return { tokens: {}, fileExists: true, corrupt: true }
  }
}

export async function readInvalidatedTypeDefCrates(
  typeDefTmpFolder: string,
): Promise<{
  crates: Set<string>
  invalidateAll: boolean
  fileExists: boolean
}> {
  const invalidatedPath = join(typeDefTmpFolder, FORCE_BUILD_INVALIDATED_FILE)
  let raw: string
  try {
    raw = await readFileAsync(invalidatedPath, 'utf8')
  } catch (error) {
    if ((error as NodeJS.ErrnoException).code === 'ENOENT') {
      return { crates: new Set(), invalidateAll: false, fileExists: false }
    }
    debug.warn(`Failed to read ${invalidatedPath}: ${(error as Error).message}`)
    return { crates: new Set(), invalidateAll: true, fileExists: true }
  }
  try {
    const parsed: unknown = JSON.parse(raw)
    if (
      !Array.isArray(parsed) ||
      parsed.some((entry) => typeof entry !== 'string' || entry.length === 0)
    ) {
      return { crates: new Set(), invalidateAll: true, fileExists: true }
    }
    return {
      crates: new Set(parsed as string[]),
      invalidateAll: false,
      fileExists: true,
    }
  } catch (error) {
    debug.warn(
      `Failed to parse ${invalidatedPath}: ${(error as Error).message}`,
    )
    return { crates: new Set(), invalidateAll: true, fileExists: true }
  }
}

async function recordInvalidatedTypeDefCrates(
  typeDefTmpFolder: string,
  crateNames: Iterable<string>,
): Promise<void> {
  const newNames = [...crateNames]
  if (newNames.length === 0) {
    return
  }
  const existing = await readInvalidatedTypeDefCrates(typeDefTmpFolder)
  if (existing.invalidateAll) {
    // Keep existing corrupt marker as-is; next build will force-rebuild all crates.
    return
  }
  const merged = new Set([...existing.crates, ...newNames])
  const ordered = [...merged].sort(compareCodeUnits)
  await writeFileAtomic(
    join(typeDefTmpFolder, FORCE_BUILD_INVALIDATED_FILE),
    `${JSON.stringify(ordered, null, 2)}\n`,
    'utf8',
  )
}

export async function snapshotTypeDefFolder(
  folder: string,
): Promise<Map<string, Buffer>> {
  const snapshot = new Map<string, Buffer>()
  const entries = await readdirAsync(folder, { withFileTypes: true })
  for (const entry of entries) {
    if (!entry.isFile() || entry.name.startsWith('.')) {
      continue
    }
    snapshot.set(entry.name, await readFileAsync(join(folder, entry.name)))
  }
  return snapshot
}

export async function restoreTypeDefFolder(
  folder: string,
  snapshot: Map<string, Buffer>,
  extraInvalidatedCrates: Iterable<string> = [],
  recordInvalidated: (
    typeDefTmpFolder: string,
    crateNames: Iterable<string>,
  ) => Promise<void> = recordInvalidatedTypeDefCrates,
): Promise<string[]> {
  const currentEntries = await readdirAsync(folder, { withFileTypes: true })
  const currentFiles = new Set<string>()
  const untrackedToRemove: string[] = []
  for (const entry of currentEntries) {
    if (!entry.isFile() || entry.name.startsWith('.')) {
      continue
    }
    currentFiles.add(entry.name)
    if (!snapshot.has(entry.name)) {
      untrackedToRemove.push(entry.name)
    }
  }

  const toRestore: Array<[name: string, originalContent: Buffer]> = []
  for (const [name, originalContent] of snapshot) {
    const filePath = join(folder, name)
    if (currentFiles.has(name)) {
      const currentContent = await readFileAsync(filePath)
      if (currentContent.equals(originalContent)) {
        continue
      }
    }
    toRestore.push([name, originalContent])
  }

  // Persist invalidation BEFORE restoring any snapshot file so an I/O error or
  // crash between writes can never leave old declarations paired with a newer
  // Cargo fingerprint without the invalidation marker already on disk.
  const cratesToInvalidate = new Set<string>([
    ...toRestore.map(([name]) => name),
    ...extraInvalidatedCrates,
  ])
  if (cratesToInvalidate.size > 0) {
    await recordInvalidated(folder, cratesToInvalidate)
  }

  for (const name of untrackedToRemove) {
    try {
      await unlinkAsync(join(folder, name))
    } catch (error) {
      if ((error as NodeJS.ErrnoException).code !== 'ENOENT') {
        throw error
      }
    }
  }
  for (const [name, originalContent] of toRestore) {
    await writeFileAtomic(join(folder, name), originalContent)
  }
  return toRestore.map(([name]) => name)
}

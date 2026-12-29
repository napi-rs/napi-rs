import { readFile, realpath } from 'node:fs/promises'
import { createRequire } from 'node:module'
import { dirname, join, resolve } from 'node:path'

import { prerelease, satisfies } from 'semver'

import { asRecord } from '../../utils/index.js'

import { debug } from './shared.js'

interface PackageMeta {
  'dist-tags': { [index: string]: string }
}

export const WASM_RUNTIME_PACKAGE_NAME = '@napi-rs/wasm-runtime'
export const ASYNC_RUNTIME_PACKAGE_NAME = '@napi-rs/async-runtime'

async function getLatestPackageVersion(packageName: string) {
  const npmRegistryBase =
    process.env.npm_config_registry?.replace(/\/?$/, '/') ??
    'https://registry.npmjs.org/'
  const packageMetadataUrl = `${npmRegistryBase}${packageName}`
  let response: Response

  try {
    response = await fetch(packageMetadataUrl)
  } catch (error) {
    throw new Error(
      `Failed to fetch ${packageMetadataUrl} while resolving ${packageName}. Check your network connection and npm registry availability.`,
      { cause: error },
    )
  }

  if (!response.ok) {
    throw new Error(
      `Failed to fetch ${packageMetadataUrl} while resolving ${packageName}: npm registry responded with ${response.status} ${response.statusText || 'Unknown Status'}`,
    )
  }

  let packageMeta: PackageMeta

  try {
    packageMeta = (await response.json()) as PackageMeta
  } catch (error) {
    throw new Error(
      `Failed to parse npm registry metadata for ${packageName} from ${packageMetadataUrl}`,
      { cause: error },
    )
  }

  const latestVersion = packageMeta['dist-tags']?.latest

  if (typeof latestVersion !== 'string' || latestVersion.trim().length === 0) {
    throw new Error(
      `npm registry metadata for ${packageName} from ${packageMetadataUrl} did not include a latest dist-tag`,
    )
  }

  return latestVersion.trim()
}

export interface ResolvedRuntimePackage {
  version: string
  fromLocal: boolean
}

interface LocalPackageManifest {
  manifestPath: string
  version: string
  peerDependencies?: Record<string, unknown>
}

async function readLocalPackageManifest(
  manifestPath: string,
  expectedPackageName: string,
): Promise<LocalPackageManifest | undefined> {
  try {
    const manifest = asRecord(JSON.parse(await readFile(manifestPath, 'utf8')))
    if (
      manifest &&
      manifest.name === expectedPackageName &&
      typeof manifest.version === 'string' &&
      manifest.version.trim().length > 0
    ) {
      return {
        manifestPath: await realpath(manifestPath).catch(() =>
          resolve(manifestPath),
        ),
        version: manifest.version.trim(),
        peerDependencies: asRecord(manifest.peerDependencies),
      }
    }
  } catch {
    return undefined
  }
  return undefined
}

async function resolveLocalPackageManifestFromAnchor(
  packageName: string,
  anchorPath: string,
): Promise<LocalPackageManifest | undefined> {
  const projectRequire = createRequire(anchorPath)
  try {
    const manifestPath = projectRequire.resolve(`${packageName}/package.json`)
    return await readLocalPackageManifest(manifestPath, packageName)
  } catch (error) {
    if (
      (error as NodeJS.ErrnoException).code === 'ERR_PACKAGE_PATH_NOT_EXPORTED'
    ) {
      try {
        const entryPath = projectRequire.resolve(packageName)
        let dir = dirname(entryPath)
        while (true) {
          const manifest = await readLocalPackageManifest(
            join(dir, 'package.json'),
            packageName,
          )
          if (manifest) {
            return manifest
          }
          const parent = dirname(dir)
          if (parent === dir) {
            break
          }
          dir = parent
        }
      } catch {
        // Package could not be resolved from this anchor; try next or fall back.
      }
    }
  }
  return undefined
}

async function resolveLocalPackageVersion(
  packageName: string,
  anchorPaths: string[],
  requiredPeers?: Record<string, string>,
): Promise<string | undefined> {
  const seenAnchors = new Set<string>()
  const seenManifestPaths = new Set<string>()
  for (const anchorPath of anchorPaths) {
    const normalizedAnchor = resolve(anchorPath)
    if (seenAnchors.has(normalizedAnchor)) {
      continue
    }
    seenAnchors.add(normalizedAnchor)
    const manifest = await resolveLocalPackageManifestFromAnchor(
      packageName,
      normalizedAnchor,
    )
    if (!manifest || seenManifestPaths.has(manifest.manifestPath)) {
      continue
    }
    seenManifestPaths.add(manifest.manifestPath)
    if (requiredPeers) {
      let incompatible = false
      for (const [peerName, expectedVersion] of Object.entries(requiredPeers)) {
        const peerRange = manifest.peerDependencies?.[peerName]
        if (typeof peerRange !== 'string' || peerRange.trim().length === 0) {
          debug.warn(
            `Skipping local ${packageName}@${manifest.version}: missing peerDependencies[${JSON.stringify(peerName)}] (expected ${expectedVersion}); falling back to npm registry.`,
          )
          incompatible = true
          break
        }
        if (!satisfies(expectedVersion, peerRange)) {
          debug.warn(
            `Skipping local ${packageName}@${manifest.version}: peerDependencies[${JSON.stringify(peerName)}] (${JSON.stringify(peerRange)}) does not satisfy ${expectedVersion}; falling back to npm registry.`,
          )
          incompatible = true
          break
        }
      }
      if (incompatible) {
        continue
      }
    }
    return manifest.version
  }
  return undefined
}

export async function resolveRuntimePackageVersion(
  packageName: string,
  anchorPaths: string[],
  requiredPeers?: Record<string, string>,
): Promise<ResolvedRuntimePackage> {
  const localVersion = await resolveLocalPackageVersion(
    packageName,
    anchorPaths,
    requiredPeers,
  )
  if (localVersion) {
    debug('Resolved %s@%s locally', packageName, localVersion)
    return { version: localVersion, fromLocal: true }
  }
  const latestVersion = await getLatestPackageVersion(packageName)
  return { version: latestVersion, fromLocal: false }
}

/**
 * Format the `@napi-rs/wasm-runtime` dependency range for generated WASI
 * packages.
 *
 * When resolved from the project's local dependencies alongside a prerelease
 * `emnapi` (or when `@napi-rs/wasm-runtime` itself is a prerelease), pin the
 * exact version so generated packages do not drift to a newer patch targeting
 * a different emnapi prerelease. Otherwise keep the resolved minor (`~x.y.z`).
 */
export function formatWasmRuntimeDependencyVersion(
  resolved: ResolvedRuntimePackage,
  emnapiVersion: string,
): string {
  if (
    resolved.fromLocal &&
    (prerelease(emnapiVersion) !== null ||
      prerelease(resolved.version) !== null)
  ) {
    return resolved.version
  }
  return `~${resolved.version}`
}

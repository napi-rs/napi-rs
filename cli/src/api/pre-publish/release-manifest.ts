import { createRequire } from 'node:module'
import { isDeepStrictEqual } from 'node:util'

import { Range } from 'semver'

import {
  asRecord,
  emscriptenPackageLayout,
  WASI_BUFFER_DEPENDENCY,
  wasiPackageLayout,
  wasiTargetHasThreads,
  type Target,
} from '../../utils/index.js'

import { wasiRuntimeDependencies } from './runtime-imports.js'
import type { ReleasePackageManifest } from './shared.js'

const require = createRequire(import.meta.url)

export function validateExpectedReleasePackageManifest(
  packageJson: ReleasePackageManifest,
  packageFiles: string[],
  binaryName: string,
  target: Target,
  requireDirectBufferDependency: boolean,
  packagedRuntimeImports: Set<string>,
) {
  const layout =
    target.arch === 'wasm32'
      ? wasiPackageLayout(
          binaryName,
          target.platformArchABI,
          wasiTargetHasThreads(target),
        )
      : undefined
  const expectedMain =
    layout?.loader ?? `${binaryName}.${target.platformArchABI}.node`
  const expectedFiles = layout?.packageFiles ?? [expectedMain]

  assertManifestEntry(packageJson, 'main', expectedMain)

  if (layout) {
    validateWasiReleasePackageManifest(
      packageJson,
      requireDirectBufferDependency,
      packagedRuntimeImports,
    )
    assertManifestEntry(packageJson, 'types', layout.loaderTypeDef)
    assertManifestEntry(packageJson, 'browser', layout.browser)
    if (layout.exports) {
      assertManifestExports(packageJson, layout.exports)
    } else if (packageJson.exports !== undefined) {
      throw new Error(
        `Release package ${packageJson.name} must omit exports for its threaded WASI legacy entries`,
      )
    }
  }

  assertPublishesFiles(packageJson, packageFiles, expectedFiles)
}

/**
 * Mirrors the manifest `create-npm-dirs` writes for `wasm32-emscripten`: ESM
 * loaders, the Emscripten glue, and only `@emnapi/runtime` (plus
 * `@napi-rs/async-runtime` when a loader imports it).
 */
export function validateEmscriptenReleasePackageManifest(
  packageJson: ReleasePackageManifest,
  packageFiles: string[],
  binaryName: string,
  target: Target,
  supportsBrowser: boolean,
  packagedRuntimeImports: Set<string>,
) {
  const layout = emscriptenPackageLayout(
    binaryName,
    target.platformArchABI,
    supportsBrowser,
  )

  assertManifestEntry(packageJson, 'main', layout.loader)
  assertManifestEntry(packageJson, 'types', layout.loaderTypeDef)
  assertManifestEntry(packageJson, 'browser', layout.browser)
  if (packageJson.type !== 'module') {
    throw new Error(
      `Release package ${packageJson.name} must declare type module for its Emscripten JavaScript loaders`,
    )
  }
  if (packageJson.cpu !== undefined) {
    throw new Error(
      `Release package ${packageJson.name} must omit cpu: it is installed directly, and npm refuses a direct dependency for another cpu`,
    )
  }
  if (packageJson.os !== undefined) {
    throw new Error(
      `Release package ${packageJson.name} must omit os so Emscripten can run on any host operating system`,
    )
  }

  assertManifestExports(packageJson, layout.exports)

  const dependencies = asRecord(packageJson.dependencies) ?? {}
  requireExactDependency(
    packageJson.name,
    dependencies,
    '@emnapi/runtime',
    require('emnapi/package.json').version,
  )
  for (const dependency of [
    '@napi-rs/wasm-runtime',
    '@emnapi/core',
    'buffer',
  ]) {
    if (dependencies[dependency] !== undefined) {
      throw new Error(
        `Release package ${packageJson.name} must omit ${dependency}; Emscripten loaders do not import it`,
      )
    }
  }
  validateAsyncRuntimeDependency(
    packageJson.name,
    dependencies,
    packagedRuntimeImports,
  )

  assertPublishesFiles(packageJson, packageFiles, layout.packageFiles)
}

function validateWasiReleasePackageManifest(
  packageJson: ReleasePackageManifest,
  requireDirectBufferDependency: boolean,
  packagedRuntimeImports: Set<string>,
) {
  if (packageJson.type !== 'module') {
    throw new Error(
      `Release package ${packageJson.name} must declare type module for its WASI JavaScript loaders`,
    )
  }
  // Staging sets `cpu` from the configured targets. Accept both shapes here so
  // a dry run and a manifest from an older CLI validate the same way.
  if (
    packageJson.cpu !== undefined &&
    !isDeepStrictEqual(packageJson.cpu, ['wasm32'])
  ) {
    throw new Error(
      `Release package ${packageJson.name} must declare cpu ["wasm32"] or omit cpu`,
    )
  }
  if (packageJson.os !== undefined) {
    throw new Error(
      `Release package ${packageJson.name} must omit os so WASI can run on any host operating system`,
    )
  }

  const dependencies = asRecord(packageJson.dependencies)
  const declaredRuntimeDependencies = wasiRuntimeDependencies.filter(
    (dependency) => dependencies?.[dependency] !== undefined,
  )
  if (
    packagedRuntimeImports.size === 0 &&
    declaredRuntimeDependencies.length === 0
  ) {
    return
  }
  if (!dependencies) {
    throw new Error(
      `Release package ${packageJson.name} must declare WASI runtime dependencies`,
    )
  }

  requireRangeDependency(
    packageJson.name,
    dependencies,
    '@napi-rs/wasm-runtime',
  )

  const emnapiVersion = require('emnapi/package.json').version
  for (const dependency of ['@emnapi/core', '@emnapi/runtime']) {
    requireExactDependency(
      packageJson.name,
      dependencies,
      dependency,
      emnapiVersion,
    )
  }

  if (requireDirectBufferDependency) {
    requireExactDependency(
      packageJson.name,
      dependencies,
      'buffer',
      WASI_BUFFER_DEPENDENCY,
    )
  } else if (dependencies.buffer !== undefined) {
    throw new Error(
      `Release package ${packageJson.name} must omit buffer when its loaders do not import it`,
    )
  }

  validateAsyncRuntimeDependency(
    packageJson.name,
    dependencies,
    packagedRuntimeImports,
  )
}

function assertManifestEntry(
  packageJson: ReleasePackageManifest,
  field: 'browser' | 'main' | 'types',
  expected: string | undefined,
) {
  if (packageJson[field] !== expected) {
    throw new Error(
      `Release package ${packageJson.name} has stale ${field} entry ${String(packageJson[field])}; expected ${expected}`,
    )
  }
}

function assertManifestExports(
  packageJson: ReleasePackageManifest,
  expectedExports: Record<string, unknown>,
) {
  const exportsMap = asRecord(packageJson.exports)
  for (const [subpath, expectedExport] of Object.entries(expectedExports)) {
    if (!isDeepStrictEqual(exportsMap?.[subpath], expectedExport)) {
      throw new Error(
        `Release package ${packageJson.name} has a stale or invalid ${subpath} export`,
      )
    }
  }
}

function assertPublishesFiles(
  packageJson: ReleasePackageManifest,
  packageFiles: string[],
  expectedFiles: string[],
) {
  const missingFiles = expectedFiles.filter(
    (file) => !packageFiles.includes(file),
  )
  if (missingFiles.length > 0) {
    throw new Error(
      `Release package ${packageJson.name} does not publish required files: ${missingFiles.join(', ')}`,
    )
  }
}

// `create-npm-dirs` resolves the version from the registry rather than
// pinning it here, so only the range's shape can be checked. The require /
// forbid pair is what matters: an undeclared import breaks the published
// package at load, and a declared dependency no loader imports is dead
// weight on every consumer of this flavor.
function validateAsyncRuntimeDependency(
  packageName: string | undefined,
  dependencies: Record<string, unknown>,
  packagedRuntimeImports: Set<string>,
) {
  if (packagedRuntimeImports.has('@napi-rs/async-runtime')) {
    requireRangeDependency(packageName, dependencies, '@napi-rs/async-runtime')
  } else if (dependencies['@napi-rs/async-runtime'] !== undefined) {
    throw new Error(
      `Release package ${packageName} must omit @napi-rs/async-runtime when its loaders do not import it`,
    )
  }
}

function requireExactDependency(
  packageName: string | undefined,
  dependencies: Record<string, unknown>,
  dependency: string,
  expected: string,
) {
  const version = requireStringDependency(packageName, dependencies, dependency)
  if (version !== expected) {
    throw new Error(
      `Release package ${packageName} must declare ${dependency} ${expected}; found ${version}`,
    )
  }
}

function requireRangeDependency(
  packageName: string | undefined,
  dependencies: Record<string, unknown>,
  dependency: string,
) {
  const range = requireStringDependency(packageName, dependencies, dependency)
  try {
    new Range(range)
  } catch {
    throw new Error(
      `Release package ${packageName} has invalid ${dependency} dependency ${range}`,
    )
  }
}

function requireStringDependency(
  packageName: string | undefined,
  dependencies: Record<string, unknown>,
  dependency: string,
) {
  const version = dependencies[dependency]
  if (typeof version !== 'string' || version.trim().length === 0) {
    throw new Error(
      `Release package ${packageName} must declare dependency ${dependency}`,
    )
  }
  return version.trim()
}

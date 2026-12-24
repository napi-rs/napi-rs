import { createRequire } from 'node:module'
import { isDeepStrictEqual } from 'node:util'

import { Range } from 'semver'

import {
  emscriptenPackageLayout,
  wasiLoaderSuffix,
  wasiTargetHasThreads,
  type Target,
} from '../../utils/index.js'

import { wasiRuntimeDependencies } from './runtime-imports.js'
import { asRecord, type ReleasePackageManifest } from './shared.js'

const require = createRequire(import.meta.url)

const directBufferDependency = '^6.0.3'

export function validateExpectedReleasePackageManifest(
  packageJson: ReleasePackageManifest,
  packageFiles: string[],
  binaryName: string,
  target: Target,
  requireDirectBufferDependency: boolean,
  packagedRuntimeImports: Set<string>,
) {
  const isWasm = target.arch === 'wasm32'
  const artifactExtension = isWasm ? 'wasm' : 'node'
  const artifact = `${binaryName}.${target.platformArchABI}.${artifactExtension}`
  const expectedFiles = [artifact]
  const expectedMain = isWasm
    ? `${binaryName}.${wasiLoaderSuffix(target.platformArchABI)}.cjs`
    : artifact

  if (packageJson.main !== expectedMain) {
    throw new Error(
      `Release package ${packageJson.name} has stale main entry ${String(packageJson.main)}; expected ${expectedMain}`,
    )
  }

  if (isWasm) {
    validateWasiReleasePackageManifest(
      packageJson,
      requireDirectBufferDependency,
      packagedRuntimeImports,
    )
    const loaderSuffix = wasiLoaderSuffix(target.platformArchABI)
    const expectedTypes = `${binaryName}.${loaderSuffix}.d.cts`
    const expectedBrowser = `${binaryName}.${loaderSuffix}-browser.js`
    expectedFiles.push(expectedMain, expectedTypes, expectedBrowser)
    if (packageJson.types !== expectedTypes) {
      throw new Error(
        `Release package ${packageJson.name} has stale types entry ${String(packageJson.types)}; expected ${expectedTypes}`,
      )
    }
    if (packageJson.browser !== expectedBrowser) {
      throw new Error(
        `Release package ${packageJson.name} has stale browser entry ${String(packageJson.browser)}; expected ${expectedBrowser}`,
      )
    }
    if (wasiTargetHasThreads(target)) {
      expectedFiles.push('wasi-worker.mjs', 'wasi-worker-browser.mjs')
      if (packageJson.exports !== undefined) {
        throw new Error(
          `Release package ${packageJson.name} must omit exports for its threaded WASI legacy entries`,
        )
      }
    } else {
      const deferredEntry = `${binaryName}.${loaderSuffix}-deferred.js`
      const deferredTypeDef = `${binaryName}.${loaderSuffix}-deferred.d.ts`
      const wasmTypeDef = `${artifact}.d.ts`
      expectedFiles.push(deferredEntry, deferredTypeDef, wasmTypeDef)
      const exportsMap = asRecord(packageJson.exports)
      const expectedExports = {
        '.': {
          types: `./${expectedTypes}`,
          browser: `./${expectedBrowser}`,
          require: `./${expectedMain}`,
          default: `./${expectedMain}`,
        },
        './workerd': {
          types: `./${deferredTypeDef}`,
          default: `./${deferredEntry}`,
        },
        './wasm': {
          types: `./${wasmTypeDef}`,
          default: `./${artifact}`,
        },
        './wasm.wasm': {
          types: `./${wasmTypeDef}`,
          default: `./${artifact}`,
        },
        './package.json': './package.json',
      }
      for (const [subpath, expectedExport] of Object.entries(expectedExports)) {
        if (!isDeepStrictEqual(exportsMap?.[subpath], expectedExport)) {
          throw new Error(
            `Release package ${packageJson.name} has a stale or invalid ${subpath} export`,
          )
        }
      }
    }
  }

  const missingExpectedFiles = expectedFiles.filter(
    (file) => !packageFiles.includes(file),
  )
  if (missingExpectedFiles.length > 0) {
    throw new Error(
      `Release package ${packageJson.name} does not publish required files: ${missingExpectedFiles.join(', ')}`,
    )
  }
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
  const expectedMain = layout.loader
  const expectedTypes = layout.loaderTypeDef
  const expectedBrowser = layout.browser

  if (packageJson.main !== expectedMain) {
    throw new Error(
      `Release package ${packageJson.name} has stale main entry ${String(packageJson.main)}; expected ${expectedMain}`,
    )
  }
  if (packageJson.types !== expectedTypes) {
    throw new Error(
      `Release package ${packageJson.name} has stale types entry ${String(packageJson.types)}; expected ${expectedTypes}`,
    )
  }
  if (packageJson.browser !== expectedBrowser) {
    throw new Error(
      `Release package ${packageJson.name} has stale browser entry ${String(packageJson.browser)}; expected ${String(expectedBrowser)}`,
    )
  }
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

  const exportsMap = asRecord(packageJson.exports)
  for (const [subpath, expectedExport] of Object.entries(layout.exports)) {
    if (!isDeepStrictEqual(exportsMap?.[subpath], expectedExport)) {
      throw new Error(
        `Release package ${packageJson.name} has a stale or invalid ${subpath} export`,
      )
    }
  }

  const dependencies = asRecord(packageJson.dependencies) ?? {}
  const emnapiVersion = require('emnapi/package.json').version
  const runtimeVersion = requireStringDependency(
    packageJson.name,
    dependencies,
    '@emnapi/runtime',
  )
  if (runtimeVersion !== emnapiVersion) {
    throw new Error(
      `Release package ${packageJson.name} must declare @emnapi/runtime ${emnapiVersion}; found ${runtimeVersion}`,
    )
  }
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
  if (packagedRuntimeImports.has('@napi-rs/async-runtime')) {
    const asyncRuntimeVersion = requireStringDependency(
      packageJson.name,
      dependencies,
      '@napi-rs/async-runtime',
    )
    try {
      new Range(asyncRuntimeVersion)
    } catch {
      throw new Error(
        `Release package ${packageJson.name} has invalid @napi-rs/async-runtime dependency ${asyncRuntimeVersion}`,
      )
    }
  } else if (dependencies['@napi-rs/async-runtime'] !== undefined) {
    throw new Error(
      `Release package ${packageJson.name} must omit @napi-rs/async-runtime when its loaders do not import it`,
    )
  }

  const missingExpectedFiles = layout.packageFiles.filter(
    (file) => !packageFiles.includes(file),
  )
  if (missingExpectedFiles.length > 0) {
    throw new Error(
      `Release package ${packageJson.name} does not publish required files: ${missingExpectedFiles.join(', ')}`,
    )
  }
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

  const wasmRuntimeVersion = requireStringDependency(
    packageJson.name,
    dependencies,
    '@napi-rs/wasm-runtime',
  )
  try {
    new Range(wasmRuntimeVersion)
  } catch {
    throw new Error(
      `Release package ${packageJson.name} has invalid @napi-rs/wasm-runtime dependency ${wasmRuntimeVersion}`,
    )
  }

  const emnapiVersion = require('emnapi/package.json').version
  for (const dependency of ['@emnapi/core', '@emnapi/runtime']) {
    const dependencyVersion = requireStringDependency(
      packageJson.name,
      dependencies,
      dependency,
    )
    if (dependencyVersion !== emnapiVersion) {
      throw new Error(
        `Release package ${packageJson.name} must declare ${dependency} ${emnapiVersion}; found ${dependencyVersion}`,
      )
    }
  }

  if (requireDirectBufferDependency) {
    const bufferVersion = requireStringDependency(
      packageJson.name,
      dependencies,
      'buffer',
    )
    if (bufferVersion !== directBufferDependency) {
      throw new Error(
        `Release package ${packageJson.name} must declare buffer ${directBufferDependency}; found ${bufferVersion}`,
      )
    }
  } else if (dependencies.buffer !== undefined) {
    throw new Error(
      `Release package ${packageJson.name} must omit buffer when its loaders do not import it`,
    )
  }

  // `create-npm-dirs` resolves the version from the registry rather than
  // pinning it here, so only the range's shape can be checked. The require /
  // forbid pair is what matters: an undeclared import breaks the published
  // package at load, and a declared dependency no loader imports is dead
  // weight on every consumer of this flavor.
  if (packagedRuntimeImports.has('@napi-rs/async-runtime')) {
    const asyncRuntimeVersion = requireStringDependency(
      packageJson.name,
      dependencies,
      '@napi-rs/async-runtime',
    )
    try {
      new Range(asyncRuntimeVersion)
    } catch {
      throw new Error(
        `Release package ${packageJson.name} has invalid @napi-rs/async-runtime dependency ${asyncRuntimeVersion}`,
      )
    }
  } else if (dependencies['@napi-rs/async-runtime'] !== undefined) {
    throw new Error(
      `Release package ${packageJson.name} must omit @napi-rs/async-runtime when its loaders do not import it`,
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

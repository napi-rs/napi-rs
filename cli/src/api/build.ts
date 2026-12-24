import { existsSync } from 'node:fs'
import { resolve } from 'node:path'

import {
  cargoTargetTriple,
  parseMetadata,
  readNapiConfig,
  type Target,
  WASI_ARTIFACT_METADATA_PREFIX,
} from '../utils/index.js'

import { Builder } from './build/builder.js'
import { resolveTarget } from './build/cargo-options.js'
import {
  validateCrossCompileFlags,
  validateNapiCrossHost,
  validateNapiCrossSupport,
} from './build/cross-compile.js'
import { debug } from './build/log.js'
import {
  type BuildOptions,
  type ParsedBuildOptions,
  resolveBuildFormat,
} from './build/options.js'

export {
  type AsyncRuntimeHostContractInput,
  checkAsyncRuntimeHostContract,
} from './build/async-runtime-host.js'
export {
  bindingTargetDeclarationPredicate,
  ensureBindingTargetDeclaration,
} from './build/binding-target.js'
export {
  stripWindowsVerbatimPrefix,
  compareCodeUnits,
  toWorkspaceRelativePath,
  normalizeWorkspacePackageId,
  getCargoDependencyGraphFingerprint,
} from './build/cargo-fingerprint.js'
export {
  hasCargoTargetSelection,
  resolveCargoTargetDir,
} from './build/cargo-options.js'
export {
  validateCrossCompileFlags,
  validateNapiCrossSupport,
} from './build/cross-compile.js'
export {
  EMNAPI_WASI_SDK_34_LINK_DIR,
  type EmnapiLinkDirSelection,
  selectEmnapiLinkDir,
  createWasiCompilerFlags,
} from './build/env/wasi.js'
export {
  type WriteJsBindingOptions,
  writeJsBinding,
} from './build/js-binding.js'
export {
  napiCrossToolchainEnvs,
  resolveNapiCrossHostTriple,
} from './build/napi-cross.js'
export { type BuildFormat, resolveBuildFormat } from './build/options.js'
export { createArtifactDestinationName } from './build/output-paths.js'
export {
  prepareWasiBindingTypeDef,
  type GenerateTypeDefOptions,
  generateTypeDef,
} from './build/type-def.js'
export {
  getArtifactLockDir,
  getTypeDefCacheFolder,
  snapshotTypeDefFolder,
  restoreTypeDefFolder,
} from './build/type-def-cache.js'
export {
  selectWasiBrowserTarget,
  createWasiBrowserEntry,
  createWasiDeferredBindingTypeDef,
  collectStaleWasiBuildOutputNames,
} from './build/wasi-outputs.js'
export {
  isWasmDebugSection,
  removeWasmCustomSection,
  type WasiBinaryMemoryInfo,
  inspectWasiBinaryMemory,
  type VerifyWasiReactorOptions,
  verifyWasiReactor,
} from './build/wasm-binary.js'
export {
  type WasiStackSizeSource,
  type ResolvedWasmStackSize,
  type ResolvedWasmMemory,
  resolveWasmMemory,
  resolveEmscriptenMemoryBytes,
  resolveWasmStackSize,
} from './build/wasm-memory.js'
export { createWatchStderrWriter, attachWatchStderr } from './build/watch.js'

export { WASI_ARTIFACT_METADATA_PREFIX }

/** Build the configured NAPI-RS crate and generate its output artifacts. */
export async function buildProject(rawOptions: BuildOptions) {
  debug('napi build command receive options: %O', rawOptions)

  const options: ParsedBuildOptions = {
    dtsCache: true,
    ohosSign: true,
    ...rawOptions,
    format: resolveBuildFormat(rawOptions),
    cwd: rawOptions.cwd ?? process.cwd(),
  }

  // Reject invalid cross-compilation flag combinations before anything with
  // a side effect runs (`cargo metadata`, cargo binary auto-installs,
  // toolchain downloads, ...), so the user always gets the validation error
  // rather than an unrelated failure from those steps.
  validateCrossCompileFlags(options)
  let requestedTarget: Target | undefined
  if (options.useNapiCross) {
    // Check the host constraint before resolving the target: without an
    // explicit `--target` (or `CARGO_BUILD_TARGET`) the target resolution
    // spawns `rustc -vV`, and on an unsupported host without Rust on the
    // `PATH` that spawn failure would mask the actual validation error.
    validateNapiCrossHost()
    requestedTarget = resolveTarget(options.target)
    validateNapiCrossSupport(requestedTarget.triple)
  }

  const resolvePath = (...paths: string[]) => resolve(options.cwd, ...paths)

  const manifestPath = resolvePath(options.manifestPath ?? 'Cargo.toml')
  if (!existsSync(manifestPath)) {
    throw new Error(`No crate found in manifest: ${manifestPath}`)
  }
  requestedTarget ??= resolveTarget(options.target)
  // `parseTriple` canonicalizes legacy spellings (e.g. `wasm32-wasi` ->
  // `wasm32-wasip1-threads`) the same way the build's own target resolution
  // does. `--cross-compile` routes non-Windows targets through
  // `cargo zigbuild`, which hands Cargo only the part before the first dot of
  // `--target`; filter the resolve for that same spelling. Every other build
  // mode gives Cargo the requested target verbatim.
  const cargoTriple =
    options.crossCompile && requestedTarget.platform !== 'win32'
      ? cargoTargetTriple(requestedTarget.triple)
      : requestedTarget.triple
  const metadata = await parseMetadata(manifestPath, {
    cwd: options.cwd,
    featurePackage: options.package,
    features: options.features,
    allFeatures: options.allFeatures,
    noDefaultFeatures: options.noDefaultFeatures,
    cargoOptions: options.cargoOptions,
    filterPlatform: cargoTriple,
  })

  const crate = metadata.packages.find((p) => {
    // package with given name
    if (options.package) {
      return p.name === options.package
    } else {
      return p.manifest_path === manifestPath
    }
  })

  if (!crate) {
    throw new Error(
      'Unable to find crate to build. It seems you are trying to build a crate in a workspace, try using `--package` option to specify the package to build.',
    )
  }
  const config = await readNapiConfig(
    resolvePath(options.packageJsonPath ?? 'package.json'),
    options.configPath ? resolvePath(options.configPath) : undefined,
  )

  const builder = new Builder(metadata, crate, config, options, requestedTarget)

  return builder.build()
}

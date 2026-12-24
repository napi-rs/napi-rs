import { execFileSync, spawn } from 'node:child_process'
import { createHash, randomUUID } from 'node:crypto'
import { existsSync, mkdirSync, readFileSync, statSync } from 'node:fs'
import { mkdtemp as mkdtempAsync, rm } from 'node:fs/promises'
import { createRequire } from 'node:module'
import { homedir } from 'node:os'
import {
  basename,
  dirname,
  isAbsolute,
  join,
  parse,
  relative,
  resolve,
  sep,
} from 'node:path'

import * as colors from 'colorette'
import { gte } from 'semver'

import {
  cargoTargetTriple,
  collectFeatureSelection,
  commitFileSystemTransaction,
  copyFileAtomic,
  type Crate,
  DEFAULT_TYPE_DEF_HEADER,
  emscriptenEnvironmentSupportsBrowser,
  emscriptenPackageLayout,
  fileExists,
  getNapiDeriveDependentCrates,
  getPackageReconciliationRoot,
  getTargetLinker,
  isWasmArtifact,
  mkdirAsync,
  type NapiConfig,
  normalizeFallbackBinding,
  parseTriple,
  readFileAsync,
  rebaseDeclarationSpecifiers,
  removeNodeStreamWebTypeImports,
  checkSelfsign,
  signFileAtomic,
  type Target,
  targetToEnvVar,
  tryInstallCargoBinary,
  unlinkAsync,
  wasiLoaderSuffix,
  wasiTargetHasThreads,
  writeFileAtomic,
  withFileSystemReconciliation,
  readdirAsync,
  type CargoWorkspaceMetadata,
} from '../../utils/index.js'
import {
  appendEmscriptenLoaderDeclarations,
  assertBindingTargetIdentFree,
  createEmscriptenBrowserBinding,
  createEmscriptenDeferredBinding,
  createEmscriptenDeferredBindingTypeDef,
  createEmscriptenNodeBinding,
  patchEmscriptenGlueJs,
} from '../templates/index.js'
import {
  createWasiBinding,
  createWasiBrowserBinding,
  createWasiDeferredBrowserBinding,
} from '../templates/load-wasi-template.js'
import {
  createWasiBrowserWorkerBinding,
  WASI_WORKER_TEMPLATE,
} from '../templates/wasi-worker-template.js'

import { checkAsyncRuntimeHostContract } from './async-runtime-host.js'
import {
  bindingTargetDeclarationPredicate,
  ensureBindingTargetDeclaration,
} from './binding-target.js'
import {
  canonicalizeNearestExistingPrefix,
  compareCodeUnits,
  getCargoDependencyGraphFingerprint,
} from './cargo-fingerprint.js'
import {
  hasCargoTargetSelection,
  type RequiredFlag,
  resolveCargoTargetDir,
  resolveTarget,
  withMissingFlags,
} from './cargo-options.js'
import {
  validateCrossCompileFlags,
  validateNapiCrossSupport,
} from './cross-compile.js'
import {
  createWasiCompilerFlags,
  EMNAPI_WASI_SDK_34_LINK_DIR,
  envBoolean,
  selectEmnapiLinkDir,
} from './env/wasi.js'
import { writeJsBinding } from './js-binding.js'
import { debug } from './log.js'
import {
  napiCrossToolchainEnvs,
  resolveNapiCrossHostTriple,
} from './napi-cross.js'
import type { Output, ParsedBuildOptions } from './options.js'
import {
  assertWritableOutputDestination,
  collectFilesRecursively,
  commonPathAncestor,
  createArtifactDestinationName,
  resolveManagedOutputPath,
} from './output-paths.js'
import {
  type CargoConfigFingerprint,
  FORCE_BUILD_INVALIDATED_FILE,
  FORCE_BUILD_TOKENS_FILE,
  forceBuildEnvKey,
  getArtifactLockDir,
  getTypeDefCacheFolder,
  OBSERVED_EMITTED_CRATES_FILE,
  readForceBuildTokens,
  readInvalidatedTypeDefCrates,
  readObservedEmittedCrates,
  restoreTypeDefFolder,
  snapshotTypeDefFolder,
} from './type-def-cache.js'
import { generateTypeDef, prepareWasiBindingTypeDef } from './type-def.js'
import {
  collectStaleWasiBuildOutputNames,
  createWasiArtifactMetadata,
  createWasiBrowserEntry,
  createWasiDeferredBindingTypeDef,
  MANAGED_WASI_FLAVORS,
  parseExistingWasiArtifactMetadata,
  selectWasiBrowserTarget,
  type WasiBindingMetadata,
} from './wasi-outputs.js'
import {
  isWasmDebugSection,
  removeWasmCustomSection,
  verifyWasiReactor,
  type VerifyWasiReactorOptions,
} from './wasm-binary.js'
import {
  type ResolvedWasmStackSize,
  resolveEmscriptenMemoryBytes,
  resolveWasmMemory,
  resolveWasmStackSize,
  validateWasmStackSizeBytes,
} from './wasm-memory.js'
import { attachWatchStderr, createWatchStderrWriter } from './watch.js'

const require = createRequire(import.meta.url)

// Oldest emnapi whose Emscripten JS library links with current emcc.
const MIN_EMSCRIPTEN_EMNAPI_VERSION = '2.0.0-beta.2'

export class Builder {
  private readonly args: string[] = []
  private readonly envs: Record<string, string> = {}
  private readonly outputs: Output[] = []

  private readonly target: Target
  /**
   * The triple Cargo actually compiles to. When `--cross-compile` routes
   * the build through `cargo zigbuild`, cargo-zigbuild splits
   * `x86_64-unknown-linux-gnu.2.27` at the first dot: Cargo builds
   * `x86_64-unknown-linux-gnu` and only zig sees the suffix, so
   * Cargo-facing paths and env keys use the base triple while `this.target`
   * keeps the requested spelling for `zigbuild --target`.
   */
  private readonly cargoTriple: string
  private readonly crateDir: string
  private readonly finalOutputDir: string
  private outputDir: string
  private readonly reconciliationRoot: string
  private readonly targetDir: string
  private readonly napiDeriveDependentCrates: Crate[]
  private readonly enableTypeDef: boolean = false
  private readonly stagedOutputDestinations = new Map<string, string>()
  private ephemeralTypeDefFolder: string | undefined
  private typeDefContent: string | undefined
  private typeDefWithTypeImports: string | undefined
  private resolvedWasmStackSize: ResolvedWasmStackSize | undefined
  /**
   * The `.d.ts` header this build rendered, so `writeWasiBindingForTarget` can
   * tell a `__napiBindingTarget` declaration the header owns from one typegen
   * wrote. `undefined` until typegen runs, and for a build with no typegen.
   */
  private typeDefRenderedHeader: string | undefined

  constructor(
    private readonly metadata: CargoWorkspaceMetadata,
    private readonly crate: Crate,
    private readonly config: NapiConfig,
    private readonly options: ParsedBuildOptions,
    requestedTarget?: Target,
  ) {
    const requested = requestedTarget ?? resolveTarget(options.target)
    // `cargo zigbuild` is only the `-x` route for non-Windows targets —
    // win32 ones go to `cargo xwin` (or plain `cargo build` on a Windows
    // host), which forward `--target` verbatim — so only the zigbuild route
    // splits the requested spelling.
    this.cargoTriple =
      options.crossCompile && requested.platform !== 'win32'
        ? cargoTargetTriple(requested.triple)
        : requested.triple
    // Platform/arch/abi describe the triple Cargo compiles, so artifact
    // names, `--platform` naming, and platform dispatch agree with the
    // directory Cargo writes to. Only the zigbuild suffix needs this —
    // every other build mode passes the requested triple verbatim.
    this.target =
      this.cargoTriple === requested.triple
        ? requested
        : { ...parseTriple(this.cargoTriple), triple: requested.triple }
    this.crateDir = parse(crate.manifest_path).dir
    this.finalOutputDir = resolve(
      this.options.cwd,
      options.outputDir ?? this.crateDir,
    )
    this.outputDir = this.finalOutputDir
    this.reconciliationRoot = getPackageReconciliationRoot(
      this.options.cwd,
      this.options.packageJsonPath,
    )
    this.targetDir = resolveCargoTargetDir({
      targetDir: options.targetDir,
      cargoOptions: options.cargoOptions,
      cwd: this.options.cwd,
      metadataTargetDirectory: metadata.target_directory,
    })
    this.napiDeriveDependentCrates = getNapiDeriveDependentCrates(
      metadata,
      crate.id,
      collectFeatureSelection({
        features: options.features,
        allFeatures: options.allFeatures,
        noDefaultFeatures: options.noDefaultFeatures,
        cargoOptions: options.cargoOptions,
      }),
    )
    this.enableTypeDef =
      !this.options.binaryOnly &&
      Boolean(this.cdyLibName) &&
      this.napiDeriveDependentCrates.length > 0

    if (
      !this.options.binaryOnly &&
      Boolean(this.cdyLibName) &&
      !this.enableTypeDef
    ) {
      const requirementWarning =
        '`napi-derive` crate is not used or `type-def` feature is not enabled for `napi-derive` crate'
      debug.warn(
        `${requirementWarning}. Will skip binding generation for \`.node\`, \`.wasi\` and \`.d.ts\` files.`,
      )

      if (
        this.options.dts ||
        this.options.dtsHeader ||
        this.config.dtsHeader ||
        this.config.dtsHeaderFile
      ) {
        debug.warn(
          `${requirementWarning}. \`dts\` related options are enabled but will be ignored.`,
        )
      }
    }
  }

  get cdyLibName() {
    if (this.options.bin) {
      return
    }
    return this.crate.targets.find((t) => t.crate_types.includes('cdylib'))
      ?.name
  }

  get binName() {
    return (
      this.options.bin ??
      // only available if not cdylib or bin name specified
      (this.cdyLibName
        ? null
        : this.crate.targets.find((t) => t.crate_types.includes('bin'))?.name)
    )
  }

  async build() {
    // Backstop only: `buildProject()` already validated these before running
    // anything with a side effect (see the top of `buildProject`). Kept here
    // so a directly constructed `Builder` cannot skip the validation.
    validateCrossCompileFlags(this.options)
    if (this.options.useNapiCross) {
      validateNapiCrossSupport(this.target.triple)
    }

    if (this.options.bin) {
      debug.warn(
        `Building Cargo binary target ${this.binName}; the result will be an executable, not a Node.js addon.`,
      )
    } else if (!this.cdyLibName) {
      const warning =
        'Missing `crate-type = ["cdylib"]` in [lib] config. The build result will not be available as node addon.'

      if (this.binName) {
        debug.warn(warning)
      } else {
        throw new Error(warning)
      }
    }

    try {
      this.pickBinary()
        .setPackage()
        .setFeatures()
        .setTarget()
        .pickCrossToolchain()
      await this.setEnvs()
      return this.setBypassArgs().exec()
    } catch (error) {
      await this.cleanupEphemeralTypeDefFolder()
      throw error
    }
  }

  private pickCrossToolchain() {
    if (!this.options.useNapiCross) {
      return this
    }

    // Resolved outside the toolchain `try` below: a missing or broken
    // `rustc` only warns and falls back to a cross build, and must not be
    // reported as a download or network failure.
    const hostTriple = resolveNapiCrossHostTriple(this.options.cwd)

    try {
      const { version, download } = require('@napi-rs/cross-toolchain')

      const toolchainPath = join(
        homedir(),
        '.napi-rs',
        'cross-toolchain',
        version,
        this.target.triple,
      )
      mkdirSync(toolchainPath, { recursive: true })
      if (existsSync(join(toolchainPath, 'package.json'))) {
        debug(`Toolchain ${toolchainPath} exists, skip extracting`)
      } else {
        const tarArchive = download(process.arch, this.target.triple)
        tarArchive.unpack(toolchainPath)
      }
      Object.assign(
        this.envs,
        napiCrossToolchainEnvs(
          toolchainPath,
          this.target.triple,
          process.env,
          hostTriple,
        ),
      )
    } catch (e) {
      throw new Error(
        `Failed to set up the \`--use-napi-cross\` toolchain for ${this.target.triple}: ${(e as Error).message}. Check filesystem permissions and network connectivity to the npm registry, then retry, or use \`--cross-compile\` (\`-x\`) / \`--use-cross\` instead.`,
        { cause: e },
      )
    }
    return this
  }

  private exec() {
    debug(`Start building crate: ${this.crate.name}`)
    debug('  %i', `cargo ${this.args.join(' ')}`)

    const controller = new AbortController()

    const watch = this.options.watch
    const watchPostBuilds = new Set<Promise<unknown>>()
    const runCargo = (extraEnvs?: Record<string, string>) =>
      new Promise<void>((resolve, reject) => {
        const cargoOverride = process.env.CARGO
        if (
          cargoOverride &&
          (this.options.useCross || this.options.crossCompile)
        ) {
          const expectedBinary = this.options.useCross ? 'cross' : 'cargo'
          const requestedFlag = this.options.useCross
            ? '`--use-cross`'
            : '`--cross-compile` (`-x`)'
          debug.warn(
            `The \`CARGO\` environment variable is set to \`${cargoOverride}\`; it will be spawned instead of the \`${expectedBinary}\` binary that ${requestedFlag} relies on. Unset \`CARGO\` if this is not intended.`,
          )
        }
        if (controller.signal.aborted) {
          reject(
            new Error('Build failed with error: The operation was aborted', {
              cause: controller.signal.reason,
            }),
          )
          return
        }
        const command =
          cargoOverride ?? (this.options.useCross ? 'cross' : 'cargo')
        const spawnEnv: NodeJS.ProcessEnv = {
          ...process.env,
          ...this.envs,
          ...extraEnvs,
        }
        if (!this.enableTypeDef) {
          // Do not let an inherited parent-shell `NAPI_TYPE_DEF_TMP_FOLDER`
          // cause linked library crates to emit into an unrelated folder on
          // `--bin` or type-def-disabled builds.
          delete spawnEnv.NAPI_TYPE_DEF_TMP_FOLDER
        }
        const buildProcess = spawn(command, this.args, {
          env: spawnEnv,
          stdio: watch ? ['inherit', 'inherit', 'pipe'] : 'inherit',
          cwd: this.options.cwd,
          signal: controller.signal,
        })

        let processError: Error | undefined
        const watchStderrWriter = buildProcess.stderr
          ? createWatchStderrWriter()
          : undefined
        buildProcess.once('close', (code) => {
          watchStderrWriter?.dispose()
          if (processError) {
            reject(
              new Error(`Build failed with error: ${processError.message}`, {
                cause: processError,
              }),
            )
            return
          }
          if (code === 0) {
            debug('%i', `Build crate ${this.crate.name} successfully!`)
            resolve()
          } else {
            reject(new Error(`Build failed with exit code ${code}`))
          }
        })

        buildProcess.once('error', (e) => {
          // On abort, Node emits `AbortError` immediately after signalling the
          // child — before Cargo (and its rustc subprocesses) has actually
          // exited. Defer rejecting until `close` so locks stay held and
          // rollback/cleanup never race with a dying writer.
          if (
            buildProcess.pid !== undefined &&
            buildProcess.exitCode === null &&
            buildProcess.signalCode === null
          ) {
            processError = e
            return
          }
          watchStderrWriter?.dispose()
          reject(
            new Error(`Build failed with error: ${e.message}`, { cause: e }),
          )
        })

        // watch mode only, they are piped through stderr
        if (buildProcess.stderr && watchStderrWriter) {
          attachWatchStderr(
            buildProcess.stderr,
            (output) => {
              watchStderrWriter.write(output)
            },
            () => {
              const postBuildTask = this.postBuild().catch(() => {})
              watchPostBuilds.add(postBuildTask)
              void postBuildTask.finally(() => {
                watchPostBuilds.delete(postBuildTask)
              })
            },
          )
        }
      })

    // The type-def cache folder is keyed on workspace-relative inputs, so
    // checkouts of one workspace sharing a CARGO_TARGET_DIR (e.g. git
    // worktrees) share it, along with Cargo's artifacts. Cargo's own lock
    // ends when Cargo exits, and the post-build lock is per package
    // directory, so without this another checkout's build could rewrite the
    // artifact or the intermediate type defs between this Cargo run and the
    // post-build that reads them. Hold locks in strict order:
    //   artifactLockDir -> sharedTypeDefFolder -> Cargo .cargo-lock ->
    //   reconciliationRoot -> transactionRoot
    // `abort()` while waiting stops the wait, releases any lock taken so far
    // and rejects without running Cargo; once the build has started, an abort
    // is reported as it was without the lock (Cargo is killed, a finished
    // post-build still publishes).
    // Watch mode re-runs post-build for the whole session, so it keeps the
    // post-build lock only and uses a per-checkout folder instead; a
    // `--no-dts-cache` folder is unique to this build and needs no typedef
    // folder lock (though it still serializes on `artifactLockDir`).
    const [srcName] = this.getArtifactNames()
    const artifactLockDir =
      !watch && srcName
        ? getArtifactLockDir({
            targetDir: this.targetDir,
            cargoTriple: this.cargoTriple,
            profile: this.getArtifactProfile(),
            srcName,
          })
        : undefined
    const sharedTypeDefFolder =
      !watch && this.enableTypeDef && Boolean(this.options.dtsCache)
        ? this.envs.NAPI_TYPE_DEF_TMP_FOLDER
        : undefined
    const lockPaths = [artifactLockDir, sharedTypeDefFolder].filter(
      (path): path is string => path !== undefined,
    )

    const runBuild = async () => {
      const typeDefTmpFolder = this.enableTypeDef
        ? this.envs.NAPI_TYPE_DEF_TMP_FOLDER
        : undefined
      const forceBuild = typeDefTmpFolder
        ? await this.prepareForceBuildEnvs(
            typeDefTmpFolder,
            Boolean(this.options.dtsCache),
          )
        : undefined
      if (forceBuild && Object.keys(forceBuild.envs).length > 0) {
        debug('Set force-build envs: ')
        Object.entries(forceBuild.envs).forEach(([k, v]) => {
          debug('  %i', `${k}=${v}`)
        })
      }

      const snapshot = sharedTypeDefFolder
        ? await snapshotTypeDefFolder(sharedTypeDefFolder)
        : undefined

      try {
        if (sharedTypeDefFolder && forceBuild?.invalidatedCrateNames.length) {
          // Remove restored files for invalidated crates before invoking Cargo
          // so that if an invalidated crate now expands zero `#[napi]` items,
          // finalization creates an empty marker instead of keeping stale
          // restored declarations. (Snapshot still holds them for rollback.)
          for (const crateName of forceBuild.invalidatedCrateNames) {
            await this.unlinkIfExists(join(sharedTypeDefFolder, crateName))
          }
        }
        await runCargo(forceBuild?.envs)
      } catch (error) {
        if (sharedTypeDefFolder && snapshot) {
          try {
            // On abort, a `$CARGO` wrapper or Windows `TerminateProcess` may
            // leave a dying compiler child still writing briefly after `close`;
            // invalidate all expected crates ahead of rollback so the next
            // build always rotates tokens and regenerates fresh declarations.
            const extraInvalidated = controller.signal.aborted
              ? this.napiDeriveDependentCrates.map((crate) => crate.name)
              : []
            await restoreTypeDefFolder(
              sharedTypeDefFolder,
              snapshot,
              extraInvalidated,
            )
          } catch (restoreError) {
            debug.warn(
              `Failed to restore type-def cache folder ${sharedTypeDefFolder}: ${(restoreError as Error).message}`,
            )
          }
        }
        throw error
      }

      if (sharedTypeDefFolder) {
        await this.finalizeCachedTypeDefFolder(
          sharedTypeDefFolder,
          snapshot,
          forceBuild?.nextTokens ?? {},
          forceBuild?.shouldPersistTokens ?? false,
          forceBuild?.invalidatedFileExists ?? false,
        )
      }

      return this.postBuild()
    }

    let buildStarted = false
    const lockOptions = {
      lockAcquisitionTimeout: Number.POSITIVE_INFINITY,
      signal: controller.signal,
    }
    const acquireLocks = async (index: number): Promise<Output[]> => {
      if (index === lockPaths.length) {
        buildStarted = true
        return runBuild()
      }
      const lockPath = lockPaths[index]
      if (lockPath === artifactLockDir) {
        controller.signal.throwIfAborted()
        await mkdirAsync(artifactLockDir, { recursive: true })
      }
      return withFileSystemReconciliation(
        lockPath,
        () => acquireLocks(index + 1),
        lockOptions,
      )
    }

    const task = (
      lockPaths.length > 0
        ? acquireLocks(0).catch((error: unknown) => {
            if (!buildStarted && controller.signal.aborted) {
              throw new Error('Build aborted', {
                cause: error,
              })
            }
            throw error
          })
        : runBuild()
    ).finally(async () => {
      while (watchPostBuilds.size > 0) {
        await Promise.allSettled(watchPostBuilds)
      }
      await this.cleanupEphemeralTypeDefFolder()
    })

    return {
      task,
      abort: () => controller.abort(),
    }
  }

  private async collectStaleBuildOutputPaths() {
    const stalePaths = new Set<string>()
    const managedRootEntries = await this.readManagedWasiRootEntries()

    for (const name of collectStaleWasiBuildOutputNames(
      this.config.binaryName,
      this.target,
      this.config.targets,
    )) {
      stalePaths.add(join(this.outputDir, name))
    }
    const hasWasiOutput =
      this.target.platform === 'wasi' ||
      this.config.targets.some((target) => target.platform === 'wasi') ||
      managedRootEntries.size > 0
    if (hasWasiOutput) {
      stalePaths.add(join(this.outputDir, 'browser.js'))
      stalePaths.add(join(this.outputDir, `${this.config.binaryName}.wasm`))
      stalePaths.add(
        join(this.outputDir, `${this.config.binaryName}.debug.wasm`),
      )
      if (this.options.platform && !this.options.noJsBinding) {
        stalePaths.add(
          join(this.outputDir, this.options.jsBinding ?? 'index.js'),
        )
      }
    }
    for (const entry of managedRootEntries) {
      stalePaths.add(
        resolveManagedOutputPath(this.outputDir, entry, 'WASI root entry'),
      )
    }
    if (this.target.platform === 'emscripten') {
      // Removed unless this build writes them again (e.g. after switching
      // `environment` from 'web,node' to 'node').
      const loaderSuffix = wasiLoaderSuffix(this.target.platformArchABI)
      stalePaths.add(
        join(
          this.outputDir,
          `${this.config.binaryName}.${loaderSuffix}-browser.js`,
        ),
      )
    }

    return stalePaths
  }

  private async unlinkIfExists(path: string) {
    try {
      await unlinkAsync(path)
    } catch (error) {
      if ((error as NodeJS.ErrnoException).code !== 'ENOENT') {
        throw error
      }
    }
  }

  private async readManagedWasiRootEntries() {
    const entries = new Set<string>()
    for (const { loaderSuffix } of MANAGED_WASI_FLAVORS) {
      const path = join(
        this.outputDir,
        `${this.config.binaryName}.${loaderSuffix}.cjs`,
      )
      if (!(await fileExists(path))) {
        continue
      }
      const metadata = parseExistingWasiArtifactMetadata(
        await readFileAsync(path, 'utf8'),
      )
      for (const entry of metadata?.managedRootEntries ?? []) {
        entries.add(entry)
      }
    }
    return entries
  }

  /**
   * Whether this build writes a wasm loader set: always for an Emscripten or
   * WASI build. A declared WASI target is not enough: a non-WASI build only
   * regenerates the flavors whose previous loader metadata is still on disk and
   * skips the rest, so a configured-but-never-built flavor leaves no loader to
   * carry `__napiBindingTarget`.
   *
   * Safe to call from {@link Builder.generateTypeDef}: the metadata probe reads
   * `finalOutputDir`, which the staging swap never touches, and nothing writes
   * those files between this probe and `writeWasiBinding`.
   */
  private async willEmitWasmLoader() {
    if (
      this.target.platform === 'wasi' ||
      this.target.platform === 'emscripten'
    ) {
      return true
    }
    for (const wasiTarget of this.config.targets.filter(
      (target) => target.platform === 'wasi',
    )) {
      if (await this.readExistingWasiBindingMetadata(wasiTarget)) {
        return true
      }
    }
    return false
  }

  private async readExistingWasiBindingMetadata(wasiTarget: Target) {
    const loaderSuffix = wasiLoaderSuffix(wasiTarget.platformArchABI)
    const bindingPath = join(
      this.finalOutputDir,
      `${this.config.binaryName}.${loaderSuffix}.cjs`,
    )
    const bindingTypeDefPath = join(
      this.finalOutputDir,
      `${this.config.binaryName}.${loaderSuffix}.d.cts`,
    )
    if (
      !(await fileExists(bindingPath)) ||
      !(await fileExists(bindingTypeDefPath))
    ) {
      return undefined
    }
    const artifactMetadata = parseExistingWasiArtifactMetadata(
      await readFileAsync(bindingPath, 'utf8'),
    )
    if (artifactMetadata?.exports === undefined) {
      return undefined
    }
    return {
      exports: artifactMetadata.exports,
      bindingTypeDef: await readFileAsync(bindingTypeDefPath, 'utf8'),
    }
  }

  private pickBinary() {
    let set = false
    if (this.options.watch) {
      if (process.env.CI) {
        debug.warn('Watch mode is not supported in CI environment')
      } else {
        debug('Use %i', 'cargo-watch')
        tryInstallCargoBinary('cargo-watch', 'watch')
        // yarn napi watch --target x86_64-unknown-linux-gnu
        // ===>
        // cargo watch [...] -- cargo build --target x86_64-unknown-linux-gnu
        this.args.push(
          'watch',
          '--why',
          '-i',
          '*.{js,ts,node}',
          '-w',
          this.crateDir,
          '--',
          'cargo',
          'build',
        )
        set = true
      }
    }

    if (this.options.crossCompile) {
      if (this.target.platform === 'win32') {
        if (process.platform === 'win32') {
          debug.warn(
            'You are trying to cross compile to win32 platform on win32 platform which is unnecessary.',
          )
        } else {
          // use cargo-xwin to cross compile to win32 platform
          debug('Use %i', 'cargo-xwin')
          tryInstallCargoBinary('cargo-xwin', 'xwin')
          this.args.push('xwin', 'build')
          if (this.target.arch === 'ia32') {
            this.envs.XWIN_ARCH = 'x86'
          }
          set = true
        }
      } else {
        // use cargo-zigbuild to cross compile to other platforms
        debug('Use %i', 'cargo-zigbuild')
        tryInstallCargoBinary('cargo-zigbuild', 'zigbuild')
        this.args.push('zigbuild')
        set = true
      }
    }

    if (!set) {
      this.args.push('build')
    }
    return this
  }

  private setPackage() {
    const args = []

    if (this.options.package) {
      args.push('--package', this.options.package)
    }

    if (this.binName) {
      args.push('--bin', this.binName)
    } else if (
      this.target.platform === 'emscripten' &&
      this.cdyLibName &&
      !hasCargoTargetSelection(this.options.cargoOptions)
    ) {
      // napi-build's link args (including `-o <lib>.mjs`) also reach the
      // package's bin targets; build only the lib so a bin cannot overwrite
      // the addon.
      args.push('--lib')
    }

    if (args.length) {
      debug('Set package flags: ')
      debug('  %O', args)
      this.args.push(...args)
    }

    return this
  }

  private setTarget() {
    debug('Set compiling target to: ')
    debug('  %i', this.target.triple)

    this.args.push('--target', this.target.triple)

    return this
  }

  private async setEnvs() {
    // RUSTFLAGS
    let rustflags =
      process.env.RUSTFLAGS ?? process.env.CARGO_BUILD_RUSTFLAGS ?? ''

    if (
      this.target.abi?.includes('musl') &&
      !rustflags.includes('target-feature=-crt-static')
    ) {
      rustflags += ' -C target-feature=-crt-static'
    }

    if (this.options.strip && !rustflags.includes('link-arg=-s')) {
      rustflags += ' -C link-arg=-s'
    }

    // TYPE DEF
    if (this.enableTypeDef) {
      this.envs.NAPI_TYPE_DEF_TMP_FOLDER =
        await this.generateIntermediateTypeDefFolder(rustflags)
    }

    if (rustflags.length) {
      this.envs.RUSTFLAGS = rustflags
    }
    // END RUSTFLAGS

    // LINKER
    const linker = this.options.crossCompile
      ? void 0
      : getTargetLinker(this.cargoTriple)
    // TODO:
    //   directly set CARGO_TARGET_<target>_LINKER will cover .cargo/config.toml
    //   will detect by cargo config when it becomes stable
    //   see: https://github.com/rust-lang/cargo/issues/9301
    const linkerEnv = `CARGO_TARGET_${targetToEnvVar(this.cargoTriple)}_LINKER`
    if (linker && !process.env[linkerEnv] && !this.envs[linkerEnv]) {
      this.envs[linkerEnv] = linker
    }

    if (this.target.platform === 'android') {
      this.setAndroidEnv()
    }

    if (this.target.platform === 'wasi') {
      this.setWasiEnv()
    }

    if (this.target.platform === 'emscripten') {
      this.setEmscriptenEnv()
    }

    if (this.target.platform === 'openharmony') {
      this.setOpenHarmonyEnv()
    }

    debug('Set envs: ')
    Object.entries(this.envs).forEach(([k, v]) => {
      debug('  %i', `${k}=${v}`)
    })

    return this
  }

  private getArtifactProfile() {
    return this.options.profile ?? (this.options.release ? 'release' : 'debug')
  }

  private async prepareForceBuildEnvs(
    typeDefTmpFolder: string,
    useDtsCache: boolean,
  ): Promise<{
    envs: Record<string, string>
    nextTokens: Record<string, string>
    shouldPersistTokens: boolean
    invalidatedFileExists: boolean
    invalidatedCrateNames: string[]
  }> {
    const {
      tokens: existingTokens,
      fileExists: tokenFileExists,
      corrupt,
    } = useDtsCache
      ? await readForceBuildTokens(typeDefTmpFolder)
      : { tokens: {}, fileExists: false, corrupt: false }
    const {
      crates: invalidatedCrates,
      invalidateAll,
      fileExists: invalidatedFileExists,
    } = useDtsCache
      ? await readInvalidatedTypeDefCrates(typeDefTmpFolder)
      : { crates: new Set<string>(), invalidateAll: false, fileExists: false }
    const observedExtraCrates = useDtsCache
      ? await readObservedEmittedCrates(typeDefTmpFolder)
      : new Set<string>()

    const trackedCrateNames = new Set<string>(
      this.napiDeriveDependentCrates.map((crate) => crate.name),
    )
    for (const crateName of observedExtraCrates) {
      trackedCrateNames.add(crateName)
    }

    const envs: Record<string, string> = {}
    const nextTokens: Record<string, string> = {}
    const invalidatedCrateNames: string[] = []

    for (const crateName of trackedCrateNames) {
      const envKey = forceBuildEnvKey(crateName)
      const typeDefFileExists = await fileExists(
        join(typeDefTmpFolder, crateName),
      )
      const storedToken = existingTokens[crateName]
      const isInvalidated = invalidateAll || invalidatedCrates.has(crateName)
      if (isInvalidated) {
        invalidatedCrateNames.push(crateName)
      }

      if (!typeDefFileExists || isInvalidated) {
        let token = randomUUID()
        while (token === storedToken || token === process.env[envKey]) {
          token = randomUUID()
        }
        envs[envKey] = token
        nextTokens[crateName] = token
      } else if (process.env[envKey] !== undefined) {
        if (storedToken !== undefined) {
          nextTokens[crateName] = storedToken
        }
      } else if (storedToken !== undefined) {
        envs[envKey] = storedToken
        nextTokens[crateName] = storedToken
      }
    }

    const existingKeys = Object.keys(existingTokens)
    const nextKeys = Object.keys(nextTokens)
    const tokensChanged =
      corrupt ||
      existingKeys.length !== nextKeys.length ||
      nextKeys.some((key) => existingTokens[key] !== nextTokens[key])
    const shouldPersistTokens =
      useDtsCache && tokensChanged && (nextKeys.length > 0 || tokenFileExists)

    return {
      envs,
      nextTokens,
      shouldPersistTokens,
      invalidatedFileExists,
      invalidatedCrateNames,
    }
  }

  private async finalizeCachedTypeDefFolder(
    typeDefTmpFolder: string,
    snapshot: Map<string, Buffer> | undefined,
    nextTokens: Record<string, string>,
    shouldPersistTokens: boolean,
    invalidatedFileExists: boolean,
  ) {
    const expectedCrateNames = new Set(
      this.napiDeriveDependentCrates.map((crate) => crate.name),
    )
    const observedExtraCrates =
      await readObservedEmittedCrates(typeDefTmpFolder)
    let observedChanged = false
    const entries = await readdirAsync(typeDefTmpFolder, {
      withFileTypes: true,
    })
    const existingFiles = new Set<string>()
    for (const entry of entries) {
      if (!entry.isFile() || entry.name.startsWith('.')) {
        continue
      }
      if (!expectedCrateNames.has(entry.name)) {
        // Never prune a file freshly emitted by Cargo or previously observed as
        // emitted into this cache folder, so warm builds preserve declarations
        // from crates not predicted statically while genuinely stale files are
        // still removed.
        const filePath = join(typeDefTmpFolder, entry.name)
        const preRunContent = snapshot?.get(entry.name)
        const emittedThisRun =
          preRunContent === undefined ||
          !(await readFileAsync(filePath)).equals(preRunContent)
        if (emittedThisRun || observedExtraCrates.has(entry.name)) {
          if (!observedExtraCrates.has(entry.name)) {
            observedExtraCrates.add(entry.name)
            observedChanged = true
          }
          existingFiles.add(entry.name)
          continue
        }
        await this.unlinkIfExists(filePath)
      } else {
        existingFiles.add(entry.name)
      }
    }

    for (const crateName of new Set([
      ...expectedCrateNames,
      ...observedExtraCrates,
    ])) {
      if (!existingFiles.has(crateName)) {
        await writeFileAtomic(join(typeDefTmpFolder, crateName), '', 'utf8')
      }
    }

    if (observedChanged) {
      await writeFileAtomic(
        join(typeDefTmpFolder, OBSERVED_EMITTED_CRATES_FILE),
        `${JSON.stringify([...observedExtraCrates].sort(compareCodeUnits), null, 2)}\n`,
        'utf8',
      )
    }

    if (shouldPersistTokens) {
      const orderedTokens = Object.fromEntries(
        Object.entries(nextTokens).sort(([left], [right]) =>
          compareCodeUnits(left, right),
        ),
      )
      await writeFileAtomic(
        join(typeDefTmpFolder, FORCE_BUILD_TOKENS_FILE),
        `${JSON.stringify(orderedTokens, null, 2)}\n`,
        'utf8',
      )
    }

    if (invalidatedFileExists) {
      await this.unlinkIfExists(
        join(typeDefTmpFolder, FORCE_BUILD_INVALIDATED_FILE),
      )
    }
  }

  private async cleanupEphemeralTypeDefFolder() {
    const dir = this.ephemeralTypeDefFolder
    if (!dir) {
      return
    }
    this.ephemeralTypeDefFolder = undefined
    await rm(dir, { force: true, recursive: true }).catch((error) => {
      debug.warn(
        `Failed to remove ephemeral type-def folder ${dir}: ${(error as Error).message}`,
      )
    })
  }

  private setAndroidEnv() {
    // Native Android hosts, `cross`, and `cargo zigbuild` (`zig cc` links,
    // no NDK involved) provide their own Android toolchains.
    if (
      process.platform === 'android' ||
      this.options.useCross ||
      this.options.crossCompile
    ) {
      return
    }

    const { ANDROID_NDK_LATEST_HOME } = process.env
    if (!ANDROID_NDK_LATEST_HOME) {
      throw new Error(
        `${colors.red(
          'ANDROID_NDK_LATEST_HOME',
        )} environment variable is required when building an Android target from a non-Android host`,
      )
    }

    const targetArch = this.target.arch === 'arm' ? 'armv7a' : 'aarch64'
    const targetPlatform =
      this.target.arch === 'arm' ? 'androideabi24' : 'android24'
    const hostPlatform =
      process.platform === 'darwin'
        ? 'darwin'
        : process.platform === 'win32'
          ? 'windows'
          : 'linux'
    Object.assign(this.envs, {
      CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER: `${ANDROID_NDK_LATEST_HOME}/toolchains/llvm/prebuilt/${hostPlatform}-x86_64/bin/${targetArch}-linux-android24-clang`,
      CARGO_TARGET_ARMV7_LINUX_ANDROIDEABI_LINKER: `${ANDROID_NDK_LATEST_HOME}/toolchains/llvm/prebuilt/${hostPlatform}-x86_64/bin/${targetArch}-linux-androideabi24-clang`,
      TARGET_CC: `${ANDROID_NDK_LATEST_HOME}/toolchains/llvm/prebuilt/${hostPlatform}-x86_64/bin/${targetArch}-linux-${targetPlatform}-clang`,
      TARGET_CXX: `${ANDROID_NDK_LATEST_HOME}/toolchains/llvm/prebuilt/${hostPlatform}-x86_64/bin/${targetArch}-linux-${targetPlatform}-clang++`,
      TARGET_AR: `${ANDROID_NDK_LATEST_HOME}/toolchains/llvm/prebuilt/${hostPlatform}-x86_64/bin/llvm-ar`,
      TARGET_RANLIB: `${ANDROID_NDK_LATEST_HOME}/toolchains/llvm/prebuilt/${hostPlatform}-x86_64/bin/llvm-ranlib`,
      ANDROID_NDK: ANDROID_NDK_LATEST_HOME,
      PATH: `${ANDROID_NDK_LATEST_HOME}/toolchains/llvm/prebuilt/${hostPlatform}-x86_64/bin${process.platform === 'win32' ? ';' : ':'}${process.env.PATH}`,
    })
  }

  private setWasiEnv() {
    const hasThreads = wasiTargetHasThreads(this.target)
    this.resolvedWasmStackSize = resolveWasmStackSize(
      this.config.wasm,
      hasThreads,
      process.env.NAPI_WASI_STACK_SIZE,
    )
    if (this.config.wasm?.stackSizeBytes !== undefined) {
      this.setEnvIfNotExists(
        'NAPI_WASI_STACK_SIZE',
        String(this.config.wasm.stackSizeBytes),
      )
    }
    const wasiTarget = hasThreads ? 'wasm32-wasip1-threads' : 'wasm32-wasip1'
    const emnapiLibDir = join(require.resolve('emnapi'), '..', 'lib')
    const emnapiVersion = require('emnapi/package.json').version
    const { WASI_SDK_PATH } = process.env
    // `wasiTarget` stays the real target triple, because it is what the clang
    // driver is told to build for below. The emnapi archive directory is a
    // separate choice: emnapi ships two archive sets for the threaded target,
    // one per wasi-libc futex ABI. See `selectEmnapiLinkDir`.
    const { linkDirName, wasiSdkMajor, needsWasiSdk34 } = selectEmnapiLinkDir(
      emnapiLibDir,
      wasiTarget,
      hasThreads,
      WASI_SDK_PATH,
      { cwd: this.options.cwd },
    )
    const emnapi = join(emnapiLibDir, linkDirName)
    // Keep this in sync with `emnapi_link_library` in `crates/build/src/wasi.rs`.
    const emnapiArchive = join(
      emnapi,
      hasThreads ? 'libemnapi-napi-rs-mt.a' : 'libemnapi-basic-napi-rs.a',
    )
    const fellBackToLegacy =
      needsWasiSdk34 && linkDirName !== EMNAPI_WASI_SDK_34_LINK_DIR
    if (!existsSync(emnapiArchive)) {
      throw new Error(
        fellBackToLegacy
          ? `emnapi@${emnapiVersion} does not ship the ${EMNAPI_WASI_SDK_34_LINK_DIR} archives that wasi-sdk ${wasiSdkMajor} requires, and the ${linkDirName} archive it fell back to is missing too at ${emnapiArchive}. Upgrade emnapi to a version that ships the wasi-sdk 34 archives.`
          : needsWasiSdk34
            ? `emnapi@${emnapiVersion} is missing the ${linkDirName} archive required by napi-rs at ${emnapiArchive}. wasi-sdk ${wasiSdkMajor} needs those archives, so upgrade emnapi to a version that ships them.`
            : `emnapi@${emnapiVersion} is missing the ${linkDirName} archive required by napi-rs at ${emnapiArchive}. Install emnapi v2 with support for this target.`,
      )
    }
    if (fellBackToLegacy) {
      debug.warn(
        `emnapi@${emnapiVersion} does not ship the ${EMNAPI_WASI_SDK_34_LINK_DIR} archives that wasi-sdk ${wasiSdkMajor} requires. Falling back to ${linkDirName}, which links the legacy wasi-libc futex ABI and may fail with \`wasm-ld: function signature mismatch\`. Upgrade emnapi to fix this.`,
      )
    }
    this.envs.EMNAPI_LINK_DIR = emnapi
    const projectRequire = createRequire(
      resolve(this.options.cwd, 'package.json'),
    )
    const projectPackageVersion = (name: string): string => {
      try {
        return projectRequire(`${name}/package.json`).version
      } catch {
        // emnapi v1 packages do not list `./package.json` in their export
        // maps, so fall back to the module's own `version` export to keep the
        // descriptive version-mismatch error below reachable for stale
        // installs instead of a bare ERR_PACKAGE_PATH_NOT_EXPORTED.
        return projectRequire(name).version
      }
    }
    const emnapiCoreVersion = projectPackageVersion('@emnapi/core')
    const emnapiRuntimeVersion = projectPackageVersion('@emnapi/runtime')

    if (
      emnapiVersion !== emnapiCoreVersion ||
      emnapiVersion !== emnapiRuntimeVersion
    ) {
      throw new Error(
        `emnapi version mismatch: emnapi@${emnapiVersion}, @emnapi/core@${emnapiCoreVersion}, @emnapi/runtime@${emnapiRuntimeVersion}. Please ensure all emnapi packages are the same version.`,
      )
    }

    if (WASI_SDK_PATH && existsSync(WASI_SDK_PATH)) {
      this.envs.CARGO_TARGET_WASM32_WASI_PREVIEW1_THREADS_LINKER = join(
        WASI_SDK_PATH,
        'bin',
        'wasm-ld',
      )
      this.envs.CARGO_TARGET_WASM32_WASIP1_LINKER = join(
        WASI_SDK_PATH,
        'bin',
        'wasm-ld',
      )
      this.envs.CARGO_TARGET_WASM32_WASIP1_THREADS_LINKER = join(
        WASI_SDK_PATH,
        'bin',
        'wasm-ld',
      )
      this.envs.CARGO_TARGET_WASM32_WASIP2_LINKER = join(
        WASI_SDK_PATH,
        'bin',
        'wasm-ld',
      )
      this.setEnvIfNotExists('TARGET_CC', join(WASI_SDK_PATH, 'bin', 'clang'))
      this.setEnvIfNotExists(
        'TARGET_CXX',
        join(WASI_SDK_PATH, 'bin', 'clang++'),
      )
      this.setEnvIfNotExists('TARGET_AR', join(WASI_SDK_PATH, 'bin', 'ar'))
      this.setEnvIfNotExists(
        'TARGET_RANLIB',
        join(WASI_SDK_PATH, 'bin', 'ranlib'),
      )
      const { compileFlags, linkerFlags } = createWasiCompilerFlags(
        WASI_SDK_PATH,
        wasiTarget,
        hasThreads,
        process.env.CC_SHELL_ESCAPED_FLAGS
          ? envBoolean(process.env.CC_SHELL_ESCAPED_FLAGS)
          : true,
      )
      this.setEnvIfNotExists('CC_SHELL_ESCAPED_FLAGS', '1')
      this.setEnvIfNotExists('TARGET_CFLAGS', compileFlags)
      this.setEnvIfNotExists('TARGET_CXXFLAGS', compileFlags)
      this.setEnvIfNotExists(`TARGET_LDFLAGS`, linkerFlags)
    }
  }

  /**
   * Emscripten settings the CLI acts on. Each one is resolved in this one place
   * (env var, then `napi.wasm.emscripten`, then default) and the same value is
   * handed to napi-build, so the loaders and the link flags never disagree.
   */
  private resolveEmscriptenSettings() {
    const config = this.config.wasm?.emscripten
    const envFlag = (name: string) => {
      const raw = process.env[name]?.trim()
      if (!raw) return undefined
      if (/^(?:1|true|yes)$/i.test(raw)) return true
      if (/^(?:0|false|no)$/i.test(raw)) return false
      return undefined
    }
    const configEnvironment = config?.environment?.trim() || 'node'
    const envEnvironment = process.env.NAPI_EMSCRIPTEN_ENVIRONMENT?.trim()
    // create-npm-dirs, artifacts and pre-publish only read the config, so an
    // override must not change which loaders (`-browser.js`) the build emits.
    if (
      envEnvironment &&
      emscriptenEnvironmentSupportsBrowser(envEnvironment) !==
        emscriptenEnvironmentSupportsBrowser(configEnvironment)
    ) {
      throw new Error(
        `NAPI_EMSCRIPTEN_ENVIRONMENT=${envEnvironment} changes browser support from napi.wasm.emscripten.environment (${configEnvironment}), so the release commands would package different files than this build emits. Set \`napi.wasm.emscripten.environment\` to ${JSON.stringify(envEnvironment)} in the NAPI-RS config instead.`,
      )
    }
    return {
      environment: envEnvironment || configEnvironment,
      exnref: envFlag('NAPI_EMSCRIPTEN_EXNREF') ?? config?.exnref === true,
      jspi: envFlag('NAPI_EMSCRIPTEN_JSPI') ?? config?.jspi === true,
    }
  }

  /** Where napi-build tells emcc to write `<lib>.mjs` and `<lib>.wasm`. */
  private emscriptenOutDir() {
    return join(
      this.targetDir,
      this.cargoTriple,
      this.getArtifactProfile(),
      'napi-emscripten',
    )
  }

  private probeEmcc(path: string) {
    const env = { ...process.env, PATH: path }
    const stdio: ['ignore', 'ignore', 'pipe'] = ['ignore', 'ignore', 'pipe']
    try {
      if (process.platform === 'win32') {
        // Node >= 18.20.2 / 20.12.2 / 22.13 rejects spawning `.bat` files
        // directly via execFileSync without cmd.exe (CVE-2024-27980).
        execFileSync(
          process.env.ComSpec || 'cmd.exe',
          ['/d', '/s', '/c', 'emcc.bat --version'],
          { env, stdio },
        )
      } else {
        execFileSync('emcc', ['--version'], { env, stdio })
      }
      return undefined
    } catch (error) {
      const e = error as NodeJS.ErrnoException & {
        status?: number | null
        stderr?: Buffer | string
      }
      if (e.code === 'ENOENT') {
        return 'emcc not found on PATH (and EMSDK is not configured). Install and activate the Emscripten SDK (https://emscripten.org/docs/getting_started/downloads.html) before building for wasm32-unknown-emscripten.'
      }
      const stderr = e.stderr?.toString().trim()
      return `\`emcc --version\` failed (exit code ${String(e.status ?? e.code)})${stderr ? `:\n${stderr}` : ''}`
    }
  }

  private setEmscriptenEnv() {
    const emscriptenConfig = this.config.wasm?.emscripten
    const settings = this.resolveEmscriptenSettings()
    const emsdk = process.env.EMSDK
    const currentPath = this.envs.PATH ?? process.env.PATH ?? ''
    const pathSep = process.platform === 'win32' ? ';' : ':'
    if (emsdk) {
      const emsdkBins = [
        join(emsdk, 'upstream', 'emscripten'),
        join(emsdk, 'upstream', 'bin'),
      ].filter((dir) => existsSync(dir))
      if (emsdkBins.length > 0) {
        const existingEntries = new Set(currentPath.split(pathSep))
        const missing = emsdkBins.filter((dir) => !existingEntries.has(dir))
        if (missing.length > 0) {
          this.envs.PATH = [...missing, currentPath]
            .filter(Boolean)
            .join(pathSep)
        }
      }
    }

    const probeError = this.probeEmcc(this.envs.PATH ?? process.env.PATH ?? '')
    if (probeError) {
      if (
        this.envs.CARGO_TARGET_WASM32_UNKNOWN_EMSCRIPTEN_LINKER ||
        process.env.CARGO_TARGET_WASM32_UNKNOWN_EMSCRIPTEN_LINKER
      ) {
        // The configured linker may still work without emcc on PATH.
        debug.warn(probeError)
      } else {
        throw new Error(probeError)
      }
    }

    const emnapiPkgDir = dirname(require.resolve('emnapi/package.json'))
    const emnapiVersion: string = require('emnapi/package.json').version
    if (!gte(emnapiVersion, MIN_EMSCRIPTEN_EMNAPI_VERSION)) {
      throw new Error(
        `wasm32-unknown-emscripten requires emnapi >= ${MIN_EMSCRIPTEN_EMNAPI_VERSION}, found emnapi@${emnapiVersion}. Upgrade the emnapi dependency.`,
      )
    }
    const emnapiLinkDir = join(emnapiPkgDir, 'lib', 'wasm32-emscripten')
    const emnapiArchive = join(emnapiLinkDir, 'libemnapi.a')
    if (!existsSync(emnapiArchive)) {
      throw new Error(
        `emnapi@${emnapiVersion} is missing the wasm32-emscripten archive at ${emnapiArchive}. Upgrade emnapi to a version that ships Emscripten archives.`,
      )
    }
    // The loaders import `@emnapi/runtime`, which must be the release that the
    // `.wasm` links, as on WASI. A custom `EMNAPI_LINK_DIR` is the caller's
    // choice.
    if (!this.envs.EMNAPI_LINK_DIR && !process.env.EMNAPI_LINK_DIR) {
      const projectRequire = createRequire(
        resolve(this.options.cwd, 'package.json'),
      )
      let runtimeVersion: string
      try {
        runtimeVersion = projectRequire('@emnapi/runtime/package.json').version
      } catch {
        throw new Error(
          `wasm32-unknown-emscripten loaders import @emnapi/runtime. Add @emnapi/runtime@${emnapiVersion} to the dependencies.`,
        )
      }
      if (runtimeVersion !== emnapiVersion) {
        throw new Error(
          `emnapi version mismatch: emnapi@${emnapiVersion}, @emnapi/runtime@${runtimeVersion}. Please ensure all emnapi packages are the same version.`,
        )
      }
    }
    this.setEnvIfNotExists('EMNAPI_LINK_DIR', emnapiLinkDir)
    this.setEnvIfNotExists('EMNAPI_PACKAGE_DIR', emnapiPkgDir)

    const { exnref } = settings
    const readEnv = (name: string) =>
      (this.envs[name] ?? process.env[name] ?? '').trim()
    const requiredRustFlags: RequiredFlag[] = []
    if (exnref) {
      requiredRustFlags.push({
        check: 'wasm-use-legacy-eh',
        flag: '-Cllvm-args=-wasm-use-legacy-eh=false',
      })
    }
    if (emscriptenConfig?.tokioHostedEventLoop === true) {
      requiredRustFlags.push(
        { check: 'tokio_unstable', flag: '--cfg=tokio_unstable' },
        {
          check: 'napi_unstable_emscripten_tokio',
          flag: '--cfg=napi_unstable_emscripten_tokio',
        },
      )
    }
    if (requiredRustFlags.length > 0) {
      // Cargo reads only the first of these that is set, so the flags go there
      // (e.g. `RUSTFLAGS` when `--strip` or the user set it).
      const sources = [
        { name: 'CARGO_ENCODED_RUSTFLAGS', separator: '\x1f' },
        { name: 'RUSTFLAGS', separator: ' ' },
        {
          name: 'CARGO_TARGET_WASM32_UNKNOWN_EMSCRIPTEN_RUSTFLAGS',
          separator: ' ',
        },
      ]
      const source =
        sources.find(({ name }) => readEnv(name)) ?? sources[sources.length - 1]
      const existing = readEnv(source.name)
      if (!existing) {
        debug.warn(
          `Setting ${source.name} for exnref / tokioHostedEventLoop; Cargo then ignores \`[build] rustflags\` for this target.`,
        )
      }
      this.envs[source.name] = withMissingFlags(
        existing,
        requiredRustFlags,
        source.separator,
      )
    }

    if (exnref) {
      this.envs.EMCC_CFLAGS = withMissingFlags(readEnv('EMCC_CFLAGS'), [
        { check: '-fwasm-exceptions', flag: '-fwasm-exceptions' },
        { check: 'WASM_LEGACY_EXCEPTIONS', flag: '-sWASM_LEGACY_EXCEPTIONS=0' },
      ])
    }

    this.envs.NAPI_EMSCRIPTEN_EXNREF = exnref ? '1' : '0'
    if (emscriptenConfig?.stackSizeBytes !== undefined) {
      validateWasmStackSizeBytes(
        emscriptenConfig.stackSizeBytes,
        'napi.wasm.emscripten.stackSizeBytes',
      )
      this.setEnvIfNotExists(
        'NAPI_EMSCRIPTEN_STACK_SIZE',
        String(emscriptenConfig.stackSizeBytes),
      )
    }
    this.envs.NAPI_EMSCRIPTEN_ENVIRONMENT = settings.environment
    for (const [option, env] of [
      ['nodeRawFs', 'NAPI_EMSCRIPTEN_NODERAWFS'],
      ['nodeRawSockets', 'NAPI_EMSCRIPTEN_NODERAWSOCKETS'],
      ['nodeHostEnv', 'NAPI_EMSCRIPTEN_NODE_HOST_ENV'],
    ] as const) {
      const value = emscriptenConfig?.[option]
      if (value !== undefined) {
        this.setEnvIfNotExists(env, value ? '1' : '0')
      }
    }
    if (settings.jspi) {
      debug.warn(
        'napi.wasm.emscripten.jspi is experimental: pair with `-Cpanic=abort` (unwinding across suspended JSPI activations is untested), and note that concurrent suspended activations require per-activation C stacks.',
      )
    }
    this.envs.NAPI_EMSCRIPTEN_JSPI = settings.jspi ? '1' : '0'
    const { initialMemory, maximumMemory } = resolveEmscriptenMemoryBytes(
      this.config.wasm,
    )
    if (initialMemory !== undefined) {
      this.setEnvIfNotExists(
        'NAPI_EMSCRIPTEN_INITIAL_MEMORY',
        String(initialMemory),
      )
    }
    if (maximumMemory !== undefined) {
      this.setEnvIfNotExists(
        'NAPI_EMSCRIPTEN_MAXIMUM_MEMORY',
        String(maximumMemory),
      )
    }

    // napi-build links `<lib>.mjs` + `<lib>.wasm` here; see copyArtifact.
    if (this.cdyLibName) {
      const outDir = this.emscriptenOutDir()
      mkdirSync(outDir, { recursive: true })
      this.envs.NAPI_EMSCRIPTEN_OUT_JS = join(
        outDir,
        `${this.cdyLibName.replace(/-/g, '_')}.mjs`,
      )
      this.envs.NAPI_EMSCRIPTEN_OUT_JS_PACKAGE = this.crate.name
    }
  }

  private setOpenHarmonyEnv() {
    const { OHOS_SDK_PATH, OHOS_SDK_NATIVE } = process.env
    const ndkPath = OHOS_SDK_PATH ? `${OHOS_SDK_PATH}/native` : OHOS_SDK_NATIVE
    // @ts-expect-error
    if (!ndkPath && process.platform !== 'openharmony') {
      debug.warn(
        `${colors.red('OHOS_SDK_PATH')} or ${colors.red('OHOS_SDK_NATIVE')} environment variable is missing`,
      )
      return
    }
    const linkerName = `CARGO_TARGET_${this.cargoTriple.toUpperCase().replace(/-/g, '_')}_LINKER`
    const ranPath = `${ndkPath}/llvm/bin/llvm-ranlib`
    const arPath = `${ndkPath}/llvm/bin/llvm-ar`
    const ccPath = `${ndkPath}/llvm/bin/${this.cargoTriple}-clang`
    const cxxPath = `${ndkPath}/llvm/bin/${this.cargoTriple}-clang++`
    const asPath = `${ndkPath}/llvm/bin/llvm-as`
    const ldPath = `${ndkPath}/llvm/bin/ld.lld`
    const stripPath = `${ndkPath}/llvm/bin/llvm-strip`
    const objDumpPath = `${ndkPath}/llvm/bin/llvm-objdump`
    const objCopyPath = `${ndkPath}/llvm/bin/llvm-objcopy`
    const nmPath = `${ndkPath}/llvm/bin/llvm-nm`
    const binPath = `${ndkPath}/llvm/bin`
    const libPath = `${ndkPath}/llvm/lib`

    this.setEnvIfNotExists('LIBCLANG_PATH', libPath)
    this.setEnvIfNotExists('DEP_ATOMIC', 'clang_rt.builtins')
    this.setEnvIfNotExists(linkerName, ccPath)
    this.setEnvIfNotExists('TARGET_CC', ccPath)
    this.setEnvIfNotExists('TARGET_CXX', cxxPath)
    this.setEnvIfNotExists('TARGET_AR', arPath)
    this.setEnvIfNotExists('TARGET_RANLIB', ranPath)
    this.setEnvIfNotExists('TARGET_AS', asPath)
    this.setEnvIfNotExists('TARGET_LD', ldPath)
    this.setEnvIfNotExists('TARGET_STRIP', stripPath)
    this.setEnvIfNotExists('TARGET_OBJDUMP', objDumpPath)
    this.setEnvIfNotExists('TARGET_OBJCOPY', objCopyPath)
    this.setEnvIfNotExists('TARGET_NM', nmPath)
    this.envs.PATH = `${binPath}${process.platform === 'win32' ? ';' : ':'}${process.env.PATH}`
  }

  private setFeatures() {
    const args = []
    if (this.options.allFeatures && this.options.noDefaultFeatures) {
      throw new Error(
        'Cannot specify --all-features and --no-default-features together',
      )
    }
    if (this.options.allFeatures) {
      args.push('--all-features')
    } else if (this.options.noDefaultFeatures) {
      args.push('--no-default-features')
    }
    if (this.options.features) {
      args.push('--features', ...this.options.features)
    }

    debug('Set features flags: ')
    debug('  %O', args)
    this.args.push(...args)

    return this
  }

  private setBypassArgs() {
    if (this.options.release) {
      this.args.push('--release')
    }

    if (this.options.verbose) {
      this.args.push('--verbose')
    }

    if (this.options.targetDir) {
      this.args.push('--target-dir', this.options.targetDir)
    }

    if (this.options.profile) {
      this.args.push('--profile', this.options.profile)
    }

    if (this.options.manifestPath) {
      this.args.push('--manifest-path', this.options.manifestPath)
    }

    if (this.options.cargoOptions?.length) {
      this.args.push(...this.options.cargoOptions)
    }

    return this
  }

  private async generateIntermediateTypeDefFolder(rustflags: string) {
    const targetRustFlagsEnv = `CARGO_TARGET_${targetToEnvVar(
      this.cargoTriple,
    )}_RUSTFLAGS`
    let folder = getTypeDefCacheFolder({
      targetDir: this.targetDir,
      crateName: this.crate.name,
      manifestPath: this.crate.manifest_path,
      // Watch mode keeps writing intermediate type defs for the whole session
      // without holding the shared-folder lock (see `exec()`), so it keeps a
      // folder of its own per checkout instead of sharing one across them.
      workspaceRoot: this.options.watch
        ? undefined
        : this.metadata.workspace_root,
      targetTriple: this.cargoTriple,
      profile:
        this.options.profile ?? (this.options.release ? 'release' : 'dev'),
      features: this.options.features,
      allFeatures: this.options.allFeatures,
      noDefaultFeatures: this.options.noDefaultFeatures,
      cargoOptions: this.options.cargoOptions,
      rustFlags: {
        RUSTFLAGS: rustflags || undefined,
        CARGO_ENCODED_RUSTFLAGS: process.env.CARGO_ENCODED_RUSTFLAGS,
        CARGO_BUILD_RUSTFLAGS: process.env.CARGO_BUILD_RUSTFLAGS,
        [targetRustFlagsEnv]: process.env[targetRustFlagsEnv],
      },
      cargoProfileEnv: Object.fromEntries(
        Object.entries(process.env).filter(([name]) =>
          name.startsWith('CARGO_PROFILE_'),
        ),
      ),
      cargoConfig: this.getCargoConfigFingerprints(),
      cargoDependencyGraph: getCargoDependencyGraphFingerprint(
        this.metadata,
        this.crate.id,
      ),
    })

    if (!this.options.dtsCache) {
      await mkdirAsync(dirname(folder), { recursive: true })
      folder = await mkdtempAsync(`${folder}-`)
      this.ephemeralTypeDefFolder = folder
    } else {
      await mkdirAsync(folder, { recursive: true })
    }

    return folder
  }

  private getCargoConfigFingerprints(): CargoConfigFingerprint[] {
    const configPaths = new Set<string>()
    const addConfigIfPresent = (path: string) => {
      if (existsSync(path) && statSync(path).isFile()) {
        configPaths.add(canonicalizeNearestExistingPrefix(path))
      }
    }
    const addConfigDirectory = (directory: string) => {
      addConfigIfPresent(join(directory, 'config.toml'))
      addConfigIfPresent(join(directory, 'config'))
    }

    let currentDirectory = canonicalizeNearestExistingPrefix(this.options.cwd)
    while (true) {
      addConfigDirectory(join(currentDirectory, '.cargo'))
      const parentDirectory = dirname(currentDirectory)
      if (parentDirectory === currentDirectory) {
        break
      }
      currentDirectory = parentDirectory
    }

    addConfigDirectory(
      process.env.CARGO_HOME
        ? resolve(this.options.cwd, process.env.CARGO_HOME)
        : join(homedir(), '.cargo'),
    )

    const cargoOptions = this.options.cargoOptions ?? []
    for (let index = 0; index < cargoOptions.length; index++) {
      const option = cargoOptions[index]
      if (option === '--') {
        break
      }
      if (option === '--config') {
        const value = cargoOptions[index + 1]
        if (value) {
          addConfigIfPresent(resolve(this.options.cwd, value))
          index++
        }
      } else if (option.startsWith('--config=')) {
        addConfigIfPresent(
          resolve(this.options.cwd, option.slice('--config='.length)),
        )
      }
    }

    return [...configPaths]
      .sort(compareCodeUnits)
      .map((path) => [
        path,
        createHash('sha256').update(readFileSync(path)).digest('hex'),
      ])
  }

  private postBuild() {
    return withFileSystemReconciliation(this.reconciliationRoot, () =>
      this.postBuildUnlocked(),
    )
  }

  private async postBuildUnlocked() {
    const finalOutputDir = this.outputDir
    try {
      debug(`Try to create output directory:`)
      debug('  %i', finalOutputDir)
      await mkdirAsync(finalOutputDir, { recursive: true })
      debug(`Output directory created`)
    } catch (e) {
      throw new Error(`Failed to create output directory ${finalOutputDir}`, {
        cause: e,
      })
    }

    const stalePaths =
      this.options.watch || this.options.binaryOnly
        ? new Set<string>()
        : await this.collectStaleBuildOutputPaths()
    const stagingDir = await mkdtempAsync(
      join(dirname(finalOutputDir), `.${basename(finalOutputDir)}.napi-stage-`),
    )
    const outputStart = this.outputs.length
    this.stagedOutputDestinations.clear()
    this.typeDefContent = undefined
    this.typeDefWithTypeImports = undefined
    this.typeDefRenderedHeader = undefined
    this.outputDir = stagingDir

    try {
      const retiredArtifactPaths = new Set<string>()
      const wasmBinaryName = await this.copyArtifact(retiredArtifactPaths)

      // only for cdylib
      if (this.cdyLibName && !this.options.binaryOnly) {
        const idents = await this.generateTypeDef()
        const jsOutput = await this.writeJsBinding(idents)
        const wasmBindingsOutput = await this.writeWasiBinding(
          wasmBinaryName,
          idents,
        )
        const emscriptenBindingsOutput = await this.writeEmscriptenBinding(
          wasmBinaryName,
          idents,
        )
        if (jsOutput) {
          this.outputs.push(jsOutput)
        }
        if (wasmBindingsOutput) {
          this.outputs.push(...wasmBindingsOutput)
        }
        if (emscriptenBindingsOutput) {
          this.outputs.push(...emscriptenBindingsOutput)
        }
      }

      const stagedFiles = await collectFilesRecursively(stagingDir)
      const writes = [
        ...stagedFiles
          .filter((source) => !this.stagedOutputDestinations.has(source))
          .map((source) => ({
            source,
            destination: join(finalOutputDir, relative(stagingDir, source)),
          })),
        ...[...this.stagedOutputDestinations].map(([source, destination]) => ({
          source,
          destination,
        })),
      ]
      const writtenDestinations = new Set(
        writes.map(({ destination }) => destination),
      )
      const removals = [
        ...new Set([...stalePaths, ...retiredArtifactPaths]),
      ].filter((path) => !writtenDestinations.has(path))
      const transactionRoot = commonPathAncestor([
        finalOutputDir,
        ...writtenDestinations,
        ...removals,
      ])
      await commitFileSystemTransaction(transactionRoot, writes, removals)

      const committedOutputs = this.outputs
        .slice(outputStart)
        .map((output) => ({
          ...output,
          path:
            this.stagedOutputDestinations.get(output.path) ??
            join(finalOutputDir, relative(stagingDir, output.path)),
        }))
      this.outputs.splice(
        outputStart,
        this.outputs.length - outputStart,
        ...committedOutputs,
      )
      return this.outputs
    } catch (error) {
      this.outputs.splice(outputStart)
      throw error
    } finally {
      this.outputDir = finalOutputDir
      this.stagedOutputDestinations.clear()
      await rm(stagingDir, { force: true, recursive: true })
    }
  }

  private async copyArtifact(retiredArtifactPaths: Set<string>) {
    const [srcName, destName, wasmBinaryName] = this.getArtifactNames()
    if (!srcName || !destName) {
      return
    }

    const profile = this.getArtifactProfile()
    // Under `cargo zigbuild` the artifact lives under the part of
    // `--target` before the first dot (`this.cargoTriple`), since the suffix
    // only pins zig's libc/ABI version.
    const src = join(this.targetDir, this.cargoTriple, profile, srcName)
    debug(`Copy artifact from: [${src}]`)
    const dest = join(this.outputDir, destName)
    const isWasm = dest.endsWith('.wasm')
    const debugDest = isWasm
      ? dest.replace(/\.wasm$/, '.debug.wasm')
      : undefined
    let artifactReplaced = false

    try {
      debug('Copy artifact to:')
      debug('  %i', dest)
      if (isWasm && this.target.platform === 'emscripten') {
        // emcc writes both files next to NAPI_EMSCRIPTEN_OUT_JS (set in
        // setEmscriptenEnv); Cargo's uplifted `<profile>/<lib>.wasm` is not
        // the linked output.
        const cdyLib = this.cdyLibName!.replace(/-/g, '_')
        const outDir = this.emscriptenOutDir()
        const wasmSrc = join(outDir, `${cdyLib}.wasm`)
        const glueSrc = join(outDir, `${cdyLib}.mjs`)
        for (const file of [wasmSrc, glueSrc]) {
          if (!existsSync(file)) {
            throw new Error(
              `Emscripten output ${file} not found. Ensure napi_build::setup() runs in build.rs.`,
            )
          }
        }
        // Like the WASI flow: a build with debug info ships the module
        // without DWARF and names, and keeps the full one as `.debug.wasm`.
        const wasmBinary = await readFileAsync(wasmSrc)
        const releaseWasmBinary = removeWasmCustomSection(
          wasmBinary,
          isWasmDebugSection,
        )
        if (releaseWasmBinary === wasmBinary) {
          await copyFileAtomic(wasmSrc, dest)
          retiredArtifactPaths.add(
            join(
              this.finalOutputDir,
              destName.replace(/\.wasm$/, '.debug.wasm'),
            ),
          )
        } else {
          await writeFileAtomic(debugDest!, wasmBinary)
          await writeFileAtomic(dest, releaseWasmBinary)
        }
        artifactReplaced = true
        const glueDest = dest.replace(/\.wasm$/, '.mjs')
        const rawGlue = await readFileAsync(glueSrc, 'utf8')
        const supportsBrowser = emscriptenEnvironmentSupportsBrowser(
          this.resolveEmscriptenSettings().environment,
        )
        const patchedGlue = patchEmscriptenGlueJs(
          rawGlue,
          basename(wasmSrc),
          destName,
          (message) => {
            // Pages and workers have no `setImmediate`, so an unpatched glue
            // would fail there on first use.
            if (supportsBrowser) throw new Error(message)
            debug.warn(message)
          },
        )
        await writeFileAtomic(glueDest, patchedGlue, 'utf8')
        this.outputs.push({
          kind: 'js',
          path: glueDest,
        })
      } else if (isWasm) {
        const { ModuleConfig } = await import('@napi-rs/wasm-tools')
        let hasDebugArtifact = false
        debug('Generate debug wasm module')
        try {
          const debugWasmBinary = removeWasmCustomSection(
            new ModuleConfig()
              .generateDwarf(true)
              .generateNameSection(true)
              .generateProducersSection(true)
              .preserveCodeTransform(true)
              .strictValidate(false)
              .parse(await readFileAsync(src))
              .emitWasm(true),
            'build_id',
          )
          await writeFileAtomic(debugDest!, debugWasmBinary)
          hasDebugArtifact = true
          debug('Generate release wasm module')
          const releaseWasmBinary = removeWasmCustomSection(
            new ModuleConfig()
              .generateDwarf(false)
              .generateNameSection(false)
              .generateProducersSection(false)
              .preserveCodeTransform(false)
              .strictValidate(false)
              .onlyStableFeatures(false)
              .parse(debugWasmBinary)
              .emitWasm(false),
            'build_id',
          )
          await writeFileAtomic(dest, releaseWasmBinary)
          artifactReplaced = true
        } catch (e) {
          debug.warn(
            `Failed to generate debug wasm module: ${(e as any).message ?? e}`,
          )
          await this.unlinkIfExists(debugDest!)
          hasDebugArtifact = false
          await copyFileAtomic(src, dest)
          artifactReplaced = true
          // Retire any previous `.debug.wasm` from the final output directory
          // once this fallback `.wasm` passes verification and commits.
          retiredArtifactPaths.add(
            join(
              this.finalOutputDir,
              destName.replace(/\.wasm$/, '.debug.wasm'),
            ),
          )
        }
        if (this.target.platform === 'wasi') {
          const hasThreads = wasiTargetHasThreads(this.target)
          const resolvedStack =
            this.resolvedWasmStackSize ??
            resolveWasmStackSize(
              this.config.wasm,
              hasThreads,
              process.env.NAPI_WASI_STACK_SIZE,
            )
          const resolvedMemory = resolveWasmMemory(this.config.wasm, hasThreads)
          const initialMemorySource =
            !hasThreads &&
            this.config.wasm?.threadlessInitialMemory !== undefined
              ? 'napi.wasm.threadlessInitialMemory'
              : 'napi.wasm.initialMemory'
          const verifyOptions: VerifyWasiReactorOptions = {
            expectedStackSizeBytes: resolvedStack.stackSizeBytes,
            stackSizeSource: resolvedStack.source,
            initialMemoryPages: resolvedMemory.initialMemory,
            initialMemorySource,
            maximumMemoryPages: resolvedMemory.maximumMemory,
          }
          await verifyWasiReactor(dest, verifyOptions)
          if (hasDebugArtifact && debugDest) {
            await verifyWasiReactor(debugDest, verifyOptions)
          }
        }
      } else {
        await copyFileAtomic(src, dest)
        artifactReplaced = true
        // OpenHarmony devices refuse to load unsigned `.so` files, so inject
        // the fs-verity `.codesign` self-signature unless `--no-ohos-sign`.
        if (
          this.target.platform === 'openharmony' &&
          this.options.ohosSign !== false
        ) {
          debug('Self-signing OpenHarmony artifact:')
          debug('  %i', dest)
          try {
            // Force mode: the OHOS SDK linker can already self-sign artifacts
            // when its opt-in code-signing is enabled — strip that signature
            // and re-sign rather than failing on the existing `.codesign`
            // section.
            signFileAtomic(dest, true)
            // Re-verify the signature we just wrote so a corrupt or
            // mis-injected `.codesign` section is surfaced immediately.
            const { ok, reason } = checkSelfsign(readFileSync(dest))
            if (!ok) {
              debug.warn(
                `OpenHarmony self-sign verification failed: ${dest}: ${reason}`,
              )
            }
          } catch (e) {
            // Self-signing is best-effort: HarmonyOS only ships on aarch64,
            // and the algorithm (like the official binary-sign-tool) is only
            // exercised against aarch64 artifacts — warn instead of failing
            // the whole build when e.g. an x86_64 artifact cannot be signed.
            // signElf rejects before writing anything, so `dest` still holds
            // the copied artifact.
            debug.warn(
              `Skip OpenHarmony self-signing: ${dest}: ${(e as Error).message}`,
            )
          }
        }
      }
      this.outputs.push({
        kind: dest.endsWith('.node') ? 'node' : isWasm ? 'wasm' : 'exe',
        path: dest,
      })
      return wasmBinaryName ? join(this.outputDir, wasmBinaryName) : null
    } catch (e) {
      if (artifactReplaced) {
        await Promise.all(
          [dest, debugDest]
            .filter((path): path is string => path !== undefined)
            .map((path) => this.unlinkIfExists(path)),
        )
      }
      throw new Error('Failed to copy artifact', { cause: e })
    }
  }

  private getArtifactNames() {
    if (this.cdyLibName) {
      const cdyLib = this.cdyLibName.replace(/-/g, '_')
      // When building a wasi target, name the wasm artifact after the flavor
      // being built (two wasi flavors may be declared side by side); for
      // non-wasi builds fall back to the first declared wasi target so the
      // loader set can still be regenerated deterministically.
      const wasiTarget =
        this.target.platform === 'wasi'
          ? this.target
          : this.config.targets.find((t) => t.platform === 'wasi')

      const srcName =
        this.target.platform === 'darwin'
          ? `lib${cdyLib}.dylib`
          : this.target.platform === 'win32'
            ? `${cdyLib}.dll`
            : isWasmArtifact(this.target)
              ? `${cdyLib}.wasm`
              : `lib${cdyLib}.so`

      const destName = createArtifactDestinationName(
        this.config.binaryName,
        this.target,
        srcName,
        this.options.platform ?? false,
      )

      const wasmTarget =
        this.target.platform === 'emscripten' ? this.target : wasiTarget

      return [
        srcName,
        destName,
        wasmTarget
          ? `${this.config.binaryName}.${wasmTarget.platformArchABI}.wasm`
          : null,
      ]
    } else if (this.binName) {
      const srcName =
        this.target.platform === 'win32' ? `${this.binName}.exe` : this.binName

      return [srcName, srcName]
    }

    return []
  }

  private async generateTypeDef() {
    const typeDefDir = this.envs.NAPI_TYPE_DEF_TMP_FOLDER
    if (!this.enableTypeDef) {
      return []
    }

    // Declare the loader export only for builds that actually emit a loader:
    // the native root loader (`--platform` without `--no-js-binding`) or a WASI
    // flavor loader set this build writes. Whether the root loader is written
    // also depends on the exports typegen is about to produce, so the decision
    // travels as a predicate — see `bindingTargetDeclarationPredicate`.
    const declareBindingTarget = bindingTargetDeclarationPredicate({
      rootLoaderCandidate:
        Boolean(this.options.platform) && !this.options.noJsBinding,
      // the same fallback list `writeJsBinding` is handed
      hasWasiFallback: this.declaredWasiFlavors().length > 0,
      emitsWasmLoader: await this.willEmitWasmLoader(),
    })

    const { exports, dts, dtsWithTypeImports, header } = await generateTypeDef({
      typeDefDir,
      noDtsHeader: this.options.noDtsHeader,
      dtsHeader: this.options.dtsHeader,
      configDtsHeader: this.config.dtsHeader,
      configDtsHeaderFile: this.config.dtsHeaderFile,
      constEnum: this.options.constEnum ?? this.config.constEnum,
      runtimeStringEnum:
        this.options.runtimeStringEnum ?? this.config.runtimeStringEnum,
      cwd: this.options.cwd,
      declareBindingTarget,
    })
    // The name is reserved exactly when a loader reports it and this file
    // declares it — one condition, so ask the one predicate. A build that emits
    // no loader (no `--platform`, or `--no-js`, with no WASI loader set
    // regenerated) declares nothing, and must keep accepting an addon export of
    // this name the way every release before the export did.
    if (declareBindingTarget(exports)) {
      assertBindingTargetIdentFree(exports)
    }
    this.typeDefContent = dts
    this.typeDefWithTypeImports = dtsWithTypeImports
    this.typeDefRenderedHeader = header

    if (!this.options.noRootDts) {
      const typeDefRelativePath = this.options.dts ?? 'index.d.ts'
      const finalDest = join(this.finalOutputDir, typeDefRelativePath)
      const dest = this.getStagedOutputPath(finalDest)

      try {
        debug('Writing type def to:')
        debug('  %i', dest)
        assertWritableOutputDestination(finalDest)
        await mkdirAsync(dirname(dest), { recursive: true })
        await writeFileAtomic(dest, dts, 'utf-8')
      } catch (e) {
        throw new Error(`Failed to write type def file ${dest}`, { cause: e })
      }

      // The file is written unconditionally above, so track it whenever this
      // build filled it. Runtime exports are one reason it has content; the
      // `__napiBindingTarget` declaration is another, and a crate that registers
      // everything from a `#[napi(module_exports)]` hook has only the second.
      // `--pipe` (`cli/src/commands/build.ts`) and the `NapiCli.build` return
      // value see registered outputs only.
      if (dts.length > 0) {
        this.outputs.push({ kind: 'dts', path: dest })
      }
    }

    return exports
  }

  private getStagedOutputPath(finalPath: string) {
    if (this.outputDir === this.finalOutputDir) {
      return finalPath
    }
    const relativePath = relative(this.finalOutputDir, finalPath)
    if (
      relativePath !== '..' &&
      !relativePath.startsWith(`..${sep}`) &&
      !isAbsolute(relativePath)
    ) {
      return join(this.outputDir, relativePath)
    }
    const stagedPath = join(
      this.outputDir,
      '.napi-external',
      createHash('sha256').update(finalPath).digest('hex'),
    )
    this.stagedOutputDestinations.set(stagedPath, finalPath)
    return stagedPath
  }

  /**
   * `platformArchABI`s of every WASI flavor this build's loaders can reference,
   * in fallback preference order (threaded first). The generated root loader
   * also lets consumers pin one exact declared flavor with
   * NAPI_RS_WASI_FLAVOR.
   */
  private declaredWasiFlavors(): string[] {
    const declaredWasiTargets = this.config.targets.filter(
      (t) => t.platform === 'wasi',
    )
    // A direct `napi build --target wasm32-wasip1` (or any wasi triple) must
    // participate even when the config does not declare that target —
    // `writeWasiBinding` emits its loader set, so the index chain has to
    // reference the same flavor.
    if (
      this.target.platform === 'wasi' &&
      !declaredWasiTargets.some(
        (t) => t.platformArchABI === this.target.platformArchABI,
      )
    ) {
      declaredWasiTargets.push(this.target)
    }
    return [
      ...new Set(
        [
          ...declaredWasiTargets.filter(wasiTargetHasThreads),
          ...declaredWasiTargets.filter((t) => !wasiTargetHasThreads(t)),
        ].map((t) => t.platformArchABI),
      ),
    ]
  }

  private async writeJsBinding(idents: string[]) {
    // No reserved-name check here: it belongs to the decision that emits the
    // declaration, which lives in `generateTypeDef` above. `writeJsBinding`
    // runs for every cdylib build, including the ones that write no loader.
    const wasiFlavors = this.declaredWasiFlavors()
    return writeJsBinding({
      platform: this.options.platform,
      noJsBinding: this.options.noJsBinding,
      idents,
      jsBinding: this.options.jsBinding,
      format: this.options.format,
      binaryName: this.config.binaryName,
      packageName: this.options.jsPackageName ?? this.config.packageName,
      version: process.env.npm_new_version ?? this.config.packageJson.version,
      outputDir: this.outputDir,
      wasiFlavors,
      fallbackBinding: normalizeFallbackBinding(this.config.fallbackBinding),
    })
  }

  private async writeWasiBinding(
    distFileName: string | undefined | null,
    idents: string[],
  ) {
    if (distFileName) {
      const { dir } = parse(distFileName)
      // A WASI build owns the export/declaration metadata for its flavor.
      // Non-WASI builds use that metadata to regenerate declared loader sets
      // without substituting the native surface. Legacy flavor files without
      // metadata remain untouched. Two triples mapping to the same
      // `platformArchABI` (e.g. `wasm32-wasip1-threads` and
      // `wasm32-wasi-preview1-threads`) describe the same artifact set, so
      // dedupe on it.
      const wasiTargets: Target[] = []
      const seen = new Set<string>()
      const declaredWasiTargets =
        this.target.platform === 'wasi'
          ? [this.target]
          : this.config.targets.filter((t) => t.platform === 'wasi')
      for (const wasiTarget of declaredWasiTargets) {
        if (seen.has(wasiTarget.platformArchABI)) {
          continue
        }
        seen.add(wasiTarget.platformArchABI)
        wasiTargets.push(wasiTarget)
      }
      const outputs: Output[] = []
      const metadataByFlavor = new Map<string, WasiBindingMetadata>()
      for (const wasiTarget of wasiTargets) {
        const metadata =
          this.target.platform === 'wasi' &&
          wasiTarget.platformArchABI === this.target.platformArchABI
            ? { exports: idents }
            : await this.readExistingWasiBindingMetadata(wasiTarget)
        if (!metadata) {
          continue
        }
        metadataByFlavor.set(wasiTarget.platformArchABI, metadata)
        outputs.push(
          ...(await this.writeWasiBindingForTarget(wasiTarget, dir, metadata)),
        )
      }
      if (wasiTargets.length > 0) {
        // The browser entry re-exports a single flavor: the non-threaded one
        // when declared (browser environments without cross-origin isolation
        // cannot use the threaded flavor). An explicit WASI build target is
        // authoritative, even when package config declares another flavor.
        const browserFlavor = selectWasiBrowserTarget(
          this.target,
          this.config.targets,
          wasiTargets,
        )
        const browserEntryPath = join(dir, 'browser.js')
        const browserMetadata = metadataByFlavor.get(
          browserFlavor.platformArchABI,
        )
        if (browserMetadata) {
          await writeFileAtomic(
            browserEntryPath,
            createWasiBrowserEntry(
              this.config.packageName,
              browserFlavor.platformArchABI,
              browserMetadata.exports,
            ),
          )
          outputs.push({ kind: 'js', path: browserEntryPath })
        } else {
          const existingBrowserEntryPath = join(
            this.finalOutputDir,
            'browser.js',
          )
          if (await fileExists(existingBrowserEntryPath)) {
            await copyFileAtomic(existingBrowserEntryPath, browserEntryPath)
            outputs.push({ kind: 'js', path: browserEntryPath })
          }
        }
      }
      return outputs
    }
    return []
  }

  private async writeWasiBindingForTarget(
    wasiTarget: Target,
    dir: string,
    metadata: WasiBindingMetadata,
  ): Promise<Output[]> {
    const { exports: idents } = metadata
    const asyncRuntime = this.config.wasm?.asyncRuntime === true
    const hostContract = checkAsyncRuntimeHostContract({
      idents,
      asyncRuntime,
      typeDefAvailable: this.enableTypeDef,
      packageName: this.config.packageName,
    })
    if (hostContract.error) {
      throw new Error(hostContract.error)
    }
    if (hostContract.warning) {
      debug.warn(hostContract.warning)
    }
    const hasThreads = wasiTargetHasThreads(wasiTarget)
    const { initialMemory, maximumMemory } = resolveWasmMemory(
      this.config.wasm,
      hasThreads,
    )
    const loaderSuffix = wasiLoaderSuffix(wasiTarget.platformArchABI)
    // the wasm file stem referenced from inside the loaders
    const name = `${this.config.binaryName}.${wasiTarget.platformArchABI}`
    const bindingPath = join(
      dir,
      `${this.config.binaryName}.${loaderSuffix}.cjs`,
    )
    const browserBindingPath = join(
      dir,
      `${this.config.binaryName}.${loaderSuffix}-browser.js`,
    )
    const bindingTypeDefPath = join(
      dir,
      `${this.config.binaryName}.${loaderSuffix}.d.cts`,
    )
    // A flavor's own export list, not the root type-def's: this is reached only
    // once `writeWasiBinding` has metadata for the flavor, i.e. only when this
    // loader set really is written. The root-side check lives in
    // `Builder.generateTypeDef`, gated on the same predicate as the
    // declaration — do not re-add an unconditional one here or there.
    assertBindingTargetIdentFree(idents)
    // No stamp here. `createWasiBinding` emits the only one, inside the
    // initialization `try` that rolls the environment back — both the guard and
    // the assignment can throw, and neither may escape past that boundary. The
    // assignment there is what `cjs-module-lexer` reads, so this tail stays
    // purely declarative.
    const exportsCode = [
      `module.exports = __napiModule.exports`,
      ...idents.map(
        (ident) => `module.exports.${ident} = __napiModule.exports.${ident}`,
      ),
    ].join('\n')
    await writeFileAtomic(
      bindingPath,
      createWasiArtifactMetadata(
        this.options.platform && !this.options.noJsBinding
          ? (this.options.jsBinding ?? 'index.js')
          : null,
        this.config.binaryName,
        idents,
      ) +
        createWasiBinding(
          name,
          this.config.packageName,
          initialMemory,
          maximumMemory,
          hasThreads,
          wasiTarget.platformArchABI,
          `${this.config.binaryName}.${wasiTarget.platformArchABI}`,
          asyncRuntime,
        ) +
        exportsCode +
        '\n',
      'utf8',
    )
    await writeFileAtomic(
      browserBindingPath,
      createWasiBrowserBinding(
        name,
        initialMemory,
        maximumMemory,
        this.config.wasm?.browser?.fs,
        this.config.wasm?.browser?.asyncInit,
        this.config.wasm?.browser?.buffer,
        this.config.wasm?.browser?.errorEvent,
        hasThreads,
        wasiTarget.platformArchABI,
        asyncRuntime,
      ) +
        `export default __napiModule.exports\n` +
        idents
          .map(
            (ident) => `export const ${ident} = __napiModule.exports.${ident}`,
          )
          .join('\n') +
        '\n',
      'utf8',
    )
    let bindingTypeDef = metadata.bindingTypeDef
    if (bindingTypeDef === undefined) {
      const finalSourceTypeDefPath = join(
        this.finalOutputDir,
        this.options.dts ?? 'index.d.ts',
      )
      const sourceTypeDef = this.enableTypeDef
        ? (this.typeDefContent ?? '')
        : `${DEFAULT_TYPE_DEF_HEADER}
declare const binding: Record<string, unknown>
export = binding
`
      const selectedSourceTypeDef =
        !hasThreads &&
        this.config.wasm?.browser?.buffer === true &&
        this.typeDefWithTypeImports
          ? this.typeDefWithTypeImports
          : sourceTypeDef
      bindingTypeDef = this.enableTypeDef
        ? prepareWasiBindingTypeDef(
            selectedSourceTypeDef,
            finalSourceTypeDefPath,
            join(
              this.finalOutputDir,
              relative(this.outputDir, bindingTypeDefPath),
            ),
            hasThreads,
            this.config.packageJson.type,
          )
        : hasThreads
          ? selectedSourceTypeDef
          : removeNodeStreamWebTypeImports(selectedSourceTypeDef)
    }
    // This flavor's loaders report a compile-time-fixed identity, so this file
    // declares that one literal: the root entry's union exists only for
    // `NAPI_RS_NATIVE_LIBRARY_PATH`, which no flavor loader reads. On the fresh
    // path that narrows the union inherited from the root `index.d.ts`; on the
    // preserved path it refreshes a file kept from an earlier build, which may
    // predate the `__napiBindingTarget` export the loader written above carries.
    bindingTypeDef = ensureBindingTargetDeclaration(
      bindingTypeDef,
      wasiTarget.platformArchABI,
      this.typeDefRenderedHeader,
    )
    await writeFileAtomic(bindingTypeDefPath, bindingTypeDef, 'utf8')
    const outputs: Output[] = [
      { kind: 'js', path: bindingPath },
      { kind: 'js', path: browserBindingPath },
      { kind: 'dts', path: bindingTypeDefPath },
    ]
    if (hasThreads) {
      // worker scripts are only referenced by the threaded loaders
      const workerPath = join(dir, 'wasi-worker.mjs')
      const browserWorkerPath = join(dir, 'wasi-worker-browser.mjs')
      await writeFileAtomic(workerPath, WASI_WORKER_TEMPLATE, 'utf8')
      await writeFileAtomic(
        browserWorkerPath,
        createWasiBrowserWorkerBinding(
          this.config.wasm?.browser?.fs ?? false,
          this.config.wasm?.browser?.errorEvent ?? false,
        ),
        'utf8',
      )
      outputs.push(
        { kind: 'js', path: workerPath },
        { kind: 'js', path: browserWorkerPath },
      )
    } else {
      // the deferred workerd-safe loader only exists for non-threaded flavors
      const deferredBindingPath = join(
        dir,
        `${this.config.binaryName}.${loaderSuffix}-deferred.js`,
      )
      const deferredTypeDefPath = join(
        dir,
        `${this.config.binaryName}.${loaderSuffix}-deferred.d.ts`,
      )
      await writeFileAtomic(
        deferredBindingPath,
        createWasiDeferredBrowserBinding(
          name,
          initialMemory,
          maximumMemory,
          this.config.wasm?.browser?.buffer,
          wasiTarget.platformArchABI,
          asyncRuntime,
        ),
        'utf8',
      )
      await writeFileAtomic(
        deferredTypeDefPath,
        createWasiDeferredBindingTypeDef(
          `./${this.config.binaryName}.${loaderSuffix}.cjs`,
          this.enableTypeDef,
          wasiTarget.platformArchABI,
        ),
        'utf8',
      )
      outputs.push(
        { kind: 'js', path: deferredBindingPath },
        { kind: 'dts', path: deferredTypeDefPath },
      )
    }
    return outputs
  }

  private async writeEmscriptenBinding(
    distFileName: string | undefined | null,
    idents: string[],
  ): Promise<Output[]> {
    if (!distFileName || this.target.platform !== 'emscripten') {
      return []
    }
    const { dir } = parse(distFileName)
    const asyncRuntime = this.config.wasm?.asyncRuntime === true
    const hostContract = checkAsyncRuntimeHostContract({
      idents,
      asyncRuntime,
      typeDefAvailable: this.enableTypeDef,
      packageName: this.config.packageName,
    })
    if (hostContract.error) {
      throw new Error(hostContract.error)
    }
    if (hostContract.warning) {
      debug.warn(hostContract.warning)
    }

    const platformArchABI = this.target.platformArchABI
    const wasmFileStem = `${this.config.binaryName}.${platformArchABI}`
    const layout = emscriptenPackageLayout(
      this.config.binaryName,
      platformArchABI,
      emscriptenEnvironmentSupportsBrowser(
        this.resolveEmscriptenSettings().environment,
      ),
    )

    const nodeBindingPath = join(dir, layout.loader)
    const deferredBindingPath = join(dir, layout.deferred)
    const deferredTypeDefPath = join(dir, layout.deferredTypeDef)
    const bindingTypeDefPath = join(dir, layout.loaderTypeDef)

    await writeFileAtomic(
      nodeBindingPath,
      createEmscriptenNodeBinding(
        wasmFileStem,
        idents,
        platformArchABI,
        asyncRuntime,
      ),
      'utf8',
    )
    const browserBindingPath = layout.browser && join(dir, layout.browser)
    if (browserBindingPath) {
      await writeFileAtomic(
        browserBindingPath,
        createEmscriptenBrowserBinding(
          wasmFileStem,
          idents,
          platformArchABI,
          asyncRuntime,
        ),
        'utf8',
      )
    }
    await writeFileAtomic(
      deferredBindingPath,
      createEmscriptenDeferredBinding(
        wasmFileStem,
        platformArchABI,
        asyncRuntime,
      ),
      'utf8',
    )
    await writeFileAtomic(
      deferredTypeDefPath,
      createEmscriptenDeferredBindingTypeDef(
        `./${layout.loader}`,
        this.enableTypeDef,
        platformArchABI,
      ),
      'utf8',
    )

    const sourceTypeDef = this.enableTypeDef
      ? (this.typeDefContent ?? '')
      : `${DEFAULT_TYPE_DEF_HEADER}
declare const binding: Record<string, unknown>
export default binding
`
    const strippedTypeDef = removeNodeStreamWebTypeImports(sourceTypeDef)
    const rebasedTypeDef = this.enableTypeDef
      ? rebaseDeclarationSpecifiers(
          strippedTypeDef,
          join(this.finalOutputDir, this.options.dts ?? 'index.d.ts'),
          join(
            this.finalOutputDir,
            relative(this.outputDir, bindingTypeDefPath),
          ),
        )
      : strippedTypeDef
    const bindingTypeDef = appendEmscriptenLoaderDeclarations(
      ensureBindingTargetDeclaration(
        rebasedTypeDef,
        platformArchABI,
        this.typeDefRenderedHeader,
      ),
      `./${basename(nodeBindingPath)}`,
      platformArchABI,
    )
    await writeFileAtomic(bindingTypeDefPath, bindingTypeDef, 'utf8')

    const outputs: Output[] = [
      { kind: 'js', path: nodeBindingPath },
      ...(browserBindingPath
        ? [{ kind: 'js' as const, path: browserBindingPath }]
        : []),
      { kind: 'js', path: deferredBindingPath },
      { kind: 'dts', path: deferredTypeDefPath },
      { kind: 'dts', path: bindingTypeDefPath },
    ]

    return outputs
  }

  private setEnvIfNotExists(env: string, value: string) {
    if (!process.env[env]) {
      this.envs[env] = value
    }
  }
}

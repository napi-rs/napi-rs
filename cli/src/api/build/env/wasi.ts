import { existsSync } from 'node:fs'
import { createRequire } from 'node:module'
import { join, resolve } from 'node:path'

import {
  type NapiConfig,
  rustBundledWasiLibc,
  type Target,
  wasiLibcHasNewFutexAbi,
  wasiSdkMajorVersion,
  wasiTargetHasThreads,
} from '../../../utils/index.js'
import { debug } from '../log.js'

import { setEnvIfNotExists } from './set-env.js'

const require = createRequire(import.meta.url)

/**
 * Name of the emnapi archive directory built against the wasi-sdk 34 ABI.
 * Only the threaded target has one: the signature change it carries lives in
 * the threads-only futex code.
 */
export const EMNAPI_WASI_SDK_34_LINK_DIR = 'wasm32-wasip1-threads-wasi-sdk-34'

export interface EmnapiLinkDirSelection {
  /** Directory name under `emnapi/lib` whose archives should be linked. */
  linkDirName: string
  /** Detected wasi-sdk major version, `null` when no wasi-sdk is configured. */
  wasiSdkMajor: number | null
  /** `true` when the toolchain needs the wasi-sdk 34 archives. */
  needsWasiSdk34: boolean
}

/**
 * Pick the emnapi archive directory for a WASI build.
 *
 * wasi-libc removed the unused `int op` parameter from
 * `__wasilibc_futex_wait_atomic_wait` / `__wasilibc_futex_wait_maybe_busy`,
 * and wasi-sdk 34 is the first release shipping the 3-argument signature.
 * Linking the legacy 4-argument archives against a wasi-sdk >= 34 sysroot
 * makes `wasm-ld` report `function signature mismatch` and emit an invalid
 * wasm module, so emnapi publishes a second archive set for the new ABI and
 * the directory has to be chosen by wasi-sdk version, not by target triple.
 *
 * Without `WASI_SDK_PATH`, cargo links through `rust-lld` against the
 * wasi-libc bundled with the Rust standard library, so that archive is
 * probed instead. Rust picked up wasi-sdk 34 in rust-lang/rust#161773, which
 * lands in 1.100, and a toolchain carrying it needs the new archives even
 * though no wasi-sdk is configured.
 *
 * The legacy directory stays the default whenever the ABI cannot be
 * determined, and older emnapi releases ship it alone.
 */
export function selectEmnapiLinkDir(
  emnapiLibDir: string,
  wasiTarget: string,
  hasThreads: boolean,
  wasiSdkPath: string | undefined,
  {
    cwd,
    rustWasiLibc,
  }: {
    // The directory Cargo is spawned in. It selects the toolchain, so the
    // sysroot probe has to use it too.
    cwd?: string
    // Omit to resolve the Rust sysroot lazily, so a configured wasi-sdk never
    // pays for a `rustc` invocation. Pass `null` to skip the probe.
    rustWasiLibc?: string | null
  } = {},
): EmnapiLinkDirSelection {
  const usingWasiSdk = Boolean(wasiSdkPath) && existsSync(wasiSdkPath!)
  const wasiSdkMajor = usingWasiSdk ? wasiSdkMajorVersion(wasiSdkPath!) : null
  // Whichever wasi-libc actually gets linked decides the ABI: the wasi-sdk
  // sysroot when one is configured, otherwise the copy bundled with the Rust
  // standard library. Only the threaded target has a second archive set, so
  // `hasThreads` gates the probe as well as the result — a threadless build
  // must not pay for a `rustc` invocation and an archive read it cannot use.
  const needsWasiSdk34 =
    hasThreads &&
    (usingWasiSdk
      ? wasiSdkMajor !== null && wasiSdkMajor >= 34
      : wasiLibcHasNewFutexAbi(
          rustWasiLibc === undefined
            ? rustBundledWasiLibc(wasiTarget, cwd)
            : rustWasiLibc,
        ) === true)
  const linkDirName =
    needsWasiSdk34 &&
    existsSync(join(emnapiLibDir, EMNAPI_WASI_SDK_34_LINK_DIR))
      ? EMNAPI_WASI_SDK_34_LINK_DIR
      : wasiTarget
  return { linkDirName, wasiSdkMajor, needsWasiSdk34 }
}

export function createWasiCompilerFlags(
  wasiSdkPath: string,
  wasiTarget: string,
  hasThreads: boolean,
  shellEscapedFlags = true,
) {
  const compileArguments = [
    `--target=${wasiTarget}`,
    `--sysroot=${join(wasiSdkPath, 'share', 'wasi-sysroot')}`,
    ...(hasThreads ? ['-pthread'] : []),
    '-mllvm',
    '-wasm-enable-sjlj',
  ]
  const linkerArguments = [
    `-fuse-ld=${join(wasiSdkPath, 'bin', 'wasm-ld')}`,
    `--target=${wasiTarget}`,
  ]
  return {
    compileFlags: joinCompilerArguments(compileArguments, shellEscapedFlags),
    linkerFlags: joinCompilerArguments(linkerArguments, shellEscapedFlags),
  }
}

function joinCompilerArguments(
  arguments_: string[],
  shellEscapedFlags: boolean,
) {
  if (!shellEscapedFlags) {
    const argumentWithWhitespace = arguments_.find((argument) =>
      /\s/.test(argument),
    )
    if (argumentWithWhitespace) {
      throw new Error(
        `CC_SHELL_ESCAPED_FLAGS disables shell parsing, so the WASI SDK argument cannot contain whitespace: ${argumentWithWhitespace}`,
      )
    }
    return arguments_.join(' ')
  }
  return arguments_
    .map((argument) => `'${argument.replaceAll("'", "'\\''")}'`)
    .join(' ')
}

function envBoolean(value: string | undefined) {
  return (
    value !== undefined &&
    value !== '' &&
    value !== '0' &&
    value !== 'false' &&
    value !== 'no'
  )
}

export function setWasiEnv(
  envs: Record<string, string>,
  target: Target,
  wasm: NapiConfig['wasm'],
  cwd: string,
) {
  const hasThreads = wasiTargetHasThreads(target)
  if (wasm?.stackSizeBytes !== undefined) {
    setEnvIfNotExists(envs, 'NAPI_WASI_STACK_SIZE', String(wasm.stackSizeBytes))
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
    { cwd },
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
  envs.EMNAPI_LINK_DIR = emnapi
  const projectRequire = createRequire(resolve(cwd, 'package.json'))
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
    envs.CARGO_TARGET_WASM32_WASI_PREVIEW1_THREADS_LINKER = join(
      WASI_SDK_PATH,
      'bin',
      'wasm-ld',
    )
    envs.CARGO_TARGET_WASM32_WASIP1_LINKER = join(
      WASI_SDK_PATH,
      'bin',
      'wasm-ld',
    )
    envs.CARGO_TARGET_WASM32_WASIP1_THREADS_LINKER = join(
      WASI_SDK_PATH,
      'bin',
      'wasm-ld',
    )
    envs.CARGO_TARGET_WASM32_WASIP2_LINKER = join(
      WASI_SDK_PATH,
      'bin',
      'wasm-ld',
    )
    setEnvIfNotExists(envs, 'TARGET_CC', join(WASI_SDK_PATH, 'bin', 'clang'))
    setEnvIfNotExists(envs, 'TARGET_CXX', join(WASI_SDK_PATH, 'bin', 'clang++'))
    setEnvIfNotExists(envs, 'TARGET_AR', join(WASI_SDK_PATH, 'bin', 'ar'))
    setEnvIfNotExists(
      envs,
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
    setEnvIfNotExists(envs, 'CC_SHELL_ESCAPED_FLAGS', '1')
    setEnvIfNotExists(envs, 'TARGET_CFLAGS', compileFlags)
    setEnvIfNotExists(envs, 'TARGET_CXXFLAGS', compileFlags)
    setEnvIfNotExists(envs, `TARGET_LDFLAGS`, linkerFlags)
  }
}

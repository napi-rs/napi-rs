import * as colors from 'colorette'

import type { Target } from '../../../utils/index.js'
import type { ParsedBuildOptions } from '../options.js'

export function setAndroidEnv(
  envs: Record<string, string>,
  target: Target,
  options: Pick<ParsedBuildOptions, 'useCross' | 'crossCompile'>,
) {
  // Native Android hosts, `cross`, and `cargo zigbuild` (`zig cc` links,
  // no NDK involved) provide their own Android toolchains.
  if (
    process.platform === 'android' ||
    options.useCross ||
    options.crossCompile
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

  const targetArch = target.arch === 'arm' ? 'armv7a' : 'aarch64'
  const targetPlatform = target.arch === 'arm' ? 'androideabi24' : 'android24'
  const hostPlatform =
    process.platform === 'darwin'
      ? 'darwin'
      : process.platform === 'win32'
        ? 'windows'
        : 'linux'
  const toolchainBin = `${ANDROID_NDK_LATEST_HOME}/toolchains/llvm/prebuilt/${hostPlatform}-x86_64/bin`
  Object.assign(envs, {
    CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER: `${toolchainBin}/${targetArch}-linux-android24-clang`,
    CARGO_TARGET_ARMV7_LINUX_ANDROIDEABI_LINKER: `${toolchainBin}/${targetArch}-linux-androideabi24-clang`,
    TARGET_CC: `${toolchainBin}/${targetArch}-linux-${targetPlatform}-clang`,
    TARGET_CXX: `${toolchainBin}/${targetArch}-linux-${targetPlatform}-clang++`,
    TARGET_AR: `${toolchainBin}/llvm-ar`,
    TARGET_RANLIB: `${toolchainBin}/llvm-ranlib`,
    ANDROID_NDK: ANDROID_NDK_LATEST_HOME,
    PATH: `${toolchainBin}${process.platform === 'win32' ? ';' : ':'}${process.env.PATH}`,
  })
}

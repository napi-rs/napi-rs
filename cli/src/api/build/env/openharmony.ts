import * as colors from 'colorette'

import { debug } from '../log.js'

import { setEnvIfNotExists } from './set-env.js'

export function setOpenHarmonyEnv(
  envs: Record<string, string>,
  cargoTriple: string,
) {
  const { OHOS_SDK_PATH, OHOS_SDK_NATIVE } = process.env
  const ndkPath = OHOS_SDK_PATH ? `${OHOS_SDK_PATH}/native` : OHOS_SDK_NATIVE
  // @ts-expect-error
  if (!ndkPath && process.platform !== 'openharmony') {
    debug.warn(
      `${colors.red('OHOS_SDK_PATH')} or ${colors.red('OHOS_SDK_NATIVE')} environment variable is missing`,
    )
    return
  }
  const linkerName = `CARGO_TARGET_${cargoTriple.toUpperCase().replace(/-/g, '_')}_LINKER`
  const ranPath = `${ndkPath}/llvm/bin/llvm-ranlib`
  const arPath = `${ndkPath}/llvm/bin/llvm-ar`
  const ccPath = `${ndkPath}/llvm/bin/${cargoTriple}-clang`
  const cxxPath = `${ndkPath}/llvm/bin/${cargoTriple}-clang++`
  const asPath = `${ndkPath}/llvm/bin/llvm-as`
  const ldPath = `${ndkPath}/llvm/bin/ld.lld`
  const stripPath = `${ndkPath}/llvm/bin/llvm-strip`
  const objDumpPath = `${ndkPath}/llvm/bin/llvm-objdump`
  const objCopyPath = `${ndkPath}/llvm/bin/llvm-objcopy`
  const nmPath = `${ndkPath}/llvm/bin/llvm-nm`
  const binPath = `${ndkPath}/llvm/bin`
  const libPath = `${ndkPath}/llvm/lib`

  setEnvIfNotExists(envs, 'LIBCLANG_PATH', libPath)
  setEnvIfNotExists(envs, 'DEP_ATOMIC', 'clang_rt.builtins')
  setEnvIfNotExists(envs, linkerName, ccPath)
  setEnvIfNotExists(envs, 'TARGET_CC', ccPath)
  setEnvIfNotExists(envs, 'TARGET_CXX', cxxPath)
  setEnvIfNotExists(envs, 'TARGET_AR', arPath)
  setEnvIfNotExists(envs, 'TARGET_RANLIB', ranPath)
  setEnvIfNotExists(envs, 'TARGET_AS', asPath)
  setEnvIfNotExists(envs, 'TARGET_LD', ldPath)
  setEnvIfNotExists(envs, 'TARGET_STRIP', stripPath)
  setEnvIfNotExists(envs, 'TARGET_OBJDUMP', objDumpPath)
  setEnvIfNotExists(envs, 'TARGET_OBJCOPY', objCopyPath)
  setEnvIfNotExists(envs, 'TARGET_NM', nmPath)
  envs.PATH = `${binPath}${process.platform === 'win32' ? ';' : ':'}${process.env.PATH}`
}

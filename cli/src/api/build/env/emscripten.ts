import { execFileSync } from 'node:child_process'
import { existsSync, mkdirSync } from 'node:fs'
import { createRequire } from 'node:module'
import { dirname, join, resolve } from 'node:path'

import { gte } from 'semver'

import {
  emscriptenEnvironmentSupportsBrowser,
  type NapiConfig,
} from '../../../utils/index.js'
import { type RequiredFlag, withMissingFlags } from '../cargo-options.js'
import { debug } from '../log.js'
import {
  resolveEmscriptenMemoryBytes,
  validateWasmStackSizeBytes,
} from '../wasm-memory.js'

import { setEnvIfNotExists } from './set-env.js'

const require = createRequire(import.meta.url)

// Oldest emnapi whose Emscripten JS library links with current emcc.
const MIN_EMSCRIPTEN_EMNAPI_VERSION = '2.0.0-beta.2'

/**
 * Emscripten settings the CLI acts on. Each one is resolved in this one place
 * (env var, then `napi.wasm.emscripten`, then default) and the same value is
 * handed to napi-build, so the loaders and the link flags never disagree.
 */
export function resolveEmscriptenSettings(wasm: NapiConfig['wasm']) {
  const config = wasm?.emscripten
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

function probeEmcc(path: string) {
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

export function setEmscriptenEnv(
  envs: Record<string, string>,
  {
    wasm,
    cwd,
    crateName,
    cdyLibName,
    outDir,
  }: {
    wasm: NapiConfig['wasm']
    cwd: string
    crateName: string
    cdyLibName: string | undefined
    outDir: string
  },
) {
  const emscriptenConfig = wasm?.emscripten
  const settings = resolveEmscriptenSettings(wasm)
  const emsdk = process.env.EMSDK
  const currentPath = envs.PATH ?? process.env.PATH ?? ''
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
        envs.PATH = [...missing, currentPath].filter(Boolean).join(pathSep)
      }
    }
  }

  const probeError = probeEmcc(envs.PATH ?? process.env.PATH ?? '')
  if (probeError) {
    if (
      envs.CARGO_TARGET_WASM32_UNKNOWN_EMSCRIPTEN_LINKER ||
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
  if (!envs.EMNAPI_LINK_DIR && !process.env.EMNAPI_LINK_DIR) {
    const projectRequire = createRequire(resolve(cwd, 'package.json'))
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
  setEnvIfNotExists(envs, 'EMNAPI_LINK_DIR', emnapiLinkDir)
  setEnvIfNotExists(envs, 'EMNAPI_PACKAGE_DIR', emnapiPkgDir)

  const { exnref } = settings
  const readEnv = (name: string) =>
    (envs[name] ?? process.env[name] ?? '').trim()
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
    envs[source.name] = withMissingFlags(
      existing,
      requiredRustFlags,
      source.separator,
    )
  }

  if (exnref) {
    envs.EMCC_CFLAGS = withMissingFlags(readEnv('EMCC_CFLAGS'), [
      { check: '-fwasm-exceptions', flag: '-fwasm-exceptions' },
      { check: 'WASM_LEGACY_EXCEPTIONS', flag: '-sWASM_LEGACY_EXCEPTIONS=0' },
    ])
  }

  envs.NAPI_EMSCRIPTEN_EXNREF = exnref ? '1' : '0'
  if (emscriptenConfig?.stackSizeBytes !== undefined) {
    validateWasmStackSizeBytes(
      emscriptenConfig.stackSizeBytes,
      'napi.wasm.emscripten.stackSizeBytes',
    )
    setEnvIfNotExists(
      envs,
      'NAPI_EMSCRIPTEN_STACK_SIZE',
      String(emscriptenConfig.stackSizeBytes),
    )
  }
  envs.NAPI_EMSCRIPTEN_ENVIRONMENT = settings.environment
  for (const [option, env] of [
    ['nodeRawFs', 'NAPI_EMSCRIPTEN_NODERAWFS'],
    ['nodeRawSockets', 'NAPI_EMSCRIPTEN_NODERAWSOCKETS'],
    ['nodeHostEnv', 'NAPI_EMSCRIPTEN_NODE_HOST_ENV'],
  ] as const) {
    const value = emscriptenConfig?.[option]
    if (value !== undefined) {
      setEnvIfNotExists(envs, env, value ? '1' : '0')
    }
  }
  if (settings.jspi) {
    debug.warn(
      'napi.wasm.emscripten.jspi is experimental: pair with `-Cpanic=abort` (unwinding across suspended JSPI activations is untested), and note that concurrent suspended activations require per-activation C stacks.',
    )
  }
  envs.NAPI_EMSCRIPTEN_JSPI = settings.jspi ? '1' : '0'
  const { initialMemory, maximumMemory } = resolveEmscriptenMemoryBytes(wasm)
  if (initialMemory !== undefined) {
    setEnvIfNotExists(
      envs,
      'NAPI_EMSCRIPTEN_INITIAL_MEMORY',
      String(initialMemory),
    )
  }
  if (maximumMemory !== undefined) {
    setEnvIfNotExists(
      envs,
      'NAPI_EMSCRIPTEN_MAXIMUM_MEMORY',
      String(maximumMemory),
    )
  }

  // napi-build links `<lib>.mjs` + `<lib>.wasm` here; see copyArtifact.
  if (cdyLibName) {
    mkdirSync(outDir, { recursive: true })
    envs.NAPI_EMSCRIPTEN_OUT_JS = join(
      outDir,
      `${cdyLibName.replace(/-/g, '_')}.mjs`,
    )
    envs.NAPI_EMSCRIPTEN_OUT_JS_PACKAGE = crateName
  }
}

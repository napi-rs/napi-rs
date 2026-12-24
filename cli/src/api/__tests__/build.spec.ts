import { existsSync } from 'node:fs'
import { exec, spawnSync } from 'node:child_process'
import {
  chmod,
  copyFile,
  mkdir,
  readFile,
  readdir,
  rm,
  stat,
  writeFile,
} from 'node:fs/promises'
import { createRequire } from 'node:module'
import { join, dirname, resolve } from 'node:path'
import { join as posixJoin, sep as posixSep } from 'node:path/posix'
import { sep as win32Sep } from 'node:path/win32'
import { fileURLToPath } from 'node:url'

import type { ExecutionContext } from 'ava'

import {
  buildProject,
  createArtifactDestinationName,
  generateTypeDef,
  hasCargoTargetSelection,
  resolveBuildFormat,
  verifyWasiReactor,
  writeJsBinding,
} from '../build.js'
import { getSystemDefaultTarget, parseTriple } from '../../utils/index.js'
import { createBuildCommand } from '../../index.js'

import { test } from './_build-context.js'
import { buildSyntheticWasiWasm } from './_synthetic-wasm.js'

const __dirname = dirname(fileURLToPath(import.meta.url))
const repoRoot = resolve(__dirname, '../../../..')

test('build pipeline generates bindings and artifacts', async (t) => {
  const { projectDir, typeDefDir } = t.context
  const crateName = 'build_integration'
  const binaryName = 'build-integration'
  const packageName = 'build-integration'
  const version = '0.1.0'
  const target = getSystemDefaultTarget()

  const napiPath = posixJoin(repoRoot, 'crates', 'napi').replaceAll(
    win32Sep,
    posixSep,
  )
  const napiDerivePath = posixJoin(repoRoot, 'crates', 'macro').replaceAll(
    win32Sep,
    posixSep,
  )
  const napiBuildPath = posixJoin(repoRoot, 'crates', 'build').replaceAll(
    win32Sep,
    posixSep,
  )

  await mkdir(join(projectDir, 'src'), { recursive: true })

  const cargoToml = `[package]
name = "${crateName}"
version = "${version}"
edition = "2021"

[lib]
crate-type = ["cdylib"]

[dependencies]
napi = { path = "${napiPath}" }
napi-derive = { path = "${napiDerivePath}" }

[build-dependencies]
napi-build = { path = "${napiBuildPath}" }
`

  await writeFile(join(projectDir, 'Cargo.toml'), cargoToml)
  await writeFile(
    join(projectDir, 'package.json'),
    `${JSON.stringify(
      {
        name: packageName,
        version,
        napi: {
          binaryName,
          targets: [target.triple],
        },
      },
      null,
      2,
    )}\n`,
  )
  await writeFile(
    join(projectDir, 'build.rs'),
    'fn main() {\n    napi_build::setup();\n}\n',
  )
  await writeFile(
    join(projectDir, 'src', 'lib.rs'),
    'use napi_derive::napi;\n\n#[napi]\npub fn sum(a: i32, b: i32) -> i32 {\n    a + b\n}\n',
  )

  const buildCmd = `cargo build --target ${target.triple}`

  await new Promise<void>((resolve, reject) => {
    const child = exec(buildCmd, {
      cwd: projectDir,
      env: { ...process.env, NAPI_TYPE_DEF_TMP_FOLDER: typeDefDir },
    })
    child.stderr?.on('data', (data) => {
      console.error(data.toString())
    })
    child.on('exit', (code) => {
      if (code === 0) {
        resolve()
      } else {
        reject(new Error(`cargo build exited with code ${code ?? 'null'}`))
      }
    })
    child.on('error', reject)
  })

  const files = await readdir(typeDefDir)
  t.true(files.length > 0, 'type definition files should be generated')

  const { exports, dts } = await generateTypeDef({
    typeDefDir,
    cwd: projectDir,
  })

  t.true(exports.includes('sum'), 'generateTypeDef should expose napi exports')

  const jsBinding = await writeJsBinding({
    platform: true,
    idents: exports,
    binaryName,
    packageName,
    version,
    outputDir: projectDir,
  })

  t.truthy(jsBinding)
  t.is(jsBinding?.path, join(projectDir, 'index.js'))

  const libName = crateName.replace(/-/g, '_')
  const srcName =
    target.platform === 'darwin'
      ? `lib${libName}.dylib`
      : target.platform === 'win32'
        ? `${libName}.dll`
        : `lib${libName}.so`
  const profile = 'debug'
  const srcPath = join(projectDir, 'target', target.triple, profile, srcName)
  t.true(existsSync(srcPath), 'compiled artifact should exist')

  const destName = `${binaryName}.${target.platformArchABI}.${srcName.endsWith('.wasm') ? 'wasm' : 'node'}`
  const destPath = join(projectDir, destName)
  await copyFile(srcPath, destPath)
  t.true(existsSync(destPath), 'artifact should be copied to output directory')

  const nodeStat = await stat(destPath)
  t.true(nodeStat.size > 0)

  t.regex(dts, /export declare function sum\(a: number, b: number\): number/)

  const jsPath = join(projectDir, 'index.js')
  t.true(existsSync(jsPath))
  const jsContent = await readFile(jsPath, 'utf-8')
  t.regex(jsContent, /module\.exports\.sum = nativeBinding\.sum/)
})

test('resolveBuildFormat handles defaults, aliases, and conflicts', (t) => {
  const validCases = [
    { options: {}, expected: 'commonjs' },
    { options: { format: 'esm' }, expected: 'esm' },
    { options: { format: 'commonjs' }, expected: 'commonjs' },
    { options: { esm: true }, expected: 'esm' },
    { options: { commonjs: true }, expected: 'commonjs' },
  ] as const

  for (const { options, expected } of validCases) {
    t.is(resolveBuildFormat(options), expected)
  }

  const invalidCases = [
    {
      options: { esm: true, commonjs: true },
      message: /`--esm` and `--commonjs` cannot be used together/,
    },
    {
      options: { format: 'esm', commonjs: true },
      message: /`--format esm` cannot be used with `--commonjs`/,
    },
    {
      options: { format: 'commonjs', esm: true },
      message: /`--format commonjs` cannot be used with `--esm`/,
    },
    {
      options: { format: 'invalid' },
      message: /Invalid build format "invalid"/,
    },
    {
      options: { format: '' },
      message: /Invalid build format ""/,
    },
  ] as const

  for (const { options, message } of invalidCases) {
    t.throws(() => resolveBuildFormat(options), { message })
  }
})

test('generateTypeDef preserves deterministic file order', async (t) => {
  const { projectDir, typeDefDir } = t.context

  await mkdir(join(typeDefDir, 'nested'), { recursive: true })
  await writeFile(
    join(typeDefDir, 'b.type'),
    '{"kind":"fn","name":"zeta","def":"function zeta(): void"}\n',
  )
  await writeFile(
    join(typeDefDir, 'a.type'),
    '{"kind":"fn","name":"alpha","def":"function alpha(): void"}\n',
  )

  const { exports, dts } = await generateTypeDef({
    typeDefDir,
    cwd: projectDir,
  })

  t.deepEqual(exports, ['alpha', 'zeta'])
  t.true(
    dts.indexOf('function alpha(): void') <
      dts.indexOf('function zeta(): void'),
  )
})

test('should throw on emnapi version mismatch in wasm build', async (t) => {
  const { projectDir } = t.context
  const crateName = 'wasm_version_check'
  const binaryName = 'wasm-version-check'
  const packageName = 'wasm-version-check'
  const version = '0.1.0'

  const napiPath = posixJoin(repoRoot, 'crates', 'napi').replaceAll(
    win32Sep,
    posixSep,
  )
  const napiDerivePath = posixJoin(repoRoot, 'crates', 'macro').replaceAll(
    win32Sep,
    posixSep,
  )
  const napiBuildPath = posixJoin(repoRoot, 'crates', 'build').replaceAll(
    win32Sep,
    posixSep,
  )

  await mkdir(join(projectDir, 'src'), { recursive: true })

  const cargoToml = `[package]
name = "${crateName}"
version = "${version}"
edition = "2021"

[lib]
crate-type = ["cdylib"]

[dependencies]
napi = { path = "${napiPath}", features = ["noop"] }
napi-derive = { path = "${napiDerivePath}", features = ["noop"] }

[build-dependencies]
napi-build = { path = "${napiBuildPath}" }
`

  await writeFile(join(projectDir, 'Cargo.toml'), cargoToml)
  await writeFile(
    join(projectDir, 'package.json'),
    `${JSON.stringify(
      {
        name: packageName,
        version,
        napi: {
          binaryName,
          targets: ['wasm32-wasi-preview1-threads'],
        },
      },
      null,
      2,
    )}\n`,
  )
  await writeFile(
    join(projectDir, 'build.rs'),
    'fn main() {\n    napi_build::setup();\n}\n',
  )
  await writeFile(
    join(projectDir, 'src', 'lib.rs'),
    'use napi_derive::napi;\n\n#[napi]\npub fn sum(a: i32, b: i32) -> i32 {\n    a + b\n}\n',
  )

  // Create fake @emnapi/core and @emnapi/runtime with mismatched versions
  const fakeVersion = '0.0.0-fake'
  for (const pkg of ['@emnapi/core', '@emnapi/runtime']) {
    const pkgDir = join(projectDir, 'node_modules', pkg)
    await mkdir(pkgDir, { recursive: true })
    await writeFile(
      join(pkgDir, 'package.json'),
      JSON.stringify({ name: pkg, version: fakeVersion, main: 'index.js' }),
    )
    await writeFile(
      join(pkgDir, 'index.js'),
      `module.exports = { version: "${fakeVersion}" }`,
    )
  }

  const error = await t.throwsAsync(() =>
    buildProject({
      target: 'wasm32-wasi-preview1-threads',
      cwd: projectDir,
    }),
  )

  t.truthy(error)
  t.regex(error!.message, /emnapi version mismatch/)
})

test('buildProject rejects invalid cross flag combinations upfront', async (t) => {
  const { projectDir } = t.context

  await mkdir(join(projectDir, 'src'), { recursive: true })
  await writeFile(
    join(projectDir, 'Cargo.toml'),
    `[package]
name = "cross_flags_check"
version = "0.1.0"
edition = "2021"

[lib]
crate-type = ["cdylib"]
`,
  )
  await writeFile(join(projectDir, 'src', 'lib.rs'), '')
  await writeFile(
    join(projectDir, 'package.json'),
    `${JSON.stringify(
      {
        name: 'cross-flags-check',
        version: '0.1.0',
        napi: { binaryName: 'cross-flags-check' },
      },
      null,
      2,
    )}\n`,
  )

  const comboError = await t.throwsAsync(() =>
    buildProject({ cwd: projectDir, useCross: true, crossCompile: true }),
  )
  t.regex(comboError!.message, /cannot be used together/)

  const watchError = await t.throwsAsync(() =>
    buildProject({ cwd: projectDir, watch: true, crossCompile: true }),
  )
  t.regex(
    watchError!.message,
    /`--watch` cannot be used with `--cross-compile`/,
  )

  const napiCrossError = await t.throwsAsync(() =>
    buildProject({
      cwd: projectDir,
      useNapiCross: true,
      target: 'riscv64gc-unknown-linux-gnu',
    }),
  )
  t.regex(napiCrossError!.message, /`--use-napi-cross`/)
})

test('buildProject validates cross flags before resolving the crate manifest', async (t) => {
  // `projectDir` deliberately contains no `Cargo.toml`: if `buildProject`
  // resolved the manifest (and spawned `cargo metadata`) before validating
  // the cross-compilation flags, these calls would fail with
  // "No crate found in manifest" instead of the validation errors below.
  const { projectDir } = t.context

  const comboError = await t.throwsAsync(() =>
    buildProject({ cwd: projectDir, useCross: true, crossCompile: true }),
  )
  t.regex(
    comboError!.message,
    /`--use-cross`.+`--cross-compile`.+cannot be used together/,
  )

  const watchError = await t.throwsAsync(() =>
    buildProject({ cwd: projectDir, watch: true, useCross: true }),
  )
  t.regex(watchError!.message, /`--watch` cannot be used with `--use-cross`/)

  const watchCrossCompileError = await t.throwsAsync(() =>
    buildProject({ cwd: projectDir, watch: true, crossCompile: true }),
  )
  t.regex(
    watchCrossCompileError!.message,
    /`--watch` cannot be used with `--cross-compile`/,
  )

  // Rejected either for the unsupported host (non Linux x64/arm64) or for
  // the unsupported target triple (on Linux x64/arm64 hosts) — both are
  // `--use-napi-cross` validation errors, keeping this assertion
  // host-platform independent.
  const napiCrossError = await t.throwsAsync(() =>
    buildProject({
      cwd: projectDir,
      useNapiCross: true,
      target: 'riscv64gc-unknown-linux-gnu',
    }),
  )
  t.regex(napiCrossError!.message, /`--use-napi-cross`/)
})

// On a Windows host `--cross-compile` never routes through `cargo-xwin`,
// so the windows-gnu rejection only exists on non-Windows hosts.
;(process.platform === 'win32' ? test.skip : test)(
  'buildProject rejects `--cross-compile` with a windows-gnu target before any side effect',
  async (t) => {
    // `projectDir` deliberately contains no `Cargo.toml`: if `buildProject`
    // resolved the manifest (and spawned `cargo metadata`) before validating
    // the target, this call would fail with a manifest error instead of the
    // windows-gnu validation error below.
    const { projectDir } = t.context

    const error = await t.throwsAsync(() =>
      buildProject({
        cwd: projectDir,
        crossCompile: true,
        target: 'x86_64-pc-windows-gnu',
      }),
    )
    t.regex(
      error!.message,
      /`--cross-compile` \(`-x`\) does not support the target x86_64-pc-windows-gnu/,
    )
    t.regex(error!.message, /cargo-xwin/)
  },
)

// The scenario below only exists on hosts `--use-napi-cross` does not
// support (anything but Linux x64 / Linux arm64), so skip it elsewhere.
const isNapiCrossUnsupportedHost =
  process.platform !== 'linux' ||
  (process.arch !== 'x64' && process.arch !== 'arm64')

;(isNapiCrossUnsupportedHost ? test : test.skip)(
  'buildProject reports the `--use-napi-cross` host error before resolving the target',
  async (t) => {
    const { projectDir } = t.context

    // Without an explicit `--target` (or `CARGO_BUILD_TARGET`), resolving
    // the target spawns `rustc -vV`. Point `PATH` at an empty directory so
    // that spawn is guaranteed to fail — whether or not Rust is installed on
    // this machine: if `buildProject` resolved the target before validating
    // the host, the error below would be the `rustc` spawn failure instead
    // of the host validation error.
    const emptyPathDir = join(projectDir, 'empty-path')
    await mkdir(emptyPathDir, { recursive: true })

    const originalPath = process.env.PATH
    const originalCargoBuildTarget = process.env.CARGO_BUILD_TARGET
    process.env.PATH = emptyPathDir
    delete process.env.CARGO_BUILD_TARGET
    // The cross-flag validation runs synchronously at the top of
    // `buildProject`, so the promise below is already settled (rejected)
    // when the environment is restored right after — no other concurrently
    // running test can observe the modified `PATH`.
    let buildPromise: Promise<unknown>
    try {
      buildPromise = buildProject({ cwd: projectDir, useNapiCross: true })
    } finally {
      if (originalPath === undefined) {
        delete process.env.PATH
      } else {
        process.env.PATH = originalPath
      }
      if (originalCargoBuildTarget === undefined) {
        delete process.env.CARGO_BUILD_TARGET
      } else {
        process.env.CARGO_BUILD_TARGET = originalCargoBuildTarget
      }
    }

    const error = await t.throwsAsync(() => buildPromise)
    t.regex(
      error!.message,
      /`--use-napi-cross` requires a Linux x64 or Linux arm64 host/,
    )
  },
)

// The `cargo` shim below has to actually run, and `spawn`/`execSync` cannot
// execute a POSIX shell script on Windows.
const posixOnly = process.platform === 'win32' ? test.serial.skip : test.serial

interface RecordingCargoProject {
  argsDir: string
  run: (options: {
    target?: string
    crossCompile?: boolean
    binaryOnly?: boolean
    noRootDts?: boolean
    targetDir?: string
    jsBinding?: string
    dts?: string
    dtsHeader?: string
    env?: Record<string, string>
    /** Serve a canned `cargo metadata` response instead of real cargo. */
    cannedMetadata?: boolean
  }) => Promise<{ task: Promise<{ kind: string; path: string }[]> }>
  restoreEnv: () => void
}

/**
 * Set up a crate plus a `cargo` shim on `PATH` that records every
 * invocation's arguments and environment under `cargo-args/`:
 *
 * - `cargo help zigbuild` succeeds so `tryInstallCargoBinary` does not try
 *   to install cargo-zigbuild,
 * - `cargo metadata` is forwarded to the real cargo (parseMetadata always
 *   uses the host `cargo`), unless `cannedMetadata` serves a snapshot —
 *   needed for targets the host toolchain does not know, which make
 *   `cargo metadata --filter-platform` fail on its own,
 * - any other invocation (the build itself) is recorded and exits
 *   successfully, leaving the artifact the test pre-places untouched.
 */
async function setupRecordingCargoProject(
  t: ExecutionContext<{
    tmpDir: string
    projectDir: string
    typeDefDir: string
  }>,
  crateName: string,
  binaryName: string,
): Promise<RecordingCargoProject> {
  const { projectDir } = t.context
  await mkdir(join(projectDir, 'src'), { recursive: true })
  await writeFile(
    join(projectDir, 'Cargo.toml'),
    `[package]
name = "${crateName}"
version = "0.1.0"
edition = "2021"

[lib]
crate-type = ["cdylib"]
`,
  )
  await writeFile(join(projectDir, 'src', 'lib.rs'), 'pub fn artifact() {}\n')
  await writeFile(
    join(projectDir, 'package.json'),
    JSON.stringify({
      name: binaryName,
      version: '0.1.0',
      napi: { binaryName },
    }),
  )

  const whichCargo = spawnSync('which', ['cargo'], { encoding: 'utf8' })
  if (whichCargo.error || whichCargo.status !== 0) {
    t.fail('cargo is required on PATH for this test')
    throw new Error('unreachable')
  }
  const realCargo = whichCargo.stdout.trim()
  const binDir = join(projectDir, 'bin')
  const argsDir = join(projectDir, 'cargo-args')
  await mkdir(binDir, { recursive: true })
  await mkdir(argsDir)
  const counterPath = join(argsDir, 'counter')
  const cannedPath = join(argsDir, 'canned-metadata.json')
  const cargoPath = join(binDir, 'cargo')
  await writeFile(
    cargoPath,
    `#!/bin/sh
n=$(cat "${counterPath}" 2>/dev/null || echo 0)
n=$((n + 1))
printf '%s' "$n" > "${counterPath}"
printf '%s\\n' "$@" > "${argsDir}/args-$n.txt"
env > "${argsDir}/env-$n.txt"
if [ "$1" = "help" ] && [ "$2" = "zigbuild" ]; then
  exit 0
fi
if [ "$1" = "metadata" ]; then
  if [ -f "${cannedPath}" ]; then
    cat "${cannedPath}"
    exit 0
  fi
  exec "${realCargo}" "$@"
fi
exit 0
`,
  )
  await chmod(cargoPath, 0o755)

  const originalCargo = process.env.CARGO
  const originalPath = process.env.PATH
  const restoreEnv = () => {
    if (originalCargo === undefined) {
      delete process.env.CARGO
    } else {
      process.env.CARGO = originalCargo
    }
    process.env.PATH = originalPath!
  }

  return {
    argsDir,
    restoreEnv,
    run: async ({
      target,
      crossCompile,
      binaryOnly,
      noRootDts,
      targetDir,
      jsBinding,
      dts,
      dtsHeader,
      env,
      cannedMetadata,
    }) => {
      if (cannedMetadata) {
        // A real `cargo metadata` snapshot: every field `Builder` reads is
        // genuine for this crate. `--manifest-path` is passed the way
        // `parseMetadata` does so cargo keeps the test's `projectDir`
        // spelling in `manifest_path` instead of canonicalizing it.
        const metadata = spawnSync(
          realCargo,
          [
            'metadata',
            '--format-version',
            '1',
            '--manifest-path',
            join(projectDir, 'Cargo.toml'),
          ],
          { cwd: projectDir, encoding: 'utf8' },
        )
        if (metadata.status !== 0) {
          t.fail(`cargo metadata failed: ${metadata.stderr}`)
          throw new Error('unreachable')
        }
        await writeFile(cannedPath, metadata.stdout)
      }
      process.env.CARGO = cargoPath
      process.env.PATH = `${binDir}:${originalPath}`
      const savedEnvs: [string, string | undefined][] = []
      for (const [key, value] of Object.entries(env ?? {})) {
        savedEnvs.push([key, process.env[key]])
        process.env[key] = value
      }
      try {
        return await buildProject({
          cwd: projectDir,
          target,
          crossCompile,
          binaryOnly,
          noRootDts,
          targetDir,
          jsBinding,
          dts,
          dtsHeader,
          platform: true,
          release: true,
          outputDir: 'dist',
        })
      } finally {
        for (const [key, value] of savedEnvs) {
          if (value === undefined) {
            delete process.env[key]
          } else {
            process.env[key] = value
          }
        }
      }
    },
  }
}

async function readRecordedCargoCalls(argsDir: string) {
  const counter = Number(await readFile(join(argsDir, 'counter'), 'utf8'))
  const calls: { args: string; env: string }[] = []
  for (let index = 1; index <= counter; index++) {
    calls.push({
      args: await readFile(join(argsDir, `args-${index}.txt`), 'utf8'),
      env: await readFile(join(argsDir, `env-${index}.txt`), 'utf8'),
    })
  }
  return {
    metadataCalls: calls.filter((call) => call.args.startsWith('metadata\n')),
    buildCalls: calls.filter(
      (call) =>
        !call.args.startsWith('metadata\n') &&
        !call.args.startsWith('help\nzigbuild\n'),
    ),
  }
}

posixOnly(
  'a glibc-versioned zigbuild target resolves its artifact from the base target directory',
  async (t) => {
    const { projectDir } = t.context
    const baseTriple = 'x86_64-unknown-linux-gnu'
    const shim = await setupRecordingCargoProject(
      t,
      'zigbuild_artifact',
      'zigbuild-artifact',
    )

    // cargo-zigbuild splits `--target` at the first dot, so the artifact
    // lands under the base triple's directory (issue #3176).
    const artifactDir = join(projectDir, 'target', baseTriple, 'release')
    await mkdir(artifactDir, { recursive: true })
    await writeFile(
      join(artifactDir, 'libzigbuild_artifact.so'),
      'fake artifact',
    )

    let outputs
    try {
      await t.notThrowsAsync(async () => {
        outputs = await (
          await shim.run({
            target: `${baseTriple}.2.27`,
            crossCompile: true,
          })
        ).task
      }, 'glibc-versioned zigbuild must copy the base-target artifact')
    } finally {
      shim.restoreEnv()
    }

    const artifactPath = join(
      projectDir,
      'dist',
      'zigbuild-artifact.linux-x64-gnu.node',
    )
    t.deepEqual(outputs, [{ kind: 'node', path: artifactPath }])
    t.is(await readFile(artifactPath, 'utf8'), 'fake artifact')

    const { metadataCalls, buildCalls } = await readRecordedCargoCalls(
      shim.argsDir,
    )
    // `cargo metadata --filter-platform` needs the base triple: the suffix
    // is not a Cargo target.
    t.regex(
      metadataCalls[0].args,
      /--filter-platform\nx86_64-unknown-linux-gnu\n/,
    )
    // `cargo zigbuild` still receives the versioned spelling — the suffix is
    // what tells zigbuild which minimum glibc to link against.
    t.is(buildCalls.length, 1)
    t.regex(buildCalls[0].args, /^zigbuild\n/m)
    t.regex(buildCalls[0].args, /--target\nx86_64-unknown-linux-gnu\.2\.27\n/)
    // Cargo-facing env keys are keyed on the base triple too. Match the
    // full versioned spelling — a bare `2\.27` would false-positive on
    // unrelated version strings in CI env vars.
    t.notRegex(buildCalls[0].env, /linux-gnu\.2\.27/)
    t.notRegex(buildCalls[0].env, /CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_2/)
  },
)

posixOnly(
  'a glibc-versioned zigbuild target also resolves through CARGO_BUILD_TARGET',
  async (t) => {
    const { projectDir } = t.context
    const baseTriple = 'x86_64-unknown-linux-gnu'
    const shim = await setupRecordingCargoProject(
      t,
      'zigbuild_env_artifact',
      'zigbuild-env-artifact',
    )

    const artifactDir = join(projectDir, 'target', baseTriple, 'release')
    await mkdir(artifactDir, { recursive: true })
    await writeFile(
      join(artifactDir, 'libzigbuild_env_artifact.so'),
      'fake artifact',
    )

    const originalCargoBuildTarget = process.env.CARGO_BUILD_TARGET
    let outputs
    try {
      process.env.CARGO_BUILD_TARGET = `${baseTriple}.2.27`
      await t.notThrowsAsync(async () => {
        // No `target` option: the target comes from CARGO_BUILD_TARGET.
        outputs = await (await shim.run({ crossCompile: true })).task
      })
    } finally {
      if (originalCargoBuildTarget === undefined) {
        delete process.env.CARGO_BUILD_TARGET
      } else {
        process.env.CARGO_BUILD_TARGET = originalCargoBuildTarget
      }
      shim.restoreEnv()
    }

    t.deepEqual(outputs, [
      {
        kind: 'node',
        path: join(
          projectDir,
          'dist',
          'zigbuild-env-artifact.linux-x64-gnu.node',
        ),
      },
    ])
    const { metadataCalls, buildCalls } = await readRecordedCargoCalls(
      shim.argsDir,
    )
    t.regex(
      metadataCalls[0].args,
      /--filter-platform\nx86_64-unknown-linux-gnu\n/,
    )
    t.regex(buildCalls[0].args, /--target\nx86_64-unknown-linux-gnu\.2\.27\n/)
  },
)

posixOnly(
  'a non-zigbuild build hands cargo the requested target spelling verbatim',
  async (t) => {
    const { projectDir } = t.context
    // The versioned spelling is not a Cargo target at all, so any
    // normalization of non-zigbuild modes would also change what the shim
    // records — and would have changed `--filter-platform`, which real
    // cargo could not resolve. The canned metadata keeps the focus on the
    // argument forwarding.
    const versionedTriple = 'x86_64-unknown-linux-gnu.2.27'
    const shim = await setupRecordingCargoProject(
      t,
      'plain_artifact',
      'plain-artifact',
    )
    const artifactDir = join(projectDir, 'target', versionedTriple, 'release')
    await mkdir(artifactDir, { recursive: true })
    await writeFile(join(artifactDir, 'libplain_artifact.so'), 'fake artifact')

    let outputs
    try {
      await t.notThrowsAsync(async () => {
        outputs = await (
          await shim.run({ target: versionedTriple, cannedMetadata: true })
        ).task
      })
    } finally {
      shim.restoreEnv()
    }

    const { metadataCalls, buildCalls } = await readRecordedCargoCalls(
      shim.argsDir,
    )
    t.regex(
      metadataCalls[0].args,
      /--filter-platform\nx86_64-unknown-linux-gnu\.2\.27\n/,
    )
    t.is(buildCalls.length, 1)
    t.regex(buildCalls[0].args, /^build\n/m)
    t.regex(buildCalls[0].args, /--target\nx86_64-unknown-linux-gnu\.2\.27\n/)
    t.deepEqual(outputs, [
      {
        kind: 'node',
        path: join(
          projectDir,
          'dist',
          'plain-artifact.linux-x64-gnu.2.27.node',
        ),
      },
    ])
  },
)

posixOnly(
  'a legacy wasm32-wasi spelling reaches --filter-platform canonicalized',
  async (t) => {
    // `wasm32-wasi` was removed from rustc in 1.84; napi-rs canonicalizes it
    // to `wasm32-wasip1-threads`. `--filter-platform` must see the canonical
    // triple or `cargo metadata` fails before the build ever starts. The
    // build may still fail later (the fake crate has no emnapi project
    // deps), which is why the error is swallowed: only the recorded
    // metadata arguments matter here.
    const shim = await setupRecordingCargoProject(
      t,
      'wasi_artifact',
      'wasi-artifact',
    )
    try {
      // The build fails later no matter what (the fake crate has no emnapi
      // project deps; real cargo may also lack the wasi target), so the
      // rejection — from `run` or from the build task — is swallowed: only
      // the recorded metadata arguments matter here.
      await shim
        .run({ target: 'wasm32-wasi' })
        .then((result) => result.task)
        .catch(() => {})
    } finally {
      shim.restoreEnv()
    }
    const { metadataCalls } = await readRecordedCargoCalls(shim.argsDir)
    t.is(metadataCalls.length, 1)
    t.regex(metadataCalls[0].args, /--filter-platform\nwasm32-wasip1-threads\n/)
  },
)

posixOnly(
  'a versioned openharmony zigbuild target keys cargo envs on the base triple',
  async (t) => {
    const { projectDir } = t.context
    const baseTriple = 'aarch64-unknown-linux-ohos'
    const shim = await setupRecordingCargoProject(
      t,
      'ohos_artifact',
      'ohos-artifact',
    )
    const artifactDir = join(projectDir, 'target', baseTriple, 'release')
    await mkdir(artifactDir, { recursive: true })
    await writeFile(join(artifactDir, 'libohos_artifact.so'), 'fake artifact')
    const sdkPath = join(projectDir, 'ohos-sdk')

    let outputs
    try {
      outputs = await (
        await shim.run({
          target: `${baseTriple}.4.1`,
          crossCompile: true,
          cannedMetadata: true,
          env: { OHOS_SDK_PATH: sdkPath },
        })
      ).task
    } finally {
      shim.restoreEnv()
    }

    t.deepEqual(outputs, [
      {
        kind: 'node',
        path: join(projectDir, 'dist', 'ohos-artifact.openharmony-arm64.node'),
      },
    ])
    const { buildCalls } = await readRecordedCargoCalls(shim.argsDir)
    t.is(buildCalls.length, 1)
    // Cargo keys CARGO_TARGET_<TRIPLE>_LINKER on the base triple it builds,
    // and the OHOS SDK toolchain binaries are named after the base triple.
    t.regex(
      buildCalls[0].env,
      /^CARGO_TARGET_AARCH64_UNKNOWN_LINUX_OHOS_LINKER=.*llvm\/bin\/aarch64-unknown-linux-ohos-clang$/m,
    )
    t.regex(
      buildCalls[0].env,
      /^TARGET_CC=.*llvm\/bin\/aarch64-unknown-linux-ohos-clang$/m,
    )
    // A bare `4\.1` false-positives on CI env values like `yarn/4.18.1`.
    t.notRegex(buildCalls[0].env, /linux-ohos\.4\.1/)
  },
)

posixOnly(
  'WASI build forwards napi.wasm.stackSizeBytes via NAPI_WASI_STACK_SIZE with env override and empty-string fallback',
  async (t) => {
    const { projectDir } = t.context
    const target = 'wasm32-wasip1'
    const shim = await setupRecordingCargoProject(
      t,
      'wasi_stack_artifact',
      'wasi-stack-artifact',
    )

    // Match the installed emnapi version so `setWasiEnv` passes its
    // version consistency check against the temp project's node_modules.
    const cliRequire = createRequire(import.meta.url)
    const emnapiVersion: string = cliRequire('emnapi/package.json').version
    for (const pkg of ['@emnapi/core', '@emnapi/runtime']) {
      const pkgDir = join(projectDir, 'node_modules', pkg)
      await mkdir(pkgDir, { recursive: true })
      await writeFile(
        join(pkgDir, 'package.json'),
        JSON.stringify({ name: pkg, version: emnapiVersion }),
      )
    }

    await writeFile(
      join(projectDir, 'package.json'),
      JSON.stringify({
        name: 'wasi-stack-artifact',
        version: '0.1.0',
        napi: {
          binaryName: 'wasi-stack-artifact',
          targets: [target],
          wasm: {
            stackSizeBytes: 16_777_216,
            threadlessInitialMemory: 260,
          },
        },
      }),
    )

    const artifactDir = join(projectDir, 'target', target, 'release')
    await mkdir(artifactDir, { recursive: true })
    const artifactPath = join(artifactDir, 'wasi_stack_artifact.wasm')

    const originalStackSize = process.env.NAPI_WASI_STACK_SIZE
    try {
      delete process.env.NAPI_WASI_STACK_SIZE

      // 1. Config `napi.wasm.stackSizeBytes` sets `NAPI_WASI_STACK_SIZE`
      await writeFile(
        artifactPath,
        buildSyntheticWasiWasm({
          memoryMinPages: 260,
          stackPointer: 16_777_216,
        }),
      )
      await t.notThrowsAsync(async () => {
        await (
          await shim.run({ target, cannedMetadata: true })
        ).task
      })
      let { buildCalls } = await readRecordedCargoCalls(shim.argsDir)
      t.is(buildCalls.length, 1)
      t.regex(buildCalls[0].env, /^NAPI_WASI_STACK_SIZE=16777216$/m)

      // 2. Non-empty shell `NAPI_WASI_STACK_SIZE` overrides `napi.wasm.stackSizeBytes`
      await writeFile(
        artifactPath,
        buildSyntheticWasiWasm({
          memoryMinPages: 132,
          stackPointer: 8_388_608,
        }),
      )
      process.env.NAPI_WASI_STACK_SIZE = '8388608'
      await t.notThrowsAsync(async () => {
        await (
          await shim.run({ target, cannedMetadata: true })
        ).task
      })
      ;({ buildCalls } = await readRecordedCargoCalls(shim.argsDir))
      t.is(buildCalls.length, 2)
      t.regex(buildCalls[1].env, /^NAPI_WASI_STACK_SIZE=8388608$/m)

      // 3. Empty shell `NAPI_WASI_STACK_SIZE=""` falls back to `napi.wasm.stackSizeBytes`
      await writeFile(
        artifactPath,
        buildSyntheticWasiWasm({
          memoryMinPages: 260,
          stackPointer: 16_777_216,
        }),
      )
      process.env.NAPI_WASI_STACK_SIZE = ''
      await t.notThrowsAsync(async () => {
        await (
          await shim.run({ target, cannedMetadata: true })
        ).task
      })
      ;({ buildCalls } = await readRecordedCargoCalls(shim.argsDir))
      t.is(buildCalls.length, 3)
      t.regex(buildCalls[2].env, /^NAPI_WASI_STACK_SIZE=16777216$/m)
    } finally {
      if (originalStackSize === undefined) {
        delete process.env.NAPI_WASI_STACK_SIZE
      } else {
        process.env.NAPI_WASI_STACK_SIZE = originalStackSize
      }
      shim.restoreEnv()
    }
  },
)

test('createBuildCommand parses --binary-only into build options', (t) => {
  const command = createBuildCommand(['--binary-only'])
  t.is(command.getOptions().binaryOnly, true)
})

posixOnly(
  'WASI build validates .debug.wasm alongside .wasm and rejects modules exporting _start',
  async (t) => {
    const { projectDir } = t.context
    const target = 'wasm32-wasip1'
    const shim = await setupRecordingCargoProject(
      t,
      'wasi_debug_verify',
      'wasi-debug-verify',
    )

    const cliRequire = createRequire(import.meta.url)
    const emnapiVersion: string = cliRequire('emnapi/package.json').version
    for (const pkg of ['@emnapi/core', '@emnapi/runtime']) {
      const pkgDir = join(projectDir, 'node_modules', pkg)
      await mkdir(pkgDir, { recursive: true })
      await writeFile(
        join(pkgDir, 'package.json'),
        JSON.stringify({ name: pkg, version: emnapiVersion }),
      )
    }

    await writeFile(
      join(projectDir, 'package.json'),
      JSON.stringify({
        name: 'wasi-debug-verify',
        version: '0.1.0',
        napi: {
          binaryName: 'wasi-debug-verify',
          targets: [target],
        },
      }),
    )

    const targetDir = join(projectDir, 'target')
    const artifactDir = join(targetDir, target, 'release')
    await mkdir(artifactDir, { recursive: true })
    const srcWasmPath = join(artifactDir, 'wasi_debug_verify.wasm')
    const originalStackSize = process.env.NAPI_WASI_STACK_SIZE

    try {
      delete process.env.NAPI_WASI_STACK_SIZE

      // A valid reactor emits both .wasm and .debug.wasm and passes verification
      await writeFile(
        srcWasmPath,
        buildSyntheticWasiWasm({
          memoryMinPages: 32,
          stackPointer: 1_048_576,
        }),
      )
      await t.notThrowsAsync(async () => {
        await (
          await shim.run({
            target,
            targetDir,
            cannedMetadata: true,
            binaryOnly: true,
          })
        ).task
      })
      const distWasm = join(
        projectDir,
        'dist',
        'wasi-debug-verify.wasm32-wasip1.wasm',
      )
      const distDebugWasm = join(
        projectDir,
        'dist',
        'wasi-debug-verify.wasm32-wasip1.debug.wasm',
      )
      t.true(existsSync(distWasm))
      t.true(existsSync(distDebugWasm))
      await t.notThrowsAsync(() => verifyWasiReactor(distDebugWasm))

      // A module exporting both _initialize and _start fails verification and
      // cleans up staged outputs without overwriting the previous valid files
      await writeFile(
        srcWasmPath,
        buildSyntheticWasiWasm({
          memoryMinPages: 32,
          stackPointer: 1_048_576,
          exportInitialize: true,
          exportStart: true,
        }),
      )
      const err = await t.throwsAsync(async () => {
        await (
          await shim.run({
            target,
            targetDir,
            cannedMetadata: true,
            binaryOnly: true,
          })
        ).task
      })
      t.regex(
        String((err?.cause as Error | undefined)?.message ?? ''),
        /exports _start/,
      )
    } finally {
      if (originalStackSize === undefined) {
        delete process.env.NAPI_WASI_STACK_SIZE
      } else {
        process.env.NAPI_WASI_STACK_SIZE = originalStackSize
      }
      shim.restoreEnv()
    }
  },
)

posixOnly(
  'binaryOnly emits only binary artifacts and preserves existing JS, DTS, and WASI loader files untouched',
  async (t) => {
    const { projectDir } = t.context
    const target = 'x86_64-unknown-linux-gnu'
    const shim = await setupRecordingCargoProject(
      t,
      'binary_only_crate',
      'binary-only-crate',
    )

    // Add a local offline `napi-derive` path dependency with `type-def` enabled
    // so `enableTypeDef` is genuinely active for non-`binaryOnly` builds and
    // suppressing `NAPI_TYPE_DEF_TMP_FOLDER` under `binaryOnly` is load-bearing.
    const deriveStubDir = join(projectDir, 'napi-derive-stub')
    await mkdir(join(deriveStubDir, 'src'), { recursive: true })
    await writeFile(
      join(deriveStubDir, 'Cargo.toml'),
      `[package]
name = "napi-derive"
version = "3.0.0"
edition = "2021"

[features]
default = ["type-def"]
type-def = []
`,
    )
    await writeFile(join(deriveStubDir, 'src', 'lib.rs'), '')
    const cargoTomlPath = join(projectDir, 'Cargo.toml')
    await writeFile(
      cargoTomlPath,
      `${await readFile(cargoTomlPath, 'utf8')}
[dependencies]
napi-derive = { path = "napi-derive-stub" }
`,
    )

    const cliRequire = createRequire(import.meta.url)
    const emnapiVersion: string = cliRequire('emnapi/package.json').version
    for (const pkg of ['@emnapi/core', '@emnapi/runtime']) {
      const pkgDir = join(projectDir, 'node_modules', pkg)
      await mkdir(pkgDir, { recursive: true })
      await writeFile(
        join(pkgDir, 'package.json'),
        JSON.stringify({ name: pkg, version: emnapiVersion }),
      )
    }

    await writeFile(
      join(projectDir, 'package.json'),
      JSON.stringify({
        name: 'binary-only-crate',
        version: '0.1.0',
        napi: {
          binaryName: 'binary-only-crate',
          targets: [target, 'wasm32-wasip1-threads', 'wasm32-wasip1'],
        },
      }),
    )

    const distDir = join(projectDir, 'dist')
    await mkdir(distDir, { recursive: true })

    const targetDir = join(projectDir, 'target')
    const nativeArtifactDir = join(targetDir, target, 'release')
    await mkdir(nativeArtifactDir, { recursive: true })
    await writeFile(
      join(nativeArtifactDir, 'libbinary_only_crate.so'),
      'fake native binary',
    )

    const wasiTarget = 'wasm32-wasip1'
    const wasiArtifactDir = join(targetDir, wasiTarget, 'release')
    await mkdir(wasiArtifactDir, { recursive: true })
    await writeFile(
      join(wasiArtifactDir, 'binary_only_crate.wasm'),
      buildSyntheticWasiWasm({
        memoryMinPages: 32,
        stackPointer: 1_048_576,
      }),
    )

    const preservedFiles = new Map<string, string>([
      ['binding.cjs', '// sentinel root binding.cjs\n'],
      ['binding.d.cts', '// sentinel root binding.d.cts\n'],
      ['browser.js', '// sentinel browser.js\n'],
      [
        'binary-only-crate.wasi.cjs',
        '// napi-rs-artifact-metadata:{"version":2,"rootEntry":"binding.cjs","exports":["foo"],"managedRootEntries":["browser.js","binding.cjs"]}\n// sentinel wasi.cjs\n',
      ],
      ['binary-only-crate.wasi.d.cts', '// sentinel wasi.d.cts\n'],
      ['binary-only-crate.wasi-browser.js', '// sentinel wasi-browser.js\n'],
      ['wasi-worker.mjs', '// sentinel wasi-worker.mjs\n'],
      ['wasi-worker-browser.mjs', '// sentinel wasi-worker-browser.mjs\n'],
      [
        'binary-only-crate.wasip1.cjs',
        '// napi-rs-artifact-metadata:{"version":2,"rootEntry":"binding.cjs","exports":["foo"],"managedRootEntries":["browser.js","binding.cjs"]}\n// sentinel wasip1.cjs\n',
      ],
      ['binary-only-crate.wasip1.d.cts', '// sentinel wasip1.d.cts\n'],
      [
        'binary-only-crate.wasip1-browser.js',
        '// sentinel wasip1-browser.js\n',
      ],
      [
        'binary-only-crate.wasip1-deferred.js',
        '// sentinel wasip1-deferred.js\n',
      ],
      [
        'binary-only-crate.wasip1-deferred.d.ts',
        '// sentinel wasip1-deferred.d.ts\n',
      ],
    ])

    const originalTypeDefFolder = process.env.NAPI_TYPE_DEF_TMP_FOLDER
    const originalEnvSentinel = process.env.NAPI_BINARY_ONLY_ENV_SENTINEL
    const originalStackSize = process.env.NAPI_WASI_STACK_SIZE

    try {
      delete process.env.NAPI_WASI_STACK_SIZE

      // 0. Baseline non-binaryOnly build proves `enableTypeDef` is active for
      //    this fixture and passes `NAPI_TYPE_DEF_TMP_FOLDER` to Cargo.
      await (
        await shim.run({
          target,
          targetDir,
          jsBinding: 'binding.cjs',
          dts: 'binding.d.cts',
          cannedMetadata: true,
        })
      ).task
      const baselineCalls = (await readRecordedCargoCalls(shim.argsDir))
        .buildCalls
      t.is(baselineCalls.length, 1)
      t.regex(baselineCalls[0].env, /^NAPI_TYPE_DEF_TMP_FOLDER=.+/m)

      for (const [name, content] of preservedFiles) {
        await writeFile(join(distDir, name), content)
      }

      // Replace the source native artifact bytes after the baseline build so
      // step 1 proves `--binary-only` actually publishes the fresh binary.
      await writeFile(
        join(nativeArtifactDir, 'libbinary_only_crate.so'),
        'updated native binary',
      )

      // Keep both env vars active across `await task` (unlike `shim.run({ env })`,
      // which restores before `task` spawns Cargo) so we prove the parent env is
      // live at Cargo spawn time while `NAPI_TYPE_DEF_TMP_FOLDER` is stripped.
      process.env.NAPI_TYPE_DEF_TMP_FOLDER = join(
        projectDir,
        'inherited-type-def',
      )
      process.env.NAPI_BINARY_ONLY_ENV_SENTINEL = 'active'

      // 1. Native binary-only build
      const nativeOutputs = await (
        await shim.run({
          target,
          targetDir,
          binaryOnly: true,
          jsBinding: 'binding.cjs',
          dts: 'binding.d.cts',
        })
      ).task
      const nativeDest = join(distDir, 'binary-only-crate.linux-x64-gnu.node')
      t.deepEqual(nativeOutputs, [{ kind: 'node', path: nativeDest }])
      t.is(await readFile(nativeDest, 'utf8'), 'updated native binary')

      // 2. WASI binary-only build
      const wasiOutputs = await (
        await shim.run({
          target: wasiTarget,
          targetDir,
          binaryOnly: true,
          jsBinding: 'binding.cjs',
          dts: 'binding.d.cts',
        })
      ).task
      const wasiDest = join(distDir, 'binary-only-crate.wasm32-wasip1.wasm')
      const wasiDebugDest = join(
        distDir,
        'binary-only-crate.wasm32-wasip1.debug.wasm',
      )
      t.deepEqual(wasiOutputs, [{ kind: 'wasm', path: wasiDest }])
      t.true(existsSync(wasiDest))
      t.true(existsSync(wasiDebugDest))

      // Every pre-existing JS/DTS/WASI loader file must remain completely untouched
      for (const [name, expectedContent] of preservedFiles) {
        t.is(
          await readFile(join(distDir, name), 'utf8'),
          expectedContent,
          `${name} must remain untouched under --binary-only`,
        )
      }

      // Cargo must not receive NAPI_TYPE_DEF_TMP_FOLDER under --binary-only
      // even when the parent environment defines it.
      const { buildCalls } = await readRecordedCargoCalls(shim.argsDir)
      t.is(buildCalls.length, 3)
      for (const call of buildCalls.slice(1)) {
        t.regex(call.env, /^NAPI_BINARY_ONLY_ENV_SENTINEL=active$/m)
        t.notRegex(call.env, /^NAPI_TYPE_DEF_TMP_FOLDER=/m)
      }

      // 3. A subsequent --binary-only WASI fallback (when wasm-tools fails on a
      //    valid reactor with malformed DWARF) must retire the previous
      //    .debug.wasm atomically while keeping JS/DTS/WASI loaders untouched.
      const fallbackReactor = buildSyntheticWasiWasm({
        memoryMinPages: 32,
        stackPointer: 1_048_576,
        customSections: [{ name: '.debug_info', payload: [0xff, 0xff] }],
      })
      await writeFile(
        join(wasiArtifactDir, 'binary_only_crate.wasm'),
        fallbackReactor,
      )
      const fallbackOutputs = await (
        await shim.run({
          target: wasiTarget,
          targetDir,
          binaryOnly: true,
          jsBinding: 'binding.cjs',
          dts: 'binding.d.cts',
        })
      ).task
      t.deepEqual(fallbackOutputs, [{ kind: 'wasm', path: wasiDest }])
      t.deepEqual(await readFile(wasiDest), Buffer.from(fallbackReactor))
      t.false(
        existsSync(wasiDebugDest),
        'stale .debug.wasm must be retired when fallback emits raw .wasm only',
      )
      for (const [name, expectedContent] of preservedFiles) {
        t.is(
          await readFile(join(distDir, name), 'utf8'),
          expectedContent,
          `${name} must remain untouched after --binary-only WASI fallback`,
        )
      }
      const afterFallbackCalls = (await readRecordedCargoCalls(shim.argsDir))
        .buildCalls
      t.is(afterFallbackCalls.length, 4)
      t.regex(
        afterFallbackCalls[3].env,
        /^NAPI_BINARY_ONLY_ENV_SENTINEL=active$/m,
      )
      t.notRegex(afterFallbackCalls[3].env, /^NAPI_TYPE_DEF_TMP_FOLDER=/m)
    } finally {
      if (originalStackSize === undefined) {
        delete process.env.NAPI_WASI_STACK_SIZE
      } else {
        process.env.NAPI_WASI_STACK_SIZE = originalStackSize
      }
      if (originalTypeDefFolder === undefined) {
        delete process.env.NAPI_TYPE_DEF_TMP_FOLDER
      } else {
        process.env.NAPI_TYPE_DEF_TMP_FOLDER = originalTypeDefFolder
      }
      if (originalEnvSentinel === undefined) {
        delete process.env.NAPI_BINARY_ONLY_ENV_SENTINEL
      } else {
        process.env.NAPI_BINARY_ONLY_ENV_SENTINEL = originalEnvSentinel
      }
      shim.restoreEnv()
    }
  },
)

test('--no-root-dts parses as boolean build option', (t) => {
  const command = createBuildCommand(['--no-root-dts'])
  t.is(command.getOptions().noRootDts, true)
})

posixOnly(
  'noRootDts skips writing root declaration while preserving WASI declarations and loaders identically',
  async (t) => {
    const { projectDir } = t.context
    const nativeTarget = 'x86_64-unknown-linux-gnu'
    const wasiTarget = 'wasm32-wasip1'
    const shim = await setupRecordingCargoProject(
      t,
      'no_root_dts_crate',
      'no-root-dts-crate',
    )

    // Add a local offline `napi-derive` stub with `type-def` enabled so
    // `enableTypeDef` is genuinely active.
    const deriveStubDir = join(projectDir, 'napi-derive-stub')
    await mkdir(join(deriveStubDir, 'src'), { recursive: true })
    await writeFile(
      join(deriveStubDir, 'Cargo.toml'),
      `[package]
name = "napi-derive"
version = "3.0.0"
edition = "2021"

[features]
default = ["type-def"]
type-def = []
`,
    )
    await writeFile(join(deriveStubDir, 'src', 'lib.rs'), '')
    const cargoTomlPath = join(projectDir, 'Cargo.toml')
    await writeFile(
      cargoTomlPath,
      `${await readFile(cargoTomlPath, 'utf8')}
[dependencies]
napi-derive = { path = "napi-derive-stub" }
`,
    )

    // Teach the recorded cargo shim to emit a real `.type` file into
    // `$NAPI_TYPE_DEF_TMP_FOLDER` so typegen generates non-empty `.d.ts` files.
    const cargoPath = join(projectDir, 'bin', 'cargo')
    const cargoScript = await readFile(cargoPath, 'utf8')
    const patchedCargoScript = cargoScript.replace(
      /\nexit 0\n$/,
      `\nif [ -n "$NAPI_TYPE_DEF_TMP_FOLDER" ]; then
  mkdir -p "$NAPI_TYPE_DEF_TMP_FOLDER"
  printf '%s\\n' '{"kind":"fn","name":"sum","def":"function sum(a: number, b: number): number"}' > "$NAPI_TYPE_DEF_TMP_FOLDER/no_root_dts_crate"
fi
exit 0
`,
    )
    t.not(
      patchedCargoScript,
      cargoScript,
      'cargo shim must patch the final build exit 0',
    )
    await writeFile(cargoPath, patchedCargoScript)

    const cliRequire = createRequire(import.meta.url)
    const emnapiVersion: string = cliRequire('emnapi/package.json').version
    for (const pkg of ['@emnapi/core', '@emnapi/runtime']) {
      const pkgDir = join(projectDir, 'node_modules', pkg)
      await mkdir(pkgDir, { recursive: true })
      await writeFile(
        join(pkgDir, 'package.json'),
        JSON.stringify({ name: pkg, version: emnapiVersion }),
      )
    }

    await writeFile(
      join(projectDir, 'package.json'),
      JSON.stringify({
        name: 'no-root-dts-crate',
        version: '0.1.0',
        napi: {
          binaryName: 'no-root-dts-crate',
          targets: [nativeTarget, wasiTarget],
          fallbackBinding: {
            specifier: './webcontainer-fallback.cjs',
            processVersion: 'webcontainer',
          },
        },
      }),
    )

    const targetDir = join(projectDir, 'target')
    const nativeArtifactDir = join(targetDir, nativeTarget, 'release')
    const wasiArtifactDir = join(targetDir, wasiTarget, 'release')
    await Promise.all([
      mkdir(nativeArtifactDir, { recursive: true }),
      mkdir(wasiArtifactDir, { recursive: true }),
    ])
    await Promise.all([
      writeFile(
        join(nativeArtifactDir, 'libno_root_dts_crate.so'),
        'fake native binary',
      ),
      writeFile(
        join(wasiArtifactDir, 'no_root_dts_crate.wasm'),
        buildSyntheticWasiWasm({
          memoryMinPages: 32,
          stackPointer: 1_048_576,
        }),
      ),
    ])

    const distDir = join(projectDir, 'dist')
    const dtsHeader = `import type { Helper } from './types.js'\n`
    const nestedDts = 'nested/binding.d.cts'
    const rootDtsPath = join(distDir, nestedDts)

    try {
      // 1. Baseline WASI build WITH root dts written.
      const baselineOutputs = await (
        await shim.run({
          target: wasiTarget,
          targetDir,
          jsBinding: 'binding.cjs',
          dts: nestedDts,
          dtsHeader,
          cannedMetadata: true,
        })
      ).task
      t.true(
        baselineOutputs.some(
          (output) => output.kind === 'dts' && output.path === rootDtsPath,
        ),
      )

      const wasiFiles = [
        'no-root-dts-crate.wasip1.d.cts',
        'no-root-dts-crate.wasip1-deferred.d.ts',
        'no-root-dts-crate.wasip1.cjs',
        'no-root-dts-crate.wasip1-browser.js',
        'no-root-dts-crate.wasip1-deferred.js',
        'binding.cjs',
      ]
      const baselineContents = new Map<string, string>()
      for (const file of wasiFiles) {
        baselineContents.set(file, await readFile(join(distDir, file), 'utf8'))
      }
      // Verify emitted type definitions (`export declare function sum`), relative
      // import rebasing (`./nested/types.js`), and fallbackBinding in binding.cjs.
      t.true(
        baselineContents
          .get('no-root-dts-crate.wasip1.d.cts')!
          .includes(
            'export declare function sum(a: number, b: number): number',
          ),
      )
      t.true(
        baselineContents
          .get('binding.cjs')!
          .includes('module.exports.sum = nativeBinding.sum'),
      )
      t.true(
        baselineContents
          .get('no-root-dts-crate.wasip1.d.cts')!
          .includes('./nested/types.js'),
      )
      t.true(
        baselineContents
          .get('binding.cjs')!
          .includes("process.versions['webcontainer']"),
      )
      t.true(
        baselineContents
          .get('binding.cjs')!
          .includes("require('./webcontainer-fallback.cjs')"),
      )

      // 2. Delete all baseline generated WASI/binding files, replace root dts
      //    with a sentinel, and run WASI build with `noRootDts: true` so the
      //    parity check proves every file was genuinely re-emitted without root dts.
      const sentinel = '// preserved root binding.d.cts\n'
      await Promise.all([
        ...wasiFiles.map((file) => rm(join(distDir, file), { force: true })),
        rm(join(distDir, 'wasi-worker.mjs'), { force: true }),
        rm(join(distDir, 'wasi-worker-browser.mjs'), { force: true }),
      ])
      await writeFile(rootDtsPath, sentinel)

      const noRootDtsWasiOutputs = await (
        await shim.run({
          target: wasiTarget,
          targetDir,
          jsBinding: 'binding.cjs',
          dts: nestedDts,
          dtsHeader,
          noRootDts: true,
        })
      ).task

      t.false(
        noRootDtsWasiOutputs.some((output) => output.path === rootDtsPath),
        'root dts must be omitted from outputs under --no-root-dts',
      )
      t.is(
        await readFile(rootDtsPath, 'utf8'),
        sentinel,
        'existing root dts must remain untouched under --no-root-dts',
      )
      for (const file of wasiFiles) {
        t.is(
          await readFile(join(distDir, file), 'utf8'),
          baselineContents.get(file),
          `${file} must match baseline byte-for-byte under --no-root-dts`,
        )
      }

      // 3. Native build with `noRootDts: true` also leaves root dts untouched and omitted.
      const noRootDtsNativeOutputs = await (
        await shim.run({
          target: nativeTarget,
          targetDir,
          jsBinding: 'binding.cjs',
          dts: nestedDts,
          dtsHeader,
          noRootDts: true,
        })
      ).task
      t.false(
        noRootDtsNativeOutputs.some((output) => output.path === rootDtsPath),
        'root dts must be omitted from native outputs under --no-root-dts',
      )
      t.true(
        noRootDtsNativeOutputs.some(
          (output) =>
            output.kind === 'node' &&
            output.path ===
              join(distDir, 'no-root-dts-crate.linux-x64-gnu.node'),
        ),
      )
      t.true(
        noRootDtsNativeOutputs.some(
          (output) =>
            output.kind === 'js' &&
            output.path === join(distDir, 'binding.cjs'),
        ),
      )
      t.is(
        await readFile(rootDtsPath, 'utf8'),
        sentinel,
        'existing root dts must remain untouched after native build with --no-root-dts',
      )
    } finally {
      shim.restoreEnv()
    }
  },
)

test('emscripten wasm artifacts always carry the platform suffix', (t) => {
  const target = parseTriple('wasm32-unknown-emscripten')
  for (const platform of [false, true]) {
    t.is(
      createArtifactDestinationName(
        'my-addon',
        target,
        'my_addon.wasm',
        platform,
      ),
      'my-addon.wasm32-emscripten.wasm',
    )
  }
})

test('hasCargoTargetSelection finds cargo target-selection flags', (t) => {
  t.false(hasCargoTargetSelection(undefined))
  t.false(hasCargoTargetSelection(['--locked', '--offline']))
  t.false(hasCargoTargetSelection(['--', '--bin', 'tool']))
  for (const flag of [
    '--lib',
    '--bins',
    '--examples',
    '--tests',
    '--benches',
    '--all-targets',
  ]) {
    t.true(hasCargoTargetSelection([flag]), flag)
  }
  t.true(hasCargoTargetSelection(['--bin', 'tool']))
  t.true(hasCargoTargetSelection(['--example=demo']))
})

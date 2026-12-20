import assert from 'node:assert/strict'
import { execFile, spawnSync } from 'node:child_process'
import {
  access,
  copyFile,
  mkdir,
  mkdtemp,
  readFile,
  rm,
  writeFile,
} from 'node:fs/promises'
import { createRequire } from 'node:module'
import { tmpdir } from 'node:os'
import { dirname, join, relative, resolve, sep } from 'node:path'
import { fileURLToPath, pathToFileURL } from 'node:url'
import { promisify } from 'node:util'

import { build } from 'esbuild'
import { Miniflare } from 'miniflare'

const execFileAsync = promisify(execFile)
const packageDir = dirname(fileURLToPath(import.meta.url))
const repoDir = resolve(packageDir, '../..')
const napiCli = join(repoDir, 'cli/cli.mjs')
// `emscripten` runs the same worker against the wasm32-unknown-emscripten
// package, which has no root facade: the worker imports that package directly.
const mode = process.argv[2] ?? 'wasi'
assert.ok(mode === 'wasi' || mode === 'emscripten', `Unknown mode: ${mode}`)
const isEmscripten = mode === 'emscripten'
// `emscripten --environment <list>` builds the package itself with
// `napi.wasm.emscripten.environment` set through `--config-path`, since the
// release commands read the environment only from the config. Without it the
// harness tests the prebuilt default (`node`) package.
let emscriptenEnvironment
if (process.argv[3] !== undefined) {
  assert.ok(
    isEmscripten && process.argv[3] === '--environment' && process.argv[4],
    `Usage: test-workerd.mjs [wasi | emscripten [--environment <list>]]`,
  )
  emscriptenEnvironment = process.argv[4]
}
const packageName = '@examples/custom-async-runtime'
const flavor = isEmscripten ? 'wasm32-emscripten' : 'wasm32-wasip1'
const flavorPackageName = `${packageName}-${flavor}`
const publicWasmSpecifier = `${packageName}/wasm.wasm`
const rootFiles = isEmscripten
  ? ['index.cjs', 'index.d.cts']
  : ['index.cjs', 'index.d.cts', 'browser.js']
// A default (`node`) Emscripten build needs `nodejs_compat` in workerd. A build
// whose environment includes `worker` must also run without it.
const compatibilityFlagSets = !isEmscripten
  ? [[]]
  : emscriptenEnvironment?.split(',').some((entry) => entry.trim() === 'worker')
    ? [[], ['nodejs_compat']]
    : [['nodejs_compat']]
const maxBuffer = 64 * 1024 * 1024
const requestDeadlineMilliseconds = 15_000
const tempDir = await mkdtemp(join(tmpdir(), 'napi-rs-workerd-'))
let mf

function fileDependency(from, path) {
  return `file:${relative(from, path).split(sep).join('/')}`
}

async function run(command, arguments_, options = {}) {
  return execFileAsync(command, arguments_, {
    maxBuffer,
    ...options,
    env: { ...process.env, ...options.env },
  })
}

async function runNapi(arguments_) {
  await run(process.execPath, [napiCli, ...arguments_])
}

async function dispatchFetch(pathname) {
  const controller = new AbortController()
  let timeout
  const deadline = new Promise((_, reject) => {
    timeout = setTimeout(() => {
      controller.abort()
      reject(
        new Error(
          `workerd request ${pathname} exceeded ${requestDeadlineMilliseconds}ms`,
        ),
      )
    }, requestDeadlineMilliseconds)
  })
  try {
    return await Promise.race([
      mf.dispatchFetch(`http://localhost${pathname}`, {
        signal: controller.signal,
      }),
      deadline,
    ])
  } finally {
    clearTimeout(timeout)
  }
}

async function packPackage(sourceDir, destination) {
  const { stdout } = await run(
    'npm',
    ['pack', '--json', '--ignore-scripts', '--pack-destination', destination],
    { cwd: sourceDir },
  )
  const result = JSON.parse(stdout)
  assert.equal(result.length, 1)
  assert.equal(typeof result[0].filename, 'string')
  return join(destination, result[0].filename)
}

function readPnpmPackageManager(packageJson) {
  const packageManager = packageJson.packageManager
  const match =
    typeof packageManager === 'string'
      ? packageManager.match(
          /^pnpm@(\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?)(?:\+.+)?$/,
        )
      : null
  assert.ok(match, 'the pnpm fixture must declare an exact packageManager')
  const version = match[1]
  const engine = packageJson.devEngines?.packageManager
  if (engine !== undefined) {
    assert.equal(engine.name, 'pnpm')
    assert.ok(
      engine.version === version ||
        engine.version === packageManager.slice('pnpm@'.length),
      'packageManager and devEngines.packageManager must agree',
    )
  }
  return { packageManager, version }
}

function resolvePnpm(packageJson, consumerDir) {
  const pnpm = readPnpmPackageManager(packageJson)
  const candidates =
    process.platform === 'win32'
      ? [
          ['corepack.cmd', [pnpm.packageManager]],
          ['pnpm.cmd', []],
        ]
      : [
          ['corepack', [pnpm.packageManager]],
          ['pnpm', []],
        ]

  for (const [command, arguments_] of candidates) {
    const probe = spawnSync(command, [...arguments_, '--version'], {
      cwd: consumerDir,
      env: { ...process.env, COREPACK_ENABLE_PROJECT_SPEC: '1' },
      encoding: 'utf8',
    })
    if (probe.status === 0 && probe.stdout.trim() === pnpm.version) {
      return { command, arguments_ }
    }
  }
  throw new Error(
    `Could not execute the fixture package manager ${pnpm.packageManager}`,
  )
}

function withEmscriptenEnvironment(napiConfig) {
  return {
    ...napiConfig,
    wasm: {
      ...napiConfig.wasm,
      emscripten: {
        ...napiConfig.wasm?.emscripten,
        environment: emscriptenEnvironment,
      },
    },
  }
}

async function buildWithEmscriptenEnvironment() {
  const packageJson = JSON.parse(
    await readFile(join(packageDir, 'package.json'), 'utf8'),
  )
  const configPath = join(tempDir, 'napi.config.json')
  await writeFile(
    configPath,
    `${JSON.stringify(withEmscriptenEnvironment(packageJson.napi), null, 2)}\n`,
  )
  // Same flags as the prebuilt `node` lane in CI.
  await runNapi([
    'build',
    '--cwd',
    packageDir,
    '--config-path',
    configPath,
    '--target',
    'wasm32-unknown-emscripten',
    '--platform',
    '--js',
    'index.cjs',
    '--no-default-features',
    '--features',
    'async-runtime',
    '--dts',
    'index.d.cts',
  ])
}

async function stageRelease(releaseDir) {
  await mkdir(releaseDir, { recursive: true })
  const packageJson = JSON.parse(
    await readFile(join(packageDir, 'package.json'), 'utf8'),
  )
  packageJson.files = rootFiles
  if (isEmscripten) {
    packageJson.napi.targets = ['wasm32-unknown-emscripten']
  }
  if (emscriptenEnvironment) {
    packageJson.napi = withEmscriptenEnvironment(packageJson.napi)
  }
  await writeFile(
    join(releaseDir, 'package.json'),
    `${JSON.stringify(packageJson, null, 2)}\n`,
  )
  await Promise.all(
    rootFiles.map((file) =>
      copyFile(join(packageDir, file), join(releaseDir, file)),
    ),
  )

  await runNapi(['create-npm-dirs', '--cwd', releaseDir])
  const flavorDir = join(releaseDir, 'npm', flavor)
  const flavorManifest = JSON.parse(
    await readFile(join(flavorDir, 'package.json'), 'utf8'),
  )
  for (const file of flavorManifest.files) {
    try {
      await access(join(flavorDir, file))
    } catch {
      await copyFile(join(packageDir, file), join(flavorDir, file))
    }
  }

  await runNapi([
    'pre-publish',
    '--cwd',
    releaseDir,
    '--tag-style',
    'npm',
    '--no-gh-release',
    '--skip-optional-publish',
  ])
  return flavorDir
}

try {
  const releaseDir = join(tempDir, 'release')
  const tarballDir = join(tempDir, 'tarballs')
  const consumerDir = join(tempDir, 'consumer')
  const consumerWorkerdDir = join(consumerDir, 'workerd')
  await Promise.all([
    mkdir(tarballDir, { recursive: true }),
    mkdir(consumerWorkerdDir, { recursive: true }),
  ])

  if (emscriptenEnvironment) {
    await buildWithEmscriptenEnvironment()
  }
  const flavorDir = await stageRelease(releaseDir)
  const [flavorTarball, rootTarball, wasmRuntimeTarball] = await Promise.all([
    packPackage(flavorDir, tarballDir),
    packPackage(releaseDir, tarballDir),
    packPackage(join(repoDir, 'wasm-runtime'), tarballDir),
  ])

  await writeFile(
    join(consumerDir, 'package.json'),
    `${JSON.stringify(
      {
        name: 'custom-async-runtime-workerd-consumer',
        private: true,
        type: 'module',
        packageManager: 'pnpm@11.10.0',
        dependencies: isEmscripten
          ? { [flavorPackageName]: fileDependency(consumerDir, flavorTarball) }
          : { [packageName]: fileDependency(consumerDir, rootTarball) },
      },
      null,
      2,
    )}\n`,
  )
  const writtenConsumerManifest = JSON.parse(
    await readFile(join(consumerDir, 'package.json'), 'utf8'),
  )
  await writeFile(
    join(consumerDir, 'pnpm-workspace.yaml'),
    `overrides:
  ${JSON.stringify(flavorPackageName)}: ${JSON.stringify(fileDependency(consumerDir, flavorTarball))}
  ${JSON.stringify('@napi-rs/wasm-runtime')}: ${JSON.stringify(fileDependency(consumerDir, wasmRuntimeTarball))}
`,
  )
  await copyFile(
    join(packageDir, 'workerd/worker.mjs'),
    join(consumerWorkerdDir, 'worker.mjs'),
  )

  const pnpm = resolvePnpm(writtenConsumerManifest, consumerDir)
  await run(
    pnpm.command,
    [
      ...pnpm.arguments_,
      'install',
      '--ignore-scripts',
      '--config.node-linker=isolated',
    ],
    {
      cwd: consumerDir,
      env: { COREPACK_ENABLE_PROJECT_SPEC: '1' },
    },
  )

  const workerPath = join(consumerWorkerdDir, 'worker.mjs')
  const consumerRequire = createRequire(pathToFileURL(workerPath))
  const importedPackageName = isEmscripten ? flavorPackageName : packageName
  const publicWorkerdPath = consumerRequire.resolve(
    `${importedPackageName}/workerd`,
  )
  const publicWasmPath = consumerRequire.resolve(
    `${importedPackageName}/wasm.wasm`,
  )
  if (isEmscripten) {
    assert.match(publicWorkerdPath, /\.emscripten-deferred\.js$/)
    assert.match(publicWasmPath, /\.wasm32-emscripten\.wasm$/)
    if (process.env.NAPI_EMSCRIPTEN_EXNREF === '1') {
      // Only an exnref module compiles with V8's legacy exception handling off.
      const check = spawnSync(
        process.execPath,
        [
          '--no-experimental-wasm-legacy-eh',
          '-e',
          'new WebAssembly.Module(require("node:fs").readFileSync(process.argv[1]))',
          publicWasmPath,
        ],
        { encoding: 'utf8' },
      )
      assert.equal(check.status, 0, check.stderr)
    }
  } else {
    await assert.rejects(
      access(join(consumerDir, 'node_modules', flavorPackageName)),
      (error) => error?.code === 'ENOENT',
    )
    assert.match(publicWorkerdPath, /\.wasm32-wasip1\.workerd\.mjs$/)
    assert.match(publicWasmPath, /\.wasm32-wasip1\.wasm$/)
    assert.match(
      await readFile(publicWorkerdPath, 'utf8'),
      new RegExp(`${flavorPackageName.replaceAll('/', '\\/')}/workerd`),
    )
  }

  const bundlePath = join(consumerWorkerdDir, 'worker.bundle.mjs')
  const compiledWasmPath = join(
    consumerWorkerdDir,
    'custom_async_runtime.public.wasm',
  )
  // Without `nodejs_compat` workerd has no `Buffer`, and the Emscripten loader
  // does not polyfill one, so give the bundle one, as a user would.
  const inject = []
  if (isEmscripten && compatibilityFlagSets.some((f) => f.length === 0)) {
    const bufferPath = createRequire(
      new URL('../napi/package.json', import.meta.url),
    ).resolve('buffer/')
    const shimPath = join(consumerWorkerdDir, 'buffer-shim.mjs')
    await writeFile(
      shimPath,
      `import { Buffer } from ${JSON.stringify(bufferPath)}\nglobalThis.Buffer ??= Buffer\n`,
    )
    inject.push(shimPath)
  }
  const buildResult = await build({
    absWorkingDir: consumerDir,
    entryPoints: [workerPath],
    bundle: true,
    format: 'esm',
    platform: 'browser',
    outfile: bundlePath,
    metafile: true,
    alias: isEmscripten ? { [packageName]: flavorPackageName } : {},
    // The Emscripten glue imports `node:*` only when it runs on Node.
    external: isEmscripten ? ['node:*'] : [],
    inject,
    plugins: [
      {
        name: 'workerd-compiled-wasm',
        setup(build) {
          build.onResolve(
            {
              filter: new RegExp(
                `^${publicWasmSpecifier.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')}$`,
              ),
            },
            () => ({
              path: './custom_async_runtime.public.wasm',
              external: true,
            }),
          )
        },
      },
    ],
    // Intentionally do not shim `setImmediate`: emnapi v2 exercises the
    // released bound-host function path directly and would regress to
    // "Illegal invocation" if the host callback lost its receiver.
  })
  if (!isEmscripten) {
    assert.ok(
      Object.keys(buildResult.metafile.inputs).some((path) =>
        path.endsWith('.wasm32-wasip1.workerd.mjs'),
      ),
      'bundle must traverse the root package workerd facade',
    )
  }
  assert.ok(
    Object.keys(buildResult.metafile.inputs).some((path) =>
      path.endsWith(
        isEmscripten ? '.emscripten-deferred.js' : '.wasip1-deferred.js',
      ),
    ),
    'bundle must resolve the transitive flavor workerd loader',
  )

  // Miniflare 5 takes a `workers` array; each module is keyed by its path
  // relative to `modulesRoot` and must carry its contents.
  const moduleName = (path) => relative(consumerDir, path).split(sep).join('/')
  for (const compatibilityFlags of compatibilityFlagSets) {
    mf = new Miniflare({
      workers: [
        {
          config: {
            name: 'main',
            compatibilityDate: '2026-06-01',
            compatibilityFlags,
            manifest: {
              mainModule: moduleName(bundlePath),
              modulesRoot: consumerDir,
              modules: {
                [moduleName(bundlePath)]: {
                  type: 'esm',
                  contents: await readFile(bundlePath, 'utf8'),
                },
                [moduleName(compiledWasmPath)]: {
                  type: 'wasm',
                  contents: await readFile(publicWasmPath),
                },
              },
            },
          },
        },
      ],
    })

    const res = await dispatchFetch('/')
    if (res.status !== 200) {
      // Surface the workerd error page in CI logs before failing.
      assert.fail(`worker returned ${res.status}: ${await res.text()}`)
    }
    const body = await res.json()
    console.log('workerd result:', body)
    assert.equal(body.isWasm, true)
    // Mirror test.mjs semantics: asyncDouble doubles, spawnFuture/blockOnValue
    // return value + 1.
    assert.deepEqual(body.results, [42, 200, 8])
    assert.equal(body.blockOn, 6)
    assert.deepEqual(body.buffer, [0, 1, 255])
    assert.equal(body.isBuffer, true)
    assert.equal(body.rejected, true)
    // 4 async tasks were spawned: 2x asyncDouble, 1x spawnFuture, 1x asyncError.
    assert.ok(body.spawnCalls >= 4, `spawnCalls: ${body.spawnCalls}`)
    if (compatibilityFlags.length === 0) {
      assert.equal(body.hasGlobalBuffer, isEmscripten)
      assert.equal(body.hasNodeProcess, false)
    }

    const reloadResponse = await dispatchFetch('/dispose-reload')
    if (reloadResponse.status !== 200) {
      assert.fail(
        `worker dispose/reload returned ${reloadResponse.status}: ${await reloadResponse.text()}`,
      )
    }
    const reloadBody = await reloadResponse.json()
    console.log('workerd dispose/reload result:', reloadBody)
    // In-flight work settled before dispose must complete normally.
    assert.equal(reloadBody.settledBeforeDispose, 22)
    // Work left pending across dispose is best-effort on the minimal SPI base
    // (no env-cleanup preparation hook — napi-side follow-up): it may be
    // cancelled or stay pending forever, but it must never be resolved with a
    // value and must not prevent dispose + reload from completing.
    assert.ok(
      reloadBody.strandedState === 'pending' ||
        reloadBody.strandedState === 'rejected',
      `strandedState: ${reloadBody.strandedState}`,
    )
    assert.equal(reloadBody.freshExports, true)
    assert.equal(reloadBody.result, 46)
    assert.ok(
      reloadBody.spawnCallsBeforeDispose >= 5,
      `spawnCallsBeforeDispose: ${reloadBody.spawnCallsBeforeDispose}`,
    )
    assert.ok(
      reloadBody.spawnCallsAfterReload >= 1,
      `spawnCallsAfterReload: ${reloadBody.spawnCallsAfterReload}`,
    )
    await mf.dispose()
    mf = undefined
  }
  console.log('workerd single-thread async runtime OK')
} finally {
  try {
    await mf?.dispose()
  } finally {
    await rm(tempDir, { recursive: true, force: true })
  }
}

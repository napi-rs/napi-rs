import { existsSync } from 'node:fs'
import { mkdir, readFile, rm, symlink, writeFile } from 'node:fs/promises'
import { dirname, join } from 'node:path'

import ava, { type TestFn } from 'ava'

import { collectArtifacts } from '../artifacts.js'
import { WASI_ARTIFACT_METADATA_PREFIX } from '../build.js'
import { createNpmDirs } from '../create-npm-dirs.js'

import { createTempDir } from './_helpers.js'

const test = ava as TestFn<{ tmpDir: string }>

test.beforeEach(async (t) => {
  t.context = { tmpDir: await createTempDir('artifacts-spec') }
})

test.afterEach.always(async (t) => {
  await rm(t.context.tmpDir, { recursive: true, force: true })
})

/** Writes `files`, keyed by their path relative to `root`. */
async function writeFiles(root: string, files: Record<string, string>) {
  for (const [path, content] of Object.entries(files)) {
    await mkdir(dirname(join(root, path)), { recursive: true })
    await writeFile(join(root, path), content)
  }
}

function packageJson(
  binaryName: string,
  fields: Record<string, unknown>,
  targets: string[],
) {
  return JSON.stringify({
    name: `@napi-rs/${binaryName}`,
    version: '0.0.0',
    ...fields,
    napi: { binaryName, targets },
  })
}

/**
 * A `*.wasi.cjs` loader. Its first line records the root entry contract;
 * `metadata` replaces fields of it, or omits those that are `undefined`.
 */
function wasiLoader(
  rootEntry: string,
  metadata: Record<string, unknown> = {},
  code = 'module.exports = {}',
) {
  return `${WASI_ARTIFACT_METADATA_PREFIX}${JSON.stringify({
    version: 2,
    rootEntry,
    exports: ['create'],
    managedRootEntries: ['browser.js', rootEntry],
    ...metadata,
  })}\n${code}\n`
}

/** The loader files of a `wasm32-wasip1-threads` build. */
const threadedLoaderFiles = (binaryName: string, loader: string) => ({
  [`${binaryName}.wasi.cjs`]: loader,
  [`${binaryName}.wasi.d.cts`]:
    'declare const _default: {}\nexport = _default\n',
  [`${binaryName}.wasi-browser.js`]: 'export {}\n',
  'wasi-worker.mjs': 'export {}\n',
  'wasi-worker-browser.mjs': 'export {}\n',
})

/** The loader files of a `wasm32-wasip1` build. */
const threadlessLoaderFiles = (binaryName: string, loader: string) => ({
  [`${binaryName}.wasip1.cjs`]: loader,
  [`${binaryName}.wasip1.d.cts`]:
    'declare const _default: {}\nexport = _default\n',
  [`${binaryName}.wasip1-browser.js`]: 'export {}\n',
  [`${binaryName}.wasip1-deferred.js`]: 'export {}\n',
  [`${binaryName}.wasip1-deferred.d.ts`]: 'export {}\n',
})

/**
 * Writes a package with an x64 Linux and a threaded WASI build: the two
 * binaries go to `artifactsDir`, the WASI loader files to `loaderDir`. `files`
 * adds more files. All paths are relative to `root`.
 */
async function writeMixedPackage(
  root: string,
  options: {
    binaryName: string
    packageFields: Record<string, unknown>
    loader: string
    artifactsDir?: string
    loaderDir?: string
    files: Record<string, string>
  },
) {
  const { binaryName, artifactsDir = 'artifacts', files } = options
  await writeFiles(root, {
    'package.json': packageJson(binaryName, options.packageFields, [
      'x86_64-unknown-linux-gnu',
      'wasm32-wasip1-threads',
    ]),
    [`${artifactsDir}/${binaryName}.linux-x64-gnu.node`]: 'bin',
    [`${artifactsDir}/${binaryName}.wasm32-wasi.wasm`]: 'wasm',
    ...files,
  })
  await writeFiles(
    join(root, options.loaderDir ?? 'build-output'),
    threadedLoaderFiles(binaryName, options.loader),
  )
}

test('resolves a relative WASI build output directory from cwd', async (t) => {
  const { tmpDir } = t.context
  const binaryName = 'wasi-artifact'
  const packageName = '@napi-rs/wasi-artifact'
  const wasiPackageDir = join(tmpDir, 'npm', 'wasm32-wasi')
  const browserEntry =
    "const worker = new URL('./wasi-worker-browser.mjs', import.meta.url)\n"

  await mkdir(wasiPackageDir, { recursive: true })
  await writeFiles(tmpDir, {
    'package.json': packageJson(binaryName, {}, [
      'wasm32-wasi-preview1-threads',
    ]),
    'artifacts/wasi-artifact.wasm32-wasi.wasm': 'wasm artifact',
    'build-output/wasi-artifact.wasi.cjs': 'node binding',
    'build-output/wasi-artifact.wasi.d.cts': 'node binding types',
    'build-output/wasi-worker.mjs': 'node worker',
    'build-output/wasi-artifact.wasi-browser.js': browserEntry,
    'build-output/wasi-worker-browser.mjs': 'browser worker',
    'build-output/browser.js': 'root browser',
    'build-output/index.js': 'root index',
  })

  await collectArtifacts({
    cwd: tmpDir,
    buildOutputDir: 'build-output',
  })

  t.is(
    await readFile(
      join(wasiPackageDir, `${binaryName}.wasm32-wasi.wasm`),
      'utf8',
    ),
    'wasm artifact',
  )
  t.is(
    await readFile(join(wasiPackageDir, `${binaryName}.wasi.cjs`), 'utf8'),
    'node binding',
  )
  t.is(
    await readFile(join(wasiPackageDir, 'wasi-worker.mjs'), 'utf8'),
    'node worker',
  )
  t.is(
    await readFile(join(wasiPackageDir, 'wasi-worker-browser.mjs'), 'utf8'),
    'browser worker',
  )
  t.is(
    await readFile(
      join(wasiPackageDir, `${binaryName}.wasi-browser.js`),
      'utf8',
    ),
    browserEntry.replace(
      "new URL('./wasi-worker-browser.mjs', import.meta.url)",
      `new URL('${packageName}-wasm32-wasi/wasi-worker-browser.mjs', import.meta.url)`,
    ),
  )
})

test('a repeated run skips an npm directory named with leading dots', async (t) => {
  const { tmpDir } = t.context
  const binaryName = 'dotted-npm-dir'
  const artifact = `${binaryName}.linux-x64-gnu.node`

  await writeFiles(tmpDir, {
    'package.json': packageJson(binaryName, {}, ['x86_64-unknown-linux-gnu']),
    [artifact]: 'first build',
  })

  // `..npm` is inside the output directory, so the copy that the first run
  // puts there is not a second artifact for the same target.
  const options = { cwd: tmpDir, outputDir: '.', npmDir: '..npm' }
  await collectArtifacts(options)
  await writeFile(join(tmpDir, artifact), 'second build')
  await collectArtifacts(options)

  t.is(
    await readFile(join(tmpDir, '..npm', 'linux-x64-gnu', artifact), 'utf8'),
    'second build',
  )
})

test('keeps the generated WASI root entry when package.json#main is a handwritten wrapper', async (t) => {
  const { tmpDir } = t.context

  // Mirrors packages like @node-rs/bcrypt: `main` points at a handwritten
  // `index.js` wrapper while `napi build --js binding.js` generates the
  // loader under a different name recorded as `rootEntry` in the WASI
  // loader metadata.
  await writeMixedPackage(tmpDir, {
    binaryName: 'mixed-entry',
    packageFields: { main: 'index.js' },
    loader: wasiLoader('binding.js', {
      managedRootEntries: [
        'browser.js',
        'binding.js',
        'mixed-entry.wasm',
        'mixed-entry.debug.wasm',
      ],
    }),
    loaderDir: 'artifacts',
    files: {
      // The generated loader sits at the package root alongside the wrapper,
      // next to neither the `.node` artifact nor `package.json#main`.
      'binding.js': 'module.exports = {}\n',
      'index.js': 'module.exports = {}\n',
    },
  })

  await collectArtifacts({ cwd: tmpDir })

  // `binding.js` is a managed root entry that `package.json#main` does not
  // cover; it must be kept rather than swept as a stale destination.
  t.is(
    await readFile(join(tmpDir, 'binding.js'), 'utf8'),
    'module.exports = {}\n',
  )
  t.is(
    await readFile(join(tmpDir, 'index.js'), 'utf8'),
    'module.exports = {}\n',
  )
})

test('the WASI artifact source wins over a stale package-root root entry', async (t) => {
  const { tmpDir } = t.context

  // Same layout as above but with --build-output-dir: binaries land in
  // `artifacts`, the generated WASI loader set including `binding.js` lands
  // in `build-output`, and the package root holds a stale `binding.js` next
  // to the handwritten `index.js` wrapper. A second stale copy beside the
  // `.node` artifacts must not suppress the WASI-source copy either.
  const freshBinding = 'module.exports = { fresh: true }\n'

  await writeMixedPackage(tmpDir, {
    binaryName: 'mixed-entry',
    packageFields: { main: 'index.js' },
    loader: wasiLoader('binding.js'),
    files: {
      'artifacts/binding.js': 'module.exports = { stale: "native-adjacent" }\n',
      'build-output/binding.js': freshBinding,
      'binding.js': 'module.exports = { stale: true }\n',
      'index.js': 'module.exports = {}\n',
    },
  })

  await collectArtifacts({
    cwd: tmpDir,
    buildOutputDir: 'build-output',
  })

  // The artifact-source copy of the generated loader must replace the stale
  // package-root file; the handwritten wrapper is untouched.
  t.is(await readFile(join(tmpDir, 'binding.js'), 'utf8'), freshBinding)
  t.is(
    await readFile(join(tmpDir, 'index.js'), 'utf8'),
    'module.exports = {}\n',
  )
})

test('a WASI-source root entry never replaces the shared native main loader', async (t) => {
  const { tmpDir } = t.context

  // The default layout: `main` is the generated loader `index.js`, which the
  // WASI metadata also records as rootEntry. The `index.js` inside the WASI
  // artifact source is the WASI loader (`*.wasi.cjs` chain), so it must lose
  // to the native loader copies even though all three differ.
  await writeMixedPackage(tmpDir, {
    binaryName: 'same-entry',
    packageFields: { main: 'index.js' },
    loader: wasiLoader('index.js'),
    files: {
      'build-output/index.js':
        "module.exports = require('./same-entry.wasi.cjs')\n",
      'index.js': 'module.exports = { native: true }\n',
    },
  })

  await collectArtifacts({
    cwd: tmpDir,
    buildOutputDir: 'build-output',
  })

  // The committed native loader survives; the WASI-source copy of the same
  // name must not overwrite it.
  t.is(
    await readFile(join(tmpDir, 'index.js'), 'utf8'),
    'module.exports = { native: true }\n',
  )
})

test('a package main like ./binding.js aliases the same root destination', async (t) => {
  const { tmpDir } = t.context

  // `main: "./binding.js"` and metadata `rootEntry: "binding.js"` resolve to
  // the same package-root path, so the entry is the shared native loader and
  // the WASI-source copy must not claim it.
  await writeMixedPackage(tmpDir, {
    binaryName: 'alias-entry',
    packageFields: { main: './binding.js' },
    loader: wasiLoader('binding.js'),
    files: {
      'build-output/binding.js':
        "module.exports = require('./alias-entry.wasi.cjs')\n",
      'binding.js': 'module.exports = { native: true }\n',
    },
  })

  await collectArtifacts({
    cwd: tmpDir,
    buildOutputDir: 'build-output',
  })

  t.is(
    await readFile(join(tmpDir, 'binding.js'), 'utf8'),
    'module.exports = { native: true }\n',
  )
})

test('a symlinked parent cannot redirect a root entry outside the package root', async (t) => {
  const { tmpDir } = t.context
  const siblingDir = join(tmpDir, '..', `sibling-${Date.now()}`)

  // `nested/binding.js` passes the lexical `..` check, but `nested` is a
  // symlink to a sibling directory, so the canonical destination leaves the
  // package root even though it stays inside the transaction boundary.
  await mkdir(siblingDir, { recursive: true })
  await symlink(siblingDir, join(tmpDir, 'nested'))

  await writeMixedPackage(tmpDir, {
    binaryName: 'link-entry',
    packageFields: { main: 'index.js' },
    loader: wasiLoader('nested/binding.js'),
    loaderDir: 'artifacts',
    files: {
      'index.js': 'module.exports = {}\n',
    },
  })

  try {
    await t.throwsAsync(collectArtifacts({ cwd: tmpDir }), {
      message: /resolves outside the package root/,
    })
    t.false(existsSync(join(siblingDir, 'binding.js')))
  } finally {
    await rm(siblingDir, { recursive: true, force: true })
  }
})

test('a WASI-declared index.js resolves from the artifact source when main is a different wrapper', async (t) => {
  const { tmpDir } = t.context

  // `main` points at a handwritten `wrapper.js` and the WASI loader metadata
  // declares `index.js` as its generated root entry. `index.js` is only a
  // shared name when it is the effective main; here it is a distinct WASI
  // root entry that must resolve from the build output, not from the stale
  // package-root copy.
  const freshIndex = "module.exports = require('./index-entry.wasi.cjs')\n"

  await writeMixedPackage(tmpDir, {
    binaryName: 'index-entry',
    packageFields: { main: 'wrapper.js' },
    loader: wasiLoader('index.js'),
    files: {
      'build-output/index.js': freshIndex,
      'index.js': 'module.exports = { stale: true }\n',
      'wrapper.js': 'module.exports = { native: true }\n',
    },
  })

  await collectArtifacts({
    cwd: tmpDir,
    buildOutputDir: 'build-output',
  })

  // The WASI-source copy of the declared `index.js` replaces the stale
  // package-root file; the handwritten wrapper stays untouched.
  t.is(await readFile(join(tmpDir, 'index.js'), 'utf8'), freshIndex)
  t.is(
    await readFile(join(tmpDir, 'wrapper.js'), 'utf8'),
    'module.exports = { native: true }\n',
  )
})

test('a distinct root entry follows the threaded root loader across WASI flavors', async (t) => {
  const { tmpDir } = t.context

  // Both WASI flavors are configured, the threadless target first. The root
  // loader comes from the threaded target, so the generated `binding.js`
  // must come from the threaded source too: each flavor's copy embeds
  // loader references for its own `*.wasi.cjs` chain.
  await writeFiles(tmpDir, {
    'package.json': packageJson('flavor-entry', { main: 'index.js' }, [
      'x86_64-unknown-linux-gnu',
      'wasm32-wasip1',
      'wasm32-wasip1-threads',
    ]),
    'index.js': 'module.exports = { native: true }\n',
    'artifacts/native/flavor-entry.linux-x64-gnu.node': 'bin',
  })
  await writeFiles(join(tmpDir, 'artifacts', 'threads'), {
    'flavor-entry.wasm32-wasi.wasm': 'threads wasm',
    ...threadedLoaderFiles(
      'flavor-entry',
      wasiLoader('binding.js', {}, "module.exports = { flavor: 'threads' }"),
    ),
    'binding.js': "module.exports = require('./flavor-entry.wasi.cjs')\n",
  })
  await writeFiles(join(tmpDir, 'artifacts', 'wasip1'), {
    'flavor-entry.wasm32-wasip1.wasm': 'threadless wasm',
    ...threadlessLoaderFiles(
      'flavor-entry',
      wasiLoader('binding.js', {}, "module.exports = { flavor: 'wasip1' }"),
    ),
    'binding.js': "module.exports = require('./flavor-entry.wasip1.cjs')\n",
  })

  await collectArtifacts({ cwd: tmpDir })

  // The published root entry must match the threaded root loader even
  // though the threadless target is configured first.
  t.is(
    await readFile(join(tmpDir, 'binding.js'), 'utf8'),
    "module.exports = require('./flavor-entry.wasi.cjs')\n",
  )
})

test('a main specifier Node resolves to a declared root entry stays shared', async (t) => {
  const { tmpDir } = t.context

  // CommonJS `main` resolution maps `./binding` to `binding.js`, so the
  // WASI-declared `binding.js` is the native root entry — the WASI-source
  // copy is the WASI loader chain and must never claim that destination.
  await writeMixedPackage(tmpDir, {
    binaryName: 'extless-entry',
    packageFields: { main: './binding' },
    loader: wasiLoader('binding.js'),
    files: {
      'build-output/binding.js':
        "module.exports = require('./extless-entry.wasi.cjs')\n",
      'binding.js': 'module.exports = { native: true }\n',
    },
  })

  await collectArtifacts({
    cwd: tmpDir,
    buildOutputDir: 'build-output',
  })

  t.is(
    await readFile(join(tmpDir, 'binding.js'), 'utf8'),
    'module.exports = { native: true }\n',
  )
})

test('a directory main keeps its index.js shared with the native root entry', async (t) => {
  const { tmpDir } = t.context

  // `main: "./dist"` resolves via the directory lookup to `dist/index.js`,
  // so a WASI-declared `dist/index.js` is the native root entry and the
  // WASI-source copy must not claim it.
  await writeMixedPackage(tmpDir, {
    binaryName: 'dir-entry',
    packageFields: { main: './dist' },
    loader: wasiLoader('dist/index.js'),
    files: {
      'build-output/dist/index.js':
        "module.exports = require('./dir-entry.wasi.cjs')\n",
      'dist/index.js': 'module.exports = { native: true }\n',
    },
  })

  await collectArtifacts({
    cwd: tmpDir,
    buildOutputDir: 'build-output',
  })

  t.is(
    await readFile(join(tmpDir, 'dist', 'index.js'), 'utf8'),
    'module.exports = { native: true }\n',
  )
})

test('a file shadowing a directory main leaves the declared entry distinct', async (t) => {
  const { tmpDir } = t.context

  // `main: "./dist"` resolves to `dist.js` because the file exists, so the
  // directory lookup never runs and `dist/index.js` is not the package
  // entry. The WASI-declared `dist/index.js` is a distinct generated file
  // and resolves from the build output, replacing the stale root copy.
  const freshIndex = "module.exports = require('./shadow-entry.wasi.cjs')\n"

  await writeMixedPackage(tmpDir, {
    binaryName: 'shadow-entry',
    packageFields: { main: './dist' },
    loader: wasiLoader('dist/index.js'),
    files: {
      'build-output/dist/index.js': freshIndex,
      'dist.js': 'module.exports = { native: true }\n',
      'dist/index.js': 'module.exports = { stale: true }\n',
    },
  })

  await collectArtifacts({
    cwd: tmpDir,
    buildOutputDir: 'build-output',
  })

  t.is(await readFile(join(tmpDir, 'dist', 'index.js'), 'utf8'), freshIndex)
  t.is(
    await readFile(join(tmpDir, 'dist.js'), 'utf8'),
    'module.exports = { native: true }\n',
  )
})

test('a self-referential directory main resolves to index.js', async (t) => {
  const { tmpDir } = t.context

  // `main: "."` names the package directory itself; its own package.json
  // main points back at the same directory, which Node resolves as
  // index.js. Collection must terminate instead of recursing through the
  // same manifest forever.
  await writeFiles(tmpDir, {
    'package.json': packageJson('self-entry', { main: '.' }, [
      'x86_64-unknown-linux-gnu',
    ]),
    'artifacts/self-entry.linux-x64-gnu.node': 'bin',
    'index.js': 'module.exports = { native: true }\n',
  })

  await collectArtifacts({ cwd: tmpDir })

  t.is(
    await readFile(join(tmpDir, 'index.js'), 'utf8'),
    'module.exports = { native: true }\n',
  )
})

test('a main resolved through the native artifacts keeps the native loader', async (t) => {
  const { tmpDir } = t.context

  // The package root has no pre-existing loader: `main: "./binding"`
  // resolves to `binding.js`, which ships inside the native artifacts. The
  // WASI metadata declares the same name, but the resolved entry is the
  // native loader — publishing the WASI-source copy would make `require`
  // of the package main load the WASM build.
  const nativeBinding =
    "module.exports = require('./clean-entry.linux-x64-gnu.node')\n"

  await writeMixedPackage(tmpDir, {
    binaryName: 'clean-entry',
    packageFields: { main: './binding' },
    loader: wasiLoader('binding.js'),
    files: {
      'artifacts/binding.js': nativeBinding,
      'build-output/binding.js':
        "module.exports = require('./clean-entry.wasi.cjs')\n",
    },
  })

  await collectArtifacts({
    cwd: tmpDir,
    buildOutputDir: 'build-output',
  })

  // The resolved main entry comes from the native artifacts, not the
  // WASI-source copy of the same name.
  t.is(await readFile(join(tmpDir, 'binding.js'), 'utf8'), nativeBinding)
})

test('an existing extensionless main shadows the declared extension variant', async (t) => {
  const { tmpDir } = t.context

  // `main: "./binding"` resolves to the extensionless file `binding`
  // because it exists, so `binding.js` is unreachable as the package
  // entry. The WASI-declared `binding.js` is a distinct generated file and
  // resolves from the build output, replacing the stale root copy.
  const freshBinding = "module.exports = require('./exact-entry.wasi.cjs')\n"

  await writeMixedPackage(tmpDir, {
    binaryName: 'exact-entry',
    packageFields: { main: './binding' },
    loader: wasiLoader('binding.js'),
    files: {
      'build-output/binding.js': freshBinding,
      binding: 'module.exports = { exact: true }\n',
      'binding.js': 'module.exports = { stale: true }\n',
    },
  })

  await collectArtifacts({
    cwd: tmpDir,
    buildOutputDir: 'build-output',
  })

  t.is(await readFile(join(tmpDir, 'binding.js'), 'utf8'), freshBinding)
  t.is(
    await readFile(join(tmpDir, 'binding'), 'utf8'),
    'module.exports = { exact: true }\n',
  )
})

test('an exports entry target shares its name with the native root entry', async (t) => {
  const { tmpDir } = t.context

  // `exports["."]` resolves ahead of `main`, so `entry.js` is the package
  // entry even though `main` names a wrapper. The WASI metadata declares
  // the same name; the native artifact copy must win over the WASI-source
  // loader chain.
  const nativeEntry =
    "module.exports = require('./exports-entry.linux-x64-gnu.node')\n"

  await writeMixedPackage(tmpDir, {
    binaryName: 'exports-entry',
    packageFields: { main: 'wrapper.js', exports: { '.': './entry.js' } },
    loader: wasiLoader('entry.js'),
    files: {
      'artifacts/entry.js': nativeEntry,
      'build-output/entry.js':
        "module.exports = require('./exports-entry.wasi.cjs')\n",
      'wrapper.js': 'module.exports = { wrap: true }\n',
    },
  })

  await collectArtifacts({
    cwd: tmpDir,
    buildOutputDir: 'build-output',
  })

  t.is(await readFile(join(tmpDir, 'entry.js'), 'utf8'), nativeEntry)
})

test('a missing nested main falls back to the directory index', async (t) => {
  const { tmpDir } = t.context

  // `main: "./dist"` finds `dist/package.json` whose `main` points at a
  // file that does not exist. Node then falls back to `dist/index.js`, so
  // the WASI-declared `dist/index.js` shares the native root entry and the
  // WASI-source copy must not overwrite the existing native file.
  await writeMixedPackage(tmpDir, {
    binaryName: 'nested-miss',
    packageFields: { main: './dist' },
    loader: wasiLoader('dist/index.js'),
    files: {
      'build-output/dist/index.js':
        "module.exports = require('./nested-miss.wasi.cjs')\n",
      'dist/package.json': JSON.stringify({ main: './lib.js' }),
      'dist/index.js': 'module.exports = { native: true }\n',
    },
  })

  await collectArtifacts({
    cwd: tmpDir,
    buildOutputDir: 'build-output',
  })

  t.is(
    await readFile(join(tmpDir, 'dist', 'index.js'), 'utf8'),
    'module.exports = { native: true }\n',
  )
})

test('a condition-only exports map shares the declared root entry', async (t) => {
  const { tmpDir } = t.context

  // A condition-only exports map has no '.' key but still declares the
  // package entry. The WASI-declared `binding.js` shares the native root
  // entry, so the WASI-source copy never claims it.
  const nativeBinding =
    "module.exports = require('./cond-entry.linux-x64-gnu.node')\n"

  await writeMixedPackage(tmpDir, {
    binaryName: 'cond-entry',
    packageFields: {
      exports: { node: './binding.js', default: './binding.js' },
    },
    loader: wasiLoader('binding.js'),
    files: {
      'artifacts/binding.js': nativeBinding,
      'build-output/binding.js':
        "module.exports = require('./cond-entry.wasi.cjs')\n",
    },
  })

  await collectArtifacts({
    cwd: tmpDir,
    buildOutputDir: 'build-output',
  })

  t.is(await readFile(join(tmpDir, 'binding.js'), 'utf8'), nativeBinding)
})

test('auxiliary export targets do not consume the native root slot', async (t) => {
  const { tmpDir } = t.context

  // `types` lists first in the conditional map, but a declaration file is
  // not a runtime entry. The native scan must still copy `binding.js` from
  // the artifacts rather than stopping at the `.d.ts`.
  const nativeBinding =
    "module.exports = require('./typed-entry.linux-x64-gnu.node')\n"

  await writeMixedPackage(tmpDir, {
    binaryName: 'typed-entry',
    packageFields: {
      main: './binding.js',
      exports: {
        '.': {
          types: './binding.d.ts',
          default: './binding.js',
        },
      },
    },
    loader: wasiLoader('binding.js'),
    files: {
      'artifacts/binding.js': nativeBinding,
      'artifacts/binding.d.ts': 'declare const x: 1\n',
      'build-output/binding.js':
        "module.exports = require('./typed-entry.wasi.cjs')\n",
    },
  })

  await collectArtifacts({
    cwd: tmpDir,
    buildOutputDir: 'build-output',
  })

  t.is(await readFile(join(tmpDir, 'binding.js'), 'utf8'), nativeBinding)
})

test('a stale managed entry cannot escape the package root through a symlink', async (t) => {
  const { tmpDir } = t.context
  const packageDir = join(tmpDir, 'pkg')
  const siblingDir = join(tmpDir, 'sibling')

  // The old loader at the package root recorded `linked/old.js` as a
  // managed root entry. `linked` is now a symlink into a sibling package,
  // so deleting the stale entry must not follow the link.
  await mkdir(packageDir)
  await mkdir(siblingDir)
  await symlink(siblingDir, join(packageDir, 'linked'))
  await writeFile(join(siblingDir, 'old.js'), 'module.exports = {}\n')
  await writeMixedPackage(packageDir, {
    binaryName: 'escape-entry',
    packageFields: { main: 'index.js' },
    loader: wasiLoader('binding.js'),
    artifactsDir: '../artifacts',
    files: {
      'escape-entry.wasi.cjs': wasiLoader('linked/old.js', {
        exports: undefined,
      }),
      'build-output/binding.js': 'module.exports = {}\n',
      'index.js': 'module.exports = { native: true }\n',
    },
  })

  await collectArtifacts({
    cwd: packageDir,
    outputDir: join(tmpDir, 'artifacts'),
    buildOutputDir: 'build-output',
  })

  // The sibling file survives: the stale managed entry resolves outside
  // the package root through the symlink and is skipped.
  t.is(
    await readFile(join(siblingDir, 'old.js'), 'utf8'),
    'module.exports = {}\n',
  )
})

test('an extensionless declared main entry is copied from native artifacts', async (t) => {
  const { tmpDir } = t.context

  // `main: "./binding"` resolves to the extensionless file `binding`, which
  // ships in the native artifacts. The WASI metadata declares the same
  // name, so the entry is shared and the native copy must reach the
  // package root — filtering it out of the scan because it lacks an
  // extension would fail collection instead.
  const nativeBinding =
    "module.exports = require('./bare-entry.linux-x64-gnu.node')\n"

  await writeMixedPackage(tmpDir, {
    binaryName: 'bare-entry',
    packageFields: { main: './binding' },
    loader: wasiLoader('binding'),
    files: {
      'artifacts/binding': nativeBinding,
      'build-output/binding':
        "module.exports = require('./bare-entry.wasi.cjs')\n",
    },
  })

  await collectArtifacts({
    cwd: tmpDir,
    buildOutputDir: 'build-output',
  })

  t.is(await readFile(join(tmpDir, 'binding'), 'utf8'), nativeBinding)
})

test('a dying managed entry does not shadow a declared main resolution', async (t) => {
  const { tmpDir } = t.context

  // The previous loader managed `dist.js` at the package root; the new
  // contract declares `dist/index.js`. The transaction deletes `dist.js`,
  // so `main: "./dist"` resolves through the directory form and
  // `dist/index.js` is shared — the WASI-source copy must not overwrite
  // the native loader that wins after `dist.js` is gone.
  const nativeIndex = 'module.exports = { native: true }\n'

  await writeMixedPackage(tmpDir, {
    binaryName: 'moved-entry',
    packageFields: { main: './dist' },
    loader: wasiLoader('dist/index.js'),
    files: {
      'moved-entry.wasi.cjs': wasiLoader('dist.js', { exports: undefined }),
      'dist.js': 'module.exports = { old: true }\n',
      'build-output/dist/index.js':
        "module.exports = require('./moved-entry.wasi.cjs')\n",
      'dist/index.js': nativeIndex,
    },
  })

  await collectArtifacts({
    cwd: tmpDir,
    buildOutputDir: 'build-output',
  })

  // The surviving main resolution is the native `dist/index.js`; the stale
  // managed `dist.js` is removed rather than shadowing it.
  t.is(await readFile(join(tmpDir, 'dist', 'index.js'), 'utf8'), nativeIndex)
  t.false(existsSync(join(tmpDir, 'dist.js')))
})

test('an unresolvable main falls back to the package-root index.js', async (t) => {
  const { tmpDir } = t.context

  // `main` points at a file that exists nowhere, so Node falls back to the
  // package-root `index.js`. The WASI-declared `index.js` shares that
  // entry: the native root file survives and the WASI-source copy must
  // not replace it.
  const nativeIndex =
    "module.exports = require('./fallback-entry.linux-x64-gnu.node')\n"

  await writeMixedPackage(tmpDir, {
    binaryName: 'fallback-entry',
    packageFields: { main: './gone.js' },
    loader: wasiLoader('index.js'),
    files: {
      'build-output/index.js':
        "module.exports = require('./fallback-entry.wasi.cjs')\n",
      'index.js': nativeIndex,
    },
  })

  await collectArtifacts({
    cwd: tmpDir,
    buildOutputDir: 'build-output',
  })

  t.is(await readFile(join(tmpDir, 'index.js'), 'utf8'), nativeIndex)
})

test('a shared root entry absent everywhere falls back to the WASI loader', async (t) => {
  const { tmpDir } = t.context

  // `main: "index.js"` shares its name with the declared root entry, but
  // no native loader and no package-root copy of `index.js` exist. The
  // WASI fallback below publishes the loader-generated copy instead of
  // failing collection.
  const wasiIndex = "module.exports = require('./fallback-shared.wasi.cjs')\n"

  await writeMixedPackage(tmpDir, {
    binaryName: 'fallback-shared',
    packageFields: { main: 'index.js' },
    loader: wasiLoader('index.js'),
    files: {
      'build-output/index.js': wasiIndex,
    },
  })

  await collectArtifacts({
    cwd: tmpDir,
    buildOutputDir: 'build-output',
  })

  t.is(await readFile(join(tmpDir, 'index.js'), 'utf8'), wasiIndex)
})

test('conflicting WASI root entry declarations are rejected', async (t) => {
  const { tmpDir } = t.context

  // The flavors were built with different `--js` names, so their root-entry
  // contracts cannot be spliced into one coherent package. Splicing would
  // let a stale same-named file in the preferred source satisfy a contract
  // it never declared.
  await writeFiles(tmpDir, {
    'package.json': packageJson('skewed-entry', { main: 'index.js' }, [
      'x86_64-unknown-linux-gnu',
      'wasm32-wasip1',
      'wasm32-wasip1-threads',
    ]),
    'index.js': 'module.exports = { native: true }\n',
    'artifacts/native/skewed-entry.linux-x64-gnu.node': 'bin',
  })
  await writeFiles(join(tmpDir, 'artifacts', 'threads'), {
    'skewed-entry.wasm32-wasi.wasm': 'threads wasm',
    ...threadedLoaderFiles('skewed-entry', wasiLoader('binding.js')),
  })
  await writeFiles(join(tmpDir, 'artifacts', 'wasip1'), {
    'skewed-entry.wasm32-wasip1.wasm': 'threadless wasm',
    ...threadlessLoaderFiles('skewed-entry', wasiLoader('index.js')),
  })

  await t.throwsAsync(collectArtifacts({ cwd: tmpDir }), {
    message: /conflicting root entries/,
  })
})

test('an explicit build output without the declared root entry is rejected', async (t) => {
  const { tmpDir } = t.context

  // --build-output-dir makes the WASI output authoritative: its loader
  // metadata declares binding.js, the directory does not contain it, and a
  // stale package-root copy must not paper over the incomplete source.
  await writeMixedPackage(tmpDir, {
    binaryName: 'strict-entry',
    packageFields: { main: 'index.js' },
    loader: wasiLoader('binding.js'),
    files: {
      'binding.js': 'module.exports = { stale: true }\n',
      'index.js': 'module.exports = {}\n',
    },
  })

  await t.throwsAsync(
    collectArtifacts({ cwd: tmpDir, buildOutputDir: 'build-output' }),
    { message: /does not contain it/ },
  )
})

test('collectArtifacts takes the emscripten glue from the wasm directory, not --build-output-dir', async (t) => {
  const { tmpDir } = t.context
  await writeFile(
    join(tmpDir, 'package.json'),
    JSON.stringify({
      name: '@test/emscripten-pair',
      version: '1.0.0',
      napi: { binaryName: 'demo', targets: ['wasm32-unknown-emscripten'] },
    }),
  )
  await createNpmDirs({ cwd: tmpDir })
  const files = [
    'demo.wasm32-emscripten.mjs',
    'demo.emscripten.mjs',
    'demo.emscripten.d.mts',
    'demo.emscripten-deferred.js',
    'demo.emscripten-deferred.d.ts',
  ]
  for (const dir of ['artifacts', 'build-output']) {
    await mkdir(join(tmpDir, dir), { recursive: true })
    for (const fileName of files) {
      await writeFile(
        join(tmpDir, dir, fileName),
        `/* auto-generated by NAPI-RS */\n// ${dir}\n`,
      )
    }
  }
  await writeFile(
    join(tmpDir, 'artifacts', 'demo.wasm32-emscripten.wasm'),
    'wasm',
  )

  await collectArtifacts({ cwd: tmpDir, buildOutputDir: 'build-output' })

  for (const fileName of files) {
    t.regex(
      await readFile(
        join(tmpDir, 'npm', 'wasm32-emscripten', fileName),
        'utf8',
      ),
      /\/\/ artifacts\n/,
    )
  }
})

test('collectArtifacts copies complete emscripten artifacts, no root browser.js, and guards stale cleanup', async (t) => {
  const { tmpDir } = t.context
  const pkgJsonPath = join(tmpDir, 'package.json')
  await writeFile(
    pkgJsonPath,
    JSON.stringify(
      {
        name: '@test/emscripten-art',
        version: '1.0.0',
        napi: {
          binaryName: 'demo',
          targets: ['wasm32-unknown-emscripten'],
          wasm: {
            emscripten: {
              environment: 'web,worker',
            },
          },
        },
      },
      null,
      2,
    ),
  )

  await createNpmDirs({ cwd: tmpDir })

  const artifactsDir = join(tmpDir, 'artifacts')
  await mkdir(artifactsDir, { recursive: true })
  const emscriptenArtifacts = [
    'demo.wasm32-emscripten.wasm',
    'demo.wasm32-emscripten.mjs',
    'demo.emscripten.mjs',
    'demo.emscripten.d.mts',
    'demo.emscripten-browser.js',
    'demo.emscripten-deferred.js',
    'demo.emscripten-deferred.d.ts',
  ]
  for (const fileName of emscriptenArtifacts) {
    const content =
      fileName.endsWith('.wasm') || fileName.endsWith('.wasm32-emscripten.mjs')
        ? `// ${fileName}\n`
        : `/* auto-generated by NAPI-RS */\n// ${fileName}\n`
    await writeFile(join(artifactsDir, fileName), content)
  }
  await writeFile(
    join(artifactsDir, 'browser.js'),
    `/* auto-generated by NAPI-RS */\nexport * from '@test/emscripten-art-wasm32-emscripten'\n`,
  )

  await collectArtifacts({
    cwd: tmpDir,
    outputDir: artifactsDir,
    npmDir: 'npm',
  })

  for (const fileName of emscriptenArtifacts) {
    t.true(
      existsSync(join(tmpDir, 'npm', 'wasm32-emscripten', fileName)),
      `expected npm/wasm32-emscripten/${fileName}`,
    )
    t.true(
      existsSync(join(tmpDir, fileName)),
      `expected package root ${fileName}`,
    )
  }
  // The root package does not depend on the emscripten package.
  t.false(
    existsSync(join(tmpDir, 'browser.js')),
    'expected no root browser.js for an emscripten-only package',
  )

  // Removing a required file from the authoritative artifact source must fail
  // instead of silently mixing with stale local copies in cwd. The cleanup
  // after the failure removes generated root files but not handwritten ones.
  await rm(join(artifactsDir, 'demo.emscripten-deferred.js'))
  await writeFile(join(tmpDir, 'demo.emscripten.mjs'), '// handwritten\n')
  await t.throwsAsync(
    () =>
      collectArtifacts({
        cwd: tmpDir,
        outputDir: artifactsDir,
        npmDir: 'npm',
      }),
    {
      message: /Incomplete artifact source found for wasm32-unknown-emscripten/,
    },
  )
  t.true(existsSync(join(tmpDir, 'demo.emscripten.mjs')))
  t.false(existsSync(join(tmpDir, 'demo.emscripten-browser.js')))

  // The glue is the other half of the `.wasm`'s link. When artifactsDir holds
  // only the wasm binary and an unrelated browser.js, the lookup must not take
  // the glue and the loaders of another build from cwd.
  for (const fileName of emscriptenArtifacts) {
    if (!fileName.endsWith('.wasm')) {
      await rm(join(artifactsDir, fileName), { force: true })
    }
  }
  await writeFile(join(artifactsDir, 'browser.js'), '// unrelated\n')
  for (const fileName of emscriptenArtifacts) {
    const content =
      fileName.endsWith('.wasm') || fileName.endsWith('.wasm32-emscripten.mjs')
        ? `// ${fileName}\n`
        : `/* auto-generated by NAPI-RS */\n// ${fileName}\n`
    await writeFile(join(tmpDir, fileName), content)
  }
  await t.throwsAsync(
    () =>
      collectArtifacts({
        cwd: tmpDir,
        outputDir: artifactsDir,
        npmDir: 'npm',
      }),
    {
      message:
        /No complete artifact source found for wasm32-unknown-emscripten/,
    },
  )

  // Re-add a native target, drop wasm32-unknown-emscripten, and keep one
  // handwritten file matching a managed name without the NAPI-RS marker.
  await writeFile(
    pkgJsonPath,
    JSON.stringify(
      {
        name: '@test/emscripten-art',
        version: '1.0.0',
        napi: {
          binaryName: 'demo',
          targets: ['x86_64-unknown-linux-gnu'],
        },
      },
      null,
      2,
    ),
  )
  await createNpmDirs({ cwd: tmpDir })
  await writeFile(join(artifactsDir, 'demo.linux-x64-gnu.node'), 'native')
  for (const fileName of emscriptenArtifacts) {
    await rm(join(artifactsDir, fileName), { force: true })
  }
  await rm(join(artifactsDir, 'browser.js'), { force: true })
  // Re-seed root files: one handwritten demo.emscripten.mjs and generated ones.
  await writeFile(
    join(tmpDir, 'demo.emscripten.mjs'),
    'export const handwritten = true\n',
  )
  await writeFile(
    join(tmpDir, 'demo.emscripten-browser.js'),
    '/* auto-generated by NAPI-RS */\nexport default {}\n',
  )

  await collectArtifacts({
    cwd: tmpDir,
    outputDir: artifactsDir,
    npmDir: 'npm',
  })

  t.true(
    existsSync(join(tmpDir, 'demo.emscripten.mjs')),
    'handwritten file without NAPI-RS banner must not be deleted',
  )
  t.false(
    existsSync(join(tmpDir, 'demo.emscripten-browser.js')),
    'auto-generated stale emscripten loader should be removed',
  )
  t.true(
    existsSync(join(tmpDir, 'npm', 'linux-x64-gnu', 'demo.linux-x64-gnu.node')),
  )
})

import {
  constants,
  existsSync,
  mkdirSync,
  mkdtempSync,
  rmSync,
  writeFileSync,
} from 'node:fs'
import { exec, spawnSync } from 'node:child_process'
import {
  chmod,
  copyFile,
  mkdir,
  open,
  readFile,
  readdir,
  realpath,
  rename,
  rm,
  stat,
  symlink,
  unlink,
  writeFile,
} from 'node:fs/promises'
import { createRequire } from 'node:module'
import { tmpdir } from 'node:os'
import { join, dirname, resolve } from 'node:path'
import { join as posixJoin, sep as posixSep } from 'node:path/posix'
import { sep as win32Sep } from 'node:path/win32'
import { fileURLToPath, pathToFileURL } from 'node:url'

import ava, { type ExecutionContext, type TestFn } from 'ava'
import { parseSync } from 'oxc-parser'
import ts from 'typescript'

import {
  bindingTargetDeclarationPredicate,
  buildProject,
  checkAsyncRuntimeHostContract,
  createArtifactDestinationName,
  EMNAPI_WASI_SDK_34_LINK_DIR,
  ensureBindingTargetDeclaration,
  generateTypeDef,
  hasCargoTargetSelection,
  inspectWasiBinaryMemory,
  isWasmDebugSection,
  napiCrossToolchainEnvs,
  resolveNapiCrossHostTriple,
  prepareWasiBindingTypeDef,
  removeWasmCustomSection,
  resolveBuildFormat,
  resolveEmscriptenMemoryBytes,
  resolveWasmMemory,
  resolveWasmStackSize,
  selectEmnapiLinkDir,
  validateCrossCompileFlags,
  validateNapiCrossSupport,
  verifyWasiReactor,
  writeJsBinding,
} from '../build.js'
import {
  getSystemDefaultTarget,
  parseTriple,
  scanExportedName,
} from '../../utils/index.js'
import { createBuildCommand } from '../../index.js'

const __dirname = dirname(fileURLToPath(import.meta.url))
const repoRoot = resolve(__dirname, '../../../..')

const test = ava as TestFn<{
  tmpDir: string
  projectDir: string
  typeDefDir: string
}>

test.beforeEach(async (t) => {
  const timestamp = Date.now()
  const random = Math.random().toString(36).substring(7)
  const tmpDir = posixJoin(
    tmpdir(),
    'napi-rs-test',
    `build-spec-${timestamp}-${random}`,
  )
  const projectDir = posixJoin(tmpDir, 'project')
  const typeDefDir = posixJoin(projectDir, 'target', 'type-def')

  await mkdir(typeDefDir, { recursive: true })

  t.context = { tmpDir, projectDir, typeDefDir }
})

test.afterEach.always(async (t) => {
  if (existsSync(t.context.tmpDir)) {
    await rm(t.context.tmpDir, { recursive: true, force: true })
  }
})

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

test('writeJsBinding uses the explicit format independently of the filename', async (t) => {
  const { projectDir } = t.context
  const commonjsPath = join(projectDir, 'binding.cjs')
  const esmPath = join(projectDir, 'binding.js')
  const legacyEsmPath = join(projectDir, 'legacy.js')

  await writeJsBinding({
    platform: true,
    idents: ['sum'],
    binaryName: 'build-integration',
    packageName: 'build-integration',
    version: '0.1.0',
    outputDir: projectDir,
    jsBinding: 'binding.cjs',
    format: 'commonjs',
  })
  await writeJsBinding({
    platform: true,
    idents: ['sum'],
    binaryName: 'build-integration',
    packageName: 'build-integration',
    version: '0.1.0',
    outputDir: projectDir,
    jsBinding: 'binding.js',
    format: 'esm',
  })
  await writeJsBinding({
    platform: true,
    idents: ['sum'],
    binaryName: 'build-integration',
    packageName: 'build-integration',
    version: '0.1.0',
    outputDir: projectDir,
    jsBinding: 'legacy.js',
    esm: true,
  })

  const [commonjs, esm, legacyEsm] = await Promise.all([
    readFile(commonjsPath, 'utf8'),
    readFile(esmPath, 'utf8'),
    readFile(legacyEsmPath, 'utf8'),
  ])

  t.regex(commonjs, /module\.exports\.sum = nativeBinding\.sum/)
  t.regex(esm, /export \{ sum \}/)
  t.regex(legacyEsm, /export \{ sum \}/)
  t.regex(
    commonjs,
    /module\.exports\.__napiBindingTarget = __napiStampBindingTarget\(nativeBinding, __napiLoadedBindingTarget\)/,
  )
  t.regex(esm, /export const __napiBindingTarget = __napiLoadedBindingTarget/)
  t.regex(
    legacyEsm,
    /export const __napiBindingTarget = __napiLoadedBindingTarget/,
  )
})

test('writeJsBinding rejects a napi export named __napiBindingTarget', async (t) => {
  await t.throwsAsync(
    writeJsBinding({
      platform: true,
      idents: ['__napiBindingTarget'],
      binaryName: 'build-integration',
      packageName: 'build-integration',
      version: '0.1.0',
      outputDir: t.context.projectDir,
    }),
    { message: /reserved by the generated binding loader/ },
  )
})

test('the generated loader reports the flavor its library-path override loaded', async (t) => {
  const { projectDir } = t.context
  const overridePath = join(projectDir, 'fake-wasip1.cjs')
  const plainPath = join(projectDir, 'fake-native.cjs')
  await Promise.all([
    // a stand-in for a generated WASI loader: it reports its own flavor
    writeFile(
      overridePath,
      `module.exports = { sum: (a, b) => a + b }\nmodule.exports.__napiBindingTarget = 'wasm32-wasip1'\n`,
    ),
    writeFile(plainPath, `module.exports = { sum: (a, b) => a + b }\n`),
  ])
  await writeJsBinding({
    platform: true,
    idents: ['sum'],
    binaryName: 'build-integration',
    packageName: 'build-integration',
    version: '0.1.0',
    outputDir: projectDir,
  })
  const rootPath = join(projectDir, 'index.js')

  const probe = (libraryPath: string) => {
    const result = spawnSync(
      process.execPath,
      [
        '-e',
        // require the override FIRST: the root loader aliases it, so an
        // unconditional assignment would rewrite the override's own marker
        `const override = require(${JSON.stringify(libraryPath)})
const root = require(${JSON.stringify(rootPath)})
console.log(
  JSON.stringify({
    root: root.__napiBindingTarget,
    override: override.__napiBindingTarget,
    aliased: root === override,
    sum: root.sum(1, 2),
  }),
)`,
      ],
      {
        encoding: 'utf8',
        env: { ...process.env, NAPI_RS_NATIVE_LIBRARY_PATH: libraryPath },
      },
    )
    t.is(result.status, 0, `${result.stdout}\n${result.stderr}`)
    return JSON.parse(result.stdout)
  }

  t.deepEqual(probe(overridePath), {
    root: 'wasm32-wasip1',
    override: 'wasm32-wasip1',
    aliased: true,
    sum: 3,
  })
  t.deepEqual(probe(plainPath), {
    root: 'native',
    override: 'native',
    aliased: true,
    sum: 3,
  })
})

// A stand-in for a `#[napi(module_exports)]` hook: it attaches names to the
// addon's exports object imperatively, so napi-rs type generation never sees
// them and `assertBindingTargetIdentFree` cannot either. Only the loader can.
const writeFakePlatformPackage = async (projectDir: string, source: string) => {
  const { platformArchABI } = getSystemDefaultTarget()
  const packageDir = join(
    projectDir,
    'node_modules',
    `build-integration-${platformArchABI}`,
  )
  await mkdir(packageDir, { recursive: true })
  await Promise.all([
    writeFile(
      join(packageDir, 'package.json'),
      `{"name":"build-integration-${platformArchABI}","version":"0.1.0","main":"index.js"}\n`,
    ),
    writeFile(join(packageDir, 'index.js'), source),
  ])
}

const requireRootLoaderInChild = (rootPath: string, body: string) =>
  spawnSync(
    process.execPath,
    ['-e', `const binding = require(${JSON.stringify(rootPath)})\n${body}`],
    { encoding: 'utf8' },
  )

test('a module_exports hook may not claim __napiBindingTarget', async (t) => {
  const { projectDir } = t.context
  await writeFakePlatformPackage(
    projectDir,
    `const exportsObject = { sum: (a, b) => a + b }
exportsObject.__napiBindingTarget = 'addon-owned-value'
module.exports = exportsObject
`,
  )
  await writeJsBinding({
    platform: true,
    idents: ['sum'],
    binaryName: 'build-integration',
    packageName: 'build-integration',
    version: '0.1.0',
    outputDir: projectDir,
  })

  const result = requireRootLoaderInChild(
    join(projectDir, 'index.js'),
    `console.log(binding.__napiBindingTarget)`,
  )
  t.not(result.status, 0, `${result.stdout}\n${result.stderr}`)
  t.regex(result.stderr, /reserved by the generated binding loader/)
  t.regex(result.stderr, /ERR_NAPI_BINDING_TARGET_CONFLICT/)
})

test('a zero-ident package still rejects a claimed binding target', async (t) => {
  const { projectDir } = t.context
  // the `!enableTypeDef` shape: no type-def metadata at all, so the build-time
  // assertion has an empty list to check and the loader is the only guard left
  await writeFakePlatformPackage(
    projectDir,
    `const exportsObject = { sum: (a, b) => a + b }
exportsObject.__napiBindingTarget = 'addon-owned-value'
module.exports = exportsObject
`,
  )
  await writeJsBinding({
    platform: true,
    idents: [],
    wasiFlavors: ['wasm32-wasi'],
    binaryName: 'build-integration',
    packageName: 'build-integration',
    version: '0.1.0',
    outputDir: projectDir,
  })

  const result = requireRootLoaderInChild(
    join(projectDir, 'index.js'),
    `console.log(binding.__napiBindingTarget)`,
  )
  t.not(result.status, 0, `${result.stdout}\n${result.stderr}`)
  t.regex(result.stderr, /ERR_NAPI_BINDING_TARGET_CONFLICT/)
})

test('a frozen addon loads without the binding target stamp', async (t) => {
  const { projectDir } = t.context
  // `Object::freeze` in a `#[napi(module_exports)]` hook. Reporting the
  // artifact is metadata; it must never fail an otherwise successful load.
  await writeFakePlatformPackage(
    projectDir,
    `module.exports = Object.freeze({ sum: (a, b) => a + b })\n`,
  )
  await writeJsBinding({
    platform: true,
    idents: ['sum'],
    binaryName: 'build-integration',
    packageName: 'build-integration',
    version: '0.1.0',
    outputDir: projectDir,
  })

  const result = requireRootLoaderInChild(
    join(projectDir, 'index.js'),
    `console.log(
  JSON.stringify({
    sum: binding.sum(1, 2),
    target: binding.__napiBindingTarget ?? null,
  }),
)`,
  )
  t.is(result.status, 0, `${result.stdout}\n${result.stderr}`)
  t.deepEqual(JSON.parse(result.stdout), { sum: 3, target: null })
})

// Node's CJS -> ESM named export detection is `cjs-module-lexer`, a static
// scanner: it reports `__napiBindingTarget` only when it can see
// `module.exports.__napiBindingTarget =` in the source. A bare guard call is
// invisible to it, and the import then fails to link at all.
const importBindingTargetInChild = (rootPath: string) =>
  spawnSync(
    process.execPath,
    [
      '--input-type=module',
      '-e',
      `import { __napiBindingTarget } from ${JSON.stringify(
        pathToFileURL(rootPath).href,
      )}
console.log(JSON.stringify(__napiBindingTarget))`,
    ],
    { encoding: 'utf8' },
  )

test('the CommonJS loader exposes __napiBindingTarget as an ESM named export', async (t) => {
  const { projectDir } = t.context
  await writeFakePlatformPackage(
    projectDir,
    `module.exports = { sum: (a, b) => a + b }\n`,
  )
  await writeJsBinding({
    platform: true,
    idents: ['sum'],
    binaryName: 'build-integration',
    packageName: 'build-integration',
    version: '0.1.0',
    outputDir: projectDir,
  })

  const result = importBindingTargetInChild(join(projectDir, 'index.js'))
  t.is(result.status, 0, `${result.stdout}\n${result.stderr}`)
  t.is(result.stdout.trim(), '"native"')
})

test('a frozen addon keeps __napiBindingTarget importable, just undefined', async (t) => {
  const { projectDir } = t.context
  // The lexer is static, so the name links either way; the runtime skip is what
  // leaves it undefined. A named import that throws `SyntaxError` at link time
  // would be a much louder break than a missing value.
  await writeFakePlatformPackage(
    projectDir,
    `module.exports = Object.freeze({ sum: (a, b) => a + b })\n`,
  )
  await writeJsBinding({
    platform: true,
    idents: ['sum'],
    binaryName: 'build-integration',
    packageName: 'build-integration',
    version: '0.1.0',
    outputDir: projectDir,
  })

  const result = importBindingTargetInChild(join(projectDir, 'index.js'))
  t.is(result.status, 0, `${result.stdout}\n${result.stderr}`)
  t.is(result.stdout.trim(), 'undefined')
})

// `Object.create(proto)` in a `#[napi(module_exports)]` hook — napi-rs itself
// reaches `Object.setPrototypeOf` off the global, so the prototype an addon's
// exports object carries is not beyond an addon's reach. `hasOwnProperty` does
// not see an inherited accessor, so an ordinary assignment would reach its
// setter.
const inheritedBindingTargetAccessor = (setterBody: string) =>
  `const proto = {}
Object.defineProperty(proto, '__napiBindingTarget', {
  get() {
    return undefined
  },
  set() {
    ${setterBody}
  },
  configurable: true,
})
const exportsObject = Object.create(proto)
exportsObject.sum = (a, b) => a + b
module.exports = exportsObject
`

const REPORT_BINDING_TARGET = `console.log(
  JSON.stringify({
    sum: binding.sum(1, 2),
    target: binding.__napiBindingTarget ?? null,
    own: Object.prototype.hasOwnProperty.call(binding, '__napiBindingTarget'),
  }),
)`

test('an addon whose prototype carries __napiBindingTarget still loads and reports its target', async (t) => {
  const { projectDir } = t.context
  // The throwing half: an inherited setter that refuses the write would kill an
  // otherwise successful load at the stamp — the same regression the frozen
  // skip above exists to prevent.
  await writeFakePlatformPackage(
    projectDir,
    inheritedBindingTargetAccessor(`throw new Error('addon setter refused')`),
  )
  await writeJsBinding({
    platform: true,
    idents: ['sum'],
    binaryName: 'build-integration',
    packageName: 'build-integration',
    version: '0.1.0',
    outputDir: projectDir,
  })

  const result = requireRootLoaderInChild(
    join(projectDir, 'index.js'),
    REPORT_BINDING_TARGET,
  )
  t.is(result.status, 0, `${result.stdout}\n${result.stderr}`)
  t.deepEqual(JSON.parse(result.stdout), {
    sum: 3,
    target: 'native',
    own: true,
  })
})

test('an inherited setter does not swallow the binding target', async (t) => {
  const { projectDir } = t.context
  // The absorbing half: the setter accepts the write and creates nothing, so
  // both `require(...).__napiBindingTarget` and the ESM named import resolve to
  // `undefined` while the generated `.d.ts` promises a literal.
  await writeFakePlatformPackage(projectDir, inheritedBindingTargetAccessor(''))
  await writeJsBinding({
    platform: true,
    idents: ['sum'],
    binaryName: 'build-integration',
    packageName: 'build-integration',
    version: '0.1.0',
    outputDir: projectDir,
  })

  const required = requireRootLoaderInChild(
    join(projectDir, 'index.js'),
    REPORT_BINDING_TARGET,
  )
  t.is(required.status, 0, `${required.stdout}\n${required.stderr}`)
  t.deepEqual(JSON.parse(required.stdout), {
    sum: 3,
    target: 'native',
    own: true,
  })

  // and the value the lexer-linked named import reads is the one on that same
  // object, so the stamp has to land as an own property for the import to work
  const imported = importBindingTargetInChild(join(projectDir, 'index.js'))
  t.is(imported.status, 0, `${imported.stdout}\n${imported.stderr}`)
  t.is(imported.stdout.trim(), '"native"')
})

test('an exotic binding object never fails the load', async (t) => {
  const { projectDir } = t.context
  // A `Proxy` whose `defineProperty` trap refuses is the one shape the stamp
  // cannot satisfy. Today's assignment is a sloppy-mode no-op there and a bare
  // `Object.defineProperty` would throw, so the skip is what keeps the rule the
  // frozen case states: metadata never fails an otherwise successful load.
  await writeFakePlatformPackage(
    projectDir,
    `module.exports = new Proxy(
  { sum: (a, b) => a + b },
  { defineProperty: () => false },
)
`,
  )
  await writeJsBinding({
    platform: true,
    idents: ['sum'],
    binaryName: 'build-integration',
    packageName: 'build-integration',
    version: '0.1.0',
    outputDir: projectDir,
  })

  const result = requireRootLoaderInChild(
    join(projectDir, 'index.js'),
    REPORT_BINDING_TARGET,
  )
  t.is(result.status, 0, `${result.stdout}\n${result.stderr}`)
  t.deepEqual(JSON.parse(result.stdout), {
    sum: 3,
    target: null,
    own: false,
  })
})

// #3624. Every downstream WebContainer patch found (tombit, rolldown,
// oxc-resolver, unrs-resolver, oxc-transform, astro, satteri, csslit) is a
// `String.prototype.replace` that puts a fallback in front of the FIRST
// `\nif (!nativeBinding) {` and assigns `nativeBinding` only, leaving the
// recorded target at 'native'.
const swapInFallback = (source: string, fallbackPath: string) => {
  const anchor = '\nif (!nativeBinding) {'
  if (!source.includes(anchor)) {
    throw new Error('the load-failure anchor is missing')
  }
  return source.replace(
    anchor,
    (match) => `
if (!nativeBinding) {
  try {
    nativeBinding = require(${JSON.stringify(fallbackPath)})
  } catch (err) {
    loadErrors.push(err)
  }
}
${match}`,
  )
}

// What a generated WASI loader hands back: its exports object with its own
// flavor stamped as an own data property.
const stampedExportsSource = (target: string) =>
  `const exportsObject = { sum: (a, b) => a + b }
Object.defineProperty(exportsObject, '__napiBindingTarget', {
  configurable: true,
  enumerable: true,
  value: ${JSON.stringify(target)},
  writable: true,
})
module.exports = exportsObject
`

// Root CJS (index.js) and ESM (index.mjs) loaders of a package that, by
// default, builds only the threaded WASI flavor, both patched like the
// downstream packages.
const writeSwappedRootLoaders = async (
  projectDir: string,
  fallbackPath: string,
  wasiFlavors: string[] = ['wasm32-wasi'],
) => {
  for (const [jsBinding, format] of [
    ['index.js', 'commonjs'],
    ['index.mjs', 'esm'],
  ] as const) {
    await writeJsBinding({
      platform: true,
      idents: ['sum'],
      wasiFlavors,
      binaryName: 'build-integration',
      packageName: 'build-integration',
      version: '0.1.0',
      outputDir: projectDir,
      jsBinding,
      format,
    })
    const loaderPath = join(projectDir, jsBinding)
    await writeFile(
      loaderPath,
      swapInFallback(await readFile(loaderPath, 'utf8'), fallbackPath),
    )
  }
}

const importRootLoaderInChild = (rootPath: string, body: string) =>
  spawnSync(
    process.execPath,
    [
      '--input-type=module',
      '-e',
      `const binding = await import(${JSON.stringify(pathToFileURL(rootPath).href)})
${body}`,
    ],
    { encoding: 'utf8' },
  )

test('a fallback swapped in front of the load-failure check reports the flavor it loaded', async (t) => {
  const { projectDir } = t.context
  const fallbackPath = join(projectDir, 'fake-wasi.cjs')
  for (const [shape, wasiFlavors, flavor, source] of [
    [
      'plain',
      ['wasm32-wasi'],
      'wasm32-wasi',
      stampedExportsSource('wasm32-wasi'),
    ],
    [
      'frozen',
      ['wasm32-wasi'],
      'wasm32-wasi',
      `${stampedExportsSource('wasm32-wasi')}Object.freeze(module.exports)\n`,
    ],
    // the flavor the fallback owns, not the first one the root lists
    [
      'second listed flavor',
      ['wasm32-wasi', 'wasm32-wasip1'],
      'wasm32-wasip1',
      stampedExportsSource('wasm32-wasip1'),
    ],
  ] as const) {
    await writeSwappedRootLoaders(projectDir, fallbackPath, [...wasiFlavors])
    await writeFile(fallbackPath, source)
    const required = requireRootLoaderInChild(
      join(projectDir, 'index.js'),
      `console.log(
  JSON.stringify({
    target: binding.__napiBindingTarget,
    aliased: binding === require(${JSON.stringify(fallbackPath)}),
    sum: binding.sum(1, 2),
  }),
)`,
    )
    t.is(required.status, 0, `${shape}: ${required.stdout}\n${required.stderr}`)
    t.deepEqual(
      JSON.parse(required.stdout),
      { target: flavor, aliased: true, sum: 3 },
      shape,
    )
    // the lexer-visible named export links and reads the taken-over value
    const named = importBindingTargetInChild(join(projectDir, 'index.js'))
    t.is(named.status, 0, `${shape}: ${named.stdout}\n${named.stderr}`)
    t.is(named.stdout.trim(), JSON.stringify(flavor), shape)
    // the ESM root never stamps: before the fix it reported 'native' silently
    const esm = importBindingTargetInChild(join(projectDir, 'index.mjs'))
    t.is(esm.status, 0, `${shape}: ${esm.stdout}\n${esm.stderr}`)
    t.is(esm.stdout.trim(), JSON.stringify(flavor), shape)
  }
})

test('a swapped-in binding may only report a flavor its own WASI chain can report', async (t) => {
  const { projectDir } = t.context
  const fallbackPath = join(projectDir, 'fake-claimed.cjs')
  await writeSwappedRootLoaders(projectDir, fallbackPath)
  // a foreign string is a real name collision; a flavor outside this root's
  // `__napiWasiFlavors` is nothing its own WASI chain could have loaded
  for (const claimed of ['addon-owned-value', 'wasm32-wasip1']) {
    await writeFile(fallbackPath, stampedExportsSource(claimed))
    const required = requireRootLoaderInChild(
      join(projectDir, 'index.js'),
      `console.log(binding.__napiBindingTarget)`,
    )
    t.not(required.status, 0, `${claimed}: ${required.stdout}`)
    t.regex(required.stderr, /ERR_NAPI_BINDING_TARGET_CONFLICT/, claimed)
    const esm = importBindingTargetInChild(join(projectDir, 'index.mjs'))
    t.is(esm.status, 0, `${claimed}: ${esm.stdout}\n${esm.stderr}`)
    t.is(esm.stdout.trim(), '"native"', claimed)
  }
})

test('a package without a WASI target takes over only the legacy wasm32-wasi flavor', async (t) => {
  const { projectDir } = t.context
  const fallbackPath = join(projectDir, 'fake-legacy.cjs')
  // what declaredWasiFlavors() passes for a native-only package: the root
  // chain then defaults to the legacy ['wasm32-wasi'] candidates
  await writeSwappedRootLoaders(projectDir, fallbackPath, [])
  for (const [claimed, expected] of [
    ['wasm32-wasi', '"wasm32-wasi"'],
    ['wasm32-wasip1', '"native"'],
  ] as const) {
    await writeFile(fallbackPath, stampedExportsSource(claimed))
    const esm = importBindingTargetInChild(join(projectDir, 'index.mjs'))
    t.is(esm.status, 0, `${claimed}: ${esm.stdout}\n${esm.stderr}`)
    t.is(esm.stdout.trim(), expected, claimed)
  }
})

test('taking over a swapped-in flavor never runs an addon getter', async (t) => {
  const { projectDir } = t.context
  const fallbackPath = join(projectDir, 'fake-getter.cjs')
  await writeFile(
    fallbackPath,
    `globalThis.__getterCalls = 0
const exportsObject = { sum: (a, b) => a + b }
Object.defineProperty(exportsObject, '__napiBindingTarget', {
  configurable: true,
  enumerable: true,
  get() {
    globalThis.__getterCalls++
    return 'wasm32-wasi'
  },
})
module.exports = exportsObject
`,
  )
  await writeSwappedRootLoaders(projectDir, fallbackPath)
  // a generated loader writes a data property; an accessor is not taken over,
  // and the step reads the descriptor, so the getter never runs during load
  const esm = importRootLoaderInChild(
    join(projectDir, 'index.mjs'),
    `console.log(JSON.stringify({ target: binding.__napiBindingTarget, getterCalls: globalThis.__getterCalls }))`,
  )
  t.is(esm.status, 0, `${esm.stdout}\n${esm.stderr}`)
  t.deepEqual(JSON.parse(esm.stdout), { target: 'native', getterCalls: 0 })
  // unchanged: the CommonJS stamp reads it the ordinary way and conflicts
  const required = requireRootLoaderInChild(
    join(projectDir, 'index.js'),
    `console.log(binding.__napiBindingTarget)`,
  )
  t.not(required.status, 0, required.stdout)
  t.regex(required.stderr, /ERR_NAPI_BINDING_TARGET_CONFLICT/)
})

test('a swapped-in binding whose descriptor and read disagree is not taken over', async (t) => {
  const { projectDir } = t.context
  const fallbackPath = join(projectDir, 'fake-proxy.cjs')
  await writeFile(
    fallbackPath,
    `${stampedExportsSource('wasm32-wasi')}module.exports = new Proxy(module.exports, {
  get: (target, key, receiver) =>
    key === '__napiBindingTarget' ? 'native' : Reflect.get(target, key, receiver),
})
`,
  )
  await writeSwappedRootLoaders(projectDir, fallbackPath)
  // the CommonJS stamp reads with [[Get]]; taking the descriptor's value over
  // would turn this load, which works today, into a conflict
  const required = requireRootLoaderInChild(
    join(projectDir, 'index.js'),
    `console.log(JSON.stringify({ target: binding.__napiBindingTarget, sum: binding.sum(1, 2) }))`,
  )
  t.is(required.status, 0, `${required.stdout}\n${required.stderr}`)
  t.deepEqual(JSON.parse(required.stdout), { target: 'native', sum: 3 })
})

test('reading a swapped-in binding target never fails an ESM load', async (t) => {
  const { projectDir } = t.context
  // the step adds a read the ESM root never made before; a Proxy trap that
  // throws must leave the target where it was, not fail the import
  const fallbackPath = join(projectDir, 'fake-trap.cjs')
  await writeFile(
    fallbackPath,
    `module.exports = new Proxy(
  { sum: (a, b) => a + b, __napiBindingTarget: 'wasm32-wasi' },
  {
    getOwnPropertyDescriptor() {
      const error = new Error('trap refused')
      error.code = 'ERR_ADDON_TRAP'
      throw error
    },
  },
)
`,
  )
  await writeSwappedRootLoaders(projectDir, fallbackPath)
  const esm = importBindingTargetInChild(join(projectDir, 'index.mjs'))
  t.is(esm.status, 0, `${esm.stdout}\n${esm.stderr}`)
  t.is(esm.stdout.trim(), '"native"')
})

test('a module_exports hook may not claim a WASI flavor either', async (t) => {
  const { projectDir } = t.context
  // Only a binding the generated loader did not load itself is taken over, so
  // a native addon whose hook writes a flavor name is still a conflict, on
  // both generated native loads: the first attempt and the late retry under
  // NAPI_RS_FORCE_WASI=true.
  await writeFakePlatformPackage(
    projectDir,
    stampedExportsSource('wasm32-wasi'),
  )
  await writeJsBinding({
    platform: true,
    idents: ['sum'],
    wasiFlavors: ['wasm32-wasi'],
    binaryName: 'build-integration',
    packageName: 'build-integration',
    version: '0.1.0',
    outputDir: projectDir,
  })
  for (const forceWasi of [undefined, 'true']) {
    const env = { ...process.env }
    delete env.NAPI_RS_FORCE_WASI
    if (forceWasi) env.NAPI_RS_FORCE_WASI = forceWasi
    const result = spawnSync(
      process.execPath,
      [
        '-e',
        `const binding = require(${JSON.stringify(join(projectDir, 'index.js'))})
console.log(binding.__napiBindingTarget)`,
      ],
      { encoding: 'utf8', env },
    )
    t.not(result.status, 0, `FORCE_WASI=${forceWasi}: ${result.stdout}`)
    t.regex(
      result.stderr,
      /ERR_NAPI_BINDING_TARGET_CONFLICT/,
      `FORCE_WASI=${forceWasi}`,
    )
  }
})

test('a binding the root WASI chain loaded keeps the chain verdict', async (t) => {
  const { projectDir } = t.context
  // Only a binding the loader still records as 'native' is taken over. Here
  // the local wasm32-wasi candidate resolves, but its loader owns another
  // listed flavor: the chain's 'wasm32-wasi' stands and the stamp conflicts.
  await Promise.all([
    writeFile(
      join(projectDir, 'build-integration.wasi.cjs'),
      stampedExportsSource('wasm32-wasip1'),
    ),
    writeFile(join(projectDir, 'build-integration.wasm32-wasi.wasm'), ''),
  ])
  await writeJsBinding({
    platform: true,
    idents: ['sum'],
    wasiFlavors: ['wasm32-wasi', 'wasm32-wasip1'],
    binaryName: 'build-integration',
    packageName: 'build-integration',
    version: '0.1.0',
    outputDir: projectDir,
  })
  const result = requireRootLoaderInChild(
    join(projectDir, 'index.js'),
    `console.log(binding.__napiBindingTarget)`,
  )
  t.not(result.status, 0, result.stdout)
  t.regex(result.stderr, /ERR_NAPI_BINDING_TARGET_CONFLICT/)
})

const bindingTargetDeclarationOf = (source: string) =>
  source
    .split('\n')
    .find((line) => line.startsWith('export declare const __napiBindingTarget'))

test('the declared binding target covers every loadable artifact', async (t) => {
  const { projectDir, typeDefDir } = t.context
  await writeFile(
    join(typeDefDir, 'sum.type'),
    '{"kind":"fn","name":"sum","def":"function sum(a: number, b: number): number"}\n',
  )

  const { dts } = await generateTypeDef({
    typeDefDir,
    cwd: projectDir,
    declareBindingTarget: true,
  })

  // Nothing here declares a WASI target, yet NAPI_RS_NATIVE_LIBRARY_PATH may
  // still point the loader at a generated WASI loader, which the root entry
  // then reports. A union of only the configured targets would make TypeScript
  // reject those comparisons.
  t.is(
    bindingTargetDeclarationOf(dts),
    "export declare const __napiBindingTarget: 'native' | 'wasm32-wasi' | 'wasm32-wasip1'",
  )

  const { dts: withoutLoader } = await generateTypeDef({
    typeDefDir,
    cwd: projectDir,
  })

  t.false(withoutLoader.includes('__napiBindingTarget'))
})

test('a preserved WASI declaration gains the binding target declaration', async (t) => {
  const { projectDir, typeDefDir } = t.context
  await writeFile(
    join(typeDefDir, 'sum.type'),
    '{"kind":"fn","name":"sum","def":"function sum(a: number, b: number): number"}\n',
  )
  const { dts } = await generateTypeDef({
    typeDefDir,
    cwd: projectDir,
    declareBindingTarget: true,
  })

  // what a WASI build before `__napiBindingTarget` left on disk
  const preserved = `/* auto-generated by NAPI-RS */

export declare function sum(a: number, b: number): number
`
  const refreshed = ensureBindingTargetDeclaration(preserved)

  t.true(refreshed.startsWith(preserved))
  t.is(bindingTargetDeclarationOf(refreshed), bindingTargetDeclarationOf(dts))
  // a second build must not append a second declaration
  t.is(ensureBindingTargetDeclaration(refreshed), refreshed)
  // an already declared file is left untouched wherever it declares it
  t.is(ensureBindingTargetDeclaration(dts), dts)

  // a declaration file without type generation exports by assignment, which
  // cannot carry a named export declaration
  const exportAssignment = `declare const binding: Record<string, unknown>
export = binding
`
  t.is(ensureBindingTargetDeclaration(exportAssignment), exportAssignment)
})

test('a WASI flavor declaration names only that flavor', async (t) => {
  const { projectDir, typeDefDir } = t.context
  await writeFile(
    join(typeDefDir, 'sum.type'),
    '{"kind":"fn","name":"sum","def":"function sum(a: number, b: number): number"}\n',
  )
  const { dts } = await generateTypeDef({
    typeDefDir,
    cwd: projectDir,
    declareBindingTarget: true,
  })

  // a flavor's loaders report a compile-time-fixed identity, so the union the
  // root entry inherits from `NAPI_RS_NATIVE_LIBRARY_PATH` is unreachable here
  const threaded = ensureBindingTargetDeclaration(dts, 'wasm32-wasi')
  t.is(
    bindingTargetDeclarationOf(threaded),
    "export declare const __napiBindingTarget: 'wasm32-wasi'",
  )
  const threadless = ensureBindingTargetDeclaration(dts, 'wasm32-wasip1')
  t.is(
    bindingTargetDeclarationOf(threadless),
    "export declare const __napiBindingTarget: 'wasm32-wasip1'",
  )
  // narrowing replaces the inherited union instead of declaring the name twice
  t.is(threaded.split('__napiBindingTarget').length - 1, 1)

  // a second build must not append a second declaration
  t.is(ensureBindingTargetDeclaration(threadless, 'wasm32-wasip1'), threadless)

  // a preserved file that never declared it gains the flavor literal, not the
  // union
  const preserved = `/* auto-generated by NAPI-RS */

export declare function sum(a: number, b: number): number
`
  t.is(
    bindingTargetDeclarationOf(
      ensureBindingTargetDeclaration(preserved, 'wasm32-wasi'),
    ),
    "export declare const __napiBindingTarget: 'wasm32-wasi'",
  )

  // the root entry keeps the union (see `NAPI_RS_NATIVE_LIBRARY_PATH`)
  t.is(ensureBindingTargetDeclaration(dts), dts)

  // a build without `napi-derive`'s `type-def` feature exports by assignment,
  // which cannot carry a named export declaration
  const exportAssignment = `declare const binding: Record<string, unknown>
export = binding
`
  t.is(
    ensureBindingTargetDeclaration(exportAssignment, 'wasm32-wasip1'),
    exportAssignment,
  )
})

test('a mention of __napiBindingTarget is not a declaration of it', (t) => {
  // napi-derive copies `js_doc` into the `.d.ts` verbatim, so a doc comment can
  // name the export without declaring it
  const mentionOnly = `/* auto-generated by NAPI-RS */

/**
 * Mirrors the loader's \`__napiBindingTarget\` export.
 */
export declare function bindingTarget(): string
`
  t.is(
    bindingTargetDeclarationOf(
      ensureBindingTargetDeclaration(mentionOnly, 'wasm32-wasip1'),
    ),
    "export declare const __napiBindingTarget: 'wasm32-wasip1'",
  )

  // `assertBindingTargetIdentFree` only rejects the exact name, so a longer
  // identifier is a legal export and not this declaration
  const longerIdent = `/* auto-generated by NAPI-RS */

export declare const __napiBindingTargetInfo: string
`
  const refreshed = ensureBindingTargetDeclaration(longerIdent, 'wasm32-wasi')
  t.true(refreshed.startsWith(longerIdent))
  t.true(
    refreshed.includes(
      "export declare const __napiBindingTarget: 'wasm32-wasi'\n",
    ),
  )
})

test('a fresh WASI declaration narrows the inherited root union', async (t) => {
  const { projectDir, typeDefDir } = t.context
  await writeFile(
    join(typeDefDir, 'sum.type'),
    '{"kind":"fn","name":"sum","def":"function sum(a: number, b: number): number"}\n',
  )
  const { dts } = await generateTypeDef({
    typeDefDir,
    cwd: projectDir,
    declareBindingTarget: true,
  })

  // the fresh path derives the flavor declaration from the root `index.d.ts`,
  // which carries the union
  const prepared = prepareWasiBindingTypeDef(
    dts,
    join(projectDir, 'index.d.ts'),
    join(projectDir, 'pkg.wasip1.d.cts'),
    false,
  )
  t.is(
    bindingTargetDeclarationOf(
      ensureBindingTargetDeclaration(prepared, 'wasm32-wasip1'),
    ),
    "export declare const __napiBindingTarget: 'wasm32-wasip1'",
  )
})

const ROOT_BINDING_TARGET_DECLARATION =
  "export declare const __napiBindingTarget: 'native' | 'wasm32-wasi' | 'wasm32-wasip1'"

test('an ESM root declaration derives the WASI declaration unless it cannot cross', async (t) => {
  const { tmpDir, projectDir, typeDefDir } = t.context
  await writeFile(
    join(typeDefDir, 'sum.type'),
    '{"kind":"fn","name":"sum","def":"function sum(a: number, b: number): number"}\n',
  )
  const { dts } = await generateTypeDef({
    typeDefDir,
    cwd: projectDir,
    declareBindingTarget: true,
  })

  // A `"type": "module"` package's `index.d.ts` is an ESM declaration, and so
  // is an explicit `.d.mts` — but the generated typedef carries nothing a
  // `.d.cts` cannot re-declare, so the WASI declaration derives verbatim.
  // (napi-rs#3531: an unconditional refusal failed every WASI build in a
  // module package, including `--esm` ones.)
  const sourcePath = join(projectDir, 'index.d.ts')
  const destinationPath = join(projectDir, 'pkg.wasi.d.cts')
  for (const esmSourcePath of [sourcePath, join(projectDir, 'index.d.mts')]) {
    t.is(
      prepareWasiBindingTypeDef(
        dts,
        esmSourcePath,
        destinationPath,
        true,
        'module',
      ),
      dts,
    )
  }

  // The threadless flavor still gets its node-global rewrites on the way, and
  // what it emits is valid TypeScript beside the ESM source it came from.
  const threadless = prepareWasiBindingTypeDef(
    dts,
    sourcePath,
    destinationPath,
    false,
    'module',
  )
  const codes = await semanticDiagnosticCodes(join(tmpDir, 'esm-derived'), {
    'index.d.ts': dts,
    'pkg.wasi.d.cts': threadless,
  })
  t.deepEqual(codes['pkg.wasi.d.cts'], [])

  // Only the constructs a CommonJS declaration cannot carry still refuse —
  // each one named in the error, from `.d.ts` and `.d.mts` sources alike.
  const hazards: Array<[what: string, source: string, barrier: string]> = [
    [
      'an `export default` declaration',
      'export declare function sum(a: number): number\nexport default sum\n',
      'an `export default` declaration',
    ],
    [
      'a default class declaration',
      'export default class Sum {}\n',
      'an `export default` declaration',
    ],
    [
      'a default function declaration',
      'export default function sum(a: number): number\n',
      'an `export default` declaration',
    ],
    [
      'a default interface declaration',
      'export default interface Sum { a: number }\n',
      'an `export default` declaration',
    ],
    [
      'a default namespace declaration',
      'export default namespace Sum { const a: number }\n',
      'an `export default` declaration',
    ],
    [
      'a `default` re-export',
      'declare const sum: number\nexport { sum as default }\n',
      'a `default` re-export',
    ],
    [
      'a `default` re-export from a package',
      "export { sum as default } from 'sums'\n",
      'a `default` re-export',
    ],
    [
      'a type-only `default` re-export',
      'type Sum = number\nexport type { Sum as default }\n',
      'a `default` re-export',
    ],
    [
      'a `default` namespace re-export',
      "export * as default from 'sums'\n",
      'a `default` re-export',
    ],
    [
      'a relative import specifier',
      "import { sum } from './sum.js'\nexport declare function f(): typeof sum\n",
      "a relative './sum.js' specifier",
    ],
    [
      'an extensionless relative specifier',
      "import { sum } from './sum'\nexport declare function f(): typeof sum\n",
      "a relative './sum' specifier",
    ],
    [
      'a relative export specifier',
      "export { sum } from './sum.js'\n",
      "a relative './sum.js' specifier",
    ],
    [
      'a relative export-star specifier',
      "export * from './sums.js'\n",
      "a relative './sums.js' specifier",
    ],
    [
      'a relative import type specifier',
      "import type { Sum } from './sum.js'\nexport declare function f(s: Sum): void\n",
      "a relative './sum.js' specifier",
    ],
    [
      'a relative import() type',
      "export declare function f(): import('./sum.js').Sum\n",
      "a relative './sum.js' specifier",
    ],
    [
      'a relative import-equals specifier',
      "import sum = require('./sum.js')\nexport declare function f(): typeof sum\n",
      "a relative './sum.js' specifier",
    ],
    [
      'a relative ambient module specifier',
      "declare module './sum.js' { export const sum: number }\n",
      "a relative './sum.js' specifier",
    ],
    [
      'a relative types reference',
      "/// <reference types='./sum' />\nexport declare const sum: number\n",
      'a relative \'/// <reference types="./sum" />\' directive',
    ],
    [
      'attributes on a runtime statement',
      "import sum from './sum.json' with { type: 'json' }\nexport declare const s: typeof sum\n",
      '`with` attributes on a runtime module statement',
    ],
  ]
  const esmSources: Array<
    [path: string, packageType: 'module' | 'commonjs' | undefined]
  > = [
    [sourcePath, 'module'],
    [join(projectDir, 'index.d.mts'), undefined],
  ]
  for (const [what, source, barrier] of hazards) {
    for (const [esmSourcePath, packageType] of esmSources) {
      const error = t.throws(
        () =>
          prepareWasiBindingTypeDef(
            source,
            esmSourcePath,
            destinationPath,
            true,
            packageType,
          ),
        { instanceOf: Error },
      )
      t.true(
        error?.message.includes(barrier),
        `${what} names the offending construct, got: ${error?.message}`,
      )
    }
  }

  // Everything else a module package can write crosses honestly.
  const honest: Record<string, string> = {
    'bare and node: imports':
      "import { Buffer } from 'buffer'\nimport type { ReadableStream } from 'node:stream/web'\nexport declare function f(b: Buffer, s: ReadableStream): void\n",
    '.mjs specifiers':
      "import { sum } from './sum.mjs'\nexport declare function f(): typeof sum\n",
    '.cjs specifiers':
      "import { sum } from './sum.cjs'\nexport declare function f(): typeof sum\n",
    'an export assignment':
      'declare const binding: { sum(a: number): number }\nexport = binding\n',
    'a declare global block':
      'declare global { namespace Legacy { const v: number } }\nexport {}\n',
    'a bare ambient module':
      "declare module 'legacy' { export const sum: number }\n",
    'a .mjs ambient module':
      "declare module './sum.mjs' { export const sum: number }\n",
    'a default inside an ambient module':
      "declare module 'legacy' { const sum: number\nexport default sum }\n",
    'a type-only import with resolution-mode':
      "import type { Sum } from './sum.js' with { 'resolution-mode': 'import' }\nexport declare function f(s: Sum): void\n",
    'a type-only import pinned to require mode':
      "import type { Sum } from './sum.js' with { 'resolution-mode': 'require' }\nexport declare function f(s: Sum): void\n",
    'a type-only export with resolution-mode':
      "export type { Sum } from './sum.js' with { 'resolution-mode': 'import' }\n",
    'a json specifier':
      "import sum from './sum.json'\nexport declare const s: typeof sum\n",
    'a path reference':
      "/// <reference path='./sum.d.ts' />\nexport declare const sum: number\n",
    'a bare import() type':
      "export declare function f(): import('buffer').Buffer\n",
    'an import() type pinned to import mode':
      "export declare function f(): import('./sum.js', { with: { 'resolution-mode': 'import' } }).Sum\n",
    'a namespace export':
      'export declare namespace Legacy { const sum: number }\n',
  }
  for (const [what, source] of Object.entries(honest)) {
    t.notThrows(
      () =>
        prepareWasiBindingTypeDef(
          source,
          sourcePath,
          destinationPath,
          true,
          'module',
        ),
      what,
    )
  }

  // Nothing is scanned when the source is already CommonJS — a `.d.cts` (or a
  // `.d.ts` in a `commonjs` package) reads the same beside its destination, so
  // every hazard above carries over verbatim.
  for (const [, source] of hazards) {
    for (const [cjsSourcePath, packageType] of [
      [join(projectDir, 'index.d.cts'), 'module'],
      [sourcePath, 'commonjs'],
      [sourcePath, undefined],
    ] as const) {
      t.notThrows(() =>
        prepareWasiBindingTypeDef(
          source,
          cjsSourcePath,
          destinationPath,
          true,
          packageType,
        ),
      )
    }
  }

  // A specifier that can cross still rebases onto the destination directory
  // — including a `declare module` augmentation name, which targets the file
  // it spells out.
  const relocated = prepareWasiBindingTypeDef(
    "/// <reference path='./sum.d.ts' />\ndeclare module './sum.mjs' { export const sum: number }\nexport declare function f(): import('./sum.mjs').Sum\nexport { sum } from './sum.mjs'\n",
    join(projectDir, 'types', 'index.d.mts'),
    destinationPath,
    true,
  )
  t.true(relocated.includes("declare module './types/sum.mjs'"))
  t.true(relocated.includes("import('./types/sum.mjs')"))
  t.true(relocated.includes("from './types/sum.mjs'"))
  t.true(relocated.includes("reference path='./types/sum.d.ts'"))
})

test('a crate without type defs still declares the binding target', async (t) => {
  const { projectDir, typeDefDir } = t.context

  // A crate can register every export from a `#[napi(module_exports)]` hook and
  // emit no `.type` file at all. A loader is still written for it, and that
  // loader still exports `__napiBindingTarget`.
  const { exports, dts, dtsWithTypeImports } = await generateTypeDef({
    typeDefDir,
    cwd: projectDir,
    declareBindingTarget: true,
  })

  t.is(exports.length, 0)
  t.is(bindingTargetDeclarationOf(dts), ROOT_BINDING_TARGET_DECLARATION)
  t.true(dts.startsWith('/* auto-generated by NAPI-RS */'))
  t.is(dtsWithTypeImports, dts)
})

test('a missing type def directory still declares the binding target', async (t) => {
  const { projectDir, typeDefDir } = t.context

  const { exports, dts, dtsWithTypeImports } = await generateTypeDef({
    typeDefDir: join(typeDefDir, 'missing'),
    cwd: projectDir,
    declareBindingTarget: true,
  })

  t.is(exports.length, 0)
  t.is(bindingTargetDeclarationOf(dts), ROOT_BINDING_TARGET_DECLARATION)
  t.true(dts.startsWith('/* auto-generated by NAPI-RS */'))
  t.is(dtsWithTypeImports, dts)
})

test('a build that emits no loader declares nothing without type defs', async (t) => {
  const { projectDir, typeDefDir } = t.context

  const empty = await generateTypeDef({ typeDefDir, cwd: projectDir })
  t.is(empty.dts, '')
  t.is(empty.dtsWithTypeImports, '')

  const missing = await generateTypeDef({
    typeDefDir: join(typeDefDir, 'missing'),
    cwd: projectDir,
  })
  t.is(missing.dts, '')
  t.is(missing.dtsWithTypeImports, '')
})

test('the declaration-only type def honours the header options', async (t) => {
  const { projectDir, typeDefDir } = t.context

  const { dts: headerless } = await generateTypeDef({
    typeDefDir,
    cwd: projectDir,
    declareBindingTarget: true,
    noDtsHeader: true,
  })
  t.false(headerless.includes('/* auto-generated by NAPI-RS */'))
  t.is(bindingTargetDeclarationOf(headerless), ROOT_BINDING_TARGET_DECLARATION)

  const { dts: custom } = await generateTypeDef({
    typeDefDir,
    cwd: projectDir,
    declareBindingTarget: true,
    dtsHeader: '/* custom */\n',
  })
  t.true(custom.startsWith('/* custom */\n'))
  t.is(bindingTargetDeclarationOf(custom), ROOT_BINDING_TARGET_DECLARATION)
})

const countBindingTargetDeclarations = (source: string) =>
  source
    .split('\n')
    .filter((line) =>
      line.startsWith('export declare const __napiBindingTarget'),
    ).length

test('a header that already declares the binding target is not declared twice', async (t) => {
  const { projectDir, typeDefDir } = t.context

  // a project that worked around loaders predating the export by declaring it
  // in its own header; a second declaration beside it is a TS2451 redeclaration
  const headerDeclaration =
    "export declare const __napiBindingTarget: 'native' | 'wasm32-wasi' | 'wasm32-wasip1'"
  const dtsHeader = `/* auto-generated by NAPI-RS */

${headerDeclaration}
`

  await writeFile(
    join(typeDefDir, 'sum.type'),
    '{"kind":"fn","name":"sum","def":"function sum(a: number, b: number): number"}\n',
  )

  const { dts, dtsWithTypeImports, header } = await generateTypeDef({
    typeDefDir,
    cwd: projectDir,
    declareBindingTarget: true,
    dtsHeader,
  })
  t.is(countBindingTargetDeclarations(dts), 1)
  t.is(countBindingTargetDeclarations(dtsWithTypeImports), 1)
  t.is(bindingTargetDeclarationOf(dts), headerDeclaration)
  // the rendered header comes back, so the WASI writer can tell a declaration
  // the header owns from one this build appended
  t.is(header, dtsHeader)

  // the same header with no `.type` files at all: the declaration-only path
  const emptyTypeDefDir = join(projectDir, 'empty-type-defs')
  await mkdir(emptyTypeDefDir, { recursive: true })
  const { dts: declarationOnly } = await generateTypeDef({
    typeDefDir: emptyTypeDefDir,
    cwd: projectDir,
    declareBindingTarget: true,
    dtsHeader,
  })
  t.is(countBindingTargetDeclarations(declarationOnly), 1)

  // every route a header reaches the build through
  const headerFile = 'napi-header.d.ts'
  await writeFile(join(projectDir, headerFile), dtsHeader)
  const { dts: fromFile } = await generateTypeDef({
    typeDefDir,
    cwd: projectDir,
    declareBindingTarget: true,
    dtsHeaderFile: headerFile,
  })
  t.is(countBindingTargetDeclarations(fromFile), 1)

  const { dts: fromConfig } = await generateTypeDef({
    typeDefDir,
    cwd: projectDir,
    declareBindingTarget: true,
    configDtsHeader: dtsHeader,
  })
  t.is(countBindingTargetDeclarations(fromConfig), 1)

  // the WASI flavor file derived from that root declaration keeps the one
  // declaration instead of gaining a second with a conflicting type
  const wasi = ensureBindingTargetDeclaration(
    prepareWasiBindingTypeDef(
      dts,
      join(projectDir, 'index.d.ts'),
      join(projectDir, 'pkg.wasip1.d.cts'),
      false,
    ),
    'wasm32-wasip1',
    dtsHeader,
  )
  t.is(countBindingTargetDeclarations(wasi), 1)
  t.is(bindingTargetDeclarationOf(wasi), headerDeclaration)

  // a header that declares nothing still gains the union
  const { dts: generated, header: defaultHeader } = await generateTypeDef({
    typeDefDir,
    cwd: projectDir,
    declareBindingTarget: true,
  })
  t.is(bindingTargetDeclarationOf(generated), ROOT_BINDING_TARGET_DECLARATION)
  t.is(countBindingTargetDeclarations(generated), 1)
  t.true(defaultHeader.startsWith('/* auto-generated by NAPI-RS */'))

  const { header: headerless } = await generateTypeDef({
    typeDefDir,
    cwd: projectDir,
    declareBindingTarget: true,
    noDtsHeader: true,
  })
  t.is(headerless, '')
})

test('an export-assignment header is left alone without type defs', async (t) => {
  const { tmpDir, projectDir, typeDefDir } = t.context

  // What a package whose header describes the whole module by assignment ships
  // — the form a build without `napi-derive`'s `type-def` feature emits. An
  // export assignment cannot sit beside a named export (TS2309), so the
  // declaration this build would otherwise append has nowhere to go, and the
  // export it describes is unreachable through `export =` anyway. The same
  // rule `ensureBindingTargetDeclaration` applies to the derived WASI file.
  //
  // Kept out of the export-form table below: every row there is generated with
  // a `.type` file, and the generated body is itself a named export, so an
  // `export =` row would carry the header's own TS2309 rather than this
  // branch's — and that table's consumer imports a named export the form has
  // none of.
  const dtsHeader = `declare const binding: { foo(): number }
export = binding
`

  const { exports, dts, dtsWithTypeImports, header } = await generateTypeDef({
    typeDefDir,
    cwd: projectDir,
    declareBindingTarget: true,
    dtsHeader,
  })

  t.is(exports.length, 0)
  t.is(header, dtsHeader)
  t.true(dts.startsWith(dtsHeader))
  t.is(dts.trim(), dtsHeader.trim())
  t.deepEqual(exportedBindingTargetTypes(dts), [])
  t.is(countBindingTargetDeclarations(dts), 0)
  t.is(dtsWithTypeImports, dts)

  const directory = join(tmpDir, 'export-assignment-header')
  const flavor = ensureBindingTargetDeclaration(
    prepareWasiBindingTypeDef(
      dts,
      join(directory, 'index.d.ts'),
      join(directory, 'flavor.d.cts'),
      false,
    ),
    'wasm32-wasip1',
    header,
  )
  t.true(flavor.startsWith(dtsHeader))
  t.deepEqual(exportedBindingTargetTypes(flavor), [])

  // TypeScript's own verdict: what this build wrote is worth exactly what the
  // header alone is worth, which is nothing at all.
  const codes = await semanticDiagnosticCodes(directory, {
    'baseline.d.ts': dtsHeader,
    'index.d.ts': dts,
    'flavor.d.cts': flavor,
  })
  t.deepEqual(codes['baseline.d.ts'], [])
  t.deepEqual(codes['index.d.ts'], [])
  t.deepEqual(codes['flavor.d.cts'], [])
})

test('a stale generated binding target declaration is refreshed, a custom one is preserved', (t) => {
  const preamble = '/* auto-generated by NAPI-RS */\n'

  // what an earlier version of this branch wrote, before `wasm32-wasip1`
  const stale = `${preamble}
/** The artifact this loader loaded. */
export declare const __napiBindingTarget: 'native' | 'wasm32-wasi'

export declare function sum(a: number, b: number): number
`
  const refreshedRoot = ensureBindingTargetDeclaration(stale)
  t.is(
    bindingTargetDeclarationOf(refreshedRoot),
    ROOT_BINDING_TARGET_DECLARATION,
  )
  t.is(countBindingTargetDeclarations(refreshedRoot), 1)
  // the stale block's doc comment is replaced with it, not stranded above it
  t.false(refreshedRoot.includes('The artifact this loader loaded.'))

  const refreshedFlavor = ensureBindingTargetDeclaration(stale, 'wasm32-wasip1')
  t.is(
    bindingTargetDeclarationOf(refreshedFlavor),
    "export declare const __napiBindingTarget: 'wasm32-wasip1'",
  )
  t.is(countBindingTargetDeclarations(refreshedFlavor), 1)

  // a file kept from a build of the other flavor now types this one
  const wrongFlavor = `${preamble}
/** The WASI flavor this loader instantiates. */
export declare const __napiBindingTarget: 'wasm32-wasi'
`
  t.is(
    bindingTargetDeclarationOf(
      ensureBindingTargetDeclaration(wrongFlavor, 'wasm32-wasip1'),
    ),
    "export declare const __napiBindingTarget: 'wasm32-wasip1'",
  )

  // a type this CLI could never have written belongs to whoever wrote it
  const custom = `${preamble}
export declare const __napiBindingTarget: string
`
  t.is(ensureBindingTargetDeclaration(custom, 'wasm32-wasip1'), custom)
  t.is(ensureBindingTargetDeclaration(custom), custom)

  // and neither is a declaration the build's own header owns, even though it
  // is spelled out of the literals this CLI writes
  const headerOwned = `${preamble}
export declare const __napiBindingTarget: 'native' | 'wasm32-wasi' | 'wasm32-wasip1'
`
  t.is(
    ensureBindingTargetDeclaration(headerOwned, 'wasm32-wasip1', headerOwned),
    headerOwned,
  )

  // refreshing is a fixed point
  t.is(
    ensureBindingTargetDeclaration(refreshedFlavor, 'wasm32-wasip1'),
    refreshedFlavor,
  )
  t.is(ensureBindingTargetDeclaration(refreshedRoot), refreshedRoot)
})

const ROOT_BINDING_TARGET_TYPE = "'native' | 'wasm32-wasi' | 'wasm32-wasip1'"

/**
 * The type of every `__napiBindingTarget` a consumer of `source` can import,
 * in source order, read back with `oxc-parser` — a different parser from the
 * one `build.ts` uses, so these assertions cannot agree with the code by
 * sharing its idea of what a declaration is.
 */
const exportedBindingTargetTypes = (source: string) => {
  const { program } = parseSync('index.d.ts', source)
  const types: string[] = []
  for (const node of program.body) {
    if (
      node.type !== 'ExportNamedDeclaration' ||
      node.declaration?.type !== 'VariableDeclaration'
    ) {
      continue
    }
    for (const declaration of node.declaration.declarations) {
      if (
        declaration.id.type !== 'Identifier' ||
        declaration.id.name !== '__napiBindingTarget'
      ) {
        continue
      }
      const annotation = declaration.id.typeAnnotation
      types.push(
        annotation
          ? source.slice(
              annotation.typeAnnotation.start,
              annotation.typeAnnotation.end,
            )
          : '',
      )
    }
  }
  return types
}

test('a header-owned binding target declaration survives the WASI transforms', async (t) => {
  const { projectDir, typeDefDir } = t.context
  await writeFile(
    join(typeDefDir, 'sum.type'),
    '{"kind":"fn","name":"sum","def":"function sum(a: number, b: number): number"}\n',
  )

  // A header that declares the export itself and imports its own types
  // relatively. `--dts types/index.d.ts` puts the derived `.d.cts` in another
  // directory, so `prepareWasiBindingTypeDef` rebases that specifier and the
  // header stops being a literal prefix of the file derived from it — the
  // declaration it owns must still be recognised as its own.
  const rebasedHeader = `/* auto-generated by NAPI-RS */

import type { Thing } from './thing.js'

${ROOT_BINDING_TARGET_DECLARATION}
export declare function useThing(thing: Thing): void
`
  const { dts: rebasedRoot } = await generateTypeDef({
    typeDefDir,
    cwd: projectDir,
    declareBindingTarget: true,
    dtsHeader: rebasedHeader,
  })
  const rebased = ensureBindingTargetDeclaration(
    prepareWasiBindingTypeDef(
      rebasedRoot,
      join(projectDir, 'types', 'index.d.ts'),
      join(projectDir, 'pkg.wasip1.d.cts'),
      false,
    ),
    'wasm32-wasip1',
    rebasedHeader,
  )
  t.true(rebased.includes("from './types/thing.js'"))
  t.deepEqual(exportedBindingTargetTypes(rebased), [ROOT_BINDING_TARGET_TYPE])

  // The threadless flavor drops `node:stream/web` type imports so the DOM
  // globals can take over, which moves the header's declaration just the same.
  const streamHeader = `/* auto-generated by NAPI-RS */

import type { ReadableStream } from 'node:stream/web'

${ROOT_BINDING_TARGET_DECLARATION}
export declare function readAll(stream: ReadableStream): void
`
  const { dts: streamRoot } = await generateTypeDef({
    typeDefDir,
    cwd: projectDir,
    declareBindingTarget: true,
    dtsHeader: streamHeader,
  })
  const threadless = ensureBindingTargetDeclaration(
    prepareWasiBindingTypeDef(
      streamRoot,
      join(projectDir, 'index.d.ts'),
      join(projectDir, 'pkg.wasip1.d.cts'),
      false,
    ),
    'wasm32-wasip1',
    streamHeader,
  )
  t.false(threadless.includes('node:stream/web'))
  t.deepEqual(exportedBindingTargetTypes(threadless), [
    ROOT_BINDING_TARGET_TYPE,
  ])
})

test('only a top-level export declares the binding target', async (t) => {
  const { projectDir, typeDefDir } = t.context
  await writeFile(
    join(typeDefDir, 'sum.type'),
    '{"kind":"fn","name":"sum","def":"function sum(a: number, b: number): number"}\n',
  )

  // A commented-out example of the declaration exports nothing, and a member
  // of a `declare namespace` or `declare module` block is an export of that
  // block, not of the file. Taking any of them for the declaration leaves the
  // generated one unwritten and `import { __napiBindingTarget }` at TS2305.
  const headers = {
    'a commented-out example': `/* auto-generated by NAPI-RS */
/* Example:
${ROOT_BINDING_TARGET_DECLARATION}
*/
`,
    'a nested namespace member': `/* auto-generated by NAPI-RS */
declare namespace Legacy {
  export const __napiBindingTarget: string
}
`,
    'a module augmentation member': `/* auto-generated by NAPI-RS */
declare module 'legacy' {
  export const __napiBindingTarget: string
}
`,
  }

  for (const [what, dtsHeader] of Object.entries(headers)) {
    const { dts } = await generateTypeDef({
      typeDefDir,
      cwd: projectDir,
      declareBindingTarget: true,
      dtsHeader,
    })
    t.deepEqual(
      exportedBindingTargetTypes(dts),
      [ROOT_BINDING_TARGET_TYPE],
      `${what} still owes the root declaration`,
    )

    const wasi = ensureBindingTargetDeclaration(
      prepareWasiBindingTypeDef(
        dts,
        join(projectDir, 'index.d.ts'),
        join(projectDir, 'pkg.wasip1.d.cts'),
        false,
      ),
      'wasm32-wasip1',
      dtsHeader,
    )
    t.deepEqual(
      exportedBindingTargetTypes(wasi),
      ["'wasm32-wasip1'"],
      `${what} still owes the flavor declaration`,
    )
    // whatever the header said is left exactly as it wrote it
    t.true(wasi.startsWith(dtsHeader), what)
  }

  // The refresh is held to the same rule: a commented-out example of a
  // declaration this CLI writes is not a declaration to rewrite.
  const commentedStale = `/* auto-generated by NAPI-RS */

/* an earlier build wrote:
export declare const __napiBindingTarget: 'native' | 'wasm32-wasi'
*/

export declare function sum(a: number, b: number): number
`
  const refreshed = ensureBindingTargetDeclaration(
    commentedStale,
    'wasm32-wasip1',
  )
  t.true(refreshed.startsWith(commentedStale))
  t.deepEqual(exportedBindingTargetTypes(refreshed), ["'wasm32-wasip1'"])
})

/**
 * Syntax errors in a generated declaration file, read back with `oxc-parser`.
 * A refresh splices text into a file the CLI did not write all of, so what it
 * leaves behind has to still parse.
 */
const declarationDiagnostics = (source: string) =>
  parseSync('index.d.ts', source).errors.map((error) => error.message)

test('a multi-declarator binding target statement is never rewritten', async (t) => {
  const { projectDir, typeDefDir } = t.context

  // A statement that declares more names than this one is not one this CLI
  // wrote — it never writes a sibling — and the block a refresh replaces spans
  // them, so narrowing it would drop `keepMe` and hand every consumer of that
  // name a TS2305.
  const preserved = `/* auto-generated by NAPI-RS */

export declare const __napiBindingTarget: 'native', keepMe: number

export declare function sum(a: number, b: number): number
`
  t.is(ensureBindingTargetDeclaration(preserved, 'wasm32-wasip1'), preserved)
  t.is(ensureBindingTargetDeclaration(preserved), preserved)
  // it still counts as declared, so nothing is appended beside it either
  t.deepEqual(exportedBindingTargetTypes(preserved), ["'native'"])

  // A header that declares a sibling whose type carries a relative inline
  // import. `prepareWasiBindingTypeDef` rebases that specifier, so the
  // statement stops reading as the header wrote it — the declaration itself
  // still does, which is what decides ownership.
  await writeFile(
    join(typeDefDir, 'sum.type'),
    '{"kind":"fn","name":"sum","def":"function sum(a: number, b: number): number"}\n',
  )
  const dtsHeader = `/* auto-generated by NAPI-RS */

export declare const __napiBindingTarget: ${ROOT_BINDING_TARGET_TYPE},
  thing: import('./thing.js').Thing
`
  const { dts } = await generateTypeDef({
    typeDefDir,
    cwd: projectDir,
    declareBindingTarget: true,
    dtsHeader,
  })
  const wasi = ensureBindingTargetDeclaration(
    prepareWasiBindingTypeDef(
      dts,
      join(projectDir, 'types', 'index.d.ts'),
      join(projectDir, 'pkg.wasip1.d.cts'),
      false,
    ),
    'wasm32-wasip1',
    dtsHeader,
  )
  t.true(wasi.includes("thing: import('./types/thing.js').Thing"))
  t.deepEqual(exportedBindingTargetTypes(wasi), [ROOT_BINDING_TARGET_TYPE])
  t.deepEqual(declarationDiagnostics(wasi), [])
})

test('a refreshed binding target declaration keeps the statement terminator', (t) => {
  // The replaced span ends past the statement's own `;`, so a replacement that
  // drops it runs whatever followed on the same line into the declaration.
  const sameLine = `/* auto-generated by NAPI-RS */

export declare const __napiBindingTarget: 'native'; export declare function keepMe(): void;
`
  const refreshed = ensureBindingTargetDeclaration(sameLine, 'wasm32-wasip1')
  t.deepEqual(declarationDiagnostics(refreshed), [])
  t.deepEqual(exportedBindingTargetTypes(refreshed), ["'wasm32-wasip1'"])
  t.true(refreshed.includes('export declare function keepMe(): void;'))

  // and a declaration with no doc comment above it keeps its terminator too
  const ownLine = `/* auto-generated by NAPI-RS */

export declare const __napiBindingTarget: 'native';
export declare function keepMe(): void;
`
  const refreshedOwnLine = ensureBindingTargetDeclaration(
    ownLine,
    'wasm32-wasip1',
  )
  t.deepEqual(declarationDiagnostics(refreshedOwnLine), [])
  t.deepEqual(exportedBindingTargetTypes(refreshedOwnLine), ["'wasm32-wasip1'"])
  t.true(
    refreshedOwnLine.includes(
      "/** The WASI flavor this loader instantiates. */\nexport declare const __napiBindingTarget: 'wasm32-wasip1';\n",
    ),
  )
})

test('a header that re-exports the binding target under the name owns it', async (t) => {
  const { projectDir, typeDefDir } = t.context
  await writeFile(
    join(typeDefDir, 'sum.type'),
    '{"kind":"fn","name":"sum","def":"function sum(a: number, b: number): number"}\n',
  )

  // Declaring the name and exporting it are two statements in these headers,
  // so there is no `export declare const` to find — but a consumer imports the
  // name all the same, and a second export of it is a TS2323/TS2484 conflict.
  // Neither form leaves a declaration this build could rewrite, so both are
  // preserved exactly as written.
  const headers = {
    'an aliased re-export': `/* auto-generated by NAPI-RS */

declare const target: ${ROOT_BINDING_TARGET_TYPE}
export { target as __napiBindingTarget }
`,
    'a plain re-export': `/* auto-generated by NAPI-RS */

declare const __napiBindingTarget: ${ROOT_BINDING_TARGET_TYPE}
export { __napiBindingTarget }
`,
  }

  for (const [what, dtsHeader] of Object.entries(headers)) {
    const { dts } = await generateTypeDef({
      typeDefDir,
      cwd: projectDir,
      declareBindingTarget: true,
      dtsHeader,
    })
    t.true(dts.startsWith(dtsHeader), what)
    t.deepEqual(exportedBindingTargetTypes(dts), [], what)
    t.false(dts.includes('export declare const __napiBindingTarget'), what)
    t.deepEqual(declarationDiagnostics(dts), [], what)

    // and the flavor file derived from it gains nothing either
    const wasi = ensureBindingTargetDeclaration(
      prepareWasiBindingTypeDef(
        dts,
        join(projectDir, 'index.d.ts'),
        join(projectDir, 'pkg.wasip1.d.cts'),
        false,
      ),
      'wasm32-wasip1',
      dtsHeader,
    )
    t.false(wasi.includes('export declare const __napiBindingTarget'), what)
    t.deepEqual(declarationDiagnostics(wasi), [], what)
  }
})

test('a commented-out export assignment is not an export assignment', (t) => {
  // A declaration file that really exports by assignment carries no named
  // export, so nothing is declared in it — but documentation showing that form
  // inside a block comment must not make an ordinary file look like one.
  const commented = `/* auto-generated by NAPI-RS */
/*
export = binding
*/

/** The artifact this loader loaded. */
export declare const __napiBindingTarget: ${ROOT_BINDING_TARGET_TYPE}

export declare function sum(a: number, b: number): number
`
  const refreshed = ensureBindingTargetDeclaration(commented, 'wasm32-wasip1')
  t.deepEqual(exportedBindingTargetTypes(refreshed), ["'wasm32-wasip1'"])
  t.true(refreshed.includes('export = binding'))
  t.deepEqual(declarationDiagnostics(refreshed), [])

  // the same comment in a file that declares nothing still owes a declaration
  const undeclared = `/* auto-generated by NAPI-RS */
/*
export = binding
*/

export declare function sum(a: number, b: number): number
`
  t.deepEqual(
    exportedBindingTargetTypes(
      ensureBindingTargetDeclaration(undeclared, 'wasm32-wasip1'),
    ),
    ["'wasm32-wasip1'"],
  )

  // a real top-level export assignment is still left alone
  const exportAssignment = `declare const binding: Record<string, unknown>
export = binding
`
  t.is(
    ensureBindingTargetDeclaration(exportAssignment, 'wasm32-wasip1'),
    exportAssignment,
  )
  // `export default` is the same node with a different flag and is not one
  const exportDefault = `/* auto-generated by NAPI-RS */

declare const binding: Record<string, unknown>
export default binding
`
  t.deepEqual(
    exportedBindingTargetTypes(
      ensureBindingTargetDeclaration(exportDefault, 'wasm32-wasip1'),
    ),
    ["'wasm32-wasip1'"],
  )
})

const SEMANTIC_CHECK_OPTIONS: ts.CompilerOptions = {
  strict: true,
  noEmit: true,
  // `.d.ts` files are the ones under test, and `skipLibCheck` would skip every
  // one of them — including this file. Only the default lib is skipped.
  skipLibCheck: false,
  skipDefaultLibCheck: true,
  target: ts.ScriptTarget.ESNext,
  module: ts.ModuleKind.ESNext,
  moduleResolution: ts.ModuleResolutionKind.Bundler,
}

// One host for every check, so the default lib is read and parsed once instead
// of once per row.
const semanticCheckHost = (() => {
  const host = ts.createCompilerHost(SEMANTIC_CHECK_OPTIONS, true)
  const readSourceFile = host.getSourceFile.bind(host)
  const libraryFiles = new Map<string, ts.SourceFile | undefined>()
  host.getSourceFile = (fileName, ...rest) => {
    if (!fileName.includes('/typescript/lib/')) {
      return readSourceFile(fileName, ...rest)
    }
    if (!libraryFiles.has(fileName)) {
      libraryFiles.set(fileName, readSourceFile(fileName, ...rest))
    }
    return libraryFiles.get(fileName)
  }
  return host
})()

/**
 * The module the re-export rows below import from. It exports the binding
 * target name itself, so `export { __napiBindingTarget } from './other.js'`
 * has something to re-export.
 */
const SEMANTIC_CHECK_SIBLING = `export declare const thing: 'native'
export type Thing = string
export declare const __napiBindingTarget: 'native'
`

/**
 * TypeScript's own verdict on a set of declaration files written side by side,
 * as a list of codes per file. Every conflict an extra `__napiBindingTarget`
 * export causes — TS2300, TS2323, TS2440, TS2567 — is semantic, so
 * `oxc-parser`'s syntax diagnostics cannot see any of them, and so is the
 * TS2693 a consumer gets when the export it imports turns out to be a type.
 */
const semanticDiagnosticCodes = async (
  directory: string,
  files: Record<string, string>,
) => {
  await mkdir(directory, { recursive: true })
  await writeFile(join(directory, 'other.d.ts'), SEMANTIC_CHECK_SIBLING)
  await Promise.all(
    Object.entries(files).map(([name, source]) =>
      writeFile(join(directory, name), source),
    ),
  )
  const program = ts.createProgram({
    rootNames: Object.keys(files).map((name) => join(directory, name)),
    options: SEMANTIC_CHECK_OPTIONS,
    host: semanticCheckHost,
  })

  const diagnostics = ts.getPreEmitDiagnostics(program)
  return Object.fromEntries(
    Object.keys(files).map((name) => [
      name,
      diagnostics
        .filter(
          (diagnostic) =>
            diagnostic.file?.fileName ===
            join(directory, name).replaceAll(win32Sep, '/'),
        )
        .map((diagnostic) => `TS${diagnostic.code}`),
    ]),
  )
}

/**
 * `__napiBindingTarget` with its final `t` written as a unicode escape. A
 * TypeScript identifier may spell any character that way, and the checker
 * resolves it to the same name — a search of the source text does not.
 */
const ESCAPED_BINDING_TARGET = '__napiBindingTarge\\u0074'

/** The same name, spelled plainly. */
const BINDING_TARGET_NAME = '__napiBindingTarget'

/** What makes a header with no export of its own a module. */
const LOCAL_MODULE_MARKER = 'export declare const marker: number'

/** A namespace the rows below alias a member out of. */
const LEGACY_NAMESPACE = `declare namespace Legacy {
  const thing: 'native'
}
`

/**
 * Every shape a `--dts-header` can export `__napiBindingTarget` through, and
 * whether that shape claims the name.
 *
 * `owns: true` leaves no room for a generated `export declare const` beside it
 * — TypeScript rejects the pair — so nothing is appended and the header comes
 * through untouched. `owns: false` is a declaration that lives only in type
 * space: the const merges with it, and suppressing it there would take typed
 * access to a real runtime export away (TS2693 at every value use) while
 * preventing no collision at all.
 *
 * `hasType` rows name a type as well, so the consumer below also uses the
 * import as one.
 */
const BINDING_TARGET_EXPORT_FORMS: Array<{
  label: string
  body: string
  owns: boolean
  hasType?: boolean
  /**
   * What the consumer of the generated files should report. Defaults to the
   * header's own verdict when the header owns the name and to nothing when the
   * declaration is written; a row sets it only where the header alone is not a
   * comparable module.
   */
  consumer?: 'baseline' | 'clean'
}> = [
  {
    label: 'export declare const',
    body: "export declare const __napiBindingTarget: 'native'",
    owns: true,
  },
  {
    label: 'export declare let',
    body: "export declare let __napiBindingTarget: 'native'",
    owns: true,
  },
  {
    label: 'export declare var',
    body: "export declare var __napiBindingTarget: 'native'",
    owns: true,
  },
  {
    label: 'a multi-declarator statement',
    body: "export declare const __napiBindingTarget: 'native', keepMe: number",
    owns: true,
  },
  {
    label: 'export declare function',
    body: 'export declare function __napiBindingTarget(): void',
    owns: true,
  },
  {
    label: 'export declare class',
    body: 'export declare class __napiBindingTarget {}',
    owns: true,
    hasType: true,
  },
  {
    label: 'export declare abstract class',
    body: 'export declare abstract class __napiBindingTarget {}',
    owns: true,
    hasType: true,
  },
  {
    label: 'export declare enum',
    body: 'export declare enum __napiBindingTarget { A }',
    owns: true,
    hasType: true,
  },
  {
    label: 'an instantiated namespace',
    body: 'export declare namespace __napiBindingTarget { const a: number }',
    owns: true,
  },
  {
    label: 'an instantiated module',
    body: 'export declare module __napiBindingTarget { const a: number }',
    owns: true,
  },
  {
    label: 'a namespace instantiated by a nested one',
    body: 'export declare namespace __napiBindingTarget {\n  namespace Inner {\n    const a: number\n  }\n}',
    owns: true,
  },
  {
    label: 'a dotted instantiated namespace',
    body: 'export declare namespace __napiBindingTarget.Inner { const a: number }',
    owns: true,
  },
  // A namespace is instantiated by an aliased member too, which is exactly
  // what a hand-written walk over the body kept missing.
  {
    label: 'a namespace instantiated by an export import',
    body: `${LEGACY_NAMESPACE}export declare namespace __napiBindingTarget {\n  export import thing = Legacy.thing\n}`,
    owns: true,
  },
  {
    label: 'a namespace instantiated by an export clause',
    body: `${LEGACY_NAMESPACE}export declare namespace __napiBindingTarget {\n  export { Legacy }\n}`,
    owns: true,
  },
  {
    label: 'a namespace instantiated by a nested alias',
    body: `${LEGACY_NAMESPACE}export declare namespace __napiBindingTarget {\n  namespace Inner {\n    export import thing = Legacy.thing\n  }\n}`,
    owns: true,
  },
  {
    label: 'export import name =',
    body: "declare namespace Legacy {\n  const thing: 'native'\n}\nexport import __napiBindingTarget = Legacy.thing",
    owns: true,
  },
  {
    label: 'export { local as name }',
    body: "declare const target: 'native'\nexport { target as __napiBindingTarget }",
    owns: true,
  },
  {
    label: 'export { name }',
    body: "declare const __napiBindingTarget: 'native'\nexport { __napiBindingTarget }",
    owns: true,
  },
  {
    label: 'export { local as name } from',
    body: "export { thing as __napiBindingTarget } from './other.js'",
    owns: true,
  },
  {
    label: 'export { name } from',
    body: "export { __napiBindingTarget } from './other.js'",
    owns: true,
  },
  {
    label: 'export type { local as name }',
    body: 'declare type Target = string\nexport type { Target as __napiBindingTarget }',
    owns: true,
  },
  {
    label: 'export type { local as name } from',
    body: "export type { Thing as __napiBindingTarget } from './other.js'",
    owns: true,
  },
  {
    label: 'export * as name from',
    body: "export * as __napiBindingTarget from './other.js'",
    owns: true,
  },
  {
    label: 'export type * as name from',
    body: "export type * as __napiBindingTarget from './other.js'",
    owns: true,
  },
  // type space only: the const merges, and the consumer keeps its value
  {
    label: 'export type',
    body: 'export type __napiBindingTarget = string',
    owns: false,
    hasType: true,
  },
  {
    label: 'export interface',
    body: 'export interface __napiBindingTarget { a: number }',
    owns: false,
    hasType: true,
  },
  {
    label: 'a namespace of interfaces',
    body: 'export declare namespace __napiBindingTarget {\n  interface I {\n    a: number\n  }\n}',
    owns: false,
  },
  {
    label: 'a namespace of type aliases',
    body: 'export declare namespace __napiBindingTarget {\n  type T = string\n}',
    owns: false,
  },
  {
    label: 'an empty namespace',
    body: 'export declare namespace __napiBindingTarget {}',
    owns: false,
  },
  {
    label: 'a namespace whose nested one is type-only',
    body: 'export declare namespace __napiBindingTarget {\n  namespace Inner {\n    interface I {\n      a: number\n    }\n  }\n}',
    owns: false,
  },
  // the control for the three rows above: an alias a namespace keeps to itself
  // instantiates nothing
  {
    label: 'a namespace with an unexported import',
    body: `${LEGACY_NAMESPACE}export declare namespace __napiBindingTarget {\n  import thing = Legacy.thing\n}`,
    owns: false,
  },
  // An escaped spelling is the same name to TypeScript, whatever a text search
  // of the header says.
  {
    label: 'an escaped spelling',
    body: `export declare const ${ESCAPED_BINDING_TARGET}: 'native'`,
    owns: true,
  },
  {
    label: 'an escaped export alias',
    body: `declare const target: 'native'\nexport { target as ${ESCAPED_BINDING_TARGET} }`,
    owns: true,
  },
  {
    label: 'an escaped local binding',
    body: `declare const ${ESCAPED_BINDING_TARGET}: 'native'\n${LOCAL_MODULE_MARKER}`,
    owns: true,
  },
  // A string-literal export name is not an identifier, so it spells the same
  // name through the string escapes too — and a string may be broken across
  // lines with a backslash-newline continuation that no `\u` search finds.
  {
    label: 'a hexadecimal escape in a string export name',
    body: `declare const target: 'native'\nexport { target as "__napiBindingTarg\\x65t" }`,
    owns: true,
  },
  {
    label: 'a string export name continued across lines',
    body: `declare const target: 'native'\nexport { target as "__napiBindingTarge\\\nt" }`,
    owns: true,
  },
  // Not every binding that collides is an export. An ambient declaration file
  // puts most top-level declarations in its export table by itself, but not
  // all of them, and a file that is not a module has no export table at all.
  {
    label: 'a local value binding',
    body: `declare const __napiBindingTarget: 'native'\n${LOCAL_MODULE_MARKER}`,
    owns: true,
  },
  {
    label: 'a local function binding',
    body: `declare function __napiBindingTarget(): void\n${LOCAL_MODULE_MARKER}`,
    owns: true,
  },
  {
    label: 'a local import alias',
    body: `${LEGACY_NAMESPACE}import __napiBindingTarget = Legacy.thing\n${LOCAL_MODULE_MARKER}`,
    owns: true,
  },
  {
    // A header that is not a module at all. Its `declare const` is a global
    // the generated export would redeclare (TS2451, TS2395), so nothing is
    // written — and the generated body then makes the file a module, which by
    // the ambient declaration file rule turns that same `declare const` into
    // the export a consumer reads. So the consumer compiles here where it
    // cannot even import from the header alone (TS2306).
    label: 'a script header claiming the name',
    body: "declare const __napiBindingTarget: 'native'",
    owns: true,
    consumer: 'clean',
  },
  {
    label: 'a local type',
    body: `type __napiBindingTarget = string\n${LOCAL_MODULE_MARKER}`,
    owns: false,
    hasType: true,
  },
  {
    label: 'a local interface',
    body: `interface __napiBindingTarget {\n  a: number\n}\n${LOCAL_MODULE_MARKER}`,
    owns: false,
    hasType: true,
  },
  // The global scope is visible from every file, so a name a header declares
  // into it comes back from a scope lookup while colliding with nothing the
  // file itself adds: an export of the name shadows the global instead of
  // redeclaring it, and a consumer importing the name needs that export
  // written or it gets TS2305.
  {
    label: 'a global augmentation of the name',
    body: 'export {}\ndeclare global {\n  var __napiBindingTarget: string\n}',
    owns: false,
  },
  {
    label: 'a UMD namespace export of the name',
    body: `export as namespace __napiBindingTarget\n${LOCAL_MODULE_MARKER}`,
    owns: false,
  },
  {
    label: 'an export of another name',
    body: "export declare const __napiBindingTargetInfo: 'native'",
    owns: false,
  },
  {
    label: 'export default',
    body: 'declare const binding: Record<string, unknown>\nexport default binding',
    owns: false,
  },
]

test('every top-level export of the binding target name owns it', async (t) => {
  const { tmpDir, projectDir, typeDefDir } = t.context
  await writeFile(
    join(typeDefDir, 'sum.type'),
    '{"kind":"fn","name":"sum","def":"function sum(a: number, b: number): number"}\n',
  )

  let row = 0
  for (const {
    label,
    body,
    owns,
    hasType,
    consumer: expectedConsumer = owns ? 'baseline' : 'clean',
  } of BINDING_TARGET_EXPORT_FORMS) {
    const dtsHeader = `/* auto-generated by NAPI-RS */\n\n${body}\n`
    const { dts } = await generateTypeDef({
      typeDefDir,
      cwd: projectDir,
      declareBindingTarget: true,
      dtsHeader,
    })
    const directory = join(tmpDir, `export-form-${row++}`)
    const flavor = ensureBindingTargetDeclaration(
      prepareWasiBindingTypeDef(
        dts,
        join(directory, 'index.d.ts'),
        join(directory, 'flavor.d.cts'),
        false,
      ),
      'wasm32-wasip1',
      dtsHeader,
    )

    // the header comes through byte for byte, whatever the build appended
    t.true(dts.startsWith(dtsHeader), label)

    // What a package consumer writes: import the name and use it as the value
    // the loader really exports.
    const consumer = (module: string) =>
      `import { __napiBindingTarget } from '${module}'\n` +
      `export const value: string = __napiBindingTarget\n` +
      (hasType ? `export type Named = __napiBindingTarget\n` : '')

    const codes = await semanticDiagnosticCodes(directory, {
      'baseline.d.ts': dtsHeader,
      'baseline-consumer.ts': consumer('./baseline.js'),
      'index.d.ts': dts,
      'index-consumer.ts': consumer('./index.js'),
      'flavor.d.cts': flavor,
      'flavor-consumer.ts': consumer('./flavor.cjs'),
    })

    // TypeScript's verdict on the declaration files: whatever the header
    // itself is worth, the generated root declaration and the flavor
    // declaration derived from it are worth exactly the same — the build
    // introduced no semantic diagnostic. Compared against the header rather
    // than against nothing, because a header may carry one of its own (the
    // deprecated `module` keyword is TS1540).
    t.deepEqual(codes['index.d.ts'], codes['baseline.d.ts'], label)
    t.deepEqual(codes['flavor.d.cts'], codes['baseline.d.ts'], label)

    if (owns) {
      // nothing added: the file exports exactly what the header exported
      t.deepEqual(
        exportedBindingTargetTypes(dts),
        exportedBindingTargetTypes(dtsHeader),
        label,
      )
      t.true(flavor.startsWith(dtsHeader), label)
      t.deepEqual(
        exportedBindingTargetTypes(flavor),
        exportedBindingTargetTypes(dtsHeader),
        label,
      )
    } else {
      // the declaration is written, and a consumer can use it as a value —
      // which is the whole point of writing it
      t.deepEqual(
        exportedBindingTargetTypes(dts),
        [ROOT_BINDING_TARGET_TYPE],
        label,
      )
      t.deepEqual(
        exportedBindingTargetTypes(flavor),
        ["'wasm32-wasip1'"],
        label,
      )
    }

    // What the consumer sees: either exactly what the header alone would give
    // it — including the failure a type-only re-export clause already causes —
    // or nothing at all where the declaration was written for it.
    const expected =
      expectedConsumer === 'baseline' ? codes['baseline-consumer.ts'] : []
    t.deepEqual(codes['index-consumer.ts'], expected, label)
    t.deepEqual(codes['flavor-consumer.ts'], expected, label)
  }
})

test('a header that cannot spell the binding target skips the checker', (t) => {
  // Binding the file is what answers ownership, and almost no header needs it
  // asked: one that contains neither the name nor a backslash anywhere cannot
  // spell it, and the parse alone settles the question. `checked` reports
  // whether that shortcut applied, so this holds it in place by observation
  // rather than by timing anything.
  const scan = (body: string) =>
    scanExportedName(
      `/* auto-generated by NAPI-RS */\n\n${body}\n`,
      BINDING_TARGET_NAME,
    )

  const free = scan('export declare function sum(a: number, b: number): number')
  t.false(free.checked)
  t.false(free.ownsName)

  const literal = scan(`export declare const ${BINDING_TARGET_NAME}: 'native'`)
  t.true(literal.checked)
  t.true(literal.ownsName)

  // the same name written so that no search of the source text finds it
  const escaped = scan(
    `export declare const ${ESCAPED_BINDING_TARGET}: 'native'`,
  )
  t.true(escaped.checked)
  t.true(escaped.ownsName)

  // a string-literal export name spells the same name through the string
  // escapes, which a search for `\u` alone would have walked straight past
  const hexEscaped = scan(
    `declare const target: 'native'\nexport { target as "__napiBindingTarg\\x65t" }`,
  )
  t.true(hexEscaped.checked)
  t.true(hexEscaped.ownsName)

  // and so does one broken across lines with a backslash-newline continuation
  const continued = scan(
    `declare const target: 'native'\nexport { target as "__napiBindingTarge\\\nt" }`,
  )
  t.true(continued.checked)
  t.true(continued.ownsName)

  // any backslash gives up the shortcut, whatever it turns out to spell:
  // whether one could have built the name is exactly the question the parse
  // cannot answer, so it is not guessed at here
  const unrelatedEscape = scan("export declare const nam\\u0065: 'native'")
  t.true(unrelatedEscape.checked)
  t.false(unrelatedEscape.ownsName)

  const unrelatedBackslash = scan("export declare const pattern: '\\\\d+'")
  t.true(unrelatedBackslash.checked)
  t.false(unrelatedBackslash.ownsName)
})

test('a WASI flavor without type defs declares its own binding target', async (t) => {
  const { projectDir, typeDefDir } = t.context

  const { dts } = await generateTypeDef({
    typeDefDir,
    cwd: projectDir,
    declareBindingTarget: true,
  })

  const prepared = prepareWasiBindingTypeDef(
    dts,
    join(projectDir, 'index.d.ts'),
    join(projectDir, 'pkg.wasip1.d.cts'),
    false,
  )
  t.is(
    bindingTargetDeclarationOf(
      ensureBindingTargetDeclaration(prepared, 'wasm32-wasip1'),
    ),
    "export declare const __napiBindingTarget: 'wasm32-wasip1'",
  )
})

test('the binding target declaration follows the loaders a build emits', (t) => {
  // Each row is a build shape, named by what reaches the CLI. `expected` is
  // whether any loader carrying `__napiBindingTarget` is written for it.
  const shapes = [
    {
      name: 'no --platform, a WASI flavor configured but never built',
      rootLoaderCandidate: false,
      hasWasiFallback: true,
      emitsWasmLoader: false,
      exports: ['sum'],
      expected: false,
    },
    {
      name: 'no --platform, no WASI flavor',
      rootLoaderCandidate: false,
      hasWasiFallback: false,
      emitsWasmLoader: false,
      exports: ['sum'],
      expected: false,
    },
    {
      name: '--platform with a WASI flavor configured',
      rootLoaderCandidate: true,
      hasWasiFallback: true,
      emitsWasmLoader: false,
      exports: ['sum'],
      expected: true,
    },
    {
      name: '--platform --no-js-binding',
      rootLoaderCandidate: false,
      hasWasiFallback: true,
      emitsWasmLoader: false,
      exports: ['sum'],
      expected: false,
    },
    {
      name: '--platform with type defs but zero runtime exports',
      rootLoaderCandidate: true,
      hasWasiFallback: false,
      emitsWasmLoader: false,
      exports: [],
      expected: false,
    },
    {
      name: 'no --platform, zero runtime exports',
      rootLoaderCandidate: false,
      hasWasiFallback: true,
      emitsWasmLoader: false,
      exports: [],
      expected: false,
    },
    {
      name: 'a native build over WASI loaders an earlier build left behind',
      rootLoaderCandidate: true,
      hasWasiFallback: true,
      emitsWasmLoader: true,
      exports: ['sum'],
      expected: true,
    },
    {
      name: '--target wasm32-wasip1 without --platform',
      rootLoaderCandidate: false,
      hasWasiFallback: true,
      emitsWasmLoader: true,
      exports: [],
      expected: true,
    },
    {
      name: 'a plain native-only package',
      rootLoaderCandidate: true,
      hasWasiFallback: false,
      emitsWasmLoader: false,
      exports: ['sum'],
      expected: true,
    },
  ] as const

  for (const shape of shapes) {
    const declares = bindingTargetDeclarationPredicate(shape)
    t.is(declares(shape.exports), shape.expected, shape.name)
  }
})

test('the binding target reservation asks the same predicate as the declaration', (t) => {
  // `Builder.generateTypeDef` reserves `__napiBindingTarget` exactly when it
  // declares it, so the reservation inherits these answers. The predicate reads
  // only the *length* of the export list, never the names in it — which is what
  // lets one decision stand for both.
  const claimed = ['__napiBindingTarget']
  const shapes = [
    {
      name: 'a plain `napi build` reserves nothing',
      rootLoaderCandidate: false,
      hasWasiFallback: false,
      emitsWasmLoader: false,
      exports: claimed,
      expected: false,
    },
    {
      name: '`--platform --no-js` reserves nothing',
      rootLoaderCandidate: false,
      hasWasiFallback: true,
      emitsWasmLoader: false,
      exports: claimed,
      expected: false,
    },
    {
      name: '`--platform` writes a root loader, so the name is reserved',
      rootLoaderCandidate: true,
      hasWasiFallback: false,
      emitsWasmLoader: false,
      exports: claimed,
      expected: true,
    },
    {
      name: 'a regenerated WASI loader set reserves the name on its own',
      rootLoaderCandidate: false,
      hasWasiFallback: false,
      emitsWasmLoader: true,
      exports: [],
      expected: true,
    },
  ] as const

  for (const shape of shapes) {
    t.is(
      bindingTargetDeclarationPredicate(shape)(shape.exports),
      shape.expected,
      shape.name,
    )
  }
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

const ASYNC_RUNTIME_HOST_EXPORTS = [
  'getCurrentThreadTaskHostContractVersion',
  'isCurrentThreadHostRegistrationActive',
  'registerCurrentThreadTaskHost',
  'registerTimerHost',
  'reserveCurrentThreadHostRegistration',
  'unregisterCurrentThreadTaskHost',
  'unregisterTimerHost',
]

test('checkAsyncRuntimeHostContract reports the exports a binding is missing', (t) => {
  const { error, warning } = checkAsyncRuntimeHostContract({
    idents: ['plus100', 'registerTimerHost'],
    asyncRuntime: true,
    typeDefAvailable: true,
    packageName: 'missing-host-exports',
  })

  t.is(warning, undefined)
  t.truthy(error)
  t.regex(error!, /missing-host-exports/)
  for (const name of ASYNC_RUNTIME_HOST_EXPORTS) {
    if (name === 'registerTimerHost') {
      t.notRegex(error!, new RegExp(`Missing:[^.]*\\b${name}\\b`))
    } else {
      t.regex(error!, new RegExp(`Missing:[^.]*\\b${name}\\b`))
    }
  }
})

test('checkAsyncRuntimeHostContract warns when the contract is exported but the flag is off', (t) => {
  const { error, warning } = checkAsyncRuntimeHostContract({
    idents: [...ASYNC_RUNTIME_HOST_EXPORTS, 'plus100'],
    asyncRuntime: false,
    typeDefAvailable: true,
    packageName: 'flag-is-off',
  })

  t.is(error, undefined)
  t.truthy(warning)
  t.regex(warning!, /napi\.wasm\.asyncRuntime is not enabled/)
})

test('checkAsyncRuntimeHostContract skips the check without type-def metadata', (t) => {
  const { error, warning } = checkAsyncRuntimeHostContract({
    idents: [],
    asyncRuntime: true,
    typeDefAvailable: false,
    packageName: 'no-type-def',
  })

  t.is(error, undefined)
  t.truthy(warning)
  t.regex(warning!, /type-def/)
  t.regex(warning!, /ERR_NAPI_ASYNC_RUNTIME_BINDING_MISMATCH/)

  t.deepEqual(
    checkAsyncRuntimeHostContract({
      idents: [],
      asyncRuntime: false,
      typeDefAvailable: false,
      packageName: 'no-type-def',
    }),
    {},
  )
})

test('checkAsyncRuntimeHostContract stays silent when the flag matches the exports', (t) => {
  t.deepEqual(
    checkAsyncRuntimeHostContract({
      idents: [...ASYNC_RUNTIME_HOST_EXPORTS, 'plus100'],
      asyncRuntime: true,
      typeDefAvailable: true,
      packageName: 'all-good',
    }),
    {},
  )

  t.deepEqual(
    checkAsyncRuntimeHostContract({
      idents: ['plus100'],
      asyncRuntime: false,
      typeDefAvailable: true,
      packageName: 'all-good',
    }),
    {},
  )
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

test('validateCrossCompileFlags rejects combining two cross-compilation mechanisms', (t) => {
  t.throws(
    () => validateCrossCompileFlags({ useCross: true, crossCompile: true }),
    { message: /`--use-cross`.+`--cross-compile`.+cannot be used together/ },
  )
  t.throws(
    () => validateCrossCompileFlags({ useCross: true, useNapiCross: true }),
    { message: /`--use-cross`.+`--use-napi-cross`.+cannot be used together/ },
  )
  t.throws(
    () => validateCrossCompileFlags({ useNapiCross: true, crossCompile: true }),
    {
      message: /`--use-napi-cross`.+`--cross-compile`.+cannot be used together/,
    },
  )
  t.throws(
    () =>
      validateCrossCompileFlags({
        useCross: true,
        useNapiCross: true,
        crossCompile: true,
      }),
    {
      message:
        /`--use-cross`.+`--use-napi-cross`.+`--cross-compile`.+cannot be used together/,
    },
  )
})

test('validateCrossCompileFlags allows a single cross-compilation mechanism', (t) => {
  t.notThrows(() => validateCrossCompileFlags({}))
  t.notThrows(() => validateCrossCompileFlags({ useCross: true }))
  t.notThrows(() => validateCrossCompileFlags({ crossCompile: true }))
  t.notThrows(() => validateCrossCompileFlags({ useNapiCross: true }))
})

test('validateCrossCompileFlags rejects windows-gnu targets with `--cross-compile`', (t) => {
  const windowsGnuError =
    /`--cross-compile` \(`-x`\) does not support the target x86_64-pc-windows-gnu/
  // `cargo-xwin` is only used on non-Windows hosts, where it silently
  // no-ops for `windows-gnu` targets, so the combination must be rejected.
  const gnuError = t.throws(
    () =>
      validateCrossCompileFlags(
        { crossCompile: true, target: 'x86_64-pc-windows-gnu' },
        'linux',
      ),
    { message: windowsGnuError },
  )
  // `windows-gnu` links with a mingw-w64 GCC toolchain.
  t.regex(gnuError!.message, /x86_64-w64-mingw32-gcc/)
  t.regex(gnuError!.message, /LIBNODE_PATH/)
  t.regex(gnuError!.message, /x86_64-pc-windows-msvc/)
  t.throws(
    () =>
      validateCrossCompileFlags(
        { crossCompile: true, target: 'x86_64-pc-windows-gnu' },
        'darwin',
      ),
    { message: windowsGnuError },
  )
  // `gnullvm`-flavored triples take the same broken `cargo-xwin` route, but
  // link with an LLVM toolchain (llvm-mingw), not the mingw-w64 GCC one.
  const gnullvmError = t.throws(
    () =>
      validateCrossCompileFlags(
        { crossCompile: true, target: 'x86_64-pc-windows-gnullvm' },
        'linux',
      ),
    {
      message:
        /`--cross-compile` \(`-x`\) does not support the target x86_64-pc-windows-gnullvm/,
    },
  )
  t.regex(gnullvmError!.message, /llvm-mingw/)
  t.notRegex(gnullvmError!.message, /mingw32-gcc/)
  t.regex(gnullvmError!.message, /LIBNODE_PATH/)
  t.regex(gnullvmError!.message, /x86_64-pc-windows-msvc/)
  // The target can also come from `CARGO_BUILD_TARGET`; the check is fully
  // synchronous, so the environment is mutated and restored without any
  // interleaving point another concurrently running test could observe.
  const originalCargoBuildTarget = process.env.CARGO_BUILD_TARGET
  try {
    process.env.CARGO_BUILD_TARGET = 'x86_64-pc-windows-gnu'
    t.throws(() => validateCrossCompileFlags({ crossCompile: true }, 'linux'), {
      message: windowsGnuError,
    })
  } finally {
    if (originalCargoBuildTarget === undefined) {
      delete process.env.CARGO_BUILD_TARGET
    } else {
      process.env.CARGO_BUILD_TARGET = originalCargoBuildTarget
    }
  }
})

test('validateCrossCompileFlags allows `--cross-compile` for non windows-gnu targets', (t) => {
  // MSVC targets are exactly what `cargo-xwin` supports.
  for (const target of [
    'x86_64-pc-windows-msvc',
    'aarch64-pc-windows-msvc',
    'i686-pc-windows-msvc',
    'x86_64-unknown-linux-gnu',
    'aarch64-apple-darwin',
  ]) {
    t.notThrows(() =>
      validateCrossCompileFlags({ crossCompile: true, target }, 'linux'),
    )
  }
  // On a Windows host `--cross-compile` never routes through `cargo-xwin`
  // (it falls back to a plain `cargo build`), so windows-gnu stays allowed.
  t.notThrows(() =>
    validateCrossCompileFlags(
      { crossCompile: true, target: 'x86_64-pc-windows-gnu' },
      'win32',
    ),
  )
  // Without `--cross-compile` the target is none of this check's business.
  t.notThrows(() =>
    validateCrossCompileFlags({ target: 'x86_64-pc-windows-gnu' }, 'linux'),
  )
})

test('validateCrossCompileFlags rejects custom target spec files with `--cross-compile`', (t) => {
  // Neither `cargo zigbuild` nor `cargo xwin` can consume a `--target
  // *.json` spec; only a plain `cargo build` can.
  for (const target of ['my-target.json', 'targets/mips64-custom.json']) {
    t.throws(
      () => validateCrossCompileFlags({ crossCompile: true, target }, 'linux'),
      { message: /does not support custom target spec files/ },
    )
    t.throws(
      () => validateCrossCompileFlags({ crossCompile: true, target }, 'win32'),
      { message: /does not support custom target spec files/ },
    )
    // Plain builds take the spec file verbatim.
    t.notThrows(() => validateCrossCompileFlags({ target }, 'linux'))
  }
})

test('validateCrossCompileFlags rejects versioned Windows targets with `--cross-compile`', (t) => {
  // Windows targets never reach `cargo zigbuild` — the only `-x` route that
  // splits the suffix off `--target`: a non-Windows host runs `cargo xwin
  // build`, a Windows host runs plain `cargo build`, and both forward the
  // spelling to Cargo verbatim.
  const versioned =
    /does not support the versioned target x86_64-pc-windows-msvc\.10\.0/
  for (const host of ['linux', 'darwin', 'win32']) {
    t.throws(
      () =>
        validateCrossCompileFlags(
          { crossCompile: true, target: 'x86_64-pc-windows-msvc.10.0' },
          host,
        ),
      { message: versioned },
    )
  }
  // The unversioned MSVC triple stays allowed everywhere.
  for (const host of ['linux', 'darwin', 'win32']) {
    t.notThrows(() =>
      validateCrossCompileFlags(
        { crossCompile: true, target: 'x86_64-pc-windows-msvc' },
        host,
      ),
    )
  }
  // A versioned non-Windows target does reach `cargo zigbuild`, which knows
  // how to split it.
  t.notThrows(() =>
    validateCrossCompileFlags(
      { crossCompile: true, target: 'x86_64-unknown-linux-gnu.2.27' },
      'linux',
    ),
  )
})

test('validateCrossCompileFlags rejects watch mode combined with cross builds', (t) => {
  t.throws(() => validateCrossCompileFlags({ watch: true, useCross: true }), {
    message: /`--watch` cannot be used with `--use-cross`/,
  })
  t.throws(
    () => validateCrossCompileFlags({ watch: true, crossCompile: true }),
    { message: /`--watch` cannot be used with `--cross-compile`/ },
  )
  t.notThrows(() => validateCrossCompileFlags({ watch: true }))
  t.notThrows(() =>
    validateCrossCompileFlags({ watch: true, useNapiCross: true }),
  )
})

test('validateNapiCrossSupport rejects unsupported hosts', (t) => {
  t.throws(
    () =>
      validateNapiCrossSupport('aarch64-unknown-linux-gnu', 'darwin', 'arm64'),
    { message: /`--use-napi-cross` requires a Linux x64 or Linux arm64 host/ },
  )
  t.throws(
    () => validateNapiCrossSupport('aarch64-unknown-linux-gnu', 'win32', 'x64'),
    { message: /`--use-napi-cross` requires a Linux x64 or Linux arm64 host/ },
  )
  t.throws(
    () =>
      validateNapiCrossSupport('aarch64-unknown-linux-gnu', 'linux', 'ia32'),
    { message: /`--use-napi-cross` requires a Linux x64 or Linux arm64 host/ },
  )
  t.notThrows(() =>
    validateNapiCrossSupport('aarch64-unknown-linux-gnu', 'linux', 'x64'),
  )
  t.notThrows(() =>
    validateNapiCrossSupport('x86_64-unknown-linux-gnu', 'linux', 'arm64'),
  )
})

test('validateNapiCrossSupport rejects unsupported target triples', (t) => {
  t.throws(
    () => validateNapiCrossSupport('x86_64-unknown-linux-musl', 'linux', 'x64'),
    {
      message:
        /`--use-napi-cross` does not support the target x86_64-unknown-linux-musl/,
    },
  )
  t.throws(
    () =>
      validateNapiCrossSupport('riscv64gc-unknown-linux-gnu', 'linux', 'arm64'),
    {
      message:
        /`--use-napi-cross` does not support the target riscv64gc-unknown-linux-gnu/,
    },
  )
  for (const triple of [
    'x86_64-unknown-linux-gnu',
    'aarch64-unknown-linux-gnu',
    'armv7-unknown-linux-gnueabihf',
    's390x-unknown-linux-gnu',
    'powerpc64le-unknown-linux-gnu',
  ]) {
    t.notThrows(() => validateNapiCrossSupport(triple, 'linux', 'x64'))
    t.notThrows(() => validateNapiCrossSupport(triple, 'linux', 'arm64'))
  }
})

const napiCrossToolchainPath = posixJoin(
  '/home/user/.napi-rs/cross-toolchain/1.0.0',
  'aarch64-unknown-linux-gnu',
)
const napiCrossDownloadedSysroot = join(
  napiCrossToolchainPath,
  'aarch64-unknown-linux-gnu',
  'sysroot',
)

test('napiCrossToolchainEnvs points the build at the downloaded toolchain', (t) => {
  const envs = napiCrossToolchainEnvs(
    napiCrossToolchainPath,
    'aarch64-unknown-linux-gnu',
    { PATH: '/usr/bin' },
  )

  t.is(
    envs.CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER,
    join(napiCrossToolchainPath, 'bin', 'aarch64-unknown-linux-gnu-gcc'),
  )
  t.is(envs.TARGET_SYSROOT, napiCrossDownloadedSysroot)
  t.is(envs.BINDGEN_EXTRA_CLANG_ARGS, `--sysroot=${napiCrossDownloadedSysroot}`)
  t.is(envs.PATH, `${napiCrossToolchainPath}/bin:/usr/bin`)
  // gcc is the default compiler, so no clang-specific flags are set.
  t.is(envs.TARGET_CFLAGS, undefined)
  t.is(envs.TARGET_CXXFLAGS, undefined)
})

test('napiCrossToolchainEnvs respects a user-provided TARGET_SYSROOT', (t) => {
  const envs = napiCrossToolchainEnvs(
    napiCrossToolchainPath,
    'aarch64-unknown-linux-gnu',
    { PATH: '/usr/bin', TARGET_SYSROOT: '/opt/custom-sysroot' },
  )

  // The user's value wins: it is not overridden...
  t.is(envs.TARGET_SYSROOT, undefined)
  // ...and the derived flags use it.
  t.is(envs.BINDGEN_EXTRA_CLANG_ARGS, '--sysroot=/opt/custom-sysroot')
})

test('napiCrossToolchainEnvs treats an empty TARGET_SYSROOT as unset', (t) => {
  // `setEnvIfNotExists` uses falsy semantics (`!process.env[env]`), so a
  // present-but-empty `TARGET_SYSROOT` still gets the downloaded sysroot
  // written to the build environment — the flags derived from the effective
  // sysroot must follow the same rule instead of producing `--sysroot=`.
  const envs = napiCrossToolchainEnvs(
    napiCrossToolchainPath,
    'aarch64-unknown-linux-gnu',
    { PATH: '/usr/bin', TARGET_SYSROOT: '' },
  )

  t.is(envs.TARGET_SYSROOT, napiCrossDownloadedSysroot)
  t.is(envs.BINDGEN_EXTRA_CLANG_ARGS, `--sysroot=${napiCrossDownloadedSysroot}`)
})

test('napiCrossToolchainEnvs derives clang flags from the effective sysroot', (t) => {
  const envs = napiCrossToolchainEnvs(
    napiCrossToolchainPath,
    'aarch64-unknown-linux-gnu',
    {
      PATH: '/usr/bin',
      // Present-but-empty values must fall back to the downloaded sysroot.
      TARGET_SYSROOT: '',
      TARGET_CC: 'clang',
      TARGET_CXX: 'clang++',
      TARGET_CFLAGS: '-O2',
    },
  )

  t.is(
    envs.TARGET_CFLAGS,
    `--sysroot=${napiCrossDownloadedSysroot} --gcc-toolchain=${napiCrossToolchainPath} -O2`,
  )
  t.is(
    envs.TARGET_CXXFLAGS,
    `--sysroot=${napiCrossDownloadedSysroot} --gcc-toolchain=${napiCrossToolchainPath} `,
  )
})

test('napiCrossToolchainEnvs sets a bare toolchain PATH when the env has none', (t) => {
  const envs = napiCrossToolchainEnvs(
    napiCrossToolchainPath,
    'aarch64-unknown-linux-gnu',
    {},
  )

  // No `:undefined` tail when the provided env has no PATH at all.
  t.is(envs.PATH, `${napiCrossToolchainPath}/bin`)
})

test('napiCrossToolchainEnvs recognizes path-qualified, prefixed and versioned clang', (t) => {
  const clangFlags = `--sysroot=${napiCrossDownloadedSysroot} --gcc-toolchain=${napiCrossToolchainPath} `

  for (const [cc, cxx] of [
    ['/usr/bin/clang', '/opt/llvm/bin/clang++'],
    ['aarch64-linux-gnu-clang', 'aarch64-linux-gnu-clang++'],
    ['clang-18', 'clang++-18'],
  ]) {
    const envs = napiCrossToolchainEnvs(
      napiCrossToolchainPath,
      'aarch64-unknown-linux-gnu',
      { PATH: '/usr/bin', TARGET_CC: cc, TARGET_CXX: cxx },
    )

    t.is(envs.TARGET_CFLAGS, clangFlags, `TARGET_CC=${cc}`)
    t.is(envs.TARGET_CXXFLAGS, clangFlags, `TARGET_CXX=${cxx}`)
  }
})

test('napiCrossToolchainEnvs ignores CC/CXX when the toolchain compiler is effective', (t) => {
  // With TARGET_CC/TARGET_CXX unset, the function itself exports the
  // toolchain gcc/g++ as TARGET_CC/TARGET_CXX — and cc-rs prefers TARGET_CC
  // over CC for cross builds (and CC_<target> over CC for host builds, see
  // the host-build tests below), so a clang in CC/CXX never actually runs.
  // Injecting the clang-only `--gcc-toolchain=` flag here would hard-error
  // the gcc that does run.
  const envs = napiCrossToolchainEnvs(
    napiCrossToolchainPath,
    'aarch64-unknown-linux-gnu',
    { PATH: '/usr/bin', CC: '/usr/bin/clang', CXX: '/opt/llvm/bin/clang++' },
  )

  t.true(envs.TARGET_CC.endsWith('-gcc'))
  t.true(envs.TARGET_CXX.endsWith('-g++'))
  t.is(envs.TARGET_CFLAGS, undefined)
  t.is(envs.TARGET_CXXFLAGS, undefined)
})

test('napiCrossToolchainEnvs treats an empty TARGET_CC as unset for clang detection', (t) => {
  // Falsy semantics: a present-but-empty TARGET_CC still gets the toolchain
  // gcc written to the build environment, so the CC fallback must not
  // resurrect clang detection for a compiler that will not run.
  const envs = napiCrossToolchainEnvs(
    napiCrossToolchainPath,
    'aarch64-unknown-linux-gnu',
    { PATH: '/usr/bin', TARGET_CC: '', CC: '/usr/bin/clang' },
  )

  t.is(
    envs.TARGET_CC,
    join(napiCrossToolchainPath, 'bin', 'aarch64-unknown-linux-gnu-gcc'),
  )
  t.is(envs.TARGET_CFLAGS, undefined)
})

test('napiCrossToolchainEnvs lets a user TARGET_CC=clang win over CC=gcc', (t) => {
  const envs = napiCrossToolchainEnvs(
    napiCrossToolchainPath,
    'aarch64-unknown-linux-gnu',
    { PATH: '/usr/bin', TARGET_CC: 'clang', CC: 'gcc' },
  )

  t.is(
    envs.TARGET_CFLAGS,
    `--sysroot=${napiCrossDownloadedSysroot} --gcc-toolchain=${napiCrossToolchainPath} `,
  )
  // The CXX side is untouched, so it stays on the toolchain g++ without
  // clang flags — each language is detected independently.
  t.is(envs.TARGET_CXXFLAGS, undefined)
})

test('napiCrossToolchainEnvs injects no flags on either side when only CC=clang is set', (t) => {
  // Both languages default to the toolchain gcc/g++; neither effective
  // compiler is clang, so neither flag set is injected.
  const envs = napiCrossToolchainEnvs(
    napiCrossToolchainPath,
    'aarch64-unknown-linux-gnu',
    { PATH: '/usr/bin', CC: 'clang' },
  )

  t.true(envs.TARGET_CC.endsWith('-gcc'))
  t.is(envs.TARGET_CFLAGS, undefined)
  t.is(envs.TARGET_CXXFLAGS, undefined)
})

test('napiCrossToolchainEnvs does not mistake non-clang tools for clang', (t) => {
  for (const [cc, cxx] of [
    ['gcc', 'g++'],
    ['x86_64-unknown-linux-gnu-gcc', 'x86_64-unknown-linux-gnu-g++'],
    // `clang-format` is a clang-family tool but not a compiler.
    ['clang-format', 'clang-format'],
    ['someclangthing', 'someclangthing'],
  ]) {
    const envs = napiCrossToolchainEnvs(
      napiCrossToolchainPath,
      'aarch64-unknown-linux-gnu',
      { PATH: '/usr/bin', TARGET_CC: cc, TARGET_CXX: cxx },
    )

    t.is(envs.TARGET_CFLAGS, undefined, `TARGET_CC=${cc}`)
    t.is(envs.TARGET_CXXFLAGS, undefined, `TARGET_CXX=${cxx}`)
  }
})

test('napiCrossToolchainEnvs detects clang behind cc-rs wrapper and argument forms', (t) => {
  const clangFlags = `--sysroot=${napiCrossDownloadedSysroot} --gcc-toolchain=${napiCrossToolchainPath} `

  // cc-rs parses the env value before executing it (`env_tool`): the value
  // is split on whitespace, a known wrapper prefix (`sccache clang`) runs
  // the second token, and an argument form (`clang -target …`) runs the
  // first token with the rest as arguments — clang runs in both cases.
  for (const [cc, cxx] of [
    ['sccache clang', 'sccache clang++'],
    ['ccache clang-18', 'ccache clang++-18'],
    ['distcc /usr/bin/clang', 'distcc /usr/bin/clang++'],
    [
      'clang -target aarch64-unknown-linux-gnu',
      'clang++ -target aarch64-unknown-linux-gnu',
    ],
    ['/usr/bin/clang --sysroot=/x', '/usr/bin/clang++ --sysroot=/x'],
  ]) {
    const envs = napiCrossToolchainEnvs(
      napiCrossToolchainPath,
      'aarch64-unknown-linux-gnu',
      { PATH: '/usr/bin', TARGET_CC: cc, TARGET_CXX: cxx },
    )

    t.is(envs.TARGET_CFLAGS, clangFlags, `TARGET_CC=${cc}`)
    t.is(envs.TARGET_CXXFLAGS, clangFlags, `TARGET_CXX=${cxx}`)
  }
})

// Writes empty files at `relativePaths` under a fresh temp directory whose
// subdirectories contain spaces, mirroring installs like `/opt/LLVM 18`.
// Returns the temp directory root; removal is registered on `t.teardown`.
const makeCompilerFixture = (
  t: ExecutionContext,
  relativePaths: Array<string>,
): string => {
  const fixtureRoot = mkdtempSync(join(tmpdir(), 'napi-clang-detect-'))
  t.teardown(() => rmSync(fixtureRoot, { recursive: true, force: true }))
  for (const relativePath of relativePaths) {
    const absolutePath = join(fixtureRoot, relativePath)
    mkdirSync(dirname(absolutePath), { recursive: true })
    writeFileSync(absolutePath, '')
  }
  return fixtureRoot
}

test('napiCrossToolchainEnvs matches clang in space-containing paths that exist on disk', (t) => {
  const clangFlags = `--sysroot=${napiCrossDownloadedSysroot} --gcc-toolchain=${napiCrossToolchainPath} `

  // cc-rs's `env_tool` treats the WHOLE env value as the compiler when it
  // exists on the filesystem (`check_exe`) before any whitespace splitting,
  // so `TARGET_CC="<tmp>/LLVM 18/bin/clang"` runs clang — splitting it into
  // `<tmp>/LLVM` + `18/bin/clang` would miss the clang detection entirely.
  const fixtureRoot = makeCompilerFixture(t, [
    'LLVM 18/bin/clang',
    'LLVM 18/bin/clang++-17',
  ])
  const cc = join(fixtureRoot, 'LLVM 18', 'bin', 'clang')
  const cxx = join(fixtureRoot, 'LLVM 18', 'bin', 'clang++-17')
  const envs = napiCrossToolchainEnvs(
    napiCrossToolchainPath,
    'aarch64-unknown-linux-gnu',
    { PATH: '/usr/bin', TARGET_CC: cc, TARGET_CXX: cxx },
  )

  t.is(envs.TARGET_CFLAGS, clangFlags, `TARGET_CC=${cc}`)
  t.is(envs.TARGET_CXXFLAGS, clangFlags, `TARGET_CXX=${cxx}`)
})

test('napiCrossToolchainEnvs does not mistake existing space-containing non-clang paths for clang', (t) => {
  const fixtureRoot = makeCompilerFixture(t, [
    'app dir/bin/gcc',
    'app dir/bin/g++',
    // A clang-family tool that is not a compiler, in a space-containing path.
    'LLVM 18/bin/clang-format',
  ])
  for (const [cc, cxx] of [
    [
      join(fixtureRoot, 'app dir', 'bin', 'gcc'),
      join(fixtureRoot, 'app dir', 'bin', 'g++'),
    ],
    [
      join(fixtureRoot, 'LLVM 18', 'bin', 'clang-format'),
      join(fixtureRoot, 'LLVM 18', 'bin', 'clang-format'),
    ],
  ]) {
    const envs = napiCrossToolchainEnvs(
      napiCrossToolchainPath,
      'aarch64-unknown-linux-gnu',
      { PATH: '/usr/bin', TARGET_CC: cc, TARGET_CXX: cxx },
    )

    t.is(envs.TARGET_CFLAGS, undefined, `TARGET_CC=${cc}`)
    t.is(envs.TARGET_CXXFLAGS, undefined, `TARGET_CXX=${cxx}`)
  }
})

test('napiCrossToolchainEnvs splits space-containing paths that do not exist on disk', (t) => {
  // cc-rs only takes the whole value as a compiler path when it exists on
  // the filesystem; otherwise it splits on whitespace, so this value runs
  // `/nonexistent` with `dir/bin/clang` as an argument — never clang.
  const envs = napiCrossToolchainEnvs(
    napiCrossToolchainPath,
    'aarch64-unknown-linux-gnu',
    {
      PATH: '/usr/bin',
      TARGET_CC: '/nonexistent dir/bin/clang',
      TARGET_CXX: '/nonexistent dir/bin/clang++',
    },
  )

  t.is(envs.TARGET_CFLAGS, undefined)
  t.is(envs.TARGET_CXXFLAGS, undefined)
})

test('napiCrossToolchainEnvs does not mistake gcc with clang-ending arguments for clang', (t) => {
  // The basename of each WHOLE value below is `clang`, but none of them
  // exists as a file, so cc-rs splits on whitespace and runs gcc — clang
  // flags injected here would hard-error the gcc compile.
  for (const [cc, cxx] of [
    ['gcc --sysroot=/opt/clang', 'g++ --sysroot=/opt/clang'],
    ['gcc -B/opt/LLVM 18/bin/clang', 'g++ -B/opt/LLVM 18/bin/clang'],
    ['sccache gcc --sysroot=/opt/clang', 'sccache g++ --sysroot=/opt/clang'],
  ]) {
    const envs = napiCrossToolchainEnvs(
      napiCrossToolchainPath,
      'aarch64-unknown-linux-gnu',
      { PATH: '/usr/bin', TARGET_CC: cc, TARGET_CXX: cxx },
    )

    t.is(envs.TARGET_CFLAGS, undefined, `TARGET_CC=${cc}`)
    t.is(envs.TARGET_CXXFLAGS, undefined, `TARGET_CXX=${cxx}`)
  }
})

test('napiCrossToolchainEnvs does not mistake wrapped or argument-form non-clang for clang', (t) => {
  for (const [cc, cxx] of [
    ['sccache gcc', 'sccache g++'],
    ['ccache gcc', 'ccache g++'],
    ['gcc -B/foo', 'g++ -B/foo'],
    // The compiler token behind the wrapper is still not a compiler.
    ['sccache clang-format', 'sccache clang-format'],
  ]) {
    const envs = napiCrossToolchainEnvs(
      napiCrossToolchainPath,
      'aarch64-unknown-linux-gnu',
      { PATH: '/usr/bin', TARGET_CC: cc, TARGET_CXX: cxx },
    )

    t.is(envs.TARGET_CFLAGS, undefined, `TARGET_CC=${cc}`)
    t.is(envs.TARGET_CXXFLAGS, undefined, `TARGET_CXX=${cxx}`)
  }
})

// #3677: cc-rs reads `TARGET_CC`/`TARGET_CFLAGS` only when HOST != TARGET
// (cc `target_envs`); a build whose target is the rustc host needs the
// target-scoped names `CC_<target_u>`/`CFLAGS_<target_u>` instead.
const napiCrossTarget = 'aarch64-unknown-linux-gnu'
const napiCrossTargetU = 'aarch64_unknown_linux_gnu'
const napiCrossClangFlags = `--sysroot=${napiCrossDownloadedSysroot} --gcc-toolchain=${napiCrossToolchainPath}`
const napiCrossTool = (tool: string) =>
  join(napiCrossToolchainPath, 'bin', `${napiCrossTarget}-${tool}`)
const hostEnvs = (env: NodeJS.ProcessEnv) =>
  napiCrossToolchainEnvs(
    napiCrossToolchainPath,
    napiCrossTarget,
    { PATH: '/usr/bin', ...env },
    napiCrossTarget,
  )
const crossEnvs = (env: NodeJS.ProcessEnv) =>
  napiCrossToolchainEnvs(
    napiCrossToolchainPath,
    napiCrossTarget,
    { PATH: '/usr/bin', ...env },
    'x86_64-unknown-linux-gnu',
  )
// Any target-scoped key (either spelling) other than the cargo linker.
const targetScopedKeys = (envs: Record<string, string>) =>
  Object.keys(envs).filter(
    (key) =>
      /_aarch64[-_]unknown[-_]linux[-_]gnu$/i.test(key) &&
      !key.startsWith('CARGO_TARGET_'),
  )

test('napiCrossToolchainEnvs cross build output is unchanged by a different host triple', (t) => {
  for (const env of [
    {},
    { TARGET_CC: 'clang', TARGET_CXX: 'clang++' },
    { TARGET_CFLAGS: '-DU' },
    { TARGET_SYSROOT: '/opt/custom-sysroot' },
    { TARGET_CC: 'clang', TARGET_CFLAGS: '-DU' },
  ] as NodeJS.ProcessEnv[]) {
    const withoutHost = napiCrossToolchainEnvs(
      napiCrossToolchainPath,
      napiCrossTarget,
      { PATH: '/usr/bin', ...env },
    )
    const withHost = crossEnvs(env)
    t.deepEqual(withHost, withoutHost, JSON.stringify(env))
    t.deepEqual(targetScopedKeys(withHost), [], JSON.stringify(env))
  }
  // Snapshot of the full default cross build output.
  t.deepEqual(crossEnvs({}), {
    CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER: napiCrossTool('gcc'),
    TARGET_SYSROOT: napiCrossDownloadedSysroot,
    TARGET_AR: napiCrossTool('ar'),
    TARGET_RANLIB: napiCrossTool('ranlib'),
    TARGET_READELF: napiCrossTool('readelf'),
    TARGET_C_INCLUDE_PATH: join(
      napiCrossToolchainPath,
      napiCrossTarget,
      'sysroot',
      'usr',
      'include/',
    ),
    TARGET_CC: napiCrossTool('gcc'),
    TARGET_CXX: napiCrossTool('g++'),
    BINDGEN_EXTRA_CLANG_ARGS: `--sysroot=${napiCrossDownloadedSysroot}`,
    PATH: `${napiCrossToolchainPath}/bin:/usr/bin`,
  })
})

test('napiCrossToolchainEnvs host build mirrors the toolchain into target-scoped names', (t) => {
  const envs = hostEnvs({})

  t.is(envs[`CC_${napiCrossTargetU}`], napiCrossTool('gcc'))
  t.is(envs[`CXX_${napiCrossTargetU}`], napiCrossTool('g++'))
  t.is(envs[`AR_${napiCrossTargetU}`], napiCrossTool('ar'))
  t.is(envs[`RANLIB_${napiCrossTargetU}`], napiCrossTool('ranlib'))
  // The cross-build names are still exported...
  t.is(envs.TARGET_CC, napiCrossTool('gcc'))
  t.is(envs.TARGET_SYSROOT, napiCrossDownloadedSysroot)
  t.is(envs.CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER, napiCrossTool('gcc'))
  // ...gcc needs no flags, and nothing else is mirrored.
  t.is(envs.TARGET_CFLAGS, undefined)
  t.is(envs.TARGET_CXXFLAGS, undefined)
  t.deepEqual(targetScopedKeys(envs).sort(), [
    `AR_${napiCrossTargetU}`,
    `CC_${napiCrossTargetU}`,
    `CXX_${napiCrossTargetU}`,
    `RANLIB_${napiCrossTargetU}`,
  ])
})

test('napiCrossToolchainEnvs host build applies a user TARGET_CC=clang with the sysroot flags', (t) => {
  const envs = hostEnvs({ TARGET_CC: 'clang', TARGET_CXX: 'clang++' })

  t.is(envs[`CC_${napiCrossTargetU}`], 'clang')
  t.is(envs[`CXX_${napiCrossTargetU}`], 'clang++')
  // No trailing space, and only in the name cc-rs reads in a host build.
  t.is(envs[`CFLAGS_${napiCrossTargetU}`], napiCrossClangFlags)
  t.is(envs[`CXXFLAGS_${napiCrossTargetU}`], napiCrossClangFlags)
  t.is(envs.TARGET_CFLAGS, undefined)
  t.is(envs.TARGET_CXXFLAGS, undefined)
})

test('napiCrossToolchainEnvs host build keeps a user-set CC_<target> in either spelling', (t) => {
  for (const ccKey of [`CC_${napiCrossTargetU}`, `CC_${napiCrossTarget}`]) {
    const envs = hostEnvs({ [ccKey]: 'clang' })

    // cc-rs reads the user's value first, so napi exports no CC_ name and,
    // as in a cross build, adds no flags to a compiler the user chose
    // there (a user `--sysroot` in it must not be overridden). The other
    // tools are still mirrored.
    t.is(envs[`CC_${napiCrossTargetU}`], undefined, ccKey)
    t.is(envs[`CC_${napiCrossTarget}`], undefined, ccKey)
    t.is(envs[`CFLAGS_${napiCrossTargetU}`], undefined, ccKey)
    t.is(envs[`CXX_${napiCrossTargetU}`], napiCrossTool('g++'), ccKey)
    t.is(envs[`CXXFLAGS_${napiCrossTargetU}`], undefined, ccKey)
  }
})

test('napiCrossToolchainEnvs host build folds user flags into one name without repeats', (t) => {
  // (a) TARGET_CFLAGS with gcc: cc-rs ignores TARGET_CFLAGS in a host build,
  // so it is carried over into CFLAGS_<target_u>.
  t.is(hostEnvs({ TARGET_CFLAGS: '-DU' })[`CFLAGS_${napiCrossTargetU}`], '-DU')
  t.is(hostEnvs({ TARGET_CFLAGS: '-DU' }).TARGET_CFLAGS, undefined)

  // (b) User CFLAGS_<target_u> with clang: replaced by a superset.
  const b = hostEnvs({
    TARGET_CC: 'clang',
    [`CFLAGS_${napiCrossTargetU}`]: '-DV',
  })
  t.is(b[`CFLAGS_${napiCrossTargetU}`], `${napiCrossClangFlags} -DV`)

  // (c) User dash-form CFLAGS_<target> with clang: napi writes the dash
  // name (read first by cc <= 1.2.14) and leaves the underscore one alone.
  const c = hostEnvs({
    TARGET_CC: 'clang',
    [`CFLAGS_${napiCrossTarget}`]: '-DW',
  })
  t.is(c[`CFLAGS_${napiCrossTarget}`], `${napiCrossClangFlags} -DW`)
  t.is(c[`CFLAGS_${napiCrossTargetU}`], undefined)

  // All of it together: each user flag appears exactly once.
  const all = hostEnvs({
    TARGET_CC: 'clang',
    TARGET_CFLAGS: '-DU',
    [`CFLAGS_${napiCrossTargetU}`]: '-DV',
  })
  t.is(all[`CFLAGS_${napiCrossTargetU}`], `${napiCrossClangFlags} -DU -DV`)
  t.is(all.TARGET_CFLAGS, undefined)

  // (d) The same for CXXFLAGS, detected per language.
  const d = hostEnvs({
    TARGET_CXX: 'clang++',
    TARGET_CXXFLAGS: '-DX',
    [`CXXFLAGS_${napiCrossTarget}`]: '-DY',
    TARGET_CFLAGS: '-DU',
  })
  t.is(d[`CXXFLAGS_${napiCrossTarget}`], `${napiCrossClangFlags} -DX -DY`)
  t.is(d[`CXXFLAGS_${napiCrossTargetU}`], undefined)
  // CC stays on the toolchain gcc: no clang flags on the C side.
  t.is(d[`CFLAGS_${napiCrossTargetU}`], '-DU')
})

test('napiCrossToolchainEnvs host build lets the toolchain beat HOST_CC and plain CC', (t) => {
  for (const env of [
    { CC: 'clang', CXX: 'clang++' },
    { HOST_CC: 'clang', HOST_CXX: 'clang++' },
    // An empty underscore-spelling value counts as unset and is replaced.
    { [`CC_${napiCrossTargetU}`]: '', [`CXX_${napiCrossTargetU}`]: '' },
  ] as NodeJS.ProcessEnv[]) {
    const envs = hostEnvs(env)
    t.is(
      envs[`CC_${napiCrossTargetU}`],
      napiCrossTool('gcc'),
      JSON.stringify(env),
    )
    t.is(
      envs[`CXX_${napiCrossTargetU}`],
      napiCrossTool('g++'),
      JSON.stringify(env),
    )
    t.is(envs[`CFLAGS_${napiCrossTargetU}`], undefined, JSON.stringify(env))
    t.is(envs[`CXXFLAGS_${napiCrossTargetU}`], undefined, JSON.stringify(env))
  }

  // A user AR/RANLIB in either spelling only skips that one tool.
  const envs = hostEnvs({
    [`AR_${napiCrossTargetU}`]: '/usr/bin/ar',
    [`RANLIB_${napiCrossTarget}`]: '/usr/bin/ranlib',
  })
  t.is(envs[`AR_${napiCrossTargetU}`], undefined)
  t.is(envs[`RANLIB_${napiCrossTargetU}`], undefined)
  t.is(envs[`RANLIB_${napiCrossTarget}`], undefined)
  t.is(envs[`CC_${napiCrossTargetU}`], napiCrossTool('gcc'))
})

test('napiCrossToolchainEnvs host build replaces an empty dash-spelling tool in place', (t) => {
  // cc-rs stops at the first spelling that is SET, even when empty, and
  // then runs its default `cc`. So napi must write the dash spelling itself;
  // writing only the underscore spelling would leave #3677 unfixed.
  const envs = hostEnvs({ [`CC_${napiCrossTarget}`]: '' })
  t.is(envs[`CC_${napiCrossTarget}`], napiCrossTool('gcc'))
  t.is(envs[`CC_${napiCrossTargetU}`], undefined)
  t.is(envs[`CFLAGS_${napiCrossTargetU}`], undefined)

  // A user TARGET_CC=clang goes into the dash spelling, with the clang
  // flags, so host gcc never sees `--gcc-toolchain=`.
  const clang = hostEnvs({
    [`CC_${napiCrossTarget}`]: '',
    TARGET_CC: 'clang',
  })
  t.is(clang[`CC_${napiCrossTarget}`], 'clang')
  t.is(clang[`CFLAGS_${napiCrossTargetU}`], napiCrossClangFlags)

  // An empty dash spelling over a user underscore value: cc-rs would read
  // the empty one, so napi copies the user's underscore choice over it.
  const both = hostEnvs({
    [`CC_${napiCrossTarget}`]: ' ',
    [`CC_${napiCrossTargetU}`]: 'clang',
  })
  t.is(both[`CC_${napiCrossTarget}`], 'clang')
  t.is(both[`CC_${napiCrossTargetU}`], undefined)
  // It is still the user's own compiler, so no napi flags.
  t.is(both[`CFLAGS_${napiCrossTargetU}`], undefined)
})

test('napiCrossToolchainEnvs host build writes flags into an empty dash-spelling name', (t) => {
  // cc <= 1.2.14 reads only the first FLAGS spelling that is set, even
  // when empty, so the sysroot flags must land in the dash spelling.
  const envs = hostEnvs({
    TARGET_CC: 'clang',
    [`CFLAGS_${napiCrossTarget}`]: '',
    [`CFLAGS_${napiCrossTargetU}`]: '-DU',
  })
  t.is(envs[`CFLAGS_${napiCrossTarget}`], napiCrossClangFlags)
  // The user's underscore value stays as it is (cc >= 1.2.15 adds it).
  t.is(envs[`CFLAGS_${napiCrossTargetU}`], undefined)
})

test('napiCrossToolchainEnvs cross build ignores target-scoped compiler names', (t) => {
  // The cross build output must not change: the clang check reads
  // TARGET_CC only, so a user clang in CC_<target> (which may carry its own
  // `--sysroot`) gets no napi flags, in either spelling, even when empty.
  for (const scoped of [
    { [`CC_${napiCrossTargetU}`]: 'clang --sysroot=/custom' },
    { [`CC_${napiCrossTarget}`]: 'clang' },
    { [`CC_${napiCrossTarget}`]: '', [`CC_${napiCrossTargetU}`]: 'clang' },
    { [`CXX_${napiCrossTargetU}`]: 'clang++' },
  ] as NodeJS.ProcessEnv[]) {
    for (const base of [{}, { TARGET_CC: 'clang' }] as NodeJS.ProcessEnv[]) {
      const envs = crossEnvs({ ...base, ...scoped })
      t.deepEqual(envs, crossEnvs(base), JSON.stringify({ base, scoped }))
      t.deepEqual(targetScopedKeys(envs), [], JSON.stringify(scoped))
    }
  }
})

test('napiCrossToolchainEnvs host build keeps the user flags on every cc version', (t) => {
  // HOST_CFLAGS is the name cc < 1.2.15 reads first when no target-scoped
  // flags are set, so napi's flags join it instead of hiding it.
  const host = hostEnvs({ TARGET_CC: 'clang', HOST_CFLAGS: '-DREQUIRED=1' })
  t.is(host.HOST_CFLAGS, `${napiCrossClangFlags} -DREQUIRED=1`)
  t.is(host[`CFLAGS_${napiCrossTargetU}`], undefined)

  // A target-scoped name the user set comes before HOST_CFLAGS.
  const scoped = hostEnvs({
    TARGET_CC: 'clang',
    HOST_CFLAGS: '-DH',
    [`CFLAGS_${napiCrossTargetU}`]: '-DV',
  })
  t.is(scoped[`CFLAGS_${napiCrossTargetU}`], `${napiCrossClangFlags} -DV`)
  t.is(scoped.HOST_CFLAGS, undefined)

  // Plain CFLAGS is never written: other tools read it too.
  const plain = hostEnvs({ TARGET_CXX: 'clang++', CXXFLAGS: '-DP' })
  t.is(plain[`CXXFLAGS_${napiCrossTargetU}`], napiCrossClangFlags)
  t.is(plain.CXXFLAGS, undefined)
})

test('napiCrossToolchainEnvs host build uses the cargo triple for keys and the alias for tools', (t) => {
  const s390x = 's390x-unknown-linux-gnu'
  const s390xPath = posixJoin(
    '/home/user/.napi-rs/cross-toolchain/1.0.0',
    s390x,
  )
  const envs = napiCrossToolchainEnvs(
    s390xPath,
    s390x,
    { PATH: '/usr/bin' },
    s390x,
  )

  t.is(
    envs.CC_s390x_unknown_linux_gnu,
    join(s390xPath, 'bin', 's390x-ibm-linux-gnu-gcc'),
  )
  t.true(envs.AR_s390x_unknown_linux_gnu.endsWith('s390x-ibm-linux-gnu-ar'))
})

test('resolveNapiCrossHostTriple returns the rustc host triple', (t) => {
  t.is(
    resolveNapiCrossHostTriple('/project', {}, (cwd) => {
      t.is(cwd, '/project')
      return 'aarch64-unknown-linux-gnu'
    }),
    'aarch64-unknown-linux-gnu',
  )
  // The real probe agrees with the target the CLI defaults to.
  t.is(
    resolveNapiCrossHostTriple(process.cwd()),
    getSystemDefaultTarget().triple,
  )
})

test('resolveNapiCrossHostTriple runs $RUSTC from the project directory like Cargo', async (t) => {
  if (process.platform === 'win32') {
    t.pass('uses a POSIX shell script as the fake rustc')
    return
  }
  // Cargo is spawned with `cwd: options.cwd`, so a relative RUSTC resolves
  // there. The probe must find the same compiler, or a host build is
  // mistaken for a cross build and #3677 comes back.
  const { projectDir } = t.context
  await mkdir(join(projectDir, 'tools'), { recursive: true })
  const fakeRustc = join(projectDir, 'tools', 'rustc')
  await writeFile(
    fakeRustc,
    '#!/bin/sh\necho "rustc 1.0.0"\necho "host: fake-host-triple"\n',
    { mode: 0o755 },
  )
  t.is(
    resolveNapiCrossHostTriple(projectDir, {
      ...process.env,
      RUSTC: 'tools/rustc',
    }),
    'fake-host-triple',
  )
})

test('resolveNapiCrossHostTriple falls back to a cross build when rustc fails', (t) => {
  // A cross build must not start failing because `rustc` is not on PATH:
  // `undefined` makes napiCrossToolchainEnvs export what it did before.
  t.is(
    resolveNapiCrossHostTriple('/project', {}, () => {
      throw new Error('spawnSync rustc ENOENT')
    }),
    undefined,
  )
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

async function createEmnapiLibDir(root: string, dirNames: string[]) {
  const emnapiLibDir = join(root, 'emnapi', 'lib')
  for (const dirName of dirNames) {
    await mkdir(join(emnapiLibDir, dirName), { recursive: true })
  }
  return emnapiLibDir
}

async function createWasiSdkDir(root: string, version: string) {
  const wasiSdkPath = join(root, `wasi-sdk-${version}`)
  await mkdir(wasiSdkPath, { recursive: true })
  await writeFile(join(wasiSdkPath, 'VERSION'), `${version}\n`)
  return wasiSdkPath
}

async function createWasiLibcArchive(
  projectDir: string,
  abi: 'legacy' | 'new',
) {
  const libcPath = join(projectDir, `libc-${abi}.a`)
  // Only the archive member names matter: wasi-libc moved the futex helpers
  // into `futex.c` when it dropped the `int op` parameter, and kept `__wait.c`
  // for other symbols.
  const members =
    abi === 'new'
      ? ['__wait.c.obj', 'futex.c.obj']
      : ['__wait.c.obj', '__wasilibc_busywait.c.obj']
  await writeFile(libcPath, `!<arch>\n${members.join('\n')}\n`)
  return libcPath
}

test('selects the wasi-sdk 34 emnapi archives for wasi-sdk >= 34', async (t) => {
  const { projectDir } = t.context
  const emnapiLibDir = await createEmnapiLibDir(projectDir, [
    'wasm32-wasip1',
    'wasm32-wasip1-threads',
    EMNAPI_WASI_SDK_34_LINK_DIR,
  ])
  const wasiSdkPath = await createWasiSdkDir(projectDir, '34.0')

  t.deepEqual(
    selectEmnapiLinkDir(
      emnapiLibDir,
      'wasm32-wasip1-threads',
      true,
      wasiSdkPath,
    ),
    {
      linkDirName: EMNAPI_WASI_SDK_34_LINK_DIR,
      wasiSdkMajor: 34,
      needsWasiSdk34: true,
    },
  )
})

test('keeps the legacy emnapi archives for wasi-sdk <= 33', async (t) => {
  const { projectDir } = t.context
  const emnapiLibDir = await createEmnapiLibDir(projectDir, [
    'wasm32-wasip1-threads',
    EMNAPI_WASI_SDK_34_LINK_DIR,
  ])
  const wasiSdkPath = await createWasiSdkDir(projectDir, '33.0')

  t.deepEqual(
    selectEmnapiLinkDir(
      emnapiLibDir,
      'wasm32-wasip1-threads',
      true,
      wasiSdkPath,
    ),
    {
      linkDirName: 'wasm32-wasip1-threads',
      wasiSdkMajor: 33,
      needsWasiSdk34: false,
    },
  )
})

test('keeps the legacy emnapi archives when the wasi-libc ABI is unknown', async (t) => {
  const { projectDir } = t.context
  const emnapiLibDir = await createEmnapiLibDir(projectDir, [
    'wasm32-wasip1-threads',
    EMNAPI_WASI_SDK_34_LINK_DIR,
  ])

  t.deepEqual(
    // `null` stands in for a Rust sysroot that cannot be probed.
    selectEmnapiLinkDir(
      emnapiLibDir,
      'wasm32-wasip1-threads',
      true,
      undefined,
      { rustWasiLibc: null },
    ),
    {
      linkDirName: 'wasm32-wasip1-threads',
      wasiSdkMajor: null,
      needsWasiSdk34: false,
    },
  )
})

test('keeps the legacy emnapi archives for a pre wasi-sdk 34 Rust toolchain', async (t) => {
  const { projectDir } = t.context
  const emnapiLibDir = await createEmnapiLibDir(projectDir, [
    'wasm32-wasip1-threads',
    EMNAPI_WASI_SDK_34_LINK_DIR,
  ])
  const rustWasiLibc = await createWasiLibcArchive(projectDir, 'legacy')

  t.deepEqual(
    selectEmnapiLinkDir(
      emnapiLibDir,
      'wasm32-wasip1-threads',
      true,
      undefined,
      { rustWasiLibc },
    ),
    {
      linkDirName: 'wasm32-wasip1-threads',
      wasiSdkMajor: null,
      needsWasiSdk34: false,
    },
  )
})

test('selects the wasi-sdk 34 archives for a Rust toolchain that bundles the new wasi-libc', async (t) => {
  const { projectDir } = t.context
  const emnapiLibDir = await createEmnapiLibDir(projectDir, [
    'wasm32-wasip1-threads',
    EMNAPI_WASI_SDK_34_LINK_DIR,
  ])
  const rustWasiLibc = await createWasiLibcArchive(projectDir, 'new')

  t.deepEqual(
    // No wasi-sdk is configured: cargo links Rust's bundled wasi-libc, and
    // Rust picked up wasi-sdk 34 in rust-lang/rust#161773.
    selectEmnapiLinkDir(
      emnapiLibDir,
      'wasm32-wasip1-threads',
      true,
      undefined,
      { rustWasiLibc },
    ),
    {
      linkDirName: EMNAPI_WASI_SDK_34_LINK_DIR,
      wasiSdkMajor: null,
      needsWasiSdk34: true,
    },
  )
})

test('never selects the wasi-sdk 34 archives for the threadless target', async (t) => {
  const { projectDir } = t.context
  const emnapiLibDir = await createEmnapiLibDir(projectDir, [
    'wasm32-wasip1',
    EMNAPI_WASI_SDK_34_LINK_DIR,
  ])
  const wasiSdkPath = await createWasiSdkDir(projectDir, '34.0')

  t.deepEqual(
    selectEmnapiLinkDir(emnapiLibDir, 'wasm32-wasip1', false, wasiSdkPath),
    {
      linkDirName: 'wasm32-wasip1',
      wasiSdkMajor: 34,
      needsWasiSdk34: false,
    },
  )
})

test('falls back to the legacy archives when emnapi has no wasi-sdk 34 directory', async (t) => {
  const { projectDir } = t.context
  const emnapiLibDir = await createEmnapiLibDir(projectDir, [
    'wasm32-wasip1-threads',
  ])
  const wasiSdkPath = await createWasiSdkDir(projectDir, '34.0')

  t.deepEqual(
    selectEmnapiLinkDir(
      emnapiLibDir,
      'wasm32-wasip1-threads',
      true,
      wasiSdkPath,
    ),
    {
      linkDirName: 'wasm32-wasip1-threads',
      wasiSdkMajor: 34,
      needsWasiSdk34: true,
    },
  )
})

test('resolveWasmMemory keeps the template defaults when nothing is configured', (t) => {
  t.deepEqual(resolveWasmMemory(undefined, true), {
    initialMemory: undefined,
    maximumMemory: undefined,
  })
  t.deepEqual(resolveWasmMemory({}, false), {
    initialMemory: undefined,
    maximumMemory: undefined,
  })
})

test('resolveWasmMemory applies initialMemory to both flavors without the threadless key', (t) => {
  const wasm = { initialMemory: 16384, maximumMemory: 65536 }
  t.deepEqual(resolveWasmMemory(wasm, true), {
    initialMemory: 16384,
    maximumMemory: 65536,
  })
  t.deepEqual(resolveWasmMemory(wasm, false), {
    initialMemory: 16384,
    maximumMemory: 65536,
  })
})

test('resolveWasmMemory gives the threadless flavor its own floor', (t) => {
  const wasm = { initialMemory: 16384, threadlessInitialMemory: 1027 }
  t.is(resolveWasmMemory(wasm, true).initialMemory, 16384)
  t.is(resolveWasmMemory(wasm, false).initialMemory, 1027)
  // the threadless key alone leaves the threaded loader on its template default
  t.is(
    resolveWasmMemory({ threadlessInitialMemory: 1027 }, true).initialMemory,
    undefined,
  )
})

test('resolveEmscriptenMemoryBytes takes the threadless initial memory', (t) => {
  t.deepEqual(resolveEmscriptenMemoryBytes(undefined), {
    initialMemory: undefined,
    maximumMemory: undefined,
  })
  // the threaded size is only the fallback
  t.deepEqual(resolveEmscriptenMemoryBytes({ initialMemory: 16384 }), {
    initialMemory: 16384 * 65536,
    maximumMemory: undefined,
  })
  t.deepEqual(
    resolveEmscriptenMemoryBytes({
      initialMemory: 16384,
      threadlessInitialMemory: 128,
      maximumMemory: 65536,
    }),
    { initialMemory: 128 * 65536, maximumMemory: 65536 * 65536 },
  )
  t.throws(
    () =>
      resolveEmscriptenMemoryBytes({
        threadlessInitialMemory: 2048,
        maximumMemory: 1024,
      }),
    {
      message:
        'napi.wasm.threadlessInitialMemory (2048 pages) must not exceed napi.wasm.maximumMemory (1024 pages)',
    },
  )
})

test('resolveWasmMemory rejects an initial memory above the maximum', (t) => {
  t.throws(
    () =>
      resolveWasmMemory(
        {
          initialMemory: 4000,
          threadlessInitialMemory: 2048,
          maximumMemory: 1024,
        },
        false,
      ),
    {
      message:
        'napi.wasm.initialMemory (4000 pages) must not exceed napi.wasm.maximumMemory (1024 pages)',
    },
  )
  t.throws(
    () =>
      resolveWasmMemory(
        { threadlessInitialMemory: 2048, maximumMemory: 1024 },
        false,
      ),
    {
      message:
        'napi.wasm.threadlessInitialMemory (2048 pages) must not exceed napi.wasm.maximumMemory (1024 pages)',
    },
  )
  // no maximumMemory => the implicit memory32 ceiling still applies
  t.throws(() => resolveWasmMemory({ threadlessInitialMemory: 65537 }, false), {
    message: /between 1 and 65536 pages/,
  })
})

test('resolveWasmMemory rejects non-page values', (t) => {
  for (const value of [0, -1, 1.5, Number.NaN, 65537]) {
    t.throws(
      () => resolveWasmMemory({ threadlessInitialMemory: value }, false),
      {
        message:
          /napi\.wasm\.threadlessInitialMemory must be an integer between 1 and 65536 pages/,
      },
    )
  }
  t.throws(() => resolveWasmMemory({ maximumMemory: 65537 }, true), {
    message:
      /napi\.wasm\.maximumMemory must be an integer between 1 and 65536 pages/,
  })
})

test('resolveWasmStackSize leaves defaults untouched when unset or empty env', (t) => {
  t.deepEqual(resolveWasmStackSize(undefined, true), {
    stackSizeBytes: undefined,
    source: undefined,
  })
  t.deepEqual(resolveWasmStackSize({}, false, ''), {
    stackSizeBytes: undefined,
    source: undefined,
  })
  // Empty string env falls back to napi.wasm.stackSizeBytes
  t.deepEqual(resolveWasmStackSize({ stackSizeBytes: 1048576 }, false, ''), {
    stackSizeBytes: 1048576,
    source: 'napi.wasm.stackSizeBytes',
  })
})

test('resolveWasmStackSize prioritizes non-empty env over config while still validating config', (t) => {
  t.deepEqual(
    resolveWasmStackSize({ stackSizeBytes: 1048576 }, true, '2097152'),
    {
      stackSizeBytes: 2097152,
      source: 'NAPI_WASI_STACK_SIZE',
    },
  )
  // Invalid config must still fail even when a valid env var is set
  t.throws(
    () => resolveWasmStackSize({ stackSizeBytes: 15 }, true, '1048576'),
    {
      message: /napi\.wasm\.stackSizeBytes/,
    },
  )
})

test('resolveWasmStackSize rejects invalid config and env values', (t) => {
  for (const value of [0, -16, 15, 1.5, Number.NaN, 4294967296]) {
    t.throws(() => resolveWasmStackSize({ stackSizeBytes: value }, false), {
      message: /napi\.wasm\.stackSizeBytes/,
    })
  }
  for (const envValue of [
    '0',
    '-16',
    '15',
    '1.5',
    '4294967296',
    '+16',
    ' 16',
    '16 ',
    'abc',
  ]) {
    t.throws(() => resolveWasmStackSize({}, false, envValue), {
      message: /NAPI_WASI_STACK_SIZE/,
    })
  }
})

test('resolveWasmStackSize cross-checks maximumMemory and initial memory floors', (t) => {
  // stackSizeBytes must be strictly smaller than maximumMemory * 65536
  t.throws(
    () =>
      resolveWasmStackSize(
        { maximumMemory: 16, stackSizeBytes: 16 * 65536 },
        false,
      ),
    {
      message:
        /napi\.wasm\.stackSizeBytes \(1048576 bytes\) must be smaller than napi\.wasm\.maximumMemory \(16 pages = 1048576 bytes\)/,
    },
  )
  t.notThrows(() =>
    resolveWasmStackSize(
      { maximumMemory: 16, stackSizeBytes: 16 * 65536 - 16 },
      false,
    ),
  )
  t.throws(
    () => resolveWasmStackSize({ maximumMemory: 16 }, true, String(16 * 65536)),
    {
      message:
        /NAPI_WASI_STACK_SIZE \(1048576 bytes\) must be smaller than napi\.wasm\.maximumMemory \(16 pages = 1048576 bytes\)/,
    },
  )

  // Config stackSizeBytes checks BOTH initialMemory and threadlessInitialMemory
  t.throws(
    () =>
      resolveWasmStackSize(
        {
          initialMemory: 4000,
          threadlessInitialMemory: 100,
          stackSizeBytes: 8 * 1024 * 1024, // 128 pages
        },
        true,
      ),
    {
      message:
        /napi\.wasm\.threadlessInitialMemory \(100 pages = 6553600 bytes\) is smaller than napi\.wasm\.stackSizeBytes \(8388608 bytes, requires at least 128 pages\)/,
    },
  )
  t.throws(
    () =>
      resolveWasmStackSize(
        {
          initialMemory: 100,
          threadlessInitialMemory: 4000,
          stackSizeBytes: 8 * 1024 * 1024,
        },
        false,
      ),
    {
      message:
        /napi\.wasm\.initialMemory \(100 pages = 6553600 bytes\) is smaller than napi\.wasm\.stackSizeBytes \(8388608 bytes, requires at least 128 pages\)/,
    },
  )

  // Env override checks only the active target's explicit initialMemory
  t.deepEqual(
    resolveWasmStackSize(
      {
        initialMemory: 4000,
        threadlessInitialMemory: 100,
      },
      true,
      String(8 * 1024 * 1024),
    ),
    {
      stackSizeBytes: 8 * 1024 * 1024,
      source: 'NAPI_WASI_STACK_SIZE',
    },
  )
  t.throws(
    () =>
      resolveWasmStackSize(
        {
          initialMemory: 4000,
          threadlessInitialMemory: 100,
        },
        false,
        String(8 * 1024 * 1024),
      ),
    {
      message:
        /napi\.wasm\.threadlessInitialMemory \(100 pages = 6553600 bytes\) is smaller than NAPI_WASI_STACK_SIZE \(8388608 bytes, requires at least 128 pages\)/,
    },
  )
  t.throws(
    () =>
      resolveWasmStackSize(
        {
          initialMemory: 100,
        },
        false,
        String(8 * 1024 * 1024),
      ),
    {
      message:
        /napi\.wasm\.initialMemory \(100 pages = 6553600 bytes\) is smaller than NAPI_WASI_STACK_SIZE \(8388608 bytes, requires at least 128 pages\)/,
    },
  )
})

function encodeWasmU32(value: number): number[] {
  const bytes: number[] = []
  let v = value >>> 0
  do {
    let byte = v & 0x7f
    v >>>= 7
    if (v !== 0) {
      byte |= 0x80
    }
    bytes.push(byte)
  } while (v !== 0)
  return bytes
}

function encodeWasmI32(value: number): number[] {
  const bytes: number[] = []
  let v = value | 0
  while (true) {
    const byte = v & 0x7f
    v >>= 7
    if ((v === 0 && (byte & 0x40) === 0) || (v === -1 && (byte & 0x40) !== 0)) {
      bytes.push(byte)
      break
    }
    bytes.push(byte | 0x80)
  }
  return bytes
}

function encodeWasmStr(str: string): number[] {
  const utf8 = [...Buffer.from(str, 'utf8')]
  return [...encodeWasmU32(utf8.length), ...utf8]
}

function encodeWasmSection(id: number, body: number[]): number[] {
  return [id, ...encodeWasmU32(body.length), ...body]
}

function buildSyntheticWasiWasm(options: {
  memoryMinPages?: number
  memoryMaxPages?: number
  memoryShared?: boolean
  importedGlobalName?: string
  stackPointer?: number
  stackPointerMutable?: boolean
  exportInitialize?: boolean
  exportStart?: boolean
  customSections?: Array<{ name: string; payload: number[] }>
}): Uint8Array {
  const sections: number[] = [0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00]
  const exportInitialize = options.exportInitialize ?? true
  const exportedFuncs: string[] = []
  if (exportInitialize) {
    exportedFuncs.push('_initialize')
  }
  if (options.exportStart) {
    exportedFuncs.push('_start')
  }

  if (exportedFuncs.length > 0) {
    // Type section: 1 type () -> ()
    sections.push(...encodeWasmSection(1, [0x01, 0x60, 0x00, 0x00]))
  }

  // Import section
  const imports: number[][] = []
  if (options.memoryMinPages !== undefined) {
    const hasMax =
      options.memoryMaxPages !== undefined || Boolean(options.memoryShared)
    const flags = (hasMax ? 0x01 : 0x00) | (options.memoryShared ? 0x02 : 0x00)
    const limits = [flags, ...encodeWasmU32(options.memoryMinPages)]
    if (hasMax) {
      limits.push(...encodeWasmU32(options.memoryMaxPages ?? 65536))
    }
    imports.push([
      ...encodeWasmStr('env'),
      ...encodeWasmStr('memory'),
      0x02,
      ...limits,
    ])
  }
  if (options.importedGlobalName) {
    imports.push([
      ...encodeWasmStr('env'),
      ...encodeWasmStr(options.importedGlobalName),
      0x03,
      0x7f,
      0x01,
    ])
  }
  if (imports.length > 0) {
    sections.push(
      ...encodeWasmSection(2, [
        ...encodeWasmU32(imports.length),
        ...imports.flat(),
      ]),
    )
  }

  if (exportedFuncs.length > 0) {
    // Function section: one () -> () func per exported entry point
    sections.push(
      ...encodeWasmSection(3, [
        ...encodeWasmU32(exportedFuncs.length),
        ...exportedFuncs.map(() => 0x00),
      ]),
    )
  }

  if (options.stackPointer !== undefined) {
    const mut = options.stackPointerMutable === false ? 0x00 : 0x01
    sections.push(
      ...encodeWasmSection(6, [
        0x01,
        0x7f,
        mut,
        0x41,
        ...encodeWasmI32(options.stackPointer),
        0x0b,
      ]),
    )
  }

  if (exportedFuncs.length > 0) {
    // Export section
    sections.push(
      ...encodeWasmSection(7, [
        ...encodeWasmU32(exportedFuncs.length),
        ...exportedFuncs.flatMap((name, index) => [
          ...encodeWasmStr(name),
          0x00,
          ...encodeWasmU32(index),
        ]),
      ]),
    )
    // Code section: empty body per function
    sections.push(
      ...encodeWasmSection(10, [
        ...encodeWasmU32(exportedFuncs.length),
        ...exportedFuncs.flatMap(() => [0x02, 0x00, 0x0b]),
      ]),
    )
  }

  for (const customSection of options.customSections ?? []) {
    sections.push(
      ...encodeWasmSection(0, [
        ...encodeWasmStr(customSection.name),
        ...customSection.payload,
      ]),
    )
  }

  return new Uint8Array(sections)
}

test('inspectWasiBinaryMemory parses env.memory and mutable i32 stack pointer', (t) => {
  const wasm = buildSyntheticWasiWasm({
    memoryMinPages: 260,
    memoryMaxPages: 65536,
    memoryShared: true,
    stackPointer: 16_777_216,
  })
  t.deepEqual(inspectWasiBinaryMemory(wasm), {
    memoryMinPages: 260,
    stackPointer: 16_777_216,
    importsStackPointer: false,
  })
})

test('inspectWasiBinaryMemory decodes >= 2^31 signed LEB128 stack pointers as unsigned u32', (t) => {
  const wasm = buildSyntheticWasiWasm({
    memoryMinPages: 32768,
    stackPointer: 2_147_483_648,
  })
  t.deepEqual(inspectWasiBinaryMemory(wasm), {
    memoryMinPages: 32768,
    stackPointer: 2_147_483_648,
    importsStackPointer: false,
  })
})

test('inspectWasiBinaryMemory handles imported globals, immutable globals, and malformed bytes', (t) => {
  const immutable = buildSyntheticWasiWasm({
    memoryMinPages: 64,
    stackPointer: 1_048_576,
    stackPointerMutable: false,
  })
  t.deepEqual(inspectWasiBinaryMemory(immutable), {
    memoryMinPages: 64,
    stackPointer: undefined,
    importsStackPointer: false,
  })

  // Unrelated imported global: Section 6 entry 0 is still `__stack_pointer`.
  const unrelatedImported = buildSyntheticWasiWasm({
    memoryMinPages: 64,
    importedGlobalName: 'other',
    stackPointer: 1_048_576,
  })
  t.deepEqual(inspectWasiBinaryMemory(unrelatedImported), {
    memoryMinPages: 64,
    stackPointer: 1_048_576,
    importsStackPointer: false,
  })

  // Imported `env.__stack_pointer`: suppress Section 6 stack pointer reading.
  const importedStackPointer = buildSyntheticWasiWasm({
    memoryMinPages: 64,
    importedGlobalName: '__stack_pointer',
    stackPointer: 1_048_576,
  })
  t.deepEqual(inspectWasiBinaryMemory(importedStackPointer), {
    memoryMinPages: 64,
    stackPointer: undefined,
    importsStackPointer: true,
  })

  t.deepEqual(inspectWasiBinaryMemory(new Uint8Array([1, 2, 3])), {
    memoryMinPages: undefined,
    stackPointer: undefined,
    importsStackPointer: false,
  })
  t.deepEqual(
    inspectWasiBinaryMemory(
      new Uint8Array([
        0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00, 0x02, 0xff,
      ]),
    ),
    {
      memoryMinPages: undefined,
      stackPointer: undefined,
      importsStackPointer: false,
    },
  )
})

test('verifyWasiReactor checks stack pointer, maximumMemory, and explicit initialMemory floor', async (t) => {
  const { projectDir } = t.context
  const wasmPath = join(projectDir, 'module.wasm')

  await writeFile(
    wasmPath,
    buildSyntheticWasiWasm({
      memoryMinPages: 260,
      stackPointer: 16_777_216,
    }),
  )

  await t.notThrowsAsync(() =>
    verifyWasiReactor(wasmPath, {
      expectedStackSizeBytes: 16_777_216,
      stackSizeSource: 'napi.wasm.stackSizeBytes',
      initialMemoryPages: 260,
      initialMemorySource: 'napi.wasm.threadlessInitialMemory',
      maximumMemoryPages: 260,
    }),
  )

  // Stack pointer mismatch -> version-skew error
  await t.throwsAsync(
    () =>
      verifyWasiReactor(wasmPath, {
        expectedStackSizeBytes: 8_388_608,
        stackSizeSource: 'napi.wasm.stackSizeBytes',
      }),
    {
      message:
        /has stack pointer 16777216 bytes, but napi\.wasm\.stackSizeBytes requested 8388608 bytes\. Upgrade `napi-build` to >= 2\.7\.0/,
    },
  )

  // Explicit maximumMemory exceeded by env.memory minimum (even when initialMemoryPages is undefined)
  await t.throwsAsync(
    () =>
      verifyWasiReactor(wasmPath, {
        maximumMemoryPages: 259,
      }),
    {
      message:
        /env\.memory minimum \(260 pages\) exceeds napi\.wasm\.maximumMemory \(259 pages\)\. Increase napi\.wasm\.maximumMemory to at least 260 pages, or lower napi\.wasm\.stackSizeBytes\./,
    },
  )

  // Explicit initialMemory below env.memory minimum -> floor error
  await t.throwsAsync(
    () =>
      verifyWasiReactor(wasmPath, {
        initialMemoryPages: 256,
        initialMemorySource: 'napi.wasm.threadlessInitialMemory',
      }),
    {
      message:
        /napi\.wasm\.threadlessInitialMemory \(256 pages\) is below WASI artifact .* env\.memory minimum \(260 pages\)/,
    },
  )

  // Unset initialMemory (template default) still passes even with large memoryMinPages
  await t.notThrowsAsync(() => verifyWasiReactor(wasmPath, {}))

  // Unrelated imported global still reads Section 6 entry 0 and catches mismatch
  const unrelatedGlobalPath = join(projectDir, 'unrelated-global.wasm')
  await writeFile(
    unrelatedGlobalPath,
    buildSyntheticWasiWasm({
      memoryMinPages: 260,
      importedGlobalName: 'other',
      stackPointer: 16_777_216,
    }),
  )
  await t.throwsAsync(
    () =>
      verifyWasiReactor(unrelatedGlobalPath, {
        expectedStackSizeBytes: 8_388_608,
        stackSizeSource: 'napi.wasm.stackSizeBytes',
      }),
    {
      message:
        /has stack pointer 16777216 bytes, but napi\.wasm\.stackSizeBytes requested 8388608 bytes/,
    },
  )

  // Imported env.__stack_pointer fails clearly when stack size is explicitly requested
  const importedStackPtrPath = join(projectDir, 'imported-stack-pointer.wasm')
  await writeFile(
    importedStackPtrPath,
    buildSyntheticWasiWasm({
      memoryMinPages: 260,
      importedGlobalName: '__stack_pointer',
      stackPointer: 16_777_216,
    }),
  )
  await t.throwsAsync(
    () =>
      verifyWasiReactor(importedStackPtrPath, {
        expectedStackSizeBytes: 16_777_216,
        stackSizeSource: 'NAPI_WASI_STACK_SIZE',
      }),
    {
      message:
        /imports env\.__stack_pointer, so NAPI_WASI_STACK_SIZE \(16777216 bytes\) cannot be verified against the module's stack pointer\./,
    },
  )

  // Fallback when stackPointer is unavailable (e.g. GC'd): check memoryMinPages against requested stack
  const noStackGlobalPath = join(projectDir, 'no-stack-global.wasm')
  await writeFile(
    noStackGlobalPath,
    buildSyntheticWasiWasm({
      memoryMinPages: 16,
      stackPointer: 1_048_576,
      stackPointerMutable: false,
    }),
  )
  await t.throwsAsync(
    () =>
      verifyWasiReactor(noStackGlobalPath, {
        expectedStackSizeBytes: 2 * 1024 * 1024, // 32 pages > 16 pages
        stackSizeSource: 'NAPI_WASI_STACK_SIZE',
      }),
    {
      message:
        /imports env\.memory with minimum 16 pages, which is smaller than NAPI_WASI_STACK_SIZE \(2097152 bytes\)\. Upgrade `napi-build` to >= 2\.7\.0/,
    },
  )

  // Command module (`_start` without `_initialize`) is rejected
  const commandModulePath = join(projectDir, 'command-module.wasm')
  await writeFile(
    commandModulePath,
    buildSyntheticWasiWasm({
      exportInitialize: false,
      exportStart: true,
    }),
  )
  await t.throwsAsync(() => verifyWasiReactor(commandModulePath), {
    message: /does not export _initialize and exports _start/,
  })

  // Hybrid module exporting both `_initialize` and `_start` is rejected
  const hybridModulePath = join(projectDir, 'hybrid-module.wasm')
  await writeFile(
    hybridModulePath,
    buildSyntheticWasiWasm({
      exportInitialize: true,
      exportStart: true,
    }),
  )
  await t.throwsAsync(() => verifyWasiReactor(hybridModulePath), {
    message: /exports _start/,
  })
})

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

/** Opens `fifoPath` for writing once another party has it open for reading. */
async function openFifoOnceRead(fifoPath: string) {
  const deadline = Date.now() + 60_000
  while (true) {
    try {
      return await open(fifoPath, constants.O_WRONLY | constants.O_NONBLOCK)
    } catch (error) {
      if (
        (error as NodeJS.ErrnoException).code !== 'ENXIO' ||
        Date.now() > deadline
      ) {
        throw error
      }
      await new Promise((resolveDelay) => setTimeout(resolveDelay, 10))
    }
  }
}

posixOnly(
  'a build through a symlinked cwd writes the real tree and reports the requested spelling',
  async (t) => {
    const { tmpDir } = t.context
    const release = join(tmpDir, 'releases', 'a')
    const current = join(tmpDir, 'current')
    await mkdir(release, { recursive: true })
    await symlink(release, current, 'dir')
    t.context.projectDir = current
    const shim = await setupRecordingCargoProject(
      t,
      'symlinked_artifact',
      'symlinked-artifact',
    )
    const target = 'x86_64-unknown-linux-gnu'
    const targetDir = join(tmpDir, 'cargo-target')
    const artifactDir = join(targetDir, target, 'release')
    await mkdir(artifactDir, { recursive: true })
    await writeFile(
      join(artifactDir, 'libsymlinked_artifact.so'),
      'fake artifact',
    )

    let outputs
    try {
      outputs = await (await shim.run({ target, targetDir })).task
    } finally {
      shim.restoreEnv()
    }

    const artifactName = 'symlinked-artifact.linux-x64-gnu.node'
    t.deepEqual(outputs, [
      { kind: 'node', path: join(current, 'dist', artifactName) },
    ])
    t.is(
      await readFile(join(release, 'dist', artifactName), 'utf8'),
      'fake artifact',
    )
  },
)

posixOnly(
  'a build through a symlinked cwd resolves a dts outside the output directory from the requested spelling',
  async (t) => {
    const { tmpDir } = t.context
    const release = join(tmpDir, 'releases', 'a')
    const current = join(tmpDir, 'current')
    await mkdir(release, { recursive: true })
    await symlink(release, current, 'dir')
    t.context.projectDir = current
    const shim = await setupRecordingCargoProject(
      t,
      'external_dts',
      'external-dts',
    )
    // A local `napi-derive` stub with `type-def` enables declaration output.
    const deriveStubDir = join(current, 'napi-derive-stub')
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
    const cargoTomlPath = join(current, 'Cargo.toml')
    await writeFile(
      cargoTomlPath,
      `${await readFile(cargoTomlPath, 'utf8')}
[dependencies]
napi-derive = { path = "napi-derive-stub" }
`,
    )
    // Emit one type so the declaration has content and is reported.
    const cargoPath = join(current, 'bin', 'cargo')
    await writeFile(
      cargoPath,
      (await readFile(cargoPath, 'utf8')).replace(
        /\nexit 0\n$/,
        `\nif [ -n "$NAPI_TYPE_DEF_TMP_FOLDER" ]; then
  mkdir -p "$NAPI_TYPE_DEF_TMP_FOLDER"
  printf '%s\\n' '{"kind":"fn","name":"sum","def":"function sum(a: number, b: number): number"}' > "$NAPI_TYPE_DEF_TMP_FOLDER/external_dts"
fi
exit 0
`,
      ),
    )
    const target = 'x86_64-unknown-linux-gnu'
    const targetDir = join(tmpDir, 'cargo-target')
    const artifactDir = join(targetDir, target, 'release')
    await mkdir(artifactDir, { recursive: true })
    await writeFile(join(artifactDir, 'libexternal_dts.so'), 'fake artifact')

    let outputs
    try {
      outputs = await (
        await shim.run({ target, targetDir, dts: '../../types/index.d.ts' })
      ).task
    } finally {
      shim.restoreEnv()
    }

    // `current/dist/../../types` is `<tmp>/types`, as it was before the output
    // directory was pinned to its canonical path.
    const dtsPath = join(tmpDir, 'types', 'index.d.ts')
    t.true(outputs.some((output) => output.path === dtsPath))
    t.true(
      (await readFile(dtsPath, 'utf8')).includes(
        'export declare function sum(a: number, b: number): number',
      ),
    )
    t.false(existsSync(join(tmpDir, 'releases', 'types')))
  },
)

posixOnly(
  'a build keeps writing to the tree it locked when an ancestor symlink of cwd is retargeted mid-build',
  async (t) => {
    const { tmpDir } = t.context
    const releaseA = join(tmpDir, 'releases', 'a')
    const releaseB = join(tmpDir, 'releases', 'b')
    const current = join(tmpDir, 'current')
    await mkdir(releaseA, { recursive: true })
    await mkdir(join(releaseB, 'dist'), { recursive: true })
    await symlink(releaseA, current, 'dir')
    // Build through the symlinked spelling, like a deploy that swaps
    // `current` between release directories.
    t.context.projectDir = current
    const shim = await setupRecordingCargoProject(
      t,
      'retarget_artifact',
      'retarget-artifact',
    )
    const target = 'x86_64-unknown-linux-gnu'
    const targetDir = join(tmpDir, 'cargo-target')
    const artifactDir = join(targetDir, target, 'release')
    await mkdir(artifactDir, { recursive: true })
    await writeFile(
      join(artifactDir, 'libretarget_artifact.so'),
      'fake artifact',
    )

    // Post-build reads an existing WASI loader under the reconciliation lock.
    // A FIFO in its place parks the build there, after the lock is held and
    // before anything is staged, so the symlink can be retargeted mid-build.
    const lockedDist = join(await realpath(releaseA), 'dist')
    await mkdir(lockedDist)
    const fifoPath = join(lockedDist, 'retarget-artifact.wasi.cjs')
    t.is(spawnSync('mkfifo', [fifoPath]).status, 0)

    let buildError: unknown
    try {
      const build = (await shim.run({ target, targetDir })).task.catch(
        (error: unknown) => {
          buildError = error
        },
      )
      const writer = await openFifoOnceRead(fifoPath)
      await unlink(fifoPath)
      await symlink(releaseB, `${current}.next`, 'dir')
      await rename(`${current}.next`, current)
      await writer.close()
      await build
    } finally {
      shim.restoreEnv()
    }

    // The retarget is still reported when the lock is released…
    t.is((buildError as NodeJS.ErrnoException | undefined)?.code, 'ESTALE')
    // …but every write landed in the tree the lock covered.
    t.is(
      await readFile(
        join(releaseA, 'dist', 'retarget-artifact.linux-x64-gnu.node'),
        'utf8',
      ),
      'fake artifact',
    )
    t.deepEqual(await readdir(releaseB), ['dist'])
    t.deepEqual(await readdir(join(releaseB, 'dist')), [])
  },
)

posixOnly(
  'a build reports the paths it wrote when an unlocked symlink to its output directory is retargeted mid-build',
  async (t) => {
    const { tmpDir, projectDir } = t.context
    const outA = join(tmpDir, 'outputs', 'a')
    const outB = join(tmpDir, 'outputs', 'b')
    await mkdir(outA, { recursive: true })
    await mkdir(outB, { recursive: true })
    const shim = await setupRecordingCargoProject(
      t,
      'retarget_output',
      'retarget-output',
    )
    // `dist` leads out of the package root, so the reconciliation lock holds
    // no identity for it.
    const dist = join(projectDir, 'dist')
    await symlink(outA, dist, 'dir')
    const target = 'x86_64-unknown-linux-gnu'
    const targetDir = join(tmpDir, 'cargo-target')
    const artifactDir = join(targetDir, target, 'release')
    await mkdir(artifactDir, { recursive: true })
    await writeFile(join(artifactDir, 'libretarget_output.so'), 'fake artifact')

    // Park the build on a FIFO it reads once the output directory is pinned.
    const fifoPath = join(outA, 'retarget-output.wasi.cjs')
    t.is(spawnSync('mkfifo', [fifoPath]).status, 0)

    let outputs
    try {
      const build = (await shim.run({ target, targetDir })).task.then(
        (result) => {
          outputs = result
        },
      )
      const writer = await openFifoOnceRead(fifoPath)
      await unlink(fifoPath)
      await symlink(outB, `${dist}.next`, 'dir')
      await rename(`${dist}.next`, dist)
      await writer.close()
      await build
    } finally {
      shim.restoreEnv()
    }

    // `dist/…` now resolves into `b`, which holds nothing, so the build
    // returns the paths it wrote in `a`.
    const artifactPath = join(
      await realpath(outA),
      'retarget-output.linux-x64-gnu.node',
    )
    t.deepEqual(outputs, [{ kind: 'node', path: artifactPath }])
    t.is(await readFile(artifactPath, 'utf8'), 'fake artifact')
    t.deepEqual(await readdir(outB), [])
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

    // Match the installed emnapi version so `Builder#setWasiEnv` passes its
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

test('removeWasmCustomSection drops the debug sections of a module', (t) => {
  const customSection = (name: string) => [
    0,
    name.length + 2,
    name.length,
    ...Buffer.from(name),
    0xaa,
  ]
  const header = [0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00]
  const module = Uint8Array.from([
    ...header,
    ...customSection('.debug_info'),
    ...customSection('producers'),
    ...customSection('name'),
    ...customSection('.debug_line'),
  ])
  t.deepEqual(
    removeWasmCustomSection(module, isWasmDebugSection),
    Uint8Array.from([...header, ...customSection('producers')]),
  )
  // a module without debug info comes back as is
  const release = Uint8Array.from([...header, ...customSection('producers')])
  t.is(removeWasmCustomSection(release, isWasmDebugSection), release)
})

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

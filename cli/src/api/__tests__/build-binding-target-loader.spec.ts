import { spawnSync } from 'node:child_process'
import { mkdir, readFile, writeFile } from 'node:fs/promises'
import { join } from 'node:path'
import { pathToFileURL } from 'node:url'

import { writeJsBinding } from '../build.js'
import { getSystemDefaultTarget } from '../../utils/index.js'

import { test } from './_build-context.js'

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

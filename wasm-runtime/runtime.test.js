import assert from 'node:assert/strict'
import { execFile } from 'node:child_process'
import { cp, mkdir, mkdtemp, rm, symlink, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { dirname, join } from 'node:path'
import { test } from 'node:test'
import { createRequire } from 'node:module'
import { fileURLToPath, pathToFileURL } from 'node:url'
import { promisify } from 'node:util'

const runtimeDirectory = dirname(fileURLToPath(import.meta.url))
const execFileAsync = promisify(execFile)

const writeModulePackage = async (
  fixtureDirectory,
  packageName,
  version,
  esmSource,
  cjsSource,
  extraExports = {},
) => {
  const packageDirectory = join(
    fixtureDirectory,
    'node_modules',
    ...packageName.split('/'),
  )
  await mkdir(packageDirectory, { recursive: true })
  await Promise.all([
    writeFile(
      join(packageDirectory, 'package.json'),
      JSON.stringify({
        name: packageName,
        version,
        type: 'module',
        exports: {
          '.': {
            import: './index.js',
            require: './index.cjs',
          },
          ...extraExports,
        },
      }),
    ),
    writeFile(join(packageDirectory, 'index.js'), esmSource),
    writeFile(join(packageDirectory, 'index.cjs'), cjsSource),
  ])
}

const createRuntimeFixture = async (
  generation,
  emnapiVersion = generation === 'v1' ? '1.11.1' : '2.0.0-beta.4',
) => {
  const fixtureDirectory = await mkdtemp(
    join(tmpdir(), `napi-rs-wasm-runtime-${generation}-`),
  )

  await mkdir(join(fixtureDirectory, 'dist'), { recursive: true })
  await Promise.all([
    writeFile(
      join(fixtureDirectory, 'package.json'),
      JSON.stringify({ type: 'module' }),
    ),
    cp(
      join(runtimeDirectory, 'runtime.cjs'),
      join(fixtureDirectory, 'runtime.cjs'),
    ),
    cp(
      join(runtimeDirectory, 'runtime.js'),
      join(fixtureDirectory, 'runtime.js'),
    ),
    cp(
      join(runtimeDirectory, 'runtime-node.js'),
      join(fixtureDirectory, 'runtime-node.js'),
    ),
    cp(
      join(runtimeDirectory, 'emnapi-instantiate.js'),
      join(fixtureDirectory, 'emnapi-instantiate.js'),
    ),
    cp(
      join(runtimeDirectory, 'dist', 'emnapi-pairing.cjs'),
      join(fixtureDirectory, 'dist', 'emnapi-pairing.cjs'),
    ),
    cp(
      join(runtimeDirectory, 'dist', 'emnapi-pairing.js'),
      join(fixtureDirectory, 'dist', 'emnapi-pairing.js'),
    ),
    cp(
      join(runtimeDirectory, 'dist', 'emnapi-plugins.cjs'),
      join(fixtureDirectory, 'dist', 'emnapi-plugins.cjs'),
    ),
    cp(
      join(runtimeDirectory, 'dist', 'emnapi-plugins.js'),
      join(fixtureDirectory, 'dist', 'emnapi-plugins.js'),
    ),
    writeFile(
      join(fixtureDirectory, 'fs-proxy.js'),
      `export const createFsProxy = () => 'fs-proxy-${generation}'
export const createOnMessage = () => 'on-message-${generation}'
`,
    ),
    writeFile(
      join(fixtureDirectory, 'dist', 'fs-proxy.cjs'),
      `module.exports = {
  createFsProxy: () => 'fs-proxy-${generation}',
  createOnMessage: () => 'on-message-${generation}',
}
`,
    ),
    // `runtime.cjs` re-exports WASI from the build-time bundle of
    // `@tybys/wasm-util` instead of requiring the package, so fake the
    // bundled copy the same way the fake package covers the ESM entries.
    writeFile(
      join(fixtureDirectory, 'dist', 'wasm-util.cjs'),
      `module.exports = {
  WASI: class WASI {
    static generation = '${generation}'
  },
}
`,
    ),
  ])

  const unavailablePluginExport =
    generation === 'v1'
      ? {}
      : {
          './plugins': {
            import: './plugins.js',
            require: './plugins.cjs',
          },
        }

  await Promise.all([
    writeModulePackage(
      fixtureDirectory,
      '@emnapi/core',
      emnapiVersion,
      `export const version = '${emnapiVersion}'
export class MessageHandler {
  static generation = '${generation}'
}
export const instantiateNapiModule = () => 'async-${generation}'
export const instantiateNapiModuleSync = () => 'sync-${generation}'
`,
      `module.exports = {
  version: '${emnapiVersion}',
  MessageHandler: class MessageHandler {
    static generation = '${generation}'
  },
  instantiateNapiModule: () => 'async-${generation}',
  instantiateNapiModuleSync: () => 'sync-${generation}',
}
`,
      unavailablePluginExport,
    ),
    writeModulePackage(
      fixtureDirectory,
      '@emnapi/runtime',
      emnapiVersion,
      `export const createContext = () => 'context-${generation}'
export const getDefaultContext = () => 'default-context-${generation}'
`,
      `module.exports = {
  createContext: () => 'context-${generation}',
  getDefaultContext: () => 'default-context-${generation}',
}
`,
    ),
    writeModulePackage(
      fixtureDirectory,
      '@tybys/wasm-util',
      '0.10.3',
      `export class WASI {
  static generation = '${generation}'
}
export const wasmUtilGeneration = '${generation}'
`,
      `module.exports = {
  WASI: class WASI {
    static generation = '${generation}'
  },
  wasmUtilGeneration: '${generation}',
}
`,
    ),
  ])

  if (generation === 'v2') {
    const coreDirectory = join(
      fixtureDirectory,
      'node_modules',
      '@emnapi',
      'core',
    )
    await Promise.all([
      writeFile(
        join(coreDirectory, 'plugins.js'),
        `throw new Error('runtime must use its bundled emnapi plugins')\n`,
      ),
      writeFile(
        join(coreDirectory, 'plugins.cjs'),
        `throw new Error('runtime must use its bundled emnapi plugins')\n`,
      ),
    ])
  }

  return fixtureDirectory
}

const assertRuntimeExports = (runtime, generation) => {
  assert.equal(runtime.MessageHandler.generation, generation)
  assert.equal(runtime.instantiateNapiModule(), `async-${generation}`)
  assert.equal(runtime.instantiateNapiModuleSync(), `sync-${generation}`)
  assert.equal(runtime.createContext(), `context-${generation}`)
  assert.equal(runtime.getDefaultContext(), `default-context-${generation}`)
  assert.equal(typeof runtime.emnapiAsyncWorkPlugin, 'function')
  assert.equal(typeof runtime.emnapiTSFNPlugin, 'function')
  assert.equal(runtime.WASI.generation, generation)
  assert.equal(runtime.createFsProxy(), `fs-proxy-${generation}`)
  assert.equal(runtime.createOnMessage(), `on-message-${generation}`)
}

for (const generation of ['v1', 'v2']) {
  test(`loads ${generation} emnapi packages from CommonJS and ESM`, async (t) => {
    const fixtureDirectory = await createRuntimeFixture(generation)
    t.after(() => rm(fixtureDirectory, { force: true, recursive: true }))

    const fixtureRequire = createRequire(
      join(fixtureDirectory, 'test-entry.cjs'),
    )
    const commonjsRuntime = fixtureRequire(
      join(fixtureDirectory, 'runtime.cjs'),
    )
    assertRuntimeExports(commonjsRuntime, generation)

    const esmRuntime = await import(
      pathToFileURL(join(fixtureDirectory, 'runtime.js')).href
    )
    assertRuntimeExports(esmRuntime, generation)
    assert.equal(esmRuntime.wasmUtilGeneration, generation)

    const nodeEsmRuntime = await import(
      pathToFileURL(join(fixtureDirectory, 'runtime-node.js')).href
    )
    assertRuntimeExports(nodeEsmRuntime, generation)
    assert.equal(nodeEsmRuntime.wasmUtilGeneration, generation)
  })
}

// 2.0.0-rc.1 replaced `instantiateNapiModule(Sync)` with
// `instantiateAddon(Sync)`, whose result has `addonModule` but no `napiModule`.
test('keeps instantiateNapiModule(Sync) on a core that only has instantiateAddon(Sync)', async (t) => {
  const fixtureDirectory = await createRuntimeFixture('v2', '2.0.0-rc.1')
  t.after(() => rm(fixtureDirectory, { force: true, recursive: true }))
  const coreDirectory = join(
    fixtureDirectory,
    'node_modules',
    '@emnapi',
    'core',
  )
  const instantiate = `(mode, wasmInput, options) => ({
  mode,
  wasmInput,
  options,
  addonModule: { exports: {} },
})`
  await Promise.all([
    writeFile(
      join(coreDirectory, 'index.js'),
      `const instantiate = ${instantiate}
export const version = '2.0.0-rc.1'
export class MessageHandler {}
export const instantiateAddon = async (...args) => instantiate('async', ...args)
export const instantiateAddonSync = (...args) => instantiate('sync', ...args)
`,
    ),
    writeFile(
      join(coreDirectory, 'index.cjs'),
      `const instantiate = ${instantiate}
module.exports = {
  version: '2.0.0-rc.1',
  MessageHandler: class MessageHandler {},
  instantiateAddon: async (...args) => instantiate('async', ...args),
  instantiateAddonSync: (...args) => instantiate('sync', ...args),
}
`,
    ),
  ])

  const wasmInput = new Uint8Array(0)
  const options = { asyncWorkPoolSize: 0 }
  for (const runtime of [
    createRequire(join(fixtureDirectory, 'test-entry.cjs'))('./runtime.cjs'),
    await import(pathToFileURL(join(fixtureDirectory, 'runtime.js')).href),
    await import(pathToFileURL(join(fixtureDirectory, 'runtime-node.js')).href),
  ]) {
    const sync = runtime.instantiateNapiModuleSync(wasmInput, options)
    const async = await runtime.instantiateNapiModule(wasmInput, options)
    assert.equal(sync.mode, 'sync')
    assert.equal(async.mode, 'async')
    for (const source of [sync, async]) {
      assert.equal(source.wasmInput, wasmInput)
      assert.equal(source.options, options)
      assert.equal(typeof source.napiModule, 'object')
      // The core's MessageHandler reads `addonModule` from an `onLoad` result.
      assert.equal(source.addonModule, source.napiModule)
    }
  }
})

test('bundling a dynamic-import wasi-worker.mjs with rolldown leaves zero bare @napi-rs/* or @emnapi/* imports', async (t) => {
  const { rolldown } = await import('rolldown')
  const fixtureDirectory = await mkdtemp(
    join(tmpdir(), 'napi-rs-wasm-runtime-bundle-'),
  )
  t.after(() => rm(fixtureDirectory, { force: true, recursive: true }))
  await mkdir(join(fixtureDirectory, 'node_modules', '@napi-rs'), {
    recursive: true,
  })
  await symlink(
    runtimeDirectory,
    join(fixtureDirectory, 'node_modules', '@napi-rs', 'wasm-runtime'),
    'dir',
  )
  const workerEntry = join(fixtureDirectory, 'wasi-worker.mjs')
  await writeFile(
    workerEntry,
    `import { createRequire } from 'node:module'
import { parentPort } from 'node:worker_threads'
const require = createRequire(import.meta.url)
const {
  instantiateNapiModuleSync,
  MessageHandler,
  getDefaultContext,
  emnapiAsyncWorkPlugin,
  emnapiTSFNPlugin,
} = await import('@napi-rs/wasm-runtime')
export {
  instantiateNapiModuleSync,
  MessageHandler,
  getDefaultContext,
  emnapiAsyncWorkPlugin,
  emnapiTSFNPlugin,
  parentPort,
  require,
}
`,
  )
  const bundle = await rolldown({
    input: workerEntry,
    platform: 'node',
  })
  try {
    const { output } = await bundle.generate({
      format: 'esm',
      codeSplitting: false,
    })
    const chunks = output.filter((chunk) => chunk.type === 'chunk')
    const code = chunks.map((chunk) => chunk.code).join('\n')
    assert.ok(code.length > 0)
    const externalImports = chunks.flatMap((chunk) => [
      ...chunk.imports,
      ...chunk.dynamicImports,
    ])
    assert.deepEqual(
      externalImports.filter((id) => /^@(?:napi-rs|emnapi)\//.test(id)),
      [],
      `Expected zero external @napi-rs/* or @emnapi/* imports, got: ${externalImports.join(', ')}`,
    )
    assert.doesNotMatch(
      code,
      /^\s*import\b.*\bfrom\s+['"]@(?:napi-rs|emnapi)\//m,
    )
    assert.doesNotMatch(code, /\bimport\s*\(\s*['"]@(?:napi-rs|emnapi)\//)
    assert.doesNotMatch(
      code,
      /(?:^|[^.\w])require\s*\(\s*['"]@(?:napi-rs|emnapi)\//,
    )
  } finally {
    await bundle.close()
  }
})

test('an esbuild CommonJS bundle of an ESM import loads on Node', async (t) => {
  const { build } = await import('esbuild')
  const fixtureDirectory = await mkdtemp(
    join(tmpdir(), 'napi-rs-wasm-runtime-esbuild-cjs-'),
  )
  t.after(() => rm(fixtureDirectory, { force: true, recursive: true }))
  await mkdir(join(fixtureDirectory, 'node_modules', '@napi-rs'), {
    recursive: true,
  })
  await symlink(
    runtimeDirectory,
    join(fixtureDirectory, 'node_modules', '@napi-rs', 'wasm-runtime'),
    'dir',
  )
  const entry = join(fixtureDirectory, 'entry.mjs')
  await writeFile(
    entry,
    `import {
  MessageHandler,
  getDefaultContext,
  instantiateNapiModuleSync,
} from '@napi-rs/wasm-runtime'
console.log(
  JSON.stringify({
    instantiateNapiModuleSync: typeof instantiateNapiModuleSync,
    MessageHandler: typeof MessageHandler,
    context: typeof getDefaultContext(),
  }),
)
`,
  )
  const outfile = join(fixtureDirectory, 'out.cjs')
  const { metafile } = await build({
    entryPoints: [entry],
    bundle: true,
    platform: 'node',
    format: 'cjs',
    outfile,
    metafile: true,
    logLevel: 'silent',
  })
  // esbuild resolves the `import` statement through `node` + `import`, the
  // ESM entry, and empties `import.meta` in the CommonJS output.
  assert.ok(
    Object.keys(metafile.inputs).some((input) =>
      /(?:^|[\\/])runtime-node\.js$/.test(input),
    ),
    `Expected runtime-node.js in the bundle, got: ${Object.keys(metafile.inputs).join(', ')}`,
  )
  const { stdout } = await execFileAsync(process.execPath, [outfile])
  assert.deepEqual(JSON.parse(stdout), {
    instantiateNapiModuleSync: 'function',
    MessageHandler: 'function',
    context: 'object',
  })
})

// A bundle inlines its own `@emnapi/core`, while the `node_modules` next to
// the bundle can hold another copy (hoisted from another binding, say). The
// bundle must keep its bundled plugins: plugins of another copy depend on that
// copy's private context fields.
const bundlers = {
  'rolldown ESM': async (entry, file) => {
    const { rolldown } = await import('rolldown')
    const bundle = await rolldown({ input: entry, platform: 'node' })
    try {
      await bundle.write({ format: 'esm', file, codeSplitting: false })
    } finally {
      await bundle.close()
    }
  },
  'esbuild CommonJS': async (entry, file) => {
    const { build } = await import('esbuild')
    await build({
      entryPoints: [entry],
      bundle: true,
      platform: 'node',
      format: 'cjs',
      outfile: file,
      logLevel: 'silent',
    })
  },
}
for (const [bundler, bundle] of Object.entries(bundlers)) {
  test(`${bundler} bundle ignores the plugins of another @emnapi/core next to it`, async (t) => {
    const fixtureDirectory = await mkdtemp(
      join(tmpdir(), 'napi-rs-wasm-runtime-bundled-plugins-'),
    )
    t.after(() => rm(fixtureDirectory, { force: true, recursive: true }))
    await mkdir(join(fixtureDirectory, 'node_modules', '@napi-rs'), {
      recursive: true,
    })
    await symlink(
      runtimeDirectory,
      join(fixtureDirectory, 'node_modules', '@napi-rs', 'wasm-runtime'),
      'dir',
    )
    const appDirectory = join(fixtureDirectory, 'app')
    const foreignVersion = '2.0.0-beta.3'
    await writeModulePackage(
      appDirectory,
      '@emnapi/core',
      foreignVersion,
      `export const version = '${foreignVersion}'\n`,
      `module.exports = { version: '${foreignVersion}' }\n`,
      { './plugins': { import: './plugins.js', require: './plugins.cjs' } },
    )
    const mark = (name) =>
      `() => ((globalThis.__foreignPlugins ??= []).push('${name}'), {})`
    const foreignCoreDirectory = join(
      appDirectory,
      'node_modules',
      '@emnapi',
      'core',
    )
    await Promise.all([
      writeFile(
        join(foreignCoreDirectory, 'plugins.js'),
        `export const asyncWork = ${mark('asyncWork')}
export const tsfn = ${mark('tsfn')}
`,
      ),
      writeFile(
        join(foreignCoreDirectory, 'plugins.cjs'),
        `module.exports = { asyncWork: ${mark('asyncWork')}, tsfn: ${mark('tsfn')} }\n`,
      ),
    ])
    const entry = join(fixtureDirectory, 'entry.mjs')
    await writeFile(
      entry,
      `import {
  emnapiAsyncWorkPlugin,
  emnapiTSFNPlugin,
  getDefaultContext,
  instantiateNapiModuleSync,
} from '@napi-rs/wasm-runtime'
let error
try {
  // The core runs the plugin factories before it compiles the module.
  instantiateNapiModuleSync(new Uint8Array(0), {
    context: getDefaultContext(),
    asyncWorkPoolSize: 0,
    plugins: [emnapiAsyncWorkPlugin, emnapiTSFNPlugin],
  })
} catch (e) {
  error = e
}
console.log(
  JSON.stringify({
    error: error instanceof WebAssembly.CompileError ? 'CompileError' : String(error),
    foreignPlugins: globalThis.__foreignPlugins ?? [],
  }),
)
`,
    )
    const file = join(
      appDirectory,
      bundler.startsWith('esbuild') ? 'out.cjs' : 'out.mjs',
    )
    await bundle(entry, file)
    const { stdout } = await execFileAsync(process.execPath, [file])
    assert.deepEqual(JSON.parse(stdout), {
      error: 'CompileError',
      foreignPlugins: [],
    })
  })
}

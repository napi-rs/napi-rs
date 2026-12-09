import { mkdir, mkdtemp, readFile, rm, writeFile } from 'node:fs/promises'
import os from 'node:os'
import { join } from 'node:path'
import { pathToFileURL } from 'node:url'

import test from 'ava'

import { readNapiConfig } from '../../utils/config.js'
import { fileExists } from '../../utils/misc.js'
import {
  AVAILABLE_TARGETS,
  isEmscriptenTarget,
  isWasmTarget,
  parseTriple,
  wasiIsOnlyTarget,
  wasiLoaderSuffix,
  wasiPackageCpu,
} from '../../utils/target.js'
import { collectArtifacts } from '../artifacts.js'
import { createArtifactDestinationName } from '../build.js'
import { createNpmDirs } from '../create-npm-dirs.js'
import {
  appendEmscriptenLoaderDeclarations,
  createEmscriptenBrowserBinding,
  createEmscriptenDeferredBinding,
  createEmscriptenDeferredBindingTypeDef,
  createEmscriptenNodeBinding,
  patchEmscriptenGlueJs,
} from '../templates/load-emscripten-template.js'

test('parseTriple resolves wasm32-unknown-emscripten', (t) => {
  t.true(
    (AVAILABLE_TARGETS as readonly string[]).includes(
      'wasm32-unknown-emscripten',
    ),
  )
  const target = parseTriple('wasm32-unknown-emscripten')
  t.deepEqual(target, {
    triple: 'wasm32-unknown-emscripten',
    platformArchABI: 'wasm32-emscripten',
    platform: 'emscripten',
    arch: 'wasm32',
    abi: 'emscripten',
  })
  t.true(isEmscriptenTarget(target))
  t.true(isEmscriptenTarget('wasm32-unknown-emscripten'))
  t.false(isEmscriptenTarget('wasm32-wasip1'))
  t.true(isWasmTarget(target))
  t.is(wasiLoaderSuffix(target.platformArchABI), 'emscripten')
  t.true(wasiIsOnlyTarget([target]))
  t.is(wasiPackageCpu([target]), undefined)
  t.deepEqual(
    wasiPackageCpu([target, parseTriple('x86_64-unknown-linux-gnu')]),
    ['wasm32'],
  )
})

test('createArtifactDestinationName names emscripten wasm artifacts consistently', (t) => {
  const target = parseTriple('wasm32-unknown-emscripten')
  t.is(
    createArtifactDestinationName('my-addon', target, 'my_addon.wasm', false),
    'my-addon.wasm32-emscripten.wasm',
  )
  t.is(
    createArtifactDestinationName('my-addon', target, 'my_addon.wasm', true),
    'my-addon.wasm32-emscripten.wasm',
  )
})

test('patchEmscriptenGlueJs guards import.meta.url, process.binding, and rewrites wasm filename', (t) => {
  const input = [
    'const { createRequire } = await import("node:module");',
    'var require = createRequire(import.meta.url);',
    'var _scriptName = import.meta.url;',
    "var flags = process.binding('constants')['fs'];",
    'wasmBinaryFile = locateFile("my_crate.wasm");',
    "var fallback = 'my_crate.wasm';",
    'if (globalThis.setImmediate) {',
    '  emSetImmediate = setImmediateWrapped;',
    '} else if (globalThis.addEventListener) {',
    "  addEventListener('message', __setImmediate_cb, true);",
    '};',
    'setImmediateWrapped.pending = new Map();',
  ].join('\n')

  const patched = patchEmscriptenGlueJs(
    input,
    'my_crate.wasm',
    'my-addon.wasm32-emscripten.wasm',
  )

  t.true(patched.includes("createRequire(import.meta.url || 'file:///')"))
  t.true(patched.includes("var _scriptName = import.meta.url || '';"))
  t.true(
    patched.includes("(fs.constants || process.binding('constants')['fs'])"),
  )
  t.true(patched.includes('locateFile("my-addon.wasm32-emscripten.wasm")'))
  t.true(patched.includes("'my-addon.wasm32-emscripten.wasm'"))
  t.true(
    patched.includes(
      '} else if (globalThis.window && globalThis.addEventListener) {',
    ),
  )
  t.true(patched.includes('if (!emSetImmediate) {'))
  t.false(patched.includes('my_crate.wasm'))

  // Also handle minified release output emitted by emcc -O2/-O3.
  const minified =
    'var require=createRequire(import.meta.url);var _scriptName=import.meta.url;var flags=process.binding("constants")["fs"];if(globalThis.setImmediate){emSetImmediate=setImmediateWrapped}else if(globalThis.addEventListener){addEventListener("message",__setImmediate_cb,true)}setImmediateWrapped.pending=new Map;locateFile("my_crate.wasm");'
  const patchedMin = patchEmscriptenGlueJs(
    minified,
    'my_crate.wasm',
    'my-addon.wasm32-emscripten.wasm',
  )
  t.true(patchedMin.includes("createRequire(import.meta.url || 'file:///')"))
  t.true(patchedMin.includes("var _scriptName = import.meta.url || '';"))
  t.true(
    patchedMin.includes("(fs.constants || process.binding('constants')['fs'])"),
  )
  t.true(
    patchedMin.includes(
      '} else if (globalThis.window && globalThis.addEventListener) {',
    ),
  )
  t.true(patchedMin.includes('if (!emSetImmediate) {'))
  t.true(patchedMin.includes('locateFile("my-addon.wasm32-emscripten.wasm")'))
  t.false(patchedMin.includes('my_crate.wasm'))
})

test('emscripten templates emit expected loaders and bindings', (t) => {
  const nodeLoader = createEmscriptenNodeBinding(
    'demo.wasm32-emscripten',
    ['add', 'greet', 'dispose'],
    'wasm32-emscripten',
    false,
  )
  t.true(
    nodeLoader.includes(
      "import __createEmscriptenModule from './demo.wasm32-emscripten.mjs'",
    ),
  )
  t.true(
    nodeLoader.includes(
      "new URL('./demo.wasm32-emscripten.wasm', import.meta.url)",
    ),
  )
  t.true(nodeLoader.includes('export const add = __napiExports.add'))
  t.true(nodeLoader.includes('export const greet = __napiExports.greet'))
  t.true(nodeLoader.includes('export const dispose = __napiExports.dispose'))
  t.true(
    nodeLoader.includes(
      "export const __napiBindingTarget = 'wasm32-emscripten'",
    ),
  )
  t.true(nodeLoader.includes('export const __napiModule = __emscriptenModule'))
  t.true(nodeLoader.includes('export async function __napiDispose()'))
  t.false(nodeLoader.includes('export async function dispose()'))
  t.false(nodeLoader.includes('@napi-rs/async-runtime'))

  const browserLoader = createEmscriptenBrowserBinding(
    'demo.wasm32-emscripten',
    ['add'],
    'wasm32-emscripten',
    true,
  )
  t.true(browserLoader.includes("from '@napi-rs/async-runtime'"))
  t.true(browserLoader.includes('WebAssembly.instantiateStreaming'))

  const deferredLoader = createEmscriptenDeferredBinding(
    'demo.wasm32-emscripten',
    'wasm32-emscripten',
    false,
  )
  t.true(deferredLoader.includes('export async function createInstance('))
  t.true(deferredLoader.includes('export function instantiate('))
  t.true(deferredLoader.includes('export async function dispose()'))
  t.true(deferredLoader.includes('__instantiateWasmSource'))

  const augmentedDts = appendEmscriptenLoaderDeclarations(
    'export declare function add(a: number, b: number): number\n',
  )
  t.true(
    augmentedDts.includes(
      'export declare const __napiModule: Record<string, unknown>',
    ),
  )
  t.true(
    augmentedDts.includes(
      'export declare function __napiDispose(): Promise<void>',
    ),
  )
  t.is(appendEmscriptenLoaderDeclarations(augmentedDts), augmentedDts)

  const deferredDts = createEmscriptenDeferredBindingTypeDef(
    './demo.emscripten.mjs',
    true,
    'wasm32-emscripten',
  )
  t.true(
    deferredDts.includes(
      "Omit<typeof import('./demo.emscripten.mjs'), '__napiModule' | '__napiDispose' | '__napiBindingTarget'>",
    ),
  )
  t.true(
    deferredDts.includes(
      "export declare const __napiBindingTarget: 'wasm32-emscripten'",
    ),
  )
})

test('createNpmDirs generates wasm32-emscripten package manifest without @napi-rs/wasm-runtime', async (t) => {
  const tmpDir = await mkdtemp(join(os.tmpdir(), 'napi-rs-emscripten-npm-'))
  try {
    await writeFile(
      join(tmpDir, 'package.json'),
      JSON.stringify(
        {
          name: '@test/emscripten-demo',
          version: '1.0.0',
          napi: {
            binaryName: 'demo',
            targets: ['wasm32-unknown-emscripten', 'x86_64-unknown-linux-gnu'],
          },
        },
        null,
        2,
      ),
    )

    await createNpmDirs({ cwd: tmpDir })

    const pkgJson = JSON.parse(
      await readFile(
        join(tmpDir, 'npm', 'wasm32-emscripten', 'package.json'),
        'utf8',
      ),
    )

    t.is(pkgJson.name, '@test/emscripten-demo-wasm32-emscripten')
    t.is(pkgJson.type, 'module')
    t.is(pkgJson.main, 'demo.emscripten.mjs')
    t.is(pkgJson.types, 'demo.emscripten.d.mts')
    // Default `environment: 'node'` strips browser glue and must not advertise
    // a broken browser entry.
    t.is(pkgJson.browser, undefined)
    t.is(pkgJson.exports['.'].browser, undefined)
    t.deepEqual(pkgJson.cpu, ['wasm32'])
    t.true(pkgJson.files.includes('demo.wasm32-emscripten.wasm'))
    t.true(pkgJson.files.includes('demo.wasm32-emscripten.mjs'))
    t.true(pkgJson.files.includes('demo.emscripten.mjs'))
    t.false(pkgJson.files.includes('demo.emscripten-browser.js'))
    t.true(pkgJson.files.includes('demo.emscripten-deferred.js'))
    t.is(pkgJson.exports['./workerd'].default, './demo.emscripten-deferred.js')
    t.is(
      pkgJson.exports['./wasm.wasm'].default,
      './demo.wasm32-emscripten.wasm',
    )
    t.truthy(pkgJson.dependencies['@emnapi/runtime'])
    t.is(pkgJson.dependencies['@napi-rs/wasm-runtime'], undefined)

    // When `environment` includes `web` or `worker`, browser entrypoints are emitted.
    await writeFile(
      join(tmpDir, 'package.json'),
      JSON.stringify(
        {
          name: '@test/emscripten-demo',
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
    const webPkgJson = JSON.parse(
      await readFile(
        join(tmpDir, 'npm', 'wasm32-emscripten', 'package.json'),
        'utf8',
      ),
    )
    t.is(webPkgJson.browser, 'demo.emscripten-browser.js')
    t.is(webPkgJson.exports['.'].browser, './demo.emscripten-browser.js')
    t.true(webPkgJson.files.includes('demo.emscripten-browser.js'))
  } finally {
    await rm(tmpDir, { recursive: true, force: true })
  }
})

test('readNapiConfig preserves napi.wasm.emscripten options', async (t) => {
  const tmpDir = await mkdtemp(join(os.tmpdir(), 'napi-rs-emscripten-cfg-'))
  try {
    const pkgJsonPath = join(tmpDir, 'package.json')
    await writeFile(
      pkgJsonPath,
      JSON.stringify(
        {
          name: '@test/emscripten-cfg',
          version: '1.0.0',
          napi: {
            binaryName: 'demo',
            targets: ['wasm32-unknown-emscripten'],
            wasm: {
              emscripten: {
                environment: 'web,worker',
                stackSizeBytes: 2097152,
                nodeRawFs: false,
                nodeRawSockets: false,
                nodeHostEnv: false,
                jspi: true,
                exnref: false,
                tokioHostedEventLoop: true,
              },
            },
          },
        },
        null,
        2,
      ),
    )

    const config = await readNapiConfig(pkgJsonPath)
    t.deepEqual(config.wasm?.emscripten, {
      environment: 'web,worker',
      stackSizeBytes: 2097152,
      nodeRawFs: false,
      nodeRawSockets: false,
      nodeHostEnv: false,
      jspi: true,
      exnref: false,
      tokioHostedEventLoop: true,
    })
  } finally {
    await rm(tmpDir, { recursive: true, force: true })
  }
})

test('deferred emscripten loader rejects cleanly when wasm instantiation fails', async (t) => {
  const tmpDir = await mkdtemp(join(os.tmpdir(), 'napi-rs-emscripten-err-'))
  try {
    await writeFile(
      join(tmpDir, 'package.json'),
      JSON.stringify({ type: 'module' }),
    )
    const emnapiStubDir = join(tmpDir, 'node_modules', '@emnapi', 'runtime')
    await mkdir(emnapiStubDir, { recursive: true })
    await writeFile(
      join(emnapiStubDir, 'package.json'),
      JSON.stringify({
        name: '@emnapi/runtime',
        type: 'module',
        main: 'index.js',
      }),
    )
    await writeFile(
      join(emnapiStubDir, 'index.js'),
      'export class Context { destroy() {} }\n',
    )
    // Stub Emscripten glue factory that awaits instantiateWasm without rejecting on its own.
    await writeFile(
      join(tmpDir, 'demo.wasm32-emscripten.mjs'),
      `export default function createModule(overrides) {
  return new Promise((resolve) => {
    overrides.instantiateWasm({}, (instance) => resolve({ wasmExports: instance.exports }))
  })
}
`,
    )
    const deferredSource = createEmscriptenDeferredBinding(
      'demo.wasm32-emscripten',
      'wasm32-emscripten',
      false,
    )
    const deferredPath = join(tmpDir, 'demo.emscripten-deferred.js')
    await writeFile(deferredPath, deferredSource)

    const mod = await import(pathToFileURL(deferredPath).href)
    await t.throwsAsync(
      () => mod.createInstance(new Uint8Array([0, 1, 2, 3])),
      { instanceOf: WebAssembly.CompileError },
    )
  } finally {
    await rm(tmpDir, { recursive: true, force: true })
  }
})

test('deferred instantiate cleans up if dispose() runs from a moduleOverrides getter', async (t) => {
  const tmpDir = await mkdtemp(join(os.tmpdir(), 'napi-rs-emscripten-race-'))
  try {
    await writeFile(
      join(tmpDir, 'package.json'),
      JSON.stringify({ type: 'module' }),
    )
    const emnapiStubDir = join(tmpDir, 'node_modules', '@emnapi', 'runtime')
    await mkdir(emnapiStubDir, { recursive: true })
    await writeFile(
      join(emnapiStubDir, 'package.json'),
      JSON.stringify({
        name: '@emnapi/runtime',
        type: 'module',
        main: 'index.js',
      }),
    )
    await writeFile(
      join(emnapiStubDir, 'index.js'),
      `export let destroyed = 0
export class Context {
  destroy() {
    destroyed += 1
  }
}
`,
    )
    await writeFile(
      join(tmpDir, 'demo.wasm32-emscripten.mjs'),
      `export default async function createModule() {
  return {
    wasmExports: {},
    emnapiInit() {
      return { ok: true }
    },
  }
}
`,
    )
    const deferredPath = join(tmpDir, 'demo.emscripten-deferred.js')
    await writeFile(
      deferredPath,
      createEmscriptenDeferredBinding(
        'demo.wasm32-emscripten',
        'wasm32-emscripten',
        false,
      ),
    )

    const mod = await import(pathToFileURL(deferredPath).href)
    const emnapiStub = await import(
      pathToFileURL(join(emnapiStubDir, 'index.js')).href
    )

    let disposePromise: Promise<void> | undefined
    const overrides = {
      get trigger() {
        disposePromise = mod.dispose()
        return true
      },
    }

    await t.throwsAsync(
      () => mod.instantiate(new Uint8Array([0, 1, 2, 3]), overrides),
      { message: /disposed during instantiation/ },
    )
    await disposePromise
    t.is(emnapiStub.destroyed, 1)
  } finally {
    await rm(tmpDir, { recursive: true, force: true })
  }
})

test('collectArtifacts copies complete emscripten artifacts, stages browser.js, and guards stale cleanup', async (t) => {
  const tmpDir = await mkdtemp(join(os.tmpdir(), 'napi-rs-emscripten-art-'))
  try {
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
        fileName.endsWith('.wasm') ||
        fileName.endsWith('.wasm32-emscripten.mjs')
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
        await fileExists(join(tmpDir, 'npm', 'wasm32-emscripten', fileName)),
        `expected npm/wasm32-emscripten/${fileName}`,
      )
      t.true(
        await fileExists(join(tmpDir, fileName)),
        `expected package root ${fileName}`,
      )
    }
    t.true(
      await fileExists(join(tmpDir, 'browser.js')),
      'expected root browser.js to be staged for emscripten-only package',
    )

    // Removing a required file from the authoritative artifact source must fail
    // instead of silently mixing with stale local copies in cwd.
    await rm(join(artifactsDir, 'demo.emscripten-deferred.js'))
    await t.throwsAsync(
      () =>
        collectArtifacts({
          cwd: tmpDir,
          outputDir: artifactsDir,
          npmDir: 'npm',
        }),
      {
        message:
          /Incomplete artifact source found for wasm32-unknown-emscripten/,
      },
    )

    // When artifactsDir holds only the wasm binary and an unrelated browser.js
    // (none of the required Emscripten loader files), lookup must fall through
    // to cwd where the complete loader set lives.
    for (const fileName of emscriptenArtifacts) {
      if (!fileName.endsWith('.wasm')) {
        await rm(join(artifactsDir, fileName), { force: true })
      }
    }
    await writeFile(join(artifactsDir, 'browser.js'), '// unrelated\n')
    for (const fileName of emscriptenArtifacts) {
      const content =
        fileName.endsWith('.wasm') ||
        fileName.endsWith('.wasm32-emscripten.mjs')
          ? `// ${fileName}\n`
          : `/* auto-generated by NAPI-RS */\n// ${fileName}\n`
      await writeFile(join(tmpDir, fileName), content)
    }
    await collectArtifacts({
      cwd: tmpDir,
      outputDir: artifactsDir,
      npmDir: 'npm',
    })
    t.true(
      await fileExists(
        join(tmpDir, 'npm', 'wasm32-emscripten', 'demo.emscripten-deferred.js'),
      ),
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
      await fileExists(join(tmpDir, 'demo.emscripten.mjs')),
      'handwritten file without NAPI-RS banner must not be deleted',
    )
    t.false(
      await fileExists(join(tmpDir, 'demo.emscripten-browser.js')),
      'auto-generated stale emscripten loader should be removed',
    )
    t.true(
      await fileExists(
        join(tmpDir, 'npm', 'linux-x64-gnu', 'demo.linux-x64-gnu.node'),
      ),
    )
  } finally {
    await rm(tmpDir, { recursive: true, force: true })
  }
})

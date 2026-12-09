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
    ['add', 'greet'],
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
  t.true(
    nodeLoader.includes(
      "export const __napiBindingTarget = 'wasm32-emscripten'",
    ),
  )
  t.true(nodeLoader.includes('export async function dispose()'))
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

  const deferredDts = createEmscriptenDeferredBindingTypeDef(
    './demo.emscripten.mjs',
    true,
    'wasm32-emscripten',
  )
  t.true(deferredDts.includes("typeof import('./demo.emscripten.mjs')"))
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
    t.is(pkgJson.browser, 'demo.emscripten-browser.js')
    t.deepEqual(pkgJson.cpu, ['wasm32'])
    t.true(pkgJson.files.includes('demo.wasm32-emscripten.wasm'))
    t.true(pkgJson.files.includes('demo.wasm32-emscripten.mjs'))
    t.true(pkgJson.files.includes('demo.emscripten.mjs'))
    t.true(pkgJson.files.includes('demo.emscripten-browser.js'))
    t.true(pkgJson.files.includes('demo.emscripten-deferred.js'))
    t.is(pkgJson.exports['./workerd'].default, './demo.emscripten-deferred.js')
    t.is(
      pkgJson.exports['./wasm.wasm'].default,
      './demo.wasm32-emscripten.wasm',
    )
    t.truthy(pkgJson.dependencies['@emnapi/runtime'])
    t.is(pkgJson.dependencies['@napi-rs/wasm-runtime'], undefined)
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

test('collectArtifacts copies emscripten artifacts and cleans stale files', async (t) => {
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
            targets: ['wasm32-unknown-emscripten', 'x86_64-unknown-linux-gnu'],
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
      await writeFile(join(artifactsDir, fileName), `// ${fileName}\n`)
    }
    await writeFile(join(artifactsDir, 'demo.linux-x64-gnu.node'), 'native')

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

    // Reconcile when a previously emitted optional emscripten file is absent:
    // stale copies should be cleaned from both npm/wasm32-emscripten and root.
    await rm(join(artifactsDir, 'demo.emscripten-deferred.js'))
    await collectArtifacts({
      cwd: tmpDir,
      outputDir: artifactsDir,
      npmDir: 'npm',
    })
    t.false(
      await fileExists(
        join(tmpDir, 'npm', 'wasm32-emscripten', 'demo.emscripten-deferred.js'),
      ),
    )
    t.false(await fileExists(join(tmpDir, 'demo.emscripten-deferred.js')))

    // Reconcile after removing wasm32-unknown-emscripten from configured targets:
    // stale emscripten files at the package root should be removed.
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
    for (const fileName of emscriptenArtifacts) {
      await rm(join(artifactsDir, fileName), { force: true })
    }
    await collectArtifacts({
      cwd: tmpDir,
      outputDir: artifactsDir,
      npmDir: 'npm',
    })

    for (const fileName of emscriptenArtifacts) {
      t.false(
        await fileExists(join(tmpDir, fileName)),
        `expected stale root ${fileName} to be removed`,
      )
    }
    t.true(
      await fileExists(
        join(tmpDir, 'npm', 'linux-x64-gnu', 'demo.linux-x64-gnu.node'),
      ),
    )
  } finally {
    await rm(tmpDir, { recursive: true, force: true })
  }
})

import ava from 'ava'

import {
  createWasiBinding,
  createWasiBrowserBinding,
  createWasiDeferredBrowserBinding,
  createWasiDeferredBrowserBindingTypeDef,
} from '../templates/load-wasi-template.js'
import { createWasiBrowserWorkerBinding } from '../templates/wasi-worker-template.js'
import {
  appendEmscriptenLoaderDeclarations,
  createEmscriptenBrowserBinding,
  createEmscriptenDeferredBinding,
  createEmscriptenDeferredBindingTypeDef,
  createEmscriptenNodeBinding,
  patchEmscriptenGlueJs,
} from '../templates/load-emscripten-template.js'
import { assertValidJS } from './templates/helpers.js'

const test = ava

// Snapshot tests for full template output

test('createWasiBrowserBinding default', (t) => {
  t.snapshot(createWasiBrowserBinding('test-wasi'))
})

test('createWasiBrowserBinding threaded builds size worker pools from hardwareConcurrency', (t) => {
  const binding = createWasiBrowserBinding(
    'test-wasi',
    4000,
    65536,
    false,
    false, // asyncInit: false — threaded builds still init asynchronously
    false,
    false,
    true,
  )
  t.true(binding.includes('const __asyncWorkPoolSize = 4'))
  t.true(binding.includes('const __workerPoolSize = Math.max('))
  t.true(binding.includes('globalThis.navigator?.hardwareConcurrency ?? 4'))
  // The reuse pool includes the async-work reservation: the async pool
  // draws from the same reuse pool, so without it exhaustion would starve
  // addon thread spawns. No `strict`: at exhaustion the fallback worker
  // boots once the parent returns to its event loop, which is the correct
  // behavior for spawn-and-return workloads.
  t.true(
    binding.includes(
      'reuseWorker: { size: __asyncWorkPoolSize + __workerPoolSize },',
    ),
  )
  t.false(binding.includes('strict'))
  t.true(binding.includes('asyncWorkPoolSize: __asyncWorkPoolSize,'))
  t.true(binding.includes('await __emnapiInstantiateNapiModule('))
  t.false(binding.includes('__emnapiInstantiateNapiModuleSync(__wasmFile'))
})

test('createWasiBrowserBinding threadless keeps sync init and no pool', (t) => {
  const binding = createWasiBrowserBinding(
    'test-wasi',
    4000,
    65536,
    false,
    false,
    false,
    false,
    false,
  )
  t.false(binding.includes('__workerPoolSize'))
  t.false(binding.includes('hardwareConcurrency'))
  t.false(binding.includes('reuseWorker'))
  t.true(binding.includes('asyncWorkPoolSize: 0,'))
  t.true(binding.includes('__emnapiInstantiateNapiModuleSync(__wasmFile'))
})

test('threadless loaders embed the initial memory they are given', (t) => {
  const unshared = `new WebAssembly.Memory({
  initial: 1027,
  maximum: 65536,
})`

  const nodeLoader = createWasiBinding(
    'test',
    '@scope/test',
    1027,
    65536,
    false,
  )
  t.true(nodeLoader.includes(`const __wasmMemory = ${unshared}`))
  t.false(nodeLoader.includes('shared: true'))

  const browserLoader = createWasiBrowserBinding(
    'test-wasi',
    1027,
    65536,
    false,
    false,
    false,
    false,
    false,
  )
  t.true(browserLoader.includes(`const __wasmMemory = ${unshared}`))
  t.false(browserLoader.includes('shared: true'))

  // The deferred loader publishes its descriptor instead of inlining it, and
  // allocates from it in function scope (workerd bans global scope allocation).
  const deferred = createWasiDeferredBrowserBinding('test', 1027, 65536)
  t.true(
    deferred.includes(`export const WASM_MEMORY = Object.freeze({
  initialPages: 1027,
  maximumPages: 65536,`),
  )
  t.true(
    deferred.includes(`    const __allocated = new WebAssembly.Memory({
      initial:
        __options != null && __options.initialMemoryPages !== undefined
          ? __options.initialMemoryPages
          : WASM_MEMORY.initialPages,`),
  )
  t.false(deferred.includes('shared: true'))

  // the threaded loader still gets its own, shared descriptor
  const threaded = createWasiBinding('test', '@scope/test', 16384, 65536, true)
  t.true(
    threaded.includes(`const __sharedMemory = new WebAssembly.Memory({
  initial: 16384,
  maximum: 65536,
  shared: true,
})`),
  )
})

test('createWasiBrowserBinding with errorEvent', (t) => {
  t.snapshot(
    createWasiBrowserBinding(
      'test-wasi',
      4000,
      65536,
      false,
      false,
      false,
      true,
    ),
  )
})

test('createWasiBrowserBinding with errorEvent and fs', (t) => {
  t.snapshot(
    createWasiBrowserBinding(
      'test-wasi',
      4000,
      65536,
      true,
      false,
      false,
      true,
    ),
  )
})

test('createWasiBrowserBinding with asyncRuntime hosts', (t) => {
  t.snapshot(
    createWasiBrowserBinding(
      'test-wasi',
      4000,
      65536,
      false,
      false,
      false,
      false,
      false,
      'wasm32-wasip1',
      true,
    ),
  )
})

// The deferred loader is the published `./workerd` entry and the only loader
// whose module namespace is part of the package's public API, so its bytes get
// the same snapshot treatment as the browser loaders'.
test('createWasiDeferredBrowserBinding default', (t) => {
  t.snapshot(createWasiDeferredBrowserBinding('test-wasi'))
})

test('createWasiDeferredBrowserBinding with async-runtime hosts and buffer', (t) => {
  t.snapshot(
    createWasiDeferredBrowserBinding(
      'test-wasi',
      1027,
      65536,
      true,
      'wasm32-wasip1',
      true,
    ),
  )
})

test('createWasiDeferredBrowserBindingTypeDef', (t) => {
  t.snapshot(createWasiDeferredBrowserBindingTypeDef('./test-wasi.wasip1.cjs'))
})

test('createWasiBrowserWorkerBinding default', (t) => {
  t.snapshot(createWasiBrowserWorkerBinding(false, false))
})

test('createWasiBrowserWorkerBinding with errorEvent', (t) => {
  t.snapshot(createWasiBrowserWorkerBinding(false, true))
})

test('createWasiBrowserWorkerBinding with errorEvent and fs', (t) => {
  t.snapshot(createWasiBrowserWorkerBinding(true, true))
})

const browserBindingCases: Array<{
  name: string
  args: Parameters<typeof createWasiBrowserBinding>
}> = [
  { name: 'default', args: ['test'] },
  { name: 'fs', args: ['test', 4000, 65536, true] },
  { name: 'asyncInit', args: ['test', 4000, 65536, false, true] },
  { name: 'buffer', args: ['test', 4000, 65536, false, false, true] },
  {
    name: 'errorEvent',
    args: ['test', 4000, 65536, false, false, false, true],
  },
  {
    name: 'fs + errorEvent',
    args: ['test', 4000, 65536, true, false, false, true],
  },
  { name: 'fs + buffer', args: ['test', 4000, 65536, true, false, true] },
  {
    name: 'fs + buffer + errorEvent',
    args: ['test', 4000, 65536, true, false, true, true],
  },
  {
    name: 'asyncInit + errorEvent',
    args: ['test', 4000, 65536, false, true, false, true],
  },
  { name: 'all options', args: ['test', 4000, 65536, true, true, true, true] },
  {
    name: 'asyncRuntime',
    args: [
      'test',
      4000,
      65536,
      false,
      false,
      false,
      false,
      true,
      'wasm32-wasi',
      true,
    ],
  },
  {
    name: 'all options + asyncRuntime',
    args: [
      'test',
      4000,
      65536,
      true,
      true,
      true,
      true,
      true,
      'wasm32-wasi',
      true,
    ],
  },
]

for (const { name, args } of browserBindingCases) {
  test(`createWasiBrowserBinding syntax valid: ${name}`, (t) => {
    assertValidJS(t, createWasiBrowserBinding(...args), name)
  })
}

const workerBindingCases: Array<{
  name: string
  args: Parameters<typeof createWasiBrowserWorkerBinding>
}> = [
  { name: 'default', args: [false, false] },
  { name: 'fs', args: [true, false] },
  { name: 'errorEvent', args: [false, true] },
  { name: 'fs + errorEvent', args: [true, true] },
]

for (const { name, args } of workerBindingCases) {
  test(`createWasiBrowserWorkerBinding syntax valid: ${name}`, (t) => {
    assertValidJS(t, createWasiBrowserWorkerBinding(...args), name)
  })
}

// wasm32-unknown-emscripten loaders

for (const asyncRuntime of [false, true]) {
  const label = asyncRuntime ? 'with asyncRuntime hosts' : 'default'
  test(`createEmscriptenNodeBinding ${label}`, (t) => {
    const code = createEmscriptenNodeBinding(
      'demo.wasm32-emscripten',
      ['add', 'readFileSync'],
      'wasm32-emscripten',
      asyncRuntime,
    )
    assertValidJS(t, code, 'node')
    t.snapshot(code)
  })

  test(`createEmscriptenBrowserBinding ${label}`, (t) => {
    const code = createEmscriptenBrowserBinding(
      'demo.wasm32-emscripten',
      ['add'],
      'wasm32-emscripten',
      asyncRuntime,
    )
    assertValidJS(t, code, 'browser')
    t.snapshot(code)
  })

  test(`createEmscriptenDeferredBinding ${label}`, (t) => {
    const code = createEmscriptenDeferredBinding(
      'demo.wasm32-emscripten',
      'wasm32-emscripten',
      asyncRuntime,
    )
    assertValidJS(t, code, 'deferred')
    t.snapshot(code)
  })
}

test('createEmscriptenDeferredBindingTypeDef', (t) => {
  t.snapshot(
    createEmscriptenDeferredBindingTypeDef(
      './demo.emscripten.mjs',
      true,
      'wasm32-emscripten',
    ),
  )
})

test('appendEmscriptenLoaderDeclarations adds the loader exports', (t) => {
  t.snapshot(
    appendEmscriptenLoaderDeclarations(
      'export declare function add(a: number, b: number): number\n',
      './demo.emscripten.mjs',
    ),
  )
})

test('patchEmscriptenGlueJs patches readable and minified glue', (t) => {
  const readable = [
    'const { createRequire } = await import("node:module");',
    'var require = createRequire(import.meta.url);',
    'var _scriptName = import.meta.url;',
    'wasmBinaryFile = locateFile("my_crate.wasm");',
    "var fallback = 'my_crate.wasm';",
    'if (globalThis.setImmediate) {',
    '  emSetImmediate = setImmediateWrapped;',
    '} else if (globalThis.addEventListener) {',
    "  addEventListener('message', __setImmediate_cb, true);",
    '};',
    'setImmediateWrapped.pending = new Map();',
  ].join('\n')
  const minified =
    'var require=createRequire(import.meta.url);var _scriptName=import.meta.url;if(globalThis.setImmediate){emSetImmediate=setImmediateWrapped}else if(globalThis.addEventListener){addEventListener("message",__setImmediate_cb,true)}setImmediateWrapped.pending=new Map;locateFile("my_crate.wasm");'
  for (const source of [readable, minified]) {
    const warnings: string[] = []
    const patched = patchEmscriptenGlueJs(
      source,
      'my_crate.wasm',
      'my-addon.wasm32-emscripten.wasm',
      (message) => warnings.push(message),
    )
    t.deepEqual(warnings, [])
    t.false(patched.includes('my_crate.wasm'))
    t.snapshot(patched)
  }
})

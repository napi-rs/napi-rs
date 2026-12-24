import { spawnSync } from 'node:child_process'
import { mkdir, mkdtemp, rm, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { pathToFileURL } from 'node:url'
import { runInNewContext } from 'node:vm'

import test, { type ExecutionContext } from 'ava'

import {
  assertEmscriptenLoaderIdentsFree,
  createEmscriptenDeferredBinding,
  createEmscriptenNodeBinding,
  patchEmscriptenGlueJs,
} from '../../templates/load-emscripten-template.js'

test('emscripten loaders reject exports that clash with their own export names', (t) => {
  for (const ident of [
    '__napiModule',
    '__napiDispose',
    'default',
    '__napiDefault',
  ]) {
    t.throws(() => assertEmscriptenLoaderIdentsFree([ident]), {
      message: new RegExp(`\`${ident}\` is reserved`),
    })
    t.throws(() => createEmscriptenNodeBinding('demo', [ident]))
  }
  t.notThrows(() =>
    assertEmscriptenLoaderIdentsFree(['add', 'readFileSync', '__napiExports']),
  )
})

// Addon exports are exported through aliases, so one named like a global the
// loader uses does not shadow it.
test('eager emscripten loader exports names that the loader itself uses', async (t) => {
  const idents = ['Object', 'Promise', 'URL', 'WebAssembly', 'fetch']
  const dir = await writeEmscriptenFixture(
    t,
    `export default async function createModule() {
  return { emnapiInit() { return { ${idents.map((ident) => `${ident}: '${ident}'`).join(', ')} } } }
}
`,
  )
  const loaderPath = join(dir, 'demo.emscripten.mjs')
  await writeFile(
    loaderPath,
    createEmscriptenNodeBinding('demo.wasm32-emscripten', idents),
  )
  const mod = await import(pathToFileURL(loaderPath).href)
  for (const ident of idents) {
    t.is(mod[ident], ident)
  }
})

test('patchEmscriptenGlueJs warns when a setImmediate anchor is missing', (t) => {
  const warnings: string[] = []
  const source = 'var setImmediateWrapped = () => {};'
  t.is(
    patchEmscriptenGlueJs(source, 'a.wasm', 'a.wasm', (message) =>
      warnings.push(message),
    ),
    source,
  )
  t.is(warnings.length, 2)
  // Glue without `emscripten_set_immediate` needs no patch and no warning.
  t.is(
    patchEmscriptenGlueJs('var x = 1', 'a.wasm', 'a.wasm', (message) =>
      t.fail(message),
    ),
    'var x = 1',
  )
})

// Runs the patched scheduler choice of the glue in a fresh realm with the
// given globals, and reports which `emSetImmediate` it picked. Like the real
// glue, it declares `emClearImmediate` and sets it only on the `setImmediate`
// path, or leaves it out when nothing clears an immediate.
async function pickEmscriptenSetImmediate(
  globals: Record<string, unknown>,
  declaresClear = true,
) {
  const glue = patchEmscriptenGlueJs(
    [
      'var setImmediateWrapped = (func) => setImmediate(func);',
      'var emSetImmediate;',
      ...(declaresClear ? ['var emClearImmediate;'] : []),
      'if (globalThis.setImmediate) {',
      '  emSetImmediate = setImmediateWrapped;',
      '  emClearImmediate = () => false;',
      '} else if (globalThis.addEventListener) {',
      "  addEventListener('message', () => {}, true);",
      '};',
      'setImmediateWrapped.pending = new Map();',
      '({ wrapped: emSetImmediate === setImmediateWrapped, set: emSetImmediate, clear: emClearImmediate })',
    ].join('\n'),
    'a.wasm',
    'a.wasm',
  )
  return runInNewContext(glue, { setTimeout, clearTimeout, ...globals }) as {
    wrapped: boolean
    set: (func: () => void) => number
    clear: (id: number) => boolean
  }
}

test('patched emscripten glue schedules immediates on a MessageChannel without setImmediate and in workerd', async (t) => {
  const node = await pickEmscriptenSetImmediate({ setImmediate })
  t.true(node.wrapped)

  // A page never gets the glue's own `message` listener: it is never removed,
  // so it would keep every disposed instance alive.
  const pageListeners: unknown[] = []
  for (const [globals, declaresClear] of [
    [{ MessageChannel }, true],
    [{ MessageChannel }, false],
    [
      {
        MessageChannel,
        window: {},
        addEventListener: (...args: unknown[]) => pageListeners.push(args),
      },
      true,
    ],
    [
      {
        MessageChannel,
        setImmediate,
        navigator: { userAgent: 'Cloudflare-Workers' },
      },
      true,
    ],
  ] as const) {
    const picked = await pickEmscriptenSetImmediate(globals, declaresClear)
    t.false(picked.wrapped)
    const order: string[] = []
    await new Promise<void>((resolve) => {
      picked.set(() => order.push('a'))
      const cleared = picked.set(() => order.push('cleared'))
      picked.set(() => {
        order.push('b')
        resolve()
      })
      t.true(picked.clear(cleared))
      t.false(picked.clear(cleared))
    })
    t.deepEqual(order, ['a', 'b'])
  }
  t.deepEqual(pageListeners, [])

  // Without a channel, it still works on timers.
  const timers = await pickEmscriptenSetImmediate({})
  t.false(timers.wrapped)
  await new Promise<void>((resolve) => timers.set(resolve))
  t.true(timers.clear(timers.set(() => t.fail())))
})

// A directory with a stub `@emnapi/runtime` and `glueSource` as the glue.
async function writeEmscriptenFixture(t: ExecutionContext, glueSource: string) {
  const tmpDir = await mkdtemp(join(tmpdir(), 'napi-rs-emscripten-'))
  t.teardown(() => rm(tmpDir, { recursive: true, force: true }))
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
    'export let destroyed = 0\nexport let aborted = 0\nexport let suppressed = 0\nexport class Context {\n  suppressDestroy() {\n    suppressed += 1\n  }\n  destroy() {\n    destroyed += 1\n  }\n  abort() {\n    aborted += 1\n  }\n}\n',
  )
  await writeFile(join(tmpDir, 'demo.wasm32-emscripten.mjs'), glueSource)
  return tmpDir
}

/**
 * Import a deferred Emscripten loader whose glue is `glueSource`, with a
 * stub `@emnapi/runtime` that counts `Context.destroy()` and `abort()` calls.
 */
async function importDeferredEmscriptenLoader(
  t: ExecutionContext,
  glueSource: string,
) {
  const tmpDir = await writeEmscriptenFixture(t, glueSource)
  const emnapiStubDir = join(tmpDir, 'node_modules', '@emnapi', 'runtime')
  const deferredPath = join(tmpDir, 'demo.emscripten-deferred.js')
  await writeFile(
    deferredPath,
    createEmscriptenDeferredBinding(
      'demo.wasm32-emscripten',
      'wasm32-emscripten',
    ),
  )
  return {
    mod: await import(pathToFileURL(deferredPath).href),
    emnapiStub: await import(
      pathToFileURL(join(emnapiStubDir, 'index.js')).href
    ),
  }
}

test('deferred emscripten instantiate fails if dispose() runs before it settles', async (t) => {
  const { mod, emnapiStub } = await importDeferredEmscriptenLoader(
    t,
    `const hook = (value) => () => value
export default async function createModule() {
  return {
    _napi_prepare_wasm_env_cleanup_begin: hook(0),
    _napi_prepare_wasm_env_cleanup_finish: hook(0),
    _napi_wasm_env_cleanup_pending: hook(0),
    _napi_wasm_async_work_pending: hook(0),
    _napi_wasm_cancel_pending_async_work: hook(0),
    _napi_wasm_runtime_work_pending: hook(0),
    emnapiInit() { return { ok: true } },
  }
}
`,
  )
  const pending = mod.instantiate(new Uint8Array([0, 1, 2, 3]))
  await mod.dispose()
  await t.throwsAsync(() => pending, {
    message: /disposed during instantiation/,
  })
  t.is(emnapiStub.destroyed, 1)
})

// emnapi adds a `beforeExit` listener per context, and Node.js warns past 10.
// Serial, because other tests add listeners too.
test.serial(
  'deferred emscripten instances share one beforeExit listener',
  async (t) => {
    const { mod, emnapiStub } = await importDeferredEmscriptenLoader(
      t,
      `const hook = (value) => () => value
export default async function createModule() {
  return {
    _napi_prepare_wasm_env_cleanup_begin: hook(0),
    _napi_prepare_wasm_env_cleanup_finish: hook(0),
    _napi_wasm_env_cleanup_pending: hook(0),
    _napi_wasm_async_work_pending: hook(0),
    _napi_wasm_cancel_pending_async_work: hook(0),
    _napi_wasm_runtime_work_pending: hook(0),
    emnapiInit() { return { ok: true } },
  }
}
`,
    )
    const before = process.listenerCount('beforeExit')
    const instances = await Promise.all(
      [1, 2, 3].map(() => mod.createInstance(new Uint8Array([0, 1, 2, 3]))),
    )
    t.is(process.listenerCount('beforeExit'), before + 1)
    t.is(emnapiStub.suppressed, 3)
    await Promise.all(instances.map((instance) => instance.dispose()))
    t.is(process.listenerCount('beforeExit'), before)
  },
)

// An `exit` listener can still call the addon. emnapi's own destroy at
// `beforeExit` ran before it, and freed the env under that call.
test('emscripten contexts are destroyed after the exit listeners', async (t) => {
  const dir = await writeEmscriptenFixture(
    t,
    `const hook = (value) => () => value
export default async function createModule() {
  return {
    _napi_prepare_wasm_env_cleanup_begin: hook(0),
    _napi_prepare_wasm_env_cleanup_finish: hook(0),
    _napi_wasm_env_cleanup_pending: hook(0),
    _napi_wasm_async_work_pending: hook(0),
    _napi_wasm_cancel_pending_async_work: hook(0),
    _napi_wasm_runtime_work_pending: hook(0),
    emnapiInit() { return { ok: true } },
  }
}
`,
  )
  await writeFile(
    join(dir, 'demo.emscripten-deferred.js'),
    createEmscriptenDeferredBinding(
      'demo.wasm32-emscripten',
      'wasm32-emscripten',
    ),
  )
  await writeFile(
    join(dir, 'main.mjs'),
    `import { Context } from '@emnapi/runtime'
import { createInstance } from './demo.emscripten-deferred.js'
Context.prototype.destroy = () => console.log('destroy')
await createInstance(new Uint8Array([0, 1, 2, 3]))
process.on('exit', () => console.log('exit listener'))
`,
  )
  const result = spawnSync(process.execPath, ['main.mjs'], {
    cwd: dir,
    encoding: 'utf8',
  })
  t.is(result.stderr, '')
  t.is(result.stdout, 'exit listener\ndestroy\n')
})

// A host can guard the wasm exports so that, after a trap, every call returns
// `undefined` instead of entering the broken instance (as `@rolldown/workerd`
// does). A trap while dispose() waits for runtime work must still end the wait.
test('deferred emscripten dispose finishes when the instance traps while it waits', async (t) => {
  const { mod, emnapiStub } = await importDeferredEmscriptenLoader(
    t,
    `let trapped = false
const hook = (value) => () => (trapped ? undefined : value)
export default async function createModule() {
  return {
    _napi_prepare_wasm_env_cleanup_begin: hook(1),
    _napi_prepare_wasm_env_cleanup_finish: hook(0),
    _napi_wasm_env_cleanup_pending: hook(0),
    _napi_wasm_async_work_pending: hook(0),
    _napi_wasm_cancel_pending_async_work: hook(0),
    _napi_wasm_runtime_work_pending() {
      if (trapped) return undefined
      trapped = true
      return 1
    },
    emnapiInit() { return {} },
  }
}
`,
  )
  const instance = await mod.createInstance(new Uint8Array([0, 1, 2, 3]))
  let timer: NodeJS.Timeout | undefined
  const result = await Promise.race([
    instance.dispose().then(() => 'disposed'),
    new Promise((resolve) => {
      timer = setTimeout(resolve, 1000, 'still waiting')
    }),
  ])
  clearTimeout(timer)
  t.is(result, 'disposed')
  t.is(emnapiStub.destroyed, 1)
})

// A count that never reaches zero must not hold dispose() forever.
test('deferred emscripten dispose gives up on cleanup that never finishes', async (t) => {
  const { mod, emnapiStub } = await importDeferredEmscriptenLoader(
    t,
    `const hook = (value) => () => value
export default async function createModule() {
  return {
    _napi_prepare_wasm_env_cleanup_begin: hook(0),
    _napi_prepare_wasm_env_cleanup_finish: hook(0),
    _napi_wasm_env_cleanup_pending: hook(1),
    _napi_wasm_async_work_pending: hook(0),
    _napi_wasm_cancel_pending_async_work: hook(0),
    _napi_wasm_runtime_work_pending: hook(0),
    emnapiInit() { return {} },
  }
}
`,
  )
  const instance = await mod.createInstance(new Uint8Array([0, 1, 2, 3]))
  await t.throwsAsync(() => instance.dispose(), {
    message: /still pending after 128 turns/,
  })
  t.is(emnapiStub.destroyed, 1)
})

// After a trap the instance's state can be inconsistent, so the drain must not
// enter it again, even though each call it makes would fail safely. Neither may
// `Context.destroy()`, which runs the cleanup hooks inside the instance.
test('deferred emscripten dispose stops calling into the instance after a trap', async (t) => {
  const calls: string[] = []
  ;(globalThis as any).__napiDemoCalls = calls
  t.teardown(() => delete (globalThis as any).__napiDemoCalls)
  const { mod, emnapiStub } = await importDeferredEmscriptenLoader(
    t,
    `const hook = (name, value) => () => (globalThis.__napiDemoCalls.push(name), value)
export default async function createModule() {
  return {
    _napi_prepare_wasm_env_cleanup_begin() {
      globalThis.__napiDemoCalls.push('begin')
      throw new WebAssembly.RuntimeError('unreachable')
    },
    _napi_prepare_wasm_env_cleanup_finish: hook('finish', 0),
    _napi_wasm_env_cleanup_pending: hook('env', 0),
    _napi_wasm_async_work_pending: hook('async', 0),
    _napi_wasm_cancel_pending_async_work: hook('cancel', 0),
    _napi_wasm_runtime_work_pending: hook('runtime', 0),
    emnapiInit() { return {} },
  }
}
`,
  )
  const instance = await mod.createInstance(new Uint8Array([0, 1, 2, 3]))
  await instance.dispose()
  t.deepEqual(calls, ['async', 'begin'])
  t.is(emnapiStub.destroyed, 0)
  t.is(emnapiStub.aborted, 1)
})

test('deferred emscripten dispose() called during a disposal waits for it', async (t) => {
  const state = { pending: 1 }
  ;(globalThis as any).__napiDemoState = state
  t.teardown(() => delete (globalThis as any).__napiDemoState)
  const { mod, emnapiStub } = await importDeferredEmscriptenLoader(
    t,
    `const hook = (value) => () => value
export default async function createModule() {
  return {
    _napi_prepare_wasm_env_cleanup_begin: hook(1),
    _napi_prepare_wasm_env_cleanup_finish: hook(0),
    _napi_wasm_env_cleanup_pending: hook(0),
    _napi_wasm_async_work_pending: hook(0),
    _napi_wasm_cancel_pending_async_work: hook(0),
    _napi_wasm_runtime_work_pending: () => globalThis.__napiDemoState.pending,
    emnapiInit() { return {} },
  }
}
`,
  )
  await mod.instantiate(new Uint8Array([0, 1, 2, 3]))
  const settled: string[] = []
  const first = mod.dispose().then(() => settled.push('first'))
  const second = mod.dispose().then(() => settled.push('second'))
  await new Promise((resolve) => setTimeout(resolve, 20))
  t.deepEqual(settled, [])
  state.pending = 0
  await Promise.all([first, second])
  t.is(emnapiStub.destroyed, 1)
  // Nothing is left to dispose afterwards.
  await mod.dispose()
  t.is(emnapiStub.destroyed, 1)
})

// Glue that instantiates through `Module.instantiateWasm`, as Emscripten's does,
// and reads `instance.exports` in `receiveInstance`.
const INSTANTIATING_EMSCRIPTEN_GLUE = `const hook = (value) => () => value
export default function createModule(Module) {
  return new Promise((resolve) => {
    Module.instantiateWasm({}, (instance) => {
      instance.exports
      resolve({
        _napi_prepare_wasm_env_cleanup_begin: hook(0),
        _napi_prepare_wasm_env_cleanup_finish: hook(0),
        _napi_wasm_env_cleanup_pending: hook(0),
        _napi_wasm_async_work_pending: hook(0),
        _napi_wasm_cancel_pending_async_work: hook(0),
        _napi_wasm_runtime_work_pending: hook(0),
        emnapiInit() { return { ok: true } },
      })
    })
  })
}
`

test('deferred emscripten createInstance rejects when a custom instantiateWasm rejects', async (t) => {
  t.timeout(10_000)
  const { mod, emnapiStub } = await importDeferredEmscriptenLoader(
    t,
    INSTANTIATING_EMSCRIPTEN_GLUE,
  )
  await t.throwsAsync(
    () =>
      mod.createInstance(new Uint8Array([0, 1, 2, 3]), {
        instantiateWasm: () => Promise.reject(new Error('instantiate failed')),
      }),
    { message: 'instantiate failed' },
  )
  t.is(emnapiStub.destroyed, 1)
})

test('deferred emscripten createInstance needs no wasm source with a custom instantiateWasm', async (t) => {
  t.timeout(10_000)
  const { mod } = await importDeferredEmscriptenLoader(
    t,
    INSTANTIATING_EMSCRIPTEN_GLUE,
  )
  const instance = await mod.createInstance(undefined, {
    instantiateWasm: (
      _imports: unknown,
      receiveInstance: (instance: unknown) => void,
    ) => {
      receiveInstance({ exports: {} })
      return {}
    },
  })
  t.true(instance.exports.ok)
  await instance.dispose()
})

test('deferred emscripten createInstance takes a WebAssembly.Module from another realm', async (t) => {
  t.timeout(10_000)
  const { mod } = await importDeferredEmscriptenLoader(
    t,
    INSTANTIATING_EMSCRIPTEN_GLUE,
  )
  const foreignModule = runInNewContext(
    'new WebAssembly.Module(new Uint8Array([0, 97, 115, 109, 1, 0, 0, 0]))',
  )
  t.false(foreignModule instanceof WebAssembly.Module)
  const instance = await mod.createInstance(foreignModule)
  t.true(instance.exports.ok)
  await instance.dispose()
})

test('deferred emscripten dispose() also waits for the disposal of an earlier instance', async (t) => {
  const state = { created: 0, pending: [1, 0] }
  ;(globalThis as any).__napiDemoDisposalState = state
  t.teardown(() => delete (globalThis as any).__napiDemoDisposalState)
  const { mod } = await importDeferredEmscriptenLoader(
    t,
    `const hook = (value) => () => value
export default async function createModule() {
  const id = globalThis.__napiDemoDisposalState.created++
  return {
    _napi_prepare_wasm_env_cleanup_begin: hook(1),
    _napi_prepare_wasm_env_cleanup_finish: hook(0),
    _napi_wasm_env_cleanup_pending: hook(0),
    _napi_wasm_async_work_pending: hook(0),
    _napi_wasm_cancel_pending_async_work: hook(0),
    _napi_wasm_runtime_work_pending: () => globalThis.__napiDemoDisposalState.pending[id],
    emnapiInit() { return {} },
  }
}
`,
  )
  await mod.instantiate(new Uint8Array([0, 1, 2, 3]))
  const first = mod.dispose()
  await mod.instantiate(new Uint8Array([0, 1, 2, 3]))
  let secondSettled = false
  const second = mod.dispose().then(() => {
    secondSettled = true
  })
  await new Promise((resolve) => setTimeout(resolve, 20))
  t.false(secondSettled)
  state.pending[0] = 0
  await Promise.all([first, second])
})

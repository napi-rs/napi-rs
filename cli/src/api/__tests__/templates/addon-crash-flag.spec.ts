import test from 'ava'

import {
  createWasiBinding,
  createWasiBrowserBinding,
} from '../../templates/load-wasi-template.js'
import { assertValidJS, generatedFunction } from './helpers.js'

/**
 * The Node loader's view capture and worker creation, over a real shared wasm
 * memory and a stub `Worker` that keeps its options.
 */
function createNodeLoaderAddonCrashFlag() {
  const code = createWasiBinding('test', '@scope/test')
  const created: Array<{ filename: string; options: any }> = []
  class StubWorker {
    constructor(filename: string, options: unknown) {
      created.push({ filename, options })
    }
  }
  const loader = new Function(
    'Worker',
    `
const __sharedMemory = new WebAssembly.Memory({ initial: 1, maximum: 2, shared: true })
const __hostRoot = '/'
const __rootDir = '/'
const __wasiThreadCrashFlag = new Int32Array(new SharedArrayBuffer(4))
const __wasiThreadCrashReport = new SharedArrayBuffer(16)
let __wasiAddonCrashFlag
${generatedFunction(code, '__captureWasiAddonCrashFlag')}
${generatedFunction(code, '__getWasiWorkerExecArgv')}
${generatedFunction(code, '__createWasiWorker')}
return {
  memory: __sharedMemory,
  capture: __captureWasiAddonCrashFlag,
  createWorker: __createWasiWorker,
  view: () => __wasiAddonCrashFlag,
}
`,
  )(StubWorker) as {
    memory: WebAssembly.Memory
    capture: (instance: unknown) => void
    createWorker: (filename: string) => unknown
    view: () => Int32Array | undefined
  }
  return { code, created, ...loader }
}

test('node WASI loader reads the addon crash flag address before registration', (t) => {
  const { code } = createNodeLoaderAddonCrashFlag()
  const beforeInit = code.slice(code.indexOf('    beforeInit({ instance }) {'))
  const capture = beforeInit.indexOf('__captureWasiAddonCrashFlag(instance)')
  t.true(capture > 0)
  t.true(capture < beforeInit.indexOf("name.startsWith('__napi_register__')"))
  t.true(
    generatedFunction(code, '__createWasiWorker').includes(
      'addonCrashFlag: __wasiAddonCrashFlag,',
    ),
  )
  // The threadless loader has no workers and reads nothing.
  const threadless = createWasiBinding(
    'test',
    '@scope/test',
    4000,
    65536,
    false,
  )
  t.false(threadless.includes('__captureWasiAddonCrashFlag'))
  t.false(threadless.includes('napi_wasm_thread_crash_flag_address'))
})

test('node WASI loader passes each pool worker a view of the addon crash flag', (t) => {
  const loader = createNodeLoaderAddonCrashFlag()
  // Before the capture (or for an addon built with an older napi): no view.
  loader.createWorker('/w.mjs')
  t.is(loader.created[0].options.workerData.addonCrashFlag, undefined)

  loader.capture({
    exports: { napi_wasm_thread_crash_flag_address: () => 1024 },
  })
  const view = loader.view()
  t.true(view instanceof Int32Array)
  t.is(view!.buffer, loader.memory.buffer)
  t.is(view!.byteOffset, 1024)
  t.is(view!.length, 1)
  loader.createWorker('/w.mjs')
  t.is(loader.created[1].options.workerData.addonCrashFlag, view)
  t.is(
    loader.created[1].options.workerData.crashFlag instanceof Int32Array,
    true,
  )
  // The worker's store lands in the word the addon reads.
  Atomics.store(view!, 0, 1)
  t.is(Atomics.load(new Int32Array(loader.memory.buffer), 256), 1)

  // Addresses the loader cannot trust are ignored.
  for (const exports of [
    {},
    { napi_wasm_thread_crash_flag_address: 1024 },
    { napi_wasm_thread_crash_flag_address: () => 0 },
    { napi_wasm_thread_crash_flag_address: () => 1026 },
    { napi_wasm_thread_crash_flag_address: () => 65536 },
    { napi_wasm_thread_crash_flag_address: () => -4 },
    {
      napi_wasm_thread_crash_flag_address() {
        throw new Error('boom')
      },
    },
  ]) {
    const fresh = createNodeLoaderAddonCrashFlag()
    t.notThrows(() => fresh.capture({ exports }))
    t.is(fresh.view(), undefined)
  }
})

// The browser pool is created before the wasm is instantiated, so its workers
// receive the loader crash flag and report right in `onCreateWorker`, and the
// addon crash flag view once the instance exists; a worker created later gets
// all three in one message. A browser Worker has no workerData.
test('browser WASI loader posts crash flags and addon view to every pool worker', (t) => {
  const code = createWasiBrowserBinding(
    'test-wasi',
    4000,
    65536,
    false,
    false,
    false,
    false,
    true,
  )
  assertValidJS(t, code, 'browser threads')
  const beforeInitStart = code.indexOf(
    '    beforeInit({ instance }) {\n      __napiInstance = instance\n',
  )
  t.true(beforeInitStart > 0)
  const beforeInitBody = code.slice(
    code.indexOf('      __napiInstance = instance\n', beforeInitStart),
    code.indexOf(
      '      for (const name of Object.keys(instance.exports)) {',
      beforeInitStart,
    ),
  )
  t.true(beforeInitBody.includes('__captureWasiAddonCrashFlag(instance)'))
  t.true(code.includes('__shareWasiCrashFlags(worker)\n'))
  t.true(code.includes("worker.addEventListener('error',"))
  t.true(code.includes("worker.addEventListener('messageerror',"))

  const posted: Array<[string, Record<string, unknown>]> = []
  const run = new Function(
    'posted',
    `
const __sharedMemory = new WebAssembly.Memory({ initial: 1, maximum: 1, shared: true })
const __wasiWorkers = new Set()
const __wasiThreadCrashFlag = new Int32Array(new SharedArrayBuffer(4))
const __wasiThreadCrashReport = new SharedArrayBuffer(4096)
let __napiInstance
${generatedFunction(code, '__captureWasiAddonCrashFlag')}
${generatedFunction(code, '__shareWasiCrashFlags')}
${generatedFunction(code, '__shareWasiAddonCrashFlag')}
let __wasiAddonCrashFlag
function onCreateWorker(name) {
  const worker = {
    postMessage(message) {
      posted.push([name, message])
    },
  }
  __wasiWorkers.add(worker)
  __shareWasiCrashFlags(worker)
  return worker
}
function beforeInit({ instance }) {
${beforeInitBody}
}
onCreateWorker('pool-1')
onCreateWorker('pool-2')
beforeInit({ instance: { exports: { napi_wasm_thread_crash_flag_address: () => 512 } } })
onCreateWorker('later')
return {
  memory: __sharedMemory,
  view: __wasiAddonCrashFlag,
  crashFlag: __wasiThreadCrashFlag,
  crashReport: __wasiThreadCrashReport,
}
`,
  )
  const { memory, view, crashFlag, crashReport } = run(posted)
  t.true(view instanceof Int32Array)
  t.is(view.buffer, memory.buffer)
  t.is(view.byteOffset, 512)
  t.deepEqual(
    posted.map(([name]) => name),
    ['pool-1', 'pool-2', 'pool-1', 'pool-2', 'later'],
  )
  // Initial pool workers first receive loader crash flag + report, then addon view in beforeInit.
  for (const [, message] of posted.slice(0, 2)) {
    t.deepEqual(Object.keys(message), [
      '__napiRsCrashFlag',
      '__napiRsCrashReport',
    ])
    t.is(message.__napiRsCrashFlag, crashFlag)
    t.is(message.__napiRsCrashReport, crashReport)
  }
  for (const [, message] of posted.slice(2, 4)) {
    t.deepEqual(Object.keys(message), ['__napiRsAddonCrashFlag'])
    t.is(message.__napiRsAddonCrashFlag, view)
  }
  // Workers created after beforeInit receive all three in a single message.
  t.deepEqual(Object.keys(posted[4][1]), [
    '__napiRsCrashFlag',
    '__napiRsCrashReport',
    '__napiRsAddonCrashFlag',
  ])
  t.is(posted[4][1].__napiRsCrashFlag, crashFlag)
  t.is(posted[4][1].__napiRsCrashReport, crashReport)
  t.is(posted[4][1].__napiRsAddonCrashFlag, view)

  // The threadless browser loader has no workers.
  const threadless = createWasiBrowserBinding(
    'test-wasi',
    4000,
    65536,
    false,
    false,
    false,
    false,
    false,
  )
  t.false(threadless.includes('__captureWasiAddonCrashFlag'))
  t.false(threadless.includes('__shareWasiCrashFlags'))
  t.false(threadless.includes('__shareWasiAddonCrashFlag'))
})

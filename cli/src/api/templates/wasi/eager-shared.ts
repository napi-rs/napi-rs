// Loader text that the Node and the browser eager loader have in common.

const wasmMemoryName = (threads: boolean) =>
  threads ? '__sharedMemory' : '__wasmMemory'

export const createWasmMemory = (
  threads: boolean,
  initialMemory: number,
  maximumMemory: number,
) =>
  `const ${wasmMemoryName(threads)} = new WebAssembly.Memory({
  initial: ${initialMemory},
  maximum: ${maximumMemory},
${threads ? '  shared: true,\n' : ''}\
})`

// The threaded loader has the thread crash latch, whose disposal releases
// the host timers it tracks. See `__trackCurrentThreadHostTimers`.
export const createHostInstall = (asyncRuntime: boolean, threads: boolean) =>
  asyncRuntime
    ? `  __currentThreadHostsDisposer = __installCurrentThreadHosts(
    ${threads ? '__trackCurrentThreadHostTimers(__napiModule.exports)' : '__napiModule.exports'},
  )
`
    : ''

// The threaded context defers emnapi's calls into wasm through
// `__wasiSetImmediate`, which a crash disposal closes.
export const createEmnapiContextOptions = (threads: boolean) =>
  threads
    ? '{ autoDestroy: false, features: { setImmediate: __wasiSetImmediate } }'
    : '{ autoDestroy: false }'

// Which archive a build links decides who implements async work and
// threadsafe functions — see `emnapi_link_library` in
// `crates/build/src/wasi.rs`. Without threads it is `emnapi-basic-napi-rs`,
// the "basic" model: both stay wasm imports, and the `@emnapi/core`
// JavaScript plugins below are what resolves them; without the plugins
// instantiation fails with a LinkError naming the missing import. With
// threads it is `emnapi-napi-rs-mt`, the full composition, whose C
// `async_work.c` / `threadsafe_function.c` run on the uv threadpool inside
// the wasm — it imports none of those symbols, so the plugins are inert
// there. They are passed in both modes because only the archive knows which
// applies, and a plugin nothing imports costs nothing.
//
// This is why the async-work drain on the disposal path cannot live here:
// with threads there is no JavaScript seam at all, so `__drainWasiAsyncWork`
// asks the addon instead.
export const EMNAPI_PLUGIN_OPTION = `    plugins: [
      __captureWasiThreadManager,
      __emnapiAsyncWorkPlugin,
      __emnapiTSFNPlugin,
    ],
`

export const createInstantiateHooks = (
  threads: boolean,
  captureAddonCrashFlag: string,
) => `    overwriteImports(importObject) {
      importObject.env = {
        ...importObject.env,
        ...importObject.napi,
        ...importObject.emnapi,
        memory: ${wasmMemoryName(threads)},
      }
      return importObject
    },
    beforeInit({ instance }) {
      __napiInstance = instance
${captureAddonCrashFlag}\
      for (const name of Object.keys(instance.exports)) {
        if (name.startsWith('__napi_register__')) {
          instance.exports[name]()
        }
      }
    },
`

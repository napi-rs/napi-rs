const ownCore = require('@emnapi/core')
// Raw `instantiateNapiModule(Sync)` callers must pass these plugins for a
// single-threaded addon, as the generated loaders do:
// `plugins: [emnapiAsyncWorkPlugin, emnapiTSFNPlugin]`. Such an addon imports
// async work and threadsafe functions from JavaScript, so without the plugins
// instantiation fails with a LinkError naming the missing import. Threaded
// addons link the C implementations, and @emnapi/core v1 ignores the option.
//
// They are bundled because v1 has no `@emnapi/core/plugins` export to resolve.
// `emnapi-plugins.js` adapts them to older v2 cores, and `createPairedRuntime`
// replaces them with the plugins of the v2 core that runs the module.
const { createPairedRuntime } = require('./dist/emnapi-pairing.cjs')
const {
  emnapiAsyncWorkPlugin,
  emnapiTSFNPlugin,
} = require('./dist/emnapi-plugins.cjs')
const ownRuntime = require('@emnapi/runtime')
// `@tybys/wasm-util` 0.11.0 dropped its CommonJS build, so this entry uses
// the copy bundled from it at build time (see `wasm-util.js`). The ESM
// entries re-export the dependency directly.
const { WASI } = require('./dist/wasm-util.cjs')

const { createFsProxy, createOnMessage } = require('./dist/fs-proxy.cjs')

let builtinsCache
function getBuiltins() {
  if (builtinsCache === undefined) {
    builtinsCache = null
    try {
      // Through `getBuiltinModule` so browser bundlers that pick this entry
      // do not try to bundle these modules.
      const load =
        typeof process === 'object' &&
        process !== null &&
        typeof process.getBuiltinModule === 'function'
          ? (id) => process.getBuiltinModule(id)
          : (id) => module.require(id)
      const nodeModule = load('node:module')
      const fs = load('node:fs')
      const path = load('node:path')
      if (
        nodeModule &&
        typeof nodeModule.createRequire === 'function' &&
        fs &&
        path
      ) {
        builtinsCache = {
          createRequire: nodeModule.createRequire,
          fs,
          path,
          url: load('node:url'),
          workerThreads: load('node:worker_threads'),
        }
      }
    } catch {}
  }
  return builtinsCache
}

const {
  MessageHandler,
  createContext,
  getDefaultContext,
  instantiateNapiModule,
  instantiateNapiModuleSync,
} = createPairedRuntime({
  ownCore,
  ownRuntime,
  ownRequire: require,
  ownModule: module,
  getBuiltins,
  emnapiAsyncWorkPlugin,
  emnapiTSFNPlugin,
})

module.exports = {
  MessageHandler,
  createContext,
  emnapiAsyncWorkPlugin,
  emnapiTSFNPlugin,
  instantiateNapiModule,
  instantiateNapiModuleSync,
  getDefaultContext,
  WASI,
  createFsProxy,
  createOnMessage,
}

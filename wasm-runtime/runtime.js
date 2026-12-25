import * as emnapiCore from '@emnapi/core'
import * as emnapiRuntime from '@emnapi/runtime'

import {
  emnapiAsyncWorkPlugin,
  emnapiTSFNPlugin,
} from './dist/emnapi-plugins.js'
import {
  instantiateNapiModuleSyncWith,
  instantiateNapiModuleWith,
} from './emnapi-instantiate.js'

const { MessageHandler } = emnapiCore
const { createContext, getDefaultContext } = emnapiRuntime

const instantiateNapiModule = (wasmInput, options) =>
  instantiateNapiModuleWith(emnapiCore, wasmInput, options)
const instantiateNapiModuleSync = (wasmInput, options) =>
  instantiateNapiModuleSyncWith(emnapiCore, wasmInput, options)

// Raw `instantiateNapiModule(Sync)` callers must pass these plugins for a
// single-threaded addon, as the generated loaders do:
// `plugins: [emnapiAsyncWorkPlugin, emnapiTSFNPlugin]`. Such an addon imports
// async work and threadsafe functions from JavaScript, so without the plugins
// instantiation fails with a LinkError naming the missing import. Threaded
// addons link the C implementations, and @emnapi/core v1 ignores the option.
//
// They are bundled because v1 has no `@emnapi/core/plugins` export to resolve.
// `emnapi-plugins.js` adapts them to older v2 cores.
export {
  MessageHandler,
  createContext,
  emnapiAsyncWorkPlugin,
  emnapiTSFNPlugin,
  getDefaultContext,
  instantiateNapiModule,
  instantiateNapiModuleSync,
}
export * from '@tybys/wasm-util'
export { createOnMessage, createFsProxy } from './fs-proxy.js'

import fs from 'node:fs'
import { createRequire } from 'node:module'
import path from 'node:path'
import url from 'node:url'
import workerThreads from 'node:worker_threads'

import * as emnapiCoreNamespace from '@emnapi/core'
import * as emnapiRuntimeNamespace from '@emnapi/runtime'

import { createPairedRuntime } from './dist/emnapi-pairing.js'
import {
  emnapiAsyncWorkPlugin,
  emnapiTSFNPlugin,
} from './dist/emnapi-plugins.js'
import { canInstantiate } from './emnapi-instantiate.js'

function unwrapNamespace(ns, isComplete) {
  if (isComplete(ns)) {
    return ns
  }
  const fallback = ns['default']
  return fallback && typeof fallback === 'object' ? fallback : ns
}

const ownCore = unwrapNamespace(emnapiCoreNamespace, canInstantiate)
const ownRuntime = unwrapNamespace(
  emnapiRuntimeNamespace,
  (ns) => typeof ns.createContext === 'function',
)

// A bundler that turns this file into CommonJS can leave `import.meta` empty
// (esbuild `--format=cjs` does), and `createRequire(undefined)` throws while
// the bundle loads. Use the bundle's own `require` then. Without any require,
// the pairing keeps this package's peers and the bundled plugins.
let ownRequire
try {
  ownRequire = createRequire(import.meta.url)
} catch {
  ownRequire = typeof require === 'function' ? require : undefined
}
const nodeBuiltins = {
  createRequire,
  fs,
  path,
  url,
  workerThreads,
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
  ownRequire,
  ownModule: undefined,
  getBuiltins: () => nodeBuiltins,
  emnapiAsyncWorkPlugin,
  emnapiTSFNPlugin,
})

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

import {
  asyncWork as upstreamAsyncWork,
  tsfn as upstreamTSFN,
} from '@emnapi/core/plugins'

// The bundled plugins come from one @emnapi/core v2 release, but published
// bindings pin any v2 prerelease from 2.0.0-alpha.1 on. Two plugin context
// fields that the bundled plugins read are missing from older cores:
//
//   `addonModule`         2.0.0-alpha.1 .. 2.0.0-alpha.6 call it `napiModule`
//                         (renamed in 2.0.0-beta.1). The plugins read and
//                         write `addonModule.initWorker`, `.postMessage` and
//                         `.childThread` while the module is created, so on an
//                         alpha core they threw "Cannot set properties of
//                         undefined (setting 'initWorker')".
//   `GET_HEAP_DATA_VIEW`  added in 2.0.0-beta.6, which shares one cached
//                         DataView of wasm memory between the core and the
//                         plugins. Earlier plugins made their own view from
//                         `wasmMemory`, so on an older core the plugins threw
//                         "GET_HEAP_DATA_VIEW is not a function" at the first
//                         async work or TSFN call.
//
// Every other context field the plugins read exists in all of these releases.
//
// Add the missing fields to the context object itself, not to a copy: the
// TSFN plugin stores `emnapiTSFN` on the context and the async-work plugin
// reads it back later, so both plugins must keep seeing the same object. The
// plugins read `GET_HEAP_DATA_VIEW` once, when they are created, and
// `wasmMemory` only when they run, after the module is instantiated.
const withContextCompat = (plugin) => {
  const compatPlugin = (ctx) => {
    if (ctx !== null && typeof ctx === 'object') {
      if (!('addonModule' in ctx) && 'napiModule' in ctx) {
        Object.defineProperty(ctx, 'addonModule', {
          get: () => ctx.napiModule,
          enumerable: false,
          configurable: true,
        })
      }
      if (typeof ctx.GET_HEAP_DATA_VIEW !== 'function') {
        // Same as the 2.0.0-beta.6 core: keep the view while the memory keeps
        // its buffer, and make a new one after the memory grows.
        let view
        Object.defineProperty(ctx, 'GET_HEAP_DATA_VIEW', {
          value: () => {
            const buffer = ctx.wasmMemory.buffer
            return view !== undefined && view.buffer === buffer
              ? view
              : (view = new DataView(buffer))
          },
          enumerable: false,
          configurable: true,
          writable: true,
        })
      }
    }
    return plugin(ctx)
  }
  Object.defineProperty(compatPlugin, 'name', { value: plugin.name })
  return compatPlugin
}

export const emnapiAsyncWorkPlugin = withContextCompat(upstreamAsyncWork)
export const emnapiTSFNPlugin = withContextCompat(upstreamTSFN)

// `@emnapi/core` 2.0.0-rc.1 removed `instantiateNapiModule(Sync)`. Its
// replacement `instantiateAddon(Sync)` takes the same arguments, but returns
// the module as `addonModule` instead of `napiModule`.
//
// Generated napi-rs loaders and workers import `instantiateNapiModule(Sync)`
// from this package and read `napiModule` from the result, so keep that API on
// every core. A core that still has the old functions runs them unchanged.
//
// `core` is a parameter, not an `@emnapi/core` import: each core lacks one of
// the two names, and bundlers warn about a missing export when they see the
// name read from the import namespace.

const isFunction = (value) => typeof value === 'function'

export function canInstantiate(core) {
  return (
    (isFunction(core.instantiateNapiModuleSync) &&
      isFunction(core.instantiateNapiModule)) ||
    (isFunction(core.instantiateAddonSync) && isFunction(core.instantiateAddon))
  )
}

// Keep `addonModule` too: the `MessageHandler` of these cores reads it from
// what a worker's `onLoad` returns.
function withNapiModule(source) {
  source.napiModule = source.addonModule
  return source
}

export function instantiateNapiModuleSyncWith(core, wasmInput, options) {
  return isFunction(core.instantiateNapiModuleSync)
    ? core.instantiateNapiModuleSync(wasmInput, options)
    : withNapiModule(core.instantiateAddonSync(wasmInput, options))
}

export function instantiateNapiModuleWith(core, wasmInput, options) {
  return isFunction(core.instantiateNapiModule)
    ? core.instantiateNapiModule(wasmInput, options)
    : core.instantiateAddon(wasmInput, options).then(withNapiModule)
}

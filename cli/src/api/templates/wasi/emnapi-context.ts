/**
 * `Context.destroy()` disables JavaScript calls *before* it runs cleanup hooks
 * (`setStopping` -> `setCanCallIntoJs(false)` -> `runCleanup`), and the
 * threadsafe function's cleanup hook then drains its queue with a null env and
 * discards it. So `napi_prepare_wasm_env_cleanup` has to run while the
 * environment is still live — before `destroy()`, never from a hook inside it.
 *
 * The loaders already order their own teardown that way. A `destroy()` called
 * by anyone else — an embedder or test harness holding the context, emnapi's
 * own `beforeExit` auto-destroy on a host where `suppressDestroy()` is absent —
 * would skip the barrier and discard exactly the settlements it exists to
 * cancel and deliver. Own the ordering on the object rather than on each call
 * site: shadow `destroy` once at creation, so every caller gets the barrier.
 *
 * The barrier is reentrant-hostile, so the wrapper has to be reentrancy-aware.
 * `napi_prepare_wasm_env_cleanup` settles the promises it cancels synchronously,
 * under a non-reentrant lifecycle mutex on the Rust side; a V8 promise hook
 * (`promiseHooks.onSettled`, or the `async_hooks` hook `AsyncLocalStorage`
 * installs) that calls `destroy()` therefore re-enters this wrapper from inside
 * the barrier, and calling the barrier again aborts the whole wasm instance.
 * While a prepare is in flight the nested `destroy()` is a no-op rather than a
 * deferred one: the frame that started the barrier destroys the moment it
 * returns, still synchronously, and `Context.destroy()` is typed `void`, so
 * answering `undefined` loses nothing a caller could have observed. Letting the
 * nested call through instead would tear the environment down mid-barrier and
 * strand every settlement the barrier had not reached yet.
 *
 * Defensive, not strict: a context whose `destroy` cannot be read or redefined
 * is returned unchanged rather than failing the load. A barrier that throws
 * still propagates, exactly as it does from `__destroyEmnapiContext`.
 *
 * This is NOT a replacement for `dispose()`: only the disposal chain yields
 * event-loop turns until `napi_wasm_env_cleanup_pending` reads zero, so a
 * direct `destroy()` still cannot wait for a settlement queued by another
 * thread. It delivers everything the barrier settles on this thread.
 */
export const emnapiContextDestroyWrapper = `
function __wrapEmnapiContextDestroyForSettlement(
  context,
  prepareEnvCleanup,
  isPreparingEnvCleanup,
) {
  let destroy
  try {
    destroy = context.destroy
  } catch {
    return context
  }
  if (typeof destroy !== 'function') {
    return context
  }
  try {
    Object.defineProperty(context, 'destroy', {
      configurable: true,
      enumerable: false,
      writable: true,
      value: function () {
        // Reentered from a promise hook that fired inside the barrier: the
        // frame running it destroys as soon as it returns.
        if (isPreparingEnvCleanup?.()) {
          return
        }
        prepareEnvCleanup?.()
        return Reflect.apply(destroy, this, arguments)
      },
    })
  } catch {}
  return context
}
`

export const supportsContextAutoDestroyOptionHelper = `
function __supportsContextAutoDestroyOption(__context) {
  if (!__context) {
    return false
  }
  // @emnapi/runtime 2.0.0-beta.5 and later: \`abort()\` is public, and every
  // such release takes the option. Before it, the private
  // \`_removeBeforeExitListener\` (2.0.0-beta.4), else the version.
  if (typeof __context.abort === 'function') {
    return true
  }
  if (typeof __context._removeBeforeExitListener === 'function') {
    return true
  }
  try {
    const __v =
      typeof __context.getRuntimeVersions === 'function'
        ? __context.getRuntimeVersions()?.version
        : undefined
    if (typeof __v === 'string') {
      const __m = /^(\\d+)\\.(\\d+)\\.(\\d+)(?:-([0-9A-Za-z.-]+))?(?:\\+.*)?$/.exec(
        __v,
      )
      if (__m) {
        const __major = Number(__m[1])
        const __minor = Number(__m[2])
        const __patch = Number(__m[3])
        const __pre = __m[4]
        if (__major > 2) {
          return true
        }
        if (__major === 2) {
          if (__minor > 0 || __patch > 0 || __pre === undefined) {
            return true
          }
          const __beta = /^beta\\.(\\d+)$/.exec(__pre)
          if (__beta) {
            return Number(__beta[1]) >= 4
          }
          return /^rc(?:\\.|$)/.test(__pre)
        }
      }
    }
  } catch {}
  return false
}
`

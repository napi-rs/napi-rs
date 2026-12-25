import { NAPI_BINDING_TARGET_STAMP_FN } from '../../binding-target.js'

/** Needs every other deferred fragment except the singleton. */
export const createInstanceFactory = (
  buffer: boolean,
  asyncRuntime: boolean,
) => {
  const emnapiInjectBuffer = buffer
    ? '    __emnapiContext.features.Buffer = Buffer\n'
    : ''
  const instanceHostState = asyncRuntime
    ? `  let __disposeInstanceHosts
  const __reportInstanceHostDisposalError = (__error) => {
    try {
      const __consoleHost = globalThis.console
      if (__consoleHost && typeof __consoleHost.error === 'function') {
        __consoleHost.error(__error)
      }
    } catch {}
  }
  // Runs between the settlement drain and \`Context.destroy()\`; never throws,
  // for the same reason the eager loaders' disposer does not.
  const __disposeHostsBeforeDestroy = () => {
    const __dispose = __disposeInstanceHosts
    if (__dispose === undefined) {
      return
    }
    __disposeInstanceHosts = undefined
    __dispose()
  }
`
    : ''
  const installInstanceHosts = asyncRuntime
    ? `    const __disposeTaskHost = __registerWorkerdCurrentThreadTaskHost(
      __napiModule.exports,
    )
    try {
      const __disposeTimerHost = __registerWorkerdTimerHost(
        __napiModule.exports,
      )
      __disposeInstanceHosts = () => {
        try {
          __disposeTimerHost()
        } catch (__error) {
          __reportInstanceHostDisposalError(__error)
        }
        try {
          __disposeTaskHost()
        } catch (__error) {
          __reportInstanceHostDisposalError(__error)
        }
      }
    } catch (__error) {
      try {
        __disposeTaskHost()
      } catch (__cleanupError) {
        __attachCleanupError(__error, __cleanupError)
      }
      throw __error
    }
`
    : ''
  const managedHostDisposeArg = asyncRuntime
    ? '    __disposeHostsBeforeDestroy,\n'
    : ''

  return `
async function __createInstance(
  __wasmInput,
  __options,
  __beforeExitDestroy,
  __onManagedDestroyer,
) {
  const __module = await __resolveModule(__wasmInput)
  const __wasi = new __WASI({
    version: 'preview1',
  })
  // The wasm module is linked with \`--import-memory\`, so a Memory must be
  // provided. It is resolved here in function scope (workerd bans global scope
  // allocation) and is never shared (no threads, no SharedArrayBuffer).
  // Resolve it before the emnapi context so a rejected option bag or a host
  // memory-limit failure cannot leak a context that never reaches
  // instantiation.
  const __wasmMemory = __resolveInstanceMemory(__options)
  let __lifecycleState = 'pending'
  let __destroyEmnapiContext
  let __destroyOwnedContext
  let __destroyManagedOwnedContext
  let __napiInstance
${instanceHostState}\
  let __wasmEnvCleanupRan = false
  let __wasmEnvCleanupPrepared = false
  let __wasmEnvCleanupPreparing = false
  // The closer for a barrier parked between \`…_begin\` and \`…_finish\`, set only
  // while that window is open. \`__wasmEnvCleanupPreparing\` cannot tell that
  // apart from a purely synchronous frame, which must not be re-entered and
  // which nothing outside it can finish; this window spans real event-loop
  // turns, so a caller that cannot yield — the managed beforeExit teardown —
  // can land inside it, and can close it. See \`__prepareEnvCleanup\`.
  let __finishParkedEnvCleanup
  // Raised while a caller that can still yield is driving the barrier, so the
  // queue it leaves behind is expected rather than lost.
  let __wasmEnvCleanupYielding = false
  let __wasmEnvSettlementLossReported = false
  let __wasmEnvCleanupDrained = false
  let __wasmEnvCleanupDrainPromise
  const __isPreparingEnvCleanup = () => __wasmEnvCleanupPreparing
  /**
   * Say so when the barrier leaves settlements queued and nothing is left that
   * could deliver them.
   *
   * Only \`dispose()\` and the initialization rollback yield the event-loop turns
   * @emnapi/core needs to dispatch its queue. Every other caller of the barrier
   * destroys in the same turn — a raw \`Context.destroy()\`, the managed
   * beforeExit teardown — and \`Context.destroy()\` runs the threadsafe
   * function's cleanup hook, which drains that queue with a null env and
   * discards it. The promises those settlements were for then hang forever,
   * silently.
   *
   * Loud, once, and never throwing: this runs from inside \`Context.destroy()\`,
   * where throwing would take the whole teardown down with it. Destroying
   * anyway is still the right trade — the queue is already unreachable by then.
   */
  const __reportUnreachedSettlements = () => {
    if (__wasmEnvCleanupYielding || __wasmEnvSettlementLossReported) {
      return
    }
    const __pending = __napiInstance?.exports.napi_wasm_env_cleanup_pending
    if (typeof __pending !== 'function') {
      return
    }
    let __queued
    try {
      __queued = __pending()
    } catch {
      return
    }
    if (!__queued) {
      return
    }
    __wasmEnvSettlementLossReported = true
    try {
      const __consoleHost = globalThis.console
      if (__consoleHost && typeof __consoleHost.error === 'function') {
        __consoleHost.error(
          'napi-rs: the wasm environment is being destroyed with ' +
            __queued +
            ' queued promise settlement(s). Context.destroy() discards them, so those promises never settle. Dispose the instance instead: only dispose() yields the event-loop turns the settlements need.',
        )
      }
    } catch {}
  }
  const __prepareEnvCleanup = () => {
    if (__wasmEnvCleanupPrepared) {
      return
    }
    // A handshake parked between its two halves is one this frame can close,
    // and must: every caller of this is about to destroy the context, and the
    // turns the poll is waiting for will not come. Closing it runs \`…_finish\`,
    // which is the call that joins, so this degrades to exactly the single
    // call below. Leaving it open destroys the context with the barrier still
    // raised and the runtime never joined.
    const __finishParked = __finishParkedEnvCleanup
    if (__finishParked !== undefined) {
      __finishParked()
      __reportUnreachedSettlements()
      return
    }
    if (__wasmEnvCleanupPreparing) {
      return
    }
    const __prepareWasmEnvCleanup =
      __napiInstance?.exports.napi_prepare_wasm_env_cleanup
    if (typeof __prepareWasmEnvCleanup === 'function') {
      // The addon settles the promises it cancels synchronously, under a
      // non-reentrant lifecycle mutex: anything a promise hook calls from in
      // here must not reach this export again.
      __wasmEnvCleanupPreparing = true
      try {
        __prepareWasmEnvCleanup()
      } finally {
        __wasmEnvCleanupPreparing = false
      }
      __wasmEnvCleanupRan = true
      __reportUnreachedSettlements()
    }
    __wasmEnvCleanupPrepared = true
  }
  /**
   * The barrier for the callers that can yield: \`__prepareEnvCleanup\` with real
   * event-loop turns in the middle.
   *
   * \`napi_prepare_wasm_env_cleanup\` waits — it returns only once the addon's
   * async runtime has quiesced, and the work it waits for can itself be waiting
   * for a JavaScript turn from this thread. The addon's two-phase form splits
   * that: \`…_begin\` stops the runtime without joining and reports whether
   * anything is still live, \`napi_wasm_runtime_work_pending\` answers that again
   * without blocking, and \`…_finish\` joins.
   *
   * The poll is unbounded — see \`__pollWasmRuntimeWork\` — but a caller that
   * cannot yield closes the handshake itself rather than waiting for it, so
   * \`…_finish\` still runs on every teardown path. Feature-detected like every
   * other export here, and returns nothing whenever the handshake finished
   * without yielding.
   */
  const __prepareEnvCleanupWithTurns = () => {
    if (__wasmEnvCleanupPrepared || __wasmEnvCleanupPreparing) {
      return
    }
    const __exports = __napiInstance?.exports
    const __begin = __exports?.napi_prepare_wasm_env_cleanup_begin
    const __finish = __exports?.napi_prepare_wasm_env_cleanup_finish
    if (typeof __begin !== 'function' || typeof __finish !== 'function') {
      // No split to use. The settlement drain still follows this, so the queue
      // the single call leaves behind is expected rather than lost.
      __wasmEnvCleanupYielding = true
      try {
        __prepareEnvCleanup()
      } finally {
        __wasmEnvCleanupYielding = false
      }
      return
    }
    const __workPending = __exports?.napi_wasm_runtime_work_pending
    // The in-flight flag stays raised across the turns below, so a \`destroy()\`
    // from one of the JavaScript handlers they run is the same no-op it is
    // inside the single call: the barrier is up and the runtime is
    // mid-teardown, and destroying between the halves would strand exactly what
    // this delivers.
    __wasmEnvCleanupPreparing = true
    let __live
    try {
      __live = __begin()
    } catch (__error) {
      __wasmEnvCleanupPreparing = false
      throw __error
    }
    __wasmEnvCleanupRan = true
    const __finishEnvCleanup = () => {
      if (__wasmEnvCleanupPrepared) {
        // Already closed by a caller that could not yield. \`…_finish\` is
        // idempotent, but the flags it lowers are not.
        return
      }
      __finishParkedEnvCleanup = undefined
      try {
        __finish()
      } finally {
        __wasmEnvCleanupPreparing = false
      }
      __wasmEnvCleanupPrepared = true
    }
    if (!__live || typeof __workPending !== 'function') {
      __finishEnvCleanup()
      return
    }
    // Publish the closer before yielding: from here until \`__finishEnvCleanup\`
    // runs, a caller that cannot yield is entitled to end this handshake.
    __finishParkedEnvCleanup = __finishEnvCleanup
    return __pollWasmRuntimeWork(__workPending).then(
      __finishEnvCleanup,
      __finishEnvCleanup,
    )
  }
  // The barrier + settlement drain, hoisted out of the context destroyer so the
  // drain can yield without widening the destroyer's reentry window. Both
  // yielding paths run it — dispose() and the initialization-failure rollback.
  // The destroyer still runs the barrier itself (idempotently) for the one path
  // that cannot yield: managed beforeExit cleanup of an instance whose rollback
  // is being retried.
  //
  // "Drained" is recorded only once a wait has actually finished. Scheduling a
  // macrotask can fail — a host-provided or patched \`setImmediate\` that throws
  // is enough — and dispose() stays retryable after it rejects, so marking the
  // drain complete up front would make the retry skip it and destroy the context
  // with the barrier's settlements still queued.
  const __drainAfterEnvCleanup = () => {
    if (!__wasmEnvCleanupRan) {
      return
    }
    const __drained = __drainWasmEnvCleanup(__napiInstance)
    if (!__drained || typeof __drained.then !== 'function') {
      __wasmEnvCleanupDrained = true
      return
    }
    return __drained.then((__value) => {
      __wasmEnvCleanupDrained = true
      return __value
    })
  }
  const __prepareForDisposal = () => {
    if (__wasmEnvCleanupDrained) {
      return
    }
    if (__wasmEnvCleanupDrainPromise) {
      return __wasmEnvCleanupDrainPromise
    }
    // The barrier itself can yield now, so the memo below has to cover it too:
    // a reentrant caller must join this handshake rather than start a second
    // one while the first is parked between the two halves.
    const __prepared = __prepareEnvCleanupWithTurns()
    const __settled =
      __prepared && typeof __prepared.then === 'function'
        ? __prepared.then(__drainAfterEnvCleanup)
        : __drainAfterEnvCleanup()
    if (!__settled || typeof __settled.then !== 'function') {
      return
    }
    const __tracked = __settled.then(
      (__value) => {
        __wasmEnvCleanupDrainPromise = undefined
        return __value
      },
      (__error) => {
        __wasmEnvCleanupDrainPromise = undefined
        throw __error
      },
    )
    __wasmEnvCleanupDrainPromise = __tracked
    return __tracked
  }
  let __disposed = false
  const __runInstanceDisposal = async () => {
    if (__lifecycleState !== 'failed') {
      __lifecycleState = 'disposal'
    }
    // Outstanding async work first, while the environment is still completely
    // live: its completion callbacks run addon code, and the barrier and
    // \`Context.destroy()\` below each take that away. Undefined unless work is
    // outstanding.
    const __asyncWorkDrained = __drainInstanceAsyncWork(__napiInstance)
    if (__asyncWorkDrained) {
      await __asyncWorkDrained
    }
    // Then settle what the barrier cancelled, before the environment stops
    // accepting JavaScript calls. Undefined unless something is queued, so
    // an idle disposal is not delayed by a single turn.
    const __drained = __prepareForDisposal()
    if (__drained) {
      await __drained
    }
    const __result = await (__beforeExitDestroy
      ? __destroyManagedOwnedContext()
      : __destroyOwnedContext())
    // Only a completed destroy retires the instance; a throw above leaves
    // the counter untouched so a retried dispose() cannot double-decrement.
    if (!__disposed) {
      __disposed = true
      __liveInstances -= 1
    }
    return __result
  }
  let __instanceDisposePromise
  /**
   * The disposal frame runs the barrier, and the barrier settles the promises it
   * cancels synchronously — so a promise hook firing inside it can call this
   * same instance's dispose() again while the first call is still in its drain.
   * That nested call finds the barrier flagged in flight, prepares nothing,
   * drains nothing, and falls straight through to the context destroyer, whose
   * \`Context.destroy()\` hits the wrapper's in-flight no-op. It would record a
   * destruction that never happened, and the outer frame would then skip the
   * real one: both disposals resolve, no cleanup hook runs, the context stays
   * retained.
   *
   * Memoize before any of that starts, exactly like the eager loaders'
   * \`__disposeWasiBinding\`, so there is only ever one disposal frame per
   * instance and a reentrant caller awaits it instead of racing it. Cleared on
   * rejection: a drain that failed has to stay retryable.
   */
  const __disposeInstance = () => {
    if (__instanceDisposePromise) {
      return __instanceDisposePromise
    }
    let __resolveDispose
    let __rejectDispose
    const __disposePromise = new Promise((__resolve, __reject) => {
      __resolveDispose = __resolve
      __rejectDispose = __reject
    })
    __instanceDisposePromise = __disposePromise
    __runInstanceDisposal().then(__resolveDispose, (__error) => {
      __instanceDisposePromise = undefined
      __rejectDispose(__error)
    })
    return __disposePromise
  }
  const __destroyBeforeExit = __beforeExitDestroy
    ? async () => {
        if (__lifecycleState === 'failed') {
          await __destroyManagedOwnedContext()
          return
        }
        __lifecycleState = 'disposal'
        try {
          await __beforeExitDestroy()
        } catch (error) {
          if (__lifecycleState !== 'failed') {
            throw error
          }
          // The singleton's initialization rejection is already observable
          // through instantiate() and dispose(). Managed beforeExit cleanup
          // owns only context destruction, including retrying a failed rollback.
          await __destroyManagedOwnedContext()
        }
      }
    : undefined
  const {
    context: __emnapiContext,
    destroy,
    destroyForModuleLifecycle,
    registerCleanup: __registerCleanup,
  } = await __createManagedEmnapiContext(
    __prepareEnvCleanup,
    __isPreparingEnvCleanup,
${managedHostDisposeArg}  )
  __destroyEmnapiContext = destroy
  __destroyOwnedContext = () => __destroyEmnapiContext()
  __destroyManagedOwnedContext = destroyForModuleLifecycle
  try {
    if (__destroyBeforeExit) {
      __onManagedDestroyer(__destroyBeforeExit)
      await __registerCleanup(__destroyBeforeExit)
    }
${emnapiInjectBuffer}\
    const __instantiateWithModule = (__targetModule) =>
      __emnapiInstantiateNapiModule(__targetModule, {
        context: __emnapiContext,
        asyncWorkPoolSize: 0,
        plugins: [__emnapiAsyncWorkPlugin, __emnapiTSFNPlugin],
        wasi: __wasi,
        overwriteImports(importObject) {
          importObject.env = {
            ...importObject.env,
            ...importObject.napi,
            ...importObject.emnapi,
            memory: __wasmMemory,
          }
          return importObject
        },
        beforeInit({ instance }) {
          __napiInstance = instance
          for (const name of Object.keys(instance.exports)) {
            if (name.startsWith('__napi_register__')) {
              instance.exports[name]()
            }
          }
        },
      })
    let __instantiatePromise
    try {
      __instantiatePromise = __instantiateWithModule(__module)
    } catch (__instantiateError) {
      // @emnapi/core < 2.0.0-beta.4 checks \`wasmInput instanceof WebAssembly.Module\`
      // synchronously inside \`load()\` and throws \`TypeError('Invalid wasm source')\`
      // before calling \`WebAssembly.instantiate\`. Any failure once instantiation
      // begins rejects the returned Promise asynchronously and never enters here.
      if (
        __instantiateError instanceof TypeError &&
        __instantiateError.message === 'Invalid wasm source' &&
        !(__module instanceof WebAssembly.Module)
      ) {
        const __normalizedModule = await __normalizeModuleForEmnapi(__module)
        __instantiatePromise = __instantiateWithModule(__normalizedModule)
      } else {
        throw __instantiateError
      }
    }
    const { instance: __loadedInstance, napiModule: __napiModule } =
      await __instantiatePromise
    __napiInstance = __loadedInstance
${installInstanceHosts}\
    // \`instantiate()\` and \`createInstance().exports\` hand out this object; a
    // named module export does not travel with it. After the instance host
    // install, which hands the same object to addon-provided registration
    // functions that may put anything on it, and inside this \`try\`, so a
    // claimed name flips \`__lifecycleState\` to 'failed' and tears the instance
    // down rather than escaping a half-built one.
    ${NAPI_BINDING_TARGET_STAMP_FN}(__napiModule.exports, __napiBindingTarget)
    if (__lifecycleState === 'pending') {
      __lifecycleState = 'succeeded'
    }
    __createdInstances += 1
    __liveInstances += 1
    return {
      exports: __napiModule.exports,
      get memory() {
        return __wasmMemory
      },
      get memoryBytes() {
        // The Memory outlives the environment, so this stays readable after a
        // FAILED dispose() (which leaves the instance undisposed and
        // retryable). It reports 0 only once disposal has actually completed.
        return __disposed ? 0 : __wasmMemory.buffer.byteLength
      },
      get disposed() {
        return __disposed
      },
      dispose: __disposeInstance,
    }
  } catch (error) {
    __lifecycleState = 'failed'
    // Instantiation can fail *after* registration has run, and registration runs
    // with a live environment: a module-init hook can start async work and then
    // return an error, and the promise it created may already have escaped into
    // JavaScript. Settle what the barrier cancels before the context is
    // destroyed, exactly like dispose() does; destroying without yielding
    // discards the queue with a null env. Undefined unless something is queued,
    // so a failure before beforeInit costs no extra turn.
    let __settlementsUnreached = false
    try {
      // Registration can start async work too, and this path destroys the same
      // environment its completions need. A drain that cannot finish leaves the
      // work outstanding, so it counts as settlements unreached and stops the
      // rollback short of destroying, exactly like a failed barrier drain.
      const __asyncWorkDrained = __drainInstanceAsyncWork(__napiInstance)
      if (__asyncWorkDrained) {
        await __asyncWorkDrained
      }
      const __drained = __prepareForDisposal()
      if (__drained) {
        await __drained
      }
    } catch (drainError) {
      __attachCleanupError(error, drainError)
      __settlementsUnreached = true
    }
    let __registrationError
    let __registrationFailed = false
    if (!__beforeExitDestroy) {
      try {
        // Independent instances are caller-owned while pending and after
        // success. Register only failed rollback so cleanup remains retryable.
        await __registerCleanup()
      } catch (registrationError) {
        __attachCleanupError(error, registrationError)
        __registrationError = registrationError
        __registrationFailed = true
      }
    }
    if (__settlementsUnreached) {
      // The barrier or the drain did not finish, so the settlements it queued
      // are still in the threadsafe-function queue. Destroying now runs the
      // cleanup hook that drains that queue with a null env and discards it,
      // stranding a promise that already escaped into JavaScript — with nothing
      // left that could ever settle it. dispose() refuses to destroy for exactly
      // this reason (a rejected drain there never reaches the destroy), so this
      // path refuses too.
      //
      // Nothing leaks. The registration just above — and, for the singleton, the
      // one made before instantiation — leaves this context in
      // \`__managedEmnapiContextDestroyers\`, so beforeExit destroys it and
      // dispose() can retry it. Only the destruction is deferred, and the turns
      // that pass in the meantime are exactly what the queue needed.
      try {
        __registerManagedBeforeExitListener()
      } catch {}
      throw error
    }
    try {
      await __destroyManagedOwnedContext()
    } catch (disposeError) {
      // Initialization is the primary failure. Preserve it even if cleanup
      // also fails, while retaining the cleanup error when the value is
      // extensible and has no existing cause.
      __attachCleanupError(
        __registrationFailed ? __registrationError : error,
        disposeError,
      )
      try {
        __registerManagedBeforeExitListener()
      } catch {}
    }
    throw error
  }
}

/**
 * Create an independent instance. Call and await dispose() when the instance
 * is no longer needed so emnapi cleanup hooks run deterministically.
 *
 * The optional second argument selects this instance's linear memory: either
 * \`memory\` (an unshared, single-use WebAssembly.Memory you allocated) or
 * \`initialMemoryPages\` / \`maximumMemoryPages\`, never both. Omitted, the
 * loader allocates WASM_MEMORY.initialPages..WASM_MEMORY.maximumPages.
 *
 * A provided Memory must come from this loader's own realm: the WASI and
 * emnapi layers underneath identify one with a realm-local \`instanceof\`, so a
 * Memory built in a \`node:vm\` context or another frame is rejected. Every
 * Memory an instance runs on is single-use, the loader-allocated one included:
 * \`instance.memory\` cannot be recycled into a second \`createInstance()\`.
 */
export async function createInstance(__wasmInput, __options) {
  return __createInstance(__wasmInput, __options)
}
`
}

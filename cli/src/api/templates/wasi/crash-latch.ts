/**
 * Threaded loaders only: a view of the addon's crash flag for the pool workers.
 *
 * napi-async-runtime's shutdown waits run on the loader thread, inside the
 * environment cleanup calls, and check one word of the shared wasm memory
 * between 1 ms slices; once it is set they trap instead of waiting on a dead
 * thread for good. napi's `napi_wasm_thread_crash_flag_address` export says
 * where that word is. Each worker gets an `Int32Array` over it and raises it
 * with `Atomics.store` when its wasm thread dies — right after the loader's own
 * crash flag, where there is one. The store needs no instance, so a worker that
 * fails while it loads, after the thread spawn that created it had already
 * returned, raises it too.
 *
 * Read in `beforeInit`: before any registration code runs, and on Node before
 * any pool worker exists (the pool is created on demand). An addon built with
 * an older napi has no export, and a value that is not a 4-aligned address
 * inside the memory is ignored: the view stays undefined and the waits stay
 * unbounded, as before.
 */
const ADDON_CRASH_FLAG_CAPTURE = `// A view of the addon's crash flag, one word of the shared wasm memory, for the
// pool workers: they raise it when their wasm thread dies, and the shutdown
// waits inside the cleanup calls on this thread then trap instead of waiting on
// the dead thread for good. Undefined for an addon built with an older napi.
let __wasiAddonCrashFlag

function __captureWasiAddonCrashFlag(instance) {
  try {
    const getAddress = instance.exports.napi_wasm_thread_crash_flag_address
    if (typeof getAddress !== 'function') {
      return
    }
    const address = getAddress() >>> 0
    const buffer = __sharedMemory.buffer
    if (address === 0 || address % 4 !== 0 || address + 4 > buffer.byteLength) {
      return
    }
    __wasiAddonCrashFlag = new Int32Array(buffer, address, 1)
  } catch {}
}
`

export const createWasiThreadCrashLatch = (
  env: 'node' | 'browser',
  asyncRuntime: boolean,
) => {
  const releaseCurrentThreadHostTimers = (indent: string) =>
    asyncRuntime ? `${indent}__releaseCurrentThreadHostTimers()\n` : ''
  const workerFileName =
    env === 'node' ? 'wasi-worker.mjs' : 'wasi-worker-browser.mjs'
  const setImmediateScheduler =
    env === 'node' ? 'setImmediate' : '__scheduleMacrotask'
  return `
// Set to 1 by a pool worker (see ${workerFileName}) right before it reports that
// its wasm thread died. Shared memory, so this thread reads it synchronously even
// while the worker's 'error' event is still queued behind the code that is
// exiting right now.
const __wasiThreadCrashFlag = new Int32Array(new SharedArrayBuffer(4))
// Written by the first pool worker whose wasm thread dies, before it raises the
// flag: its error and \`threadId\` (layout in ${workerFileName}). Read without
// waiting for any event, see \`__readWasiThreadCrashReport\`.
const __wasiThreadCrashReport = new SharedArrayBuffer(4096)
let __wasiThreadCrashReportRead
// The first error a pool worker reported through its 'error' event, and that
// worker's \`threadId\`. See \`__getWasiThreadCrashError\`.
let __wasiThreadCrashWorkerError
let __wasiThreadCrashWorkerId
let __wasiThreadCrashError
// Raised while \`__runWasiInitializationRollbackSteps\` runs, so its polls and
// steps stop after a crash the way a public disposal's do.
let __wasiInitializationRollbackActive = false
let __wasiThreadCrashed = false

${ADDON_CRASH_FLAG_CAPTURE}
/**
 * Whether any wasm thread of this binding has died: a trap or an uncaught error
 * in a pool worker, including one that failed to load after its thread spawn
 * had already been reported as started.
 *
 * After that the shared wasm state cannot be trusted: a lock the dead thread
 * held stays held, and a join or park that waits on it — the async runtime's
 * \`finish_shutdown\` waiting for the dead thread's work to go idle — blocks
 * this thread forever in a raw \`memory.atomic.wait32\`, which neither
 * emnapi's crash check nor a signal can interrupt.
 */
function __hasWasiThreadCrashed() {
  if (__wasiThreadCrashed || Atomics.load(__wasiThreadCrashFlag, 0) !== 0) {
    return true
  }
  return Boolean(__getWasiThreadManagerFatalError(__getWasiThreadManager()))
}

/**
 * The error the thread manager latched when one of its workers failed, if any.
 * \`@emnapi/wasi-threads\` 2.3.0 (pinned by \`@emnapi/core\` 2.0.0-beta.5) has
 * a public \`fatalError\` getter for it; older releases only have the private
 * \`_fatalError\` field behind it.
 */
function __getWasiThreadManagerFatalError(manager) {
  if (!manager) {
    return undefined
  }
  return 'fatalError' in manager ? manager.fatalError : manager._fatalError
}

let __wasiThreadCrashDisposePromise
// Raised by the crash disposal right before it terminates the workers. See
// \`__wasiSetImmediate\`.
let __wasiReentryClosed = false

/**
 * emnapi's \`features.setImmediate\` for this binding's context. emnapi defers
 * its calls back into wasm through it: \`_emnapi_set_immediate\` (libuv handle
 * closes, threadsafe-function finalizers), threadsafe-function dispatch
 * (\`async-send\`) and the finalizer queue. One queued before a crash disposal
 * terminates the workers still runs after it, and a worker terminated while it
 * held a lock in the wasm heap (napi's heap-sync allocator lock spins and never
 * gives up) leaves that call spinning on this thread for good. The binding is
 * unusable after a crash disposal, so those calls are dropped.
 *
 * emnapi 2.0.0-beta.5 and later gate the rest themselves once the crash
 * disposal has called \`Context.abort()\` (see
 * \`__abortEmnapiContextAfterThreadCrash\`). Known residual on older emnapi,
 * still able to enter wasm after a crash disposal because it offers no hook for
 * them: the \`FinalizationRegistry\` callbacks that free external memory when
 * GC collects a value (\`_free\`, the shared-buffer meta release),
 * threadsafe-function dispatch of \`async-send\` type 1 and
 * \`_emnapi_next_tick\` (both \`Promise.resolve().then\`), and every deferred
 * call under emnapi 1.x, whose \`createContext\` ignores \`features\`.
 */
function __wasiSetImmediate(callback) {
  return ${setImmediateScheduler}(function () {
    if (!__wasiReentryClosed && !__hasWasiThreadCrashed()) {
      callback()
    }
  })
}

/**
 * Stores the first error a pool worker reported, with the worker's id. Called
 * from the loader's own 'error' listener, which runs before emnapi's.
 */
function __recordWasiThreadCrashError(error, workerId) {
  if (__wasiThreadCrashWorkerError !== undefined || error === undefined) {
    return
  }
  __wasiThreadCrashWorkerError = error
  __wasiThreadCrashWorkerId = workerId
  __fillWasiThreadCrashError()
}

/**
 * The error in the shared crash report, rebuilt once it is complete: the
 * worker writes it before it raises the flag, so it is there as soon as the
 * crash is seen. Plain JavaScript over shared memory; never enters wasm.
 */
function __readWasiThreadCrashReport() {
  if (__wasiThreadCrashReportRead !== undefined) {
    return __wasiThreadCrashReportRead
  }
  try {
    const header = new Int32Array(__wasiThreadCrashReport, 0, 3)
    if (Atomics.load(header, 0) !== 2) {
      return
    }
    const length = Atomics.load(header, 1)
    const threadId = Atomics.load(header, 2)
    let error
    if (length > 0) {
      // Copied out of shared memory: TextDecoder does not take a shared view.
      const bytes = new Uint8Array(__wasiThreadCrashReport, 12, length).slice()
      const report = JSON.parse(new TextDecoder().decode(bytes))
      error = new Error(String(report.message))
      if (typeof report.name === 'string') {
        error.name = report.name
      }
      if (typeof report.stack === 'string') {
        error.stack = report.stack
      }
    }
    __wasiThreadCrashReportRead = { error, threadId }
  } catch {
    __wasiThreadCrashReportRead = { error: undefined, threadId: 0 }
  }
  return __wasiThreadCrashReportRead
}

/**
 * The one error every crash path of this binding reports, created on first
 * use.
 *
 * The shared flag is raised before this thread has processed the worker's
 * 'error' event, and once the workers are terminated that event is often
 * never delivered, so neither it nor emnapi's \`fatalError\` can be counted
 * on. The cause is filled in from the first source that has it: the error the
 * 'error' listener kept, else the worker's shared crash report, else
 * \`fatalError\` — here, and again from the 'error' listener when it arrives
 * later. Until then the error carries only its message.
 */
function __getWasiThreadCrashError() {
  if (__wasiThreadCrashError === undefined) {
    __wasiThreadCrashError = new Error(
      'napi-rs: WASI binding cannot be disposed after a worker thread crashed',
    )
  }
  __fillWasiThreadCrashError()
  return __wasiThreadCrashError
}

function __fillWasiThreadCrashError() {
  const crashError = __wasiThreadCrashError
  if (crashError === undefined) {
    return
  }
  try {
    if (crashError.cause === undefined) {
      let cause = __wasiThreadCrashWorkerError
      if (cause === undefined) {
        const report = __readWasiThreadCrashReport()
        cause = report ? report.error : undefined
      }
      if (cause === undefined) {
        cause = __getWasiThreadManagerFatalError(__getWasiThreadManager())
      }
      if (cause !== undefined && cause !== null) {
        crashError.cause = cause
      }
    }
    if (crashError.workerThreadId === undefined) {
      let workerId = __wasiThreadCrashWorkerId
      if (workerId === undefined) {
        const report = __readWasiThreadCrashReport()
        workerId = report && report.threadId > 0 ? report.threadId : undefined
      }
      if (workerId !== undefined) {
        crashError.workerThreadId = workerId
      }
    }
  } catch {}
}

/**
 * Let the event loop drain after a wasm thread died, without entering wasm.
 *
 * emnapi's \`Context\` keeps a \`NodejsWaitingRequestCounter\` on Node: a
 * \`MessagePort\` (\`refCounter.refHandle\`) that it refs when the count of
 * in-flight async work and threadsafe-function requests leaves zero and unrefs
 * when it comes back. The requests the dead thread held never complete, so the
 * count never returns to zero and the port holds the process open for good.
 * \`Context.destroy()\` would not release it either — and it runs cleanup
 * hooks, which is exactly what must not happen now. So unref the port directly.
 * The count is left as is: it stays above zero, so a later request never refs
 * the port again.
 *
 * The field is private in emnapi's typings, so read it defensively; a context
 * without it (a non-Node host, a future emnapi) is left alone. Only used for
 * emnapi before 2.0.0-beta.5, whose context has no \`abort()\`: see
 * \`__abortEmnapiContextAfterThreadCrash\`.
 */
function __releaseEmnapiWaitingRequestHandle() {
  try {
    const refCounter = __emnapiContext && __emnapiContext.refCounter
    const refHandle = refCounter && refCounter.refHandle
    if (refHandle && typeof refHandle.unref === 'function') {
      refHandle.unref()
    }
  } catch {}
}

/**
 * Stops emnapi itself from entering wasm again after a wasm thread died.
 *
 * \`@emnapi/runtime\` 2.0.0-beta.5 added \`Context.abort()\` for this. It runs no
 * cleanup hook and does not enter wasm. It latches the context as aborted,
 * which the 2.0.0-beta.5 core and plugins check before every deferred call into
 * wasm (the \`FinalizationRegistry\` callbacks that free external memory,
 * \`setImmediate\` / \`nextTick\` work, threadsafe-function dispatch, the
 * finalizer queue); it drops the queued ones, turns a later
 * \`Context.destroy()\` into a no-op, removes the \`beforeExit\` auto-destroy,
 * and unrefs and closes the waiting-request port, so a Node event loop can exit
 * on its own. A call into a binding export after this throws instead of
 * entering wasm.
 *
 * A context without \`abort()\` (emnapi 1.x, 2.0.0-beta.2..4), or one whose
 * \`abort()\` throws, gets the older private-field path: only the
 * waiting-request port is released.
 */
function __abortEmnapiContextAfterThreadCrash() {
  try {
    const context = __emnapiContext
    if (context && typeof context.abort === 'function') {
      context.abort()
      return
    }
  } catch {}
  __releaseEmnapiWaitingRequestHandle()
}

/**
 * The public disposer after a wasm thread died. The normal chain drains async
 * work, runs the environment cleanup barrier and destroys the context — every
 * one of those re-enters wasm, and the barrier's shutdown waits for the dead
 * thread's work in a raw atomic wait. An app that handled the worker's error
 * and then disposes would block there for good. Only stop the workers, then
 * reject: the binding was not cleaned up and cannot be, so reporting success
 * would be a lie. The context is not destroyed: it is aborted, which also
 * releases its waiting-request port, so a Node event loop can exit on its own.
 * See \`__abortEmnapiContextAfterThreadCrash\`.
 *
 * Latched: every later call returns the same promise.
 */
function __disposeWasiBindingAfterThreadCrash() {
  if (__wasiThreadCrashDisposePromise) {
    return __wasiThreadCrashDisposePromise
  }
  __abortEmnapiContextAfterThreadCrash()
${releaseCurrentThreadHostTimers('  ')}\
  // No call into wasm after this: see \`__wasiSetImmediate\`.
  __wasiReentryClosed = true
  let workerResult
  try {
    workerResult = __terminateWasiWorkers()
  } catch (terminateError) {
    workerResult = Promise.reject(terminateError)
  }
  // Built at settlement, after the workers stopped: by then the 'error' event
  // has usually delivered the worker's error.
  __wasiThreadCrashDisposePromise = Promise.resolve(workerResult).then(
    () => {
      throw __getWasiThreadCrashError()
    },
    (terminateError) => {
      throw __attachCleanupErrors(__getWasiThreadCrashError(), [
        terminateError,
      ])
    },
  )
  return __wasiThreadCrashDisposePromise
}

/**
 * Stops a public disposal that a thread crash overtook.
 *
 * The check at the top of \`__disposeWasiBinding\` only sees a crash that came
 * first. A thread that dies once the chain is running leaves it polling for
 * work the dead thread still counts — the async-work drain for
 * \`napi_wasm_async_work_pending\`, the barrier's poll for
 * \`napi_wasm_runtime_work_pending\` — and neither count ever reaches zero, so
 * the poll's referenced timers keep the process alive forever with the
 * disposal promise pending. Each poll turn and each step boundary calls this,
 * and the throw ends the chain before anything re-enters wasm again; the
 * disposer then settles it through \`__settleWasiDisposalAfterThreadCrash\`.
 *
 * The initialization rollback runs the same polls and steps, so they stop while
 * it runs too; its wrapper, \`__rollbackWasiInitialization\`, then ends it
 * through \`__rollbackWasiInitializationAfterThreadCrash\`. A bare poll with
 * neither in flight is left alone.
 */
function __abortWasiDisposalIfThreadCrashed() {
  if (
    (__wasiDisposePromise !== undefined ||
      __wasiInitializationRollbackActive) &&
    __hasWasiThreadCrashed()
  ) {
    throw new Error(
      'napi-rs: WASI disposal stopped because a worker thread crashed',
    )
  }
}

/**
 * Settles an in-flight public disposal whose chain failed after a thread
 * died — stopped by \`__abortWasiDisposalIfThreadCrashed\` or failing any other
 * way — through the crash disposal: it releases the waiting-request port,
 * terminates the workers and rejects with the same error an entry-time crash
 * gets. \`__wasiDisposePromise\` stays set, so this caller, every caller that
 * joined it and every later one hold the same promise. Returns false when no
 * thread died, leaving the ordinary failure handling alone.
 */
function __settleWasiDisposalAfterThreadCrash(resolve, reject) {
  if (!__hasWasiThreadCrashed()) {
    return false
  }
  __disposeWasiBindingAfterThreadCrash().then(resolve, reject)
  return true
}

/**
 * Ends an initialization rollback after a wasm thread died, without entering
 * wasm: the barrier, its finish and \`Context.destroy()\` are skipped, and the
 * crash disposal releases the waiting-request port and terminates the workers,
 * once. The initialization error itself is left to propagate: the crash error
 * is returned as the rollback's cleanup error.
 */
function __rollbackWasiInitializationAfterThreadCrash() {
  const crashError = __getWasiThreadCrashError()
  // Its rejection is \`crashError\` itself, which the caller reports.
  void __disposeWasiBindingAfterThreadCrash().catch(() => {})
  return [crashError]
}
`
}

/** The check a poll turn or step boundary makes to stop after a thread crash. */
export const createDisposalCrashCheck =
  (threadCrashLatch: boolean) => (indent: string) =>
    threadCrashLatch ? `${indent}__abortWasiDisposalIfThreadCrashed()\n` : ''

import { createDisposalCrashCheck } from '../crash-latch.js'

/**
 * Host teardown must run while the environment can still accept N-API calls,
 * and after the settlement drain: the drain is what lets the barrier's queued
 * promise settlements reach JavaScript, and the task host is what publishes the
 * CurrentThread turns they may still need. `__destroyEmnapiContext` is the
 * single funnel every teardown path reaches — `dispose()`, the initialization
 * rollback, and the CJS 'exit' handler — and it is reached only after
 * `__startWasiDisposal` / the rollback have already prepared and drained, so
 * one call there covers all three.
 */
export const createEmnapiContextDestroy = (asyncRuntime: boolean) => {
  const disposeCurrentThreadHosts = asyncRuntime
    ? '  __disposeCurrentThreadHosts()\n'
    : ''

  return `
function __destroyEmnapiContext() {
  if (__emnapiContextDestroyed || __emnapiContext === undefined) {
    __emnapiContextDestroyed = true
    return
  }
  if (__emnapiContextDestroyPromise) {
    return __emnapiContextDestroyPromise
  }

${disposeCurrentThreadHosts}\
  __prepareWasmEnvCleanup()
  if (__isPreparingWasmEnvCleanup()) {
    // Reached from inside the synchronous barrier — a promise hook one of the
    // settlements above ran, which is the reentrancy the destroy wrapper
    // exists for. \`Context.destroy()\` below would hit that wrapper's in-flight
    // no-op and answer \`undefined\`, and recording that as a completed destroy
    // is what makes the frame that *did* start the barrier skip the real one
    // afterwards, leaving the context retained with its cleanup hooks unrun.
    // Refuse instead: nothing is flagged, and that frame destroys for real the
    // moment it returns. The deferred loader carries the same backstop. A
    // parked handshake cannot get here — \`__prepareWasmEnvCleanup\` closes one
    // rather than skipping it.
    return
  }
  const result = __emnapiContext.destroy()
  if (!__isThenable(result)) {
    __emnapiContextDestroyed = true
    return
  }

  const destroyPromise = Promise.resolve(result).then(
    (value) => {
      __emnapiContextDestroyed = true
      return value
    },
    (error) => {
      __emnapiContextDestroyPromise = undefined
      throw error
    },
  )
  __emnapiContextDestroyPromise = destroyPromise
  return destroyPromise
}
`
}

export const EVENT_LOOP_KEEP_ALIVE = `
/**
 * Holds the event loop open until \`work\` settles.
 *
 * Nothing else can: the pool workers are deliberately unreferenced so an idle
 * binding cannot keep a process alive, and referencing them again for the
 * termination does not hold either — emnapi unreferences a worker the moment it
 * reports \`async-thread-ready\`, which for a worker that was still starting
 * lands *after* the termination began. Without a handle of its own, an
 * \`await dispose()\` with nothing else pending exits the process with its
 * promise unsettled, and everything after the \`await\` is skipped.
 *
 * The timer is cleared as soon as the work settles, so this never outlives the
 * disposal that asked for it.
 */
function __keepEventLoopAliveUntil(work) {
  const setTimer = globalThis.setInterval
  const clearTimer = globalThis.clearInterval
  if (typeof setTimer !== 'function' || typeof clearTimer !== 'function') {
    return work
  }
  let timer
  try {
    timer = setTimer(function () {}, 50)
  } catch {
    return work
  }
  const release = function () {
    try {
      clearTimer(timer)
    } catch {}
  }
  return work.then(
    (value) => {
      release()
      return value
    },
    (error) => {
      release()
      throw error
    },
  )
}
`

/** Needs `__keepEventLoopAliveUntil` and `__scheduleTimer`. */
export const createAsyncWorkDrain = (threadCrashLatch: boolean) => {
  const abortDisposalAfterThreadCrash =
    createDisposalCrashCheck(threadCrashLatch)

  return `
// How often to re-read \`napi_wasm_async_work_pending\` while waiting. The wait
// ends when the addon reports zero, so this only decides how promptly disposal
// notices — not how long it waits.
const __WASI_ASYNC_WORK_POLL_INTERVAL_MS = 1

/**
 * Settles this addon's outstanding \`napi_async_work\` before the teardown that
 * would strand it.
 *
 * \`napi_prepare_wasm_env_cleanup\` does not cover async work, and nothing about
 * it is observable from JavaScript: the threadless archive resolves
 * \`napi_*_async_work\` through the \`@emnapi/core\` plugins, but the threaded one
 * links the C \`async_work.c\` on the uv threadpool, so there the wasm neither
 * imports nor exports those symbols and the only brackets a loader could watch
 * (\`_emnapi_ctx_*_waiting_request_counter\`) are shared with threadsafe
 * functions. The addon is the one place both flavors go through, so it answers
 * for both, through the same kind of handshake the settlement drain uses:
 *
 *   - \`napi_wasm_cancel_pending_async_work()\` cancels what no thread has
 *     started. Those completion callbacks run with \`napi_cancelled\`, which
 *     napi-rs turns into a promise rejected with an \`AbortError\`.
 *   - \`napi_wasm_async_work_pending()\` counts what is still owed a completion
 *     callback. Work already executing refuses cancellation and stays counted
 *     until it finishes normally — which it can, because this runs before the
 *     barrier, before \`Context.destroy()\` and before anything is terminated.
 *
 * Both exports are optional: an addon built against a napi crate that predates
 * them drains nothing and keeps the previous behavior, exactly as the
 * \`napi_wasm_env_cleanup_pending\` handshake degrades.
 *
 * Returns nothing when there is nothing outstanding, which keeps disposal
 * synchronous in the common case. The promise it returns otherwise never
 * rejects.
 *
 * The wait has no deadline, and that is the point: giving up would destroy the
 * environment with a completion callback still owed, which is the stranding
 * this exists to prevent. A task whose \`execute\` never returns already keeps an
 * *undisposed* process alive in exactly the same way, so disposal inherits that
 * rather than inventing a bound it cannot honor.
 *
 * Safe to call from inside a completion callback, which is reachable: settling
 * a task runs addon code that can re-enter JavaScript — a setter on the value
 * being handed back, a threadsafe-function callback — and that JavaScript can
 * call \`dispose()\`. Two things make it terminate rather than wait on itself:
 *
 *   - The addon keeps a work registered until its completion callback
 *     *finishes*, so the count read here is at least one and this takes the
 *     polling path instead of declaring the environment drained and tearing it
 *     down from inside the frame that is still settling a promise.
 *   - The poll is a timer, so it cannot run until the callback has returned to
 *     the host — by which time that work has left the registry. The count the
 *     next poll reads is the one taken after the callback finished.
 *
 * \`__disposeWasiBinding\` hands every caller the same in-flight promise, so the
 * nested call joins this disposal rather than starting a second one.
 */
function __drainWasiAsyncWork() {
  if (__wasiAsyncWorkDrainPromise !== undefined) {
    return __wasiAsyncWorkDrainPromise
  }
  const exports = __napiInstance?.exports
  const pending = exports?.napi_wasm_async_work_pending
  const cancelPending = exports?.napi_wasm_cancel_pending_async_work
  if (typeof pending !== 'function' || typeof cancelPending !== 'function') {
    return
  }

  const readPending = () => {
    try {
      return pending()
    } catch (error) {
      // A trap is the only way this call fails: it reads a counter and cannot
      // allocate or call back into JavaScript. A trapped instance can no longer
      // run anything, so its outstanding work is unreachable by definition —
      // there is nothing left to wait for, and refusing to dispose would only
      // keep a dead instance and its stuck counter alive. Best-effort here is
      // the honest answer, and it is what disposal did before this drain
      // existed.
      //
      // Only a trap. Anything else means the export is not what this loader
      // thinks it is, which is a defect worth surfacing rather than disposing
      // over.
      if (error instanceof globalThis.WebAssembly.RuntimeError) {
        return 0
      }
      throw error
    }
  }

  if (!readPending()) {
    return
  }
  try {
    cancelPending()
  } catch {
    // Cancellation is an optimization: it bounds the wait by the work already
    // executing. Failing it only means waiting for the whole queue instead.
  }
  if (!readPending()) {
    return
  }

  const drainPromise = __keepEventLoopAliveUntil(
    (async () => {
      while (readPending()) {
        await new Promise((resolve) => {
          __scheduleTimer(resolve, __WASI_ASYNC_WORK_POLL_INTERVAL_MS)
        })
${abortDisposalAfterThreadCrash('        ')}\
      }
    })(),
  ).then(
    () => {
      __wasiAsyncWorkDrainPromise = undefined
    },
    (error) => {
      // A wait that could not run is not a wait that finished. The only way
      // here is a host whose timers and macrotask primitives all refuse, and
      // the work is still outstanding — reporting success would destroy the
      // environment over it, which is the stranding this exists to prevent.
      // Reject instead: disposal stays retryable, and the context is not
      // destroyed. Clearing the memo first is what makes the retry re-run this.
      __wasiAsyncWorkDrainPromise = undefined
      throw error
    },
  )
  __wasiAsyncWorkDrainPromise = drainPromise
  return drainPromise
}
`
}

/** Needs `__keepEventLoopAliveUntil`. */
export const WORKER_TERMINATION = `
/**
 * \`@emnapi/wasi-threads\` counts a worker exit as expected only when its own
 * thread manager performed the termination. A bare \`worker.terminate()\` reaches
 * the manager's \`exit\` listener instead, which reports
 * \`worker (tid = N) sent an error! ... stopped with exit code 1\` and rethrows
 * inside the emit — aborting the \`once('exit')\` that backs the terminate
 * promise, so disposal never settles and the process dies with an uncaught
 * exception. Mark the termination through the manager first.
 *
 * The manager comes from \`__getWasiThreadManager\`, not from \`__napiModule\`:
 * the initialization rollback runs on the one path where instantiation never
 * returned, so \`__napiModule\` is still undefined there while the workers it
 * spawned are already registered and loaded.
 *
 * Not \`terminateAllThreads()\`: that one recreates the pool it just shut down.
 *
 * \`@emnapi/wasi-threads\` 2.3.0 (pinned by \`@emnapi/core\` 2.0.0-beta.5) returns
 * the promise of the \`worker.terminate()\` it starts, which is what the wait
 * below needs. Older releases drop that promise and return nothing; only then
 * is the worker terminated a second time, for a promise that settles at its
 * exit.
 */
function __terminateWasiWorkers() {
  const cleanupErrors = []
  const pending = []
  const threadManager = __getWasiThreadManager()

  for (const worker of __wasiWorkers) {
    let result
    try {
      if (threadManager) {
        result = threadManager.terminateWorker(worker)
        // \`terminateWorker\` leaves behind a reporter that logs every message
        // still queued on the port, which Node flushes on exit. Nothing is
        // listening for those any more.
        worker.onmessage = undefined
      }
      if (!__isThenable(result)) {
        result = worker.terminate()
      }
    } catch (error) {
      cleanupErrors.push(error)
      continue
    }
    if (__isThenable(result)) {
      pending.push(
        Promise.resolve(result).then(
          () => {
            __wasiWorkers.delete(worker)
          },
          (error) => {
            cleanupErrors.push(error)
          },
        ),
      )
    } else {
      __wasiWorkers.delete(worker)
    }
  }

  const finish = () => {
    if (cleanupErrors.length > 0) {
      throw __createCleanupError(
        cleanupErrors,
        'Failed to terminate WASI workers',
      )
    }
  }
  return pending.length > 0
    ? __keepEventLoopAliveUntil(Promise.all(pending)).then(finish)
    : finish()
}
`

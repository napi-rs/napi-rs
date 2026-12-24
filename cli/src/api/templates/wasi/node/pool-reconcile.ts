import { WASI_THREAD_POOL_RECONCILE_SYMBOL } from '../symbols.js'

// Threaded flavor only: keeps emnapi's idle reuse pool at the addon's
// configured MultiThread worker count. See docs/wasi.md, "Thread pool
// preload".
export const THREAD_POOL_RECONCILE = `
const __wasiThreadPoolReconcileSymbol = Symbol.for('${WASI_THREAD_POOL_RECONCILE_SYMBOL}')

/**
 * Takes a Worker out of emnapi's reuse pool, if it is still there. emnapi
 * terminates a pooled Worker that failed to load but (up to
 * @emnapi/wasi-threads 2.1.0) leaves it in the pool, where the next thread
 * spawn would pop it. A newer emnapi removes it itself, so this is a no-op
 * then.
 */
function __removeWasiPoolWorker(manager, worker) {
  const index = manager.unusedWorkers.indexOf(worker)
  if (index !== -1) {
    manager.unusedWorkers.splice(index, 1)
  }
}

/**
 * Takes a Worker the thread manager just terminated out of \`__wasiWorkers\`
 * once it has exited, not before. \`terminateWorker\` only starts Node's
 * asynchronous \`worker.terminate()\`, so a disposal that begins before the
 * exit has to find this Worker in the set and wait for it like any other.
 *
 * \`terminating\` is what \`terminateWorker\` returned: the promise of that
 * \`terminate()\` from \`@emnapi/wasi-threads\` 2.3.0 on. Older releases drop it
 * and return nothing; then a second \`terminate()\` settles when the Worker
 * has exited, the way \`__terminateWasiWorkers\` waits.
 */
function __untrackWasiWorkerOnExit(worker, terminating) {
  const terminated = __isThenable(terminating)
    ? terminating
    : worker.terminate()
  if (__isThenable(terminated)) {
    Promise.resolve(terminated).then(
      () => {
        __wasiWorkers.delete(worker)
      },
      // Left tracked: disposal terminates it again and reports the error.
      () => {},
    )
  } else {
    __wasiWorkers.delete(worker)
  }
}

/**
 * Matches emnapi's idle reuse pool to the addon's configured MultiThread worker
 * count, which the addon exports as \`napi_wasm_runtime_pool_workers\`
 * (napi-async-runtime; 0 under CurrentThread). \`reuseWorker: true\` starts the
 * pool empty, so without this every pool thread the first async call spawns
 * boots a Worker and loads the wasm into it first. Here each missing Worker is
 * created and starts loading now; a spawn later pops one that is already
 * booting. Idle Workers above the count are terminated, last in first out,
 * the way a spawn takes them. A Worker a spawn already took is not in the pool
 * and is left alone.
 *
 * Runs once after a successful load and, when the loader wraps it, after every
 * successful \`configureAsyncRuntime\`. Also reachable as
 * binding[Symbol.for('${WASI_THREAD_POOL_RECONCILE_SYMBOL}')]().
 * It never throws and never waits on a Worker: a Worker whose load fails is
 * dropped from the pool when its load rejects. Nothing at all happens after a
 * thread crash, once disposal started, or for an addon without the export.
 */
function __reconcileWasiThreadPool() {
  try {
    if (__wasiDisposed || __wasiDisposePromise || __hasWasiThreadCrashed()) {
      return
    }
    const read = __napiInstance?.exports?.napi_wasm_runtime_pool_workers
    if (typeof read !== 'function') {
      return
    }
    const count = read() >>> 0
    const manager = __getWasiThreadManager()
    if (
      !manager ||
      !Array.isArray(manager.unusedWorkers) ||
      typeof manager.allocateUnusedWorker !== 'function' ||
      typeof manager.loadWasmModuleToWorker !== 'function'
    ) {
      return
    }
    // Both loops are bounded by the difference they start from, so a manager
    // that does not update \`unusedWorkers\` the way emnapi does cannot spin.
    for (let excess = manager.unusedWorkers.length - count; excess > 0; excess--) {
      const worker = manager.unusedWorkers[manager.unusedWorkers.length - 1]
      const terminating = manager.terminateWorker(worker)
      __removeWasiPoolWorker(manager, worker)
      __untrackWasiWorkerOnExit(worker, terminating)
      // Compatibility with @emnapi/wasi-threads 2.1.0 and older:
      // \`terminateWorker\` installs a reporter that logs every emnapi message
      // still queued on the port, so a Worker that finished loading just
      // before it was terminated prints 'received "loaded" command from
      // terminated worker'. Nothing listens for that Worker any more, and a
      // newer emnapi ignores the late 'loaded' itself, so this is harmless
      // there. \`__terminateWasiWorkers\` does the same.
      worker.onmessage = undefined
    }
    for (let missing = count - manager.unusedWorkers.length; missing > 0; missing--) {
      let worker
      try {
        // Through \`onCreateWorker\`: tracked in \`__wasiWorkers\`, unref'd, and
        // handed the crash flags like any pool Worker.
        worker = manager.allocateUnusedWorker()
        manager
          .loadWasmModuleToWorker(worker)
          .then(undefined, () => __removeWasiPoolWorker(manager, worker))
      } catch {
        if (worker !== undefined) {
          __removeWasiPoolWorker(manager, worker)
          try {
            __untrackWasiWorkerOnExit(worker, manager.terminateWorker(worker))
          } catch {}
        }
        return
      }
    }
  } catch {}
}

function __publishWasiThreadPoolReconcile(exports) {
  Object.defineProperty(exports, __wasiThreadPoolReconcileSymbol, {
    configurable: false,
    enumerable: false,
    value: __reconcileWasiThreadPool,
    writable: false,
  })
}
`

/** Needs `__reconcileWasiThreadPool`. */
export const CONFIGURE_ASYNC_RUNTIME_RECONCILE = `
/**
 * Replaces the addon's \`configureAsyncRuntime\` export, if it has one, with a
 * wrapper that reconciles the pool after every successful call: a configure
 * changes the count the pool was preloaded for. A configure that throws changed
 * nothing, so its error propagates and the pool stays as it is. Matched by
 * name, like the CurrentThread host install: it is the export
 * napi-async-runtime's adapter defines, and an addon that defines its own under
 * that name gets the same reconcile. Never fails the load.
 */
function __wrapWasiConfigureAsyncRuntime(binding) {
  let configure
  try {
    configure = binding.configureAsyncRuntime
  } catch {
    return
  }
  if (typeof configure !== 'function') {
    return
  }
  try {
    binding.configureAsyncRuntime = function configureAsyncRuntime(...args) {
      const result = Reflect.apply(configure, this, args)
      try {
        __reconcileWasiThreadPool()
      } catch {}
      return result
    }
  } catch {}
}
`

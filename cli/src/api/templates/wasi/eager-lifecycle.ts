import {
  CURRENT_THREAD_HOST_TIMERS,
  CURRENT_THREAD_HOSTS,
} from './eager-lifecycle/current-thread-hosts.js'
import { createDisposalChain } from './eager-lifecycle/disposal.js'
import {
  createWasmEnvCleanupWithTurns,
  WASM_ENV_CLEANUP_BARRIER,
  WASM_ENV_SETTLEMENT_DRAIN,
} from './eager-lifecycle/env-cleanup.js'
import {
  createInitializationRollback,
  ROLLBACK_AFTER_THREAD_CRASH,
} from './eager-lifecycle/rollback.js'
import {
  createAsyncWorkDrain,
  createEmnapiContextDestroy,
  EVENT_LOOP_KEEP_ALIVE,
  WORKER_TERMINATION,
} from './eager-lifecycle/teardown-steps.js'
import { emnapiContextDestroyWrapper } from './emnapi-context.js'
import {
  createMacrotaskScheduler,
  createTimerScheduler,
  createWasmRuntimePollPacing,
} from './scheduling.js'
import { WASI_DISPOSE_SYMBOL } from './symbols.js'

const LIFECYCLE_STATE = `
const __wasiDisposeSymbol = Symbol.for('${WASI_DISPOSE_SYMBOL}')
const __wasiWorkers = new Set()
// The thread manager has to be reachable *before* anything that can throw
// during load or registration. Initialization can fail after the pool has
// already spawned workers, and the rollback still has to mark their
// terminations as expected — but \`__napiModule\` is assigned only when
// instantiation RETURNS, so on exactly that path it is still undefined. A
// plugin factory runs while the emnapi module is being created, before the
// wasm is loaded and before any registration function runs, and its context
// carries the very same manager instance.
let __wasiThreadManager

function __captureWasiThreadManager(context) {
  if (context && context.PThread) {
    __wasiThreadManager = context.PThread
  }
  return {}
}

function __getWasiThreadManager() {
  const manager =
    __wasiThreadManager !== undefined
      ? __wasiThreadManager
      : __napiModule
        ? __napiModule.PThread
        : undefined
  if (manager && typeof manager.terminateWorker === 'function') {
    return manager
  }
  return undefined
}
let __napiInstance
let __emnapiContextDestroyed = false
let __emnapiContextDestroyPromise
let __emnapiWasmEnvCleanupPrepared = false
let __emnapiWasmEnvCleanupPreparing = false
// The closer for a barrier that is parked between \`…_begin\` and \`…_finish\`,
// set only while that window is open. \`__emnapiWasmEnvCleanupPreparing\` cannot
// tell those two apart on its own: it is raised both for a purely synchronous
// frame — which must not be re-entered, and which nothing outside it can
// finish — and across this window, which spans real event-loop turns, so a
// caller that cannot yield can land in the middle of one. That caller can close
// this window, because \`…_finish\` is idempotent and joins, which is exactly
// what the single call does. See \`__prepareWasmEnvCleanup\`.
let __finishParkedWasmEnvCleanup
// Raised while a caller that can still yield is driving the barrier, so the
// queue it leaves behind is expected rather than lost. See
// \`__reportUnreachedWasmEnvSettlements\`.
let __emnapiWasmEnvCleanupYielding = false
let __emnapiWasmEnvSettlementLossReported = false
let __emnapiWasmEnvCleanupRan = false
let __emnapiWasmEnvCleanupDrained = false
let __emnapiWasmEnvCleanupDrainPromise
let __wasiDisposed = false
let __wasiAsyncWorkDrainPromise
let __wasiDisposePromise
let __completeWasiDisposal = function () {}
// Overridden by loader flavors that have a last-resort reclaim for a rollback
// that stopped short of destroying the context. See
// \`__rollbackWasiInitialization\`.
let __retainWasiRollbackForRetry = function () {}
`

const CLEANUP_ERROR_HELPERS = `
function __isThenable(value) {
  return (
    value !== null &&
    (typeof value === 'object' || typeof value === 'function') &&
    typeof value.then === 'function'
  )
}

function __createCleanupError(errors, message) {
  if (errors.length === 1) {
    return errors[0]
  }
  const __AggregateError = globalThis.AggregateError
  if (typeof __AggregateError === 'function') {
    return new __AggregateError(errors, message)
  }
  const error = new Error(message)
  error.errors = errors
  return error
}

function __attachCleanupErrors(error, cleanupErrors) {
  if (cleanupErrors.length === 0) {
    return error
  }
  const cleanupError = __createCleanupError(
    cleanupErrors,
    'WASI binding cleanup failed',
  )
  try {
    if (
      error &&
      (typeof error === 'object' || typeof error === 'function')
    ) {
      if (error.cause === undefined) {
        error.cause = cleanupError
        if (error.cause === cleanupError) {
          return error
        }
      }
      if (Array.isArray(error.cleanupErrors)) {
        error.cleanupErrors.push(cleanupError)
        return error
      } else {
        const attachedCleanupErrors = [cleanupError]
        error.cleanupErrors = attachedCleanupErrors
        if (error.cleanupErrors === attachedCleanupErrors) {
          return error
        }
      }
    }
  } catch {}
  const aggregate = __createCleanupError(
    [error, cleanupError],
    'WASI binding initialization and cleanup failed',
  )
  try {
    aggregate.cause = error
  } catch {}
  return aggregate
}
`

/**
 * The teardown half of the Node and browser loaders. The fragments share one
 * module scope with the loader, which declares `__emnapiContext` before them
 * and `__napiModule` after them. Each one starts and ends with a newline.
 */
export const createEmnapiContextLifecycle = (
  asyncRuntime: boolean,
  // Threaded loaders (Node and browser) define the crash latch
  // (`__hasWasiThreadCrashed`, `__disposeWasiBindingAfterThreadCrash`).
  threadCrashLatch = false,
) =>
  [
    LIFECYCLE_STATE,
    asyncRuntime ? CURRENT_THREAD_HOSTS : '',
    asyncRuntime && threadCrashLatch ? CURRENT_THREAD_HOST_TIMERS : '',
    CLEANUP_ERROR_HELPERS,
    emnapiContextDestroyWrapper,
    WASM_ENV_CLEANUP_BARRIER,
    createMacrotaskScheduler('eager'),
    createTimerScheduler('eager'),
    createWasmRuntimePollPacing('eager'),
    createWasmEnvCleanupWithTurns(threadCrashLatch),
    WASM_ENV_SETTLEMENT_DRAIN,
    createEmnapiContextDestroy(asyncRuntime),
    EVENT_LOOP_KEEP_ALIVE,
    createAsyncWorkDrain(threadCrashLatch),
    WORKER_TERMINATION,
    createDisposalChain(threadCrashLatch),
    createInitializationRollback(threadCrashLatch),
    threadCrashLatch ? ROLLBACK_AFTER_THREAD_CRASH : '',
  ].join('')

import { createDisposalCrashCheck } from '../crash-latch.js'

/** Runs the teardown steps after a failed load. */
export const createInitializationRollback = (threadCrashLatch: boolean) => {
  const abortDisposalAfterThreadCrash =
    createDisposalCrashCheck(threadCrashLatch)
  // The initialization rollback runs the same polls and steps. With the latch,
  // its body keeps its own name and `__rollbackWasiInitialization` becomes the
  // wrapper that stops it after a crash. See
  // `__rollbackWasiInitializationAfterThreadCrash`.
  const rollbackStepsName = threadCrashLatch
    ? '__runWasiInitializationRollbackSteps'
    : '__rollbackWasiInitialization'

  return `
function __finishWasiInitializationRollback(cleanupErrors) {
  let workerResult
  try {
    workerResult = __terminateWasiWorkers()
  } catch (cleanupError) {
    cleanupErrors.push(cleanupError)
    return cleanupErrors
  }
  if (__isThenable(workerResult)) {
    return Promise.resolve(workerResult)
      .catch((cleanupError) => {
        cleanupErrors.push(cleanupError)
      })
      .then(() => cleanupErrors)
  }
  return cleanupErrors
}

function __destroyContextForWasiRollback(cleanupErrors) {
${abortDisposalAfterThreadCrash('  ')}\
  let destroyResult
  try {
    destroyResult = __destroyEmnapiContext()
  } catch (cleanupError) {
    cleanupErrors.push(cleanupError)
    return __finishWasiInitializationRollback(cleanupErrors)
  }
  if (__isThenable(destroyResult)) {
    return Promise.resolve(destroyResult)
      .catch((cleanupError) => {
        cleanupErrors.push(cleanupError)
      })
      .then(() => __finishWasiInitializationRollback(cleanupErrors))
  }
  return __finishWasiInitializationRollback(cleanupErrors)
}

/**
 * Leaves a rollback that could not reach the queued settlements undestroyed, and
 * hands it to whatever this flavor has that can still reclaim it.
 */
function __retainFailedWasiRollback(cleanupErrors) {
  try {
    __retainWasiRollbackForRetry()
  } catch (cleanupError) {
    cleanupErrors.push(cleanupError)
  }
  return cleanupErrors
}

/**
 * Initialization can fail *after* registration has already run, and registration
 * runs with a live environment: a module-init hook can start async work and then
 * return an error, and the promise it created may already have escaped into
 * JavaScript. The barrier cancels that work and *queues* the settlement, so this
 * path needs the same drain the ordinary disposal does — destroying without
 * yielding discards the queue with a null env and strands the promise.
 *
 * Stays synchronous when nothing is queued, which covers every failure before
 * \`beforeInit\`: there is no instance to run the barrier on, so nothing to drain.
 *
 * A barrier or drain that did *not* finish stops the rollback short of
 * destroying, which is what \`dispose()\` already does — a rejected drain there
 * never reaches \`__continueWasiDisposal\`. Destroying anyway is the worse of the
 * two trades, and not because of what it saves:
 *
 *   - It cannot deliver the settlements. \`Context.destroy()\` runs the
 *     threadsafe function's cleanup hook, which drains the queue with a null env
 *     and discards it, so a promise that already escaped into JavaScript hangs
 *     forever with nothing left that could ever settle it.
 *   - It saves less than it looks. \`Context.destroy()\` stops JavaScript calls
 *     and runs cleanup hooks; it does not free the wasm instance or its Memory,
 *     which this module's scope holds either way. What stopping short retains is
 *     the emnapi context's bookkeeping and its un-run cleanup hooks.
 *   - Retry is not theoretical. A rollback that records a cleanup error is
 *     already kept in the process-wide registry above, so re-\`require()\`ing this
 *     file replays it instead of re-instantiating — and the \`6e15de6f\` flag fix
 *     means the replay drains again rather than skipping it. Destroying first is
 *     what makes that retained record useless.
 *
 * The residual cost is honest: the CJS flavor hands the context to its
 * \`process.on('exit')\` teardown, so a process that never retries still reclaims
 * it on the way out. The ESM browser flavor has no equivalent — a module that
 * throws while evaluating is permanently errored, so re-importing rethrows
 * without re-running this file — and there the context stays until the realm
 * goes away. That is the deliberate choice: a hung promise is a silent liveness
 * bug with no upper bound, while the retained bookkeeping is bounded by the page.
 */
function ${rollbackStepsName}() {
  // The environment teardown this rollback performs, kept nested so it cannot
  // be reached without the async-work drain below running first.
  function __rollbackWasmEnvForWasiInitialization() {
${abortDisposalAfterThreadCrash('    ')}\
    const cleanupErrors = []
    let prepareResult
    try {
      prepareResult = __prepareWasmEnvCleanupWithTurns()
    } catch (cleanupError) {
      cleanupErrors.push(cleanupError)
      return __retainFailedWasiRollback(cleanupErrors)
    }
    if (__isThenable(prepareResult)) {
      return Promise.resolve(prepareResult).then(
        () => __drainWasmEnvForWasiRollback(cleanupErrors),
        (cleanupError) => {
          cleanupErrors.push(cleanupError)
          return __retainFailedWasiRollback(cleanupErrors)
        },
      )
    }
    return __drainWasmEnvForWasiRollback(cleanupErrors)
  }

  // The settlement drain of the rollback above, reached either straight away or
  // after the barrier's two-phase form has yielded its turns. A barrier that
  // did not finish never gets here: it retains instead, exactly as a drain that
  // did not finish does.
  function __drainWasmEnvForWasiRollback(cleanupErrors) {
${abortDisposalAfterThreadCrash('    ')}\
    let drainResult
    try {
      drainResult = __drainWasmEnvCleanup()
    } catch (cleanupError) {
      cleanupErrors.push(cleanupError)
      return __retainFailedWasiRollback(cleanupErrors)
    }
    if (__isThenable(drainResult)) {
      return Promise.resolve(drainResult).then(
        () => __destroyContextForWasiRollback(cleanupErrors),
        (cleanupError) => {
          cleanupErrors.push(cleanupError)
          return __retainFailedWasiRollback(cleanupErrors)
        },
      )
    }
    return __destroyContextForWasiRollback(cleanupErrors)
  }

  // Same reason as \`__startWasiDisposal\`: a module-init hook can start async
  // work before the load goes on to fail, and this rollback tears down exactly
  // what those completions need. Settle them while everything is still live,
  // before the barrier and the teardown above take that away.
  //
  // A drain that could not finish leaves async work possibly outstanding, and
  // destroying the context over it would strand exactly what this rollback is
  // there to settle. Stop short and retain instead — the same trade
  // \`__rollbackWasmEnvForWasiInitialization\` makes for the settlement drain, so
  // the context stays reclaimable by a retry or by this flavor's own
  // last-resort teardown.
  const __retainAfterAsyncWorkDrainFailure = (cleanupError) =>
    __retainFailedWasiRollback([cleanupError])
  let asyncWorkResult
  try {
    asyncWorkResult = __drainWasiAsyncWork()
  } catch (cleanupError) {
    return __retainAfterAsyncWorkDrainFailure(cleanupError)
  }
  if (__isThenable(asyncWorkResult)) {
    return Promise.resolve(asyncWorkResult).then(
      __rollbackWasmEnvForWasiInitialization,
      __retainAfterAsyncWorkDrainFailure,
    )
  }
  return __rollbackWasmEnvForWasiInitialization()
}
`
}

/** Threaded loaders only: takes the public name over from the steps above. */
export const ROLLBACK_AFTER_THREAD_CRASH = `
/**
 * The rollback above, stopped when a wasm thread has died.
 *
 * Its polls wait for work the dead thread still counts, so they never end, and
 * the barrier's \`…_finish\` and \`Context.destroy()\` would re-enter wasm
 * and wait on that thread for good. While the rollback runs, the poll turns
 * and step boundaries stop it (\`__abortWasiDisposalIfThreadCrashed\`), and a
 * crash seen before, during or after it ends it through
 * \`__rollbackWasiInitializationAfterThreadCrash\`. Without a crash the
 * result — synchronous or not — is passed through unchanged.
 */
function __rollbackWasiInitialization() {
  if (__hasWasiThreadCrashed()) {
    return __rollbackWasiInitializationAfterThreadCrash()
  }
  __wasiInitializationRollbackActive = true
  let result
  try {
    result = __runWasiInitializationRollbackSteps()
  } catch (error) {
    __wasiInitializationRollbackActive = false
    if (__hasWasiThreadCrashed()) {
      return __rollbackWasiInitializationAfterThreadCrash()
    }
    throw error
  }
  if (!__isThenable(result)) {
    __wasiInitializationRollbackActive = false
    return __hasWasiThreadCrashed()
      ? __rollbackWasiInitializationAfterThreadCrash()
      : result
  }
  return Promise.resolve(result).then(
    (cleanupErrors) => {
      __wasiInitializationRollbackActive = false
      return __hasWasiThreadCrashed()
        ? __rollbackWasiInitializationAfterThreadCrash()
        : cleanupErrors
    },
    (error) => {
      __wasiInitializationRollbackActive = false
      if (__hasWasiThreadCrashed()) {
        return __rollbackWasiInitializationAfterThreadCrash()
      }
      throw error
    },
  )
}
`

import { createDisposalCrashCheck } from '../crash-latch.js'
import { WASI_DISPOSE_SYMBOL } from '../symbols.js'

/** Runs the teardown steps in order, and publishes that as the disposer. */
export const createDisposalChain = (threadCrashLatch: boolean) => {
  // After the in-flight check: a disposal that was already running when a
  // thread died settles through the crash disposal itself, so every caller of
  // it keeps getting the one promise it handed out.
  const disposeAfterThreadCrash = threadCrashLatch
    ? `  if (!__wasiDisposed && __hasWasiThreadCrashed()) {
    return __disposeWasiBindingAfterThreadCrash()
  }
`
    : ''
  // A thread can die after the entry check above has passed. The disposal's
  // polls and step boundaries check again, and a chain stopped that way — or
  // failed any other way once a thread is dead — settles through the crash
  // disposal. See `__abortWasiDisposalIfThreadCrashed`.
  const abortDisposalAfterThreadCrash =
    createDisposalCrashCheck(threadCrashLatch)
  const settleDisposalAfterThreadCrash = (indent: string, exit: string) =>
    threadCrashLatch
      ? `${indent}if (__settleWasiDisposalAfterThreadCrash(resolveDispose, rejectDispose)) {
${indent}  ${exit}
${indent}}
`
      : ''

  return `
function __finishWasiDisposal() {
  const workerResult = __terminateWasiWorkers()
  if (__isThenable(workerResult)) {
    return Promise.resolve(workerResult).then(__completeWasiDisposal)
  }
  return __completeWasiDisposal()
}

function __continueWasiDisposal() {
${abortDisposalAfterThreadCrash('  ')}\
  const destroyResult = __destroyEmnapiContext()
  if (__isThenable(destroyResult)) {
    return Promise.resolve(destroyResult).then(__finishWasiDisposal)
  }
  return __finishWasiDisposal()
}

function __drainWasmEnvForWasiDisposal() {
${abortDisposalAfterThreadCrash('  ')}\
  const drainResult = __drainWasmEnvCleanup()
  if (__isThenable(drainResult)) {
    return Promise.resolve(drainResult).then(__continueWasiDisposal)
  }
  return __continueWasiDisposal()
}

function __cleanUpWasmEnvForWasiDisposal() {
${abortDisposalAfterThreadCrash('  ')}\
  // Run the pre-teardown barrier — yielding the turns its two-phase form asks
  // for, when the addon has one — then let the settlements it queued actually
  // reach JavaScript, and only then destroy the environment. Doing any two of
  // these back to back is what strands them.
  const prepareResult = __prepareWasmEnvCleanupWithTurns()
  if (__isThenable(prepareResult)) {
    return Promise.resolve(prepareResult).then(__drainWasmEnvForWasiDisposal)
  }
  return __drainWasmEnvForWasiDisposal()
}

function __startWasiDisposal() {
  // Outstanding \`napi_async_work\` goes first, while the environment is still
  // completely live: the completion callbacks run addon code, and everything
  // after this point takes that away from them — the barrier shuts the async
  // runtime down, \`Context.destroy()\` stops JavaScript calls, and terminating
  // the pool threads removes what would have reported the work finished.
  const asyncWorkResult = __drainWasiAsyncWork()
  if (__isThenable(asyncWorkResult)) {
    return Promise.resolve(asyncWorkResult).then(
      __cleanUpWasmEnvForWasiDisposal,
    )
  }
  return __cleanUpWasmEnvForWasiDisposal()
}

/**
 * Disposes this generated WASI binding.
 *
 * Access this function with:
 * binding[Symbol.for('${WASI_DISPOSE_SYMBOL}')]()
 */
function __disposeWasiBinding() {
  if (__wasiDisposePromise) {
    return __wasiDisposePromise
  }
${disposeAfterThreadCrash}\
  if (__wasiDisposed) {
    return Promise.resolve()
  }

  let resolveDispose
  let rejectDispose
  const disposePromise = new Promise((resolve, reject) => {
    resolveDispose = resolve
    rejectDispose = reject
  })
  __wasiDisposePromise = disposePromise

  let result
  try {
    result = __startWasiDisposal()
  } catch (error) {
${settleDisposalAfterThreadCrash('    ', 'return disposePromise')}\
    __wasiDisposePromise = undefined
    rejectDispose(error)
    return disposePromise
  }

  Promise.resolve(result).then(
    (value) => {
      __wasiDisposed = true
      resolveDispose(value)
    },
    (error) => {
${settleDisposalAfterThreadCrash('      ', 'return')}\
      __wasiDisposePromise = undefined
      rejectDispose(error)
    },
  )
  return disposePromise
}

function __publishWasiDispose(exports) {
  Object.defineProperty(exports, __wasiDisposeSymbol, {
    configurable: false,
    enumerable: false,
    value: __disposeWasiBinding,
    writable: false,
  })
}
`
}

/** The loader sets `__currentThreadHostsDisposer` when it installs the hosts. */
export const CURRENT_THREAD_HOSTS = `
let __currentThreadHostsDisposer

function __reportCurrentThreadHostDisposalError(error) {
  try {
    const consoleHost = globalThis.console
    if (consoleHost && typeof consoleHost.error === 'function') {
      consoleHost.error(error)
    }
  } catch {}
}

/**
 * Unregister the CurrentThread task and timer hosts this loader installed.
 * Idempotent, and never throws: an unregister failure must not abort
 * \`Context.destroy()\`, which would retain the whole environment over a
 * bookkeeping error. The failure is reported instead.
 */
function __disposeCurrentThreadHosts() {
  const dispose = __currentThreadHostsDisposer
  if (dispose === undefined) {
    return
  }
  __currentThreadHostsDisposer = undefined
  try {
    dispose()
  } catch (error) {
    __reportCurrentThreadHostDisposalError(error)
  }
}
`

/** Threaded loaders only: the timers ask the crash latch before they settle. */
export const CURRENT_THREAD_HOST_TIMERS = `
/**
 * The CurrentThread timer host arms one referenced \`setTimeout\` per sleep in
 * flight, so a long sleep holds the event loop open until it fires.
 * \`__disposeCurrentThreadHosts\` releases them, but only
 * \`__destroyEmnapiContext\` calls it, and the crash disposal never gets there:
 * after a wasm thread died it must not enter wasm, and both the host
 * unregister calls and a settled timer promise do. A dispose() that rejected
 * after a crash then left the process alive until the longest sleep ended.
 *
 * So the loader keeps the package's own \`cancel\` for every timer in flight,
 * and \`__releaseCurrentThreadHostTimers\` calls them after a crash. \`cancel\`
 * is plain JavaScript: it clears the host timeout and resolves the package's
 * promise. The promise the addon holds is the one below, and once released it
 * never settles, so nothing is handed back to wasm. A sleep armed after that
 * is never armed at all.
 *
 * A crash counts as a release on its own, before any dispose(): the crash
 * latch is up from the moment a worker raises the flag, and a timer that
 * fires in between must not settle into wasm either, the same way
 * \`__wasiSetImmediate\` drops emnapi's deferred calls then.
 */
const __currentThreadHostTimerCancels = new Set()
let __currentThreadHostTimersReleased = false

function __scheduleCurrentThreadHostTimer(schedule, cancel, id, ms) {
  if (__currentThreadHostTimersReleased || __hasWasiThreadCrashed()) {
    return new Promise(() => {})
  }
  const scheduled = schedule(id, ms)
  if (!__isThenable(scheduled)) {
    return scheduled
  }
  const release = () => cancel(id)
  __currentThreadHostTimerCancels.add(release)
  const settle = (settleUnreleased) => (outcome) => {
    __currentThreadHostTimerCancels.delete(release)
    return __currentThreadHostTimersReleased || __hasWasiThreadCrashed()
      ? new Promise(() => {})
      : settleUnreleased(outcome)
  }
  return Promise.resolve(scheduled).then(
    settle((value) => value),
    settle((error) => {
      throw error
    }),
  )
}

/**
 * The binding as \`installCurrentThreadHosts\` should see it: every export
 * reads through, and \`registerTimerHost\` hands the addon a \`schedule\` that
 * records its \`cancel\`. A binding without a callable \`registerTimerHost\` is
 * passed through, so the package reports the mismatch as before.
 */
function __trackCurrentThreadHostTimers(binding) {
  let registerTimerHost
  try {
    registerTimerHost = binding.registerTimerHost
  } catch {
    return binding
  }
  if (typeof registerTimerHost !== 'function') {
    return binding
  }
  const view = Object.create(binding)
  Object.defineProperty(view, 'registerTimerHost', {
    configurable: true,
    enumerable: true,
    writable: true,
    value: function (...args) {
      const [, , schedule, cancel] = args
      if (typeof schedule === 'function' && typeof cancel === 'function') {
        args[2] = (id, ms) =>
          __scheduleCurrentThreadHostTimer(schedule, cancel, id, ms)
      }
      return Reflect.apply(registerTimerHost, this, args)
    },
  })
  return view
}

/**
 * Clears every CurrentThread host timeout without entering wasm. Idempotent;
 * a \`cancel\` that fails has already reported itself.
 */
function __releaseCurrentThreadHostTimers() {
  __currentThreadHostTimersReleased = true
  const releases = [...__currentThreadHostTimerCancels]
  __currentThreadHostTimerCancels.clear()
  for (const release of releases) {
    try {
      release()
    } catch {}
  }
}
`

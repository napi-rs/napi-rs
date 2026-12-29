// Fakes that the host tests share: a binding that records its host calls, and
// timers under the control of a test.

export function createBindingHarness() {
  const state = {
    activeRegistrations: new Set(),
    reservedRegistrations: new Set(),
    nextRegistrationLow: 1,
    version: 4,
  }
  const calls = {
    getVersion: 0,
    isActive: [],
    registerTaskHost: [],
    registerTimerHost: [],
    reserve: 0,
    unregisterTaskHost: [],
    unregisterTimerHost: [],
  }
  const callbacks = {
    schedule: undefined,
    cancel: undefined,
  }
  const binding = {
    getCurrentThreadTaskHostContractVersion: () => {
      calls.getVersion += 1
      return state.version
    },
    isCurrentThreadHostRegistrationActive: (high, low) => {
      calls.isActive.push([high, low])
      return state.activeRegistrations.has(`${high}:${low}`)
    },
    reserveCurrentThreadHostRegistration: () => {
      calls.reserve += 1
      const registration = { high: 0, low: state.nextRegistrationLow++ }
      state.reservedRegistrations.add(
        `${registration.high}:${registration.low}`,
      )
      return registration
    },
    registerCurrentThreadTaskHost: (high, low) => {
      calls.registerTaskHost.push([high, low])
      if (!state.reservedRegistrations.delete(`${high}:${low}`)) {
        throw new TypeError('task-host registration was not reserved')
      }
      state.activeRegistrations.add(`${high}:${low}`)
    },
    registerTimerHost: (high, low, schedule, cancel) => {
      calls.registerTimerHost.push([high, low])
      if (!state.reservedRegistrations.delete(`${high}:${low}`)) {
        throw new TypeError('timer-host registration was not reserved')
      }
      callbacks.schedule = schedule
      callbacks.cancel = cancel
      state.activeRegistrations.add(`${high}:${low}`)
    },
    unregisterCurrentThreadTaskHost: (high, low) => {
      calls.unregisterTaskHost.push([high, low])
      state.reservedRegistrations.delete(`${high}:${low}`)
      state.activeRegistrations.delete(`${high}:${low}`)
    },
    unregisterTimerHost: (high, low) => {
      calls.unregisterTimerHost.push([high, low])
      state.reservedRegistrations.delete(`${high}:${low}`)
      state.activeRegistrations.delete(`${high}:${low}`)
    },
  }
  return { binding, callbacks, calls, state }
}

export function createFakeTimerHost() {
  let nextHandle = 1
  const pending = new Map()
  const host = {
    pending,
    setTimeout: (callback, delay) => {
      const handle = nextHandle++
      pending.set(handle, { callback, delay })
      return handle
    },
    clearTimeout: (handle) => {
      pending.delete(handle)
    },
    fireNext: () => {
      const [handle] = pending.keys()
      const entry = pending.get(handle)
      pending.delete(handle)
      entry.callback()
    },
    nextDelay: () => {
      const [entry] = pending.values()
      return entry?.delay
    },
  }
  return host
}

export function stubGlobalTimers(t, setTimeoutImpl, clearTimeoutImpl) {
  const realSetTimeout = globalThis.setTimeout
  const realClearTimeout = globalThis.clearTimeout
  globalThis.setTimeout = setTimeoutImpl
  globalThis.clearTimeout = clearTimeoutImpl
  t.after(() => {
    globalThis.setTimeout = realSetTimeout
    globalThis.clearTimeout = realClearTimeout
  })
}

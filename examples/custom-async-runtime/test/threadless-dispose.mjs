import assert from 'node:assert/strict'
import { access } from 'node:fs/promises'
import { dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'
import { spawnSync } from 'node:child_process'

export async function testThreadlessDispose() {
  // The drain is the one part of disposal that can fail on its own: it yields
  // real event-loop turns, and scheduling a macrotask is a host call. A
  // host-provided or patched `setImmediate` that throws makes the very first
  // turn reject, and the loaders keep disposal retryable after a rejection —
  // `__wasiDisposePromise` is cleared, `dispose()` can be called again.
  //
  // So the "already drained" flag may not be set before the wait has actually
  // finished. Set up front, the retry skips the drain entirely and destroys the
  // context with the barrier's settlements still in the threadsafe-function
  // queue, where `Context.destroy()`'s cleanup hook discards them with a null
  // env — the promises the barrier exists to settle hang forever, and this time
  // nothing is left that could ever settle them.
  //
  // Both generated loaders track the flag separately, so both are driven.
  const packageDirectory = dirname(dirname(fileURLToPath(import.meta.url)))
  const eagerLoaderPath = join(
    packageDirectory,
    'custom_async_runtime.wasip1.cjs',
  )
  const deferredLoaderPath = join(
    packageDirectory,
    'custom_async_runtime.wasip1-deferred.js',
  )
  const wasmPath = join(
    packageDirectory,
    'custom_async_runtime.wasm32-wasip1.wasm',
  )
  await access(eagerLoaderPath)
  await access(deferredLoaderPath)

  for (const flavor of ['eager', 'deferred']) {
    const load =
      flavor === 'eager'
        ? `
        const require = createRequire(${JSON.stringify(import.meta.url)})
        const binding = require(${JSON.stringify(eagerLoaderPath)})
        const dispose = binding[Symbol.for('napi.rs.wasi.dispose')]
      `
        : `
        const { createInstance } = await import(
          pathToFileURL(${JSON.stringify(deferredLoaderPath)}).href
        )
        const wasmModule = await WebAssembly.compile(
          readFileSync(${JSON.stringify(wasmPath)}),
        )
        const instance = await createInstance(wasmModule)
        const binding = instance.exports
        const dispose = () => instance.dispose()
      `
    const poisonedDrain = spawnSync(
      process.execPath,
      [
        '--input-type=module',
        '-e',
        `
        import { readFileSync } from 'node:fs'
        import { createRequire } from 'node:module'
        import { pathToFileURL } from 'node:url'

        const realSetImmediate = globalThis.setImmediate
        const timeout = setTimeout(() => {
          console.error('POISONED_DRAIN_TIMEOUT')
          process.exit(46)
        }, 30_000)
        timeout.unref?.()

        ${load}

        // In flight when the barrier runs, so its cancellation settle goes
        // through the threadsafe-function queue and the drain has something to
        // wait for.
        let queued = 'PENDING'
        binding.asyncDouble(21).then(
          (value) => { queued = 'RESOLVED: ' + value },
          (error) => { queued = 'REJECTED: ' + error.message },
        )

        // Break only the drain's scheduling: the barrier itself must still run,
        // otherwise this proves nothing.
        let broken = true
        globalThis.setImmediate = function (...args) {
          if (broken) {
            throw new Error('host setImmediate is broken')
          }
          return realSetImmediate(...args)
        }

        let first = 'RESOLVED'
        try {
          await dispose()
        } catch (error) {
          first = 'REJECTED: ' + error.message
        }

        broken = false
        globalThis.setImmediate = realSetImmediate

        let second = 'RESOLVED'
        try {
          await dispose()
        } catch (error) {
          second = 'REJECTED: ' + error.message
        }

        // Well past the two turns @emnapi/core needs: if the settlement did not
        // land by now, it never will.
        for (let index = 0; index < 80; index++) {
          await new Promise((resolve) => realSetImmediate(resolve))
        }
        console.error('POISONED_DRAIN_FIRST ' + first)
        console.error('POISONED_DRAIN_SECOND ' + second)
        console.error('POISONED_DRAIN_QUEUED ' + queued)
        process.exit(0)
      `,
      ],
      { encoding: 'utf8', timeout: 60_000 },
    )
    const poisonedDrainOutput = `${poisonedDrain.stdout}\n${poisonedDrain.stderr}`
    assert.equal(poisonedDrain.error, undefined, poisonedDrain.error?.stack)
    assert.equal(poisonedDrain.signal, null, poisonedDrainOutput)
    assert.equal(poisonedDrain.status, 0, poisonedDrainOutput)
    // The first disposal has to have failed *in the drain*, otherwise the retry
    // below never exercises the flag and everything after it is vacuous.
    assert.match(
      poisonedDrainOutput,
      /POISONED_DRAIN_FIRST REJECTED: host setImmediate is broken/,
      `the ${flavor} loader's drain must surface a failed macrotask schedule:\n${poisonedDrainOutput}`,
    )
    assert.match(
      poisonedDrainOutput,
      /POISONED_DRAIN_SECOND RESOLVED/,
      `the ${flavor} loader's retried disposal must succeed:\n${poisonedDrainOutput}`,
    )
    assert.match(
      poisonedDrainOutput,
      /POISONED_DRAIN_QUEUED RESOLVED: 42/,
      `a drain that failed must not mark itself complete: the ${flavor} loader's retried disposal has to wait for the queued settlements again instead of destroying the environment out from under them:\n${poisonedDrainOutput}`,
    )
  }

  // The drain's other failure mode: the wait runs out of turns with
  // `napi_wasm_env_cleanup_pending` still nonzero — a settlement whose delivery
  // is delayed past the bound. Marking that "finished" would be
  // indistinguishable from the stranding above: disposal would destroy the
  // context, whose cleanup hook discards the still-queued settlement with a
  // null env. The loaders must instead reject with
  // ERR_NAPI_WASI_CLEANUP_PENDING, leave the drained flag unset, decline to
  // destroy, and let a later dispose() wait for the queue again.
  //
  // A genuinely late delivery cannot be produced deterministically — the drain
  // itself yields the very turns @emnapi/core dispatches on — so the counter is
  // forced instead: `WebAssembly.Instance.prototype.exports` is a configurable
  // accessor, and wrapping it before the loader runs lets the harness clamp
  // `napi_wasm_env_cleanup_pending` to >= 1 while `stuck` is set, leaving every
  // other export untouched. The clamp also stands in for a counter that is
  // simply stuck: each dispose() attempt costs one bounded wait and one
  // rejection, never a stranded promise, and the retry after `stuck` is lifted
  // succeeds.
  for (const flavor of ['eager', 'deferred']) {
    const load =
      flavor === 'eager'
        ? `
        const require = createRequire(${JSON.stringify(import.meta.url)})
        const binding = require(${JSON.stringify(eagerLoaderPath)})
        const dispose = binding[Symbol.for('napi.rs.wasi.dispose')]
      `
        : `
        const { createInstance } = await import(
          pathToFileURL(${JSON.stringify(deferredLoaderPath)}).href
        )
        const wasmModule = await WebAssembly.compile(
          readFileSync(${JSON.stringify(wasmPath)}),
        )
        const instance = await createInstance(wasmModule)
        const binding = instance.exports
        const dispose = () => instance.dispose()
      `
    const stuckPending = spawnSync(
      process.execPath,
      [
        '--input-type=module',
        '-e',
        `
        import { readFileSync } from 'node:fs'
        import { createRequire } from 'node:module'
        import { pathToFileURL } from 'node:url'

        const timeout = setTimeout(() => {
          console.error('STUCK_PENDING_TIMEOUT')
          process.exit(46)
        }, 30_000)
        timeout.unref?.()

        // Installed BEFORE the loader runs, so every read of
        // \`instance.exports\` — including the drain's — goes through the
        // wrapper. Only \`napi_wasm_env_cleanup_pending\` is touched, and only
        // its return value, and only while \`stuck\` is set: the real export
        // still runs, so the barrier and queue behave exactly as shipped. A
        // plain copy rather than a Proxy: the exports' properties are
        // non-configurable data properties, so a Proxy \`get\` trap is not
        // allowed to substitute their values.
        const exportsDescriptor = Object.getOwnPropertyDescriptor(
          WebAssembly.Instance.prototype,
          'exports',
        )
        let stuck = false
        const wrappedExports = new WeakMap()
        Object.defineProperty(WebAssembly.Instance.prototype, 'exports', {
          configurable: true,
          get() {
            const real = exportsDescriptor.get.call(this)
            let wrapped = wrappedExports.get(real)
            if (!wrapped) {
              wrapped = {}
              for (const name of Object.keys(real)) {
                const value = real[name]
                if (
                  name === 'napi_wasm_env_cleanup_pending' &&
                  typeof value === 'function'
                ) {
                  wrapped[name] = (...args) => {
                    const pending = value(...args)
                    return stuck ? Math.max(pending, 1) : pending
                  }
                } else {
                  wrapped[name] = value
                }
              }
              wrappedExports.set(real, wrapped)
            }
            return wrapped
          },
        })

        ${load}

        // In flight when the barrier runs, so a real settlement is queued and
        // the drain has a genuine wait to perform before the clamp takes over.
        let queued = 'PENDING'
        binding.asyncDouble(21).then(
          (value) => { queued = 'RESOLVED: ' + value },
          (error) => { queued = 'REJECTED: ' + error.message },
        )

        stuck = true
        let first = 'RESOLVED'
        let firstCode = 'NONE'
        try {
          await dispose()
        } catch (error) {
          first = 'REJECTED: ' + error.message
          firstCode = String(error.code)
        }
        stuck = false

        let second = 'RESOLVED'
        try {
          await dispose()
        } catch (error) {
          second = 'REJECTED: ' + error.message
        }

        console.error('STUCK_PENDING_FIRST ' + first)
        console.error('STUCK_PENDING_FIRST_CODE ' + firstCode)
        console.error('STUCK_PENDING_SECOND ' + second)
        console.error('STUCK_PENDING_QUEUED ' + queued)
        process.exit(0)
      `,
      ],
      { encoding: 'utf8', timeout: 60_000 },
    )
    const stuckPendingOutput = `${stuckPending.stdout}\n${stuckPending.stderr}`
    assert.equal(stuckPending.error, undefined, stuckPending.error?.stack)
    assert.equal(stuckPending.signal, null, stuckPendingOutput)
    assert.equal(stuckPending.status, 0, stuckPendingOutput)
    // Direction one: nonzero at the bound must reject as retryable, not count
    // as finished — with the shipped behavior the first dispose() RESOLVES here
    // and the context is destroyed over the (apparently) still-queued
    // settlement.
    assert.match(
      stuckPendingOutput,
      /STUCK_PENDING_FIRST REJECTED: .*still reports 1 queued settlement/,
      `the ${flavor} loader must reject a drain whose counter is still nonzero at the turn limit:\n${stuckPendingOutput}`,
    )
    assert.match(
      stuckPendingOutput,
      /STUCK_PENDING_FIRST_CODE ERR_NAPI_WASI_CLEANUP_PENDING/,
      `the ${flavor} loader's turn-limit rejection must carry its documented code:\n${stuckPendingOutput}`,
    )
    // Direction two: the failure is retryable, and a counter that reads zero
    // again disposes cleanly.
    assert.match(
      stuckPendingOutput,
      /STUCK_PENDING_SECOND RESOLVED/,
      `the ${flavor} loader's disposal must stay retryable after a turn-limit rejection:\n${stuckPendingOutput}`,
    )
    // The declined destroy left the environment intact while the real queue was
    // delivered during the bounded wait: the in-flight task's settlement
    // reached its promise instead of being discarded.
    assert.match(
      stuckPendingOutput,
      /STUCK_PENDING_QUEUED RESOLVED: 42/,
      `a turn-limit rejection must not destroy the context out from under the queued settlement:\n${stuckPendingOutput}`,
    )
  }

  // `Context.destroy()` is a live method on an object the loader does not own
  // exclusively: an embedder or test harness that got hold of the context, or
  // emnapi's own `beforeExit` auto-destroy on a host where `suppressDestroy()`
  // is missing, calls it without ever going through `dispose()`. destroy()
  // disables JavaScript *before* it runs cleanup hooks, and the threadsafe
  // function's hook then drains its queue with a null env — so a raw destroy
  // that skips `napi_prepare_wasm_env_cleanup` strands exactly the promises the
  // barrier exists to cancel and deliver. The generated loader must run the
  // barrier from the context's own `destroy`, not only from its disposal chain.
  const rawDestroy = spawnSync(
    process.execPath,
    [
      '--input-type=module',
      '-e',
      `
      import { createRequire } from 'node:module'
      import { pathToFileURL } from 'node:url'

      const timeout = setTimeout(() => {
        console.error('RAW_DESTROY_TIMEOUT')
        process.exit(46)
      }, 30_000)
      timeout.unref?.()

      // Resolve @emnapi/runtime from the LOADER's own location, so the
      // intercepted module object is byte-identical to the one the loader
      // destructures createContext from.
      const loaderRequire = createRequire(
        pathToFileURL(${JSON.stringify(eagerLoaderPath)}).href,
      )
      const runtime = loaderRequire('@emnapi/runtime')
      const realCreateContext = runtime.createContext
      let captured
      runtime.createContext = function (options) {
        captured = realCreateContext(options)
        return captured
      }
      let binding
      try {
        binding = loaderRequire(${JSON.stringify(eagerLoaderPath)})
      } finally {
        runtime.createContext = realCreateContext
      }
      if (!captured) {
        console.error('RAW_DESTROY_NO_CONTEXT')
        process.exit(45)
      }

      let outcome = 'PENDING'
      binding.asyncNever().then(
        () => { outcome = 'RESOLVED' },
        (error) => { outcome = 'REJECTED: ' + error.message },
      )

      // The whole point: no dispose(), no barrier by hand. Just destroy().
      captured.destroy()

      ;(async () => {
        // Well past the two turns @emnapi/core needs to dispatch its queue: if
        // the settlement did not land by now, it never will.
        for (let index = 0; index < 50; index++) {
          await new Promise((resolve) => setImmediate(resolve))
        }
        console.error('RAW_DESTROY_OUTCOME ' + outcome)
        process.exit(outcome.startsWith('REJECTED: ') ? 0 : 47)
      })()
      `,
    ],
    { encoding: 'utf8', timeout: 60_000 },
  )
  const rawDestroyOutput = `${rawDestroy.stdout}\n${rawDestroy.stderr}`
  assert.equal(rawDestroy.error, undefined, rawDestroy.error?.stack)
  assert.equal(rawDestroy.signal, null, rawDestroyOutput)
  assert.equal(
    rawDestroy.status,
    0,
    `a raw Context.destroy() must run the loader's teardown barrier: the promise of a task it cancels has to be settled, not discarded with the threadsafe-function queue:\n${rawDestroyOutput}`,
  )
  assert.match(rawDestroyOutput, /RAW_DESTROY_OUTCOME REJECTED: /)

  // The barrier settles the promises of the tasks it cancels *synchronously*:
  // `napi_prepare_wasm_env_cleanup` shuts the backend down while holding a
  // non-reentrant lifecycle mutex, and a cancelled task whose deferred settles
  // synchronously rejects its promise from inside that call. V8 runs promise
  // hooks synchronously too, so a `promiseHooks.onSettled` handler — or the
  // `async_hooks` `promiseResolve` hook `AsyncLocalStorage` installs — sees the
  // rejection while the addon is still inside the barrier. If such a handler
  // destroys the context, it re-enters the loader's `destroy` wrapper, and a
  // second trip into the export aborts the whole wasm instance:
  // `cannot recursively acquire mutex` -> `RuntimeError: unreachable`. Both the
  // raw `destroy()` entry point and `dispose()` run the barrier, so both reach
  // it. A nested destroy has to answer without touching the environment, and
  // the outer frame — which destroys as soon as the barrier returns — has to
  // deliver every settlement the barrier queued, not just the first one.
  for (const outerTeardown of ['destroy', 'dispose']) {
    const reentrantDestroy = spawnSync(
      process.execPath,
      [
        '--input-type=module',
        '-e',
        `
        import { createRequire } from 'node:module'
        import { pathToFileURL } from 'node:url'
        import { promiseHooks } from 'node:v8'

        const timeout = setTimeout(() => {
          console.error('REENTRANT_DESTROY_TIMEOUT')
          process.exit(46)
        }, 30_000)
        timeout.unref?.()

        const loaderRequire = createRequire(
          pathToFileURL(${JSON.stringify(eagerLoaderPath)}).href,
        )
        const runtime = loaderRequire('@emnapi/runtime')
        const realCreateContext = runtime.createContext
        let captured
        runtime.createContext = function (options) {
          captured = realCreateContext(options)
          return captured
        }
        let binding
        try {
          binding = loaderRequire(${JSON.stringify(eagerLoaderPath)})
        } finally {
          runtime.createContext = realCreateContext
        }
        if (!captured) {
          console.error('REENTRANT_DESTROY_NO_CONTEXT')
          process.exit(45)
        }
        const dispose = binding[Symbol.for('napi.rs.wasi.dispose')]

        // More than one, so a nested destroy that tore the environment down
        // mid-barrier would strand the ones the barrier had not reached yet.
        const outcomes = ['PENDING', 'PENDING', 'PENDING']
        for (let index = 0; index < outcomes.length; index++) {
          binding.asyncNever().then(
            () => { outcomes[index] = 'RESOLVED' },
            (error) => { outcomes[index] = 'REJECTED: ' + error.message },
          )
        }

        // Armed only for the teardown below, and fires once: the first promise
        // to settle after this point is one the barrier is cancelling, from
        // inside the barrier.
        let armed = false
        let fired = false
        const stopHook = promiseHooks.onSettled(() => {
          if (!armed || fired) {
            return
          }
          fired = true
          captured.destroy()
        })

        armed = true
        ${
          outerTeardown === 'destroy'
            ? 'captured.destroy()'
            : `dispose().then(
          () => { console.error('REENTRANT_DESTROY_DISPOSE settled') },
          (error) => {
            console.error('REENTRANT_DESTROY_DISPOSE rejected: ' + error.message)
          },
        )`
        }

        ;(async () => {
          for (let index = 0; index < 50; index++) {
            await new Promise((resolve) => setImmediate(resolve))
          }
          stopHook()
          console.error('REENTRANT_DESTROY_HOOK_FIRED ' + fired)
          for (const outcome of outcomes) {
            console.error('REENTRANT_DESTROY_OUTCOME ' + outcome)
          }
          process.exit(
            fired && outcomes.every((outcome) => outcome.startsWith('REJECTED: '))
              ? 0
              : 47,
          )
        })()
        `,
      ],
      { encoding: 'utf8', timeout: 60_000 },
    )
    const reentrantDestroyOutput = `${reentrantDestroy.stdout}\n${reentrantDestroy.stderr}`
    const reentrantDestroyMessage = `a context.destroy() reentered from a promise hook that fired inside the teardown barrier (outer teardown: ${outerTeardown}()) must be a no-op, not a second trip into napi_prepare_wasm_env_cleanup:\n${reentrantDestroyOutput}`
    assert.equal(
      reentrantDestroy.error,
      undefined,
      reentrantDestroy.error?.stack,
    )
    assert.equal(reentrantDestroy.signal, null, reentrantDestroyOutput)
    assert.doesNotMatch(
      reentrantDestroyOutput,
      /cannot recursively acquire mutex/,
      reentrantDestroyMessage,
    )
    assert.doesNotMatch(
      reentrantDestroyOutput,
      /RuntimeError: unreachable/,
      reentrantDestroyMessage,
    )
    assert.equal(reentrantDestroy.status, 0, reentrantDestroyMessage)
    assert.match(reentrantDestroyOutput, /REENTRANT_DESTROY_HOOK_FIRED true/)
    assert.equal(
      reentrantDestroyOutput.split('REENTRANT_DESTROY_OUTCOME REJECTED: ')
        .length - 1,
      3,
      `every promise the barrier cancelled has to be delivered, not only the one whose settlement reentered destroy():\n${reentrantDestroyOutput}`,
    )
  }

  // The nested-destroy no-op above rests on one assumption: the frame that
  // started the barrier destroys the moment the barrier returns, still
  // synchronously. The deferred loader's instance `dispose()` breaks it — it
  // runs the barrier and then *yields* for the settlement drain before it ever
  // reaches the destroyer. A promise hook firing inside that barrier can call
  // the same instance's `dispose()` again, and the nested frame finds the
  // barrier flagged in flight, prepares nothing, drains nothing, and falls
  // straight through to the context destroyer — whose `Context.destroy()` is
  // the wrapper's no-op. Uncoalesced, the nested frame records a destruction
  // that never happened, the outer frame then skips the real one, both promises
  // resolve, and the context is retained with its cleanup hooks unrun.
  // `dispose()` has to coalesce reentrancy the way the eager loaders'
  // `__disposeWasiBinding` does, before the barrier runs.
  //
  // Whether the real destroy ran is read off `@emnapi/runtime`'s own
  // `Context.prototype.destroy`, patched before the loader creates its context:
  // the loader captures `context.destroy` from the prototype and wraps it, so
  // the counter below counts exactly the calls that reached emnapi. The ESM
  // entry is resolved from the package manifest so it is the same module
  // instance the loader imported, not the `require` condition's CJS twin.
  const reentrantDispose = spawnSync(
    process.execPath,
    [
      '--input-type=module',
      '-e',
      `
      import { readFileSync } from 'node:fs'
      import { createRequire } from 'node:module'
      import { pathToFileURL } from 'node:url'
      import { promiseHooks } from 'node:v8'

      const timeout = setTimeout(() => {
        console.error('REENTRANT_DISPOSE_TIMEOUT')
        process.exit(46)
      }, 30_000)
      timeout.unref?.()

      const loaderUrl = pathToFileURL(
        ${JSON.stringify(deferredLoaderPath)},
      ).href
      const manifestPath = createRequire(loaderUrl).resolve(
        '@emnapi/runtime/package.json',
      )
      const { Context } = await import(
        new URL(
          JSON.parse(readFileSync(manifestPath, 'utf8')).exports['.'].import,
          pathToFileURL(manifestPath),
        ).href
      )
      const realDestroy = Context.prototype.destroy
      let destroys = 0
      Context.prototype.destroy = function () {
        destroys++
        return realDestroy.apply(this, arguments)
      }

      const { createInstance } = await import(loaderUrl)
      const wasmModule = await WebAssembly.compile(
        readFileSync(${JSON.stringify(wasmPath)}),
      )
      const instance = await createInstance(wasmModule)

      // In flight when the barrier runs, so the barrier cancels it and settles
      // its promise synchronously — from inside the barrier, which is what arms
      // the hook below.
      let task = 'PENDING'
      instance.exports.asyncNever().then(
        () => { task = 'RESOLVED' },
        (error) => { task = 'REJECTED: ' + error.message },
      )

      let armed = false
      let fired = false
      let nested = 'NONE'
      const stopHook = promiseHooks.onSettled(() => {
        if (!armed || fired) {
          return
        }
        fired = true
        nested = 'PENDING'
        instance.dispose().then(
          () => { nested = 'RESOLVED' },
          (error) => { nested = 'REJECTED: ' + error.message },
        )
      })

      armed = true
      let outer = 'RESOLVED'
      try {
        await instance.dispose()
      } catch (error) {
        outer = 'REJECTED: ' + error.message
      }
      stopHook()
      for (let index = 0; index < 60; index++) {
        await new Promise((resolve) => setImmediate(resolve))
      }
      console.error('REENTRANT_DISPOSE_HOOK_FIRED ' + fired)
      console.error('REENTRANT_DISPOSE_OUTER ' + outer)
      console.error('REENTRANT_DISPOSE_NESTED ' + nested)
      console.error('REENTRANT_DISPOSE_DESTROYS ' + destroys)
      console.error('REENTRANT_DISPOSE_TASK ' + task)
      process.exit(0)
      `,
    ],
    { encoding: 'utf8', timeout: 60_000 },
  )
  const reentrantDisposeOutput = `${reentrantDispose.stdout}\n${reentrantDispose.stderr}`
  assert.equal(reentrantDispose.error, undefined, reentrantDispose.error?.stack)
  assert.equal(reentrantDispose.signal, null, reentrantDisposeOutput)
  assert.equal(reentrantDispose.status, 0, reentrantDisposeOutput)
  // Without this the rest is vacuous: nothing reentered dispose().
  assert.match(
    reentrantDisposeOutput,
    /REENTRANT_DISPOSE_HOOK_FIRED true/,
    `a promise the barrier cancelled has to settle from inside the barrier, or nothing reenters dispose():\n${reentrantDisposeOutput}`,
  )
  assert.match(
    reentrantDisposeOutput,
    /REENTRANT_DISPOSE_TASK REJECTED: /,
    `the cancelled task's promise still has to be delivered:\n${reentrantDisposeOutput}`,
  )
  assert.match(
    reentrantDisposeOutput,
    /REENTRANT_DISPOSE_OUTER RESOLVED/,
    reentrantDisposeOutput,
  )
  assert.match(
    reentrantDisposeOutput,
    /REENTRANT_DISPOSE_NESTED RESOLVED/,
    `a dispose() reentered from a promise hook has to join the disposal already running, not fail:\n${reentrantDisposeOutput}`,
  )
  assert.match(
    reentrantDisposeOutput,
    /REENTRANT_DISPOSE_DESTROYS 1/,
    `a dispose() reentered from inside the teardown barrier must not make the real Context.destroy() disappear: the nested call has to coalesce with the one already running instead of recording a destroy the wrapper skipped:\n${reentrantDisposeOutput}`,
  )
}

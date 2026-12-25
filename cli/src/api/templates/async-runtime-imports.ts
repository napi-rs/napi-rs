export const ASYNC_RUNTIME_BOOTSTRAP_IMPORT = `import { installCurrentThreadHosts as __installCurrentThreadHosts } from '@napi-rs/async-runtime'\n`

// Deferred loaders create N independent instances per realm, each with its own
// emnapi context and its own `napiModule.exports`, so they use the
// per-instance helpers rather than `installCurrentThreadHosts`: those return
// exact, idempotent disposers with no realm-global dedup, roll themselves
// back on a setup failure, and degrade to a no-op disposer when the realm has
// no `setTimeout`/`clearTimeout`.
// The `/workerd` subpath, not the barrel: the barrel's `index.cjs` also
// requires `current-thread-hosts.cjs`, whose realm-global registry and Node
// timer-handle bookkeeping these loaders never execute, and a CJS barrel is
// not tree-shakeable out of a worker bundle.
export const ASYNC_RUNTIME_DEFERRED_IMPORT = `import {
  registerWorkerdCurrentThreadTaskHost as __registerWorkerdCurrentThreadTaskHost,
  registerWorkerdTimerHost as __registerWorkerdTimerHost,
} from '@napi-rs/async-runtime/workerd'
`

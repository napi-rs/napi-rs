// `@tybys/wasm-util` 0.11.0 dropped its CommonJS build: its package exports
// only an ESM entry, which the CommonJS runtime entry cannot `require()`.
// Bundle it into `dist/wasm-util.cjs` for `runtime.cjs`; the ESM entries
// keep re-exporting the dependency directly.
export * from '@tybys/wasm-util'

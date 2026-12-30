// Run after `node cli/cli.mjs build --cwd examples/emscripten-reexport
// --target wasm32-unknown-emscripten --platform` (a dev build: no LTO).
import assert from 'node:assert/strict'

const binding = await import('./emscripten_reexport.emscripten.mjs')
assert.equal(typeof binding.ComplexClass, 'function', 'ComplexClass is missing')
assert.equal(new binding.ComplexClass('value', 21).methodTwo(), 42)
console.log('re-exported napi-shared items are registered')

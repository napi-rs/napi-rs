// The Emscripten loader is ESM with top-level await, so index.cjs cannot
// require() it. Load it first and seed index.cjs's require cache with it.
import { createRequire, Module } from 'node:module'
import { dirname } from 'node:path'

const require = createRequire(import.meta.url)
const filename = require.resolve('./index.cjs')

// Child processes the suite spawns load index.cjs too; hand them the shim.
// A URL, because NODE_OPTIONS splits a path with spaces.
const importFlag = `--import=${import.meta.url}`
if (!(process.env.NODE_OPTIONS ?? '').includes(importFlag)) {
  process.env.NODE_OPTIONS =
    `${process.env.NODE_OPTIONS ?? ''} ${importFlag}`.trim()
}

const { default: binding } = await import('./example.emscripten.mjs')
const mod = new Module(filename)
mod.filename = filename
mod.paths = Module._nodeModulePaths(dirname(filename))
mod.exports = binding
mod.loaded = true
require.cache[filename] = mod

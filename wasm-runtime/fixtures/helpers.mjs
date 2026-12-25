import { EventEmitter, once } from 'node:events'
import { cp, mkdir, symlink } from 'node:fs/promises'
import { join } from 'node:path'

const RUNTIME_ENTRIES = [
  'runtime.cjs',
  'runtime.js',
  'runtime-node.js',
  'emnapi-instantiate.js',
  'dist/emnapi-pairing.cjs',
  'dist/emnapi-pairing.js',
  'dist/emnapi-plugins.cjs',
  'dist/emnapi-plugins.js',
]

// Copy the runtime entries, and the bundles they load, into `directory`, which
// must already have a `dist` directory.
export const copyRuntimeEntries = (runtimeDirectory, directory) =>
  Promise.all(
    RUNTIME_ENTRIES.map((entry) =>
      cp(join(runtimeDirectory, entry), join(directory, entry)),
    ),
  )

// Install the runtime at `runtimeDirectory` into a project as a symlink.
export const linkRuntimePackage = async (
  runtimeDirectory,
  projectDirectory,
) => {
  const scope = join(projectDirectory, 'node_modules', '@napi-rs')
  await mkdir(scope, { recursive: true })
  await symlink(runtimeDirectory, join(scope, 'wasm-runtime'), 'dir')
}

// The events of `fixtures/plugins.wat`: `[kind, ...values]`.
export const createEventLog = () => {
  const events = []
  const emitter = new EventEmitter()
  return {
    events,
    record: (...event) => {
      events.push(event)
      emitter.emit(String(event[0]), event)
    },
    waitFor: (kind) => {
      const event = events.find(([type]) => type === kind)
      return event
        ? Promise.resolve(event)
        : once(emitter, String(kind)).then(([value]) => value)
    },
  }
}

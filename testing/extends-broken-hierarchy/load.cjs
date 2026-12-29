// Usage: node load.cjs <addon.node> [expected load error]
// Without an expected error, the addon must load and work.
const assert = require('node:assert')
const { Worker, isMainThread, workerData } = require('node:worker_threads')

const [addon, expected] = isMainThread ? process.argv.slice(2) : workerData

/** Loads the addon and checks the outcome. */
function check() {
  if (expected) {
    assert.throws(() => require(addon), { message: expected })
  } else {
    const { Parent, b, Child = b.Child } = require(addon)
    const child = Child.create()
    assert(child instanceof Parent)
    assert.equal(child.value, 1)
  }
}

check()
if (isMainThread) {
  // The hierarchy is validated once per process. Later loads, here and in
  // another environment, must report the same error and not wait or crash.
  check()
  new Worker(__filename, { workerData: [addon, expected] })
  setTimeout(() => {
    console.error('error: loading the addon in a worker hangs')
    process.exit(1)
  }, 30_000).unref()
}

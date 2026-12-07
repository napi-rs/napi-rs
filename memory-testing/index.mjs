import { createSuite } from './test-util.mjs'

await createSuite('reference')
await createSuite('tokio-future')
await createSuite('serde')
await createSuite('tsfn')
// Its 20 MB fixture is copied several times in each loop.
await createSuite('buffer', { memory: 768 * 1024 * 1024 })
await createSuite('returns-future')
await createSuite('abort-signal', { waitForExit: true })

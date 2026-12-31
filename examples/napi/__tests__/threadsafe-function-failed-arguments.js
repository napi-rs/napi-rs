import { createRequire } from 'node:module'

const require = createRequire(import.meta.url)

// Calls the binding function named on the command line with JSON that is nested too deeply to
// convert. The process has to end with that error: no Rust code gets it.
const { [process.argv[2]]: call } = require('../index.cjs')

call(() => {
  console.log('called')
  return 0
}, 129)

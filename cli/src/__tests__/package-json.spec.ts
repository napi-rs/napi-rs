import { readFile } from 'node:fs/promises'
import { dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'

import test from 'ava'

const packageJsonPath = join(
  dirname(fileURLToPath(import.meta.url)),
  '..',
  '..',
  'package.json',
)

test('exposes a bin entry matching the unscoped package name for npx', async (t) => {
  const packageJson = JSON.parse(await readFile(packageJsonPath, 'utf8')) as {
    name: string
    bin: Record<string, string>
  }
  const unscopedName = packageJson.name.split('/').pop()
  t.is(unscopedName, 'cli')
  t.is(packageJson.bin[unscopedName!], './dist/cli.js')
})


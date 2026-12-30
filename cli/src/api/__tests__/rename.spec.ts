import { existsSync } from 'node:fs'
import { mkdir, readFile, rm, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'

import ava, { type TestFn } from 'ava'
import { load as yamlLoad } from 'js-yaml'

import { renameProject } from '../rename.js'

const test = ava as TestFn<{
  tmpDir: string
}>

test.beforeEach((t) => {
  const timestamp = Date.now()
  const random = Math.random().toString(36).substring(7)
  t.context = {
    tmpDir: join(
      tmpdir(),
      'napi-rs-test',
      `rename-project-${timestamp}-${random}`,
    ),
  }
})

test.afterEach.always(async (t) => {
  if (existsSync(t.context.tmpDir)) {
    await rm(t.context.tmpDir, { recursive: true, force: true })
  }
})

async function createFixtureProject(
  cwd: string,
  options: {
    packageJson: Record<string, unknown>
    cargoPackageName: string
    configPath?: string
    configData?: Record<string, unknown>
  },
) {
  await mkdir(join(cwd, '.github', 'workflows'), { recursive: true })

  await writeFile(
    join(cwd, 'package.json'),
    `${JSON.stringify(options.packageJson, null, 2)}\n`,
  )
  await writeFile(
    join(cwd, 'Cargo.toml'),
    `[package]\nname = "${options.cargoPackageName}"\n`,
  )
  await writeFile(
    join(cwd, '.github', 'workflows', 'CI.yml'),
    'env:\n  APP_NAME: foo\njobs:\n  build:\n    runs-on: ubuntu-latest\n',
  )
  await writeFile(
    join(cwd, '.gitattributes'),
    'foo.wasi-browser.js linguist-generated=true\nfoo.wasi.cjs linguist-generated=true\n',
  )
  await writeFile(join(cwd, 'foo.wasi-browser.js'), 'browser binding\n')
  await writeFile(join(cwd, 'foo.wasi.cjs'), 'node binding\n')

  if (options.configPath && options.configData) {
    await writeFile(
      join(cwd, options.configPath),
      `${JSON.stringify(options.configData, null, 2)}\n`,
    )
  }
}

test('omitting binaryName keeps existing wasi artifact names and binary references', async (t) => {
  const projectPath = join(t.context.tmpDir, 'artifact-rename')

  await createFixtureProject(projectPath, {
    packageJson: {
      name: 'original',
      napi: {
        binaryName: 'foo',
        packageName: '@scope/original',
      },
    },
    cargoPackageName: 'foo',
  })

  await renameProject({
    cwd: projectPath,
    name: 'renamed',
  })

  const packageJson = JSON.parse(
    await readFile(join(projectPath, 'package.json'), 'utf8'),
  )
  const cargoToml = await readFile(join(projectPath, 'Cargo.toml'), 'utf8')
  const gitAttributes = await readFile(
    join(projectPath, '.gitattributes'),
    'utf8',
  )
  const ciYaml = yamlLoad(
    await readFile(join(projectPath, '.github', 'workflows', 'CI.yml'), 'utf8'),
  ) as any

  t.is(packageJson.name, 'renamed')
  t.is(packageJson.napi.binaryName, 'foo')
  t.is(packageJson.napi.packageName, '@scope/original')
  t.true(cargoToml.includes('name = "foo"'))
  t.true(existsSync(join(projectPath, 'foo.wasi-browser.js')))
  t.true(existsSync(join(projectPath, 'foo.wasi.cjs')))
  t.false(existsSync(join(projectPath, 'undefined.wasi-browser.js')))
  t.false(existsSync(join(projectPath, 'undefined.wasi.cjs')))
  t.true(gitAttributes.includes('foo.wasi-browser.js'))
  t.true(gitAttributes.includes('foo.wasi.cjs'))
  t.false(gitAttributes.includes('undefined.wasi-browser.js'))
  t.false(gitAttributes.includes('undefined.wasi.cjs'))
  t.is(ciYaml.env.APP_NAME, 'foo')
})

test('omitting binaryName preserves separated napi config fields', async (t) => {
  const projectPath = join(t.context.tmpDir, 'config-rename')

  await createFixtureProject(projectPath, {
    packageJson: {
      name: 'original',
    },
    cargoPackageName: 'foo',
    configPath: 'napi.json',
    configData: {
      binaryName: 'foo',
      packageName: '@scope/original',
    },
  })

  await renameProject({
    cwd: projectPath,
    configPath: 'napi.json',
    name: 'renamed',
  })

  const config = JSON.parse(
    await readFile(join(projectPath, 'napi.json'), 'utf8'),
  )

  t.is(config.binaryName, 'foo')
  t.is(config.packageName, '@scope/original')
  t.true(existsSync(join(projectPath, 'foo.wasi-browser.js')))
  t.true(existsSync(join(projectPath, 'foo.wasi.cjs')))
  t.false(existsSync(join(projectPath, 'undefined.wasi-browser.js')))
  t.false(existsSync(join(projectPath, 'undefined.wasi.cjs')))
})

test('repository updates package.json when provided', async (t) => {
  const projectPath = join(t.context.tmpDir, 'repository-rename')

  await createFixtureProject(projectPath, {
    packageJson: {
      name: 'original',
      repository: {
        type: 'git',
        url: 'https://example.com/old.git',
      },
      napi: {
        binaryName: 'foo',
        packageName: '@scope/original',
      },
    },
    cargoPackageName: 'foo',
  })

  await renameProject({
    cwd: projectPath,
    name: 'renamed',
    repository: 'https://example.com/new.git',
  })

  const packageJson = JSON.parse(
    await readFile(join(projectPath, 'package.json'), 'utf8'),
  )

  t.is(packageJson.name, 'renamed')
  t.is(packageJson.repository.url, 'https://example.com/new.git')
  t.is(packageJson.repository.type, 'git')
})

test('binaryName rename rewrites browser.js named by v1 WASI artifact metadata', async (t) => {
  const projectPath = join(t.context.tmpDir, 'v1-metadata-rename')

  // No `main` or `browser` field: the loader's v1 metadata is the only thing
  // that names `index.js` and `browser.js` as managed root entries. v1 has no
  // `managedRootEntries` field; it always meant `browser.js` plus `rootEntry`.
  await createFixtureProject(projectPath, {
    packageJson: {
      name: 'original',
      napi: {
        binaryName: 'foo',
        packageName: '@scope/original',
        targets: ['wasm32-wasip1-threads'],
      },
    },
    cargoPackageName: 'foo',
  })
  await writeFile(
    join(projectPath, 'foo.wasi.cjs'),
    '// napi-rs-artifact-metadata:{"version":1,"rootEntry":"index.js"}\nnode binding\n',
  )
  await writeFile(
    join(projectPath, 'index.js'),
    "module.exports = require('./foo.wasi.cjs')\n",
  )
  await writeFile(
    join(projectPath, 'browser.js'),
    "export * from './foo.wasi-browser.js'\n",
  )

  await renameProject({
    cwd: projectPath,
    binaryName: 'bar',
  })

  t.false(existsSync(join(projectPath, 'foo.wasi.cjs')))
  t.false(existsSync(join(projectPath, 'foo.wasi-browser.js')))
  t.true(existsSync(join(projectPath, 'bar.wasi.cjs')))
  t.true(existsSync(join(projectPath, 'bar.wasi-browser.js')))
  t.is(
    await readFile(join(projectPath, 'index.js'), 'utf8'),
    "module.exports = require('./bar.wasi.cjs')\n",
  )
  t.is(
    await readFile(join(projectPath, 'browser.js'), 'utf8'),
    "export * from './bar.wasi-browser.js'\n",
  )
})

test('binaryName rename renames the emscripten files and their package manifest', async (t) => {
  const projectPath = join(t.context.tmpDir, 'emscripten-rename')
  await createFixtureProject(projectPath, {
    packageJson: {
      name: 'original',
      napi: {
        binaryName: 'foo',
        packageName: '@scope/original',
        targets: ['wasm32-unknown-emscripten'],
      },
    },
    cargoPackageName: 'foo',
  })
  const packageDir = join(projectPath, 'npm', 'wasm32-emscripten')
  await mkdir(packageDir, { recursive: true })
  for (const dir of [projectPath, packageDir]) {
    await writeFile(
      join(dir, 'foo.emscripten.mjs'),
      "import __createEmscriptenModule from './foo.wasm32-emscripten.mjs'\n",
    )
    await writeFile(join(dir, 'foo.wasm32-emscripten.mjs'), 'glue\n')
    await writeFile(join(dir, 'foo.wasm32-emscripten.wasm'), 'wasm')
  }
  await writeFile(
    join(packageDir, 'package.json'),
    `${JSON.stringify(
      {
        name: '@scope/original-wasm32-emscripten',
        main: 'foo.emscripten.mjs',
        files: [
          'foo.wasm32-emscripten.wasm',
          'foo.wasm32-emscripten.mjs',
          'foo.emscripten.mjs',
        ],
        exports: { '.': { default: './foo.emscripten.mjs' } },
      },
      null,
      2,
    )}\n`,
  )

  await renameProject({
    cwd: projectPath,
    binaryName: 'bar',
  })

  for (const dir of [projectPath, packageDir]) {
    t.false(existsSync(join(dir, 'foo.emscripten.mjs')))
    t.true(existsSync(join(dir, 'bar.wasm32-emscripten.mjs')))
    t.true(existsSync(join(dir, 'bar.wasm32-emscripten.wasm')))
    t.is(
      await readFile(join(dir, 'bar.emscripten.mjs'), 'utf8'),
      "import __createEmscriptenModule from './bar.wasm32-emscripten.mjs'\n",
    )
  }
  const manifest = JSON.parse(
    await readFile(join(packageDir, 'package.json'), 'utf8'),
  )
  t.is(manifest.main, 'bar.emscripten.mjs')
  t.deepEqual(manifest.files, [
    'bar.wasm32-emscripten.wasm',
    'bar.wasm32-emscripten.mjs',
    'bar.emscripten.mjs',
  ])
  t.deepEqual(manifest.exports, { '.': { default: './bar.emscripten.mjs' } })
})

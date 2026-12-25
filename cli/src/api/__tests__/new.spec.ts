import { execFile } from 'node:child_process'
import { existsSync } from 'node:fs'
import { readFile, rm } from 'node:fs/promises'
import { join } from 'node:path'
import { pathToFileURL } from 'node:url'

import { parse as parseToml } from '@std/toml'
import ava, { type TestFn } from 'ava'
import { load as yamlLoad } from 'js-yaml'
import { subset } from 'semver'

import { NEW_PROJECT_TARGETS } from '../../utils/target.js'
import { GENERATED_WASI_BINDING, newProject } from '../new.js'

import { createTempDir } from './_helpers.js'

const test = ava as TestFn<{
  tmpDir: string
}>

test.beforeEach(async (t) => {
  t.context = { tmpDir: await createTempDir('new-project') }
})

test.afterEach.always(async (t) => {
  await rm(t.context.tmpDir, { recursive: true, force: true })
})

/** Creates a project and returns its parsed CI workflow. */
async function generateCi(
  tmpDir: string,
  name: string,
  options: Parameters<typeof newProject>[0],
) {
  const projectPath = join(tmpDir, name)
  await newProject({ ...options, path: projectPath })
  return yamlLoad(
    await readFile(
      join(projectPath, '.github', 'workflows', 'CI.yml'),
      'utf-8',
    ),
  ) as any
}

test('create a new project with default options', async (t) => {
  const projectPath = join(t.context.tmpDir, 'default-project')

  await newProject({
    path: projectPath,
    enableDefaultTargets: true,
  })

  t.true(existsSync(projectPath))
  t.true(existsSync(join(projectPath, 'package.json')))
  t.true(existsSync(join(projectPath, 'Cargo.toml')))
  t.true(existsSync(join(projectPath, 'src')))
  t.true(existsSync(join(projectPath, '.github', 'workflows', 'CI.yml')))

  // Check package.json
  const pkgJson = JSON.parse(
    await readFile(join(projectPath, 'package.json'), 'utf-8'),
  )
  t.is(pkgJson.name, 'default-project')
  t.is(pkgJson.napi.binaryName, 'default-project')
  t.is(pkgJson.license, 'MIT')
  t.truthy(pkgJson.engines.node)
  t.false('browser' in pkgJson)
  t.false(pkgJson.files.includes('browser.js'))
  t.falsy(existsSync(join(projectPath, 'browser.js')))
  t.falsy(existsSync(join(projectPath, 'default-project.wasi-browser.js')))
  t.falsy(existsSync(join(projectPath, 'wasi-worker-browser.mjs')))
  t.falsy(existsSync(join(projectPath, 'wasi-worker.mjs')))
  const gitAttributes = await readFile(
    join(projectPath, '.gitattributes'),
    'utf-8',
  )
  t.false(gitAttributes.includes('default-project.wasi-browser.js'))
  t.false(gitAttributes.includes('default-project.wasi.cjs'))
  t.false(gitAttributes.includes('wasi-worker-browser.mjs'))
  t.false(gitAttributes.includes('wasi-worker.mjs'))
  const ciYaml = await readFile(
    join(projectPath, '.github', 'workflows', 'CI.yml'),
    'utf-8',
  )
  const yamlObject = yamlLoad(ciYaml) as any
  t.is(yamlObject.env.APP_NAME, 'default-project')
  t.falsy(yamlObject.jobs.publish.needs.includes('wasm32-wasip1-threads'))
  t.falsy(
    yamlObject.jobs['test-linux-binding'].strategy.matrix.target.includes(
      'aarch64-unknown-linux-musl',
    ),
  )
})

test('create a new project with custom name', async (t) => {
  const projectPath = join(t.context.tmpDir, 'custom-name-dir')

  await newProject({
    path: projectPath,
    name: '@my-scope/custom-package',
    enableDefaultTargets: true,
  })

  t.true(existsSync(projectPath))

  const pkgJson = JSON.parse(
    await readFile(join(projectPath, 'package.json'), 'utf-8'),
  )
  t.is(pkgJson.name, '@my-scope/custom-package')
  t.is(pkgJson.napi.binaryName, 'custom-package')

  const cargoToml = await readFile(join(projectPath, 'Cargo.toml'), 'utf-8')
  // Verify that the package name was properly renamed to follow Rust naming conventions
  t.true(cargoToml.includes('name = "custom_package"'))
})

test('create a new project with custom path', async (t) => {
  const customPath = join(t.context.tmpDir, 'nested', 'folders', 'my-project')

  await newProject({
    path: customPath,
    enableDefaultTargets: true,
  })

  t.true(existsSync(customPath))
  t.true(existsSync(join(customPath, 'package.json')))

  const pkgJson = JSON.parse(
    await readFile(join(customPath, 'package.json'), 'utf-8'),
  )
  t.is(pkgJson.name, 'my-project')
})

test('create a new project with custom path and name', async (t) => {
  const projectPath = join(t.context.tmpDir, 'custom-dir')

  await newProject({
    path: projectPath,
    name: 'custom-project-name',
    enableDefaultTargets: true,
  })

  t.true(existsSync(projectPath))

  const pkgJson = JSON.parse(
    await readFile(join(projectPath, 'package.json'), 'utf-8'),
  )
  t.is(pkgJson.name, 'custom-project-name')
  t.is(pkgJson.napi.binaryName, 'custom-project-name')
})

test('create a new project with custom path, name, and targets', async (t) => {
  const projectPath = join(t.context.tmpDir, 'full-custom')
  const customTargets = [
    'x86_64-unknown-linux-gnu',
    'x86_64-apple-darwin',
    'aarch64-apple-darwin',
    'wasm32-wasip1-threads',
    'x86_64-unknown-freebsd',
  ]

  await newProject({
    path: projectPath,
    name: '@custom/full-project',
    targets: customTargets,
    enableDefaultTargets: false,
    license: 'Apache-2.0',
    minNodeApiVersion: 6,
  })

  t.true(existsSync(projectPath))

  const pkgJson = JSON.parse(
    await readFile(join(projectPath, 'package.json'), 'utf-8'),
  )
  t.is(pkgJson.name, '@custom/full-project')
  t.is(pkgJson.napi.binaryName, 'full-project')
  t.is(pkgJson.license, 'Apache-2.0')
  t.true(pkgJson.engines.node.includes('>= 14.0.0'))
  t.is(pkgJson.browser, 'browser.js')
  t.true(pkgJson.files.includes('browser.js'))
  t.true(existsSync(join(projectPath, 'browser.js')))

  // Check that CI workflow only includes the specified targets
  const ciYaml = await readFile(
    join(projectPath, '.github', 'workflows', 'CI.yml'),
    'utf-8',
  )
  const yamlObject = yamlLoad(ciYaml) as any
  t.true(
    yamlObject.jobs.build.strategy.matrix.settings.some(
      (setting: any) => setting.target === 'x86_64-unknown-linux-gnu',
    ),
  )
  t.true(
    yamlObject.jobs.build.strategy.matrix.settings.some(
      (setting: any) => setting.target === 'x86_64-apple-darwin',
    ),
  )
  t.true(
    yamlObject.jobs.build.strategy.matrix.settings.some(
      (setting: any) => setting.target === 'aarch64-apple-darwin',
    ),
  )
  t.false(
    yamlObject.jobs.build.strategy.matrix.settings.some(
      (setting: any) => setting.target === 'x86_64-pc-windows-msvc',
    ),
  )
  t.true(
    yamlObject.jobs.build.strategy.matrix.settings.some(
      (setting: any) => setting.target === 'wasm32-wasip1-threads',
    ),
  )
  t.truthy(yamlObject.jobs['build-freebsd'])
  t.truthy(yamlObject.jobs['test-wasi'])
  t.falsy(
    yamlObject.jobs['test-macOS-windows-binding'].strategy.matrix.settings.some(
      (setting: any) => setting.target === 'x86_64-pc-windows-msvc',
    ),
  )
  t.truthy(
    yamlObject.jobs['test-macOS-windows-binding'].strategy.matrix.settings.some(
      (setting: any) => setting.target === 'aarch64-apple-darwin',
    ),
  )
})

test('non Windows and macOS targets should remove test-macOS-windows-binding job', async (t) => {
  const projectPath = join(t.context.tmpDir, 'no-windows-macos')
  const targets = [
    'x86_64-unknown-linux-gnu',
    'aarch64-unknown-linux-gnu',
    'wasm32-wasip1-threads',
    'x86_64-unknown-freebsd',
  ]

  await newProject({
    path: projectPath,
    targets,
    enableDefaultTargets: false,
  })

  t.true(existsSync(projectPath))

  const ciYaml = await readFile(
    join(projectPath, '.github', 'workflows', 'CI.yml'),
    'utf-8',
  )
  const yamlObject = yamlLoad(ciYaml) as any
  t.falsy(yamlObject.jobs['test-macOS-windows-binding'])
  t.falsy(yamlObject.jobs.publish.needs.includes('test-macOS-windows-binding'))
})

test('aarch64-apple-darwin should keep test-macOS-windows-binding job', async (t) => {
  const projectPath = join(t.context.tmpDir, 'apple-silicon-only')
  const targets = ['aarch64-apple-darwin']

  await newProject({
    path: projectPath,
    targets,
    enableDefaultTargets: false,
  })

  t.true(existsSync(projectPath))

  const ciYaml = await readFile(
    join(projectPath, '.github', 'workflows', 'CI.yml'),
    'utf-8',
  )
  const yamlObject = yamlLoad(ciYaml) as any
  t.truthy(yamlObject.jobs['test-macOS-windows-binding'])
  t.deepEqual(
    yamlObject.jobs['test-macOS-windows-binding'].strategy.matrix.settings.map(
      (setting: any) => setting.target,
    ),
    ['aarch64-apple-darwin'],
  )
  t.truthy(yamlObject.jobs.publish.needs.includes('test-macOS-windows-binding'))
})

test('should remove test-linux-binding job if no Linux targets are enabled', async (t) => {
  const projectPath = join(t.context.tmpDir, 'no-linux')
  const targets = ['x86_64-apple-darwin', 'aarch64-apple-darwin']

  await newProject({
    path: projectPath,
    targets,
    enableDefaultTargets: false,
  })

  t.true(existsSync(projectPath))

  const ciYaml = await readFile(
    join(projectPath, '.github', 'workflows', 'CI.yml'),
    'utf-8',
  )
  const yamlObject = yamlLoad(ciYaml) as any
  t.falsy(yamlObject.jobs['test-linux-binding'])
  t.falsy(yamlObject.jobs.publish.needs.includes('test-linux-binding'))
})

test('the pnpm template keeps its FreeBSD test only with the FreeBSD target', async (t) => {
  const withoutFreeBsd = await generateCi(t.context.tmpDir, 'no-freebsd', {
    packageManager: 'pnpm',
    enableDefaultTargets: true,
  })
  t.falsy(withoutFreeBsd.jobs['test-freebsd'])
  t.false(withoutFreeBsd.jobs.publish.needs.includes('test-freebsd'))

  const withFreeBsd = await generateCi(t.context.tmpDir, 'freebsd', {
    packageManager: 'pnpm',
    targets: ['x86_64-unknown-freebsd'],
  })
  t.truthy(withFreeBsd.jobs['test-freebsd'])
  t.true(withFreeBsd.jobs.publish.needs.includes('test-freebsd'))
})

test('targets that the template does not test leave no empty test matrix', async (t) => {
  const { jobs } = await generateCi(t.context.tmpDir, 'untested-targets', {
    targets: ['aarch64-linux-android', 'i686-pc-windows-msvc'],
  })
  for (const [name, job] of Object.entries<any>(jobs)) {
    for (const [key, values] of Object.entries(job.strategy?.matrix ?? {})) {
      t.notDeepEqual(values, [], `${name}: matrix.${key}`)
    }
  }
  // No test job is left to wait for, so publishing needs the build itself.
  t.deepEqual(jobs.publish.needs, ['lint', 'build'])
})

test('the Yarn template with only the FreeBSD target has no empty build job', async (t) => {
  const { jobs } = await generateCi(t.context.tmpDir, 'only-freebsd', {
    targets: ['x86_64-unknown-freebsd'],
  })
  t.falsy(jobs.build)
  t.truthy(jobs['build-freebsd'])
  t.deepEqual(jobs.publish.needs, ['lint', 'build-freebsd'])
})

for (const packageManager of ['yarn', 'pnpm'] as const) {
  test(`the CI builds targets that the ${packageManager} template lacks`, async (t) => {
    const build = `${packageManager} build --target`
    const aptInstall = 'sudo apt-get update && sudo apt-get install -y'
    const added = [
      {
        host: 'ubuntu-latest',
        target: 'aarch64-unknown-freebsd',
        build: `${build} aarch64-unknown-freebsd -x`,
      },
      {
        host: 'ubuntu-latest',
        target: 'armv7-unknown-linux-musleabihf',
        build: `${build} armv7-unknown-linux-musleabihf -x`,
      },
      {
        host: 'ubuntu-latest',
        target: 'powerpc64le-unknown-linux-gnu',
        build: `${build} powerpc64le-unknown-linux-gnu --use-napi-cross`,
      },
      {
        host: 'ubuntu-latest',
        target: 's390x-unknown-linux-gnu',
        build: `${build} s390x-unknown-linux-gnu --use-napi-cross`,
      },
      {
        host: 'ubuntu-latest',
        target: 'riscv64gc-unknown-linux-gnu',
        build: `${build} riscv64gc-unknown-linux-gnu`,
        setup: `${aptInstall} gcc-riscv64-linux-gnu`,
      },
      {
        host: 'ubuntu-latest',
        target: 'loongarch64-unknown-linux-gnu',
        build: `${build} loongarch64-unknown-linux-gnu`,
        setup: `${aptInstall} gcc-13-loongarch64-linux-gnu`,
      },
      {
        host: 'ubuntu-24.04',
        target: 'aarch64-unknown-linux-ohos',
        build: `${build} aarch64-unknown-linux-ohos`,
      },
      {
        host: 'ubuntu-24.04',
        target: 'x86_64-unknown-linux-ohos',
        build: `${build} x86_64-unknown-linux-ohos`,
      },
      {
        host: 'macos-latest',
        target: 'universal-apple-darwin',
        build: `${build} x86_64-apple-darwin && ${build} aarch64-apple-darwin && ${packageManager} napi universalize && rm *.darwin-x64.node *.darwin-arm64.node`,
      },
    ]

    const { jobs } = await generateCi(t.context.tmpDir, 'added-targets', {
      packageManager,
      targets: [
        'x86_64-unknown-linux-gnu',
        ...added.map(({ target }) => target),
      ],
    })
    const [templateEntry, ...addedEntries] = jobs.build.strategy.matrix.settings
    t.is(templateEntry.target, 'x86_64-unknown-linux-gnu')
    t.deepEqual(addedEntries, added)

    // The toolchain steps cover the added targets.
    const { steps } = jobs.build
    const findStep = (uses: string) =>
      steps.find((step: any) => step.uses?.startsWith(uses))
    t.true(findStep('mlugg/setup-zig@').if.includes("'freebsd'"))
    t.true(findStep('taiki-e/install-action@').if.includes("'freebsd'"))
    t.true(findStep('openharmony-rs/setup-ohos-sdk@').if.includes("'ohos'"))
    t.true(
      findStep('dtolnay/rust-toolchain@').with.targets.includes(
        "'x86_64-apple-darwin,aarch64-apple-darwin'",
      ),
    )

    // The template has no test for them.
    t.deepEqual(jobs['test-linux-binding'].strategy.matrix.target, [
      'x86_64-unknown-linux-gnu',
    ])
    t.falsy(jobs['test-macOS-windows-binding'])
  })
}

for (const packageManager of ['yarn', 'pnpm'] as const) {
  test(`the CLI of a ${packageManager} project signs OpenHarmony binaries`, async (t) => {
    const path = join(t.context.tmpDir, `ohos-${packageManager}`)
    await newProject({
      path,
      packageManager,
      targets: ['aarch64-unknown-linux-ohos'],
    })
    const { devDependencies } = JSON.parse(
      await readFile(join(path, 'package.json'), 'utf-8'),
    )
    t.true(
      subset(devDependencies['@napi-rs/cli'], '>=3.10.5', {
        includePrerelease: true,
      }),
    )
    if (packageManager === 'pnpm') {
      // The CLI in this template is new enough.
      t.true(existsSync(join(path, 'pnpm-lock.yaml')))
    }
  })
}

test('publishing waits for the build of targets that no job tests', async (t) => {
  const { jobs } = await generateCi(t.context.tmpDir, 'added-only', {
    targets: ['x86_64-unknown-freebsd', 'aarch64-unknown-linux-ohos'],
  })
  t.deepEqual(jobs.publish.needs, ['lint', 'build-freebsd', 'build'])
})

// Serial, because it replaces `console.error`.
test.serial(
  'every target has a CI build or is reported as missing one',
  async (t) => {
    const consoleError = console.error
    const warnings: string[] = []
    // Ignores other output: a host whose identity probes fail (ARM Windows
    // runners) also warns about the lock it skips.
    console.error = (...args) => {
      const line = args.join(' ')
      if (line.includes('The generated CI')) {
        warnings.push(line)
      }
    }
    try {
      await generateCi(t.context.tmpDir, 'default-targets', {
        enableDefaultTargets: true,
      })
      t.deepEqual(warnings, [])

      const { jobs } = await generateCi(t.context.tmpDir, 'all-targets', {
        enableAllTargets: true,
        enableDefaultTargets: false,
      })
      const unbuilt = ['x86_64-pc-windows-gnu', 'powerpc64le-unknown-freebsd']
      t.is(warnings.length, 1)
      t.true(warnings[0].includes(`has no build for ${unbuilt.join(', ')}.`))
      t.truthy(jobs['build-freebsd'])
      t.deepEqual(
        [
          ...jobs.build.strategy.matrix.settings.map(
            (setting: any) => setting.target,
          ),
          'x86_64-unknown-freebsd',
          ...unbuilt,
        ].sort(),
        [...NEW_PROJECT_TARGETS].sort(),
      )
    } finally {
      console.error = consoleError
    }
  },
)

test('only targets without a CI build leave no build job', async (t) => {
  const { jobs } = await generateCi(t.context.tmpDir, 'no-ci-build', {
    targets: ['x86_64-pc-windows-gnu', 'powerpc64le-unknown-freebsd'],
  })
  t.deepEqual(Object.keys(jobs), ['lint', 'publish'])
  t.deepEqual(jobs.publish.needs, ['lint'])
})

test('should fail when no path is provided', async (t) => {
  await t.throwsAsync(
    async () => {
      await newProject({
        enableDefaultTargets: true,
      })
    },
    { message: /Please provide the path as the argument/ },
  )
})

test('should fail when path already exists and is not empty', async (t) => {
  const projectPath = join(t.context.tmpDir, 'existing-project')

  // Create directory with a file
  await rm(projectPath, { recursive: true, force: true }).catch(() => {})
  const { mkdirSync, writeFileSync } = await import('node:fs')
  mkdirSync(projectPath, { recursive: true })
  writeFileSync(join(projectPath, 'existing-file.txt'), 'content')

  await t.throwsAsync(
    async () => {
      await newProject({
        path: projectPath,
        enableDefaultTargets: true,
      })
    },
    { message: /already exists and it's not empty/ },
  )
})

test('should fail when path is a file', async (t) => {
  const filePath = join(t.context.tmpDir, 'file.txt')

  // Create a file
  const { writeFileSync } = await import('node:fs')
  const { mkdirSync } = await import('node:fs')
  mkdirSync(t.context.tmpDir, { recursive: true })
  writeFileSync(filePath, 'content')

  await t.throwsAsync(
    async () => {
      await newProject({
        path: filePath,
        enableDefaultTargets: true,
      })
    },
    { message: /already exists and it's not a directory/ },
  )
})

test('should fail when git is unavailable', async (t) => {
  const projectPath = join(t.context.tmpDir, 'missing-git')
  const moduleUrl = pathToFileURL(join(process.cwd(), 'src/api/new.ts')).href

  const result = await new Promise<{
    code: number | null
    stderr: string
  }>((resolve) => {
    execFile(
      process.execPath,
      [
        '--import',
        '@oxc-node/core/register',
        '--input-type=module',
        '-e',
        `const { newProject } = await import(${JSON.stringify(moduleUrl)}); await newProject({ path: ${JSON.stringify(projectPath)}, enableDefaultTargets: true });`,
      ],
      {
        cwd: process.cwd(),
        env: {
          ...process.env,
          PATH: '',
        },
      },
      (error, _stdout, stderr) => {
        resolve({
          code:
            error && 'code' in error && typeof error.code === 'number'
              ? error.code
              : 0,
          stderr,
        })
      },
    )
  })

  t.not(result.code, 0)
  t.regex(
    result.stderr,
    /Git is not installed or not available in PATH\. Please install Git to continue\./,
  )
})

test('dry run should not create any files', async (t) => {
  const projectPath = join(t.context.tmpDir, 'dry-run-project')

  await newProject({
    path: projectPath,
    name: 'dry-run-test',
    enableDefaultTargets: true,
    dryRun: true,
  })

  t.false(existsSync(projectPath))
})

test('create project without GitHub Actions', async (t) => {
  const projectPath = join(t.context.tmpDir, 'no-github-actions')

  await newProject({
    path: projectPath,
    enableDefaultTargets: true,
    enableGithubActions: false,
  })

  t.true(existsSync(projectPath))
  t.true(existsSync(join(projectPath, 'package.json')))
  t.false(existsSync(join(projectPath, '.github')))
})

test('create project without type-def', async (t) => {
  const projectPath = join(t.context.tmpDir, 'no-type-def')

  await newProject({
    path: projectPath,
    enableDefaultTargets: true,
    enableTypeDef: false,
  })

  const cargoToml = await readFile(join(projectPath, 'Cargo.toml'), 'utf-8')
  const cargoTomlData = parseToml(cargoToml) as any
  t.is(cargoTomlData.dependencies['napi-derive']['default-features'], false)
  t.false(
    cargoTomlData.dependencies['napi-derive'].features.includes('type-def'),
  )
})

test('create a new project with pnpm package manager', async (t) => {
  const projectPath = join(t.context.tmpDir, 'pnpm-project')

  await newProject({
    path: projectPath,
    name: 'pnpm-test-project',
    packageManager: 'pnpm',
    enableDefaultTargets: true,
  })

  t.true(existsSync(projectPath))
  t.true(existsSync(join(projectPath, 'package.json')))
  t.true(existsSync(join(projectPath, 'Cargo.toml')))

  // Check package.json
  const pkgJson = JSON.parse(
    await readFile(join(projectPath, 'package.json'), 'utf-8'),
  )
  t.is(pkgJson.name, 'pnpm-test-project')
  t.is(pkgJson.napi.binaryName, 'pnpm-test-project')

  // Verify that the Cargo.toml has the correct sanitized name
  const cargoToml = await readFile(join(projectPath, 'Cargo.toml'), 'utf-8')
  t.true(cargoToml.includes('name = "pnpm_test_project"'))
})

test('create a new project with pnpm and custom path/name combination', async (t) => {
  const projectPath = join(t.context.tmpDir, 'deep', 'nested', 'pnpm-dir')

  await newProject({
    path: projectPath,
    name: '@scoped/pnpm-custom-name',
    packageManager: 'pnpm',
    enableDefaultTargets: true,
    license: 'Apache-2.0',
  })

  t.true(existsSync(projectPath))
  t.true(existsSync(join(projectPath, 'package.json')))
  t.true(existsSync(join(projectPath, 'Cargo.toml')))

  // Check package.json
  const pkgJson = JSON.parse(
    await readFile(join(projectPath, 'package.json'), 'utf-8'),
  )
  t.is(pkgJson.name, '@scoped/pnpm-custom-name')
  t.is(pkgJson.napi.binaryName, 'pnpm-custom-name')
  t.is(pkgJson.license, 'Apache-2.0')

  // Check Cargo.toml has sanitized name
  const cargoToml = await readFile(join(projectPath, 'Cargo.toml'), 'utf-8')
  t.true(cargoToml.includes('name = "pnpm_custom_name"'))
})

test('should fail when no targets are enabled', async (t) => {
  const projectPath = join(t.context.tmpDir, 'no-targets')

  await t.throwsAsync(
    async () => {
      await newProject({
        path: projectPath,
        enableDefaultTargets: false,
        enableAllTargets: false,
        targets: [],
      })
    },
    { message: /At least one target must be enabled/ },
  )
})

test('generated WASI binding pattern matches every generated artifact name', (t) => {
  // Mirrors the artifact names produced for the threaded (`wasi`) and
  // non-threaded (`wasip1`) loader suffixes, including the `.d.cts` loader
  // typings emitted alongside `.cjs` entries.
  const generated = [
    'binary.wasi.cjs',
    'binary.wasi.d.cts',
    'binary.wasi-browser.js',
    'wasi-worker.mjs',
    'wasi-worker-browser.mjs',
    'binary.wasip1.cjs',
    'binary.wasip1.d.cts',
    'binary.wasip1-browser.js',
    'binary.wasip1-deferred.js',
    'binary.wasip1-deferred.d.ts',
  ]
  for (const file of generated) {
    t.true(GENERATED_WASI_BINDING.test(file), `should match ${file}`)
    t.true(
      GENERATED_WASI_BINDING.test(`${file} linguist-detectable=false`),
      `should match the .gitattributes line for ${file}`,
    )
  }

  const notGenerated = [
    'index.js',
    'index.d.ts',
    'browser.js',
    'binary.wasm32-wasi.wasm.d.mts',
    'binary.node',
  ]
  for (const file of notGenerated) {
    t.false(GENERATED_WASI_BINDING.test(file), `should not match ${file}`)
  }
})

import { existsSync, mkdtempSync } from 'node:fs'
import { mkdir, readFile, rm, writeFile } from 'node:fs/promises'
import { createRequire } from 'node:module'
import { tmpdir } from 'node:os'
import { dirname, join } from 'node:path'

import test from 'ava'

import {
  collectRootPackagePathReferences,
  parseNpmPackFiles,
  prePublish,
  resolveRootOptionalDependencies,
  resolveRootPublisher,
  rootPublisherRewritesRootExports,
  sniffRewritingPublisherFromUserAgent,
  validateReleasePackageContents,
  validateRootFacadePacklist,
} from '../pre-publish.js'
import { parseTriple } from '../../utils/index.js'

const PACKAGE_NAME = '@scope/pkg'
const VERSION = '1.2.3'

const NATIVE_TARGETS = ['aarch64-apple-darwin', 'x86_64-unknown-linux-gnu'].map(
  parseTriple,
)
const WASI_TARGET = parseTriple('wasm32-wasip1-threads')

const NATIVE_ENTRIES = {
  [`${PACKAGE_NAME}-darwin-arm64`]: VERSION,
  [`${PACKAGE_NAME}-linux-x64-gnu`]: VERSION,
}

function resolve(
  targets: Parameters<typeof resolveRootOptionalDependencies>[0]['targets'],
  overrides: Partial<
    Parameters<typeof resolveRootOptionalDependencies>[0]
  > = {},
) {
  return resolveRootOptionalDependencies({
    existing: undefined,
    managedPackageNames: [PACKAGE_NAME],
    packageName: PACKAGE_NAME,
    targets,
    version: VERSION,
    ...overrides,
  })
}

test('declares the WASI package alongside native targets', (t) => {
  // The WASI package carries cpu: ["wasm32"] in this case, so package managers
  // skip it on ordinary hosts and install it only with --cpu=wasm32.
  t.deepEqual(resolve([...NATIVE_TARGETS, WASI_TARGET]), {
    ...NATIVE_ENTRIES,
    [`${PACKAGE_NAME}-wasm32-wasi`]: VERSION,
  })
})

test('wasm.optionalDependency=false omits the WASI package', (t) => {
  t.deepEqual(
    resolve([...NATIVE_TARGETS, WASI_TARGET], {
      wasm: { optionalDependency: false },
    }),
    NATIVE_ENTRIES,
  )
  t.deepEqual(
    resolve([WASI_TARGET], { wasm: { optionalDependency: false } }),
    {},
  )
})

test('preserves unmanaged optionalDependencies', (t) => {
  t.deepEqual(
    resolve([...NATIVE_TARGETS, WASI_TARGET], {
      existing: { 'unrelated-package': '^1.0.0' },
    }),
    {
      'unrelated-package': '^1.0.0',
      ...NATIVE_ENTRIES,
      [`${PACKAGE_NAME}-wasm32-wasi`]: VERSION,
    },
  )
})

const NPM_PACK_FILES = [
  { path: './package.json' },
  { path: 'dist\\index.js' },
  { path: 42 },
]

test('parses npm 11 pack JSON output', (t) => {
  t.deepEqual(
    [...parseNpmPackFiles(JSON.stringify([{ files: NPM_PACK_FILES }]))],
    ['package.json', 'dist/index.js'],
  )
})

test('parses npm 12 pack JSON output', (t) => {
  t.deepEqual(
    [
      ...parseNpmPackFiles(
        JSON.stringify({
          [PACKAGE_NAME]: { files: NPM_PACK_FILES },
        }),
      ),
    ],
    ['package.json', 'dist/index.js'],
  )
})

test('rejects an unexpected npm pack JSON result', (t) => {
  t.throws(() => parseNpmPackFiles(JSON.stringify({ files: [] })), {
    message: 'npm pack returned an unexpected JSON result',
  })
})

// pnpm and yarn berry wholesale-replace `exports` with `publishConfig.exports`
// in the published manifest, so under those publishers the root facade
// validation must target the effective map: local-only conditions like
// `dev: ./src/*.ts` never reach the registry and must not fail the packlist
// check. npm and Yarn Classic keep the raw `exports` untouched (publishConfig
// is publish-time configuration only), so both maps must stay valid there.
//
// `prePublish` does not publish the root package, so the publisher is declared
// explicitly (`--root-publisher` / `napi.rootPublisher`). `npm_config_user_agent`
// names the process that invoked this command, which may differ from the root
// publisher, so it never selects a branch — it only enriches the failure.
const PNPM_USER_AGENT = 'pnpm/11.9.0 npm/? node/v24.19.0 darwin arm64'
const YARN_USER_AGENT = 'yarn/4.6.0 npm/? node/v24.19.0 darwin arm64'
const YARN_CLASSIC_USER_AGENT = 'yarn/1.22.22 npm/? node/v24.19.0 darwin arm64'
const NPM_USER_AGENT = 'npm/11.6.2 node/v24.19.0 darwin arm64 workspaces/false'
// A truncated version token must not be read as a major version: an agent we
// cannot parse names no package manager at all.
const MALFORMED_YARN_USER_AGENT = 'yarn/2garbage npm/? node/v24.19.0'
const MALFORMED_PNPM_USER_AGENT = 'pnpm/2garbage npm/? node/v24.19.0'
const PNPM_HINT =
  ' This ran under pnpm, which replaces "exports" with "publishConfig.exports" when it packs: if pnpm also publishes the root package, set napi.rootPublisher to "pnpm" (or pass --root-publisher pnpm) to validate the publish-effective export map instead.'

function withNpmUserAgent<T>(agent: string | undefined, fn: () => T): T {
  const previous = process.env.npm_config_user_agent
  if (agent === undefined) {
    delete process.env.npm_config_user_agent
  } else {
    process.env.npm_config_user_agent = agent
  }
  try {
    return fn()
  } finally {
    if (previous === undefined) {
      delete process.env.npm_config_user_agent
    } else {
      process.env.npm_config_user_agent = previous
    }
  }
}

const EFFECTIVE_EXPORTS_MANIFEST = {
  name: PACKAGE_NAME,
  version: VERSION,
  main: './dist/index.cjs',
  types: './dist/index.d.ts',
  files: ['dist'],
  exports: {
    '.': {
      dev: './src/index.ts',
      types: './dist/index.d.ts',
      default: './dist/index.cjs',
    },
    './helper': {
      dev: './src/helper.ts',
      default: './dist/helper.cjs',
    },
  },
  publishConfig: {
    exports: {
      '.': {
        types: './dist/index.d.ts',
        default: './dist/index.cjs',
      },
      './helper': './dist/helper.cjs',
    },
  },
}

async function createStagedRoot(
  manifest: Record<string, unknown>,
  stagedFiles: string[],
) {
  const rootDir = mkdtempSync(join(tmpdir(), 'napi-pre-publish-spec-'))
  await writeFile(join(rootDir, 'package.json'), JSON.stringify(manifest))
  for (const file of stagedFiles) {
    await mkdir(join(rootDir, dirname(file)), { recursive: true })
    await writeFile(join(rootDir, file), '// content\n')
  }
  return rootDir
}

test('only declared pnpm and yarn publishers rewrite the root exports', (t) => {
  t.true(rootPublisherRewritesRootExports('pnpm'))
  t.true(rootPublisherRewritesRootExports('yarn'))
  t.false(rootPublisherRewritesRootExports('npm'))
  t.false(rootPublisherRewritesRootExports('yarn-classic'))
  t.false(rootPublisherRewritesRootExports(undefined))
})

test('resolves the root publisher from the CLI option over the config field', (t) => {
  t.is(resolveRootPublisher(undefined, undefined), undefined)
  t.is(resolveRootPublisher(undefined, 'pnpm'), 'pnpm')
  t.is(resolveRootPublisher('npm', 'pnpm'), 'npm')
  t.is(resolveRootPublisher('yarn-classic', undefined), 'yarn-classic')
  t.throws(() => resolveRootPublisher('pnpm@10', undefined), {
    message:
      'Unknown --root-publisher value "pnpm@10". Expected one of: npm, pnpm, yarn, yarn-classic.',
  })
  t.throws(() => resolveRootPublisher(undefined, 'berry'), {
    message:
      'Unknown napi.rootPublisher value "berry". Expected one of: npm, pnpm, yarn, yarn-classic.',
  })
})

test('sniffs rewriting package managers from the user agent', (t) => {
  t.is(sniffRewritingPublisherFromUserAgent(PNPM_USER_AGENT), 'pnpm')
  t.is(sniffRewritingPublisherFromUserAgent(YARN_USER_AGENT), 'yarn')
  t.is(
    sniffRewritingPublisherFromUserAgent('yarn/2.4.3 npm/? node/v24.19.0'),
    'yarn',
  )
  t.is(sniffRewritingPublisherFromUserAgent(YARN_CLASSIC_USER_AGENT), undefined)
  t.is(
    sniffRewritingPublisherFromUserAgent('yarn/ npm/? node/v24.19.0'),
    undefined,
  )
  t.is(sniffRewritingPublisherFromUserAgent(NPM_USER_AGENT), undefined)
  t.is(
    sniffRewritingPublisherFromUserAgent('bun/1.2.0 node/v24.19.0'),
    undefined,
  )
  // An explicit `undefined` argument falls back to the ambient environment,
  // so pin the environment to "absent" for the no-agent case.
  withNpmUserAgent(undefined, () => {
    t.is(sniffRewritingPublisherFromUserAgent(), undefined)
  })
})

test('requires a complete version token to sniff a rewriting publisher', (t) => {
  // `yarn/2garbage` is not yarn 2 and `pnpm/x` is not pnpm: matching only the
  // numeric prefix (or the bare name) would name the wrong manager in the hint.
  t.is(
    sniffRewritingPublisherFromUserAgent(MALFORMED_YARN_USER_AGENT),
    undefined,
  )
  t.is(sniffRewritingPublisherFromUserAgent('yarn/2garbage'), undefined)
  t.is(sniffRewritingPublisherFromUserAgent('yarn/4.6.0.1 npm/?'), undefined)
  t.is(
    sniffRewritingPublisherFromUserAgent(MALFORMED_PNPM_USER_AGENT),
    undefined,
  )
  t.is(
    sniffRewritingPublisherFromUserAgent('pnpm/x npm/? node/v24.19.0'),
    undefined,
  )
  t.is(sniffRewritingPublisherFromUserAgent('pnpm/'), undefined)
  // Well-formed prerelease and build metadata tails still parse.
  t.is(
    sniffRewritingPublisherFromUserAgent('yarn/4.10.0-git.20250101 npm/?'),
    'yarn',
  )
  t.is(
    sniffRewritingPublisherFromUserAgent('pnpm/10.15.1+sha512.ab npm/?'),
    'pnpm',
  )
})

test('collects publishConfig.exports only for a declared rewriting publisher', (t) => {
  const effectiveOnly = ['dist/helper.cjs', 'dist/index.cjs', 'dist/index.d.ts']
  for (const rootPublisher of ['pnpm', 'yarn'] as const) {
    t.deepEqual(
      collectRootPackagePathReferences(
        EFFECTIVE_EXPORTS_MANIFEST,
        rootPublisher,
      ).sort(),
      effectiveOnly,
    )
  }
})

test('collects the union of exports and publishConfig.exports for every other publisher', (t) => {
  const union = [
    'dist/helper.cjs',
    'dist/index.cjs',
    'dist/index.d.ts',
    'src/helper.ts',
    'src/index.ts',
  ]
  for (const rootPublisher of ['npm', 'yarn-classic', undefined] as const) {
    t.deepEqual(
      collectRootPackagePathReferences(
        EFFECTIVE_EXPORTS_MANIFEST,
        rootPublisher,
      ).sort(),
      union,
    )
  }
})

test('never lets the ambient user agent widen or narrow the validated map', (t) => {
  const union = [
    'dist/helper.cjs',
    'dist/index.cjs',
    'dist/index.d.ts',
    'src/helper.ts',
    'src/index.ts',
  ]
  const effectiveOnly = ['dist/helper.cjs', 'dist/index.cjs', 'dist/index.d.ts']
  for (const agent of [
    PNPM_USER_AGENT,
    YARN_USER_AGENT,
    NPM_USER_AGENT,
    YARN_CLASSIC_USER_AGENT,
    MALFORMED_YARN_USER_AGENT,
    MALFORMED_PNPM_USER_AGENT,
    undefined,
  ]) {
    withNpmUserAgent(agent, () => {
      // No declared publisher: always the conservative union, even under pnpm.
      t.deepEqual(
        collectRootPackagePathReferences(EFFECTIVE_EXPORTS_MANIFEST).sort(),
        union,
      )
      // A declared publisher wins over whatever the agent claims.
      t.deepEqual(
        collectRootPackagePathReferences(
          EFFECTIVE_EXPORTS_MANIFEST,
          'npm',
        ).sort(),
        union,
      )
      t.deepEqual(
        collectRootPackagePathReferences(
          EFFECTIVE_EXPORTS_MANIFEST,
          'pnpm',
        ).sort(),
        effectiveOnly,
      )
    })
  }
})

test('falls back to raw exports without publishConfig.exports', (t) => {
  const manifest = {
    ...EFFECTIVE_EXPORTS_MANIFEST,
    publishConfig: { access: 'public' },
  }
  const rawRefs = [
    'dist/helper.cjs',
    'dist/index.cjs',
    'dist/index.d.ts',
    'src/helper.ts',
    'src/index.ts',
  ]
  for (const rootPublisher of ['pnpm', 'npm', undefined] as const) {
    t.deepEqual(
      collectRootPackagePathReferences(manifest, rootPublisher).sort(),
      rawRefs,
    )
  }
})

test('accepts dev-only export conditions replaced by publishConfig.exports under a declared pnpm publisher', async (t) => {
  // The raw `exports` references src/*.ts files that are neither on disk nor
  // in the packlist; under a rewriting publisher only the publish-effective
  // references must survive pack.
  const rootDir = await createStagedRoot(EFFECTIVE_EXPORTS_MANIFEST, [
    'dist/index.cjs',
    'dist/index.d.ts',
    'dist/helper.cjs',
  ])
  t.teardown(() => rm(rootDir, { recursive: true, force: true }))

  t.notThrows(() =>
    validateRootFacadePacklist(
      rootDir,
      collectRootPackagePathReferences(EFFECTIVE_EXPORTS_MANIFEST, 'pnpm'),
      'pnpm',
    ),
  )
})

test('rejects dev-only raw export references when no root publisher is declared', async (t) => {
  // Nobody declared a rewriting publisher, so the raw `exports` may ship: the
  // dev sources exist on disk but `files: ['dist']` keeps them out of the
  // packlist. Running under npm adds no hint.
  const rootDir = await createStagedRoot(EFFECTIVE_EXPORTS_MANIFEST, [
    'dist/index.cjs',
    'dist/index.d.ts',
    'dist/helper.cjs',
    'src/index.ts',
    'src/helper.ts',
  ])
  t.teardown(() => rm(rootDir, { recursive: true, force: true }))

  for (const agent of [NPM_USER_AGENT, YARN_CLASSIC_USER_AGENT, undefined]) {
    t.throws(
      () =>
        withNpmUserAgent(agent, () =>
          validateRootFacadePacklist(
            rootDir,
            collectRootPackagePathReferences(EFFECTIVE_EXPORTS_MANIFEST),
          ),
        ),
      {
        message:
          'The threadless WASI root package references paths omitted by npm pack: src/index.ts, src/helper.ts. Add them to package.json "files" or remove the matching .npmignore rules.',
      },
    )
  }
  // Declaring npm explicitly keeps the same failure, still without a hint.
  t.throws(
    () =>
      withNpmUserAgent(PNPM_USER_AGENT, () =>
        validateRootFacadePacklist(
          rootDir,
          collectRootPackagePathReferences(EFFECTIVE_EXPORTS_MANIFEST, 'npm'),
          'npm',
        ),
      ),
    {
      message:
        'The threadless WASI root package references paths omitted by npm pack: src/index.ts, src/helper.ts. Add them to package.json "files" or remove the matching .npmignore rules.',
    },
  )
})

test('points an undeclared publisher at the option when a rewriting manager is running', async (t) => {
  // The union branch failed while pnpm invoked us: pnpm may well be the root
  // publisher, so name the option instead of leaving the user to guess.
  const rootDir = await createStagedRoot(EFFECTIVE_EXPORTS_MANIFEST, [
    'dist/index.cjs',
    'dist/index.d.ts',
    'dist/helper.cjs',
    'src/index.ts',
    'src/helper.ts',
  ])
  t.teardown(() => rm(rootDir, { recursive: true, force: true }))

  t.throws(
    () =>
      withNpmUserAgent(PNPM_USER_AGENT, () =>
        validateRootFacadePacklist(
          rootDir,
          collectRootPackagePathReferences(EFFECTIVE_EXPORTS_MANIFEST),
        ),
      ),
    {
      message: `The threadless WASI root package references paths omitted by npm pack: src/index.ts, src/helper.ts. Add them to package.json "files" or remove the matching .npmignore rules.${PNPM_HINT}`,
    },
  )
  // Yarn berry gets its own name; a malformed agent gets no hint at all.
  const yarnError = t.throws(() =>
    withNpmUserAgent(YARN_USER_AGENT, () =>
      validateRootFacadePacklist(
        rootDir,
        collectRootPackagePathReferences(EFFECTIVE_EXPORTS_MANIFEST),
      ),
    ),
  )
  t.true(yarnError!.message.includes('set napi.rootPublisher to "yarn"'))
  const malformedError = t.throws(() =>
    withNpmUserAgent(MALFORMED_PNPM_USER_AGENT, () =>
      validateRootFacadePacklist(
        rootDir,
        collectRootPackagePathReferences(EFFECTIVE_EXPORTS_MANIFEST),
      ),
    ),
  )
  t.false(malformedError!.message.includes('napi.rootPublisher'))
})

test('still rejects publishConfig.exports references omitted by npm pack', async (t) => {
  const manifest = {
    ...EFFECTIVE_EXPORTS_MANIFEST,
    // Restrict the packlist so dist/helper.cjs exists on disk but is not
    // packed: the effective exports validation must keep failing under both
    // publisher kinds.
    files: ['dist/index.cjs', 'dist/index.d.ts'],
  }
  const rootDir = await createStagedRoot(manifest, [
    'dist/index.cjs',
    'dist/index.d.ts',
    'dist/helper.cjs',
    'src/index.ts',
    'src/helper.ts',
  ])
  t.teardown(() => rm(rootDir, { recursive: true, force: true }))

  t.throws(
    () =>
      withNpmUserAgent(PNPM_USER_AGENT, () =>
        validateRootFacadePacklist(
          rootDir,
          collectRootPackagePathReferences(manifest, 'pnpm'),
          'pnpm',
        ),
      ),
    {
      message:
        'The threadless WASI root package references paths omitted by npm pack: dist/helper.cjs. Add them to package.json "files" or remove the matching .npmignore rules.',
    },
  )
  for (const rootPublisher of ['npm', 'yarn-classic'] as const) {
    t.throws(
      () =>
        validateRootFacadePacklist(
          rootDir,
          collectRootPackagePathReferences(manifest, rootPublisher),
          rootPublisher,
        ),
      {
        message:
          'The threadless WASI root package references paths omitted by npm pack: src/index.ts, src/helper.ts, dist/helper.cjs. Add them to package.json "files" or remove the matching .npmignore rules.',
      },
    )
  }
})

// The generated WASI loaders only reach `@napi-rs/async-runtime` when
// `napi.wasm.asyncRuntime` is on, and `create-npm-dirs` only declares it in the
// same case. A project that flips the flag without rerunning `create-npm-dirs`
// therefore publishes a loader importing a package its own manifest never
// declares, which `npm install` never fetches: the addon then fails at load on
// every consumer. `pre-publish` has to catch that pair before it ships.
const requireFromSpec = createRequire(import.meta.url)
const EMNAPI_VERSION = requireFromSpec('emnapi/package.json').version as string
const BINARY_NAME = 'pkg'
const WASI_PLATFORM_ARCH_ABI = 'wasm32-wasi'
const ASYNC_RUNTIME_PACKAGE = '@napi-rs/async-runtime'

interface WasiReleasePackageOptions {
  loadersImportAsyncRuntime: boolean
  declareAsyncRuntime: boolean
}

async function createWasiReleasePackage({
  loadersImportAsyncRuntime,
  declareAsyncRuntime,
}: WasiReleasePackageOptions) {
  const rootDir = mkdtempSync(join(tmpdir(), 'napi-wasi-release-spec-'))
  const pkgDir = join(rootDir, 'npm', 'wasm32-wasi')
  await mkdir(pkgDir, { recursive: true })

  const artifact = `${BINARY_NAME}.${WASI_PLATFORM_ARCH_ABI}.wasm`
  const main = `${BINARY_NAME}.wasi.cjs`
  const types = `${BINARY_NAME}.wasi.d.cts`
  const browser = `${BINARY_NAME}.wasi-browser.js`
  const files = [
    artifact,
    main,
    types,
    browser,
    'wasi-worker.mjs',
    'wasi-worker-browser.mjs',
  ]

  const cjsLoader = `const { instantiateNapiModuleSync } = require('@napi-rs/wasm-runtime')
${
  loadersImportAsyncRuntime
    ? `const {
  installCurrentThreadHosts: __installCurrentThreadHosts,
} = require('${ASYNC_RUNTIME_PACKAGE}')
`
    : ''
}module.exports = { instantiateNapiModuleSync }
`
  const browserLoader = `import { instantiateNapiModule } from '@napi-rs/wasm-runtime'
${
  loadersImportAsyncRuntime
    ? `import { installCurrentThreadHosts as __installCurrentThreadHosts } from '${ASYNC_RUNTIME_PACKAGE}'
`
    : ''
}export default instantiateNapiModule
`

  await writeFile(join(pkgDir, artifact), '\0asm')
  await writeFile(join(pkgDir, main), cjsLoader)
  await writeFile(join(pkgDir, types), 'export declare function noop(): void\n')
  await writeFile(join(pkgDir, browser), browserLoader)
  await writeFile(join(pkgDir, 'wasi-worker.mjs'), '// worker\n')
  await writeFile(join(pkgDir, 'wasi-worker-browser.mjs'), '// worker\n')

  await writeFile(
    join(pkgDir, 'package.json'),
    JSON.stringify({
      name: `${PACKAGE_NAME}-${WASI_PLATFORM_ARCH_ABI}`,
      version: VERSION,
      type: 'module',
      main,
      types,
      browser,
      files,
      dependencies: {
        '@napi-rs/wasm-runtime': '^1.0.0',
        '@emnapi/core': EMNAPI_VERSION,
        '@emnapi/runtime': EMNAPI_VERSION,
        ...(declareAsyncRuntime ? { [ASYNC_RUNTIME_PACKAGE]: '^0.1.0' } : {}),
      },
    }),
  )

  return { rootDir, pkgDir }
}

function validateWasiReleasePackage(pkgDir: string, rootDir: string) {
  return validateReleasePackageContents({
    pkgDir,
    rootDir,
    packageName: PACKAGE_NAME,
    binaryName: BINARY_NAME,
    target: WASI_TARGET,
    requireDirectBufferDependency: false,
  })
}

test('rejects a WASI release package whose loaders import @napi-rs/async-runtime without declaring it', async (t) => {
  const { rootDir, pkgDir } = await createWasiReleasePackage({
    loadersImportAsyncRuntime: true,
    declareAsyncRuntime: false,
  })
  t.teardown(() => rm(rootDir, { recursive: true, force: true }))

  await t.throwsAsync(() => validateWasiReleasePackage(pkgDir, rootDir), {
    message: `Release package ${PACKAGE_NAME}-${WASI_PLATFORM_ARCH_ABI} must declare dependency ${ASYNC_RUNTIME_PACKAGE}`,
  })
})

test('accepts a WASI release package that declares the @napi-rs/async-runtime its loaders import', async (t) => {
  const { rootDir, pkgDir } = await createWasiReleasePackage({
    loadersImportAsyncRuntime: true,
    declareAsyncRuntime: true,
  })
  t.teardown(() => rm(rootDir, { recursive: true, force: true }))

  await t.notThrowsAsync(() => validateWasiReleasePackage(pkgDir, rootDir))
})

test('rejects a declared @napi-rs/async-runtime that no WASI loader imports', async (t) => {
  // Mirrors the `buffer` precedent: the dependency is required when a loader
  // imports it and forbidden when none does, so a flavor never carries an
  // install every consumer pays for and nothing loads.
  const { rootDir, pkgDir } = await createWasiReleasePackage({
    loadersImportAsyncRuntime: false,
    declareAsyncRuntime: true,
  })
  t.teardown(() => rm(rootDir, { recursive: true, force: true }))

  await t.throwsAsync(() => validateWasiReleasePackage(pkgDir, rootDir), {
    message: `Release package ${PACKAGE_NAME}-${WASI_PLATFORM_ARCH_ABI} must omit ${ASYNC_RUNTIME_PACKAGE} when its loaders do not import it`,
  })
})

test('rejects an invalid @napi-rs/async-runtime range', async (t) => {
  const { rootDir, pkgDir } = await createWasiReleasePackage({
    loadersImportAsyncRuntime: true,
    declareAsyncRuntime: true,
  })
  t.teardown(() => rm(rootDir, { recursive: true, force: true }))
  const packageJsonPath = join(pkgDir, 'package.json')
  const packageJson = JSON.parse(await readFile(packageJsonPath, 'utf8'))
  packageJson.dependencies[ASYNC_RUNTIME_PACKAGE] = 'not a range'
  await writeFile(packageJsonPath, JSON.stringify(packageJson))

  await t.throwsAsync(() => validateWasiReleasePackage(pkgDir, rootDir), {
    message: `Release package ${PACKAGE_NAME}-${WASI_PLATFORM_ARCH_ABI} has invalid ${ASYNC_RUNTIME_PACKAGE} dependency not a range`,
  })
})

test('rejects a WASI release package with a host cpu', async (t) => {
  const { rootDir, pkgDir } = await createWasiReleasePackage({
    loadersImportAsyncRuntime: false,
    declareAsyncRuntime: false,
  })
  t.teardown(() => rm(rootDir, { recursive: true, force: true }))
  const packageJsonPath = join(pkgDir, 'package.json')
  const packageJson = JSON.parse(await readFile(packageJsonPath, 'utf8'))
  packageJson.cpu = ['x64']
  await writeFile(packageJsonPath, JSON.stringify(packageJson))

  await t.throwsAsync(() => validateWasiReleasePackage(pkgDir, rootDir), {
    message: `Release package ${PACKAGE_NAME}-${WASI_PLATFORM_ARCH_ABI} must declare cpu ["wasm32"] or omit cpu`,
  })
})

async function prePublishWithStaleWasiCpu(
  targets: string[],
  staleCpu: string[] | undefined,
  wasm?: { cpu?: boolean },
) {
  const { rootDir, pkgDir } = await createWasiReleasePackage({
    loadersImportAsyncRuntime: false,
    declareAsyncRuntime: false,
  })
  const wasiPackageJsonPath = join(pkgDir, 'package.json')
  const wasiPackageJson = JSON.parse(
    await readFile(wasiPackageJsonPath, 'utf8'),
  )
  if (staleCpu) {
    wasiPackageJson.cpu = staleCpu
  }
  await writeFile(wasiPackageJsonPath, JSON.stringify(wasiPackageJson))

  if (targets.includes('x86_64-unknown-linux-gnu')) {
    const nativeDir = join(rootDir, 'npm', 'linux-x64-gnu')
    const nativeArtifact = `${BINARY_NAME}.linux-x64-gnu.node`
    await mkdir(nativeDir, { recursive: true })
    await writeFile(join(nativeDir, nativeArtifact), '')
    await writeFile(
      join(nativeDir, 'package.json'),
      JSON.stringify({
        name: `${PACKAGE_NAME}-linux-x64-gnu`,
        version: VERSION,
        cpu: ['x64'],
        main: nativeArtifact,
        files: [nativeArtifact],
        os: ['linux'],
        libc: ['glibc'],
      }),
    )
  }
  await writeFile(
    join(rootDir, 'package.json'),
    JSON.stringify({
      name: PACKAGE_NAME,
      version: VERSION,
      napi: { binaryName: BINARY_NAME, targets, wasm },
    }),
  )

  await prePublish({
    cwd: rootDir,
    ghRelease: false,
    skipOptionalPublish: true,
  })

  return {
    rootDir,
    wasiPackageJson: JSON.parse(await readFile(wasiPackageJsonPath, 'utf8')),
    rootPackageJson: JSON.parse(
      await readFile(join(rootDir, 'package.json'), 'utf8'),
    ),
  }
}

test('pre-publish adds cpu wasm32 to a WASI manifest from an older CLI', async (t) => {
  const { rootDir, wasiPackageJson, rootPackageJson } =
    await prePublishWithStaleWasiCpu(
      ['x86_64-unknown-linux-gnu', 'wasm32-wasip1-threads'],
      undefined,
    )
  t.teardown(() => rm(rootDir, { recursive: true, force: true }))

  t.deepEqual(wasiPackageJson.cpu, ['wasm32'])
  t.deepEqual(Object.keys(wasiPackageJson).slice(0, 3), [
    'name',
    'version',
    'cpu',
  ])
  t.deepEqual(rootPackageJson.optionalDependencies, {
    [`${PACKAGE_NAME}-linux-x64-gnu`]: VERSION,
    [`${PACKAGE_NAME}-${WASI_PLATFORM_ARCH_ABI}`]: VERSION,
  })
})

test('pre-publish removes cpu from a WASI-only manifest', async (t) => {
  const { rootDir, wasiPackageJson, rootPackageJson } =
    await prePublishWithStaleWasiCpu(['wasm32-wasip1-threads'], ['wasm32'])
  t.teardown(() => rm(rootDir, { recursive: true, force: true }))

  t.false('cpu' in wasiPackageJson)
  t.deepEqual(rootPackageJson.optionalDependencies, {
    [`${PACKAGE_NAME}-${WASI_PLATFORM_ARCH_ABI}`]: VERSION,
  })
})

test('pre-publish removes cpu when napi.wasm.cpu is false', async (t) => {
  const { rootDir, wasiPackageJson } = await prePublishWithStaleWasiCpu(
    ['x86_64-unknown-linux-gnu', 'wasm32-wasip1-threads'],
    ['wasm32'],
    { cpu: false },
  )
  t.teardown(() => rm(rootDir, { recursive: true, force: true }))

  t.false('cpu' in wasiPackageJson)
})

// A threadless `wasm32-wasip1` target makes pre-publish generate a root facade:
// it copies the flavor's `.wasm` into the root package and adds the
// `./workerd`, `./wasm` and `./wasm.wasm` exports. The `cpu: ["wasm32"]` gate
// only covers the flavor package, so that copy reaches every consumer of the
// root package. `napi.wasm.rootFacade: false` opts out.
const THREADLESS_PLATFORM_ARCH_ABI = 'wasm32-wasip1'
const THREADLESS_ARTIFACT = `${BINARY_NAME}.${THREADLESS_PLATFORM_ARCH_ABI}.wasm`
const THREADLESS_WASM = '\0asm threadless'
const ROOT_FACADE_FILES = [
  `${BINARY_NAME}.${THREADLESS_PLATFORM_ARCH_ABI}.workerd.mjs`,
  `${BINARY_NAME}.${THREADLESS_PLATFORM_ARCH_ABI}.workerd.d.mts`,
  THREADLESS_ARTIFACT,
  `${THREADLESS_ARTIFACT}.d.mts`,
]
const ROOT_FACADE_WASM_EXPORT = {
  types: `./${THREADLESS_ARTIFACT}.d.mts`,
  default: `./${THREADLESS_ARTIFACT}`,
}
const ROOT_FACADE_EXPORTS = {
  './workerd': {
    types: `./${BINARY_NAME}.${THREADLESS_PLATFORM_ARCH_ABI}.workerd.d.mts`,
    default: `./${BINARY_NAME}.${THREADLESS_PLATFORM_ARCH_ABI}.workerd.mjs`,
  },
  './wasm': ROOT_FACADE_WASM_EXPORT,
  './wasm.wasm': ROOT_FACADE_WASM_EXPORT,
}
const THREADLESS_ROOT_FILES = ['index.js', 'index.d.ts']
const THREADLESS_ROOT_EXPORTS = {
  '.': { types: './index.d.ts', default: './index.js' },
  './package.json': './package.json',
}

async function createThreadlessWasiProject(
  wasm?: { rootFacade?: boolean },
  rootExports: Record<string, unknown> = THREADLESS_ROOT_EXPORTS,
) {
  const rootDir = mkdtempSync(join(tmpdir(), 'napi-root-facade-spec-'))
  const pkgDir = join(rootDir, 'npm', THREADLESS_PLATFORM_ARCH_ABI)
  await mkdir(pkgDir, { recursive: true })

  const main = `${BINARY_NAME}.wasip1.cjs`
  const types = `${BINARY_NAME}.wasip1.d.cts`
  const browser = `${BINARY_NAME}.wasip1-browser.js`
  const deferredEntry = `${BINARY_NAME}.wasip1-deferred.js`
  const deferredTypeDef = `${BINARY_NAME}.wasip1-deferred.d.ts`
  const wasmTypeDef = `${THREADLESS_ARTIFACT}.d.ts`
  const flavorWasmExport = {
    types: `./${wasmTypeDef}`,
    default: `./${THREADLESS_ARTIFACT}`,
  }

  await writeFile(join(pkgDir, THREADLESS_ARTIFACT), THREADLESS_WASM)
  await writeFile(join(pkgDir, main), 'module.exports = {}\n')
  await writeFile(join(pkgDir, types), 'export declare function noop(): void\n')
  await writeFile(join(pkgDir, browser), 'export default {}\n')
  await writeFile(
    join(pkgDir, deferredEntry),
    'export function instantiate() {}\n',
  )
  await writeFile(
    join(pkgDir, deferredTypeDef),
    'export declare function instantiate(): void\n',
  )
  await writeFile(
    join(pkgDir, wasmTypeDef),
    'declare const wasm: WebAssembly.Module\nexport default wasm\n',
  )
  await writeFile(
    join(pkgDir, 'package.json'),
    JSON.stringify({
      name: `${PACKAGE_NAME}-${THREADLESS_PLATFORM_ARCH_ABI}`,
      version: VERSION,
      type: 'module',
      main,
      types,
      browser,
      files: [
        THREADLESS_ARTIFACT,
        main,
        types,
        browser,
        deferredEntry,
        deferredTypeDef,
        wasmTypeDef,
      ],
      exports: {
        '.': {
          types: `./${types}`,
          browser: `./${browser}`,
          require: `./${main}`,
          default: `./${main}`,
        },
        './workerd': {
          types: `./${deferredTypeDef}`,
          default: `./${deferredEntry}`,
        },
        './wasm': flavorWasmExport,
        './wasm.wasm': flavorWasmExport,
        './package.json': './package.json',
      },
    }),
  )

  const nativeDir = join(rootDir, 'npm', 'linux-x64-gnu')
  const nativeArtifact = `${BINARY_NAME}.linux-x64-gnu.node`
  await mkdir(nativeDir, { recursive: true })
  await writeFile(join(nativeDir, nativeArtifact), '')
  await writeFile(
    join(nativeDir, 'package.json'),
    JSON.stringify({
      name: `${PACKAGE_NAME}-linux-x64-gnu`,
      version: VERSION,
      cpu: ['x64'],
      main: nativeArtifact,
      files: [nativeArtifact],
      os: ['linux'],
      libc: ['glibc'],
    }),
  )

  await mkdir(join(rootDir, 'src'), { recursive: true })
  await writeFile(join(rootDir, 'src', 'index.ts'), 'export {}\n')
  await writeFile(join(rootDir, 'index.js'), 'export {}\n')
  await writeFile(join(rootDir, 'index.d.ts'), 'export {}\n')
  const rootPackageJsonPath = join(rootDir, 'package.json')
  await writeFile(
    rootPackageJsonPath,
    JSON.stringify({
      name: PACKAGE_NAME,
      version: VERSION,
      type: 'module',
      main: './index.js',
      types: './index.d.ts',
      files: THREADLESS_ROOT_FILES,
      exports: rootExports,
      napi: {
        binaryName: BINARY_NAME,
        targets: ['x86_64-unknown-linux-gnu', 'wasm32-wasip1'],
        wasm,
      },
    }),
  )

  return {
    rootDir,
    pkgDir,
    runPrePublish: () =>
      prePublish({
        cwd: rootDir,
        ghRelease: false,
        skipOptionalPublish: true,
      }),
    readRootPackageJson: async () =>
      JSON.parse(await readFile(rootPackageJsonPath, 'utf8')),
    setRootFacade: async (rootFacade: boolean) => {
      const packageJson = JSON.parse(
        await readFile(rootPackageJsonPath, 'utf8'),
      )
      packageJson.napi.wasm = { ...packageJson.napi.wasm, rootFacade }
      await writeFile(rootPackageJsonPath, JSON.stringify(packageJson))
    },
    existingRootFacadeFiles: () =>
      ROOT_FACADE_FILES.filter((file) => existsSync(join(rootDir, file))),
  }
}

const THREADLESS_OPTIONAL_DEPENDENCIES = {
  [`${PACKAGE_NAME}-linux-x64-gnu`]: VERSION,
  [`${PACKAGE_NAME}-${THREADLESS_PLATFORM_ARCH_ABI}`]: VERSION,
}

test('pre-publish generates the threadless WASI root facade by default', async (t) => {
  const project = await createThreadlessWasiProject()
  t.teardown(() => rm(project.rootDir, { recursive: true, force: true }))

  await project.runPrePublish()

  const rootPackageJson = await project.readRootPackageJson()
  t.deepEqual(rootPackageJson.exports, {
    ...THREADLESS_ROOT_EXPORTS,
    ...ROOT_FACADE_EXPORTS,
  })
  t.deepEqual(rootPackageJson.files, [
    ...THREADLESS_ROOT_FILES,
    ...ROOT_FACADE_FILES,
  ])
  t.deepEqual(project.existingRootFacadeFiles(), ROOT_FACADE_FILES)
  t.is(
    await readFile(join(project.rootDir, THREADLESS_ARTIFACT), 'utf8'),
    THREADLESS_WASM,
  )
  t.deepEqual(
    rootPackageJson.optionalDependencies,
    THREADLESS_OPTIONAL_DEPENDENCIES,
  )
})

test('pre-publish leaves the root package untouched when napi.wasm.rootFacade is false', async (t) => {
  const project = await createThreadlessWasiProject({ rootFacade: false })
  t.teardown(() => rm(project.rootDir, { recursive: true, force: true }))

  await project.runPrePublish()

  const rootPackageJson = await project.readRootPackageJson()
  t.deepEqual(rootPackageJson.exports, THREADLESS_ROOT_EXPORTS)
  t.deepEqual(rootPackageJson.files, THREADLESS_ROOT_FILES)
  t.deepEqual(project.existingRootFacadeFiles(), [])
  // The flavor package is still declared, gated and complete.
  t.deepEqual(
    rootPackageJson.optionalDependencies,
    THREADLESS_OPTIONAL_DEPENDENCIES,
  )
  const flavorPackageJson = JSON.parse(
    await readFile(join(project.pkgDir, 'package.json'), 'utf8'),
  )
  t.deepEqual(flavorPackageJson.cpu, ['wasm32'])
  t.deepEqual(
    Object.keys(flavorPackageJson.exports).filter((subpath) =>
      Object.hasOwn(ROOT_FACADE_EXPORTS, subpath),
    ),
    Object.keys(ROOT_FACADE_EXPORTS),
  )
  t.is(
    await readFile(join(project.pkgDir, THREADLESS_ARTIFACT), 'utf8'),
    THREADLESS_WASM,
  )
})

test('pre-publish removes a generated root facade once napi.wasm.rootFacade is false', async (t) => {
  const project = await createThreadlessWasiProject()
  t.teardown(() => rm(project.rootDir, { recursive: true, force: true }))

  await project.runPrePublish()
  t.deepEqual(project.existingRootFacadeFiles(), ROOT_FACADE_FILES)

  await project.setRootFacade(false)
  await project.runPrePublish()

  const rootPackageJson = await project.readRootPackageJson()
  t.deepEqual(rootPackageJson.exports, THREADLESS_ROOT_EXPORTS)
  t.deepEqual(rootPackageJson.files, THREADLESS_ROOT_FILES)
  t.deepEqual(project.existingRootFacadeFiles(), [])
  t.deepEqual(
    rootPackageJson.optionalDependencies,
    THREADLESS_OPTIONAL_DEPENDENCIES,
  )
})

test('napi.wasm.rootFacade=false skips the root facade packlist validation', async (t) => {
  // `src/index.ts` exists on disk but `files` keeps it out of the packlist.
  // The facade validation rejects that for an undeclared root publisher; a
  // package without a facade is never validated that way.
  const devExports = {
    '.': { dev: './src/index.ts', default: './index.js' },
    './package.json': './package.json',
  }
  const withFacade = await createThreadlessWasiProject(undefined, devExports)
  t.teardown(() => rm(withFacade.rootDir, { recursive: true, force: true }))
  await t.throwsAsync(() => withFacade.runPrePublish(), {
    message:
      /^The threadless WASI root package references paths omitted by npm pack: src\/index\.ts\./,
  })
  t.deepEqual(withFacade.existingRootFacadeFiles(), [])

  const withoutFacade = await createThreadlessWasiProject(
    { rootFacade: false },
    devExports,
  )
  t.teardown(() => rm(withoutFacade.rootDir, { recursive: true, force: true }))
  await withoutFacade.runPrePublish()

  t.deepEqual((await withoutFacade.readRootPackageJson()).exports, devExports)
  t.deepEqual(withoutFacade.existingRootFacadeFiles(), [])
})

import { existsSync } from 'node:fs'
import { mkdir, readFile, rm, writeFile } from 'node:fs/promises'
import { createServer } from 'node:http'
import { createRequire } from 'node:module'
import { tmpdir } from 'node:os'
import { join } from 'node:path'

import ava, { type TestFn } from 'ava'

import {
  createNpmDirs,
  formatWasmRuntimeDependencyVersion,
} from '../create-npm-dirs.js'
import { MINIMUM_WASI_NODE_VERSION } from '../../utils/index.js'

const require = createRequire(import.meta.url)

const test = ava as TestFn<{
  tmpDir: string
  packageJsonPath: string
  npmConfigRegistry?: string
}>

test.beforeEach(async (t) => {
  // Create a unique temp directory for tests
  const timestamp = Date.now()
  const random = Math.random().toString(36).substring(7)
  const tmpDir = join(
    tmpdir(),
    'napi-rs-test',
    `create-npm-dirs-${timestamp}-${random}`,
  )
  const packageJsonPath = join(tmpDir, 'package.json')

  // Create the directory
  await mkdir(tmpDir, { recursive: true })

  t.context = {
    tmpDir,
    packageJsonPath,
    npmConfigRegistry: process.env.npm_config_registry,
  }
})

test.afterEach.always(async (t) => {
  if (t.context.npmConfigRegistry === undefined) {
    delete process.env.npm_config_registry
  } else {
    process.env.npm_config_registry = t.context.npmConfigRegistry
  }

  // Clean up any created directories
  if (existsSync(t.context.tmpDir)) {
    await rm(t.context.tmpDir, { recursive: true, force: true })
  }
})

async function startRegistryServer(
  responseBody: Record<string, unknown> = {
    'dist-tags': {
      latest: '1.2.3',
    },
  },
) {
  const requests: string[] = []
  const server = createServer((req, res) => {
    requests.push(req.url ?? '')
    res.setHeader('content-type', 'application/json')
    res.end(JSON.stringify(responseBody))
  })

  await new Promise<void>((resolve, reject) => {
    server.once('error', reject)
    server.listen(0, '127.0.0.1', () => resolve())
  })

  const address = server.address()

  if (!address || typeof address === 'string') {
    server.close()
    throw new Error('Failed to resolve test registry server address')
  }

  return {
    requests,
    close: () =>
      new Promise<void>((resolve, reject) => {
        server.close((error) => {
          if (error) {
            reject(error)
          } else {
            resolve()
          }
        })
      }),
    origin: `http://127.0.0.1:${address.port}`,
  }
}

test('sets libc only for matching Linux packages, including ARM hard-float', async (t) => {
  const { tmpDir, packageJsonPath } = t.context
  await writeFile(
    packageJsonPath,
    JSON.stringify({
      name: 'test-package',
      version: '1.0.0',
      napi: {
        targets: [
          'armv7-unknown-linux-gnueabihf',
          'armv7-unknown-linux-musleabihf',
          'x86_64-unknown-linux-gnu',
          'x86_64-unknown-linux-musl',
          'x86_64-pc-windows-gnu',
        ],
      },
    }),
  )

  await createNpmDirs({ cwd: tmpDir })

  async function libc(target: string) {
    const path = join(tmpDir, 'npm', target, 'package.json')
    return JSON.parse(await readFile(path, 'utf8')).libc
  }

  t.deepEqual(await libc('linux-arm-gnueabihf'), ['glibc'])
  t.deepEqual(await libc('linux-arm-musleabihf'), ['musl'])
  t.deepEqual(await libc('linux-x64-gnu'), ['glibc'])
  t.deepEqual(await libc('linux-x64-musl'), ['musl'])
  t.is(await libc('win32-x64-gnu'), undefined)
})

test('should omit exports fields from publishConfig in scoped packages', async (t) => {
  const { tmpDir, packageJsonPath } = t.context

  // Create a package.json with publishConfig that includes exports field
  const packageJson = {
    name: 'test-package',
    version: '1.0.0',
    publishConfig: {
      registry: 'https://custom-registry.com',
      access: 'public',
      exports: {
        '.': './dist/index.js',
        './package.json': './package.json',
      },
      tag: 'beta',
    },
    napi: {
      binaryName: 'test-package',
      targets: ['x86_64-unknown-linux-gnu'],
    },
  }

  await writeFile(packageJsonPath, JSON.stringify(packageJson, null, 2))

  await createNpmDirs({
    cwd: tmpDir,
    packageJsonPath: 'package.json',
  })

  // Check that the scoped package directory was created
  const scopedDir = join(tmpDir, 'npm', 'linux-x64-gnu')
  t.true(existsSync(scopedDir))

  // Read the generated package.json for the scoped package
  const scopedPackageJsonPath = join(scopedDir, 'package.json')
  t.true(existsSync(scopedPackageJsonPath))

  const scopedPackageJsonSource = await readFile(scopedPackageJsonPath, 'utf-8')
  t.true(scopedPackageJsonSource.endsWith('\n'))
  t.false(scopedPackageJsonSource.endsWith('\n\n'))
  const scopedPackageJson = JSON.parse(scopedPackageJsonSource)

  // Verify that publishConfig only contains registry and access, not exports
  t.truthy(scopedPackageJson.publishConfig)
  t.is(scopedPackageJson.publishConfig.registry, 'https://custom-registry.com')
  t.is(scopedPackageJson.publishConfig.access, 'public')
  t.is(scopedPackageJson.publishConfig.exports, undefined)
  t.is(scopedPackageJson.publishConfig.tag, undefined)
})

test('should handle package without publishConfig', async (t) => {
  const { tmpDir, packageJsonPath } = t.context

  // Create a package.json without publishConfig
  const packageJson = {
    name: 'test-package-no-config',
    version: '1.0.0',
    napi: {
      binaryName: 'test-package-no-config',
      targets: ['x86_64-unknown-linux-gnu'],
    },
  }

  await writeFile(packageJsonPath, JSON.stringify(packageJson, null, 2))

  await createNpmDirs({
    cwd: tmpDir,
    packageJsonPath: 'package.json',
  })

  // Check that the scoped package directory was created
  const scopedDir = join(tmpDir, 'npm', 'linux-x64-gnu')
  t.true(existsSync(scopedDir))

  // Read the generated package.json for the scoped package
  const scopedPackageJsonPath = join(scopedDir, 'package.json')
  const scopedPackageJson = JSON.parse(
    await readFile(scopedPackageJsonPath, 'utf-8'),
  )

  // Verify that publishConfig is not present when not in source
  t.is(scopedPackageJson.publishConfig, undefined)
})

test('should preserve only registry and access in publishConfig', async (t) => {
  const { tmpDir, packageJsonPath } = t.context

  // Create a package.json with minimal publishConfig
  const packageJson = {
    name: 'test-package-minimal',
    version: '1.0.0',
    publishConfig: {
      registry: 'https://npm.company.com',
      access: 'restricted',
    },
    napi: {
      binaryName: 'test-package-minimal',
      targets: ['aarch64-apple-darwin'],
    },
  }

  await writeFile(packageJsonPath, JSON.stringify(packageJson, null, 2))

  await createNpmDirs({
    cwd: tmpDir,
    packageJsonPath: 'package.json',
  })

  // Check that the scoped package directory was created
  const scopedDir = join(tmpDir, 'npm', 'darwin-arm64')
  t.true(existsSync(scopedDir))

  // Read the generated package.json for the scoped package
  const scopedPackageJsonPath = join(scopedDir, 'package.json')
  const scopedPackageJson = JSON.parse(
    await readFile(scopedPackageJsonPath, 'utf-8'),
  )

  // Verify that publishConfig contains exactly registry and access
  t.truthy(scopedPackageJson.publishConfig)
  t.is(scopedPackageJson.publishConfig.registry, 'https://npm.company.com')
  t.is(scopedPackageJson.publishConfig.access, 'restricted')
  t.is(Object.keys(scopedPackageJson.publishConfig).length, 2)
})

test('should handle WASM targets correctly with publishConfig', async (t) => {
  const { tmpDir, packageJsonPath } = t.context
  const registryServer = await startRegistryServer()

  // Create a package.json for WASM target
  const packageJson = {
    name: 'test-wasm-package',
    version: '1.0.0',
    publishConfig: {
      registry: `${registryServer.origin}/wasm`,
      access: 'public',
      exports: './wasm.js',
      browser: './browser.js',
    },
    napi: {
      binaryName: 'test-wasm-package',
      targets: ['wasm32-wasi-preview1-threads'],
    },
  }

  await writeFile(packageJsonPath, JSON.stringify(packageJson, null, 2))

  try {
    await createNpmDirs({
      cwd: tmpDir,
      packageJsonPath: 'package.json',
    })

    // Check that the scoped package directory was created
    const scopedDir = join(tmpDir, 'npm', 'wasm32-wasi')
    t.true(existsSync(scopedDir))

    // Read the generated package.json for the scoped package
    const scopedPackageJsonPath = join(scopedDir, 'package.json')
    const scopedPackageJson = JSON.parse(
      await readFile(scopedPackageJsonPath, 'utf-8'),
    )

    // Verify that publishConfig is correctly filtered for WASM too
    t.truthy(scopedPackageJson.publishConfig)
    t.is(
      scopedPackageJson.publishConfig.registry,
      `${registryServer.origin}/wasm`,
    )
    t.is(scopedPackageJson.publishConfig.access, 'public')
    t.is(scopedPackageJson.publishConfig.exports, undefined)
    t.is(scopedPackageJson.publishConfig.browser, undefined)

    // Verify WASM-specific fields are set correctly
    t.truthy(scopedPackageJson.main)
    t.truthy(scopedPackageJson.browser)
    t.truthy(scopedPackageJson.dependencies)
  } finally {
    await registryServer.close()
  }
})

test('should preserve stricter node engine ranges for WASM targets', async (t) => {
  const { tmpDir, packageJsonPath } = t.context

  const packageJson = {
    name: 'test-wasm-engines',
    version: '1.0.0',
    engines: {
      node: '>=24',
    },
    napi: {
      binaryName: 'test-wasm-engines',
      targets: ['wasm32-wasi-preview1-threads'],
    },
  }

  await writeFile(packageJsonPath, JSON.stringify(packageJson, null, 2))

  await createNpmDirs({
    cwd: tmpDir,
    packageJsonPath: 'package.json',
  })

  const scopedPackageJson = JSON.parse(
    await readFile(join(tmpDir, 'npm', 'wasm32-wasi', 'package.json'), 'utf-8'),
  )

  t.is(scopedPackageJson.engines.node, '>=24')
})

test('should gate WASI packages with cpu wasm32 when native targets exist', async (t) => {
  const { tmpDir, packageJsonPath } = t.context

  await writeFile(
    packageJsonPath,
    JSON.stringify({
      name: 'test-wasm-cpu',
      version: '1.0.0',
      napi: {
        binaryName: 'test-wasm-cpu',
        targets: [
          'x86_64-unknown-linux-gnu',
          'wasm32-wasip1-threads',
          'wasm32-wasip1',
        ],
      },
    }),
  )

  await createNpmDirs({ cwd: tmpDir, packageJsonPath: 'package.json' })

  for (const dir of ['wasm32-wasi', 'wasm32-wasip1']) {
    const scopedPackageJson = JSON.parse(
      await readFile(join(tmpDir, 'npm', dir, 'package.json'), 'utf-8'),
    )
    t.deepEqual(scopedPackageJson.cpu, ['wasm32'], dir)
  }
})

test('should not gate WASI packages with cpu when napi.wasm.cpu is false', async (t) => {
  const { tmpDir, packageJsonPath } = t.context

  await writeFile(
    packageJsonPath,
    JSON.stringify({
      name: 'test-wasm-cpu-opt-out',
      version: '1.0.0',
      napi: {
        binaryName: 'test-wasm-cpu-opt-out',
        targets: ['x86_64-unknown-linux-gnu', 'wasm32-wasip1-threads'],
        wasm: { cpu: false },
      },
    }),
  )

  await createNpmDirs({ cwd: tmpDir, packageJsonPath: 'package.json' })

  const scopedPackageJson = JSON.parse(
    await readFile(join(tmpDir, 'npm', 'wasm32-wasi', 'package.json'), 'utf-8'),
  )
  t.false('cpu' in scopedPackageJson)
})

test('should not gate WASI packages with cpu when WASI is the only target', async (t) => {
  const { tmpDir, packageJsonPath } = t.context

  await writeFile(
    packageJsonPath,
    JSON.stringify({
      name: 'test-wasm-only-cpu',
      version: '1.0.0',
      napi: {
        binaryName: 'test-wasm-only-cpu',
        targets: ['wasm32-wasip1-threads', 'wasm32-wasip1'],
      },
    }),
  )

  await createNpmDirs({ cwd: tmpDir, packageJsonPath: 'package.json' })

  for (const dir of ['wasm32-wasi', 'wasm32-wasip1']) {
    const scopedPackageJson = JSON.parse(
      await readFile(join(tmpDir, 'npm', dir, 'package.json'), 'utf-8'),
    )
    t.false('cpu' in scopedPackageJson, dir)
  }
})

test('should intersect mixed node engine ranges with the WASI minimum', async (t) => {
  const { tmpDir, packageJsonPath } = t.context

  const packageJson = {
    name: 'test-wasm-mixed-engines',
    version: '1.0.0',
    engines: {
      node: '>=12 <14 || >=18',
    },
    napi: {
      binaryName: 'test-wasm-mixed-engines',
      targets: ['wasm32-wasi-preview1-threads'],
    },
  }

  await writeFile(packageJsonPath, JSON.stringify(packageJson, null, 2))

  await createNpmDirs({
    cwd: tmpDir,
    packageJsonPath: 'package.json',
  })

  const scopedPackageJson = JSON.parse(
    await readFile(join(tmpDir, 'npm', 'wasm32-wasi', 'package.json'), 'utf-8'),
  )

  t.is(scopedPackageJson.engines.node, MINIMUM_WASI_NODE_VERSION)
})

test('should preserve sibling engine constraints when node is missing for WASM targets', async (t) => {
  const { tmpDir, packageJsonPath } = t.context

  const packageJson = {
    name: 'test-wasm-sibling-engines',
    version: '1.0.0',
    engines: {
      npm: '>=10',
    },
    napi: {
      binaryName: 'test-wasm-sibling-engines',
      targets: ['wasm32-wasi-preview1-threads'],
    },
  }

  await writeFile(packageJsonPath, JSON.stringify(packageJson, null, 2))

  await createNpmDirs({
    cwd: tmpDir,
    packageJsonPath: 'package.json',
  })

  const scopedPackageJson = JSON.parse(
    await readFile(join(tmpDir, 'npm', 'wasm32-wasi', 'package.json'), 'utf-8'),
  )

  t.deepEqual(scopedPackageJson.engines, {
    npm: '>=10',
    node: MINIMUM_WASI_NODE_VERSION,
  })
})

test('should reject an exact node engine below the WASI minimum for WASM targets', async (t) => {
  const { tmpDir, packageJsonPath } = t.context

  const packageJson = {
    name: 'test-wasm-exact-node-engine',
    version: '1.0.0',
    engines: {
      node: '13.0.0',
    },
    napi: {
      binaryName: 'test-wasm-exact-node-engine',
      targets: ['wasm32-wasi-preview1-threads'],
    },
  }

  await writeFile(packageJsonPath, JSON.stringify(packageJson, null, 2))

  const error = await t.throwsAsync(() =>
    createNpmDirs({
      cwd: tmpDir,
      packageJsonPath: 'package.json',
    }),
  )
  t.true(error.message.includes('"13.0.0"'))
  t.true(error.message.includes(`"${MINIMUM_WASI_NODE_VERSION}"`))
})

test('should drop exact node engine branches below the WASI minimum for WASM targets', async (t) => {
  const { tmpDir, packageJsonPath } = t.context

  const packageJson = {
    name: 'test-wasm-exact-node-branch',
    version: '1.0.0',
    engines: {
      node: '13.0.0 || >=18',
    },
    napi: {
      binaryName: 'test-wasm-exact-node-branch',
      targets: ['wasm32-wasi-preview1-threads'],
    },
  }

  await writeFile(packageJsonPath, JSON.stringify(packageJson, null, 2))

  await createNpmDirs({
    cwd: tmpDir,
    packageJsonPath: 'package.json',
  })

  const scopedPackageJson = JSON.parse(
    await readFile(join(tmpDir, 'npm', 'wasm32-wasi', 'package.json'), 'utf-8'),
  )

  t.is(scopedPackageJson.engines.node, MINIMUM_WASI_NODE_VERSION)
})

test('should set @emnapi/core and @emnapi/runtime versions to match emnapi for WASM targets', async (t) => {
  const { tmpDir, packageJsonPath } = t.context

  const packageJson = {
    name: 'test-emnapi-versions',
    version: '1.0.0',
    napi: {
      binaryName: 'test-emnapi-versions',
      targets: ['wasm32-wasi-preview1-threads'],
    },
  }

  await writeFile(packageJsonPath, JSON.stringify(packageJson, null, 2))

  await createNpmDirs({
    cwd: tmpDir,
    packageJsonPath: 'package.json',
  })

  const scopedDir = join(tmpDir, 'npm', 'wasm32-wasi')
  const scopedPackageJson = JSON.parse(
    await readFile(join(scopedDir, 'package.json'), 'utf-8'),
  )

  const emnapiVersion = require('emnapi/package.json').version
  t.is(scopedPackageJson.dependencies['@emnapi/core'], emnapiVersion)
  t.is(scopedPackageJson.dependencies['@emnapi/runtime'], emnapiVersion)
})

test.serial(
  'should keep generated WASM runtime dependencies within the resolved minor',
  async (t) => {
    const { tmpDir, packageJsonPath } = t.context
    const registryServer = await startRegistryServer({
      'dist-tags': {
        latest: '1.1.6',
      },
    })

    process.env.npm_config_registry = `${registryServer.origin}/npm`

    const packageJson = {
      name: 'test-wasm-runtime-range',
      version: '1.0.0',
      napi: {
        binaryName: 'test-wasm-runtime-range',
        targets: ['wasm32-wasip1', 'wasm32-wasip1-threads'],
      },
    }

    await writeFile(packageJsonPath, JSON.stringify(packageJson, null, 2))

    try {
      await createNpmDirs({
        cwd: tmpDir,
        packageJsonPath: 'package.json',
      })

      for (const packageDir of ['wasm32-wasip1', 'wasm32-wasi']) {
        const scopedPackageJson = JSON.parse(
          await readFile(
            join(tmpDir, 'npm', packageDir, 'package.json'),
            'utf-8',
          ),
        )

        t.is(scopedPackageJson.dependencies['@napi-rs/wasm-runtime'], '~1.1.6')
      }
      t.deepEqual(registryServer.requests, ['/npm/@napi-rs/wasm-runtime'])
    } finally {
      await registryServer.close()
    }
  },
)

test.serial(
  'should declare @napi-rs/async-runtime when napi.wasm.asyncRuntime is enabled',
  async (t) => {
    const { tmpDir, packageJsonPath } = t.context
    const registryServer = await startRegistryServer({
      'dist-tags': {
        latest: '0.1.0',
      },
    })

    process.env.npm_config_registry = `${registryServer.origin}/npm`

    const packageJson = {
      name: 'test-async-runtime-dep',
      version: '1.0.0',
      napi: {
        binaryName: 'test-async-runtime-dep',
        targets: ['wasm32-wasip1', 'wasm32-wasip1-threads'],
        wasm: {
          asyncRuntime: true,
        },
      },
    }

    await writeFile(packageJsonPath, JSON.stringify(packageJson, null, 2))

    try {
      await createNpmDirs({
        cwd: tmpDir,
        packageJsonPath: 'package.json',
      })

      for (const packageDir of ['wasm32-wasip1', 'wasm32-wasi']) {
        const scopedPackageJson = JSON.parse(
          await readFile(
            join(tmpDir, 'npm', packageDir, 'package.json'),
            'utf-8',
          ),
        )

        t.is(scopedPackageJson.dependencies['@napi-rs/async-runtime'], '^0.1.0')
      }
      t.deepEqual(registryServer.requests.sort(), [
        '/npm/@napi-rs/async-runtime',
        '/npm/@napi-rs/wasm-runtime',
      ])
    } finally {
      await registryServer.close()
    }
  },
)

test.serial(
  'should not resolve @napi-rs/async-runtime when the flag is unset',
  async (t) => {
    const { tmpDir, packageJsonPath } = t.context
    const registryServer = await startRegistryServer({
      'dist-tags': {
        latest: '0.1.0',
      },
    })

    process.env.npm_config_registry = `${registryServer.origin}/npm`

    const packageJson = {
      name: 'test-async-runtime-dep-off',
      version: '1.0.0',
      napi: {
        binaryName: 'test-async-runtime-dep-off',
        targets: ['wasm32-wasip1', 'wasm32-wasip1-threads'],
      },
    }

    await writeFile(packageJsonPath, JSON.stringify(packageJson, null, 2))

    try {
      await createNpmDirs({
        cwd: tmpDir,
        packageJsonPath: 'package.json',
      })

      for (const packageDir of ['wasm32-wasip1', 'wasm32-wasi']) {
        const scopedPackageJson = JSON.parse(
          await readFile(
            join(tmpDir, 'npm', packageDir, 'package.json'),
            'utf-8',
          ),
        )

        t.is(
          scopedPackageJson.dependencies['@napi-rs/async-runtime'],
          undefined,
        )
      }
      t.deepEqual(registryServer.requests, ['/npm/@napi-rs/wasm-runtime'])
    } finally {
      await registryServer.close()
    }
  },
)

test.serial(
  'should reject an empty latest dist-tag when resolving wasm runtime metadata',
  async (t) => {
    const { tmpDir, packageJsonPath } = t.context
    const registryServer = await startRegistryServer({
      'dist-tags': {
        latest: '   ',
      },
    })

    process.env.npm_config_registry = `${registryServer.origin}/npm`

    const packageJson = {
      name: 'test-wasm-empty-latest-tag',
      version: '1.0.0',
      napi: {
        binaryName: 'test-wasm-empty-latest-tag',
        targets: ['wasm32-wasi-preview1-threads'],
      },
    }

    await writeFile(packageJsonPath, JSON.stringify(packageJson, null, 2))

    try {
      const error = await t.throwsAsync(() =>
        createNpmDirs({
          cwd: tmpDir,
          packageJsonPath: 'package.json',
        }),
      )

      t.regex(error.message, /did not include a latest dist-tag/)
      t.deepEqual(registryServer.requests, ['/npm/@napi-rs/wasm-runtime'])
    } finally {
      await registryServer.close()
    }
  },
)

test.serial(
  'should ignore publishConfig.registry when resolving wasm runtime metadata',
  async (t) => {
    const { tmpDir, packageJsonPath } = t.context
    const registryServer = await startRegistryServer()
    const envRegistryServer = await startRegistryServer()

    process.env.npm_config_registry = `${envRegistryServer.origin}/env`

    const packageJson = {
      name: 'test-wasm-publish-registry',
      version: '1.0.0',
      publishConfig: {
        registry: `${registryServer.origin}/custom`,
      },
      napi: {
        binaryName: 'test-wasm-publish-registry',
        targets: ['wasm32-wasi-preview1-threads'],
      },
    }

    await writeFile(packageJsonPath, JSON.stringify(packageJson, null, 2))

    try {
      await createNpmDirs({
        cwd: tmpDir,
        packageJsonPath: 'package.json',
      })

      t.deepEqual(registryServer.requests, [])
      t.deepEqual(envRegistryServer.requests, ['/env/@napi-rs/wasm-runtime'])
    } finally {
      await registryServer.close()
      await envRegistryServer.close()
    }
  },
)

test.serial(
  'should resolve wasm runtime metadata from npm_config_registry',
  async (t) => {
    const { tmpDir, packageJsonPath } = t.context
    const registryServer = await startRegistryServer()

    process.env.npm_config_registry = `${registryServer.origin}/npm`

    const packageJson = {
      name: 'test-wasm-env-registry',
      version: '1.0.0',
      napi: {
        binaryName: 'test-wasm-env-registry',
        targets: ['wasm32-wasi-preview1-threads'],
      },
    }

    await writeFile(packageJsonPath, JSON.stringify(packageJson, null, 2))

    try {
      await createNpmDirs({
        cwd: tmpDir,
        packageJsonPath: 'package.json',
      })

      t.deepEqual(registryServer.requests, ['/npm/@napi-rs/wasm-runtime'])
    } finally {
      await registryServer.close()
    }
  },
)

test('formatWasmRuntimeDependencyVersion pins exact when local with prerelease emnapi or prerelease runtime', (t) => {
  t.is(
    formatWasmRuntimeDependencyVersion(
      { version: '1.2.6', fromLocal: true },
      '2.0.0-beta.4',
    ),
    '1.2.6',
  )
  t.is(
    formatWasmRuntimeDependencyVersion(
      { version: '1.2.6', fromLocal: true },
      '1.11.1',
    ),
    '~1.2.6',
  )
  t.is(
    formatWasmRuntimeDependencyVersion(
      { version: '1.3.0-alpha.1', fromLocal: true },
      '1.11.1',
    ),
    '1.3.0-alpha.1',
  )
  t.is(
    formatWasmRuntimeDependencyVersion(
      { version: '1.2.6', fromLocal: false },
      '2.0.0-beta.4',
    ),
    '~1.2.6',
  )
})

test.serial(
  'should resolve local @napi-rs/wasm-runtime and @napi-rs/async-runtime before hitting registry',
  async (t) => {
    const { tmpDir, packageJsonPath } = t.context
    const registryServer = await startRegistryServer({
      'dist-tags': {
        latest: '9.9.9',
      },
    })

    process.env.npm_config_registry = `${registryServer.origin}/npm`

    const emnapiVersion: string = require('emnapi/package.json').version
    // Simulate a real @napi-rs/wasm-runtime install whose exports map omits
    // `./package.json` (as in published 1.2.x versions) and whose
    // peerDependencies satisfy the active emnapi version.
    const wasmRuntimeDir = join(
      tmpDir,
      'node_modules',
      '@napi-rs',
      'wasm-runtime',
    )
    await mkdir(wasmRuntimeDir, { recursive: true })
    await writeFile(
      join(wasmRuntimeDir, 'package.json'),
      JSON.stringify({
        name: '@napi-rs/wasm-runtime',
        version: '1.2.6',
        peerDependencies: {
          '@emnapi/core': `^1.7.1 || ${emnapiVersion}`,
          '@emnapi/runtime': `^1.7.1 || ${emnapiVersion}`,
        },
        exports: {
          '.': {
            import: './runtime.js',
            require: './runtime.cjs',
          },
        },
      }),
    )
    await writeFile(
      join(wasmRuntimeDir, 'runtime.cjs'),
      'module.exports = {}\n',
    )

    const asyncRuntimeDir = join(
      tmpDir,
      'node_modules',
      '@napi-rs',
      'async-runtime',
    )
    await mkdir(asyncRuntimeDir, { recursive: true })
    await writeFile(
      join(asyncRuntimeDir, 'package.json'),
      JSON.stringify({
        name: '@napi-rs/async-runtime',
        version: '0.2.0',
        exports: {
          '.': {
            import: './index.js',
            require: './index.cjs',
          },
          './package.json': './package.json',
        },
      }),
    )
    await writeFile(join(asyncRuntimeDir, 'index.cjs'), 'module.exports = {}\n')

    await writeFile(
      packageJsonPath,
      JSON.stringify({
        name: 'test-local-runtime-resolution',
        version: '1.0.0',
        napi: {
          binaryName: 'test-local-runtime-resolution',
          targets: ['wasm32-wasip1', 'wasm32-wasip1-threads'],
          wasm: {
            asyncRuntime: true,
          },
        },
      }),
    )

    try {
      await createNpmDirs({
        cwd: tmpDir,
        packageJsonPath: 'package.json',
      })

      const expectedWasmRuntime = formatWasmRuntimeDependencyVersion(
        { version: '1.2.6', fromLocal: true },
        emnapiVersion,
      )
      for (const packageDir of ['wasm32-wasip1', 'wasm32-wasi']) {
        const scopedPackageJson = JSON.parse(
          await readFile(
            join(tmpDir, 'npm', packageDir, 'package.json'),
            'utf-8',
          ),
        )
        t.is(
          scopedPackageJson.dependencies['@napi-rs/wasm-runtime'],
          expectedWasmRuntime,
        )
        t.is(scopedPackageJson.dependencies['@napi-rs/async-runtime'], '^0.2.0')
      }
      t.deepEqual(registryServer.requests, [])
    } finally {
      await registryServer.close()
    }
  },
)

test.serial(
  'should fall back to registry only for runtime packages missing locally',
  async (t) => {
    const { tmpDir, packageJsonPath } = t.context
    const registryServer = await startRegistryServer({
      'dist-tags': {
        latest: '0.3.1',
      },
    })

    process.env.npm_config_registry = `${registryServer.origin}/npm`

    const emnapiVersion: string = require('emnapi/package.json').version
    const wasmRuntimeDir = join(
      tmpDir,
      'node_modules',
      '@napi-rs',
      'wasm-runtime',
    )
    await mkdir(wasmRuntimeDir, { recursive: true })
    await writeFile(
      join(wasmRuntimeDir, 'package.json'),
      JSON.stringify({
        name: '@napi-rs/wasm-runtime',
        version: '1.2.7',
        peerDependencies: {
          '@emnapi/core': `^1.7.1 || ${emnapiVersion}`,
          '@emnapi/runtime': `^1.7.1 || ${emnapiVersion}`,
        },
      }),
    )

    await writeFile(
      packageJsonPath,
      JSON.stringify({
        name: 'test-mixed-runtime-resolution',
        version: '1.0.0',
        napi: {
          binaryName: 'test-mixed-runtime-resolution',
          targets: ['wasm32-wasip1'],
          wasm: {
            asyncRuntime: true,
          },
        },
      }),
    )

    try {
      await createNpmDirs({
        cwd: tmpDir,
        packageJsonPath: 'package.json',
      })

      const scopedPackageJson = JSON.parse(
        await readFile(
          join(tmpDir, 'npm', 'wasm32-wasip1', 'package.json'),
          'utf-8',
        ),
      )
      t.is(
        scopedPackageJson.dependencies['@napi-rs/wasm-runtime'],
        formatWasmRuntimeDependencyVersion(
          { version: '1.2.7', fromLocal: true },
          emnapiVersion,
        ),
      )
      t.is(scopedPackageJson.dependencies['@napi-rs/async-runtime'], '^0.3.1')
      t.deepEqual(registryServer.requests, ['/npm/@napi-rs/async-runtime'])
    } finally {
      await registryServer.close()
    }
  },
)

test.serial(
  'should skip local @napi-rs/wasm-runtime when peerDependencies conflict with emnapi and fall back to registry',
  async (t) => {
    const { tmpDir, packageJsonPath } = t.context
    const registryServer = await startRegistryServer({
      'dist-tags': {
        latest: '1.2.7',
      },
    })

    process.env.npm_config_registry = `${registryServer.origin}/npm`

    const emnapiVersion: string = require('emnapi/package.json').version
    const conflictingPeerRange = emnapiVersion.startsWith('1.')
      ? '2.0.0-beta.2'
      : emnapiVersion === '2.0.0-beta.2'
        ? '^1.7.1'
        : '^1.7.1 || 2.0.0-beta.2'

    const wasmRuntimeDir = join(
      tmpDir,
      'node_modules',
      '@napi-rs',
      'wasm-runtime',
    )
    await mkdir(wasmRuntimeDir, { recursive: true })
    await writeFile(
      join(wasmRuntimeDir, 'package.json'),
      JSON.stringify({
        name: '@napi-rs/wasm-runtime',
        version: '1.2.6',
        peerDependencies: {
          '@emnapi/core': conflictingPeerRange,
          '@emnapi/runtime': conflictingPeerRange,
        },
        exports: {
          '.': {
            import: './runtime.js',
            require: './runtime.cjs',
          },
        },
      }),
    )
    await writeFile(
      join(wasmRuntimeDir, 'runtime.cjs'),
      'module.exports = {}\n',
    )

    await writeFile(
      packageJsonPath,
      JSON.stringify({
        name: 'test-incompatible-local-wasm-runtime',
        version: '1.0.0',
        napi: {
          binaryName: 'test-incompatible-local-wasm-runtime',
          targets: ['wasm32-wasip1'],
        },
      }),
    )

    try {
      await createNpmDirs({
        cwd: tmpDir,
        packageJsonPath: 'package.json',
      })

      const scopedPackageJson = JSON.parse(
        await readFile(
          join(tmpDir, 'npm', 'wasm32-wasip1', 'package.json'),
          'utf-8',
        ),
      )
      t.is(scopedPackageJson.dependencies['@napi-rs/wasm-runtime'], '~1.2.7')
      t.deepEqual(registryServer.requests, ['/npm/@napi-rs/wasm-runtime'])
    } finally {
      await registryServer.close()
    }
  },
)

test.serial(
  'should skip legacy local @napi-rs/wasm-runtime without peerDependencies and fall back to registry',
  async (t) => {
    const { tmpDir, packageJsonPath } = t.context
    const registryServer = await startRegistryServer({
      'dist-tags': {
        latest: '1.2.7',
      },
    })

    process.env.npm_config_registry = `${registryServer.origin}/npm`

    // Simulate a hoisted legacy @napi-rs/wasm-runtime@0.2.4 that declares v1
    // dependencies on @emnapi/core and @emnapi/runtime instead of peerDependencies.
    const wasmRuntimeDir = join(
      tmpDir,
      'node_modules',
      '@napi-rs',
      'wasm-runtime',
    )
    await mkdir(wasmRuntimeDir, { recursive: true })
    await writeFile(
      join(wasmRuntimeDir, 'package.json'),
      JSON.stringify({
        name: '@napi-rs/wasm-runtime',
        version: '0.2.4',
        dependencies: {
          '@emnapi/core': '^1.1.0',
          '@emnapi/runtime': '^1.1.0',
        },
      }),
    )

    await writeFile(
      packageJsonPath,
      JSON.stringify({
        name: 'test-legacy-local-wasm-runtime',
        version: '1.0.0',
        napi: {
          binaryName: 'test-legacy-local-wasm-runtime',
          targets: ['wasm32-wasip1'],
        },
      }),
    )

    try {
      await createNpmDirs({
        cwd: tmpDir,
        packageJsonPath: 'package.json',
      })

      const scopedPackageJson = JSON.parse(
        await readFile(
          join(tmpDir, 'npm', 'wasm32-wasip1', 'package.json'),
          'utf-8',
        ),
      )
      t.is(scopedPackageJson.dependencies['@napi-rs/wasm-runtime'], '~1.2.7')
      t.deepEqual(registryServer.requests, ['/npm/@napi-rs/wasm-runtime'])
    } finally {
      await registryServer.close()
    }
  },
)

test('should write an ESM wasm32-emscripten package without @napi-rs/wasm-runtime', async (t) => {
  const { tmpDir, packageJsonPath } = t.context
  const writeConfig = (napi: Record<string, unknown>) =>
    writeFile(
      packageJsonPath,
      JSON.stringify({ name: '@test/emscripten-demo', version: '1.0.0', napi }),
    )
  const readManifest = async () =>
    JSON.parse(
      await readFile(
        join(tmpDir, 'npm', 'wasm32-emscripten', 'package.json'),
        'utf8',
      ),
    )

  await writeConfig({
    binaryName: 'demo',
    targets: ['wasm32-unknown-emscripten', 'x86_64-unknown-linux-gnu'],
  })
  await createNpmDirs({ cwd: tmpDir })
  const manifest = await readManifest()
  t.is(manifest.name, '@test/emscripten-demo-wasm32-emscripten')
  t.is(manifest.type, 'module')
  t.is(manifest.main, 'demo.emscripten.mjs')
  t.is(manifest.types, 'demo.emscripten.d.mts')
  // The default `node` environment has no browser glue, so no browser entry.
  t.is(manifest.browser, undefined)
  t.is(manifest.exports['.'].browser, undefined)
  t.false('cpu' in manifest)
  for (const file of [
    'demo.wasm32-emscripten.wasm',
    'demo.wasm32-emscripten.mjs',
    'demo.emscripten.mjs',
    'demo.emscripten-deferred.js',
  ]) {
    t.true(manifest.files.includes(file), file)
  }
  t.false(manifest.files.includes('demo.emscripten-browser.js'))
  t.is(manifest.exports['./workerd'].default, './demo.emscripten-deferred.js')
  t.is(manifest.exports['./wasm.wasm'].default, './demo.wasm32-emscripten.wasm')
  t.truthy(manifest.dependencies['@emnapi/runtime'])
  t.is(manifest.dependencies['@napi-rs/wasm-runtime'], undefined)

  await writeConfig({
    binaryName: 'demo',
    targets: ['wasm32-unknown-emscripten'],
    wasm: { emscripten: { environment: 'web,worker' } },
  })
  await createNpmDirs({ cwd: tmpDir })
  const webManifest = await readManifest()
  t.is(webManifest.browser, 'demo.emscripten-browser.js')
  t.is(webManifest.exports['.'].browser, './demo.emscripten-browser.js')
  t.true(webManifest.files.includes('demo.emscripten-browser.js'))
})

import test from 'ava'

import {
  createCjsBinding,
  createEsmBinding,
  stripSemverBuildMetadata,
} from '../../templates/js-binding.js'
import { assertValidJS, ROOT_CJS_STAMP_CALL } from './helpers.js'

// The CJS binding loader ships inside published packages whose `engines`
// can declare support for old Node versions (e.g. `>= 10`). It must therefore
// avoid syntax/APIs newer than what those runtimes support:
//   - `require('node:*')` — the `node:` scheme in CommonJS `require()` is only
//     available on Node >= 14.18 / 16.
//   - optional chaining (`?.`) and nullish coalescing (`??`) — Node >= 14.
//   - the `new Error(message, { cause })` options form — Node < 16.9 ignores
//     the second argument, dropping the load-error chain; assign
//     `error.cause` instead.
const cjsBindingCases: Array<{ name: string; code: string }> = [
  {
    name: 'default',
    code: createCjsBinding('test', '@scope/test', ['sum', 'sub']),
  },
  {
    name: 'with version check',
    code: createCjsBinding('test', '@scope/test', ['sum', 'sub'], '1.0.0'),
  },
  {
    name: 'with semver build metadata',
    code: createCjsBinding(
      'test',
      '@scope/test',
      ['sum', 'sub'],
      '1.2.3-rc.1+commit.abc',
    ),
  },
]

// Matches a `node:` builtin scheme in either a `require('node:fs')` or an
// `import ... from 'node:module'` specifier.
const NODE_SCHEME_RE = /['"]node:/

for (const { name, code } of cjsBindingCases) {
  test(`createCjsBinding is Node 12 compatible: ${name}`, (t) => {
    assertValidJS(t, code, name)
    t.false(
      NODE_SCHEME_RE.test(code),
      'CJS loader must not use the node: scheme (unsupported on Node < 14.18/16 for require())',
    )
    t.false(code.includes('?.'), 'CJS loader must not use optional chaining')
    t.false(code.includes('??'), 'CJS loader must not use nullish coalescing')
    t.false(
      /\bcause:/.test(code),
      'CJS loader must not pass `{ cause }` to the Error constructor (ignored on Node < 16.9); assign `error.cause` instead',
    )
  })
}

// Runs the generated CJS loader against a fake host, so platform branches can
// be exercised without the matching OS or a built `.node` file.
function loadCjsBindingOn(
  code: string,
  platform: string,
  arch: string,
  available: string[],
) {
  const attempted: string[] = []
  const binding = { sum: () => 3 }
  const fakeRequire = (id: string) => {
    if (id === 'fs') {
      return {
        readFileSync: () => {
          throw new Error('ENOENT')
        },
      }
    }
    attempted.push(id)
    if (available.includes(id)) {
      return binding
    }
    throw new Error(`Cannot find module '${id}'`)
  }
  const module = { exports: {} as Record<string, unknown> }
  new Function('require', 'module', 'exports', 'process', code)(
    fakeRequire,
    module,
    module.exports,
    { platform, arch, env: {} },
  )
  return { exports: module.exports, attempted }
}

for (const arch of ['x64', 'arm64']) {
  const code = createCjsBinding('test', '@scope/test', ['sum'])

  test(`createCjsBinding loads the local FreeBSD ${arch} binding`, (t) => {
    const { exports, attempted } = loadCjsBindingOn(code, 'freebsd', arch, [
      `./test.freebsd-${arch}.node`,
    ])
    t.deepEqual(attempted, [`./test.freebsd-${arch}.node`])
    t.is((exports.sum as () => number)(), 3)
    t.is(exports.__napiBindingTarget, 'native')
  })

  test(`createCjsBinding falls back to the FreeBSD ${arch} package`, (t) => {
    const { exports, attempted } = loadCjsBindingOn(code, 'freebsd', arch, [
      `@scope/test-freebsd-${arch}`,
    ])
    t.deepEqual(attempted, [
      `./test.freebsd-${arch}.node`,
      `@scope/test-freebsd-${arch}`,
    ])
    t.is((exports.sum as () => number)(), 3)
  })
}

test('createCjsBinding uses one statement dialect', (t) => {
  const code = createCjsBinding('test', '@scope/test', ['sum'], '1.0.0', [
    'wasm32-wasi',
  ])
  t.false(
    code.includes('NAPI_RS_NATIVE_LIBRARY_PATH);'),
    'native library require must not use a leftover semicolon',
  )
  t.true(code.includes("const __napiWasiFlavors = ['wasm32-wasi']"))
  t.false(code.includes('"wasm32-wasi"'))
  t.true(code.includes("return require('./test.win32-x64-gnu.node')"))
  const win32Gnu = code.slice(
    code.indexOf("process.arch === 'x64'"),
    code.indexOf("process.arch === 'ia32'"),
  )
  t.true(
    win32Gnu.includes("          return require('./test.win32-x64-gnu.node')"),
    'win32-x64 gnu local require must be indented inside try',
  )
})

test('the root CommonJS loader stamps before it aliases the addon', (t) => {
  // The guard is safe against an addon accessor — `hasOwnProperty` and a read —
  // but an assignment is not: a `#[napi(module_exports)]` hook can expose a
  // getter reporting the value about to be stamped and a setter that throws.
  // So the lexer-visible assignment has to land on the loader's own
  // `module.exports`, while it is still the original object.
  const cjs = createCjsBinding('test', '@scope/test', ['sum'], '1.0.0')
  assertValidJS(t, cjs, 'root cjs stamp before alias')
  const stamp = cjs.indexOf(ROOT_CJS_STAMP_CALL)
  t.true(stamp > -1, 'the root loader must stamp through the guard')
  t.true(
    stamp < cjs.indexOf('\nmodule.exports = nativeBinding'),
    'the stamp must precede the alias, or it assigns onto the addon',
  )
  // the guard still stamps the object the loader hands out
  t.false(cjs.includes('__napiStampBindingTarget(module.exports,'))
  // The loader's own comment has to say the same: that assignment always
  // succeeds, and the alias on the next line is what discards it.
  t.false(
    cjs.includes('is a silent no-op'),
    'the assignment is not a no-op; its target is extensible',
  )
  t.true(
    cjs.includes('The assignment itself always succeeds'),
    'the root CommonJS loader must not call its own assignment a no-op',
  )
  t.true(
    cjs.includes('own, still extensible `module.exports`'),
    'the root CommonJS loader must name its real assignment target',
  )
})

test('native loaders export the artifact that actually loaded', (t) => {
  const flavors = ['wasm32-wasi', 'wasm32-wasip1']
  const cjs = createCjsBinding('test', '@scope/test', ['sum'], '1.0.0', flavors)
  assertValidJS(t, cjs, 'cjs binding target')
  t.true(cjs.includes("let __napiLoadedBindingTarget = 'native'"))
  t.true(cjs.includes(ROOT_CJS_STAMP_CALL))
  // one assignment per candidate: 2 flavors x (local loader + flavor package)
  for (const flavor of flavors) {
    t.is(
      cjs.split(`__napiLoadedBindingTarget = '${flavor}'`).length - 1,
      2,
      `${flavor} must be recorded on both its local and package candidates`,
    )
  }
  // the target is never read back off the WASI module
  t.false(cjs.includes('wasiBinding.__napiBindingTarget'))

  const esm = createEsmBinding('test', '@scope/test', ['sum'], '1.0.0', flavors)
  assertValidJS(t, esm, 'esm binding target')
  t.true(
    esm.includes(
      'export const __napiBindingTarget = __napiLoadedBindingTarget',
    ),
  )
  // zero-ident packages take the `export default` branch and must keep it
  const esmNoIdents = createEsmBinding(
    'test',
    '@scope/test',
    [],
    '1.0.0',
    flavors,
  )
  assertValidJS(t, esmNoIdents, 'esm binding target without idents')
  t.true(
    esmNoIdents.includes(
      'export const __napiBindingTarget = __napiLoadedBindingTarget',
    ),
  )
})

test('a napi export may not shadow __napiBindingTarget', (t) => {
  t.throws(
    () => createEsmBinding('test', '@scope/test', ['__napiBindingTarget']),
    {
      message: /reserved by the generated binding loader/,
    },
  )
  t.throws(
    () => createCjsBinding('test', '@scope/test', ['__napiBindingTarget']),
    {
      message: /reserved by the generated binding loader/,
    },
  )
})

test('NAPI_RS_NATIVE_LIBRARY_PATH keeps the flavor its override reports', (t) => {
  const adoption = `__napiLoadedBindingTarget =
        overrideBinding && typeof overrideBinding.__napiBindingTarget === 'string'
          ? overrideBinding.__napiBindingTarget
          : 'native'`
  for (const [name, code] of [
    ['cjs', createCjsBinding('test', '@scope/test', ['sum'], '1.0.0')],
    ['esm', createEsmBinding('test', '@scope/test', ['sum'], '1.0.0')],
  ] as const) {
    assertValidJS(t, code, `${name} override binding target`)
    t.true(code.includes(adoption), `${name} must adopt the override's target`)
    // the override result must not be returned before it is inspected
    t.false(
      code.includes('return require(process.env.NAPI_RS_NATIVE_LIBRARY_PATH)'),
      `${name} must bind the override before returning it`,
    )
  }
})

test('the root loaders take over a WASI flavor only from a binding swapped in after their chain', (t) => {
  // #3624: downstream WebContainer patches insert a fallback in front of the
  // FIRST `\nif (!nativeBinding) {`. The step has to run after that point and
  // before the target is stamped or exported.
  const ANCHOR = '\nif (!nativeBinding) {'
  const STEP = 'nativeBinding !== __napiRequiredNativeBinding'
  const ESM_EXPORT =
    'export const __napiBindingTarget = __napiLoadedBindingTarget'
  for (const [name, code, consumer] of [
    [
      'cjs',
      createCjsBinding('test', '@scope/test', ['sum'], '1.0.0'),
      ROOT_CJS_STAMP_CALL,
    ],
    [
      'esm',
      createEsmBinding('test', '@scope/test', ['sum'], '1.0.0'),
      ESM_EXPORT,
    ],
    [
      'esm without idents',
      createEsmBinding('test', '@scope/test', [], '1.0.0'),
      ESM_EXPORT,
    ],
  ] as const) {
    assertValidJS(t, code, `${name} binding target take-over`)
    t.is(code.split(ANCHOR).length - 1, 1, `${name} keeps one patch anchor`)
    t.is(code.split(STEP).length - 1, 1, `${name} takes over in one place`)
    t.true(
      code.indexOf(ANCHOR) < code.indexOf(STEP),
      `${name} must run after anything patched in front of the anchor`,
    )
    t.true(
      code.indexOf(STEP) < code.indexOf(consumer),
      `${name} must run before the target is stamped or exported`,
    )
    // every generated native load is recorded right after it, so a native
    // addon whose hook claims a flavor name is never taken over
    const loads = code.split('nativeBinding = requireNative()').length - 1
    t.is(loads, 2, `${name} has two generated native loads`)
    t.is(
      code.split(
        /nativeBinding = requireNative\(\)\n *__napiRequiredNativeBinding = nativeBinding\n/,
      ).length - 1,
      loads,
      `${name} must record every generated native load`,
    )
    // an own data property, a flavor its own WASI chain can report, read back
    // the same
    t.true(
      code.includes(
        "Object.getOwnPropertyDescriptor(\n      nativeBinding,\n      '__napiBindingTarget',\n    )",
      ),
      `${name} reads the descriptor, so no addon getter runs`,
    )
    t.true(
      code.includes(
        '__napiWasiFlavors.indexOf(__napiBindingTargetDescriptor.value) !== -1',
      ),
      `${name} takes over only a flavor its own WASI chain can report`,
    )
    t.true(
      code.includes(
        'nativeBinding.__napiBindingTarget === __napiBindingTargetDescriptor.value',
      ),
      `${name} takes over only a value the stamp will read back`,
    )
    t.false(
      /nativeBinding\.__napiBindingTarget\s*=[^=]/.test(code),
      `${name} never writes onto the binding outside the stamp helper`,
    )
  }
})

test('createEsmBinding is Node 12 compatible', (t) => {
  const code = createEsmBinding('test', '@scope/test', ['sum'])
  assertValidJS(t, code, 'esm')
  t.false(
    NODE_SCHEME_RE.test(code),
    'ESM loader must not use the node: scheme (incl. `import ... from "node:module"`)',
  )
  t.false(code.includes('?.'), 'ESM loader must not use optional chaining')
  t.false(code.includes('??'), 'ESM loader must not use nullish coalescing')
})

test('createEsmBinding builds native addon loading on portable ESM primitives', (t) => {
  const code = createEsmBinding('test', '@scope/test', ['sum'])
  assertValidJS(t, code, 'esm')
  t.true(
    code.includes(`import { createRequire } from 'module'`),
    'ESM loader must import createRequire so native .node addons can be loaded without the CommonJS `require` global',
  )
  t.true(
    code.includes('const require = createRequire(import.meta.url)'),
    'ESM loader must derive `require` from the current module, not rely on a CommonJS global',
  )
  // `@napi-rs/cli` is a valid Node package but is not running under Deno. Deno
  // rejects `URL.pathname` treated as a filesystem path, which is exactly how a
  // `__dirname` built from `new URL('.', import.meta.url).pathname` behaves on
  // Windows (percent-encoded, forward-slash separated). The ESM native loader
  // never used `__dirname` anyway, so it must not emit that construct at all.
  t.false(
    /new URL\(['"]\.['"], import\.meta\.url\)\.pathname/.test(code),
    'ESM loader must not treat URL.pathname as a filesystem path',
  )
})

test('stripSemverBuildMetadata ignores SemVer 2.0 build metadata', (t) => {
  t.is(stripSemverBuildMetadata('1.2.3-rc.1+commit.abc'), '1.2.3-rc.1')
  t.is(stripSemverBuildMetadata('1.2.3+20130313144700'), '1.2.3')
  t.is(stripSemverBuildMetadata('1.2.3-rc.1'), '1.2.3-rc.1')
  t.is(stripSemverBuildMetadata('1.2.3'), '1.2.3')
  t.is(stripSemverBuildMetadata('+leading'), '+leading')
})

test('generated loaders ignore semver +build metadata in NAPI_RS_ENFORCE_VERSION_CHECK', (t) => {
  let packageJsonReads = 0
  const runNativeLoader = (
    bakedVersion: string,
    bindingPackageVersion: string,
    env: Record<string, string> = { NAPI_RS_ENFORCE_VERSION_CHECK: '1' },
  ) => {
    const code = createCjsBinding(
      'test',
      '@scope/test',
      ['sum'],
      bakedVersion,
      ['wasm32-wasip1'],
    )
    assertValidJS(t, code, `native ${bakedVersion} vs ${bindingPackageVersion}`)
    const binding = { sum: () => 42 }
    const fakeRequire = Object.assign(
      (id: string) => {
        if (id === 'fs') {
          return {
            readFileSync: () => {
              throw new Error('ENOENT')
            },
          }
        }
        if (id === '@scope/test-darwin-arm64') {
          return binding
        }
        if (id === '@scope/test-darwin-arm64/package.json') {
          packageJsonReads++
          return { version: bindingPackageVersion }
        }
        if (id === '@scope/test-wasm32-wasip1') {
          return binding
        }
        if (id === '@scope/test-wasm32-wasip1/package.json') {
          return { version: bindingPackageVersion }
        }
        const error = new Error(`Cannot find module '${id}'`) as Error & {
          code: string
        }
        error.code = 'MODULE_NOT_FOUND'
        throw error
      },
      {
        resolve: (id: string) => {
          if (
            id === '@scope/test-wasm32-wasip1' ||
            id === '@scope/test-wasm32-wasip1/package.json'
          ) {
            return id
          }
          const error = new Error(`Cannot find module '${id}'`) as Error & {
            code: string
          }
          error.code = 'MODULE_NOT_FOUND'
          throw error
        },
      },
    )
    const mod = { exports: {} as Record<string, unknown> }
    new Function('require', 'module', 'exports', 'process', code)(
      fakeRequire,
      mod,
      mod.exports,
      { platform: 'darwin', arch: 'arm64', env },
    )
    return mod.exports
  }

  // Native: build metadata on expected, installed, or both matches
  t.is(
    (
      runNativeLoader('1.2.3-rc.1+commit.abc', '1.2.3-rc.1').sum as () => number
    )(),
    42,
  )
  t.is(
    (
      runNativeLoader('1.2.3-rc.1', '1.2.3-rc.1+commit.def').sum as () => number
    )(),
    42,
  )
  t.is(
    (
      runNativeLoader('1.2.3-rc.1+commit.abc', '1.2.3-rc.1+commit.def')
        .sum as () => number
    )(),
    42,
  )
  // Native: real prerelease mismatch still throws (check the error chain)
  const nativeMismatch = t.throws(() =>
    runNativeLoader('1.2.3-rc.1+commit.abc', '1.2.3-rc.2'),
  )
  const collectCauseMessages = (err: unknown): string[] => {
    const messages: string[] = []
    let current: unknown = err
    while (current instanceof Error) {
      messages.push(current.message)
      current = (current as Error & { cause?: unknown }).cause
    }
    return messages
  }
  t.true(
    collectCauseMessages(nativeMismatch).some((message) =>
      /Native binding package version mismatch, expected 1\.2\.3-rc\.1 but got 1\.2\.3-rc\.2/.test(
        message,
      ),
    ),
  )

  // WASI fallback: build metadata matches, real mismatch throws
  const wasiEnv = {
    NAPI_RS_ENFORCE_VERSION_CHECK: '1',
    NAPI_RS_FORCE_WASI: 'error',
  }
  t.is(
    (
      runNativeLoader('1.2.3-rc.1+commit.abc', '1.2.3-rc.1', wasiEnv)
        .sum as () => number
    )(),
    42,
  )
  t.is(
    (
      runNativeLoader('1.2.3-rc.1', '1.2.3-rc.1+commit.def', wasiEnv)
        .sum as () => number
    )(),
    42,
  )
  const wasiMismatch = t.throws(() =>
    runNativeLoader('1.2.3-rc.1+commit.abc', '1.2.3-rc.2', wasiEnv),
  )
  t.regex(
    String((wasiMismatch?.cause as Error | undefined)?.message ?? ''),
    /WASI binding package version mismatch, expected 1\.2\.3-rc\.1 but got 1\.2\.3-rc\.2/,
  )

  // Without the env var the binding's package.json is never read
  packageJsonReads = 0
  t.is((runNativeLoader('1.2.3', '9.9.9', {}).sum as () => number)(), 42)
  t.is(packageJsonReads, 0)

  // ESM loader bakes stripped version and includes the runtime strip helper
  const esm = createEsmBinding(
    'test',
    '@scope/test',
    ['sum'],
    '1.2.3-rc.1+commit.abc',
    ['wasm32-wasip1'],
  )
  assertValidJS(t, esm, 'esm with build metadata')
  t.false(esm.includes('+commit.abc'))
  t.true(
    esm.includes(
      "__napiStripBuildMetadata(bindingPackageVersion) !== '1.2.3-rc.1'",
    ),
  )
})

test('declarative fallbackBinding supports string shorthand, processVersion guard, Node 12 syntax, errors, and __napiBindingTarget adoption', (t) => {
  const ANCHOR = '\nif (!nativeBinding) {'
  // Omitting fallbackBinding stays byte-for-byte identical.
  t.is(
    createCjsBinding('test', '@scope/test', ['sum'], '1.0.0', ['wasm32-wasi']),
    createCjsBinding(
      'test',
      '@scope/test',
      ['sum'],
      '1.0.0',
      ['wasm32-wasi'],
      undefined,
      undefined,
    ),
  )
  t.is(
    createEsmBinding('test', '@scope/test', ['sum'], '1.0.0', ['wasm32-wasi']),
    createEsmBinding(
      'test',
      '@scope/test',
      ['sum'],
      '1.0.0',
      ['wasm32-wasi'],
      undefined,
      undefined,
    ),
  )

  for (const fallback of [
    './fallback-binding.cjs',
    {
      specifier: './webcontainer-fallback.cjs',
      processVersion: 'webcontainer',
    },
  ] as const) {
    for (const [label, code] of [
      [
        'cjs',
        createCjsBinding(
          'test',
          '@scope/test',
          ['sum'],
          '1.0.0',
          ['wasm32-wasi', 'wasm32-wasip1'],
          undefined,
          fallback,
        ),
      ],
      [
        'esm',
        createEsmBinding(
          'test',
          '@scope/test',
          ['sum'],
          '1.0.0',
          ['wasm32-wasi', 'wasm32-wasip1'],
          undefined,
          fallback,
        ),
      ],
    ] as const) {
      assertValidJS(t, code, `${label} fallbackBinding`)
      t.is(
        code.split(ANCHOR).length - 1,
        1,
        `${label} must preserve a single '\\nif (!nativeBinding) {' anchor`,
      )
      t.false(
        NODE_SCHEME_RE.test(code),
        `${label} must remain free of node: specifiers`,
      )
      t.false(code.includes('?.'), `${label} must not use optional chaining`)
      t.false(code.includes('??'), `${label} must not use nullish coalescing`)
    }
  }

  const runCjs = ({
    fallbackBinding,
    fallbackImpl,
    versions = {},
  }: {
    fallbackBinding: string | { specifier: string; processVersion?: string }
    fallbackImpl: () => unknown
    versions?: Record<string, string>
  }) => {
    const code = createCjsBinding(
      'test',
      '@scope/test',
      ['sum'],
      '1.0.0',
      ['wasm32-wasi', 'wasm32-wasip1'],
      undefined,
      fallbackBinding,
    )
    const specifier =
      typeof fallbackBinding === 'string'
        ? fallbackBinding
        : fallbackBinding.specifier
    const fakeRequire = Object.assign(
      (id: string) => {
        if (id === 'fs') {
          return {
            readFileSync: () => {
              throw new Error('ENOENT')
            },
          }
        }
        if (id === specifier) {
          return fallbackImpl()
        }
        const error = new Error(`Cannot find module '${id}'`) as Error & {
          code: string
        }
        error.code = 'MODULE_NOT_FOUND'
        throw error
      },
      {
        resolve: (id: string) => {
          const error = new Error(`Cannot find module '${id}'`) as Error & {
            code: string
          }
          error.code = 'MODULE_NOT_FOUND'
          throw error
        },
      },
    )
    const mod = { exports: {} as Record<string, unknown> }
    new Function('require', 'module', 'exports', 'process', code)(
      fakeRequire,
      mod,
      mod.exports,
      { platform: 'darwin', arch: 'arm64', env: {}, versions },
    )
    return mod.exports
  }

  // String shorthand runs unconditionally when native/WASI fail and adopts __napiBindingTarget.
  const loadedFromString = runCjs({
    fallbackBinding: './fallback.cjs',
    fallbackImpl: () => ({
      sum: () => 99,
      __napiBindingTarget: 'wasm32-wasip1',
    }),
  })
  t.is((loadedFromString.sum as () => number)(), 99)
  t.is(loadedFromString.__napiBindingTarget, 'wasm32-wasip1')

  // processVersion guard skips fallback when version is missing and runs it when truthy.
  let called = 0
  const skippedErr = t.throws(() =>
    runCjs({
      fallbackBinding: {
        specifier: './wc-fallback.cjs',
        processVersion: 'webcontainer',
      },
      fallbackImpl: () => {
        called += 1
        return { sum: () => 1 }
      },
      versions: {},
    }),
  )
  t.is(called, 0)
  t.truthy(skippedErr)

  const loadedFromWc = runCjs({
    fallbackBinding: {
      specifier: './wc-fallback.cjs',
      processVersion: 'webcontainer',
    },
    fallbackImpl: () => {
      called += 1
      return { sum: () => 7, __napiBindingTarget: 'wasm32-wasi' }
    },
    versions: { webcontainer: '1.0.0' },
  })
  t.is(called, 1)
  t.is((loadedFromWc.sum as () => number)(), 7)
  t.is(loadedFromWc.__napiBindingTarget, 'wasm32-wasi')

  // Fallback returning null falls through to load failure; throwing records into loadErrors.
  t.throws(() =>
    runCjs({
      fallbackBinding: './null-fallback.cjs',
      fallbackImpl: () => null,
    }),
  )
  const fallbackThrow = t.throws(() =>
    runCjs({
      fallbackBinding: './throw-fallback.cjs',
      fallbackImpl: () => {
        throw new Error('custom fallback boom')
      },
    }),
  )
  t.regex(
    String((fallbackThrow?.cause as Error | undefined)?.message ?? ''),
    /custom fallback boom/,
  )

  // ESM loader also adopts __napiBindingTarget from fallbackBinding.
  const esmCode = createEsmBinding(
    'test',
    '@scope/test',
    ['sum'],
    '1.0.0',
    ['wasm32-wasip1'],
    undefined,
    { specifier: './wc-fallback.cjs', processVersion: 'webcontainer' },
  )
  const esmBody = esmCode
    .replace("import { createRequire } from 'module'\n", '')
    .replace('const require = createRequire(import.meta.url)\n', '')
    .replace(
      'const { sum } = nativeBinding\nexport { sum }\nexport const __napiBindingTarget = __napiLoadedBindingTarget\n',
      'return { sum: nativeBinding.sum, __napiBindingTarget: __napiLoadedBindingTarget }\n',
    )
  const esmOut = new Function('require', 'process', esmBody)(
    Object.assign(
      (id: string) => {
        if (id === 'fs') {
          return {
            readFileSync: () => {
              throw new Error('ENOENT')
            },
          }
        }
        if (id === './wc-fallback.cjs') {
          return { sum: () => 123, __napiBindingTarget: 'wasm32-wasip1' }
        }
        const error = new Error(`Cannot find module '${id}'`) as Error & {
          code: string
        }
        error.code = 'MODULE_NOT_FOUND'
        throw error
      },
      {
        resolve: (id: string) => {
          const error = new Error(`Cannot find module '${id}'`) as Error & {
            code: string
          }
          error.code = 'MODULE_NOT_FOUND'
          throw error
        },
      },
    ),
    {
      platform: 'darwin',
      arch: 'arm64',
      env: {},
      versions: { webcontainer: '1' },
    },
  )
  t.is(esmOut.sum(), 123)
  t.is(esmOut.__napiBindingTarget, 'wasm32-wasip1')
})

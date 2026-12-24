import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs'
import { mkdir, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join, dirname } from 'node:path'
import { join as posixJoin } from 'node:path/posix'

import type { ExecutionContext } from 'ava'

import {
  napiCrossToolchainEnvs,
  resolveNapiCrossHostTriple,
  validateCrossCompileFlags,
  validateNapiCrossSupport,
} from '../build.js'
import { getSystemDefaultTarget } from '../../utils/index.js'

import { test } from './_build-context.js'

test('validateCrossCompileFlags rejects combining two cross-compilation mechanisms', (t) => {
  t.throws(
    () => validateCrossCompileFlags({ useCross: true, crossCompile: true }),
    { message: /`--use-cross`.+`--cross-compile`.+cannot be used together/ },
  )
  t.throws(
    () => validateCrossCompileFlags({ useCross: true, useNapiCross: true }),
    { message: /`--use-cross`.+`--use-napi-cross`.+cannot be used together/ },
  )
  t.throws(
    () => validateCrossCompileFlags({ useNapiCross: true, crossCompile: true }),
    {
      message: /`--use-napi-cross`.+`--cross-compile`.+cannot be used together/,
    },
  )
  t.throws(
    () =>
      validateCrossCompileFlags({
        useCross: true,
        useNapiCross: true,
        crossCompile: true,
      }),
    {
      message:
        /`--use-cross`.+`--use-napi-cross`.+`--cross-compile`.+cannot be used together/,
    },
  )
})

test('validateCrossCompileFlags allows a single cross-compilation mechanism', (t) => {
  t.notThrows(() => validateCrossCompileFlags({}))
  t.notThrows(() => validateCrossCompileFlags({ useCross: true }))
  t.notThrows(() => validateCrossCompileFlags({ crossCompile: true }))
  t.notThrows(() => validateCrossCompileFlags({ useNapiCross: true }))
})

test('validateCrossCompileFlags rejects windows-gnu targets with `--cross-compile`', (t) => {
  const windowsGnuError =
    /`--cross-compile` \(`-x`\) does not support the target x86_64-pc-windows-gnu/
  // `cargo-xwin` is only used on non-Windows hosts, where it silently
  // no-ops for `windows-gnu` targets, so the combination must be rejected.
  const gnuError = t.throws(
    () =>
      validateCrossCompileFlags(
        { crossCompile: true, target: 'x86_64-pc-windows-gnu' },
        'linux',
      ),
    { message: windowsGnuError },
  )
  // `windows-gnu` links with a mingw-w64 GCC toolchain.
  t.regex(gnuError!.message, /x86_64-w64-mingw32-gcc/)
  t.regex(gnuError!.message, /LIBNODE_PATH/)
  t.regex(gnuError!.message, /x86_64-pc-windows-msvc/)
  t.throws(
    () =>
      validateCrossCompileFlags(
        { crossCompile: true, target: 'x86_64-pc-windows-gnu' },
        'darwin',
      ),
    { message: windowsGnuError },
  )
  // `gnullvm`-flavored triples take the same broken `cargo-xwin` route, but
  // link with an LLVM toolchain (llvm-mingw), not the mingw-w64 GCC one.
  const gnullvmError = t.throws(
    () =>
      validateCrossCompileFlags(
        { crossCompile: true, target: 'x86_64-pc-windows-gnullvm' },
        'linux',
      ),
    {
      message:
        /`--cross-compile` \(`-x`\) does not support the target x86_64-pc-windows-gnullvm/,
    },
  )
  t.regex(gnullvmError!.message, /llvm-mingw/)
  t.notRegex(gnullvmError!.message, /mingw32-gcc/)
  t.regex(gnullvmError!.message, /LIBNODE_PATH/)
  t.regex(gnullvmError!.message, /x86_64-pc-windows-msvc/)
  // The target can also come from `CARGO_BUILD_TARGET`; the check is fully
  // synchronous, so the environment is mutated and restored without any
  // interleaving point another concurrently running test could observe.
  const originalCargoBuildTarget = process.env.CARGO_BUILD_TARGET
  try {
    process.env.CARGO_BUILD_TARGET = 'x86_64-pc-windows-gnu'
    t.throws(() => validateCrossCompileFlags({ crossCompile: true }, 'linux'), {
      message: windowsGnuError,
    })
  } finally {
    if (originalCargoBuildTarget === undefined) {
      delete process.env.CARGO_BUILD_TARGET
    } else {
      process.env.CARGO_BUILD_TARGET = originalCargoBuildTarget
    }
  }
})

test('validateCrossCompileFlags allows `--cross-compile` for non windows-gnu targets', (t) => {
  // MSVC targets are exactly what `cargo-xwin` supports.
  for (const target of [
    'x86_64-pc-windows-msvc',
    'aarch64-pc-windows-msvc',
    'i686-pc-windows-msvc',
    'x86_64-unknown-linux-gnu',
    'aarch64-apple-darwin',
  ]) {
    t.notThrows(() =>
      validateCrossCompileFlags({ crossCompile: true, target }, 'linux'),
    )
  }
  // On a Windows host `--cross-compile` never routes through `cargo-xwin`
  // (it falls back to a plain `cargo build`), so windows-gnu stays allowed.
  t.notThrows(() =>
    validateCrossCompileFlags(
      { crossCompile: true, target: 'x86_64-pc-windows-gnu' },
      'win32',
    ),
  )
  // Without `--cross-compile` the target is none of this check's business.
  t.notThrows(() =>
    validateCrossCompileFlags({ target: 'x86_64-pc-windows-gnu' }, 'linux'),
  )
})

test('validateCrossCompileFlags rejects custom target spec files with `--cross-compile`', (t) => {
  // Neither `cargo zigbuild` nor `cargo xwin` can consume a `--target
  // *.json` spec; only a plain `cargo build` can.
  for (const target of ['my-target.json', 'targets/mips64-custom.json']) {
    t.throws(
      () => validateCrossCompileFlags({ crossCompile: true, target }, 'linux'),
      { message: /does not support custom target spec files/ },
    )
    t.throws(
      () => validateCrossCompileFlags({ crossCompile: true, target }, 'win32'),
      { message: /does not support custom target spec files/ },
    )
    // Plain builds take the spec file verbatim.
    t.notThrows(() => validateCrossCompileFlags({ target }, 'linux'))
  }
})

test('validateCrossCompileFlags rejects versioned Windows targets with `--cross-compile`', (t) => {
  // Windows targets never reach `cargo zigbuild` — the only `-x` route that
  // splits the suffix off `--target`: a non-Windows host runs `cargo xwin
  // build`, a Windows host runs plain `cargo build`, and both forward the
  // spelling to Cargo verbatim.
  const versioned =
    /does not support the versioned target x86_64-pc-windows-msvc\.10\.0/
  for (const host of ['linux', 'darwin', 'win32']) {
    t.throws(
      () =>
        validateCrossCompileFlags(
          { crossCompile: true, target: 'x86_64-pc-windows-msvc.10.0' },
          host,
        ),
      { message: versioned },
    )
  }
  // The unversioned MSVC triple stays allowed everywhere.
  for (const host of ['linux', 'darwin', 'win32']) {
    t.notThrows(() =>
      validateCrossCompileFlags(
        { crossCompile: true, target: 'x86_64-pc-windows-msvc' },
        host,
      ),
    )
  }
  // A versioned non-Windows target does reach `cargo zigbuild`, which knows
  // how to split it.
  t.notThrows(() =>
    validateCrossCompileFlags(
      { crossCompile: true, target: 'x86_64-unknown-linux-gnu.2.27' },
      'linux',
    ),
  )
})

test('validateCrossCompileFlags rejects watch mode combined with cross builds', (t) => {
  t.throws(() => validateCrossCompileFlags({ watch: true, useCross: true }), {
    message: /`--watch` cannot be used with `--use-cross`/,
  })
  t.throws(
    () => validateCrossCompileFlags({ watch: true, crossCompile: true }),
    { message: /`--watch` cannot be used with `--cross-compile`/ },
  )
  t.notThrows(() => validateCrossCompileFlags({ watch: true }))
  t.notThrows(() =>
    validateCrossCompileFlags({ watch: true, useNapiCross: true }),
  )
})

test('validateNapiCrossSupport rejects unsupported hosts', (t) => {
  t.throws(
    () =>
      validateNapiCrossSupport('aarch64-unknown-linux-gnu', 'darwin', 'arm64'),
    { message: /`--use-napi-cross` requires a Linux x64 or Linux arm64 host/ },
  )
  t.throws(
    () => validateNapiCrossSupport('aarch64-unknown-linux-gnu', 'win32', 'x64'),
    { message: /`--use-napi-cross` requires a Linux x64 or Linux arm64 host/ },
  )
  t.throws(
    () =>
      validateNapiCrossSupport('aarch64-unknown-linux-gnu', 'linux', 'ia32'),
    { message: /`--use-napi-cross` requires a Linux x64 or Linux arm64 host/ },
  )
  t.notThrows(() =>
    validateNapiCrossSupport('aarch64-unknown-linux-gnu', 'linux', 'x64'),
  )
  t.notThrows(() =>
    validateNapiCrossSupport('x86_64-unknown-linux-gnu', 'linux', 'arm64'),
  )
})

test('validateNapiCrossSupport rejects unsupported target triples', (t) => {
  t.throws(
    () => validateNapiCrossSupport('x86_64-unknown-linux-musl', 'linux', 'x64'),
    {
      message:
        /`--use-napi-cross` does not support the target x86_64-unknown-linux-musl/,
    },
  )
  t.throws(
    () =>
      validateNapiCrossSupport('riscv64gc-unknown-linux-gnu', 'linux', 'arm64'),
    {
      message:
        /`--use-napi-cross` does not support the target riscv64gc-unknown-linux-gnu/,
    },
  )
  for (const triple of [
    'x86_64-unknown-linux-gnu',
    'aarch64-unknown-linux-gnu',
    'armv7-unknown-linux-gnueabihf',
    's390x-unknown-linux-gnu',
    'powerpc64le-unknown-linux-gnu',
  ]) {
    t.notThrows(() => validateNapiCrossSupport(triple, 'linux', 'x64'))
    t.notThrows(() => validateNapiCrossSupport(triple, 'linux', 'arm64'))
  }
})

const napiCrossToolchainPath = posixJoin(
  '/home/user/.napi-rs/cross-toolchain/1.0.0',
  'aarch64-unknown-linux-gnu',
)
const napiCrossDownloadedSysroot = join(
  napiCrossToolchainPath,
  'aarch64-unknown-linux-gnu',
  'sysroot',
)

test('napiCrossToolchainEnvs points the build at the downloaded toolchain', (t) => {
  const envs = napiCrossToolchainEnvs(
    napiCrossToolchainPath,
    'aarch64-unknown-linux-gnu',
    { PATH: '/usr/bin' },
  )

  t.is(
    envs.CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER,
    join(napiCrossToolchainPath, 'bin', 'aarch64-unknown-linux-gnu-gcc'),
  )
  t.is(envs.TARGET_SYSROOT, napiCrossDownloadedSysroot)
  t.is(envs.BINDGEN_EXTRA_CLANG_ARGS, `--sysroot=${napiCrossDownloadedSysroot}`)
  t.is(envs.PATH, `${napiCrossToolchainPath}/bin:/usr/bin`)
  // gcc is the default compiler, so no clang-specific flags are set.
  t.is(envs.TARGET_CFLAGS, undefined)
  t.is(envs.TARGET_CXXFLAGS, undefined)
})

test('napiCrossToolchainEnvs respects a user-provided TARGET_SYSROOT', (t) => {
  const envs = napiCrossToolchainEnvs(
    napiCrossToolchainPath,
    'aarch64-unknown-linux-gnu',
    { PATH: '/usr/bin', TARGET_SYSROOT: '/opt/custom-sysroot' },
  )

  // The user's value wins: it is not overridden...
  t.is(envs.TARGET_SYSROOT, undefined)
  // ...and the derived flags use it.
  t.is(envs.BINDGEN_EXTRA_CLANG_ARGS, '--sysroot=/opt/custom-sysroot')
})

test('napiCrossToolchainEnvs treats an empty TARGET_SYSROOT as unset', (t) => {
  // `setEnvIfNotExists` uses falsy semantics (`!process.env[env]`), so a
  // present-but-empty `TARGET_SYSROOT` still gets the downloaded sysroot
  // written to the build environment — the flags derived from the effective
  // sysroot must follow the same rule instead of producing `--sysroot=`.
  const envs = napiCrossToolchainEnvs(
    napiCrossToolchainPath,
    'aarch64-unknown-linux-gnu',
    { PATH: '/usr/bin', TARGET_SYSROOT: '' },
  )

  t.is(envs.TARGET_SYSROOT, napiCrossDownloadedSysroot)
  t.is(envs.BINDGEN_EXTRA_CLANG_ARGS, `--sysroot=${napiCrossDownloadedSysroot}`)
})

test('napiCrossToolchainEnvs derives clang flags from the effective sysroot', (t) => {
  const envs = napiCrossToolchainEnvs(
    napiCrossToolchainPath,
    'aarch64-unknown-linux-gnu',
    {
      PATH: '/usr/bin',
      // Present-but-empty values must fall back to the downloaded sysroot.
      TARGET_SYSROOT: '',
      TARGET_CC: 'clang',
      TARGET_CXX: 'clang++',
      TARGET_CFLAGS: '-O2',
    },
  )

  t.is(
    envs.TARGET_CFLAGS,
    `--sysroot=${napiCrossDownloadedSysroot} --gcc-toolchain=${napiCrossToolchainPath} -O2`,
  )
  t.is(
    envs.TARGET_CXXFLAGS,
    `--sysroot=${napiCrossDownloadedSysroot} --gcc-toolchain=${napiCrossToolchainPath} `,
  )
})

test('napiCrossToolchainEnvs sets a bare toolchain PATH when the env has none', (t) => {
  const envs = napiCrossToolchainEnvs(
    napiCrossToolchainPath,
    'aarch64-unknown-linux-gnu',
    {},
  )

  // No `:undefined` tail when the provided env has no PATH at all.
  t.is(envs.PATH, `${napiCrossToolchainPath}/bin`)
})

test('napiCrossToolchainEnvs recognizes path-qualified, prefixed and versioned clang', (t) => {
  const clangFlags = `--sysroot=${napiCrossDownloadedSysroot} --gcc-toolchain=${napiCrossToolchainPath} `

  for (const [cc, cxx] of [
    ['/usr/bin/clang', '/opt/llvm/bin/clang++'],
    ['aarch64-linux-gnu-clang', 'aarch64-linux-gnu-clang++'],
    ['clang-18', 'clang++-18'],
  ]) {
    const envs = napiCrossToolchainEnvs(
      napiCrossToolchainPath,
      'aarch64-unknown-linux-gnu',
      { PATH: '/usr/bin', TARGET_CC: cc, TARGET_CXX: cxx },
    )

    t.is(envs.TARGET_CFLAGS, clangFlags, `TARGET_CC=${cc}`)
    t.is(envs.TARGET_CXXFLAGS, clangFlags, `TARGET_CXX=${cxx}`)
  }
})

test('napiCrossToolchainEnvs ignores CC/CXX when the toolchain compiler is effective', (t) => {
  // With TARGET_CC/TARGET_CXX unset, the function itself exports the
  // toolchain gcc/g++ as TARGET_CC/TARGET_CXX — and cc-rs prefers TARGET_CC
  // over CC for cross builds (and CC_<target> over CC for host builds, see
  // the host-build tests below), so a clang in CC/CXX never actually runs.
  // Injecting the clang-only `--gcc-toolchain=` flag here would hard-error
  // the gcc that does run.
  const envs = napiCrossToolchainEnvs(
    napiCrossToolchainPath,
    'aarch64-unknown-linux-gnu',
    { PATH: '/usr/bin', CC: '/usr/bin/clang', CXX: '/opt/llvm/bin/clang++' },
  )

  t.true(envs.TARGET_CC.endsWith('-gcc'))
  t.true(envs.TARGET_CXX.endsWith('-g++'))
  t.is(envs.TARGET_CFLAGS, undefined)
  t.is(envs.TARGET_CXXFLAGS, undefined)
})

test('napiCrossToolchainEnvs treats an empty TARGET_CC as unset for clang detection', (t) => {
  // Falsy semantics: a present-but-empty TARGET_CC still gets the toolchain
  // gcc written to the build environment, so the CC fallback must not
  // resurrect clang detection for a compiler that will not run.
  const envs = napiCrossToolchainEnvs(
    napiCrossToolchainPath,
    'aarch64-unknown-linux-gnu',
    { PATH: '/usr/bin', TARGET_CC: '', CC: '/usr/bin/clang' },
  )

  t.is(
    envs.TARGET_CC,
    join(napiCrossToolchainPath, 'bin', 'aarch64-unknown-linux-gnu-gcc'),
  )
  t.is(envs.TARGET_CFLAGS, undefined)
})

test('napiCrossToolchainEnvs lets a user TARGET_CC=clang win over CC=gcc', (t) => {
  const envs = napiCrossToolchainEnvs(
    napiCrossToolchainPath,
    'aarch64-unknown-linux-gnu',
    { PATH: '/usr/bin', TARGET_CC: 'clang', CC: 'gcc' },
  )

  t.is(
    envs.TARGET_CFLAGS,
    `--sysroot=${napiCrossDownloadedSysroot} --gcc-toolchain=${napiCrossToolchainPath} `,
  )
  // The CXX side is untouched, so it stays on the toolchain g++ without
  // clang flags — each language is detected independently.
  t.is(envs.TARGET_CXXFLAGS, undefined)
})

test('napiCrossToolchainEnvs injects no flags on either side when only CC=clang is set', (t) => {
  // Both languages default to the toolchain gcc/g++; neither effective
  // compiler is clang, so neither flag set is injected.
  const envs = napiCrossToolchainEnvs(
    napiCrossToolchainPath,
    'aarch64-unknown-linux-gnu',
    { PATH: '/usr/bin', CC: 'clang' },
  )

  t.true(envs.TARGET_CC.endsWith('-gcc'))
  t.is(envs.TARGET_CFLAGS, undefined)
  t.is(envs.TARGET_CXXFLAGS, undefined)
})

test('napiCrossToolchainEnvs does not mistake non-clang tools for clang', (t) => {
  for (const [cc, cxx] of [
    ['gcc', 'g++'],
    ['x86_64-unknown-linux-gnu-gcc', 'x86_64-unknown-linux-gnu-g++'],
    // `clang-format` is a clang-family tool but not a compiler.
    ['clang-format', 'clang-format'],
    ['someclangthing', 'someclangthing'],
  ]) {
    const envs = napiCrossToolchainEnvs(
      napiCrossToolchainPath,
      'aarch64-unknown-linux-gnu',
      { PATH: '/usr/bin', TARGET_CC: cc, TARGET_CXX: cxx },
    )

    t.is(envs.TARGET_CFLAGS, undefined, `TARGET_CC=${cc}`)
    t.is(envs.TARGET_CXXFLAGS, undefined, `TARGET_CXX=${cxx}`)
  }
})

test('napiCrossToolchainEnvs detects clang behind cc-rs wrapper and argument forms', (t) => {
  const clangFlags = `--sysroot=${napiCrossDownloadedSysroot} --gcc-toolchain=${napiCrossToolchainPath} `

  // cc-rs parses the env value before executing it (`env_tool`): the value
  // is split on whitespace, a known wrapper prefix (`sccache clang`) runs
  // the second token, and an argument form (`clang -target …`) runs the
  // first token with the rest as arguments — clang runs in both cases.
  for (const [cc, cxx] of [
    ['sccache clang', 'sccache clang++'],
    ['ccache clang-18', 'ccache clang++-18'],
    ['distcc /usr/bin/clang', 'distcc /usr/bin/clang++'],
    [
      'clang -target aarch64-unknown-linux-gnu',
      'clang++ -target aarch64-unknown-linux-gnu',
    ],
    ['/usr/bin/clang --sysroot=/x', '/usr/bin/clang++ --sysroot=/x'],
  ]) {
    const envs = napiCrossToolchainEnvs(
      napiCrossToolchainPath,
      'aarch64-unknown-linux-gnu',
      { PATH: '/usr/bin', TARGET_CC: cc, TARGET_CXX: cxx },
    )

    t.is(envs.TARGET_CFLAGS, clangFlags, `TARGET_CC=${cc}`)
    t.is(envs.TARGET_CXXFLAGS, clangFlags, `TARGET_CXX=${cxx}`)
  }
})

// Writes empty files at `relativePaths` under a fresh temp directory whose
// subdirectories contain spaces, mirroring installs like `/opt/LLVM 18`.
// Returns the temp directory root; removal is registered on `t.teardown`.
const makeCompilerFixture = (
  t: ExecutionContext,
  relativePaths: Array<string>,
): string => {
  const fixtureRoot = mkdtempSync(join(tmpdir(), 'napi-clang-detect-'))
  t.teardown(() => rmSync(fixtureRoot, { recursive: true, force: true }))
  for (const relativePath of relativePaths) {
    const absolutePath = join(fixtureRoot, relativePath)
    mkdirSync(dirname(absolutePath), { recursive: true })
    writeFileSync(absolutePath, '')
  }
  return fixtureRoot
}

test('napiCrossToolchainEnvs matches clang in space-containing paths that exist on disk', (t) => {
  const clangFlags = `--sysroot=${napiCrossDownloadedSysroot} --gcc-toolchain=${napiCrossToolchainPath} `

  // cc-rs's `env_tool` treats the WHOLE env value as the compiler when it
  // exists on the filesystem (`check_exe`) before any whitespace splitting,
  // so `TARGET_CC="<tmp>/LLVM 18/bin/clang"` runs clang — splitting it into
  // `<tmp>/LLVM` + `18/bin/clang` would miss the clang detection entirely.
  const fixtureRoot = makeCompilerFixture(t, [
    'LLVM 18/bin/clang',
    'LLVM 18/bin/clang++-17',
  ])
  const cc = join(fixtureRoot, 'LLVM 18', 'bin', 'clang')
  const cxx = join(fixtureRoot, 'LLVM 18', 'bin', 'clang++-17')
  const envs = napiCrossToolchainEnvs(
    napiCrossToolchainPath,
    'aarch64-unknown-linux-gnu',
    { PATH: '/usr/bin', TARGET_CC: cc, TARGET_CXX: cxx },
  )

  t.is(envs.TARGET_CFLAGS, clangFlags, `TARGET_CC=${cc}`)
  t.is(envs.TARGET_CXXFLAGS, clangFlags, `TARGET_CXX=${cxx}`)
})

test('napiCrossToolchainEnvs does not mistake existing space-containing non-clang paths for clang', (t) => {
  const fixtureRoot = makeCompilerFixture(t, [
    'app dir/bin/gcc',
    'app dir/bin/g++',
    // A clang-family tool that is not a compiler, in a space-containing path.
    'LLVM 18/bin/clang-format',
  ])
  for (const [cc, cxx] of [
    [
      join(fixtureRoot, 'app dir', 'bin', 'gcc'),
      join(fixtureRoot, 'app dir', 'bin', 'g++'),
    ],
    [
      join(fixtureRoot, 'LLVM 18', 'bin', 'clang-format'),
      join(fixtureRoot, 'LLVM 18', 'bin', 'clang-format'),
    ],
  ]) {
    const envs = napiCrossToolchainEnvs(
      napiCrossToolchainPath,
      'aarch64-unknown-linux-gnu',
      { PATH: '/usr/bin', TARGET_CC: cc, TARGET_CXX: cxx },
    )

    t.is(envs.TARGET_CFLAGS, undefined, `TARGET_CC=${cc}`)
    t.is(envs.TARGET_CXXFLAGS, undefined, `TARGET_CXX=${cxx}`)
  }
})

test('napiCrossToolchainEnvs splits space-containing paths that do not exist on disk', (t) => {
  // cc-rs only takes the whole value as a compiler path when it exists on
  // the filesystem; otherwise it splits on whitespace, so this value runs
  // `/nonexistent` with `dir/bin/clang` as an argument — never clang.
  const envs = napiCrossToolchainEnvs(
    napiCrossToolchainPath,
    'aarch64-unknown-linux-gnu',
    {
      PATH: '/usr/bin',
      TARGET_CC: '/nonexistent dir/bin/clang',
      TARGET_CXX: '/nonexistent dir/bin/clang++',
    },
  )

  t.is(envs.TARGET_CFLAGS, undefined)
  t.is(envs.TARGET_CXXFLAGS, undefined)
})

test('napiCrossToolchainEnvs does not mistake gcc with clang-ending arguments for clang', (t) => {
  // The basename of each WHOLE value below is `clang`, but none of them
  // exists as a file, so cc-rs splits on whitespace and runs gcc — clang
  // flags injected here would hard-error the gcc compile.
  for (const [cc, cxx] of [
    ['gcc --sysroot=/opt/clang', 'g++ --sysroot=/opt/clang'],
    ['gcc -B/opt/LLVM 18/bin/clang', 'g++ -B/opt/LLVM 18/bin/clang'],
    ['sccache gcc --sysroot=/opt/clang', 'sccache g++ --sysroot=/opt/clang'],
  ]) {
    const envs = napiCrossToolchainEnvs(
      napiCrossToolchainPath,
      'aarch64-unknown-linux-gnu',
      { PATH: '/usr/bin', TARGET_CC: cc, TARGET_CXX: cxx },
    )

    t.is(envs.TARGET_CFLAGS, undefined, `TARGET_CC=${cc}`)
    t.is(envs.TARGET_CXXFLAGS, undefined, `TARGET_CXX=${cxx}`)
  }
})

test('napiCrossToolchainEnvs does not mistake wrapped or argument-form non-clang for clang', (t) => {
  for (const [cc, cxx] of [
    ['sccache gcc', 'sccache g++'],
    ['ccache gcc', 'ccache g++'],
    ['gcc -B/foo', 'g++ -B/foo'],
    // The compiler token behind the wrapper is still not a compiler.
    ['sccache clang-format', 'sccache clang-format'],
  ]) {
    const envs = napiCrossToolchainEnvs(
      napiCrossToolchainPath,
      'aarch64-unknown-linux-gnu',
      { PATH: '/usr/bin', TARGET_CC: cc, TARGET_CXX: cxx },
    )

    t.is(envs.TARGET_CFLAGS, undefined, `TARGET_CC=${cc}`)
    t.is(envs.TARGET_CXXFLAGS, undefined, `TARGET_CXX=${cxx}`)
  }
})

// #3677: cc-rs reads `TARGET_CC`/`TARGET_CFLAGS` only when HOST != TARGET
// (cc `target_envs`); a build whose target is the rustc host needs the
// target-scoped names `CC_<target_u>`/`CFLAGS_<target_u>` instead.
const napiCrossTarget = 'aarch64-unknown-linux-gnu'
const napiCrossTargetU = 'aarch64_unknown_linux_gnu'
const napiCrossClangFlags = `--sysroot=${napiCrossDownloadedSysroot} --gcc-toolchain=${napiCrossToolchainPath}`
const napiCrossTool = (tool: string) =>
  join(napiCrossToolchainPath, 'bin', `${napiCrossTarget}-${tool}`)
const hostEnvs = (env: NodeJS.ProcessEnv) =>
  napiCrossToolchainEnvs(
    napiCrossToolchainPath,
    napiCrossTarget,
    { PATH: '/usr/bin', ...env },
    napiCrossTarget,
  )
const crossEnvs = (env: NodeJS.ProcessEnv) =>
  napiCrossToolchainEnvs(
    napiCrossToolchainPath,
    napiCrossTarget,
    { PATH: '/usr/bin', ...env },
    'x86_64-unknown-linux-gnu',
  )
// Any target-scoped key (either spelling) other than the cargo linker.
const targetScopedKeys = (envs: Record<string, string>) =>
  Object.keys(envs).filter(
    (key) =>
      /_aarch64[-_]unknown[-_]linux[-_]gnu$/i.test(key) &&
      !key.startsWith('CARGO_TARGET_'),
  )

test('napiCrossToolchainEnvs cross build output is unchanged by a different host triple', (t) => {
  for (const env of [
    {},
    { TARGET_CC: 'clang', TARGET_CXX: 'clang++' },
    { TARGET_CFLAGS: '-DU' },
    { TARGET_SYSROOT: '/opt/custom-sysroot' },
    { TARGET_CC: 'clang', TARGET_CFLAGS: '-DU' },
  ] as NodeJS.ProcessEnv[]) {
    const withoutHost = napiCrossToolchainEnvs(
      napiCrossToolchainPath,
      napiCrossTarget,
      { PATH: '/usr/bin', ...env },
    )
    const withHost = crossEnvs(env)
    t.deepEqual(withHost, withoutHost, JSON.stringify(env))
    t.deepEqual(targetScopedKeys(withHost), [], JSON.stringify(env))
  }
  // Snapshot of the full default cross build output.
  t.deepEqual(crossEnvs({}), {
    CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER: napiCrossTool('gcc'),
    TARGET_SYSROOT: napiCrossDownloadedSysroot,
    TARGET_AR: napiCrossTool('ar'),
    TARGET_RANLIB: napiCrossTool('ranlib'),
    TARGET_READELF: napiCrossTool('readelf'),
    TARGET_C_INCLUDE_PATH: join(
      napiCrossToolchainPath,
      napiCrossTarget,
      'sysroot',
      'usr',
      'include/',
    ),
    TARGET_CC: napiCrossTool('gcc'),
    TARGET_CXX: napiCrossTool('g++'),
    BINDGEN_EXTRA_CLANG_ARGS: `--sysroot=${napiCrossDownloadedSysroot}`,
    PATH: `${napiCrossToolchainPath}/bin:/usr/bin`,
  })
})

test('napiCrossToolchainEnvs host build mirrors the toolchain into target-scoped names', (t) => {
  const envs = hostEnvs({})

  t.is(envs[`CC_${napiCrossTargetU}`], napiCrossTool('gcc'))
  t.is(envs[`CXX_${napiCrossTargetU}`], napiCrossTool('g++'))
  t.is(envs[`AR_${napiCrossTargetU}`], napiCrossTool('ar'))
  t.is(envs[`RANLIB_${napiCrossTargetU}`], napiCrossTool('ranlib'))
  // The cross-build names are still exported...
  t.is(envs.TARGET_CC, napiCrossTool('gcc'))
  t.is(envs.TARGET_SYSROOT, napiCrossDownloadedSysroot)
  t.is(envs.CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER, napiCrossTool('gcc'))
  // ...gcc needs no flags, and nothing else is mirrored.
  t.is(envs.TARGET_CFLAGS, undefined)
  t.is(envs.TARGET_CXXFLAGS, undefined)
  t.deepEqual(targetScopedKeys(envs).sort(), [
    `AR_${napiCrossTargetU}`,
    `CC_${napiCrossTargetU}`,
    `CXX_${napiCrossTargetU}`,
    `RANLIB_${napiCrossTargetU}`,
  ])
})

test('napiCrossToolchainEnvs host build applies a user TARGET_CC=clang with the sysroot flags', (t) => {
  const envs = hostEnvs({ TARGET_CC: 'clang', TARGET_CXX: 'clang++' })

  t.is(envs[`CC_${napiCrossTargetU}`], 'clang')
  t.is(envs[`CXX_${napiCrossTargetU}`], 'clang++')
  // No trailing space, and only in the name cc-rs reads in a host build.
  t.is(envs[`CFLAGS_${napiCrossTargetU}`], napiCrossClangFlags)
  t.is(envs[`CXXFLAGS_${napiCrossTargetU}`], napiCrossClangFlags)
  t.is(envs.TARGET_CFLAGS, undefined)
  t.is(envs.TARGET_CXXFLAGS, undefined)
})

test('napiCrossToolchainEnvs host build keeps a user-set CC_<target> in either spelling', (t) => {
  for (const ccKey of [`CC_${napiCrossTargetU}`, `CC_${napiCrossTarget}`]) {
    const envs = hostEnvs({ [ccKey]: 'clang' })

    // cc-rs reads the user's value first, so napi exports no CC_ name and,
    // as in a cross build, adds no flags to a compiler the user chose
    // there (a user `--sysroot` in it must not be overridden). The other
    // tools are still mirrored.
    t.is(envs[`CC_${napiCrossTargetU}`], undefined, ccKey)
    t.is(envs[`CC_${napiCrossTarget}`], undefined, ccKey)
    t.is(envs[`CFLAGS_${napiCrossTargetU}`], undefined, ccKey)
    t.is(envs[`CXX_${napiCrossTargetU}`], napiCrossTool('g++'), ccKey)
    t.is(envs[`CXXFLAGS_${napiCrossTargetU}`], undefined, ccKey)
  }
})

test('napiCrossToolchainEnvs host build folds user flags into one name without repeats', (t) => {
  // (a) TARGET_CFLAGS with gcc: cc-rs ignores TARGET_CFLAGS in a host build,
  // so it is carried over into CFLAGS_<target_u>.
  t.is(hostEnvs({ TARGET_CFLAGS: '-DU' })[`CFLAGS_${napiCrossTargetU}`], '-DU')
  t.is(hostEnvs({ TARGET_CFLAGS: '-DU' }).TARGET_CFLAGS, undefined)

  // (b) User CFLAGS_<target_u> with clang: replaced by a superset.
  const b = hostEnvs({
    TARGET_CC: 'clang',
    [`CFLAGS_${napiCrossTargetU}`]: '-DV',
  })
  t.is(b[`CFLAGS_${napiCrossTargetU}`], `${napiCrossClangFlags} -DV`)

  // (c) User dash-form CFLAGS_<target> with clang: napi writes the dash
  // name (read first by cc <= 1.2.14) and leaves the underscore one alone.
  const c = hostEnvs({
    TARGET_CC: 'clang',
    [`CFLAGS_${napiCrossTarget}`]: '-DW',
  })
  t.is(c[`CFLAGS_${napiCrossTarget}`], `${napiCrossClangFlags} -DW`)
  t.is(c[`CFLAGS_${napiCrossTargetU}`], undefined)

  // All of it together: each user flag appears exactly once.
  const all = hostEnvs({
    TARGET_CC: 'clang',
    TARGET_CFLAGS: '-DU',
    [`CFLAGS_${napiCrossTargetU}`]: '-DV',
  })
  t.is(all[`CFLAGS_${napiCrossTargetU}`], `${napiCrossClangFlags} -DU -DV`)
  t.is(all.TARGET_CFLAGS, undefined)

  // (d) The same for CXXFLAGS, detected per language.
  const d = hostEnvs({
    TARGET_CXX: 'clang++',
    TARGET_CXXFLAGS: '-DX',
    [`CXXFLAGS_${napiCrossTarget}`]: '-DY',
    TARGET_CFLAGS: '-DU',
  })
  t.is(d[`CXXFLAGS_${napiCrossTarget}`], `${napiCrossClangFlags} -DX -DY`)
  t.is(d[`CXXFLAGS_${napiCrossTargetU}`], undefined)
  // CC stays on the toolchain gcc: no clang flags on the C side.
  t.is(d[`CFLAGS_${napiCrossTargetU}`], '-DU')
})

test('napiCrossToolchainEnvs host build lets the toolchain beat HOST_CC and plain CC', (t) => {
  for (const env of [
    { CC: 'clang', CXX: 'clang++' },
    { HOST_CC: 'clang', HOST_CXX: 'clang++' },
    // An empty underscore-spelling value counts as unset and is replaced.
    { [`CC_${napiCrossTargetU}`]: '', [`CXX_${napiCrossTargetU}`]: '' },
  ] as NodeJS.ProcessEnv[]) {
    const envs = hostEnvs(env)
    t.is(
      envs[`CC_${napiCrossTargetU}`],
      napiCrossTool('gcc'),
      JSON.stringify(env),
    )
    t.is(
      envs[`CXX_${napiCrossTargetU}`],
      napiCrossTool('g++'),
      JSON.stringify(env),
    )
    t.is(envs[`CFLAGS_${napiCrossTargetU}`], undefined, JSON.stringify(env))
    t.is(envs[`CXXFLAGS_${napiCrossTargetU}`], undefined, JSON.stringify(env))
  }

  // A user AR/RANLIB in either spelling only skips that one tool.
  const envs = hostEnvs({
    [`AR_${napiCrossTargetU}`]: '/usr/bin/ar',
    [`RANLIB_${napiCrossTarget}`]: '/usr/bin/ranlib',
  })
  t.is(envs[`AR_${napiCrossTargetU}`], undefined)
  t.is(envs[`RANLIB_${napiCrossTargetU}`], undefined)
  t.is(envs[`RANLIB_${napiCrossTarget}`], undefined)
  t.is(envs[`CC_${napiCrossTargetU}`], napiCrossTool('gcc'))
})

test('napiCrossToolchainEnvs host build replaces an empty dash-spelling tool in place', (t) => {
  // cc-rs stops at the first spelling that is SET, even when empty, and
  // then runs its default `cc`. So napi must write the dash spelling itself;
  // writing only the underscore spelling would leave #3677 unfixed.
  const envs = hostEnvs({ [`CC_${napiCrossTarget}`]: '' })
  t.is(envs[`CC_${napiCrossTarget}`], napiCrossTool('gcc'))
  t.is(envs[`CC_${napiCrossTargetU}`], undefined)
  t.is(envs[`CFLAGS_${napiCrossTargetU}`], undefined)

  // A user TARGET_CC=clang goes into the dash spelling, with the clang
  // flags, so host gcc never sees `--gcc-toolchain=`.
  const clang = hostEnvs({
    [`CC_${napiCrossTarget}`]: '',
    TARGET_CC: 'clang',
  })
  t.is(clang[`CC_${napiCrossTarget}`], 'clang')
  t.is(clang[`CFLAGS_${napiCrossTargetU}`], napiCrossClangFlags)

  // An empty dash spelling over a user underscore value: cc-rs would read
  // the empty one, so napi copies the user's underscore choice over it.
  const both = hostEnvs({
    [`CC_${napiCrossTarget}`]: ' ',
    [`CC_${napiCrossTargetU}`]: 'clang',
  })
  t.is(both[`CC_${napiCrossTarget}`], 'clang')
  t.is(both[`CC_${napiCrossTargetU}`], undefined)
  // It is still the user's own compiler, so no napi flags.
  t.is(both[`CFLAGS_${napiCrossTargetU}`], undefined)
})

test('napiCrossToolchainEnvs host build writes flags into an empty dash-spelling name', (t) => {
  // cc <= 1.2.14 reads only the first FLAGS spelling that is set, even
  // when empty, so the sysroot flags must land in the dash spelling.
  const envs = hostEnvs({
    TARGET_CC: 'clang',
    [`CFLAGS_${napiCrossTarget}`]: '',
    [`CFLAGS_${napiCrossTargetU}`]: '-DU',
  })
  t.is(envs[`CFLAGS_${napiCrossTarget}`], napiCrossClangFlags)
  // The user's underscore value stays as it is (cc >= 1.2.15 adds it).
  t.is(envs[`CFLAGS_${napiCrossTargetU}`], undefined)
})

test('napiCrossToolchainEnvs cross build ignores target-scoped compiler names', (t) => {
  // The cross build output must not change: the clang check reads
  // TARGET_CC only, so a user clang in CC_<target> (which may carry its own
  // `--sysroot`) gets no napi flags, in either spelling, even when empty.
  for (const scoped of [
    { [`CC_${napiCrossTargetU}`]: 'clang --sysroot=/custom' },
    { [`CC_${napiCrossTarget}`]: 'clang' },
    { [`CC_${napiCrossTarget}`]: '', [`CC_${napiCrossTargetU}`]: 'clang' },
    { [`CXX_${napiCrossTargetU}`]: 'clang++' },
  ] as NodeJS.ProcessEnv[]) {
    for (const base of [{}, { TARGET_CC: 'clang' }] as NodeJS.ProcessEnv[]) {
      const envs = crossEnvs({ ...base, ...scoped })
      t.deepEqual(envs, crossEnvs(base), JSON.stringify({ base, scoped }))
      t.deepEqual(targetScopedKeys(envs), [], JSON.stringify(scoped))
    }
  }
})

test('napiCrossToolchainEnvs host build keeps the user flags on every cc version', (t) => {
  // HOST_CFLAGS is the name cc < 1.2.15 reads first when no target-scoped
  // flags are set, so napi's flags join it instead of hiding it.
  const host = hostEnvs({ TARGET_CC: 'clang', HOST_CFLAGS: '-DREQUIRED=1' })
  t.is(host.HOST_CFLAGS, `${napiCrossClangFlags} -DREQUIRED=1`)
  t.is(host[`CFLAGS_${napiCrossTargetU}`], undefined)

  // A target-scoped name the user set comes before HOST_CFLAGS.
  const scoped = hostEnvs({
    TARGET_CC: 'clang',
    HOST_CFLAGS: '-DH',
    [`CFLAGS_${napiCrossTargetU}`]: '-DV',
  })
  t.is(scoped[`CFLAGS_${napiCrossTargetU}`], `${napiCrossClangFlags} -DV`)
  t.is(scoped.HOST_CFLAGS, undefined)

  // Plain CFLAGS is never written: other tools read it too.
  const plain = hostEnvs({ TARGET_CXX: 'clang++', CXXFLAGS: '-DP' })
  t.is(plain[`CXXFLAGS_${napiCrossTargetU}`], napiCrossClangFlags)
  t.is(plain.CXXFLAGS, undefined)
})

test('napiCrossToolchainEnvs host build uses the cargo triple for keys and the alias for tools', (t) => {
  const s390x = 's390x-unknown-linux-gnu'
  const s390xPath = posixJoin(
    '/home/user/.napi-rs/cross-toolchain/1.0.0',
    s390x,
  )
  const envs = napiCrossToolchainEnvs(
    s390xPath,
    s390x,
    { PATH: '/usr/bin' },
    s390x,
  )

  t.is(
    envs.CC_s390x_unknown_linux_gnu,
    join(s390xPath, 'bin', 's390x-ibm-linux-gnu-gcc'),
  )
  t.true(envs.AR_s390x_unknown_linux_gnu.endsWith('s390x-ibm-linux-gnu-ar'))
})

test('resolveNapiCrossHostTriple returns the rustc host triple', (t) => {
  t.is(
    resolveNapiCrossHostTriple('/project', {}, (cwd) => {
      t.is(cwd, '/project')
      return 'aarch64-unknown-linux-gnu'
    }),
    'aarch64-unknown-linux-gnu',
  )
  // The real probe agrees with the target the CLI defaults to.
  t.is(
    resolveNapiCrossHostTriple(process.cwd()),
    getSystemDefaultTarget().triple,
  )
})

test('resolveNapiCrossHostTriple runs $RUSTC from the project directory like Cargo', async (t) => {
  if (process.platform === 'win32') {
    t.pass('uses a POSIX shell script as the fake rustc')
    return
  }
  // Cargo is spawned with `cwd: options.cwd`, so a relative RUSTC resolves
  // there. The probe must find the same compiler, or a host build is
  // mistaken for a cross build and #3677 comes back.
  const { projectDir } = t.context
  await mkdir(join(projectDir, 'tools'), { recursive: true })
  const fakeRustc = join(projectDir, 'tools', 'rustc')
  await writeFile(
    fakeRustc,
    '#!/bin/sh\necho "rustc 1.0.0"\necho "host: fake-host-triple"\n',
    { mode: 0o755 },
  )
  t.is(
    resolveNapiCrossHostTriple(projectDir, {
      ...process.env,
      RUSTC: 'tools/rustc',
    }),
    'fake-host-triple',
  )
})

test('resolveNapiCrossHostTriple falls back to a cross build when rustc fails', (t) => {
  // A cross build must not start failing because `rustc` is not on PATH:
  // `undefined` makes napiCrossToolchainEnvs export what it did before.
  t.is(
    resolveNapiCrossHostTriple('/project', {}, () => {
      throw new Error('spawnSync rustc ENOENT')
    }),
    undefined,
  )
})

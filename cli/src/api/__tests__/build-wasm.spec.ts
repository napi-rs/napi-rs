import { mkdir, writeFile } from 'node:fs/promises'
import { join } from 'node:path'

import {
  EMNAPI_WASI_SDK_34_LINK_DIR,
  inspectWasiBinaryMemory,
  isWasmDebugSection,
  removeWasmCustomSection,
  resolveEmscriptenMemoryBytes,
  resolveWasmMemory,
  resolveWasmStackSize,
  selectEmnapiLinkDir,
  verifyWasiReactor,
} from '../build.js'

import { test } from './_build-context.js'
import { buildSyntheticWasiWasm } from './_synthetic-wasm.js'

async function createEmnapiLibDir(root: string, dirNames: string[]) {
  const emnapiLibDir = join(root, 'emnapi', 'lib')
  for (const dirName of dirNames) {
    await mkdir(join(emnapiLibDir, dirName), { recursive: true })
  }
  return emnapiLibDir
}

async function createWasiSdkDir(root: string, version: string) {
  const wasiSdkPath = join(root, `wasi-sdk-${version}`)
  await mkdir(wasiSdkPath, { recursive: true })
  await writeFile(join(wasiSdkPath, 'VERSION'), `${version}\n`)
  return wasiSdkPath
}

async function createWasiLibcArchive(
  projectDir: string,
  abi: 'legacy' | 'new',
) {
  const libcPath = join(projectDir, `libc-${abi}.a`)
  // Only the archive member names matter: wasi-libc moved the futex helpers
  // into `futex.c` when it dropped the `int op` parameter, and kept `__wait.c`
  // for other symbols.
  const members =
    abi === 'new'
      ? ['__wait.c.obj', 'futex.c.obj']
      : ['__wait.c.obj', '__wasilibc_busywait.c.obj']
  await writeFile(libcPath, `!<arch>\n${members.join('\n')}\n`)
  return libcPath
}

test('selects the wasi-sdk 34 emnapi archives for wasi-sdk >= 34', async (t) => {
  const { projectDir } = t.context
  const emnapiLibDir = await createEmnapiLibDir(projectDir, [
    'wasm32-wasip1',
    'wasm32-wasip1-threads',
    EMNAPI_WASI_SDK_34_LINK_DIR,
  ])
  const wasiSdkPath = await createWasiSdkDir(projectDir, '34.0')

  t.deepEqual(
    selectEmnapiLinkDir(
      emnapiLibDir,
      'wasm32-wasip1-threads',
      true,
      wasiSdkPath,
    ),
    {
      linkDirName: EMNAPI_WASI_SDK_34_LINK_DIR,
      wasiSdkMajor: 34,
      needsWasiSdk34: true,
    },
  )
})

test('keeps the legacy emnapi archives for wasi-sdk <= 33', async (t) => {
  const { projectDir } = t.context
  const emnapiLibDir = await createEmnapiLibDir(projectDir, [
    'wasm32-wasip1-threads',
    EMNAPI_WASI_SDK_34_LINK_DIR,
  ])
  const wasiSdkPath = await createWasiSdkDir(projectDir, '33.0')

  t.deepEqual(
    selectEmnapiLinkDir(
      emnapiLibDir,
      'wasm32-wasip1-threads',
      true,
      wasiSdkPath,
    ),
    {
      linkDirName: 'wasm32-wasip1-threads',
      wasiSdkMajor: 33,
      needsWasiSdk34: false,
    },
  )
})

test('keeps the legacy emnapi archives when the wasi-libc ABI is unknown', async (t) => {
  const { projectDir } = t.context
  const emnapiLibDir = await createEmnapiLibDir(projectDir, [
    'wasm32-wasip1-threads',
    EMNAPI_WASI_SDK_34_LINK_DIR,
  ])

  t.deepEqual(
    // `null` stands in for a Rust sysroot that cannot be probed.
    selectEmnapiLinkDir(
      emnapiLibDir,
      'wasm32-wasip1-threads',
      true,
      undefined,
      { rustWasiLibc: null },
    ),
    {
      linkDirName: 'wasm32-wasip1-threads',
      wasiSdkMajor: null,
      needsWasiSdk34: false,
    },
  )
})

test('keeps the legacy emnapi archives for a pre wasi-sdk 34 Rust toolchain', async (t) => {
  const { projectDir } = t.context
  const emnapiLibDir = await createEmnapiLibDir(projectDir, [
    'wasm32-wasip1-threads',
    EMNAPI_WASI_SDK_34_LINK_DIR,
  ])
  const rustWasiLibc = await createWasiLibcArchive(projectDir, 'legacy')

  t.deepEqual(
    selectEmnapiLinkDir(
      emnapiLibDir,
      'wasm32-wasip1-threads',
      true,
      undefined,
      { rustWasiLibc },
    ),
    {
      linkDirName: 'wasm32-wasip1-threads',
      wasiSdkMajor: null,
      needsWasiSdk34: false,
    },
  )
})

test('selects the wasi-sdk 34 archives for a Rust toolchain that bundles the new wasi-libc', async (t) => {
  const { projectDir } = t.context
  const emnapiLibDir = await createEmnapiLibDir(projectDir, [
    'wasm32-wasip1-threads',
    EMNAPI_WASI_SDK_34_LINK_DIR,
  ])
  const rustWasiLibc = await createWasiLibcArchive(projectDir, 'new')

  t.deepEqual(
    // No wasi-sdk is configured: cargo links Rust's bundled wasi-libc, and
    // Rust picked up wasi-sdk 34 in rust-lang/rust#161773.
    selectEmnapiLinkDir(
      emnapiLibDir,
      'wasm32-wasip1-threads',
      true,
      undefined,
      { rustWasiLibc },
    ),
    {
      linkDirName: EMNAPI_WASI_SDK_34_LINK_DIR,
      wasiSdkMajor: null,
      needsWasiSdk34: true,
    },
  )
})

test('never selects the wasi-sdk 34 archives for the threadless target', async (t) => {
  const { projectDir } = t.context
  const emnapiLibDir = await createEmnapiLibDir(projectDir, [
    'wasm32-wasip1',
    EMNAPI_WASI_SDK_34_LINK_DIR,
  ])
  const wasiSdkPath = await createWasiSdkDir(projectDir, '34.0')

  t.deepEqual(
    selectEmnapiLinkDir(emnapiLibDir, 'wasm32-wasip1', false, wasiSdkPath),
    {
      linkDirName: 'wasm32-wasip1',
      wasiSdkMajor: 34,
      needsWasiSdk34: false,
    },
  )
})

test('falls back to the legacy archives when emnapi has no wasi-sdk 34 directory', async (t) => {
  const { projectDir } = t.context
  const emnapiLibDir = await createEmnapiLibDir(projectDir, [
    'wasm32-wasip1-threads',
  ])
  const wasiSdkPath = await createWasiSdkDir(projectDir, '34.0')

  t.deepEqual(
    selectEmnapiLinkDir(
      emnapiLibDir,
      'wasm32-wasip1-threads',
      true,
      wasiSdkPath,
    ),
    {
      linkDirName: 'wasm32-wasip1-threads',
      wasiSdkMajor: 34,
      needsWasiSdk34: true,
    },
  )
})

test('resolveWasmMemory keeps the template defaults when nothing is configured', (t) => {
  t.deepEqual(resolveWasmMemory(undefined, true), {
    initialMemory: undefined,
    maximumMemory: undefined,
  })
  t.deepEqual(resolveWasmMemory({}, false), {
    initialMemory: undefined,
    maximumMemory: undefined,
  })
})

test('resolveWasmMemory applies initialMemory to both flavors without the threadless key', (t) => {
  const wasm = { initialMemory: 16384, maximumMemory: 65536 }
  t.deepEqual(resolveWasmMemory(wasm, true), {
    initialMemory: 16384,
    maximumMemory: 65536,
  })
  t.deepEqual(resolveWasmMemory(wasm, false), {
    initialMemory: 16384,
    maximumMemory: 65536,
  })
})

test('resolveWasmMemory gives the threadless flavor its own floor', (t) => {
  const wasm = { initialMemory: 16384, threadlessInitialMemory: 1027 }
  t.is(resolveWasmMemory(wasm, true).initialMemory, 16384)
  t.is(resolveWasmMemory(wasm, false).initialMemory, 1027)
  // the threadless key alone leaves the threaded loader on its template default
  t.is(
    resolveWasmMemory({ threadlessInitialMemory: 1027 }, true).initialMemory,
    undefined,
  )
})

test('resolveEmscriptenMemoryBytes takes the threadless initial memory', (t) => {
  t.deepEqual(resolveEmscriptenMemoryBytes(undefined), {
    initialMemory: undefined,
    maximumMemory: undefined,
  })
  // the threaded size is only the fallback
  t.deepEqual(resolveEmscriptenMemoryBytes({ initialMemory: 16384 }), {
    initialMemory: 16384 * 65536,
    maximumMemory: undefined,
  })
  t.deepEqual(
    resolveEmscriptenMemoryBytes({
      initialMemory: 16384,
      threadlessInitialMemory: 128,
      maximumMemory: 65536,
    }),
    { initialMemory: 128 * 65536, maximumMemory: 65536 * 65536 },
  )
  t.throws(
    () =>
      resolveEmscriptenMemoryBytes({
        threadlessInitialMemory: 2048,
        maximumMemory: 1024,
      }),
    {
      message:
        'napi.wasm.threadlessInitialMemory (2048 pages) must not exceed napi.wasm.maximumMemory (1024 pages)',
    },
  )
})

test('resolveWasmMemory rejects an initial memory above the maximum', (t) => {
  t.throws(
    () =>
      resolveWasmMemory(
        {
          initialMemory: 4000,
          threadlessInitialMemory: 2048,
          maximumMemory: 1024,
        },
        false,
      ),
    {
      message:
        'napi.wasm.initialMemory (4000 pages) must not exceed napi.wasm.maximumMemory (1024 pages)',
    },
  )
  t.throws(
    () =>
      resolveWasmMemory(
        { threadlessInitialMemory: 2048, maximumMemory: 1024 },
        false,
      ),
    {
      message:
        'napi.wasm.threadlessInitialMemory (2048 pages) must not exceed napi.wasm.maximumMemory (1024 pages)',
    },
  )
  // no maximumMemory => the implicit memory32 ceiling still applies
  t.throws(() => resolveWasmMemory({ threadlessInitialMemory: 65537 }, false), {
    message: /between 1 and 65536 pages/,
  })
})

test('resolveWasmMemory rejects non-page values', (t) => {
  for (const value of [0, -1, 1.5, Number.NaN, 65537]) {
    t.throws(
      () => resolveWasmMemory({ threadlessInitialMemory: value }, false),
      {
        message:
          /napi\.wasm\.threadlessInitialMemory must be an integer between 1 and 65536 pages/,
      },
    )
  }
  t.throws(() => resolveWasmMemory({ maximumMemory: 65537 }, true), {
    message:
      /napi\.wasm\.maximumMemory must be an integer between 1 and 65536 pages/,
  })
})

test('resolveWasmStackSize leaves defaults untouched when unset or empty env', (t) => {
  t.deepEqual(resolveWasmStackSize(undefined, true), {
    stackSizeBytes: undefined,
    source: undefined,
  })
  t.deepEqual(resolveWasmStackSize({}, false, ''), {
    stackSizeBytes: undefined,
    source: undefined,
  })
  // Empty string env falls back to napi.wasm.stackSizeBytes
  t.deepEqual(resolveWasmStackSize({ stackSizeBytes: 1048576 }, false, ''), {
    stackSizeBytes: 1048576,
    source: 'napi.wasm.stackSizeBytes',
  })
})

test('resolveWasmStackSize prioritizes non-empty env over config while still validating config', (t) => {
  t.deepEqual(
    resolveWasmStackSize({ stackSizeBytes: 1048576 }, true, '2097152'),
    {
      stackSizeBytes: 2097152,
      source: 'NAPI_WASI_STACK_SIZE',
    },
  )
  // Invalid config must still fail even when a valid env var is set
  t.throws(
    () => resolveWasmStackSize({ stackSizeBytes: 15 }, true, '1048576'),
    {
      message: /napi\.wasm\.stackSizeBytes/,
    },
  )
})

test('resolveWasmStackSize rejects invalid config and env values', (t) => {
  for (const value of [0, -16, 15, 1.5, Number.NaN, 4294967296]) {
    t.throws(() => resolveWasmStackSize({ stackSizeBytes: value }, false), {
      message: /napi\.wasm\.stackSizeBytes/,
    })
  }
  for (const envValue of [
    '0',
    '-16',
    '15',
    '1.5',
    '4294967296',
    '+16',
    ' 16',
    '16 ',
    'abc',
  ]) {
    t.throws(() => resolveWasmStackSize({}, false, envValue), {
      message: /NAPI_WASI_STACK_SIZE/,
    })
  }
})

test('resolveWasmStackSize cross-checks maximumMemory and initial memory floors', (t) => {
  // stackSizeBytes must be strictly smaller than maximumMemory * 65536
  t.throws(
    () =>
      resolveWasmStackSize(
        { maximumMemory: 16, stackSizeBytes: 16 * 65536 },
        false,
      ),
    {
      message:
        /napi\.wasm\.stackSizeBytes \(1048576 bytes\) must be smaller than napi\.wasm\.maximumMemory \(16 pages = 1048576 bytes\)/,
    },
  )
  t.notThrows(() =>
    resolveWasmStackSize(
      { maximumMemory: 16, stackSizeBytes: 16 * 65536 - 16 },
      false,
    ),
  )
  t.throws(
    () => resolveWasmStackSize({ maximumMemory: 16 }, true, String(16 * 65536)),
    {
      message:
        /NAPI_WASI_STACK_SIZE \(1048576 bytes\) must be smaller than napi\.wasm\.maximumMemory \(16 pages = 1048576 bytes\)/,
    },
  )

  // Config stackSizeBytes checks BOTH initialMemory and threadlessInitialMemory
  t.throws(
    () =>
      resolveWasmStackSize(
        {
          initialMemory: 4000,
          threadlessInitialMemory: 100,
          stackSizeBytes: 8 * 1024 * 1024, // 128 pages
        },
        true,
      ),
    {
      message:
        /napi\.wasm\.threadlessInitialMemory \(100 pages = 6553600 bytes\) is smaller than napi\.wasm\.stackSizeBytes \(8388608 bytes, requires at least 128 pages\)/,
    },
  )
  t.throws(
    () =>
      resolveWasmStackSize(
        {
          initialMemory: 100,
          threadlessInitialMemory: 4000,
          stackSizeBytes: 8 * 1024 * 1024,
        },
        false,
      ),
    {
      message:
        /napi\.wasm\.initialMemory \(100 pages = 6553600 bytes\) is smaller than napi\.wasm\.stackSizeBytes \(8388608 bytes, requires at least 128 pages\)/,
    },
  )

  // Env override checks only the active target's explicit initialMemory
  t.deepEqual(
    resolveWasmStackSize(
      {
        initialMemory: 4000,
        threadlessInitialMemory: 100,
      },
      true,
      String(8 * 1024 * 1024),
    ),
    {
      stackSizeBytes: 8 * 1024 * 1024,
      source: 'NAPI_WASI_STACK_SIZE',
    },
  )
  t.throws(
    () =>
      resolveWasmStackSize(
        {
          initialMemory: 4000,
          threadlessInitialMemory: 100,
        },
        false,
        String(8 * 1024 * 1024),
      ),
    {
      message:
        /napi\.wasm\.threadlessInitialMemory \(100 pages = 6553600 bytes\) is smaller than NAPI_WASI_STACK_SIZE \(8388608 bytes, requires at least 128 pages\)/,
    },
  )
  t.throws(
    () =>
      resolveWasmStackSize(
        {
          initialMemory: 100,
        },
        false,
        String(8 * 1024 * 1024),
      ),
    {
      message:
        /napi\.wasm\.initialMemory \(100 pages = 6553600 bytes\) is smaller than NAPI_WASI_STACK_SIZE \(8388608 bytes, requires at least 128 pages\)/,
    },
  )
})

test('inspectWasiBinaryMemory parses env.memory and mutable i32 stack pointer', (t) => {
  const wasm = buildSyntheticWasiWasm({
    memoryMinPages: 260,
    memoryMaxPages: 65536,
    memoryShared: true,
    stackPointer: 16_777_216,
  })
  t.deepEqual(inspectWasiBinaryMemory(wasm), {
    memoryMinPages: 260,
    stackPointer: 16_777_216,
    importsStackPointer: false,
  })
})

test('inspectWasiBinaryMemory decodes >= 2^31 signed LEB128 stack pointers as unsigned u32', (t) => {
  const wasm = buildSyntheticWasiWasm({
    memoryMinPages: 32768,
    stackPointer: 2_147_483_648,
  })
  t.deepEqual(inspectWasiBinaryMemory(wasm), {
    memoryMinPages: 32768,
    stackPointer: 2_147_483_648,
    importsStackPointer: false,
  })
})

test('inspectWasiBinaryMemory handles imported globals, immutable globals, and malformed bytes', (t) => {
  const immutable = buildSyntheticWasiWasm({
    memoryMinPages: 64,
    stackPointer: 1_048_576,
    stackPointerMutable: false,
  })
  t.deepEqual(inspectWasiBinaryMemory(immutable), {
    memoryMinPages: 64,
    stackPointer: undefined,
    importsStackPointer: false,
  })

  // Unrelated imported global: Section 6 entry 0 is still `__stack_pointer`.
  const unrelatedImported = buildSyntheticWasiWasm({
    memoryMinPages: 64,
    importedGlobalName: 'other',
    stackPointer: 1_048_576,
  })
  t.deepEqual(inspectWasiBinaryMemory(unrelatedImported), {
    memoryMinPages: 64,
    stackPointer: 1_048_576,
    importsStackPointer: false,
  })

  // Imported `env.__stack_pointer`: suppress Section 6 stack pointer reading.
  const importedStackPointer = buildSyntheticWasiWasm({
    memoryMinPages: 64,
    importedGlobalName: '__stack_pointer',
    stackPointer: 1_048_576,
  })
  t.deepEqual(inspectWasiBinaryMemory(importedStackPointer), {
    memoryMinPages: 64,
    stackPointer: undefined,
    importsStackPointer: true,
  })

  t.deepEqual(inspectWasiBinaryMemory(new Uint8Array([1, 2, 3])), {
    memoryMinPages: undefined,
    stackPointer: undefined,
    importsStackPointer: false,
  })
  t.deepEqual(
    inspectWasiBinaryMemory(
      new Uint8Array([
        0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00, 0x02, 0xff,
      ]),
    ),
    {
      memoryMinPages: undefined,
      stackPointer: undefined,
      importsStackPointer: false,
    },
  )
})

test('verifyWasiReactor checks stack pointer, maximumMemory, and explicit initialMemory floor', async (t) => {
  const { projectDir } = t.context
  const wasmPath = join(projectDir, 'module.wasm')

  await writeFile(
    wasmPath,
    buildSyntheticWasiWasm({
      memoryMinPages: 260,
      stackPointer: 16_777_216,
    }),
  )

  await t.notThrowsAsync(() =>
    verifyWasiReactor(wasmPath, {
      expectedStackSizeBytes: 16_777_216,
      stackSizeSource: 'napi.wasm.stackSizeBytes',
      initialMemoryPages: 260,
      initialMemorySource: 'napi.wasm.threadlessInitialMemory',
      maximumMemoryPages: 260,
    }),
  )

  // Stack pointer mismatch -> version-skew error
  await t.throwsAsync(
    () =>
      verifyWasiReactor(wasmPath, {
        expectedStackSizeBytes: 8_388_608,
        stackSizeSource: 'napi.wasm.stackSizeBytes',
      }),
    {
      message:
        /has stack pointer 16777216 bytes, but napi\.wasm\.stackSizeBytes requested 8388608 bytes\. Upgrade `napi-build` to >= 2\.7\.0/,
    },
  )

  // Explicit maximumMemory exceeded by env.memory minimum (even when initialMemoryPages is undefined)
  await t.throwsAsync(
    () =>
      verifyWasiReactor(wasmPath, {
        maximumMemoryPages: 259,
      }),
    {
      message:
        /env\.memory minimum \(260 pages\) exceeds napi\.wasm\.maximumMemory \(259 pages\)\. Increase napi\.wasm\.maximumMemory to at least 260 pages, or lower napi\.wasm\.stackSizeBytes\./,
    },
  )

  // Explicit initialMemory below env.memory minimum -> floor error
  await t.throwsAsync(
    () =>
      verifyWasiReactor(wasmPath, {
        initialMemoryPages: 256,
        initialMemorySource: 'napi.wasm.threadlessInitialMemory',
      }),
    {
      message:
        /napi\.wasm\.threadlessInitialMemory \(256 pages\) is below WASI artifact .* env\.memory minimum \(260 pages\)/,
    },
  )

  // Unset initialMemory (template default) still passes even with large memoryMinPages
  await t.notThrowsAsync(() => verifyWasiReactor(wasmPath, {}))

  // Unrelated imported global still reads Section 6 entry 0 and catches mismatch
  const unrelatedGlobalPath = join(projectDir, 'unrelated-global.wasm')
  await writeFile(
    unrelatedGlobalPath,
    buildSyntheticWasiWasm({
      memoryMinPages: 260,
      importedGlobalName: 'other',
      stackPointer: 16_777_216,
    }),
  )
  await t.throwsAsync(
    () =>
      verifyWasiReactor(unrelatedGlobalPath, {
        expectedStackSizeBytes: 8_388_608,
        stackSizeSource: 'napi.wasm.stackSizeBytes',
      }),
    {
      message:
        /has stack pointer 16777216 bytes, but napi\.wasm\.stackSizeBytes requested 8388608 bytes/,
    },
  )

  // Imported env.__stack_pointer fails clearly when stack size is explicitly requested
  const importedStackPtrPath = join(projectDir, 'imported-stack-pointer.wasm')
  await writeFile(
    importedStackPtrPath,
    buildSyntheticWasiWasm({
      memoryMinPages: 260,
      importedGlobalName: '__stack_pointer',
      stackPointer: 16_777_216,
    }),
  )
  await t.throwsAsync(
    () =>
      verifyWasiReactor(importedStackPtrPath, {
        expectedStackSizeBytes: 16_777_216,
        stackSizeSource: 'NAPI_WASI_STACK_SIZE',
      }),
    {
      message:
        /imports env\.__stack_pointer, so NAPI_WASI_STACK_SIZE \(16777216 bytes\) cannot be verified against the module's stack pointer\./,
    },
  )

  // Fallback when stackPointer is unavailable (e.g. GC'd): check memoryMinPages against requested stack
  const noStackGlobalPath = join(projectDir, 'no-stack-global.wasm')
  await writeFile(
    noStackGlobalPath,
    buildSyntheticWasiWasm({
      memoryMinPages: 16,
      stackPointer: 1_048_576,
      stackPointerMutable: false,
    }),
  )
  await t.throwsAsync(
    () =>
      verifyWasiReactor(noStackGlobalPath, {
        expectedStackSizeBytes: 2 * 1024 * 1024, // 32 pages > 16 pages
        stackSizeSource: 'NAPI_WASI_STACK_SIZE',
      }),
    {
      message:
        /imports env\.memory with minimum 16 pages, which is smaller than NAPI_WASI_STACK_SIZE \(2097152 bytes\)\. Upgrade `napi-build` to >= 2\.7\.0/,
    },
  )

  // Command module (`_start` without `_initialize`) is rejected
  const commandModulePath = join(projectDir, 'command-module.wasm')
  await writeFile(
    commandModulePath,
    buildSyntheticWasiWasm({
      exportInitialize: false,
      exportStart: true,
    }),
  )
  await t.throwsAsync(() => verifyWasiReactor(commandModulePath), {
    message: /does not export _initialize and exports _start/,
  })

  // Hybrid module exporting both `_initialize` and `_start` is rejected
  const hybridModulePath = join(projectDir, 'hybrid-module.wasm')
  await writeFile(
    hybridModulePath,
    buildSyntheticWasiWasm({
      exportInitialize: true,
      exportStart: true,
    }),
  )
  await t.throwsAsync(() => verifyWasiReactor(hybridModulePath), {
    message: /exports _start/,
  })
})

test('removeWasmCustomSection drops the debug sections of a module', (t) => {
  const customSection = (name: string) => [
    0,
    name.length + 2,
    name.length,
    ...Buffer.from(name),
    0xaa,
  ]
  const header = [0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00]
  const module = Uint8Array.from([
    ...header,
    ...customSection('.debug_info'),
    ...customSection('producers'),
    ...customSection('name'),
    ...customSection('.debug_line'),
  ])
  t.deepEqual(
    removeWasmCustomSection(module, isWasmDebugSection),
    Uint8Array.from([...header, ...customSection('producers')]),
  )
  // a module without debug info comes back as is
  const release = Uint8Array.from([...header, ...customSection('producers')])
  t.is(removeWasmCustomSection(release, isWasmDebugSection), release)
})

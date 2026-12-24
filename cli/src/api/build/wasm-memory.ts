import type { NapiConfig } from '../../utils/index.js'

/** memory32 tops out at 4 GiB, which is also `--max-memory` in `crates/build/src/wasi.rs`. */
const WASM32_MAX_MEMORY_PAGES = 65536
export const WASM32_PAGE_BYTES = 65536
const WASM32_MAX_MEMORY_BYTES = WASM32_MAX_MEMORY_PAGES * WASM32_PAGE_BYTES
const WASM_STACK_ALIGNMENT = 16

function validateWasmMemoryPages(
  value: number | undefined,
  key: string,
): number | undefined {
  if (value === undefined) {
    return undefined
  }
  if (
    !Number.isInteger(value) ||
    value < 1 ||
    value > WASM32_MAX_MEMORY_PAGES
  ) {
    throw new Error(
      `${key} must be an integer between 1 and ${WASM32_MAX_MEMORY_PAGES} pages; received ${value}`,
    )
  }
  return value
}

export function validateWasmStackSizeBytes(value: number, key: string): number {
  if (
    !Number.isInteger(value) ||
    value < WASM_STACK_ALIGNMENT ||
    value >= WASM32_MAX_MEMORY_BYTES ||
    value % WASM_STACK_ALIGNMENT !== 0
  ) {
    throw new Error(
      `${key} must be a positive ${WASM_STACK_ALIGNMENT}-byte-aligned integer below ${WASM32_MAX_MEMORY_BYTES} bytes; received ${value}`,
    )
  }
  return value
}

export type WasiStackSizeSource =
  | 'napi.wasm.stackSizeBytes'
  | 'NAPI_WASI_STACK_SIZE'

export interface ResolvedWasmStackSize {
  stackSizeBytes?: number
  source?: WasiStackSizeSource
}

export interface ResolvedWasmMemory {
  /** `undefined` keeps each template's own default (4000, or 1024 for `./workerd`). */
  initialMemory?: number
  /** `undefined` keeps the template default (65536). */
  maximumMemory?: number
}

/**
 * Resolve the `WebAssembly.Memory` descriptor the generated loaders embed, for
 * one WASI flavor.
 *
 * The threaded loaders share one `shared: true` memory with every wasi-threads
 * worker, so it is sized for the whole pool. The threadless loaders have a
 * single thread and a plain growable `ArrayBuffer`, so they only need to clear
 * the module's link-time floor (`-zstack-size` plus static data) and grow on
 * demand. `napi.wasm.threadlessInitialMemory` sizes the threadless loaders
 * without shrinking the threaded one; unset, it falls back to
 * `napi.wasm.initialMemory` and nothing changes.
 */
export function resolveWasmMemory(
  wasm: NapiConfig['wasm'],
  hasThreads: boolean,
): ResolvedWasmMemory {
  const initialMemory = validateWasmMemoryPages(
    wasm?.initialMemory,
    'napi.wasm.initialMemory',
  )
  const threadlessInitialMemory = validateWasmMemoryPages(
    wasm?.threadlessInitialMemory,
    'napi.wasm.threadlessInitialMemory',
  )
  const maximumMemory = validateWasmMemoryPages(
    wasm?.maximumMemory,
    'napi.wasm.maximumMemory',
  )
  const ceiling = maximumMemory ?? WASM32_MAX_MEMORY_PAGES
  for (const [key, value] of [
    ['napi.wasm.initialMemory', initialMemory],
    ['napi.wasm.threadlessInitialMemory', threadlessInitialMemory],
  ] as const) {
    if (value !== undefined && value > ceiling) {
      throw new Error(
        `${key} (${value} pages) must not exceed napi.wasm.maximumMemory (${ceiling} pages)`,
      )
    }
  }
  return {
    // The deferred `./workerd` loader is only emitted for threadless flavors
    // (see `writeWasiBindingForTarget`), so it receives this same value.
    initialMemory: hasThreads
      ? initialMemory
      : (threadlessInitialMemory ?? initialMemory),
    maximumMemory,
  }
}

/**
 * The `-sINITIAL_MEMORY` and `-sMAXIMUM_MEMORY` bytes of an Emscripten build.
 * It runs on one thread with a growable memory, like the threadless WASI
 * loaders, so `napi.wasm.threadlessInitialMemory` comes before
 * `napi.wasm.initialMemory`, which is sized for the threaded pool.
 */
export function resolveEmscriptenMemoryBytes(
  wasm: NapiConfig['wasm'],
): ResolvedWasmMemory {
  const { initialMemory, maximumMemory } = resolveWasmMemory(wasm, false)
  return {
    initialMemory:
      initialMemory === undefined
        ? undefined
        : initialMemory * WASM32_PAGE_BYTES,
    maximumMemory:
      maximumMemory === undefined
        ? undefined
        : maximumMemory * WASM32_PAGE_BYTES,
  }
}

export function resolveWasmStackSize(
  wasm: NapiConfig['wasm'],
  hasThreads: boolean,
  envStackSize?: string,
): ResolvedWasmStackSize {
  const configStackSize =
    wasm?.stackSizeBytes !== undefined
      ? validateWasmStackSizeBytes(
          wasm.stackSizeBytes,
          'napi.wasm.stackSizeBytes',
        )
      : undefined

  let parsedEnv: number | undefined
  if (envStackSize !== undefined && envStackSize !== '') {
    if (!/^\d+$/.test(envStackSize)) {
      throw new Error(
        `NAPI_WASI_STACK_SIZE must be a positive ${WASM_STACK_ALIGNMENT}-byte-aligned integer below ${WASM32_MAX_MEMORY_BYTES} bytes; received ${JSON.stringify(envStackSize)}`,
      )
    }
    parsedEnv = validateWasmStackSizeBytes(
      Number(envStackSize),
      'NAPI_WASI_STACK_SIZE',
    )
  }

  const stackSizeBytes = parsedEnv ?? configStackSize
  const source: WasiStackSizeSource | undefined =
    parsedEnv !== undefined
      ? 'NAPI_WASI_STACK_SIZE'
      : configStackSize !== undefined
        ? 'napi.wasm.stackSizeBytes'
        : undefined

  const { initialMemory, maximumMemory } = resolveWasmMemory(wasm, hasThreads)

  if (stackSizeBytes !== undefined && source !== undefined) {
    const maxPages = maximumMemory ?? WASM32_MAX_MEMORY_PAGES
    if (stackSizeBytes >= maxPages * WASM32_PAGE_BYTES) {
      throw new Error(
        `${source} (${stackSizeBytes} bytes) must be smaller than napi.wasm.maximumMemory (${maxPages} pages = ${maxPages * WASM32_PAGE_BYTES} bytes)`,
      )
    }

    const minStackPages = Math.ceil(stackSizeBytes / WASM32_PAGE_BYTES)
    if (source === 'napi.wasm.stackSizeBytes') {
      for (const [initialKey, initialPages] of [
        ['napi.wasm.initialMemory', wasm?.initialMemory],
        ['napi.wasm.threadlessInitialMemory', wasm?.threadlessInitialMemory],
      ] as const) {
        if (initialPages !== undefined && minStackPages > initialPages) {
          throw new Error(
            `${initialKey} (${initialPages} pages = ${initialPages * WASM32_PAGE_BYTES} bytes) is smaller than ${source} (${stackSizeBytes} bytes, requires at least ${minStackPages} pages)`,
          )
        }
      }
    } else if (initialMemory !== undefined && minStackPages > initialMemory) {
      const initialKey =
        hasThreads || wasm?.threadlessInitialMemory === undefined
          ? 'napi.wasm.initialMemory'
          : 'napi.wasm.threadlessInitialMemory'
      throw new Error(
        `${initialKey} (${initialMemory} pages = ${initialMemory * WASM32_PAGE_BYTES} bytes) is smaller than ${source} (${stackSizeBytes} bytes, requires at least ${minStackPages} pages)`,
      )
    }
  }

  return {
    stackSizeBytes,
    source,
  }
}

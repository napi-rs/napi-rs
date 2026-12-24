import { readFileAsync } from '../../utils/index.js'

import { debug } from './log.js'
import { type WasiStackSizeSource, WASM32_PAGE_BYTES } from './wasm-memory.js'

/**
 * Whether a custom section only carries debug info: DWARF or the `name`
 * section. The released WASI module drops both; see `copyArtifact`.
 */
export function isWasmDebugSection(sectionName: string) {
  return sectionName === 'name' || sectionName.startsWith('.debug_')
}

export function removeWasmCustomSection(
  binary: Uint8Array,
  sectionName: string | ((name: string) => boolean),
): Uint8Array {
  const matches =
    typeof sectionName === 'string'
      ? (name: string) => name === sectionName
      : sectionName
  if (
    binary.length < 8 ||
    binary[0] !== 0x00 ||
    binary[1] !== 0x61 ||
    binary[2] !== 0x73 ||
    binary[3] !== 0x6d
  ) {
    throw new Error('Invalid WebAssembly module header')
  }

  const retainedChunks: Uint8Array[] = []
  let retainedStart = 0
  let offset = 8
  let removed = false

  while (offset < binary.length) {
    const sectionStart = offset
    const sectionId = binary[offset++]
    const sectionSize = readWasmU32(binary, offset)
    const payloadStart = sectionSize.nextOffset
    const sectionEnd = payloadStart + sectionSize.value
    if (sectionEnd > binary.length) {
      throw new Error('Invalid WebAssembly section size')
    }

    let shouldRemove = false
    if (sectionId === 0) {
      const nameSize = readWasmU32(binary, payloadStart)
      const nameEnd = nameSize.nextOffset + nameSize.value
      if (nameEnd > sectionEnd) {
        throw new Error('Invalid WebAssembly custom section name')
      }
      shouldRemove = matches(
        Buffer.from(binary.subarray(nameSize.nextOffset, nameEnd)).toString(
          'utf8',
        ),
      )
    }

    if (shouldRemove) {
      retainedChunks.push(binary.subarray(retainedStart, sectionStart))
      retainedStart = sectionEnd
      removed = true
    }
    offset = sectionEnd
  }

  if (!removed) {
    return binary
  }
  retainedChunks.push(binary.subarray(retainedStart))
  const outputLength = retainedChunks.reduce(
    (length, chunk) => length + chunk.length,
    0,
  )
  const output = new Uint8Array(outputLength)
  let outputOffset = 0
  for (const chunk of retainedChunks) {
    output.set(chunk, outputOffset)
    outputOffset += chunk.length
  }
  return output
}

function readWasmU32(binary: Uint8Array, start: number) {
  let value = 0
  let shift = 0
  let offset = start
  while (offset < binary.length && shift <= 28) {
    const byte = binary[offset++]
    value += (byte & 0x7f) * 2 ** shift
    if ((byte & 0x80) === 0) {
      return { value, nextOffset: offset }
    }
    shift += 7
  }
  throw new Error('Invalid WebAssembly unsigned LEB128 value')
}

export interface WasiBinaryMemoryInfo {
  memoryMinPages?: number
  stackPointer?: number
  importsStackPointer: boolean
}

function readBoundedU32(
  bytes: Uint8Array,
  start: number,
  end: number,
): { value: number; nextOffset: number } | undefined {
  let value = 0
  let shift = 0
  let offset = start
  while (offset < end && shift <= 28) {
    const byte = bytes[offset++]
    value += (byte & 0x7f) * 2 ** shift
    if ((byte & 0x80) === 0) {
      if (shift === 28 && (byte & 0x70) !== 0) {
        return undefined
      }
      return { value, nextOffset: offset }
    }
    shift += 7
  }
  return undefined
}

function skipBoundedU64(
  bytes: Uint8Array,
  start: number,
  end: number,
): number | undefined {
  let offset = start
  for (let i = 0; i < 10 && offset < end; i++) {
    const byte = bytes[offset++]
    if ((byte & 0x80) === 0) {
      return offset
    }
  }
  return undefined
}

function readBoundedI32(
  bytes: Uint8Array,
  start: number,
  end: number,
): { value: number; nextOffset: number } | undefined {
  let value = 0
  let shift = 0
  let offset = start
  while (offset < end && shift <= 28) {
    const byte = bytes[offset++]
    value |= (byte & 0x7f) << shift
    if ((byte & 0x80) === 0) {
      if (shift === 28) {
        const signBit = (byte & 0x08) !== 0
        const upperBits = byte & 0x70
        if (signBit ? upperBits !== 0x70 : upperBits !== 0x00) {
          return undefined
        }
      } else if ((byte & 0x40) !== 0) {
        value |= ~0 << (shift + 7)
      }
      return { value: value | 0, nextOffset: offset }
    }
    shift += 7
  }
  return undefined
}

function readBoundedUtf8(
  bytes: Uint8Array,
  start: number,
  end: number,
): { value: string; nextOffset: number } | undefined {
  const len = readBoundedU32(bytes, start, end)
  if (!len) {
    return undefined
  }
  const strEnd = len.nextOffset + len.value
  if (strEnd > end) {
    return undefined
  }
  return {
    value: Buffer.from(bytes.subarray(len.nextOffset, strEnd)).toString('utf8'),
    nextOffset: strEnd,
  }
}

function skipBoundedLimits(
  bytes: Uint8Array,
  start: number,
  end: number,
): number | undefined {
  if (start >= end) {
    return undefined
  }
  const flags = bytes[start]
  let pos = start + 1
  const is64 = (flags & 0x04) !== 0
  if (is64) {
    const afterMin = skipBoundedU64(bytes, pos, end)
    if (afterMin === undefined) {
      return undefined
    }
    pos = afterMin
    if ((flags & 0x01) !== 0) {
      return skipBoundedU64(bytes, pos, end)
    }
    return pos
  }
  const min = readBoundedU32(bytes, pos, end)
  if (!min) {
    return undefined
  }
  pos = min.nextOffset
  if ((flags & 0x01) !== 0) {
    const max = readBoundedU32(bytes, pos, end)
    if (!max) {
      return undefined
    }
    pos = max.nextOffset
  }
  return pos
}

export function inspectWasiBinaryMemory(
  bytes: Uint8Array,
): WasiBinaryMemoryInfo {
  if (
    bytes.length < 8 ||
    bytes[0] !== 0x00 ||
    bytes[1] !== 0x61 ||
    bytes[2] !== 0x73 ||
    bytes[3] !== 0x6d ||
    bytes[4] !== 0x01 ||
    bytes[5] !== 0x00 ||
    bytes[6] !== 0x00 ||
    bytes[7] !== 0x00
  ) {
    return {
      memoryMinPages: undefined,
      stackPointer: undefined,
      importsStackPointer: false,
    }
  }

  let offset = 8
  let importsStackPointer = false
  let memoryMinPages: number | undefined
  let stackPointer: number | undefined

  while (offset < bytes.length) {
    const sectionId = bytes[offset++]
    const sectionSize = readBoundedU32(bytes, offset, bytes.length)
    if (!sectionSize) {
      break
    }
    const sectionStart = sectionSize.nextOffset
    const sectionEnd = sectionStart + sectionSize.value
    if (sectionEnd > bytes.length) {
      break
    }

    if (sectionId === 2) {
      // Import section
      const count = readBoundedU32(bytes, sectionStart, sectionEnd)
      if (count) {
        let pos = count.nextOffset
        for (let i = 0; i < count.value; i++) {
          const mod = readBoundedUtf8(bytes, pos, sectionEnd)
          if (!mod) break
          const field = readBoundedUtf8(bytes, mod.nextOffset, sectionEnd)
          if (!field) break
          pos = field.nextOffset
          if (pos >= sectionEnd) break
          const kind = bytes[pos++]
          if (kind === 0) {
            const typeIdx = readBoundedU32(bytes, pos, sectionEnd)
            if (!typeIdx) break
            pos = typeIdx.nextOffset
          } else if (kind === 1) {
            if (pos >= sectionEnd) break
            pos += 1
            const nextPos = skipBoundedLimits(bytes, pos, sectionEnd)
            if (nextPos === undefined) break
            pos = nextPos
          } else if (kind === 2) {
            if (pos >= sectionEnd) break
            const flags = bytes[pos++]
            if ((flags & 0x04) !== 0) {
              const afterMin = skipBoundedU64(bytes, pos, sectionEnd)
              if (afterMin === undefined) break
              pos = afterMin
              if ((flags & 0x01) !== 0) {
                const afterMax = skipBoundedU64(bytes, pos, sectionEnd)
                if (afterMax === undefined) break
                pos = afterMax
              }
            } else {
              const min = readBoundedU32(bytes, pos, sectionEnd)
              if (!min) break
              pos = min.nextOffset
              if (mod.value === 'env' && field.value === 'memory') {
                memoryMinPages = min.value
              }
              if ((flags & 0x01) !== 0) {
                const max = readBoundedU32(bytes, pos, sectionEnd)
                if (!max) break
                pos = max.nextOffset
              }
            }
          } else if (kind === 3) {
            if (pos + 2 > sectionEnd) break
            if (mod.value === 'env' && field.value === '__stack_pointer') {
              importsStackPointer = true
            }
            pos += 2
          } else if (kind === 4) {
            if (pos >= sectionEnd) break
            pos += 1
            const typeIdx = readBoundedU32(bytes, pos, sectionEnd)
            if (!typeIdx) break
            pos = typeIdx.nextOffset
          } else {
            break
          }
        }
      }
    } else if (sectionId === 6) {
      // Global section (defined globals only; wasm-ld places `__stack_pointer`
      // at entry 0 unless `env.__stack_pointer` is imported).
      if (!importsStackPointer) {
        const count = readBoundedU32(bytes, sectionStart, sectionEnd)
        if (count && count.value >= 1) {
          let pos = count.nextOffset
          if (pos + 3 <= sectionEnd) {
            const valType = bytes[pos++]
            const mut = bytes[pos++]
            const opcode = bytes[pos++]
            if (valType === 0x7f && mut === 0x01 && opcode === 0x41) {
              const initVal = readBoundedI32(bytes, pos, sectionEnd)
              if (
                initVal &&
                initVal.nextOffset < sectionEnd &&
                bytes[initVal.nextOffset] === 0x0b
              ) {
                stackPointer = initVal.value >>> 0
              }
            }
          }
        }
      }
    }

    offset = sectionEnd
  }

  return {
    memoryMinPages,
    stackPointer,
    importsStackPointer,
  }
}

export interface VerifyWasiReactorOptions {
  expectedStackSizeBytes?: number
  stackSizeSource?: WasiStackSizeSource
  initialMemoryPages?: number
  initialMemorySource?:
    | 'napi.wasm.initialMemory'
    | 'napi.wasm.threadlessInitialMemory'
  maximumMemoryPages?: number
}

export async function verifyWasiReactor(
  wasmPath: string,
  options?: VerifyWasiReactorOptions,
): Promise<void> {
  const bytes = await readFileAsync(wasmPath)
  let module: WebAssembly.Module
  try {
    module = new WebAssembly.Module(bytes)
  } catch (error) {
    throw new Error(`Failed to validate WASI artifact ${wasmPath}`, {
      cause: error,
    })
  }
  const moduleExports = WebAssembly.Module.exports(module)
  const hasInitialize = moduleExports.some(
    ({ name, kind }) => name === '_initialize' && kind === 'function',
  )
  const hasStart = moduleExports.some(({ name }) => name === '_start')
  if (!hasInitialize && hasStart) {
    throw new Error(
      `WASI artifact ${wasmPath} does not export _initialize and exports _start (command module instead of WASI reactor). Ensure napi-build can locate crt1-reactor.o for the selected Rust target.`,
    )
  }
  if (!hasInitialize) {
    throw new Error(
      `WASI artifact ${wasmPath} does not export _initialize. Ensure napi-build can locate crt1-reactor.o for the selected Rust target.`,
    )
  }
  if (hasStart) {
    throw new Error(
      `WASI artifact ${wasmPath} exports _start. WASI addons must be linked as a reactor exporting _initialize without _start.`,
    )
  }

  if (
    options?.expectedStackSizeBytes === undefined &&
    options?.initialMemoryPages === undefined &&
    options?.maximumMemoryPages === undefined
  ) {
    return
  }

  const info = inspectWasiBinaryMemory(bytes)

  if (options.expectedStackSizeBytes !== undefined) {
    const source = options.stackSizeSource ?? 'napi.wasm.stackSizeBytes'
    if (info.importsStackPointer) {
      throw new Error(
        `WASI artifact ${wasmPath} imports env.__stack_pointer, so ${source} (${options.expectedStackSizeBytes} bytes) cannot be verified against the module's stack pointer.`,
      )
    }
    if (
      info.stackPointer !== undefined &&
      info.stackPointer !== options.expectedStackSizeBytes
    ) {
      throw new Error(
        `WASI artifact ${wasmPath} has stack pointer ${info.stackPointer} bytes, but ${source} requested ${options.expectedStackSizeBytes} bytes. Upgrade \`napi-build\` to >= 2.7.0, or check for a conflicting Cargo \`[env]\` override or manual \`-zstack-size\` link argument in build.rs.`,
      )
    } else if (info.stackPointer === undefined) {
      if (
        info.memoryMinPages !== undefined &&
        info.memoryMinPages <
          Math.ceil(options.expectedStackSizeBytes / WASM32_PAGE_BYTES)
      ) {
        throw new Error(
          `WASI artifact ${wasmPath} imports env.memory with minimum ${info.memoryMinPages} pages, which is smaller than ${source} (${options.expectedStackSizeBytes} bytes). Upgrade \`napi-build\` to >= 2.7.0.`,
        )
      }
      debug.warn(
        `WASI artifact ${wasmPath} has no readable __stack_pointer global; could not independently verify ${source} (${options.expectedStackSizeBytes} bytes).`,
      )
    }
  }

  if (
    options.maximumMemoryPages !== undefined &&
    info.memoryMinPages !== undefined &&
    info.memoryMinPages > options.maximumMemoryPages
  ) {
    throw new Error(
      `WASI artifact ${wasmPath}'s env.memory minimum (${info.memoryMinPages} pages) exceeds napi.wasm.maximumMemory (${options.maximumMemoryPages} pages). Increase napi.wasm.maximumMemory to at least ${info.memoryMinPages} pages, or lower napi.wasm.stackSizeBytes.`,
    )
  }

  if (
    options.initialMemoryPages !== undefined &&
    info.memoryMinPages !== undefined &&
    options.initialMemoryPages < info.memoryMinPages
  ) {
    const memKey = options.initialMemorySource ?? 'napi.wasm.initialMemory'
    throw new Error(
      `${memKey} (${options.initialMemoryPages} pages) is below WASI artifact ${wasmPath}'s env.memory minimum (${info.memoryMinPages} pages). Increase ${memKey} to at least ${info.memoryMinPages} pages, or lower napi.wasm.stackSizeBytes.`,
    )
  }
}

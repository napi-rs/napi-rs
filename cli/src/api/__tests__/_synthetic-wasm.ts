function encodeWasmU32(value: number): number[] {
  const bytes: number[] = []
  let v = value >>> 0
  do {
    let byte = v & 0x7f
    v >>>= 7
    if (v !== 0) {
      byte |= 0x80
    }
    bytes.push(byte)
  } while (v !== 0)
  return bytes
}

function encodeWasmI32(value: number): number[] {
  const bytes: number[] = []
  let v = value | 0
  while (true) {
    const byte = v & 0x7f
    v >>= 7
    if ((v === 0 && (byte & 0x40) === 0) || (v === -1 && (byte & 0x40) !== 0)) {
      bytes.push(byte)
      break
    }
    bytes.push(byte | 0x80)
  }
  return bytes
}

function encodeWasmStr(str: string): number[] {
  const utf8 = [...Buffer.from(str, 'utf8')]
  return [...encodeWasmU32(utf8.length), ...utf8]
}

function encodeWasmSection(id: number, body: number[]): number[] {
  return [id, ...encodeWasmU32(body.length), ...body]
}

export function buildSyntheticWasiWasm(options: {
  memoryMinPages?: number
  memoryMaxPages?: number
  memoryShared?: boolean
  importedGlobalName?: string
  stackPointer?: number
  stackPointerMutable?: boolean
  exportInitialize?: boolean
  exportStart?: boolean
  customSections?: Array<{ name: string; payload: number[] }>
}): Uint8Array {
  const sections: number[] = [0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00]
  const exportInitialize = options.exportInitialize ?? true
  const exportedFuncs: string[] = []
  if (exportInitialize) {
    exportedFuncs.push('_initialize')
  }
  if (options.exportStart) {
    exportedFuncs.push('_start')
  }

  if (exportedFuncs.length > 0) {
    // Type section: 1 type () -> ()
    sections.push(...encodeWasmSection(1, [0x01, 0x60, 0x00, 0x00]))
  }

  // Import section
  const imports: number[][] = []
  if (options.memoryMinPages !== undefined) {
    const hasMax =
      options.memoryMaxPages !== undefined || Boolean(options.memoryShared)
    const flags = (hasMax ? 0x01 : 0x00) | (options.memoryShared ? 0x02 : 0x00)
    const limits = [flags, ...encodeWasmU32(options.memoryMinPages)]
    if (hasMax) {
      limits.push(...encodeWasmU32(options.memoryMaxPages ?? 65536))
    }
    imports.push([
      ...encodeWasmStr('env'),
      ...encodeWasmStr('memory'),
      0x02,
      ...limits,
    ])
  }
  if (options.importedGlobalName) {
    imports.push([
      ...encodeWasmStr('env'),
      ...encodeWasmStr(options.importedGlobalName),
      0x03,
      0x7f,
      0x01,
    ])
  }
  if (imports.length > 0) {
    sections.push(
      ...encodeWasmSection(2, [
        ...encodeWasmU32(imports.length),
        ...imports.flat(),
      ]),
    )
  }

  if (exportedFuncs.length > 0) {
    // Function section: one () -> () func per exported entry point
    sections.push(
      ...encodeWasmSection(3, [
        ...encodeWasmU32(exportedFuncs.length),
        ...exportedFuncs.map(() => 0x00),
      ]),
    )
  }

  if (options.stackPointer !== undefined) {
    const mut = options.stackPointerMutable === false ? 0x00 : 0x01
    sections.push(
      ...encodeWasmSection(6, [
        0x01,
        0x7f,
        mut,
        0x41,
        ...encodeWasmI32(options.stackPointer),
        0x0b,
      ]),
    )
  }

  if (exportedFuncs.length > 0) {
    // Export section
    sections.push(
      ...encodeWasmSection(7, [
        ...encodeWasmU32(exportedFuncs.length),
        ...exportedFuncs.flatMap((name, index) => [
          ...encodeWasmStr(name),
          0x00,
          ...encodeWasmU32(index),
        ]),
      ]),
    )
    // Code section: empty body per function
    sections.push(
      ...encodeWasmSection(10, [
        ...encodeWasmU32(exportedFuncs.length),
        ...exportedFuncs.flatMap(() => [0x02, 0x00, 0x0b]),
      ]),
    )
  }

  for (const customSection of options.customSections ?? []) {
    sections.push(
      ...encodeWasmSection(0, [
        ...encodeWasmStr(customSection.name),
        ...customSection.payload,
      ]),
    )
  }

  return new Uint8Array(sections)
}

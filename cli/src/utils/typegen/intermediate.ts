import { readFileAsync } from '../fs.js'

export const TOP_LEVEL_NAMESPACE = '__TOP_LEVEL_MODULE__'

export enum TypeDefKind {
  Const = 'const',
  Enum = 'enum',
  StringEnum = 'string_enum',
  Interface = 'interface',
  Type = 'type',
  Fn = 'fn',
  Struct = 'struct',
  Extends = 'extends',
  Impl = 'impl',
}

export interface TypeDefLine {
  kind: TypeDefKind
  name: string
  original_name?: string
  def: string
  def_with_type_import_markers?: string
  extends?: string
  asyncIterator?: [yieldType: string, returnType: string, nextType: string]
  js_doc?: string
  js_mod?: string
  type_imports?: TypeImport[]
  /**
   * `#[napi]` types `def` names by their path from the module root. A path starts with `::` when
   * several types have the Rust name and it is certain which one it means.
   */
  root_refs?: string[]
  /** Rust names of `#[napi]` types napi-derive had not seen yet. */
  unresolved_refs?: string[]
  /** Names spelled in the hand-written `ts_*` text `def` holds. */
  ts_override_names?: string[]
}

export interface TypeImport {
  marker?: string
  name: string
  module: string
}

function parseTypeParameters(
  source: string,
): [yieldType: string, returnType: string, nextType: string] | undefined {
  const parameters: string[] = []
  let start = 0
  const depths = {
    angle: 0,
    brace: 0,
    bracket: 0,
    parenthesis: 0,
  }
  let quote: "'" | '"' | '`' | undefined
  let escaped = false

  for (let index = 0; index < source.length; index += 1) {
    const character = source[index]
    if (quote) {
      if (escaped) {
        escaped = false
      } else if (character === '\\') {
        escaped = true
      } else if (character === quote) {
        quote = undefined
      }
      continue
    }

    if (character === "'" || character === '"' || character === '`') {
      quote = character
      continue
    }

    switch (character) {
      case '<':
        depths.angle += 1
        break
      case '>':
        if (source[index - 1] !== '=') {
          depths.angle -= 1
        }
        break
      case '{':
        depths.brace += 1
        break
      case '}':
        depths.brace -= 1
        break
      case '[':
        depths.bracket += 1
        break
      case ']':
        depths.bracket -= 1
        break
      case '(':
        depths.parenthesis += 1
        break
      case ')':
        depths.parenthesis -= 1
        break
      case ',':
        if (Object.values(depths).every((depth) => depth === 0)) {
          parameters.push(source.slice(start, index).trim())
          start = index + 1
        }
        break
    }

    if (Object.values(depths).some((depth) => depth < 0)) {
      return
    }
  }

  if (quote || Object.values(depths).some((depth) => depth !== 0)) {
    return
  }

  parameters.push(source.slice(start).trim())
  if (parameters.length !== 3 || parameters.some((parameter) => !parameter)) {
    return
  }

  return parameters as [string, string, string]
}

export function parseIteratorExtends(
  extendsDef: string,
): [yieldType: string, returnType: string, nextType: string] | undefined {
  const match = extendsDef.trim().match(/^Iterator\s*<([\s\S]*)>$/)
  return match ? parseTypeParameters(match[1]) : undefined
}

function parseAsyncGeneratorImpl(
  implDef: string,
): [yieldType: string, returnType: string, nextType: string] | undefined {
  const match = implDef
    .trim()
    .match(/^\[Symbol\.asyncIterator\]\(\):\s*AsyncGenerator\s*<([\s\S]*)>$/)
  return match ? parseTypeParameters(match[1]) : undefined
}

function decodeStructuralNewlines(source: string): string {
  let output = ''
  let index = 0

  while (index < source.length) {
    const character = source[index]
    if (character === "'" || character === '"' || character === '`') {
      const quote = character
      output += character
      index += 1
      while (index < source.length) {
        const current = source[index]
        output += current
        index += 1
        if (current === '\\' && index < source.length) {
          output += source[index]
          index += 1
        } else if (current === quote) {
          break
        }
      }
      continue
    }
    if (character === '/' && source[index + 1] === '/') {
      const end = source.indexOf('\n', index + 2)
      if (end === -1) {
        output += source.slice(index)
        break
      }
      output += source.slice(index, end)
      index = end
      continue
    }
    if (character === '/' && source[index + 1] === '*') {
      const end = source.indexOf('*/', index + 2)
      if (end === -1) {
        output += source.slice(index)
        break
      }
      output += source.slice(index, end + 2)
      index = end + 2
      continue
    }
    if (character === '\\' && source[index + 1] === 'n') {
      output += '\n'
      index += 2
      continue
    }
    output += character
    index += 1
  }
  return output
}

export async function readIntermediateTypeFile(file: string) {
  const content = await readFileAsync(file, 'utf8')
  const defs: TypeDefLine[] = []
  const lines = content.split('\n')

  for (let index = 0; index < lines.length; index += 1) {
    const line = lines[index].trim()
    if (!line) {
      continue
    }
    const lineNumber = index + 1
    let parsedValue: unknown
    try {
      parsedValue = JSON.parse(line)
    } catch (cause) {
      throw new Error(
        `Failed to parse intermediate type definition at ${file}:${lineNumber}`,
        { cause },
      )
    }
    if (
      typeof parsedValue !== 'object' ||
      parsedValue === null ||
      Array.isArray(parsedValue) ||
      typeof (parsedValue as Record<string, unknown>).kind !== 'string' ||
      typeof (parsedValue as Record<string, unknown>).name !== 'string' ||
      typeof (parsedValue as Record<string, unknown>).def !== 'string'
    ) {
      throw new Error(
        `Invalid intermediate type definition at ${file}:${lineNumber}: expected JSON object with string fields \`kind\`, \`name\`, and \`def\``,
      )
    }
    const parsed = parsedValue as TypeDefLine
    if (parsed.js_doc) {
      parsed.js_doc = parsed.js_doc.replace(/\\n/g, '\n')
    }
    if (parsed.def) {
      parsed.def = decodeStructuralNewlines(parsed.def)
    }
    if (parsed.def_with_type_import_markers) {
      parsed.def_with_type_import_markers = decodeStructuralNewlines(
        parsed.def_with_type_import_markers,
      )
    }
    defs.push(parsed)
  }

  // move all `struct` def to the very top
  // and order the rest alphabetically.
  return defs.sort((a, b) => {
    if (a.kind === TypeDefKind.Struct) {
      if (b.kind === TypeDefKind.Struct) {
        return a.name.localeCompare(b.name)
      }
      return -1
    } else if (b.kind === TypeDefKind.Struct) {
      return 1
    } else {
      return a.name.localeCompare(b.name)
    }
  })
}

export function preprocessTypeDef(
  defs: TypeDefLine[],
): Map<string, TypeDefLine[]> {
  const namespaceGrouped = new Map<string, TypeDefLine[]>()
  const classDefs = new Map<string, TypeDefLine>()

  for (const def of defs) {
    const namespace = def.js_mod ?? TOP_LEVEL_NAMESPACE
    if (!namespaceGrouped.has(namespace)) {
      namespaceGrouped.set(namespace, [])
    }

    const group = namespaceGrouped.get(namespace)!
    const classKey = `${namespace}\0${def.name}`

    if (def.kind === TypeDefKind.Struct) {
      group.push(def)
      classDefs.set(classKey, def)
    } else if (def.kind === TypeDefKind.Extends) {
      const classDef = classDefs.get(classKey)
      if (classDef) {
        classDef.extends = def.def
      }
    } else if (def.kind === TypeDefKind.Impl) {
      // merge `impl` into class definition
      const classDef = classDefs.get(classKey)
      if (classDef) {
        const asyncIterator = parseAsyncGeneratorImpl(def.def)
        if (asyncIterator) {
          classDef.asyncIterator = asyncIterator
        } else {
          if (classDef.def) {
            classDef.def += '\n'
          }

          classDef.def += def.def
          // Convert any remaining \n sequences in the merged def to actual newlines
          if (classDef.def) {
            classDef.def = classDef.def.replace(/\\n/g, '\n')
          }
        }
      }
    } else {
      group.push(def)
    }
  }

  return namespaceGrouped
}

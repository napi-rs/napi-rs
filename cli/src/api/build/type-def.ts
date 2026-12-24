import { join } from 'node:path'

import {
  commonJsDeclarationBarrier,
  DEFAULT_TYPE_DEF_HEADER,
  processTypeDefs,
  readFileAsync,
  rebaseDeclarationSpecifiers,
  removeNodeStreamWebTypeImports,
  rewriteUnboundNodeGlobalTypeQueries,
  rewriteTypeImportReferences,
  dirExistsAsync,
  readdirAsync,
} from '../../utils/index.js'

import {
  BINDING_TARGET_TYPE_DECLARATION,
  bindingTargetExports,
} from './binding-target.js'
import { compareCodeUnits } from './cargo-fingerprint.js'
import { debug } from './log.js'

/**
 * Normalize a rendered `.d.ts` header. The generated body is concatenated
 * straight onto it, so it always ends with a blank line — and an empty header
 * stays empty, so a file with no header keeps no leading whitespace.
 */
function finalizeTypeDefHeader(header: string) {
  let normalized = header
  if (normalized && !normalized.endsWith('\n')) {
    normalized += '\n'
  }
  if (normalized && !normalized.endsWith('\n\n')) {
    normalized += '\n'
  }
  return normalized
}

/**
 * The `.d.cts` content for a WASI flavor loader, derived from the root
 * declaration this build wrote.
 *
 * An ESM source (`*.d.mts`, or `*.d.ts` in a `"type": "module"` package) is
 * re-declared verbatim when nothing in it changes meaning under CommonJS
 * interpretation — which is everything a generated typedef and most
 * `--dts-header`s contain. {@link commonJsDeclarationBarrier} names the
 * constructs that still refuse, and why.
 */
export function prepareWasiBindingTypeDef(
  source: string,
  sourcePath: string,
  destinationPath: string,
  hasThreads: boolean,
  packageType?: 'module' | 'commonjs',
) {
  if (
    sourcePath.endsWith('.mts') ||
    (sourcePath.endsWith('.ts') && packageType === 'module')
  ) {
    const barrier = commonJsDeclarationBarrier(source)
    if (barrier !== undefined) {
      throw new Error(
        `Cannot emit the CommonJS WASI declaration ${destinationPath} from the ESM declaration ${sourcePath}: ${barrier} cannot be re-declared in a CommonJS declaration. Use a .d.cts --dts path for WASI builds from ESM sources.`,
      )
    }
  }
  const targetSource = hasThreads
    ? source
    : rewriteUnboundNodeGlobalTypeQueries(
        removeNodeStreamWebTypeImports(source),
      )
  return rebaseDeclarationSpecifiers(targetSource, sourcePath, destinationPath)
}

export interface GenerateTypeDefOptions {
  typeDefDir: string
  noDtsHeader?: boolean
  dtsHeader?: string
  dtsHeaderFile?: string
  configDtsHeader?: string
  configDtsHeaderFile?: string
  constEnum?: boolean
  runtimeStringEnum?: boolean
  cwd: string
  /**
   * Declare the generated loader's `__napiBindingTarget` export. Set it for
   * builds that emit a loader; a build that emits none declares nothing. The
   * declared union covers every artifact a loader can hand back, not only the
   * targets this package builds — see {@link BINDING_TARGET_TYPE_UNION}.
   *
   * Whether the root loader is written depends on the exports this build
   * produced, which only typegen knows, so a predicate may be passed instead
   * of a flag; it is called with the generated export list. See
   * {@link bindingTargetDeclarationPredicate}.
   */
  declareBindingTarget?: boolean | ((exports: readonly string[]) => boolean)
}

/**
 * Walk the napi-derive intermediate type-def directory, render every entry
 * into TypeScript via {@link processTypeDef}, and return the concatenated
 * `.d.ts` source plus the list of identifiers to re-export from
 * `index.js`.
 */
export async function generateTypeDef(
  options: GenerateTypeDefOptions,
): Promise<{
  exports: string[]
  dts: string
  dtsWithTypeImports: string
  /**
   * The `.d.ts` header as rendered, before anything the generated body needs
   * was appended to it. `ensureBindingTargetDeclaration` takes it to tell a
   * declaration the header owns from one this build wrote.
   */
  header: string
}> {
  let header = ''
  let dts = ''
  let exports: string[] = []

  const declaresBindingTarget = (generated: readonly string[]) =>
    typeof options.declareBindingTarget === 'function'
      ? options.declareBindingTarget(generated)
      : Boolean(options.declareBindingTarget)

  if (!options.noDtsHeader) {
    const dtsHeader = options.dtsHeader ?? options.configDtsHeader
    const dtsHeaderFile = options.dtsHeaderFile ?? options.configDtsHeaderFile
    // An explicit API header file takes precedence over the config file;
    // either file takes precedence over inline header text.
    if (dtsHeaderFile) {
      try {
        header = await readFileAsync(join(options.cwd, dtsHeaderFile), 'utf-8')
      } catch (e) {
        debug.warn(`Failed to read dts header file ${dtsHeaderFile}`, e)
      }
    } else if (dtsHeader) {
      header = dtsHeader
    } else {
      header = DEFAULT_TYPE_DEF_HEADER
    }
  }

  // The header as the project wrote it, captured before the appends below:
  // `ensureBindingTargetDeclaration` recognises the header's own declaration by
  // it.
  const renderedHeader = header
  const headerBindingTarget = bindingTargetExports(renderedHeader)
  // A header that declares the name, or exports by assignment, leaves no room
  // for the declaration. `ensureBindingTargetDeclaration` explains why, and
  // applies the same rule to the WASI declaration derived from this file.
  const headerDeclaresBindingTarget =
    headerBindingTarget.ownsName || headerBindingTarget.exportsByAssignment

  // A crate can register every export from a `#[napi(module_exports)]` hook
  // and emit no `.type` file. Its loader still exports `__napiBindingTarget`.
  const bindingTargetOnlyTypeDef = () => {
    if (!declaresBindingTarget([])) {
      return {
        exports: [],
        dts: '',
        dtsWithTypeImports: '',
        header: renderedHeader,
      }
    }
    const declarationOnly = finalizeTypeDefHeader(
      headerDeclaresBindingTarget
        ? header
        : header + BINDING_TARGET_TYPE_DECLARATION,
    )
    return {
      exports: [],
      dts: declarationOnly,
      dtsWithTypeImports: declarationOnly,
      header: renderedHeader,
    }
  }

  if (!(await dirExistsAsync(options.typeDefDir))) {
    return bindingTargetOnlyTypeDef()
  }

  const files = await readdirAsync(options.typeDefDir, { withFileTypes: true })
  const typeDefFiles = files
    .filter((file) => file.isFile() && !file.name.startsWith('.'))
    .sort((a, b) => compareCodeUnits(a.name, b.name))

  if (!typeDefFiles.length) {
    debug('No type def files found. Skip generating dts file.')
    return bindingTargetOnlyTypeDef()
  }

  const constEnum = options.constEnum ?? true
  const runtimeStringEnum = options.runtimeStringEnum ?? false
  if (runtimeStringEnum && constEnum) {
    debug.warn(
      '`--runtime-string-enum` has no effect when `--const-enum` is enabled (the default). Pass `--no-const-enum` to activate runtime string enum emission.',
    )
  }

  const processedTypeDefs = await processTypeDefs(
    typeDefFiles.map((file) => join(options.typeDefDir, file.name)),
    constEnum,
    runtimeStringEnum,
    header,
  )

  if (!processedTypeDefs.dts.trim()) {
    debug('No type defs emitted. Skip generating dts file.')
    return bindingTargetOnlyTypeDef()
  }

  dts = processedTypeDefs.dts
  exports = processedTypeDefs.exports
  const dtsWithTypeImportMarkers = processedTypeDefs.dtsWithTypeImportMarkers
  const typeImports = processedTypeDefs.typeImports

  if (dts.indexOf('ExternalObject<') > -1) {
    header += `
export declare class ExternalObject<T> {
  readonly '': {
    readonly '': unique symbol
    [K: symbol]: T
  }
}
`
  }

  if (dts.indexOf('TypedArray') > -1) {
    header += `
export type TypedArray =
  | Int8Array
  | Uint8Array
  | Uint8ClampedArray
  | Int16Array
  | Uint16Array
  | Int32Array
  | Uint32Array
  | Float32Array
  | Float64Array
  | BigInt64Array
  | BigUint64Array
`
  }

  if (declaresBindingTarget(exports) && !headerDeclaresBindingTarget) {
    header += BINDING_TARGET_TYPE_DECLARATION
  }

  header = finalizeTypeDefHeader(header)
  dts = header + dts
  const dtsWithTypeImports = rewriteTypeImportReferences(
    header + dtsWithTypeImportMarkers,
    typeImports,
    true,
  )

  return {
    exports,
    dts,
    dtsWithTypeImports,
    header: renderedHeader,
  }
}

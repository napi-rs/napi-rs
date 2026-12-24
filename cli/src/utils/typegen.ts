import {
  preprocessTypeDef,
  readIntermediateTypeFile,
} from './typegen/intermediate.js'
import { renderTypeDefs } from './typegen/render.js'
import {
  collectTypeImports,
  makeTypeImportMarkersUnique,
  preserveTypeImportMarkers,
  rewriteTypeImportReferences,
} from './typegen/type-imports.js'
import { resolveNapiTypeReferences } from './typegen/type-references.js'

export {
  collectRelativeDeclarationSpecifiers,
  commonJsDeclarationBarrier,
  rebaseDeclarationSpecifiers,
} from './typegen/declaration-specifiers.js'
export {
  type ExportedNameScan,
  type ExportedVariableDeclaration,
  scanExportedName,
} from './typegen/exported-name.js'
export type { TypeImport } from './typegen/intermediate.js'
export {
  removeNodeStreamWebTypeImports,
  rewriteUnboundNodeGlobalTypeQueries,
} from './typegen/node-types.js'
export {
  correctStringIdent,
  createWasmModuleTypeDef,
  DEFAULT_TYPE_DEF_HEADER,
} from './typegen/render.js'
export { rewriteTypeImportReferences } from './typegen/type-imports.js'

/**
 * Read the napi-derive-emitted intermediate type-def file and render its
 * entries into the `index.d.ts` source string plus the list of names to
 * re-export from `index.js`.
 *
 * @param intermediateTypeFile - Path to the JSONL type-def file produced
 *   by napi-derive (one entry per `#[napi]` item).
 * @param constEnum - Emit numeric and string enums as `const enum`.
 * @param runtimeStringEnum - When `constEnum` is false, emit string enums as
 *   runtime enums instead of type-only unions.
 */
export async function processTypeDef(
  intermediateTypeFile: string,
  constEnum: boolean,
  runtimeStringEnum: boolean = false,
) {
  return processTypeDefs([intermediateTypeFile], constEnum, runtimeStringEnum)
}

export async function processTypeDefs(
  intermediateTypeFiles: string[],
  constEnum: boolean,
  runtimeStringEnum: boolean = false,
  reservedDeclarationText: string = '',
) {
  const exports: string[] = []
  const typeDefs = await Promise.all(
    intermediateTypeFiles.map((file) => readIntermediateTypeFile(file)),
  )
  const typeDefsWithUniqueMarkers = makeTypeImportMarkersUnique(
    typeDefs,
    reservedDeclarationText,
  )
  const typeImports = collectTypeImports(typeDefsWithUniqueMarkers.flat())
  const dtsWithTypeImportMarkers = resolveNapiTypeReferences(
    renderTypeDefs(
      typeDefsWithUniqueMarkers.map((defs) =>
        preprocessTypeDef(preserveTypeImportMarkers(defs)),
      ),
      constEnum,
      runtimeStringEnum,
      exports,
      reservedDeclarationText,
    ),
    typeDefs.flat(),
    reservedDeclarationText,
  )
  const dts = rewriteTypeImportReferences(
    dtsWithTypeImportMarkers,
    typeImports,
    false,
  )

  return {
    dts,
    dtsWithTypeImportMarkers,
    // One runtime export can come from several defs: `fn deep` and `namespace deep.left`
    // are both `deep`, and so are `deep.left` and `deep.right`. The ESM loaders declare
    // each name once (`const { deep } = ...`), and a repeat is a SyntaxError.
    exports: [...new Set(exports)],
    typeImports,
  }
}

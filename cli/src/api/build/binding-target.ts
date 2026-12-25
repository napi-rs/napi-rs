import { scanExportedName } from '../../utils/index.js'
import { NAPI_BINDING_TARGET_EXPORT } from '../templates/index.js'

import { MANAGED_WASI_FLAVORS } from './wasi-outputs.js'

/**
 * Everything a generated loader can report through `__napiBindingTarget`, as a
 * TypeScript literal union. It lists every WASI flavor napi-rs knows instead of
 * the flavors one package builds: `NAPI_RS_NATIVE_LIBRARY_PATH` may point at
 * any generated WASI loader, and the root entry then reports what that loader
 * loaded. A narrower union would make TypeScript reject the branches the
 * override can actually reach.
 */
const BINDING_TARGET_TYPE_UNION = [
  "'native'",
  ...MANAGED_WASI_FLAVORS.map((flavor) => `'${flavor.platformArchABI}'`),
].join(' | ')

export const BINDING_TARGET_TYPE_DECLARATION = `
/**
 * Which binding artifact the generated loader actually loaded: \`'native'\` for
 * a native addon, otherwise the \`platformArchABI\` of the WASI flavor. Every
 * flavor napi-rs can build is listed, because \`NAPI_RS_NATIVE_LIBRARY_PATH\`
 * can point the loader at a WASI artifact this package does not build itself.
 */
export declare const ${NAPI_BINDING_TARGET_EXPORT}: ${BINDING_TARGET_TYPE_UNION}
`

/**
 * The declaration for a file that types one fixed WASI or Emscripten artifact.
 *
 * A flavor's own loaders bake their `platformArchABI` in at generation time
 * and have no override to read — `NAPI_RS_NATIVE_LIBRARY_PATH` exists only in
 * the root loader — so the union {@link BINDING_TARGET_TYPE_DECLARATION}
 * declares is unreachable for them, and declaring it would stop a consumer of
 * a fixed artifact from narrowing. The wording matches the declaration the
 * deferred `./workerd` entry already emits for the same reason.
 */
const createBindingTargetFlavorDeclaration = (platformArchABI: string) => `
/** The ${platformArchABI === 'wasm32-emscripten' ? 'Emscripten build' : 'WASI flavor'} this loader instantiates. */
export declare const ${NAPI_BINDING_TARGET_EXPORT}: '${platformArchABI}'
`

/**
 * How `source` exports `__napiBindingTarget`, and whether it exports by
 * assignment instead.
 *
 * Only a real top-level export counts, and only the parser can tell one from
 * the other places the name reaches a declaration file: `napi-derive`'s
 * `js_doc` copies doc comments through verbatim, a `--dts-header` may carry a
 * commented-out example of the declaration — or of `export = binding` — and a
 * member of a `declare namespace` or `declare module` block is an export of
 * that block, not of the file. Importing any of those yields TS2305, so
 * treating one as the declaration would leave the generated declaration
 * unwritten. A longer export such as `__napiBindingTargetInfo` is a different
 * name and never counts — `assertBindingTargetIdentFree` only reserves the
 * exact one.
 *
 * {@link scanExportedName} carries the rest of the rule in its `ownsName`
 * result: which export shapes claim the name, and why the ones that live in
 * type space alone let the generated declaration merge with them instead.
 */
export const bindingTargetExports = (source: string) =>
  scanExportedName(source, NAPI_BINDING_TARGET_EXPORT)

/**
 * Every literal a declaration this CLI wrote can name. The root entry's union
 * {@link BINDING_TARGET_TYPE_UNION} and a flavor's own literal
 * ({@link createBindingTargetFlavorDeclaration}) are both spelled out of this
 * set, so a declaration whose type is built only from these is one of ours and
 * may be refreshed in place; anything else belongs to whoever wrote it.
 *
 * A flavor dropped from {@link MANAGED_WASI_FLAVORS} stops being recognised,
 * and its declaration is preserved rather than refreshed: a literal this
 * version can no longer write is indistinguishable from one a `--dts-header`
 * contributed.
 */
const MANAGED_BINDING_TARGET_LITERALS = new Set([
  'native',
  ...MANAGED_WASI_FLAVORS.map((flavor) => flavor.platformArchABI),
])

/**
 * Whether a declared type is one this CLI wrote. Keyed on the type rather than
 * on the doc comment above it, so rewording a comment cannot strand a
 * declaration this version would otherwise refresh.
 */
const isGeneratedBindingTargetType = (type: string) =>
  type
    .split('|')
    .map((member) => member.trim())
    .every(
      (member) =>
        /^'[^']*'$/.test(member) &&
        MANAGED_BINDING_TARGET_LITERALS.has(member.slice(1, -1)),
    )

/**
 * Whether a build's declaration file should declare `__napiBindingTarget`.
 *
 * The export exists only on a generated loader, so this mirrors both writers:
 *
 * - {@link writeJsBinding} writes the root loader for `--platform` without
 *   `--no-js-binding` (`rootLoaderCandidate`), and then only when the build has
 *   runtime exports or a WASI flavor to fall back to.
 * - `Builder.writeEmscriptenBinding` writes the loaders of an Emscripten build,
 *   and `Builder.writeWasiBinding` writes a flavor's loader set when that
 *   flavor is the build target, or when an earlier build of it left metadata on
 *   disk (`emitsWasmLoader`). A merely configured flavor is skipped.
 *
 * The result is a predicate over the export list, because the list is known only
 * inside typegen, which also writes the declaration file.
 *
 * `Builder.generateTypeDef` reserves the name exactly when this answers `true`:
 * an addon may export it itself as long as no loader does.
 */
export function bindingTargetDeclarationPredicate(input: {
  rootLoaderCandidate: boolean
  hasWasiFallback: boolean
  emitsWasmLoader: boolean
}): (exports: readonly string[]) => boolean {
  return (exports) =>
    input.emitsWasmLoader ||
    (input.rootLoaderCandidate && (input.hasWasiFallback || exports.length > 0))
}

/**
 * Make a declaration file declare the `__napiBindingTarget` its loader exports.
 *
 * `platformArchABI` names the WASI flavor the file types, and the declaration
 * is then that flavor's exact literal. Without it the file is the root entry's
 * and gets the full union, which only the root entry can reach.
 *
 * The file may export the name already: a WASI declaration derived from the
 * root `index.d.ts` inherits the union, one kept from an earlier build may name
 * another set of flavors, and a project's `--dts-header` may declare the export
 * to work around loaders that predate it. Ownership decides, in this order:
 *
 * - The header owns the declaration: it stays, and nothing is added, because a
 *   second declaration is a TS2451 redeclaration. `renderedHeader` is matched
 *   by the text of its declaration against the first declaration in the file,
 *   not as a prefix of the file: {@link prepareWasiBindingTypeDef} rewrites
 *   relative import specifiers and drops `node:stream/web` imports, but never
 *   reorders statements. In a file kept from an earlier build, a declaration
 *   that reads differently is not this header's.
 * - A declaration that is alone in its statement, with a type built only out of
 *   the literals this CLI writes ({@link isGeneratedBindingTargetType}), is
 *   ours. It is replaced in place, comment and all, so that it says what the
 *   loader beside the file reports now.
 * - Any other export of the name is someone else's: it stays, and nothing is
 *   added. That is a declaration in a statement that declares more names, a
 *   `function`, `class`, `enum` or instantiated `namespace`, an export clause
 *   (`export { target as __napiBindingTarget }`, `export * as … from '…'`) or an
 *   `export import`. An export added beside one of them is a TypeScript error
 *   (TS2300, TS2323, TS2440 or TS2567 by form). An export in type space only
 *   claims nothing, because the declaration merges with it; see
 *   {@link scanExportedName}.
 *
 * A file that exports by assignment (`export = binding`, what a build without
 * `napi-derive`'s `type-def` feature emits) is left alone. A named export cannot
 * sit beside the assignment (TS2309), and its exports are untyped anyway.
 */
export function ensureBindingTargetDeclaration(
  typeDef: string,
  platformArchABI?: string,
  renderedHeader?: string,
) {
  const { exportsByAssignment, ownsName, declarations } =
    bindingTargetExports(typeDef)
  if (exportsByAssignment) {
    return typeDef
  }
  const declaration = platformArchABI
    ? createBindingTargetFlavorDeclaration(platformArchABI)
    : BINDING_TARGET_TYPE_DECLARATION
  if (!ownsName) {
    const separator = typeDef.length === 0 || typeDef.endsWith('\n') ? '' : '\n'
    return `${typeDef}${separator}${declaration}`
  }
  // Compared declarator by declarator rather than statement by statement: one
  // statement may declare more names, and rebasing a relative inline import in
  // a sibling's type rewrites the statement without touching this declarator.
  const headerDeclarator = renderedHeader
    ? bindingTargetExports(renderedHeader).declarations.map((found) =>
        renderedHeader.slice(found.declaratorStart, found.declaratorEnd),
      )[0]
    : undefined
  const headerOwnsFirst =
    headerDeclarator !== undefined &&
    declarations.length > 0 &&
    typeDef.slice(
      declarations[0].declaratorStart,
      declarations[0].declaratorEnd,
    ) === headerDeclarator
  for (const [index, found] of declarations.entries()) {
    if (headerOwnsFirst && index === 0) {
      continue
    }
    if (
      // A refresh replaces the whole statement, so it would drop the other
      // names. This CLI always writes the declaration alone.
      found.declaratorCount > 1 ||
      found.type === undefined ||
      !isGeneratedBindingTargetType(found.type)
    ) {
      continue
    }
    // The span covers the doc comment above the statement and the statement's
    // own `;`. The `;` has to come back, or a statement that follows on the same
    // line runs into the replacement (TS1005).
    const terminator =
      typeDef.slice(found.end - 1, found.end) === ';' ? ';' : ''
    return (
      typeDef.slice(0, found.start) +
      declaration.trim() +
      terminator +
      typeDef.slice(found.end)
    )
  }
  return typeDef
}

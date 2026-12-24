import type { Declaration, Node, SourceFile, Statement } from 'typescript'

import {
  loadTypeScript,
  parseDeclarationFile,
  programOverDeclarationSource,
  type TypeScriptModule,
} from './declaration-source.js'

/**
 * One top-level `export … const|let|var <name>` found by
 * {@link scanExportedName}.
 */
export interface ExportedVariableDeclaration {
  /**
   * Where the declaration block starts: the doc comment written directly above
   * the statement when there is one, so replacing the span swaps the comment
   * with it instead of stranding it.
   */
  start: number
  /**
   * Just past the statement, the statement's own `;` included and trailing
   * trivia excluded. A caller that replaces `[start, end)` therefore has to
   * put that terminator back, or whatever followed on the same line runs
   * straight into the replacement.
   */
  end: number
  /**
   * Where this declarator starts: the name, without the `export declare const`
   * in front of it.
   */
  declaratorStart: number
  /** Just past this declarator, before any `,` that separates it from a sibling. */
  declaratorEnd: number
  /**
   * How many names the statement declares in all. More than one and
   * `[start, end)` covers names besides this one, so replacing that span would
   * delete them.
   */
  declaratorCount: number
  /** The type annotation as written, or `undefined` when there is none. */
  type?: string
}

/** What {@link scanExportedName} reads out of one declaration source. */
export interface ExportedNameScan {
  /**
   * Whether the file exports by assignment (`export = x`) at the top level,
   * which is what a build without `napi-derive`'s `type-def` feature emits.
   * Such a file cannot carry a named export at all.
   *
   * `export default x` parses as the same node and does not count: only
   * `isExportEquals` does.
   */
  exportsByAssignment: boolean
  /**
   * Whether this source already binds `name`, so that an added
   * `export declare const name` would collide with it.
   *
   * The owner is an export, or a binding in the file's own scope, whose symbol
   * has `SymbolFlags.Value` (a variable, function, class, enum or instantiated
   * namespace) or `SymbolFlags.Alias` (every `export { … }` clause, type-only
   * ones included, `export * as name` and `import name = …`). A const of the
   * same name cannot stand beside either (TS2323, TS2440).
   *
   * What does not own the name:
   * - A `type`, `interface` or non-instantiated namespace. TypeScript merges it
   *   with the const, and backing off for it would take away typed access to a
   *   real runtime export (TS2693 at every value use).
   * - A global: a `declare global { … }` member or the UMD name of
   *   `export as namespace name`. The added export shadows it.
   * - `export default`, which binds `default`, and `export * from '…'`, which
   *   is left unresolved on purpose.
   *
   * TypeScript's checker decides, because a list of syntax forms misses some,
   * such as an `export import` member that makes a namespace instantiated.
   */
  ownsName: boolean
  /**
   * Whether the file had to be bound to answer {@link ownsName}. Nothing in
   * this CLI branches on it: it exists so that a test can hold the shortcut in
   * `sourceBindsName` in place without timing anything.
   */
  checked: boolean
  /**
   * The exported variable statements that declare `name`, in source order.
   * Only these carry a span a caller can rewrite; the other export forms above
   * have no declaration here to replace.
   */
  declarations: ExportedVariableDeclaration[]
}

/**
 * How a declaration source exports `name`, and whether it exports by
 * assignment instead.
 *
 * Parsed, not pattern-matched, because a declaration file also spells both in
 * places that are not an export of the file: a doc comment copied from a
 * crate's `js_doc`, a commented-out example in a `--dts-header`, or a member of
 * a `declare namespace` / `declare module` block. Importing one of those yields
 * TS2305.
 *
 * The syntax finds the rewritable declaration and its span, and the checker
 * decides {@link ExportedNameScan.ownsName}. The program is built over the
 * source file parsed here, so binding costs no second parse.
 */
export function scanExportedName(
  source: string,
  name: string,
): ExportedNameScan {
  const typeScript = loadTypeScript()
  const sourceFile = parseDeclarationFile(source)
  const declarations: ExportedVariableDeclaration[] = []
  let exportsByAssignment = false
  for (const statement of sourceFile.statements) {
    if (typeScript.isExportAssignment(statement)) {
      // `export = x`. `export default x` is the same node without the flag,
      // and it binds `default`, never `name`.
      exportsByAssignment ||= statement.isExportEquals === true
      continue
    }
    // Only an exported variable statement leaves a declaration a caller can
    // rewrite in place. The checker below finds every other owner.
    if (
      !typeScript.isVariableStatement(statement) ||
      !statement.modifiers?.some(
        (modifier) => modifier.kind === typeScript.SyntaxKind.ExportKeyword,
      )
    ) {
      continue
    }
    for (const declaration of statement.declarationList.declarations) {
      if (
        !typeScript.isIdentifier(declaration.name) ||
        declaration.name.text !== name
      ) {
        continue
      }
      declarations.push({
        start: declarationBlockStart(source, sourceFile, statement),
        end: statement.end,
        declaratorStart: declaration.getStart(sourceFile),
        declaratorEnd: declaration.end,
        declaratorCount: statement.declarationList.declarations.length,
        type: declaration.type?.getText(sourceFile),
      })
      break
    }
  }
  const { ownsName, checked } = sourceBindsName(sourceFile, source, name)
  return { exportsByAssignment, ownsName, checked, declarations }
}

/**
 * Answers {@link ExportedNameScan.ownsName}, and whether the file had to be
 * bound to find out.
 */
function sourceBindsName(
  sourceFile: SourceFile,
  source: string,
  name: string,
): { ownsName: boolean; checked: boolean } {
  const typeScript = loadTypeScript()
  // Binding `name` takes spelling it, but an identifier may write any character
  // as a `\uXXXX` or `\u{…}` escape, and a string-literal export name
  // (`export { x as "…" }`) also as `\xXX` or across a backslash-newline. So
  // only a source with neither the name nor a backslash, as almost every header
  // is, can skip the checker. `export * from '…'` could bind it unspelled, but
  // the program below leaves that unresolved by design.
  if (!source.includes(name) && !source.includes('\\')) {
    return { ownsName: false, checked: false }
  }
  const meaning = typeScript.SymbolFlags.Alias | typeScript.SymbolFlags.Value
  const checker = programOverDeclarationSource(
    sourceFile,
    source,
  ).getTypeChecker()
  const moduleSymbol = checker.getSymbolAtLocation(sourceFile)
  const exported =
    moduleSymbol === undefined
      ? undefined
      : checker
          .getExportsOfModule(moduleSymbol)
          .find((symbol) => symbol.name === name)
  if (exported !== undefined && (exported.flags & meaning) !== 0) {
    return { ownsName: true, checked: true }
  }
  // Two colliding bindings are not exports: a top-level `declare const` in a
  // file that is not a module, which has no export table (TS2451, TS2395), and
  // an `import name = …` that a module keeps to itself (TS2440).
  return {
    ownsName: checker
      .getSymbolsInScope(sourceFile, meaning)
      .some(
        (symbol) =>
          symbol.name === name &&
          symbol.declarations?.some((declaration) =>
            declaresInFileScope(typeScript, declaration, sourceFile),
          ) === true,
      ),
    checked: true,
  }
}

/**
 * Whether `declaration` binds its name in `sourceFile`'s own scope, where a
 * generated `export declare const` would land. `getSymbolsInScope` also returns
 * every visible global, and a file can declare two kinds of those, which the
 * export shadows instead of redeclaring:
 *
 * - A `declare global { … }` member, reached through a `ModuleDeclaration`, as
 *   are the members of a `declare module '…'` or `declare namespace` block.
 * - The UMD global of `export as namespace name`. Its
 *   `NamespaceExportDeclaration` is a child of the source file, so walking up
 *   the parents does not exclude it.
 */
function declaresInFileScope(
  typeScript: TypeScriptModule,
  declaration: Declaration,
  sourceFile: SourceFile,
): boolean {
  if (
    declaration.getSourceFile() !== sourceFile ||
    typeScript.isNamespaceExportDeclaration(declaration)
  ) {
    return false
  }
  for (
    let node: Node | undefined = declaration.parent;
    node !== undefined && !typeScript.isSourceFile(node);
    node = node.parent
  ) {
    if (typeScript.isModuleDeclaration(node)) {
      return false
    }
  }
  return true
}

/**
 * Where a statement's block starts for replacement purposes: the doc comment
 * directly above it when one is there, otherwise the statement itself. Only a
 * `/** … *\/` comment separated from the statement by nothing but whitespace
 * counts, so a license banner further up is never swallowed.
 */
function declarationBlockStart(
  source: string,
  sourceFile: SourceFile,
  statement: Statement,
): number {
  const typeScript = loadTypeScript()
  const start = statement.getStart(sourceFile)
  const comments =
    typeScript.getLeadingCommentRanges(source, statement.getFullStart()) ?? []
  for (const comment of comments) {
    if (
      source.startsWith('/**', comment.pos) &&
      source.slice(comment.end, start).trim() === ''
    ) {
      return comment.pos
    }
  }
  return start
}

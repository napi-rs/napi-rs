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
   * Whether this source already binds `name` in a way that leaves no room for
   * an added `export declare const name` — as an export, or as a top-level
   * declaration the const would redeclare.
   *
   * Not simply "is it exported": TypeScript merges a value with a declaration
   * that lives only in type space, and a caller that backed off there would
   * take away typed access to a real runtime export (TS2693 at every value
   * use) while preventing no collision at all. So an exported `type`,
   * `interface` or non-instantiated namespace is *not* an owner.
   *
   * Which leaves the question of what "value space" means for every shape a
   * declaration file can take, and that is TypeScript's question to answer,
   * not this CLI's — see {@link scanExportedName}. An owner is an export the
   * checker gives `SymbolFlags.Value` (a variable, `function`, `class`,
   * `enum`, an instantiated namespace — instantiated by the binder's rules,
   * which count an aliased member such as `export import x = …` that hand-
   * written recursion over the body kept missing) or `SymbolFlags.Alias`
   * (every `export { … }` clause, its `export type { … }` and
   * `export * as name from '…'` forms, and `export import name = …`; an alias
   * collides with a local declaration of the name however it is spelled —
   * TS2323, TS2440).
   *
   * The same two flags settle a binding that is not exported at all: a
   * declaration file that is not a module has no export table, and its
   * top-level `declare const name` is a global the generated export would
   * redeclare; inside a module an `import name = …` the file keeps to itself
   * conflicts too. A top-level `type` or `interface` does not, in either
   * place — and neither does a name the file puts in the *global* scope
   * rather than its own, through a `declare global { … }` member or the UMD
   * name of `export as namespace name`: the added export shadows it instead
   * of colliding with it.
   *
   * `export default` binds `default` rather than a name, and
   * `export * from '…'` is left unresolved on purpose, so it names nothing
   * here; neither counts.
   */
  ownsName: boolean
  /**
   * Whether the file was bound to answer {@link ownsName}, or whether the
   * source was settled without it.
   *
   * Binding is skipped only for a source that can spell no such name at all —
   * see {@link scanExportedName}. Nothing in this CLI branches on it: it is
   * here so a test can hold that shortcut in place without timing anything,
   * which is the only way to notice it has quietly stopped applying.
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
 * Parsed rather than pattern-matched, because a declaration file spells both
 * in places that are not an export of it. `napi-derive` copies a crate's
 * `js_doc` through verbatim, so a doc comment can name either; a
 * `--dts-header` may carry a commented-out example of the declaration or of
 * `export = binding`, or a member of a `declare namespace` / `declare module`
 * block, which is an export of that block and not of the file. Importing any
 * of those yields TS2305, and a commented-out `export =` is not an export
 * assignment at all.
 *
 * Ownership is decided by TypeScript's own binder rather than by a list of
 * shapes this CLI enumerates. Every attempt at the list missed something —
 * a namespace export clause, an `export import` member, an alias nested one
 * level deeper — because the question is really "what does this file export,
 * and in which declaration space", and only the checker knows. So the file is
 * bound and {@link ExportedNameScan.ownsName} is read off the export symbol's
 * flags.
 *
 * The syntax is still what finds the rewritable declaration and its span, and
 * one parse serves both: the program is built over the source file parsed
 * here, so binding costs no second parse.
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
    // rewrite in place. Every other owner is found through the checker below,
    // which has no span to offer and needs none.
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
 * Whether anything in this source already binds `name` where a generated
 * `export declare const name` would land — as an export of the file, or as a
 * declaration at its top level that the const would redeclare — and whether
 * the file had to be bound to find out.
 *
 * Both questions are the checker's, and both are answered off the same
 * program. See {@link ExportedNameScan.ownsName}.
 */
function sourceBindsName(
  sourceFile: SourceFile,
  source: string,
  name: string,
): { ownsName: boolean; checked: boolean } {
  const typeScript = loadTypeScript()
  // A binding of `name` in this file has to spell it here — but it need not
  // spell it in the characters the name is made of. An identifier may write
  // any of them as a `\uXXXX` or `\u{…}` escape; a string-literal export name
  // (`export { x as "…" }`) may use `\xXX` as well, and may be broken across
  // lines with a backslash-newline continuation. TypeScript resolves every one
  // of those to the same name where a text search sees nothing. Enumerating
  // the escapes is the game that was already lost once, so the shortcut asks
  // for less: a source carrying neither the name nor a backslash *anywhere*
  // cannot spell it, and that is what almost every header is. Everything else
  // goes to the checker, which has always been able to say. The other form a
  // text search would miss is `export * from '…'`, which the program below
  // leaves unresolved by design, so nothing is skipped there either.
  if (!source.includes(name) && !source.includes('\\')) {
    return { ownsName: false, checked: false }
  }
  // A value or an alias is what a `const` of the same name cannot be written
  // beside; a type-only declaration is what it merges with.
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
  // Not every binding that collides is an export. A declaration file that is
  // not a module has no export table at all, and its top-level `declare const`
  // is a global the generated export would redeclare (TS2451, TS2395). Inside
  // a module, an `import name = …` kept to the file is likewise no export and
  // still conflicts (TS2440). Ambient declaration files put most top-level
  // declarations in the export table by themselves, so these are the leftovers
  // rather than the common case — but they are the ones a rule written around
  // exports alone would miss.
  //
  // Scoped at the source file, so a binding nested inside a namespace or a
  // function body is correctly none of this file's business, and filtered to
  // the declarations that bind in this file's own scope — see
  // {@link declaresInFileScope}.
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
 * Whether `declaration` binds its name in `sourceFile`'s own scope — the scope
 * a generated `export declare const` would land in.
 *
 * `getSymbolsInScope` answers what is *visible* at a location, and the global
 * scope is visible everywhere, so a name a file declares into that scope comes
 * back from it while colliding with nothing the file itself adds. Written here
 * is therefore not enough; written here *and at this file's top level* is the
 * question:
 *
 * - A `declare global { … }` member is a global, reached through a
 *   `ModuleDeclaration`. A module-scoped `export declare const` of the same
 *   name shadows it rather than redeclaring it. The members of an ambient
 *   `declare module '…'` block and of a `declare namespace` belong to that
 *   module or namespace instead of to the file; the checker already keeps
 *   those out of scope here, and the same walk covers them without depending
 *   on that.
 * - `export as namespace name` declares a UMD global for script consumers,
 *   not a binding in the file. Its `NamespaceExportDeclaration` is a child of
 *   the source file and so passes the walk, and it too sits happily beside an
 *   export of the same name.
 *
 * Everything else that reaches here does bind at the top level: a script
 * file's own `declare const` (appending the export makes the file a module and
 * puts both in the same scope), and a module's unexported `import name = …`.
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

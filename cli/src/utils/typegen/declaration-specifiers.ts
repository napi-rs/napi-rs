import { dirname, parse, relative, resolve } from 'node:path'

import type { Node } from 'typescript'

import {
  applyReplacements,
  loadTypeScript,
  parseDeclarationFile,
} from './declaration-source.js'

export function rebaseDeclarationSpecifiers(
  source: string,
  sourcePath: string,
  destinationPath: string,
): string {
  const replacements = collectRelativeDeclarationSpecifierReferences(
    source,
  ).map(({ end, specifier, start }) => {
    const absoluteTarget = resolve(dirname(sourcePath), specifier)
    let rebased = relative(dirname(destinationPath), absoluteTarget).replaceAll(
      '\\',
      '/',
    )
    if (!rebased.startsWith('.')) {
      rebased = `./${rebased}`
    }
    return { start, end, replacement: rebased }
  })
  return applyReplacements(source, replacements)
}

interface DeclarationSpecifierReference {
  end: number
  specifier: string
  start: number
}

export function collectRelativeDeclarationSpecifiers(source: string): string[] {
  return [
    ...new Set(
      collectRelativeDeclarationSpecifierReferences(source).map(
        ({ specifier }) => specifier,
      ),
    ),
  ]
}

/**
 * The first construct in `source` a CommonJS declaration file cannot carry,
 * or `undefined` when `source` can be copied into a `.d.cts` as it is.
 *
 * A `.d.cts` is read under `require` module-resolution mode, so a declaration
 * can mean something else there than in an ESM file, or be a syntax error. The
 * generated typedef needs none of those forms, but a `--dts-header` can carry
 * any declaration a module package can write, and copying one that resolves
 * differently would describe a module the loader is not. Such a source is
 * refused with the construct named, so the header can be fixed or `--dts`
 * pointed at a `.d.cts` source.
 *
 * What refuses, and why:
 *
 * - `export default` in any of its spellings, `export { x as default }` and
 *   `export * as default` included. In a `.d.cts` `default` is
 *   `module.exports.default`, a property the generated loader never assigns.
 *   Only top-level defaults refuse: inside a `declare module` block a default
 *   describes that module's own shape.
 * - A relative specifier with no extension or with `.js`, `.jsx`, `.ts` or
 *   `.tsx`. It resolves `.d.cts`-first under `require` mode and `.d.mts`-first
 *   under `import` mode. Module-format extensions (`.mjs`, `.mts`, `.cjs`,
 *   `.cts`) and non-script targets (`.json`, `.wasm`, `.node`, assets) resolve
 *   the same either way. Bare specifiers are allowed although a dual package's
 *   `types` can differ between the two conditions: the generated typedef's own
 *   imports are all bare.
 * - `with { … }` attributes on a runtime `import`/`export … from` statement:
 *   TS2856 in a `.cts` file. A type-only statement may keep them, and a
 *   `resolution-mode` among them pins the specifier to one mode, so that
 *   specifier may be relative.
 *
 * Everything else, `export =`, `declare global` and `/// <reference path>`
 * included, reads the same on both sides. One deliberate gap: `import('…')`
 * types inside JSDoc comments are not scanned, because they need a separate
 * JSDoc parse and the generator never emits them.
 */
export function commonJsDeclarationBarrier(source: string): string | undefined {
  const typeScript = loadTypeScript()
  const sourceFile = parseDeclarationFile(source)

  const specifierBarrier = (
    literal: import('typescript').StringLiteralLike,
  ): string | undefined => {
    if (!literal.text.startsWith('.')) {
      return undefined
    }
    const extension = parse(literal.text).ext.toLowerCase()
    if (
      extension !== '' &&
      !['.js', '.jsx', '.ts', '.tsx'].includes(extension)
    ) {
      return undefined
    }
    return `a relative '${literal.text}' specifier`
  }

  const hasResolutionMode = (
    attributes: import('typescript').ImportAttributes | undefined,
  ) =>
    attributes?.elements.some(
      (element) =>
        element.name.text === 'resolution-mode' &&
        typeScript.isStringLiteral(element.value) &&
        (element.value.text === 'import' || element.value.text === 'require'),
    ) === true

  const hasDefaultModifier = (node: Node) =>
    typeScript.canHaveModifiers(node) === true &&
    typeScript
      .getModifiers(node)
      ?.some(
        (modifier) => modifier.kind === typeScript.SyntaxKind.DefaultKeyword,
      ) === true

  const isTypeOnlyStatement = (
    node:
      | import('typescript').ImportDeclaration
      | import('typescript').ExportDeclaration,
  ) =>
    typeScript.isImportDeclaration(node)
      ? node.importClause?.isTypeOnly === true
      : node.isTypeOnly === true

  let barrier: string | undefined
  const visit = (node: Node, insideModuleDeclaration: boolean): void => {
    if (barrier !== undefined) {
      return
    }
    if (!insideModuleDeclaration && hasDefaultModifier(node)) {
      barrier = 'an `export default` declaration'
      return
    }
    if (typeScript.isModuleDeclaration(node)) {
      if (typeScript.isStringLiteralLike(node.name)) {
        barrier = specifierBarrier(node.name)
      }
      if (barrier === undefined) {
        // A `declare module`/`declare global` block's statements describe that
        // module's own shape, so a `default` export inside one is honest; its
        // specifiers still resolve relative to this file.
        typeScript.forEachChild(node, (child) => visit(child, true))
      }
      return
    }
    if (
      typeScript.isImportDeclaration(node) ||
      typeScript.isExportDeclaration(node)
    ) {
      if (node.attributes !== undefined && !isTypeOnlyStatement(node)) {
        barrier = '`with` attributes on a runtime module statement'
        return
      }
      if (
        node.moduleSpecifier !== undefined &&
        typeScript.isStringLiteralLike(node.moduleSpecifier) &&
        !hasResolutionMode(node.attributes)
      ) {
        barrier = specifierBarrier(node.moduleSpecifier)
        if (barrier !== undefined) {
          return
        }
      }
      if (
        !insideModuleDeclaration &&
        typeScript.isExportDeclaration(node) &&
        node.exportClause !== undefined &&
        ((typeScript.isNamedExports(node.exportClause) &&
          node.exportClause.elements.some(
            (element) => element.name.text === 'default',
          )) ||
          (typeScript.isNamespaceExport(node.exportClause) &&
            node.exportClause.name.text === 'default'))
      ) {
        barrier = 'a `default` re-export'
      }
      return
    }
    if (typeScript.isImportEqualsDeclaration(node)) {
      if (
        typeScript.isExternalModuleReference(node.moduleReference) &&
        typeScript.isStringLiteralLike(node.moduleReference.expression)
      ) {
        barrier = specifierBarrier(node.moduleReference.expression)
      }
      return
    }
    if (typeScript.isExportAssignment(node)) {
      if (node.isExportEquals !== true && !insideModuleDeclaration) {
        barrier = 'an `export default` declaration'
      }
      return
    }
    if (typeScript.isImportTypeNode(node)) {
      if (
        typeScript.isLiteralTypeNode(node.argument) &&
        typeScript.isStringLiteralLike(node.argument.literal) &&
        !hasResolutionMode(node.attributes)
      ) {
        barrier = specifierBarrier(node.argument.literal)
      }
      // `import('pkg').T<import('./x.js').U>` nests another specifier in the
      // type arguments — keep descending.
      if (barrier === undefined) {
        typeScript.forEachChild(node, (child) =>
          visit(child, insideModuleDeclaration),
        )
      }
      return
    }
    if (
      typeScript.isCallExpression(node) &&
      node.arguments.length >= 1 &&
      typeScript.isStringLiteralLike(node.arguments[0]) &&
      (node.expression.kind === typeScript.SyntaxKind.ImportKeyword ||
        (typeScript.isIdentifier(node.expression) &&
          node.expression.text === 'require'))
    ) {
      barrier = specifierBarrier(node.arguments[0])
      return
    }
    typeScript.forEachChild(node, (child) =>
      visit(child, insideModuleDeclaration),
    )
  }
  for (const statement of sourceFile.statements) {
    visit(statement, false)
  }
  if (barrier === undefined) {
    // `/// <reference types>` resolves through module resolution — a relative
    // name can diverge the same way a relative specifier can. `path`
    // references are file-path resolution and carry over honestly.
    for (const reference of typeScript.preProcessFile(source, true, true)
      .typeReferenceDirectives) {
      if (
        reference.fileName.startsWith('.') &&
        reference.resolutionMode === undefined
      ) {
        barrier = `a relative '/// <reference types="${reference.fileName}" />' directive`
        break
      }
    }
  }
  return barrier
}

function collectRelativeDeclarationSpecifierReferences(
  source: string,
): DeclarationSpecifierReference[] {
  const typeScript = loadTypeScript()
  const sourceFile = parseDeclarationFile(source)
  const references: DeclarationSpecifierReference[] = []
  const addStringLiteral = (node: import('typescript').StringLiteralLike) => {
    if (!node.text.startsWith('.')) {
      return
    }
    references.push({
      start: node.getStart(sourceFile) + 1,
      end: node.end - 1,
      specifier: node.text,
    })
  }
  const visit = (node: import('typescript').Node) => {
    if (
      (typeScript.isImportDeclaration(node) ||
        typeScript.isExportDeclaration(node)) &&
      node.moduleSpecifier &&
      typeScript.isStringLiteralLike(node.moduleSpecifier)
    ) {
      addStringLiteral(node.moduleSpecifier)
    } else if (
      typeScript.isImportTypeNode(node) &&
      typeScript.isLiteralTypeNode(node.argument) &&
      typeScript.isStringLiteralLike(node.argument.literal)
    ) {
      addStringLiteral(node.argument.literal)
    } else if (
      typeScript.isModuleDeclaration(node) &&
      typeScript.isStringLiteralLike(node.name)
    ) {
      addStringLiteral(node.name)
    } else if (
      typeScript.isExternalModuleReference(node) &&
      node.expression &&
      typeScript.isStringLiteralLike(node.expression)
    ) {
      addStringLiteral(node.expression)
    } else if (
      typeScript.isCallExpression(node) &&
      node.arguments.length >= 1 &&
      typeScript.isStringLiteralLike(node.arguments[0]) &&
      (node.expression.kind === typeScript.SyntaxKind.ImportKeyword ||
        (typeScript.isIdentifier(node.expression) &&
          node.expression.text === 'require'))
    ) {
      addStringLiteral(node.arguments[0])
    }
    typeScript.forEachChild(node, visit)
  }
  visit(sourceFile)

  const preprocessed = typeScript.preProcessFile(source, true, true)
  for (const reference of [
    ...preprocessed.referencedFiles,
    ...preprocessed.typeReferenceDirectives,
  ]) {
    if (reference.fileName.startsWith('.')) {
      references.push({
        start: reference.pos,
        end: reference.end,
        specifier: reference.fileName,
      })
    }
  }

  return references
    .filter(
      (reference, index, all) =>
        all.findIndex(
          (candidate) =>
            candidate.start === reference.start &&
            candidate.end === reference.end,
        ) === index,
    )
    .sort((left, right) => left.start - right.start)
}

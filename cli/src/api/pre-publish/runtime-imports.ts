import { existsSync, lstatSync } from 'node:fs'
import { createRequire } from 'node:module'

import { readFileAsync } from '../../utils/index.js'

import { resolveReleasePackageContentPath } from './shared.js'

const require = createRequire(import.meta.url)

export const wasiRuntimeDependencies = [
  '@napi-rs/wasm-runtime',
  '@emnapi/core',
  '@emnapi/runtime',
  // Only the loaders generated for an addon with `napi.wasm.asyncRuntime` set
  // import it. `releasePackageRuntimeImports` matches by prefix, so the package
  // root and any subpath (`@napi-rs/async-runtime/workerd`) both count.
  '@napi-rs/async-runtime',
  'buffer',
]

type TypeScriptModule = typeof import('typescript')
let loadedTypeScript: TypeScriptModule | undefined

export async function releasePackageRuntimeImports(
  pkgDir: string,
  packageName: string,
  packageFiles: string[],
) {
  const runtimeImports = new Set<string>()
  for (const file of packageFiles) {
    if (!/\.(?:cjs|mjs|js)$/.test(file)) {
      continue
    }
    const path = resolveReleasePackageContentPath(pkgDir, file, packageName)
    if (!existsSync(path) || !lstatSync(path).isFile()) {
      continue
    }
    const source = await readFileAsync(path, 'utf8')
    for (const specifier of staticModuleSpecifiers(source, path)) {
      const dependency = wasiRuntimeDependencies.find(
        (candidate) =>
          specifier === candidate || specifier.startsWith(`${candidate}/`),
      )
      if (dependency) runtimeImports.add(dependency)
    }
  }
  return runtimeImports
}

function staticModuleSpecifiers(source: string, path: string) {
  const typescript = loadTypeScript()
  const sourceFile = typescript.createSourceFile(
    path,
    source,
    typescript.ScriptTarget.Latest,
    true,
    typescript.ScriptKind.JS,
  )
  const specifiers = new Set<string>()
  const addSpecifier = (value: unknown) => {
    if (typeof value === 'string') specifiers.add(value)
  }
  const visit = (node: import('typescript').Node) => {
    if (
      (typescript.isImportDeclaration(node) ||
        typescript.isExportDeclaration(node)) &&
      node.moduleSpecifier &&
      typescript.isStringLiteralLike(node.moduleSpecifier)
    ) {
      addSpecifier(node.moduleSpecifier.text)
    } else if (
      typescript.isImportEqualsDeclaration(node) &&
      typescript.isExternalModuleReference(node.moduleReference) &&
      node.moduleReference.expression &&
      typescript.isStringLiteralLike(node.moduleReference.expression)
    ) {
      addSpecifier(node.moduleReference.expression.text)
    } else if (
      typescript.isCallExpression(node) &&
      node.arguments.length === 1 &&
      typescript.isStringLiteralLike(node.arguments[0]) &&
      (node.expression.kind === typescript.SyntaxKind.ImportKeyword ||
        (typescript.isIdentifier(node.expression) &&
          node.expression.text === 'require') ||
        (typescript.isPropertyAccessExpression(node.expression) &&
          typescript.isIdentifier(node.expression.expression) &&
          node.expression.expression.text === 'require' &&
          node.expression.name.text === 'resolve'))
    ) {
      addSpecifier(node.arguments[0].text)
    }
    typescript.forEachChild(node, visit)
  }
  visit(sourceFile)
  return specifiers
}

function loadTypeScript(): TypeScriptModule {
  loadedTypeScript ??= require('typescript') as TypeScriptModule
  return loadedTypeScript
}

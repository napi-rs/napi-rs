import { createHash } from 'node:crypto'
import { realpathSync } from 'node:fs'
import {
  basename,
  dirname,
  isAbsolute,
  join,
  relative,
  resolve,
  sep,
} from 'node:path'
import { fileURLToPath } from 'node:url'

import type { CargoWorkspaceMetadata } from '../../utils/index.js'

export function stripWindowsVerbatimPrefix(path: string): string {
  if (path.length >= 8 && path.slice(0, 8).toUpperCase() === '\\\\?\\UNC\\') {
    return `\\\\${path.slice(8)}`
  }
  if (
    path.startsWith('\\\\?\\') &&
    path.length >= 6 &&
    ((path[4] >= 'A' && path[4] <= 'Z') ||
      (path[4] >= 'a' && path[4] <= 'z')) &&
    path[5] === ':'
  ) {
    return path.slice(4)
  }
  return path
}

export function compareCodeUnits(a: string, b: string): number {
  return a < b ? -1 : a > b ? 1 : 0
}

export function canonicalizeNearestExistingPrefix(path: string): string {
  let current = stripWindowsVerbatimPrefix(resolve(path))
  const missingSegments: string[] = []
  while (true) {
    try {
      return stripWindowsVerbatimPrefix(
        join(realpathSync.native(current), ...missingSegments),
      )
    } catch (error) {
      const code = (error as NodeJS.ErrnoException).code
      if (code !== 'ENOENT' && code !== 'ENOTDIR') {
        return stripWindowsVerbatimPrefix(join(current, ...missingSegments))
      }
      const parent = dirname(current)
      if (parent === current) {
        return stripWindowsVerbatimPrefix(join(current, ...missingSegments))
      }
      missingSegments.unshift(basename(current))
      current = parent
    }
  }
}

function lexicalRelativeWithinWorkspace(
  path: string,
  workspaceRoot: string,
): string | undefined {
  const relativePath = relative(workspaceRoot, path)
  if (
    isAbsolute(relativePath) ||
    relativePath === '..' ||
    relativePath.startsWith(`..${sep}`)
  ) {
    return undefined
  }
  return relativePath === '' ? '.' : relativePath.split(sep).join('/')
}

// The type-def cache folder name feeds `NAPI_TYPE_DEF_TMP_FOLDER`, which
// napi-build marks `rerun-if-env-changed`. Any absolute path baked into it
// makes two checkouts of the same workspace (e.g. git worktrees) sharing a
// `CARGO_TARGET_DIR` rerun the build script and recompile the addon on every
// alternation, even though Cargo itself would reuse the artifacts: Cargo
// fingerprints workspace packages by their workspace-relative path. Identify
// paths inside the workspace the same way. Paths outside it (registry and git
// sources, `CARGO_HOME` config) are left absolute; they are shared by every
// checkout anyway.
function relativeWithinWorkspace(
  path: string,
  workspaceRoot: string | undefined,
): string | undefined {
  if (!workspaceRoot) {
    return undefined
  }
  const cleanPath = stripWindowsVerbatimPrefix(path)
  const cleanWorkspaceRoot = stripWindowsVerbatimPrefix(workspaceRoot)
  const lexical = lexicalRelativeWithinWorkspace(cleanPath, cleanWorkspaceRoot)
  if (lexical !== undefined) {
    return lexical
  }
  const canonicalPath = canonicalizeNearestExistingPrefix(cleanPath)
  const canonicalWorkspaceRoot =
    canonicalizeNearestExistingPrefix(cleanWorkspaceRoot)
  return lexicalRelativeWithinWorkspace(canonicalPath, canonicalWorkspaceRoot)
}

export function toWorkspaceRelativePath(
  path: string,
  workspaceRoot: string | undefined,
): string {
  return relativeWithinWorkspace(path, workspaceRoot) ?? path
}

const WORKSPACE_ROOT_PLACEHOLDER = '$WORKSPACE_ROOT'

interface ParsedPathPackageId {
  prefix: string
  rawUrl: string
  suffix: string
}

// Parses Cargo path package IDs in both formats emitted by `cargo metadata`:
// - current (`PkgIdSpec`): `path+file:///ws/crate#name@1.0.0`
// - legacy (`Display`):    `name 1.0.0 (path+file:///ws/crate)`
function parsePathPackageId(id: string): ParsedPathPackageId | undefined {
  if (id.startsWith('path+')) {
    const rawUrl = id.slice('path+'.length)
    return rawUrl.length > 0 && !rawUrl.includes(' ')
      ? { prefix: 'path+', rawUrl, suffix: '' }
      : undefined
  }
  if (!id.endsWith(')')) {
    return undefined
  }
  const firstSpace = id.indexOf(' ')
  if (firstSpace <= 0) {
    return undefined
  }
  const secondSpace = id.indexOf(' ', firstSpace + 1)
  if (secondSpace <= firstSpace + 1) {
    return undefined
  }
  const sourcePrefix = ' (path+'
  if (!id.startsWith(sourcePrefix, secondSpace)) {
    return undefined
  }
  const urlStart = secondSpace + sourcePrefix.length
  const rawUrl = id.slice(urlStart, -1)
  if (rawUrl.length === 0 || rawUrl.includes(' ')) {
    return undefined
  }
  return {
    prefix: id.slice(0, urlStart),
    rawUrl,
    suffix: ')',
  }
}

export function normalizeWorkspacePackageId(
  id: string,
  workspaceRoot: string | undefined,
): string {
  if (!workspaceRoot) {
    return id
  }
  const parsed = parsePathPackageId(id)
  if (!parsed) {
    return id
  }
  let url: URL
  try {
    url = new URL(parsed.rawUrl)
  } catch {
    return id
  }
  if (url.protocol !== 'file:') {
    return id
  }
  const fileUrl = new URL(url.href)
  fileUrl.search = ''
  fileUrl.hash = ''
  let packagePath: string
  try {
    packagePath = fileURLToPath(fileUrl)
  } catch {
    return id
  }
  const relativePath = relativeWithinWorkspace(packagePath, workspaceRoot)
  if (relativePath === undefined) {
    return id
  }
  const encodedSubpath =
    relativePath === '.'
      ? ''
      : `/${relativePath.split('/').map(encodeURIComponent).join('/')}`
  const normalizedHash =
    parsed.prefix === 'path+' &&
    url.hash.startsWith('#') &&
    url.hash.length > 1 &&
    !url.hash.includes('@')
      ? `#${encodeURIComponent(basename(packagePath))}@${url.hash.slice(1)}`
      : url.hash
  return `${parsed.prefix}file://${WORKSPACE_ROOT_PLACEHOLDER}${encodedSubpath}${url.search}${normalizedHash}${parsed.suffix}`
}

export function getCargoDependencyGraphFingerprint(
  metadata: CargoWorkspaceMetadata,
  rootPackageId: string,
): string {
  const normalizeId = (id: string) =>
    normalizeWorkspacePackageId(id, metadata.workspace_root)
  const packages = new Map(metadata.packages.map((pkg) => [pkg.id, pkg]))
  const nodes = new Map(
    (metadata.resolve?.nodes ?? []).map((node) => [node.id, node]),
  )
  const pending = [rootPackageId]
  const visited = new Set<string>()
  const graph = []

  while (pending.length > 0) {
    const id = pending.pop()!
    if (visited.has(id)) {
      continue
    }
    visited.add(id)

    const node = nodes.get(id)
    const pkg = packages.get(id)
    const dependencies = (node?.deps ?? [])
      .map((dependency) => ({
        name: dependency.name,
        pkg: normalizeId(dependency.pkg),
        kinds: dependency.dep_kinds
          .map(({ kind, target }) => ({ kind, target }))
          .sort(
            (left, right) =>
              compareCodeUnits(left.kind ?? '', right.kind ?? '') ||
              compareCodeUnits(left.target ?? '', right.target ?? ''),
          ),
      }))
      .sort((left, right) =>
        compareCodeUnits(JSON.stringify(left), JSON.stringify(right)),
      )
    for (const dependency of node?.deps ?? []) {
      pending.push(dependency.pkg)
    }

    graph.push({
      id: normalizeId(id),
      manifestPath:
        pkg?.manifest_path &&
        toWorkspaceRelativePath(pkg.manifest_path, metadata.workspace_root),
      resolvedFeatures: [...(node?.features ?? [])].sort(compareCodeUnits),
      dependencies,
      declaredDependencies: (pkg?.dependencies ?? [])
        .map((dependency) => ({
          name: dependency.name,
          source: dependency.source,
          requirement: dependency.req,
          kind: dependency.kind,
          rename: dependency.rename,
          optional: dependency.optional,
          usesDefaultFeatures: dependency.uses_default_features,
          features: [...dependency.features].sort(compareCodeUnits),
          target: dependency.target,
          registry: dependency.registry,
        }))
        .sort((left, right) =>
          compareCodeUnits(JSON.stringify(left), JSON.stringify(right)),
        ),
      declaredFeatures: Object.entries(pkg?.features ?? {})
        .map(
          ([name, features]) =>
            [name, [...features].sort(compareCodeUnits)] as const,
        )
        .sort(([left], [right]) => compareCodeUnits(left, right)),
    })
  }

  graph.sort((left, right) => compareCodeUnits(left.id, right.id))
  return createHash('sha256').update(JSON.stringify(graph)).digest('hex')
}

import { isAbsolute, relative, resolve, sep } from 'node:path'

import { debugFactory, type Target } from '../../utils/index.js'

export const debug = debugFactory('pre-publish')

export interface PreparedReleasePackage {
  artifactPath: string
  filename: string
  packageDir: string
}

export interface PreparedPrePublish {
  npmClient: string
  packageName: string
  packageVersion: string
  releasePackages: PreparedReleasePackage[]
  workspaceRoot?: string
}

export function asRecord(value: unknown): Record<string, unknown> | undefined {
  return typeof value === 'object' && value !== null && !Array.isArray(value)
    ? (value as Record<string, unknown>)
    : undefined
}

export function pathIsWithin(root: string, path: string) {
  const relativePath = relative(resolve(root), resolve(path))
  return (
    relativePath === '' ||
    (!isAbsolute(relativePath) &&
      relativePath !== '..' &&
      !relativePath.startsWith(`..${sep}`))
  )
}

export interface ReleasePackageValidationOptions {
  pkgDir: string
  rootDir: string
  packageName: string
  binaryName: string
  target: Target
  requireDirectBufferDependency: boolean
  /** Emscripten only: whether `create-npm-dirs` wrote the browser entry. */
  emscriptenSupportsBrowser?: boolean
}

export interface ReleasePackageMaterializationPlan {
  target: Target
  pkgDir: string
  rootDir: string
  stagedPkgDir?: string
  packageFiles: string[]
  declarationDependencies: string[]
  updateManifest: boolean
}

export interface ReleasePackageManifest {
  name?: string
  type?: unknown
  cpu?: unknown
  os?: unknown
  main?: unknown
  types?: unknown
  browser?: unknown
  files?: unknown
  exports?: unknown
  dependencies?: unknown
  scripts?: unknown
}

export function resolveReleasePackageContentPath(
  pkgDir: string,
  file: string,
  packageName: string,
) {
  const normalizedFile = file.replaceAll('\\', '/')
  if (
    normalizedFile.length === 0 ||
    isAbsolute(file) ||
    normalizedFile.split('/').some((segment) => segment === '..')
  ) {
    throw new Error(
      `Release package ${packageName} path escapes its package directory: ${file}`,
    )
  }
  const path = resolve(pkgDir, file)
  if (!pathIsWithin(pkgDir, path)) {
    throw new Error(
      `Release package ${packageName} path escapes its package directory: ${file}`,
    )
  }
  return path
}

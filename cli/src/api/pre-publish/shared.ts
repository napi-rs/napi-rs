import { isAbsolute, resolve } from 'node:path'

import type { applyDefaultPrePublishOptions } from '../../def/pre-publish.js'
import {
  debugFactory,
  managedPackagePathIsWithin,
  type Target,
} from '../../utils/index.js'

export const debug = debugFactory('pre-publish')

export type ResolvedPrePublishOptions = ReturnType<
  typeof applyDefaultPrePublishOptions
>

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
  if (!managedPackagePathIsWithin(pkgDir, path)) {
    throw new Error(
      `Release package ${packageName} path escapes its package directory: ${file}`,
    )
  }
  return path
}

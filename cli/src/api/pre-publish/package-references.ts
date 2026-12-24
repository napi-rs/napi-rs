import type {
  CommonPackageJsonFields,
  RootPublisher,
} from '../../utils/index.js'

import { normalizePackageTarget } from './legacy-exports.js'
import { rootPublisherRewritesRootExports } from './root-publisher.js'
import { asRecord } from './shared.js'

const THREADLESS_WASI_ROOT_SUBPATHS = new Set([
  './workerd',
  './wasm',
  './wasm.wasm',
])

export function collectRootPackagePathReferences(
  packageJson: CommonPackageJsonFields,
  rootPublisher?: RootPublisher,
) {
  const files = new Set<string>()
  addLegacyPackageFileReference(files, packageJson.main)
  if (packageJson.main === undefined && packageJson.exports === undefined) {
    addLegacyPackageFileReference(files, 'index.js')
  }
  addLegacyPackageFileReference(files, packageJson.module)
  addLegacyPackageFileReference(files, packageJson.types)
  addLegacyPackageFileReference(
    files,
    (packageJson as CommonPackageJsonFields & { typings?: unknown }).typings,
  )
  addLegacyPackageFileReference(files, packageJson.browser)

  // Validate the export map(s) that will actually ship. Under a declared
  // manifest-rewriting publisher (pnpm/yarn), `publishConfig.exports` replaces
  // the local `exports` in the published manifest, so only the
  // publish-effective map matters: the local map may reference
  // development-only sources (e.g. `dev: ./src/*.ts` conditions) that are
  // never packed. Under npm and Yarn Classic — or when no publisher is
  // declared — the raw `exports` ships as-is, so validate both maps.
  const publishConfig = asRecord(packageJson.publishConfig)
  const hasPublishConfigExports =
    publishConfig &&
    Object.prototype.hasOwnProperty.call(publishConfig, 'exports')
  const rawExportsReplacedOnPublish =
    hasPublishConfigExports && rootPublisherRewritesRootExports(rootPublisher)
  if (!rawExportsReplacedOnPublish) {
    collectRootExportFileReferences(files, packageJson.exports)
  }
  if (hasPublishConfigExports) {
    collectRootExportFileReferences(files, publishConfig.exports)
  }
  return [...files]
}

export function addLegacyPackageFileReference(
  files: Set<string>,
  target: unknown,
) {
  if (typeof target === 'string') {
    addPackageFileReference(files, normalizePackageTarget(target))
  }
}

function collectRootExportFileReferences(
  files: Set<string>,
  exportsField: unknown,
) {
  const exportsMap = asRecord(exportsField)
  if (
    exportsMap &&
    Object.keys(exportsMap).some((key) => key.startsWith('.'))
  ) {
    for (const [subpath, target] of Object.entries(exportsMap)) {
      if (
        !subpath.includes('*') &&
        !THREADLESS_WASI_ROOT_SUBPATHS.has(subpath)
      ) {
        collectPackageTargetFileReferences(files, target)
      }
    }
    return
  }
  collectPackageTargetFileReferences(files, exportsField)
}

export function collectPackageTargetFileReferences(
  files: Set<string>,
  target: unknown,
) {
  if (typeof target === 'string') {
    addPackageFileReference(files, target)
  } else if (Array.isArray(target)) {
    for (const entry of target) {
      collectPackageTargetFileReferences(files, entry)
    }
  } else if (typeof target === 'object' && target !== null) {
    for (const entry of Object.values(target)) {
      collectPackageTargetFileReferences(files, entry)
    }
  }
}

function addPackageFileReference(files: Set<string>, target: string) {
  if (
    !target.startsWith('./') ||
    target.includes('*') ||
    target.endsWith('/')
  ) {
    return
  }
  const file = target.slice(2).replaceAll('\\', '/')
  if (
    file.length === 0 ||
    file.split('/').some((segment) => segment === '..')
  ) {
    return
  }
  files.add(file)
}

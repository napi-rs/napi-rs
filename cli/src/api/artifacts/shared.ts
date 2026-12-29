import { stat } from 'node:fs/promises'

import {
  canonicalizeManagedPackagePath,
  debugFactory,
  managedPackagePathIsWithin,
  resolveArtifactRelativePath,
} from '../../utils/index.js'

export const debug = debugFactory('artifacts')

export interface WasiArtifactSource {
  dir: string
  files: Map<string, string>
}

export interface PendingWrite {
  content: Buffer
  source: string
}

export async function regularFileExists(path: string) {
  try {
    return (await stat(path)).isFile()
  } catch {
    return false
  }
}

// Root entry names come from `package.json#main` or WASI loader metadata and
// may be nested (e.g. `nested/binding.js`). The lexical check in
// resolveArtifactRelativePath cannot see symlinked intermediate directories,
// and the file-system transaction only guards the workspace boundary, so a
// symlinked parent could redirect a pending write into a sibling package.
// Canonicalizing the destination's nearest existing ancestor closes that gap.
export function resolvePackageRootEntry(
  packageRoot: string,
  entry: string,
  description: string,
) {
  const resolved = resolveArtifactRelativePath(packageRoot, entry, description)
  const canonical = canonicalizeManagedPackagePath(resolved.absolute)
  if (!managedPackagePathIsWithin(packageRoot, canonical)) {
    throw new Error(
      `${description} resolves outside the package root through a symlinked path: ${entry}`,
    )
  }
  return resolved
}

export function addPendingWrite(
  writes: Map<string, PendingWrite>,
  destination: string,
  source: string,
  content: Buffer,
) {
  const existing = writes.get(destination)
  if (existing) {
    if (!existing.content.equals(content)) {
      throw new Error(
        `Conflicting artifacts target ${destination}: ${existing.source} and ${source}`,
      )
    }
    return
  }
  writes.set(destination, { content, source })
}

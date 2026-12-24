import {
  emscriptenPackageLayout,
  parseWasiArtifactMetadata,
  readFileAsync,
  type Target,
  wasiLoaderSuffix,
  wasiTargetHasThreads,
} from '../../utils/index.js'

import {
  assertRegularFile,
  fileMode,
  pathExists,
  pathsReferToSameFile,
  resolveManagedPath,
} from './paths.js'
import type { RenameTransactionPlan } from './transaction-plan.js'

interface ManagedFileRename {
  source: string
  destination: string
}

interface PlannedManagedFileRename extends ManagedFileRename {
  replacesSameFile: boolean
}

export function createManagedWasiFiles(binaryName: string, targets: Target[]) {
  const files = new Set<string>()
  const add = (suffix: string) => files.add(`${binaryName}.${suffix}`)
  const wasiTargets = targets.filter((target) => target.platform === 'wasi')
  const flavors =
    wasiTargets.length > 0
      ? wasiTargets.map((target) => ({
          hasThreads: wasiTargetHasThreads(target),
          platformArchABI: target.platformArchABI,
        }))
      : [{ hasThreads: true, platformArchABI: 'wasm32-wasi' }]

  for (const flavor of flavors) {
    const loaderSuffix = wasiLoaderSuffix(flavor.platformArchABI)
    for (const suffix of [
      `${flavor.platformArchABI}.wasm`,
      `${flavor.platformArchABI}.debug.wasm`,
      `${loaderSuffix}.cjs`,
      `${loaderSuffix}.d.cts`,
      `${loaderSuffix}-browser.js`,
    ]) {
      add(suffix)
    }
    if (!flavor.hasThreads) {
      for (const suffix of [
        `${flavor.platformArchABI}.wasm.d.ts`,
        `${flavor.platformArchABI}.wasm.d.mts`,
        `${flavor.platformArchABI}.workerd.mjs`,
        `${flavor.platformArchABI}.workerd.d.mts`,
        `${loaderSuffix}-deferred.js`,
        `${loaderSuffix}-deferred.d.ts`,
      ]) {
        add(suffix)
      }
    }
  }

  for (const target of targets) {
    if (target.platform === 'emscripten') {
      const layout = emscriptenPackageLayout(
        binaryName,
        target.platformArchABI,
        true,
      )
      for (const file of layout.packageFiles) {
        files.add(file)
      }
      add(`${target.platformArchABI}.debug.wasm`)
    }
  }

  add('wasm')
  add('debug.wasm')
  return files
}

export function createManagedWasiRenames(
  oldName: string,
  newName: string,
  targets: Target[],
) {
  const renames = new Map<string, string>()
  for (const oldFile of createManagedWasiFiles(oldName, targets)) {
    renames.set(oldFile, `${newName}${oldFile.slice(oldName.length)}`)
  }
  return renames
}

function replaceManagedTextReferences(
  content: string,
  fileRenames: Map<string, string>,
  packageRenames: Map<string, string>,
) {
  const references = new Map<
    string,
    { replacement: string; packageName: boolean }
  >()
  for (const [name, replacement] of fileRenames) {
    references.set(name, { replacement, packageName: false })
  }
  for (const [name, replacement] of packageRenames) {
    references.set(name, { replacement, packageName: true })
  }
  if (references.size === 0) {
    return content
  }

  const pattern = new RegExp(
    [...references.keys()]
      .sort((left, right) => right.length - left.length)
      .map((name) => name.replace(/[.*+?^${}()|[\]\\]/g, '\\$&'))
      .join('|'),
    'g',
  )
  return content.replace(pattern, (name: string, offset: number) => {
    const reference = references.get(name)!
    const previous = content[offset - 1]
    const next = content[offset + name.length]
    if (reference.packageName) {
      if (previous && /[A-Za-z0-9._~@/-]/.test(previous)) {
        return name
      }
      if (next && next !== '/' && /[A-Za-z0-9._~-]/.test(next)) {
        return name
      }
    } else {
      if (previous && /[A-Za-z0-9._-]/.test(previous)) {
        return name
      }
      if (next && /[A-Za-z0-9._-]/.test(next)) {
        return name
      }
    }
    return reference.replacement
  })
}

export function collectManagedFileRenames(
  directory: string,
  renames: Map<string, string>,
) {
  const operations: ManagedFileRename[] = []
  for (const [oldFile, newFile] of renames) {
    const source = resolveManagedPath(
      directory,
      oldFile,
      'Managed rename source',
    )
    const destination = resolveManagedPath(
      directory,
      newFile,
      'Managed rename destination',
    )
    if (source !== destination && pathExists(source)) {
      assertRegularFile(source, 'Managed rename source')
      operations.push({ source, destination })
    }
  }
  return operations
}

export function preflightManagedFileRenames(operations: ManagedFileRename[]) {
  const operationsBySource = new Map<string, ManagedFileRename>()
  const sources = new Set<string>()
  const destinations = new Map<string, string>()

  for (const operation of operations) {
    const existingSource = operationsBySource.get(operation.source)
    if (existingSource) {
      if (existingSource.destination !== operation.destination) {
        throw new Error(
          `Managed rename source ${operation.source} has conflicting destinations ${existingSource.destination} and ${operation.destination}`,
        )
      }
      continue
    }
    operationsBySource.set(operation.source, operation)
    sources.add(operation.source)

    const existingDestination = destinations.get(operation.destination)
    if (existingDestination) {
      throw new Error(
        `Managed rename destination ${operation.destination} is targeted by both ${existingDestination} and ${operation.source}`,
      )
    }
    destinations.set(operation.destination, operation.source)
  }

  const planned: PlannedManagedFileRename[] = []
  for (const operation of operationsBySource.values()) {
    const replacesSameFile =
      pathExists(operation.destination) &&
      pathsReferToSameFile(operation.source, operation.destination)
    if (
      pathExists(operation.destination) &&
      !sources.has(operation.destination) &&
      !replacesSameFile
    ) {
      throw new Error(
        `Cannot rename managed file ${operation.source}: destination already exists: ${operation.destination}`,
      )
    }
    planned.push({ ...operation, replacesSameFile })
  }
  return planned
}

export async function prepareManagedFileRenames(
  plan: RenameTransactionPlan,
  operations: PlannedManagedFileRename[],
  fileRenames: Map<string, string>,
  packageRenames: Map<string, string>,
) {
  const destinations = new Set(
    operations.map((operation) => operation.destination),
  )
  for (const operation of operations) {
    const mode = fileMode(operation.source, 'Managed rename source')
    const content = await readFileAsync(operation.source)
    plan.addWrite(
      operation.destination,
      operation.source.endsWith('.wasm')
        ? content
        : replaceManagedTextReferences(
            content.toString('utf8'),
            fileRenames,
            packageRenames,
          ),
      mode,
      operation.replacesSameFile ? operation.source : undefined,
    )
    if (!operation.replacesSameFile && !destinations.has(operation.source)) {
      plan.removals.add(operation.source)
    }
  }
}

export async function prepareManagedTextWrite(
  plan: RenameTransactionPlan,
  path: string,
  fileRenames: Map<string, string>,
  packageRenames: Map<string, string>,
) {
  if (plan.hasWrite(path) || !pathExists(path) || path.endsWith('.wasm')) {
    return
  }
  const mode = fileMode(path, 'Managed text file')
  const content = await readFileAsync(path, 'utf8')
  const updated = replaceManagedTextReferences(
    content,
    fileRenames,
    packageRenames,
  )
  if (updated !== content) {
    plan.addWrite(path, updated, mode)
  }
}

function managedPackageReadme(packageName: string, target: Target) {
  return `# \`${packageName}-${target.platformArchABI}\`

This is the **${target.triple}** binary for \`${packageName}\`
`
}

export async function prepareManagedPackageReadme(
  plan: RenameTransactionPlan,
  directory: string,
  oldPackageName: string,
  newPackageName: string,
  target: Target,
) {
  const path = resolveManagedPath(
    directory,
    'README.md',
    'Managed package README',
  )
  if (!pathExists(path)) {
    return
  }
  const mode = fileMode(path, 'Managed package README')
  const content = await readFileAsync(path, 'utf8')
  if (content === managedPackageReadme(oldPackageName, target)) {
    plan.addWrite(path, managedPackageReadme(newPackageName, target), mode)
  }
}

export function managedRootEntries(content: string) {
  try {
    const metadata = parseWasiArtifactMetadata(content)
    if (!metadata) {
      return []
    }
    return [
      ...(metadata.rootEntry ? [metadata.rootEntry] : []),
      ...metadata.managedRootEntries,
    ]
  } catch {
    return []
  }
}

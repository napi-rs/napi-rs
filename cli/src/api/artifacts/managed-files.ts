import { join, resolve } from 'node:path'

import {
  AVAILABLE_TARGETS,
  commitFileSystemTransaction,
  emscriptenPackageLayout,
  fileExists,
  parseTriple,
  readFileAsync,
  readWasiArtifactMetadata,
  readdirAsync,
  type Target,
  wasiLoaderSuffix,
  wasiTargetHasThreads,
} from '../../utils/index.js'

import { artifactName } from './scan.js'
import {
  type PendingWrite,
  resolvePackageRootEntry,
  type WasiArtifactSource,
} from './shared.js'

// Removed configured targets are recognizable only when their output identity
// belongs to napi-rs's supported target set.
export const supportedArtifactTargets = AVAILABLE_TARGETS.map(parseTriple)

export function requiredWasiFiles(binaryName: string, target: Target) {
  const loaderSuffix = wasiLoaderSuffix(target.platformArchABI)
  const files = [
    `${binaryName}.${loaderSuffix}.cjs`,
    `${binaryName}.${loaderSuffix}.d.cts`,
    `${binaryName}.${loaderSuffix}-browser.js`,
  ]
  if (wasiTargetHasThreads(target)) {
    files.push('wasi-worker.mjs', 'wasi-worker-browser.mjs')
  } else {
    files.push(
      `${binaryName}.${loaderSuffix}-deferred.js`,
      `${binaryName}.${loaderSuffix}-deferred.d.ts`,
    )
  }
  return files
}

export async function findArtifactSource(
  candidateDirs: string[],
  target: Target,
  requiredFiles: string[],
  optionalFiles: string[] = [],
): Promise<WasiArtifactSource> {
  const failures: string[] = []
  for (const dir of candidateDirs) {
    const files = new Map<string, string>()
    const missing: string[] = []
    for (const fileName of requiredFiles) {
      const path = join(dir, fileName)
      if (await fileExists(path)) {
        files.set(fileName, path)
      } else {
        missing.push(fileName)
      }
    }
    for (const fileName of optionalFiles) {
      const path = join(dir, fileName)
      if (await fileExists(path)) {
        files.set(fileName, path)
      }
    }
    if (missing.length === 0) {
      return { dir, files }
    }
    const failure = `${dir} (missing ${missing.join(', ')})`
    // A candidate containing part of a loader set is authoritative but
    // incomplete. Falling through would combine it with stale local outputs.
    if (files.size > 0) {
      throw new Error(
        `Incomplete artifact source found for ${target.triple}: ${failure}`,
      )
    }
    failures.push(failure)
  }
  throw new Error(
    `No complete artifact source found for ${target.triple}: ${failures.join(
      '; ',
    )}`,
  )
}

export async function removeTargetDestinations(
  reconciliationRoot: string,
  packageRoot: string,
  npmDir: string,
  binaryName: string,
  targets: Target[],
  protectedSourcePaths: Set<string>,
) {
  const paths = targets.flatMap((target) =>
    targetDestinationPaths(packageRoot, npmDir, binaryName, target),
  )
  for (const target of targets) {
    if (target.platform !== 'emscripten') {
      continue
    }
    const { glue } = emscriptenPackageLayout(
      binaryName,
      target.platformArchABI,
      true,
    )
    for (const fileName of allManagedEmscriptenFiles(binaryName, target)) {
      const path = join(packageRoot, fileName)
      if (await isOwnedEmscriptenRootFile(path, fileName, glue, true)) {
        paths.push(path)
      }
    }
  }
  const removals = [
    ...new Set(
      paths.filter((path) => !protectedSourcePaths.has(resolve(path))),
    ),
  ]
  if (removals.length > 0) {
    await commitFileSystemTransaction(reconciliationRoot, [], removals)
  }
}

function targetDestinationPaths(
  packageRoot: string,
  npmDir: string,
  binaryName: string,
  target: Target,
) {
  const identity = artifactName(binaryName, target)
  const paths = [
    join(packageRoot, identity),
    join(npmDir, target.platformArchABI, identity),
  ]
  if (target.platform === 'wasi') {
    const wasiDir = join(npmDir, target.platformArchABI)
    for (const fileName of allManagedWasiFiles(binaryName, target)) {
      paths.push(join(wasiDir, fileName))
    }
    for (const fileName of requiredWasiFiles(binaryName, target)) {
      paths.push(join(packageRoot, fileName))
    }
    paths.push(join(packageRoot, `${binaryName}.wasm`))
  } else if (target.platform === 'emscripten') {
    const emscriptenDir = join(npmDir, target.platformArchABI)
    for (const fileName of allManagedEmscriptenFiles(binaryName, target)) {
      paths.push(join(emscriptenDir, fileName))
    }
  }
  return paths
}

export async function collectStaleManagedDestinations(
  packageRoot: string,
  npmDir: string,
  binaryName: string,
  targets: Target[],
  pendingWrites: Map<string, PendingWrite>,
  managedRootEntries: string[],
  protectedSourcePaths: Set<string>,
) {
  const stalePaths: string[] = []
  const managedBinaryFiles = new Set(
    [...supportedArtifactTargets, ...targets].map((target) =>
      artifactName(binaryName, target),
    ),
  )
  const managedWasiFiles = new Set<string>()
  for (const loaderSuffix of new Set([
    'wasi',
    'wasip1',
    ...targets
      .filter((target) => target.platform === 'wasi')
      .map((target) => wasiLoaderSuffix(target.platformArchABI)),
  ])) {
    for (const fileName of allManagedWasiFilesForSuffix(
      binaryName,
      loaderSuffix,
    )) {
      managedWasiFiles.add(fileName)
    }
  }
  const managedEmscriptenFiles = new Set(
    allManagedEmscriptenFiles(
      binaryName,
      parseTriple('wasm32-unknown-emscripten'),
    ),
  )

  for (const target of targets) {
    const targetDir = join(npmDir, target.platformArchABI)
    if (!(await fileExists(targetDir))) {
      continue
    }
    for (const entry of await readdirAsync(targetDir, {
      withFileTypes: true,
    })) {
      const path = join(targetDir, entry.name)
      if (
        entry.isFile() &&
        (managedBinaryFiles.has(entry.name) ||
          (target.platform === 'wasi' && managedWasiFiles.has(entry.name)) ||
          (target.platform === 'emscripten' &&
            managedEmscriptenFiles.has(entry.name))) &&
        !pendingWrites.has(path)
      ) {
        stalePaths.push(path)
      }
    }
  }

  if (await fileExists(packageRoot)) {
    const { glue: emscriptenGlueName, wasm: emscriptenWasmName } =
      emscriptenPackageLayout(binaryName, 'wasm32-emscripten', true)
    const hasManagedEmscriptenPresence =
      targets.some((target) => target.platform === 'emscripten') ||
      (await fileExists(join(packageRoot, emscriptenWasmName))) ||
      (await fileExists(join(npmDir, 'wasm32-emscripten')))
    for (const entry of await readdirAsync(packageRoot, {
      withFileTypes: true,
    })) {
      const path = join(packageRoot, entry.name)
      if (!entry.isFile() || pendingWrites.has(path)) {
        continue
      }
      if (managedBinaryFiles.has(entry.name)) {
        stalePaths.push(path)
      } else if (
        managedEmscriptenFiles.has(entry.name) &&
        (await isOwnedEmscriptenRootFile(
          path,
          entry.name,
          emscriptenGlueName,
          hasManagedEmscriptenPresence,
        ))
      ) {
        stalePaths.push(path)
      }
    }
  }

  for (const entry of managedRootEntries) {
    let path: string
    try {
      // A stale entry recorded when a different loader was installed can
      // now resolve through a symlinked directory into a sibling package;
      // reconciliation must not delete files the package does not own.
      path = resolvePackageRootEntry(
        packageRoot,
        entry,
        'managed WASI root entry',
      ).absolute
    } catch {
      continue
    }
    if (!pendingWrites.has(path)) {
      stalePaths.push(path)
    }
  }

  return [
    ...new Set(
      stalePaths.filter((path) => !protectedSourcePaths.has(resolve(path))),
    ),
  ]
}

async function isOwnedEmscriptenRootFile(
  filePath: string,
  fileName: string,
  emscriptenGlueName: string,
  hasManagedEmscriptenPresence: boolean,
): Promise<boolean> {
  // Never delete a same-named handwritten file in a package that has no
  // Emscripten build markers. Generated loaders and declarations carry the
  // NAPI-RS banner; the paired Emscripten glue `.mjs` is only removed when
  // Emscripten build artifacts/dirs are present alongside it.
  if (fileName === emscriptenGlueName) {
    return hasManagedEmscriptenPresence
  }
  try {
    const content = await readFileAsync(filePath, 'utf8')
    const header = content.slice(0, 512)
    return (
      header.includes('auto-generated by NAPI-RS') ||
      content.includes("__napiBindingTarget = 'wasm32-emscripten'") ||
      content.includes("__napiBindingTarget: 'wasm32-emscripten'")
    )
  } catch {
    return false
  }
}

export function requiredEmscriptenFiles(
  binaryName: string,
  target: Pick<Target, 'platformArchABI'>,
  supportsBrowser: boolean,
) {
  return emscriptenPackageLayout(
    binaryName,
    target.platformArchABI,
    supportsBrowser,
  ).loaderFiles
}

function allManagedEmscriptenFiles(
  binaryName: string,
  target: Pick<Target, 'platformArchABI'>,
) {
  return requiredEmscriptenFiles(binaryName, target, true)
}

function allManagedWasiFiles(binaryName: string, target: Target) {
  return allManagedWasiFilesForSuffix(
    binaryName,
    wasiLoaderSuffix(target.platformArchABI),
  )
}

function allManagedWasiFilesForSuffix(
  binaryName: string,
  loaderSuffix: string,
) {
  return [
    `${binaryName}.${loaderSuffix}.cjs`,
    `${binaryName}.${loaderSuffix}.d.cts`,
    `${binaryName}.${loaderSuffix}-browser.js`,
    `${binaryName}.${loaderSuffix}-deferred.js`,
    `${binaryName}.${loaderSuffix}-deferred.d.ts`,
    'wasi-worker.mjs',
    'wasi-worker-browser.mjs',
  ]
}

export async function collectManagedRootEntries(
  packageRoot: string,
  binaryName: string,
  wasiSources: Map<string, WasiArtifactSource>,
) {
  const entries = new Set<string>()
  const loaderPaths = new Set<string>()
  for (const loaderSuffix of ['wasi', 'wasip1']) {
    loaderPaths.add(join(packageRoot, `${binaryName}.${loaderSuffix}.cjs`))
  }
  for (const source of wasiSources.values()) {
    for (const [fileName, path] of source.files) {
      if (fileName.endsWith('.cjs')) {
        loaderPaths.add(path)
      }
    }
  }

  for (const path of loaderPaths) {
    if (!(await fileExists(path))) {
      continue
    }
    const metadata = await readWasiArtifactMetadata(path)
    for (const entry of metadata?.managedRootEntries ?? []) {
      entries.add(entry)
    }
  }
  return [...entries]
}

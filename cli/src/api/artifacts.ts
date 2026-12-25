import { realpath } from 'node:fs/promises'
import { dirname, join, relative, resolve } from 'node:path'

import * as colors from 'colorette'

import {
  applyDefaultArtifactsOptions,
  type ArtifactsOptions,
} from '../def/artifacts.js'
import {
  commitStagedFileSystemTransaction,
  emscriptenEnvironmentSupportsBrowser,
  managedPackagePathIsWithin,
  readFileAsync,
  readNapiConfig,
  resolvePackageReconciliationPaths,
  type Target,
  UniArchsByPlatform,
  wasiLoaderSuffix,
  wasiTargetHasThreads,
  withFileSystemReconciliation,
} from '../utils/index.js'

import {
  collectManagedRootEntries,
  collectStaleManagedDestinations,
  findArtifactSource,
  removeTargetDestinations,
  requiredEmscriptenFiles,
  requiredWasiFiles,
  supportedArtifactTargets,
} from './artifacts/managed-files.js'
import {
  addArtifactRootEntry,
  addWasiBrowserEntry,
} from './artifacts/root-entry.js'
import {
  artifactName,
  artifactPlatformArchABI,
  collectArtifactIdentities,
  collectRegularFiles,
  rejectDuplicateArtifactIdentities,
} from './artifacts/scan.js'
import {
  addPendingWrite,
  debug,
  type PendingWrite,
  type WasiArtifactSource,
} from './artifacts/shared.js'

export async function collectArtifacts(userOptions: ArtifactsOptions) {
  const options = applyDefaultArtifactsOptions(userOptions)
  const resolvedPaths = resolvePackageReconciliationPaths(
    options.cwd,
    options.packageJsonPath,
    [options.npmDir],
  )
  const { boundary } = resolvedPaths
  return withFileSystemReconciliation(boundary, () =>
    collectArtifactsUnlocked(options, resolvedPaths),
  )
}

async function collectArtifactsUnlocked(
  options: ReturnType<typeof applyDefaultArtifactsOptions>,
  resolvedPaths: ReturnType<typeof resolvePackageReconciliationPaths>,
) {
  const requestedCwd = resolve(options.cwd)
  const cwd = resolvedPaths.cwd
  const resolvePath = (...paths: string[]) => {
    const requestedPath = resolve(requestedCwd, ...paths)
    return managedPackagePathIsWithin(requestedCwd, requestedPath)
      ? resolve(cwd, relative(requestedCwd, requestedPath))
      : requestedPath
  }
  const packageJsonPath = resolvedPaths.packageJsonPath
  const packageRoot = resolvedPaths.packageRoot
  const { targets, binaryName, packageName, packageJson, wasm } =
    await readNapiConfig(
      packageJsonPath,
      options.configPath ? resolvePath(options.configPath) : undefined,
    )
  const emscriptenSupportsBrowser = emscriptenEnvironmentSupportsBrowser(
    wasm?.emscripten?.environment,
  )
  const npmDir = resolvedPaths.managedPaths[0]
  const outputDir = await realpath(resolvePath(options.outputDir))
  const buildOutputDir = options.buildOutputDir
    ? resolvePath(options.buildOutputDir)
    : cwd
  const managedTargetDirs = [
    ...new Set(
      [...supportedArtifactTargets, ...targets].map(
        (target) => target.platformArchABI,
      ),
    ),
  ].map((target) => join(npmDir, target))
  const excludedSourceRoots =
    relative(outputDir, npmDir) === ''
      ? managedTargetDirs
      : managedPackagePathIsWithin(outputDir, npmDir)
        ? [npmDir]
        : []
  const sourceFiles = await collectRegularFiles(outputDir, excludedSourceRoots)
  const protectedSourcePaths = new Set(sourceFiles)

  const universalSourceBins = new Set(
    targets
      .filter((target) => target.arch === 'universal')
      .flatMap((target) =>
        UniArchsByPlatform[target.platform]?.map(
          (arch) => `${target.platform}-${arch}`,
        ),
      )
      .filter(Boolean) as string[],
  )

  const artifacts = sourceFiles
    .filter((file) => file.endsWith('.node') || file.endsWith('.wasm'))
    .sort()
  const artifactsByIdentity = collectArtifactIdentities(artifacts, binaryName)
  rejectDuplicateArtifactIdentities(artifactsByIdentity)

  const expectedArtifacts = new Map<string, Target>()
  for (const target of targets) {
    expectedArtifacts.set(artifactName(binaryName, target), target)
  }

  const unexpectedArtifacts = [...artifactsByIdentity].filter(
    ([identity]) =>
      !expectedArtifacts.has(identity) &&
      !universalSourceBins.has(artifactPlatformArchABI(identity)),
  )
  if (unexpectedArtifacts.length > 0) {
    throw new Error(
      `Artifacts were found for unconfigured targets: ${unexpectedArtifacts
        .map(([identity, paths]) => `${identity}: ${paths.join(', ')}`)
        .sort()
        .join('; ')}`,
    )
  }

  const missingTargets = targets.filter(
    (target) => !artifactsByIdentity.has(artifactName(binaryName, target)),
  )
  if (missingTargets.length > 0) {
    await removeTargetDestinations(
      resolvedPaths.boundary,
      packageRoot,
      npmDir,
      binaryName,
      missingTargets,
      protectedSourcePaths,
    )
    throw new Error(
      `Missing artifacts for configured targets: ${missingTargets
        .map(
          (target) => `${target.triple} (${artifactName(binaryName, target)})`,
        )
        .join(', ')}`,
    )
  }

  const wasiTargets = targets.filter((target) => target.platform === 'wasi')
  const emscriptenTargets = targets.filter(
    (target) => target.platform === 'emscripten',
  )
  const wasiSources = new Map<string, WasiArtifactSource>()
  const emscriptenSources = new Map<string, WasiArtifactSource>()
  for (const target of [...wasiTargets, ...emscriptenTargets]) {
    const artifactPath = artifactsByIdentity.get(
      artifactName(binaryName, target),
    )![0]
    const candidates =
      target.platform === 'emscripten'
        ? // The glue is the other half of the `.wasm`'s link, so it comes from
          // the same build even with `--build-output-dir`.
          [dirname(artifactPath)]
        : options.buildOutputDir
          ? [buildOutputDir]
          : [...new Set([dirname(artifactPath), cwd])]
    try {
      if (target.platform === 'wasi') {
        wasiSources.set(
          target.platformArchABI,
          await findArtifactSource(
            candidates,
            target,
            requiredWasiFiles(binaryName, target),
            ['browser.js'],
          ),
        )
      } else {
        emscriptenSources.set(
          target.platformArchABI,
          await findArtifactSource(
            candidates,
            target,
            requiredEmscriptenFiles(
              binaryName,
              target,
              emscriptenSupportsBrowser,
            ),
          ),
        )
      }
    } catch (error) {
      await removeTargetDestinations(
        resolvedPaths.boundary,
        packageRoot,
        npmDir,
        binaryName,
        [target],
        protectedSourcePaths,
      )
      throw error
    }
  }

  const pendingWrites = new Map<string, PendingWrite>()
  for (const target of targets) {
    const identity = artifactName(binaryName, target)
    const source = artifactsByIdentity.get(identity)![0]
    const content = await readFileAsync(source)
    addPendingWrite(
      pendingWrites,
      join(npmDir, target.platformArchABI, identity),
      source,
      content,
    )
    addPendingWrite(pendingWrites, join(packageRoot, identity), source, content)
    if (target.platform === 'emscripten') {
      const emscriptenSource = emscriptenSources.get(target.platformArchABI)!
      for (const fileName of requiredEmscriptenFiles(
        binaryName,
        target,
        emscriptenSupportsBrowser,
      )) {
        const filePath = emscriptenSource.files.get(fileName)!
        const fileContent = await readFileAsync(filePath)
        addPendingWrite(
          pendingWrites,
          join(npmDir, target.platformArchABI, fileName),
          filePath,
          fileContent,
        )
        addPendingWrite(
          pendingWrites,
          join(packageRoot, fileName),
          filePath,
          fileContent,
        )
      }
    }
  }

  const browserTarget =
    wasiTargets.find((target) => !wasiTargetHasThreads(target)) ??
    wasiTargets[0]
  if (browserTarget) {
    try {
      await addWasiBrowserEntry(
        pendingWrites,
        packageRoot,
        packageName,
        binaryName,
        browserTarget,
        wasiSources.get(browserTarget.platformArchABI)!,
      )
    } catch (error) {
      await removeTargetDestinations(
        resolvedPaths.boundary,
        packageRoot,
        npmDir,
        binaryName,
        [browserTarget],
        protectedSourcePaths,
      )
      throw error
    }
  }
  const previouslyManagedRootEntries = await collectManagedRootEntries(
    packageRoot,
    binaryName,
    wasiSources,
  )

  await addArtifactRootEntry({
    pendingWrites,
    packageRoot,
    packageMain: packageJson.main,
    packageExports: packageJson.exports,
    publishConfig: packageJson.publishConfig,
    previouslyManagedRootEntries,
    binaryName,
    targets,
    artifactsByIdentity,
    wasiTargets,
    wasiSources,
    requireArtifactSourceRootEntry: options.buildOutputDir !== undefined,
  })

  for (const target of wasiTargets) {
    const source = wasiSources.get(target.platformArchABI)!
    const loaderSuffix = wasiLoaderSuffix(target.platformArchABI)
    const wasiDir = join(npmDir, target.platformArchABI)
    for (const fileName of requiredWasiFiles(binaryName, target)) {
      const sourcePath = source.files.get(fileName)!
      let content = await readFileAsync(sourcePath)
      if (fileName === `${binaryName}.${loaderSuffix}-browser.js`) {
        content = Buffer.from(
          content
            .toString('utf8')
            .replace(
              `new URL('./wasi-worker-browser.mjs', import.meta.url)`,
              `new URL('${packageName}-${target.platformArchABI}/wasi-worker-browser.mjs', import.meta.url)`,
            ),
        )
      }
      addPendingWrite(
        pendingWrites,
        join(wasiDir, fileName),
        sourcePath,
        content,
      )
    }
  }

  const staleManagedDestinations = await collectStaleManagedDestinations(
    packageRoot,
    npmDir,
    binaryName,
    targets,
    pendingWrites,
    previouslyManagedRootEntries,
    protectedSourcePaths,
  )

  for (const [destination, { source }] of pendingWrites) {
    debug.info(
      `Write [${colors.yellowBright(source)}] to [${colors.yellowBright(
        destination,
      )}]`,
    )
  }
  await commitStagedFileSystemTransaction(
    resolvedPaths.boundary,
    'napi-rs-artifacts-stage-',
    [...pendingWrites].map(([destination, { content }]) => ({
      content,
      destination,
    })),
    staleManagedDestinations,
  )
}

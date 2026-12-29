import { existsSync } from 'node:fs'
import { cp, mkdtemp, rm } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { dirname, join } from 'node:path'

import {
  asRecord,
  readFileAsync,
  commitFileSystemTransaction,
  mkdirAsync,
  writeFileAtomic,
  AVAILABLE_TARGETS,
  parseTriple,
  serializeJson,
  type CommonPackageJsonFields,
  type FileSystemTransactionWrite,
  type RootPublisher,
  type Target,
  type UserNapiConfig,
} from '../../utils/index.js'

import { readNpmPackFiles, validateRootFacadePacklist } from './npm-pack.js'
import { collectRootPackagePathReferences } from './package-references.js'
import type { ReleasePackageMaterializationPlan } from './shared.js'
import {
  copyOwnedTemporaryPath,
  removeOwnedTemporaryTree,
} from './temporary-tree.js'
import {
  materializeThreadlessWasiRootFacade,
  syncThreadlessWasiRootFacadeManifest,
  type ThreadlessWasiRootFacade,
} from './wasi-root-facade.js'

export const MANAGED_OPTIONAL_DEPENDENCY_SUFFIXES = new Set(
  AVAILABLE_TARGETS.map((target) => parseTriple(target).platformArchABI),
)

/**
 * Build the root package's `optionalDependencies` map.
 *
 * Every configured target is declared, WASI included. When native targets are
 * also configured, the WASI package carries `cpu: ["wasm32"]` (see
 * `wasiPackageCpu`), so package managers skip it on ordinary hosts and only
 * install it when asked to, for example with `npm install --cpu=wasm32`.
 *
 * `napi.wasm.optionalDependency: false` omits the WASI packages. The
 * Emscripten package is never declared: the root package does not load it.
 */
export function resolveRootOptionalDependencies({
  existing,
  managedPackageNames,
  packageName,
  targets,
  version,
  wasm,
}: {
  existing: unknown
  managedPackageNames: Iterable<string>
  packageName: string
  targets: Target[]
  version: string
  wasm?: UserNapiConfig['wasm']
}): Record<string, unknown> {
  const optionalDependencies: Record<string, unknown> = {
    ...asRecord(existing),
  }
  for (const managedPackageName of managedPackageNames) {
    for (const suffix of MANAGED_OPTIONAL_DEPENDENCY_SUFFIXES) {
      delete optionalDependencies[`${managedPackageName}-${suffix}`]
    }
  }
  const declareWasi = wasm?.optionalDependency ?? true
  for (const target of targets) {
    if (
      target.platform === 'emscripten' ||
      (target.platform === 'wasi' && !declareWasi)
    ) {
      continue
    }
    optionalDependencies[`${packageName}-${target.platformArchABI}`] = version
  }
  return optionalDependencies
}

export interface RootReleaseMaterializationPlan {
  packageJson: CommonPackageJsonFields
  optionalDependencies: Record<string, unknown>
  nodeEngine?: string
  facade?: ThreadlessWasiRootFacade
  staleGeneratedFiles: string[]
  rootPublisher?: RootPublisher
}

export async function validateRootReleasePlan(
  packageJsonPath: string,
  rootDir: string,
  plan: RootReleaseMaterializationPlan,
) {
  const stagingRoot = await mkdtemp(
    join(tmpdir(), 'napi-rs-pre-publish-root-validation-'),
  )
  const stagedRootDir = join(stagingRoot, 'package')
  try {
    await stageRootReleasePlan(packageJsonPath, rootDir, stagedRootDir, plan)
  } finally {
    await removeOwnedTemporaryTree(stagingRoot)
  }
}

export async function stageRootReleasePlan(
  packageJsonPath: string,
  rootDir: string,
  stagedRootDir: string,
  plan: RootReleaseMaterializationPlan,
) {
  await mkdirAsync(stagedRootDir, { recursive: true })
  await cp(packageJsonPath, join(stagedRootDir, 'package.json'))
  if (plan.facade) {
    const packedFiles = readNpmPackFiles(rootDir, 'root package')
    const referencedFiles = collectRootPackagePathReferences(
      plan.packageJson,
      plan.rootPublisher,
    )
    for (const file of new Set([
      ...packedFiles,
      ...referencedFiles,
      '.npmignore',
      '.gitignore',
      '.npmrc',
    ])) {
      if (file === 'package.json') {
        continue
      }
      const source = join(rootDir, file)
      if (!existsSync(source)) {
        continue
      }
      const destination = join(stagedRootDir, file)
      await mkdirAsync(dirname(destination), { recursive: true })
      await copyOwnedTemporaryPath(source, destination)
    }
  }
  await materializeRootReleasePlan(stagedRootDir, plan)
  if (plan.facade) {
    validateRootFacadePacklist(
      stagedRootDir,
      [
        ...plan.facade.generatedFiles,
        ...collectRootPackagePathReferences(
          plan.packageJson,
          plan.rootPublisher,
        ),
      ],
      plan.rootPublisher,
    )
  }
}

async function materializeRootReleasePlan(
  rootDir: string,
  plan: RootReleaseMaterializationPlan,
) {
  if (plan.facade) {
    await materializeThreadlessWasiRootFacade(rootDir, plan.facade)
  }

  const packageJsonPath = join(rootDir, 'package.json')
  const updatedPackageJson = JSON.parse(
    await readFileAsync(packageJsonPath, 'utf8'),
  )
  updatedPackageJson.optionalDependencies = plan.optionalDependencies
  if (plan.nodeEngine !== undefined) {
    updatedPackageJson.engines = {
      ...asRecord(updatedPackageJson.engines),
      node: plan.nodeEngine,
    }
  }
  syncThreadlessWasiRootFacadeManifest(updatedPackageJson, plan.packageJson)
  await writeFileAtomic(packageJsonPath, serializeJson(updatedPackageJson))

  const generatedFiles = new Set(plan.facade?.generatedFiles ?? [])
  await Promise.all(
    plan.staleGeneratedFiles
      .filter((file) => !generatedFiles.has(file))
      .map((file) => rm(join(rootDir, file), { force: true })),
  )
}

interface CommitPrePublishFileSystemTransactionOptions {
  packageJsonPath: string
  releasePackagePlans: ReleasePackageMaterializationPlan[]
  rootDir: string
  rootReleasePlan: RootReleaseMaterializationPlan
  stagedRootManifestPath?: string
  stagedRootDir: string
  transactionRoot?: string
}

export async function commitPrePublishFileSystemTransaction({
  packageJsonPath,
  releasePackagePlans,
  rootDir,
  rootReleasePlan,
  stagedRootDir,
  stagedRootManifestPath = join(stagedRootDir, 'package.json'),
  transactionRoot = rootDir,
}: CommitPrePublishFileSystemTransactionOptions) {
  const writes: FileSystemTransactionWrite[] = []
  for (const plan of releasePackagePlans) {
    if (!plan.stagedPkgDir) {
      throw new Error(
        `Release package ${plan.target.platformArchABI} was not staged`,
      )
    }
    for (const declarationFile of plan.declarationDependencies) {
      writes.push({
        destination: join(plan.pkgDir, declarationFile),
        source: join(plan.stagedPkgDir, declarationFile),
      })
    }
    writes.push({
      destination: join(plan.pkgDir, 'package.json'),
      source: join(plan.stagedPkgDir, 'package.json'),
    })
  }

  for (const generatedFile of rootReleasePlan.facade?.generatedFiles ?? []) {
    writes.push({
      destination: join(rootDir, generatedFile),
      source: join(stagedRootDir, generatedFile),
    })
  }
  // Keep the root manifest last so every package and facade mutation is
  // rolled back if the final publication metadata cannot be committed.
  writes.push({
    destination: packageJsonPath,
    source: stagedRootManifestPath,
  })

  const generatedFiles = new Set(rootReleasePlan.facade?.generatedFiles ?? [])
  const removals = rootReleasePlan.staleGeneratedFiles
    .filter((file) => !generatedFiles.has(file))
    .map((file) => join(rootDir, file))
  await commitFileSystemTransaction(transactionRoot, writes, removals)
}

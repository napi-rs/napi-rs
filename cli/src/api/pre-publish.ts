import { execSync } from 'node:child_process'
import { constants, existsSync, readFileSync, statSync } from 'node:fs'
import { copyFile, mkdtemp } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join, resolve } from 'node:path'

import { Octokit } from '@octokit/rest'

import {
  applyDefaultPrePublishOptions,
  type PrePublishOptions,
} from '../def/pre-publish.js'
import {
  readFileAsync,
  readNapiConfig,
  emscriptenEnvironmentSupportsBrowser,
  MINIMUM_WASI_NODE_VERSION,
  mkdirAsync,
  restrictWasiNodeEngine,
  resolvePackageReconciliationPaths,
  onlyWasmTargets,
  wasiPackageCpu,
  wasiTargetHasThreads,
  withFileSystemReconciliation,
} from '../utils/index.js'

import { type PackageInfo, parseTag } from './pre-publish/github-release.js'
import {
  createPublicationExecutionPackage,
  publicationContextPath,
  registerPublicationWorkspaces,
  stagePublicationContext,
} from './pre-publish/publication-context.js'
import {
  prepareReleasePackage,
  stageReleasePackage,
  validateReleasePackage,
} from './pre-publish/release-package.js'
import { resolveRootPublisher } from './pre-publish/root-publisher.js'
import {
  commitPrePublishFileSystemTransaction,
  MANAGED_OPTIONAL_DEPENDENCY_SUFFIXES,
  resolveRootOptionalDependencies,
  type RootReleaseMaterializationPlan,
  stageRootReleasePlan,
  validateRootReleasePlan,
} from './pre-publish/root-release.js'
import {
  debug,
  type PreparedPrePublish,
  type ReleasePackageMaterializationPlan,
  type ReleasePackageValidationOptions,
} from './pre-publish/shared.js'
import { removePreparedSnapshot } from './pre-publish/temporary-tree.js'
import {
  applyThreadlessWasiRootFacade,
  createThreadlessWasiRootFacadeMarker,
  planThreadlessWasiRootFacade,
  reconcileThreadlessWasiRootFacade,
  type ThreadlessWasiRootFacade,
} from './pre-publish/wasi-root-facade.js'

export {
  parseNpmPackFiles,
  validateRootFacadePacklist,
} from './pre-publish/npm-pack.js'
export { collectRootPackagePathReferences } from './pre-publish/package-references.js'
export { validateReleasePackageContents } from './pre-publish/release-package.js'
export {
  rootPublisherRewritesRootExports,
  resolveRootPublisher,
  sniffRewritingPublisherFromUserAgent,
  rootPublisherHint,
} from './pre-publish/root-publisher.js'
export {
  resolveRootOptionalDependencies,
  commitPrePublishFileSystemTransaction,
} from './pre-publish/root-release.js'

export async function prePublish(userOptions: PrePublishOptions) {
  debug('Receive pre-publish options:')
  debug('  %O', userOptions)

  const options = applyDefaultPrePublishOptions(userOptions)

  const resolvedPaths = resolvePackageReconciliationPaths(
    options.cwd,
    options.packageJsonPath,
    [options.npmDir],
  )
  const {
    boundary: reconciliationRoot,
    packageJsonPath,
    packageRoot: rootDir,
  } = resolvedPaths
  const npmDir = resolvedPaths.managedPaths[0]
  let preparedSnapshotRoot: string | undefined
  let prepared: PreparedPrePublish
  try {
    prepared = await withFileSystemReconciliation(
      reconciliationRoot,
      async () => {
        const {
          packageJson,
          targets,
          packageName,
          binaryName,
          npmClient,
          rootPublisher: configuredRootPublisher,
          wasm,
        } = await readNapiConfig(
          packageJsonPath,
          options.configPath
            ? resolve(options.cwd, options.configPath)
            : undefined,
        )
        const rootPublisher = resolveRootPublisher(
          options.rootPublisher,
          configuredRootPublisher,
        )
        const threadlessWasiTarget = targets.find(
          (target) =>
            target.platform === 'wasi' && !wasiTargetHasThreads(target),
        )

        let preparedWorkspaceRoot: string | undefined
        if (!options.dryRun) {
          preparedSnapshotRoot = await mkdtemp(
            join(tmpdir(), 'napi-rs-pre-publish-stage-'),
          )
          preparedWorkspaceRoot = join(preparedSnapshotRoot, 'workspace')
        }
        const releasePackagePlans: ReleasePackageMaterializationPlan[] = []
        for (const target of targets) {
          const pkgDir = join(npmDir, target.platformArchABI)
          const validationOptions: ReleasePackageValidationOptions = {
            pkgDir,
            rootDir,
            packageName,
            binaryName,
            target,
            requireDirectBufferDependency:
              wasm?.browser?.buffer === true &&
              (wasm.browser.fs !== true || !wasiTargetHasThreads(target)),
            emscriptenSupportsBrowser: emscriptenEnvironmentSupportsBrowser(
              wasm?.emscripten?.environment,
            ),
          }
          releasePackagePlans.push(
            preparedWorkspaceRoot
              ? await stageReleasePackage(
                  preparedWorkspaceRoot,
                  reconciliationRoot,
                  packageJson.version,
                  target.platform === 'emscripten'
                    ? undefined
                    : wasiPackageCpu(targets, wasm),
                  validationOptions,
                )
              : await validateReleasePackage(validationOptions),
          )
        }
        const rootFacadeReconciliation = reconcileThreadlessWasiRootFacade(
          packageJson,
          rootDir,
          npmDir,
          packageName,
        )
        let reconciledPackageJson = rootFacadeReconciliation.packageJson
        let rootFacade: ThreadlessWasiRootFacade | undefined
        if (threadlessWasiTarget) {
          rootFacade = planThreadlessWasiRootFacade({
            packageJsonPath,
            packageJson: reconciledPackageJson,
            packageName,
            binaryName,
            target: threadlessWasiTarget,
            npmDir,
            managedGeneratedFiles: rootFacadeReconciliation.staleGeneratedFiles,
          })
          const stagedThreadlessPackage = releasePackagePlans.find(
            (plan) =>
              plan.target.platformArchABI ===
              threadlessWasiTarget.platformArchABI,
          )?.stagedPkgDir
          if (stagedThreadlessPackage) {
            const stagedWasmSourcePath = join(
              stagedThreadlessPackage,
              `${binaryName}.${threadlessWasiTarget.platformArchABI}.wasm`,
            )
            rootFacade = {
              ...rootFacade,
              marker: createThreadlessWasiRootFacadeMarker(
                `${packageName}-${threadlessWasiTarget.platformArchABI}`,
                readFileSync(stagedWasmSourcePath),
              ),
              wasmSourcePath: stagedWasmSourcePath,
            }
          }
          reconciledPackageJson = applyThreadlessWasiRootFacade(
            reconciledPackageJson,
            rootFacade,
          )
        }
        const managedPackageNames = new Set([packageName])
        for (const flavorPackage of rootFacadeReconciliation.managedFlavorPackages) {
          for (const suffix of MANAGED_OPTIONAL_DEPENDENCY_SUFFIXES) {
            const ending = `-${suffix}`
            if (flavorPackage.endsWith(ending)) {
              managedPackageNames.add(flavorPackage.slice(0, -ending.length))
            }
          }
        }
        const optionalDependencies = resolveRootOptionalDependencies({
          existing: packageJson.optionalDependencies,
          managedPackageNames,
          packageName,
          targets,
          version: packageJson.version,
          wasm,
        })
        const nodeEngine = onlyWasmTargets(targets)
          ? restrictWasiNodeEngine(
              packageJson.engines?.node ?? MINIMUM_WASI_NODE_VERSION,
            )
          : undefined
        const rootReleasePlan: RootReleaseMaterializationPlan = {
          packageJson: reconciledPackageJson,
          optionalDependencies,
          nodeEngine,
          facade: rootFacade,
          staleGeneratedFiles: rootFacadeReconciliation.staleGeneratedFiles,
          rootPublisher,
        }
        if (preparedWorkspaceRoot) {
          const stagedTransactionRoot = join(
            preparedSnapshotRoot!,
            'transaction-root',
          )
          const stagedRootDir = publicationContextPath(
            preparedWorkspaceRoot,
            reconciliationRoot,
            rootDir,
          )
          await stageRootReleasePlan(
            packageJsonPath,
            rootDir,
            stagedRootDir,
            rootReleasePlan,
          )
          await mkdirAsync(stagedTransactionRoot, { recursive: true })
          const stagedRootManifestPath = join(
            stagedTransactionRoot,
            'package.json',
          )
          await copyFile(
            join(stagedRootDir, 'package.json'),
            stagedRootManifestPath,
            constants.COPYFILE_FICLONE,
          )
          if (releasePackagePlans.length > 0) {
            await stagePublicationContext(
              reconciliationRoot,
              preparedWorkspaceRoot,
              rootDir,
              releasePackagePlans,
            )
            await registerPublicationWorkspaces(
              reconciliationRoot,
              preparedWorkspaceRoot,
              releasePackagePlans.map(({ pkgDir }) => pkgDir),
            )
          }
          await commitPrePublishFileSystemTransaction({
            packageJsonPath,
            transactionRoot: reconciliationRoot,
            releasePackagePlans,
            rootDir,
            rootReleasePlan,
            stagedRootManifestPath,
            stagedRootDir,
          })
        } else if (rootFacade) {
          await validateRootReleasePlan(
            packageJsonPath,
            rootDir,
            rootReleasePlan,
          )
        }

        return {
          npmClient,
          packageName,
          packageVersion: packageJson.version,
          releasePackages: releasePackagePlans.map((plan) =>
            prepareReleasePackage(plan, binaryName),
          ),
          workspaceRoot: preparedWorkspaceRoot,
        }
      },
    )
  } catch (error) {
    if (preparedSnapshotRoot) {
      await removePreparedSnapshot(
        preparedSnapshotRoot,
        'preparation',
        true,
        error,
      )
    }
    throw error
  }

  const {
    npmClient,
    packageName,
    packageVersion,
    releasePackages,
    workspaceRoot,
  } = prepared

  async function createGhRelease(packageName: string, version: string) {
    if (!options.ghRelease) {
      return {
        owner: null,
        repo: null,
        pkgInfo: { name: null, version: null, tag: null },
      }
    }
    const { repo, owner, pkgInfo, octokit } = getRepoInfo(packageName, version)

    if (!repo || !owner) {
      return {
        owner: null,
        repo: null,
        pkgInfo: { name: null, version: null, tag: null },
      }
    }

    if (!options.dryRun) {
      try {
        await octokit.repos.createRelease({
          owner,
          repo,
          tag_name: pkgInfo.tag,
          name: options.ghReleaseName,
          prerelease:
            version.includes('alpha') ||
            version.includes('beta') ||
            version.includes('rc'),
        })
      } catch (e) {
        debug(
          `Params: ${JSON.stringify(
            { owner, repo, tag_name: pkgInfo.tag },
            null,
            2,
          )}`,
        )
        console.error(e)
      }
    }
    return { owner, repo, pkgInfo, octokit }
  }

  function getRepoInfo(packageName: string, version: string) {
    const headCommit = execSync('git log -1 --pretty=%B', {
      cwd: options.cwd,
      encoding: 'utf-8',
    }).trim()

    const { GITHUB_REPOSITORY } = process.env
    if (!GITHUB_REPOSITORY) {
      return {
        owner: null,
        repo: null,
        pkgInfo: { name: null, version: null, tag: null },
      }
    }
    debug(`Github repository: ${GITHUB_REPOSITORY}`)
    const [owner, repo] = GITHUB_REPOSITORY.split('/')
    const octokit = new Octokit({
      auth: process.env.GITHUB_TOKEN,
    })
    let pkgInfo: PackageInfo | undefined
    if (options.tagStyle === 'lerna') {
      const packagesToPublish = headCommit
        .split('\n')
        .map((line) => line.trim())
        .filter((line, index) => line.length && index)
        .map((line) => line.substring(2))
        .map(parseTag)

      pkgInfo = packagesToPublish.find(
        (pkgInfo) => pkgInfo.name === packageName,
      )

      if (!pkgInfo) {
        throw new TypeError(
          `No release commit found with ${packageName}, original commit info: ${headCommit}`,
        )
      }
    } else {
      pkgInfo = {
        tag: `v${version}`,
        version,
        name: packageName,
      }
    }
    return { owner, repo, pkgInfo, octokit }
  }

  let publicationFailed = false
  let publicationError: unknown
  try {
    const { owner, repo, pkgInfo, octokit } = options.ghReleaseId
      ? getRepoInfo(packageName, packageVersion)
      : await createGhRelease(packageName, packageVersion)

    for (const releasePackage of releasePackages) {
      const { artifactPath, filename, packageDir } = releasePackage
      let publicationPackageDir = packageDir
      let publicationArtifactPath = artifactPath
      let publicationExecutionRoot: string | undefined
      let releaseFailed = false
      let releaseError: unknown

      try {
        if (!options.dryRun) {
          if (!existsSync(artifactPath)) {
            throw new Error(`Release artifact does not exist: ${artifactPath}`)
          }

          if (!options.skipOptionalPublish) {
            if (!workspaceRoot) {
              throw new Error(
                'Prepared publication workspace is missing for a real publish',
              )
            }
            const publicationExecution =
              await createPublicationExecutionPackage(workspaceRoot, packageDir)
            publicationExecutionRoot = publicationExecution.root
            publicationPackageDir = publicationExecution.packageDir
            publicationArtifactPath = join(publicationPackageDir, filename)
            try {
              const output = execSync(`${npmClient} publish`, {
                cwd: publicationPackageDir,
                env: process.env,
                stdio: 'pipe',
              })
              process.stdout.write(output)
            } catch (e) {
              if (
                e instanceof Error &&
                e.message.includes(
                  'You cannot publish over the previously published versions',
                )
              ) {
                console.info(e.message)
                debug.warn(`${packageDir} has been published, skipping`)
              } else {
                throw e
              }
            }
          }

          if (options.ghRelease && repo && owner) {
            debug.info(`Creating GitHub release ${pkgInfo.tag}`)
            try {
              const releaseId = options.ghReleaseId
                ? Number(options.ghReleaseId)
                : (
                    await octokit!.repos.getReleaseByTag({
                      repo: repo,
                      owner: owner,
                      tag: pkgInfo.tag,
                    })
                  ).data.id
              const artifactStats = statSync(publicationArtifactPath)
              const assetInfo = await octokit!.repos.uploadReleaseAsset({
                owner: owner,
                repo: repo,
                name: filename,
                release_id: releaseId,
                mediaType: { format: 'raw' },
                headers: {
                  'content-length': artifactStats.size,
                  'content-type': 'application/octet-stream',
                },
                // @ts-expect-error octokit types are wrong
                data: await readFileAsync(publicationArtifactPath),
              })
              debug.info(`GitHub release created`)
              debug.info(
                `Download URL: %s`,
                assetInfo.data.browser_download_url,
              )
            } catch (e) {
              debug.error(
                `Param: ${JSON.stringify(
                  {
                    owner,
                    repo,
                    tag: pkgInfo.tag,
                    filename: publicationArtifactPath,
                  },
                  null,
                  2,
                )}`,
              )
              debug.error(e)
            }
          }
        }
      } catch (error) {
        releaseFailed = true
        releaseError = error
      }
      if (publicationExecutionRoot) {
        await removePreparedSnapshot(
          publicationExecutionRoot,
          'publication',
          releaseFailed,
          releaseError,
        )
      }
      if (releaseFailed) {
        throw releaseError
      }
    }
  } catch (error) {
    publicationFailed = true
    publicationError = error
  }
  if (preparedSnapshotRoot) {
    await removePreparedSnapshot(
      preparedSnapshotRoot,
      'publication',
      publicationFailed,
      publicationError,
    )
  }
  if (publicationFailed) {
    throw publicationError
  }
}

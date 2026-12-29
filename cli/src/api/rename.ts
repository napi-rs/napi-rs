import { realpath } from 'node:fs/promises'
import { join, resolve } from 'node:path'

import { parse as parseToml } from '@std/toml'
import { load as yamlParse } from 'js-yaml'
import { isNil, omitBy, pick } from 'es-toolkit'

import { applyDefaultRenameOptions, type RenameOptions } from '../def/rename.js'
import {
  asRecord,
  commitStagedFileSystemTransaction,
  readConfig,
  readFileAsync,
  resolvePackageReconciliationPaths,
  type Target,
  serializeJson,
  serializeToml,
  serializeYaml,
  withPackageFileSystemReconciliation,
} from '../utils/index.js'

import { createJsonRecord, defineJsonProperty } from './rename/json.js'
import {
  collectManagedFileRenames,
  createManagedWasiFiles,
  createManagedWasiRenames,
  managedRootEntries,
  preflightManagedFileRenames,
  prepareManagedFileRenames,
  prepareManagedPackageReadme,
  prepareManagedTextWrite,
} from './rename/managed-files.js'
import {
  createManagedPackageRenames,
  replaceManifestReference,
  rewritePackageManifest,
  updateNapiConfigRecord,
} from './rename/manifest-rewrite.js'
import {
  assertSafeBinaryName,
  assertValidNpmPackageName,
  sanitizeCargoPackageName,
  validatePackageIdentity,
} from './rename/package-name.js'
import {
  assertRegularFile,
  assertRenamePathIdentity,
  fileMode,
  pathExists,
  resolveCanonicalFile,
  resolveCanonicalRoot,
  resolveManagedPath,
  resolveProjectEntry,
  revalidateRenameReconciliationPaths,
} from './rename/paths.js'
import { RenameTransactionPlan } from './rename/transaction-plan.js'

async function renameProjectUnlocked(
  userOptions: RenameOptions,
  resolvedPaths: ReturnType<typeof resolvePackageReconciliationPaths>,
) {
  const options = applyDefaultRenameOptions(userOptions)
  const lockedPaths = revalidateRenameReconciliationPaths(
    options,
    resolvedPaths,
  )
  const projectRoot = await realpath(resolve(options.cwd))
  assertRenamePathIdentity(lockedPaths.cwd, projectRoot, 'Project root')
  const requestedPackageJsonPath = await resolveCanonicalFile(
    projectRoot,
    resolve(projectRoot, options.packageJsonPath),
    'package.json',
  )
  const packageJsonPath = await realpath(requestedPackageJsonPath)
  assertRenamePathIdentity(
    lockedPaths.packageJsonPath,
    packageJsonPath,
    'Package manifest',
  )
  const configPath = options.configPath
    ? await resolveCanonicalFile(
        projectRoot,
        resolve(projectRoot, options.configPath),
        'NAPI config',
      )
    : undefined
  const npmRoot = await resolveCanonicalRoot(
    projectRoot,
    resolve(projectRoot, options.npmDir),
    'npm package root',
  )
  assertRenamePathIdentity(
    lockedPaths.managedPaths[0],
    npmRoot,
    'npm package root',
  )
  const normalizedOptions = {
    ...options,
    cwd: projectRoot,
    packageJsonPath,
    configPath,
    npmDir: npmRoot,
  }

  const napiConfig = await readConfig(normalizedOptions)
  const oldName = napiConfig.binaryName
  const oldPackageName = napiConfig.packageName

  assertSafeBinaryName(oldName, 'Configured binary name')
  validatePackageIdentity(
    oldPackageName,
    napiConfig.targets,
    'Configured package name',
    false,
  )
  if (options.binaryName !== undefined) {
    assertSafeBinaryName(options.binaryName, 'Requested binary name')
  }
  if (options.name !== undefined) {
    assertValidNpmPackageName(options.name, 'Requested root package name', true)
  }
  if (options.packageName !== undefined) {
    validatePackageIdentity(
      options.packageName,
      napiConfig.targets,
      'Requested package name',
      true,
    )
  }

  const newName = options.binaryName ?? oldName
  const newPackageName = options.packageName ?? oldPackageName
  const binaryNameChanged =
    options.binaryName !== undefined && oldName !== options.binaryName
  const packageNameChanged =
    options.packageName !== undefined && oldPackageName !== options.packageName
  const managedWasiRenames = binaryNameChanged
    ? createManagedWasiRenames(oldName, newName, napiConfig.targets)
    : new Map<string, string>()
  const managedPackageRenames = packageNameChanged
    ? createManagedPackageRenames(
        oldPackageName,
        newPackageName,
        napiConfig.targets,
      )
    : new Map<string, string>()
  const hasManagedReferenceRenames =
    managedWasiRenames.size > 0 || managedPackageRenames.size > 0

  const packageJsonMode = fileMode(packageJsonPath, 'package.json')
  const packageJsonContent = await readFileAsync(packageJsonPath, 'utf8')
  const parsedPackageJson = JSON.parse(packageJsonContent)
  const packageJsonData = asRecord(parsedPackageJson)
  if (!packageJsonData) {
    throw new Error(
      `package.json must contain a JSON object: ${packageJsonPath}`,
    )
  }

  const managedRootEntryNames = new Set<string>()
  if (hasManagedReferenceRenames) {
    for (const field of ['main', 'module', 'browser', 'types'] as const) {
      const entry = packageJsonData[field]
      if (typeof entry === 'string') {
        managedRootEntryNames.add(entry)
      }
    }
    for (const oldFile of createManagedWasiFiles(oldName, napiConfig.targets)) {
      if (!oldFile.endsWith('.cjs')) {
        continue
      }
      const loaderPath = resolveManagedPath(
        projectRoot,
        oldFile,
        'Managed WASI loader',
      )
      if (pathExists(loaderPath)) {
        assertRegularFile(loaderPath, 'Managed WASI loader')
        for (const entry of managedRootEntries(
          await readFileAsync(loaderPath, 'utf8'),
        )) {
          managedRootEntryNames.add(entry)
        }
      }
    }
  }

  for (const [key, value] of Object.entries(
    omitBy(
      // @ts-expect-error missing fields: author and license
      pick(options, ['name', 'description', 'author', 'license']),
      isNil,
    ),
  )) {
    defineJsonProperty(packageJsonData, key, value)
  }
  if (options.binaryName !== undefined || options.packageName !== undefined) {
    const napi = asRecord(packageJsonData.napi) ?? createJsonRecord()
    updateNapiConfigRecord(napi, options)
    defineJsonProperty(packageJsonData, 'napi', napi)
  }
  if (options.repository) {
    const repository = asRecord(packageJsonData.repository)
    if (repository) {
      defineJsonProperty(repository, 'url', options.repository)
    } else {
      defineJsonProperty(packageJsonData, 'repository', options.repository)
    }
  }

  const plan = new RenameTransactionPlan()
  plan.addWrite(
    packageJsonPath,
    serializeJson(
      rewritePackageManifest(
        packageJsonData,
        managedWasiRenames,
        managedPackageRenames,
      ),
    ),
    packageJsonMode,
  )

  if (configPath) {
    const configMode = fileMode(configPath, 'NAPI config')
    const configContent = await readFileAsync(configPath, 'utf8')
    const configData = asRecord(JSON.parse(configContent))
    if (!configData) {
      throw new Error(`NAPI config must contain a JSON object: ${configPath}`)
    }
    updateNapiConfigRecord(configData, options)
    plan.addWrite(configPath, serializeJson(configData), configMode)
  }

  if (binaryNameChanged) {
    const cargoTomlPath = await resolveCanonicalFile(
      projectRoot,
      resolve(projectRoot, options.manifestPath),
      'Cargo manifest',
    )
    const cargoTomlMode = fileMode(cargoTomlPath, 'Cargo manifest')
    const tomlContent = await readFileAsync(cargoTomlPath, 'utf8')
    const cargoToml = parseToml(tomlContent) as any
    if (cargoToml.package) {
      cargoToml.package.name = sanitizeCargoPackageName(newName)
      plan.addWrite(cargoTomlPath, serializeToml(cargoToml), cargoTomlMode)
    }

    const workflowPath = join(projectRoot, '.github', 'workflows', 'CI.yml')
    if (pathExists(workflowPath)) {
      const canonicalWorkflowPath = await resolveCanonicalFile(
        projectRoot,
        workflowPath,
        'GitHub Actions workflow',
      )
      const workflowMode = fileMode(
        canonicalWorkflowPath,
        'GitHub Actions workflow',
      )
      const workflowContent = await readFileAsync(canonicalWorkflowPath, 'utf8')
      const workflowData = yamlParse(workflowContent) as any
      if (workflowData.env?.APP_NAME) {
        workflowData.env.APP_NAME = newName
        plan.addWrite(
          canonicalWorkflowPath,
          serializeYaml(workflowData),
          workflowMode,
        )
      }
    }
  }

  const targetDirectories: Array<{ directory: string; target: Target }> = []
  for (const target of napiConfig.targets) {
    const directory = await resolveCanonicalRoot(
      projectRoot,
      resolve(npmRoot, target.platformArchABI),
      `npm package directory for ${target.triple}`,
    )
    targetDirectories.push({ directory, target })
  }

  const managedFileRenames = collectManagedFileRenames(
    projectRoot,
    managedWasiRenames,
  )
  for (const { target, directory } of targetDirectories) {
    if (!pathExists(directory)) {
      continue
    }
    if (target.platform === 'wasi' || target.platform === 'emscripten') {
      managedFileRenames.push(
        ...collectManagedFileRenames(directory, managedWasiRenames),
      )
    }
    if (hasManagedReferenceRenames) {
      const targetPackageJsonPath = resolveManagedPath(
        directory,
        'package.json',
        'Managed package manifest',
      )
      if (pathExists(targetPackageJsonPath)) {
        const manifestMode = fileMode(
          targetPackageJsonPath,
          'Managed package manifest',
        )
        const content = await readFileAsync(targetPackageJsonPath, 'utf8')
        const manifest = asRecord(JSON.parse(content))
        if (!manifest) {
          throw new Error(
            `Managed package manifest must contain a JSON object: ${targetPackageJsonPath}`,
          )
        }
        const updatedContent = serializeJson(
          rewritePackageManifest(
            manifest,
            managedWasiRenames,
            managedPackageRenames,
          ),
        )
        if (updatedContent !== content) {
          plan.addWrite(targetPackageJsonPath, updatedContent, manifestMode)
        }
      }
    }
  }

  const plannedFileRenames = preflightManagedFileRenames(managedFileRenames)
  await prepareManagedFileRenames(
    plan,
    plannedFileRenames,
    managedWasiRenames,
    managedPackageRenames,
  )

  if (hasManagedReferenceRenames) {
    for (const file of createManagedWasiFiles(newName, napiConfig.targets)) {
      await prepareManagedTextWrite(
        plan,
        resolveManagedPath(projectRoot, file, 'Managed WASI file'),
        managedWasiRenames,
        managedPackageRenames,
      )
    }

    for (const { target, directory } of targetDirectories) {
      if (!pathExists(directory)) {
        continue
      }
      if (target.platform === 'wasi' || target.platform === 'emscripten') {
        for (const file of createManagedWasiFiles(newName, [target])) {
          await prepareManagedTextWrite(
            plan,
            resolveManagedPath(directory, file, 'Managed package WASI file'),
            managedWasiRenames,
            managedPackageRenames,
          )
        }
      }
      if (managedPackageRenames.size > 0) {
        await prepareManagedPackageReadme(
          plan,
          directory,
          oldPackageName,
          newPackageName,
          target,
        )
      }
    }

    for (const entry of managedRootEntryNames) {
      const updatedEntry = replaceManifestReference(
        entry,
        managedWasiRenames,
        new Map(),
      )
      const path = await resolveProjectEntry(
        projectRoot,
        updatedEntry,
        'Managed root entry',
      )
      if (path) {
        await prepareManagedTextWrite(
          plan,
          path,
          managedWasiRenames,
          managedPackageRenames,
        )
      }
    }

    if (managedWasiRenames.size > 0) {
      await prepareManagedTextWrite(
        plan,
        resolveManagedPath(
          projectRoot,
          '.gitattributes',
          'Managed .gitattributes file',
        ),
        managedWasiRenames,
        new Map(),
      )
    }
  }

  await commitStagedFileSystemTransaction(
    projectRoot,
    'napi-rename-stage-',
    [...plan.writes.values()],
    [...plan.removals],
  )
}

export async function renameProject(userOptions: RenameOptions) {
  const options = applyDefaultRenameOptions(userOptions)
  const resolvedPaths = resolvePackageReconciliationPaths(
    options.cwd,
    options.packageJsonPath,
    [options.npmDir],
  )
  return withPackageFileSystemReconciliation(resolvedPaths, () =>
    renameProjectUnlocked(options, resolvedPaths),
  )
}

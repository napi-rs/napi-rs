import {
  constants,
  existsSync,
  realpathSync,
  readdirSync,
  statSync,
} from 'node:fs'
import { copyFile, mkdtemp, readdir, symlink } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { dirname, join, relative, resolve, sep } from 'node:path'

import {
  managedPackagePathIsWithin as pathIsWithin,
  readFileAsync,
  mkdirAsync,
  writeFileAtomic,
  serializeJson,
} from '../../utils/index.js'

import {
  asRecord,
  type ReleasePackageManifest,
  type ReleasePackageMaterializationPlan,
} from './shared.js'
import { removePreparedSnapshot } from './temporary-tree.js'

const RECONCILIATION_STATE_PREFIXES = [
  '.napi-rs-filesystem-reconciliation',
  '.napi-rs-filesystem-transaction',
]
const PUBLICATION_CONTEXT_EXCLUDED_NAMES = new Set(['.git'])
const PUBLICATION_CONTEXT_FILES = [
  '.npmrc',
  '.pnp.cjs',
  '.pnp.loader.mjs',
  '.pnpmfile.cjs',
  '.yarnrc',
  '.yarnrc.yml',
  'bun.lock',
  'bun.lockb',
  'npm-shrinkwrap.json',
  'package-lock.json',
  'package.json',
  'pnpm-lock.yaml',
  'pnpm-workspace.yaml',
  'yarn.lock',
]
const PUBLICATION_LIFECYCLE_SCRIPTS = [
  'prepublish',
  'prepare',
  'prepublishOnly',
  'prepack',
  'postpack',
  'publish',
  'postpublish',
]

export function publicationContextPath(
  workspaceRoot: string,
  contextRoot: string,
  sourcePath: string,
) {
  if (!pathIsWithin(contextRoot, sourcePath)) {
    throw new Error(
      `Publication context path is outside ${contextRoot}: ${sourcePath}`,
    )
  }
  return join(workspaceRoot, relative(contextRoot, sourcePath))
}

export async function stagePublicationContext(
  contextRoot: string,
  workspaceRoot: string,
  rootDir: string,
  releasePackagePlans: ReleasePackageMaterializationPlan[],
) {
  const canonicalContextRoot = realpathSync.native(contextRoot)
  const protectedDirectories = releasePackagePlans.map(({ pkgDir }) =>
    realpathSync.native(pkgDir),
  )
  const selection = await collectPublicationContextSelection(
    canonicalContextRoot,
    rootDir,
    releasePackagePlans,
  )
  await materializePublicationContextDirectory(
    canonicalContextRoot,
    workspaceRoot,
    protectedDirectories,
    [
      {
        sourceRoot: canonicalContextRoot,
        destinationRoot: workspaceRoot,
      },
    ],
    selection,
  )
}

interface PublicationPathMapping {
  sourceRoot: string
  destinationRoot: string
}

interface PublicationContextSelection {
  files: Set<string>
  recursiveDirectories: Set<string>
}

async function collectPublicationContextSelection(
  contextRoot: string,
  rootDir: string,
  releasePackagePlans: ReleasePackageMaterializationPlan[],
) {
  const files = new Set<string>()
  const recursiveDirectories = new Set<string>()
  const structuralDirectories = new Set<string>()
  for (const leaf of [
    rootDir,
    ...releasePackagePlans.map(({ pkgDir }) => pkgDir),
  ]) {
    let current = resolve(leaf)
    while (pathIsWithin(contextRoot, current)) {
      structuralDirectories.add(current)
      for (const name of PUBLICATION_CONTEXT_FILES) {
        const path = join(current, name)
        if (existsSync(path)) files.add(path)
      }
      if (current === contextRoot) break
      current = dirname(current)
    }
  }

  const yarnContext = join(contextRoot, '.yarn')
  if (existsSync(yarnContext)) recursiveDirectories.add(yarnContext)

  let hasLifecycleScripts = false
  for (const plan of releasePackagePlans) {
    if (!plan.stagedPkgDir) continue
    const manifest = JSON.parse(
      await readFileAsync(join(plan.stagedPkgDir, 'package.json'), 'utf8'),
    ) as ReleasePackageManifest
    const scripts = asRecord(manifest.scripts)
    if (!scripts) continue
    for (const script of publicationLifecycleScriptCommands(scripts)) {
      hasLifecycleScripts = true
      for (const reference of relativeLifecycleScriptPaths(script)) {
        const path = resolve(plan.pkgDir, reference)
        if (!pathIsWithin(contextRoot, path)) {
          throw new Error(
            `Release package lifecycle script path escapes ${contextRoot}: ${reference}`,
          )
        }
        if (!existsSync(path) || pathIsWithin(plan.pkgDir, path)) continue
        const stats = statSync(path)
        if (stats.isDirectory()) {
          recursiveDirectories.add(path)
        } else if (stats.isFile()) {
          files.add(path)
          const parent = dirname(path)
          if (parent !== contextRoot) recursiveDirectories.add(parent)
        }
      }
    }
  }
  if (hasLifecycleScripts) {
    for (const directory of structuralDirectories) {
      const nodeModules = join(directory, 'node_modules')
      if (existsSync(nodeModules)) recursiveDirectories.add(nodeModules)
    }
  }

  for (const directory of structuralDirectories) {
    for (const entry of readdirSync(directory, { withFileTypes: true })) {
      if (!entry.isSymbolicLink()) continue
      const path = join(directory, entry.name)
      let target: string
      try {
        target = realpathSync.native(path)
      } catch {
        continue
      }
      if (
        [...recursiveDirectories].some((selectedDirectory) =>
          pathIsWithin(selectedDirectory, target),
        )
      ) {
        files.add(path)
      }
    }
  }

  return { files, recursiveDirectories }
}

function stagedPublicationWorkspacePatterns(
  workspaces: unknown[],
  releaseWorkspaces: string[],
) {
  // Yarn applies negative workspace patterns after positive matches regardless
  // of order. The staged tree is already selectively materialized, so retain
  // positive source patterns and add exact release package paths.
  return [
    ...new Set([
      ...workspaces.filter(
        (workspace) =>
          typeof workspace !== 'string' || !workspace.startsWith('!'),
      ),
      ...releaseWorkspaces,
    ]),
  ]
}

function publicationLifecycleScriptCommands(scripts: Record<string, unknown>) {
  const commands: string[] = []
  const pending = [...PUBLICATION_LIFECYCLE_SCRIPTS]
  const visited = new Set<string>()
  while (pending.length > 0) {
    const name = pending.shift()!
    if (visited.has(name)) continue
    visited.add(name)
    const command = scripts[name]
    if (typeof command !== 'string') continue
    commands.push(command)
    for (const referencedScript of lifecycleRunScriptReferences(command)) {
      if (!visited.has(referencedScript)) pending.push(referencedScript)
    }
  }
  return commands
}

function lifecycleRunScriptReferences(script: string) {
  const references = new Set<string>()
  const pattern =
    /\b(?:npm|pnpm|bun)\s+run(?:-script)?\s+([^\s;&|]+)|\byarn\s+(?:run\s+)?([^\s;&|]+)/gu
  for (const match of script.matchAll(pattern)) {
    references.add(match[1] ?? match[2])
  }
  return references
}

function relativeLifecycleScriptPaths(script: string) {
  const paths = new Set<string>()
  const pattern = /(?:^|[\s"'`=,(])((?:\.\.?[\\/])[^ \t\r\n"'`;&|<>),]+)/gu
  for (const match of script.matchAll(pattern)) {
    paths.add(match[1])
  }
  return paths
}

function publicationContextEntryIsSelected(
  path: string,
  directory: boolean,
  selection?: PublicationContextSelection,
) {
  if (!selection) return true
  if (selection.files.has(path)) return true
  if (
    [...selection.recursiveDirectories].some((root) => pathIsWithin(root, path))
  ) {
    return true
  }
  if (!directory) return false
  return (
    [...selection.recursiveDirectories].some((root) =>
      pathIsWithin(path, root),
    ) || [...selection.files].some((file) => pathIsWithin(path, file))
  )
}

async function materializePublicationContextDirectory(
  sourceDir: string,
  destinationDir: string,
  protectedDirectories: string[],
  mappings: PublicationPathMapping[],
  selection?: PublicationContextSelection,
) {
  if (
    protectedDirectories.some(
      (protectedDirectory) => relative(protectedDirectory, sourceDir) === '',
    )
  ) {
    return
  }
  await mkdirAsync(destinationDir, { recursive: true })
  for (const entry of await readdir(sourceDir, { withFileTypes: true })) {
    if (
      PUBLICATION_CONTEXT_EXCLUDED_NAMES.has(entry.name) ||
      RECONCILIATION_STATE_PREFIXES.some((prefix) =>
        entry.name.startsWith(prefix),
      )
    ) {
      continue
    }
    const source = join(sourceDir, entry.name)
    const destination = join(destinationDir, entry.name)
    if (
      !publicationContextEntryIsSelected(source, entry.isDirectory(), selection)
    ) {
      continue
    }
    const protectedDescendant = protectedDirectories.some(
      (protectedDirectory) =>
        pathIsWithin(source, protectedDirectory) &&
        relative(source, protectedDirectory) !== '',
    )
    if (existsSync(destination)) {
      if (entry.isDirectory()) {
        await materializePublicationContextDirectory(
          source,
          destination,
          protectedDirectories,
          mappings,
          selection,
        )
      }
      continue
    }
    if (protectedDescendant) {
      await materializePublicationContextDirectory(
        source,
        destination,
        protectedDirectories,
        mappings,
        selection,
      )
    } else if (entry.isDirectory()) {
      await materializePublicationContextDirectory(
        source,
        destination,
        protectedDirectories,
        mappings,
        selection,
      )
    } else if (entry.isSymbolicLink()) {
      await materializePublicationContextSymlink(
        source,
        destination,
        protectedDirectories,
        mappings,
      )
    } else if (entry.isFile()) {
      await copyFile(source, destination, constants.COPYFILE_FICLONE)
    } else {
      throw new Error(`Unsupported publication context entry: ${source}`)
    }
  }
}

async function materializePublicationContextSymlink(
  source: string,
  destination: string,
  protectedDirectories: string[],
  mappings: PublicationPathMapping[],
) {
  const canonicalTarget = realpathSync.native(source)
  const targetStats = statSync(source)
  const mapping = mappings
    .filter(({ sourceRoot }) => pathIsWithin(sourceRoot, canonicalTarget))
    .sort((left, right) => right.sourceRoot.length - left.sourceRoot.length)[0]
  if (mapping) {
    const mappedTarget = join(
      mapping.destinationRoot,
      relative(mapping.sourceRoot, canonicalTarget),
    )
    if (resolve(mappedTarget) === resolve(destination)) {
      throw new Error(`Publication context contains a cyclic link: ${source}`)
    }
    await mkdirAsync(dirname(destination), { recursive: true })
    const linkTarget =
      process.platform === 'win32' && targetStats.isDirectory()
        ? mappedTarget
        : relative(dirname(destination), mappedTarget) || '.'
    await symlink(
      linkTarget,
      destination,
      targetStats.isDirectory() ? 'junction' : 'file',
    )
    return
  }

  if (
    mappings.some(({ sourceRoot }) => pathIsWithin(canonicalTarget, sourceRoot))
  ) {
    throw new Error(
      `Publication context link expands above its materialized root: ${source}`,
    )
  }
  if (targetStats.isDirectory()) {
    await materializePublicationContextDirectory(
      canonicalTarget,
      destination,
      protectedDirectories,
      [
        ...mappings,
        {
          sourceRoot: canonicalTarget,
          destinationRoot: destination,
        },
      ],
      undefined,
    )
  } else if (targetStats.isFile()) {
    await copyFile(canonicalTarget, destination, constants.COPYFILE_FICLONE)
  } else {
    throw new Error(`Unsupported publication context link target: ${source}`)
  }
}

export async function registerPublicationWorkspaces(
  contextRoot: string,
  workspaceRoot: string,
  packageDirs: string[],
) {
  const manifestPath = join(workspaceRoot, 'package.json')
  let manifest: Record<string, unknown> = { private: true }
  if (existsSync(manifestPath)) {
    try {
      manifest = JSON.parse(await readFileAsync(manifestPath, 'utf8'))
    } catch (error) {
      throw new Error(
        `Failed to read staged workspace manifest ${manifestPath}`,
        { cause: error },
      )
    }
  }

  const releaseWorkspaces = packageDirs.map((packageDir) =>
    relative(contextRoot, packageDir).split(sep).join('/'),
  )
  const workspaces = manifest.workspaces
  if (Array.isArray(workspaces)) {
    manifest.workspaces = stagedPublicationWorkspacePatterns(
      workspaces,
      releaseWorkspaces,
    )
  } else if (
    typeof workspaces === 'object' &&
    workspaces !== null &&
    Array.isArray((workspaces as { packages?: unknown }).packages)
  ) {
    manifest.workspaces = {
      ...workspaces,
      packages: stagedPublicationWorkspacePatterns(
        (workspaces as { packages: unknown[] }).packages,
        releaseWorkspaces,
      ),
    }
  } else {
    manifest.workspaces = releaseWorkspaces
  }
  await writeFileAtomic(manifestPath, serializeJson(manifest))
}

export async function createPublicationExecutionPackage(
  workspaceRoot: string,
  packageDir: string,
) {
  if (!pathIsWithin(workspaceRoot, packageDir)) {
    throw new Error(
      `Prepared release package is outside its publication workspace: ${packageDir}`,
    )
  }
  const root = await mkdtemp(join(tmpdir(), 'napi-rs-pre-publish-execution-'))
  const executionWorkspaceRoot = join(root, 'workspace')
  try {
    const canonicalWorkspaceRoot = realpathSync.native(workspaceRoot)
    await materializePublicationContextDirectory(
      canonicalWorkspaceRoot,
      executionWorkspaceRoot,
      [],
      [
        {
          sourceRoot: canonicalWorkspaceRoot,
          destinationRoot: executionWorkspaceRoot,
        },
      ],
    )
  } catch (error) {
    await removePreparedSnapshot(root, 'preparation', true, error)
  }
  return {
    packageDir: join(
      executionWorkspaceRoot,
      relative(workspaceRoot, packageDir),
    ),
    root,
  }
}

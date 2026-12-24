import { execSync } from 'node:child_process'
import { existsSync, statSync } from 'node:fs'
import { join } from 'node:path'

import type { RootPublisher } from '../../utils/index.js'

import { rootPublisherHint } from './root-publisher.js'
import { asRecord } from './shared.js'

interface PackagePath {
  path: string
  directory: boolean
}

function validateRootPackagePaths(
  rootDir: string,
  files: string[],
): PackagePath[] {
  const paths: PackagePath[] = []
  for (const file of new Set(files)) {
    const path = join(rootDir, file)
    if (!existsSync(path)) {
      throw new Error(`Root release package is incomplete: missing ${file}`)
    }
    paths.push({ path: file, directory: statSync(path).isDirectory() })
  }
  return paths
}

export function readNpmPackFiles(
  packageDir: string,
  packageDescription: string,
) {
  try {
    const output = execSync('npm pack --dry-run --json --ignore-scripts', {
      cwd: packageDir,
      encoding: 'utf8',
      maxBuffer: 64 * 1024 * 1024,
      stdio: ['ignore', 'pipe', 'pipe'],
    })
    return parseNpmPackFiles(output)
  } catch (error) {
    throw new Error(
      `Failed to validate the ${packageDescription} with npm pack --dry-run. Ensure npm is available and the package can be packed.`,
      { cause: error },
    )
  }
}

export function parseNpmPackFiles(output: string) {
  const parsedResult: unknown = JSON.parse(output)
  const packResults = Array.isArray(parsedResult)
    ? parsedResult
    : Object.values(asRecord(parsedResult) ?? {})
  const files = asRecord(packResults[0])?.files
  if (!Array.isArray(files)) {
    throw new Error('npm pack returned an unexpected JSON result')
  }
  return new Set(
    files
      .map((file) => asRecord(file)?.path)
      .filter((path): path is string => typeof path === 'string')
      .map((path) => path.replaceAll('\\', '/').replace(/^\.\//, '')),
  )
}

export function validateRootFacadePacklist(
  rootDir: string,
  rootPackageFiles: string[],
  rootPublisher?: RootPublisher,
) {
  const paths = validateRootPackagePaths(rootDir, rootPackageFiles)
  const packedFiles = readNpmPackFiles(rootDir, 'threadless WASI root package')

  const missingPaths = paths
    .filter(({ path, directory }) => {
      const normalizedPath = path.replaceAll('\\', '/')
      return directory
        ? ![...packedFiles].some((file) =>
            file.startsWith(`${normalizedPath}/`),
          )
        : !packedFiles.has(normalizedPath)
    })
    .map(({ path }) => path)
  if (missingPaths.length > 0) {
    throw new Error(
      `The threadless WASI root package references paths omitted by npm pack: ${missingPaths.join(', ')}. Add them to package.json "files" or remove the matching .npmignore rules.${rootPublisherHint(rootPublisher)}`,
    )
  }
}

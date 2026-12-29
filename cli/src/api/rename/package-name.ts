import { builtinModules } from 'node:module'
import { isAbsolute } from 'node:path'

import type { Target } from '../../utils/index.js'

const SCOPED_PACKAGE_PATTERN = /^(?:@([^/]+?)\/)?([^/]+?)$/
const EXCLUDED_PACKAGE_NAMES = new Set(['node_modules', 'favicon.ico'])
const WINDOWS_RESERVED_FILENAME =
  /^(?:con|prn|aux|nul|com[1-9]|lpt[1-9])(?:\.|$)/i

export function assertSafeBinaryName(name: unknown, description: string) {
  const hasControlCharacter =
    typeof name === 'string' &&
    [...name].some((character) => character.charCodeAt(0) <= 0x1f)
  if (
    typeof name !== 'string' ||
    name.length === 0 ||
    name === '.' ||
    name === '..' ||
    name.trim() !== name ||
    isAbsolute(name) ||
    /[<>:"/\\|?*]/.test(name) ||
    hasControlCharacter ||
    name.endsWith('.') ||
    WINDOWS_RESERVED_FILENAME.test(name)
  ) {
    throw new Error(
      `${description} must be a safe filename stem: ${JSON.stringify(name)}`,
    )
  }
}

function npmPackageNameIssues(name: unknown) {
  if (typeof name !== 'string') {
    return { errors: ['name must be a string'], warnings: [] }
  }

  const errors: string[] = []
  const warnings: string[] = []
  if (name.length === 0) {
    errors.push('name length must be greater than zero')
  }
  if (name.length > 214) {
    warnings.push('name can no longer contain more than 214 characters')
  }
  if (name.startsWith('.')) {
    errors.push('name cannot start with a period')
  }
  if (name.startsWith('_')) {
    errors.push('name cannot start with an underscore')
  }
  if (name.trim() !== name) {
    errors.push('name cannot contain leading or trailing spaces')
  }
  if (name.toLowerCase() !== name) {
    warnings.push('name can no longer contain capital letters')
  }
  if (EXCLUDED_PACKAGE_NAMES.has(name.toLowerCase())) {
    errors.push(`${name} is not a valid package name`)
  }
  if (builtinModules.includes(name.toLowerCase())) {
    warnings.push(`${name} is a core module name`)
  }

  const match = name.match(SCOPED_PACKAGE_PATTERN)
  const scope = match?.[1]
  const packageName = match?.[2]
  if (packageName && /[~'!()*]/.test(packageName)) {
    warnings.push('name can no longer contain special characters ("~\'!()*")')
  }
  if (
    !packageName ||
    packageName.startsWith('.') ||
    (scope
      ? encodeURIComponent(scope) !== scope ||
        encodeURIComponent(packageName) !== packageName
      : encodeURIComponent(name) !== name)
  ) {
    errors.push('name can only contain URL-friendly characters')
  }
  return {
    errors: [...new Set(errors)],
    warnings: [...new Set(warnings)],
  }
}

export function assertValidNpmPackageName(
  name: unknown,
  description: string,
  strict: boolean,
): asserts name is string {
  const { errors, warnings } = npmPackageNameIssues(name)
  const issues = strict ? [...errors, ...warnings] : errors
  if (issues.length > 0) {
    throw new Error(
      `${description} is not a valid npm package name: ${issues.join('; ')}`,
    )
  }
}

export function validatePackageIdentity(
  packageName: unknown,
  targets: Target[],
  description: string,
  strict: boolean,
) {
  assertValidNpmPackageName(packageName, description, strict)
  for (const target of targets) {
    assertValidNpmPackageName(
      `${packageName}-${target.platformArchABI}`,
      `${description} flavor for ${target.triple}`,
      strict,
    )
  }
}

export function sanitizeCargoPackageName(binaryName: string) {
  return binaryName.replace(/[^A-Za-z0-9_]/g, '_').toLowerCase()
}

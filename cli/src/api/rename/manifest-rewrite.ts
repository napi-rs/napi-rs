import type { RenameOptions } from '../../def/rename.js'
import type { Target } from '../../utils/index.js'

import {
  createJsonRecord,
  defineJsonProperty,
  type JsonRecord,
} from './json.js'

const PACKAGE_REFERENCE_FIELDS = new Set([
  'browser',
  'exports',
  'files',
  'imports',
  'main',
  'man',
  'module',
  'types',
  'typesVersions',
  'typings',
])
const DEPENDENCY_FIELDS = new Set([
  'dependencies',
  'devDependencies',
  'optionalDependencies',
  'peerDependencies',
  'peerDependenciesMeta',
])
const RECURSIVE_PACKAGE_KEY_FIELDS = new Set(['overrides', 'resolutions'])
const PNPM_PACKAGE_ARRAY_FIELDS = new Set([
  'ignoredBuiltDependencies',
  'ignoredOptionalDependencies',
  'minimumReleaseAgeExclude',
  'neverBuiltDependencies',
  'onlyBuiltDependencies',
  'trustPolicyExclude',
])

export function createManagedPackageRenames(
  oldPackageName: string,
  newPackageName: string,
  targets: Target[],
) {
  return new Map(
    targets.map((target) => [
      `${oldPackageName}-${target.platformArchABI}`,
      `${newPackageName}-${target.platformArchABI}`,
    ]),
  )
}

export function replaceManifestReference(
  value: string,
  fileRenames: Map<string, string>,
  packageRenames: Map<string, string>,
) {
  const directFile = fileRenames.get(value)
  if (directFile) {
    return directFile
  }
  if (value.startsWith('./')) {
    const relativeFile = fileRenames.get(value.slice(2))
    if (relativeFile) {
      return `./${relativeFile}`
    }
  }
  return replacePackageSelectors(value, packageRenames, false)
}

function isPackageSelectorPrefix(
  value: string,
  index: number,
  packageName: string,
  allowSelectorPrefix: boolean,
) {
  if (index === 0 || (index === 4 && value.startsWith('npm:'))) {
    return true
  }
  if (!allowSelectorPrefix) {
    return false
  }

  const previous = value[index - 1]
  if (previous !== '/' && previous !== '>') {
    return false
  }
  if (previous === '/' && !packageName.startsWith('@')) {
    const previousSlash = value.lastIndexOf('/', index - 2)
    const previousSegment = value
      .slice(previousSlash + 1, index - 1)
      .replace(/^npm:/, '')
    if (previousSegment.startsWith('@')) {
      return false
    }
  }
  return true
}

function replacePackageSelectors(
  value: string,
  packageRenames: Map<string, string>,
  allowSelectorPrefix: boolean,
) {
  let cursor = 0
  let updated = ''
  const renames = [...packageRenames].sort(
    ([left], [right]) => right.length - left.length,
  )

  while (cursor < value.length) {
    let match: { index: number; name: string; replacement: string } | undefined
    for (const [name, replacement] of renames) {
      let index = value.indexOf(name, cursor)
      while (index !== -1) {
        const next = value[index + name.length]
        if (
          isPackageSelectorPrefix(value, index, name, allowSelectorPrefix) &&
          (next === undefined || next === '/' || next === '@')
        ) {
          break
        }
        index = value.indexOf(name, index + name.length)
      }
      if (
        index !== -1 &&
        (!match ||
          index < match.index ||
          (index === match.index && name.length > match.name.length))
      ) {
        match = { index, name, replacement }
      }
    }

    if (!match) {
      updated += value.slice(cursor)
      break
    }
    updated += value.slice(cursor, match.index)
    updated += match.replacement
    cursor = match.index + match.name.length
  }
  return updated || value
}

function rewriteReferenceTree(
  value: unknown,
  fileRenames: Map<string, string>,
  packageRenames: Map<string, string>,
  rewriteKeys = true,
): unknown {
  if (typeof value === 'string') {
    return replaceManifestReference(value, fileRenames, packageRenames)
  }
  if (Array.isArray(value)) {
    return value.map((entry) =>
      rewriteReferenceTree(entry, fileRenames, packageRenames, rewriteKeys),
    )
  }
  if (typeof value !== 'object' || value === null) {
    return value
  }

  const updated = createJsonRecord()
  for (const [key, entry] of Object.entries(value)) {
    const updatedKey = rewriteKeys
      ? replaceManifestReference(key, fileRenames, packageRenames)
      : key
    if (Object.prototype.hasOwnProperty.call(updated, updatedKey)) {
      throw new Error(
        `Renaming managed manifest reference ${key} conflicts with existing key ${updatedKey}`,
      )
    }
    defineJsonProperty(
      updated,
      updatedKey,
      rewriteReferenceTree(entry, fileRenames, packageRenames, rewriteKeys),
    )
  }
  return updated
}

function rewritePackageMap(
  value: unknown,
  packageRenames: Map<string, string>,
  recursive: boolean,
): unknown {
  if (Array.isArray(value)) {
    return rewritePackageSelectorArray(value, packageRenames)
  }
  if (typeof value !== 'object' || value === null) {
    return value
  }

  const updated = createJsonRecord()
  for (const [key, entry] of Object.entries(value)) {
    const updatedKey = replacePackageSelectors(key, packageRenames, true)
    if (Object.prototype.hasOwnProperty.call(updated, updatedKey)) {
      throw new Error(
        `Renaming package reference ${key} conflicts with existing key ${updatedKey}`,
      )
    }
    const updatedEntry =
      typeof entry === 'string'
        ? replacePackageDescriptor(entry, packageRenames)
        : recursive
          ? rewritePackageMap(entry, packageRenames, true)
          : entry
    defineJsonProperty(updated, updatedKey, updatedEntry)
  }
  return updated
}

function replacePackageDescriptor(
  value: string,
  packageRenames: Map<string, string>,
) {
  if (value.startsWith('npm:')) {
    return replacePackageSelectors(value, packageRenames, false)
  }
  if (!value.startsWith('patch:')) {
    return value
  }

  const source = value.slice('patch:'.length)
  const packageSeparator = source.startsWith('@')
    ? source.indexOf('@', source.indexOf('/') + 1)
    : source.indexOf('@')
  if (packageSeparator <= 0) {
    return value
  }
  const packageName = source.slice(0, packageSeparator)
  const replacement = packageRenames.get(packageName)
  return replacement
    ? `patch:${replacement}${source.slice(packageSeparator)}`
    : value
}

function rewritePackageSelectorArray(
  value: unknown,
  packageRenames: Map<string, string>,
) {
  if (!Array.isArray(value)) {
    return value
  }
  return value.map((entry) =>
    typeof entry === 'string'
      ? replacePackageSelectors(entry, packageRenames, true)
      : entry,
  )
}

function rewritePackageSelectorKeys(
  value: unknown,
  packageRenames: Map<string, string>,
) {
  if (typeof value !== 'object' || value === null || Array.isArray(value)) {
    return value
  }
  const updated = createJsonRecord()
  for (const [key, entry] of Object.entries(value)) {
    const updatedKey = replacePackageSelectors(key, packageRenames, true)
    if (Object.prototype.hasOwnProperty.call(updated, updatedKey)) {
      throw new Error(
        `Renaming package reference ${key} conflicts with existing key ${updatedKey}`,
      )
    }
    defineJsonProperty(updated, updatedKey, entry)
  }
  return updated
}

function rewritePackageExtensions(
  value: unknown,
  packageRenames: Map<string, string>,
) {
  if (typeof value !== 'object' || value === null || Array.isArray(value)) {
    return value
  }
  const updated = createJsonRecord()
  for (const [key, entry] of Object.entries(value)) {
    const updatedKey = replacePackageSelectors(key, packageRenames, true)
    if (Object.prototype.hasOwnProperty.call(updated, updatedKey)) {
      throw new Error(
        `Renaming package reference ${key} conflicts with existing key ${updatedKey}`,
      )
    }
    if (typeof entry !== 'object' || entry === null || Array.isArray(entry)) {
      defineJsonProperty(updated, updatedKey, entry)
      continue
    }

    const updatedExtension = createJsonRecord()
    for (const [field, fieldValue] of Object.entries(entry)) {
      defineJsonProperty(
        updatedExtension,
        field,
        DEPENDENCY_FIELDS.has(field)
          ? rewritePackageMap(fieldValue, packageRenames, false)
          : fieldValue,
      )
    }
    defineJsonProperty(updated, updatedKey, updatedExtension)
  }
  return updated
}

function rewritePnpmPeerDependencyRules(
  value: unknown,
  packageRenames: Map<string, string>,
) {
  if (typeof value !== 'object' || value === null || Array.isArray(value)) {
    return value
  }
  const updated = createJsonRecord()
  for (const [key, entry] of Object.entries(value)) {
    defineJsonProperty(
      updated,
      key,
      key === 'ignoreMissing' || key === 'allowAny'
        ? rewritePackageSelectorArray(entry, packageRenames)
        : key === 'allowedVersions'
          ? rewritePackageSelectorKeys(entry, packageRenames)
          : entry,
    )
  }
  return updated
}

function rewritePnpmUpdateConfig(
  value: unknown,
  packageRenames: Map<string, string>,
) {
  if (typeof value !== 'object' || value === null || Array.isArray(value)) {
    return value
  }
  const updated = createJsonRecord()
  for (const [key, entry] of Object.entries(value)) {
    defineJsonProperty(
      updated,
      key,
      key === 'ignoreDependencies'
        ? rewritePackageSelectorArray(entry, packageRenames)
        : entry,
    )
  }
  return updated
}

function rewritePnpmConfig(
  value: unknown,
  packageRenames: Map<string, string>,
) {
  if (typeof value !== 'object' || value === null || Array.isArray(value)) {
    return value
  }
  const updated = createJsonRecord()
  for (const [key, entry] of Object.entries(value)) {
    let rewritten = entry
    if (key === 'overrides') {
      rewritten = rewritePackageMap(entry, packageRenames, true)
    } else if (key === 'patchedDependencies') {
      rewritten = rewritePackageSelectorKeys(entry, packageRenames)
    } else if (key === 'packageExtensions') {
      rewritten = rewritePackageExtensions(entry, packageRenames)
    } else if (key === 'allowedDeprecatedVersions') {
      rewritten = rewritePackageSelectorKeys(entry, packageRenames)
    } else if (key === 'allowBuilds') {
      rewritten = rewritePackageSelectorKeys(entry, packageRenames)
    } else if (key === 'peerDependencyRules') {
      rewritten = rewritePnpmPeerDependencyRules(entry, packageRenames)
    } else if (key === 'updateConfig') {
      rewritten = rewritePnpmUpdateConfig(entry, packageRenames)
    } else if (PNPM_PACKAGE_ARRAY_FIELDS.has(key)) {
      rewritten = rewritePackageSelectorArray(entry, packageRenames)
    }
    defineJsonProperty(updated, key, rewritten)
  }
  return updated
}

function replaceScriptArgument(
  argument: string,
  fileRenames: Map<string, string>,
  packageRenames: Map<string, string>,
) {
  const direct = replaceManifestReference(argument, fileRenames, packageRenames)
  if (direct !== argument) {
    return direct
  }

  const assignment = argument.match(
    /^([A-Za-z_][A-Za-z0-9_]*|--?[A-Za-z0-9][A-Za-z0-9-]*)=(.+)$/,
  )
  if (!assignment) {
    return argument
  }
  const replacement = replaceManifestReference(
    assignment[2],
    fileRenames,
    packageRenames,
  )
  return replacement === assignment[2]
    ? argument
    : `${assignment[1]}=${replacement}`
}

function rewriteScriptCommand(
  command: string,
  fileRenames: Map<string, string>,
  packageRenames: Map<string, string>,
) {
  let index = 0
  let updated = ''
  while (index < command.length) {
    const character = command[index]
    if (/\s|[|&;()<>]/.test(character)) {
      updated += character
      index += 1
      continue
    }

    if (character === '"' || character === "'") {
      const quote = character
      let end = index + 1
      while (end < command.length) {
        if (command[end] === quote) {
          break
        }
        if (
          quote === '"' &&
          command[end] === '\\' &&
          end + 1 < command.length
        ) {
          end += 2
        } else {
          end += 1
        }
      }
      if (end >= command.length) {
        updated += command.slice(index)
        break
      }
      const argument = command.slice(index + 1, end)
      updated += `${quote}${replaceScriptArgument(
        argument,
        fileRenames,
        packageRenames,
      )}${quote}`
      index = end + 1
      continue
    }

    let end = index + 1
    while (end < command.length && !/\s|[|&;()<>"']/.test(command[end])) {
      end += 1
    }
    updated += replaceScriptArgument(
      command.slice(index, end),
      fileRenames,
      packageRenames,
    )
    index = end
  }
  return updated
}

function rewriteScripts(
  value: unknown,
  fileRenames: Map<string, string>,
  packageRenames: Map<string, string>,
) {
  if (typeof value !== 'object' || value === null || Array.isArray(value)) {
    return value
  }
  const updated = createJsonRecord()
  for (const [key, entry] of Object.entries(value)) {
    defineJsonProperty(
      updated,
      key,
      typeof entry === 'string'
        ? rewriteScriptCommand(entry, fileRenames, packageRenames)
        : entry,
    )
  }
  return updated
}

function rewritePublishConfig(
  value: unknown,
  fileRenames: Map<string, string>,
  packageRenames: Map<string, string>,
) {
  if (typeof value !== 'object' || value === null || Array.isArray(value)) {
    return value
  }
  const updated = createJsonRecord()
  for (const [key, entry] of Object.entries(value)) {
    defineJsonProperty(
      updated,
      key,
      PACKAGE_REFERENCE_FIELDS.has(key)
        ? rewriteReferenceTree(entry, fileRenames, packageRenames)
        : entry,
    )
  }
  return updated
}

export function rewritePackageManifest(
  manifest: JsonRecord,
  fileRenames: Map<string, string>,
  packageRenames: Map<string, string>,
) {
  const updated = createJsonRecord()
  for (const [key, entry] of Object.entries(manifest)) {
    let rewritten = entry
    if (key === 'name' && typeof entry === 'string') {
      rewritten = replaceManifestReference(entry, new Map(), packageRenames)
    } else if (PACKAGE_REFERENCE_FIELDS.has(key)) {
      rewritten = rewriteReferenceTree(entry, fileRenames, packageRenames)
    } else if (key === 'bin') {
      rewritten = rewriteReferenceTree(
        entry,
        fileRenames,
        packageRenames,
        false,
      )
    } else if (DEPENDENCY_FIELDS.has(key)) {
      rewritten = rewritePackageMap(entry, packageRenames, false)
    } else if (key === 'dependenciesMeta') {
      rewritten = rewritePackageSelectorKeys(entry, packageRenames)
    } else if (key === 'trustedDependencies') {
      rewritten = rewritePackageSelectorArray(entry, packageRenames)
    } else if (key === 'bundledDependencies' || key === 'bundleDependencies') {
      rewritten = rewritePackageMap(entry, packageRenames, false)
    } else if (RECURSIVE_PACKAGE_KEY_FIELDS.has(key)) {
      rewritten = rewritePackageMap(entry, packageRenames, true)
    } else if (key === 'pnpm') {
      rewritten = rewritePnpmConfig(entry, packageRenames)
    } else if (key === 'scripts') {
      rewritten = rewriteScripts(entry, fileRenames, packageRenames)
    } else if (key === 'publishConfig') {
      rewritten = rewritePublishConfig(entry, fileRenames, packageRenames)
    }
    defineJsonProperty(updated, key, rewritten)
  }
  return updated
}

export function updateNapiConfigRecord(
  record: JsonRecord,
  options: RenameOptions,
) {
  if (options.binaryName !== undefined) {
    defineJsonProperty(record, 'binaryName', options.binaryName)
    delete record.name
  }
  if (options.packageName !== undefined) {
    defineJsonProperty(record, 'packageName', options.packageName)
  }
}

import { existsSync, readdirSync, readFileSync } from 'node:fs'
import { dirname, join } from 'node:path'

import { resolveModuleFilePath } from './resolve-module-file-path.js'

function compareCodeUnits(left, right) {
  return left < right ? -1 : left > right ? 1 : 0
}

function normalizeLicense(pkg) {
  if (typeof pkg.license === 'string' && pkg.license.trim().length > 0) {
    return pkg.license.trim()
  }
  if (
    pkg.license &&
    typeof pkg.license === 'object' &&
    typeof pkg.license.type === 'string' &&
    pkg.license.type.trim().length > 0
  ) {
    return pkg.license.type.trim()
  }
  if (Array.isArray(pkg.licenses)) {
    const types = pkg.licenses
      .map((entry) =>
        typeof entry === 'string'
          ? entry.trim()
          : typeof entry?.type === 'string'
            ? entry.type.trim()
            : '',
      )
      .filter(Boolean)
    if (types.length > 0) {
      return types.join(' OR ')
    }
  }
  return null
}

function normalizeAuthor(author) {
  if (typeof author === 'string' && author.trim().length > 0) {
    return author.trim()
  }
  if (author && typeof author === 'object') {
    const parts = []
    if (typeof author.name === 'string' && author.name.trim().length > 0) {
      parts.push(author.name.trim())
    }
    if (typeof author.email === 'string' && author.email.trim().length > 0) {
      parts.push(`<${author.email.trim()}>`)
    }
    if (typeof author.url === 'string' && author.url.trim().length > 0) {
      parts.push(`(${author.url.trim()})`)
    }
    if (parts.length > 0) {
      return parts.join(' ')
    }
  }
  return null
}

function normalizeRepository(repository) {
  if (typeof repository === 'string' && repository.trim().length > 0) {
    return repository.trim()
  }
  if (
    repository &&
    typeof repository === 'object' &&
    typeof repository.url === 'string' &&
    repository.url.trim().length > 0
  ) {
    return repository.url.trim()
  }
  return null
}

function normalizeText(text) {
  return text.replace(/\r\n?/g, '\n').trimEnd()
}

function findPackageRoot(filePath) {
  let dir = dirname(filePath)
  while (true) {
    const manifestPath = join(dir, 'package.json')
    if (existsSync(manifestPath)) {
      const pkg = JSON.parse(readFileSync(manifestPath, 'utf8'))
      if (
        typeof pkg.name === 'string' &&
        pkg.name.length > 0 &&
        typeof pkg.version === 'string' &&
        pkg.version.length > 0
      ) {
        return { dir, pkg }
      }
    }
    const parent = dirname(dir)
    if (parent === dir) {
      return null
    }
    dir = parent
  }
}

function pickPackageDocFile(dir, patterns) {
  const entries = readdirSync(dir, { withFileTypes: true })
    .filter((entry) => entry.isFile())
    .map((entry) => entry.name)
    .sort(compareCodeUnits)
  for (const pattern of patterns) {
    const match = entries.find((name) => pattern.test(name))
    if (match) {
      return match
    }
  }
  return null
}

function formatThirdPartyLicense(selfPackageName, bundlePath, packages) {
  const sections = [
    `Third-party software bundled in ${selfPackageName} (${bundlePath}):`,
  ]
  for (const pkg of packages) {
    const lines = [
      `${pkg.name}@${pkg.version}`,
      `License: ${pkg.license ?? 'UNKNOWN'}`,
    ]
    if (pkg.author) {
      lines.push(`Author: ${pkg.author}`)
    }
    if (pkg.repository) {
      lines.push(`Repository: ${pkg.repository}`)
    }
    if (pkg.licenseText) {
      lines.push('', pkg.licenseText)
    }
    if (pkg.noticeText) {
      lines.push('', `Notice (${pkg.noticeFile}):`, '', pkg.noticeText)
    }
    sections.push(lines.join('\n'))
  }
  return `${sections.join('\n\n---\n\n')}\n`
}

export function emitBundledPackagesManifestPlugin({
  selfPackageName,
  bundlePath,
  manifestFileName,
  licenseFileName,
}) {
  return {
    name: 'emit-bundled-packages-manifest',
    generateBundle(_outputOptions, bundle) {
      const packagesByKey = new Map()
      for (const output of Object.values(bundle)) {
        if (output.type !== 'chunk') {
          continue
        }
        for (const id of output.moduleIds) {
          if (id.startsWith('\0') || id.startsWith('rolldown:')) {
            continue
          }
          const cleanId = resolveModuleFilePath(id)
          const found = findPackageRoot(cleanId)
          if (!found) {
            throw new Error(
              `Unable to resolve package.json for bundled module: ${cleanId}`,
            )
          }
          if (found.pkg.name === selfPackageName) {
            continue
          }
          const key = `${found.pkg.name}@${found.pkg.version}`
          if (packagesByKey.has(key)) {
            continue
          }
          const licenseFile = pickPackageDocFile(found.dir, [
            /^licen[cs]e(?:\.(?:md|txt|markdown))?$/i,
            /^copying(?:\.(?:md|txt|markdown))?$/i,
          ])
          const licenseText = licenseFile
            ? normalizeText(readFileSync(join(found.dir, licenseFile), 'utf8'))
            : null
          const noticeFile = pickPackageDocFile(found.dir, [
            /^notice(?:\.(?:md|txt|markdown))?$/i,
          ])
          const noticeText = noticeFile
            ? normalizeText(readFileSync(join(found.dir, noticeFile), 'utf8'))
            : null
          packagesByKey.set(key, {
            name: found.pkg.name,
            version: found.pkg.version,
            license: normalizeLicense(found.pkg),
            author: normalizeAuthor(found.pkg.author),
            repository: normalizeRepository(found.pkg.repository),
            licenseFile,
            licenseText,
            ...(noticeFile ? { noticeFile, noticeText } : {}),
          })
        }
      }

      const packages = [...packagesByKey.values()].sort(
        (left, right) =>
          compareCodeUnits(left.name, right.name) ||
          compareCodeUnits(left.version, right.version),
      )

      this.emitFile({
        type: 'asset',
        fileName: manifestFileName,
        source: `${JSON.stringify(
          {
            schemaVersion: 1,
            bundle: bundlePath,
            packages,
          },
          null,
          2,
        )}\n`,
      })
      this.emitFile({
        type: 'asset',
        fileName: licenseFileName,
        source: formatThirdPartyLicense(selfPackageName, bundlePath, packages),
      })
    },
  }
}

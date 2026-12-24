import { resolve } from 'node:path'

import {
  getSystemDefaultTarget,
  parseTriple,
  type Target,
} from '../../utils/index.js'

const CARGO_TARGET_SELECTION_FLAGS = new Set([
  '--lib',
  '--bin',
  '--bins',
  '--example',
  '--examples',
  '--test',
  '--tests',
  '--bench',
  '--benches',
  '--all-targets',
])

/** A flag to add unless the flags already contain `check`. */
export interface RequiredFlag {
  check: string
  flag: string
}

/** `existing` plus each required flag it does not contain yet. */
export function withMissingFlags(
  existing: string,
  required: RequiredFlag[],
  separator = ' ',
): string {
  const missing = required
    .filter(({ check }) => !existing.includes(check))
    .map(({ flag }) => flag)
  return [existing, ...missing].filter(Boolean).join(separator)
}

/** Whether extra cargo args already pick which targets of the package build. */
export function hasCargoTargetSelection(cargoOptions?: string[]): boolean {
  for (const option of cargoOptions ?? []) {
    if (option === '--') {
      return false
    }
    if (CARGO_TARGET_SELECTION_FLAGS.has(option.split('=', 1)[0])) {
      return true
    }
  }
  return false
}

export function resolveCargoTargetDir({
  targetDir,
  cargoOptions,
  cwd,
  metadataTargetDirectory,
}: {
  targetDir?: string
  cargoOptions?: string[]
  cwd: string
  metadataTargetDirectory: string
}): string {
  let override = targetDir
  const options = cargoOptions ?? []
  for (let index = 0; index < options.length; index += 1) {
    const option = options[index]
    if (option === '--') {
      break
    }
    if (option === '--target-dir') {
      const value = options[index + 1]
      if (value !== undefined) {
        override = value
        index += 1
      }
    } else if (option.startsWith('--target-dir=')) {
      override = option.slice('--target-dir='.length)
    }
  }
  return override ? resolve(cwd, override) : metadataTargetDirectory
}

/**
 * Resolve the target triple the build will run against, following the same
 * precedence the build itself uses: the explicit `--target` option, then the
 * `CARGO_BUILD_TARGET` environment variable, then the host default target.
 */
export function resolveTarget(targetOption?: string): Target {
  return targetOption
    ? parseTriple(targetOption)
    : process.env.CARGO_BUILD_TARGET
      ? parseTriple(process.env.CARGO_BUILD_TARGET)
      : getSystemDefaultTarget()
}

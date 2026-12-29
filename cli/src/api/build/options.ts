import type { BuildOptions as RawBuildOptions } from '../../def/build.js'

type OutputKind = 'js' | 'dts' | 'node' | 'exe' | 'wasm'
export type Output = { kind: OutputKind; path: string }

export type BuildFormat = 'esm' | 'commonjs'

export type BuildOptions = RawBuildOptions & { cargoOptions?: string[] }
export type ParsedBuildOptions = Omit<BuildOptions, 'cwd' | 'format'> & {
  cwd: string
  format: BuildFormat
}

type BuildFormatOptions = {
  format?: string
  esm?: boolean
  commonjs?: boolean
}

/**
 * Resolve the explicit build format and its legacy CLI/API aliases.
 *
 * CommonJS is the historical default. The aliases are intentionally kept
 * separate from `format` because `--esm` and `--commonjs` are boolean flags,
 * while `--format` takes a value.
 */
export function resolveBuildFormat(options: BuildFormatOptions): BuildFormat {
  let format: BuildFormat | undefined
  if (options.format !== undefined) {
    if (options.format === 'esm' || options.format === 'commonjs') {
      format = options.format
    } else {
      throw new Error(
        `Invalid build format ${JSON.stringify(options.format)}. Expected \`esm\` or \`commonjs\`.`,
      )
    }
  }

  if (options.esm && options.commonjs) {
    throw new Error('`--esm` and `--commonjs` cannot be used together.')
  }

  const aliasFormat = options.esm
    ? 'esm'
    : options.commonjs
      ? 'commonjs'
      : undefined
  if (format && aliasFormat && format !== aliasFormat) {
    throw new Error(
      `\`--format ${format}\` cannot be used with \`--${aliasFormat}\`.`,
    )
  }

  return format ?? aliasFormat ?? 'commonjs'
}

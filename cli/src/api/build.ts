import { execFileSync, spawn } from 'node:child_process'
import { createHash, randomUUID } from 'node:crypto'
import {
  existsSync,
  mkdirSync,
  readFileSync,
  realpathSync,
  statSync,
} from 'node:fs'
import { mkdtemp as mkdtempAsync, rm } from 'node:fs/promises'
import { createRequire } from 'node:module'
import { homedir } from 'node:os'
import {
  basename,
  dirname,
  isAbsolute,
  join,
  parse,
  relative,
  resolve,
  sep,
} from 'node:path'
import { fileURLToPath } from 'node:url'

import * as colors from 'colorette'
import { gte } from 'semver'

import type { BuildOptions as RawBuildOptions } from '../def/build.js'
import {
  CLI_VERSION,
  canonicalizeReconciliationPath,
  cargoTargetTriple,
  collectFeatureSelection,
  commitFileSystemTransaction,
  commonJsDeclarationBarrier,
  copyFileAtomic,
  type Crate,
  debugFactory,
  DEFAULT_TYPE_DEF_HEADER,
  emscriptenEnvironmentSupportsBrowser,
  emscriptenPackageLayout,
  fileExists,
  type FallbackBindingConfig,
  getSystemDefaultTarget,
  getNapiDeriveDependentCrates,
  getPackageReconciliationRoot,
  getTargetLinker,
  isWasmArtifact,
  mkdirAsync,
  type NapiConfig,
  normalizeFallbackBinding,
  parseMetadata,
  parseTriple,
  parseWasiArtifactMetadata,
  processTypeDefs,
  readFileAsync,
  readNapiConfig,
  rebaseDeclarationSpecifiers,
  removeNodeStreamWebTypeImports,
  rewriteUnboundNodeGlobalTypeQueries,
  rewriteTypeImportReferences,
  checkSelfsign,
  scanExportedName,
  signFileAtomic,
  type Target,
  targetToEnvVar,
  tryInstallCargoBinary,
  unlinkAsync,
  rustBundledWasiLibc,
  wasiLibcHasNewFutexAbi,
  wasiLoaderSuffix,
  WASI_ARTIFACT_METADATA_PREFIX,
  wasiSdkMajorVersion,
  wasiTargetHasThreads,
  writeFileAtomic,
  withFileSystemReconciliation,
  dirExistsAsync,
  readdirAsync,
  type CargoWorkspaceMetadata,
} from '../utils/index.js'

import {
  appendEmscriptenLoaderDeclarations,
  assertBindingTargetIdentFree,
  createCjsBinding,
  createEmscriptenBrowserBinding,
  createEmscriptenDeferredBinding,
  createEmscriptenDeferredBindingTypeDef,
  createEmscriptenNodeBinding,
  createEsmBinding,
  NAPI_BINDING_TARGET_EXPORT,
  patchEmscriptenGlueJs,
} from './templates/index.js'
import {
  createWasiBinding,
  createWasiBrowserBinding,
  createWasiDeferredBrowserBinding,
  createWasiDeferredBrowserBindingTypeDef,
} from './templates/load-wasi-template.js'
import {
  createWasiBrowserWorkerBinding,
  WASI_WORKER_TEMPLATE,
} from './templates/wasi-worker-template.js'

const debug = debugFactory('build')
const require = createRequire(import.meta.url)
// Oldest emnapi whose Emscripten JS library links with current emcc.
const MIN_EMSCRIPTEN_EMNAPI_VERSION = '2.0.0-beta.2'
const MANAGED_WASI_FLAVORS = [
  { platformArchABI: 'wasm32-wasi', loaderSuffix: 'wasi', hasThreads: true },
  {
    platformArchABI: 'wasm32-wasip1',
    loaderSuffix: 'wasip1',
    hasThreads: false,
  },
] as const

/**
 * Everything a generated loader can report through `__napiBindingTarget`, as a
 * TypeScript literal union. It lists every WASI flavor napi-rs knows instead of
 * the flavors one package builds: `NAPI_RS_NATIVE_LIBRARY_PATH` may point at
 * any generated WASI loader, and the root entry then reports what that loader
 * loaded. A narrower union would make TypeScript reject the branches the
 * override can actually reach.
 */
const BINDING_TARGET_TYPE_UNION = [
  "'native'",
  ...MANAGED_WASI_FLAVORS.map((flavor) => `'${flavor.platformArchABI}'`),
].join(' | ')

const BINDING_TARGET_TYPE_DECLARATION = `
/**
 * Which binding artifact the generated loader actually loaded: \`'native'\` for
 * a native addon, otherwise the \`platformArchABI\` of the WASI flavor. Every
 * flavor napi-rs can build is listed, because \`NAPI_RS_NATIVE_LIBRARY_PATH\`
 * can point the loader at a WASI artifact this package does not build itself.
 */
export declare const ${NAPI_BINDING_TARGET_EXPORT}: ${BINDING_TARGET_TYPE_UNION}
`

/**
 * The declaration for a file that types one fixed WASI or Emscripten artifact.
 *
 * A flavor's own loaders bake their `platformArchABI` in at generation time
 * and have no override to read — `NAPI_RS_NATIVE_LIBRARY_PATH` exists only in
 * the root loader — so the union {@link BINDING_TARGET_TYPE_DECLARATION}
 * declares is unreachable for them, and declaring it would stop a consumer of
 * a fixed artifact from narrowing. The wording matches the declaration the
 * deferred `./workerd` entry already emits for the same reason.
 */
const createBindingTargetFlavorDeclaration = (platformArchABI: string) => `
/** The ${platformArchABI === 'wasm32-emscripten' ? 'Emscripten build' : 'WASI flavor'} this loader instantiates. */
export declare const ${NAPI_BINDING_TARGET_EXPORT}: '${platformArchABI}'
`

/**
 * How `source` exports `__napiBindingTarget`, and whether it exports by
 * assignment instead.
 *
 * Only a real top-level export counts, and only the parser can tell one from
 * the other places the name reaches a declaration file: `napi-derive`'s
 * `js_doc` copies doc comments through verbatim, a `--dts-header` may carry a
 * commented-out example of the declaration — or of `export = binding` — and a
 * member of a `declare namespace` or `declare module` block is an export of
 * that block, not of the file. Importing any of those yields TS2305, so
 * treating one as the declaration would leave the generated declaration
 * unwritten. A longer export such as `__napiBindingTargetInfo` is a different
 * name and never counts — `assertBindingTargetIdentFree` only reserves the
 * exact one.
 *
 * {@link scanExportedName} carries the rest of the rule in its `ownsName`
 * result: which export shapes claim the name, and why the ones that live in
 * type space alone let the generated declaration merge with them instead.
 */
const bindingTargetExports = (source: string) =>
  scanExportedName(source, NAPI_BINDING_TARGET_EXPORT)

/**
 * Every literal a declaration this CLI wrote can name. The root entry's union
 * {@link BINDING_TARGET_TYPE_UNION} and a flavor's own literal
 * ({@link createBindingTargetFlavorDeclaration}) are both spelled out of this
 * set, so a declaration whose type is built only from these is one of ours and
 * may be refreshed in place; anything else belongs to whoever wrote it.
 *
 * A flavor dropped from {@link MANAGED_WASI_FLAVORS} stops being recognised,
 * and its declaration is preserved rather than refreshed: a literal this
 * version can no longer write is indistinguishable from one a `--dts-header`
 * contributed.
 */
const MANAGED_BINDING_TARGET_LITERALS = new Set([
  'native',
  ...MANAGED_WASI_FLAVORS.map((flavor) => flavor.platformArchABI),
])

/**
 * Whether a declared type is one this CLI wrote. Keyed on the type rather than
 * on the doc comment above it, so rewording a comment cannot strand a
 * declaration this version would otherwise refresh.
 */
const isGeneratedBindingTargetType = (type: string) =>
  type
    .split('|')
    .map((member) => member.trim())
    .every(
      (member) =>
        /^'[^']*'$/.test(member) &&
        MANAGED_BINDING_TARGET_LITERALS.has(member.slice(1, -1)),
    )

type OutputKind = 'js' | 'dts' | 'node' | 'exe' | 'wasm'
type Output = { kind: OutputKind; path: string }
type WasiBindingMetadata = {
  exports: string[]
  bindingTypeDef?: string
}

export type BuildFormat = 'esm' | 'commonjs'

type BuildOptions = RawBuildOptions & { cargoOptions?: string[] }
type ParsedBuildOptions = Omit<BuildOptions, 'cwd' | 'format'> & {
  cwd: string
  format: BuildFormat
}

export { WASI_ARTIFACT_METADATA_PREFIX }

// The host protocol a binding built with the `napi-async-runtime` crate
// exposes (contract version 4). See crates/async-runtime/README.md.
const ASYNC_RUNTIME_HOST_EXPORTS = [
  'getCurrentThreadTaskHostContractVersion',
  'isCurrentThreadHostRegistrationActive',
  'registerCurrentThreadTaskHost',
  'registerTimerHost',
  'reserveCurrentThreadHostRegistration',
  'unregisterCurrentThreadTaskHost',
  'unregisterTimerHost',
] as const

export interface AsyncRuntimeHostContractInput {
  /** The addon's export names, as reported by the type definition pass. */
  idents: string[]
  /** Whether `napi.wasm.asyncRuntime` is on. */
  asyncRuntime: boolean
  /**
   * Whether `idents` is real export metadata. `napi-derive` without its
   * `type-def` feature emits no type definitions, so the ident list is empty
   * for every such addon — including one that does export the whole host
   * contract. An empty list is only evidence when this is `true`.
   */
  typeDefAvailable: boolean
  packageName: string
}

/**
 * Cross-check `napi.wasm.asyncRuntime` against the addon's export list.
 *
 * Returns the message to throw (`error`) or to log (`warning`), if any. With
 * no type-def metadata there is nothing to check against, so the build says so
 * and defers to the loader's own runtime detection.
 */
export function checkAsyncRuntimeHostContract({
  idents,
  asyncRuntime,
  typeDefAvailable,
  packageName,
}: AsyncRuntimeHostContractInput): { error?: string; warning?: string } {
  if (!typeDefAvailable) {
    if (!asyncRuntime) {
      return {}
    }
    return {
      warning: `napi.wasm.asyncRuntime is enabled but ${packageName} is built without the \`type-def\` feature of \`napi-derive\`, so \`napi build\` has no export list to check the napi-async-runtime host contract against. The generated loaders still verify the contract at load time and fail with ERR_NAPI_ASYNC_RUNTIME_BINDING_MISMATCH if the binding does not expose it.`,
    }
  }
  const missingHostExports = ASYNC_RUNTIME_HOST_EXPORTS.filter(
    (name) => !idents.includes(name),
  )
  if (asyncRuntime && missingHostExports.length > 0) {
    return {
      error: `napi.wasm.asyncRuntime is enabled but ${packageName} does not export the napi-async-runtime host contract. Missing: ${missingHostExports.join(', ')}. Build the addon against the \`napi-async-runtime\` crate (see crates/async-runtime/README.md) or unset napi.wasm.asyncRuntime.`,
    }
  }
  if (!asyncRuntime && missingHostExports.length === 0) {
    return {
      warning: `${packageName} exports the napi-async-runtime host contract but napi.wasm.asyncRuntime is not enabled. The generated WASI loaders will not install the CurrentThread task and timer hosts, so a binding running the CurrentThread flavor (the default on every wasm target) will make no progress unless the hosts are installed by hand. A wasm32-wasip1-threads binding that configures MultiThread does not need them.`,
    }
  }
  return {}
}

type CargoConfigFingerprint = readonly [path: string, hash: string]

const FORCE_BUILD_TOKENS_FILE = '.napi-force-build.json'
const FORCE_BUILD_INVALIDATED_FILE = '.napi-type-def-invalidated.json'
const OBSERVED_EMITTED_CRATES_FILE = '.napi-observed-crates.json'

async function readObservedEmittedCrates(
  typeDefTmpFolder: string,
): Promise<Set<string>> {
  const filePath = join(typeDefTmpFolder, OBSERVED_EMITTED_CRATES_FILE)
  try {
    const raw = await readFileAsync(filePath, 'utf8')
    const parsed: unknown = JSON.parse(raw)
    if (!Array.isArray(parsed)) {
      return new Set()
    }
    return new Set(
      parsed.filter(
        (entry): entry is string =>
          typeof entry === 'string' &&
          entry.length > 0 &&
          !entry.startsWith('.'),
      ),
    )
  } catch {
    return new Set()
  }
}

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
interface RequiredFlag {
  check: string
  flag: string
}

/** `existing` plus each required flag it does not contain yet. */
function withMissingFlags(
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

export function stripWindowsVerbatimPrefix(path: string): string {
  if (path.length >= 8 && path.slice(0, 8).toUpperCase() === '\\\\?\\UNC\\') {
    return `\\\\${path.slice(8)}`
  }
  if (
    path.startsWith('\\\\?\\') &&
    path.length >= 6 &&
    ((path[4] >= 'A' && path[4] <= 'Z') ||
      (path[4] >= 'a' && path[4] <= 'z')) &&
    path[5] === ':'
  ) {
    return path.slice(4)
  }
  return path
}

export function compareCodeUnits(a: string, b: string): number {
  return a < b ? -1 : a > b ? 1 : 0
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

export function getArtifactLockDir({
  targetDir,
  cargoTriple,
  profile,
  srcName,
}: {
  targetDir: string
  cargoTriple: string
  profile: string
  srcName: string
}): string {
  const hash = createHash('sha256')
    .update(JSON.stringify({ cargoTriple, profile, srcName }))
    .digest('hex')
    .slice(0, 16)
  return join(targetDir, 'napi-rs', '.artifact-locks', hash)
}

function canonicalizeNearestExistingPrefix(path: string): string {
  let current = stripWindowsVerbatimPrefix(resolve(path))
  const missingSegments: string[] = []
  while (true) {
    try {
      return stripWindowsVerbatimPrefix(
        join(realpathSync.native(current), ...missingSegments),
      )
    } catch (error) {
      const code = (error as NodeJS.ErrnoException).code
      if (code !== 'ENOENT' && code !== 'ENOTDIR') {
        return stripWindowsVerbatimPrefix(join(current, ...missingSegments))
      }
      const parent = dirname(current)
      if (parent === current) {
        return stripWindowsVerbatimPrefix(join(current, ...missingSegments))
      }
      missingSegments.unshift(basename(current))
      current = parent
    }
  }
}

function lexicalRelativeWithinWorkspace(
  path: string,
  workspaceRoot: string,
): string | undefined {
  const relativePath = relative(workspaceRoot, path)
  if (
    isAbsolute(relativePath) ||
    relativePath === '..' ||
    relativePath.startsWith(`..${sep}`)
  ) {
    return undefined
  }
  return relativePath === '' ? '.' : relativePath.split(sep).join('/')
}

function isOutsideRelativePath(relativePath: string) {
  return (
    isAbsolute(relativePath) ||
    relativePath === '..' ||
    relativePath.startsWith(`..${sep}`)
  )
}

// The type-def cache folder name feeds `NAPI_TYPE_DEF_TMP_FOLDER`, which
// napi-build marks `rerun-if-env-changed`. Any absolute path baked into it
// makes two checkouts of the same workspace (e.g. git worktrees) sharing a
// `CARGO_TARGET_DIR` rerun the build script and recompile the addon on every
// alternation, even though Cargo itself would reuse the artifacts: Cargo
// fingerprints workspace packages by their workspace-relative path. Identify
// paths inside the workspace the same way. Paths outside it (registry and git
// sources, `CARGO_HOME` config) are left absolute; they are shared by every
// checkout anyway.
function relativeWithinWorkspace(
  path: string,
  workspaceRoot: string | undefined,
): string | undefined {
  if (!workspaceRoot) {
    return undefined
  }
  const cleanPath = stripWindowsVerbatimPrefix(path)
  const cleanWorkspaceRoot = stripWindowsVerbatimPrefix(workspaceRoot)
  const lexical = lexicalRelativeWithinWorkspace(cleanPath, cleanWorkspaceRoot)
  if (lexical !== undefined) {
    return lexical
  }
  const canonicalPath = canonicalizeNearestExistingPrefix(cleanPath)
  const canonicalWorkspaceRoot =
    canonicalizeNearestExistingPrefix(cleanWorkspaceRoot)
  return lexicalRelativeWithinWorkspace(canonicalPath, canonicalWorkspaceRoot)
}

export function toWorkspaceRelativePath(
  path: string,
  workspaceRoot: string | undefined,
): string {
  return relativeWithinWorkspace(path, workspaceRoot) ?? path
}

const WORKSPACE_ROOT_PLACEHOLDER = '$WORKSPACE_ROOT'

interface ParsedPathPackageId {
  prefix: string
  rawUrl: string
  suffix: string
}

// Parses Cargo path package IDs in both formats emitted by `cargo metadata`:
// - current (`PkgIdSpec`): `path+file:///ws/crate#name@1.0.0`
// - legacy (`Display`):    `name 1.0.0 (path+file:///ws/crate)`
function parsePathPackageId(id: string): ParsedPathPackageId | undefined {
  if (id.startsWith('path+')) {
    const rawUrl = id.slice('path+'.length)
    return rawUrl.length > 0 && !rawUrl.includes(' ')
      ? { prefix: 'path+', rawUrl, suffix: '' }
      : undefined
  }
  if (!id.endsWith(')')) {
    return undefined
  }
  const firstSpace = id.indexOf(' ')
  if (firstSpace <= 0) {
    return undefined
  }
  const secondSpace = id.indexOf(' ', firstSpace + 1)
  if (secondSpace <= firstSpace + 1) {
    return undefined
  }
  const sourcePrefix = ' (path+'
  if (!id.startsWith(sourcePrefix, secondSpace)) {
    return undefined
  }
  const urlStart = secondSpace + sourcePrefix.length
  const rawUrl = id.slice(urlStart, -1)
  if (rawUrl.length === 0 || rawUrl.includes(' ')) {
    return undefined
  }
  return {
    prefix: id.slice(0, urlStart),
    rawUrl,
    suffix: ')',
  }
}

export function normalizeWorkspacePackageId(
  id: string,
  workspaceRoot: string | undefined,
): string {
  if (!workspaceRoot) {
    return id
  }
  const parsed = parsePathPackageId(id)
  if (!parsed) {
    return id
  }
  let url: URL
  try {
    url = new URL(parsed.rawUrl)
  } catch {
    return id
  }
  if (url.protocol !== 'file:') {
    return id
  }
  const fileUrl = new URL(url.href)
  fileUrl.search = ''
  fileUrl.hash = ''
  let packagePath: string
  try {
    packagePath = fileURLToPath(fileUrl)
  } catch {
    return id
  }
  const relativePath = relativeWithinWorkspace(packagePath, workspaceRoot)
  if (relativePath === undefined) {
    return id
  }
  const encodedSubpath =
    relativePath === '.'
      ? ''
      : `/${relativePath.split('/').map(encodeURIComponent).join('/')}`
  const normalizedHash =
    parsed.prefix === 'path+' &&
    url.hash.startsWith('#') &&
    url.hash.length > 1 &&
    !url.hash.includes('@')
      ? `#${encodeURIComponent(basename(packagePath))}@${url.hash.slice(1)}`
      : url.hash
  return `${parsed.prefix}file://${WORKSPACE_ROOT_PLACEHOLDER}${encodedSubpath}${url.search}${normalizedHash}${parsed.suffix}`
}

export function getCargoDependencyGraphFingerprint(
  metadata: CargoWorkspaceMetadata,
  rootPackageId: string,
): string {
  const normalizeId = (id: string) =>
    normalizeWorkspacePackageId(id, metadata.workspace_root)
  const packages = new Map(metadata.packages.map((pkg) => [pkg.id, pkg]))
  const nodes = new Map(
    (metadata.resolve?.nodes ?? []).map((node) => [node.id, node]),
  )
  const pending = [rootPackageId]
  const visited = new Set<string>()
  const graph = []

  while (pending.length > 0) {
    const id = pending.pop()!
    if (visited.has(id)) {
      continue
    }
    visited.add(id)

    const node = nodes.get(id)
    const pkg = packages.get(id)
    const dependencies = (node?.deps ?? [])
      .map((dependency) => ({
        name: dependency.name,
        pkg: normalizeId(dependency.pkg),
        kinds: dependency.dep_kinds
          .map(({ kind, target }) => ({ kind, target }))
          .sort(
            (left, right) =>
              compareCodeUnits(left.kind ?? '', right.kind ?? '') ||
              compareCodeUnits(left.target ?? '', right.target ?? ''),
          ),
      }))
      .sort((left, right) =>
        compareCodeUnits(JSON.stringify(left), JSON.stringify(right)),
      )
    for (const dependency of node?.deps ?? []) {
      pending.push(dependency.pkg)
    }

    graph.push({
      id: normalizeId(id),
      manifestPath:
        pkg?.manifest_path &&
        toWorkspaceRelativePath(pkg.manifest_path, metadata.workspace_root),
      resolvedFeatures: [...(node?.features ?? [])].sort(compareCodeUnits),
      dependencies,
      declaredDependencies: (pkg?.dependencies ?? [])
        .map((dependency) => ({
          name: dependency.name,
          source: dependency.source,
          requirement: dependency.req,
          kind: dependency.kind,
          rename: dependency.rename,
          optional: dependency.optional,
          usesDefaultFeatures: dependency.uses_default_features,
          features: [...dependency.features].sort(compareCodeUnits),
          target: dependency.target,
          registry: dependency.registry,
        }))
        .sort((left, right) =>
          compareCodeUnits(JSON.stringify(left), JSON.stringify(right)),
        ),
      declaredFeatures: Object.entries(pkg?.features ?? {})
        .map(
          ([name, features]) =>
            [name, [...features].sort(compareCodeUnits)] as const,
        )
        .sort(([left], [right]) => compareCodeUnits(left, right)),
    })
  }

  graph.sort((left, right) => compareCodeUnits(left.id, right.id))
  return createHash('sha256').update(JSON.stringify(graph)).digest('hex')
}

export function getTypeDefCacheFolder(options: {
  targetDir: string
  crateName: string
  manifestPath: string
  workspaceRoot?: string
  targetTriple: string
  profile: string
  features?: string[]
  allFeatures?: boolean
  noDefaultFeatures?: boolean
  cargoOptions?: string[]
  rustFlags?: Record<string, string | undefined>
  cargoProfileEnv?: Record<string, string | undefined>
  cargoConfig?: CargoConfigFingerprint[]
  cargoDependencyGraph?: string
}) {
  const features = [
    ...new Set(
      (options.features ?? []).flatMap((feature) =>
        feature.split(/[,\s]+/).filter(Boolean),
      ),
    ),
  ].sort(compareCodeUnits)
  const rustFlags = Object.entries(options.rustFlags ?? {})
    .filter((entry): entry is [string, string] => entry[1] !== undefined)
    .sort(([left], [right]) => compareCodeUnits(left, right))
  const cargoConfig = (options.cargoConfig ?? [])
    .map(
      ([path, hash]) =>
        [toWorkspaceRelativePath(path, options.workspaceRoot), hash] as const,
    )
    .sort(([left], [right]) => compareCodeUnits(left, right))
  const cargoProfileEnv = Object.entries(options.cargoProfileEnv ?? {})
    .filter((entry): entry is [string, string] => entry[1] !== undefined)
    .sort(([left], [right]) => compareCodeUnits(left, right))
  const identity = JSON.stringify({
    version: 6,
    cliVersion: CLI_VERSION,
    manifestPath: toWorkspaceRelativePath(
      options.manifestPath,
      options.workspaceRoot,
    ),
    cargoDependencyGraph: options.cargoDependencyGraph,
    targetTriple: options.targetTriple,
    profile: options.profile,
    features: {
      selected: features,
      all: options.allFeatures === true,
      noDefault: options.noDefaultFeatures === true,
    },
    cargoOptions: options.cargoOptions ?? [],
    rustFlags,
    cargoProfileEnv,
    cargoConfig,
  })
  const hash = createHash('sha256')
    .update(identity)
    .digest('hex')
    .substring(0, 16)

  return join(options.targetDir, 'napi-rs', `${options.crateName}-${hash}`)
}

function forceBuildEnvKey(crateName: string): string {
  return `NAPI_FORCE_BUILD_${crateName.replace(/-/g, '_').toUpperCase()}`
}

async function readForceBuildTokens(typeDefTmpFolder: string): Promise<{
  tokens: Record<string, string>
  fileExists: boolean
  corrupt: boolean
}> {
  const tokenPath = join(typeDefTmpFolder, FORCE_BUILD_TOKENS_FILE)
  let raw: string
  try {
    raw = await readFileAsync(tokenPath, 'utf8')
  } catch (error) {
    if ((error as NodeJS.ErrnoException).code === 'ENOENT') {
      return { tokens: {}, fileExists: false, corrupt: false }
    }
    debug.warn(`Failed to read ${tokenPath}: ${(error as Error).message}`)
    return { tokens: {}, fileExists: true, corrupt: true }
  }
  try {
    const parsed: unknown = JSON.parse(raw)
    if (
      typeof parsed !== 'object' ||
      parsed === null ||
      Array.isArray(parsed)
    ) {
      return { tokens: {}, fileExists: true, corrupt: true }
    }
    const tokens: Record<string, string> = {}
    let corrupt = false
    for (const [key, value] of Object.entries(
      parsed as Record<string, unknown>,
    )) {
      if (typeof value === 'string' && value.length > 0) {
        tokens[key] = value
      } else {
        corrupt = true
      }
    }
    return { tokens, fileExists: true, corrupt }
  } catch (error) {
    debug.warn(`Failed to parse ${tokenPath}: ${(error as Error).message}`)
    return { tokens: {}, fileExists: true, corrupt: true }
  }
}

async function readInvalidatedTypeDefCrates(typeDefTmpFolder: string): Promise<{
  crates: Set<string>
  invalidateAll: boolean
  fileExists: boolean
}> {
  const invalidatedPath = join(typeDefTmpFolder, FORCE_BUILD_INVALIDATED_FILE)
  let raw: string
  try {
    raw = await readFileAsync(invalidatedPath, 'utf8')
  } catch (error) {
    if ((error as NodeJS.ErrnoException).code === 'ENOENT') {
      return { crates: new Set(), invalidateAll: false, fileExists: false }
    }
    debug.warn(`Failed to read ${invalidatedPath}: ${(error as Error).message}`)
    return { crates: new Set(), invalidateAll: true, fileExists: true }
  }
  try {
    const parsed: unknown = JSON.parse(raw)
    if (
      !Array.isArray(parsed) ||
      parsed.some((entry) => typeof entry !== 'string' || entry.length === 0)
    ) {
      return { crates: new Set(), invalidateAll: true, fileExists: true }
    }
    return {
      crates: new Set(parsed as string[]),
      invalidateAll: false,
      fileExists: true,
    }
  } catch (error) {
    debug.warn(
      `Failed to parse ${invalidatedPath}: ${(error as Error).message}`,
    )
    return { crates: new Set(), invalidateAll: true, fileExists: true }
  }
}

async function recordInvalidatedTypeDefCrates(
  typeDefTmpFolder: string,
  crateNames: Iterable<string>,
): Promise<void> {
  const newNames = [...crateNames]
  if (newNames.length === 0) {
    return
  }
  const existing = await readInvalidatedTypeDefCrates(typeDefTmpFolder)
  if (existing.invalidateAll) {
    // Keep existing corrupt marker as-is; next build will force-rebuild all crates.
    return
  }
  const merged = new Set([...existing.crates, ...newNames])
  const ordered = [...merged].sort(compareCodeUnits)
  await writeFileAtomic(
    join(typeDefTmpFolder, FORCE_BUILD_INVALIDATED_FILE),
    `${JSON.stringify(ordered, null, 2)}\n`,
    'utf8',
  )
}

export async function snapshotTypeDefFolder(
  folder: string,
): Promise<Map<string, Buffer>> {
  const snapshot = new Map<string, Buffer>()
  const entries = await readdirAsync(folder, { withFileTypes: true })
  for (const entry of entries) {
    if (!entry.isFile() || entry.name.startsWith('.')) {
      continue
    }
    snapshot.set(entry.name, await readFileAsync(join(folder, entry.name)))
  }
  return snapshot
}

export async function restoreTypeDefFolder(
  folder: string,
  snapshot: Map<string, Buffer>,
  extraInvalidatedCrates: Iterable<string> = [],
  recordInvalidated: (
    typeDefTmpFolder: string,
    crateNames: Iterable<string>,
  ) => Promise<void> = recordInvalidatedTypeDefCrates,
): Promise<string[]> {
  const currentEntries = await readdirAsync(folder, { withFileTypes: true })
  const currentFiles = new Set<string>()
  const untrackedToRemove: string[] = []
  for (const entry of currentEntries) {
    if (!entry.isFile() || entry.name.startsWith('.')) {
      continue
    }
    currentFiles.add(entry.name)
    if (!snapshot.has(entry.name)) {
      untrackedToRemove.push(entry.name)
    }
  }

  const toRestore: Array<[name: string, originalContent: Buffer]> = []
  for (const [name, originalContent] of snapshot) {
    const filePath = join(folder, name)
    if (currentFiles.has(name)) {
      const currentContent = await readFileAsync(filePath)
      if (currentContent.equals(originalContent)) {
        continue
      }
    }
    toRestore.push([name, originalContent])
  }

  // Persist invalidation BEFORE restoring any snapshot file so an I/O error or
  // crash between writes can never leave old declarations paired with a newer
  // Cargo fingerprint without the invalidation marker already on disk.
  const cratesToInvalidate = new Set<string>([
    ...toRestore.map(([name]) => name),
    ...extraInvalidatedCrates,
  ])
  if (cratesToInvalidate.size > 0) {
    await recordInvalidated(folder, cratesToInvalidate)
  }

  for (const name of untrackedToRemove) {
    try {
      await unlinkAsync(join(folder, name))
    } catch (error) {
      if ((error as NodeJS.ErrnoException).code !== 'ENOENT') {
        throw error
      }
    }
  }
  for (const [name, originalContent] of toRestore) {
    await writeFileAtomic(join(folder, name), originalContent)
  }
  return toRestore.map(([name]) => name)
}

/**
 * Name of the emnapi archive directory built against the wasi-sdk 34 ABI.
 * Only the threaded target has one: the signature change it carries lives in
 * the threads-only futex code.
 */
export const EMNAPI_WASI_SDK_34_LINK_DIR = 'wasm32-wasip1-threads-wasi-sdk-34'

export interface EmnapiLinkDirSelection {
  /** Directory name under `emnapi/lib` whose archives should be linked. */
  linkDirName: string
  /** Detected wasi-sdk major version, `null` when no wasi-sdk is configured. */
  wasiSdkMajor: number | null
  /** `true` when the toolchain needs the wasi-sdk 34 archives. */
  needsWasiSdk34: boolean
}

/**
 * Pick the emnapi archive directory for a WASI build.
 *
 * wasi-libc removed the unused `int op` parameter from
 * `__wasilibc_futex_wait_atomic_wait` / `__wasilibc_futex_wait_maybe_busy`,
 * and wasi-sdk 34 is the first release shipping the 3-argument signature.
 * Linking the legacy 4-argument archives against a wasi-sdk >= 34 sysroot
 * makes `wasm-ld` report `function signature mismatch` and emit an invalid
 * wasm module, so emnapi publishes a second archive set for the new ABI and
 * the directory has to be chosen by wasi-sdk version, not by target triple.
 *
 * Without `WASI_SDK_PATH`, cargo links through `rust-lld` against the
 * wasi-libc bundled with the Rust standard library, so that archive is
 * probed instead. Rust picked up wasi-sdk 34 in rust-lang/rust#161773, which
 * lands in 1.100, and a toolchain carrying it needs the new archives even
 * though no wasi-sdk is configured.
 *
 * The legacy directory stays the default whenever the ABI cannot be
 * determined, and older emnapi releases ship it alone.
 */
export function selectEmnapiLinkDir(
  emnapiLibDir: string,
  wasiTarget: string,
  hasThreads: boolean,
  wasiSdkPath: string | undefined,
  {
    cwd,
    rustWasiLibc,
  }: {
    // The directory Cargo is spawned in. It selects the toolchain, so the
    // sysroot probe has to use it too.
    cwd?: string
    // Omit to resolve the Rust sysroot lazily, so a configured wasi-sdk never
    // pays for a `rustc` invocation. Pass `null` to skip the probe.
    rustWasiLibc?: string | null
  } = {},
): EmnapiLinkDirSelection {
  const usingWasiSdk = Boolean(wasiSdkPath) && existsSync(wasiSdkPath!)
  const wasiSdkMajor = usingWasiSdk ? wasiSdkMajorVersion(wasiSdkPath!) : null
  // Whichever wasi-libc actually gets linked decides the ABI: the wasi-sdk
  // sysroot when one is configured, otherwise the copy bundled with the Rust
  // standard library. Only the threaded target has a second archive set, so
  // `hasThreads` gates the probe as well as the result — a threadless build
  // must not pay for a `rustc` invocation and an archive read it cannot use.
  const needsWasiSdk34 =
    hasThreads &&
    (usingWasiSdk
      ? wasiSdkMajor !== null && wasiSdkMajor >= 34
      : wasiLibcHasNewFutexAbi(
          rustWasiLibc === undefined
            ? rustBundledWasiLibc(wasiTarget, cwd)
            : rustWasiLibc,
        ) === true)
  const linkDirName =
    needsWasiSdk34 &&
    existsSync(join(emnapiLibDir, EMNAPI_WASI_SDK_34_LINK_DIR))
      ? EMNAPI_WASI_SDK_34_LINK_DIR
      : wasiTarget
  return { linkDirName, wasiSdkMajor, needsWasiSdk34 }
}

export function createWasiCompilerFlags(
  wasiSdkPath: string,
  wasiTarget: string,
  hasThreads: boolean,
  shellEscapedFlags = true,
) {
  const compileArguments = [
    `--target=${wasiTarget}`,
    `--sysroot=${join(wasiSdkPath, 'share', 'wasi-sysroot')}`,
    ...(hasThreads ? ['-pthread'] : []),
    '-mllvm',
    '-wasm-enable-sjlj',
  ]
  const linkerArguments = [
    `-fuse-ld=${join(wasiSdkPath, 'bin', 'wasm-ld')}`,
    `--target=${wasiTarget}`,
  ]
  return {
    compileFlags: joinCompilerArguments(compileArguments, shellEscapedFlags),
    linkerFlags: joinCompilerArguments(linkerArguments, shellEscapedFlags),
  }
}

export function createArtifactDestinationName(
  binaryName: string,
  target: Target,
  sourceName: string,
  platform: boolean,
) {
  let destinationName = binaryName
  if (
    platform ||
    target.platform === 'wasi' ||
    target.platform === 'emscripten'
  ) {
    destinationName += `.${target.platformArchABI}`
  }
  return `${destinationName}.${sourceName.endsWith('.wasm') ? 'wasm' : 'node'}`
}

function joinCompilerArguments(
  arguments_: string[],
  shellEscapedFlags: boolean,
) {
  if (!shellEscapedFlags) {
    const argumentWithWhitespace = arguments_.find((argument) =>
      /\s/.test(argument),
    )
    if (argumentWithWhitespace) {
      throw new Error(
        `CC_SHELL_ESCAPED_FLAGS disables shell parsing, so the WASI SDK argument cannot contain whitespace: ${argumentWithWhitespace}`,
      )
    }
    return arguments_.join(' ')
  }
  return arguments_
    .map((argument) => `'${argument.replaceAll("'", "'\\''")}'`)
    .join(' ')
}

function envBoolean(value: string | undefined) {
  return (
    value !== undefined &&
    value !== '' &&
    value !== '0' &&
    value !== 'false' &&
    value !== 'no'
  )
}

function createWasiArtifactMetadata(
  rootEntry: string | null,
  binaryName: string,
  exports: string[],
) {
  return `${WASI_ARTIFACT_METADATA_PREFIX}${JSON.stringify({
    version: 2,
    rootEntry,
    exports,
    managedRootEntries: [
      'browser.js',
      ...(rootEntry ? [rootEntry] : []),
      `${binaryName}.wasm`,
      `${binaryName}.debug.wasm`,
    ],
  })}\n`
}

function parseExistingWasiArtifactMetadata(content: string) {
  try {
    return parseWasiArtifactMetadata(content)
  } catch {
    return undefined
  }
}

function resolveManagedOutputPath(
  outputDir: string,
  entry: string,
  description: string,
) {
  if (!entry || isAbsolute(entry)) {
    throw new Error(
      `${description} must be a non-empty relative path: ${entry}`,
    )
  }
  const outputRoot = resolve(outputDir)
  const path = resolve(outputRoot, entry)
  const relativePath = relative(outputRoot, path)
  if (
    relativePath === '' ||
    relativePath === '..' ||
    relativePath.startsWith(`..${sep}`) ||
    isAbsolute(relativePath)
  ) {
    throw new Error(`${description} escapes its output directory: ${entry}`)
  }
  return path
}

export function selectWasiBrowserTarget(
  buildTarget: Target,
  configuredTargets: Target[],
  emittedTargets: Target[],
) {
  if (buildTarget.platform === 'wasi') {
    return buildTarget
  }
  const configuredWasiTargets = configuredTargets.filter(
    (target) => target.platform === 'wasi',
  )
  return (
    configuredWasiTargets.find((target) => !wasiTargetHasThreads(target)) ??
    configuredWasiTargets[0] ??
    emittedTargets.find((target) => !wasiTargetHasThreads(target)) ??
    emittedTargets[0]
  )
}

export function createWasiBrowserEntry(
  packageName: string,
  platformArchABI: string,
  idents: string[],
) {
  const packageSpecifier = `${packageName}-${platformArchABI}`
  return (
    `export * from '${packageSpecifier}'\n` +
    (idents.length === 0
      ? `export { default } from '${packageSpecifier}'\n`
      : '')
  )
}

export function createWasiDeferredBindingTypeDef(
  bindingModuleSpecifier: string,
  hasTypeDef: boolean,
  platformArchABI?: string,
) {
  const typeDef = createWasiDeferredBrowserBindingTypeDef(
    bindingModuleSpecifier,
    platformArchABI,
  )
  if (hasTypeDef) {
    return typeDef
  }

  const rootBindingType = `typeof import('${bindingModuleSpecifier}')`
  if (!typeDef.includes(rootBindingType)) {
    throw new Error(
      'The deferred WASI type definition no longer contains its root binding type',
    )
  }

  return typeDef.replace(rootBindingType, 'Record<string, unknown>')
}

/** memory32 tops out at 4 GiB, which is also `--max-memory` in `crates/build/src/wasi.rs`. */
const WASM32_MAX_MEMORY_PAGES = 65536
const WASM32_PAGE_BYTES = 65536
const WASM32_MAX_MEMORY_BYTES = WASM32_MAX_MEMORY_PAGES * WASM32_PAGE_BYTES
const WASM_STACK_ALIGNMENT = 16

function validateWasmMemoryPages(
  value: number | undefined,
  key: string,
): number | undefined {
  if (value === undefined) {
    return undefined
  }
  if (
    !Number.isInteger(value) ||
    value < 1 ||
    value > WASM32_MAX_MEMORY_PAGES
  ) {
    throw new Error(
      `${key} must be an integer between 1 and ${WASM32_MAX_MEMORY_PAGES} pages; received ${value}`,
    )
  }
  return value
}

function validateWasmStackSizeBytes(value: number, key: string): number {
  if (
    !Number.isInteger(value) ||
    value < WASM_STACK_ALIGNMENT ||
    value >= WASM32_MAX_MEMORY_BYTES ||
    value % WASM_STACK_ALIGNMENT !== 0
  ) {
    throw new Error(
      `${key} must be a positive ${WASM_STACK_ALIGNMENT}-byte-aligned integer below ${WASM32_MAX_MEMORY_BYTES} bytes; received ${value}`,
    )
  }
  return value
}

export type WasiStackSizeSource =
  | 'napi.wasm.stackSizeBytes'
  | 'NAPI_WASI_STACK_SIZE'

export interface ResolvedWasmStackSize {
  stackSizeBytes?: number
  source?: WasiStackSizeSource
}

export interface ResolvedWasmMemory {
  /** `undefined` keeps each template's own default (4000, or 1024 for `./workerd`). */
  initialMemory?: number
  /** `undefined` keeps the template default (65536). */
  maximumMemory?: number
}

/**
 * Resolve the `WebAssembly.Memory` descriptor the generated loaders embed, for
 * one WASI flavor.
 *
 * The threaded loaders share one `shared: true` memory with every wasi-threads
 * worker, so it is sized for the whole pool. The threadless loaders have a
 * single thread and a plain growable `ArrayBuffer`, so they only need to clear
 * the module's link-time floor (`-zstack-size` plus static data) and grow on
 * demand. `napi.wasm.threadlessInitialMemory` sizes the threadless loaders
 * without shrinking the threaded one; unset, it falls back to
 * `napi.wasm.initialMemory` and nothing changes.
 */
export function resolveWasmMemory(
  wasm: NapiConfig['wasm'],
  hasThreads: boolean,
): ResolvedWasmMemory {
  const initialMemory = validateWasmMemoryPages(
    wasm?.initialMemory,
    'napi.wasm.initialMemory',
  )
  const threadlessInitialMemory = validateWasmMemoryPages(
    wasm?.threadlessInitialMemory,
    'napi.wasm.threadlessInitialMemory',
  )
  const maximumMemory = validateWasmMemoryPages(
    wasm?.maximumMemory,
    'napi.wasm.maximumMemory',
  )
  const ceiling = maximumMemory ?? WASM32_MAX_MEMORY_PAGES
  for (const [key, value] of [
    ['napi.wasm.initialMemory', initialMemory],
    ['napi.wasm.threadlessInitialMemory', threadlessInitialMemory],
  ] as const) {
    if (value !== undefined && value > ceiling) {
      throw new Error(
        `${key} (${value} pages) must not exceed napi.wasm.maximumMemory (${ceiling} pages)`,
      )
    }
  }
  return {
    // The deferred `./workerd` loader is only emitted for threadless flavors
    // (see `writeWasiBindingForTarget`), so it receives this same value.
    initialMemory: hasThreads
      ? initialMemory
      : (threadlessInitialMemory ?? initialMemory),
    maximumMemory,
  }
}

/**
 * The `-sINITIAL_MEMORY` and `-sMAXIMUM_MEMORY` bytes of an Emscripten build.
 * It runs on one thread with a growable memory, like the threadless WASI
 * loaders, so `napi.wasm.threadlessInitialMemory` comes before
 * `napi.wasm.initialMemory`, which is sized for the threaded pool.
 */
export function resolveEmscriptenMemoryBytes(
  wasm: NapiConfig['wasm'],
): ResolvedWasmMemory {
  const { initialMemory, maximumMemory } = resolveWasmMemory(wasm, false)
  return {
    initialMemory:
      initialMemory === undefined
        ? undefined
        : initialMemory * WASM32_PAGE_BYTES,
    maximumMemory:
      maximumMemory === undefined
        ? undefined
        : maximumMemory * WASM32_PAGE_BYTES,
  }
}

export function resolveWasmStackSize(
  wasm: NapiConfig['wasm'],
  hasThreads: boolean,
  envStackSize?: string,
): ResolvedWasmStackSize {
  const configStackSize =
    wasm?.stackSizeBytes !== undefined
      ? validateWasmStackSizeBytes(
          wasm.stackSizeBytes,
          'napi.wasm.stackSizeBytes',
        )
      : undefined

  let parsedEnv: number | undefined
  if (envStackSize !== undefined && envStackSize !== '') {
    if (!/^\d+$/.test(envStackSize)) {
      throw new Error(
        `NAPI_WASI_STACK_SIZE must be a positive ${WASM_STACK_ALIGNMENT}-byte-aligned integer below ${WASM32_MAX_MEMORY_BYTES} bytes; received ${JSON.stringify(envStackSize)}`,
      )
    }
    parsedEnv = validateWasmStackSizeBytes(
      Number(envStackSize),
      'NAPI_WASI_STACK_SIZE',
    )
  }

  const stackSizeBytes = parsedEnv ?? configStackSize
  const source: WasiStackSizeSource | undefined =
    parsedEnv !== undefined
      ? 'NAPI_WASI_STACK_SIZE'
      : configStackSize !== undefined
        ? 'napi.wasm.stackSizeBytes'
        : undefined

  const { initialMemory, maximumMemory } = resolveWasmMemory(wasm, hasThreads)

  if (stackSizeBytes !== undefined && source !== undefined) {
    const maxPages = maximumMemory ?? WASM32_MAX_MEMORY_PAGES
    if (stackSizeBytes >= maxPages * WASM32_PAGE_BYTES) {
      throw new Error(
        `${source} (${stackSizeBytes} bytes) must be smaller than napi.wasm.maximumMemory (${maxPages} pages = ${maxPages * WASM32_PAGE_BYTES} bytes)`,
      )
    }

    const minStackPages = Math.ceil(stackSizeBytes / WASM32_PAGE_BYTES)
    if (source === 'napi.wasm.stackSizeBytes') {
      for (const [initialKey, initialPages] of [
        ['napi.wasm.initialMemory', wasm?.initialMemory],
        ['napi.wasm.threadlessInitialMemory', wasm?.threadlessInitialMemory],
      ] as const) {
        if (initialPages !== undefined && minStackPages > initialPages) {
          throw new Error(
            `${initialKey} (${initialPages} pages = ${initialPages * WASM32_PAGE_BYTES} bytes) is smaller than ${source} (${stackSizeBytes} bytes, requires at least ${minStackPages} pages)`,
          )
        }
      }
    } else if (initialMemory !== undefined && minStackPages > initialMemory) {
      const initialKey =
        hasThreads || wasm?.threadlessInitialMemory === undefined
          ? 'napi.wasm.initialMemory'
          : 'napi.wasm.threadlessInitialMemory'
      throw new Error(
        `${initialKey} (${initialMemory} pages = ${initialMemory * WASM32_PAGE_BYTES} bytes) is smaller than ${source} (${stackSizeBytes} bytes, requires at least ${minStackPages} pages)`,
      )
    }
  }

  return {
    stackSizeBytes,
    source,
  }
}

/**
 * Normalize a rendered `.d.ts` header. The generated body is concatenated
 * straight onto it, so it always ends with a blank line — and an empty header
 * stays empty, so a file with no header keeps no leading whitespace.
 */
function finalizeTypeDefHeader(header: string) {
  let normalized = header
  if (normalized && !normalized.endsWith('\n')) {
    normalized += '\n'
  }
  if (normalized && !normalized.endsWith('\n\n')) {
    normalized += '\n'
  }
  return normalized
}

/**
 * Whether a build's declaration file should declare `__napiBindingTarget`.
 *
 * The export exists only on a generated loader, so the declaration has to
 * follow the loaders a build actually writes. This mirrors both writers:
 *
 * - {@link writeJsBinding} writes the root loader for `--platform` without
 *   `--no-js-binding` (`rootLoaderCandidate`), and then only when the build has
 *   runtime exports or a WASI flavor to fall back to.
 * - `Builder.writeEmscriptenBinding` writes the loaders of an Emscripten build,
 *   and `Builder.writeWasiBinding` writes a flavor's loader set when that
 *   flavor is the build target, or when an earlier build of it left metadata on
 *   disk (`emitsWasmLoader`). A merely configured flavor is skipped, and a build
 *   that skips every flavor emits no loader to carry the export.
 *
 * The export list is only known once typegen has run, and typegen writes the
 * declaration file itself, so the decision comes back as a predicate over that
 * list instead of a flag taken up front.
 *
 * It gates the *reservation* of the name too — `Builder.generateTypeDef` calls
 * {@link assertBindingTargetIdentFree} only when this answers `true`. Declaring
 * the name and forbidding an addon from exporting it are the same question, and
 * a build that emits no loader asks neither.
 */
export function bindingTargetDeclarationPredicate(input: {
  rootLoaderCandidate: boolean
  hasWasiFallback: boolean
  emitsWasmLoader: boolean
}): (exports: readonly string[]) => boolean {
  return (exports) =>
    input.emitsWasmLoader ||
    (input.rootLoaderCandidate && (input.hasWasiFallback || exports.length > 0))
}

/**
 * The `.d.cts` content for a WASI flavor loader, derived from the root
 * declaration this build wrote.
 *
 * An ESM source (`*.d.mts`, or `*.d.ts` in a `"type": "module"` package) is
 * re-declared verbatim when nothing in it changes meaning under CommonJS
 * interpretation — which is everything a generated typedef and most
 * `--dts-header`s contain. {@link commonJsDeclarationBarrier} names the
 * constructs that still refuse, and why.
 */
export function prepareWasiBindingTypeDef(
  source: string,
  sourcePath: string,
  destinationPath: string,
  hasThreads: boolean,
  packageType?: 'module' | 'commonjs',
) {
  if (
    sourcePath.endsWith('.mts') ||
    (sourcePath.endsWith('.ts') && packageType === 'module')
  ) {
    const barrier = commonJsDeclarationBarrier(source)
    if (barrier !== undefined) {
      throw new Error(
        `Cannot emit the CommonJS WASI declaration ${destinationPath} from the ESM declaration ${sourcePath}: ${barrier} cannot be re-declared in a CommonJS declaration. Use a .d.cts --dts path for WASI builds from ESM sources.`,
      )
    }
  }
  const targetSource = hasThreads
    ? source
    : rewriteUnboundNodeGlobalTypeQueries(
        removeNodeStreamWebTypeImports(source),
      )
  return rebaseDeclarationSpecifiers(targetSource, sourcePath, destinationPath)
}

/**
 * Make a declaration file declare the `__napiBindingTarget` its loader exports.
 *
 * `platformArchABI` names the WASI flavor the file types, and the declaration
 * is then that flavor's exact literal; without it the file is the root entry's
 * and keeps the full union, which only the root entry can reach.
 *
 * Two kinds of file arrive here. A WASI declaration derived fresh from the root
 * `index.d.ts` inherits that union and has to be narrowed. A declaration kept
 * from an earlier build — a build that does not target WASI regenerates every
 * declared flavor's loader from the metadata that flavor's own build left
 * behind, and reuses its declaration file verbatim — may predate the export
 * entirely, or carry a union an earlier version of this branch wrote.
 *
 * Either may also carry a declaration nobody here wrote, because a project's
 * own `--dts-header` may declare the export to work around loaders that predate
 * it. So ownership, not mere presence, decides what happens.
 *
 * Three cases, decided in this order:
 *
 * - The declaration the rendered `.d.ts` header owns. `renderedHeader` is that
 *   header as this build rendered it; if it declares the export, the project's
 *   own declaration wins: nothing is appended, and it is never rewritten.
 *   Declaring it a second time would be a TS2451 redeclaration.
 *
 *   The header is matched by the text of its declaration against the first
 *   declaration in the file, not by a prefix of the file. A WASI declaration is
 *   derived through {@link prepareWasiBindingTypeDef}, which rewrites relative
 *   import specifiers and, for the threadless flavor, drops `node:stream/web`
 *   imports — a header carrying either stops being a literal prefix of the file
 *   derived from it, while the declaration statement itself comes through
 *   untouched and stays the first one, because those rewrites never reorder
 *   statements. On the preserved path the header in hand is this build's, not
 *   the one the kept file was written with, and a kept declaration that reads
 *   differently is correctly not the header's.
 * - A declaration the header does not own, alone in its statement, whose type
 *   is built only out of the literals this CLI writes
 *   ({@link isGeneratedBindingTargetType}), is one of ours. Stale — an older
 *   union, or the other flavor's literal — it is replaced in place, comment
 *   and all, so a file kept from an earlier build ends up saying what the
 *   loader written beside it now reports.
 * - Any other export of the name is someone else's and is preserved, with
 *   nothing appended beside it. A looser match would rewrite a declaration a
 *   `--dts-header` contributed. That covers a statement declaring more names
 *   than this one — the block a refresh replaces spans them too, and this CLI
 *   writes the declaration alone — and it covers every other way a header can
 *   claim the name: as a `function`, `class`, `enum` or instantiated
 *   `namespace`, through an `export { target as __napiBindingTarget }` or
 *   `export * as __napiBindingTarget from '…'` clause, or through
 *   `export import __napiBindingTarget = …`. None of those leaves a
 *   declaration here to rewrite, and an export added beside any of them is a
 *   TypeScript error (TS2300, TS2323, TS2440 or TS2567 by form).
 *
 *   A header that exports the name in type space only — a `type`, an
 *   `interface`, a namespace that declares no value — claims nothing: the
 *   declaration merges with it, and withholding it would cost a consumer the
 *   value the loader really exports — see {@link scanExportedName}.
 *
 * A declaration file that exports by assignment (`export = binding`, what a
 * build without `napi-derive`'s `type-def` feature emits) cannot carry a named
 * export declaration, so it is left alone; its exports are untyped anyway.
 * That, too, is read off the parse — a block comment documenting the CommonJS
 * form is not an export assignment.
 */
export function ensureBindingTargetDeclaration(
  typeDef: string,
  platformArchABI?: string,
  renderedHeader?: string,
) {
  const { exportsByAssignment, ownsName, declarations } =
    bindingTargetExports(typeDef)
  if (exportsByAssignment) {
    return typeDef
  }
  const declaration = platformArchABI
    ? createBindingTargetFlavorDeclaration(platformArchABI)
    : BINDING_TARGET_TYPE_DECLARATION
  if (!ownsName) {
    const separator = typeDef.length === 0 || typeDef.endsWith('\n') ? '' : '\n'
    return `${typeDef}${separator}${declaration}`
  }
  // Compared declarator by declarator rather than statement by statement: one
  // statement may declare more names, and rebasing a relative inline import in
  // a sibling's type rewrites the statement without touching this declarator.
  const headerDeclarator = renderedHeader
    ? bindingTargetExports(renderedHeader).declarations.map((found) =>
        renderedHeader.slice(found.declaratorStart, found.declaratorEnd),
      )[0]
    : undefined
  const headerOwnsFirst =
    headerDeclarator !== undefined &&
    declarations.length > 0 &&
    typeDef.slice(
      declarations[0].declaratorStart,
      declarations[0].declaratorEnd,
    ) === headerDeclarator
  for (const [index, found] of declarations.entries()) {
    if (headerOwnsFirst && index === 0) {
      continue
    }
    if (
      // A statement that declares more than this one name belongs to whoever
      // wrote it whatever its type says: the block a refresh replaces covers
      // those names too, and this CLI has never written one, so a declaration
      // with siblings is not a declaration of ours to refresh.
      found.declaratorCount > 1 ||
      found.type === undefined ||
      !isGeneratedBindingTargetType(found.type)
    ) {
      continue
    }
    // Replacing the block instead of appending: a file that carries a union,
    // or the other flavor's literal, has to be narrowed to the flavor it
    // types rather than gaining a second, conflicting declaration. The span
    // covers the doc comment above the statement, so the comment is swapped
    // with it rather than stranded — and the statement's own `;`, which has to
    // come back, or a statement that followed on the same line runs into the
    // replacement (TS1005).
    const terminator =
      typeDef.slice(found.end - 1, found.end) === ';' ? ';' : ''
    return (
      typeDef.slice(0, found.start) +
      declaration.trim() +
      terminator +
      typeDef.slice(found.end)
    )
  }
  return typeDef
}

export function collectStaleWasiBuildOutputNames(
  binaryName: string,
  buildTarget: Target,
  configuredTargets: Target[],
) {
  const staleNames = new Set<string>()
  const retainedFlavors = new Set(
    [
      ...configuredTargets.filter((target) => target.platform === 'wasi'),
      buildTarget,
    ].map((target) => target.platformArchABI),
  )
  for (const flavor of MANAGED_WASI_FLAVORS) {
    const regenerated = flavor.platformArchABI === buildTarget.platformArchABI
    if (!regenerated && retainedFlavors.has(flavor.platformArchABI)) {
      continue
    }
    for (const suffix of [
      `${flavor.loaderSuffix}.cjs`,
      `${flavor.loaderSuffix}.d.cts`,
      `${flavor.loaderSuffix}-browser.js`,
      `${flavor.loaderSuffix}-deferred.js`,
      `${flavor.loaderSuffix}-deferred.d.ts`,
      ...(!regenerated
        ? [
            `${flavor.platformArchABI}.wasm`,
            `${flavor.platformArchABI}.debug.wasm`,
          ]
        : []),
    ]) {
      staleNames.add(`${binaryName}.${suffix}`)
    }
  }
  const regeneratesWorkers = wasiTargetHasThreads(buildTarget)
  const retainsThreadedFlavor = MANAGED_WASI_FLAVORS.some(
    (flavor) =>
      flavor.hasThreads && retainedFlavors.has(flavor.platformArchABI),
  )
  if (regeneratesWorkers || !retainsThreadedFlavor) {
    staleNames.add('wasi-worker.mjs')
    staleNames.add('wasi-worker-browser.mjs')
  }
  return staleNames
}

/**
 * Whether a custom section only carries debug info: DWARF or the `name`
 * section. The released WASI module drops both; see `copyArtifact`.
 */
export function isWasmDebugSection(sectionName: string) {
  return sectionName === 'name' || sectionName.startsWith('.debug_')
}

export function removeWasmCustomSection(
  binary: Uint8Array,
  sectionName: string | ((name: string) => boolean),
): Uint8Array {
  const matches =
    typeof sectionName === 'string'
      ? (name: string) => name === sectionName
      : sectionName
  if (
    binary.length < 8 ||
    binary[0] !== 0x00 ||
    binary[1] !== 0x61 ||
    binary[2] !== 0x73 ||
    binary[3] !== 0x6d
  ) {
    throw new Error('Invalid WebAssembly module header')
  }

  const retainedChunks: Uint8Array[] = []
  let retainedStart = 0
  let offset = 8
  let removed = false

  while (offset < binary.length) {
    const sectionStart = offset
    const sectionId = binary[offset++]
    const sectionSize = readWasmU32(binary, offset)
    const payloadStart = sectionSize.nextOffset
    const sectionEnd = payloadStart + sectionSize.value
    if (sectionEnd > binary.length) {
      throw new Error('Invalid WebAssembly section size')
    }

    let shouldRemove = false
    if (sectionId === 0) {
      const nameSize = readWasmU32(binary, payloadStart)
      const nameEnd = nameSize.nextOffset + nameSize.value
      if (nameEnd > sectionEnd) {
        throw new Error('Invalid WebAssembly custom section name')
      }
      shouldRemove = matches(
        Buffer.from(binary.subarray(nameSize.nextOffset, nameEnd)).toString(
          'utf8',
        ),
      )
    }

    if (shouldRemove) {
      retainedChunks.push(binary.subarray(retainedStart, sectionStart))
      retainedStart = sectionEnd
      removed = true
    }
    offset = sectionEnd
  }

  if (!removed) {
    return binary
  }
  retainedChunks.push(binary.subarray(retainedStart))
  const outputLength = retainedChunks.reduce(
    (length, chunk) => length + chunk.length,
    0,
  )
  const output = new Uint8Array(outputLength)
  let outputOffset = 0
  for (const chunk of retainedChunks) {
    output.set(chunk, outputOffset)
    outputOffset += chunk.length
  }
  return output
}

function readWasmU32(binary: Uint8Array, start: number) {
  let value = 0
  let shift = 0
  let offset = start
  while (offset < binary.length && shift <= 28) {
    const byte = binary[offset++]
    value += (byte & 0x7f) * 2 ** shift
    if ((byte & 0x80) === 0) {
      return { value, nextOffset: offset }
    }
    shift += 7
  }
  throw new Error('Invalid WebAssembly unsigned LEB128 value')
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

/** Build the configured NAPI-RS crate and generate its output artifacts. */
export async function buildProject(rawOptions: BuildOptions) {
  debug('napi build command receive options: %O', rawOptions)

  const options: ParsedBuildOptions = {
    dtsCache: true,
    ohosSign: true,
    ...rawOptions,
    format: resolveBuildFormat(rawOptions),
    cwd: rawOptions.cwd ?? process.cwd(),
  }

  // Reject invalid cross-compilation flag combinations before anything with
  // a side effect runs (`cargo metadata`, cargo binary auto-installs,
  // toolchain downloads, ...), so the user always gets the validation error
  // rather than an unrelated failure from those steps.
  validateCrossCompileFlags(options)
  let requestedTarget: Target | undefined
  if (options.useNapiCross) {
    // Check the host constraint before resolving the target: without an
    // explicit `--target` (or `CARGO_BUILD_TARGET`) the target resolution
    // spawns `rustc -vV`, and on an unsupported host without Rust on the
    // `PATH` that spawn failure would mask the actual validation error.
    validateNapiCrossHost()
    requestedTarget = resolveTarget(options.target)
    validateNapiCrossSupport(requestedTarget.triple)
  }

  const resolvePath = (...paths: string[]) => resolve(options.cwd, ...paths)

  const manifestPath = resolvePath(options.manifestPath ?? 'Cargo.toml')
  if (!existsSync(manifestPath)) {
    throw new Error(`No crate found in manifest: ${manifestPath}`)
  }
  requestedTarget ??= resolveTarget(options.target)
  // `parseTriple` canonicalizes legacy spellings (e.g. `wasm32-wasi` ->
  // `wasm32-wasip1-threads`) the same way the build's own target resolution
  // does. `--cross-compile` routes non-Windows targets through
  // `cargo zigbuild`, which hands Cargo only the part before the first dot of
  // `--target`; filter the resolve for that same spelling. Every other build
  // mode gives Cargo the requested target verbatim.
  const cargoTriple =
    options.crossCompile && requestedTarget.platform !== 'win32'
      ? cargoTargetTriple(requestedTarget.triple)
      : requestedTarget.triple
  const metadata = await parseMetadata(manifestPath, {
    cwd: options.cwd,
    featurePackage: options.package,
    features: options.features,
    allFeatures: options.allFeatures,
    noDefaultFeatures: options.noDefaultFeatures,
    cargoOptions: options.cargoOptions,
    filterPlatform: cargoTriple,
  })

  const crate = metadata.packages.find((p) => {
    // package with given name
    if (options.package) {
      return p.name === options.package
    } else {
      return p.manifest_path === manifestPath
    }
  })

  if (!crate) {
    throw new Error(
      'Unable to find crate to build. It seems you are trying to build a crate in a workspace, try using `--package` option to specify the package to build.',
    )
  }
  const config = await readNapiConfig(
    resolvePath(options.packageJsonPath ?? 'package.json'),
    options.configPath ? resolvePath(options.configPath) : undefined,
  )

  const builder = new Builder(metadata, crate, config, options, requestedTarget)

  return builder.build()
}

/**
 * Resolve the target triple the build will run against, following the same
 * precedence the build itself uses: the explicit `--target` option, then the
 * `CARGO_BUILD_TARGET` environment variable, then the host default target.
 */
function resolveTarget(targetOption?: string): Target {
  return targetOption
    ? parseTriple(targetOption)
    : process.env.CARGO_BUILD_TARGET
      ? parseTriple(process.env.CARGO_BUILD_TARGET)
      : getSystemDefaultTarget()
}

const WATCH_BUILD_FINISHED_RE = /Finished\s(`dev`|`release`)/

export function createWatchStderrWriter(
  target: NodeJS.WritableStream = process.stderr,
): {
  write: (chunk: string) => void
  dispose: () => void
} {
  let disconnected = false
  let disposed = false
  let pendingWrites = 0

  const detachIfDone = () => {
    if (disposed && pendingWrites === 0) {
      target.off('error', onError)
    }
  }

  const onError = (error: NodeJS.ErrnoException) => {
    if (error.code === 'EPIPE' || error.code === 'ERR_STREAM_DESTROYED') {
      disconnected = true
      return
    }
    if (target.listenerCount('error') === 1) {
      throw error
    }
  }
  target.on('error', onError)

  return {
    write(chunk: string) {
      if (disconnected || target.destroyed || !target.writable) {
        return
      }
      pendingWrites += 1
      try {
        target.write(chunk, (error) => {
          if (error) {
            onError(error as NodeJS.ErrnoException)
          }
          pendingWrites -= 1
          // Defer detach past the nextTick queue so any async `error` event
          // queued by `Writable` after the write callback is still handled.
          setImmediate(detachIfDone).unref()
        })
      } catch (error) {
        pendingWrites -= 1
        onError(error as NodeJS.ErrnoException)
        setImmediate(detachIfDone).unref()
      }
    },
    dispose() {
      disposed = true
      setImmediate(detachIfDone).unref()
    },
  }
}

export function attachWatchStderr(
  stderr: NodeJS.ReadableStream,
  onOutput: (chunk: string) => void,
  onBuildFinished: () => void,
): void {
  stderr.setEncoding('utf8')
  let pendingLine = ''

  const checkLine = (line: string) => {
    if (WATCH_BUILD_FINISHED_RE.test(line)) {
      onBuildFinished()
    }
  }

  stderr.on('data', (chunk: string) => {
    onOutput(chunk)
    pendingLine += chunk
    const lines = pendingLine.split(/\r?\n/)
    pendingLine = lines.pop() ?? ''
    for (const line of lines) {
      checkLine(line)
    }
  })

  stderr.on('end', () => {
    if (pendingLine.length > 0) {
      const trailing = pendingLine
      pendingLine = ''
      checkLine(trailing)
    }
  })
}

/**
 * Validate the combination of the cross-compilation related flags.
 *
 * `--use-cross`, `--use-napi-cross` and `--cross-compile` (`-x`) are three
 * mutually exclusive cross-compilation mechanisms; combining any two of them
 * leaves both active at once and produces broken builds, so it is rejected
 * upfront before any side effect (like auto-installing cargo binaries or
 * downloading toolchains) happens.
 *
 * `--cross-compile` with a `windows-gnu` target is rejected as well: on a
 * non-Windows host it routes the build to `cargo xwin build`, but
 * `cargo-xwin` only sets up MSVC toolchains — for `windows-gnu` targets it
 * silently does nothing and the build dies much later with a cryptic
 * ``error: linker `x86_64-w64-mingw32-gcc` not found`` that never mentions
 * `cargo-xwin`. Only an explicitly requested target (`--target` or
 * `CARGO_BUILD_TARGET`) is inspected, so this validation never has to spawn
 * `rustc -vV`; a non-Windows host's default target can never be
 * `windows-gnu` anyway.
 *
 * Two other spellings are rejected outright: `*.json` custom target specs,
 * which neither `cargo zigbuild` nor `cargo xwin` can consume, and
 * libc/ABI-versioned Windows targets, which never reach `cargo zigbuild`
 * (the only `-x` route that splits the suffix off `--target`) and so hit
 * Cargo verbatim.
 */
export function validateCrossCompileFlags(
  options: {
    useCross?: boolean
    crossCompile?: boolean
    useNapiCross?: boolean
    watch?: boolean
    target?: string
  },
  hostPlatform: string = process.platform,
): void {
  const enabledCrossFlags = [
    options.useCross ? '`--use-cross`' : null,
    options.useNapiCross ? '`--use-napi-cross`' : null,
    options.crossCompile ? '`--cross-compile` (`-x`)' : null,
  ].filter((flag): flag is string => flag !== null)

  if (enabledCrossFlags.length > 1) {
    throw new Error(
      `${enabledCrossFlags.join(' and ')} cannot be used together. Please pick exactly one cross-compilation mechanism: \`--use-cross\`, \`--use-napi-cross\`, or \`--cross-compile\` (\`-x\`).`,
    )
  }

  if (options.watch && options.useCross) {
    throw new Error(
      '`--watch` cannot be used with `--use-cross`. `cargo watch` only supports the plain `cargo build` flow, please drop one of the two flags.',
    )
  }

  if (options.watch && options.crossCompile) {
    throw new Error(
      '`--watch` cannot be used with `--cross-compile` (`-x`). `cargo watch` only supports the plain `cargo build` flow, please drop one of the two flags.',
    )
  }

  if (options.crossCompile) {
    const explicitTarget = options.target ?? process.env.CARGO_BUILD_TARGET
    if (explicitTarget) {
      // `cargo zigbuild` and `cargo xwin` cannot consume a custom target
      // spec file; only a plain `cargo build` can.
      if (explicitTarget.endsWith('.json')) {
        throw new Error(
          `\`--cross-compile\` (\`-x\`) does not support custom target spec files (${explicitTarget}). Drop \`-x\` and build with plain \`cargo build\`, which accepts \`--target <spec>.json\` natively.`,
        )
      }
      const target = parseTriple(explicitTarget)
      // Only `cargo zigbuild` splits a versioned `--target` at the first
      // dot. Win32 targets are never routed there: a non-Windows host runs
      // `cargo xwin build` and a Windows host falls back to plain
      // `cargo build`, and both forward the spelling to Cargo verbatim.
      if (target.platform === 'win32' && explicitTarget.includes('.')) {
        throw new Error(
          `\`--cross-compile\` (\`-x\`) does not support the versioned target ${explicitTarget}: Windows targets do not go through \`cargo zigbuild\`, so the suffix reaches Cargo verbatim and Cargo rejects it. Drop the suffix and use ${cargoTargetTriple(explicitTarget)} instead.`,
        )
      }
      // On a Windows host `--cross-compile` never picks `cargo-xwin` (it
      // falls back to a plain `cargo build`), so windows-gnu targets are
      // only broken on non-Windows hosts.
      if (
        hostPlatform !== 'win32' &&
        target.platform === 'win32' &&
        target.abi?.startsWith('gnu')
      ) {
        const msvcTriple = explicitTarget.replace(/gnu(llvm)?$/, 'msvc')
        // `*-windows-gnu` links with a mingw-w64 GCC toolchain, while
        // `*-windows-gnullvm` needs an LLVM toolchain (llvm-mingw): `rustc`
        // has no default working linker for it without one on the `PATH`.
        const toolchainHint =
          target.abi === 'gnullvm'
            ? `an llvm-mingw (LLVM/Clang) toolchain on the \`PATH\` (\`rustc\` has no default working linker for ${explicitTarget} without one; \`napi-build\` additionally needs \`libnode.dll\` via the \`LIBNODE_PATH\` environment variable)`
            : `a mingw-w64 toolchain (\`rustc\` uses the \`${explicitTarget.split('-')[0]}-w64-mingw32-gcc\` linker; \`napi-build\` additionally needs \`libnode.dll\` via the \`LIBNODE_PATH\` environment variable)`
        throw new Error(
          `\`--cross-compile\` (\`-x\`) does not support the target ${explicitTarget}: \`cargo-xwin\` only handles MSVC targets and the build would fail at link time. Drop \`-x\` and build with ${toolchainHint}, or target ${msvcTriple} instead.`,
        )
      }
    }
  }
}

/**
 * Validate that the current host can run the `@napi-rs/cross-toolchain`
 * pre-built toolchains at all: they only run on Linux x64 and Linux arm64
 * hosts. This check is separate from (and must run before) the per-target
 * validation, because resolving the target may need to spawn `rustc`.
 */
function validateNapiCrossHost(
  hostPlatform: string = process.platform,
  hostArch: string = process.arch,
): asserts hostArch is 'x64' | 'arm64' {
  if (
    hostPlatform !== 'linux' ||
    (hostArch !== 'x64' && hostArch !== 'arm64')
  ) {
    throw new Error(
      `\`--use-napi-cross\` requires a Linux x64 or Linux arm64 host, but the current host is ${hostPlatform}-${hostArch}. Please use \`--cross-compile\` (\`-x\`) or \`--use-cross\` to cross compile on this host.`,
    )
  }
}

/**
 * Validate that `--use-napi-cross` can actually handle the requested target
 * on the current host. The supported target set is read from the
 * `@napi-rs/cross-toolchain` package, and the pre-built toolchains only run
 * on Linux x64 and Linux arm64 hosts.
 */
export function validateNapiCrossSupport(
  targetTriple: string,
  hostPlatform: string = process.platform,
  hostArch: string = process.arch,
): void {
  validateNapiCrossHost(hostPlatform, hostArch)

  const toolchains: Record<
    'x64' | 'arm64',
    Record<string, string | undefined>
  > = require('@napi-rs/cross-toolchain')
  const supportedTargets = Object.keys(toolchains[hostArch])

  if (!supportedTargets.includes(targetTriple)) {
    throw new Error(
      `\`--use-napi-cross\` does not support the target ${targetTriple}. Supported targets: ${supportedTargets.join(', ')}. Please use \`--cross-compile\` (\`-x\`) or \`--use-cross\` for this target.`,
    )
  }
}

/**
 * Compute the environment variables that route a `--use-napi-cross` build
 * through the `@napi-rs/cross-toolchain` toolchain extracted at
 * `toolchainPath`.
 *
 * Follows the same rule as `Builder#setEnvIfNotExists`: a variable the user
 * already set in `env` wins and is not returned, and a present-but-empty
 * variable counts as unset (falsy semantics). The only exceptions are the
 * clang-specific `TARGET_CFLAGS`/`TARGET_CXXFLAGS` (in a host build:
 * `CFLAGS_<target>`/`CXXFLAGS_<target>`), which prepend the sysroot flags to
 * the user's value, and `PATH`, which always gets the toolchain `bin`
 * directory prepended.
 *
 * `hostTriple` is the Rust host triple (`rustc -vV`). cc-rs only reads the
 * `TARGET_`-prefixed names (`TARGET_CC`, `TARGET_CFLAGS`, ...) when HOST !=
 * TARGET; when the build targets the host's own triple it reads `HOST_CC`
 * instead (cc `target_envs`). So for a host build (`hostTriple ===
 * targetTriple`) the target-scoped names cc-rs reads in both modes
 * (`CC_<target>`, `CFLAGS_<target>`, ...) are exported as well. When
 * `hostTriple` is omitted the build is treated as a cross build.
 *
 * Exported for tests.
 */
export function napiCrossToolchainEnvs(
  toolchainPath: string,
  targetTriple: string,
  env: NodeJS.ProcessEnv = process.env,
  hostTriple?: string,
): Record<string, string> {
  const alias: Record<string, string> = {
    's390x-unknown-linux-gnu': 's390x-ibm-linux-gnu',
  }

  const envs: Record<string, string> = {}
  const setEnvIfNotExists = (name: string, value: string) => {
    if (!env[name]) {
      envs[name] = value
    }
  }

  const upperCaseTarget = targetToEnvVar(targetTriple)
  const crossTargetName = alias[targetTriple] ?? targetTriple
  setEnvIfNotExists(
    `CARGO_TARGET_${upperCaseTarget}_LINKER`,
    join(toolchainPath, 'bin', `${crossTargetName}-gcc`),
  )
  setEnvIfNotExists(
    'TARGET_SYSROOT',
    join(toolchainPath, crossTargetName, 'sysroot'),
  )
  setEnvIfNotExists(
    'TARGET_AR',
    join(toolchainPath, 'bin', `${crossTargetName}-ar`),
  )
  setEnvIfNotExists(
    'TARGET_RANLIB',
    join(toolchainPath, 'bin', `${crossTargetName}-ranlib`),
  )
  setEnvIfNotExists(
    'TARGET_READELF',
    join(toolchainPath, 'bin', `${crossTargetName}-readelf`),
  )
  setEnvIfNotExists(
    'TARGET_C_INCLUDE_PATH',
    join(toolchainPath, crossTargetName, 'sysroot', 'usr', 'include/'),
  )
  setEnvIfNotExists(
    'TARGET_CC',
    join(toolchainPath, 'bin', `${crossTargetName}-gcc`),
  )
  setEnvIfNotExists(
    'TARGET_CXX',
    join(toolchainPath, 'bin', `${crossTargetName}-g++`),
  )
  // `setEnvIfNotExists` skips `envs` when the user already set the variable
  // in their environment, so read the effective value back from `env` first
  // — with the same falsy semantics: a present-but-empty `TARGET_SYSROOT`
  // counts as unset and falls back to the downloaded sysroot (`??` would
  // keep the empty string and produce a broken `--sysroot=`).
  const targetSysroot = env.TARGET_SYSROOT || envs.TARGET_SYSROOT
  setEnvIfNotExists('BINDGEN_EXTRA_CLANG_ARGS', `--sysroot=${targetSysroot}`)

  // cc-rs parses the env value before executing it (`env_tool` in cc's
  // lib.rs): when the WHOLE value exists on the filesystem (`check_exe`)
  // it is the compiler as-is — that is how it supports spaces in paths
  // like `/opt/LLVM 18/bin/clang` — and only otherwise is the value split
  // on whitespace; then, when the first token is a known wrapper
  // (`sccache clang`) the second token is the compiler that actually runs,
  // otherwise the first token is and the rest are arguments
  // (`clang -target …`). Mirror that ordering, filesystem probe included:
  // a pure whole-value basename heuristic would misread argument forms
  // that merely END in `clang`, like `gcc --sysroot=/opt/clang`, and
  // inject clang-only flags into a gcc compile. Match on the executable
  // name so path-qualified (`/usr/bin/clang`), triple-prefixed
  // (`aarch64-linux-gnu-clang`) and versioned (`clang-18`) compilers are
  // all recognized — but not clang-family tools that are not compilers
  // (`clang-format`).
  const ccWrappers = new Set([
    'ccache',
    'distcc',
    'sccache',
    'icecc',
    'cachepot',
    'buildcache',
    'kache',
  ])
  const clangExecutableName = /(^|-)clang(\+\+)?(-\d+)?$/
  // cc-rs's `check_exe` only probes for existence (plus an `.exe` retry on
  // Windows, where this napi-cross path never runs); requiring a regular
  // file additionally keeps directories from being taken for compilers.
  const isExistingFile = (path: string): boolean => {
    try {
      return statSync(path, { throwIfNoEntry: false })?.isFile() ?? false
    } catch {
      return false
    }
  }
  const isClangCompiler = (value: string | undefined): boolean => {
    if (!value) {
      return false
    }
    const trimmed = value.trim()
    if (isExistingFile(trimmed)) {
      return clangExecutableName.test(basename(trimmed))
    }
    const [first, second] = trimmed.split(/\s+/)
    const compiler = first && ccWrappers.has(basename(first)) ? second : first
    return (
      compiler !== undefined && clangExecutableName.test(basename(compiler))
    )
  }

  // cc-rs looks a tool up in this order (cc `target_envs`):
  //   `<VAR>_<target>`, `<VAR>_<target_u>`, `<KIND>_<VAR>`, `<VAR>`
  // where `<target_u>` is the triple with `-`/`.` replaced by `_` (lowercase,
  // NOT `targetToEnvVar`'s uppercase form) and KIND is `TARGET` only when
  // HOST != TARGET; in a host build it is `HOST`, so `TARGET_CC` and
  // `TARGET_CFLAGS` are never read there. The two target-scoped names win in
  // both modes.
  //
  // cc-rs takes the first of these names that is SET, even when its value is
  // empty: `env_tool` then trims it, finds nothing and falls back to the
  // built-in default compiler (`cc`) instead of reading the next name. For
  // `*FLAGS`, cc < 1.2.15 also reads only the first name set, while
  // cc >= 1.2.15 adds up every name that is set.
  const isHostBuild = hostTriple === targetTriple
  const dashedKey = (name: string) => `${name}_${targetTriple}`
  const underscoredKey = (name: string) =>
    `${name}_${targetTriple.replace(/[-.]/g, '_')}`
  const clangFlags = `--sysroot=${targetSysroot} --gcc-toolchain=${toolchainPath}`

  if (!isHostBuild) {
    // Cross build: cc-rs reads the `TARGET_` names exported above, and napi
    // exports no target-scoped names. The clang check reads `TARGET_CC`
    // only: a compiler the user chose with `CC_<target>` gets no napi flags,
    // so a user `--sysroot` there is not overridden. cc-rs prefers
    // `TARGET_CC` over plain `CC`, so a `CC=clang` never runs here and must
    // not trigger the clang-only `--gcc-toolchain=` flag (gcc hard-errors on
    // it). The trailing `env.CC`/`env.CXX` terms are unreachable today
    // (exactly one of the first two is always truthy) but keep the check
    // correct if the toolchain default ever becomes conditional.
    if (isClangCompiler(env.TARGET_CC || envs.TARGET_CC || env.CC)) {
      const TARGET_CFLAGS = env.TARGET_CFLAGS || ''
      envs.TARGET_CFLAGS = `${clangFlags} ${TARGET_CFLAGS}`
    }
    if (isClangCompiler(env.TARGET_CXX || envs.TARGET_CXX || env.CXX)) {
      const TARGET_CXXFLAGS = env.TARGET_CXXFLAGS || ''
      envs.TARGET_CXXFLAGS = `${clangFlags} ${TARGET_CXXFLAGS}`
    }
  } else {
    // Host build: mirror the compiler/archiver into a target-scoped name,
    // unless the user already chose one there (cc-rs reads that first
    // anyway). The value is the user's `TARGET_<VAR>` if set, else the
    // toolchain tool, so `TARGET_CC=clang` keeps working. `HOST_CC` and
    // plain `CC` lose to this on purpose, matching cross builds where
    // `TARGET_CC` beats them (#2764): the same `--use-napi-cross --target T`
    // must not depend on whether the runner happens to be T.
    //
    // A set-but-empty target-scoped name counts as unset here (the same
    // rule as `setEnvIfNotExists`), but cc-rs would stop at it and run its
    // default `cc`. So napi writes into that same name to replace the empty
    // one: the dash spelling when it is set, else the underscore spelling.
    //
    // As in a cross build, only a compiler that comes from `TARGET_<VAR>`
    // (the user's or the toolchain's) gets the clang flags below; a
    // compiler the user chose with `CC_<target>` is left as it is.
    const fromTarget: Record<string, string> = {}
    for (const tool of ['CC', 'CXX', 'AR', 'RANLIB']) {
      const dashed = env[dashedKey(tool)]
      const underscored = env[underscoredKey(tool)]?.trim()
      if (dashed?.trim() || (dashed === undefined && underscored)) {
        continue
      }
      if (underscored) {
        // An empty dash spelling hides the user's underscore choice.
        envs[dashedKey(tool)] = underscored
        continue
      }
      const value = env[`TARGET_${tool}`] || envs[`TARGET_${tool}`]
      envs[dashed === undefined ? underscoredKey(tool) : dashedKey(tool)] =
        value
      fromTarget[tool] = value
    }

    // Flags go into exactly ONE name: the first of `<FLAGS>_<target>`,
    // `<FLAGS>_<target_u>` and `HOST_<FLAGS>` that the user set (even to an
    // empty value), else `<FLAGS>_<target_u>`. napi's value replaces the
    // user's value of that name with a superset. So cc < 1.2.15, which
    // reads only the first name set, still sees the user's flags, and
    // cc >= 1.2.15 sees no flag twice. Plain `CFLAGS` is never written,
    // because tools other than cc-rs read it too; on cc < 1.2.15 it is
    // hidden by napi's name, exactly as `TARGET_CFLAGS` hides it in a cross
    // build. `TARGET_<FLAGS>` is not exported: cc-rs does not read it here,
    // but the user's value is folded in so it applies as in a cross build.
    for (const [flags, compiler] of [
      ['CFLAGS', 'CC'],
      ['CXXFLAGS', 'CXX'],
    ] as const) {
      const key =
        [dashedKey(flags), underscoredKey(flags), `HOST_${flags}`].find(
          (name) => env[name] !== undefined,
        ) ?? underscoredKey(flags)
      const value = [
        isClangCompiler(fromTarget[compiler]) ? clangFlags : '',
        env[`TARGET_${flags}`] || '',
        env[key] || '',
      ]
        .map((part) => part.trim())
        .filter(Boolean)
        .join(' ')
      if (value) {
        envs[key] = value
      }
    }
  }
  envs.PATH = env.PATH
    ? `${toolchainPath}/bin:${env.PATH}`
    : `${toolchainPath}/bin`
  return envs
}

/**
 * Read the `host:` line of `$RUSTC -vV` (or `rustc -vV`), run from `cwd`
 * with `env`. Cargo is spawned the same way (`cwd: this.options.cwd`), so a
 * relative `$RUSTC` and a `rust-toolchain.toml` there resolve to the same
 * compiler Cargo takes its build-script `HOST` from.
 */
function readRustcHostTriple(cwd: string, env: NodeJS.ProcessEnv): string {
  const host = execFileSync(env.RUSTC || 'rustc', ['-vV'], { cwd, env })
    .toString('utf8')
    .split('\n')
    .find((line) => line.startsWith('host: '))
    ?.slice('host: '.length)
    .trim()
  if (!host) {
    throw new TypeError('`rustc -vV` printed no `host:` line')
  }
  return host
}

/**
 * The Rust host triple a `--use-napi-cross` build compares its target with,
 * or `undefined` when it cannot be read. Then the build is treated as a
 * cross build, which is exactly what napi exported before host builds were
 * handled, so a cross build never fails because of this probe.
 *
 * Exported for tests.
 */
export function resolveNapiCrossHostTriple(
  cwd: string,
  env: NodeJS.ProcessEnv = process.env,
  readHostTriple: (
    cwd: string,
    env: NodeJS.ProcessEnv,
  ) => string = readRustcHostTriple,
): string | undefined {
  try {
    return readHostTriple(cwd, env)
  } catch (e) {
    debug.warn(
      `Could not detect the Rust host triple (\`rustc -vV\`): ${(e as Error).message}. \`--use-napi-cross\` assumes a cross build, so if the target is the host's own triple, C/C++ code may not use the napi-cross compiler.`,
    )
    return undefined
  }
}

class Builder {
  private readonly args: string[] = []
  private readonly envs: Record<string, string> = {}
  private readonly outputs: Output[] = []

  private readonly target: Target
  /**
   * The triple Cargo actually compiles to. When `--cross-compile` routes
   * the build through `cargo zigbuild`, cargo-zigbuild splits
   * `x86_64-unknown-linux-gnu.2.27` at the first dot: Cargo builds
   * `x86_64-unknown-linux-gnu` and only zig sees the suffix, so
   * Cargo-facing paths and env keys use the base triple while `this.target`
   * keeps the requested spelling for `zigbuild --target`.
   */
  private readonly cargoTriple: string
  private readonly crateDir: string
  /** The output directory as requested, with any symlinks left in place. */
  private readonly requestedOutputDir: string
  /**
   * The canonical output directory a post-build writes to, pinned once the
   * post-build holds its reconciliation lock.
   */
  private finalOutputDir: string
  private outputDir: string
  private readonly reconciliationRoot: string
  private readonly targetDir: string
  private readonly napiDeriveDependentCrates: Crate[]
  private readonly enableTypeDef: boolean = false
  private readonly stagedOutputDestinations = new Map<string, string>()
  /**
   * Pinned destinations outside the output directory, mapped to the spelling
   * they were requested in.
   */
  private readonly requestedOutputPaths = new Map<string, string>()
  private ephemeralTypeDefFolder: string | undefined
  private typeDefContent: string | undefined
  private typeDefWithTypeImports: string | undefined
  private resolvedWasmStackSize: ResolvedWasmStackSize | undefined
  /**
   * The `.d.ts` header this build rendered, so `writeWasiBindingForTarget` can
   * tell a `__napiBindingTarget` declaration the header owns from one typegen
   * wrote. `undefined` until typegen runs, and for a build with no typegen.
   */
  private typeDefRenderedHeader: string | undefined

  constructor(
    private readonly metadata: CargoWorkspaceMetadata,
    private readonly crate: Crate,
    private readonly config: NapiConfig,
    private readonly options: ParsedBuildOptions,
    requestedTarget?: Target,
  ) {
    const requested = requestedTarget ?? resolveTarget(options.target)
    // `cargo zigbuild` is only the `-x` route for non-Windows targets —
    // win32 ones go to `cargo xwin` (or plain `cargo build` on a Windows
    // host), which forward `--target` verbatim — so only the zigbuild route
    // splits the requested spelling.
    this.cargoTriple =
      options.crossCompile && requested.platform !== 'win32'
        ? cargoTargetTriple(requested.triple)
        : requested.triple
    // Platform/arch/abi describe the triple Cargo compiles, so artifact
    // names, `--platform` naming, and platform dispatch agree with the
    // directory Cargo writes to. Only the zigbuild suffix needs this —
    // every other build mode passes the requested triple verbatim.
    this.target =
      this.cargoTriple === requested.triple
        ? requested
        : { ...parseTriple(this.cargoTriple), triple: requested.triple }
    this.crateDir = parse(crate.manifest_path).dir
    this.requestedOutputDir = resolve(
      this.options.cwd,
      options.outputDir ?? this.crateDir,
    )
    this.finalOutputDir = this.requestedOutputDir
    this.outputDir = this.finalOutputDir
    this.reconciliationRoot = getPackageReconciliationRoot(
      this.options.cwd,
      this.options.packageJsonPath,
    )
    this.targetDir = resolveCargoTargetDir({
      targetDir: options.targetDir,
      cargoOptions: options.cargoOptions,
      cwd: this.options.cwd,
      metadataTargetDirectory: metadata.target_directory,
    })
    this.napiDeriveDependentCrates = getNapiDeriveDependentCrates(
      metadata,
      crate.id,
      collectFeatureSelection({
        features: options.features,
        allFeatures: options.allFeatures,
        noDefaultFeatures: options.noDefaultFeatures,
        cargoOptions: options.cargoOptions,
      }),
    )
    this.enableTypeDef =
      !this.options.binaryOnly &&
      Boolean(this.cdyLibName) &&
      this.napiDeriveDependentCrates.length > 0

    if (
      !this.options.binaryOnly &&
      Boolean(this.cdyLibName) &&
      !this.enableTypeDef
    ) {
      const requirementWarning =
        '`napi-derive` crate is not used or `type-def` feature is not enabled for `napi-derive` crate'
      debug.warn(
        `${requirementWarning}. Will skip binding generation for \`.node\`, \`.wasi\` and \`.d.ts\` files.`,
      )

      if (
        this.options.dts ||
        this.options.dtsHeader ||
        this.config.dtsHeader ||
        this.config.dtsHeaderFile
      ) {
        debug.warn(
          `${requirementWarning}. \`dts\` related options are enabled but will be ignored.`,
        )
      }
    }
  }

  get cdyLibName() {
    if (this.options.bin) {
      return
    }
    return this.crate.targets.find((t) => t.crate_types.includes('cdylib'))
      ?.name
  }

  get binName() {
    return (
      this.options.bin ??
      // only available if not cdylib or bin name specified
      (this.cdyLibName
        ? null
        : this.crate.targets.find((t) => t.crate_types.includes('bin'))?.name)
    )
  }

  async build() {
    // Backstop only: `buildProject()` already validated these before running
    // anything with a side effect (see the top of `buildProject`). Kept here
    // so a directly constructed `Builder` cannot skip the validation.
    validateCrossCompileFlags(this.options)
    if (this.options.useNapiCross) {
      validateNapiCrossSupport(this.target.triple)
    }

    if (this.options.bin) {
      debug.warn(
        `Building Cargo binary target ${this.binName}; the result will be an executable, not a Node.js addon.`,
      )
    } else if (!this.cdyLibName) {
      const warning =
        'Missing `crate-type = ["cdylib"]` in [lib] config. The build result will not be available as node addon.'

      if (this.binName) {
        debug.warn(warning)
      } else {
        throw new Error(warning)
      }
    }

    try {
      this.pickBinary()
        .setPackage()
        .setFeatures()
        .setTarget()
        .pickCrossToolchain()
      await this.setEnvs()
      return this.setBypassArgs().exec()
    } catch (error) {
      await this.cleanupEphemeralTypeDefFolder()
      throw error
    }
  }

  private pickCrossToolchain() {
    if (!this.options.useNapiCross) {
      return this
    }

    // Resolved outside the toolchain `try` below: a missing or broken
    // `rustc` only warns and falls back to a cross build, and must not be
    // reported as a download or network failure.
    const hostTriple = resolveNapiCrossHostTriple(this.options.cwd)

    try {
      const { version, download } = require('@napi-rs/cross-toolchain')

      const toolchainPath = join(
        homedir(),
        '.napi-rs',
        'cross-toolchain',
        version,
        this.target.triple,
      )
      mkdirSync(toolchainPath, { recursive: true })
      if (existsSync(join(toolchainPath, 'package.json'))) {
        debug(`Toolchain ${toolchainPath} exists, skip extracting`)
      } else {
        const tarArchive = download(process.arch, this.target.triple)
        tarArchive.unpack(toolchainPath)
      }
      Object.assign(
        this.envs,
        napiCrossToolchainEnvs(
          toolchainPath,
          this.target.triple,
          process.env,
          hostTriple,
        ),
      )
    } catch (e) {
      throw new Error(
        `Failed to set up the \`--use-napi-cross\` toolchain for ${this.target.triple}: ${(e as Error).message}. Check filesystem permissions and network connectivity to the npm registry, then retry, or use \`--cross-compile\` (\`-x\`) / \`--use-cross\` instead.`,
        { cause: e },
      )
    }
    return this
  }

  private exec() {
    debug(`Start building crate: ${this.crate.name}`)
    debug('  %i', `cargo ${this.args.join(' ')}`)

    const controller = new AbortController()

    const watch = this.options.watch
    const watchPostBuilds = new Set<Promise<unknown>>()
    const runCargo = (extraEnvs?: Record<string, string>) =>
      new Promise<void>((resolve, reject) => {
        const cargoOverride = process.env.CARGO
        if (
          cargoOverride &&
          (this.options.useCross || this.options.crossCompile)
        ) {
          const expectedBinary = this.options.useCross ? 'cross' : 'cargo'
          const requestedFlag = this.options.useCross
            ? '`--use-cross`'
            : '`--cross-compile` (`-x`)'
          debug.warn(
            `The \`CARGO\` environment variable is set to \`${cargoOverride}\`; it will be spawned instead of the \`${expectedBinary}\` binary that ${requestedFlag} relies on. Unset \`CARGO\` if this is not intended.`,
          )
        }
        if (controller.signal.aborted) {
          reject(
            new Error('Build failed with error: The operation was aborted', {
              cause: controller.signal.reason,
            }),
          )
          return
        }
        const command =
          cargoOverride ?? (this.options.useCross ? 'cross' : 'cargo')
        const spawnEnv: NodeJS.ProcessEnv = {
          ...process.env,
          ...this.envs,
          ...extraEnvs,
        }
        if (!this.enableTypeDef) {
          // Do not let an inherited parent-shell `NAPI_TYPE_DEF_TMP_FOLDER`
          // cause linked library crates to emit into an unrelated folder on
          // `--bin` or type-def-disabled builds.
          delete spawnEnv.NAPI_TYPE_DEF_TMP_FOLDER
        }
        const buildProcess = spawn(command, this.args, {
          env: spawnEnv,
          stdio: watch ? ['inherit', 'inherit', 'pipe'] : 'inherit',
          cwd: this.options.cwd,
          signal: controller.signal,
        })

        let processError: Error | undefined
        const watchStderrWriter = buildProcess.stderr
          ? createWatchStderrWriter()
          : undefined
        buildProcess.once('close', (code) => {
          watchStderrWriter?.dispose()
          if (processError) {
            reject(
              new Error(`Build failed with error: ${processError.message}`, {
                cause: processError,
              }),
            )
            return
          }
          if (code === 0) {
            debug('%i', `Build crate ${this.crate.name} successfully!`)
            resolve()
          } else {
            reject(new Error(`Build failed with exit code ${code}`))
          }
        })

        buildProcess.once('error', (e) => {
          // On abort, Node emits `AbortError` immediately after signalling the
          // child — before Cargo (and its rustc subprocesses) has actually
          // exited. Defer rejecting until `close` so locks stay held and
          // rollback/cleanup never race with a dying writer.
          if (
            buildProcess.pid !== undefined &&
            buildProcess.exitCode === null &&
            buildProcess.signalCode === null
          ) {
            processError = e
            return
          }
          watchStderrWriter?.dispose()
          reject(
            new Error(`Build failed with error: ${e.message}`, { cause: e }),
          )
        })

        // watch mode only, they are piped through stderr
        if (buildProcess.stderr && watchStderrWriter) {
          attachWatchStderr(
            buildProcess.stderr,
            (output) => {
              watchStderrWriter.write(output)
            },
            () => {
              const postBuildTask = this.postBuild().catch(() => {})
              watchPostBuilds.add(postBuildTask)
              void postBuildTask.finally(() => {
                watchPostBuilds.delete(postBuildTask)
              })
            },
          )
        }
      })

    // The type-def cache folder is keyed on workspace-relative inputs, so
    // checkouts of one workspace sharing a CARGO_TARGET_DIR (e.g. git
    // worktrees) share it, along with Cargo's artifacts. Cargo's own lock
    // ends when Cargo exits, and the post-build lock is per package
    // directory, so without this another checkout's build could rewrite the
    // artifact or the intermediate type defs between this Cargo run and the
    // post-build that reads them. Hold locks in strict order:
    //   artifactLockDir -> sharedTypeDefFolder -> Cargo .cargo-lock ->
    //   reconciliationRoot -> transactionRoot
    // `abort()` while waiting stops the wait, releases any lock taken so far
    // and rejects without running Cargo; once the build has started, an abort
    // is reported as it was without the lock (Cargo is killed, a finished
    // post-build still publishes).
    // Watch mode re-runs post-build for the whole session, so it keeps the
    // post-build lock only and uses a per-checkout folder instead; a
    // `--no-dts-cache` folder is unique to this build and needs no typedef
    // folder lock (though it still serializes on `artifactLockDir`).
    const [srcName] = this.getArtifactNames()
    const artifactLockDir =
      !watch && srcName
        ? getArtifactLockDir({
            targetDir: this.targetDir,
            cargoTriple: this.cargoTriple,
            profile: this.getArtifactProfile(),
            srcName,
          })
        : undefined
    const sharedTypeDefFolder =
      !watch && this.enableTypeDef && Boolean(this.options.dtsCache)
        ? this.envs.NAPI_TYPE_DEF_TMP_FOLDER
        : undefined
    const lockPaths = [artifactLockDir, sharedTypeDefFolder].filter(
      (path): path is string => path !== undefined,
    )

    const runBuild = async () => {
      const typeDefTmpFolder = this.enableTypeDef
        ? this.envs.NAPI_TYPE_DEF_TMP_FOLDER
        : undefined
      const forceBuild = typeDefTmpFolder
        ? await this.prepareForceBuildEnvs(
            typeDefTmpFolder,
            Boolean(this.options.dtsCache),
          )
        : undefined
      if (forceBuild && Object.keys(forceBuild.envs).length > 0) {
        debug('Set force-build envs: ')
        Object.entries(forceBuild.envs).forEach(([k, v]) => {
          debug('  %i', `${k}=${v}`)
        })
      }

      const snapshot = sharedTypeDefFolder
        ? await snapshotTypeDefFolder(sharedTypeDefFolder)
        : undefined

      try {
        if (sharedTypeDefFolder && forceBuild?.invalidatedCrateNames.length) {
          // Remove restored files for invalidated crates before invoking Cargo
          // so that if an invalidated crate now expands zero `#[napi]` items,
          // finalization creates an empty marker instead of keeping stale
          // restored declarations. (Snapshot still holds them for rollback.)
          for (const crateName of forceBuild.invalidatedCrateNames) {
            await this.unlinkIfExists(join(sharedTypeDefFolder, crateName))
          }
        }
        await runCargo(forceBuild?.envs)
      } catch (error) {
        if (sharedTypeDefFolder && snapshot) {
          try {
            // On abort, a `$CARGO` wrapper or Windows `TerminateProcess` may
            // leave a dying compiler child still writing briefly after `close`;
            // invalidate all expected crates ahead of rollback so the next
            // build always rotates tokens and regenerates fresh declarations.
            const extraInvalidated = controller.signal.aborted
              ? this.napiDeriveDependentCrates.map((crate) => crate.name)
              : []
            await restoreTypeDefFolder(
              sharedTypeDefFolder,
              snapshot,
              extraInvalidated,
            )
          } catch (restoreError) {
            debug.warn(
              `Failed to restore type-def cache folder ${sharedTypeDefFolder}: ${(restoreError as Error).message}`,
            )
          }
        }
        throw error
      }

      if (sharedTypeDefFolder) {
        await this.finalizeCachedTypeDefFolder(
          sharedTypeDefFolder,
          snapshot,
          forceBuild?.nextTokens ?? {},
          forceBuild?.shouldPersistTokens ?? false,
          forceBuild?.invalidatedFileExists ?? false,
        )
      }

      return this.postBuild()
    }

    let buildStarted = false
    const lockOptions = {
      lockAcquisitionTimeout: Number.POSITIVE_INFINITY,
      signal: controller.signal,
    }
    const acquireLocks = async (index: number): Promise<Output[]> => {
      if (index === lockPaths.length) {
        buildStarted = true
        return runBuild()
      }
      const lockPath = lockPaths[index]
      if (lockPath === artifactLockDir) {
        controller.signal.throwIfAborted()
        await mkdirAsync(artifactLockDir, { recursive: true })
      }
      return withFileSystemReconciliation(
        lockPath,
        () => acquireLocks(index + 1),
        lockOptions,
      )
    }

    const task = (
      lockPaths.length > 0
        ? acquireLocks(0).catch((error: unknown) => {
            if (!buildStarted && controller.signal.aborted) {
              throw new Error('Build aborted', {
                cause: error,
              })
            }
            throw error
          })
        : runBuild()
    ).finally(async () => {
      while (watchPostBuilds.size > 0) {
        await Promise.allSettled(watchPostBuilds)
      }
      await this.cleanupEphemeralTypeDefFolder()
    })

    return {
      task,
      abort: () => controller.abort(),
    }
  }

  private async collectStaleBuildOutputPaths() {
    const stalePaths = new Set<string>()
    const managedRootEntries = await this.readManagedWasiRootEntries()

    for (const name of collectStaleWasiBuildOutputNames(
      this.config.binaryName,
      this.target,
      this.config.targets,
    )) {
      stalePaths.add(join(this.outputDir, name))
    }
    const hasWasiOutput =
      this.target.platform === 'wasi' ||
      this.config.targets.some((target) => target.platform === 'wasi') ||
      managedRootEntries.size > 0
    if (hasWasiOutput) {
      stalePaths.add(join(this.outputDir, 'browser.js'))
      stalePaths.add(join(this.outputDir, `${this.config.binaryName}.wasm`))
      stalePaths.add(
        join(this.outputDir, `${this.config.binaryName}.debug.wasm`),
      )
      if (this.options.platform && !this.options.noJsBinding) {
        stalePaths.add(
          await this.resolveFinalOutputPath(
            this.options.jsBinding ?? 'index.js',
          ),
        )
      }
    }
    for (const entry of managedRootEntries) {
      stalePaths.add(
        resolveManagedOutputPath(this.outputDir, entry, 'WASI root entry'),
      )
    }
    if (this.target.platform === 'emscripten') {
      // Removed unless this build writes them again (e.g. after switching
      // `environment` from 'web,node' to 'node').
      const loaderSuffix = wasiLoaderSuffix(this.target.platformArchABI)
      stalePaths.add(
        join(
          this.outputDir,
          `${this.config.binaryName}.${loaderSuffix}-browser.js`,
        ),
      )
    }

    return stalePaths
  }

  private async unlinkIfExists(path: string) {
    try {
      await unlinkAsync(path)
    } catch (error) {
      if ((error as NodeJS.ErrnoException).code !== 'ENOENT') {
        throw error
      }
    }
  }

  private async readManagedWasiRootEntries() {
    const entries = new Set<string>()
    for (const { loaderSuffix } of MANAGED_WASI_FLAVORS) {
      const path = join(
        this.outputDir,
        `${this.config.binaryName}.${loaderSuffix}.cjs`,
      )
      if (!(await fileExists(path))) {
        continue
      }
      const metadata = parseExistingWasiArtifactMetadata(
        await readFileAsync(path, 'utf8'),
      )
      for (const entry of metadata?.managedRootEntries ?? []) {
        entries.add(entry)
      }
    }
    return entries
  }

  /**
   * Whether this build writes a wasm loader set: always for an Emscripten or
   * WASI build. A declared WASI target is not enough: a non-WASI build only
   * regenerates the flavors whose previous loader metadata is still on disk and
   * skips the rest, so a configured-but-never-built flavor leaves no loader to
   * carry `__napiBindingTarget`.
   *
   * Safe to call from {@link Builder.generateTypeDef}: the metadata probe reads
   * `finalOutputDir`, which the staging swap never touches, and nothing writes
   * those files between this probe and `writeWasiBinding`.
   */
  private async willEmitWasmLoader() {
    if (
      this.target.platform === 'wasi' ||
      this.target.platform === 'emscripten'
    ) {
      return true
    }
    for (const wasiTarget of this.config.targets.filter(
      (target) => target.platform === 'wasi',
    )) {
      if (await this.readExistingWasiBindingMetadata(wasiTarget)) {
        return true
      }
    }
    return false
  }

  private async readExistingWasiBindingMetadata(wasiTarget: Target) {
    const loaderSuffix = wasiLoaderSuffix(wasiTarget.platformArchABI)
    const bindingPath = join(
      this.finalOutputDir,
      `${this.config.binaryName}.${loaderSuffix}.cjs`,
    )
    const bindingTypeDefPath = join(
      this.finalOutputDir,
      `${this.config.binaryName}.${loaderSuffix}.d.cts`,
    )
    if (
      !(await fileExists(bindingPath)) ||
      !(await fileExists(bindingTypeDefPath))
    ) {
      return undefined
    }
    const artifactMetadata = parseExistingWasiArtifactMetadata(
      await readFileAsync(bindingPath, 'utf8'),
    )
    if (artifactMetadata?.exports === undefined) {
      return undefined
    }
    return {
      exports: artifactMetadata.exports,
      bindingTypeDef: await readFileAsync(bindingTypeDefPath, 'utf8'),
    }
  }

  private pickBinary() {
    let set = false
    if (this.options.watch) {
      if (process.env.CI) {
        debug.warn('Watch mode is not supported in CI environment')
      } else {
        debug('Use %i', 'cargo-watch')
        tryInstallCargoBinary('cargo-watch', 'watch')
        // yarn napi watch --target x86_64-unknown-linux-gnu
        // ===>
        // cargo watch [...] -- cargo build --target x86_64-unknown-linux-gnu
        this.args.push(
          'watch',
          '--why',
          '-i',
          '*.{js,ts,node}',
          '-w',
          this.crateDir,
          '--',
          'cargo',
          'build',
        )
        set = true
      }
    }

    if (this.options.crossCompile) {
      if (this.target.platform === 'win32') {
        if (process.platform === 'win32') {
          debug.warn(
            'You are trying to cross compile to win32 platform on win32 platform which is unnecessary.',
          )
        } else {
          // use cargo-xwin to cross compile to win32 platform
          debug('Use %i', 'cargo-xwin')
          tryInstallCargoBinary('cargo-xwin', 'xwin')
          this.args.push('xwin', 'build')
          if (this.target.arch === 'ia32') {
            this.envs.XWIN_ARCH = 'x86'
          }
          set = true
        }
      } else {
        // use cargo-zigbuild to cross compile to other platforms
        debug('Use %i', 'cargo-zigbuild')
        tryInstallCargoBinary('cargo-zigbuild', 'zigbuild')
        this.args.push('zigbuild')
        set = true
      }
    }

    if (!set) {
      this.args.push('build')
    }
    return this
  }

  private setPackage() {
    const args = []

    if (this.options.package) {
      args.push('--package', this.options.package)
    }

    if (this.binName) {
      args.push('--bin', this.binName)
    } else if (
      this.target.platform === 'emscripten' &&
      this.cdyLibName &&
      !hasCargoTargetSelection(this.options.cargoOptions)
    ) {
      // napi-build's link args (including `-o <lib>.mjs`) also reach the
      // package's bin targets; build only the lib so a bin cannot overwrite
      // the addon.
      args.push('--lib')
    }

    if (args.length) {
      debug('Set package flags: ')
      debug('  %O', args)
      this.args.push(...args)
    }

    return this
  }

  private setTarget() {
    debug('Set compiling target to: ')
    debug('  %i', this.target.triple)

    this.args.push('--target', this.target.triple)

    return this
  }

  private async setEnvs() {
    // RUSTFLAGS
    let rustflags =
      process.env.RUSTFLAGS ?? process.env.CARGO_BUILD_RUSTFLAGS ?? ''

    if (
      this.target.abi?.includes('musl') &&
      !rustflags.includes('target-feature=-crt-static')
    ) {
      rustflags += ' -C target-feature=-crt-static'
    }

    if (this.options.strip && !rustflags.includes('link-arg=-s')) {
      rustflags += ' -C link-arg=-s'
    }

    // TYPE DEF
    if (this.enableTypeDef) {
      this.envs.NAPI_TYPE_DEF_TMP_FOLDER =
        await this.generateIntermediateTypeDefFolder(rustflags)
    }

    if (rustflags.length) {
      this.envs.RUSTFLAGS = rustflags
    }
    // END RUSTFLAGS

    // LINKER
    const linker = this.options.crossCompile
      ? void 0
      : getTargetLinker(this.cargoTriple)
    // TODO:
    //   directly set CARGO_TARGET_<target>_LINKER will cover .cargo/config.toml
    //   will detect by cargo config when it becomes stable
    //   see: https://github.com/rust-lang/cargo/issues/9301
    const linkerEnv = `CARGO_TARGET_${targetToEnvVar(this.cargoTriple)}_LINKER`
    if (linker && !process.env[linkerEnv] && !this.envs[linkerEnv]) {
      this.envs[linkerEnv] = linker
    }

    if (this.target.platform === 'android') {
      this.setAndroidEnv()
    }

    if (this.target.platform === 'wasi') {
      this.setWasiEnv()
    }

    if (this.target.platform === 'emscripten') {
      this.setEmscriptenEnv()
    }

    if (this.target.platform === 'openharmony') {
      this.setOpenHarmonyEnv()
    }

    debug('Set envs: ')
    Object.entries(this.envs).forEach(([k, v]) => {
      debug('  %i', `${k}=${v}`)
    })

    return this
  }

  private getArtifactProfile() {
    return this.options.profile ?? (this.options.release ? 'release' : 'debug')
  }

  private async prepareForceBuildEnvs(
    typeDefTmpFolder: string,
    useDtsCache: boolean,
  ): Promise<{
    envs: Record<string, string>
    nextTokens: Record<string, string>
    shouldPersistTokens: boolean
    invalidatedFileExists: boolean
    invalidatedCrateNames: string[]
  }> {
    const {
      tokens: existingTokens,
      fileExists: tokenFileExists,
      corrupt,
    } = useDtsCache
      ? await readForceBuildTokens(typeDefTmpFolder)
      : { tokens: {}, fileExists: false, corrupt: false }
    const {
      crates: invalidatedCrates,
      invalidateAll,
      fileExists: invalidatedFileExists,
    } = useDtsCache
      ? await readInvalidatedTypeDefCrates(typeDefTmpFolder)
      : { crates: new Set<string>(), invalidateAll: false, fileExists: false }
    const observedExtraCrates = useDtsCache
      ? await readObservedEmittedCrates(typeDefTmpFolder)
      : new Set<string>()

    const trackedCrateNames = new Set<string>(
      this.napiDeriveDependentCrates.map((crate) => crate.name),
    )
    for (const crateName of observedExtraCrates) {
      trackedCrateNames.add(crateName)
    }

    const envs: Record<string, string> = {}
    const nextTokens: Record<string, string> = {}
    const invalidatedCrateNames: string[] = []

    for (const crateName of trackedCrateNames) {
      const envKey = forceBuildEnvKey(crateName)
      const typeDefFileExists = await fileExists(
        join(typeDefTmpFolder, crateName),
      )
      const storedToken = existingTokens[crateName]
      const isInvalidated = invalidateAll || invalidatedCrates.has(crateName)
      if (isInvalidated) {
        invalidatedCrateNames.push(crateName)
      }

      if (!typeDefFileExists || isInvalidated) {
        let token = randomUUID()
        while (token === storedToken || token === process.env[envKey]) {
          token = randomUUID()
        }
        envs[envKey] = token
        nextTokens[crateName] = token
      } else if (process.env[envKey] !== undefined) {
        if (storedToken !== undefined) {
          nextTokens[crateName] = storedToken
        }
      } else if (storedToken !== undefined) {
        envs[envKey] = storedToken
        nextTokens[crateName] = storedToken
      }
    }

    const existingKeys = Object.keys(existingTokens)
    const nextKeys = Object.keys(nextTokens)
    const tokensChanged =
      corrupt ||
      existingKeys.length !== nextKeys.length ||
      nextKeys.some((key) => existingTokens[key] !== nextTokens[key])
    const shouldPersistTokens =
      useDtsCache && tokensChanged && (nextKeys.length > 0 || tokenFileExists)

    return {
      envs,
      nextTokens,
      shouldPersistTokens,
      invalidatedFileExists,
      invalidatedCrateNames,
    }
  }

  private async finalizeCachedTypeDefFolder(
    typeDefTmpFolder: string,
    snapshot: Map<string, Buffer> | undefined,
    nextTokens: Record<string, string>,
    shouldPersistTokens: boolean,
    invalidatedFileExists: boolean,
  ) {
    const expectedCrateNames = new Set(
      this.napiDeriveDependentCrates.map((crate) => crate.name),
    )
    const observedExtraCrates =
      await readObservedEmittedCrates(typeDefTmpFolder)
    let observedChanged = false
    const entries = await readdirAsync(typeDefTmpFolder, {
      withFileTypes: true,
    })
    const existingFiles = new Set<string>()
    for (const entry of entries) {
      if (!entry.isFile() || entry.name.startsWith('.')) {
        continue
      }
      if (!expectedCrateNames.has(entry.name)) {
        // Never prune a file freshly emitted by Cargo or previously observed as
        // emitted into this cache folder, so warm builds preserve declarations
        // from crates not predicted statically while genuinely stale files are
        // still removed.
        const filePath = join(typeDefTmpFolder, entry.name)
        const preRunContent = snapshot?.get(entry.name)
        const emittedThisRun =
          preRunContent === undefined ||
          !(await readFileAsync(filePath)).equals(preRunContent)
        if (emittedThisRun || observedExtraCrates.has(entry.name)) {
          if (!observedExtraCrates.has(entry.name)) {
            observedExtraCrates.add(entry.name)
            observedChanged = true
          }
          existingFiles.add(entry.name)
          continue
        }
        await this.unlinkIfExists(filePath)
      } else {
        existingFiles.add(entry.name)
      }
    }

    for (const crateName of new Set([
      ...expectedCrateNames,
      ...observedExtraCrates,
    ])) {
      if (!existingFiles.has(crateName)) {
        await writeFileAtomic(join(typeDefTmpFolder, crateName), '', 'utf8')
      }
    }

    if (observedChanged) {
      await writeFileAtomic(
        join(typeDefTmpFolder, OBSERVED_EMITTED_CRATES_FILE),
        `${JSON.stringify([...observedExtraCrates].sort(compareCodeUnits), null, 2)}\n`,
        'utf8',
      )
    }

    if (shouldPersistTokens) {
      const orderedTokens = Object.fromEntries(
        Object.entries(nextTokens).sort(([left], [right]) =>
          compareCodeUnits(left, right),
        ),
      )
      await writeFileAtomic(
        join(typeDefTmpFolder, FORCE_BUILD_TOKENS_FILE),
        `${JSON.stringify(orderedTokens, null, 2)}\n`,
        'utf8',
      )
    }

    if (invalidatedFileExists) {
      await this.unlinkIfExists(
        join(typeDefTmpFolder, FORCE_BUILD_INVALIDATED_FILE),
      )
    }
  }

  private async cleanupEphemeralTypeDefFolder() {
    const dir = this.ephemeralTypeDefFolder
    if (!dir) {
      return
    }
    this.ephemeralTypeDefFolder = undefined
    await rm(dir, { force: true, recursive: true }).catch((error) => {
      debug.warn(
        `Failed to remove ephemeral type-def folder ${dir}: ${(error as Error).message}`,
      )
    })
  }

  private setAndroidEnv() {
    // Native Android hosts, `cross`, and `cargo zigbuild` (`zig cc` links,
    // no NDK involved) provide their own Android toolchains.
    if (
      process.platform === 'android' ||
      this.options.useCross ||
      this.options.crossCompile
    ) {
      return
    }

    const { ANDROID_NDK_LATEST_HOME } = process.env
    if (!ANDROID_NDK_LATEST_HOME) {
      throw new Error(
        `${colors.red(
          'ANDROID_NDK_LATEST_HOME',
        )} environment variable is required when building an Android target from a non-Android host`,
      )
    }

    const targetArch = this.target.arch === 'arm' ? 'armv7a' : 'aarch64'
    const targetPlatform =
      this.target.arch === 'arm' ? 'androideabi24' : 'android24'
    const hostPlatform =
      process.platform === 'darwin'
        ? 'darwin'
        : process.platform === 'win32'
          ? 'windows'
          : 'linux'
    Object.assign(this.envs, {
      CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER: `${ANDROID_NDK_LATEST_HOME}/toolchains/llvm/prebuilt/${hostPlatform}-x86_64/bin/${targetArch}-linux-android24-clang`,
      CARGO_TARGET_ARMV7_LINUX_ANDROIDEABI_LINKER: `${ANDROID_NDK_LATEST_HOME}/toolchains/llvm/prebuilt/${hostPlatform}-x86_64/bin/${targetArch}-linux-androideabi24-clang`,
      TARGET_CC: `${ANDROID_NDK_LATEST_HOME}/toolchains/llvm/prebuilt/${hostPlatform}-x86_64/bin/${targetArch}-linux-${targetPlatform}-clang`,
      TARGET_CXX: `${ANDROID_NDK_LATEST_HOME}/toolchains/llvm/prebuilt/${hostPlatform}-x86_64/bin/${targetArch}-linux-${targetPlatform}-clang++`,
      TARGET_AR: `${ANDROID_NDK_LATEST_HOME}/toolchains/llvm/prebuilt/${hostPlatform}-x86_64/bin/llvm-ar`,
      TARGET_RANLIB: `${ANDROID_NDK_LATEST_HOME}/toolchains/llvm/prebuilt/${hostPlatform}-x86_64/bin/llvm-ranlib`,
      ANDROID_NDK: ANDROID_NDK_LATEST_HOME,
      PATH: `${ANDROID_NDK_LATEST_HOME}/toolchains/llvm/prebuilt/${hostPlatform}-x86_64/bin${process.platform === 'win32' ? ';' : ':'}${process.env.PATH}`,
    })
  }

  private setWasiEnv() {
    const hasThreads = wasiTargetHasThreads(this.target)
    this.resolvedWasmStackSize = resolveWasmStackSize(
      this.config.wasm,
      hasThreads,
      process.env.NAPI_WASI_STACK_SIZE,
    )
    if (this.config.wasm?.stackSizeBytes !== undefined) {
      this.setEnvIfNotExists(
        'NAPI_WASI_STACK_SIZE',
        String(this.config.wasm.stackSizeBytes),
      )
    }
    const wasiTarget = hasThreads ? 'wasm32-wasip1-threads' : 'wasm32-wasip1'
    const emnapiLibDir = join(require.resolve('emnapi'), '..', 'lib')
    const emnapiVersion = require('emnapi/package.json').version
    const { WASI_SDK_PATH } = process.env
    // `wasiTarget` stays the real target triple, because it is what the clang
    // driver is told to build for below. The emnapi archive directory is a
    // separate choice: emnapi ships two archive sets for the threaded target,
    // one per wasi-libc futex ABI. See `selectEmnapiLinkDir`.
    const { linkDirName, wasiSdkMajor, needsWasiSdk34 } = selectEmnapiLinkDir(
      emnapiLibDir,
      wasiTarget,
      hasThreads,
      WASI_SDK_PATH,
      { cwd: this.options.cwd },
    )
    const emnapi = join(emnapiLibDir, linkDirName)
    // Keep this in sync with `emnapi_link_library` in `crates/build/src/wasi.rs`.
    const emnapiArchive = join(
      emnapi,
      hasThreads ? 'libemnapi-napi-rs-mt.a' : 'libemnapi-basic-napi-rs.a',
    )
    const fellBackToLegacy =
      needsWasiSdk34 && linkDirName !== EMNAPI_WASI_SDK_34_LINK_DIR
    if (!existsSync(emnapiArchive)) {
      throw new Error(
        fellBackToLegacy
          ? `emnapi@${emnapiVersion} does not ship the ${EMNAPI_WASI_SDK_34_LINK_DIR} archives that wasi-sdk ${wasiSdkMajor} requires, and the ${linkDirName} archive it fell back to is missing too at ${emnapiArchive}. Upgrade emnapi to a version that ships the wasi-sdk 34 archives.`
          : needsWasiSdk34
            ? `emnapi@${emnapiVersion} is missing the ${linkDirName} archive required by napi-rs at ${emnapiArchive}. wasi-sdk ${wasiSdkMajor} needs those archives, so upgrade emnapi to a version that ships them.`
            : `emnapi@${emnapiVersion} is missing the ${linkDirName} archive required by napi-rs at ${emnapiArchive}. Install emnapi v2 with support for this target.`,
      )
    }
    if (fellBackToLegacy) {
      debug.warn(
        `emnapi@${emnapiVersion} does not ship the ${EMNAPI_WASI_SDK_34_LINK_DIR} archives that wasi-sdk ${wasiSdkMajor} requires. Falling back to ${linkDirName}, which links the legacy wasi-libc futex ABI and may fail with \`wasm-ld: function signature mismatch\`. Upgrade emnapi to fix this.`,
      )
    }
    this.envs.EMNAPI_LINK_DIR = emnapi
    const projectRequire = createRequire(
      resolve(this.options.cwd, 'package.json'),
    )
    const projectPackageVersion = (name: string): string => {
      try {
        return projectRequire(`${name}/package.json`).version
      } catch {
        // emnapi v1 packages do not list `./package.json` in their export
        // maps, so fall back to the module's own `version` export to keep the
        // descriptive version-mismatch error below reachable for stale
        // installs instead of a bare ERR_PACKAGE_PATH_NOT_EXPORTED.
        return projectRequire(name).version
      }
    }
    const emnapiCoreVersion = projectPackageVersion('@emnapi/core')
    const emnapiRuntimeVersion = projectPackageVersion('@emnapi/runtime')

    if (
      emnapiVersion !== emnapiCoreVersion ||
      emnapiVersion !== emnapiRuntimeVersion
    ) {
      throw new Error(
        `emnapi version mismatch: emnapi@${emnapiVersion}, @emnapi/core@${emnapiCoreVersion}, @emnapi/runtime@${emnapiRuntimeVersion}. Please ensure all emnapi packages are the same version.`,
      )
    }

    if (WASI_SDK_PATH && existsSync(WASI_SDK_PATH)) {
      this.envs.CARGO_TARGET_WASM32_WASI_PREVIEW1_THREADS_LINKER = join(
        WASI_SDK_PATH,
        'bin',
        'wasm-ld',
      )
      this.envs.CARGO_TARGET_WASM32_WASIP1_LINKER = join(
        WASI_SDK_PATH,
        'bin',
        'wasm-ld',
      )
      this.envs.CARGO_TARGET_WASM32_WASIP1_THREADS_LINKER = join(
        WASI_SDK_PATH,
        'bin',
        'wasm-ld',
      )
      this.envs.CARGO_TARGET_WASM32_WASIP2_LINKER = join(
        WASI_SDK_PATH,
        'bin',
        'wasm-ld',
      )
      this.setEnvIfNotExists('TARGET_CC', join(WASI_SDK_PATH, 'bin', 'clang'))
      this.setEnvIfNotExists(
        'TARGET_CXX',
        join(WASI_SDK_PATH, 'bin', 'clang++'),
      )
      this.setEnvIfNotExists('TARGET_AR', join(WASI_SDK_PATH, 'bin', 'ar'))
      this.setEnvIfNotExists(
        'TARGET_RANLIB',
        join(WASI_SDK_PATH, 'bin', 'ranlib'),
      )
      const { compileFlags, linkerFlags } = createWasiCompilerFlags(
        WASI_SDK_PATH,
        wasiTarget,
        hasThreads,
        process.env.CC_SHELL_ESCAPED_FLAGS
          ? envBoolean(process.env.CC_SHELL_ESCAPED_FLAGS)
          : true,
      )
      this.setEnvIfNotExists('CC_SHELL_ESCAPED_FLAGS', '1')
      this.setEnvIfNotExists('TARGET_CFLAGS', compileFlags)
      this.setEnvIfNotExists('TARGET_CXXFLAGS', compileFlags)
      this.setEnvIfNotExists(`TARGET_LDFLAGS`, linkerFlags)
    }
  }

  /**
   * Emscripten settings the CLI acts on. Each one is resolved in this one place
   * (env var, then `napi.wasm.emscripten`, then default) and the same value is
   * handed to napi-build, so the loaders and the link flags never disagree.
   */
  private resolveEmscriptenSettings() {
    const config = this.config.wasm?.emscripten
    const envFlag = (name: string) => {
      const raw = process.env[name]?.trim()
      if (!raw) return undefined
      if (/^(?:1|true|yes)$/i.test(raw)) return true
      if (/^(?:0|false|no)$/i.test(raw)) return false
      return undefined
    }
    const configEnvironment = config?.environment?.trim() || 'node'
    const envEnvironment = process.env.NAPI_EMSCRIPTEN_ENVIRONMENT?.trim()
    // create-npm-dirs, artifacts and pre-publish only read the config, so an
    // override must not change which loaders (`-browser.js`) the build emits.
    if (
      envEnvironment &&
      emscriptenEnvironmentSupportsBrowser(envEnvironment) !==
        emscriptenEnvironmentSupportsBrowser(configEnvironment)
    ) {
      throw new Error(
        `NAPI_EMSCRIPTEN_ENVIRONMENT=${envEnvironment} changes browser support from napi.wasm.emscripten.environment (${configEnvironment}), so the release commands would package different files than this build emits. Set \`napi.wasm.emscripten.environment\` to ${JSON.stringify(envEnvironment)} in the NAPI-RS config instead.`,
      )
    }
    return {
      environment: envEnvironment || configEnvironment,
      exnref: envFlag('NAPI_EMSCRIPTEN_EXNREF') ?? config?.exnref === true,
      jspi: envFlag('NAPI_EMSCRIPTEN_JSPI') ?? config?.jspi === true,
    }
  }

  /** Where napi-build tells emcc to write `<lib>.mjs` and `<lib>.wasm`. */
  private emscriptenOutDir() {
    return join(
      this.targetDir,
      this.cargoTriple,
      this.getArtifactProfile(),
      'napi-emscripten',
    )
  }

  private probeEmcc(path: string) {
    const env = { ...process.env, PATH: path }
    const stdio: ['ignore', 'ignore', 'pipe'] = ['ignore', 'ignore', 'pipe']
    try {
      if (process.platform === 'win32') {
        // Node >= 18.20.2 / 20.12.2 / 22.13 rejects spawning `.bat` files
        // directly via execFileSync without cmd.exe (CVE-2024-27980).
        execFileSync(
          process.env.ComSpec || 'cmd.exe',
          ['/d', '/s', '/c', 'emcc.bat --version'],
          { env, stdio },
        )
      } else {
        execFileSync('emcc', ['--version'], { env, stdio })
      }
      return undefined
    } catch (error) {
      const e = error as NodeJS.ErrnoException & {
        status?: number | null
        stderr?: Buffer | string
      }
      if (e.code === 'ENOENT') {
        return 'emcc not found on PATH (and EMSDK is not configured). Install and activate the Emscripten SDK (https://emscripten.org/docs/getting_started/downloads.html) before building for wasm32-unknown-emscripten.'
      }
      const stderr = e.stderr?.toString().trim()
      return `\`emcc --version\` failed (exit code ${String(e.status ?? e.code)})${stderr ? `:\n${stderr}` : ''}`
    }
  }

  private setEmscriptenEnv() {
    const emscriptenConfig = this.config.wasm?.emscripten
    const settings = this.resolveEmscriptenSettings()
    const emsdk = process.env.EMSDK
    const currentPath = this.envs.PATH ?? process.env.PATH ?? ''
    const pathSep = process.platform === 'win32' ? ';' : ':'
    if (emsdk) {
      const emsdkBins = [
        join(emsdk, 'upstream', 'emscripten'),
        join(emsdk, 'upstream', 'bin'),
      ].filter((dir) => existsSync(dir))
      if (emsdkBins.length > 0) {
        const existingEntries = new Set(currentPath.split(pathSep))
        const missing = emsdkBins.filter((dir) => !existingEntries.has(dir))
        if (missing.length > 0) {
          this.envs.PATH = [...missing, currentPath]
            .filter(Boolean)
            .join(pathSep)
        }
      }
    }

    const probeError = this.probeEmcc(this.envs.PATH ?? process.env.PATH ?? '')
    if (probeError) {
      if (
        this.envs.CARGO_TARGET_WASM32_UNKNOWN_EMSCRIPTEN_LINKER ||
        process.env.CARGO_TARGET_WASM32_UNKNOWN_EMSCRIPTEN_LINKER
      ) {
        // The configured linker may still work without emcc on PATH.
        debug.warn(probeError)
      } else {
        throw new Error(probeError)
      }
    }

    const emnapiPkgDir = dirname(require.resolve('emnapi/package.json'))
    const emnapiVersion: string = require('emnapi/package.json').version
    if (!gte(emnapiVersion, MIN_EMSCRIPTEN_EMNAPI_VERSION)) {
      throw new Error(
        `wasm32-unknown-emscripten requires emnapi >= ${MIN_EMSCRIPTEN_EMNAPI_VERSION}, found emnapi@${emnapiVersion}. Upgrade the emnapi dependency.`,
      )
    }
    const emnapiLinkDir = join(emnapiPkgDir, 'lib', 'wasm32-emscripten')
    const emnapiArchive = join(emnapiLinkDir, 'libemnapi.a')
    if (!existsSync(emnapiArchive)) {
      throw new Error(
        `emnapi@${emnapiVersion} is missing the wasm32-emscripten archive at ${emnapiArchive}. Upgrade emnapi to a version that ships Emscripten archives.`,
      )
    }
    // The loaders import `@emnapi/runtime`, which must be the release that the
    // `.wasm` links, as on WASI. A custom `EMNAPI_LINK_DIR` is the caller's
    // choice.
    if (!this.envs.EMNAPI_LINK_DIR && !process.env.EMNAPI_LINK_DIR) {
      const projectRequire = createRequire(
        resolve(this.options.cwd, 'package.json'),
      )
      let runtimeVersion: string
      try {
        runtimeVersion = projectRequire('@emnapi/runtime/package.json').version
      } catch {
        throw new Error(
          `wasm32-unknown-emscripten loaders import @emnapi/runtime. Add @emnapi/runtime@${emnapiVersion} to the dependencies.`,
        )
      }
      if (runtimeVersion !== emnapiVersion) {
        throw new Error(
          `emnapi version mismatch: emnapi@${emnapiVersion}, @emnapi/runtime@${runtimeVersion}. Please ensure all emnapi packages are the same version.`,
        )
      }
    }
    this.setEnvIfNotExists('EMNAPI_LINK_DIR', emnapiLinkDir)
    this.setEnvIfNotExists('EMNAPI_PACKAGE_DIR', emnapiPkgDir)

    const { exnref } = settings
    const readEnv = (name: string) =>
      (this.envs[name] ?? process.env[name] ?? '').trim()
    const requiredRustFlags: RequiredFlag[] = []
    if (exnref) {
      requiredRustFlags.push({
        check: 'wasm-use-legacy-eh',
        flag: '-Cllvm-args=-wasm-use-legacy-eh=false',
      })
    }
    if (emscriptenConfig?.tokioHostedEventLoop === true) {
      requiredRustFlags.push(
        { check: 'tokio_unstable', flag: '--cfg=tokio_unstable' },
        {
          check: 'napi_unstable_emscripten_tokio',
          flag: '--cfg=napi_unstable_emscripten_tokio',
        },
      )
    }
    if (requiredRustFlags.length > 0) {
      // Cargo reads only the first of these that is set, so the flags go there
      // (e.g. `RUSTFLAGS` when `--strip` or the user set it).
      const sources = [
        { name: 'CARGO_ENCODED_RUSTFLAGS', separator: '\x1f' },
        { name: 'RUSTFLAGS', separator: ' ' },
        {
          name: 'CARGO_TARGET_WASM32_UNKNOWN_EMSCRIPTEN_RUSTFLAGS',
          separator: ' ',
        },
      ]
      const source =
        sources.find(({ name }) => readEnv(name)) ?? sources[sources.length - 1]
      const existing = readEnv(source.name)
      if (!existing) {
        debug.warn(
          `Setting ${source.name} for exnref / tokioHostedEventLoop; Cargo then ignores \`[build] rustflags\` for this target.`,
        )
      }
      this.envs[source.name] = withMissingFlags(
        existing,
        requiredRustFlags,
        source.separator,
      )
    }

    if (exnref) {
      this.envs.EMCC_CFLAGS = withMissingFlags(readEnv('EMCC_CFLAGS'), [
        { check: '-fwasm-exceptions', flag: '-fwasm-exceptions' },
        { check: 'WASM_LEGACY_EXCEPTIONS', flag: '-sWASM_LEGACY_EXCEPTIONS=0' },
      ])
    }

    this.envs.NAPI_EMSCRIPTEN_EXNREF = exnref ? '1' : '0'
    if (emscriptenConfig?.stackSizeBytes !== undefined) {
      validateWasmStackSizeBytes(
        emscriptenConfig.stackSizeBytes,
        'napi.wasm.emscripten.stackSizeBytes',
      )
      this.setEnvIfNotExists(
        'NAPI_EMSCRIPTEN_STACK_SIZE',
        String(emscriptenConfig.stackSizeBytes),
      )
    }
    this.envs.NAPI_EMSCRIPTEN_ENVIRONMENT = settings.environment
    for (const [option, env] of [
      ['nodeRawFs', 'NAPI_EMSCRIPTEN_NODERAWFS'],
      ['nodeRawSockets', 'NAPI_EMSCRIPTEN_NODERAWSOCKETS'],
      ['nodeHostEnv', 'NAPI_EMSCRIPTEN_NODE_HOST_ENV'],
    ] as const) {
      const value = emscriptenConfig?.[option]
      if (value !== undefined) {
        this.setEnvIfNotExists(env, value ? '1' : '0')
      }
    }
    if (settings.jspi) {
      debug.warn(
        'napi.wasm.emscripten.jspi is experimental: pair with `-Cpanic=abort` (unwinding across suspended JSPI activations is untested), and note that concurrent suspended activations require per-activation C stacks.',
      )
    }
    this.envs.NAPI_EMSCRIPTEN_JSPI = settings.jspi ? '1' : '0'
    const { initialMemory, maximumMemory } = resolveEmscriptenMemoryBytes(
      this.config.wasm,
    )
    if (initialMemory !== undefined) {
      this.setEnvIfNotExists(
        'NAPI_EMSCRIPTEN_INITIAL_MEMORY',
        String(initialMemory),
      )
    }
    if (maximumMemory !== undefined) {
      this.setEnvIfNotExists(
        'NAPI_EMSCRIPTEN_MAXIMUM_MEMORY',
        String(maximumMemory),
      )
    }

    // napi-build links `<lib>.mjs` + `<lib>.wasm` here; see copyArtifact.
    if (this.cdyLibName) {
      const outDir = this.emscriptenOutDir()
      mkdirSync(outDir, { recursive: true })
      this.envs.NAPI_EMSCRIPTEN_OUT_JS = join(
        outDir,
        `${this.cdyLibName.replace(/-/g, '_')}.mjs`,
      )
      this.envs.NAPI_EMSCRIPTEN_OUT_JS_PACKAGE = this.crate.name
    }
  }

  private setOpenHarmonyEnv() {
    const { OHOS_SDK_PATH, OHOS_SDK_NATIVE } = process.env
    const ndkPath = OHOS_SDK_PATH ? `${OHOS_SDK_PATH}/native` : OHOS_SDK_NATIVE
    // @ts-expect-error
    if (!ndkPath && process.platform !== 'openharmony') {
      debug.warn(
        `${colors.red('OHOS_SDK_PATH')} or ${colors.red('OHOS_SDK_NATIVE')} environment variable is missing`,
      )
      return
    }
    const linkerName = `CARGO_TARGET_${this.cargoTriple.toUpperCase().replace(/-/g, '_')}_LINKER`
    const ranPath = `${ndkPath}/llvm/bin/llvm-ranlib`
    const arPath = `${ndkPath}/llvm/bin/llvm-ar`
    const ccPath = `${ndkPath}/llvm/bin/${this.cargoTriple}-clang`
    const cxxPath = `${ndkPath}/llvm/bin/${this.cargoTriple}-clang++`
    const asPath = `${ndkPath}/llvm/bin/llvm-as`
    const ldPath = `${ndkPath}/llvm/bin/ld.lld`
    const stripPath = `${ndkPath}/llvm/bin/llvm-strip`
    const objDumpPath = `${ndkPath}/llvm/bin/llvm-objdump`
    const objCopyPath = `${ndkPath}/llvm/bin/llvm-objcopy`
    const nmPath = `${ndkPath}/llvm/bin/llvm-nm`
    const binPath = `${ndkPath}/llvm/bin`
    const libPath = `${ndkPath}/llvm/lib`

    this.setEnvIfNotExists('LIBCLANG_PATH', libPath)
    this.setEnvIfNotExists('DEP_ATOMIC', 'clang_rt.builtins')
    this.setEnvIfNotExists(linkerName, ccPath)
    this.setEnvIfNotExists('TARGET_CC', ccPath)
    this.setEnvIfNotExists('TARGET_CXX', cxxPath)
    this.setEnvIfNotExists('TARGET_AR', arPath)
    this.setEnvIfNotExists('TARGET_RANLIB', ranPath)
    this.setEnvIfNotExists('TARGET_AS', asPath)
    this.setEnvIfNotExists('TARGET_LD', ldPath)
    this.setEnvIfNotExists('TARGET_STRIP', stripPath)
    this.setEnvIfNotExists('TARGET_OBJDUMP', objDumpPath)
    this.setEnvIfNotExists('TARGET_OBJCOPY', objCopyPath)
    this.setEnvIfNotExists('TARGET_NM', nmPath)
    this.envs.PATH = `${binPath}${process.platform === 'win32' ? ';' : ':'}${process.env.PATH}`
  }

  private setFeatures() {
    const args = []
    if (this.options.allFeatures && this.options.noDefaultFeatures) {
      throw new Error(
        'Cannot specify --all-features and --no-default-features together',
      )
    }
    if (this.options.allFeatures) {
      args.push('--all-features')
    } else if (this.options.noDefaultFeatures) {
      args.push('--no-default-features')
    }
    if (this.options.features) {
      args.push('--features', ...this.options.features)
    }

    debug('Set features flags: ')
    debug('  %O', args)
    this.args.push(...args)

    return this
  }

  private setBypassArgs() {
    if (this.options.release) {
      this.args.push('--release')
    }

    if (this.options.verbose) {
      this.args.push('--verbose')
    }

    if (this.options.targetDir) {
      this.args.push('--target-dir', this.options.targetDir)
    }

    if (this.options.profile) {
      this.args.push('--profile', this.options.profile)
    }

    if (this.options.manifestPath) {
      this.args.push('--manifest-path', this.options.manifestPath)
    }

    if (this.options.cargoOptions?.length) {
      this.args.push(...this.options.cargoOptions)
    }

    return this
  }

  private async generateIntermediateTypeDefFolder(rustflags: string) {
    const targetRustFlagsEnv = `CARGO_TARGET_${targetToEnvVar(
      this.cargoTriple,
    )}_RUSTFLAGS`
    let folder = getTypeDefCacheFolder({
      targetDir: this.targetDir,
      crateName: this.crate.name,
      manifestPath: this.crate.manifest_path,
      // Watch mode keeps writing intermediate type defs for the whole session
      // without holding the shared-folder lock (see `exec()`), so it keeps a
      // folder of its own per checkout instead of sharing one across them.
      workspaceRoot: this.options.watch
        ? undefined
        : this.metadata.workspace_root,
      targetTriple: this.cargoTriple,
      profile:
        this.options.profile ?? (this.options.release ? 'release' : 'dev'),
      features: this.options.features,
      allFeatures: this.options.allFeatures,
      noDefaultFeatures: this.options.noDefaultFeatures,
      cargoOptions: this.options.cargoOptions,
      rustFlags: {
        RUSTFLAGS: rustflags || undefined,
        CARGO_ENCODED_RUSTFLAGS: process.env.CARGO_ENCODED_RUSTFLAGS,
        CARGO_BUILD_RUSTFLAGS: process.env.CARGO_BUILD_RUSTFLAGS,
        [targetRustFlagsEnv]: process.env[targetRustFlagsEnv],
      },
      cargoProfileEnv: Object.fromEntries(
        Object.entries(process.env).filter(([name]) =>
          name.startsWith('CARGO_PROFILE_'),
        ),
      ),
      cargoConfig: this.getCargoConfigFingerprints(),
      cargoDependencyGraph: getCargoDependencyGraphFingerprint(
        this.metadata,
        this.crate.id,
      ),
    })

    if (!this.options.dtsCache) {
      await mkdirAsync(dirname(folder), { recursive: true })
      folder = await mkdtempAsync(`${folder}-`)
      this.ephemeralTypeDefFolder = folder
    } else {
      await mkdirAsync(folder, { recursive: true })
    }

    return folder
  }

  private getCargoConfigFingerprints(): CargoConfigFingerprint[] {
    const configPaths = new Set<string>()
    const addConfigIfPresent = (path: string) => {
      if (existsSync(path) && statSync(path).isFile()) {
        configPaths.add(canonicalizeNearestExistingPrefix(path))
      }
    }
    const addConfigDirectory = (directory: string) => {
      addConfigIfPresent(join(directory, 'config.toml'))
      addConfigIfPresent(join(directory, 'config'))
    }

    let currentDirectory = canonicalizeNearestExistingPrefix(this.options.cwd)
    while (true) {
      addConfigDirectory(join(currentDirectory, '.cargo'))
      const parentDirectory = dirname(currentDirectory)
      if (parentDirectory === currentDirectory) {
        break
      }
      currentDirectory = parentDirectory
    }

    addConfigDirectory(
      process.env.CARGO_HOME
        ? resolve(this.options.cwd, process.env.CARGO_HOME)
        : join(homedir(), '.cargo'),
    )

    const cargoOptions = this.options.cargoOptions ?? []
    for (let index = 0; index < cargoOptions.length; index++) {
      const option = cargoOptions[index]
      if (option === '--') {
        break
      }
      if (option === '--config') {
        const value = cargoOptions[index + 1]
        if (value) {
          addConfigIfPresent(resolve(this.options.cwd, value))
          index++
        }
      } else if (option.startsWith('--config=')) {
        addConfigIfPresent(
          resolve(this.options.cwd, option.slice('--config='.length)),
        )
      }
    }

    return [...configPaths]
      .sort(compareCodeUnits)
      .map((path) => [
        path,
        createHash('sha256').update(readFileSync(path)).digest('hex'),
      ])
  }

  private postBuild() {
    return withFileSystemReconciliation(this.reconciliationRoot, () =>
      this.postBuildUnlocked(),
    )
  }

  private async postBuildUnlocked() {
    // Resolve symlinks once, under the lock, and stage, write, and commit
    // through that canonical path. If an ancestor symlink of the output
    // directory is retargeted mid-build, the build keeps writing to the tree it
    // locked (and the release reports `ESTALE`) instead of following the
    // symlink into a tree it holds no lock for.
    const finalOutputDir = await canonicalizeReconciliationPath(
      this.requestedOutputDir,
    )
    this.finalOutputDir = finalOutputDir
    this.outputDir = finalOutputDir
    try {
      debug(`Try to create output directory:`)
      debug('  %i', finalOutputDir)
      await mkdirAsync(finalOutputDir, { recursive: true })
      debug(`Output directory created`)
    } catch (e) {
      throw new Error(`Failed to create output directory ${finalOutputDir}`, {
        cause: e,
      })
    }

    const stalePaths =
      this.options.watch || this.options.binaryOnly
        ? new Set<string>()
        : await this.collectStaleBuildOutputPaths()
    const stagingDir = await mkdtempAsync(
      join(dirname(finalOutputDir), `.${basename(finalOutputDir)}.napi-stage-`),
    )
    const outputStart = this.outputs.length
    this.stagedOutputDestinations.clear()
    this.typeDefContent = undefined
    this.typeDefWithTypeImports = undefined
    this.typeDefRenderedHeader = undefined
    this.outputDir = stagingDir

    try {
      const retiredArtifactPaths = new Set<string>()
      const wasmBinaryName = await this.copyArtifact(retiredArtifactPaths)

      // only for cdylib
      if (this.cdyLibName && !this.options.binaryOnly) {
        const idents = await this.generateTypeDef()
        const jsOutput = await this.writeJsBinding(idents)
        const wasmBindingsOutput = await this.writeWasiBinding(
          wasmBinaryName,
          idents,
        )
        const emscriptenBindingsOutput = await this.writeEmscriptenBinding(
          wasmBinaryName,
          idents,
        )
        if (jsOutput) {
          this.outputs.push(jsOutput)
        }
        if (wasmBindingsOutput) {
          this.outputs.push(...wasmBindingsOutput)
        }
        if (emscriptenBindingsOutput) {
          this.outputs.push(...emscriptenBindingsOutput)
        }
      }

      const stagedFiles = await collectFilesRecursively(stagingDir)
      const writes = [
        ...stagedFiles
          .filter((source) => !this.stagedOutputDestinations.has(source))
          .map((source) => ({
            source,
            destination: join(finalOutputDir, relative(stagingDir, source)),
          })),
        ...[...this.stagedOutputDestinations].map(([source, destination]) => ({
          source,
          destination,
        })),
      ]
      const writtenDestinations = new Set(
        writes.map(({ destination }) => destination),
      )
      const removals = [
        ...new Set([...stalePaths, ...retiredArtifactPaths]),
      ].filter((path) => !writtenDestinations.has(path))
      const transactionRoot = commonPathAncestor([
        finalOutputDir,
        ...writtenDestinations,
        ...removals,
      ])
      await commitFileSystemTransaction(transactionRoot, writes, removals)
      // The lock does not cover every symlink on the way to the output
      // directory. If one was retargeted mid-build, the requested spelling no
      // longer leads to the tree that was written, so report the written paths.
      const keepRequestedSpelling =
        (await canonicalizeReconciliationPath(this.requestedOutputDir)) ===
        finalOutputDir

      const committedOutputs = this.outputs
        .slice(outputStart)
        .map((output) => ({
          ...output,
          // Report outputs in the requested spelling, as before pinning.
          path: this.toRequestedOutputPath(
            this.stagedOutputDestinations.get(output.path) ??
              join(finalOutputDir, relative(stagingDir, output.path)),
            keepRequestedSpelling,
          ),
        }))
      this.outputs.splice(
        outputStart,
        this.outputs.length - outputStart,
        ...committedOutputs,
      )
      return this.outputs
    } catch (error) {
      this.outputs.splice(outputStart)
      throw error
    } finally {
      this.outputDir = finalOutputDir
      this.stagedOutputDestinations.clear()
      await rm(stagingDir, { force: true, recursive: true })
    }
  }

  private async copyArtifact(retiredArtifactPaths: Set<string>) {
    const [srcName, destName, wasmBinaryName] = this.getArtifactNames()
    if (!srcName || !destName) {
      return
    }

    const profile = this.getArtifactProfile()
    // Under `cargo zigbuild` the artifact lives under the part of
    // `--target` before the first dot (`this.cargoTriple`), since the suffix
    // only pins zig's libc/ABI version.
    const src = join(this.targetDir, this.cargoTriple, profile, srcName)
    debug(`Copy artifact from: [${src}]`)
    const dest = join(this.outputDir, destName)
    const isWasm = dest.endsWith('.wasm')
    const debugDest = isWasm
      ? dest.replace(/\.wasm$/, '.debug.wasm')
      : undefined
    let artifactReplaced = false

    try {
      debug('Copy artifact to:')
      debug('  %i', dest)
      if (isWasm && this.target.platform === 'emscripten') {
        // emcc writes both files next to NAPI_EMSCRIPTEN_OUT_JS (set in
        // setEmscriptenEnv); Cargo's uplifted `<profile>/<lib>.wasm` is not
        // the linked output.
        const cdyLib = this.cdyLibName!.replace(/-/g, '_')
        const outDir = this.emscriptenOutDir()
        const wasmSrc = join(outDir, `${cdyLib}.wasm`)
        const glueSrc = join(outDir, `${cdyLib}.mjs`)
        for (const file of [wasmSrc, glueSrc]) {
          if (!existsSync(file)) {
            throw new Error(
              `Emscripten output ${file} not found. Ensure napi_build::setup() runs in build.rs.`,
            )
          }
        }
        // Like the WASI flow: a build with debug info ships the module
        // without DWARF and names, and keeps the full one as `.debug.wasm`.
        const wasmBinary = await readFileAsync(wasmSrc)
        const releaseWasmBinary = removeWasmCustomSection(
          wasmBinary,
          isWasmDebugSection,
        )
        if (releaseWasmBinary === wasmBinary) {
          await copyFileAtomic(wasmSrc, dest)
          retiredArtifactPaths.add(
            join(
              this.finalOutputDir,
              destName.replace(/\.wasm$/, '.debug.wasm'),
            ),
          )
        } else {
          await writeFileAtomic(debugDest!, wasmBinary)
          await writeFileAtomic(dest, releaseWasmBinary)
        }
        artifactReplaced = true
        const glueDest = dest.replace(/\.wasm$/, '.mjs')
        const rawGlue = await readFileAsync(glueSrc, 'utf8')
        const supportsBrowser = emscriptenEnvironmentSupportsBrowser(
          this.resolveEmscriptenSettings().environment,
        )
        const patchedGlue = patchEmscriptenGlueJs(
          rawGlue,
          basename(wasmSrc),
          destName,
          (message) => {
            // Pages and workers have no `setImmediate`, so an unpatched glue
            // would fail there on first use.
            if (supportsBrowser) throw new Error(message)
            debug.warn(message)
          },
        )
        await writeFileAtomic(glueDest, patchedGlue, 'utf8')
        this.outputs.push({
          kind: 'js',
          path: glueDest,
        })
      } else if (isWasm) {
        const { ModuleConfig } = await import('@napi-rs/wasm-tools')
        let hasDebugArtifact = false
        debug('Generate debug wasm module')
        try {
          const debugWasmBinary = removeWasmCustomSection(
            new ModuleConfig()
              .generateDwarf(true)
              .generateNameSection(true)
              .generateProducersSection(true)
              .preserveCodeTransform(true)
              .strictValidate(false)
              .parse(await readFileAsync(src))
              .emitWasm(true),
            'build_id',
          )
          await writeFileAtomic(debugDest!, debugWasmBinary)
          hasDebugArtifact = true
          debug('Generate release wasm module')
          const releaseWasmBinary = removeWasmCustomSection(
            new ModuleConfig()
              .generateDwarf(false)
              .generateNameSection(false)
              .generateProducersSection(false)
              .preserveCodeTransform(false)
              .strictValidate(false)
              .onlyStableFeatures(false)
              .parse(debugWasmBinary)
              .emitWasm(false),
            'build_id',
          )
          await writeFileAtomic(dest, releaseWasmBinary)
          artifactReplaced = true
        } catch (e) {
          debug.warn(
            `Failed to generate debug wasm module: ${(e as any).message ?? e}`,
          )
          await this.unlinkIfExists(debugDest!)
          hasDebugArtifact = false
          await copyFileAtomic(src, dest)
          artifactReplaced = true
          // Retire any previous `.debug.wasm` from the final output directory
          // once this fallback `.wasm` passes verification and commits.
          retiredArtifactPaths.add(
            join(
              this.finalOutputDir,
              destName.replace(/\.wasm$/, '.debug.wasm'),
            ),
          )
        }
        if (this.target.platform === 'wasi') {
          const hasThreads = wasiTargetHasThreads(this.target)
          const resolvedStack =
            this.resolvedWasmStackSize ??
            resolveWasmStackSize(
              this.config.wasm,
              hasThreads,
              process.env.NAPI_WASI_STACK_SIZE,
            )
          const resolvedMemory = resolveWasmMemory(this.config.wasm, hasThreads)
          const initialMemorySource =
            !hasThreads &&
            this.config.wasm?.threadlessInitialMemory !== undefined
              ? 'napi.wasm.threadlessInitialMemory'
              : 'napi.wasm.initialMemory'
          const verifyOptions: VerifyWasiReactorOptions = {
            expectedStackSizeBytes: resolvedStack.stackSizeBytes,
            stackSizeSource: resolvedStack.source,
            initialMemoryPages: resolvedMemory.initialMemory,
            initialMemorySource,
            maximumMemoryPages: resolvedMemory.maximumMemory,
          }
          await verifyWasiReactor(dest, verifyOptions)
          if (hasDebugArtifact && debugDest) {
            await verifyWasiReactor(debugDest, verifyOptions)
          }
        }
      } else {
        await copyFileAtomic(src, dest)
        artifactReplaced = true
        // OpenHarmony devices refuse to load unsigned `.so` files, so inject
        // the fs-verity `.codesign` self-signature unless `--no-ohos-sign`.
        if (
          this.target.platform === 'openharmony' &&
          this.options.ohosSign !== false
        ) {
          debug('Self-signing OpenHarmony artifact:')
          debug('  %i', dest)
          try {
            // Force mode: the OHOS SDK linker can already self-sign artifacts
            // when its opt-in code-signing is enabled — strip that signature
            // and re-sign rather than failing on the existing `.codesign`
            // section.
            signFileAtomic(dest, true)
            // Re-verify the signature we just wrote so a corrupt or
            // mis-injected `.codesign` section is surfaced immediately.
            const { ok, reason } = checkSelfsign(readFileSync(dest))
            if (!ok) {
              debug.warn(
                `OpenHarmony self-sign verification failed: ${dest}: ${reason}`,
              )
            }
          } catch (e) {
            // Self-signing is best-effort: HarmonyOS only ships on aarch64,
            // and the algorithm (like the official binary-sign-tool) is only
            // exercised against aarch64 artifacts — warn instead of failing
            // the whole build when e.g. an x86_64 artifact cannot be signed.
            // signElf rejects before writing anything, so `dest` still holds
            // the copied artifact.
            debug.warn(
              `Skip OpenHarmony self-signing: ${dest}: ${(e as Error).message}`,
            )
          }
        }
      }
      this.outputs.push({
        kind: dest.endsWith('.node') ? 'node' : isWasm ? 'wasm' : 'exe',
        path: dest,
      })
      return wasmBinaryName ? join(this.outputDir, wasmBinaryName) : null
    } catch (e) {
      if (artifactReplaced) {
        await Promise.all(
          [dest, debugDest]
            .filter((path): path is string => path !== undefined)
            .map((path) => this.unlinkIfExists(path)),
        )
      }
      throw new Error('Failed to copy artifact', { cause: e })
    }
  }

  private getArtifactNames() {
    if (this.cdyLibName) {
      const cdyLib = this.cdyLibName.replace(/-/g, '_')
      // When building a wasi target, name the wasm artifact after the flavor
      // being built (two wasi flavors may be declared side by side); for
      // non-wasi builds fall back to the first declared wasi target so the
      // loader set can still be regenerated deterministically.
      const wasiTarget =
        this.target.platform === 'wasi'
          ? this.target
          : this.config.targets.find((t) => t.platform === 'wasi')

      const srcName =
        this.target.platform === 'darwin'
          ? `lib${cdyLib}.dylib`
          : this.target.platform === 'win32'
            ? `${cdyLib}.dll`
            : isWasmArtifact(this.target)
              ? `${cdyLib}.wasm`
              : `lib${cdyLib}.so`

      const destName = createArtifactDestinationName(
        this.config.binaryName,
        this.target,
        srcName,
        this.options.platform ?? false,
      )

      const wasmTarget =
        this.target.platform === 'emscripten' ? this.target : wasiTarget

      return [
        srcName,
        destName,
        wasmTarget
          ? `${this.config.binaryName}.${wasmTarget.platformArchABI}.wasm`
          : null,
      ]
    } else if (this.binName) {
      const srcName =
        this.target.platform === 'win32' ? `${this.binName}.exe` : this.binName

      return [srcName, srcName]
    }

    return []
  }

  private async generateTypeDef() {
    const typeDefDir = this.envs.NAPI_TYPE_DEF_TMP_FOLDER
    if (!this.enableTypeDef) {
      return []
    }

    // Declare the loader export only for builds that actually emit a loader:
    // the native root loader (`--platform` without `--no-js-binding`) or a WASI
    // flavor loader set this build writes. Whether the root loader is written
    // also depends on the exports typegen is about to produce, so the decision
    // travels as a predicate — see `bindingTargetDeclarationPredicate`.
    const declareBindingTarget = bindingTargetDeclarationPredicate({
      rootLoaderCandidate:
        Boolean(this.options.platform) && !this.options.noJsBinding,
      // the same fallback list `writeJsBinding` is handed
      hasWasiFallback: this.declaredWasiFlavors().length > 0,
      emitsWasmLoader: await this.willEmitWasmLoader(),
    })

    const { exports, dts, dtsWithTypeImports, header } = await generateTypeDef({
      typeDefDir,
      noDtsHeader: this.options.noDtsHeader,
      dtsHeader: this.options.dtsHeader,
      configDtsHeader: this.config.dtsHeader,
      configDtsHeaderFile: this.config.dtsHeaderFile,
      constEnum: this.options.constEnum ?? this.config.constEnum,
      runtimeStringEnum:
        this.options.runtimeStringEnum ?? this.config.runtimeStringEnum,
      cwd: this.options.cwd,
      declareBindingTarget,
    })
    // The name is reserved exactly when a loader reports it and this file
    // declares it — one condition, so ask the one predicate. A build that emits
    // no loader (no `--platform`, or `--no-js`, with no WASI loader set
    // regenerated) declares nothing, and must keep accepting an addon export of
    // this name the way every release before the export did.
    if (declareBindingTarget(exports)) {
      assertBindingTargetIdentFree(exports)
    }
    this.typeDefContent = dts
    this.typeDefWithTypeImports = dtsWithTypeImports
    this.typeDefRenderedHeader = header

    if (!this.options.noRootDts) {
      const typeDefRelativePath = this.options.dts ?? 'index.d.ts'
      const finalDest = await this.resolveFinalOutputPath(typeDefRelativePath)
      const dest = this.getStagedOutputPath(finalDest)

      try {
        debug('Writing type def to:')
        debug('  %i', dest)
        assertWritableOutputDestination(finalDest)
        await mkdirAsync(dirname(dest), { recursive: true })
        await writeFileAtomic(dest, dts, 'utf-8')
      } catch (e) {
        throw new Error(`Failed to write type def file ${dest}`, { cause: e })
      }

      // The file is written unconditionally above, so track it whenever this
      // build filled it. Runtime exports are one reason it has content; the
      // `__napiBindingTarget` declaration is another, and a crate that registers
      // everything from a `#[napi(module_exports)]` hook has only the second.
      // `--pipe` (`cli/src/commands/build.ts`) and the `NapiCli.build` return
      // value see registered outputs only.
      if (dts.length > 0) {
        this.outputs.push({ kind: 'dts', path: dest })
      }
    }

    return exports
  }

  /**
   * Resolve a user-given output path, such as `--dts`, against the requested
   * output directory before pinning it. A path inside the output directory
   * lands in the pinned tree; a path that leaves it is pinned on its own, so it
   * keeps the destination it had before the output directory was pinned.
   */
  private async resolveFinalOutputPath(path: string) {
    const requestedPath = join(this.requestedOutputDir, path)
    const relativePath = relative(this.requestedOutputDir, requestedPath)
    if (!isOutsideRelativePath(relativePath)) {
      return join(this.finalOutputDir, relativePath)
    }
    const finalPath = await canonicalizeReconciliationPath(requestedPath)
    this.requestedOutputPaths.set(finalPath, requestedPath)
    return finalPath
  }

  /** Spell a pinned destination the way it was requested, as before pinning. */
  private toRequestedOutputPath(
    finalPath: string,
    keepRequestedSpelling = true,
  ) {
    if (!keepRequestedSpelling) {
      return finalPath
    }
    const requestedPath = this.requestedOutputPaths.get(finalPath)
    if (requestedPath) {
      return requestedPath
    }
    const relativePath = relative(this.finalOutputDir, finalPath)
    return isOutsideRelativePath(relativePath)
      ? finalPath
      : join(this.requestedOutputDir, relativePath)
  }

  private getStagedOutputPath(finalPath: string) {
    if (this.outputDir === this.finalOutputDir) {
      return finalPath
    }
    const relativePath = relative(this.finalOutputDir, finalPath)
    if (
      relativePath !== '..' &&
      !relativePath.startsWith(`..${sep}`) &&
      !isAbsolute(relativePath)
    ) {
      return join(this.outputDir, relativePath)
    }
    const stagedPath = join(
      this.outputDir,
      '.napi-external',
      createHash('sha256').update(finalPath).digest('hex'),
    )
    this.stagedOutputDestinations.set(stagedPath, finalPath)
    return stagedPath
  }

  /**
   * `platformArchABI`s of every WASI flavor this build's loaders can reference,
   * in fallback preference order (threaded first). The generated root loader
   * also lets consumers pin one exact declared flavor with
   * NAPI_RS_WASI_FLAVOR.
   */
  private declaredWasiFlavors(): string[] {
    const declaredWasiTargets = this.config.targets.filter(
      (t) => t.platform === 'wasi',
    )
    // A direct `napi build --target wasm32-wasip1` (or any wasi triple) must
    // participate even when the config does not declare that target —
    // `writeWasiBinding` emits its loader set, so the index chain has to
    // reference the same flavor.
    if (
      this.target.platform === 'wasi' &&
      !declaredWasiTargets.some(
        (t) => t.platformArchABI === this.target.platformArchABI,
      )
    ) {
      declaredWasiTargets.push(this.target)
    }
    return [
      ...new Set(
        [
          ...declaredWasiTargets.filter(wasiTargetHasThreads),
          ...declaredWasiTargets.filter((t) => !wasiTargetHasThreads(t)),
        ].map((t) => t.platformArchABI),
      ),
    ]
  }

  private async writeJsBinding(idents: string[]) {
    // No reserved-name check here: it belongs to the decision that emits the
    // declaration, which lives in `generateTypeDef` above. `writeJsBinding`
    // runs for every cdylib build, including the ones that write no loader.
    const wasiFlavors = this.declaredWasiFlavors()
    // A loader outside the output directory keeps its lexical destination.
    const jsBindingPath = await this.resolveFinalOutputPath(
      this.options.jsBinding ?? 'index.js',
    )
    return writeJsBinding({
      platform: this.options.platform,
      noJsBinding: this.options.noJsBinding,
      idents,
      jsBinding: isOutsideRelativePath(
        relative(this.finalOutputDir, jsBindingPath),
      )
        ? relative(this.outputDir, jsBindingPath)
        : this.options.jsBinding,
      format: this.options.format,
      binaryName: this.config.binaryName,
      packageName: this.options.jsPackageName ?? this.config.packageName,
      version: process.env.npm_new_version ?? this.config.packageJson.version,
      outputDir: this.outputDir,
      wasiFlavors,
      fallbackBinding: normalizeFallbackBinding(this.config.fallbackBinding),
    })
  }

  private async writeWasiBinding(
    distFileName: string | undefined | null,
    idents: string[],
  ) {
    if (distFileName) {
      const { dir } = parse(distFileName)
      // A WASI build owns the export/declaration metadata for its flavor.
      // Non-WASI builds use that metadata to regenerate declared loader sets
      // without substituting the native surface. Legacy flavor files without
      // metadata remain untouched. Two triples mapping to the same
      // `platformArchABI` (e.g. `wasm32-wasip1-threads` and
      // `wasm32-wasi-preview1-threads`) describe the same artifact set, so
      // dedupe on it.
      const wasiTargets: Target[] = []
      const seen = new Set<string>()
      const declaredWasiTargets =
        this.target.platform === 'wasi'
          ? [this.target]
          : this.config.targets.filter((t) => t.platform === 'wasi')
      for (const wasiTarget of declaredWasiTargets) {
        if (seen.has(wasiTarget.platformArchABI)) {
          continue
        }
        seen.add(wasiTarget.platformArchABI)
        wasiTargets.push(wasiTarget)
      }
      const outputs: Output[] = []
      const metadataByFlavor = new Map<string, WasiBindingMetadata>()
      for (const wasiTarget of wasiTargets) {
        const metadata =
          this.target.platform === 'wasi' &&
          wasiTarget.platformArchABI === this.target.platformArchABI
            ? { exports: idents }
            : await this.readExistingWasiBindingMetadata(wasiTarget)
        if (!metadata) {
          continue
        }
        metadataByFlavor.set(wasiTarget.platformArchABI, metadata)
        outputs.push(
          ...(await this.writeWasiBindingForTarget(wasiTarget, dir, metadata)),
        )
      }
      if (wasiTargets.length > 0) {
        // The browser entry re-exports a single flavor: the non-threaded one
        // when declared (browser environments without cross-origin isolation
        // cannot use the threaded flavor). An explicit WASI build target is
        // authoritative, even when package config declares another flavor.
        const browserFlavor = selectWasiBrowserTarget(
          this.target,
          this.config.targets,
          wasiTargets,
        )
        const browserEntryPath = join(dir, 'browser.js')
        const browserMetadata = metadataByFlavor.get(
          browserFlavor.platformArchABI,
        )
        if (browserMetadata) {
          await writeFileAtomic(
            browserEntryPath,
            createWasiBrowserEntry(
              this.config.packageName,
              browserFlavor.platformArchABI,
              browserMetadata.exports,
            ),
          )
          outputs.push({ kind: 'js', path: browserEntryPath })
        } else {
          const existingBrowserEntryPath = join(
            this.finalOutputDir,
            'browser.js',
          )
          if (await fileExists(existingBrowserEntryPath)) {
            await copyFileAtomic(existingBrowserEntryPath, browserEntryPath)
            outputs.push({ kind: 'js', path: browserEntryPath })
          }
        }
      }
      return outputs
    }
    return []
  }

  private async writeWasiBindingForTarget(
    wasiTarget: Target,
    dir: string,
    metadata: WasiBindingMetadata,
  ): Promise<Output[]> {
    const { exports: idents } = metadata
    const asyncRuntime = this.config.wasm?.asyncRuntime === true
    const hostContract = checkAsyncRuntimeHostContract({
      idents,
      asyncRuntime,
      typeDefAvailable: this.enableTypeDef,
      packageName: this.config.packageName,
    })
    if (hostContract.error) {
      throw new Error(hostContract.error)
    }
    if (hostContract.warning) {
      debug.warn(hostContract.warning)
    }
    const hasThreads = wasiTargetHasThreads(wasiTarget)
    const { initialMemory, maximumMemory } = resolveWasmMemory(
      this.config.wasm,
      hasThreads,
    )
    const loaderSuffix = wasiLoaderSuffix(wasiTarget.platformArchABI)
    // the wasm file stem referenced from inside the loaders
    const name = `${this.config.binaryName}.${wasiTarget.platformArchABI}`
    const bindingPath = join(
      dir,
      `${this.config.binaryName}.${loaderSuffix}.cjs`,
    )
    const browserBindingPath = join(
      dir,
      `${this.config.binaryName}.${loaderSuffix}-browser.js`,
    )
    const bindingTypeDefPath = join(
      dir,
      `${this.config.binaryName}.${loaderSuffix}.d.cts`,
    )
    // A flavor's own export list, not the root type-def's: this is reached only
    // once `writeWasiBinding` has metadata for the flavor, i.e. only when this
    // loader set really is written. The root-side check lives in
    // `Builder.generateTypeDef`, gated on the same predicate as the
    // declaration — do not re-add an unconditional one here or there.
    assertBindingTargetIdentFree(idents)
    // No stamp here. `createWasiBinding` emits the only one, inside the
    // initialization `try` that rolls the environment back — both the guard and
    // the assignment can throw, and neither may escape past that boundary. The
    // assignment there is what `cjs-module-lexer` reads, so this tail stays
    // purely declarative.
    const exportsCode = [
      `module.exports = __napiModule.exports`,
      ...idents.map(
        (ident) => `module.exports.${ident} = __napiModule.exports.${ident}`,
      ),
    ].join('\n')
    await writeFileAtomic(
      bindingPath,
      createWasiArtifactMetadata(
        this.options.platform && !this.options.noJsBinding
          ? (this.options.jsBinding ?? 'index.js')
          : null,
        this.config.binaryName,
        idents,
      ) +
        createWasiBinding(
          name,
          this.config.packageName,
          initialMemory,
          maximumMemory,
          hasThreads,
          wasiTarget.platformArchABI,
          `${this.config.binaryName}.${wasiTarget.platformArchABI}`,
          asyncRuntime,
        ) +
        exportsCode +
        '\n',
      'utf8',
    )
    await writeFileAtomic(
      browserBindingPath,
      createWasiBrowserBinding(
        name,
        initialMemory,
        maximumMemory,
        this.config.wasm?.browser?.fs,
        this.config.wasm?.browser?.asyncInit,
        this.config.wasm?.browser?.buffer,
        this.config.wasm?.browser?.errorEvent,
        hasThreads,
        wasiTarget.platformArchABI,
        asyncRuntime,
      ) +
        `export default __napiModule.exports\n` +
        idents
          .map(
            (ident) => `export const ${ident} = __napiModule.exports.${ident}`,
          )
          .join('\n') +
        '\n',
      'utf8',
    )
    let bindingTypeDef = metadata.bindingTypeDef
    if (bindingTypeDef === undefined) {
      const finalSourceTypeDefPath = await this.resolveFinalOutputPath(
        this.options.dts ?? 'index.d.ts',
      )
      const sourceTypeDef = this.enableTypeDef
        ? (this.typeDefContent ?? '')
        : `${DEFAULT_TYPE_DEF_HEADER}
declare const binding: Record<string, unknown>
export = binding
`
      const selectedSourceTypeDef =
        !hasThreads &&
        this.config.wasm?.browser?.buffer === true &&
        this.typeDefWithTypeImports
          ? this.typeDefWithTypeImports
          : sourceTypeDef
      bindingTypeDef = this.enableTypeDef
        ? prepareWasiBindingTypeDef(
            selectedSourceTypeDef,
            finalSourceTypeDefPath,
            join(
              this.finalOutputDir,
              relative(this.outputDir, bindingTypeDefPath),
            ),
            hasThreads,
            this.config.packageJson.type,
          )
        : hasThreads
          ? selectedSourceTypeDef
          : removeNodeStreamWebTypeImports(selectedSourceTypeDef)
    }
    // This flavor's loaders report a compile-time-fixed identity, so this file
    // declares that one literal: the root entry's union exists only for
    // `NAPI_RS_NATIVE_LIBRARY_PATH`, which no flavor loader reads. On the fresh
    // path that narrows the union inherited from the root `index.d.ts`; on the
    // preserved path it refreshes a file kept from an earlier build, which may
    // predate the `__napiBindingTarget` export the loader written above carries.
    bindingTypeDef = ensureBindingTargetDeclaration(
      bindingTypeDef,
      wasiTarget.platformArchABI,
      this.typeDefRenderedHeader,
    )
    await writeFileAtomic(bindingTypeDefPath, bindingTypeDef, 'utf8')
    const outputs: Output[] = [
      { kind: 'js', path: bindingPath },
      { kind: 'js', path: browserBindingPath },
      { kind: 'dts', path: bindingTypeDefPath },
    ]
    if (hasThreads) {
      // worker scripts are only referenced by the threaded loaders
      const workerPath = join(dir, 'wasi-worker.mjs')
      const browserWorkerPath = join(dir, 'wasi-worker-browser.mjs')
      await writeFileAtomic(workerPath, WASI_WORKER_TEMPLATE, 'utf8')
      await writeFileAtomic(
        browserWorkerPath,
        createWasiBrowserWorkerBinding(
          this.config.wasm?.browser?.fs ?? false,
          this.config.wasm?.browser?.errorEvent ?? false,
        ),
        'utf8',
      )
      outputs.push(
        { kind: 'js', path: workerPath },
        { kind: 'js', path: browserWorkerPath },
      )
    } else {
      // the deferred workerd-safe loader only exists for non-threaded flavors
      const deferredBindingPath = join(
        dir,
        `${this.config.binaryName}.${loaderSuffix}-deferred.js`,
      )
      const deferredTypeDefPath = join(
        dir,
        `${this.config.binaryName}.${loaderSuffix}-deferred.d.ts`,
      )
      await writeFileAtomic(
        deferredBindingPath,
        createWasiDeferredBrowserBinding(
          name,
          initialMemory,
          maximumMemory,
          this.config.wasm?.browser?.buffer,
          wasiTarget.platformArchABI,
          asyncRuntime,
        ),
        'utf8',
      )
      await writeFileAtomic(
        deferredTypeDefPath,
        createWasiDeferredBindingTypeDef(
          `./${this.config.binaryName}.${loaderSuffix}.cjs`,
          this.enableTypeDef,
          wasiTarget.platformArchABI,
        ),
        'utf8',
      )
      outputs.push(
        { kind: 'js', path: deferredBindingPath },
        { kind: 'dts', path: deferredTypeDefPath },
      )
    }
    return outputs
  }

  private async writeEmscriptenBinding(
    distFileName: string | undefined | null,
    idents: string[],
  ): Promise<Output[]> {
    if (!distFileName || this.target.platform !== 'emscripten') {
      return []
    }
    const { dir } = parse(distFileName)
    const asyncRuntime = this.config.wasm?.asyncRuntime === true
    const hostContract = checkAsyncRuntimeHostContract({
      idents,
      asyncRuntime,
      typeDefAvailable: this.enableTypeDef,
      packageName: this.config.packageName,
    })
    if (hostContract.error) {
      throw new Error(hostContract.error)
    }
    if (hostContract.warning) {
      debug.warn(hostContract.warning)
    }

    const platformArchABI = this.target.platformArchABI
    const wasmFileStem = `${this.config.binaryName}.${platformArchABI}`
    const layout = emscriptenPackageLayout(
      this.config.binaryName,
      platformArchABI,
      emscriptenEnvironmentSupportsBrowser(
        this.resolveEmscriptenSettings().environment,
      ),
    )

    const nodeBindingPath = join(dir, layout.loader)
    const deferredBindingPath = join(dir, layout.deferred)
    const deferredTypeDefPath = join(dir, layout.deferredTypeDef)
    const bindingTypeDefPath = join(dir, layout.loaderTypeDef)

    await writeFileAtomic(
      nodeBindingPath,
      createEmscriptenNodeBinding(
        wasmFileStem,
        idents,
        platformArchABI,
        asyncRuntime,
      ),
      'utf8',
    )
    const browserBindingPath = layout.browser && join(dir, layout.browser)
    if (browserBindingPath) {
      await writeFileAtomic(
        browserBindingPath,
        createEmscriptenBrowserBinding(
          wasmFileStem,
          idents,
          platformArchABI,
          asyncRuntime,
        ),
        'utf8',
      )
    }
    await writeFileAtomic(
      deferredBindingPath,
      createEmscriptenDeferredBinding(
        wasmFileStem,
        platformArchABI,
        asyncRuntime,
      ),
      'utf8',
    )
    await writeFileAtomic(
      deferredTypeDefPath,
      createEmscriptenDeferredBindingTypeDef(
        `./${layout.loader}`,
        this.enableTypeDef,
        platformArchABI,
      ),
      'utf8',
    )

    const sourceTypeDef = this.enableTypeDef
      ? (this.typeDefContent ?? '')
      : `${DEFAULT_TYPE_DEF_HEADER}
declare const binding: Record<string, unknown>
export default binding
`
    const strippedTypeDef = removeNodeStreamWebTypeImports(sourceTypeDef)
    const rebasedTypeDef = this.enableTypeDef
      ? rebaseDeclarationSpecifiers(
          strippedTypeDef,
          join(this.finalOutputDir, this.options.dts ?? 'index.d.ts'),
          join(
            this.finalOutputDir,
            relative(this.outputDir, bindingTypeDefPath),
          ),
        )
      : strippedTypeDef
    const bindingTypeDef = appendEmscriptenLoaderDeclarations(
      ensureBindingTargetDeclaration(
        rebasedTypeDef,
        platformArchABI,
        this.typeDefRenderedHeader,
      ),
      `./${basename(nodeBindingPath)}`,
      platformArchABI,
    )
    await writeFileAtomic(bindingTypeDefPath, bindingTypeDef, 'utf8')

    const outputs: Output[] = [
      { kind: 'js', path: nodeBindingPath },
      ...(browserBindingPath
        ? [{ kind: 'js' as const, path: browserBindingPath }]
        : []),
      { kind: 'js', path: deferredBindingPath },
      { kind: 'dts', path: deferredTypeDefPath },
      { kind: 'dts', path: bindingTypeDefPath },
    ]

    return outputs
  }

  private setEnvIfNotExists(env: string, value: string) {
    if (!process.env[env]) {
      this.envs[env] = value
    }
  }
}

export interface WasiBinaryMemoryInfo {
  memoryMinPages?: number
  stackPointer?: number
  importsStackPointer: boolean
}

function readBoundedU32(
  bytes: Uint8Array,
  start: number,
  end: number,
): { value: number; nextOffset: number } | undefined {
  let value = 0
  let shift = 0
  let offset = start
  while (offset < end && shift <= 28) {
    const byte = bytes[offset++]
    value += (byte & 0x7f) * 2 ** shift
    if ((byte & 0x80) === 0) {
      if (shift === 28 && (byte & 0x70) !== 0) {
        return undefined
      }
      return { value, nextOffset: offset }
    }
    shift += 7
  }
  return undefined
}

function skipBoundedU64(
  bytes: Uint8Array,
  start: number,
  end: number,
): number | undefined {
  let offset = start
  for (let i = 0; i < 10 && offset < end; i++) {
    const byte = bytes[offset++]
    if ((byte & 0x80) === 0) {
      return offset
    }
  }
  return undefined
}

function readBoundedI32(
  bytes: Uint8Array,
  start: number,
  end: number,
): { value: number; nextOffset: number } | undefined {
  let value = 0
  let shift = 0
  let offset = start
  while (offset < end && shift <= 28) {
    const byte = bytes[offset++]
    value |= (byte & 0x7f) << shift
    if ((byte & 0x80) === 0) {
      if (shift === 28) {
        const signBit = (byte & 0x08) !== 0
        const upperBits = byte & 0x70
        if (signBit ? upperBits !== 0x70 : upperBits !== 0x00) {
          return undefined
        }
      } else if ((byte & 0x40) !== 0) {
        value |= ~0 << (shift + 7)
      }
      return { value: value | 0, nextOffset: offset }
    }
    shift += 7
  }
  return undefined
}

function readBoundedUtf8(
  bytes: Uint8Array,
  start: number,
  end: number,
): { value: string; nextOffset: number } | undefined {
  const len = readBoundedU32(bytes, start, end)
  if (!len) {
    return undefined
  }
  const strEnd = len.nextOffset + len.value
  if (strEnd > end) {
    return undefined
  }
  return {
    value: Buffer.from(bytes.subarray(len.nextOffset, strEnd)).toString('utf8'),
    nextOffset: strEnd,
  }
}

function skipBoundedLimits(
  bytes: Uint8Array,
  start: number,
  end: number,
): number | undefined {
  if (start >= end) {
    return undefined
  }
  const flags = bytes[start]
  let pos = start + 1
  const is64 = (flags & 0x04) !== 0
  if (is64) {
    const afterMin = skipBoundedU64(bytes, pos, end)
    if (afterMin === undefined) {
      return undefined
    }
    pos = afterMin
    if ((flags & 0x01) !== 0) {
      return skipBoundedU64(bytes, pos, end)
    }
    return pos
  }
  const min = readBoundedU32(bytes, pos, end)
  if (!min) {
    return undefined
  }
  pos = min.nextOffset
  if ((flags & 0x01) !== 0) {
    const max = readBoundedU32(bytes, pos, end)
    if (!max) {
      return undefined
    }
    pos = max.nextOffset
  }
  return pos
}

export function inspectWasiBinaryMemory(
  bytes: Uint8Array,
): WasiBinaryMemoryInfo {
  if (
    bytes.length < 8 ||
    bytes[0] !== 0x00 ||
    bytes[1] !== 0x61 ||
    bytes[2] !== 0x73 ||
    bytes[3] !== 0x6d ||
    bytes[4] !== 0x01 ||
    bytes[5] !== 0x00 ||
    bytes[6] !== 0x00 ||
    bytes[7] !== 0x00
  ) {
    return {
      memoryMinPages: undefined,
      stackPointer: undefined,
      importsStackPointer: false,
    }
  }

  let offset = 8
  let importsStackPointer = false
  let memoryMinPages: number | undefined
  let stackPointer: number | undefined

  while (offset < bytes.length) {
    const sectionId = bytes[offset++]
    const sectionSize = readBoundedU32(bytes, offset, bytes.length)
    if (!sectionSize) {
      break
    }
    const sectionStart = sectionSize.nextOffset
    const sectionEnd = sectionStart + sectionSize.value
    if (sectionEnd > bytes.length) {
      break
    }

    if (sectionId === 2) {
      // Import section
      const count = readBoundedU32(bytes, sectionStart, sectionEnd)
      if (count) {
        let pos = count.nextOffset
        for (let i = 0; i < count.value; i++) {
          const mod = readBoundedUtf8(bytes, pos, sectionEnd)
          if (!mod) break
          const field = readBoundedUtf8(bytes, mod.nextOffset, sectionEnd)
          if (!field) break
          pos = field.nextOffset
          if (pos >= sectionEnd) break
          const kind = bytes[pos++]
          if (kind === 0) {
            const typeIdx = readBoundedU32(bytes, pos, sectionEnd)
            if (!typeIdx) break
            pos = typeIdx.nextOffset
          } else if (kind === 1) {
            if (pos >= sectionEnd) break
            pos += 1
            const nextPos = skipBoundedLimits(bytes, pos, sectionEnd)
            if (nextPos === undefined) break
            pos = nextPos
          } else if (kind === 2) {
            if (pos >= sectionEnd) break
            const flags = bytes[pos++]
            if ((flags & 0x04) !== 0) {
              const afterMin = skipBoundedU64(bytes, pos, sectionEnd)
              if (afterMin === undefined) break
              pos = afterMin
              if ((flags & 0x01) !== 0) {
                const afterMax = skipBoundedU64(bytes, pos, sectionEnd)
                if (afterMax === undefined) break
                pos = afterMax
              }
            } else {
              const min = readBoundedU32(bytes, pos, sectionEnd)
              if (!min) break
              pos = min.nextOffset
              if (mod.value === 'env' && field.value === 'memory') {
                memoryMinPages = min.value
              }
              if ((flags & 0x01) !== 0) {
                const max = readBoundedU32(bytes, pos, sectionEnd)
                if (!max) break
                pos = max.nextOffset
              }
            }
          } else if (kind === 3) {
            if (pos + 2 > sectionEnd) break
            if (mod.value === 'env' && field.value === '__stack_pointer') {
              importsStackPointer = true
            }
            pos += 2
          } else if (kind === 4) {
            if (pos >= sectionEnd) break
            pos += 1
            const typeIdx = readBoundedU32(bytes, pos, sectionEnd)
            if (!typeIdx) break
            pos = typeIdx.nextOffset
          } else {
            break
          }
        }
      }
    } else if (sectionId === 6) {
      // Global section (defined globals only; wasm-ld places `__stack_pointer`
      // at entry 0 unless `env.__stack_pointer` is imported).
      if (!importsStackPointer) {
        const count = readBoundedU32(bytes, sectionStart, sectionEnd)
        if (count && count.value >= 1) {
          let pos = count.nextOffset
          if (pos + 3 <= sectionEnd) {
            const valType = bytes[pos++]
            const mut = bytes[pos++]
            const opcode = bytes[pos++]
            if (valType === 0x7f && mut === 0x01 && opcode === 0x41) {
              const initVal = readBoundedI32(bytes, pos, sectionEnd)
              if (
                initVal &&
                initVal.nextOffset < sectionEnd &&
                bytes[initVal.nextOffset] === 0x0b
              ) {
                stackPointer = initVal.value >>> 0
              }
            }
          }
        }
      }
    }

    offset = sectionEnd
  }

  return {
    memoryMinPages,
    stackPointer,
    importsStackPointer,
  }
}

export interface VerifyWasiReactorOptions {
  expectedStackSizeBytes?: number
  stackSizeSource?: WasiStackSizeSource
  initialMemoryPages?: number
  initialMemorySource?:
    | 'napi.wasm.initialMemory'
    | 'napi.wasm.threadlessInitialMemory'
  maximumMemoryPages?: number
}

export async function verifyWasiReactor(
  wasmPath: string,
  options?: VerifyWasiReactorOptions,
): Promise<void> {
  const bytes = await readFileAsync(wasmPath)
  let module: WebAssembly.Module
  try {
    module = new WebAssembly.Module(bytes)
  } catch (error) {
    throw new Error(`Failed to validate WASI artifact ${wasmPath}`, {
      cause: error,
    })
  }
  const moduleExports = WebAssembly.Module.exports(module)
  const hasInitialize = moduleExports.some(
    ({ name, kind }) => name === '_initialize' && kind === 'function',
  )
  const hasStart = moduleExports.some(({ name }) => name === '_start')
  if (!hasInitialize && hasStart) {
    throw new Error(
      `WASI artifact ${wasmPath} does not export _initialize and exports _start (command module instead of WASI reactor). Ensure napi-build can locate crt1-reactor.o for the selected Rust target.`,
    )
  }
  if (!hasInitialize) {
    throw new Error(
      `WASI artifact ${wasmPath} does not export _initialize. Ensure napi-build can locate crt1-reactor.o for the selected Rust target.`,
    )
  }
  if (hasStart) {
    throw new Error(
      `WASI artifact ${wasmPath} exports _start. WASI addons must be linked as a reactor exporting _initialize without _start.`,
    )
  }

  if (
    options?.expectedStackSizeBytes === undefined &&
    options?.initialMemoryPages === undefined &&
    options?.maximumMemoryPages === undefined
  ) {
    return
  }

  const info = inspectWasiBinaryMemory(bytes)

  if (options.expectedStackSizeBytes !== undefined) {
    const source = options.stackSizeSource ?? 'napi.wasm.stackSizeBytes'
    if (info.importsStackPointer) {
      throw new Error(
        `WASI artifact ${wasmPath} imports env.__stack_pointer, so ${source} (${options.expectedStackSizeBytes} bytes) cannot be verified against the module's stack pointer.`,
      )
    }
    if (
      info.stackPointer !== undefined &&
      info.stackPointer !== options.expectedStackSizeBytes
    ) {
      throw new Error(
        `WASI artifact ${wasmPath} has stack pointer ${info.stackPointer} bytes, but ${source} requested ${options.expectedStackSizeBytes} bytes. Upgrade \`napi-build\` to >= 2.7.0, or check for a conflicting Cargo \`[env]\` override or manual \`-zstack-size\` link argument in build.rs.`,
      )
    } else if (info.stackPointer === undefined) {
      if (
        info.memoryMinPages !== undefined &&
        info.memoryMinPages <
          Math.ceil(options.expectedStackSizeBytes / WASM32_PAGE_BYTES)
      ) {
        throw new Error(
          `WASI artifact ${wasmPath} imports env.memory with minimum ${info.memoryMinPages} pages, which is smaller than ${source} (${options.expectedStackSizeBytes} bytes). Upgrade \`napi-build\` to >= 2.7.0.`,
        )
      }
      debug.warn(
        `WASI artifact ${wasmPath} has no readable __stack_pointer global; could not independently verify ${source} (${options.expectedStackSizeBytes} bytes).`,
      )
    }
  }

  if (
    options.maximumMemoryPages !== undefined &&
    info.memoryMinPages !== undefined &&
    info.memoryMinPages > options.maximumMemoryPages
  ) {
    throw new Error(
      `WASI artifact ${wasmPath}'s env.memory minimum (${info.memoryMinPages} pages) exceeds napi.wasm.maximumMemory (${options.maximumMemoryPages} pages). Increase napi.wasm.maximumMemory to at least ${info.memoryMinPages} pages, or lower napi.wasm.stackSizeBytes.`,
    )
  }

  if (
    options.initialMemoryPages !== undefined &&
    info.memoryMinPages !== undefined &&
    options.initialMemoryPages < info.memoryMinPages
  ) {
    const memKey = options.initialMemorySource ?? 'napi.wasm.initialMemory'
    throw new Error(
      `${memKey} (${options.initialMemoryPages} pages) is below WASI artifact ${wasmPath}'s env.memory minimum (${info.memoryMinPages} pages). Increase ${memKey} to at least ${info.memoryMinPages} pages, or lower napi.wasm.stackSizeBytes.`,
    )
  }
}

function assertWritableOutputDestination(path: string) {
  if (existsSync(path) && statSync(path).isDirectory()) {
    throw new Error(`Output destination is a directory: ${path}`)
  }

  let parent = dirname(path)
  while (!existsSync(parent)) {
    const nextParent = dirname(parent)
    if (nextParent === parent) {
      return
    }
    parent = nextParent
  }
  if (!statSync(parent).isDirectory()) {
    throw new Error(`Output parent is not a directory: ${parent}`)
  }
}

function commonPathAncestor(paths: Iterable<string>) {
  const resolvedPaths = [...paths].map((path) => resolve(path))
  if (resolvedPaths.length === 0) {
    throw new Error('Cannot compute a common path for no filesystem outputs')
  }
  let common = resolvedPaths[0]
  for (const path of resolvedPaths.slice(1)) {
    while (true) {
      const relativePath = relative(common, path)
      if (
        relativePath === '' ||
        (relativePath !== '..' &&
          !relativePath.startsWith(`..${sep}`) &&
          !isAbsolute(relativePath))
      ) {
        break
      }
      const parent = dirname(common)
      if (parent === common) {
        break
      }
      common = parent
    }
  }
  return common
}

async function collectFilesRecursively(root: string): Promise<string[]> {
  const files: string[] = []
  for (const entry of await readdirAsync(root, { withFileTypes: true })) {
    const path = join(root, entry.name)
    if (entry.isDirectory()) {
      files.push(...(await collectFilesRecursively(path)))
    } else if (entry.isFile()) {
      files.push(path)
    }
  }
  return files.sort()
}

export interface WriteJsBindingOptions {
  platform?: boolean
  noJsBinding?: boolean
  idents: string[]
  jsBinding?: string
  format?: BuildFormat
  esm?: boolean
  commonjs?: boolean
  binaryName: string
  packageName: string
  version: string
  outputDir: string
  /**
   * `platformArchABI`s of the declared WASI targets in fallback preference
   * order (threaded first). Defaults to the legacy `['wasm32-wasi']` chain
   * when omitted or empty. Generated loaders expose these exact identities
   * through `NAPI_RS_WASI_FLAVOR`.
   */
  wasiFlavors?: string[]
  /**
   * Optional declarative fallback module loaded via `require(specifier)` when
   * both native and WASI binding resolution fail.
   */
  fallbackBinding?: string | FallbackBindingConfig
}

/** Write a platform binding loader in the requested module format. */
export async function writeJsBinding(
  options: WriteJsBindingOptions,
): Promise<Output | undefined> {
  const hasWasiFallback = Boolean(options.wasiFlavors?.length)
  if (
    !options.platform ||
    // eslint-disable-next-line @typescript-eslint/prefer-nullish-coalescing
    options.noJsBinding ||
    (options.idents.length === 0 && !hasWasiFallback)
  ) {
    return
  }

  const name = options.jsBinding ?? 'index.js'
  const dest = join(options.outputDir, name)
  const localWasiName = relative(
    dirname(dest),
    join(options.outputDir, options.binaryName),
  ).replaceAll('\\', '/')
  const localWasiSpecifier = localWasiName.startsWith('.')
    ? localWasiName
    : `./${localWasiName}`

  const createBinding =
    resolveBuildFormat(options) === 'esm' ? createEsmBinding : createCjsBinding
  const binding = createBinding(
    options.binaryName,
    options.packageName,
    options.idents,
    // in npm preversion hook
    options.version,
    options.wasiFlavors,
    localWasiSpecifier,
    normalizeFallbackBinding(options.fallbackBinding),
  )

  try {
    debug('Writing js binding to:')
    debug('  %i', dest)
    await mkdirAsync(dirname(dest), { recursive: true })
    await writeFileAtomic(dest, binding, 'utf-8')
    return { kind: 'js', path: dest } satisfies Output
  } catch (e) {
    throw new Error('Failed to write js binding file', { cause: e })
  }
}

export interface GenerateTypeDefOptions {
  typeDefDir: string
  noDtsHeader?: boolean
  dtsHeader?: string
  dtsHeaderFile?: string
  configDtsHeader?: string
  configDtsHeaderFile?: string
  constEnum?: boolean
  runtimeStringEnum?: boolean
  cwd: string
  /**
   * Declare the generated loader's `__napiBindingTarget` export. Set it for
   * builds that emit a loader; a build that emits none declares nothing. The
   * declared union covers every artifact a loader can hand back, not only the
   * targets this package builds — see {@link BINDING_TARGET_TYPE_UNION}.
   *
   * Whether the root loader is written depends on the exports this build
   * produced, which only typegen knows, so a predicate may be passed instead
   * of a flag; it is called with the generated export list. See
   * {@link bindingTargetDeclarationPredicate}.
   */
  declareBindingTarget?: boolean | ((exports: readonly string[]) => boolean)
}

/**
 * Walk the napi-derive intermediate type-def directory, render every entry
 * into TypeScript via {@link processTypeDef}, and return the concatenated
 * `.d.ts` source plus the list of identifiers to re-export from
 * `index.js`.
 */
export async function generateTypeDef(
  options: GenerateTypeDefOptions,
): Promise<{
  exports: string[]
  dts: string
  dtsWithTypeImports: string
  /**
   * The `.d.ts` header as rendered, before anything the generated body needs
   * was appended to it. `ensureBindingTargetDeclaration` takes it to tell a
   * declaration the header owns from one this build wrote.
   */
  header: string
}> {
  let header = ''
  let dts = ''
  let exports: string[] = []

  const declaresBindingTarget = (generated: readonly string[]) =>
    typeof options.declareBindingTarget === 'function'
      ? options.declareBindingTarget(generated)
      : Boolean(options.declareBindingTarget)

  if (!options.noDtsHeader) {
    const dtsHeader = options.dtsHeader ?? options.configDtsHeader
    const dtsHeaderFile = options.dtsHeaderFile ?? options.configDtsHeaderFile
    // An explicit API header file takes precedence over the config file;
    // either file takes precedence over inline header text.
    if (dtsHeaderFile) {
      try {
        header = await readFileAsync(join(options.cwd, dtsHeaderFile), 'utf-8')
      } catch (e) {
        debug.warn(`Failed to read dts header file ${dtsHeaderFile}`, e)
      }
    } else if (dtsHeader) {
      header = dtsHeader
    } else {
      header = DEFAULT_TYPE_DEF_HEADER
    }
  }

  // The header exactly as the project wrote it, captured before the appends
  // below grow it, so `ensureBindingTargetDeclaration` can tell a declaration
  // the header owns from one this build wrote into a file derived from this
  // one.
  const renderedHeader = header
  const headerBindingTarget = bindingTargetExports(renderedHeader)
  // That header may declare `__napiBindingTarget` itself, as a workaround for
  // loaders that predate the export. Declaring it again below would be a TS2451
  // redeclaration, so the header's own wins — the rule
  // `ensureBindingTargetDeclaration` already applies to a preserved WASI
  // declaration.
  //
  // A header that exports by assignment (`export = binding`, the form a build
  // without `napi-derive`'s `type-def` feature emits) leaves no room either: an
  // export assignment cannot sit beside any named export, so appending one is
  // TS2309 rather than a declaration anybody can use. Its exports are untyped
  // anyway. `ensureBindingTargetDeclaration` already leaves such a file alone,
  // and the WASI declaration derived from this one goes through it — reading
  // the same answer here keeps both ends of that derivation agreeing.
  const headerDeclaresBindingTarget =
    headerBindingTarget.ownsName || headerBindingTarget.exportsByAssignment

  // A crate can register every export from a `#[napi(module_exports)]` hook
  // and emit no `.type` file, and the loader written for it still exports
  // `__napiBindingTarget`. Declare it, so the declaration file describes the
  // loader that was written rather than staying empty.
  const bindingTargetOnlyTypeDef = () => {
    if (!declaresBindingTarget([])) {
      return {
        exports: [],
        dts: '',
        dtsWithTypeImports: '',
        header: renderedHeader,
      }
    }
    const declarationOnly = finalizeTypeDefHeader(
      headerDeclaresBindingTarget
        ? header
        : header + BINDING_TARGET_TYPE_DECLARATION,
    )
    return {
      exports: [],
      dts: declarationOnly,
      dtsWithTypeImports: declarationOnly,
      header: renderedHeader,
    }
  }

  if (!(await dirExistsAsync(options.typeDefDir))) {
    return bindingTargetOnlyTypeDef()
  }

  const files = await readdirAsync(options.typeDefDir, { withFileTypes: true })
  const typeDefFiles = files
    .filter((file) => file.isFile() && !file.name.startsWith('.'))
    .sort((a, b) => compareCodeUnits(a.name, b.name))

  if (!typeDefFiles.length) {
    debug('No type def files found. Skip generating dts file.')
    return bindingTargetOnlyTypeDef()
  }

  const constEnum = options.constEnum ?? true
  const runtimeStringEnum = options.runtimeStringEnum ?? false
  if (runtimeStringEnum && constEnum) {
    debug.warn(
      '`--runtime-string-enum` has no effect when `--const-enum` is enabled (the default). Pass `--no-const-enum` to activate runtime string enum emission.',
    )
  }

  const processedTypeDefs = await processTypeDefs(
    typeDefFiles.map((file) => join(options.typeDefDir, file.name)),
    constEnum,
    runtimeStringEnum,
    header,
  )

  if (!processedTypeDefs.dts.trim()) {
    debug('No type defs emitted. Skip generating dts file.')
    return bindingTargetOnlyTypeDef()
  }

  dts = processedTypeDefs.dts
  exports = processedTypeDefs.exports
  const dtsWithTypeImportMarkers = processedTypeDefs.dtsWithTypeImportMarkers
  const typeImports = processedTypeDefs.typeImports

  if (dts.indexOf('ExternalObject<') > -1) {
    header += `
export declare class ExternalObject<T> {
  readonly '': {
    readonly '': unique symbol
    [K: symbol]: T
  }
}
`
  }

  if (dts.indexOf('TypedArray') > -1) {
    header += `
export type TypedArray =
  | Int8Array
  | Uint8Array
  | Uint8ClampedArray
  | Int16Array
  | Uint16Array
  | Int32Array
  | Uint32Array
  | Float32Array
  | Float64Array
  | BigInt64Array
  | BigUint64Array
`
  }

  if (declaresBindingTarget(exports) && !headerDeclaresBindingTarget) {
    header += BINDING_TARGET_TYPE_DECLARATION
  }

  header = finalizeTypeDefHeader(header)
  dts = header + dts
  const dtsWithTypeImports = rewriteTypeImportReferences(
    header + dtsWithTypeImportMarkers,
    typeImports,
    true,
  )

  return {
    exports,
    dts,
    dtsWithTypeImports,
    header: renderedHeader,
  }
}

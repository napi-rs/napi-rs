import { RootPublishers, type RootPublisher } from '../../utils/index.js'

// pnpm and yarn berry (>= 2) rewrite the manifest they pack:
// `publishConfig.exports` wholesale-replaces `exports` in the published
// package.json (pnpm docs: "It is possible to override some fields in the
// manifest before the package is packed"; verified empirically with pnpm 11
// and yarn 4 `pack`). npm does NOT: its `publishConfig` only carries
// publish-time configuration such as tag, registry and access
// (https://docs.npmjs.com/cli/v11/configuring-npm/package-json#publishconfig),
// and npm 11 packs the raw `exports` untouched. Yarn Classic (1.x) behaves
// like npm here — verified empirically with yarn 1.22.22 `pack`, which keeps
// the raw `exports` in the tarball manifest.
const REWRITING_ROOT_PUBLISHERS = new Set<RootPublisher>(['pnpm', 'yarn'])

export function rootPublisherRewritesRootExports(
  rootPublisher: RootPublisher | undefined,
) {
  return (
    rootPublisher !== undefined && REWRITING_ROOT_PUBLISHERS.has(rootPublisher)
  )
}

// `prePublish` publishes only the generated per-platform packages; the root
// package is packed and published by whoever called us. Which manifest ships
// therefore cannot be observed here, so it must be declared: `--root-publisher`
// wins over the `napi.rootPublisher` config field, and when neither is set the
// conservative union of both export maps is validated.
export function resolveRootPublisher(
  optionValue: string | undefined,
  configValue: string | undefined,
): RootPublisher | undefined {
  const [value, source] =
    optionValue === undefined
      ? ([configValue, 'napi.rootPublisher'] as const)
      : ([optionValue, '--root-publisher'] as const)
  if (value === undefined) {
    return undefined
  }
  if (!(RootPublishers as readonly string[]).includes(value)) {
    throw new Error(
      `Unknown ${source} value "${value}". Expected one of: ${RootPublishers.join(', ')}.`,
    )
  }
  return value as RootPublisher
}

// Package managers identify themselves to lifecycle scripts (e.g.
// `prepublishOnly`) via `npm_config_user_agent`. That names the process that
// invoked this command, which is not necessarily the root publisher, so it
// never selects a validation branch — it only makes the failure actionable by
// naming the option to set.
//
// The patterns require a complete `<name>/<version>` token — a semver-ish
// version followed by a token boundary — so that a malformed agent such as
// `yarn/2garbage` is not read as "yarn 2" (and `pnpm/x` not as pnpm) by
// matching a numeric prefix. The prerelease/build tails are kept as two
// separate optional groups on purpose: collapsing them into
// `(?:[-+][0-9A-Za-z.-]+)*` makes the `-` ambiguous with the character class
// and backtracks exponentially on a non-matching tail.
const VERSION_TOKEN_TAIL = String.raw`(?:\.\d+){0,2}(?:-[0-9A-Za-z.-]+)?(?:\+[0-9A-Za-z.-]+)?(?=\s|$)`
const PNPM_PUBLISHER_PATTERN = new RegExp(
  String.raw`(?:^|\s)pnpm\/\d+` + VERSION_TOKEN_TAIL,
)
const YARN_PUBLISHER_PATTERN = new RegExp(
  String.raw`(?:^|\s)yarn\/(\d+)` + VERSION_TOKEN_TAIL,
)

export function sniffRewritingPublisherFromUserAgent(
  userAgent: string | undefined = process.env.npm_config_user_agent,
): 'pnpm' | 'yarn' | undefined {
  if (typeof userAgent !== 'string') {
    return undefined
  }
  if (PNPM_PUBLISHER_PATTERN.test(userAgent)) {
    return 'pnpm'
  }
  const yarnMajor = YARN_PUBLISHER_PATTERN.exec(userAgent)
  return yarnMajor !== null && Number(yarnMajor[1]) >= 2 ? 'yarn' : undefined
}

export function rootPublisherHint(
  rootPublisher: RootPublisher | undefined,
  userAgent?: string,
) {
  if (rootPublisher !== undefined) {
    return ''
  }
  const sniffed = sniffRewritingPublisherFromUserAgent(userAgent)
  if (sniffed === undefined) {
    return ''
  }
  return ` This ran under ${sniffed}, which replaces "exports" with "publishConfig.exports" when it packs: if ${sniffed} also publishes the root package, set napi.rootPublisher to "${sniffed}" (or pass --root-publisher ${sniffed}) to validate the publish-effective export map instead.`
}

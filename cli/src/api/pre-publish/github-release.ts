import { execSync } from 'node:child_process'

import { Octokit } from '@octokit/rest'

import { debug, type ResolvedPrePublishOptions } from './shared.js'

interface PackageInfo {
  name: string
  version: string
  tag: string
}

function parseTag(tag: string) {
  const segments = tag.split('@')
  const version = segments.pop()!
  const name = segments.join('@')

  return {
    name,
    version,
    tag,
  }
}

const NO_REPOSITORY = {
  owner: null,
  repo: null,
  pkgInfo: { name: null, version: null, tag: null },
  octokit: undefined,
}

type RepoInfo =
  | typeof NO_REPOSITORY
  | { owner: string; repo: string; pkgInfo: PackageInfo; octokit: Octokit }

export async function createGhRelease(
  options: ResolvedPrePublishOptions,
  packageName: string,
  version: string,
): Promise<RepoInfo> {
  if (!options.ghRelease) {
    return NO_REPOSITORY
  }
  const { repo, owner, pkgInfo, octokit } = getRepoInfo(
    options,
    packageName,
    version,
  )

  if (!repo || !owner) {
    return NO_REPOSITORY
  }

  if (!options.dryRun) {
    try {
      await octokit.repos.createRelease({
        owner,
        repo,
        tag_name: pkgInfo.tag,
        name: options.ghReleaseName,
        prerelease:
          version.includes('alpha') ||
          version.includes('beta') ||
          version.includes('rc'),
      })
    } catch (e) {
      debug(
        `Params: ${JSON.stringify(
          { owner, repo, tag_name: pkgInfo.tag },
          null,
          2,
        )}`,
      )
      console.error(e)
    }
  }
  return { owner, repo, pkgInfo, octokit }
}

export function getRepoInfo(
  options: ResolvedPrePublishOptions,
  packageName: string,
  version: string,
): RepoInfo {
  const headCommit = execSync('git log -1 --pretty=%B', {
    cwd: options.cwd,
    encoding: 'utf-8',
  }).trim()

  const { GITHUB_REPOSITORY } = process.env
  if (!GITHUB_REPOSITORY) {
    return NO_REPOSITORY
  }
  debug(`Github repository: ${GITHUB_REPOSITORY}`)
  const [owner, repo] = GITHUB_REPOSITORY.split('/')
  const octokit = new Octokit({
    auth: process.env.GITHUB_TOKEN,
  })
  let pkgInfo: PackageInfo | undefined
  if (options.tagStyle === 'lerna') {
    const packagesToPublish = headCommit
      .split('\n')
      .map((line) => line.trim())
      .filter((line, index) => line.length && index)
      .map((line) => line.substring(2))
      .map(parseTag)

    pkgInfo = packagesToPublish.find((pkgInfo) => pkgInfo.name === packageName)

    if (!pkgInfo) {
      throw new TypeError(
        `No release commit found with ${packageName}, original commit info: ${headCommit}`,
      )
    }
  } else {
    pkgInfo = {
      tag: `v${version}`,
      version,
      name: packageName,
    }
  }
  return { owner, repo, pkgInfo, octokit }
}

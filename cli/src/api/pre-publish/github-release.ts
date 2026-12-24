export interface PackageInfo {
  name: string
  version: string
  tag: string
}

export function parseTag(tag: string) {
  const segments = tag.split('@')
  const version = segments.pop()!
  const name = segments.join('@')

  return {
    name,
    version,
    tag,
  }
}

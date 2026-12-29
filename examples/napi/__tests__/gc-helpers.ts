export async function getGc(): Promise<(() => void) | undefined> {
  if (process.versions.bun) {
    // @ts-expect-error the tsconfig does not load the Bun types
    return () => Bun.gc(true)
  }
  const { setFlagsFromString } = await import('node:v8')
  const { runInNewContext } = await import('node:vm')
  // setFlagsFromString does not update the current context's global; the
  // exposed gc must be pulled out of a freshly created context.
  setFlagsFromString('--expose-gc')
  return runInNewContext('gc') as undefined | (() => void)
}

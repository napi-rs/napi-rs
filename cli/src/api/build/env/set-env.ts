/** Fill `envs` for the Cargo process; a variable the user already set wins. */
export function setEnvIfNotExists(
  envs: Record<string, string>,
  env: string,
  value: string,
) {
  if (!process.env[env]) {
    envs[env] = value
  }
}

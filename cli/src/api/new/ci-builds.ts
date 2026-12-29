import type { SupportedPackageManager } from '../../utils/index.js'

interface CiBuild {
  host: string
  target: string
  build: string
  /** Installs the toolchain that `build` needs. */
  setup?: string
}

/**
 * The CI build matrix entry for a target that the project template does not
 * build, or `undefined` for a target without a known recipe: rustup has no std
 * for `powerpc64le-unknown-freebsd`, and `x86_64-pc-windows-gnu` links the
 * `libnode.dll` of an MSYS2 Node.js.
 */
export function ciBuildFor(
  target: string,
  packageManager: SupportedPackageManager,
): CiBuild | undefined {
  const host = 'ubuntu-latest'
  const buildCommand = `${packageManager} build --target`
  const build = `${buildCommand} ${target}`

  switch (target) {
    case 'aarch64-unknown-freebsd':
    case 'armv7-unknown-linux-musleabihf':
      return { host, target, build: `${build} -x` }
    case 'powerpc64le-unknown-linux-gnu':
    case 's390x-unknown-linux-gnu':
      return { host, target, build: `${build} --use-napi-cross` }
    case 'riscv64gc-unknown-linux-gnu':
      return { host, target, build, setup: aptInstall('gcc-riscv64-linux-gnu') }
    case 'loongarch64-unknown-linux-gnu':
      return {
        host,
        target,
        build,
        setup: aptInstall('gcc-13-loongarch64-linux-gnu'),
      }
    case 'aarch64-unknown-linux-ohos':
    case 'x86_64-unknown-linux-ohos':
      return { host: 'ubuntu-24.04', target, build }
    case 'universal-apple-darwin':
      return {
        host: 'macos-latest',
        target,
        build: [
          `${buildCommand} x86_64-apple-darwin`,
          `${buildCommand} aarch64-apple-darwin`,
          `${packageManager} napi universalize`,
          // `napi artifacts` rejects a binary that two artifacts contain, and
          // these two also belong to the single-arch targets.
          'rm *.darwin-x64.node *.darwin-arm64.node',
        ].join(' && '),
      }
  }
}

function aptInstall(name: string) {
  return `sudo apt-get update && sudo apt-get install -y ${name}`
}

/** Adapts the template's build steps to the targets `ciBuildFor` added. */
export function adaptCiBuildSteps(steps: any[], addedTargets: string[]) {
  for (const step of steps) {
    if (
      addedTargets.includes('aarch64-unknown-freebsd') &&
      (step.uses?.startsWith('mlugg/setup-zig@') ||
        step.with?.tool === 'cargo-zigbuild')
    ) {
      step.if =
        "${{ contains(matrix.settings.target, 'musl') || contains(matrix.settings.target, 'freebsd') }}"
    }
    if (
      addedTargets.includes('universal-apple-darwin') &&
      step.uses?.startsWith('dtolnay/rust-toolchain@')
    ) {
      // rustup only knows the two targets that make up the universal binary.
      step.with.targets =
        "${{ matrix.settings.target == 'universal-apple-darwin' && 'x86_64-apple-darwin,aarch64-apple-darwin' || matrix.settings.target }}"
    }
  }

  if (addedTargets.some((target) => target.endsWith('-ohos'))) {
    // The first step is the checkout.
    steps.splice(1, 0, {
      name: 'Setup OpenHarmony SDK',
      if: "${{ contains(matrix.settings.target, 'ohos') }}",
      uses: 'openharmony-rs/setup-ohos-sdk@v1.0',
    })
  }
}

import { mkdir, rm, writeFile } from 'node:fs/promises'
import { join } from 'node:path'

import ava, { type TestFn } from 'ava'

import { buildProject } from '../build.js'

import { createTempDir, overrideEnv } from './_helpers.js'

const test = ava as TestFn<{ tmpDir: string; projectDir: string }>

test.beforeEach(async (t) => {
  const tmpDir = await createTempDir('android-build')
  const projectDir = join(tmpDir, 'project')

  await mkdir(join(projectDir, 'src'), { recursive: true })
  await writeFile(
    join(projectDir, 'Cargo.toml'),
    `[package]
name = "android_build"
version = "0.1.0"
edition = "2021"

[[bin]]
name = "android-build"
path = "src/main.rs"
`,
  )
  await writeFile(join(projectDir, 'src', 'main.rs'), 'fn main() {}\n')
  await writeFile(
    join(projectDir, 'package.json'),
    JSON.stringify({ name: 'android-build', version: '0.1.0' }),
  )
  t.context = { tmpDir, projectDir }
})

test.afterEach.always(async (t) => {
  await rm(t.context.tmpDir, { recursive: true, force: true })
})

test.serial(
  'requires ANDROID_NDK_LATEST_HOME before spawning an Android cross-build',
  async (t) => {
    const { projectDir } = t.context
    t.teardown(
      overrideEnv({
        CARGO: join(projectDir, 'cargo-must-not-run'),
        ANDROID_NDK_LATEST_HOME: undefined,
      }),
    )

    const error = await t.throwsAsync(() =>
      buildProject({
        cwd: projectDir,
        target: 'aarch64-linux-android',
        bin: 'android-build',
      }),
    )

    t.regex(error!.message, /ANDROID_NDK_LATEST_HOME.+required/)
  },
)

test.serial(
  'skips host Android NDK setup when building with cross',
  async (t) => {
    const { projectDir } = t.context
    const cargoPath = join(projectDir, 'cross-must-be-spawned')
    t.teardown(
      overrideEnv({ CARGO: cargoPath, ANDROID_NDK_LATEST_HOME: undefined }),
    )

    const { task } = await buildProject({
      cwd: projectDir,
      target: 'aarch64-linux-android',
      bin: 'android-build',
      useCross: true,
    })
    const error = await t.throwsAsync(task)

    t.is((error!.cause as NodeJS.ErrnoException).path, cargoPath)
    t.notRegex(error!.message, /ANDROID_NDK_LATEST_HOME/)
  },
)

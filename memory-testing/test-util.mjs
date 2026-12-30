import { setTimeout } from 'node:timers/promises'

import * as colors from 'colorette'
import Dockerode from 'dockerode'
import prettyBytes from 'pretty-bytes'

const client = new Dockerode()

const MB = 1024 * 1024
// The highest reading in this warm-up is the baseline. Memory that a suite
// frees often stays with the allocator, so its high-water mark can rise for a
// while (the buffer suite took 12 s on CI) and then stays. A leak keeps rising.
const WARMUP_MS = 30_000
// A suite that runs until it is stopped runs for this long after the warm-up.
const RUN_MS = 40_000
// A suite that checks itself must exit before this.
const SELF_CHECK_TIMEOUT_MS = 300_000

/**
 * Runs `memory-testing/${testFile}.mjs` in a container and fails the process
 * (exit code 1) when:
 * - after the warm-up, the container's memory goes more than `maxGrowth` above
 *   its highest reading in the warm-up;
 * - the suite exits with an error, or the kernel kills it for running out of
 *   memory. The container has no swap, so a leak cannot hide in it;
 * - with `waitForExit`, the suite does not exit with code 0 in time.
 *
 * @param {string} testFile
 * @param {object} [options]
 * @param {number} [options.memory] The container's memory limit, in bytes.
 * @param {number} [options.maxGrowth] The allowed growth after the warm-up, in bytes.
 * @param {boolean} [options.waitForExit] The suite checks itself and exits with code 0
 *   when it passes. Without it, the suite runs until it is stopped.
 */
export async function createSuite(
  testFile,
  { memory = 512 * MB, maxGrowth = 64 * MB, waitForExit = false } = {},
) {
  console.info(colors.cyanBright(`Create container to test ${testFile}`))

  const container = await client.createContainer({
    Image: 'node:22-slim',
    Cmd: ['/bin/bash', '-c', `node --expose-gc memory-testing/${testFile}.mjs`],
    AttachStdout: true,
    AttachStderr: true,
    Tty: true,
    WorkingDir: '/napi-rs',
    Env: ['FORCE_COLOR=1'],
    HostConfig: {
      Binds: [`${process.cwd()}:/napi-rs:rw`],
      Memory: memory,
      // The same value as `Memory` gives the container no swap.
      MemorySwap: memory,
    },
  })

  console.info(colors.cyanBright('Container created, starting ...'))

  await container.start()
  // Register the wait before anything else can let the container exit.
  const exited = container.wait().catch((err) => ({ StatusCode: -1, err }))

  container.attach(
    { stream: true, stdout: true, stderr: true },
    function (err, stream) {
      if (err) {
        console.error(err)
        process.exit(1)
      }
      stream.pipe(process.stdout)
    },
  )

  let failure
  const failed = new Promise((resolve) => {
    failure = resolve
  })

  const stats = await container.stats()
  const startedAt = Date.now()
  let initialMemoryUsage
  let warmupHighWater = 0
  let largestGrowth = 0
  function onMemoryStats(memoryStats) {
    if (!memoryStats?.usage) {
      return
    }
    // As `docker stats`: the page cache that the kernel can drop is not counted.
    const inactiveFile =
      memoryStats.stats?.inactive_file ??
      memoryStats.stats?.total_inactive_file ??
      0
    const usage = memoryStats.usage - inactiveFile
    if (initialMemoryUsage === undefined) {
      warmupHighWater = Math.max(warmupHighWater, usage)
      if (Date.now() - startedAt >= WARMUP_MS) {
        initialMemoryUsage = warmupHighWater
        console.info(
          colors.red(
            `Initial memory usage: ${prettyBytes(initialMemoryUsage)}`,
          ),
        )
      }
      return
    }
    const memoryGrowth = usage - initialMemoryUsage
    largestGrowth = Math.max(largestGrowth, memoryGrowth)
    if (memoryGrowth > maxGrowth) {
      failure(
        `Potential memory leak, memory growth: ${prettyBytes(
          memoryGrowth,
        )}, test file: ${testFile}`,
      )
    }
  }

  // The stream is newline-delimited JSON, and a `data` chunk can end in the
  // middle of a record. Parse complete lines only. A reading that cannot be
  // parsed fails the suite, so a lost reading cannot hide a leak.
  let pending = ''
  stats.setEncoding('utf8')
  stats.on('data', (chunk) => {
    pending += chunk
    let newline
    while ((newline = pending.indexOf('\n')) !== -1) {
      const line = pending.slice(0, newline).trim()
      pending = pending.slice(newline + 1)
      if (!line) {
        continue
      }
      let record
      try {
        record = JSON.parse(line)
      } catch (err) {
        failure(`Cannot parse the memory stats of ${testFile}: ${err.message}`)
        return
      }
      onMemoryStats(record.memory_stats)
    }
  })
  stats.on('error', (err) => failure(`Memory stats failed: ${err}`))

  const timeout = waitForExit ? SELF_CHECK_TIMEOUT_MS : WARMUP_MS + RUN_MS
  // Cancelled after the race, so a pending timer does not keep the process alive.
  const timer = new AbortController()
  const result = await Promise.race([
    exited.then(({ StatusCode }) => ({ exited: true, StatusCode })),
    failed.then((reason) => ({ reason })),
    setTimeout(timeout, undefined, { signal: timer.signal }).then(
      () => ({ timedOut: true }),
      () => ({}),
    ),
  ])
  timer.abort()

  let reason = result.reason
  if (result.exited) {
    if (!waitForExit || result.StatusCode !== 0) {
      const { State } = await container.inspect()
      reason = `${testFile} exited with code ${result.StatusCode}${
        State.OOMKilled ? ' (out of memory)' : ''
      }`
    }
  } else if (result.timedOut && waitForExit) {
    reason = `${testFile} did not finish its check in ${timeout / 1000} s`
  } else if (result.timedOut && initialMemoryUsage === undefined) {
    reason = `No memory stats for ${testFile} after the warm-up`
  }

  stats.destroy?.()
  try {
    await container.remove({ force: true })
  } catch (e) {
    console.error(e)
    process.exit(1)
  }

  if (reason) {
    console.info(colors.redBright(reason))
    process.exit(1)
  }
  console.info(
    colors.green(
      `${testFile} passed, largest memory growth: ${prettyBytes(largestGrowth)}`,
    ),
  )
}

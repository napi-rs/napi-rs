import { spawn } from 'node:child_process'
import { randomUUID } from 'node:crypto'
import { existsSync, readdirSync } from 'node:fs'
import {
  mkdir,
  mkdtemp,
  readdir,
  readFile,
  rm,
  symlink,
  writeFile,
} from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { basename, dirname, join } from 'node:path'
import { performance } from 'node:perf_hooks'
import {
  setImmediate as nextMacrotask,
  setTimeout as delay,
} from 'node:timers/promises'

import ava, { type ExecutionContext, type TestFn } from 'ava'

import {
  createProcessIncarnationGetter,
  executeProcessIncarnationCommand,
  getCurrentProcessExecutionIdentity,
  type ProcessExecutionIdentity,
  resolveProcessExecutionIdentityForLocking,
  withFileSystemReconciliation,
} from '../misc.js'

const test = ava as TestFn<{
  tmpDir: string
}>

test.beforeEach(async (t) => {
  t.context = {
    tmpDir: await mkdtemp(join(tmpdir(), 'napi-rs-reconciliation-spec-')),
  }
})

test.afterEach.always(async (t) => {
  if (existsSync(t.context.tmpDir)) {
    await rm(t.context.tmpDir, { recursive: true, force: true })
  }
})

const completeIdentity: ProcessExecutionIdentity = {
  boot: 'test-boot:1',
  bootSession: null,
  machine: 'test-machine:1',
  namespace: 'test-ns',
}

const incompleteIdentity: ProcessExecutionIdentity = {
  boot: null,
  bootSession: null,
  machine: null,
  namespace: null,
}

// Lock acquisition stamps every owner with the current process incarnation,
// which the default getter probes by spawning a platform command (powershell
// on Windows) on every call until one succeeds. Unit tests inject a fixture
// so no acquisition pays a real probe inside its lock-acquisition budget.
const testIncarnation = 'test-incarnation:1'
const getProcessIncarnation = async () => testIncarnation

// An injected probe is called only after the filesystem work that captures the
// lock identities, which an abort does not interrupt. Aborting after `reached`
// therefore hits the wait under test, however slow the filesystem is. `reached`
// resolves one macrotask late, so that the other injected probes, which settle
// within microtasks, are done and cannot be what the abort interrupts.
function createSyncPoint() {
  let reach!: () => void
  const reached = new Promise<void>((resolve) => {
    reach = resolve
  }).then(() => nextMacrotask())
  return { reach, reached }
}

// `waiting` must be something only the abort can settle. Rejecting at all then
// proves that the abort ended it, so no elapsed time is compared: the timeout
// only turns a hang into a prompt failure.
async function abortEndsWait(
  t: ExecutionContext<{ tmpDir: string }>,
  waiting: Promise<unknown>,
  controller: AbortController,
  reason: Error,
) {
  t.timeout(60_000, `Still waiting after: ${reason.message}`)
  controller.abort(reason)
  t.is(await t.throwsAsync(waiting), reason)
}

async function collectFileNames(root: string): Promise<string[]> {
  const names: string[] = []
  const walk = async (directory: string): Promise<void> => {
    for (const entry of await readdir(directory, { withFileTypes: true })) {
      if (entry.isDirectory()) {
        await walk(join(directory, entry.name))
      } else {
        names.push(entry.name)
      }
    }
  }
  await walk(root)
  return names
}

// Lock file paths relative to root, using '/' separators so dirname() reads
// naturally ('real/<name>' vs '<name>' at the root). Symlinked directories
// are not traversed.
async function collectReconciliationLocks(root: string): Promise<string[]> {
  const lockName = /^\.napi-rs-filesystem-reconciliation\.[0-9a-f]{64}\.swp$/
  const locks: string[] = []
  const walk = async (directory: string, prefix: string): Promise<void> => {
    for (const entry of await readdir(directory, { withFileTypes: true })) {
      if (entry.isDirectory()) {
        await walk(join(directory, entry.name), `${prefix}${entry.name}/`)
      } else if (lockName.test(entry.name)) {
        locks.push(`${prefix}${entry.name}`)
      }
    }
  }
  await walk(root, '')
  return locks.sort()
}

test('resolveProcessExecutionIdentityForLocking returns complete on the first read', async (t) => {
  let reads = 0
  const resolution = await resolveProcessExecutionIdentityForLocking(
    async () => {
      reads += 1
      return completeIdentity
    },
    { expiresAt: performance.now() + 150, timeout: 150 },
  )

  t.true(resolution.complete)
  t.is(resolution.identity, completeIdentity)
  t.is(reads, 1)
})

test('resolveProcessExecutionIdentityForLocking re-probes until the identity is complete', async (t) => {
  let reads = 0
  const resolution = await resolveProcessExecutionIdentityForLocking(
    async () => {
      reads += 1
      return reads < 3 ? incompleteIdentity : completeIdentity
    },
    // A sub-second budget flakes on loaded CI runners: two 20ms retry delays
    // plus event-loop lag can exceed it before the third read (seen on
    // windows-msvc with ~300ms timer starvation). The nominal runtime stays
    // ~40ms; the budget only bounds how long failures are ridden out.
    { expiresAt: performance.now() + 2_000, timeout: 2_000 },
  )

  t.true(resolution.complete)
  t.is(resolution.identity, completeIdentity)
  t.is(reads, 3)
})

test('resolveProcessExecutionIdentityForLocking resolves incomplete past the wait budget instead of throwing', async (t) => {
  let reads = 0
  const resolution = await resolveProcessExecutionIdentityForLocking(
    async () => {
      reads += 1
      return incompleteIdentity
    },
    // Reads past the first happen on 20ms retry delays; the budget must
    // tolerate event-loop lag on loaded CI runners so at least one re-probe
    // (reads > 1 below) is guaranteed.
    { expiresAt: performance.now() + 1_000, timeout: 1_000 },
  )

  t.false(resolution.complete)
  t.deepEqual(resolution.identity, incompleteIdentity)
  t.true(reads > 1)
})

test('createProcessIncarnationGetter caches a successful read forever', async (t) => {
  let reads = 0
  const getIncarnation = createProcessIncarnationGetter(async () => {
    reads += 1
    return 'probe:1'
  }, 1_000)

  t.is(await getIncarnation(), 'probe:1')
  t.is(await getIncarnation(), 'probe:1')
  t.is(reads, 1)
})

test('createProcessIncarnationGetter shares one in-flight probe', async (t) => {
  let reads = 0
  let resolveProbe!: (value: string | null) => void
  const getIncarnation = createProcessIncarnationGetter(
    () =>
      new Promise<string | null>((resolve) => {
        reads += 1
        resolveProbe = resolve
      }),
    1_000,
  )

  const first = getIncarnation()
  const second = getIncarnation()
  resolveProbe('probe:shared')
  t.is(await first, 'probe:shared')
  t.is(await second, 'probe:shared')
  t.is(reads, 1)
})

test('createProcessIncarnationGetter rate-limits failed probes instead of re-spawning per acquisition', async (t) => {
  let now = 10_000
  let reads = 0
  const getIncarnation = createProcessIncarnationGetter(
    async () => {
      reads += 1
      return null
    },
    1_000,
    () => now,
  )

  t.is(await getIncarnation(), null)
  t.is(reads, 1)
  // Within the cooldown a failed probe is reused: back-to-back lock
  // acquisitions (anchor guard + symlink guards + object lock) pay one probe.
  now += 999
  t.is(await getIncarnation(), null)
  t.is(reads, 1)
  now += 1
  t.is(await getIncarnation(), null)
  t.is(reads, 2)
})

test('createProcessIncarnationGetter recovers after a failed probe and then stops probing', async (t) => {
  let now = 0
  let reads = 0
  const getIncarnation = createProcessIncarnationGetter(
    async () => {
      reads += 1
      return reads === 1 ? null : 'probe:recovered'
    },
    1_000,
    () => now,
  )

  t.is(await getIncarnation(), null)
  now += 1_000
  t.is(await getIncarnation(), 'probe:recovered')
  t.is(await getIncarnation(), 'probe:recovered')
  t.is(reads, 2)
})

test('executeProcessIncarnationCommand resolves null when execFile throws synchronously', async (t) => {
  // A null byte fails execFile's argument check, which throws
  // ERR_INVALID_ARG_VALUE synchronously, before anything is spawned.
  t.is(await executeProcessIncarnationCommand('/bin/ps\u0000', []), null)
})

test('executeProcessIncarnationCommand resolves null when spawn throws an errno synchronously', async (t) => {
  // An argument over the OS limit makes the spawn fail with E2BIG. Node throws
  // that errno synchronously from ChildProcess.prototype.spawn, the same place
  // it throws EPERM when a sandbox refuses to run /bin/ps.
  t.is(
    await executeProcessIncarnationCommand(process.execPath, [
      '-e',
      '0',
      'x'.repeat(4 * 1024 * 1024),
    ]),
    null,
  )
})

test('withFileSystemReconciliation publishes lock owners stamped with the injected process incarnation', async (t) => {
  const anchor = join(t.context.tmpDir, 'pkg')
  await mkdir(anchor)

  const lockNamePattern =
    /^\.napi-rs-filesystem-reconciliation\.[0-9a-f]{64}\.swp$/
  const incarnations: unknown[] = []
  await withFileSystemReconciliation(
    anchor,
    async () => {
      for (const name of await readdir(t.context.tmpDir)) {
        if (lockNamePattern.test(name)) {
          const owner = JSON.parse(
            await readFile(join(t.context.tmpDir, name), 'utf8'),
          )
          incarnations.push(owner.incarnation)
        }
      }
    },
    {
      getProcessExecutionIdentity: async () => completeIdentity,
      getProcessIncarnation,
      lockAcquisitionTimeout: 10_000,
    },
  )

  t.true(incarnations.length > 0)
  for (const incarnation of incarnations) {
    t.is(incarnation, testIncarnation)
  }
})

test('#3512: degraded acquisition never publishes an unverifiable owner and still runs', async (t) => {
  const anchor = join(t.context.tmpDir, 'pkg')
  await mkdir(anchor)

  let operationRan = false
  const result = await withFileSystemReconciliation(
    anchor,
    async () => {
      operationRan = true
      return 'operation-sentinel'
    },
    {
      getProcessExecutionIdentity: async () => incompleteIdentity,
      getProcessIncarnation,
      identityWaitTimeout: 150,
      lockAcquisitionTimeout: 2_000,
    },
  )

  // Hosts that cannot provide identity (FreeBSD, containers without
  // /etc/machine-id, policy-blocked Windows tools) must keep building.
  t.true(operationRan)
  t.is(result, 'operation-sentinel')

  // Nothing unverifiable may ever reach disk: no lock, reclaim, retired, or
  // candidate state may be left behind by the degraded acquisition.
  const names = await collectFileNames(t.context.tmpDir)
  t.deepEqual(
    names.filter((name) =>
      /^\.napi-rs-filesystem-reconciliation.*\.swp$/.test(name),
    ),
    [],
  )
  t.deepEqual(
    names.filter((name) => name.includes('.candidate.')),
    [],
  )
})

test('withFileSystemReconciliation retries identity probes until complete, then runs the operation', async (t) => {
  const anchor = join(t.context.tmpDir, 'pkg')
  await mkdir(anchor)

  let reads = 0
  const result = await withFileSystemReconciliation(
    anchor,
    async () => 'operation-sentinel',
    {
      getProcessExecutionIdentity: async () => {
        reads += 1
        return reads < 3 ? incompleteIdentity : completeIdentity
      },
      getProcessIncarnation,
      lockAcquisitionTimeout: 10_000,
    },
  )

  t.is(result, 'operation-sentinel')
  // The resolver re-probes twice before the complete read; each acquired lock
  // identity (guard + inode object) resolves separately, so the exact count
  // depends on how many lock identities the anchor resolves to.
  t.true(reads >= 3)
  const names = await collectFileNames(t.context.tmpDir)
  t.deepEqual(
    names.filter((name) => name.endsWith('.swp')),
    [],
  )
})

test('withFileSystemReconciliation serializes concurrent operations on the same anchor', async (t) => {
  const anchor = join(t.context.tmpDir, 'pkg')
  await mkdir(anchor)

  const markers: string[] = []
  const getProcessExecutionIdentity = async () => completeIdentity
  const [first, second] = await Promise.all([
    withFileSystemReconciliation(
      anchor,
      async () => {
        markers.push('a:start')
        await delay(50)
        markers.push('a:end')
        return 'a'
      },
      {
        getProcessExecutionIdentity,
        getProcessIncarnation,
        lockAcquisitionTimeout: 10_000,
      },
    ),
    withFileSystemReconciliation(
      anchor,
      async () => {
        markers.push('b:start')
        markers.push('b:end')
        return 'b'
      },
      {
        getProcessExecutionIdentity,
        getProcessIncarnation,
        lockAcquisitionTimeout: 10_000,
      },
    ),
  ])

  t.is(first, 'a')
  t.is(second, 'b')
  t.deepEqual(markers, ['a:start', 'a:end', 'b:start', 'b:end'])
})

test('degraded acquisition respects an existing lock it cannot evaluate', async (t) => {
  const anchor = join(t.context.tmpDir, 'pkg')
  await mkdir(anchor)

  const lockNamePattern =
    /^\.napi-rs-filesystem-reconciliation\.[0-9a-f]{64}\.swp$/

  // Phase 1: record the lock owner files a complete acquisition publishes.
  const recorded: Array<{ name: string; content: string }> = []
  await withFileSystemReconciliation(
    anchor,
    async () => {
      for (const name of await readdir(t.context.tmpDir)) {
        if (lockNamePattern.test(name)) {
          recorded.push({
            name,
            content: await readFile(join(t.context.tmpDir, name), 'utf8'),
          })
        }
      }
    },
    {
      getProcessExecutionIdentity: async () => completeIdentity,
      getProcessIncarnation,
      lockAcquisitionTimeout: 10_000,
    },
  )
  t.true(recorded.length > 0)

  // Recreate the recorded owners as legacy unverifiable owners: identity
  // fields nulled, PID left pointing at this live process.
  const crafted = new Map<string, string>()
  for (const { name, content } of recorded) {
    const owner = JSON.parse(content)
    owner.machine = null
    owner.boot = null
    owner.namespace = null
    const serialized = JSON.stringify(owner)
    crafted.set(name, serialized)
    await writeFile(join(t.context.tmpDir, name), serialized)
  }

  // Phase 2: degraded acquisition must refuse to bypass the existing locks.
  let operationRan = false
  const error = await t.throwsAsync(
    withFileSystemReconciliation(
      anchor,
      async () => {
        operationRan = true
      },
      {
        getProcessExecutionIdentity: async () => incompleteIdentity,
        getProcessIncarnation,
        identityWaitTimeout: 150,
        lockAcquisitionTimeout: 600,
      },
    ),
  )

  t.false(operationRan)
  t.true(
    error.message.includes(
      'did not provide a complete machine, boot-session, and process-namespace identity',
    ),
  )
  t.false(error.message.includes('Timed out after'))
  t.false(error.message.includes('cannot be safely reclaimed'))

  // The unverifiable owners were never touched, bypassed, or reclaimed.
  for (const [name, serialized] of crafted) {
    t.is(await readFile(join(t.context.tmpDir, name), 'utf8'), serialized)
  }
})

test('degraded acquisition heals when identity probes recover and reclaims a stale lock', async (t) => {
  // Phase 1 below relies on the real host identity; a host whose probes fail
  // (e.g. a CI runner where powershell's Get-CimInstance boot probe times
  // out) degrades to lock-free operation by design, writes no owner, and can
  // prove nothing here. Give the guard the same 10s retry budget a normal
  // acquisition uses, so only a host whose probes stay unavailable is
  // skipped; then report it and pass instead of failing on the host.
  const hostIdentity = await resolveProcessExecutionIdentityForLocking(
    getCurrentProcessExecutionIdentity,
    { expiresAt: performance.now() + 10_000, timeout: 10_000 },
  )
  if (!hostIdentity.complete) {
    t.log(
      `skipping: host identity incomplete (${JSON.stringify(hostIdentity.identity)})`,
    )
    t.pass()
    return
  }

  const anchor = join(t.context.tmpDir, 'pkg')
  await mkdir(anchor)

  const lockNamePattern =
    /^\.napi-rs-filesystem-reconciliation\.[0-9a-f]{64}\.swp$/

  // Phase 1 records owners written with the DEFAULT getter: processOwnerState
  // evaluates staleness against the module-level singleton (the real host
  // identity), never an injected fixture, so only a real-identity owner can
  // become provably stale on this host.
  const recorded: Array<{ name: string; content: string }> = []
  await withFileSystemReconciliation(
    anchor,
    async () => {
      for (const name of await readdir(t.context.tmpDir)) {
        if (lockNamePattern.test(name)) {
          recorded.push({
            name,
            content: await readFile(join(t.context.tmpDir, name), 'utf8'),
          })
        }
      }
    },
    { getProcessIncarnation },
  )
  t.true(recorded.length > 0)

  const deadPid = await new Promise<number>((resolvePid, rejectPid) => {
    const child = spawn(process.execPath, ['-e', ''], { stdio: 'ignore' })
    child.once('error', rejectPid)
    child.once('exit', () => resolvePid(child.pid as number))
  })

  // Rewrite each owner with a dead PID: same real host identity, so the
  // dead-PID check in processOwnerState proves staleness. The OS may hand that
  // PID to a new process before the lock is inspected (Windows recycles PIDs
  // quickly), so also record an incarnation in this platform's format that no
  // live process can have: a reused PID is then proven stale by the
  // incarnation mismatch instead of blocking as a live owner.
  const unmatchableIncarnation =
    process.platform === 'linux'
      ? 'linux-proc:00000000-0000-0000-0000-000000000000:0'
      : process.platform === 'win32'
        ? 'windows-start:0'
        : 'ps-lstart:AA'
  for (const { name, content } of recorded) {
    const owner = JSON.parse(content)
    owner.pid = deadPid
    owner.incarnation = unmatchableIncarnation
    await writeFile(join(t.context.tmpDir, name), JSON.stringify(owner))
  }

  // Phase 2: probes fail past the identity wait budget (forcing the degraded
  // path), then recover; the degraded loop must re-read, heal, and reclaim.
  let reads = 0
  const result = await withFileSystemReconciliation(
    anchor,
    async () => 'healed-sentinel',
    {
      getProcessExecutionIdentity: async () => {
        reads += 1
        return reads <= 12 ? incompleteIdentity : completeIdentity
      },
      getProcessIncarnation,
      identityWaitTimeout: 150,
      lockAcquisitionTimeout: 10_000,
    },
  )

  t.is(result, 'healed-sentinel')
  t.true(reads > 4)
  const names = await collectFileNames(t.context.tmpDir)
  t.deepEqual(
    names.filter((name) => name.endsWith('.swp')),
    [],
  )
  t.deepEqual(
    names.filter(
      (name) => name.includes('.candidate.') || name.includes('.reclaim.'),
    ),
    [],
  )
})

test('degraded acquisition skips transaction journal recovery; locked acquisition recovers', async (t) => {
  const anchor = join(t.context.tmpDir, 'pkg')
  await mkdir(anchor)

  // Minimal valid v3 journal. readFileSystemTransactionOwnerAt requires an
  // object with kind 'napi-rs-filesystem-transaction', version 1|2|3 and a
  // UUID token; normalizeFileSystemTransactionJournal requires the same
  // version, phase 'prepared', the same token, and an entries array whose
  // length stays within the maximum — an empty array skips all per-entry
  // validation.
  const journalRoot = join(anchor, '.napi-rs-filesystem-transaction.swp')
  await mkdir(journalRoot)
  const token = randomUUID()
  const ownerJson = JSON.stringify({
    kind: 'napi-rs-filesystem-transaction',
    version: 3,
    token,
  })
  const stateJson = JSON.stringify({
    version: 3,
    phase: 'prepared',
    token,
    entries: [],
  })
  await writeFile(join(journalRoot, 'owner.json'), ownerJson)
  await writeFile(join(journalRoot, 'state.json'), stateJson)

  // Degraded run: recovery assumes cross-process exclusivity, so it must be
  // skipped entirely — the journal survives byte-identical.
  const result = await withFileSystemReconciliation(
    anchor,
    async () => 'degraded-sentinel',
    {
      getProcessExecutionIdentity: async () => incompleteIdentity,
      getProcessIncarnation,
      identityWaitTimeout: 150,
      lockAcquisitionTimeout: 2_000,
    },
  )
  t.is(result, 'degraded-sentinel')
  t.true(existsSync(journalRoot))
  t.is(await readFile(join(journalRoot, 'owner.json'), 'utf8'), ownerJson)
  t.is(await readFile(join(journalRoot, 'state.json'), 'utf8'), stateJson)

  // Locked run: the same journal is recovered and removed.
  const locked = await withFileSystemReconciliation(
    anchor,
    async () => 'locked-sentinel',
    {
      getProcessExecutionIdentity: async () => completeIdentity,
      getProcessIncarnation,
      lockAcquisitionTimeout: 10_000,
    },
  )
  t.is(locked, 'locked-sentinel')
  t.false(existsSync(journalRoot))
})

test('#3444: symlink guard whose lock would escape the anchor parent is skipped', async (t) => {
  const realDir = join(t.context.tmpDir, 'real')
  await mkdir(join(realDir, 'pkg'), { recursive: true })
  await symlink('real', join(t.context.tmpDir, 'link'), 'dir')

  let locksDuringOp: string[] = []
  const result = await withFileSystemReconciliation(
    join(t.context.tmpDir, 'link', 'pkg'),
    async () => {
      locksDuringOp = await collectReconciliationLocks(t.context.tmpDir)
      return 'sentinel'
    },
    {
      getProcessExecutionIdentity: async () => completeIdentity,
      getProcessIncarnation,
      lockAcquisitionTimeout: 10_000,
    },
  )

  t.is(result, 'sentinel')
  // The guard for tmpDir/link would land its lock in realpath(tmpDir), above
  // the canonical anchor's parent (tmpDir/real), so it is skipped: only the
  // canonical anchor guard and the object lock remain, both inside real/.
  t.is(locksDuringOp.length, 2)
  t.true(locksDuringOp.every((lock) => dirname(lock) === 'real'))
  t.false(locksDuringOp.some((lock) => dirname(lock) === '.'))
  t.deepEqual(await collectReconciliationLocks(t.context.tmpDir), [])
})

test('#3444: symlink guard whose lock stays within the anchor parent is kept', async (t) => {
  const realDir = join(t.context.tmpDir, 'real')
  await mkdir(join(realDir, 'pkg'), { recursive: true })
  await symlink('pkg', join(realDir, 'pkglink'), 'dir')

  let locksDuringOp: string[] = []
  const result = await withFileSystemReconciliation(
    join(realDir, 'pkglink'),
    async () => {
      locksDuringOp = await collectReconciliationLocks(t.context.tmpDir)
      return 'sentinel'
    },
    {
      getProcessExecutionIdentity: async () => completeIdentity,
      getProcessIncarnation,
      lockAcquisitionTimeout: 10_000,
    },
  )

  t.is(result, 'sentinel')
  // Anchor guard + object lock + the pkglink spelling guard, whose lock root
  // is tmpDir/real itself (within-or-equal the anchor's parent).
  t.is(locksDuringOp.length, 3)
  t.true(locksDuringOp.every((lock) => dirname(lock) === 'real'))
  t.deepEqual(await collectReconciliationLocks(t.context.tmpDir), [])
})

test('#3444: plain anchor keeps exactly the guard and object locks', async (t) => {
  await mkdir(join(t.context.tmpDir, 'pkg'))

  let locksDuringOp: string[] = []
  const result = await withFileSystemReconciliation(
    join(t.context.tmpDir, 'pkg'),
    async () => {
      locksDuringOp = await collectReconciliationLocks(t.context.tmpDir)
      return 'sentinel'
    },
    {
      getProcessExecutionIdentity: async () => completeIdentity,
      getProcessIncarnation,
      lockAcquisitionTimeout: 10_000,
    },
  )

  t.is(result, 'sentinel')
  t.is(locksDuringOp.length, 2)
  t.true(locksDuringOp.every((lock) => dirname(lock) === '.'))
  t.deepEqual(await collectReconciliationLocks(t.context.tmpDir), [])
})

test('#3444: nested symlink guard lands at the fully-canonical walk-time root', async (t) => {
  await mkdir(join(t.context.tmpDir, 'real', 'sub', 'pkg'), {
    recursive: true,
  })
  await symlink('real', join(t.context.tmpDir, 'outer'), 'dir')
  await symlink('pkg', join(t.context.tmpDir, 'real', 'sub', 'pkglink'), 'dir')

  let locksDuringOp: string[] = []
  const result = await withFileSystemReconciliation(
    join(t.context.tmpDir, 'outer', 'sub', 'pkglink'),
    async () => {
      locksDuringOp = await collectReconciliationLocks(t.context.tmpDir)
      return 'sentinel'
    },
    {
      getProcessExecutionIdentity: async () => completeIdentity,
      getProcessIncarnation,
      lockAcquisitionTimeout: 10_000,
    },
  )

  t.is(result, 'sentinel')
  // Anchor guard + object lock + the pkglink spelling guard. The guard's
  // dirname (tmpDir/outer/sub) itself goes through a symlink, so its lock
  // must land at the walk-time canonical root realpath(.../real/sub); the
  // tmpDir/outer guard escapes the anchor's parent and is skipped.
  t.is(locksDuringOp.length, 3)
  t.true(locksDuringOp.every((lock) => dirname(lock) === 'real/sub'))
  t.deepEqual(await collectReconciliationLocks(t.context.tmpDir), [])
})

test('aborting lock acquisition stops waiting and keeps no lock', async (t) => {
  const realDir = join(t.context.tmpDir, 'real')
  await mkdir(join(realDir, 'pkg'), { recursive: true })
  await symlink('pkg', join(realDir, 'holder'), 'dir')
  await symlink('pkg', join(realDir, 'waiter'), 'dir')
  const options = {
    getProcessExecutionIdentity: async () => completeIdentity,
    getProcessIncarnation,
    lockAcquisitionTimeout: Number.POSITIVE_INFINITY,
  }

  // A live owner holds the shared locks. The waiter goes through another
  // spelling, so it skips the in-process queue and waits on the lock files,
  // as a build in another process would. Its own spelling guard is free, so
  // it may hold that lock while it waits for the shared ones.
  let releaseHolder!: () => void
  let resolveHolding!: () => void
  let holderLocks: string[] = []
  const holding = new Promise<void>((resolve) => {
    resolveHolding = resolve
  })
  const holder = withFileSystemReconciliation(
    join(realDir, 'holder'),
    async () => {
      holderLocks = await collectReconciliationLocks(t.context.tmpDir)
      resolveHolding()
      await new Promise<void>((resolveRelease) => {
        releaseHolder = resolveRelease
      })
    },
    options,
  )
  await holding

  const controller = new AbortController()
  let operationRan = false
  const waiting = withFileSystemReconciliation(
    join(realDir, 'waiter'),
    async () => {
      operationRan = true
    },
    { ...options, signal: controller.signal },
  )
  // The waiter writes a candidate file next to a lock before it finds the lock
  // held, and removes it several filesystem calls later. It runs on this event
  // loop, so looking once per macrotask cannot miss the file.
  const heldCandidates = holderLocks.map((lock) =>
    basename(lock).replace(/\.swp$/, '.candidate.'),
  )
  while (
    !readdirSync(realDir).some((name) =>
      heldCandidates.some((candidate) => name.startsWith(candidate)),
    )
  ) {
    await nextMacrotask()
  }
  // Let it go on to wait for the lock. The holder keeps the locks until after
  // the rejection and acquisition never times out, so only the abort can reject
  // with this reason: giving up on an owner that cannot be verified, as the
  // waiter does after a while, is a different error.
  await delay(200)
  await abortEndsWait(t, waiting, controller, new Error('stop waiting'))
  t.false(operationRan)
  t.deepEqual(await collectReconciliationLocks(t.context.tmpDir), holderLocks)

  releaseHolder()
  await holder
  t.deepEqual(await collectReconciliationLocks(t.context.tmpDir), [])
})

test('an already aborted signal never runs the operation', async (t) => {
  const anchor = join(t.context.tmpDir, 'pkg')
  await mkdir(anchor)
  const controller = new AbortController()
  controller.abort()
  let operationRan = false
  await t.throwsAsync(
    withFileSystemReconciliation(
      anchor,
      async () => {
        operationRan = true
      },
      {
        getProcessExecutionIdentity: async () => completeIdentity,
        getProcessIncarnation,
        signal: controller.signal,
      },
    ),
    { name: 'AbortError' },
  )
  t.false(operationRan)
  t.deepEqual(await collectReconciliationLocks(t.context.tmpDir), [])
})

test('aborting a waiter queued in the same process rejects at once', async (t) => {
  const anchor = join(t.context.tmpDir, 'pkg')
  await mkdir(anchor)
  const options = {
    getProcessExecutionIdentity: async () => completeIdentity,
    getProcessIncarnation,
    lockAcquisitionTimeout: 10_000,
  }
  let releaseHolder!: () => void
  let holderStarted!: () => void
  const started = new Promise<void>((resolveStarted) => {
    holderStarted = resolveStarted
  })
  const holder = withFileSystemReconciliation(
    anchor,
    async () => {
      holderStarted()
      await new Promise<void>((resolveRelease) => {
        releaseHolder = resolveRelease
      })
    },
    options,
  )
  await started

  const controller = new AbortController()
  let operationRan = false
  const waiting = withFileSystemReconciliation(
    anchor,
    async () => {
      operationRan = true
    },
    { ...options, signal: controller.signal },
  )
  controller.abort()
  await t.throwsAsync(waiting, { name: 'AbortError' })
  t.false(operationRan)

  releaseHolder()
  await holder
  t.deepEqual(await collectReconciliationLocks(t.context.tmpDir), [])
})

test('aborting a queued waiter preserves predecessor ordering even in degraded mode', async (t) => {
  const anchor = join(t.context.tmpDir, 'pkg')
  await mkdir(anchor)
  const options = {
    // Incomplete identity degrades to lock-free mode, so mutual exclusion
    // between callers in this process depends entirely on the in-process queue.
    getProcessExecutionIdentity: async () => incompleteIdentity,
    getProcessIncarnation,
    identityWaitTimeout: 0,
    lockAcquisitionTimeout: 10_000,
  }
  const events: string[] = []
  let releaseFirst!: () => void
  let firstStarted!: () => void
  const started = new Promise<void>((resolveStarted) => {
    firstStarted = resolveStarted
  })
  const first = withFileSystemReconciliation(
    anchor,
    async () => {
      events.push('first:start')
      firstStarted()
      await new Promise<void>((resolveRelease) => {
        releaseFirst = resolveRelease
      })
      events.push('first:end')
    },
    options,
  )
  await started

  const controller = new AbortController()
  const abortedWaiter = withFileSystemReconciliation(
    anchor,
    async () => {
      events.push('aborted:start')
    },
    { ...options, signal: controller.signal },
  )
  controller.abort()
  await t.throwsAsync(abortedWaiter, { name: 'AbortError' })

  const third = withFileSystemReconciliation(
    anchor,
    async () => {
      events.push('third:start')
    },
    options,
  )
  await delay(50)
  t.deepEqual(events, ['first:start'])

  releaseFirst()
  await Promise.all([first, third])
  t.deepEqual(events, ['first:start', 'first:end', 'third:start'])
  t.deepEqual(await collectReconciliationLocks(t.context.tmpDir), [])
})

test('aborting during hanging identity or incarnation probes rejects at once', async (t) => {
  const anchor = join(t.context.tmpDir, 'pkg')
  await mkdir(anchor)

  const identityController = new AbortController()
  const identityProbe = createSyncPoint()
  let identityOpRan = false
  const waitingOnIdentity = withFileSystemReconciliation(
    anchor,
    async () => {
      identityOpRan = true
    },
    {
      getProcessExecutionIdentity: () => {
        identityProbe.reach()
        return new Promise(() => {})
      },
      getProcessIncarnation,
      signal: identityController.signal,
    },
  )
  await identityProbe.reached
  await abortEndsWait(
    t,
    waitingOnIdentity,
    identityController,
    new Error('abort identity probe'),
  )
  t.false(identityOpRan)

  const incarnationController = new AbortController()
  const incarnationProbe = createSyncPoint()
  let incarnationOpRan = false
  const waitingOnIncarnation = withFileSystemReconciliation(
    anchor,
    async () => {
      incarnationOpRan = true
    },
    {
      getProcessExecutionIdentity: async () => completeIdentity,
      getProcessIncarnation: () => {
        incarnationProbe.reach()
        return new Promise(() => {})
      },
      signal: incarnationController.signal,
    },
  )
  await incarnationProbe.reached
  await abortEndsWait(
    t,
    waitingOnIncarnation,
    incarnationController,
    new Error('abort incarnation probe'),
  )
  t.false(incarnationOpRan)

  const retryController = new AbortController()
  const retrying = createSyncPoint()
  let probeReads = 0
  let retryOpRan = false
  const waitingOnRetry = withFileSystemReconciliation(
    anchor,
    async () => {
      retryOpRan = true
    },
    {
      getProcessExecutionIdentity: async () => {
        probeReads += 1
        if (probeReads === 2) {
          retrying.reach()
        }
        return incompleteIdentity
      },
      getProcessIncarnation,
      // Never expires, so the loop cannot end by running out of budget.
      identityWaitTimeout: Number.POSITIVE_INFINITY,
      signal: retryController.signal,
    },
  )
  // The loop is now in its delay between two probes.
  await retrying.reached
  const readsAtAbort = probeReads
  await abortEndsWait(
    t,
    waitingOnRetry,
    retryController,
    new Error('abort identity retry loop'),
  )
  t.false(retryOpRan)
  await delay(80)
  t.is(probeReads, readsAtAbort)
  t.deepEqual(await collectReconciliationLocks(t.context.tmpDir), [])
})

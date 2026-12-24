import { execFile } from 'node:child_process'
import { readFile, readlink } from 'node:fs/promises'
import { join } from 'node:path'
import { performance } from 'node:perf_hooks'

import {
  createReconciliationLockDeadline,
  delayReconciliationPoll,
  type ReconciliationLockDeadline,
  rejectOnReconciliationAbort,
} from './deadline.js'

const processIncarnationCommandTimeout = 2_000
// One-shot host identity probes run once per process and must outlive slow
// first-start tools (e.g. powershell cold start on fresh CI VMs); per-PID
// incarnation probes run in poll loops and keep the shorter timeout.
const processExecutionIdentityCommandTimeout = 15_000
const incompleteProcessExecutionIdentityCacheDuration =
  processIncarnationCommandTimeout
const processIncarnationObservationCacheDuration = 1_000
// A failed current-process incarnation probe (e.g. powershell hitting its
// kill timeout on a loaded host) is retried at most this often, so a burst
// of sequential lock acquisitions pays one probe instead of one each.
const processIncarnationProbeRetryCooldown = 1_000

interface ProcessIncarnationObservation {
  expiresAt: number
  incarnation: string | null
}

export interface ProcessExecutionIdentity {
  boot: string | null
  bootSession: string | null
  machine: string | null
  namespace: string | null
}

const processIncarnationObservations = new Map<
  number,
  ProcessIncarnationObservation
>()
let linuxBootId: string | undefined

export function missingProcessExecutionIdentityComponents(
  identity: ProcessExecutionIdentity,
) {
  return (
    [
      ['machine', identity.machine],
      ['boot', identity.boot],
      ['namespace', identity.namespace],
    ] as const
  )
    .filter(([, value]) => value === null)
    .map(([name]) => name)
    .join(', ')
}

export function isValidProcessIncarnation(
  incarnation: unknown,
): incarnation is string | null | undefined {
  return (
    incarnation === undefined ||
    incarnation === null ||
    (typeof incarnation === 'string' &&
      incarnation.length > 0 &&
      incarnation.length <= 512 &&
      !hasControlCharacter(incarnation))
  )
}

export function isValidProcessIdentityPart(
  value: unknown,
): value is string | null | undefined {
  return (
    value === undefined ||
    value === null ||
    (typeof value === 'string' &&
      value.length > 0 &&
      value.length <= 1024 &&
      !hasControlCharacter(value))
  )
}

function hasControlCharacter(value: string) {
  for (let index = 0; index < value.length; index += 1) {
    const code = value.charCodeAt(index)
    if (code <= 0x1f || code === 0x7f) {
      return true
    }
  }
  return false
}

export function processIncarnationFormat(incarnation: string) {
  if (
    /^linux-proc:[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}:\d+$/i.test(
      incarnation,
    )
  ) {
    return 'linux-proc'
  }
  if (/^windows-start:\d+$/.test(incarnation)) {
    return 'windows-start'
  }
  if (/^ps-lstart:[A-Za-z0-9_-]+$/.test(incarnation)) {
    return 'ps-lstart'
  }
}

export function processExists(pid: number) {
  try {
    process.kill(pid, 0)
    return true
  } catch (error) {
    return (error as NodeJS.ErrnoException).code === 'EPERM'
  }
}

export function createProcessIncarnationGetter(
  readIncarnation: () => Promise<string | null>,
  failureRetryCooldown: number,
  now: () => number = () => performance.now(),
) {
  // The current process incarnation is fixed for the process lifetime; only
  // the probe reading it can fail. A success is cached forever and an
  // in-flight probe is shared. A failure is reused for the cooldown window
  // so a burst of sequential lock acquisitions on a probe-failing host (e.g.
  // powershell hitting its kill timeout under load) spawns one probe instead
  // of one per acquisition.
  let incarnation: string | undefined
  let activeProbe: Promise<string | null> | undefined
  let retryAt = 0
  return function getProcessIncarnation() {
    if (incarnation !== undefined) {
      return Promise.resolve(incarnation)
    }
    if (activeProbe !== undefined) {
      return activeProbe
    }
    if (now() < retryAt) {
      return Promise.resolve(null)
    }
    const probe = readIncarnation()
    activeProbe = probe
    void probe.then(
      (observed) => {
        if (observed !== null) {
          incarnation = observed
        } else {
          retryAt = now() + failureRetryCooldown
        }
        if (activeProbe === probe) {
          activeProbe = undefined
        }
      },
      () => {
        retryAt = now() + failureRetryCooldown
        if (activeProbe === probe) {
          activeProbe = undefined
        }
      },
    )
    return probe
  }
}

export const getCurrentProcessIncarnation = createProcessIncarnationGetter(
  () => readProcessIncarnation(process.pid),
  processIncarnationProbeRetryCooldown,
)

export function createProcessExecutionIdentityGetter(
  readIdentity: () => Promise<ProcessExecutionIdentity>,
  incompleteCacheDuration: number,
  now: () => number = () => performance.now(),
) {
  // Complete host identity is stable for this process. A missing component can
  // be a transient command timeout, so retain it only long enough to rate-limit
  // owner-state polling before probing again.
  let observation:
    | {
        identity: ProcessExecutionIdentity
        retryAt: number
      }
    | undefined
  let activeProbe: Promise<ProcessExecutionIdentity> | undefined

  return function getProcessExecutionIdentity() {
    if (
      observation !== undefined &&
      isCompleteProcessExecutionIdentity(observation.identity)
    ) {
      return Promise.resolve(observation.identity)
    }
    if (activeProbe !== undefined) {
      return activeProbe
    }
    if (observation !== undefined && now() < observation.retryAt) {
      return Promise.resolve(observation.identity)
    }

    const probe = readIdentity().then((identity) => {
      const previousIdentity = observation?.identity
      const mergedIdentity = {
        boot: identity.boot ?? previousIdentity?.boot ?? null,
        bootSession:
          identity.bootSession ?? previousIdentity?.bootSession ?? null,
        machine: identity.machine ?? previousIdentity?.machine ?? null,
        namespace: identity.namespace ?? previousIdentity?.namespace ?? null,
      }
      observation = {
        identity: mergedIdentity,
        retryAt: isCompleteProcessExecutionIdentity(mergedIdentity)
          ? Number.POSITIVE_INFINITY
          : now() + incompleteCacheDuration,
      }
      return mergedIdentity
    })
    activeProbe = probe
    void probe.then(
      () => {
        if (activeProbe === probe) {
          activeProbe = undefined
        }
      },
      () => {
        if (observation !== undefined) {
          observation.retryAt = now() + incompleteCacheDuration
        }
        if (activeProbe === probe) {
          activeProbe = undefined
        }
      },
    )
    return probe
  }
}

export function isCompleteProcessExecutionIdentity(
  identity: ProcessExecutionIdentity,
) {
  return (
    identity.boot !== null &&
    identity.machine !== null &&
    identity.namespace !== null
  )
}

// An owner written with an incomplete identity can never be verified or
// reclaimed (processOwnerState fails closed), so publishing one would wedge
// the lock until manual cleanup. Re-probe within the wait budget instead, then
// report the outcome: callers degrade to lock-free operation rather than fail.
// Slow-but-working probes win on the first read regardless of the budget; the
// budget only bounds riding out fast probe failures.
export async function resolveProcessExecutionIdentityForLocking(
  getIdentity: () => Promise<ProcessExecutionIdentity>,
  waitBudget: ReconciliationLockDeadline,
): Promise<
  | { complete: true; identity: ProcessExecutionIdentity }
  | { complete: false; identity: ProcessExecutionIdentity }
> {
  while (true) {
    waitBudget.signal?.throwIfAborted()
    const identity = await rejectOnReconciliationAbort(
      getIdentity(),
      waitBudget.signal,
    )
    if (isCompleteProcessExecutionIdentity(identity)) {
      return { complete: true, identity }
    }
    if (performance.now() >= waitBudget.expiresAt) {
      return { complete: false, identity }
    }
    await delayReconciliationPoll(
      Math.max(0, Math.min(20, waitBudget.expiresAt - performance.now())),
      waitBudget.signal,
    )
  }
}

export type ProcessExecutionIdentityResolution = Awaited<
  ReturnType<typeof resolveProcessExecutionIdentityForLocking>
>

export const getCurrentProcessExecutionIdentity =
  createProcessExecutionIdentityGetter(
    readProcessExecutionIdentity,
    incompleteProcessExecutionIdentityCacheDuration,
  )

const degradedProcessExecutionIdentityMemoDuration = 30_000
// One build pays the probe-failure wait once: a degraded outcome is memoized
// briefly so later acquisitions in this process skip the wait loop. 30s
// outlives a single build but not separate invocations.
let degradedProcessExecutionIdentityMemo: { decidedAt: number } | undefined

export function clearDegradedProcessExecutionIdentityMemo() {
  degradedProcessExecutionIdentityMemo = undefined
}

export async function resolveDefaultProcessExecutionIdentityForLocking(
  identityWaitTimeout: number,
  signal?: AbortSignal,
): Promise<ProcessExecutionIdentityResolution> {
  const memo = degradedProcessExecutionIdentityMemo
  if (
    memo !== undefined &&
    performance.now() - memo.decidedAt <
      degradedProcessExecutionIdentityMemoDuration
  ) {
    signal?.throwIfAborted()
    const identity = await rejectOnReconciliationAbort(
      getCurrentProcessExecutionIdentity(),
      signal,
    )
    if (isCompleteProcessExecutionIdentity(identity)) {
      degradedProcessExecutionIdentityMemo = undefined
      return { complete: true, identity }
    }
    return { complete: false, identity }
  }
  const resolution = await resolveProcessExecutionIdentityForLocking(
    getCurrentProcessExecutionIdentity,
    createReconciliationLockDeadline(identityWaitTimeout, signal),
  )
  degradedProcessExecutionIdentityMemo = resolution.complete
    ? undefined
    : { decidedAt: performance.now() }
  return resolution
}

async function readProcessExecutionIdentity(): Promise<ProcessExecutionIdentity> {
  if (process.platform === 'linux') {
    const [bootId, machineId, productUuid, pidNamespace] = await Promise.all([
      readLinuxBootId(),
      readValidatedIdentityFile('/etc/machine-id', /^[0-9a-f]{32}$/i),
      readValidatedIdentityFile(
        '/sys/class/dmi/id/product_uuid',
        /^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$/i,
      ),
      readlink('/proc/self/ns/pid').catch(() => null),
    ])
    return {
      boot: bootId,
      bootSession: null,
      machine: machineId
        ? `linux-machine:${machineId}:${productUuid ?? 'unknown'}`
        : null,
      namespace:
        pidNamespace !== null && /^pid:\[\d+\]$/.test(pidNamespace)
          ? `linux-pid-namespace:${pidNamespace}`
          : null,
    }
  }
  if (process.platform === 'win32') {
    const systemRoot = process.env.SystemRoot
    const reg = systemRoot ? join(systemRoot, 'System32', 'reg.exe') : 'reg.exe'
    const powershell = systemRoot
      ? join(
          systemRoot,
          'System32',
          'WindowsPowerShell',
          'v1.0',
          'powershell.exe',
        )
      : 'powershell.exe'
    const [machineOutput, boot] = await Promise.all([
      executeProcessIncarnationCommand(
        reg,
        [
          'query',
          String.raw`HKLM\SOFTWARE\Microsoft\Cryptography`,
          '/v',
          'MachineGuid',
        ],
        process.env,
        processExecutionIdentityCommandTimeout,
      ),
      executeProcessIncarnationCommand(
        powershell,
        [
          '-NoLogo',
          '-NoProfile',
          '-NonInteractive',
          '-Command',
          '(Get-CimInstance Win32_OperatingSystem).LastBootUpTime.ToUniversalTime().Ticks',
        ],
        process.env,
        processExecutionIdentityCommandTimeout,
      ),
    ])
    const machineGuid = machineOutput?.match(
      /\bMachineGuid\s+REG_SZ\s+([0-9a-f-]+)\s*$/i,
    )?.[1]
    return {
      boot: boot !== null && /^\d+$/.test(boot) ? `windows-boot:${boot}` : null,
      bootSession: null,
      machine: machineGuid
        ? `windows-machine:${machineGuid.toLowerCase()}`
        : null,
      namespace: 'windows-global',
    }
  }
  if (process.platform === 'darwin') {
    const [machineOutput, bootSessionOutput, bootTimeOutput] =
      await Promise.all([
        executeProcessIncarnationCommand(
          '/usr/sbin/ioreg',
          ['-rd1', '-c', 'IOPlatformExpertDevice'],
          process.env,
          processExecutionIdentityCommandTimeout,
        ),
        executeProcessIncarnationCommand(
          '/usr/sbin/sysctl',
          ['-n', 'kern.bootsessionuuid'],
          process.env,
          processExecutionIdentityCommandTimeout,
        ),
        executeProcessIncarnationCommand(
          '/usr/sbin/sysctl',
          ['-n', 'kern.boottime'],
          process.env,
          processExecutionIdentityCommandTimeout,
        ),
      ])
    const platformUuid = machineOutput?.match(
      /"IOPlatformUUID"\s*=\s*"([0-9a-f-]+)"/i,
    )?.[1]
    const bootSessionUuid = bootSessionOutput?.match(
      /^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$/i,
    )?.[0]
    const bootSeconds = bootTimeOutput?.match(/\bsec\s*=\s*(\d+)/)?.[1]
    return {
      // Keep the seconds encoding in `boot` so old binaries compare the same
      // session safely. New binaries prefer the UUID and also recognize the
      // UUID-only encoding emitted by the short-lived intermediate format.
      boot: bootSeconds ? `darwin-boot:${bootSeconds}` : null,
      bootSession: bootSessionUuid
        ? `darwin-boot:${bootSessionUuid.toLowerCase()}`
        : null,
      machine: platformUuid
        ? `darwin-machine:${platformUuid.toLowerCase()}`
        : null,
      namespace: 'darwin-global',
    }
  }
  return {
    boot: null,
    bootSession: null,
    machine: null,
    namespace: null,
  }
}

async function readValidatedIdentityFile(path: string, pattern: RegExp) {
  try {
    const value = (await readFile(path, 'utf8')).trim().toLowerCase()
    return pattern.test(value) ? value : null
  } catch {
    return null
  }
}

export async function observeProcessIncarnation(
  pid: number,
  expectedIncarnation: string,
) {
  if (pid === process.pid) {
    return getCurrentProcessIncarnation()
  }
  const now = performance.now()
  const cached = processIncarnationObservations.get(pid)
  // A cached equality can only delay PID-reuse detection. Never reclaim from
  // a cached mismatch because the PID may have been reused since observation.
  if (
    cached &&
    cached.expiresAt > now &&
    cached.incarnation === expectedIncarnation
  ) {
    return cached.incarnation
  }
  const incarnation = await readProcessIncarnation(pid)
  processIncarnationObservations.set(pid, {
    expiresAt: performance.now() + processIncarnationObservationCacheDuration,
    incarnation,
  })
  return incarnation
}

async function readProcessIncarnation(pid: number): Promise<string | null> {
  if (process.platform === 'linux') {
    return readLinuxProcessIncarnation(pid)
  }
  if (process.platform === 'win32') {
    return readWindowsProcessIncarnation(pid)
  }
  return readPosixProcessIncarnation(pid)
}

async function readLinuxProcessIncarnation(pid: number) {
  try {
    const [content, bootId] = await Promise.all([
      readFile(`/proc/${pid}/stat`, 'utf8'),
      readLinuxBootId(),
    ])
    if (bootId === null) {
      return null
    }
    const commandEnd = content.lastIndexOf(')')
    if (commandEnd === -1) {
      return null
    }
    const fields = content
      .slice(commandEnd + 1)
      .trim()
      .split(/\s+/)
    const startTime = fields[19]
    return startTime && /^\d+$/.test(startTime)
      ? `linux-proc:${bootId}:${startTime}`
      : null
  } catch {
    return null
  }
}

async function readLinuxBootId() {
  if (linuxBootId !== undefined) {
    return linuxBootId
  }
  try {
    const bootId = (await readFile('/proc/sys/kernel/random/boot_id', 'utf8'))
      .trim()
      .toLowerCase()
    if (!/^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$/.test(bootId)) {
      return null
    }
    linuxBootId = bootId
    return bootId
  } catch {
    return null
  }
}

async function readWindowsProcessIncarnation(pid: number) {
  const systemRoot = process.env.SystemRoot
  const powershell = systemRoot
    ? join(
        systemRoot,
        'System32',
        'WindowsPowerShell',
        'v1.0',
        'powershell.exe',
      )
    : 'powershell.exe'
  const startTime = await executeProcessIncarnationCommand(powershell, [
    '-NoLogo',
    '-NoProfile',
    '-NonInteractive',
    '-Command',
    `try { (Get-Process -Id ${pid} -ErrorAction Stop).StartTime.ToUniversalTime().Ticks } catch { exit 1 }`,
  ])
  return startTime && /^\d+$/.test(startTime)
    ? `windows-start:${startTime}`
    : null
}

async function readPosixProcessIncarnation(pid: number) {
  const startTime = await executeProcessIncarnationCommand(
    '/bin/ps',
    ['-o', 'lstart=', '-p', String(pid)],
    {
      ...process.env,
      LANG: 'C',
      LC_ALL: 'C',
      TZ: 'UTC',
    },
  )
  return startTime
    ? `ps-lstart:${Buffer.from(startTime).toString('base64url')}`
    : null
}

export function executeProcessIncarnationCommand(
  command: string,
  args: string[],
  env: NodeJS.ProcessEnv = process.env,
  timeout: number = processIncarnationCommandTimeout,
): Promise<string | null> {
  return new Promise((resolveCommand) => {
    // Node reports only some spawn failures (ENOENT, EACCES, EAGAIN, EMFILE,
    // ENFILE) through the callback; others, such as EPERM when a sandbox
    // refuses to run the setuid /bin/ps, are thrown synchronously.
    try {
      execFile(
        command,
        args,
        {
          encoding: 'utf8',
          env,
          timeout,
          windowsHide: true,
        },
        (error, stdout) => {
          if (error) {
            resolveCommand(null)
            return
          }
          const output = stdout.trim()
          resolveCommand(output || null)
        },
      )
    } catch {
      resolveCommand(null)
    }
  })
}

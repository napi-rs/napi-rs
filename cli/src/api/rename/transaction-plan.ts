import { mkdtemp, rm, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'

import { commitFileSystemTransaction } from '../../utils/index.js'

interface PreparedWrite {
  content: Buffer
  destination: string
  mode: number
  removeBeforeWrite?: string
}

export class RenameTransactionPlan {
  readonly removals = new Set<string>()
  readonly writes = new Map<string, PreparedWrite>()

  addWrite(
    destination: string,
    content: Buffer | string,
    mode: number,
    removeBeforeWrite?: string,
  ) {
    const buffer = Buffer.isBuffer(content) ? content : Buffer.from(content)
    const existing = this.writes.get(destination)
    if (existing) {
      if (
        !existing.content.equals(buffer) ||
        existing.mode !== mode ||
        existing.removeBeforeWrite !== removeBeforeWrite
      ) {
        throw new Error(
          `Rename prepared conflicting updates for ${destination}`,
        )
      }
      return
    }
    this.writes.set(destination, {
      content: buffer,
      destination,
      mode,
      removeBeforeWrite,
    })
  }

  hasWrite(destination: string) {
    return this.writes.has(destination)
  }
}

export async function executeRenameTransaction(
  projectRoot: string,
  plan: RenameTransactionPlan,
) {
  if (plan.writes.size === 0 && plan.removals.size === 0) {
    return
  }

  const stagingRoot = await mkdtemp(join(tmpdir(), 'napi-rename-stage-'))
  try {
    const writes = []
    let sequence = 0
    for (const prepared of plan.writes.values()) {
      const source = join(stagingRoot, String(sequence++))
      await writeFile(source, prepared.content, { mode: prepared.mode })
      writes.push({
        destination: prepared.destination,
        mode: prepared.mode,
        removeBeforeWrite: prepared.removeBeforeWrite,
        source,
      })
    }

    await commitFileSystemTransaction(projectRoot, writes, [...plan.removals])
  } finally {
    await rm(stagingRoot, { force: true, recursive: true })
  }
}

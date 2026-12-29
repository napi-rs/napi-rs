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

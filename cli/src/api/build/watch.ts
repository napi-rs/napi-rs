import type { Writable } from 'node:stream'

const WATCH_BUILD_FINISHED_RE = /Finished\s(`dev`|`release`)/

export function createWatchStderrWriter(target: Writable = process.stderr): {
  write: (chunk: string) => void
  dispose: () => void
} {
  let disconnected = false
  let disposed = false
  let pendingWrites = 0

  const detachIfDone = () => {
    if (disposed && pendingWrites === 0) {
      target.off('error', onError)
    }
  }

  const onError = (error: NodeJS.ErrnoException) => {
    if (error.code === 'EPIPE' || error.code === 'ERR_STREAM_DESTROYED') {
      disconnected = true
      return
    }
    if (target.listenerCount('error') === 1) {
      throw error
    }
  }
  target.on('error', onError)

  return {
    write(chunk: string) {
      if (disconnected || target.destroyed || !target.writable) {
        return
      }
      pendingWrites += 1
      try {
        target.write(chunk, (error) => {
          if (error) {
            onError(error as NodeJS.ErrnoException)
          }
          pendingWrites -= 1
          // Defer detach past the nextTick queue so any async `error` event
          // queued by `Writable` after the write callback is still handled.
          setImmediate(detachIfDone).unref()
        })
      } catch (error) {
        pendingWrites -= 1
        onError(error as NodeJS.ErrnoException)
        setImmediate(detachIfDone).unref()
      }
    },
    dispose() {
      disposed = true
      setImmediate(detachIfDone).unref()
    },
  }
}

export function attachWatchStderr(
  stderr: NodeJS.ReadableStream,
  onOutput: (chunk: string) => void,
  onBuildFinished: () => void,
): void {
  stderr.setEncoding('utf8')
  let pendingLine = ''

  const checkLine = (line: string) => {
    if (WATCH_BUILD_FINISHED_RE.test(line)) {
      onBuildFinished()
    }
  }

  stderr.on('data', (chunk: string) => {
    onOutput(chunk)
    pendingLine += chunk
    const lines = pendingLine.split(/\r?\n/)
    pendingLine = lines.pop() ?? ''
    for (const line of lines) {
      checkLine(line)
    }
  })

  stderr.on('end', () => {
    if (pendingLine.length > 0) {
      const trailing = pendingLine
      pendingLine = ''
      checkLine(trailing)
    }
  })
}

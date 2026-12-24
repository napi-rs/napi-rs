export type JsonRecord = Record<string, unknown>

export function defineJsonProperty(
  target: JsonRecord,
  key: string,
  value: unknown,
) {
  Object.defineProperty(target, key, {
    configurable: true,
    enumerable: true,
    value,
    writable: true,
  })
}

export function createJsonRecord() {
  return Object.create(null) as JsonRecord
}

export function asJsonRecord(value: unknown): JsonRecord | undefined {
  return typeof value === 'object' && value !== null && !Array.isArray(value)
    ? (value as JsonRecord)
    : undefined
}

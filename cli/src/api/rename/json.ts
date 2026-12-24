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

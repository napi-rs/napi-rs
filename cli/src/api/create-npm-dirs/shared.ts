import { debugFactory } from '../../utils/index.js'

export const debug = debugFactory('create-npm-dirs')

export function asJsonRecord(
  value: unknown,
): Record<string, unknown> | undefined {
  return typeof value === 'object' && value !== null && !Array.isArray(value)
    ? (value as Record<string, unknown>)
    : undefined
}

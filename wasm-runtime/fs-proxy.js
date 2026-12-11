// @ts-check

/**
 * @param {unknown} value
 */
const getType = (value) => {
  if (value === undefined) return 0
  if (value === null) return 1
  if (isBuffer(value)) return 10
  const t = typeof value
  if (t === 'boolean') return 2
  if (t === 'number') return 3
  if (t === 'string') return 4
  if (t === 'object') return 6
  if (t === 'bigint') return 9
  return -1
}

/**
 * @param {unknown} value
 * @returns {value is Uint8Array}
 */
const isBuffer = (value) => {
  const BufferCtor = globalThis.Buffer
  if (typeof BufferCtor?.isBuffer === 'function') {
    return BufferCtor.isBuffer(value)
  }
  return value instanceof Uint8Array && value.constructor?.name === 'Buffer'
}

const RESPONSE_HEADER_SIZE = 16
const RESPONSE_PAYLOAD_SIZE = 10240
const RESPONSE_BUFFER_SIZE = RESPONSE_HEADER_SIZE + RESPONSE_PAYLOAD_SIZE

const STATUS_SUCCESS = 0
const STATUS_ERROR = 1
// the payload did not fit, the caller has to provide a bigger buffer
const STATUS_OVERFLOW = 2
const STATUS_WAITING = 21

/**
 * @param {Int32Array} sab
 * @param {Uint8Array} payload
 */
const writeResponsePayload = (sab, payload) => {
  if (payload.length > sab.byteLength - RESPONSE_HEADER_SIZE) {
    throw new RangeError('payload overflow')
  }
  new Uint8Array(sab.buffer).set(payload, RESPONSE_HEADER_SIZE)
}

/**
 * @param {import('memfs').IFs} memfs
 * @param {any} value
 * @param {ReturnType<typeof getType>} type
 * @returns {Uint8Array}
 */
const encodeValue = (memfs, value, type) => {
  switch (type) {
    case 0:
    case 1:
      return new Uint8Array(0)
    case 2: {
      const view = new Int32Array(1)
      view[0] = value ? 1 : 0
      return new Uint8Array(view.buffer)
    }
    case 3: {
      const view = new Float64Array(1)
      view[0] = value
      return new Uint8Array(view.buffer)
    }
    case 4: {
      const view = new TextEncoder().encode(value)
      return view
    }
    case 10:
      return new Uint8Array(value)
    case 6: {
      function storeConstructor(obj, memfs, processed = new WeakSet()) {
        if (!obj || typeof obj !== 'object') {
          return
        }

        if (processed.has(obj)) {
          return
        }

        processed.add(obj)

        const [entry] =
          Object.entries(memfs).filter(
            ([_key, v]) => v === obj.constructor,
          )[0] ?? []
        if (entry) {
          Object.defineProperty(obj, '__constructor__', {
            configurable: true,
            writable: true,
            enumerable: true,
            value: entry,
          })
        }

        for (const value of Object.values(obj)) {
          storeConstructor(value, memfs, processed)
        }
      }

      storeConstructor(value, memfs)

      const json = JSON.stringify(value, (_, value) => {
        if (typeof value === 'bigint') {
          return `BigInt(${String(value)})`
        }
        if (value instanceof Error) {
          return {
            ...value,
            message: value.message,
            stack: value.stack,
            __error__: value.constructor.name,
          }
        }
        return value
      })
      const view = new TextEncoder().encode(json)
      return view
    }
    case 9: {
      return new TextEncoder().encode(String(value))
    }
    case -1:
    default:
      throw new Error('unsupported data')
  }
}

/**
 * @param {typeof import('memfs')} memfs
 * @param {Uint8Array} payload
 * @param {number} type
 * @returns {any}
 */
const decodeValue = (memfs, payload, type) => {
  if (type === 0) return undefined
  if (type === 1) return null
  if (type === 2)
    return Boolean(new Int32Array(payload.buffer, payload.byteOffset, 1)[0])
  if (type === 3)
    return new Float64Array(payload.buffer, payload.byteOffset, 1)[0]
  if (type === 4) return new TextDecoder().decode(payload.slice())
  if (type === 10) {
    const BufferCtor = globalThis.Buffer
    if (typeof BufferCtor?.from === 'function') {
      return BufferCtor.from(payload)
    }
    return payload.slice()
  }
  if (type === 6) {
    const obj = JSON.parse(
      new TextDecoder().decode(payload.slice()),
      (_key, value) => {
        if (typeof value === 'string') {
          const matched = value.match(/^BigInt\((-?\d+)\)$/)
          if (matched && matched[1]) {
            return BigInt(matched[1])
          }
        }
        return value
      },
    )

    function loadConstructor(obj, memfs, processed = new WeakSet()) {
      if (!obj || typeof obj !== 'object') {
        return
      }

      if (processed.has(obj)) {
        return
      }

      processed.add(obj)

      if (obj.__constructor__) {
        const ctor = obj.__constructor__
        delete obj.__constructor__
        // classes such as `Dirent` are not exported by the `memfs` module itself,
        // only by the `fs` object it creates
        const Ctor = memfs[ctor] ?? memfs.fs?.[ctor]
        if (Ctor) {
          Object.setPrototypeOf(obj, Ctor.prototype)
        }
      }

      for (const value of Object.values(obj)) {
        loadConstructor(value, memfs, processed)
      }
    }

    loadConstructor(obj, memfs)

    if (obj.__error__) {
      const name = obj.__error__
      const ErrorConstructor = globalThis[name] || Error
      delete obj.__error__
      const err = new ErrorConstructor(obj.message)
      Object.defineProperty(err, 'stack', {
        configurable: true,
        enumerable: false,
        writable: true,
        value: err.stack,
      })
      Object.defineProperty(err, Symbol.toStringTag, {
        configurable: true,
        enumerable: false,
        writable: true,
        value: name,
      })
      for (const [k, v] of Object.entries(obj)) {
        if (k === 'message' || k === 'stack') continue
        err[k] = v
      }
      return err
    }
    return obj
  }
  if (type === 9) {
    return BigInt(new TextDecoder().decode(payload.slice()))
  }
  throw new Error('unsupported data')
}

/**
 * @param {import('memfs').IFs} fs
 * @returns {(e: { data: { __fs__: { sab: Int32Array, type: keyof import('memfs').IFs, payload: any[], token?: number, cancel?: boolean } } }) => void}
 */
// oxlint-disable-next-line no-unused-vars -- fixed in an upcoming release
export const createOnMessage = (fs) => {
  /**
   * Responses that did not fit into the buffer provided by the caller.
   * They are copied into a bigger buffer when the caller asks for it.
   * @type {Map<number, { status: number, type: number, payload: Uint8Array }>}
   */
  const pendingResponses = new Map()
  let nextToken = 0

  /**
   * @param {Int32Array} sab
   * @param {number} status
   * @param {number} type
   * @param {Uint8Array} payload
   */
  const respond = (sab, status, type, payload) => {
    Atomics.store(sab, 1, type)
    Atomics.store(sab, 2, payload.length)
    if (payload.length > sab.byteLength - RESPONSE_HEADER_SIZE) {
      const token = (nextToken = (nextToken % 0x7fffffff) + 1)
      pendingResponses.set(token, { status, type, payload })
      Atomics.store(sab, 3, token)
      Atomics.store(sab, 0, STATUS_OVERFLOW)
      return
    }
    writeResponsePayload(sab, payload)
    Atomics.store(sab, 0, status)
  }

  return function onMessage(e) {
    if (e.data.__fs__) {
      /**
       * 0..4                    status(int32_t):        21(waiting) 0(success) 1(error) 2(overflow)
       * 4..8                    type(napi_valuetype):   0(undefined) 1(null) 2(boolean) 3(number) 4(string) 6(jsonstring) 9(bigint) 10(buffer) -1(unsupported)
       * 8..12                   payload_size(uint32_t)
       * 12..16                  token(int32_t):         only set for status 2(overflow)
       * 16..16 + payload_size   payload_content
       *
       * The caller allocates a buffer for the response. If the payload is larger than
       * the buffer, only status, type, payload_size and token are written. The caller
       * then allocates a buffer of the right size and sends `{ token, sab }` (or
       * `{ token, cancel: true }` if it can not), the response is written to the new buffer.
       */
      const { sab, type, payload, token, cancel } = e.data.__fs__
      if (token !== undefined) {
        const pending = pendingResponses.get(token)
        pendingResponses.delete(token)
        if (!pending || cancel) return
        try {
          respond(sab, pending.status, pending.type, pending.payload)
        } finally {
          Atomics.notify(sab, 0)
        }
        return
      }
      const fn = fs[type]
      try {
        const ret = fn.apply(fs, payload)
        const t = getType(ret)
        const v = encodeValue(fs, ret, t)
        respond(sab, STATUS_SUCCESS, t, v)
      } catch (/** @type {any} */ err) {
        let t = getType(err)
        let v
        try {
          if (t === -1) {
            throw new Error('unsupported data')
          }
          v = encodeValue(fs, err, t)
        } catch {
          const fallback = (() => {
            try {
              return String(err)
            } catch {
              return 'Unserializable thrown value'
            }
          })()
          t = getType(fallback)
          v = encodeValue(fs, fallback, t)
        }
        respond(sab, STATUS_ERROR, t, v)
      } finally {
        Atomics.notify(sab, 0)
      }
    }
  }
}

/**
 * @param {typeof import('memfs')} memfs
 */
export const createFsProxy = (memfs) =>
  new Proxy(
    {},
    {
      get(_target, p, _receiver) {
        /**
         * @param {any[]} args
         */
        return function (...args) {
          const sab = new SharedArrayBuffer(RESPONSE_BUFFER_SIZE)
          const i32arr = new Int32Array(sab)
          Atomics.store(i32arr, 0, STATUS_WAITING)

          postMessage({
            __fs__: {
              sab: i32arr,
              type: p,
              payload: args,
            },
          })

          Atomics.wait(i32arr, 0, STATUS_WAITING)

          let response = i32arr
          if (Atomics.load(response, 0) === STATUS_OVERFLOW) {
            // the response is bigger than the buffer, ask for it again in a bigger one
            const size = Atomics.load(response, 2)
            const token = Atomics.load(response, 3)
            let largeSab
            try {
              largeSab = new SharedArrayBuffer(
                Math.ceil((RESPONSE_HEADER_SIZE + size) / 4) * 4,
              )
            } catch (err) {
              postMessage({ __fs__: { token, cancel: true } })
              throw err
            }
            response = new Int32Array(largeSab)
            Atomics.store(response, 0, STATUS_WAITING)
            postMessage({ __fs__: { sab: response, token } })
            Atomics.wait(response, 0, STATUS_WAITING)
          }

          const status = Atomics.load(response, 0)
          const type = Atomics.load(response, 1)
          const size = Atomics.load(response, 2)
          const content = new Uint8Array(
            response.buffer,
            RESPONSE_HEADER_SIZE,
            size,
          )
          const value = decodeValue(memfs, content, type)
          if (status === STATUS_ERROR) {
            throw value
          }
          return value
        }
      },
    },
  )

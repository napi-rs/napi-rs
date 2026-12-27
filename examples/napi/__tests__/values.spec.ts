import { Buffer } from 'node:buffer'
import { exec, spawnSync } from 'node:child_process'
import { join, dirname } from 'node:path'
import { fileURLToPath, parse as parseLegacyUrl } from 'node:url'
import { getEventListeners } from 'node:events'
import { createReadStream } from 'node:fs'
import { readFile as nodeReadFile } from 'node:fs/promises'
import { Readable } from 'node:stream'
import {
  ReadableStream,
  type ReadableStreamDefaultController,
} from 'node:stream/web'
import { Worker } from 'node:worker_threads'
import { Subject, take } from 'rxjs'
import Sinon, { spy } from 'sinon'

import 'core-js/features/promise/with-resolvers.js'

import {
  DEFAULT_COST,
  add,
  fibonacci,
  call0,
  call1,
  call2,
  apply0,
  apply1,
  callFunction,
  callFunctionWithArg,
  callFunctionWithArgAndCtx,
  createReferenceOnFunction,
  referenceAsCallback,
  contains,
  concatLatin1,
  concatStr,
  concatUtf16,
  createZeroCopyUtf16String,
  createZeroCopyLatin1String,
  createExternalUtf16String,
  createExternalLatin1String,
  createExternalLatin1Empty,
  createExternalLatin1Short,
  createExternalLatin1Long,
  createExternalLatin1WithLatin1Chars,
  createExternalLatin1CustomFinalize,
  createStaticLatin1String,
  createStaticUtf16String,
  testLatin1Methods,
  testUtf8Methods,
  roundtripStr,
  appendToOsString,
  joinPath,
  osStringIntoBytes,
  pathOrObject,
  pathParent,
  getNums,
  getWords,
  getTuple,
  getMapping,
  sumMapping,
  sumNums,
  getBtreeMapping,
  sumBtreeMapping,
  getIndexMapping,
  sumIndexMapping,
  indexmapPassthrough,
  passSetToJs,
  passSetToRust,
  btreeSetToJs,
  btreeSetToRust,
  getCwd,
  Animal,
  Kind,
  CopyPoint,
  CopySegment,
  ManualCopyPoint,
  acceptCopyPoint,
  acceptCopyPointEither,
  acceptCopyPointOption,
  acceptCopyPointOptionStrict,
  acceptCopyPointStrict,
  awaitCopyPointPromise,
  cloneCopySegment,
  createForeignWrappedObject,
  sumCopyPoints,
  copyThenAdd,
  mutThenCopy,
  mutateCopyPointWithCallback,
  readCopyPointFromArray,
  readCopyPointFromCallback,
  readCopyPointFromObject,
  refThenCopy,
  acceptManualCopyPoint,
  acceptCopyPointAsync,
  NinjaTurtle,
  ClassWithFactory,
  ClassWithFactoryPair,
  Rectangle,
  ClassWithConstructorGetter,
  CustomNumEnum,
  Context,
  GetterSetterWithClosures,
  enumToI32,
  listObjKeys,
  createObj,
  mapOption,
  readFile,
  throwError,
  throwErrorWithCause,
  jsErrorCallback,
  createErrorFromRetainedValue,
  jsErrorFromRetainedValue,
  jsTypeErrorFromRetainedValue,
  jsRangeErrorFromRetainedValue,
  jsErrorWithoutRetainedValue,
  jsTypeErrorWithoutRetainedValue,
  jsRangeErrorWithoutRetainedValue,
  tryCloneErrorOffThread,
  tryCloneErrorCauseOffThread,
  tryCloneErrorCauseTransitiveOffThread,
  tryCloneErrorOffThreadKeepReference,
  throwDetachedPendingException,
  customStatusCode,
  panic,
  readPackageJson,
  PackageJsonReader,
  getPackageJsonName,
  getBuffer,
  getEmptyBuffer,
  getEmptyTypedArray,
  asyncBufferToArray,
  readFileAsync,
  eitherStringOrNumber,
  returnEither,
  either3,
  either4,
  eitherPromiseInEitherA,
  eitherF64OrU32,
  withoutAbortController,
  withAbortController,
  asyncTaskReadFile,
  asyncTaskRejectWithCapturedValue,
  asyncTaskOptionalReturn,
  asyncTaskFinally,
  asyncResolveArray,
  asyncTaskArraybuffer,
  asyncMultiTwo,
  bigintAdd,
  createBigInt,
  createBigIntI64,
  bigintGetU64AsString,
  callThreadsafeFunction,
  threadsafeFunctionThrowError,
  threadsafeFunctionThrowErrorWithStatus,
  threadsafeFunctionBuildThrowErrorWithStatus,
  threadsafeFunctionClosureCapture,
  tsfnCallWithCallback,
  tsfnAsyncCall,
  tsfnThrowFromJs,
  tsfnThrowFromJsCatch,
  tsfnThrowFromJsCatchDropInThread,
  tsfnThrowFromJsCatchHandled,
  tsfnThrowFromJsCatchRecover,
  asyncPlus100,
  describePromiseRejection,
  describeCapturedValue,
  getGlobal,
  getUndefined,
  getNull,
  createUseNullableStruct,
  createNotUseNullableStruct,
  setSymbolInObj,
  createSymbol,
  createSymbolFor,
  createSymbolRef,
  threadsafeFunctionFatalMode,
  createExternal,
  getExternal,
  mutateExternal,
  createExternalString,
  createExternalRef,
  xxh2,
  xxh3,
  imperial,
  Temperature,
  TypeTagB,
  xxh64Alias,
  deep,
  tsRename,
  acceptArraybuffer,
  acceptSlice,
  u8ArrayToArray,
  i8ArrayToArray,
  u16ArrayToArray,
  i16ArrayToArray,
  u32ArrayToArray,
  i32ArrayToArray,
  u64ArrayToArray,
  i64ArrayToArray,
  f32ArrayToArray,
  f64ArrayToArray,
  acceptUint8ClampedSlice,
  acceptUint8ClampedSliceAndBufferSlice,
  assignUint8ClampedSliceToThis,
  convertU32Array,
  createExternalTypedArray,
  mutateTypedArray,
  mutateArraybuffer,
  receiveAllOptionalObject,
  objectGetNamedPropertyShouldPerformTypecheck,
  fnReceivedAliased,
  ALIAS,
  appendBuffer,
  returnNull,
  returnUndefined,
  Dog,
  Bird,
  Assets,
  receiveStrictObject,
  receiveClassOrNumber,
  JsClassForEither,
  receiveMutClassOrNumber,
  getStrFromObject,
  testSerdeRoundtrip,
  testSerdeValueToString,
  testSerdeValueToJsValue,
  makeDeepSerdeValue,
  testSerdeBigNumberPrecision,
  testSerdeBufferBytes,
  testSerdeNumberFromJs,
  testSerdeI64FromJs,
  testSerdeI128FromJs,
  testSerdeU128FromJs,
  testSerdeJsonFromJs,
  getBigintJsonValue,
  createObjWithProperty,
  receiveObjectOnlyFromJs,
  dateToNumber,
  chronoUtcDateToMillis,
  chronoLocalDateToMillis,
  chronoDateWithTimezoneToMillis,
  chronoDateFixtureReturn1,
  chronoDateFixtureReturn2,
  derefUint8Array,
  chronoDateAdd1Minute,
  bufferPassThrough,
  arrayBufferPassThrough,
  JsRepo,
  JsRemote,
  CssStyleSheet,
  CatchOnConstructor,
  CatchOnConstructor2,
  asyncReduceBuffer,
  callbackReturnPromise,
  callbackReturnPromiseAndSpawn,
  returnEitherClass,
  eitherFromOption,
  eitherFromObjects,
  overrideIndividualArgOnFunction,
  overrideIndividualArgOnFunctionWithCbArg,
  createObjectWithClassField,
  receiveObjectWithClassField,
  AnotherClassForEither,
  receiveDifferentClass,
  getNumArr,
  getNestedNumArr,
  CustomFinalize,
  plusOne,
  Width,
  captureErrorInCallback,
  bigintFromI128,
  bigintFromI64,
  acceptThreadsafeFunction,
  moduleRetentionRequests,
  acceptThreadsafeFunctionFatal,
  acceptThreadsafeFunctionTupleArgs,
  promiseInEither,
  runScript,
  tsfnReturnPromise,
  tsfnReturnPromiseTimeout,
  returnFromSharedCrate,
  chronoNativeDateTime,
  chronoNativeDateTimeReturn,
  throwAsyncError,
  getModuleFileName,
  throwSyntaxError,
  type AliasedStruct,
  returnObjectOnlyToJs,
  buildThreadsafeFunctionFromFunction,
  buildThreadsafeFunctionFromFunctionCalleeHandle,
  createOptionalExternal,
  getOptionalExternal,
  mutateOptionalExternal,
  panicInAsync,
  panicInAsyncWithFormattedMessage,
  CustomStruct,
  ClassWithLifetime,
  uInit8ArrayFromString,
  callThenOnPromise,
  callThenOnPromiseCapturing,
  callCatchOnPromise,
  callCatchOnPromiseCapturing,
  callFinallyOnPromise,
  createResolvedPromise,
  createRejectedPromise,
  StructuredKind,
  validateStructuredEnum,
  StructuredKindLowercase,
  validateStructuredEnumLowercase,
  createArraybuffer,
  getBufferSlice,
  createExternalBufferSlice,
  createBufferSliceFromCopiedData,
  bufferSliceFromDataReadBack,
  bufferSliceFromExternalReadBack,
  bufferSliceCopyFromReadBack,
  bufferSliceFromDataMutated,
  bufferSliceFromExternalMutated,
  bufferSliceCopyFromMutated,
  Reader,
  withinAsyncRuntimeIfAvailable,
  errorMessageContainsNullByte,
  returnCString,
  receiveBufferSliceWithLifetime,
  generateFunctionAndCallIt,
  getMyVec,
  setNullByteProperty,
  getNullByteProperty,
  receiveBindingVitePluginMeta,
  createObjectRef,
  objectWithCApis,
  getMappingWithHasher,
  getIndexMappingWithHasher,
  passSetWithHasherToJs,
  Rule,
  callRuleHandler,
  acceptStream,
  drainStreamCount,
  readThenCancel,
  cancelPendingRead,
  cancelReadableStream,
  ClosableStreamRead,
  cancelStashedOnJsThread,
  dropStashedCancelHandle,
  queuedCancelAtTeardownOutcome,
  readerWakerClonesAfterRead,
  createReadableStream,
  createReadableStreamWithObject,
  createReadableStreamFromClass,
  createErroringReadableStream,
  spawnThreadInThread,
  esmResolve,
  mergeTupleArray,
  TupleToArray,
  ClassInArray,
  getClassFromArray,
  extendsJavascriptError,
  shutdownRuntime,
  callAsyncWithUnknownReturnValue,
  shorterScope,
  shorterEscapableScope,
  tsfnThrowFromJsCallbackContainsTsfn,
  MyJsNamedClass,
  JSOnlyMethodsClass,
  RustOnlyMethodsClass,
  OriginalRustNameForJsNamedStruct,
  ComplexClass,
  createUint8ClampedArrayFromData,
  arrayBufferFromData,
  arrayBufferFromExternal,
  uint8ArrayFromData,
  createUint8ClampedArrayFromExternal,
  uint8ArrayFromExternal,
  arrayBufferFromExternalReadBack,
  uint8ArraySliceFromExternalReadBack,
  uint8ClampedSliceFromExternalReadBack,
  Thing,
  ThingList,
  createFunction,
  spawnFutureLifetime,
  promiseRawReturnClassInstance,
  ClassReturnInPromise,
  acceptUntypedTypedArray,
  acceptUntypedTypedArrayBytes,
  defineClass,
  callbackInSpawn,
  arrayParams,
  indexSetToRust,
  indexSetToJs,
  intoUtf8,
  withAbortSignalHandle,
  createI32ArrayFromExternal,
  optionalCallbackTypes,
  ReentrantBorrowOrderTest,
  createReentrantBorrowOrderTestTarget,
  cleanupReentrantBorrowOrderTestTargets,
  detachReentrantBorrowOrderTestTarget,
  EagerReleaseHolder,
} from '../index.cjs'
// import other stuff in `#[napi(module_exports)]`
import nativeAddon from '../index.cjs'

import { getGc } from './gc-helpers.js'
import { isEmscripten, noTokioAsync } from './test-env.js'
import { test } from './test.framework.js'

const __dirname = join(fileURLToPath(import.meta.url), '..')

// The Emscripten lanes set WASI_TEST too, but they unwind panics and reach
// the host file system.
const isWasi = Boolean(process.env.WASI_TEST) && !isEmscripten

test.after(() => {
  shutdownRuntime()
})

test('export const', (t) => {
  t.is(DEFAULT_COST, 12)
})

test('number', (t) => {
  t.is(add(1, 2), 3)
  t.is(fibonacci(5), 5)

  t.throws(
    // @ts-expect-error
    () => fibonacci(''),
    void 0,
    'Expect value to be Number, but received String',
  )
})

test('string', (t) => {
  t.true(contains('hello', 'ell'))
  t.false(contains('John', 'jn'))

  t.is(concatStr('æ¶½¾DEL'), 'æ¶½¾DEL + Rust 🦀 string!')
  t.is(concatLatin1('æ¶½¾DEL'), 'æ¶½¾DEL + Rust 🦀 string!')
  t.is(
    concatUtf16('JavaScript 🌳 你好 napi'),
    'JavaScript 🌳 你好 napi + Rust 🦀 string!',
  )
  t.is(
    roundtripStr('what up?!\u0000after the NULL'),
    'what up?!\u0000after the NULL',
  )
  t.is(returnCString(), 'Hello from C string!')
  t.is(createZeroCopyUtf16String(), 'abc')
  t.is(createZeroCopyLatin1String(), 'Hello')
  t.is(createExternalUtf16String(), 'External UTF16')
  t.is(createExternalLatin1String(), 'External Latin1')
  t.is(createStaticLatin1String(), 'Static Latin1 string')
  t.is(createStaticUtf16String(), 'Static UTF16')
  t.is(intoUtf8('Hello'), 'Hello')

  // Edge-case lengths for the `String` / `Utf16String` / `Latin1String`
  // conversion buffers: empty, one unit, non-BMP and long (> 1 KiB)
  const suffix = ' + Rust 🦀 string!'
  const longAscii = 'napi-rs '.repeat(512)
  const longMixed = 'aé你🌳'.repeat(512)
  for (const s of ['', 'a', '🌳', longAscii, longMixed]) {
    t.is(concatStr(s), s + suffix)
    t.is(concatUtf16(s), s + suffix)
  }
  for (const s of ['', 'a', 'ÿ', longAscii, 'æ¶½¾'.repeat(512)]) {
    t.is(concatLatin1(s), s + suffix)
  }
  for (const s of [
    '©' + longAscii,
    longAscii + 'ÿ',
    'æ¶½¾'.repeat(512),
    '©'.repeat(40),
    longAscii + '你',
    '🌳' + longAscii,
    longMixed,
    // U+0100 has lead byte 0xC4, the first one Latin-1 cannot hold
    'Ā' + 'a'.repeat(70),
    'ÿ' + 'a'.repeat(70),
    // NUL inside a transcoded string over 64 bytes
    'ab\0©'.repeat(30),
    'ab\0你'.repeat(30),
    // first non-ASCII char at the very end: UTF-16 content takes the UTF-8
    // fallback, Latin-1 content is still transcoded
    longAscii + '😀',
    longAscii + '\0©',
  ]) {
    t.is(roundtripStr(s), s)
  }
})

test('JsStringUtf8 methods', (t) => {
  for (const input of [
    '',
    'Hello',
    'JavaScript 🌳 你好 napi',
    'what up?!\u0000after the NULL',
  ]) {
    const bytes = Array.from(Buffer.from(input))
    t.deepEqual(testUtf8Methods(input), {
      asStr: input,
      length: bytes.length,
      isEmpty: bytes.length === 0,
      asSlice: bytes,
      intoOwned: input,
      take: bytes,
    })
  }

  // A lone surrogate has no UTF-8 encoding. V8 writes U+FFFD, emnapi merges it
  // with the next code unit, so only check that all accessors agree.
  const lone = testUtf8Methods('a\uD800b')
  t.is(lone.intoOwned, lone.asStr)
  t.deepEqual(lone.take, lone.asSlice)
  t.is(lone.length, lone.asSlice.length)
  t.is(Buffer.from(lone.asSlice).toString('utf8'), lone.asStr)
})

test('OsString / OsStr', (t) => {
  t.is(appendToOsString('foo'), 'foo + Rust 🦀 string!')
  t.is(appendToOsString(''), ' + Rust 🦀 string!')
})

test('PathBuf / Path', (t) => {
  t.is(joinPath('foo', 'bar'), join('foo', 'bar'))
  t.is(joinPath(join('tmp', 'dir'), 'baz.txt'), join('tmp', 'dir', 'baz.txt'))
  const nested = join('tmp', 'dir', 'baz.txt')
  t.is(pathParent(nested), dirname(nested))
  t.is(pathParent('baz.txt'), '')
})

const pathSuffix = ' + Rust 🦀 string!'

test('PathLike buffer input', (t) => {
  t.is(appendToOsString(Buffer.from('foo')), 'foo' + pathSuffix)
  t.is(appendToOsString(Buffer.alloc(0)), pathSuffix)
  t.is(joinPath(Buffer.from('foo'), 'bar'), join('foo', 'bar'))
  t.is(appendToOsString(Buffer.from('xxfoo').subarray(2)), 'foo' + pathSuffix)

  t.throws(() =>
    appendToOsString(new Uint8Array(Buffer.from('foo')) as unknown as string),
  )
  t.throws(() => appendToOsString(new Uint16Array([1]) as unknown as string))
  t.throws(() => appendToOsString(1 as unknown as string))

  const raw = Buffer.from([0xff, 0xfe])
  if (process.platform === 'win32') {
    // Decoded as WTF-8, like libuv: a lone surrogate survives, junk does not.
    t.is(
      appendToOsString(Buffer.from([0x61, 0xed, 0xa0, 0x80])),
      'a\ud800' + pathSuffix,
    )
    t.throws(() => appendToOsString(raw), {
      message: 'A Buffer path must be valid WTF-8 on Windows',
    })
  } else {
    t.deepEqual(osStringIntoBytes(raw), raw)
  }
})

test('PathLike file URL input', (t) => {
  const fileUrl =
    process.platform === 'win32'
      ? new URL('file:///C:/foo/bar')
      : new URL('file:///tmp/foo%20bar')
  t.is(appendToOsString(fileUrl), fileURLToPath(fileUrl) + pathSuffix)
  t.is(joinPath(fileUrl, 'baz.txt'), join(fileURLToPath(fileUrl), 'baz.txt'))

  // Not a path in `Either`, but a plain `PathBuf` argument keeps Node's error.
  // WASI builds are checked for the message only.
  const schemeError = t.throws(() =>
    appendToOsString(new URL('http://example.com/')),
  )
  t.is(schemeError?.message, 'The URL must be of scheme file')
  if (!process.env.WASI_TEST) {
    t.is(
      (schemeError as NodeJS.ErrnoException | undefined)?.code,
      'ERR_INVALID_URL_SCHEME',
    )
  }
  t.throws(() =>
    appendToOsString(
      process.platform === 'win32'
        ? new URL('file:///C:/foo%2Fbar')
        : new URL('file:///tmp/a%2Fb'),
    ),
  )
  if (process.platform === 'win32') {
    t.throws(() => appendToOsString(new URL('file:///C:/foo%5Cbar')))
  }
  t.throws(() =>
    appendToOsString(parseLegacyUrl('file:///tmp/a') as unknown as string),
  )
})

test('PathLike in Either', (t) => {
  t.is(pathOrObject('foo'), 'path:foo')
  t.is(pathOrObject(Buffer.from('foo')), 'path:foo')
  const fileUrl =
    process.platform === 'win32'
      ? new URL('file:///C:/foo/bar')
      : new URL('file:///tmp/foo')
  t.is(pathOrObject(fileUrl), `path:${fileURLToPath(fileUrl)}`)
  // Only a `file:` URL validates as a path; `fileURLToPath` would throw.
  t.is(pathOrObject(new URL('http://example.com/')), 'object')
  t.is(pathOrObject({}), 'object')
  // The getter's exception is taken (on Node 20 too), so `Object` is tried.
  t.is(
    pathOrObject({
      get href(): string {
        throw new RangeError('href')
      },
    }),
    'object',
  )
  // A cyclic `cause` must not overflow the stack while it is captured.
  const cyclicHref = {
    get href(): string {
      const error = new Error('cyclic href') as Error & { cause?: unknown }
      error.cause = error
      throw error
    },
  }
  t.is(pathOrObject(cyclicHref), 'object')
  t.throws(() => pathParent(cyclicHref as unknown as string), {
    message: 'cyclic href',
  })
})

test('PathLike file URL needs process.getBuiltinModule', (t) => {
  // Node 18 and Node 20 before 20.16 have no `process.getBuiltinModule`.
  // Spawned, because it must be gone before the addon converts a URL.
  const loader = join(__dirname, '..', 'index.cjs')
  const result = spawnSync(
    process.execPath,
    [
      '-e',
      `
      delete process.getBuiltinModule
      const { appendToOsString } = require(${JSON.stringify(loader)})
      let error
      try {
        appendToOsString(new URL('file:///tmp/foo'))
      } catch (e) {
        error = e.message
      }
      console.log('no-get-builtin-module ' + JSON.stringify({
        error,
        fromString: appendToOsString('foo'),
      }))
      `,
    ],
    { encoding: 'utf8', env: process.env, timeout: 60_000 },
  )
  const output = `${result.stdout}\n${result.stderr}`
  t.is(result.status, 0, output)
  const line = result.stdout
    .split('\n')
    .find((text) => text.startsWith('no-get-builtin-module '))
  t.truthy(line, output)
  t.deepEqual(JSON.parse(line!.slice('no-get-builtin-module '.length)), {
    error:
      'Converting a file URL to a path needs `process.getBuiltinModule` (Node.js 20.16+ or 22.3+). Pass `url.fileURLToPath(url)` instead.',
    fromString: 'foo' + pathSuffix,
  })
})

test('JsStringLatin1::from_external tests', (t) => {
  // Test with empty string
  t.is(createExternalLatin1Empty(), '')

  // Test with short string (likely to be copied by V8)
  t.is(createExternalLatin1Short(), 'Hi')

  // Test with long string (more likely to remain external)
  t.is(
    createExternalLatin1Long(),
    'This is a much longer string that is more likely to be kept as an external string by V8 rather than being copied',
  )

  // Test with actual Latin-1 extended characters
  // The string contains: "Hello ÀÁÂ ñòó"
  const latin1Result = createExternalLatin1WithLatin1Chars()
  t.is(latin1Result.length, 13)
  t.true(latin1Result.includes('Hello'))

  // Test with custom finalize hint
  t.is(createExternalLatin1CustomFinalize(), 'Custom finalize test')

  // Test Latin1 methods. The wrapper's Rust-side accessors mirror `buf`:
  // - On WASM (WASI/emnapi) and on native when V8 keeps the string external,
  //   `buf` slices the real bytes and the wrapper reports the full length.
  // - On native when V8 chooses to copy (sandbox mode and/or some short
  //   strings), the finalizer ran synchronously and `buf` is `&[]`; the
  //   wrapper then reports length 0 / isEmpty true / asSlice []. Recover
  //   the bytes via `JsString::into_latin1` on `.into_value()` if needed.
  const methodsTest = testLatin1Methods('Test string')
  if (methodsTest.length === 11) {
    t.is(methodsTest.isEmpty, false)
    t.deepEqual(methodsTest.asSlice, Array.from(Buffer.from('Test string')))
  } else {
    t.is(methodsTest.length, 0)
    t.is(methodsTest.isEmpty, true)
    t.deepEqual(methodsTest.asSlice, [])
  }

  // Test with empty input
  t.throws(() => testLatin1Methods(''), {
    message: 'Cannot create external string from empty data',
    code: 'InvalidArg',
  })
})

test('array', (t) => {
  t.deepEqual(getNums(), [1, 1, 2, 3, 5, 8])
  t.deepEqual(getWords(), ['foo', 'bar'])
  t.deepEqual(getTuple([1, 'test', 2]), 3)

  t.is(sumNums([1, 2, 3, 4, 5]), 15)
  t.deepEqual(getNumArr(), [1, 2])
  t.deepEqual(getNestedNumArr(), [[[1]], [[1]]])
})

test('map', (t) => {
  t.deepEqual(getMapping(), { a: 101, b: 102, '\0c': 103 })
  t.deepEqual(getMappingWithHasher(), { a: 101, b: 102 })
  t.is(sumMapping({ a: 101, b: 102, '\0c': 103 }), 306)
  t.deepEqual(getBtreeMapping(), { a: 101, b: 102, '\0c': 103 })
  t.is(sumBtreeMapping({ a: 101, b: 102, '\0c': 103 }), 306)
  t.deepEqual(getIndexMapping(), { a: 101, b: 102, '\0c': 103 })
  t.deepEqual(getIndexMappingWithHasher(), { a: 101, b: 102 })
  t.is(sumIndexMapping({ a: 101, b: 102, '\0c': 103 }), 306)
  // An `undefined` value skips its entry instead of failing the value conversion.
  t.is(sumMapping({ a: 1, b: undefined } as any), 1)
  t.is(sumBtreeMapping({ a: 1, b: undefined } as any), 1)
  t.is(sumIndexMapping({ a: 1, b: undefined } as any), 1)
  t.deepEqual(indexmapPassthrough({ a: 101, b: 102, '\0c': 103 }), {
    a: 101,
    b: 102,
    '\0c': 103,
  })
})

test('set', (t) => {
  t.notThrows(() => {
    passSetToRust(new Set(['a', 'b', 'c']))
    btreeSetToRust(new Set(['a', 'b', 'c']))
    indexSetToRust(new Set(['a', 'b', 'c']))
  })
  t.deepEqual(Array.from(passSetToJs()).sort(), ['a', 'b', 'c'])
  t.deepEqual(Array.from(passSetWithHasherToJs()).sort(), ['a', 'b', 'c'])
  t.deepEqual(Array.from(btreeSetToJs()).sort(), ['a', 'b', 'c'])
  t.deepEqual(Array.from(indexSetToJs()), ['a', 'b', 'c', 'd'])
})

test('enum', (t) => {
  t.deepEqual([Kind.Dog, Kind.Cat, Kind.Duck], [0, 1, 2])
  t.is(enumToI32(CustomNumEnum.Eight), 8)
})

test('enum is a plain object with enumerable, writable members', (t) => {
  // The generated types declare `const enum`s, which TypeScript refuses to use
  // as values (TS2475), so read the runtime objects through the untyped binding.
  const { Kind, CustomNumEnum, Status } = nativeAddon as unknown as Record<
    string,
    Record<string, unknown>
  >
  t.deepEqual(Object.keys(Kind), ['Dog', 'Cat', 'Duck'])
  t.deepEqual(Object.keys(CustomNumEnum), [
    'One',
    'Two',
    'Three',
    'Four',
    'Six',
    'Eight',
    'Nine',
    'Ten',
  ])
  t.deepEqual(Object.keys(Status), ['Pristine', 'Loading', 'Ready'])
  t.deepEqual(Object.values(Status), ['Pristine', 'Loading', 'Ready'])
  for (const [enumObject, name, value] of [
    [Kind, 'Dog', 0],
    [CustomNumEnum, 'Eight', 8],
    [Status, 'Ready', 'Ready'],
  ] as const) {
    t.deepEqual(
      Object.getOwnPropertyDescriptor(enumObject, name),
      { value, writable: true, enumerable: true, configurable: true },
      name,
    )
  }
})

test('structured enum', (t) => {
  const hello: StructuredKind = {
    type2: 'Hello',
  }
  const greeting: StructuredKind = {
    type2: 'Greeting',
    name: 'Napi-rs',
  }
  const optional: StructuredKind = {
    type2: 'Optional',
  }
  const optionalWithName: StructuredKind = {
    type2: 'Optional',
    name: 'Napi-rs',
  }
  const birthday: StructuredKind = {
    type2: 'Birthday',
    name: 'Napi-rs',
    age: 10,
  }
  const tuple: StructuredKind = {
    type2: 'Tuple',
    field0: 1,
    field1: 2,
  }
  t.deepEqual(hello, validateStructuredEnum(hello))
  t.deepEqual(greeting, validateStructuredEnum(greeting))
  t.deepEqual(optional, validateStructuredEnum(optional))
  t.deepEqual(optionalWithName, validateStructuredEnum(optionalWithName))
  t.deepEqual(birthday, validateStructuredEnum(birthday))
  t.deepEqual(tuple, validateStructuredEnum(tuple))
  t.throws(() => validateStructuredEnum({ type2: 'unknown' } as any))
  t.throws(() => validateStructuredEnum({ type2: 'Greeting' } as any))
  const missingDiscriminantErr = t.throws(() =>
    validateStructuredEnum({ name: 'Napi-rs' } as any),
  )
  t.is(missingDiscriminantErr?.message, 'Missing field `type2`')
  const invalidDiscriminantErr = t.throws(() =>
    validateStructuredEnum({ type2: 1 } as any),
  )
  t.is(
    invalidDiscriminantErr?.message,
    'Failed to convert JavaScript value `Number 1 ` into rust type `String` on StructuredKind.type2',
  )

  const hello2: StructuredKindLowercase = {
    type: 'hello',
  }
  const greeting2: StructuredKindLowercase = {
    type: 'greeting',
    name: 'Napi-rs',
  }
  const optional2: StructuredKindLowercase = {
    type: 'optional',
  }
  const optionalWithName2: StructuredKindLowercase = {
    type: 'optional',
    name: 'Napi-rs',
  }
  const birthday2: StructuredKindLowercase = {
    type: 'birthday',
    name: 'Napi-rs',
    age: 10,
  }
  const tuple2: StructuredKindLowercase = {
    type: 'tuple',
    field0: 1,
    field1: 2,
  }
  t.deepEqual(hello2, validateStructuredEnumLowercase(hello2))
  t.deepEqual(greeting2, validateStructuredEnumLowercase(greeting2))
  t.deepEqual(optional2, validateStructuredEnumLowercase(optional2))
  t.deepEqual(
    optionalWithName2,
    validateStructuredEnumLowercase(optionalWithName2),
  )
  t.deepEqual(birthday2, validateStructuredEnumLowercase(birthday2))
  t.deepEqual(tuple2, validateStructuredEnumLowercase(tuple2))
  t.throws(() => validateStructuredEnumLowercase({ type: 'unknown' } as any))
  t.throws(() => validateStructuredEnumLowercase({ type: 'greeting' } as any))
})

test('object optional field serialization', (t) => {
  const notNullable = createNotUseNullableStruct()
  t.deepEqual(notNullable, {
    requiredNumberField: 1,
    requiredStringField: 'required',
  })
  t.false('optionalNumberField' in notNullable)
  t.false('optionalStringField' in notNullable)

  t.deepEqual(createUseNullableStruct(), {
    requiredNumberField: 1,
    requiredStringField: 'required',
    nullableNumberField: null,
    nullableStringField: null,
  })
})

test('objects created from Rust have Object.prototype', (t) => {
  for (const obj of [
    returnObjectOnlyToJs(),
    createNotUseNullableStruct(),
    validateStructuredEnum({ type2: 'Greeting', name: 'Napi-rs' }),
  ]) {
    t.is(Object.getPrototypeOf(obj), Object.prototype)
  }
})

test('function call', async (t) => {
  t.is(
    call0((...args) => {
      console.error(args)
      t.is(args.length, 0)
      return 42
    }),
    42,
  )
  t.is(
    call1((a) => a + 10, 42),
    52,
  )
  t.is(
    call2((a, b) => a + b, 42, 10),
    52,
  )
  const ctx = new Animal(Kind.Dog, '旺财')
  apply0(ctx, function (this: Animal) {
    this.name = '可乐'
  })
  t.is(ctx.name, '可乐')
  const ctx2 = new Animal(Kind.Dog, '旺财')
  apply1(
    ctx2,
    function (this: Animal, name: string) {
      this.name = name
    },
    '可乐',
  )
  t.is(ctx2.name, '可乐')
  t.is(
    callFunction(() => 42),
    42,
  )
  t.is(
    callFunctionWithArg((a, b) => a + b, 42, 10),
    52,
  )
  const ctx3 = new Animal(Kind.Dog, '旺财')
  callFunctionWithArgAndCtx(
    ctx3,
    function (this: Animal, name: string) {
      this.name = name
    },
    '可乐',
  )
  t.is(ctx3.name, '可乐')
  if (!noTokioAsync) {
    const cbSpy = spy()
    await createReferenceOnFunction(cbSpy)
    t.is(cbSpy.callCount, 1)
  }
  t.is(
    referenceAsCallback((a, b) => a + b, 42, 10),
    52,
  )
  const fn = createFunction()
  t.is(fn(42), 242)
  // Verify the generated types
  t.notThrows(() => optionalCallbackTypes())
  t.notThrows(() => optionalCallbackTypes((arg) => arg))
})

test('copy class is accepted by value', async (t) => {
  const point = new CopyPoint(1, 2)
  t.is(acceptCopyPoint(point), 3)
  t.is(acceptCopyPointStrict(point), 3)
  t.is(acceptCopyPointOption(null), -1)
  t.is(acceptCopyPointOption(undefined), -1)
  t.is(acceptCopyPointOption(new CopyPoint(3, 4)), 7)
  t.is(acceptCopyPointOptionStrict(null), -1)
  t.is(acceptCopyPointOptionStrict(new CopyPoint(3, 4)), 7)
  t.throws(() => acceptCopyPointOptionStrict(123 as any), {
    message: /Option<Object>/,
  })
  t.is(acceptCopyPointEither(new CopyPoint(2, 5)), 7)
  t.is(acceptCopyPointEither(42), 42)
  t.is(sumCopyPoints([new CopyPoint(1, 1), new CopyPoint(2, 3)]), 7)
  if (!noTokioAsync) {
    t.is(await acceptCopyPointAsync(new CopyPoint(8, 1)), 9)
  }
  t.is(acceptManualCopyPoint(new ManualCopyPoint(5, 6)), 11)

  // Method taking `self` mutably and another `CopyPoint` by value on the same instance.
  const selfAdd = new CopyPoint(2, 3)
  t.is(selfAdd.addAssign(selfAdd), 10)
  t.is(selfAdd.x, 4)
  t.is(selfAdd.y, 6)

  const shared = new CopyPoint(1, 2)
  t.is(copyThenAdd(shared, shared), 6)
  t.is(shared.x, 2)
  t.is(shared.y, 4)
  t.is(refThenCopy(shared, shared), 12)

  const left = new CopyPoint(1, 2)
  const right = new CopyPoint(3, 4)
  t.is(mutThenCopy(left, right), 4)

  const aliased = new CopyPoint(1, 2)
  t.throws(() => mutThenCopy(aliased, aliased))
  t.throws(() =>
    mutateCopyPointWithCallback(aliased, () => {
      acceptCopyPoint(aliased)
    }),
  )
  t.is(
    mutateCopyPointWithCallback(aliased, () => {
      acceptCopyPoint(new CopyPoint(9, 1))
    }),
    4,
  )
  t.throws(() => acceptCopyPoint(1 as any))
  t.throws(() => acceptCopyPoint(new ManualCopyPoint(1, 2) as any))
  t.throws(() => acceptCopyPoint(createForeignWrappedObject(0x123456) as any))
  t.throws(() => acceptCopyPointStrict('nope' as any))

  // Paths behind a NativeBorrowBarrier (callback body, Promise, default ctor, field accessors).
  t.is(readCopyPointFromObject({ point: new CopyPoint(4, 5) }), 9)
  t.is(readCopyPointFromArray([new CopyPoint(6, 7)]), 13)
  t.is(
    readCopyPointFromCallback(() => new CopyPoint(10, 11)),
    21,
  )
  if (!noTokioAsync) {
    t.is(
      await awaitCopyPointPromise(Promise.resolve(new CopyPoint(12, 13))),
      25,
    )
  }

  const segment = new CopySegment(new CopyPoint(1, 2), new CopyPoint(3, 4))
  t.is(segment.start.x, 1)
  t.is(segment.start.y, 2)
  t.is(segment.end.x, 3)
  t.is(segment.end.y, 4)
  segment.start = new CopyPoint(7, 8)
  t.is(segment.start.x, 7)
  t.is(segment.start.y, 8)
  const cloned = cloneCopySegment(segment)
  t.is(cloned.start.x, 7)
  t.is(cloned.start.y, 8)
  t.is(cloned.end.x, 3)
  t.is(cloned.end.y, 4)
})

test('class', (t) => {
  const dog = new Animal(Kind.Dog, '旺财')

  t.is(dog.name, '旺财')
  t.is(dog.kind, Kind.Dog)
  t.is(dog.whoami(), 'Dog: 旺财')

  t.notThrows(() => {
    const rawMethod = dog.whoami
    dog.whoami = function (...args) {
      return rawMethod.apply(this, args)
    }
  })

  dog.name = '可乐'
  t.is(dog.name, '可乐')
  t.deepEqual(dog.returnOtherClass(), new Dog('Doge'))
  t.deepEqual(dog.returnOtherClassWithCustomConstructor(), new Bird('parrot'))
  t.is(
    dog.overrideIndividualArgOnMethod('Jafar', { n: 'Iago' }).name,
    'Jafar-Iago',
  )
  t.is(dog.returnOtherClassWithCustomConstructor().getCount(), 1234)
  t.is(dog.type, Kind.Dog)
  dog.type = Kind.Cat
  t.is(dog.type, Kind.Cat)
  const assets = new Assets()
  t.is(assets.get(1)?.filePath, 1)
  const turtle = NinjaTurtle.newRaph()
  t.is(turtle.returnThis(), turtle)
  t.is(NinjaTurtle.isInstanceOf(turtle), true)
  // Inject this to function
  const width = new Width(1)
  t.is(plusOne.call(width), 2)
  t.throws(() => {
    // @ts-expect-error
    plusOne.call('')
  })

  t.notThrows(() => {
    new CatchOnConstructor()
  })

  const classWithLifetime = new ClassWithLifetime()
  t.deepEqual(classWithLifetime.getName(), 'alie')
  t.deepEqual(Object.keys(classWithLifetime), ['inner'])

  if (!process.env.TEST_ZIG_CROSS) {
    t.throws(
      () => {
        new CatchOnConstructor2()
      },
      (() =>
        isWasi
          ? undefined
          : {
              message: 'CatchOnConstructor2 panic',
            })(),
    )
  }
})

test('mutable receiver is borrowed after reentrant input conversion', (t) => {
  const exercise = (
    label: string,
    invoke: (target: object, values: number[]) => void,
  ) => {
    const target = createReentrantBorrowOrderTestTarget(
      ReentrantBorrowOrderTest,
    )
    let getterRan = false
    const values = Object.defineProperty([], '0', {
      enumerable: true,
      get() {
        getterRan = true
        detachReentrantBorrowOrderTestTarget(target)
        return 1
      },
    }) as number[]

    let error: unknown
    try {
      invoke(target, values)
    } catch (caught) {
      error = caught
    } finally {
      t.is(cleanupReentrantBorrowOrderTestTargets(), 1)
    }

    t.true(getterRan)
    t.truthy(error, `${label} must unwrap its receiver after input conversion`)
  }

  exercise('mutable method', (target, values) => {
    ReentrantBorrowOrderTest.prototype.replaceValues.call(target, values)
  })
  exercise('mutable public field setter', (target, values) => {
    const setter = Object.getOwnPropertyDescriptor(
      ReentrantBorrowOrderTest.prototype,
      'values',
    )?.set
    t.truthy(setter)
    setter!.call(target, values)
  })

  let getterRan = false
  const target = createReentrantBorrowOrderTestTarget(ReentrantBorrowOrderTest)
  Object.defineProperty(target, '0', {
    enumerable: true,
    get() {
      getterRan = true
      detachReentrantBorrowOrderTestTarget(target)
      return 1
    },
  })

  let error: unknown
  try {
    ReentrantBorrowOrderTest.prototype.replaceValuesFromThis.call(target)
  } catch (caught) {
    error = caught
  } finally {
    t.is(cleanupReentrantBorrowOrderTestTargets(), 1)
  }

  t.true(getterRan)
  t.truthy(error, 'receiver must be unwrapped after injected input conversion')
})

test('shared receiver borrow is held across return-value conversion', (t) => {
  // `EagerReleaseHolder.items` returns `Vec<&str>` borrowed from an
  // `Option<Arc<Vec<String>>>` the `&mut self` `dropInner` method releases.
  // Converting the returned Vec writes JavaScript-observable array indices, so
  // an `Array.prototype` index setter reenters `dropInner` while the `&str`
  // elements still point into the strings it would free. The shared borrow
  // guard held across the whole call must reject that reentrant mutable
  // borrow; the conversion must then complete intact, and `dropInner` must
  // work again once the getter has returned.
  const holder = new EagerReleaseHolder()
  const reenteredAt: number[] = []
  let dropResult: boolean | undefined
  let dropError: unknown

  Object.defineProperty(Array.prototype, '1', {
    configurable: true,
    set(v: unknown) {
      reenteredAt.push(1)
      try {
        dropResult = holder.dropInner()
      } catch (caught) {
        dropError = caught
      }
      Object.defineProperty(this, '1', {
        value: v,
        writable: true,
        enumerable: true,
        configurable: true,
      })
    },
  })

  let items: string[]
  try {
    items = holder.items
  } finally {
    delete (Array.prototype as unknown as Record<string, unknown>)['1']
  }

  // (a) the reentrant mutable call threw the borrow-conflict error
  t.deepEqual(reenteredAt, [1], 'return-value conversion must reenter')
  t.is(dropResult, undefined)
  t.is(
    (dropError as Error)?.message,
    'The same native value cannot be borrowed mutably while another borrow is active',
  )

  // (b) every element converted intact
  t.deepEqual(items, [
    'A'.repeat(256),
    'B'.repeat(256),
    'C'.repeat(256),
    'D'.repeat(256),
  ])

  // (c) the mutable method succeeds after the getter returned
  t.true(holder.dropInner())
  t.false(holder.dropInner())
})

test('class with js_name', (t) => {
  // Test class instantiation and basic functionality
  const instance = new MyJsNamedClass('test_value')
  t.is(instance.getValue(), 'test_value')
  t.is(instance.multiplyValue(3), 'test_valuetest_valuetest_value')

  // Test type alias compatibility - OriginalRustNameForJsNamedStruct should be assignable from MyJsNamedClass
  const instanceForTypeCheck: OriginalRustNameForJsNamedStruct =
    new MyJsNamedClass('type_test')
  t.is(
    instanceForTypeCheck.getValue(),
    'type_test',
    'Type alias OriginalRustNameForJsNamedStruct should be assignable from MyJsNamedClass',
  )
  t.is(
    instanceForTypeCheck.multiplyValue(2),
    'type_testtype_test',
    'Methods should be callable via type alias',
  )

  // Test edge cases
  const emptyInstance = new MyJsNamedClass('')
  t.is(emptyInstance.getValue(), '', 'Should handle empty strings')
  t.is(emptyInstance.multiplyValue(0), '', 'Should handle zero multiplication')

  // Test with special characters
  const specialInstance = new MyJsNamedClass('hello 🚀 world')
  t.is(
    specialInstance.getValue(),
    'hello 🚀 world',
    'Should handle unicode characters',
  )
  t.is(
    specialInstance.multiplyValue(2),
    'hello 🚀 worldhello 🚀 world',
    'Should multiply unicode strings correctly',
  )
})

test('struct with js_name and methods only (no constructor)', (t) => {
  // Test that structs with js_name but no constructor still have their methods in type definitions
  // This was a bug where methods would disappear if there was no constructor/factory method

  // The fact that this test compiles successfully means the type definitions are correct
  // We verify that:
  // 1. JSOnlyMethodsClass is the exported class name (not RustOnlyMethodsClass)
  // 2. RustOnlyMethodsClass is a type alias for JSOnlyMethodsClass
  // 3. Both have the methods processData() and getLength()

  // Test type compatibility - this will fail to compile if types are wrong
  const testTypeCompatibility = (instance: JSOnlyMethodsClass) => {
    // These assignments will cause TypeScript compilation errors if methods are missing
    const processDataFn: () => string = instance.processData
    const getLengthFn: () => number = instance.getLength
    return { processDataFn, getLengthFn }
  }

  // Test type alias compatibility
  const testAliasCompatibility = (instance: RustOnlyMethodsClass) => {
    const processDataFn: () => string = instance.processData
    const getLengthFn: () => number = instance.getLength
    return { processDataFn, getLengthFn }
  }

  // Test that RustOnlyMethodsClass is assignable to JSOnlyMethodsClass
  const mockInstance = { data: 'test' } as JSOnlyMethodsClass
  const aliasInstance: RustOnlyMethodsClass = mockInstance

  // If we get here, the types compiled successfully
  t.pass(
    'Type definitions are correct - js_name struct with methods only works properly',
  )

  // Verify we can call the test functions without compilation errors
  t.notThrows(
    () => testTypeCompatibility(mockInstance),
    'JSOnlyMethodsClass methods should be accessible',
  )
  t.notThrows(
    () => testAliasCompatibility(aliasInstance),
    'RustOnlyMethodsClass alias methods should be accessible',
  )
})

test('define class', (t) => {
  const DynamicRustClass = defineClass()
  const instance = new DynamicRustClass(42)
  t.is(instance.rustMethod(), 42)
})

test.skipIf(noTokioAsync)('async self in class', async (t) => {
  const b = new Bird('foo')
  t.is(await b.getNameAsync(), 'foo')
})

test('class with a constructor on the struct and factories', async (t) => {
  t.is(new Rectangle(2, 3).area(), 6)
  t.throws(() => new Rectangle(undefined as never, 1))

  const square = Rectangle.square(4)
  t.true(square instanceof Rectangle)
  t.is(square.area(), 16)

  if (!noTokioAsync) {
    t.is((await Rectangle.squareLater(5)).area(), 25)
    t.is((await Rectangle.unitLater()).area(), 1)
    await t.throwsAsync(() => Rectangle.squareLater(0), {
      message: 'size is zero',
    })
  }
})

test('class with a getter named constructor', (t) => {
  t.is(new ClassWithConstructorGetter(3).value, 3)
})

test.skipIf(noTokioAsync)(
  'an async class factory that fails does not keep the class alive',
  async (t) => {
    const gc = await getGc()
    if (!gc) {
      t.fail('gc is not available')
      return
    }
    for (const size of [0, 'not a number' as never]) {
      const classes = await Promise.all(
        Array.from({ length: 5 }, async () => {
          class Square extends Rectangle {}
          await t.throwsAsync(async () => Square.squareLater(size))
          return new WeakRef(Square)
        }),
      )
      const alive = () => classes.filter((ref) => ref.deref()).length
      // A leak keeps all of them. The garbage collector may find one of them on the stack.
      for (let i = 0; i < 20 && alive() > 1; i++) {
        await new Promise((resolve) => setTimeout(resolve, 10))
        gc()
      }
      t.true(alive() <= 1, `${alive()} classes are alive`)
    }
  },
)

test('a factory of a subclass of a class with a constructor on the struct', (t) => {
  // The constructor of the struct is skipped for the object of the factory, and for no other.
  const create = () => [new Rectangle(1, 2), Rectangle.square(3)]
  for (const beforeSuper of [true, false]) {
    class Framed extends Rectangle {
      inner: Rectangle[]
      constructor(width: number, height: number, isInner = false) {
        const early = beforeSuper && create()
        super(width, height)
        this.inner = early || create()
        if (!isInner) {
          this.inner.push(new Framed(2, 5, true))
        }
      }
    }
    for (const framed of [Framed.square(5) as Framed, new Framed(5, 5)]) {
      t.true(framed instanceof Framed)
      t.is(framed.area(), 25)
      t.deepEqual(
        framed.inner.map((rectangle) => rectangle.area()),
        [2, 9, 10],
      )
    }
  }
})

test('a factory of a subclass gives every object its own value', (t) => {
  class Stray extends Animal {}
  const create = () => [
    new Rectangle(1, 2).area(),
    new TypeTagB(3).getValue(),
    ClassWithFactory.withName('Goose').name,
    Animal.withKind(Kind.Cat).name,
    new Animal(Kind.Cat, 'Tom').name,
    new Stray(Kind.Cat, 'Stray').name,
  ]
  for (const beforeSuper of [true, false]) {
    class Pet extends Animal {
      others: unknown[]
      constructor(kind: Kind, name: string, isOther = false) {
        const early = beforeSuper && create()
        super(kind, name)
        this.others = early || create()
        if (!isOther) {
          this.others.push(new Pet(Kind.Cat, 'Kitty', true).name)
        }
      }
    }
    for (const pet of [
      Pet.withKind(Kind.Dog) as Pet,
      new Pet(Kind.Dog, 'Default'),
    ]) {
      t.true(pet instanceof Pet)
      t.is(pet.name, 'Default')
      t.deepEqual(pet.others, [
        2,
        3,
        'Goose',
        'Default',
        'Tom',
        'Stray',
        'Kitty',
      ])
    }
  }
})

test('a factory of a function that creates an object of the class', (t) => {
  const { withKind } = Animal
  function Pet(kind: Kind) {
    const pet = new Animal(kind, 'Tom')
    return Object.setPrototypeOf(pet, Pet.prototype)
  }
  Object.setPrototypeOf(Pet.prototype, Animal.prototype)
  Pet.withKind = withKind
  const Wrapper = (create: (kind: Kind, name: string) => Animal) =>
    Object.assign(
      function (kind: Kind) {
        return create(kind, 'Tom')
      },
      { withKind },
    )
  const proxy = new Proxy(Animal, {
    construct: (target, args: [Kind, string]) => new target(...args),
  })
  class Extended extends proxy {}

  const pet = Pet.withKind(Kind.Cat)
  t.true(pet instanceof Pet)
  t.is(pet.name, 'Default')
  Object.setPrototypeOf(Pet, Animal)
  t.is(Pet.withKind(Kind.Cat).name, 'Default')
  const wrapper = Wrapper((...args) => new Animal(...args))
  t.is(wrapper.withKind(Kind.Cat).name, 'Default')
  t.is(proxy.withKind(Kind.Cat).name, 'Default')
  t.is(Extended.withKind(Kind.Cat).name, 'Default')
  t.is(new Animal(Kind.Cat, 'Tom').name, 'Tom')

  // Other objects do not change which one the factory gets.
  let first: Animal
  const withSpare = new Proxy(Animal, {
    construct(target, args: [Kind, string], newTarget) {
      first = new target(Kind.Cat, 'Spare')
      return Reflect.construct(target, args, newTarget)
    },
  })
  t.is(withSpare.withKind(Kind.Cat).name, 'Default')
  const bound = function (this: unknown, ...args: [Kind, string]) {
    t.is(new Rectangle(1, 2).area(), 2)
    return new Animal(...args)
  }.bind(null)
  t.is(
    withKind.call(bound as unknown as typeof Animal, Kind.Cat).name,
    'Default',
  )
  const withOthers = Wrapper((...args) => {
    first = new Animal(...args)
    t.is(ClassWithFactory.withName('Goose').name, 'Goose')
    t.is(new Animal(Kind.Cat, 'Tom').name, 'Tom')
    return first
  })
  t.is(withOthers.withKind(Kind.Cat).name, 'Default')
  const traced = new Proxy(Animal, {
    get(target, key, receiver) {
      t.is(new TypeTagB(1).getValue() + new TypeTagB(2).getValue(), 3)
      return Reflect.get(target, key, receiver)
    },
    construct: (target, args: [Kind, string]) => new target(...args),
  })
  t.is(traced.withKind(Kind.Cat).name, 'Default')
})

test('a factory of a subclass whose constructor does more than `super()`', (t) => {
  class Stray extends Animal {}
  class Returning extends Animal {
    constructor(kind: Kind, name: string) {
      super(kind, name)
      return new Stray(Kind.Cat, 'Stray')
    }
  }
  t.is(Returning.withKind(Kind.Dog).name, 'Default')
  t.is(new Returning(Kind.Dog, 'Rex').name, 'Stray')

  class Parent extends Animal {
    child?: Parent
    constructor(kind: Kind, name = 'Child', hasChild = true) {
      const child = hasChild ? new Parent(kind, name, false) : undefined
      super(kind, name)
      this.child = child
    }
  }
  t.is(Parent.withKind(Kind.Cat).name, 'Default')
  t.is(new Parent(Kind.Cat, 'Rex').child!.name, 'Rex')

  class Mixed extends Animal {
    constructor(kind: Kind, name: string) {
      super(kind, name)
      Reflect.apply(TypeTagB, this, [1])
    }
  }
  t.is(Mixed.withKind(Kind.Cat).name, 'Default')
  class MixedStruct extends Animal {
    constructor(kind: Kind, name: string) {
      super(kind, name)
      Reflect.apply(Rectangle, this, [1, 2])
    }
  }
  t.is(MixedStruct.withKind(Kind.Cat).name, 'Default')
  // On WASI, `instanceof` runs this trap first, and then the native constructor gets another answer.
  const withPrototype = (getPrototype: () => object) => {
    let reads = 0
    const proxy: object = new Proxy(
      {},
      { getPrototypeOf: () => (++reads % 2 ? null : getPrototype()) },
    )
    return proxy
  }
  const endless = withPrototype(() => endless)
  const throwing = withPrototype(() => {
    throw new Error('getPrototypeOf')
  })
  for (const receiver of [endless, throwing]) {
    class Calling extends Animal {
      value: number
      constructor(kind: Kind, name: string) {
        super(kind, name)
        Reflect.apply(TypeTagB, receiver, [1])
        this.value = new TypeTagB(2).getValue()
      }
    }
    const calling = Calling.withKind(Kind.Cat) as Calling
    t.is(calling.name, 'Default')
    t.is(calling.value, 2)
  }
  function Tile(this: Rectangle, width: number, height: number) {
    Reflect.apply(Rectangle, this, [width, height])
  }
  Tile.square = Rectangle.square
  Tile.prototype = Object.create(Rectangle.prototype)
  t.is(Tile.square(3).width, 3)

  const pool: Animal[] = []
  class Pooled extends Animal {
    constructor(kind: Kind, name: string) {
      if (pool.length) {
        return pool.pop()!
      }
      super(kind, name)
    }
  }
  class Keeper extends Animal {
    constructor(kind: Kind, name: string) {
      super(kind, name)
      const direct = new Pooled(Kind.Cat, 'Tom')
      // The argument of another constructor creates this one.
      const rules = Object.defineProperty([''], 0, {
        get: () => `${pool.push(new Pooled(Kind.Cat, 'Tim'))}`,
      })
      t.is(new CssStyleSheet('sheet', rules).rules.getRules().length, 1)
      pool.push(direct)
    }
  }
  t.is(Keeper.withKind(Kind.Dog).name, 'Default')
  const [tim, tom] = pool
  t.is(tim.name, 'Tim')
  t.is(tom.name, 'Tom')
  t.is(Pooled.withKind(Kind.Cat), tom)
  t.is(Pooled.withKind(Kind.Cat), tim)
  t.is(tom.name, 'Default')
  t.is(tim.name, 'Default')

  // The same for a class whose constructor is on the struct.
  class ReturningStruct extends Rectangle {
    constructor(width: number, height: number) {
      super(width, height)
      return new Rectangle(1, 2)
    }
  }
  t.is(ReturningStruct.square(3).area(), 9)
  t.is(new ReturningStruct(3, 3).area(), 2)
  const tiles: Rectangle[] = []
  class PooledStruct extends Rectangle {
    constructor(width: number, height: number) {
      if (tiles.length) {
        return tiles.pop()!
      }
      super(width, height)
    }
  }
  class KeeperStruct extends Rectangle {
    constructor(width: number, height: number) {
      super(width, height)
      tiles.push(new PooledStruct(1, 2))
    }
  }
  t.is(KeeperStruct.square(3).area(), 9)
  const [tile] = tiles
  t.is(tile.area(), 2)
  t.is(PooledStruct.square(4), tile)
  t.is(tile.area(), 16)

  // A factory passes no arguments to the constructor.
  class Labelled extends Animal {
    label: TypeTagB
    constructor(kind: Kind, name: string, size: number) {
      super(kind, name)
      this.label = new TypeTagB(size)
    }
  }
  t.is(Labelled.withKind(Kind.Cat).name, 'Default')
  t.is(new Labelled(Kind.Cat, 'Tom', 4).label.getValue(), 4)
  t.throws(() => new Labelled(Kind.Cat, 'Tom', undefined!), {
    code: 'NumberExpected',
  })
})

test('class factory', (t) => {
  const duck = ClassWithFactory.withName('Default')
  t.is(duck.name, 'Default')

  const ret = duck.setName('D')
  t.is(ret.name, 'D')
  t.is(ret, duck)

  duck.name = '周黑鸭'
  t.is(duck.name, '周黑鸭')

  const doge = Animal.withKind(Kind.Dog)
  t.is(doge.name, 'Default')

  doge.name = '旺财'
  t.is(doge.name, '旺财')

  const error = t.throws(() => new ClassWithFactory())
  t.true(
    error?.message.startsWith(
      'Class contains no `constructor`, can not new it!',
    ),
  )
})

test('class method returning &mut Self', (t) => {
  const duck = ClassWithFactory.withName('Default')

  t.is(
    duck.appendName('-a').appendName('-b').setName('D').appendName('-c'),
    duck,
  )
  t.is(duck.name, 'D-c')

  t.is(duck.appendNonEmptyName('-d').appendNonEmptyName('-e'), duck)
  t.throws(() => duck.appendNonEmptyName(''), { message: 'suffix is empty' })
  t.is(duck.appendShortName('-f'), duck)
  t.throws(() => duck.appendShortName('long'), {
    code: 'Panic',
    message: 'suffix is too long',
  })
  t.is(duck.name, 'D-c-d-e-f')
})

test('static class method returning &Self', (t) => {
  const duck = ClassWithFactory.withName('Duck')
  const goose = ClassWithFactory.withName('Goose')

  t.is(ClassWithFactory.pick(duck), duck)
  t.is(ClassWithFactory.rename(duck, 'D'), duck)
  t.is(duck.name, 'D')
  t.is(ClassWithFactory.pickLast([duck, goose]), goose)
  t.throws(() => ClassWithFactory.pickLast([]), {
    code: 'Panic',
    message: 'values is empty',
  })

  const pair = new ClassWithFactoryPair('a', 'b')
  for (const second of [false, true]) {
    t.throws(() => ClassWithFactory.pickFromPair(pair, second), {
      code: 'InvalidArg',
      message:
        'The value returned by `ClassWithFactory.pickFromPair` does not belong to a live JavaScript object',
    })
  }
})

test.skipIf(noTokioAsync)('async class method returning &Self', async (t) => {
  const duck = ClassWithFactory.withName('Duck')

  t.is(await duck.flush(), duck)
  t.is(await (await duck.appendNameLater('-a')).appendNameLater('-b'), duck)
  t.is(duck.name, 'Duck-a-b')
  await t.throwsAsync(duck.appendNameLater(''), { message: 'suffix is empty' })
  // The borrow of a settled call is released.
  t.is(duck.appendName('-c'), duck)
  t.is(await ClassWithFactory.pickLater(duck), duck)
})

test.skipIf(noTokioAsync)(
  'an object is alive until its async method resolves with it',
  async (t) => {
    const gc = await getGc()
    const pending = Array.from({ length: 100 }, (_, i) =>
      i % 2
        ? ClassWithFactory.withName(`${i}`).appendNameLater('!')
        : ClassWithFactory.pickLater(ClassWithFactory.withName(`${i}!`)),
    )
    for (let i = 0; i < 5; i++) {
      gc?.()
      await new Promise((resolve) => setImmediate(resolve))
    }
    const names = (await Promise.all(pending)).map(({ name }) => name)
    t.deepEqual(
      names,
      Array.from({ length: 100 }, (_, i) => `${i}!`),
    )
  },
)

test.skipIf(noTokioAsync)('async class factory', async (t) => {
  const instance = await ClassWithFactory.with4Name('foo')
  t.is(instance.name, 'foo-4')
  const instance2 = await ClassWithFactory.with4NameResult('foo')
  t.is(instance2.name, 'foo-4')
})

test('class constructor return Result', (t) => {
  const c = new Context()
  t.is(c.method(), 'not empty')
})

test('class default field is TypedArray', (t) => {
  const c = new Context()
  t.deepEqual(c.buffer, new Uint8Array([0, 1, 2, 3]))
  const fixture = new Uint8Array([0, 1, 2, 3, 4, 5, 6])
  const c2 = Context.withBuffer(fixture)
  t.is(c2.buffer, fixture)
})

test('class Factory return Result', (t) => {
  const c = Context.withData('not empty')
  t.is(c.method(), 'not empty')
})

test('class in object field', (t) => {
  const obj = createObjectWithClassField()
  t.is(obj.bird.name, 'Carolyn')
  t.is(receiveObjectWithClassField(obj), obj.bird)
})

test('custom finalize class', (t) => {
  t.notThrows(() => new CustomFinalize(200, 200))
})

test('should be able to create object reference and shared reference', (t) => {
  const repo = new JsRepo('.')
  t.is(repo.remote().name(), 'origin')
  t.is(new JsRemote(repo).name(), 'origin')
})

test('should be able to into_reference', (t) => {
  const rules = ['body: { color: red }', 'div: { color: blue }']
  const sheet = new CssStyleSheet('test.css', rules)
  t.is(sheet.rules, sheet.rules)
  t.deepEqual(sheet.rules.getRules(), rules)
  t.is(sheet.rules.parentStyleSheet, sheet)
  t.is(sheet.rules.name, 'test.css')
  const anotherStyleSheet = sheet.anotherCssStyleSheet()
  t.is(anotherStyleSheet.rules, sheet.rules)
})

test('callback', (t) => {
  if (!isWasi) {
    getCwd((cwd) => {
      t.is(cwd, process.cwd())
    })
  }

  t.throws(
    // @ts-expect-error
    () => getCwd(),
    void 0,
    'Expect value to be Function, but received Undefined',
  )

  readFile((err, content) => {
    t.is(err, undefined)
    t.is(content, 'hello world')
  })

  captureErrorInCallback(
    () => {
      throw new Error('Testing')
    },
    (err) => {
      t.is((err as Error).message, 'Testing')
    },
  )
})

test.skipIf(noTokioAsync)('callback function return Promise', async (t) => {
  const cbSpy = spy()
  await callbackReturnPromise<string>(() => '1', spy)
  t.is(cbSpy.callCount, 0)
  await callbackReturnPromise(
    () => Promise.resolve('42'),
    (err, res) => {
      t.is(err, null)
      cbSpy(res)
    },
  )
  t.is(cbSpy.callCount, 1)
  t.deepEqual(cbSpy.args, [['42']])
})

test.skipIf(noTokioAsync)(
  'callback function return Promise and spawn',
  async (t) => {
    const finalReturn = await callbackReturnPromiseAndSpawn((input) =>
      Promise.resolve(`${input} world`),
    )
    t.is(finalReturn, 'Hello world 😼')
  },
)

test('promise', async (t) => {
  const res = await callThenOnPromise(Promise.resolve(1))
  t.is(res, '1')
  const cat = await callCatchOnPromise(Promise.reject('cat'))
  t.is(cat, 'cat')
  const spy = Sinon.spy()
  await callFinallyOnPromise(Promise.resolve(1), spy)
  t.true(spy.calledOnce)
})

// GHSA-wrm3-6gmv-vpmw: a thenable may invoke the native callback more than
// once. The second invocation must surface as a JS error, not a double free
// of the boxed Rust callback.
test('PromiseRaw callbacks survive a double-invoking thenable', (t) => {
  const doubleThen = {
    // oxlint-disable-next-line unicorn/no-thenable
    then(cb: (v: number) => void) {
      cb(1)
      cb(2)
      return {}
    },
  }
  t.throws(() => callThenOnPromise(doubleThen as any), {
    message: 'Promise then callback was called more than once',
  })
  t.throws(() => callThenOnPromiseCapturing(doubleThen as any, 'tag'), {
    message: 'Promise then callback was called more than once',
  })

  const doubleCatch = {
    catch(cb: (e: unknown) => void) {
      cb('a')
      cb('b')
      return {}
    },
  }
  t.throws(() => callCatchOnPromise(doubleCatch as any), {
    message: 'Promise catch callback was called more than once',
  })
  t.throws(() => callCatchOnPromiseCapturing(doubleCatch as any, 'tag'), {
    message: 'Promise catch callback was called more than once',
  })

  const doubleFinally = {
    finally(cb: () => void) {
      cb()
      cb()
      return {}
    },
  }
  const spy = Sinon.spy()
  t.throws(() => callFinallyOnPromise(doubleFinally as any, spy), {
    message: 'Promise finally callback was called more than once',
  })
  // the first, legitimate invocation still ran
  t.true(spy.calledOnce)
})

// A thenable may stash the callback and invoke it after the object returned
// from `then` has been garbage collected. The boxed callback must live as
// long as the callback function itself is reachable.
test('PromiseRaw callback survives GC of the thenable return value', async (t) => {
  const gc = await getGc()
  if (!gc) {
    t.pass('gc not exposed; skipping')
    return
  }

  let stash: ((v: number) => string) | undefined
  const stashingThenable = {
    // oxlint-disable-next-line unicorn/no-thenable
    then(cb: (v: number) => string) {
      stash = cb
      return {}
    },
  }
  // the return value (which would carry the finalizer) is intentionally dropped
  callThenOnPromiseCapturing(stashingThenable as any, 'tag')

  for (let i = 0; i < 10; i++) {
    gc()
    await new Promise((resolve) => setImmediate(resolve))
  }

  t.is(stash!(1), 'tag:1')
})

test('PromiseRaw::resolve', async (t) => {
  const result = await createResolvedPromise(42)
  t.is(result, 42)
})

test('PromiseRaw::reject', async (t) => {
  await t.throwsAsync(() => createRejectedPromise('test error message'), {
    message: 'test error message',
  })
})

test('object', (t) => {
  t.deepEqual(listObjKeys({ name: 'John Doe', age: 20 }), ['name', 'age'])
  t.deepEqual(createObj(), { test: 1 })
  t.throws(
    () =>
      objectGetNamedPropertyShouldPerformTypecheck({
        // @ts-expect-error
        foo: '2',
        bar: '3',
      }),
    {
      message: `Object property 'foo' type mismatch. Expect value to be Number, but received String`,
      code: 'InvalidArg',
    },
  )
  t.throws(
    () =>
      objectGetNamedPropertyShouldPerformTypecheck({
        foo: 2,
        // @ts-expect-error
        bar: 3,
      }),
    {
      message: `Object property 'bar' type mismatch. Expect value to be String, but received Number`,
      code: 'InvalidArg',
    },
  )
  t.notThrows(() =>
    objectGetNamedPropertyShouldPerformTypecheck({
      foo: 2,
      bar: '3',
    }),
  )
  t.deepEqual(returnObjectOnlyToJs(), {
    name: 42,
    dependencies: {
      '@napi-rs/cli': '^3.0.0',
      rollup: '^4.0.0',
    },
  })
  t.throws(
    () =>
      receiveAllOptionalObject({
        // @ts-expect-error
        name: 1,
      }),
    {
      code: 'StringExpected',
      message:
        'Failed to convert JavaScript value `Number 1 ` into rust type `String` on AllOptionalObject.name',
    },
  )

  t.is(receiveBufferSliceWithLifetime({ data: 'foo' }), 3)
  t.is(receiveBufferSliceWithLifetime({ data: Buffer.from('barz') }), 4)

  const data = generateFunctionAndCallIt()
  t.is(data.handle(), 1)

  const objNull: any = {}
  setNullByteProperty(objNull)
  t.is(objNull['\0virtual'], 'test')
  t.is(getNullByteProperty(objNull), 'test')
  t.notThrows(() =>
    receiveBindingVitePluginMeta({
      'vite:import-glob': {
        isSubImportsPattern: true,
      },
    }),
  )
  const objRef = createObjectRef()
  // @ts-expect-error
  t.is(objRef.test, 1)

  t.notThrows(() => {
    const obj = objectWithCApis()
    // @ts-expect-error
    t.is(obj.test(), 42)
  })
})

test('get str from object', (t) => {
  t.notThrows(() => getStrFromObject())
})

test('create object from Property', (t) => {
  const obj = createObjWithProperty()
  t.true(obj.value instanceof ArrayBuffer)
  t.is(obj.getter, 42)
})

test('global', (t) => {
  t.is(getGlobal(), typeof global === 'undefined' ? globalThis : global)
})

test('get undefined', (t) => {
  for (const _ of Array.from({ length: 100 })) {
    t.is(getUndefined(), undefined)
  }
})

test('get null', (t) => {
  for (const _ of Array.from({ length: 100 })) {
    t.is(getNull(), null)
  }
})

test('return Null', (t) => {
  t.is(returnNull(), null)
})

test('return Undefined', (t) => {
  t.is(returnUndefined(), undefined)
})

test('pass symbol in', (t) => {
  const sym = Symbol('test')
  const obj = setSymbolInObj(sym)
  // @ts-expect-error
  t.is(obj[sym], 'a symbol')
})

test('create symbol', (t) => {
  t.is(createSymbol().toString(), 'Symbol(a symbol)')
  const symRef = createSymbolRef('test')
  t.is(symRef.toString(), 'Symbol(test)')
})

test('Option', (t) => {
  t.is(mapOption(null), null)
  t.is(mapOption(3), 4)
})

test('Result', (t) => {
  t.throws(() => throwError(), void 0, 'Manual Error')
  const errorWithCause = t.throws(() => throwErrorWithCause())
  t.is(errorWithCause?.message, 'Manual Error')
  t.is((errorWithCause?.cause as Error)?.message, 'Inner Error')
  if (!process.env.SKIP_UNWIND_TEST) {
    t.throws(() => panic(), isWasi ? void 0 : { message: "Don't panic" })
  }
  t.throws(() => errorMessageContainsNullByte('\u001a\u0000'))

  const errors = jsErrorCallback(
    new Error('JS Error', { cause: new Error('cause') }),
  )
  t.deepEqual(errors[0]!.message, 'JS Error')
  if (!process.env.WASI_TEST) {
    t.deepEqual((errors[0]!.cause as Error).message, 'cause')
  }
  t.deepEqual(errors[1]!.message, 'JS Error')
  t.deepEqual((errors[1]!.cause as Error).message, 'cause')

  const [nestedError] = jsErrorCallback(
    new Error('error1', {
      cause: new Error('error2', {
        cause: new Error('error3', {
          cause: new Error('error4'),
        }),
      }),
    }),
  )
  let error = nestedError
  if (!process.env.WASI_TEST) {
    for (let i = 0; i < 4; i++) {
      t.deepEqual(error!.message, `error${i + 1}`)
      error = error!.cause as Error
    }
  }

  // nullish causes should not be reconstructed as nested errors
  const undefinedCauseError = new Error('undefined cause')
  undefinedCauseError.cause = undefined
  const [errWithUndefinedCause] = jsErrorCallback(undefinedCauseError)
  t.deepEqual(errWithUndefinedCause!.message, 'undefined cause')
  t.is(errWithUndefinedCause!.cause, undefined)

  const nullCauseError = new Error('null cause')
  nullCauseError.cause = null
  const [errWithNullCause] = jsErrorCallback(nullCauseError)
  t.deepEqual(errWithNullCause!.message, 'null cause')
  // A JS `cause` of `null` is never reconstructed as a nested Error. On native
  // the clone shares the original object via `napi_ref`, so `.cause` is exactly
  // `null`. Under WASM emnapi rebuilds the error fresh and the null cause
  // surfaces as nullish — `null` or `undefined` depending on the emnapi build
  // (#3370 hardcoded `void 0`, which its CI matched but a local build did not) —
  // so assert nullish rather than one specific value.
  t.is(errWithNullCause!.cause ?? null, null)

  if (!isEmscripten) {
    // Regression for napi-rs#3370: try_clone off the owning JS thread can't share
    // the thread-affine napi_ref, so it returns a reference-less copy that still
    // carries the message instead of a guard placeholder. rolldown depends on this
    // to surface plugin errors (`load error`, `transform hook error`) from its
    // build workers via `try_clone().unwrap_or_else(|e| e)`; the guard used to
    // replace them with its own message. Containment mirrors rolldown's `toContain`
    // (the reason is the coerced `Error: <message>` form).
    const offThreadClonedMessage = tryCloneErrorOffThread(
      new Error('cloned off-thread'),
    )
    t.true(offThreadClonedMessage.includes('cloned off-thread'))
    t.false(
      offThreadClonedMessage.includes(
        'can only be cloned on the thread that owns it',
      ),
    )

    // The off-thread clone rebuilds a fresh Error from the captured fields, so it
    // must keep the cause chain rather than dropping it — the reference-less
    // clone recurses into `cause`.
    const offThreadClonedCause = tryCloneErrorCauseOffThread(
      new Error('outer error', { cause: new Error('inner cause') }),
    )
    t.true(offThreadClonedCause.includes('inner cause'))

    // Cause survival must not depend on clone order: clone on the JS thread first
    // (a ref-sharing clone that keeps a reference-less cause backup), then clone
    // that off-thread. The backup keeps the chain alive.
    const transitiveClonedCause = tryCloneErrorCauseTransitiveOffThread(
      new Error('outer error', { cause: new Error('inner cause') }),
    )
    t.true(transitiveClonedCause.includes('inner cause'))
  }

  // A detached (reference-less) Error tagged PendingException — the shape an
  // off-thread try_clone of a JS-thrown error produces — must actually be
  // thrown, not swallowed by throw_into just because of its status.
  const detachedPending = t.throws(() => throwDetachedPendingException())
  t.is(detachedPending!.message, 'detached pending exception message')

  if (!isEmscripten) {
    // Off-thread *fidelity*: a JS-derived Error cloned on a worker thread and then
    // surfaced on the owning JS thread must reuse the ORIGINAL JS object — keeping
    // its stack and arbitrary own properties, not just the message. This is
    // rolldown's plugin-error path; a reference-less clone would rebuild a bare
    // Error(message) and drop the stack + props.
    const richError = (() => {
      function errorFn2() {
        return Object.assign(new Error('offthread fidelity message'), {
          customProp: 8888,
        })
      }
      function errorFn1() {
        return errorFn2()
      }
      return errorFn1()
    })()
    const offThreadRich = t.throws(() =>
      tryCloneErrorOffThreadKeepReference(richError),
    )
    t.true(offThreadRich!.message.includes('offthread fidelity message'))
    if (!process.env.WASI_TEST) {
      // Native shares the JS reference across the off-thread clone: the surfaced
      // error is the very same object, stack and own props intact. (WASM can't
      // hold a cross-thread JS ref, so it rebuilds from the message alone.)
      t.is(offThreadRich, richError)
      t.true(offThreadRich!.stack!.includes('errorFn2'))
      t.is(
        (offThreadRich as unknown as { customProp: number }).customProp,
        8888,
      )
    }
  }

  // non-nullish cause should still be preserved
  const [errWithRealCause] = jsErrorCallback(
    new Error('outer', { cause: new Error('inner') }),
  )
  t.deepEqual(errWithRealCause!.message, 'outer')
  if (!process.env.WASI_TEST) {
    t.deepEqual((errWithRealCause!.cause as Error).message, 'inner')
  }
})

test.skipIf(noTokioAsync)('Async error with stack trace', async (t) => {
  const err = await t.throwsAsync(() => throwAsyncError())
  t.not(err?.stack, undefined)
  t.deepEqual(err!.message, 'Async Error')
  if (!process.env.WASI_TEST) {
    t.regex(err!.stack!, /.+at .+values\.spec\.(ts|js):\d+:\d+.+/gm)
  }
})

test('custom status code in Error', (t) => {
  t.throws(() => customStatusCode(), {
    code: 'Panic',
  })
  t.throws(() => CustomStruct.customStatusCodeForFactory(), {
    code: 'Panic',
  })
  t.throws(() => new CustomStruct(), {
    code: 'Panic',
  })
})

test('function ts type override', (t) => {
  // @ts-expect-error
  t.deepEqual(tsRename({ foo: 1, bar: 2, baz: 2 }), ['foo', 'bar', 'baz'])
})

test('function individual ts arg type override', (t) => {
  t.is(
    overrideIndividualArgOnFunction('someStr', () => 'anotherStr', 42),
    'oia: someStr-42-anotherStr',
  )
  t.deepEqual(
    overrideIndividualArgOnFunctionWithCbArg(
      (town, opt) => `im: ${town}-${opt}`,
      89,
    ),
    'im: World(89)-null',
  )
})

test('option object', (t) => {
  t.notThrows(() => receiveAllOptionalObject())
  t.notThrows(() => receiveAllOptionalObject({}))
})

test('should throw if object type is not matched', (t) => {
  // @ts-expect-error
  const err1 = t.throws(() => receiveStrictObject({ name: 1 }))
  t.is(
    err1?.message,
    'Failed to convert JavaScript value `Number 1 ` into rust type `String` on StrictObject.name',
  )
  // @ts-expect-error
  const err2 = t.throws(() => receiveStrictObject({ bar: 1 }))
  t.is(err2!.message, 'Missing field `name`')
})

test('aliased rust struct and enum', (t) => {
  const a = ALIAS.A
  const b: AliasedStruct = {
    a,
    b: 1,
  }
  t.notThrows(() => fnReceivedAliased(b, ALIAS.B))
})

test('serde-json', (t) => {
  if (isWasi || process.platform === 'freebsd') {
    t.pass()
    return
  }
  const packageJson = readPackageJson()
  t.is(packageJson.name, '@examples/napi')
  t.is(packageJson.version, '0.0.0')
  t.snapshot(Object.keys(packageJson.devDependencies!).sort())

  t.is(getPackageJsonName(packageJson), '@examples/napi')
})

test('serde-json-ref', (t) => {
  if (isWasi || process.platform === 'freebsd') {
    t.pass()
    return
  }
  const reader = new PackageJsonReader()
  const packageJson = reader.read()
  t.is(packageJson.name, '@examples/napi')
  t.is(packageJson.version, '0.0.0')
})

test('serde-roundtrip', (t) => {
  t.is(testSerdeRoundtrip(1), 1)
  t.is(testSerdeRoundtrip(1.2), 1.2)
  t.is(testSerdeRoundtrip(-1), -1)
  t.is(testSerdeRoundtrip(-0), 0)
  t.is(testSerdeRoundtrip(2 ** 32), 2 ** 32)
  t.is(testSerdeRoundtrip(-(2 ** 31) - 1), -(2 ** 31) - 1)
  t.is(testSerdeRoundtrip(Number.MAX_SAFE_INTEGER), Number.MAX_SAFE_INTEGER)
  t.is(testSerdeRoundtrip(Number.MIN_SAFE_INTEGER), Number.MIN_SAFE_INTEGER)
  t.is(testSerdeRoundtrip(2 ** 53), 2 ** 53)
  t.is(testSerdeRoundtrip(-(2 ** 53)), -(2 ** 53))

  for (const value of [
    0,
    2 ** 32 - 1,
    2 ** 32,
    -(2 ** 31),
    -(2 ** 31) - 1,
    Number.MAX_SAFE_INTEGER,
    Number.MIN_SAFE_INTEGER,
    2 ** 53,
    -(2 ** 53),
    1e18,
    1.5,
  ]) {
    const viaEnv = testSerdeValueToJsValue(value)
    t.is(viaEnv, value)
    t.is(typeof viaEnv, 'number')
    t.is(JSON.parse(JSON.stringify(viaEnv)), value)
  }
  t.is(testSerdeValueToJsValue(-0), 0)
  t.deepEqual(
    testSerdeValueToJsValue({
      a: -(2 ** 31) - 1,
      b: [Number.MAX_SAFE_INTEGER, Number.MIN_SAFE_INTEGER],
      c: 2 ** 32,
    }),
    {
      a: -(2 ** 31) - 1,
      b: [Number.MAX_SAFE_INTEGER, Number.MIN_SAFE_INTEGER],
      c: 2 ** 32,
    },
  )
  t.is(testSerdeValueToJsValue(2n ** 53n), 2n ** 53n)

  t.is(testSerdeValueToString(0), '0')
  t.is(testSerdeValueToString(-0), '0')
  t.is(testSerdeValueToString(2 ** 32 - 1), '4294967295')
  t.is(testSerdeValueToString(2 ** 32), '4294967296')
  t.is(testSerdeValueToString(-(2 ** 31)), '-2147483648')
  t.is(testSerdeValueToString(-(2 ** 31) - 1), '-2147483649')
  t.is(testSerdeValueToString(Number.MAX_SAFE_INTEGER), '9007199254740991')
  t.is(testSerdeValueToString(Number.MIN_SAFE_INTEGER), '-9007199254740991')
  t.is(
    testSerdeValueToString({
      a: -(2 ** 31) - 1,
      b: [Number.MAX_SAFE_INTEGER, Number.MIN_SAFE_INTEGER],
      c: 2 ** 32,
    }),
    '{"a":-2147483649,"b":[9007199254740991,-9007199254740991],"c":4294967296}',
  )
  for (const value of [2 ** 53, -(2 ** 53), 1e18, 1.5, Number.MIN_VALUE]) {
    const serialized = testSerdeValueToString(value)
    t.regex(serialized, /[.eE]/)
    t.is(JSON.parse(serialized), value)
  }

  t.deepEqual(testSerdeRoundtrip([1, 1.2, -1]), [1, 1.2, -1])
  t.deepEqual(testSerdeRoundtrip({ a: 1, b: 1.2, c: -1 }), {
    a: 1,
    b: 1.2,
    c: -1,
  })
  for (const nonFinite of [NaN, Infinity, -Infinity]) {
    t.throws(() => testSerdeRoundtrip(nonFinite))
    t.throws(() => testSerdeValueToString(nonFinite))
  }

  t.is(testSerdeRoundtrip(null), null)
  // `undefined` properties are dropped, as `JSON.stringify` drops them.
  t.deepEqual(testSerdeRoundtrip({ a: 1, b: undefined }), { a: 1 })

  let err = t.throws(() => testSerdeRoundtrip(undefined))
  t.is(err?.message, 'undefined cannot be represented as a serde_json::Value')

  err = t.throws(() => testSerdeRoundtrip(() => {}))
  t.is(
    err!.message,
    'JS functions cannot be represented as a serde_json::Value',
  )

  err = t.throws(() => testSerdeRoundtrip(Symbol.for('foo')))
  t.is(err!.message, 'JS symbols cannot be represented as a serde_json::Value')
})

test('serde-number-from-js-range', (t) => {
  t.is(testSerdeNumberFromJs(1e300), 1e300)
  t.is(testSerdeNumberFromJs(-1e300), -1e300)
  t.is(testSerdeNumberFromJs(2 ** 63), 2 ** 63)
  t.is(testSerdeNumberFromJs(2 ** 63 - 1024), 2 ** 63 - 1024)
  t.is(testSerdeNumberFromJs(-1e19), -1e19)
  t.is(testSerdeNumberFromJs(1e-20), 1e-20)
  t.is(testSerdeNumberFromJs(-1e-20), -1e-20)
  t.is(testSerdeNumberFromJs(Number.MIN_VALUE), Number.MIN_VALUE)
  t.is(testSerdeNumberFromJs(-(2 ** 63)), -(2 ** 63))
  t.is(testSerdeNumberFromJs(-(2 ** 63) - 2048), -(2 ** 63) - 2048)
  t.is(testSerdeNumberFromJs(Number.MAX_SAFE_INTEGER), Number.MAX_SAFE_INTEGER)
  t.is(testSerdeNumberFromJs(-42), -42)
  t.is(testSerdeNumberFromJs(1.5), 1.5)
  t.true(Object.is(testSerdeNumberFromJs(-0), -0))
  t.true(Object.is(testSerdeNumberFromJs(0), 0))
  t.true(Number.isNaN(testSerdeNumberFromJs(NaN)))
  t.is(testSerdeNumberFromJs(Infinity), Infinity)
  t.is(testSerdeNumberFromJs(-Infinity), -Infinity)

  // Verify deserialize_any dispatch for serde_json::Value
  t.is(testSerdeJsonFromJs(0), '0')
  t.is(testSerdeJsonFromJs(-0), '0')
  t.is(testSerdeJsonFromJs(-42), '-42')
  t.is(testSerdeJsonFromJs(-(2 ** 63)), '-9223372036854775808')
  t.is(testSerdeJsonFromJs(2 ** 63 - 1024), '9223372036854774784')
  for (const value of [
    1e300,
    -1e300,
    2 ** 63,
    -(2 ** 63) - 2048,
    -1e19,
    1e-20,
    -1e-20,
    Number.MIN_VALUE,
    1.5,
  ]) {
    const serialized = testSerdeJsonFromJs(value)
    t.regex(serialized, /[.eE]/)
    t.is(JSON.parse(serialized), value)
  }
  t.is(testSerdeJsonFromJs(NaN), 'null')
  t.is(testSerdeJsonFromJs(Infinity), 'null')
  t.is(testSerdeJsonFromJs(-Infinity), 'null')
  // `from_js_value` reads object keys as JS values, so a key may contain NUL.
  t.is(testSerdeJsonFromJs({ 'a\0b': 1 }), JSON.stringify({ 'a\0b': 1 }))

  // Verify in-range whole numbers dispatch to visit_i64
  t.is(testSerdeI64FromJs(0), 0)
  t.is(testSerdeI64FromJs(-0), 0)
  t.is(testSerdeI64FromJs(-42), -42)
  t.is(testSerdeI64FromJs(Number.MAX_SAFE_INTEGER), Number.MAX_SAFE_INTEGER)
  t.is(testSerdeI64FromJs(2 ** 63 - 1024), 2 ** 63 - 1024)
  t.is(testSerdeI64FromJs(-(2 ** 63)), -(2 ** 63))

  // Verify out-of-range, fractional, and non-finite numbers dispatch to visit_f64
  for (const value of [
    2 ** 63,
    -(2 ** 63) - 2048,
    1e300,
    -1e300,
    1e-20,
    -1e-20,
    Number.MIN_VALUE,
    1.5,
    NaN,
    Infinity,
    -Infinity,
  ]) {
    t.throws(() => testSerdeI64FromJs(value), {
      message: /invalid type: floating point/,
    })
  }
})

test('serde-bigint-from-js-range', (t) => {
  const i64Min = -(2n ** 63n)
  const i128Min = -(2n ** 127n)
  const i128Max = 2n ** 127n - 1n
  const u64Max = 2n ** 64n - 1n
  const u128Max = 2n ** 128n - 1n

  // In-range negative 1-word BigInts visit_i64
  t.is(testSerdeI64FromJs(0n), 0)
  t.is(testSerdeI64FromJs(-42n), -42)
  t.is(testSerdeI64FromJs(i64Min), -(2 ** 63))

  // Negative 1-word BigInts below i64::MIN must route to visit_i128, not wrap positive
  t.throws(() => testSerdeI64FromJs(i64Min - 1n))
  t.is(testSerdeI128FromJs(i64Min), i64Min)
  t.is(testSerdeI128FromJs(i64Min - 1n), i64Min - 1n)
  t.is(testSerdeI128FromJs(-u64Max), -u64Max)
  t.is(testSerdeI128FromJs(i128Min), i128Min)
  t.is(testSerdeI128FromJs(i128Max), i128Max)
  t.throws(() => testSerdeI128FromJs(i128Min - 1n), {
    message: /out of range for i128/,
  })
  t.throws(() => testSerdeI128FromJs(-(2n ** 128n) - 2n ** 127n), {
    message: /out of range for i128/,
  })
  t.throws(() => testSerdeI128FromJs(i128Max + 1n))

  // Unsigned BigInt boundaries and overflow rejection
  t.is(testSerdeU128FromJs(0n), 0n)
  t.is(testSerdeU128FromJs(u64Max), u64Max)
  t.is(testSerdeU128FromJs(u64Max + 1n), u64Max + 1n)
  t.is(testSerdeU128FromJs(u128Max), u128Max)
  t.throws(() => testSerdeU128FromJs(u128Max + 1n), {
    message: /out of range for u128/,
  })
  t.throws(() => testSerdeU128FromJs(-1n))
})

test('serde-roundtrip-depth-limit', (t) => {
  // A cyclic value must throw a catchable error instead of overflowing the
  // native stack and aborting the process.
  const cyclic: Record<string, unknown> = {}
  cyclic.self = cyclic
  let err = t.throws(() => testSerdeRoundtrip(cyclic))
  t.true(err!.message.includes('JSON'))

  // A shared-object DAG stays under the depth limit but expands to 2^60
  // traversals — the total-node budget rejects it before it hangs.
  let dag: Record<string, unknown> = {}
  for (let i = 0; i < 60; i++) {
    dag = { a: dag, b: dag }
  }
  err = t.throws(() => testSerdeRoundtrip(dag))
  t.true(err!.message.includes('JSON'))

  // Nesting deeper than the 128-level budget throws on the way in.
  let deep: Record<string, unknown> = {}
  for (let i = 0; i < 200; i++) {
    deep = { a: deep }
  }
  err = t.throws(() => testSerdeRoundtrip(deep))
  t.true(err!.message.includes('JSON'))

  // Nesting within the budget roundtrips fine.
  let nested: Record<string, unknown> = {}
  for (let i = 0; i < 100; i++) {
    nested = { a: nested }
  }
  t.deepEqual(testSerdeRoundtrip(nested), nested)

  // The same budget applies when serializing a Value back to JS.
  err = t.throws(() => makeDeepSerdeValue(200))
  t.true(err!.message.includes('JSON'))
  // A value far beyond the budget must also survive cleanup of the
  // unconverted remainder instead of crashing in a recursive drop.
  err = t.throws(() => makeDeepSerdeValue(10000))
  t.true(err!.message.includes('JSON'))
  const built = makeDeepSerdeValue(100)
  let cursor = built
  for (let i = 0; i < 100; i++) {
    cursor = cursor.a as Record<string, unknown>
  }
  t.is(cursor, null)
})

test('serde-large-number-precision', (t) => {
  t.is(testSerdeBigNumberPrecision('12345').number, 12345)
  t.is(
    testSerdeBigNumberPrecision('123456789012345678901234567890').number,
    1.2345678901234568e29,
  )
  t.is(
    testSerdeBigNumberPrecision('123456789012345678901234567890.123456789')
      .number,
    1.2345678901234568e29,
  )
  t.is(
    testSerdeBigNumberPrecision('109775245175819965').number.toString(),
    '109775245175819965',
  )
})

test('serde-buffer-bytes', (t) => {
  t.is(testSerdeBufferBytes({ code: new Uint8Array([1, 2, 3]) }), 3n)
  t.is(testSerdeBufferBytes({ code: new Uint8Array(0) }), 0n)

  t.is(testSerdeBufferBytes({ code: Buffer.from([1, 2, 3]) }), 3n)
  t.is(testSerdeBufferBytes({ code: Buffer.alloc(0) }), 0n)
  t.is(testSerdeBufferBytes({ code: new ArrayBuffer(10) }), 10n)
  t.is(testSerdeBufferBytes({ code: new ArrayBuffer(0) }), 0n)
})

// Wrong-shaped `code` values must throw a catchable error, not abort the process.
test('serde-buffer-bytes rejects non-bytes field values', (t) => {
  const expectBytesTypeError = (input: unknown, typeName: string) => {
    const err = t.throws(() =>
      testSerdeBufferBytes(input as never),
    ) as Error & {
      code?: string
    }
    t.is(err.code, 'InvalidArg')
    t.is(err.message, `${typeName} type could not deserialize to bytes`)
  }
  expectBytesTypeError({ code: 42 }, 'Number')
  expectBytesTypeError({ code: 'nope' }, 'String')
  expectBytesTypeError({ code: null }, 'Null')
  expectBytesTypeError({ code: undefined }, 'Undefined')
  expectBytesTypeError({ code: true }, 'Boolean')
  // Plain objects take the Object arm and fail later in FromNapiValue; still catchable.
  t.throws(() => testSerdeBufferBytes({ code: {} }))
})

test('get bigint json value', (t) => {
  t.notThrows(() => {
    getBigintJsonValue(-1n)
    getBigintJsonValue(1n)
    getBigintJsonValue(18446744073709551620n)
  })
})

// Regression: `BufferSlice`'s three constructors used to point `inner` at the
// `napi_value` out-param rather than the buffer data, so `Deref`/`DerefMut`
// addressed the V8 handle slot. `FromNapiValue` was already correct, which is
// why only code that built a `BufferSlice` was affected.
//
// The threadless WASI flavor is the only lane that has to be told apart below,
// and `NAPI_RS_WASI_FLAVOR` is the only way to reach it: the loader tries
// `example.wasi.cjs` (wasm32-wasip1-threads) first and never falls through to
// `example.wasip1.cjs` unless that variable names it. Same discriminator
// `wasi-eager-before-exit.spec.ts` uses.
// wasm32-unknown-emscripten memory is not shared either.
const isThreadlessWasi =
  process.env.NAPI_RS_WASI_FLAVOR === 'wasm32-wasip1' || isEmscripten

for (const [name, readBack, mutated] of [
  ['from_data', bufferSliceFromDataReadBack, bufferSliceFromDataMutated],
  [
    'from_external',
    bufferSliceFromExternalReadBack,
    bufferSliceFromExternalMutated,
  ],
  ['copy_from', bufferSliceCopyFromReadBack, bufferSliceCopyFromMutated],
] as const) {
  test(`BufferSlice::${name} points at the buffer data`, (t) => {
    // Rust reads the bytes back through `Deref`. This is the regression being
    // pinned, so it runs on every lane.
    t.is(readBack(), 'Hello world')
    const value = mutated()
    t.true(Buffer.isBuffer(value))

    // A `DerefMut` write (lowercasing the `H`) reaches the same bytes JS sees
    // only while the buffer is genuinely zero-copy. Under emnapi a Buffer whose
    // storage is a JS-owned `ArrayBuffer` rather than `wasmMemory.buffer` is
    // reached from wasm through a malloc'd mirror that `napi_get_buffer_info`
    // refreshes JS-to-wasm on every call and never copies back, so the write is
    // dropped. On wasm that covers:
    //   - every constructor on the threadless flavor, whose linear memory is
    //     not shared, so `create_external_buffer` reports
    //     `napi_no_external_buffers_allowed` and each one falls back to
    //     `napi_create_buffer_copy`;
    //   - `copy_from` on every flavor, because it calls
    //     `napi_create_buffer_copy` unconditionally and never goes through
    //     `create_external_buffer`;
    //   - any `BufferSlice` *received* from JS through `FromNapiValue`, exactly
    //     like the WASI-skipped `mutate TypedArray` / `mutate ArrayBuffer`
    //     tests below.
    // wasm32-wasip1-threads has a shared memory that `memory.grow` never
    // detaches, so `from_data` and `from_external` keep the zero-copy external
    // Buffer there and their write stays visible.
    const zeroCopy = !isThreadlessWasi && name !== 'copy_from'
    if (process.env.WASI_TEST) {
      // Pin the storage itself, so a gate that quietly went back to copying
      // fails here instead of skipping the assertion below.
      t.is(
        value.buffer instanceof SharedArrayBuffer,
        zeroCopy,
        `${name}: zero-copy exactly where the wasm memory is shared`,
      )
    }
    if (!process.env.WASI_TEST || zeroCopy) {
      t.is(value.toString('utf-8'), 'hello world')
    }
  })
}

// Regression for the `from_external` copy fallback on `ArrayBuffer`,
// `Uint8ArraySlice` and `Uint8ClampedSlice`: the fallback copies into an
// engine-owned ArrayBuffer and runs `finalize`, which reclaims the caller's
// data, so the returned slice must point at the copy. Native Node takes the
// zero-copy external path, so these read-backs only discriminate on engines
// without external buffers (Electron) — there a stale pointer reads freed
// memory instead of the probe bytes.
test('from_external constructors read back the copied data on the fallback', (t) => {
  t.is(arrayBufferFromExternalReadBack(), 'Hello world from external')
  t.is(uint8ArraySliceFromExternalReadBack(), 'Hello world')
  t.is(uint8ClampedSliceFromExternalReadBack(), 'Hello world')
})

test('buffer', (t) => {
  let buf = getBuffer()
  t.is(buf.toString('utf-8'), 'Hello world')
  buf = appendBuffer(buf)
  t.is(buf.toString('utf-8'), 'Hello world!')
  t.is(getBufferSlice().toString('utf-8'), 'Hello world')
  t.is(createExternalBufferSlice().toString('utf-8'), 'Hello world')
  t.is(createBufferSliceFromCopiedData().toString('utf-8'), 'Hello world')

  const a = getEmptyBuffer()
  const b = getEmptyBuffer()
  t.is(a.toString(), '')
  t.is(b.toString(), '')

  t.true(Array.isArray(asyncBufferToArray(Buffer.from([1, 2, 3]).buffer)))
})

test('Return BufferSlice with lifetime', (t) => {
  const reader = new Reader()
  const reader2 = new Reader()
  t.deepEqual(reader.read(), Buffer.from('Hello world'))
  t.deepEqual(reader2.read(), Buffer.from('Hello world'))
})

test('Transparent', (t) => {
  const v = getMyVec()
  t.deepEqual(v, [42, 'a string'])
})

test('TypedArray', (t) => {
  t.is(acceptSlice(new Uint8Array([1, 2, 3])), 3n)
  t.deepEqual(u8ArrayToArray(new Uint8Array([1, 2, 3])), [1, 2, 3])
  t.deepEqual(i8ArrayToArray(new Int8Array([1, 2, 3])), [1, 2, 3])
  t.deepEqual(u16ArrayToArray(new Uint16Array([1, 2, 3])), [1, 2, 3])
  t.deepEqual(i16ArrayToArray(new Int16Array([1, 2, 3])), [1, 2, 3])
  t.deepEqual(u32ArrayToArray(new Uint32Array([1, 2, 3])), [1, 2, 3])
  t.deepEqual(i32ArrayToArray(new Int32Array([1, 2, 3])), [1, 2, 3])
  t.deepEqual(u64ArrayToArray(new BigUint64Array([1n, 2n, 3n])), [1n, 2n, 3n])
  t.deepEqual(i64ArrayToArray(new BigInt64Array([1n, 2n, 3n])), [1, 2, 3])
  t.deepEqual(f32ArrayToArray(new Float32Array([1, 2, 3])), [1, 2, 3])
  t.deepEqual(f64ArrayToArray(new Float64Array([1, 2, 3])), [1, 2, 3])

  const bird = new Bird('Carolyn')

  t.is(bird.acceptSliceMethod(new Uint8Array([1, 2, 3])), 3)

  t.is(acceptUint8ClampedSlice(new Uint8ClampedArray([1, 2, 3])), 3n)
  t.is(
    acceptUint8ClampedSliceAndBufferSlice(
      Buffer.from([1, 2, 3]),
      new Uint8ClampedArray([1, 2, 3]),
    ),
    6n,
  )
})

test('Uint8ClampedSlice::assign_to_this sets the property on this', (t) => {
  const target: { clamped?: Uint8ClampedArray } = {}
  const input = new Uint8ClampedArray([1, 2, 255])
  const result = assignUint8ClampedSliceToThis.call(target, input)
  t.is(result, input)
  t.is(target.clamped, input)
  t.deepEqual(Array.from(target.clamped ?? []), [1, 2, 255])
})

test('emptybuffer', (t) => {
  let buf = new ArrayBuffer(0)
  t.is(acceptArraybuffer(buf), 0n)
})

test('reset empty buffer', (t) => {
  const empty = getEmptyBuffer()

  const shared = new ArrayBuffer(0)
  const buffer = Buffer.from(shared)
  t.notThrows(() => {
    buffer.set(empty)
  })
})

test('empty typed array', (t) => {
  t.notThrows(() => {
    derefUint8Array(getEmptyTypedArray(), new Uint8ClampedArray([]))
  })
})

test('convert typedarray to vec', (t) => {
  const input = new Uint32Array([1, 2, 3, 4, 5])
  t.deepEqual(convertU32Array(input), Array.from(input))
})

test('create external TypedArray', (t) => {
  t.deepEqual(createExternalTypedArray(), new Uint32Array([1, 2, 3, 4, 5]))
  t.deepEqual(
    createI32ArrayFromExternal(),
    new Int32Array([-1, -2, 30000, -40, 5]),
  )
})

test('typed array creation', (t) => {
  t.deepEqual(
    createUint8ClampedArrayFromData(),
    new Uint8ClampedArray(Buffer.from('Hello world')),
  )
  t.deepEqual(
    createUint8ClampedArrayFromExternal(),
    new Uint8ClampedArray(Buffer.from('Hello world')),
  )
  t.deepEqual(Buffer.from(arrayBufferFromData()), Buffer.from('Hello world'))
  t.deepEqual(
    Buffer.from(arrayBufferFromExternal()),
    Buffer.from('Hello world from external'),
  )
  t.deepEqual(uint8ArrayFromData(), new Uint8Array(Buffer.from('Hello world')))
  t.deepEqual(
    uint8ArrayFromExternal(),
    new Uint8Array(Buffer.from('Hello world')),
  )
})

test.skipIf(Boolean(process.env.WASI_TEST))('mutate TypedArray', (t) => {
  const input = new Float32Array([1, 2, 3, 4, 5])
  mutateTypedArray(input)
  t.deepEqual(input, new Float32Array([2.0, 4.0, 6.0, 8.0, 10.0]))
})

test.skipIf(Boolean(process.env.WASI_TEST))('mutate ArrayBuffer', (t) => {
  const input = new ArrayBuffer(5)
  const view = new Uint8Array(input)
  view[0] = 1
  view[1] = 2
  view[2] = 3
  view[3] = 4
  view[4] = 5
  mutateArraybuffer(input)
  t.deepEqual(view, new Uint8Array([2, 4, 6, 8, 10]))
})

test('deref uint8 array', (t) => {
  t.is(
    derefUint8Array(new Uint8Array([1, 2]), new Uint8ClampedArray([3, 4])),
    4,
  )
})

test('accept untyped typed array', (t) => {
  t.is(acceptUntypedTypedArray(new Uint8Array([1, 2, 3])), 3n)
  // `arraybuffer` holds the view's bytes: its length is the view's
  // byteLength, not the element count
  t.is(acceptUntypedTypedArray(new Int16Array([1, 2, 3])), 6n)
  t.is(acceptUntypedTypedArray(new Uint16Array([1, 2, 3, 4]).subarray(1)), 6n)
  t.is(acceptUntypedTypedArray(new Int32Array([1, 2, 3])), 12n)
  t.is(acceptUntypedTypedArray(new Uint32Array([1, 2, 3])), 12n)
  t.is(acceptUntypedTypedArray(new Float32Array([1, 2, 3])), 12n)
  t.is(
    acceptUntypedTypedArray(new Float64Array(new ArrayBuffer(64), 8, 3)),
    24n,
  )
  t.is(acceptUntypedTypedArray(new BigInt64Array([1n, 2n, 3n])), 24n)
  t.is(acceptUntypedTypedArray(new BigUint64Array([1n, 2n, 3n])), 24n)
})

test('accept untyped typed array bytes start at the view', (t) => {
  const bytes = Uint8Array.from({ length: 16 }, (_, i) => i)
  t.deepEqual(
    acceptUntypedTypedArrayBytes(new Uint16Array(bytes.buffer).subarray(1, 4)),
    [2, 3, 4, 5, 6, 7],
  )
  t.deepEqual(
    acceptUntypedTypedArrayBytes(new Uint32Array(bytes.buffer, 4, 2)),
    [4, 5, 6, 7, 8, 9, 10, 11],
  )
})

test.skipIf(Boolean(process.env.WASI_TEST))('async', async (t) => {
  const bufPromise = readFileAsync(join(__dirname, '../package.json'))
  await t.notThrowsAsync(bufPromise)
  const buf = await bufPromise
  const { name } = JSON.parse(buf.toString())
  t.is(name, '@examples/napi')

  await t.throwsAsync(() => readFileAsync('some_nonexist_path.file'))
})

test('within async runtime', (t) => {
  t.notThrows(() => withinAsyncRuntimeIfAvailable())
})

test('panic in async fn', async (t) => {
  if (!process.env.SKIP_UNWIND_TEST && !isWasi && !noTokioAsync) {
    await t.throwsAsync(() => panicInAsync(), {
      message: 'panic in async function',
    })
    await t.throwsAsync(() => panicInAsyncWithFormattedMessage(42), {
      message: 'panic in async function: 42',
    })
  } else {
    t.pass('no unwind runtime')
  }
})

test.skipIf(noTokioAsync)('async move', async (t) => {
  t.is(await asyncMultiTwo(2), 4)
})

test.skipIf(noTokioAsync)('buffer passthrough', async (t) => {
  const fixture = Buffer.from('hello world')
  const ret = await bufferPassThrough(fixture)
  t.deepEqual(ret, fixture)
})

test.skipIf(noTokioAsync)('arraybuffer passthrough', async (t) => {
  const fixture = new Uint8Array([1, 2, 3, 4, 5])
  const ret = await arrayBufferPassThrough(fixture)
  t.deepEqual(ret, fixture)
})

test('async reduce buffer', async (t) => {
  const input = [1, 2, 3, 4, 5, 6]
  const fixture = Buffer.from(input)
  t.is(
    await asyncReduceBuffer(fixture),
    input.reduce((acc, cur) => acc + cur),
  )
})

test('create arraybuffer with native', (t) => {
  const ret = createArraybuffer()
  t.true(ret instanceof ArrayBuffer)
  const buf = new ArrayBuffer(4)
  const view = new Uint8Array(buf)
  view[0] = 1
  view[1] = 2
  view[2] = 3
  view[3] = 4
  t.deepEqual(ret, buf)
})

test.skipIf(noTokioAsync)('Uint8Array from String', async (t) => {
  t.is(
    Buffer.from(await uInit8ArrayFromString()).toString('utf8'),
    'Hello world',
  )
})

test('either', (t) => {
  t.is(eitherStringOrNumber(2), 2)
  t.is(eitherStringOrNumber('hello'), 'hello'.length)
  t.is(eitherF64OrU32(1), 1)
  t.is(eitherF64OrU32(1.1), 1.1)
})

test('return either', (t) => {
  t.is(returnEither(2), 2)
  t.is(returnEither(42), '42')
})

test('receive class reference in either', (t) => {
  const c = new JsClassForEither()
  t.is(receiveClassOrNumber(1), 2)
  t.is(receiveClassOrNumber(c), 100)
  t.is(receiveMutClassOrNumber(c), 100)
})

test('receive different class', (t) => {
  const a = new JsClassForEither()
  const b = new AnotherClassForEither()
  t.is(receiveDifferentClass(a), 42)
  t.is(receiveDifferentClass(b), 100)
})

test('return either class', (t) => {
  t.is(returnEitherClass(1), 1)
  t.true(returnEitherClass(-1) instanceof JsClassForEither)
})

test('either from option', (t) => {
  t.true(eitherFromOption() instanceof JsClassForEither)
})

test('either from objects', (t) => {
  t.is(eitherFromObjects({ foo: 1 }), 'A')
  t.is(eitherFromObjects({ bar: 2 }), 'B')
  t.is(eitherFromObjects({ baz: 3 }), 'C')
})

test('either3', (t) => {
  t.is(either3(2), 2)
  t.is(either3('hello'), 'hello'.length)
  t.is(either3(true), 1)
  t.is(either3(false), 0)
})

test('either4', (t) => {
  t.is(either4(2), 2)
  t.is(either4('hello'), 'hello'.length)
  t.is(either4(true), 1)
  t.is(either4(false), 0)
  t.is(either4({ v: 1 }), 1)
  t.is(either4({ v: 'world' }), 'world'.length)
})

test.skipIf(noTokioAsync)('either promise in either a', async (t) => {
  t.is(await eitherPromiseInEitherA(1), false)
  t.is(await eitherPromiseInEitherA(20), true)
  t.is(await eitherPromiseInEitherA(Promise.resolve(1)), false)
  t.is(await eitherPromiseInEitherA(Promise.resolve(20)), true)
  t.is(await eitherPromiseInEitherA('abc'), false)
})

test('external', (t) => {
  const FX = 42
  const ext = createExternal(FX)
  t.is(getExternal(ext), FX)
  mutateExternal(ext, FX + 1)
  t.is(getExternal(ext), FX + 1)
  // @ts-expect-error
  t.throws(() => getExternal({}))
  const ext2 = createExternalString('wtf')
  // @ts-expect-error
  const e = t.throws(() => getExternal(ext2))
  t.is(e?.message, '<u32> on `External` is not the type of wrapped object')

  const extRef = createExternalRef(FX)
  t.is(getExternal(extRef), FX)
})

test('optional external', (t) => {
  const FX = 42
  const extEmpty = createOptionalExternal()
  t.is(getOptionalExternal(extEmpty), null)
  const ext = createOptionalExternal(FX)
  t.is(getOptionalExternal(ext), FX)
  mutateOptionalExternal(ext, FX + 1)
  t.is(getOptionalExternal(ext), FX + 1)
  // @ts-expect-error
  t.throws(() => getOptionalExternal({}))
  const ext2 = createExternalString('wtf')
  // @ts-expect-error
  const e = t.throws(() => getOptionalExternal(ext2))
  t.is(e?.message, '<u32> on `External` is not the type of wrapped object')
})

test('should be able to run script', async (t) => {
  t.is(runScript(`1 + 1`), 2)
  t.is(await runScript(`Promise.resolve(1)`), 1)
})

test('should be able to return object from shared crate', (t) => {
  t.deepEqual(returnFromSharedCrate(), {
    value: 42,
  })
})

test('async task without abort controller', async (t) => {
  t.is(await withoutAbortController(1, 2), 3)
})

// GHSA-qr54-xrr9-7575: a #[napi] class instance must be rejected as the
// signal, not type-confused with the AbortSignal stack.
test('class instance is rejected as AbortSignal', (t) => {
  const notASignal = new Animal(Kind.Dog, 'rex')
  t.throws(() => withAbortController(1, 2, notASignal as any), {
    message: 'Value is not an AbortSignal',
  })
  // the instance was not hijacked: its accessors still read class fields
  t.is(notASignal.name, 'rex')
})

// The abort listener is an extractable function value; calling it with a
// foreign receiver must be rejected instead of casting the receiver's wrap
// payload to the AbortSignal stack.
test('stolen abort listener rejects a foreign receiver', async (t) => {
  const ctrl = new AbortController()
  await withAbortController(1, 2, ctrl.signal)
  const [stolen] = getEventListeners(ctrl.signal, 'abort') as Array<() => void>
  t.throws(() => stolen.call(new Animal(Kind.Cat, 'felix')), {
    message: 'Value is not an AbortSignal',
  })
})

test('two tasks can share one AbortSignal', async (t) => {
  const ctrl = new AbortController()
  const [a, b] = await Promise.all([
    withAbortController(1, 2, ctrl.signal),
    withAbortController(3, 4, ctrl.signal),
  ])
  t.is(a, 3)
  t.is(b, 7)
})

test('async task with an already aborted signal', async (t) => {
  const ctrl = new AbortController()
  ctrl.abort()
  await t.throwsAsync(withAbortController(1, 2, ctrl.signal), {
    name: 'AbortError',
    message: 'AbortError',
  })
})

test('async task with different resolved values', async (t) => {
  const r1 = await asyncTaskOptionalReturn()
  t.falsy(r1)
  if (!isWasi) {
    await asyncTaskReadFile(import.meta.filename)
  }
  const r2 = await asyncResolveArray(2)
  t.deepEqual(r2, [0, 1])
})

test('async task with ArrayBuffer', async (t) => {
  const inputData = new Uint8Array([1, 2, 3, 4, 5])
  const result = await asyncTaskArraybuffer(Array.from(inputData))

  t.true(result instanceof ArrayBuffer)
  t.is(result.byteLength, 5)

  const view = new Uint8Array(result)
  t.deepEqual(Array.from(view), [1, 2, 3, 4, 5])

  // Test with empty array
  const emptyResult = await asyncTaskArraybuffer([])
  t.true(emptyResult instanceof ArrayBuffer)
  t.is(emptyResult.byteLength, 0)

  // Test with larger data
  const largeData = new Uint8Array(1000).fill(42)
  const largeResult = await asyncTaskArraybuffer(Array.from(largeData))
  t.true(largeResult instanceof ArrayBuffer)
  t.is(largeResult.byteLength, 1000)
  const largeView = new Uint8Array(largeResult)
  t.is(largeView[0], 42)
  t.is(largeView[999], 42)
})

test('with abort signal handle', async (t) => {
  const ctrl = new AbortController()
  const promise = withAbortSignalHandle(ctrl.signal)
  try {
    ctrl.abort()
    const ret = await promise
    t.is(ret, 999)
  } catch (err: unknown) {
    // sometimes on CI, the scheduled task is able to abort
    // so we only allow it to throw AbortError
    t.is((err as Error).message, 'AbortError')
  }
})

test('abort resolved task', async (t) => {
  const ctrl = new AbortController()
  await withAbortController(1, 2, ctrl.signal).then(() => ctrl.abort())
  t.pass('should not throw')
})

test('abort signal should be able to reuse with different tasks', async (t) => {
  const ctrl = new AbortController()
  await t.notThrowsAsync(async () => {
    try {
      const promise = Promise.all(
        Array.from({ length: 20 }).map(() =>
          withAbortController(1, 2, ctrl.signal),
        ),
      )
      ctrl.abort()
      await promise
    } catch (err: unknown) {
      // sometimes on CI, the scheduled task is able to abort
      // so we only allow it to throw AbortError
      t.is((err as Error).message, 'AbortError')
    }
  })
})

test('async task finally must be called', async (t) => {
  const obj = {
    finally: false,
    resolve: false,
  }
  await asyncTaskFinally(obj)
  t.is(obj.finally, true)
  t.is(obj.resolve, true)
})

test('BigInt add', (t) => {
  t.is(bigintAdd(BigInt(1), BigInt(2)), BigInt(3))
})

test('create BigInt', (t) => {
  t.is(createBigInt(), BigInt('-3689348814741910323300'))
})

test('create BigInt i64', (t) => {
  t.is(createBigIntI64(), BigInt(100))
})

test('BigInt get_u64', (t) => {
  t.is(bigintGetU64AsString(BigInt(0)), '0')
})

test('js mod test', (t) => {
  t.is(xxh64Alias(Buffer.from('hello world')), BigInt('1116'))
  t.is(xxh3.xxh3_64(Buffer.from('hello world')), BigInt('1116'))
  t.is(xxh3.xxh128(Buffer.from('hello world')), BigInt('1116'))
  t.is(xxh2.xxh2Plus(1, 2), 3)
  t.is(xxh2.xxh3Xxh64Alias(Buffer.from('hello world')), BigInt('1116'))
  t.is(xxh3.ALIGNMENT, 16)
  const xx3 = new xxh3.Xxh3()
  xx3.update(Buffer.from('hello world'))
  t.is(xx3.digest(), BigInt('1116'))
})

test('classes of the same name in two namespaces', (t) => {
  const celsius = new Temperature(100)
  const fahrenheit: imperial.Temperature = celsius.toFahrenheit()
  t.true(fahrenheit instanceof imperial.Temperature)
  t.false(fahrenheit instanceof Temperature)
  t.is(fahrenheit.degrees, 212)

  const converted: Temperature = fahrenheit.toCelsius()
  t.true(converted instanceof Temperature)
  t.false(converted instanceof imperial.Temperature)
  t.is(converted.toFahrenheit().degrees, 212)

  t.true(Temperature.isCelsius(celsius))
  t.false(Temperature.isCelsius(fahrenheit))
  t.is(Temperature.first([celsius, converted]), celsius)
  t.throws(() => Temperature.first([fahrenheit as unknown as Temperature]), {
    code: 'InvalidArg',
  })

  celsius[Symbol.dispose]()
  t.is(celsius.degrees, NaN)
  fahrenheit[Symbol.dispose]()
  t.throws(() => fahrenheit.degrees)
})

test('nested namespaces', (t) => {
  t.is(xxh3.nested.xxh3NestedPlus(1, 2), 3)
  t.is(deep.left.deepLeft(), 'left')
  const right: deep.right.DeepRight = deep.left.deepLeftToRight(5)
  t.true(right instanceof deep.right.DeepRight)
  t.is(right.value(), 5)
  t.is(deep.left.inner.DEEP_DEPTH, 3)
  t.is(new deep.right.DeepRight(7).value(), 7)
  // A function or class keeps its identity and also holds the namespace under its name.
  t.is(deep(), 'root')
  t.deepEqual(Object.keys(deep).sort(), ['left', 'right'])
  t.is(deep.right.DeepRight.describe(), 'DeepRight')
})

test('from i128 i64', (t) => {
  t.is(bigintFromI64(), BigInt('100'))
  t.is(bigintFromI128(), BigInt('-100'))
})

test.skipIf(Boolean(process.env.WASI_TEST))('call ThreadsafeFunction', (t) => {
  let i = 0
  let value = 0
  return new Promise((resolve) => {
    callThreadsafeFunction((err, v) => {
      t.is(err, null)
      i++
      value += v
      if (i === 100) {
        resolve()
        t.is(
          value,
          Array.from({ length: 100 }, (_, i) => i).reduce((a, b) => a + b),
        )
      }
    })
  })
})

test.skipIf(isEmscripten)('throw error from ThreadsafeFunction', async (t) => {
  const throwPromise = new Promise((_, reject) => {
    threadsafeFunctionThrowError(reject)
  })
  const err = await t.throwsAsync(throwPromise)
  t.is(err?.message, 'ThrowFromNative')
})

test.skipIf(isEmscripten)(
  'throw error from ThreadsafeFunction with status',
  async (t) => {
    const throwPromise = new Promise((_, reject) => {
      threadsafeFunctionThrowErrorWithStatus(reject)
    })
    const err = await t.throwsAsync(throwPromise)
    t.is((err as Error & { code?: string })?.code, 'CustomErrorStatus')
  },
)

test.skipIf(isEmscripten)(
  'throw error from ThreadsafeFunction with builder and status',
  async (t) => {
    const throwPromise = new Promise((_, reject) => {
      threadsafeFunctionBuildThrowErrorWithStatus(reject)
    })
    const err = await t.throwsAsync(throwPromise)
    t.is((err as Error & { code?: string })?.code, 'CustomErrorStatus')
  },
)

test('ThreadsafeFunction closure capture data', (t) => {
  return new Promise((resolve) => {
    const defaultValue = new Animal(Kind.Dog, '旺财')
    threadsafeFunctionClosureCapture(defaultValue, (value) => {
      resolve()
      t.is(value, defaultValue)
    })
  })
})

test.skipIf(isEmscripten)(
  'resolve value from thread safe function fatal mode',
  async (t) => {
    const tsfnFatalMode = new Promise<boolean>((resolve) => {
      threadsafeFunctionFatalMode(resolve)
    })
    t.true(await tsfnFatalMode)
  },
)

test.skipIf(isEmscripten)(
  'throw error from thread safe function fatal mode',
  (t) => {
    const p = exec('node ./tsfn-error.cjs', {
      cwd: __dirname,
    })
    let stderr = Buffer.from([])
    p.stderr?.on('data', (data) => {
      stderr = Buffer.concat([stderr, Buffer.from(data)])
    })
    return new Promise<void>((resolve) => {
      p.on('exit', (code) => {
        t.is(code, 1)
        const stderrMsg = stderr.toString('utf8')
        console.info(stderrMsg)
        t.true(stderrMsg.includes(`Error: Failed to convert JavaScript value`))
        resolve()
      })
    })
  },
)

test.skipIf(noTokioAsync)('await Promise in rust', async (t) => {
  const fx = 20
  const result = await asyncPlus100(
    new Promise((resolve) => {
      setTimeout(() => resolve(fx), 50)
    }),
  )
  t.is(result, fx + 100)
})

test.skipIf(noTokioAsync)(
  'Promise should reject raw error in rust',
  async (t) => {
    const fxError = new Error('What is Happy Planet')
    await t.throwsAsync(() => asyncPlus100(Promise.reject(fxError)), {
      message: fxError.message,
    })
  },
)

test.skipIf(noTokioAsync)(
  'Promise rejection is captured without coercion',
  async (t) => {
    // `describePromiseRejection` reports `"<status>|<reason>|<cause chain>"`, with
    // `-` for "no cause".
    //
    // A rejection value that N-API cannot reference directly. This used to fail
    // `napi_create_reference` and surface as `InvalidArg|Create Error reference
    // failed`, destroying the thrown value.
    t.is(
      await describePromiseRejection(Promise.reject('boom')),
      'GenericFailure|boom|-',
    )
    t.is(
      await describePromiseRejection(Promise.reject(42)),
      'GenericFailure||-',
    )
    t.is(
      await describePromiseRejection(Promise.reject(null)),
      'GenericFailure||-',
    )
    t.is(
      await describePromiseRejection(Promise.reject(undefined)),
      'GenericFailure||-',
    )
    // Real errors keep their own message; it is read, never coerced.
    t.is(
      await describePromiseRejection(Promise.reject(new TypeError('nope'))),
      'GenericFailure|nope|-',
    )
    t.is(
      await describePromiseRejection(Promise.resolve(undefined)),
      'resolved||-',
    )
  },
)

test.skipIf(noTokioAsync)(
  'a `message` accessor is never invoked',
  async (t) => {
    // The central claim of the non-coercing capture: `reason` is built only from
    // data readable *without running JavaScript*. `message` is looked up with
    // `Reflect.getOwnPropertyDescriptor` walking the prototype chain, so a data
    // property is read and an accessor is detected and left alone — where a plain
    // `napi_get_named_property` would have called it.
    let invocations = 0
    const observable = new Error('own message')
    Object.defineProperty(observable, 'message', {
      configurable: true,
      get() {
        invocations += 1
        return 'from the accessor'
      },
    })
    t.is(
      await describePromiseRejection(Promise.reject(observable)),
      'GenericFailure|JavaScript Error|-',
    )
    t.is(invocations, 0)

    // Same for an accessor inherited from a subclass prototype.
    let protoInvocations = 0
    class AccessorError extends Error {
      override get message() {
        protoInvocations += 1
        return 'from the prototype accessor'
      }
    }
    t.is(
      await describePromiseRejection(Promise.reject(new AccessorError())),
      'GenericFailure|JavaScript Error|-',
    )
    t.is(protoInvocations, 0)

    // A throwing accessor cannot even be reached, so nothing has to be contained —
    // but assert the environment is still clean afterwards.
    let throwingInvocations = 0
    const hostile = new Error('ignored')
    Object.defineProperty(hostile, 'message', {
      configurable: true,
      get() {
        throwingInvocations += 1
        throw new Error('thrown by the message accessor')
      },
    })
    t.is(
      await describePromiseRejection(Promise.reject(hostile)),
      'GenericFailure|JavaScript Error|-',
    )
    t.is(throwingInvocations, 0)
    t.is(
      await describePromiseRejection(Promise.resolve(undefined)),
      'resolved||-',
    )

    // A `message` data property up the prototype chain is still found: the walk
    // exists so this keeps working.
    class DataError extends Error {}
    DataError.prototype.message = 'from the prototype data property'
    t.is(
      await describePromiseRejection(Promise.reject(new DataError())),
      'GenericFailure|from the prototype data property|-',
    )
    // `new Error()` has no own `message`; `Error.prototype.message` is `''`.
    t.is(
      await describePromiseRejection(Promise.reject(new Error())),
      'GenericFailure||-',
    )
  },
)

test.skipIf(noTokioAsync)(
  'the `cause` chain survives the capture',
  async (t) => {
    // `Error::cause` used to be hardcoded to `None` here, which lost the cause on
    // the fallback path — off-thread or a foreign env, exactly where the retained
    // value is gone and `JsError::into_value` has to rebuild the error from
    // `reason`/`cause`.
    t.is(
      await describePromiseRejection(
        Promise.reject(
          new TypeError('the message', { cause: new RangeError('the cause') }),
        ),
      ),
      'GenericFailure|the message|the cause',
    )
    // The chain is followed, not just the first link.
    t.is(
      await describePromiseRejection(
        Promise.reject(
          new Error('L1', {
            cause: new Error('L2', { cause: new Error('L3') }),
          }),
        ),
      ),
      'GenericFailure|L1|L2<L3',
    )
    // A primitive cause is copied verbatim rather than coerced or dropped.
    t.is(
      await describePromiseRejection(
        Promise.reject(new Error('outer', { cause: 'just a string' })),
      ),
      'GenericFailure|outer|just a string',
    )
    // ...and a `get cause()` accessor is no more welcome than a `get message()`.
    let invocations = 0
    const hostile = new Error('accessor cause')
    Object.defineProperty(hostile, 'cause', {
      configurable: true,
      get() {
        invocations += 1
        return new Error('should never be read')
      },
    })
    t.is(
      await describePromiseRejection(Promise.reject(hostile)),
      'GenericFailure|accessor cause|-',
    )
    t.is(invocations, 0)

    // A cyclic chain terminates at the depth limit instead of recursing until the
    // stack runs out, which is what `From<Unknown>` does on this input.
    const a = new Error('A')
    const b = new Error('B')
    a.cause = b
    b.cause = a
    t.is(
      await describePromiseRejection(Promise.reject(a)),
      'GenericFailure|A|B<A<B<A<B<A<B<A',
    )
  },
)

test('capture never performs a [[Get]] on the global Reflect', (t) => {
  // napi-rs#3423. `globalThis.Reflect` is configurable, so user code can
  // redefine it as an accessor, and reading it off the global per capture is an
  // ordinary `[[Get]]` — the accessor would run, mid-unwind, exactly the
  // arbitrary-user-code hazard the descriptor discipline exists to avoid. The
  // `Reflect.getOwnPropertyDescriptor` pair is therefore cached per env at
  // module registration: a post-load accessor must never fire during capture,
  // and capture keeps full fidelity because the load-time intrinsic still does
  // the reads.
  //
  // The patch window is fully synchronous, so no concurrent test can observe
  // the patched global, and every getter hit counted here was caused by the
  // capture calls between the two defineProperty calls.
  //
  // On the WASI lanes the addon's env lives in its own realm whose `Reflect`
  // this patch does not reach, so the hit counter is trivially 0 there; the
  // fidelity and identity assertions still hold. The native lane is the
  // meaningful one.
  const realReflect = globalThis.Reflect
  const realDescriptor = Object.getOwnPropertyDescriptor(globalThis, 'Reflect')!
  let hits = 0
  let described: string
  let identity: unknown
  const value = new TypeError('the message', {
    cause: new RangeError('the cause'),
  })
  Object.defineProperty(globalThis, 'Reflect', {
    configurable: true,
    get() {
      hits += 1
      return realReflect
    },
  })
  try {
    described = describeCapturedValue(value)
    identity = jsErrorFromRetainedValue(value)
  } finally {
    Object.defineProperty(globalThis, 'Reflect', realDescriptor)
  }
  t.is(hits, 0, 'a hostile Reflect accessor must not fire during capture')
  t.is(described, 'GenericFailure|the message|the cause')
  t.is(identity, value)
})

test('capture survives a deleted global Reflect with full fidelity', (t) => {
  // With the registration-time cache, a post-load `delete globalThis.Reflect`
  // cannot degrade capture. A per-call lookup would collapse the reason to
  // "JavaScript Error" and lose the cause here, so this is the mutation guard
  // for removing the cache. Synchronous window, as above.
  const realDescriptor = Object.getOwnPropertyDescriptor(globalThis, 'Reflect')!
  let described: string
  try {
    delete (globalThis as { Reflect?: unknown }).Reflect
    described = describeCapturedValue(
      new TypeError('kept', { cause: 'and this too' }),
    )
  } finally {
    Object.defineProperty(globalThis, 'Reflect', realDescriptor)
  }
  t.is(described, 'GenericFailure|kept|and this too')
})

test('capture ignores a post-load replacement of Reflect', (t) => {
  // Same property from the other side: overwriting `Reflect` with a data
  // property that has no usable `getOwnPropertyDescriptor` must not degrade
  // capture either — the cache pinned the load-time pair. Synchronous window.
  const realDescriptor = Object.getOwnPropertyDescriptor(globalThis, 'Reflect')!
  let described: string
  try {
    ;(globalThis as { Reflect?: unknown }).Reflect = {}
    described = describeCapturedValue(
      new TypeError('still read', { cause: new Error('still walked') }),
    )
  } finally {
    Object.defineProperty(globalThis, 'Reflect', realDescriptor)
  }
  t.is(described, 'GenericFailure|still read|still walked')
})

test('capture reads lone surrogates without re-validating UTF-8', (t) => {
  // `owned_string_without_coercion` trusts `napi_get_value_string_utf8` to write
  // valid UTF-8 and skips re-validation. Lone surrogates are the input that
  // would break that trust. V8 replaces each one with U+FFFD. emnapi instead
  // folds it into the next code unit, so the WASI lane only checks the shape.
  const fromMessage = describeCapturedValue(new Error('a\uD800b\uDC00'))
  const fromPrimitive = describeCapturedValue('\uDC00z')
  if (process.env.WASI_TEST) {
    t.regex(fromMessage, /^GenericFailure\|a.+\|-$/u)
    t.regex(fromPrimitive, /^GenericFailure\|.+\|-$/u)
  } else {
    t.is(fromMessage, 'GenericFailure|a�b�|-')
    t.is(fromPrimitive, 'GenericFailure|�z|-')
  }
})

const RETAINED_VALUES: [string, unknown][] = [
  ['string', 'a primitive string'],
  ['number', 42],
  ['null', null],
  ['undefined', undefined],
  ['boolean', false],
  ['bigint', 7n],
  ['symbol', Symbol('marker')],
  ['plain object', { tag: 'marker' }],
  ['array', [1, 2, 3]],
  ['function', function marker() {}],
]
const ANY_THROWN: [string, unknown][] = [
  ...RETAINED_VALUES,
  ['Error', new TypeError('a real error')],
]

function settle(promise: Promise<unknown>) {
  return promise.then(
    (value) => ({ rejected: false, value }),
    (value: unknown) => ({ rejected: true, value }),
  )
}

test.skipIf(noTokioAsync)(
  'a rejected promise settles JavaScript with the identical value',
  async (t) => {
    // The central claim: the value is retained, not coerced, so it comes back as
    // *itself*. Asserting the message is not enough — a synthesized `Error`
    // carrying the same message would pass that and fail this.
    for (const [label, value] of ANY_THROWN) {
      const settled = await settle(asyncPlus100(Promise.reject(value)))
      t.true(settled.rejected, `${label} should reject`)
      t.is(settled.value, value, `${label} should reject with the same value`)
    }
  },
)

test('an AsyncTask rejecting with a captured value settles with the identical value', async (t) => {
  // Same contract as the deferred/promise settlement paths, on the
  // `napi_create_async_work` completion path: an `Error` captured on the JS
  // thread with `Error::from_unknown_without_coercion`, carried through
  // `Task::compute` on the libuv thread and handed back by the default
  // `Task::reject`, must reject the promise with the retained value itself.
  // Asserting the message is not enough — the bug this guards against
  // (`JsError::into_value`'s `napi_is_error` gate on the completion path)
  // produced a synthesized `Error` carrying the same reason.
  for (const [label, value] of ANY_THROWN) {
    const settled = await settle(asyncTaskRejectWithCapturedValue(value))
    t.true(settled.rejected, `${label} should reject`)
    t.is(settled.value, value, `${label} should reject with the same value`)
  }
})

test('call ThreadsafeFunction with callback', async (t) => {
  await t.notThrowsAsync(
    () =>
      new Promise<void>((resolve) => {
        tsfnCallWithCallback(() => {
          resolve()
          return 'ReturnFromJavaScriptRawCallback'
        })
      }),
  )
})

test.skipIf(noTokioAsync)('async call ThreadsafeFunction', async (t) => {
  await t.notThrowsAsync(() =>
    tsfnAsyncCall((arg1, arg2, arg3) => {
      t.is(arg1, 0)
      t.is(arg2, 1)
      t.is(arg3, 2)
      return 'ReturnFromJavaScriptRawCallback'
    }),
  )
})

// https://github.com/napi-rs/napi-rs/issues/2727
test('provide undefined to tsfn', async (t) => {
  // @ts-expect-error
  t.throws(() => tsfnAsyncCall(), {
    code: 'InvalidArg',
  })
})

test.skipIf(noTokioAsync)(
  'Throw from ThreadsafeFunction JavaScript callback',
  async (t) => {
    const errMsg = 'ThrowFromJavaScriptRawCallback'
    await t.throwsAsync(
      () =>
        tsfnThrowFromJs(() => {
          throw new Error(errMsg)
        }),
      {
        message: errMsg,
      },
    )

    await t.throwsAsync(
      async () => {
        await tsfnThrowFromJs(() => {
          const a = {}
          // @ts-expect-error
          a.c.d = 2
          return Promise.resolve(1)
        })
        await tsfnThrowFromJsCallbackContainsTsfn(() => {
          const a = {}
          // @ts-expect-error
          a.b.c = 1
          tsfnThrowFromJs(() => {
            // @ts-expect-error
            a.c.d = 2
            return Promise.resolve(1)
          })
          return Promise.resolve(1)
        })
      },
      {
        instanceOf: TypeError,
        message: "Cannot set properties of undefined (setting 'd')",
      },
    )
  },
)

test.skipIf(noTokioAsync)(
  'a primitive thrown from a ThreadsafeFunction callback is delivered, not fatal',
  async (t) => {
    // `napi_create_reference` rejects every non-object below Node-API 10, so
    // retaining the thrown value used to fail here and take the process down:
    // reporting the failure as the callback's own status raised a fatal exception
    // for an error that had already been delivered.
    const thrown = 'a primitive string'
    const settled = await settle(
      tsfnThrowFromJs(() => {
        throw thrown
      }),
    )
    t.true(settled.rejected)
    t.is(settled.value, thrown)
  },
)

test.skipIf(noTokioAsync)(
  'a value thrown from a ThreadsafeFunction callback keeps its identity',
  async (t) => {
    // Same contract as a promise rejection: JavaScript may throw *anything* and
    // the value has to come back as itself. Asserting the message is not enough —
    // a synthesized `Error` carrying the same message would pass that and fail
    // this. `throw null` and `throw Symbol()` additionally used to leave a second
    // exception pending in the env (`napi_coerce_to_string` throws on a symbol).
    for (const [label, value] of ANY_THROWN) {
      const settled = await settle(
        tsfnThrowFromJsCatchRecover(() => {
          throw value
        }),
      )
      t.true(settled.rejected, `${label} should reject`)
      t.is(settled.value, value, `${label} should reject with itself`)
    }
  },
)

test('Env::create_error never hands back a retained non-error value', (t) => {
  // `from_unknown_without_coercion` retains whatever JavaScript handed over,
  // which is exactly right where the value must come back as itself — a promise
  // rejection, an `AsyncGenerator.throw()`, a throw out of a ThreadsafeFunction
  // callback, and every `ToNapiValue` conversion feeding them.
  //
  // `Env::create_error` is not a conversion. It *constructs* an error object and
  // is documented to return one, so it used to be the odd one out: given an
  // `Error` that retained `42` it returned the number `42`, after which every
  // object operation the caller performed on the "error" silently no-oped.
  for (const [label, value] of RETAINED_VALUES) {
    const result = createErrorFromRetainedValue(value)
    t.true(
      result instanceof Error,
      `create_error should synthesize an Error for a retained ${label}`,
    )
    t.not(
      result,
      value,
      `create_error should not hand back the retained ${label} itself`,
    )
  }
  // A retained *error* is still reused verbatim: gating on `napi_is_error` is
  // what preserves identity where identity is meaningful.
  const real = new TypeError('a real error')
  t.is(createErrorFromRetainedValue(real), real)
  // And the result is a real object, so the operations the caller performs on it
  // actually take effect.
  const synthesized = createErrorFromRetainedValue(42) as { marker?: number }
  synthesized.marker = 1
  t.is(synthesized.marker, 1)
})

test('the JsError wrappers convert a retained value back verbatim', (t) => {
  // The other half of the same rule, and the reason `Env::create_error` had to be
  // singled out rather than gating everything: `ToNapiValue for JsError` and
  // friends are conversions, on exactly the same footing as `ToNapiValue for
  // Error`. An addon returning `JsTypeError::from(Error::from_unknown_without_
  // coercion(value))` is relaying a value JavaScript chose, so JavaScript gets it
  // back as itself — no `napi_is_error` gate, no synthesized replacement.
  const converters: [string, (value: unknown) => unknown][] = [
    ['JsError', jsErrorFromRetainedValue],
    ['JsTypeError', jsTypeErrorFromRetainedValue],
    ['JsRangeError', jsRangeErrorFromRetainedValue],
  ]
  for (const [api, convert] of converters) {
    for (const [label, value] of RETAINED_VALUES) {
      t.is(
        convert(value),
        value,
        `${api} should hand the retained ${label} back verbatim`,
      )
    }
    const real = new TypeError('a real error')
    t.is(
      convert(real),
      real,
      `${api} should hand a retained Error back verbatim`,
    )
  }
})

test('the JsError wrappers keep their subclass when there is nothing to reuse', (t) => {
  // The bug a plain revert would reintroduce. With no retained value the
  // conversion has to synthesize, and it must use the constructor its wrapper
  // names. Delegating to `ToNapiValue for Error` fell back to
  // `JsError::into_value`, so every `JsTypeError`/`JsRangeError` built in Rust
  // arrived in JavaScript as a plain `Error`.
  const plain = jsErrorWithoutRetainedValue('plain') as Error
  t.is(plain.constructor.name, 'Error')
  t.is(plain.message, 'plain')

  const type = jsTypeErrorWithoutRetainedValue('typed') as Error
  t.true(type instanceof TypeError)
  t.is(type.constructor.name, 'TypeError')
  t.is(type.message, 'typed')

  const range = jsRangeErrorWithoutRetainedValue('ranged') as Error
  t.true(range instanceof RangeError)
  t.is(range.constructor.name, 'RangeError')
  t.is(range.message, 'ranged')
})

test.skipIf(noTokioAsync)(
  'call_async_catch catches throw from CalleeHandled=false ThreadsafeFunction',
  async (t) => {
    await t.throwsAsync(
      () =>
        tsfnThrowFromJsCatch((arg) => {
          throw new Error(arg)
        }),
      {
        message: 'foo',
      },
    )
  },
)

test.skipIf(noTokioAsync)(
  'call_async_catch on CalleeHandled=true ThreadsafeFunction propagates throw',
  async (t) => {
    await t.throwsAsync(
      () =>
        tsfnThrowFromJsCatchHandled((_err, arg) => {
          throw new Error(arg)
        }),
      {
        message: 'foo',
      },
    )
  },
)

test.skipIf(noTokioAsync)(
  'call_async_catch preserves original JS exception object',
  async (t) => {
    const thrown = new Error('foo')
    // @ts-expect-error custom property on Error
    thrown.code = 'E_FOO'
    const err = await t.throwsAsync(() =>
      tsfnThrowFromJsCatchRecover(() => {
        throw thrown
      }),
    )
    // The Rust side propagates the original napi::Error; its maybe_ref reference
    // round-trips back through ToNapiValue for Error, so JS receives the exact
    // same Error instance that was thrown, with custom properties intact.
    // @ts-expect-error reading custom property on Error
    t.is(err?.code, 'E_FOO')
    t.is(err?.message, 'foo')
    t.is(err, thrown)
  },
)

test.skipIf(noTokioAsync)(
  'a JS exception keeps its subclass, cause and own properties',
  async (t) => {
    // The shape a real addon sees: user code throws an `Error` subclass carrying
    // `cause` and custom fields. Everything but the message used to be erased on
    // wasm, where the exception object was not referenced at all.
    const cause = new RangeError('the cause')
    const thrown = new TypeError('the message', { cause })
    // @ts-expect-error custom property on Error
    thrown.code = 'E_CUSTOM'
    // @ts-expect-error custom property on Error
    thrown.detail = { nested: [1, 2, 3] }

    const err = await t.throwsAsync(() =>
      tsfnThrowFromJsCatchRecover(() => {
        throw thrown
      }),
    )
    t.is(err, thrown)
    t.true(err instanceof TypeError)
    t.is(err?.message, 'the message')
    t.is(err?.cause, cause)
    // @ts-expect-error reading custom property on Error
    t.is(err?.code, 'E_CUSTOM')
    // @ts-expect-error reading custom property on Error
    t.deepEqual(err?.detail, { nested: [1, 2, 3] })
  },
)

test.skipIf(noTokioAsync)(
  'a rejected promise keeps its subclass, cause and own properties',
  async (t) => {
    // Same identity requirement on the other capture path: `Promise` rejection,
    // which reaches Rust through `Error::from_unknown_without_coercion`.
    const cause = new RangeError('the cause')
    const rejection = new TypeError('the message', { cause })
    // @ts-expect-error custom property on Error
    rejection.code = 'E_CUSTOM'

    const err = await t.throwsAsync(() =>
      asyncPlus100(Promise.reject(rejection)),
    )
    t.is(err, rejection)
    t.true(err instanceof TypeError)
    t.is(err?.cause, cause)
    // @ts-expect-error reading custom property on Error
    t.is(err?.code, 'E_CUSTOM')
  },
)

test.skipIf(isEmscripten)(
  'napi::Error from a JS sync throw can be dropped on another thread',
  async (t) => {
    // https://github.com/rolldown/rolldown/issues/10075
    // On wasm targets this used to crash the wasi worker with
    // `Cannot read properties of undefined (reading 'checkGCAccess')`.
    const reason = await tsfnThrowFromJsCatchDropInThread(() => {
      throw new Error('foo')
    })
    t.true(reason.includes('foo'))
  },
)

test.skipIf(isEmscripten)('accept ThreadsafeFunction', async (t) => {
  await new Promise<void>((resolve, reject) => {
    acceptThreadsafeFunction((err, value) => {
      if (err) {
        reject(err)
      } else {
        t.is(value, 1)
        resolve()
      }
    })
  })
})

test.skipIf(Boolean(process.env.WASI_TEST))(
  'ThreadsafeFunction creation pins the addon image',
  (t) => {
    // napi-rs#3423. Node unloads an addon once the environment that loaded it
    // goes away and no other environment holds it; on Windows that unmaps the
    // image. A ThreadsafeFunction handle's destructor is code in that image and
    // runs on whichever thread drops it last, which can be a foreign thread that
    // outlives the environment.
    //
    // Retention therefore has to happen at creation, on the environment's own
    // thread. Doing it only after a failed release misses the case that matters:
    // environment teardown finalizes the threadsafe function first, which marks
    // the handle aborted, and Drop then takes its no-op branch and never reaches
    // the release-failure path at all.
    //
    // wasm has no loader to pin and no image to unmap, so the counter is always
    // 0 there and there is nothing to assert.
    const before = moduleRetentionRequests()
    acceptThreadsafeFunction(() => {})
    const after = moduleRetentionRequests()
    t.true(
      after > before,
      `creating a ThreadsafeFunction must request module retention (${before} -> ${after})`,
    )
  },
)

test.skipIf(Boolean(process.env.WASI_TEST))(
  'capturing a JS value into an Error pins the addon image',
  (t) => {
    // napi-rs#3423, same hazard as the ThreadsafeFunction pin above: an `Error`
    // is `Send`, so the `Arc<ErrorRef>` created by
    // `Error::from_unknown_without_coercion` (and by `From<Unknown>`) can make
    // its last drop on a detached thread after the worker that created it — and
    // with it the only environment holding a worker-only addon — is gone.
    // `ErrorRef::drop` is code in the unloaded image and crashes on entry, before
    // it could observe the aborted custom-GC handle. Retention must therefore be
    // requested when the `ErrorRef` is created, on the env's thread, before the
    // value can escape.
    //
    // wasm has no loader to pin and no image to unmap, so the counter is always
    // 0 there and there is nothing to assert.
    const before = moduleRetentionRequests()
    const captured = jsErrorFromRetainedValue({ tag: 'pin me' })
    const after = moduleRetentionRequests()
    t.true(
      after > before,
      `capturing a JS value into an Error must request module retention (${before} -> ${after})`,
    )
    t.truthy(captured)
  },
)

test.skipIf(isEmscripten)('accept ThreadsafeFunction Fatal', async (t) => {
  await new Promise<void>((resolve) => {
    acceptThreadsafeFunctionFatal((value) => {
      t.is(value, 1)
      resolve()
    })
  })
})

test.skipIf(isEmscripten)('accept ThreadsafeFunction tuple args', async (t) => {
  await new Promise<void>((resolve, reject) => {
    acceptThreadsafeFunctionTupleArgs((err, num, bool, str) => {
      if (err) {
        return reject(err)
      }
      t.is(num, 1)
      t.is(bool, false)
      t.is(str, 'NAPI-RS')
      resolve()
    })
  })
})

test.skipIf(noTokioAsync)(
  'threadsafe function return Promise and await in Rust',
  async (t) => {
    const value = await tsfnReturnPromise((err, value) => {
      if (err) {
        throw err
      }
      return Promise.resolve(value + 2)
    })
    t.is(value, 5)
    await t.throwsAsync(
      () =>
        tsfnReturnPromiseTimeout((err, value) => {
          if (err) {
            throw err
          }
          return new Promise((resolve) => {
            setTimeout(() => {
              resolve(value + 2)
            }, 300)
          })
        }),
      {
        message: 'Timeout',
      },
    )
    // trigger Promise.then in Rust after `Promise` is dropped
    await new Promise((resolve) => setTimeout(resolve, 400))
  },
)

test.skipIf(noTokioAsync)('call async with unknown return value', async (t) => {
  await new Promise<number>((resolve, reject) => {
    return callAsyncWithUnknownReturnValue((err, value) => {
      if (err) {
        reject(err)
      } else {
        resolve(value)
        t.is(value, 42)
        return {}
      }
    }).then((result) => {
      t.is(result, 110)
    })
  })
})

test.skipIf(isEmscripten)('object only from js', (t) => {
  return new Promise((resolve, reject) => {
    receiveObjectOnlyFromJs({
      count: 100,
      callback: (err: Error | null, count: number) => {
        if (err) {
          reject(err)
        } else {
          t.is(count, 100)
          resolve()
        }
      },
    })
  })
})

test.skipIf(isEmscripten)('build ThreadsafeFunction from Function', (t) => {
  const subject = new Subject<void>()
  const fn = (a: number, b: number) => {
    t.is(a, 1)
    t.is(b, 2)
    subject.next()
    return a * b
  }

  buildThreadsafeFunctionFromFunction(fn)

  t.notThrows(() => {
    buildThreadsafeFunctionFromFunctionCalleeHandle(() => {})
  })

  return subject.pipe(take(3))
})

test.skipIf(noTokioAsync)('promise in either', async (t) => {
  t.is(await promiseInEither(1), false)
  t.is(await promiseInEither(20), true)
  t.is(await promiseInEither(Promise.resolve(1)), false)
  t.is(await promiseInEither(Promise.resolve(20)), true)
  // @ts-expect-error
  t.throws(() => promiseInEither('1'))
})

test('Date test', (t) => {
  const fixture = new Date('2016-12-24')
  t.is(dateToNumber(fixture), fixture.valueOf())
})

test('Date to chrono test', (t) => {
  const fixture = new Date('2022-02-09T19:31:55.396Z')
  t.is(chronoUtcDateToMillis(fixture), fixture.getTime())
  t.is(chronoLocalDateToMillis(fixture), fixture.getTime())
  t.is(chronoDateWithTimezoneToMillis(fixture), fixture.getTime())
  t.deepEqual(
    chronoDateAdd1Minute(fixture),
    new Date(fixture.getTime() + 60 * 1000),
  )
})

test('Get date', (t) => {
  const fixture1 = new Date('2024-02-07T18:28:18-0800')
  t.deepEqual(chronoDateFixtureReturn1(), fixture1)
  const fixture2 = new Date('2024-02-07T18:28:18+0530')
  t.deepEqual(chronoDateFixtureReturn2(), fixture2)
})

test('Class with getter setter closures', (t) => {
  const instance = new GetterSetterWithClosures()
  // @ts-expect-error
  instance.name = 'Allie'
  t.pass()
  // @ts-expect-error
  t.is(instance.name, `I'm Allie`)
  // @ts-expect-error
  t.is(instance.age, 0.3)
  // @ts-expect-error
  t.is(instance[instance.ageSymbol], 0.3)
})

test('Setter closure called with a different number of arguments', (t) => {
  const instance = new GetterSetterWithClosures() as { name?: string }
  const { set } = Object.getOwnPropertyDescriptor(instance, 'name')!
  Reflect.apply(set!, instance, ['Allie', 'Bob', 'Carol'])
  t.is(instance.name, `I'm Allie`)
  t.throws(() => Reflect.apply(set!, instance, []), {
    message: 'Missing argument in property setter',
  })
})

test('Date to chrono::NativeDateTime test', (t) => {
  const fixture = new Date()
  t.is(chronoNativeDateTime(fixture), fixture.valueOf())
})

test('Date from chrono::NativeDateTime test', (t) => {
  const fixture = chronoNativeDateTimeReturn()
  t.true(fixture instanceof Date)
  t.is(fixture?.toISOString(), '2016-12-23T15:25:59.325Z')
})

test('create symbol for', (t) => {
  t.is(createSymbolFor('foo'), Symbol.for('foo'))
})

test.skipIf(Boolean(process.env.WASI_TEST))('get module file name', (t) => {
  console.info(getModuleFileName())
  t.regex(
    getModuleFileName(),
    new RegExp(`example.${process.platform}-${process.arch}`),
  )
})

test('throw syntax error', (t) => {
  const message = `Syntax Error: Unexpected token '}'`
  const code = 'InvalidCharacterError'
  t.throws(
    () => throwSyntaxError(message, code),
    {
      code,
      instanceOf: SyntaxError,
    },
    message,
  )
})

test('type', (t) => {
  const rule: Rule = {
    name: 'rule',
    handler: (a) => {
      return a + 5
    },
  }
  t.is(callRuleHandler(rule, 1), 6)
})

test('tuple to array', (t) => {
  let t1: TupleToArray = ['a', 1]
  let t2: TupleToArray = ['b', 2, { merge: true }]
  let v = mergeTupleArray(t1, t1)
  t.deepEqual(v, ['a', 1, undefined])

  let mergev = mergeTupleArray(t1, t2)
  t.deepEqual(mergev, ['ab', 3, { merge: true }])
})

test('get class from array', (t) => {
  const classInArray = new ClassInArray(42)
  t.is(getClassFromArray([classInArray]), 42)
})

test.skipIf(noTokioAsync)('acceptStream', async (t) => {
  if (process.version.startsWith('v18')) {
    // https://github.com/nodejs/node/issues/56432
    t.pass('Skip when Node.js is 18 and WASI due to bug')
    return
  }
  const selfPath = fileURLToPath(import.meta.url)
  const nodeFileStream = createReadStream(selfPath)
  const buffer = await acceptStream(Readable.toWeb(nodeFileStream))
  t.is(buffer.toString('utf-8'), await nodeReadFile(selfPath, 'utf-8'))
})

test.skipIf(noTokioAsync)(
  'reading a stream that errors does not abort the process',
  async (t) => {
    if (process.version.startsWith('v18')) {
      t.pass('Skip when Node.js is 18 and WASI due to bug')
      return
    }
    // The consumer drops the read error on the Tokio thread. Before the owned-error
    // conversion this released a JS napi_ref off the JS thread and aborted the process;
    // now it resolves cleanly with the count of chunks read before the error.
    // Error on the second pull so the first chunk is actually delivered (calling
    // error() synchronously after enqueue would discard the queued chunk).
    let pulls = 0
    const stream = new ReadableStream<Uint8Array>({
      pull(controller) {
        if (pulls++ === 0) {
          controller.enqueue(new Uint8Array([1, 2, 3]))
        } else {
          controller.error(new Error('boom'))
        }
      },
    })
    t.is(await drainStreamCount(stream), 1)
  },
)

test.skipIf(noTokioAsync)(
  'reading a stream whose read() throws synchronously does not abort the process',
  async (t) => {
    if (process.version.startsWith('v18')) {
      t.pass('Skip when Node.js is 18 and WASI due to bug')
      return
    }
    // Regression: a synchronous throw from read() makes the threadsafe call wrap the
    // JS exception in a Rust Error that owns a napi_ref. That error must be rebuilt as
    // an owned, reference-free error on the JS thread before it is surfaced/dropped on
    // the Tokio runtime thread; otherwise releasing the napi_ref off the JS thread
    // aborts the process. drainStreamCount swallows the error, so a clean run resolves
    // with 0 chunks read.
    const stream = new ReadableStream<Uint8Array>({
      pull(controller) {
        controller.enqueue(new Uint8Array([1, 2, 3]))
      },
    })
    // Shadow getReader on this instance so napi binds a read() that throws synchronously.
    ;(stream as unknown as { getReader: () => unknown }).getReader = () => ({
      read() {
        throw new Error('synchronous read throw')
      },
      releaseLock() {},
    })
    t.is(await drainStreamCount(stream), 0)
  },
)

test.skipIf(noTokioAsync)(
  'reading a stream that rejects with a throwing message getter does not abort or hang',
  async (t) => {
    if (process.version.startsWith('v18')) {
      t.pass('Skip when Node.js is 18 and WASI due to bug')
      return
    }
    // The rejection value's `message` getter throws, so napi's message probe leaves a
    // pending JS exception. It must be cleared on the JS thread before the read error is
    // surfaced; otherwise the consumer is left with an independently pending exception.
    const stream = new ReadableStream<Uint8Array>({
      pull(controller) {
        const evil = {}
        Object.defineProperty(evil, 'message', {
          get() {
            throw new Error('message getter throw')
          },
        })
        controller.error(evil)
      },
    })
    t.is(await drainStreamCount(stream), 0)
  },
)

test.skipIf(noTokioAsync)(
  'Reader::cancel cancels the source once and keeps the stream locked',
  async (t) => {
    for (const type of [undefined, 'bytes'] as const) {
      for (const reason of [undefined, 'why']) {
        const label = `type=${type}, reason=${reason}`
        const pulls: number[] = []
        const cancels: unknown[][] = []
        const source = {
          pull(controller: { enqueue(chunk: Uint8Array<ArrayBuffer>): void }) {
            pulls.push(pulls.length + 1)
            controller.enqueue(new Uint8Array([pulls.length]))
          },
          cancel(...args: unknown[]) {
            cancels.push(args)
          },
        }
        // highWaterMark 0: `pull` runs only for a read that is waiting, so the number of
        // pulls is the number of reads the Reader sent.
        const stream =
          type === 'bytes'
            ? new ReadableStream({ ...source, type }, { highWaterMark: 0 })
            : new ReadableStream<Uint8Array>(source, { highWaterMark: 0 })
        const outcome = await readThenCancel(stream, 2, reason)
        t.is(outcome.chunks, 2, label)
        t.is(outcome.cancelError, undefined, label)
        t.is(outcome.secondCancelError, undefined, label)
        t.true(outcome.ended, label)
        t.true(outcome.staysEnded, label)
        // The source's cancel ran once, with `undefined` for no reason (as
        // `reader.cancel()` passes), and nothing was read after it.
        t.deepEqual(cancels, [[reason]], label)
        t.deepEqual(pulls, [1, 2], label)
        // The Reader never releases its lock.
        t.true(stream.locked, label)
        t.throws(() => stream.getReader(), { instanceOf: TypeError }, label)
      }
    }
  },
)

test.skipIf(noTokioAsync)(
  'Reader cancel handle settles a pending read and ends the reader',
  async (t) => {
    let markPulled!: () => void
    const pulled = new Promise<undefined>((resolve) => {
      markPulled = () => resolve(undefined)
    })
    let pulls = 0
    const cancels: unknown[][] = []
    const stream = new ReadableStream<Uint8Array>(
      {
        // Never enqueues, so the Reader's read stays pending until the cancel.
        pull() {
          pulls++
          markPulled()
        },
        cancel(...args: unknown[]) {
          cancels.push(args)
        },
      },
      { highWaterMark: 0 },
    )
    const outcome = await cancelPendingRead(stream, pulled, 'stop')
    t.is(outcome.cancelError, undefined)
    t.is(outcome.secondCancelError, undefined)
    // `next()` was waiting on the pending read; the cancel settled it and the reader ended.
    t.true(outcome.ended)
    t.true(outcome.staysEnded)
    t.deepEqual(cancels, [['stop']])
    t.is(pulls, 1)
    t.true(stream.locked)
  },
)

test.skipIf(noTokioAsync)(
  'Reader::cancel returns an error when the cancel fails',
  async (t) => {
    const stream = new ReadableStream<Uint8Array>(
      {
        pull(controller) {
          controller.enqueue(new Uint8Array([1]))
        },
        cancel() {
          throw new Error('cancel threw')
        },
      },
      { highWaterMark: 0 },
    )
    // A rejected reader.cancel() comes back as Err, not as an unhandled rejection (ava
    // fails the run on those).
    const outcome = await readThenCancel(stream, 1)
    t.is(outcome.chunks, 1)
    t.is(outcome.cancelError, 'cancel threw')
    // The stream is closed by then, so the second cancel resolves.
    t.is(outcome.secondCancelError, undefined)
    t.true(outcome.ended)
    t.true(outcome.staysEnded)
  },
)

test.skipIf(noTokioAsync)(
  'Reader::cancel on a reader without cancel() fails and read() still works',
  async (t) => {
    const stream = new ReadableStream<Uint8Array>()
    // A custom reader with no cancel method: read() must work as before.
    ;(stream as unknown as { getReader: () => unknown }).getReader = () => ({
      read() {
        return Promise.resolve({ done: false, value: new Uint8Array([1]) })
      },
      releaseLock() {},
    })
    const outcome = await readThenCancel(stream, 2)
    t.is(outcome.chunks, 2)
    t.is(outcome.cancelError, 'ReadableStream reader has no cancel method')
    t.is(
      outcome.secondCancelError,
      'ReadableStream reader has no cancel method',
    )
    t.true(outcome.ended)
    t.true(outcome.staysEnded)
  },
)

// A stream whose custom reader's `read()` never settles, so only the cancel itself can
// end the Reader. `pulled` resolves once the Reader has a read in flight.
function neverSettlingReader(cancel?: (reason: unknown) => unknown) {
  const { promise: pulled, resolve } = Promise.withResolvers<undefined>()
  const stream = new ReadableStream<Uint8Array>()
  ;(stream as unknown as { getReader: () => unknown }).getReader = () => ({
    read() {
      resolve(undefined)
      return new Promise(() => {})
    },
    ...(cancel ? { cancel } : {}),
    releaseLock() {},
  })
  return { stream, pulled }
}

test.skipIf(noTokioAsync)(
  'Reader cancel wakes a pending next() even when the read never settles',
  async (t) => {
    const cases: [
      string,
      ((reason: unknown) => unknown) | undefined,
      string | undefined,
    ][] = [
      [
        'no cancel method',
        undefined,
        'ReadableStream reader has no cancel method',
      ],
      [
        'cancel throws',
        () => {
          throw new Error('cancel threw')
        },
        'cancel threw',
      ],
      ['cancel resolves', () => Promise.resolve(), undefined],
    ]
    for (const [label, cancel, error] of cases) {
      const { stream, pulled } = neverSettlingReader(cancel)
      const outcome = await cancelPendingRead(stream, pulled, 'stop')
      t.is(outcome.cancelError, error, label)
      t.is(outcome.secondCancelError, error, label)
      // The JS read is still pending, but the cancel woke the task and the reader ended.
      t.true(outcome.ended, label)
      t.true(outcome.staysEnded, label)
    }
  },
)

test.skipIf(noTokioAsync)(
  'a kept cancel handle does not keep the waker of a finished reader',
  async (t) => {
    const cases: [string, () => ReadableStream<Uint8Array>, string][] = [
      [
        'end',
        () =>
          new ReadableStream({
            start(controller) {
              controller.enqueue(new Uint8Array([1]))
              controller.enqueue(new Uint8Array([2]))
              controller.close()
            },
          }),
        'end',
      ],
      [
        'error',
        () =>
          new ReadableStream({
            pull(controller) {
              controller.error(new Error('boom'))
            },
          }),
        'end',
      ],
      [
        'cancel',
        () => neverSettlingReader(() => Promise.resolve()).stream,
        'cancel',
      ],
      [
        'drop',
        () =>
          new ReadableStream({
            start(controller) {
              controller.enqueue(new Uint8Array([1]))
            },
          }),
        'drop',
      ],
      [
        'drop while a read is pending',
        () => neverSettlingReader().stream,
        'drop-pending',
      ],
    ]
    for (const [label, makeStream, mode] of cases) {
      // The cancel handle is still alive when the clones are counted.
      t.is(await readerWakerClonesAfterRead(makeStream(), mode), 0, label)
    }
  },
)

test.skipIf(noTokioAsync)(
  'what reader.cancel() returns is followed like await',
  async (t) => {
    const cases: [string, () => unknown, string | undefined][] = [
      ['undefined', () => undefined, undefined],
      ['a number', () => 42, undefined],
      ['an object without then', () => ({}), undefined],
      [
        'a thenable that fulfills',
        () => ({
          // oxlint-disable-next-line unicorn/no-thenable
          then(resolve: (value: unknown) => void) {
            resolve(undefined)
          },
        }),
        undefined,
      ],
      [
        'a thenable that rejects',
        () => ({
          // oxlint-disable-next-line unicorn/no-thenable
          then(_: unknown, reject: (error: unknown) => void) {
            reject(new Error('thenable rejected'))
          },
        }),
        'thenable rejected',
      ],
      [
        'a thenable whose then throws',
        () => ({
          // oxlint-disable-next-line unicorn/no-thenable
          then() {
            throw new Error('then threw')
          },
        }),
        'then threw',
      ],
      [
        'a then getter that throws',
        () => ({
          // oxlint-disable-next-line unicorn/no-thenable
          get then() {
            throw new Error('then getter threw')
          },
        }),
        'then getter threw',
      ],
      // `await` follows a native Promise without looking up `then`, so its own `then`
      // being removed changes nothing.
      [
        'a rejected Promise whose own then is undefined',
        () =>
          Object.assign(Promise.reject(new Error('failed')), {
            // oxlint-disable-next-line unicorn/no-thenable
            then: undefined,
          }),
        'failed',
      ],
      [
        'a fulfilled Promise whose own then is undefined',
        // oxlint-disable-next-line unicorn/no-thenable
        () => Object.assign(Promise.resolve(), { then: undefined }),
        undefined,
      ],
    ]
    for (const [label, cancel, error] of cases) {
      const queued = neverSettlingReader(cancel)
      const outcome = await cancelPendingRead(queued.stream, queued.pulled)
      t.is(outcome.cancelError, error, `queued: ${label}`)
      t.true(outcome.ended, `queued: ${label}`)

      const now = neverSettlingReader(cancel)
      const read = new ClosableStreamRead(now.stream)
      const done = read.readToEnd()
      await now.pulled
      t.is(await read.close(), error ?? null, `on the JS thread: ${label}`)
      t.is(await done, 0, `on the JS thread: ${label}`)
    }
  },
)

test.skipIf(noTokioAsync)(
  'ReaderCancelHandle::cancel_on_js_thread runs the source cancel before it returns',
  async (t) => {
    for (const reason of [undefined, 'why']) {
      const log: string[] = []
      const cancels: unknown[][] = []
      const { promise: pulled, resolve: markPulled } =
        Promise.withResolvers<undefined>()
      const stream = new ReadableStream<Uint8Array>(
        {
          // Never enqueues, so the Reader's read stays in flight until the cancel.
          pull() {
            log.push('pull')
            markPulled(undefined)
          },
          cancel(...args: unknown[]) {
            log.push('cancel')
            cancels.push(args)
          },
        },
        { highWaterMark: 0 },
      )
      const read = new ClosableStreamRead(stream)
      const done = read.readToEnd()
      await pulled
      const first = read.close(reason)
      log.push('close returned')
      const second = read.close(reason)
      log.push('close returned')
      t.deepEqual(
        log,
        ['pull', 'cancel', 'close returned', 'close returned'],
        `${reason}`,
      )
      t.deepEqual(cancels, [[reason]], `${reason}`)
      t.is(await first, null, `${reason}`)
      t.is(await second, null, `${reason}`)
      // The read in flight was settled as done and the reader ended.
      t.is(await done, 0, `${reason}`)
      t.deepEqual(
        log,
        ['pull', 'cancel', 'close returned', 'close returned'],
        `${reason}`,
      )
      t.true(stream.locked, `${reason}`)
    }
  },
)

test.skipIf(noTokioAsync)(
  'ReaderCancelHandle::cancel runs the source cancel later, even from the JS thread',
  async (t) => {
    const log: string[] = []
    const { promise: pulled, resolve: markPulled } =
      Promise.withResolvers<undefined>()
    const stream = new ReadableStream<Uint8Array>(
      {
        pull() {
          log.push('pull')
          markPulled(undefined)
        },
        cancel() {
          log.push('cancel')
        },
      },
      { highWaterMark: 0 },
    )
    const read = new ClosableStreamRead(stream)
    const done = read.readToEnd()
    await pulled
    const settled = read.closeQueued()
    log.push('close returned')
    t.deepEqual(log, ['pull', 'close returned'])
    t.is(await settled, null)
    t.deepEqual(log, ['pull', 'close returned', 'cancel'])
    t.is(await done, 0)
  },
)

test.skipIf(noTokioAsync)(
  'cancel_on_js_thread can be called again from inside the source cancel',
  async (t) => {
    const log: string[] = []
    let nested: Promise<string | null | undefined> | undefined
    const stream = new ReadableStream<Uint8Array>({
      cancel(reason) {
        log.push(`cancel ${reason}`)
        // The stream is closed by now: this resolves and does not call here again.
        nested = read.close('nested')
        log.push('nested close returned')
      },
    })
    const read = new ClosableStreamRead(stream)
    const outer = read.close('outer')
    log.push('close returned')
    t.deepEqual(log, [
      'cancel outer',
      'nested close returned',
      'close returned',
    ])
    t.is(await outer, null)
    t.is(await nested, null)
  },
)

test.skipIf(noTokioAsync)(
  'cancel_on_js_thread after the stream ended or errored',
  async (t) => {
    const cancels: unknown[] = []
    const ended = new ReadableStream<Uint8Array>({
      start(controller) {
        controller.close()
      },
      cancel(reason) {
        cancels.push(reason)
      },
    })
    const endedRead = new ClosableStreamRead(ended)
    t.is(await endedRead.readToEnd(), 0)
    t.is(await endedRead.close(), null)
    t.is(await endedRead.close(), null)

    const errored = new ReadableStream<Uint8Array>({
      start(controller) {
        controller.error(new Error('boom'))
      },
      cancel(reason) {
        cancels.push(reason)
      },
    })
    const erroredRead = new ClosableStreamRead(errored)
    await t.throwsAsync(() => erroredRead.readToEnd(), { message: 'boom' })
    // reader.cancel() rejects with the stored error. It comes back as the outcome, not as an
    // unhandled rejection (ava fails the run on those).
    t.is(await erroredRead.close(), 'boom')
    t.deepEqual(cancels, [])
  },
)

test.skipIf(noTokioAsync)(
  'cancel_on_js_thread on a custom reader throws at once and still ends the reader',
  async (t) => {
    const cases: [
      string,
      ((reason: unknown) => unknown) | undefined,
      string,
    ][] = [
      [
        'no cancel method',
        undefined,
        'ReadableStream reader has no cancel method',
      ],
      [
        'cancel throws',
        () => {
          throw new Error('cancel threw')
        },
        'cancel threw',
      ],
    ]
    for (const [label, cancel, message] of cases) {
      const { stream, pulled } = neverSettlingReader(cancel)
      const read = new ClosableStreamRead(stream)
      const done = read.readToEnd()
      await pulled
      t.throws(() => read.close(), { message }, label)
      // The read never settles, but the cancel woke the task and the reader ended.
      t.is(await done, 0, label)
    }
  },
)

// Runs one message of `worker.js` in a new worker and ends the worker. `execArgv: []`
// keeps ava's `--import` out of it, as in worker-thread.spec.ts.
function inWorker(type: string): Promise<unknown> {
  const worker = new Worker(join(__dirname, 'worker.js'), {
    env: process.env,
    execArgv: [],
  })
  return new Promise((resolve, reject) => {
    worker.once('error', reject)
    worker.once('message', (message) => {
      worker.terminate().then(() => resolve(message), reject)
    })
    worker.postMessage({ type })
  })
}

// Each worker gets its own wasm memory, so a worker cannot see the stashed handle.
test.skipIf(Boolean(process.env.WASI_TEST))(
  'cancel_on_js_thread from another env returns an error and does nothing else',
  async (t) => {
    const envError =
      /must be called on the stream's JavaScript thread, with its env/

    // A handle made here, used in a worker.
    const cancels: unknown[] = []
    let controller!: ReadableStreamDefaultController<Uint8Array>
    const stream = new ReadableStream<Uint8Array>({
      start(c) {
        controller = c
      },
      cancel(reason) {
        cancels.push(reason)
      },
    })
    const read = new ClosableStreamRead(stream)
    read.stashCancelHandle()
    const done = read.readToEnd()
    t.regex(String(await inWorker('stream:cancel-stashed')), envError)
    dropStashedCancelHandle()
    // Nothing happened: the source's cancel did not run and the reader still reads.
    controller.enqueue(new Uint8Array([1]))
    controller.close()
    t.is(await done, 1)
    t.deepEqual(cancels, [])

    // The same with a custom reader that has no cancel method: the env is checked first.
    const { promise: chunkReady, resolve: releaseChunk } =
      Promise.withResolvers<undefined>()
    const noCancel = new ReadableStream<Uint8Array>()
    let reads = 0
    ;(noCancel as unknown as { getReader: () => unknown }).getReader = () => ({
      read: () =>
        reads++ === 0
          ? chunkReady.then(() => ({ done: false, value: new Uint8Array([1]) }))
          : Promise.resolve({ done: true, value: undefined }),
      releaseLock() {},
    })
    const noCancelRead = new ClosableStreamRead(noCancel)
    noCancelRead.stashCancelHandle()
    const noCancelDone = noCancelRead.readToEnd()
    t.regex(String(await inWorker('stream:cancel-stashed')), envError)
    dropStashedCancelHandle()
    releaseChunk(undefined)
    // Not ended by the failed call: the chunk still arrives.
    t.is(await noCancelDone, 1)

    // A handle from a worker that is gone, used here and in new workers. A new worker's env
    // often gets the address of the one that is gone.
    t.is(await inWorker('stream:stash'), 'stashed')
    t.regex(String(cancelStashedOnJsThread()), envError)
    for (let i = 0; i < 3; i++) {
      t.regex(String(await inWorker('stream:cancel-stashed')), envError)
    }
    dropStashedCancelHandle()
  },
)

// Each worker gets its own wasm memory, so the kept future is not visible here.
test.skipIf(Boolean(process.env.WASI_TEST))(
  'a queued cancel settles when its env is torn down before the call runs',
  async (t) => {
    // The worker queues a cancel while its environment is torn down, after the last call
    // that can still run; the future must not stay pending.
    t.is(await inWorker('stream:cancel-at-teardown'), 'armed')
    t.is(
      await queuedCancelAtTeardownOutcome(5000),
      'ReadableStream cancel was dropped before it settled',
    )
  },
)

test.skipIf(noTokioAsync)(
  'ReadableStream::cancel cancels an unlocked stream and rejects on a locked one',
  async (t) => {
    const cancels: unknown[][] = []
    const makeStream = () =>
      new ReadableStream<Uint8Array>({
        cancel(...args: unknown[]) {
          cancels.push(args)
        },
      })
    await cancelReadableStream(makeStream())
    await cancelReadableStream(makeStream(), 'bye')
    t.deepEqual(cancels, [[undefined], ['bye']])

    const locked = makeStream()
    locked.getReader()
    await t.throwsAsync(() => cancelReadableStream(locked), {
      message: /locked/,
    })
    t.is(cancels.length, 2)
  },
)

// WASI: ReadableStream controller.enqueue does not accept SharedArrayBuffer.
test.skipIf(Boolean(process.env.WASI_TEST))(
  'create readable stream from channel',
  async (t) => {
    const stream = await createReadableStream()
    const chunks = []
    for await (const chunk of stream) {
      chunks.push(chunk)
    }
    t.is(Buffer.concat(chunks).toString('utf-8'), 'hello'.repeat(100))
    const { ReadableStream } = await import('web-streams-polyfill')
    // @ts-expect-error ReadableStream polyfill types conflict
    const streamFromClass = await createReadableStreamFromClass(ReadableStream)
    const chunksFromClass = []
    for await (const chunk of streamFromClass) {
      chunksFromClass.push(chunk)
    }
    t.is(Buffer.concat(chunksFromClass).toString('utf-8'), 'hello'.repeat(100))
  },
)

// WASI: create_with_stream_bytes is native (tokio) only.
test.skipIf(Boolean(process.env.WASI_TEST))(
  'an erroring output ReadableStream rejects without corrupting the heap',
  async (t) => {
    // Regression guard for the off-thread `FunctionRef` drop. When a
    // `create_with_stream_bytes` output rejects, napi drops the pull resolver — which
    // owns the controller's `enqueue`/`close` `FunctionRef`s — on a Tokio worker
    // thread. Before the fix, `FunctionRef::drop` deleted those thread-affine
    // `napi_ref`s off the JS thread, corrupting V8's handle table; the process then
    // crashed (SIGSEGV/SIGBUS) once the JS thread next touched the damaged heap.
    // Rejects are fanned out concurrently and interleaved with allocation churn so the
    // corruption reliably surfaces; a clean run survives every round and each stream
    // rejects.
    const drain = async () => {
      const reader = createErroringReadableStream().getReader()
      for (;;) {
        const { done } = await reader.read()
        if (done) break
      }
    }
    for (let round = 0; round < 60; round++) {
      await Promise.all(
        Array.from({ length: 32 }, () =>
          drain().then(
            () => t.fail('erroring stream should reject'),
            () => {
              // churn the JS heap so a corrupted V8 handle slot is reused and faults
              for (let k = 0; k < 200; k++)
                void { a: k, b: `s${k}`.repeat(4), c: [k] }
            },
          ),
        ),
      )
    }
    t.pass()
  },
)

// WASI: ReadableStream controller.enqueue does not accept SharedArrayBuffer.
test.skipIf(Boolean(process.env.WASI_TEST))(
  'create readable stream from channel with object',
  async (t) => {
    const stream = await createReadableStreamWithObject()
    const chunks = []
    for await (const chunk of stream) {
      chunks.push(chunk)
    }

    t.is(chunks.length, 100)

    chunks.forEach((chunk, index) => {
      t.truthy(
        chunk?.something,
        `Element ${index} doesn't have chunk.something`,
      )
      t.is(
        chunk.something.hello,
        '',
        `Element ${index} hello is an empty string`,
      )
      t.is(chunk.name, '', `Element ${index} name is not an empty string`)
      t.is(chunk.size, index, `Element ${index} size has to be ${index}`)
    })
  },
)

// WASI: ReadableStream controller.enqueue does not accept SharedArrayBuffer.
test.skipIf(Boolean(process.env.WASI_TEST))(
  'readable stream cancellation should cleanup resources',
  async (t) => {
    const stream = await createReadableStreamWithObject()
    const reader = stream.getReader()

    // Read a couple items
    const first = await reader.read()
    t.false(first.done)
    t.is(first.value?.size, 0)

    const second = await reader.read()
    t.false(second.done)
    t.is(second.value?.size, 1)

    // Cancel early - this should trigger the cancel callback and cleanup resources
    await t.notThrowsAsync(async () => {
      await reader.cancel('user cancelled')
    })

    // Subsequent reads should return done
    const afterCancel = await reader.read()
    t.true(afterCancel.done)
  },
)

test.skipIf(isEmscripten)('spawnThreadInThread should be fine', async (t) => {
  await new Promise((resolve, reject) => {
    spawnThreadInThread((err, num) => {
      if (err) {
        reject(err)
      } else {
        t.is(num, 42)
        resolve(void 0)
      }
      return 0
    })
  })
  t.pass()
})

test('should generate correct type def file', async (t) => {
  if (process.env.WASI_TEST || process.platform === 'freebsd') {
    t.pass()
  } else {
    t.snapshot(await nodeReadFile(join(__dirname, '..', 'index.d.cts'), 'utf8'))
  }
})

test('should be able to recursively hidden lifetime', async (t) => {
  await t.notThrowsAsync(async () => {
    await esmResolve(() => Promise.resolve(undefined))
  })
})

test.skipIf(noTokioAsync)(
  'should be able to correct lifetime of spawn_future_lifetime',
  async (t) => {
    const result = await spawnFutureLifetime(1)
    t.is(result, '1')
    const result2 = await promiseRawReturnClassInstance()
    t.true(result2 instanceof ClassReturnInPromise)
  },
)

test('extends javascript error', (t) => {
  class CustomError extends Error {}

  try {
    extendsJavascriptError(CustomError)
  } catch (e: any) {
    t.true(e instanceof CustomError)
    t.is(e.message, 'Error message in Rust')
    t.is(e.name, 'RustError')
    t.true(typeof e.nativeStackTrace === 'string')
  }
})

test('module exports', (t) => {
  t.is(nativeAddon.NAPI_RS_SYMBOL, Symbol.for('NAPI_RS_SYMBOL'))
})

test('shorter scope', (t) => {
  const result = shorterScope(['hello', { foo: 'bar' }, 'world', true])
  t.deepEqual(result, [5, 1, 5, 0])
})

test('escapable handle scope', (t) => {
  function makeIterFunction() {
    let i = 0
    return () => {
      if (i >= 10_000) {
        return null
      }
      i++
      return Math.random().toString().repeat(100)
    }
  }
  t.notThrows(() => {
    shorterEscapableScope(makeIterFunction())
  })
})

test('complex class with multiple methods - issue #2722', (t) => {
  // Test creating instance of re-exported class with constructor (Either<String, ClassInstance<ComplexClass>>)
  t.notThrows(() => {
    const complex = new ComplexClass('test_value', 42)

    // Test that constructor worked
    t.is(complex.value, 'test_value')
    t.is(complex.number, 42)

    // Test all methods work
    t.is(complex.methodOne(), 'method_one: test_value')
    t.is(complex.methodTwo(), 84)
    t.is(complex.methodThree(), 'method_three: test_value - 42')
    t.is(complex.methodFour(), true)
    t.is(complex.methodFive(), 'TEST_VALUE')
  })

  // Test with Either::B variant (ClassInstance instead of string)
  t.notThrows(() => {
    const original = new ComplexClass('original', 100)
    const complex2 = new ComplexClass(original, -10)
    t.is(complex2.value, 'cloned:original') // Should clone the value
    t.is(complex2.methodFour(), false)
  })

  // Test that we can create multiple instances (stress test with Either)
  t.notThrows(() => {
    const baseInstance = new ComplexClass('base', 999)
    for (let i = 0; i < 10; i++) {
      // Alternate between string and ClassInstance for Either parameter
      const instance =
        i % 2 === 0
          ? new ComplexClass(`test${i}`, i)
          : new ComplexClass(baseInstance, i)

      const expectedValue = i % 2 === 0 ? `test${i}` : 'cloned:base'
      t.is(instance.value, expectedValue)
      t.is(instance.number, i)
    }
  })
})

test('instanceof for objects returned from getters - issue #2746', (t) => {
  const list = new ThingList()
  const thing = list.thing
  t.true(thing instanceof Thing, 'thing should be an instance of Thing')
})

test('callback in spawn async task', async (t) => {
  const { resolve, promise } = Promise.withResolvers()
  callbackInSpawn((obj) => {
    resolve(obj)
  })
  const obj = await promise
  t.deepEqual(obj, { foo: 'bar' })
})

test('return if invalid params', (t) => {
  t.notThrows(() => {
    // @ts-expect-error
    arrayParams(['1', '2'])
    arrayParams([
      // @ts-expect-error
      { foo: 'bar' },
      // @ts-expect-error
      Symbol.for('foo'),
    ])
  })
})

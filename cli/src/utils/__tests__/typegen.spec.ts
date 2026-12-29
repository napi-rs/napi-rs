import { mkdtemp, rm, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'path'
import { fileURLToPath } from 'url'

import test from 'ava'
import ts from 'typescript'

import {
  correctStringIdent,
  processTypeDef,
  processTypeDefs,
} from '../typegen.js'

async function processInlineTypeDef(
  lines: Array<Record<string, unknown>>,
  constEnum = true,
  runtimeStringEnum = false,
  reservedDeclarationText = '',
) {
  const dir = await mkdtemp(join(tmpdir(), 'napi-typegen-'))
  const file = join(dir, 'defs')
  await writeFile(
    file,
    lines.map((line) => JSON.stringify(line)).join('\n') + '\n',
  )
  try {
    return reservedDeclarationText
      ? await processTypeDefs(
          [file],
          constEnum,
          runtimeStringEnum,
          reservedDeclarationText,
        )
      : await processTypeDef(file, constEnum, runtimeStringEnum)
  } finally {
    await rm(dir, { recursive: true, force: true })
  }
}

/**
 * Every error `tsc --strict` reports in `dts`, checked with the real lib files,
 * and in `usage`, a module importing it, if given.
 */
async function typeCheck(dts: string, usage?: string): Promise<string[]> {
  const dir = await mkdtemp(join(tmpdir(), 'napi-typegen-'))
  try {
    const files = [join(dir, 'index.d.ts')]
    await writeFile(files[0]!, dts)
    if (usage !== undefined) {
      files.push(join(dir, 'usage.ts'))
      await writeFile(files[1]!, usage)
    }
    const program = ts.createProgram(files, {
      noEmit: true,
      strict: true,
      target: ts.ScriptTarget.ESNext,
      types: [],
    })
    return ts
      .getPreEmitDiagnostics(program)
      .map(
        ({ code, messageText }) =>
          `TS${code}: ${ts.flattenDiagnosticMessageText(messageText, '\n')}`,
      )
  } finally {
    await rm(dir, { recursive: true, force: true })
  }
}

test('should ident string correctly', (t) => {
  const input = `
  /**
   * should keep
   * class A {
   * foo = () => {}
   *   bar = () => {}
   * }
   */
  class A {
    foo() {
      a = b
    }

  bar = () => {

  }
      boz = 1
    }

  namespace B {
      namespace C {
  type D = A
      }
  }
`
  t.snapshot(correctStringIdent(input, 0), 'original ident is 0')
  t.snapshot(correctStringIdent(input, 2), 'original ident is 2')
})

test('should process type def correctly', async (t) => {
  const { dts } = await processTypeDef(
    join(
      fileURLToPath(import.meta.url),
      '../',
      '__fixtures__',
      'napi_type_def',
    ),
    true,
  )

  t.snapshot(dts)
})

test('should process type def with noConstEnum correctly', async (t) => {
  const { dts } = await processTypeDef(
    join(
      fileURLToPath(import.meta.url),
      '../',
      '__fixtures__',
      'napi_type_def',
    ),
    false,
  )

  t.snapshot(dts)
})

// The next two tests use a minimal fixture (one numeric + one string
// enum) to keep snapshots small and focused on the flag's behavior.
const flagFixture = join(
  fileURLToPath(import.meta.url),
  '../',
  '__fixtures__',
  'runtime_string_enum_flag',
)

test('should process type def with noConstEnum and runtimeStringEnum correctly', async (t) => {
  const { dts } = await processTypeDef(flagFixture, false, true)

  t.snapshot(dts)
})

test('runtimeStringEnum is a no-op when constEnum is set', async (t) => {
  const { dts } = await processTypeDef(flagFixture, true, true)

  t.snapshot(dts)
})

test('simple type aliases stay on one line', async (t) => {
  const { dts } = await processInlineTypeDef([
    { kind: 'type', name: 'CustomU32', def: 'number' },
  ])
  t.true(dts.includes('export type CustomU32 = number'))
  t.false(/export type CustomU32 =\s*\n/.test(dts))
})

test('empty classes do not contain a blank body', async (t) => {
  const { dts } = await processInlineTypeDef([
    { kind: 'struct', name: 'Blake2BKey', def: '' },
  ])
  t.true(dts.includes('export declare class Blake2BKey {}'))
  t.false(dts.includes('class Blake2BKey {\n\n}'))
})

test('nested namespaces export their root object once', async (t) => {
  const { dts, exports } = await processInlineTypeDef([
    { kind: 'fn', name: 'a', def: 'function a(): void', js_mod: 'outer' },
    { kind: 'fn', name: 'b', def: 'function b(): void', js_mod: 'outer.b' },
    { kind: 'fn', name: 'c', def: 'function c(): void', js_mod: 'only.c' },
    { kind: 'fn', name: 'd', def: 'function d(): void', js_mod: 'only.d' },
  ])
  t.true(dts.includes('export declare namespace outer.b {'))
  t.true(dts.includes('export declare namespace only.d {'))
  t.deepEqual(exports, ['only', 'outer'])
})

test('an export and a namespace of the same name are exported once', async (t) => {
  const { dts, exports } = await processInlineTypeDef([
    { kind: 'fn', name: 'Deep', def: 'function Deep(): void' },
    { kind: 'fn', name: 'x', def: 'function x(): void', js_mod: 'Deep.left' },
    { kind: 'fn', name: 'y', def: 'function y(): void', js_mod: 'Deep' },
  ])
  t.true(dts.includes('export declare function Deep(): void'))
  t.true(dts.includes('export declare namespace Deep.left {'))
  t.deepEqual(exports, ['Deep'])
})

test('`globalThis` is reserved as a namespace root', async (t) => {
  await t.throwsAsync(
    processInlineTypeDef([
      {
        kind: 'fn',
        name: 'f',
        def: 'function f(): void',
        js_mod: 'globalThis.foo',
      },
    ]),
    { message: /`globalThis` is reserved/ },
  )
})

test('empty namespace segments and `__proto__` are rejected', async (t) => {
  for (const [jsMod, message] of [
    ['', /`` is empty or has an empty segment/],
    ['a..b', /`a\.\.b` is empty or has an empty segment/],
    ['a.', /`a\.` is empty or has an empty segment/],
    ['__proto__', /must not use `__proto__`/],
    ['a.__proto__', /must not use `__proto__`/],
  ] as const) {
    await t.throwsAsync(
      processInlineTypeDef([
        { kind: 'fn', name: 'f', def: 'function f(): void', js_mod: jsMod },
      ]),
      { message },
      jsMod,
    )
  }
})

test('a shadowed reference from a namespace goes through a root alias', async (t) => {
  const { dts } = await processInlineTypeDef([
    { kind: 'interface', name: 'BObj', def: 'y: number', js_mod: 'b' },
    { kind: 'interface', name: 'AbObj', def: 'z: number', js_mod: 'a.b' },
    { kind: 'interface', name: 'Shared', def: 'top: number' },
    { kind: 'interface', name: 'Shared', def: 'inner: string', js_mod: 'a' },
    {
      kind: 'fn',
      name: 'f',
      // Inside `namespace a.b`, `b` is `a.b`.
      def: 'function f(o: b.BObj): Array<b.BObj>',
      js_mod: 'a.b',
      root_refs: ['b.BObj'],
    },
    {
      kind: 'fn',
      name: 'g',
      // Inside `namespace a`, `Shared` is `a.Shared`.
      def: 'function g(s: Shared, own: a.Shared): Shared',
      js_mod: 'a',
      root_refs: ['Shared', 'a.Shared'],
    },
    {
      kind: 'fn',
      name: 'h',
      // Hand-written `ts_type` text is not recorded and stays as written.
      def: 'function h(o: b.AbObj): void',
      js_mod: 'a.b',
    },
  ])
  t.true(
    dts.includes(
      'export function f(o: __NapiRsRoot_b.BObj): Array<__NapiRsRoot_b.BObj>',
    ),
  )
  t.true(
    dts.includes(
      'export function g(s: __NapiRsRoot_Shared, own: a.Shared): __NapiRsRoot_Shared',
    ),
  )
  t.true(dts.includes('export function h(o: b.AbObj): void'))
  t.true(
    dts.endsWith(
      '\n\nimport __NapiRsRoot_b = b\ntype __NapiRsRoot_Shared = Shared\n',
    ),
  )
})

test('a root reference nothing shadows is left as written', async (t) => {
  const { dts } = await processInlineTypeDef([
    { kind: 'interface', name: 'BObj', def: 'y: number', js_mod: 'b' },
    {
      kind: 'fn',
      name: 'f',
      def: 'function f(o: b.BObj): void',
      js_mod: 'a',
      root_refs: ['b.BObj'],
    },
  ])
  t.true(dts.includes('export function f(o: b.BObj): void'))
  t.false(dts.includes('__NapiRsRoot'))
})

test('a root alias does not take a name the declarations use', async (t) => {
  const { dts } = await processInlineTypeDef([
    { kind: 'interface', name: '__NapiRsRoot_b', def: 'x: number' },
    { kind: 'interface', name: 'BObj', def: 'y: number', js_mod: 'b' },
    { kind: 'interface', name: 'AbObj', def: 'z: number', js_mod: 'a.b' },
    {
      kind: 'fn',
      name: 'f',
      def: 'function f(o: b.BObj): void',
      js_mod: 'a.b',
      root_refs: ['b.BObj'],
    },
  ])
  t.true(dts.includes('export function f(o: __NapiRsRoot_b_1.BObj): void'))
  t.true(dts.endsWith('\n\nimport __NapiRsRoot_b_1 = b\n'))
})

test('a type declared after its use is written by its JS path', async (t) => {
  const { dts } = await processInlineTypeDef([
    {
      kind: 'fn',
      name: 'f',
      // napi-derive writes the Rust name of a type it has not seen yet.
      def: 'function f(o: MyType, r: Renamed, c: Later): MyType | null',
      unresolved_refs: ['MyType', 'Renamed', 'Later'],
    },
    {
      kind: 'fn',
      name: 'g',
      def: 'function g(o: MyType): void',
      js_mod: 'b',
      unresolved_refs: ['MyType'],
    },
    {
      kind: 'interface',
      name: 'MyType',
      original_name: 'MyType',
      def: 'x: number',
      js_mod: 'a',
    },
    {
      kind: 'interface',
      name: 'JsRenamed',
      original_name: 'Renamed',
      def: 'r: number',
    },
    { kind: 'struct', name: 'Later', original_name: 'Later', def: '' },
  ])
  t.true(
    dts.includes(
      'export declare function f(o: a.MyType, r: JsRenamed, c: Later): a.MyType | null',
    ),
  )
  t.true(dts.includes('export function g(o: a.MyType): void'))
})

test('a Rust name shared by two types is left as written', async (t) => {
  const { dts } = await processInlineTypeDef([
    {
      kind: 'fn',
      name: 'f',
      def: 'function f(o: Options): void',
      unresolved_refs: ['Options'],
    },
    {
      kind: 'interface',
      name: 'Options',
      original_name: 'Options',
      def: 'x: number',
      js_mod: 'a',
    },
    {
      kind: 'interface',
      name: 'Options',
      original_name: 'Options',
      def: 'y: number',
      js_mod: 'b',
    },
  ])
  t.true(dts.includes('export declare function f(o: Options): void'))
})

test('hand-written text in another declaration is not taken for a recorded reference', async (t) => {
  const { dts } = await processInlineTypeDef([
    {
      kind: 'interface',
      name: 'Cfg',
      original_name: 'Cfg',
      def: 'top: number',
    },
    {
      kind: 'interface',
      name: 'Cfg',
      original_name: 'ACfg',
      def: 'inner: string',
      js_mod: 'a',
    },
    {
      kind: 'fn',
      name: 'useTop',
      def: 'function useTop(c: Cfg): number',
      js_mod: 'a',
      root_refs: ['Cfg'],
    },
    {
      kind: 'fn',
      name: 'handWritten',
      // `ts_args_type = "c: Cfg"`, meaning `a.Cfg`.
      def: 'function handWritten(c: Cfg): number',
      js_mod: 'a',
    },
    { kind: 'struct', name: 'Client', def: '', js_mod: 'a' },
    {
      kind: 'impl',
      name: 'Client',
      def: 'take(c: Cfg): void',
      js_mod: 'a',
      root_refs: ['Cfg'],
    },
  ])
  t.true(dts.includes('export function useTop(c: __NapiRsRoot_Cfg): number'))
  t.true(dts.includes('export function handWritten(c: Cfg): number'))
  // An `impl` block's references belong to its class.
  t.true(dts.includes('take(c: __NapiRsRoot_Cfg): void'))
})

test('a recorded reference spelled like hand-written text of its declaration is left as written', async (t) => {
  // napi-rs/napi-rs#3476 review: `#[napi(ts_arg_type = "Input")]` inside
  // `namespace api` means `api.Input`, even when a neighbouring method of the
  // class refers to the top-level `Input`.
  const { dts } = await processInlineTypeDef([
    { kind: 'type', name: 'Input', original_name: 'Input', def: 'string' },
    { kind: 'type', name: 'Other', original_name: 'Other', def: 'string' },
    {
      kind: 'enum',
      name: 'Input',
      original_name: 'ApiInput',
      def: 'A = 0',
      js_mod: 'api',
    },
    {
      kind: 'enum',
      name: 'Other',
      original_name: 'ApiOther',
      def: 'C = 0',
      js_mod: 'api',
    },
    {
      kind: 'struct',
      name: 'Holder',
      original_name: 'Holder',
      // A field's `ts_type = "Input"`.
      def: 'hand: Input',
      js_mod: 'api',
      ts_override_names: ['Input'],
    },
    {
      kind: 'impl',
      name: 'Holder',
      def: 'take(x: Input): void\nother(y: Other): void',
      js_mod: 'api',
      root_refs: ['Input', 'Other'],
    },
    {
      kind: 'fn',
      name: 'handWritten',
      def: 'function handWritten(x: Input, y: Other): void',
      js_mod: 'api',
      root_refs: ['Other'],
      ts_override_names: ['x', 'Input'],
    },
  ])
  t.true(dts.includes('    hand: Input\n    take(x: Input): void\n'))
  t.true(dts.includes('    other(y: __NapiRsRoot_Other): void\n'))
  t.true(
    dts.includes(
      'export function handWritten(x: Input, y: __NapiRsRoot_Other): void',
    ),
  )
  t.false(dts.includes('__NapiRsRoot_Input'))
})

test("a later type's Rust name that already resolves to another type is left as written", async (t) => {
  // Known limit: inside `namespace api`, napi-derive's `Config` (the later
  // `settings::Config`, exported as `settings.PublicConfig`) resolves to
  // `api.Config`. The CLI cannot tell it from a Rust alias
  // (`type Config = ApiConfig`) napi-derive cannot see, so it is left as
  // written, like any later type's Rust name that resolves where it is used.
  const header = 'export interface Manual { m: number }\n'
  const { dts } = await processInlineTypeDef(
    [
      {
        kind: 'interface',
        name: 'Config',
        original_name: 'ApiConfig',
        def: 'label: string',
        js_mod: 'api',
      },
      {
        kind: 'interface',
        name: 'Mine',
        original_name: 'Mine',
        def: 'mine: string',
        js_mod: 'api',
      },
      {
        kind: 'fn',
        name: 'forward',
        def: 'function forward(c: Config, m: Mine, h: Manual, l: Later): Config',
        js_mod: 'api',
        unresolved_refs: ['Config', 'Mine', 'Manual', 'Later'],
      },
      {
        kind: 'interface',
        name: 'PublicConfig',
        original_name: 'Config',
        def: 'id: number',
        js_mod: 'settings',
      },
      {
        kind: 'interface',
        name: 'Manual',
        original_name: 'Manual',
        def: 'generated: number',
        js_mod: 'settings',
      },
      {
        kind: 'struct',
        name: 'PublicLater',
        original_name: 'Later',
        def: '',
      },
    ],
    true,
    false,
    header,
  )
  // `Config` is `api.Config`, `Mine` already is the type, `Manual` is the
  // header's and `Later` the alias a renamed class gets.
  t.true(
    dts.includes(
      'export function forward(c: Config, m: Mine, h: Manual, l: Later): Config',
    ),
  )
  t.false(dts.includes('settings.PublicConfig'))
  t.false(dts.includes('__NapiRsRoot'))
})

test("hand-written text spelling a later type's Rust name is left as written even where it resolves nowhere", async (t) => {
  // napi-rs/napi-rs#3735 review: `#[napi(ts_args_type = "req: Request")]` may
  // mean a type this checker cannot see (DOM `Request` under `noLib`), so the
  // whole declaration keeps that spelling, as before cross-namespace fixes.
  const { dts } = await processInlineTypeDef([
    {
      kind: 'fn',
      name: 'handle',
      def: 'function handle(req: Request): Request',
      js_mod: 'api',
      unresolved_refs: ['Request'],
      ts_override_names: ['req', 'Request'],
    },
    {
      kind: 'interface',
      name: 'Request',
      original_name: 'Request',
      def: 'x: number',
      js_mod: 'models',
    },
  ])
  t.true(
    dts.includes(
      'export declare namespace api {\n  export function handle(req: Request): Request\n',
    ),
  )
  t.false(dts.includes('models.Request): '))
})

test('a root alias is not made when a type parameter has the name of its target', async (t) => {
  // `#[napi] type Wrap<Wrap> = ...`: a copied `<Wrap>` would hide the target.
  const { dts } = await processInlineTypeDef([
    {
      kind: 'type',
      name: 'Wrap<Wrap>',
      original_name: 'Wrap',
      def: '[Wrap]',
    },
    {
      kind: 'interface',
      name: 'Wrap',
      original_name: 'SWrap',
      def: 'v: number',
      js_mod: 's',
    },
    {
      kind: 'fn',
      name: 'useWrap',
      def: 'function useWrap(v: Wrap<number>): number',
      js_mod: 's',
      root_refs: ['Wrap'],
    },
  ])
  t.true(dts.includes('export function useWrap(v: Wrap<number>): number'))
  t.false(dts.includes('__NapiRsRoot_Wrap'))
})

test("hand-written text spelling a later top-level type's Rust name that resolves where it is used is left as written", async (t) => {
  // `#[napi(ts_args_type = "x: Input")]` inside `namespace api` means
  // `api.Input`, even when the inferred return type is the later top-level
  // `Input`: the two spellings cannot be told apart, so the text wins.
  const { dts } = await processInlineTypeDef([
    {
      kind: 'enum',
      name: 'Input',
      original_name: 'ApiInput',
      def: 'A = 0',
      js_mod: 'api',
    },
    {
      kind: 'fn',
      name: 'take',
      def: 'function take(x: Input, y: Input): void',
      js_mod: 'api',
      unresolved_refs: ['Input'],
      ts_override_names: ['Input'],
    },
    {
      kind: 'interface',
      name: 'Input',
      original_name: 'Input',
      def: 'v: string',
    },
  ])
  t.true(dts.includes('  export function take(x: Input, y: Input): void\n'))
  t.false(dts.includes('__NapiRsRoot_Input'))
})

test('a top-level type declared after its use from a namespace that shadows it goes through a root alias', async (t) => {
  const { dts } = await processInlineTypeDef([
    {
      kind: 'interface',
      name: 'Late',
      original_name: 'ALate',
      def: 'inner: string',
      js_mod: 'a',
    },
    {
      kind: 'fn',
      name: 'useLate',
      def: 'function useLate(l: Late): number',
      js_mod: 'a',
      unresolved_refs: ['Late'],
    },
    {
      kind: 'interface',
      name: 'Late',
      original_name: 'Late',
      def: 'top: number',
    },
  ])
  t.true(dts.includes('export function useLate(l: __NapiRsRoot_Late): number'))
  t.true(dts.endsWith('\n\ntype __NapiRsRoot_Late = Late\n'))
})

test('a reference to a type whose Rust name two types share is left as written', async (t) => {
  // napi-derive keys types by Rust name, so it may have named the wrong one.
  const { dts } = await processInlineTypeDef([
    {
      kind: 'interface',
      name: 'Shared',
      original_name: 'Shared',
      def: 'inner: string',
      js_mod: 'a',
    },
    {
      kind: 'interface',
      name: 'Shared',
      original_name: 'Shared',
      def: 'top: number',
    },
    {
      kind: 'fn',
      name: 'g',
      def: 'function g(s: Shared): string',
      js_mod: 'a',
      root_refs: ['Shared'],
    },
  ])
  t.true(dts.includes('export function g(s: Shared): string'))
  t.false(dts.includes('__NapiRsRoot'))
})

test('generic types keep their type parameters when references are fixed', async (t) => {
  const { dts } = await processInlineTypeDef([
    {
      kind: 'fn',
      name: 'usePair',
      def: 'function usePair(v: Pair<number>, b: Buffer): number',
      def_with_type_import_markers:
        'function usePair(v: Pair<number>, b: __NAPI_RS_TYPE_IMPORT_BUFFER__): number',
      type_imports: [
        {
          marker: '__NAPI_RS_TYPE_IMPORT_BUFFER__',
          name: 'Buffer',
          module: 'buffer',
        },
      ],
      js_mod: 'y',
      unresolved_refs: ['Pair'],
    },
    {
      kind: 'type',
      name: 'Pair<T>',
      original_name: 'Pair',
      def: 'T | undefined | null',
      js_mod: 'x',
    },
    {
      kind: 'type',
      name: 'Wrap<T = void>',
      original_name: 'Wrap',
      def: 'T | undefined | null',
    },
    {
      kind: 'interface',
      name: 'Wrap',
      original_name: 'SWrap',
      def: 'v: number',
      js_mod: 's',
    },
    {
      kind: 'fn',
      name: 'useWrap',
      def: 'function useWrap(v: Wrap<number>): number',
      js_mod: 's',
      root_refs: ['Wrap'],
    },
  ])
  t.true(
    dts.includes(
      'export function usePair(v: x.Pair<number>, b: Buffer): number',
    ),
  )
  t.true(
    dts.includes(
      'export function useWrap(v: __NapiRsRoot_Wrap<number>): number',
    ),
  )
  t.true(dts.endsWith('\n\ntype __NapiRsRoot_Wrap<T = void> = Wrap<T>\n'))
})

test("a root alias's type parameter defaults are rewritten like the type's own", async (t) => {
  // CodeRabbit on napi-rs/napi-rs#3735: the alias copied `T = LateCfg` as
  // written, while the type itself got `T = models.LateCfg`.
  const { dts } = await processInlineTypeDef([
    {
      kind: 'type',
      name: 'Wrap<T = LateCfg>',
      original_name: 'Wrap',
      def: '[T, LateCfg]',
      unresolved_refs: ['LateCfg'],
    },
    {
      kind: 'interface',
      name: 'Wrap',
      original_name: 'ApiWrap',
      def: 'a: number',
      js_mod: 'api',
    },
    {
      kind: 'fn',
      name: 'take',
      def: 'function take(x: Wrap<number>): number',
      js_mod: 'api',
      root_refs: ['Wrap'],
    },
    {
      kind: 'interface',
      name: 'LateCfg',
      original_name: 'LateCfg',
      def: 'id: number',
      js_mod: 'models',
    },
  ])
  t.true(
    dts.includes(
      'export type Wrap<T = models.LateCfg> = [T, models.LateCfg]\n',
    ),
  )
  t.true(
    dts.includes('export function take(x: __NapiRsRoot_Wrap<number>): number'),
  )
  t.true(
    dts.endsWith('\n\ntype __NapiRsRoot_Wrap<T = models.LateCfg> = Wrap<T>\n'),
  )
})

test('a name the dts header declares counts as resolved', async (t) => {
  const header = 'export interface Config { manual: number }\n'
  const lines = [
    {
      kind: 'fn',
      name: 'loadManual',
      def: 'function loadManual(c: Config): number',
      unresolved_refs: ['Config'],
    },
    {
      kind: 'interface',
      name: 'Config',
      original_name: 'Config',
      def: 'napiOnly: string',
      js_mod: 'x',
    },
  ]
  const withHeader = await processInlineTypeDef(lines, true, false, header)
  t.true(
    withHeader.dts.includes(
      'export declare function loadManual(c: Config): number',
    ),
  )
  const withoutHeader = await processInlineTypeDef(lines)
  t.true(
    withoutHeader.dts.includes(
      'export declare function loadManual(c: x.Config): number',
    ),
  )
})

test('well-known symbol members are not taken as the async iterator helper', async (t) => {
  // `#[napi(well_known_symbol = "asyncIterator")]` emits a `globalThis` key,
  // which the `#[napi(async_iterator)]` rewrite must leave alone.
  const member =
    '[globalThis.Symbol.asyncIterator](): AsyncGenerator<number, void, undefined>'
  const { dts } = await processInlineTypeDef([
    { kind: 'struct', name: 'Stream', def: '' },
    { kind: 'impl', name: 'Stream', def: ` ${member}` },
  ])
  t.true(dts.includes(member))
  t.false(dts.includes('__NapiRsAsyncGenerator'))
})

test('no-const-enum string enums emit a spaced union', async (t) => {
  const { dts } = await processTypeDef(flagFixture, false, false)
  t.true(dts.includes("export type Status = 'Active' | 'Inactive'"))
  t.false(dts.includes("'Active'|"))
})

test('no-const-enum string enums keep commas inside variant docs', async (t) => {
  const { dts } = await processInlineTypeDef(
    [
      {
        kind: 'string_enum',
        name: 'Status',
        def: "/** First, documented variant */\n Active = 'Active',\n Inactive = 'Inactive'",
      },
    ],
    false,
    false,
  )
  t.true(dts.includes("export type Status = 'Active' | 'Inactive'"))
  t.false(dts.includes('/** First |'))
})

test('no-const-enum string enums keep Unicode variant names', async (t) => {
  const { dts } = await processInlineTypeDef(
    [
      {
        kind: 'string_enum',
        name: 'Status',
        def: "成功 = '成功',\n Failed = 'Failed'",
      },
    ],
    false,
    false,
  )
  t.true(dts.includes("export type Status = '成功' | 'Failed'"))
})

test('no-const-enum string enums keep quoted JS property names', async (t) => {
  const { dts } = await processInlineTypeDef(
    [
      {
        kind: 'string_enum',
        name: 'Header',
        def: "'content-type' = 'content-type',\n Plain = 'plain'",
      },
    ],
    false,
    false,
  )
  t.true(dts.includes("export type Header = 'content-type' | 'plain'"))
})

test('no-const-enum string enums keep commas and escapes inside values', async (t) => {
  const { dts } = await processInlineTypeDef(
    [
      {
        kind: 'string_enum',
        name: 'Label',
        def: "Csv = 'a,b',\n Quoted = 'say \\'hi\\'',\n Count = 2",
      },
    ],
    false,
    false,
  )
  t.true(dts.includes("export type Label = 'a,b' | 'say \\'hi\\'' | 2"))
})

test('correctStringIdent keeps nested object-type fields indented', (t) => {
  const input = `export declare function bufferComplexOverride(value: {
  Buffer(): "line"
mapped: { [Buffer in keyof T]: T[Buffer] }
external: Buffer
}): void`
  const formatted = correctStringIdent(input, 0)
  t.true(formatted.includes('  mapped: { [Buffer in keyof T]: T[Buffer] }'))
  t.true(formatted.includes('  external: Buffer'))
  t.false(formatted.includes('\nmapped:'))
})

test('processTypeDefs returns empty string for 0-byte marker files', async (t) => {
  const dir = await mkdtemp(join(tmpdir(), 'napi-typegen-'))
  const fileA = join(dir, 'crate_a')
  const fileB = join(dir, 'crate_b')
  await Promise.all([writeFile(fileA, ''), writeFile(fileB, '   \r\n\t\n')])
  try {
    const result = await processTypeDefs([fileA, fileB], true)
    t.is(result.dts, '')
    t.deepEqual(result.exports, [])
  } finally {
    await rm(dir, { recursive: true, force: true })
  }
})

test('processTypeDefs filters empty file groups without stray blank lines', async (t) => {
  const dir = await mkdtemp(join(tmpdir(), 'napi-typegen-'))
  const empty1 = join(dir, 'a_empty')
  const real1 = join(dir, 'b_real')
  const empty2 = join(dir, 'c_empty')
  const real2 = join(dir, 'd_real')
  await Promise.all([
    writeFile(empty1, ''),
    writeFile(
      real1,
      `${JSON.stringify({ kind: 'fn', name: 'alpha', def: 'function alpha(): void' })}\r\n\r\n   \t\r\n`,
    ),
    writeFile(empty2, ''),
    writeFile(
      real2,
      `${JSON.stringify({ kind: 'fn', name: 'beta', def: 'function beta(): void' })}\n`,
    ),
  ])
  try {
    const result = await processTypeDefs([empty1, real1, empty2, real2], true)
    t.is(
      result.dts,
      'export declare function alpha(): void\n\nexport declare function beta(): void\n',
    )
    t.deepEqual(result.exports, ['alpha', 'beta'])
  } finally {
    await rm(dir, { recursive: true, force: true })
  }
})

test('readIntermediateTypeFile reports file and 1-based line number on corrupt or invalid JSONL', async (t) => {
  const dir = await mkdtemp(join(tmpdir(), 'napi-typegen-'))
  const corruptFile = join(dir, 'corrupt')
  const invalidShapeFile = join(dir, 'invalid-shape')
  await Promise.all([
    writeFile(
      corruptFile,
      [
        JSON.stringify({ kind: 'fn', name: 'ok', def: 'function ok(): void' }),
        '   ',
        '{not valid json',
      ].join('\r\n'),
    ),
    writeFile(
      invalidShapeFile,
      ['', JSON.stringify({ kind: 'fn', name: 'missingDef' })].join('\n'),
    ),
  ])
  try {
    const parseErr = await t.throwsAsync(() =>
      processTypeDef(corruptFile, true),
    )
    t.regex(
      parseErr!.message,
      new RegExp(`Failed to parse intermediate type definition at .*corrupt:3`),
    )
    t.truthy(parseErr!.cause)

    const shapeErr = await t.throwsAsync(() =>
      processTypeDef(invalidShapeFile, true),
    )
    t.regex(
      shapeErr!.message,
      /Invalid intermediate type definition at .*invalid-shape:2/,
    )
  } finally {
    await rm(dir, { recursive: true, force: true })
  }
})

test('extends emits an instance-only interface, whatever the fragment order', async (t) => {
  const { dts } = await processInlineTypeDef([
    {
      kind: 'struct',
      name: 'Child',
      original_name: 'Child',
      def: 'extra: number',
      instance_parent: 'Root',
    },
    {
      kind: 'struct',
      name: 'Base',
      original_name: 'Root',
      def: 'value: number',
    },
    {
      kind: 'impl',
      name: 'Base',
      def: 'exact(): number\nshared(): number',
      exact_methods: ['exact'],
    },
  ])
  t.true(
    dts.includes(
      'export interface Child extends globalThis.Omit<Base, "exact"> {}',
    ),
  )
  t.false(/class Child extends/.test(dts))
})

test('extends prefers a parent in the same namespace', async (t) => {
  const { dts } = await processInlineTypeDef([
    { kind: 'struct', name: 'Base', original_name: 'Base', def: '' },
    {
      kind: 'struct',
      name: 'Base',
      original_name: 'Base',
      def: '',
      js_mod: 'ns',
    },
    {
      kind: 'struct',
      name: 'Child',
      original_name: 'Child',
      def: '',
      js_mod: 'ns',
      instance_parent: 'Base',
    },
  ])
  t.true(dts.includes('export interface Child extends ns.Base {}'))
})

test('extends rejects an ambiguous parent', async (t) => {
  await t.throwsAsync(
    processInlineTypeDef([
      {
        kind: 'struct',
        name: 'Base',
        original_name: 'Base',
        def: '',
        js_mod: 'a',
      },
      {
        kind: 'struct',
        name: 'Base',
        original_name: 'Base',
        def: '',
        js_mod: 'b',
      },
      {
        kind: 'struct',
        name: 'Child',
        original_name: 'Child',
        def: '',
        instance_parent: 'Base',
      },
    ]),
    { message: /ambiguous #\[napi\(extends\)\] parent Base for Child/ },
  )
})

test('extends resolves a parent from another crate’s type-def file', async (t) => {
  const dir = await mkdtemp(join(tmpdir(), 'napi-typegen-'))
  const parentFile = join(dir, 'parent-crate')
  const childFile = join(dir, 'child-crate')
  await writeFile(
    parentFile,
    JSON.stringify({
      kind: 'struct',
      name: 'Base',
      original_name: 'Base',
      def: '',
    }) + '\n',
  )
  await writeFile(
    childFile,
    JSON.stringify({
      kind: 'struct',
      name: 'Child',
      original_name: 'Child',
      def: '',
      instance_parent: 'Base',
    }) + '\n',
  )
  try {
    // Child first: resolution must not depend on file order.
    const { dts } = await processTypeDefs([childFile, parentFile], true)
    t.true(dts.includes('export interface Child extends Base {}'))
  } finally {
    await rm(dir, { recursive: true, force: true })
  }
})

test('extends resolves dotted namespaces, preferring the child’s own', async (t) => {
  const base = { kind: 'struct', name: 'Base', original_name: 'Base', def: '' }
  const { dts } = await processInlineTypeDef([
    { ...base, js_mod: 'a' },
    { ...base, js_mod: 'a.b' },
    {
      kind: 'struct',
      name: 'Child',
      original_name: 'Child',
      def: '',
      js_mod: 'a.b',
      instance_parent: 'Base',
    },
  ])
  t.true(dts.includes('export interface Child extends a.b.Base {}'))
  t.false(dts.includes('__NapiRsRoot_'))
})

test('extends reaches a parent that a namespace shadows', async (t) => {
  const child = {
    kind: 'struct',
    original_name: 'Child',
    name: 'Child',
    def: '',
  }
  const { dts } = await processInlineTypeDef([
    // Inside `namespace a`, `Base` is `a.Base`, a different class.
    { kind: 'struct', name: 'Base', original_name: 'Root', def: '' },
    {
      kind: 'struct',
      name: 'Base',
      original_name: 'Other',
      def: '',
      js_mod: 'a',
    },
    { ...child, js_mod: 'a', instance_parent: 'Root' },
    // Inside `namespace x.b`, `b.Parent` is `x.b.Parent`.
    {
      kind: 'struct',
      name: 'Parent',
      original_name: 'Parent',
      def: '',
      js_mod: 'b',
    },
    {
      kind: 'impl',
      name: 'Parent',
      def: 'exact(): void',
      js_mod: 'b',
      exact_methods: ['exact'],
    },
    {
      ...child,
      // A method naming the parent too must not rewrite `extends` twice.
      def: 'parent(): b.Parent',
      js_mod: 'x.b',
      instance_parent: 'Parent',
      root_refs: ['b.Parent'],
    },
  ])
  t.true(dts.includes('export interface Child extends __NapiRsRoot_Base {}'))
  t.true(
    dts.includes(
      'export interface Child extends globalThis.Omit<__NapiRsRoot_b.Parent, "exact"> {}',
    ),
  )
  t.true(dts.includes('parent(): __NapiRsRoot_b.Parent'))
  t.true(dts.includes('type __NapiRsRoot_Base = Base'))
  t.true(dts.includes('import __NapiRsRoot_b = b'))
})

/** A `struct` entry and, with `methods`, the `impl` entry that goes with it. */
function classDef(
  name: string,
  def: string,
  { parent, methods }: { parent?: string; methods?: string } = {},
) {
  return [
    {
      kind: 'struct',
      name,
      original_name: name,
      def,
      ...(parent && { instance_parent: parent }),
    },
    ...(methods ? [{ kind: 'impl', name, def: methods }] : []),
  ]
}

test('extends omits a parent property the child overrides', async (t) => {
  const { dts } = await processInlineTypeDef([
    ...classDef('Base', 'value: number\nother: number'),
    ...classDef('Child', 'value: string', { parent: 'Base' }),
  ])
  t.true(
    dts.includes(
      'export interface Child extends globalThis.Omit<Base, "value"> {}',
    ),
  )
  t.deepEqual(await typeCheck(dts), [])
})

test('extends omits parent methods the child overrides', async (t) => {
  const { dts } = await processInlineTypeDef([
    ...classDef('Base', '', {
      methods: [
        'run(): number',
        'get size(): number',
        'set size(value: number)',
        '[globalThis.Symbol.toPrimitive](hint: string): number',
        'static create(): Base',
        'kept(): number',
        'exact(): number',
      ].join('\n'),
    }).map((def) =>
      def.kind === 'impl' ? { ...def, exact_methods: ['exact'] } : def,
    ),
    ...classDef('Child', '', {
      parent: 'Base',
      methods: [
        '/** Not a member: `kept(): string`. */\nrun(suffix: string): string',
        'get size(): string',
        'set size(value: string)',
        '[globalThis.Symbol.toPrimitive](hint: string): string',
        // Statics are not inherited, so this one overrides nothing.
        'static create(): Child',
        'exact(): string',
      ].join('\n'),
    }),
  ])
  t.true(
    dts.includes(
      'export interface Child extends globalThis.Omit<Base, "exact" | "run" | "size" | typeof globalThis.Symbol.toPrimitive> {}',
    ),
  )
  t.deepEqual(await typeCheck(dts), [])
})

test('extends omits a grandparent member the child overrides', async (t) => {
  const { dts } = await processInlineTypeDef([
    // Named so that the child is resolved before its ancestors.
    ...classDef('Root', 'value: number', { methods: 'run(): number' }),
    ...classDef('Middle', 'extra: number', { parent: 'Root' }),
    ...classDef('Child', 'value: string', {
      parent: 'Middle',
      methods: 'run(suffix: string): string',
    }),
    ...classDef('Leaf', 'value: boolean', { parent: 'Child' }),
  ])
  t.true(dts.includes('export interface Middle extends Root {}'))
  t.true(
    dts.includes(
      'export interface Child extends globalThis.Omit<Middle, "run" | "value"> {}',
    ),
  )
  t.true(
    dts.includes(
      'export interface Leaf extends globalThis.Omit<Child, "value"> {}',
    ),
  )
  t.deepEqual(await typeCheck(dts), [])
})

/** `Base` whose `amount` setter is exact-only but whose getter is not. */
const readonlyBase = classDef('Base', '', {
  methods: [
    'get amount(): number',
    'set amount(value: number)',
    'exact(): number',
  ].join('\n'),
}).map((def) =>
  def.kind === 'impl'
    ? {
        ...def,
        exact_methods: ['amount', 'exact'],
        readonly_members: ['amount'],
      }
    : def,
)

test('extends keeps a property readable when only its setter is exact-only', async (t) => {
  const { dts } = await processInlineTypeDef([
    ...readonlyBase,
    ...classDef('Child', '', { parent: 'Base' }),
    ...classDef('Leaf', '', { parent: 'Child' }),
  ])
  t.true(
    dts.includes(
      'export interface Child extends globalThis.Omit<Base, "amount" | "exact">, globalThis.Readonly<globalThis.Pick<Base, "amount">> {}',
    ),
  )
  t.true(dts.includes('export interface Leaf extends Child {}'))
  t.deepEqual(
    await typeCheck(
      dts,
      [
        "import { Base, Child, Leaf } from './index.js'",
        'declare const base: Base',
        'declare const child: Child',
        'declare const leaf: Leaf',
        'base.amount = 1',
        'export const read: number = child.amount + leaf.amount',
        '// @ts-expect-error the setter is exact-only',
        'child.amount = 1',
        '// @ts-expect-error the setter is exact-only',
        'leaf.amount = 1',
        '// @ts-expect-error the method is exact-only',
        'child.exact()',
      ].join('\n'),
    ),
    [],
  )
})

test('extends lets a descendant override a readonly inherited property', async (t) => {
  const { dts } = await processInlineTypeDef([
    ...readonlyBase,
    ...classDef('Child', 'amount: string', { parent: 'Base' }),
    ...classDef('Middle', '', { parent: 'Base' }),
    ...classDef('Leaf', '', {
      parent: 'Middle',
      methods: 'get amount(): boolean\nset amount(value: boolean)',
    }),
  ])
  t.true(
    dts.includes(
      'export interface Child extends globalThis.Omit<Base, "amount" | "exact"> {}',
    ),
  )
  t.true(
    dts.includes(
      'export interface Leaf extends globalThis.Omit<Middle, "amount"> {}',
    ),
  )
  t.deepEqual(await typeCheck(dts), [])
})

test('extends keeps a numeric property readable by its number key', async (t) => {
  const { dts } = await processInlineTypeDef([
    ...classDef('Base', '', {
      methods: 'get 0(): number\nset 0(value: number)\nget 1(): number',
    }).map((def) =>
      def.kind === 'impl'
        ? { ...def, exact_methods: ['0'], readonly_members: ['0'] }
        : def,
    ),
    ...classDef('Child', '', { parent: 'Base' }),
  ])
  t.true(
    dts.includes(
      'export interface Child extends globalThis.Omit<Base, 0>, globalThis.Readonly<globalThis.Pick<Base, 0>> {}',
    ),
  )
  t.deepEqual(
    await typeCheck(
      dts,
      [
        "import { Child } from './index.js'",
        'declare const child: Child',
        'export const read: number = child[0] + child[1]',
        '// @ts-expect-error the setter is exact-only',
        'child[0] = 1',
      ].join('\n'),
    ),
    [],
  )
})

test('extends matches a quoted numeric override with a numeric accessor', async (t) => {
  const { dts } = await processInlineTypeDef([
    ...classDef('Base', '', {
      methods: 'get 0(): number\nset 0(value: number)',
    }).map((def) =>
      def.kind === 'impl'
        ? { ...def, exact_methods: ['0'], readonly_members: ['0'] }
        : def,
    ),
    ...classDef('Child', '"0": string', { parent: 'Base' }),
    ...classDef('Middle', '', { parent: 'Base' }),
    ...classDef('Leaf', '"0": boolean', { parent: 'Middle' }),
  ])
  t.true(
    dts.includes('export interface Child extends globalThis.Omit<Base, 0> {}'),
  )
  t.true(
    dts.includes('export interface Leaf extends globalThis.Omit<Middle, 0> {}'),
  )
  t.deepEqual(await typeCheck(dts), [])
})

test('extends spells a readonly parent from a namespace by its root path', async (t) => {
  const { dts } = await processInlineTypeDef([
    ...readonlyBase.map((def) => ({ ...def, js_mod: 'b' })),
    // Inside `namespace x.b`, `b.Base` is `x.b.Base`.
    {
      kind: 'struct',
      name: 'Base',
      original_name: 'Other',
      def: '',
      js_mod: 'x.b',
    },
    {
      kind: 'struct',
      name: 'Child',
      original_name: 'Child',
      def: '',
      js_mod: 'x.b',
      instance_parent: 'Base',
    },
  ])
  t.true(
    dts.includes(
      'export interface Child extends globalThis.Omit<__NapiRsRoot_b.Base, "amount" | "exact">, globalThis.Readonly<globalThis.Pick<__NapiRsRoot_b.Base, "amount">> {}',
    ),
  )
  t.deepEqual(await typeCheck(dts), [])
})

test('extends omits an exact-only symbol member, not its Rust name', async (t) => {
  const { dts } = await processInlineTypeDef([
    ...classDef('Base', '', {
      methods:
        '[globalThis.Symbol.toPrimitive](hint: string): number\nprimitive(): number',
    }).map((def) =>
      def.kind === 'impl'
        ? { ...def, exact_methods: ['[globalThis.Symbol.toPrimitive]'] }
        : def,
    ),
    ...classDef('Child', '', { parent: 'Base' }),
  ])
  t.true(
    dts.includes(
      'export interface Child extends globalThis.Omit<Base, typeof globalThis.Symbol.toPrimitive> {}',
    ),
  )
  t.deepEqual(await typeCheck(dts), [])
})

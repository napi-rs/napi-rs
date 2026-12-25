/**
 * The `__napiBindingTarget` contract, shared by every generated loader. Keep
 * this module free of imports: all the loader templates import it.
 */

/**
 * Named export every generated loader uses to report which binding artifact
 * actually loaded: `'native'` for a `.node` addon, otherwise the
 * `platformArchABI` of the WebAssembly flavor (`'wasm32-wasi'`,
 * `'wasm32-wasip1'`, `'wasm32-emscripten'`).
 */
export const NAPI_BINDING_TARGET_EXPORT = '__napiBindingTarget'

/**
 * `code` on the error the emitted loader throws when the binding it loaded
 * already owns {@link NAPI_BINDING_TARGET_EXPORT}. Named after the other
 * loader-thrown codes (`ERR_NAPI_WASI_LIFECYCLE_REENTRY`,
 * `ERR_NAPI_WASI_CLEANUP_PENDING`, `ERR_NAPI_ASYNC_RUNTIME_BINDING_MISMATCH`)
 * so a consumer can branch on it instead of on the message.
 */
export const ERR_NAPI_BINDING_TARGET_CONFLICT =
  'ERR_NAPI_BINDING_TARGET_CONFLICT'

/** Name of the runtime helper {@link BINDING_TARGET_STAMP_HELPER} declares. */
export const NAPI_BINDING_TARGET_STAMP_FN = '__napiStampBindingTarget'

/**
 * Reject an export of {@link NAPI_BINDING_TARGET_EXPORT} at build time.
 *
 * `idents` is the type-def export list, so this only sees what napi-rs type
 * generation reports. A name attached imperatively by a
 * `#[napi(module_exports)]` hook emits no type-def entry and is invisible here
 * — the same blind spot `typeDefAvailable` documents for the sibling check.
 * {@link BINDING_TARGET_STAMP_HELPER} is what catches those, at load time.
 *
 * What this check is load-bearing for: a duplicated ident would emit a
 * duplicate `export const` in the ESM loader (a syntax error), and would make
 * the CJS loader overwrite its own reported target. It also keeps the generated
 * `.d.ts` free of a duplicate identifier.
 *
 * All three are consequences of emitting something, so callers must only ask
 * when the build emits it: the loader templates check themselves, and the root
 * `.d.ts` is checked behind `bindingTargetDeclarationPredicate`. A build that
 * writes no loader reserves nothing.
 */
export function assertBindingTargetIdentFree(idents: string[]): void {
  if (idents.indexOf(NAPI_BINDING_TARGET_EXPORT) !== -1) {
    throw new Error(
      `\`${NAPI_BINDING_TARGET_EXPORT}\` is reserved by the generated binding loader. Rename the napi export, e.g. #[napi(js_name = "...")].`,
    )
  }
}

/**
 * Runtime helper emitted into every loader that stamps
 * {@link NAPI_BINDING_TARGET_EXPORT} onto an exports object it does not own.
 * The target is metadata: only a conflicting export fails a load.
 *
 * Five outcomes, in order:
 *
 * | exports object state            | result                                    |
 * | ------------------------------- | ----------------------------------------- |
 * | own property, same value        | no-op, returns `target`                   |
 * | own property, different value   | throw, `ERR_NAPI_BINDING_TARGET_CONFLICT` |
 * | non-extensible, no own property | skip, returns `target`                    |
 * | refuses the definition          | skip, returns `target`                    |
 * | otherwise                       | stamp, returns `target`                   |
 *
 * - The first outcome is required: the root CJS loader aliases the object it
 *   loaded, so a WASI fallback, or a `NAPI_RS_NATIVE_LIBRARY_PATH` that is
 *   itself a generated loader, arrives with the value already on it.
 * - The stamp is `Object.defineProperty` because an assignment walks the
 *   prototype chain of a user-controlled object, where an inherited setter can
 *   throw or absorb the value. Only an exotic object, such as a `Proxy` with a
 *   `defineProperty` trap, can still refuse.
 * - The CommonJS loaders assign the return value,
 *   `module.exports.__napiBindingTarget = __napiStampBindingTarget(...)`.
 *   Node finds the named exports of a CommonJS module with `cjs-module-lexer`,
 *   which matches that literal form only. After a bare call or a
 *   `defineProperty`, `import { __napiBindingTarget }` does not link.
 * - That assignment goes to the loader's own `module.exports`, never to the
 *   stamped object: an addon accessor can return the expected value and still
 *   throw from its setter. The binding then replaces `module.exports`, so
 *   after a skip a CommonJS entry reports `undefined`. The ESM loaders export
 *   a module-level `const` and are unaffected. See `a frozen addon keeps
 *   __napiBindingTarget importable, just undefined` in
 *   `build-binding-target-loader.spec.ts`.
 * - A WASI or Emscripten loader stamps once, after the async runtime host
 *   installation, which hands the object to addon functions that may reshape
 *   it, and inside the `try` that undoes a failed load. The root CommonJS
 *   loader has neither and stamps at top level, before the alias.
 * - Node 12 syntax, valid in sloppy CJS and in strict ESM: every loader that
 *   stamps emits it verbatim. The root ESM loader only exports the value.
 */
export const BINDING_TARGET_STAMP_HELPER = `function ${NAPI_BINDING_TARGET_STAMP_FN}(exportsObject, target) {
  if (
    Object.prototype.hasOwnProperty.call(exportsObject, '${NAPI_BINDING_TARGET_EXPORT}')
  ) {
    if (exportsObject.${NAPI_BINDING_TARGET_EXPORT} === target) {
      // Already ours: the root entry aliases the object it loaded, so a WASI
      // fallback candidate — or a \`NAPI_RS_NATIVE_LIBRARY_PATH\` override that
      // is a generated loader — arrives already stamped with this same value.
      return target
    }
    const error = new Error(
      '\`${NAPI_BINDING_TARGET_EXPORT}\` is reserved by the generated binding loader, but the loaded binding already exports it. Rename the export, e.g. #[napi(js_name = "...")].',
    )
    error.code = '${ERR_NAPI_BINDING_TARGET_CONFLICT}'
    throw error
  }
  if (!Object.isExtensible(exportsObject)) {
    // A \`#[napi(module_exports)]\` hook may seal or freeze this object
    // (\`Object::seal\` / \`Object::freeze\`). Reporting the artifact is metadata,
    // never a reason to fail an otherwise successful load, so the stamp is
    // skipped. What a consumer still sees then follows the entry point: the
    // browser and deferred loaders declare \`${NAPI_BINDING_TARGET_EXPORT}\` at module
    // level and go on reporting it, while the CommonJS entries hand back this
    // very object as \`module.exports\`, so there the value is absent.
    return target
  }
  try {
    // [[Define]], not [[Set]]: an ordinary assignment walks the prototype
    // chain, so an inherited accessor could swallow the value or throw and
    // fail an otherwise successful load. The descriptor is what a successful
    // assignment would have produced.
    Object.defineProperty(exportsObject, '${NAPI_BINDING_TARGET_EXPORT}', {
      configurable: true,
      enumerable: true,
      value: target,
      writable: true,
    })
  } catch {
    // Same rule as the non-extensible skip above: reporting the artifact is
    // metadata, never a reason to fail an otherwise successful load. An exotic
    // object (a Proxy whose defineProperty trap refuses) is skipped, not
    // thrown over.
  }
  // The CommonJS loaders assign this return value so \`cjs-module-lexer\` — and
  // therefore Node's CJS -> ESM named export detection — can see
  // \`${NAPI_BINDING_TARGET_EXPORT}\` statically.
  return target
}`

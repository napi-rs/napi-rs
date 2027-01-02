# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [9.0.1](https://github.com/napi-rs/napi-rs/compare/napi-derive-backend-v9.0.0...napi-derive-backend-v9.0.1) - 2027-01-02

### Fixed

- *(napi)* bound how deep nested JS values are converted (ANT-2026-T7KL8LTN, ANT-2026-LUBYK235, ANT-2026-IJ5GMAZI, ANT-2026-CDQK0BNT) ([#3835](https://github.com/napi-rs/napi-rs/pull/3835))

## [9.0.0](https://github.com/napi-rs/napi-rs/compare/napi-derive-backend-v8.0.0...napi-derive-backend-v9.0.0) - 2026-12-07

### Added

- *(napi)* accept PathLike inputs for PathBuf and OsString ([#3761](https://github.com/napi-rs/napi-rs/pull/3761))
- *(napi)* add #[napi(copy)] to accept Copy classes by value ([#3755](https://github.com/napi-rs/napi-rs/pull/3755))
- #[napi(disposable)], WASI loaders & emnapi beta.5 adoption, single-generic spawn ([#3744](https://github.com/napi-rs/napi-rs/pull/3744))

### Fixed

- *(macro)* stop fabricating &'static method receivers via Box::leak ([#3760](https://github.com/napi-rs/napi-rs/pull/3760))

### Other

- *(backend)* compute class type tags at compile time ([#3746](https://github.com/napi-rs/napi-rs/pull/3746))

## [8.0.0](https://github.com/napi-rs/napi-rs/compare/napi-derive-backend-v7.0.1...napi-derive-backend-v8.0.0) - 2026-11-23

### Fixed

- *(napi)* nest dotted namespaces at runtime ([#3735](https://github.com/napi-rs/napi-rs/pull/3735))

### Other

- Merge commit from fork

## [7.0.1](https://github.com/napi-rs/napi-rs/compare/napi-derive-backend-v7.0.0...napi-derive-backend-v7.0.1) - 2026-11-11

### Fixed

- *(napi)* per-env teardown for multi-load addons and leak-free AsyncTask promises ([#3689](https://github.com/napi-rs/napi-rs/pull/3689))

## [7.0.0](https://github.com/napi-rs/napi-rs/compare/napi-derive-backend-v6.1.6...napi-derive-backend-v7.0.0) - 2026-10-30

### Added

- *(napi)* support well-known symbol keys for class members ([#3665](https://github.com/napi-rs/napi-rs/pull/3665))
- *(napi)* support symbol_for keys for class members ([#3661](https://github.com/napi-rs/napi-rs/pull/3661))

### Fixed

- *(napi)* free define_class closures, honour static flags, avoid TS1016 in constructors ([#3662](https://github.com/napi-rs/napi-rs/pull/3662))

## [6.1.6](https://github.com/napi-rs/napi-rs/compare/napi-derive-backend-v6.1.5...napi-derive-backend-v6.1.6) - 2026-10-21

### Fixed

- *(napi)* drop unadopted class value and reset factory flag on failed conversion ([#3603](https://github.com/napi-rs/napi-rs/pull/3603))
- *(napi)* keep borrowed class args alive across AsyncTask/AsyncBlock ([#3584](https://github.com/napi-rs/napi-rs/pull/3584))

## [6.1.5](https://github.com/napi-rs/napi-rs/compare/napi-derive-backend-v6.1.4...napi-derive-backend-v6.1.5) - 2026-10-05

### Fixed

- *(napi-derive-backend)* export enum variants as writable, enumerable, configurable properties ([#3561](https://github.com/napi-rs/napi-rs/pull/3561))
- *(deps)* update rust crate syn to v3 ([#3407](https://github.com/napi-rs/napi-rs/pull/3407))

## [6.1.4](https://github.com/napi-rs/napi-rs/compare/napi-derive-backend-v6.1.3...napi-derive-backend-v6.1.4) - 2026-09-20

### Fixed

- *(napi)* guard AsyncTask completion against env teardown ([#3536](https://github.com/napi-rs/napi-rs/pull/3536))

## [6.1.3](https://github.com/napi-rs/napi-rs/compare/napi-derive-backend-v6.1.2...napi-derive-backend-v6.1.3) - 2026-09-10

### Fixed

- *(cli)* align generated file formats ([#3501](https://github.com/napi-rs/napi-rs/pull/3501))
- *(macro)* recognize fully-qualified napi::Env as the special Env parameter ([#3486](https://github.com/napi-rs/napi-rs/pull/3486))
- *(deps)* update rust crate convert_case to 0.12 ([#3469](https://github.com/napi-rs/napi-rs/pull/3469))

## [6.1.2](https://github.com/napi-rs/napi-rs/compare/napi-derive-backend-v6.1.1...napi-derive-backend-v6.1.2) - 2026-08-10

### Fixed

- *(napi)* stop unloading addons with live native code, preserve non-Error rejections, and add the wasm teardown barrier ([#3423](https://github.com/napi-rs/napi-rs/pull/3423))

## [6.1.1](https://github.com/napi-rs/napi-rs/compare/napi-derive-backend-v6.1.0...napi-derive-backend-v6.1.1) - 2026-08-01

### Fixed

- *(napi-derive)* keep the namespace when resolving cross-namespace type references ([#3434](https://github.com/napi-rs/napi-rs/pull/3434))
- *(napi-derive)* look up constructor by js_name in validate() ([#3432](https://github.com/napi-rs/napi-rs/pull/3432))

## [6.1.0](https://github.com/napi-rs/napi-rs/compare/napi-derive-backend-v6.0.0...napi-derive-backend-v6.1.0) - 2026-07-28

### Added

- *(cli)* support non-threaded WASI targets ([#3353](https://github.com/napi-rs/napi-rs/pull/3353))

## [6.0.0](https://github.com/napi-rs/napi-rs/compare/napi-derive-backend-v5.1.2...napi-derive-backend-v6.0.0) - 2026-07-21

### Added

- unforgeable `#[napi]` class identity via Node object type tags ([#3405](https://github.com/napi-rs/napi-rs/pull/3405))

### Other

- *(napi)* share tracing callsite ([#3409](https://github.com/napi-rs/napi-rs/pull/3409))

## [5.1.2](https://github.com/napi-rs/napi-rs/compare/napi-derive-backend-v5.1.1...napi-derive-backend-v5.1.2) - 2026-07-12

### Fixed

- *(derive)* defer receiver borrow until argument conversion ([#3392](https://github.com/napi-rs/napi-rs/pull/3392))

## [5.1.1](https://github.com/napi-rs/napi-rs/compare/napi-derive-backend-v5.1.0...napi-derive-backend-v5.1.1) - 2026-07-03

### Other

- *(napi)* share class accessor trampolines ([#3364](https://github.com/napi-rs/napi-rs/pull/3364))
- optimize object field raw property access ([#3365](https://github.com/napi-rs/napi-rs/pull/3365))

## [5.1.0](https://github.com/napi-rs/napi-rs/compare/napi-derive-backend-v5.0.5...napi-derive-backend-v5.1.0) - 2026-07-01

### Added

- *(napi)* implement `To`/`FromNapiValue` for `OsString`, `OsStr`, `Path` and `PathBuf` ([#3339](https://github.com/napi-rs/napi-rs/pull/3339))

## [5.0.5](https://github.com/napi-rs/napi-rs/compare/napi-derive-backend-v5.0.4...napi-derive-backend-v5.0.5) - 2026-06-24

### Other

- *(napi-derive)* outline #[napi(object)] field-error decoration ([#3338](https://github.com/napi-rs/napi-rs/pull/3338))

## [5.0.4](https://github.com/napi-rs/napi-rs/compare/napi-derive-backend-v5.0.3...napi-derive-backend-v5.0.4) - 2026-04-28

### Fixed

- *(napi-derive)* only FnArgs unpacks tuple to variadic params ([#3264](https://github.com/napi-rs/napi-rs/pull/3264))
- *(napi)* Convert #[ctor] calls to declarative form to remove all features ([#3257](https://github.com/napi-rs/napi-rs/pull/3257))

## [5.0.3](https://github.com/napi-rs/napi-rs/compare/napi-derive-backend-v5.0.2...napi-derive-backend-v5.0.3) - 2026-04-15

### Fixed

- *(napi)* preserve generator class methods ([#3231](https://github.com/napi-rs/napi-rs/pull/3231))

## [5.0.2](https://github.com/napi-rs/napi-rs/compare/napi-derive-backend-v5.0.1...napi-derive-backend-v5.0.2) - 2026-02-14

### Fixed

- *(deps)* update rust crate convert_case to 0.11 ([#3114](https://github.com/napi-rs/napi-rs/pull/3114))
- *(napi-derive)* escape * in comments ([#3109](https://github.com/napi-rs/napi-rs/pull/3109))

## [5.0.1](https://github.com/napi-rs/napi-rs/compare/napi-derive-backend-v5.0.0...napi-derive-backend-v5.0.1) - 2026-01-08

### Fixed

- *(napi)* memory leak in async fn ([#3089](https://github.com/napi-rs/napi-rs/pull/3089))

## [5.0.0](https://github.com/napi-rs/napi-rs/compare/napi-derive-backend-v4.0.1...napi-derive-backend-v5.0.0) - 2025-12-30

### Added

- *(napi-derive)* add #[napi(async_iterator)] macro attribute ([#3072](https://github.com/napi-rs/napi-rs/pull/3072))

## [4.0.1](https://github.com/napi-rs/napi-rs/compare/napi-derive-backend-v4.0.0...napi-derive-backend-v4.0.1) - 2025-12-19

### Fixed

- *(napi-derive)* class setter param can't be optional ([#3066](https://github.com/napi-rs/napi-rs/pull/3066))

## [4.0.0](https://github.com/napi-rs/napi-rs/compare/napi-derive-backend-v3.0.2...napi-derive-backend-v4.0.0) - 2025-12-02

### Added

- *(napi-derive)* add tracing feature for debug logging NAPI function calls ([#3041](https://github.com/napi-rs/napi-rs/pull/3041))
- *(napi)* add node_api_create_object_with_properties support for enum creation ([#2990](https://github.com/napi-rs/napi-rs/pull/2990))

### Fixed

- *(napi-derive)* add paren for function types ([#3044](https://github.com/napi-rs/napi-rs/pull/3044))
- *(deps)* update rust crate convert_case to 0.10 ([#3031](https://github.com/napi-rs/napi-rs/pull/3031))

## [3.0.2](https://github.com/napi-rs/napi-rs/compare/napi-derive-backend-v3.0.1...napi-derive-backend-v3.0.2) - 2025-11-10

### Fixed

- *(deps)* update rust crate convert_case to 0.9 ([#3001](https://github.com/napi-rs/napi-rs/pull/3001))

### Other

- *(napi)* fix tsdown config ([#3010](https://github.com/napi-rs/napi-rs/pull/3010))

## [3.0.1](https://github.com/napi-rs/napi-rs/compare/napi-derive-backend-v3.0.0...napi-derive-backend-v3.0.1) - 2025-11-07

### Fixed

- *(napi-derive)* TypedArray typegen ([#3005](https://github.com/napi-rs/napi-rs/pull/3005))

## [3.0.0](https://github.com/napi-rs/napi-rs/compare/napi-derive-backend-v2.2.0...napi-derive-backend-v3.0.0) - 2025-10-24

### Added

- *(napi-derive)* add `discriminant_case` to allow changing case of discriminant ([#2960](https://github.com/napi-rs/napi-rs/pull/2960))

### Fixed

- *(napi)* stop ref error object in wasm targets ([#2975](https://github.com/napi-rs/napi-rs/pull/2975))

### Other

- *(napi)* bump rust-version ([#2966](https://github.com/napi-rs/napi-rs/pull/2966))
- *(napi-derive)* make typegen easier to read ([#2956](https://github.com/napi-rs/napi-rs/pull/2956))

## [2.2.0](https://github.com/napi-rs/napi-rs/compare/napi-derive-backend-v2.1.4...napi-derive-backend-v2.2.0) - 2025-09-08

### Added

- *(napi)* support external JsStringLatin1 and JsStringUtf16 ([#2898](https://github.com/napi-rs/napi-rs/pull/2898))

## [2.1.4](https://github.com/napi-rs/napi-rs/compare/napi-derive-backend-v2.1.3...napi-derive-backend-v2.1.4) - 2025-08-16

### Fixed

- *(napi-derive)* codegen issue for &'env [u8] param ([#2881](https://github.com/napi-rs/napi-rs/pull/2881))

### Other

- *(napi)* extends the Set types interoperability ([#2875](https://github.com/napi-rs/napi-rs/pull/2875))

## [2.1.3](https://github.com/napi-rs/napi-rs/compare/napi-derive-backend-v2.1.2...napi-derive-backend-v2.1.3) - 2025-08-13

### Fixed

- *(napi)* link issue on cargo test --features noop ([#2872](https://github.com/napi-rs/napi-rs/pull/2872))

## [2.1.2](https://github.com/napi-rs/napi-rs/compare/napi-derive-backend-v2.1.1...napi-derive-backend-v2.1.2) - 2025-08-09

### Fixed

- *(napi-derive)* comments idents regression ([#2857](https://github.com/napi-rs/napi-rs/pull/2857))

## [2.1.1](https://github.com/napi-rs/napi-rs/compare/napi-derive-backend-v2.1.0...napi-derive-backend-v2.1.1) - 2025-08-08

### Fixed

- *(napi)* handle the return_if_invalid for Array param ([#2846](https://github.com/napi-rs/napi-rs/pull/2846))

## [2.1.0](https://github.com/napi-rs/napi-rs/compare/napi-derive-backend-v2.0.3...napi-derive-backend-v2.1.0) - 2025-08-07

### Added

- make generator an iterator ([#2784](https://github.com/napi-rs/napi-rs/pull/2784))

## [2.0.3](https://github.com/napi-rs/napi-rs/compare/napi-derive-backend-v2.0.2...napi-derive-backend-v2.0.3) - 2025-07-30

### Fixed

- *(napi-derive)* generate types for threadsafe_function with WEAK=true correctly ([#2813](https://github.com/napi-rs/napi-rs/pull/2813))

## [2.0.2](https://github.com/napi-rs/napi-rs/compare/napi-derive-backend-v2.0.1...napi-derive-backend-v2.0.2) - 2025-07-22

### Fixed

- *(napi-derive)* lifetime codegen issue ([#2794](https://github.com/napi-rs/napi-rs/pull/2794))

## [2.0.1](https://github.com/napi-rs/napi-rs/compare/napi-derive-backend-v2.0.0...napi-derive-backend-v2.0.1) - 2025-07-21

### Other

- pin release-plz action

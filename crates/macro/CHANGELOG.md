# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [3.9.1](https://github.com/napi-rs/napi-rs/compare/napi-derive-v3.9.0...napi-derive-v3.9.1) - 2027-01-02

### Other

- updated the following local packages: napi-derive-backend

## [3.9.0](https://github.com/napi-rs/napi-rs/compare/napi-derive-v3.8.0...napi-derive-v3.9.0) - 2026-12-22

### Added

- add wasm32-unknown-emscripten target support ([#3781](https://github.com/napi-rs/napi-rs/pull/3781))

## [3.8.0](https://github.com/napi-rs/napi-rs/compare/napi-derive-v3.7.2...napi-derive-v3.8.0) - 2026-12-07

### Added

- *(napi)* add #[napi(copy)] to accept Copy classes by value ([#3755](https://github.com/napi-rs/napi-rs/pull/3755))
- #[napi(disposable)], WASI loaders & emnapi beta.5 adoption, single-generic spawn ([#3744](https://github.com/napi-rs/napi-rs/pull/3744))

### Fixed

- *(macro)* stop fabricating &'static method receivers via Box::leak ([#3760](https://github.com/napi-rs/napi-rs/pull/3760))

## [3.7.2](https://github.com/napi-rs/napi-rs/compare/napi-derive-v3.7.1...napi-derive-v3.7.2) - 2026-11-23

### Fixed

- *(napi)* nest dotted namespaces at runtime ([#3735](https://github.com/napi-rs/napi-rs/pull/3735))
- *(macro)* preserve namespaces for qualified napi attributes ([#3701](https://github.com/napi-rs/napi-rs/pull/3701))
- *(cli,macro,napi)* harden type-def cache keying, locking, rollback, and emission ([#3725](https://github.com/napi-rs/napi-rs/pull/3725))

## [3.7.1](https://github.com/napi-rs/napi-rs/compare/napi-derive-v3.7.0...napi-derive-v3.7.1) - 2026-11-11

### Other

- updated the following local packages: napi-derive-backend

## [3.7.0](https://github.com/napi-rs/napi-rs/compare/napi-derive-v3.6.13...napi-derive-v3.7.0) - 2026-10-30

### Added

- *(napi)* support well-known symbol keys for class members ([#3665](https://github.com/napi-rs/napi-rs/pull/3665))
- *(napi)* support symbol_for keys for class members ([#3661](https://github.com/napi-rs/napi-rs/pull/3661))

### Fixed

- *(napi)* free define_class closures, honour static flags, avoid TS1016 in constructors ([#3662](https://github.com/napi-rs/napi-rs/pull/3662))

## [3.6.13](https://github.com/napi-rs/napi-rs/compare/napi-derive-v3.6.12...napi-derive-v3.6.13) - 2026-10-21

### Other

- update Cargo.toml dependencies

## [3.6.12](https://github.com/napi-rs/napi-rs/compare/napi-derive-v3.6.11...napi-derive-v3.6.12) - 2026-10-06

### Other

- update Cargo.toml dependencies

## [3.6.11](https://github.com/napi-rs/napi-rs/compare/napi-derive-v3.6.10...napi-derive-v3.6.11) - 2026-10-05

### Fixed

- *(deps)* update rust crate syn to v3 ([#3407](https://github.com/napi-rs/napi-rs/pull/3407))

## [3.6.10](https://github.com/napi-rs/napi-rs/compare/napi-derive-v3.6.9...napi-derive-v3.6.10) - 2026-10-01

### Other

- update Cargo.toml dependencies

## [3.6.9](https://github.com/napi-rs/napi-rs/compare/napi-derive-v3.6.8...napi-derive-v3.6.9) - 2026-09-22

### Other

- update Cargo.toml dependencies

## [3.6.8](https://github.com/napi-rs/napi-rs/compare/napi-derive-v3.6.7...napi-derive-v3.6.8) - 2026-09-20

### Fixed

- *(napi)* guard AsyncTask completion against env teardown ([#3536](https://github.com/napi-rs/napi-rs/pull/3536))

## [3.6.7](https://github.com/napi-rs/napi-rs/compare/napi-derive-v3.6.6...napi-derive-v3.6.7) - 2026-09-16

### Other

- update Cargo.toml dependencies

## [3.6.6](https://github.com/napi-rs/napi-rs/compare/napi-derive-v3.6.5...napi-derive-v3.6.6) - 2026-09-15

### Other

- update Cargo.toml dependencies

## [3.6.5](https://github.com/napi-rs/napi-rs/compare/napi-derive-v3.6.4...napi-derive-v3.6.5) - 2026-09-11

### Other

- update Cargo.toml dependencies

## [3.6.4](https://github.com/napi-rs/napi-rs/compare/napi-derive-v3.6.3...napi-derive-v3.6.4) - 2026-09-10

### Fixed

- *(deps)* update rust crate convert_case to 0.12 ([#3469](https://github.com/napi-rs/napi-rs/pull/3469))

## [3.6.3](https://github.com/napi-rs/napi-rs/compare/napi-derive-v3.6.2...napi-derive-v3.6.3) - 2026-08-10

### Other

- updated the following local packages: napi-derive-backend

## [3.6.2](https://github.com/napi-rs/napi-rs/compare/napi-derive-v3.6.1...napi-derive-v3.6.2) - 2026-08-01

### Other

- updated the following local packages: napi-derive-backend

## [3.6.1](https://github.com/napi-rs/napi-rs/compare/napi-derive-v3.6.0...napi-derive-v3.6.1) - 2026-07-28

### Other

- updated the following local packages: napi-derive-backend

## [3.6.0](https://github.com/napi-rs/napi-rs/compare/napi-derive-v3.5.10...napi-derive-v3.6.0) - 2026-07-21

### Added

- unforgeable `#[napi]` class identity via Node object type tags ([#3405](https://github.com/napi-rs/napi-rs/pull/3405))

## [3.5.10](https://github.com/napi-rs/napi-rs/compare/napi-derive-v3.5.9...napi-derive-v3.5.10) - 2026-07-12

### Other

- updated the following local packages: napi-derive-backend

## [3.5.9](https://github.com/napi-rs/napi-rs/compare/napi-derive-v3.5.8...napi-derive-v3.5.9) - 2026-07-03

### Other

- updated the following local packages: napi-derive-backend

## [3.5.8](https://github.com/napi-rs/napi-rs/compare/napi-derive-v3.5.7...napi-derive-v3.5.8) - 2026-07-01

### Other

- updated the following local packages: napi-derive-backend

## [3.5.7](https://github.com/napi-rs/napi-rs/compare/napi-derive-v3.5.6...napi-derive-v3.5.7) - 2026-06-24

### Other

- updated the following local packages: napi-derive-backend

## [3.5.6](https://github.com/napi-rs/napi-rs/compare/napi-derive-v3.5.5...napi-derive-v3.5.6) - 2026-05-13

### Fixed

- *(napi)* invalid TypeScript generic syntax for type aliases ([#3289](https://github.com/napi-rs/napi-rs/pull/3289))
- *(deps)* update rust crate ctor to v1 ([#3276](https://github.com/napi-rs/napi-rs/pull/3276))
- *(deps)* update rust crate ctor to 0.13.0 ([#3275](https://github.com/napi-rs/napi-rs/pull/3275))
- *(deps)* update rust crate ctor to 0.12.0 ([#3271](https://github.com/napi-rs/napi-rs/pull/3271))

## [3.5.5](https://github.com/napi-rs/napi-rs/compare/napi-derive-v3.5.4...napi-derive-v3.5.5) - 2026-04-28

### Fixed

- *(deps)* update rust crate ctor to 0.11.0 ([#3270](https://github.com/napi-rs/napi-rs/pull/3270))
- *(napi)* Convert #[ctor] calls to declarative form to remove all features ([#3257](https://github.com/napi-rs/napi-rs/pull/3257))

## [3.5.4](https://github.com/napi-rs/napi-rs/compare/napi-derive-v3.5.3...napi-derive-v3.5.4) - 2026-04-15

### Fixed

- *(deps)* update rust crate ctor to v0.10.0 ([#3224](https://github.com/napi-rs/napi-rs/pull/3224))
- *(deps)* disable ctor priority feature ([#3209](https://github.com/napi-rs/napi-rs/pull/3209))
- *(deps)* update rust crate ctor to v0.9.1 ([#3204](https://github.com/napi-rs/napi-rs/pull/3204))

## [3.5.3](https://github.com/napi-rs/napi-rs/compare/napi-derive-v3.5.2...napi-derive-v3.5.3) - 2026-03-28

### Fixed

- *(deps)* update rust crate ctor to v0.8.0 ([#3170](https://github.com/napi-rs/napi-rs/pull/3170))
- *(deps)* update rust crate ctor to v0.7.0 ([#3169](https://github.com/napi-rs/napi-rs/pull/3169))

## [3.5.2](https://github.com/napi-rs/napi-rs/compare/napi-derive-v3.5.1...napi-derive-v3.5.2) - 2026-02-14

### Fixed

- *(deps)* update rust crate convert_case to 0.11 ([#3114](https://github.com/napi-rs/napi-rs/pull/3114))

## [3.5.1](https://github.com/napi-rs/napi-rs/compare/napi-derive-v3.5.0...napi-derive-v3.5.1) - 2026-01-08

### Other

- updated the following local packages: napi-derive-backend

## [3.5.0](https://github.com/napi-rs/napi-rs/compare/napi-derive-v3.4.1...napi-derive-v3.5.0) - 2025-12-30

### Added

- *(napi-derive)* add #[napi(async_iterator)] macro attribute ([#3072](https://github.com/napi-rs/napi-rs/pull/3072))

## [3.4.1](https://github.com/napi-rs/napi-rs/compare/napi-derive-v3.4.0...napi-derive-v3.4.1) - 2025-12-19

### Other

- clippy fix for Rust 1.92.0 ([#3058](https://github.com/napi-rs/napi-rs/pull/3058))

## [3.4.0](https://github.com/napi-rs/napi-rs/compare/napi-derive-v3.3.3...napi-derive-v3.4.0) - 2025-12-02

### Added

- *(napi-derive)* add tracing feature for debug logging NAPI function calls ([#3041](https://github.com/napi-rs/napi-rs/pull/3041))

### Fixed

- *(deps)* update rust crate convert_case to 0.10 ([#3031](https://github.com/napi-rs/napi-rs/pull/3031))

## [3.3.3](https://github.com/napi-rs/napi-rs/compare/napi-derive-v3.3.2...napi-derive-v3.3.3) - 2025-11-10

### Fixed

- *(deps)* update rust crate convert_case to 0.9 ([#3001](https://github.com/napi-rs/napi-rs/pull/3001))

### Other

- *(napi)* fix tsdown config ([#3010](https://github.com/napi-rs/napi-rs/pull/3010))

## [3.3.2](https://github.com/napi-rs/napi-rs/compare/napi-derive-v3.3.1...napi-derive-v3.3.2) - 2025-11-07

### Other

- updated the following local packages: napi-derive-backend

## [3.3.1](https://github.com/napi-rs/napi-rs/compare/napi-derive-v3.3.0...napi-derive-v3.3.1) - 2025-11-07

### Other

- *(napi)* Promise and ThreadsafeFunction::call_async don't require tokio ([#2998](https://github.com/napi-rs/napi-rs/pull/2998))

## [3.3.0](https://github.com/napi-rs/napi-rs/compare/napi-derive-v3.2.5...napi-derive-v3.3.0) - 2025-10-24

### Added

- *(napi-derive)* add `discriminant_case` to allow changing case of discriminant ([#2960](https://github.com/napi-rs/napi-rs/pull/2960))

### Fixed

- *(deps)* update rust crate ctor to v0.6.0 ([#2951](https://github.com/napi-rs/napi-rs/pull/2951))

### Other

- *(napi)* bump rust-version ([#2966](https://github.com/napi-rs/napi-rs/pull/2966))

## [3.2.5](https://github.com/napi-rs/napi-rs/compare/napi-derive-v3.2.4...napi-derive-v3.2.5) - 2025-09-08

### Other

- updated the following local packages: napi-derive-backend

## [3.2.4](https://github.com/napi-rs/napi-rs/compare/napi-derive-v3.2.3...napi-derive-v3.2.4) - 2025-08-16

### Other

- updated the following local packages: napi-derive-backend

## [3.2.3](https://github.com/napi-rs/napi-rs/compare/napi-derive-v3.2.2...napi-derive-v3.2.3) - 2025-08-13

### Fixed

- *(napi)* link issue on cargo test --features noop ([#2872](https://github.com/napi-rs/napi-rs/pull/2872))
- *(deps)* update rust crate ctor to v0.5.0 ([#2865](https://github.com/napi-rs/napi-rs/pull/2865))

## [3.2.2](https://github.com/napi-rs/napi-rs/compare/napi-derive-v3.2.1...napi-derive-v3.2.2) - 2025-08-09

### Other

- updated the following local packages: napi-derive-backend

## [3.2.1](https://github.com/napi-rs/napi-rs/compare/napi-derive-v3.2.0...napi-derive-v3.2.1) - 2025-08-08

### Other

- updated the following local packages: napi-derive-backend

## [3.2.0](https://github.com/napi-rs/napi-rs/compare/napi-derive-v3.1.2...napi-derive-v3.2.0) - 2025-08-07

### Added

- *(napi)* add ScopeGenerator trait ([#2831](https://github.com/napi-rs/napi-rs/pull/2831))
- make generator an iterator ([#2784](https://github.com/napi-rs/napi-rs/pull/2784))

## [3.1.2](https://github.com/napi-rs/napi-rs/compare/napi-derive-v3.1.1...napi-derive-v3.1.2) - 2025-07-30

### Other

- updated the following local packages: napi-derive-backend

## [3.1.1](https://github.com/napi-rs/napi-rs/compare/napi-derive-v3.1.0...napi-derive-v3.1.1) - 2025-07-22

### Other

- updated the following local packages: napi-derive-backend

## [3.1.0](https://github.com/napi-rs/napi-rs/compare/napi-derive-v3.0.0...napi-derive-v3.1.0) - 2025-07-21

### Added

- *(napi)* provide ScopedTask to resolve JsValue with lifetime ([#2786](https://github.com/napi-rs/napi-rs/pull/2786))

### Other

- pin release-plz action

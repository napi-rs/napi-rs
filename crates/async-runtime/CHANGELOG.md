# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.3.2](https://github.com/napi-rs/napi-rs/compare/napi-async-runtime-v0.3.1...napi-async-runtime-v0.3.2) - 2027-01-02

### Other

- updated the following local packages: napi, napi-derive

## [0.3.1](https://github.com/napi-rs/napi-rs/compare/napi-async-runtime-v0.3.0...napi-async-runtime-v0.3.1) - 2026-12-22

### Other

- updated the following local packages: napi, napi-derive

## [0.3.0](https://github.com/napi-rs/napi-rs/compare/napi-async-runtime-v0.2.11...napi-async-runtime-v0.3.0) - 2026-12-07

### Added

- #[napi(disposable)], WASI loaders & emnapi beta.5 adoption, single-generic spawn ([#3744](https://github.com/napi-rs/napi-rs/pull/3744))

### Fixed

- *(async-runtime,cli,wasm-runtime)* split async-runtime features and add WASI packaging/build improvements ([#3740](https://github.com/napi-rs/napi-rs/pull/3740))

## [0.2.11](https://github.com/napi-rs/napi-rs/compare/napi-async-runtime-v0.2.10...napi-async-runtime-v0.2.11) - 2026-11-23

### Other

- updated the following local packages: napi, napi-derive

## [0.2.10](https://github.com/napi-rs/napi-rs/compare/napi-async-runtime-v0.2.9...napi-async-runtime-v0.2.10) - 2026-11-11

### Other

- updated the following local packages: napi, napi-derive

## [0.2.9](https://github.com/napi-rs/napi-rs/compare/napi-async-runtime-v0.2.8...napi-async-runtime-v0.2.9) - 2026-10-30

### Other

- updated the following local packages: napi

## [0.2.8](https://github.com/napi-rs/napi-rs/compare/napi-async-runtime-v0.2.7...napi-async-runtime-v0.2.8) - 2026-10-30

### Other

- *(async-runtime)* arm the final-Arc timer test only after the timekeeper sleeps ([#3645](https://github.com/napi-rs/napi-rs/pull/3645))

## [0.2.7](https://github.com/napi-rs/napi-rs/compare/napi-async-runtime-v0.2.6...napi-async-runtime-v0.2.7) - 2026-10-21

### Other

- updated the following local packages: napi-sys, napi, napi-derive

## [0.2.6](https://github.com/napi-rs/napi-rs/compare/napi-async-runtime-v0.2.5...napi-async-runtime-v0.2.6) - 2026-10-06

### Other

- updated the following local packages: napi, napi-derive

## [0.2.5](https://github.com/napi-rs/napi-rs/compare/napi-async-runtime-v0.2.4...napi-async-runtime-v0.2.5) - 2026-10-05

### Added

- *(cli, async-runtime)* preload the threaded WASI worker pool from the loader ([#3558](https://github.com/napi-rs/napi-rs/pull/3558))

### Other

- *(async-runtime)* skip the worker TLS destructor barrier check where std never runs them ([#3562](https://github.com/napi-rs/napi-rs/pull/3562))

## [0.2.4](https://github.com/napi-rs/napi-rs/compare/napi-async-runtime-v0.2.3...napi-async-runtime-v0.2.4) - 2026-10-01

### Added

- *(napi)* lock the allocator on threaded WASI and never hang after a worker crash ([#3552](https://github.com/napi-rs/napi-rs/pull/3552))

## [0.2.3](https://github.com/napi-rs/napi-rs/compare/napi-async-runtime-v0.2.2...napi-async-runtime-v0.2.3) - 2026-09-22

### Added

- *(async-runtime)* offer the MultiThread flavor on wasm32-wasip1-threads ([#3541](https://github.com/napi-rs/napi-rs/pull/3541))

## [0.2.2](https://github.com/napi-rs/napi-rs/compare/napi-async-runtime-v0.2.1...napi-async-runtime-v0.2.2) - 2026-09-20

### Fixed

- *(napi)* guard AsyncTask completion against env teardown ([#3536](https://github.com/napi-rs/napi-rs/pull/3536))

## [0.2.1](https://github.com/napi-rs/napi-rs/compare/napi-async-runtime-v0.2.0...napi-async-runtime-v0.2.1) - 2026-09-10

### Fixed

- CurrentThread waker-stack deadlocks and threadless-wasm Buffer detachment ([#3489](https://github.com/napi-rs/napi-rs/pull/3489))

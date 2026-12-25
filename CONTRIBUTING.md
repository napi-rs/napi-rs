# Contributing to napi-rs

Thanks for helping improve napi-rs. This guide covers the local development loop for the Rust crates, CLI, and examples in this repository.

## Prerequisites

- Node.js 24, which is the version used by the main CI jobs.
- Rust 1.88 or newer, matching `rust-version` in the root `Cargo.toml`, and a working C linker.
- Corepack, so the repository uses the Yarn version pinned by `packageManager` in `package.json`.

## Set up the workspace

Clone the repository and run:

```sh
corepack enable
yarn install
```

The root package defines the JavaScript and TypeScript workspaces. Cargo manages the Rust workspace.

## Build the examples

The examples also build native add-ons used by the JavaScript tests:

```sh
yarn build:test
```

To build only the main example while iterating:

```sh
yarn workspace @examples/napi build
```

## Run tests

Run the main Node-API example tests:

```sh
yarn workspace @examples/napi test
```

Run the CLI tests or Rust tests separately:

```sh
yarn test:cli
cargo test --workspace
```

If a change affects generated TypeScript declarations or snapshots, inspect the resulting diff and update snapshots only when the new output is intentional.

## Format and lint

Run the JavaScript and Rust formatters:

```sh
yarn format
```

You can check the JavaScript formatting and lint without changing files:

```sh
yarn format:check
yarn lint
```

Use `cargo fmt --check` to check Rust formatting.

## Project layout

- `crates/napi`: runtime bindings and Node-API integration.
- `crates/macro` and `crates/backend`: procedural macros and code generation.
- `cli`: the `@napi-rs/cli` package.
- `examples/napi`: native add-on examples and JavaScript integration tests.

## Pull requests

Keep each pull request focused on one problem. Add or update tests for behavior changes, run the relevant checks above, and include a clear description of what changed and what was verified. Do not commit generated build artifacts or dependency directories.

By submitting a pull request, you agree that your contribution is licensed under the MIT license in `LICENSE`.

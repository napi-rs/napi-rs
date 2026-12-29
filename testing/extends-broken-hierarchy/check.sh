#!/usr/bin/env bash
# Asserts that an addon whose #[napi(extends)] hierarchy is broken in a way the
# compiler cannot see throws the matching error on load, without crashing, and
# that a valid one links its prototypes.
set -euo pipefail
cd "$(dirname "$0")"

# check <feature or ''> [expected load error]
check() {
  cargo build --quiet --target-dir target --features "$1"
  local lib name="${1:-control}"
  for lib in target/debug/{libextends_broken_hierarchy.{so,dylib},extends_broken_hierarchy.dll}; do
    if [ -f "$lib" ]; then
      cp "$lib" "target/$name.node"
    fi
  done
  node load.cjs "./target/$name.node" "${@:2}"
  echo "ok: $name: ${2:-loads}"
}

check ''
check split-child
check iterator-parent 'Iterator classes cannot participate in #[napi(extends)]'
check missing-parent 'Missing parent in #[napi(extends)] hierarchy'
check ambiguous-parent 'Ambiguous #[napi(extends)] parent namespace'

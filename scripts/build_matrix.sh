#!/usr/bin/env bash
# Build and verify libth variants (full: log-filter+player; slim: minimal recorder/reader).
set -euo pipefail
cd "$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)"

VARIANT="all"
while [ "$#" -gt 0 ]; do
  case "$1" in
    --variant)
      VARIANT="${2:-}"
      shift 2
      ;;
    --variant=*)
      VARIANT="${1#*=}"
      shift
      ;;
    -h|--help)
      echo "usage: $0 [--variant full|slim|all]"
      exit 0
      ;;
    *)
      echo "build_matrix: unknown argument '$1'" >&2
      exit 2
      ;;
  esac
done

run_variant() {
  local name="$1"
  shift
  local feat_flags=("$@")
  echo "=== libth variant: $name (${feat_flags[*]}) ==="
  local test_args=(--locked "${feat_flags[@]}")
  if [ "$name" = "slim" ]; then
    test_args=(--locked --lib "${feat_flags[@]}")
  fi
  cargo test "${test_args[@]}"
  cargo clippy --locked --all-targets "${feat_flags[@]}" -- -D warnings
  cargo build --locked --lib --target wasm32-unknown-unknown "${feat_flags[@]}"
  cargo build --locked --release --lib "${feat_flags[@]}"
  local lib="${CARGO_TARGET_DIR:-target}/release/libth.a"
  if [ ! -f "$lib" ] && [ -f "../../target/release/libth.a" ]; then
    lib="../../target/release/libth.a"
  fi
  if [ -f "$lib" ]; then
    local bytes
    bytes="$(wc -c <"$lib" | tr -d ' ')"
    echo "libth[$name] staticlib: ${bytes} bytes"
  fi
}

case "$VARIANT" in
  full) run_variant full --features log-filter,player ;;
  slim) run_variant slim --no-default-features ;;
  all)
    run_variant full --features log-filter,player
    run_variant slim --no-default-features
    ;;
  *)
    echo "build_matrix: invalid variant '$VARIANT' (expected full|slim|all)" >&2
    exit 2
    ;;
esac

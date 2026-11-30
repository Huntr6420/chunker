#!/usr/bin/env bash
set -euo pipefail

if [[ $# -ne 3 ]]; then
  echo "Usage: $0 <expected_merge_sha256> <expected_test_sha256> <out_dir>" >&2
  exit 2
fi

EXPECTED_MERGE_SHA="$1"
EXPECTED_TEST_SHA="$2"
OUT_DIR="$3"

CONTROLS=(
  test_wrapper_forced_merge_allows_distinct_case_and_hard_link_on_case_sensitive_non_windows
  test_wrapper_forced_merge_allows_unlisted_literal_wildcard_names_on_non_windows
)

mkdir -p "$OUT_DIR"
META_FILE="$OUT_DIR/meta.env"
CASES_FILE="$OUT_DIR/cases.tsv"
: > "$META_FILE"
: > "$CASES_FILE"

sha256_of() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$1" | awk '{print $1}' | tr '[:lower:]' '[:upper:]'
  else
    shasum -a 256 "$1" | awk '{print $1}' | tr '[:lower:]' '[:upper:]'
  fi
}

echo "BASH_VERSION=$BASH_VERSION"

run_setup() {
  echo "=== LINUX SETUP ==="
  echo "BASH_VERSION=$BASH_VERSION"
  pwd
  uname -a
  rustc --version
  cargo --version
  df -P .
  if [[ -n "${TMPDIR:-}" ]]; then
    df -P "$TMPDIR"
  else
    df -P /tmp
  fi
  if command -v df >/dev/null 2>&1; then
    df -T . /tmp
  fi
  local merge_sha test_sha
  merge_sha="$(sha256_of core/src/merge.rs)"
  test_sha="$(sha256_of core/tests/merge_test.rs)"
  echo "MERGE_SHA256=$merge_sha (expected $EXPECTED_MERGE_SHA)"
  echo "TEST_SHA256=$test_sha (expected $EXPECTED_TEST_SHA)"
  if [[ "$merge_sha" != "$EXPECTED_MERGE_SHA" ]]; then
    echo "ERROR: core/src/merge.rs SHA-256 mismatch"
    return 1
  fi
  if [[ "$test_sha" != "$EXPECTED_TEST_SHA" ]]; then
    echo "ERROR: core/tests/merge_test.rs SHA-256 mismatch"
    return 1
  fi
}

# 1. Setup stage
set +e
(
  set -euo pipefail
  run_setup
) 2>&1 | tee "$OUT_DIR/env.log"
status=("${PIPESTATUS[@]}")
set -e
if [[ "${status[1]}" -ne 0 ]]; then
  echo "ERROR: tee failed writing $OUT_DIR/env.log (exit ${status[1]})" >&2
  exit "${status[1]}"
fi

echo "BASH_VERSION=$BASH_VERSION" >> "$META_FILE"
if [[ "${status[0]}" -ne 0 ]]; then
  echo "SETUP_STATUS=failed" >> "$META_FILE"
  echo "COMPILE_STATUS=not_run" >> "$META_FILE"
  echo "ERROR: Linux setup failed (exit ${status[0]})." >&2
  exit "${status[0]}"
fi
echo "SETUP_STATUS=ok" >> "$META_FILE"

run_gate_step() {
  local key="$1"
  local logfile="$2"
  shift 2
  set +e
  "$@" 2>&1 | tee "$logfile"
  status=("${PIPESTATUS[@]}")
  set -e
  if [[ "${status[1]}" -ne 0 ]]; then
    echo "ERROR: tee failed writing $logfile (exit ${status[1]})" >&2
    exit "${status[1]}"
  fi
  echo "${key}=${status[0]}" >> "$META_FILE"
  return "${status[0]}"
}

# 2. Format & Build/Compile gate
if ! run_gate_step "FMT_EXIT" "$OUT_DIR/fmt.log" cargo fmt --check; then
  echo "WARNING: cargo fmt --check failed" >&2
fi

if ! run_gate_step "BUILD_EXIT" "$OUT_DIR/build.log" cargo build --workspace; then
  echo "COMPILE_STATUS=failed" >> "$META_FILE"
  echo "ERROR: Linux workspace build failed; stopping tests." >&2
  exit 1
fi

set +e
cargo test -p chunker-core --test merge_test --no-run 2>&1 | tee "$OUT_DIR/compile-tests.log"
status=("${PIPESTATUS[@]}")
set -e
if [[ "${status[1]}" -ne 0 ]]; then
  echo "ERROR: tee failed writing $OUT_DIR/compile-tests.log (exit ${status[1]})" >&2
  exit "${status[1]}"
fi
if [[ "${status[0]}" -ne 0 ]]; then
  echo "COMPILE_STATUS=failed" >> "$META_FILE"
  echo "ERROR: Linux test compilation failed (exit ${status[0]}); stopping tests." >&2
  exit "${status[0]}"
fi
echo "COMPILE_STATUS=ok" >> "$META_FILE"

# 3. Clippy + Workspace Tests + Required Controls
if ! run_gate_step "CLIPPY_EXIT" "$OUT_DIR/clippy.log" cargo clippy --workspace --all-targets -- -D warnings; then
  echo "WARNING: cargo clippy failed" >&2
fi
if ! run_gate_step "WORKSPACE_TEST_EXIT" "$OUT_DIR/test-workspace.log" cargo test --workspace -- --nocapture; then
  echo "WARNING: cargo test --workspace failed" >&2
fi

for t in "${CONTROLS[@]}"; do
  set +e
  cargo test -p chunker-core --test merge_test -- "$t" --exact --nocapture 2>&1 | tee "$OUT_DIR/${t}.log"
  status=("${PIPESTATUS[@]}")
  set -e
  if [[ "${status[1]}" -ne 0 ]]; then
    echo "ERROR: tee failed writing $OUT_DIR/${t}.log (exit ${status[1]})" >&2
    exit "${status[1]}"
  fi
  printf "%s\t%s\n" "$t" "${status[0]}" >> "$CASES_FILE"
done

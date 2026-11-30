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
  test_wrapper_forced_merge_refuses_dir_symlink_parent
  test_wrapper_forced_merge_allows_dir_symlink_to_different_folder
)

if [[ -e "$OUT_DIR" ]]; then
  if [[ ! -d "$OUT_DIR" ]]; then
    echo "ERROR: result path '$OUT_DIR' exists and is not a directory" >&2
    exit 1
  fi
  if [[ -n "$(ls -A "$OUT_DIR")" ]]; then
    echo "ERROR: result directory '$OUT_DIR' already exists and is not empty; refusing stale evidence" >&2
    exit 1
  fi
else
  mkdir -p "$OUT_DIR"
fi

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

if [[ -f core/src/merge.rs ]]; then
  ACTUAL_MERGE_SHA="$(sha256_of core/src/merge.rs)"
else
  ACTUAL_MERGE_SHA="missing"
fi
if [[ -f core/tests/merge_test.rs ]]; then
  ACTUAL_TEST_SHA="$(sha256_of core/tests/merge_test.rs)"
else
  ACTUAL_TEST_SHA="missing"
fi

echo "BASH_VERSION=$BASH_VERSION" >> "$META_FILE"
echo "MERGE_SHA256=$ACTUAL_MERGE_SHA" >> "$META_FILE"
echo "TEST_SHA256=$ACTUAL_TEST_SHA" >> "$META_FILE"
echo "SETUP_CAPTURE_EXIT=${status[1]}" >> "$META_FILE"

if [[ "${status[1]}" -ne 0 ]]; then
  echo "SETUP_STATUS=failed" >> "$META_FILE"
  echo "COMPILE_STATUS=not_run" >> "$META_FILE"
  echo "NOT_RUN_REASON=Linux setup log capture failed (tee exit ${status[1]})" >> "$META_FILE"
  echo "ERROR: tee failed writing $OUT_DIR/env.log (exit ${status[1]})" >&2
  exit "${status[1]}"
fi

if [[ "${status[0]}" -ne 0 ]]; then
  echo "SETUP_STATUS=failed" >> "$META_FILE"
  echo "COMPILE_STATUS=not_run" >> "$META_FILE"
  echo "NOT_RUN_REASON=Linux setup failed (exit ${status[0]})" >> "$META_FILE"
  echo "ERROR: Linux setup failed (exit ${status[0]})." >&2
  exit "${status[0]}"
fi
echo "SETUP_STATUS=ok" >> "$META_FILE"

LAST_CMD_EXIT=0
LAST_CAPTURE_EXIT=0

run_gate_step() {
  local key="$1"
  local logfile="$2"
  shift 2
  set +e
  "$@" 2>&1 | tee "$logfile"
  status=("${PIPESTATUS[@]}")
  set -e
  LAST_CMD_EXIT="${status[0]}"
  LAST_CAPTURE_EXIT="${status[1]}"
  echo "${key}_EXIT=${LAST_CMD_EXIT}" >> "$META_FILE"
  echo "${key}_CAPTURE_EXIT=${LAST_CAPTURE_EXIT}" >> "$META_FILE"
  if [[ "$LAST_CAPTURE_EXIT" -ne 0 ]]; then
    echo "WARNING: tee failed writing $logfile (cmd_exit=$LAST_CMD_EXIT, tee_exit=$LAST_CAPTURE_EXIT)" >&2
    return 1
  fi
  if [[ "$LAST_CMD_EXIT" -ne 0 ]]; then
    return 1
  fi
  return 0
}

overall_ok=1

# 2. Format check (independent of prerequisite build and tests)
if ! run_gate_step "FMT" "$OUT_DIR/fmt.log" cargo fmt --check; then
  echo "WARNING: cargo fmt --check or its log capture failed" >&2
  overall_ok=0
fi

# 3. Prerequisite build gate
run_gate_step "BUILD" "$OUT_DIR/build.log" cargo build --workspace || true
if [[ "$LAST_CMD_EXIT" -ne 0 ]]; then
  echo "COMPILE_STATUS=failed" >> "$META_FILE"
  echo "NOT_RUN_REASON=prerequisite cargo build --workspace failed (exit $LAST_CMD_EXIT, tee $LAST_CAPTURE_EXIT)" >> "$META_FILE"
  echo "ERROR: Linux workspace build failed (exit $LAST_CMD_EXIT, tee $LAST_CAPTURE_EXIT); stopping tests." >&2
  exit 1
elif [[ "$LAST_CAPTURE_EXIT" -ne 0 ]]; then
  echo "WARNING: cargo build --workspace exited 0 but log capture failed (tee exit $LAST_CAPTURE_EXIT); retaining failure and continuing." >&2
  overall_ok=0
fi

run_gate_step "COMPILE_TESTS" "$OUT_DIR/compile-tests.log" cargo test -p chunker-core --test merge_test --no-run || true
if [[ "$LAST_CMD_EXIT" -ne 0 ]]; then
  echo "COMPILE_STATUS=failed" >> "$META_FILE"
  echo "NOT_RUN_REASON=prerequisite cargo test -p chunker-core --test merge_test --no-run failed (exit $LAST_CMD_EXIT, tee $LAST_CAPTURE_EXIT)" >> "$META_FILE"
  echo "ERROR: Linux test compilation failed (exit $LAST_CMD_EXIT, tee $LAST_CAPTURE_EXIT); stopping tests." >&2
  exit 1
elif [[ "$LAST_CAPTURE_EXIT" -ne 0 ]]; then
  echo "WARNING: test compilation exited 0 but log capture failed (tee exit $LAST_CAPTURE_EXIT); retaining failure and continuing." >&2
  overall_ok=0
fi
echo "COMPILE_STATUS=ok" >> "$META_FILE"

# 4. Clippy (independent of controls and workspace test)
if ! run_gate_step "CLIPPY" "$OUT_DIR/clippy.log" cargo clippy --workspace --all-targets -- -D warnings; then
  echo "WARNING: cargo clippy or its log capture failed" >&2
  overall_ok=0
fi

# 5. Individual Linux controls and focused dir-symlink tests (must run before workspace test)
for t in "${CONTROLS[@]}"; do
  echo "=== Running Linux control: $t ==="
  set +e
  cargo test -p chunker-core --test merge_test -- "$t" --exact --nocapture 2>&1 | tee "$OUT_DIR/${t}.log"
  status=("${PIPESTATUS[@]}")
  set -e
  printf "%s\t%s\t%s\n" "$t" "${status[0]}" "${status[1]}" >> "$CASES_FILE"
  if [[ "${status[1]}" -ne 0 ]]; then
    echo "WARNING: tee failed writing $OUT_DIR/${t}.log (cargo_exit=${status[0]}, tee_exit=${status[1]})" >&2
    overall_ok=0
  elif [[ "${status[0]}" -ne 0 ]]; then
    echo "WARNING: Linux control failed: $t (exit ${status[0]})" >&2
    overall_ok=0
  fi
done

# 6. Full workspace test gate (after individual focused tests)
if ! run_gate_step "WORKSPACE_TEST" "$OUT_DIR/test-workspace.log" cargo test --workspace --no-fail-fast -- --nocapture; then
  echo "WARNING: cargo test --workspace or its log capture failed" >&2
  overall_ok=0
fi

if [[ "$overall_ok" -ne 1 ]]; then
  exit 1
fi

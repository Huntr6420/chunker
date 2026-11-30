#!/usr/bin/env bash
set -euo pipefail

if [[ $# -ne 6 ]]; then
  echo "Usage: $0 <before|after> <snapshot_path> <expected_merge_sha256> <expected_test_sha256> <out_dir> <run_full_gate: 0|1>" >&2
  exit 2
fi

PHASE="$1"
SNAPSHOT_PATH="$2"
EXPECTED_MERGE_SHA="$3"
EXPECTED_TEST_SHA="$4"
OUT_DIR="$5"
RUN_FULL_GATE="$6"

TESTS=(
  test_wrapper_forced_merge_ci_macos_regular_chunk_exact_stored_name
  test_wrapper_forced_merge_ci_macos_regular_chunk_alt_spelling
  test_wrapper_forced_merge_ci_macos_regular_manifest_exact_stored_name
  test_wrapper_forced_merge_ci_macos_regular_manifest_alt_spelling
  test_wrapper_forced_merge_ci_macos_symlink_chunk_exact_stored_name
  test_wrapper_forced_merge_ci_macos_symlink_chunk_alt_spelling
  test_wrapper_forced_merge_ci_macos_symlink_manifest_exact_stored_name
  test_wrapper_forced_merge_ci_macos_symlink_manifest_alt_spelling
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

select_python() {
  if command -v python3 >/dev/null 2>&1 && python3 -c 'import sys' >/dev/null 2>&1; then
    echo "python3"
  elif command -v python >/dev/null 2>&1 && python -c 'import sys' >/dev/null 2>&1; then
    echo "python"
  else
    return 1
  fi
}

echo "=== Expected macOS cases ($PHASE) before execution ==="
echo "BASH_VERSION=$BASH_VERSION"
for t in "${TESTS[@]}"; do
  echo "  EXPECTED_CASE[$PHASE]: $t"
done

run_setup() {
  echo "=== SETUP ($PHASE) ==="
  echo "BASH_VERSION=$BASH_VERSION"
  pwd
  df -P .
  if [[ -n "${TMPDIR:-}" ]]; then
    df -P "$TMPDIR"
  else
    df -P /tmp
  fi
  local py_bin
  py_bin="$(select_python)"
  local test_sha snap_sha merge_sha
  test_sha="$(sha256_of core/tests/merge_test.rs)"
  snap_sha="$(sha256_of "$SNAPSHOT_PATH")"
  echo "TEST_SHA256=$test_sha (expected $EXPECTED_TEST_SHA)"
  echo "SNAPSHOT_SHA256=$snap_sha (expected $EXPECTED_MERGE_SHA)"
  if [[ "$test_sha" != "$EXPECTED_TEST_SHA" ]]; then
    echo "ERROR: core/tests/merge_test.rs SHA-256 mismatch"
    return 1
  fi
  if [[ "$snap_sha" != "$EXPECTED_MERGE_SHA" ]]; then
    echo "ERROR: $SNAPSHOT_PATH SHA-256 mismatch"
    return 1
  fi
  cp "$SNAPSHOT_PATH" core/src/merge.rs
  merge_sha="$(sha256_of core/src/merge.rs)"
  echo "ACTIVE_MERGE_SHA256=$merge_sha"
  if [[ "$merge_sha" != "$EXPECTED_MERGE_SHA" ]]; then
    echo "ERROR: active core/src/merge.rs SHA-256 mismatch after copy"
    return 1
  fi
  "$py_bin" - <<'PY'
import pathlib, tempfile
with tempfile.TemporaryDirectory() as td:
    lower = pathlib.Path(td) / "probe_case.txt"
    lower.write_text("ci-probe")
    upper = pathlib.Path(td) / "PROBE_CASE.TXT"
    print(f"TEMP_FS_PROBE: temp_dir={td} upper_exists={upper.exists()}")
    if not upper.exists():
        raise SystemExit("ERROR: TMPDIR is not case-insensitive")
PY
}

# 1. Setup stage
set +e
(
  set -euo pipefail
  run_setup
) 2>&1 | tee "$OUT_DIR/setup.log"
status=("${PIPESTATUS[@]}")
set -e
if [[ "${status[1]}" -ne 0 ]]; then
  echo "ERROR: tee failed writing $OUT_DIR/setup.log (exit ${status[1]})" >&2
  exit "${status[1]}"
fi

if [[ -f core/src/merge.rs ]]; then
  ACTIVE_SHA="$(sha256_of core/src/merge.rs)"
else
  ACTIVE_SHA="missing"
fi
if [[ -f core/tests/merge_test.rs ]]; then
  ACTIVE_TEST_SHA="$(sha256_of core/tests/merge_test.rs)"
else
  ACTIVE_TEST_SHA="missing"
fi

echo "BASH_VERSION=$BASH_VERSION" >> "$META_FILE"
echo "MERGE_SHA256=$ACTIVE_SHA" >> "$META_FILE"
echo "TEST_SHA256=$ACTIVE_TEST_SHA" >> "$META_FILE"

if [[ "${status[0]}" -ne 0 ]]; then
  echo "SETUP_STATUS=failed" >> "$META_FILE"
  echo "COMPILE_STATUS=not_run" >> "$META_FILE"
  echo "FULL_GATE_STATUS=not_run" >> "$META_FILE"
  echo "ERROR: setup failed for $PHASE (exit ${status[0]}); stopping tests for this snapshot." >&2
  exit "${status[0]}"
fi
echo "SETUP_STATUS=ok" >> "$META_FILE"

# 2. Compilation stage
set +e
cargo test -p chunker-core --test merge_test --no-run 2>&1 | tee "$OUT_DIR/compile.log"
status=("${PIPESTATUS[@]}")
set -e
if [[ "${status[1]}" -ne 0 ]]; then
  echo "ERROR: tee failed writing $OUT_DIR/compile.log (exit ${status[1]})" >&2
  exit "${status[1]}"
fi
if [[ "${status[0]}" -ne 0 ]]; then
  echo "COMPILE_STATUS=failed" >> "$META_FILE"
  echo "FULL_GATE_STATUS=not_run" >> "$META_FILE"
  echo "ERROR: compilation failed for $PHASE (exit ${status[0]}); stopping tests for this snapshot and marking cases not_run." >&2
  exit "${status[0]}"
fi
echo "COMPILE_STATUS=ok" >> "$META_FILE"

# 3. Test execution stage (capture individual test exits cleanly via PIPESTATUS)
export CHUNKER_REQUIRE_CASE_INSENSITIVE=1
for t in "${TESTS[@]}"; do
  echo "=== Running ($PHASE): $t ==="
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

# 4. Full Cargo gate (fixed snapshot only)
if [[ "$RUN_FULL_GATE" == "1" ]]; then
  gate_ok=1
  : > "$OUT_DIR/full-gate.log"
  for step_name in fmt build clippy workspace_test; do
    set +e
    case "$step_name" in
      fmt) cargo fmt --check 2>&1 | tee -a "$OUT_DIR/full-gate.log" ;;
      build) cargo build --workspace 2>&1 | tee -a "$OUT_DIR/full-gate.log" ;;
      clippy) cargo clippy --workspace --all-targets -- -D warnings 2>&1 | tee -a "$OUT_DIR/full-gate.log" ;;
      workspace_test) cargo test --workspace -- --nocapture 2>&1 | tee -a "$OUT_DIR/full-gate.log" ;;
    esac
    status=("${PIPESTATUS[@]}")
    set -e
    if [[ "${status[1]}" -ne 0 ]]; then
      echo "ERROR: tee failed writing $OUT_DIR/full-gate.log (exit ${status[1]})" >&2
      exit "${status[1]}"
    fi
    if [[ "${status[0]}" -ne 0 ]]; then
      gate_ok=0
      echo "FULL_GATE_STEP_FAILED[${step_name}]=${status[0]}" >> "$OUT_DIR/full-gate.log"
    fi
  done
  if [[ "$gate_ok" -eq 1 ]]; then
    echo "FULL_GATE_STATUS=ok" >> "$META_FILE"
  else
    echo "FULL_GATE_STATUS=failed" >> "$META_FILE"
    exit 1
  fi
else
  echo "FULL_GATE_STATUS=not_applicable" >> "$META_FILE"
fi

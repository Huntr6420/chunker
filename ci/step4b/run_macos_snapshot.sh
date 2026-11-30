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

if [[ "$PHASE" != "before" && "$PHASE" != "after" ]]; then
  echo "ERROR: phase must be 'before' or 'after', got '$PHASE'" >&2
  exit 2
fi
if [[ "$RUN_FULL_GATE" != "0" && "$RUN_FULL_GATE" != "1" ]]; then
  echo "ERROR: run_full_gate must be 0 or 1, got '$RUN_FULL_GATE'" >&2
  exit 2
fi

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

DIRSYM_TESTS=(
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
echo "SETUP_CAPTURE_EXIT=${status[1]}" >> "$META_FILE"

if [[ "${status[1]}" -ne 0 ]]; then
  echo "SETUP_STATUS=failed" >> "$META_FILE"
  echo "COMPILE_STATUS=not_run" >> "$META_FILE"
  echo "FULL_GATE_STATUS=not_run" >> "$META_FILE"
  echo "NOT_RUN_REASON=macOS $PHASE setup log capture failed (tee exit ${status[1]})" >> "$META_FILE"
  echo "ERROR: tee failed writing $OUT_DIR/setup.log (exit ${status[1]})" >&2
  exit "${status[1]}"
fi

if [[ "${status[0]}" -ne 0 ]]; then
  echo "SETUP_STATUS=failed" >> "$META_FILE"
  echo "COMPILE_STATUS=not_run" >> "$META_FILE"
  echo "FULL_GATE_STATUS=not_run" >> "$META_FILE"
  echo "NOT_RUN_REASON=macOS $PHASE setup failed (exit ${status[0]})" >> "$META_FILE"
  echo "ERROR: setup failed for $PHASE (exit ${status[0]}); stopping tests for this snapshot." >&2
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
gate_ok=1

# 2. Optional format check and prerequisite build stage
if [[ "$RUN_FULL_GATE" == "1" ]]; then
  if ! run_gate_step "FMT" "$OUT_DIR/fmt.log" cargo fmt --check; then
    echo "WARNING: cargo fmt --check or its log capture failed" >&2
    overall_ok=0
    gate_ok=0
  fi
  run_gate_step "BUILD" "$OUT_DIR/build.log" cargo build --workspace || true
  if [[ "$LAST_CMD_EXIT" -ne 0 ]]; then
    echo "COMPILE_STATUS=failed" >> "$META_FILE"
    echo "FULL_GATE_STATUS=not_run" >> "$META_FILE"
    echo "NOT_RUN_REASON=prerequisite cargo build --workspace failed (exit $LAST_CMD_EXIT, tee $LAST_CAPTURE_EXIT)" >> "$META_FILE"
    echo "ERROR: prerequisite workspace build failed for $PHASE (exit $LAST_CMD_EXIT, tee $LAST_CAPTURE_EXIT); stopping tests for this snapshot." >&2
    exit 1
  elif [[ "$LAST_CAPTURE_EXIT" -ne 0 ]]; then
    echo "WARNING: cargo build --workspace exited 0 for $PHASE but log capture failed (tee exit $LAST_CAPTURE_EXIT); retaining failure and continuing." >&2
    overall_ok=0
    gate_ok=0
  fi
fi

run_gate_step "COMPILE_TESTS" "$OUT_DIR/compile.log" cargo test -p chunker-core --test merge_test --no-run || true
if [[ "$LAST_CMD_EXIT" -ne 0 ]]; then
  echo "COMPILE_STATUS=failed" >> "$META_FILE"
  echo "FULL_GATE_STATUS=not_run" >> "$META_FILE"
  echo "NOT_RUN_REASON=prerequisite cargo test -p chunker-core --test merge_test --no-run failed (exit $LAST_CMD_EXIT, tee $LAST_CAPTURE_EXIT)" >> "$META_FILE"
  echo "ERROR: compilation failed for $PHASE (exit $LAST_CMD_EXIT, tee $LAST_CAPTURE_EXIT); stopping tests for this snapshot and marking cases not_run." >&2
  exit 1
elif [[ "$LAST_CAPTURE_EXIT" -ne 0 ]]; then
  echo "WARNING: test compilation exited 0 for $PHASE but log capture failed (tee exit $LAST_CAPTURE_EXIT); retaining failure and continuing." >&2
  overall_ok=0
  gate_ok=0
fi
echo "COMPILE_STATUS=ok" >> "$META_FILE"

# 3. Test execution stage (capture individual Cargo and tee exits via PIPESTATUS)
export CHUNKER_REQUIRE_CASE_INSENSITIVE=1
for t in "${TESTS[@]}"; do
  echo "=== Running ($PHASE): $t ==="
  set +e
  cargo test -p chunker-core --test merge_test -- "$t" --exact --nocapture 2>&1 | tee "$OUT_DIR/${t}.log"
  status=("${PIPESTATUS[@]}")
  set -e
  printf "%s\t%s\t%s\n" "$t" "${status[0]}" "${status[1]}" >> "$CASES_FILE"
  if [[ "${status[1]}" -ne 0 ]]; then
    echo "WARNING: tee failed writing $OUT_DIR/${t}.log (cargo_exit=${status[0]}, tee_exit=${status[1]})" >&2
    overall_ok=0
  elif [[ "$PHASE" == "after" && "${status[0]}" -ne 0 ]]; then
    echo "WARNING: macOS after spelling test failed: $t (exit ${status[0]})" >&2
    overall_ok=0
  fi
done

# 4. Clippy, exact directory-symlink tests BEFORE workspace test, then workspace test (fixed snapshot only)
if [[ "$RUN_FULL_GATE" == "1" ]]; then
  : > "$OUT_DIR/dirsym_cases.tsv"

  if ! run_gate_step "CLIPPY" "$OUT_DIR/clippy.log" cargo clippy --workspace --all-targets -- -D warnings; then
    echo "WARNING: cargo clippy or its log capture failed" >&2
    overall_ok=0
    gate_ok=0
  fi

  for dt in "${DIRSYM_TESTS[@]}"; do
    echo "=== Running ($PHASE exact dir-symlink): $dt ==="
    set +e
    cargo test -p chunker-core --test merge_test -- "$dt" --exact --nocapture 2>&1 | tee "$OUT_DIR/${dt}.log"
    status=("${PIPESTATUS[@]}")
    set -e
    printf "%s\t%s\t%s\n" "$dt" "${status[0]}" "${status[1]}" >> "$OUT_DIR/dirsym_cases.tsv"
    if [[ "${status[1]}" -ne 0 ]]; then
      echo "WARNING: tee failed writing $OUT_DIR/${dt}.log (cargo_exit=${status[0]}, tee_exit=${status[1]})" >&2
      overall_ok=0
    elif [[ "${status[0]}" -ne 0 ]]; then
      echo "WARNING: exact dir-symlink test failed: $dt (exit ${status[0]})" >&2
      overall_ok=0
    fi
  done

  if ! run_gate_step "WORKSPACE_TEST" "$OUT_DIR/workspace_test.log" cargo test --workspace --no-fail-fast -- --nocapture; then
    echo "WARNING: cargo test --workspace or its log capture failed" >&2
    overall_ok=0
    gate_ok=0
  fi

  if [[ "$gate_ok" -eq 1 ]]; then
    echo "FULL_GATE_STATUS=ok" >> "$META_FILE"
  else
    echo "FULL_GATE_STATUS=failed" >> "$META_FILE"
  fi
else
  echo "FULL_GATE_STATUS=not_applicable" >> "$META_FILE"
fi

if [[ "$overall_ok" -ne 1 ]]; then
  exit 1
fi

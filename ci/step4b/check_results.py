#!/usr/bin/env python3
"""Strict verifier and results table generator for Step 4B non-Windows CI."""

from __future__ import annotations

import argparse
import pathlib
import re
import sys

MACOS_CASES: list[tuple[str, str, str]] = [
    (
        "test_wrapper_forced_merge_ci_macos_regular_chunk_exact_stored_name",
        "intended_refusal_assertion",
        "pass",
    ),
    (
        "test_wrapper_forced_merge_ci_macos_regular_chunk_alt_spelling",
        "record_either",
        "pass",
    ),
    (
        "test_wrapper_forced_merge_ci_macos_regular_manifest_exact_stored_name",
        "intended_refusal_assertion",
        "pass",
    ),
    (
        "test_wrapper_forced_merge_ci_macos_regular_manifest_alt_spelling",
        "record_either",
        "pass",
    ),
    (
        "test_wrapper_forced_merge_ci_macos_symlink_chunk_exact_stored_name",
        "intended_refusal_assertion",
        "pass",
    ),
    (
        "test_wrapper_forced_merge_ci_macos_symlink_chunk_alt_spelling",
        "pass",
        "pass",
    ),
    (
        "test_wrapper_forced_merge_ci_macos_symlink_manifest_exact_stored_name",
        "intended_refusal_assertion",
        "pass",
    ),
    (
        "test_wrapper_forced_merge_ci_macos_symlink_manifest_alt_spelling",
        "pass",
        "pass",
    ),
]

LINUX_CONTROLS: list[str] = [
    "test_wrapper_forced_merge_allows_distinct_case_and_hard_link_on_case_sensitive_non_windows",
    "test_wrapper_forced_merge_allows_unlisted_literal_wildcard_names_on_non_windows",
    "test_wrapper_forced_merge_refuses_dir_symlink_parent",
    "test_wrapper_forced_merge_allows_dir_symlink_to_different_folder",
]

MACOS_DIRSYM_CONTROLS: list[str] = [
    "test_wrapper_forced_merge_refuses_dir_symlink_parent",
    "test_wrapper_forced_merge_allows_dir_symlink_to_different_folder",
]


def parse_env_file(path: pathlib.Path) -> dict[str, str]:
    out: dict[str, str] = {}
    if not path.is_file():
        return out
    for raw in path.read_text(encoding="utf-8", errors="replace").splitlines():
        line = raw.strip()
        if not line or "=" not in line:
            continue
        k, v = line.split("=", 1)
        out[k.strip()] = v.strip()
    return out


def parse_cases_tsv(path: pathlib.Path) -> dict[str, tuple[int, int] | None]:
    out: dict[str, tuple[int, int] | None] = {}
    if not path.is_file():
        return out
    for raw in path.read_text(encoding="utf-8", errors="replace").splitlines():
        line = raw.strip()
        if not line or "\t" not in line:
            continue
        parts = line.split("\t")
        name = parts[0].strip()
        if len(parts) < 3:
            out[name] = None
            continue
        try:
            cargo_exit = int(parts[1].strip())
            capture_exit = int(parts[2].strip())
            out[name] = (cargo_exit, capture_exit)
        except ValueError:
            out[name] = None
    return out


def has_single_test_run(text: str) -> bool:
    return bool(re.search(r"(?m)^running 1 test\r?$", text))


def has_exact_test_line(text: str, test_name: str, result_word: str) -> bool:
    return bool(
        re.search(rf"(?m)^test {re.escape(test_name)} \.\.\. {re.escape(result_word)}\r?$", text)
    )


def has_skip_marker(text: str, test_name: str) -> bool:
    return (
        f"{test_name}: skipped" in text
        or bool(re.search(rf"(?m)^\s*{re.escape(test_name)}:\s*skipped\b", text))
        or bool(re.search(r"(?m)^test\s+.*\s\.\.\.\s+(ignored|skipped)\b", text))
    )


def has_case_insensitive_probe(text: str, test_name: str) -> bool:
    return f"CASE_INSENSITIVE_PROBE[{test_name}]: verified=true" in text


def has_completion_marker(text: str, test_name: str) -> bool:
    return f"{test_name}: completed" in text


def capture_failure_msg(
    text: str, cargo_exit: int, capture_exit: int, test_name: str, expect_ok: bool
) -> str:
    missing_bits: list[str] = []
    if not has_single_test_run(text):
        missing_bits.append("missing 'running 1 test'")
    if expect_ok:
        if "test result: ok. 1 passed; 0 failed" not in text:
            missing_bits.append("incomplete test summary")
        if not has_completion_marker(text, test_name):
            missing_bits.append("missing completion marker")
    else:
        if "test result: FAILED. 0 passed; 1 failed" not in text:
            missing_bits.append("incomplete test summary")
    suffix = f"; {'; '.join(missing_bits)}" if missing_bits else ""
    return f"FAIL (log capture failed: tee exit {capture_exit}; cargo exit {cargo_exit}{suffix})"


def evaluate_pass(
    text: str, cargo_exit: int, capture_exit: int, test_name: str, require_ci_probe: bool
) -> tuple[bool, str]:
    if has_skip_marker(text, test_name):
        return False, "invalid (test skipped)"
    if capture_exit != 0:
        return False, capture_failure_msg(text, cargo_exit, capture_exit, test_name, expect_ok=True)
    if not has_single_test_run(text):
        return False, "invalid (did not print 'running 1 test')"
    if require_ci_probe and not has_case_insensitive_probe(text, test_name):
        return False, "invalid (missing fixture case-insensitive probe)"
    if cargo_exit != 0:
        return False, f"unexpected fail (exit {cargo_exit})"
    if not has_exact_test_line(text, test_name, "ok"):
        return False, f"invalid (missing 'test {test_name} ... ok')"
    if "test result: ok. 1 passed; 0 failed" not in text:
        return False, "invalid (missing '1 passed; 0 failed')"
    if not has_completion_marker(text, test_name):
        return False, "invalid (missing completion marker)"
    return True, "PASS"


def evaluate_intended_refusal_assertion(
    text: str, cargo_exit: int, capture_exit: int, test_name: str, require_ci_probe: bool
) -> tuple[bool, str]:
    if has_skip_marker(text, test_name):
        return False, "invalid (test skipped)"
    if capture_exit != 0:
        return False, capture_failure_msg(text, cargo_exit, capture_exit, test_name, expect_ok=False)
    if not has_single_test_run(text):
        return False, "invalid (did not print 'running 1 test')"
    if require_ci_probe and not has_case_insensitive_probe(text, test_name):
        return False, "invalid (missing fixture case-insensitive probe)"
    if cargo_exit == 0:
        return False, "unexpected pass (baseline bug did not trigger)"
    if not has_exact_test_line(text, test_name, "FAILED"):
        return False, f"invalid (missing 'test {test_name} ... FAILED')"
    if "test result: FAILED. 0 passed; 1 failed" not in text:
        return False, "invalid (missing '0 passed; 1 failed')"
    if has_completion_marker(text, test_name):
        return False, "invalid (completion marker present despite failure)"
    if "expected InvalidArgument, got Ok(" not in text:
        return False, "unrelated failure (missing 'expected InvalidArgument, got Ok(')"
    return True, "FAIL (intended: expected InvalidArgument, got Ok)"


def inspect_prereqs(
    dir_path: pathlib.Path,
    expected_merge_sha256: str | None,
    expected_test_sha256: str | None,
    setup_logfile: str,
) -> tuple[str, dict[str, str], str]:
    meta_path = dir_path / "meta.env"
    if not meta_path.is_file():
        return "missing", {}, "missing (meta.env absent; no non-execution reason recorded)"
    meta = parse_env_file(meta_path)

    setup_status = meta.get("SETUP_STATUS", "").strip()
    if not setup_status:
        return "missing", meta, "missing (SETUP_STATUS absent in meta.env)"

    setup_capture_exit = meta.get("SETUP_CAPTURE_EXIT", "").strip()
    if not setup_capture_exit:
        return "missing", meta, "missing (SETUP_CAPTURE_EXIT absent in meta.env)"

    if setup_status != "ok" or setup_capture_exit != "0":
        reason = meta.get("NOT_RUN_REASON", "").strip()
        if not reason:
            return (
                "missing",
                meta,
                f"missing (NOT_RUN_REASON absent in meta.env when SETUP_STATUS={setup_status}, SETUP_CAPTURE_EXIT={setup_capture_exit})",
            )
        return "not_run", meta, f"not_run ({reason})"

    if not (dir_path / setup_logfile).is_file():
        return "missing", meta, f"missing ({setup_logfile} absent)"

    actual_merge = meta.get("MERGE_SHA256", "").strip()
    if not actual_merge or actual_merge.lower() == "missing":
        return "missing", meta, "missing (MERGE_SHA256 absent in meta.env)"
    if not re.fullmatch(r"[0-9a-fA-F]{64}", actual_merge):
        return "missing", meta, f"invalid (malformed MERGE_SHA256 '{actual_merge}')"
    if expected_merge_sha256 and actual_merge.lower() != expected_merge_sha256.lower():
        return (
            "failed",
            meta,
            f"FAIL (merge.rs SHA-256 mismatch: got {actual_merge}, expected {expected_merge_sha256})",
        )

    actual_test = meta.get("TEST_SHA256", "").strip()
    if not actual_test or actual_test.lower() == "missing":
        return "missing", meta, "missing (TEST_SHA256 absent in meta.env)"
    if not re.fullmatch(r"[0-9a-fA-F]{64}", actual_test):
        return "missing", meta, f"invalid (malformed TEST_SHA256 '{actual_test}')"
    if expected_test_sha256 and actual_test.lower() != expected_test_sha256.lower():
        return (
            "failed",
            meta,
            f"FAIL (merge_test.rs SHA-256 mismatch: got {actual_test}, expected {expected_test_sha256})",
        )

    compile_status = meta.get("COMPILE_STATUS", "").strip()
    if not compile_status:
        return "missing", meta, "missing (COMPILE_STATUS absent in meta.env)"
    if compile_status != "ok":
        reason = meta.get("NOT_RUN_REASON", "").strip()
        if not reason:
            return (
                "missing",
                meta,
                f"missing (NOT_RUN_REASON absent in meta.env when COMPILE_STATUS={compile_status})",
            )
        return "not_run", meta, f"not_run ({reason})"

    return "ok", meta, "ok"


def evaluate_gate_step(
    meta: dict[str, str],
    dir_path: pathlib.Path,
    key_prefix: str,
    logfile_name: str,
    prereq_state: str,
    prereq_detail: str,
    require_workspace_ok: bool = False,
) -> tuple[bool, str]:
    exit_key = f"{key_prefix}_EXIT"
    cap_key = f"{key_prefix}_CAPTURE_EXIT"
    log_path = dir_path / logfile_name
    exit_val = meta.get(exit_key, "").strip() or None
    cap_val = meta.get(cap_key, "").strip() or None
    has_log = log_path.is_file()

    if exit_val is None and cap_val is None and not has_log:
        if prereq_state == "not_run":
            return False, prereq_detail
        return False, f"missing ({exit_key}, {cap_key}, and {logfile_name} absent)"

    missing_items: list[str] = []
    if exit_val is None:
        missing_items.append(exit_key)
    if cap_val is None:
        missing_items.append(cap_key)
    if not has_log:
        missing_items.append(logfile_name)
    if missing_items:
        return False, f"missing ({', '.join(missing_items)} absent)"

    assert exit_val is not None and cap_val is not None
    if cap_val != "0":
        return False, f"FAIL (log capture failed: tee exit {cap_val}; exit {exit_val})"
    if exit_val != "0":
        return False, f"FAIL (exit {exit_val})"
    if require_workspace_ok:
        text = log_path.read_text(encoding="utf-8", errors="replace")
        if "test result: ok." not in text or "test result: FAILED." in text:
            return False, f"FAIL (incomplete or failing test summary in {logfile_name})"
    return True, "PASS"


def evaluate_case_entry(
    cases_map: dict[str, tuple[int, int] | None],
    tsv_name: str,
    dir_path: pathlib.Path,
    test_name: str,
    prereq_state: str,
    prereq_detail: str,
    evaluator,
) -> tuple[bool, str]:
    if prereq_state == "not_run":
        return False, prereq_detail
    row_absent = test_name not in cases_map
    log_file = dir_path / f"{test_name}.log"
    log_absent = not log_file.is_file()
    if row_absent or log_absent:
        missing_parts: list[str] = []
        if row_absent:
            missing_parts.append(f"result record in {tsv_name}")
        if log_absent:
            missing_parts.append(f"log {test_name}.log")
        return False, f"missing ({' and '.join(missing_parts)} absent)"
    entry = cases_map[test_name]
    if entry is None:
        return False, f"invalid (malformed result record in {tsv_name})"
    cargo_exit, capture_exit = entry
    text = log_file.read_text(encoding="utf-8", errors="replace")
    return evaluator(text, cargo_exit, capture_exit, test_name)


def evaluate_macos_snapshot(
    snapshot_dir: pathlib.Path,
    expected_merge_sha256: str,
    expected_test_sha256: str,
    cases: list[tuple[str, str]],
) -> tuple[str, str, dict[str, str], bool, dict[str, tuple[str, str]]]:
    prereq_state, meta, prereq_detail = inspect_prereqs(
        snapshot_dir,
        expected_merge_sha256,
        expected_test_sha256,
        setup_logfile="setup.log",
    )
    exit_codes = parse_cases_tsv(snapshot_dir / "cases.tsv")
    all_ok = prereq_state == "ok"
    results: dict[str, tuple[str, str]] = {}

    for test_name, expectation in cases:
        def _eval(text: str, cargo_exit: int, capture_exit: int, name: str, exp: str = expectation):
            if exp == "pass":
                return evaluate_pass(text, cargo_exit, capture_exit, name, require_ci_probe=True)
            if exp == "intended_refusal_assertion":
                return evaluate_intended_refusal_assertion(
                    text, cargo_exit, capture_exit, name, require_ci_probe=True
                )
            if exp == "record_either":
                ok_pass, msg_pass = evaluate_pass(
                    text, cargo_exit, capture_exit, name, require_ci_probe=True
                )
                if ok_pass:
                    return True, "PASS (pre-fix alt spelling caught)"
                ok_fail, msg_fail = evaluate_intended_refusal_assertion(
                    text, cargo_exit, capture_exit, name, require_ci_probe=True
                )
                if ok_fail:
                    return True, "FAIL (intended: expected InvalidArgument, got Ok)"
                return False, f"{msg_pass}; {msg_fail}"
            return False, f"unknown expectation {exp}"

        ok, msg = evaluate_case_entry(
            exit_codes,
            "cases.tsv",
            snapshot_dir,
            test_name,
            prereq_state,
            prereq_detail,
            _eval,
        )
        if not ok:
            all_ok = False
        results[test_name] = (msg, "OK" if ok else "FAIL")

    return prereq_state, prereq_detail, meta, all_ok, results


def run_macos_check(args: argparse.Namespace) -> int:
    before_dir = pathlib.Path(args.before_dir)
    after_dir = pathlib.Path(args.after_dir)

    before_cases = [(name, exp_b) for name, exp_b, _ in MACOS_CASES]
    after_cases = [(name, exp_a) for name, _, exp_a in MACOS_CASES]

    before_state, before_detail, before_meta, before_cases_ok, before_res = evaluate_macos_snapshot(
        before_dir, args.expected_before_sha256, args.expected_test_sha256, before_cases
    )
    before_compile_ok, before_compile_msg = evaluate_gate_step(
        before_meta, before_dir, "COMPILE_TESTS", "compile.log", before_state, before_detail
    )
    before_ok = before_state == "ok" and before_compile_ok and before_cases_ok

    after_state, after_detail, after_meta, after_ok, after_res = evaluate_macos_snapshot(
        after_dir, args.expected_after_sha256, args.expected_test_sha256, after_cases
    )

    dirsym_codes = parse_cases_tsv(after_dir / "dirsym_cases.tsv")
    dirsym_ok = after_state == "ok"
    dirsym_rows = []
    for name in MACOS_DIRSYM_CONTROLS:
        ok, msg = evaluate_case_entry(
            dirsym_codes,
            "dirsym_cases.tsv",
            after_dir,
            name,
            after_state,
            after_detail,
            lambda text, ce, te, n: evaluate_pass(text, ce, te, n, require_ci_probe=False),
        )
        if not ok:
            dirsym_ok = False
        dirsym_rows.append(f"| `{name}` | {msg} | {'OK' if ok else 'FAIL'} |")

    fmt_ok, fmt_msg = evaluate_gate_step(
        after_meta, after_dir, "FMT", "fmt.log", after_state, after_detail
    )
    build_ok, build_msg = evaluate_gate_step(
        after_meta, after_dir, "BUILD", "build.log", after_state, after_detail
    )
    compile_ok, compile_msg = evaluate_gate_step(
        after_meta, after_dir, "COMPILE_TESTS", "compile.log", after_state, after_detail
    )
    clippy_ok, clippy_msg = evaluate_gate_step(
        after_meta, after_dir, "CLIPPY", "clippy.log", after_state, after_detail
    )
    ws_ok, ws_msg = evaluate_gate_step(
        after_meta,
        after_dir,
        "WORKSPACE_TEST",
        "workspace_test.log",
        after_state,
        after_detail,
        require_workspace_ok=True,
    )
    gate_ok = after_state == "ok" and fmt_ok and build_ok and compile_ok and clippy_ok and ws_ok

    lines = [
        "### Step 4B macOS Case-Insensitive Before-and-After Verification",
        "",
        "| Test Name | Before Expected | Before Observed | After Expected | After Observed | Verdict |",
        "| --- | --- | --- | --- | --- | --- |",
    ]
    for name, exp_b, exp_a in MACOS_CASES:
        b_msg, b_v = before_res[name]
        a_msg, a_v = after_res[name]
        row_v = "OK" if (b_v == "OK" and a_v == "OK") else "FAIL"
        lines.append(f"| `{name}` | {exp_b} | {b_msg} | {exp_a} | {a_msg} | {row_v} |")

    lines.append("")
    lines.append("| macOS Directory-Symlink Exact Test (After) | Observed | Verdict |")
    lines.append("| --- | --- | --- |")
    lines.extend(dirsym_rows)
    lines.append("")
    lines.append(f"- **Before prerequisites:** {before_detail}")
    lines.append(f"- **Before `cargo test -p chunker-core --test merge_test --no-run`:** {before_compile_msg}")
    lines.append(f"- **Before snapshot overall:** {'PASS' if before_ok else 'FAIL'}")
    lines.append(f"- **After prerequisites:** {after_detail}")
    lines.append(f"- **After snapshot 8 tests:** {'PASS' if after_ok else 'FAIL'}")
    lines.append(f"- **After directory-symlink exact tests:** {'PASS' if dirsym_ok else 'FAIL'}")
    lines.append(f"- **After `cargo fmt --check`:** {fmt_msg}")
    lines.append(f"- **After `cargo build --workspace`:** {build_msg}")
    lines.append(f"- **After `cargo test -p chunker-core --test merge_test --no-run`:** {compile_msg}")
    lines.append(f"- **After `cargo clippy --workspace --all-targets -- -D warnings`:** {clippy_msg}")
    lines.append(f"- **After `cargo test --workspace --no-fail-fast`:** {ws_msg}")
    lines.append("- **Patched `canonicalize` fallback:** Unexercised on default macOS APFS.")

    summary = "\n".join(lines) + "\n"
    print(summary)
    if args.summary_out:
        out_path = pathlib.Path(args.summary_out)
        with out_path.open("a", encoding="utf-8") as fh:
            fh.write(summary)

    return 0 if (before_ok and after_ok and dirsym_ok and gate_ok) else 1


def run_linux_check(args: argparse.Namespace) -> int:
    linux_dir = pathlib.Path(args.linux_dir)
    prereq_state, meta, prereq_detail = inspect_prereqs(
        linux_dir,
        expected_merge_sha256=args.expected_merge_sha256,
        expected_test_sha256=args.expected_test_sha256,
        setup_logfile="env.log",
    )

    fmt_ok, fmt_msg = evaluate_gate_step(
        meta, linux_dir, "FMT", "fmt.log", prereq_state, prereq_detail
    )
    build_ok, build_msg = evaluate_gate_step(
        meta, linux_dir, "BUILD", "build.log", prereq_state, prereq_detail
    )
    compile_ok, compile_msg = evaluate_gate_step(
        meta, linux_dir, "COMPILE_TESTS", "compile-tests.log", prereq_state, prereq_detail
    )
    clippy_ok, clippy_msg = evaluate_gate_step(
        meta, linux_dir, "CLIPPY", "clippy.log", prereq_state, prereq_detail
    )
    ws_ok, ws_msg = evaluate_gate_step(
        meta,
        linux_dir,
        "WORKSPACE_TEST",
        "test-workspace.log",
        prereq_state,
        prereq_detail,
        require_workspace_ok=True,
    )
    gate_ok = prereq_state == "ok" and fmt_ok and build_ok and compile_ok and clippy_ok and ws_ok

    exit_codes = parse_cases_tsv(linux_dir / "cases.tsv")
    controls_ok = prereq_state == "ok"
    rows = []
    for name in LINUX_CONTROLS:
        ok, msg = evaluate_case_entry(
            exit_codes,
            "cases.tsv",
            linux_dir,
            name,
            prereq_state,
            prereq_detail,
            lambda text, ce, te, n: evaluate_pass(text, ce, te, n, require_ci_probe=False),
        )
        if not ok:
            controls_ok = False
        rows.append(f"| `{name}` | {msg} | {'OK' if ok else 'FAIL'} |")

    lines = [
        "### Step 4B Linux Gate & Case-Sensitive Controls",
        "",
        f"- **Prerequisites:** {prereq_detail}",
        f"- **`cargo fmt --check`:** {fmt_msg}",
        f"- **`cargo build --workspace`:** {build_msg}",
        f"- **`cargo test -p chunker-core --test merge_test --no-run`:** {compile_msg}",
        f"- **`cargo clippy --workspace --all-targets -- -D warnings`:** {clippy_msg}",
        f"- **`cargo test --workspace --no-fail-fast`:** {ws_msg}",
        "",
        "| Linux Control Test | Observed | Verdict |",
        "| --- | --- | --- |",
        *rows,
        "",
        "- **Patched `canonicalize` fallback:** Unexercised on default Linux ext4.",
    ]
    summary = "\n".join(lines) + "\n"
    print(summary)
    if args.summary_out:
        out_path = pathlib.Path(args.summary_out)
        with out_path.open("a", encoding="utf-8") as fh:
            fh.write(summary)

    return 0 if (gate_ok and controls_ok) else 1


def main() -> int:
    parser = argparse.ArgumentParser()
    sub = parser.add_subparsers(dest="mode", required=True)

    p_mac = sub.add_parser("macos")
    p_mac.add_argument("--before-dir", required=True)
    p_mac.add_argument("--after-dir", required=True)
    p_mac.add_argument("--expected-before-sha256", required=True)
    p_mac.add_argument("--expected-after-sha256", required=True)
    p_mac.add_argument("--expected-test-sha256", default="")
    p_mac.add_argument("--summary-out", default="")

    p_lin = sub.add_parser("linux")
    p_lin.add_argument("--linux-dir", required=True)
    p_lin.add_argument("--expected-merge-sha256", default="")
    p_lin.add_argument("--expected-test-sha256", default="")
    p_lin.add_argument("--summary-out", default="")

    args = parser.parse_args()
    if args.mode == "macos":
        return run_macos_check(args)
    return run_linux_check(args)


if __name__ == "__main__":
    sys.exit(main())

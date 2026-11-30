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


def parse_cases_tsv(path: pathlib.Path) -> dict[str, int]:
    out: dict[str, int] = {}
    if not path.is_file():
        return out
    for raw in path.read_text(encoding="utf-8", errors="replace").splitlines():
        line = raw.strip()
        if not line or "\t" not in line:
            continue
        name, code = line.split("\t", 1)
        try:
            out[name.strip()] = int(code.strip())
        except ValueError:
            out[name.strip()] = -999
    return out


def has_single_test_run(text: str) -> bool:
    return bool(re.search(r"(?m)^running 1 test\r?$", text))


def has_skip_marker(text: str, test_name: str) -> bool:
    return f"{test_name}: skipped" in text


def has_case_insensitive_probe(text: str, test_name: str) -> bool:
    return f"CASE_INSENSITIVE_PROBE[{test_name}]: verified=true" in text


def has_completion_marker(text: str, test_name: str) -> bool:
    return f"{test_name}: completed" in text


def evaluate_pass(text: str, exit_code: int, test_name: str, require_ci_probe: bool) -> tuple[bool, str]:
    if not has_single_test_run(text):
        return False, "invalid (did not print 'running 1 test')"
    if has_skip_marker(text, test_name):
        return False, "invalid (test skipped)"
    if require_ci_probe and not has_case_insensitive_probe(text, test_name):
        return False, "invalid (missing fixture case-insensitive probe)"
    if exit_code != 0:
        return False, f"unexpected fail (exit {exit_code})"
    if "test result: ok. 1 passed; 0 failed" not in text:
        return False, "invalid (missing '1 passed; 0 failed')"
    if not has_completion_marker(text, test_name):
        return False, "invalid (missing completion marker)"
    return True, "PASS"


def evaluate_intended_refusal_assertion(
    text: str, exit_code: int, test_name: str, require_ci_probe: bool
) -> tuple[bool, str]:
    if not has_single_test_run(text):
        return False, "invalid (did not print 'running 1 test')"
    if has_skip_marker(text, test_name):
        return False, "invalid (test skipped)"
    if require_ci_probe and not has_case_insensitive_probe(text, test_name):
        return False, "invalid (missing fixture case-insensitive probe)"
    if exit_code == 0:
        return False, "unexpected pass (baseline bug did not trigger)"
    if "test result: FAILED. 0 passed; 1 failed" not in text:
        return False, "invalid (missing '0 passed; 1 failed')"
    if has_completion_marker(text, test_name):
        return False, "invalid (completion marker present despite failure)"
    if "expected InvalidArgument, got Ok(" not in text:
        return False, "unrelated failure (missing 'expected InvalidArgument, got Ok(')"
    return True, "FAIL (intended: expected InvalidArgument, got Ok)"


def evaluate_macos_snapshot(
    snapshot_dir: pathlib.Path,
    expected_sha256: str,
    phase: str,
    cases: list[tuple[str, str]],
) -> tuple[bool, dict[str, tuple[str, str]]]:
    meta = parse_env_file(snapshot_dir / "meta.env")
    setup_ok = meta.get("SETUP_STATUS") == "ok"
    compile_ok = meta.get("COMPILE_STATUS") == "ok"
    actual_sha = meta.get("MERGE_SHA256", "missing")

    if not setup_ok:
        status = f"not_run (setup failed; merge.rs={actual_sha})"
        return False, {name: (status, "FAIL") for name, _ in cases}
    if actual_sha.lower() != expected_sha256.lower():
        status = f"not_run (hash mismatch: got {actual_sha}, expected {expected_sha256})"
        return False, {name: (status, "FAIL") for name, _ in cases}
    if not compile_ok:
        status = "not_run (compile failed)"
        return False, {name: (status, "FAIL") for name, _ in cases}

    exit_codes = parse_cases_tsv(snapshot_dir / "cases.tsv")
    all_ok = True
    results: dict[str, tuple[str, str]] = {}

    for test_name, expectation in cases:
        log_file = snapshot_dir / f"{test_name}.log"
        if test_name not in exit_codes or not log_file.is_file():
            results[test_name] = ("missing (result or log absent)", "FAIL")
            all_ok = False
            continue
        code = exit_codes[test_name]
        text = log_file.read_text(encoding="utf-8", errors="replace")

        if expectation == "pass":
            ok, msg = evaluate_pass(text, code, test_name, require_ci_probe=True)
        elif expectation == "intended_refusal_assertion":
            ok, msg = evaluate_intended_refusal_assertion(text, code, test_name, require_ci_probe=True)
        elif expectation == "record_either":
            ok_pass, msg_pass = evaluate_pass(text, code, test_name, require_ci_probe=True)
            if ok_pass:
                ok, msg = True, "PASS (pre-fix alt spelling caught)"
            else:
                ok_fail, msg_fail = evaluate_intended_refusal_assertion(
                    text, code, test_name, require_ci_probe=True
                )
                if ok_fail:
                    ok, msg = True, "FAIL (intended: expected InvalidArgument, got Ok)"
                else:
                    ok, msg = False, f"{msg_pass}; {msg_fail}"
        else:
            ok, msg = False, f"unknown expectation {expectation}"

        if not ok:
            all_ok = False
        results[test_name] = (msg, "OK" if ok else "FAIL")

    return all_ok, results


def run_macos_check(args: argparse.Namespace) -> int:
    before_dir = pathlib.Path(args.before_dir)
    after_dir = pathlib.Path(args.after_dir)

    before_cases = [(name, exp_b) for name, exp_b, _ in MACOS_CASES]
    after_cases = [(name, exp_a) for name, _, exp_a in MACOS_CASES]

    before_ok, before_res = evaluate_macos_snapshot(
        before_dir, args.expected_before_sha256, "before", before_cases
    )
    after_ok, after_res = evaluate_macos_snapshot(
        after_dir, args.expected_after_sha256, "after", after_cases
    )

    after_meta = parse_env_file(after_dir / "meta.env")
    gate_ok = after_meta.get("FULL_GATE_STATUS") == "ok" if after_ok else False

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
    lines.append(f"- **Before snapshot overall:** {'PASS' if before_ok else 'FAIL'}")
    lines.append(f"- **After snapshot 8 tests:** {'PASS' if after_ok else 'FAIL'}")
    lines.append(
        f"- **After full Cargo gate (`fmt --check`, `clippy`, `test --workspace`):** "
        f"{after_meta.get('FULL_GATE_STATUS', 'not_run')}"
    )
    lines.append("- **Patched `canonicalize` fallback:** Unexercised on default macOS APFS.")

    summary = "\n".join(lines) + "\n"
    print(summary)
    if args.summary_out:
        out_path = pathlib.Path(args.summary_out)
        with out_path.open("a", encoding="utf-8") as fh:
            fh.write(summary)

    return 0 if (before_ok and after_ok and gate_ok) else 1


def run_linux_check(args: argparse.Namespace) -> int:
    linux_dir = pathlib.Path(args.linux_dir)
    meta = parse_env_file(linux_dir / "meta.env")
    setup_ok = meta.get("SETUP_STATUS") == "ok"
    compile_ok = meta.get("COMPILE_STATUS") == "ok"
    gate_ok = (
        setup_ok
        and compile_ok
        and meta.get("FMT_EXIT") == "0"
        and meta.get("BUILD_EXIT") == "0"
        and meta.get("CLIPPY_EXIT") == "0"
        and meta.get("WORKSPACE_TEST_EXIT") == "0"
    )

    exit_codes = parse_cases_tsv(linux_dir / "cases.tsv")
    controls_ok = True
    rows = []
    for name in LINUX_CONTROLS:
        if not setup_ok:
            rows.append(f"| `{name}` | not_run (setup failed) | FAIL |")
            controls_ok = False
            continue
        if not compile_ok:
            rows.append(f"| `{name}` | not_run (compile failed) | FAIL |")
            controls_ok = False
            continue
        log_file = linux_dir / f"{name}.log"
        if name not in exit_codes or not log_file.is_file():
            rows.append(f"| `{name}` | missing (result or log absent) | FAIL |")
            controls_ok = False
            continue
        text = log_file.read_text(encoding="utf-8", errors="replace")
        ok, msg = evaluate_pass(text, exit_codes[name], name, require_ci_probe=False)
        if not ok:
            controls_ok = False
        rows.append(f"| `{name}` | {msg} | {'OK' if ok else 'FAIL'} |")

    lines = [
        "### Step 4B Linux Gate & Case-Sensitive Controls",
        "",
        f"- **Setup status:** {meta.get('SETUP_STATUS', 'missing')}",
        f"- **fmt / build / clippy / workspace tests:** "
        f"{meta.get('FMT_EXIT', 'n/a')} / {meta.get('BUILD_EXIT', 'n/a')} / "
        f"{meta.get('CLIPPY_EXIT', 'n/a')} / {meta.get('WORKSPACE_TEST_EXIT', 'n/a')}",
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
    p_mac.add_argument("--summary-out", default="")

    p_lin = sub.add_parser("linux")
    p_lin.add_argument("--linux-dir", required=True)
    p_lin.add_argument("--summary-out", default="")

    args = parser.parse_args()
    if args.mode == "macos":
        return run_macos_check(args)
    return run_linux_check(args)


if __name__ == "__main__":
    sys.exit(main())

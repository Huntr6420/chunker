<!--
Read AGENTS.md and docs/superpowers/STATUS.md. Then run git log --oneline -5 and git status. Tell me the current task, what is verified, and the next three actions. Do not write anything until I confirm.
-->

# Chunker status


## Current task and handoff

**Last completed task:** Task 11 (CI and final review). [PR #2](https://github.com/Huntr6420/chunker/pull/2) merged the
validated workflow into GitHub `main` at `0863a17`. The first [main CI run](https://github.com/Huntr6420/chunker/actions/runs/46970330777)
passed on Windows, Ubuntu, and macOS. Task 10 is complete at `c72850a`.
Check `git status --short --branch` and `git log -5 --oneline` for live checkout state.

See the [Task 11 evidence](EVIDENCE.md#task-11-ci-and-final-review-2026-12-03) for the validation, PR, and post-merge checks.

**Release baseline:** The source-only `v0.1.0` release was published on 3 December 2026 (IST) under
`GPL-3.0-only`. The tag points to release-prep merge commit `8701c8b` ([PR #4](https://github.com/Huntr6420/chunker/pull/4)).
The [post-merge CI run on that exact commit](https://github.com/Huntr6420/chunker/actions/runs/46977248948)
passed formatting, Clippy and workspace tests on Windows, Ubuntu and macOS. The macOS job completed just after
publication. [GitHub release](https://github.com/Huntr6420/chunker/releases/tag/v0.1.0)

A clean Windows clone at `819303d` installed
successfully with `cargo install --path cli --locked` using a temporary install root, and the installed binary's
`--help` exited 0. Cargo warned that the lockfile pins yanked `pin-project-lite` 0.2.17 through a WebAssembly
dependency. The native CLI dependency trees inspected for Windows, Ubuntu, and macOS omit it.

Approved scope adds a push trigger for `main` and `codex/task-11-ci`, plus a pull request trigger targeting `main`.
Use the pinned Cargo gate on Windows and Linux and on macOS where available. Keep the 10 GiB test opt-in and leave
benchmarks and `.gitattributes` outside Task 11. Check the Windows junction and Unix `link/..` cases on the new commit,
record capability skips, and bring any fixes from the final review back for owner approval. Codex checks fixture markers
in the hosted logs by eye. The builder scan covers both crates' source and test directories. The workflow uses
`actions/checkout@v6` as its sole action and declares `contents: read` at the workflow level.

## Current state and verification

- Tasks 1–10 and the Pre-Task 10 audit are closed. This includes Step 4B and the default merge-output fix
  (`0b3a249`), plus the manifest-memory documentation (`5a60609`). GitHub main accepted the merge fix
  by direct fast-forward after the owner disabled the PR requirement for that push (`0ecc990`).
- The latest local Windows formatting, Clippy and workspace gate passed with 278 reported tests, including one
  case-sensitive control that returned early. All three junction fixtures completed. The 10 GiB stress test
  is ignored by default and passed in the saved opt-in run.
- [First Task 11 CI run](https://github.com/Huntr6420/chunker/actions/runs/46967084853) was triggered by a push to
  `codex/task-11-ci` at `fdc96d1`. GitHub reports successful Rust setup, formatting, Clippy and workspace tests on Windows,
  Ubuntu and macOS. Codex verified all three Windows junction tests and the Unix `link/..` test on Ubuntu and macOS in
  the hosted logs. Cargo includes capability skips in its pass counts. [Counts and skip reasons](EVIDENCE.md#task-11-ci-and-final-review-2026-12-03)
- [Task 10 evidence](EVIDENCE.md#task-10-efficiency-and-stress-validation-2026-12-03) records the 10 GiB byte comparison,
  all 45 Windows CLI measurements, their limits, and the harness proof. At fixed 4 GiB, peak process memory was
  about 0.66–0.80 MiB higher at 4,096 chunks than at nine. The runs did not isolate manifest allocation. Resume
  timing, synthetic manifests and cold-cache measurements were deferred.
- [Archived checks, commits and mutation evidence](EVIDENCE.md) preserve the full record as of `5a60609`.
  Raw originals for the first default-output implementation mutations were not retained.

## Decisions to remember

- Codex is the primary planner through v1.0 and sole documentation editor. Antigravity implements released prompts.
  The owner approves scope, prompts, handoffs and release, and controls commits and integration unless delegated.
  Claude is optional and receives a handoff only on explicit request. See [AGENTS.md](../../AGENTS.md).
- Use PowerShell. Capture each builder command, stdout/stderr and immediate exit code. Preserve logs and report
  their SHA-256. See [the evidence and workflow decisions](EVIDENCE.md#decisions-to-remember).
- Split cleanup selects exact eligible names before inspecting metadata, propagates directory-open and iteration errors,
  tolerates a selected entry disappearing, and creates a first-time bundle before cleanup.
  [Audit rationale](EVIDENCE.md#pre-task-10-audit-decisions-2026-11-25)
- No-force merge uses no-follow metadata at both overwrite checks. An occupied destination, including a dangling file
  symlink or an existing bundle member, retains the existing refusal behavior.
  [Audit rationale](EVIDENCE.md#pre-task-10-audit-decisions-2026-11-25)
- Forced merge protects the directory entry it would replace, using the actual directory’s lookup behavior. It refuses
  mixed-case stored chunks and manifests when they select the same member. Preserve distinct case entries, separate
  hard-link names, and unrelated destinations through symlinks or junctions. On Windows reject wildcards in the final
  filename only. Keep non-Windows literal wildcard output names.
  [Step 4B rationale](EVIDENCE.md#pre-task-10-audit-decisions-2026-11-25)
- Only raw Windows error 2 establishes absence at either forced-merge member lookup. Other errors become contextual
  `Io` preserving the original kind and cause. [Fail-closed rationale](EVIDENCE.md#pre-task-10-audit-decisions-2026-11-25)
- The five approved Windows `unsafe` sites are the Win32 extern block, initialized data read, `FindFirstFileW` and
  `FindClose` calls, and the fake-result write in `find_close_called_once_on_valid_handle`.
  [Approval and rationale](EVIDENCE.md#pre-task-10-audit-decisions-2026-11-25)
- New Windows symlink tests skip only when the capability probe returns raw error 1314. Fixture failures after
  a successful probe must fail the test. Windows junction tests must run.
  [Step 4B test policy](EVIDENCE.md#pre-task-10-audit-decisions-2026-11-25)
- Merge, split and manifest save create temp files exclusively with `create_new(true)` and arm cleanup only after
  a successful open. The occupied entry and destination survive a refused open.
  [Merge decisions](EVIDENCE.md#task-7-approved-decisions) · [Split and manifest evidence](EVIDENCE.md#split-and-manifest-temp-file-hardening-review)
- With omitted merge output, reject literal roots after manifest validation without canonicalizing. Dot-component
  paths resolving to a root still canonicalize before the no-parent check. Leave ordinary spelling and shared
  `safe_parent` behavior intact. [Default-output decision](EVIDENCE.md#default-output-correction-planning-2026-12-02)

## Known limits and open items

- See [README file handling and limits](../../README.md#file-handling-and-limits) for user-facing caveats.
  Payload I/O buffers are fixed. `load_manifest` parses buffered JSON into an in-memory `Manifest` before validation.
  With no explicit manifest file-size cap, many chunk records or unusually large values can consume substantial memory.
- A Windows force merge can refuse a genuinely unused ordinary long name inside the bundle on raw error 3.
  The owner accepted the non-Windows `canonicalize` fallback coverage gap.
  [Step 4B evidence](EVIDENCE.md#step-4b-cross-platform-evidence-2026-12-02)
- Default-output root evidence is injection-only. Windows trailing-dot and trailing-space handling and concurrent
  bundle-path replacement during resolution remain limits. [Default-output evidence](EVIDENCE.md#default-output-correction-planning-2026-12-02)
- `load_manifest` treats any existing file as a manifest. When verifying a nonempty bundle, pass its directory
  because `verify_bundle` joins chunk names onto the original argument.
- Open coverage includes watcher-thread timing, interactive terminal rendering,
  real signal delivery and handler-install failure, closed stdout and bundle preservation after stdout failure.
  Other open coverage includes the three surplus-counter overflow paths, zero-byte free-space, and Windows verify
  symlinks. Details and narrower historical gaps are in the [archive](EVIDENCE.md).
- Later cleanup ideas include `rfind` in `extract_filename`, shared chunk naming and test file-reading helpers,
  a shared occupied-temp message and `.gitattributes` for LF. Online storage design is deferred beyond the
  local v1 scope. [Historical open items](EVIDENCE.md#open-items) · [Storage direction](EVIDENCE.md#post-core-product-direction-2026-11-26)

## Task 8 CLI handoff

- Split defaults to the input’s parent via `safe_parent` (`.` for bare names). Explicit `--output` selects the bundle
  parent. Merge passes output and force to core. Test omitted output, existing directory, exact file,
  overwrite refusal and forced replacement.
- Verify accepts a bundle directory. Metadata distinguishes an existing non-directory from a missing path.
  Verify and merge display `error: Invalid argument: Bundle path must be a directory: <path>` and exit 2 for
  existing files. Missing input and other filesystem errors exit 1.
- Parse before installing the signal handler. Split defaults to 500 MiB. Clap accepts whole MiB and uses
  checked multiplication to `u64` bytes. Zero gives `chunk size must be at least 1 MiB`. Overflow gives
  `chunk size is too large`. Test 1 MiB and the adjacent conversion limits 17592186044415 (fits) and
  17592186044416 (overflows). For clap errors assert exit 2, empty stdout and the exact application fragment
  where applicable. Test bad flag, nonnumeric size and successful help separately.
- Unit-test `exit_code(&Result<(), ChunkerError>) -> i32`: success 0, `InvalidArgument` 2, `Cancelled` 130,
  other errors 1. Preserve typed core errors and print their display once with `error: ` except cancellation.
  The handler owns both spec §4.8 notices. First press sets the token, second force-exits 130. Test both without
  signals or timing. Setup uses `anyhow`. Installation failure exits 1 before filesystem work, with stderr
  `error: Could not set up Ctrl+C handling, so nothing was started. Reason: <cause>`.
- Success stdout is one newline-terminated line: `Created bundle: <bundle path>`, `Merged file: <destination path>`
  or `Verified bundle: <bundle path>`. Preserve core’s returned split/merge spelling and verify’s supplied path.
  Split adds `Reused chunks: <n>` only if `SplitSummary.reused_chunks > 0`.
- Progress uses terminal stderr. Piped success has empty stderr. Use cumulative `bytes_processed` including
  verified reused chunks, clamping display only. Empty operations draw no bar. Unit-test synthetic zero-total
  events to prevent `1/0`. Handle fallible setup without panic. Approved D8 option 1 uses `writeln!` on stdout/stderr
  handles and handles write results. Retain the AGENTS.md scan for in-scope Rust files.
- Use plan Task 8’s five files, private module unit tests, `cli/tests/cli_test.rs` via `CARGO_BIN_EXE_chunker`,
  and existing dependencies. The builder prompt includes Context7 with versioned official docs as fallback.
  The spec and plan govern behavior.
- Resume fixture: absolute `sample.bin` with 1 MiB of zeros then `0xA5`. Split at 1 MiB. Run 1 stdout is exactly
  `Created bundle: <bundle path>\n`. Delete only `part-0001.chk` and keep the manifest. Repeat the same command.
  Run 2 stdout is exactly `Created bundle: <bundle path>\nReused chunks: 1\n`. Derive the path from the fixture.
  Both runs exit 0 with empty stderr. Use `File::open` and `read_to_end` to confirm restored bytes exactly `[0xA5]`.
  Zero-byte split also prints only the first line.

## Evidence

- [Step 4B evidence](EVIDENCE.md#step-4b-cross-platform-evidence-2026-12-02)
- [Full audit and decision record](EVIDENCE.md)

## Facts I could not verify

- The non-Windows `canonicalize` fallback remains unexercised; see the Step 4B evidence above.
- Decisions present only in chat cannot be verified from the repository.

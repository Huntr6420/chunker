<!--
Read AGENTS.md and docs/superpowers/STATUS.md. Then run git log --oneline -5 and git status. Tell me the current task, what is verified, and the next three actions. Do not write anything until I confirm.
-->

# Chunker status

## Last updated

2026-12-02. Pre-Task 10 audit Steps 1, 2, 3 and 4A are complete at
`81add65`, `eb5952c`, `38c24d4` and `b3e6409`. Step 4B review and verification
are complete. The owner accepted retaining the unexercised fallback as a known
limit. The owner committed Step 4B at `80ad2dd` and fast-forwarded local `main`.
GitHub rejected the direct push because `main` requires a pull request with one
approving review. Remote integration remains pending.

## Current state

- Task 1 committed at `cc4c173` (workspace, toolchain, dependencies).
- Task 2 committed at `d2000f5`, with filename tests added in `68ed3ed`.
- Task 3 committed at `c0710eb` (manifest validation and atomic writes).
- Task 4a committed at `63045af` (streaming and test helpers).
- Task 4b committed at `aa49813` (streaming split). Plan commits `289d887`
  and `ac5a68d` record its decisions and follow-up requirements.
- Task 5 committed at `8f14246` (checkpointed split resume) and merged into `main`.
- Task 6 committed at `14ec3de` (verify) and is on `main`.
- Codex found the Task 6 review findings closed. Antigravity reported a passing
  Cargo gate with 30 verify tests. Codex independently checked formatting,
  whitespace, the forbidden-pattern scan, and all four final file hashes.
- The agreed test and mutation conventions were added to `AGENTS.md` in
  `8d7ab45`.
- Task 7 (merge) is committed at `ef75cdb`. The hard-link data-loss finding is closed.
- Task 8 (CLI) is committed at `e3628b2` after the Windows review.
- Split and manifest temp-file hardening is committed at `7512db7`.
- The Task 9 README is committed at `1ee6405`. Codex ran the Windows gate
  (199 tests passed) and the release build. Running the README's PowerShell
  blocks verbatim produced the documented output and matching SHA-256 hashes.
  A separate resume run reused two chunks, rebuilt the missing third chunk with
  its original bytes verified by SHA-256, and passed bundle verification.
- The builder's gate and demo logs are archived at `D:\backup\task9-readme.log`
  and `D:\backup\chunker-demo.log`. Each copy matches its original SHA-256.
- At the last transfer check, GitHub and `D:\backup\chunker.bundle` both had
  `main` at `0120473` (Task 7 status). Task 8 is available in this local
  checkout. To transfer it via a folder copy, include the hidden `.git` folder.
  Cargo can rebuild the generated `target` folder.

## Decisions to remember

- Session handoff ownership and update rules are recorded in `AGENTS.md`.
- On 2026-11-26 the owner approved Codex as primary planner through v1.0.
  Codex maintains the roadmap, drafts each complete builder prompt, reviews
  the code and evidence, and is the sole documentation editor. Claude provides
  an optional second review. The owner approves behavior, each builder prompt,
  each handoff, and releases. Antigravity implements the approved prompt.
  The owner handles commits and fast-forward merges. Antigravity never commits.
- For every new step or task, use the five-choice planning rule in
  [AGENTS.md](../../AGENTS.md#drafting-prompts) before drafting the builder prompt.
- Per the owner's later instruction, provide a Claude context or handoff only
  when the owner explicitly requests one.
- Future builder evidence logs must record every command, its stdout and
  stderr, and its exit code immediately afterward. Preserve existing logs and
  report each final log's SHA-256.
- Follow "Test and mutation conventions" in `AGENTS.md` for prompt drafting,
  deterministic tests, mutation restoration, and the six report items.
- Errors found before cancellation is observed take precedence. Once manifest save returns `Ok`, never return `Cancelled` (see plan Task 4b, inherited by Task 5).
- Use PowerShell. Running PowerShell syntax in `cmd` can create junk files in the repository root.

## Pre-Task 10 audit decisions (2026-11-25)

- Step 1 aligned split cleanup and spec §4.5 on exact filenames. Orphan cleanup
  may delete only the exact name produced by `format!("part-{index:04}.chk")`
  for an index at or above the existing threshold. Stale-temp cleanup may
  delete those exact chunk names with `.tmp` appended at any index, plus
  `manifest.json.tmp`. Four digits is a minimum width. Preserve lookalikes.
  Before the fix, Codex observed split deleting a scratch file named `part-9.chk`.
  The two new regression tests failed before the fix. All four mutations failed
  at the intended assertions and the restored source hashes matched. Codex
  independently passed formatting, Clippy, the scan and all 201 Windows tests.
- Step 2 makes split cleanup propagate directory-open and entry-iteration
  errors. Both helpers select eligible filenames before inspecting metadata.
  A missing bundle directory returns an error. If a selected entry disappears
  during inspection or removal, cleanup continues. First-time split still
  creates its bundle directory before cleanup.
- Codex independently replayed all eight Step 2 mutations. Each exact test
  failed at its intended assertion and the production hash matched after each
  restore. The restored Windows gate passed formatting, Clippy, and all 208
  workspace tests. The evidence logs are `step2.log` and `step2-replay.log`;
  the replay includes the Cargo build output. Iteration and metadata failures
  were exercised with injected errors.
- Add the CLI chunk counter required by the plan. Display core index zero as
  chunk one and keep the empty-file display free of a chunk number.
- Step 3 uses no-follow metadata at both overwrite checks. Without force,
  merge refuses an occupied destination even when it is a dangling file
  symlink. In the Windows reproduction, forced merge replaced the link itself
  and preserved the state of the target. Step 3 leaves forced merge unchanged.
  Antigravity's final Windows gate passed formatting, Clippy and 211 tests.
  Codex verified the log, source hashes, both mutation failures and the three
  symlink test completion markers. A simulated Windows access-denied probe
  failed visibly. Directory links, Linux/macOS, non-NotFound destination
  inspection errors, natural capability skips and the check-to-rename race
  remain unverified. The SHA-256-verified evidence copies are
  `D:\backup\step3-repro.log`, `D:\backup\step3.log` and
  `D:\backup\step3-followup.log`.
- Step 4A blocks direct path matches only. With `--force`, merge refuses a
  resolved output matching the current bundle's manifest or a listed chunk.
  Without `--force`, an existing member deliberately keeps the old
  `DestinationAlreadyExists` message. Its “Use --force to overwrite.” advice
  is awkward for a member because forced merge also refuses it.
  The recorded Windows gate passed formatting, Clippy and all 215 tests.
  Linux and macOS remain untested. Evidence logs: `step4a.log` and
  `step4a-followup.log`.
- Step 4B remains open for hard links, symlinks, `..` components, letter-case
  variants and short names.
  On 2026-11-28 the owner approved protecting the directory entry that a
  forced merge would replace. Follow the actual directory's name lookup
  behavior. Preserve ordinary overwrites into a separate folder reached
  through a symlink or junction. Both Windows controls passed on main at
  `4a6dc94` with the bundle also behind a link. The output matched the source,
  member hashes stayed unchanged and verify passed. Forced merges onto
  aliased member entries were not exercised in that investigation.
  For new Windows symlink tests only a capability probe returning OS error
  1314 permits a skip. After a successful probe, fixture errors fail the
  test. Windows junction tests must run. Require discriminating mutation
  evidence for alias tests and identify any filesystem-dependent gaps.
- Step 4B remains open. Both ASCII-case symlink controls passed. The Windows
  release reproduction then showed forced merge through the listed chunk's
  8.3 name returning success and replacing the listed link. Verification
  failed with OS error 2. Replacing the unlisted link through its 8.3 name
  left verification passing. The target bytes survived both runs.
- A scratch-only Rust probe using `FindFirstFileW` and `FindClose` returned
  the stored name of each link for its short name, and the stored spelling
  for the listed link's long and uppercase names. The missing leaf returned
  `NotFound` (OS error 2). Both links and the target hash were preserved.
  On 2026-11-28 the owner approved production `unsafe` specifically for the
  Step 4B Windows-only helper that uses `FindFirstFileW` to read the stored
  directory entry name and `FindClose` to release the search handle.
  The owner separately approved keeping the existing test-only `unsafe` block
  in `find_close_called_once_on_valid_handle`. It writes a fake search result
  so the unit test can verify that the valid handle is closed exactly once.
  The builder prompt requires separate owner approval before handoff.
- The owner approved combining five choices in the Step 4B draft: reject
  wildcards in the final filename only; compare trailing-dot and trailing-space
  lookup with rename before implementation; cover short names of regular
  members and both symlink controls; test lookup errors and search-handle
  cleanup; prove refusal order, cleanup and each reachable new guard by
  mutation. The owner split the work into two rounds. Round A compares suffix
  lookup and rename on scratch regular-file and listed/unlisted symlink fixtures,
  then stops for review regardless of the result. Round B gets a separate
  guard prompt after review of Round A.
- On 2026-11-30 the owner approved five Round B follow-up items before
  commit: restore literal wildcard output names on non-Windows, test lookup
  error routing through the production guard, mutate each Windows wildcard
  character check independently, complete handle-close and interior-NUL
  evidence, and run the restored gate with unavailable platforms identified.
  The reviewed Windows Round B gate reported 243 passes; the distinct-case
  fixture was unavailable. Reuse the existing Round A evidence.
- The follow-up Windows gate reported 245 passes. All six targeted follow-up
  mutations failed as intended and their restores matched. The non-Windows
  wildcard control was unexecuted and the distinct-case fixture was unavailable.
- Codex confirmed that a bundle with the stored spelling `Part-0000.chk`
  verifies on the reviewed Windows filesystem. The owner approved tests for
  mixed-case stored chunk and manifest names, directory-aware member lookup,
  preservation of the distinct-entry control, targeted mutation evidence,
  and the restored gate. The reviewed implementation refuses mixed-case stored
  chunk and manifest destinations. The saved mixed-case gate reported 248
  Windows passes; MC1-MC3 each failed the intended exact test with matching
  restore hashes. The original pre-fix failures were builder-reported but are
  missing from the saved log and have not been reconstructed.
- The test-only mixed-case follow-up closes both remaining test gaps. Tests
  exercise different stored names and NotFound on the canonical-name probe,
  with exact lookup paths, harmless output destinations and bundle preservation.
  The real mixed-case fixtures probe case behavior inside the bundle before
  renaming members; only the expected NotFound permits reporting unavailable.
  Codex inspected source and verified source/log hashes and saved results.
  MG1 and MG2 each ran one test and failed as intended, with matching restores
  and separate build directories. The saved Windows gate reports 250 passes,
  formatting and Clippy success, and a clean scoped scan. Codex did not rerun
  this gate. The distinct-case control was unavailable; Linux/macOS remain
  unexecuted. Opening log sections omit some command text and individual exit
  codes; mutation commands and final gate results are identified.
- Step 4B remains open. The scratch long-path investigation recorded 76 cases:
  44 helper successes and 32 failures, all raw Windows error 3. In all 32
  failures, the guard allowed merge and bundle verification changed from
  passing to failing. Codex inspected the harness, unchanged guard diff and
  SHA-256-verified log without rerunning it. The exact universal boundary is
  unproven: short-relative length counts retained `.` components. The log
  omitted some commands/exit codes, full hashes, directory output and exact
  verification errors. The harness deleted a fixed Temp folder before and
  after use; whether it deleted only files it created remains unverified.
  On 2026-12-01 the owner approved all five revised scratch-investigation choices:
  unchanged guard logic with scratch-only logging; resolved lengths below 248,
  248-259 and 260 or greater, absolute/relative and short-relative inputs;
  case/dot/space/8.3 spellings and read-only LongPathsEnabled recording; fresh
  disposable fixtures per case and completion of all cases before review;
  complete external command/output/exit-code logs with SHA-256. The scratch
  investigation is complete, with the limitations above.
- On 2026-12-01 the owner approved all five revised fail-closed fix choices:
  only raw error 2 permits absence in either Windows guard lookup; all other
  errors become contextual Io with the original ErrorKind and underlying
  cause preserved. No path rewriting, new unsafe/dependency or non-Windows
  behavior change. Cover real absolute/relative/short-relative long paths,
  short absent success, error-3 long absent refusal inside the bundle, long
  outside output success, and verbatim member refusal versus distinct suffixed
  entry success. Record real pre-fix outcomes; mutate both lookups separately,
  with real tests where reachable and injection-only coverage identified.
  Require the full gate, complete logs and unique preserved scratch folders.
- The builder implemented the Windows rule at both lookups. Codex reviewed
  the source and preserved fixtures, reran nine focused tests, and checked
  formatting, whitespace and the scoped scan. The builder's saved Windows
  gate reports 261 passes, including an unavailable distinct-case control;
  Linux/macOS execution remains unverified. Five targeted mutation runs
  failed as intended with matching restores. Error-3 mutation coverage for
  the second lookup is injection-only. The pre-fix relative run stopped at
  its first case; it did not reach the final short-relative fixture. The log
  omits some helper commands, exit codes and full fixture hashes.
- Verified v1 limit: a forced merge to a genuinely unused ordinary long name
  inside the bundle was refused on the reviewed Windows host when lookup
  returned raw error 3. Raw error 2 is the approved absence result.
- Commit held for three test corrections: demonstrate the short-relative
  temp-file check can see a known file at the actual destination; establish
  the real lookup code independently for the absent-output control; build
  expected error text from fixture inputs, including the known synthetic
  message for a no-code error. Keep the reviewed `merge.rs` SHA-256 at
  `F0C291B1F1C42EB49988AF1CB1B830C5242DABBCD67E29544F61EC7C03EAAA19`.
  The follow-up builder prompt requires owner approval before execution.
- The review follow-up verified all eight relative temp-file marker readbacks,
  the real long-absent error-3 refusal, and the independent error-message
  assertion with a targeted scratch mutation. The owner approved removal of
  the duplicate `unsafe` Win32 wrapper from the integration tests. Codex
  verified that the cleanup removed only the duplicate probe and its dependent
  test, preserved both as scratch evidence, and kept the injected error-code
  tests. The production hash and five approved `unsafe` sites matched. A
  fresh Windows gate reported 260 passes with the distinct-case control
  unavailable. Both junction tests passed.
- On 2026-12-01 commit was held for a separate non-Windows finding. Source review found that
  an exact stored mixed-case name can be accepted before checking whether the
  canonical member name selects that same directory entry. macOS reproduction
  was pending. The owner approved covering exact stored and alternate spellings
  for regular-file and symlink chunks and manifests, preserving distinct case
  entries and separate hard-link names, and keeping the Windows code and all
  approved `unsafe` sites as reviewed. Require real Linux build, Clippy and
  test results and real macOS before-and-after results on case-insensitive
  storage. Identify injection-only coverage separately. A limited early CI run
  is an option if either host is unavailable. The owner controls that run and
  approves the builder prompt separately.
- The dedicated relative-path child test passed alone. In the builder's
  targeted M3 replay, reverting to raw path comparison made the child accept
  the listed chunk destination; the exact test failed with exit 101.
  The restored scratch source and test hashes matched the working-tree files.
  The recorded Windows gate passed formatting, Clippy and workspace tests
  (231 reported passed). The distinct-case control reported its fixture
  unavailable on this filesystem. These results predate the short-name fix.
- Evidence under the user's local Temp directory, verified by SHA-256:
  - `step4b_fail_closed_ea114ef7fd494a96af2f4d5191f6f9dc/step4b-fail-closed.log` — `97DE7837C13EB25A9CC13B1230603BF8A89C652C51E60AB0182D69A2B0E911E9`
  - `step4b_long_paths_67aafb65fda844859ada90ae893accb0/step4b-long-paths.log` — `0B49973DAA1414A48C15A2776BC1D89BDE563764E5F7DF3D60B3D00E4B9DB559`
  - `step4b-mixed-case.log` — `25EF11EC973C6219C3234262D51440FBD75536E0360A0EA797BA789CD15BC0AA`
  - `step4b-mixed-case-gaps.log` — `AEFE4EEDDD1B04A11A5CF632B098E859DD3E5ABB3C9402D23CE0BA902AF66D3B`
  - `step4b-identity-and-relative.log` — `1A8E932751DC350362BEEA3360614EE19C44FC9B857768785271654ABD655070`
  - `step4b_severity_b867ea2bae7149fcad43398c9bd7d5ea/step4b-severity.log` — `EE9A24C7691D2DF26D4D35A2DBAE58A042674C8D372B7D3632E3502284EC6CF2`
  - `step4b_spike_183ea84b75fc413ca478859debb059ed/step4b-spike.log` — `7DAE8EB3B2C0474C98A4226E1627B486B5DC519AC0791BB4EF8019771144C4D1`
- The default-output bug is separate from Step 4B. On Windows, with the original
  moved aside, `merge .` from the bundle restored inside it, and `merge ..`
  from its child restored inside the child. Both returned 0. Both should
  restore beside the bundle.
- For v1, document memory use for huge manifests and the absence of an explicit
  manifest-size cap. The approved scope for this item is documentation only.

## Step 4B cross-platform evidence (2026-12-02)

- Reviewed temporary CI commit `52a0944628932f2de56a0b6a07e4a6ae5f64d920`,
  parent `5e057f7e4a12bffeac2e727b238447d4ed226d6e`, tree
  `336895ee0b31ce7638829519286275ce716bc246`, in
  [run 46526040021](https://github.com/Huntr6420/chunker/actions/runs/46526040021).
  Both jobs passed. Codex matched the downloaded ZIPs to GitHub's artifact
  digests and replayed the reviewed checker against both with exit 0.
- Linux and fixed-snapshot macOS each passed formatting, workspace build,
  test compilation, Clippy and workspace tests with `--no-fail-fast`.
  Cargo and capture exits were all 0. Each workspace reported 240 passes;
  those counts include filesystem-dependent early returns described below.
- Both exact directory-symlink tests on each Unix host ran one test, reported
  one pass and their exact completion marker, and had no skip diagnostic.
  This closes the earlier setup failure caused by removing a Unix directory
  symlink with `remove_dir`. Both Windows exact tests also completed in the
  reviewed preparation log. The local and CI test helpers have the same fix.
- All eight macOS spelling cases ran individually before and after the fix,
  with case-insensitivity confirmed in every fixture and no skips. Six
  before-fix runs reproduced the unwanted overwrite; the two alternate-spelling
  symlink controls refused it. All eight fixed-snapshot cases refused it.
  Linux's distinct-case/hard-link and literal-wildcard controls passed.
- Unrelated workspace skips were visible: Linux had eleven case-insensitive
  checks return early on its case-sensitive filesystem; macOS had two
  case-sensitive controls return early. The Windows distinct-case fixture
  was unavailable in the reviewed Windows gates. A skip is not execution
  evidence for the corresponding guard.
- Windows evidence includes the reviewed full gates and the preparation gate
  after the Unix helper fix. The fail-closed long-path limit still applies:
  Windows permits absence only for raw error 2. A genuinely unused ordinary
  long name inside the bundle was refused when lookup returned raw error 3.
  Error-3 mutation coverage at the second lookup remains injection-only.
- On 2026-12-02 Codex ran `cargo fmt` and
  `cargo clippy --workspace --all-targets -- -D warnings`, both exit 0.
  The sandboxed workspace test stopped at two junction-fixture setup failures
  (`mklink /J` access denied). The approved unsandboxed `cargo test --workspace`
  rerun passed, exit 0, with 260 reported passes including the unavailable
  distinct-case fixture. Both junction tests printed their completion markers.
  Full output is in local Temp file
  `step4b-final-windows-2727d4064f2c440384f12548b90581fb.log`, SHA-256
  `3744754174DB935200ED5573B7DFA71F7643BB2B9408F59252FF42C4209986C7`.
- The local production blob equals CI's fixed source exactly:
  `bc1011e9812b7634b521a44034d2116f9c93dfc7`. The local branch has no CI files.
  The CI test copy adds mandatory per-fixture case probes and replaces two
  grouped tests with eight independent cases, helper functions and completion
  markers. Fixture names and seeds differ as part of that reviewed isolation.
- The non-Windows `canonicalize` fallback remains unexercised. On 2026-12-02
  the owner explicitly accepted keeping it with that runtime coverage gap
  documented as a known limit in this file and README. Both reviewers supported
  that decision. A realistic
  example is a regular `output.bin` inside the bundle addressed as `OUTPUT.BIN`
  on case-insensitive APFS: lookup succeeds, the exact spelling is absent from
  the listing, and neither spelling is a canonical member name. The branch
  runs and should allow the unrelated destination. Unicode normalization
  variants of an unrelated filename can also satisfy these conditions on APFS.
  This is source-based reasoning, not a runtime reproduction or
  evidence that the fallback protects an additional canonical bundle member.
  [Apple APFS filename rules](https://developer.apple.com/library/archive/documentation/FileManagement/Conceptual/APFS_Guide/FAQ/FAQ.html)
- The earlier scratch long-path harness used a fixed Temp folder. Whether
  its cleanup removed only files created by that harness remains unverified.
  The old CI launcher also created scratch commit `07211d7` against the
  owner-only commit rule; its log stopped before push. The owner subsequently
  created and pushed the reviewed `52a0944` tree.
- Raw archives are preserved in Downloads. Linux `step4b-linux-logs(1).zip`
  SHA-256 is `CDC4AE30F34406B02224884A7E66F25CA6DA47FEF1204BE05B5CACEF07CDDD1B`.
  macOS `step4b-macos-logs(1).zip` SHA-256 is
  `D18F77D807A32F8B5021B88A3430510CB229146DFB75168A431F4BF8B59F2F31`.
- The owner committed Step 4B at `80ad2dda01c609677079d10da866e0b42ac5e131`
  and fast-forwarded local `main` to it. The final Windows gate passed and the
  owner accepted the fallback limitation. Live GitHub `main` remains at
  `102cca5`, ten commits behind local `main`. The direct push was rejected.
  Repository ruleset `28055331` requires a pull request and one approving
  review for `main`; the earlier direct-push instructions omitted this check.
  The owner must choose the PR integration route before remote integration.
  Keep the temporary CI branch until integration and evidence references are
  checked; it can then be deleted separately. The default-output bug is the
  next task, with five choices before its builder prompt.

## Post-core product direction (2026-11-26)

- The owner wants an online storage pipeline after the local core is reliable.
  Users choose where to store a bundle. Examples discussed include multiple
  Google Drive accounts and services such as Bunkr or Pixeldrain. Provider
  support, implementation order, and the release milestone are still open.
- The pipeline should upload chunks, maintain a record of where they are
  stored, retrieve them later, and use the core to verify and merge the file.
  The future design must address interrupted transfers, missing or corrupt
  remote chunks, and what the user can recover if a storage location is lost.

## Task 7 approved decisions

- With no explicit output, place the validated original filename beside the
  bundle. Merge accepts a bundle directory.
- Add a hidden reader/writer seam for merge streaming and hashing. The public
  wrapper owns the output file and its finalization.
- Merge and verify tests share `BoundedReader` in `core/tests/common/mod.rs`.
- After each expected payload, probe once for surplus. Keep the existing
  `SizeMismatch` message and report the observed count as a lower bound.
  If the probe finds surplus, the size error takes precedence over cancellation.
- Check cancellation at public and seam entry, at the top of payload read
  iterations, and immediately before rename, after sync, close, and the no-force
  destination recheck. Return success after a successful rename.
- Report a missing output parent as `Io(NotFound)` before checking space or
  opening a temporary file. An empty merge creates an empty output and emits
  no progress events.
- Check space for the full original size with zero reusable bytes and zero
  overhead. The spec and Task 7 plan record these decisions.
- Merge opens `<destination>.tmp` with `create_new(true)` and arms its cleanup
  guard only after the open succeeds. A refused open writes no bytes, deletes
  nothing, and leaves both the occupied temp entry and the destination untouched.
- For `AlreadyExists`, the full displayed message is
  `I/O error: Temporary file already exists: <tmp path>. If it is a leftover from an earlier run, remove it and retry.`
  Other open errors retain the OS error. A directory at the temp path returned
  `PermissionDenied` on the reviewed Windows checkout.

## Task 7 review results

- Codex independently ran the restored gate on Windows. Formatting and Clippy
  passed, and all 171 workspace tests passed, including 43 merge and 30 verify tests.
- Antigravity's saved mutation results record 37 single-test failures across
  34 mutations. Codex independently replayed eight single-test runs for rows
  21, 25, 32, 33, and 34, verifying the restored production hash after each run.
  Use the saved mutation diagnostics and the independent gate result. The pasted
  report misstated the row 20 failure (one progress event) and several split test names.
- Coverage gaps include any Linux run, a symlink at the merge temp path, the
  effect of removing `sync_all` or `guard.disarm()`, the checked-add overflow
  path, and bundle metadata errors other than `NotFound`.

## Task 8 CLI handoff

- Split defaults to the input's parent via `safe_parent` (`.` for a bare name).
  An explicit `--output` selects the parent of the bundle. Merge passes output
  and force through to core. Test omitted output, an existing directory and an
  exact file path, plus overwrite refusal and forced replacement.
- Verify accepts a bundle directory. Use metadata to distinguish an existing
  non-directory from a missing path. For an existing file, verify and merge
  both display `error: Invalid argument: Bundle path must be a directory: <path>`
  and exit 2. A missing input or other filesystem error exits 1.
- Parse arguments before installing the signal handler. Split defaults to
  500 MiB. Its clap parser accepts whole MiB and converts to `u64` bytes with
  checked multiplication. Zero gives `chunk size must be at least 1 MiB`;
  conversion overflow gives `chunk size is too large`. Test 1 MiB and the
  adjacent conversion boundaries 17592186044415 (fits) and 17592186044416
  (overflows). For clap errors assert exit 2, empty stdout and the exact
  application-authored fragment where applicable. Test a bad flag, nonnumeric
  size and successful help separately.
- Unit-test `exit_code(&Result<(), ChunkerError>) -> i32`: success 0,
  `InvalidArgument` 2, `Cancelled` 130, other errors 1. Preserve typed core
  errors and print their display once with the `error: ` prefix, except for
  cancellation. The signal handler owns both notices from spec §4.8. The first
  press sets the token; the second force-exits 130. Test both decisions without
  signals or timing. Use `anyhow` for setup. Handler installation failure exits
  1 before filesystem work and prints this line to stderr:
  `error: Could not set up Ctrl+C handling, so nothing was started. Reason: <cause>`.
- On success, stdout gets `Created bundle: <bundle path>`, `Merged file:
  <destination path>` or `Verified bundle: <bundle path>`, each on one line
  with a trailing newline. Use core's returned split/merge path and the supplied
  verify path, preserving their spelling. Split adds `Reused chunks: <n>` on
  a second line only if `SplitSummary.reused_chunks > 0`.
- Progress goes to terminal stderr. Piped success has empty stderr. Set the
  bar to cumulative `bytes_processed`, including verified reused chunks.
  Clamp display values only. Empty operations draw no bar; unit-test a
  synthetic zero-total event to guard against displaying `1/0`. Handle
  fallible progress setup without panicking. D8 option 1 was approved: use
  `writeln!` with stdout/stderr handles and handle write results. Keep the
  existing AGENTS.md scan for all in-scope Rust files.
- Use the five files listed in plan Task 8, private module unit tests and
  `cli/tests/cli_test.rs` for real-binary tests via `CARGO_BIN_EXE_chunker`.
  Use the existing dependencies. Put Context7 guidance in the builder prompt
  with versioned official docs as fallback. The spec and plan govern behavior.
- Resume fixture: give the binary an absolute input path to `sample.bin`
  containing 1 MiB of zeros followed by `0xA5`. Split at 1 MiB. Run 1 must
  print exactly `Created bundle: <bundle path>\n`. Delete only
  `part-0001.chk`, leaving the manifest in place for run 2. Run the same
  command again. Expect exactly `Created bundle: <bundle path>\nReused chunks: 1\n`.
  Derive the path from the fixture, require exit 0 and empty stderr both times,
  and use `File::open` plus `read_to_end` to check the restored chunk is exactly
  `[0xA5]`. A zero-byte split also prints only the first line.

## Task 8 review and next steps

- The follow-ups closed the review findings. The Ctrl+C test observes the
  cancellation token during the first notice write, pre-cancelled verify
  returns before path validation, and cancellation reporting writes zero
  diagnostic bytes. Real-binary tests check full application diagnostics.
  Progress initialization uses `get_or_insert_with`, and successful split,
  merge, and verify all use the private exit-code mapper through `report_result`.
- Codex independently ran the restored Windows gate in a scratch copy. All 197
  workspace tests passed (171 core, 17 CLI unit, 9 CLI integration). The
  forbidden-pattern scan was clean. Codex replayed row 1 with a fresh build
  directory. The real-binary zero-byte split test received exit 1 instead of 0
  when the mapper was mutated. The restored hash matched the reviewed source.
- After the merge, Codex reran all 26 CLI tests on Windows (17 unit, 9
  integration). The audit confirmed the exact §4.8 notices, per-test signal
  state, and production stderr terminal detection. The code commit contains
  exactly five CLI files. The Cargo manifests, lockfile, and `core/` match the
  Task 8 baseline.
- At `384a8ad`, the merge and verify setup splits check exit 0, the full
  success line including its newline, and empty stderr. The comment in
  `report_result` now explains why a diagnostic write failure is ignored.
- Both strengthened tests passed before mutation. Changing `Created bundle:`
  to `Created bundlee:` made each fail at its new stdout assertion. The log
  records both restore hashes and 199 passing workspace tests on Windows.
  Codex independently passed all nine CLI integration tests. The stderr checks
  passed in normal runs. Fresh build directories were builder-reported.
  The archived evidence at `D:\backup\cli-leftovers.log` matches the original
  log's SHA-256.
- Live rendering in an interactive terminal remains unverified. Unit tests
  cover terminal gating, zero totals, and progress clamping.
- The Task 8 evidence record is archived at `D:\backup\task8-followup.log`
  and `D:\backup\task8-followup2.log`. Both copies match the SHA-256 hashes
  of the original captured logs in `%TEMP%`. The pasted report blocks contain
  incorrect test names.
- Carry these five verification gaps into Task 11 CI and final review work.
  Linux/macOS execution, real signal delivery, real handler-install failure,
  a real closed stdout, and bundle preservation after a stdout failure.
  The three core surplus-counter overflow sites also lack fixtures.

## Split and manifest temp-file hardening review

- Codex approved the five-file change at `7512db7`. Split still
  removes recognized stale temp files at startup. Both writers use
  `create_new(true)` and arm cleanup only after a successful open.
- Codex independently passed formatting check, Clippy, and all 199 workspace
  tests on Windows. All six mutation replays failed at the intended
  assertions, and the restored source hashes matched. The evidence record
  for this hardening task is the captured log at `D:\backup\tmp-hardening.log`.
  Its SHA-256 matches the original. The scan found the same 12 pre-existing
  hits as the baseline.
- T2 checks the platform's error and preservation of the directory and its
  marker. On Windows both opens returned `PermissionDenied`, so T2 also
  passed before the fix. The six mutation runs use T1 and T3. The directory
  open result may differ on Linux.
- `read_file_content` is duplicated in three test files. A later cleanup
  could move it to `core/tests/common/mod.rs`. The occupied-temp refusal
  message is also duplicated in merge, split, and manifest save. A shared
  helper for that message remains a later idea.
- Linux/macOS, a read-only occupied temp file, and a temp file appearing
  after split startup cleanup outside the controlled T1 fixture remain
  unverified.

## Known limits for the README (Task 9)

- Concurrent splits into the same bundle are unsupported (see plan Task 9).
- Some legal Linux filename characters are rejected for Windows compatibility.
  Filesystem filename length limits also apply (see plan Task 9).
- Merge without `--force` has a small race between the final existence check
  and rename (see plan Tasks 7 and 9). The Task 7 review note on rename says
  only that replacement behavior depends on the platform.
- I/O buffers are fixed. Manifest metadata grows with the number of chunks,
  so there is no fixed ceiling on total memory (spec rev 2 §2).
- Non-UTF-8 paths are rejected.
- `load_manifest` treats any existing file path as a manifest. For nonempty
  bundles, pass the bundle directory to `verify_bundle`, which joins chunk
  names onto the original argument.
- If cancellation is observed after surplus bytes are seen during verification,
  `SizeMismatch` reports the byte count observed so far. That count is a lower
  bound on the stream length.
- The parent directory is not synced after rename.
- Watcher-thread cancellation tests depend on timing and must be rechecked on Linux CI.
- `source_n != chunk_n` in the verification loop is an equivalent mutant (slice comparison covers it).
- Zero-byte free-space check is untested.

## Open items

- Consider using `rfind` in `extract_filename`.
- The chunk name format `part-{:04}.chk` appears in several places. Consider
  using a shared helper later.
- Verification has no Windows symlink test.
- Add Linux/macOS CI (see plan Task 11) and a `.gitattributes` with `* text=auto eol=lf`.

## Future (not in v1)

- After the chunker is built, add a storage layer across multiple Google Drive
  accounts. Split files, upload each chunk to an account with free space, and
  record where it lives so chunks can later be downloaded and rejoined.
  Defer design and implementation until after the chunker is built.

## Facts I could not verify

- The non-Windows `canonicalize` fallback remains unexercised; see the Step 4B evidence above.
- Decisions present only in chat cannot be verified from the repository.

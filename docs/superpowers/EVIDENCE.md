<!--
Read AGENTS.md and docs/superpowers/STATUS.md. Then run git log --oneline -5 and git status. Tell me the current task, what is verified, and the next three actions. Do not write anything until I confirm.
-->

# Chunker verification evidence

## Snapshot from 3 December 2026

2026-12-03. Pre-Task 10 audit Steps 1, 2, 3 and 4A are complete at `81add65`, `eb5952c`, `38c24d4` and `b3e6409`.
Step 4B passed review and verification with an accepted fallback coverage gap. PR #1 merged `80ad2dd` and its notes
(`28622e6`) at `0efaaff`, where local `main` and `origin/main` agree. The default merge-output correction
passed Windows review and reached GitHub `main` at `0b3a249`, with verification notes at `3ddcdc6`.

## Early task closeouts

- Task 1 (workspace, toolchain, dependencies) `cc4c173`. Task 2 `d2000f5`, plus filename tests `68ed3ed`.
- Task 3 (manifest validation, atomic writes) `c0710eb`. Task 4a (streaming, test helpers) `63045af`.
- Task 4b (streaming split) `aa49813`. Plan commits `289d887` and `ac5a68d` record decisions and follow-ups.
- On `main`, Task 5 (checkpointed split resume) `8f14246` and Task 6 (verify) `14ec3de`.
- Codex confirmed Task 6 findings were closed and independently checked formatting, whitespace, the forbidden-pattern scan
  and all four final file hashes. Antigravity reported a passing Cargo gate with 30 verify tests.
- Agreed test/mutation conventions added to `AGENTS.md` at `8d7ab45`.
- Task 7 (merge) `ef75cdb` closed the hard-link data-loss finding. Task 8 (CLI) `e3628b2` followed Windows review.
- Split and manifest temp-file hardening `7512db7`.
- Task 9 README `1ee6405`. Codex passed the Windows gate (199 tests) and release build, ran the README PowerShell
  blocks verbatim, and confirmed documented output and matching SHA-256 hashes. A separate resume reused two
  chunks, rebuilt the missing third with SHA-256-matching bytes, and passed bundle verification.
- Builder gate and demo copies at `D:\backup\task9-readme.log` and `D:\backup\chunker-demo.log` match the original SHA-256 hashes.
- At the last transfer check, GitHub and `D:\backup\chunker.bundle` had `main` at `0120473` (Task 7 status).
  Task 8 is available locally. Include the hidden `.git` in a folder transfer. Cargo rebuilds `target`.

## Decisions to remember

- `AGENTS.md` records handoff ownership, update rules and [five-choice planning](../../AGENTS.md#drafting-prompts)
  before drafting prompts for each new step or task. Its “Test and mutation conventions” cover drafting,
  deterministic tests, mutation restoration and six report items.
- On 2026-11-26 the owner approved Codex as primary planner through v1.0 and sole docs editor. Codex maintains
  the roadmap, drafts complete builder prompts, and reviews code and evidence. The owner approves behavior,
  prompts, handoffs and releases, and handles commits and fast-forward merges. Antigravity implements approved
  prompts and never commits. Claude is an optional second reviewer. Supply Claude context or handoffs only on
  explicit owner request.
- Builder logs must record each command, stdout, stderr and immediate exit code. Preserve existing logs and
  report each final log’s SHA-256.
- Errors found before cancellation is observed take precedence. Once manifest save returns `Ok`, never return
  `Cancelled` (plan Task 4b, inherited by Task 5).
- Use PowerShell. Running its syntax in `cmd` can create junk files in the repository root.

## Pre-Task 10 audit decisions (2026-11-25)

- Step 1 aligned split cleanup with spec §4.5. Delete orphans only at or above the existing index threshold and
  only if named exactly by `format!("part-{index:04}.chk")`. Stale cleanup accepts those exact names plus `.tmp`
  at any index, and `manifest.json.tmp`. Four digits is minimum width. Preserve lookalikes. Before the fix, Codex
  saw split delete a scratch `part-9.chk`. Both new regressions failed pre-fix. All four mutations failed at their
  intended assertions with matching restore hashes. Codex independently passed Windows formatting, Clippy,
  the scan and all 201 tests.
- Step 2 propagates split cleanup directory-open and iteration errors. Both helpers select eligible names before
  metadata inspection. A missing bundle errors. An eligible entry disappearing during inspection/removal is skipped.
  First-time split creates the bundle before cleanup.
- Codex independently replayed all eight Step 2 mutations. Each exact test failed at its intended assertion
  and each restore matched the production hash. Restored Windows formatting, Clippy and all 208 workspace
  tests passed. `step2.log` and `step2-replay.log` hold the evidence, with Cargo build output in the replay.
  Iteration and metadata errors were injected.
- Add the plan’s CLI chunk counter. Display index zero as chunk one. Omit the chunk number for empty files.
- Step 3 uses no-follow metadata at both no-force overwrite checks, refusing even a dangling file symlink.
  Forced merge behavior stayed unchanged. On Windows it replaced the link and preserved the target’s state.
  Antigravity’s final Windows gate passed formatting, Clippy and 211 tests. Codex verified the log, source
  hashes, both mutation failures and all three symlink completion markers. A simulated Windows access-denied
  probe failed visibly. Unverified: directory links, Linux/macOS, non-NotFound destination inspection errors,
  natural capability skips and the check-to-rename race. SHA-256-verified copies: `D:\backup\step3-repro.log`,
  `D:\backup\step3.log` and `D:\backup\step3-followup.log`.
- Step 4A refuses direct resolved output matches to the current bundle’s manifest or listed chunks under `--force`.
  Without force, an existing member deliberately retains `DestinationAlreadyExists`. Its “Use --force to overwrite.”
  advice is awkward because force also refuses members. The recorded Windows gate passed formatting, Clippy and 215
  tests. Linux/macOS were untested. Logs: `step4a.log` and `step4a-followup.log`.
- Step 4B initially covered open hard-link, symlink, `..`, case and short-name issues. On 2026-11-28 the owner
  approved protecting the entry forced merge would replace, following the actual directory’s lookup rules and
  preserving overwrites into separate folders reached through a symlink or junction. Both Windows controls
  passed on main at `4a6dc94` with the bundle also behind a link. Output matched source, member hashes stayed
  unchanged and verify passed. Forced merges onto aliased members were untested. New Windows symlink tests may
  skip only on probe OS error 1314. After probe success, fixture errors fail the test. Windows junction tests must
  run. Require mutations that distinguish alias guards and identify filesystem-dependent gaps.
- Both ASCII-case symlink controls passed while Step 4B was open. A Windows release build then merged through the
  listed chunk’s 8.3 name successfully, replaced the listed link and broke verification with OS error 2.
  Replacing the unlisted link by its 8.3 name preserved verification. The target bytes survived both runs.
- A scratch Rust `FindFirstFileW`/`FindClose` probe returned stored spellings for each link’s short name and the
  listed link’s long and uppercase names. A missing leaf returned `NotFound` (OS error 2). Both links and the
  target hash survived. On 2026-11-28 the owner approved production `unsafe` for the Windows-only helper’s
  `FindFirstFileW` stored-name lookup and `FindClose` handle release. The owner separately approved the existing
  test-only `unsafe` in `find_close_called_once_on_valid_handle`, which writes a fake search result to assert
  exactly one close of a valid handle. The builder prompt requires separate handoff approval.
- The owner combined five Step 4B choices: reject wildcards only in the final filename, compare trailing-dot/space
  lookup with rename before implementation, cover short names of regular members and both symlink controls,
  test lookup errors and handle close, and mutate refusal order, cleanup and each reachable new guard. Round A
  compares suffix lookup and rename on scratch regular-file and listed/unlisted symlink fixtures, then stops
  for review regardless of outcome. Round B requires a separate guard prompt after Round A review.
- On 2026-11-30 the owner approved five pre-commit Round B follow-ups: restore non-Windows literal wildcard
  outputs, test errors through the production guard, mutate each Windows wildcard check independently, complete
  handle-close and interior-NUL evidence, and run the restored gate with unavailable platforms identified.
  The reviewed Windows Round B gate reported 243 passes and an unavailable distinct-case fixture. Reuse
  Round A evidence.
- The Windows follow-up reported 245 passes and six intended mutation failures with matching restores.
  The non-Windows wildcard control was unexecuted and the distinct-case fixture unavailable.
- Codex confirmed that a bundle with stored `Part-0000.chk` verifies on the reviewed Windows filesystem. The owner approved
  tests for mixed-case stored chunk/manifest names, directory-aware member lookup, the retained distinct-entry
  control, targeted mutations and the restored gate. The reviewed implementation refuses mixed-case stored
  chunk and manifest destinations. Saved gate: 248 Windows passes. MC1-MC3 failed their intended exact tests
  with matching restores. Builder-reported pre-fix failures are absent from saved logs and remain unreconstructed.
- The test-only mixed-case follow-up closed both gaps: different stored names and NotFound on canonical-name
  lookup, with exact lookup paths, harmless destinations and preserved bundles. Real fixtures probe case
  behavior inside the bundle before renaming members. Only expected NotFound permits reporting unavailable.
  Codex inspected source and verified source/log hashes and saved results. MG1 and MG2 each ran one test
  and failed as intended, with matching restores and separate build directories. The saved Windows gate
  reported 250 passes, formatting, Clippy and a clean scoped scan. Codex did not rerun it. Distinct-case was
  unavailable and Linux/macOS unexecuted. Opening log sections omit some commands and individual exit codes.
  Mutation commands and final gate results are identified.
- While Step 4B was open, scratch long-path testing found 44 helper successes and 32 failures in 76 cases.
  All failures returned raw Windows error 3, allowed merge and changed verification from pass to fail.
  Codex inspected the harness, unchanged guard diff and SHA-256-verified log without rerunning. The universal
  boundary remains unproven because short-relative lengths count retained `.` components. The log omits
  some commands/exit codes, full hashes, directory output and exact verification errors. The harness deleted
  a fixed Temp folder before and after use. Whether it deleted only its own files is unverified. On 2026-12-01
  the owner approved all five revised scratch choices: unchanged guard plus scratch logging, resolved lengths
  below 248, 248-259 or 260 and above and absolute/relative/short-relative inputs, case/dot/space/8.3 spellings with
  read-only LongPathsEnabled recording, fresh disposable fixtures and all cases completed before review, and
  full external command/output/exit-code logs with SHA-256. The investigation is complete with the above limits.
- On 2026-12-01 the owner approved five revised fail-closed choices. Only raw error 2 means absence at either
  Windows lookup. Other errors become contextual Io preserving ErrorKind and cause. No path rewriting, new
  unsafe code/dependency or non-Windows behavior change. Cover real absolute/relative/short-relative long
  paths, short absent success, long absent error-3 refusal inside the bundle, long outside success, and verbatim
  member refusal versus distinct suffixed-entry success. Record real pre-fix results and mutate both lookups
  separately, using real fixtures where reachable and labeling injection-only evidence. Run the full gate
  with complete logs and unique preserved scratch folders.
- Builder implemented the Windows rule at both lookups. Codex reviewed source and preserved fixtures, reran nine
  focused tests, and checked formatting, whitespace and the scoped scan. The recorded Windows gate reported
  261 passes including the unavailable distinct-case control. Linux/macOS execution remained unverified then.
  Five targeted mutations failed as intended with matching restores. The second lookup’s error-3 mutation was
  injection-only. The pre-fix relative run stopped at its first case before the final short-relative fixture.
  The log lacks some helper commands, exit codes and full fixture hashes.
- Verified v1 limit: Windows forced merge refused a genuinely unused ordinary long name inside the bundle
  on raw lookup error 3. Only raw error 2 establishes absence.
- Commit held for three test fixes: prove the short-relative temp check sees a known file at the actual
  destination, independently establish the absent-output control’s real lookup code, and build expected
  errors from fixture inputs, including the synthetic no-code message. Preserve reviewed `merge.rs` SHA-256
  `F0C291B1F1C42EB49988AF1CB1B830C5242DABBCD67E29544F61EC7C03EAAA19`.
  The follow-up prompt requires owner approval before execution.
- Follow-up verified all eight relative temp marker readbacks, real long-absent error-3 refusal and independent
  error text via a targeted scratch mutation. The owner approved deleting the duplicate integration-test
  `unsafe` Win32 wrapper. Codex verified only the duplicate probe and dependent test were removed, both preserved
  in scratch and the injected error-code tests retained. Production hash and five approved `unsafe` sites
  matched. Fresh Windows gate: 260 reported passes, distinct-case unavailable, both junction tests passed.
- On 2026-12-01 a separate non-Windows finding held the commit. Source review showed that an exact stored
  mixed-case name could be accepted before checking whether the canonical member name selects the same entry.
  macOS reproduction was pending. The owner approved exact and alternate spellings for regular-file and
  symlink chunks/manifests, preserving distinct case entries, separate hard-link names, Windows code and all
  approved `unsafe` sites. Require real Linux build/Clippy/tests, real macOS before/after results on
  case-insensitive storage, and separate injection-only coverage. If either host is unavailable, the owner
  may authorize limited early CI and separately approves the builder prompt.
- The dedicated relative-path child test passed alone. Builder’s targeted M3 replay restored raw path
  comparison, letting the child accept a listed chunk destination. The exact test failed with exit 101.
  Restored scratch source and test hashes matched the worktree. The recorded Windows formatting/Clippy/test
  gate reported 231 passes and an unavailable distinct-case fixture. These results predate the short-name fix.
- Evidence under the user's local Temp directory, verified by SHA-256:
  - `step4b_fail_closed_ea114ef7fd494a96af2f4d5191f6f9dc/step4b-fail-closed.log` — `97DE7837C13EB25A9CC13B1230603BF8A89C652C51E60AB0182D69A2B0E911E9`
  - `step4b_long_paths_67aafb65fda844859ada90ae893accb0/step4b-long-paths.log` — `0B49973DAA1414A48C15A2776BC1D89BDE563764E5F7DF3D60B3D00E4B9DB559`
  - `step4b-mixed-case.log` — `25EF11EC973C6219C3234262D51440FBD75536E0360A0EA797BA789CD15BC0AA`
  - `step4b-mixed-case-gaps.log` — `AEFE4EEDDD1B04A11A5CF632B098E859DD3E5ABB3C9402D23CE0BA902AF66D3B`
  - `step4b-identity-and-relative.log` — `1A8E932751DC350362BEEA3360614EE19C44FC9B857768785271654ABD655070`
  - `step4b_severity_b867ea2bae7149fcad43398c9bd7d5ea/step4b-severity.log` — `EE9A24C7691D2DF26D4D35A2DBAE58A042674C8D372B7D3632E3502284EC6CF2`
  - `step4b_spike_183ea84b75fc413ca478859debb059ed/step4b-spike.log` — `7DAE8EB3B2C0474C98A4226E1627B486B5DC519AC0791BB4EF8019771144C4D1`
- Separate default-output bug on Windows with the original moved aside: `merge .` from the bundle restored inside it.
  `merge ..` from its child restored inside the child. Both exited 0 and should restore beside the bundle.
- At this stage, the owner approved documenting uncapped manifest memory use. The later
  [manifest size cap](#manifest-size-cap-pr-6) superseded that limit on `main`.

## Step 4B cross-platform evidence (2026-12-02)

- Both jobs passed in [run 46526040021](https://github.com/Huntr6420/chunker/actions/runs/46526040021).
  Reviewed temporary commit `52a0944628932f2de56a0b6a07e4a6ae5f64d920`, parent
  `5e057f7e4a12bffeac2e727b238447d4ed226d6e`, tree `336895ee0b31ce7638829519286275ce716bc246`.
  Codex matched both ZIPs to GitHub artifact digests and replayed the reviewed checker (exit 0 for both).
- Linux and fixed-snapshot macOS passed formatting, workspace build, test compilation, Clippy and workspace
  tests with `--no-fail-fast`. All Cargo/capture exits were 0. Each reported 240 passes including early returns.
- Both exact directory-symlink tests on each Unix host ran one test, passed with their exact completion marker
  and had no skip diagnostic. Using the correct Unix symlink cleanup closed the `remove_dir` setup failure.
  Both exact Windows tests completed in the reviewed preparation log. Local and CI helpers share the fix.
- All eight macOS spelling cases ran individually before and after the fix, with case-insensitivity confirmed in
  every fixture and no skips. Before the fix, six overwrote and two alternate-spelling symlink controls refused.
  Afterward, all eight refused. Linux distinct-case/hard-link and literal-wildcard controls passed.
- Unrelated workspace skips: eleven Linux case-insensitive checks on case-sensitive storage, two macOS
  case-sensitive controls, and the Windows distinct-case fixture. Skips provide no guard execution evidence.
- Windows evidence includes the reviewed full gates and preparation gate after the Unix helper fix. The long-path
  limit remains: only raw error 2 establishes absence, and raw error 3 caused refusal for a genuinely unused ordinary
  long name inside the bundle. Second-lookup error-3 mutation coverage is injection-only.
- On 2026-12-02 Codex ran `cargo fmt` and `cargo clippy --workspace --all-targets -- -D warnings` (both exit 0).
  Sandboxed workspace tests stopped at two junction setup failures (`mklink /J` access denied). The approved unsandboxed
  `cargo test --workspace` rerun exited 0 with 260 reported passes, including the unavailable distinct-case fixture.
  Both junction tests printed completion markers. Full output in local Temp:
  `step4b-final-windows-2727d4064f2c440384f12548b90581fb.log`, SHA-256
  `3744754174DB935200ED5573B7DFA71F7643BB2B9408F59252FF42C4209986C7`.
- Local production and fixed CI source share blob `bc1011e9812b7634b521a44034d2116f9c93dfc7`. The local branch has no
  CI files. CI adds mandatory per-fixture case probes and replaces two grouped tests with eight independent cases,
  helpers and completion markers. Reviewed fixture isolation also changes fixture names and seeds.
- On 2026-12-02 the owner accepted retaining the unexercised non-Windows `canonicalize` fallback, with its runtime gap
  documented here and in README. Both reviewers agreed. Source-based example on case-insensitive APFS: `OUTPUT.BIN`
  looks up an unrelated regular `output.bin` inside the bundle, the exact spelling is absent from the listing, and
  neither spelling names a canonical member. The fallback runs and should allow it. Unicode normalization variants
  of unrelated names can also qualify. Runtime behavior and additional canonical-member protection remain unproven.
  [Apple APFS filename rules](https://developer.apple.com/library/archive/documentation/FileManagement/Conceptual/APFS_Guide/FAQ/FAQ.html)
- The scratch long-path harness used a fixed Temp folder. Whether it removed only its own files remains unverified.
  The old CI launcher violated the owner-only commit rule with `07211d7`. Its log stopped before push. The owner
  subsequently created and pushed the reviewed `52a0944` tree.
- Raw archives in Downloads (SHA-256):
  - Linux `step4b-linux-logs(1).zip` — `CDC4AE30F34406B02224884A7E66F25CA6DA47FEF1204BE05B5CACEF07CDDD1B`.
  - macOS `step4b-macos-logs(1).zip` — `D18F77D807A32F8B5021B88A3430510CB229146DFB75168A431F4BF8B59F2F31`.
- The owner committed Step 4B at `80ad2dda01c609677079d10da866e0b42ac5e131` and integration notes at `28622e6`.
  Ruleset `28055331` initially rejected the direct push because it required a PR and one approval. The solo owner
  set approvals to zero and retained the PR requirement, deletion protection and force-push protection.
  PR #1 merged at `0efaaff6874736b708e49dfaabc0081e08781355`, matching the `step-4b` tree and reviewed production
  blob. Local `main` and `origin/main` agree there. Step 4B is closed with the accepted limits. Temporary CI evidence
  is archived and referenced. Branch deletion requires separate owner authorization.

## Default-output correction planning (2026-12-02)

- Five approved choices: clarify where omitted output lands, limit the fix to that path, use deterministic
  subprocess regressions for relative arguments, preserve validation/cancellation/protection order, and defer
  broad refactoring and new alias-placement policies. The spec and plan require placement beside the identified
  bundle directory, including `.` and `..`. README already agreed. The baseline still had the bug.
- Claude’s draft review required an analysis-only checkpoint before later owner approval for tests and implementation.
  The owner created `codex/fix-merge-default-output` from `0efaaff` with planner docs. Antigravity completed the read-only
  checkpoint: verify branch/spec, list every `safe_parent` caller, compare filesystem canonicalization, lexical
  normalization and a narrow resolver, and report symlink effects, Windows/macOS path spelling and no-parent
  roots before choosing. Any current-directory lookup belongs after manifest validation, during destination resolution.
- A temporary Rust probe found `parent(".")` and `parent("..")` empty, `parent("child/..")` equal to `child`,
  and `parent("../..")` equal to `..`. `safe_parent` substitutes `.` only for absent or empty parents. Rust discards
  the trailing dot component in `bundle/.`. Use these results for suffix detection. The probe left production and tests untouched.
- Approved narrow resolver: canonicalize when the final retained component is `CurDir` or `ParentDir`.
  Treat empty core input as `.` for destination resolution. Return and print the canonical absolute path for affected forms,
  including the Windows-only `\\?\` prefix when present. Keep ordinary path spelling. Roots with no parent require
  explicit `--output`. After manifest validation, reject literal roots without canonicalizing. Dot-component paths
  that resolve to a root still canonicalize before the no-parent check. Synthetic root evidence is injection-only.
- Preserve the original kind and cause of any canonicalization error as `ChunkerError::Io`. An invalid manifest must
  win before resolver invocation. A valid manifest must surface the distinctive injected error and leave no output or
  temp file. The gate required stopping before edits if no existing seam could inject the failure, identifying the exact
  function and call site, and proposing a minimal `cfg(test)` seam for separate approval.
- Antigravity reported no suitable seam and stopped before edits or Cargo. Codex confirmed the report against
  `core/src/merge.rs`: manifest validation at line 499, omitted-output resolution at 504, member hook at 542,
  and streaming hook at 587. The owner approved the private resolver callback and two in-file ordering tests.
- Known limits: Windows trailing-dot and trailing-space trimming, and concurrent changes to the bundle path between
  manifest validation and canonicalization. Check `C:.` in Rust source or documentation and label untested platform
  outcomes as reasoning only.
- Antigravity implemented the resolver and private test hook. OpenCode identified the literal-root route issue.
  Codex identified the exact-spelling assertion and mutation gaps, then found a non-Windows `unused_mut` in the
  new root test. Follow-ups separated the root route, used raw path comparisons and three independent spelling
  controls, and made the root fixture slices immutable. The production route and final test-only correction
  are included in `0b3a249`.
- Codex reran Windows formatting, Clippy and the workspace suite before commit. All exited 0, with 278 reported
  passes, one case-sensitive control returning early, and all three junction fixtures completing. The scoped scan
  and diff check were clean. An isolated non-Windows fixture compile passed with warnings denied. Linux/macOS
  workspace runs and runtime root behavior remain unverified. Synthetic root tests are injection-only.
- Codex checked the saved follow-up logs: the pre-fix root test and four follow-up mutation runs failed at their
  intended assertions, with matching production restore hashes. The final portability mutation replay also failed
  as intended and restored the reviewed source. Codex inspected the logs without replaying the mutations.
  Original implementation raw mutation logs were not retained.
- Verified local Temp evidence (SHA-256):
  - `default_out_followup_72611a78c97a4145826884b6f8413d51/followup.log` — `8FFE9D1A791BE6E81E7D03B0D6C3CC4590F23D447C0F1B86403A464E1A05137D`
  - `default_out_followup_72611a78c97a4145826884b6f8413d51/followup_final.log` — `8E5FEF12B46A7CE34E7DD5E31B79DFE76D7E63EF5A2FF40F49348557661044EA`
  - `portability_fix_56f2118c7880492aa3e1c4bfc8fba80a/portability_fix.log` — `78EFECDAB8F412DA57939E5722569FD4B1BDD515D92F9E7A2E682D76D5AB1936`
- On 2026-12-03 the owner reported disabling the PR requirement and authorized a direct push. GitHub `main`
  accepted the fast-forward from `0efaaff` to `3ddcdc6`, including the fix at `0b3a249`.
  Commit `0ecc990` records the direct integration.

## Post-core product direction (2026-11-26)

- After the local core is reliable, add online storage where users choose bundle locations. Options discussed:
  multiple Google Drive accounts, Bunkr or Pixeldrain. Provider support, order and release milestone remain open.
- Upload chunks, record their locations, retrieve them, and use core to verify and merge. Design for interrupted
  transfers, missing/corrupt remote chunks and what users can recover if a location is lost.

## Task 7 approved decisions

- Merge accepts a bundle directory. Omitted output puts the validated original filename beside the bundle.
- A hidden reader/writer seam handles streaming and hashing. The public wrapper owns the output and finalization.
  Merge/verify tests share `BoundedReader` in `core/tests/common/mod.rs`.
- Probe once for surplus after each expected payload. Preserve the `SizeMismatch` message and report the observed
  count as a lower bound. Surplus size errors win over cancellation.
- Check cancellation at public/seam entry, each payload read iteration’s start, and right before rename after sync,
  close and the no-force destination recheck. Successful rename returns success.
- Report a missing output parent as `Io(NotFound)` before checking space or opening temp. Empty merges create
  an empty file and emit no progress. Check space for the full original size with zero reuse and overhead
  (spec and plan Task 7).
- Open `<destination>.tmp` with `create_new(true)`, then arm cleanup only on success. An open refusal writes
  and deletes nothing, leaving the occupied temp entry and destination untouched.
- `AlreadyExists` displays
  `I/O error: Temporary file already exists: <tmp path>. If it is a leftover from an earlier run, remove it and retry.`
  Other open errors preserve the OS error. A temp-path directory returned `PermissionDenied` on reviewed Windows.

## Task 7 review results

- Codex independently passed restored Windows formatting, Clippy and all 171 workspace tests (43 merge, 30 verify).
- Saved evidence records 37 single-test failures across 34 mutations. Codex replayed eight single-test runs for
  rows 21, 25, 32, 33 and 34, verifying each production restore hash. Use the saved diagnostics and independent
  gate. The pasted report misstated row 20’s failure (one progress event) and several split test names.
- Gaps: Linux, merge temp-path symlink, removing `sync_all` or `guard.disarm()`, checked-add overflow, and bundle
  metadata errors other than `NotFound`.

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

## Task 8 review and next steps

- Follow-ups closed the findings. The Ctrl+C test sees cancellation during the first notice write. Pre-cancelled
  verify returns before path validation. Cancellation reporting writes zero diagnostic bytes. Binary tests check
  full application diagnostics. Progress initializes via `get_or_insert_with`. Successful split, merge and verify
  use the private exit mapper via `report_result`.
- Codex independently passed the restored Windows scratch gate (197 tests: 171 core, 17 CLI unit, 9 CLI
  integration) and clean scan. Codex replayed row 1 in a fresh build directory. The mutated mapper gave the
  real-binary empty split exit 1 instead of 0. Restore hash matched.
- After merge, Codex passed all 26 Windows CLI tests (17 unit, 9 integration), confirming exact §4.8 notices,
  per-test signal state and production stderr terminal detection. The commit changes exactly five CLI files.
  Cargo manifests, lockfile and `core/` match the Task 8 baseline.
- At `384a8ad`, merge/verify setup splits assert exit 0, the full success line with newline and empty stderr.
  A `report_result` comment explains why diagnostic write failure is ignored.
- Both strengthened tests passed before mutation and failed at their new stdout checks when `Created bundle:`
  became `Created bundlee:`. Log records both restore hashes and 199 Windows passes. Codex independently passed
  all nine CLI integration tests. Stderr checks passed in normal runs. Builder reported fresh build directories.
  `D:\backup\cli-leftovers.log` matches the original SHA-256.
- Interactive terminal rendering remains unverified. Unit tests cover terminal gating, zero totals and clamping.
- `D:\backup\task8-followup.log` and `D:\backup\task8-followup2.log` match captured `%TEMP%` originals by SHA-256.
  Pasted reports contain incorrect test names.
- Carry five gaps into Task 11 CI/final review: Linux/macOS execution, real signal delivery, real handler-install
  failure, real closed stdout and bundle preservation after stdout failure. All three core surplus-counter
  overflow sites also lack fixtures.

## Split and manifest temp-file hardening review

- Codex approved the five-file change at `7512db7`. Split still removes recognized stale temp entries at startup.
  Both writers use `create_new(true)` and arm cleanup only after successful open.
- Codex independently passed Windows formatting check, Clippy and all 199 workspace tests. All six mutation
  replays failed at intended assertions with matching restore hashes. `D:\backup\tmp-hardening.log` holds the
  captured evidence and matches the original SHA-256. Scan repeated the baseline’s 12 existing hits.
- T2 checks the platform error and preserves the directory and marker. Both Windows opens returned
  `PermissionDenied`, so T2 also passed pre-fix. Six mutation runs use T1/T3. Linux directory-open behavior may differ.
- Later ideas: move `read_file_content` from three test files into `core/tests/common/mod.rs` and share the
  occupied-temp refusal message duplicated in merge, split and manifest save.
- Unverified: Linux/macOS, read-only occupied temp and a temp file appearing after split startup cleanup
  outside controlled T1.

## Known limits for the README (Task 9)

- Concurrent splits into one bundle are unsupported (plan Task 9).
- Windows compatibility rejects some legal Linux filename characters. Filesystem name-length limits apply (plan Task 9).
- No-force merge has a small final existence-check-to-rename race (plan Tasks 7 and 9). Task 7’s rename note
  only says replacement is platform-dependent.
- At Task 9, chunk payload buffers were fixed and `load_manifest` parsed the manifest into memory without
  a file-size cap. [PR #6](#manifest-size-cap-pr-6) later capped the JSON on `main`. Parsed records still
  occupy memory.
- Non-UTF-8 paths are rejected.
- `load_manifest` treats any existing file as a manifest. Pass a directory for nonempty `verify_bundle` inputs
  because it joins chunk names onto the original argument.
- If verification observes cancellation after surplus, `SizeMismatch` gives the observed byte count, a stream-length lower bound.
- Rename leaves the parent directory unsynced.
- Watcher-thread cancellation tests rely on timing. Recheck on Linux CI.
- `source_n != chunk_n` in the verification loop is an equivalent mutant because slice comparison covers it.
- Zero-byte free-space check is untested.

## Open items

- Consider `rfind` in `extract_filename` and a shared helper for repeated `part-{:04}.chk`.
- Verification lacks a Windows symlink test.
- Interactive progress rendering, real signal delivery and handler-install failure, closed stdout
  and bundle preservation after stdout failure, and all three surplus-counter overflow paths lack direct coverage.
- Watcher-thread timing remains relevant to older tests. The zero-byte case was stabilized in [PR #8](#zero-byte-split-cancellation-stabilization-pr-8).
- Later cleanup ideas include shared test file-reading helpers, a shared occupied-temp diagnostic, and
  `.gitattributes` with `* text=auto eol=lf`. [Task 11](#task-11-ci-and-final-review-2026-12-03) added Linux and macOS CI.

## Future (not in v1)

- Defer design and implementation until Chunker is built. A storage layer would split files, upload chunks
  across Google Drive accounts with free space, and record locations for later download and reassembly.

## Facts I could not verify

- The non-Windows `canonicalize` fallback remains unexercised; see the Step 4B evidence above.
- Decisions present only in chat cannot be verified from the repository.

## Task 10 efficiency and stress validation (2026-12-03)

- Deliverables committed at `c72850a`. Final reviewed worktree SHA-256: `core/tests/stress_round_trip_test.rs`
  `6064541830CEE9668AE18368236BE17B195C1CA4123E925D05F2F4095099BD59` and `scripts/task10-benchmark.ps1`
  `E06238E5DA328DD7EE7042719B1F81887F7CB3D6F3BFE8DC8F3D0571472A767D`.
- Windows 11 Pro x64 build 26300, Rust and Cargo 1.85.0, `D:\` NTFS on CT500P3SSD8 NVMe, 4,096-byte allocation
  units. The matrix precheck saw 157,809,909,760 bytes free and required 42,949,672,960 bytes (40 GiB).
- The saved opt-in release run restored and streamed-compared 10,737,418,240 bytes across 21 chunks
  in 150.66 seconds. Artifact generation and comparison were part of the correctness test, outside the
  CLI benchmark. Codex verified the saved log and did not repeat the large run.
- The release CLI hash was `4157B12BBA80ABB9F80F8D480E081DD16AD137D1D7B90A2A8B5F6B7A76666566`.
  The initial matrix ran five cases with three repeats and separate timed split, verify and merge calls.
  Method B used a fresh Windows Job Object per call. The metric is `PeakProcessMemoryUsed`. OS cache was
  unmanaged. Throughput is payload MiB per elapsed second, including CLI work. It is specific to this host.
- Across 1, 4 and 10 GiB at 500 MiB per chunk, peak process memory was nearly flat in these runs. At fixed
  4 GiB, raising chunk count from 9 to 4,096 raised median peak by about 0.66–0.80 MiB across commands.
  This is a whole-process observation. The experiment did not isolate manifest allocations or explain
  throughput variation. Resume timing, synthetic manifests, cold-cache and Linux/macOS runs were deferred.
- Codex matched the original evidence hashes, matched the 45 raw CSV/JSON records, and recomputed throughput
  and medians. The original harness did not retain exact per-call arguments or stdout/stderr. Seeds match
  the original formula by source comparison. The original matrix log did not record seed values.
- Follow-up logs show incremental per-call evidence, a preserved exit-2 row excluded from aggregates, finite
  timeout validation, out-of-root cleanup refusal with unchanged outside markers, and rejection of a populated
  evidence directory. The first automatic-directory proof had blank paths. The replacement proof records two
  distinct absolute directories and exit 0 for both runs. Codex verified all ten files in those directories.
  The follow-ups used small fixtures. They did not rerun the matrix or stress test.
- Codex independently ran the normal Windows gate before commit. Formatting, Clippy and tests exited 0.
  Cargo reported 278 passes, one ignored stress test and one case-sensitive control that returned early
  within the pass count. All three junction fixtures completed. The scoped scan returned exit 1 with no matches.

### Recorded commands and evidence

The smoke and matrix invocations below used the initial harness, which allowed a shared evidence directory.
Use a fresh or empty directory per invocation with the final harness.

```powershell
cargo build --release -p cli
pwsh -NoProfile -ExecutionPolicy Bypass -File scripts/task10-benchmark.ps1 -Mode Smoke -OutputDir "C:\Users\datey\AppData\Local\Temp\task10_evidence_ce0efdba577049a38f5663a79c4e5891"
pwsh -NoProfile -ExecutionPolicy Bypass -File scripts/task10-benchmark.ps1 -Mode Matrix -OutputDir "C:\Users\datey\AppData\Local\Temp\task10_evidence_ce0efdba577049a38f5663a79c4e5891"
cargo test --release -p chunker-core --test stress_round_trip_test -- --ignored --nocapture
cargo fmt
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

Local Temp evidence references and verified SHA-256:

| Folder | File | SHA-256 |
|---|---|---|
| `task10_evidence_ce0efdba577049a38f5663a79c4e5891` | `smoke.log` | `D07645AC103D6FCFF60D65D7F6B4DD42F18855D7113B5B7F99D88E9545D12558` |
| Same | `matrix.log` | `5AF880976D714FCACF482EC512E764A6E821F60107F2BC3A200B4F231F893372` |
| Same | `raw_runs.csv` | `22C8D07C1B5EABF1E84B018AB74AA43218211F2892DC501D4A60CE4F0AE05889` |
| Same | `raw_runs.json` | `531B97B2710E1E57C7B7CA8373CE056B23CF2B70E0BCC2F123597A864AA909E8` |
| Same | `summary.csv` | `EA6DFF149B08C6EE6019A5D741A83A1720FCBF9D28BAE4C5E7B5F29387913B0E` |
| Same | `gate_final.log` | `183EBCAD27A2AFF9E327498E9005E0C571CF3690DF275D546024FAFBB4AEF0C1` |
| `task10_followup_evidence_c94ad3a48c4d435089ce2b40ad2bd7e3` | `followup_demo.log` | `BC36A4512E968BB25FBAE6CB8263290B9E21AB9055E14EADA8DB440E7E8171AC` |
| `task10_followup_evidence_9a9594cf5f544d44aaa62aa3322349e3` | `followup_proof.log` | `2995FAEAEF45764CE6D778B9883F96DE523452EA82FD7742D30467A1B0FD340C` |
| Same | `followup_gate.log` | `4332486960321EB05BA52FD4EBF3F589A5410AF1AD578A8449775CA3399C3AD0` |
| `task10_autodir_proof_22a7d3977705422ba5fbb28103890f7c` | `autodir_uniqueness_proof.log` | `1F0855E1629B3324CE1FC427B73AEEFAD6409A25E6071D7C9DA56491F40F62A0` |

The release closeout audit could not locate the original `followup_demo.log` to recheck its recorded SHA-256.
The later harness proof, gate and automatic directory uniqueness logs were available and matched the hashes above.
The Windows 10 GiB round-trip and benchmark results have separate saved evidence.

### Original benchmark rows in execution order

```csv
"RunOrder","CaseName","InputBytes","InputGiB","ChunkMiB","ChunkCount","Repeat","Operation","ExitCode","ElapsedSeconds","ThroughputMiBs","PeakProcessMemoryBytes","PeakProcessMemoryMiB"
"1","1GiB_500MiB","1073741824","1","500","3","1","split","0","1.514648","676.065","3948544","3.766"
"2","1GiB_500MiB","1073741824","1","500","3","1","verify","0","0.699612","1463.668","1810432","1.727"
"3","1GiB_500MiB","1073741824","1","500","3","1","merge","0","1.343489","762.195","1843200","1.758"
"4","1GiB_500MiB","1073741824","1","500","3","2","split","0","1.530712","668.97","3964928","3.781"
"5","1GiB_500MiB","1073741824","1","500","3","2","verify","0","0.673128","1521.255","1806336","1.723"
"6","1GiB_500MiB","1073741824","1","500","3","2","merge","0","1.335313","766.862","1826816","1.742"
"7","1GiB_500MiB","1073741824","1","500","3","3","split","0","1.560929","656.02","3944448","3.762"
"8","1GiB_500MiB","1073741824","1","500","3","3","verify","0","0.674655","1517.812","1794048","1.711"
"9","1GiB_500MiB","1073741824","1","500","3","3","merge","0","1.293519","791.639","1826816","1.742"
"10","4GiB_500MiB","4294967296","4","500","9","1","split","0","5.80948","705.054","3964928","3.781"
"11","4GiB_500MiB","4294967296","4","500","9","1","verify","0","2.66053","1539.543","1822720","1.738"
"12","4GiB_500MiB","4294967296","4","500","9","1","merge","0","4.707137","870.168","1875968","1.789"
"13","4GiB_500MiB","4294967296","4","500","9","2","split","0","5.7354","714.161","3948544","3.766"
"14","4GiB_500MiB","4294967296","4","500","9","2","verify","0","2.475534","1654.593","1835008","1.75"
"15","4GiB_500MiB","4294967296","4","500","9","2","merge","0","10.365827","395.145","1855488","1.77"
"16","4GiB_500MiB","4294967296","4","500","9","3","split","0","15.271011","268.221","3960832","3.777"
"17","4GiB_500MiB","4294967296","4","500","9","3","verify","0","3.498125","1170.913","1835008","1.75"
"18","4GiB_500MiB","4294967296","4","500","9","3","merge","0","9.450299","433.425","1835008","1.75"
"19","4GiB_16MiB","4294967296","4","16","256","1","split","0","17.306841","236.669","3985408","3.801"
"20","4GiB_16MiB","4294967296","4","16","256","1","verify","0","4.373584","936.532","1847296","1.762"
"21","4GiB_16MiB","4294967296","4","16","256","1","merge","0","10.641847","384.896","1880064","1.793"
"22","4GiB_16MiB","4294967296","4","16","256","2","split","0","15.618404","262.255","3969024","3.785"
"23","4GiB_16MiB","4294967296","4","16","256","2","verify","0","4.464526","917.455","1888256","1.801"
"24","4GiB_16MiB","4294967296","4","16","256","2","merge","0","9.324587","439.269","1916928","1.828"
"25","4GiB_16MiB","4294967296","4","16","256","3","split","0","17.824057","229.802","3981312","3.797"
"26","4GiB_16MiB","4294967296","4","16","256","3","verify","0","4.58128","894.073","1847296","1.762"
"27","4GiB_16MiB","4294967296","4","16","256","3","merge","0","16.00273","255.956","1884160","1.797"
"28","4GiB_1MiB","4294967296","4","1","4096","1","split","0","64.96233","63.052","4653056","4.438"
"29","4GiB_1MiB","4294967296","4","1","4096","1","verify","0","3.524052","1162.298","2662400","2.539"
"30","4GiB_1MiB","4294967296","4","1","4096","1","merge","0","36.594405","111.93","2703360","2.578"
"31","4GiB_1MiB","4294967296","4","1","4096","2","split","0","19.945666","205.358","4730880","4.512"
"32","4GiB_1MiB","4294967296","4","1","4096","2","verify","0","3.475685","1178.473","2666496","2.543"
"33","4GiB_1MiB","4294967296","4","1","4096","2","merge","0","11.099767","369.017","2691072","2.566"
"34","4GiB_1MiB","4294967296","4","1","4096","3","split","0","37.081442","110.46","4648960","4.434"
"35","4GiB_1MiB","4294967296","4","1","4096","3","verify","0","3.289892","1245.025","2682880","2.559"
"36","4GiB_1MiB","4294967296","4","1","4096","3","merge","0","11.256718","363.872","2658304","2.535"
"37","10GiB_500MiB","10737418240","10","500","21","1","split","0","56.786684","180.324","3973120","3.789"
"38","10GiB_500MiB","10737418240","10","500","21","1","verify","0","15.562658","657.985","1835008","1.75"
"39","10GiB_500MiB","10737418240","10","500","21","1","merge","0","100.597705","101.792","1835008","1.75"
"40","10GiB_500MiB","10737418240","10","500","21","2","split","0","71.9656","142.29","3956736","3.773"
"41","10GiB_500MiB","10737418240","10","500","21","2","verify","0","6.912418","1481.392","1835008","1.75"
"42","10GiB_500MiB","10737418240","10","500","21","2","merge","0","82.779428","123.702","1871872","1.785"
"43","10GiB_500MiB","10737418240","10","500","21","3","split","0","56.42803","181.47","3981312","3.797"
"44","10GiB_500MiB","10737418240","10","500","21","3","verify","0","11.679518","876.749","1818624","1.734"
"45","10GiB_500MiB","10737418240","10","500","21","3","merge","0","66.203967","154.674","1830912","1.746"
```

## Task 11 CI and final review (2026-12-03)

- [Run 46967084853](https://github.com/Huntr6420/chunker/actions/runs/46967084853) was triggered by a push to
  `codex/task-11-ci` at `fdc96d1c7ae9abf535ed02abea73dd5ab189e68b`. All three hosted jobs passed Rust setup,
  formatting, Clippy with warnings denied, and workspace tests. Each checkout log recorded this SHA and each version
  check recorded `rustc 1.85.0`.
- The owner supplied four copies of `logs_127030636790.zip`. Each copy contained all three jobs, passed the ZIP integrity
  check, and had SHA-256 `06fb25459cf738f6d9d53d02b3a2cacc0a406984d580163e016c038a00301b55`.

| Runner | Cargo-reported passes | Explicit capability skips within those passes | Failed | Ignored |
| --- | ---: | --- | ---: | ---: |
| Windows | 278 | 1 distinct-case control | 0 | 1 |
| Ubuntu | 252 | 5 tests requiring case-insensitive filename lookup | 0 | 1 |
| macOS | 252 | 2 distinct-case controls | 0 | 1 |

- Windows logged `completed` and `ok` for `test_wrapper_forced_merge_refuses_junction_parent`,
  `test_wrapper_forced_merge_allows_junction_to_different_folder`, and `test_wrapper_default_output_intermediate_link_dotdot`.
  Ubuntu and macOS each logged `completed` and `ok` for `test_wrapper_default_output_intermediate_link_dotdot`,
  exercising the Unix symlink case. The 10 GiB stress test was the only ignored test on each runner.
- One macOS skip message says “on this Windows run.” The test runs across platforms and emits that text when the
  case-sensitivity probe cannot create a distinct uppercase entry. The checkout and runner logs identify macOS.
- The final review mapped all required `AGENTS.md` cases to existing tests. The production inspection confirmed fixed-size
  payload reads and shared `.tmp` appending for chunks, manifests, and merged outputs. The four-directory pattern scan
  exited 0 with 12 fixture reads and one source comment. The documented manifest-memory and filesystem limits,
  interactive terminal and real signal coverage gaps, and the accepted Step 4B fallback gap remain open.
- [PR #2](https://github.com/Huntr6420/chunker/pull/2) passed all three hosted jobs in
  [run 46969027445](https://github.com/Huntr6420/chunker/actions/runs/46969027445). The owner merged it into `main`
  at `0863a17077ce604ff37f37096ef7a83655f257b8`. The merged Git tree matched the validated branch at `fdc96d1`.
  GitHub reports success for all three jobs in the post-merge [main push run 46970330777](https://github.com/Huntr6420/chunker/actions/runs/46970330777).
  Fixture-level evidence above comes from the validation-branch run.
- The workflow uses `actions/checkout@v6` and workflow-level `contents: read`. The approved triggers were
  pushes to `main` and the Task 11 branch, and PRs targeting `main`. The pinned multi-platform Cargo gate
  kept the 10 GiB test opt-in and recorded filesystem capability skips.

## Step 5 recovery integration (2026-12-03)

- The owner opened [PR #5](https://github.com/Huntr6420/chunker/pull/5) from `step5-local-recovery` at
  `9d85befc9704ef4c6ea7f9089bef04260e1d2ddf`. The PR changes only `core/src/lib.rs`,
  `core/src/recovery.rs`, and `core/tests/recovery_test.rs`. Both new files matched the reviewed bytes.
  The committed `lib.rs` matched after normalizing CRLF to LF.
- [Run 47102537018](https://github.com/Huntr6420/chunker/actions/runs/47102537018) completed successfully on
  Windows, Ubuntu, and macOS for that PR head. Codex downloaded the run's log archive and read the
  workspace test step for each job. Local archive `logs_127386187792.zip` in Downloads has SHA-256
  `18ECE154BBFF59FE352FDA9EE8A7F74973E1DA220D8A36A9A9176742B5CBEC0C`.

| Hosted job | Cargo-reported passes | Existing capability skips within passes | Step 5 recovery tests | Recovery case branch |
| --- | ---: | ---: | --- | --- |
| Windows | 303 | 1 | 25 passed, 0 skipped | Case-insensitive |
| Ubuntu | 277 | 5 | 25 passed, 0 skipped | Case-sensitive |
| macOS | 277 | 2 | 25 passed, 0 skipped | Case-insensitive |

- The non-regular-entry recovery fixture completed on all three platforms. The 10 GiB test was the only
  ignored test on each runner. The skips were existing merge fixtures. One macOS skip message refers to
  Windows, as in Task 11. The job and runner information identify macOS.
- The three supplied copies of `logs_127386187792.zip` passed archive integrity checks and matched
  byte for byte. They all hold the PR run, so the copies do not add independent runs.
- The owner merged PR #5 into `main` at `57f9f2cb32560ff02e4a488e313ef82266e9ec3e`. Its tree
  `8e76f924c5194f0b15a5e4f56a746f24ca8bb50c` matches the PR CI checkout at
  `34f8d8d953f9681cddbd935307c28eda2ed78a39`.
- The [post-merge run 47103386318](https://github.com/Huntr6420/chunker/actions/runs/47103386318) passed on
  Windows, Ubuntu, and macOS at `57f9f2c`. The detailed test counts above are from the PR log archive.

The local Step 5 review used an isolated checkout based on `e9f66c1`. Codex and Claude signed off after
the Windows gate reported 303 passes, including 25 recovery tests and one existing capability skip.
The 10 GiB stress test was ignored. All 15 guard mutations and seven diagnostic mutations failed at
their intended assertions. The scratch source matched the baseline before the diagnostic mutations
and after each restore.

| Step 5 item | SHA-256 |
| --- | --- |
| Recovery source baseline | `38EC22D21BFF7BBA23E49E7BBB506AB9066331915693FA432F7109462D60016D` |
| Saved Windows gate | `340122C8D03D22A625BF5A431B8FB1C244C2CC50C04A965DBF74105F4503E3E3` |
| Guard mutation log | `A97926B31B19A9060143C5E8927E26C5C52390CBDB75922C98A3DAE80544C6DA` |
| Diagnostic mutation log | `B1AB331107FB6050F40560FFA7912044BF003CB8B722584D3998D28CCDFDFF01` |
| Companion baseline audit | `990E7B9CF738DAE8F5E88EEE32C4C59306CF406DFC18446DB7184B7AEA35F70E` |

Step 5 exercised recovery between two local folders. The six approved unstable hidden exports were
`recover_with_io_unstable`, `RecoverySummary`, `RecoveryDestination`, `RecoveryReadHandle`,
`RecoveryWriteHandle`, and `RealRecoveryDestination`. Recovery validates individual chunks.
Verify and merge check whole-bundle integrity. See the [Step 5 plan](plans/storage-recovery-step-5.md).

## v0.1.0 release closeout

The [source release](https://github.com/Huntr6420/chunker/releases/tag/v0.1.0) was published on 3 December
2026 (IST) under `GPL-3.0-only`. The tag points to `8701c8b`, the merge of
[PR #4](https://github.com/Huntr6420/chunker/pull/4). The [post-merge run](https://github.com/Huntr6420/chunker/actions/runs/46977248948)
passed formatting, Clippy, and workspace tests on all three platforms. The macOS job finished just after publication.
A clean Windows clone at `819303d` passed `cargo install --path cli --locked` using a temporary install root.
The installed binary's `--help` exited 0. Cargo warned about yanked `pin-project-lite` 0.2.17 through a
WebAssembly dependency. The inspected native CLI trees for Windows, Ubuntu, and macOS omitted it.

## Manifest size cap (PR #6)

Codex and OpenCode signed off on the corrected candidate. The owner merged
[PR #6](https://github.com/Huntr6420/chunker/pull/6) at `9e1be92`, with the same tree as reviewed head `ed7adeb`.
Load, split preflight, and atomic save share the 32 MiB JSON limit and size diagnostic. Windows, Ubuntu, and
macOS passed PR CI and [post-merge CI](https://github.com/Huntr6420/chunker/actions/runs/47179441413).
The Windows gate reported 317 passes, including one capability skip, and one ignored stress test.
All 13 mutation replays recorded one intended failure and a matching restore hash.

## Simulated-source download (PR #7)

The owner merged [PR #7](https://github.com/Huntr6420/chunker/pull/7) at `2cae2a5`, with the same tree as
reviewed head `3fcf9d2`. The prototype compiles only in core tests. All three platforms passed PR CI.
[Post-merge CI](https://github.com/Huntr6420/chunker/actions/runs/47192186116) passed on Windows and Ubuntu.
On macOS all 13 prototype tests and all 79 merge tests passed. The existing zero-byte split cancellation
test failed because the watcher could set the token after the final cancellation check.
The local Windows gate reported 330 passes, including all 13 prototype tests and one capability skip,
and one ignored stress test. All seven mutation replays matched the corrected file's restore hash.

## Zero-byte split cancellation stabilization (PR #8)

The owner merged [PR #8](https://github.com/Huntr6420/chunker/pull/8) at `4cd657a`, with the same tree as
reviewed head `3d4b742`. The replacement test sets cancellation after real orphan cleanup without a
watcher thread. The exact test caught a temporary bypass of the final cancellation check, and the restored
SHA-256 matched. The Windows gate passed. Windows, Ubuntu, and macOS also passed PR CI and
[post-merge CI](https://github.com/Huntr6420/chunker/actions/runs/47198637210).

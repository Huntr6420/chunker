# Chunker Step 5 local recovery experiment

Use this plan with `AGENTS.md`. The owner approved the hidden, non-stable seam, marker-based recovery in an
exclusively owned scratch bundle, and leaving whole-bundle checks to verify and merge. This is one task.

## Checkout and interface review

Preserve any in-flight changes from the earlier prompt. Report the isolated checkout location, actual HEAD,
starting status, and files already changed. Base the isolated checkout on
`e9f66c1b164ba2411b26035134dcbb368a2d17d4`. Stop and report an unexpected base or unrelated changes there.
The live checkout contains Codex documentation edits and is the reference for this plan.

Edit only `core/src/recovery.rs`, `core/src/lib.rs`, `core/tests/recovery_test.rs`, and, if needed,
`core/tests/common/mod.rs`. Do not change stable APIs, the bundle format, split, verify, or merge. No new
dependencies or unsafe code. Cap enforcement, authenticity, providers, CLI, cancellation, progress,
concurrent recovery, and power-loss durability are deferred.

Codex reviewed the proposed Rust declarations and recorder design. Implement this approved entry point:

```rust
#[doc(hidden)]
pub fn recover_with_io_unstable<R, F, D>(
    manifest: &Manifest,
    bundle_dir: &Path,
    fetch: F,
    destination: &mut D,
) -> Result<RecoverySummary, ChunkerError>
where
    R: Read,
    F: FnMut(usize) -> io::Result<(R, u64)>,
    D: RecoveryDestination;
```

The fetch callback returns a reader at byte zero. The length is reported independently of the bytes
the reader supplies. The fixture records the position at the first read to show that the fetch supplied
a fresh reader. Recovery accepts `Read` and cannot query or reset its offset. Verify the copy separately:
successful read counts add up to the expected chunk size, the EOF probe returns zero bytes, and the
published chunk's BLAKE3 matches the manifest.
Keep the recovery module private and expose the seam and needed supporting types through hidden
root re-exports. The owner approved `recover_with_io_unstable`,
`RecoverySummary`, `RecoveryDestination`, `RecoveryReadHandle`, `RecoveryWriteHandle`, and
`RealRecoveryDestination`, including implementations of the two handle traits for `std::fs::File`.
No other exports are in scope. Keep marker helpers private. The destination may return wrapped handles
that delegate to real files. The summary counts
valid final chunks reused and replacements successfully published. Cross-check it against the recorder
on success. The recorder captures attempted operations even when recovery returns an error.

Destination operations cover no-follow path inspection, read-only opens, exclusive creates, writes,
syncs, explicit removals, and renames. Tests wrap and delegate to the real filesystem implementation,
injecting errors at named operations. Real no-follow metadata fixtures supply file types and sizes,
and the recorder can inject metadata errors. Record read requests and returned byte counts separately
from mutations. Record file closure after the wrapper drops its underlying handle, and assert closure
before rename. Sync through the wrapped write handle. Check actual disk state for the existing
`TmpFileGuard` unwind fallback. Audit bypasses and report every new `allow` and any dead-code warning.

## Recovery order and marker rules

1. Check the bundle directory and structurally validate the supplied manifest before opening chunks or
   changing files. Recovery never changes `manifest.json` or the source folder. Derive names from indexes.
2. Visit chunks in index order and stop at the first error. Inspect the final path without following
   symlinks and refuse a symlink or other non-regular entry before opening it. Check size on the regular
   file's read-only handle, read at
   most the expected bytes in fixed-size buffers, probe for extra data, and compare its BLAKE3 hash.
   Missing, wrong-size, or wrong-hash final chunks need replacement. Unexpected I/O errors or non-regular
   paths fail with context. Close the read handle before any rename, and never delete the final file first.
3. Inspect the canonical temp and marker before fetching. Use
   `.chunker-recovery-part-{index:04}.owner` and `part-{index:04}.chk.tmp`. A marker is a recovery receipt in
   the exclusively owned scratch directory. Each marker belongs to one chunk, and the name comes from
   that chunk's index. It is neither authentication nor a lock. Require a regular
   marker with exact canonical contents, the UTF-8 bytes
   `chunker-recovery-v1\n{index}\n{temp_basename}\n{master_blake3}\n`. Apply a 257-byte read cap directly
   to the marker handle before any buffering or full-file read. Reject lengths above 256. Build the
   expected bytes and compare for exact equality. Do not parse marker fields. Use no-follow inspection
   for the final, temp and marker paths before mutating any path for that chunk. Refuse and preserve
   symlinks and directories. A non-regular final or temp path uses `Io(InvalidData)` with
   `I/O error: Invalid recovery entry at {path}: expected a regular file`. Use the marker diagnostic
   below for a non-regular marker.
4. Remove a matching marker and its regular partial, temp first, even when the final chunk is already
   valid. Remove a matching orphan marker when the temp is absent. A clean valid chunk needs no fetch
   or mutation. Refuse and preserve an unmarked temp or malformed marker even when the final chunk is valid.
   An unexpected occupied temp uses the existing occupied temp message and `Io(AlreadyExists)`. For a bad
   marker, use `Io(InvalidData)` with the displayed message `I/O error: Invalid recovery marker at {path}: {reason}`.
   Use `expected a regular file` for a symlink or other non-regular entry, `exceeds 256 bytes` for an
   oversized marker, and `contents do not match the expected chunk and manifest` for malformed contents
   or a mismatch. If contents are malformed and there is no temp, append
   `. Move this marker out of the bundle directory and retry.` Other marker I/O failures keep their
   original error kind.
5. For a replacement, request the source reader at most once and check its reported length. There is
   no fetch retry loop. If fetch fails after discarding a marked partial, it stays discarded. Declare the temp guard
   before the file handle, open the temp with `create_new(true)`, and arm the guard only once that open
   succeeds. Only then exclusively create, write, sync, and close the marker, before writing chunk bytes.
   This ordering prevents a failed temp open from leaving a valid marker for a file that recovery never
   acquired. If exclusive open refuses an occupied temp, preserve its bytes, create no marker, and return
   the occupied-temp error. This case has one fetch. The earlier occupied-path check has zero. If the
   subsequent exclusive marker create reports `AlreadyExists`, preserve that marker, remove only the
   empty temp created by this invocation, and return `Io(AlreadyExists)` with the displayed message
   `I/O error: Recovery marker already exists: {path}`. On marker write or sync failure, close the
   marker and temp handles. Remove this invocation's temp first, then its marker if temp cleanup succeeds.
   Keep the original error kind and cause. The marker handle must close before any chunk payload is
   written. An abrupt exit before marker completion can leave an unmarked temp or malformed marker.
   Refuse it on retry.
6. Read with existing interrupted-read handling, cap requests at the remaining expected bytes, hash and
   write, check actual length, and probe once for surplus before comparing the hash. Sync, close, and
   rename the validated temp on the same filesystem, disarm the guard, then remove the marker. On a returned
   error after temp creation, close the handle and explicitly attempt removal through the recorder, then
   disarm the guard whether that attempt succeeds or fails. Leave the guard armed for an unwind before
   explicit cleanup. If removal fails, retain the marker and preserve the original error.
   If marker removal fails after publication, preserve its I/O kind and cause in `ChunkerError::Io`.
   Display `I/O error: Recovered {chunk} but could not remove recovery marker {path}: {cause}`, where
   `chunk` is the canonical chunk filename. Leave the valid chunk published. A retry can remove the
   orphan marker without fetching it again. Never promise cleanup after failed deletion or abrupt exit.

No-follow inspection and open are separate operations. Recovery does not defend against another
process replacing an entry between them. The destination must stay exclusively owned for the run.
Use the filesystem's lookup behavior for canonical paths. An alternate spelling that aliases the
canonical entry receives the same checks. On a case-sensitive fixture a distinct alternate spelling
is outside the canonical names and is left alone.

### Prototype limits and recovery after an abrupt stop

- The marker binds the chunk index, temp basename, and master content hash. Two layouts of the same
  source with different chunk sizes can share that hash. A marked partial from the other layout can
  therefore be discarded. Recovery fetches the replacement from byte zero and checks its size and
  chunk hash against the current manifest before publishing it. Add `chunk_size_bytes` to the marker
  at the storage milestone. Keep the current format for Step 5.
- A stop after temp creation and before marker creation can leave an unmarked temp. The next run
  refuses it and identifies the temp in the existing diagnostic. Remove it only after confirming it is
  a leftover in the exclusively owned scratch bundle.
- A stop during marker writing can leave a malformed marker beside the temp. Recovery refuses the
  marker and names its path. In the exclusively owned scratch bundle, move the confirmed leftover
  marker out of the bundle. If its leftover temp is still present, confirm it is disposable and remove
  it before retrying. The current marker diagnostic includes the move guidance when the temp is absent.
- Concurrent recovery and path replacement between inspection and open stay outside the experiment.
  Linux and macOS evidence is pending CI. Manifest size enforcement and authenticity remain deferred.

Use `SizeMismatch` for reported or actual length errors, `HashMismatch` for wrong replacement bytes,
and contextual `Io` for source and filesystem failures, including marker write and sync, replacement
read, probe, write and sync, and final rename. Keep the originating error kind and cause when adding
the chunk name. Structural manifest errors come from existing validation. Recovery never compares
the whole-bundle hash.

## Test, review, and report

Keep the earlier pre-fix log as history. Run the revised tests first using a compiling stub that returns
a distinct error. Use two real scratch folders,
snapshot directory entries and file hashes, and record operations by chunk and path. The source snapshot
and manifest must remain unchanged, except for deliberate fixture setup before the snapshot. After a
successful interrupted retry, run existing verify and confirm it leaves the bundle unchanged. Then merge
and compare bytes. Snapshot allowed leftovers per error case, including pre-existing blockers.

Cover these independent cases:

- Matching marker plus half a chunk. Remove the pair, fetch from byte zero once, and confirm zero fetches
  or mutations for the valid chunk. Record its read-open, total bytes read, and hash before and after.
  Use a chunk larger than 1 MiB in a fixture and assert that every read request stays at or below 1 MiB.
  Run the same recovery again and assert zero fetches and mutations on the clean complete bundle.
- Unmarked occupied temp, mismatched chunk index or master hash, malformed or oversized marker, and a
  non-regular marker. Refuse before fetching or mutating, including a malformed marker without a temp.
  Use fixtures of exactly 256 and 257 bytes. Reject the 256-byte fixture for noncanonical contents
  and the 257-byte fixture for size. Assert distinct errors, zero fetches or mutations, and preserved bytes.
  With a larger marker, record read requests and assert the underlying handle returns only 257 bytes.
  Build the expected malformed-orphan diagnostic independently, including the path and recovery guidance.
  Test orphan removal beside an already valid chunk with zero fetches. Exercise marker and final-chunk
  symlink refusal where available. On Windows skip only when the capability probe returns raw error 1314.
- Occupied temp detected by `create_new` after the pre-check, with one fetch, occupied bytes unchanged,
  and no marker created. Simulate the conflict deterministically at the create boundary, without
  threads. Retry without the injection and assert zero fetches, no marker, and the same occupied bytes.
- Same-size corrupt final chunk 0 with a valid chunk 1. Fetch only chunk 0. Check the published hash,
  preservation of chunk 1, and sync then write-handle close before rename. Assert the hashing handle
  also closes before rename. Include a short final chunk in a fixture.
- Invalid manifest and valid empty manifest. Assert zero fetches and mutations. Existing-file
  `PermissionDenied` also propagates without fetching or overwriting.
- Missing source and source `PermissionDenied`. Assert the contextual kind and no newly created artifacts
  after a failed fetch. Wrong reported length fails before a replacement temp is opened.
- With three chunks, fail on chunk 1 and check that chunk 2 has no inspection, read-open, fetch, or
  mutation attempts. Compare chunk 2's file state and hash before and after recovery.
- Short and surplus streams with the expected reported length, and same-size wrong replacement bytes.
  Assert exact errors before calling merge. Count surplus reads with a bounded reader. Cover a finite
  interrupted read followed by bounded short reads on a successful fetch. Use hard call limits.
- Failing rename leaves the old final file in place and cleans the temp and marker when removals succeed.
  Assert the real write handle closes before the failed rename attempt, then the temp removal precedes
  marker removal.
  Inject temp removal failure separately to check marker retention and the primary error. Confirm a
  successful retry clears a matching orphan marker left by post-publication marker removal failure.
- Exercise the temp guard's fallback by panicking inside `read()` on the returned bounded reader, after
  the marker is complete and the guard is armed. Release any event-log `RefCell` borrow before the panic.
  Use `catch_unwind`, read the log, and assert the temp is gone and the exact valid marker remains.
  Verify the good chunk and `manifest.json` are unchanged.
  Rerun recovery, assert the orphan marker is removed before the replacement fetch, and check that
  good chunks have zero fetches and neither marker nor temp is left after success.
- Run one end-to-end recovery test with `RealRecoveryDestination` directly, without a recorder or fault
  hooks. Merge with the existing merge path and compare bytes to the original.
- Check that the marker name survives existing split cleanup selectors and that verify and merge ignore
  an extra marker in a complete fixture. Do not run the full split operation in the recovery destination.
- `published_chunk_survives_marker_remove_failure_and_retry_reuses_it`: inject marker removal failure
  after rename, assert the exact contextual `Io`, valid published bytes and retained marker, then retry
  and assert cleanup with zero fetches.
- `marker_create_conflict_preserves_marker_and_removes_owned_temp`: inject an occupied marker at
  exclusive create, after the temp was acquired. Assert the marker bytes, exact `AlreadyExists` diagnostic,
  and absence of this invocation's temp when cleanup succeeds. In
  `marker_write_or_sync_failure_closes_handles_and_cleans_owned_artifacts`, inject write and sync
  failures separately and check close-before-delete, no chunk payload writes, and the original error.
- `non_regular_chunk_temp_or_marker_is_refused_and_preserved`: cover each of the three paths with a
  directory and a symlink. Assert zero fetches or mutations for that chunk and preserve entries and
  symlink targets. On Windows apply the raw-error-1314 skip rule to the symlink setup only.
- `valid_chunk_cleans_marked_leftovers_and_refuses_unmarked_temp`: assert temp-then-marker cleanup and
  zero fetches when the pair is marked, and zero fetches or mutations plus refusal when the temp is
  unmarked. Retain the clean idempotence test.
- `failed_fetch_does_not_restore_discarded_partial_or_retry`: start with a matching marker and partial.
  Assert one failed fetch, no second fetch, and absence of the pair after the error.
- `alternate_case_temp_respects_filesystem_lookup`: probe case behavior in the same scratch directory.
  Assert refusal and preservation for an alternate-case unmarked temp that aliases the canonical
  name. Where the alternate spelling is a distinct entry, assert it remains untouched. Report the branch.

For mutation evidence, map each mutation to a named test: always fetch the valid chunk, skip its hash
check, skip discard of the marked partial, skip marker validation, delete an unmarked temp, delete an
occupied temp at exclusive open, skip the reported-length check, skip the surplus probe, skip the
replacement hash check, publish before that check, skip temp sync, skip guard cleanup, and skip marker
removal on success. Also delay a required handle close until after rename or removal, and skip
disarming after an injected explicit removal failure. Check the trace and the surviving temp/marker
pair respectively. Compare failure state, trace and hashes where an error alone cannot distinguish the
guard. Explain any genuine equivalent mutant. Use the backup, isolation, one-test and restore-hash
requirements in `AGENTS.md`.

Run the full Windows Cargo gate and required Rust scan. Leave the 10 GiB test ignored. Report Linux and
macOS as pending CI and record capability skips. Return logs with exit codes and SHA-256, starting and
ending Git status, changed regions, a per-chunk operation table, observed on-disk results, mutation
restores, and the isolated checkout path in chat. Stop after reporting. The builder does not edit
documentation, commit, push, or merge.

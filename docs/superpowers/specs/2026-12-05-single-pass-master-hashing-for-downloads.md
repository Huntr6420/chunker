# Single-pass master hashing for downloads

**Draft / Deferred to v0.3.0**

## Scope

Option 2 adds a sequential fast path to the existing test-only download flow. Compute the master BLAKE3 while recovery already reads or writes chunk payloads. Use the existing `verify_bundle` fallback if recovery cannot produce an ordered digest. The digest is BLAKE3 over the original bytes in chunk-index order, including on retry. No hasher state is saved to disk.

This draft is deferred until v0.3.0, when the downloader is planned to move out of `#[cfg(test)]` and become a user-facing feature. Until that milestone, `download_with_source` stays private and test-only. Keep the existing stable APIs, transport checks, v1 manifest format, and 1 MiB payload I/O buffer. There are no new dependencies, sidecars, cancellation hooks, or parallel I/O.

References: [Step 5 recovery plan](../plans/storage-recovery-step-5.md), [simulated download design](2026-12-04-simulated-download-prototype-design.md), and [localhost HTTP design](2026-12-04-localhost-http-download-design.md).

## Manifest binding and ownership

Keep Step 3 before any chunk retrieval. After parsing and validating the incoming manifest and checking scratch, atomically save `manifest.json` in an empty scratch directory or reuse an equal parsed manifest on retry. Preserve the existing refusals for invalid scratch, an occupied manifest temp, and an invalid or different saved manifest. Perform no additional manifest write at finalization. Step 5 still owns chunk files, chunk temps, and recovery markers. The fallback reads the already-bound manifest through `verify_bundle`.

Keep Step 5's order and error precedence. Inspect entries without following final symlinks. Refuse an unmarked temp, an invalid marker, or a non-regular entry even when a final chunk validates. Clean up a matching owned partial before fetching, removing the temp before its marker. Fetch and validate the reported chunk length before acquiring a new temp. Declare `TmpFileGuard` before the writer so the writer closes first on Windows. Acquire the temp exclusively, then create and sync its marker before writing the payload. Preserve the existing error, cleanup, and publication rules, including a valid final chunk surviving a marker-removal failure after rename.

## MasterHashTracker and recovery order

The private `MasterHashTracker` starts as `Ordered { hasher: blake3::Hasher::new(), next_index: 0 }`. `begin_chunk(index)` takes an in-memory checkpoint of the hash for the expected index. An unexpected index demotes the tracker to `Unordered` for the rest of that invocation. In `Unordered`, hash updates and rollback cannot restore the ordered state. `commit_chunk()` advances the expected index only for a successfully completed ordered chunk. `finish(total_chunks)` returns the lowercase digest only when every index in `0..total_chunks` was committed in order. It returns `None` otherwise. With zero chunks the initial hasher is already complete and yields BLAKE3 of empty input.

1. **Verify the local candidate.** Check handle metadata first. While verifying a local chunk, feed the same payload slices to its per-chunk hasher and the tracker using the existing fixed buffer and interrupted-read retry. Keep exact-length and surplus checks. Feed only expected payload bytes, never the surplus probe. If the candidate is unusable because of size, short or surplus data, or hash mismatch, restore the pre-chunk checkpoint before replacement. Unexpected local I/O errors still propagate with the existing diagnostic. Commit reuse only after both verification and the existing temp and marker checks and cleanup succeed.
2. **Replace an unusable or missing chunk.** Start the replacement from a clean checkpoint for the same index. While streaming to the owned temp, feed the same successfully written payload slices to the per-chunk hasher and tracker. Keep the expected byte count, surplus probe, chunk hash, and existing write and sync checks. A fetch, validation, read, write, sync, or rename failure must not commit the chunk. Restore the checkpoint and follow the existing cleanup and error path. After successful validation, sync and close the temp writer, rename the temp into place, disarm the guard, and remove the marker in the existing order. Commit the replacement only when this work succeeds. A post-rename marker-removal error still ends the invocation and preserves the valid published chunk. The next invocation starts with a fresh tracker.
3. **Return recovery evidence.** The existing hidden, unstable `RecoverySummary` exposes `computed_master_blake3: Option<String>` alongside its current reuse and replacement counts. Recovery returns the computed value on success and leaves the master-hash decision to the download wrapper. Keep the recovery entry-point signature and its filesystem responsibilities. Update existing in-repo summary expectations for the new field. The stable API and bundle format stay the same.

## Download finalization

Finalize only after recovery succeeds. For `Some(actual)`, compare with `incoming_manifest.original_file.blake3`. A match returns the recovery summary with no second bundle read. A mismatch returns the existing error with the same fields and display as `verify_bundle`:

```rust
ChunkerError::HashMismatch {
    file: incoming_manifest.original_file.name.clone(),
    expected: incoming_manifest.original_file.blake3.clone(),
    actual,
}
```

On mismatch, preserve the manifest and all recovered chunks. A retry with the same manifest revalidates and reuses those chunks, performs zero chunk refetches, and returns the same error. With zero chunks, compare BLAKE3 of empty input the same way. A structurally valid zero-chunk manifest with a wrong master hash returns the same `HashMismatch` as `verify_bundle`.

For `None`, call the existing `verify_bundle(scratch_dir, None, |_| {})` once and propagate its result. Keep a private finalization seam that takes the recovery summary and the verifier callback. The normal download path passes the real verifier through that seam. Tests can observe the call without trying to run current Step 5 recovery out of order.

The fast path attests to the bytes recovery verified or successfully wrote. The scratch directory is exclusively owned during the call. Detecting a concurrent replacement or modification after those bytes were processed remains outside the prototype.

## Acceptance tests

Record opens by chunk index and distinguish an open, a payload read, and a surplus probe. A single reuse pass can require several `read` calls. Use a recorder that delegates to the real destination and enforce the repository's hard limits on injected readers. Independently compute expected hashes and errors. Snapshot observations before any separate verify or merge assertion reads the files.

| Case | Required evidence |
| --- | --- |
| Fresh four-chunk download | All four chunks are fetched. There are zero local chunk opens and reads during the download. A verifier spy sees zero invocations and can fail if called, so restoring the old full-bundle pass fails the test even though that pass would bypass the destination recorder. Assert the computed master hash, then run real verify and merge outside the observation window and compare merged bytes. |
| Retry after interrupted chunk index 2 | Fail after reading part of `part-0002.chk`. Retry against the same bound manifest. Chunks 0 and 1 each open once for reuse and deliver exactly their payload length once, plus an EOF probe. Chunks 2 and 3 have zero local chunk opens and are fetched from byte zero. The verifier spy sees zero invocations. The final digest and merged bytes match the source. |
| Corrupt local chunk rollback | Corrupt `part-0001.chk` without changing its length before retry so recovery hashes the corrupt bytes before rejecting the candidate. Prove the corrupt bytes were read, chunk 1 was fetched and replaced, and the final master hash and restored bytes match the source. |
| Valid chunks with a tampered master hash | Supply a valid-format wrong master hash and otherwise correct chunks. Assert the exact `HashMismatch` variant, original filename, expected and actual digests, and displayed message. Snapshot the saved manifest and chunk bytes after failure. Retry with the same manifest, assert zero chunk refetches and the same error, and compare the scratch snapshot byte for byte. |
| Zero-byte equivalence | For the correct empty digest, bind the zero-chunk manifest, perform zero chunk opens, reads, or fetches, and return `Some` with the empty digest without calling the fallback. The real verifier succeeds and merge produces an empty file. For a valid-format, incorrect digest, compare the exact mismatch against the real verifier on the saved bundle and assert scratch preservation. |
| Unordered tracker and fallback | Drive the tracker with an index different from the next expected index and demonstrate that later updates and rollback cannot return it to `Ordered`. Assert `finish` returns `None`. Through the private finalization seam, supply a `None` summary for a real bound bundle and assert exactly one invocation of the real verifier. Prove success on the valid bundle and propagation of its exact error for a bundle with a valid-format wrong master hash. |

## Mutation targets and verification

| Temporary change | Test that must catch it |
| --- | --- |
| Restore the full-bundle verification call on the ordered path | Fresh download fails its zero-verifier-call assertion. |
| Skip tracker updates for reused chunks | Retry fails its expected master-hash result. |
| Skip rollback after reading a corrupt local candidate | Corrupt-local-chunk test fails because the final digest contains bytes from the rejected candidate. |
| Skip the ordered master-hash comparison | Tampered-master-hash test fails because it expects the exact mismatch. |
| Skip the verifier when the summary contains `None` | Fallback test fails its call count or exact verifier-error assertion. |

Run one fully qualified unit test per mutation and record its intended failure. Restore the source and match the baseline SHA-256 after each run. After restoration, run the workspace formatting, Clippy, test, and scoped forbidden-pattern checks, plus `cargo build -p chunker-core --lib --locked` to cover the normal library build. Preserve the existing download and Step 5 tests.

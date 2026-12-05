# Simulated-source download prototype

The owner approved this simulated-source design and the five scope choices for implementation planning. The prototype is test-only.

## Goal

Retrieve an existing Chunker bundle into a scratch directory. If a transfer returns an error, a second run should reuse the chunks that already passed verification, fetch the remaining ones, and produce a bundle that the existing `verify` and `merge` paths can use.

An abrupt process exit can leave `manifest.json.tmp` or a chunk temp without a valid recovery marker. A leftover manifest temp or unmarked chunk temp blocks retry. The error names the temp path and tells the caller to remove the leftover before retrying. Confirm that the previous process has stopped before clearing a temp. A matching recovery marker allows Step 5 to clean up an owned chunk temp on retry. A malformed or mismatched marker retains the existing Step 5 refusal. This prototype preserves Step 5's ownership rules and makes no guarantee about power-loss recovery.

## Approaches

| Approach | What it would prove |
| --- | --- |
| Simulated streaming source, approved | Proves the download and retry behavior with deterministic failures and exact read counts. Reuses the recovery fetch callback from Step 5. |
| Local HTTP server | Adds real network response behavior and requires choices about the HTTP client, timeouts, and responses without a reported length. |
| Real storage provider | Tests that service's behavior and introduces provider selection, authentication, and account setup. |

Use the first approach for one internal task. Provider selection, uploads, network protocols, range requests, a public CLI command, cancellation, and manifest authentication are deferred. The entry point takes no cancellation token.

## Internal entry point and seams

Put this private entry point and its tests in a `#[cfg(test)]` core module named `download`. Use in-module unit tests for this prototype so an integration test in `core/tests/` does not require a new export. Record the exact unit test name for each mutation and run it with `cargo test -p chunker-core --lib -- download::<test_name> --exact`. Use the actual fully qualified name if the test is in a nested `tests` module. Confirm that exactly one test ran and follow the existing backup, restore, and hash rules.

```rust
fn download_with_source<M, R, OpenManifest, FetchChunk, D>(
    scratch_dir: &Path,
    open_manifest: OpenManifest,
    fetch_chunk: FetchChunk,
    destination: &mut D,
) -> Result<RecoverySummary, ChunkerError>
where
    M: Read,
    R: Read,
    OpenManifest: FnOnce() -> io::Result<(M, Option<u64>)>,
    FetchChunk: FnMut(usize) -> io::Result<(R, u64)>,
    D: RecoveryDestination;
```

The caller creates and exclusively owns the scratch directory. The prototype opens the manifest source once per run. The source returns a reader at byte zero and an optional reported length. The chunk callback supplies a fresh reader and independently reported length for the requested index. `destination` is passed to Step 5 recovery. The end-to-end retry-and-merge test uses `RealRecoveryDestination` or a recorder that delegates operations on the exact paths it receives in `scratch_dir`. If it uses a recorder, assert the recorded target paths and inspect the actual files in that directory before calling verify and merge there. Manifest inspection and saving and the final `verify_bundle` call use the real scratch directory directly. Give every injected reader a fixture-specific hard call limit that panics with a clear message, including readers expected to receive zero calls.

## Proposed operation order

1. **Open and validate the incoming manifest before inspecting the scratch directory.** Return an `open_manifest` failure as `ChunkerError::Io`, with its original kind and message. Pass the streaming reader and any reported manifest length to the existing bounded parser. If the reported length already exceeds 33,554,432 bytes, the source has been opened and its length reported, but the parser makes zero `Read::read` calls. Otherwise allow at most 32 MiB plus a one-byte probe even if the source reports a smaller size. An observed excess byte returns the existing size error. Count whitespace, then apply the existing manifest validator to any parsed manifest. Preserve the parser's current handling of malformed JSON and read errors. If the source manifest and scratch path are both invalid, the manifest error wins. This order can read and parse up to 32 MiB before discovering a bad scratch path.
2. **Check the caller's scratch directory.** Require an existing directory entry, using metadata that does not follow a final symlink. Refuse an occupied `manifest.json.tmp` with `Io(AlreadyExists)` and the existing occupied-temp wording, including the exact path. The refusal applies whether or not a final manifest exists. Without `manifest.json`, require the directory to be empty. Refuse a nonempty directory with no final manifest and preserve its entries. With `manifest.json`, require a regular file, load it through the existing bounded loader, and compare the full parsed manifests using their existing `PartialEq` implementation. Refuse a different manifest before changing the scratch directory or requesting chunks. Equivalent JSON formatting can match. With a matching manifest, leave unrelated files in place. Step 5 owns handling of the expected chunk, chunk-temp, and recovery-marker paths.
3. **Save the validated manifest in an empty scratch directory.** Use the bounded atomic saver before requesting chunks. A save failure stops the run before chunk requests. A retry with a matching saved manifest reuses that file. A saved manifest identifies the expected bundle while a transfer is incomplete.
4. **Fetch through the existing recovery code.** Recovery verifies local chunks before reuse. It resolves a chunk fetch and checks its reported length before creating a chunk temp or marker for that attempt. A fetch error identifies the chunk and leaves no newly created temp or marker. After those entries exist, a returned transfer error closes the temp and attempts to remove it first. Recovery removes the marker only if temp removal succeeds. Replacements use the existing fixed-size buffers and must pass length and BLAKE3 checks before publication. On retry, a failed chunk starts again at byte zero, and previously verified chunks can be reused.
5. **Verify the completed bundle.** Call `verify_bundle` with `None` for cancellation and a no-op progress callback. Return the recovery summary only after verification, including the master BLAKE3 check, succeeds. This step rereads and hashes the chunks that recovery just checked. The extra pass is acceptable for this prototype and keeps the final check on the existing verifier. If final verification fails, preserve the manifest and recovered chunks for inspection. The end-to-end test calls the existing merge operation and compares every byte of its output with the fixture.

Keep the current bundle format and stable public interfaces. Reuse the current manifest cap, recovery cleanup, and fixed-size payload buffers. BLAKE3 checks that content matches the manifest. Establishing the manifest's origin is a separate decision.

## Error contract

Assert the exact variant, relevant fields or I/O kind, and full display text for every refusal. Build expected messages from the fixture, including paths, lengths, and independently computed BLAKE3 hashes. For JSON errors, use a fixed fixture and assert the parser diagnostic with its expected line and column. For injected I/O errors, use a fixed kind and message so the test does not depend on OS wording. The path placeholders below use `Path::display()`.

| Condition | Variant and full display text |
| --- | --- |
| Manifest exceeds the cap, whether incoming or already saved | `InvalidManifest`, `Invalid manifest: Manifest exceeds the 33554432-byte size limit` |
| Scratch path is missing, a non-directory, or a symlink | `InvalidArgument`, `Invalid argument: Scratch path must be an existing directory: <scratch path>`. Propagate other metadata I/O errors. |
| Scratch directory is nonempty with no final manifest | `InvalidArgument`, `Invalid argument: Scratch directory is not empty and has no manifest: <scratch path>` |
| Saved manifest is a symlink or another non-regular entry | `InvalidManifest`, `Invalid manifest: Scratch manifest must be a regular file: <manifest path>` |
| Saved manifest parses and validates but differs from the incoming manifest | `InvalidManifest`, `Invalid manifest: Scratch manifest does not match the source manifest: <manifest path>` |
| Occupied manifest temp or unmarked chunk temp | `Io(AlreadyExists)`, `I/O error: Temporary file already exists: <temp path>. If it is a leftover from an earlier run, remove it and retry.` Check the whole existing message for the actual temp path. |
| Manifest opener fails | `Io` with the opener's kind, `I/O error: <injected message>` |
| Chunk fetch or streamed read returns an error | `Io` with the original kind, `I/O error: Failed to fetch <chunk name>: <injected message>` or `I/O error: Failed to read replacement <chunk name>: <injected message>` respectively. |
| Wrong reported length, short stream, or surplus stream | `SizeMismatch`, `Chunk size mismatch for <chunk name>: expected <expected> bytes, got <actual> bytes`. The actual field is the reported length for a header mismatch, bytes read for a short stream, or the expected length plus the extra bytes observed by the recovery probe for surplus. |
| Wrong chunk or master hash | `HashMismatch`, `Hash mismatch for <file>: expected <expected>, got <actual>`. The file is the canonical chunk name for a chunk mismatch and the manifest's original filename for a master mismatch. |

## Acceptance tests

| Scenario | Observable result |
| --- | --- |
| `open_manifest` returns a fixture I/O error | `Io` retains the injected kind and full message. The opener runs once, no chunks are requested, and the scratch directory is unchanged. |
| Manifest reports 33,554,432 bytes and supplies exactly that many valid JSON bytes, including padding | The manifest is accepted, the reader returns exactly 33,554,432 payload bytes followed by EOF, and the run reaches successful verification. |
| Manifest reports 33,554,433 bytes | One source open, zero manifest `Read::read` calls, the existing size error, zero chunk requests, and no destination changes. |
| Manifest streams 33,554,433 bytes, with no reported length in one case and a small reported length in another | Use valid JSON followed by whitespace so parsing reaches the probe. Each case returns the size error after exactly the cap plus one byte is observed. Request zero chunks and preserve the scratch directory. Generate the padding in bounded reads. |
| Under-cap JSON is malformed or the manifest is structurally invalid | Existing manifest error, zero chunk requests, and no destination changes. |
| Both the manifest and scratch path are invalid | An oversized reported manifest length wins over a missing scratch path. Assert the manifest size error, zero reads after the length check, zero chunk requests, and no creation of the scratch path. |
| Scratch path is missing, a file, or a symlink to a directory | Use an otherwise valid incoming manifest in each case. Assert the exact scratch-path refusal and zero chunk requests. The missing path stays absent. Preserve the file or symlink and, for the symlink, its target. |
| The scratch folder has a stray file and no final manifest | Refuse before saving a manifest or requesting chunks. A directory snapshot proves that the stray file was preserved. |
| Saved `manifest.json` is a symlink or directory | Assert the exact non-regular manifest error and zero chunk requests in each case. Preserve the entry, any target, and the rest of the scratch directory. |
| Saved `manifest.json` is malformed or oversized | Assert `Manifest` with the fixed parser diagnostic in the malformed case and the shared size error in the oversized case. Request zero chunks and preserve the full scratch snapshot. |
| Saved manifest uses different whitespace but parses equal | Continue recovery and verify the bundle. Preserve the exact bytes of the saved manifest. |
| A matching scratch manifest has an unrelated file beside it | Continue recovery. The saved manifest and unrelated file retain their original bytes. |
| Retry supplies a different valid manifest | The run refuses before requesting chunks, and a snapshot confirms that the scratch directory is preserved. |
| The fetch for the third of four chunks returns a missing-source error | The error identifies chunk 3. The first two chunks survive. The recorder shows that recovery never tries to create a temp or marker for chunk 3. |
| A transfer returns a read error during the third of four chunks after writing some bytes | The first two chunks survive. For chunk 3, the recorder shows temp and marker creation, a positive temp write count, then temp removal followed by marker removal. Neither file remains. On retry, record exactly the requests for chunks 3 and 4. Record each fresh reader's position at its first read and assert byte zero. Separately assert the exact successful payload byte count, the EOF probe, and the BLAKE3 hash of each published replacement against the manifest. Verify the whole bundle and compare the merged file byte for byte. |
| The source reports a length that differs from the manifest | Return `SizeMismatch` with the chunk name and the exact expected and reported lengths. The reader receives zero calls and the recorder sees no attempt to create a chunk temp or marker. |
| The source reports the expected length but ends one byte short | Return `SizeMismatch` with the chunk name and actual streamed byte count. Assert that the replacement was never published and earlier good chunks survive. |
| The source reports the expected length but supplies one extra byte | Return `SizeMismatch` with the chunk name and actual length of expected plus one. Assert that the recovery probe observed the extra byte, the replacement was never published, and earlier good chunks survive. |
| The source reports and supplies the expected length, with a wrong hash | Return `HashMismatch` for that chunk with independently computed expected and actual hashes. The replacement is never published and earlier good chunks survive. |
| An owned chunk temp and matching recovery marker are present | Seed a partial temp and a valid Step 5 marker. Assert that retry removes the old temp then the old marker before fetching that chunk. Record byte zero at the first read, the complete payload byte count, and the published hash. The bundle verifies, and neither the temp nor marker remains. Step 5 already tests this in `interrupted_retry_reuses_valid_chunk_and_restarts_marked_partial`. Keep this row to prove the download wrapper reaches the same behavior. |
| An unmarked chunk temp is already present | Seed the leftover as a fixture. Retry returns the existing occupied-temp error with its path and removal instruction before fetching that chunk. Preserve the temp and any previously verified chunks. |
| `manifest.json.tmp` is already present | Seed the leftover as a fixture. Retry returns the occupied-temp error naming that path and advising removal before retry. Preserve the temp and any final manifest. Request zero chunks. |
| Valid zero-byte bundle | Save the manifest, request zero chunks, verify successfully, and merge to a zero-byte file. |
| Every chunk matches, but the manifest supplies an incorrect master hash | Whole-bundle verification fails. Preserve the saved manifest and recovered chunks. With the same source manifest, retry reuses those chunks without fetching and fails the same master-hash check. |

Use platform-appropriate real symlink fixtures. If a Windows capability probe reports that symlink creation needs an unavailable privilege, record that skip. After a successful probe, fixture errors fail the test. These tests inject errors that return normally and seed examples of leftover files. They do not kill the process or claim to prove durability after a power loss.

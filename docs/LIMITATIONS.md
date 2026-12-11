# Chunker file-handling guarantees and limitations

The desktop app and CLI share the Rust core. See the [README](../README.md) for downloads and quick starts.

## File handling

- **Default merge path spelling.** With no `--output`, merge restores beside the bundle. When the final retained component of the bundle path is `.` or `..`, the CLI prints a canonical absolute destination, including the Windows-only `\\?\` prefix when present. Ordinary named bundle paths keep their existing spelling. A bundle at a filesystem root requires `--output`. Windows trailing-dot and trailing-space name handling is outside this guarantee. A concurrent replacement of the bundle path between manifest validation and canonicalization can change the directory used for the default destination.
- **Temporary files and directory sync.** Chunker writes chunks, manifests, and merged output to a sibling path ending in `.tmp`, syncs the file with `sync_all()`, closes it, then atomically renames it. On error, cancellation, or panic unwinding, the cleanup guard attempts to delete the temporary file it owns. On Linux, Merge then attempts to open and sync the destination parent directory (`.` for a bare relative filename): `EINVAL`, `ENOTSUP`, and `EOPNOTSUPP` on a confirmed directory succeed without a directory-durability claim, while other open, directory-check, or sync errors return an operational error while leaving the renamed file in place. Merge success on Windows and macOS carries no directory-sync guarantee. Split, manifest saves, and recovery do not sync the parent directory after rename.
- **Occupied temp names.** At startup, split removes `manifest.json.tmp` and temporary files named exactly like a Chunker chunk with `.tmp` appended, such as `part-0009.chk.tmp` or `part-10000.chk.tmp`. Split preserves lookalikes such as `part-notes.chk.tmp` and `part-9.chk`. When a writer creates a temporary file, it requires an unused name. If the OS reports `AlreadyExists`, Chunker says to remove the entry only if it is a leftover from an earlier run. Other failures use the OS diagnostic. A directory at the temp path can produce “Access denied” on Windows.
- **Concurrent writes.** Concurrent splits into the same bundle are unsupported. Without `--force`, merge checks the destination before writing and again before renaming. If another process creates the destination after the final check, whether rename replaces it depends on the platform.
- **Filenames.** Split requires a UTF-8 input path. Chunker rejects some names that Linux allows so bundles can be used on Windows. Examples include `notes?.txt`, reserved device names such as `CON.txt`, and names ending in a space or dot. Filesystem filename and path length limits still apply, including to the added `.chunks` and `.tmp` suffixes.
- **Memory and empty files.** Chunk payloads are streamed using fixed 1 MiB I/O buffers. Chunker enforces a 32 MiB (33,554,432-byte) limit on manifest JSON when loading, splitting, or saving atomically, with no override. Loading checks the opened file’s size before parsing and reads at most the limit plus one byte to detect overflow. Split checks the predicted size before changing the bundle, and atomic save enforces the limit while writing. The parsed manifest, including all chunk records, still lives in memory and can use more memory than the serialized JSON. Splitting a zero-byte file creates a manifest with zero chunks and the BLAKE3 hash of empty input. Merging that bundle restores a zero-byte file.
- **Forced-merge filename aliases.** The non-Windows bundle-member guard includes a `canonicalize` fallback for additional alias spellings. That branch has no runtime coverage from the reviewed Linux and macOS runs. On Windows, the guard permits an absent filename only when lookup returns raw OS error 2. An unused ordinary long output name inside the bundle can therefore be refused when Windows returns raw error 3.

## Verification, resume, and cancellation

### What verification checks

The Rust library in `core/` does the file work for both the CLI in `cli/` and the desktop app in `gui/src-tauri/`. Both verify and merge validate the manifest, including its version, filenames, chunk sequence, sizes, and hash format. Chunk filenames are derived from their indexes. Before reading each chunk, Chunker checks its file size. As it reads, it checks for short or surplus data and computes both BLAKE3 hashes in one pass over the chunk data. Each chunk hash and the final whole-file hash must match the manifest. Merge writes to a temporary file and only renames it to the destination after these checks pass.

### Resuming a split

Run the same split command again after an interruption. Split rereads the source from byte zero. For each consecutive chunk already on disk, it checks the expected size and compares the bytes with the source while hashing. It keeps the matching prefix and writes from the first missing or different chunk onward. If a comparison fails after reading has started, it restores the saved whole-file hash state and rereads from that chunk’s start.

For example, if the first two chunks match and the third is missing, split keeps the first two and prints `Reused chunks: 2` after the bundle path. If the source or chunk size changes, reuse follows the same size and byte checks using the new input and chunk boundaries. Split removes surplus chunk files beyond the new count.

### Cancellation and exit codes

The first Ctrl+C requests cancellation. When the operation observes it, cleanup attempts to remove its active temporary file and the command exits with code 130. A second Ctrl+C requests a forced exit and can leave a temporary file behind. The respective notices on stderr are:

```text
[!] Cancellation requested. Cleaning up active temporary files... (Press Ctrl+C again to force exit)
[!] Force exiting immediately.
```

| Exit code | Meaning | Examples |
| --- | --- | --- |
| 0 | Success | The command completed or displayed help. |
| 1 | Operational error | Missing input, corrupt bundle, insufficient disk space, an existing merge destination without `--force`, or unconfirmed Linux merge directory sync. |
| 2 | Usage error | Unknown flag, invalid chunk size, or a regular file passed as the bundle to merge or verify. |
| 130 | Cancelled | The operation observed cancellation or a second Ctrl+C forced an exit. |

## Verification scope

- The [v0.1.0 cross-platform CI run](https://github.com/Yashdate-1199/chunker/actions/runs/46967084853) at `fdc96d1` passed formatting, Clippy, and workspace tests on Windows, Ubuntu, and macOS with Rust 1.85.0. Cargo reported 278, 252, and 252 passes respectively. These counts include 1, 5, and 2 tests that returned early because the runner lacked a required filesystem capability. See the [historical verification evidence](superpowers/EVIDENCE.md#task-11-ci-and-final-review-2026-12-03).
- The [v0.2.0 Windows CLI benchmark](benchmarks/v0.2.0-windows-cli.md) measured throughput and peak process memory on one host. The 10 GiB benchmark used the CLI and checked exit codes, chunk counts, and restored length. An independent byte comparison at that size belongs to the separate [historical stress run](superpowers/EVIDENCE.md#task-10-efficiency-and-stress-validation-2026-12-03).
- The [published release](https://github.com/Yashdate-1199/chunker/releases/tag/v0.2.0) records installed-app checks separately from CI packaging. Windows NSIS, Ubuntu Debian, and CachyOS AppImage were smoke-tested. The Apple Silicon DMG is unnotarized and macOS installed-app smoke remains unverified.
- Coverage for process signals and interactive console rendering varies by platform and terminal. Results from a single console or runner apply to that environment.

Compression, content-defined chunking, parallel chunk I/O, and encryption are outside the scope of v0.2.0.

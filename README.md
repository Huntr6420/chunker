# Chunker

Chunker is a desktop app and CLI for splitting large files into fixed-size pieces inside a `.chunks` bundle folder. You can verify a bundle on its own or merge it back into a single file. Both operations check every chunk and the whole file against the BLAKE3 hashes recorded in `manifest.json`.

**[Download Chunker v0.2.0](https://github.com/Yashdate-1199/chunker/releases/tag/v0.2.0)** · [Try the desktop app](#try-the-desktop-app) · [CLI quick start](#cli-quick-start)

![Windows capture of Chunker desktop app in Light mode after splitting studio-sample.bin into one chunk inside studio-sample.bin.chunks](assets/screenshots/chunker-v0.2.0-split-light.png)

*Windows capture: Light mode after splitting `studio-sample.bin` into one chunk.*

## Downloads

Download desktop installers, `SHA256SUMS`, and per-OS install steps from the [Chunker v0.2.0 release](https://github.com/Yashdate-1199/chunker/releases/tag/v0.2.0):

| Platform | Desktop installer | Release asset | Download |
| --- | --- | --- | --- |
| Windows x64 | NSIS installer | `Chunker_0.2.0_x64-setup.exe` | [Chunker v0.2.0 release](https://github.com/Yashdate-1199/chunker/releases/tag/v0.2.0) |
| Ubuntu x86-64 | `.deb` | `Chunker_0.2.0_amd64.deb` | [Chunker v0.2.0 release](https://github.com/Yashdate-1199/chunker/releases/tag/v0.2.0) |
| Linux x86-64 | `AppImage` | `Chunker_0.2.0_amd64.AppImage` | [Chunker v0.2.0 release](https://github.com/Yashdate-1199/chunker/releases/tag/v0.2.0) |
| macOS Apple Silicon | `.dmg` | `Chunker_0.2.0_aarch64.dmg` | [Chunker v0.2.0 release](https://github.com/Yashdate-1199/chunker/releases/tag/v0.2.0) |

> [!NOTE]
> **Signing and verification notice:** `v0.2.0` ships **unsigned** desktop packages. Verify downloads against `SHA256SUMS` and follow the OS install notes on the [v0.2.0 release page](https://github.com/Yashdate-1199/chunker/releases/tag/v0.2.0). The macOS Apple Silicon `.dmg` is **unnotarized and has not been smoke-tested on a Mac**.

## Try the desktop app

Walk through a full Split → Verify → Merge round trip with a sample file such as `studio-sample.bin` (~3 MiB; `3,145,745 bytes` in the Light mode capture above):

1. **Split:** Open **Split**, choose `studio-sample.bin`, keep the default chunk size of `500 MiB` (or choose another whole MiB size), and click **Split file**. Chunker creates `studio-sample.bin.chunks` with `manifest.json` and `part-0000.chk` (shown in the Windows Light mode capture at the top of this page).
2. **Verify:** Switch to **Verify**, select `studio-sample.bin.chunks`, and click **Verify bundle**. Chunker validates `manifest.json`, checks chunk byte sizes and per-chunk BLAKE3 digests, and confirms the whole-file master hash without modifying the bundle.

3. **Merge:** Switch to **Merge**, select `studio-sample.bin.chunks`, choose **Save as…**, name the output `restored.bin`, then click **Merge file**.

Paste this whole block into PowerShell from the folder containing both files and confirm it prints `MATCH`:

```powershell
& {
    $original = (Get-FileHash -Algorithm SHA256 -LiteralPath .\studio-sample.bin -ErrorAction Stop).Hash
    $restored = (Get-FileHash -Algorithm SHA256 -LiteralPath .\restored.bin -ErrorAction Stop).Hash

    if ($original -match '^[0-9A-Fa-f]{64}$' -and
        $restored -match '^[0-9A-Fa-f]{64}$' -and
        $original -eq $restored) {
        'MATCH'
    } else {
        'MISMATCH'
    }
}
```

Chunker’s **Verify** step uses the bundle manifest’s BLAKE3 hashes to check each chunk and the reconstructed whole file. The PowerShell command independently compares the SHA-256 hashes of the original and restored files. The recorded sample hash (`2EA15CE7777A49C0208D9825DE4201ADD0BC4695E65721DA41D5EFF0F0471857`) came from merging the same bundle with the CLI and comparing `restored.bin` with `studio-sample.bin`.

![Windows capture of the Chunker Split screen in Dark mode with no file selected](assets/screenshots/chunker-v0.2.0-split-dark.png)

*Windows capture of the Split screen in Dark mode.*

## CLI quick start

With `chunker` installed and `archive.iso` in the current folder, these commands create a bundle beside the original and restore it under a second name:

```powershell
chunker split archive.iso
chunker verify archive.iso.chunks
chunker merge archive.iso.chunks --output restored.iso
```

## Build from source

The workspace has three crates: `core/` (`chunker-core`), `cli/` (Cargo package `cli`, which builds the `chunker` executable), and `gui/src-tauri/` (`chunker-gui`). The repository pins Rust `1.100.1` in `rust-toolchain.toml`, while `core/` and `cli/` target a minimum supported Rust version of `1.85` (edition `2024`).

To build the `chunker` executable from the `cli` package at the repository root:

```powershell
cargo build --release -p cli --locked
```

With Cargo’s default target directory, the executable is `target\release\chunker.exe` on Windows and `target/release/chunker` on Linux and macOS. To run `chunker` by name from other folders, install it onto your `PATH`:

```powershell
cargo install --path cli --locked
```

## Try a CLI round trip

This PowerShell example uses the Windows release build. Start **in the repository root** after running `cargo build --release -p cli --locked`. Save the executable’s path before switching to a new scratch folder:

```powershell
$chunker = (Resolve-Path .\target\release\chunker.exe).Path
$demo = New-Item -ItemType Directory -Path (Join-Path $env:TEMP ([guid]::NewGuid()))
Push-Location $demo.FullName
```

Create a 3 MiB sample with a fixed seed, split it into three chunks, and verify and restore it:

```powershell
$bytes = New-Object byte[] (3 * 1024 * 1024)
[System.Random]::new(42).NextBytes($bytes)
[System.IO.File]::WriteAllBytes((Join-Path $PWD 'sample.bin'), $bytes)

& $chunker split sample.bin --chunk-size 1
& $chunker verify .\sample.bin.chunks
& $chunker merge .\sample.bin.chunks --output restored.bin
(Get-FileHash -Path sample.bin, restored.bin -Algorithm SHA256 -ErrorAction Stop).Hash
Pop-Location
```

Captured output on Windows, in command order:

```text
Created bundle: .\sample.bin.chunks
Verified bundle: .\sample.bin.chunks
Merged file: restored.bin
069750240DA6465B4F23FAF9635C973F6CC7D85718AB784FD0A1172D49E4080B
069750240DA6465B4F23FAF9635C973F6CC7D85718AB784FD0A1172D49E4080B
```

All three Chunker commands exited with code 0. The two SHA-256 lines come from PowerShell. In your own run, compare the hash of the original with the hash of the restored file. They should match each other. Chunker writes success lines to stdout and shows progress only when stderr is a terminal.

## Bundle layout

```text
sample.bin.chunks/
├── manifest.json
├── part-0000.chk
├── part-0001.chk
└── part-0002.chk
```

Keep these files together. The manifest records the original filename, file size, whole-file hash, chunk size, and the name, size, index, and hash of each chunk. The last chunk can be shorter than the rest. Pass the **bundle folder** to both `verify` and `merge`.

## Command reference

| Command | Arguments and defaults | Success output |
| --- | --- | --- |
| `chunker split <INPUT> [--output <DIR>] [--chunk-size <MiB>]` | Creates `<filename>.chunks` inside the output directory. The default is the input file’s parent, or the current folder for a bare filename. Chunk size is a whole number of MiB (1,048,576 bytes each), minimum 1 and default 500. | `Created bundle: <bundle path>`. When split reuses one or more chunks, it adds a second line, `Reused chunks: <n>`. |
| `chunker verify <BUNDLE>` | Reads the bundle and checks its integrity without creating a merged file. | `Verified bundle: <bundle path>` |
| `chunker merge <BUNDLE> [--output <PATH>] [--force]` | By default, writes the original filename beside the bundle. An existing output directory receives that filename. A file path selects the exact destination. Use `--force` to allow replacement of an existing file. | `Merged file: <destination path>` |

### What verification checks

The Rust library in `core/` does the file work for both the CLI in `cli/` and the desktop app in `gui/src-tauri/`. Both verify and merge validate the manifest, including its version, filenames, chunk sequence, sizes, and hash format. Chunk filenames are derived from their indexes. Before reading each chunk, Chunker checks its file size. As it reads, it checks for short or surplus data and computes both BLAKE3 hashes in one pass over the chunk data. Each chunk hash and the final whole-file hash must match the manifest. Merge writes to a temporary file and only renames it to the destination after these checks pass.

### Resuming a split

Run the same split command again after an interruption. Split rereads the source from byte zero. For each consecutive chunk already on disk, it checks the expected size and compares the bytes with the source while hashing. It keeps the matching prefix and writes from the first missing or different chunk onward. If a comparison fails after reading has started, it restores the saved whole-file hash state and rereads from that chunk’s start.

For example, if the first two chunks match and the third is missing, split keeps the first two and prints `Reused chunks: 2` after the bundle path. If the source or chunk size changes, reuse follows the same size and byte checks using the new input and chunk boundaries. Split removes surplus chunk files beyond the new count.

### Cancellation and exit codes

The first Ctrl+C requests cancellation. When the operation observes it, cleanup attempts to remove its active temporary file and the command exits with code 130. A second Ctrl+C forces an immediate exit and can leave a temporary file behind. The respective notices on stderr are:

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

## File handling and limits

- **Default merge path spelling.** With no `--output`, merge restores beside the bundle. When the final retained component of the bundle path is `.` or `..`, the CLI prints a canonical absolute destination, including the Windows-only `\\?\` prefix when present. Ordinary named bundle paths keep their existing spelling. A bundle at a filesystem root requires `--output`. Windows trailing-dot and trailing-space name handling is outside this guarantee. A concurrent replacement of the bundle path between manifest validation and canonicalization can change the directory used for the default destination.
- **Temporary files and directory sync.** Chunker writes chunks, manifests, and merged output to a sibling path ending in `.tmp`, syncs the file with `sync_all()`, closes it, then atomically renames it. On error, cancellation, or panic unwinding, the cleanup guard attempts to delete the temporary file it owns. On Linux, Merge then attempts to open and sync the destination parent directory (`.` for a bare relative filename): `EINVAL`, `ENOTSUP`, and `EOPNOTSUPP` on a confirmed directory succeed without a directory-durability claim, while other open, directory-check, or sync errors return an operational error while leaving the renamed file in place. Merge success on Windows and macOS carries no directory-sync guarantee. Split, manifest saves, and recovery do not sync the parent directory after rename.
- **Occupied temp names.** At startup, split removes `manifest.json.tmp` and temporary files named exactly like a Chunker chunk with `.tmp` appended, such as `part-0009.chk.tmp` or `part-10000.chk.tmp`. Split preserves lookalikes such as `part-notes.chk.tmp` and `part-9.chk`. When a writer creates a temporary file, it requires an unused name. If the OS reports `AlreadyExists`, Chunker says to remove the entry only if it is a leftover from an earlier run. Other failures use the OS diagnostic. A directory at the temp path can produce “Access denied” on Windows.
- **Concurrent writes.** Concurrent splits into the same bundle are unsupported. Without `--force`, merge checks the destination before writing and again before renaming. If another process creates the destination after the final check, whether rename replaces it depends on the platform.
- **Filenames.** Split requires a UTF-8 input path. Chunker rejects some names that Linux allows so bundles can be used on Windows. Examples include `notes?.txt`, reserved device names such as `CON.txt`, and names ending in a space or dot. Filesystem filename and path length limits still apply, including to the added `.chunks` and `.tmp` suffixes.
- **Memory and empty files.** Chunk payloads are streamed using fixed 1 MiB I/O buffers. Chunker enforces a 32 MiB (33,554,432-byte) limit on manifest JSON when loading, splitting, or saving atomically, with no override. Loading checks the opened file’s size before parsing and reads at most the limit plus one byte to detect overflow. Split checks the predicted size before changing the bundle, and atomic save enforces the limit while writing. The parsed manifest, including all chunk records, still lives in memory and can use more memory than the serialized JSON. Splitting a zero-byte file creates a manifest with zero chunks and the BLAKE3 hash of empty input. Merging that bundle restores a zero-byte file.
- **Forced-merge filename aliases.** The non-Windows bundle-member guard includes a `canonicalize` fallback for additional alias spellings. That branch has no runtime coverage from the reviewed Linux and macOS runs. On Windows, the guard permits an absent filename only when lookup returns raw OS error 2. An unused ordinary long output name inside the bundle can therefore be refused when Windows returns raw error 3.

## Verification status

- **Core and CLI (`v0.1.0` baseline):** Formatting, Clippy, and workspace tests passed on Windows, Ubuntu, and macOS with Rust 1.85.0 in [Task 11 CI](https://github.com/Yashdate-1199/chunker/actions/runs/46967084853) at commit `fdc96d1`. Cargo reported 278 passes on Windows, 252 on Ubuntu, and 252 on macOS. Those totals include 1, 5, and 2 tests, respectively, that returned early because the runner lacked the required filesystem capability. The reviewed logs are summarized in [the Task 11 evidence](docs/superpowers/EVIDENCE.md#task-11-ci-and-final-review-2026-12-03).
- **Desktop (`v0.2.0`):** Published desktop installers target Windows x64 (`Chunker_0.2.0_x64-setup.exe`), Ubuntu x86-64 (`Chunker_0.2.0_amd64.deb`), Linux x86-64 (`Chunker_0.2.0_amd64.AppImage`), and macOS Apple Silicon (`Chunker_0.2.0_aarch64.dmg`). All `v0.2.0` packages are unsigned, and the Apple Silicon `.dmg` is unnotarized and has not been smoke-tested on a Mac.

Windows is the primary development platform. The opt-in 10 GiB round trip and performance benchmarks ran on Windows only. See the [v0.2.0 Windows CLI benchmark](docs/benchmarks/v0.2.0-windows-cli.md) for throughput and peak process memory by operation. Real Ctrl+C delivery and live progress rendering in an interactive terminal remain unverified.

Compression, content-defined chunking, parallel chunk I/O, and encryption are outside the scope of `v0.2.0`.

## License

Chunker is licensed under the [GNU General Public License version 3 only](LICENSE).

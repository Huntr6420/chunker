# Chunker status

## Current task and next handoff

**v0.2.0: Tauri v2 Desktop GUI.** The [approved GUI design](specs/2026-12-05-tauri-gui-design.md) wraps the existing split, verify, and merge operations. Task 1A is merged. After the GUI documentation lands, the next handoff is the five owner choices for Task 1B, which adds the Tauri workspace scaffold, placeholder icons, and Ubuntu WebKitGTK CI packages together. Downloader promotion, `locations.json`, the [single-pass master-hashing draft](specs/2026-12-05-single-pass-master-hashing-for-downloads.md), and the Download tab remain deferred to v0.3.0.

**Post-v0.1.0 download prototype phase closed at `eb26cc1`.** Codex and Gemini Neon signed off on reviewed head `dda5bd8`. The [PR CI logs](https://github.com/Huntr6420/chunker/actions/runs/47515856011) confirm the exact truncated-chunk test passed on Windows, Ubuntu, and macOS. [PR #9](https://github.com/Huntr6420/chunker/pull/9) merged at `eb26cc1` with the same tree. [Post-merge CI](https://github.com/Huntr6420/chunker/actions/runs/47516315624) passed on all three platforms.

## Release and main baseline

- The source release is [`v0.1.0`](https://github.com/Huntr6420/chunker/releases/tag/v0.1.0) at `8701c8b`. It predates the manifest cap.
- Task 1A merged into GitHub `main` at `2962bff`. Rust is pinned to 1.92.0 and the core and CLI Rust version floors remain at 1.85. Post-merge CI passed on Windows, Ubuntu, and macOS. [PR #10](https://github.com/Huntr6420/chunker/pull/10) · [Post-merge CI](https://github.com/Huntr6420/chunker/actions/runs/47519131472)
- The earlier baseline includes the manifest cap (PR #6), simulated download (PR #7), deterministic zero-byte split cancellation test (PR #8), and test-only localhost HTTP download (PR #9). [Earlier merge evidence](EVIDENCE.md#manifest-size-cap-pr-6)

## Active architecture decisions

- Load, split, and atomic save enforce an inclusive **32 MiB (33,554,432-byte) JSON limit** with no override. Load rejects a known oversized file before reading JSON and bounds streaming reads to the limit plus one probe byte. Split checks the predicted size before changing the bundle. Atomic save enforces the limit while writing. Parsed manifest records remain in memory and their allocation can exceed the serialized byte count.
- Recovery verifies individual chunks, and verify and merge check the whole bundle. The HTTP prototype stays in core unit tests with one fixture thread and `ureq` 3.5.2 as a dev dependency with default features disabled. Chunks require a length. Manifests may omit it and still go through the bounded parser. Retry uses full chunk GETs. [Recovery plan](plans/storage-recovery-step-5.md) · [HTTP design](specs/2026-12-04-localhost-http-download-design.md)
- Split cleanup touches only recognized names. Writers create temps exclusively and arm cleanup after a successful open. Merge retains its no-follow overwrite checks, forced-output protection, and default restore path beside the bundle. [Split and temp rules](EVIDENCE.md#split-and-manifest-temp-file-hardening-review) · [Merge path decisions](EVIDENCE.md#default-output-correction-planning-2026-12-02)
- The owner controls prompt release and integration. Codex asks for explicit authorization for each commit, push, or PR. The owner prefers direct pushes for small doc-only changes and PRs for file-handling changes. [Working rules](../../AGENTS.md)

## Remaining limits

- Manifest authenticity, remote providers, and a user-facing downloader remain open. An abrupt stop can leave a temp or marker that recovery refuses. Markers bind to the master hash and can match two layouts of the same source. Concurrent recovery and path swaps between inspection and open remain outside the prototype.
- Concurrent splits and the final no-force merge race remain documented limits. On Windows, raw lookup error 3 can block an unused long output name. The non-Windows alias fallback lacks runtime coverage. For nonempty bundles, pass the directory to `verify_bundle`. [File-handling limits](../../README.md#file-handling-and-limits) · [Path evidence](EVIDENCE.md#step-4b-cross-platform-evidence-2026-12-02)
- Remaining test gaps include interactive progress, real signal delivery and handler-install failure, closed stdout and bundle preservation after stdout failure, surplus-counter overflow, zero-byte free space, and Windows verify symlinks. [Open coverage](EVIDENCE.md#open-items)
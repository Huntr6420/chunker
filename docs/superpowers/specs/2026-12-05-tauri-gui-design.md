# Chunker v0.2.0 Desktop GUI design

**Approved** · 2026-12-05

v0.2.0 wraps Chunker's existing split, verify, and merge operations in a Tauri v2 desktop app. The Rust core remains a headless, synchronous library. The downloader stays test-only. Downloader promotion, the `locations.json` sidecar, single-pass master hashing, and the Download tab are deferred to v0.3.0. See the [deferred hashing draft](2026-12-05-single-pass-master-hashing-for-downloads.md).

## 1. Workspace and toolchain

### 1.1 Workspace layout

```text
chunker/
├── Cargo.toml              # members = ["core", "cli", "gui/src-tauri"]
├── Cargo.lock              # committed
├── rust-toolchain.toml     # pinned to 1.92.0
├── core/                   # existing headless library
├── cli/                    # existing chunker binary
└── gui/
    ├── ui/
    │   ├── index.html
    │   ├── styles.css
    │   └── app.js
    └── src-tauri/
        ├── Cargo.toml
        ├── build.rs        # calls tauri_build::build()
        ├── tauri.conf.json
        ├── icons/
        ├── capabilities/default.json
        └── src/
            ├── main.rs
            ├── lib.rs
            ├── runner.rs
            └── error.rs
```

Use plain HTML, CSS, and JavaScript. Set `build.frontendDist` to `../ui` and `app.withGlobalTauri` to `true`. Use a stable reverse-DNS application identifier and commit valid placeholder icon assets for the configured targets, including PNG, ICO, and ICNS where referenced. GUI unit tests exercise pure Rust logic without creating a window or WebView. Compiling the GUI still requires the platform's native libraries.

This spec authorizes the following dependencies in `gui/src-tauri/Cargo.toml`. Each builder prompt must also authorize the dependencies it adds, per [AGENTS.md](../../../AGENTS.md).

| Dependency | Scope |
| --- | --- |
| `chunker-core` | Local path dependency at `../../core` |
| `tauri` | Runtime, 2.13 series |
| `tauri-build` | Build dependency, 2.8 series |
| `tauri-plugin-dialog` | Runtime, v2 series |
| `serde` | Runtime with `derive` |
| `serde_json` | Runtime |
| `tempfile` | Development dependency |

Review the lockfile and gate the resolved GUI dependency graph on pinned Rust 1.92.0 using locked builds. Keep Rust edition 2024 and the existing `rust-version = "1.85"` in `core/Cargo.toml` and `cli/Cargo.toml`. The GUI adds no dependencies or changes to `core/`.

### 1.2 Keeping CI green

Task 1A lands the standalone Rust 1.92.0 pin, matching CI version checks, and any compatibility fixes required by the existing `core` and `cli` gates. Task 1B adds the workspace member, icon assets, and Linux CI installation step in the same PR. Install Ubuntu's WebKitGTK/GTK build dependencies before the workspace gate, including `libwebkit2gtk-4.1-dev`, `build-essential`, `libssl-dev`, `libayatana-appindicator3-dev`, and `librsvg2-dev`. Add `libxdo-dev` only if the resolved dependency graph requires it. [Tauri prerequisites](https://v2.tauri.app/start/prerequisites/) · [Tauri 2.13 release](https://tauri.app/release/tauri/v2.13.0/)

Windows uses WebView2. Keep Tauri's default Windows installer mode, `downloadBootstrapper`. Installation can require network access if WebView2 is missing. Split, verify, and merge perform local operations. macOS uses the system WKWebView. The owner smoke-tests the packaged Windows app, including startup and native dialogs. [Windows WebView2 installer options](https://v2.tauri.app/distribute/windows-installer/#webview2-installation-options)

## 2. Rust bridge

### 2.1 Commands and capabilities

Register the dialog plugin, manage one `JobRunner`, and register these commands with Tauri:

| Command | Operation and result |
| --- | --- |
| `run_split(input_path: PathBuf, output_dir: Option<PathBuf>, chunk_size_mib: u64, on_progress: Channel<ProgressPayload>)` | Calls `split_file`. Returns `SplitResult { bundle_path, reused_chunks }`. |
| `run_verify(bundle_path: PathBuf, on_progress: Channel<ProgressPayload>)` | Calls `verify_bundle`. Returns `VerifyResult { bundle_path }`. |
| `run_merge(bundle_path: PathBuf, output_path: Option<PathBuf>, force: bool, on_progress: Channel<ProgressPayload>)` | Calls `merge_bundle`. Returns `MergeResult { destination_path }`. |
| `cancel_operation(state: State<'_, JobRunner>)` | Sets the current job's cancellation token. Returns success when idle as well. |

The three job commands receive managed state and return `Result<…, GuiError>`. Validate the split size in Rust before starting file I/O. Reject zero as `InvalidArgument` with the reason `chunk size must be at least 1 MiB`. Convert using `checked_mul(1024 * 1024)` and reject overflow as `InvalidArgument` with the reason `chunk size is too large`. When no output folder was supplied, use the input file's parent or `.` if the parent is empty or absent.

`execute_verify` mirrors the CLI bundle check. Check for cancellation first. Then call `std::fs::metadata`. An existing non-directory returns `InvalidArgument` with the reason `Bundle path must be a directory: <path>`. A metadata `NotFound` falls through to `verify_bundle` for the core diagnostic. Other metadata errors propagate as `Io`. A directory proceeds to `verify_bundle`. Merge delegates path resolution, output protection, and integrity checks to the core.

Scope the capability to the local `main` window. Grant `dialog:allow-open`, `dialog:allow-save`, and `dialog:allow-ask`. Grant only the core permissions the UI uses, including event listen/unlisten for the close status subscription. Verify the command and channel wiring without granting the blanket `core:default` permission. Serve bundled assets and keep the CSP compatible with Tauri IPC and local scripts and styles. The JavaScript bridge uses `window.__TAURI__.core.invoke`, `window.__TAURI__.core.Channel`, and `window.__TAURI__.dialog`. Use Tauri's camelCase command argument keys in JavaScript, including `onProgress`. [Tauri commands and channels](https://v2.tauri.app/develop/calling-rust/) · [Capabilities](https://v2.tauri.app/security/capabilities/)

### 2.2 Single-job runner

Coordinate admission, cancellation, shutdown requests, and completion under the same synchronized lifecycle state. The active job owns a fresh `Arc<AtomicBool>` cancellation token initialized to false and published as part of admission. Reject another job as `JobInProgress` while one is active. Once shutdown has been requested, keep admission closed through cleanup and the final close or exit. A cancellation request after admission reaches the published token, including before the worker starts. Late cancellation of a finished job cannot affect the next job.

Acquire the RAII job guard before dispatch and move it into the worker. The three long commands are async and await `tauri::async_runtime::spawn_blocking` with owned job data. The worker invokes synchronous core functions and passes the token and progress callback through to them. The guard releases the active slot on success, error, cancellation, or panic. On completion, the same lifecycle transition takes any pending shutdown action after the core call has returned or unwound and its file guards have run. Handle worker join failure as a structured `GuiError` with code `WorkerFailed` and message `The operation could not finish because the background worker failed.` Keep locks out of core I/O, IPC, async waits, and window or app calls. The cancel command only needs the short lifecycle transition.

### 2.3 Progress

Wrap core progress in `ThrottledProgress` and deliver `ProgressPayload` through `tauri::ipc::Channel`. Use a `ProgressSink` seam so tests can record payloads in a vector. Include the operation, zero-based `current_chunk: usize`, `total_chunks: usize`, `bytes_processed: u64`, and `total_bytes: u64`.

Pass a timestamp into the throttler. Production supplies monotonic time and unit tests supply deterministic timestamps. Emit the first event immediately. Emit subsequent events when at least 75 ms have elapsed since the last emission, the chunk changes, or `bytes_processed == total_bytes`. A byte-completion event may arrive before verification, sync, or rename finishes. Show **Finalizing** until the command resolves and use its result for the success, cancellation, or error banner.

Display nonempty chunk numbers as one-based. Guard both zero total chunks and zero total bytes in any progress calculation. A zero-byte bundle can complete without progress events. Show `0 / 0 chunks` and `0 bytes` with a success result once the command resolves. Never calculate a percentage by dividing by zero.

### 2.4 Window close and macOS Quit

Use one shutdown policy for `WindowEvent::CloseRequested` and macOS Quit (`Cmd+Q`, handled through `RunEvent::ExitRequested`). Keep `close_on_finish: Arc<AtomicBool>` and track the pending shutdown target (destroy the window or exit the app) under the same lifecycle coordination as admission and completion.

1. **Idle.** Allow the requested close or exit immediately.
2. **First request during a job.** Call the appropriate `prevent_close()` or `prevent_exit()`. In the coordinated transition set `close_on_finish`, record the target, and cancel the current job. Emit `cancelling-on-close` for the UI.
3. **Graceful completion.** After worker cleanup, consume the pending action once. For a window close, call `window.destroy()` to bypass another `CloseRequested` event. For app quit, issue the app exit after cleanup and allow that exit through `ExitRequested`.
4. **Second request before cleanup finishes.** Allow immediate force-close or app exit without waiting for the worker. Window close and app quit share the same two-stage state. A force-close can leave an active `.tmp` file behind, as with the CLI's second Ctrl+C.

## 3. Three-tab UI

Use a declarative `TAB_CONFIG` for Split, Verify, and Merge. A shared Operation Status panel shows progress, chunk and byte counts, cancellation, and the result or error. Disable form inputs and operation buttons during a job and keep Cancel available. Render paths and error text with `textContent`.

| Tab | Inputs and action | Success text |
| --- | --- | --- |
| Split | Input file picker, optional output folder picker, and integer chunk size in MiB (default 500, minimum 1, step 1). **Split File** invokes `run_split`. | `Created bundle: <bundle_path>`. Add `Reused chunks: <n>` when the count is positive. |
| Verify | Bundle folder picker. **Verify Bundle** invokes `run_verify`. | `Verified bundle: <bundle_path>`. |
| Merge | Bundle folder picker and optional save path, defaulting to the original filename beside the bundle. **Merge File** invokes `run_merge`. | `Merged file: <destination_path>`. |

Use `dialog.open` for the file and folder pickers and `dialog.save` for the optional merge destination. A cancelled picker leaves the field as it was. Require a valid integer value in the split form and avoid silently rounding a JavaScript number before sending it. The Rust check still handles zero and overflow.

### 3.1 Merge overwrite consent

Always try `force: false` first. If the command returns `DestinationAlreadyExists` with a round-trippable `path`, keep the original request and form locked while calling `dialog.ask` with title `Confirm Overwrite` and warning kind. Use the message `Destination already exists:\n<path>\n\nOverwrite existing file?`. A positive answer retries once with `force: true`, the same bundle, and the exact returned path as the explicit output. Declining leaves the existing file alone. If the path cannot be sent losslessly through JSON, show the error without offering a forced retry. The existing core checks for overwriting bundle members remain in effect.

### 3.2 GUI error mapping

Serialize `GuiError { code, message, path: Option<String> }`. Populate `path` only for `DestinationAlreadyExists` when the path can round-trip through IPC. The field carries the resolved destination reported by the core. Keep any lossy display text separate from the actionable field.

| Core variant and GUI code | Displayed message |
| --- | --- |
| `InvalidArgument` | `Invalid input: {msg}` |
| `Io` | `File system error: {err}` |
| `Manifest` | `Could not read manifest.json: {err}` |
| `InvalidManifest` | `Bundle manifest is invalid: {msg}` |
| `HashMismatch` | `Integrity check failed for {file}: file data does not match expected BLAKE3 hash.` |
| `SizeMismatch` | `Size mismatch for {file}: expected {expected} bytes, found {actual} bytes.` |
| `DestinationAlreadyExists` | `File already exists: {path}` |
| `InsufficientSpace` | `Not enough free disk space at {target}: need {required} bytes, only {available} bytes available.` |
| `InvalidFilename` | `Unsafe or unsupported filename for cross-platform bundles: {name}` |
| `Cancelled` | `Operation cancelled.` |

## 4. Acceptance and verification

Headless tests use temporary directories, small files, and fake timestamps. Tests use no real threads, sleeps, or timing assumptions. Assert exact GUI error codes and full messages built independently, including the optional destination path where relevant. The owner handles graphical smoke tests.

| Case | Required evidence |
| --- | --- |
| Runner round trip | Split, verify, and merge through the runner. Assert the returned paths, reused-chunk count, and byte-for-byte restoration. |
| Single job and guard | While a guard is active, reject a reentrant admission with `JobInProgress`. After success, a returned error, and a caught simulated panic, show that the slot is released and ordinary admission works again. |
| Cancellation and shutdown transitions | Exercise the pure lifecycle transitions. Cancel is a no-op while idle and reaches the current token before worker entry. A later job starts with a clear token. Idle close and Quit proceed, the first active request defers and cancels, and the second forces. Completion consumes the correct pending action once and bars new admission while closing. |
| Throttling | Use fake timestamps to show first event, same-chunk suppression below 75 ms, emission at 75 ms, and immediate chunk-change and final-byte emission. The final-event case stays in the same chunk and within 75 ms of the previous emission. |
| Empty bundle | Split, verify, and merge a zero-byte input. Assert success, restored length of zero, and valid zero-count presentation without relying on progress events. |
| Cancellation and temp cleanup | Use a source larger than 2 MiB and a 2 MiB chunk. In the first 1 MiB progress callback, confirm the active chunk temp exists and cancel through the runner. Assert `Cancelled` and removal of the owned temp. |
| Split size and verify input | Cover 1 MiB, zero, and overflow. Cover verify with a regular file, missing path, directory, and a pre-cancelled job presented with a non-directory to prove cancellation precedence. |
| Overwrite | Refuse without force, return the resolved destination, and preserve the existing bytes. With explicit force against that path, succeed and verify the restored bytes. The manual UI smoke checks both declining and accepting the prompt. |
| Error mapping | Cover all ten core variants with exact codes and messages and confirm only an actionable destination error includes a path. |
| GUI smoke | The owner checks tabs, pickers, responsive progress, finalizing and result states, zero-byte display, overwrite consent, Cancel, and close during work. On macOS also check Quit during work and from idle. |

Future builder gates:

```sh
cargo fmt
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
rg -n -- 'MUTATION|with_extension|println!|fs::read\(' gui/src-tauri/src/
```

Capture output and exit codes. The scan should exit 1 with no matches. Run `cargo test -p chunker-gui --locked` for focused GUI coverage. For targeted mutations, back up the source, change one guard, run only the named test with `cargo test -p chunker-gui --lib --locked -- <fully-qualified-test-name> --exact`, confirm one test ran and failed, then restore and verify SHA-256 before continuing. Bypass job admission rejection to test mutual exclusion. Remove the final-event bypass to test throttling. Force every merge to test overwrite protection. Use the full workspace gate after restoring the source.

## 5. Implementation sequence

| Task | Scope and gate |
| --- | --- |
| **1A. Rust toolchain** | Standalone PR for Rust 1.92.0 and existing workspace compatibility. Confirm core and CLI gates pass on hosted Windows, Ubuntu, and macOS before adding the GUI crate. |
| **1B. Tauri scaffold** | Add the GUI workspace member, build script, minimal Rust entry points and static HTML, Tauri configuration, valid placeholder icons, lockfile update, and Ubuntu native package install in one PR. The existing workspace gates must pass on all three platforms. |
| **2. Headless runner** | Implement `runner.rs` and `error.rs`, including the shared lifecycle, deterministic throttler, wrappers, error mapping, and headless tests and mutations. Run the GUI and workspace gates. |
| **3. Commands and UI** | Connect the Tauri commands, scoped capability, close and Quit policy, and the static three-tab UI. Run the workspace gate and owner GUI smoke test. |
| **4. Release packaging** | Keep the workspace CI gate and add separate packaging jobs on Windows, Ubuntu, and macOS. Install pinned `tauri-cli` 2.13.0 via Cargo and run `cargo tauri build` from `gui/`. Use the native dependencies already introduced in Task 1B. Confirm packages build on all three platforms. [Tauri CLI](https://v2.tauri.app/reference/cli/) |

Run one task at a time and stop for owner review. The builder leaves commits and documentation to the owner and Codex under the repository working rules.

## 6. Out of scope for v0.2.0

- Theme builders, CSS frameworks, and React, Vite, or Node build tooling
- Batch queues, job history, and parallel chunk or file operations
- Drag-and-drop multi-file management and bundle file browsers
- System tray icons, background daemons, and auto-updaters
- Network providers, downloader promotion, `locations.json`, the single-pass `MasterHashTracker`, and the Download tab
- Compression, encryption, and content-defined chunking

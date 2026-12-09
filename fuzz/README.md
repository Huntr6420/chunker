# Chunker Manifest Fuzz Harness

Isolated `cargo-fuzz` workspace for Chunker's JSON manifest parser and validator.
This crate has its own `Cargo.lock` and is intentionally excluded from the root
workspace (`../Cargo.toml`).

## Scope and boundaries

`fuzz_targets/manifest.rs` delegates to `chunker_fuzz::fuzz_manifest_bytes`:

1. Caps inputs at `16 KiB` (`16,384` bytes).
2. Deserializes with `serde_json::from_slice::<Manifest>`.
3. Calls `chunker_core::validate_manifest`.
4. For accepted manifests, runs `check_accepted_manifest` to verify:
   - `version == 1` and `hash_algorithm == "blake3"`
   - Basic independent `original_file.name` safety (a subset of the production validator's rules: non-empty, not `.` or `..`, no `/`, `\`, or NUL)
   - 64-character lowercase ASCII hexadecimal digests on `original_file.blake3` and each chunk
   - Positive `chunk_size_bytes` (the 1 MiB Split/CLI minimum does not apply to manifests)
   - Exact `total_chunks == chunks.len()` and contiguous zero-based `index` values
   - Canonical `part-{index:04}.chk` chunk filenames
   - Full-sized non-final chunks and `1..=chunk_size_bytes` final chunk for nonempty files
   - `u128` chunk-size sum matching `original_file.size_bytes`
   - Zero chunks and the empty-input BLAKE3 digest for 0-byte files

**Outside this target:** This harness uses Serde's in-memory slice parser and
exercises `validate_manifest` on structural metadata only. Production streaming
reads (`load_manifest`), the `32 MiB` manifest size cap, loader I/O error
mapping, filesystem path/junction checks, and verifying chunk payload bytes
against BLAKE3 digests are covered by `core` tests rather than this harness.

## Committed inputs

- `seeds/manifest/01-empty.json` — valid 0-byte manifest with `chunk_size_bytes: 1024`
- `seeds/manifest/02-single-full-chunk.json` — valid single full-chunk manifest (`65536` bytes)
- `seeds/manifest/03-multi-chunk-partial-final.json` — valid 3-chunk manifest with partial final chunk (`10000` bytes at `4096`-byte chunks)
- `seeds/manifest/04-near-u64-max.json` — compact valid metadata manifest totaling `u64::MAX` (`18446744073709551615`) bytes across two chunks
- `dictionaries/manifest.dict` — JSON manifest field names and key literals

## Deterministic harness checks (pinned toolchain)

Run from the repository root (`chunker/`):

```sh
cargo fmt --manifest-path fuzz/Cargo.toml --check
cargo clippy --manifest-path fuzz/Cargo.toml --all-targets --locked -- -D warnings
cargo test --manifest-path fuzz/Cargo.toml --lib --locked
```

## Bounded Linux fuzz run (explicit nightly)

Install `cargo-fuzz` and a nightly toolchain (use an explicit nightly version or
dated nightly such as `nightly-YYYY-MM-DD`, leaving the repo's pinned
`rust-toolchain.toml` untouched):

```sh
rustup toolchain install nightly
cargo +nightly install cargo-fuzz
```

Create a fresh scratch directory for each run with `mktemp -d`, copy the
committed seeds into a writable scratch corpus outside the source tree,
enable integer overflow checks explicitly, and run a 60-second session:

```sh
SCRATCH="$(mktemp -d)"
mkdir -p "$SCRATCH/corpus" "$SCRATCH/artifacts" "$SCRATCH/target"
cp fuzz/seeds/manifest/*.json "$SCRATCH/corpus/"

rustc +nightly --version --verbose
cargo +nightly fuzz --version

RUSTFLAGS="${RUSTFLAGS:-} -C overflow-checks=on" \
cargo +nightly fuzz run \
  --fuzz-dir fuzz \
  --target-dir "$SCRATCH/target" \
  --debug-assertions \
  manifest \
  "$SCRATCH/corpus" \
  -- \
  -dict=fuzz/dictionaries/manifest.dict \
  -artifact_prefix="$SCRATCH/artifacts/" \
  -max_total_time=60 \
  -max_len=16384 \
  -timeout=5 \
  -rss_limit_mb=2048 \
  -seed=20261209
```

If a finding is written under `$SCRATCH/artifacts/`, record the command, full
log, and artifact path, then reproduce or minimize into scratch paths before
making any production code change:

```sh
RUSTFLAGS="${RUSTFLAGS:-} -C overflow-checks=on" \
cargo +nightly fuzz run --fuzz-dir fuzz --target-dir "$SCRATCH/target" --debug-assertions manifest "$SCRATCH/artifacts/<artifact-file>"
```

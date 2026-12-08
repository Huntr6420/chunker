mod common;

use std::fs::{File, OpenOptions};
use std::io::{ErrorKind, Read, Seek, SeekFrom, Write};
use std::path::Path;

use chunker_core::{
    ChunkerError, MIN_CHUNK_SIZE, load_manifest, merge_bundle, split_file, verify_bundle,
};
use common::{make_temp_dir, seeded_bytes};

const ROUND_TRIP_SEED: u64 = 0x5A17_0000_2026_1209;
const CORRUPTION_SEED: u64 = 0xBADA_0000_2026_1209;
const MAX_INPUT_BYTES: usize = 4 * 1024 * 1024;
const COMPARE_BUFFER_BYTES: usize = 64 * 1024;

#[derive(Clone, Copy)]
struct SplitMix64(u64);

impl SplitMix64 {
    fn new(seed: u64) -> Self {
        Self(seed)
    }

    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn next_usize(&mut self, inclusive_min: usize, inclusive_max: usize) -> usize {
        assert!(inclusive_min <= inclusive_max);
        let span = (inclusive_max - inclusive_min) as u64 + 1;
        inclusive_min + (self.next_u64() % span) as usize
    }
}

#[derive(Clone, Copy)]
enum BytePattern {
    Seeded(u64),
    Constant(u8),
    RampMod(u8),
}

struct RoundTripCase {
    len: usize,
    chunk_size: u64,
    pattern: BytePattern,
    label: &'static str,
}

struct CorruptionCase {
    len: usize,
    chunk_size: u64,
    target_chunk_selector: TargetChunk,
    offset_selector: TargetOffset,
    label: &'static str,
}

#[derive(Clone, Copy)]
enum TargetChunk {
    Fixed(usize),
    GeneratedAfterFirst,
}

#[derive(Clone, Copy)]
enum TargetOffset {
    FirstByte,
    LastByte,
    Generated,
}

fn build_bytes(len: usize, pattern: BytePattern) -> Vec<u8> {
    match pattern {
        BytePattern::Seeded(seed) => seeded_bytes(seed, len),
        BytePattern::Constant(byte) => vec![byte; len],
        BytePattern::RampMod(modulus) => (0..len).map(|i| (i % modulus as usize) as u8).collect(),
    }
}

fn describe_pattern(pattern: BytePattern) -> String {
    match pattern {
        BytePattern::Seeded(seed) => format!("payload_seed=0x{seed:016x}"),
        BytePattern::Constant(byte) => format!("pattern=constant(0x{byte:02x})"),
        BytePattern::RampMod(modulus) => format!("pattern=ramp(mod={modulus})"),
    }
}

fn expected_chunk_sizes(input_len: u64, chunk_size: u64) -> Vec<u64> {
    assert!(chunk_size > 0);
    if input_len == 0 {
        return Vec::new();
    }
    let total_chunks = input_len.div_ceil(chunk_size);
    (0..total_chunks)
        .map(|idx| {
            let start = idx * chunk_size;
            (input_len - start).min(chunk_size)
        })
        .collect()
}

fn write_all_synced(path: &Path, bytes: &[u8]) {
    let mut file = File::create(path).unwrap_or_else(|e| panic!("failed to create {path:?}: {e}"));
    file.write_all(bytes)
        .unwrap_or_else(|e| panic!("failed to write {path:?}: {e}"));
    file.sync_all()
        .unwrap_or_else(|e| panic!("failed to sync {path:?}: {e}"));
}

fn assert_file_matches_bounded(path: &Path, expected: &[u8], context: &str) {
    let mut file =
        File::open(path).unwrap_or_else(|e| panic!("{context}: failed to open {path:?}: {e}"));
    let actual_len = file
        .metadata()
        .unwrap_or_else(|e| panic!("{context}: failed to stat {path:?}: {e}"))
        .len();
    assert_eq!(
        actual_len,
        expected.len() as u64,
        "{context}: restored file length mismatch"
    );

    let mut buf = vec![0u8; COMPARE_BUFFER_BYTES];
    let mut offset = 0usize;
    loop {
        let n = match file.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) => panic!("{context}: failed reading restored file at offset {offset}: {e}"),
        };
        let end = offset.checked_add(n).unwrap_or_else(|| {
            panic!("{context}: restored file exceeded expected length while streaming")
        });
        assert!(
            end <= expected.len(),
            "{context}: restored stream read past expected end ({end} > {})",
            expected.len()
        );
        if buf[..n] != expected[offset..end] {
            let rel = buf[..n]
                .iter()
                .zip(&expected[offset..end])
                .position(|(a, b)| a != b)
                .unwrap_or(0);
            let abs_pos = offset + rel;
            panic!(
                "{context}: byte mismatch at offset {abs_pos}: expected 0x{:02x}, got 0x{:02x}",
                expected[abs_pos], buf[rel]
            );
        }
        offset = end;
    }

    assert_eq!(
        offset,
        expected.len(),
        "{context}: total streamed bytes differed from expected input length"
    );
}

fn flip_single_byte_in_file(path: &Path, offset_in_chunk: u64, mask: u8, context: &str) -> u8 {
    assert_ne!(mask, 0, "{context}: flip mask must be non-zero");
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .unwrap_or_else(|e| panic!("{context}: failed to open chunk {path:?}: {e}"));
    file.seek(SeekFrom::Start(offset_in_chunk))
        .unwrap_or_else(|e| panic!("{context}: failed seeking to {offset_in_chunk}: {e}"));
    let mut byte = [0u8; 1];
    file.read_exact(&mut byte)
        .unwrap_or_else(|e| panic!("{context}: failed reading target byte: {e}"));
    let corrupted = byte[0] ^ mask;
    file.seek(SeekFrom::Start(offset_in_chunk))
        .unwrap_or_else(|e| panic!("{context}: failed re-seeking to {offset_in_chunk}: {e}"));
    file.write_all(&[corrupted])
        .unwrap_or_else(|e| panic!("{context}: failed writing flipped byte: {e}"));
    file.sync_all()
        .unwrap_or_else(|e| panic!("{context}: failed syncing chunk {path:?}: {e}"));
    corrupted
}

#[test]
fn generated_round_trip_preserves_manifest_and_bytes() {
    let chunk_1m = MIN_CHUNK_SIZE;
    let chunk_2m = 2 * MIN_CHUNK_SIZE;
    let chunk_3m = 3 * MIN_CHUNK_SIZE;
    let chunk_choices = [chunk_1m, chunk_2m, chunk_3m];

    let mut prng = SplitMix64::new(ROUND_TRIP_SEED);

    let mut cases = vec![
        RoundTripCase {
            len: 0,
            chunk_size: chunk_1m,
            pattern: BytePattern::Seeded(prng.next_u64()),
            label: "empty",
        },
        RoundTripCase {
            len: 1,
            chunk_size: chunk_1m,
            pattern: BytePattern::Seeded(prng.next_u64()),
            label: "one-byte",
        },
        RoundTripCase {
            len: (chunk_1m - 1) as usize,
            chunk_size: chunk_1m,
            pattern: BytePattern::Seeded(prng.next_u64()),
            label: "1MiB-minus-1",
        },
        RoundTripCase {
            len: chunk_1m as usize,
            chunk_size: chunk_1m,
            pattern: BytePattern::Seeded(prng.next_u64()),
            label: "1MiB-exact",
        },
        RoundTripCase {
            len: (chunk_1m + 1) as usize,
            chunk_size: chunk_1m,
            pattern: BytePattern::Seeded(prng.next_u64()),
            label: "1MiB-plus-1",
        },
        RoundTripCase {
            len: (chunk_2m - 1) as usize,
            chunk_size: chunk_2m,
            pattern: BytePattern::Seeded(prng.next_u64()),
            label: "2MiB-minus-1",
        },
        RoundTripCase {
            len: chunk_2m as usize,
            chunk_size: chunk_2m,
            pattern: BytePattern::Seeded(prng.next_u64()),
            label: "2MiB-exact",
        },
        RoundTripCase {
            len: (chunk_2m + 1) as usize,
            chunk_size: chunk_2m,
            pattern: BytePattern::Seeded(prng.next_u64()),
            label: "2MiB-plus-1",
        },
        RoundTripCase {
            len: chunk_1m as usize + 13,
            chunk_size: chunk_1m,
            pattern: BytePattern::Constant(0x00),
            label: "all-zero-straddle",
        },
        RoundTripCase {
            len: chunk_1m as usize + 65_537,
            chunk_size: chunk_1m,
            pattern: BytePattern::Constant(0xA5),
            label: "constant-0xA5",
        },
        RoundTripCase {
            len: chunk_2m as usize + 123,
            chunk_size: chunk_1m,
            pattern: BytePattern::RampMod(251),
            label: "ramp-mod-251",
        },
        RoundTripCase {
            len: 3 * chunk_1m as usize,
            chunk_size: chunk_1m,
            pattern: BytePattern::Seeded(prng.next_u64()),
            label: "3MiB-exact-at-1MiB-chunks",
        },
        RoundTripCase {
            len: MAX_INPUT_BYTES,
            chunk_size: chunk_3m,
            pattern: BytePattern::Seeded(prng.next_u64()),
            label: "4MiB-cap-at-3MiB-chunks",
        },
    ];

    for _ in 0..10 {
        let chunk_size = chunk_choices[prng.next_usize(0, chunk_choices.len() - 1)];
        let len = prng.next_usize(2, MAX_INPUT_BYTES);
        let pattern = BytePattern::Seeded(prng.next_u64());
        cases.push(RoundTripCase {
            len,
            chunk_size,
            pattern,
            label: "generated",
        });
    }

    assert!(cases.len() <= 32, "round-trip case count exceeded 32");

    for (case_idx, case) in cases.iter().enumerate() {
        assert!(case.len <= MAX_INPUT_BYTES);
        assert!(case.chunk_size >= MIN_CHUNK_SIZE);

        let pattern_desc = describe_pattern(case.pattern);
        let ctx = format!(
            "round_trip seed=0x{ROUND_TRIP_SEED:016x} case={case_idx} ({}) {pattern_desc} input_len={} chunk_size={}",
            case.label, case.len, case.chunk_size
        );

        let temp = make_temp_dir();
        let input_path = temp.path().join("generated_input.bin");
        let bundle_parent = temp.path().join("bundles");
        std::fs::create_dir_all(&bundle_parent)
            .unwrap_or_else(|e| panic!("{ctx}: failed to create bundle parent: {e}"));
        let restored_path = temp.path().join("restored_output.bin");

        let input_bytes = build_bytes(case.len, case.pattern);
        write_all_synced(&input_path, &input_bytes);

        let summary = split_file(&input_path, &bundle_parent, case.chunk_size, None, |_| {})
            .unwrap_or_else(|e| panic!("{ctx}: split_file failed: {e}"));

        let manifest = load_manifest(&summary.bundle_path)
            .unwrap_or_else(|e| panic!("{ctx}: load_manifest failed: {e}"));

        let input_len_u64 = case.len as u64;
        let expected_sizes = expected_chunk_sizes(input_len_u64, case.chunk_size);

        assert_eq!(
            manifest.original_file.size_bytes, input_len_u64,
            "{ctx}: manifest original size mismatch"
        );
        assert_eq!(
            manifest.chunk_size_bytes, case.chunk_size,
            "{ctx}: manifest chunk size mismatch"
        );
        assert_eq!(
            manifest.total_chunks,
            expected_sizes.len(),
            "{ctx}: manifest total_chunks mismatch"
        );
        assert_eq!(
            manifest.chunks.len(),
            expected_sizes.len(),
            "{ctx}: manifest chunks len mismatch"
        );

        let expected_master_hash = blake3::hash(&input_bytes).to_hex().to_string();
        assert_eq!(
            manifest.original_file.blake3, expected_master_hash,
            "{ctx}: manifest original_file.blake3 mismatch"
        );

        let chunk_sum: u64 = manifest.chunks.iter().map(|c| c.size_bytes).sum();
        assert_eq!(
            chunk_sum, input_len_u64,
            "{ctx}: manifest chunk size sum mismatch"
        );

        for (chunk_idx, (&exp_size, chunk_info)) in expected_sizes
            .iter()
            .zip(manifest.chunks.iter())
            .enumerate()
        {
            assert_eq!(chunk_info.index, chunk_idx, "{ctx}: chunk index mismatch");
            assert_eq!(
                chunk_info.file_name,
                format!("part-{chunk_idx:04}.chk"),
                "{ctx}: chunk file_name mismatch"
            );
            assert_eq!(
                chunk_info.size_bytes, exp_size,
                "{ctx}: chunk {chunk_idx} size mismatch"
            );

            let slice_start = chunk_idx * (case.chunk_size as usize);
            let slice_end = (slice_start + (case.chunk_size as usize)).min(input_bytes.len());
            assert_eq!(
                (slice_end - slice_start) as u64,
                exp_size,
                "{ctx}: independent slice length mismatch at chunk {chunk_idx}"
            );
            let expected_chunk_hash = blake3::hash(&input_bytes[slice_start..slice_end])
                .to_hex()
                .to_string();
            assert_eq!(
                chunk_info.blake3, expected_chunk_hash,
                "{ctx}: chunk {chunk_idx} ({}) manifest blake3 mismatch before verify_bundle",
                chunk_info.file_name
            );
        }

        verify_bundle(&summary.bundle_path, None, |_| {})
            .unwrap_or_else(|e| panic!("{ctx}: verify_bundle failed: {e}"));

        let merged_path = merge_bundle(
            &summary.bundle_path,
            Some(&restored_path),
            false,
            None,
            |_| {},
        )
        .unwrap_or_else(|e| panic!("{ctx}: merge_bundle failed: {e}"));
        assert_eq!(
            merged_path, restored_path,
            "{ctx}: merge returned unexpected output path"
        );

        assert_file_matches_bounded(&restored_path, &input_bytes, &ctx);
    }
}

#[test]
fn generated_chunk_corruption_reports_chunk_hash_mismatch() {
    let chunk_1m = MIN_CHUNK_SIZE;
    let chunk_2m = 2 * MIN_CHUNK_SIZE;
    let mut prng = SplitMix64::new(CORRUPTION_SEED);

    let cases = [
        CorruptionCase {
            len: (chunk_1m + 1) as usize,
            chunk_size: chunk_1m,
            target_chunk_selector: TargetChunk::Fixed(1),
            offset_selector: TargetOffset::FirstByte,
            label: "trailing-1-byte-second-chunk",
        },
        CorruptionCase {
            len: (2 * chunk_1m + 524_288) as usize,
            chunk_size: chunk_1m,
            target_chunk_selector: TargetChunk::Fixed(2),
            offset_selector: TargetOffset::Generated,
            label: "third-chunk-middle",
        },
        CorruptionCase {
            len: (3 * chunk_1m) as usize,
            chunk_size: chunk_1m,
            target_chunk_selector: TargetChunk::Fixed(1),
            offset_selector: TargetOffset::Generated,
            label: "second-chunk-exact-multiple",
        },
        CorruptionCase {
            len: (chunk_2m + 1_572_864) as usize,
            chunk_size: chunk_2m,
            target_chunk_selector: TargetChunk::Fixed(1),
            offset_selector: TargetOffset::LastByte,
            label: "2MiB-chunks-last-byte-second-chunk",
        },
        CorruptionCase {
            len: prng.next_usize(65_537, chunk_1m as usize),
            chunk_size: chunk_1m,
            target_chunk_selector: TargetChunk::Fixed(0),
            offset_selector: TargetOffset::FirstByte,
            label: "single-chunk-generated-first-byte",
        },
        CorruptionCase {
            len: prng.next_usize((chunk_1m + 2) as usize, MAX_INPUT_BYTES),
            chunk_size: chunk_1m,
            target_chunk_selector: TargetChunk::GeneratedAfterFirst,
            offset_selector: TargetOffset::Generated,
            label: "multi-chunk-generated-after-first",
        },
    ];

    assert!(cases.len() <= 8, "corruption case count exceeded 8");
    let mut hit_after_first = false;

    for (case_idx, case) in cases.iter().enumerate() {
        assert!(case.len > 0 && case.len <= MAX_INPUT_BYTES);
        assert!(case.chunk_size >= MIN_CHUNK_SIZE);

        let chunk_sizes = expected_chunk_sizes(case.len as u64, case.chunk_size);
        let target_chunk = match case.target_chunk_selector {
            TargetChunk::Fixed(idx) => idx,
            TargetChunk::GeneratedAfterFirst => {
                assert!(chunk_sizes.len() > 1);
                prng.next_usize(1, chunk_sizes.len() - 1)
            }
        };
        if target_chunk > 0 {
            hit_after_first = true;
        }

        let target_chunk_len = chunk_sizes[target_chunk] as usize;
        let offset_in_chunk = match case.offset_selector {
            TargetOffset::FirstByte => 0,
            TargetOffset::LastByte => target_chunk_len - 1,
            TargetOffset::Generated => prng.next_usize(0, target_chunk_len - 1),
        };
        let chunk_filename = format!("part-{target_chunk:04}.chk");

        let case_seed = prng.next_u64();
        let ctx = format!(
            "corruption seed=0x{CORRUPTION_SEED:016x} payload_seed=0x{case_seed:016x} case={case_idx} ({}) input_len={} chunk_size={} target={chunk_filename} offset_in_chunk={offset_in_chunk}",
            case.label, case.len, case.chunk_size
        );

        let temp = make_temp_dir();
        let input_path = temp.path().join("source.bin");
        let bundle_parent = temp.path().join("bundles");
        std::fs::create_dir_all(&bundle_parent)
            .unwrap_or_else(|e| panic!("{ctx}: failed to create bundle parent: {e}"));

        let input_bytes = seeded_bytes(case_seed, case.len);
        write_all_synced(&input_path, &input_bytes);

        let summary = split_file(&input_path, &bundle_parent, case.chunk_size, None, |_| {})
            .unwrap_or_else(|e| panic!("{ctx}: split_file failed: {e}"));

        verify_bundle(&summary.bundle_path, None, |_| {})
            .unwrap_or_else(|e| panic!("{ctx}: clean verify_bundle failed: {e}"));

        let chunk_start = target_chunk * case.chunk_size as usize;
        let chunk_end = chunk_start + target_chunk_len;
        let orig_chunk_slice = &input_bytes[chunk_start..chunk_end];
        let expected_hash = blake3::hash(orig_chunk_slice).to_hex().to_string();

        let mut modified_chunk = orig_chunk_slice.to_vec();
        modified_chunk[offset_in_chunk] ^= 0x5A;
        let actual_hash = blake3::hash(&modified_chunk).to_hex().to_string();
        assert_ne!(
            expected_hash, actual_hash,
            "{ctx}: corrupted chunk hash unexpectedly collided"
        );

        let chunk_path = summary.bundle_path.join(&chunk_filename);
        let written_byte =
            flip_single_byte_in_file(&chunk_path, offset_in_chunk as u64, 0x5A, &ctx);
        assert_eq!(written_byte, modified_chunk[offset_in_chunk]);

        let post_len = std::fs::metadata(&chunk_path)
            .unwrap_or_else(|e| panic!("{ctx}: failed to stat corrupted chunk: {e}"))
            .len();
        assert_eq!(
            post_len, target_chunk_len as u64,
            "{ctx}: chunk file length changed after 1-byte flip"
        );

        let err = verify_bundle(&summary.bundle_path, None, |_| {}).expect_err(&format!(
            "{ctx}: corrupted chunk unexpectedly passed verify"
        ));

        let expected_display = format!(
            "Hash mismatch for {chunk_filename}: expected {expected_hash}, got {actual_hash}"
        );
        let displayed = err.to_string();

        match err {
            ChunkerError::HashMismatch {
                file,
                expected,
                actual,
            } => {
                assert_eq!(
                    file, chunk_filename,
                    "{ctx}: expected per-chunk HashMismatch for {chunk_filename}, got file={file} ({displayed})"
                );
                assert_eq!(expected, expected_hash, "{ctx}: expected hash mismatch");
                assert_eq!(actual, actual_hash, "{ctx}: actual hash mismatch");
                assert_eq!(
                    displayed, expected_display,
                    "{ctx}: displayed error text mismatch"
                );
            }
            other => {
                panic!("{ctx}: expected ChunkerError::HashMismatch, got {other:?} ({displayed})");
            }
        }
    }

    assert!(
        hit_after_first,
        "corruption suite did not exercise a chunk after index 0"
    );
}

use chunker_core::{Manifest, validate_manifest};

/// Maximum manifest byte slice length accepted by the bounded fuzz harness (16 KiB).
pub const MAX_FUZZ_INPUT_BYTES: usize = 16 * 1024;

/// Known BLAKE3 digest of an empty (`b""`) input in 64-character lowercase hex.
pub const EMPTY_BLAKE3_HEX: &str =
    "af1349b9f5f9a1a6a0404dea36dcc9499bcb25c9adc112b7cc9a93cae41f3262";

/// Runs the bounded manifest fuzz harness over raw bytes.
///
/// Parse failures and validator rejections end cleanly; accepted manifests are
/// verified against independent structural invariants.
pub fn fuzz_manifest_bytes(data: &[u8]) {
    if data.len() > MAX_FUZZ_INPUT_BYTES {
        return;
    }

    let Ok(manifest) = serde_json::from_slice::<Manifest>(data) else {
        return;
    };

    if validate_manifest(&manifest).is_err() {
        return;
    }

    if let Err(reason) = check_accepted_manifest(&manifest) {
        panic!("validate_manifest accepted an invalid manifest: {reason}");
    }
}

/// Independently verifies structural invariants on a manifest accepted by `validate_manifest`.
pub fn check_accepted_manifest(manifest: &Manifest) -> Result<(), String> {
    if manifest.version != 1 {
        return Err(format!("expected version 1, got {}", manifest.version));
    }
    if manifest.hash_algorithm != "blake3" {
        return Err(format!(
            "expected hash_algorithm 'blake3', got {:?}",
            manifest.hash_algorithm
        ));
    }

    check_basic_original_name(&manifest.original_file.name)?;

    if !is_lower_hex_64(&manifest.original_file.blake3) {
        return Err(format!(
            "original_file.blake3 is not 64 lowercase hex chars: {:?}",
            manifest.original_file.blake3
        ));
    }

    if manifest.chunk_size_bytes == 0 {
        return Err("chunk_size_bytes must be positive".to_string());
    }

    if manifest.total_chunks != manifest.chunks.len() {
        return Err(format!(
            "total_chunks ({}) != chunks.len() ({})",
            manifest.total_chunks,
            manifest.chunks.len()
        ));
    }

    if manifest.original_file.size_bytes == 0 {
        if manifest.total_chunks != 0 || !manifest.chunks.is_empty() {
            return Err("empty file manifest must have 0 chunks".to_string());
        }
        if manifest.original_file.blake3 != EMPTY_BLAKE3_HEX {
            return Err(format!(
                "empty file hash mismatch: expected {EMPTY_BLAKE3_HEX}, got {}",
                manifest.original_file.blake3
            ));
        }
        return Ok(());
    }

    if manifest.chunks.is_empty() {
        return Err("nonempty file manifest must contain at least one chunk".to_string());
    }

    let last_index = manifest.chunks.len() - 1;
    let mut sum_bytes: u128 = 0;

    for (expected_index, chunk) in manifest.chunks.iter().enumerate() {
        if chunk.index != expected_index {
            return Err(format!(
                "non-contiguous chunk index: expected {expected_index}, got {}",
                chunk.index
            ));
        }

        let expected_name = format!("part-{expected_index:04}.chk");
        if chunk.file_name != expected_name {
            return Err(format!(
                "chunk {expected_index} filename mismatch: expected {expected_name}, got {:?}",
                chunk.file_name
            ));
        }

        if !is_lower_hex_64(&chunk.blake3) {
            return Err(format!(
                "chunk {expected_index} blake3 is not 64 lowercase hex chars: {:?}",
                chunk.blake3
            ));
        }

        if expected_index < last_index {
            if chunk.size_bytes != manifest.chunk_size_bytes {
                return Err(format!(
                    "non-final chunk {expected_index} size {} != chunk_size_bytes {}",
                    chunk.size_bytes, manifest.chunk_size_bytes
                ));
            }
        } else if chunk.size_bytes == 0 || chunk.size_bytes > manifest.chunk_size_bytes {
            return Err(format!(
                "final chunk {expected_index} size {} out of range 1..={}",
                chunk.size_bytes, manifest.chunk_size_bytes
            ));
        }

        sum_bytes = sum_bytes
            .checked_add(u128::from(chunk.size_bytes))
            .ok_or_else(|| "u128 chunk-size sum overflowed".to_string())?;
    }

    let declared_size = u128::from(manifest.original_file.size_bytes);
    if sum_bytes != declared_size {
        return Err(format!(
            "chunk size sum ({sum_bytes}) != original_file.size_bytes ({declared_size})"
        ));
    }

    Ok(())
}

fn is_lower_hex_64(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn check_basic_original_name(name: &str) -> Result<(), String> {
    if name.is_empty() || name == "." || name == ".." {
        return Err(format!("invalid original_file.name: {name:?}"));
    }
    if name.contains('/') || name.contains('\\') || name.contains('\0') {
        return Err(format!(
            "original_file.name contains path separator or NUL: {name:?}"
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::File;
    use std::io::{ErrorKind, Read};
    use std::path::{Path, PathBuf};

    fn read_bounded(path: &Path, max_bytes: usize) -> std::io::Result<Vec<u8>> {
        let file = File::open(path)?;
        let mut reader = file.take((max_bytes as u64).saturating_add(1));
        let mut buf = Vec::new();
        loop {
            let mut chunk = [0u8; 4096];
            match reader.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => buf.extend_from_slice(&chunk[..n]),
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            }
        }
        assert!(
            buf.len() <= max_bytes,
            "seed {} exceeded {max_bytes}-byte fuzz limit ({} bytes)",
            path.display(),
            buf.len()
        );
        Ok(buf)
    }

    fn seed_paths() -> Vec<PathBuf> {
        let seeds_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("seeds")
            .join("manifest");
        let mut paths: Vec<PathBuf> = std::fs::read_dir(&seeds_dir)
            .expect("read fuzz/seeds/manifest directory")
            .map(|entry| entry.expect("seed dir entry").path())
            .filter(|path| path.is_file())
            .collect();
        paths.sort();
        paths
    }

    #[test]
    fn committed_seeds_deserialize_validate_and_pass_independent_checker() {
        let paths = seed_paths();
        assert_eq!(
            paths.len(),
            4,
            "expected exactly four committed manifest seeds, got {paths:?}"
        );

        let mut saw_sub_mib_chunk_size = false;
        for path in &paths {
            let bytes = read_bounded(path, MAX_FUZZ_INPUT_BYTES)
                .unwrap_or_else(|e| panic!("failed reading seed {}: {e}", path.display()));
            let manifest: Manifest = serde_json::from_slice(&bytes)
                .unwrap_or_else(|e| panic!("seed {} failed JSON parse: {e}", path.display()));
            validate_manifest(&manifest).unwrap_or_else(|e| {
                panic!("seed {} rejected by validate_manifest: {e}", path.display())
            });
            check_accepted_manifest(&manifest).unwrap_or_else(|e| {
                panic!("seed {} failed independent checker: {e}", path.display())
            });
            if manifest.chunk_size_bytes < chunker_core::MIN_CHUNK_SIZE {
                saw_sub_mib_chunk_size = true;
            }
            fuzz_manifest_bytes(&bytes);
        }

        assert!(
            saw_sub_mib_chunk_size,
            "expected at least one seed with positive chunk_size_bytes below 1 MiB"
        );
    }

    #[test]
    fn negative_control_rejects_inconsistent_byte_total() {
        let seed_path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("seeds")
            .join("manifest")
            .join("03-multi-chunk-partial-final.json");
        let bytes = read_bounded(&seed_path, MAX_FUZZ_INPUT_BYTES).unwrap();
        let mut manifest: Manifest = serde_json::from_slice(&bytes).unwrap();

        // Bypass validate_manifest and feed an inconsistent byte total directly to the checker.
        manifest.original_file.size_bytes = manifest.original_file.size_bytes.saturating_add(1);

        let err = check_accepted_manifest(&manifest)
            .expect_err("independent checker must reject inconsistent byte total");
        assert!(
            err.contains("chunk size sum"),
            "unexpected rejection reason for inconsistent byte total: {err}"
        );
    }

    #[test]
    fn fuzz_manifest_bytes_ignores_oversized_malformed_and_invalid_inputs() {
        let oversized = vec![b' '; MAX_FUZZ_INPUT_BYTES + 1];
        fuzz_manifest_bytes(&oversized);
        fuzz_manifest_bytes(br#"{"version":"wrong"}"#);
        fuzz_manifest_bytes(
            br#"{
              "version": 1,
              "hash_algorithm": "blake3",
              "original_file": {
                "name": "../escape.bin",
                "size_bytes": 0,
                "blake3": "af1349b9f5f9a1a6a0404dea36dcc9499bcb25c9adc112b7cc9a93cae41f3262"
              },
              "chunk_size_bytes": 1024,
              "total_chunks": 0,
              "chunks": []
            }"#,
        );
    }

    #[test]
    fn negative_control_rejects_u64_wrapping_chunk_sum() {
        let seed_path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("seeds")
            .join("manifest")
            .join("04-near-u64-max.json");
        let bytes = read_bounded(&seed_path, MAX_FUZZ_INPUT_BYTES).unwrap();
        let mut manifest: Manifest = serde_json::from_slice(&bytes).unwrap();

        manifest.chunk_size_bytes = u64::MAX;
        manifest.chunks[0].size_bytes = u64::MAX;
        manifest.chunks[1].size_bytes = 2;
        manifest.original_file.size_bytes = 1;

        let checker_err = check_accepted_manifest(&manifest)
            .expect_err("independent checker must reject u64-wrapping chunk sum");
        assert_eq!(
            checker_err,
            "chunk size sum (18446744073709551617) != original_file.size_bytes (1)"
        );

        match validate_manifest(&manifest) {
            Err(ref err @ chunker_core::ChunkerError::InvalidManifest(ref msg)) => {
                assert_eq!(msg, "Chunk size sum overflowed u64");
                assert_eq!(
                    err.to_string(),
                    "Invalid manifest: Chunk size sum overflowed u64"
                );
            }
            other => panic!("expected ChunkerError::InvalidManifest, got {other:?}"),
        }
    }
}

//! Explicit 10 GiB release round-trip stress test on `D:\`.
//!
//! Disk requirement: at least 40 GiB free on `D:\` before generating fixtures
//! (10 GiB deterministic source + ~10 GiB bundle chunks + 10 GiB restored output
//! coexist during the run, ~30 GiB total payload).
//!
//! Run explicitly in release mode (ignored in ordinary workspace and CI runs):
//! ```powershell
//! cargo test --release -p chunker-core --test stress_round_trip_test -- --ignored --nocapture
//! ```

use std::fs::File;
use std::io::{BufWriter, ErrorKind, Read, Write};
use std::path::Path;

use chunker_core::DEFAULT_CHUNK_SIZE;
use chunker_core::error::ChunkerError;
use chunker_core::manifest::load_manifest;
use chunker_core::merge::merge_bundle;
use chunker_core::split::split_file;
use chunker_core::verify::verify_bundle;

const ONE_MIB: usize = 1024 * 1024;
const TEN_GIB_BYTES: u64 = 10 * 1024 * 1024 * 1024;
const REQUIRED_FREE_BYTES: u64 = 40 * 1024 * 1024 * 1024;

fn fill_splitmix64(state: &mut u64, buf: &mut [u8]) {
    let mut offset = 0usize;
    while offset < buf.len() {
        *state = state.wrapping_add(0x9e3779b97f4a7c15);
        let mut z = *state;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d049bb133111eb);
        z ^= z >> 31;

        let word = z.to_le_bytes();
        let take = (buf.len() - offset).min(8);
        buf[offset..offset + take].copy_from_slice(&word[..take]);
        offset += take;
    }
}

fn generate_deterministic_file(path: &Path, total_bytes: u64, seed: u64) {
    let file = File::create(path).expect("create deterministic stress source file");
    let mut writer = BufWriter::with_capacity(ONE_MIB, file);
    let mut buf = vec![0u8; ONE_MIB];
    let mut state = seed;
    let mut written = 0u64;

    while written < total_bytes {
        let to_write = (total_bytes - written).min(ONE_MIB as u64) as usize;
        let slice = &mut buf[..to_write];
        fill_splitmix64(&mut state, slice);
        writer
            .write_all(slice)
            .expect("write deterministic stress chunk");
        written += to_write as u64;
    }

    writer.flush().expect("flush deterministic stress source");
    writer
        .into_inner()
        .expect("unwrap stress source writer")
        .sync_all()
        .expect("sync deterministic stress source");
}

fn read_up_to_retrying(file: &mut File, buf: &mut [u8]) -> std::io::Result<usize> {
    let mut total = 0usize;
    while total < buf.len() {
        match file.read(&mut buf[total..]) {
            Ok(0) => break,
            Ok(n) => total += n,
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(total)
}

fn read_probe_eof_retrying(file: &mut File, buf: &mut [u8; 1]) -> std::io::Result<usize> {
    loop {
        match file.read(buf) {
            Ok(n) => return Ok(n),
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
}

fn stream_compare_files(expected_path: &Path, actual_path: &Path, expected_len: u64) {
    let mut expected_file = File::open(expected_path).expect("open source file for comparison");
    let mut actual_file = File::open(actual_path).expect("open restored file for comparison");

    assert_eq!(
        expected_file.metadata().expect("source metadata").len(),
        expected_len,
        "source file length mismatch"
    );
    assert_eq!(
        actual_file.metadata().expect("restored metadata").len(),
        expected_len,
        "restored file length mismatch"
    );

    let mut expected_buf = vec![0u8; ONE_MIB];
    let mut actual_buf = vec![0u8; ONE_MIB];
    let mut total_compared = 0u64;

    loop {
        let exp_n = read_up_to_retrying(&mut expected_file, &mut expected_buf)
            .expect("bounded source read");
        let act_n =
            read_up_to_retrying(&mut actual_file, &mut actual_buf).expect("bounded restored read");
        assert_eq!(
            exp_n, act_n,
            "byte count mismatch at offset {total_compared}"
        );
        if exp_n == 0 {
            break;
        }
        assert_eq!(
            &expected_buf[..exp_n],
            &actual_buf[..act_n],
            "payload mismatch in block starting at offset {total_compared}"
        );
        total_compared += exp_n as u64;
    }

    let mut probe = [0u8; 1];
    assert_eq!(
        read_probe_eof_retrying(&mut expected_file, &mut probe).expect("source EOF probe"),
        0,
        "source must remain at EOF"
    );
    assert_eq!(
        read_probe_eof_retrying(&mut actual_file, &mut probe).expect("restored EOF probe"),
        0,
        "restored file must remain at EOF"
    );
    assert_eq!(
        total_compared, expected_len,
        "compared byte count must equal expected 10 GiB length"
    );
}

#[test]
#[ignore = "requires at least 40 GiB free on D:\\ (~30 GiB coexisting payload); run explicitly in release mode with cargo test --release -p chunker-core --test stress_round_trip_test -- --ignored --nocapture"]
fn stress_round_trip_10_gib() {
    let scratch_root = Path::new(r"D:\");
    assert!(
        scratch_root.is_dir(),
        "Explicit scratch drive D:\\ is required for stress_round_trip_10_gib"
    );

    let run_dir = tempfile::Builder::new()
        .prefix("chunker_stress_10gib_")
        .tempdir_in(scratch_root)
        .expect("create fresh test-owned directory on D:\\");

    match chunker_core::check_free_space(run_dir.path(), REQUIRED_FREE_BYTES, 0, 0) {
        Ok(()) => {}
        Err(ChunkerError::InsufficientSpace {
            required,
            available,
            target,
        }) => {
            panic!(
                "Insufficient free disk space on {} for 10 GiB stress test: required {} bytes ({:.2} GiB), available {} bytes ({:.2} GiB)",
                target.display(),
                required,
                required as f64 / (1024.0 * 1024.0 * 1024.0),
                available,
                available as f64 / (1024.0 * 1024.0 * 1024.0),
            );
        }
        Err(other) => panic!("free space check failed unexpectedly: {other}"),
    }

    let source_dir = run_dir.path().join("source");
    let bundle_parent = run_dir.path().join("bundle_parent");
    let restore_dir = run_dir.path().join("restored");
    std::fs::create_dir_all(&source_dir).expect("create stress source dir");
    std::fs::create_dir_all(&bundle_parent).expect("create stress bundle parent dir");
    std::fs::create_dir_all(&restore_dir).expect("create stress restore dir");

    let source_path = source_dir.join("stress_10gib.bin");
    generate_deterministic_file(&source_path, TEN_GIB_BYTES, 0x0010_64B1_2026_1203);

    let split_summary = split_file(
        &source_path,
        &bundle_parent,
        DEFAULT_CHUNK_SIZE,
        None,
        |_| {},
    )
    .expect("10 GiB split_file must succeed");
    assert_eq!(split_summary.reused_chunks, 0);

    let manifest = load_manifest(&split_summary.bundle_path).expect("load 10 GiB manifest");
    assert_eq!(manifest.original_file.size_bytes, TEN_GIB_BYTES);
    assert_eq!(manifest.chunk_size_bytes, DEFAULT_CHUNK_SIZE);
    assert_eq!(manifest.total_chunks, 21);

    verify_bundle(&split_summary.bundle_path, None, |_| {})
        .expect("10 GiB verify_bundle must succeed");

    let restore_path = restore_dir.join("stress_10gib_restored.bin");
    let merged_path = merge_bundle(
        &split_summary.bundle_path,
        Some(&restore_path),
        false,
        None,
        |_| {},
    )
    .expect("10 GiB merge_bundle must succeed");
    assert_eq!(merged_path, restore_path);

    stream_compare_files(&source_path, &merged_path, TEN_GIB_BYTES);
    let _ = writeln!(
        std::io::stderr(),
        "stress_round_trip_10_gib: verified {} bytes across {} chunks; cleaning {}",
        TEN_GIB_BYTES,
        manifest.total_chunks,
        run_dir.path().display()
    );

    run_dir
        .close()
        .expect("cleanup fresh test-owned stress directory");
}

use std::cell::Cell;
use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use tempfile::tempdir;

use chunker_core::error::ChunkerError;
use chunker_core::fs_utils::{
    check_free_space, clean_orphan_chunks, clean_orphan_chunks_with_entries_unstable,
    clean_stale_tmp_files, clean_stale_tmp_files_with_entries_unstable,
};
use chunker_core::guard::TmpFileGuard;
use chunker_core::progress::{OperationKind, ProgressEvent};
use chunker_core::security::{
    extract_filename, make_tmp_path, safe_parent, validate_plain_filename,
};

#[test]
fn test_chunker_error_formatting() {
    let err_arg = ChunkerError::InvalidArgument("chunk size too small".into());
    assert_eq!(
        err_arg.to_string(),
        "Invalid argument: chunk size too small"
    );

    let io_err = ChunkerError::Io(std::io::Error::new(
        std::io::ErrorKind::NotFound,
        "file not found",
    ));
    assert!(io_err.to_string().contains("file not found"));

    let json_err: Result<serde_json::Value, _> = serde_json::from_str("{ invalid");
    let manifest_err = ChunkerError::Manifest(json_err.unwrap_err());
    assert!(manifest_err.to_string().starts_with("Manifest error:"));

    let hash_err = ChunkerError::HashMismatch {
        file: "part-0000.chk".into(),
        expected: "aaa".into(),
        actual: "bbb".into(),
    };
    assert_eq!(
        hash_err.to_string(),
        "Hash mismatch for part-0000.chk: expected aaa, got bbb"
    );

    let size_err = ChunkerError::SizeMismatch {
        file: "part-0000.chk".into(),
        expected: 100,
        actual: 80,
    };
    assert_eq!(
        size_err.to_string(),
        "Chunk size mismatch for part-0000.chk: expected 100 bytes, got 80 bytes"
    );

    let inv_manifest = ChunkerError::InvalidManifest("missing field".into());
    assert_eq!(inv_manifest.to_string(), "Invalid manifest: missing field");

    let dest_err = ChunkerError::DestinationAlreadyExists(PathBuf::from("output.iso"));
    assert_eq!(
        dest_err.to_string(),
        "Destination already exists: output.iso. Use --force to overwrite."
    );

    let space_err = ChunkerError::InsufficientSpace {
        required: 1000,
        available: 500,
        target: PathBuf::from("D:\\chunks"),
    };
    assert_eq!(
        space_err.to_string(),
        "Insufficient disk space on D:\\chunks: required 1000 bytes, available 500 bytes"
    );

    let filename_err = ChunkerError::InvalidFilename("bad:name".into());
    assert_eq!(
        filename_err.to_string(),
        "Invalid or unsafe filename: bad:name"
    );

    let cancel_err = ChunkerError::Cancelled;
    assert_eq!(cancel_err.to_string(), "Operation cancelled by user");
}

#[test]
fn test_progress_event_and_operation_kind() {
    let split_ev = ProgressEvent {
        operation: OperationKind::Split,
        current_chunk: 0,
        total_chunks: 5,
        bytes_processed: 1024,
        total_bytes: 5120,
    };
    assert_eq!(split_ev.operation, OperationKind::Split);
    assert_eq!(split_ev.current_chunk, 0);
    assert_eq!(split_ev.total_chunks, 5);

    let merge_ev = ProgressEvent {
        operation: OperationKind::Merge,
        current_chunk: 1,
        total_chunks: 5,
        bytes_processed: 2048,
        total_bytes: 5120,
    };
    assert_eq!(merge_ev.operation, OperationKind::Merge);

    let verify_ev = ProgressEvent {
        operation: OperationKind::Verify,
        current_chunk: 2,
        total_chunks: 5,
        bytes_processed: 3072,
        total_bytes: 5120,
    };
    assert_eq!(verify_ev.operation, OperationKind::Verify);
    assert_ne!(split_ev.operation, merge_ev.operation);
}

#[test]
fn test_guard_deletes_file_on_drop_when_armed() {
    let dir = tempdir().unwrap();
    let tmp_path = dir.path().join("part-0000.chk.tmp");
    File::create(&tmp_path).unwrap();
    assert!(tmp_path.exists());

    {
        let _guard = TmpFileGuard::new(tmp_path.clone());
        assert!(tmp_path.exists());
    }

    assert!(
        !tmp_path.exists(),
        "Guard must delete temporary file on drop when armed"
    );
}

#[test]
fn test_guard_unwind_cleanup() {
    let dir = tempdir().unwrap();
    let tmp_path = dir.path().join("unwind.chk.tmp");
    File::create(&tmp_path).unwrap();
    assert!(tmp_path.exists());

    let path_clone = tmp_path.clone();
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _guard = TmpFileGuard::new(path_clone);
        panic!("simulated panic");
    }));

    assert!(
        !tmp_path.exists(),
        "Guard must delete temporary file when unwinding during a panic"
    );
}

#[test]
fn test_guard_empty_and_disarm() {
    let dir = tempdir().unwrap();
    let tmp_path = dir.path().join("keep.chk.tmp");
    File::create(&tmp_path).unwrap();
    assert!(tmp_path.exists());

    // Disarm path
    {
        let mut guard = TmpFileGuard::new(tmp_path.clone());
        guard.disarm();
    }
    assert!(
        tmp_path.exists(),
        "Disarmed guard must NOT delete the file on drop"
    );

    // Empty guard path
    {
        let mut empty_guard = TmpFileGuard::empty();
        assert!(empty_guard.path().is_none());
        empty_guard.disarm();
    }
    assert!(tmp_path.exists());
}

#[test]
fn test_guard_reset_unlinks_previous() {
    let dir = tempdir().unwrap();
    let file1 = dir.path().join("first.tmp");
    let file2 = dir.path().join("second.tmp");
    File::create(&file1).unwrap();
    File::create(&file2).unwrap();
    assert!(file1.exists());
    assert!(file2.exists());

    {
        let mut guard = TmpFileGuard::new(file1.clone());
        guard.reset(file2.clone());

        // file1 should be deleted when reset() is called
        assert!(
            !file1.exists(),
            "reset() must unlink previous armed file path"
        );
        assert!(file2.exists(), "reset() target file must still exist");
    }

    // After guard drops, file2 should be deleted
    assert!(
        !file2.exists(),
        "Dropping reset guard must delete the new armed file"
    );
}

#[test]
fn test_guard_declared_before_writer_drop_order() {
    let dir = tempdir().unwrap();
    let file_path = dir.path().join("test_lock.tmp");

    {
        // Guard declared FIRST
        let _guard = TmpFileGuard::new(file_path.clone());
        // Writer declared SECOND
        let mut writer = File::create(&file_path).unwrap();
        writer.write_all(b"sample data").unwrap();
        // In Rust, writer drops first (closing handle), then guard drops (deleting file).
        // On Windows, if guard dropped first, file deletion would fail with SharingViolation.
    }

    assert!(
        !file_path.exists(),
        "File must be deleted when guard is declared before file handle"
    );
}

#[test]
fn test_safe_parent_fallback() {
    assert_eq!(safe_parent(Path::new("a/b/c.txt")), Path::new("a/b"));
    assert_eq!(safe_parent(Path::new("file.txt")), Path::new("."));
    assert_eq!(safe_parent(Path::new("")), Path::new("."));
    assert_eq!(safe_parent(Path::new(".")), Path::new("."));
}

#[test]
fn test_make_tmp_path_appends_tmp() {
    assert_eq!(
        make_tmp_path(Path::new("archive.tar.gz")),
        PathBuf::from("archive.tar.gz.tmp")
    );
    assert_eq!(
        make_tmp_path(Path::new("part-0000.chk")),
        PathBuf::from("part-0000.chk.tmp")
    );
    assert_eq!(
        make_tmp_path(Path::new("manifest.json")),
        PathBuf::from("manifest.json.tmp")
    );
    assert_eq!(make_tmp_path(Path::new("file")), PathBuf::from("file.tmp"));
}

#[test]
fn test_validate_plain_filename() {
    // Valid plain filenames
    assert!(validate_plain_filename("archive.iso").is_ok());
    assert!(validate_plain_filename("data.tar.gz").is_ok());
    assert!(validate_plain_filename("my_file-123.bin").is_ok());
    assert!(validate_plain_filename("COM10.txt").is_ok()); // COM10 is not 1-9
    assert!(validate_plain_filename("contact.txt").is_ok()); // Starts with CON but not CON

    // Empty or dot names
    assert!(validate_plain_filename("").is_err());
    assert!(validate_plain_filename(".").is_err());
    assert!(validate_plain_filename("..").is_err());

    // Path separators & traversal
    assert!(validate_plain_filename("dir/file.txt").is_err());
    assert!(validate_plain_filename("dir\\file.txt").is_err());
    assert!(validate_plain_filename("../file.txt").is_err());
    assert!(validate_plain_filename("..\\file.txt").is_err());

    // Invalid characters
    for ch in ['<', '>', ':', '"', '/', '\\', '|', '?', '*'] {
        let name = format!("bad{ch}name.txt");
        assert!(
            validate_plain_filename(&name).is_err(),
            "Expected error for char '{ch}'"
        );
    }

    // Control characters (0..32)
    assert!(validate_plain_filename("control\x00char.txt").is_err());
    assert!(validate_plain_filename("control\x1fchar.txt").is_err());

    // Trailing dot or space
    assert!(validate_plain_filename("trailing.").is_err());
    assert!(validate_plain_filename("trailing ").is_err());
    assert!(validate_plain_filename("file.txt.").is_err());
    assert!(validate_plain_filename("file.txt ").is_err());

    // Windows reserved device names (checked before first dot, case-insensitive)
    let reserved = [
        "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
        "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
    ];
    for name in reserved {
        let bare = name;
        let with_ext = format!("{name}.txt");
        let lower = format!("{}.dat", name.to_lowercase());
        assert!(
            validate_plain_filename(bare).is_err(),
            "Expected reserved name '{bare}' to be rejected"
        );
        assert!(
            validate_plain_filename(&with_ext).is_err(),
            "Expected reserved name '{with_ext}' to be rejected"
        );
        assert!(
            validate_plain_filename(&lower).is_err(),
            "Expected reserved name '{lower}' to be rejected"
        );
    }
}

#[test]
fn test_extract_filename() {
    assert_eq!(
        extract_filename(Path::new("dir/subdir/file.iso")).unwrap(),
        "file.iso"
    );
    assert_eq!(
        extract_filename(Path::new("dir\\subdir\\file.iso")).unwrap(),
        "file.iso"
    );
    assert_eq!(
        extract_filename(Path::new("dir/subdir\\file.iso")).unwrap(),
        "file.iso"
    );
    assert_eq!(
        extract_filename(Path::new("archive.tar.gz")).unwrap(),
        "archive.tar.gz"
    );

    // Unsafe or invalid filenames extracted must fail
    assert!(extract_filename(Path::new("dir/subdir/CON.txt")).is_err());
    assert!(extract_filename(Path::new("dir/subdir/bad:name.txt")).is_err());
    assert!(extract_filename(Path::new("dir/subdir/trailing. ")).is_err());
    assert!(extract_filename(Path::new("..")).is_err());
    assert!(extract_filename(Path::new("")).is_err());
    assert!(extract_filename(Path::new("/")).is_err());
    assert!(extract_filename(Path::new("\\")).is_err());
}

#[test]
fn test_reserved_name_with_multiple_dots() {
    for name in ["com1.tar.gz", "CON.tar.gz", "nul.backup.txt"] {
        assert!(validate_plain_filename(name).is_err(), "{name}");
    }
    for name in ["com10.tar.gz", "console.log"] {
        assert!(validate_plain_filename(name).is_ok(), "{name}");
    }
}

#[test]
fn test_extract_filename_edge_paths() {
    for (path, expected) in [
        (r"C:\Windows\System32\calc.exe", "calc.exe"),
        (r"a\b\file.tar", "file.tar"),
        ("dir/sub/file.tar.gz", "file.tar.gz"),
        ("trailing/slash/", "slash"),
        ("../../etc/passwd", "passwd"),
    ] {
        assert_eq!(extract_filename(Path::new(path)).unwrap(), expected);
    }
}

#[test]
fn test_clean_stale_tmp_files() {
    let dir = tempdir().unwrap();
    let bundle = dir.path();

    let stale1 = bundle.join("part-0000.chk.tmp");
    let stale2 = bundle.join("part-0001.chk.tmp");
    let stale_man = bundle.join("manifest.json.tmp");
    let valid_chk = bundle.join("part-0000.chk");
    let valid_man = bundle.join("manifest.json");
    let other_tmp = bundle.join("unrelated.txt.tmp");

    File::create(&stale1).unwrap();
    File::create(&stale2).unwrap();
    File::create(&stale_man).unwrap();
    File::create(&valid_chk).unwrap();
    File::create(&valid_man).unwrap();
    File::create(&other_tmp).unwrap();

    clean_stale_tmp_files(bundle).unwrap();

    assert!(!stale1.exists(), "part-0000.chk.tmp must be removed");
    assert!(!stale2.exists(), "part-0001.chk.tmp must be removed");
    assert!(!stale_man.exists(), "manifest.json.tmp must be removed");
    assert!(valid_chk.exists(), "part-0000.chk must NOT be removed");
    assert!(valid_man.exists(), "manifest.json must NOT be removed");
    assert!(other_tmp.exists(), "other .tmp must NOT be removed");
}

#[test]
fn test_clean_orphan_chunks() {
    let dir = tempdir().unwrap();
    let bundle = dir.path();

    let chk0 = bundle.join("part-0000.chk");
    let chk1 = bundle.join("part-0001.chk");
    let chk2 = bundle.join("part-0002.chk");
    let chk3 = bundle.join("part-0003.chk");
    let chk2_tmp = bundle.join("part-0002.chk.tmp");

    File::create(&chk0).unwrap();
    File::create(&chk1).unwrap();
    File::create(&chk2).unwrap();
    File::create(&chk3).unwrap();
    File::create(&chk2_tmp).unwrap();

    // Clean orphans starting from index 2
    clean_orphan_chunks(bundle, 2).unwrap();

    assert!(chk0.exists(), "part-0000.chk must remain");
    assert!(chk1.exists(), "part-0001.chk must remain");
    assert!(!chk2.exists(), "part-0002.chk must be removed (index >= 2)");
    assert!(!chk3.exists(), "part-0003.chk must be removed (index >= 2)");
    assert!(
        chk2_tmp.exists(),
        "part-0002.chk.tmp should not be removed by clean_orphan_chunks"
    );
}

fn read_file_bytes(path: &Path) -> Vec<u8> {
    let mut file = File::open(path).unwrap();
    let mut buf = Vec::new();
    file.read_to_end(&mut buf).unwrap();
    buf
}

#[test]
fn test_orphan_cleanup_only_removes_canonical_chunk_names() {
    let dir = tempdir().unwrap();
    let bundle = dir.path();

    let to_remove = ["part-0001.chk", "part-10000.chk"];
    for name in to_remove {
        std::fs::write(bundle.join(name), format!("remove:{name}")).unwrap();
    }

    let to_preserve = [
        ("part-0000.chk", b"keep-0000".as_slice()),
        ("part-9.chk", b"keep-9".as_slice()),
        ("part-009.chk", b"keep-009".as_slice()),
        ("part-00009.chk", b"keep-00009".as_slice()),
        ("part-010000.chk", b"keep-010000".as_slice()),
        ("part-+009.chk", b"keep-plus-009".as_slice()),
    ];
    for (name, content) in to_preserve {
        std::fs::write(bundle.join(name), content).unwrap();
    }

    clean_orphan_chunks(bundle, 1).unwrap();

    for name in to_remove {
        let path = bundle.join(name);
        assert!(!path.exists(), "{name} must be removed");
    }
    for (name, expected) in to_preserve {
        let path = bundle.join(name);
        assert!(path.exists(), "{name} must be preserved");
        assert_eq!(
            read_file_bytes(&path),
            expected,
            "{name} content must be unchanged"
        );
    }
}

#[test]
fn test_stale_tmp_cleanup_only_removes_canonical_names() {
    let dir = tempdir().unwrap();
    let bundle = dir.path();

    let to_remove = [
        "part-0000.chk.tmp",
        "part-10000.chk.tmp",
        "manifest.json.tmp",
    ];
    for name in to_remove {
        std::fs::write(bundle.join(name), format!("remove:{name}")).unwrap();
    }

    let to_preserve = [
        ("part-9.chk.tmp", b"keep-9-tmp".as_slice()),
        ("part-00009.chk.tmp", b"keep-00009-tmp".as_slice()),
        ("part-+009.chk.tmp", b"keep-plus-009-tmp".as_slice()),
        ("part-notes.chk.tmp", b"keep-notes-tmp".as_slice()),
        ("part-.chk.tmp", b"keep-empty-tmp".as_slice()),
    ];
    for (name, content) in to_preserve {
        std::fs::write(bundle.join(name), content).unwrap();
    }

    clean_stale_tmp_files(bundle).unwrap();

    for name in to_remove {
        let path = bundle.join(name);
        assert!(!path.exists(), "{name} must be removed");
    }
    for (name, expected) in to_preserve {
        let path = bundle.join(name);
        assert!(path.exists(), "{name} must be preserved");
        assert_eq!(
            read_file_bytes(&path),
            expected,
            "{name} content must be unchanged"
        );
    }
}

#[test]
fn test_clean_stale_tmp_files_errors_on_regular_file_and_missing_dir() {
    let dir = tempdir().unwrap();

    // Case 1: Regular file passed as bundle directory (Windows: read_dir fails with NotADirectory, OS error 267).
    let scratch_file = dir.path().join("scratch_file.bin");
    std::fs::write(&scratch_file, b"scratch").unwrap();
    let scratch_file_err =
        std::fs::read_dir(&scratch_file).expect_err("scratch read_dir on file must fail");

    let target_file = dir.path().join("target_file.bin");
    let target_bytes = b"regular file passed as bundle_dir must stay untouched";
    std::fs::write(&target_file, target_bytes).unwrap();

    let res_file = clean_stale_tmp_files(&target_file);
    match res_file {
        Err(ref err @ ChunkerError::Io(ref io_err)) => {
            assert_eq!(io_err.kind(), scratch_file_err.kind());
            assert_eq!(io_err.raw_os_error(), scratch_file_err.raw_os_error());
            assert_eq!(err.to_string(), format!("I/O error: {scratch_file_err}"));
        }
        other => panic!(
            "expected ChunkerError::Io({:?}) for regular file, got {other:?}",
            scratch_file_err.kind()
        ),
    }
    assert!(target_file.is_file());
    assert_eq!(read_file_bytes(&target_file), target_bytes);

    // Case 2: Missing bundle directory (Windows: read_dir fails with NotFound, OS error 3).
    let scratch_missing = dir.path().join("scratch_missing_dir");
    let scratch_missing_err =
        std::fs::read_dir(&scratch_missing).expect_err("scratch read_dir on missing must fail");
    assert_eq!(scratch_missing_err.kind(), std::io::ErrorKind::NotFound);

    let missing_bundle = dir.path().join("missing_bundle_dir");
    let res_missing = clean_stale_tmp_files(&missing_bundle);
    match res_missing {
        Err(ref err @ ChunkerError::Io(ref io_err)) => {
            assert_eq!(io_err.kind(), std::io::ErrorKind::NotFound);
            assert_eq!(io_err.raw_os_error(), scratch_missing_err.raw_os_error());
            assert_eq!(err.to_string(), format!("I/O error: {scratch_missing_err}"));
        }
        other => panic!("expected ChunkerError::Io(NotFound) for missing dir, got {other:?}"),
    }
}

#[test]
fn test_clean_orphan_chunks_errors_on_regular_file_and_missing_dir() {
    let dir = tempdir().unwrap();

    // Case 1: Regular file passed as bundle directory (Windows: read_dir fails with NotADirectory, OS error 267).
    let scratch_file = dir.path().join("scratch_file.bin");
    std::fs::write(&scratch_file, b"scratch").unwrap();
    let scratch_file_err =
        std::fs::read_dir(&scratch_file).expect_err("scratch read_dir on file must fail");

    let target_file = dir.path().join("target_file.bin");
    let target_bytes = b"regular file passed as bundle_dir must stay untouched";
    std::fs::write(&target_file, target_bytes).unwrap();

    let res_file = clean_orphan_chunks(&target_file, 0);
    match res_file {
        Err(ref err @ ChunkerError::Io(ref io_err)) => {
            assert_eq!(io_err.kind(), scratch_file_err.kind());
            assert_eq!(io_err.raw_os_error(), scratch_file_err.raw_os_error());
            assert_eq!(err.to_string(), format!("I/O error: {scratch_file_err}"));
        }
        other => panic!(
            "expected ChunkerError::Io({:?}) for regular file, got {other:?}",
            scratch_file_err.kind()
        ),
    }
    assert!(target_file.is_file());
    assert_eq!(read_file_bytes(&target_file), target_bytes);

    // Case 2: Missing bundle directory (Windows: read_dir fails with NotFound, OS error 3).
    let scratch_missing = dir.path().join("scratch_missing_dir");
    let scratch_missing_err =
        std::fs::read_dir(&scratch_missing).expect_err("scratch read_dir on missing must fail");
    assert_eq!(scratch_missing_err.kind(), std::io::ErrorKind::NotFound);

    let missing_bundle = dir.path().join("missing_bundle_dir");
    let res_missing = clean_orphan_chunks(&missing_bundle, 0);
    match res_missing {
        Err(ref err @ ChunkerError::Io(ref io_err)) => {
            assert_eq!(io_err.kind(), std::io::ErrorKind::NotFound);
            assert_eq!(io_err.raw_os_error(), scratch_missing_err.raw_os_error());
            assert_eq!(err.to_string(), format!("I/O error: {scratch_missing_err}"));
        }
        other => panic!("expected ChunkerError::Io(NotFound) for missing dir, got {other:?}"),
    }
}

struct BoundedEntryIter {
    items: std::vec::IntoIter<std::io::Result<PathBuf>>,
    calls: Rc<Cell<usize>>,
    limit: usize,
}

impl BoundedEntryIter {
    fn new(items: Vec<std::io::Result<PathBuf>>, calls: Rc<Cell<usize>>, limit: usize) -> Self {
        Self {
            items: items.into_iter(),
            calls,
            limit,
        }
    }
}

impl Iterator for BoundedEntryIter {
    type Item = std::io::Result<PathBuf>;

    fn next(&mut self) -> Option<Self::Item> {
        let next_count = self.calls.get() + 1;
        assert!(
            next_count <= self.limit,
            "BoundedEntryIter call limit exceeded: {next_count} > {}",
            self.limit
        );
        self.calls.set(next_count);
        self.items.next()
    }
}

#[test]
fn test_seam_cleanup_returns_iterator_error_and_stops() {
    let dir = tempdir().unwrap();
    let surviving_tmp = dir.path().join("part-0001.chk.tmp");
    let surviving_bytes = b"must survive iterator error";
    std::fs::write(&surviving_tmp, surviving_bytes).unwrap();

    let iter_calls = Rc::new(Cell::new(0));
    let inspect_calls = Cell::new(0);
    let inspect_limit = 2;

    let iter = BoundedEntryIter::new(
        vec![
            Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "injected dir entry error",
            )),
            Ok(surviving_tmp.clone()),
        ],
        Rc::clone(&iter_calls),
        3,
    );

    let res = clean_stale_tmp_files_with_entries_unstable(iter, |_| {
        let n = inspect_calls.get() + 1;
        assert!(
            n <= inspect_limit,
            "inspector call limit exceeded: {n} > {inspect_limit}"
        );
        inspect_calls.set(n);
        Ok(true)
    });

    match res {
        Err(ref err @ ChunkerError::Io(ref io_err)) => {
            assert_eq!(io_err.kind(), std::io::ErrorKind::PermissionDenied);
            assert_eq!(err.to_string(), "I/O error: injected dir entry error");
        }
        other => panic!("expected ChunkerError::Io(PermissionDenied), got {other:?}"),
    }

    assert_eq!(
        iter_calls.get(),
        1,
        "iterator must stop immediately on first Err without pulling next entry"
    );
    assert_eq!(inspect_calls.get(), 0, "must not inspect on iterator Err");
    assert!(surviving_tmp.is_file(), "part-0001.chk.tmp must survive");
    assert_eq!(read_file_bytes(&surviving_tmp), surviving_bytes);
}

#[test]
fn test_seam_cleanup_propagates_non_not_found_inspection_error() {
    let dir = tempdir().unwrap();
    let failed_tmp = dir.path().join("part-0000.chk.tmp");
    let failed_bytes = b"must survive inspection error";
    std::fs::write(&failed_tmp, failed_bytes).unwrap();

    let later_tmp = dir.path().join("part-0001.chk.tmp");
    let later_bytes = b"later entry must not be touched";
    std::fs::write(&later_tmp, later_bytes).unwrap();

    let iter_calls = Rc::new(Cell::new(0));
    let inspect_calls = Cell::new(0);
    let inspect_limit = 2;

    let iter = BoundedEntryIter::new(
        vec![Ok(failed_tmp.clone()), Ok(later_tmp.clone())],
        Rc::clone(&iter_calls),
        3,
    );

    let res = clean_stale_tmp_files_with_entries_unstable(iter, |_| {
        let n = inspect_calls.get() + 1;
        assert!(
            n <= inspect_limit,
            "inspector call limit exceeded: {n} > {inspect_limit}"
        );
        inspect_calls.set(n);
        Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "injected metadata permission denied",
        ))
    });

    match res {
        Err(ref err @ ChunkerError::Io(ref io_err)) => {
            assert_eq!(io_err.kind(), std::io::ErrorKind::PermissionDenied);
            assert_eq!(
                err.to_string(),
                "I/O error: injected metadata permission denied"
            );
        }
        other => panic!("expected ChunkerError::Io(PermissionDenied), got {other:?}"),
    }

    assert_eq!(inspect_calls.get(), 1);
    assert_eq!(
        iter_calls.get(),
        1,
        "must stop immediately on non-NotFound inspection error"
    );
    assert!(failed_tmp.is_file(), "part-0000.chk.tmp must survive");
    assert_eq!(read_file_bytes(&failed_tmp), failed_bytes);
    assert!(later_tmp.is_file(), "part-0001.chk.tmp must survive");
    assert_eq!(read_file_bytes(&later_tmp), later_bytes);
}

#[test]
fn test_seam_cleanup_skips_not_found_inspection_and_continues() {
    let dir = tempdir().unwrap();

    let vanished_tmp = dir.path().join("part-0000.chk.tmp");
    let vanished_bytes = b"skip removal when inspection reports NotFound";
    std::fs::write(&vanished_tmp, vanished_bytes).unwrap();

    let dir_tmp = dir.path().join("part-0002.chk.tmp");
    std::fs::create_dir(&dir_tmp).unwrap();
    let dir_marker = dir_tmp.join("marker.txt");
    std::fs::write(&dir_marker, b"keep dir").unwrap();

    let later_tmp = dir.path().join("part-0001.chk.tmp");
    std::fs::write(&later_tmp, b"remove later entry").unwrap();

    let iter_calls = Rc::new(Cell::new(0));
    let inspect_calls = Cell::new(0);
    let inspect_limit = 4;

    let iter = BoundedEntryIter::new(
        vec![
            Ok(vanished_tmp.clone()),
            Ok(dir_tmp.clone()),
            Ok(later_tmp.clone()),
        ],
        Rc::clone(&iter_calls),
        4,
    );

    let res = clean_stale_tmp_files_with_entries_unstable(iter, |path| {
        let n = inspect_calls.get() + 1;
        assert!(
            n <= inspect_limit,
            "inspector call limit exceeded: {n} > {inspect_limit}"
        );
        inspect_calls.set(n);
        if path == vanished_tmp {
            Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "injected vanished entry",
            ))
        } else if path == dir_tmp {
            Ok(false)
        } else {
            Ok(true)
        }
    });

    assert!(
        res.is_ok(),
        "NotFound inspection must skip and continue, got {res:?}"
    );
    assert_eq!(inspect_calls.get(), 3);
    assert!(
        vanished_tmp.is_file(),
        "part-0000.chk.tmp skipped on NotFound must not be deleted"
    );
    assert_eq!(read_file_bytes(&vanished_tmp), vanished_bytes);
    assert!(
        dir_tmp.is_dir(),
        "part-0002.chk.tmp directory must stay skipped"
    );
    assert!(dir_marker.is_file());
    assert!(
        !later_tmp.exists(),
        "part-0001.chk.tmp after NotFound entry must still be removed"
    );
}

#[test]
fn test_seam_cleanup_skips_inspection_for_unrelated_and_below_threshold() {
    let dir = tempdir().unwrap();

    // Case 1: Unrelated names in stale-tmp cleanup must cause 0 inspection calls.
    let unrelated = dir.path().join("notes.txt");
    let unrelated_bytes = b"unrelated note";
    std::fs::write(&unrelated, unrelated_bytes).unwrap();

    let non_canonical_tmp = dir.path().join("part-9.chk.tmp");
    let non_canonical_bytes = b"non canonical tmp";
    std::fs::write(&non_canonical_tmp, non_canonical_bytes).unwrap();

    let stale_iter_calls = Rc::new(Cell::new(0));
    let stale_inspect_calls = Cell::new(0);
    let stale_iter = BoundedEntryIter::new(
        vec![Ok(unrelated.clone()), Ok(non_canonical_tmp.clone())],
        Rc::clone(&stale_iter_calls),
        3,
    );

    let res_stale = clean_stale_tmp_files_with_entries_unstable(stale_iter, |_| {
        let n = stale_inspect_calls.get() + 1;
        stale_inspect_calls.set(n);
        assert!(n <= 3, "inspector call limit exceeded");
        Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "unrelated entry must never be inspected",
        ))
    });
    assert!(
        res_stale.is_ok(),
        "unexpected error for unrelated entries: {res_stale:?}"
    );
    assert_eq!(
        stale_inspect_calls.get(),
        0,
        "notes.txt and part-9.chk.tmp must cause zero inspection calls"
    );
    assert_eq!(read_file_bytes(&unrelated), unrelated_bytes);
    assert_eq!(read_file_bytes(&non_canonical_tmp), non_canonical_bytes);

    // Case 2: Orphan cleanup with threshold 1 must skip part-0000.chk before inspection (0 calls).
    let chunk0 = dir.path().join("part-0000.chk");
    let chunk0_bytes = b"chunk zero below threshold";
    std::fs::write(&chunk0, chunk0_bytes).unwrap();

    let orphan_iter_calls = Rc::new(Cell::new(0));
    let orphan_inspect_calls = Cell::new(0);
    let orphan_iter =
        BoundedEntryIter::new(vec![Ok(chunk0.clone())], Rc::clone(&orphan_iter_calls), 2);

    let res_orphan = clean_orphan_chunks_with_entries_unstable(orphan_iter, 1, |_| {
        let n = orphan_inspect_calls.get() + 1;
        orphan_inspect_calls.set(n);
        assert!(n <= 2, "inspector call limit exceeded");
        Ok(true)
    });
    assert!(
        res_orphan.is_ok(),
        "unexpected error for below-threshold chunk: {res_orphan:?}"
    );
    assert_eq!(
        orphan_inspect_calls.get(),
        0,
        "part-0000.chk with threshold 1 must cause zero inspection calls"
    );
    assert!(chunk0.is_file(), "part-0000.chk must be preserved");
    assert_eq!(read_file_bytes(&chunk0), chunk0_bytes);
}

#[test]
fn test_check_free_space() {
    let dir = tempdir().unwrap();
    let path = dir.path();

    // Normal space check should succeed on tempdir for small requirement
    let res = check_free_space(path, 1024, 0, 1024);
    assert!(res.is_ok());

    // Impossibly large space requirement should return InsufficientSpace
    let impossible_bytes = u64::MAX / 2;
    let res_huge = check_free_space(path, impossible_bytes, 0, 1024);
    match res_huge {
        Err(ChunkerError::InsufficientSpace {
            required,
            available: _,
            target,
        }) => {
            assert!(required >= impossible_bytes);
            assert_eq!(target, path.to_path_buf());
        }
        other => panic!("Expected InsufficientSpace error, got {other:?}"),
    }
}

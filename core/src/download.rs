mod http;

use std::io::{self, Read};
use std::path::Path;

use crate::error::ChunkerError;
use crate::manifest::{
    MAX_MANIFEST_BYTES, load_manifest, parse_manifest_with_limit, save_manifest_atomic,
    validate_manifest,
};
use crate::recovery::{RecoveryDestination, RecoverySummary, recover_with_io_unstable};
use crate::security::make_tmp_path;
use crate::verify::verify_bundle;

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
    D: RecoveryDestination,
{
    let (manifest_reader, reported_len) = open_manifest()?;
    let incoming_manifest =
        parse_manifest_with_limit(manifest_reader, reported_len, MAX_MANIFEST_BYTES)?;
    validate_manifest(&incoming_manifest)?;

    match std::fs::symlink_metadata(scratch_dir) {
        Ok(meta) if meta.file_type().is_dir() => {}
        Ok(_) => {
            return Err(ChunkerError::InvalidArgument(format!(
                "Scratch path must be an existing directory: {}",
                scratch_dir.display()
            )));
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return Err(ChunkerError::InvalidArgument(format!(
                "Scratch path must be an existing directory: {}",
                scratch_dir.display()
            )));
        }
        Err(e) => return Err(ChunkerError::Io(e)),
    }

    let manifest_path = scratch_dir.join("manifest.json");
    let manifest_tmp_path = make_tmp_path(&manifest_path);
    match std::fs::symlink_metadata(&manifest_tmp_path) {
        Ok(_) => {
            return Err(ChunkerError::Io(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!(
                    "Temporary file already exists: {}. If it is a leftover from an earlier run, remove it and retry.",
                    manifest_tmp_path.display()
                ),
            )));
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(ChunkerError::Io(e)),
    }

    match std::fs::symlink_metadata(&manifest_path) {
        Ok(meta) => {
            if !meta.file_type().is_file() {
                return Err(ChunkerError::InvalidManifest(format!(
                    "Scratch manifest must be a regular file: {}",
                    manifest_path.display()
                )));
            }
            let saved_manifest = load_manifest(&manifest_path)?;
            if saved_manifest != incoming_manifest {
                return Err(ChunkerError::InvalidManifest(format!(
                    "Scratch manifest does not match the source manifest: {}",
                    manifest_path.display()
                )));
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            let mut entries = std::fs::read_dir(scratch_dir)?;
            if entries.next().transpose()?.is_some() {
                return Err(ChunkerError::InvalidArgument(format!(
                    "Scratch directory is not empty and has no manifest: {}",
                    scratch_dir.display()
                )));
            }
            save_manifest_atomic(scratch_dir, &incoming_manifest)?;
        }
        Err(e) => return Err(ChunkerError::Io(e)),
    }

    let summary =
        recover_with_io_unstable(&incoming_manifest, scratch_dir, fetch_chunk, destination)?;
    verify_bundle(scratch_dir, None, |_| {})?;
    Ok(summary)
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::cell::RefCell;
    use std::collections::BTreeMap;
    use std::fs::{File, Metadata};
    use std::io::{Cursor, ErrorKind, Write};
    use std::path::PathBuf;
    use std::rc::Rc;

    use crate::BUFFER_SIZE;
    use crate::manifest::{ChunkInfo, MAX_MANIFEST_BYTES, Manifest, OriginalFileInfo};
    use crate::merge::merge_bundle;
    use crate::recovery::{RealRecoveryDestination, RecoveryReadHandle, RecoveryWriteHandle};
    use crate::verify::verify_bundle;

    #[derive(Debug, Clone, PartialEq, Eq)]
    enum EntrySnapshot {
        File(Vec<u8>),
        Dir,
        Symlink,
    }

    fn read_file_bytes(path: &Path) -> Vec<u8> {
        let mut f = File::open(path).unwrap();
        let mut out = Vec::new();
        f.read_to_end(&mut out).unwrap();
        out
    }

    fn snapshot_dir(dir: &Path) -> BTreeMap<String, EntrySnapshot> {
        let mut map = BTreeMap::new();
        for entry in std::fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let name = entry.file_name().to_string_lossy().into_owned();
            let meta = std::fs::symlink_metadata(entry.path()).unwrap();
            let ft = meta.file_type();
            let val = if ft.is_symlink() {
                EntrySnapshot::Symlink
            } else if ft.is_dir() {
                EntrySnapshot::Dir
            } else {
                EntrySnapshot::File(read_file_bytes(&entry.path()))
            };
            map.insert(name, val);
        }
        map
    }

    fn seeded_bytes(seed: u64, len: usize) -> Vec<u8> {
        let mut state = seed;
        let mut out = Vec::with_capacity(len);
        while out.len() < len {
            state = state.wrapping_add(0x9e3779b97f4a7c15);
            let mut z = state;
            z = (z ^ (z >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94d049bb133111eb);
            z ^= z >> 31;
            let chunk = z.to_le_bytes();
            let needed = (len - out.len()).min(8);
            out.extend_from_slice(&chunk[..needed]);
        }
        out
    }

    fn build_manifest_from_payload(
        name: &str,
        payload: &[u8],
        chunk_size: u64,
    ) -> (Manifest, Vec<Vec<u8>>) {
        let master_hash = blake3::hash(payload).to_hex().to_string();
        if payload.is_empty() {
            let manifest = Manifest {
                version: 1,
                hash_algorithm: "blake3".into(),
                original_file: OriginalFileInfo {
                    name: name.into(),
                    size_bytes: 0,
                    blake3: master_hash,
                },
                chunk_size_bytes: chunk_size,
                total_chunks: 0,
                chunks: Vec::new(),
            };
            return (manifest, Vec::new());
        }

        let step = usize::try_from(chunk_size).unwrap();
        let mut chunks = Vec::new();
        let mut chunk_payloads = Vec::new();
        for (index, slice) in payload.chunks(step).enumerate() {
            chunks.push(ChunkInfo {
                index,
                file_name: format!("part-{index:04}.chk"),
                size_bytes: slice.len() as u64,
                blake3: blake3::hash(slice).to_hex().to_string(),
            });
            chunk_payloads.push(slice.to_vec());
        }
        let manifest = Manifest {
            version: 1,
            hash_algorithm: "blake3".into(),
            original_file: OriginalFileInfo {
                name: name.into(),
                size_bytes: payload.len() as u64,
                blake3: master_hash,
            },
            chunk_size_bytes: chunk_size,
            total_chunks: chunks.len(),
            chunks,
        };
        (manifest, chunk_payloads)
    }

    struct ZeroReadPanicReader;

    impl Read for ZeroReadPanicReader {
        fn read(&mut self, _buf: &mut [u8]) -> io::Result<usize> {
            panic!("ZeroReadPanicReader::read must not be called");
        }
    }

    struct BoundedManifestBytesReader {
        inner: Cursor<Vec<u8>>,
        name: &'static str,
        calls: usize,
        max_calls: usize,
    }

    impl BoundedManifestBytesReader {
        fn new(name: &'static str, data: Vec<u8>, max_calls: usize) -> Self {
            Self {
                inner: Cursor::new(data),
                name,
                calls: 0,
                max_calls,
            }
        }
    }

    impl Read for BoundedManifestBytesReader {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            assert!(
                self.calls < self.max_calls,
                "BoundedManifestBytesReader '{}' exceeded max_calls ({})",
                self.name,
                self.max_calls
            );
            self.calls += 1;
            self.inner.read(buf)
        }
    }

    struct BoundedManifestPaddingReader {
        prefix: Vec<u8>,
        total_len: u64,
        pos: u64,
        calls: usize,
        max_calls: usize,
    }

    impl BoundedManifestPaddingReader {
        fn new(prefix: Vec<u8>, total_len: u64, max_calls: usize) -> Self {
            assert!(total_len >= prefix.len() as u64);
            Self {
                prefix,
                total_len,
                pos: 0,
                calls: 0,
                max_calls,
            }
        }
    }

    impl Read for BoundedManifestPaddingReader {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            assert!(
                self.calls < self.max_calls,
                "BoundedManifestPaddingReader exceeded max_calls ({})",
                self.max_calls
            );
            self.calls += 1;
            if self.pos >= self.total_len {
                return Ok(0);
            }
            let remaining = usize::try_from(self.total_len - self.pos).unwrap_or(usize::MAX);
            let n = buf.len().min(remaining);
            let prefix_len = self.prefix.len() as u64;
            if self.pos < prefix_len {
                let prefix_start = self.pos as usize;
                let from_prefix = n.min(self.prefix.len() - prefix_start);
                buf[..from_prefix]
                    .copy_from_slice(&self.prefix[prefix_start..prefix_start + from_prefix]);
                if from_prefix < n {
                    buf[from_prefix..n].fill(b' ');
                }
            } else {
                buf[..n].fill(b' ');
            }
            self.pos += n as u64;
            Ok(n)
        }
    }

    #[derive(Debug, Clone, Default)]
    struct ChunkReadTrace {
        chunk_index: usize,
        first_read_offset: Option<u64>,
        read_counts: Vec<usize>,
        read_caps: Vec<usize>,
        calls: usize,
    }

    struct TrackedChunkReader {
        data: Vec<u8>,
        offset: usize,
        fail_after: Option<(usize, ErrorKind, &'static str)>,
        chunk_index: usize,
        trace_idx: usize,
        traces: Rc<RefCell<Vec<ChunkReadTrace>>>,
        max_calls: usize,
        eof_probe_seen: bool,
    }

    impl TrackedChunkReader {
        fn new(
            data: Vec<u8>,
            chunk_index: usize,
            traces: Rc<RefCell<Vec<ChunkReadTrace>>>,
            max_calls: usize,
            fail_after: Option<(usize, ErrorKind, &'static str)>,
        ) -> Self {
            let trace_idx = {
                let mut guard = traces.borrow_mut();
                let idx = guard.len();
                guard.push(ChunkReadTrace {
                    chunk_index,
                    ..ChunkReadTrace::default()
                });
                idx
            };
            Self {
                data,
                offset: 0,
                fail_after,
                chunk_index,
                trace_idx,
                traces,
                max_calls,
                eof_probe_seen: false,
            }
        }
    }

    impl Read for TrackedChunkReader {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let mut traces = self.traces.borrow_mut();
            let trace = &mut traces[self.trace_idx];
            assert_eq!(trace.chunk_index, self.chunk_index);
            assert!(
                trace.calls < self.max_calls,
                "TrackedChunkReader({}) exceeded max_calls ({})",
                self.chunk_index,
                self.max_calls
            );
            if trace.first_read_offset.is_none() {
                trace.first_read_offset = Some(self.offset as u64);
            }
            trace.calls += 1;
            trace.read_caps.push(buf.len());

            if let Some((limit, kind, msg)) = self.fail_after {
                if self.offset >= limit {
                    return Err(io::Error::new(kind, msg));
                }
            }

            if self.offset >= self.data.len() {
                self.eof_probe_seen = true;
                trace.read_counts.push(0);
                return Ok(0);
            }

            let mut max_end = self.data.len();
            if let Some((limit, _, _)) = self.fail_after {
                max_end = max_end.min(limit);
            }
            let n = buf.len().min(max_end - self.offset);
            buf[..n].copy_from_slice(&self.data[self.offset..self.offset + n]);
            self.offset += n;
            trace.read_counts.push(n);
            Ok(n)
        }
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    enum DestOp {
        SymlinkMetadata(PathBuf),
        OpenRead(PathBuf),
        CreateNew(PathBuf),
        Write { path: PathBuf, len: usize },
        Flush(PathBuf),
        SyncAll(PathBuf),
        RemoveFile(PathBuf),
        Rename { from: PathBuf, to: PathBuf },
    }

    struct RecordingReadHandle {
        inner: File,
    }

    impl Read for RecordingReadHandle {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.inner.read(buf)
        }
    }

    impl RecoveryReadHandle for RecordingReadHandle {
        fn metadata_len(&self) -> io::Result<u64> {
            self.inner.metadata_len()
        }
    }

    struct RecordingWriteHandle {
        inner: File,
        path: PathBuf,
        ops: Rc<RefCell<Vec<DestOp>>>,
    }

    impl Write for RecordingWriteHandle {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            let n = self.inner.write(buf)?;
            self.ops.borrow_mut().push(DestOp::Write {
                path: self.path.clone(),
                len: n,
            });
            Ok(n)
        }

        fn flush(&mut self) -> io::Result<()> {
            self.ops.borrow_mut().push(DestOp::Flush(self.path.clone()));
            self.inner.flush()
        }
    }

    impl RecoveryWriteHandle for RecordingWriteHandle {
        fn sync_all(&mut self) -> io::Result<()> {
            self.ops
                .borrow_mut()
                .push(DestOp::SyncAll(self.path.clone()));
            RecoveryWriteHandle::sync_all(&mut self.inner)
        }
    }

    struct RecordingDestination {
        inner: RealRecoveryDestination,
        ops: Rc<RefCell<Vec<DestOp>>>,
    }

    impl RecordingDestination {
        fn new() -> Self {
            Self {
                inner: RealRecoveryDestination,
                ops: Rc::new(RefCell::new(Vec::new())),
            }
        }

        fn ops(&self) -> Vec<DestOp> {
            self.ops.borrow().clone()
        }

        fn clear_ops(&self) {
            self.ops.borrow_mut().clear();
        }
    }

    impl RecoveryDestination for RecordingDestination {
        type ReadHandle = RecordingReadHandle;
        type WriteHandle = RecordingWriteHandle;

        fn symlink_metadata(&mut self, path: &Path) -> io::Result<Metadata> {
            self.ops
                .borrow_mut()
                .push(DestOp::SymlinkMetadata(path.to_path_buf()));
            self.inner.symlink_metadata(path)
        }

        fn open_read(&mut self, path: &Path) -> io::Result<Self::ReadHandle> {
            self.ops
                .borrow_mut()
                .push(DestOp::OpenRead(path.to_path_buf()));
            let inner = self.inner.open_read(path)?;
            Ok(RecordingReadHandle { inner })
        }

        fn create_new(&mut self, path: &Path) -> io::Result<Self::WriteHandle> {
            self.ops
                .borrow_mut()
                .push(DestOp::CreateNew(path.to_path_buf()));
            let inner = self.inner.create_new(path)?;
            Ok(RecordingWriteHandle {
                inner,
                path: path.to_path_buf(),
                ops: Rc::clone(&self.ops),
            })
        }

        fn remove_file(&mut self, path: &Path) -> io::Result<()> {
            self.ops
                .borrow_mut()
                .push(DestOp::RemoveFile(path.to_path_buf()));
            self.inner.remove_file(path)
        }

        fn rename(&mut self, from: &Path, to: &Path) -> io::Result<()> {
            self.ops.borrow_mut().push(DestOp::Rename {
                from: from.to_path_buf(),
                to: to.to_path_buf(),
            });
            self.inner.rename(from, to)
        }
    }

    fn canonical_marker_bytes(index: usize, master_blake3: &str) -> Vec<u8> {
        format!("chunker-recovery-v1\n{index}\npart-{index:04}.chk.tmp\n{master_blake3}\n")
            .into_bytes()
    }

    fn is_symlink_capability_limit(err: &io::Error) -> bool {
        #[cfg(windows)]
        if err.raw_os_error() == Some(1314) {
            return true;
        }
        err.kind() == ErrorKind::Unsupported
    }

    fn create_file_symlink(target: &Path, link: &Path) -> io::Result<()> {
        #[cfg(windows)]
        {
            std::os::windows::fs::symlink_file(target, link)
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(target, link)
        }
    }

    fn create_dir_symlink(target: &Path, link: &Path) -> io::Result<()> {
        #[cfg(windows)]
        {
            std::os::windows::fs::symlink_dir(target, link)
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(target, link)
        }
    }

    fn probe_symlink_capability(dir: &Path, test_name: &str, is_dir: bool) -> bool {
        let target = dir.join("symlink-probe-target");
        let link = dir.join("symlink-probe-link");
        if is_dir {
            std::fs::create_dir_all(&target).unwrap();
        }
        let res = if is_dir {
            create_dir_symlink(&target, &link)
        } else {
            create_file_symlink(&target, &link)
        };
        match res {
            Ok(()) => {
                if is_dir {
                    #[cfg(windows)]
                    std::fs::remove_dir(&link).expect("probe dir symlink cleanup must succeed");
                    #[cfg(unix)]
                    std::fs::remove_file(&link).expect("probe symlink cleanup must succeed");
                    std::fs::remove_dir(&target).expect("probe target dir cleanup must succeed");
                } else {
                    std::fs::remove_file(&link).expect("probe file symlink cleanup must succeed");
                }
                true
            }
            Err(err) if is_symlink_capability_limit(&err) => {
                let mut stderr = io::stderr().lock();
                let _ = writeln!(stderr, "{test_name}: skipped ({err})");
                if is_dir {
                    let _ = std::fs::remove_dir(&target);
                }
                false
            }
            Err(err) => panic!("{test_name}: unexpected symlink probe error: {err}"),
        }
    }

    #[test]
    fn open_manifest_error_preserves_scratch() {
        let temp = tempfile::tempdir().unwrap();
        let scratch = temp.path().join("scratch");
        std::fs::create_dir_all(&scratch).unwrap();
        std::fs::write(scratch.join("existing.txt"), b"keep me intact").unwrap();
        let snap_before = snapshot_dir(&scratch);

        let mut open_count = 0usize;
        let mut fetch_count = 0usize;
        let mut dest = RecordingDestination::new();

        let res = download_with_source::<ZeroReadPanicReader, ZeroReadPanicReader, _, _, _>(
            &scratch,
            || {
                open_count += 1;
                Err(io::Error::new(
                    ErrorKind::PermissionDenied,
                    "simulated manifest open failure",
                ))
            },
            |_| {
                fetch_count += 1;
                Ok((ZeroReadPanicReader, 0))
            },
            &mut dest,
        );

        match res {
            Err(ref err @ ChunkerError::Io(ref io_err)) => {
                assert_eq!(io_err.kind(), ErrorKind::PermissionDenied);
                assert_eq!(
                    err.to_string(),
                    "I/O error: simulated manifest open failure"
                );
            }
            other => panic!("expected Io(PermissionDenied), got {other:?}"),
        }
        assert_eq!(open_count, 1);
        assert_eq!(fetch_count, 0);
        assert!(dest.ops().is_empty());
        assert_eq!(snapshot_dir(&scratch), snap_before);
    }

    #[test]
    fn manifest_reported_boundary_is_inclusive() {
        // Case 1: exactly MAX_MANIFEST_BYTES (33_554_432) including whitespace padding succeeds
        let temp = tempfile::tempdir().unwrap();
        let scratch_ok = temp.path().join("ok_boundary");
        std::fs::create_dir_all(&scratch_ok).unwrap();

        let payload = seeded_bytes(11, 200);
        let (manifest, chunk_payloads) = build_manifest_from_payload("bound.bin", &payload, 100);
        let prefix = serde_json::to_vec_pretty(&manifest).unwrap();
        assert!((prefix.len() as u64) < MAX_MANIFEST_BYTES);

        let reader_pos = Rc::new(RefCell::new(0u64));
        let reader_eof = Rc::new(RefCell::new(false));
        struct TrackedPaddedManifestReader {
            inner: BoundedManifestPaddingReader,
            pos_out: Rc<RefCell<u64>>,
            eof_out: Rc<RefCell<bool>>,
        }
        impl Read for TrackedPaddedManifestReader {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                let n = self.inner.read(buf)?;
                *self.pos_out.borrow_mut() = self.inner.pos;
                if n == 0 {
                    *self.eof_out.borrow_mut() = true;
                }
                Ok(n)
            }
        }

        let traces = Rc::new(RefCell::new(Vec::new()));
        let mut dest = RecordingDestination::new();
        let summary = download_with_source(
            &scratch_ok,
            || {
                Ok((
                    TrackedPaddedManifestReader {
                        inner: BoundedManifestPaddingReader::new(prefix, MAX_MANIFEST_BYTES, 4100),
                        pos_out: Rc::clone(&reader_pos),
                        eof_out: Rc::clone(&reader_eof),
                    },
                    Some(MAX_MANIFEST_BYTES),
                ))
            },
            |idx| {
                let data = chunk_payloads[idx].clone();
                let len = data.len() as u64;
                Ok((
                    TrackedChunkReader::new(data, idx, Rc::clone(&traces), 16, None),
                    len,
                ))
            },
            &mut dest,
        )
        .expect("exact 33_554_432 reported manifest must succeed");

        assert_eq!(
            summary,
            RecoverySummary {
                reused_chunks: 0,
                replaced_chunks: 2,
            }
        );
        assert_eq!(*reader_pos.borrow(), MAX_MANIFEST_BYTES);
        assert!(*reader_eof.borrow());
        verify_bundle(&scratch_ok, None, |_| {}).expect("bundle at exact cap must verify");

        // Case 2: MAX_MANIFEST_BYTES + 1 (33_554_433) reported length makes zero Read::read calls
        let scratch_over = temp.path().join("over_boundary");
        std::fs::create_dir_all(&scratch_over).unwrap();
        let snap_over_before = snapshot_dir(&scratch_over);
        let mut open_calls = 0usize;
        let mut fetch_calls = 0usize;
        let mut dest_over = RecordingDestination::new();

        let err_res = download_with_source::<ZeroReadPanicReader, ZeroReadPanicReader, _, _, _>(
            &scratch_over,
            || {
                open_calls += 1;
                Ok((ZeroReadPanicReader, Some(MAX_MANIFEST_BYTES + 1)))
            },
            |_| {
                fetch_calls += 1;
                Ok((ZeroReadPanicReader, 0))
            },
            &mut dest_over,
        );

        match err_res {
            Err(ref err @ ChunkerError::InvalidManifest(_)) => {
                assert_eq!(
                    err.to_string(),
                    "Invalid manifest: Manifest exceeds the 33554432-byte size limit"
                );
            }
            other => panic!("expected InvalidManifest, got {other:?}"),
        }
        assert_eq!(open_calls, 1);
        assert_eq!(fetch_calls, 0);
        assert!(dest_over.ops().is_empty());
        assert_eq!(snapshot_dir(&scratch_over), snap_over_before);
    }

    #[test]
    fn manifest_stream_cap_rejects_unreported_and_underreported_excess() {
        let payload = seeded_bytes(22, 100);
        let (manifest, _) = build_manifest_from_payload("stream_cap.bin", &payload, 100);
        let prefix = serde_json::to_vec_pretty(&manifest).unwrap();

        for total_len in [MAX_MANIFEST_BYTES + 1, MAX_MANIFEST_BYTES + 1024] {
            for reported_len in [Some(prefix.len() as u64), None] {
                let temp = tempfile::tempdir().unwrap();
                let scratch = temp.path().join("scratch");
                std::fs::create_dir_all(&scratch).unwrap();
                let snap_before = snapshot_dir(&scratch);

                let observed_bytes = Rc::new(RefCell::new(0u64));
                struct CountingPadReader {
                    inner: BoundedManifestPaddingReader,
                    observed: Rc<RefCell<u64>>,
                }
                impl Read for CountingPadReader {
                    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                        let n = self.inner.read(buf)?;
                        *self.observed.borrow_mut() += n as u64;
                        Ok(n)
                    }
                }

                let mut fetch_calls = 0usize;
                let mut dest = RecordingDestination::new();
                let res = download_with_source::<_, ZeroReadPanicReader, _, _, _>(
                    &scratch,
                    || {
                        Ok((
                            CountingPadReader {
                                inner: BoundedManifestPaddingReader::new(
                                    prefix.clone(),
                                    total_len,
                                    4200,
                                ),
                                observed: Rc::clone(&observed_bytes),
                            },
                            reported_len,
                        ))
                    },
                    |_| {
                        fetch_calls += 1;
                        Ok((ZeroReadPanicReader, 0))
                    },
                    &mut dest,
                );

                match res {
                    Err(ref err @ ChunkerError::InvalidManifest(_)) => {
                        assert_eq!(
                            err.to_string(),
                            "Invalid manifest: Manifest exceeds the 33554432-byte size limit"
                        );
                    }
                    other => panic!(
                        "expected InvalidManifest for total_len={total_len}, reported_len={reported_len:?}, got {other:?}"
                    ),
                }
                assert_eq!(*observed_bytes.borrow(), MAX_MANIFEST_BYTES + 1);
                assert_eq!(fetch_calls, 0);
                assert!(dest.ops().is_empty());
                assert_eq!(snapshot_dir(&scratch), snap_before);
            }
        }
    }

    #[test]
    fn manifest_invalid_json_structural_and_error_priority() {
        let temp = tempfile::tempdir().unwrap();
        let scratch = temp.path().join("scratch");
        std::fs::create_dir_all(&scratch).unwrap();
        let snap_before = snapshot_dir(&scratch);

        // 1a. Malformed JSON (truncated object / unexpected EOF) with independent line, column, category
        let truncated_json = b"{\n  \"version\": 1,".to_vec();
        let mut fetch_calls = 0usize;
        let mut dest = RecordingDestination::new();
        let res_truncated = download_with_source::<_, ZeroReadPanicReader, _, _, _>(
            &scratch,
            || {
                let len = truncated_json.len() as u64;
                Ok((
                    BoundedManifestBytesReader::new(
                        "incoming_truncated_json",
                        truncated_json.clone(),
                        4,
                    ),
                    Some(len),
                ))
            },
            |_| {
                fetch_calls += 1;
                Ok((ZeroReadPanicReader, 0))
            },
            &mut dest,
        );
        match res_truncated {
            Err(ref err @ ChunkerError::Manifest(ref serde_err)) => {
                assert!(serde_err.is_eof());
                assert_eq!(serde_err.classify(), serde_json::error::Category::Eof);
                assert_eq!(serde_err.line(), 2);
                assert_eq!(serde_err.column(), 15);
                assert_eq!(
                    err.to_string(),
                    "Manifest error: EOF while parsing a value at line 2 column 15"
                );
            }
            other => panic!("expected Manifest(Eof) error, got {other:?}"),
        }
        assert_eq!(fetch_calls, 0);
        assert!(dest.ops().is_empty());
        assert_eq!(snapshot_dir(&scratch), snap_before);

        // 1b. JSON type mismatch with exact line and column diagnostic
        let bad_json = b"{\n  \"version\": \"bad\"\n}".to_vec();
        let res_malformed = download_with_source::<_, ZeroReadPanicReader, _, _, _>(
            &scratch,
            || {
                let len = bad_json.len() as u64;
                Ok((
                    BoundedManifestBytesReader::new("incoming_bad_type_json", bad_json.clone(), 4),
                    Some(len),
                ))
            },
            |_| {
                fetch_calls += 1;
                Ok((ZeroReadPanicReader, 0))
            },
            &mut dest,
        );
        match res_malformed {
            Err(ref err @ ChunkerError::Manifest(ref serde_err)) => {
                assert!(serde_err.is_data());
                assert_eq!(serde_err.line(), 2);
                assert_eq!(serde_err.column(), 18);
                assert_eq!(
                    err.to_string(),
                    "Manifest error: invalid type: string \"bad\", expected u32 at line 2 column 18"
                );
            }
            other => panic!("expected Manifest error, got {other:?}"),
        }
        assert_eq!(fetch_calls, 0);
        assert!(dest.ops().is_empty());
        assert_eq!(snapshot_dir(&scratch), snap_before);

        // 2. Structurally invalid manifest (version = 2)
        let (mut bad_struct_manifest, _) =
            build_manifest_from_payload("bad_ver.bin", &seeded_bytes(33, 64), 64);
        bad_struct_manifest.version = 2;
        let bad_struct_bytes = serde_json::to_vec_pretty(&bad_struct_manifest).unwrap();
        let res_struct = download_with_source::<_, ZeroReadPanicReader, _, _, _>(
            &scratch,
            || {
                let len = bad_struct_bytes.len() as u64;
                Ok((
                    BoundedManifestBytesReader::new(
                        "incoming_bad_version",
                        bad_struct_bytes.clone(),
                        4,
                    ),
                    Some(len),
                ))
            },
            |_| {
                fetch_calls += 1;
                Ok((ZeroReadPanicReader, 0))
            },
            &mut dest,
        );
        match res_struct {
            Err(ref err @ ChunkerError::InvalidManifest(_)) => {
                assert_eq!(
                    err.to_string(),
                    "Invalid manifest: Unsupported version or hash algorithm"
                );
            }
            other => panic!("expected InvalidManifest, got {other:?}"),
        }
        assert_eq!(fetch_calls, 0);
        assert!(dest.ops().is_empty());
        assert_eq!(snapshot_dir(&scratch), snap_before);

        // 3. Error priority: oversized reported manifest length wins over missing scratch path
        let missing_scratch = temp.path().join("does_not_exist");
        let res_priority = download_with_source::<ZeroReadPanicReader, ZeroReadPanicReader, _, _, _>(
            &missing_scratch,
            || Ok((ZeroReadPanicReader, Some(MAX_MANIFEST_BYTES + 1))),
            |_| {
                fetch_calls += 1;
                Ok((ZeroReadPanicReader, 0))
            },
            &mut dest,
        );
        match res_priority {
            Err(ref err @ ChunkerError::InvalidManifest(_)) => {
                assert_eq!(
                    err.to_string(),
                    "Invalid manifest: Manifest exceeds the 33554432-byte size limit"
                );
            }
            other => panic!("expected InvalidManifest priority error, got {other:?}"),
        }
        assert_eq!(fetch_calls, 0);
        assert!(dest.ops().is_empty());
        assert!(std::fs::symlink_metadata(&missing_scratch).is_err());
    }

    #[test]
    fn scratch_path_validation_rejects_missing_file_and_symlink() {
        let temp = tempfile::tempdir().unwrap();
        let payload = seeded_bytes(44, 100);
        let (manifest, _) = build_manifest_from_payload("scratch_check.bin", &payload, 100);
        let manifest_bytes = serde_json::to_vec_pretty(&manifest).unwrap();

        // 1. Missing scratch path
        let missing_path = temp.path().join("missing_scratch");
        let mut fetch_calls = 0usize;
        let mut dest = RecordingDestination::new();
        let res_missing = download_with_source::<_, ZeroReadPanicReader, _, _, _>(
            &missing_path,
            || {
                let len = manifest_bytes.len() as u64;
                Ok((
                    BoundedManifestBytesReader::new(
                        "scratch_missing_path_manifest",
                        manifest_bytes.clone(),
                        4,
                    ),
                    Some(len),
                ))
            },
            |_| {
                fetch_calls += 1;
                Ok((ZeroReadPanicReader, 0))
            },
            &mut dest,
        );
        match res_missing {
            Err(ref err @ ChunkerError::InvalidArgument(_)) => {
                assert_eq!(
                    err.to_string(),
                    format!(
                        "Invalid argument: Scratch path must be an existing directory: {}",
                        missing_path.display()
                    )
                );
            }
            other => panic!("expected InvalidArgument for missing path, got {other:?}"),
        }
        assert!(std::fs::symlink_metadata(&missing_path).is_err());
        assert_eq!(fetch_calls, 0);
        assert!(dest.ops().is_empty());

        // 2. Existing regular file at scratch path
        let file_scratch = temp.path().join("regular_file");
        let file_content = b"not a directory".to_vec();
        std::fs::write(&file_scratch, &file_content).unwrap();
        let res_file = download_with_source::<_, ZeroReadPanicReader, _, _, _>(
            &file_scratch,
            || {
                let len = manifest_bytes.len() as u64;
                Ok((
                    BoundedManifestBytesReader::new(
                        "scratch_regular_file_manifest",
                        manifest_bytes.clone(),
                        4,
                    ),
                    Some(len),
                ))
            },
            |_| {
                fetch_calls += 1;
                Ok((ZeroReadPanicReader, 0))
            },
            &mut dest,
        );
        match res_file {
            Err(ref err @ ChunkerError::InvalidArgument(_)) => {
                assert_eq!(
                    err.to_string(),
                    format!(
                        "Invalid argument: Scratch path must be an existing directory: {}",
                        file_scratch.display()
                    )
                );
            }
            other => panic!("expected InvalidArgument for regular file path, got {other:?}"),
        }
        assert_eq!(read_file_bytes(&file_scratch), file_content);
        assert_eq!(fetch_calls, 0);
        assert!(dest.ops().is_empty());

        // 3. Symlink to an otherwise usable empty directory
        if !probe_symlink_capability(
            temp.path(),
            "download::tests::scratch_path_validation_rejects_missing_file_and_symlink",
            true,
        ) {
            return;
        }
        let target_dir = temp.path().join("usable_target_dir");
        std::fs::create_dir_all(&target_dir).unwrap();
        let link_dir = temp.path().join("symlink_scratch");
        create_dir_symlink(&target_dir, &link_dir)
            .expect("directory symlink creation must succeed after probe");

        let res_sym = download_with_source::<_, ZeroReadPanicReader, _, _, _>(
            &link_dir,
            || {
                let len = manifest_bytes.len() as u64;
                Ok((
                    BoundedManifestBytesReader::new(
                        "scratch_symlink_dir_manifest",
                        manifest_bytes.clone(),
                        4,
                    ),
                    Some(len),
                ))
            },
            |_| {
                fetch_calls += 1;
                Ok((ZeroReadPanicReader, 0))
            },
            &mut dest,
        );
        match res_sym {
            Err(ref err @ ChunkerError::InvalidArgument(_)) => {
                assert_eq!(
                    err.to_string(),
                    format!(
                        "Invalid argument: Scratch path must be an existing directory: {}",
                        link_dir.display()
                    )
                );
            }
            other => panic!("expected InvalidArgument for symlink dir path, got {other:?}"),
        }
        assert!(
            std::fs::symlink_metadata(&link_dir)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert!(snapshot_dir(&target_dir).is_empty());
        assert_eq!(fetch_calls, 0);
        assert!(dest.ops().is_empty());
    }

    #[test]
    fn scratch_dir_stray_file_and_matching_manifest_behavior() {
        let temp = tempfile::tempdir().unwrap();
        let payload = seeded_bytes(55, 180);
        let (manifest, chunk_payloads) = build_manifest_from_payload("stray.bin", &payload, 100);
        let incoming_bytes = serde_json::to_vec_pretty(&manifest).unwrap();

        // 1. Nonempty scratch dir with stray file and no manifest.json
        let stray_scratch = temp.path().join("stray_scratch");
        std::fs::create_dir_all(&stray_scratch).unwrap();
        std::fs::write(stray_scratch.join("stray.txt"), b"leftover stray").unwrap();
        let snap_stray = snapshot_dir(&stray_scratch);
        let mut fetch_calls = 0usize;
        let mut dest = RecordingDestination::new();

        let res_stray = download_with_source::<_, ZeroReadPanicReader, _, _, _>(
            &stray_scratch,
            || {
                let len = incoming_bytes.len() as u64;
                Ok((
                    BoundedManifestBytesReader::new(
                        "stray_dir_incoming_manifest",
                        incoming_bytes.clone(),
                        4,
                    ),
                    Some(len),
                ))
            },
            |_| {
                fetch_calls += 1;
                Ok((ZeroReadPanicReader, 0))
            },
            &mut dest,
        );
        match res_stray {
            Err(ref err @ ChunkerError::InvalidArgument(_)) => {
                assert_eq!(
                    err.to_string(),
                    format!(
                        "Invalid argument: Scratch directory is not empty and has no manifest: {}",
                        stray_scratch.display()
                    )
                );
            }
            other => panic!("expected InvalidArgument for nonempty stray dir, got {other:?}"),
        }
        assert_eq!(fetch_calls, 0);
        assert!(dest.ops().is_empty());
        assert_eq!(snapshot_dir(&stray_scratch), snap_stray);

        // 2. Saved manifest with different whitespace (compact JSON) + unrelated file preserved
        let matching_scratch = temp.path().join("matching_scratch");
        std::fs::create_dir_all(&matching_scratch).unwrap();
        let saved_compact_bytes = serde_json::to_vec(&manifest).unwrap();
        assert_ne!(saved_compact_bytes, incoming_bytes);
        let manifest_path = matching_scratch.join("manifest.json");
        let unrelated_path = matching_scratch.join("unrelated.txt");
        let unrelated_bytes = b"keep unrelated file bytes".to_vec();
        std::fs::write(&manifest_path, &saved_compact_bytes).unwrap();
        std::fs::write(&unrelated_path, &unrelated_bytes).unwrap();

        let traces = Rc::new(RefCell::new(Vec::new()));
        let mut dest_ok = RecordingDestination::new();
        let summary = download_with_source(
            &matching_scratch,
            || {
                let len = incoming_bytes.len() as u64;
                Ok((
                    BoundedManifestBytesReader::new(
                        "matching_compact_incoming_manifest",
                        incoming_bytes.clone(),
                        4,
                    ),
                    Some(len),
                ))
            },
            |idx| {
                let data = chunk_payloads[idx].clone();
                let len = data.len() as u64;
                Ok((
                    TrackedChunkReader::new(data, idx, Rc::clone(&traces), 16, None),
                    len,
                ))
            },
            &mut dest_ok,
        )
        .expect("matching compact manifest must resume and succeed");

        assert_eq!(
            summary,
            RecoverySummary {
                reused_chunks: 0,
                replaced_chunks: 2,
            }
        );
        assert_eq!(read_file_bytes(&manifest_path), saved_compact_bytes);
        assert_eq!(read_file_bytes(&unrelated_path), unrelated_bytes);
        verify_bundle(&matching_scratch, None, |_| {}).expect("bundle must verify");
    }

    #[test]
    fn scratch_manifest_rejects_invalid_and_mismatched_saved_manifests() {
        let temp = tempfile::tempdir().unwrap();
        let payload = seeded_bytes(66, 200);
        let (incoming, chunk_payloads) = build_manifest_from_payload("incoming.bin", &payload, 100);
        let incoming_bytes = serde_json::to_vec_pretty(&incoming).unwrap();

        // 1. Saved manifest.json is a directory
        let dir_scratch = temp.path().join("dir_manifest");
        std::fs::create_dir_all(dir_scratch.join("manifest.json")).unwrap();
        std::fs::write(dir_scratch.join("manifest.json").join("nested.txt"), b"x").unwrap();
        let dir_snap = snapshot_dir(&dir_scratch);
        let mut fetch_calls = 0usize;
        let mut dest = RecordingDestination::new();
        let res_dir = download_with_source::<_, ZeroReadPanicReader, _, _, _>(
            &dir_scratch,
            || {
                let len = incoming_bytes.len() as u64;
                Ok((
                    BoundedManifestBytesReader::new(
                        "saved_dir_incoming_manifest",
                        incoming_bytes.clone(),
                        4,
                    ),
                    Some(len),
                ))
            },
            |_| {
                fetch_calls += 1;
                Ok((ZeroReadPanicReader, 0))
            },
            &mut dest,
        );
        match res_dir {
            Err(ref err @ ChunkerError::InvalidManifest(_)) => {
                assert_eq!(
                    err.to_string(),
                    format!(
                        "Invalid manifest: Scratch manifest must be a regular file: {}",
                        dir_scratch.join("manifest.json").display()
                    )
                );
            }
            other => panic!("expected InvalidManifest for dir manifest, got {other:?}"),
        }
        assert_eq!(fetch_calls, 0);
        assert!(dest.ops().is_empty());
        assert_eq!(snapshot_dir(&dir_scratch), dir_snap);

        // 2a. Saved manifest.json is malformed JSON (truncated object / unexpected EOF)
        let truncated_scratch = temp.path().join("truncated_json_manifest");
        std::fs::create_dir_all(&truncated_scratch).unwrap();
        std::fs::write(
            truncated_scratch.join("manifest.json"),
            b"{\n  \"version\": 1,",
        )
        .unwrap();
        let truncated_snap = snapshot_dir(&truncated_scratch);
        let res_truncated_saved = download_with_source::<_, ZeroReadPanicReader, _, _, _>(
            &truncated_scratch,
            || {
                let len = incoming_bytes.len() as u64;
                Ok((
                    BoundedManifestBytesReader::new(
                        "saved_truncated_incoming_manifest",
                        incoming_bytes.clone(),
                        4,
                    ),
                    Some(len),
                ))
            },
            |_| {
                fetch_calls += 1;
                Ok((ZeroReadPanicReader, 0))
            },
            &mut dest,
        );
        match res_truncated_saved {
            Err(ref err @ ChunkerError::Manifest(ref se)) => {
                assert!(se.is_eof());
                assert_eq!(se.classify(), serde_json::error::Category::Eof);
                assert_eq!(se.line(), 2);
                assert_eq!(se.column(), 15);
                assert_eq!(
                    err.to_string(),
                    "Manifest error: EOF while parsing a value at line 2 column 15"
                );
            }
            other => panic!("expected Manifest(Eof) for truncated saved manifest, got {other:?}"),
        }
        assert_eq!(fetch_calls, 0);
        assert!(dest.ops().is_empty());
        assert_eq!(snapshot_dir(&truncated_scratch), truncated_snap);

        // 2b. Saved manifest.json is JSON type error (fixed line/column)
        let bad_scratch = temp.path().join("bad_json_manifest");
        std::fs::create_dir_all(&bad_scratch).unwrap();
        std::fs::write(
            bad_scratch.join("manifest.json"),
            b"{\n  \"version\": \"oops\"\n}",
        )
        .unwrap();
        let bad_snap = snapshot_dir(&bad_scratch);
        let res_bad = download_with_source::<_, ZeroReadPanicReader, _, _, _>(
            &bad_scratch,
            || {
                let len = incoming_bytes.len() as u64;
                Ok((
                    BoundedManifestBytesReader::new(
                        "saved_bad_type_incoming_manifest",
                        incoming_bytes.clone(),
                        4,
                    ),
                    Some(len),
                ))
            },
            |_| {
                fetch_calls += 1;
                Ok((ZeroReadPanicReader, 0))
            },
            &mut dest,
        );
        match res_bad {
            Err(ref err @ ChunkerError::Manifest(ref se)) => {
                assert!(se.is_data());
                assert_eq!(se.line(), 2);
                assert_eq!(se.column(), 19);
                assert_eq!(
                    err.to_string(),
                    "Manifest error: invalid type: string \"oops\", expected u32 at line 2 column 19"
                );
            }
            other => panic!("expected Manifest error, got {other:?}"),
        }
        assert_eq!(fetch_calls, 0);
        assert!(dest.ops().is_empty());
        assert_eq!(snapshot_dir(&bad_scratch), bad_snap);

        // 3. Saved manifest.json is oversized (> 33_554_432 bytes)
        let over_scratch = temp.path().join("over_manifest");
        std::fs::create_dir_all(&over_scratch).unwrap();
        {
            let over_path = over_scratch.join("manifest.json");
            let mut f = File::create(&over_path).unwrap();
            f.write_all(&incoming_bytes).unwrap();
            let extra = (MAX_MANIFEST_BYTES as usize + 1) - incoming_bytes.len();
            f.write_all(&vec![b' '; extra]).unwrap();
        }
        let over_snap = snapshot_dir(&over_scratch);
        let res_over = download_with_source::<_, ZeroReadPanicReader, _, _, _>(
            &over_scratch,
            || {
                let len = incoming_bytes.len() as u64;
                Ok((
                    BoundedManifestBytesReader::new(
                        "saved_oversized_incoming_manifest",
                        incoming_bytes.clone(),
                        4,
                    ),
                    Some(len),
                ))
            },
            |_| {
                fetch_calls += 1;
                Ok((ZeroReadPanicReader, 0))
            },
            &mut dest,
        );
        match res_over {
            Err(ref err @ ChunkerError::InvalidManifest(_)) => {
                assert_eq!(
                    err.to_string(),
                    "Invalid manifest: Manifest exceeds the 33554432-byte size limit"
                );
            }
            other => panic!("expected InvalidManifest for oversized saved manifest, got {other:?}"),
        }
        assert_eq!(fetch_calls, 0);
        assert!(dest.ops().is_empty());
        assert_eq!(snapshot_dir(&over_scratch), over_snap);

        // 4. Saved manifest.json is valid & complete (bundle would otherwise verify!) but mismatches incoming
        let mismatch_scratch = temp.path().join("mismatch_manifest");
        std::fs::create_dir_all(&mismatch_scratch).unwrap();
        let other_payload = seeded_bytes(77, 200);
        let (other_manifest, other_chunks) =
            build_manifest_from_payload("different.bin", &other_payload, 100);
        std::fs::write(
            mismatch_scratch.join("manifest.json"),
            serde_json::to_vec_pretty(&other_manifest).unwrap(),
        )
        .unwrap();
        for (idx, chunk_bytes) in other_chunks.iter().enumerate() {
            std::fs::write(
                mismatch_scratch.join(format!("part-{idx:04}.chk")),
                chunk_bytes,
            )
            .unwrap();
        }
        verify_bundle(&mismatch_scratch, None, |_| {})
            .expect("saved mismatched bundle itself verifies cleanly");
        let mismatch_snap = snapshot_dir(&mismatch_scratch);

        let res_mismatch = download_with_source::<_, ZeroReadPanicReader, _, _, _>(
            &mismatch_scratch,
            || {
                let len = incoming_bytes.len() as u64;
                Ok((
                    BoundedManifestBytesReader::new(
                        "saved_mismatch_incoming_manifest",
                        incoming_bytes.clone(),
                        4,
                    ),
                    Some(len),
                ))
            },
            |_| {
                fetch_calls += 1;
                Ok((ZeroReadPanicReader, 0))
            },
            &mut dest,
        );
        match res_mismatch {
            Err(ref err @ ChunkerError::InvalidManifest(_)) => {
                assert_eq!(
                    err.to_string(),
                    format!(
                        "Invalid manifest: Scratch manifest does not match the source manifest: {}",
                        mismatch_scratch.join("manifest.json").display()
                    )
                );
            }
            other => panic!("expected InvalidManifest for mismatched manifest, got {other:?}"),
        }
        assert_eq!(fetch_calls, 0);
        assert!(dest.ops().is_empty());
        assert_eq!(snapshot_dir(&mismatch_scratch), mismatch_snap);

        // 5. Saved manifest.json is a symlink pointing to an otherwise valid manifest
        if !probe_symlink_capability(
            temp.path(),
            "download::tests::scratch_manifest_rejects_invalid_and_mismatched_saved_manifests",
            false,
        ) {
            return;
        }
        let target_manifest = temp.path().join("external_valid_manifest.json");
        std::fs::write(&target_manifest, &incoming_bytes).unwrap();
        let sym_scratch = temp.path().join("symlink_manifest_scratch");
        std::fs::create_dir_all(&sym_scratch).unwrap();
        let sym_manifest_path = sym_scratch.join("manifest.json");
        create_file_symlink(&target_manifest, &sym_manifest_path)
            .expect("file symlink creation must succeed after probe");
        for (idx, chunk_bytes) in chunk_payloads.iter().enumerate() {
            std::fs::write(sym_scratch.join(format!("part-{idx:04}.chk")), chunk_bytes).unwrap();
        }
        let sym_snap = snapshot_dir(&sym_scratch);

        let res_sym = download_with_source::<_, ZeroReadPanicReader, _, _, _>(
            &sym_scratch,
            || {
                let len = incoming_bytes.len() as u64;
                Ok((
                    BoundedManifestBytesReader::new(
                        "saved_symlink_incoming_manifest",
                        incoming_bytes.clone(),
                        4,
                    ),
                    Some(len),
                ))
            },
            |_| {
                fetch_calls += 1;
                Ok((ZeroReadPanicReader, 0))
            },
            &mut dest,
        );
        match res_sym {
            Err(ref err @ ChunkerError::InvalidManifest(_)) => {
                assert_eq!(
                    err.to_string(),
                    format!(
                        "Invalid manifest: Scratch manifest must be a regular file: {}",
                        sym_manifest_path.display()
                    )
                );
            }
            other => panic!("expected InvalidManifest for symlink manifest, got {other:?}"),
        }
        assert_eq!(fetch_calls, 0);
        assert!(dest.ops().is_empty());
        assert_eq!(snapshot_dir(&sym_scratch), sym_snap);
        assert_eq!(read_file_bytes(&target_manifest), incoming_bytes);
    }

    #[test]
    fn manifest_tmp_occupied_blocks_with_or_without_final_manifest() {
        let temp = tempfile::tempdir().unwrap();
        let payload = seeded_bytes(88, 128);
        let (manifest, _) = build_manifest_from_payload("tmp_block.bin", &payload, 64);
        let incoming_bytes = serde_json::to_vec_pretty(&manifest).unwrap();

        for with_final in [true, false] {
            let scratch = temp.path().join(format!("scratch_{with_final}"));
            std::fs::create_dir_all(&scratch).unwrap();
            let tmp_path = scratch.join("manifest.json.tmp");
            std::fs::write(&tmp_path, b"occupied manifest tmp").unwrap();
            if with_final {
                std::fs::write(scratch.join("manifest.json"), &incoming_bytes).unwrap();
            }
            let snap_before = snapshot_dir(&scratch);

            let mut fetch_calls = 0usize;
            let mut dest = RecordingDestination::new();
            let res = download_with_source::<_, ZeroReadPanicReader, _, _, _>(
                &scratch,
                || {
                    let len = incoming_bytes.len() as u64;
                    Ok((
                        BoundedManifestBytesReader::new(
                            "manifest_tmp_occupied_incoming",
                            incoming_bytes.clone(),
                            4,
                        ),
                        Some(len),
                    ))
                },
                |_| {
                    fetch_calls += 1;
                    Ok((ZeroReadPanicReader, 0))
                },
                &mut dest,
            );
            match res {
                Err(ref err @ ChunkerError::Io(ref io_err)) => {
                    assert_eq!(io_err.kind(), ErrorKind::AlreadyExists);
                    assert_eq!(
                        err.to_string(),
                        format!(
                            "I/O error: Temporary file already exists: {}. If it is a leftover from an earlier run, remove it and retry.",
                            tmp_path.display()
                        )
                    );
                }
                other => panic!("expected Io(AlreadyExists), got {other:?}"),
            }
            assert_eq!(fetch_calls, 0);
            assert!(dest.ops().is_empty());
            assert_eq!(snapshot_dir(&scratch), snap_before);
        }
    }

    #[test]
    fn fetch_failure_leaves_no_temporary_chunk() {
        let temp = tempfile::tempdir().unwrap();
        let scratch = temp.path().join("fetch_fail");
        std::fs::create_dir_all(&scratch).unwrap();

        let payload = seeded_bytes(99, 400);
        let (manifest, chunk_payloads) = build_manifest_from_payload("four.bin", &payload, 100);
        assert_eq!(manifest.total_chunks, 4);
        let incoming_bytes = serde_json::to_vec_pretty(&manifest).unwrap();

        let traces = Rc::new(RefCell::new(Vec::new()));
        let mut requested = Vec::new();
        let mut dest = RecordingDestination::new();

        let res = download_with_source(
            &scratch,
            || {
                let len = incoming_bytes.len() as u64;
                Ok((
                    BoundedManifestBytesReader::new(
                        "fetch_failure_incoming_manifest",
                        incoming_bytes.clone(),
                        4,
                    ),
                    Some(len),
                ))
            },
            |idx| {
                requested.push(idx);
                if idx == 2 {
                    return Err(io::Error::new(
                        ErrorKind::NotFound,
                        "simulated missing chunk 2",
                    ));
                }
                let data = chunk_payloads[idx].clone();
                let len = data.len() as u64;
                Ok((
                    TrackedChunkReader::new(data, idx, Rc::clone(&traces), 16, None),
                    len,
                ))
            },
            &mut dest,
        );

        match res {
            Err(ref err @ ChunkerError::Io(ref io_err)) => {
                assert_eq!(io_err.kind(), ErrorKind::NotFound);
                assert_eq!(
                    err.to_string(),
                    "I/O error: Failed to fetch part-0002.chk: simulated missing chunk 2"
                );
            }
            other => panic!("expected Io(NotFound) fetch failure, got {other:?}"),
        }

        assert_eq!(requested, vec![0, 1, 2]);
        assert_eq!(
            read_file_bytes(&scratch.join("part-0000.chk")),
            chunk_payloads[0]
        );
        assert_eq!(
            read_file_bytes(&scratch.join("part-0001.chk")),
            chunk_payloads[1]
        );
        assert!(!scratch.join("part-0002.chk").exists());
        assert!(!scratch.join("part-0002.chk.tmp").exists());
        assert!(!scratch.join(".chunker-recovery-part-0002.owner").exists());

        let ops = dest.ops();
        let tmp2 = scratch.join("part-0002.chk.tmp");
        let marker2 = scratch.join(".chunker-recovery-part-0002.owner");
        assert!(!ops.contains(&DestOp::CreateNew(tmp2)));
        assert!(!ops.contains(&DestOp::CreateNew(marker2)));
    }

    #[test]
    fn read_failure_retries_from_zero_and_merges() {
        let temp = tempfile::tempdir().unwrap();
        let scratch = temp.path().join("retry_merge");
        std::fs::create_dir_all(&scratch).unwrap();

        let payload = seeded_bytes(111, 375);
        let (manifest, chunk_payloads) = build_manifest_from_payload("retry.bin", &payload, 100);
        assert_eq!(manifest.total_chunks, 4);
        let incoming_bytes = serde_json::to_vec_pretty(&manifest).unwrap();

        // Run 1: chunks 0 and 1 succeed, chunk 2 fails midway through reading.
        let traces1 = Rc::new(RefCell::new(Vec::new()));
        let mut dest = RecordingDestination::new();
        let res1 = download_with_source(
            &scratch,
            || {
                let len = incoming_bytes.len() as u64;
                Ok((
                    BoundedManifestBytesReader::new(
                        "read_failure_run1_incoming_manifest",
                        incoming_bytes.clone(),
                        4,
                    ),
                    Some(len),
                ))
            },
            |idx| {
                let data = chunk_payloads[idx].clone();
                let len = data.len() as u64;
                let fault =
                    (idx == 2).then_some((40, ErrorKind::BrokenPipe, "simulated stream break"));
                Ok((
                    TrackedChunkReader::new(data, idx, Rc::clone(&traces1), 16, fault),
                    len,
                ))
            },
            &mut dest,
        );

        match res1 {
            Err(ref err @ ChunkerError::Io(ref io_err)) => {
                assert_eq!(io_err.kind(), ErrorKind::BrokenPipe);
                assert_eq!(
                    err.to_string(),
                    "I/O error: Failed to read replacement part-0002.chk: simulated stream break"
                );
            }
            other => panic!("expected Io(BrokenPipe), got {other:?}"),
        }

        let tmp2 = scratch.join("part-0002.chk.tmp");
        let marker2 = scratch.join(".chunker-recovery-part-0002.owner");
        let ops1 = dest.ops();
        assert!(ops1.iter().all(|op| match op {
            DestOp::SymlinkMetadata(p)
            | DestOp::OpenRead(p)
            | DestOp::CreateNew(p)
            | DestOp::Write { path: p, .. }
            | DestOp::Flush(p)
            | DestOp::SyncAll(p)
            | DestOp::RemoveFile(p) => p.starts_with(&scratch),
            DestOp::Rename { from, to } => from.starts_with(&scratch) && to.starts_with(&scratch),
        }));
        let pos_create_tmp = ops1
            .iter()
            .position(|op| *op == DestOp::CreateNew(tmp2.clone()))
            .expect("chunk 2 temp must be created");
        let pos_create_marker = ops1
            .iter()
            .position(|op| *op == DestOp::CreateNew(marker2.clone()))
            .expect("chunk 2 marker must be created");
        let pos_write_tmp = ops1
            .iter()
            .position(|op| matches!(op, DestOp::Write { path, len } if path == &tmp2 && *len > 0))
            .expect("chunk 2 temp must receive positive bytes");
        let pos_remove_tmp = ops1
            .iter()
            .position(|op| *op == DestOp::RemoveFile(tmp2.clone()))
            .expect("chunk 2 temp must be removed");
        let pos_remove_marker = ops1
            .iter()
            .position(|op| *op == DestOp::RemoveFile(marker2.clone()))
            .expect("chunk 2 marker must be removed");
        assert!(pos_create_tmp < pos_create_marker);
        assert!(pos_create_marker < pos_write_tmp);
        assert!(pos_write_tmp < pos_remove_tmp);
        assert!(pos_remove_tmp < pos_remove_marker);

        assert!(!tmp2.exists());
        assert!(!marker2.exists());
        assert!(!scratch.join("part-0002.chk").exists());
        assert_eq!(
            read_file_bytes(&scratch.join("part-0000.chk")),
            chunk_payloads[0]
        );
        assert_eq!(
            read_file_bytes(&scratch.join("part-0001.chk")),
            chunk_payloads[1]
        );

        // Run 2: retry reuses chunks 0..=1, fetches chunks 2..=3 from offset 0, verifies, and merges.
        dest.clear_ops();
        let traces2 = Rc::new(RefCell::new(Vec::new()));
        let mut retry_requested = Vec::new();
        let summary2 = download_with_source(
            &scratch,
            || {
                let len = incoming_bytes.len() as u64;
                Ok((
                    BoundedManifestBytesReader::new(
                        "read_failure_retry_incoming_manifest",
                        incoming_bytes.clone(),
                        4,
                    ),
                    Some(len),
                ))
            },
            |idx| {
                retry_requested.push(idx);
                let data = chunk_payloads[idx].clone();
                let len = data.len() as u64;
                Ok((
                    TrackedChunkReader::new(data, idx, Rc::clone(&traces2), 16, None),
                    len,
                ))
            },
            &mut dest,
        )
        .expect("retry download must succeed");

        assert_eq!(
            summary2,
            RecoverySummary {
                reused_chunks: 2,
                replaced_chunks: 2,
            }
        );
        assert_eq!(retry_requested, vec![2, 3]);

        let traces_guard = traces2.borrow();
        assert_eq!(traces_guard.len(), 2);
        for (trace, idx) in traces_guard.iter().zip([2usize, 3usize]) {
            assert_eq!(trace.chunk_index, idx);
            assert_eq!(trace.first_read_offset, Some(0));
            assert_eq!(trace.read_counts.last(), Some(&0));
            let total_bytes: usize = trace.read_counts.iter().sum();
            assert_eq!(total_bytes as u64, manifest.chunks[idx].size_bytes);
            assert!(trace.read_caps.iter().all(|&c| c <= BUFFER_SIZE));

            let published = read_file_bytes(&scratch.join(format!("part-{idx:04}.chk")));
            let published_hash = blake3::hash(&published).to_hex().to_string();
            assert_eq!(published_hash, manifest.chunks[idx].blake3);
        }

        verify_bundle(&scratch, None, |_| {}).expect("recovered bundle must verify");
        let merged_out = temp.path().join("merged.bin");
        merge_bundle(&scratch, Some(&merged_out), false, None, |_| {})
            .expect("merge_bundle must succeed");
        assert_eq!(read_file_bytes(&merged_out), payload);
    }

    #[test]
    fn chunk_stream_integrity_errors_preserve_earlier_chunks() {
        let payload = seeded_bytes(122, 200);
        let (manifest, chunk_payloads) =
            build_manifest_from_payload("integrity.bin", &payload, 100);
        let incoming_bytes = serde_json::to_vec_pretty(&manifest).unwrap();

        // 1. Wrong reported length: reader panics on any read, zero temp/marker create attempts
        {
            let temp = tempfile::tempdir().unwrap();
            let scratch = temp.path().join("wrong_len");
            std::fs::create_dir_all(&scratch).unwrap();
            let mut dest = RecordingDestination::new();
            let traces = Rc::new(RefCell::new(Vec::new()));
            let res = download_with_source(
                &scratch,
                || {
                    let len = incoming_bytes.len() as u64;
                    Ok((
                        BoundedManifestBytesReader::new(
                            "wrong_reported_len_incoming_manifest",
                            incoming_bytes.clone(),
                            4,
                        ),
                        Some(len),
                    ))
                },
                |idx| {
                    if idx == 1 {
                        return Ok((Box::new(ZeroReadPanicReader) as Box<dyn Read>, 99));
                    }
                    let data = chunk_payloads[idx].clone();
                    let len = data.len() as u64;
                    Ok((
                        Box::new(TrackedChunkReader::new(
                            data,
                            idx,
                            Rc::clone(&traces),
                            16,
                            None,
                        )) as Box<dyn Read>,
                        len,
                    ))
                },
                &mut dest,
            );
            match res {
                Err(
                    ref err @ ChunkerError::SizeMismatch {
                        ref file,
                        expected,
                        actual,
                    },
                ) => {
                    assert_eq!(file, "part-0001.chk");
                    assert_eq!(expected, 100);
                    assert_eq!(actual, 99);
                    assert_eq!(
                        err.to_string(),
                        "Chunk size mismatch for part-0001.chk: expected 100 bytes, got 99 bytes"
                    );
                }
                other => panic!("expected SizeMismatch for wrong reported length, got {other:?}"),
            }
            let tmp1 = scratch.join("part-0001.chk.tmp");
            let marker1 = scratch.join(".chunker-recovery-part-0001.owner");
            assert!(!dest.ops().contains(&DestOp::CreateNew(tmp1)));
            assert!(!dest.ops().contains(&DestOp::CreateNew(marker1)));
            assert_eq!(
                read_file_bytes(&scratch.join("part-0000.chk")),
                chunk_payloads[0]
            );
        }

        // 2. Short stream (1 byte early)
        {
            let temp = tempfile::tempdir().unwrap();
            let scratch = temp.path().join("short_stream");
            std::fs::create_dir_all(&scratch).unwrap();
            let mut dest = RecordingDestination::new();
            let traces = Rc::new(RefCell::new(Vec::new()));
            let res = download_with_source(
                &scratch,
                || {
                    let len = incoming_bytes.len() as u64;
                    Ok((
                        BoundedManifestBytesReader::new(
                            "short_stream_incoming_manifest",
                            incoming_bytes.clone(),
                            4,
                        ),
                        Some(len),
                    ))
                },
                |idx| {
                    let mut data = chunk_payloads[idx].clone();
                    let reported = data.len() as u64;
                    if idx == 1 {
                        data.pop();
                    }
                    Ok((
                        TrackedChunkReader::new(data, idx, Rc::clone(&traces), 16, None),
                        reported,
                    ))
                },
                &mut dest,
            );
            match res {
                Err(ref err @ ChunkerError::SizeMismatch { .. }) => {
                    assert_eq!(
                        err.to_string(),
                        "Chunk size mismatch for part-0001.chk: expected 100 bytes, got 99 bytes"
                    );
                }
                other => panic!("expected SizeMismatch for short stream, got {other:?}"),
            }
            assert!(!scratch.join("part-0001.chk").exists());
            assert_eq!(
                read_file_bytes(&scratch.join("part-0000.chk")),
                chunk_payloads[0]
            );
        }

        // 3. Surplus stream (1 extra byte, observed by probe)
        {
            let temp = tempfile::tempdir().unwrap();
            let scratch = temp.path().join("surplus_stream");
            std::fs::create_dir_all(&scratch).unwrap();
            let mut dest = RecordingDestination::new();
            let traces = Rc::new(RefCell::new(Vec::new()));
            let res = download_with_source(
                &scratch,
                || {
                    let len = incoming_bytes.len() as u64;
                    Ok((
                        BoundedManifestBytesReader::new(
                            "surplus_stream_incoming_manifest",
                            incoming_bytes.clone(),
                            4,
                        ),
                        Some(len),
                    ))
                },
                |idx| {
                    let mut data = chunk_payloads[idx].clone();
                    let reported = data.len() as u64;
                    if idx == 1 {
                        data.push(0xAA);
                    }
                    Ok((
                        TrackedChunkReader::new(data, idx, Rc::clone(&traces), 16, None),
                        reported,
                    ))
                },
                &mut dest,
            );
            match res {
                Err(ref err @ ChunkerError::SizeMismatch { .. }) => {
                    assert_eq!(
                        err.to_string(),
                        "Chunk size mismatch for part-0001.chk: expected 100 bytes, got 101 bytes"
                    );
                }
                other => panic!("expected SizeMismatch for surplus stream, got {other:?}"),
            }
            let trace1 = traces
                .borrow()
                .iter()
                .find(|t| t.chunk_index == 1)
                .unwrap()
                .clone();
            assert_eq!(trace1.read_counts.iter().sum::<usize>(), 101);
            assert!(!scratch.join("part-0001.chk").exists());
            assert_eq!(
                read_file_bytes(&scratch.join("part-0000.chk")),
                chunk_payloads[0]
            );
        }

        // 4. Same-length wrong hash
        {
            let temp = tempfile::tempdir().unwrap();
            let scratch = temp.path().join("wrong_hash");
            std::fs::create_dir_all(&scratch).unwrap();
            let mut dest = RecordingDestination::new();
            let traces = Rc::new(RefCell::new(Vec::new()));
            let mut corrupt_chunk1 = chunk_payloads[1].clone();
            corrupt_chunk1[0] ^= 0xFF;
            let actual_hash = blake3::hash(&corrupt_chunk1).to_hex().to_string();
            let res = download_with_source(
                &scratch,
                || {
                    let len = incoming_bytes.len() as u64;
                    Ok((
                        BoundedManifestBytesReader::new(
                            "wrong_hash_incoming_manifest",
                            incoming_bytes.clone(),
                            4,
                        ),
                        Some(len),
                    ))
                },
                |idx| {
                    let data = if idx == 1 {
                        corrupt_chunk1.clone()
                    } else {
                        chunk_payloads[idx].clone()
                    };
                    let len = data.len() as u64;
                    Ok((
                        TrackedChunkReader::new(data, idx, Rc::clone(&traces), 16, None),
                        len,
                    ))
                },
                &mut dest,
            );
            match res {
                Err(ref err @ ChunkerError::HashMismatch { .. }) => {
                    assert_eq!(
                        err.to_string(),
                        format!(
                            "Hash mismatch for part-0001.chk: expected {}, got {actual_hash}",
                            manifest.chunks[1].blake3
                        )
                    );
                }
                other => panic!("expected HashMismatch, got {other:?}"),
            }
            assert!(!scratch.join("part-0001.chk").exists());
            assert_eq!(
                read_file_bytes(&scratch.join("part-0000.chk")),
                chunk_payloads[0]
            );
        }
    }

    #[test]
    fn unmarked_and_marked_chunk_temp_behaviors() {
        let payload = seeded_bytes(133, 200);
        let (manifest, chunk_payloads) =
            build_manifest_from_payload("leftovers.bin", &payload, 100);
        let incoming_bytes = serde_json::to_vec_pretty(&manifest).unwrap();

        // 1. Unmarked chunk temp blocks before fetching chunk 1
        {
            let temp = tempfile::tempdir().unwrap();
            let scratch = temp.path().join("unmarked_tmp");
            std::fs::create_dir_all(&scratch).unwrap();
            std::fs::write(scratch.join("manifest.json"), &incoming_bytes).unwrap();
            std::fs::write(scratch.join("part-0000.chk"), &chunk_payloads[0]).unwrap();
            let unmarked_tmp = scratch.join("part-0001.chk.tmp");
            let unmarked_bytes = b"unmarked partial bytes".to_vec();
            std::fs::write(&unmarked_tmp, &unmarked_bytes).unwrap();

            let mut fetch_calls = 0usize;
            let mut dest = RecordingDestination::new();
            let res = download_with_source::<_, ZeroReadPanicReader, _, _, _>(
                &scratch,
                || {
                    let len = incoming_bytes.len() as u64;
                    Ok((
                        BoundedManifestBytesReader::new(
                            "unmarked_chunk_tmp_incoming_manifest",
                            incoming_bytes.clone(),
                            4,
                        ),
                        Some(len),
                    ))
                },
                |_| {
                    fetch_calls += 1;
                    Ok((ZeroReadPanicReader, 0))
                },
                &mut dest,
            );
            match res {
                Err(ref err @ ChunkerError::Io(ref io_err)) => {
                    assert_eq!(io_err.kind(), ErrorKind::AlreadyExists);
                    assert_eq!(
                        err.to_string(),
                        format!(
                            "I/O error: Temporary file already exists: {}. If it is a leftover from an earlier run, remove it and retry.",
                            unmarked_tmp.display()
                        )
                    );
                }
                other => {
                    panic!("expected Io(AlreadyExists) for unmarked chunk temp, got {other:?}")
                }
            }
            assert_eq!(fetch_calls, 0);
            assert_eq!(read_file_bytes(&unmarked_tmp), unmarked_bytes);
            assert_eq!(
                read_file_bytes(&scratch.join("part-0000.chk")),
                chunk_payloads[0]
            );
        }

        // 2. Correctly marked chunk temp is removed (temp then marker) before re-fetching chunk 1
        {
            let temp = tempfile::tempdir().unwrap();
            let scratch = temp.path().join("marked_tmp");
            std::fs::create_dir_all(&scratch).unwrap();
            std::fs::write(scratch.join("manifest.json"), &incoming_bytes).unwrap();
            std::fs::write(scratch.join("part-0000.chk"), &chunk_payloads[0]).unwrap();
            let marked_tmp = scratch.join("part-0001.chk.tmp");
            let marker = scratch.join(".chunker-recovery-part-0001.owner");
            std::fs::write(&marked_tmp, &chunk_payloads[1][..50]).unwrap();
            std::fs::write(
                &marker,
                canonical_marker_bytes(1, &manifest.original_file.blake3),
            )
            .unwrap();

            let traces = Rc::new(RefCell::new(Vec::new()));
            let mut fetched = Vec::new();
            let mut dest = RecordingDestination::new();
            let summary = download_with_source(
                &scratch,
                || {
                    let len = incoming_bytes.len() as u64;
                    Ok((
                        BoundedManifestBytesReader::new(
                            "marked_chunk_tmp_incoming_manifest",
                            incoming_bytes.clone(),
                            4,
                        ),
                        Some(len),
                    ))
                },
                |idx| {
                    fetched.push(idx);
                    // Assert old temp and marker were already removed BEFORE fetching chunk 1.
                    assert!(!marked_tmp.exists());
                    assert!(!marker.exists());
                    let data = chunk_payloads[idx].clone();
                    let len = data.len() as u64;
                    Ok((
                        TrackedChunkReader::new(data, idx, Rc::clone(&traces), 16, None),
                        len,
                    ))
                },
                &mut dest,
            )
            .expect("marked chunk temp retry must succeed");

            assert_eq!(
                summary,
                RecoverySummary {
                    reused_chunks: 1,
                    replaced_chunks: 1,
                }
            );
            assert_eq!(fetched, vec![1]);

            let ops = dest.ops();
            let pos_rm_tmp = ops
                .iter()
                .position(|op| *op == DestOp::RemoveFile(marked_tmp.clone()))
                .expect("old temp must be removed");
            let pos_rm_marker = ops
                .iter()
                .position(|op| *op == DestOp::RemoveFile(marker.clone()))
                .expect("old marker must be removed");
            assert!(pos_rm_tmp < pos_rm_marker);

            let traces_guard = traces.borrow();
            assert_eq!(traces_guard.len(), 1);
            assert_eq!(traces_guard[0].chunk_index, 1);
            assert_eq!(traces_guard[0].first_read_offset, Some(0));
            assert_eq!(traces_guard[0].read_counts.last(), Some(&0));
            assert_eq!(
                traces_guard[0].read_counts.iter().sum::<usize>() as u64,
                manifest.chunks[1].size_bytes
            );

            assert!(!marked_tmp.exists());
            assert!(!marker.exists());
            assert_eq!(
                read_file_bytes(&scratch.join("part-0001.chk")),
                chunk_payloads[1]
            );
            verify_bundle(&scratch, None, |_| {}).expect("bundle must verify");
        }
    }

    #[test]
    fn zero_byte_bundle_and_master_hash_failure() {
        // 1. Valid 0-byte bundle
        {
            let temp = tempfile::tempdir().unwrap();
            let scratch = temp.path().join("empty_bundle");
            std::fs::create_dir_all(&scratch).unwrap();
            let (manifest, _) = build_manifest_from_payload("empty.bin", &[], 1024);
            let incoming_bytes = serde_json::to_vec_pretty(&manifest).unwrap();

            let mut fetch_calls = 0usize;
            let mut dest = RecordingDestination::new();
            let summary = download_with_source::<_, ZeroReadPanicReader, _, _, _>(
                &scratch,
                || {
                    let len = incoming_bytes.len() as u64;
                    Ok((
                        BoundedManifestBytesReader::new(
                            "zero_byte_incoming_manifest",
                            incoming_bytes.clone(),
                            4,
                        ),
                        Some(len),
                    ))
                },
                |_| {
                    fetch_calls += 1;
                    Ok((ZeroReadPanicReader, 0))
                },
                &mut dest,
            )
            .expect("empty bundle download must succeed");

            assert_eq!(
                summary,
                RecoverySummary {
                    reused_chunks: 0,
                    replaced_chunks: 0,
                }
            );
            assert_eq!(fetch_calls, 0);
            verify_bundle(&scratch, None, |_| {}).expect("empty bundle must verify");
            let merged_out = temp.path().join("empty_merged.bin");
            merge_bundle(&scratch, Some(&merged_out), false, None, |_| {})
                .expect("empty merge must succeed");
            assert!(read_file_bytes(&merged_out).is_empty());
        }

        // 2. Nonempty bundle where chunks pass but master hash is wrong
        {
            let temp = tempfile::tempdir().unwrap();
            let scratch = temp.path().join("bad_master");
            std::fs::create_dir_all(&scratch).unwrap();
            let payload = seeded_bytes(144, 200);
            let (mut manifest, chunk_payloads) =
                build_manifest_from_payload("bad_master.bin", &payload, 100);
            let real_master = manifest.original_file.blake3.clone();
            let wrong_master = "00".repeat(32);
            assert_ne!(real_master, wrong_master);
            manifest.original_file.blake3 = wrong_master.clone();
            let incoming_bytes = serde_json::to_vec_pretty(&manifest).unwrap();

            let traces = Rc::new(RefCell::new(Vec::new()));
            let mut dest = RecordingDestination::new();
            let res1 = download_with_source(
                &scratch,
                || {
                    let len = incoming_bytes.len() as u64;
                    Ok((
                        BoundedManifestBytesReader::new(
                            "wrong_master_run1_incoming_manifest",
                            incoming_bytes.clone(),
                            4,
                        ),
                        Some(len),
                    ))
                },
                |idx| {
                    let data = chunk_payloads[idx].clone();
                    let len = data.len() as u64;
                    Ok((
                        TrackedChunkReader::new(data, idx, Rc::clone(&traces), 16, None),
                        len,
                    ))
                },
                &mut dest,
            );
            match res1 {
                Err(ref err @ ChunkerError::HashMismatch { .. }) => {
                    assert_eq!(
                        err.to_string(),
                        format!(
                            "Hash mismatch for bad_master.bin: expected {wrong_master}, got {real_master}"
                        )
                    );
                }
                other => panic!("expected master HashMismatch, got {other:?}"),
            }
            let snap_after_first = snapshot_dir(&scratch);
            assert!(snap_after_first.contains_key("manifest.json"));
            assert!(snap_after_first.contains_key("part-0000.chk"));
            assert!(snap_after_first.contains_key("part-0001.chk"));

            // Retry with same source reuses both chunks (0 fetches) and fails the same master check
            let mut retry_fetches = 0usize;
            let res2 = download_with_source::<_, ZeroReadPanicReader, _, _, _>(
                &scratch,
                || {
                    let len = incoming_bytes.len() as u64;
                    Ok((
                        BoundedManifestBytesReader::new(
                            "wrong_master_retry_incoming_manifest",
                            incoming_bytes.clone(),
                            4,
                        ),
                        Some(len),
                    ))
                },
                |_| {
                    retry_fetches += 1;
                    Ok((ZeroReadPanicReader, 0))
                },
                &mut dest,
            );
            match res2 {
                Err(ref err @ ChunkerError::HashMismatch { .. }) => {
                    assert_eq!(
                        err.to_string(),
                        format!(
                            "Hash mismatch for bad_master.bin: expected {wrong_master}, got {real_master}"
                        )
                    );
                }
                other => panic!("expected retry master HashMismatch, got {other:?}"),
            }
            assert_eq!(retry_fetches, 0);
            assert_eq!(snapshot_dir(&scratch), snap_after_first);
        }
    }
}

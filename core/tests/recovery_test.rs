mod common;

use std::cell::RefCell;
use std::collections::{BTreeMap, VecDeque};
use std::fs::{File, OpenOptions};
use std::io::{self, ErrorKind, Read, Seek, Write};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use chunker_core::error::ChunkerError;
use chunker_core::fs_utils::{clean_orphan_chunks, clean_stale_tmp_files};
use chunker_core::manifest::{Manifest, load_manifest};
use chunker_core::merge::merge_bundle;
use chunker_core::split::split_file;
use chunker_core::verify::verify_bundle;
use chunker_core::{
    BUFFER_SIZE, RealRecoveryDestination, RecoveryDestination, RecoveryReadHandle, RecoverySummary,
    RecoveryWriteHandle, recover_with_io_unstable,
};

const ONE_MIB: u64 = 1024 * 1024;
const TWO_MIB: usize = 2 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
enum RecordedOp {
    SymlinkMetadata {
        path: PathBuf,
    },
    OpenRead {
        path: PathBuf,
    },
    ReadMetaLen {
        path: PathBuf,
        len: u64,
    },
    ReadChunk {
        path: PathBuf,
        requested_cap: usize,
        bytes_read: usize,
    },
    CloseRead {
        path: PathBuf,
    },
    CreateNew {
        path: PathBuf,
    },
    Write {
        path: PathBuf,
        bytes: usize,
    },
    SyncAll {
        path: PathBuf,
    },
    CloseWrite {
        path: PathBuf,
    },
    RemoveFile {
        path: PathBuf,
    },
    Rename {
        from: PathBuf,
        to: PathBuf,
    },
}

impl RecordedOp {
    fn is_mutation(&self) -> bool {
        matches!(
            self,
            RecordedOp::CreateNew { .. }
                | RecordedOp::Write { .. }
                | RecordedOp::SyncAll { .. }
                | RecordedOp::RemoveFile { .. }
                | RecordedOp::Rename { .. }
        )
    }

    fn touches_chunk(&self, idx: usize) -> bool {
        let final_name = format!("part-{idx:04}.chk");
        let tmp_name = format!("{final_name}.tmp");
        let marker_name = format!(".chunker-recovery-part-{idx:04}.owner");
        let matches_name = |p: &Path| {
            matches!(
                p.file_name().and_then(|n| n.to_str()),
                Some(n) if n == final_name || n == tmp_name || n == marker_name
            )
        };
        match self {
            RecordedOp::SymlinkMetadata { path }
            | RecordedOp::OpenRead { path }
            | RecordedOp::ReadMetaLen { path, .. }
            | RecordedOp::ReadChunk { path, .. }
            | RecordedOp::CloseRead { path }
            | RecordedOp::CreateNew { path }
            | RecordedOp::Write { path, .. }
            | RecordedOp::SyncAll { path }
            | RecordedOp::CloseWrite { path }
            | RecordedOp::RemoveFile { path } => matches_name(path),
            RecordedOp::Rename { from, to } => matches_name(from) || matches_name(to),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum FaultTarget {
    OpenRead(PathBuf),
    CreateNew(PathBuf),
    Write(PathBuf),
    SyncAll(PathBuf),
    RemoveFile(PathBuf),
    RenameFrom(PathBuf),
}

enum FaultAction {
    Fail(ErrorKind, String),
    CreateBlockerBeforeCreateNew(Vec<u8>),
}

#[derive(Default)]
struct FaultState {
    actions: BTreeMap<FaultTarget, VecDeque<FaultAction>>,
}

impl FaultState {
    fn push(&mut self, target: FaultTarget, action: FaultAction) {
        self.actions.entry(target).or_default().push_back(action);
    }

    fn take(&mut self, target: &FaultTarget) -> Option<FaultAction> {
        self.actions.get_mut(target).and_then(VecDeque::pop_front)
    }
}

fn push_event(log: &Rc<RefCell<Vec<RecordedOp>>>, op: RecordedOp) {
    log.borrow_mut().push(op);
}

fn take_fault(faults: &Rc<RefCell<FaultState>>, target: &FaultTarget) -> Option<FaultAction> {
    faults.borrow_mut().take(target)
}

struct RecordedReadHandle {
    inner: Option<File>,
    path: PathBuf,
    log: Rc<RefCell<Vec<RecordedOp>>>,
}

impl Read for RecordedReadHandle {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.as_mut().unwrap().read(buf)?;
        push_event(
            &self.log,
            RecordedOp::ReadChunk {
                path: self.path.clone(),
                requested_cap: buf.len(),
                bytes_read: n,
            },
        );
        Ok(n)
    }
}

impl RecoveryReadHandle for RecordedReadHandle {
    fn metadata_len(&self) -> io::Result<u64> {
        let len = self.inner.as_ref().unwrap().metadata()?.len();
        push_event(
            &self.log,
            RecordedOp::ReadMetaLen {
                path: self.path.clone(),
                len,
            },
        );
        Ok(len)
    }
}

impl Drop for RecordedReadHandle {
    fn drop(&mut self) {
        drop(self.inner.take());
        push_event(
            &self.log,
            RecordedOp::CloseRead {
                path: self.path.clone(),
            },
        );
    }
}

struct RecordedWriteHandle {
    inner: Option<File>,
    path: PathBuf,
    log: Rc<RefCell<Vec<RecordedOp>>>,
    faults: Rc<RefCell<FaultState>>,
}

impl Write for RecordedWriteHandle {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if let Some(FaultAction::Fail(kind, msg)) =
            take_fault(&self.faults, &FaultTarget::Write(self.path.clone()))
        {
            push_event(
                &self.log,
                RecordedOp::Write {
                    path: self.path.clone(),
                    bytes: 0,
                },
            );
            return Err(io::Error::new(kind, msg));
        }
        let n = self.inner.as_mut().unwrap().write(buf)?;
        push_event(
            &self.log,
            RecordedOp::Write {
                path: self.path.clone(),
                bytes: n,
            },
        );
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.as_mut().unwrap().flush()
    }
}

impl RecoveryWriteHandle for RecordedWriteHandle {
    fn sync_all(&mut self) -> io::Result<()> {
        push_event(
            &self.log,
            RecordedOp::SyncAll {
                path: self.path.clone(),
            },
        );
        if let Some(FaultAction::Fail(kind, msg)) =
            take_fault(&self.faults, &FaultTarget::SyncAll(self.path.clone()))
        {
            return Err(io::Error::new(kind, msg));
        }
        self.inner.as_mut().unwrap().sync_all()
    }
}

impl Drop for RecordedWriteHandle {
    fn drop(&mut self) {
        drop(self.inner.take());
        push_event(
            &self.log,
            RecordedOp::CloseWrite {
                path: self.path.clone(),
            },
        );
    }
}

struct RecordingDestination {
    inner: RealRecoveryDestination,
    log: Rc<RefCell<Vec<RecordedOp>>>,
    faults: Rc<RefCell<FaultState>>,
}

impl RecordingDestination {
    fn new() -> Self {
        Self {
            inner: RealRecoveryDestination,
            log: Rc::new(RefCell::new(Vec::new())),
            faults: Rc::new(RefCell::new(FaultState::default())),
        }
    }

    fn inject(&mut self, target: FaultTarget, action: FaultAction) {
        self.faults.borrow_mut().push(target, action);
    }

    fn events(&self) -> Vec<RecordedOp> {
        self.log.borrow().clone()
    }

    fn clear_events(&self) {
        self.log.borrow_mut().clear();
    }
}

impl RecoveryDestination for RecordingDestination {
    type ReadHandle = RecordedReadHandle;
    type WriteHandle = RecordedWriteHandle;

    fn symlink_metadata(&mut self, path: &Path) -> io::Result<std::fs::Metadata> {
        push_event(
            &self.log,
            RecordedOp::SymlinkMetadata {
                path: path.to_path_buf(),
            },
        );
        self.inner.symlink_metadata(path)
    }

    fn open_read(&mut self, path: &Path) -> io::Result<Self::ReadHandle> {
        push_event(
            &self.log,
            RecordedOp::OpenRead {
                path: path.to_path_buf(),
            },
        );
        if let Some(FaultAction::Fail(kind, msg)) =
            take_fault(&self.faults, &FaultTarget::OpenRead(path.to_path_buf()))
        {
            return Err(io::Error::new(kind, msg));
        }
        let file = self.inner.open_read(path)?;
        Ok(RecordedReadHandle {
            inner: Some(file),
            path: path.to_path_buf(),
            log: Rc::clone(&self.log),
        })
    }

    fn create_new(&mut self, path: &Path) -> io::Result<Self::WriteHandle> {
        push_event(
            &self.log,
            RecordedOp::CreateNew {
                path: path.to_path_buf(),
            },
        );
        match take_fault(&self.faults, &FaultTarget::CreateNew(path.to_path_buf())) {
            Some(FaultAction::Fail(kind, msg)) => return Err(io::Error::new(kind, msg)),
            Some(FaultAction::CreateBlockerBeforeCreateNew(bytes)) => {
                std::fs::write(path, &bytes).unwrap();
            }
            None => {}
        }
        let file = self.inner.create_new(path)?;
        Ok(RecordedWriteHandle {
            inner: Some(file),
            path: path.to_path_buf(),
            log: Rc::clone(&self.log),
            faults: Rc::clone(&self.faults),
        })
    }

    fn remove_file(&mut self, path: &Path) -> io::Result<()> {
        push_event(
            &self.log,
            RecordedOp::RemoveFile {
                path: path.to_path_buf(),
            },
        );
        if let Some(FaultAction::Fail(kind, msg)) =
            take_fault(&self.faults, &FaultTarget::RemoveFile(path.to_path_buf()))
        {
            return Err(io::Error::new(kind, msg));
        }
        self.inner.remove_file(path)
    }

    fn rename(&mut self, from: &Path, to: &Path) -> io::Result<()> {
        push_event(
            &self.log,
            RecordedOp::Rename {
                from: from.to_path_buf(),
                to: to.to_path_buf(),
            },
        );
        if let Some(FaultAction::Fail(kind, msg)) =
            take_fault(&self.faults, &FaultTarget::RenameFrom(from.to_path_buf()))
        {
            return Err(io::Error::new(kind, msg));
        }
        self.inner.rename(from, to)
    }
}

#[derive(Debug, Clone)]
struct FetchTrace {
    chunk_index: usize,
    first_read_offset: Option<u64>,
    read_caps: Vec<usize>,
    read_counts: Vec<usize>,
}

struct FetchReader<R> {
    inner: R,
    trace_index: usize,
    traces: Rc<RefCell<Vec<FetchTrace>>>,
    calls: usize,
    max_calls: usize,
    panic_on_call: Option<usize>,
}

impl<R: Read + Seek> FetchReader<R> {
    fn new(
        inner: R,
        chunk_index: usize,
        traces: Rc<RefCell<Vec<FetchTrace>>>,
        max_calls: usize,
        panic_on_call: Option<usize>,
    ) -> Self {
        let trace_index = {
            let mut guard = traces.borrow_mut();
            guard.push(FetchTrace {
                chunk_index,
                first_read_offset: None,
                read_caps: Vec::new(),
                read_counts: Vec::new(),
            });
            guard.len() - 1
        };
        Self {
            inner,
            trace_index,
            traces,
            calls: 0,
            max_calls,
            panic_on_call,
        }
    }
}

impl<R: Read + Seek> Read for FetchReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.calls += 1;
        if self.calls > self.max_calls {
            panic!(
                "FetchReader call limit exceeded: {} > {}",
                self.calls, self.max_calls
            );
        }
        if self.panic_on_call == Some(self.calls) {
            panic!("injected panic in FetchReader on call {}", self.calls);
        }
        let is_first = {
            let guard = self.traces.borrow();
            guard[self.trace_index].first_read_offset.is_none()
        };
        if is_first {
            let pos = self.inner.stream_position()?;
            let mut guard = self.traces.borrow_mut();
            guard[self.trace_index].first_read_offset = Some(pos);
        }
        let n = self.inner.read(buf)?;
        {
            let mut guard = self.traces.borrow_mut();
            guard[self.trace_index].read_caps.push(buf.len());
            guard[self.trace_index].read_counts.push(n);
        }
        Ok(n)
    }
}

struct ReadOnlyGuard {
    path: PathBuf,
}

impl ReadOnlyGuard {
    fn lock(path: &Path) -> Self {
        let mut perms = std::fs::metadata(path).unwrap().permissions();
        perms.set_readonly(true);
        std::fs::set_permissions(path, perms).unwrap();
        let open_rw = OpenOptions::new().read(true).write(true).open(path);
        assert!(
            open_rw.is_err(),
            "fixture must deny read+write open on {}",
            path.display()
        );
        Self {
            path: path.to_path_buf(),
        }
    }
}

impl Drop for ReadOnlyGuard {
    #[allow(clippy::permissions_set_readonly_false)]
    fn drop(&mut self) {
        if let Ok(meta) = std::fs::metadata(&self.path) {
            let mut perms = meta.permissions();
            perms.set_readonly(false);
            let _ = std::fs::set_permissions(&self.path, perms);
        }
    }
}

fn read_bytes(path: &Path) -> Vec<u8> {
    let mut file = File::open(path).unwrap();
    let mut buf = Vec::new();
    file.read_to_end(&mut buf).unwrap();
    buf
}

fn snapshot_dir(dir: &Path) -> BTreeMap<String, (u64, String)> {
    let mut snap = BTreeMap::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name().to_string_lossy().into_owned();
        let path = entry.path();
        let meta = std::fs::symlink_metadata(&path).unwrap();
        let hash = if meta.is_file() {
            blake3::hash(&read_bytes(&path)).to_hex().to_string()
        } else {
            format!("nonfile:{:?}", meta.file_type())
        };
        snap.insert(name, (meta.len(), hash));
    }
    snap
}

fn canonical_marker_bytes(index: usize, manifest: &Manifest) -> Vec<u8> {
    format!(
        "chunker-recovery-v1\n{index}\npart-{index:04}.chk.tmp\n{}\n",
        manifest.original_file.blake3
    )
    .into_bytes()
}

fn setup_split_bundle(
    root: &Path,
    seed: u64,
    total_len: usize,
    chunk_size: u64,
) -> (Vec<u8>, PathBuf, PathBuf, Manifest) {
    let payload = common::seeded_bytes(seed, total_len);
    let src_file = root.join("payload.bin");
    std::fs::write(&src_file, &payload).unwrap();

    let remote_root = root.join("remote");
    std::fs::create_dir_all(&remote_root).unwrap();
    let summary = split_file(&src_file, &remote_root, chunk_size, None, |_| {}).unwrap();
    let remote_bundle = summary.bundle_path;
    let manifest = load_manifest(&remote_bundle).unwrap();

    let dest_bundle = root.join("local").join("payload.bin.chunks");
    std::fs::create_dir_all(&dest_bundle).unwrap();
    std::fs::copy(
        remote_bundle.join("manifest.json"),
        dest_bundle.join("manifest.json"),
    )
    .unwrap();

    (payload, remote_bundle, dest_bundle, manifest)
}

fn write_stderr_marker(msg: &str) {
    let mut stderr = io::stderr().lock();
    writeln!(stderr, "{msg}").unwrap();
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

fn is_symlink_capability_limit(err: &io::Error) -> bool {
    #[cfg(windows)]
    if err.raw_os_error() == Some(1314) {
        return true;
    }
    err.kind() == ErrorKind::Unsupported
}

fn probe_symlink_capability(dir: &Path, test_name: &str) -> bool {
    let target = dir.join("symlink-probe-target.bin");
    let link = dir.join("symlink-probe-link.bin");
    match create_file_symlink(&target, &link) {
        Ok(()) => {
            std::fs::remove_file(&link).expect("probe symlink cleanup must succeed");
            true
        }
        Err(err) if is_symlink_capability_limit(&err) => {
            write_stderr_marker(&format!("{test_name}: skipped ({err})"));
            false
        }
        Err(err) => panic!("{test_name}: unexpected symlink probe error: {err}"),
    }
}

#[test]
fn interrupted_retry_reuses_valid_chunk_and_restarts_marked_partial() {
    let temp = common::make_temp_dir();
    let (original_bytes, remote_bundle, dest_bundle, manifest) =
        setup_split_bundle(temp.path(), 601, TWO_MIB, ONE_MIB);

    std::fs::copy(
        remote_bundle.join("part-0000.chk"),
        dest_bundle.join("part-0000.chk"),
    )
    .unwrap();
    let chunk1_bytes = read_bytes(&remote_bundle.join("part-0001.chk"));
    let tmp1_path = dest_bundle.join("part-0001.chk.tmp");
    let marker1_path = dest_bundle.join(".chunker-recovery-part-0001.owner");
    std::fs::write(&tmp1_path, &chunk1_bytes[..chunk1_bytes.len() / 2]).unwrap();
    std::fs::write(&marker1_path, canonical_marker_bytes(1, &manifest)).unwrap();

    let remote_snap_before = snapshot_dir(&remote_bundle);
    let chunk0_path = dest_bundle.join("part-0000.chk");
    let chunk0_hash_before = blake3::hash(&read_bytes(&chunk0_path)).to_hex().to_string();
    #[cfg(unix)]
    let chunk0_id_before = {
        use std::os::unix::fs::MetadataExt;
        let m = std::fs::metadata(&chunk0_path).unwrap();
        (m.dev(), m.ino())
    };
    let ro_guard = ReadOnlyGuard::lock(&chunk0_path);

    let traces = Rc::new(RefCell::new(Vec::new()));
    let mut dest = RecordingDestination::new();

    let summary = recover_with_io_unstable(
        &manifest,
        &dest_bundle,
        |idx| {
            let p = remote_bundle.join(format!("part-{idx:04}.chk"));
            let file = File::open(&p)?;
            let len = file.metadata()?.len();
            Ok((
                FetchReader::new(file, idx, Rc::clone(&traces), 16, None),
                len,
            ))
        },
        &mut dest,
    )
    .expect("interrupted retry recovery must succeed");

    assert_eq!(
        summary,
        RecoverySummary {
            reused_chunks: 1,
            replaced_chunks: 1,
        }
    );
    assert_eq!(snapshot_dir(&remote_bundle), remote_snap_before);

    let traces_guard = traces.borrow();
    assert_eq!(traces_guard.len(), 1);
    assert_eq!(traces_guard[0].chunk_index, 1);
    assert_eq!(traces_guard[0].first_read_offset, Some(0));
    assert_eq!(traces_guard[0].read_counts.last(), Some(&0));
    let total_fetched: usize = traces_guard[0].read_counts.iter().sum();
    assert_eq!(total_fetched as u64, manifest.chunks[1].size_bytes);
    assert!(
        traces_guard[0]
            .read_caps
            .iter()
            .all(|&cap| cap <= BUFFER_SIZE)
    );

    let events = dest.events();
    let chunk0_events: Vec<_> = events.iter().filter(|e| e.touches_chunk(0)).collect();
    assert!(
        chunk0_events
            .iter()
            .any(|e| matches!(e, RecordedOp::OpenRead { path } if path == &chunk0_path))
    );
    assert!(!chunk0_events.iter().any(|e| e.is_mutation()));
    let chunk0_bytes_read: usize = chunk0_events
        .iter()
        .filter_map(|e| match e {
            RecordedOp::ReadChunk { bytes_read, .. } => Some(*bytes_read),
            _ => None,
        })
        .sum();
    assert_eq!(chunk0_bytes_read as u64, manifest.chunks[0].size_bytes);

    let chunk1_mutations: Vec<_> = events
        .iter()
        .filter(|e| e.touches_chunk(1) && e.is_mutation())
        .collect();
    assert_eq!(
        chunk1_mutations,
        vec![
            &RecordedOp::RemoveFile {
                path: tmp1_path.clone()
            },
            &RecordedOp::RemoveFile {
                path: marker1_path.clone()
            },
            &RecordedOp::CreateNew {
                path: tmp1_path.clone()
            },
            &RecordedOp::CreateNew {
                path: marker1_path.clone()
            },
            &RecordedOp::Write {
                path: marker1_path.clone(),
                bytes: canonical_marker_bytes(1, &manifest).len()
            },
            &RecordedOp::SyncAll {
                path: marker1_path.clone()
            },
            &RecordedOp::Write {
                path: tmp1_path.clone(),
                bytes: ONE_MIB as usize
            },
            &RecordedOp::SyncAll {
                path: tmp1_path.clone()
            },
            &RecordedOp::Rename {
                from: tmp1_path.clone(),
                to: dest_bundle.join("part-0001.chk")
            },
            &RecordedOp::RemoveFile {
                path: marker1_path.clone()
            },
        ]
    );

    drop(ro_guard);
    assert_eq!(
        blake3::hash(&read_bytes(&chunk0_path)).to_hex().as_str(),
        chunk0_hash_before
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let m = std::fs::metadata(&chunk0_path).unwrap();
        assert_eq!((m.dev(), m.ino()), chunk0_id_before);
    }
    assert!(!tmp1_path.exists());
    assert!(!marker1_path.exists());
    assert_eq!(
        blake3::hash(&read_bytes(&dest_bundle.join("part-0001.chk")))
            .to_hex()
            .as_str(),
        manifest.chunks[1].blake3
    );

    let dest_snap_before_verify = snapshot_dir(&dest_bundle);
    verify_bundle(&dest_bundle, None, |_| {}).expect("verify after recovery must succeed");
    assert_eq!(snapshot_dir(&dest_bundle), dest_snap_before_verify);

    let merged_path = temp.path().join("merged.bin");
    merge_bundle(&dest_bundle, Some(&merged_path), false, None, |_| {})
        .expect("merge after recovery must succeed");
    assert_eq!(read_bytes(&merged_path), original_bytes);

    // Clean complete bundle rerun: zero fetches and zero mutations.
    drop(traces_guard);
    traces.borrow_mut().clear();
    dest.clear_events();
    let rerun = recover_with_io_unstable(
        &manifest,
        &dest_bundle,
        |idx| {
            let p = remote_bundle.join(format!("part-{idx:04}.chk"));
            let file = File::open(&p)?;
            let len = file.metadata()?.len();
            Ok((
                FetchReader::new(file, idx, Rc::clone(&traces), 16, None),
                len,
            ))
        },
        &mut dest,
    )
    .expect("clean rerun must succeed");
    assert_eq!(
        rerun,
        RecoverySummary {
            reused_chunks: 2,
            replaced_chunks: 0,
        }
    );
    assert!(traces.borrow().is_empty());
    assert!(!dest.events().iter().any(RecordedOp::is_mutation));
}

#[test]
fn chunk_larger_than_1mib_caps_read_requests_at_1mib() {
    let temp = common::make_temp_dir();
    let chunk_size = ONE_MIB + 256 * 1024;
    let total_len = (chunk_size as usize) + 4096;
    let (original_bytes, remote_bundle, dest_bundle, manifest) =
        setup_split_bundle(temp.path(), 602, total_len, chunk_size);

    // Seed valid short chunk 1, leave chunk 0 (> 1 MiB) to be fetched, then rerun to verify >1 MiB read cap on local verify too.
    std::fs::copy(
        remote_bundle.join("part-0001.chk"),
        dest_bundle.join("part-0001.chk"),
    )
    .unwrap();

    let traces = Rc::new(RefCell::new(Vec::new()));
    let mut dest = RecordingDestination::new();
    let summary = recover_with_io_unstable(
        &manifest,
        &dest_bundle,
        |idx| {
            let p = remote_bundle.join(format!("part-{idx:04}.chk"));
            let file = File::open(&p)?;
            let len = file.metadata()?.len();
            Ok((
                FetchReader::new(file, idx, Rc::clone(&traces), 16, None),
                len,
            ))
        },
        &mut dest,
    )
    .expect("large chunk recovery must succeed");
    assert_eq!(
        summary,
        RecoverySummary {
            reused_chunks: 1,
            replaced_chunks: 1,
        }
    );
    assert!(
        traces.borrow()[0]
            .read_caps
            .iter()
            .all(|&c| c <= BUFFER_SIZE)
    );

    dest.clear_events();
    traces.borrow_mut().clear();
    let second = recover_with_io_unstable(
        &manifest,
        &dest_bundle,
        |idx| {
            let p = remote_bundle.join(format!("part-{idx:04}.chk"));
            let file = File::open(&p)?;
            let len = file.metadata()?.len();
            Ok((
                FetchReader::new(file, idx, Rc::clone(&traces), 16, None),
                len,
            ))
        },
        &mut dest,
    )
    .unwrap();
    assert_eq!(
        second,
        RecoverySummary {
            reused_chunks: 2,
            replaced_chunks: 0,
        }
    );
    assert!(traces.borrow().is_empty());
    let local_caps: Vec<usize> = dest
        .events()
        .iter()
        .filter_map(|e| match e {
            RecordedOp::ReadChunk {
                path,
                requested_cap,
                ..
            } if path == &dest_bundle.join("part-0000.chk") => Some(*requested_cap),
            _ => None,
        })
        .collect();
    assert!(local_caps.len() >= 2);
    assert!(local_caps.iter().all(|&c| c <= BUFFER_SIZE));

    let merged_path = temp.path().join("merged_large.bin");
    merge_bundle(&dest_bundle, Some(&merged_path), false, None, |_| {}).unwrap();
    assert_eq!(read_bytes(&merged_path), original_bytes);
}

#[test]
fn unmarked_occupied_temp_refused_before_fetch() {
    let temp = common::make_temp_dir();
    let (_bytes, remote_bundle, dest_bundle, manifest) =
        setup_split_bundle(temp.path(), 603, TWO_MIB, ONE_MIB);

    std::fs::copy(
        remote_bundle.join("part-0000.chk"),
        dest_bundle.join("part-0000.chk"),
    )
    .unwrap();
    let tmp1 = dest_bundle.join("part-0001.chk.tmp");
    let sentinel = b"unmarked-occupied-temp";
    std::fs::write(&tmp1, sentinel).unwrap();

    let traces = Rc::new(RefCell::new(Vec::new()));
    let mut dest = RecordingDestination::new();
    let err = recover_with_io_unstable(
        &manifest,
        &dest_bundle,
        |idx| {
            let p = remote_bundle.join(format!("part-{idx:04}.chk"));
            let file = File::open(&p)?;
            let len = file.metadata()?.len();
            Ok((
                FetchReader::new(file, idx, Rc::clone(&traces), 16, None),
                len,
            ))
        },
        &mut dest,
    )
    .expect_err("unmarked occupied temp must be refused");

    match &err {
        ChunkerError::Io(io_err) => assert_eq!(io_err.kind(), ErrorKind::AlreadyExists),
        other => panic!("expected ChunkerError::Io(AlreadyExists), got {other:?}"),
    }
    let expected = format!(
        "I/O error: Temporary file already exists: {}. If it is a leftover from an earlier run, remove it and retry.",
        tmp1.display()
    );
    assert_eq!(err.to_string(), expected);
    assert!(traces.borrow().is_empty());
    assert!(!dest.events().iter().any(RecordedOp::is_mutation));
    assert_eq!(read_bytes(&tmp1), sentinel);
    assert!(!dest_bundle.join("part-0001.chk").exists());
}

#[test]
fn marker_size_boundary_256_vs_257_and_capped_read() {
    // 1) Exactly 256 bytes (noncanonical) without temp -> content validation error + retry guidance
    {
        let temp = common::make_temp_dir();
        let (_bytes, remote_bundle, dest_bundle, manifest) =
            setup_split_bundle(temp.path(), 604, TWO_MIB, ONE_MIB);
        std::fs::copy(
            remote_bundle.join("part-0000.chk"),
            dest_bundle.join("part-0000.chk"),
        )
        .unwrap();

        let marker1 = dest_bundle.join(".chunker-recovery-part-0001.owner");
        let bytes_256 = vec![b'a'; 256];
        std::fs::write(&marker1, &bytes_256).unwrap();

        let traces = Rc::new(RefCell::new(Vec::new()));
        let mut dest = RecordingDestination::new();
        let err = recover_with_io_unstable(
            &manifest,
            &dest_bundle,
            |idx| {
                let p = remote_bundle.join(format!("part-{idx:04}.chk"));
                let file = File::open(&p)?;
                let len = file.metadata()?.len();
                Ok((
                    FetchReader::new(file, idx, Rc::clone(&traces), 16, None),
                    len,
                ))
            },
            &mut dest,
        )
        .expect_err("256-byte malformed marker must fail content check");

        match &err {
            ChunkerError::Io(io_err) => assert_eq!(io_err.kind(), ErrorKind::InvalidData),
            other => panic!("expected Io(InvalidData), got {other:?}"),
        }
        let expected_256 = format!(
            "I/O error: Invalid recovery marker at {}: contents do not match the expected chunk and manifest. Move this marker out of the bundle directory and retry.",
            marker1.display()
        );
        assert_eq!(err.to_string(), expected_256);
        assert!(traces.borrow().is_empty());
        assert!(!dest.events().iter().any(RecordedOp::is_mutation));
        assert_eq!(read_bytes(&marker1), bytes_256);
    }

    // 2) Exactly 257 bytes -> size check error
    {
        let temp = common::make_temp_dir();
        let (_bytes, remote_bundle, dest_bundle, manifest) =
            setup_split_bundle(temp.path(), 605, TWO_MIB, ONE_MIB);
        std::fs::copy(
            remote_bundle.join("part-0000.chk"),
            dest_bundle.join("part-0000.chk"),
        )
        .unwrap();

        let marker1 = dest_bundle.join(".chunker-recovery-part-0001.owner");
        let bytes_257 = vec![b'b'; 257];
        std::fs::write(&marker1, &bytes_257).unwrap();

        let traces = Rc::new(RefCell::new(Vec::new()));
        let mut dest = RecordingDestination::new();
        let err = recover_with_io_unstable(
            &manifest,
            &dest_bundle,
            |idx| {
                let p = remote_bundle.join(format!("part-{idx:04}.chk"));
                let file = File::open(&p)?;
                let len = file.metadata()?.len();
                Ok((
                    FetchReader::new(file, idx, Rc::clone(&traces), 16, None),
                    len,
                ))
            },
            &mut dest,
        )
        .expect_err("257-byte marker must fail size check");

        match &err {
            ChunkerError::Io(io_err) => assert_eq!(io_err.kind(), ErrorKind::InvalidData),
            other => panic!("expected Io(InvalidData), got {other:?}"),
        }
        let expected_257 = format!(
            "I/O error: Invalid recovery marker at {}: exceeds 256 bytes",
            marker1.display()
        );
        assert_eq!(err.to_string(), expected_257);
        assert!(traces.borrow().is_empty());
        assert!(!dest.events().iter().any(RecordedOp::is_mutation));
        assert_eq!(read_bytes(&marker1), bytes_257);
    }

    // 3) 512-byte marker -> handle reads are capped at 257 bytes total
    {
        let temp = common::make_temp_dir();
        let (_bytes, remote_bundle, dest_bundle, manifest) =
            setup_split_bundle(temp.path(), 606, TWO_MIB, ONE_MIB);
        std::fs::copy(
            remote_bundle.join("part-0000.chk"),
            dest_bundle.join("part-0000.chk"),
        )
        .unwrap();

        let marker1 = dest_bundle.join(".chunker-recovery-part-0001.owner");
        let bytes_512 = vec![b'c'; 512];
        std::fs::write(&marker1, &bytes_512).unwrap();

        let traces = Rc::new(RefCell::new(Vec::new()));
        let mut dest = RecordingDestination::new();
        let err = recover_with_io_unstable(
            &manifest,
            &dest_bundle,
            |idx| {
                let p = remote_bundle.join(format!("part-{idx:04}.chk"));
                let file = File::open(&p)?;
                let len = file.metadata()?.len();
                Ok((
                    FetchReader::new(file, idx, Rc::clone(&traces), 16, None),
                    len,
                ))
            },
            &mut dest,
        )
        .expect_err("512-byte marker must fail size check");

        let expected_512 = format!(
            "I/O error: Invalid recovery marker at {}: exceeds 256 bytes",
            marker1.display()
        );
        assert_eq!(err.to_string(), expected_512);
        let marker_bytes_read: usize = dest
            .events()
            .iter()
            .filter_map(|e| match e {
                RecordedOp::ReadChunk {
                    path, bytes_read, ..
                } if path == &marker1 => Some(*bytes_read),
                _ => None,
            })
            .sum();
        assert_eq!(marker_bytes_read, 257);
        assert!(traces.borrow().is_empty());
        assert!(!dest.events().iter().any(RecordedOp::is_mutation));
        assert_eq!(read_bytes(&marker1), bytes_512);
    }
}

#[test]
fn mismatched_index_and_master_hash_markers_refused() {
    // Mismatched chunk index (with temp present -> no orphan suffix)
    {
        let temp = common::make_temp_dir();
        let (_bytes, remote_bundle, dest_bundle, manifest) =
            setup_split_bundle(temp.path(), 607, TWO_MIB, ONE_MIB);
        std::fs::copy(
            remote_bundle.join("part-0000.chk"),
            dest_bundle.join("part-0000.chk"),
        )
        .unwrap();
        let tmp1 = dest_bundle.join("part-0001.chk.tmp");
        let marker1 = dest_bundle.join(".chunker-recovery-part-0001.owner");
        std::fs::write(&tmp1, b"half").unwrap();
        let wrong_index_marker = canonical_marker_bytes(0, &manifest);
        std::fs::write(&marker1, &wrong_index_marker).unwrap();

        let traces = Rc::new(RefCell::new(Vec::new()));
        let mut dest = RecordingDestination::new();
        let err = recover_with_io_unstable(
            &manifest,
            &dest_bundle,
            |idx| {
                let p = remote_bundle.join(format!("part-{idx:04}.chk"));
                let file = File::open(&p)?;
                let len = file.metadata()?.len();
                Ok((
                    FetchReader::new(file, idx, Rc::clone(&traces), 16, None),
                    len,
                ))
            },
            &mut dest,
        )
        .expect_err("wrong index marker must be refused");

        let expected = format!(
            "I/O error: Invalid recovery marker at {}: contents do not match the expected chunk and manifest",
            marker1.display()
        );
        assert_eq!(err.to_string(), expected);
        assert!(traces.borrow().is_empty());
        assert!(!dest.events().iter().any(RecordedOp::is_mutation));
        assert_eq!(read_bytes(&tmp1), b"half");
        assert_eq!(read_bytes(&marker1), wrong_index_marker);
    }

    // Mismatched master hash (without temp -> orphan guidance suffix)
    {
        let temp = common::make_temp_dir();
        let (_bytes, remote_bundle, dest_bundle, manifest) =
            setup_split_bundle(temp.path(), 608, TWO_MIB, ONE_MIB);
        std::fs::copy(
            remote_bundle.join("part-0000.chk"),
            dest_bundle.join("part-0000.chk"),
        )
        .unwrap();
        let marker1 = dest_bundle.join(".chunker-recovery-part-0001.owner");
        let wrong_hash = "0".repeat(64);
        let wrong_marker = format!("chunker-recovery-v1\n1\npart-0001.chk.tmp\n{wrong_hash}\n");
        std::fs::write(&marker1, wrong_marker.as_bytes()).unwrap();

        let traces = Rc::new(RefCell::new(Vec::new()));
        let mut dest = RecordingDestination::new();
        let err = recover_with_io_unstable(
            &manifest,
            &dest_bundle,
            |idx| {
                let p = remote_bundle.join(format!("part-{idx:04}.chk"));
                let file = File::open(&p)?;
                let len = file.metadata()?.len();
                Ok((
                    FetchReader::new(file, idx, Rc::clone(&traces), 16, None),
                    len,
                ))
            },
            &mut dest,
        )
        .expect_err("wrong master hash marker must be refused");

        let expected = format!(
            "I/O error: Invalid recovery marker at {}: contents do not match the expected chunk and manifest. Move this marker out of the bundle directory and retry.",
            marker1.display()
        );
        assert_eq!(err.to_string(), expected);
        assert!(traces.borrow().is_empty());
        assert!(!dest.events().iter().any(RecordedOp::is_mutation));
        assert_eq!(read_bytes(&marker1), wrong_marker.as_bytes());
    }
}

#[test]
fn valid_chunk_cleans_marked_leftovers_and_refuses_unmarked_temp() {
    // 1) Orphan matching marker beside valid chunk 0
    {
        let temp = common::make_temp_dir();
        let (_bytes, remote_bundle, dest_bundle, manifest) =
            setup_split_bundle(temp.path(), 609, TWO_MIB, ONE_MIB);
        std::fs::copy(
            remote_bundle.join("part-0000.chk"),
            dest_bundle.join("part-0000.chk"),
        )
        .unwrap();
        std::fs::copy(
            remote_bundle.join("part-0001.chk"),
            dest_bundle.join("part-0001.chk"),
        )
        .unwrap();
        let marker0 = dest_bundle.join(".chunker-recovery-part-0000.owner");
        std::fs::write(&marker0, canonical_marker_bytes(0, &manifest)).unwrap();

        let traces = Rc::new(RefCell::new(Vec::new()));
        let mut dest = RecordingDestination::new();
        let summary = recover_with_io_unstable(
            &manifest,
            &dest_bundle,
            |idx| {
                let p = remote_bundle.join(format!("part-{idx:04}.chk"));
                let file = File::open(&p)?;
                let len = file.metadata()?.len();
                Ok((
                    FetchReader::new(file, idx, Rc::clone(&traces), 16, None),
                    len,
                ))
            },
            &mut dest,
        )
        .unwrap();

        assert_eq!(
            summary,
            RecoverySummary {
                reused_chunks: 2,
                replaced_chunks: 0,
            }
        );
        assert!(traces.borrow().is_empty());
        assert!(!marker0.exists());
        let mutations: Vec<_> = dest
            .events()
            .into_iter()
            .filter(RecordedOp::is_mutation)
            .collect();
        assert_eq!(mutations, vec![RecordedOp::RemoveFile { path: marker0 }]);
    }

    // 2) Marked pair (temp + marker) beside valid chunk 0 -> temp removed first, then marker
    {
        let temp = common::make_temp_dir();
        let (_bytes, remote_bundle, dest_bundle, manifest) =
            setup_split_bundle(temp.path(), 610, TWO_MIB, ONE_MIB);
        std::fs::copy(
            remote_bundle.join("part-0000.chk"),
            dest_bundle.join("part-0000.chk"),
        )
        .unwrap();
        std::fs::copy(
            remote_bundle.join("part-0001.chk"),
            dest_bundle.join("part-0001.chk"),
        )
        .unwrap();
        let tmp0 = dest_bundle.join("part-0000.chk.tmp");
        let marker0 = dest_bundle.join(".chunker-recovery-part-0000.owner");
        std::fs::write(&tmp0, b"stale partial").unwrap();
        std::fs::write(&marker0, canonical_marker_bytes(0, &manifest)).unwrap();

        let traces = Rc::new(RefCell::new(Vec::new()));
        let mut dest = RecordingDestination::new();
        let summary = recover_with_io_unstable(
            &manifest,
            &dest_bundle,
            |idx| {
                let p = remote_bundle.join(format!("part-{idx:04}.chk"));
                let file = File::open(&p)?;
                let len = file.metadata()?.len();
                Ok((
                    FetchReader::new(file, idx, Rc::clone(&traces), 16, None),
                    len,
                ))
            },
            &mut dest,
        )
        .unwrap();

        assert_eq!(
            summary,
            RecoverySummary {
                reused_chunks: 2,
                replaced_chunks: 0,
            }
        );
        assert!(traces.borrow().is_empty());
        assert!(!tmp0.exists());
        assert!(!marker0.exists());
        let mutations: Vec<_> = dest
            .events()
            .into_iter()
            .filter(RecordedOp::is_mutation)
            .collect();
        assert_eq!(
            mutations,
            vec![
                RecordedOp::RemoveFile { path: tmp0 },
                RecordedOp::RemoveFile { path: marker0 },
            ]
        );
    }

    // 3) Unmarked temp beside valid chunk 0 -> refused with zero fetches/mutations
    {
        let temp = common::make_temp_dir();
        let (_bytes, remote_bundle, dest_bundle, manifest) =
            setup_split_bundle(temp.path(), 611, TWO_MIB, ONE_MIB);
        std::fs::copy(
            remote_bundle.join("part-0000.chk"),
            dest_bundle.join("part-0000.chk"),
        )
        .unwrap();
        std::fs::copy(
            remote_bundle.join("part-0001.chk"),
            dest_bundle.join("part-0001.chk"),
        )
        .unwrap();
        let tmp0 = dest_bundle.join("part-0000.chk.tmp");
        std::fs::write(&tmp0, b"do-not-delete").unwrap();

        let traces = Rc::new(RefCell::new(Vec::new()));
        let mut dest = RecordingDestination::new();
        let err = recover_with_io_unstable(
            &manifest,
            &dest_bundle,
            |idx| {
                let p = remote_bundle.join(format!("part-{idx:04}.chk"));
                let file = File::open(&p)?;
                let len = file.metadata()?.len();
                Ok((
                    FetchReader::new(file, idx, Rc::clone(&traces), 16, None),
                    len,
                ))
            },
            &mut dest,
        )
        .expect_err("unmarked temp beside valid chunk 0 must be refused");

        let expected = format!(
            "I/O error: Temporary file already exists: {}. If it is a leftover from an earlier run, remove it and retry.",
            tmp0.display()
        );
        assert_eq!(err.to_string(), expected);
        assert!(traces.borrow().is_empty());
        assert!(!dest.events().iter().any(RecordedOp::is_mutation));
        assert_eq!(read_bytes(&tmp0), b"do-not-delete");
    }
}

#[test]
fn occupied_temp_detected_at_create_new_after_precheck() {
    let temp = common::make_temp_dir();
    let (_bytes, remote_bundle, dest_bundle, manifest) =
        setup_split_bundle(temp.path(), 612, TWO_MIB, ONE_MIB);
    std::fs::copy(
        remote_bundle.join("part-0000.chk"),
        dest_bundle.join("part-0000.chk"),
    )
    .unwrap();

    let tmp1 = dest_bundle.join("part-0001.chk.tmp");
    let marker1 = dest_bundle.join(".chunker-recovery-part-0001.owner");
    let blocker = b"concurrent-blocker-bytes".to_vec();

    let traces = Rc::new(RefCell::new(Vec::new()));
    let mut dest = RecordingDestination::new();
    dest.inject(
        FaultTarget::CreateNew(tmp1.clone()),
        FaultAction::CreateBlockerBeforeCreateNew(blocker.clone()),
    );

    let err = recover_with_io_unstable(
        &manifest,
        &dest_bundle,
        |idx| {
            let p = remote_bundle.join(format!("part-{idx:04}.chk"));
            let file = File::open(&p)?;
            let len = file.metadata()?.len();
            Ok((
                FetchReader::new(file, idx, Rc::clone(&traces), 16, None),
                len,
            ))
        },
        &mut dest,
    )
    .expect_err("create_new conflict must fail");

    match &err {
        ChunkerError::Io(io_err) => assert_eq!(io_err.kind(), ErrorKind::AlreadyExists),
        other => panic!("expected Io(AlreadyExists), got {other:?}"),
    }
    let expected = format!(
        "I/O error: Temporary file already exists: {}. If it is a leftover from an earlier run, remove it and retry.",
        tmp1.display()
    );
    assert_eq!(err.to_string(), expected);
    assert_eq!(traces.borrow().len(), 1);
    assert_eq!(traces.borrow()[0].chunk_index, 1);
    assert!(!marker1.exists());
    assert_eq!(read_bytes(&tmp1), blocker);

    // Retry without injection: pre-check refuses immediately with zero fetches and no marker.
    traces.borrow_mut().clear();
    dest.clear_events();
    let retry_err = recover_with_io_unstable(
        &manifest,
        &dest_bundle,
        |idx| {
            let p = remote_bundle.join(format!("part-{idx:04}.chk"));
            let file = File::open(&p)?;
            let len = file.metadata()?.len();
            Ok((
                FetchReader::new(file, idx, Rc::clone(&traces), 16, None),
                len,
            ))
        },
        &mut dest,
    )
    .expect_err("retry with occupied temp must fail at precheck");
    assert_eq!(retry_err.to_string(), expected);
    assert!(traces.borrow().is_empty());
    assert!(!marker1.exists());
    assert_eq!(read_bytes(&tmp1), blocker);
}

#[test]
fn same_size_corrupt_final_chunk0_replaced_and_short_final_chunk_preserved() {
    let temp = common::make_temp_dir();
    let total_len = (ONE_MIB as usize) + 4096;
    let (_bytes, remote_bundle, dest_bundle, manifest) =
        setup_split_bundle(temp.path(), 613, total_len, ONE_MIB);

    // Chunk 0 is corrupt with exact 1 MiB length; chunk 1 (4096 bytes) is valid.
    let corrupt_chunk0 = common::seeded_bytes(9613, ONE_MIB as usize);
    let chunk0_path = dest_bundle.join("part-0000.chk");
    let chunk1_path = dest_bundle.join("part-0001.chk");
    std::fs::write(&chunk0_path, &corrupt_chunk0).unwrap();
    std::fs::copy(remote_bundle.join("part-0001.chk"), &chunk1_path).unwrap();
    let chunk1_hash_before = blake3::hash(&read_bytes(&chunk1_path)).to_hex().to_string();

    let traces = Rc::new(RefCell::new(Vec::new()));
    let mut dest = RecordingDestination::new();
    let summary = recover_with_io_unstable(
        &manifest,
        &dest_bundle,
        |idx| {
            let p = remote_bundle.join(format!("part-{idx:04}.chk"));
            let file = File::open(&p)?;
            let len = file.metadata()?.len();
            Ok((
                FetchReader::new(file, idx, Rc::clone(&traces), 16, None),
                len,
            ))
        },
        &mut dest,
    )
    .expect("corrupt chunk 0 must be replaced");

    assert_eq!(
        summary,
        RecoverySummary {
            reused_chunks: 1,
            replaced_chunks: 1,
        }
    );
    assert_eq!(traces.borrow().len(), 1);
    assert_eq!(traces.borrow()[0].chunk_index, 0);
    assert_eq!(
        blake3::hash(&read_bytes(&chunk0_path)).to_hex().as_str(),
        manifest.chunks[0].blake3
    );
    assert_eq!(
        blake3::hash(&read_bytes(&chunk1_path)).to_hex().as_str(),
        chunk1_hash_before
    );
    assert!(
        !dest
            .events()
            .iter()
            .any(|e| e.touches_chunk(1) && e.is_mutation())
    );

    let events = dest.events();
    let tmp0_path = dest_bundle.join("part-0000.chk.tmp");
    let close_read_idx = events
        .iter()
        .position(|e| {
            e == &RecordedOp::CloseRead {
                path: chunk0_path.clone(),
            }
        })
        .unwrap();
    let sync_idx = events
        .iter()
        .position(|e| {
            e == &RecordedOp::SyncAll {
                path: tmp0_path.clone(),
            }
        })
        .unwrap();
    let close_write_idx = events
        .iter()
        .position(|e| {
            e == &RecordedOp::CloseWrite {
                path: tmp0_path.clone(),
            }
        })
        .unwrap();
    let rename_idx = events
        .iter()
        .position(|e| {
            e == &RecordedOp::Rename {
                from: tmp0_path.clone(),
                to: chunk0_path.clone(),
            }
        })
        .unwrap();
    assert!(close_read_idx < rename_idx);
    assert!(sync_idx < close_write_idx && close_write_idx < rename_idx);
}

#[test]
fn invalid_manifest_empty_manifest_and_existing_file_permission_denied() {
    // 1) Invalid manifest
    {
        let temp = common::make_temp_dir();
        let (_bytes, remote_bundle, dest_bundle, mut manifest) =
            setup_split_bundle(temp.path(), 614, TWO_MIB, ONE_MIB);
        manifest.version = 99;

        let traces = Rc::new(RefCell::new(Vec::new()));
        let mut dest = RecordingDestination::new();
        let err = recover_with_io_unstable(
            &manifest,
            &dest_bundle,
            |idx| {
                let p = remote_bundle.join(format!("part-{idx:04}.chk"));
                let file = File::open(&p)?;
                let len = file.metadata()?.len();
                Ok((
                    FetchReader::new(file, idx, Rc::clone(&traces), 16, None),
                    len,
                ))
            },
            &mut dest,
        )
        .expect_err("invalid manifest must fail");
        assert!(matches!(err, ChunkerError::InvalidManifest(_)));
        assert_eq!(
            err.to_string(),
            "Invalid manifest: Unsupported version or hash algorithm"
        );
        assert!(traces.borrow().is_empty());
        assert!(dest.events().is_empty());
    }

    // 2) Valid empty manifest
    {
        let temp = common::make_temp_dir();
        let (_bytes, remote_bundle, dest_bundle, manifest) =
            setup_split_bundle(temp.path(), 615, 0, ONE_MIB);
        let traces = Rc::new(RefCell::new(Vec::new()));
        let mut dest = RecordingDestination::new();
        let summary = recover_with_io_unstable(
            &manifest,
            &dest_bundle,
            |idx| {
                let p = remote_bundle.join(format!("part-{idx:04}.chk"));
                let file = File::open(&p)?;
                let len = file.metadata()?.len();
                Ok((
                    FetchReader::new(file, idx, Rc::clone(&traces), 16, None),
                    len,
                ))
            },
            &mut dest,
        )
        .unwrap();
        assert_eq!(
            summary,
            RecoverySummary {
                reused_chunks: 0,
                replaced_chunks: 0,
            }
        );
        assert!(traces.borrow().is_empty());
        assert!(!dest.events().iter().any(RecordedOp::is_mutation));
    }

    // 3) Existing-file PermissionDenied propagates without fetching or overwriting
    {
        let temp = common::make_temp_dir();
        let (_bytes, remote_bundle, dest_bundle, manifest) =
            setup_split_bundle(temp.path(), 616, TWO_MIB, ONE_MIB);
        let chunk0_path = dest_bundle.join("part-0000.chk");
        std::fs::copy(remote_bundle.join("part-0000.chk"), &chunk0_path).unwrap();
        let chunk0_before = read_bytes(&chunk0_path);

        let traces = Rc::new(RefCell::new(Vec::new()));
        let mut dest = RecordingDestination::new();
        dest.inject(
            FaultTarget::OpenRead(chunk0_path.clone()),
            FaultAction::Fail(ErrorKind::PermissionDenied, "denied open".into()),
        );

        let err = recover_with_io_unstable(
            &manifest,
            &dest_bundle,
            |idx| {
                let p = remote_bundle.join(format!("part-{idx:04}.chk"));
                let file = File::open(&p)?;
                let len = file.metadata()?.len();
                Ok((
                    FetchReader::new(file, idx, Rc::clone(&traces), 16, None),
                    len,
                ))
            },
            &mut dest,
        )
        .expect_err("open_read PermissionDenied must propagate");
        match &err {
            ChunkerError::Io(io_err) => assert_eq!(io_err.kind(), ErrorKind::PermissionDenied),
            other => panic!("expected Io(PermissionDenied), got {other:?}"),
        }
        assert!(err.to_string().contains("part-0000.chk"));
        assert!(traces.borrow().is_empty());
        assert!(!dest.events().iter().any(RecordedOp::is_mutation));
        assert_eq!(read_bytes(&chunk0_path), chunk0_before);
    }
}

#[test]
fn missing_source_permission_denied_and_wrong_reported_length() {
    // 1) Missing source chunk 1
    {
        let temp = common::make_temp_dir();
        let (_bytes, remote_bundle, dest_bundle, manifest) =
            setup_split_bundle(temp.path(), 617, TWO_MIB, ONE_MIB);
        std::fs::copy(
            remote_bundle.join("part-0000.chk"),
            dest_bundle.join("part-0000.chk"),
        )
        .unwrap();
        std::fs::remove_file(remote_bundle.join("part-0001.chk")).unwrap();
        let dest_before = snapshot_dir(&dest_bundle);

        let missing_probe = File::open(temp.path().join("missing_probe.chk")).unwrap_err();
        let expected_msg = format!("I/O error: Failed to fetch part-0001.chk: {missing_probe}");

        let mut dest = RecordingDestination::new();
        let err = recover_with_io_unstable(
            &manifest,
            &dest_bundle,
            |idx| {
                let p = remote_bundle.join(format!("part-{idx:04}.chk"));
                let file = File::open(&p)?;
                let len = file.metadata()?.len();
                Ok((file, len))
            },
            &mut dest,
        )
        .unwrap_err();
        match &err {
            ChunkerError::Io(io_err) => assert_eq!(io_err.kind(), ErrorKind::NotFound),
            other => panic!("expected Io(NotFound), got {other:?}"),
        }
        assert_eq!(err.to_string(), expected_msg);
        assert_eq!(snapshot_dir(&dest_bundle), dest_before);
        assert!(!dest.events().iter().any(RecordedOp::is_mutation));
    }

    // 2) Source PermissionDenied
    {
        let temp = common::make_temp_dir();
        let (_bytes, remote_bundle, dest_bundle, manifest) =
            setup_split_bundle(temp.path(), 618, TWO_MIB, ONE_MIB);
        std::fs::copy(
            remote_bundle.join("part-0000.chk"),
            dest_bundle.join("part-0000.chk"),
        )
        .unwrap();
        let dest_before = snapshot_dir(&dest_bundle);

        let mut dest = RecordingDestination::new();
        let err = recover_with_io_unstable(
            &manifest,
            &dest_bundle,
            |_idx| -> io::Result<(File, u64)> {
                Err(io::Error::new(ErrorKind::PermissionDenied, "remote denied"))
            },
            &mut dest,
        )
        .unwrap_err();
        match &err {
            ChunkerError::Io(io_err) => assert_eq!(io_err.kind(), ErrorKind::PermissionDenied),
            other => panic!("expected Io(PermissionDenied), got {other:?}"),
        }
        assert_eq!(
            err.to_string(),
            "I/O error: Failed to fetch part-0001.chk: remote denied"
        );
        assert_eq!(snapshot_dir(&dest_bundle), dest_before);
        assert!(!dest.events().iter().any(RecordedOp::is_mutation));
    }

    // 3) Wrong reported length fails before opening replacement temp
    {
        let temp = common::make_temp_dir();
        let (_bytes, remote_bundle, dest_bundle, manifest) =
            setup_split_bundle(temp.path(), 619, TWO_MIB, ONE_MIB);
        std::fs::copy(
            remote_bundle.join("part-0000.chk"),
            dest_bundle.join("part-0000.chk"),
        )
        .unwrap();
        let dest_before = snapshot_dir(&dest_bundle);

        let mut dest = RecordingDestination::new();
        let err = recover_with_io_unstable(
            &manifest,
            &dest_bundle,
            |idx| {
                let p = remote_bundle.join(format!("part-{idx:04}.chk"));
                let file = File::open(&p)?;
                Ok((file, ONE_MIB - 7))
            },
            &mut dest,
        )
        .unwrap_err();
        assert_eq!(
            err.to_string(),
            format!(
                "Chunk size mismatch for part-0001.chk: expected {} bytes, got {} bytes",
                ONE_MIB,
                ONE_MIB - 7
            )
        );
        assert_eq!(snapshot_dir(&dest_bundle), dest_before);
        assert!(!dest.events().iter().any(RecordedOp::is_mutation));
    }
}

#[test]
fn three_chunks_stops_at_first_error_leaving_chunk2_untouched() {
    let temp = common::make_temp_dir();
    let total_len = TWO_MIB + 4096;
    let (_bytes, remote_bundle, dest_bundle, manifest) =
        setup_split_bundle(temp.path(), 620, total_len, ONE_MIB);
    assert_eq!(manifest.total_chunks, 3);

    std::fs::copy(
        remote_bundle.join("part-0000.chk"),
        dest_bundle.join("part-0000.chk"),
    )
    .unwrap();
    let chunk2_dest = dest_bundle.join("part-0002.chk");
    std::fs::copy(remote_bundle.join("part-0002.chk"), &chunk2_dest).unwrap();
    let chunk2_hash_before = blake3::hash(&read_bytes(&chunk2_dest)).to_hex().to_string();

    // Fail chunk 1 via wrong replacement bytes
    let corrupt_chunk1 = common::seeded_bytes(9620, ONE_MIB as usize);
    std::fs::write(remote_bundle.join("part-0001.chk"), &corrupt_chunk1).unwrap();

    let traces = Rc::new(RefCell::new(Vec::new()));
    let mut dest = RecordingDestination::new();
    let err = recover_with_io_unstable(
        &manifest,
        &dest_bundle,
        |idx| {
            let p = remote_bundle.join(format!("part-{idx:04}.chk"));
            let file = File::open(&p)?;
            let len = file.metadata()?.len();
            Ok((
                FetchReader::new(file, idx, Rc::clone(&traces), 16, None),
                len,
            ))
        },
        &mut dest,
    )
    .expect_err("chunk 1 failure must stop recovery");

    assert!(matches!(err, ChunkerError::HashMismatch { ref file, .. } if file == "part-0001.chk"));
    assert_eq!(traces.borrow().len(), 1);
    assert_eq!(traces.borrow()[0].chunk_index, 1);
    assert!(
        !dest.events().iter().any(|e| e.touches_chunk(2)),
        "chunk 2 must have zero inspection, open, fetch, or mutation events"
    );
    assert_eq!(
        blake3::hash(&read_bytes(&chunk2_dest)).to_hex().as_str(),
        chunk2_hash_before
    );
}

#[test]
fn short_and_surplus_streams_and_wrong_replacement_bytes_fail() {
    // 1) Short stream with expected reported length
    {
        let temp = common::make_temp_dir();
        let (_bytes, remote_bundle, dest_bundle, manifest) =
            setup_split_bundle(temp.path(), 621, TWO_MIB, ONE_MIB);
        std::fs::copy(
            remote_bundle.join("part-0000.chk"),
            dest_bundle.join("part-0000.chk"),
        )
        .unwrap();
        let dest_before = snapshot_dir(&dest_bundle);

        let short_bytes = common::seeded_bytes(6210, (ONE_MIB - 123) as usize);
        let traces = Rc::new(RefCell::new(Vec::new()));
        let mut dest = RecordingDestination::new();
        let err = recover_with_io_unstable(
            &manifest,
            &dest_bundle,
            |idx| {
                let cur = io::Cursor::new(short_bytes.clone());
                Ok((
                    FetchReader::new(cur, idx, Rc::clone(&traces), 16, None),
                    ONE_MIB,
                ))
            },
            &mut dest,
        )
        .unwrap_err();
        assert_eq!(
            err.to_string(),
            format!(
                "Chunk size mismatch for part-0001.chk: expected {} bytes, got {} bytes",
                ONE_MIB,
                ONE_MIB - 123
            )
        );
        assert_eq!(snapshot_dir(&dest_bundle), dest_before);
    }

    // 2) Surplus stream with expected reported length
    {
        let temp = common::make_temp_dir();
        let (_bytes, remote_bundle, dest_bundle, manifest) =
            setup_split_bundle(temp.path(), 622, TWO_MIB, ONE_MIB);
        std::fs::copy(
            remote_bundle.join("part-0000.chk"),
            dest_bundle.join("part-0000.chk"),
        )
        .unwrap();
        let dest_before = snapshot_dir(&dest_bundle);

        let mut surplus_bytes = read_bytes(&remote_bundle.join("part-0001.chk"));
        surplus_bytes.extend_from_slice(&[0xAB; 17]);
        let traces = Rc::new(RefCell::new(Vec::new()));
        let mut dest = RecordingDestination::new();
        let err = recover_with_io_unstable(
            &manifest,
            &dest_bundle,
            |idx| {
                let cur = io::Cursor::new(surplus_bytes.clone());
                Ok((
                    FetchReader::new(cur, idx, Rc::clone(&traces), 16, None),
                    ONE_MIB,
                ))
            },
            &mut dest,
        )
        .unwrap_err();
        assert_eq!(
            err.to_string(),
            format!(
                "Chunk size mismatch for part-0001.chk: expected {} bytes, got {} bytes",
                ONE_MIB,
                ONE_MIB + 17
            )
        );
        assert_eq!(traces.borrow()[0].read_counts.last(), Some(&17));
        assert_eq!(snapshot_dir(&dest_bundle), dest_before);
    }

    // 3) Same-size wrong replacement bytes
    {
        let temp = common::make_temp_dir();
        let (_bytes, remote_bundle, dest_bundle, manifest) =
            setup_split_bundle(temp.path(), 623, TWO_MIB, ONE_MIB);
        std::fs::copy(
            remote_bundle.join("part-0000.chk"),
            dest_bundle.join("part-0000.chk"),
        )
        .unwrap();
        let dest_before = snapshot_dir(&dest_bundle);

        let wrong_bytes = common::seeded_bytes(9623, ONE_MIB as usize);
        let wrong_hash = blake3::hash(&wrong_bytes).to_hex().to_string();
        let traces = Rc::new(RefCell::new(Vec::new()));
        let mut dest = RecordingDestination::new();
        let err = recover_with_io_unstable(
            &manifest,
            &dest_bundle,
            |idx| {
                let cur = io::Cursor::new(wrong_bytes.clone());
                Ok((
                    FetchReader::new(cur, idx, Rc::clone(&traces), 16, None),
                    ONE_MIB,
                ))
            },
            &mut dest,
        )
        .unwrap_err();
        assert_eq!(
            err.to_string(),
            format!(
                "Hash mismatch for part-0001.chk: expected {}, got {}",
                manifest.chunks[1].blake3, wrong_hash
            )
        );
        assert_eq!(snapshot_dir(&dest_bundle), dest_before);
    }
}

#[test]
fn interrupted_and_short_reads_succeed_with_byte_zero_and_copy_checks() {
    let temp = common::make_temp_dir();
    let (original_bytes, remote_bundle, dest_bundle, manifest) =
        setup_split_bundle(temp.path(), 624, TWO_MIB, ONE_MIB);
    std::fs::copy(
        remote_bundle.join("part-0000.chk"),
        dest_bundle.join("part-0000.chk"),
    )
    .unwrap();

    let chunk1_bytes = read_bytes(&remote_bundle.join("part-0001.chk"));
    let traces = Rc::new(RefCell::new(Vec::new()));
    let mut dest = RecordingDestination::new();

    struct InterruptedShortReader {
        inner: common::ShortReadReader,
        interrupts_left: usize,
    }
    impl Read for InterruptedShortReader {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if self.interrupts_left > 0 {
                self.interrupts_left -= 1;
                return Err(io::Error::new(ErrorKind::Interrupted, "try again"));
            }
            self.inner.read(buf)
        }
    }
    impl Seek for InterruptedShortReader {
        fn seek(&mut self, pos: io::SeekFrom) -> io::Result<u64> {
            self.inner.seek(pos)
        }
    }

    let summary = recover_with_io_unstable(
        &manifest,
        &dest_bundle,
        |idx| {
            let reader = InterruptedShortReader {
                inner: common::ShortReadReader::new(chunk1_bytes.clone(), 256 * 1024),
                interrupts_left: 2,
            };
            Ok((
                FetchReader::new(reader, idx, Rc::clone(&traces), 16, None),
                ONE_MIB,
            ))
        },
        &mut dest,
    )
    .expect("interrupted + short reads must succeed");

    assert_eq!(
        summary,
        RecoverySummary {
            reused_chunks: 1,
            replaced_chunks: 1,
        }
    );
    let tr = &traces.borrow()[0];
    assert_eq!(tr.first_read_offset, Some(0));
    assert_eq!(tr.read_counts.last(), Some(&0));
    let sum: usize = tr.read_counts.iter().sum();
    assert_eq!(sum as u64, ONE_MIB);
    assert_eq!(
        blake3::hash(&read_bytes(&dest_bundle.join("part-0001.chk")))
            .to_hex()
            .as_str(),
        manifest.chunks[1].blake3
    );

    let merged_path = temp.path().join("merged_short_reads.bin");
    merge_bundle(&dest_bundle, Some(&merged_path), false, None, |_| {}).unwrap();
    assert_eq!(read_bytes(&merged_path), original_bytes);
}

#[test]
fn failing_rename_cleans_temp_and_marker_and_temp_remove_failure_retains_marker() {
    // 1) Failing rename with pre-existing corrupt chunk 1: preserves old chunk 1, close before rename, temp removal before marker removal
    {
        let temp = common::make_temp_dir();
        let (_bytes, remote_bundle, dest_bundle, manifest) =
            setup_split_bundle(temp.path(), 625, TWO_MIB, ONE_MIB);
        std::fs::copy(
            remote_bundle.join("part-0000.chk"),
            dest_bundle.join("part-0000.chk"),
        )
        .unwrap();
        let old_corrupt = common::seeded_bytes(9625, ONE_MIB as usize);
        let chunk1_path = dest_bundle.join("part-0001.chk");
        std::fs::write(&chunk1_path, &old_corrupt).unwrap();

        let tmp1 = dest_bundle.join("part-0001.chk.tmp");
        let marker1 = dest_bundle.join(".chunker-recovery-part-0001.owner");

        let mut dest = RecordingDestination::new();
        dest.inject(
            FaultTarget::RenameFrom(tmp1.clone()),
            FaultAction::Fail(
                ErrorKind::PermissionDenied,
                "injected rename failure".into(),
            ),
        );

        let err = recover_with_io_unstable(
            &manifest,
            &dest_bundle,
            |idx| {
                let p = remote_bundle.join(format!("part-{idx:04}.chk"));
                let file = File::open(&p)?;
                let len = file.metadata()?.len();
                Ok((file, len))
            },
            &mut dest,
        )
        .unwrap_err();
        match &err {
            ChunkerError::Io(io_err) => assert_eq!(io_err.kind(), ErrorKind::PermissionDenied),
            other => panic!("expected Io(PermissionDenied), got {other:?}"),
        }
        assert_eq!(
            err.to_string(),
            "I/O error: Failed to rename temp for part-0001.chk: injected rename failure"
        );
        assert_eq!(read_bytes(&chunk1_path), old_corrupt);
        assert!(!tmp1.exists());
        assert!(!marker1.exists());

        let events = dest.events();
        let close_write_pos = events
            .iter()
            .rposition(|e| e == &RecordedOp::CloseWrite { path: tmp1.clone() })
            .unwrap();
        let rename_pos = events
            .iter()
            .position(|e| {
                e == &RecordedOp::Rename {
                    from: tmp1.clone(),
                    to: chunk1_path.clone(),
                }
            })
            .unwrap();
        let rm_tmp_pos = events
            .iter()
            .position(|e| e == &RecordedOp::RemoveFile { path: tmp1.clone() })
            .unwrap();
        let rm_marker_pos = events
            .iter()
            .position(|e| {
                e == &RecordedOp::RemoveFile {
                    path: marker1.clone(),
                }
            })
            .unwrap();
        assert!(close_write_pos < rename_pos);
        assert!(rename_pos < rm_tmp_pos && rm_tmp_pos < rm_marker_pos);
    }

    // 2) Failing rename + failing temp removal retains marker and preserves primary error
    {
        let temp = common::make_temp_dir();
        let (_bytes, remote_bundle, dest_bundle, manifest) =
            setup_split_bundle(temp.path(), 626, TWO_MIB, ONE_MIB);
        std::fs::copy(
            remote_bundle.join("part-0000.chk"),
            dest_bundle.join("part-0000.chk"),
        )
        .unwrap();
        let tmp1 = dest_bundle.join("part-0001.chk.tmp");
        let marker1 = dest_bundle.join(".chunker-recovery-part-0001.owner");

        let mut dest = RecordingDestination::new();
        dest.inject(
            FaultTarget::RenameFrom(tmp1.clone()),
            FaultAction::Fail(
                ErrorKind::PermissionDenied,
                "injected rename failure".into(),
            ),
        );
        dest.inject(
            FaultTarget::RemoveFile(tmp1.clone()),
            FaultAction::Fail(
                ErrorKind::PermissionDenied,
                "injected remove failure".into(),
            ),
        );

        let err = recover_with_io_unstable(
            &manifest,
            &dest_bundle,
            |idx| {
                let p = remote_bundle.join(format!("part-{idx:04}.chk"));
                let file = File::open(&p)?;
                let len = file.metadata()?.len();
                Ok((file, len))
            },
            &mut dest,
        )
        .unwrap_err();
        assert_eq!(
            err.to_string(),
            "I/O error: Failed to rename temp for part-0001.chk: injected rename failure"
        );
        assert!(tmp1.exists());
        assert!(marker1.exists());
        assert_eq!(read_bytes(&marker1), canonical_marker_bytes(1, &manifest));

        // Retry with real FS cleans up both marked artifacts and succeeds
        let mut real_dest = RealRecoveryDestination;
        let summary = recover_with_io_unstable(
            &manifest,
            &dest_bundle,
            |idx| {
                let p = remote_bundle.join(format!("part-{idx:04}.chk"));
                let file = File::open(&p)?;
                let len = file.metadata()?.len();
                Ok((file, len))
            },
            &mut real_dest,
        )
        .unwrap();
        assert_eq!(
            summary,
            RecoverySummary {
                reused_chunks: 1,
                replaced_chunks: 1,
            }
        );
        assert!(!tmp1.exists());
        assert!(!marker1.exists());
    }
}

#[test]
fn panic_unwind_temp_guard_cleanup_and_orphan_retry() {
    let temp = common::make_temp_dir();
    let (_bytes, remote_bundle, dest_bundle, manifest) =
        setup_split_bundle(temp.path(), 627, TWO_MIB, ONE_MIB);
    std::fs::copy(
        remote_bundle.join("part-0000.chk"),
        dest_bundle.join("part-0000.chk"),
    )
    .unwrap();

    let chunk0_path = dest_bundle.join("part-0000.chk");
    let manifest_path = dest_bundle.join("manifest.json");
    let chunk0_before = read_bytes(&chunk0_path);
    let manifest_before = read_bytes(&manifest_path);
    let tmp1 = dest_bundle.join("part-0001.chk.tmp");
    let marker1 = dest_bundle.join(".chunker-recovery-part-0001.owner");

    let traces = Rc::new(RefCell::new(Vec::new()));
    let mut dest = RecordingDestination::new();

    let panic_res = catch_unwind(AssertUnwindSafe(|| {
        let _ = recover_with_io_unstable(
            &manifest,
            &dest_bundle,
            |idx| {
                let p = remote_bundle.join(format!("part-{idx:04}.chk"));
                let file = File::open(&p)?;
                let len = file.metadata()?.len();
                Ok((
                    FetchReader::new(file, idx, Rc::clone(&traces), 16, Some(1)),
                    len,
                ))
            },
            &mut dest,
        );
    }));
    assert!(
        panic_res.is_err(),
        "FetchReader must panic during payload read"
    );

    let events_after_panic = dest.events();
    assert!(events_after_panic.contains(&RecordedOp::CreateNew { path: tmp1.clone() }));
    assert!(events_after_panic.contains(&RecordedOp::SyncAll {
        path: marker1.clone()
    }));
    assert!(events_after_panic.contains(&RecordedOp::CloseWrite {
        path: marker1.clone()
    }));
    assert!(
        !tmp1.exists(),
        "TmpFileGuard drop must remove temp on unwind"
    );
    assert!(marker1.exists(), "valid marker must remain after unwind");
    assert_eq!(read_bytes(&marker1), canonical_marker_bytes(1, &manifest));
    assert_eq!(read_bytes(&chunk0_path), chunk0_before);
    assert_eq!(read_bytes(&manifest_path), manifest_before);

    // Rerun recovery: orphan marker removed before replacement fetch, chunk 0 reused, no leftover artifacts
    traces.borrow_mut().clear();
    dest.clear_events();
    let fetch_marker_exists_at_fetch = Rc::new(RefCell::new(None));
    let marker_check_clone = Rc::clone(&fetch_marker_exists_at_fetch);
    let marker1_clone = marker1.clone();
    let summary = recover_with_io_unstable(
        &manifest,
        &dest_bundle,
        |idx| {
            *marker_check_clone.borrow_mut() = Some(marker1_clone.exists());
            let p = remote_bundle.join(format!("part-{idx:04}.chk"));
            let file = File::open(&p)?;
            let len = file.metadata()?.len();
            Ok((
                FetchReader::new(file, idx, Rc::clone(&traces), 16, None),
                len,
            ))
        },
        &mut dest,
    )
    .unwrap();
    assert_eq!(
        summary,
        RecoverySummary {
            reused_chunks: 1,
            replaced_chunks: 1,
        }
    );
    assert_eq!(*fetch_marker_exists_at_fetch.borrow(), Some(false));
    assert_eq!(traces.borrow().len(), 1);
    assert_eq!(traces.borrow()[0].chunk_index, 1);
    assert!(!marker1.exists());
    assert!(!tmp1.exists());
}

#[test]
fn real_recovery_destination_end_to_end() {
    let temp = common::make_temp_dir();
    let (original_bytes, remote_bundle, dest_bundle, manifest) =
        setup_split_bundle(temp.path(), 628, TWO_MIB, ONE_MIB);
    std::fs::copy(
        remote_bundle.join("part-0000.chk"),
        dest_bundle.join("part-0000.chk"),
    )
    .unwrap();
    let chunk1_bytes = read_bytes(&remote_bundle.join("part-0001.chk"));
    std::fs::write(
        dest_bundle.join("part-0001.chk.tmp"),
        &chunk1_bytes[..chunk1_bytes.len() / 2],
    )
    .unwrap();
    std::fs::write(
        dest_bundle.join(".chunker-recovery-part-0001.owner"),
        canonical_marker_bytes(1, &manifest),
    )
    .unwrap();

    let mut real_dest = RealRecoveryDestination;
    let summary = recover_with_io_unstable(
        &manifest,
        &dest_bundle,
        |idx| {
            let p = remote_bundle.join(format!("part-{idx:04}.chk"));
            let file = File::open(&p)?;
            let len = file.metadata()?.len();
            Ok((file, len))
        },
        &mut real_dest,
    )
    .unwrap();
    assert_eq!(
        summary,
        RecoverySummary {
            reused_chunks: 1,
            replaced_chunks: 1,
        }
    );
    verify_bundle(&dest_bundle, None, |_| {}).unwrap();
    let merged_path = temp.path().join("real_merged.bin");
    merge_bundle(&dest_bundle, Some(&merged_path), false, None, |_| {}).unwrap();
    assert_eq!(read_bytes(&merged_path), original_bytes);
}

#[test]
fn marker_survives_split_cleanup_and_ignored_by_verify_and_merge() {
    let temp = common::make_temp_dir();
    let (original_bytes, remote_bundle, dest_bundle, manifest) =
        setup_split_bundle(temp.path(), 629, TWO_MIB, ONE_MIB);
    std::fs::copy(
        remote_bundle.join("part-0000.chk"),
        dest_bundle.join("part-0000.chk"),
    )
    .unwrap();
    std::fs::copy(
        remote_bundle.join("part-0001.chk"),
        dest_bundle.join("part-0001.chk"),
    )
    .unwrap();
    let marker1 = dest_bundle.join(".chunker-recovery-part-0001.owner");
    let marker_bytes = canonical_marker_bytes(1, &manifest);
    std::fs::write(&marker1, &marker_bytes).unwrap();

    verify_bundle(&dest_bundle, None, |_| {}).unwrap();
    assert_eq!(read_bytes(&marker1), marker_bytes);

    let merged_path = temp.path().join("merged_with_extra_marker.bin");
    merge_bundle(&dest_bundle, Some(&merged_path), false, None, |_| {}).unwrap();
    assert_eq!(read_bytes(&merged_path), original_bytes);
    assert_eq!(read_bytes(&marker1), marker_bytes);

    clean_stale_tmp_files(&dest_bundle).unwrap();
    clean_orphan_chunks(&dest_bundle, 0).unwrap();
    assert_eq!(read_bytes(&marker1), marker_bytes);
}

#[test]
fn published_chunk_survives_marker_remove_failure_and_retry_reuses_it() {
    let temp = common::make_temp_dir();
    let (_bytes, remote_bundle, dest_bundle, manifest) =
        setup_split_bundle(temp.path(), 630, TWO_MIB, ONE_MIB);
    std::fs::copy(
        remote_bundle.join("part-0000.chk"),
        dest_bundle.join("part-0000.chk"),
    )
    .unwrap();

    let marker1 = dest_bundle.join(".chunker-recovery-part-0001.owner");
    let chunk1_path = dest_bundle.join("part-0001.chk");

    let mut dest = RecordingDestination::new();
    dest.inject(
        FaultTarget::RemoveFile(marker1.clone()),
        FaultAction::Fail(ErrorKind::PermissionDenied, "marker locked".into()),
    );

    let err = recover_with_io_unstable(
        &manifest,
        &dest_bundle,
        |idx| {
            let p = remote_bundle.join(format!("part-{idx:04}.chk"));
            let file = File::open(&p)?;
            let len = file.metadata()?.len();
            Ok((file, len))
        },
        &mut dest,
    )
    .unwrap_err();
    match &err {
        ChunkerError::Io(io_err) => assert_eq!(io_err.kind(), ErrorKind::PermissionDenied),
        other => panic!("expected Io(PermissionDenied), got {other:?}"),
    }
    let expected_msg = format!(
        "I/O error: Recovered part-0001.chk but could not remove recovery marker {}: marker locked",
        marker1.display()
    );
    assert_eq!(err.to_string(), expected_msg);
    assert_eq!(
        blake3::hash(&read_bytes(&chunk1_path)).to_hex().as_str(),
        manifest.chunks[1].blake3
    );
    assert!(marker1.exists());

    let traces = Rc::new(RefCell::new(Vec::new()));
    let mut clean_dest = RecordingDestination::new();
    let retry = recover_with_io_unstable(
        &manifest,
        &dest_bundle,
        |idx| {
            let p = remote_bundle.join(format!("part-{idx:04}.chk"));
            let file = File::open(&p)?;
            let len = file.metadata()?.len();
            Ok((
                FetchReader::new(file, idx, Rc::clone(&traces), 16, None),
                len,
            ))
        },
        &mut clean_dest,
    )
    .unwrap();
    assert_eq!(
        retry,
        RecoverySummary {
            reused_chunks: 2,
            replaced_chunks: 0,
        }
    );
    assert!(traces.borrow().is_empty());
    assert!(!marker1.exists());
}

#[test]
fn marker_create_conflict_preserves_marker_and_removes_owned_temp() {
    let temp = common::make_temp_dir();
    let (_bytes, remote_bundle, dest_bundle, manifest) =
        setup_split_bundle(temp.path(), 631, TWO_MIB, ONE_MIB);
    std::fs::copy(
        remote_bundle.join("part-0000.chk"),
        dest_bundle.join("part-0000.chk"),
    )
    .unwrap();

    let tmp1 = dest_bundle.join("part-0001.chk.tmp");
    let marker1 = dest_bundle.join(".chunker-recovery-part-0001.owner");
    let existing_marker_bytes = b"preexisting-marker".to_vec();

    let mut dest = RecordingDestination::new();
    dest.inject(
        FaultTarget::CreateNew(marker1.clone()),
        FaultAction::CreateBlockerBeforeCreateNew(existing_marker_bytes.clone()),
    );

    let err = recover_with_io_unstable(
        &manifest,
        &dest_bundle,
        |idx| {
            let p = remote_bundle.join(format!("part-{idx:04}.chk"));
            let file = File::open(&p)?;
            let len = file.metadata()?.len();
            Ok((file, len))
        },
        &mut dest,
    )
    .unwrap_err();
    match &err {
        ChunkerError::Io(io_err) => assert_eq!(io_err.kind(), ErrorKind::AlreadyExists),
        other => panic!("expected Io(AlreadyExists), got {other:?}"),
    }
    let expected = format!(
        "I/O error: Recovery marker already exists: {}",
        marker1.display()
    );
    assert_eq!(err.to_string(), expected);
    assert!(!tmp1.exists());
    assert_eq!(read_bytes(&marker1), existing_marker_bytes);
}

#[test]
fn marker_write_or_sync_failure_closes_handles_and_cleans_owned_artifacts() {
    for fail_on_sync in [false, true] {
        let temp = common::make_temp_dir();
        let (_bytes, remote_bundle, dest_bundle, manifest) =
            setup_split_bundle(temp.path(), 632 + u64::from(fail_on_sync), TWO_MIB, ONE_MIB);
        let chunk0_path = dest_bundle.join("part-0000.chk");
        std::fs::copy(remote_bundle.join("part-0000.chk"), &chunk0_path).unwrap();
        let chunk0_before = read_bytes(&chunk0_path);

        let chunk1_path = dest_bundle.join("part-0001.chk");
        let old_corrupt = common::seeded_bytes(9632 + u64::from(fail_on_sync), ONE_MIB as usize);
        std::fs::write(&chunk1_path, &old_corrupt).unwrap();

        let tmp1 = dest_bundle.join("part-0001.chk.tmp");
        let marker1 = dest_bundle.join(".chunker-recovery-part-0001.owner");

        let mut dest = RecordingDestination::new();
        let expected_msg = if fail_on_sync {
            dest.inject(
                FaultTarget::SyncAll(marker1.clone()),
                FaultAction::Fail(ErrorKind::Other, "marker sync error".into()),
            );
            "I/O error: Failed to sync marker for part-0001.chk: marker sync error"
        } else {
            dest.inject(
                FaultTarget::Write(marker1.clone()),
                FaultAction::Fail(ErrorKind::WriteZero, "marker write error".into()),
            );
            "I/O error: Failed to write marker for part-0001.chk: marker write error"
        };

        let err = recover_with_io_unstable(
            &manifest,
            &dest_bundle,
            |idx| {
                let p = remote_bundle.join(format!("part-{idx:04}.chk"));
                let file = File::open(&p)?;
                let len = file.metadata()?.len();
                Ok((file, len))
            },
            &mut dest,
        )
        .unwrap_err();

        match &err {
            ChunkerError::Io(io_err) => assert_eq!(
                io_err.kind(),
                if fail_on_sync {
                    ErrorKind::Other
                } else {
                    ErrorKind::WriteZero
                }
            ),
            other => panic!("expected Io error, got {other:?}"),
        }
        assert_eq!(err.to_string(), expected_msg);
        assert!(!tmp1.exists());
        assert!(!marker1.exists());
        assert_eq!(read_bytes(&chunk0_path), chunk0_before);
        assert_eq!(read_bytes(&chunk1_path), old_corrupt);

        let events = dest.events();
        assert!(
            !events
                .iter()
                .any(|e| matches!(e, RecordedOp::Write { path, .. } if path == &tmp1)),
            "no chunk payload writes may occur when marker write/sync fails"
        );
        let close_marker_pos = events
            .iter()
            .position(|e| {
                e == &RecordedOp::CloseWrite {
                    path: marker1.clone(),
                }
            })
            .unwrap();
        let close_tmp_pos = events
            .iter()
            .position(|e| e == &RecordedOp::CloseWrite { path: tmp1.clone() })
            .unwrap();
        let rm_tmp_pos = events
            .iter()
            .position(|e| e == &RecordedOp::RemoveFile { path: tmp1.clone() })
            .unwrap();
        let rm_marker_pos = events
            .iter()
            .position(|e| {
                e == &RecordedOp::RemoveFile {
                    path: marker1.clone(),
                }
            })
            .unwrap();
        assert!(close_marker_pos < rm_marker_pos);
        assert!(close_tmp_pos < rm_tmp_pos && rm_tmp_pos < rm_marker_pos);
    }
}

#[test]
fn replacement_read_and_probe_failures_report_chunk_and_cleanup() {
    struct FaultySourceReader {
        first_payload: Option<Vec<u8>>,
        err_kind: ErrorKind,
        err_msg: &'static str,
        calls: usize,
        max_calls: usize,
    }

    impl Read for FaultySourceReader {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.calls += 1;
            assert!(
                self.calls <= self.max_calls,
                "FaultySourceReader call limit exceeded"
            );
            if let Some(payload) = self.first_payload.take() {
                let n = payload.len().min(buf.len());
                buf[..n].copy_from_slice(&payload[..n]);
                return Ok(n);
            }
            Err(io::Error::new(self.err_kind, self.err_msg))
        }
    }

    for fail_on_probe in [false, true] {
        let temp = common::make_temp_dir();
        let (_bytes, remote_bundle, dest_bundle, manifest) = setup_split_bundle(
            temp.path(),
            639 + u64::from(fail_on_probe),
            TWO_MIB,
            ONE_MIB,
        );
        let chunk0_path = dest_bundle.join("part-0000.chk");
        std::fs::copy(remote_bundle.join("part-0000.chk"), &chunk0_path).unwrap();
        let chunk0_before = read_bytes(&chunk0_path);

        let chunk1_path = dest_bundle.join("part-0001.chk");
        let old_corrupt = common::seeded_bytes(9639 + u64::from(fail_on_probe), ONE_MIB as usize);
        std::fs::write(&chunk1_path, &old_corrupt).unwrap();

        let valid_chunk1 = read_bytes(&remote_bundle.join("part-0001.chk"));
        let tmp1 = dest_bundle.join("part-0001.chk.tmp");
        let marker1 = dest_bundle.join(".chunker-recovery-part-0001.owner");

        let (expected_kind, expected_msg) = if fail_on_probe {
            (
                ErrorKind::Other,
                "I/O error: Failed to probe replacement part-0001.chk: probe io failure",
            )
        } else {
            (
                ErrorKind::PermissionDenied,
                "I/O error: Failed to read replacement part-0001.chk: source read denied",
            )
        };

        let mut dest = RecordingDestination::new();
        let err = recover_with_io_unstable(
            &manifest,
            &dest_bundle,
            |_idx| {
                let reader = if fail_on_probe {
                    FaultySourceReader {
                        first_payload: Some(valid_chunk1.clone()),
                        err_kind: ErrorKind::Other,
                        err_msg: "probe io failure",
                        calls: 0,
                        max_calls: 4,
                    }
                } else {
                    FaultySourceReader {
                        first_payload: None,
                        err_kind: ErrorKind::PermissionDenied,
                        err_msg: "source read denied",
                        calls: 0,
                        max_calls: 4,
                    }
                };
                Ok((reader, ONE_MIB))
            },
            &mut dest,
        )
        .unwrap_err();

        match &err {
            ChunkerError::Io(io_err) => assert_eq!(io_err.kind(), expected_kind),
            other => panic!("expected ChunkerError::Io, got {other:?}"),
        }
        assert_eq!(err.to_string(), expected_msg);
        assert!(!tmp1.exists());
        assert!(!marker1.exists());
        assert_eq!(read_bytes(&chunk0_path), chunk0_before);
        assert_eq!(read_bytes(&chunk1_path), old_corrupt);

        let events = dest.events();
        let close_marker_pos = events
            .iter()
            .position(|e| {
                e == &RecordedOp::CloseWrite {
                    path: marker1.clone(),
                }
            })
            .unwrap();
        let close_tmp_pos = events
            .iter()
            .position(|e| e == &RecordedOp::CloseWrite { path: tmp1.clone() })
            .unwrap();
        let rm_tmp_pos = events
            .iter()
            .position(|e| e == &RecordedOp::RemoveFile { path: tmp1.clone() })
            .unwrap();
        let rm_marker_pos = events
            .iter()
            .position(|e| {
                e == &RecordedOp::RemoveFile {
                    path: marker1.clone(),
                }
            })
            .unwrap();
        assert!(close_marker_pos < close_tmp_pos);
        assert!(close_tmp_pos < rm_tmp_pos && rm_tmp_pos < rm_marker_pos);
    }
}

#[test]
fn replacement_write_and_sync_failures_report_chunk_and_cleanup() {
    for fail_on_sync in [false, true] {
        let temp = common::make_temp_dir();
        let (_bytes, remote_bundle, dest_bundle, manifest) =
            setup_split_bundle(temp.path(), 641 + u64::from(fail_on_sync), TWO_MIB, ONE_MIB);
        let chunk0_path = dest_bundle.join("part-0000.chk");
        std::fs::copy(remote_bundle.join("part-0000.chk"), &chunk0_path).unwrap();
        let chunk0_before = read_bytes(&chunk0_path);

        let chunk1_path = dest_bundle.join("part-0001.chk");
        let old_corrupt = common::seeded_bytes(9641 + u64::from(fail_on_sync), ONE_MIB as usize);
        std::fs::write(&chunk1_path, &old_corrupt).unwrap();

        let tmp1 = dest_bundle.join("part-0001.chk.tmp");
        let marker1 = dest_bundle.join(".chunker-recovery-part-0001.owner");

        let mut dest = RecordingDestination::new();
        let (expected_kind, expected_msg) = if fail_on_sync {
            dest.inject(
                FaultTarget::SyncAll(tmp1.clone()),
                FaultAction::Fail(ErrorKind::Other, "temp sync failure".into()),
            );
            (
                ErrorKind::Other,
                "I/O error: Failed to sync temp for part-0001.chk: temp sync failure",
            )
        } else {
            dest.inject(
                FaultTarget::Write(tmp1.clone()),
                FaultAction::Fail(ErrorKind::PermissionDenied, "temp write denied".into()),
            );
            (
                ErrorKind::PermissionDenied,
                "I/O error: Failed to write temp for part-0001.chk: temp write denied",
            )
        };

        let err = recover_with_io_unstable(
            &manifest,
            &dest_bundle,
            |idx| {
                let p = remote_bundle.join(format!("part-{idx:04}.chk"));
                let file = File::open(&p)?;
                let len = file.metadata()?.len();
                Ok((file, len))
            },
            &mut dest,
        )
        .unwrap_err();

        match &err {
            ChunkerError::Io(io_err) => assert_eq!(io_err.kind(), expected_kind),
            other => panic!("expected ChunkerError::Io, got {other:?}"),
        }
        assert_eq!(err.to_string(), expected_msg);
        assert!(!tmp1.exists());
        assert!(!marker1.exists());
        assert_eq!(read_bytes(&chunk0_path), chunk0_before);
        assert_eq!(read_bytes(&chunk1_path), old_corrupt);

        let events = dest.events();
        let close_marker_pos = events
            .iter()
            .position(|e| {
                e == &RecordedOp::CloseWrite {
                    path: marker1.clone(),
                }
            })
            .unwrap();
        let close_tmp_pos = events
            .iter()
            .position(|e| e == &RecordedOp::CloseWrite { path: tmp1.clone() })
            .unwrap();
        let rm_tmp_pos = events
            .iter()
            .position(|e| e == &RecordedOp::RemoveFile { path: tmp1.clone() })
            .unwrap();
        let rm_marker_pos = events
            .iter()
            .position(|e| {
                e == &RecordedOp::RemoveFile {
                    path: marker1.clone(),
                }
            })
            .unwrap();
        assert!(close_marker_pos < close_tmp_pos);
        assert!(close_tmp_pos < rm_tmp_pos && rm_tmp_pos < rm_marker_pos);
    }
}

#[test]
fn non_regular_chunk_temp_or_marker_is_refused_and_preserved() {
    const TEST_NAME: &str = "non_regular_chunk_temp_or_marker_is_refused_and_preserved";

    // 1) Directories at final, temp, and marker paths
    for kind in ["final", "tmp", "marker"] {
        let temp = common::make_temp_dir();
        let (_bytes, remote_bundle, dest_bundle, manifest) =
            setup_split_bundle(temp.path(), 635, TWO_MIB, ONE_MIB);
        std::fs::copy(
            remote_bundle.join("part-0000.chk"),
            dest_bundle.join("part-0000.chk"),
        )
        .unwrap();

        let target = match kind {
            "final" => dest_bundle.join("part-0001.chk"),
            "tmp" => dest_bundle.join("part-0001.chk.tmp"),
            "marker" => dest_bundle.join(".chunker-recovery-part-0001.owner"),
            _ => unreachable!(),
        };
        std::fs::create_dir_all(&target).unwrap();
        std::fs::write(target.join("keep.txt"), b"preserve-me").unwrap();

        let traces = Rc::new(RefCell::new(Vec::new()));
        let mut dest = RecordingDestination::new();
        let err = recover_with_io_unstable(
            &manifest,
            &dest_bundle,
            |idx| {
                let p = remote_bundle.join(format!("part-{idx:04}.chk"));
                let file = File::open(&p)?;
                let len = file.metadata()?.len();
                Ok((
                    FetchReader::new(file, idx, Rc::clone(&traces), 16, None),
                    len,
                ))
            },
            &mut dest,
        )
        .unwrap_err();

        match &err {
            ChunkerError::Io(io_err) => assert_eq!(io_err.kind(), ErrorKind::InvalidData),
            other => panic!("expected Io(InvalidData), got {other:?}"),
        }
        let expected = if kind == "marker" {
            format!(
                "I/O error: Invalid recovery marker at {}: expected a regular file",
                target.display()
            )
        } else {
            format!(
                "I/O error: Invalid recovery entry at {}: expected a regular file",
                target.display()
            )
        };
        assert_eq!(err.to_string(), expected);
        assert!(traces.borrow().is_empty());
        assert!(!dest.events().iter().any(RecordedOp::is_mutation));
        assert!(target.is_dir());
        assert_eq!(read_bytes(&target.join("keep.txt")), b"preserve-me");
    }

    // 2) Symlinks at final, temp, and marker paths (capability probe gated)
    let probe_dir = common::make_temp_dir();
    if !probe_symlink_capability(probe_dir.path(), TEST_NAME) {
        return;
    }

    for kind in ["final", "tmp", "marker"] {
        let temp = common::make_temp_dir();
        let (_bytes, remote_bundle, dest_bundle, manifest) =
            setup_split_bundle(temp.path(), 636, TWO_MIB, ONE_MIB);
        std::fs::copy(
            remote_bundle.join("part-0000.chk"),
            dest_bundle.join("part-0000.chk"),
        )
        .unwrap();

        let outside_target = temp.path().join("outside_target.bin");
        std::fs::write(&outside_target, b"outside-secret").unwrap();
        let link_path = match kind {
            "final" => dest_bundle.join("part-0001.chk"),
            "tmp" => dest_bundle.join("part-0001.chk.tmp"),
            "marker" => dest_bundle.join(".chunker-recovery-part-0001.owner"),
            _ => unreachable!(),
        };
        create_file_symlink(&outside_target, &link_path)
            .expect("file symlink creation must succeed after probe");

        let traces = Rc::new(RefCell::new(Vec::new()));
        let mut dest = RecordingDestination::new();
        let err = recover_with_io_unstable(
            &manifest,
            &dest_bundle,
            |idx| {
                let p = remote_bundle.join(format!("part-{idx:04}.chk"));
                let file = File::open(&p)?;
                let len = file.metadata()?.len();
                Ok((
                    FetchReader::new(file, idx, Rc::clone(&traces), 16, None),
                    len,
                ))
            },
            &mut dest,
        )
        .unwrap_err();

        let expected = if kind == "marker" {
            format!(
                "I/O error: Invalid recovery marker at {}: expected a regular file",
                link_path.display()
            )
        } else {
            format!(
                "I/O error: Invalid recovery entry at {}: expected a regular file",
                link_path.display()
            )
        };
        assert_eq!(err.to_string(), expected);
        assert!(traces.borrow().is_empty());
        assert!(!dest.events().iter().any(RecordedOp::is_mutation));
        assert!(
            std::fs::symlink_metadata(&link_path)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(read_bytes(&outside_target), b"outside-secret");
    }
    write_stderr_marker(&format!("{TEST_NAME}: completed"));
}

#[test]
fn failed_fetch_does_not_restore_discarded_partial_or_retry() {
    let temp = common::make_temp_dir();
    let (_bytes, remote_bundle, dest_bundle, manifest) =
        setup_split_bundle(temp.path(), 637, TWO_MIB, ONE_MIB);
    std::fs::copy(
        remote_bundle.join("part-0000.chk"),
        dest_bundle.join("part-0000.chk"),
    )
    .unwrap();
    let tmp1 = dest_bundle.join("part-0001.chk.tmp");
    let marker1 = dest_bundle.join(".chunker-recovery-part-0001.owner");
    std::fs::write(&tmp1, b"discarded-half").unwrap();
    std::fs::write(&marker1, canonical_marker_bytes(1, &manifest)).unwrap();
    std::fs::remove_file(remote_bundle.join("part-0001.chk")).unwrap();

    let mut fetch_calls = 0usize;
    let mut dest = RecordingDestination::new();
    let err = recover_with_io_unstable(
        &manifest,
        &dest_bundle,
        |idx| {
            fetch_calls += 1;
            let p = remote_bundle.join(format!("part-{idx:04}.chk"));
            let file = File::open(&p)?;
            let len = file.metadata()?.len();
            Ok((file, len))
        },
        &mut dest,
    )
    .unwrap_err();

    match &err {
        ChunkerError::Io(io_err) => assert_eq!(io_err.kind(), ErrorKind::NotFound),
        other => panic!("expected Io(NotFound), got {other:?}"),
    }
    assert_eq!(fetch_calls, 1);
    assert!(!tmp1.exists());
    assert!(!marker1.exists());
}

#[test]
fn alternate_case_temp_respects_filesystem_lookup() {
    const TEST_NAME: &str = "alternate_case_temp_respects_filesystem_lookup";
    let temp = common::make_temp_dir();
    let (_bytes, remote_bundle, dest_bundle, manifest) =
        setup_split_bundle(temp.path(), 638, TWO_MIB, ONE_MIB);
    std::fs::copy(
        remote_bundle.join("part-0000.chk"),
        dest_bundle.join("part-0000.chk"),
    )
    .unwrap();

    let probe_lower = dest_bundle.join("case_probe_recovery.tmp");
    std::fs::write(&probe_lower, b"p").unwrap();
    let probe_upper = dest_bundle.join("CASE_PROBE_RECOVERY.TMP");
    let case_insensitive = match std::fs::symlink_metadata(&probe_upper) {
        Ok(_) => true,
        Err(e) if e.kind() == ErrorKind::NotFound => false,
        Err(e) => panic!("{TEST_NAME}: unexpected probe error: {e}"),
    };
    std::fs::remove_file(&probe_lower).unwrap();

    let alt_tmp = dest_bundle.join("PART-0001.CHK.tmp");
    let alt_bytes = b"alternate-case-bytes";
    std::fs::write(&alt_tmp, alt_bytes).unwrap();

    let traces = Rc::new(RefCell::new(Vec::new()));
    let mut dest = RecordingDestination::new();
    let res = recover_with_io_unstable(
        &manifest,
        &dest_bundle,
        |idx| {
            let p = remote_bundle.join(format!("part-{idx:04}.chk"));
            let file = File::open(&p)?;
            let len = file.metadata()?.len();
            Ok((
                FetchReader::new(file, idx, Rc::clone(&traces), 16, None),
                len,
            ))
        },
        &mut dest,
    );

    if case_insensitive {
        let err = res.expect_err("case-insensitive alias temp must be refused");
        match &err {
            ChunkerError::Io(io_err) => assert_eq!(io_err.kind(), ErrorKind::AlreadyExists),
            other => panic!("expected Io(AlreadyExists), got {other:?}"),
        }
        assert!(traces.borrow().is_empty());
        assert!(!dest.events().iter().any(RecordedOp::is_mutation));
        assert_eq!(read_bytes(&alt_tmp), alt_bytes);
        write_stderr_marker(&format!("{TEST_NAME}: branch=case-insensitive (completed)"));
    } else {
        let summary = res.expect("distinct case entry must not block canonical recovery");
        assert_eq!(
            summary,
            RecoverySummary {
                reused_chunks: 1,
                replaced_chunks: 1,
            }
        );
        assert_eq!(traces.borrow().len(), 1);
        assert_eq!(read_bytes(&alt_tmp), alt_bytes);
        write_stderr_marker(&format!("{TEST_NAME}: branch=case-sensitive (completed)"));
    }
}

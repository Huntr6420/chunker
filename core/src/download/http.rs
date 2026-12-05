use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::fs::File;
use std::io::{self, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use super::download_with_source;
use crate::error::ChunkerError;
use crate::manifest::{
    ChunkInfo, MAX_MANIFEST_BYTES, Manifest, OriginalFileInfo, canonical_chunk_filename,
};
use crate::merge::merge_bundle;
use crate::recovery::{
    RealRecoveryDestination, RecoveryDestination, RecoveryReadHandle, RecoverySummary,
    RecoveryWriteHandle,
};
use crate::verify::verify_bundle;

#[derive(Debug, Clone)]
struct BodyReadRecord {
    route: String,
    calls: usize,
    bytes_read: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ObservedResponseHeaders {
    route: String,
    status: u16,
    content_length_values: Vec<String>,
    transfer_encoding_values: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RejectedRequestHead {
    bytes_consumed: usize,
    reason: String,
}

#[derive(Debug, Default)]
struct HttpAdapterTrace {
    reads: Vec<BodyReadRecord>,
    responses: Vec<ObservedResponseHeaders>,
}

#[allow(dead_code)]
struct CountingBodyReader<R> {
    inner: R,
    route: String,
    calls: usize,
    bytes_read: u64,
    max_calls: usize,
    record_idx: usize,
    trace: Rc<RefCell<HttpAdapterTrace>>,
}

impl<R> CountingBodyReader<R> {
    #[allow(dead_code)]
    fn new(
        inner: R,
        route: String,
        max_calls: usize,
        trace: Rc<RefCell<HttpAdapterTrace>>,
    ) -> Self {
        let record_idx = {
            let mut guard = trace.borrow_mut();
            let idx = guard.reads.len();
            guard.reads.push(BodyReadRecord {
                route: route.clone(),
                calls: 0,
                bytes_read: 0,
            });
            idx
        };
        Self {
            inner,
            route,
            calls: 0,
            bytes_read: 0,
            max_calls,
            record_idx,
            trace,
        }
    }
}

impl<R: Read> Read for CountingBodyReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        assert!(
            self.calls < self.max_calls,
            "CountingBodyReader('{}') exceeded max_calls ({})",
            self.route,
            self.max_calls
        );
        self.calls += 1;
        let res = self.inner.read(buf);
        let mut guard = self.trace.borrow_mut();
        guard.reads[self.record_idx].calls = self.calls;
        if let Ok(n) = res {
            self.bytes_read += n as u64;
            guard.reads[self.record_idx].bytes_read = self.bytes_read;
        }
        res
    }
}

fn build_http_agent() -> ureq::Agent {
    let config = ureq::config::Config::builder()
        .proxy(None)
        .max_redirects(0)
        .max_idle_connections(0)
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(30)))
        .build();
    ureq::Agent::new_with_config(config)
}

fn trim_http_ows(bytes: &[u8]) -> &[u8] {
    let is_ows = |b: &u8| matches!(*b, b' ' | b'\t');
    let start = bytes.iter().position(|b| !is_ows(b)).unwrap_or(bytes.len());
    let end = bytes
        .iter()
        .rposition(|b| !is_ows(b))
        .map_or(start, |i| i + 1);
    &bytes[start..end]
}

fn format_header_bytes(bytes: &[u8]) -> String {
    if bytes.is_empty() {
        return "<empty>".to_string();
    }
    let mut out = String::with_capacity(bytes.len());
    for &b in bytes {
        if b.is_ascii() {
            out.push(b as char);
        } else {
            for esc in std::ascii::escape_default(b) {
                out.push(esc as char);
            }
        }
    }
    out
}

fn validate_content_encoding_headers(
    route: &str,
    headers: &ureq::http::HeaderMap,
) -> io::Result<()> {
    for val in headers.get_all("content-encoding") {
        for raw_token in val.as_bytes().split(|&b| b == b',') {
            let token = trim_http_ows(raw_token);
            if !token.eq_ignore_ascii_case(b"identity") {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "Unsupported Content-Encoding for {route}: {}",
                        format_header_bytes(token)
                    ),
                ));
            }
        }
    }
    Ok(())
}

fn validate_framing_headers(route: &str, headers: &ureq::http::HeaderMap) -> io::Result<()> {
    let cl_headers: Vec<_> = headers.get_all("content-length").iter().collect();
    if cl_headers.len() > 1 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("Multiple Content-Length values for {route}"),
        ));
    }
    if let Some(cl_val) = cl_headers.first() {
        if cl_val.as_bytes().contains(&b',') {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("Multiple Content-Length values for {route}"),
            ));
        }
    }

    if !cl_headers.is_empty() && headers.get_all("transfer-encoding").iter().next().is_some() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("Conflicting Content-Length and Transfer-Encoding for {route}"),
        ));
    }
    Ok(())
}

fn validate_response_headers(
    route: &str,
    status: u16,
    headers: &ureq::http::HeaderMap,
    trace: Option<&Rc<RefCell<HttpAdapterTrace>>>,
) -> io::Result<()> {
    if status == 404 {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("HTTP 404 for {route}"),
        ));
    }
    if status != 200 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("HTTP {status} for {route}"),
        ));
    }

    validate_content_encoding_headers(route, headers)?;

    if let Some(trace) = trace {
        let content_length_values: Vec<String> = headers
            .get_all("content-length")
            .iter()
            .map(|v| format_header_bytes(v.as_bytes()))
            .collect();
        let transfer_encoding_values: Vec<String> = headers
            .get_all("transfer-encoding")
            .iter()
            .map(|v| format_header_bytes(v.as_bytes()))
            .collect();
        trace.borrow_mut().responses.push(ObservedResponseHeaders {
            route: route.to_string(),
            status,
            content_length_values,
            transfer_encoding_values,
        });
    }

    validate_framing_headers(route, headers)
}

fn open_http_route(
    agent: &ureq::Agent,
    base_url: &str,
    route: &str,
    trace: &Rc<RefCell<HttpAdapterTrace>>,
) -> io::Result<(ureq::BodyReader<'static>, Option<u64>)> {
    let url = format!("{base_url}{route}");
    let response = agent.get(&url).call().map_err(ureq::Error::into_io)?;

    let status = response.status().as_u16();
    validate_response_headers(route, status, response.headers(), Some(trace))?;

    let content_length = response.body().content_length();
    let reader = response.into_body().into_reader();
    Ok((reader, content_length))
}

fn download_from_http<D, F>(
    base_url: &str,
    scratch_dir: &Path,
    destination: &mut D,
    manifest_max_reads: usize,
    chunk_max_reads: F,
    trace: &Rc<RefCell<HttpAdapterTrace>>,
) -> Result<RecoverySummary, ChunkerError>
where
    D: RecoveryDestination,
    F: Fn(usize) -> usize,
{
    let agent = build_http_agent();
    let open_manifest =
        || -> io::Result<(CountingBodyReader<ureq::BodyReader<'static>>, Option<u64>)> {
            let route = "/manifest.json".to_string();
            let (reader, reported_len) = open_http_route(&agent, base_url, &route, trace)?;
            Ok((
                CountingBodyReader::new(reader, route, manifest_max_reads, Rc::clone(trace)),
                reported_len,
            ))
        };
    let fetch_chunk =
        |idx: usize| -> io::Result<(CountingBodyReader<ureq::BodyReader<'static>>, u64)> {
            let route = format!("/{}", canonical_chunk_filename(idx));
            let (reader, content_length) = open_http_route(&agent, base_url, &route, trace)?;
            let reported_len = content_length.ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidData, "Missing Content-Length")
            })?;
            Ok((
                CountingBodyReader::new(reader, route, chunk_max_reads(idx), Rc::clone(trace)),
                reported_len,
            ))
        };

    download_with_source(scratch_dir, open_manifest, fetch_chunk, destination)
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RecordedRequest {
    method: String,
    path: String,
    headers: Vec<(String, String)>,
}

impl RecordedRequest {
    fn has_header(&self, name: &str) -> bool {
        self.headers
            .iter()
            .any(|(k, _)| k.eq_ignore_ascii_case(name))
    }
}

#[derive(Clone)]
enum ResponseBody {
    Bytes(Vec<u8>),
    PrefixThenEarlyClose(Vec<u8>),
    ManifestWithPadding { prefix: Vec<u8>, total_len: u64 },
}

#[derive(Clone)]
struct ScriptedResponse {
    status: u16,
    reason: &'static str,
    headers: Vec<(&'static str, String)>,
    content_length: Option<u64>,
    body: ResponseBody,
    tolerate_early_close: bool,
}

impl ScriptedResponse {
    fn ok_bytes(body: Vec<u8>) -> Self {
        let len = body.len() as u64;
        Self {
            status: 200,
            reason: "OK",
            headers: Vec::new(),
            content_length: Some(len),
            body: ResponseBody::Bytes(body),
            tolerate_early_close: false,
        }
    }

    fn ok_close_delimited(body: Vec<u8>) -> Self {
        Self {
            status: 200,
            reason: "OK",
            headers: Vec::new(),
            content_length: None,
            body: ResponseBody::Bytes(body),
            tolerate_early_close: false,
        }
    }

    fn status_only(status: u16, reason: &'static str) -> Self {
        Self {
            status,
            reason,
            headers: Vec::new(),
            content_length: Some(0),
            body: ResponseBody::Bytes(Vec::new()),
            tolerate_early_close: false,
        }
    }
}

struct TestHttpServer {
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    exited: Arc<AtomicBool>,
    requests: Arc<Mutex<Vec<RecordedRequest>>>,
    rejected_heads: Arc<Mutex<Vec<RejectedRequestHead>>>,
    handle: Option<JoinHandle<()>>,
}

impl TestHttpServer {
    fn start(script: HashMap<(String, usize), ScriptedResponse>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind 127.0.0.1:0");
        let addr = listener.local_addr().expect("local_addr");
        listener
            .set_nonblocking(true)
            .expect("set listener nonblocking");
        let stop = Arc::new(AtomicBool::new(false));
        let exited = Arc::new(AtomicBool::new(false));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let rejected_heads = Arc::new(Mutex::new(Vec::new()));

        let stop_srv = Arc::clone(&stop);
        let exited_srv = Arc::clone(&exited);
        let reqs_srv = Arc::clone(&requests);
        let rej_srv = Arc::clone(&rejected_heads);
        let handle = thread::spawn(move || {
            struct ThreadExitGuard(Arc<AtomicBool>);
            impl Drop for ThreadExitGuard {
                fn drop(&mut self) {
                    self.0.store(true, Ordering::Release);
                }
            }
            let _exit_guard = ThreadExitGuard(exited_srv);

            let mut counts: HashMap<String, usize> = HashMap::new();
            loop {
                if stop_srv.load(Ordering::Acquire) {
                    break;
                }
                let mut stream = match listener.accept() {
                    Ok((s, _)) => s,
                    Err(ref e) if e.kind() == io::ErrorKind::WouldBlock => {
                        thread::park_timeout(Duration::from_millis(5));
                        continue;
                    }
                    Err(e) => panic!("listener accept failed: {e}"),
                };

                stream
                    .set_nonblocking(false)
                    .expect("set accepted socket blocking");
                stream
                    .set_read_timeout(Some(Duration::from_secs(30)))
                    .expect("set socket read timeout");
                stream
                    .set_write_timeout(Some(Duration::from_secs(30)))
                    .expect("set socket write timeout");

                match read_request_head(&mut stream, Duration::from_secs(30)) {
                    Ok(Some(req)) => {
                        let occurrence = {
                            let entry = counts.entry(req.path.clone()).or_insert(0);
                            let current = *entry;
                            *entry += 1;
                            current
                        };
                        let lookup_path = req.path.clone();
                        reqs_srv.lock().unwrap().push(req);

                        let resp = script
                            .get(&(lookup_path, occurrence))
                            .cloned()
                            .unwrap_or_else(|| ScriptedResponse::status_only(404, "Not Found"));

                        send_scripted_response(&mut stream, &resp);
                    }
                    Ok(None) => {
                        let _ = stream.shutdown(Shutdown::Both);
                    }
                    Err(head_err) => {
                        rej_srv.lock().unwrap().push(RejectedRequestHead {
                            bytes_consumed: head_err.bytes_consumed,
                            reason: head_err.reason,
                        });
                        let _ = stream.shutdown(Shutdown::Both);
                    }
                }
            }
        });

        Self {
            addr,
            stop,
            exited,
            requests,
            rejected_heads,
            handle: Some(handle),
        }
    }

    fn base_url(&self) -> String {
        format!("http://{}", self.addr)
    }

    fn requests(&self) -> Vec<RecordedRequest> {
        self.requests.lock().unwrap().clone()
    }

    fn rejected_heads(&self) -> Vec<RejectedRequestHead> {
        self.rejected_heads.lock().unwrap().clone()
    }

    fn exited_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.exited)
    }
}

impl Drop for TestHttpServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(handle) = self.handle.take() {
            handle.thread().unpark();
            let res = handle.join();
            if !std::thread::panicking() {
                res.expect("HTTP test server thread panicked");
            }
        }
    }
}

struct HeadReadError {
    bytes_consumed: usize,
    reason: String,
}

fn find_head_end(buf: &[u8]) -> Option<usize> {
    if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
        return Some(pos + 4);
    }
    if let Some(pos) = buf.windows(2).position(|w| w == b"\n\n") {
        return Some(pos + 2);
    }
    None
}

fn read_request_head(
    stream: &mut TcpStream,
    head_timeout: Duration,
) -> Result<Option<RecordedRequest>, HeadReadError> {
    const MAX_HEAD_BYTES: usize = 16 * 1024;
    let deadline = std::time::Instant::now() + head_timeout;
    let mut buf = Vec::with_capacity(1024);
    let mut tmp = [0u8; 4096];

    let head_end = loop {
        if let Some(end) = find_head_end(&buf) {
            break end;
        }
        if buf.len() >= MAX_HEAD_BYTES {
            return Err(HeadReadError {
                bytes_consumed: buf.len(),
                reason: "HTTP request head exceeded bound".to_string(),
            });
        }

        let Some(remaining_time) = deadline.checked_duration_since(std::time::Instant::now())
        else {
            return Err(HeadReadError {
                bytes_consumed: buf.len(),
                reason: "HTTP request head timed out".to_string(),
            });
        };
        stream
            .set_read_timeout(Some(remaining_time))
            .map_err(|e| HeadReadError {
                bytes_consumed: buf.len(),
                reason: format!("failed setting head read timeout: {e}"),
            })?;

        let to_read = (MAX_HEAD_BYTES - buf.len()).min(tmp.len());
        let n = match stream.read(&mut tmp[..to_read]) {
            Ok(n) => n,
            Err(ref e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => {
                return Err(HeadReadError {
                    bytes_consumed: buf.len(),
                    reason: format!("failed reading HTTP request head: {e}"),
                });
            }
        };
        if n == 0 {
            if buf.is_empty() {
                return Ok(None);
            }
            return Err(HeadReadError {
                bytes_consumed: buf.len(),
                reason: "truncated HTTP request head".to_string(),
            });
        }
        buf.extend_from_slice(&tmp[..n]);
    };

    let head_str = std::str::from_utf8(&buf[..head_end]).map_err(|_| HeadReadError {
        bytes_consumed: buf.len(),
        reason: "non-UTF-8 HTTP request head".to_string(),
    })?;
    let mut lines = head_str
        .split('\n')
        .map(|l| l.trim_end_matches('\r'))
        .filter(|l| !l.is_empty());

    let request_line = lines.next().ok_or_else(|| HeadReadError {
        bytes_consumed: buf.len(),
        reason: "missing HTTP request line".to_string(),
    })?;
    let mut parts = request_line.split_whitespace();
    let method = parts
        .next()
        .ok_or_else(|| HeadReadError {
            bytes_consumed: buf.len(),
            reason: "missing HTTP method".to_string(),
        })?
        .to_string();
    let path = parts
        .next()
        .ok_or_else(|| HeadReadError {
            bytes_consumed: buf.len(),
            reason: "missing HTTP path".to_string(),
        })?
        .to_string();

    let mut headers = Vec::new();
    for raw in lines {
        if let Some((name, value)) = raw.split_once(':') {
            headers.push((name.trim().to_string(), value.trim().to_string()));
        }
    }

    Ok(Some(RecordedRequest {
        method,
        path,
        headers,
    }))
}

fn write_tolerating_client_abort(
    stream: &mut TcpStream,
    buf: &[u8],
    tolerate: bool,
) -> io::Result<bool> {
    match stream.write_all(buf) {
        Ok(()) => Ok(true),
        Err(e)
            if tolerate
                && matches!(
                    e.kind(),
                    io::ErrorKind::BrokenPipe
                        | io::ErrorKind::ConnectionReset
                        | io::ErrorKind::ConnectionAborted
                ) =>
        {
            Ok(false)
        }
        Err(e) => Err(e),
    }
}

fn send_scripted_response(stream: &mut TcpStream, resp: &ScriptedResponse) {
    let mut head = format!(
        "HTTP/1.1 {} {}\r\nConnection: close\r\n",
        resp.status, resp.reason
    );
    for (name, val) in &resp.headers {
        head.push_str(&format!("{name}: {val}\r\n"));
    }
    if let Some(len) = resp.content_length {
        head.push_str(&format!("Content-Length: {len}\r\n"));
    }
    head.push_str("\r\n");

    let keep_going =
        write_tolerating_client_abort(stream, head.as_bytes(), resp.tolerate_early_close)
            .expect("server write response head");

    if keep_going {
        match &resp.body {
            ResponseBody::Bytes(bytes) | ResponseBody::PrefixThenEarlyClose(bytes) => {
                let _ = write_tolerating_client_abort(stream, bytes, resp.tolerate_early_close)
                    .expect("server write response body");
            }
            ResponseBody::ManifestWithPadding { prefix, total_len } => {
                let mut sent = 0u64;
                let prefix_len = prefix.len() as u64;
                let to_send_prefix = prefix_len.min(*total_len) as usize;
                let cont = write_tolerating_client_abort(
                    stream,
                    &prefix[..to_send_prefix],
                    resp.tolerate_early_close,
                )
                .expect("server write padded prefix");
                sent += to_send_prefix as u64;
                if cont {
                    let spaces = [b' '; 8192];
                    while sent < *total_len {
                        let step = usize::try_from(*total_len - sent)
                            .unwrap_or(spaces.len())
                            .min(spaces.len());
                        let ok = write_tolerating_client_abort(
                            stream,
                            &spaces[..step],
                            resp.tolerate_early_close,
                        )
                        .expect("server write padded whitespace");
                        if !ok {
                            break;
                        }
                        sent += step as u64;
                    }
                }
            }
        }
    }

    let _ = stream.flush();
    let _ = stream.shutdown(Shutdown::Write);
}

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
    let step = usize::try_from(chunk_size).unwrap();
    let mut chunks = Vec::new();
    let mut chunk_payloads = Vec::new();
    for (index, slice) in payload.chunks(step).enumerate() {
        chunks.push(ChunkInfo {
            index,
            file_name: canonical_chunk_filename(index),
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

#[derive(Debug, Clone, PartialEq, Eq)]
enum DestOp {
    CreateNew(PathBuf),
    Write { path: PathBuf, len: usize },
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
        self.inner.flush()
    }
}

impl RecoveryWriteHandle for RecordingWriteHandle {
    fn sync_all(&mut self) -> io::Result<()> {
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
}

impl RecoveryDestination for RecordingDestination {
    type ReadHandle = RecordingReadHandle;
    type WriteHandle = RecordingWriteHandle;

    fn symlink_metadata(&mut self, path: &Path) -> io::Result<std::fs::Metadata> {
        self.inner.symlink_metadata(path)
    }

    fn open_read(&mut self, path: &Path) -> io::Result<Self::ReadHandle> {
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

fn total_body_read_calls(trace: &HttpAdapterTrace) -> usize {
    trace.reads.iter().map(|r| r.calls).sum()
}

#[test]
fn one_call_close_delimited_manifest_and_chunks_succeed() {
    let temp = tempfile::tempdir().unwrap();
    let scratch = temp.path().join("one_call_ok");
    std::fs::create_dir_all(&scratch).unwrap();

    let payload = seeded_bytes(0xAA01, 250);
    let (manifest, chunk_payloads) = build_manifest_from_payload("onecall.bin", &payload, 100);
    let manifest_bytes = serde_json::to_vec_pretty(&manifest).unwrap();

    let mut script = HashMap::new();
    let mut manifest_resp = ScriptedResponse::ok_close_delimited(manifest_bytes);
    manifest_resp
        .headers
        .push(("Content-Encoding", "IdEnTiTy".to_string()));
    script.insert(("/manifest.json".to_string(), 0), manifest_resp);
    for (idx, chunk) in chunk_payloads.iter().enumerate() {
        script.insert(
            (format!("/{}", canonical_chunk_filename(idx)), 0),
            ScriptedResponse::ok_bytes(chunk.clone()),
        );
    }

    let server = TestHttpServer::start(script);
    let read_log = Rc::new(RefCell::new(HttpAdapterTrace::default()));
    let mut dest = RealRecoveryDestination;
    let summary = download_from_http(
        &server.base_url(),
        &scratch,
        &mut dest,
        64,
        |_| 64,
        &read_log,
    )
    .expect("one-call close-delimited manifest download must succeed");

    assert_eq!(
        summary,
        RecoverySummary {
            reused_chunks: 0,
            replaced_chunks: 3,
        }
    );
    verify_bundle(&scratch, None, |_| {}).expect("downloaded bundle must verify");

    let merged_out = temp.path().join("onecall_merged.bin");
    merge_bundle(&scratch, Some(&merged_out), false, None, |_| {})
        .expect("merge_bundle must succeed");
    assert_eq!(read_file_bytes(&merged_out), payload);
}

#[test]
fn unsupported_manifest_content_encoding_gzip_refused() {
    let temp = tempfile::tempdir().unwrap();
    let scratch = temp.path().join("gzip_refused");
    std::fs::create_dir_all(&scratch).unwrap();
    let snap_before = snapshot_dir(&scratch);

    let payload = seeded_bytes(0xAA02, 100);
    let (manifest, _) = build_manifest_from_payload("gzip.bin", &payload, 100);
    let manifest_bytes = serde_json::to_vec_pretty(&manifest).unwrap();

    let mut resp = ScriptedResponse::ok_bytes(manifest_bytes);
    resp.headers.push(("Content-Encoding", "gzip".to_string()));
    let mut script = HashMap::new();
    script.insert(("/manifest.json".to_string(), 0), resp);

    let server = TestHttpServer::start(script);
    let read_log = Rc::new(RefCell::new(HttpAdapterTrace::default()));
    let mut dest = RealRecoveryDestination;
    let res = download_from_http(&server.base_url(), &scratch, &mut dest, 0, |_| 0, &read_log);

    match res {
        Err(ref err @ ChunkerError::Io(ref io_err)) => {
            assert_eq!(io_err.kind(), io::ErrorKind::InvalidData);
            assert_eq!(
                err.to_string(),
                "I/O error: Unsupported Content-Encoding for /manifest.json: gzip"
            );
        }
        other => panic!("expected Io(InvalidData) for gzip encoding, got {other:?}"),
    }

    assert_eq!(total_body_read_calls(&read_log.borrow()), 0);
    assert_eq!(snapshot_dir(&scratch), snap_before);
    let reqs = server.requests();
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0].method, "GET");
    assert_eq!(reqs[0].path, "/manifest.json");
}

#[test]
fn streamed_close_delimited_manifest_exceeds_cap() {
    let temp = tempfile::tempdir().unwrap();
    let scratch = temp.path().join("stream_cap");
    std::fs::create_dir_all(&scratch).unwrap();
    let snap_before = snapshot_dir(&scratch);

    let payload = seeded_bytes(0xAA03, 100);
    let (manifest, _) = build_manifest_from_payload("streamcap.bin", &payload, 100);
    let prefix = serde_json::to_vec_pretty(&manifest).unwrap();

    let mut script = HashMap::new();
    script.insert(
        ("/manifest.json".to_string(), 0),
        ScriptedResponse {
            status: 200,
            reason: "OK",
            headers: Vec::new(),
            content_length: None,
            body: ResponseBody::ManifestWithPadding {
                prefix,
                total_len: MAX_MANIFEST_BYTES + 1024,
            },
            tolerate_early_close: true,
        },
    );

    let server = TestHttpServer::start(script);
    let read_log = Rc::new(RefCell::new(HttpAdapterTrace::default()));
    let mut dest = RealRecoveryDestination;
    let res = download_from_http(
        &server.base_url(),
        &scratch,
        &mut dest,
        20_000,
        |_| 0,
        &read_log,
    );

    match res {
        Err(ref err @ ChunkerError::InvalidManifest(_)) => {
            assert_eq!(
                err.to_string(),
                "Invalid manifest: Manifest exceeds the 33554432-byte size limit"
            );
        }
        other => panic!("expected InvalidManifest size error, got {other:?}"),
    }

    let reads = &read_log.borrow().reads;
    assert_eq!(reads.len(), 1);
    assert_eq!(reads[0].route, "/manifest.json");
    assert_eq!(reads[0].bytes_read, MAX_MANIFEST_BYTES + 1);
    assert_eq!(snapshot_dir(&scratch), snap_before);
    let reqs = server.requests();
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0].path, "/manifest.json");
}

#[test]
fn advertised_manifest_exceeds_cap_before_body_read() {
    let temp = tempfile::tempdir().unwrap();
    let scratch = temp.path().join("advertised_cap");
    std::fs::create_dir_all(&scratch).unwrap();
    let snap_before = snapshot_dir(&scratch);

    let payload = seeded_bytes(0xAA04, 100);
    let (manifest, _) = build_manifest_from_payload("advcap.bin", &payload, 100);
    let prefix = serde_json::to_vec_pretty(&manifest).unwrap();

    let mut script = HashMap::new();
    script.insert(
        ("/manifest.json".to_string(), 0),
        ScriptedResponse {
            status: 200,
            reason: "OK",
            headers: Vec::new(),
            content_length: Some(MAX_MANIFEST_BYTES + 1),
            body: ResponseBody::Bytes(prefix),
            tolerate_early_close: true,
        },
    );

    let server = TestHttpServer::start(script);
    let read_log = Rc::new(RefCell::new(HttpAdapterTrace::default()));
    let mut dest = RealRecoveryDestination;
    let res = download_from_http(&server.base_url(), &scratch, &mut dest, 0, |_| 0, &read_log);

    match res {
        Err(ref err @ ChunkerError::InvalidManifest(_)) => {
            assert_eq!(
                err.to_string(),
                "Invalid manifest: Manifest exceeds the 33554432-byte size limit"
            );
        }
        other => panic!("expected InvalidManifest size error, got {other:?}"),
    }

    assert_eq!(total_body_read_calls(&read_log.borrow()), 0);
    assert_eq!(snapshot_dir(&scratch), snap_before);
    let reqs = server.requests();
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0].path, "/manifest.json");
}

#[test]
fn chunk_missing_content_length_refused_before_body_read() {
    let temp = tempfile::tempdir().unwrap();
    let scratch = temp.path().join("missing_chunk_len");
    std::fs::create_dir_all(&scratch).unwrap();

    let payload = seeded_bytes(0xAA05, 200);
    let (manifest, chunk_payloads) = build_manifest_from_payload("missinglen.bin", &payload, 100);
    let manifest_bytes = serde_json::to_vec_pretty(&manifest).unwrap();

    let mut script = HashMap::new();
    script.insert(
        ("/manifest.json".to_string(), 0),
        ScriptedResponse::ok_bytes(manifest_bytes),
    );
    script.insert(
        ("/part-0000.chk".to_string(), 0),
        ScriptedResponse::ok_bytes(chunk_payloads[0].clone()),
    );
    script.insert(
        ("/part-0001.chk".to_string(), 0),
        ScriptedResponse::ok_close_delimited(chunk_payloads[1].clone()),
    );

    let server = TestHttpServer::start(script);
    let read_log = Rc::new(RefCell::new(HttpAdapterTrace::default()));
    let mut dest = RecordingDestination::new();
    let res = download_from_http(
        &server.base_url(),
        &scratch,
        &mut dest,
        64,
        |_| 64,
        &read_log,
    );

    match res {
        Err(ref err @ ChunkerError::Io(ref io_err)) => {
            assert_eq!(io_err.kind(), io::ErrorKind::InvalidData);
            assert_eq!(
                err.to_string(),
                "I/O error: Failed to fetch part-0001.chk: Missing Content-Length"
            );
        }
        other => panic!("expected Io(InvalidData) Missing Content-Length, got {other:?}"),
    }

    assert!(
        read_log
            .borrow()
            .reads
            .iter()
            .filter(|r| r.route == "/part-0001.chk")
            .all(|r| r.calls == 0)
    );
    let ops = dest.ops();
    let tmp1 = scratch.join("part-0001.chk.tmp");
    let marker1 = scratch.join(".chunker-recovery-part-0001.owner");
    assert!(!ops.contains(&DestOp::CreateNew(tmp1)));
    assert!(!ops.contains(&DestOp::CreateNew(marker1)));
    assert_eq!(
        read_file_bytes(&scratch.join("part-0000.chk")),
        chunk_payloads[0]
    );
}

#[test]
fn wrong_chunk_length_refused_before_body_read() {
    let temp = tempfile::tempdir().unwrap();
    let scratch = temp.path().join("wrong_chunk_len");
    std::fs::create_dir_all(&scratch).unwrap();

    let payload = seeded_bytes(0xAA06, 200);
    let (manifest, chunk_payloads) = build_manifest_from_payload("wronglen.bin", &payload, 100);
    let manifest_bytes = serde_json::to_vec_pretty(&manifest).unwrap();

    let mut script = HashMap::new();
    script.insert(
        ("/manifest.json".to_string(), 0),
        ScriptedResponse::ok_bytes(manifest_bytes),
    );
    script.insert(
        ("/part-0000.chk".to_string(), 0),
        ScriptedResponse::ok_bytes(chunk_payloads[0].clone()),
    );
    script.insert(
        ("/part-0001.chk".to_string(), 0),
        ScriptedResponse::ok_bytes(chunk_payloads[1][..99].to_vec()),
    );

    let server = TestHttpServer::start(script);
    let read_log = Rc::new(RefCell::new(HttpAdapterTrace::default()));
    let mut dest = RecordingDestination::new();
    let res = download_from_http(
        &server.base_url(),
        &scratch,
        &mut dest,
        64,
        |idx| if idx == 1 { 0 } else { 64 },
        &read_log,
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
        other => panic!("expected SizeMismatch, got {other:?}"),
    }

    assert!(
        read_log
            .borrow()
            .reads
            .iter()
            .filter(|r| r.route == "/part-0001.chk")
            .all(|r| r.calls == 0)
    );
    let ops = dest.ops();
    let tmp1 = scratch.join("part-0001.chk.tmp");
    let marker1 = scratch.join(".chunker-recovery-part-0001.owner");
    assert!(!ops.contains(&DestOp::CreateNew(tmp1)));
    assert!(!ops.contains(&DestOp::CreateNew(marker1)));
    assert_eq!(
        read_file_bytes(&scratch.join("part-0000.chk")),
        chunk_payloads[0]
    );
}

#[test]
fn truncated_third_chunk_cleans_up_and_retries_to_merge() {
    let temp = tempfile::tempdir().unwrap();
    let scratch = temp.path().join("truncated_retry");
    std::fs::create_dir_all(&scratch).unwrap();

    let payload = seeded_bytes(0xAA07, 375);
    let (manifest, chunk_payloads) = build_manifest_from_payload("retry_http.bin", &payload, 100);
    assert_eq!(manifest.total_chunks, 4);
    let manifest_bytes = serde_json::to_vec_pretty(&manifest).unwrap();

    let mut script = HashMap::new();
    // Run 1 scripts
    script.insert(
        ("/manifest.json".to_string(), 0),
        ScriptedResponse::ok_bytes(manifest_bytes.clone()),
    );
    script.insert(
        ("/part-0000.chk".to_string(), 0),
        ScriptedResponse::ok_bytes(chunk_payloads[0].clone()),
    );
    script.insert(
        ("/part-0001.chk".to_string(), 0),
        ScriptedResponse::ok_bytes(chunk_payloads[1].clone()),
    );
    script.insert(
        ("/part-0002.chk".to_string(), 0),
        ScriptedResponse {
            status: 200,
            reason: "OK",
            headers: Vec::new(),
            content_length: Some(chunk_payloads[2].len() as u64),
            body: ResponseBody::PrefixThenEarlyClose(chunk_payloads[2][..40].to_vec()),
            tolerate_early_close: true,
        },
    );
    // Run 2 scripts
    script.insert(
        ("/manifest.json".to_string(), 1),
        ScriptedResponse::ok_bytes(manifest_bytes),
    );
    script.insert(
        ("/part-0002.chk".to_string(), 1),
        ScriptedResponse::ok_bytes(chunk_payloads[2].clone()),
    );
    script.insert(
        ("/part-0003.chk".to_string(), 0),
        ScriptedResponse::ok_bytes(chunk_payloads[3].clone()),
    );

    let server = TestHttpServer::start(script);

    // Run 1: third chunk advertises 100, sends 40 bytes, closes write side
    let read_log1 = Rc::new(RefCell::new(HttpAdapterTrace::default()));
    let mut dest1 = RecordingDestination::new();
    let res1 = download_from_http(
        &server.base_url(),
        &scratch,
        &mut dest1,
        64,
        |_| 64,
        &read_log1,
    );

    match res1 {
        Err(ref err @ ChunkerError::Io(ref io_err)) => {
            assert_eq!(io_err.kind(), io::ErrorKind::UnexpectedEof);
            assert_eq!(
                err.to_string(),
                "I/O error: Failed to read replacement part-0002.chk: Peer disconnected"
            );
        }
        other => panic!("expected Io(UnexpectedEof), got {other:?}"),
    }

    let chunk2_read = read_log1
        .borrow()
        .reads
        .iter()
        .find(|r| r.route == "/part-0002.chk")
        .cloned()
        .expect("chunk 2 reader record must exist");
    assert_eq!(chunk2_read.bytes_read, 40);

    let tmp2 = scratch.join("part-0002.chk.tmp");
    let marker2 = scratch.join(".chunker-recovery-part-0002.owner");
    let ops1 = dest1.ops();
    let pos_create_tmp = ops1
        .iter()
        .position(|op| *op == DestOp::CreateNew(tmp2.clone()))
        .expect("temp must be created");
    let pos_create_marker = ops1
        .iter()
        .position(|op| *op == DestOp::CreateNew(marker2.clone()))
        .expect("marker must be created");
    let pos_remove_tmp = ops1
        .iter()
        .position(|op| *op == DestOp::RemoveFile(tmp2.clone()))
        .expect("temp must be removed");
    let pos_remove_marker = ops1
        .iter()
        .position(|op| *op == DestOp::RemoveFile(marker2.clone()))
        .expect("marker must be removed");
    assert!(pos_create_tmp < pos_create_marker);
    assert!(pos_create_marker < pos_remove_tmp);
    assert!(pos_remove_tmp < pos_remove_marker);

    assert!(!tmp2.exists());
    assert!(!marker2.exists());
    assert!(!scratch.join("part-0002.chk").exists());

    let chunk0_before = read_file_bytes(&scratch.join("part-0000.chk"));
    let chunk1_before = read_file_bytes(&scratch.join("part-0001.chk"));
    assert_eq!(chunk0_before, chunk_payloads[0]);
    assert_eq!(chunk1_before, chunk_payloads[1]);

    // Run 2: retry reuses chunks 0 and 1 and completes chunks 2 and 3
    let read_log2 = Rc::new(RefCell::new(HttpAdapterTrace::default()));
    let mut dest2 = RealRecoveryDestination;
    let summary2 = download_from_http(
        &server.base_url(),
        &scratch,
        &mut dest2,
        64,
        |_| 64,
        &read_log2,
    )
    .expect("HTTP retry download must succeed");

    assert_eq!(
        summary2,
        RecoverySummary {
            reused_chunks: 2,
            replaced_chunks: 2,
        }
    );
    assert_eq!(
        read_file_bytes(&scratch.join("part-0000.chk")),
        chunk0_before
    );
    assert_eq!(
        read_file_bytes(&scratch.join("part-0001.chk")),
        chunk1_before
    );

    let reqs = server.requests();
    let paths: Vec<&str> = reqs.iter().map(|r| r.path.as_str()).collect();
    assert_eq!(
        paths,
        vec![
            "/manifest.json",
            "/part-0000.chk",
            "/part-0001.chk",
            "/part-0002.chk",
            "/manifest.json",
            "/part-0002.chk",
            "/part-0003.chk",
        ]
    );
    for req in &reqs {
        assert_eq!(req.method, "GET");
        assert!(
            !req.has_header("range"),
            "unexpected Range header on {:?}",
            req
        );
    }

    verify_bundle(&scratch, None, |_| {}).expect("retried HTTP bundle must verify");
    let merged_out = temp.path().join("retry_merged.bin");
    merge_bundle(&scratch, Some(&merged_out), false, None, |_| {})
        .expect("merge_bundle must succeed");
    assert_eq!(read_file_bytes(&merged_out), payload);
}

#[test]
fn chunk_404_preserves_verified_chunks_without_temp_or_marker() {
    let temp = tempfile::tempdir().unwrap();
    let scratch = temp.path().join("chunk_404");
    std::fs::create_dir_all(&scratch).unwrap();

    let payload = seeded_bytes(0xAA08, 200);
    let (manifest, chunk_payloads) = build_manifest_from_payload("chunk404.bin", &payload, 100);
    let manifest_bytes = serde_json::to_vec_pretty(&manifest).unwrap();

    let mut script = HashMap::new();
    script.insert(
        ("/manifest.json".to_string(), 0),
        ScriptedResponse::ok_bytes(manifest_bytes),
    );
    script.insert(
        ("/part-0000.chk".to_string(), 0),
        ScriptedResponse::ok_bytes(chunk_payloads[0].clone()),
    );
    script.insert(
        ("/part-0001.chk".to_string(), 0),
        ScriptedResponse::status_only(404, "Not Found"),
    );

    let server = TestHttpServer::start(script);
    let read_log = Rc::new(RefCell::new(HttpAdapterTrace::default()));
    let mut dest = RecordingDestination::new();
    let res = download_from_http(
        &server.base_url(),
        &scratch,
        &mut dest,
        64,
        |_| 64,
        &read_log,
    );

    match res {
        Err(ref err @ ChunkerError::Io(ref io_err)) => {
            assert_eq!(io_err.kind(), io::ErrorKind::NotFound);
            assert_eq!(
                err.to_string(),
                "I/O error: Failed to fetch part-0001.chk: HTTP 404 for /part-0001.chk"
            );
        }
        other => panic!("expected Io(NotFound) 404, got {other:?}"),
    }

    assert!(
        read_log
            .borrow()
            .reads
            .iter()
            .filter(|r| r.route == "/part-0001.chk")
            .all(|r| r.calls == 0)
    );
    let ops = dest.ops();
    let tmp1 = scratch.join("part-0001.chk.tmp");
    let marker1 = scratch.join(".chunker-recovery-part-0001.owner");
    assert!(!ops.contains(&DestOp::CreateNew(tmp1)));
    assert!(!ops.contains(&DestOp::CreateNew(marker1)));
    assert_eq!(
        read_file_bytes(&scratch.join("part-0000.chk")),
        chunk_payloads[0]
    );
}

#[test]
fn manifest_redirect_302_refused_without_following() {
    let temp = tempfile::tempdir().unwrap();
    let scratch = temp.path().join("redirect_302");
    std::fs::create_dir_all(&scratch).unwrap();
    let snap_before = snapshot_dir(&scratch);

    let payload = seeded_bytes(0xAA09, 100);
    let (manifest, chunk_payloads) = build_manifest_from_payload("redir.bin", &payload, 100);
    let manifest_bytes = serde_json::to_vec_pretty(&manifest).unwrap();

    let mut script = HashMap::new();
    let mut redir = ScriptedResponse::status_only(302, "Found");
    redir
        .headers
        .push(("Location", "/manifest_target.json".to_string()));
    script.insert(("/manifest.json".to_string(), 0), redir);
    script.insert(
        ("/manifest_target.json".to_string(), 0),
        ScriptedResponse::ok_bytes(manifest_bytes),
    );
    script.insert(
        ("/part-0000.chk".to_string(), 0),
        ScriptedResponse::ok_bytes(chunk_payloads[0].clone()),
    );

    let server = TestHttpServer::start(script);
    let read_log = Rc::new(RefCell::new(HttpAdapterTrace::default()));
    let mut dest = RealRecoveryDestination;
    let res = download_from_http(
        &server.base_url(),
        &scratch,
        &mut dest,
        64,
        |_| 64,
        &read_log,
    );

    let reqs = server.requests();
    let paths: Vec<&str> = reqs.iter().map(|r| r.path.as_str()).collect();
    assert_eq!(paths, vec!["/manifest.json"]);
    assert_eq!(reqs[0].method, "GET");

    match res {
        Err(ref err @ ChunkerError::Io(ref io_err)) => {
            assert_eq!(io_err.kind(), io::ErrorKind::InvalidData);
            assert_eq!(err.to_string(), "I/O error: HTTP 302 for /manifest.json");
        }
        other => panic!("expected Io(InvalidData) 302 refusal, got {other:?}"),
    }

    assert_eq!(total_body_read_calls(&read_log.borrow()), 0);
    assert_eq!(snapshot_dir(&scratch), snap_before);
}

fn encode_chunked_body(data: &[u8]) -> Vec<u8> {
    let mut out = format!("{:x}\r\n", data.len()).into_bytes();
    out.extend_from_slice(data);
    out.extend_from_slice(b"\r\n0\r\n\r\n");
    out
}

#[test]
fn manifest_duplicate_equal_content_length_with_different_casing_refused() {
    let temp = tempfile::tempdir().unwrap();
    let scratch = temp.path().join("dup_cl_casing");
    std::fs::create_dir_all(&scratch).unwrap();
    let snap_before = snapshot_dir(&scratch);

    let payload = seeded_bytes(0xBB01, 100);
    let (manifest, _) = build_manifest_from_payload("dup_cl.bin", &payload, 100);
    let manifest_bytes = serde_json::to_vec_pretty(&manifest).unwrap();
    let len_str = manifest_bytes.len().to_string();

    let mut script = HashMap::new();
    script.insert(
        ("/manifest.json".to_string(), 0),
        ScriptedResponse {
            status: 200,
            reason: "OK",
            headers: vec![
                ("Content-Length", len_str.clone()),
                ("content-length", len_str.clone()),
            ],
            content_length: None,
            body: ResponseBody::Bytes(manifest_bytes),
            tolerate_early_close: true,
        },
    );

    let server = TestHttpServer::start(script);
    let trace = Rc::new(RefCell::new(HttpAdapterTrace::default()));
    let mut dest = RealRecoveryDestination;
    let res = download_from_http(&server.base_url(), &scratch, &mut dest, 0, |_| 0, &trace);

    let trace_borrow = trace.borrow();
    assert_eq!(trace_borrow.responses.len(), 1);
    assert_eq!(trace_borrow.responses[0].route, "/manifest.json");
    assert_eq!(
        trace_borrow.responses[0].content_length_values,
        vec![len_str.clone(), len_str]
    );

    match res {
        Err(ref err @ ChunkerError::Io(ref io_err)) => {
            assert_eq!(io_err.kind(), io::ErrorKind::InvalidData);
            assert_eq!(
                err.to_string(),
                "I/O error: Multiple Content-Length values for /manifest.json"
            );
        }
        other => panic!("expected Io(InvalidData) for duplicate Content-Length, got {other:?}"),
    }

    assert_eq!(total_body_read_calls(&trace_borrow), 0);
    assert_eq!(snapshot_dir(&scratch), snap_before);
    let reqs = server.requests();
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0].path, "/manifest.json");
}

#[test]
fn manifest_single_comma_separated_content_length_refused() {
    let temp = tempfile::tempdir().unwrap();
    let scratch = temp.path().join("comma_cl");
    std::fs::create_dir_all(&scratch).unwrap();
    let snap_before = snapshot_dir(&scratch);

    let payload = seeded_bytes(0xBB02, 100);
    let (manifest, _) = build_manifest_from_payload("comma_cl.bin", &payload, 100);
    let manifest_bytes = serde_json::to_vec_pretty(&manifest).unwrap();
    let comma_len = format!("{0}, {0}", manifest_bytes.len());

    let mut script = HashMap::new();
    script.insert(
        ("/manifest.json".to_string(), 0),
        ScriptedResponse {
            status: 200,
            reason: "OK",
            headers: vec![("Content-Length", comma_len.clone())],
            content_length: None,
            body: ResponseBody::Bytes(manifest_bytes),
            tolerate_early_close: true,
        },
    );

    let server = TestHttpServer::start(script);
    let trace = Rc::new(RefCell::new(HttpAdapterTrace::default()));
    let mut dest = RealRecoveryDestination;
    let res = download_from_http(&server.base_url(), &scratch, &mut dest, 0, |_| 0, &trace);

    let trace_borrow = trace.borrow();
    assert_eq!(trace_borrow.responses.len(), 1);
    assert_eq!(trace_borrow.responses[0].route, "/manifest.json");
    assert_eq!(
        trace_borrow.responses[0].content_length_values,
        vec![comma_len]
    );

    match res {
        Err(ref err @ ChunkerError::Io(ref io_err)) => {
            assert_eq!(io_err.kind(), io::ErrorKind::InvalidData);
            assert_eq!(
                err.to_string(),
                "I/O error: Multiple Content-Length values for /manifest.json"
            );
        }
        other => {
            panic!("expected Io(InvalidData) for comma-separated Content-Length, got {other:?}")
        }
    }

    assert_eq!(total_body_read_calls(&trace_borrow), 0);
    assert_eq!(snapshot_dir(&scratch), snap_before);
    let reqs = server.requests();
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0].path, "/manifest.json");
}

#[test]
fn manifest_and_chunk_conflicting_content_length_and_transfer_encoding_refused() {
    let payload = seeded_bytes(0xBB03, 100);
    let (manifest, chunk_payloads) =
        build_manifest_from_payload("conflict_te_cl.bin", &payload, 100);
    let manifest_bytes = serde_json::to_vec_pretty(&manifest).unwrap();

    // 1. Conflicting Content-Length + Transfer-Encoding on /manifest.json
    {
        let temp = tempfile::tempdir().unwrap();
        let scratch = temp.path().join("conflict_manifest");
        std::fs::create_dir_all(&scratch).unwrap();
        let snap_before = snapshot_dir(&scratch);

        let chunked_manifest = encode_chunked_body(&manifest_bytes);
        let cl_val = chunked_manifest.len().to_string();
        let mut script = HashMap::new();
        script.insert(
            ("/manifest.json".to_string(), 0),
            ScriptedResponse {
                status: 200,
                reason: "OK",
                headers: vec![
                    ("Transfer-Encoding", "chunked".to_string()),
                    ("Content-Length", cl_val.clone()),
                ],
                content_length: None,
                body: ResponseBody::Bytes(chunked_manifest),
                tolerate_early_close: true,
            },
        );

        let server = TestHttpServer::start(script);
        let trace = Rc::new(RefCell::new(HttpAdapterTrace::default()));
        let mut dest = RealRecoveryDestination;
        let res = download_from_http(&server.base_url(), &scratch, &mut dest, 0, |_| 0, &trace);

        let trace_borrow = trace.borrow();
        assert_eq!(trace_borrow.responses.len(), 1);
        assert_eq!(trace_borrow.responses[0].route, "/manifest.json");
        assert_eq!(
            trace_borrow.responses[0].content_length_values,
            vec![cl_val]
        );
        assert_eq!(
            trace_borrow.responses[0].transfer_encoding_values,
            vec!["chunked".to_string()]
        );

        match res {
            Err(ref err @ ChunkerError::Io(ref io_err)) => {
                assert_eq!(io_err.kind(), io::ErrorKind::InvalidData);
                assert_eq!(
                    err.to_string(),
                    "I/O error: Conflicting Content-Length and Transfer-Encoding for /manifest.json"
                );
            }
            other => {
                panic!("expected Io(InvalidData) conflicting headers on manifest, got {other:?}")
            }
        }

        assert_eq!(total_body_read_calls(&trace_borrow), 0);
        assert_eq!(snapshot_dir(&scratch), snap_before);
        let reqs = server.requests();
        assert_eq!(reqs.len(), 1);
        assert_eq!(reqs[0].path, "/manifest.json");
    }

    // 2. Conflicting Content-Length + Transfer-Encoding on /part-0000.chk
    {
        let temp = tempfile::tempdir().unwrap();
        let scratch = temp.path().join("conflict_chunk");
        std::fs::create_dir_all(&scratch).unwrap();

        let chunked_chunk0 = encode_chunked_body(&chunk_payloads[0]);
        let cl_val = chunked_chunk0.len().to_string();
        let mut script = HashMap::new();
        script.insert(
            ("/manifest.json".to_string(), 0),
            ScriptedResponse::ok_bytes(manifest_bytes),
        );
        script.insert(
            ("/part-0000.chk".to_string(), 0),
            ScriptedResponse {
                status: 200,
                reason: "OK",
                headers: vec![
                    ("Transfer-Encoding", "chunked".to_string()),
                    ("Content-Length", cl_val.clone()),
                ],
                content_length: None,
                body: ResponseBody::Bytes(chunked_chunk0),
                tolerate_early_close: true,
            },
        );

        let server = TestHttpServer::start(script);
        let trace = Rc::new(RefCell::new(HttpAdapterTrace::default()));
        let mut dest = RecordingDestination::new();
        let res = download_from_http(&server.base_url(), &scratch, &mut dest, 64, |_| 0, &trace);

        let trace_borrow = trace.borrow();
        let chunk_resp = trace_borrow
            .responses
            .iter()
            .find(|r| r.route == "/part-0000.chk")
            .expect("chunk 0 response must reach adapter");
        assert_eq!(chunk_resp.content_length_values, vec![cl_val]);
        assert_eq!(
            chunk_resp.transfer_encoding_values,
            vec!["chunked".to_string()]
        );

        match res {
            Err(ref err @ ChunkerError::Io(ref io_err)) => {
                assert_eq!(io_err.kind(), io::ErrorKind::InvalidData);
                assert_eq!(
                    err.to_string(),
                    "I/O error: Failed to fetch part-0000.chk: Conflicting Content-Length and Transfer-Encoding for /part-0000.chk"
                );
            }
            other => panic!("expected Io(InvalidData) conflicting headers on chunk, got {other:?}"),
        }

        assert!(
            trace_borrow
                .reads
                .iter()
                .filter(|r| r.route == "/part-0000.chk")
                .all(|r| r.calls == 0)
        );
        let ops = dest.ops();
        assert!(!ops.contains(&DestOp::CreateNew(scratch.join("part-0000.chk.tmp"))));
        assert!(!ops.contains(&DestOp::CreateNew(
            scratch.join(".chunker-recovery-part-0000.owner")
        )));
    }
}

#[test]
fn oversized_request_head_without_newline_rejected_and_server_continues() {
    let payload = seeded_bytes(0xBB04, 100);
    let (manifest, chunk_payloads) = build_manifest_from_payload("head_bound.bin", &payload, 100);
    let manifest_bytes = serde_json::to_vec_pretty(&manifest).unwrap();

    let mut script = HashMap::new();
    script.insert(
        ("/manifest.json".to_string(), 0),
        ScriptedResponse::ok_bytes(manifest_bytes),
    );
    script.insert(
        ("/part-0000.chk".to_string(), 0),
        ScriptedResponse::ok_bytes(chunk_payloads[0].clone()),
    );

    let server = TestHttpServer::start(script);

    // Peer 1 sends >16 KiB without any newline (shutting write half after sending).
    {
        let mut raw = TcpStream::connect(server.addr).expect("connect raw peer 1");
        let _ = raw.set_read_timeout(Some(Duration::from_secs(5)));
        let _ = raw.set_write_timeout(Some(Duration::from_secs(5)));
        let oversize = vec![b'A'; 20 * 1024];
        let _ = raw.write_all(&oversize);
        let _ = raw.shutdown(Shutdown::Write);
        let mut drain = [0u8; 64];
        match raw.read(&mut drain) {
            Ok(0) => {}
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::ConnectionReset
                        | io::ErrorKind::ConnectionAborted
                        | io::ErrorKind::UnexpectedEof
                ) => {}
            other => panic!("expected peer 1 EOF or connection reset, got {other:?}"),
        }
    }

    let rejections = server.rejected_heads();
    assert_eq!(rejections.len(), 1);
    assert!(
        rejections[0].bytes_consumed <= 16 * 1024,
        "server consumed {} bytes (> 16 KiB cap) on overlong head without newline",
        rejections[0].bytes_consumed
    );
    assert!(
        server.requests().is_empty(),
        "rejected overlong peer 1 must not create a recorded request"
    );

    // Server must still serve the subsequent valid HTTP download completely.
    let temp = tempfile::tempdir().unwrap();
    let scratch = temp.path().join("after_oversize_head");
    std::fs::create_dir_all(&scratch).unwrap();
    let trace = Rc::new(RefCell::new(HttpAdapterTrace::default()));
    let mut dest = RealRecoveryDestination;
    let summary = download_from_http(&server.base_url(), &scratch, &mut dest, 64, |_| 64, &trace)
        .expect("subsequent valid request must succeed");
    assert_eq!(
        summary,
        RecoverySummary {
            reused_chunks: 0,
            replaced_chunks: 1,
        }
    );
    verify_bundle(&scratch, None, |_| {}).expect("bundle must verify");
    let paths: Vec<String> = server.requests().into_iter().map(|r| r.path).collect();
    assert_eq!(paths, vec!["/manifest.json", "/part-0000.chk"]);
}

#[test]
fn server_guard_drops_without_client_requests() {
    let (exited, requests_ref, rejected_ref) = {
        let server = TestHttpServer::start(HashMap::new());
        let exited = server.exited_flag();
        let reqs = Arc::clone(&server.requests);
        let rej = Arc::clone(&server.rejected_heads);
        assert!(!exited.load(Ordering::Acquire));
        drop(server);
        (exited, reqs, rej)
    };
    assert!(
        exited.load(Ordering::Acquire),
        "idle server thread must exit cleanly on drop"
    );
    assert!(
        requests_ref.lock().unwrap().is_empty(),
        "idle server drop must record zero client requests"
    );
    assert!(
        rejected_ref.lock().unwrap().is_empty(),
        "idle server drop must record zero rejected heads"
    );
}

#[test]
fn server_guard_drops_after_caught_panic() {
    let exited_unwind = Arc::new(AtomicBool::new(false));
    let exited_unwind_clone = Arc::clone(&exited_unwind);
    let requests_unwind = Arc::new(Mutex::new(None::<Vec<RecordedRequest>>));
    let requests_unwind_clone = Arc::clone(&requests_unwind);
    let unwind_res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
        let server = TestHttpServer::start(HashMap::new());
        let flag = server.exited_flag();
        let reqs = Arc::clone(&server.requests);
        struct ForwardUnwindState {
            src_exit: Arc<AtomicBool>,
            dst_exit: Arc<AtomicBool>,
            src_reqs: Arc<Mutex<Vec<RecordedRequest>>>,
            dst_reqs: Arc<Mutex<Option<Vec<RecordedRequest>>>>,
        }
        impl Drop for ForwardUnwindState {
            fn drop(&mut self) {
                self.dst_exit
                    .store(self.src_exit.load(Ordering::Acquire), Ordering::Release);
                *self.dst_reqs.lock().unwrap() = Some(self.src_reqs.lock().unwrap().clone());
            }
        }
        // Declare ForwardUnwindState BEFORE server so server drops first during unwind.
        let _forward = ForwardUnwindState {
            src_exit: flag,
            dst_exit: exited_unwind_clone,
            src_reqs: reqs,
            dst_reqs: requests_unwind_clone,
        };
        let _keep_server = server;
        panic!("simulated test unwind panic");
    }));
    assert!(unwind_res.is_err());
    assert!(
        exited_unwind.load(Ordering::Acquire),
        "server thread must exit cleanly during panic unwind"
    );
    assert_eq!(requests_unwind.lock().unwrap().as_deref(), Some(&[][..]));
}

#[test]
fn manifest_separate_content_encoding_identity_and_gzip_refused() {
    let temp = tempfile::tempdir().unwrap();
    let scratch = temp.path().join("ce_separate_fields");
    std::fs::create_dir_all(&scratch).unwrap();
    let snap_before = snapshot_dir(&scratch);

    let payload = seeded_bytes(0xBB05, 100);
    let (manifest, _) = build_manifest_from_payload("ce_sep.bin", &payload, 100);
    let manifest_bytes = serde_json::to_vec_pretty(&manifest).unwrap();

    let mut resp = ScriptedResponse::ok_bytes(manifest_bytes);
    resp.headers
        .push(("Content-Encoding", "identity".to_string()));
    resp.headers.push(("Content-Encoding", "GZIP".to_string()));
    let mut script = HashMap::new();
    script.insert(("/manifest.json".to_string(), 0), resp);

    let server = TestHttpServer::start(script);
    let trace = Rc::new(RefCell::new(HttpAdapterTrace::default()));
    let mut dest = RealRecoveryDestination;
    let res = download_from_http(&server.base_url(), &scratch, &mut dest, 0, |_| 0, &trace);

    match res {
        Err(ref err @ ChunkerError::Io(ref io_err)) => {
            assert_eq!(io_err.kind(), io::ErrorKind::InvalidData);
            assert_eq!(
                err.to_string(),
                "I/O error: Unsupported Content-Encoding for /manifest.json: GZIP"
            );
        }
        other => {
            panic!("expected Io(InvalidData) for separate Content-Encoding fields, got {other:?}")
        }
    }

    assert_eq!(total_body_read_calls(&trace.borrow()), 0);
    assert_eq!(snapshot_dir(&scratch), snap_before);
    let reqs = server.requests();
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0].method, "GET");
    assert_eq!(reqs[0].path, "/manifest.json");
}

#[test]
fn manifest_single_content_encoding_identity_and_gzip_refused() {
    let temp = tempfile::tempdir().unwrap();
    let scratch = temp.path().join("ce_single_comma");
    std::fs::create_dir_all(&scratch).unwrap();
    let snap_before = snapshot_dir(&scratch);

    let payload = seeded_bytes(0xBB06, 100);
    let (manifest, _) = build_manifest_from_payload("ce_comma.bin", &payload, 100);
    let manifest_bytes = serde_json::to_vec_pretty(&manifest).unwrap();

    let mut resp = ScriptedResponse::ok_bytes(manifest_bytes);
    resp.headers
        .push(("Content-Encoding", "identity, GZIP".to_string()));
    let mut script = HashMap::new();
    script.insert(("/manifest.json".to_string(), 0), resp);

    let server = TestHttpServer::start(script);
    let trace = Rc::new(RefCell::new(HttpAdapterTrace::default()));
    let mut dest = RealRecoveryDestination;
    let res = download_from_http(&server.base_url(), &scratch, &mut dest, 0, |_| 0, &trace);

    match res {
        Err(ref err @ ChunkerError::Io(ref io_err)) => {
            assert_eq!(io_err.kind(), io::ErrorKind::InvalidData);
            assert_eq!(
                err.to_string(),
                "I/O error: Unsupported Content-Encoding for /manifest.json: GZIP"
            );
        }
        other => {
            panic!("expected Io(InvalidData) for comma Content-Encoding header, got {other:?}")
        }
    }

    assert_eq!(total_body_read_calls(&trace.borrow()), 0);
    assert_eq!(snapshot_dir(&scratch), snap_before);
    let reqs = server.requests();
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0].method, "GET");
    assert_eq!(reqs[0].path, "/manifest.json");
}

#[test]
fn content_encoding_helper_handles_ows_empty_and_non_ascii() {
    use ureq::http::{HeaderMap, HeaderValue};

    // Accepts multiple identity tokens with spaces and horizontal tabs in mixed case.
    let mut ok_headers = HeaderMap::new();
    ok_headers.append(
        "content-encoding",
        HeaderValue::from_static(" \tidentity\t , \tIdEnTiTy "),
    );
    ok_headers.append("content-encoding", HeaderValue::from_static("\tIDENTITY\t"));
    validate_response_headers("/manifest.json", 200, &ok_headers, None)
        .expect("all-identity tokens with OWS must be accepted");

    // Empty header value renders as <empty>.
    let mut empty_val = HeaderMap::new();
    empty_val.append("content-encoding", HeaderValue::from_static(""));
    let err = validate_response_headers("/manifest.json", 200, &empty_val, None)
        .expect_err("empty header must be rejected");
    assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    assert_eq!(
        err.to_string(),
        "Unsupported Content-Encoding for /manifest.json: <empty>"
    );

    // Trailing comma / tab-only token after identity renders as <empty>.
    let mut trailing_empty = HeaderMap::new();
    trailing_empty.append("content-encoding", HeaderValue::from_static("identity,\t "));
    let err = validate_response_headers("/manifest.json", 200, &trailing_empty, None)
        .expect_err("trailing empty token must be rejected");
    assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    assert_eq!(
        err.to_string(),
        "Unsupported Content-Encoding for /manifest.json: <empty>"
    );

    // Non-ASCII byte inside second token escapes non-ASCII bytes while ignoring valid first token.
    let mut non_ascii = HeaderMap::new();
    non_ascii.append(
        "content-encoding",
        HeaderValue::from_bytes(b"identity, bad\xff").unwrap(),
    );
    let err = validate_response_headers("/manifest.json", 200, &non_ascii, None)
        .expect_err("non-ASCII token must be rejected");
    assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    assert_eq!(
        err.to_string(),
        "Unsupported Content-Encoding for /manifest.json: bad\\xff"
    );

    // Encoding error wins before framing checks.
    let mut encoding_before_framing = HeaderMap::new();
    encoding_before_framing.append("content-encoding", HeaderValue::from_static("br"));
    encoding_before_framing.append("content-length", HeaderValue::from_static("10"));
    encoding_before_framing.append("content-length", HeaderValue::from_static("10"));
    let err = validate_response_headers("/part-0000.chk", 200, &encoding_before_framing, None)
        .expect_err("Content-Encoding check must precede framing check");
    assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    assert_eq!(
        err.to_string(),
        "Unsupported Content-Encoding for /part-0000.chk: br"
    );
}

#[test]
fn framing_helper_rejects_comma_duplicate_and_conflicting_synthetic_headers() {
    use ureq::http::{HeaderMap, HeaderValue};

    let mut comma_cl = HeaderMap::new();
    comma_cl.append("content-length", HeaderValue::from_static("128, 128"));
    let err = validate_response_headers("/manifest.json", 200, &comma_cl, None)
        .expect_err("comma-separated Content-Length must be rejected");
    assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    assert_eq!(
        err.to_string(),
        "Multiple Content-Length values for /manifest.json"
    );

    let mut dup_cl = HeaderMap::new();
    dup_cl.append("content-length", HeaderValue::from_static("64"));
    dup_cl.append("content-length", HeaderValue::from_static("64"));
    let err = validate_response_headers("/part-0001.chk", 200, &dup_cl, None)
        .expect_err("duplicate Content-Length on chunk route must be rejected");
    assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    assert_eq!(
        err.to_string(),
        "Multiple Content-Length values for /part-0001.chk"
    );

    let mut conflict = HeaderMap::new();
    conflict.append("content-length", HeaderValue::from_static("64"));
    conflict.append("transfer-encoding", HeaderValue::from_static("chunked"));
    let err = validate_response_headers("/part-0002.chk", 200, &conflict, None)
        .expect_err("Content-Length with Transfer-Encoding must be rejected");
    assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    assert_eq!(
        err.to_string(),
        "Conflicting Content-Length and Transfer-Encoding for /part-0002.chk"
    );
}

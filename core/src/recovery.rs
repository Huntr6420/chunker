use std::fmt;
use std::fs::File;
use std::io::{self, Read, Write};
use std::path::Path;

use crate::BUFFER_SIZE;
use crate::error::ChunkerError;
use crate::guard::TmpFileGuard;
use crate::manifest::{ChunkInfo, Manifest, validate_manifest};
use crate::security::make_tmp_path;
use crate::stream::read_retrying_unstable;

const MAX_MARKER_BYTES: usize = 256;

/// Summary of a bundle recovery operation.
#[doc(hidden)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecoverySummary {
    pub reused_chunks: usize,
    pub replaced_chunks: usize,
}

/// Read-only handle abstraction used by [`RecoveryDestination`].
#[doc(hidden)]
pub trait RecoveryReadHandle: Read {
    fn metadata_len(&self) -> io::Result<u64>;
}

impl RecoveryReadHandle for File {
    fn metadata_len(&self) -> io::Result<u64> {
        self.metadata().map(|m| m.len())
    }
}

/// Writable temporary/marker handle abstraction used by [`RecoveryDestination`].
#[doc(hidden)]
pub trait RecoveryWriteHandle: io::Write {
    fn sync_all(&mut self) -> io::Result<()>;
}

impl RecoveryWriteHandle for File {
    fn sync_all(&mut self) -> io::Result<()> {
        File::sync_all(self)
    }
}

/// Destination filesystem operations injected into [`recover_with_io_unstable`].
#[doc(hidden)]
pub trait RecoveryDestination {
    type ReadHandle: RecoveryReadHandle;
    type WriteHandle: RecoveryWriteHandle;

    fn symlink_metadata(&mut self, path: &Path) -> io::Result<std::fs::Metadata>;
    fn open_read(&mut self, path: &Path) -> io::Result<Self::ReadHandle>;
    fn create_new(&mut self, path: &Path) -> io::Result<Self::WriteHandle>;
    fn remove_file(&mut self, path: &Path) -> io::Result<()>;
    fn rename(&mut self, from: &Path, to: &Path) -> io::Result<()>;
}

/// Default [`RecoveryDestination`] backed by `std::fs`.
#[doc(hidden)]
pub struct RealRecoveryDestination;

impl RecoveryDestination for RealRecoveryDestination {
    type ReadHandle = File;
    type WriteHandle = File;

    fn symlink_metadata(&mut self, path: &Path) -> io::Result<std::fs::Metadata> {
        std::fs::symlink_metadata(path)
    }

    fn open_read(&mut self, path: &Path) -> io::Result<Self::ReadHandle> {
        File::open(path)
    }

    fn create_new(&mut self, path: &Path) -> io::Result<Self::WriteHandle> {
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)
    }

    fn remove_file(&mut self, path: &Path) -> io::Result<()> {
        std::fs::remove_file(path)
    }

    fn rename(&mut self, from: &Path, to: &Path) -> io::Result<()> {
        std::fs::rename(from, to)
    }
}

#[derive(Debug)]
struct ChunkContextIoError {
    prefix: String,
    source: io::Error,
}

impl fmt::Display for ChunkContextIoError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.prefix, self.source)
    }
}

impl std::error::Error for ChunkContextIoError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.source)
    }
}

fn wrap_io_with_prefix(prefix: String, source: io::Error) -> ChunkerError {
    let kind = source.kind();
    ChunkerError::Io(io::Error::new(kind, ChunkContextIoError { prefix, source }))
}

fn occupied_tmp_error(tmp_path: &Path) -> ChunkerError {
    ChunkerError::Io(io::Error::new(
        io::ErrorKind::AlreadyExists,
        format!(
            "Temporary file already exists: {}. If it is a leftover from an earlier run, remove it and retry.",
            tmp_path.display()
        ),
    ))
}

fn invalid_entry_error(path: &Path) -> ChunkerError {
    ChunkerError::Io(io::Error::new(
        io::ErrorKind::InvalidData,
        format!(
            "Invalid recovery entry at {}: expected a regular file",
            path.display()
        ),
    ))
}

fn invalid_marker_error(marker_path: &Path, reason: &str) -> ChunkerError {
    ChunkerError::Io(io::Error::new(
        io::ErrorKind::InvalidData,
        format!(
            "Invalid recovery marker at {}: {}",
            marker_path.display(),
            reason
        ),
    ))
}

fn canonical_marker_bytes(index: usize, master_blake3: &str) -> Vec<u8> {
    format!("chunker-recovery-v1\n{index}\npart-{index:04}.chk.tmp\n{master_blake3}\n").into_bytes()
}

fn inspect_regular_existence<D: RecoveryDestination>(
    destination: &mut D,
    path: &Path,
    is_marker: bool,
    chunk_filename: &str,
) -> Result<bool, ChunkerError> {
    match destination.symlink_metadata(path) {
        Ok(meta) => {
            if !meta.file_type().is_file() {
                if is_marker {
                    return Err(invalid_marker_error(path, "expected a regular file"));
                }
                return Err(invalid_entry_error(path));
            }
            Ok(true)
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(wrap_io_with_prefix(
            format!("Failed to inspect {chunk_filename}"),
            e,
        )),
    }
}

fn verify_existing_final_chunk<D: RecoveryDestination>(
    destination: &mut D,
    final_path: &Path,
    chunk: &ChunkInfo,
    chunk_filename: &str,
    buffer: &mut [u8],
) -> Result<bool, ChunkerError> {
    let mut handle = destination
        .open_read(final_path)
        .map_err(|e| wrap_io_with_prefix(format!("Failed to open {chunk_filename}"), e))?;

    let handle_len = handle
        .metadata_len()
        .map_err(|e| wrap_io_with_prefix(format!("Failed to stat {chunk_filename}"), e))?;
    if handle_len != chunk.size_bytes {
        return Ok(false);
    }

    let mut chunk_hasher = blake3::Hasher::new();
    let mut bytes_read = 0u64;
    while bytes_read < chunk.size_bytes {
        let to_read = (chunk.size_bytes - bytes_read).min(buffer.len() as u64) as usize;
        let n = read_retrying_unstable(&mut handle, &mut buffer[..to_read])
            .map_err(|e| wrap_io_with_prefix(format!("Failed to read {chunk_filename}"), e))?;
        if n == 0 {
            return Ok(false);
        }
        chunk_hasher.update(&buffer[..n]);
        bytes_read += n as u64;
    }

    let probe_n = read_retrying_unstable(&mut handle, buffer)
        .map_err(|e| wrap_io_with_prefix(format!("Failed to probe {chunk_filename}"), e))?;
    if probe_n > 0 {
        return Ok(false);
    }

    let actual_hash = chunk_hasher.finalize().to_hex().to_string();
    Ok(actual_hash == chunk.blake3)
}

fn read_and_validate_marker<D: RecoveryDestination>(
    destination: &mut D,
    marker_path: &Path,
    expected_bytes: &[u8],
    temp_exists: bool,
    chunk_filename: &str,
) -> Result<(), ChunkerError> {
    let mut handle = destination.open_read(marker_path).map_err(|e| {
        wrap_io_with_prefix(format!("Failed to open marker for {chunk_filename}"), e)
    })?;

    let mut marker_buf = [0u8; MAX_MARKER_BYTES + 1];
    let mut total_read = 0usize;
    {
        let mut capped = (&mut handle).take((MAX_MARKER_BYTES + 1) as u64);
        while total_read < marker_buf.len() {
            let n = read_retrying_unstable(&mut capped, &mut marker_buf[total_read..]).map_err(
                |e| wrap_io_with_prefix(format!("Failed to read marker for {chunk_filename}"), e),
            )?;
            if n == 0 {
                break;
            }
            total_read += n;
        }
    }
    drop(handle);

    if total_read > MAX_MARKER_BYTES {
        return Err(invalid_marker_error(marker_path, "exceeds 256 bytes"));
    }

    if &marker_buf[..total_read] != expected_bytes {
        let reason = if temp_exists {
            "contents do not match the expected chunk and manifest"
        } else {
            "contents do not match the expected chunk and manifest. Move this marker out of the bundle directory and retry."
        };
        return Err(invalid_marker_error(marker_path, reason));
    }

    Ok(())
}

fn cleanup_failed_temp_and_marker<D: RecoveryDestination>(
    destination: &mut D,
    guard: &mut TmpFileGuard,
    tmp_path: &Path,
    marker_path: &Path,
) {
    let temp_removed = destination.remove_file(tmp_path).is_ok();
    guard.disarm();
    if temp_removed {
        let _ = destination.remove_file(marker_path);
    }
}

fn stream_and_validate_replacement<R: Read, W: RecoveryWriteHandle>(
    reader: &mut R,
    tmp_file: &mut W,
    chunk: &ChunkInfo,
    chunk_filename: &str,
    buffer: &mut [u8],
) -> Result<(), ChunkerError> {
    let mut chunk_hasher = blake3::Hasher::new();
    let mut bytes_written = 0u64;

    while bytes_written < chunk.size_bytes {
        let to_read = (chunk.size_bytes - bytes_written).min(buffer.len() as u64) as usize;
        let n = read_retrying_unstable(reader, &mut buffer[..to_read]).map_err(|e| {
            wrap_io_with_prefix(format!("Failed to read replacement {chunk_filename}"), e)
        })?;
        if n == 0 {
            break;
        }
        tmp_file.write_all(&buffer[..n]).map_err(|e| {
            wrap_io_with_prefix(format!("Failed to write temp for {chunk_filename}"), e)
        })?;
        chunk_hasher.update(&buffer[..n]);
        bytes_written += n as u64;
    }

    if bytes_written < chunk.size_bytes {
        return Err(ChunkerError::SizeMismatch {
            file: chunk_filename.to_string(),
            expected: chunk.size_bytes,
            actual: bytes_written,
        });
    }

    let probe_n = read_retrying_unstable(reader, buffer).map_err(|e| {
        wrap_io_with_prefix(format!("Failed to probe replacement {chunk_filename}"), e)
    })?;
    if probe_n > 0 {
        let actual = chunk
            .size_bytes
            .checked_add(probe_n as u64)
            .ok_or_else(|| ChunkerError::InvalidArgument("Chunk size overflow".into()))?;
        return Err(ChunkerError::SizeMismatch {
            file: chunk_filename.to_string(),
            expected: chunk.size_bytes,
            actual,
        });
    }

    let actual_hash = chunk_hasher.finalize().to_hex().to_string();
    if actual_hash != chunk.blake3 {
        return Err(ChunkerError::HashMismatch {
            file: chunk_filename.to_string(),
            expected: chunk.blake3.clone(),
            actual: actual_hash,
        });
    }

    tmp_file
        .sync_all()
        .map_err(|e| wrap_io_with_prefix(format!("Failed to sync temp for {chunk_filename}"), e))?;
    Ok(())
}

/// Internal recovery entry point for verifying local chunks and fetching missing or corrupt ones.
#[doc(hidden)]
pub fn recover_with_io_unstable<R, F, D>(
    manifest: &Manifest,
    bundle_dir: &Path,
    mut fetch: F,
    destination: &mut D,
) -> Result<RecoverySummary, ChunkerError>
where
    R: Read,
    F: FnMut(usize) -> io::Result<(R, u64)>,
    D: RecoveryDestination,
{
    validate_manifest(manifest)?;

    let bundle_meta = destination.symlink_metadata(bundle_dir)?;
    if !bundle_meta.is_dir() {
        return Err(ChunkerError::InvalidArgument(format!(
            "Bundle path must be a directory: {}",
            bundle_dir.display()
        )));
    }

    let mut buffer = vec![0u8; BUFFER_SIZE];
    let mut reused_chunks = 0usize;
    let mut replaced_chunks = 0usize;

    for (chunk_idx, chunk) in manifest.chunks.iter().enumerate() {
        let chunk_filename = format!("part-{chunk_idx:04}.chk");
        let final_path = bundle_dir.join(&chunk_filename);
        let tmp_path = make_tmp_path(&final_path);
        let marker_path = bundle_dir.join(format!(".chunker-recovery-part-{chunk_idx:04}.owner"));
        let expected_marker = canonical_marker_bytes(chunk_idx, &manifest.original_file.blake3);

        let final_exists =
            inspect_regular_existence(destination, &final_path, false, &chunk_filename)?;
        let final_valid = if final_exists {
            verify_existing_final_chunk(
                destination,
                &final_path,
                chunk,
                &chunk_filename,
                &mut buffer,
            )?
        } else {
            false
        };

        let temp_exists =
            inspect_regular_existence(destination, &tmp_path, false, &chunk_filename)?;
        let marker_exists =
            inspect_regular_existence(destination, &marker_path, true, &chunk_filename)?;

        if marker_exists {
            read_and_validate_marker(
                destination,
                &marker_path,
                &expected_marker,
                temp_exists,
                &chunk_filename,
            )?;
            if temp_exists {
                destination.remove_file(&tmp_path).map_err(|e| {
                    wrap_io_with_prefix(
                        format!("Failed to remove stale temp for {chunk_filename}"),
                        e,
                    )
                })?;
            }
            destination.remove_file(&marker_path).map_err(|e| {
                wrap_io_with_prefix(
                    format!("Failed to remove stale marker for {chunk_filename}"),
                    e,
                )
            })?;
        } else if temp_exists {
            return Err(occupied_tmp_error(&tmp_path));
        }

        if final_valid {
            reused_chunks += 1;
            continue;
        }

        let (mut reader, reported_len) = fetch(chunk_idx)
            .map_err(|e| wrap_io_with_prefix(format!("Failed to fetch {chunk_filename}"), e))?;
        if reported_len != chunk.size_bytes {
            return Err(ChunkerError::SizeMismatch {
                file: chunk_filename,
                expected: chunk.size_bytes,
                actual: reported_len,
            });
        }

        // Guard declared BEFORE file handle so unwind drops file first, then unlinks temp.
        let mut guard = TmpFileGuard::empty();
        let mut tmp_file = match destination.create_new(&tmp_path) {
            Ok(file) => {
                guard.reset(tmp_path.clone());
                file
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                return Err(occupied_tmp_error(&tmp_path));
            }
            Err(e) => {
                return Err(wrap_io_with_prefix(
                    format!("Failed to create temp for {chunk_filename}"),
                    e,
                ));
            }
        };

        let mut marker_file = match destination.create_new(&marker_path) {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                drop(tmp_file);
                let _ = destination.remove_file(&tmp_path);
                guard.disarm();
                return Err(ChunkerError::Io(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    format!("Recovery marker already exists: {}", marker_path.display()),
                )));
            }
            Err(e) => {
                drop(tmp_file);
                let _ = destination.remove_file(&tmp_path);
                guard.disarm();
                return Err(wrap_io_with_prefix(
                    format!("Failed to create marker for {chunk_filename}"),
                    e,
                ));
            }
        };

        if let Err(e) = marker_file
            .write_all(&expected_marker)
            .and_then(|()| marker_file.flush())
        {
            drop(marker_file);
            drop(tmp_file);
            cleanup_failed_temp_and_marker(destination, &mut guard, &tmp_path, &marker_path);
            return Err(wrap_io_with_prefix(
                format!("Failed to write marker for {chunk_filename}"),
                e,
            ));
        }
        if let Err(e) = marker_file.sync_all() {
            drop(marker_file);
            drop(tmp_file);
            cleanup_failed_temp_and_marker(destination, &mut guard, &tmp_path, &marker_path);
            return Err(wrap_io_with_prefix(
                format!("Failed to sync marker for {chunk_filename}"),
                e,
            ));
        }
        drop(marker_file);

        if let Err(err) = stream_and_validate_replacement(
            &mut reader,
            &mut tmp_file,
            chunk,
            &chunk_filename,
            &mut buffer,
        ) {
            drop(tmp_file);
            cleanup_failed_temp_and_marker(destination, &mut guard, &tmp_path, &marker_path);
            return Err(err);
        }

        drop(tmp_file);
        if let Err(e) = destination.rename(&tmp_path, &final_path) {
            cleanup_failed_temp_and_marker(destination, &mut guard, &tmp_path, &marker_path);
            return Err(wrap_io_with_prefix(
                format!("Failed to rename temp for {chunk_filename}"),
                e,
            ));
        }
        guard.disarm();

        if let Err(e) = destination.remove_file(&marker_path) {
            return Err(wrap_io_with_prefix(
                format!(
                    "Recovered {chunk_filename} but could not remove recovery marker {}",
                    marker_path.display()
                ),
                e,
            ));
        }

        replaced_chunks += 1;
    }

    Ok(RecoverySummary {
        reused_chunks,
        replaced_chunks,
    })
}

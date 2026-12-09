use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use crate::BUFFER_SIZE;
use crate::error::ChunkerError;
use crate::fs_utils::check_free_space;
use crate::guard::TmpFileGuard;
use crate::manifest::{Manifest, load_manifest};
use crate::progress::{OperationKind, ProgressEvent};
use crate::security::{make_tmp_path, safe_parent};
use crate::stream::{is_cancelled, read_retrying_unstable};

fn is_canonical_member_name(name: &std::ffi::OsStr, manifest: &Manifest) -> bool {
    name == std::ffi::OsStr::new("manifest.json")
        || manifest
            .chunks
            .iter()
            .any(|chunk| name == std::ffi::OsStr::new(&format!("part-{:04}.chk", chunk.index)))
}

fn matching_ascii_case_member_name(name: &std::ffi::OsStr, manifest: &Manifest) -> Option<String> {
    let name_str = name.to_str()?;
    if name_str.eq_ignore_ascii_case("manifest.json") {
        return Some("manifest.json".to_string());
    }
    manifest.chunks.iter().find_map(|chunk| {
        let member_name = format!("part-{:04}.chk", chunk.index);
        name_str
            .eq_ignore_ascii_case(&member_name)
            .then_some(member_name)
    })
}

#[cfg(not(windows))]
fn is_same_dir_entry(a: &std::fs::Metadata, b: &std::fs::Metadata) -> bool {
    if a.file_type().is_symlink() != b.file_type().is_symlink() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        a.dev() == b.dev() && a.ino() == b.ino()
    }
    #[cfg(not(unix))]
    {
        a.len() == b.len()
    }
}

#[cfg(windows)]
fn contains_wildcard(name: &std::ffi::OsStr) -> bool {
    name.as_encoded_bytes()
        .iter()
        .any(|&b| b == b'*' || b == b'?')
}

#[cfg(windows)]
mod win_lookup {
    use std::ffi::OsString;
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use std::path::Path;

    const MAX_PATH: usize = 260;
    const INVALID_HANDLE_VALUE: isize = -1;

    #[repr(C)]
    struct FileTime {
        dw_low_date_time: u32,
        dw_high_date_time: u32,
    }

    #[repr(C)]
    struct Win32FindDataW {
        dw_file_attributes: u32,
        ft_creation_time: FileTime,
        ft_last_access_time: FileTime,
        ft_last_write_time: FileTime,
        n_file_size_high: u32,
        n_file_size_low: u32,
        dw_reserved0: u32,
        dw_reserved1: u32,
        c_file_name: [u16; MAX_PATH],
        c_alternate_file_name: [u16; 14],
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn FindFirstFileW(
            lp_file_name: *const u16,
            lp_find_file_data: *mut Win32FindDataW,
        ) -> isize;
        fn FindClose(h_find_file: isize) -> i32;
    }

    fn find_stored_entry_name_with<F, C>(
        path: &Path,
        find_first: F,
        close: C,
    ) -> std::io::Result<OsString>
    where
        F: FnOnce(*const u16, *mut Win32FindDataW) -> isize,
        C: FnOnce(isize) -> i32,
    {
        let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
        if wide.contains(&0) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "path contains interior NUL byte",
            ));
        }
        wide.push(0);

        let mut data = std::mem::MaybeUninit::<Win32FindDataW>::zeroed();
        let handle = find_first(wide.as_ptr(), data.as_mut_ptr());
        if handle == INVALID_HANDLE_VALUE {
            return Err(std::io::Error::last_os_error());
        }

        // SAFETY: `FindFirstFileW` succeeded (handle != INVALID_HANDLE_VALUE) and initialized `data`.
        let data = unsafe { data.assume_init() };
        let _ = close(handle);

        let len = data
            .c_file_name
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(data.c_file_name.len());
        Ok(OsString::from_wide(&data.c_file_name[..len]))
    }

    pub(super) fn find_stored_entry_name(path: &Path) -> std::io::Result<OsString> {
        find_stored_entry_name_with(
            path,
            // SAFETY: `p` is NUL-terminated UTF-16 and `d` points to writable `Win32FindDataW`.
            |p, d| unsafe { FindFirstFileW(p, d) },
            // SAFETY: `h` is a valid find handle returned by `FindFirstFileW`.
            |h| unsafe { FindClose(h) },
        )
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn find_close_called_once_on_valid_handle() {
            let mut closed_handles = Vec::new();
            let result = find_stored_entry_name_with(
                Path::new("part-0000.chk"),
                |_ptr, data_ptr| {
                    let name: Vec<u16> = "part-0000.chk\0".encode_utf16().collect();
                    // SAFETY: `data_ptr` points to zeroed `Win32FindDataW` in `find_stored_entry_name_with`.
                    unsafe {
                        (&mut (*data_ptr).c_file_name)[..name.len()].copy_from_slice(&name);
                    }
                    42
                },
                |handle| {
                    closed_handles.push(handle);
                    1
                },
            )
            .expect("valid handle should succeed");

            assert_eq!(result, OsString::from("part-0000.chk"));
            assert_eq!(closed_handles, vec![42]);
        }

        #[test]
        fn find_close_not_called_on_invalid_handle() {
            let mut close_calls = 0usize;
            let result = find_stored_entry_name_with(
                Path::new("missing.chk"),
                |_ptr, _data_ptr| INVALID_HANDLE_VALUE,
                |_handle| {
                    close_calls += 1;
                    1
                },
            );

            assert!(result.is_err());
            assert_eq!(close_calls, 0);
        }

        #[test]
        fn interior_nul_rejected_without_lookup_or_close() {
            let mut find_first_calls = 0usize;
            let mut close_calls = 0usize;
            let err = find_stored_entry_name_with(
                Path::new("part\0-0000.chk"),
                |_ptr, _data_ptr| {
                    find_first_calls += 1;
                    INVALID_HANDLE_VALUE
                },
                |_handle| {
                    close_calls += 1;
                    1
                },
            )
            .expect_err("interior NUL byte must be rejected");

            assert_eq!(find_first_calls, 0);
            assert_eq!(close_calls, 0);
            assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
            assert_eq!(err.to_string(), "path contains interior NUL byte");
        }
    }
}

fn bundle_member_overwrite_error(destination: &Path) -> ChunkerError {
    ChunkerError::InvalidArgument(format!(
        "Merge output would overwrite a bundle member: {}",
        destination.display()
    ))
}

#[cfg(windows)]
#[derive(Debug)]
struct DestinationLookupError {
    destination: PathBuf,
    source: std::io::Error,
}

#[cfg(windows)]
impl std::fmt::Display for DestinationLookupError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Merge output destination could not be checked: {}: {}",
            self.destination.display(),
            self.source
        )
    }
}

#[cfg(windows)]
impl std::error::Error for DestinationLookupError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.source)
    }
}

#[cfg(windows)]
fn wrap_destination_lookup_error(destination: &Path, err: std::io::Error) -> ChunkerError {
    let kind = err.kind();
    ChunkerError::Io(std::io::Error::new(
        kind,
        DestinationLookupError {
            destination: destination.to_path_buf(),
            source: err,
        },
    ))
}

/// Ensures `--force` cannot overwrite an entry inside the current bundle that
/// corresponds to `manifest.json` or a listed canonical chunk `part-{idx:04}.chk`,
/// including via alternate path spellings, linked parents, or directory aliases.
#[cfg(windows)]
fn ensure_not_bundle_member_with_lookup<L>(
    bundle: &Path,
    manifest: &Manifest,
    destination: &Path,
    mut lookup: L,
) -> Result<(), ChunkerError>
where
    L: FnMut(&Path) -> std::io::Result<std::ffi::OsString>,
{
    let canonical_bundle = std::fs::canonicalize(bundle)?;
    let canonical_parent = std::fs::canonicalize(safe_parent(destination))?;
    if canonical_parent != canonical_bundle {
        return Ok(());
    }

    let Some(dest_name) = destination.file_name() else {
        return Ok(());
    };
    if contains_wildcard(dest_name) {
        return Err(ChunkerError::InvalidArgument(format!(
            "Merge output filename contains a wildcard: {}",
            destination.display()
        )));
    }
    if is_canonical_member_name(dest_name, manifest) {
        return Err(bundle_member_overwrite_error(destination));
    }

    match lookup(destination) {
        Ok(stored_name) => {
            if is_canonical_member_name(&stored_name, manifest) {
                return Err(bundle_member_overwrite_error(destination));
            }
            if let Some(canonical_name) = matching_ascii_case_member_name(&stored_name, manifest) {
                let canonical_path = destination.with_file_name(&canonical_name);
                match lookup(&canonical_path) {
                    Ok(canonical_stored_name) if canonical_stored_name == stored_name => {
                        return Err(bundle_member_overwrite_error(destination));
                    }
                    Ok(_) => {}
                    Err(e) if e.raw_os_error() == Some(2) => {}
                    Err(e) => return Err(wrap_destination_lookup_error(destination, e)),
                }
            }
            Ok(())
        }
        Err(e) if e.raw_os_error() == Some(2) => Ok(()),
        Err(e) => Err(wrap_destination_lookup_error(destination, e)),
    }
}

/// Ensures `--force` cannot overwrite an entry inside the current bundle that
/// corresponds to `manifest.json` or a listed canonical chunk `part-{idx:04}.chk`,
/// including via alternate path spellings, linked parents, or directory aliases.
fn ensure_not_bundle_member(
    bundle: &Path,
    manifest: &Manifest,
    destination: &Path,
) -> Result<(), ChunkerError> {
    #[cfg(windows)]
    {
        ensure_not_bundle_member_with_lookup(
            bundle,
            manifest,
            destination,
            win_lookup::find_stored_entry_name,
        )
    }

    #[cfg(not(windows))]
    {
        let canonical_bundle = std::fs::canonicalize(bundle)?;
        let canonical_parent = std::fs::canonicalize(safe_parent(destination))?;
        if canonical_parent != canonical_bundle {
            return Ok(());
        }

        let Some(dest_name) = destination.file_name() else {
            return Ok(());
        };
        if is_canonical_member_name(dest_name, manifest) {
            return Err(bundle_member_overwrite_error(destination));
        }

        // Look up the target entry under the directory's own rules without following a final symlink.
        let candidate = canonical_parent.join(dest_name);
        let dest_meta = match std::fs::symlink_metadata(&candidate) {
            Ok(meta) => meta,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(ChunkerError::Io(e)),
        };

        let mut entry_names = Vec::new();
        for entry in std::fs::read_dir(&canonical_parent)? {
            entry_names.push(entry?.file_name());
        }
        let exact_dest_present = entry_names.iter().any(|name| name == dest_name);

        let canonical_candidate_name =
            if let Some(member_name) = matching_ascii_case_member_name(dest_name, manifest) {
                Some(member_name)
            } else if !exact_dest_present && !dest_meta.file_type().is_symlink() {
                match std::fs::canonicalize(&candidate) {
                    Ok(resolved) => resolved
                        .file_name()
                        .and_then(|n| matching_ascii_case_member_name(n, manifest)),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
                    Err(e) => return Err(ChunkerError::Io(e)),
                }
            } else {
                None
            };

        let Some(canonical_name) = canonical_candidate_name else {
            return Ok(());
        };

        let canonical_os = std::ffi::OsStr::new(&canonical_name);
        let exact_canonical_present = entry_names.iter().any(|name| name == canonical_os);

        // When both distinct spellings exist in `read_dir`, `dest_name` selects its own
        // separate directory entry (even if hard-linked to the member).
        if exact_dest_present && exact_canonical_present {
            return Ok(());
        }

        // Check without following a final symlink whether `canonical_name` resolves to the
        // same directory entry as `dest_name`.
        let canonical_path = canonical_parent.join(canonical_os);
        match std::fs::symlink_metadata(&canonical_path) {
            Ok(canon_meta) => {
                if is_same_dir_entry(&dest_meta, &canon_meta) {
                    return Err(bundle_member_overwrite_error(destination));
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(ChunkerError::Io(e)),
        }

        Ok(())
    }
}

/// Checks with `symlink_metadata` that `destination` does not exist (including
/// as a dangling symlink), propagating non-`NotFound` I/O errors unchanged.
fn ensure_destination_absent(destination: &Path) -> Result<(), ChunkerError> {
    match std::fs::symlink_metadata(destination) {
        Ok(_) => Err(ChunkerError::DestinationAlreadyExists(
            destination.to_path_buf(),
        )),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(ChunkerError::Io(e)),
    }
}

enum DefaultOutputRoute {
    SafeParent,
    Canonicalize { use_cur_dir_fallback: bool },
    LiteralRoot,
}

fn classify_default_output_route(bundle: &Path) -> DefaultOutputRoute {
    if bundle.as_os_str().is_empty() {
        return DefaultOutputRoute::Canonicalize {
            use_cur_dir_fallback: true,
        };
    }
    match bundle.components().next_back() {
        Some(std::path::Component::CurDir | std::path::Component::ParentDir) => {
            DefaultOutputRoute::Canonicalize {
                use_cur_dir_fallback: false,
            }
        }
        Some(std::path::Component::RootDir) => DefaultOutputRoute::LiteralRoot,
        _ => DefaultOutputRoute::SafeParent,
    }
}

fn parent_from_resolved_bundle(bundle: &Path, resolved: &Path) -> Result<PathBuf, ChunkerError> {
    resolved.parent().map(Path::to_path_buf).ok_or_else(|| {
        ChunkerError::InvalidArgument(format!(
            "Cannot determine default output directory beside root bundle path: {}. Specify --output.",
            bundle.display()
        ))
    })
}

fn resolve_default_output_parent_with<C>(
    bundle: &Path,
    mut canonicalize_bundle: C,
) -> Result<PathBuf, ChunkerError>
where
    C: FnMut(&Path) -> std::io::Result<PathBuf>,
{
    match classify_default_output_route(bundle) {
        DefaultOutputRoute::SafeParent => Ok(safe_parent(bundle).to_path_buf()),
        DefaultOutputRoute::LiteralRoot => parent_from_resolved_bundle(bundle, bundle),
        DefaultOutputRoute::Canonicalize {
            use_cur_dir_fallback,
        } => {
            let target = if use_cur_dir_fallback {
                Path::new(".")
            } else {
                bundle
            };
            let resolved = canonicalize_bundle(target)?;
            parent_from_resolved_bundle(bundle, &resolved)
        }
    }
}

/// Merges chunk files from a bundle directory back into the original file.
///
/// If `output` is `None`, the original filename is placed beside the bundle directory.
/// If `output` is an existing directory, the original filename is placed inside it.
/// Otherwise, `output` is used directly as the destination file path.
pub fn merge_bundle<F>(
    bundle: &Path,
    output: Option<&Path>,
    force: bool,
    cancel_token: Option<&Arc<AtomicBool>>,
    on_progress: F,
) -> Result<PathBuf, ChunkerError>
where
    F: FnMut(ProgressEvent),
{
    merge_bundle_inner(
        bundle,
        output,
        force,
        cancel_token,
        |manifest, dest| ensure_not_bundle_member(bundle, manifest, dest),
        |p| std::fs::canonicalize(p),
        File::sync_all,
        on_progress,
    )
}

#[cfg(windows)]
#[doc(hidden)]
pub fn merge_with_member_lookup_unstable<L, F>(
    bundle: &Path,
    output: Option<&Path>,
    force: bool,
    cancel_token: Option<&Arc<AtomicBool>>,
    mut lookup: L,
    on_progress: F,
) -> Result<PathBuf, ChunkerError>
where
    L: FnMut(&Path) -> std::io::Result<std::ffi::OsString>,
    F: FnMut(ProgressEvent),
{
    merge_bundle_inner(
        bundle,
        output,
        force,
        cancel_token,
        |manifest, dest| ensure_not_bundle_member_with_lookup(bundle, manifest, dest, &mut lookup),
        |p| std::fs::canonicalize(p),
        File::sync_all,
        on_progress,
    )
}

#[cfg(test)]
fn merge_bundle_with_canonicalize_for_test<C, F>(
    bundle: &Path,
    output: Option<&Path>,
    force: bool,
    cancel_token: Option<&Arc<AtomicBool>>,
    canonicalize_bundle: C,
    on_progress: F,
) -> Result<PathBuf, ChunkerError>
where
    C: FnMut(&Path) -> std::io::Result<PathBuf>,
    F: FnMut(ProgressEvent),
{
    merge_bundle_inner(
        bundle,
        output,
        force,
        cancel_token,
        |manifest, dest| ensure_not_bundle_member(bundle, manifest, dest),
        canonicalize_bundle,
        File::sync_all,
        on_progress,
    )
}

// Carries production and test injection seams for member checks, canonicalization, sync, and progress.
#[allow(clippy::too_many_arguments)]
fn merge_bundle_inner<G, C, S, F>(
    bundle: &Path,
    output: Option<&Path>,
    force: bool,
    cancel_token: Option<&Arc<AtomicBool>>,
    check_member: G,
    canonicalize_bundle: C,
    sync: S,
    on_progress: F,
) -> Result<PathBuf, ChunkerError>
where
    G: FnOnce(&Manifest, &Path) -> Result<(), ChunkerError>,
    C: FnMut(&Path) -> std::io::Result<PathBuf>,
    S: FnOnce(&File) -> std::io::Result<()>,
    F: FnMut(ProgressEvent),
{
    // 1. Cancellation check before filesystem I/O
    if is_cancelled(cancel_token) {
        return Err(ChunkerError::Cancelled);
    }

    // Inspect bundle path with metadata
    match std::fs::metadata(bundle) {
        Ok(meta) => {
            if !meta.is_dir() {
                return Err(ChunkerError::InvalidArgument(format!(
                    "Bundle path must be a directory: {}",
                    bundle.display()
                )));
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            // Let NotFound fall through to load_manifest
        }
        Err(e) => return Err(ChunkerError::Io(e)),
    }

    // Load and validate manifest
    let manifest = load_manifest(bundle)?;

    // 2. Resolve destination path
    let filename = &manifest.original_file.name;
    let destination = match output {
        None => resolve_default_output_parent_with(bundle, canonicalize_bundle)?.join(filename),
        Some(out) => {
            if out.is_dir() {
                out.join(filename)
            } else {
                out.to_path_buf()
            }
        }
    };

    // 3. Check output parent directory before space check or opening temporary file
    let parent = safe_parent(&destination);
    match std::fs::metadata(parent) {
        Ok(meta) => {
            if !meta.is_dir() {
                return Err(ChunkerError::Io(std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    format!(
                        "Output parent directory does not exist: {}",
                        parent.display()
                    ),
                )));
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(ChunkerError::Io(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!(
                    "Output parent directory does not exist: {}",
                    parent.display()
                ),
            )));
        }
        Err(e) => return Err(ChunkerError::Io(e)),
    }

    // Refuse overwriting the current bundle's manifest or listed chunks under --force
    if force {
        check_member(&manifest, &destination)?;
    }

    // Early destination existence check
    if !force {
        ensure_destination_absent(&destination)?;
    }

    // 4. Free space check on parent directory
    check_free_space(parent, manifest.original_file.size_bytes, 0, 0)?;

    // Open temporary file guarded by TmpFileGuard
    let tmp_path = make_tmp_path(&destination);
    let mut guard = TmpFileGuard::empty();

    {
        let mut tmp_file = match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)
        {
            Ok(file) => {
                guard.reset(tmp_path.clone());
                file
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                return Err(ChunkerError::Io(std::io::Error::new(
                    std::io::ErrorKind::AlreadyExists,
                    format!(
                        "Temporary file already exists: {}. If it is a leftover from an earlier run, remove it and retry.",
                        tmp_path.display()
                    ),
                )));
            }
            Err(e) => return Err(ChunkerError::Io(e)),
        };

        let mut open_chunk = |idx: usize| -> std::io::Result<(File, u64)> {
            let chunk_filename = format!("part-{:04}.chk", idx);
            let chunk_path = bundle.join(chunk_filename);
            let file = File::open(&chunk_path)?;
            let meta = file.metadata()?;
            Ok((file, meta.len()))
        };

        merge_with_opener_unstable(
            &manifest,
            &mut open_chunk,
            &mut tmp_file,
            cancel_token,
            on_progress,
        )?;

        sync(&tmp_file)?;
    }

    // 5. Without force, re-check whether destination exists before rename
    if !force {
        ensure_destination_absent(&destination)?;
    }

    // Cancellation check immediately before rename
    if is_cancelled(cancel_token) {
        return Err(ChunkerError::Cancelled);
    }

    // Atomically rename temporary file to destination
    std::fs::rename(&tmp_path, &destination)?;

    // Disarm guard after successful rename
    guard.disarm();
    Ok(destination)
}

/// Non-stable integration-test seam for merge streaming and verification.
///
/// Streams chunks through an opener into the supplied writer, verifying chunk sizes,
/// surplus bytes, per-chunk BLAKE3 hashes, and the overall master BLAKE3 hash.
#[doc(hidden)]
pub fn merge_with_opener_unstable<R, O, W, F>(
    manifest: &Manifest,
    mut open_chunk: O,
    writer: &mut W,
    cancel_token: Option<&Arc<AtomicBool>>,
    mut on_progress: F,
) -> Result<(), ChunkerError>
where
    R: std::io::Read,
    O: FnMut(usize) -> std::io::Result<(R, u64)>,
    W: std::io::Write,
    F: FnMut(ProgressEvent),
{
    // Check cancellation at seam entry
    if is_cancelled(cancel_token) {
        return Err(ChunkerError::Cancelled);
    }

    let mut buffer = vec![0u8; BUFFER_SIZE];
    let mut master_hasher = blake3::Hasher::new();
    let mut total_bytes_processed = 0u64;

    for (chunk_idx, chunk) in manifest.chunks.iter().enumerate() {
        let chunk_filename = format!("part-{:04}.chk", chunk_idx);
        let (mut reader, meta_len) = open_chunk(chunk_idx)?;

        // Upfront metadata size comparison
        if meta_len != chunk.size_bytes {
            return Err(ChunkerError::SizeMismatch {
                file: chunk_filename,
                expected: chunk.size_bytes,
                actual: meta_len,
            });
        }

        let mut chunk_hasher = blake3::Hasher::new();
        let mut chunk_bytes_read = 0u64;

        while chunk_bytes_read < chunk.size_bytes {
            if is_cancelled(cancel_token) {
                return Err(ChunkerError::Cancelled);
            }

            let to_read = (chunk.size_bytes - chunk_bytes_read).min(buffer.len() as u64) as usize;
            let n = read_retrying_unstable(&mut reader, &mut buffer[..to_read])?;
            if n == 0 {
                break;
            }

            chunk_hasher.update(&buffer[..n]);
            master_hasher.update(&buffer[..n]);
            writer.write_all(&buffer[..n])?;

            chunk_bytes_read += n as u64;
            total_bytes_processed += n as u64;

            on_progress(ProgressEvent {
                operation: OperationKind::Merge,
                current_chunk: chunk_idx,
                total_chunks: manifest.total_chunks,
                bytes_processed: total_bytes_processed,
                total_bytes: manifest.original_file.size_bytes,
            });
        }

        // Early EOF check
        if chunk_bytes_read < chunk.size_bytes {
            return Err(ChunkerError::SizeMismatch {
                file: chunk_filename,
                expected: chunk.size_bytes,
                actual: chunk_bytes_read,
            });
        }

        // Surplus probe using the full buffer and retry helper
        let probe_n = read_retrying_unstable(&mut reader, &mut buffer)?;
        if probe_n > 0 {
            let actual = chunk
                .size_bytes
                .checked_add(probe_n as u64)
                .ok_or_else(|| ChunkerError::InvalidArgument("Chunk size overflow".into()))?;
            return Err(ChunkerError::SizeMismatch {
                file: chunk_filename,
                expected: chunk.size_bytes,
                actual,
            });
        }

        // Verify chunk BLAKE3 hash
        let actual_chunk_hash = chunk_hasher.finalize().to_hex().to_string();
        if actual_chunk_hash != chunk.blake3 {
            return Err(ChunkerError::HashMismatch {
                file: chunk_filename,
                expected: chunk.blake3.clone(),
                actual: actual_chunk_hash,
            });
        }
    }

    // Verify overall master BLAKE3 hash
    let actual_master_hash = master_hasher.finalize().to_hex().to_string();
    if actual_master_hash != manifest.original_file.blake3 {
        return Err(ChunkerError::HashMismatch {
            file: manifest.original_file.name.clone(),
            expected: manifest.original_file.blake3.clone(),
            actual: actual_master_hash,
        });
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manifest::{OriginalFileInfo, validate_manifest};
    use crate::split::split_file;
    use std::io::ErrorKind;

    #[test]
    fn test_wrapper_invalid_manifest_precedes_canonicalize_error() {
        let temp = tempfile::tempdir().unwrap();
        let bundle = temp.path().join("bad_manifest.chunks");
        let child = bundle.join("child");
        std::fs::create_dir_all(&child).unwrap();

        let bad_manifest = Manifest {
            version: 99,
            hash_algorithm: "blake3".to_string(),
            original_file: OriginalFileInfo {
                name: "orig.bin".to_string(),
                size_bytes: 0,
                blake3: blake3::hash(b"").to_hex().to_string(),
            },
            chunk_size_bytes: 1024 * 1024,
            total_chunks: 0,
            chunks: Vec::new(),
        };
        assert!(validate_manifest(&bad_manifest).is_err());
        let manifest_json = serde_json::to_string_pretty(&bad_manifest).unwrap();
        std::fs::write(bundle.join("manifest.json"), manifest_json).unwrap();

        let bundle_arg = bundle.join("child").join("..");
        let mut canonicalize_calls = 0usize;
        let err = merge_bundle_with_canonicalize_for_test(
            &bundle_arg,
            None,
            false,
            None,
            |_| {
                canonicalize_calls += 1;
                assert!(canonicalize_calls <= 1, "canonicalize call limit exceeded");
                Err(std::io::Error::new(
                    ErrorKind::PermissionDenied,
                    "distinctive injected canonicalize failure",
                ))
            },
            |_| {},
        )
        .expect_err("invalid manifest must fail before destination resolution");

        assert_eq!(canonicalize_calls, 0);
        match err {
            ChunkerError::InvalidManifest(ref msg) => {
                assert_eq!(msg, "Unsupported version or hash algorithm");
                assert_eq!(
                    err.to_string(),
                    "Invalid manifest: Unsupported version or hash algorithm"
                );
            }
            other => panic!("expected InvalidManifest, got {other:?}"),
        }
    }

    #[test]
    fn test_wrapper_valid_manifest_propagates_canonicalize_io_error() {
        let temp = tempfile::tempdir().unwrap();
        let staging = temp.path().join("staging");
        let bundle_parent = temp.path().join("bundle_parent");
        std::fs::create_dir_all(&staging).unwrap();
        std::fs::create_dir_all(&bundle_parent).unwrap();

        let src_path = staging.join("valid_orig.bin");
        std::fs::write(&src_path, b"valid payload bytes").unwrap();
        let summary = split_file(&src_path, &bundle_parent, 1024 * 1024, None, |_| {}).unwrap();
        let child = summary.bundle_path.join("child");
        std::fs::create_dir_all(&child).unwrap();

        let bundle_arg = summary.bundle_path.join("child").join("..");
        let mut canonicalize_calls = 0usize;
        let mut events = 0usize;
        let err = merge_bundle_with_canonicalize_for_test(
            &bundle_arg,
            None,
            false,
            None,
            |_| {
                canonicalize_calls += 1;
                assert!(canonicalize_calls <= 1, "canonicalize call limit exceeded");
                Err(std::io::Error::new(
                    ErrorKind::PermissionDenied,
                    "distinctive injected canonicalize failure",
                ))
            },
            |_| events += 1,
        )
        .expect_err("canonicalize I/O failure must propagate");

        assert_eq!(canonicalize_calls, 1);
        assert_eq!(events, 0);
        match err {
            ChunkerError::Io(ref io_err) => {
                assert_eq!(io_err.kind(), ErrorKind::PermissionDenied);
                assert_eq!(
                    io_err.to_string(),
                    "distinctive injected canonicalize failure"
                );
                assert_eq!(
                    err.to_string(),
                    "I/O error: distinctive injected canonicalize failure"
                );
            }
            other => panic!("expected ChunkerError::Io, got {other:?}"),
        }

        let expected_dest = bundle_parent.join("valid_orig.bin");
        assert_eq!(
            std::fs::symlink_metadata(&expected_dest)
                .unwrap_err()
                .kind(),
            ErrorKind::NotFound
        );
        assert_eq!(
            std::fs::symlink_metadata(make_tmp_path(&expected_dest))
                .unwrap_err()
                .kind(),
            ErrorKind::NotFound
        );
        assert_eq!(
            std::fs::symlink_metadata(summary.bundle_path.join("valid_orig.bin"))
                .unwrap_err()
                .kind(),
            ErrorKind::NotFound
        );
        assert_eq!(
            std::fs::symlink_metadata(child.join("valid_orig.bin"))
                .unwrap_err()
                .kind(),
            ErrorKind::NotFound
        );
    }

    #[test]
    fn test_default_output_trigger_and_no_parent_root_decision() {
        // Trigger classification: affected relative forms, empty path, and literal roots
        assert!(matches!(
            classify_default_output_route(Path::new("")),
            DefaultOutputRoute::Canonicalize {
                use_cur_dir_fallback: true
            }
        ));
        for p in [
            ".",
            "./",
            "./.",
            "..",
            "../",
            "../.",
            "child/..",
            "child/../",
            "../..",
        ] {
            assert!(
                matches!(
                    classify_default_output_route(Path::new(p)),
                    DefaultOutputRoute::Canonicalize {
                        use_cur_dir_fallback: false
                    }
                ),
                "expected Canonicalize for `{p}`"
            );
        }

        // Ordinary named paths (including `bundle/.` and `bundle..`) keep safe_parent route
        for p in [
            "bundle.chunks",
            "bundle.chunks/",
            "sub/bundle.chunks",
            "bundle/.",
            "bundle/./",
            "sub/bundle/.",
            "bundle..",
            "/abs/bundle.chunks",
        ] {
            assert!(
                matches!(
                    classify_default_output_route(Path::new(p)),
                    DefaultOutputRoute::SafeParent
                ),
                "expected SafeParent for `{p}`"
            );
        }

        // Empty input resolves as `.` (never forwards `""` to canonicalize)
        let mut seen_targets = Vec::new();
        let resolved_parent = resolve_default_output_parent_with(Path::new(""), |p| {
            seen_targets.push(p.to_path_buf());
            Ok(PathBuf::from("/parent/my.chunks"))
        })
        .unwrap();
        assert_eq!(seen_targets, vec![PathBuf::from(".")]);
        assert_eq!(
            resolved_parent.as_os_str(),
            Path::new("/parent").as_os_str()
        );

        // Literal root `/` uses the no-parent route without canonicalizing
        assert!(matches!(
            classify_default_output_route(Path::new("/")),
            DefaultOutputRoute::LiteralRoot
        ));

        // Synthetic resolved no-parent root error decision for dot-component path (injection-only)
        let mut dot_root_calls = 0usize;
        let err = resolve_default_output_parent_with(Path::new("."), |_| {
            dot_root_calls += 1;
            Ok(PathBuf::from("/"))
        })
        .expect_err("resolved root with no parent must be rejected");
        assert_eq!(dot_root_calls, 1);
        match err {
            ChunkerError::InvalidArgument(ref msg) => {
                assert_eq!(
                    msg,
                    "Cannot determine default output directory beside root bundle path: .. Specify --output."
                );
                assert_eq!(
                    err.to_string(),
                    "Invalid argument: Cannot determine default output directory beside root bundle path: .. Specify --output."
                );
            }
            other => panic!("expected InvalidArgument, got {other:?}"),
        }

        let mut lit_root_calls = 0usize;
        let lit_root_err = resolve_default_output_parent_with(Path::new("/"), |_| {
            lit_root_calls += 1;
            Err(std::io::Error::new(
                ErrorKind::PermissionDenied,
                "canonicalizer must not run for literal root",
            ))
        })
        .expect_err("literal root must be rejected");
        assert_eq!(lit_root_calls, 0);
        assert!(matches!(lit_root_err, ChunkerError::InvalidArgument(_)));

        #[cfg(windows)]
        {
            // Literal Windows drive & UNC roots classify as LiteralRoot and call canonicalizer 0 times
            for root in [r"C:\", r"C:\.", r"\\?\C:\", r"\\server\share\"] {
                assert!(
                    matches!(
                        classify_default_output_route(Path::new(root)),
                        DefaultOutputRoute::LiteralRoot
                    ),
                    "expected LiteralRoot for Windows root `{root}`"
                );
                let mut calls = 0usize;
                let root_err = resolve_default_output_parent_with(Path::new(root), |_| {
                    calls += 1;
                    Err(std::io::Error::new(
                        ErrorKind::PermissionDenied,
                        "canonicalizer must not run for literal Windows root",
                    ))
                })
                .expect_err("literal Windows root must be rejected");
                assert_eq!(calls, 0);
                assert!(matches!(root_err, ChunkerError::InvalidArgument(_)));
            }
            // Drive-relative `C:` and `C:.` both parse as `[Component::Prefix(Disk('C'))]` on Windows
            // (Rust drops trailing `.` after `Prefix` as well), so neither retains `CurDir` or classifies as `RootDir`.
            assert_eq!(Path::new("C:.").components().count(), 1);
            assert!(matches!(
                Path::new("C:.").components().next_back(),
                Some(std::path::Component::Prefix(_))
            ));
            assert!(matches!(
                classify_default_output_route(Path::new("C:")),
                DefaultOutputRoute::SafeParent
            ));
            assert!(matches!(
                classify_default_output_route(Path::new("C:.")),
                DefaultOutputRoute::SafeParent
            ));

            let mut win_dot_calls = 0usize;
            let win_root_err = resolve_default_output_parent_with(Path::new(".."), |_| {
                win_dot_calls += 1;
                Ok(PathBuf::from(r"\\?\C:\"))
            })
            .expect_err("resolved Windows root with no parent must be rejected");
            assert_eq!(win_dot_calls, 1);
            match win_root_err {
                ChunkerError::InvalidArgument(ref msg) => {
                    assert_eq!(
                        msg,
                        "Cannot determine default output directory beside root bundle path: ... Specify --output."
                    );
                }
                other => panic!("expected InvalidArgument, got {other:?}"),
            }
        }
    }

    #[test]
    fn test_wrapper_forced_omitted_output_passes_resolved_dest_to_force_guard() {
        let temp = tempfile::tempdir().unwrap();
        let staging = temp.path().join("staging");
        let bundle_parent = temp.path().join("bundle_parent");
        std::fs::create_dir_all(&staging).unwrap();
        std::fs::create_dir_all(&bundle_parent).unwrap();

        let data = b"forced omitted output guard destination check";
        let src_path = staging.join("guarded.bin");
        std::fs::write(&src_path, data).unwrap();
        let summary = split_file(&src_path, &bundle_parent, 1024 * 1024, None, |_| {}).unwrap();
        let child = summary.bundle_path.join("child");
        std::fs::create_dir_all(&child).unwrap();

        let bundle_arg = summary.bundle_path.join("child").join("..");
        let mut guard_seen_dest: Option<PathBuf> = None;
        let returned = merge_bundle_inner(
            &bundle_arg,
            None,
            true,
            None,
            |manifest, dest| {
                guard_seen_dest = Some(dest.to_path_buf());
                ensure_not_bundle_member(&bundle_arg, manifest, dest)
            },
            |p| std::fs::canonicalize(p),
            File::sync_all,
            |_| {},
        )
        .expect("forced omitted-output merge must succeed");

        let expected_canon = std::fs::canonicalize(&bundle_parent)
            .unwrap()
            .join("guarded.bin");
        assert_eq!(
            guard_seen_dest.as_deref().map(Path::as_os_str),
            Some(expected_canon.as_os_str())
        );
        assert_eq!(returned.as_os_str(), expected_canon.as_os_str());
        assert_eq!(
            std::fs::canonicalize(&returned).unwrap(),
            std::fs::canonicalize(bundle_parent.join("guarded.bin")).unwrap()
        );
        assert!(bundle_parent.join("guarded.bin").is_file());
    }

    #[test]
    fn test_literal_roots_reject_without_canonicalizing() {
        #[cfg(windows)]
        let roots: &[&str] = &[r"/", r"C:\", r"C:\.", r"\\?\C:\", r"\\server\share\"];
        #[cfg(not(windows))]
        let roots: &[&str] = &["/"];

        for &raw in roots {
            let root = Path::new(raw);
            let mut calls = 0usize;
            let res = resolve_default_output_parent_with(root, |_| {
                calls += 1;
                assert!(calls <= 1, "canonicalize call limit exceeded for `{raw}`");
                Err(std::io::Error::new(
                    ErrorKind::PermissionDenied,
                    "distinctive root canonicalize injection",
                ))
            });

            assert_eq!(
                calls, 0,
                "literal root `{raw}` must reject without calling canonicalize"
            );
            let expected_inner = format!(
                "Cannot determine default output directory beside root bundle path: {}. Specify --output.",
                root.display()
            );
            let expected_display = format!("Invalid argument: {expected_inner}");
            match res {
                Err(ref err @ ChunkerError::InvalidArgument(ref msg)) => {
                    assert_eq!(msg, &expected_inner);
                    assert_eq!(err.to_string(), expected_display);
                }
                other => panic!("expected InvalidArgument for `{raw}`, got {other:?}"),
            }
        }
    }

    fn read_bounded(path: &Path, max_bytes: usize) -> std::io::Result<Vec<u8>> {
        use std::io::Read;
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
            "read from {} exceeded bound of {max_bytes} bytes",
            path.display()
        );
        Ok(buf)
    }

    #[test]
    fn test_wrapper_sync_failure_preserves_destination_and_cleans_tmp() {
        let temp = tempfile::tempdir().unwrap();
        let staging = temp.path().join("staging");
        let bundle_parent = temp.path().join("bundle_parent");
        let dest_dir = temp.path().join("dest");
        std::fs::create_dir_all(&staging).unwrap();
        std::fs::create_dir_all(&bundle_parent).unwrap();
        std::fs::create_dir_all(&dest_dir).unwrap();

        let source_bytes = b"chunker sync failure recovery payload -- original bytes";
        let src_path = staging.join("sample.bin");
        std::fs::write(&src_path, source_bytes).unwrap();
        let summary = split_file(&src_path, &bundle_parent, 1024 * 1024, None, |_| {}).unwrap();

        let dest_path = dest_dir.join("restored.bin");
        let old_dest_bytes = b"preexisting-dest";
        assert_ne!(old_dest_bytes.len(), source_bytes.len());
        std::fs::write(&dest_path, old_dest_bytes).unwrap();

        let expected_tmp_path = make_tmp_path(&dest_path);
        assert!(
            !expected_tmp_path.exists(),
            "temporary output {} must not exist before merge",
            expected_tmp_path.display()
        );

        let mut sync_calls = 0usize;
        let mut observed_tmp_len: Option<u64> = None;
        let mut observed_tmp_exists: Option<bool> = None;
        let mut observed_dest_during_sync: Option<Vec<u8>> = None;

        let res = merge_bundle_inner(
            &summary.bundle_path,
            Some(&dest_path),
            true,
            None,
            |manifest, dest| ensure_not_bundle_member(&summary.bundle_path, manifest, dest),
            |p| std::fs::canonicalize(p),
            |tmp_file| {
                sync_calls += 1;
                observed_tmp_len = Some(
                    tmp_file
                        .metadata()
                        .expect("open temporary file metadata during sync")
                        .len(),
                );
                observed_tmp_exists = Some(expected_tmp_path.exists());
                observed_dest_during_sync = Some(
                    read_bounded(&dest_path, 4096).expect("read existing destination during sync"),
                );
                Err(std::io::Error::other(
                    "synthetic merge temporary output sync failure",
                ))
            },
            |_| {},
        );

        // a. Sync closure ran, temporary file had full expected length, .tmp existed,
        //    and destination still held its old bytes at sync time.
        assert_eq!(sync_calls, 1, "sync closure must run once");
        assert_eq!(
            observed_tmp_len,
            Some(source_bytes.len() as u64),
            "temporary output must have full expected length before sync"
        );
        assert_eq!(
            observed_tmp_exists,
            Some(true),
            "expected temporary path {} must exist during sync",
            expected_tmp_path.display()
        );
        assert_eq!(
            observed_dest_during_sync.as_deref(),
            Some(old_dest_bytes.as_slice()),
            "destination must still hold its old bytes during sync"
        );

        // b. Destination still contains those exact old bytes after Merge returns.
        let dest_after_failure =
            read_bounded(&dest_path, 4096).expect("read destination after sync failure");
        assert_eq!(
            dest_after_failure, old_dest_bytes,
            "destination must remain unchanged after sync failure"
        );

        // c. Expected .tmp path is absent after Merge returns.
        assert!(
            !expected_tmp_path.exists()
                && matches!(
                    std::fs::symlink_metadata(&expected_tmp_path),
                    Err(ref e) if e.kind() == ErrorKind::NotFound
                ),
            "expected temporary path {} to be removed after sync failure",
            expected_tmp_path.display()
        );

        // d. Result is ChunkerError::Io with exact injected kind, inner message, and outer display text.
        match res {
            Err(ref err @ ChunkerError::Io(ref io_err)) => {
                assert_eq!(io_err.kind(), ErrorKind::Other);
                assert_eq!(
                    io_err.to_string(),
                    "synthetic merge temporary output sync failure"
                );
                assert_eq!(
                    err.to_string(),
                    "I/O error: synthetic merge temporary output sync failure"
                );
            }
            other => panic!("expected ChunkerError::Io from sync failure, got {other:?}"),
        }

        // Retry through public merge_bundle with force=true and verify restored bytes.
        let retried_path = merge_bundle(&summary.bundle_path, Some(&dest_path), true, None, |_| {})
            .expect("retry through public merge_bundle with force=true must succeed");
        assert_eq!(retried_path, dest_path);

        let restored_bytes =
            read_bounded(&dest_path, 4096).expect("read destination after successful retry");
        assert_eq!(restored_bytes, source_bytes);
        assert!(
            !expected_tmp_path.exists(),
            "temporary path {} must be absent after successful retry",
            expected_tmp_path.display()
        );
    }
}

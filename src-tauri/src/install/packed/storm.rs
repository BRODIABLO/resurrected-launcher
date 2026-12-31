use std::{
    collections::{BTreeSet, HashMap},
    ffi::{c_char, c_void, CString},
    fs::{self, File},
    io::{self, Read, Write},
    os::windows::ffi::OsStrExt,
    path::Path,
    ptr,
    sync::atomic::{AtomicBool, Ordering},
    time::Instant,
};

use sha2::{Digest as _, Sha256};

use super::{entry, failure, name as archive_name, Metrics, Source, V1_LIMIT};
use crate::{
    contract::{ErrorCode, ExpectedFile, LauncherError, Sha256Digest},
    install::{
        download::hash_file, journal::io_error, paths::under, preflight::Host, reuse::SeedMpq,
    },
    state::PackedArchive,
};

type Handle = *mut c_void;
const CREATE_LISTFILE_AND_ATTRIBUTES: u32 = 0x0030_0000;
const READ_ONLY: u32 = 0x100;
const COMPRESS: u32 = 0x200;
const ZLIB: u32 = 2;
// Look up manifest names directly. We explicitly read both internal files
// because StormLib skips attributes on v1 archives with high table offsets.
const SKIP_INTERNAL_FILES: u32 = 0x0003_0000;

extern "system" {
    fn SFileCreateArchive(path: *const u16, flags: u32, count: u32, out: *mut Handle) -> bool;
    fn SFileOpenArchive(path: *const u16, priority: u32, flags: u32, out: *mut Handle) -> bool;
    fn SFileCloseArchive(archive: Handle) -> bool;
    fn SFileAddFileEx(
        archive: Handle,
        path: *const u16,
        name: *const c_char,
        flags: u32,
        first: u32,
        rest: u32,
    ) -> bool;
    fn LoadPackedAttributes(src: Handle) -> bool;
    fn CopyPackedMember(
        src: Handle,
        dst: Handle,
        name: *const c_char,
        size: u64,
        buffer: *mut u8,
        capacity: u32,
    ) -> i32;
    fn SFileOpenFileEx(archive: Handle, name: *const c_char, scope: u32, out: *mut Handle) -> bool;
    fn SFileGetFileSize(file: Handle, high: *mut u32) -> u32;
    fn SFileReadFile(
        file: Handle,
        buf: *mut u8,
        n: u32,
        read: *mut u32,
        overlapped: Handle,
    ) -> bool;
    fn SFileCloseFile(file: Handle) -> bool;
}

fn wide(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain(Some(0)).collect()
}

fn name(entry: &str) -> CString {
    CString::new(entry.replace('/', "\\")).expect("validated MPQ member has no NUL")
}

fn ok(status: bool, operation: impl FnOnce() -> String) -> Result<(), LauncherError> {
    if status {
        Ok(())
    } else {
        Err(failure(format!(
            "{}: {}",
            operation(),
            io::Error::last_os_error()
        )))
    }
}

struct Archive(Handle);

impl Archive {
    fn create(path: &Path, count: u32) -> Result<Self, LauncherError> {
        let mut archive = ptr::null_mut();
        // SAFETY: the NUL-terminated path and the handle out-pointer live through the call.
        ok(
            unsafe {
                SFileCreateArchive(
                    wide(path).as_ptr(),
                    CREATE_LISTFILE_AND_ATTRIBUTES,
                    count,
                    &mut archive,
                )
            },
            || format!("creating MPQ {}", path.display()),
        )?;
        Ok(Self(archive))
    }

    fn open(path: &Path) -> Result<Self, LauncherError> {
        let mut archive = ptr::null_mut();
        let flags = READ_ONLY | SKIP_INTERNAL_FILES;
        // SAFETY: the NUL-terminated path and the handle out-pointer live through the call.
        ok(
            unsafe { SFileOpenArchive(wide(path).as_ptr(), 0, flags, &mut archive) },
            || format!("opening MPQ {}", path.display()),
        )?;
        Ok(Self(archive))
    }

    fn close(mut self) -> Result<(), LauncherError> {
        let handle = std::mem::replace(&mut self.0, ptr::null_mut());
        // SAFETY: handle is owned by self and is released exactly once.
        ok(unsafe { SFileCloseArchive(handle) }, || {
            "closing the MPQ".into()
        })
    }

    fn add(&self, path: &Path, member: &str) -> Result<(), LauncherError> {
        // SAFETY: the archive handle and both terminated strings live through the call.
        ok(
            unsafe {
                SFileAddFileEx(
                    self.0,
                    wide(path).as_ptr(),
                    name(member).as_ptr(),
                    COMPRESS,
                    ZLIB,
                    ZLIB,
                )
            },
            || format!("adding {member} to the MPQ"),
        )
    }

    fn load_attributes(&self) -> bool {
        // SAFETY: this read-only handle is exclusively owned here. Loading
        // attributes updates only its in-memory file table.
        unsafe { LoadPackedAttributes(self.0) }
    }

    fn reuse(
        &self,
        old: &Archive,
        member: &str,
        size: u64,
        buffer: &mut [u8],
    ) -> Result<bool, LauncherError> {
        // SAFETY: distinct live handles, a terminated name and a writable
        // scratch buffer. The bridge retains no pointers after the copy.
        match unsafe {
            CopyPackedMember(
                old.0,
                self.0,
                name(member).as_ptr(),
                size,
                buffer.as_mut_ptr(),
                buffer.len() as u32,
            )
        } {
            1 => Ok(true),
            0 => Ok(false),
            _ => Err(failure(format!("copying compressed MPQ entry {member}"))),
        }
    }

    fn member(&self, member: &str) -> Result<Member<'_>, LauncherError> {
        let mut handle = ptr::null_mut();
        // SAFETY: handle, name and out-pointer are valid for this call. The member borrows the archive.
        ok(
            unsafe { SFileOpenFileEx(self.0, name(member).as_ptr(), 0, &mut handle) },
            || format!("opening MPQ entry {member}"),
        )?;
        Ok(Member {
            handle,
            _archive: self,
        })
    }
}

impl Drop for Archive {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: the archive still owns this handle.
            unsafe { SFileCloseArchive(self.0) };
        }
    }
}

struct Member<'a> {
    handle: Handle,
    _archive: &'a Archive,
}

impl Member<'_> {
    fn size(&self) -> Result<u64, LauncherError> {
        let mut high = 0;
        // SAFETY: this member handle is valid and high is writable.
        let low = unsafe { SFileGetFileSize(self.handle, &mut high) };
        if high != 0 || low == u32::MAX {
            return Err(failure("invalid MPQ member size"));
        }
        Ok(u64::from(low))
    }

    fn read_exact(&self, data: &mut [u8]) -> Result<(), LauncherError> {
        let len = u32::try_from(data.len()).map_err(|e| failure(e.to_string()))?;
        let mut got = 0;
        // SAFETY: data is writable for len bytes, got is a valid out-pointer, and this is synchronous.
        ok(
            unsafe {
                SFileReadFile(
                    self.handle,
                    data.as_mut_ptr(),
                    len,
                    &mut got,
                    ptr::null_mut(),
                )
            },
            || "reading an MPQ entry".into(),
        )?;
        if got != len {
            return Err(failure("short MPQ entry"));
        }
        Ok(())
    }
}

impl Drop for Member<'_> {
    fn drop(&mut self) {
        // SAFETY: the member owns this handle and outlives no archive it borrows.
        unsafe { SFileCloseFile(self.handle) };
    }
}

fn check_cancel(cancel: &AtomicBool) -> Result<(), LauncherError> {
    if cancel.load(Ordering::Relaxed) {
        return Err(LauncherError::new(
            ErrorCode::Cancelled,
            "cancelled while packing the MPQ",
        ));
    }
    Ok(())
}

fn bytes(path: &Path) -> Result<u64, LauncherError> {
    let size = fs::metadata(path)
        .map_err(|e| io_error("measuring", path, e))?
        .len();
    if size >= V1_LIMIT {
        return Err(failure(format!(
            "MPQ v1 exceeds its 4 GiB limit ({size} bytes)"
        )));
    }
    Ok(size)
}

fn header_matches(header: &[u8; 32], size: u64) -> bool {
    size < V1_LIMIT
        && &header[..4] == b"MPQ\x1a"
        && header[4..8] == 32u32.to_le_bytes()
        && u64::from(u32::from_le_bytes(header[8..12].try_into().unwrap())) == size
        && header[12..14] == [0, 0]
}

fn open_checked_archive(
    candidate: &Path,
    files: &[(&str, &ExpectedFile)],
) -> Result<Archive, LauncherError> {
    let size = bytes(candidate)?;
    let mut header = [0; 32];
    File::open(candidate)
        .and_then(|mut f| f.read_exact(&mut header))
        .map_err(|e| io_error("reading MPQ header", candidate, e))?;
    if !header_matches(&header, size) {
        return Err(failure(
            "MPQ header is not v1 or disagrees with the physical size",
        ));
    }
    let archive = Archive::open(candidate)?;
    let list = archive.member("(listfile)")?;
    let list_size = list.size()?;
    let max_list_size: usize = files.iter().map(|(p, _)| p.len() + 2).sum();
    if list_size > max_list_size as u64 {
        return Err(failure(
            "MPQ listfile is larger than its manifest inventory",
        ));
    }
    let mut listing = vec![0; list_size as usize];
    list.read_exact(&mut listing)?;
    let text = std::str::from_utf8(&listing).map_err(|e| failure(e.to_string()))?;
    let recorded: BTreeSet<_> = text
        .lines()
        .map(|n| n.replace('\\', "/").to_ascii_lowercase())
        .collect();
    let expected: BTreeSet<_> = files.iter().map(|(n, _)| n.to_ascii_lowercase()).collect();
    if recorded != expected || recorded.len() != text.lines().count() {
        return Err(failure("MPQ listfile differs from its manifest inventory"));
    }
    drop(list);
    if !archive.load_attributes() {
        return Err(failure("invalid MPQ file attributes"));
    }
    Ok(archive)
}

fn verify(
    candidate: &Path,
    files: &[(&str, &ExpectedFile)],
    cancel: &AtomicBool,
    progress: &dyn crate::contract::FaultInjector,
) -> Result<PackedArchive, LauncherError> {
    let archive = open_checked_archive(candidate, files)?;
    // StormLib streams have a mutable seek position. Each reader owns its
    // handle and buffer. Keep progress ordered even for uneven member sizes.
    let workers = std::thread::available_parallelism()
        .map_or(1, usize::from)
        .min(16)
        .min(files.len().div_ceil(64));
    let pending = std::sync::Mutex::new(files.iter().enumerate());
    let (size, digest) = std::thread::scope(|scope| {
        let mut readers = Vec::new();
        for _ in 0..workers {
            readers.push(
                std::thread::Builder::new()
                    .spawn_scoped(scope, || {
                        let reader = Archive::open(candidate)?;
                        let mut buffer = vec![0; 1024 * 1024];
                        loop {
                            check_cancel(cancel)?;
                            let (name, expected) = {
                                let mut queue = pending.lock().unwrap();
                                let Some((index, &file)) = queue.next() else {
                                    break;
                                };
                                progress.packing(index as u64, files.len() as u64, true);
                                file
                            };
                            verify_member(&reader, name, expected, &mut buffer, cancel)?;
                        }
                        reader.close()
                    })
                    .map_err(|e| failure(format!("starting MPQ verification: {e}")))?,
            );
        }
        let digest = hash_file(candidate, cancel)?;
        for reader in readers {
            reader
                .join()
                .map_err(|_| failure("MPQ verification worker failed"))??;
        }
        Ok::<_, LauncherError>(digest)
    })?;
    progress.packing(files.len() as u64, files.len() as u64, true);
    archive.close()?;
    File::options()
        .write(true)
        .open(candidate)
        .and_then(|f| f.sync_all())
        .map_err(|e| io_error("flushing", candidate, e))?;
    let sha256 =
        Sha256Digest::from_bytes(digest).ok_or_else(|| failure("invalid physical MPQ hash"))?;
    Ok(PackedArchive { size, sha256 })
}

fn verify_member(
    archive: &Archive,
    name: &str,
    expected: &ExpectedFile,
    buffer: &mut [u8],
    cancel: &AtomicBool,
) -> Result<(), LauncherError> {
    let member = archive.member(name)?;
    let mut remaining = member.size()?;
    if remaining != expected.size {
        return Err(failure(format!(
            "MPQ entry {name} differs in size from the manifest"
        )));
    }
    let mut hash = Sha256::new();
    while remaining != 0 {
        check_cancel(cancel)?;
        let n = remaining.min(buffer.len() as u64) as usize;
        member.read_exact(&mut buffer[..n])?;
        hash.update(&buffer[..n]);
        remaining -= n as u64;
    }
    let actual: [u8; 32] = hash.finalize().into();
    if &actual != expected.sha256.as_bytes() {
        return Err(failure(format!(
            "MPQ entry {name} differs in SHA-256 from the manifest"
        )));
    }
    Ok(())
}

fn members(m: &crate::catalog::ReleaseManifest) -> impl Iterator<Item = (&str, &ExpectedFile)> {
    m.inventory
        .files()
        .iter()
        .filter_map(|f| entry(f.path.as_str()).map(|n| (n, f)))
}

fn stream_member(
    old: &Archive,
    name: &str,
    size: u64,
    path: &Path,
    buffer: &mut [u8],
    cancel: &AtomicBool,
) -> Result<(), LauncherError> {
    let member = old.member(name)?;
    let mut remaining = member.size()?;
    if remaining != size {
        return Err(failure(format!("installed MPQ entry {name} changed size")));
    }
    let mut file = File::create(path).map_err(|e| io_error("creating", path, e))?;
    while remaining > 0 {
        check_cancel(cancel)?;
        let n = remaining.min(buffer.len() as u64) as usize;
        member.read_exact(&mut buffer[..n])?;
        file.write_all(&buffer[..n])
            .map_err(|e| io_error("writing", path, e))?;
        remaining -= n as u64;
    }
    Ok(())
}

/// The bytes of member `entry` of the MPQ at `path`, opened read-only.
pub(crate) fn read_member(path: &Path, entry: &str) -> Result<Vec<u8>, LauncherError> {
    let archive = Archive::open(path)?;
    let member = archive.member(entry)?;
    let size = member.size()?;
    let mut data = vec![0; usize::try_from(size).map_err(|e| failure(e.to_string()))?];
    member.read_exact(&mut data)?;
    drop(member);
    archive.close()?;
    Ok(data)
}

/// Writes each `(entry, to, size)` member of the MPQ at `path`, opened read-only,
/// to a new file `to`. The caller verifies the bytes.
pub(crate) fn unpack(
    path: &Path,
    members: &[(&str, std::path::PathBuf, u64)],
    cancel: &AtomicBool,
) -> Result<(), LauncherError> {
    let archive = Archive::open(path)?;
    let mut buffer = vec![0; 1024 * 1024];
    for (entry, to, size) in members {
        if let Some(parent) = to.parent() {
            fs::create_dir_all(parent).map_err(|e| io_error("creating", parent, e))?;
        }
        stream_member(&archive, entry, *size, to, &mut buffer, cancel)?;
    }
    archive.close()
}

pub(super) fn build(
    req: &super::Request,
    paths: &super::Paths,
    source: Option<Source>,
    candidate: &Path,
    cancel: &AtomicBool,
    host: &dyn Host,
    progress: &dyn crate::contract::FaultInjector,
) -> Result<(PackedArchive, Metrics), LauncherError> {
    let assembly_started = Instant::now();
    let target: Vec<_> = members(req.release).collect();
    let old: HashMap<_, _> = req
        .installed
        .into_iter()
        .flat_map(members)
        .map(|(n, f)| (n.to_ascii_lowercase(), f))
        .collect();
    let reusable = source.is_some_and(|s| s.reusable && s.digest.is_some());
    let live = paths.root.join(archive_name(&paths.root));
    let freespace = host
        .free_space(&paths.staging)
        .map_err(|e| io_error("measuring free space", &paths.staging, e))?;
    // Allow the streaming fallback one uncompressed member of scratch.
    let scratch = if reusable {
        target.iter().map(|(_, f)| f.size).max().unwrap_or_default()
    } else {
        0
    };
    if freespace < V1_LIMIT.saturating_add(scratch) {
        return Err(LauncherError::new(
            ErrorCode::InsufficientSpace,
            "not enough staging space for the MPQ and its scratch files",
        ));
    }
    // Reserve empty hash slots so misses for unmodified game assets stay cheap.
    let capacity = u32::try_from(2 * (target.len() + 2)).map_err(|e| failure(e.to_string()))?;
    let unchanged = |n: &str, f: &ExpectedFile| {
        old.get(&n.to_ascii_lowercase())
            .is_some_and(|o| o.size == f.size && o.sha256 == f.sha256)
    };
    check_cancel(cancel)?;
    progress.packing(0, 0, false);
    let archive = Archive::create(candidate, capacity)?;
    let original = reusable.then(|| Archive::open(&live)).transpose()?;
    // Unknown attribute layouts must use the regular decompression/add path.
    let can_copy = original.as_ref().is_some_and(Archive::load_attributes);
    let scratch = candidate.with_extension("member");
    let mut buffer = if original.is_some() {
        vec![0; 1024 * 1024]
    } else {
        Vec::new()
    };
    for (index, (n, file)) in target.iter().enumerate() {
        progress.packing(index as u64, target.len() as u64, false);
        check_cancel(cancel)?;
        if let Some(old) = original.as_ref().filter(|_| unchanged(n, file)) {
            if !can_copy || !archive.reuse(old, n, file.size, &mut buffer)? {
                stream_member(old, n, file.size, &scratch, &mut buffer, cancel)?;
                archive.add(&scratch, n)?;
                bytes(candidate)?;
            }
            continue;
        }
        let staged = under(&paths.staging, &file.path);
        if source.is_none()
            && req.kind == crate::contract::OperationKind::Update
            && !staged.exists()
        {
            // Inspection hashed this loose member. Verification checks what StormLib actually read.
            let input = crate::install::journal::confined(&paths.root, &file.path)?;
            archive.add(&input, n)?;
        } else {
            archive.add(&staged, n)?;
        }
        bytes(candidate)?;
    }
    if scratch.exists() {
        fs::remove_file(&scratch).map_err(|e| io_error("removing", &scratch, e))?;
    }
    archive.close()?;
    let assembly = assembly_started.elapsed();
    let verification_started = Instant::now();
    progress.packing(target.len() as u64, target.len() as u64, false);
    let receipt = verify(candidate, &target, cancel, progress)?;
    Ok((
        receipt,
        Metrics {
            bytes: receipt.size,
            assembly,
            verification: verification_started.elapsed(),
            method: "repack",
        },
    ))
}

/// Validates that `src` is a regular (non-symlink) file whose size and SHA-256
/// still match `expected`.
fn verify_source_receipt(
    src: &Path,
    expected: PackedArchive,
    cancel: &AtomicBool,
) -> Result<(), LauncherError> {
    let meta = fs::symlink_metadata(src).map_err(|e| io_error("checking", src, e))?;
    if !meta.is_file() || meta.file_type().is_symlink() {
        return Err(failure("seed MPQ is not a regular file"));
    }
    if meta.len() != expected.size || expected.size >= V1_LIMIT {
        return Err(failure("seed MPQ size differs from its receipt"));
    }
    let (actual_size, actual_sha) = hash_file(src, cancel)?;
    if actual_size != expected.size || &actual_sha != expected.sha256.as_bytes() {
        return Err(failure("seed MPQ bytes changed or differ from its receipt"));
    }
    Ok(())
}

/// Builds a fresh independent MPQ at `candidate` by copying raw compressed
/// sectors directly from the read-only verified `seed_mpq.path` via
/// `CopyPackedMember`, adding only the differing members listed in
/// `seed_mpq.replace`, and verifying every member and hash of the result
/// against `req.release` (#366).
///
/// Never opens `seed_mpq.path` for write and never opens a >2 GiB v1 archive
/// read-write (avoiding StormLib's `MPQ_FLAG_MALFORMED` -> `MPQ_FLAG_READ_ONLY`
/// downgrade and 256 KiB `(listfile)` cap).
pub(super) fn patch(
    req: &super::Request,
    paths: &super::Paths,
    seed_mpq: &SeedMpq,
    candidate: &Path,
    cancel: &AtomicBool,
    host: &dyn Host,
    progress: &dyn crate::contract::FaultInjector,
) -> Result<(PackedArchive, Metrics), LauncherError> {
    let assembly_started = Instant::now();
    check_cancel(cancel)?;
    progress.packing(0, 0, false);
    let target: Vec<_> = members(req.release).collect();
    let freespace = host
        .free_space(&paths.staging)
        .map_err(|e| io_error("measuring free space", &paths.staging, e))?;
    // Allow the single-member streaming fallback one uncompressed member of scratch.
    let scratch_size = target.iter().map(|(_, f)| f.size).max().unwrap_or_default();
    if freespace < V1_LIMIT.saturating_add(scratch_size) {
        return Err(LauncherError::new(
            ErrorCode::InsufficientSpace,
            "not enough staging space for the copied MPQ",
        ));
    }
    verify_source_receipt(&seed_mpq.path, seed_mpq.receipt, cancel)?;
    let old = open_checked_archive(&seed_mpq.path, &target)?;
    // Reserve empty hash slots so misses for unmodified game assets stay cheap.
    let capacity = u32::try_from(2 * (target.len() + 2)).map_err(|e| failure(e.to_string()))?;
    let replace: BTreeSet<String> = seed_mpq
        .replace
        .iter()
        .filter_map(|rel| entry(rel.as_str()).map(str::to_ascii_lowercase))
        .collect();
    let archive = Archive::create(candidate, capacity)?;
    let scratch = candidate.with_extension("member");
    let mut buffer = vec![0; 1024 * 1024];
    for (index, (n, file)) in target.iter().enumerate() {
        progress.packing(index as u64, target.len() as u64, false);
        check_cancel(cancel)?;
        if !replace.contains(&n.to_ascii_lowercase()) {
            if !archive.reuse(&old, n, file.size, &mut buffer)? {
                stream_member(&old, n, file.size, &scratch, &mut buffer, cancel)?;
                archive.add(&scratch, n)?;
                bytes(candidate)?;
            }
            continue;
        }
        let input = under(&paths.staging, &file.path);
        archive.add(&input, n)?;
        bytes(candidate)?;
    }
    if scratch.exists() {
        fs::remove_file(&scratch).map_err(|e| io_error("removing", &scratch, e))?;
    }
    archive.close()?;
    old.close()?;
    let assembly = assembly_started.elapsed();
    let verification_started = Instant::now();
    progress.packing(target.len() as u64, target.len() as u64, false);
    let receipt = verify(candidate, &target, cancel, progress)?;
    Ok((
        receipt,
        Metrics {
            bytes: receipt.size,
            assembly,
            verification: verification_started.elapsed(),
            method: "copy-and-patch",
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn v1_header_must_represent_the_entire_physical_archive() {
        let mut header = [0; 32];
        header[..4].copy_from_slice(b"MPQ\x1a");
        header[4..8].copy_from_slice(&32u32.to_le_bytes());
        header[8..12].copy_from_slice(&1024u32.to_le_bytes());
        assert!(header_matches(&header, 1024));
        assert!(!header_matches(&header, V1_LIMIT + 1024));
        assert!(!header_matches(&header, 1025));
        header[12] = 3;
        assert!(!header_matches(&header, 1024));
    }

    #[test]
    fn copies_compressed_sectors_and_streams_unsupported_entries() {
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("input");
        let source = dir.path().join("source.mpq");
        let candidate = dir.path().join("candidate.mpq");
        let payload = b"multi-sector payload".repeat(4096);
        let size = payload.len() as u64;
        fs::write(&input, &payload).unwrap();
        let archive = Archive::create(&source, 8).unwrap();
        archive.add(&input, "data/keep").unwrap();
        // SAFETY: create a stored (uncompressed) entry in this test archive.
        assert!(unsafe {
            SFileAddFileEx(
                archive.0,
                wide(&input).as_ptr(),
                name("data/stored").as_ptr(),
                0,
                0,
                0,
            )
        });
        archive.add(&input, "data/retired").unwrap();
        archive.close().unwrap();
        let before = fs::read(&source).unwrap();
        let old = Archive::open(&source).unwrap();
        assert!(old.load_attributes());
        let archive = Archive::create(&candidate, 8).unwrap();
        let cancel = AtomicBool::new(false);
        let mut buf = [0; 137];
        assert!(archive
            .reuse(&old, "data/keep", size + 1, &mut buf)
            .is_err());
        assert!(archive.reuse(&old, "data/keep", size, &mut buf).unwrap());
        assert!(!archive.reuse(&old, "data/stored", size, &mut buf).unwrap());
        let scratch = dir.path().join("scratch");
        stream_member(&old, "data/stored", size, &scratch, &mut buf, &cancel).unwrap();
        archive.add(&scratch, "data/stored").unwrap();
        archive.close().unwrap();
        old.close().unwrap();
        assert_eq!(fs::read(&source).unwrap(), before);

        // The first sector table ends with the compressed member's full length.
        let last = 32 + payload.len().div_ceil(4096) * 4;
        let len = u32::from_le_bytes(before[last..last + 4].try_into().unwrap()) as usize;
        assert!(len > buf.len() && len < payload.len());
        assert_eq!(
            &before[32..32 + len],
            &fs::read(&candidate).unwrap()[32..32 + len]
        );
        let mut file = ExpectedFile {
            path: crate::contract::RelativePath::new("data/keep").unwrap(),
            size,
            sha256: Sha256Digest::from_bytes(Sha256::digest(&payload).into()).unwrap(),
        };
        let check = |f: &ExpectedFile| {
            verify(
                &candidate,
                &[("data/keep", f), ("data/stored", f)],
                &cancel,
                &crate::contract::NoFaults,
            )
        };
        check(&file).unwrap();
        cancel.store(true, Ordering::Relaxed);
        assert_eq!(check(&file).unwrap_err().code, ErrorCode::Cancelled);
        cancel.store(false, Ordering::Relaxed);
        file.sha256 = Sha256Digest::from_bytes([1; 32]).unwrap();
        assert!(check(&file).unwrap_err().message.contains("SHA-256"));
    }

    #[test]
    fn patch_copies_independently_updates_only_modinfo_and_verifies() {
        let dir = tempfile::tempdir().unwrap();
        let source_root = dir.path().join("PD2Resurrected");
        let target_root = dir.path().join("PD2RLeague");
        let staging = dir.path().join("staging");
        fs::create_dir_all(&source_root).unwrap();
        fs::create_dir_all(&target_root).unwrap();
        fs::create_dir_all(staging.join("PD2RLeague.mpq")).unwrap();

        let std_modinfo = br#"{"name": "PD2Resurrected", "savepath": "PD2Resurrected/"}"#;
        let alpha_modinfo = crate::alpha::ALPHA_MODINFO;
        let keep_data = b"preserved multi-sector asset ".repeat(2048);

        let std_modinfo_file = dir.path().join("std_modinfo.json");
        let keep_file = dir.path().join("keep.bin");
        fs::write(&std_modinfo_file, std_modinfo).unwrap();
        fs::write(&keep_file, &keep_data).unwrap();
        fs::write(staging.join("PD2RLeague.mpq/modinfo.json"), alpha_modinfo).unwrap();

        let source_mpq = source_root.join("PD2Resurrected.mpq");
        let archive = Archive::create(&source_mpq, 8).unwrap();
        archive.add(&std_modinfo_file, "modinfo.json").unwrap();
        archive.add(&keep_file, "data/keep.bin").unwrap();
        archive.close().unwrap();

        let source_bytes_before = fs::read(&source_mpq).unwrap();
        let (src_size, src_sha) = hash_file(&source_mpq, &AtomicBool::new(false)).unwrap();
        let receipt = PackedArchive {
            size: src_size,
            sha256: Sha256Digest::from_bytes(src_sha).unwrap(),
        };

        let digest_of = |b: &[u8]| Sha256Digest::from_bytes(Sha256::digest(b).into()).unwrap();
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../fixtures/catalog/valid/release-manifest.json");
        let mut target_manifest =
            crate::catalog::ReleaseManifest::parse(&fs::read(fixture).unwrap()).unwrap();
        target_manifest.product_id = crate::contract::ProductId("pd2r-alpha".into());
        target_manifest.release_id = "pd2r-alpha-0.8.1".into();
        target_manifest.display_version = "0.8.1".into();
        target_manifest.install_root =
            crate::contract::RelativePath::new("mods/PD2RLeague").unwrap();
        target_manifest.inventory = crate::contract::ExpectedInventory::new(
            vec![
                ExpectedFile {
                    path: crate::contract::RelativePath::new("PD2RLeague.mpq/modinfo.json")
                        .unwrap(),
                    size: alpha_modinfo.len() as u64,
                    sha256: digest_of(alpha_modinfo),
                },
                ExpectedFile {
                    path: crate::contract::RelativePath::new("PD2RLeague.mpq/data/keep.bin")
                        .unwrap(),
                    size: keep_data.len() as u64,
                    sha256: digest_of(&keep_data),
                },
            ],
            vec![],
        )
        .unwrap();

        struct Plenty;
        impl Host for Plenty {
            fn free_space(&self, _: &Path) -> io::Result<u64> {
                Ok(u64::MAX)
            }
            fn processes_using(&self, _: &[std::path::PathBuf]) -> Vec<String> {
                Vec::new()
            }
        }

        let paths = crate::install::journal::Paths {
            root: target_root.clone(),
            staging: staging.clone(),
            backup: dir.path().join("backup"),
            archive: dir.path().join("archive.7z"),
            clean_backup: None,
        };
        let req = crate::install::plan::Request {
            kind: crate::contract::OperationKind::Install,
            d2r: dir.path(),
            release: &target_manifest,
            release_sha256: digest_of(b"manifest"),
            installed: None,
            earlier: &[],
            consent_clean_install: false,
        };
        let seed_mpq = SeedMpq {
            path: source_mpq.clone(),
            receipt,
            replace: vec![
                crate::contract::RelativePath::new("PD2RLeague.mpq/modinfo.json").unwrap(),
            ],
            deferred: ["PD2RLEAGUE.MPQ/DATA/KEEP.BIN".to_owned()]
                .into_iter()
                .collect(),
        };
        let candidate = dir.path().join("candidate.mpq");
        let cancel = AtomicBool::new(false);

        // Cancel before copy leaves source untouched and produces no candidate.
        cancel.store(true, Ordering::Relaxed);
        let err = patch(
            &req,
            &paths,
            &seed_mpq,
            &candidate,
            &cancel,
            &Plenty,
            &crate::contract::NoFaults,
        )
        .unwrap_err();
        assert_eq!(err.code, ErrorCode::Cancelled);
        assert!(!candidate.exists());
        assert_eq!(fs::read(&source_mpq).unwrap(), source_bytes_before);

        // Receipt mismatch fails cleanly without modifying source.
        cancel.store(false, Ordering::Relaxed);
        let mut bad_seed = seed_mpq.clone();
        bad_seed.receipt.sha256 = Sha256Digest::from_bytes([9; 32]).unwrap();
        let bad_candidate = dir.path().join("bad_candidate.mpq");
        assert!(patch(
            &req,
            &paths,
            &bad_seed,
            &bad_candidate,
            &cancel,
            &Plenty,
            &crate::contract::NoFaults,
        )
        .is_err());
        assert_eq!(fs::read(&source_mpq).unwrap(), source_bytes_before);

        // Valid fast path produces a verified MPQ with updated modinfo and preserved data.
        let (patched_receipt, metrics) = patch(
            &req,
            &paths,
            &seed_mpq,
            &candidate,
            &cancel,
            &Plenty,
            &crate::contract::NoFaults,
        )
        .unwrap();
        assert_eq!(metrics.method, "copy-and-patch");
        assert_eq!(
            read_member(&candidate, "modinfo.json").unwrap(),
            alpha_modinfo
        );
        assert_eq!(read_member(&candidate, "data/keep.bin").unwrap(), keep_data);
        let (cand_size, cand_sha) = hash_file(&candidate, &cancel).unwrap();
        assert_eq!(patched_receipt.size, cand_size);
        assert_eq!(patched_receipt.sha256.as_bytes(), &cand_sha);

        // Mutation isolation: mutating candidate must not affect source MPQ.
        let mut mutated = fs::read(&candidate).unwrap();
        *mutated.last_mut().unwrap() ^= 0xff;
        fs::write(&candidate, &mutated).unwrap();
        assert_eq!(fs::read(&source_mpq).unwrap(), source_bytes_before);
    }

    #[test]
    #[ignore = "explicit >2 GiB proof exercising high-offset v1 tables and >256 KiB listfile"]
    fn proof_over_2gib_copy_and_patch() {
        let big_count: usize = std::env::var("PROOF_BIG_COUNT")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(280);
        let big_size: usize = std::env::var("PROOF_BIG_SIZE")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(8 * 1024 * 1024);
        let tiny_count: usize = std::env::var("PROOF_TINY_COUNT")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(9_000);

        let dir = tempfile::tempdir().unwrap();
        let source_root = dir.path().join("PD2Resurrected");
        let target_root = dir.path().join("PD2RLeague");
        let staging = dir.path().join("staging");
        let staging_mpq = staging.join("PD2RLeague.mpq");
        fs::create_dir_all(&source_root).unwrap();
        fs::create_dir_all(&target_root).unwrap();
        fs::create_dir_all(staging_mpq.join("data/global/excel")).unwrap();

        let std_modinfo = br#"{"name": "PD2Resurrected", "savepath": "PD2Resurrected/"}"#;
        let alpha_modinfo = crate::alpha::ALPHA_MODINFO;
        let std_modinfo_file = dir.path().join("std_modinfo.json");
        fs::write(&std_modinfo_file, std_modinfo).unwrap();
        fs::write(staging_mpq.join("modinfo.json"), alpha_modinfo).unwrap();

        let total_members = 1 + big_count + tiny_count;
        let source_mpq = source_root.join("PD2Resurrected.mpq");
        let archive = Archive::create(&source_mpq, (2 * (total_members + 4)) as u32).unwrap();
        archive.add(&std_modinfo_file, "modinfo.json").unwrap();

        let digest_of = |b: &[u8]| Sha256Digest::from_bytes(Sha256::digest(b).into()).unwrap();
        let mut files = vec![ExpectedFile {
            path: crate::contract::RelativePath::new("PD2RLeague.mpq/modinfo.json").unwrap(),
            size: alpha_modinfo.len() as u64,
            sha256: digest_of(alpha_modinfo),
        }];

        // Generate incompressible pseudo-random blobs via splitmix64 so physical
        // archive size and table offsets genuinely exceed 0x8000_0000 (2 GiB).
        let scratch_file = dir.path().join("blob.bin");
        let mut buf = vec![0u8; big_size];
        let mut state: u64 = 0x9e37_79b9_7f4a_7c15;
        let build_started = Instant::now();
        for i in 0..big_count {
            for chunk in buf.chunks_exact_mut(8) {
                state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
                let mut z = state;
                z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
                z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
                z ^= z >> 31;
                chunk.copy_from_slice(&z.to_le_bytes());
            }
            fs::write(&scratch_file, &buf).unwrap();
            let rel = format!("data/blob_{i:04}.bin");
            archive.add(&scratch_file, &rel).unwrap();
            files.push(ExpectedFile {
                path: crate::contract::RelativePath::new(format!("PD2RLeague.mpq/{rel}")).unwrap(),
                size: buf.len() as u64,
                sha256: digest_of(&buf),
            });
        }
        for i in 0..tiny_count {
            let rel = format!("data/global/excel/entry_{i:05}.txt");
            let data = format!("entry={i}\n");
            fs::write(&scratch_file, data.as_bytes()).unwrap();
            archive.add(&scratch_file, &rel).unwrap();
            files.push(ExpectedFile {
                path: crate::contract::RelativePath::new(format!("PD2RLeague.mpq/{rel}")).unwrap(),
                size: data.len() as u64,
                sha256: digest_of(data.as_bytes()),
            });
        }
        let _ = fs::remove_file(&scratch_file);
        archive.close().unwrap();
        let seed_build_s = build_started.elapsed().as_secs_f64();

        let read_header_tables = |p: &Path| -> (u64, u32, u32) {
            let sz = fs::metadata(p).unwrap().len();
            let mut hdr = [0u8; 32];
            File::open(p).unwrap().read_exact(&mut hdr).unwrap();
            assert!(header_matches(&hdr, sz));
            let hash_pos = u32::from_le_bytes(hdr[16..20].try_into().unwrap());
            let block_pos = u32::from_le_bytes(hdr[20..24].try_into().unwrap());
            (sz, hash_pos, block_pos)
        };
        let (src_len, src_hash_pos, src_block_pos) = read_header_tables(&source_mpq);
        assert!(
            src_len > 0x8000_0000,
            "source MPQ must exceed 2 GiB: {src_len}"
        );
        assert!(
            src_hash_pos >= 0x8000_0000,
            "source hash table must sit above 2 GiB: {src_hash_pos:#x}"
        );
        assert!(
            src_block_pos >= 0x8000_0000,
            "source block table must sit above 2 GiB: {src_block_pos:#x}"
        );

        let src_check = Archive::open(&source_mpq).unwrap();
        let src_list_size = src_check.member("(listfile)").unwrap().size().unwrap();
        src_check.close().unwrap();
        assert!(
            src_list_size > 256 * 1024,
            "source (listfile) must exceed StormLib's 256 KiB cap: {src_list_size}"
        );

        let cancel = AtomicBool::new(false);
        let (src_size, src_sha_before) = hash_file(&source_mpq, &cancel).unwrap();
        let receipt = PackedArchive {
            size: src_size,
            sha256: Sha256Digest::from_bytes(src_sha_before).unwrap(),
        };

        let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../fixtures/catalog/valid/release-manifest.json");
        let mut target_manifest =
            crate::catalog::ReleaseManifest::parse(&fs::read(fixture).unwrap()).unwrap();
        target_manifest.product_id = crate::contract::ProductId("pd2r-alpha".into());
        target_manifest.release_id = "pd2r-alpha-proof".into();
        target_manifest.display_version = "0.9.0-alpha".into();
        target_manifest.install_root =
            crate::contract::RelativePath::new("mods/PD2RLeague").unwrap();
        target_manifest.inventory = crate::contract::ExpectedInventory::new(files, vec![]).unwrap();

        struct Plenty;
        impl Host for Plenty {
            fn free_space(&self, _: &Path) -> io::Result<u64> {
                Ok(u64::MAX)
            }
            fn processes_using(&self, _: &[std::path::PathBuf]) -> Vec<String> {
                Vec::new()
            }
        }
        let paths = crate::install::journal::Paths {
            root: target_root,
            staging,
            backup: dir.path().join("backup"),
            archive: dir.path().join("archive.7z"),
            clean_backup: None,
        };
        let req = crate::install::plan::Request {
            kind: crate::contract::OperationKind::Install,
            d2r: dir.path(),
            release: &target_manifest,
            release_sha256: digest_of(b"proof"),
            installed: None,
            earlier: &[],
            consent_clean_install: false,
        };
        let seed_mpq = SeedMpq {
            path: source_mpq.clone(),
            receipt,
            replace: vec![
                crate::contract::RelativePath::new("PD2RLeague.mpq/modinfo.json").unwrap(),
            ],
            deferred: std::collections::BTreeSet::new(),
        };

        let patched_path = dir.path().join("PD2RLeague.mpq");
        let (patched_receipt, patched_m) = patch(
            &req,
            &paths,
            &seed_mpq,
            &patched_path,
            &cancel,
            &Plenty,
            &crate::contract::NoFaults,
        )
        .unwrap();
        assert_eq!(patched_m.method, "copy-and-patch");

        let (out_len, out_hash_pos, out_block_pos) = read_header_tables(&patched_path);
        assert!(out_len > 0x8000_0000);
        assert!(out_hash_pos >= 0x8000_0000);
        assert!(out_block_pos >= 0x8000_0000);
        assert_eq!(out_len, patched_receipt.size);

        let modinfo = read_member(&patched_path, "modinfo.json").unwrap();
        assert_eq!(modinfo, alpha_modinfo);
        let modinfo_json: serde_json::Value = serde_json::from_slice(&modinfo).unwrap();
        assert_eq!(modinfo_json["name"], "PD2RLeague");
        assert_eq!(modinfo_json["savepath"], "PD2RLeague/");

        // Verify source MPQ is byte-for-byte unchanged and not hard-linked.
        let (src_size_after, src_sha_after) = hash_file(&source_mpq, &cancel).unwrap();
        assert_eq!(src_size_after, src_size);
        assert_eq!(src_sha_after, src_sha_before);
        let links = std::process::Command::new("fsutil")
            .args(["hardlink", "list"])
            .arg(&source_mpq)
            .output()
            .expect("run fsutil hardlink list");
        assert!(links.status.success(), "{links:?}");
        let link_count = String::from_utf8_lossy(&links.stdout)
            .lines()
            .filter(|l| !l.trim().is_empty())
            .count();
        assert_eq!(link_count, 1, "source MPQ must not be hard-linked");

        println!(
            "PROOF_2GIB mode={} members={} listfile={}B seed_build={:.3}s | source={}B hash_pos={:#x} block_pos={:#x} | output={}B hash_pos={:#x} block_pos={:#x} | assembly={:.3}s verify={:.3}s total={:.3}s | source_unchanged=true hardlinks={}",
            patched_m.method,
            total_members,
            src_list_size,
            seed_build_s,
            src_len,
            src_hash_pos,
            src_block_pos,
            out_len,
            out_hash_pos,
            out_block_pos,
            patched_m.assembly.as_secs_f64(),
            patched_m.verification.as_secs_f64(),
            (patched_m.assembly + patched_m.verification).as_secs_f64(),
            link_count,
        );
    }

    #[test]
    #[ignore = "local benchmark comparing copy-and-patch vs full repack"]
    fn benchmark_copy_and_patch_vs_repack() {
        let member_count: usize = std::env::var("BENCH_MEMBERS")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(2_000);
        let member_size: usize = std::env::var("BENCH_MEMBER_SIZE")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(64 * 1024);
        let dir = tempfile::tempdir().unwrap();
        let source_root = dir.path().join("PD2Resurrected");
        let target_root = dir.path().join("PD2RLeague");
        let staging = dir.path().join("staging");
        let staging_mpq = staging.join("PD2RLeague.mpq");
        fs::create_dir_all(&source_root).unwrap();
        fs::create_dir_all(&target_root).unwrap();
        fs::create_dir_all(staging_mpq.join("data")).unwrap();

        let std_modinfo = br#"{"name": "PD2Resurrected", "savepath": "PD2Resurrected/"}"#;
        let alpha_modinfo = crate::alpha::ALPHA_MODINFO;
        let std_modinfo_file = dir.path().join("std_modinfo.json");
        fs::write(&std_modinfo_file, std_modinfo).unwrap();
        fs::write(staging_mpq.join("modinfo.json"), alpha_modinfo).unwrap();

        let source_mpq = source_root.join("PD2Resurrected.mpq");
        let archive = Archive::create(&source_mpq, (2 * (member_count + 4)) as u32).unwrap();
        archive.add(&std_modinfo_file, "modinfo.json").unwrap();

        let digest_of = |b: &[u8]| Sha256Digest::from_bytes(Sha256::digest(b).into()).unwrap();
        let mut files = vec![ExpectedFile {
            path: crate::contract::RelativePath::new("PD2RLeague.mpq/modinfo.json").unwrap(),
            size: alpha_modinfo.len() as u64,
            sha256: digest_of(alpha_modinfo),
        }];
        let mut payload = vec![0u8; member_size];
        for i in 0..member_count {
            // Vary bytes slightly per member so StormLib stores distinct compressed blocks.
            let seed = (i as u32).to_le_bytes();
            for (j, b) in payload.iter_mut().enumerate() {
                *b = seed[j & 3].wrapping_add((j.wrapping_mul(31) ^ i) as u8);
            }
            let rel = format!("data/f{i:05}.bin");
            let file_path = staging_mpq.join(format!("data/f{i:05}.bin"));
            fs::write(&file_path, &payload).unwrap();
            archive.add(&file_path, &rel).unwrap();
            files.push(ExpectedFile {
                path: crate::contract::RelativePath::new(format!("PD2RLeague.mpq/{rel}")).unwrap(),
                size: payload.len() as u64,
                sha256: digest_of(&payload),
            });
        }
        archive.close().unwrap();

        let (src_size, src_sha) = hash_file(&source_mpq, &AtomicBool::new(false)).unwrap();
        let receipt = PackedArchive {
            size: src_size,
            sha256: Sha256Digest::from_bytes(src_sha).unwrap(),
        };

        let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../fixtures/catalog/valid/release-manifest.json");
        let mut target_manifest =
            crate::catalog::ReleaseManifest::parse(&fs::read(fixture).unwrap()).unwrap();
        target_manifest.product_id = crate::contract::ProductId("pd2r-alpha".into());
        target_manifest.release_id = "pd2r-alpha-bench".into();
        target_manifest.display_version = "0.9.0-alpha".into();
        target_manifest.install_root =
            crate::contract::RelativePath::new("mods/PD2RLeague").unwrap();
        target_manifest.inventory = crate::contract::ExpectedInventory::new(files, vec![]).unwrap();

        struct Plenty;
        impl Host for Plenty {
            fn free_space(&self, _: &Path) -> io::Result<u64> {
                Ok(u64::MAX)
            }
            fn processes_using(&self, _: &[std::path::PathBuf]) -> Vec<String> {
                Vec::new()
            }
        }
        let paths = crate::install::journal::Paths {
            root: target_root,
            staging,
            backup: dir.path().join("backup"),
            archive: dir.path().join("archive.7z"),
            clean_backup: None,
        };
        let req = crate::install::plan::Request {
            kind: crate::contract::OperationKind::Install,
            d2r: dir.path(),
            release: &target_manifest,
            release_sha256: digest_of(b"bench"),
            installed: None,
            earlier: &[],
            consent_clean_install: false,
        };
        let seed_mpq = SeedMpq {
            path: source_mpq,
            receipt,
            replace: vec![
                crate::contract::RelativePath::new("PD2RLeague.mpq/modinfo.json").unwrap(),
            ],
            deferred: std::collections::BTreeSet::new(),
        };
        let cancel = AtomicBool::new(false);

        let patched_path = dir.path().join("patched.mpq");
        let (patched_receipt, patched_m) = patch(
            &req,
            &paths,
            &seed_mpq,
            &patched_path,
            &cancel,
            &Plenty,
            &crate::contract::NoFaults,
        )
        .unwrap();

        let repacked_path = dir.path().join("repacked.mpq");
        let (repacked_receipt, repacked_m) = build(
            &req,
            &paths,
            None,
            &repacked_path,
            &cancel,
            &Plenty,
            &crate::contract::NoFaults,
        )
        .unwrap();

        println!(
            "BENCH members={} logical={}B source_mpq={}B | copy-and-patch: mpq={}B assembly={:.3}s verify={:.3}s | repack: mpq={}B assembly={:.3}s verify={:.3}s",
            member_count + 1,
            (member_count * member_size) + alpha_modinfo.len(),
            src_size,
            patched_receipt.size,
            patched_m.assembly.as_secs_f64(),
            patched_m.verification.as_secs_f64(),
            repacked_receipt.size,
            repacked_m.assembly.as_secs_f64(),
            repacked_m.verification.as_secs_f64(),
        );
    }
}

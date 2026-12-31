//! The installed-file record (#300): for one product root, the SHA-256 of each
//! release file the launcher hashed, with the size and modified time the file had
//! while it was hashed. A plan takes a file whose size and modified time still
//! match at its recorded hash without reading it, as Steam and Battle.net do; any
//! other file is hashed. Repair ignores the record.
//!
//! The record is an optimisation only. Each entry is what the file held when it
//! was hashed; a missing, unreadable or foreign record (another product root,
//! release or manifest) is no record, and the next plan hashes every file. The
//! launcher drops the record before it moves the first file of an operation and
//! writes a fresh one from the live verification after the commit, so a rollback
//! or a crash leaves no record rather than a stale one.

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};

use super::journal::io_error;
use crate::contract::{LauncherError, Sha256Digest};
use crate::state::InstalledRelease;

const SCHEMA: u32 = 1;

/// Size and modified time (nanoseconds since the Unix epoch) of a regular file.
pub(crate) type Stamp = (u64, u64);

/// Folded relative path -> the stamp a file had while it hashed to the digest.
pub(crate) type Stamps = BTreeMap<String, (Stamp, [u8; 32])>;

/// Which install a record describes; all of it must match for the record to count.
#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Owner {
    product_root: String,
    release_id: String,
    manifest_sha256: Sha256Digest,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct FileRecord {
    schema_version: u32,
    owner: Owner,
    /// Folded path -> [size, modified ns, SHA-256].
    files: BTreeMap<String, (u64, u64, Sha256Digest)>,
}

fn owner(product_root: &Path, installed: &InstalledRelease) -> Owner {
    Owner {
        product_root: crate::game::detect::same_folder_key(product_root),
        release_id: installed.release_id.clone(),
        manifest_sha256: installed.manifest_sha256,
    }
}

/// The stamp of a regular file, or `None` when its time cannot be read.
/// How much older than the start of its hash a file's modified time must be for
/// the record to vouch for it (git's racy-time rule). Coarse clocks (FAT32's 2 s,
/// network shares) could otherwise hide a same-size write right after the hash.
const RACY_NS: u64 = 3_000_000_000;

/// Now, in nanoseconds since the epoch, as [`stamp`] counts.
pub(crate) fn now_ns() -> u64 {
    let since = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    since.map_or(0, |d| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX))
}

/// Whether a file stamped `s` and hashed from `started` (ns) may be recorded.
pub(crate) fn settled(s: Stamp, started: u64) -> bool {
    crate::install::download::record_fresh() || s.1.saturating_add(RACY_NS) <= started
}

pub(crate) fn stamp(meta: &std::fs::Metadata) -> Option<Stamp> {
    let t = meta.modified().ok()?;
    let ns = t.duration_since(std::time::UNIX_EPOCH).ok()?.as_nanos();
    Some((meta.len(), u64::try_from(ns).ok()?))
}

/// The record at `path`, only when it describes `installed` in `product_root`.
/// Anything else, including a file that cannot be read or parsed, is `None`.
pub(crate) fn load(
    path: &Path,
    product_root: &Path,
    installed: &InstalledRelease,
) -> Option<Stamps> {
    let bytes = std::fs::read(path).ok()?;
    let r: FileRecord = serde_json::from_slice(&bytes).ok()?;
    if r.schema_version != SCHEMA || r.owner != owner(product_root, installed) {
        return None;
    }
    let files = r.files.into_iter();
    Some(
        files
            .map(|(k, (n, t, h))| (k, ((n, t), *h.as_bytes())))
            .collect(),
    )
}

/// Replaces the record at `path` atomically with `files` for `installed`.
pub(crate) fn save(
    path: &Path,
    product_root: &Path,
    installed: &InstalledRelease,
    files: &Stamps,
) -> Result<(), LauncherError> {
    let record = FileRecord {
        schema_version: SCHEMA,
        owner: owner(product_root, installed),
        files: files
            .iter()
            .filter_map(|(k, ((n, t), h))| {
                Some((k.clone(), (*n, *t, Sha256Digest::from_bytes(*h)?)))
            })
            .collect(),
    };
    let json = serde_json::to_vec(&record)
        .map_err(|e| LauncherError::new(crate::contract::ErrorCode::Internal, e.to_string()))?;
    crate::state::write_atomic(path, &json)
}

/// Removes the record at `path`; no record is not an error.
pub(crate) fn drop_record(path: &Path) -> Result<(), LauncherError> {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(io_error("removing", path, e)),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contract::ProductId;

    fn installed(release: &str) -> InstalledRelease {
        InstalledRelease {
            product_id: ProductId("pd2r".into()),
            release_id: release.into(),
            display_version: "1".into(),
            manifest_sha256: Sha256Digest::from_bytes([7; 32]).unwrap(),
            installed_at: 0,
            verified: true,
            packed_archive: None,
            d2r_location: None,
        }
    }

    #[test]
    fn a_record_counts_only_for_its_own_root_and_release_and_never_when_corrupt() {
        let dir = tempfile::tempdir().unwrap();
        let (path, root) = (dir.path().join("r.json"), dir.path().join("PD2R"));
        let files = Stamps::from([("A.TXT".into(), ((3, 9), [1; 32]))]);
        assert!(load(&path, &root, &installed("a")).is_none(), "no record");
        save(&path, &root, &installed("a"), &files).unwrap();
        assert_eq!(load(&path, &root, &installed("a")), Some(files));
        assert!(
            load(&path, &root, &installed("b")).is_none(),
            "other release"
        );
        assert!(load(&path, &dir.path().join("X"), &installed("a")).is_none());
        let mut other = installed("a");
        other.manifest_sha256 = Sha256Digest::from_bytes([8; 32]).unwrap();
        assert!(load(&path, &root, &other).is_none(), "other manifest");
        std::fs::write(&path, b"{not json").unwrap();
        assert!(load(&path, &root, &installed("a")).is_none(), "corrupt");
        drop_record(&path).unwrap();
        drop_record(&path).unwrap();
        assert!(!path.exists());
    }
}

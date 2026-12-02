//! Paths Install derives from a guarded product root.
//!
//! Staging, backup, clean-install backup and the downloaded archive are siblings of
//! the product root (see [`crate::contract::Boundary`]), so they sit on the root's
//! filesystem and activation can rename instead of copy. They exist only through a
//! [`WriteGuard`], so nothing here can point next to a real D2R installation.

use std::path::{Path, PathBuf};

use super::journal::{clean_backup_path, journal_path, progress_path, sibling};
use super::lock::lock_path;
use crate::catalog::Archive;
use crate::contract::{ErrorCode, LauncherError, RelativePath, WriteGuard};
use crate::game::detect::same_folder_key;

/// The transaction's sibling paths of one guarded product root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransactionPaths {
    staging: PathBuf,
    backup: PathBuf,
    clean_install_backup: PathBuf,
    archive: PathBuf,
    download_partial: PathBuf,
    packs: PathBuf,
}

impl TransactionPaths {
    pub fn of(guard: &WriteGuard) -> Self {
        Self::for_root(guard.root())
    }

    fn for_root(root: &Path) -> Self {
        Self {
            staging: sibling(root, ".resurrected-staging"),
            backup: sibling(root, ".resurrected-backup"),
            clean_install_backup: sibling(root, ".resurrected-clean-install-backup"),
            // Same name as the journal's archive path, so `CleanedUp` removes it.
            archive: sibling(root, ".resurrected-archive"),
            download_partial: sibling(root, ".resurrected-download.partial"),
            packs: pack_cache(root),
        }
    }

    /// Isolated staging `S`, where the archive is extracted.
    pub fn staging(&self) -> &Path {
        &self.staging
    }

    /// Recovery copy `B` of the replaced live entries.
    pub fn backup(&self) -> &Path {
        &self.backup
    }

    /// Labelled clean-install backup `K`; never silently deleted.
    pub fn clean_install_backup(&self) -> &Path {
        &self.clean_install_backup
    }

    /// The complete, verified release archive.
    pub fn archive(&self) -> &Path {
        &self.archive
    }

    /// An archive still being downloaded. Never trusted; a retry restarts it.
    pub fn download_partial(&self) -> &Path {
        &self.download_partial
    }

    /// Schema 4: verified pack archives, kept across a failed or interrupted
    /// operation (outside the journal) so a retry downloads only the packs it lacks,
    /// and removed after the next committed operation. Also holds `unpack/`, where
    /// one pack at a time is extracted before it is merged into staging.
    pub fn packs(&self) -> &Path {
        &self.packs
    }

    /// Where pack `archive` is kept in [`Self::packs`], named by its SHA-256.
    pub fn pack(&self, archive: &Archive) -> PathBuf {
        cached_pack(&self.packs, archive)
    }
}

/// [`TransactionPaths::packs`] of the product root `root`, for inspection, which
/// has no guard yet.
pub fn pack_cache(root: &Path) -> PathBuf {
    sibling(root, ".resurrected-packs")
}

/// Product roots share a parent with their transaction paths.
pub(crate) fn conflicting_roots(a: &Path, b: &Path) -> bool {
    if same_folder_key(a) == same_folder_key(b) {
        return true;
    }
    let (Some(parent_a), Some(parent_b)) = (a.parent(), b.parent()) else {
        return false;
    };
    if same_folder_key(parent_a) != same_folder_key(parent_b) {
        return false;
    }
    let name = |p: &Path| {
        p.file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_uppercase()
    };
    let claims = |root: &Path, other: &Path| {
        let paths = TransactionPaths::for_root(root);
        let journal = journal_path(root);
        let progress = progress_path(root);
        let candidate = name(other);
        let backup = name(&clean_backup_path(root, 0));
        let is_labelled_backup = candidate
            .strip_prefix(backup.trim_end_matches('0'))
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
        is_labelled_backup
            || [
                root,
                &paths.staging,
                &paths.backup,
                &paths.clean_install_backup,
                &paths.archive,
                &paths.download_partial,
                &paths.packs,
                &lock_path(root),
                &journal,
                &progress,
                &sibling(&journal, ".tmp"),
                &sibling(&progress, ".tmp"),
            ]
            .into_iter()
            .any(|p| name(p) == candidate)
    };
    claims(a, b) || claims(b, a)
}

/// `archive`'s file in the pack cache `cache`.
pub fn cached_pack(cache: &Path, archive: &Archive) -> PathBuf {
    cache.join(format!("{}.7z", archive.sha256))
}

/// A Windows symlink, junction or other reparse point (or a Unix symlink). Same
/// rule as the write guard's, which is pinned by the slice 3 gate (#61).
fn is_link(meta: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return true;
        }
    }
    meta.file_type().is_symlink()
}

/// Whether the pack cache `cache` exists as a real folder. A link, junction or
/// file there is refused: the launcher never writes through it.
pub fn pack_cache_exists(cache: &Path) -> Result<bool, LauncherError> {
    sibling_exists(cache, true)
}

/// Whether `path` (a sibling, or a pack in the cache) exists as a real folder
/// (`dir`) or a regular file.
/// A link, junction or the other kind there is refused, as for the pack cache.
pub(crate) fn sibling_exists(path: &Path, dir: bool) -> Result<bool, LauncherError> {
    match std::fs::symlink_metadata(path) {
        Err(_) => Ok(false),
        Ok(meta) if !is_link(&meta) && (if dir { meta.is_dir() } else { meta.is_file() }) => {
            Ok(true)
        }
        Ok(_) => Err(LauncherError::new(
            ErrorCode::ProductRootNotDisposable,
            format!(
                "{} is a link or not a {}; remove it and try again",
                path.display(),
                if dir { "folder" } else { "file" }
            ),
        )),
    }
}

impl TransactionPaths {
    /// Refuses a link, junction or wrong kind of entry at staging, backup, archive
    /// or partial download (#298). A real leftover is the transaction's to refuse.
    pub fn refuse_links(&self) -> Result<(), LauncherError> {
        for dir in [&self.staging, &self.backup, &self.clean_install_backup] {
            sibling_exists(dir, true)?;
        }
        for file in [&self.archive, &self.download_partial] {
            sibling_exists(file, false)?;
        }
        Ok(())
    }
}

/// `rel` under `root`, with `/` turned into path components.
pub fn under(root: &Path, rel: &RelativePath) -> PathBuf {
    rel.as_str()
        .split('/')
        .fold(root.to_path_buf(), |p, c| p.join(c))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contract::DISPOSABLE_SENTINEL;

    #[test]
    fn transaction_paths_are_siblings_of_the_product_root() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("Product");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join(DISPOSABLE_SENTINEL), b"").unwrap();
        let guard = WriteGuard::check(&root).unwrap();
        let paths = TransactionPaths::of(&guard);
        for p in [
            paths.staging(),
            paths.backup(),
            paths.clean_install_backup(),
            paths.archive(),
            paths.download_partial(),
            paths.packs(),
        ] {
            assert_eq!(p.parent(), guard.root().parent());
            assert_ne!(p, guard.root());
        }
        let rel = RelativePath::new("data/global/x.txt").unwrap();
        assert_eq!(
            under(guard.root(), &rel),
            guard.root().join("data").join("global").join("x.txt")
        );
    }
}

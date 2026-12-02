//! Shared State cache for exact, verified file-list bytes.

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard};

use crate::catalog::{FileListPack, FileListRef, Pack};
use crate::contract::{ErrorCode, LauncherError, Sha256Digest};
use crate::game::detect::is_link;
use crate::install::download::{Downloader, Expect};

use super::file;

pub(crate) struct FileListCache {
    dir: PathBuf,
    access: Mutex<()>,
}

impl FileListCache {
    pub(super) fn new(state: &Path) -> Self {
        Self {
            dir: state.join("file-lists"),
            access: Mutex::new(()),
        }
    }

    fn access(&self) -> MutexGuard<'_, ()> {
        self.access.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn path(&self, sha256: &Sha256Digest) -> PathBuf {
        self.dir.join(format!("{sha256}.json"))
    }

    // Also reject a reparse point in a parent of this cache directory.
    fn safe_dir(&self) -> io::Result<bool> {
        let mut exists = true;
        for ancestor in self.dir.ancestors() {
            match fs::symlink_metadata(ancestor) {
                Ok(m) if m.is_dir() && !is_link(&m) => {}
                Ok(_) => return Err(io::Error::other("unsafe file-list cache folder")),
                Err(e) if e.kind() == io::ErrorKind::NotFound => exists = false,
                Err(e) => return Err(e),
            }
        }
        Ok(exists)
    }

    fn read(&self, pin: &FileListRef) -> Option<Vec<u8>> {
        let _lock = self.access();
        if !self.safe_dir().ok()? {
            return None;
        }
        let path = self.path(&pin.sha256);
        let meta = fs::symlink_metadata(&path).ok()?;
        if !meta.is_file() || is_link(&meta) || meta.len() != pin.size {
            return None;
        }
        let mut options = File::options();
        options.read(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            const OPEN_REPARSE_POINT: u32 = 0x0020_0000;
            options.custom_flags(OPEN_REPARSE_POINT);
        }
        let f = options.open(path).ok()?;
        if !f.metadata().is_ok_and(|m| m.is_file() && !is_link(&m)) {
            return None;
        }
        let mut bytes = Vec::new();
        f.take(pin.size + 1).read_to_end(&mut bytes).ok()?;
        Some(bytes)
    }

    fn store(&self, pin: &FileListRef, bytes: &[u8]) -> io::Result<()> {
        let _lock = self.access();
        if !self.safe_dir()? {
            fs::create_dir_all(&self.dir)?;
            self.safe_dir()?;
        }
        let path = self.path(&pin.sha256);
        if fs::symlink_metadata(&path).is_ok_and(|m| !m.is_file() || is_link(&m)) {
            return Err(io::Error::other("unsafe file-list cache entry"));
        }
        // Reuse the State writer that creates a unique temp file exclusively.
        file::write_export(&path, bytes).map_err(|e| io::Error::other(e.message))
    }

    pub(crate) fn load(
        &self,
        pack: &FileListPack,
        downloader: Option<&Downloader>,
        cancel: &AtomicBool,
    ) -> Result<Pack, LauncherError> {
        if cancel.load(Ordering::Relaxed) {
            return Err(LauncherError::new(
                ErrorCode::Cancelled,
                "cancelled by the user",
            ));
        }
        if let Some(bytes) = self.read(&pack.list) {
            match pack.verify(&bytes) {
                Err(e) if e.code == ErrorCode::VerificationFailed => {}
                result => return result,
            }
        }
        let pin = &pack.list;
        let Some(downloader) = downloader else {
            return Err(LauncherError::new(
                ErrorCode::DownloadFailed,
                format!("verified file list {} is not cached", pin.asset_name()),
            ));
        };
        let (bytes, _) = downloader.fetch_bytes(
            &pin.url,
            Expect::Exact {
                size: pin.size,
                sha256: &pin.sha256,
            },
            cancel,
        )?;
        let verified = pack.verify(&bytes)?;
        // A State write failure must not make already verified bytes unusable.
        let _ = self.store(pin, &bytes);
        Ok(verified)
    }

    pub(crate) fn exists(&self) -> bool {
        self.safe_dir().unwrap_or(false)
    }

    pub(crate) fn prune(&self, retained: &HashSet<Sha256Digest>) {
        let _lock = self.access();
        if !self.safe_dir().unwrap_or(false) {
            return;
        }
        let Ok(entries) = fs::read_dir(&self.dir) else {
            return;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            let remove = if let Some(id) = name.strip_suffix(".json").and_then(|s| s.parse().ok()) {
                !retained.contains(&id)
            } else {
                // State's unique temp names start with the destination filename.
                name.ends_with(".tmp")
                    && name
                        .split_once(".json.")
                        .is_some_and(|(id, _)| id.parse::<Sha256Digest>().is_ok())
            };
            if remove
                && fs::symlink_metadata(entry.path()).is_ok_and(|m| m.is_file() && !is_link(&m))
            {
                let _ = fs::remove_file(entry.path());
            }
        }
    }
}

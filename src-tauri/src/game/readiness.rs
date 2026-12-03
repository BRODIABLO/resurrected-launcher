//! Readiness assessment (#57): game build, loader and installed-release checks
//! against a release manifest's `compatibility`. Writes nothing.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::Mutex;
use std::time::SystemTime;

use super::detect::{is_link, D2R_EXE};
use super::GameHost;
use crate::catalog::ReleaseManifest;
use crate::contract::{
    ErrorCode, GameLocation, LauncherError, Readiness, RunningGame, Sha256Digest,
};
use crate::install::download::hash_file;

/// The loader files whose ProductVersion must be allowed, in check order.
const LOADER_FILES: [&str; 2] = ["D2RLoader.exe", "D2RCore.dll"];

/// Everything [`assess`] needs that it does not read from disk itself. The caller
/// (#60) gathers these fresh for each assessment.
#[derive(Debug, Clone, Copy)]
pub struct Facts<'a> {
    /// The selected location, `None` when none is selected or it failed
    /// [`super::detect::validate`].
    pub location: Option<&'a GameLocation>,
    /// The installed release's manifest; `None` when the product has no
    /// installed-release record. The caller fails with
    /// [`crate::contract::ErrorCode::MetadataInvalid`] itself when a record exists
    /// but its manifest is unavailable; it never passes `None` for that.
    pub installed: Option<&'a ReleaseManifest>,
    /// The feed's recommended release, `None` offline or when metadata is invalid.
    pub recommended: Option<&'a ReleaseManifest>,
    /// An interrupted transaction journal exists for this product.
    pub recovery_pending: bool,
    /// The installed-release record is not verified: a Repair started and did
    /// not finish (#155). Ignored when nothing is installed.
    pub unverified: bool,
    /// [`super::process::running_under`] the location's root.
    pub running: &'a [RunningGame],
}

/// SHA-256 of pinned loader files keyed by (path, size, mtime), so an unchanged
/// `D2RLoader.exe` is hashed once per
/// launcher run. Shared across assessments.
#[derive(Debug, Default)]
pub struct BuildHashCache {
    entries: Mutex<HashMap<(PathBuf, u64, SystemTime), Sha256Digest>>,
}

/// The product's [`Readiness`], first reason in the precedence order documented on
/// it. Build and loader checks use `installed`, or `recommended` when not installed:
///
/// - Build: a missing `D2R.exe` (or every `compatibility.game_builds` executable
///   missing) is `d2r_missing`. Size and SHA-256 are never checked (Steam and
///   Battle.net exes differ in bytes). When some entry has a `pe_timestamp`, the
///   PE header TimeDateStamp of `<root>\<executable>` of some entry with one must
///   equal it, else `build_unsupported`; with no `pe_timestamp` anywhere the build
///   is not checked.
/// - Loader: [`GameHost::product_version`] of both `<root>\D2RLoader.exe` and
///   `<root>\D2RCore.dll` is allowed ([`crate::catalog::Compatibility::allows_loader`]:
///   any patch or prerelease of a `loader_series`, else one of the exact
///   `compatibility.loader_versions`); then, for each
///   file whose (version, file) `compatibility.loader_builds` pins, its size and
///   SHA-256 match one of those pins, else `loader_modified`. Unpinned files (and
///   every file when `loader_builds` is empty) are checked by version only.
/// - `not_installed` when `installed` is `None` (also when `recommended` is `None`).
/// - `repair_needed` when installed but [`Facts::unverified`].
/// - `update_available` when both are present with different `release_id`s.
///
/// Errors only for unexpected I/O while hashing ([`crate::contract::ErrorCode::Internal`]
/// or [`crate::contract::ErrorCode::AccessDenied`]); never returns a readiness it has
/// not verified.
pub fn assess(
    facts: &Facts<'_>,
    cache: &BuildHashCache,
    host: &dyn GameHost,
) -> Result<Readiness, LauncherError> {
    let Some(location) = facts.location else {
        return Ok(Readiness::D2rMissing);
    };
    let root = &location.path;
    let manifest = facts.installed.or(facts.recommended);
    let builds = manifest.map_or(&[][..], |m| &m.compatibility.game_builds[..]);
    let present = |rel: &str| regular_file(&root.join(rel)).is_some();
    if !present(D2R_EXE)
        || (!builds.is_empty() && !builds.iter().any(|b| present(b.executable.as_str())))
    {
        return Ok(Readiness::D2rMissing);
    }
    if let Some(since) = facts.running.iter().map(|g| g.since).min() {
        return Ok(Readiness::Running { since });
    }
    if facts.recovery_pending {
        return Ok(Readiness::RecoveryRequired);
    }
    let Some(manifest) = manifest else {
        // Nothing to check the build and loader against, and nothing installed.
        return Ok(Readiness::NotInstalled);
    };
    // Only entries that pin a stamp gate; a manifest with none checks no build.
    let supports = |m: &ReleaseManifest| {
        let mut pinned = m
            .compatibility
            .game_builds
            .iter()
            .filter_map(|b| b.pe_timestamp.map(|t| (b.executable.as_str(), t)));
        let mut any = false;
        let ok = pinned.any(|(exe, t)| {
            any = true;
            pe_timestamp(&root.join(exe)) == Some(t)
        });
        ok || !any
    };
    if !supports(manifest) {
        // An installed release that can't run this build may be fixed by updating (#249).
        let update_fixes = match (facts.installed, facts.recommended) {
            (Some(i), Some(r)) if r.release_id != i.release_id => supports(r),
            _ => false,
        };
        return Ok(Readiness::BuildUnsupported {
            found: location.build.clone(),
            update_fixes,
        });
    }
    if let Some(issue) = loader_issue(root, manifest, cache, host)? {
        // Like #249: the recommended release may allow the loader that is installed.
        let update_fixes = match (facts.installed, facts.recommended) {
            (Some(i), Some(r)) if r.release_id != i.release_id => {
                supports(r) && loader_issue(root, r, cache, host)?.is_none()
            }
            _ => false,
        };
        return Ok(match issue {
            Readiness::LoaderUnsupported { found, allowed, .. } => Readiness::LoaderUnsupported {
                found,
                allowed,
                update_fixes,
            },
            Readiness::LoaderModified { file, version, .. } => Readiness::LoaderModified {
                file,
                version,
                update_fixes,
            },
            other => other,
        });
    }
    Ok(match (facts.installed, facts.recommended) {
        (None, _) => Readiness::NotInstalled,
        (Some(_), _) if facts.unverified => Readiness::RepairNeeded,
        (Some(i), Some(r)) if r.release_id != i.release_id => Readiness::UpdateAvailable,
        _ => Readiness::Ready,
    })
}

/// The first loader reason Play is refused against `manifest` (`update_fixes` unset), if any.
fn loader_issue(
    root: &Path,
    manifest: &ReleaseManifest,
    cache: &BuildHashCache,
    host: &dyn GameHost,
) -> Result<Option<Readiness>, LauncherError> {
    let mut versions = Vec::new();
    for file in LOADER_FILES {
        let path = root.join(file);
        let version = regular_file(&path).and_then(|_| host.product_version(&path).ok().flatten());
        match version {
            Some(v) => versions.push((file, v)),
            None => return Ok(Some(Readiness::LoaderMissing)),
        }
    }
    let compat = &manifest.compatibility;
    if let Some((_, found)) = versions.iter().find(|(_, v)| !compat.allows_loader(v)) {
        return Ok(Some(Readiness::LoaderUnsupported {
            found: found.clone(),
            allowed: compat.allowed_loaders(),
            update_fixes: false,
        }));
    }
    for (file, version) in versions {
        let pins: Vec<_> = manifest
            .compatibility
            .loader_builds
            .iter()
            .filter(|b| b.version == version && b.file.as_str().eq_ignore_ascii_case(file))
            .collect();
        if pins.is_empty() {
            continue;
        }
        let path = root.join(file);
        let mut official = false;
        for pin in pins {
            if cache.matches(&path, pin.size, &pin.sha256)? {
                official = true;
                break;
            }
        }
        if !official {
            return Ok(Some(Readiness::LoaderModified {
                file: file.to_string(),
                version,
                update_fixes: false,
            }));
        }
    }
    Ok(None)
}

/// The PE file header's TimeDateStamp of `path`, `None` when it is not a regular
/// PE file. Reads only the DOS and PE headers.
pub fn pe_timestamp(path: &Path) -> Option<u32> {
    use std::io::{Read, Seek, SeekFrom};
    regular_file(path)?;
    let mut f = fs::File::open(path).ok()?;
    let mut dos = [0u8; 64];
    f.read_exact(&mut dos).ok()?;
    if &dos[..2] != b"MZ" {
        return None;
    }
    let e_lfanew = u32::from_le_bytes(dos[0x3c..0x40].try_into().ok()?);
    f.seek(SeekFrom::Start(e_lfanew.into())).ok()?;
    // Signature P E 0 0, Machine (2), NumberOfSections (2), TimeDateStamp (4).
    let mut head = [0u8; 12];
    f.read_exact(&mut head).ok()?;
    if head[..4] != [b'P', b'E', 0, 0] {
        return None;
    }
    Some(u32::from_le_bytes(head[8..12].try_into().ok()?))
}

/// Metadata of `path` when it is a regular file, not a link or reparse point.
fn regular_file(path: &Path) -> Option<fs::Metadata> {
    fs::symlink_metadata(path)
        .ok()
        .filter(|m| m.is_file() && !is_link(m))
}

impl BuildHashCache {
    /// Whether `path` is a regular file of exactly `size` bytes and SHA-256 `sha256`.
    /// Hashes only on a size match, and once per (path, size, mtime).
    fn matches(
        &self,
        path: &Path,
        size: u64,
        sha256: &Sha256Digest,
    ) -> Result<bool, LauncherError> {
        let Some(meta) = regular_file(path) else {
            return Ok(false);
        };
        if meta.len() != size {
            return Ok(false);
        }
        let mtime = meta
            .modified()
            .map_err(|e| hash_error(path, ErrorCode::Internal, e.to_string()))?;
        let key = (path.to_path_buf(), meta.len(), mtime);
        let cached = self.lock().get(&key).copied();
        let digest = match cached {
            Some(d) => d,
            None => {
                let (n, bytes) = hash_file(&key.0, &AtomicBool::new(false))
                    .map_err(|e| hash_error(&key.0, e.code, e.message))?;
                let Some(d) = Sha256Digest::from_bytes(bytes).filter(|_| n == key.1) else {
                    return Ok(false); // changed while hashing; not cached
                };
                self.lock().insert(key, d);
                d
            }
        };
        Ok(digest == *sha256)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<(PathBuf, u64, SystemTime), Sha256Digest>> {
        // The map holds only finished digests, so a poisoned lock is still consistent.
        self.entries.lock().unwrap_or_else(|p| p.into_inner())
    }
}

/// Only [`ErrorCode::AccessDenied`] or [`ErrorCode::Internal`] leave [`assess`].
fn hash_error(path: &Path, code: ErrorCode, detail: String) -> LauncherError {
    let code = match code {
        ErrorCode::AccessDenied => ErrorCode::AccessDenied,
        _ => ErrorCode::Internal,
    };
    LauncherError::new(code, format!("hashing {}: {detail}", path.display()))
}

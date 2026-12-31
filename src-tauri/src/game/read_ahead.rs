//! Read a small header from each managed PD2R 2.5D model during Play.
//! D2RLoader still opens and validates its model records as usual.
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use super::detect::is_link;
use crate::catalog::{Ownership, ReleaseManifest};
use crate::contract::RelativePath;
use crate::install::journal::real_dir;
use crate::install::{paths::under, plan::product_root};

const WORKERS: usize = 16;
const HEADER_BYTES: usize = 48;
const LIMIT: Duration = Duration::from_secs(20);
static ACTIVE: Mutex<()> = Mutex::new(());

/// The Play exit watcher owns this token through the loader-to-game handoff.
pub(crate) struct ReadAhead(Arc<AtomicBool>);

impl Drop for ReadAhead {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

pub(crate) fn start(
    game_root: PathBuf,
    manifest: ReleaseManifest,
    log: impl FnOnce(String) + Send + 'static,
) -> Option<ReadAhead> {
    // A process-local control for comparing the same packaged launcher in Slot 5.
    if manifest.product_id.0 != "pd2r"
        || std::env::var_os("RESURRECTED_PD2R_READ_AHEAD").as_deref() == Some("0".as_ref())
        || product_root(&game_root, &manifest)
            .join(format!("{}.mpq", manifest.mod_folder()))
            .is_file()
    {
        return None;
    }

    let started = Instant::now();
    let stopped = Arc::new(AtomicBool::new(false));
    let task = ReadAhead(Arc::clone(&stopped));
    thread::Builder::new()
        .name("pd2r-read-ahead".into())
        .spawn(move || {
            // Successive short-lived games can leave overlapping exit watchers.
            let Ok(_active) = ACTIVE.try_lock() else {
                return;
            };
            let paths = model_paths(&manifest);
            if paths.is_empty() || !can_read(&stopped, started + LIMIT) {
                return;
            }
            let Some(root) = read_root(&game_root) else {
                return;
            };
            let product = product_root(&root, &manifest);
            let (read, attempted) =
                read_headers(&root, &product, &paths, &stopped, started + LIMIT);
            log(format!(
                "PD2R read-ahead: {read}/{attempted} model headers read ({} listed) in {:.2}s",
                paths.len(),
                started.elapsed().as_secs_f64(),
            ));
        })
        .ok()?;
    Some(task)
}

fn model_paths(manifest: &ReleaseManifest) -> Vec<&RelativePath> {
    if manifest.product_id.0 != "pd2r" {
        return Vec::new();
    }
    let prefix = format!("{0}.mpq/data/hd/env/model/pd2r25d/", manifest.mod_folder());
    let mut paths: Vec<_> = manifest
        .inventory
        .files()
        .iter()
        .filter_map(|file| {
            let path = file.path.as_str();
            let model = path
                .get(..prefix.len())
                .is_some_and(|head| head.eq_ignore_ascii_case(&prefix))
                && Path::new(path)
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("model"));
            (model
                && file.size >= HEADER_BYTES as u64
                && manifest.ownership_of(&file.path) == Ownership::Managed)
                .then_some(&file.path)
        })
        .collect();
    paths.sort_unstable_by_key(|path| path.as_str());
    paths
}

fn read_root(path: &Path) -> Option<PathBuf> {
    if !local_disk(path)
        || !path
            .ancestors()
            .all(|dir| fs::symlink_metadata(dir).is_ok_and(|meta| real_dir(&meta)))
    {
        return None;
    }
    let canonical = fs::canonicalize(path).ok()?;
    // Keep the expected path anchored to the selected root if it changed during lookup.
    same_path(path, &canonical).then_some(canonical)
}

#[cfg(windows)]
fn local_disk(path: &Path) -> bool {
    use std::path::{Component, Prefix};

    #[link(name = "kernel32")]
    extern "system" {
        fn GetDriveTypeW(root: *const u16) -> u32;
    }

    let Some(Component::Prefix(prefix)) = path.components().next() else {
        return false;
    };
    let (Prefix::Disk(letter) | Prefix::VerbatimDisk(letter)) = prefix.kind() else {
        return false;
    };
    let volume = [letter as u16, b':' as u16, b'\\' as u16, 0];
    const DRIVE_FIXED: u32 = 3;
    // SAFETY: volume is a NUL-terminated DOS drive root, such as C:\.
    unsafe { GetDriveTypeW(volume.as_ptr()) == DRIVE_FIXED }
}

#[cfg(not(windows))]
fn local_disk(_path: &Path) -> bool {
    true
}

#[cfg(windows)]
fn same_path(a: &Path, b: &Path) -> bool {
    fn dos_path(path: &Path) -> &[u8] {
        let bytes = path.as_os_str().as_encoded_bytes();
        bytes.strip_prefix(br"\\?\").unwrap_or(bytes)
    }
    // Use exact component spelling, including on case-sensitive NTFS directories.
    match (dos_path(a).split_first(), dos_path(b).split_first()) {
        (Some((a_drive, a_rest)), Some((b_drive, b_rest))) => {
            a_drive.eq_ignore_ascii_case(b_drive) && a_rest == b_rest
        }
        _ => false,
    }
}

#[cfg(not(windows))]
fn same_path(a: &Path, b: &Path) -> bool {
    a == b
}

// A synchronous filesystem call already in progress can finish after this limit.
fn can_read(stopped: &AtomicBool, deadline: Instant) -> bool {
    !stopped.load(Ordering::Relaxed) && Instant::now() < deadline
}

fn read_headers(
    root: &Path,
    product: &Path,
    paths: &[&RelativePath],
    stopped: &AtomicBool,
    deadline: Instant,
) -> (usize, usize) {
    if !can_read(stopped, deadline) {
        return (0, 0);
    }

    thread::scope(|scope| {
        let workers: Vec<_> =
            paths
                .chunks(paths.len().div_ceil(WORKERS).max(1))
                .filter_map(|paths| {
                    thread::Builder::new()
                        .spawn_scoped(scope, move || {
                            let mut read = 0;
                            let mut attempted = 0;
                            let mut previous_dir = PathBuf::new();
                            let mut dir_ok = false;
                            for relative in paths {
                                if !can_read(stopped, deadline) {
                                    break;
                                }
                                let path = under(product, relative);
                                let parent = path.parent().expect("model has a parent");
                                if parent != previous_dir {
                                    dir_ok = parent.ancestors().take_while(|dir| *dir != root).all(
                                        |dir| {
                                            fs::symlink_metadata(dir)
                                                .is_ok_and(|meta| real_dir(&meta))
                                        },
                                    );
                                    previous_dir = parent.to_path_buf();
                                }
                                if !can_read(stopped, deadline) {
                                    break;
                                }
                                attempted += 1;
                                if dir_ok && read_header(&path, stopped, deadline) {
                                    read += 1;
                                }
                            }
                            (read, attempted)
                        })
                        .ok()
                })
                .collect();
        workers
            .into_iter()
            .filter_map(|worker| worker.join().ok())
            .fold((0, 0), |(read, attempted), (r, a)| {
                (read + r, attempted + a)
            })
    })
}

fn read_header(path: &Path, stopped: &AtomicBool, deadline: Instant) -> bool {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let Ok(mut file) = options.open(path) else {
        return false;
    };
    file.metadata().is_ok_and(|m| m.is_file() && !is_link(&m))
        && opened_at(&file, path)
        && can_read(stopped, deadline)
        && file.read_exact(&mut [0; HEADER_BYTES]).is_ok()
}

/// Check the opened handle before reading, in case a checked directory was
/// replaced with a junction between the directory check and the file open.
#[cfg(windows)]
fn opened_at(file: &File, expected: &Path) -> bool {
    use std::ffi::{c_void, OsString};
    use std::os::windows::{ffi::OsStringExt, io::AsRawHandle};

    #[link(name = "kernel32")]
    extern "system" {
        fn GetFinalPathNameByHandleW(
            file: *mut c_void,
            path: *mut u16,
            capacity: u32,
            flags: u32,
        ) -> u32;
    }

    // The canonical root and the handle name both use verbatim DOS paths.
    let mut path = [0u16; 1024];
    // SAFETY: the file is still open and the buffer is writable for its full length.
    let len = unsafe {
        GetFinalPathNameByHandleW(
            file.as_raw_handle(),
            path.as_mut_ptr(),
            path.len() as u32,
            0,
        )
    } as usize;
    len > 0
        && len < path.len()
        && same_path(Path::new(&OsString::from_wide(&path[..len])), expected)
}

#[cfg(not(windows))]
fn opened_at(_file: &File, expected: &Path) -> bool {
    fs::canonicalize(expected).is_ok_and(|actual| actual == expected)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    fn manifest() -> ReleaseManifest {
        let mut source: Value = serde_json::from_str(include_str!(
            "../../../fixtures/catalog/valid/release-manifest.json"
        ))
        .unwrap();
        let file = |path: &str, ownership: &str| {
            json!({
                "path": path,
                "ownership": ownership,
                "size": 48,
                "sha256": "82fb467c1d73afacd77f5a20397feac7667171a6943047cc16fde6e9ed55adb6"
            })
        };
        let models = [
            file("PD2R.mpq/data/hd/env/model/pd2r25d/map/a.MODEL", "managed"),
            file(
                "PD2R.mpq/data/hd/env/model/pd2r25d/map/b.model",
                "shipped_default",
            ),
            file(
                "PD2R.mpq/data/hd/env/model/pd2r25d_other/map/c.model",
                "managed",
            ),
            file("other.mpq/data/hd/env/model/pd2r25d/map/d.model", "managed"),
            file(
                "PD2R.mpq/data/hd/env/model/pd2r25d/map/e.texture",
                "managed",
            ),
        ];
        let files = source["files"].as_array_mut().unwrap();
        files.extend(models);
        let file_count = files.len();
        let total_size: u64 = files
            .iter()
            .map(|file| file["size"].as_u64().unwrap())
            .sum();
        source["archive"]["file_count"] = json!(file_count);
        source["archive"]["total_size"] = json!(total_size);
        ReleaseManifest::parse(&serde_json::to_vec(&source).unwrap()).unwrap()
    }

    #[test]
    fn selects_only_managed_models_in_the_active_pd2r_namespace() {
        let mut manifest = manifest();
        let models = model_paths(&manifest);
        assert_eq!(models.len(), 1);
        assert!(models[0].as_str().ends_with("a.MODEL"));
        manifest.product_id.0 = "forever".into();
        assert!(model_paths(&manifest).is_empty());
    }

    #[test]
    fn missing_short_and_non_file_models_are_misses_and_reads_leave_contents_intact() {
        let dir = tempfile::tempdir().unwrap();
        let dir = fs::canonicalize(dir.path()).unwrap();
        let file = dir.join("ready.model");
        let header = [5u8; HEADER_BYTES + 8];
        fs::write(&file, header).unwrap();
        fs::write(dir.join("short.model"), [1]).unwrap();
        fs::create_dir(dir.join("directory.model")).unwrap();
        let paths = [
            "ready.model",
            "missing.model",
            "short.model",
            "directory.model",
        ]
        .map(|path| RelativePath::new(path).unwrap());
        let refs: Vec<_> = paths.iter().collect();
        assert_eq!(
            read_headers(
                &dir,
                &dir,
                &refs,
                &AtomicBool::new(false),
                Instant::now() + Duration::from_secs(5),
            ),
            (1, 4)
        );
        assert_eq!(fs::read(file).unwrap(), header);
    }

    #[test]
    #[cfg(windows)]
    fn an_exclusively_opened_file_is_a_miss() {
        use std::os::windows::fs::OpenOptionsExt;

        let area = tempfile::tempdir().unwrap();
        let file = fs::canonicalize(area.path()).unwrap().join("locked.model");
        fs::write(&file, [0; HEADER_BYTES]).unwrap();
        let _writer = fs::OpenOptions::new()
            .write(true)
            .share_mode(0)
            .open(&file)
            .unwrap();
        assert!(!read_header(
            &file,
            &AtomicBool::new(false),
            Instant::now() + LIMIT,
        ));
    }

    #[test]
    #[cfg(windows)]
    fn a_junction_cannot_redirect_a_model_read_outside_the_root() {
        let area = tempfile::tempdir().unwrap();
        let root = area.path().join("root");
        let outside = area.path().join("outside");
        let junction = root.join("models");
        fs::create_dir(&root).unwrap();
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("outside.model"), [1; HEADER_BYTES]).unwrap();
        if !std::process::Command::new("cmd.exe")
            .args(["/d", "/c", "mklink", "/J"])
            .arg(&junction)
            .arg(&outside)
            .output()
            .is_ok_and(|output| output.status.success())
        {
            eprintln!("SKIPPED junction redirection fixture: mklink /J failed");
            return;
        }

        let canonical = fs::canonicalize(&root).unwrap();
        let linked_model = canonical.join("models").join("outside.model");
        let stopped = AtomicBool::new(false);
        let deadline = Instant::now() + LIMIT;
        let path = RelativePath::new("models/outside.model").unwrap();
        let accepted_normal_root = read_root(&canonical).is_some();
        let accepted_root = read_root(&junction).is_some();
        let unexpectedly_read = read_header(&linked_model, &stopped, deadline);
        let counts = read_headers(&canonical, &canonical, &[&path], &stopped, deadline);
        fs::remove_dir(&junction).unwrap();
        assert!(accepted_normal_root);
        assert!(!accepted_root);
        assert!(!unexpectedly_read);
        assert_eq!(counts, (0, 1));
    }

    #[test]
    fn stopping_the_play_or_reaching_the_deadline_prevents_reads() {
        let flag = Arc::new(AtomicBool::new(false));
        let play = ReadAhead(Arc::clone(&flag));
        let model = RelativePath::new("ready.model").unwrap();
        let root = Path::new("unused");
        drop(play);
        assert_eq!(
            read_headers(root, root, &[&model], &flag, Instant::now() + LIMIT),
            (0, 0)
        );
        assert_eq!(
            read_headers(
                root,
                root,
                &[&model],
                &AtomicBool::new(false),
                Instant::now()
            ),
            (0, 0)
        );
    }
}

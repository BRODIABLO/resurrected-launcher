//! Checks a release before it is published (#56), with the launcher's own rules:
//!
//! ```text
//! cargo run --example validate-release -- <release-manifest.json> <feed.json> [<archive.7z>...] [--file-lists <dir>] [--reused <content_id>...]
//! ```
//!
//! Parses both documents (manifest schema 3, 4 or 5), checks the feed recommends this
//! manifest with its exact size and SHA-256, and checks each archive given: its size
//! and SHA-256, and that the bundled 7-Zip listing holds exactly what it should with
//! matching sizes. A file named `pack-<content_id>.7z` is that pack of a schema-4
//! manifest (exactly its members, no empty dirs); any other file is the complete
//! archive (exactly `files` + `empty_dirs`). `--reused` names packs already
//! published and verified on the host (an earlier tag's asset); once any pack is
//! given or reused, every pack must be exactly one of the two. With every pack
//! declared reused, it also prints that no pack bytes were checked.
//! Schema 5 requires every referenced file-list asset in `--file-lists <dir>`.
//! Exit status: 0 valid, 1 invalid (each problem on stderr), 2 usage.
//!
//! 7-Zip is found at run time, so a copied exe works: `$VALIDATE_RELEASE_7ZA` if
//! set, else `7za.exe` or `resources/7zip/7za.exe` beside the exe (the launcher's
//! own layout), else this checkout's `src-tauri/resources/7zip/7za.exe`. It must
//! match the launcher's pinned 7-Zip.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use resurrected_launcher_lib::catalog::{
    old_launcher_size_note, Availability, CatalogManifest, Feed, MAX_MANIFEST_SIZE,
};
use resurrected_launcher_lib::contract::{ErrorCode, LauncherError};
use resurrected_launcher_lib::install::extract::SevenZip;
use sha2::{Digest, Sha256};

fn hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn read(path: &str) -> Result<Vec<u8>, String> {
    std::fs::read(path).map_err(|e| format!("{path}: {e}"))
}

fn read_bounded(path: &Path, limit: u64) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .and_then(|f| f.take(limit + 1).read_to_end(&mut bytes))
        .map_err(|e| format!("{}: {e}", path.display()))?;
    if bytes.len() as u64 > limit {
        return Err(format!("{} exceeds the {limit}-byte limit", path.display()));
    }
    Ok(bytes)
}

/// The problems found, the summary, and notes (no pack bytes checked, size).
type Checked = (Vec<String>, String, Vec<String>);

fn check(args: &[String], reused: &[&str], file_lists: Option<&Path>) -> Result<Checked, String> {
    let manifest_bytes = read_bounded(Path::new(&args[0]), MAX_MANIFEST_SIZE)?;
    let manifest =
        CatalogManifest::parse(&manifest_bytes).map_err(|e| format!("{}: {e}", args[0]))?;
    let feed = Feed::parse(&read(&args[1])?).map_err(|e| format!("{}: {e}", args[1]))?;
    let mut problems = Vec::new();
    let mut given = Vec::new();

    match feed.product(&manifest.product_id) {
        None => problems.push(format!("feed does not list {}", manifest.product_id.0)),
        Some(entry) => {
            if let Err(e) = entry.check_manifest(&manifest) {
                problems.push(e.to_string());
            }
            if let Availability::Available(p) = &entry.availability {
                if p.manifest_size != manifest_bytes.len() as u64 {
                    problems.push(format!(
                        "feed manifest_size is {}, the manifest is {} bytes",
                        p.manifest_size,
                        manifest_bytes.len()
                    ));
                }
                if p.manifest_sha256.to_string() != hex(&manifest_bytes) {
                    problems.push("feed manifest_sha256 does not match the manifest".into());
                }
            }
        }
    }

    let manifest = match manifest {
        CatalogManifest::Inline(m) => m,
        CatalogManifest::FileLists(m) => {
            let dir = file_lists.ok_or("schema 5 requires --file-lists <dir>")?;
            m.resolve(|pin| {
                read_bounded(&dir.join(pin.asset_name()), pin.size)
                    .map_err(|e| LauncherError::new(ErrorCode::VerificationFailed, e))
            })
            .map_err(|e| e.message)?
        }
    };

    for archive in &args[2..] {
        let name = Path::new(archive)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let pack = manifest
            .packs
            .iter()
            .position(|p| name == format!("pack-{}.7z", p.content_id));
        given.extend(pack);
        let (label, expected) = match (pack, &manifest.archive) {
            (Some(i), _) => (format!("packs[{i}].archive"), &manifest.packs[i].archive),
            (None, Some(a)) => ("archive".to_owned(), a),
            (None, None) => {
                problems.push(format!(
                    "{archive} is not named pack-<content_id>.7z of a pack in this release"
                ));
                continue;
            }
        };
        let bytes = read(archive)?;
        if bytes.len() as u64 != expected.size {
            problems.push(format!(
                "{archive} is {} bytes, {label}.size says {}",
                bytes.len(),
                expected.size
            ));
        }
        if hex(&bytes) != expected.sha256.to_string() {
            problems.push(format!("{archive} SHA-256 does not match {label}.sha256"));
        }
        let listing = list(archive)?;
        let entries: Vec<(&str, Option<u64>)> =
            listing.iter().map(|(p, s)| (p.as_str(), *s)).collect();
        let mismatches = match pack {
            Some(i) => manifest.pack_mismatches(i, &entries).unwrap_or_default(),
            None => manifest.archive_mismatches(&entries),
        };
        problems.extend(mismatches.into_iter().map(|m| format!("{archive}: {m}")));
    }
    given.sort_unstable();
    given.dedup();
    let summary = if given.is_empty() && reused.is_empty() && !manifest.packs.is_empty() {
        format!(
            "valid, but pack archives not checked: pass each new pack-<content_id>.7z, and --reused for the rest of the {} packs",
            manifest.packs.len()
        )
    } else {
        problems.extend(manifest.pack_coverage(&given, reused));
        if manifest.packs.is_empty() {
            "valid".to_owned()
        } else {
            format!(
                "valid: {} of {} packs checked, {} declared reused",
                given.len(),
                manifest.packs.len(),
                manifest
                    .packs
                    .iter()
                    .filter(|p| reused.contains(&p.content_id.as_str()))
                    .count()
            )
        }
    };
    let notes = manifest.unchecked_packs_note(&given, reused).into_iter();
    let notes = notes.chain(old_launcher_size_note(manifest_bytes.len() as u64));
    Ok((problems, summary, notes.collect()))
}

/// The 7-Zip to run, in the order the module docs give; checked against the pin.
fn seven_zip(exe: Option<&Path>) -> Result<PathBuf, String> {
    let beside = exe.and_then(Path::parent);
    let found = std::env::var_os("VALIDATE_RELEASE_7ZA")
        .map(PathBuf::from)
        .or_else(|| {
            let near = ["7za.exe", "resources/7zip/7za.exe"].map(|p| beside.map(|d| d.join(p)));
            near.into_iter().flatten().find(|p| p.is_file())
        })
        .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("resources/7zip/7za.exe"));
    SevenZip::bundled(&found).map_err(|e| format!("7-Zip: {}", e.message))?;
    Ok(found)
}

/// `7za l -slt` entries as (path, size), size `None` for a directory.
fn list(archive: &str) -> Result<Vec<(String, Option<u64>)>, String> {
    let seven_zip = seven_zip(std::env::current_exe().ok().as_deref())?;
    let out = Command::new(&seven_zip)
        .args(["l", "-slt", "-ba", "-t7z", "--", archive])
        .output()
        .map_err(|e| format!("running {}: {e}", seven_zip.display()))?;
    if !out.status.success() {
        return Err(format!(
            "7-Zip could not list {archive}: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    let text =
        String::from_utf8(out.stdout).map_err(|_| "7-Zip listing is not UTF-8".to_owned())?;
    let mut entries = Vec::new();
    for block in text.replace("\r\n", "\n").split("\n\n") {
        let prop = |key: &str| {
            block
                .lines()
                .find_map(|l| l.strip_prefix(key)?.strip_prefix(" = "))
        };
        let Some(path) = prop("Path") else { continue };
        let dir =
            prop("Folder") == Some("+") || prop("Attributes").is_some_and(|a| a.contains('D'));
        let size = match dir {
            true => None,
            false => Some(
                prop("Size")
                    .and_then(|s| s.parse().ok())
                    .ok_or_else(|| format!("{path}: no size in the listing"))?,
            ),
        };
        entries.push((path.to_owned(), size));
    }
    Ok(entries)
}

fn main() -> ExitCode {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let reused = args
        .iter()
        .position(|a| a == "--reused")
        .map(|at| args.split_off(at).into_iter().skip(1).collect::<Vec<_>>())
        .unwrap_or_default();
    let reused: Vec<_> = reused.iter().map(String::as_str).collect();
    let file_lists = if let Some(at) = args.iter().position(|a| a == "--file-lists") {
        if at < 2 || at + 1 >= args.len() {
            eprintln!("usage: --file-lists <dir> follows the manifest and feed");
            return ExitCode::from(2);
        }
        args.remove(at);
        Some(PathBuf::from(args.remove(at)))
    } else {
        None
    };
    if args.len() < 2 {
        eprintln!(
            "usage: validate-release <release-manifest.json> <feed.json> [<archive.7z>...] [--file-lists <dir>] [--reused <content_id>...]\n\
             7-Zip: $VALIDATE_RELEASE_7ZA, else 7za.exe or resources/7zip/7za.exe beside this exe, else the build checkout's copy"
        );

        return ExitCode::from(2);
    }
    match check(&args, &reused, file_lists.as_deref()) {
        Ok((problems, summary, notes)) if problems.is_empty() => {
            println!("{summary}: {}", args.join(" "));
            for note in notes {
                println!("{note}");
            }
            ExitCode::SUCCESS
        }
        Ok((problems, _, _)) => {
            for p in &problems {
                eprintln!("invalid: {p}");
            }
            ExitCode::from(1)
        }
        Err(e) => {
            eprintln!("invalid: {e}");
            ExitCode::from(1)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `cargo test --example validate-release`: a copied exe finds 7-Zip beside it.
    #[test]
    fn a_copied_exe_uses_the_pinned_7zip_beside_it_and_refuses_another() {
        let checkout = Path::new(env!("CARGO_MANIFEST_DIR")).join("resources/7zip/7za.exe");
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("validate-release.exe");
        assert_eq!(
            seven_zip(Some(&exe)).unwrap(),
            checkout,
            "falls back to the checkout"
        );
        let beside = dir.path().join("7za.exe");
        std::fs::copy(&checkout, &beside).unwrap();
        assert_eq!(seven_zip(Some(&exe)).unwrap(), beside);
        std::fs::write(&beside, b"not 7-Zip").unwrap();
        assert!(seven_zip(Some(&exe)).is_err());
    }

    /// #302: a schema-4 manifest above 8 MiB is valid, with one note for old launchers.
    #[test]
    fn a_manifest_above_8_mib_is_valid_with_a_note() {
        let dir = tempfile::tempdir().unwrap();
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../fixtures/catalog/packs/valid/sequence-r1.json");
        let mut manifest = std::fs::read(fixture).unwrap();
        manifest.resize(8 * 1024 * 1024 + 1, b' ');
        let feed = serde_json::json!({"schema_version": 3, "products": [{
            "product_id": "synth",
            "availability": "available",
            "recommended": {
                "release_id": "synth-1.0.0",
                "manifest_url": "https://example.org/release-manifest.json",
                "manifest_size": manifest.len(),
                "manifest_sha256": hex(&manifest),
            },
        }]});
        let (m, f) = (dir.path().join("m.json"), dir.path().join("f.json"));
        std::fs::write(&m, &manifest).unwrap();
        std::fs::write(&f, feed.to_string()).unwrap();
        let args = [m, f].map(|p| p.to_string_lossy().into_owned());

        let (problems, _, notes) = check(&args, &[], None).unwrap();
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(notes.len(), 1);
        assert!(notes[0].contains("launchers 0.1.9 and older"), "{notes:?}");
        assert_eq!(old_launcher_size_note(8 * 1024 * 1024), None);
    }

    #[test]
    fn schema_five_validator_requires_all_pinned_list_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../fixtures/catalog/file-lists");
        let manifest_path = dir.path().join("manifest.json");
        let feed_path = dir.path().join("feed.json");
        let mut manifest: serde_json::Value = serde_json::from_slice(
            &std::fs::read(fixtures.join("valid/sequence-r2.json")).unwrap(),
        )
        .unwrap();
        manifest["min_launcher_version"] = serde_json::json!(env!("CARGO_PKG_VERSION"));
        let body = serde_json::to_vec(&manifest).unwrap();
        let feed = serde_json::json!({"schema_version": 3, "products": [{
            "product_id": manifest["product_id"],
            "availability": "available",
            "recommended": {
                "release_id": manifest["release_id"],
                "manifest_url": "https://example.org/release-manifest.json",
                "manifest_size": body.len(),
                "manifest_sha256": hex(&body),
            },
        }]});
        std::fs::write(&manifest_path, body).unwrap();
        std::fs::write(&feed_path, feed.to_string()).unwrap();
        let args = [manifest_path, feed_path].map(|p| p.to_string_lossy().into_owned());

        assert!(check(&args, &[], None)
            .unwrap_err()
            .contains("--file-lists"));
        assert!(check(&args, &[], Some(dir.path())).is_err());
        let (problems, summary, _) = check(&args, &[], Some(&fixtures.join("lists"))).unwrap();
        assert!(problems.is_empty());
        assert!(summary.contains("pack archives not checked"));
    }
}

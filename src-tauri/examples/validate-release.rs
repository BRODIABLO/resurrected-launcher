//! Checks a release before it is published (#56), with the launcher's own rules:
//!
//! ```text
//! cargo run --example validate-release -- <release-manifest.json> <feed.json> [<archive.7z>...] [--reused <content_id>...]
//! ```
//!
//! Parses both documents (manifest schema 3 or 4), checks the feed recommends this
//! manifest with its exact size and SHA-256, and checks each archive given: its size
//! and SHA-256, and that the bundled 7-Zip listing holds exactly what it should with
//! matching sizes. A file named `pack-<content_id>.7z` is that pack of a schema-4
//! manifest (exactly its members, no empty dirs); any other file is the complete
//! archive (exactly `files` + `empty_dirs`). `--reused` names packs already
//! published and verified on the host (an earlier tag's asset); once any pack is
//! given or reused, every pack must be exactly one of the two. With every pack
//! declared reused, it also prints that no pack bytes were checked.
//! Exit status: 0 valid, 1 invalid (each problem on stderr), 2 usage.

use std::path::Path;
use std::process::{Command, ExitCode};

use resurrected_launcher_lib::catalog::{Availability, Feed, ReleaseManifest};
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

/// The problems found, the summary, and a note when no pack bytes were checked.
type Checked = (Vec<String>, String, Option<String>);

fn check(args: &[String], reused: &[&str]) -> Result<Checked, String> {
    let manifest_bytes = read(&args[0])?;
    let manifest =
        ReleaseManifest::parse(&manifest_bytes).map_err(|e| format!("{}: {e}", args[0]))?;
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
    let note = manifest.unchecked_packs_note(&given, reused);
    Ok((problems, summary, note))
}

/// `7za l -slt` entries as (path, size), size `None` for a directory.
fn list(archive: &str) -> Result<Vec<(String, Option<u64>)>, String> {
    let seven_zip = Path::new(env!("CARGO_MANIFEST_DIR")).join("resources/7zip/7za.exe");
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
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (args, reused) = match args.iter().position(|a| a == "--reused") {
        Some(at) => (
            &args[..at],
            args[at + 1..].iter().map(String::as_str).collect(),
        ),
        None => (&args[..], Vec::new()),
    };
    if args.len() < 2 {
        eprintln!(
            "usage: validate-release <release-manifest.json> <feed.json> [<archive.7z>...] [--reused <content_id>...]"
        );
        return ExitCode::from(2);
    }
    match check(args, &reused) {
        Ok((problems, summary, note)) if problems.is_empty() => {
            println!("{summary}: {}", args.join(" "));
            if let Some(note) = note {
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

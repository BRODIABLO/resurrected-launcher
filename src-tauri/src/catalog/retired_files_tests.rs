//! BRODIABLO/Diablo#1226: the optional `retired_files` list of the release manifest.

use std::fs;
use std::path::PathBuf;

use super::*;
use crate::contract::PathError;

fn fixture(name: &str) -> Vec<u8> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../fixtures/catalog/valid")
        .join(name);
    fs::read(path).unwrap()
}

/// The valid manifest with `retired_files` set to `list` (absent for `None`).
fn parse_with(list: Option<serde_json::Value>) -> Result<ReleaseManifest, CatalogError> {
    let mut json: serde_json::Value =
        serde_json::from_slice(&fixture("release-manifest.json")).unwrap();
    if let Some(v) = list {
        json["retired_files"] = v;
    }
    ReleaseManifest::parse(json.to_string().as_bytes())
}

fn reason(e: CatalogError) -> String {
    match e {
        CatalogError::InvalidField { field, reason } => format!("{field}: {reason}"),
        other => format!("{other:?}"),
    }
}

#[test]
fn fixture_lists_the_retired_files() {
    let m = ReleaseManifest::parse(&fixture("release-manifest-retired-files.json")).unwrap();
    let got: Vec<_> = m.retired_files.iter().map(|p| p.as_str()).collect();
    assert_eq!(
        got,
        [
            "d2rloader/plugins/Controller QOL Updates.dll",
            "d2rloader/controller-qol-updates.toml"
        ]
    );
}

#[test]
fn absent_null_or_empty_means_none() {
    assert!(parse_with(None).unwrap().retired_files.is_empty());
    assert!(parse_with(Some(serde_json::Value::Null))
        .unwrap()
        .retired_files
        .is_empty());
    assert!(parse_with(Some(serde_json::json!([])))
        .unwrap()
        .retired_files
        .is_empty());
}

#[test]
fn unsafe_paths_are_refused() {
    for (bad, want) in [
        ("/etc/passwd", PathError::Absolute),
        ("../outside.dll", PathError::DotComponent),
        ("a/../../b.dll", PathError::DotComponent),
        ("C:/x.dll", PathError::Colon),
        ("a\\b.dll", PathError::Backslash),
        ("", PathError::Empty),
    ] {
        match parse_with(Some(serde_json::json!([bad]))) {
            Err(CatalogError::UnsafePath { field, error }) => {
                assert_eq!(field, "retired_files[0]", "{bad}");
                assert_eq!(error, want, "{bad}");
            }
            other => panic!("{bad:?}: {other:?}"),
        }
    }
}

#[test]
fn duplicates_ignoring_case_are_refused() {
    let e = parse_with(Some(serde_json::json!(["x/a.dll", "X/A.DLL"]))).unwrap_err();
    assert_eq!(
        reason(e),
        "retired_files[1]: duplicate path (ignoring case)"
    );
}

#[test]
fn a_release_file_empty_dir_or_its_folder_is_refused() {
    for bad in [
        "d2rloader/plugins/pd2r-core.dll",
        "D2RLOADER/PLUGINS/PD2R-CORE.DLL",
        "d2rloader/patches",
        "d2rloader/plugins",
        "lootfilter",
    ] {
        let e = parse_with(Some(serde_json::json!([bad]))).unwrap_err();
        assert_eq!(
            reason(e),
            "retired_files[0]: must not be a file or folder the release lists",
            "{bad}"
        );
    }
}

#[test]
fn a_sibling_that_merely_shares_a_prefix_is_accepted() {
    let m = parse_with(Some(serde_json::json!([
        "d2rloader/plugins/pd2r-core.dll.old"
    ])))
    .unwrap();
    assert_eq!(m.retired_files.len(), 1);
}

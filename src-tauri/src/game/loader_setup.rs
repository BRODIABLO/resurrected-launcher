//! D2RLoader guidance (#59). The launcher never downloads, bundles or runs the
//! loader installer: when the loader is missing, unsupported or modified it points the
//! player to the page offering the version the release pins, and "Check again" reassesses readiness.

use crate::catalog::{Compatibility, ReleaseManifest};
use crate::contract::{
    LoaderGuidance, Readiness, LOADER_1_3_1_PAGE, LOADER_DOWNLOAD_PAGE, LOADER_RELEASES_PAGE,
};

/// The official page for a release's loader pin (#320). One exact version of 1.4 or
/// later: its GitHub release tag (the manifest parser limits it to semver characters).
/// Exactly 1.3.1-beta: its Nexus Mods file. Other pins older than 1.4: all the Nexus Mods
/// files, as GitHub has no releases that old.
/// Anything else (a series, several versions): the releases list.
pub fn download_page(compatibility: &Compatibility) -> String {
    // A series is `MAJOR.MINOR`, a version `MAJOR.MINOR.PATCH[-pre]`.
    let legacy = |v: &String| {
        let mut n = v
            .split(['.', '-'])
            .map(|p| p.parse::<u64>().unwrap_or(u64::MAX));
        (n.next(), n.next()) < (Some(1), Some(4))
    };
    let versions = &compatibility.loader_versions;
    if versions.as_slice() == ["1.3.1-beta"] && compatibility.loader_series.is_empty() {
        LOADER_1_3_1_PAGE.to_string()
    } else if versions
        .iter()
        .chain(&compatibility.loader_series)
        .all(legacy)
    {
        LOADER_DOWNLOAD_PAGE.to_string()
    } else if let [version] = versions.as_slice() {
        format!("{LOADER_RELEASES_PAGE}/tag/v{version}")
    } else {
        LOADER_RELEASES_PAGE.to_string()
    }
}

/// Guidance for `readiness`, or `None` unless it is `loader_missing`,
/// `loader_unsupported` or `loader_modified`. `manifest` is the one the readiness was assessed against
/// (installed, else recommended); `allowed` is its [`crate::catalog::Compatibility::allowed_loaders`],
/// `found` the unsupported or modified file's version (`None` when missing), and `download_page`
/// is [`download_page`]. `needed_by` is the caller's: this module knows one product.
pub fn guidance(readiness: &Readiness, manifest: &ReleaseManifest) -> Option<LoaderGuidance> {
    let found = match readiness {
        Readiness::LoaderMissing => None,
        Readiness::LoaderUnsupported { found, .. } => Some(found.clone()),
        Readiness::LoaderModified { version, .. } => Some(version.clone()),
        _ => return None,
    };
    Some(LoaderGuidance {
        found,
        allowed: manifest.compatibility.allowed_loaders(),
        download_page: download_page(&manifest.compatibility),
        needed_by: Vec::new(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest() -> ReleaseManifest {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../fixtures/catalog/valid/release-manifest.json");
        let mut m = ReleaseManifest::parse(&std::fs::read(path).unwrap()).unwrap();
        m.compatibility.loader_versions = vec!["1.3.1-beta".into(), "1.4.0".into()];
        m
    }

    #[test]
    fn download_page_follows_the_pin() {
        let mut c = manifest().compatibility;
        for (versions, series, expected) in [
            (
                vec!["1.4.0-beta"],
                vec![],
                "https://github.com/D2RLoader/D2RLoader/releases/tag/v1.4.0-beta",
            ),
            (vec!["1.3.1-beta"], vec![], LOADER_1_3_1_PAGE),
            (vec!["1.3.0-beta"], vec![], LOADER_DOWNLOAD_PAGE),
            (vec!["1.3.1-beta", "1.4.0"], vec![], LOADER_RELEASES_PAGE),
            (vec![], vec!["1.4"], LOADER_RELEASES_PAGE),
            (vec![], vec!["1.3"], LOADER_DOWNLOAD_PAGE),
        ] {
            c.loader_versions = versions.into_iter().map(String::from).collect();
            c.loader_series = series.into_iter().map(String::from).collect();
            assert_eq!(download_page(&c), expected, "{c:?}");
        }
    }

    #[test]
    fn missing_loader_has_no_found_version() {
        let g = guidance(&Readiness::LoaderMissing, &manifest()).unwrap();
        assert_eq!(g.found, None);
        assert_eq!(g.allowed, ["1.3.1-beta", "1.4.0"]);
        assert_eq!(g.download_page, LOADER_RELEASES_PAGE);
    }

    #[test]
    fn unsupported_loader_reports_found_and_manifest_allowed() {
        let r = Readiness::LoaderUnsupported {
            found: "0.9".into(),
            // The readiness's own list is ignored: the manifest is the source.
            allowed: vec!["stale".into()],
            update_fixes: false,
        };
        let g = guidance(&r, &manifest()).unwrap();
        assert_eq!(g.found.as_deref(), Some("0.9"));
        assert_eq!(g.allowed, ["1.3.1-beta", "1.4.0"]);
        assert_eq!(g.download_page, LOADER_RELEASES_PAGE);
    }

    #[test]
    fn modified_loader_reports_its_allowed_version() {
        let r = Readiness::LoaderModified {
            file: "D2RLoader.exe".into(),
            version: "1.3.1-beta".into(),
            update_fixes: false,
        };
        let g = guidance(&r, &manifest()).unwrap();
        assert_eq!(g.found.as_deref(), Some("1.3.1-beta"));
        assert_eq!(g.allowed, ["1.3.1-beta", "1.4.0"]);
        assert_eq!(g.download_page, LOADER_RELEASES_PAGE);
    }

    #[test]
    fn every_other_readiness_has_no_guidance() {
        let others = [
            Readiness::D2rMissing,
            Readiness::Running { since: 1 },
            Readiness::RecoveryRequired,
            Readiness::BuildUnsupported {
                found: "x".into(),
                update_fixes: false,
            },
            Readiness::NotInstalled,
            Readiness::UpdateAvailable,
            Readiness::Ready,
        ];
        for r in others {
            assert_eq!(guidance(&r, &manifest()), None, "{r:?}");
        }
    }
}

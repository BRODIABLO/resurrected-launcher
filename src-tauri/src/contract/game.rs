//! Slice 3 game DTOs (#55): the D2R location, a product's readiness to play, the
//! loader guidance (a link to the official download page) and the running game.
//! Wire names are snake_case.
//!
//! Offline single-player only: nothing here can name a mode, server or TCP/IP game.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use super::{ErrorCode, ProductId};

/// Where a D2R installation was found.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GameStore {
    /// The folder is the `InstallLocation` of a Battle.net D2R uninstall entry.
    BattleNet,
    /// Remembered or chosen manually, and not a Battle.net entry.
    Unknown,
}

/// A validated D2R installation: `path\D2R.exe` was a regular file (not a link) with
/// readable version info when this was built.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GameLocation {
    /// The D2R root (the folder holding `D2R.exe`), absolute.
    pub path: PathBuf,
    /// `D2R.exe`'s PE ProductVersion, e.g. `3.3.93847`. A label for display only:
    /// Play is gated by the exe's PE TimeDateStamp, never its bytes.
    pub build: String,
    pub store: GameStore,
}

/// Whether one product can be played at the selected location, and if not, the
/// first reason, in this precedence order (declaration order):
///
/// 1. `d2r_missing` 2. `running` 3. `recovery_required` 4. `build_unsupported`
/// 5. `loader_missing` 6. `loader_unsupported` 7. `loader_modified`
/// 8. `not_installed` 9. `repair_needed` 10. `update_available` 11. `ready`.
///
/// Build and loader checks use the installed release's manifest, or the
/// recommended one when the product is not installed. Never `ready` unless verified.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum Readiness {
    /// No D2R location is selected, or the selected one no longer validates.
    D2rMissing,
    /// A process whose image is under the D2R root is running (any product, or one
    /// started outside the launcher). Every operation waits.
    Running {
        /// Earliest start of those processes, seconds since the Unix epoch.
        since: u64,
    },
    /// An interrupted transaction is pending; startup recovery must resolve it.
    RecoveryRequired,
    /// Some `compatibility.game_builds` entry pins a `pe_timestamp` and `D2R.exe`'s
    /// PE TimeDateStamp matches none (or a pinned loader file could not be hashed).
    /// Never decided by the exe's size or SHA-256.
    BuildUnsupported {
        /// [`GameLocation::build`] of the unsupported executable.
        found: String,
        /// The recommended release (a different one than installed) supports this
        /// build, so Update fixes it (#249).
        #[serde(default)]
        update_fixes: bool,
    },
    /// `D2RLoader.exe` or `D2RCore.dll` is absent or has no readable ProductVersion.
    LoaderMissing,
    /// A loader file's ProductVersion is outside the release's `loader_series`
    /// or not one of its exact `loader_versions`.
    LoaderUnsupported {
        /// The first disallowed ProductVersion, `D2RLoader.exe` checked before `D2RCore.dll`.
        found: String,
        allowed: Vec<String>,
        /// The recommended release (a different one than installed) allows the
        /// installed loader, so Update fixes it.
        #[serde(default)]
        update_fixes: bool,
    },
    /// A loader file's version is allowed, but `compatibility.loader_builds` pins
    /// that (version, file) and the file's size or SHA-256 matches no pinned build:
    /// the bytes are not the official download. Never reported for a file the
    /// manifest does not pin (`loader_builds` is optional).
    LoaderModified {
        /// The mismatched file, e.g. `D2RLoader.exe`; `D2RLoader.exe` is checked first.
        file: String,
        /// Its ProductVersion, one of `compatibility.loader_versions`.
        version: String,
        /// As on `LoaderUnsupported`.
        #[serde(default)]
        update_fixes: bool,
    },
    /// The product has no installed-release record.
    NotInstalled,
    /// Playable, but the installed files are not verified: a Repair started and
    /// did not finish (the launcher was ended mid-repair, or it failed or was
    /// cancelled), so managed files may still be missing or damaged (#155). A
    /// Repair that finishes clears it, as does any other operation that commits.
    RepairNeeded,
    /// Playable; the feed recommends a newer release than the installed one.
    UpdateAvailable,
    /// Playable; the installed release is the recommended one, or the feed is
    /// unavailable (offline) and the installed release was verified.
    Ready,
}

impl Readiness {
    /// Why Play is refused, or `None` when it is allowed (`ready` and
    /// `update_available`: the player may play the installed release).
    pub fn play_refusal(&self) -> Option<ErrorCode> {
        match self {
            Readiness::D2rMissing => Some(ErrorCode::D2rNotFound),
            Readiness::Running { .. } => Some(ErrorCode::GameRunning),
            Readiness::RecoveryRequired => Some(ErrorCode::RecoveryRequired),
            Readiness::BuildUnsupported { .. } => Some(ErrorCode::GameBuildUnsupported),
            Readiness::LoaderMissing
            | Readiness::LoaderUnsupported { .. }
            | Readiness::LoaderModified { .. } => Some(ErrorCode::LoaderNotReady),
            Readiness::NotInstalled => Some(ErrorCode::ProductNotInstalled),
            Readiness::RepairNeeded | Readiness::UpdateAvailable | Readiness::Ready => None,
        }
    }
}

/// Guidance shown when D2RLoader is missing, unsupported or modified. The launcher never
/// downloads or runs the loader installer: the player installs it from the
/// official page, then uses "Check again", which reassesses readiness.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoaderGuidance {
    /// The ProductVersion found: disallowed for `loader_unsupported`, allowed but with
    /// unofficial bytes for `loader_modified`; `None` when the loader is missing.
    pub found: Option<String>,
    /// The loader versions the release allows: each series as `1.4.x`,
    /// else the exact `compatibility.loader_versions`.
    pub allowed: Vec<String>,
    /// Resolved natively from the release's loader pin
    /// (`game::loader_setup::download_page`); never supplied by the frontend.
    pub download_page: String,
    /// Other installed products that use this D2R folder and allow the loader found:
    /// replacing it would stop them, so the player gives this product its own folder.
    pub needed_by: Vec<ProductId>,
}

/// D2RLoader's Nexus Mods files, with earlier versions under "Old files": for pins older than its
/// GitHub releases (before 1.4). D2RLoader's own website downloads only the latest version.
pub const LOADER_DOWNLOAD_PAGE: &str =
    "https://www.nexusmods.com/diablo2resurrected/mods/1119?tab=files";

/// The D2RLoader 1.3.1-beta file there, which Era of Destruction and Resurrected Classic pin.
pub const LOADER_1_3_1_PAGE: &str =
    "https://www.nexusmods.com/diablo2resurrected/mods/1119?tab=files&file_id=6442";

/// D2RLoader's GitHub releases: one `tag/v<version>` page per release from 1.4.0-beta.
pub const LOADER_RELEASES_PAGE: &str = "https://github.com/D2RLoader/D2RLoader/releases";

/// One process whose image is under the selected D2R root.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunningGame {
    pub pid: u32,
    /// Full image path, e.g. `<root>\D2RLoader.exe` or `<root>\D2R.exe`.
    pub image: PathBuf,
    /// Process start, seconds since the Unix epoch.
    pub since: u64,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contract::Versioned;
    use serde_json::{json, Value};

    fn round_trip<T>(value: &T, wire: Value)
    where
        T: Serialize + for<'de> Deserialize<'de> + PartialEq + std::fmt::Debug,
    {
        assert_eq!(serde_json::to_value(value).unwrap(), wire);
        assert_eq!(&serde_json::from_value::<T>(wire).unwrap(), value);
    }

    #[test]
    fn game_location_wire_shape() {
        let loc = GameLocation {
            path: PathBuf::from(r"C:\Games\Diablo II Resurrected"),
            build: "3.3.93847".into(),
            store: GameStore::BattleNet,
        };
        round_trip(
            &loc,
            json!({ "path": r"C:\Games\Diablo II Resurrected", "build": "3.3.93847", "store": "battle_net" }),
        );
        round_trip(&GameStore::Unknown, json!("unknown"));
    }

    #[test]
    fn readiness_wire_shape_is_status_tagged() {
        let cases = [
            (Readiness::D2rMissing, json!({ "status": "d2r_missing" })),
            (
                Readiness::Running {
                    since: 1_700_000_000,
                },
                json!({ "status": "running", "since": 1_700_000_000u64 }),
            ),
            (
                Readiness::RecoveryRequired,
                json!({ "status": "recovery_required" }),
            ),
            (
                Readiness::BuildUnsupported {
                    found: "3.3.1".into(),
                    update_fixes: true,
                },
                json!({ "status": "build_unsupported", "found": "3.3.1", "update_fixes": true }),
            ),
            (
                Readiness::LoaderMissing,
                json!({ "status": "loader_missing" }),
            ),
            (
                Readiness::LoaderUnsupported {
                    found: "1.2.0".into(),
                    allowed: vec!["1.3.1-beta".into()],
                    update_fixes: true,
                },
                json!({ "status": "loader_unsupported", "found": "1.2.0", "allowed": ["1.3.1-beta"], "update_fixes": true }),
            ),
            (
                Readiness::LoaderModified {
                    file: "D2RLoader.exe".into(),
                    version: "1.3.1-beta".into(),
                    update_fixes: false,
                },
                json!({ "status": "loader_modified", "file": "D2RLoader.exe", "version": "1.3.1-beta", "update_fixes": false }),
            ),
            (
                Readiness::NotInstalled,
                json!({ "status": "not_installed" }),
            ),
            (
                Readiness::UpdateAvailable,
                json!({ "status": "update_available" }),
            ),
            (Readiness::Ready, json!({ "status": "ready" })),
        ];
        for (readiness, wire) in cases {
            round_trip(&readiness, wire);
        }
    }

    #[test]
    fn only_ready_and_update_available_allow_play() {
        assert_eq!(Readiness::Ready.play_refusal(), None);
        assert_eq!(Readiness::UpdateAvailable.play_refusal(), None);
        assert_eq!(
            Readiness::Running { since: 0 }.play_refusal(),
            Some(ErrorCode::GameRunning)
        );
        assert_eq!(
            Readiness::LoaderUnsupported {
                found: String::new(),
                allowed: vec![],
                update_fixes: false
            }
            .play_refusal(),
            Some(ErrorCode::LoaderNotReady)
        );
        assert_eq!(
            Readiness::LoaderModified {
                file: String::new(),
                version: String::new(),
                update_fixes: false
            }
            .play_refusal(),
            Some(ErrorCode::LoaderNotReady)
        );
        let codes = serde_json::to_value([
            ErrorCode::D2rNotFound,
            ErrorCode::GameBuildUnsupported,
            ErrorCode::LoaderNotReady,
            ErrorCode::ProductNotInstalled,
            ErrorCode::LaunchFailed,
        ])
        .unwrap();
        assert_eq!(
            codes,
            json!([
                "d2r_not_found",
                "game_build_unsupported",
                "loader_not_ready",
                "product_not_installed",
                "launch_failed"
            ])
        );
    }

    #[test]
    fn loader_guidance_and_running_game_wire_shape() {
        let guidance = LoaderGuidance {
            found: None,
            allowed: vec!["1.3.1-beta".into()],
            download_page: LOADER_DOWNLOAD_PAGE.into(),
            needed_by: vec![ProductId("pd2r".into())],
        };
        round_trip(
            &guidance,
            json!({
                "found": null,
                "allowed": ["1.3.1-beta"],
                "download_page": "https://www.nexusmods.com/diablo2resurrected/mods/1119?tab=files",
                "needed_by": ["pd2r"]
            }),
        );
        let game = RunningGame {
            pid: 4242,
            image: PathBuf::from(r"C:\D2R\D2RLoader.exe"),
            since: 1_700_000_000,
        };
        let v = serde_json::to_value(Versioned::new(game.clone())).unwrap();
        assert_eq!(
            v["data"],
            json!({ "pid": 4242, "image": r"C:\D2R\D2RLoader.exe", "since": 1_700_000_000u64 })
        );
        round_trip(&game, v["data"].clone());
    }
}

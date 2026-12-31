//! What Rust sends the frontend, against the JSON in `src/ipc.samples.ts` (#427).
//! `tsc` checks the same JSON against the types in `src/ipc.ts`, so neither side
//! can change alone.

use serde::Serialize;
use serde_json::{from_value, json, Value};

use super::alpha_install::AlphaUpdateResult;
use super::news::SocialLink;
use super::*;
use crate::account::{AccountStatus, AlphaAccess};
use crate::alpha::sync::wire::{Catalog, Objective, Refused, Reward, Track};
use crate::alpha::sync::{LeagueStatus, PublicStandings, Standing, SyncState};
use crate::contract::*;
use crate::state::{DiagnosticsReport, InstalledRelease, PackedArchive};

/// One sample of every variant; a variant without one does not compile.
macro_rules! each {
    ($t:ty: $($p:pat => $v:expr),+ $(,)?) => {{
        let _ = |v: $t| match v { $($p => ()),+ };
        let all: Vec<$t> = vec![$($v),+];
        all
    }};
}

/// Every variant under its own name: its `tag` member, or the string it is.
fn keyed<T: Serialize>(tag: &str, all: Vec<T>) -> Value {
    let named = all.into_iter().map(|v| {
        let v = json!(v);
        let name = v.as_str().or(v[tag].as_str()).unwrap().to_owned();
        (name, v)
    });
    Value::Object(named.collect())
}

fn s(text: &str) -> String {
    text.to_owned()
}

/// By `src/ipc.ts` name. A type with nullable members has two samples: all set, all null.
fn samples() -> Value {
    let product = || ProductId(s("pd2r"));
    let error = || LauncherError::new(ErrorCode::DownloadFailed, "timeout");
    let file = |path: &str| RelativePath::new(path).unwrap();
    let release = || ReleaseSummary {
        release_id: s("pd2r-0.8.1"),
        display_version: s("0.8.1"),
    };
    let kind = OperationKind::Install;
    let report = || OutcomeReport {
        preserved: vec![file("lootfilter.json")],
        remaining: vec![s("notes.txt")],
        clean_install_backups: vec!["D2R/mods/backup".into()],
    };
    let conflict = || ConflictView::UnknownFile {
        path: file("notes.txt"),
    };
    let game = || RunningGame {
        pid: 7,
        image: "D2R/D2R.exe".into(),
        since: 1,
    };
    let installed = |full: bool| InstalledRelease {
        product_id: product(),
        release_id: s("pd2r-0.8.1"),
        display_version: s("0.8.1"),
        manifest_sha256: Sha256Digest::from_bytes([1; 32]).unwrap(),
        installed_at: 1,
        verified: true,
        packed_archive: full.then(|| PackedArchive {
            size: 2,
            sha256: Sha256Digest::from_bytes([2; 32]).unwrap(),
        }),
        d2r_location: full.then(|| "D2R".into()),
    };
    let guidance = |full: bool| LoaderGuidance {
        found: full.then(|| s("1.3.1")),
        allowed: vec![s("1.4.x")],
        download_page: s("https://example.invalid/loader"),
        needed_by: vec![product()],
    };
    let state = |full: bool| ProductState {
        product_id: product(),
        installed: full.then(|| installed(true)),
        recommended: full.then(release),
        running: full.then_some(kind),
        cancelling: false,
        location: full.then(|| LocationView {
            location: GameLocation {
                path: "D2R".into(),
                build: s("3.4.95032"),
                store: GameStore::BattleNet,
            },
            installed_products: vec![product()],
        }),
        readiness: Readiness::Ready,
        running_game: full.then(game),
        loader_guidance: full.then(|| guidance(true)),
        catalog: CatalogState::NotRefreshed,
        startup_failed: full.then_some(StartupFailed { exit_code: Some(1) }),
        mod_missing: false,
        coming_soon: false,
        running_product: full.then(product),
    };
    let progress = |full: bool| ProgressEvent {
        product_id: product(),
        kind,
        phase: Phase::Downloading,
        boundary: full.then_some(Boundary::TransactionOpened),
        bytes_done: full.then_some(1),
        bytes_total: full.then_some(2),
        files_done: full.then_some(3),
        files_total: full.then_some(4),
    };
    let notes = |full: bool| ReleaseNotes {
        release_id: s("pd2r-0.8.1"),
        display_version: s("0.8.1"),
        release_date: s("2026-12-01"),
        status: s("alpha"),
        notes: full.then(|| s("Notes")),
        header_image: full.then(|| s("https://github.com/example.png")),
    };
    let league = |full: bool| LeagueStatus::Available {
        season: full.then(|| s("s1")),
        account_id: full.then(|| s("acct-1")),
        eligible_until: full.then_some(1),
        sync: SyncState::None,
        public_standings: full.then(|| {
            let row = || Standing {
                rank: 1,
                character: s("Hero"),
                class: s("Druid"),
                level: 3,
                fallen: false,
            };
            PublicStandings {
                season: s("s1"),
                fetched_at: 1,
                softcore: vec![row()],
                hardcore: vec![row()],
            }
        }),
        update_available: Some(full),
    };
    let track = |full: bool| Track {
        season: s("s1"),
        build: s("pd2r-alpha-0.8.1"),
        frozen: false,
        end: full.then(|| s("2027-03-01T00:00:00Z")),
        catalog: Catalog {
            revision: 1,
            sha256: s("01"),
        },
        completed: 1,
        objectives: vec![Objective {
            id: s("obj"),
            label: s("Objective"),
            value: 1,
            target: 1,
            done: true,
        }],
        rewards: vec![Reward {
            id: s("tier"),
            label: s("Tier"),
            objectives: 1,
            reward: full.then(|| s("badge")),
            unlocked: true,
        }],
        facts: [(s("kills"), 1)].into(),
    };
    let update = |phase: fn(String, String) -> SelfUpdateStatus| phase(s("0.2.4"), s("0.2.5"));
    let tray = |action: TrayAction, full: bool| TrayRequest {
        action,
        product_id: product(),
        error: full.then(error),
    };
    let links = each!(SocialLink:
        SocialLink::Github => SocialLink::Github,
        SocialLink::Discord => SocialLink::Discord,
        SocialLink::Kofi => SocialLink::Kofi,
        SocialLink::Account => SocialLink::Account,
        SocialLink::Wheel => SocialLink::Wheel,
        SocialLink::Wiki => SocialLink::Wiki,
    );
    // Only read by Rust, so the names are written here.
    let link_names = ["github", "discord", "kofi", "account", "wheel", "wiki"];
    for (name, link) in link_names.iter().zip(&links) {
        assert_eq!(from_value::<SocialLink>(json!(name)).unwrap(), *link);
    }

    json!({
        "Versioned": Versioned::new(PingResponse {
            app_version: s("0.2.4"),
            display_name: s("Example Launcher"),
        }),
        "OperationKind": keyed("", each!(OperationKind:
            OperationKind::Install => OperationKind::Install,
            OperationKind::Adopt => OperationKind::Adopt,
            OperationKind::Repair => OperationKind::Repair,
            OperationKind::Update => OperationKind::Update,
            OperationKind::Uninstall => OperationKind::Uninstall,
            OperationKind::CleanInstall => OperationKind::CleanInstall,
        )),
        "OperationRequest": OperationRequest {
            product_id: product(),
            kind,
            consent_clean_install: false,
            record_only: false,
        },
        "GameStore": keyed("", each!(GameStore:
            GameStore::BattleNet => GameStore::BattleNet,
            GameStore::Unknown => GameStore::Unknown,
        )),
        "Readiness": keyed("status", each!(Readiness:
            Readiness::D2rMissing => Readiness::D2rMissing,
            Readiness::Running { .. } => Readiness::Running { since: 1 },
            Readiness::RecoveryRequired => Readiness::RecoveryRequired,
            Readiness::BuildUnsupported { .. } => Readiness::BuildUnsupported {
                found: s("3.5.1"),
                update_fixes: true,
            },
            Readiness::LoaderMissing => Readiness::LoaderMissing,
            Readiness::LoaderUnsupported { .. } => Readiness::LoaderUnsupported {
                found: s("1.3.1"),
                allowed: vec![s("1.4.x")],
                update_fixes: true,
            },
            Readiness::LoaderModified { .. } => Readiness::LoaderModified {
                file: s("D2RLoader.exe"),
                version: s("1.4.0"),
                update_fixes: true,
            },
            Readiness::NotInstalled => Readiness::NotInstalled,
            Readiness::RepairNeeded => Readiness::RepairNeeded,
            Readiness::UpdateAvailable => Readiness::UpdateAvailable,
            Readiness::Ready => Readiness::Ready,
        )),
        "CatalogState": keyed("status", each!(CatalogState:
            CatalogState::NotRefreshed => CatalogState::NotRefreshed,
            CatalogState::Refreshing => CatalogState::Refreshing,
            CatalogState::Refreshed { .. } => CatalogState::Refreshed { product_errors: vec![] },
            CatalogState::Failed { .. } => CatalogState::Failed { error: error() },
        )),
        "InstalledRelease": [installed(true), installed(false)],
        "LoaderGuidance": [guidance(true), guidance(false)],
        "ProductState": [state(true), state(false)],
        "StartupFailed": [
            StartupFailed { exit_code: Some(1) },
            StartupFailed { exit_code: None },
        ],
        "Conflict": keyed("type", each!(ConflictView:
            ConflictView::Setting { .. } => ConflictView::Setting {
                file: file("d2rloader.toml"),
                key: s("console"),
                required: s("false"),
                found: None,
            },
            ConflictView::UnknownFile { .. } => conflict(),
        )),
        "Inspection": InspectionView {
            product_id: product(),
            kind,
            release: release(),
            files_replaced_or_removed: 1,
            files_to_backup: 2,
            files_added: 3,
            files_kept: 4,
            preserved: vec![file("a.json")],
            backup_only: vec![file("b.json")],
            settings_reset: vec![conflict()],
            conflicts: vec![conflict()],
            space_needed: 5,
            download_bytes: 6,
            token: s("token"),
        },
        "Phase": keyed("", each!(Phase:
            Phase::Planning => Phase::Planning,
            Phase::Reusing => Phase::Reusing,
            Phase::Downloading => Phase::Downloading,
            Phase::Extracting => Phase::Extracting,
            Phase::Verifying => Phase::Verifying,
            Phase::Packing => Phase::Packing,
            Phase::Activating => Phase::Activating,
            Phase::Committing => Phase::Committing,
            Phase::CleaningUp => Phase::CleaningUp,
            Phase::Recovering => Phase::Recovering,
            Phase::Launching => Phase::Launching,
        )),
        "ProgressEvent": [progress(true), progress(false)],
        "OperationOutcome": keyed("status", each!(OperationOutcome:
            OperationOutcome::Succeeded { .. } => OperationOutcome::Succeeded {
                product_id: product(),
                kind,
                report: report(),
            },
            OperationOutcome::Cancelled { .. } => OperationOutcome::Cancelled {
                product_id: product(),
                kind,
            },
            OperationOutcome::Failed { .. } => OperationOutcome::Failed {
                product_id: product(),
                kind,
                error: error(),
            },
        )),
        "Recovery": keyed("", each!(RecoveryView:
            RecoveryView::Nothing => RecoveryView::Nothing,
            RecoveryView::RolledBack => RecoveryView::RolledBack,
            RecoveryView::RolledForward => RecoveryView::RolledForward,
        )),
        "ReleaseNotes": [notes(true), notes(false)],
        "Folder": keyed("", each!(Folder:
            Folder::Saves => Folder::Saves,
            Folder::Settings => Folder::Settings,
            Folder::ProductPlugins => Folder::ProductPlugins,
            Folder::GlobalPlugins => Folder::GlobalPlugins,
            Folder::CleanInstallBackup => Folder::CleanInstallBackup,
        )),
        "DiagnosticsPreview": DiagnosticsReport {
            text: s("report"),
            never_included: &["passwords"],
        },
        "TrayRequest": keyed("action", each!(TrayRequest:
            TrayRequest { action: TrayAction::ShowWhatHappened, .. } =>
                tray(TrayAction::ShowWhatHappened, true),
            TrayRequest { action: TrayAction::QuitWhileBusy, .. } =>
                tray(TrayAction::QuitWhileBusy, false),
        )),
        "LauncherUpdateStatus": keyed("phase", each!(SelfUpdateStatus:
            SelfUpdateStatus::UpToDate { .. } => SelfUpdateStatus::UpToDate { current: s("0.2.4") },
            SelfUpdateStatus::Available { .. } =>
                update(|current, next| SelfUpdateStatus::Available { current, next }),
            SelfUpdateStatus::Downloading { .. } =>
                update(|current, next| SelfUpdateStatus::Downloading { current, next, percent: 9 }),
            SelfUpdateStatus::Ready { .. } =>
                update(|current, next| SelfUpdateStatus::Ready { current, next }),
            SelfUpdateStatus::Restarting { .. } =>
                update(|current, next| SelfUpdateStatus::Restarting { current, next }),
            SelfUpdateStatus::Quitting { .. } =>
                update(|current, next| SelfUpdateStatus::Quitting { current, next }),
            SelfUpdateStatus::Updated { .. } =>
                update(|current, notes| SelfUpdateStatus::Updated { current, notes: Some(notes) }),
            SelfUpdateStatus::DownloadFailed { .. } =>
                update(|current, next| SelfUpdateStatus::DownloadFailed { current, next }),
            SelfUpdateStatus::SignatureRejected { .. } =>
                update(|current, next| SelfUpdateStatus::SignatureRejected { current, next }),
        )),
        "NewsState": keyed("status", each!(NewsState:
            NewsState::Ok { .. } => NewsState::Ok {
                items: vec![NewsItem {
                    tag: s("Guide"),
                    title: s("Title"),
                    summary: Some(s("Summary")),
                    published: s("2026-12-01"),
                }],
            },
            NewsState::Offline => NewsState::Offline,
        )),
        "SocialLink": keyed("", link_names.to_vec()),
        "AccountStatus": keyed("state", each!(AccountStatus:
            AccountStatus::Unavailable => AccountStatus::Unavailable,
            AccountStatus::SignedOut => AccountStatus::SignedOut,
            AccountStatus::SigningIn => AccountStatus::SigningIn,
            AccountStatus::SignedIn { .. } => AccountStatus::SignedIn {
                account_id: s("acct-1"),
                display_name: Some(s("Ann")),
            },
        )),
        "AlphaAccess": keyed("status", each!(AlphaAccess:
            AlphaAccess::SignedOut => AlphaAccess::SignedOut,
            AlphaAccess::Eligible => AlphaAccess::Eligible,
            AlphaAccess::NotEligible => AlphaAccess::NotEligible,
            AlphaAccess::Unavailable { .. } => AlphaAccess::Unavailable { retry_after: None },
        )),
        "AlphaKeptReason": keyed("", each!(Refused:
            Refused::AccessLost => Refused::AccessLost,
            Refused::Rejected => Refused::Rejected,
            Refused::SeasonClosed => Refused::SeasonClosed,
            Refused::Conflict => Refused::Conflict,
        )),
        "AlphaSync": keyed("state", each!(SyncState:
            SyncState::None => SyncState::None,
            SyncState::Pending { .. } => SyncState::Pending { retry_after: None },
            SyncState::Committed { .. } => SyncState::Committed { at: 1 },
            SyncState::KeptLocal { .. } => SyncState::KeptLocal { reason: None },
        )),
        "AlphaLeagueStatus": keyed("state", each!(LeagueStatus:
            LeagueStatus::Unavailable => LeagueStatus::Unavailable,
            LeagueStatus::Available { .. } => league(true),
        )),
        "AlphaLeagueStatusEmpty": league(false),
        "AlphaUpdateResult": AlphaUpdateResult {
            standard_updated: true,
            alpha_updated: true,
            release_id: s("pd2r-alpha-0.8.1"),
            display_version: s("0.8.1"),
        },
        "AlphaChallenges": [track(true), track(false)],
    })
}

#[test]
fn the_frontend_samples_are_what_rust_sends() {
    let ts = include_str!("../../../src/ipc.samples.ts").replace("\r\n", "\n");
    let shared = ts
        .split_once("export default ")
        .and_then(|(_, rest)| rest.split_once(" satisfies "))
        .and_then(|(text, _)| serde_json::from_str::<Value>(text).ok());
    let sent = samples();
    assert!(
        shared.as_ref() == Some(&sent),
        "Rust's IPC types changed. Put this JSON into src/ipc.samples.ts, then make \
         `npm run typecheck` pass by changing src/ipc.ts:\n{sent:#}"
    );
}

//! Automatic Alpha League save sync (#329).
//!
//! Before an Alpha launch [`AlphaSync::prepare`] recovers anything left by a
//! crash or tray quit, uploads pending progress, then pulls both modes with
//! `POST /v1/projects/{project}/seasons/{season}/{mode}/launch` (idempotent enrollment), verifies
//! every byte and publishes the profile into the one `PD2RLeague` save folder
//! with an atomic folder swap. Entry queues a new starter before its first departure.
//! After a verified departure (`pd2r-session.json`)
//! or process exit, [`AlphaSync::capture`] settles the complete save set into a
//! durable outbox and [`AlphaSync::flush`] uploads it.
//!
//! Isolation: the save folder belongs to one profile, (account, season, build);
//! another profile parks it whole in launcher data. Each upload is bound to the
//! account that played it ([`Account::send_as`]) and is only committed on a
//! matching receipt. Nothing is ever deleted: conflicts, refusals and loose files
//! are kept beside the outbox. Standard's saves are never read or written.

pub mod saves;
#[cfg(test)]
pub(crate) mod tests;
pub mod wire;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, TryLockError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::account::{Account, Limit, Method, Reply};
use crate::alpha::LEAGUE;
use crate::contract::{ErrorCode, LauncherError};
use crate::state::Redactor;
use saves::Unsettled;
use wire::{content_digest, sha256_hex, Files, Mode, Refused, Snapshot, EMPTY_DIGEST};

/// The Alpha season this build may join, fixed at build time; unset means this
/// build cannot launch Alpha League.
pub const SEASON: Option<&str> = option_env!("PROJECT_ALPHA_SEASON");

/// How long an `eligible` answer counts: the service's own role cache.
const ELIGIBLE_FOR: u64 = 300;
/// Retry after an outage with no `Retry-After`, and the longest wait honoured.
const RETRY_DEFAULT: u64 = 30;
const RETRY_MAX: u64 = 300;
/// [`AlphaSync::log_change`] problems that are not one upload, line or file.
/// Lines that can alternate need a problem each, or both repeat on every retry.
const CAPTURE: &str = "capture";
const NOT_QUEUED: &str = "local progress was not recovered or queued";
const ACCESS: &str = "access";
/// Rows kept per standings tab.
const TOP: usize = 5;
/// How often the public board is fetched, signed in or not; a `Retry-After`
/// only ever lengthens the wait (up to [`RETRY_MAX`]).
pub const PUBLIC_POLL: u64 = 120;
/// A board older than this is no longer shown as current.
const PUBLIC_STALE: u64 = 2 * RETRY_MAX;

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn err(code: ErrorCode, message: impl Into<String>) -> LauncherError {
    LauncherError::new(code, message)
}

fn season_closed() -> LauncherError {
    err(
        ErrorCode::AlphaSeasonClosed,
        "the Alpha League season has ended or is frozen",
    )
}

fn io_err(what: &str, e: io::Error) -> LauncherError {
    err(ErrorCode::Internal, format!("Alpha saves: {what}: {e}"))
}

/// A random 128-bit lowercase hex value: request IDs and `PD2R_ALPHA_RUN`.
pub fn random_hex() -> Result<String, LauncherError> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|_| err(ErrorCode::Internal, "no system randomness"))?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// Whose saves the folder holds: one account, season and mod build.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Profile {
    pub account_id: String,
    pub season: String,
    pub build: String,
}

impl Profile {
    fn id(&self) -> String {
        sha256_hex(format!("{}\0{}\0{}", self.account_id, self.season, self.build).as_bytes())[..32]
            .to_owned()
    }
}

fn line_id(account_id: &str, season: &str, mode: Mode) -> String {
    sha256_hex(format!("{account_id}\0{season}\0{}", mode.as_str()).as_bytes())[..32].to_owned()
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Owner {
    current: Option<Profile>,
    /// A swap in progress. Its line states apply only once the folder holds
    /// exactly `files`, so a crash never pairs old files with a newer base.
    next: Option<Swap>,
}

#[derive(Debug, Serialize, Deserialize)]
struct Swap {
    profile: Profile,
    files: BTreeMap<String, String>,
    lines: Vec<(String, Line)>,
}

/// The last verified server state of one (account, season, mode) line.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Line {
    account_id: String,
    season: String,
    mode: Option<Mode>,
    revision: u64,
    digest: String,
    content_digest: String,
    committed_at: Option<u64>,
    /// Local progress kept aside: a conflict, a refusal or a set that cannot be sent.
    kept_local: bool,
    /// The last upload was refused for lack of the Alpha role; it stays pending.
    access_lost: bool,
    /// Why the service refused the upload that set either flag, for the player
    /// only; `None`: a local problem or an unknown code.
    refused: Option<Refused>,
    /// Copies already kept aside, as [`kept_key`]: never queued or sent again
    /// on the base and build they were made on.
    #[serde(default)]
    kept: Vec<String>,
}

impl Line {
    /// Progress kept for a local problem: an earlier refusal is not its reason.
    fn kept_locally(&mut self) {
        self.kept_local = true;
        self.refused = None;
    }
}

/// A kept copy suppresses only the same bytes on the same base revision and
/// build: once a newer head is restored, identical bytes are new progress.
fn kept_key(digest: &str, base: u64, build: &str) -> String {
    format!("{digest}@{base}@{build}")
}

/// One durable pending upload: exactly the request that is (re)sent.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Upload {
    account_id: String,
    season: String,
    /// The Alpha release id it was played on; sent only while the service
    /// confirms this season and build (empty: never in scope).
    #[serde(default)]
    build: String,
    mode: Mode,
    base_revision: u64,
    request_id: String,
    content_digest: String,
    files: BTreeMap<String, String>,
    /// Frozen starter or possibly sent request: only identical bytes may go out.
    attempted: bool,
    retry_at: Option<u64>,
    /// Why the service last refused exactly this request, for the player only.
    refused: Option<Refused>,
}

/// What the UI may know (`get_alpha_league_status`, docs/specs/alpha-play-ui.md).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum LeagueStatus {
    Unavailable,
    Available {
        /// The one season this build joins ([`SEASON`]).
        season: Option<String>,
        /// The signed-in account the rest is about; never another account.
        account_id: Option<String>,
        eligible_until: Option<u64>,
        sync: SyncState,
        /// The public board, the same for everyone: never per account.
        public_standings: Option<PublicStandings>,
        /// True when an installed Alpha League profile is behind Standard or the
        /// build's pinned release (#367). Populated by `get_alpha_league_status`.
        #[serde(skip_serializing_if = "Option::is_none")]
        update_available: Option<bool>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum SyncState {
    None,
    Pending {
        retry_after: Option<u64>,
    },
    Committed {
        at: u64,
    },
    KeptLocal {
        /// `None`: no upload was refused, the code is unknown or several apply.
        reason: Option<Refused>,
    },
}

/// `GET /v1/projects/{project}/standings` as last fetched, for the build's season only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PublicStandings {
    pub season: String,
    pub fetched_at: u64,
    pub softcore: Vec<Standing>,
    pub hardcore: Vec<Standing>,
}

/// One public row. No ownership: a character name says nothing about an account.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Standing {
    pub rank: u32,
    pub character: String,
    pub class: String,
    pub level: u32,
    pub fallen: bool,
}

/// Eligibility and the service's active metadata, in memory only and for one
/// account. The public board is not part of it.
#[derive(Default, PartialEq)]
struct Cache {
    account_id: Option<String>,
    eligible_until: Option<u64>,
    season: Option<String>,
    build: Option<String>,
    frozen: bool,
    compatible_upload_builds: Vec<String>,
}

impl Cache {
    fn current(&self, me: &str) -> bool {
        self.account_id.as_deref() == Some(me) && self.eligible_until.is_some_and(|t| t > now())
    }
}

/// Both modes' verified heads, ready for [`AlphaSync::publish`].
#[derive(Debug, Clone)]
pub struct Pulled {
    pub profile: Profile,
    heads: Vec<(Mode, Snapshot)>,
    /// The confirmed challenge track, when the service gave one.
    track: Option<wire::Track>,
    catalog_pin: Option<String>,
    /// The track's pinned catalog bytes, verified, when the service gave them.
    catalog: Option<Vec<u8>>,
}

/// The verified roster at Play, extended only after a starter is durably queued.
pub(crate) struct Starters {
    profile: Profile,
    known: BTreeSet<String>,
    created: BTreeSet<(Mode, String)>,
}

impl Pulled {
    pub(crate) fn starters(&self) -> Starters {
        Starters {
            profile: self.profile.clone(),
            created: BTreeSet::new(),
            known: self
                .heads
                .iter()
                .flat_map(|(_, h)| h.files.keys())
                .filter(|n| n.ends_with(".d2s"))
                .map(|n| n.to_ascii_lowercase())
                .collect(),
        }
    }

    fn check_track(&self) -> Result<(), LauncherError> {
        let Some(pin) = &self.catalog_pin else {
            return Ok(());
        };
        let elapsed = |end: &str| wire::unix_seconds(end).is_some_and(|end| now() >= end);
        if let Some(track) = &self.track {
            if track.frozen || track.end.as_deref().is_some_and(elapsed) {
                return Err(season_closed());
            }
        }
        // The track and exact catalog bytes have already been verified by
        // challenges() and catalog(). Bind them to this Play's access answer.
        if let (Some(track), Some(bytes)) = (&self.track, &self.catalog) {
            if &track.catalog.sha256 == pin
                && track.file().len() <= 16 * 1024
                && serde_json::from_slice::<serde_json::Value>(bytes).is_ok_and(|c| {
                    c["schema"] == 1
                        && c["season"] == self.profile.season
                        && c["revision"] == track.catalog.revision
                        && c["objectives"].as_array().is_some_and(|rows| {
                            !rows.is_empty()
                                && rows
                                    .iter()
                                    .map(|r| &r["id"])
                                    .eq(track.objectives.iter().map(|o| &o.id))
                        })
                        && c["milestones"].as_array().is_some_and(|rows| {
                            rows.iter()
                                .map(|r| &r["id"])
                                .eq(track.rewards.iter().map(|r| &r.id))
                        })
                })
            {
                return Ok(());
            }
        }
        Err(err(
            ErrorCode::AccountUnavailable,
            "Alpha League challenge progress is unavailable",
        ))
    }
}

/// Writes the game's catalog, then its track, into `dir`, each atomically.
/// Without fresh `catalog` bytes the track is written only when the catalog
/// already in `dir` is the track's; otherwise the last confirmed pair stays.
fn hand_track(dir: &Path, track: &wire::Track, catalog: Option<&[u8]>) -> io::Result<()> {
    match catalog {
        Some(bytes) => saves::replace_file(dir, saves::CATALOG, bytes)?,
        None => {
            let on_disk = fs::read(dir.join(saves::CATALOG)).map(|b| sha256_hex(&b));
            if on_disk.ok().as_deref() != Some(track.catalog.sha256.as_str()) {
                return Ok(());
            }
        }
    }
    saves::replace_file(dir, saves::TRACK, track.file().as_bytes())
}

/// Re-checks the departure hint after the save set settled; `false` abandons.
pub type StillLeft<'a> = &'a dyn Fn() -> bool;

/// The sync engine. One per launcher; every disk step runs under one lock.
pub struct AlphaSync {
    root: PathBuf,
    live: PathBuf,
    season: Option<String>,
    lock: Mutex<()>,
    /// Held for a whole Alpha launch, so two launches never pull and publish at once.
    launching: Mutex<()>,
    cache: Mutex<Cache>,
    public: Mutex<Option<PublicStandings>>,
    settle: Duration,
    notify: Box<dyn Fn() + Send + Sync>,
    log: Box<dyn Fn(&str) + Send + Sync>,
    /// The last line logged per problem, so a retry that changes nothing is silent.
    logged: Mutex<BTreeMap<String, String>>,
}

impl AlphaSync {
    /// `root`: launcher-private data; `live`: the `PD2RLeague` save folder;
    /// `season`: the pinned season ([`SEASON`]); `notify`: emits
    /// `product-state-changed`; `log`: appends a line to the launcher log, called
    /// under the sync lock.
    pub fn new(
        root: PathBuf,
        live: PathBuf,
        season: Option<String>,
        notify: Box<dyn Fn() + Send + Sync>,
        log: Box<dyn Fn(&str) + Send + Sync>,
    ) -> Self {
        Self {
            root,
            live,
            season,
            lock: Mutex::new(()),
            launching: Mutex::new(()),
            cache: Mutex::new(Cache::default()),
            public: Mutex::new(None),
            settle: Duration::from_secs(2),
            notify,
            log,
            logged: Mutex::default(),
        }
    }

    // ---- log ----

    /// Logs `line` unless it is what `problem` logged last (#420). `line` never
    /// holds an account id, a name, save content or a path.
    fn log_change(&self, problem: &str, line: String) {
        let mut logged = self.logged.lock().unwrap_or_else(|e| e.into_inner());
        if logged.get(problem) != Some(&line) {
            (self.log)(&format!("alpha sync: {line}"));
            logged.insert(problem.to_owned(), line);
        }
    }

    /// `problem` is over: the next one logs again.
    fn log_over(&self, problem: &str) {
        let mut logged = self.logged.lock().unwrap_or_else(|e| e.into_inner());
        logged.remove(problem);
    }

    /// Passes `r` on, logging a failure as `what`.
    fn noted<T>(
        &self,
        problem: &str,
        what: &str,
        r: Result<T, LauncherError>,
    ) -> Result<T, LauncherError> {
        match &r {
            Ok(_) => self.log_over(problem),
            Err(e) => self.log_change(problem, format!("{what}: {}", e.message)),
        }
        r
    }

    /// Logs what became of an upload that did not commit; no `reply`: an outage.
    fn log_upload(&self, u: &Upload, reply: Option<&Reply>, action: &str) {
        let answer = reply.map_or("no answer".to_owned(), |r| {
            let (code, reason) = wire::refusal(&r.body);
            // The service starts a reason with the character it is about.
            let reason = match reason.split_once(": ") {
                Some((name, rest)) if !name.contains(' ') => rest,
                _ => &reason,
            };
            let names = u.files.keys().filter_map(|n| n.rsplit_once('.'));
            let private = names.map(|(stem, _)| stem.to_owned());
            let redactor = Redactor::new(private.chain([u.account_id.clone()]));
            let shown = |text: &str| {
                let line = text.chars().filter(|c| !c.is_control()).take(200);
                redactor.redact(&line.collect::<String>())
            };
            let (code, reason) = (shown(&code), shown(reason));
            format!("status={} code={code:?} reason={reason:?}", r.status)
        });
        let mode = u.mode.as_str();
        self.log_change(
            &u.request_id,
            format!("{mode} upload: {answer} action={action:?}"),
        );
    }

    /// Reports outbox entries nothing can send. Under the sync lock, so a file
    /// being replaced never counts as unreadable.
    fn log_unreadable(&self) {
        let entries = fs::read_dir(self.path(&["outbox"])).into_iter().flatten();
        for e in entries.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if name.ends_with(".json") {
                let entry = Self::read_json::<Upload>(&e.path());
                let _ = self.noted(&name, "an outbox entry cannot be read", entry);
            }
        }
    }

    #[cfg(test)]
    fn with_settle(mut self, settle: Duration) -> Self {
        self.settle = settle;
        self
    }

    /// Makes every pending upload due now, as if its retry time had passed.
    #[cfg(test)]
    fn due_now(&self) {
        for (path, mut u) in fs::read_dir(self.path(&["outbox"]))
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| Some((e.path(), Self::read_json::<Upload>(&e.path()).ok()??)))
        {
            u.retry_at = None;
            Self::write_json(&path, &u).unwrap();
        }
    }

    /// Expires the eligibility answer, as if its 300 s had passed.
    #[cfg(test)]
    fn expire_now(&self) {
        self.cache().eligible_until = Some(now().saturating_sub(1));
    }

    /// Ages the public board by `secs`, as if fetched that long ago.
    #[cfg(test)]
    fn age_public(&self, secs: u64) {
        if let Some(b) = self.public.lock().unwrap().as_mut() {
            b.fetched_at = b.fetched_at.saturating_sub(secs);
        }
    }

    /// The Alpha launch gate: `None` while another Alpha launch runs.
    pub fn try_launch(&self) -> Option<MutexGuard<'_, ()>> {
        try_hold(&self.launching)
    }

    pub fn available(&self) -> bool {
        self.season.is_some()
    }

    pub fn save_folder(&self) -> &Path {
        &self.live
    }

    /// The private staging inputs (#338): `manifest.json` and `archive.7z`.
    pub fn staging_dir(&self) -> PathBuf {
        self.root.join("staging")
    }

    pub(crate) fn season(&self) -> Result<&str, LauncherError> {
        self.season.as_deref().ok_or_else(|| {
            err(
                ErrorCode::AccountUnavailable,
                "this launcher build cannot launch Alpha League",
            )
        })
    }

    fn guard(&self) -> MutexGuard<'_, ()> {
        self.lock.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn cache(&self) -> MutexGuard<'_, Cache> {
        self.cache.lock().unwrap_or_else(|e| e.into_inner())
    }

    // ---- durable files ----

    fn path(&self, parts: &[&str]) -> PathBuf {
        parts.iter().fold(self.root.clone(), |p, s| p.join(s))
    }

    /// Where the whisper pipe keeps the last message shown per account (#405).
    pub(crate) fn whispers(&self) -> PathBuf {
        self.path(&["whispers.json"])
    }

    fn read_json<T: for<'de> Deserialize<'de>>(path: &Path) -> Result<Option<T>, LauncherError> {
        match fs::read(path) {
            Ok(b) => serde_json::from_slice(&b)
                .map(Some)
                .map_err(|_| err(ErrorCode::Internal, "Alpha sync state is unreadable")),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(io_err("reading sync state", e)),
        }
    }

    fn write_json<T: Serialize>(path: &Path, value: &T) -> Result<(), LauncherError> {
        crate::state::write_atomic(path, &serde_json::to_vec(value).expect("serializable"))
    }

    fn owner(&self) -> Result<Owner, LauncherError> {
        Ok(Self::read_json(&self.path(&["owner.json"]))?.unwrap_or_default())
    }

    fn line(&self, id: &str) -> Result<Option<Line>, LauncherError> {
        Self::read_json(&self.path(&["lines", &format!("{id}.json")]))
    }

    fn set_line(&self, id: &str, line: &Line) -> Result<(), LauncherError> {
        Self::write_json(&self.path(&["lines", &format!("{id}.json")]), line)
    }

    fn lines(&self) -> Vec<Line> {
        self.each_json("lines", |_| true)
    }

    fn uploads(&self) -> Vec<Upload> {
        self.each_json("outbox", |n| !n.ends_with(".next.json"))
    }

    fn each_json<T: for<'de> Deserialize<'de>>(
        &self,
        dir: &str,
        keep: impl Fn(&str) -> bool,
    ) -> Vec<T> {
        let Ok(entries) = fs::read_dir(self.path(&[dir])) else {
            return Vec::new();
        };
        entries
            .flatten()
            .filter(|e| {
                e.file_name()
                    .to_str()
                    .is_some_and(|n| n.ends_with(".json") && keep(n))
            })
            .filter_map(|e| Self::read_json(&e.path()).ok().flatten())
            .collect()
    }

    fn outbox(&self, id: &str, next: bool) -> PathBuf {
        let name = if next {
            format!("{id}.next.json")
        } else {
            format!("{id}.json")
        };
        self.path(&["outbox", &name])
    }

    /// Copies `files` to `kept/<line>-<time>/`, the local copy of a conflict or
    /// refusal. Returns once it is on disk.
    fn keep(&self, id: &str, files: &Files) -> Result<(), LauncherError> {
        let mut dir = self.path(&["kept", &format!("{id}-{}", now())]);
        let mut n = 0;
        while dir.exists() {
            n += 1;
            dir = self.path(&["kept", &format!("{id}-{}-{n}", now())]);
        }
        saves::write_files(&dir, files).map_err(|e| io_err("keeping local progress", e))
    }

    fn mark_kept(&self, id: &str) -> Result<(), LauncherError> {
        if let Some(mut line) = self.line(id)? {
            line.kept_locally();
            self.set_line(id, &line)?;
        }
        Ok(())
    }

    /// Keeps `files` aside once (a pull is about to replace them) and marks the line.
    fn keep_once(&self, id: &str, files: &Files, build: &str) -> Result<(), LauncherError> {
        let mut line = self.line(id)?.unwrap_or_default();
        let key = kept_key(&content_digest(files), line.revision, build);
        if !line.kept.contains(&key) {
            self.keep(id, files)?;
            line.kept.push(key);
        }
        line.kept_locally();
        self.set_line(id, &line)
    }

    // ---- status and the eligibility cache ----

    /// The league status for whoever is signed in now (`None`: nobody). Local
    /// only, no network: the background refresh keeps the cache.
    pub fn status(&self, signed_in: Option<&str>) -> LeagueStatus {
        if !self.available() {
            return LeagueStatus::Unavailable;
        }
        let (eligible_until, scope) = {
            let c = self.cache();
            match signed_in.filter(|me| c.current(me)) {
                Some(_) => (c.eligible_until, c.season.clone().zip(c.build.clone())),
                None => (None, None),
            }
        };
        let sync = signed_in.map_or(SyncState::None, |me| self.sync_of(me, scope));
        LeagueStatus::Available {
            season: self.season.clone(),
            account_id: signed_in.map(str::to_owned),
            eligible_until,
            sync,
            public_standings: self.public_board(),
            update_available: None,
        }
    }

    /// The last public board while it is this build's season and fresh.
    fn public_board(&self) -> Option<PublicStandings> {
        let board = self.public.lock().unwrap_or_else(|e| e.into_inner());
        board.clone().filter(|b| {
            Some(b.season.as_str()) == self.season.as_deref()
                && now() < b.fetched_at.saturating_add(PUBLIC_STALE)
        })
    }

    /// Whether `u` may be sent now: the service confirmed its season and build
    /// (`scope`), or, unconfirmed, it is this build's pinned season.
    fn in_scope(&self, u: &Upload, scope: Option<&(String, String)>) -> bool {
        match scope {
            Some((season, build)) => &u.season == season && &u.build == build,
            None => Some(u.season.as_str()) == self.season.as_deref(),
        }
    }

    fn sync_of(&self, account_id: &str, scope: Option<(String, String)>) -> SyncState {
        let season = self.season.as_deref().unwrap_or_default();
        let lines: Vec<Line> = self
            .lines()
            .into_iter()
            .filter(|l| l.account_id == account_id && l.season == season)
            .collect();
        let (uploads, out): (Vec<Upload>, Vec<Upload>) = self
            .uploads()
            .into_iter()
            .filter(|u| u.account_id == account_id)
            .partition(|u| self.in_scope(u, scope.as_ref()));
        // Another season's or build's upload is kept here, never sent to this one.
        let kept: Vec<_> = lines
            .iter()
            .filter(|l| l.kept_local || l.access_lost)
            .map(|l| l.refused)
            .chain(out.iter().map(|u| u.refused))
            .collect();
        if let Some(first) = kept.first() {
            let reason = first.filter(|_| kept.iter().all(|r| r == first));
            return SyncState::KeptLocal { reason };
        }
        if !uploads.is_empty() {
            let t = now();
            let retry_after = uploads
                .iter()
                .filter_map(|u| u.retry_at)
                .max()
                .map(|r| r.saturating_sub(t))
                .filter(|s| *s > 0);
            return SyncState::Pending { retry_after };
        }
        match lines.iter().filter_map(|l| l.committed_at).max() {
            Some(at) => SyncState::Committed { at },
            None => SyncState::None,
        }
    }

    /// Changes the cache and emits `product-state-changed` if that changed it.
    fn update_cache(&self, f: impl FnOnce(&mut Cache)) {
        let changed = {
            let mut c = self.cache();
            let before = (c.account_id.clone(), c.season.clone(), c.frozen);
            f(&mut c);
            before != (c.account_id.clone(), c.season.clone(), c.frozen)
        };
        if changed {
            (self.notify)();
        }
    }

    /// Clears everything: sign-out, another account, a refusal, an outage.
    fn forget(&self) {
        self.update_cache(|c| *c = Cache::default());
    }

    /// Clears the cache once it is not `signed_in`'s or its eligibility expired.
    /// The background loop calls it often, so expiry is announced promptly.
    pub fn forget_unless(&self, signed_in: Option<&str>) {
        let stale = {
            let c = self.cache();
            c.account_id.is_some() && !signed_in.is_some_and(|me| c.current(me))
        };
        if stale {
            self.forget();
        }
    }

    /// Records the answer of a role check for `account_id`: only `eligible` sets an
    /// expiry; anything else clears the cache at once.
    pub fn note_access(&self, account_id: Option<&str>, eligible: bool) {
        match (account_id, eligible) {
            (Some(a), true) => self.update_cache(|c| {
                if c.account_id.as_deref() != Some(a) {
                    *c = Cache::default();
                }
                c.account_id = Some(a.to_owned());
                c.eligible_until = Some(now() + ELIGIBLE_FOR);
            }),
            _ => self.forget(),
        }
    }

    /// An `eligible` answer with the service's active metadata.
    fn note_confirmed(&self, me: &str, access: &wire::Access) {
        self.update_cache(|c| {
            if c.account_id.as_deref() != Some(me) {
                *c = Cache::default();
            }
            c.account_id = Some(me.to_owned());
            c.eligible_until = Some(now() + ELIGIBLE_FOR);
            c.season.clone_from(&access.season);
            c.build.clone_from(&access.build);
            c.frozen = access.frozen != Some(false);
            c.compatible_upload_builds
                .clone_from(&access.compatible_upload_builds);
        });
    }

    // ---- access ----

    /// `GET /v1/projects/{project}/access` as `me`, noted in the cache: `Some` when eligible
    /// (with the service's season, build and freeze), `None` when refused. An
    /// outage or a lost session clears the cache and is an error.
    fn fetch_access(
        &self,
        account: &Account,
        me: &str,
    ) -> Result<Option<wire::Access>, LauncherError> {
        let reply = account
            .send_as(me, Method::Get, &LEAGUE.route("access"), None, Limit::Json)
            .inspect_err(|_| self.forget())?;
        let access = match reply.status {
            200 => serde_json::from_slice::<wire::Access>(&reply.body).ok(),
            403 => Some(wire::Access {
                eligible: false,
                challenge_catalog_sha256: None,
                season: None,
                build: None,
                frozen: None,
                modes: None,
                compatible_upload_builds: Vec::new(),
            }),
            _ => None,
        };
        let Some(access) = access else {
            self.forget();
            return Err(err(
                ErrorCode::AccountUnavailable,
                "the Alpha League service did not answer",
            ));
        };
        if !access.eligible {
            self.forget();
            return Ok(None);
        }
        self.note_confirmed(me, &access);
        Ok(Some(access))
    }

    /// The prelaunch role check: eligible now, for this pinned season and this
    /// installed Alpha build, not frozen, with both modes.
    pub fn check_access(
        &self,
        account: &Account,
        account_id: &str,
        build: &str,
    ) -> Result<Option<String>, LauncherError> {
        let season = self.season()?;
        let Some(access) = self.fetch_access(account, account_id)? else {
            return Err(err(
                ErrorCode::SignInRefused,
                "this account doesn't have Alpha League access",
            ));
        };
        if access.season.as_deref() == Some(season) && access.frozen == Some(true) {
            return Err(season_closed());
        }
        let modes = access.modes.unwrap_or_default();
        if access.season.as_deref() != Some(season)
            || access.build.as_deref() != Some(build)
            || access.frozen != Some(false)
            || !Mode::BOTH
                .iter()
                .all(|m| modes.iter().any(|x| x == m.as_str()))
        {
            return Err(err(
                ErrorCode::GameBuildUnsupported,
                "the Alpha League season or build does not match this install",
            ));
        }
        Ok(access.challenge_catalog_sha256)
    }

    // ---- recovery and capture ----

    /// Finishes or rolls back a swap a crash interrupted, then captures whatever
    /// the owner played since (a tray quit or crash after the game). Call only when
    /// no game runs.
    pub fn recover(&self) -> Result<(), LauncherError> {
        let _g = self.guard();
        self.recover_and_capture()
    }

    /// [`recover`](Self::recover) for the background loop, which holds the
    /// operation lock; also drops another account's track. Does nothing while an
    /// upload or a pull has the sync lock, since waiting would hold up Play and
    /// Quit (#413). The next pass does it.
    pub fn try_recover(&self, signed_in: Option<&str>) {
        let Some(_g) = try_hold(&self.lock) else {
            return;
        };
        let _ = self.recover_and_capture();
        self.drop_track_unless(signed_in);
    }

    fn recover_and_capture(&self) -> Result<(), LauncherError> {
        self.log_unreadable();
        let done = self
            .recover_locked()
            // No game runs, so nothing is moving: one read is settled.
            .and_then(|()| self.capture_locked(None, Duration::ZERO).map(|_| ()));
        self.noted(CAPTURE, NOT_QUEUED, done)
    }

    fn recover_locked(&self) -> Result<(), LauncherError> {
        saves::repair_swap(&self.live).map_err(|e| io_err("repairing the save folder", e))?;
        let mut owner = self.owner()?;
        if let Some(swap) = owner.next.take() {
            let now_there =
                saves::fingerprint(&self.live).map_err(|e| io_err("reading saves", e))?;
            if now_there == swap.files {
                self.finish_swap(&mut owner, swap)?;
            } else {
                Self::write_json(&self.path(&["owner.json"]), &owner)?;
            }
        }
        Ok(())
    }

    /// On a verified game entry, capture the first complete starter before a
    /// later autosave replaces it. Never manufacture save bytes or grant access.
    /// The service still validates the entire snapshot, including freshness.
    pub(crate) fn capture_starter(
        &self,
        starters: &mut Starters,
        still_in_game: &dyn Fn() -> bool,
    ) -> Result<bool, LauncherError> {
        let _g = self.guard();
        let profile = &starters.profile;
        if self.owner()?.current.as_ref() != Some(profile) {
            return Ok(false);
        }
        let names = saves::list(&self.live).map_err(|e| io_err("reading starter", e))?;
        for (name, path) in &names {
            let Some(stem) = name.strip_suffix(".d2s") else {
                continue;
            };
            if starters.known.contains(&name.to_ascii_lowercase()) {
                continue;
            }
            // A character can level up before the first sidecar is written.
            // Remember seeing level one, but never send the unpaired stub.
            let Ok(bytes) = fs::read(path) else { continue };
            let Some(mode) = wire::save_mode(&bytes) else {
                continue;
            };
            let key = (mode, name.to_ascii_lowercase());
            if bytes.get(0x1b) == Some(&1) {
                starters.created.insert(key);
            } else if !starters.created.contains(&key) {
                continue;
            }
            // The native creation stub precedes the first paired save; the
            // service also requires a shared stash for this exact mode.
            if !names.contains_key(&format!("{stem}.d2rl"))
                || !mode.stashes().iter().any(|n| names.contains_key(*n))
            {
                continue;
            };
            let id = line_id(&profile.account_id, &profile.season, mode);
            if self.line(&id)?.is_none() || self.outbox(&id, false).exists() {
                continue;
            }
            let Ok(files) = saves::settled(&self.live, mode, self.settle) else {
                continue;
            };
            if files.get(name) != Some(&bytes)
                || !mode.stashes().iter().any(|n| files.contains_key(*n))
                || !still_in_game()
            {
                continue;
            }
            let roster = files
                .keys()
                .filter(|n| n.ends_with(".d2s"))
                .map(|n| n.to_ascii_lowercase())
                .collect::<Vec<_>>();
            self.queue(profile, mode, &id, files, true)?;
            starters.known.extend(roster);
            return Ok(true);
        }
        Ok(false)
    }

    /// Settles the owner's save set for each mode and queues changed progress for
    /// upload. `still_left` (after a departure hint) is asked after the files
    /// settled; `false` (a rejoin) abandons the capture.
    /// Returns true only after a complete pass, including unchanged bytes.
    pub fn capture(&self, still_left: Option<StillLeft<'_>>) -> Result<bool, LauncherError> {
        let _g = self.guard();
        let done = self.capture_locked(still_left, self.settle);
        self.noted(CAPTURE, NOT_QUEUED, done)
    }

    fn capture_locked(
        &self,
        still_left: Option<StillLeft<'_>>,
        pause: Duration,
    ) -> Result<bool, LauncherError> {
        let Some(profile) = self.owner()?.current else {
            return Ok(false);
        };
        let mut settled = Vec::new();
        for mode in Mode::BOTH {
            let id = line_id(&profile.account_id, &profile.season, mode);
            match saves::settled(&self.live, mode, pause) {
                Ok(files) => {
                    self.log_over(&id);
                    settled.push((mode, id, files));
                }
                Err(Unsettled::Moving) => return Ok(false),
                Err(Unsettled::Io(e)) => return Err(io_err("reading saves", e)),
                // Mid-session the game may still be writing a pair; exit decides.
                Err(Unsettled::Set(wire::SetProblem::Incomplete(_))) if still_left.is_some() => {
                    return Ok(false)
                }
                // Incomplete at exit or unsendable: the files stay in place and are
                // kept before any pull replaces them; never uploaded.
                Err(Unsettled::Set(p)) => {
                    let (mode, rule) = (mode.as_str(), p.rule());
                    self.log_change(&id, format!("{mode} saves kept here, not queued: {rule}"));
                    self.mark_kept(&id)?;
                }
            }
        }
        if still_left.is_some_and(|f| !f()) {
            return Ok(false);
        }
        for (mode, id, files) in settled {
            self.queue(&profile, mode, &id, files, false)?;
        }
        Ok(true)
    }

    fn queue(
        &self,
        profile: &Profile,
        mode: Mode,
        id: &str,
        files: Files,
        starter: bool,
    ) -> Result<(), LauncherError> {
        let Some(line) = self.line(id)? else {
            return Ok(());
        };
        let digest = content_digest(&files);
        if digest == line.content_digest {
            return Ok(());
        }
        if files.is_empty() {
            // Committed files vanished: never "delete" the server copy, which the
            // next Play restores. Nothing failed to upload, so nothing to report.
            return Ok(());
        }
        let main: Option<Upload> = Self::read_json(&self.outbox(id, false))?;
        let next = main.as_ref().is_some_and(|u| u.attempted);
        if main.as_ref().is_some_and(|u| u.content_digest == digest) {
            return Ok(());
        }
        let base = match &main {
            // Played on from the possibly committed upload: it becomes the base.
            Some(u) if u.attempted => u.base_revision + 1,
            Some(u) => u.base_revision,
            None => line.revision,
        };
        if line.kept.contains(&kept_key(&digest, base, &profile.build)) {
            return Ok(());
        }
        let upload = Upload {
            account_id: profile.account_id.clone(),
            season: profile.season.clone(),
            build: profile.build.clone(),
            mode,
            base_revision: base,
            request_id: random_hex()?,
            content_digest: digest,
            files: wire::encode(&files),
            // Freeze registration even before the first network attempt.
            // Exit or crash recovery must queue progress behind these bytes.
            attempted: starter,
            retry_at: None,
            refused: None,
        };
        Self::write_json(&self.outbox(id, next), &upload)
    }

    // ---- upload ----

    /// Sends every due upload of the signed-in account, never another's, whose
    /// season and build the service confirms now; any other stays kept. Returns
    /// whether something sendable is still pending for it (unconfirmed: any).
    pub fn flush(&self, account: &Account) -> bool {
        let me = match account.status() {
            crate::account::AccountStatus::SignedIn { account_id, .. } => account_id,
            _ => return false,
        };
        if !self.uploads().iter().any(|u| u.account_id == me) {
            return false;
        }
        let cached = {
            let c = self.cache();
            c.season
                .clone()
                .zip(c.build.clone())
                .filter(|_| c.current(&me))
        };
        let scope = match cached {
            Some(s) => {
                self.log_over(ACCESS);
                Some(s)
            }
            None => {
                let access = self.fetch_access(account, &me).and_then(|a| {
                    a.ok_or_else(|| err(ErrorCode::SignInRefused, "no Alpha League access"))
                });
                self.noted(ACCESS, "uploads wait", access)
                    .ok()
                    .and_then(|a| a.season.zip(a.build))
            }
        };
        match scope {
            Some((season, build)) => self.flush_in(account, &me, &season, &build, false).0,
            None => true,
        }
    }

    /// Only an explicit launch/update may drain compatible older uploads. It
    /// also tries each waiting upload once, before its retry time.
    /// Compatibility never grants permission to play an earlier build.
    /// Returns whether something is still pending, and whether an answer in
    /// this pass (never a stored one) said the season is closed.
    fn flush_in(
        &self,
        account: &Account,
        me: &str,
        season: &str,
        build: &str,
        drain: bool,
    ) -> (bool, bool) {
        let _g = self.guard();
        let scope = (season.to_owned(), build.to_owned());
        let (mut changed, mut closed) = (false, false);
        // A commit may promote a follow-up upload, which is then due at once.
        let pending = loop {
            let (mut pending, mut resolved) = (false, false);
            for mut upload in self.uploads() {
                if upload.account_id != me || upload.season != season {
                    continue;
                }
                let prior = !self.in_scope(&upload, Some(&scope));
                if prior
                    && !(drain && {
                        let c = self.cache();
                        c.current(me)
                            && !c.frozen
                            && c.season.as_deref() == Some(season)
                            && c.build.as_deref() == Some(build)
                            && c.compatible_upload_builds.contains(&upload.build)
                    })
                {
                    continue;
                }
                // Further ahead than any wait we set: the PC clock went back.
                let t = now();
                if !drain && upload.retry_at.is_some_and(|r| r > t && r <= t + RETRY_MAX) {
                    pending = true;
                    continue;
                }
                match self.send(account, &mut upload, prior, &mut closed) {
                    Ok(done) => {
                        if done {
                            self.log_over(&upload.request_id);
                            self.log_over(&stopped(&upload));
                        }
                        changed = true;
                        resolved |= done;
                        pending |= !done;
                    }
                    Err(e) => {
                        let mode = upload.mode.as_str();
                        self.log_change(
                            &stopped(&upload),
                            format!("{mode} upload stopped: {}", e.message),
                        );
                        pending = true;
                        break;
                    }
                }
            }
            if !resolved || pending {
                break pending;
            }
        };
        if changed {
            (self.notify)();
        }
        (pending, closed)
    }

    /// One upload. `Ok(true)`: resolved (committed or kept aside); `Ok(false)`:
    /// pending with a retry time; `Err`: signed out, stop for now.
    fn send(
        &self,
        account: &Account,
        upload: &mut Upload,
        prior: bool,
        closed: &mut bool,
    ) -> Result<bool, LauncherError> {
        let id = line_id(&upload.account_id, &upload.season, upload.mode);
        let path = self.outbox(&id, false);
        if !upload.attempted {
            upload.attempted = true;
            Self::write_json(&path, upload)?;
        }
        let route = LEAGUE.season_route(&upload.season, upload.mode.as_str(), "snapshot");
        let body = json!({
            "base_revision": upload.base_revision,
            "request_id": upload.request_id,
            "content_digest": upload.content_digest,
            "files": upload.files,
        });
        let reply = match account.send_as(
            &upload.account_id,
            Method::Put,
            &route,
            Some(&body),
            Limit::Json,
        ) {
            Ok(r) => r,
            Err(e) if e.code == ErrorCode::NotSignedIn => return Err(e),
            Err(_) => {
                self.log_upload(upload, None, "retry");
                return self.later(&path, upload, None).map(|()| false);
            }
        };
        let refused = Refused::of(&reply.body);
        *closed |= refused == Some(Refused::SeasonClosed);
        match reply.status {
            200 => match wire::receipt(
                &reply.body,
                &upload.request_id,
                upload.base_revision,
                &upload.content_digest,
            ) {
                Some(r) => {
                    self.committed(&id, upload, r)?;
                    self.confirm_track(account, upload);
                    Ok(true)
                }
                // Not our receipt: never counted; the identical request goes again.
                None => {
                    self.log_upload(upload, Some(&reply), "not our receipt, retry");
                    self.later(&path, upload, None).map(|()| false)
                }
            },
            403 => {
                if let Some(mut line) = self.line(&id)? {
                    line.access_lost = true;
                    line.refused = refused;
                    self.set_line(&id, &line)?;
                }
                self.log_upload(upload, Some(&reply), "retry");
                upload.refused = refused;
                self.later(&path, upload, Some(RETRY_MAX)).map(|()| false)
            }
            401 => Err(err(ErrorCode::NotSignedIn, "the session ended")),
            // The service no longer serves this season: its confirmation is stale,
            // so nothing goes there again until a fresh answer brings it back.
            404 => {
                self.forget();
                self.log_upload(upload, Some(&reply), "retry");
                self.later(&path, upload, Some(RETRY_MAX)).map(|()| false)
            }
            // A rejected cutover must not turn a blocked update into a
            // successful one. Keep both requests intact for reconciliation.
            400 | 409 | 413 | 422 if prior => {
                self.log_upload(upload, Some(&reply), "kept, blocks the update");
                upload.refused = refused;
                self.later(&path, upload, Some(RETRY_MAX)).map(|()| false)
            }
            400 | 409 | 413 | 422 => {
                let aside = self.set_aside(&id, refused);
                let action = if aside.is_ok() {
                    "set aside"
                } else {
                    "not set aside, retry"
                };
                self.log_upload(upload, Some(&reply), action);
                aside?;
                Ok(true)
            }
            _ => {
                self.log_upload(upload, Some(&reply), "retry");
                self.later(&path, upload, reply.retry_after).map(|()| false)
            }
        }
    }

    fn later(
        &self,
        path: &Path,
        upload: &mut Upload,
        hint: Option<u64>,
    ) -> Result<(), LauncherError> {
        upload.retry_at = Some(now() + hint.unwrap_or(RETRY_DEFAULT).clamp(1, RETRY_MAX));
        Self::write_json(path, upload)
    }

    /// The server refused or conflicts: keep the local copy (and any later one),
    /// leave the server copy alone, never resend these files.
    fn set_aside(&self, id: &str, refused: Option<Refused>) -> Result<(), LauncherError> {
        let mut digests = Vec::new();
        for next in [false, true] {
            let path = self.outbox(id, next);
            if let Some(u) = Self::read_json::<Upload>(&path)? {
                self.keep(id, &decode_all(&u.files)?)?;
                digests.push(kept_key(&u.content_digest, u.base_revision, &u.build));
                fs::remove_file(&path).map_err(|e| io_err("clearing the outbox", e))?;
            }
        }
        if let Some(mut line) = self.line(id)? {
            line.kept_local = true;
            line.refused = refused;
            line.kept.extend(digests);
            self.set_line(id, &line)?;
        }
        Ok(())
    }

    fn committed(&self, id: &str, upload: &Upload, r: wire::Receipt) -> Result<(), LauncherError> {
        let mut line = self.line(id)?.unwrap_or(Line {
            account_id: upload.account_id.clone(),
            season: upload.season.clone(),
            mode: Some(upload.mode),
            ..Line::default()
        });
        line.revision = r.revision;
        line.digest = r.digest;
        line.content_digest = r.content_digest;
        line.committed_at = Some(now());
        line.access_lost = false;
        line.kept_local = false;
        line.refused = None;
        self.set_line(id, &line)?;
        let main = self.outbox(id, false);
        let next = self.outbox(id, true);
        match Self::read_json::<Upload>(&next)? {
            Some(mut n) => {
                n.base_revision = r.revision;
                Self::write_json(&main, &n)?;
                fs::remove_file(&next).map_err(|e| io_err("clearing the outbox", e))
            }
            None => fs::remove_file(&main).map_err(|e| io_err("clearing the outbox", e)),
        }
    }

    // ---- launch ----

    // The outbox is keyed by account, season and mode, not build. Read
    // both slots directly so an unreadable request cannot look like success.
    fn require_drained(&self, me: &str, season: &str) -> Result<(), LauncherError> {
        for mode in Mode::BOTH {
            let id = line_id(me, season, mode);
            for next in [false, true] {
                if Self::read_json::<Upload>(&self.outbox(&id, next))?.is_some() {
                    return Err(err(
                        ErrorCode::AccountUnavailable,
                        "Alpha progress on this PC has not uploaded yet",
                    ));
                }
            }
        }
        Ok(())
    }

    /// Called after checking access and excluding running games, before
    /// replacing either installation or pulling a replacement profile.
    pub(crate) fn drain_progress(
        &self,
        account: &Account,
        me: &str,
        build: &str,
    ) -> Result<(), LauncherError> {
        let season = self.season()?;
        self.recover()?;
        let (_, closed) = self.flush_in(account, me, season, build, true);
        let _g = self.guard();
        self.require_drained(me, season).map_err(|e| {
            if closed && e.code == ErrorCode::AccountUnavailable {
                season_closed()
            } else {
                e
            }
        })
    }

    /// The network half of an Alpha launch, for `account_id` (signed in, role
    /// just checked) on the installed Alpha `build`; call with no game running.
    /// Recovers and uploads pending progress, then enrolls and pulls both modes
    /// and verifies every byte. Writes nothing to the save folder: [`publish`]
    /// does, under the launcher's operation lock. Refuses on an outage or while
    /// this account's progress cannot upload yet.
    ///
    /// [`publish`]: AlphaSync::publish
    pub fn pull(
        &self,
        account: &Account,
        account_id: &str,
        build: &str,
        catalog_pin: Option<String>,
    ) -> Result<Pulled, LauncherError> {
        let season = self.season()?.to_owned();
        self.drain_progress(account, account_id, build)?;
        let mut heads = Vec::new();
        for mode in Mode::BOTH {
            let route = LEAGUE.season_route(&season, mode.as_str(), "launch");
            let reply = account.send_as(
                account_id,
                Method::Post,
                &route,
                Some(&json!({})),
                Limit::Snapshot,
            )?;
            match reply.status {
                200 => {}
                403 => {
                    self.forget();
                    return Err(err(
                        ErrorCode::SignInRefused,
                        "this account doesn't have Alpha League access",
                    ));
                }
                409 if Refused::of(&reply.body) == Some(Refused::SeasonClosed) => {
                    return Err(season_closed())
                }
                _ => {
                    return Err(err(
                        ErrorCode::AccountUnavailable,
                        "the Alpha League service did not answer",
                    ))
                }
            }
            let head = wire::snapshot(&reply.body, &season, mode)
                .map_err(|m| err(ErrorCode::VerificationFailed, m))?;
            heads.push((mode, head));
        }
        let profile = Profile {
            account_id: account_id.to_owned(),
            season,
            build: build.to_owned(),
        };
        // Legacy pilots allow a missing track. Pinned seasons require a fresh pair.
        let track = self.challenges(account, account_id, build).ok();
        let catalog = track
            .as_ref()
            .and_then(|t| Self::catalog(account, account_id, t));
        let pulled = Pulled {
            profile,
            heads,
            track,
            catalog,
            catalog_pin,
        };
        pulled.check_track()?;
        Ok(pulled)
    }

    /// `GET /v1/projects/{project}/challenges` as `me`, only for this build's season and the
    /// Alpha release `build`; anything else is refused and nothing is kept.
    pub fn challenges(
        &self,
        account: &Account,
        me: &str,
        build: &str,
    ) -> Result<wire::Track, LauncherError> {
        let season = self.season()?;
        let reply = account.send_as(
            me,
            Method::Get,
            &LEAGUE.route("challenges"),
            None,
            Limit::Json,
        )?;
        let still_me = matches!(account.status(),
            crate::account::AccountStatus::SignedIn { account_id, .. } if account_id == me);
        if !still_me {
            return Err(err(
                ErrorCode::NotSignedIn,
                "the account changed during the request",
            ));
        }
        let track = (reply.status == 200)
            .then(|| wire::track(&reply.body))
            .flatten()
            .ok_or_else(|| {
                err(
                    ErrorCode::AccountUnavailable,
                    "challenge progress is unavailable",
                )
            })?;
        if track.season != season || track.build != build {
            return Err(err(
                ErrorCode::GameBuildUnsupported,
                "the challenge season or build does not match this install",
            ));
        }
        Ok(track)
    }

    /// `GET /v1/projects/{project}/challenges/catalog` as `me`, at most 256 KiB: the pinned
    /// catalog's raw bytes, only when their SHA-256 is `track`'s.
    fn catalog(account: &Account, me: &str, track: &wire::Track) -> Option<Vec<u8>> {
        let path = LEAGUE.route("challenges/catalog");
        let reply = account
            .send_as(me, Method::Get, &path, None, Limit::Catalog)
            .ok()?;
        (reply.status == 200 && sha256_hex(&reply.body) == track.catalog.sha256)
            .then_some(reply.body)
    }

    /// After a matching receipt: the confirmed track replaces the game's file,
    /// only while the save folder holds the upload's own profile. Any failure
    /// keeps the last confirmed file.
    fn confirm_track(&self, account: &Account, upload: &Upload) {
        let profile = Profile {
            account_id: upload.account_id.clone(),
            season: upload.season.clone(),
            build: upload.build.clone(),
        };
        if self.owner().ok().and_then(|o| o.current) != Some(profile) {
            return;
        }
        if let Ok(track) = self.challenges(account, &upload.account_id, &upload.build) {
            let catalog = Self::catalog(account, &upload.account_id, &track);
            let _ = hand_track(&self.live, &track, catalog.as_deref());
        }
    }

    /// Removes the game's confirmed track once another account is signed in
    /// than the one whose profile the save folder holds. Call under the sync lock
    /// with no game running.
    fn drop_track_unless(&self, signed_in: Option<&str>) {
        let owner = self.owner().ok().and_then(|o| o.current);
        if let (Some(me), Some(cur)) = (signed_in, owner) {
            if cur.account_id != me {
                for name in [saves::TRACK, saves::CATALOG] {
                    let _ = fs::remove_file(self.live.join(name));
                }
            }
        }
    }

    /// Puts a [`pull`](AlphaSync::pull)'s profile into the save folder in one swap;
    /// call with no game running. Whatever the folder held that the server does not
    /// have is kept first.
    pub fn publish(&self, pulled: &Pulled) -> Result<(), LauncherError> {
        self.handoff().publish(pulled)
    }

    /// The sync lock for a profile handoff, taken before the account's session
    /// lock (#337): the lock order is operation, sync, session, epoch, the one an
    /// upload takes (sync, then session to send).
    pub fn handoff(&self) -> Handoff<'_> {
        Handoff {
            sync: self,
            _guard: self.guard(),
        }
    }

    /// Whether `pulled` is still the newest progress (#337), under the lock: a
    /// capture or upload since the pull would make its bytes stale. Settles what
    /// the folder holds first (no game runs), so a late local change shows as pending.
    fn still_fresh(&self, pulled: &Pulled) -> Result<(), LauncherError> {
        self.capture_locked(None, Duration::ZERO)?;
        let p = &pulled.profile;
        self.require_drained(&p.account_id, &p.season)?;
        let mut moved = false;
        for (mode, head) in &pulled.heads {
            let id = line_id(&p.account_id, &p.season, *mode);
            moved |= self.line(&id)?.is_some_and(|l| l.revision > head.revision);
        }
        if moved {
            return Err(err(
                ErrorCode::AccountUnavailable,
                "Alpha progress changed while starting; press Play again",
            ));
        }
        Ok(())
    }

    fn publish_locked(&self, pulled: &Pulled) -> Result<(), LauncherError> {
        pulled.check_track()?;
        let (profile, heads) = (&pulled.profile, &pulled.heads);
        let mut owner = self.owner()?;
        let parked = |p: &Profile| self.path(&["parked", &p.id()]);
        let staged = saves::suffixed(&self.live, ".pd2r-staging");
        let source = match &owner.current {
            Some(cur) if cur == profile => self.live.clone(),
            other => {
                // Never reuse another profile's (or nobody's) files as this one.
                let aside = match other {
                    Some(cur) => parked(cur),
                    None => self.path(&["loose", &format!("{}-{}", now(), random_hex()?)]),
                };
                if !saves::list(&self.live)
                    .map_err(|e| io_err("reading saves", e))?
                    .is_empty()
                {
                    saves::copy_flat(&self.live, &aside).map_err(|e| io_err("parking saves", e))?;
                }
                parked(profile)
            }
        };
        saves::remove_dir(&staged).map_err(|e| io_err("staging", e))?;
        saves::copy_flat(&source, &staged).map_err(|e| io_err("staging", e))?;
        let mut lines = Vec::new();
        for (mode, head) in heads {
            let id = line_id(&profile.account_id, &profile.season, *mode);
            let local = saves::read_mode(&staged, *mode).map_err(|e| io_err("staging", e))?;
            let digest = content_digest(&local);
            let line = self.line(&id)?;
            // Pending uploads are safe in the outbox; committed and kept copies too.
            let pending = [false, true].into_iter().try_fold(false, |found, next| {
                Self::read_json::<Upload>(&self.outbox(&id, next))
                    .map(|u| found || u.is_some_and(|u| u.content_digest == digest))
            })?;
            let known = digest == head.content_digest
                || digest == EMPTY_DIGEST
                || pending
                || line
                    .as_ref()
                    // A local copy of these bytes is already kept, whatever its base.
                    .is_some_and(|l| {
                        l.content_digest == digest
                            || l.kept
                                .iter()
                                .any(|k| k.split('@').next() == Some(digest.as_str()))
                    });
            if !known {
                self.keep_once(&id, &local, &profile.build)?;
            }
            for name in local.keys() {
                fs::remove_file(staged.join(name)).map_err(|e| io_err("staging", e))?;
            }
            saves::write_files(&staged, &head.files).map_err(|e| io_err("staging", e))?;
            // Re-read: keeping local files above may have marked it.
            let mut line = self.line(&id)?.unwrap_or_default();
            line.account_id.clone_from(&profile.account_id);
            line.season.clone_from(&profile.season);
            line.mode = Some(*mode);
            line.revision = head.revision;
            line.digest.clone_from(&head.digest);
            line.content_digest.clone_from(&head.content_digest);
            lines.push((id, line));
        }
        // The new track rides in the swap; without one the profile keeps its own.
        if let Some(track) = &pulled.track {
            hand_track(&staged, track, pulled.catalog.as_deref())
                .map_err(|e| io_err("staging", e))?;
        }
        let files = saves::fingerprint(&staged).map_err(|e| io_err("staging", e))?;
        let swap = Swap {
            profile: profile.clone(),
            files,
            lines,
        };
        owner.next = Some(swap);
        Self::write_json(&self.path(&["owner.json"]), &owner)?;
        saves::swap(&self.live, &staged).map_err(|e| io_err("replacing the save folder", e))?;
        let swap = owner.next.take().expect("set above");
        self.finish_swap(&mut owner, swap)?;
        saves::remove_dir(&parked(profile)).map_err(|e| io_err("unparking saves", e))
    }

    /// The folder now holds `swap`'s files: its lines and owner become current.
    fn finish_swap(&self, owner: &mut Owner, swap: Swap) -> Result<(), LauncherError> {
        for (id, line) in &swap.lines {
            self.set_line(id, line)?;
        }
        owner.current = Some(swap.profile);
        owner.next = None;
        Self::write_json(&self.path(&["owner.json"]), owner)
    }

    // ---- access and the public board ----

    /// Refreshes the signed-in account's access and active season (no launch,
    /// never a prompt); signed out clears the cache. Personal data only.
    pub fn refresh_access(&self, account: &Account) {
        if !self.available() {
            return;
        }
        match account.status() {
            crate::account::AccountStatus::SignedIn { account_id, .. } => {
                let _ = self.fetch_access(account, &account_id);
            }
            _ => self.forget(),
        }
    }

    /// Fetches the public board without any credential, whoever is signed in
    /// (or nobody), and keeps it only when it is this build's season, open and
    /// provisional; any failure clears it. Emits when the board changes. Returns
    /// how long to wait before the next fetch: [`PUBLIC_POLL`], or a longer
    /// `Retry-After`.
    pub fn refresh_public(&self, account: &Account) -> Duration {
        let Some(season) = self.season.as_deref() else {
            return Duration::from_secs(PUBLIC_POLL);
        };
        let (board, wait) = match account.public_standings() {
            Ok(r) if r.status == 200 => (wire::public_standings(&r.body, season, TOP), None),
            Ok(r) => (None, r.retry_after),
            Err(_) => (None, None),
        };
        let board = board.map(|(softcore, hardcore)| PublicStandings {
            season: season.to_owned(),
            fetched_at: now(),
            softcore,
            hardcore,
        });
        let changed = {
            let mut cur = self.public.lock().unwrap_or_else(|e| e.into_inner());
            std::mem::replace(&mut *cur, board.clone()) != board
        };
        if changed {
            (self.notify)();
        }
        Duration::from_secs(wait.map_or(PUBLIC_POLL, |w| w.clamp(PUBLIC_POLL, RETRY_MAX)))
    }
}

/// [`AlphaSync::handoff`]: holds the sync lock until dropped.
pub struct Handoff<'a> {
    sync: &'a AlphaSync,
    _guard: MutexGuard<'a, ()>,
}

impl Handoff<'_> {
    /// [`AlphaSync::publish`] under the held lock; refuses a stale pull and
    /// changes nothing then. Call with no game running.
    pub fn publish(&self, pulled: &Pulled) -> Result<(), LauncherError> {
        self.sync.recover_locked()?;
        self.sync.still_fresh(pulled)?;
        self.sync.publish_locked(pulled)?;
        // Under the lock, as an upload notifies: `notify` only emits an event.
        (self.sync.notify)();
        Ok(())
    }
}

fn decode_all(files: &BTreeMap<String, String>) -> Result<Files, LauncherError> {
    use base64::Engine;
    files
        .iter()
        .map(|(n, t)| {
            base64::engine::general_purpose::STANDARD
                .decode(t)
                .map(|b| (n.clone(), b))
                .map_err(|_| err(ErrorCode::Internal, "outbox entry unreadable"))
        })
        .collect()
}

/// The [`AlphaSync::log_change`] problem of a local failure on `u`, apart from the
/// service's answer to it (`request_id`): one pass can log both.
fn stopped(u: &Upload) -> String {
    format!("{} stopped", u.request_id)
}

/// `m` if it is free now; never waits.
fn try_hold(m: &Mutex<()>) -> Option<MutexGuard<'_, ()>> {
    match m.try_lock() {
        Ok(g) => Some(g),
        Err(TryLockError::Poisoned(e)) => Some(e.into_inner()),
        Err(TryLockError::WouldBlock) => None,
    }
}

/// `pd2r-session.json` as core-rules writes it (PD2R docs/alpha-session-hint.md).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Hint {
    pub version: u32,
    pub run: String,
    pub pid: u32,
    pub generation: u64,
    pub state: String,
}

impl Hint {
    pub fn left(&self) -> bool {
        self.state == "left"
    }
}

/// The hint for launch `run` in `live`; `None` when missing, malformed, of another
/// version or run, or in an unknown state.
pub fn read_hint(live: &Path, run: &str) -> Option<Hint> {
    let bytes = fs::read(live.join(saves::HINT)).ok()?;
    if bytes.len() > 4096 {
        return None;
    }
    let h: Hint = serde_json::from_slice(&bytes).ok()?;
    (h.version == 1
        && h.run == run
        && h.generation >= 1
        && matches!(h.state.as_str(), "in-game" | "left"))
    .then_some(h)
}

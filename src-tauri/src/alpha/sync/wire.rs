//! The league service's Alpha snapshot wire format (#329), checked before
//! anything is written: flat file names, canonical bounded base64, per-file and
//! total size caps, complete character pairs of the right mode, and the
//! `content_digest` recomputed from the decoded bytes.

use std::collections::BTreeMap;

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::alpha::LEAGUE;

/// One save line's mode. Standard never has one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    Softcore,
    Hardcore,
}

impl Mode {
    pub const BOTH: [Mode; 2] = [Mode::Softcore, Mode::Hardcore];

    pub fn as_str(self) -> &'static str {
        match self {
            Mode::Softcore => "softcore",
            Mode::Hardcore => "hardcore",
        }
    }

    /// The shared stash names this mode may hold: bank 3, then banks 1-2.
    pub fn stashes(self) -> [&'static str; 2] {
        match self {
            Mode::Softcore => [
                "ModernSharedStashSoftCoreV2.d2i",
                "SharedStashSoftCoreV2.d2i",
            ],
            Mode::Hardcore => [
                "ModernSharedStashHardCoreV2.d2i",
                "SharedStashHardCoreV2.d2i",
            ],
        }
    }

    /// The game's challenge facts file for this mode (PD2R season challenges).
    pub fn facts(self) -> String {
        format!("{}-{}.txt", LEAGUE.facts_prefix, self.as_str())
    }
}

/// A whole profile for one mode: flat file name to bytes.
pub type Files = BTreeMap<String, Vec<u8>>;

pub const MAX_FILE: usize = 1024 * 1024;
pub const MAX_TOTAL: usize = 8 * 1024 * 1024;
pub const MAX_CHARACTERS: usize = 24;
/// A facts file is 1 byte to 16 KiB.
pub const MAX_FACTS: usize = 16 * 1024;
/// `sha256("[]")`: the empty profile.
pub const EMPTY_DIGEST: &str = "4f53cda18c2baa0c0354bb5f9a3ecbe5ed12ab4d8e11ba873c2f11161202b945";

/// Offset of the status byte in a `.d2s`; bit 2 is Hardcore.
const STATUS: usize = 0x14;

pub fn sha256_hex(bytes: &[u8]) -> String {
    let d = Sha256::digest(bytes);
    d.iter().map(|b| format!("{b:02x}")).collect()
}

fn hex64(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// The service's `content_digest`: SHA-256 of `[[name,size,sha256],...]` sorted by
/// name, no whitespace.
pub fn content_digest(files: &Files) -> String {
    let list: Vec<(&str, usize, String)> = files
        .iter()
        .map(|(n, b)| (n.as_str(), b.len(), sha256_hex(b)))
        .collect();
    sha256_hex(&serde_json::to_vec(&list).expect("plain values serialize"))
}

/// `<name>.d2s` / `<name>.d2rl`: 2-15 characters, a letter first, then letters, `-`, `_`.
fn character_stem(name: &str) -> Option<(&str, bool)> {
    let (stem, save) = if let Some(s) = name.strip_suffix(".d2s") {
        (s, true)
    } else {
        (name.strip_suffix(".d2rl")?, false)
    };
    let ok = (2..=15).contains(&stem.len())
        && stem.as_bytes()[0].is_ascii_alphabetic()
        && stem
            .bytes()
            .all(|b| b.is_ascii_alphabetic() || b == b'-' || b == b'_');
    ok.then_some((stem, save))
}

/// Whether `name` is a file of `mode`'s synced profile by name alone.
pub fn synced_name(name: &str, mode: Mode) -> bool {
    character_stem(name).is_some() || mode.stashes().contains(&name) || name == mode.facts()
}

/// Whether a facts file says it is `mode`'s: header line 1, `mode` line 3.
fn facts_mode(bytes: &[u8], mode: Mode) -> bool {
    let mut lines = bytes.split(|b| *b == b'\n');
    lines.next() == Some(LEAGUE.facts_header.as_bytes())
        && lines.nth(1) == Some(format!("mode {}", mode.as_str()).as_bytes())
}

/// The mode a character save says it is, `None` when too short to tell.
pub fn save_mode(d2s: &[u8]) -> Option<Mode> {
    let status = *d2s.get(STATUS)?;
    Some(if status & 4 != 0 {
        Mode::Hardcore
    } else {
        Mode::Softcore
    })
}

/// Why a file set is not one complete profile of its mode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SetProblem {
    /// A name the service would refuse, or two names equal ignoring case.
    Name(String),
    /// A `.d2s` without its `.d2rl` or the other way round: not settled yet.
    Incomplete(String),
    /// A save of the other mode, or two stashes.
    Mixed(String),
    TooLarge,
}

impl SetProblem {
    /// For the log: which rule it broke, never the file's name.
    pub fn rule(&self) -> &'static str {
        match self {
            SetProblem::Name(_) => "a file name the service refuses",
            SetProblem::Incomplete(_) => "a character without both of its files",
            SetProblem::Mixed(_) => "files of both modes",
            SetProblem::TooLarge => "too large",
        }
    }
}

/// Checks `files` is one complete profile of `mode` within the service's limits.
pub fn check_set(files: &Files, mode: Mode) -> Result<(), SetProblem> {
    let mut seen = std::collections::HashSet::new();
    let (mut total, mut characters, mut stash) = (0usize, 0usize, None);
    for (name, bytes) in files {
        if !seen.insert(name.to_ascii_lowercase()) {
            return Err(SetProblem::Name(name.clone()));
        }
        if bytes.len() > MAX_FILE {
            return Err(SetProblem::TooLarge);
        }
        total += bytes.len();
        if mode.stashes().contains(&name.as_str()) {
            if stash.replace(name).is_some() {
                return Err(SetProblem::Mixed(name.clone()));
            }
            continue;
        }
        if *name == mode.facts() {
            if bytes.is_empty() || bytes.len() > MAX_FACTS {
                return Err(SetProblem::TooLarge);
            }
            if !facts_mode(bytes, mode) {
                return Err(SetProblem::Mixed(name.clone()));
            }
            continue;
        }
        let Some((stem, save)) = character_stem(name) else {
            return Err(SetProblem::Name(name.clone()));
        };
        let partner = if save {
            format!("{stem}.d2rl")
        } else {
            format!("{stem}.d2s")
        };
        if !files.contains_key(&partner) {
            return Err(SetProblem::Incomplete(name.clone()));
        }
        if save {
            characters += 1;
            if save_mode(bytes) != Some(mode) {
                return Err(SetProblem::Mixed(name.clone()));
            }
        }
    }
    if total > MAX_TOTAL || characters > MAX_CHARACTERS {
        return Err(SetProblem::TooLarge);
    }
    Ok(())
}

/// A verified snapshot from `POST .../launch` or `GET .../snapshot`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    pub revision: u64,
    pub digest: String,
    pub content_digest: String,
    pub files: Files,
}

// Unknown fields are ignored, so the service can add one (#414).
#[derive(Deserialize)]
struct RawSnapshot {
    season: String,
    mode: String,
    revision: u64,
    digest: String,
    content_digest: String,
    files: BTreeMap<String, String>,
}

/// Base64 that decodes to at most [`MAX_FILE`] bytes and re-encodes to itself.
fn decode(text: &str) -> Option<Vec<u8>> {
    if text.len() > MAX_FILE.div_ceil(3) * 4 {
        return None;
    }
    let bytes = STANDARD.decode(text).ok()?;
    (STANDARD.encode(&bytes) == text).then_some(bytes)
}

pub fn encode(files: &Files) -> BTreeMap<String, String> {
    files
        .iter()
        .map(|(n, b)| (n.clone(), STANDARD.encode(b)))
        .collect()
}

/// Parses and verifies a snapshot of `season`/`mode`. Every check runs before the
/// caller writes anything; any failure refuses the whole pull.
pub fn snapshot(body: &[u8], season: &str, mode: Mode) -> Result<Snapshot, String> {
    let raw: RawSnapshot =
        serde_json::from_slice(body).map_err(|_| "malformed snapshot".to_owned())?;
    if raw.season != season || raw.mode != mode.as_str() {
        return Err("snapshot of another season or mode".into());
    }
    if raw.revision < 1 || !hex64(&raw.digest) || !hex64(&raw.content_digest) {
        return Err("snapshot revision or digest malformed".into());
    }
    let mut files = Files::new();
    for (name, text) in &raw.files {
        let bytes = decode(text).ok_or("snapshot file not canonical bounded base64")?;
        files.insert(name.clone(), bytes);
    }
    check_set(&files, mode).map_err(|p| format!("snapshot file set refused: {p:?}"))?;
    if content_digest(&files) != raw.content_digest {
        return Err("snapshot content digest mismatch".into());
    }
    Ok(Snapshot {
        revision: raw.revision,
        digest: raw.digest,
        content_digest: raw.content_digest,
        files,
    })
}

/// A commit receipt from `PUT .../snapshot`; unknown fields are ignored (#414).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Receipt {
    pub revision: u64,
    pub request_id: String,
    pub digest: String,
    pub content_digest: String,
}

/// A receipt counts only when it names exactly the upload sent: request ID,
/// content digest, the revision after its base, and a well-formed digest.
pub fn receipt(body: &[u8], request_id: &str, base: u64, content_digest: &str) -> Option<Receipt> {
    let r: Receipt = serde_json::from_slice(body).ok()?;
    (r.request_id == request_id
        && r.content_digest == content_digest
        && Some(r.revision) == base.checked_add(1)
        && hex64(&r.digest))
    .then_some(r)
}

/// `{"error": code, "reason": text}` of a refusal, `""` for each when absent. The
/// text is the service's own and may name a character.
pub fn refusal(body: &[u8]) -> (String, String) {
    let v = serde_json::from_slice::<Value>(body).unwrap_or_default();
    let text = |key| v[key].as_str().unwrap_or_default().to_owned();
    (text("error"), text("reason"))
}

/// Why the service refused an upload, from the `error` code it sent (#425).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Refused {
    AccessLost,
    /// The save itself was not accepted.
    Rejected,
    /// The season has ended or is frozen.
    SeasonClosed,
    /// The league holds other progress than the upload was based on.
    Conflict,
}

impl Refused {
    /// `None` for a code this launcher does not know: never guess a reason.
    pub fn of(body: &[u8]) -> Option<Self> {
        match refusal(body).0.as_str() {
            "not_eligible" => Some(Self::AccessLost),
            "rejected" | "invalid_snapshot" | "digest_mismatch" | "too_large" => {
                Some(Self::Rejected)
            }
            "season_frozen" | "season_ended" => Some(Self::SeasonClosed),
            "conflict" => Some(Self::Conflict),
            _ => None,
        }
    }
}

// Only omission selects the legacy pilot. A present null or malformed pin
// must never silently turn a tracked Play into an untracked one.
fn catalog_pin<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    let pin = String::deserialize(d)?;
    if !hex64(&pin) {
        return Err(serde::de::Error::custom("invalid challenge catalog pin"));
    }
    Ok(Some(pin))
}

/// `GET /v1/projects/{project}/access` when eligible.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Access {
    pub eligible: bool,
    #[serde(default, deserialize_with = "catalog_pin")]
    pub challenge_catalog_sha256: Option<String>,
    #[serde(default)]
    pub season: Option<String>,
    #[serde(default)]
    pub build: Option<String>,
    #[serde(default)]
    pub frozen: Option<bool>,
    #[serde(default)]
    pub modes: Option<Vec<String>>,
    #[serde(default)]
    pub compatible_upload_builds: Vec<String>,
}

/// `GET /v1/projects/{project}/standings`: the account-free current boards.
#[derive(Deserialize)]
struct PublicBoard {
    season: String,
    frozen: bool,
    status: String,
    softcore: Vec<super::Standing>,
    hardcore: Vec<super::Standing>,
}

/// The top `top` rows of both modes, only for `season`'s open provisional board;
/// `None` when malformed, another season, frozen or not provisional.
pub fn public_standings(
    body: &[u8],
    season: &str,
    top: usize,
) -> Option<(Vec<super::Standing>, Vec<super::Standing>)> {
    let b: PublicBoard = serde_json::from_slice(body).ok()?;
    let cut = |rows: Vec<super::Standing>| rows.into_iter().take(top).collect();
    (b.season == season && !b.frozen && b.status == "provisional")
        .then(|| (cut(b.softcore), cut(b.hardcore)))
}

/// `GET /v1/projects/{project}/challenges`: the account's one Season Challenges track,
/// merged from both modes by the service. Counts and sizes come from the
/// season's pinned catalog, never from code.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Track {
    pub season: String,
    pub build: String,
    pub frozen: bool,
    /// The configured season end, `YYYY-MM-DDTHH:MM:SSZ`.
    #[serde(default)]
    pub end: Option<String>,
    pub catalog: Catalog,
    pub completed: u32,
    pub objectives: Vec<Objective>,
    pub rewards: Vec<Reward>,
    pub facts: BTreeMap<String, u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Catalog {
    pub revision: u64,
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Objective {
    pub id: String,
    pub label: String,
    pub value: u64,
    pub target: u64,
    pub done: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reward {
    pub id: String,
    pub label: String,
    /// Unlocks when this many objectives are done.
    pub objectives: u32,
    /// A cosmetic id, or none.
    pub reward: Option<String>,
    pub unlocked: bool,
}

/// A catalog id: `a-z`, `0-9`, `-`, 1-40 characters (PD2R catalog rules).
fn catalog_id(s: &str) -> bool {
    (1..=40).contains(&s.len())
        && s.bytes()
            .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'-'))
}

fn label(s: &str) -> bool {
    (1..=80).contains(&s.chars().count()) && !s.chars().any(char::is_control)
}

/// `YYYY-MM-DDTHH:MM:SSZ` as Unix seconds; `None` unless it is a real UTC
/// time from 1970 on.
pub fn unix_seconds(s: &str) -> Option<u64> {
    let b = s.as_bytes();
    let shape = b.len() == 20
        && b.iter().enumerate().all(|(i, c)| match i {
            4 | 7 => *c == b'-',
            10 => *c == b'T',
            13 | 16 => *c == b':',
            19 => *c == b'Z',
            _ => c.is_ascii_digit(),
        });
    if !shape {
        return None;
    }
    let n = |at: usize, len: usize| s[at..at + len].parse::<u64>().ok();
    let (y, m, d) = (n(0, 4)?, n(5, 2)?, n(8, 2)?);
    let (h, min, sec) = (n(11, 2)?, n(14, 2)?, n(17, 2)?);
    let leap = y % 4 == 0 && (y % 100 != 0 || y % 400 == 0);
    let month_days = [
        31,
        28 + u64::from(leap),
        31,
        30,
        31,
        30,
        31,
        31,
        30,
        31,
        30,
        31,
    ];
    if y < 1970
        || !(1..=12).contains(&m)
        || !(1..=month_days[m as usize - 1]).contains(&d)
        || h > 23
        || min > 59
        || sec > 59
    {
        return None;
    }
    // Days since 1970-01-01 in the proleptic Gregorian calendar, years from March.
    let (y, m) = if m <= 2 { (y - 1, m + 9) } else { (y, m - 3) };
    let (era, yoe) = (y / 400, y % 400);
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + (153 * m + 2) / 5 + d - 1;
    let days = era * 146_097 + doe - 719_468;
    Some(days * 86_400 + h * 3600 + min * 60 + sec)
}

impl Track {
    /// Whether the track is internally consistent; anything else is refused
    /// whole. Season and build are the caller's to compare.
    fn valid(&self) -> bool {
        let done = self.objectives.iter().filter(|o| o.done).count();
        let mut ids = std::collections::HashSet::new();
        let mut last = 0;
        self.catalog.revision >= 1
            && hex64(&self.catalog.sha256)
            && self
                .end
                .as_deref()
                .is_none_or(|e| unix_seconds(e).is_some())
            && self.completed as usize == done
            && self.objectives.iter().all(|o| {
                ids.insert(o.id.as_str())
                    && catalog_id(&o.id)
                    && label(&o.label)
                    && o.target >= 1
                    && o.value <= o.target
                    && o.done == (o.value == o.target)
            })
            && self.rewards.iter().all(|r| {
                let grows = r.objectives > last;
                last = r.objectives;
                ids.insert(r.id.as_str())
                    && catalog_id(&r.id)
                    && label(&r.label)
                    && grows
                    && r.objectives as usize <= self.objectives.len()
                    && r.unlocked == (self.completed >= r.objectives)
                    && r.reward
                        .as_deref()
                        .is_none_or(|c| !c.is_empty() && !c.chars().any(char::is_control))
            })
            && self
                .facts
                .keys()
                .all(|k| !k.is_empty() && k.bytes().all(|b| b.is_ascii_graphic()))
    }

    /// The confirmed-track file the game reads (PD2R
    /// `docs/features/season-challenges/`, "Confirmed-track file").
    pub fn file(&self) -> String {
        let state = if self.frozen { "closed" } else { "open" };
        let mut out = format!(
            "{}\nseason {}\nrevision {}\ncatalog-sha256 {}\nstate {state}\n",
            LEAGUE.track_header, self.season, self.catalog.revision, self.catalog.sha256
        );
        if let Some(end) = self.end.as_deref().and_then(unix_seconds) {
            out += &format!("end {end}\n");
        }
        for o in &self.objectives {
            let done = if o.done { " done" } else { "" };
            out += &format!("objective {} {} {}{done}\n", o.id, o.value, o.target);
        }
        for r in &self.rewards {
            let state = if r.unlocked { "unlocked" } else { "locked" };
            out += &format!("milestone {} {state}\n", r.id);
        }
        out
    }
}

/// Parses a challenges answer; `None` when malformed or inconsistent.
pub fn track(body: &[u8]) -> Option<Track> {
    serde_json::from_slice::<Track>(body)
        .ok()
        .filter(Track::valid)
}

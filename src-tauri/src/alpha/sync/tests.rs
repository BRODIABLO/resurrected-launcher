//! Alpha sync against a disposable loopback HTTPS league mock (#329), with
//! temporary data and save folders. No real service, game or account.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use serde_json::{json, Value};

use super::wire::*;
use super::*;
use crate::account::grant::tests::{no_looks, FakeKey};
use crate::account::tests::{browser, samples, Answer, Hit, Memory, Mock, Sample};
use crate::account::AlphaAccess;

pub(crate) const S1: &str = "s1";
const BUILD: &str = "pd2r-alpha-0.8.1-alpha";

#[derive(Clone)]
pub(crate) struct Rev {
    files: Files,
    content_digest: String,
    digest: String,
}

/// The service's snapshot store, enough of it to test the client.
#[derive(Default)]
pub(crate) struct League {
    lines: HashMap<(String, String, String), Vec<Rev>>,
    receipts: HashMap<String, (u64, String, Value)>,
    eligible: HashSet<String>,
    /// (method + " " + path prefix, answer) used once, before the real handler.
    forced: Vec<(String, Answer)>,
    /// The public board's rows, both modes.
    rows: Vec<Value>,
    /// A single-season service: its season, and every other season's route is
    /// 404 (`None`: any season, access says `S1`).
    active: Option<String>,
    /// The build access confirms (`None`: `BUILD`).
    pub(crate) build: Option<String>,
    pub(crate) compatible_upload_builds: Vec<String>,
    /// Who a browser sign-in signs in as.
    pub(crate) sign_in_as: String,
    frozen: bool,
    /// The public board answers this season instead of the active one.
    board_season: Option<String>,
    /// `GET /v1/projects/pd2r/challenges` for every eligible account (`None`: 404).
    pub(crate) track: Option<Value>,
    /// `GET /v1/projects/pd2r/challenges/catalog`'s bytes (`None`: 404).
    catalog: Option<String>,
}

/// The pinned catalog the mock serves by default; [`track_json`] names its SHA-256.
const CATALOG_JSON: &str = r#"{"catalog":1,"season":"s1","objectives":[]}"#;

fn rev_digest(n: u64, c: &str) -> String {
    sha256_hex(format!("{n}:{c}").as_bytes())
}

fn snapshot_json(season: &str, mode: &str, n: u64, rev: &Rev) -> String {
    json!({
        "season": season, "mode": mode, "revision": n, "digest": rev.digest,
        "content_digest": rev.content_digest, "files": encode(&rev.files),
    })
    .to_string()
}

fn handle(league: &Mutex<League>, hit: &Hit) -> Answer {
    let mut l = league.lock().unwrap();
    let key = format!("{} {}", hit.method, hit.path);
    if let Some(i) = l
        .forced
        .iter()
        .position(|(p, _)| key.starts_with(p.as_str()))
    {
        return l.forced.remove(i).1;
    }
    if hit.path == "/v1/projects/pd2r/standings" {
        // Like the service: no credential read, the same answer for every viewer.
        let season = l
            .board_season
            .clone()
            .or_else(|| l.active.clone())
            .unwrap_or_else(|| S1.into());
        let rows = if l.frozen { vec![] } else { l.rows.clone() };
        let body = json!({"season": season, "frozen": l.frozen, "status": "provisional",
            "softcore": rows, "hardcore": rows});
        return Answer::new(200, body.to_string());
    }
    if hit.path == "/v1/auth/start" {
        let url = "https://discord.com/oauth2/authorize?client_id=1&state=srv";
        return Answer::new(
            200,
            json!({"authorization_url": url, "state": "st-1"}).to_string(),
        );
    }
    if hit.path == "/v1/auth/exchange" {
        let acct = l.sign_in_as.clone();
        let body = json!({"account_id": acct, "access_token": format!("at-{acct}"),
            "refresh_token": format!("rt-{acct}"), "expires_in": 900});
        return Answer::new(200, body.to_string());
    }
    if hit.path == "/v1/auth/logout" {
        return Answer::new(204, "");
    }
    if hit.path == "/v1/auth/refresh" {
        let rt = hit.body["refresh_token"].as_str().unwrap_or("");
        let acct = rt.strip_prefix("rt-").unwrap_or("");
        let body = json!({"account_id": acct, "access_token": format!("at-{acct}"),
            "refresh_token": rt, "expires_in": 900});
        return Answer::new(200, body.to_string());
    }
    let acct = hit
        .auth
        .as_deref()
        .and_then(|a| a.strip_prefix("Bearer at-"))
        .unwrap_or("")
        .to_owned();
    // Whispers (#405) while a game runs: an outage here, answered as one.
    if hit.path.starts_with("/v1/projects/pd2r/market/") {
        return Answer::new(503, r#"{"error":"unavailable"}"#);
    }
    if hit.path == "/v1/account/grant" {
        return Answer::new(200, no_looks(hit.body["device"].as_str().unwrap()));
    }
    if hit.path == "/v1/projects/pd2r/access" {
        let body = if l.eligible.contains(&acct) {
            json!({"eligible": true, "season": l.active.as_deref().unwrap_or(S1),
                "build": l.build.as_deref().unwrap_or(BUILD), "tables": "t",
                "compatible_upload_builds": l.compatible_upload_builds,
                "frozen": l.frozen, "modes": ["softcore", "hardcore"]})
        } else {
            json!({"eligible": false})
        };
        return Answer::new(200, body.to_string());
    }
    if !l.eligible.contains(&acct) {
        return Answer::new(403, r#"{"error":"not_eligible"}"#);
    }
    if hit.path == "/v1/projects/pd2r/challenges/catalog" {
        return match &l.catalog {
            Some(c) => Answer::new(200, c.clone()),
            None => Answer::new(404, r#"{"error":"not_found"}"#),
        };
    }
    if hit.path == "/v1/projects/pd2r/challenges" {
        return match &l.track {
            Some(t) => Answer::new(200, t.to_string()),
            None => Answer::new(404, r#"{"error":"not_found"}"#),
        };
    }
    let parts: Vec<&str> = hit.path.split('/').collect();
    let (season, mode, what) = (parts[5].to_owned(), parts[6].to_owned(), parts[7]);
    if l.active.as_ref().is_some_and(|a| *a != season) {
        return Answer::new(404, r#"{"error":"not_found"}"#);
    }
    let line = (acct.clone(), season.clone(), mode.clone());
    match (hit.method.as_str(), what) {
        ("POST", "launch") => {
            let revs = l.lines.entry(line).or_default();
            if revs.is_empty() {
                revs.push(Rev {
                    files: Files::new(),
                    content_digest: EMPTY_DIGEST.into(),
                    digest: rev_digest(1, EMPTY_DIGEST),
                });
            }
            let n = revs.len() as u64;
            Answer::new(200, snapshot_json(&season, &mode, n, revs.last().unwrap()))
        }
        ("PUT", "snapshot") => {
            let b = &hit.body;
            let rid = b["request_id"].as_str().unwrap().to_owned();
            let base = b["base_revision"].as_u64().unwrap();
            if let Some((rb, rc, receipt)) = l.receipts.get(&rid) {
                return if *rb == base && rc == b["content_digest"].as_str().unwrap() {
                    Answer::new(200, receipt.to_string())
                } else {
                    Answer::new(409, r#"{"error":"conflict"}"#)
                };
            }
            let files: Files = b["files"]
                .as_object()
                .unwrap()
                .iter()
                .map(|(n, t)| (n.clone(), STANDARD.decode(t.as_str().unwrap()).unwrap()))
                .collect();
            let c = content_digest(&files);
            if c != b["content_digest"] {
                return Answer::new(400, r#"{"error":"digest_mismatch"}"#);
            }
            let revs = l.lines.entry(line).or_default();
            if base != revs.len() as u64 {
                return Answer::new(409, r#"{"error":"conflict"}"#);
            }
            let n = base + 1;
            let digest = rev_digest(n, &c);
            revs.push(Rev {
                files,
                content_digest: c.clone(),
                digest: digest.clone(),
            });
            let receipt =
                json!({"revision": n, "request_id": rid, "digest": digest, "content_digest": c});
            l.receipts.insert(rid, (base, c, receipt.clone()));
            Answer::new(200, receipt.to_string())
        }
        _ => Answer::new(404, r#"{"error":"not_found"}"#),
    }
}

/// A request the league mock holds once: (path, entered, released).
type Gate = (String, Sender<()>, Receiver<()>);

pub(crate) struct World {
    pub(crate) mock: Mock,
    pub(crate) league: Arc<Mutex<League>>,
    pub(crate) dir: tempfile::TempDir,
    notified: Arc<AtomicUsize>,
    logged: Arc<Mutex<Vec<String>>>,
    pub(crate) redirect: Arc<Mutex<String>>,
    gate: Arc<Mutex<Option<Gate>>>,
    /// The device key of every [`World::account`].
    pub(crate) key: FakeKey,
}

impl World {
    pub(crate) fn new() -> Self {
        let league = Arc::new(Mutex::new(League {
            catalog: Some(CATALOG_JSON.into()),
            ..League::default()
        }));
        let redirect = Arc::new(Mutex::new(String::new()));
        let gate = Arc::new(Mutex::new(None::<Gate>));
        let (l2, r2, g2) = (league.clone(), redirect.clone(), gate.clone());
        let mock = Mock::serve_with(move |hit| {
            if hit.path == "/v1/auth/start" {
                *r2.lock().unwrap() = hit.body["redirect_uri"].as_str().unwrap().to_owned();
            }
            let held = g2.lock().unwrap().take_if(|(p, ..)| *p == hit.path);
            if let Some((_, entered, released)) = held {
                entered.send(()).unwrap();
                released.recv().unwrap();
            }
            handle(&l2, hit)
        });
        for a in ["a", "b"] {
            league.lock().unwrap().eligible.insert(a.into());
        }
        league.lock().unwrap().sign_in_as = "b".into();
        Self {
            mock,
            league,
            dir: tempfile::tempdir().unwrap(),
            notified: Arc::new(AtomicUsize::new(0)),
            logged: Arc::default(),
            redirect,
            gate,
            key: FakeKey::default(),
        }
    }

    /// Holds the next request to `path` until the returned sender is used; the
    /// receiver hears when it arrived.
    pub(crate) fn hold(&self, path: &str) -> (Receiver<()>, Sender<()>) {
        let (entered_tx, entered) = channel();
        let (release, released) = channel();
        *self.gate.lock().unwrap() = Some((path.into(), entered_tx, released));
        (entered, release)
    }

    /// Where every [`World::account`] keeps its signed grants (#432).
    pub(crate) fn grants(&self) -> PathBuf {
        self.dir.path().join("grants.json")
    }

    /// `id`'s stored device session; a browser sign-in signs in as
    /// [`League::sign_in_as`].
    pub(crate) fn account(&self, id: &str) -> Account {
        Account::new(
            Some(self.mock.service()),
            Box::new(Memory::signed_in(id, &format!("rt-{id}"))),
            Box::new(Memory::default()),
            browser(
                self.redirect.clone(),
                "state=st-1&code=code-1",
                Arc::default(),
            ),
        )
        .with_grants(self.grants(), Box::new(self.key.clone()))
    }

    pub(crate) fn sync_for(&self, season: &str) -> AlphaSync {
        let (n, l) = (self.notified.clone(), self.logged.clone());
        AlphaSync::new(
            self.dir.path().join("data"),
            self.live(),
            Some(season.to_owned()),
            Box::new(move || {
                n.fetch_add(1, Ordering::SeqCst);
            }),
            Box::new(move |line| l.lock().unwrap().push(line.to_owned())),
        )
        .with_settle(Duration::from_millis(5))
    }

    pub(crate) fn sync(&self) -> AlphaSync {
        self.sync_for(S1)
    }

    pub(crate) fn dir_path(&self) -> &Path {
        self.dir.path()
    }

    pub(crate) fn live(&self) -> PathBuf {
        self.dir.path().join("saves").join("PD2RLeague")
    }

    fn launch(
        &self,
        sync: &AlphaSync,
        account: &Account,
        id: &str,
        build: &str,
    ) -> Result<(), LauncherError> {
        let pulled = sync.pull(account, id, build, None)?;
        sync.publish(&pulled)
    }

    fn puts(&self) -> Vec<Hit> {
        self.mock
            .hits_all()
            .into_iter()
            .filter(|h| h.method == "PUT")
            .collect()
    }

    pub(crate) fn force(&self, prefix: &str, answer: Answer) {
        self.league
            .lock()
            .unwrap()
            .forced
            .push((prefix.into(), answer));
    }

    /// The next request `s` answers gets that answer (#423). A refused token is
    /// renewed once, so a 401 answers both tries.
    pub(crate) fn sample(&self, s: &Sample) {
        for _ in 0..=usize::from(s.status == 401) {
            self.force(&s.request, s.answer());
        }
    }

    /// Fails unless every forced answer was asked for.
    pub(crate) fn all_sent(&self) {
        let left: Vec<_> = self.league.lock().unwrap().forced.drain(..).collect();
        assert!(left.is_empty(), "never asked: {}", left[0].0);
    }

    pub(crate) fn server(&self, acct: &str, mode: &str) -> Vec<Rev> {
        self.league
            .lock()
            .unwrap()
            .lines
            .get(&(acct.into(), S1.into(), mode.into()))
            .cloned()
            .unwrap_or_default()
    }

    pub(crate) fn play(&self, files: &[(&str, Vec<u8>)]) {
        for (n, b) in files {
            fs::write(self.live().join(n), b).unwrap();
        }
    }

    fn live_files(&self) -> Vec<String> {
        saves::list(&self.live()).unwrap().into_keys().collect()
    }
}

/// A `.d2s` the mode check accepts; `tag` makes saves differ.
fn d2s(hardcore: bool, tag: u8) -> Vec<u8> {
    let mut b = vec![tag; 0x40];
    b[0x14] = if hardcore { 4 } else { 0 };
    b
}

fn pair(name: &str, hardcore: bool, tag: u8) -> [(String, Vec<u8>); 2] {
    [
        (format!("{name}.d2s"), d2s(hardcore, tag)),
        (format!("{name}.d2rl"), vec![tag; 8]),
    ]
}

pub(crate) fn session(tag: u8) -> Vec<(&'static str, Vec<u8>)> {
    let [s, r] = pair("Amazona", false, tag);
    vec![
        (Box::leak(s.0.into_boxed_str()), s.1),
        (Box::leak(r.0.into_boxed_str()), r.1),
        ("ModernSharedStashSoftCoreV2.d2i", vec![b'J', b'M', tag]),
    ]
}

#[test]
fn starter_survives_recovery_before_the_first_send() {
    let w = World::new();
    let s = w.sync();
    let a = w.account("a");
    let p = s.pull(&a, "a", BUILD, None).unwrap();
    s.publish(&p).unwrap();
    let mut roster = p.starters();
    w.play(&session(41));
    assert!(!s.capture_starter(&mut roster, &|| true).unwrap());
    w.play(&session(1));
    assert!(!s.capture_starter(&mut roster, &|| false).unwrap());
    assert!(s.capture_starter(&mut roster, &|| true).unwrap());
    w.play(&session(41));
    let restarted = w.sync();
    restarted.recover().unwrap();
    assert!(!restarted.flush(&a));
    let heads = w.server("a", "softcore");
    assert_eq!(heads.len(), 3);
    assert_eq!(heads[1].files["Amazona.d2s"][0x1b], 1);
    assert_eq!(heads[2].files["Amazona.d2s"][0x1b], 41);
    assert_eq!(w.server("a", "hardcore").len(), 1);
}

#[test]
fn first_paired_autosave_can_follow_level_one_and_waits_for_its_stash() {
    let w = World::new();
    let s = w.sync();
    let a = w.account("a");
    let p = s.pull(&a, "a", BUILD, None).unwrap();
    s.publish(&p).unwrap();
    let mut roster = p.starters();
    w.play(&session(1)[..1]);
    assert!(!s.capture_starter(&mut roster, &|| true).unwrap());
    w.play(&session(2)[..2]);
    assert!(!s.capture_starter(&mut roster, &|| true).unwrap());
    w.play(&session(2));
    assert!(s.capture_starter(&mut roster, &|| true).unwrap());
    assert!(!s.flush(&a));
    assert!(!s.capture_starter(&mut roster, &|| true).unwrap());
    let next = s.pull(&a, "a", BUILD, None).unwrap();
    s.publish(&next).unwrap();
    assert!(!s.capture_starter(&mut next.starters(), &|| true).unwrap());
    assert_eq!(w.server("a", "softcore").len(), 2);
}

fn kept(reason: Option<Refused>) -> SyncState {
    SyncState::KeptLocal { reason }
}

fn sync_state(sync: &AlphaSync, me: &str) -> SyncState {
    match sync.status(Some(me)) {
        LeagueStatus::Available { sync, .. } => sync,
        LeagueStatus::Unavailable => panic!("unavailable"),
    }
}

impl Mock {
    fn hits_all(&self) -> Vec<Hit> {
        [
            "/v1/projects/pd2r/seasons/s1/softcore/snapshot",
            "/v1/projects/pd2r/seasons/s1/hardcore/snapshot",
        ]
        .iter()
        .flat_map(|p| self.hits(p))
        .collect()
    }
}

/// A challenges answer: `objectives` objectives (the first two done) and
/// `rewards` milestones at 1, 2, ... objectives. Sizes are the caller's.
pub(crate) fn track_json(season: &str, build: &str, objectives: usize, rewards: usize) -> Value {
    let completed = objectives.min(2);
    json!({
        "season": season, "build": build, "frozen": false, "end": "2027-03-01T00:00:00Z",
        "catalog": {"revision": 2, "sha256": sha256_hex(CATALOG_JSON.as_bytes())},
        "completed": completed,
        "objectives": (0..objectives).map(|i| {
            let value = if i < completed { 10 } else { i % 10 };
            json!({"id": format!("obj-{i}"), "label": format!("Objective {i}"),
                "value": value, "target": 10, "done": value == 10})
        }).collect::<Vec<_>>(),
        "rewards": (1..=rewards).map(|n| json!({"id": format!("reward-{n}"),
            "label": format!("Milestone {n}"), "objectives": n,
            "reward": (n % 2 == 0).then(|| format!("cosmetic-{n}")), "unlocked": completed >= n}))
            .collect::<Vec<_>>(),
        "facts": {"clear:dclone": 10, "level": 85},
    })
}

/// A facts file of `mode` with `level`.
fn facts(mode: Mode, level: u32) -> Vec<u8> {
    format!(
        "pd2r-challenge-facts 1\nseason s1\nmode {}\nlevel {level}\n",
        mode.as_str()
    )
    .into_bytes()
}

fn track_file(w: &World) -> Option<String> {
    fs::read_to_string(w.live().join(saves::TRACK)).ok()
}

fn catalog_file(w: &World) -> Option<String> {
    fs::read_to_string(w.live().join(saves::CATALOG)).ok()
}

#[test]
fn content_digest_is_the_services_canonical_json() {
    assert_eq!(content_digest(&Files::new()), EMPTY_DIGEST);
    assert_eq!(sha256_hex(b"[]"), EMPTY_DIGEST);
    let files = Files::from([
        ("b.d2rl".into(), b"xy".to_vec()),
        ("A.d2s".into(), b"z".to_vec()),
    ]);
    let text = format!(
        r#"[["A.d2s",1,"{}"],["b.d2rl",2,"{}"]]"#,
        sha256_hex(b"z"),
        sha256_hex(b"xy")
    );
    assert_eq!(content_digest(&files), sha256_hex(text.as_bytes()));
}

#[test]
fn a_pull_is_refused_whole_on_any_bad_byte() {
    let ok = Files::from(pair("Amazona", false, 1));
    let good = |files: &Files, digest: &str| {
        json!({"season": S1, "mode": "softcore", "revision": 2, "digest": "a".repeat(64),
            "content_digest": digest, "files": encode(files)})
    };
    let body = good(&ok, &content_digest(&ok));
    assert!(snapshot(body.to_string().as_bytes(), S1, Mode::Softcore).is_ok());
    let mut with_facts = ok.clone();
    let mut big = facts(Mode::Softcore, 1);
    big.resize(MAX_FACTS, b'\n');
    with_facts.insert(Mode::Softcore.facts(), big);
    let body = good(&with_facts, &content_digest(&with_facts));
    assert_eq!(
        snapshot(body.to_string().as_bytes(), S1, Mode::Softcore)
            .unwrap()
            .files,
        with_facts,
        "the mode's facts file rides with its saves, up to 16 KiB"
    );
    let mut v = body.clone();
    v["extra"] = json!({ "new": 1 });
    assert!(
        snapshot(v.to_string().as_bytes(), S1, Mode::Softcore).is_ok(),
        "a field the service adds later is ignored (#414)"
    );
    let mut cases = vec![
        good(&ok, EMPTY_DIGEST), // digest mismatch
        json!({"season": "s2"}), // malformed
    ];
    let mut v = body.clone();
    v["season"] = json!("s2");
    cases.push(v);
    let mut v = body.clone();
    v["files"]["Amazona.d2rl"] = json!("AQEBAQEBAQE"); // unpadded base64
    cases.push(v);
    let mut v = body.clone();
    v["files"]["Amazona.d2rl"] = json!("AQEBAQEBAQF="); // non-canonical trailing bits
    cases.push(v);
    let mut v = body.clone();
    v["files"]["../x.d2s"] = json!("AA==");
    cases.push(v);
    let mut v = body.clone();
    v["revision"] = json!(0);
    cases.push(v);
    // Incomplete pair, mixed mode, too large: each with its own correct digest.
    for files in [
        Files::from([pair("Amazona", false, 1)[0].clone()]),
        Files::from(pair("Hardy", true, 1)),
        Files::from([(
            "SharedStashSoftCoreV2.d2i".to_owned(),
            vec![0; MAX_FILE + 1],
        )]),
        // Facts: the other mode's file, content of the other mode, empty, over
        // 16 KiB, and the launcher's own track file.
        Files::from([(Mode::Hardcore.facts(), facts(Mode::Hardcore, 1))]),
        Files::from([(Mode::Softcore.facts(), facts(Mode::Hardcore, 1))]),
        Files::from([(Mode::Softcore.facts(), vec![])]),
        Files::from([(Mode::Softcore.facts(), {
            let mut b = facts(Mode::Softcore, 1);
            b.resize(MAX_FACTS + 1, b'\n');
            b
        })]),
        Files::from([(
            saves::TRACK.to_owned(),
            b"pd2r-challenge-track 1\n".to_vec(),
        )]),
        Files::from([(saves::CATALOG.to_owned(), b"{}".to_vec())]),
    ] {
        cases.push(good(&files, &content_digest(&files)));
    }
    for (i, c) in cases.iter().enumerate() {
        assert!(
            snapshot(c.to_string().as_bytes(), S1, Mode::Softcore).is_err(),
            "case {i}"
        );
    }
}

/// #414: a new field is ignored; the known ones are still required and checked.
#[test]
fn a_receipt_ignores_unknown_fields_only() {
    let (d, c) = ("a".repeat(64), "b".repeat(64));
    let good = json!({"revision": 3, "request_id": "r", "digest": d, "content_digest": c});
    let ok = |v: &Value| wire::receipt(v.to_string().as_bytes(), "r", 2, &c).is_some();
    let mut extra = good.clone();
    extra["extra"] = json!({ "new": 1 });
    assert!(ok(&good) && ok(&extra));
    for key in ["revision", "request_id", "digest", "content_digest"] {
        let mut v = extra.clone();
        v.as_object_mut().unwrap().remove(key);
        assert!(!ok(&v), "{key} is required");
        v[key] = json!("other");
        assert!(!ok(&v), "{key} is checked");
    }
}

#[test]
fn a_fresh_line_starts_empty_and_an_empty_profile_is_never_uploaded() {
    let w = World::new();
    let (sync, a) = (w.sync(), w.account("a"));
    w.launch(&sync, &a, "a", BUILD).unwrap();
    assert!(w.live().is_dir());
    assert!(w.live_files().is_empty(), "no game file is manufactured");
    assert_eq!(w.server("a", "softcore").len(), 1);
    sync.recover().unwrap();
    assert!(!sync.flush(&a));
    assert!(w.puts().is_empty());
    assert_eq!(sync_state(&sync, "a"), SyncState::None);
    // Launching again changes nothing and never resets the line.
    w.launch(&sync, &a, "a", BUILD).unwrap();
    assert_eq!(w.server("a", "softcore").len(), 1);
}

#[test]
fn a_first_session_uploads_once_and_counts_only_with_its_receipt() {
    let w = World::new();
    let (sync, a) = (w.sync(), w.account("a"));
    w.launch(&sync, &a, "a", BUILD).unwrap();
    w.play(&session(1));
    fs::write(w.live().join(saves::HINT), "{}").unwrap();
    sync.capture(None).unwrap();
    assert!(matches!(sync_state(&sync, "a"), SyncState::Pending { .. }));
    assert!(!sync.flush(&a));
    let puts = w.puts();
    assert_eq!(puts.len(), 1);
    assert_eq!(puts[0].body["base_revision"], 1);
    assert!(
        puts[0].body["files"].get(saves::HINT).is_none(),
        "the hint never syncs"
    );
    assert_eq!(puts[0].body["files"].as_object().unwrap().len(), 3);
    assert!(matches!(
        sync_state(&sync, "a"),
        SyncState::Committed { .. }
    ));
    assert_eq!(w.server("a", "softcore").len(), 2);
    assert_eq!(
        w.server("a", "hardcore").len(),
        1,
        "an unchanged empty mode is skipped"
    );
    // Unchanged: nothing more is sent.
    sync.capture(None).unwrap();
    sync.flush(&a);
    assert_eq!(w.puts().len(), 1);
}

#[test]
fn a_lost_receipt_is_retried_with_the_identical_request_only() {
    retry_lost_receipt(false);
}

#[test]
fn lost_receipt_and_followup_drain_across_compatible_cutover() {
    retry_lost_receipt(true);
}

#[test]
fn play_sends_a_lost_receipts_upload_again_before_its_retry_time() {
    let w = World::new();
    let (sync, a) = (w.sync(), w.account("a"));
    let first = lose_receipt(&w, &sync, &a);
    let pulled = sync.pull(&a, "a", BUILD, None).unwrap();
    assert_eq!(pulled.heads[0].1.revision, 2, "the newest revision");
    sync.publish(&pulled).unwrap();
    let puts = w.puts();
    assert_eq!(puts.len(), 2, "one retry");
    assert_eq!(puts[1].body, first, "exact retry");
    assert_eq!(w.server("a", "softcore").len(), 2);
    assert_eq!(w.outbox_len(), 0);
}

/// Plays and uploads once; the service commits it but its receipt is cut off.
/// Returns the request's body.
fn lose_receipt(w: &World, sync: &AlphaSync, a: &Account) -> serde_json::Value {
    w.launch(sync, a, "a", BUILD).unwrap();
    w.play(&session(1));
    sync.capture(None).unwrap();
    // The server commits, but the receipt is cut off on the way back.
    let league = w.league.clone();
    w.force(
        "PUT /v1/projects/pd2r/seasons/s1/softcore/snapshot",
        Answer {
            declared_len: Some(500),
            ..Answer::new(200, "{\"revision\":")
        },
    );
    // Commit it server-side as the cut-off reply would have.
    assert!(sync.flush(a), "still pending");
    let first = w.puts()[0].body.clone();
    league.lock().unwrap().forced.clear();
    handle(
        &league,
        &Hit {
            method: "PUT".into(),
            path: "/v1/projects/pd2r/seasons/s1/softcore/snapshot".into(),
            auth: Some("Bearer at-a".into()),
            cookie: None,
            body: first.clone(),
        },
    );
    first
}

fn retry_lost_receipt(cutover: bool) {
    let w = World::new();
    let (sync, a) = (w.sync(), w.account("a"));
    let first = lose_receipt(&w, &sync, &a);
    // The player rejoins and saves again before the retry: queued after it.
    w.play(&session(2));
    sync.capture(None).unwrap();
    sync.due_now();
    if cutover {
        let next = "pd2r-alpha-next";
        w.set(|l| {
            l.build = Some(next.into());
            l.compatible_upload_builds = vec![BUILD.into()];
        });
        sync.check_access(&a, "a", next).unwrap();
        w.launch(&sync, &a, "a", next).unwrap();
    } else {
        assert!(!sync.flush(&a));
    }
    let puts = w.puts();
    assert_eq!(puts.len(), 3);
    assert_eq!(puts[1].body, first, "exact retry");
    assert_eq!(
        puts[2].body["base_revision"], 2,
        "the later save builds on the receipt"
    );
    assert_ne!(puts[2].body["request_id"], first["request_id"]);
    assert_eq!(w.server("a", "softcore").len(), 3);
    assert!(matches!(
        sync_state(&sync, "a"),
        SyncState::Committed { .. }
    ));
}

#[test]
fn outages_and_rate_limits_keep_progress_and_honour_retry_hints() {
    let w = World::new();
    let (sync, a) = (w.sync(), w.account("a"));
    w.launch(&sync, &a, "a", BUILD).unwrap();
    w.play(&session(1));
    sync.capture(None).unwrap();
    for (status, hint) in [(503, 7), (429, 120)] {
        w.force(
            "PUT",
            Answer {
                retry_after: Some(hint),
                ..Answer::new(status, r#"{"error":"busy"}"#)
            },
        );
        assert!(sync.flush(&a));
        match sync_state(&sync, "a") {
            SyncState::Pending {
                retry_after: Some(s),
            } => assert!(s <= hint && s + 2 >= hint),
            s => panic!("{s:?}"),
        }
        assert!(sync.flush(&a), "not due yet: nothing sent");
        sync.due_now();
    }
    assert_eq!(w.puts().len(), 2);
    // An outage refuses a new launch and keeps the files.
    w.force("PUT", Answer::new(503, "{}"));
    assert_eq!(
        w.launch(&sync, &a, "a", BUILD).unwrap_err().code,
        ErrorCode::AccountUnavailable
    );
    assert_eq!(w.live_files().len(), 3);
    sync.due_now();
    assert!(!sync.flush(&a));
    assert_eq!(w.server("a", "softcore").len(), 2);
}

#[test]
fn play_tries_a_waiting_upload_once_and_a_busy_service_still_refuses_it() {
    let w = World::new();
    let (sync, a) = (w.sync(), w.account("a"));
    w.launch(&sync, &a, "a", BUILD).unwrap();
    w.play(&session(1));
    sync.capture(None).unwrap();
    let busy = |status, hint| {
        w.force(
            "PUT",
            Answer {
                retry_after: Some(hint),
                ..Answer::new(status, r#"{"error":"busy"}"#)
            },
        )
    };
    busy(503, 20);
    assert!(sync.flush(&a));
    busy(429, 200);
    assert_eq!(
        w.launch(&sync, &a, "a", BUILD).unwrap_err().code,
        ErrorCode::AccountUnavailable
    );
    assert_eq!(w.puts().len(), 2, "one try per Play");
    assert_eq!((w.outbox_len(), w.live_files().len()), (1, 3));
    let SyncState::Pending {
        retry_after: Some(s),
    } = sync_state(&sync, "a")
    else {
        panic!("still pending")
    };
    assert!((190..=200).contains(&s), "renewed: {s}");
    assert!(sync.flush(&a));
    assert_eq!(w.puts().len(), 2, "the background still waits");
    w.launch(&sync, &a, "a", BUILD).unwrap();
    let puts = w.puts();
    assert_eq!(puts.len(), 3);
    assert!(puts.iter().all(|p| p.body == puts[0].body));
    assert_eq!(w.server("a", "softcore").len(), 2);
}

#[test]
fn a_retry_time_beyond_the_longest_wait_is_due() {
    let w = World::new();
    let (sync, a) = (w.sync(), w.account("a"));
    w.launch(&sync, &a, "a", BUILD).unwrap();
    w.play(&session(1));
    sync.capture(None).unwrap();
    // The PC clock was set back an hour after the retry time was stored.
    let mut u = sync.uploads().remove(0);
    u.retry_at = Some(now() + 3600);
    let id = line_id("a", S1, Mode::Softcore);
    AlphaSync::write_json(&sync.outbox(&id, false), &u).unwrap();
    assert!(!sync.flush(&a));
    assert_eq!(w.puts().len(), 1);
}

#[test]
fn a_conflict_keeps_both_copies_and_never_resends() {
    let w = World::new();
    let (sync, a) = (w.sync(), w.account("a"));
    w.launch(&sync, &a, "a", BUILD).unwrap();
    // Another PC commits first.
    let other = Files::from(pair("Other", false, 9));
    w.league
        .lock()
        .unwrap()
        .lines
        .get_mut(&("a".into(), S1.into(), "softcore".into()))
        .unwrap()
        .push(Rev {
            content_digest: content_digest(&other),
            digest: rev_digest(2, "x"),
            files: other.clone(),
        });
    w.play(&session(1));
    sync.capture(None).unwrap();
    assert!(!sync.flush(&a));
    assert_eq!(sync_state(&sync, "a"), kept(Some(Refused::Conflict)));
    let kept: Vec<_> = fs::read_dir(w.dir.path().join("data/kept"))
        .unwrap()
        .flatten()
        .collect();
    assert_eq!(kept.len(), 1);
    assert_eq!(
        saves::read_mode(&kept[0].path(), Mode::Softcore).unwrap(),
        Files::from_iter(session(1).into_iter().map(|(n, b)| (n.to_owned(), b)))
    );
    sync.flush(&a);
    assert_eq!(w.puts().len(), 1, "never resent");
    // The next launch takes the server head; the local copy stays kept, unsent.
    w.launch(&sync, &a, "a", BUILD).unwrap();
    assert_eq!(w.puts().len(), 1);
    assert_eq!(
        fs::read_dir(w.dir.path().join("data/kept"))
            .unwrap()
            .count(),
        1
    );
    assert_eq!(saves::read_mode(&w.live(), Mode::Softcore).unwrap(), other);
    assert!(kept[0].path().join("Amazona.d2s").is_file());
}

#[test]
fn a_kept_conflict_copy_never_blocks_the_same_bytes_played_on_a_newer_base() {
    let w = World::new();
    let (sync, a) = (w.sync(), w.account("a"));
    let soft = |tag| Files::from_iter(session(tag).into_iter().map(|(n, b)| (n.to_owned(), b)));
    w.launch(&sync, &a, "a", BUILD).unwrap();
    // Another PC commits revision 2 first; this PC's session on revision 1 conflicts.
    w.league
        .lock()
        .unwrap()
        .lines
        .get_mut(&("a".into(), S1.into(), "softcore".into()))
        .unwrap()
        .push(Rev {
            content_digest: content_digest(&soft(2)),
            digest: rev_digest(2, "x"),
            files: soft(2),
        });
    w.play(&session(1));
    sync.capture(None).unwrap();
    sync.flush(&a);
    let stale = w.puts()[0].body.clone();
    assert_eq!(stale["base_revision"], 1);
    assert_eq!(sync_state(&sync, "a"), kept(Some(Refused::Conflict)));
    // Restore the newer head, then a genuinely new session ends on identical bytes.
    w.launch(&sync, &a, "a", BUILD).unwrap();
    assert_eq!(
        saves::read_mode(&w.live(), Mode::Softcore).unwrap(),
        soft(2)
    );
    w.play(&session(1));
    sync.capture(None).unwrap();
    sync.flush(&a);
    let puts = w.puts();
    assert_eq!(puts.len(), 2, "the new capture uploads");
    let new = &puts[1].body;
    assert_eq!(new["base_revision"], 2, "on the restored base");
    assert_eq!(
        new["content_digest"], stale["content_digest"],
        "identical bytes"
    );
    assert_ne!(new["request_id"], stale["request_id"]);
    let server = w.server("a", "softcore");
    assert_eq!(server.len(), 3);
    assert_eq!(server[2].files, soft(1));
    assert!(matches!(
        sync_state(&sync, "a"),
        SyncState::Committed { .. }
    ));
    // The rejected request stays parked as it was: kept once, never resent or rebased.
    sync.flush(&a);
    let puts = w.puts();
    assert_eq!(puts.len(), 2);
    assert!(puts
        .iter()
        .filter(|h| h.body["request_id"] == stale["request_id"])
        .all(|h| h.body["base_revision"] == 1));
    let kept: Vec<_> = fs::read_dir(w.dir.path().join("data/kept"))
        .unwrap()
        .flatten()
        .collect();
    assert_eq!(kept.len(), 1);
    assert_eq!(
        saves::read_mode(&kept[0].path(), Mode::Softcore).unwrap(),
        soft(1)
    );
    assert_eq!(w.outbox_len(), 0);
}

#[test]
fn an_unknown_refusal_or_two_different_ones_give_no_reason() {
    let w = World::new();
    let (sync, a) = (w.sync(), w.account("a"));
    w.launch(&sync, &a, "a", BUILD).unwrap();
    w.play(&session(1));
    w.force("PUT", Answer::new(409, r#"{"error":"a_later_code"}"#));
    sync.capture(None).unwrap();
    assert!(!sync.flush(&a));
    assert_eq!(sync_state(&sync, "a"), kept(None));

    let rejected = Some(Refused::Rejected);
    for (softcore, want) in [(Some(Refused::Conflict), None), (rejected, rejected)] {
        for (mode, refused) in Mode::BOTH.into_iter().zip([softcore, rejected]) {
            let id = line_id("a", S1, mode);
            let mut line = sync.line(&id).unwrap().unwrap();
            (line.kept_local, line.refused) = (true, refused);
            sync.set_line(&id, &line).unwrap();
        }
        assert_eq!(sync_state(&sync, "a"), kept(want));
    }
}

/// A world whose account `a` had its first session rejected and then played again.
fn rejected_then_restored() -> (World, AlphaSync, Account) {
    let w = World::new();
    let (sync, a) = (w.sync(), w.account("a"));
    w.launch(&sync, &a, "a", BUILD).unwrap();
    w.play(&session(1));
    w.force("PUT", Answer::new(422, r#"{"error":"rejected"}"#));
    sync.capture(None).unwrap();
    assert!(!sync.flush(&a));
    w.launch(&sync, &a, "a", BUILD).unwrap();
    assert_eq!(sync_state(&sync, "a"), kept(Some(Refused::Rejected)));
    (w, sync, a)
}

#[test]
fn a_set_that_cannot_be_sent_does_not_blame_an_earlier_refusal() {
    let (w, sync, a) = rejected_then_restored();
    fs::write(w.live().join("Second.d2s"), d2s(false, 1)).unwrap();
    sync.capture(None).unwrap();
    sync.flush(&a);
    assert_eq!(w.puts().len(), 1, "never sent");
    assert_eq!(sync_state(&sync, "a"), kept(None));
}

#[test]
fn files_kept_before_a_pull_do_not_blame_an_earlier_refusal() {
    let (w, sync, a) = rejected_then_restored();
    w.launch(&sync, &w.account("b"), "b", BUILD).unwrap();
    // Changed while parked, so no capture ever saw them.
    let profile = Profile {
        account_id: "a".into(),
        season: S1.into(),
        build: BUILD.into(),
    };
    let parked = w.dir.path().join("data/parked").join(profile.id());
    fs::create_dir_all(&parked).unwrap();
    for (name, bytes) in session(2) {
        fs::write(parked.join(name), bytes).unwrap();
    }
    w.launch(&sync, &a, "a", BUILD).unwrap();
    assert_eq!(w.puts().len(), 1, "never sent");
    assert_eq!(sync_state(&sync, "a"), kept(None));
}

#[test]
fn role_loss_keeps_pending_progress_and_refuses_alpha() {
    let w = World::new();
    let (sync, a) = (w.sync(), w.account("a"));
    sync.check_access(&a, "a", BUILD).unwrap();
    w.launch(&sync, &a, "a", BUILD).unwrap();
    w.play(&session(1));
    sync.capture(None).unwrap();
    w.league.lock().unwrap().eligible.remove("a");
    assert!(sync.flush(&a));
    assert_eq!(sync_state(&sync, "a"), kept(Some(Refused::AccessLost)));
    assert_eq!(
        sync.check_access(&a, "a", BUILD).unwrap_err().code,
        ErrorCode::SignInRefused
    );
    assert!(w.launch(&sync, &a, "a", BUILD).is_err());
    assert_eq!(w.live_files().len(), 3);
    // The role comes back: the same upload commits.
    w.league.lock().unwrap().eligible.insert("a".into());
    sync.due_now();
    assert!(!sync.flush(&a));
    assert!(matches!(
        sync_state(&sync, "a"),
        SyncState::Committed { .. }
    ));
}

#[test]
fn access_must_match_the_pinned_season_and_installed_build() {
    let w = World::new();
    let a = w.account("a");
    assert_eq!(
        w.sync()
            .check_access(&a, "a", "pd2r-alpha-other")
            .unwrap_err()
            .code,
        ErrorCode::GameBuildUnsupported
    );
    assert!(w.sync_for("s2").check_access(&a, "a", BUILD).is_err());
    assert!(w.sync().check_access(&a, "a", BUILD).is_ok());
    assert_eq!(
        w.sync().check_access(&a, "b", BUILD).unwrap_err().code,
        ErrorCode::NotSignedIn,
        "bound to the signed-in account"
    );
}

#[test]
fn another_account_never_sends_sees_or_inherits_progress() {
    let w = World::new();
    let sync = w.sync();
    let a = w.account("a");
    w.launch(&sync, &a, "a", BUILD).unwrap();
    w.play(&session(1));
    w.force("PUT", Answer::new(503, "{}"));
    sync.capture(None).unwrap();
    assert!(sync.flush(&a));
    // Same PC, B signs in.
    let b = w.account("b");
    sync.due_now();
    assert!(!sync.flush(&b), "A's upload is not B's");
    assert_eq!(w.puts().len(), 1);
    match sync.status(Some("b")) {
        LeagueStatus::Available {
            account_id,
            sync,
            public_standings,
            ..
        } => {
            assert_eq!(account_id.as_deref(), Some("b"), "never A's id");
            assert_eq!(sync, SyncState::None);
            assert_eq!(public_standings, None, "no board fetched yet");
        }
        s => panic!("{s:?}"),
    }
    // B's launch starts from nothing; A's files are parked, not adopted.
    w.launch(&sync, &b, "b", BUILD).unwrap();
    assert!(w.live_files().is_empty());
    w.play(&[("Bee.d2s", d2s(true, 5)), ("Bee.d2rl", vec![5; 8])]);
    sync.capture(None).unwrap();
    assert!(!sync.flush(&b));
    assert_eq!(w.server("b", "hardcore").len(), 2);
    assert!(
        w.server("b", "softcore").len() == 1,
        "Hardcore and Softcore stay apart"
    );
    // Back to A: its pending upload goes as A, then its own profile returns.
    w.launch(&sync, &a, "a", BUILD).unwrap();
    assert_eq!(w.server("a", "softcore").len(), 2);
    assert!(w.puts().iter().all(|p| {
        let s = p.auth.as_deref().unwrap_or("");
        let files = p.body["files"].as_object().unwrap();
        (s == "Bearer at-a") == files.contains_key("Amazona.d2s")
    }));
    assert_eq!(
        w.live_files(),
        [
            "Amazona.d2rl",
            "Amazona.d2s",
            "ModernSharedStashSoftCoreV2.d2i"
        ]
    );
}

#[test]
fn a_new_season_starts_fresh_and_the_old_one_comes_back_intact() {
    let w = World::new();
    let a = w.account("a");
    let s1 = w.sync();
    w.launch(&s1, &a, "a", BUILD).unwrap();
    w.play(&session(3));
    s1.capture(None).unwrap();
    s1.flush(&a);
    let s2 = w.sync_for("s2");
    w.launch(&s2, &a, "a", BUILD).unwrap();
    assert!(
        w.live_files().is_empty(),
        "no inherited characters or stash"
    );
    let s1 = w.sync();
    w.launch(&s1, &a, "a", BUILD).unwrap();
    assert_eq!(w.live_files().len(), 3);
    assert_eq!(w.puts().len(), 1, "switching uploads nothing");
}

#[test]
fn a_snapshot_over_64_kib_pulls_and_a_truncated_one_changes_nothing() {
    let w = World::new();
    let (sync, a) = (w.sync(), w.account("a"));
    w.launch(&sync, &a, "a", BUILD).unwrap();
    let big = Files::from([(
        "ModernSharedStashSoftCoreV2.d2i".to_owned(),
        vec![7u8; 700 * 1024],
    )]);
    w.league
        .lock()
        .unwrap()
        .lines
        .get_mut(&("a".into(), S1.into(), "softcore".into()))
        .unwrap()
        .push(Rev {
            content_digest: content_digest(&big),
            digest: rev_digest(2, "big"),
            files: big.clone(),
        });
    let before = w.live_files();
    w.force(
        "POST /v1/projects/pd2r/seasons/s1/softcore/launch",
        Answer {
            declared_len: Some(2_000_000),
            ..Answer::new(200, "{\"season\":\"s1\"")
        },
    );
    assert!(w.launch(&sync, &a, "a", BUILD).is_err());
    assert_eq!(w.live_files(), before);
    w.launch(&sync, &a, "a", BUILD).unwrap();
    assert_eq!(saves::read_mode(&w.live(), Mode::Softcore).unwrap(), big);
}

#[test]
fn a_restart_resumes_the_outbox_and_an_interrupted_swap() {
    let w = World::new();
    let a = w.account("a");
    {
        let sync = w.sync();
        w.launch(&sync, &a, "a", BUILD).unwrap();
        w.play(&session(1));
        w.force("PUT", Answer::new(503, "{}"));
        sync.capture(None).unwrap();
        assert!(sync.flush(&a));
    }
    // A crash mid-swap: the old folder renamed aside, the new one never arrived.
    let old = saves::suffixed(&w.live(), ".pd2r-old");
    fs::rename(w.live(), &old).unwrap();
    let sync = w.sync();
    sync.recover().unwrap();
    assert!(w.live().is_dir() && !old.exists());
    sync.due_now();
    assert!(!sync.flush(&a));
    assert_eq!(w.server("a", "softcore").len(), 2);
}

#[test]
fn a_tray_quit_after_play_is_captured_on_the_next_start() {
    let w = World::new();
    let a = w.account("a");
    w.launch(&w.sync(), &a, "a", BUILD).unwrap();
    // The game saved, then the launcher was gone before it captured anything.
    w.play(&session(4));
    let sync = w.sync();
    sync.recover().unwrap();
    assert!(!sync.flush(&a));
    assert_eq!(w.server("a", "softcore").len(), 2);
}

#[test]
fn loose_files_are_kept_aside_and_never_adopted() {
    let w = World::new();
    let (sync, a) = (w.sync(), w.account("a"));
    fs::create_dir_all(w.live()).unwrap();
    w.play(&session(1));
    w.launch(&sync, &a, "a", BUILD).unwrap();
    assert!(w.live_files().is_empty());
    let loose: Vec<_> = fs::read_dir(w.dir.path().join("data/loose"))
        .unwrap()
        .flatten()
        .collect();
    assert_eq!(saves::list(&loose[0].path()).unwrap().len(), 3);
    sync.recover().unwrap();
    sync.flush(&a);
    assert!(w.puts().is_empty());
}

#[test]
fn committed_files_that_vanish_are_no_deletion_and_no_failed_upload() {
    let w = World::new();
    let (sync, a) = (w.sync(), w.account("a"));
    w.launch(&sync, &a, "a", BUILD).unwrap();
    w.play(&session(1));
    sync.capture(None).unwrap();
    sync.flush(&a);
    for (n, _) in session(1) {
        fs::remove_file(w.live().join(n)).unwrap();
    }
    sync.recover().unwrap();
    sync.flush(&a);
    assert_eq!(w.puts().len(), 1);
    let committed = |s| matches!(s, SyncState::Committed { .. });
    assert!(committed(sync_state(&sync, "a")), "nothing is reported");
    w.launch(&sync, &a, "a", BUILD).unwrap();
    assert_eq!(w.live_files().len(), 3, "the committed copy comes back");
    assert!(committed(sync_state(&sync, "a")));
}

#[test]
fn an_unsettled_or_rejoined_departure_uploads_nothing() {
    let w = World::new();
    let (sync, a) = (w.sync(), w.account("a"));
    w.launch(&sync, &a, "a", BUILD).unwrap();
    w.play(&session(1));
    sync.capture(Some(&|| false)).unwrap();
    // Half a pair mid-session: wait for exit.
    fs::write(w.live().join("Second.d2s"), d2s(false, 1)).unwrap();
    sync.capture(Some(&|| true)).unwrap();
    sync.flush(&a);
    assert!(w.puts().is_empty());
    assert_eq!(sync_state(&sync, "a"), SyncState::None);
    // At exit it is a problem: kept, not uploaded.
    sync.capture(None).unwrap();
    sync.flush(&a);
    assert!(w.puts().is_empty());
    assert_eq!(sync_state(&sync, "a"), kept(None));
}

#[test]
fn the_departure_hint_must_be_this_runs() {
    let dir = tempfile::tempdir().unwrap();
    let run = "0123456789abcdef0123456789abcdef";
    let put = |v: &str| fs::write(dir.path().join(saves::HINT), v).unwrap();
    put(&format!(
        r#"{{"version":1,"run":"{run}","pid":7,"generation":2,"state":"left"}}"#
    ));
    let h = read_hint(dir.path(), run).unwrap();
    assert!(h.left() && h.pid == 7 && h.generation == 2);
    for bad in [
        format!(r#"{{"version":2,"run":"{run}","pid":7,"generation":2,"state":"left"}}"#),
        format!(
            r#"{{"version":1,"run":"{}","pid":7,"generation":2,"state":"left"}}"#,
            "f".repeat(32)
        ),
        format!(r#"{{"version":1,"run":"{run}","pid":7,"generation":2,"state":"gone"}}"#),
        format!(r#"{{"version":1,"run":"{run}","pid":7,"generation":0,"state":"left"}}"#),
        format!(r#"{{"version":1,"run":"{run}","pid":7,"generation":2,"state":"left","x":1}}"#),
        "{".to_owned(),
    ] {
        put(&bad);
        assert_eq!(read_hint(dir.path(), run), None, "{bad}");
    }
    let r = random_hex().unwrap();
    assert!(
        r.len() == 32
            && r.bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    );
}

fn board(sync: &AlphaSync, me: Option<&str>) -> Option<PublicStandings> {
    match sync.status(me) {
        LeagueStatus::Available {
            public_standings, ..
        } => public_standings,
        LeagueStatus::Unavailable => panic!("unavailable"),
    }
}

fn eligible(sync: &AlphaSync, me: &str) -> bool {
    matches!(
        sync.status(Some(me)),
        LeagueStatus::Available {
            eligible_until: Some(_),
            ..
        }
    )
}

fn rows() -> Vec<Value> {
    vec![
        json!({"rank": 1, "character": "Amazona", "class": "Amazon", "level": 9, "fallen": false}),
        json!({"rank": 2, "character": "Dead", "class": "Necromancer", "level": 3, "fallen": true}),
    ]
}

impl World {
    fn set(&self, f: impl FnOnce(&mut League)) {
        f(&mut self.league.lock().unwrap());
    }

    fn notes(&self) -> usize {
        self.notified.load(Ordering::SeqCst)
    }

    fn outbox_len(&self) -> usize {
        fs::read_dir(self.dir.path().join("data").join("outbox")).map_or(0, |d| d.count())
    }
}

#[test]
fn the_public_board_needs_no_account_and_is_the_same_for_everyone() {
    let w = World::new();
    let sync = w.sync();
    w.set(|l| l.rows = rows());
    let nobody = Account::new(
        Some(w.mock.service()),
        Box::new(Memory::default()),
        Box::new(Memory::default()),
        Box::new(|_| Ok(())),
    );
    assert_eq!(board(&sync, None), None, "nothing before a fetch");
    let n = w.notes();
    assert_eq!(
        sync.refresh_public(&nobody),
        Duration::from_secs(PUBLIC_POLL)
    );
    assert!(w.notes() > n, "a new board emits");
    let LeagueStatus::Available {
        season,
        account_id,
        eligible_until,
        sync: st,
        public_standings: Some(b),
        ..
    } = sync.status(None)
    else {
        panic!("a board while signed out")
    };
    assert_eq!(
        (season.as_deref(), account_id, eligible_until, st),
        (Some(S1), None, None, SyncState::None)
    );
    assert_eq!(b.season, S1);
    assert_eq!((b.softcore.len(), b.hardcore.len()), (2, 2));
    assert!(b.softcore[1].fallen && b.hardcore[1].fallen);
    // No credential of any kind, no renewal, no role check, no save folder.
    let hits = w.mock.hits("/v1/projects/pd2r/standings");
    assert_eq!(hits.len(), 1);
    assert!(hits[0].auth.is_none() && hits[0].cookie.is_none());
    assert!(w.mock.hits("/v1/auth/refresh").is_empty());
    assert!(w.mock.hits("/v1/projects/pd2r/access").is_empty());
    assert!(!w.live().exists());
    // Signed in but denied, before any play: the same board, still sent without a bearer.
    w.set(|l| {
        l.eligible.remove("a");
    });
    let a = w.account("a");
    sync.refresh_access(&a);
    sync.refresh_public(&a);
    assert!(!eligible(&sync, "a"));
    assert!(w
        .mock
        .hits("/v1/projects/pd2r/standings")
        .iter()
        .all(|h| h.auth.is_none() && h.cookie.is_none()));
    let denied = board(&sync, Some("a")).expect("denied still sees the board");
    assert_eq!(
        (&denied.softcore, &denied.hardcore),
        (&b.softcore, &b.hardcore)
    );
    // A plays "Amazona", a name on the board: still no ownership, and every
    // viewer gets the same rows.
    w.set(|l| {
        l.eligible.insert("a".into());
    });
    w.launch(&sync, &a, "a", BUILD).unwrap();
    w.play(&session(1));
    sync.capture(None).unwrap();
    sync.flush(&a);
    sync.refresh_public(&a);
    let views =
        [None, Some("a"), Some("b")].map(|me| board(&sync, me).map(|p| (p.softcore, p.hardcore)));
    assert!(views[0].is_some() && views.iter().all(|v| v == &views[0]));
    let text = serde_json::to_string(&sync.status(Some("a"))).unwrap();
    assert!(text.contains("\"public_standings\"") && !text.contains("mine"));
    let row = serde_json::to_value(&board(&sync, Some("a")).unwrap().softcore[0]).unwrap();
    let mut keys: Vec<_> = row.as_object().unwrap().keys().cloned().collect();
    keys.sort();
    assert_eq!(keys, ["character", "class", "fallen", "level", "rank"]);
    // B on this PC sees the board, never A's progress.
    assert_eq!(sync_state(&sync, "b"), SyncState::None);
}

#[test]
fn the_public_board_drops_on_any_doubt_and_honours_retry_after() {
    let w = World::new();
    let (sync, a) = (w.sync(), w.account("a"));
    w.set(|l| l.rows = rows());
    let fresh = |sync: &AlphaSync| {
        assert_eq!(sync.refresh_public(&a), Duration::from_secs(PUBLIC_POLL));
        assert!(board(sync, None).is_some());
    };
    let dropped = |sync: &AlphaSync, why: &str| {
        let n = w.notes();
        let wait = sync.refresh_public(&a);
        assert_eq!(board(sync, None), None, "{why}");
        assert!(w.notes() > n, "{why} emits");
        wait
    };
    // A Retry-After only lengthens the wait, up to RETRY_MAX.
    for (hint, wait) in [
        (Some(200), 200),
        (Some(5), PUBLIC_POLL),
        (Some(9999), RETRY_MAX),
        (None, PUBLIC_POLL),
    ] {
        fresh(&sync);
        w.force(
            "GET /v1/projects/pd2r/standings",
            Answer {
                retry_after: hint,
                ..Answer::new(429, "{}")
            },
        );
        assert_eq!(dropped(&sync, "rate limit"), Duration::from_secs(wait));
    }
    for (why, answer) in [
        ("outage", Answer::new(500, "{}")),
        ("malformed", Answer::new(200, r#"{"season":"s1"}"#)),
        (
            "not provisional",
            Answer::new(
                200,
                json!({"season": S1, "frozen": false, "status": "final",
                    "softcore": [], "hardcore": []})
                .to_string(),
            ),
        ),
    ] {
        fresh(&sync);
        w.force("GET /v1/projects/pd2r/standings", answer);
        dropped(&sync, why);
    }
    fresh(&sync);
    w.set(|l| l.frozen = true);
    dropped(&sync, "freeze");
    w.set(|l| l.frozen = false);
    fresh(&sync);
    w.set(|l| l.board_season = Some("s0".into()));
    dropped(&sync, "an old season");
    // Rollover: the service moves to s2. An s1 build never shows it as its own;
    // an s2 build does.
    w.set(|l| l.board_season = None);
    fresh(&sync);
    w.set(|l| l.active = Some("s2".into()));
    dropped(&sync, "another season than this build's");
    let s2 = w.sync_for("s2");
    s2.refresh_public(&a);
    assert_eq!(board(&s2, None).map(|b| b.season).as_deref(), Some("s2"));
    w.set(|l| l.active = None);
    // A stale board is hidden at once, without a fetch.
    fresh(&sync);
    sync.age_public(PUBLIC_STALE);
    assert_eq!(board(&sync, None), None, "stale");
    // Eligibility, its expiry, a sign-out or a switch never touch the public board.
    fresh(&sync);
    sync.refresh_access(&a);
    assert!(eligible(&sync, "a"));
    sync.expire_now();
    sync.forget_unless(Some("a"));
    sync.forget_unless(None);
    sync.forget_unless(Some("b"));
    assert!(!eligible(&sync, "a"));
    assert!(board(&sync, Some("a")).is_some() && board(&sync, None).is_some());
    // The getter never calls the service.
    let hits = w.mock.hits("/v1/projects/pd2r/standings").len();
    for me in [None, Some("a"), Some("b")] {
        sync.status(me);
    }
    assert_eq!(w.mock.hits("/v1/projects/pd2r/standings").len(), hits);
}

#[test]
fn every_loss_of_access_clears_eligibility_and_emits() {
    let w = World::new();
    let (sync, a) = (w.sync(), w.account("a"));
    let fresh = |sync: &AlphaSync| {
        sync.refresh_access(&a);
        assert!(eligible(sync, "a"));
    };
    let cleared = |sync: &AlphaSync, before: usize, why: &str| {
        assert!(!eligible(sync, "a"), "{why}");
        assert!(w.notes() > before, "{why} emits");
    };
    // Switch, sign-out and expiry (the background loop's forget_unless).
    for (who, why) in [(Some("b"), "switch"), (None, "sign-out")] {
        fresh(&sync);
        let n = w.notes();
        sync.forget_unless(who);
        cleared(&sync, n, why);
    }
    fresh(&sync);
    let n = w.notes();
    sync.forget_unless(Some("a"));
    assert_eq!(w.notes(), n, "still current: nothing happens");
    sync.expire_now();
    assert!(!eligible(&sync, "a"), "the getter hides it at once");
    sync.forget_unless(Some("a"));
    cleared(&sync, n, "expiry");
    // Role loss and an outage.
    fresh(&sync);
    let n = w.notes();
    w.set(|l| {
        l.eligible.remove("a");
    });
    sync.refresh_access(&a);
    cleared(&sync, n, "role loss");
    w.set(|l| {
        l.eligible.insert("a".into());
    });
    fresh(&sync);
    let n = w.notes();
    w.force("GET /v1/projects/pd2r/access", Answer::new(503, "{}"));
    sync.refresh_access(&a);
    cleared(&sync, n, "outage");
    // The getter never calls the service.
    let hits = w.mock.hits("/v1/projects/pd2r/access").len();
    for _ in 0..3 {
        sync.status(Some("a"));
    }
    assert_eq!(w.mock.hits("/v1/projects/pd2r/access").len(), hits);
}

#[test]
fn old_season_uploads_never_block_a_rollover_on_a_single_season_server() {
    let w = World::new();
    let a = w.account("a");
    w.set(|l| l.active = Some("s0".into()));
    let s0 = w.sync_for("s0");
    w.launch(&s0, &a, "a", BUILD).unwrap();
    w.play(&session(1));
    s0.capture(None).unwrap();
    w.force("PUT", Answer::new(503, "{}"));
    assert!(s0.flush(&a), "s0 progress pending");
    let old_puts = || {
        w.mock
            .hits("/v1/projects/pd2r/seasons/s0/softcore/snapshot")
            .len()
    };
    assert_eq!(old_puts(), 1);
    // A launcher pinned to s1 against a service that only serves s1.
    w.set(|l| l.active = Some(S1.into()));
    let s1 = w.sync();
    s0.due_now();
    s1.check_access(&a, "a", BUILD).unwrap();
    w.launch(&s1, &a, "a", BUILD).unwrap();
    assert!(w.live_files().is_empty(), "s1 starts fresh");
    assert!(!s1.flush(&a), "nothing of s1's pending");
    assert_eq!(old_puts(), 1, "s0's upload is never sent to the s1 service");
    assert_eq!(w.outbox_len(), 1, "and kept");
    assert_eq!(sync_state(&s1, "a"), kept(None));
    // s1 progress, then the service rolls to s2 while the confirmation is cached.
    w.play(&session(2));
    s1.capture(None).unwrap();
    w.force("PUT /v1/projects/pd2r/seasons/s1", Answer::new(503, "{}"));
    assert!(s1.flush(&a));
    w.set(|l| l.active = Some("s2".into()));
    s1.due_now();
    let n = w.notes();
    assert!(s1.flush(&a), "404: kept pending");
    assert!(w.notes() > n, "the stale confirmation is dropped");
    let s1_puts = || {
        w.mock
            .hits("/v1/projects/pd2r/seasons/s1/softcore/snapshot")
            .len()
    };
    assert_eq!(s1_puts(), 2);
    s1.due_now();
    assert!(!s1.flush(&a), "out of scope once s2 is confirmed");
    assert_eq!(s1_puts(), 2, "no retry loop against the old season");
    assert_eq!(w.outbox_len(), 2, "both seasons' progress kept");
    assert_eq!(sync_state(&s1, "a"), kept(None));
    // The s1 build stays pinned; an s2 build launches past both old uploads.
    assert_eq!(
        s1.check_access(&a, "a", BUILD).unwrap_err().code,
        ErrorCode::GameBuildUnsupported
    );
    let s2 = w.sync_for("s2");
    w.launch(&s2, &a, "a", BUILD).unwrap();
    assert!(w.live_files().is_empty());
    assert_eq!(old_puts() + s1_puts(), 3);
}

#[test]
fn uploads_are_bound_to_the_build_they_were_played_on() {
    let w = World::new();
    let (sync, a) = (w.sync(), w.account("a"));
    w.launch(&sync, &a, "a", BUILD).unwrap();
    w.play(&session(1));
    sync.capture(None).unwrap();
    w.force("PUT", Answer::new(503, "{}"));
    assert!(sync.flush(&a));
    const NEXT: &str = "pd2r-alpha-0.8.2-alpha";
    w.set(|l| l.build = Some(NEXT.into()));
    sync.check_access(&a, "a", NEXT).unwrap();
    sync.due_now();
    assert!(!sync.flush(&a), "another build's upload is not sent");
    assert_eq!(w.puts().len(), 1);
    assert_eq!(sync_state(&sync, "a"), kept(None));
    assert_eq!(
        w.launch(&sync, &a, "a", NEXT).unwrap_err().code,
        ErrorCode::AccountUnavailable
    );
    assert_eq!(w.puts().len(), 1);
    assert_eq!(w.outbox_len(), 1);

    // Only an explicit Play or Update for the new build drains the old one.
    let sync = w.sync();
    w.set(|l| l.compatible_upload_builds = vec![BUILD.into()]);
    assert!(sync.check_access(&a, "a", BUILD).is_err());
    sync.check_access(&a, "a", NEXT).unwrap();
    assert!(!sync.flush(&a));
    assert_eq!(w.puts().len(), 1);
    for (answer, reason, code) in [
        ("{}", None, ErrorCode::AccountUnavailable),
        (
            r#"{"error":"season_frozen"}"#,
            Some(Refused::SeasonClosed),
            ErrorCode::AlphaSeasonClosed,
        ),
    ] {
        w.force("PUT", Answer::new(409, answer));
        assert_eq!(w.launch(&sync, &a, "a", NEXT).unwrap_err().code, code);
        assert_eq!(sync_state(&sync, "a"), kept(reason));
        assert_eq!(w.outbox_len(), 1);
        // No answer about the season now: the stored refusal says nothing.
        w.force("PUT", Answer::new(503, "{}"));
        assert_eq!(
            w.launch(&sync, &a, "a", NEXT).unwrap_err().code,
            ErrorCode::AccountUnavailable
        );
        sync.due_now();
    }
    for status in [503, 404] {
        w.force("PUT", Answer::new(status, "{}"));
        assert_eq!(
            w.launch(&sync, &a, "a", NEXT).unwrap_err().code,
            ErrorCode::AccountUnavailable
        );
        sync.due_now();
        sync.check_access(&a, "a", NEXT).unwrap();
    }
    w.launch(&sync, &a, "a", NEXT).unwrap();
    assert_eq!(w.outbox_len(), 0);
    let puts = w.puts();
    assert_eq!(puts.len(), 8);
    assert!(puts.iter().all(|p| p.body == puts[0].body));
    assert_eq!(w.server("a", "softcore").len(), 2);
}

#[test]
fn late_old_build_progress_blocks_profile_swap_even_after_pull() {
    let w = World::new();
    let (sync, a) = (w.sync(), w.account("a"));
    w.launch(&sync, &a, "a", BUILD).unwrap();
    let next = "pd2r-alpha-next";
    w.set(|l| l.build = Some(next.into()));
    sync.check_access(&a, "a", next).unwrap();
    let pulled = sync.pull(&a, "a", next, None).unwrap();
    w.play(&session(2));
    assert_eq!(
        sync.publish(&pulled).unwrap_err().code,
        ErrorCode::AccountUnavailable
    );
    assert_eq!(sync.uploads()[0].build, BUILD);
    assert!(w.puts().is_empty());
}

#[test]
fn without_a_pinned_season_alpha_is_unavailable_and_standard_untouched() {
    let w = World::new();
    let sync = AlphaSync::new(
        w.dir.path().join("data"),
        w.live(),
        None,
        Box::new(|| {}),
        Box::new(|_| {}),
    );
    assert_eq!(sync.status(Some("a")), LeagueStatus::Unavailable);
    assert_eq!(
        sync.pull(&w.account("a"), "a", BUILD, None)
            .unwrap_err()
            .code,
        ErrorCode::AccountUnavailable
    );
    assert!(!w.live().exists());
    assert!(w.mock.hits_all().is_empty());
}

#[test]
fn an_outage_then_a_stale_softcore_write_keeps_both_stashes_isolated() {
    let w = World::new();
    let (sync, a) = (w.sync(), w.account("a"));
    w.launch(&sync, &a, "a", BUILD).unwrap();
    let soft = |tag| Files::from_iter(session(tag).into_iter().map(|(n, b)| (n.to_owned(), b)));
    let mut hard = Files::from(pair("Brave", true, 7));
    hard.insert(
        "ModernSharedStashHardCoreV2.d2i".into(),
        vec![b'J', b'M', 7],
    );
    w.play(&session(1));
    for (name, bytes) in &hard {
        fs::write(w.live().join(name), bytes).unwrap();
    }
    sync.capture(None).unwrap();
    for _ in 0..2 {
        w.force("PUT", Answer::new(503, "{}"));
    }
    assert!(sync.flush(&a));
    assert_eq!(w.outbox_len(), 2);
    for mode in ["softcore", "hardcore"] {
        assert_eq!(w.server("a", mode).len(), 1);
    }

    // A different device advances only Softcore before this client restarts.
    let other = soft(9);
    w.league
        .lock()
        .unwrap()
        .lines
        .get_mut(&("a".into(), S1.into(), "softcore".into()))
        .unwrap()
        .push(Rev {
            content_digest: content_digest(&other),
            digest: rev_digest(2, "other"),
            files: other.clone(),
        });
    drop(sync);
    let sync = w.sync();
    sync.due_now();
    assert!(!sync.flush(&a));
    assert_eq!(w.puts().len(), 4);
    for first in &w.puts()[..2] {
        assert_eq!(
            w.puts()
                .iter()
                .filter(|h| h.path == first.path && h.body == first.body)
                .count(),
            2
        );
    }
    assert_eq!(w.server("a", "hardcore")[1].files, hard);
    assert_eq!(w.server("a", "softcore")[1].files, other);
    w.launch(&sync, &a, "a", BUILD).unwrap();
    assert_eq!(saves::read_mode(&w.live(), Mode::Softcore).unwrap(), other);
    assert_eq!(saves::read_mode(&w.live(), Mode::Hardcore).unwrap(), hard);
    let kept = fs::read_dir(w.dir.path().join("data/kept"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    assert_eq!(saves::read_mode(&kept, Mode::Softcore).unwrap(), soft(1));
    assert!(saves::read_mode(&kept, Mode::Hardcore).unwrap().is_empty());
    sync.capture(None).unwrap();
    assert!(!sync.flush(&a));
    assert_eq!(w.puts().len(), 4);
    for mode in ["softcore", "hardcore"] {
        assert_eq!(w.server("a", mode).len(), 2);
    }
}

// ---- #378: challenge facts and the confirmed track ----

#[test]
fn each_modes_facts_file_syncs_with_its_saves_and_a_facts_only_change_uploads() {
    let w = World::new();
    let (sync, a) = (w.sync(), w.account("a"));
    w.launch(&sync, &a, "a", BUILD).unwrap();
    w.play(&session(1));
    let (sc, hc) = (Mode::Softcore.facts(), Mode::Hardcore.facts());
    w.play(&[
        (sc.as_str(), facts(Mode::Softcore, 5)),
        (hc.as_str(), facts(Mode::Hardcore, 3)),
    ]);
    sync.capture(None).unwrap();
    assert!(!sync.flush(&a));
    let files = |mode: &str| w.server("a", mode).last().unwrap().files.clone();
    assert_eq!(files("softcore").len(), 4);
    assert_eq!(files("softcore")[&sc], facts(Mode::Softcore, 5));
    assert_eq!(
        files("hardcore"),
        Files::from([(hc.clone(), facts(Mode::Hardcore, 3))]),
        "each mode carries only its own file"
    );
    assert_eq!(w.puts().len(), 2);
    // Only the facts changed: that mode uploads, the other does not.
    w.play(&[(sc.as_str(), facts(Mode::Softcore, 6))]);
    sync.capture(None).unwrap();
    assert!(!sync.flush(&a));
    assert_eq!(w.puts().len(), 3);
    assert_eq!(files("softcore")[&sc], facts(Mode::Softcore, 6));
    assert_eq!(w.server("a", "hardcore").len(), 2);
    // Unchanged: nothing is sent.
    sync.capture(None).unwrap();
    sync.flush(&a);
    assert_eq!(w.puts().len(), 3);
    // A fresh PC pulls both files back with their saves.
    fs::remove_dir_all(w.dir.path().join("data")).unwrap();
    fs::remove_dir_all(w.live()).unwrap();
    w.launch(&w.sync(), &a, "a", BUILD).unwrap();
    assert_eq!(
        fs::read(w.live().join(&sc)).unwrap(),
        facts(Mode::Softcore, 6)
    );
    assert_eq!(
        fs::read(w.live().join(&hc)).unwrap(),
        facts(Mode::Hardcore, 3)
    );
}

#[test]
fn a_refused_upload_keeps_the_facts_with_the_saves_they_came_from() {
    let w = World::new();
    let (sync, a) = (w.sync(), w.account("a"));
    w.launch(&sync, &a, "a", BUILD).unwrap();
    w.play(&session(1));
    let sc = Mode::Softcore.facts();
    w.play(&[(sc.as_str(), facts(Mode::Softcore, 5))]);
    w.force("PUT", Answer::new(422, r#"{"error":"invalid_snapshot"}"#));
    sync.capture(None).unwrap();
    assert!(!sync.flush(&a));
    assert_eq!(sync_state(&sync, "a"), kept(Some(Refused::Rejected)));
    let kept: Vec<_> = fs::read_dir(w.dir.path().join("data/kept"))
        .unwrap()
        .flatten()
        .collect();
    assert_eq!(kept.len(), 1);
    let mut want: Files = session(1)
        .into_iter()
        .map(|(n, b)| (n.to_owned(), b))
        .collect();
    want.insert(sc, facts(Mode::Softcore, 5));
    assert_eq!(
        saves::read_mode(&kept[0].path(), Mode::Softcore).unwrap(),
        want
    );
    assert_eq!(w.server("a", "softcore").len(), 1, "nothing merged or sent");
}

/// The lines logged since the last call.
fn logged(w: &World) -> Vec<String> {
    std::mem::take(&mut w.logged.lock().unwrap())
}

/// #420: a refused upload is one log line with the service's code and reason, and
/// never says whose it was or names a character.
#[test]
fn a_refused_upload_logs_its_reason_once_and_nothing_private() {
    let w = World::new();
    w.set(|l| {
        l.eligible.insert("acct-77".into());
    });
    let (sync, a) = (w.sync(), w.account("acct-77"));
    w.launch(&sync, &a, "acct-77", BUILD).unwrap();
    w.play(&session(1));
    sync.capture(None).unwrap();
    assert!(logged(&w).is_empty(), "nothing failed yet");
    let reason = "Amazona: level is above the cap, amazona of acct-77\n token=at-acct-77";
    let body = json!({"error": "rejected", "reason": reason});
    w.force("PUT", Answer::new(422, body.to_string()));
    assert!(!sync.flush(&a));
    assert!(!sync.flush(&a));
    sync.recover().unwrap();
    assert_eq!(
        logged(&w),
        [
            r#"alpha sync: softcore upload: status=422 code="rejected" reason="level is above the cap, <you> of <you> token=<redacted>" action="set aside""#
        ]
    );
}

/// #420: retries log only when the answer changes; new progress logs afresh.
#[test]
fn a_retried_upload_logs_only_on_change() {
    let w = World::new();
    let (sync, a) = (w.sync(), w.account("a"));
    w.launch(&sync, &a, "a", BUILD).unwrap();
    for tag in [1, 2] {
        w.play(&session(tag));
        sync.capture(None).unwrap();
        for status in [503, 503, 429] {
            w.force("PUT", Answer::new(status, r#"{"error":"busy"}"#));
            assert!(sync.flush(&a));
            sync.due_now();
        }
        assert!(!sync.flush(&a), "committed");
        let lines = logged(&w);
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert!(lines[0].contains(r#"status=503 code="busy""#) && lines[1].contains("status=429"));
    }
}

/// #420: an answer whose local write then fails (disk full, access denied) stays
/// due and comes back every pass; its two lines never set each other off.
#[test]
fn an_answer_that_cannot_be_stored_logs_each_line_once() {
    let w = World::new();
    let (sync, a) = (w.sync(), w.account("a"));
    w.launch(&sync, &a, "a", BUILD).unwrap();
    w.play(&session(1));
    sync.capture(None).unwrap();
    let passes = |status, body: &str| {
        for _ in 0..3 {
            w.force("PUT", Answer::new(status, body));
            assert!(sync.flush(&a), "still pending");
        }
        logged(&w)
    };
    w.force("PUT", Answer::new(503, r#"{"error":"busy"}"#));
    assert!(sync.flush(&a));
    sync.due_now();
    assert_eq!(logged(&w).len(), 1);

    // A folder in the way of the outbox entry's temp file: it cannot be replaced.
    let entry = sync.outbox(&line_id("a", S1, Mode::Softcore), false);
    let mut blocked = entry.clone().into_os_string();
    blocked.push(".tmp");
    fs::create_dir(&blocked).unwrap();
    let lines = passes(429, r#"{"error":"busy"}"#);
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert!(lines[0].contains("status=429") && lines[1].contains("softcore upload stopped: "));
    fs::remove_dir(&blocked).unwrap();

    // The same for a refusal whose copy cannot be kept: it is not set aside yet.
    let kept = w.dir.path().join("data/kept");
    fs::write(&kept, "").unwrap();
    let lines = passes(422, r#"{"error":"rejected"}"#);
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert!(lines[0].contains(r#"action="not set aside, retry""#));
    assert!(lines[1].contains("softcore upload stopped: "));
    fs::remove_file(&kept).unwrap();
    w.force("PUT", Answer::new(422, r#"{"error":"rejected"}"#));
    assert!(!sync.flush(&a));
    let lines = logged(&w);
    assert!(lines.len() == 1 && lines[0].contains(r#"action="set aside""#));
}

/// #420: a damaged outbox entry and a failed recovery each log once.
#[test]
fn unreadable_sync_state_is_logged_once() {
    let w = World::new();
    let (sync, a) = (w.sync(), w.account("a"));
    w.launch(&sync, &a, "a", BUILD).unwrap();
    let outbox = w.dir.path().join("data/outbox");
    fs::create_dir_all(&outbox).unwrap();
    fs::write(outbox.join("damaged.json"), "{").unwrap();
    fs::write(w.dir.path().join("data/owner.json"), "{").unwrap();
    for _ in 0..2 {
        assert!(sync.recover().is_err());
        assert!(sync.capture(None).is_err());
    }
    assert_eq!(
        logged(&w),
        [
            "alpha sync: an outbox entry cannot be read: Alpha sync state is unreadable",
            "alpha sync: local progress was not recovered or queued: Alpha sync state is unreadable",
        ]
    );
}

#[test]
fn pinned_play_requires_a_fresh_open_matching_pair_before_publication() {
    let w = World::new();
    let (sync, a) = (w.sync(), w.account("a"));
    let catalog = json!({"schema":1,"season":S1,"revision":2,
        "objectives":[{"id":"obj-0"}],"milestones":[]})
    .to_string();
    let pin = sha256_hex(catalog.as_bytes());
    let access = |hash: Value| {
        let body = json!({"eligible":true,"season":S1,"build":BUILD,"frozen":false,
            "modes":["softcore","hardcore"],"challenge_catalog_sha256":hash});
        w.force(
            "GET /v1/projects/pd2r/access",
            Answer::new(200, body.to_string()),
        );
        sync.check_access(&a, "a", BUILD)
    };
    for bad in [Value::Null, json!(""), json!("A".repeat(64))] {
        assert!(access(bad).is_err());
    }
    let mut track = track_json(S1, BUILD, 1, 0);
    track["end"] = Value::Null;
    track["catalog"]["sha256"] = json!(pin);
    let launch = |report: Option<Value>, bytes: Option<String>| {
        {
            let mut league = w.league.lock().unwrap();
            league.track = report;
            league.catalog = bytes;
        }
        let required = access(json!(pin))?;
        assert_eq!(required.as_ref(), Some(&pin));
        let pulled = sync.pull(&a, "a", BUILD, required)?;
        sync.publish(&pulled)
    };
    assert!(launch(None, None).is_err());
    assert!(launch(Some(track.clone()), None).is_err());
    assert!(launch(Some(track.clone()), Some("{}".into())).is_err());
    for (field, value) in [
        ("frozen", json!(true)),
        ("end", json!("2000-01-01T00:00:00Z")),
        ("season", json!("s2")),
        ("build", json!("other")),
        ("completed", json!(2)),
    ] {
        let mut bad = track.clone();
        bad[field] = value;
        let code = match field {
            "frozen" | "end" => ErrorCode::AlphaSeasonClosed,
            _ => ErrorCode::AccountUnavailable,
        };
        let refused = launch(Some(bad), Some(catalog.clone())).unwrap_err();
        assert_eq!(refused.code, code, "{field}");
    }
    assert_eq!(track_file(&w), None);
    assert_eq!(catalog_file(&w), None);
    launch(Some(track.clone()), Some(catalog.clone())).unwrap();
    let previous = track_file(&w).unwrap();
    assert!(previous.contains("state open"));
    assert!(launch(None, None).is_err(), "no stale fallback");
    assert_eq!(track_file(&w), Some(previous));
    assert_eq!(catalog_file(&w), Some(catalog.clone()));
    let other = access(json!("0".repeat(64))).unwrap();
    {
        let mut league = w.league.lock().unwrap();
        league.track = Some(track.clone());
        league.catalog = Some(catalog.clone());
    }
    assert!(sync.pull(&a, "a", BUILD, other).is_err());
    // Matching hashes alone cannot make a malformed or mismatched catalog playable.
    for bytes in ["{".to_owned(), catalog.replace("obj-0", "obj-1")] {
        let digest = sha256_hex(bytes.as_bytes());
        track["catalog"]["sha256"] = json!(digest);
        {
            let mut league = w.league.lock().unwrap();
            league.track = Some(track.clone());
            league.catalog = Some(bytes);
        }
        let required = access(json!(digest)).unwrap();
        assert!(sync.pull(&a, "a", BUILD, required).is_err());
    }
}

#[test]
fn the_confirmed_track_follows_each_pull_and_receipt_and_is_never_synced() {
    let w = World::new();
    let (sync, a) = (w.sync(), w.account("a"));
    let mut track = track_json(S1, BUILD, 3, 2);
    w.league.lock().unwrap().track = Some(track.clone());
    w.launch(&sync, &a, "a", BUILD).unwrap();
    let want = format!(
        "pd2r-challenge-track 1\nseason s1\nrevision 2\ncatalog-sha256 {}\nstate open\n\
         end 1803859200\nobjective obj-0 10 10 done\nobjective obj-1 10 10 done\nobjective obj-2 2 10\n\
         milestone reward-1 unlocked\nmilestone reward-2 unlocked\n",
        sha256_hex(CATALOG_JSON.as_bytes())
    );
    assert_eq!(track_file(&w).as_deref(), Some(want.as_str()));
    assert_eq!(catalog_file(&w).as_deref(), Some(CATALOG_JSON));
    assert!(saves::list(&w.live())
        .unwrap()
        .keys()
        .all(|n| !n.ends_with(".tmp")));

    // A receipt brings the newer track; the track file is never uploaded.
    track["frozen"] = json!(true);
    w.league.lock().unwrap().track = Some(track);
    w.play(&session(1));
    sync.capture(None).unwrap();
    assert!(!sync.flush(&a));
    assert!(track_file(&w).unwrap().contains("\nstate closed\n"));
    assert!(w
        .puts()
        .iter()
        .all(|p| p.body["files"].get(saves::TRACK).is_none()
            && p.body["files"].get(saves::CATALOG).is_none()));

    // Unreachable or refused: Play and sync go on; the game keeps the last file.
    let last = track_file(&w);
    for answer in [
        None,
        Some(track_json("s2", BUILD, 3, 2)),
        Some(track_json(S1, "pd2r-alpha-other", 3, 2)),
    ] {
        w.league.lock().unwrap().track = answer;
        w.launch(&sync, &a, "a", BUILD).unwrap();
        w.play(&session(2));
        sync.capture(None).unwrap();
        assert!(!sync.flush(&a));
        assert_eq!(track_file(&w), last);
    }
}

#[test]
fn another_account_never_reads_the_previous_accounts_track() {
    let w = World::new();
    let sync = w.sync();
    let (a, b) = (w.account("a"), w.account("b"));
    w.league.lock().unwrap().track = Some(track_json(S1, BUILD, 3, 2));
    w.launch(&sync, &a, "a", BUILD).unwrap();
    let a_track = track_file(&w).unwrap();
    assert_eq!(catalog_file(&w).as_deref(), Some(CATALOG_JSON));
    // B's first Play with the service's track unavailable: A's file is parked
    // with A's profile, B's fresh profile has none.
    w.league.lock().unwrap().track = None;
    w.launch(&sync, &b, "b", BUILD).unwrap();
    assert_eq!(track_file(&w), None);
    assert_eq!(catalog_file(&w), None);
    // Back to A, still unavailable: A's own last confirmed file returns.
    w.launch(&sync, &a, "a", BUILD).unwrap();
    assert_eq!(track_file(&w).as_deref(), Some(a_track.as_str()));
    assert_eq!(catalog_file(&w).as_deref(), Some(CATALOG_JSON));
    // Signing in as B removes A's track before B plays; A itself keeps it.
    sync.drop_track_unless(Some("a"));
    sync.drop_track_unless(None);
    assert!(track_file(&w).is_some());
    sync.drop_track_unless(Some("b"));
    assert_eq!(track_file(&w), None);
    assert_eq!(catalog_file(&w), None);
    // B's Play writes B's track.
    w.league.lock().unwrap().track = Some(track_json(S1, BUILD, 1, 1));
    w.launch(&sync, &b, "b", BUILD).unwrap();
    assert!(track_file(&w)
        .unwrap()
        .contains("objective obj-0 10 10 done\nmilestone reward-1 unlocked\n"));
}

// ---- #382: season end and the pinned catalog ----

#[test]
fn the_season_end_is_written_as_unix_seconds_or_omitted() {
    assert_eq!(unix_seconds("1970-01-01T00:00:00Z"), Some(0));
    assert_eq!(unix_seconds("2027-03-01T00:00:00Z"), Some(1_803_859_200));
    assert_eq!(unix_seconds("2024-02-29T23:59:59Z"), Some(1_709_251_199));
    assert_eq!(unix_seconds("2100-12-31T00:00:00Z"), Some(4_133_894_400));
    for bad in [
        "2023-02-29T00:00:00Z",
        "2100-02-29T00:00:00Z",
        "2027-13-01T00:00:00Z",
        "2027-00-01T00:00:00Z",
        "2027-04-31T00:00:00Z",
        "2027-01-01T24:00:00Z",
        "2027-01-01T00:60:00Z",
        "2027-01-01T00:00:60Z",
        "1969-12-31T23:59:59Z",
        "2027-01-01 00:00:00Z",
        "2027-01-01T00:00:00",
    ] {
        assert_eq!(unix_seconds(bad), None, "{bad}");
    }
    let mut body = track_json(S1, BUILD, 1, 1);
    let file = track(body.to_string().as_bytes()).unwrap().file();
    assert!(file.contains("\nstate open\nend 1803859200\nobjective "));
    body["end"] = Value::Null;
    let file = track(body.to_string().as_bytes()).unwrap().file();
    assert!(file.contains("\nstate open\nobjective ") && !file.contains("\nend "));
    body["end"] = json!("2027-02-30T00:00:00Z");
    assert!(
        track(body.to_string().as_bytes()).is_none(),
        "not a real time"
    );
}

#[test]
fn the_track_never_advances_past_a_catalog_that_could_not_be_written() {
    let w = World::new();
    let (sync, a) = (w.sync(), w.account("a"));
    let mut track = track_json(S1, BUILD, 3, 2);
    w.league.lock().unwrap().track = Some(track.clone());
    w.launch(&sync, &a, "a", BUILD).unwrap();
    let (first, cat) = (track_file(&w).unwrap(), catalog_file(&w).unwrap());
    assert!(w
        .mock
        .hits("/v1/projects/pd2r/challenges/catalog")
        .iter()
        .all(|h| h.auth.as_deref() == Some("Bearer at-a")));

    // A new catalog revision whose bytes are unavailable, wrong or too large:
    // Play and sync go on, the last good pair stays.
    let next = format!("{{\"catalog\":2,{}}}", " ".repeat(64));
    track["catalog"] = json!({"revision": 3, "sha256": sha256_hex(next.as_bytes())});
    let huge = format!("{next}{}", " ".repeat(256 * 1024 + 1 - next.len()));
    let mut too_big = track.clone();
    too_big["catalog"]["sha256"] = json!(sha256_hex(huge.as_bytes()));
    for (t, served) in [
        (&track, None),
        (&track, Some(CATALOG_JSON.to_owned())),
        (&track, Some(format!("{next} "))),
        (&too_big, Some(huge.clone())),
    ] {
        let mut l = w.league.lock().unwrap();
        (l.track, l.catalog) = (Some(t.clone()), served);
        drop(l);
        w.launch(&sync, &a, "a", BUILD).unwrap();
        w.play(&session(1));
        sync.capture(None).unwrap();
        assert!(!sync.flush(&a));
        assert_eq!(track_file(&w).as_deref(), Some(first.as_str()));
        assert_eq!(catalog_file(&w).as_deref(), Some(cat.as_str()));
    }
    // Exactly 256 KiB is accepted.
    let edge = format!("{next}{}", " ".repeat(256 * 1024 - next.len()));
    let mut l = w.league.lock().unwrap();
    too_big["catalog"]["sha256"] = json!(sha256_hex(edge.as_bytes()));
    (l.track, l.catalog) = (Some(too_big), Some(edge.clone()));
    drop(l);
    w.launch(&sync, &a, "a", BUILD).unwrap();
    assert_eq!(catalog_file(&w), Some(edge));

    // A matching receipt writes the catalog before the track, both atomically.
    let mut l = w.league.lock().unwrap();
    (l.track, l.catalog) = (Some(track.clone()), Some(next.clone()));
    drop(l);
    w.play(&session(2));
    sync.capture(None).unwrap();
    assert!(!sync.flush(&a));
    assert_eq!(catalog_file(&w), Some(next.clone()));
    assert!(track_file(&w).unwrap().contains("\nrevision 3\n"));
    assert!(saves::list(&w.live())
        .unwrap()
        .keys()
        .all(|n| !n.ends_with(".tmp")));

    // The catalog on disk already matches: the track advances without its bytes.
    track["frozen"] = json!(true);
    let mut l = w.league.lock().unwrap();
    (l.track, l.catalog) = (Some(track), None);
    drop(l);
    w.launch(&sync, &a, "a", BUILD).unwrap();
    assert!(track_file(&w).unwrap().contains("\nstate closed\n"));
    assert_eq!(catalog_file(&w), Some(next));
    assert!(w
        .puts()
        .iter()
        .all(|p| p.body["files"].get(saves::CATALOG).is_none()));
}

#[test]
fn hand_track_writes_the_catalog_first_and_keeps_the_pair_on_failure() {
    let dir = tempfile::tempdir().unwrap();
    let t = track(track_json(S1, BUILD, 1, 1).to_string().as_bytes()).unwrap();
    // No bytes and no catalog on disk: nothing is written.
    hand_track(dir.path(), &t, None).unwrap();
    assert!(saves::list(dir.path()).unwrap().is_empty());
    // The catalog cannot be written (a folder is in its way): the track is not.
    fs::create_dir(dir.path().join(saves::CATALOG)).unwrap();
    assert!(hand_track(dir.path(), &t, Some(CATALOG_JSON.as_bytes())).is_err());
    assert!(!dir.path().join(saves::TRACK).exists());
    fs::remove_dir(dir.path().join(saves::CATALOG)).unwrap();
    hand_track(dir.path(), &t, Some(CATALOG_JSON.as_bytes())).unwrap();
    assert_eq!(
        fs::read_to_string(dir.path().join(saves::TRACK)).unwrap(),
        t.file()
    );
}

// The League service's own answers (#423) to the build and season they are about.

const SAMPLE_ACCOUNT: &str = "acct-1";
const SAMPLE_SEASON: &str = "alpha-1";
const SAMPLE_BUILD: &str = "pd2r-alpha-test";

fn sample_world() -> (World, AlphaSync, Account) {
    let w = World::new();
    w.set(|l| {
        l.eligible.insert(SAMPLE_ACCOUNT.into());
        l.active = Some(SAMPLE_SEASON.into());
        l.build = Some(SAMPLE_BUILD.into());
    });
    let (sync, a) = (w.sync_for(SAMPLE_SEASON), w.account(SAMPLE_ACCOUNT));
    (w, sync, a)
}

/// Sends `sent` from the outbox and answers it with `s`: the player's sync state
/// after it, and the base revision the next upload names.
fn sample_upload(s: &Sample, sent: &Value) -> (SyncState, u64) {
    let (w, sync, a) = sample_world();
    let base_revision = sent["base_revision"].as_u64().unwrap();
    let id = line_id(SAMPLE_ACCOUNT, SAMPLE_SEASON, Mode::Softcore);
    let line = Line {
        account_id: SAMPLE_ACCOUNT.into(),
        season: SAMPLE_SEASON.into(),
        mode: Some(Mode::Softcore),
        revision: base_revision,
        ..Line::default()
    };
    sync.set_line(&id, &line).unwrap();
    let text = |key: &str| sent[key].as_str().unwrap().to_owned();
    let upload = Upload {
        account_id: SAMPLE_ACCOUNT.into(),
        season: SAMPLE_SEASON.into(),
        build: SAMPLE_BUILD.into(),
        mode: Mode::Softcore,
        base_revision,
        request_id: text("request_id"),
        content_digest: text("content_digest"),
        files: serde_json::from_value(sent["files"].clone()).unwrap(),
        attempted: false,
        retry_at: None,
        refused: None,
    };
    AlphaSync::write_json(&sync.outbox(&id, false), &upload).unwrap();
    w.sample(s);
    sync.flush(&a);
    w.all_sent();
    assert_eq!(w.mock.hits(s.path())[0].body, *sent);
    let logged = logged(&w).concat();
    let said = |key: &str| s.body[key].as_str().unwrap_or_default();
    let (code, reason) = (said("error"), said("reason"));
    match s.status {
        200 => assert_eq!(logged, ""),
        401 => assert!(logged.contains("the session ended"), "{logged}"),
        status => assert!(
            logged.contains(&format!("status={status} code={code:?} reason={reason:?}")),
            "{logged}"
        ),
    }
    let line = sync.line(&id).unwrap().unwrap();
    (sync_state(&sync, SAMPLE_ACCOUNT), line.revision)
}

#[test]
fn the_save_service_samples_are_read() {
    samples("save.json", |s| {
        for name in ["launch-first", "launch"] {
            let s = s.take(name);
            let (w, sync, a) = sample_world();
            w.sample(&s);
            let pulled = sync.pull(&a, SAMPLE_ACCOUNT, SAMPLE_BUILD, None).unwrap();
            w.all_sent();
            assert_eq!(w.mock.hits(s.path())[0].body, s.sent);
            let head = &pulled.heads[0].1;
            let got = json!({"season": SAMPLE_SEASON, "mode": "softcore", "revision": head.revision,
                "digest": head.digest, "content_digest": head.content_digest,
                "files": encode(&head.files)});
            assert_eq!(got, s.body, "{name}");
        }
        let snapshot = s.take("snapshot");
        let head = wire::snapshot(
            snapshot.answer().body.as_bytes(),
            SAMPLE_SEASON,
            Mode::Softcore,
        );
        assert_eq!(json!(encode(&head.unwrap().files)), snapshot.body["files"]);
        let frozen = s.take("launch-frozen");
        let (w, sync, a) = sample_world();
        w.sample(&frozen);
        let e = sync
            .pull(&a, SAMPLE_ACCOUNT, SAMPLE_BUILD, None)
            .unwrap_err();
        w.all_sent();
        assert_eq!(e.code, ErrorCode::AlphaSeasonClosed);

        // The facts file's `level` is above every character's: accepted as any other.
        let accepted = s.take("upload-level-above-every-character");
        let files = serde_json::from_value(accepted.sent["files"].clone()).unwrap();
        let files = decode_all(&files).unwrap();
        assert_eq!(check_set(&files, Mode::Softcore), Ok(()));
        assert_eq!(content_digest(&files), accepted.sent["content_digest"]);
        assert!(files[&Mode::Softcore.facts()].ends_with(b"\nlevel 3\n"));
        let (state, base) = sample_upload(&accepted, &accepted.sent);
        assert!(matches!(state, SyncState::Committed { .. }), "{state:?}");
        assert_eq!(base, 2);

        for (name, reason) in [
            ("upload-conflict", Refused::Conflict),
            ("upload-request-reused", Refused::Conflict),
            ("upload-rejected", Refused::Rejected),
            ("upload-invalid-snapshot", Refused::Rejected),
            ("upload-digest-mismatch", Refused::Rejected),
            ("upload-too-large", Refused::Rejected),
            ("upload-not-eligible", Refused::AccessLost),
            ("upload-frozen", Refused::SeasonClosed),
        ] {
            let s = s.take(name);
            // The one answer whose request was too large to keep.
            let sent = if s.sent.is_null() {
                &accepted.sent
            } else {
                &s.sent
            };
            let want = (kept(Some(reason)), sent["base_revision"].as_u64().unwrap());
            assert_eq!(sample_upload(&s, sent), want, "{name}");
        }
        let refused = s.take("upload-unauthenticated");
        let want = SyncState::Pending { retry_after: None };
        assert_eq!(sample_upload(&refused, &refused.sent), (want, 2));
        let outage = s.take("upload-unavailable");
        let (state, _) = sample_upload(&outage, &outage.sent);
        assert!(
            matches!(
                state,
                SyncState::Pending {
                    retry_after: Some(10..=15)
                }
            ),
            "{state:?}"
        );
    });
}

/// A frozen season's answer as if it were open, to show nothing else refuses it.
fn reopened(mut s: Sample) -> Sample {
    assert_eq!(s.body["frozen"], true);
    s.body["frozen"] = json!(false);
    s
}

#[test]
fn the_season_service_samples_are_read() {
    samples("season.json", |s| {
        let catalog = s.take("challenge-catalog");
        let pin = sha256_hex(catalog.text.as_ref().unwrap().as_bytes());
        let previous = ["pd2r-alpha-previous"].as_slice();
        for (name, want, access, compatible) in [
            (
                "access-without-challenges",
                Ok(None),
                AlphaAccess::Eligible,
                [].as_slice(),
            ),
            (
                "access",
                Ok(Some(pin.clone())),
                AlphaAccess::Eligible,
                previous,
            ),
            (
                "access-frozen",
                Err(ErrorCode::AlphaSeasonClosed),
                AlphaAccess::Eligible,
                previous,
            ),
            (
                "access-not-eligible",
                Err(ErrorCode::SignInRefused),
                AlphaAccess::NotEligible,
                &[],
            ),
            (
                "access-unauthenticated",
                Err(ErrorCode::AccountUnavailable),
                AlphaAccess::Unavailable { retry_after: None },
                &[],
            ),
            (
                "access-unavailable",
                Err(ErrorCode::AccountUnavailable),
                AlphaAccess::Unavailable {
                    retry_after: Some(15),
                },
                &[],
            ),
        ] {
            let s = s.take(name);
            let (w, sync, a) = sample_world();
            w.sample(&s);
            let got = sync.check_access(&a, SAMPLE_ACCOUNT, SAMPLE_BUILD);
            assert_eq!(got.map_err(|e| e.code), want, "{name}");
            assert_eq!(sync.cache().compatible_upload_builds, compatible, "{name}");
            assert_eq!(sync.cache().frozen, name == "access-frozen");
            w.sample(&s);
            assert_eq!(a.alpha_access(), access, "{name}");
            if name == "access-frozen" {
                w.sample(&reopened(s));
                let got = sync.check_access(&a, SAMPLE_ACCOUNT, SAMPLE_BUILD);
                assert_eq!(got.unwrap().as_ref(), Some(&pin));
            }
            w.all_sent();
        }

        let row = |character: &str, fallen| Standing {
            rank: 1,
            character: character.into(),
            class: "Tester".into(),
            level: 3,
            fallen,
        };
        for (name, want) in [
            ("standings-empty", Some((vec![], vec![]))),
            (
                "standings",
                Some((vec![row("Hero", false)], vec![row("Brave", true)])),
            ),
            ("standings-frozen", None),
        ] {
            let s = s.take(name);
            let (w, sync, a) = sample_world();
            let shown = |s: &Sample| {
                w.sample(s);
                sync.refresh_public(&a);
                w.all_sent();
                board(&sync, None).map(|b| (b.softcore, b.hardcore))
            };
            assert_eq!(shown(&s), want, "{name}");
            if name == "standings-frozen" {
                assert_eq!(shown(&reopened(s)), Some((vec![], vec![])));
            }
        }

        let (w, sync, a) = sample_world();
        for (name, state) in [("challenges", "open"), ("challenges-frozen", "closed")] {
            let s = s.take(name);
            w.sample(&s);
            let track = sync.challenges(&a, SAMPLE_ACCOUNT, SAMPLE_BUILD).unwrap();
            // The page gets every member the service sent, under the same name.
            assert_eq!(serde_json::to_value(&track).unwrap(), s.body, "{name}");
            assert!(track.file().contains(&format!("\nstate {state}\n")));
            w.sample(&catalog);
            let bytes = AlphaSync::catalog(&a, SAMPLE_ACCOUNT, &track);
            assert_eq!(bytes, catalog.text.clone().map(String::into_bytes));
        }
        for name in ["challenges-none", "challenges-not-eligible"] {
            w.sample(&s.take(name));
            let got = sync.challenges(&a, SAMPLE_ACCOUNT, SAMPLE_BUILD);
            assert_eq!(
                got.unwrap_err().code,
                ErrorCode::AccountUnavailable,
                "{name}"
            );
        }
        w.all_sent();

        let ended = s.take("upload-ended");
        assert_eq!(
            sample_upload(&ended, &ended.sent),
            (kept(Some(Refused::SeasonClosed)), 2)
        );
    });
}

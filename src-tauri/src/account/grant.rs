//! The signed account grant (#432): which looks, title and badge this account
//! owns in every mod, made out to this device's key. The launcher asks for it, keeps
//! the last one per account for offline starts and hands it to the game, which
//! alone checks the signature. Everything here is editable by the player, so
//! nothing here decides ownership.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard, TryLockError};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::companion::{id, proof};
use super::device::DeviceKey;
use super::{err, unavailable, Account, Limit, Method};
use crate::contract::{ErrorCode, LauncherError};

/// The handoff value that owns nothing: signed out, or no grant at all.
pub const NONE: &str = "null";
/// The largest grant, in the service's reply and as the game reads it.
pub(super) const MAX_GRANT: usize = 2048;
const MAX_LOOKS: usize = 16;
/// A timed entry counts from this long before the grant was issued.
const CLOCK_SKEW: u64 = 300;

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
struct Grant {
    version: u64,
    device: String,
    revision: u64,
    issued_at: u64,
    looks: Vec<Entry>,
    title: Option<Entry>,
    badge: Option<Entry>,
    proof: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
struct Entry {
    id: String,
    /// Exclusive Unix seconds; `None` is permanent.
    until: Option<u64>,
}

/// `text` as a grant for `device` with exactly the contract's members, or `None`.
/// Unlike the service's other replies it may not gain a member (#414): the proof
/// covers the whole object, so one dropped here would break it.
fn read(text: &[u8], device: &str) -> Option<Grant> {
    if text.len() > MAX_GRANT || text.contains(&b'\\') {
        return None;
    }
    // Repeated members and wrong types fail here...
    let grant: Grant = serde_json::from_slice(text).ok()?;
    // ...and missing nulls, unknown members and positional arrays here.
    let tree: Value = serde_json::from_slice(text).ok()?;
    if serde_json::to_value(&grant).ok()? != tree {
        return None;
    }
    let mut looks: Vec<&str> = grant.looks.iter().map(|e| e.id.as_str()).collect();
    looks.sort_unstable();
    let valid = grant.version == 1
        && grant.device == device
        && looks.len() <= MAX_LOOKS
        && looks.windows(2).all(|w| w[0] != w[1])
        && grant.entries().all(|e| id(&e.id))
        && proof(&grant.proof)
        && grant
            .proof
            .split_once('.')
            .is_some_and(|(_, s)| s.len() == 86);
    valid.then_some(grant)
}

impl Grant {
    fn entries(&self) -> impl Iterator<Item = &Entry> {
        self.looks.iter().chain(&self.title).chain(&self.badge)
    }

    /// Compact, as it is stored and handed over.
    fn text(&self) -> String {
        serde_json::to_string(self).expect("plain members serialize")
    }
}

/// Every look `old` still holds at `now` is in `new` for at least as long, and so
/// is some title and some badge. Which one does not count: a changed badge must not
/// cost a device place. An entry that ran out by itself is not missed.
fn covers(old: &Grant, new: &Grant, now: u64) -> bool {
    let holds = |e: &&Entry| {
        e.until
            .is_none_or(|u| old.issued_at.saturating_sub(CLOCK_SKEW) <= now && now < u)
    };
    let end = |e: &Entry| e.until.unwrap_or(u64::MAX);
    let slot = |old: &Option<Entry>, new: &Option<Entry>| {
        old.iter()
            .filter(holds)
            .all(|o| new.iter().any(|n| end(n) >= end(o)))
    };
    let look = |o: &Entry| new.looks.iter().any(|n| n.id == o.id && end(n) >= end(o));
    old.looks.iter().filter(holds).all(look)
        && slot(&old.title, &new.title)
        && slot(&old.badge, &new.badge)
}

/// The device key and the last grant of each account, in one plain JSON file of
/// account id to grant text. Held as one, so no two callers reconcile at once.
pub(super) struct Grants {
    pub(super) file: PathBuf,
    pub(super) key: Box<dyn DeviceKey>,
}

impl Grants {
    fn device(&self) -> Result<String, LauncherError> {
        self.key
            .public()
            .map_err(|e| err(ErrorCode::Internal, &format!("device key: {e}")))
    }

    /// The stored grants made out to `device`. One for a deleted key, or a changed
    /// one that no longer reads, counts as absent; so does an unreadable file. When
    /// none is left, as after a broken key was replaced, the file goes too.
    fn stored(&self, device: &str) -> BTreeMap<String, Grant> {
        let all: BTreeMap<String, String> = std::fs::read(&self.file)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        let live: BTreeMap<_, _> = all
            .into_iter()
            .filter_map(|(account, text)| Some((account, read(text.as_bytes(), device)?)))
            .collect();
        if live.is_empty() {
            self.clear();
        }
        live
    }

    /// The stored grant of one account, as text.
    fn last(&self, account_id: &str) -> Option<String> {
        let device = self.device().ok()?;
        let grant = self.stored(&device).remove(account_id)?;
        Some(grant.text())
    }

    /// Drops every stored grant. Best effort: without the old key none of them
    /// reads any more, here or in the game.
    fn clear(&self) {
        let _ = std::fs::remove_file(&self.file);
    }
}

impl Account {
    /// The grant `account_id`'s game starts with, or [`NONE`]. When the service
    /// gives none the last one stored does, so an offline start keeps its looks;
    /// only a missing session or another account gets [`NONE`] at once.
    pub fn launch_grant(&self, account_id: &str) -> String {
        let Some(grants) = &self.grants else {
            return NONE.to_owned();
        };
        let grants = match idle(grants) {
            Some(g) => g,
            None => {
                // An earlier game's request is still out: share what it brings
                // rather than wait for a second one.
                let g = grants.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(last) = g.last(account_id) {
                    return last;
                }
                g
            }
        };
        match self.reconcile(&grants, account_id) {
            Ok(text) => text,
            Err(e) if e.code == ErrorCode::NotSignedIn => NONE.to_owned(),
            Err(_) => grants.last(account_id).unwrap_or_else(|| NONE.to_owned()),
        }
    }

    /// A new grant for a running game of `account_id`, stored too. An error is a
    /// failed call, also while another request is out.
    pub(super) fn fresh_grant(&self, account_id: &str) -> Result<String, LauncherError> {
        let grants = self.grants.as_ref().ok_or_else(unavailable)?;
        let grants = idle(grants).ok_or_else(unavailable)?;
        self.reconcile(&grants, account_id)
    }

    /// Asks for a grant and stores it. When it no longer covers the stored one,
    /// the device key is replaced first, so no copy of the old grant works here
    /// again. The key goes before anything else changes: cut off earlier, the
    /// stored grant still shows the difference next time; cut off later, only
    /// grants for a deleted key are left, and those count as absent.
    fn reconcile(&self, grants: &Grants, account_id: &str) -> Result<String, LauncherError> {
        let device = grants.device()?;
        let mut new = self.ask(account_id, &device)?;
        let mut all = grants.stored(&device);
        // The service's clock, not this computer's: it cannot be set ahead to make
        // a withdrawn entry look run out.
        if all
            .get(account_id)
            .is_some_and(|old| !covers(old, &new, new.issued_at))
        {
            if grants.key.delete().is_err() {
                // Not stored, so the next answer finds the difference and tries again.
                return Ok(new.text());
            }
            grants.clear();
            all.clear();
            new = self.ask(account_id, &grants.device()?)?;
        }
        let text = new.text();
        all.insert(account_id.to_owned(), new);
        let all: BTreeMap<_, _> = all.iter().map(|(a, g)| (a, g.text())).collect();
        let bytes = serde_json::to_vec(&all).expect("strings serialize");
        // A failed write only costs the next offline start this answer.
        let _ = crate::state::write_atomic(&grants.file, &bytes);
        Ok(text)
    }

    /// One `POST /v1/account/grant`. Anything but a well-formed grant for
    /// `device` is a failed call.
    fn ask(&self, account_id: &str, device: &str) -> Result<Grant, LauncherError> {
        let reply = self.send_as(
            account_id,
            Method::Post,
            "/v1/account/grant",
            Some(&json!({ "device": device })),
            Limit::Json,
        )?;
        (reply.status == 200)
            .then(|| read(&reply.body, device))
            .flatten()
            .ok_or_else(unavailable)
    }
}

/// The grants, unless a request for one is out.
fn idle(grants: &Mutex<Grants>) -> Option<MutexGuard<'_, Grants>> {
    match grants.try_lock() {
        Ok(g) => Some(g),
        Err(TryLockError::Poisoned(e)) => Some(e.into_inner()),
        Err(TryLockError::WouldBlock) => None,
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::io;
    use std::sync::Arc;
    use std::time::Duration;

    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use base64::Engine;

    use super::*;
    use crate::account::tests::Answer;
    use crate::alpha::sync::tests::World;

    const T: u64 = 1_797_789_600;
    const PATH: &str = "/v1/account/grant";
    const ROUTE: &str = "POST /v1/account/grant";

    /// A device key that is only a number: each delete makes the next one.
    #[derive(Clone, Default)]
    pub(crate) struct FakeKey(Arc<Mutex<Fake>>);

    #[derive(Default)]
    struct Fake {
        made: u8,
        /// No key store at all.
        missing: bool,
        /// Deleting fails.
        stuck: bool,
    }

    /// The `n`th [`FakeKey`]'s public key.
    pub(crate) fn device(n: u8) -> String {
        URL_SAFE_NO_PAD.encode([n; 64])
    }

    impl DeviceKey for FakeKey {
        fn public(&self) -> io::Result<String> {
            let key = self.0.lock().unwrap();
            if key.missing {
                return Err(io::ErrorKind::Unsupported.into());
            }
            Ok(device(key.made))
        }

        fn delete(&self) -> io::Result<()> {
            let mut key = self.0.lock().unwrap();
            if key.stuck {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            key.made += 1;
            Ok(())
        }
    }

    /// A grant for `device`: one permanent look, a permanent title and a badge
    /// until [`T`] + 300.
    pub(crate) fn grant(device: &str) -> Value {
        json!({"version": 1, "device": device, "revision": 12, "issued_at": T,
            "looks": [{"id": "angelic_wings", "until": null}],
            "title": {"id": "genesis_founder", "until": null},
            "badge": {"id": "member_2", "until": T + 300},
            "proof": format!("test-1.{}", "A".repeat(86))})
    }

    /// The mock service's own answer: a grant for `device` that owns nothing.
    pub(crate) fn no_looks(device: &str) -> String {
        let none = with(device, |g| {
            (g["looks"], g["title"], g["badge"]) = (json!([]), json!(null), json!(null));
        });
        read(none.to_string().as_bytes(), device).unwrap().text()
    }

    fn with(device: &str, edit: impl FnOnce(&mut Value)) -> Value {
        let mut v = grant(device);
        edit(&mut v);
        v
    }

    fn value(text: &str) -> Value {
        serde_json::from_str(text).unwrap()
    }

    fn give(w: &World, body: &Value) {
        w.force(ROUTE, Answer::new(200, body.to_string()));
    }

    #[test]
    fn only_a_whole_grant_for_this_device_is_read() {
        let me = &device(0);
        let good = grant(me);
        let text = read(good.to_string().as_bytes(), me).unwrap().text();
        assert_eq!(value(&text), good);
        assert_eq!(read(text.as_bytes(), me).unwrap().text(), text);
        assert!(!text.contains(' '), "compact");
        // The service's own sample, member for member.
        let sample = r#"{"version":1,"device":"88owpYltb0p_LZNY0nhDbK51iuRbWJwrfokWx_q1nF93mIQa_23INeuUMA-e8p0wdItSQDCc7UZCRGVqkV0rcA","revision":12,"issued_at":1797789600,"looks":[{"id":"genesis_footsteps","until":null},{"id":"angelic_wings","until":1800381600}],"title":{"id":"genesis_founder","until":null},"badge":{"id":"member_2","until":1800381600},"proof":"fixture-1.R31KZd0oXnqsvYclz4tVlPeUFoXu20IYQVyONSnrFVFBKlF1vaJ9FISGc_5sliT0NpaUDaha2FtEyVUSZTQ9Bw"}"#;
        let theirs = value(sample)["device"].as_str().unwrap().to_owned();
        let same = read(sample.as_bytes(), &theirs).unwrap().text();
        assert_eq!(same, sample);
        // The largest one the contract allows still fits.
        let full = with(me, |g| {
            g["looks"] = (10..26)
                .map(|i| json!({"id": format!("{}{i}", "l".repeat(30)), "until": T}))
                .collect();
        });
        assert!(read(full.to_string().as_bytes(), me).is_some());

        type Edit = fn(&mut Value);
        let edits: [Edit; 18] = [
            |g| g["version"] = json!(2),
            |g| g["device"] = json!(device(1)),
            |g| g["revision"] = json!(-1),
            |g| g["issued_at"] = json!("1"),
            |g| g["looks"] = json!(null),
            |g| g["looks"] = json!([["angelic_wings", null]]),
            |g| g["looks"][0]["id"] = json!("Angelic"),
            |g| g["looks"][0]["since"] = json!(1),
            |g| g["looks"][0]["until"] = json!(1.5),
            |g| g["looks"] = json!([{"id": "a", "until": 1}, {"id": "a", "until": 2}]),
            |g| {
                g["looks"] = (0..17)
                    .map(|i| json!({"id": format!("l{i}"), "until": null}))
                    .collect()
            },
            |g| g["title"] = json!({"id": "genesis_founder"}),
            |g| drop(g.as_object_mut().unwrap().remove("badge")),
            |g| g["account_id"] = json!("a"),
            |g| g["proof"] = json!("A".repeat(86)),
            |g| g["proof"] = json!(format!("test-1.{}", "A".repeat(85))),
            |g| g["proof"] = json!(format!("test 1.{}", "A".repeat(86))),
            |g| g["proof"] = json!(null),
        ];
        for (i, edit) in edits.into_iter().enumerate() {
            let bad = with(me, edit).to_string();
            assert_eq!(read(bad.as_bytes(), me), None, "{i}: {bad}");
        }
        for bad in [
            text.replacen(r#""version":1"#, r#""version":1,"version":1"#, 1),
            text.replacen("angelic_wings", r"angelic\u005fwings", 1),
            format!("{text}{}", " ".repeat(MAX_GRANT)),
            format!("[{text}]"),
            text[..text.len() - 1].to_owned(),
            "null".to_owned(),
        ] {
            assert_eq!(read(bad.as_bytes(), me), None, "{bad}");
        }
    }

    #[test]
    fn a_grant_covers_another_when_nothing_held_is_missing_or_shorter() {
        let of = |edit: &dyn Fn(&mut Value)| {
            read(with(&device(0), edit).to_string().as_bytes(), &device(0)).unwrap()
        };
        let old = of(&|_| ());
        let check = |edit: &dyn Fn(&mut Value), now| covers(&old, &of(edit), now);
        assert!(check(&|_| (), T));
        // More, longer and permanent rights cover it.
        assert!(check(
            &|g| {
                g["looks"] =
                    json!([{"id": "b", "until": 9}, {"id": "angelic_wings", "until": null}]);
                g["badge"]["until"] = json!(T + 301);
            },
            T
        ));
        assert!(check(&|g| g["badge"]["until"] = json!(null), T));
        // A badge that ran out by itself is not missed, a withdrawn one is.
        assert!(!check(&|g| g["badge"] = json!(null), T + 299));
        assert!(check(&|g| g["badge"] = json!(null), T + 300));
        assert!(!check(&|g| g["badge"]["until"] = json!(T + 299), T));
        // Another badge in its place covers it when it lasts as long.
        let other =
            |until| move |g: &mut Value| g["badge"] = json!({"id": "member_3", "until": until});
        assert!(check(&other(Some(T + 300)), T));
        assert!(check(&other(None), T));
        assert!(!check(&other(Some(T + 299)), T));
        assert!(!check(&|g| g["looks"][0]["id"] = json!("another_look"), T));
        // A permanent entry holds whatever the clock says; a timed one does not
        // count long before its grant was issued.
        assert!(!check(&|g| g["title"] = json!(null), 0));
        assert!(!check(&|g| g["looks"][0]["until"] = json!(u64::MAX - 1), 0));
        assert!(!check(&|g| g["looks"] = json!([]), T));
        assert!(!check(&|g| g["badge"] = json!(null), T - 300));
        assert!(check(&|g| g["badge"] = json!(null), T - 301));
        // The same id in another place is another entry.
        assert!(!check(
            &|g| {
                g["title"] = json!(null);
                g["looks"] = json!([{"id": "angelic_wings", "until": null},
                    {"id": "genesis_founder", "until": null}]);
            },
            T
        ));
    }

    /// The service's grant reaches the game and is kept; without an answer the
    /// same account starts with it again, and nobody else does.
    #[test]
    fn an_offline_start_uses_the_last_grant_of_the_same_account_only() {
        let w = World::new();
        let good = grant(&device(0));
        // Also when the access token has to be renewed first.
        w.force(ROUTE, Answer::new(401, "{}"));
        give(&w, &good);
        let got = w.account("a").launch_grant("a");
        assert_eq!(value(&got), good);
        let hits = w.mock.hits(PATH);
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[1].auth.as_deref(), Some("Bearer at-a"));
        assert_eq!(hits[1].body, json!({ "device": device(0) }));

        // A new launcher, which only has the file.
        let a = w.account("a");
        let mut renamed = good.clone();
        renamed["looks"][0]["id"] = json!("Not An Id");
        for failed in [
            Answer::new(429, r#"{"error":"too_many_devices"}"#),
            Answer::new(503, "{}"),
            Answer::new(404, r#"{"error":"not_found"}"#),
            Answer::new(200, "{"),
            Answer::new(200, grant(&device(1)).to_string()),
            Answer::new(200, renamed.to_string()),
            Answer::new(200, format!("{good}{}", " ".repeat(MAX_GRANT))),
            Answer::new(200, format!("{good}{}", " ".repeat(70_000))),
        ] {
            w.force(ROUTE, failed);
            assert_eq!(a.launch_grant("a"), got);
            // A running game's call fails instead: it keeps what it has.
            w.force(ROUTE, Answer::new(503, "{}"));
            let e = a.fresh_grant("a").unwrap_err();
            assert_eq!(e.code, ErrorCode::AccountUnavailable);
        }
        w.force(ROUTE, Answer::new(503, "{}"));
        assert_eq!(w.account("b").launch_grant("b"), NONE);
        // Asked for an account that is not the signed-in one: not even its own.
        assert_eq!(w.account("b").launch_grant("a"), NONE);
        a.sign_out().unwrap();
        assert_eq!(a.launch_grant("a"), NONE);
        // Signed out or not, the grant is kept for the next offline start.
        w.force(ROUTE, Answer::new(503, "{}"));
        assert_eq!(w.account("a").launch_grant("a"), got);
    }

    #[test]
    fn a_missing_or_changed_file_is_an_empty_cache() {
        let w = World::new();
        let file = w.grants();
        let a = w.account("a");
        let offline = || {
            w.force(ROUTE, Answer::new(503, "{}"));
            a.launch_grant("a")
        };
        assert_eq!(offline(), NONE);
        let good = grant(&device(0)).to_string();
        for (bytes, kept) in [
            (json!({ "a": good }).to_string(), true),
            ("{".to_owned(), false),
            (json!({ "a": 1 }).to_string(), false),
            (json!({ "b": good }).to_string(), false),
            (json!({ "a": format!("{good} x") }).to_string(), false),
            (
                json!({ "a": grant(&device(1)).to_string() }).to_string(),
                false,
            ),
        ] {
            std::fs::write(&file, &bytes).unwrap();
            assert_eq!(offline() != NONE, kept, "{bytes}");
        }
        // The next answer replaces a broken file.
        std::fs::write(&file, "{").unwrap();
        give(&w, &grant(&device(0)));
        a.launch_grant("a");
        assert_ne!(offline(), NONE);
    }

    /// Without a key store there is no grant, and nothing is asked.
    #[test]
    fn no_key_store_means_no_grant() {
        let w = World::new();
        w.key.0.lock().unwrap().missing = true;
        assert_eq!(w.account("a").launch_grant("a"), NONE);
        assert!(w.mock.hits(PATH).is_empty());
    }

    /// A withdrawn right replaces the device key: the earlier grants are for a key
    /// that no longer exists, whoever they were for.
    #[test]
    fn a_withdrawal_replaces_the_key_and_drops_every_stored_grant() {
        let w = World::new();
        give(&w, &grant(&device(0)));
        w.account("b").launch_grant("b");
        let a = w.account("a");
        give(&w, &grant(&device(0)));
        a.launch_grant("a");
        let backup = std::fs::read(w.grants()).unwrap();
        // Ran out by itself: the same key.
        let ended = with(&device(0), |g| {
            g["issued_at"] = json!(T + 300);
            g["badge"] = json!(null);
        });
        give(&w, &ended);
        assert_eq!(value(&a.launch_grant("a")), ended);
        assert_eq!(w.key.public().unwrap(), device(0));

        let less = |n: u8| with(&device(n), |g| g["looks"] = json!([]));
        give(&w, &less(0));
        give(&w, &less(1));
        // By a running game's refresh as much as by a start.
        assert_eq!(value(&a.fresh_grant("a").unwrap()), less(1));
        assert_eq!(w.key.public().unwrap(), device(1));
        let asked = w.mock.hits(PATH);
        assert_eq!(asked.last().unwrap().body, json!({ "device": device(1) }));
        w.force(ROUTE, Answer::new(503, "{}"));
        assert_eq!(value(&a.launch_grant("a")), less(1), "stored");
        w.force(ROUTE, Answer::new(503, "{}"));
        assert_eq!(w.account("b").launch_grant("b"), NONE, "dropped");
        // A copy of the file from before brings nothing back.
        std::fs::write(w.grants(), backup).unwrap();
        w.force(ROUTE, Answer::new(503, "{}"));
        assert_eq!(a.launch_grant("a"), NONE);
        assert!(!w.grants().exists());
    }

    /// Another badge that lasts as long keeps the key, one that ends earlier does not.
    #[test]
    fn a_changed_badge_keeps_the_key() {
        let w = World::new();
        let a = w.account("a");
        let badge = |n: u8, id: &str, until: u64| {
            with(&device(n), |g| {
                g["badge"] = json!({"id": id, "until": until})
            })
        };
        for (id, until) in [("member_2", 300), ("member_3", 300), ("member_1", 400)] {
            let next = badge(0, id, T + until);
            give(&w, &next);
            assert_eq!(value(&a.launch_grant("a")), next);
        }
        assert_eq!(w.mock.hits(PATH).len(), 3);
        assert_eq!(w.key.public().unwrap(), device(0));
        give(&w, &badge(0, "member_3", T + 399));
        give(&w, &badge(1, "member_3", T + 399));
        a.launch_grant("a");
        assert_eq!(w.key.public().unwrap(), device(1));
    }

    /// The service says what still holds: a badge withdrawn before its end counts
    /// even when this computer's clock is long past that end.
    #[test]
    fn a_withdrawal_is_judged_by_the_services_clock() {
        let w = World::new();
        let a = w.account("a");
        let at = |n: u8, issued: u64, badge: Value| {
            with(&device(n), |g| {
                g["issued_at"] = json!(issued);
                g["badge"] = badge;
            })
        };
        // 1970: ended by any real clock.
        give(&w, &at(0, 1_000, json!({"id": "member_2", "until": 2_000})));
        a.launch_grant("a");
        give(&w, &at(0, 1_999, json!(null)));
        give(&w, &at(1, 1_999, json!(null)));
        a.launch_grant("a");
        assert_eq!(w.key.public().unwrap(), device(1));
    }

    #[test]
    fn a_replacement_cut_short_leaves_no_grant_until_the_next_answer() {
        let w = World::new();
        let a = w.account("a");
        let less = |n: u8| with(&device(n), |g| g["title"] = json!(null));
        for (n, failed) in [
            Answer::new(429, r#"{"error":"too_many_devices"}"#),
            Answer::new(503, "{}"),
            Answer::new(200, "{"),
        ]
        .into_iter()
        .enumerate()
        {
            let n = n as u8;
            give(&w, &grant(&device(n)));
            a.launch_grant("a");
            give(&w, &less(n));
            w.force(ROUTE, failed);
            assert_eq!(a.launch_grant("a"), NONE);
            assert_eq!(w.key.public().unwrap(), device(n + 1));
            assert!(!w.grants().exists());
            w.force(ROUTE, Answer::new(503, "{}"));
            assert_eq!(a.launch_grant("a"), NONE);
        }
        give(&w, &less(3));
        assert_eq!(value(&a.launch_grant("a")), less(3));
        assert_eq!(w.key.public().unwrap(), device(3), "once per withdrawal");

        // A key that cannot be deleted: the new grant, and another try next time.
        give(&w, &grant(&device(3)));
        a.launch_grant("a");
        w.key.0.lock().unwrap().stuck = true;
        give(&w, &less(3));
        assert_eq!(value(&a.launch_grant("a")), less(3));
        w.key.0.lock().unwrap().stuck = false;
        give(&w, &less(3));
        give(&w, &less(4));
        assert_eq!(value(&a.launch_grant("a")), less(4));
    }

    /// One request at a time: a start behind a running game's request shares its
    /// result, and a refresh behind one is a failed call.
    #[test]
    fn a_start_behind_a_refresh_asks_only_once() {
        let w = World::new();
        let account = Arc::new(w.account("a"));
        let good = grant(&device(0));
        give(&w, &good);
        let (entered, release) = w.hold(PATH);
        let spawn = |launch: bool| {
            let a = Arc::clone(&account);
            std::thread::spawn(move || {
                if launch {
                    Ok(a.launch_grant("a"))
                } else {
                    a.fresh_grant("a")
                }
            })
        };
        let refresh = spawn(false);
        entered.recv_timeout(Duration::from_secs(30)).unwrap();
        let e = account.fresh_grant("a").unwrap_err();
        assert_eq!(e.code, ErrorCode::AccountUnavailable);
        let start = spawn(true);
        std::thread::sleep(Duration::from_millis(200));
        assert!(!start.is_finished());
        release.send(()).unwrap();
        for got in [refresh, start] {
            assert_eq!(value(&got.join().unwrap().unwrap()), good);
        }
        assert_eq!(w.mock.hits(PATH).len(), 1);
    }
}

//! Account whispers for one League game (#405): the launcher end of the game's
//! chat pipe (`PD2R_CHAT_PIPE`) and the worker behind it. Version 2 of the pipe
//! adds global chat, announcements and countdowns (#430), in queues of their own
//! and through the same sync; version 1 never sees them.
//!
//! The pipe only reads and writes a small local queue, so a slow service never
//! holds up the game. One worker thread does all network work as the account
//! that started the game ([`Account::send_as`]). A sign-out or switch clears the
//! queue, is told to the game once and stops the pipe. The game never gets a
//! token or an account id. Contract: docs/specs/project-account.md.

use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{json, Value};

use super::companion::pipe;
use super::notices::{span, Active, Notices};
use super::{revoke, Account, Limit, Method, Reply};
use crate::alpha::sync::wire::Mode;
use crate::alpha::LEAGUE;
use crate::contract::{ErrorCode, LauncherError};

pub const MAX_REQUEST: usize = 4 * 1024;
pub const MAX_REPLY: usize = 16 * 1024;
/// Lines waiting for the game, and sends waiting for the service.
const MAX_LINES: usize = 64;
const MAX_SENDS: usize = 8;
/// Global messages waiting for the game; the oldest goes first.
const MAX_GLOBAL: usize = 32;
/// With no stored cursor: at most this many messages, no older than this.
const FIRST_LINES: usize = 10;
const FIRST_AGE: u64 = 24 * 60 * 60;
const TEXT_BYTES: usize = 2000;
/// The least time between syncs; the service can ask for longer.
const SYNC_EVERY: u64 = 3;
/// The wait after a first sync that failed.
const SYNC_RETRY: u64 = 10;
const MAX_WAIT: u64 = 60 * 60;
const MAX_BACKOFF: u64 = 120;
/// A send the service does not answer is retried for this long.
const RETRY_FOR: Duration = Duration::from_secs(30);
const TICK: Duration = Duration::from_millis(250);

const SIGNED_OUT: &str = r#"{"error":"signed_out"}"#;
const BUSY: &str = r#"{"error":"busy"}"#;
const OK: &str = r#"{"ok":true}"#;

/// `[A-Za-z][A-Za-z0-9_-]{2,15}`: a PD2R username, one per account.
fn username(s: &str) -> bool {
    (3..=16).contains(&s.len())
        && s.as_bytes()[0].is_ascii_alphabetic()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// `[A-Za-z0-9_-]{16,64}`: the game's id for one send, reused on every retry.
fn request_id(s: &str) -> bool {
    (16..=64).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

#[derive(Debug, PartialEq, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Request {
    /// Every line up to `ack` is on screen; answer the next ones. Version 2
    /// names the character's mode, version 1 has none.
    Poll {
        version: u64,
        ack: u64,
        #[serde(default, deserialize_with = "present")]
        mode: Option<Mode>,
    },
    Send {
        version: u64,
        id: String,
        to: String,
        text: String,
    },
    Global {
        version: u64,
        id: String,
        mode: Mode,
        text: String,
    },
    SetGlobal {
        version: u64,
        on: bool,
    },
    Block {
        version: u64,
        name: String,
        blocked: bool,
    },
    Countdown {
        version: u64,
    },
}

/// A member that may be left out but not `null`.
fn present<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Mode>, D::Error> {
    Mode::deserialize(d).map(Some)
}

fn request(body: &[u8]) -> Option<Request> {
    // Serde would also read the members from an array.
    let object = body.trim_ascii_start().starts_with(b"{");
    let r: Request = (object && body.len() <= MAX_REQUEST)
        .then(|| serde_json::from_slice(body).ok())
        .flatten()?;
    let ok = match &r {
        Request::Poll { version, mode, .. } => *version == if mode.is_some() { 2 } else { 1 },
        Request::Send {
            version,
            id,
            to,
            text,
        } => {
            (1..=2).contains(version)
                && request_id(id)
                && username(to)
                && (1..=TEXT_BYTES).contains(&text.len())
        }
        // The service judges the length: its refusal tells the player why.
        Request::Global {
            version, id, text, ..
        } => *version == 2 && request_id(id) && (1..=TEXT_BYTES).contains(&text.len()),
        Request::Block { version, name, .. } => *version == 2 && username(name),
        Request::SetGlobal { version, .. } | Request::Countdown { version } => *version == 2,
    };
    ok.then_some(r)
}

/// One line for the game: `from` and `to` carry the other player's name.
struct Line {
    seq: u64,
    /// The service's id of a received message.
    id: Option<u64>,
    /// Id and end of the announcement it shows.
    announcement: Option<(u64, u64)>,
    body: Value,
}

/// A request of pipe version 2 for the service.
#[derive(Clone)]
enum Ask {
    Global {
        id: String,
        mode: Mode,
        text: String,
    },
    SetGlobal(bool),
    Block {
        name: String,
        blocked: bool,
    },
}

struct Outgoing {
    id: String,
    to: String,
    text: String,
    until: Instant,
}

#[derive(Default)]
struct Queue {
    seq: u64,
    lines: VecDeque<Line>,
    sends: VecDeque<Outgoing>,
    /// Version 2 only: notices, answers to its requests and the global messages
    /// already handed over, numbered with `lines`.
    news: VecDeque<Line>,
    /// Global messages the game has not been given yet, so without a number.
    global: VecDeque<Value>,
    /// Requests for the service, and until when each is tried.
    asks: VecDeque<(Ask, Instant)>,
    /// The mode the last version 2 poll named.
    mode: Option<Mode>,
    notices: Notices,
    /// Announcements on screen that are not stored yet: id and end.
    shown: Vec<(u64, u64)>,
    /// Ids of the last sends taken, so a repeated request is not sent twice.
    taken: VecDeque<String>,
    /// The signed-in account is no longer this game's.
    ended: bool,
    /// The game was answered [`SIGNED_OUT`].
    told: bool,
    wake: bool,
}

impl Queue {
    fn push(&mut self, id: Option<u64>, kind: &str, name: Option<&str>, text: &str) {
        self.seq += 1;
        let mut body = json!({ "seq": self.seq, "kind": kind, "text": text });
        if let Some(n) = name {
            body["name"] = json!(n);
        }
        self.lines.push_back(Line {
            seq: self.seq,
            id,
            announcement: None,
            body,
        });
    }

    fn push_news(&mut self, announcement: Option<(u64, u64)>, mut body: Value) {
        self.seq += 1;
        body["seq"] = json!(self.seq);
        self.news.push_back(Line {
            seq: self.seq,
            id: None,
            announcement,
            body,
        });
    }

    fn note(&mut self, text: &str) {
        self.push_news(None, json!({ "kind": "note", "text": text }));
    }

    fn push_global(&mut self, m: GlobalMessage) {
        if !username(&m.name) || !(1..=TEXT_BYTES).contains(&m.text.len()) {
            return;
        }
        let mut body = json!({ "kind": "global", "name": m.name, "mode": m.mode, "text": m.text });
        for (key, id) in [("title", m.title), ("badge", m.badge)] {
            if let Some(id) = id.filter(|id| id.len() <= 64) {
                body[key] = json!(id);
            }
        }
        if self.global.len() >= MAX_GLOBAL {
            self.global.pop_front();
        }
        self.global.push_back(body);
    }

    /// A version 2 poll: what is on screen goes, what is due by now comes.
    fn turn(&mut self, ack: u64, mode: Mode, now: Instant) {
        while self.news.front().is_some_and(|l| l.seq <= ack) {
            let shown = self.news.pop_front().and_then(|l| l.announcement);
            self.shown.extend(shown);
        }
        self.mode = Some(mode);
        // A game that does not read gets no more; its notices wait.
        if self.news.len() < MAX_LINES {
            for n in self.notices.due(mode, now) {
                self.push_news(n.announcement, n.body);
            }
        }
    }

    fn take_id(&mut self, id: String) {
        if self.taken.len() >= 8 * MAX_SENDS {
            self.taken.pop_front();
        }
        self.taken.push_back(id);
    }

    fn end(&mut self) {
        *self = Self {
            ended: true,
            told: self.told,
            seq: self.seq,
            wake: self.wake,
            ..Self::default()
        };
    }
}

struct Shared {
    account: Arc<Account>,
    account_id: String,
    /// [`Account::ended_sessions`] at the start: any later end ends this too.
    signed_in_at: u64,
    queue: Mutex<Queue>,
    wake: Condvar,
    stop: Arc<AtomicBool>,
}

impl Shared {
    fn queue(&self) -> MutexGuard<'_, Queue> {
        self.queue.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Never waits for the network: only the count of ended sessions.
    fn signed_out(&self) -> bool {
        self.account.ended_sessions() != self.signed_in_at
    }

    /// The pipe's answer: local memory only.
    fn answer(&self, body: &[u8]) -> String {
        let Some(req) = request(body) else {
            return r#"{"error":"bad_request"}"#.to_owned();
        };
        let mut q = self.queue();
        if q.ended || self.signed_out() {
            q.end();
            q.told = true;
            return SIGNED_OUT.to_owned();
        }
        match req {
            Request::Poll { ack, mode, .. } => {
                while q.lines.front().is_some_and(|l| l.seq <= ack) {
                    q.lines.pop_front();
                }
                let mut out = r#"{"lines":["#.to_owned();
                let mut add = |body: &Value| {
                    let line = body.to_string();
                    if out.len() + line.len() + 3 > MAX_REPLY {
                        return false;
                    }
                    if !out.ends_with('[') {
                        out.push(',');
                    }
                    out.push_str(&line);
                    true
                };
                if let Some(mode) = mode {
                    q.turn(ack, mode, Instant::now());
                }
                let mut lines: Vec<_> = q.lines.iter().collect();
                if mode.is_some() {
                    lines.extend(&q.news);
                    lines.sort_by_key(|l| l.seq);
                }
                let mut room = lines.iter().all(|l| add(&l.body));
                // Global chat gets what is left of the reply and only then its
                // numbers, so it never stands before a waiting whisper.
                while room && mode.is_some() {
                    let Some(mut body) = q.global.front().cloned() else {
                        break;
                    };
                    body["seq"] = json!(q.seq + 1);
                    room = add(&body);
                    if room {
                        q.global.pop_front();
                        q.push_news(None, body);
                    }
                }
                out + "]}"
            }
            Request::Send { id, to, text, .. } => {
                if !q.taken.contains(&id) {
                    if q.sends.len() >= MAX_SENDS {
                        return BUSY.to_owned();
                    }
                    q.take_id(id.clone());
                    q.sends.push_back(Outgoing {
                        id,
                        to,
                        text,
                        until: Instant::now() + RETRY_FOR,
                    });
                    q.wake = true;
                    self.wake.notify_all();
                }
                OK.to_owned()
            }
            Request::Global { id, mode, text, .. } => self.ask(q, Ask::Global { id, mode, text }),
            Request::SetGlobal { on, .. } => self.ask(q, Ask::SetGlobal(on)),
            Request::Block { name, blocked, .. } => self.ask(q, Ask::Block { name, blocked }),
            Request::Countdown { .. } => {
                if q.news.len() >= MAX_LINES {
                    return BUSY.to_owned();
                }
                let running = q.mode.and_then(|m| q.notices.list(m, Instant::now()));
                match running.as_deref() {
                    None => {
                        q.note("Countdowns are not available right now. Try again in a moment.")
                    }
                    Some([]) => q.note("No countdown is running."),
                    Some(all) => all.iter().for_each(|line| q.note(line)),
                }
                OK.to_owned()
            }
        }
    }

    fn ask(&self, mut q: MutexGuard<'_, Queue>, ask: Ask) -> String {
        if matches!(&ask, Ask::Global { id, .. } if q.taken.contains(id)) {
            return OK.to_owned();
        }
        if q.asks.len() >= MAX_SENDS {
            return BUSY.to_owned();
        }
        if let Ask::Global { id, .. } = &ask {
            q.take_id(id.clone());
        }
        q.asks.push_back((ask, Instant::now() + RETRY_FOR));
        q.wake = true;
        self.wake.notify_all();
        OK.to_owned()
    }
}

#[derive(Deserialize)]
struct Message {
    id: u64,
    with: String,
    from_me: bool,
    text: String,
    sent: u64,
}

#[derive(Deserialize)]
struct Synced {
    store: String,
    last: u64,
    messages: Vec<Message>,
    more: bool,
    next_in: u64,
    /// [`GlobalChat`] and [`Active`]. Read apart, so whispers never depend on it.
    global: Option<Value>,
}

#[derive(Deserialize)]
struct GlobalMessage {
    #[serde(default)]
    id: u64,
    name: String,
    mode: Mode,
    title: Option<String>,
    badge: Option<String>,
    text: String,
}

#[derive(Deserialize)]
struct GlobalChat {
    epoch: String,
    last: u64,
    messages: Vec<GlobalMessage>,
}

/// The newest message shown in game, and the message store its id belongs to.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Cursor {
    store: String,
    last: u64,
}

/// Held while the cursor or announcement file is read and written: the last
/// launch's worker can still be finishing when the next one starts.
static CURSORS: Mutex<()> = Mutex::new(());

/// One value per account.
fn stored<T: DeserializeOwned>(file: &Path) -> BTreeMap<String, T> {
    std::fs::read(file)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

fn cursors(file: &Path) -> BTreeMap<String, Cursor> {
    stored(file)
}

/// The announcements each account was shown: id and end.
fn announcements(file: &Path) -> BTreeMap<String, BTreeMap<u64, u64>> {
    stored(file)
}

fn error_code(body: &[u8]) -> String {
    #[derive(Deserialize)]
    struct Refused {
        error: String,
    }
    serde_json::from_slice::<Refused>(body).map_or_else(|_| String::new(), |r| r.error)
}

/// When to try again after a limit.
fn when(retry_after: Option<u64>) -> String {
    match retry_after {
        None => "later".to_owned(),
        Some(s @ 0..120) => format!("in {} seconds", s.max(1)),
        Some(s @ 120..7200) => format!("in {} minutes", s.div_ceil(60)),
        Some(s) => format!("in {} hours", s.div_ceil(3600)),
    }
}

/// Why a version 2 request came to nothing, for the player.
fn declined(ask: &Ask, code: &str, retry_after: Option<u64>) -> String {
    match (code, ask) {
        ("username_required", _) => {
            "Choose a PD2R username on the website before you use global chat.".into()
        }
        ("unknown_recipient", Ask::Block { name, .. }) => refusal(code, name, None),
        ("not_enrolled", _) => refusal(code, "", None),
        ("suspended", _) => "Your account is suspended from chat.".into(),
        ("muted", _) => match retry_after {
            Some(s) => format!(
                "You are muted in global chat for another {}.",
                span(s.max(1))
            ),
            None => "You are muted in global chat.".into(),
        },
        ("unauthenticated", _) => "Sign in to the launcher again to use chat.".into(),
        ("season_ended", _) => "This League season has ended. Chat is off.".into(),
        ("invalid_text" | "too_large", _) => {
            "That message cannot be sent. Use plain text, up to 255 characters.".into()
        }
        ("rate_limited", _) => {
            format!("Too many chat requests. Try again {}.", when(retry_after))
        }
        (_, Ask::Global { .. }) => {
            "Global chat is not available right now. Your message was not sent.".into()
        }
        (_, Ask::SetGlobal(_)) => {
            "Global chat is not available right now. Nothing was changed.".into()
        }
        (_, Ask::Block { name, blocked }) => {
            let un = if *blocked { "" } else { "un" };
            format!("{name} was not {un}blocked.")
        }
    }
}

/// Why a whisper to `to` was not sent, for the player.
fn refusal(code: &str, to: &str, retry_after: Option<u64>) -> String {
    match code {
        "username_required" => "Choose a PD2R username on the website before you whisper.".into(),
        "unknown_recipient" => format!(
            "No player has the PD2R username {to}. Character and Discord names don't work here."
        ),
        "not_enrolled" => {
            "Your account is not in this League season yet. Save and exit once, then try again."
                .into()
        }
        "suspended" => "Your account is suspended from whispers.".into(),
        "unauthenticated" => "Sign in to the launcher again to whisper.".into(),
        "season_ended" => "This League season has ended. Whispers are off.".into(),
        "invalid_text" | "too_large" => {
            "That whisper cannot be sent. Use plain text, up to 500 characters.".into()
        }
        "rate_limited" => {
            let when = when(retry_after);
            format!("You have sent too many whispers. Not sent to {to}. Try again {when}.")
        }
        _ => format!("Your whisper to {to} was not sent."),
    }
}

/// Up to a second, so many launchers never sync in step.
fn jitter() -> Duration {
    let mut b = [0u8; 1];
    let _ = getrandom::fill(&mut b);
    Duration::from_millis(u64::from(b[0]) * 4)
}

/// Seconds to wait after `fails` failures in a row (429, 503, no answer).
fn backoff(fails: u32, first: u64, retry_after: Option<u64>) -> u64 {
    (first << fails.min(6))
        .min(MAX_BACKOFF)
        .max(retry_after.unwrap_or(0))
        .min(MAX_WAIT)
}

/// What one try of a queued request came to.
enum Tried {
    /// Signed out: the queue is gone.
    Ended,
    Again(Duration),
    Done(Vec<u8>),
    /// The service's code and `Retry-After`.
    Refused(String, Option<u64>),
    /// Never answered; it may still have arrived.
    Unanswered,
}

struct Worker {
    shared: Arc<Shared>,
    in_game: Box<dyn Fn() -> bool + Send>,
    file: PathBuf,
    /// The newest message taken from the service, shown or not.
    cursor: Option<Cursor>,
    /// What `file` holds for this account.
    saved: Option<Cursor>,
    sync_fails: u32,
    send_fails: u32,
    ask_fails: u32,
    /// The run of the global channel and the newest message taken from it.
    channel: Option<(String, u64)>,
    /// The service refused a sync with global chat: whispers only from here on.
    whispers_only: bool,
}

/// Beside the cursor file, whose format stays as it is.
fn notices_file(cursors: &Path) -> PathBuf {
    cursors.with_file_name("notices.json")
}

impl Worker {
    fn new(shared: Arc<Shared>, in_game: Box<dyn Fn() -> bool + Send>, file: PathBuf) -> Self {
        let saved = cursors(&file).remove(&shared.account_id);
        let shown = announcements(&notices_file(&file)).remove(&shared.account_id);
        shared.queue().notices.shown = shown.unwrap_or_default();
        Self {
            shared,
            in_game,
            file,
            cursor: saved.clone(),
            saved,
            sync_fails: 0,
            send_fails: 0,
            ask_fails: 0,
            channel: None,
            whispers_only: false,
        }
    }

    fn post(&self, path: &str, body: &Value) -> Result<Reply, LauncherError> {
        let s = &self.shared;
        s.account
            .send_as(&s.account_id, Method::Post, path, Some(body), Limit::Chat)
    }

    /// One heartbeat and its new messages; returns when the next is due. Global
    /// chat is part of it once the game asked with version 2.
    fn sync(&mut self) -> Duration {
        loop {
            let c = self.cursor.as_ref();
            let mut body = json!({ "store": c.map(|c| &c.store), "after": c.map(|c| c.last), "in_game": true });
            let mode = self.shared.queue().mode.filter(|_| !self.whispers_only);
            if let Some(mode) = mode {
                let c = self.channel.as_ref();
                body["global"] =
                    json!({ "mode": mode, "epoch": c.map(|c| &c.0), "after": c.map(|c| c.1) });
            }
            let sent = Instant::now();
            let reply = self.post(&LEAGUE.route("market/sync"), &body);
            let got = Instant::now();
            let (synced, retry_after) = match reply {
                Err(e) if e.code == ErrorCode::NotSignedIn => {
                    self.shared.queue().end();
                    return Duration::ZERO;
                }
                Ok(r) if r.status == 200 => (serde_json::from_slice::<Synced>(&r.body).ok(), None),
                Ok(r) if mode.is_some() && error_code(&r.body) == "invalid_request" => {
                    self.whispers_only = true;
                    continue;
                }
                Ok(r) => (None, r.retry_after),
                Err(_) => (None, None),
            };
            let Some(mut s) = synced else {
                let wait = backoff(self.sync_fails, SYNC_RETRY, retry_after);
                self.sync_fails += 1;
                return Duration::from_secs(wait) + jitter();
            };
            self.sync_fails = 0;
            let (more, next_in) = (s.more, s.next_in);
            let global = s.global.take();
            let all = self.take(s, revoke::now());
            if let (Some(mode), Some(global)) = (mode, global) {
                self.hear(mode, &global, sent, got);
            }
            if !all || !more || self.shared.stop.load(Ordering::SeqCst) {
                return Duration::from_secs(next_in.clamp(SYNC_EVERY, MAX_WAIT)) + jitter();
            }
        }
    }

    /// Takes the global part of a sync for `mode`, sent and answered at these times.
    fn hear(&mut self, mode: Mode, global: &Value, sent: Instant, got: Instant) {
        let shared = Arc::clone(&self.shared);
        let mut q = shared.queue();
        if q.ended || shared.signed_out() {
            q.end();
            return;
        }
        if let Ok(active) = Active::deserialize(global) {
            q.notices.update(mode, active, sent, got);
        }
        let Ok(chat) = GlobalChat::deserialize(global) else {
            return;
        };
        let known = self.channel.take().filter(|c| c.0 == chat.epoch);
        let mut last = chat.last;
        // Another run of the channel: what was missed stays missed.
        if let Some((_, after)) = known {
            last = last.max(after);
            for m in chat.messages.into_iter().filter(|m| m.id > after) {
                q.push_global(m);
            }
        }
        self.channel = Some((chat.epoch, last));
    }

    /// Queues the received messages of one page; `false` when the page did not
    /// move the cursor or some of it must wait for the game to catch up.
    fn take(&mut self, s: Synced, now: u64) -> bool {
        let shared = Arc::clone(&self.shared);
        let mut q = shared.queue();
        if q.ended || shared.signed_out() {
            q.end();
            return false;
        }
        let known = self.cursor.take().filter(|c| c.store == s.store);
        let before = known.as_ref().map(|c| c.last);
        let mut received: Vec<Message> = s
            .messages
            .into_iter()
            .filter(|m| !m.from_me && before.is_none_or(|b| m.id > b))
            .filter(|m| username(&m.with) && (1..=TEXT_BYTES).contains(&m.text.len()))
            .collect();
        received.sort_by_key(|m| m.id);
        if known.is_none() {
            // No cursor, or the store was replaced: the newest page, cut short.
            q.lines.retain(|l| l.id.is_none());
            received.retain(|m| m.sent.saturating_add(FIRST_AGE) >= now);
            received.drain(..received.len().saturating_sub(FIRST_LINES));
        }
        let mut last = s.last.max(before.unwrap_or(0));
        let mut all = before != Some(last);
        for m in received {
            if q.lines.len() >= MAX_LINES {
                // Left at the service: the next sync asks for it again.
                last = m.id - 1;
                all = false;
                break;
            }
            q.push(Some(m.id), "from", Some(&m.with), &m.text);
        }
        self.cursor = Some(Cursor {
            store: s.store,
            last,
        });
        all
    }

    /// Stores the newest message the game has shown, or passed over.
    fn save(&mut self) {
        let mut shown = {
            let q = self.shared.queue();
            let Some(c) = self.cursor.as_ref().filter(|_| !q.ended) else {
                return;
            };
            let waiting = q.lines.iter().find_map(|l| l.id);
            Cursor {
                store: c.store.clone(),
                last: waiting.map_or(c.last, |id| id - 1),
            }
        };
        // `saved` can be ahead only after a merge with another launch's cursor.
        let done = |s: &Cursor| s.store == shown.store && s.last >= shown.last;
        if self.saved.as_ref().is_some_and(done) {
            return;
        }
        let _file = CURSORS.lock().unwrap_or_else(|e| e.into_inner());
        let mut all = cursors(&self.file);
        // A later launch may have stored more meanwhile: never move it back, nor
        // return to a message store it has already left.
        if let Some(c) = all.get(&self.shared.account_id) {
            let ours = self.saved.as_ref().is_some_and(|s| s.store == c.store);
            if c.store == shown.store {
                shown.last = shown.last.max(c.last);
            } else if !ours {
                return;
            }
        }
        all.insert(self.shared.account_id.clone(), shown.clone());
        let bytes = serde_json::to_vec(&all).expect("serializable");
        // A failed write is tried again on the next tick; at worst lines repeat.
        if crate::state::write_atomic(&self.file, &bytes).is_ok() {
            self.saved = Some(shown);
        }
    }

    /// Stores the announcements the game has shown.
    fn save_shown(&self) {
        let (new, now) = {
            let q = self.shared.queue();
            (q.shown.clone(), q.notices.time(Instant::now()))
        };
        let (false, Some(now)) = (new.is_empty(), now) else {
            return;
        };
        let _file = CURSORS.lock().unwrap_or_else(|e| e.into_inner());
        let file = notices_file(&self.file);
        let mut all = announcements(&file);
        let ours = all.entry(self.shared.account_id.clone()).or_default();
        ours.extend(new.iter().copied());
        for ids in all.values_mut() {
            ids.retain(|_, until| *until > now / 1000);
        }
        let bytes = serde_json::to_vec(&all).expect("serializable");
        // A failed write is tried again on the next tick.
        if crate::state::write_atomic(&file, &bytes).is_ok() {
            self.shared.queue().shown.retain(|s| !new.contains(s));
        }
    }

    /// Tries one queued request once, after `fails` tries without an answer. Every
    /// try is the same request, so the service can never take it twice.
    fn attempt(&self, path: &str, body: &Value, until: Instant, fails: u32) -> Tried {
        match self.post(&LEAGUE.route(path), body) {
            Err(e) if e.code == ErrorCode::NotSignedIn => {
                self.shared.queue().end();
                Tried::Ended
            }
            Ok(r) if r.status == 200 => Tried::Done(r.body),
            // A first 429 is final. After an unanswered try the message may already
            // be stored, so a 429 then says nothing about it: try again.
            Ok(r) if r.status < 500 && !(r.status == 429 && fails > 0) => {
                Tried::Refused(error_code(&r.body), r.retry_after)
            }
            unanswered => {
                let after = unanswered.ok().and_then(|r| r.retry_after);
                let wait = Duration::from_secs(backoff(fails, 2, after));
                if Instant::now() + wait < until {
                    Tried::Again(wait)
                } else {
                    Tried::Unanswered
                }
            }
        }
    }

    /// The oldest version 2 request, as [`Self::send`] does a whisper.
    fn ask(&mut self) -> Duration {
        let (ask, until) = {
            let q = self.shared.queue();
            match q.asks.front() {
                Some(a) if q.news.len() < MAX_LINES => a.clone(),
                _ => return Duration::ZERO,
            }
        };
        let (path, body) = match &ask {
            Ask::Global { id, mode, text } => (
                "market/global",
                json!({ "op": "send", "request_id": id, "mode": mode, "text": text }),
            ),
            Ask::SetGlobal(on) => ("market/global", json!({ "op": "set", "on": on })),
            Ask::Block { name, blocked } => (
                "market/block",
                json!({ "username": name, "blocked": blocked }),
            ),
        };
        let answer = match self.attempt(path, &body, until, self.ask_fails) {
            Tried::Ended => return Duration::ZERO,
            Tried::Again(wait) => {
                self.ask_fails += 1;
                return wait;
            }
            Tried::Done(body) => Ok(body),
            Tried::Refused(code, after) => Err(declined(&ask, &code, after)),
            Tried::Unanswered => Err(match &ask {
                Ask::Global { .. } => {
                    "Global chat is not available right now. Your message may not have arrived."
                        .into()
                }
                _ => "The League service did not answer. Try again in a moment.".into(),
            }),
        };
        self.ask_fails = 0;
        let mut q = self.shared.queue();
        if q.asks.pop_front().is_none() {
            return Duration::ZERO;
        }
        match (answer, ask) {
            (Err(note), _) => q.note(&note),
            (Ok(body), Ask::Global { .. }) => {
                #[derive(Deserialize)]
                struct Sent {
                    message: GlobalMessage,
                }
                // The player's own line comes from here: a sync never has it.
                match serde_json::from_slice::<Sent>(&body) {
                    Ok(s) => q.push_global(s.message),
                    Err(_) => q.note("Your message was sent."),
                }
            }
            (Ok(_), Ask::SetGlobal(true)) => q.note("Global chat is on."),
            (Ok(_), Ask::SetGlobal(false)) => {
                q.note("Global chat is off. Type /global on to turn it on again.");
            }
            (
                Ok(_),
                Ask::Block {
                    name,
                    blocked: true,
                },
            ) => {
                let theirs = |m: &Value| m["name"].as_str().unwrap().eq_ignore_ascii_case(&name);
                q.global.retain(|m| !theirs(m));
                q.note(&format!(
                    "You blocked {name}. You no longer see their messages."
                ));
            }
            (Ok(_), Ask::Block { name, .. }) => q.note(&format!("You unblocked {name}.")),
        }
        Duration::ZERO
    }

    /// Sends the oldest queued whisper once; returns how long to wait before the
    /// next try. A retry carries the same id, so it can never arrive twice.
    fn send(&mut self) -> Duration {
        let (body, to, until) = {
            let q = self.shared.queue();
            match q.sends.front() {
                // Its answer is a line too: it waits until the game has room for it.
                Some(o) if q.lines.len() < MAX_LINES => (
                    json!({ "request_id": o.id, "to": o.to, "text": o.text }),
                    o.to.clone(),
                    o.until,
                ),
                _ => return Duration::ZERO,
            }
        };
        let text = body["text"].as_str().unwrap_or_default();
        let line = match self.attempt("market/send", &body, until, self.send_fails) {
            Tried::Ended => return Duration::ZERO,
            Tried::Again(wait) => {
                self.send_fails += 1;
                return wait;
            }
            Tried::Done(reply) => {
                #[derive(Deserialize)]
                struct Sent {
                    message: Message,
                }
                // The name as its owner writes it.
                let name = serde_json::from_slice::<Sent>(&reply)
                    .map(|s| s.message.with)
                    .ok()
                    .filter(|n| username(n));
                Ok(name.unwrap_or(to))
            }
            Tried::Refused(code, after) => Err(refusal(&code, &to, after)),
            Tried::Unanswered => Err(format!(
                "Whispers are not available right now. Your whisper to {to} may not have arrived."
            )),
        };
        self.send_fails = 0;
        let mut q = self.shared.queue();
        if q.sends.pop_front().is_some() {
            match line {
                Ok(name) => q.push(None, "to", Some(&name), text),
                Err(note) => q.push(None, "note", None, &note),
            }
        }
        Duration::ZERO
    }

    fn run(mut self) {
        let mut next_sync = Instant::now();
        let (mut next_send, mut next_ask) = (next_sync, next_sync);
        loop {
            {
                let (mut q, _) = self
                    .shared
                    .wake
                    .wait_timeout_while(self.shared.queue(), TICK, |q| !q.wake)
                    .unwrap_or_else(|e| e.into_inner());
                q.wake = false;
                if self.shared.signed_out() {
                    q.end();
                }
                if q.ended {
                    break;
                }
            }
            self.save();
            self.save_shown();
            if self.shared.stop.load(Ordering::SeqCst) {
                return;
            }
            if Instant::now() >= next_send && !self.shared.queue().sends.is_empty() {
                next_send = Instant::now() + self.send();
            }
            if Instant::now() >= next_ask && !self.shared.queue().asks.is_empty() {
                next_ask = Instant::now() + self.ask();
            }
            if Instant::now() >= next_sync {
                next_sync = Instant::now()
                    + if (self.in_game)() {
                        self.sync()
                    } else {
                        Duration::from_secs(1)
                    };
            }
        }
        // Signed out: tell the game once, let it read that, then close the pipe.
        while !self.shared.stop.load(Ordering::SeqCst) && !self.shared.queue().told {
            std::thread::sleep(TICK);
        }
        std::thread::sleep(Duration::from_secs(1));
        self.shared.stop.store(true, Ordering::SeqCst);
    }
}

/// A running whisper pipe: it lives until this is dropped or the account signs out.
pub struct Whispers {
    name: String,
    shared: Arc<Shared>,
    pipe: Option<JoinHandle<()>>,
}

impl Whispers {
    /// Opens a fresh pipe for one League game of `account_id`. `in_game` tells
    /// whether that game is in a game now; only then does it sync and count as
    /// present. `file` keeps the last message shown, per account.
    pub fn start(
        account: Arc<Account>,
        account_id: &str,
        in_game: impl Fn() -> bool + Send + 'static,
        file: PathBuf,
    ) -> Result<Self, LauncherError> {
        // Counted before the check, so a sign-out in between is never missed.
        let signed_in_at = account.ended_sessions();
        account.while_signed_in_as(account_id, || Ok(()))?;
        let name = format!("pd2r-chat-{}", crate::alpha::sync::random_hex()?);
        let shared = Arc::new(Shared {
            account,
            account_id: account_id.to_owned(),
            signed_in_at,
            queue: Mutex::default(),
            wake: Condvar::new(),
            stop: Arc::default(),
        });
        let s = Arc::clone(&shared);
        let limits = (MAX_REQUEST, MAX_REPLY);
        let pipe = pipe::serve(&name, limits, Arc::clone(&shared.stop), move |body| {
            s.answer(&body)
        })
        .map_err(|e| LauncherError::new(ErrorCode::Internal, format!("whisper pipe: {e}")))?;
        let worker = Worker::new(Arc::clone(&shared), Box::new(in_game), file);
        std::thread::spawn(move || worker.run());
        Ok(Self {
            name,
            shared,
            pipe: Some(pipe),
        })
    }

    /// The pipe's name, without the `\\.\pipe\` prefix.
    pub fn name(&self) -> &str {
        &self.name
    }
}

impl Drop for Whispers {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.pipe.take() {
            let _ = t.join();
        }
        // Not joined: a request in flight must not hold up the exit upload. The
        // worker saves the last line shown and ends after it.
        self.shared.queue().wake = true;
        self.shared.wake.notify_all();
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::account::tests::{samples, Answer, SAMPLE_TIME};
    use crate::alpha::sync::tests::World;

    const STORE: &str = "0123456789abcdef0123456789abcdef";
    const NOW: u64 = 1_798_000_500;
    const ID: &str = "AAAAAAAAAAAAAAAA";
    const SYNC: &str = "/v1/projects/pd2r/market/sync";
    const SEND: &str = "/v1/projects/pd2r/market/send";
    /// The service contract's own examples for the launcher routes.
    const SYNCED: &str = r#"{"store":"0123456789abcdef0123456789abcdef","last":8,"messages":[{"id":8,"with":"ExampleSeller","from_me":false,"text":"Sure, join my game.","sent":1798000408,"listing":null}],"more":false,"next_in":5}"#;
    const SENT: &str = r#"{"store":"0123456789abcdef0123456789abcdef","message":{"id":9,"with":"ExampleSeller","from_me":true,"text":"On my way.","sent":1798000409,"listing":null}}"#;

    struct Rig {
        w: World,
        account: Arc<Account>,
        worker: Worker,
    }

    fn rig() -> Rig {
        let w = World::new();
        let account = Arc::new(w.account("a"));
        let worker = worker(&w, &account);
        Rig { w, account, worker }
    }

    fn worker(w: &World, account: &Arc<Account>) -> Worker {
        let shared = Arc::new(Shared {
            account: Arc::clone(account),
            account_id: "a".into(),
            signed_in_at: account.ended_sessions(),
            queue: Mutex::default(),
            wake: Condvar::new(),
            stop: Arc::default(),
        });
        Worker::new(
            shared,
            Box::new(|| true),
            w.dir_path().join("whispers.json"),
        )
    }

    fn message(id: u64, text: &str) -> Message {
        Message {
            id,
            with: "Bob".into(),
            from_me: false,
            text: text.into(),
            sent: NOW - 1,
        }
    }

    fn page(store: &str, messages: Vec<Message>) -> Synced {
        Synced {
            store: store.into(),
            last: messages.iter().map(|m| m.id).max().unwrap_or(0),
            messages,
            more: false,
            next_in: 5,
            global: None,
        }
    }

    impl Rig {
        fn force(&self, path: &str, status: u16, body: &str) {
            self.w
                .force(&format!("POST {path}"), Answer::new(status, body));
        }
        fn ask(&self, body: Value) -> Value {
            serde_json::from_str(&self.worker.shared.answer(body.to_string().as_bytes())).unwrap()
        }
        fn poll(&self, ack: u64) -> Vec<Value> {
            let got = self.ask(json!({"op": "poll", "version": 1, "ack": ack}));
            got["lines"].as_array().expect("lines").clone()
        }
        fn whisper(&self, id: &str, text: &str) -> Value {
            self.ask(
                json!({"op": "send", "version": 1, "id": id, "to": "exampleseller", "text": text}),
            )
        }
        fn note(&self) -> String {
            let l = self.poll(0).pop().unwrap();
            assert_eq!(l["kind"], "note");
            l["text"].as_str().unwrap().to_owned()
        }
    }

    #[test]
    fn only_the_exact_requests_are_read() {
        let send = |to: &str, text: &str| {
            json!({"op": "send", "version": 1, "id": ID, "to": to, "text": text}).to_string()
        };
        assert_eq!(
            request(br#"{"op":"poll","version":1,"ack":0}"#),
            Some(Request::Poll {
                version: 1,
                ack: 0,
                mode: None
            })
        );
        // Ordinary JSON escapes are read: quotes and backslashes are text.
        let Some(Request::Send { text, .. }) = request(send("Bob", r#"a "b" \ é"#).as_bytes())
        else {
            panic!("a send")
        };
        assert_eq!(text, r#"a "b" \ é"#);
        assert!(request(send("Bob", &"x".repeat(TEXT_BYTES)).as_bytes()).is_some());
        for bad in [
            r#"{"op":"poll","version":2,"ack":0}"#.to_owned(),
            r#"{"op":"poll","version":1}"#.to_owned(),
            r#"{"op":"poll","version":1,"ack":-1}"#.to_owned(),
            r#"{"op":"poll","version":1,"ack":0,"x":1}"#.to_owned(),
            r#"{"op":"poll","version":1,"ack":0,"ack":0}"#.to_owned(),
            r#"{"op":"quit","version":1}"#.to_owned(),
            r#"["poll",1,0]"#.to_owned(),
            "{".to_owned(),
            send("no", "x"),
            send("1Bob", "x"),
            send("Bob Smith", "x"),
            send("Bob", ""),
            send("Bob", &"x".repeat(TEXT_BYTES + 1)),
            send("Bob", "x").replace(ID, "short"),
            format!("{}{}", send("Bob", "x"), " ".repeat(MAX_REQUEST)),
        ] {
            assert_eq!(request(bad.as_bytes()), None, "{bad}");
        }
    }

    /// The contract's sync example reaches the game; the cursor is stored only
    /// once the game says the line is on screen.
    #[test]
    fn a_received_line_moves_the_cursor_once_shown() {
        let mut r = rig();
        r.worker.cursor = Some(Cursor {
            store: STORE.into(),
            last: 7,
        });
        r.worker.saved.clone_from(&r.worker.cursor);
        r.force(SYNC, 200, SYNCED);
        let wait = r.worker.sync();
        assert!(wait >= Duration::from_secs(5) && wait < Duration::from_millis(6100));
        let hit = &r.w.mock.hits(SYNC)[0];
        assert_eq!(
            hit.body,
            json!({"store": STORE, "after": 7, "in_game": true})
        );
        assert_eq!(hit.auth.as_deref(), Some("Bearer at-a"));
        let line = json!({"seq": 1, "kind": "from", "name": "ExampleSeller", "text": "Sure, join my game."});
        // The same line again until it is acknowledged.
        assert_eq!([r.poll(0), r.poll(0)].concat(), [line.clone(), line]);
        r.worker.save();
        assert_eq!(r.worker.saved.as_ref().unwrap().last, 7);
        assert!(r.poll(1).is_empty());
        r.worker.save();
        // The next game starts after it.
        let next = worker(&r.w, &r.account);
        assert_eq!(next.cursor.unwrap().last, 8);
    }

    #[test]
    fn without_a_cursor_only_ten_recent_lines_show() {
        let mut r = rig();
        let mut all: Vec<_> = (1..=20).map(|i| message(i, &format!("m{i}"))).collect();
        all[18].from_me = true;
        for m in &mut all[..12] {
            m.sent = NOW - FIRST_AGE - 1;
        }
        r.worker.take(page(STORE, all), NOW);
        let ids = |r: &Rig| -> Vec<String> {
            let text = |l: &Value| l["text"].as_str().unwrap().to_owned();
            r.poll(0).iter().map(text).collect()
        };
        assert_eq!(ids(&r), ["m13", "m14", "m15", "m16", "m17", "m18", "m20"]);
        // Another store: the cursor and the lines from the old one are dropped.
        let many = (1..=15).map(|i| message(i, &format!("n{i}"))).collect();
        r.worker.take(page(&"f".repeat(32), many), NOW);
        assert_eq!(ids(&r)[..2], ["n6", "n7"]);
        assert_eq!(ids(&r).len(), 10);
        assert_eq!(r.worker.cursor.as_ref().unwrap().store, "f".repeat(32));
        r.poll(99);
        r.worker.save();
        assert_eq!(cursors(&r.worker.file)["a"].last, 15);
    }

    /// A game that does not read leaves the rest at the service, in order.
    #[test]
    fn the_queue_and_each_reply_are_bounded() {
        let mut r = rig();
        r.worker.cursor = Some(Cursor {
            store: STORE.into(),
            last: 0,
        });
        let quotes = "\"".repeat(TEXT_BYTES);
        let many = |from: u64| page(STORE, (from..=100).map(|i| message(i, &quotes)).collect());
        assert!(!r.worker.take(many(1), NOW));
        let queued = MAX_LINES as u64;
        assert_eq!(r.worker.shared.queue().lines.len(), MAX_LINES);
        assert_eq!(r.worker.cursor.as_ref().unwrap().last, queued);
        let mut ack = 0;
        while ack < queued {
            let body = json!({"op": "poll", "version": 1, "ack": ack}).to_string();
            let got = r.worker.shared.answer(body.as_bytes());
            assert!(got.len() <= MAX_REPLY);
            let got: Value = serde_json::from_str(&got).unwrap();
            let lines = got["lines"].as_array().unwrap();
            assert_eq!(lines[0]["seq"], ack + 1);
            ack += lines.len() as u64;
        }
        r.poll(ack);
        assert!(r.worker.take(many(queued + 1), NOW));
        assert_eq!(r.worker.cursor.as_ref().unwrap().last, 100);

        for i in 0..MAX_SENDS {
            assert_eq!(r.whisper(&format!("{ID}{i}"), "x"), json!({"ok": true}));
        }
        assert_eq!(r.whisper("anotherRequestId", "x"), json!({"error": "busy"}));
        // The same id again is the same whisper, also with a full queue.
        assert_eq!(r.whisper(&format!("{ID}0"), "x"), json!({"ok": true}));
        assert_eq!(r.worker.shared.queue().sends.len(), MAX_SENDS);
    }

    #[test]
    fn a_send_is_retried_with_its_own_id_then_confirmed() {
        let mut r = rig();
        r.whisper(ID, r#"On "my" \ way."#);
        r.force(SEND, 503, r#"{"error":"busy"}"#);
        assert_eq!(r.worker.send(), Duration::from_secs(2));
        assert!(r.poll(0).is_empty(), "nothing is said while it is retried");
        r.force(SEND, 200, SENT);
        assert_eq!(r.worker.send(), Duration::ZERO);
        let hits = r.w.mock.hits(SEND);
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].body, hits[1].body);
        assert_eq!(
            hits[0].body,
            json!({"request_id": ID, "to": "exampleseller", "text": r#"On "my" \ way."#})
        );
        assert_eq!(
            r.poll(0),
            [json!({"seq": 1, "kind": "to", "name": "ExampleSeller", "text": r#"On "my" \ way."#})]
        );
        // Out of time: one line, and the queue moves on.
        r.whisper("BBBBBBBBBBBBBBBB", "x");
        r.worker.shared.queue().sends[0].until = Instant::now();
        r.force(SEND, 503, r#"{"error":"unavailable"}"#);
        r.worker.send();
        assert!(r
            .note()
            .starts_with("Whispers are not available right now."));
        assert!(r.worker.shared.queue().sends.is_empty());
    }

    #[test]
    fn each_refusal_is_one_plain_line() {
        let mut r = rig();
        for (i, (status, code, want)) in [
            (
                403,
                "username_required",
                "Choose a PD2R username on the website before you whisper.",
            ),
            (
                404,
                "unknown_recipient",
                "No player has the PD2R username exampleseller. Character and Discord names don't work here.",
            ),
            (
                403,
                "not_enrolled",
                "Your account is not in this League season",
            ),
            (403, "suspended", "Your account is suspended"),
            (429, "rate_limited", "You have sent too many whispers."),
            (400, "invalid_text", "That whisper cannot be sent."),
            (
                409,
                "request_conflict",
                "Your whisper to exampleseller was not sent.",
            ),
        ]
        .into_iter()
        .enumerate()
        {
            r.whisper(&format!("{ID}{i}"), "x");
            r.force(SEND, status, &json!({ "error": code }).to_string());
            assert_eq!(r.worker.send(), Duration::ZERO);
            assert!(r.note().starts_with(want), "{code}: {}", r.note());
        }
        let limited = |s| refusal("rate_limited", "Bob", s);
        assert!(limited(Some(9)).ends_with("in 9 seconds."));
        assert!(limited(Some(121)).ends_with("in 3 minutes."));
        assert!(limited(Some(7201)).ends_with("in 3 hours."));
        assert!(limited(None).ends_with("later."));
    }

    #[test]
    fn a_busy_service_slows_the_syncs() {
        let mut r = rig();
        for want in [10, 20, 40, 80, 120, 120] {
            r.force(SYNC, 503, r#"{"error":"busy"}"#);
            let got = r.worker.sync();
            assert!(got >= Duration::from_secs(want) && got < Duration::from_secs(want + 2));
        }
        assert_eq!(backoff(0, 10, Some(300)), 300);
        assert_eq!(backoff(9, 10, Some(u64::MAX)), MAX_WAIT);
        r.force(
            SYNC,
            200,
            &SYNCED.replace("\"next_in\":5", "\"next_in\":60"),
        );
        assert!(r.worker.sync() >= Duration::from_secs(60));
        r.force(SYNC, 200, SYNCED);
        assert!(r.worker.sync() < Duration::from_secs(7), "recovered");
    }

    /// Signed out or switched, also while a sync is in flight: the queue is gone,
    /// the game hears it, and nothing goes out as anyone else.
    #[test]
    fn a_sign_out_or_switch_ends_it() {
        for switch in [false, true] {
            let mut r = rig();
            r.worker.take(page(STORE, vec![message(1, "private")]), NOW);
            r.whisper(ID, "x");
            r.force(SYNC, 200, SYNCED);
            let (entered, release) = r.w.hold(SYNC);
            let account = Arc::clone(&r.account);
            let signing = std::thread::spawn(move || {
                entered.recv_timeout(Duration::from_secs(30)).unwrap();
                account.sign_out().unwrap();
                if switch {
                    account.sign_in().unwrap();
                }
                release.send(()).unwrap();
            });
            r.worker.sync();
            signing.join().unwrap();
            let poll = json!({"op": "poll", "version": 1, "ack": 0});
            assert_eq!(r.ask(poll), json!({"error": "signed_out"}));
            assert_eq!(r.whisper(ID, "x"), json!({"error": "signed_out"}));
            let q = r.worker.shared.queue();
            assert!(q.lines.is_empty() && q.sends.is_empty() && q.told);
            drop(q);
            r.worker.send();
            assert!(r.w.mock.hits(SEND).is_empty());
            let again =
                Whispers::start(Arc::clone(&r.account), "a", || true, r.worker.file.clone());
            assert!(again.is_err(), "never for an account not signed in");
        }
    }

    /// The service ended A's session: B signing in on this PC must never let A's
    /// still-running game read what is queued for A.
    #[test]
    fn a_session_the_service_ends_ends_it_too() {
        let r = rig();
        r.worker
            .shared
            .queue()
            .push(Some(1), "from", Some("Bob"), "private");
        r.w.force("POST /v1/auth/refresh", Answer::new(401, "{}"));
        // Any part of the launcher can be the one to find out.
        let e = r
            .account
            .send(Method::Get, "/v1/projects/pd2r/access", None);
        assert_eq!(e.unwrap_err().code, ErrorCode::NotSignedIn);
        r.account.sign_in().unwrap();
        let poll = json!({"op": "poll", "version": 1, "ack": 0});
        assert_eq!(r.ask(poll), json!({"error": "signed_out"}));
        assert!(r.worker.shared.queue().lines.is_empty());
    }

    #[test]
    fn a_limit_on_a_retry_is_not_a_refusal() {
        let mut r = rig();
        r.whisper(ID, "x");
        r.force(SEND, 503, r#"{"error":"busy"}"#);
        r.worker.send();
        r.force(SEND, 429, r#"{"error":"rate_limited"}"#);
        assert_eq!(r.worker.send(), Duration::from_secs(4));
        assert!(r.poll(0).is_empty());
        r.force(SEND, 200, SENT);
        r.worker.send();
        assert_eq!(r.poll(0)[0]["kind"], "to");
    }

    #[test]
    fn confirmations_and_notes_count_as_lines() {
        let mut r = rig();
        for _ in 0..MAX_LINES {
            r.worker.shared.queue().push(None, "note", None, "x");
        }
        r.whisper(ID, "x");
        r.worker.send();
        assert!(r.w.mock.hits(SEND).is_empty(), "waits for room");
        r.poll(1);
        r.force(SEND, 200, SENT);
        r.worker.send();
        let q = r.worker.shared.queue();
        assert_eq!((q.lines.len(), q.sends.len()), (MAX_LINES, 0));
    }

    const GLOBAL: &str = "/v1/projects/pd2r/market/global";
    const BLOCK: &str = "/v1/projects/pd2r/market/block";
    const EPOCH: &str = "00112233445566778899aabbccddeeff";

    fn said(id: u64, text: &str) -> Value {
        json!({"id": id, "name": "Marrow", "mode": "hardcore", "title": "first_light",
            "badge": null, "text": text, "sent": NOW})
    }

    /// A sync answer with no whispers and this global part.
    fn with_global(global: &Value) -> String {
        json!({"store": STORE, "last": 0, "messages": [], "more": false, "next_in": 5,
            "global": global})
        .to_string()
    }

    fn global(epoch: &str, last: u64, messages: &[Value]) -> Value {
        json!({"epoch": epoch, "last": last, "on": true, "now_ms": NOW * 1000,
            "messages": messages, "notices": [], "countdowns": []})
    }

    fn texts(lines: &[Value]) -> Vec<&str> {
        lines.iter().map(|l| l["text"].as_str().unwrap()).collect()
    }

    impl Rig {
        fn poll2(&self, ack: u64) -> Vec<Value> {
            let got = self.ask(json!({"op": "poll", "version": 2, "ack": ack, "mode": "softcore"}));
            got["lines"].as_array().expect("lines").clone()
        }
        fn sync_global(&mut self, global: &Value) -> Value {
            self.force(SYNC, 200, &with_global(global));
            self.worker.sync();
            self.w.mock.hits(SYNC).pop().unwrap().body["global"].take()
        }
        fn say(&self, id: &str) -> Value {
            self.ask(
                json!({"op": "global", "version": 2, "id": id, "mode": "softcore", "text": "hi"}),
            )
        }
    }

    #[test]
    fn version_two_is_as_strict_and_leaves_version_one_alone() {
        let ok = [
            json!({"op": "poll", "version": 2, "ack": 0, "mode": "hardcore"}),
            json!({"op": "send", "version": 2, "id": ID, "to": "Bob", "text": "x"}),
            json!({"op": "global", "version": 2, "id": ID, "mode": "softcore", "text": "x"}),
            json!({"op": "set_global", "version": 2, "on": false}),
            json!({"op": "block", "version": 2, "name": "Bob", "blocked": true}),
            json!({"op": "countdown", "version": 2}),
        ];
        for good in &ok {
            assert!(request(good.to_string().as_bytes()).is_some(), "{good}");
            for (key, value) in [
                ("x", json!(1)),
                ("version", json!(3)),
                ("version", json!(null)),
            ] {
                let mut bad = good.clone();
                bad[key] = value;
                assert_eq!(request(bad.to_string().as_bytes()), None, "{bad}");
            }
            // Only a send is the same in both versions.
            let mut old = good.clone();
            old["version"] = json!(1);
            let read = request(old.to_string().as_bytes()).is_some();
            assert_eq!(read, good["op"] == "send", "{old}");
        }
        for (i, key, value) in [
            (0, "mode", json!("casual")),
            (0, "mode", json!(null)),
            (2, "id", json!("short")),
            (2, "text", json!("")),
            (2, "mode", json!(null)),
            (3, "on", json!(1)),
            (4, "name", json!("1Bob")),
        ] {
            let mut bad = ok[i].clone();
            bad[key] = value;
            assert_eq!(request(bad.to_string().as_bytes()), None, "{bad}");
        }
        let null = br#"{"op":"poll","version":1,"ack":0,"mode":null}"#;
        assert_eq!(request(null), None);
    }

    /// The channel starts where it is now, goes on from there, and starts anew
    /// with another run of the service. A version 1 game takes no part.
    #[test]
    fn global_chat_follows_one_run_of_the_channel() {
        let mut r = rig();
        r.poll(0);
        assert!(r.sync_global(&global(EPOCH, 40, &[])).is_null());
        r.poll2(0);
        let asked = r.sync_global(&global(EPOCH, 40, &[]));
        assert_eq!(
            asked,
            json!({"mode": "softcore", "epoch": null, "after": null})
        );
        // 40 again must not show twice.
        let asked = r.sync_global(&global(
            EPOCH,
            42,
            &[said(40, "old"), said(41, "a"), said(42, "b")],
        ));
        assert_eq!(
            asked,
            json!({"mode": "softcore", "epoch": EPOCH, "after": 40})
        );
        let line = |seq, text: &str| {
            json!({"seq": seq, "kind": "global", "name": "Marrow", "mode": "hardcore",
                "title": "first_light", "text": text})
        };
        assert_eq!(r.poll2(0), [line(1, "a"), line(2, "b")]);
        assert_eq!(r.poll2(1), [line(2, "b")], "again until acknowledged");
        assert!(r.poll(0).is_empty(), "never to version 1");
        // A restarted service numbers from the start.
        let other = "f".repeat(32);
        r.sync_global(&global(&other, 3, &[said(3, "replayed")]));
        let asked = r.sync_global(&global(&other, 4, &[said(4, "c")]));
        assert_eq!(asked["after"], 3);
        assert_eq!(texts(&r.poll2(2)), ["c"]);
        // A part this launcher cannot read costs nothing else.
        r.force(
            SYNC,
            200,
            &SYNCED.replace("\"more\"", "\"global\":{\"epoch\":7},\"more\""),
        );
        r.worker.cursor = Some(Cursor {
            store: STORE.into(),
            last: 7,
        });
        r.worker.sync();
        assert_eq!(texts(&r.poll(0)), ["Sure, join my game."]);
    }

    /// More global chat than fits, with long text: the whispers and the notice
    /// are all in the first reply, and only the oldest global lines are gone.
    #[test]
    fn a_global_flood_never_holds_up_a_whisper_or_a_notice() {
        let mut r = rig();
        r.poll2(0);
        r.sync_global(&global(EPOCH, 0, &[]));
        let flood: Vec<_> = (1..=50)
            .map(|i| said(i, &format!("{i:02}{}", "\"".repeat(900))))
            .collect();
        let mut part = global(EPOCH, 50, &flood);
        part["notices"] = json!([{"id": 1, "rev": 1, "kind": "announcement", "priority": "info",
            "text": "Patch today.", "starts": NOW, "until": NOW + 600}]);
        r.sync_global(&part);
        let whispers = (1..=MAX_LINES as u64).map(|i| message(i, "w")).collect();
        assert!(r.worker.take(page(STORE, whispers), NOW));
        let (mut ack, mut heard) = (0, vec![]);
        for reply in 0.. {
            let lines = r.poll2(ack);
            let Some(last) = lines.last() else { break };
            let seqs: Vec<_> = lines.iter().map(|l| l["seq"].as_u64().unwrap()).collect();
            assert!(seqs.is_sorted_by(|a, b| a < b) && seqs[0] > ack);
            ack = last["seq"].as_u64().unwrap();
            let count = |kind| lines.iter().filter(|l| l["kind"] == kind).count();
            let want = if reply == 0 { (MAX_LINES, 1) } else { (0, 0) };
            assert_eq!((count("from"), count("notice")), want, "reply {reply}");
            let global = lines.iter().filter(|l| l["kind"] == "global");
            heard.extend(global.map(|l| l["text"].as_str().unwrap()[..2].to_owned()));
        }
        let newest: Vec<_> = (19..=50).map(|i| i.to_string()).collect();
        assert_eq!(heard, newest);
    }

    #[test]
    fn an_announcement_is_not_shown_again_by_the_next_launch() {
        let mut r = rig();
        let news = |id: u64, now: u64| {
            let mut g = global(EPOCH, 0, &[]);
            g["now_ms"] = json!(now * 1000);
            g["notices"] = json!([{"id": id, "rev": 1, "kind": "announcement", "priority": "urgent",
                "text": format!("News {id}"), "starts": NOW, "until": NOW + 600}]);
            g
        };
        r.poll2(0);
        r.sync_global(&news(1, NOW));
        let line = json!({"seq": 1, "kind": "notice", "priority": "urgent", "text": "News 1",
            "banner": true});
        assert_eq!(r.poll2(0), [line]);
        // Not on screen when the game closed: the next launch shows it.
        r.worker.save_shown();
        r.worker = worker(&r.w, &r.account);
        r.poll2(0);
        r.sync_global(&news(1, NOW));
        assert_eq!(texts(&r.poll2(0)), ["News 1"]);
        r.poll2(1);
        r.worker.save_shown();
        r.worker = worker(&r.w, &r.account);
        r.poll2(0);
        // An outage and a reconnect change nothing either.
        r.force(SYNC, 503, r#"{"error":"busy"}"#);
        r.worker.sync();
        r.sync_global(&news(1, NOW + 5));
        assert!(r.poll2(0).is_empty());
        // Another one shows, and the ended one is forgotten.
        let mut later = news(2, NOW + 600);
        later["notices"][0]["until"] = json!(NOW + 900);
        r.sync_global(&later);
        assert_eq!(texts(&r.poll2(0)), ["News 2"]);
        r.poll2(1);
        r.worker.save_shown();
        let file = announcements(&notices_file(&r.worker.file));
        assert_eq!(file["a"], BTreeMap::from([(2, NOW + 900)]));
        // A service started afresh may use the id again once that one has ended.
        r.worker = worker(&r.w, &r.account);
        r.poll2(0);
        let mut reused = news(2, NOW + 901);
        reused["notices"][0]["until"] = json!(NOW + 1500);
        r.sync_global(&reused);
        assert_eq!(texts(&r.poll2(0)), ["News 2"]);
        assert!(!r.worker.file.exists() || cursors(&r.worker.file).contains_key("a"));
    }

    #[test]
    fn countdowns_reach_the_game_and_its_command() {
        let mut r = rig();
        let list = |r: &Rig, ack: u64| {
            assert_eq!(
                r.ask(json!({"op": "countdown", "version": 2})),
                json!({"ok": true})
            );
            r.poll2(ack)
        };
        assert_eq!(
            texts(&list(&r, 0)),
            ["Countdowns are not available right now. Try again in a moment."]
        );
        r.sync_global(&global(EPOCH, 0, &[]));
        assert_eq!(texts(&list(&r, 1)), ["No countdown is running."]);
        let mut g = global(EPOCH, 0, &[]);
        let one = |id: u64, label: &str, ends: u64| {
            json!({"id": id, "rev": 1, "priority": "info", "label": label, "ends": NOW + ends,
                "reminders": [], "done": null})
        };
        g["countdowns"] = json!([one(1, "Season end", 90_100), one(2, "Race", 3700)]);
        r.sync_global(&g);
        let first = r.poll2(2);
        assert_eq!(first[0]["kind"], "notice");
        assert_eq!(first[0]["banner"], false);
        let ack = first[1]["seq"].as_u64().unwrap();
        let lines = list(&r, ack);
        assert_eq!(
            texts(&lines),
            ["Race in 1 hour 1 minute", "Season end in 1 day 1 hour"]
        );
        assert!(lines.iter().all(|l| l["kind"] == "note"));
    }

    #[test]
    fn global_requests_go_out_once_and_are_answered() {
        let mut r = rig();
        assert_eq!(r.say(ID), json!({"ok": true}));
        assert_eq!(r.say(ID), json!({"ok": true}), "the same one again");
        r.force(GLOBAL, 503, r#"{"error":"busy"}"#);
        assert_eq!(r.worker.ask(), Duration::from_secs(2));
        // A whisper does not wait for it.
        r.whisper("BBBBBBBBBBBBBBBB", "x");
        r.force(SEND, 200, SENT);
        r.worker.send();
        assert_eq!(texts(&r.poll2(0)), ["x"]);
        r.force(GLOBAL, 200, &json!({"message": said(9, "hi")}).to_string());
        assert_eq!(r.worker.ask(), Duration::ZERO);
        let hits = r.w.mock.hits(GLOBAL);
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].body, hits[1].body);
        assert_eq!(
            hits[0].body,
            json!({"op": "send", "request_id": ID, "mode": "softcore", "text": "hi"})
        );
        let own = r.poll2(1);
        assert_eq!(
            (&own[0]["kind"], &own[0]["name"]),
            (&json!("global"), &json!("Marrow"))
        );

        r.ask(json!({"op": "set_global", "version": 2, "on": false}));
        r.force(GLOBAL, 200, r#"{"on":false}"#);
        r.worker.ask();
        assert_eq!(
            r.w.mock.hits(GLOBAL)[2].body,
            json!({"op": "set", "on": false})
        );
        for blocked in [true, false] {
            r.ask(json!({"op": "block", "version": 2, "name": "Marrow", "blocked": blocked}));
            let body = json!({"username": "Marrow", "blocked": blocked});
            r.force(BLOCK, 200, &body.to_string());
            r.worker.ask();
            assert_eq!(r.w.mock.hits(BLOCK).pop().unwrap().body, body);
        }
        let lines = r.poll2(2);
        assert!(lines.iter().all(|l| l["kind"] == "note"));
        assert_eq!(
            texts(&lines),
            [
                "Global chat is off. Type /global on to turn it on again.",
                "You blocked Marrow. You no longer see their messages.",
                "You unblocked Marrow."
            ]
        );
        for i in 0..MAX_SENDS {
            assert_eq!(r.say(&format!("{ID}{i}")), json!({"ok": true}));
        }
        assert_eq!(r.say("anotherRequestId"), json!({"error": "busy"}));
        assert_eq!(r.whisper("anotherRequestId", "x"), json!({"ok": true}));
    }

    #[test]
    fn a_block_drops_what_that_player_said_and_the_game_has_not_read() {
        let mut r = rig();
        r.poll2(0);
        r.sync_global(&global(EPOCH, 0, &[]));
        let mut other = said(2, "b");
        other["name"] = json!("Tamsin");
        r.sync_global(&global(EPOCH, 2, &[said(1, "a"), other]));
        // Names ignore case.
        r.ask(json!({"op": "block", "version": 2, "name": "marrow", "blocked": true}));
        r.force(BLOCK, 200, r#"{"username":"Marrow","blocked":true}"#);
        r.worker.ask();
        let lines = r.poll2(0);
        assert!(texts(&lines)[0].starts_with("You blocked marrow."));
        assert_eq!(texts(&lines)[1..], ["b"]);
    }

    #[test]
    fn each_refusal_of_global_chat_is_one_plain_line() {
        let mut r = rig();
        for (i, (status, code, after, want)) in [
            (
                403,
                "muted",
                Some(600),
                "You are muted in global chat for another 10 minutes.",
            ),
            (403, "muted", None, "You are muted in global chat."),
            (
                403,
                "username_required",
                None,
                "Choose a PD2R username on the website",
            ),
            (
                403,
                "not_enrolled",
                None,
                "Your account is not in this League season",
            ),
            (
                403,
                "suspended",
                None,
                "Your account is suspended from chat.",
            ),
            (409, "season_ended", None, "This League season has ended."),
            (
                429,
                "rate_limited",
                Some(9),
                "Too many chat requests. Try again in 9 seconds.",
            ),
            (400, "invalid_text", None, "That message cannot be sent."),
            (
                404,
                "not_found",
                None,
                "Global chat is not available right now.",
            ),
        ]
        .into_iter()
        .enumerate()
        {
            r.say(&format!("{ID}{i}"));
            let answer = Answer {
                retry_after: after,
                ..Answer::new(status, json!({ "error": code }).to_string())
            };
            r.w.force(&format!("POST {GLOBAL}"), answer);
            assert_eq!(r.worker.ask(), Duration::ZERO, "{code}");
            let lines = r.poll2(i as u64);
            assert_eq!(
                (lines.len(), &lines[0]["kind"]),
                (1, &json!("note")),
                "{code}"
            );
            assert!(texts(&lines)[0].starts_with(want), "{lines:?}");
        }
        r.ask(json!({"op": "block", "version": 2, "name": "Nobody", "blocked": true}));
        r.force(BLOCK, 404, r#"{"error":"unknown_recipient"}"#);
        r.worker.ask();
        assert!(texts(&r.poll2(9))[0].starts_with("No player has the PD2R username Nobody."));
        // Out of time.
        r.say("BBBBBBBBBBBBBBBB");
        r.worker.shared.queue().asks[0].1 = Instant::now();
        r.force(GLOBAL, 503, r#"{"error":"unavailable"}"#);
        r.worker.ask();
        assert!(texts(&r.poll2(10))[0].ends_with("Your message may not have arrived."));
    }

    /// A service that does not know global chat: whispers go on at once.
    #[test]
    fn a_service_that_refuses_global_chat_still_syncs_whispers() {
        let mut r = rig();
        r.poll2(0);
        r.worker.cursor = Some(Cursor {
            store: STORE.into(),
            last: 7,
        });
        r.force(SYNC, 400, r#"{"error":"invalid_request"}"#);
        r.force(SYNC, 200, SYNCED);
        assert!(r.worker.sync() < Duration::from_secs(7), "no back-off");
        assert_eq!(texts(&r.poll2(0)), ["Sure, join my game."]);
        r.force(SYNC, 200, SYNCED);
        r.worker.sync();
        let with: Vec<_> =
            r.w.mock
                .hits(SYNC)
                .iter()
                .map(|h| h.body.get("global").is_some())
                .collect();
        assert_eq!(with, [true, false, false], "not asked again in this launch");
    }

    #[test]
    fn a_sign_out_ends_global_chat_and_countdowns() {
        let mut r = rig();
        r.poll2(0);
        r.sync_global(&global(EPOCH, 0, &[]));
        let mut g = global(EPOCH, 1, &[said(1, "a")]);
        g["countdowns"] = json!([{"id": 1, "rev": 1, "priority": "info", "label": "Reset",
            "ends": NOW + 700, "reminders": [], "done": null}]);
        r.sync_global(&g);
        r.say(ID);
        r.account.sign_out().unwrap();
        for ask in [
            json!({"op": "poll", "version": 2, "ack": 0, "mode": "softcore"}),
            json!({"op": "countdown", "version": 2}),
            json!({"op": "set_global", "version": 2, "on": true}),
        ] {
            assert_eq!(r.ask(ask), json!({"error": "signed_out"}));
        }
        // An answer that comes in late is dropped too.
        r.worker
            .hear(Mode::Softcore, &g, Instant::now(), Instant::now());
        r.worker.ask();
        let q = r.worker.shared.queue();
        assert!(q.news.is_empty() && q.global.is_empty() && q.asks.is_empty());
        assert!(q.notices.time(Instant::now()).is_none());
        drop(q);
        assert!(r.w.mock.hits(GLOBAL).is_empty());
    }

    #[test]
    fn a_leftover_worker_never_moves_the_cursor_back() {
        let at = |store: &str, last| {
            Some(Cursor {
                store: store.into(),
                last,
            })
        };
        let mut old = rig();
        let stored = |r: &Rig| cursors(&r.worker.file).remove("a");
        old.worker.cursor = at(STORE, 5);
        old.worker.save();
        let mut next = worker(&old.w, &old.account);
        next.cursor = at(STORE, 9);
        next.save();
        old.worker.cursor = at(STORE, 7);
        old.worker.save();
        assert_eq!(stored(&old), at(STORE, 9));
        // It may still move it on, and the running game goes on from there.
        old.worker.cursor = at(STORE, 11);
        old.worker.save();
        next.cursor = at(STORE, 10);
        next.save();
        assert_eq!(stored(&old), at(STORE, 11));
        // The running game changed to another store: the old one stays gone.
        let other = "f".repeat(32);
        next.cursor = at(&other, 2);
        next.save();
        old.worker.cursor = at(STORE, 12);
        old.worker.save();
        assert_eq!(stored(&old), at(&other, 2));
    }

    /// Over the real local pipe: a whisper goes out and is confirmed while the
    /// service holds a request, nothing syncs outside a game, and a sign-out is
    /// told once before the pipe closes.
    #[cfg(windows)]
    #[test]
    fn the_pipe_never_waits_and_syncs_only_in_game() {
        use crate::account::companion::tests::over_pipe;
        let w = World::new();
        let account = Arc::new(w.account("a"));
        let playing = Arc::new(AtomicBool::new(false));
        let p = Arc::clone(&playing);
        let file = w.dir_path().join("whispers.json");
        let in_game = move || p.load(Ordering::SeqCst);
        let chat = Whispers::start(Arc::clone(&account), "a", in_game, file).unwrap();
        let name = chat.name().to_owned();
        assert!(name.strip_prefix("pd2r-chat-").unwrap().len() == 32);
        let poll = || {
            let got = over_pipe(&name, br#"{"op":"poll","version":1,"ack":0}"#).unwrap();
            serde_json::from_slice::<Value>(&got).unwrap()
        };
        let until = |what: &str, done: &dyn Fn() -> bool| {
            let end = Instant::now() + Duration::from_secs(20);
            while !done() {
                assert!(Instant::now() < end, "{what}");
                std::thread::sleep(Duration::from_millis(50));
            }
        };
        w.force(&format!("POST {SEND}"), Answer::new(200, SENT));
        let (entered, release) = w.hold(SEND);
        let send = json!({"op": "send", "version": 1, "id": ID, "to": "ExampleSeller", "text": "On my way."});
        over_pipe(&name, send.to_string().as_bytes()).unwrap();
        entered.recv_timeout(Duration::from_secs(20)).unwrap();
        let asked = Instant::now();
        assert_eq!(
            poll(),
            json!({"lines": []}),
            "answered while the service hangs"
        );
        assert!(asked.elapsed() < Duration::from_secs(1));
        release.send(()).unwrap();
        until("the confirmation", &|| poll()["lines"][0]["kind"] == "to");
        std::thread::sleep(Duration::from_millis(1500));
        assert!(w.mock.hits(SYNC).is_empty(), "no presence outside a game");
        w.force(&format!("POST {SYNC}"), Answer::new(200, SYNCED));
        playing.store(true, Ordering::SeqCst);
        until("the first sync", &|| w.mock.hits(SYNC).len() == 1);
        // Larger than one request: no answer.
        assert!(over_pipe(&name, &[b' '; MAX_REQUEST + 1]).map_or(true, |r| r.is_empty()));
        account.sign_out().unwrap();
        assert_eq!(poll(), json!({"error": "signed_out"}));
        until("the pipe to close", &|| over_pipe(&name, b"{}").is_err());
        drop(chat);
    }

    /// The League service's own answers (#423), through the real sync and send.
    #[test]
    fn the_whisper_service_samples_are_read() {
        samples("market.json", |s| {
            let first = s.take("sync-first");
            let store = first.body["store"].as_str().unwrap().to_owned();
            let at = |last| {
                let store = store.clone();
                Some(Cursor { store, last })
            };
            let take_it =
                |seq| json!({"seq": seq, "kind": "from", "name": "Bob", "text": "I'll take it"});

            let mut r = rig();
            let empty = s.take("sync-empty");
            r.w.sample(&empty);
            assert!(r.worker.sync() < Duration::from_secs(7));
            assert_eq!(r.w.mock.hits(SYNC)[0].body, empty.sent);
            assert_eq!((r.worker.cursor.clone(), r.poll(0)), (at(0), vec![]));
            // Only what came after the cursor, and never the player's own line.
            r.worker.cursor = at(1);
            r.w.sample(&s.take("sync-after"));
            r.worker.sync();
            assert_eq!(
                (r.worker.cursor.clone(), r.poll(0)),
                (at(2), vec![take_it(1)])
            );
            r.w.all_sent();
            // Without a cursor the messages must be recent, so on the samples' clock.
            let mut r = rig();
            let page = serde_json::from_str(&first.answer().body).unwrap();
            assert!(r.worker.take(page, SAMPLE_TIME));
            assert_eq!(
                (r.worker.cursor.clone(), r.poll(0)),
                (at(2), vec![take_it(1)])
            );
            for name in ["sync-unauthenticated", "sync-busy", "sync-unavailable"] {
                let mut r = rig();
                r.w.sample(&s.take(name));
                assert!(r.worker.sync() >= Duration::from_secs(10), "{name}");
                r.w.all_sent();
                assert!(r.poll(0).is_empty(), "{name}");
            }

            const RETRIED: &str = "Whispers are not available right now.";
            for (name, want) in [
                ("sent", ""),
                (
                    "send-not-enrolled",
                    "Your account is not in this League season yet.",
                ),
                (
                    "send-username-required",
                    "Choose a PD2R username on the website",
                ),
                ("send-request-reused", "Your whisper to Bob was not sent."),
                (
                    "send-unknown-recipient",
                    "No player has the PD2R username Nobody.",
                ),
                ("send-invalid-text", "That whisper cannot be sent."),
                ("send-invalid-request", "Your whisper to Bob was not sent."),
                (
                    "send-unauthenticated",
                    "Sign in to the launcher again to whisper.",
                ),
                ("send-suspended", "Your account is suspended from whispers."),
                (
                    "send-rate-limited",
                    "You have sent too many whispers. Not sent to Bob. Try again in 10 seconds.",
                ),
                ("send-too-large", "That whisper cannot be sent."),
                ("send-busy", RETRIED),
                ("send-unavailable", RETRIED),
            ] {
                let s = s.take(name);
                let mut r = rig();
                // Two samples answer a request the launcher never sends.
                let sent = |key: &str, or: &str| s.sent[key].as_str().unwrap_or(or).to_owned();
                let ask = json!({"request_id": sent("request_id", ID), "to": sent("to", "Bob"),
                    "text": sent("text", "hi")});
                r.ask(
                    json!({"op": "send", "version": 1, "id": ask["request_id"], "to": ask["to"],
                    "text": ask["text"]}),
                );
                r.w.sample(&s);
                if want == RETRIED {
                    assert_eq!(r.worker.send(), Duration::from_secs(2), "{name}");
                    assert!(r.poll(0).is_empty(), "{name}");
                    r.worker.shared.queue().sends[0].until = Instant::now();
                    r.w.sample(&s);
                }
                assert_eq!(r.worker.send(), Duration::ZERO, "{name}");
                r.w.all_sent();
                assert_eq!(r.w.mock.hits(SEND)[0].body, ask, "{name}");
                if want.is_empty() {
                    // Sent to "bob"; the owner writes it "Bob".
                    let line = json!({"seq": 1, "kind": "to", "name": "Bob", "text": ask["text"]});
                    assert_eq!(r.poll(0), [line]);
                } else {
                    assert!(r.note().starts_with(want), "{name}: {}", r.note());
                }
            }
        });
    }
}

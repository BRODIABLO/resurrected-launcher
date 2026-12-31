//! The per-launch account companion (#400): the local end of the game's
//! presentation pipe, version 1. It holds no credential of its own: each
//! answer is one [`Account::send_as`] call for the account that started the
//! game, so a sign-out or switch can never lend another account's rights. The
//! game only ever sees checked, rebuilt values, never a service reply as is.
//!
//! Requests: `grant`, `game_open`, `game_close` and `presentation` (see the
//! game's verified presentation contract). One request (at most
//! [`MAX_REQUEST`] bytes) and one reply (at most [`MAX_REPLY`]) per connection.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

use serde::Deserialize;
use serde_json::{json, Value};

use super::{grant, Account, Limit, Method};
use crate::contract::{ErrorCode, LauncherError};

pub const MAX_REQUEST: usize = 256;
pub const MAX_REPLY: usize = grant::MAX_GRANT;
/// The game waits 2 s for a reply; answer within this or not at all.
const ANSWER_WITHIN: Duration = Duration::from_millis(1_500);
const MAX_LOOKS: usize = 16;
const MAX_LIFETIME: u64 = 600;

/// `[A-Za-z0-9_-]{16,64}`: game and join tokens.
fn token(s: &str) -> bool {
    (16..=64).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// D2R character names: `[A-Za-z][A-Za-z_-]{1,14}`.
fn character(s: &str) -> bool {
    let b = s.as_bytes();
    (2..=15).contains(&b.len())
        && b[0].is_ascii_alphabetic()
        && b.iter()
            .all(|c| c.is_ascii_alphabetic() || *c == b'_' || *c == b'-')
}

/// `[a-z][a-z0-9_]{0,31}`: look, title and badge ids.
pub(super) fn id(s: &str) -> bool {
    let b = s.as_bytes();
    (1..=32).contains(&b.len())
        && b[0].is_ascii_lowercase()
        && b.iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'_')
}

/// `<key_id>.<signature>`: a key id and unpadded base64url, nothing else.
pub(super) fn proof(s: &str) -> bool {
    let b64 = |p: &str| {
        !p.is_empty()
            && p.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    };
    s.len() <= 200 && s.split_once('.').is_some_and(|(k, sig)| b64(k) && b64(sig))
}

/// `body` is one JSON object with every member of `want`, no escapes and no
/// repeats (`T` refuses those), typed as `T`. Other members are up to `T`: a
/// service reply may gain some (#414), a request may not ([`Wire`]).
fn strict<T: for<'de> Deserialize<'de>>(body: &[u8], want: &[&str]) -> Option<T> {
    if !body.trim_ascii_start().starts_with(b"{") || body.contains(&b'\\') {
        return None;
    }
    let tree: Value = serde_json::from_slice(body).ok()?;
    let o = tree.as_object()?;
    if !want.iter().all(|k| o.contains_key(*k)) {
        return None;
    }
    serde_json::from_slice(body).ok()
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Request {
    Grant,
    GameOpen,
    GameClose {
        game: String,
    },
    Presentation {
        game: String,
        character: String,
        player: Option<String>,
    },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Wire {
    op: String,
    version: u64,
    game: Option<String>,
    character: Option<String>,
    player: Option<String>,
}

fn request(body: &[u8]) -> Option<Request> {
    if body.len() > MAX_REQUEST {
        return None;
    }
    let tree: Value = serde_json::from_slice(body).ok()?;
    let mut have: Vec<&str> = tree.as_object()?.keys().map(String::as_str).collect();
    have.sort_unstable();
    // `Wire` refuses unknown and repeated members; `only` below names the exact set.
    let w: Wire = strict(body, &have)?;
    if w.version != 1 {
        return None;
    }
    let only = |want: &[&str]| {
        let mut want: Vec<&str> = want.to_vec();
        want.sort_unstable();
        have == want
    };
    match (w.op.as_str(), w.game, w.character, w.player) {
        ("grant", ..) if only(&["op", "version"]) => Some(Request::Grant),
        ("game_open", ..) if only(&["op", "version"]) => Some(Request::GameOpen),
        ("game_close", Some(game), None, None)
            if only(&["op", "version", "game"]) && token(&game) =>
        {
            Some(Request::GameClose { game })
        }
        ("presentation", Some(game), Some(name), player)
            if token(&game)
                && character(&name)
                && player.as_deref().is_none_or(token)
                && only(if player.is_some() {
                    &["op", "version", "game", "character", "player"][..]
                } else {
                    &["op", "version", "game", "character"][..]
                }) =>
        {
            Some(Request::Presentation {
                game,
                character: name,
                player,
            })
        }
        _ => None,
    }
}

const FAILED: &str = r#"{"error":"unavailable"}"#;

fn failed() -> String {
    FAILED.to_owned()
}

/// The reply for one request `body`, as `account_id`.
pub(crate) fn answer(account: &Account, account_id: &str, body: &[u8]) -> String {
    let Some(req) = request(body) else {
        return r#"{"error":"bad_request"}"#.to_owned();
    };
    let stale = if req == Request::Grant {
        grant::NONE
    } else {
        FAILED
    };
    let post = |path: &str, body: Value| {
        account.send_as(account_id, Method::Post, path, Some(&body), Limit::Json)
    };
    let out = match req {
        Request::Grant => match account.fresh_grant(account_id) {
            // Signed out, or another account now: this game owns nothing any more.
            Err(e) if e.code == ErrorCode::NotSignedIn => grant::NONE.to_owned(),
            // A failed call: the game keeps the grant it has.
            Err(_) => failed(),
            Ok(text) => text,
        },
        Request::GameOpen => match post("/v1/account/games", json!({})) {
            Ok(r) if r.status == 200 => game_opened(&r.body).unwrap_or_else(failed),
            _ => failed(),
        },
        Request::GameClose { game } => {
            match post("/v1/account/games/close", json!({ "game": game })) {
                Ok(r) if r.status == 204 || r.status == 200 => "{}".to_owned(),
                _ => failed(),
            }
        }
        Request::Presentation {
            game,
            character,
            player,
        } => {
            let mut ask = json!({ "game": game, "character": character });
            if let Some(p) = &player {
                ask["player"] = json!(p);
            }
            match post("/v1/account/presentation", ask) {
                Ok(r) if r.status == 200 => {
                    presented(&r.body, &game, &character, player.as_deref()).unwrap_or_else(failed)
                }
                _ => failed(),
            }
        }
    };
    // send_as checks the account when it takes the token; a reply that arrives
    // after a sign-out or switch belongs to no one this game may show.
    if account.while_signed_in_as(account_id, || Ok(())).is_err() {
        return stale.to_owned();
    }
    if out.len() <= MAX_REPLY {
        out
    } else {
        failed()
    }
}

#[derive(Deserialize)]
struct Opened {
    game: String,
    expires_at: u64,
}

fn game_opened(body: &[u8]) -> Option<String> {
    let o: Opened = strict(body, &["game", "expires_at"])?;
    token(&o.game).then(|| json!({ "game": o.game, "expires_at": o.expires_at }).to_string())
}

#[derive(Deserialize)]
struct Binding {
    game: String,
    player: String,
}

#[derive(Deserialize)]
struct Presentation {
    version: u64,
    binding: Binding,
    character: String,
    issued_at: u64,
    expires_at: u64,
    looks: Vec<String>,
    title: Option<String>,
    badge: Option<String>,
    proof: String,
}

/// A presentation for exactly this request, rebuilt from its checked members.
fn presented(body: &[u8], game: &str, name: &str, player: Option<&str>) -> Option<String> {
    let p: Presentation = strict(
        body,
        &[
            "version",
            "binding",
            "character",
            "issued_at",
            "expires_at",
            "looks",
            "title",
            "badge",
            "proof",
        ],
    )?;
    let b = &p.binding;
    let mut looks: Vec<&str> = p.looks.iter().map(String::as_str).collect();
    looks.sort_unstable();
    let valid = p.version == 1
        && b.game == game
        && token(&b.player)
        && player.is_none_or(|p| p == b.player)
        && p.character == name
        && p.issued_at < p.expires_at
        && p.expires_at - p.issued_at <= MAX_LIFETIME
        && p.looks.len() <= MAX_LOOKS
        && looks.windows(2).all(|w| w[0] != w[1])
        && p.looks
            .iter()
            .chain(&p.title)
            .chain(&p.badge)
            .all(|i| id(i))
        && proof(&p.proof);
    valid.then(|| {
        json!({
            "version": 1,
            "binding": { "game": &b.game, "player": &b.player },
            "character": p.character,
            "issued_at": p.issued_at,
            "expires_at": p.expires_at,
            "looks": p.looks,
            "title": p.title,
            "badge": p.badge,
            "proof": p.proof,
        })
        .to_string()
    })
}

/// [`answer`] on its own thread, given up after [`ANSWER_WITHIN`] so the game's
/// 2 s wait never sees a late reply.
// shortcut: a late answer is dropped (the game retries after 30 s); keep it for
// the next request if slow service calls make refreshes miss in practice.
fn answer_in_time(account: &Arc<Account>, account_id: &str, body: Vec<u8>) -> String {
    let (tx, rx) = mpsc::channel();
    let (account, account_id) = (Arc::clone(account), account_id.to_owned());
    std::thread::spawn(move || {
        let _ = tx.send(answer(&account, &account_id, &body));
    });
    rx.recv_timeout(ANSWER_WITHIN).unwrap_or_else(|_| failed())
}

/// A running companion: its pipe lives until this is dropped.
pub struct Companion {
    name: String,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Companion {
    /// Opens a fresh pipe for one game of `account_id`. Its name goes to that
    /// game only, as `PD2R_PRESENTATION_PIPE`.
    pub fn start(account: Arc<Account>, account_id: &str) -> Result<Self, LauncherError> {
        let name = format!("pd2r-presentation-{}", crate::alpha::sync::random_hex()?);
        let stop = Arc::new(AtomicBool::new(false));
        let account_id = account_id.to_owned();
        let serve = move |body: Vec<u8>| answer_in_time(&account, &account_id, body);
        let limits = (MAX_REQUEST, MAX_REPLY);
        let thread = pipe::serve(&name, limits, Arc::clone(&stop), serve)
            .map_err(|e| LauncherError::new(ErrorCode::Internal, format!("companion pipe: {e}")))?;
        Ok(Self {
            name,
            stop,
            thread: Some(thread),
        })
    }

    /// The pipe's name, without the `\\.\pipe\` prefix.
    pub fn name(&self) -> &str {
        &self.name
    }
}

impl Drop for Companion {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

#[cfg(windows)]
pub(super) mod pipe {
    //! One message-mode pipe instance for the current Windows user only, local
    //! clients only, served one connection at a time with bounded waits. The
    //! whisper pipe ([`crate::account::whispers`]) uses it too.

    use std::io;
    use std::ptr::{null, null_mut};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use std::thread::JoinHandle;
    use std::time::{Duration, Instant};

    use windows_sys::Win32::Foundation::{
        CloseHandle, GetLastError, LocalFree, ERROR_IO_PENDING, ERROR_PIPE_CONNECTED, HANDLE,
        INVALID_HANDLE_VALUE, WAIT_OBJECT_0,
    };
    use windows_sys::Win32::Security::Authorization::{
        ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
        SDDL_REVISION_1,
    };
    use windows_sys::Win32::Security::{
        GetTokenInformation, TokenUser, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_QUERY,
        TOKEN_USER,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        ReadFile, WriteFile, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED,
        PIPE_ACCESS_DUPLEX,
    };
    use windows_sys::Win32::System::Pipes::{
        ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_MESSAGE,
        PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_MESSAGE, PIPE_WAIT,
    };
    use windows_sys::Win32::System::Threading::{
        CreateEventW, GetCurrentProcess, OpenProcessToken, ResetEvent, WaitForSingleObject,
    };
    use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};

    const IO_WAIT: Duration = Duration::from_secs(2);

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(Some(0)).collect()
    }

    struct Owned(HANDLE);
    // The handles are used by the serving thread only.
    unsafe impl Send for Owned {}
    impl Drop for Owned {
        fn drop(&mut self) {
            unsafe { CloseHandle(self.0) };
        }
    }

    /// This process's user SID as a string, for the pipe's DACL.
    fn user_sid() -> io::Result<String> {
        unsafe {
            let mut token = null_mut();
            if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
                return Err(io::Error::last_os_error());
            }
            let token = Owned(token);
            let mut buf = vec![0u64; 64];
            let mut len = 0;
            if GetTokenInformation(
                token.0,
                TokenUser,
                buf.as_mut_ptr().cast(),
                (buf.len() * 8) as u32,
                &mut len,
            ) == 0
            {
                return Err(io::Error::last_os_error());
            }
            let user = &*(buf.as_ptr() as *const TOKEN_USER);
            let mut text = null_mut();
            if ConvertSidToStringSidW(user.User.Sid, &mut text) == 0 {
                return Err(io::Error::last_os_error());
            }
            let n = (0..).take_while(|&i| *text.add(i) != 0).count();
            let sid = String::from_utf16_lossy(std::slice::from_raw_parts(text, n));
            LocalFree(text.cast());
            Ok(sid)
        }
    }

    /// `limits`: the largest request and reply in bytes.
    pub(in crate::account) fn serve(
        name: &str,
        limits: (usize, usize),
        stop: Arc<AtomicBool>,
        answer: impl Fn(Vec<u8>) -> String + Send + 'static,
    ) -> io::Result<JoinHandle<()>> {
        // Protected DACL: the current user only (no Everyone read, no inheritance).
        let sddl = wide(&format!("D:P(A;;GA;;;{})", user_sid()?));
        let (pipe, event) = unsafe {
            let mut sd: PSECURITY_DESCRIPTOR = null_mut();
            if ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl.as_ptr(),
                SDDL_REVISION_1,
                &mut sd,
                null_mut(),
            ) == 0
            {
                return Err(io::Error::last_os_error());
            }
            let sa = SECURITY_ATTRIBUTES {
                nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: sd,
                bInheritHandle: 0,
            };
            // First instance only: an existing pipe of that name is never joined.
            let pipe = CreateNamedPipeW(
                wide(&format!(r"\\.\pipe\{name}")).as_ptr(),
                PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED | FILE_FLAG_FIRST_PIPE_INSTANCE,
                PIPE_TYPE_MESSAGE | PIPE_READMODE_MESSAGE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                1,
                limits.1 as u32,
                limits.0 as u32,
                0,
                &sa,
            );
            let created = io::Error::last_os_error();
            LocalFree(sd);
            if pipe == INVALID_HANDLE_VALUE {
                return Err(created);
            }
            let pipe = Owned(pipe);
            let event = CreateEventW(null(), 1, 0, null());
            if event.is_null() {
                return Err(io::Error::last_os_error());
            }
            (pipe, Owned(event))
        };
        Ok(std::thread::spawn(move || {
            while !stop.load(Ordering::SeqCst) {
                if connect(&pipe, &event, &stop) {
                    one(&pipe, &event, limits, &stop, &answer);
                }
                unsafe { DisconnectNamedPipe(pipe.0) };
            }
        }))
    }

    /// Waits for `started` to finish: `None` on failure, after `limit` or on stop.
    fn finish(
        pipe: &Owned,
        io: &mut OVERLAPPED,
        started: i32,
        limit: Option<Duration>,
        stop: &AtomicBool,
    ) -> Option<u32> {
        unsafe {
            if started == 0 && GetLastError() != ERROR_IO_PENDING {
                return None;
            }
            let begun = Instant::now();
            while WaitForSingleObject(io.hEvent, 100) != WAIT_OBJECT_0 {
                if stop.load(Ordering::SeqCst) || limit.is_some_and(|l| begun.elapsed() >= l) {
                    let mut n = 0;
                    CancelIoEx(pipe.0, io);
                    GetOverlappedResult(pipe.0, io, &mut n, 1);
                    return None;
                }
            }
            let mut n = 0;
            (GetOverlappedResult(pipe.0, io, &mut n, 0) != 0).then_some(n)
        }
    }

    fn overlapped(event: &Owned) -> OVERLAPPED {
        unsafe { ResetEvent(event.0) };
        OVERLAPPED {
            hEvent: event.0,
            ..unsafe { std::mem::zeroed() }
        }
    }

    fn connect(pipe: &Owned, event: &Owned, stop: &AtomicBool) -> bool {
        let mut io = overlapped(event);
        let started = unsafe { ConnectNamedPipe(pipe.0, &mut io) };
        if started == 0 && unsafe { GetLastError() } == ERROR_PIPE_CONNECTED {
            return true;
        }
        let ok = finish(pipe, &mut io, started, None, stop).is_some();
        if !ok && !stop.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(50));
        }
        ok
    }

    /// One request and its reply. An oversized request (more than one message
    /// buffer) fails the read and gets no reply.
    fn one(
        pipe: &Owned,
        event: &Owned,
        limits: (usize, usize),
        stop: &AtomicBool,
        answer: &impl Fn(Vec<u8>) -> String,
    ) {
        let mut buf = vec![0u8; limits.0];
        let mut io = overlapped(event);
        let started = unsafe {
            ReadFile(
                pipe.0,
                buf.as_mut_ptr(),
                buf.len() as u32,
                null_mut(),
                &mut io,
            )
        };
        let Some(n) = finish(pipe, &mut io, started, Some(IO_WAIT), stop) else {
            return;
        };
        buf.truncate(n as usize);
        let reply = answer(buf);
        if stop.load(Ordering::SeqCst) || reply.len() > limits.1 {
            return;
        }
        let mut io = overlapped(event);
        let started = unsafe {
            WriteFile(
                pipe.0,
                reply.as_ptr(),
                reply.len() as u32,
                null_mut(),
                &mut io,
            )
        };
        if finish(pipe, &mut io, started, Some(IO_WAIT), stop).is_none() {
            return;
        }
        // Disconnecting discards an unread reply: wait for the client to close.
        let mut drain = [0u8; 1];
        let mut io = overlapped(event);
        let started = unsafe { ReadFile(pipe.0, drain.as_mut_ptr(), 1, null_mut(), &mut io) };
        let _ = finish(pipe, &mut io, started, Some(IO_WAIT), stop);
    }
}

#[cfg(not(windows))]
pub(super) mod pipe {
    use std::io;
    use std::sync::atomic::AtomicBool;
    use std::sync::Arc;
    use std::thread::JoinHandle;

    /// No companion off Windows: the game keeps its launch handoff only.
    pub(in crate::account) fn serve(
        _: &str,
        _: (usize, usize),
        _: Arc<AtomicBool>,
        _: impl Fn(Vec<u8>) -> String + Send + 'static,
    ) -> io::Result<JoinHandle<()>> {
        Err(io::ErrorKind::Unsupported.into())
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::account::grant::tests::{device, grant};
    use crate::account::tests::Answer;
    use crate::alpha::sync::tests::World;

    const T: u64 = 1_797_789_600;
    const GAME: &str = "gameToken_0123456789";
    const PLAYER: &str = "joinToken-0123456789";
    const PROOF: &str =
        "test-1.AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";

    fn presentation(game: &str, player: &str, name: &str, life: u64) -> Value {
        json!({"version": 1, "binding": {"game": game, "player": player}, "character": name,
            "issued_at": T, "expires_at": T + life, "looks": ["angelic_wings"],
            "title": "genesis_founder", "badge": null, "proof": PROOF})
    }

    fn ask(account: &Account, id: &str, req: &Value) -> String {
        answer(account, id, req.to_string().as_bytes())
    }

    #[test]
    fn only_the_contract_requests_are_read() {
        for good in [
            json!({"op": "grant", "version": 1}),
            json!({"op": "game_open", "version": 1}),
            json!({"op": "game_close", "version": 1, "game": GAME}),
            json!({"op": "presentation", "version": 1, "game": GAME, "character": "Example"}),
            json!({"op": "presentation", "version": 1, "game": GAME, "character": "Ex_am-ple", "player": PLAYER}),
        ] {
            assert!(request(good.to_string().as_bytes()).is_some(), "{good}");
        }
        let long = format!(r#"{{"op":"grant","version":1}}{}"#, " ".repeat(MAX_REQUEST));
        for bad in [
            r#"{"op":"account","version":1}"#.to_owned(),
            r#"{"op":"grant","version":2}"#.to_owned(),
            r#"{"op":"grant","version":1,"x":1}"#.to_owned(),
            r#"{"op":"grant","version":1,"version":1}"#.to_owned(),
            r#"{"op":"grant","version":1,"game":null}"#.to_owned(),
            r#"{"op":"gr\u0061nt","version":1}"#.to_owned(),
            r#"["grant",1]"#.to_owned(),
            r#"{"op":"game_close","version":1,"game":"short"}"#.to_owned(),
            format!(r#"{{"op":"game_open","version":1,"game":"{GAME}"}}"#),
            format!(r#"{{"op":"presentation","version":1,"game":"{GAME}","character":"1abc"}}"#),
            format!(
                r#"{{"op":"presentation","version":1,"game":"{GAME}","character":"Example","player":null}}"#
            ),
            format!(
                r#"{{"op":"presentation","version":1,"game":"{GAME}","character":"Example","account":"a"}}"#
            ),
            long,
        ] {
            assert_eq!(request(bad.as_bytes()), None, "{bad}");
        }
        let w = World::new();
        assert_eq!(
            answer(&w.account("a"), "a", b"{"),
            r#"{"error":"bad_request"}"#
        );
    }

    /// The running refresh: a signed grant replaces the game's; anything else is a
    /// failed call, never `null`, so the game keeps the one it has.
    #[test]
    fn a_running_game_gets_a_new_grant_or_a_failed_call() {
        let w = World::new();
        let a = w.account("a");
        let req = json!({"op": "grant", "version": 1});
        let good = grant(&device(0));
        w.force("POST /v1/account/grant", Answer::new(200, good.to_string()));
        assert_eq!(
            serde_json::from_str::<Value>(&ask(&a, "a", &req)).unwrap(),
            good
        );
        assert_eq!(
            w.mock.hits("/v1/account/grant")[0].auth.as_deref(),
            Some("Bearer at-a")
        );
        for answer in [
            Answer::new(503, good.to_string()),
            Answer::new(429, r#"{"error":"too_many_devices"}"#),
            Answer::new(200, grant(&device(1)).to_string()),
        ] {
            w.force("POST /v1/account/grant", answer);
            assert_eq!(ask(&a, "a", &req), FAILED);
        }
    }

    /// Signed out or switched: this game owns nothing; no other account's
    /// rights, and no request goes out as anyone else.
    #[test]
    fn sign_out_or_switch_hands_off_nothing() {
        let w = World::new();
        let account = w.account("a");
        let req = json!({"op": "grant", "version": 1});
        let other = w.account("b");
        w.force(
            "POST /v1/account/grant",
            Answer::new(200, grant(&device(0)).to_string()),
        );
        assert_eq!(ask(&other, "a", &req), "null");
        account.sign_out().unwrap();
        assert_eq!(ask(&account, "a", &req), "null");
        let present =
            json!({"op": "presentation", "version": 1, "game": GAME, "character": "Example"});
        assert_eq!(ask(&account, "a", &present), FAILED);
        let open = json!({"op": "game_open", "version": 1});
        assert_eq!(ask(&account, "a", &open), FAILED);
        assert!(w.mock.hits("/v1/account/presentation").is_empty());
        assert!(w.mock.hits("/v1/account/games").is_empty());
        assert!(w.mock.hits("/v1/account/grant").is_empty());
    }

    #[test]
    fn games_open_and_close_as_the_launching_account() {
        let w = World::new();
        let a = w.account("a");
        let open = json!({"op": "game_open", "version": 1});
        for good in [
            json!({"game": GAME, "expires_at": T}),
            // A member the service adds is dropped (#414).
            json!({"game": GAME, "expires_at": T, "account": "a"}),
        ] {
            w.force("POST /v1/account/games", Answer::new(200, good.to_string()));
            assert_eq!(
                ask(&a, "a", &open),
                json!({"game": GAME, "expires_at": T}).to_string()
            );
        }
        assert_eq!(w.mock.hits("/v1/account/games")[0].body, json!({}));
        for bad in [
            json!({"game": "short", "expires_at": T}),
            json!({"game": GAME}),
        ] {
            w.force("POST /v1/account/games", Answer::new(200, bad.to_string()));
            assert_eq!(ask(&a, "a", &open), FAILED, "{bad}");
        }
        w.force("POST /v1/account/games/close", Answer::new(204, ""));
        let close = json!({"op": "game_close", "version": 1, "game": GAME});
        assert_eq!(ask(&a, "a", &close), "{}");
        assert_eq!(
            w.mock.hits("/v1/account/games/close")[0].body,
            json!({"game": GAME})
        );
        assert_eq!(
            w.mock.hits("/v1/account/games/close")[0].auth.as_deref(),
            Some("Bearer at-a")
        );
    }

    #[test]
    fn presentations_are_rebuilt_for_exactly_the_request() {
        let w = World::new();
        let a = w.account("a");
        let first =
            json!({"op": "presentation", "version": 1, "game": GAME, "character": "Example"});
        let good = presentation(GAME, PLAYER, "Example", 600);
        w.force(
            "POST /v1/account/presentation",
            Answer::new(200, good.to_string()),
        );
        let got = ask(&a, "a", &first);
        assert_eq!(serde_json::from_str::<Value>(&got).unwrap(), good);
        assert!(got.len() <= MAX_REPLY);
        assert_eq!(
            w.mock.hits("/v1/account/presentation")[0].body,
            json!({"game": GAME, "character": "Example"})
        );
        // Renewal names its join token and gets that one back.
        let renew = json!({"op": "presentation", "version": 1, "game": GAME, "character": "Example", "player": PLAYER});
        w.force(
            "POST /v1/account/presentation",
            Answer::new(200, good.to_string()),
        );
        assert_eq!(
            serde_json::from_str::<Value>(&ask(&a, "a", &renew)).unwrap(),
            good
        );
        assert_eq!(
            w.mock.hits("/v1/account/presentation")[1].body,
            json!({"game": GAME, "character": "Example", "player": PLAYER})
        );
        // Members the service adds are ignored and never reach the game (#414).
        let mut extra = good.clone();
        extra["account_id"] = json!("a");
        extra["binding"]["account"] = json!("a");
        w.force(
            "POST /v1/account/presentation",
            Answer::new(200, extra.to_string()),
        );
        assert_eq!(
            serde_json::from_str::<Value>(&ask(&a, "a", &first)).unwrap(),
            good
        );
        let mut untitled = good.clone();
        untitled.as_object_mut().unwrap().remove("title");
        let mut many = good.clone();
        many["looks"] = json!((0..17).map(|i| format!("look_{i}")).collect::<Vec<_>>());
        let mut bad_proof = good.clone();
        bad_proof["proof"] = json!("no-dot");
        for (req, bad) in [
            (&first, untitled),
            (&first, many),
            (&first, bad_proof),
            (
                &first,
                presentation("otherGame_0123456789", PLAYER, "Example", 600),
            ),
            (&first, presentation(GAME, PLAYER, "Another", 600)),
            (&first, presentation(GAME, PLAYER, "Example", 601)),
            (
                &renew,
                presentation(GAME, "otherJoin_0123456789", "Example", 600),
            ),
        ] {
            w.force(
                "POST /v1/account/presentation",
                Answer::new(200, bad.to_string()),
            );
            assert_eq!(ask(&a, "a", req), FAILED, "{bad}");
        }
        w.force(
            "POST /v1/account/presentation",
            Answer::new(404, r#"{"error":"unknown_game"}"#),
        );
        assert_eq!(ask(&a, "a", &first), FAILED);
    }

    /// A reply that arrives after a sign-out or switch never reaches the game:
    /// `null` for the account, a failed call for the rest.
    #[test]
    fn a_reply_after_sign_out_or_switch_is_dropped() {
        let present =
            json!({"op": "presentation", "version": 1, "game": GAME, "character": "Example"});
        let cases = [
            (
                "/v1/account/grant",
                "POST /v1/account/grant",
                grant(&device(0)).to_string(),
                json!({"op": "grant", "version": 1}),
                "null",
            ),
            (
                "/v1/account/presentation",
                "POST /v1/account/presentation",
                presentation(GAME, PLAYER, "Example", 600).to_string(),
                present,
                FAILED,
            ),
            (
                "/v1/account/games",
                "POST /v1/account/games",
                json!({"game": GAME, "expires_at": T}).to_string(),
                json!({"op": "game_open", "version": 1}),
                FAILED,
            ),
        ];
        for switch in [false, true] {
            for (path, route, reply, req, want) in &cases {
                let w = World::new();
                let account = Arc::new(w.account("a"));
                w.force(route, Answer::new(200, reply.clone()));
                let (entered, release) = w.hold(path);
                let (a, body) = (Arc::clone(&account), req.to_string());
                let asked = std::thread::spawn(move || answer(&a, "a", body.as_bytes()));
                entered.recv_timeout(Duration::from_secs(30)).unwrap();
                account.sign_out().unwrap();
                if switch {
                    account.sign_in().unwrap();
                }
                release.send(()).unwrap();
                assert_eq!(asked.join().unwrap(), *want, "{path} switch={switch}");
                assert_eq!(w.mock.hits(path).len(), 1);
            }
        }
    }

    /// One request and its reply over the real local pipe, from outside. As the
    /// game does, it waits out a pipe that is busy between two connections.
    #[cfg(windows)]
    pub(crate) fn over_pipe(name: &str, request: &[u8]) -> std::io::Result<Vec<u8>> {
        use std::io::{Read, Write};
        const BUSY: Option<i32> = Some(windows_sys::Win32::Foundation::ERROR_PIPE_BUSY as i32);
        let end = std::time::Instant::now() + Duration::from_secs(5);
        let mut pipe = loop {
            let opened = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(format!(r"\\.\pipe\{name}"));
            match opened {
                Err(e) if e.raw_os_error() == BUSY && std::time::Instant::now() < end => {
                    std::thread::sleep(Duration::from_millis(5));
                }
                done => break done?,
            }
        };
        pipe.write_all(request)?;
        let mut reply = vec![0u8; 16 * 1024];
        let n = pipe.read(&mut reply)?;
        reply.truncate(n);
        Ok(reply)
    }

    #[cfg(windows)]
    #[test]
    fn the_pipe_answers_one_request_per_connection_until_dropped() {
        let w = World::new();
        let account = Arc::new(w.account("a"));
        let c = Companion::start(Arc::clone(&account), "a").unwrap();
        let name = c.name().to_owned();
        let suffix = name.strip_prefix("pd2r-presentation-").unwrap();
        assert!((16..=64).contains(&suffix.len()) && token(suffix));
        // The same name again is refused: a pipe is never shared.
        assert!(pipe::serve(&name, (1, 1), Arc::default(), |_| String::new()).is_err());
        // As large as a grant may be: the pipe passes it whole.
        let mut full = grant(&device(0));
        let looks = (10..26).map(|i| json!({"id": format!("{}{i}", "l".repeat(30)), "until": T}));
        full["looks"] = looks.collect();
        assert!(full.to_string().len() > 1024);
        w.force("POST /v1/account/grant", Answer::new(200, full.to_string()));
        let got = over_pipe(&name, br#"{"op":"grant","version":1}"#).unwrap();
        assert_eq!(serde_json::from_slice::<Value>(&got).unwrap(), full);
        // A second connection works too; an oversized request gets no reply.
        assert_eq!(
            over_pipe(&name, b"{").unwrap(),
            br#"{"error":"bad_request"}"#
        );
        assert!(over_pipe(&name, &[b' '; MAX_REQUEST + 1]).map_or(true, |r| r.is_empty()));
        account.sign_out().unwrap();
        assert_eq!(
            over_pipe(&name, br#"{"op":"grant","version":1}"#).unwrap(),
            b"null"
        );
        drop(c);
        assert!(over_pipe(&name, br#"{"op":"grant","version":1}"#).is_err());
    }
}

//! Optional global Project account sign-in (#327).
//!
//! Standard play never needs an account. Sign-in runs through Discord in the
//! system browser, against the project identity service's HTTPS contract:
//! a PKCE S256 verifier stays in this process, the browser comes back to a
//! one-time `127.0.0.1:<port>/callback` listener with a one-use code and the
//! exact state, and the code is exchanged natively for a device session. The
//! session's refresh token is kept DPAPI-sealed ([`store`]); access tokens live
//! only in memory. No token, code, state or verifier ever reaches the webview,
//! a URL the webview sees, an error message or a log.
//!
//! Alpha League eligibility (`GET /v1/projects/{project}/access`) is a separate question:
//! not being eligible, or the service being down, never signs the player out.
//! Only the service refusing the session itself (revoked, rotated away) does.
//!
//! The service URL is fixed at build time (`PROJECT_ACCOUNT_URL`, a public
//! HTTPS URL); a build without it has no sign-in. Tests and the staging fixture
//! use [`Service::with_tls`], which adds trust roots but never disables
//! certificate verification.

pub mod companion;
pub mod device;
pub mod grant;
pub mod loopback;
mod notices;
mod revoke;
pub mod store;
#[cfg(test)]
pub(crate) mod tests;
pub mod whispers;

use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, TryLockError};
use std::time::{Duration, Instant};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use ureq::tls::TlsConfig;

use crate::alpha::LEAGUE;
use crate::contract::{ErrorCode, LauncherError};
pub use device::{CngKey, DeviceKey, DEVICE_KEY};
pub use loopback::Callback;
pub use store::{DpapiFile, SecretStore};

/// The build-time service base URL, e.g. `https://<host>`; unset means no sign-in.
pub const SERVICE_URL: Option<&str> = option_env!("PROJECT_ACCOUNT_URL");

/// The only page the browser is sent to: Discord's OAuth2 authorization endpoint.
const AUTHORIZE_HOST: &str = "discord.com";
const AUTHORIZE_PATH: &str = "/oauth2/authorize";

/// The service's state lifetime: a sign-in left open longer cannot finish.
const SIGN_IN_TIMEOUT: Duration = Duration::from_secs(10 * 60);
/// Access tokens are renewed this long before they expire.
const RENEW_MARGIN: Duration = Duration::from_secs(60);
const REPLY_LIMIT: u64 = 64 * 1024;
/// Alpha snapshot replies (#329): a whole profile, at most 8 MiB of files in base64
/// plus JSON, under the service's 12 MiB snapshot body limit. Only
/// [`Account::send_as`] with [`Limit::Snapshot`] reads this much.
pub const SNAPSHOT_LIMIT: u64 = 12 * 1024 * 1024;
/// The pinned challenge catalog's raw bytes (#382), PD2R `CatalogCap`.
pub const CATALOG_LIMIT: u64 = 256 * 1024;
/// A chat sync (#430): 50 whispers, 50 global messages and the notices, every
/// character escaped.
const CHAT_LIMIT: u64 = 512 * 1024;
const TOKEN_LIMIT: usize = 4096;

/// What the frontend may know about sign-in: never a token.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum AccountStatus {
    /// This build has no account service; Standard play is unaffected.
    Unavailable,
    SignedOut,
    SigningIn,
    /// A stored device session; whether the service still accepts it shows on use.
    SignedIn {
        account_id: String,
        /// The Discord name to show (#375); presentation only, never an identity.
        #[serde(skip_serializing_if = "Option::is_none")]
        display_name: Option<String>,
    },
}

/// The Alpha role check, separate from the global sign-in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum AlphaAccess {
    SignedOut,
    Eligible,
    NotEligible,
    /// The service could not answer; the session is kept. Callers deny Alpha.
    Unavailable {
        retry_after: Option<u64>,
    },
}

/// A service reply handed to callers of [`Account::send`].
#[derive(Debug)]
pub struct Reply {
    pub status: u16,
    pub retry_after: Option<u64>,
    pub body: Vec<u8>,
}

/// How many reply bytes [`Account::send_as`] reads before refusing the reply.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Limit {
    /// The ordinary 64 KiB JSON limit.
    Json,
    /// [`SNAPSHOT_LIMIT`], for Alpha snapshot routes only.
    Snapshot,
    /// [`CATALOG_LIMIT`], for the Alpha challenge catalog only.
    Catalog,
    /// 512 KiB, for a chat sync only.
    Chat,
}

/// HTTP methods [`Account::send`] allows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method {
    Get,
    Post,
    Put,
    Delete,
}

fn err(code: ErrorCode, message: &str) -> LauncherError {
    LauncherError::new(code, message)
}

fn unavailable() -> LauncherError {
    err(
        ErrorCode::AccountUnavailable,
        "the account service did not answer",
    )
}

/// The native HTTPS client for the account service. It takes no host from the
/// frontend, follows no redirect and puts tokens only in headers and bodies.
#[derive(Clone)]
pub struct Service {
    base: String,
    agent: ureq::Agent,
}

impl Service {
    /// The build-time service, trusting the bundled WebPKI roots; `None` when the
    /// build has none or it is not a public HTTPS URL.
    pub fn production() -> Option<Self> {
        let (url, _) =
            crate::catalog::public_https_host("account service", SERVICE_URL?.to_owned()).ok()?;
        Some(Self::build(url, TlsConfig::default()))
    }

    /// A service with its own trust roots, for the local TLS fixture (tests and the
    /// #330 staging rehearsal): it accepts `https://127.0.0.1:<port>`, still verifies
    /// the certificate against `tls`, and is never built by the shipped launcher.
    #[doc(hidden)]
    pub fn with_tls(base: &str, tls: TlsConfig) -> Result<Self, LauncherError> {
        let ok = base.strip_prefix("https://").is_some_and(|rest| {
            !rest.is_empty()
                && !rest.contains(['/', '?', '#', '@'])
                && !rest.contains(char::is_whitespace)
        });
        if !ok {
            return Err(err(
                ErrorCode::InvalidRequest,
                "service URL must be https://host[:port]",
            ));
        }
        Ok(Self::build(base.to_owned(), tls))
    }

    fn build(base: String, tls: TlsConfig) -> Self {
        let agent = ureq::Agent::config_builder()
            .https_only(true)
            .max_redirects(0)
            .http_status_as_error(false)
            .timeout_connect(Some(Duration::from_secs(15)))
            .timeout_global(Some(Duration::from_secs(30)))
            .tls_config(tls)
            .build()
            .into();
        Self {
            base: base.trim_end_matches('/').to_owned(),
            agent,
        }
    }

    /// One request; transport failures are [`ErrorCode::AccountUnavailable`] and
    /// carry no URL, header or body.
    fn call(
        &self,
        method: Method,
        path: &str,
        bearer: Option<&str>,
        body: Option<&Value>,
        limit: u64,
    ) -> Result<Reply, LauncherError> {
        let method = match method {
            Method::Get => "GET",
            Method::Post => "POST",
            Method::Put => "PUT",
            Method::Delete => "DELETE",
        };
        let mut request = ureq::http::Request::builder()
            .method(method)
            .uri(format!("{}{path}", self.base))
            .header("Accept", "application/json");
        if let Some(token) = bearer {
            request = request.header("Authorization", format!("Bearer {token}"));
        }
        let bytes = match body {
            Some(v) => {
                request = request.header("Content-Type", "application/json");
                serde_json::to_vec(v).map_err(|_| err(ErrorCode::Internal, "request encoding"))?
            }
            None => Vec::new(),
        };
        let request = request
            .body(bytes)
            .map_err(|_| err(ErrorCode::Internal, "request building"))?;
        let mut response = self.agent.run(request).map_err(|_| unavailable())?;
        let retry_after = response
            .headers()
            .get("Retry-After")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.trim().parse().ok());
        let status = response.status().as_u16();
        let body = response
            .body_mut()
            .with_config()
            .limit(limit)
            .read_to_vec()
            .map_err(|_| unavailable())?;
        Ok(Reply {
            status,
            retry_after,
            body,
        })
    }

    /// An `/v1/auth/*` call: 2xx parses as `T`, 400/401/403 is a refusal, anything
    /// else (outage, 503, redirect) is unavailable.
    fn auth<T: for<'de> Deserialize<'de>>(
        &self,
        path: &str,
        body: Value,
    ) -> Result<T, LauncherError> {
        let reply = self.call(Method::Post, path, None, Some(&body), REPLY_LIMIT)?;
        match reply.status {
            200..=299 => serde_json::from_slice(&reply.body).map_err(|_| unavailable()),
            400 | 401 | 403 => Err(err(
                ErrorCode::SignInRefused,
                "the account service refused the request",
            )),
            _ => Err(unavailable()),
        }
    }
}

/// A PKCE verifier: 64 unreserved characters from 48 random bytes (RFC 7636 §4.1).
fn verifier() -> Result<String, LauncherError> {
    let mut bytes = [0u8; 48];
    getrandom::fill(&mut bytes).map_err(|_| err(ErrorCode::Internal, "no system randomness"))?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

/// The S256 challenge: BASE64URL(SHA-256(verifier)) without padding (RFC 7636 §4.2).
fn challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

/// Opaque values from the service: bounded, printable, no spaces.
fn opaque(value: &str) -> bool {
    !value.is_empty() && value.len() <= TOKEN_LIMIT && value.bytes().all(|b| b.is_ascii_graphic())
}

/// The browser may be sent only to Discord's HTTPS authorization page.
fn authorize_url_ok(url: &str) -> bool {
    match crate::catalog::public_https_host("authorization URL", url.to_owned()) {
        Ok((_, host)) => {
            host == AUTHORIZE_HOST
                && url[format!("https://{host}").len()..]
                    .split(['?', '#'])
                    .next()
                    .is_some_and(|path| path == AUTHORIZE_PATH)
        }
        Err(_) => false,
    }
}

#[derive(Deserialize)]
struct Started {
    authorization_url: String,
    state: String,
}

#[derive(Deserialize)]
struct Tokens {
    account_id: String,
    access_token: String,
    refresh_token: String,
    expires_in: u64,
    #[serde(default)]
    display_name: Option<String>,
}

/// A display name fit to show on one line (#375): trimmed, 1–32 characters, no
/// control, bidi or line-break characters, something visible, and not the account id.
/// Anything else is `None`, and the launcher shows "Signed in".
fn shown_name(name: Option<String>, account_id: &str) -> Option<String> {
    let name = name?.trim().to_owned();
    let banned = |c: char| {
        c.is_control()
            || matches!(c, '\u{200E}' | '\u{200F}' | '\u{2028}'..='\u{202E}' | '\u{2066}'..='\u{2069}')
    };
    let invisible = |c: char| {
        c.is_whitespace()
            || matches!(c, '\u{00AD}' | '\u{034F}' | '\u{115F}' | '\u{1160}' | '\u{180E}' | '\u{200B}'..='\u{200D}' | '\u{2060}'..='\u{2064}' | '\u{2800}' | '\u{3164}' | '\u{FEFF}' | '\u{FFA0}')
    };
    let ok = (1..=32).contains(&name.chars().count())
        && !name.chars().any(banned)
        && !name.chars().all(invisible)
        && name != account_id;
    ok.then_some(name)
}

impl Tokens {
    fn checked(mut self) -> Result<Self, LauncherError> {
        self.display_name = shown_name(self.display_name.take(), &self.account_id);
        let ok = opaque(&self.account_id)
            && self.account_id.len() <= 64
            && opaque(&self.access_token)
            && opaque(&self.refresh_token)
            && (1..=86_400).contains(&self.expires_in);
        ok.then_some(self).ok_or_else(unavailable)
    }
}

/// What is sealed at rest: the newest refresh token and the account it belongs to.
#[derive(Serialize, Deserialize)]
struct Stored {
    account_id: String,
    refresh_token: String,
    /// Absent in sessions stored before #375.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    display_name: Option<String>,
}

/// The live device session. No `Debug`, so tokens cannot be formatted by accident.
struct Session {
    account_id: String,
    refresh_token: String,
    display_name: Option<String>,
    access: Option<(String, Instant)>,
    /// The sign-out count when it was signed in; a later sign-out ends it.
    epoch: u64,
}

impl Session {
    fn from_tokens(t: Tokens) -> Self {
        Self {
            access: Some((
                t.access_token,
                Instant::now() + Duration::from_secs(t.expires_in),
            )),
            account_id: t.account_id,
            refresh_token: t.refresh_token,
            display_name: t.display_name,
            epoch: 0,
        }
    }

    fn identity(&self) -> Identity {
        (self.account_id.clone(), self.display_name.clone())
    }

    fn stored(&self) -> Vec<u8> {
        serde_json::to_vec(&Stored {
            account_id: self.account_id.clone(),
            refresh_token: self.refresh_token.clone(),
            display_name: self.display_name.clone(),
        })
        .expect("plain strings serialize")
    }
}

/// The account id and display name of a session.
type Identity = (String, Option<String>);

/// Opens a URL in the system browser.
pub type Browser = Box<dyn Fn(&str) -> io::Result<()> + Send + Sync>;

/// Sign-in, the device session and the authorized transport for later account
/// features (#329). One per launcher, in Tauri managed state.
pub struct Account {
    service: Option<Service>,
    store: Box<dyn SecretStore>,
    browser: Browser,
    /// Held across a refresh, so concurrent callers share one rotation.
    session: Mutex<Option<Session>>,
    pending: Mutex<Option<Arc<AtomicBool>>>,
    /// Sign-outs the service has not confirmed yet (#334).
    revocations: Arc<revoke::Revocations>,
    /// Counts ended sessions: sign-outs, and ones the service ended (#405). Held
    /// only briefly, never across a request, so a sign-out lands at once even
    /// while a renewal holds `session` (#334).
    epoch: Mutex<u64>,
    /// Who [`Account::status`] shows. Set under `epoch` with every change of who is
    /// signed in, and held only to copy it, so status never waits for a renewal (#413).
    identity: Mutex<Option<Identity>>,
    sign_in_timeout: Duration,
    /// This device's key and signed grants (#432); its lock is held across a
    /// request, and taken before `session`.
    grants: Option<Mutex<grant::Grants>>,
}

impl Account {
    /// Loads a stored session; an unreadable one counts as signed out and stays on
    /// disk until the next sign-in or sign-out replaces it. `revocations` holds the
    /// sign-outs still to send, apart from the session.
    pub fn new(
        service: Option<Service>,
        store: Box<dyn SecretStore>,
        revocations: Box<dyn SecretStore>,
        browser: Browser,
    ) -> Self {
        let revocations = Arc::new(revoke::Revocations::new(service.clone(), revocations));
        let mut session = store
            .load()
            .ok()
            .flatten()
            .and_then(|bytes| serde_json::from_slice::<Stored>(&bytes).ok())
            .filter(|s| opaque(&s.account_id) && opaque(&s.refresh_token))
            .map(|s| Session {
                display_name: shown_name(s.display_name, &s.account_id),
                account_id: s.account_id,
                refresh_token: s.refresh_token,
                access: None,
                epoch: 0,
            });
        // A crash between queueing a sign-out and removing the session file leaves
        // both: the session stays signed out.
        if session
            .as_ref()
            .is_some_and(|s| revocations.contains(&s.refresh_token))
        {
            session = None;
            let _ = store.clear();
        }
        Self {
            service,
            store,
            browser,
            identity: Mutex::new(session.as_ref().map(Session::identity)),
            session: Mutex::new(session),
            pending: Mutex::new(None),
            revocations,
            epoch: Mutex::new(0),
            sign_in_timeout: SIGN_IN_TIMEOUT,
            grants: None,
        }
    }

    /// Lets this account's games get signed grants (#432): made out to `key` and
    /// kept in `file`. Without it they get none.
    pub fn with_grants(mut self, file: PathBuf, key: Box<dyn DeviceKey>) -> Self {
        self.grants = Some(Mutex::new(grant::Grants { file, key }));
        self
    }

    #[cfg(test)]
    fn with_timeout(mut self, timeout: Duration) -> Self {
        self.sign_in_timeout = timeout;
        self
    }

    /// Starts retrying pending sign-outs in the background; nothing without a service.
    pub fn start_revocations(&self) {
        if self.service.is_some() {
            let revocations = Arc::clone(&self.revocations);
            std::thread::spawn(move || revocations.run());
        }
    }

    /// The session; one from before a sign-out that could not take it is dropped here.
    fn session(&self) -> MutexGuard<'_, Option<Session>> {
        let mut guard = self.session.lock().unwrap_or_else(|e| e.into_inner());
        let epoch = *self.epoch();
        if guard.as_ref().is_some_and(|s| s.epoch != epoch) {
            *guard = None;
        }
        guard
    }

    fn epoch(&self) -> MutexGuard<'_, u64> {
        self.epoch.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn identity(&self) -> MutexGuard<'_, Option<Identity>> {
        self.identity.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// How many sessions have ended, by a sign-out or by the service; a switch
    /// needs one too. Never waits for the network, unlike `session` (a renewal
    /// holds that).
    pub(crate) fn ended_sessions(&self) -> u64 {
        *self.epoch()
    }

    fn service(&self) -> Result<&Service, LauncherError> {
        self.service.as_ref().ok_or_else(|| {
            err(
                ErrorCode::AccountUnavailable,
                "this build has no account service",
            )
        })
    }

    /// Never waits for the network: a renewal in flight still shows its session.
    pub fn status(&self) -> AccountStatus {
        let signed_in = self.identity().clone();
        self.status_of(signed_in)
    }

    fn status_of(&self, signed_in: Option<Identity>) -> AccountStatus {
        if self.service.is_none() {
            return AccountStatus::Unavailable;
        }
        if self
            .pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some()
        {
            return AccountStatus::SigningIn;
        }
        match signed_in {
            Some((account_id, display_name)) => AccountStatus::SignedIn {
                account_id,
                display_name,
            },
            None => AccountStatus::SignedOut,
        }
    }

    /// Runs the whole browser sign-in; blocks until it succeeds, is declined,
    /// cancelled ([`Account::cancel_sign_in`]) or times out.
    pub fn sign_in(&self) -> Result<AccountStatus, LauncherError> {
        let service = self.service()?;
        if self.session().is_some() {
            return Err(err(
                ErrorCode::InvalidRequest,
                "already signed in; sign out first",
            ));
        }
        // Backpressure: earlier sign-outs are never evicted, so wait for them first.
        if self.revocations.full() {
            return Err(err(
                ErrorCode::AccountUnavailable,
                "earlier sign-outs are not confirmed yet; try again later",
            ));
        }
        let cancel = {
            let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
            if pending.is_some() {
                return Err(err(
                    ErrorCode::OperationInProgress,
                    "a sign-in is already open",
                ));
            }
            pending.insert(Arc::new(AtomicBool::new(false))).clone()
        };
        let result = self.run_sign_in(service, &cancel).and_then(|session| {
            // Checked and stored under the pending lock, so a cancel or sign-out that
            // lands during the exchange is never undone by the late answer (#328).
            let pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
            if cancel.load(Ordering::SeqCst) {
                drop(pending);
                let _ = self.revocations.add(session.refresh_token);
                return Err(err(ErrorCode::Cancelled, "sign-in cancelled"));
            }
            if self.store.save(&session.stored()).is_err() {
                drop(pending);
                // An unsealed session would be lost on exit anyway; end it at the service.
                let _ = self.revocations.add(session.refresh_token);
                return Err(err(
                    ErrorCode::Internal,
                    "could not store the session securely",
                ));
            }
            let mut session = session;
            let mut current = self.session();
            let epoch = self.epoch();
            session.epoch = *epoch;
            *self.identity() = Some(session.identity());
            drop(epoch);
            *current = Some(session);
            drop(current);
            drop(pending);
            Ok(())
        });
        // Cleared only now, so no second sign-in starts before this one is stored.
        *self.pending.lock().unwrap_or_else(|e| e.into_inner()) = None;
        result.map(|()| self.status())
    }

    fn run_sign_in(
        &self,
        service: &Service,
        cancel: &AtomicBool,
    ) -> Result<Session, LauncherError> {
        let deadline = Instant::now() + self.sign_in_timeout;
        let verifier = verifier()?;
        let (listener, redirect_uri) = loopback::bind()
            .map_err(|_| err(ErrorCode::Internal, "could not open the sign-in listener"))?;
        let started: Started = service.auth(
            "/v1/auth/start",
            json!({ "code_challenge": challenge(&verifier), "redirect_uri": redirect_uri }),
        )?;
        if !opaque(&started.state) || !authorize_url_ok(&started.authorization_url) {
            return Err(err(
                ErrorCode::AccountUnavailable,
                "the account service answered an unexpected sign-in page",
            ));
        }
        if cancel.load(Ordering::SeqCst) {
            return Err(err(ErrorCode::Cancelled, "sign-in cancelled"));
        }
        (self.browser)(&started.authorization_url)
            .map_err(|_| err(ErrorCode::Internal, "could not open the system browser"))?;
        let code = match loopback::wait(listener, &started.state, cancel, deadline) {
            Ok(Callback::Code(code)) if opaque(&code) => code,
            Ok(Callback::Declined) => {
                return Err(err(ErrorCode::Cancelled, "sign-in declined at Discord"))
            }
            Ok(_) => return Err(err(ErrorCode::SignInRefused, "sign-in did not complete")),
            Err(loopback::Stop::Cancelled) => {
                return Err(err(ErrorCode::Cancelled, "sign-in cancelled"))
            }
            Err(loopback::Stop::TimedOut) => {
                return Err(err(ErrorCode::Cancelled, "sign-in timed out"))
            }
            Err(loopback::Stop::Io) => {
                return Err(err(ErrorCode::Internal, "the sign-in listener failed"))
            }
        };
        let tokens: Tokens = service.auth(
            "/v1/auth/exchange",
            json!({ "code": code, "state": started.state, "code_verifier": verifier }),
        )?;
        Ok(Session::from_tokens(tokens.checked()?))
    }

    /// Ends an open sign-in; `false` when none is open.
    pub fn cancel_sign_in(&self) -> bool {
        match &*self.pending.lock().unwrap_or_else(|e| e.into_inner()) {
            Some(flag) => {
                flag.store(true, Ordering::SeqCst);
                true
            }
            None => false,
        }
    }

    /// Device-local sign-out: forgets this device's session at once and queues
    /// `logout`, which is retried in the background until the service confirms it
    /// (#334). Other devices keep theirs; no network call happens here.
    pub fn sign_out(&self) -> Result<AccountStatus, LauncherError> {
        // An open sign-in ends too, so its late answer cannot sign this device back in.
        self.cancel_sign_in();
        let mut epoch = self.epoch();
        *epoch += 1;
        *self.identity() = None;
        // Never waits for a renewal in flight: that one sees the new epoch and
        // queues the token it ends with. The sealed one is queued here meanwhile.
        let token = match self.session.try_lock() {
            Ok(mut guard) => guard.take().map(|s| s.refresh_token),
            Err(TryLockError::Poisoned(e)) => e.into_inner().take().map(|s| s.refresh_token),
            Err(TryLockError::WouldBlock) => self
                .store
                .load()
                .ok()
                .flatten()
                .and_then(|b| serde_json::from_slice::<Stored>(&b).ok())
                .map(|s| s.refresh_token),
        };
        // Queued before the session file goes, so no crash can lose it (see `new`).
        // A failed write still signs out here; the worker keeps it and writes again.
        if let (Some(token), Some(_)) = (token, &self.service) {
            let _ = self.revocations.add(token);
        }
        let cleared = self.store.clear();
        drop(epoch);
        cleared.map_err(|_| err(ErrorCode::Internal, "could not remove the stored session"))?;
        Ok(self.status_of(None))
    }

    /// Runs `f` only while `account_id` is signed in, holding the session and then
    /// the epoch lock until it returns (the order a renewal takes them), so no
    /// sign-out, sign-in (a switch) or renewal lands in between (#330: the Alpha
    /// profile handoff). A sign-out only takes `epoch` (#334), so holding `session`
    /// alone would not stop it. Anyone else, or no one, is
    /// [`ErrorCode::NotSignedIn`] and `f` never runs. `f` must be local (no network:
    /// a sign-out waits for it) and must not call this `Account`.
    pub fn while_signed_in_as<T>(
        &self,
        account_id: &str,
        f: impl FnOnce() -> Result<T, LauncherError>,
    ) -> Result<T, LauncherError> {
        // An unconfigured build never hands off, even with a leftover session file.
        self.service()?;
        let guard = self.session();
        let epoch = self.epoch();
        // Re-checked under `epoch`: a sign-out may have landed after `session()` looked.
        if guard
            .as_ref()
            .is_none_or(|s| s.account_id != account_id || s.epoch != *epoch)
        {
            return Err(err(
                ErrorCode::NotSignedIn,
                "the signed-in account changed; sign in again",
            ));
        }
        let out = f();
        drop(guard);
        drop(epoch);
        out
    }

    /// A live access token. Renews it when it is missing, near expiry or equal to
    /// `stale` (the one a request was just refused with). The session lock is held
    /// across the renewal, so concurrent callers wait and reuse its result.
    /// `expect` binds the token to one account: another signed-in account is
    /// [`ErrorCode::NotSignedIn`], checked under the same lock that hands out the token.
    fn access_token(
        &self,
        stale: Option<&str>,
        expect: Option<&str>,
    ) -> Result<String, LauncherError> {
        let service = self.service()?;
        let mut guard = self.session();
        let session = guard
            .as_mut()
            .filter(|s| expect.is_none_or(|a| a == s.account_id))
            .ok_or_else(|| err(ErrorCode::NotSignedIn, "not signed in"))?;
        if let Some((token, until)) = &session.access {
            if Some(token.as_str()) != stale && Instant::now() + RENEW_MARGIN < *until {
                return Ok(token.clone());
            }
        }
        let renewed = service
            .auth::<Tokens>(
                "/v1/auth/refresh",
                json!({ "refresh_token": session.refresh_token }),
            )
            .and_then(Tokens::checked);
        match renewed {
            Ok(tokens) => {
                let next = Session::from_tokens(tokens);
                let token = next
                    .access
                    .as_ref()
                    .map(|(t, _)| t.clone())
                    .unwrap_or_default();
                // Keep only the newest refresh token; the old one is retired at the service.
                let epoch = self.epoch();
                if *epoch != session.epoch {
                    // Signed out during the renewal: the new token is never kept.
                    let _ = self.revocations.add(next.refresh_token);
                    *guard = None;
                    return Err(err(ErrorCode::NotSignedIn, "signed out"));
                }
                let saved = self.store.save(&next.stored());
                *self.identity() = Some(next.identity());
                drop(epoch);
                *session = Session {
                    epoch: session.epoch,
                    ..next
                };
                saved
                    .map_err(|_| err(ErrorCode::Internal, "could not store the renewed session"))?;
                Ok(token)
            }
            Err(e) if e.code == ErrorCode::SignInRefused => {
                // The service ended this session (revoked, signed out elsewhere, rotated away).
                let mut epoch = self.epoch();
                if *epoch == session.epoch {
                    let _ = self.store.clear();
                    *epoch += 1;
                    *self.identity() = None;
                }
                drop(epoch);
                *guard = None;
                Err(err(
                    ErrorCode::NotSignedIn,
                    "the session ended; sign in again",
                ))
            }
            Err(e) => {
                let epoch = self.epoch();
                if *epoch != session.epoch {
                    // Signed out during a failed renewal: the old token may still be live.
                    let _ = self.revocations.add(session.refresh_token.clone());
                    drop(epoch);
                    *guard = None;
                    return Err(err(ErrorCode::NotSignedIn, "signed out"));
                }
                Err(e)
            }
        }
    }

    /// The authorized transport for account features (#329): sends `body` to
    /// `path` (`/v1/...`, never `/v1/auth/...`) on the build-time service with the
    /// session's bearer token, renewing once on 401. Any other status is returned.
    pub fn send(
        &self,
        method: Method,
        path: &str,
        body: Option<&Value>,
    ) -> Result<Reply, LauncherError> {
        self.send_inner(None, method, path, body, REPLY_LIMIT)
    }

    /// [`Account::send`] only as `account_id`: if another account (or none) is
    /// signed in, also after a renewal, nothing is sent and it is
    /// [`ErrorCode::NotSignedIn`]. So a pending Alpha upload is never sent as
    /// someone else. [`Limit::Snapshot`] reads up to [`SNAPSHOT_LIMIT`] and
    /// [`Limit::Catalog`] up to [`CATALOG_LIMIT`], only on the League project's routes;
    /// sign-in routes keep their own limit.
    pub fn send_as(
        &self,
        account_id: &str,
        method: Method,
        path: &str,
        body: Option<&Value>,
        limit: Limit,
    ) -> Result<Reply, LauncherError> {
        let limit = match limit {
            Limit::Json => REPLY_LIMIT,
            _ if !path.starts_with(&LEAGUE.route("")) => {
                return Err(err(ErrorCode::InvalidRequest, "not a League route"));
            }
            Limit::Snapshot => SNAPSHOT_LIMIT,
            Limit::Chat => CHAT_LIMIT,
            // ureq refuses a body that reaches its limit; the cap itself is allowed.
            Limit::Catalog => CATALOG_LIMIT + 1,
        };
        self.send_inner(Some(account_id), method, path, body, limit)
    }

    fn send_inner(
        &self,
        expect: Option<&str>,
        method: Method,
        path: &str,
        body: Option<&Value>,
        limit: u64,
    ) -> Result<Reply, LauncherError> {
        let safe = path.starts_with("/v1/")
            && !path.starts_with("/v1/auth/")
            && path.split('/').all(|seg| seg != "." && seg != "..")
            && !path.contains("//")
            && path
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"/-_.~?=&".contains(&b));
        if !safe {
            return Err(err(
                ErrorCode::InvalidRequest,
                "not an account service path",
            ));
        }
        let service = self.service()?;
        let token = self.access_token(None, expect)?;
        let reply = service.call(method, path, Some(&token), body, limit)?;
        if reply.status != 401 {
            return Ok(reply);
        }
        let token = self.access_token(Some(&token), expect)?;
        service.call(method, path, Some(&token), body, limit)
    }

    /// `GET /v1/projects/{project}/standings`, the one credential-free call (#329): the same
    /// build-time service and trust roots, but no bearer, cookie, renewal or
    /// sign-in state, so it works signed out and never touches the session.
    pub fn public_standings(&self) -> Result<Reply, LauncherError> {
        self.service()?.call(
            Method::Get,
            &LEAGUE.route("standings"),
            None,
            None,
            REPLY_LIMIT,
        )
    }

    /// The Alpha Tester role check. Never changes the global sign-in except when the
    /// service refuses the session itself.
    pub fn alpha_access(&self) -> AlphaAccess {
        let reply = match self.send(Method::Get, &LEAGUE.route("access"), None) {
            Ok(reply) => reply,
            Err(e) if e.code == ErrorCode::NotSignedIn || self.service.is_none() => {
                return AlphaAccess::SignedOut
            }
            Err(_) => return AlphaAccess::Unavailable { retry_after: None },
        };
        #[derive(Deserialize)]
        struct Access {
            eligible: bool,
        }
        match (reply.status, serde_json::from_slice::<Access>(&reply.body)) {
            (200, Ok(Access { eligible: true })) => AlphaAccess::Eligible,
            (200, Ok(Access { eligible: false })) => AlphaAccess::NotEligible,
            _ => AlphaAccess::Unavailable {
                retry_after: reply.retry_after,
            },
        }
    }
}

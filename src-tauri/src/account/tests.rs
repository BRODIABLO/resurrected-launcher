//! Offline tests: a disposable local HTTPS mock of the identity service, an
//! in-memory secret store and a fake browser. No real Discord or service call.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::AtomicUsize;
use std::sync::Barrier;

use rustls::pki_types::{CertificateDer, PrivatePkcs8KeyDer};
use ureq::tls::{Certificate, RootCerts};

use super::*;

/// One parsed request to the mock.
#[derive(Clone, Debug)]
pub(crate) struct Hit {
    pub(crate) method: String,
    pub(crate) path: String,
    pub(crate) auth: Option<String>,
    pub(crate) cookie: Option<String>,
    pub(crate) body: Value,
}

/// A mock reply. `declared_len` longer than `body` sends a truncated body.
pub(crate) struct Answer {
    pub(crate) status: u16,
    pub(crate) body: String,
    pub(crate) retry_after: Option<u64>,
    pub(crate) declared_len: Option<usize>,
}

impl Answer {
    pub(crate) fn new(status: u16, body: impl Into<String>) -> Self {
        Self {
            status,
            body: body.into(),
            retry_after: None,
            declared_len: None,
        }
    }
}

type Handler = dyn Fn(&Hit) -> Answer + Send + Sync;

/// The mock service: `handler(hit) -> (status, json body)`.
pub(crate) struct Mock {
    base: String,
    cert: Vec<u8>,
    hits: Arc<Mutex<Vec<Hit>>>,
}

impl Mock {
    fn serve(handler: impl Fn(&Hit) -> (u16, String) + Send + Sync + 'static) -> Self {
        Self::serve_with(move |hit| {
            let (status, body) = handler(hit);
            Answer {
                retry_after: matches!(status, 429 | 503).then_some(7),
                ..Answer::new(status, body)
            }
        })
    }

    /// Serves `handler`'s full [`Answer`]s (the Alpha sync tests, #329).
    pub(crate) fn serve_with(handler: impl Fn(&Hit) -> Answer + Send + Sync + 'static) -> Self {
        let handler: Arc<Handler> = Arc::new(handler);
        let key = rcgen::generate_simple_self_signed(vec!["127.0.0.1".to_owned()]).unwrap();
        let cert = key.cert.der().to_vec();
        let config = Arc::new(
            rustls::ServerConfig::builder_with_provider(Arc::new(
                rustls::crypto::ring::default_provider(),
            ))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(
                vec![CertificateDer::from(cert.clone())],
                PrivatePkcs8KeyDer::from(key.signing_key.serialize_der()).into(),
            )
            .unwrap(),
        );
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!(
            "https://127.0.0.1:{}",
            listener.local_addr().unwrap().port()
        );
        let hits = Arc::new(Mutex::new(Vec::new()));
        let hits2 = hits.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let (config, handler, hits) = (config.clone(), handler.clone(), hits2.clone());
                std::thread::spawn(move || {
                    let conn = rustls::ServerConnection::new(config).unwrap();
                    let mut tls = rustls::StreamOwned::new(conn, stream);
                    let mut reader = BufReader::new(&mut tls);
                    let mut line = String::new();
                    if reader.read_line(&mut line).is_err() {
                        return;
                    }
                    let mut parts = line.split(' ');
                    let method = parts.next().unwrap_or("").to_owned();
                    let path = parts.next().unwrap_or("").to_owned();
                    let mut headers = HashMap::new();
                    loop {
                        let mut h = String::new();
                        match reader.read_line(&mut h) {
                            Ok(0) | Err(_) => return,
                            Ok(_) if h == "\r\n" => break,
                            Ok(_) => {
                                if let Some((k, v)) = h.split_once(':') {
                                    headers.insert(k.to_ascii_lowercase(), v.trim().to_owned());
                                }
                            }
                        }
                    }
                    let len = headers
                        .get("content-length")
                        .and_then(|v| v.parse().ok())
                        .unwrap_or(0);
                    let mut body = vec![0; len];
                    if reader.read_exact(&mut body).is_err() {
                        return;
                    }
                    let hit = Hit {
                        method,
                        path,
                        auth: headers.get("authorization").cloned(),
                        cookie: headers.get("cookie").cloned(),
                        body: serde_json::from_slice(&body).unwrap_or(Value::Null),
                    };
                    hits.lock().unwrap().push(hit.clone());
                    let answer = handler(&hit);
                    let (status, text) = (answer.status, &answer.body);
                    let extra = answer
                        .retry_after
                        .map(|s| format!("Retry-After: {s}\r\n"))
                        .unwrap_or_default();
                    if status == 0 {
                        return; // the request arrived, the answer is lost
                    }
                    let _ = write!(
                        tls,
                        "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{text}",
                        answer.declared_len.unwrap_or(text.len())
                    );
                    tls.conn.send_close_notify();
                    let _ = tls.flush();
                });
            }
        });
        Self { base, cert, hits }
    }

    pub(crate) fn service(&self) -> Service {
        let root = Certificate::from_der(&self.cert).to_owned();
        let tls = TlsConfig::builder()
            .root_certs(RootCerts::new_with_certs(&[root]))
            .build();
        Service::with_tls(&self.base, tls).unwrap()
    }

    pub(crate) fn hits(&self, path: &str) -> Vec<Hit> {
        self.hits
            .lock()
            .unwrap()
            .iter()
            .filter(|h| h.path == path)
            .cloned()
            .collect()
    }
}

/// An in-memory store, isolated from the launcher's real credentials.
#[derive(Clone, Default)]
pub(crate) struct Memory(Arc<Mutex<Option<Vec<u8>>>>, Arc<AtomicBool>);

impl Memory {
    /// A store already holding `account_id`'s device session with `refresh_token`.
    pub(crate) fn signed_in(account_id: &str, refresh_token: &str) -> Self {
        let m = Self::default();
        *m.0.lock().unwrap() = Some(
            serde_json::to_vec(&Stored {
                account_id: account_id.to_owned(),
                refresh_token: refresh_token.to_owned(),
                display_name: None,
            })
            .unwrap(),
        );
        m
    }
}

impl Memory {
    fn stored(&self) -> Option<Stored> {
        self.0
            .lock()
            .unwrap()
            .as_ref()
            .map(|b| serde_json::from_slice(b).unwrap())
    }
}

impl SecretStore for Memory {
    fn load(&self) -> io::Result<Option<Vec<u8>>> {
        Ok(self.0.lock().unwrap().clone())
    }
    fn save(&self, secret: &[u8]) -> io::Result<()> {
        if self.1.load(Ordering::SeqCst) {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        *self.0.lock().unwrap() = Some(secret.to_vec());
        Ok(())
    }
    fn clear(&self) -> io::Result<()> {
        *self.0.lock().unwrap() = None;
        Ok(())
    }
}

/// A token reply; `extra` fields (such as `display_name`) are merged over the defaults.
fn tokens(n: usize, expires_in: u64, extra: &Value) -> String {
    let mut reply = json!({
        "account_id": "acct-1",
        "access_token": format!("access-{n}"),
        "refresh_token": format!("refresh-{n}"),
        "expires_in": expires_in,
    });
    for (k, v) in extra.as_object().into_iter().flatten() {
        reply[k] = v.clone();
    }
    reply.to_string()
}

/// A service implementing the identity contract. `redirect` receives the
/// loopback URI from `start`; refreshes rotate `refresh-n` to `refresh-n+1`.
fn identity(
    redirect: Arc<Mutex<String>>,
    alpha: Arc<Mutex<(u16, &'static str)>>,
    refresh_ok: Arc<AtomicBool>,
    slow_exchange: Arc<AtomicBool>,
    logout: Arc<Mutex<u16>>,
    extra: Arc<Mutex<Value>>,
) -> Mock {
    // Every exchange issues a new session; refreshes rotate the newest one.
    let n = Arc::new(AtomicUsize::new(0));
    let seen = Arc::new(Mutex::new(String::new()));
    Mock::serve(move |hit| match hit.path.as_str() {
        "/v1/auth/start" => {
            *seen.lock().unwrap() = hit.body["code_challenge"].as_str().unwrap().to_owned();
            *redirect.lock().unwrap() = hit.body["redirect_uri"].as_str().unwrap().to_owned();
            let url = "https://discord.com/oauth2/authorize?client_id=1&state=srv";
            (
                200,
                json!({ "authorization_url": url, "state": "st-1" }).to_string(),
            )
        }
        "/v1/auth/exchange" => {
            if slow_exchange.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(400));
            }
            let v = hit.body["code_verifier"].as_str().unwrap_or("");
            let ok = hit.body["code"] == "code-1"
                && hit.body["state"] == "st-1"
                && challenge(v) == *seen.lock().unwrap();
            if ok {
                (
                    200,
                    tokens(
                        n.fetch_add(1, Ordering::SeqCst) + 1,
                        900,
                        &extra.lock().unwrap(),
                    ),
                )
            } else {
                (400, "{}".into())
            }
        }
        "/v1/auth/refresh" => {
            if slow_exchange.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_secs(1));
            }
            let cur = n.load(Ordering::SeqCst);
            if refresh_ok.load(Ordering::SeqCst)
                && hit.body["refresh_token"] == format!("refresh-{cur}")
            {
                n.store(cur + 1, Ordering::SeqCst);
                std::thread::sleep(Duration::from_millis(100));
                (200, tokens(cur + 1, 900, &extra.lock().unwrap()))
            } else if refresh_ok.load(Ordering::SeqCst) {
                (401, "{}".into())
            } else {
                (503, "{}".into())
            }
        }
        "/v1/auth/logout" => match *logout.lock().unwrap() {
            // 1: a slow but successful answer.
            1 => {
                std::thread::sleep(Duration::from_secs(2));
                (204, String::new())
            }
            status => (status, String::new()),
        },
        "/v1/projects/pd2r/access" => {
            let (status, body) = *alpha.lock().unwrap();
            (status, body.to_owned())
        }
        _ => (404, "{}".into()),
    })
}

/// A fake system browser: checks the page and plays Discord + the backend
/// callback by sending `query` to the loopback URI.
pub(crate) fn browser(
    redirect: Arc<Mutex<String>>,
    query: &'static str,
    opened: Arc<Mutex<Vec<String>>>,
) -> Browser {
    Box::new(move |url| {
        opened.lock().unwrap().push(url.to_owned());
        let target = redirect.lock().unwrap().clone();
        if !query.is_empty() {
            std::thread::spawn(move || {
                let rest = target.strip_prefix("http://").unwrap();
                let (addr, path) = rest.split_once('/').unwrap();
                let mut s = TcpStream::connect(addr).unwrap();
                write!(s, "GET /{path}?{query} HTTP/1.1\r\nHost: {addr}\r\n\r\n").unwrap();
                let mut out = String::new();
                let _ = s.read_to_string(&mut out);
            });
        }
        Ok(())
    })
}

struct World {
    mock: Mock,
    store: Memory,
    account: Account,
    alpha: Arc<Mutex<(u16, &'static str)>>,
    refresh_ok: Arc<AtomicBool>,
    slow_exchange: Arc<AtomicBool>,
    opened: Arc<Mutex<Vec<String>>>,
    /// The sealed pending sign-outs, apart from `store`.
    revoked: Memory,
    logout: Arc<Mutex<u16>>,
    redirect: Arc<Mutex<String>>,
    /// Fields merged into every token reply, such as `display_name`.
    extra: Arc<Mutex<Value>>,
}

impl World {
    /// Another launch or device against the same service: its own stores.
    fn device(&self, store: &Memory, revoked: &Memory) -> Account {
        Account::new(
            Some(self.mock.service()),
            Box::new(store.clone()),
            Box::new(revoked.clone()),
            browser(
                self.redirect.clone(),
                "state=st-1&code=code-1",
                Arc::default(),
            ),
        )
        .with_timeout(Duration::from_secs(20))
    }

    fn logouts(&self) -> Vec<Value> {
        self.mock
            .hits("/v1/auth/logout")
            .into_iter()
            .map(|h| h.body["refresh_token"].clone())
            .collect()
    }
}

fn world(query: &'static str) -> World {
    let redirect = Arc::new(Mutex::new(String::new()));
    let alpha = Arc::new(Mutex::new((200, r#"{"eligible":true}"#)));
    let refresh_ok = Arc::new(AtomicBool::new(true));
    let slow_exchange = Arc::new(AtomicBool::new(false));
    let logout = Arc::new(Mutex::new(204));
    let extra = Arc::new(Mutex::new(json!({})));
    let mock = identity(
        redirect.clone(),
        alpha.clone(),
        refresh_ok.clone(),
        slow_exchange.clone(),
        logout.clone(),
        extra.clone(),
    );
    let (store, revoked) = (Memory::default(), Memory::default());
    let opened = Arc::new(Mutex::new(Vec::new()));
    let account = Account::new(
        Some(mock.service()),
        Box::new(store.clone()),
        Box::new(revoked.clone()),
        browser(redirect.clone(), query, opened.clone()),
    )
    .with_timeout(Duration::from_secs(20));
    World {
        mock,
        store,
        account,
        alpha,
        refresh_ok,
        slow_exchange,
        opened,
        revoked,
        logout,
        redirect,
        extra,
    }
}

fn signed_in() -> World {
    let w = world("state=st-1&code=code-1");
    w.account.sign_in().unwrap();
    w
}

#[test]
fn pkce_matches_rfc_7636_and_verifiers_are_fresh() {
    assert_eq!(
        challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
        "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
    );
    let (a, b) = (verifier().unwrap(), verifier().unwrap());
    assert_ne!(a, b);
    assert!((43..=128).contains(&a.len()));
    assert!(a
        .bytes()
        .all(|c| c.is_ascii_alphanumeric() || b"-._~".contains(&c)));
}

#[test]
fn sign_in_exchanges_the_code_with_state_and_verifier_and_seals_only_the_refresh_token() {
    let w = signed_in();
    assert_eq!(
        w.account.status(),
        AccountStatus::SignedIn {
            account_id: "acct-1".into(),
            display_name: None
        }
    );
    let start = &w.mock.hits("/v1/auth/start")[0];
    let redirect = start.body["redirect_uri"].as_str().unwrap();
    let port: u16 = redirect
        .strip_prefix("http://127.0.0.1:")
        .and_then(|r| r.strip_suffix("/callback"))
        .unwrap()
        .parse()
        .unwrap();
    assert!(port >= 1000);
    let exchange = &w.mock.hits("/v1/auth/exchange")[0];
    assert_eq!(
        (start.method.as_str(), exchange.method.as_str()),
        ("POST", "POST")
    );
    let verifier = exchange.body["code_verifier"].as_str().unwrap();
    assert_eq!(start.body["code_challenge"], challenge(verifier));
    assert_eq!(exchange.body["state"], "st-1");
    let stored = w.store.stored().unwrap();
    assert_eq!(stored.refresh_token, "refresh-1");
    assert!(
        !String::from_utf8(w.store.0.lock().unwrap().clone().unwrap())
            .unwrap()
            .contains("access-1")
    );
    // The listener is gone after the one callback.
    assert!(TcpStream::connect(
        redirect
            .trim_start_matches("http://")
            .trim_end_matches("/callback")
    )
    .is_err());
    // The browser saw only Discord's page; the status never carries a token.
    assert!(w.opened.lock().unwrap()[0].starts_with("https://discord.com/oauth2/authorize?"));
    let status = serde_json::to_string(&w.account.status()).unwrap();
    assert!(!status.contains("refresh") && !status.contains("access-"));
}

#[test]
fn stored_session_is_reused_on_the_next_launch() {
    let w = signed_in();
    let again = Account::new(
        Some(w.mock.service()),
        Box::new(w.store.clone()),
        Box::new(w.revoked.clone()),
        Box::new(|_| Ok(())),
    );
    assert!(matches!(again.status(), AccountStatus::SignedIn { .. }));
    // No access token in memory yet: the first use renews with the stored token.
    assert_eq!(again.alpha_access(), AlphaAccess::Eligible);
    assert_eq!(w.mock.hits("/v1/auth/refresh").len(), 1);
    assert_eq!(w.store.stored().unwrap().refresh_token, "refresh-2");
}

#[test]
fn declined_and_cancelled_sign_ins_store_nothing() {
    let w = world("state=st-1&error=access_denied");
    let e = w.account.sign_in().unwrap_err();
    assert_eq!(e.code, ErrorCode::Cancelled);
    assert!(w.store.stored().is_none());
    assert!(w.mock.hits("/v1/auth/exchange").is_empty());

    let w = Arc::new(world(""));
    let a = w.clone();
    let t = std::thread::spawn(move || a.account.sign_in());
    while w.account.status() != AccountStatus::SigningIn {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        w.account.sign_in().unwrap_err().code,
        ErrorCode::OperationInProgress
    );
    while w.opened.lock().unwrap().is_empty() {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(w.account.cancel_sign_in());
    assert_eq!(t.join().unwrap().unwrap_err().code, ErrorCode::Cancelled);
    assert_eq!(w.account.status(), AccountStatus::SignedOut);
    assert!(!w.account.cancel_sign_in());
}

/// A cancel or sign-out while the final exchange is in flight wins: the late
/// tokens are never stored and are ended at the service (#328).
#[test]
fn a_late_exchange_never_signs_back_in_after_cancel_or_sign_out() {
    for sign_out in [false, true] {
        let w = Arc::new(world("state=st-1&code=code-1"));
        w.slow_exchange.store(true, Ordering::SeqCst);
        let a = w.clone();
        let t = std::thread::spawn(move || a.account.sign_in());
        while w.mock.hits("/v1/auth/exchange").is_empty() {
            std::thread::sleep(Duration::from_millis(10));
        }
        if sign_out {
            w.account.sign_out().unwrap();
        } else {
            assert!(w.account.cancel_sign_in());
        }
        assert_eq!(t.join().unwrap().unwrap_err().code, ErrorCode::Cancelled);
        assert_eq!(w.account.status(), AccountStatus::SignedOut);
        assert!(w.store.stored().is_none());
        w.account.revocations.pass(revoke::now());
        assert!(w
            .mock
            .hits("/v1/auth/logout")
            .iter()
            .any(|h| h.body["refresh_token"] == "refresh-1"));
    }
}

#[test]
fn sign_in_times_out() {
    let mut w = world("state=wrong&code=code-1");
    w.account.sign_in_timeout = Duration::from_millis(500);
    let e = w.account.sign_in().unwrap_err();
    assert_eq!(
        (e.code, e.message.as_str()),
        (ErrorCode::Cancelled, "sign-in timed out")
    );
    assert!(w.store.stored().is_none());
}

#[test]
fn a_service_naming_another_page_is_never_opened() {
    for url in [
        "https://evil.example/oauth2/authorize",
        "http://discord.com/oauth2/authorize",
        "https://discord.com.evil.example/oauth2/authorize",
        "https://discord.com@evil.example/oauth2/authorize",
        "https://discord.com/oauth2/authorize/../x",
        "https://discord.com/api/other",
    ] {
        assert!(!authorize_url_ok(url), "{url}");
    }
    assert!(authorize_url_ok("https://discord.com/oauth2/authorize?a=b"));

    let opened = Arc::new(Mutex::new(Vec::new()));
    let elsewhere = "https://evil.example/";
    let mock = Mock::serve(move |_| {
        (
            200,
            json!({ "authorization_url": elsewhere, "state": "s" }).to_string(),
        )
    });
    let account = Account::new(
        Some(mock.service()),
        Box::new(Memory::default()),
        Box::new(Memory::default()),
        browser(Arc::default(), "", opened.clone()),
    );
    assert_eq!(
        account.sign_in().unwrap_err().code,
        ErrorCode::AccountUnavailable
    );
    assert!(opened.lock().unwrap().is_empty());
}

#[test]
fn concurrent_renewals_share_one_rotation() {
    let w = Arc::new(signed_in());
    // Expire the access token so every caller needs a renewal.
    w.account.session().as_mut().unwrap().access = None;
    let threads: Vec<_> = (0..4)
        .map(|_| {
            let w = w.clone();
            std::thread::spawn(move || w.account.alpha_access())
        })
        .collect();
    for t in threads {
        assert_eq!(t.join().unwrap(), AlphaAccess::Eligible);
    }
    assert_eq!(w.mock.hits("/v1/auth/refresh").len(), 1);
    assert_eq!(w.store.stored().unwrap().refresh_token, "refresh-2");
    for hit in w.mock.hits("/v1/projects/pd2r/access") {
        assert_eq!(hit.auth.as_deref(), Some("Bearer access-2"));
    }
}

#[test]
fn a_rejected_access_token_is_renewed_once() {
    let w = signed_in();
    *w.alpha.lock().unwrap() = (401, "{}");
    // Still 401 after one renewal: reported, not retried forever, session kept.
    assert!(matches!(
        w.account.alpha_access(),
        AlphaAccess::Unavailable { .. }
    ));
    assert_eq!(w.mock.hits("/v1/auth/refresh").len(), 1);
    assert_eq!(w.mock.hits("/v1/projects/pd2r/access").len(), 2);
    assert!(matches!(w.account.status(), AccountStatus::SignedIn { .. }));
}

#[test]
fn losing_alpha_or_an_outage_keeps_the_global_session() {
    let w = signed_in();
    assert_eq!(w.account.alpha_access(), AlphaAccess::Eligible);
    *w.alpha.lock().unwrap() = (200, r#"{"eligible":false}"#);
    assert_eq!(w.account.alpha_access(), AlphaAccess::NotEligible);
    *w.alpha.lock().unwrap() = (503, "{}");
    assert_eq!(
        w.account.alpha_access(),
        AlphaAccess::Unavailable {
            retry_after: Some(7)
        }
    );
    // The refresh endpoint down too: still signed in, nothing erased.
    w.account.session().as_mut().unwrap().access = None;
    w.refresh_ok.store(false, Ordering::SeqCst);
    assert!(matches!(
        w.account.alpha_access(),
        AlphaAccess::Unavailable { .. }
    ));
    assert!(matches!(w.account.status(), AccountStatus::SignedIn { .. }));
    assert_eq!(w.store.stored().unwrap().refresh_token, "refresh-1");
}

#[test]
fn a_refused_session_signs_out_locally() {
    let w = signed_in();
    // Another holder rotated the token away: the service refuses ours.
    w.account.session().as_mut().unwrap().refresh_token = "refresh-old".into();
    w.account.session().as_mut().unwrap().access = None;
    assert_eq!(w.account.alpha_access(), AlphaAccess::SignedOut);
    assert_eq!(w.account.status(), AccountStatus::SignedOut);
    assert!(w.store.stored().is_none());
}

#[test]
fn sign_out_is_device_local_and_survives_an_outage() {
    let w = signed_in();
    assert_eq!(w.account.sign_out().unwrap(), AccountStatus::SignedOut);
    assert!(w.store.stored().is_none());
    w.account.revocations.pass(revoke::now());
    assert_eq!(w.logouts(), ["refresh-1"]);
    assert!(
        w.revoked.0.lock().unwrap().is_none(),
        "confirmed: nothing kept"
    );

    // Service unreachable: the device still forgets the session.
    let store = Memory::default();
    store
        .save(br#"{"account_id":"acct-1","refresh_token":"refresh-1"}"#)
        .unwrap();
    let dead = Service::with_tls("https://127.0.0.1:1", TlsConfig::default()).unwrap();
    let revoked = Memory::default();
    let account = Account::new(
        Some(dead),
        Box::new(store.clone()),
        Box::new(revoked.clone()),
        Box::new(|_| Ok(())),
    );
    assert_eq!(account.sign_out().unwrap(), AccountStatus::SignedOut);
    assert!(store.stored().is_none());
    account.revocations.pass(revoke::now());
    assert!(revoked.0.lock().unwrap().is_some(), "kept for a retry");
}

#[test]
fn a_session_that_cannot_be_sealed_is_not_kept() {
    let w = world("state=st-1&code=code-1");
    w.store.1.store(true, Ordering::SeqCst);
    assert_eq!(w.account.sign_in().unwrap_err().code, ErrorCode::Internal);
    assert_eq!(w.account.status(), AccountStatus::SignedOut);
    w.account.revocations.pass(revoke::now());
    assert_eq!(w.mock.hits("/v1/auth/logout").len(), 1);
}

#[test]
fn send_is_limited_to_account_service_paths() {
    let w = signed_in();
    for path in [
        "/v1/auth/refresh",
        "/v2/x",
        "https://evil.example/v1/x",
        "/v1/../auth/start",
        "/v1//x",
        "/v1/a b",
    ] {
        assert_eq!(
            w.account.send(Method::Get, path, None).unwrap_err().code,
            ErrorCode::InvalidRequest,
            "{path}"
        );
    }
    let reply = w
        .account
        .send(Method::Get, "/v1/projects/pd2r/access", None)
        .unwrap();
    assert_eq!(reply.status, 200);
}

#[test]
fn without_a_service_standard_needs_no_account() {
    let account = Account::new(
        None,
        Box::new(Memory::default()),
        Box::new(Memory::default()),
        Box::new(|_| Ok(())),
    );
    assert_eq!(account.status(), AccountStatus::Unavailable);
    assert_eq!(account.launch_grant("a"), grant::NONE);
    assert_eq!(account.alpha_access(), AlphaAccess::SignedOut);
    assert_eq!(
        account.sign_in().unwrap_err().code,
        ErrorCode::AccountUnavailable
    );
    assert_eq!(account.sign_out().unwrap(), AccountStatus::Unavailable);
}

#[test]
fn service_urls_are_https_only() {
    for bad in [
        "http://127.0.0.1:1",
        "https://",
        "https://h/path",
        "https://u@h",
        "ftp://h",
    ] {
        assert!(
            Service::with_tls(bad, TlsConfig::default()).is_err(),
            "{bad}"
        );
    }
    // The shipped launcher only accepts a public HTTPS host at build time.
    assert!(crate::catalog::public_https_host("x", "https://127.0.0.1".into()).is_err());
    assert!(crate::catalog::public_https_host("x", "http://example.com".into()).is_err());
}

#[test]
fn errors_never_carry_tokens() {
    let w = signed_in();
    w.account.session().as_mut().unwrap().access = None;
    w.refresh_ok.store(false, Ordering::SeqCst);
    let e = w
        .account
        .send(Method::Get, "/v1/projects/pd2r/access", None)
        .unwrap_err();
    let text = format!("{e} {e:?}");
    assert!(
        !text.contains("refresh-") && !text.contains("access-") && !text.contains("127.0.0.1"),
        "{text}"
    );
}

#[test]
fn send_as_is_bound_to_one_account_and_snapshot_limits_to_alpha_routes() {
    let w = signed_in();
    let e = w
        .account
        .send_as(
            "acct-2",
            Method::Get,
            "/v1/projects/pd2r/access",
            None,
            Limit::Json,
        )
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::NotSignedIn);
    assert!(
        w.mock.hits("/v1/projects/pd2r/access").is_empty(),
        "nothing sent as acct-1"
    );
    let ok = w
        .account
        .send_as(
            "acct-1",
            Method::Get,
            "/v1/projects/pd2r/access",
            None,
            Limit::Json,
        )
        .unwrap();
    assert_eq!(ok.status, 200);
    let e = w
        .account
        .send_as("acct-1", Method::Get, "/v1/other", None, Limit::Snapshot)
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::InvalidRequest);
}

#[test]
fn a_handoff_runs_only_as_its_account_and_holds_off_sign_out() {
    let w = signed_in();
    let ran = AtomicBool::new(false);
    let e = w
        .account
        .while_signed_in_as("acct-2", || {
            ran.store(true, Ordering::SeqCst);
            Ok(())
        })
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::NotSignedIn);
    assert!(
        !ran.load(Ordering::SeqCst),
        "never runs for another account"
    );

    // #330 after #334: sign-out only takes `epoch`, so the handoff must hold it too.
    // The sign-out starts once the handoff is inside `f`; it must not return
    // before `f` has committed, nor clear the session file meanwhile.
    let committed = AtomicBool::new(false);
    let inside = Barrier::new(2);
    std::thread::scope(|s| {
        let out = s.spawn(|| {
            inside.wait();
            w.account.sign_out().unwrap();
            committed.load(Ordering::SeqCst)
        });
        w.account
            .while_signed_in_as("acct-1", || {
                inside.wait();
                std::thread::sleep(Duration::from_millis(200));
                assert!(!out.is_finished(), "sign-out waited");
                assert!(w.store.stored().is_some(), "session kept until committed");
                committed.store(true, Ordering::SeqCst);
                Ok(())
            })
            .unwrap();
        assert!(out.join().unwrap(), "sign-out ran after the handoff");
    });
    assert_eq!(w.account.status(), AccountStatus::SignedOut);
    assert!(w.store.stored().is_none());
    // Signed out before the handoff: nothing runs, and nothing comes back.
    let e = w
        .account
        .while_signed_in_as("acct-1", || {
            ran.store(true, Ordering::SeqCst);
            Ok(())
        })
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::NotSignedIn);
    assert!(!ran.load(Ordering::SeqCst));
    w.account.revocations.pass(revoke::now());
    assert_eq!(w.logouts(), ["refresh-1"]);
}

/// #330: a handoff queued behind a slow renewal never runs once a sign-out lands
/// during that renewal, the sign-out stays immediate, and nothing deadlocks.
#[test]
fn a_handoff_behind_a_slow_renewal_is_refused_after_a_sign_out() {
    let w = Arc::new(signed_in());
    w.account.session().as_mut().unwrap().access = None;
    w.slow_exchange.store(true, Ordering::SeqCst); // refresh answers after 1 s
    let a = w.clone();
    let renewal = std::thread::spawn(move || a.account.alpha_access());
    while w.mock.hits("/v1/auth/refresh").is_empty() {
        std::thread::sleep(Duration::from_millis(10));
    }
    let ran = Arc::new(AtomicBool::new(false));
    let (a, r) = (w.clone(), ran.clone());
    let handoff = std::thread::spawn(move || {
        a.account.while_signed_in_as("acct-1", || {
            r.store(true, Ordering::SeqCst);
            Ok(())
        })
    });
    let started = Instant::now();
    assert_eq!(w.account.sign_out().unwrap(), AccountStatus::SignedOut);
    assert!(
        started.elapsed() < Duration::from_millis(500),
        "did not wait"
    );
    assert_eq!(renewal.join().unwrap(), AlphaAccess::SignedOut);
    let e = handoff.join().unwrap().unwrap_err();
    assert_eq!(e.code, ErrorCode::NotSignedIn);
    assert!(!ran.load(Ordering::SeqCst), "never published or spawned");
    assert_eq!(w.account.status(), AccountStatus::SignedOut);
    assert!(w.store.stored().is_none(), "no stale session comes back");
}

#[test]
fn an_unconfigured_build_never_hands_off() {
    let account = Account::new(
        None,
        Box::new(Memory::signed_in("acct-1", "rt-1")),
        Box::new(Memory::default()),
        Box::new(|_| Ok(())),
    );
    let e = account
        .while_signed_in_as("acct-1", || -> Result<(), _> { unreachable!() })
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::AccountUnavailable);
}

/// #334: sign-out never touches the network; `logout` is queued apart from the
/// session and retried through outages, 429 and lost answers until confirmed.
#[test]
fn sign_out_retries_logout_through_outages_429_and_lost_answers() {
    let w = signed_in();
    *w.logout.lock().unwrap() = 503;
    w.account.sign_out().unwrap();
    assert!(
        w.logouts().is_empty(),
        "an offline service cannot block sign-out"
    );
    assert!(w.revoked.0.lock().unwrap().is_some());
    let t = revoke::now();
    w.account.revocations.pass(t); // 503, Retry-After: 7
    assert_eq!(w.logouts().len(), 1);
    w.account.revocations.pass(t + 6);
    assert_eq!(w.logouts().len(), 1, "Retry-After is honoured");
    *w.logout.lock().unwrap() = 429;
    w.account.revocations.pass(t + 7); // 429, Retry-After: 7
    w.account.revocations.pass(t + 13);
    assert_eq!(w.logouts().len(), 2);
    *w.logout.lock().unwrap() = 0; // the service may have ended it, but the answer is lost
    w.account.revocations.pass(t + 14);
    assert_eq!(w.logouts().len(), 3);
    *w.logout.lock().unwrap() = 204;
    w.account.revocations.pass(t + 14 + 119);
    assert_eq!(w.logouts().len(), 3, "third failure backs off 120 s");
    w.account.revocations.pass(t + 14 + 120);
    assert_eq!(w.logouts(), ["refresh-1"; 4]);
    assert!(w.revoked.0.lock().unwrap().is_none());
    w.account.revocations.pass(t + 100_000);
    assert_eq!(w.logouts().len(), 4, "confirmed: never sent again");
    // Only logout is retried: the retired token never renews or authorizes.
    assert!(w.mock.hits("/v1/auth/refresh").is_empty());
    assert_eq!(
        w.account
            .send(Method::Get, "/v1/projects/pd2r/access", None)
            .unwrap_err()
            .code,
        ErrorCode::NotSignedIn
    );
}

#[test]
fn retry_waits_are_bounded() {
    assert_eq!(revoke::delay(1, None), 30);
    assert_eq!(revoke::delay(2, None), 60);
    assert_eq!(revoke::delay(40, None), revoke::MAX_RETRY);
    assert_eq!(revoke::delay(u32::MAX, None), revoke::MAX_RETRY);
    assert_eq!(revoke::delay(1, Some(0)), 1);
    assert_eq!(revoke::delay(1, Some(7)), 7);
    assert_eq!(revoke::delay(1, Some(u64::MAX)), revoke::MAX_RETRY);
}

#[test]
fn an_expired_session_is_dropped_without_sending() {
    let w = signed_in();
    *w.logout.lock().unwrap() = 503;
    w.account.sign_out().unwrap();
    w.account
        .revocations
        .pass(revoke::now() + revoke::GIVE_UP + 1);
    assert!(w.logouts().is_empty());
    assert!(w.revoked.0.lock().unwrap().is_none());
}

#[test]
fn pending_sign_outs_survive_a_restart_and_never_load_as_a_session() {
    let w = signed_in();
    *w.logout.lock().unwrap() = 503;
    // A crash after the sign-out was queued but before the session file went.
    let session = w.store.0.lock().unwrap().clone();
    w.account.sign_out().unwrap();
    *w.store.0.lock().unwrap() = session;
    let again = w.device(&w.store, &w.revoked);
    assert_eq!(again.status(), AccountStatus::SignedOut);
    assert!(
        w.store.stored().is_none(),
        "the stale session file is removed"
    );
    assert_eq!(again.alpha_access(), AlphaAccess::SignedOut);
    assert!(w.mock.hits("/v1/auth/refresh").is_empty());
    // The pending file copied over the session file does not open as one either.
    *w.store.0.lock().unwrap() = w.revoked.0.lock().unwrap().clone();
    let swapped = w.device(&w.store, &Memory::default());
    assert_eq!(swapped.status(), AccountStatus::SignedOut);
    // The next launch sends it.
    *w.logout.lock().unwrap() = 204;
    again.revocations.pass(revoke::now());
    assert_eq!(w.logouts(), ["refresh-1"]);
    assert!(w.revoked.0.lock().unwrap().is_none());
}

#[test]
fn a_new_sign_in_and_other_devices_are_never_signed_out_by_a_retry() {
    let w = signed_in(); // this device: refresh-1
    let (other_store, other_revoked) = (Memory::default(), Memory::default());
    let other = w.device(&other_store, &other_revoked);
    other.sign_in().unwrap(); // another device: refresh-2
    *w.logout.lock().unwrap() = 429;
    w.account.sign_out().unwrap();
    w.account.revocations.pass(revoke::now());
    // Signed in again here while the old sign-out is still pending.
    w.account.sign_in().unwrap();
    assert_eq!(w.store.stored().unwrap().refresh_token, "refresh-3");
    *w.logout.lock().unwrap() = 204;
    w.account
        .revocations
        .pass(revoke::now() + revoke::MAX_RETRY);
    assert_eq!(w.logouts(), ["refresh-1", "refresh-1"]);
    assert!(matches!(w.account.status(), AccountStatus::SignedIn { .. }));
    assert_eq!(w.store.stored().unwrap().refresh_token, "refresh-3");
    assert!(matches!(other.status(), AccountStatus::SignedIn { .. }));
    assert_eq!(other_store.stored().unwrap().refresh_token, "refresh-2");
    assert!(other_revoked.0.lock().unwrap().is_none());
}

#[test]
fn a_slow_logout_never_holds_up_sign_in() {
    let w = Arc::new(signed_in());
    *w.logout.lock().unwrap() = 1; // answers after 2 s
    w.account.sign_out().unwrap();
    let a = w.clone();
    let t = std::thread::spawn(move || a.account.revocations.pass(revoke::now()));
    while w.logouts().is_empty() {
        std::thread::sleep(Duration::from_millis(10));
    }
    w.account.sign_in().unwrap();
    assert!(
        !t.is_finished(),
        "sign-in finished while logout was in flight"
    );
    t.join().unwrap();
    assert!(w.revoked.0.lock().unwrap().is_none());
    assert_eq!(w.store.stored().unwrap().refresh_token, "refresh-2");
}

#[test]
fn the_background_worker_sends_a_new_sign_out_at_once() {
    let w = signed_in();
    w.account.start_revocations();
    w.account.sign_out().unwrap();
    let until = Instant::now() + Duration::from_secs(10);
    while w.revoked.0.lock().unwrap().is_some() && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(w.logouts(), ["refresh-1"]);
}

/// #334: only 204 confirms. The service answers 204 even for an unknown token, so
/// any other answer is no proof and the entry survives, also across a restart.
#[test]
fn only_204_confirms_a_sign_out() {
    for status in [200, 202, 400, 401, 403] {
        let w = signed_in();
        *w.logout.lock().unwrap() = status;
        w.account.sign_out().unwrap();
        let t = revoke::now();
        w.account.revocations.pass(t);
        assert_eq!(w.logouts().len(), 1, "{status}");
        assert!(w.revoked.0.lock().unwrap().is_some(), "{status} kept");
        let again = w.device(&w.store, &w.revoked);
        assert_eq!(again.status(), AccountStatus::SignedOut);
        *w.logout.lock().unwrap() = 204;
        again.revocations.pass(t + revoke::MAX_RETRY);
        assert_eq!(w.logouts(), ["refresh-1"; 2], "{status}");
        assert!(w.revoked.0.lock().unwrap().is_none(), "{status} confirmed");
    }
}

/// #334: past the cap nothing is evicted; new sign-ins wait instead.
#[test]
fn a_full_queue_holds_new_sign_ins_and_evicts_nothing() {
    let w = signed_in(); // refresh-1
    for i in 0..revoke::MAX_PENDING {
        w.account.revocations.add(format!("old-{i}")).unwrap();
    }
    *w.logout.lock().unwrap() = 503;
    w.account.sign_out().unwrap();
    let saved: Vec<Value> =
        serde_json::from_slice(w.revoked.0.lock().unwrap().as_ref().unwrap()).unwrap();
    assert_eq!(
        saved.len(),
        revoke::MAX_PENDING + 1,
        "no live entry evicted"
    );
    let e = w.account.sign_in().unwrap_err();
    assert_eq!(e.code, ErrorCode::AccountUnavailable);
    assert_eq!(
        w.mock.hits("/v1/auth/start").len(),
        1,
        "no new session started"
    );
    let again = w.device(&w.store, &w.revoked);
    assert_eq!(
        again.revocations.len(),
        revoke::MAX_PENDING + 1,
        "all reload"
    );
    *w.logout.lock().unwrap() = 204;
    again.revocations.pass(revoke::now());
    assert_eq!(w.logouts().len(), revoke::MAX_PENDING + 1);
    assert!(w.revoked.0.lock().unwrap().is_none());
    again.sign_in().unwrap();
}

/// #334: a clock set back, also across a restart, cannot postpone a retry past
/// the cap, and the worker never sleeps longer than it.
#[test]
fn a_clock_set_back_cannot_postpone_a_retry() {
    let w = signed_in();
    *w.logout.lock().unwrap() = 503;
    w.account.sign_out().unwrap();
    let t = revoke::now();
    // Failures far in the "future" push the stored due time days ahead.
    for day in 1..=5 {
        w.account.revocations.pass(t + day * 86_400);
    }
    assert_eq!(w.logouts().len(), 5);
    let again = w.device(&w.store, &w.revoked);
    assert!(again.revocations.next_wait(t) <= revoke::MAX_RETRY);
    again.revocations.pass(t); // clamps the due time to t + MAX_RETRY
    assert_eq!(w.logouts().len(), 5);
    *w.logout.lock().unwrap() = 204;
    again.revocations.pass(t + revoke::MAX_RETRY);
    assert_eq!(w.logouts().len(), 6);
    assert!(w.revoked.0.lock().unwrap().is_none());
}

/// #334: a pending file that cannot be written still signs out at once; the entry
/// stays in memory, is retried, and the worker writes the file again soon.
#[test]
fn a_failed_queue_write_still_signs_out_and_retries() {
    let w = signed_in();
    w.revoked.1.store(true, Ordering::SeqCst);
    *w.logout.lock().unwrap() = 503;
    assert_eq!(w.account.sign_out().unwrap(), AccountStatus::SignedOut);
    assert!(w.store.stored().is_none(), "cleared locally");
    assert!(w.revoked.0.lock().unwrap().is_none());
    let t = revoke::now();
    w.account.revocations.pass(t);
    assert_eq!(w.logouts().len(), 1, "retried from memory");
    assert!(
        w.account.revocations.next_wait(t) <= 30,
        "the write is retried soon"
    );
    w.revoked.1.store(false, Ordering::SeqCst);
    w.account.revocations.pass(t + 1); // not due: only the write
    assert_eq!(w.logouts().len(), 1);
    assert!(
        w.revoked.0.lock().unwrap().is_some(),
        "written once possible"
    );
    *w.logout.lock().unwrap() = 204;
    w.account.revocations.pass(t + 7);
    assert_eq!(w.logouts().len(), 2);
    assert!(w.revoked.0.lock().unwrap().is_none());
}

/// #334: sign-out never waits for a renewal in flight; the rotated token is never
/// kept and both the old and the new one are queued for `logout`.
#[test]
fn sign_out_during_a_renewal_is_immediate_and_never_reactivates() {
    let w = Arc::new(signed_in());
    w.account.session().as_mut().unwrap().access = None;
    w.slow_exchange.store(true, Ordering::SeqCst); // refresh answers after 1 s
    let a = w.clone();
    let renewal = std::thread::spawn(move || a.account.alpha_access());
    while w.mock.hits("/v1/auth/refresh").is_empty() {
        std::thread::sleep(Duration::from_millis(10));
    }
    let started = Instant::now();
    assert_eq!(w.account.sign_out().unwrap(), AccountStatus::SignedOut);
    assert!(
        started.elapsed() < Duration::from_millis(500),
        "did not wait"
    );
    assert!(w.store.stored().is_none());
    assert_eq!(renewal.join().unwrap(), AlphaAccess::SignedOut);
    assert_eq!(w.account.status(), AccountStatus::SignedOut);
    assert!(
        w.store.stored().is_none(),
        "the rotated token is not stored"
    );
    w.account.revocations.pass(revoke::now());
    let mut sent = w.logouts();
    sent.sort_by_key(|v| v.to_string());
    assert_eq!(sent, ["refresh-1", "refresh-2"]);
    assert!(w.revoked.0.lock().unwrap().is_none());
    w.slow_exchange.store(false, Ordering::SeqCst);
    w.account.sign_in().unwrap();
    assert!(matches!(w.account.status(), AccountStatus::SignedIn { .. }));
}

/// #413: status answers at once while a renewal is held up, and shows its result after.
#[test]
fn status_never_waits_for_a_renewal() {
    let w = Arc::new(signed_in());
    w.account.session().as_mut().unwrap().access = None;
    *w.extra.lock().unwrap() = json!({ "display_name": "Bea" });
    w.slow_exchange.store(true, Ordering::SeqCst); // refresh answers after 1 s
    let a = w.clone();
    let renewal = std::thread::spawn(move || a.account.alpha_access());
    while w.mock.hits("/v1/auth/refresh").is_empty() {
        std::thread::sleep(Duration::from_millis(10));
    }
    let started = Instant::now();
    assert_eq!(shown(&w), None, "still the session being renewed");
    assert!(
        started.elapsed() < Duration::from_millis(500),
        "did not wait"
    );
    assert_eq!(renewal.join().unwrap(), AlphaAccess::Eligible);
    assert_eq!(shown(&w).as_deref(), Some("Bea"));
}

fn shown(w: &World) -> Option<String> {
    match w.account.status() {
        AccountStatus::SignedIn { display_name, .. } => display_name,
        other => panic!("not signed in: {other:?}"),
    }
}

#[test]
fn display_name_comes_from_exchange_and_refresh_and_is_sealed_with_the_session() {
    let w = world("state=st-1&code=code-1");
    *w.extra.lock().unwrap() = json!({ "display_name": " Ann <b> " });
    w.account.sign_in().unwrap();
    assert_eq!(shown(&w).as_deref(), Some("Ann <b>"));
    assert_eq!(
        w.store.stored().unwrap().display_name.as_deref(),
        Some("Ann <b>")
    );
    let status = serde_json::to_value(w.account.status()).unwrap();
    assert_eq!(status["display_name"], "Ann <b>");

    // A refresh renames; a refresh without one clears it, never keeping the old name.
    *w.extra.lock().unwrap() = json!({ "display_name": "Bea" });
    w.account.session().as_mut().unwrap().access = None;
    assert_eq!(w.account.alpha_access(), AlphaAccess::Eligible);
    assert_eq!(shown(&w).as_deref(), Some("Bea"));
    *w.extra.lock().unwrap() = json!({});
    w.account.session().as_mut().unwrap().access = None;
    assert_eq!(w.account.alpha_access(), AlphaAccess::Eligible);
    assert_eq!(shown(&w), None);
    assert_eq!(w.store.stored().unwrap().display_name, None);
    let status = serde_json::to_value(w.account.status()).unwrap();
    assert!(status.get("display_name").is_none());
}

#[test]
fn sign_out_and_another_account_never_keep_a_display_name() {
    let w = world("state=st-1&code=code-1");
    *w.extra.lock().unwrap() = json!({ "display_name": "Ann" });
    w.account.sign_in().unwrap();
    assert_eq!(shown(&w).as_deref(), Some("Ann"));
    assert_eq!(w.account.sign_out().unwrap(), AccountStatus::SignedOut);
    assert_eq!(w.account.status(), AccountStatus::SignedOut);
    *w.extra.lock().unwrap() = json!({ "account_id": "acct-2" });
    w.account.sign_in().unwrap();
    assert_eq!(
        w.account.status(),
        AccountStatus::SignedIn {
            account_id: "acct-2".into(),
            display_name: None
        }
    );
}

#[test]
fn an_old_stored_session_loads_without_a_name_and_gains_one_on_refresh() {
    let w = signed_in();
    let store = Memory::default();
    store
        .save(br#"{"account_id":"acct-1","refresh_token":"refresh-1"}"#)
        .unwrap();
    let again = w.device(&store, &Memory::default());
    assert_eq!(
        again.status(),
        AccountStatus::SignedIn {
            account_id: "acct-1".into(),
            display_name: None
        }
    );
    *w.extra.lock().unwrap() = json!({ "display_name": "Ann" });
    assert_eq!(again.alpha_access(), AlphaAccess::Eligible);
    assert!(matches!(
        again.status(),
        AccountStatus::SignedIn { display_name: Some(n), .. } if n == "Ann"
    ));
    // Reloaded from the sealed store on the next launch.
    let third = w.device(&store, &Memory::default());
    assert!(matches!(
        third.status(),
        AccountStatus::SignedIn { display_name: Some(n), .. } if n == "Ann"
    ));
}

#[test]
fn unusable_display_names_are_dropped_but_the_sign_in_stands() {
    for bad in [
        json!(""),
        json!("   "),
        json!("\u{200d}\u{3164}\u{2800}"),
        json!("a\u{2028}b"),
        json!("evil\u{202e}txt"),
        json!("line\nbreak"),
        json!("acct-1"),
        json!("x".repeat(33)),
        json!(null),
        json!(7),
    ] {
        let w = world("state=st-1&code=code-1");
        *w.extra.lock().unwrap() = json!({ "display_name": bad });
        let ok = w.account.sign_in();
        if bad.is_number() {
            // A wrong type is a malformed reply, as for any other field.
            assert!(ok.is_err(), "{bad}");
            continue;
        }
        ok.unwrap();
        assert_eq!(shown(&w), None, "{bad}");
    }
    assert_eq!(
        shown_name(Some("x".repeat(32)), "a").map(|n| n.len()),
        Some(32)
    );
    assert_eq!(
        shown_name(Some("👩\u{200d}💻 Dev".into()), "a").as_deref(),
        Some("👩\u{200d}💻 Dev")
    );
}

// The League service's contract samples (#423), `fixtures/league-service/`: its real
// answers, with invented data. `SOURCE` names the service commit they were copied from.

use crate::alpha::sync::tests::World as LeagueWorld;

/// The samples' clock: every time in them counts from here.
pub(crate) const SAMPLE_TIME: u64 = 1_767_225_600;

/// One answer of the service to one request the launcher makes.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Sample {
    /// Method and path.
    pub(crate) request: String,
    #[serde(default)]
    pub(crate) sent: Value,
    pub(crate) status: u16,
    pub(crate) retry_after: Option<u64>,
    #[serde(default)]
    pub(crate) body: Value,
    /// The whole answer where its exact bytes count.
    pub(crate) text: Option<String>,
    #[serde(skip)]
    newer: bool,
}

impl Sample {
    pub(crate) fn path(&self) -> &str {
        self.request.split_once(' ').unwrap().1
    }

    pub(crate) fn answer(&self) -> Answer {
        let mut body = self.body.clone();
        if self.newer {
            add_member(&mut body);
        }
        let body = match &self.text {
            Some(text) => text.clone(),
            None if body.is_null() => String::new(),
            None => body.to_string(),
        };
        Answer {
            retry_after: self.retry_after,
            ..Answer::new(self.status, body)
        }
    }
}

/// Adds one to every object, except the maps whose keys are data.
fn add_member(v: &mut Value) {
    match v {
        Value::Array(items) => items.iter_mut().for_each(add_member),
        Value::Object(o) => {
            for (key, v) in o.iter_mut() {
                if key != "files" && key != "facts" {
                    add_member(v);
                }
            }
            o.insert("added_later".into(), json!({ "new": [1] }));
        }
        _ => {}
    }
}

/// The samples of one file that `read` has not taken yet.
pub(crate) struct Samples(std::collections::BTreeMap<String, Sample>);

impl Samples {
    pub(crate) fn take(&mut self, name: &str) -> Sample {
        self.0
            .remove(name)
            .unwrap_or_else(|| panic!("no sample {name}"))
    }
}

fn samples_dir() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../fixtures/league-service")
}

/// Runs `read` on `file`'s samples as they are, then with members added that no
/// launcher knows (#414). `read` must take every sample, so none is forgotten.
pub(crate) fn samples(file: &str, read: impl Fn(&mut Samples)) {
    let bytes = std::fs::read(samples_dir().join(file)).unwrap();
    for newer in [false, true] {
        let mut samples = Samples(serde_json::from_slice(&bytes).unwrap());
        for (name, s) in &mut samples.0 {
            s.newer = newer;
            let refused = s.status >= 400;
            assert_eq!(s.body["error"].is_string(), refused, "{name}: a code");
        }
        read(&mut samples);
        let left: Vec<_> = samples.0.keys().collect();
        assert!(left.is_empty(), "{file}: no test reads {left:?}");
    }
}

#[test]
fn every_service_sample_file_has_a_test() {
    let mut files: Vec<_> = std::fs::read_dir(samples_dir())
        .unwrap()
        .map(|f| f.unwrap().file_name().into_string().unwrap())
        .filter(|name| name.ends_with(".json"))
        .collect();
    files.sort();
    // Read below, in `account::whispers`, and the last two in `alpha::sync`.
    assert_eq!(
        files,
        ["account.json", "market.json", "save.json", "season.json"]
    );
}

#[test]
fn the_account_service_samples_are_read() {
    samples("account.json", |s| {
        let text = |v: &Value| v.as_str().unwrap().to_owned();
        let (started, signed_in) = (s.take("sign-in-started"), s.take("signed-in"));
        let id = &text(&signed_in.body["account_id"]);
        let ann = AccountStatus::SignedIn {
            account_id: id.clone(),
            display_name: Some("Ann".into()),
        };
        let query: &'static str = format!(
            "state={}&code={}",
            text(&started.body["state"]),
            text(&signed_in.sent["code"])
        )
        .leak();
        let account = |w: &LeagueWorld, store: Memory| {
            Account::new(
                Some(w.mock.service()),
                Box::new(store),
                Box::new(Memory::default()),
                browser(w.redirect.clone(), query, Arc::default()),
            )
        };
        let sign_in = |answers: &[&Sample]| {
            let w = LeagueWorld::new();
            answers.iter().for_each(|s| w.sample(s));
            let got = account(&w, Memory::default()).sign_in();
            w.all_sent();
            (w, got.map_err(|e| e.code))
        };

        let (w, got) = sign_in(&[&started, &signed_in]);
        assert_eq!(got.as_ref(), Ok(&ann));
        let keys = |v: &Value| v.as_object().unwrap().keys().cloned().collect::<Vec<_>>();
        for s in [&started, &signed_in] {
            assert_eq!(keys(&w.mock.hits(s.path())[0].body), keys(&s.sent));
        }
        let refused = s.take("sign-in-refused");
        assert_eq!(sign_in(&[&refused]).1, Err(ErrorCode::SignInRefused));
        let limited = s.take("sign-in-rate-limited");
        assert_eq!(sign_in(&[&limited]).1, Err(ErrorCode::AccountUnavailable));
        let refused = s.take("exchange-refused");
        assert_eq!(
            sign_in(&[&started, &refused]).1,
            Err(ErrorCode::SignInRefused)
        );

        let json = |text: &str| serde_json::from_str::<Value>(text).unwrap();
        // Older launchers read these; this one asks for a signed grant (#432).
        let all = s.take("cosmetics");
        for name in ["none", "legacy", "unauthenticated"] {
            s.take(&format!("cosmetics-{name}"));
        }

        // The stored session is renewed, then ended by the service or the player.
        let stored = |w: &LeagueWorld, s: &Sample| {
            account(w, Memory::signed_in(id, &text(&s.sent["refresh_token"])))
        };
        let w = LeagueWorld::new();
        let refreshed = s.take("session-refreshed");
        let a = stored(&w, &refreshed);
        w.sample(&refreshed);
        w.sample(&all);
        let got = a.send_as(id, Method::Get, all.path(), None, Limit::Json);
        assert_eq!(got.unwrap().status, 200);
        w.all_sent();
        assert_eq!(w.mock.hits(refreshed.path())[0].body, refreshed.sent);
        assert_eq!(
            w.mock.hits(all.path())[0].auth,
            Some(format!("Bearer {}", text(&refreshed.body["access_token"])))
        );
        assert_eq!(a.status(), ann);
        let refused = s.take("refresh-refused");
        let a = stored(&w, &refused);
        w.sample(&refused);
        let got = a.send(Method::Get, all.path(), None);
        w.all_sent();
        assert_eq!(got.err().map(|e| e.code), Some(ErrorCode::NotSignedIn));
        assert_eq!(a.status(), AccountStatus::SignedOut);
        let signed_out = s.take("signed-out");
        let a = stored(&w, &signed_out);
        w.sample(&signed_out);
        a.sign_out().unwrap();
        a.revocations.pass(revoke::now());
        w.all_sent();
        assert_eq!(w.mock.hits(signed_out.path())[0].body, signed_out.sent);
        assert_eq!(a.revocations.len(), 0, "confirmed");

        // What a running game gets for its own request.
        let a = w.account(id);
        for (name, op) in [
            ("game-opened", "game_open"),
            ("presentation", "presentation"),
            ("presentation-none", "presentation"),
            ("presentation-unknown-join", "presentation"),
            ("game-closed", "game_close"),
            ("presentation-unknown-game", "presentation"),
        ] {
            let s = s.take(name);
            w.sample(&s);
            let mut ask = s.sent.clone();
            ask["op"] = json!(op);
            ask["version"] = json!(1);
            let got = companion::answer(&a, id, ask.to_string().as_bytes());
            w.all_sent();
            assert_eq!(w.mock.hits(s.path()).last().unwrap().body, s.sent);
            let want = match s.status {
                200 => s.body,
                204 => json!({}),
                _ => json!({ "error": "unavailable" }),
            };
            assert_eq!(json(&got), want, "{name}");
        }
    });
}

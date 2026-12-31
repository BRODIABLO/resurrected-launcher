//! The one-time `127.0.0.1:<port>/callback` receiver for the browser leg.

use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// What the browser brought back with the expected state.
#[derive(Debug, PartialEq, Eq)]
pub enum Callback {
    /// A one-use project code to exchange.
    Code(String),
    /// The player declined at Discord (`error=access_denied`).
    Declined,
    /// Any other `error` value.
    Failed,
}

/// Why waiting ended without a [`Callback`].
#[derive(Debug, PartialEq, Eq)]
pub enum Stop {
    Cancelled,
    TimedOut,
    Io,
}

const POLL: Duration = Duration::from_millis(50);
const READ_LIMIT: usize = 8 * 1024;

/// Binds an ephemeral port on 127.0.0.1 only, never another interface.
pub fn bind() -> io::Result<(TcpListener, String)> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let port = listener.local_addr()?.port();
    listener.set_nonblocking(true)?;
    Ok((listener, format!("http://127.0.0.1:{port}/callback")))
}

/// Serves `listener` until a `GET /callback` carries exactly `state`, then drops
/// it (one use). Other paths get 404 and a wrong or missing state 400; neither
/// ends the wait, so a stray local request cannot cancel a sign-in.
pub fn wait(
    listener: TcpListener,
    state: &str,
    cancel: &AtomicBool,
    deadline: Instant,
) -> Result<Callback, Stop> {
    loop {
        if cancel.load(Ordering::SeqCst) {
            return Err(Stop::Cancelled);
        }
        if Instant::now() >= deadline {
            return Err(Stop::TimedOut);
        }
        match listener.accept() {
            Ok((stream, _)) => {
                if let Some(callback) = serve(stream, state) {
                    return Ok(callback);
                }
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => std::thread::sleep(POLL),
            Err(_) => return Err(Stop::Io),
        }
    }
}

fn serve(mut stream: TcpStream, state: &str) -> Option<Callback> {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
    let mut head = Vec::new();
    let mut buf = [0u8; 1024];
    while !head.windows(4).any(|w| w == b"\r\n\r\n") && head.len() < READ_LIMIT {
        match stream.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => head.extend_from_slice(&buf[..n]),
        }
    }
    let line = String::from_utf8_lossy(&head);
    let line = line.lines().next().unwrap_or("");
    let target = match line.split(' ').collect::<Vec<_>>()[..] {
        ["GET", target, version] if version.starts_with("HTTP/1.") => target,
        _ => return reply(&mut stream, "400 Bad Request", "Bad request.", None),
    };
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    if path != "/callback" {
        return reply(&mut stream, "404 Not Found", "Not found.", None);
    }
    let get = |name: &str| {
        query
            .split('&')
            .filter_map(|pair| pair.split_once('='))
            .find(|(k, _)| *k == name)
            .and_then(|(_, v)| decode(v))
    };
    if get("state").as_deref() != Some(state) {
        return reply(
            &mut stream,
            "400 Bad Request",
            "This sign-in link is not for the open launcher sign-in.",
            None,
        );
    }
    let callback = match (get("error"), get("code")) {
        (Some(e), _) if e == "access_denied" => Callback::Declined,
        (Some(_), _) => Callback::Failed,
        (None, Some(code)) if !code.is_empty() => Callback::Code(code),
        _ => Callback::Failed,
    };
    let page = match callback {
        Callback::Code(_) => "Sign-in received. You can close this tab and return to the launcher.",
        Callback::Declined => "Sign-in was cancelled. You can close this tab.",
        Callback::Failed => "Sign-in did not complete. You can close this tab and try again.",
    };
    reply(&mut stream, "200 OK", page, Some(callback))
}

/// A plain page with no links, scripts or remote resources, so the code in this
/// URL is never sent on as a referrer.
fn reply(
    stream: &mut TcpStream,
    status: &str,
    text: &str,
    result: Option<Callback>,
) -> Option<Callback> {
    let body = format!(
        "<!doctype html><meta charset=\"utf-8\"><title>Project account</title><p>{text}</p>"
    );
    let _ = write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\n\
         Cache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.flush();
    result
}

/// Percent-decodes a query value (`+` is a space); `None` for malformed escapes or UTF-8.
fn decode(value: &str) -> Option<String> {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' => {
                let hex = std::str::from_utf8(bytes.get(i + 1..i + 3)?).ok()?;
                out.push(u8::from_str_radix(hex, 16).ok()?);
                i += 3;
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8(out).ok()
}

#[cfg(test)]
mod tests {
    use std::net::SocketAddr;
    use std::sync::Arc;

    use super::*;

    fn get(addr: SocketAddr, target: &str) -> String {
        let mut s = TcpStream::connect(addr).unwrap();
        write!(s, "GET {target} HTTP/1.1\r\nHost: {addr}\r\n\r\n").unwrap();
        let mut out = String::new();
        let _ = s.read_to_string(&mut out);
        out
    }

    fn run(requests: &'static [&'static str]) -> (Result<Callback, Stop>, Vec<String>, bool) {
        let (listener, uri) = bind().unwrap();
        let addr = listener.local_addr().unwrap();
        assert_eq!(uri, format!("http://127.0.0.1:{}/callback", addr.port()));
        assert!(addr.ip().is_loopback());
        let cancel = Arc::new(AtomicBool::new(false));
        let stop = cancel.clone();
        let client = std::thread::spawn(move || {
            let replies: Vec<String> = requests.iter().map(|t| get(addr, t)).collect();
            stop.store(true, Ordering::SeqCst);
            replies
        });
        let result = wait(
            listener,
            "st-1",
            &cancel,
            Instant::now() + Duration::from_secs(20),
        );
        let replies = client.join().unwrap();
        let closed = TcpStream::connect(addr).is_err();
        (result, replies, closed)
    }

    #[test]
    fn exact_state_returns_the_code_once_and_closes() {
        let (result, replies, closed) = run(&[
            "/other?state=st-1&code=x",
            "/callback?state=st-2&code=evil",
            "/callback?code=evil",
            "/callback?state=st-1&code=c%2Fd+e",
        ]);
        assert_eq!(result, Ok(Callback::Code("c/d e".into())));
        assert!(replies[0].starts_with("HTTP/1.1 404"));
        assert!(replies[1].starts_with("HTTP/1.1 400"));
        assert!(replies[2].starts_with("HTTP/1.1 400"));
        assert!(replies[3].starts_with("HTTP/1.1 200"));
        assert!(replies[3].contains("Referrer-Policy: no-referrer"));
        assert!(
            !replies[3].contains("c/d e"),
            "the page never echoes the code"
        );
        assert!(closed, "the listener is dropped after one use");
    }

    #[test]
    fn declined_and_other_errors() {
        let (result, ..) = run(&["/callback?state=st-1&error=access_denied"]);
        assert_eq!(result, Ok(Callback::Declined));
        let (result, ..) = run(&["/callback?state=st-1&error=server_error"]);
        assert_eq!(result, Ok(Callback::Failed));
        let (result, ..) = run(&["/callback?state=st-1&code="]);
        assert_eq!(result, Ok(Callback::Failed));
    }

    #[test]
    fn cancel_and_timeout_end_the_wait() {
        let (result, ..) = run(&["/callback?state=wrong&code=x"]);
        assert_eq!(result, Err(Stop::Cancelled));
        let (listener, _) = bind().unwrap();
        let never = AtomicBool::new(false);
        let result = wait(
            listener,
            "s",
            &never,
            Instant::now() + Duration::from_millis(120),
        );
        assert_eq!(result, Err(Stop::TimedOut));
    }

    #[test]
    fn decode_rejects_bad_escapes() {
        assert_eq!(decode("a%20b").as_deref(), Some("a b"));
        assert_eq!(decode("a%2"), None);
        assert_eq!(decode("%zz"), None);
        assert_eq!(decode("%ff"), None);
    }
}

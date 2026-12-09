//! Field checks shared by the feed and manifest readers. Path and hash validity
//! come from [`crate::contract`]; these only attach the field name and rejection class.

use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::contract::{ProductId, RelativePath, Sha256Digest};

use super::CatalogError;

/// Key fragments that mean "run something". The boundary is `deny_unknown_fields` on
/// every wire struct; this list only gives commands and scripts their own error.
/// `execute` does not match `executable`.
const EXECUTABLE_KEYS: [&str; 7] = [
    "command", "cmd", "script", "execute", "shell", "hook", "argument",
];

/// JSON -> schema check -> declarative check -> typed raw struct, in that order, so
/// a newer schema always reports "launcher update required" whatever its shape.
/// `supported` is the document's readable schema range.
pub(super) fn parse<T: DeserializeOwned>(
    bytes: &[u8],
    supported: std::ops::RangeInclusive<u32>,
) -> Result<T, CatalogError> {
    let value: Value =
        serde_json::from_slice(bytes).map_err(|e| CatalogError::Malformed(e.to_string()))?;
    // Schema 2 (the current packager output) spells it `schemaVersion`.
    let found = value
        .get("schema_version")
        .or_else(|| value.get("schemaVersion"))
        .and_then(Value::as_u64)
        .ok_or_else(|| CatalogError::Malformed("missing schema_version".to_owned()))?;
    if !(u64::from(*supported.start())..=u64::from(*supported.end())).contains(&found) {
        return Err(CatalogError::UnsupportedSchema { found });
    }
    if let Some(key) = executable_key(&value) {
        return Err(CatalogError::ExecutableMetadata { key });
    }
    // Free the untyped tree first: it is the largest allocation for a large manifest.
    drop(value);
    // Typed parse from the bytes, not the Value: derived structs reject duplicate keys,
    // which a Value would silently collapse to the last one.
    serde_json::from_slice(bytes).map_err(|e| CatalogError::Malformed(e.to_string()))
}

fn executable_key(v: &Value) -> Option<String> {
    match v {
        Value::Object(map) => map.iter().find_map(|(k, v)| {
            let lower = k.to_ascii_lowercase();
            if EXECUTABLE_KEYS.iter().any(|bad| lower.contains(bad)) {
                Some(k.clone())
            } else {
                executable_key(v)
            }
        }),
        Value::Array(items) => items.iter().find_map(executable_key),
        _ => None,
    }
}

pub(super) fn digest(field: &str, v: Option<String>) -> Result<Sha256Digest, CatalogError> {
    let placeholder = || CatalogError::PlaceholderVerification {
        field: field.to_owned(),
    };
    let s = v.ok_or_else(placeholder)?;
    if s.bytes().all(|b| b == b'0') {
        return Err(placeholder());
    }
    s.parse().map_err(|_: String| CatalogError::InvalidField {
        field: field.to_owned(),
        reason: "must be 64 hex characters",
    })
}

/// A byte size that must be known and non-zero (archives, manifests, executables).
pub(super) fn size(field: &str, v: Option<u64>) -> Result<u64, CatalogError> {
    v.filter(|&n| n > 0)
        .ok_or_else(|| CatalogError::PlaceholderVerification {
            field: field.to_owned(),
        })
}

/// `https://` with a public DNS host name: no user info, port, IP literal, localhost
/// or single-label host, no whitespace or control characters, and no `.`/`..` path
/// segment (literal or `%2e`-encoded). Download applies it to every redirect hop.
pub(crate) fn https(field: &str, url: String) -> Result<String, CatalogError> {
    https_host(field, url).map(|(url, _)| url)
}

/// [`https`], also returning the lowercased host it checked, so callers that
/// restrict hosts (the news allowlist) check the same host this rule validated.
pub(crate) fn https_host(field: &str, url: String) -> Result<(String, String), CatalogError> {
    let not_https = || CatalogError::NotHttps {
        field: field.to_owned(),
    };
    #[cfg(debug_assertions)]
    if let Some(rest) = debug_local_rest(&url) {
        // Same path, whitespace and dot-segment rules, through a stand-in public host.
        https_host(field, format!("https://example.org{rest}"))?;
        return Ok((url, "127.0.0.1".to_owned()));
    }
    let rest = url.strip_prefix("https://").ok_or_else(not_https)?;
    let (host, path) = rest
        .find(['/', '?', '#'])
        .map_or((rest, ""), |i| rest.split_at(i));
    let host = host.to_ascii_lowercase();
    // `@` would let `https://github.com@evil.example/` pass as a github.com URL; `:` is
    // a port or an IPv6 literal.
    let bad_host = host.is_empty()
        || host.contains(['@', ':', '[', ']'])
        || !host.contains('.')
        || host.bytes().all(|b| b.is_ascii_digit() || b == b'.')
        || host == "localhost"
        || host.ends_with(".localhost")
        || !host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-.".contains(&b));
    if bad_host || url.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(not_https());
    }
    let path = path.split(['?', '#']).next().unwrap_or("");
    let lower = path.to_ascii_lowercase();
    if lower.contains("%2e") || path.split('/').any(|seg| seg == "." || seg == "..") {
        return Err(CatalogError::InvalidField {
            field: field.to_owned(),
            reason: "URL path must not contain dot segments",
        });
    }
    Ok((url, host))
}

/// Debug builds only. The origin `http://127.0.0.1:<port>` of the `PD2RX_FEED_URL`
/// environment variable, when it is set to a URL on exactly that origin: the only
/// plain-HTTP, local address the feed, manifest and archive checks and the
/// downloader accept, for a live check against a local server.
#[cfg(debug_assertions)]
pub(crate) fn debug_feed_origin() -> Option<String> {
    debug_origin_of(&std::env::var("PD2RX_FEED_URL").ok()?)
}

#[cfg(debug_assertions)]
fn debug_origin_of(value: &str) -> Option<String> {
    let rest = value.strip_prefix("http://127.0.0.1:")?;
    let (port, _) = rest.split_once('/')?;
    let valid = !port.is_empty()
        && port.len() <= 5
        && port.bytes().all(|b| b.is_ascii_digit())
        && port.parse::<u16>().is_ok_and(|p| p != 0);
    valid.then(|| format!("http://127.0.0.1:{port}"))
}

/// Debug builds only: for a URL on [`debug_feed_origin`], what follows the origin
/// (it starts with `/`).
#[cfg(debug_assertions)]
fn debug_local_rest(url: &str) -> Option<&str> {
    debug_rest_after(&debug_feed_origin()?, url)
}

#[cfg(debug_assertions)]
fn debug_rest_after<'a>(origin: &str, url: &'a str) -> Option<&'a str> {
    let rest = url.strip_prefix(origin)?;
    rest.starts_with('/').then_some(rest)
}

/// Debug builds only: whether `url` is on [`debug_feed_origin`].
#[cfg(debug_assertions)]
pub(crate) fn is_debug_local(url: &str) -> bool {
    debug_local_rest(url).is_some()
}

pub(super) fn path(field: &str, p: String) -> Result<RelativePath, CatalogError> {
    RelativePath::new(p).map_err(|error| CatalogError::UnsafePath {
        field: field.to_owned(),
        error,
    })
}

/// Product and release IDs: short, lowercase, filename-safe, never a display name.
pub(crate) fn ident(field: &str, s: String) -> Result<String, CatalogError> {
    let ok = (1..=64).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._-".contains(&b))
        && s.as_bytes()[0].is_ascii_alphanumeric();
    if ok {
        Ok(s)
    } else {
        Err(CatalogError::InvalidField {
            field: field.to_owned(),
            reason: "must be 1-64 of a-z 0-9 . _ - starting with a letter or digit",
        })
    }
}

pub(super) fn product_id(field: &str, s: String) -> Result<ProductId, CatalogError> {
    ident(field, s).map(ProductId)
}

pub(super) fn text(field: &str, s: String) -> Result<String, CatalogError> {
    if s.trim().is_empty() {
        Err(CatalogError::InvalidField {
            field: field.to_owned(),
            reason: "must not be empty",
        })
    } else {
        Ok(s)
    }
}

/// `MAJOR.MINOR.PATCH`, digits only.
pub(super) fn version(field: &str, s: &str) -> Result<[u64; 3], CatalogError> {
    let bad = || CatalogError::InvalidField {
        field: field.to_owned(),
        reason: "must be MAJOR.MINOR.PATCH",
    };
    let parts: Vec<&str> = s.split('.').collect();
    let mut out = [0; 3];
    if parts.len() != 3 {
        return Err(bad());
    }
    for (slot, part) in out.iter_mut().zip(parts) {
        if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
            return Err(bad());
        }
        *slot = part.parse().map_err(|_| bad())?;
    }
    Ok(out)
}

/// `MAJOR.MINOR.PATCH` with an optional `-prerelease` of `0-9 A-Z a-z . -`
/// (e.g. `1.3.1-beta`). Versions are compared as exact strings.
pub(super) fn semver(field: &str, s: &str) -> Result<(), CatalogError> {
    let (core, pre) = s.split_once('-').map_or((s, None), |(c, p)| (c, Some(p)));
    version(field, core).map_err(|_| CatalogError::InvalidField {
        field: field.to_owned(),
        reason: "must be MAJOR.MINOR.PATCH[-prerelease]",
    })?;
    match pre {
        Some(p)
            if p.is_empty()
                || !p
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-.".contains(&b)) =>
        {
            Err(CatalogError::InvalidField {
                field: field.to_owned(),
                reason: "must be MAJOR.MINOR.PATCH[-prerelease]",
            })
        }
        _ => Ok(()),
    }
}

/// A D2RLoader series, `MAJOR.MINOR` in canonical form (`1.4`, not `1.04` or `1.4.0`).
pub(super) fn series(field: &str, s: &str) -> Result<(), CatalogError> {
    let ok = matches!(version(field, &format!("{s}.0")), Ok([major, minor, _]) if format!("{major}.{minor}") == s);
    if ok {
        Ok(())
    } else {
        Err(CatalogError::InvalidField {
            field: field.to_owned(),
            reason: "must be MAJOR.MINOR",
        })
    }
}

/// `YYYY-MM-DD`.
pub(super) fn date(field: &str, s: String) -> Result<String, CatalogError> {
    let b = s.as_bytes();
    let num = |r: std::ops::Range<usize>| {
        b.get(r.clone())
            .filter(|d| d.iter().all(u8::is_ascii_digit))
            .and_then(|_| s[r].parse::<u32>().ok())
    };
    let ok = b.len() == 10
        && b[4] == b'-'
        && b[7] == b'-'
        && num(0..4).is_some()
        && num(5..7).is_some_and(|m| (1..=12).contains(&m))
        && num(8..10).is_some_and(|d| (1..=31).contains(&d));
    if ok {
        Ok(s)
    } else {
        Err(CatalogError::InvalidField {
            field: field.to_owned(),
            reason: "must be YYYY-MM-DD",
        })
    }
}

/// Validates each item of a list, naming it `field[i]`.
pub(super) fn each<R, T>(
    field: &str,
    items: Vec<R>,
    mut f: impl FnMut(&str, R) -> Result<T, CatalogError>,
) -> Result<Vec<T>, CatalogError> {
    items
        .into_iter()
        .enumerate()
        .map(|(i, item)| f(&format!("{field}[{i}]"), item))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(debug_assertions)]
    #[test]
    fn debug_feed_origin_is_one_local_http_port_only() {
        let origin = |v: &str| debug_origin_of(v);
        assert_eq!(
            origin("http://127.0.0.1:8123/feed.json").as_deref(),
            Some("http://127.0.0.1:8123")
        );
        for bad in [
            "http://localhost:8123/feed.json",
            "http://127.0.0.1/feed.json",
            "http://127.0.0.1:0/feed.json",
            "http://127.0.0.1:99999/feed.json",
            "http://127.0.0.1:81a/feed.json",
            "http://127.0.0.1:8123",
            "http://127.0.0.1:8123@evil.example/x",
            "http://10.0.0.1:8123/feed.json",
            "https://127.0.0.1:8123/feed.json",
            "file:///C:/feed.json",
        ] {
            assert_eq!(origin(bad), None, "{bad}");
        }
        let o = "http://127.0.0.1:8123";
        assert!(debug_rest_after(o, "http://127.0.0.1:8123/a/pack.7z").is_some());
        for other in [
            "http://127.0.0.1:8124/a",
            "http://127.0.0.1:81234/a",
            "http://127.0.0.1:8123@evil.example/a",
            "http://localhost:8123/a",
            "file:///C:/a",
        ] {
            assert!(debug_rest_after(o, other).is_none(), "{other}");
        }
    }

    #[test]
    fn https_rejects_other_schemes_userinfo_and_empty_hosts() {
        for bad in [
            "https://github.com:8443/x",
            "https://127.0.0.1/x",
            "https://[::1]/x",
            "https://localhost/x",
            "https://a.localhost/x",
            "https://intranet/x",
            "https://github.com/a	b",
            "http://github.com/x",
            "HTTPS://github.com/x",
            "https://",
            "https:///x",
            "https://github.com@evil.example/x",
            "https://github.com/a b",
            "file:///C:/x",
            "ftp://x",
        ] {
            assert_eq!(
                https("u", bad.to_owned()),
                Err(CatalogError::NotHttps {
                    field: "u".to_owned()
                }),
                "{bad}"
            );
        }
        assert!(https("u", "https://github.com/x?y#z".to_owned()).is_ok());
        assert!(https("u", "https://github.com/a/../b?x=..".to_owned()).is_err());
        for bad in [
            "https://github.com/a/../b",
            "https://github.com/a/./b",
            "https://github.com/a/%2e%2e/b",
            "https://github.com/a/%2E%2E/b",
        ] {
            assert!(
                matches!(
                    https("u", bad.to_owned()),
                    Err(CatalogError::InvalidField { .. })
                ),
                "{bad}"
            );
        }
    }

    #[test]
    fn digest_treats_missing_empty_and_zero_as_placeholders() {
        let placeholder = Err(CatalogError::PlaceholderVerification {
            field: "h".to_owned(),
        });
        assert_eq!(digest("h", None), placeholder);
        assert_eq!(digest("h", Some(String::new())), placeholder);
        assert_eq!(digest("h", Some("0".repeat(64))), placeholder);
        assert!(matches!(
            digest("h", Some("abc".to_owned())),
            Err(CatalogError::InvalidField { .. })
        ));
    }

    #[test]
    fn version_and_date_formats() {
        assert_eq!(version("v", "1.20.3"), Ok([1, 20, 3]));
        for bad in ["1.2", "1.2.3.4", "1.+2.3", "a.b.c", "1..3", ""] {
            assert!(version("v", bad).is_err(), "{bad}");
        }
        for ok in ["1.3.1", "1.3.1-beta", "1.3.1-rc.2"] {
            assert_eq!(semver("v", ok), Ok(()), "{ok}");
        }
        for bad in ["1.3", "1.3.1-", "1.3.1-be ta", "1.3.1+x", "v1.3.1"] {
            assert!(semver("v", bad).is_err(), "{bad}");
        }
        assert!(date("d", "2026-11-01".to_owned()).is_ok());
        for bad in [
            "2026-13-01",
            "2026-11-1",
            "26-11-01",
            "2026/11/01",
            "2026-11-00",
        ] {
            assert!(date("d", bad.to_owned()).is_err(), "{bad}");
        }
    }

    #[test]
    fn ident_rejects_display_names() {
        assert!(ident("id", "pd2r-0.4.0".to_owned()).is_ok());
        for bad in ["", "PD2R", "Project Diablo 2", "-x", "a/b", &"a".repeat(65)] {
            assert!(ident("id", bad.to_owned()).is_err(), "{bad}");
        }
    }
}

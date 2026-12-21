//! System-1 endpoints and local file URIs exchanged with language servers.

use percent_encoding::percent_decode_str;
use url::Url;

pub fn is_http_endpoint(input: &str) -> bool {
    // Url::parse alone also accepts "http:example.com".
    input.split_once("://").is_some_and(|(scheme, _)| {
        scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https")
    }) && Url::parse(input).is_ok()
}

/// A server root a user gave: its parsed form (lower-case scheme and host, so "http:host" or "HTTPS://Host" cannot
/// dodge a check) without a trailing slash, and whether it is on loopback. Err says why it is refused: not an http(s)
/// URL, credentials, a query or fragment, or plain http off loopback.
pub fn server_root(input: &str) -> Result<(String, bool), &'static str> {
    const SHAPE: &str = "must be an http(s) server root without credentials, query or fragment";
    if !is_http_endpoint(input) {
        return Err(SHAPE);
    }
    let url = Url::parse(input).map_err(|_| SHAPE)?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(SHAPE);
    }
    let local = match url.host() {
        Some(url::Host::Domain(d)) => d.eq_ignore_ascii_case("localhost"),
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    };
    if url.scheme() == "http" && !local {
        return Err("must use https (plain http only on loopback)");
    }
    Ok((url.as_str().trim_end_matches('/').to_string(), local))
}

pub fn path_to_file_url(path: &str) -> String {
    let absolute = crate::npath::resolve(&[path]);
    if path.ends_with('/') {
        Url::from_directory_path(absolute)
    } else {
        Url::from_file_path(absolute)
    }
    .expect("resolved paths are absolute")
    .into()
}

pub fn file_url_to_path(uri: &str) -> Result<String, String> {
    let url = Url::parse(uri).map_err(|e| e.to_string())?;
    if url.scheme() != "file" || url.has_host() {
        return Err("expected a local file URL".into());
    }
    // Decode only after checking segment boundaries. Url::to_file_path also
    // treats POSIX names ending in a letter and colon as drive letters.
    let path = url.path();
    if path.contains("%2F") || path.contains("%2f") {
        return Err("encoded slash in file URL".into());
    }
    let decoded = percent_decode_str(path)
        .decode_utf8()
        .map_err(|e| e.to_string())?;
    if decoded.contains('\0') {
        return Err("NUL in file URL".into());
    }
    Ok(decoded.into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn system1_endpoints() {
        let cases: Vec<(String, String)> =
            serde_json::from_str(include_str!("../tests/fixtures/url-canparse.json")).unwrap();
        for (input, expected) in cases {
            assert_eq!(
                is_http_endpoint(input.trim_matches(skim_core::js::is_js_whitespace)),
                expected.starts_with("ok"),
                "{input:?}"
            );
        }
    }

    #[test]
    fn local_file_uri_corpus() {
        #[derive(serde::Deserialize)]
        struct Cases {
            paths: Vec<(String, String)>,
            urls: Vec<(String, Result<String, String>)>,
        }
        let cases: Cases =
            serde_json::from_str(include_str!("../tests/fixtures/file-url.json")).unwrap();
        let mut differences = Vec::new();
        for (path, expected) in cases.paths {
            let uri = path_to_file_url(&path);
            if uri != expected {
                differences.push(format!("{path:?}: {uri:?}"));
            }
        }
        for (uri, expected) in cases.urls {
            let path = file_url_to_path(&uri);
            if path != expected {
                differences.push(format!("{uri:?}: {path:?}"));
            }
        }
        assert!(differences.is_empty(), "{}", differences.join("\n"));
    }

    #[test]
    fn lsp_file_paths_round_trip() {
        for path in ["/", "/dir/", "/dir/file:", "/dir/日本 #?%2f\\x.rs"] {
            assert_eq!(file_url_to_path(&path_to_file_url(path)).unwrap(), path);
        }
        assert_eq!(path_to_file_url("/a/./b/../c d"), "file:///a/c%20d");
        assert_eq!(
            file_url_to_path("file://localhost/a/%2e%2e/b%20c?q#fragment").unwrap(),
            "/b c"
        );
    }

    #[test]
    fn reject_nonlocal_or_invalid_file_paths() {
        for uri in [
            "relative",
            "https://localhost/file",
            "file://remote/share",
            "file:///a%2Fb",
            "file:///%2f",
            "file:///%ff",
            "file:///a%00b",
        ] {
            assert!(file_url_to_path(uri).is_err(), "{uri}");
        }
    }
}

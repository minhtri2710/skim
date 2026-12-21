//! The one HTTP client of the binary: used only by the explicit audit (OSV) and System-1 requests named by --system1.
//! Blocking, rustls on ring with the bundled web PKI roots, no cookies, and no redirect is ever followed: a 3xx answer
//! is returned as is, so a request (and its authorization header) only ever reaches the URL it was sent to.

use std::sync::{Arc, OnceLock};
use std::time::Duration;

pub struct Response {
    pub status: u16,
    pub body: String,
}

// ring's provider is flagged "no post-quantum algorithms"; the audit and decision endpoints are ordinary TLS 1.2/1.3 hosts
// and aws-lc (the alternative) needs cmake at build time, which an offline single-binary build must not require.
#[allow(deprecated)]
fn shared_agent() -> &'static ureq::Agent {
    static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
    AGENT.get_or_init(|| {
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let tls = ureq::tls::TlsConfig::builder()
            .provider(ureq::tls::TlsProvider::Rustls)
            .unversioned_rustls_crypto_provider(provider)
            .build();
        ureq::Agent::config_builder()
            .tls_config(tls)
            .http_status_as_error(false)
            .max_redirects(0)
            .build()
            .new_agent()
    })
}

/// One request; Err carries the transport failure text (connect, TLS, timeout), a non-2xx answer is a Response.
pub fn send(
    method: &str,
    url: &str,
    headers: &[(&str, String)],
    body: Option<&str>,
    timeout: Duration,
) -> Result<Response, String> {
    let agent = shared_agent();
    let mut builder = ureq::http::Request::builder().method(method).uri(url);
    for (k, v) in headers {
        builder = builder.header(*k, v.as_str());
    }
    let request = builder
        .body(body.unwrap_or("").to_string())
        .map_err(|e| e.to_string())?;
    let request = agent
        .configure_request(request)
        .timeout_global(Some(timeout))
        .build();
    let mut response = agent.run(request).map_err(|e| e.to_string())?;
    let status = response.status().as_u16();
    let body = response
        .body_mut()
        .read_to_string()
        .map_err(|e| e.to_string())?;
    Ok(Response { status, body })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agent_is_reused_and_honors_per_request_timeout_and_no_redirects() {
        assert!(std::ptr::eq(shared_agent(), shared_agent()));

        let mock = testserver::serve(|_method, path, _body| match path {
            "/slow" => {
                std::thread::sleep(Duration::from_millis(250));
                (200, "late".into())
            }
            "/redir" => (302, "location: http://127.0.0.1:1/never".into()),
            _ => (200, "ok".into()),
        });

        let ok = send(
            "GET",
            &format!("{}/fast", mock.url),
            &[],
            None,
            Duration::from_secs(2),
        )
        .unwrap();
        assert_eq!((ok.status, ok.body.as_str()), (200, "ok"));

        let redir = send(
            "GET",
            &format!("{}/redir", mock.url),
            &[],
            None,
            Duration::from_secs(2),
        )
        .unwrap();
        assert_eq!(redir.status, 302);

        let timed_out = send(
            "GET",
            &format!("{}/slow", mock.url),
            &[],
            None,
            Duration::from_millis(40),
        );
        assert!(timed_out.is_err(), "expected timeout error");
    }
}

#[cfg(test)]
pub mod testserver {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};

    /// A one-thread HTTP/1.1 mock on 127.0.0.1: answers every request with handler(method, path, body) -> (status, body).
    pub struct Mock {
        pub url: String,
        pub requests: Arc<Mutex<Vec<(String, String, String)>>>,
        /// The lower-cased request head (request line and headers) of each request, in order.
        pub heads: Arc<Mutex<Vec<String>>>,
    }

    pub fn serve(handler: impl Fn(&str, &str, &str) -> (u16, String) + Send + 'static) -> Mock {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let heads = Arc::new(Mutex::new(Vec::new()));
        let log = requests.clone();
        let head_log = heads.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut s) = stream else { break };
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
                let (head_end, content_length) = loop {
                    let n = s.read(&mut chunk).unwrap_or(0);
                    if n == 0 {
                        break (buf.len(), 0);
                    }
                    buf.extend_from_slice(&chunk[..n]);
                    if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        let head = String::from_utf8_lossy(&buf[..p]).to_lowercase();
                        let cl = head
                            .lines()
                            .find_map(|l| l.strip_prefix("content-length:"))
                            .and_then(|v| v.trim().parse().ok())
                            .unwrap_or(0usize);
                        break (p + 4, cl);
                    }
                };
                while buf.len() < head_end + content_length {
                    let n = s.read(&mut chunk).unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                }
                let head = String::from_utf8_lossy(&buf[..head_end.min(buf.len())]).to_string();
                let mut first = head.lines().next().unwrap_or("").split(' ');
                let (method, path) = (
                    first.next().unwrap_or("").to_string(),
                    first.next().unwrap_or("").to_string(),
                );
                let body = String::from_utf8_lossy(&buf[head_end.min(buf.len())..]).to_string();
                let (status, out) = handler(&method, &path, &body);
                head_log.lock().unwrap().push(head.to_lowercase());
                log.lock().unwrap().push((method, path, body));
                // a 3xx answer carries its target in the body: "location: <url>"
                let location = out
                    .strip_prefix("location: ")
                    .map(|l| format!("location: {l}\r\n"))
                    .unwrap_or_default();
                let reply = format!(
                    "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\n{location}content-length: {}\r\nconnection: close\r\n\r\n{out}",
                    out.len()
                );
                let _ = s.write_all(reply.as_bytes());
            }
        });
        Mock {
            url,
            requests,
            heads,
        }
    }
}

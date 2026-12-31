//! A one-server HTTP recorder. Forward once. Never replay against the original
//! to check stability, since even a single additional POST can change its state.

use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use serde::Serialize;

use crate::app::{self, Config, Normalizers};
use crate::http::{self, Req, Resp, TimedRead};

pub struct CaptureOptions<'a> {
    pub out: &'a Path,
    pub upstream: SocketAddr,
    pub listen: u16,
    pub requests: Option<usize>,
    pub timeout_secs: u64,
    pub save_cases: bool,
}

#[derive(Debug, Serialize)]
pub struct CaptureOutcome {
    pub requests: usize,
    pub responses: usize,
    pub saved: usize,
    pub skipped: usize,
    pub upstream_errors: usize,
    pub trace: PathBuf,
}

/// Only fixed labels and counts belong in the trace, including for malformed responses.
#[derive(Debug, Serialize)]
pub struct Exchange {
    pub index: usize,
    pub method: &'static str,
    pub status: Option<u16>,
    pub request_bytes: usize,
    pub response_bytes: Option<usize>,
    pub elapsed_ms: u128,
    pub result: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub case: Option<String>,
}

pub enum Event<'a> {
    Listening(SocketAddr),
    Recorded(&'a Exchange),
}

// Bound the buffered HTTP/1 messages and the time spent reading a slow client.
struct Limited<S> {
    stream: S,
    remaining: usize,
    deadline: Instant,
}

impl<S> Limited<S> {
    fn new(stream: S, deadline: Instant) -> Self {
        Self {
            stream,
            deadline,
            remaining: 16 * 1024 * 1024,
        }
    }
}

impl<S: TimedRead> Read for Limited<S> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.remaining == 0 {
            return Err(io::Error::other("HTTP message exceeds capture limit"));
        }
        let left = self
            .deadline
            .checked_duration_since(Instant::now())
            .filter(|d| !d.is_zero())
            .ok_or(io::ErrorKind::TimedOut)?;
        self.stream
            .tighten_read_timeout(Some(left))
            .map_err(io::Error::other)?;
        let limit = buf.len().min(self.remaining);
        let n = self.stream.read(&mut buf[..limit])?;
        self.remaining -= n;
        Ok(n)
    }
}

impl<S: TimedRead> TimedRead for Limited<S> {}

impl<S: Write> Write for Limited<S> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.stream.write(buf)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.stream.flush()
    }
}

fn method_name(method: &str) -> &'static str {
    [
        "GET", "POST", "PUT", "DELETE", "PATCH", "HEAD", "OPTIONS", "TRACE", "CONNECT",
    ]
    .into_iter()
    .find(|m| *m == method)
    .unwrap_or("OTHER")
}

// A guard against common mistakes in explicitly opted-in fixtures. The default trace
// does not rely on this heuristic. Never replace a secret with a fake golden value.
fn sensitive(text: &str) -> bool {
    let text = http::percent_decode(text);
    if crate::personal_data::key(&text) {
        return true;
    }
    let text = text.to_ascii_lowercase();
    [
        "authorization",
        "x-auth",
        "auth-token",
        "token",
        "bearer ",
        "secret",
        "api-key",
        "api_key",
        "apikey",
        "access_key",
        "access-key",
        "password",
        "passwd",
        "session",
        "cookie",
        "csrf",
        "signature",
        "private_key",
        "private-key",
    ]
    .iter()
    .any(|part| text.contains(part))
}

fn skip_reason(incoming: &http::IncomingRequest, body: &[u8], resp: &Resp) -> Option<&'static str> {
    let http::IncomingRequest {
        req,
        removed_headers,
    } = incoming;
    if method_name(&req.method) == "OTHER" {
        return Some("unsupported_method");
    }
    if req
        .headers
        .keys()
        .chain(removed_headers.keys())
        .chain(resp.headers.keys())
        .any(|k| k.eq_ignore_ascii_case("content-encoding") || k.eq_ignore_ascii_case("upgrade"))
        || std::str::from_utf8(body).is_err()
        || std::str::from_utf8(&resp.body).is_err()
    {
        return Some("opaque_payload");
    }
    if req
        .headers
        .iter()
        .chain(removed_headers.iter())
        .chain(resp.headers.iter())
        .any(|(k, v)| sensitive(k) || sensitive(v))
        || sensitive(&req.path)
        || sensitive(&String::from_utf8_lossy(body))
        || sensitive(&String::from_utf8_lossy(&resp.body))
    {
        return Some("sensitive");
    }
    if resp.headers.values().any(|v| app::has_wildcard_text(v)) {
        return Some("ambiguous_header");
    }
    None
}

struct Cases {
    dir: PathBuf,
    config: Config,
    norm: Normalizers,
}

impl Cases {
    fn new(out: &Path, timeout_secs: u64) -> Result<Self> {
        let dir = app::cases_dir(out);
        fs::create_dir_all(dir.join(http::HTTP_DIR))?;
        fs::create_dir(dir.join(".pending"))?;
        let mut config = Config::new("capture");
        config.http = Some(http::HttpConfig::default());
        config.timeout_secs = timeout_secs;
        let norm = Normalizers::new(&config)?;
        Ok(Self { dir, config, norm })
    }

    fn save(&mut self, index: usize, req: &Req, resp: &Resp) -> Result<String> {
        let name = format!("capture-{index:010}");
        let path = self.dir.join(http::HTTP_DIR);
        let staging = self.dir.join(".pending");
        http::write_capture(&staging, &name, req, resp, &self.norm)?;
        // Publish a case only after the response body is in place. An interrupted
        // capture must never silently convert a missing body into a status-only test.
        for extension in ["body", "toml"] {
            let file = format!("{name}.{extension}");
            fs::rename(staging.join(&file), path.join(&file))?;
        }
        self.config.recorded.push(name.clone());
        let pending = self.dir.join("config.pending");
        fs::write(&pending, serde_json::to_vec(&self.config)?)?;
        fs::rename(pending, self.dir.join(app::CONFIG_FILE))?;
        Ok(name)
    }
}

fn forward(
    client: &mut TcpStream,
    opts: &CaptureOptions<'_>,
    timeout: Duration,
    index: usize,
    cases: &mut Option<Cases>,
) -> Result<Option<Exchange>> {
    let deadline = Instant::now()
        .checked_add(timeout)
        .context("timeout is too large")?;
    client.set_write_timeout(Some(timeout))?;
    let mut incoming = match http::read_request(&mut Limited::new(&mut *client, deadline)) {
        Ok(incoming) => incoming,
        Err(error) => {
            let _ = client.write_all(http::request_error_response(&error));
            return Ok(None);
        }
    };
    let req = &incoming.req;
    let body = req.body_bytes()?.unwrap_or_default();
    let started = Instant::now();
    let mut row = Exchange {
        index,
        method: method_name(&req.method),
        status: None,
        request_bytes: body.len(),
        response_bytes: None,
        elapsed_ms: 0,
        result: "upstream_error",
        case: None,
    };
    let deadline = started
        .checked_add(timeout)
        .context("timeout is too large")?;
    let response = http::exchange_with(opts.upstream, req, timeout, |s| Limited::new(s, deadline));
    row.elapsed_ms = started.elapsed().as_millis();
    match response {
        Err(_) => {
            let _ = client.write_all(
                b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            );
        }
        Ok((resp, raw)) => {
            let _ = client.write_all(&raw);
            row.status = Some(resp.status);
            row.response_bytes = Some(resp.body.len());
            row.result = if let Some(cases) = cases {
                incoming
                    .req
                    .headers
                    .retain(|k, _| !k.eq_ignore_ascii_case("host"));
                if let Some(reason) = skip_reason(&incoming, &body, &resp) {
                    reason
                } else {
                    row.case = Some(cases.save(index, &incoming.req, &resp)?);
                    "saved"
                }
            } else {
                "metadata"
            };
        }
    }
    Ok(Some(row))
}

pub fn capture(opts: &CaptureOptions<'_>, progress: impl Fn(Event<'_>)) -> Result<CaptureOutcome> {
    app::check_timeout(Some(opts.timeout_secs))?;
    ensure!(opts.requests != Some(0), "--requests must be at least 1");
    ensure!(
        opts.upstream.ip().is_loopback() && opts.upstream.port() != 0,
        "--upstream must be a loopback address with a nonzero port, e.g. 127.0.0.1:3000"
    );
    let timeout = Duration::from_secs(opts.timeout_secs);
    ensure!(
        Instant::now().checked_add(timeout).is_some(),
        "--timeout is too large"
    );
    let listener = TcpListener::bind(("127.0.0.1", opts.listen))?;
    let addr = listener.local_addr()?;
    ensure!(
        addr != opts.upstream,
        "capture cannot forward to its own listener"
    );
    let mut dir = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        dir.mode(0o700);
    }
    dir.create(opts.out).with_context(|| {
        format!(
            "create a new capture directory at {} (choose an unused --out path)",
            opts.out.display()
        )
    })?;
    fs::write(opts.out.join(".gitignore"), "*\n")?;
    let mut outcome = CaptureOutcome {
        requests: 0,
        responses: 0,
        saved: 0,
        skipped: 0,
        upstream_errors: 0,
        trace: opts.out.join("trace.jsonl"),
    };
    let mut trace = File::create_new(&outcome.trace)?;
    let mut cases = opts
        .save_cases
        .then(|| Cases::new(opts.out, opts.timeout_secs))
        .transpose()?;
    progress(Event::Listening(addr));
    for client in listener.incoming() {
        let mut client = client?;
        let Some(row) = forward(&mut client, opts, timeout, outcome.requests + 1, &mut cases)?
        else {
            continue;
        };
        drop(client);
        writeln!(trace, "{}", serde_json::to_string(&row)?)?;
        outcome.requests += 1;
        if row.status.is_some() {
            outcome.responses += 1;
        } else {
            outcome.upstream_errors += 1;
        }
        if row.result == "saved" {
            outcome.saved += 1;
        } else if opts.save_cases && row.status.is_some() {
            outcome.skipped += 1;
        }
        progress(Event::Recorded(&row));
        if opts.requests == Some(outcome.requests) {
            break;
        }
    }
    Ok(outcome)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reaching_the_limit_is_never_a_clean_end_of_body() {
        let mut r = Limited::new(b"abc".as_slice(), Instant::now() + Duration::from_secs(1));
        r.remaining = 2;
        let mut buf = Vec::new();
        assert!(r.read_to_end(&mut buf).is_err());
        assert_eq!(buf, b"ab");
        let mut late = Limited::new(b"abc".as_slice(), Instant::now());
        assert_eq!(
            late.read(&mut [0]).unwrap_err().kind(),
            io::ErrorKind::TimedOut
        );
    }

    #[test]
    fn unsupported_method_names_and_encoded_keys_are_never_logged_as_values() {
        assert_eq!(method_name("UNTRUSTED"), "OTHER");
        assert!(sensitive("/?API%5fKey=abc"));
        assert!(sensitive("ProXY-Authorization"));
        assert!(sensitive(r#"{"password":"x"}"#));
        assert!(!sensitive("/items?page=1"));
    }

    #[test]
    fn key_blocks_and_access_keys_are_sensitive_without_a_field_name() {
        for kind in ["", "RSA ", "EC ", "OPENSSH ", "ENCRYPTED ", "pgp "] {
            let label = format!("-----BEGIN {kind}PRIVATE KEY");
            for text in [
                format!("{label}-----\nMII"),
                format!(r#"{{"file":"{label}-----\nMII"}}"#),
                format!("file={}-----%0AMII", label.replace(' ', "+")),
                format!("file={}-----%0AMII", label.replace(' ', "%20")),
            ] {
                assert!(sensitive(&text), "{text}");
            }
        }
        assert!(sensitive(concat!(
            "-----BEGIN PGP ",
            "PRIVATE KEY BLOCK-----"
        )));
        assert!(sensitive(&format!(
            r#"{{"id":"AKIA{}"}}"#,
            "A1B2C3D4E5F6G7H8"
        )));
        for text in [
            "The private key is stored safely.",
            "-----BEGIN PUBLIC KEY-----",
            "-----BEGIN CERTIFICATE-----",
        ] {
            assert!(!sensitive(text), "{text}");
        }
    }

    #[test]
    fn capture_skips_hyphenated_private_key_headers() {
        let incoming = http::IncomingRequest {
            req: Req {
                method: "GET".into(),
                path: "/items".into(),
                headers: std::collections::BTreeMap::from([(
                    "X-Private-Key".into(),
                    "not-a-real-key".into(),
                )]),
                body: None,
                body_base64: None,
                body_file: None,
            },
            removed_headers: std::collections::BTreeMap::new(),
        };
        let response = Resp {
            status: 200,
            headers: std::collections::BTreeMap::new(),
            body: b"ok".to_vec(),
        };

        assert_eq!(skip_reason(&incoming, b"", &response), Some("sensitive"));
    }

    #[test]
    fn trace_and_connect_are_supported_method_categories() {
        assert_eq!(method_name("TRACE"), "TRACE");
        assert_eq!(method_name("CONNECT"), "CONNECT");
        let incoming = http::IncomingRequest {
            req: Req {
                method: "TRACE".into(),
                path: "/items".into(),
                headers: std::collections::BTreeMap::new(),
                body: None,
                body_base64: None,
                body_file: None,
            },
            removed_headers: std::collections::BTreeMap::new(),
        };
        let response = Resp {
            status: 200,
            headers: std::collections::BTreeMap::new(),
            body: b"ok".to_vec(),
        };
        assert_eq!(skip_reason(&incoming, b"", &response), None);
    }

    #[test]
    fn a_failed_case_move_does_not_publish_the_case_in_config() {
        let out = app::temp_dir("capture-atomic").unwrap();
        let mut cases = Cases::new(&out, 30).unwrap();
        // Make the second file move fail after the body has already moved.
        let blocked = cases
            .dir
            .join(http::HTTP_DIR)
            .join(format!("capture-{:010}.toml", 1));
        fs::create_dir(&blocked).unwrap();
        let req = Req {
            method: "GET".into(),
            path: "/".into(),
            headers: std::collections::BTreeMap::new(),
            body: None,
            body_base64: None,
            body_file: None,
        };
        let resp = Resp {
            status: 200,
            headers: std::collections::BTreeMap::new(),
            body: b"ok".to_vec(),
        };
        assert!(cases.save(1, &req, &resp).is_err());
        let config = fs::read_to_string(cases.dir.join(app::CONFIG_FILE));
        assert!(
            config.is_err() || !config.unwrap().contains("capture-0000000001"),
            "a failed save must not list the case in the config"
        );
        let _ = fs::remove_dir_all(&out);
    }
}

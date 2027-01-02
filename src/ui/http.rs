//! Reading requests and writing answers. Only the page this server handed out may ask for anything.

use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::time::{SystemTime, UNIX_EPOCH};

/// Header every `/api/` request but thumbnails must carry (the page reads the token from its HTML).
pub(super) const TOKEN_HEADER: &str = "x-magnolia-token";
/// Request line + headers.
const MAX_HEAD_BYTES: u64 = 64 * 1024;
/// Request bodies are JSON; the largest is a list of file paths to import.
const MAX_BODY_BYTES: u64 = 1024 * 1024;

pub(super) struct Request {
    pub(super) method: String,
    /// Without the query, which no request uses.
    pub(super) path: String,
    pub(super) body: Vec<u8>,
}

pub(super) struct Response {
    status: &'static str,
    content_type: &'static str,
    body: Vec<u8>,
}

impl Response {
    pub(super) fn ok(content_type: &'static str, body: impl Into<Vec<u8>>) -> Self {
        Response { status: "200 OK", content_type, body: body.into() }
    }

    pub(super) fn json(value: &Value) -> Self {
        let body = serde_json::to_vec(value).unwrap_or_else(|_| b"{}".to_vec());
        Response::ok("application/json; charset=utf-8", body)
    }

    pub(super) fn error(status: &'static str, why: impl std::fmt::Display) -> Self {
        Response { status, ..Response::json(&json!({ "error": why.to_string() })) }
    }

    pub(super) fn not_found() -> Self {
        Response { status: "404 Not Found", content_type: "text/plain", body: b"not found".to_vec() }
    }
}

/// A random hex token for this launch (std's randomly keyed SipHash, seeded from the OS).
pub(super) fn launch_token() -> String {
    use std::hash::{BuildHasher, Hasher};
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    (0..4u64)
        .map(|i| {
            let mut h = std::collections::hash_map::RandomState::new().build_hasher();
            h.write_u64(i);
            h.write_u128(nanos);
            h.write_u32(std::process::id());
            format!("{:016x}", h.finish())
        })
        .collect()
}

/// Why a request must be refused before it is handled (`Some((status, reason))`), from its
/// headers: the Host must be this server (no DNS rebinding), an Origin header must be this server
/// (no cross-site requests), and every `/api/` request but thumbnails must carry the launch token.
pub(super) fn request_refusal(
    method: &str,
    path: &str,
    headers: &HashMap<String, String>,
    port: u16,
    token: &str,
) -> Option<(&'static str, String)> {
    let ours = |h: &str| h == format!("127.0.0.1:{port}") || h == format!("localhost:{port}");
    match headers.get("host") {
        Some(h) if ours(h.as_str()) => {}
        _ => return Some(("403 Forbidden", "unexpected Host".into())),
    }
    if let Some(o) = headers.get("origin") {
        let host = o.strip_prefix("http://").unwrap_or("");
        if !ours(host) {
            return Some(("403 Forbidden", "cross-origin request".into()));
        }
    }
    let public = method == "GET"
        && (!path.starts_with("/api/")
            || path.starts_with("/api/thumb/")
            || path.starts_with("/api/carousel/bg/")
            || path.starts_with("/api/carousel/tile/"));
    if !public && headers.get(TOKEN_HEADER).map(String::as_str) != Some(token) {
        return Some(("403 Forbidden", "missing or wrong API token (reload the Magnolia window)".into()));
    }
    None
}

/// Read the request of `stream` (`None`: there is none) and check that it may be answered.
fn read_request(stream: &TcpStream, token: &str) -> Result<Option<Request>, Response> {
    let mut reader = BufReader::new(stream);
    let mut head = (&mut reader).take(MAX_HEAD_BYTES);
    let mut request_line = String::new();
    if head.read_line(&mut request_line).unwrap_or(0) == 0 {
        return Ok(None);
    }
    let mut headers: HashMap<String, String> = HashMap::new();
    loop {
        let mut line = String::new();
        if head.read_line(&mut line).unwrap_or(0) == 0 {
            return Err(Response::error("431 Request Header Fields Too Large", "request head too large"));
        }
        let line = line.trim();
        if line.is_empty() {
            break;
        }
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("").to_string();
    let path = parts.next().unwrap_or("/").split('?').next().unwrap_or("/").to_string();

    let port = stream.local_addr().map(|a| a.port()).unwrap_or(0);
    if let Some((status, why)) = request_refusal(&method, &path, &headers, port, token) {
        return Err(Response::error(status, why));
    }
    if headers.contains_key("transfer-encoding") {
        return Err(Response::error("411 Length Required", "send a Content-Length"));
    }
    let len: u64 = match headers.get("content-length").map(|v| v.parse()) {
        None => 0,
        Some(Ok(n)) => n,
        Some(Err(_)) => return Err(Response::error("400 Bad Request", "invalid Content-Length")),
    };
    if len > MAX_BODY_BYTES {
        return Err(Response::error("413 Payload Too Large", "request body too large"));
    }
    let mut body = vec![0u8; len as usize];
    if reader.read_exact(&mut body).is_err() {
        return Err(Response::error("400 Bad Request", "incomplete request body"));
    }
    Ok(Some(Request { method, path, body }))
}

/// Answer the one request `stream` brings.
pub(super) fn serve(mut stream: &TcpStream, token: &str, answer: impl FnOnce(&Request) -> Response) {
    let response = match read_request(stream, token) {
        Ok(None) => return,
        Ok(Some(request)) => answer(&request),
        Err(refusal) => refusal,
    };
    let head = format!(
        "HTTP/1.1 {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        response.status,
        response.content_type,
        response.body.len()
    );
    // The page may be gone meanwhile: nobody to tell.
    let _ =
        stream.write_all(head.as_bytes()).and_then(|()| stream.write_all(&response.body)).and_then(|()| stream.flush());
}

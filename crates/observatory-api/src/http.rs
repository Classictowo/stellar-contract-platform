//! A minimal, bounded HTTP/1.1 transport.
//!
//! The API is transport-agnostic; this module is a small, dependency-free
//! adapter suitable for local and test use. It bounds request sizes and reads
//! exactly `Content-Length` bytes. A production-grade server framework can be
//! added later without changing the router or services.

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{IpAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use observatory_platform::IpCidr;

use super::api::Api;

/// Maximum accepted request body size (8 MiB; base64 payloads are smaller).
pub const MAX_BODY_BYTES: usize = 8 * 1024 * 1024;
/// Maximum number of header lines.
pub const MAX_HEADERS: usize = 100;
/// Default maximum accepted request line size.
pub const DEFAULT_MAX_REQUEST_LINE_BYTES: usize = 8 * 1024;
/// Default maximum accepted single header line size.
pub const DEFAULT_MAX_HEADER_LINE_BYTES: usize = 8 * 1024;
/// Default socket read timeout.
pub const DEFAULT_READ_TIMEOUT: Duration = Duration::from_secs(10);
/// Default socket write timeout.
pub const DEFAULT_WRITE_TIMEOUT: Duration = Duration::from_secs(10);
/// Default maximum number of concurrent connections.
pub const DEFAULT_MAX_CONNECTIONS: usize = 64;
/// Maximum accepted `X-Forwarded-For` header length in bytes.
pub const MAX_FORWARDED_HEADER_BYTES: usize = 1024;
/// Maximum number of entries accepted in one `X-Forwarded-For` chain.
pub const MAX_FORWARDED_HOPS: usize = 8;

/// Resolve the client address used for diagnostics and rate-limit keys.
///
/// Forwarded headers are honoured only when `peer` is in `trusted`. The
/// `X-Forwarded-For` chain is parsed strictly as bare IP addresses, walked from
/// the right (closest to the server) while entries are trusted proxies, and the
/// first untrusted address is returned. Malformed, empty, or oversized values,
/// and chains longer than [`MAX_FORWARDED_HOPS`], fall back to `peer`.
#[must_use]
pub fn resolve_client_ip(
    peer: IpAddr,
    headers: &BTreeMap<String, String>,
    trusted: &[IpCidr],
) -> IpAddr {
    if trusted.is_empty() || !is_trusted(peer, trusted) {
        return peer;
    }
    let Some(value) = headers.get("x-forwarded-for") else {
        return peer;
    };
    if value.is_empty() || value.len() > MAX_FORWARDED_HEADER_BYTES {
        return peer;
    }
    let mut chain = Vec::new();
    for entry in value.split(',') {
        let trimmed = entry.trim();
        if trimmed.is_empty() {
            return peer;
        }
        let Ok(ip) = trimmed.parse::<IpAddr>() else {
            return peer;
        };
        chain.push(ip);
        if chain.len() > MAX_FORWARDED_HOPS {
            return peer;
        }
    }
    let mut current = peer;
    for candidate in chain.iter().rev() {
        if !is_trusted(current, trusted) {
            return current;
        }
        current = *candidate;
    }
    current
}

fn is_trusted(ip: IpAddr, trusted: &[IpCidr]) -> bool {
    trusted.iter().any(|cidr| cidr.contains(ip))
}

/// Bounds that protect the adapter from slow, oversized, or abusive clients.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HttpLimits {
    /// Maximum concurrent in-flight connections; excess connections get 503.
    pub max_connections: usize,
    /// Socket read timeout.
    pub read_timeout: Duration,
    /// Socket write timeout.
    pub write_timeout: Duration,
    /// Maximum request line size in bytes.
    pub max_request_line_bytes: usize,
    /// Maximum single header line size in bytes.
    pub max_header_line_bytes: usize,
    /// Maximum number of header lines.
    pub max_headers: usize,
    /// Maximum request body size in bytes.
    pub max_body_bytes: usize,
}

impl Default for HttpLimits {
    fn default() -> Self {
        HttpLimits {
            max_connections: DEFAULT_MAX_CONNECTIONS,
            read_timeout: DEFAULT_READ_TIMEOUT,
            write_timeout: DEFAULT_WRITE_TIMEOUT,
            max_request_line_bytes: DEFAULT_MAX_REQUEST_LINE_BYTES,
            max_header_line_bytes: DEFAULT_MAX_HEADER_LINE_BYTES,
            max_headers: MAX_HEADERS,
            max_body_bytes: MAX_BODY_BYTES,
        }
    }
}

/// A parsed HTTP request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    /// HTTP method, uppercased.
    pub method: String,
    /// Request path, without query string.
    pub path: String,
    /// Query string, if any.
    pub query: Option<String>,
    /// Lowercased header names to values.
    pub headers: BTreeMap<String, String>,
    /// Raw body bytes.
    pub body: Vec<u8>,
}

impl Request {
    /// Read a header by lowercase name.
    #[must_use]
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).map(String::as_str)
    }
}

/// An HTTP response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Response {
    /// Status code.
    pub status: u16,
    /// Response headers.
    pub headers: Vec<(String, String)>,
    /// Response body.
    pub body: Vec<u8>,
}

impl Response {
    /// Build an empty response.
    #[must_use]
    pub fn empty(status: u16) -> Self {
        Response {
            status,
            headers: Vec::new(),
            body: Vec::new(),
        }
    }

    /// Build a JSON response.
    #[must_use]
    pub fn json(status: u16, value: &serde_json::Value) -> Self {
        let body = serde_json::to_vec(value).unwrap_or_else(|_| b"{}".to_vec());
        Response {
            status,
            headers: vec![("Content-Type".to_string(), "application/json".to_string())],
            body,
        }
    }

    /// Build a text response with an explicit content type.
    #[must_use]
    pub fn text(status: u16, content_type: &str, body: impl Into<String>) -> Self {
        Response {
            status,
            headers: vec![("Content-Type".to_string(), content_type.to_string())],
            body: body.into().into_bytes(),
        }
    }

    /// Add a header.
    #[must_use]
    pub fn with_header(mut self, name: &str, value: impl Into<String>) -> Self {
        self.headers.push((name.to_string(), value.into()));
        self
    }

    /// Serialize to wire bytes.
    #[must_use]
    pub fn to_bytes(&self) -> Vec<u8> {
        let reason = reason_phrase(self.status);
        let mut out = format!("HTTP/1.1 {} {}\r\n", self.status, reason).into_bytes();
        for (name, value) in &self.headers {
            out.extend_from_slice(format!("{name}: {value}\r\n").as_bytes());
        }
        out.extend_from_slice(format!("Content-Length: {}\r\n", self.body.len()).as_bytes());
        out.extend_from_slice(b"Connection: close\r\n\r\n");
        out.extend_from_slice(&self.body);
        out
    }
}

#[derive(Debug)]
enum RequestParseError {
    BadRequest(String),
    HeaderTooLarge,
    TooManyHeaders,
    BodyTooLarge,
    Io(std::io::Error),
}

impl RequestParseError {
    fn status(&self) -> Option<u16> {
        match self {
            RequestParseError::BadRequest(_) => Some(400),
            RequestParseError::HeaderTooLarge | RequestParseError::TooManyHeaders => Some(431),
            RequestParseError::BodyTooLarge => Some(413),
            RequestParseError::Io(_) => None,
        }
    }

    fn message(&self) -> String {
        match self {
            RequestParseError::BadRequest(message) => message.clone(),
            RequestParseError::HeaderTooLarge => "header line exceeds the configured limit".into(),
            RequestParseError::TooManyHeaders => "too many headers".into(),
            RequestParseError::BodyTooLarge => "request body too large".into(),
            RequestParseError::Io(error) => error.to_string(),
        }
    }

    fn into_io(self) -> std::io::Error {
        match self {
            RequestParseError::Io(error) => error,
            other => std::io::Error::new(std::io::ErrorKind::InvalidData, other.message()),
        }
    }
}

impl From<std::io::Error> for RequestParseError {
    fn from(error: std::io::Error) -> Self {
        RequestParseError::Io(error)
    }
}

/// Parse an HTTP request from a stream using the default limits.
pub fn read_request(stream: &mut TcpStream) -> std::io::Result<Option<Request>> {
    read_request_with_limits(stream, &HttpLimits::default())
}

/// Parse an HTTP request from a stream with explicit limits.
///
/// Oversized request lines, header lines, header counts, and bodies are rejected
/// with [`std::io::ErrorKind::InvalidData`]. A socket timeout surfaces as the
/// matching I/O error so slow clients cannot hold a worker indefinitely.
pub fn read_request_with_limits(
    stream: &mut TcpStream,
    limits: &HttpLimits,
) -> std::io::Result<Option<Request>> {
    parse_request_with_limits(stream, limits).map_err(RequestParseError::into_io)
}

fn parse_request_with_limits(
    stream: &mut TcpStream,
    limits: &HttpLimits,
) -> Result<Option<Request>, RequestParseError> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut request_line = String::new();
    if read_line_limited(
        &mut reader,
        limits.max_request_line_bytes,
        &mut request_line,
        true,
    )? == 0
    {
        return Ok(None);
    }
    let request_line = request_line.trim_end_matches(['\r', '\n']);
    let mut parts = request_line.split_whitespace();
    let method = parts
        .next()
        .filter(|method| !method.is_empty())
        .ok_or_else(|| RequestParseError::BadRequest("missing request method".into()))?
        .to_ascii_uppercase();
    let target = parts
        .next()
        .filter(|target| !target.is_empty())
        .ok_or_else(|| RequestParseError::BadRequest("missing request target".into()))?
        .to_string();
    let (path, query) = match target.split_once('?') {
        Some((path, query)) => (path.to_string(), Some(query.to_string())),
        None => (target, None),
    };

    let mut headers = BTreeMap::new();
    let mut content_lengths = Vec::new();
    let mut transfer_encodings = Vec::new();
    let mut count = 0;
    loop {
        let mut line = String::new();
        if read_line_limited(&mut reader, limits.max_header_line_bytes, &mut line, false)? == 0 {
            break;
        }
        let line = line.trim_end_matches(['\r', '\n']);
        if line.is_empty() {
            break;
        }
        count += 1;
        if count > limits.max_headers {
            return Err(RequestParseError::TooManyHeaders);
        }
        if let Some((name, value)) = line.split_once(':') {
            let name = name.trim().to_ascii_lowercase();
            let value = value.trim().to_string();
            if name == "content-length" {
                content_lengths.push(value.clone());
            }
            if name == "transfer-encoding" {
                transfer_encodings.push(value.clone());
            }
            headers.insert(name, value);
        } else {
            return Err(RequestParseError::BadRequest(
                "malformed header line".into(),
            ));
        }
    }

    for encoding in &transfer_encodings {
        if !encoding.eq_ignore_ascii_case("identity") {
            return Err(RequestParseError::BadRequest(
                "unsupported transfer encoding".into(),
            ));
        }
    }
    if content_lengths.len() > 1 {
        return Err(RequestParseError::BadRequest(
            "duplicate content-length".into(),
        ));
    }
    let length = match content_lengths.first() {
        Some(value) => {
            if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
                return Err(RequestParseError::BadRequest(
                    "invalid content-length".into(),
                ));
            }
            value
                .parse::<usize>()
                .map_err(|_| RequestParseError::BadRequest("invalid content-length".into()))?
        }
        None => 0,
    };
    if length > limits.max_body_bytes {
        return Err(RequestParseError::BodyTooLarge);
    }
    let mut body = vec![0u8; length];
    reader.read_exact(&mut body)?;

    Ok(Some(Request {
        method,
        path,
        query,
        headers,
        body,
    }))
}

fn read_line_limited<R: BufRead>(
    reader: &mut R,
    max: usize,
    out: &mut String,
    request_line: bool,
) -> Result<usize, RequestParseError> {
    let mut buffer = Vec::new();
    let read = reader.take(max as u64 + 1).read_until(b'\n', &mut buffer)?;
    if read > max {
        return Err(if request_line {
            RequestParseError::BadRequest("request line exceeds the configured limit".into())
        } else {
            RequestParseError::HeaderTooLarge
        });
    }
    *out = String::from_utf8(buffer)
        .map_err(|_| RequestParseError::BadRequest("line is not valid UTF-8".into()))?;
    Ok(read)
}

/// Serve requests until the listener is dropped or an accept error occurs.
///
/// Uses [`HttpLimits::default`]. Socket timeouts, a bounded connection count,
/// and bounded request sizes protect the adapter from slow or oversized clients.
pub fn serve(listener: TcpListener, api: Arc<Api>) {
    serve_with_limits(listener, api, HttpLimits::default());
}

/// Serve requests with explicit limits.
pub fn serve_with_limits(listener: TcpListener, api: Arc<Api>, limits: HttpLimits) {
    let active = Arc::new(AtomicUsize::new(0));
    // Invalid entries fail closed: no proxy is trusted unless the whole list
    // parses.
    let trusted = Arc::new(api.config().trusted_proxies.prefixes().unwrap_or_default());
    for stream in listener.incoming() {
        let Ok(mut stream) = stream else { continue };
        if active.load(Ordering::SeqCst) >= limits.max_connections {
            let _ = stream.write_all(
                b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            );
            continue;
        }
        active.fetch_add(1, Ordering::SeqCst);
        let api = Arc::clone(&api);
        let active = Arc::clone(&active);
        let trusted = Arc::clone(&trusted);
        std::thread::spawn(move || {
            let _ = stream.set_read_timeout(Some(limits.read_timeout));
            let _ = stream.set_write_timeout(Some(limits.write_timeout));
            let peer = stream.peer_addr().ok().map(|addr| addr.ip());
            let now = now_secs();
            match parse_request_with_limits(&mut stream, &limits) {
                Ok(Some(request)) => {
                    let client_id = match peer {
                        Some(peer) => {
                            resolve_client_ip(peer, &request.headers, &trusted).to_string()
                        }
                        None => "unknown".to_string(),
                    };
                    let response = api.handle(&request, &client_id, now);
                    let _ = stream.write_all(&response.to_bytes());
                    let _ = stream.flush();
                }
                Ok(None) => {}
                Err(error) => {
                    if let Some(status) = error.status() {
                        let response = Response::empty(status);
                        let _ = stream.write_all(&response.to_bytes());
                        let _ = stream.flush();
                    }
                }
            }
            active.fetch_sub(1, Ordering::SeqCst);
        });
    }
}

/// Current wall-clock time in seconds.
#[must_use]
pub fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

fn reason_phrase(status: u16) -> &'static str {
    match status {
        200 => "OK",
        204 => "No Content",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        406 => "Not Acceptable",
        413 => "Payload Too Large",
        415 => "Unsupported Media Type",
        431 => "Request Header Fields Too Large",
        422 => "Unprocessable Entity",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        _ => "Unknown",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn response_serializes_with_content_length() {
        let response = Response::json(200, &serde_json::json!({ "ok": true }));
        let bytes = response.to_bytes();
        let text = String::from_utf8_lossy(&bytes);
        assert!(text.starts_with("HTTP/1.1 200 OK\r\n"));
        assert!(text.contains("Content-Type: application/json"));
        assert!(text.contains("Content-Length: "));
        assert!(text.contains("{\"ok\":true}"));
    }

    #[test]
    fn reads_a_simple_request() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let mut client = TcpStream::connect(addr).unwrap();
        client
            .write_all(b"POST /api/v1/health HTTP/1.1\r\nHost: x\r\nContent-Length: 2\r\n\r\n{}")
            .unwrap();
        let (mut server, _) = listener.accept().unwrap();
        let request = read_request(&mut server).unwrap().unwrap();
        assert_eq!(request.method, "POST");
        assert_eq!(request.path, "/api/v1/health");
        assert_eq!(request.body, b"{}");
    }

    #[test]
    fn rejects_oversized_request_line() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let mut client = TcpStream::connect(addr).unwrap();
        let long_path = "a".repeat(256);
        client
            .write_all(format!("GET /{long_path} HTTP/1.1\r\nHost: x\r\n\r\n").as_bytes())
            .unwrap();
        let (mut server, _) = listener.accept().unwrap();
        let limits = HttpLimits {
            max_request_line_bytes: 64,
            ..HttpLimits::default()
        };
        let error = read_request_with_limits(&mut server, &limits).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
    }

    #[test]
    fn rejects_oversized_header_line() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let mut client = TcpStream::connect(addr).unwrap();
        let long_value = "a".repeat(256);
        client
            .write_all(
                format!("GET / HTTP/1.1\r\nHost: x\r\nX-Long: {long_value}\r\n\r\n").as_bytes(),
            )
            .unwrap();
        let (mut server, _) = listener.accept().unwrap();
        let limits = HttpLimits {
            max_header_line_bytes: 32,
            ..HttpLimits::default()
        };
        let error = read_request_with_limits(&mut server, &limits).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
    }

    #[test]
    fn rejects_too_many_headers() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let mut client = TcpStream::connect(addr).unwrap();
        client
            .write_all(b"GET / HTTP/1.1\r\nHost: x\r\nA: 1\r\nB: 2\r\nC: 3\r\n\r\n")
            .unwrap();
        let (mut server, _) = listener.accept().unwrap();
        let limits = HttpLimits {
            max_headers: 2,
            ..HttpLimits::default()
        };
        let error = read_request_with_limits(&mut server, &limits).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
        assert!(error.to_string().contains("too many headers"));
    }

    fn headers(value: Option<&str>) -> BTreeMap<String, String> {
        let mut map = BTreeMap::new();
        if let Some(value) = value {
            map.insert("x-forwarded-for".to_string(), value.to_string());
        }
        map
    }

    fn trusted(cidrs: &[&str]) -> Vec<IpCidr> {
        cidrs
            .iter()
            .map(|cidr| IpCidr::parse(cidr).expect("valid cidr"))
            .collect()
    }

    #[test]
    fn forwarded_header_is_ignored_without_trusted_proxies_or_from_untrusted_peer() {
        let peer = "203.0.113.9".parse().unwrap();
        let map = headers(Some("198.51.100.4"));
        assert_eq!(resolve_client_ip(peer, &map, &[]), peer);
        assert_eq!(
            resolve_client_ip(peer, &map, &trusted(&["10.0.0.0/8"])),
            peer
        );
    }

    #[test]
    fn forwarded_chain_resolves_client_through_trusted_proxies() {
        let trusted_proxies = trusted(&["10.0.0.0/8", "127.0.0.1/32", "::1/128"]);
        let peer = "127.0.0.1".parse().unwrap();
        assert_eq!(
            resolve_client_ip(peer, &headers(Some("198.51.100.7")), &trusted_proxies),
            "198.51.100.7".parse::<IpAddr>().unwrap()
        );
        // Rightmost entry is appended by the trusted peer; the untrusted proxy
        // before it is the trustworthy client address, not the spoofable left.
        assert_eq!(
            resolve_client_ip(
                peer,
                &headers(Some("192.0.2.1, 203.0.113.5, 10.1.2.3")),
                &trusted_proxies
            ),
            "203.0.113.5".parse::<IpAddr>().unwrap()
        );
        // Multiple trusted hops resolve the leftmost entry.
        assert_eq!(
            resolve_client_ip(
                peer,
                &headers(Some("198.51.100.8, 10.1.2.3")),
                &trusted_proxies
            ),
            "198.51.100.8".parse::<IpAddr>().unwrap()
        );
        // IPv6 peers and entries.
        let peer_v6 = "::1".parse().unwrap();
        assert_eq!(
            resolve_client_ip(
                peer_v6,
                &headers(Some("2001:db8::1, 10.0.0.2")),
                &trusted_proxies
            ),
            "2001:db8::1".parse::<IpAddr>().unwrap()
        );
    }

    #[test]
    fn malformed_or_oversized_forwarded_chains_fall_back_to_peer() {
        let trusted_proxies = trusted(&["10.0.0.0/8"]);
        let peer: IpAddr = "10.0.0.1".parse().unwrap();
        for value in [
            "not-an-ip",
            "198.51.100.4, bad",
            "198.51.100.4,",
            "198.51.100.4:443",
            "[2001:db8::1]",
            "198.51.100.4, 10.0.0.2, 10.0.0.3, 10.0.0.4, 10.0.0.5, 10.0.0.6, 10.0.0.7, 10.0.0.8, 10.0.0.9",
        ] {
            assert_eq!(
                resolve_client_ip(peer, &headers(Some(value)), &trusted_proxies),
                peer,
                "expected fallback for `{value}`"
            );
        }
        let oversized = "1".repeat(MAX_FORWARDED_HEADER_BYTES + 1);
        assert_eq!(
            resolve_client_ip(peer, &headers(Some(&oversized)), &trusted_proxies),
            peer
        );
        assert_eq!(
            resolve_client_ip(peer, &headers(None), &trusted_proxies),
            peer
        );
    }

    fn parse_raw(raw: &str, limits: &HttpLimits) -> std::io::Result<Option<Request>> {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let mut client = TcpStream::connect(addr).unwrap();
        client.write_all(raw.as_bytes()).unwrap();
        let (mut server, _) = listener.accept().unwrap();
        read_request_with_limits(&mut server, limits)
    }

    #[test]
    fn rejects_ambiguous_or_invalid_framing() {
        for raw in [
            "POST / HTTP/1.1\r\nHost: x\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n",
            "POST / HTTP/1.1\r\nHost: x\r\nContent-Length: 2\r\nContent-Length: 2\r\n\r\n{}",
            "POST / HTTP/1.1\r\nHost: x\r\nContent-Length: 5, 5\r\n\r\n{}",
            "POST / HTTP/1.1\r\nHost: x\r\nContent-Length: nope\r\n\r\n{}",
        ] {
            let error = parse_raw(raw, &HttpLimits::default()).unwrap_err();
            assert_eq!(error.kind(), std::io::ErrorKind::InvalidData, "{raw}");
        }
    }

    #[test]
    fn rejects_oversized_body_with_invalid_data() {
        let limits = HttpLimits {
            max_body_bytes: 4,
            ..HttpLimits::default()
        };
        let raw = "POST / HTTP/1.1\r\nHost: x\r\nContent-Length: 5\r\n\r\n12345";
        let error = parse_raw(raw, &limits).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
        assert!(error.to_string().contains("too large"));
    }

    #[test]
    fn serve_with_limits_returns_wire_status_for_parse_errors() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let api = Arc::new(Api::new(observatory_platform::PlatformConfig {
            require_auth: false,
            ..observatory_platform::PlatformConfig::default()
        }));
        let limits = HttpLimits {
            max_request_line_bytes: 64,
            max_header_line_bytes: 32,
            max_headers: 2,
            max_body_bytes: 4,
            ..HttpLimits::default()
        };
        std::thread::spawn(move || serve_with_limits(listener, api, limits));

        let send = |raw: String| -> String {
            let mut stream = TcpStream::connect(addr).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            stream.write_all(raw.as_bytes()).unwrap();
            let mut response = String::new();
            stream.read_to_string(&mut response).unwrap();
            response
        };

        let long_line = format!("GET /{} HTTP/1.1\r\n\r\n", "a".repeat(100));
        let response = send(long_line);
        assert!(
            response.starts_with("HTTP/1.1 400 Bad Request"),
            "{response}"
        );
        assert!(response.contains("Connection: close"));

        let long_header = format!("GET / HTTP/1.1\r\nX-Long: {}\r\n\r\n", "a".repeat(40));
        let response = send(long_header);
        assert!(
            response.starts_with("HTTP/1.1 431 Request Header Fields Too Large"),
            "{response}"
        );

        let too_many = "GET / HTTP/1.1\r\nA: 1\r\nB: 2\r\nC: 3\r\n\r\n".to_string();
        let response = send(too_many);
        assert!(
            response.starts_with("HTTP/1.1 431 Request Header Fields Too Large"),
            "{response}"
        );

        let body_too_large = "POST / HTTP/1.1\r\nContent-Length: 5\r\n\r\n12345".to_string();
        let response = send(body_too_large);
        assert!(
            response.starts_with("HTTP/1.1 413 Payload Too Large"),
            "{response}"
        );

        let chunked = "POST / HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n".to_string();
        let response = send(chunked);
        assert!(
            response.starts_with("HTTP/1.1 400 Bad Request"),
            "{response}"
        );
    }

    #[test]
    fn read_timeout_rejects_silent_clients() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let _client = TcpStream::connect(addr).unwrap();
        let (mut server, _) = listener.accept().unwrap();
        server
            .set_read_timeout(Some(Duration::from_millis(100)))
            .unwrap();
        let error = read_request_with_limits(&mut server, &HttpLimits::default()).unwrap_err();
        assert!(matches!(
            error.kind(),
            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
        ));
    }
}

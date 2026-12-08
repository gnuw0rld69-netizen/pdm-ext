//! A small HTTP/1.1 codec for the unix socket between the manager and an extension.
//!
//! Extensions speak ordinary HTTP on that socket. The manager opens a new connection per request
//! and sends `Connection: close`, so an extension does not have to implement keep-alive.

use anyhow::{Error, bail};
use pdm_ext_abi::{MAX_RESPONSE_BODY, forwarded_header, header_value_safe};
use serde::Serialize;

/// What the seam asks the manager to forward. Headers have already had cookies and CSRF removed.
#[derive(Clone, Debug)]
pub struct ProxyRequest {
    pub method: String,
    pub path: String,
    pub query: Option<String>,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub auth_id: Option<String>,
    pub extension_id: String,
}

/// The status, content type and body read back from the extension.
#[derive(Clone, Debug)]
pub struct ProxyResponse {
    pub status: u16,
    pub content_type: String,
    pub body: Vec<u8>,
}

#[derive(Clone, Debug, Serialize)]
pub struct UiFile {
    #[serde(skip)]
    pub body: Vec<u8>,
    pub content_type: &'static str,
}

pub fn encode_request(request: &ProxyRequest) -> Result<Vec<u8>, Error> {
    if !request
        .method
        .bytes()
        .all(|b| b.is_ascii_uppercase())
        || request.method.is_empty()
    {
        bail!("invalid method");
    }
    if !request.path.starts_with('/') || request.path.contains("..") {
        bail!("invalid extension path");
    }
    let mut target = request.path.clone();
    if let Some(query) = &request.query {
        if query.bytes().any(|b| b == b'\r' || b == b'\n' || b == 0) {
            bail!("invalid query");
        }
        target.push('?');
        target.push_str(query);
    }
    let mut out = format!("{} {} HTTP/1.1\r\nHost: pdm-ext\r\nConnection: close\r\n", request.method, target);
    for (name, value) in &request.headers {
        if !forwarded_header(name) || !header_value_safe(value) {
            continue;
        }
        out.push_str(name);
        out.push_str(": ");
        out.push_str(value);
        out.push_str("\r\n");
    }
    if let Some(auth) = &request.auth_id {
        if header_value_safe(auth) {
            out.push_str("X-Pdm-Auth-Id: ");
            out.push_str(auth);
            out.push_str("\r\n");
        }
    }
    if header_value_safe(&request.extension_id) {
        out.push_str("X-Pdm-Extension-Id: ");
        out.push_str(&request.extension_id);
        out.push_str("\r\n");
    }
    out.push_str(&format!("Content-Length: {}\r\n\r\n", request.body.len()));
    let mut bytes = out.into_bytes();
    bytes.extend_from_slice(&request.body);
    Ok(bytes)
}

pub fn decode_response(bytes: &[u8]) -> Result<ProxyResponse, Error> {
    let head_end = find_header_end(bytes).ok_or_else(|| anyhow::format_err!("truncated response"))?;
    let head = std::str::from_utf8(&bytes[..head_end])
        .map_err(|_| anyhow::format_err!("response headers are not utf-8"))?;
    let mut lines = head.split("\r\n");
    let status_line = lines
        .next()
        .ok_or_else(|| anyhow::format_err!("missing status line"))?;
    let status = parse_status(status_line)?;
    let mut content_type = "application/octet-stream".to_string();
    let mut content_length = None;
    let mut chunked = false;
    for line in lines {
        if line.is_empty() {
            continue;
        }
        let Some((name, value)) = line.split_once(':') else {
            bail!("malformed header");
        };
        let name = name.trim();
        let value = value.trim();
        if name.eq_ignore_ascii_case("content-type") && header_value_safe(value) {
            content_type = value.to_string();
        } else if name.eq_ignore_ascii_case("content-length") {
            content_length = Some(parse_length(value)?);
        } else if name.eq_ignore_ascii_case("transfer-encoding")
            && value.to_ascii_lowercase().contains("chunked")
        {
            chunked = true;
        }
    }
    let rest = &bytes[head_end + 4..];
    let body = if chunked {
        decode_chunked(rest)?
    } else if let Some(len) = content_length {
        if len > MAX_RESPONSE_BODY {
            bail!("extension response is too large");
        }
        if rest.len() < len {
            bail!("truncated extension response");
        }
        rest[..len].to_vec()
    } else {
        if rest.len() > MAX_RESPONSE_BODY {
            bail!("extension response is too large");
        }
        rest.to_vec()
    };
    Ok(ProxyResponse {
        status,
        content_type,
        body,
    })
}

pub fn find_header_end(bytes: &[u8]) -> Option<usize> {
    bytes.windows(4).position(|window| window == b"\r\n\r\n")
}

fn parse_status(line: &str) -> Result<u16, Error> {
    let mut parts = line.split_whitespace();
    let version = parts
        .next()
        .ok_or_else(|| anyhow::format_err!("missing HTTP version"))?;
    if version != "HTTP/1.1" && version != "HTTP/1.0" {
        bail!("unsupported response version");
    }
    let status = parts
        .next()
        .ok_or_else(|| anyhow::format_err!("missing status code"))?;
    status
        .parse()
        .map_err(|_| anyhow::format_err!("invalid status code"))
}

fn parse_length(value: &str) -> Result<usize, Error> {
    if value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) {
        bail!("invalid content length");
    }
    value
        .parse()
        .map_err(|_| anyhow::format_err!("invalid content length"))
}

fn decode_chunked(mut bytes: &[u8]) -> Result<Vec<u8>, Error> {
    let mut body = Vec::new();
    loop {
        let line_end = bytes
            .windows(2)
            .position(|window| window == b"\r\n")
            .ok_or_else(|| anyhow::format_err!("truncated chunk"))?;
        let line = std::str::from_utf8(&bytes[..line_end])
            .map_err(|_| anyhow::format_err!("chunk size is not utf-8"))?;
        let size_text = line.split(';').next().unwrap_or(line).trim();
        let size = usize::from_str_radix(size_text, 16)
            .map_err(|_| anyhow::format_err!("invalid chunk size"))?;
        bytes = &bytes[line_end + 2..];
        if size == 0 {
            break;
        }
        if body.len().saturating_add(size) > MAX_RESPONSE_BODY || bytes.len() < size + 2 {
            bail!("invalid chunk");
        }
        body.extend_from_slice(&bytes[..size]);
        if &bytes[size..size + 2] != b"\r\n" {
            bail!("chunk is not terminated");
        }
        bytes = &bytes[size + 2..];
    }
    Ok(body)
}

pub fn content_type_for(path: &str) -> &'static str {
    match path.rsplit('.').next().unwrap_or("") {
        "html" => "text/html; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "js" => "text/javascript; charset=utf-8",
        "json" => "application/json",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "woff2" => "font/woff2",
        "ico" => "image/x-icon",
        "txt" => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_request_does_not_carry_the_caller_cookie() {
        let encoded = encode_request(&ProxyRequest {
            method: "POST".into(),
            path: "/ping".into(),
            query: Some("x=1".into()),
            headers: vec![
                ("Cookie".into(), "PDMAuthCookie=secret".into()),
                ("Accept".into(), "application/json".into()),
                ("CSRFPreventionToken".into(), "token".into()),
            ],
            body: b"{}".to_vec(),
            auth_id: Some("user@pam".into()),
            extension_id: "hello".into(),
        })
        .unwrap();
        let text = String::from_utf8(encoded).unwrap();
        assert!(text.starts_with("POST /ping?x=1 HTTP/1.1\r\n"));
        assert!(!text.contains("secret"));
        assert!(!text.contains("CSRFPreventionToken"));
        assert!(text.contains("Accept: application/json\r\n"));
        assert!(text.contains("X-Pdm-Auth-Id: user@pam\r\n"));
        assert!(text.ends_with("{}"));
    }

    #[test]
    fn a_chunked_response_is_decoded_without_the_framing() {
        let raw = b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n0\r\n\r\n";
        let decoded = decode_response(raw).unwrap();
        assert_eq!(decoded.status, 200);
        assert_eq!(decoded.body, b"hello");
        assert_eq!(decoded.content_type, "application/json");
    }
}

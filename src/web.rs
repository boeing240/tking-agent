//! `webfetch` support: URL validation, a bounded WinHTTP GET with manual
//! redirect checks and a small HTML-to-markdown/text converter.

use std::ffi::c_void;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, ToSocketAddrs};
use std::time::{Duration, Instant};

use windows::Win32::Networking::WinHttp::{
    WINHTTP_ACCESS_TYPE_DEFAULT_PROXY, WINHTTP_FLAG_SECURE, WINHTTP_OPTION_REDIRECT_POLICY,
    WINHTTP_OPTION_REDIRECT_POLICY_NEVER, WINHTTP_QUERY_CONTENT_TYPE, WINHTTP_QUERY_FLAG_NUMBER,
    WINHTTP_QUERY_LOCATION, WINHTTP_QUERY_STATUS_CODE, WinHttpCloseHandle, WinHttpConnect,
    WinHttpOpen, WinHttpOpenRequest, WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse,
    WinHttpSendRequest, WinHttpSetOption, WinHttpSetTimeouts,
};
use windows::core::PCWSTR;

pub const MAX_BYTES: usize = 1024 * 1024;
pub const MAX_OUTPUT_CHARS: usize = 16_000;
pub const MAX_REDIRECTS: usize = 5;
const FETCH_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UrlParts {
    pub secure: bool,
    pub host: String,
    pub port: u16,
    pub path: String,
}

pub fn parse_url(url: &str) -> Result<UrlParts, String> {
    let Some((scheme, rest)) = url.split_once("://") else {
        return Err(format!(
            "unsupported url `{url}`: only http and https are allowed"
        ));
    };
    let secure = match scheme.to_ascii_lowercase().as_str() {
        "https" => true,
        "http" => false,
        _ => {
            return Err(format!(
                "unsupported url `{url}`: only http and https are allowed"
            ));
        }
    };
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..end];
    if authority.is_empty() {
        return Err(format!("`{url}` has no host"));
    }
    if authority.contains('@') {
        return Err("credentials in the URL are not supported".to_owned());
    }
    let mut path = if end == rest.len() {
        "/".to_owned()
    } else if rest[end..].starts_with('/') {
        rest[end..].to_owned()
    } else {
        format!("/{}", &rest[end..])
    };
    if let Some(hash) = path.find('#') {
        path.truncate(hash);
    }
    if path.is_empty() {
        path.push('/');
    }
    if path.chars().any(|ch| ch.is_whitespace() || ch.is_control()) {
        return Err("the URL contains whitespace or control characters".to_owned());
    }
    let default_port = if secure { 443 } else { 80 };
    let (host, port) = if let Some(after_bracket) = authority.strip_prefix('[') {
        let Some(close) = after_bracket.find(']') else {
            return Err(format!("`{authority}` has an invalid IPv6 host"));
        };
        let host = &after_bracket[..close];
        let tail = &after_bracket[close + 1..];
        let port = if tail.is_empty() {
            default_port
        } else if let Some(port) = tail.strip_prefix(':') {
            parse_port(port, authority)?
        } else {
            return Err(format!("`{authority}` has an invalid port"));
        };
        (host, port)
    } else if let Some((host, port)) = authority.rsplit_once(':') {
        if host.contains(':') {
            (authority, default_port)
        } else {
            (host, parse_port(port, authority)?)
        }
    } else {
        (authority, default_port)
    };
    if host.is_empty() {
        return Err(format!("`{url}` has no host"));
    }
    if host
        .chars()
        .any(|ch| ch.is_whitespace() || ch.is_control() || ch == '%')
    {
        return Err(format!("`{host}` is not a valid host"));
    }
    Ok(UrlParts {
        secure,
        host: host.to_owned(),
        port,
        path,
    })
}

fn parse_port(port: &str, authority: &str) -> Result<u16, String> {
    if port.is_empty() || !port.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(format!("`{authority}` has an invalid port"));
    }
    port.parse()
        .map_err(|_| format!("`{port}` is not a port number"))
}

pub fn is_local_host(host: &str) -> bool {
    let host = host
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if host == "localhost"
        || host.ends_with(".localhost")
        || host.ends_with(".local")
        || host.ends_with(".internal")
    {
        return true;
    }
    if let Ok(ip) = host.parse::<Ipv4Addr>() {
        return is_local_v4(ip);
    }
    if let Ok(ip) = host.parse::<Ipv6Addr>() {
        return is_local_v6(ip);
    }
    false
}

pub fn is_local_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_local_v4(v4),
        IpAddr::V6(v6) => is_local_v6(v6),
    }
}

fn is_local_v4(ip: Ipv4Addr) -> bool {
    let [a, b, ..] = ip.octets();
    a == 0
        || a == 10
        || a == 127
        || (a == 100 && (64..=127).contains(&b))
        || (a == 169 && b == 254)
        || (a == 172 && (16..=31).contains(&b))
        || (a == 192 && b == 168)
        || a >= 224
}

fn is_local_v6(ip: Ipv6Addr) -> bool {
    if ip.is_loopback() || ip.is_unspecified() {
        return true;
    }
    if let Some(v4) = ip.to_ipv4() {
        return is_local_v4(v4);
    }
    let first = ip.segments()[0];
    (first & 0xfe00) == 0xfc00 || (first & 0xffc0) == 0xfe80
}

fn is_numeric_like(host: &str) -> bool {
    host.split('.').all(|part| {
        if part.is_empty() {
            return false;
        }
        if part.bytes().all(|byte| byte.is_ascii_digit()) {
            return true;
        }
        part.strip_prefix("0x")
            .or_else(|| part.strip_prefix("0X"))
            .is_some_and(|hex| !hex.is_empty() && hex.bytes().all(|byte| byte.is_ascii_hexdigit()))
    })
}

/// Parse `url` and refuse local/private destinations unless `allow_local` is
/// set. Hostnames are resolved so a public-looking name cannot reach a local
/// address.
pub fn check_url(url: &str, allow_local: bool) -> Result<UrlParts, String> {
    let parts = parse_url(url)?;
    validate_host(&parts, allow_local)?;
    Ok(parts)
}

fn validate_host(parts: &UrlParts, allow_local: bool) -> Result<(), String> {
    if allow_local {
        return Ok(());
    }
    if is_local_host(&parts.host) {
        return Err(local_error(&parts.host));
    }
    if parts.host.parse::<IpAddr>().is_ok() {
        return Ok(());
    }
    if is_numeric_like(&parts.host) {
        return Err(format!(
            "refusing non-canonical numeric host `{}`",
            parts.host
        ));
    }
    let addrs = (parts.host.as_str(), parts.port)
        .to_socket_addrs()
        .map_err(|err| format!("cannot resolve `{}`: {err}", parts.host))?;
    let mut found = false;
    for addr in addrs {
        found = true;
        if is_local_ip(addr.ip()) {
            return Err(format!(
                "refusing `{}`: it resolves to local address {}",
                parts.host,
                addr.ip()
            ));
        }
    }
    if !found {
        return Err(format!("`{}` did not resolve", parts.host));
    }
    Ok(())
}

fn local_error(host: &str) -> String {
    format!("refusing local address `{host}`: set allow_local in config to fetch local URLs")
}

fn origin(parts: &UrlParts) -> String {
    let scheme = if parts.secure { "https" } else { "http" };
    let host = if parts.host.contains(':') {
        format!("[{}]", parts.host)
    } else {
        parts.host.clone()
    };
    let default_port = if parts.secure { 443 } else { 80 };
    if parts.port == default_port {
        format!("{scheme}://{host}")
    } else {
        format!("{scheme}://{host}:{}", parts.port)
    }
}

pub fn resolve_redirect(parts: &UrlParts, location: &str) -> Result<String, String> {
    let location = location.trim();
    if location.is_empty() {
        return Err("redirect without a Location header".to_owned());
    }
    let has_scheme = location.find(':').is_some_and(|colon| {
        let path_start = location.find(['/', '?', '#']).unwrap_or(location.len());
        colon < path_start
    });
    if has_scheme {
        return Ok(location.to_owned());
    }
    if let Some(rest) = location.strip_prefix("//") {
        let scheme = if parts.secure { "https" } else { "http" };
        return Ok(format!("{scheme}://{rest}"));
    }
    let base_path = parts.path.split('?').next().unwrap_or("/");
    if location.starts_with('#') {
        return Ok(format!("{}{}", origin(parts), parts.path));
    }
    if location.starts_with('/') {
        return Ok(format!("{}{location}", origin(parts)));
    }
    if location.starts_with('?') {
        return Ok(format!("{}{base_path}{location}", origin(parts)));
    }
    let directory = match base_path.rfind('/') {
        Some(index) => &base_path[..=index],
        None => "/",
    };
    Ok(format!("{}{directory}{location}", origin(parts)))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fetched {
    pub status: u32,
    pub content_type: String,
    pub body: Vec<u8>,
    pub truncated: bool,
}

struct RawResponse {
    status: u32,
    content_type: String,
    location: Option<String>,
    body: Vec<u8>,
    truncated: bool,
}

struct Handle(*mut c_void);

impl Handle {
    fn is_null(&self) -> bool {
        self.0.is_null()
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: the handle came from a WinHttpOpen*/Connect call and is
            // closed exactly once here.
            unsafe {
                let _ = WinHttpCloseHandle(self.0);
            }
        }
    }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

fn is_redirect(status: u32) -> bool {
    matches!(status, 301 | 302 | 303 | 307 | 308)
}

/// GET `url`, following redirects manually so every hop is re-checked against
/// the local-address policy. Bounded by `max_bytes`, a deadline and `cancel`.
pub fn fetch(
    url: &str,
    allow_local: bool,
    max_bytes: usize,
    cancel: &dyn Fn() -> bool,
) -> Result<Fetched, String> {
    fetch_with(
        url,
        allow_local,
        max_bytes,
        cancel,
        |parts, max_bytes, deadline, cancel| fetch_once(parts, max_bytes, deadline, cancel),
    )
}

fn fetch_with(
    url: &str,
    allow_local: bool,
    max_bytes: usize,
    cancel: &dyn Fn() -> bool,
    mut request: impl FnMut(&UrlParts, usize, Instant, &dyn Fn() -> bool) -> Result<RawResponse, String>,
) -> Result<Fetched, String> {
    let deadline = Instant::now() + FETCH_TIMEOUT;
    let mut current = url.to_owned();
    for hop in 0..=MAX_REDIRECTS {
        if cancel() {
            return Err("cancelled".to_owned());
        }
        let parts = check_url(&current, allow_local)?;
        let response = request(&parts, max_bytes, deadline, cancel)?;
        if is_redirect(response.status) {
            if hop == MAX_REDIRECTS {
                return Err(format!("too many redirects (more than {MAX_REDIRECTS})"));
            }
            let Some(location) = response.location else {
                return Err(format!(
                    "HTTP {} redirect without a Location header",
                    response.status
                ));
            };
            current = resolve_redirect(&parts, &location)?;
            continue;
        }
        if (300..400).contains(&response.status) {
            return Err(format!("unexpected HTTP {} response", response.status));
        }
        return Ok(Fetched {
            status: response.status,
            content_type: response.content_type,
            body: response.body,
            truncated: response.truncated,
        });
    }
    Err(format!("too many redirects (more than {MAX_REDIRECTS})"))
}

fn fetch_once(
    parts: &UrlParts,
    max_bytes: usize,
    deadline: Instant,
    cancel: &dyn Fn() -> bool,
) -> Result<RawResponse, String> {
    if cancel() {
        return Err("cancelled".to_owned());
    }
    if Instant::now() >= deadline {
        return Err("webfetch timed out".to_owned());
    }
    let agent = wide("tking-agent/0.5");
    let host = wide(&parts.host);
    let path = wide(&parts.path);
    let verb = wide("GET");
    // SAFETY: WinHTTP calls use valid wide strings and handles kept alive in
    // `Handle` guards until the request finishes.
    unsafe {
        let session = Handle(WinHttpOpen(
            PCWSTR(agent.as_ptr()),
            WINHTTP_ACCESS_TYPE_DEFAULT_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        ));
        if session.is_null() {
            return Err("WinHttpOpen failed".to_owned());
        }
        WinHttpSetTimeouts(session.0, 10_000, 10_000, 10_000, 20_000)
            .map_err(|err| format!("cannot set timeouts: {err}"))?;
        let policy = WINHTTP_OPTION_REDIRECT_POLICY_NEVER.to_le_bytes();
        WinHttpSetOption(
            Some(session.0),
            WINHTTP_OPTION_REDIRECT_POLICY,
            Some(&policy),
        )
        .map_err(|err| format!("cannot disable redirects: {err}"))?;
        let connect = Handle(WinHttpConnect(
            session.0,
            PCWSTR(host.as_ptr()),
            parts.port,
            0,
        ));
        if connect.is_null() {
            return Err(format!("cannot connect to `{}`", parts.host));
        }
        let flags = if parts.secure {
            WINHTTP_FLAG_SECURE
        } else {
            windows::Win32::Networking::WinHttp::WINHTTP_OPEN_REQUEST_FLAGS(0)
        };
        let request = Handle(WinHttpOpenRequest(
            connect.0,
            PCWSTR(verb.as_ptr()),
            PCWSTR(path.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            flags,
        ));
        if request.is_null() {
            return Err("WinHttpOpenRequest failed".to_owned());
        }
        WinHttpSendRequest(request.0, None, None, 0, 0, 0)
            .map_err(|err| format!("request failed: {err}"))?;
        WinHttpReceiveResponse(request.0, std::ptr::null_mut())
            .map_err(|err| format!("response failed: {err}"))?;
        let status = status_code(request.0)?;
        let content_type = header_string(request.0, WINHTTP_QUERY_CONTENT_TYPE)?;
        let location = header_string(request.0, WINHTTP_QUERY_LOCATION)?;
        let mut body = Vec::new();
        let mut truncated = false;
        let mut buffer = [0u8; 8192];
        loop {
            if cancel() {
                return Err("cancelled".to_owned());
            }
            if Instant::now() >= deadline {
                return Err("webfetch timed out".to_owned());
            }
            let mut read = 0u32;
            WinHttpReadData(
                request.0,
                buffer.as_mut_ptr() as *mut c_void,
                buffer.len() as u32,
                &mut read,
            )
            .map_err(|err| format!("read failed: {err}"))?;
            if read == 0 {
                break;
            }
            let chunk = &buffer[..read as usize];
            let remaining = max_bytes.saturating_sub(body.len());
            if chunk.len() > remaining {
                body.extend_from_slice(&chunk[..remaining]);
                truncated = true;
                break;
            }
            body.extend_from_slice(chunk);
        }
        Ok(RawResponse {
            status,
            content_type,
            location: (!location.is_empty()).then_some(location),
            body,
            truncated,
        })
    }
}

unsafe fn status_code(request: *mut c_void) -> Result<u32, String> {
    let mut status = 0u32;
    let mut length = std::mem::size_of::<u32>() as u32;
    // SAFETY: `status` and `length` are valid out parameters for the call.
    unsafe {
        WinHttpQueryHeaders(
            request,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some(&mut status as *mut u32 as *mut c_void),
            &mut length,
            std::ptr::null_mut(),
        )
    }
    .map_err(|err| format!("status query failed: {err}"))?;
    Ok(status)
}

unsafe fn header_string(request: *mut c_void, flag: u32) -> Result<String, String> {
    let mut buffer = vec![0u16; 1024];
    let mut size = (buffer.len() * 2) as u32;
    // SAFETY: `buffer` is valid for `size` bytes and `size` is an in/out length.
    let result = unsafe {
        WinHttpQueryHeaders(
            request,
            flag,
            PCWSTR::null(),
            Some(buffer.as_mut_ptr() as *mut c_void),
            &mut size,
            std::ptr::null_mut(),
        )
    };
    if result.is_err() {
        return Ok(String::new());
    }
    let units = (size as usize / 2).min(buffer.len());
    let end = buffer[..units]
        .iter()
        .position(|&unit| unit == 0)
        .unwrap_or(units);
    Ok(String::from_utf16_lossy(&buffer[..end]))
}

pub fn truncate_output(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text.to_owned();
    }
    let marker = "\n… (truncated)";
    let keep = limit.saturating_sub(marker.chars().count());
    if keep == 0 {
        return text.chars().take(limit).collect();
    }
    let mut out: String = text.chars().take(keep).collect();
    out.push_str(marker);
    out
}

pub fn html_to_markdown(html: &str) -> String {
    convert_html(html, true)
}

pub fn html_to_text(html: &str) -> String {
    convert_html(html, false)
}

fn is_raw_tag(name: &str) -> bool {
    matches!(name, "script" | "style" | "noscript" | "svg" | "template")
}

fn find_ascii_case_insensitive(haystack: &str, needle: &str) -> Option<usize> {
    let haystack = haystack.as_bytes();
    let needle = needle.as_bytes();
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack
        .windows(needle.len())
        .position(|window| window.eq_ignore_ascii_case(needle))
}

fn find_tag_end(html: &str, start: usize) -> Option<usize> {
    let bytes = html.as_bytes();
    let mut quote: Option<u8> = None;
    let mut index = start + 1;
    while index < bytes.len() {
        let byte = bytes[index];
        match quote {
            Some(open) => {
                if byte == open {
                    quote = None;
                }
            }
            None => {
                if byte == b'"' || byte == b'\'' {
                    quote = Some(byte);
                } else if byte == b'>' {
                    return Some(index);
                }
            }
        }
        index += 1;
    }
    None
}

fn convert_html(html: &str, markdown: bool) -> String {
    let mut converter = Converter::new(markdown);
    let bytes = html.as_bytes();
    let mut index = 0usize;
    let mut text_start = 0usize;
    while index < bytes.len() {
        if bytes[index] != b'<' {
            index += 1;
            continue;
        }
        let next = bytes.get(index + 1).copied();
        if !matches!(
            next,
            Some(byte) if byte.is_ascii_alphabetic() || byte == b'/' || byte == b'!' || byte == b'?'
        ) {
            index += 1;
            continue;
        }
        if html[index..].starts_with("<!--") {
            if index > text_start {
                converter.text(&html[text_start..index]);
            }
            index = html[index + 4..]
                .find("-->")
                .map(|position| index + 4 + position + 3)
                .unwrap_or(bytes.len());
            text_start = index;
            continue;
        }
        let Some(end) = find_tag_end(html, index) else {
            break;
        };
        let inner = &html[index + 1..end];
        if inner.starts_with('!') {
            if index > text_start {
                converter.text(&html[text_start..index]);
            }
            index = end + 1;
            text_start = index;
            continue;
        }
        if index > text_start {
            converter.text(&html[text_start..index]);
        }
        let (closing, name, rest) = parse_tag(inner);
        if !closing && is_raw_tag(&name) {
            let close = format!("</{name}");
            index = match find_ascii_case_insensitive(&html[end + 1..], &close) {
                Some(position) => {
                    let close_start = end + 1 + position;
                    html[close_start..]
                        .find('>')
                        .map(|offset| close_start + offset + 1)
                        .unwrap_or(bytes.len())
                }
                None => bytes.len(),
            };
            text_start = index;
            continue;
        }
        converter.tag(&name, closing, rest);
        index = end + 1;
        text_start = index;
    }
    if text_start < bytes.len() {
        converter.text(&html[text_start..]);
    }
    converter.finish()
}

fn parse_tag(inner: &str) -> (bool, String, &str) {
    let mut rest = inner.trim_start();
    let closing = match rest.strip_prefix('/') {
        Some(after) => {
            rest = after;
            true
        }
        None => false,
    };
    let name_end = rest
        .find(|ch: char| ch.is_whitespace() || ch == '/')
        .unwrap_or(rest.len());
    let name = rest[..name_end].to_ascii_lowercase();
    (closing, name, &rest[name_end..])
}

fn attr(rest: &str, name: &str) -> Option<String> {
    let bytes = rest.as_bytes();
    let target = name.as_bytes();
    let mut index = 0usize;
    while index < bytes.len() {
        let byte = bytes[index];
        if byte.is_ascii_whitespace() || byte == b'/' {
            index += 1;
            continue;
        }
        let name_start = index;
        while index < bytes.len()
            && !bytes[index].is_ascii_whitespace()
            && bytes[index] != b'='
            && bytes[index] != b'/'
        {
            index += 1;
        }
        let matched = bytes[name_start..index].eq_ignore_ascii_case(target);
        while index < bytes.len() && bytes[index].is_ascii_whitespace() {
            index += 1;
        }
        let mut value: Option<(usize, usize)> = None;
        if index < bytes.len() && bytes[index] == b'=' {
            index += 1;
            while index < bytes.len() && bytes[index].is_ascii_whitespace() {
                index += 1;
            }
            if index < bytes.len() && (bytes[index] == b'"' || bytes[index] == b'\'') {
                let quote = bytes[index];
                index += 1;
                let value_start = index;
                while index < bytes.len() && bytes[index] != quote {
                    index += 1;
                }
                value = Some((value_start, index));
                if index < bytes.len() {
                    index += 1;
                }
            } else {
                let value_start = index;
                while index < bytes.len() && !bytes[index].is_ascii_whitespace() {
                    index += 1;
                }
                value = Some((value_start, index));
            }
        }
        if matched {
            return Some(match value {
                Some((start, end)) => decode_entities(&rest[start..end]),
                None => String::new(),
            });
        }
    }
    None
}

fn is_safe_href(href: &str) -> bool {
    let href = href.trim();
    if href.is_empty() {
        return false;
    }
    let lower = href.to_ascii_lowercase();
    if let Some(colon) = lower.find(':') {
        let path_start = lower.find(['/', '?', '#']).unwrap_or(lower.len());
        if colon < path_start {
            return matches!(&lower[..colon], "http" | "https" | "mailto");
        }
    }
    true
}

fn escape_markdown_url(url: &str) -> String {
    let mut out = String::with_capacity(url.len());
    for ch in url.chars() {
        if ch.is_control()
            || ch.is_whitespace()
            || matches!(
                ch,
                '(' | ')' | '<' | '>' | '"' | '\'' | '\\' | '[' | ']' | '`'
            )
        {
            let mut buffer = [0u8; 4];
            for byte in ch.encode_utf8(&mut buffer).as_bytes() {
                out.push_str(&format!("%{byte:02X}"));
            }
        } else {
            out.push(ch);
        }
    }
    out
}

fn sanitize_label(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .replace(['[', ']'], "")
}

struct Converter {
    markdown: bool,
    out: String,
    pending_space: bool,
    pre: bool,
    link: Option<String>,
}

impl Converter {
    fn new(markdown: bool) -> Converter {
        Converter {
            markdown,
            out: String::new(),
            pending_space: false,
            pre: false,
            link: None,
        }
    }

    fn text(&mut self, raw: &str) {
        let decoded = decode_entities(raw);
        self.push_decoded(&decoded);
    }

    fn push_decoded(&mut self, decoded: &str) {
        if decoded.is_empty() {
            return;
        }
        if self.pre {
            self.out
                .push_str(&decoded.replace("\r\n", "\n").replace('\r', "\n"));
            return;
        }
        for ch in decoded.chars() {
            if ch.is_whitespace() {
                self.pending_space = true;
            } else {
                self.flush_space();
                self.out.push(ch);
            }
        }
    }

    fn flush_space(&mut self) {
        if self.pending_space {
            if !self.out.is_empty() && !self.out.ends_with('\n') && !self.out.ends_with(' ') {
                self.out.push(' ');
            }
            self.pending_space = false;
        }
    }

    fn marker(&mut self, text: &str) {
        self.flush_space();
        self.out.push_str(text);
    }

    fn line_break(&mut self) {
        self.pending_space = false;
        while self.out.ends_with(' ') {
            self.out.pop();
        }
        if !self.out.is_empty() && !self.out.ends_with('\n') {
            self.out.push('\n');
        }
    }

    fn block_break(&mut self) {
        self.pending_space = false;
        while self.out.ends_with(' ') {
            self.out.pop();
        }
        if self.out.is_empty() {
            return;
        }
        if !self.out.ends_with('\n') {
            self.out.push('\n');
        }
        if !self.out.ends_with("\n\n") {
            self.out.push('\n');
        }
    }

    fn tag(&mut self, name: &str, closing: bool, rest: &str) {
        if self.pre && matches!(name, "strong" | "b" | "em" | "i" | "a" | "img" | "code") {
            return;
        }
        match name {
            "br" => self.line_break(),
            "hr" => {
                self.block_break();
                if self.markdown {
                    self.marker("---");
                }
                self.block_break();
            }
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "title" => {
                if closing {
                    self.block_break();
                } else {
                    self.block_break();
                    if self.markdown {
                        let level = if name == "title" {
                            1
                        } else {
                            usize::from(name.as_bytes()[1] - b'0')
                        };
                        self.marker(&format!("{} ", "#".repeat(level)));
                    }
                }
            }
            "p" | "div" | "section" | "article" | "main" | "header" | "footer" | "nav"
            | "aside" | "figure" | "figcaption" | "form" | "table" | "thead" | "tbody"
            | "tfoot" | "dl" | "dt" | "dd" | "address" | "details" | "summary" | "ul" | "ol" => {
                self.block_break();
            }
            "li" => {
                if closing {
                    self.line_break();
                } else {
                    self.line_break();
                    self.marker("- ");
                }
            }
            "blockquote" => {
                if closing {
                    self.block_break();
                } else {
                    self.block_break();
                    if self.markdown {
                        self.marker("> ");
                    }
                }
            }
            "pre" => {
                if closing {
                    self.pre = false;
                    self.pending_space = false;
                    if self.markdown {
                        while self.out.ends_with(' ') {
                            self.out.pop();
                        }
                        if !self.out.ends_with('\n') {
                            self.out.push('\n');
                        }
                        self.out.push_str("```");
                    }
                    self.block_break();
                } else {
                    self.block_break();
                    self.pre = true;
                    if self.markdown {
                        self.out.push_str("```\n");
                    }
                }
            }
            "code" => {
                if self.markdown {
                    self.marker("`");
                }
            }
            "strong" | "b" => {
                if self.markdown {
                    self.marker("**");
                }
            }
            "em" | "i" => {
                if self.markdown {
                    self.marker("*");
                }
            }
            "a" => {
                if closing {
                    if let Some(href) = self.link.take() {
                        self.marker(&format!("]({href})"));
                    }
                } else if self.markdown {
                    let href = attr(rest, "href").unwrap_or_default();
                    if is_safe_href(&href) {
                        self.flush_space();
                        self.out.push('[');
                        self.link = Some(escape_markdown_url(&href));
                    }
                }
            }
            "img" => {
                let src = attr(rest, "src").unwrap_or_default();
                let alt = sanitize_label(&attr(rest, "alt").unwrap_or_default());
                if self.markdown {
                    if !src.is_empty() && is_safe_href(&src) {
                        self.marker(&format!("![{alt}]({})", escape_markdown_url(&src)));
                    } else if !alt.is_empty() {
                        self.marker(&alt);
                    }
                } else if !alt.is_empty() {
                    self.push_decoded(&alt);
                }
            }
            "td" | "th" => {
                if closing {
                    if self.markdown {
                        self.marker(" | ");
                    } else {
                        self.text(" ");
                    }
                }
            }
            "tr" if closing => self.line_break(),
            _ => {}
        }
    }

    fn finish(self) -> String {
        let mut result = String::with_capacity(self.out.len());
        let mut blank_lines = 0usize;
        for line in self.out.lines() {
            let line = line.trim_end();
            if line.is_empty() {
                blank_lines += 1;
                if blank_lines <= 1 && !result.is_empty() {
                    result.push('\n');
                }
            } else {
                blank_lines = 0;
                result.push_str(line);
                result.push('\n');
            }
        }
        while result.ends_with('\n') {
            result.pop();
        }
        result
    }
}

fn decode_entities(text: &str) -> String {
    if !text.contains('&') {
        return text.to_owned();
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(position) = rest.find('&') {
        out.push_str(&rest[..position]);
        let after = &rest[position..];
        let entity_end = after[1..]
            .find(';')
            .map(|offset| offset + 1)
            .filter(|&end| end <= 12);
        if let Some(end) = entity_end
            && let Some(ch) = decode_entity(&after[1..end])
        {
            out.push(ch);
            rest = &after[end + 1..];
            continue;
        }
        out.push('&');
        rest = &after[1..];
    }
    out.push_str(rest);
    out
}

fn decode_entity(entity: &str) -> Option<char> {
    if let Some(number) = entity
        .strip_prefix("#x")
        .or_else(|| entity.strip_prefix("#X"))
    {
        let code = u32::from_str_radix(number, 16).ok()?;
        return safe_char(code);
    }
    if let Some(number) = entity.strip_prefix('#') {
        let code = number.parse::<u32>().ok()?;
        return safe_char(code);
    }
    Some(match entity {
        "amp" => '&',
        "lt" => '<',
        "gt" => '>',
        "quot" => '"',
        "apos" => '\'',
        "nbsp" => ' ',
        "colon" => ':',
        "sol" => '/',
        "bsol" => '\\',
        "lpar" => '(',
        "rpar" => ')',
        "lsqb" => '[',
        "rsqb" => ']',
        "quest" => '?',
        "num" => '#',
        "percnt" => '%',
        "commat" => '@',
        "semi" => ';',
        "excl" => '!',
        "period" => '.',
        "comma" => ',',
        "mdash" => '—',
        "ndash" => '–',
        "hellip" => '…',
        "copy" => '©',
        "reg" => '®',
        "trade" => '™',
        "laquo" => '«',
        "raquo" => '»',
        "rsquo" => '’',
        "lsquo" => '‘',
        "ldquo" => '“',
        "rdquo" => '”',
        "middot" => '·',
        "bull" => '•',
        "times" => '×',
        "deg" => '°',
        _ => return None,
    })
}

fn safe_char(code: u32) -> Option<char> {
    let ch = char::from_u32(code)?;
    if ch.is_control() && !matches!(ch, '\t' | '\n' | '\r') {
        return None;
    }
    Some(ch)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::thread;

    fn serve(responses: Vec<String>) -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        thread::spawn(move || {
            for response in responses {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                let mut buffer = [0u8; 2048];
                let mut request = Vec::new();
                loop {
                    match stream.read(&mut buffer) {
                        Ok(0) | Err(_) => break,
                        Ok(read) => {
                            request.extend_from_slice(&buffer[..read]);
                            if request.windows(4).any(|window| window == b"\r\n\r\n") {
                                break;
                            }
                        }
                    }
                }
                let _ = stream.write_all(response.as_bytes());
                let _ = stream.flush();
            }
        });
        port
    }

    fn ok_response(content_type: &str, body: &str) -> String {
        format!(
            "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
    }

    #[test]
    fn parse_url_accepts_http_https_and_rejects_other_schemes() {
        let parts = parse_url("https://example.com/a/b?x=1#frag").unwrap();
        assert!(parts.secure);
        assert_eq!(parts.host, "example.com");
        assert_eq!(parts.port, 443);
        assert_eq!(parts.path, "/a/b?x=1");
        let parts = parse_url("HTTP://Example.com/x").unwrap();
        assert!(!parts.secure);
        assert_eq!(parts.host, "Example.com");
        assert_eq!(parts.port, 80);
        let parts = parse_url("http://127.0.0.1:8080").unwrap();
        assert_eq!(parts.host, "127.0.0.1");
        assert_eq!(parts.port, 8080);
        assert_eq!(parts.path, "/");
        let parts = parse_url("http://example.com?q=1").unwrap();
        assert_eq!(parts.path, "/?q=1");
        let parts = parse_url("http://[::1]:9000/x").unwrap();
        assert_eq!(parts.host, "::1");
        assert_eq!(parts.port, 9000);
        let parts = parse_url("http://[::1]/").unwrap();
        assert_eq!(parts.host, "::1");
        assert_eq!(parts.port, 80);
        assert_eq!(parts.path, "/");
        let parts = parse_url("https://[2001:db8::1]/a").unwrap();
        assert_eq!(parts.host, "2001:db8::1");
        assert_eq!(parts.port, 443);
        assert_eq!(parts.path, "/a");
        for bad in [
            "ftp://example.com/x",
            "file:///C:/x",
            "javascript:alert(1)",
            "data:text/plain,hi",
            "https://",
            "http://user:pw@example.com/",
            "http://example.com:notaport/",
            "http://example.com/a b",
            "http://[fe80::1%25eth0]/",
        ] {
            assert!(parse_url(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn local_hosts_are_detected() {
        for host in [
            "localhost",
            "LOCALHOST.",
            "app.localhost",
            "127.0.0.1",
            "127.5.5.5",
            "10.0.0.1",
            "100.64.0.1",
            "192.168.1.10",
            "172.16.0.1",
            "172.31.255.255",
            "169.254.1.1",
            "0.0.0.0",
            "224.0.0.1",
            "255.255.255.255",
            "[::1]",
            "::1",
            "fc00::1",
            "fe80::1",
            "::ffff:127.0.0.1",
            "::127.0.0.1",
            "printer.local",
            "db.internal",
        ] {
            assert!(is_local_host(host), "{host}");
        }
        for host in [
            "example.com",
            "8.8.8.8",
            "172.32.0.1",
            "192.169.0.1",
            "[2001:db8::1]",
        ] {
            assert!(!is_local_host(host), "{host}");
        }
    }

    #[test]
    fn check_url_refuses_non_canonical_numeric_hosts() {
        for bad in [
            "http://2130706433/",
            "http://0x7f000001/",
            "http://127.1/",
            "http://0177.0.0.1/",
        ] {
            let err = check_url(bad, false).unwrap_err();
            assert!(err.contains("numeric"), "{bad}: {err}");
        }
        assert!(check_url("http://8.8.8.8/", false).is_ok());
    }

    #[test]
    fn redirects_are_resolved_and_rechecked_for_local_targets() {
        let start = parse_url("https://example.com/a/b?x=1").unwrap();
        assert_eq!(
            resolve_redirect(&start, "http://127.0.0.1:8080/admin").unwrap(),
            "http://127.0.0.1:8080/admin"
        );
        assert_eq!(
            resolve_redirect(&start, "/next").unwrap(),
            "https://example.com/next"
        );
        assert_eq!(
            resolve_redirect(&start, "page").unwrap(),
            "https://example.com/a/page"
        );
        assert_eq!(
            resolve_redirect(&start, "//other.example/x").unwrap(),
            "https://other.example/x"
        );
        assert_eq!(
            resolve_redirect(&start, "?y=2").unwrap(),
            "https://example.com/a/b?y=2"
        );
        assert_eq!(
            resolve_redirect(&start, "#top").unwrap(),
            "https://example.com/a/b?x=1"
        );
        let target = resolve_redirect(&start, "http://127.0.0.1:8080/admin").unwrap();
        let err = check_url(&target, false).unwrap_err();
        assert!(err.contains("local"), "{err}");
        let target = resolve_redirect(&start, "http://169.254.169.254/latest").unwrap();
        let err = check_url(&target, false).unwrap_err();
        assert!(err.contains("local"), "{err}");
        let target = resolve_redirect(&start, "file:///C:/x").unwrap();
        assert!(check_url(&target, false).is_err());
    }

    #[test]
    fn fetch_follows_redirects_and_reads_headers() {
        let port = serve(vec![
            "HTTP/1.1 302 Found\r\nLocation: /final\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                .to_owned(),
            ok_response("text/html; charset=utf-8", "<h1>Hi</h1>"),
        ]);
        let fetched = fetch(
            &format!("http://127.0.0.1:{port}/start"),
            true,
            MAX_BYTES,
            &|| false,
        )
        .unwrap();
        assert_eq!(fetched.status, 200);
        assert!(fetched.content_type.starts_with("text/html"));
        assert_eq!(String::from_utf8(fetched.body).unwrap(), "<h1>Hi</h1>");
        assert!(!fetched.truncated);
    }

    #[test]
    fn fetch_caps_redirect_hops() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        thread::spawn(move || {
            for _ in 0..20 {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                let mut buffer = [0u8; 2048];
                let _ = stream.read(&mut buffer);
                let response = format!(
                    "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:{port}/loop\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                );
                let _ = stream.write_all(response.as_bytes());
                let _ = stream.flush();
            }
        });
        let err = fetch(
            &format!("http://127.0.0.1:{port}/loop"),
            true,
            MAX_BYTES,
            &|| false,
        )
        .unwrap_err();
        assert!(err.contains("too many redirects"), "{err}");
    }

    #[test]
    fn fetch_stops_at_the_size_limit() {
        let body = "x".repeat(200);
        let port = serve(vec![ok_response("text/plain", &body)]);
        let fetched = fetch(&format!("http://127.0.0.1:{port}/"), true, 64, &|| false).unwrap();
        assert!(fetched.truncated);
        assert_eq!(fetched.body.len(), 64);
        let body = "y".repeat(64);
        let port = serve(vec![ok_response("text/plain", &body)]);
        let fetched = fetch(&format!("http://127.0.0.1:{port}/"), true, 64, &|| false).unwrap();
        assert!(!fetched.truncated);
        assert_eq!(fetched.body.len(), 64);
    }

    #[test]
    fn fetch_refuses_local_addresses_without_allow_local() {
        let err = fetch("http://127.0.0.1:1/", false, MAX_BYTES, &|| false).unwrap_err();
        assert!(err.contains("local"), "{err}");
        let err = fetch("http://localhost/", false, MAX_BYTES, &|| false).unwrap_err();
        assert!(err.contains("local"), "{err}");
        let err = fetch("file:///C:/x", true, MAX_BYTES, &|| false).unwrap_err();
        assert!(err.contains("http"), "{err}");
    }

    #[test]
    fn html_comments_with_quotes_do_not_break_conversion() {
        let md = html_to_markdown("<p>hi</p><!-- don't --><script>evil()</script><p>after</p>");
        assert!(md.contains("hi"), "{md}");
        assert!(md.contains("after"), "{md}");
        assert!(!md.contains("evil"), "{md}");
        assert!(!md.contains("<script"), "{md}");
        assert!(!md.contains("-->"), "{md}");
    }

    #[test]
    fn fetch_rechecks_every_redirect_hop() {
        let err = fetch_with(
            "http://8.8.8.8/start",
            false,
            MAX_BYTES,
            &|| false,
            |_, _, _, _| {
                Ok(RawResponse {
                    status: 302,
                    content_type: String::new(),
                    location: Some("http://127.0.0.1:8080/admin".to_owned()),
                    body: Vec::new(),
                    truncated: false,
                })
            },
        )
        .unwrap_err();
        assert!(err.contains("local"), "{err}");
    }

    #[test]
    fn fetch_honours_cancel() {
        let err = fetch("http://127.0.0.1:1/", true, MAX_BYTES, &|| true).unwrap_err();
        assert_eq!(err, "cancelled");
    }

    #[test]
    fn html_to_markdown_converts_structure_and_drops_scripts() {
        let html = "<html><head><title>Page</title><style>p{color:red}</style></head><body><h1>Hello &amp; world</h1><p>Some <b>bold</b> and <a href=\"https://example.com/x?a=1&amp;b=2\">a link</a>.</p><ul><li>one</li><li>two</li></ul><pre><code>let x = 1;\nlet y = 2;</code></pre><script>alert(1)</script></body></html>";
        let md = html_to_markdown(html);
        assert!(md.contains("# Page"), "{md}");
        assert!(md.contains("# Hello & world"), "{md}");
        assert!(
            md.contains("Some **bold** and [a link](https://example.com/x?a=1&b=2)."),
            "{md}"
        );
        assert!(md.contains("- one\n- two"), "{md}");
        assert!(md.contains("```\nlet x = 1;\nlet y = 2;\n```"), "{md}");
        assert!(!md.contains("alert"), "{md}");
        assert!(!md.contains("color:red"), "{md}");
        assert!(!md.contains('<'), "{md}");
    }

    #[test]
    fn html_parser_keeps_bare_less_than_and_quoted_gt() {
        assert_eq!(
            html_to_markdown("<p>a < b and c > d</p>"),
            "a < b and c > d"
        );
        assert_eq!(
            html_to_markdown("<a title=\"a > b\" href=\"https://x.test/\">link</a>"),
            "[link](https://x.test/)"
        );
        assert_eq!(
            html_to_markdown("<a title='x href=\"https://evil\"' href=\"https://good\">t</a>"),
            "[t](https://good)"
        );
        let md = html_to_markdown("<pre><code>if a < b { c = **x**; }</code></pre>");
        assert!(md.contains("if a < b { c = **x**; }"), "{md}");
    }

    #[test]
    fn html_to_markdown_drops_unsafe_links_and_escapes_destinations() {
        let md = html_to_markdown(
            "<p><a href=\"javascript&colon;alert(1)\">click</a> <a href=\"/docs\">docs</a></p>",
        );
        assert!(md.contains("click"), "{md}");
        assert!(!md.contains("javascript"), "{md}");
        assert!(md.contains("[docs](/docs)"), "{md}");
        let md = html_to_markdown("<a href=\"https://example.com/a_(b)?x=1\">ok</a>");
        assert!(
            md.contains("[ok](https://example.com/a_%28b%29?x=1)"),
            "{md}"
        );
        let md = html_to_markdown("<a href=\"https://x/](javascript:alert(1))\">x</a>");
        assert!(!md.contains("](javascript"), "{md}");
        assert!(md.contains("%5D%28javascript"), "{md}");
    }

    #[test]
    fn html_to_text_strips_tags_and_keeps_blocks() {
        let html = "<h1>Title</h1><p>One <a href=\"/x\">link</a><br>Two &mdash; end</p><img alt=\"a &amp; b\"><script>bad()</script>";
        let text = html_to_text(html);
        assert!(text.contains("Title"), "{text}");
        assert!(text.contains("One link"), "{text}");
        assert!(text.contains("Two — end"), "{text}");
        assert!(text.contains("a & b"), "{text}");
        assert!(!text.contains("&amp;"), "{text}");
        assert!(!text.contains('<'), "{text}");
        assert!(!text.contains("bad"), "{text}");
    }

    #[test]
    fn truncate_output_keeps_the_limit_and_marks_cut_text() {
        assert_eq!(truncate_output("short", 10), "short");
        let cut = truncate_output(&"a".repeat(30), 20);
        assert_eq!(cut.chars().count(), 20, "{cut}");
        assert!(cut.contains("truncated"), "{cut}");
    }
}

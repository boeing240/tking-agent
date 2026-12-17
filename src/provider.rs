use std::collections::BTreeMap;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use windows::Win32::Networking::WinHttp::{
    WINHTTP_ACCESS_TYPE_DEFAULT_PROXY, WINHTTP_FLAG_SECURE, WINHTTP_QUERY_FLAG_NUMBER,
    WINHTTP_QUERY_STATUS_CODE, WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest,
    WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest,
    WinHttpSetTimeouts,
};
use windows::core::PCWSTR;

use crate::config::{Config, ProviderConfig, ProviderKind, key_for};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Message {
    pub role: String,
    pub content: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_calls: Vec<ToolCall>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub tool_call_id: String,
}

impl Message {
    pub fn user(content: impl Into<String>) -> Message {
        Message {
            role: "user".to_owned(),
            content: content.into(),
            tool_calls: Vec::new(),
            tool_call_id: String::new(),
        }
    }

    pub fn assistant(content: impl Into<String>) -> Message {
        Message {
            role: "assistant".to_owned(),
            content: content.into(),
            tool_calls: Vec::new(),
            tool_call_id: String::new(),
        }
    }

    pub fn system(content: impl Into<String>) -> Message {
        Message {
            role: "system".to_owned(),
            content: content.into(),
            tool_calls: Vec::new(),
            tool_call_id: String::new(),
        }
    }

    pub fn tool(tool_call_id: impl Into<String>, content: impl Into<String>) -> Message {
        Message {
            role: "tool".to_owned(),
            content: content.into(),
            tool_calls: Vec::new(),
            tool_call_id: tool_call_id.into(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
    pub parameters: Value,
}

#[derive(Debug, Clone)]
pub struct Request {
    pub model: String,
    pub messages: Vec<Message>,
    pub tools: Vec<ToolSpec>,
    pub max_tokens: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StreamEvent {
    Text(String),
    ToolCall(ToolCall),
    Usage { input: u64, output: u64 },
    Done,
}

pub trait Provider: Send + Sync {
    fn name(&self) -> &str;
    fn model(&self) -> &str;
    fn stream(
        &self,
        request: &Request,
        on_event: &mut dyn FnMut(StreamEvent),
    ) -> Result<(), String>;
}

pub fn create(config: &Config, name: &str) -> Result<Arc<dyn Provider>, String> {
    let provider_config = config.resolve_model(name)?;
    let key = key_for(&provider_config.name).unwrap_or_default();
    if key.is_empty() && !is_local(&provider_config.base_url) {
        return Err(format!(
            "no key for `{}`; run `agent --set-key {}` or set TKING_AGENT_KEY_{}",
            provider_config.name,
            provider_config.name,
            provider_config.name.to_ascii_uppercase().replace('-', "_")
        ));
    }
    Ok(Arc::new(HttpProvider {
        config: provider_config,
        key,
    }))
}

pub fn create_profile(config: &Config, profile_name: &str) -> Result<Arc<dyn Provider>, String> {
    if config.profile(profile_name).is_none() {
        return Err(format!("unknown profile `{profile_name}`"));
    }
    create(config, profile_name)
}

fn is_local(base_url: &str) -> bool {
    base_url.contains("127.0.0.1") || base_url.contains("localhost") || base_url.contains("[::1]")
}

struct HttpProvider {
    config: ProviderConfig,
    key: String,
}

impl Provider for HttpProvider {
    fn name(&self) -> &str {
        &self.config.name
    }

    fn model(&self) -> &str {
        &self.config.model
    }

    fn stream(
        &self,
        request: &Request,
        on_event: &mut dyn FnMut(StreamEvent),
    ) -> Result<(), String> {
        match self.config.kind {
            ProviderKind::Openai => self.stream_openai(request, on_event),
            ProviderKind::Anthropic => self.stream_anthropic(request, on_event),
        }
    }
}

impl HttpProvider {
    fn stream_openai(
        &self,
        request: &Request,
        on_event: &mut dyn FnMut(StreamEvent),
    ) -> Result<(), String> {
        let url = format!(
            "{}/chat/completions",
            self.config.base_url.trim_end_matches('/')
        );
        let mut messages = Vec::new();
        for message in &request.messages {
            match message.role.as_str() {
                "assistant" => {
                    let mut item = json!({"role": "assistant", "content": message.content});
                    if !message.tool_calls.is_empty() {
                        let calls: Vec<Value> = message
                            .tool_calls
                            .iter()
                            .map(|call| {
                                json!({
                                    "id": call.id,
                                    "type": "function",
                                    "function": {"name": call.name, "arguments": call.arguments}
                                })
                            })
                            .collect();
                        item["tool_calls"] = Value::Array(calls);
                    }
                    messages.push(item);
                }
                "tool" => messages.push(json!({
                    "role": "tool",
                    "tool_call_id": message.tool_call_id,
                    "content": message.content
                })),
                role => messages.push(json!({"role": role, "content": message.content})),
            }
        }
        let tools: Vec<Value> = request
            .tools
            .iter()
            .map(|tool| {
                json!({
                    "type": "function",
                    "function": {
                        "name": tool.name,
                        "description": tool.description,
                        "parameters": tool.parameters
                    }
                })
            })
            .collect();
        let mut body = json!({
            "model": request.model,
            "messages": messages,
            "stream": true,
            "stream_options": {"include_usage": true}
        });
        if !tools.is_empty() {
            body["tools"] = Value::Array(tools);
        }
        if let Some(max_tokens) = request.max_tokens {
            body["max_tokens"] = json!(max_tokens);
        }
        let headers = [
            format!("Authorization: Bearer {}", self.key),
            "Content-Type: application/json".to_owned(),
            "Accept: text/event-stream".to_owned(),
        ];
        let mut tool_calls: BTreeMap<u64, ToolCall> = BTreeMap::new();
        let mut usage: Option<(u64, u64)> = None;
        post_sse(&url, &headers, &body.to_string(), &mut |line| {
            let Some(data) = line.strip_prefix("data:") else {
                return Ok(());
            };
            let data = data.trim();
            if data == "[DONE]" {
                return Ok(());
            }
            let Ok(value) = serde_json::from_str::<Value>(data) else {
                return Ok(());
            };
            if let Some(delta) = value["choices"][0]["delta"].as_object() {
                if let Some(text) = delta.get("content").and_then(Value::as_str)
                    && !text.is_empty()
                {
                    on_event(StreamEvent::Text(text.to_owned()));
                }
                if let Some(calls) = delta.get("tool_calls").and_then(Value::as_array) {
                    for call in calls {
                        let index = call["index"].as_u64().unwrap_or(0);
                        let entry = tool_calls.entry(index).or_insert_with(|| ToolCall {
                            id: String::new(),
                            name: String::new(),
                            arguments: String::new(),
                        });
                        if let Some(id) = call["id"].as_str() {
                            entry.id = id.to_owned();
                        }
                        if let Some(name) = call["function"]["name"].as_str() {
                            entry.name.push_str(name);
                        }
                        if let Some(args) = call["function"]["arguments"].as_str() {
                            entry.arguments.push_str(args);
                        }
                    }
                }
            }
            if let Some(usage_value) = value.get("usage").and_then(Value::as_object) {
                let input = usage_value
                    .get("prompt_tokens")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let output = usage_value
                    .get("completion_tokens")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                usage = Some((input, output));
            }
            Ok(())
        })?;
        for (_, call) in tool_calls {
            if !call.name.is_empty() {
                on_event(StreamEvent::ToolCall(call));
            }
        }
        if let Some((input, output)) = usage {
            on_event(StreamEvent::Usage { input, output });
        }
        on_event(StreamEvent::Done);
        Ok(())
    }

    fn stream_anthropic(
        &self,
        request: &Request,
        on_event: &mut dyn FnMut(StreamEvent),
    ) -> Result<(), String> {
        let base = self.config.base_url.trim_end_matches('/');
        let url = if base.ends_with("/v1") {
            format!("{base}/messages")
        } else {
            format!("{base}/v1/messages")
        };
        let mut system_parts = Vec::new();
        let mut messages = Vec::new();
        for message in &request.messages {
            match message.role.as_str() {
                "system" => system_parts.push(message.content.clone()),
                "assistant" => {
                    let mut blocks = Vec::new();
                    if !message.content.is_empty() {
                        blocks.push(json!({"type": "text", "text": message.content}));
                    }
                    for call in &message.tool_calls {
                        let input: Value =
                            serde_json::from_str(&call.arguments).unwrap_or_else(|_| json!({}));
                        blocks.push(json!({
                            "type": "tool_use",
                            "id": call.id,
                            "name": call.name,
                            "input": input
                        }));
                    }
                    messages.push(json!({
                        "role": "assistant",
                        "content": if blocks.is_empty() { json!("") } else { Value::Array(blocks) }
                    }));
                }
                "tool" => messages.push(json!({
                    "role": "user",
                    "content": [{
                        "type": "tool_result",
                        "tool_use_id": message.tool_call_id,
                        "content": message.content
                    }]
                })),
                _ => messages.push(json!({"role": "user", "content": message.content})),
            }
        }
        let tools: Vec<Value> = request
            .tools
            .iter()
            .map(|tool| {
                json!({
                    "name": tool.name,
                    "description": tool.description,
                    "input_schema": tool.parameters
                })
            })
            .collect();
        let mut body = json!({
            "model": request.model,
            "messages": messages,
            "max_tokens": request.max_tokens.unwrap_or(1024),
            "stream": true
        });
        if !system_parts.is_empty() {
            body["system"] = json!(system_parts.join("\n\n"));
        }
        if !tools.is_empty() {
            body["tools"] = Value::Array(tools);
        }
        let headers = [
            format!("x-api-key: {}", self.key),
            "anthropic-version: 2023-06-01".to_owned(),
            "Content-Type: application/json".to_owned(),
            "Accept: text/event-stream".to_owned(),
        ];
        let mut tool_calls: BTreeMap<u64, ToolCall> = BTreeMap::new();
        let mut input_tokens = 0u64;
        let mut output_tokens = 0u64;
        post_sse(&url, &headers, &body.to_string(), &mut |line| {
            let Some(data) = line.strip_prefix("data:") else {
                return Ok(());
            };
            let Ok(value) = serde_json::from_str::<Value>(data.trim()) else {
                return Ok(());
            };
            match value["type"].as_str().unwrap_or_default() {
                "message_start" => {
                    input_tokens = value["message"]["usage"]["input_tokens"]
                        .as_u64()
                        .unwrap_or(input_tokens);
                }
                "content_block_start" => {
                    let block = &value["content_block"];
                    if block["type"] == "tool_use" {
                        let index = value["index"].as_u64().unwrap_or(0);
                        tool_calls.insert(
                            index,
                            ToolCall {
                                id: block["id"].as_str().unwrap_or_default().to_owned(),
                                name: block["name"].as_str().unwrap_or_default().to_owned(),
                                arguments: String::new(),
                            },
                        );
                    }
                }
                "content_block_delta" => {
                    let delta = &value["delta"];
                    match delta["type"].as_str().unwrap_or_default() {
                        "text_delta" => {
                            if let Some(text) = delta["text"].as_str()
                                && !text.is_empty()
                            {
                                on_event(StreamEvent::Text(text.to_owned()));
                            }
                        }
                        "input_json_delta" => {
                            let index = value["index"].as_u64().unwrap_or(0);
                            if let Some(call) = tool_calls.get_mut(&index)
                                && let Some(part) = delta["partial_json"].as_str()
                            {
                                call.arguments.push_str(part);
                            }
                        }
                        _ => {}
                    }
                }
                "content_block_stop" => {
                    let index = value["index"].as_u64().unwrap_or(0);
                    if let Some(call) = tool_calls.remove(&index)
                        && !call.name.is_empty()
                    {
                        on_event(StreamEvent::ToolCall(call));
                    }
                }
                "message_delta" => {
                    output_tokens = value["usage"]["output_tokens"]
                        .as_u64()
                        .unwrap_or(output_tokens);
                }
                _ => {}
            }
            Ok(())
        })?;
        if input_tokens > 0 || output_tokens > 0 {
            on_event(StreamEvent::Usage {
                input: input_tokens,
                output: output_tokens,
            });
        }
        on_event(StreamEvent::Done);
        Ok(())
    }
}

struct UrlParts {
    secure: bool,
    host: String,
    port: u16,
    path: String,
}

fn parse_url(url: &str) -> Result<UrlParts, String> {
    let (secure, rest) = if let Some(rest) = url.strip_prefix("https://") {
        (true, rest)
    } else if let Some(rest) = url.strip_prefix("http://") {
        (false, rest)
    } else {
        return Err(format!("unsupported url `{url}`"));
    };
    let (authority, path) = match rest.split_once('/') {
        Some((authority, path)) => (authority, format!("/{path}")),
        None => (rest, "/".to_owned()),
    };
    let (host, port) = match authority.rsplit_once(':') {
        Some((host, port)) if port.chars().all(|c| c.is_ascii_digit()) && !port.is_empty() => (
            host.to_owned(),
            port.parse::<u16>().map_err(|err| err.to_string())?,
        ),
        _ => (authority.to_owned(), if secure { 443 } else { 80 }),
    };
    Ok(UrlParts {
        secure,
        host,
        port,
        path,
    })
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Splits the response byte stream into SSE lines. Decoding waits for a whole
/// line, so a multi-byte UTF-8 character split across two reads is not
/// replaced with U+FFFD.
struct SseBuffer {
    pending: Vec<u8>,
}

impl SseBuffer {
    fn new() -> SseBuffer {
        SseBuffer {
            pending: Vec::new(),
        }
    }

    fn push(&mut self, bytes: &[u8]) -> Vec<String> {
        self.pending.extend_from_slice(bytes);
        let mut lines = Vec::new();
        while let Some(index) = self.pending.iter().position(|&byte| byte == b'\n') {
            let mut line: Vec<u8> = self.pending.drain(..=index).collect();
            line.pop();
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            lines.push(String::from_utf8_lossy(&line).into_owned());
        }
        lines
    }

    fn finish(&mut self) -> Option<String> {
        if self.pending.is_empty() {
            return None;
        }
        let mut line = std::mem::take(&mut self.pending);
        if line.last() == Some(&b'\r') {
            line.pop();
        }
        Some(String::from_utf8_lossy(&line).into_owned())
    }
}

struct Handle(*mut std::ffi::c_void);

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

fn post_sse(
    url: &str,
    headers: &[String],
    body: &str,
    on_line: &mut dyn FnMut(&str) -> Result<(), String>,
) -> Result<(), String> {
    let parts = parse_url(url)?;
    let agent = wide("tking-agent/0.1");
    // SAFETY: WinHTTP calls use valid wide strings and handles kept alive in
    // `Handle` guards until the request finishes.
    unsafe {
        let session = WinHttpOpen(
            PCWSTR(agent.as_ptr()),
            WINHTTP_ACCESS_TYPE_DEFAULT_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        );
        if session.is_null() {
            return Err("WinHttpOpen failed".to_owned());
        }
        let session = Handle(session);
        let _ = WinHttpSetTimeouts(session.0, 15000, 15000, 30000, 120000);
        let host = wide(&parts.host);
        let connect = WinHttpConnect(session.0, PCWSTR(host.as_ptr()), parts.port, 0);
        if connect.is_null() {
            return Err("WinHttpConnect failed".to_owned());
        }
        let connect = Handle(connect);
        let verb = wide("POST");
        let path = wide(&parts.path);
        let flags = if parts.secure {
            WINHTTP_FLAG_SECURE
        } else {
            windows::Win32::Networking::WinHttp::WINHTTP_OPEN_REQUEST_FLAGS(0)
        };
        let request = WinHttpOpenRequest(
            connect.0,
            PCWSTR(verb.as_ptr()),
            PCWSTR(path.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            flags,
        );
        if request.is_null() {
            return Err("WinHttpOpenRequest failed".to_owned());
        }
        let request = Handle(request);
        let header_text = format!("{}\r\n", headers.join("\r\n"));
        let header_wide: Vec<u16> = header_text.encode_utf16().collect();
        WinHttpSendRequest(
            request.0,
            Some(&header_wide),
            Some(body.as_ptr() as *const std::ffi::c_void),
            body.len() as u32,
            body.len() as u32,
            0,
        )
        .map_err(|err| format!("request failed: {err}"))?;
        WinHttpReceiveResponse(request.0, std::ptr::null_mut())
            .map_err(|err| format!("response failed: {err}"))?;
        let mut status: u32 = 0;
        let mut status_len = std::mem::size_of::<u32>() as u32;
        let _ = WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some(&mut status as *mut u32 as *mut std::ffi::c_void),
            &mut status_len,
            std::ptr::null_mut(),
        );
        let mut buffer = [0u8; 512];
        let mut lines = SseBuffer::new();
        let mut error_body: Vec<u8> = Vec::new();
        loop {
            let mut read = 0u32;
            WinHttpReadData(
                request.0,
                buffer.as_mut_ptr() as *mut std::ffi::c_void,
                buffer.len() as u32,
                &mut read,
            )
            .map_err(|err| format!("read failed: {err}"))?;
            if read == 0 {
                break;
            }
            let chunk = &buffer[..read as usize];
            if status >= 400 {
                error_body.extend_from_slice(chunk);
                continue;
            }
            for line in lines.push(chunk) {
                on_line(&line)?;
            }
        }
        if status >= 400 {
            let body = String::from_utf8_lossy(&error_body);
            return Err(format!(
                "HTTP {status}: {}",
                body.trim().chars().take(400).collect::<String>()
            ));
        }
        if let Some(line) = lines.finish()
            && !line.trim().is_empty()
        {
            on_line(&line)?;
        }
    }
    Ok(())
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::thread;

    pub struct FixtureServer {
        pub port: u16,
        pub captured: Arc<std::sync::Mutex<String>>,
    }

    pub fn serve_once(response_body: &'static str) -> FixtureServer {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let captured = Arc::new(std::sync::Mutex::new(String::new()));
        let captured_clone = Arc::clone(&captured);
        thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut request = Vec::new();
                let mut buffer = [0u8; 1024];
                let mut header_end = None;
                let mut content_length = 0usize;
                loop {
                    let read = match stream.read(&mut buffer) {
                        Ok(0) | Err(_) => break,
                        Ok(read) => read,
                    };
                    request.extend_from_slice(&buffer[..read]);
                    if header_end.is_none()
                        && let Some(position) = request.windows(4).position(|w| w == b"\r\n\r\n")
                    {
                        header_end = Some(position + 4);
                        let headers = String::from_utf8_lossy(&request[..position]);
                        for line in headers.lines() {
                            if let Some(value) =
                                line.to_ascii_lowercase().strip_prefix("content-length:")
                            {
                                content_length = value.trim().parse().unwrap_or(0);
                            }
                        }
                    }
                    if let Some(end) = header_end
                        && request.len() >= end + content_length
                    {
                        break;
                    }
                }
                *captured_clone.lock().unwrap() = String::from_utf8_lossy(&request).into_owned();
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    response_body.len(),
                    response_body
                );
                let _ = stream.write_all(response.as_bytes());
                let _ = stream.flush();
            }
        });
        FixtureServer { port, captured }
    }

    fn collect(provider: &dyn Provider, request: &Request) -> Vec<StreamEvent> {
        let mut events = Vec::new();
        provider
            .stream(request, &mut |event| events.push(event))
            .unwrap();
        events
    }

    #[test]
    fn openai_streams_text_tool_call_and_usage() {
        let body = "data: {\"choices\":[{\"delta\":{\"content\":\"Hi \"}}]}\n\ndata: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_1\",\"function\":{\"name\":\"read\",\"arguments\":\"{\\\"path\\\":\"}}]}}]}\n\ndata: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"\\\"a.txt\\\"}\"}}]}}]}\n\ndata: {\"choices\":[],\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":5}}\n\ndata: [DONE]\n\n";
        let server = serve_once(body);
        let provider = HttpProvider {
            config: ProviderConfig {
                name: "openai".to_owned(),
                kind: ProviderKind::Openai,
                base_url: format!("http://127.0.0.1:{}", server.port),
                model: "test-model".to_owned(),
                context_window: None,
            },
            key: "secret".to_owned(),
        };
        let request = Request {
            model: "test-model".to_owned(),
            messages: vec![Message::user("hi")],
            tools: vec![ToolSpec {
                name: "read".to_owned(),
                description: "read a file".to_owned(),
                parameters: json!({"type":"object"}),
            }],
            max_tokens: Some(128),
        };
        let events = collect(&provider, &request);
        assert!(events.contains(&StreamEvent::Text("Hi ".to_owned())));
        assert!(events.contains(&StreamEvent::ToolCall(ToolCall {
            id: "call_1".to_owned(),
            name: "read".to_owned(),
            arguments: "{\"path\":\"a.txt\"}".to_owned(),
        })));
        assert!(events.contains(&StreamEvent::Usage {
            input: 10,
            output: 5
        }));
        assert_eq!(events.last(), Some(&StreamEvent::Done));
        let captured = server.captured.lock().unwrap().clone();
        assert!(captured.contains("Authorization: Bearer secret"));
        assert!(captured.contains("\"stream\":true"));
        assert!(captured.contains("\"tools\":["));
    }

    #[test]
    fn anthropic_streams_text_tool_use_and_usage() {
        let body = "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":12}}}\n\nevent: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\nevent: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"Hello\"}}\n\nevent: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"tool_use\",\"id\":\"toolu_1\",\"name\":\"read\"}}\n\nevent: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"path\\\":\\\"a.txt\\\"}\"}}\n\nevent: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":1}\n\nevent: message_delta\ndata: {\"type\":\"message_delta\",\"usage\":{\"output_tokens\":7}}\n\nevent: message_stop\ndata: {\"type\":\"message_stop\"}\n\n";
        let server = serve_once(body);
        let provider = HttpProvider {
            config: ProviderConfig {
                name: "anthropic".to_owned(),
                kind: ProviderKind::Anthropic,
                base_url: format!("http://127.0.0.1:{}", server.port),
                model: "claude-test".to_owned(),
                context_window: None,
            },
            key: "secret".to_owned(),
        };
        let mut assistant = Message::assistant("earlier");
        assistant.tool_calls.push(ToolCall {
            id: "toolu_0".to_owned(),
            name: "read".to_owned(),
            arguments: "{\"path\":\"b.txt\"}".to_owned(),
        });
        let request = Request {
            model: "claude-test".to_owned(),
            messages: vec![
                Message::system("be brief"),
                Message::user("hi"),
                assistant,
                Message::tool("toolu_0", "data"),
            ],
            tools: vec![ToolSpec {
                name: "read".to_owned(),
                description: "read a file".to_owned(),
                parameters: json!({"type":"object"}),
            }],
            max_tokens: Some(256),
        };
        let events = collect(&provider, &request);
        assert!(events.contains(&StreamEvent::Text("Hello".to_owned())));
        assert!(events.contains(&StreamEvent::ToolCall(ToolCall {
            id: "toolu_1".to_owned(),
            name: "read".to_owned(),
            arguments: "{\"path\":\"a.txt\"}".to_owned(),
        })));
        assert!(events.contains(&StreamEvent::Usage {
            input: 12,
            output: 7
        }));
        let captured = server.captured.lock().unwrap().clone();
        assert!(captured.contains("x-api-key: secret"));
        assert!(captured.contains("anthropic-version: 2023-06-01"));
        assert!(captured.contains("\"input_schema\""));
        assert!(captured.contains("\"system\":\"be brief\""));
    }

    #[test]
    fn profile_uses_the_provider_endpoint_with_the_profile_model() {
        let mut config = Config::default();
        config.providers.push(ProviderConfig {
            name: "local".to_owned(),
            kind: ProviderKind::Openai,
            base_url: "http://127.0.0.1:1".to_owned(),
            model: "base-model".to_owned(),
            context_window: None,
        });
        config.profiles.insert(
            "smol".to_owned(),
            crate::config::ProfileConfig {
                provider: "local".to_owned(),
                model: Some("small-model".to_owned()),
                context_window: None,
            },
        );
        let provider = create(&config, "smol").unwrap();
        assert_eq!(provider.name(), "local");
        assert_eq!(provider.model(), "small-model");
        let profile = create_profile(&config, "smol").unwrap();
        assert_eq!(profile.model(), "small-model");
        let err = create_profile(&config, "local").err().unwrap();
        assert!(err.contains("unknown profile `local`"), "{err}");
    }

    #[test]
    fn sse_buffer_keeps_a_character_split_across_reads() {
        let text = "data: {\"t\":\"привет\"}\r\n";
        let bytes = text.as_bytes();
        let split = bytes.iter().position(|&byte| byte >= 0x80).unwrap() + 1;
        let mut buffer = SseBuffer::new();
        assert!(buffer.push(&bytes[..split]).is_empty());
        let lines = buffer.push(&bytes[split..]);
        assert_eq!(lines, vec!["data: {\"t\":\"привет\"}".to_owned()]);
        assert!(!lines[0].contains('\u{fffd}'));
    }

    #[test]
    fn url_parsing_handles_ports_and_paths() {
        let parts = parse_url("https://api.example.com/v1/chat").unwrap();
        assert!(parts.secure);
        assert_eq!(parts.host, "api.example.com");
        assert_eq!(parts.port, 443);
        assert_eq!(parts.path, "/v1/chat");
        let parts = parse_url("http://127.0.0.1:8080/x").unwrap();
        assert!(!parts.secure);
        assert_eq!(parts.port, 8080);
    }
}

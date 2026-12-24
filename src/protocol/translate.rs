//! 协议翻译：Responses <-> Chat Completions，以及 Anthropic Messages <-> Responses。
//!
//! 内部主协议是 OpenAI Responses：
//! - 入站 Responses 可直接透传（wire=responses）或翻成 Chat（wire=chat）
//! - 入站 Anthropic Messages 先翻成 Responses，再走同一条出站链路
//! - 出站响应/SSE 再翻回客户端需要的协议

use std::collections::{BTreeMap, HashMap};

use indexmap::IndexMap;
use serde_json::{json, Map, Value};
use thiserror::Error;
use uuid::Uuid;

use crate::config::ProviderConfig;
use crate::usage::{anthropic_usage_from_responses, TokenUsage};

#[derive(Debug, Error)]
#[error("{0}")]
pub struct TranslationError(pub String);

const UNSUPPORTED_TOOL_TYPES: &[&str] = &[
    "web_search",
    "web_search_preview",
    "file_search",
    "code_interpreter",
    "computer_use_preview",
    "image_generation",
    "mcp",
];

fn new_id(prefix: &str) -> String {
    format!("{prefix}_{}", Uuid::new_v4().simple())
}

fn short_id(prefix: &str) -> String {
    let s = Uuid::new_v4().simple().to_string();
    format!("{prefix}_{}", &s[..12])
}

fn get<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    v.as_object().and_then(|o| o.get(key))
}

fn get_str(v: &Value, key: &str) -> Option<String> {
    get(v, key).and_then(|x| x.as_str()).map(|s| s.to_string())
}

fn get_non_null<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    let x = get(v, key)?;
    if x.is_null() {
        None
    } else {
        Some(x)
    }
}

/// 工具结果媒体被移到后续 user 消息时的说明文本（与 CC Switch 的 Chat 转换保持同一思路：
/// Chat 的 `role: tool` 只能承载文本，Responses 出站保持字符串输出以兼容严格第三方网关）。
const TOOL_RESULT_MEDIA_MOVED_MARKER: &str =
    "[tierbend: tool result media moved to the following user message]";

fn tool_media_output_marker(call_id: &str) -> Value {
    json!({
        "type": "input_text",
        "text": format!("[tierbend: media output of tool call {call_id}]"),
    })
}

/// Responses 的媒体内容块转成 Chat Completions 的用户消息内容块。
fn responses_media_part_to_chat(part: &Value) -> Option<Value> {
    match get_str(part, "type")?.as_str() {
        "input_image" | "image_url" => {
            let url_val = get(part, "image_url").or_else(|| get(part, "url"));
            let url = match url_val {
                Some(Value::String(s)) => s.clone(),
                Some(Value::Object(o)) => o
                    .get("url")
                    .and_then(|u| u.as_str())
                    .unwrap_or("")
                    .to_string(),
                _ => String::new(),
            };
            if url.is_empty() {
                return None;
            }
            let mut img = Map::new();
            img.insert("url".into(), Value::String(url));
            if let Some(detail) = get_non_null(part, "detail") {
                img.insert("detail".into(), detail.clone());
            }
            Some(json!({"type": "image_url", "image_url": Value::Object(img)}))
        }
        "input_file" => {
            let mut file = Map::new();
            for key in ["file_id", "file_data", "filename"] {
                if let Some(value) = get_non_null(part, key) {
                    file.insert(key.into(), value.clone());
                }
            }
            if file.is_empty() {
                None
            } else {
                Some(json!({"type": "file", "file": Value::Object(file)}))
            }
        }
        _ => None,
    }
}

// ================================================================ Responses -> Chat 请求

fn content_to_chat(content: &Value) -> Value {
    match content {
        Value::Null => Value::Null,
        Value::String(s) => Value::String(s.clone()),
        Value::Array(items) => {
            let mut texts: Vec<String> = Vec::new();
            let mut parts: Vec<Value> = Vec::new();
            for part in items {
                if let Some(s) = part.as_str() {
                    texts.push(s.to_string());
                    continue;
                }
                let ptype = get_str(part, "type").unwrap_or_default();
                match ptype.as_str() {
                    "input_text" | "output_text" | "text" | "summary_text" => {
                        texts.push(get_str(part, "text").unwrap_or_default());
                    }
                    "input_image" | "image_url" | "input_file" => {
                        if let Some(part) = responses_media_part_to_chat(part) {
                            parts.push(part);
                        }
                    }
                    "refusal" => {
                        texts.push(get_str(part, "refusal").unwrap_or_default());
                    }
                    _ => {}
                }
            }
            if !parts.is_empty() {
                let mut out = Vec::new();
                if !texts.is_empty() {
                    out.push(json!({"type": "text", "text": texts.join("")}));
                }
                out.extend(parts);
                Value::Array(out)
            } else {
                Value::String(texts.join(""))
            }
        }
        other => Value::String(other.to_string()),
    }
}

fn role_to_chat(role: &str) -> &str {
    if role == "system" || role == "developer" {
        "system"
    } else {
        role
    }
}

fn input_to_messages(payload: &Value) -> Vec<Value> {
    let mut messages: Vec<Value> = Vec::new();
    if let Some(instr) = payload.get("instructions").and_then(|v| v.as_str()) {
        if !instr.trim().is_empty() {
            messages.push(json!({"role": "system", "content": instr}));
        }
    }
    let data = payload.get("input");
    match data {
        Some(Value::String(s)) => {
            messages.push(json!({"role": "user", "content": s}));
            return messages;
        }
        Some(Value::Array(items)) => {
            let mut pending_calls: Vec<Value> = Vec::new();
            let mut pending_tool_media: Vec<Value> = Vec::new();
            let flush = |messages: &mut Vec<Value>, calls: &mut Vec<Value>| {
                if !calls.is_empty() {
                    messages.push(json!({
                        "role": "assistant",
                        "content": Value::Null,
                        "tool_calls": std::mem::take(calls),
                    }));
                }
            };
            let flush_media = |messages: &mut Vec<Value>, media: &mut Vec<Value>| {
                if !media.is_empty() {
                    messages.push(json!({
                        "role": "user",
                        "content": Value::Array(std::mem::take(media)),
                    }));
                }
            };
            for item in items {
                let mut itype = get_str(item, "type");
                if itype.is_none() && get(item, "role").is_some() {
                    itype = Some("message".into());
                }
                match itype.as_deref() {
                    Some("message") => {
                        flush(&mut messages, &mut pending_calls);
                        flush_media(&mut messages, &mut pending_tool_media);
                        let role = get_str(item, "role").unwrap_or_else(|| "user".into());
                        let content = item.get("content").map(content_to_chat).unwrap_or(Value::Null);
                        messages.push(json!({"role": role_to_chat(&role), "content": content}));
                    }
                    Some("function_call") => {
                        flush_media(&mut messages, &mut pending_tool_media);
                        let id = get_str(item, "call_id")
                            .or_else(|| get_str(item, "id"))
                            .unwrap_or_else(|| short_id("call"));
                        let args = get_str(item, "arguments").unwrap_or_else(|| "{}".into());
                        pending_calls.push(json!({
                            "id": id,
                            "type": "function",
                            "function": {
                                "name": get_str(item, "name").unwrap_or_default(),
                                "arguments": args,
                            }
                        }));
                    }
                    Some("function_call_output") => {
                        flush(&mut messages, &mut pending_calls);
                        let call_id = get_str(item, "call_id")
                            .or_else(|| get_str(item, "id"))
                            .unwrap_or_default();
                        let mut media: Vec<Value> = Vec::new();
                        let mut output = match item.get("output") {
                            Some(Value::Array(parts)) => {
                                let mut texts: Vec<String> = Vec::new();
                                for part in parts {
                                    if let Some(s) = part.as_str() {
                                        texts.push(s.to_string());
                                        continue;
                                    }
                                    match get_str(part, "type").unwrap_or_default().as_str() {
                                        "input_text" | "output_text" | "text" | "summary_text" => {
                                            texts.push(get_str(part, "text").unwrap_or_default());
                                        }
                                        _ => {
                                            if let Some(media_part) = responses_media_part_to_chat(part) {
                                                media.push(media_part);
                                            }
                                        }
                                    }
                                }
                                texts.join("\n")
                            }
                            Some(Value::String(s)) => s.clone(),
                            Some(Value::Object(o)) => o
                                .get("content")
                                .and_then(|c| c.as_str())
                                .map(|s| s.to_string())
                                .unwrap_or_else(|| Value::Object(o.clone()).to_string()),
                            Some(Value::Null) | None => String::new(),
                            Some(other) => other.to_string(),
                        };
                        if !media.is_empty() {
                            if !output.contains(TOOL_RESULT_MEDIA_MOVED_MARKER) {
                                if !output.is_empty() {
                                    output.push('\n');
                                }
                                output.push_str(TOOL_RESULT_MEDIA_MOVED_MARKER);
                            }
                            pending_tool_media.push(json!({
                                "type": "text",
                                "text": format!("[tierbend: media output of tool call {call_id}]"),
                            }));
                            pending_tool_media.extend(media);
                        }
                        messages.push(json!({
                            "role": "tool",
                            "tool_call_id": call_id,
                            "content": output,
                        }));
                    }
                    _ => {
                        flush(&mut messages, &mut pending_calls);
                        flush_media(&mut messages, &mut pending_tool_media);
                    }
                }
            }
            flush(&mut messages, &mut pending_calls);
            flush_media(&mut messages, &mut pending_tool_media);
        }
        _ => {}
    }
    messages
}

fn tools_to_chat(tools: Option<&Value>) -> Result<Vec<Value>, TranslationError> {
    let mut out = Vec::new();
    let Some(Value::Array(list)) = tools else {
        return Ok(out);
    };
    for tool in list {
        let ttype = get_str(tool, "type").unwrap_or_default();
        if ttype != "function" {
            if UNSUPPORTED_TOOL_TYPES.contains(&ttype.as_str()) {
                return Err(TranslationError(format!(
                    "工具类型 {ttype} 无法翻译到 Chat 协议，请从该模型路由里移除"
                )));
            }
            continue;
        }
        let mut f = Map::new();
        for k in ["name", "description", "parameters", "strict"] {
            if let Some(v) = tool.get(k) {
                if !v.is_null() {
                    f.insert(k.into(), v.clone());
                }
            }
        }
        out.push(json!({"type": "function", "function": Value::Object(f)}));
    }
    Ok(out)
}

fn tool_choice_to_chat(choice: Option<&Value>) -> Value {
    match choice {
        None | Some(Value::Null) => Value::Null,
        Some(Value::String(s)) => match s.as_str() {
            "any" => Value::String("required".into()),
            "auto" | "none" | "required" => Value::String(s.clone()),
            _ => Value::String("auto".into()),
        },
        Some(Value::Object(o)) => match o.get("type").and_then(|v| v.as_str()) {
            Some("auto") => Value::String("auto".into()),
            Some("any") => Value::String("required".into()),
            Some("none") => Value::String("none".into()),
            Some("function") | Some("tool") => {
                let name = o
                    .get("name")
                    .and_then(|v| v.as_str())
                    .or_else(|| {
                        o.get("function")
                            .and_then(|f| f.get("name"))
                            .and_then(|v| v.as_str())
                    })
                    .unwrap_or("");
                if name.is_empty() {
                    Value::String("auto".into())
                } else {
                    json!({"type": "function", "function": {"name": name}})
                }
            }
            _ => Value::String("auto".into()),
        },
        _ => Value::String("auto".into()),
    }
}

fn format_to_chat(text_cfg: Option<&Value>) -> Option<Value> {
    let cfg = text_cfg?;
    let fmt = cfg.get("format")?;
    match fmt.get("type").and_then(|v| v.as_str()) {
        Some("json_schema") => {
            let mut schema = Map::new();
            schema.insert(
                "name".into(),
                fmt.get("name")
                    .and_then(|v| v.as_str())
                    .unwrap_or("response")
                    .into(),
            );
            schema.insert(
                "schema".into(),
                fmt.get("schema").cloned().unwrap_or_else(|| json!({})),
            );
            if let Some(strict) = fmt.get("strict") {
                schema.insert("strict".into(), strict.clone());
            }
            Some(json!({"type": "json_schema", "json_schema": Value::Object(schema)}))
        }
        Some("json_object") => Some(json!({"type": "json_object"})),
        _ => None,
    }
}

pub fn responses_to_chat(
    payload: &Value,
    upstream_model: &str,
    provider: &ProviderConfig,
) -> Result<Value, TranslationError> {
    let messages = input_to_messages(payload);
    if messages.is_empty() {
        return Err(TranslationError(
            "input 为空：Chat 协议至少需要一条消息".into(),
        ));
    }
    let mut out = Map::new();
    out.insert("model".into(), upstream_model.into());
    out.insert("messages".into(), Value::Array(messages));

    if let Some(max_tokens) = payload.get("max_output_tokens").and_then(|v| v.as_u64()) {
        if max_tokens > 0 {
            out.insert(provider.max_tokens_param.clone(), json!(max_tokens));
        }
    }

    let tools = tools_to_chat(payload.get("tools"))?;
    if !tools.is_empty() {
        out.insert("tools".into(), Value::Array(tools));
        if let Some(choice) = tool_choice_to_chat(payload.get("tool_choice")).into_non_null() {
            out.insert("tool_choice".into(), choice);
        }
        if let Some(v) = payload.get("parallel_tool_calls") {
            if !v.is_null() {
                out.insert("parallel_tool_calls".into(), json!(v.as_bool().unwrap_or(false)));
            }
        }
    }

    if let Some(rf) = format_to_chat(payload.get("text")) {
        out.insert("response_format".into(), rf);
    }
    if let Some(stop) = payload.get("stop_sequences").filter(|v| !v.is_null()) {
        out.insert("stop".into(), stop.clone());
    }
    if let Some(effort) = payload
        .get("reasoning")
        .and_then(|r| r.get("effort"))
        .and_then(|v| v.as_str())
    {
        if !effort.is_empty() {
            if let Some(mapped) = provider.clamp_reasoning_effort(effort) {
                out.insert("reasoning_effort".into(), json!(mapped));
            }
        }
    }
    for key in ["temperature", "top_p", "user"] {
        if let Some(v) = payload.get(key) {
            if !v.is_null() {
                out.insert(key.into(), v.clone());
            }
        }
    }
    if let Some(meta) = payload.get("metadata") {
        if meta.is_object() && !out.contains_key("user") {
            let text: String = meta.to_string().chars().take(64).collect();
            out.insert("user".into(), Value::String(text));
        }
    }

    let stream = payload.get("stream").and_then(|v| v.as_bool()).unwrap_or(false);
    out.insert("stream".into(), json!(stream));
    if stream {
        out.insert("stream_options".into(), json!({"include_usage": true}));
    }
    Ok(Value::Object(out))
}

trait IntoNonNull {
    fn into_non_null(self) -> Option<Value>;
}
impl IntoNonNull for Value {
    fn into_non_null(self) -> Option<Value> {
        if self.is_null() {
            None
        } else {
            Some(self)
        }
    }
}

// ================================================================ Chat -> Responses 非流式

pub fn chat_to_responses(chat: &Value, alias: &str) -> Value {
    let choice = chat
        .get("choices")
        .and_then(|c| c.get(0))
        .cloned()
        .unwrap_or_else(|| json!({}));
    let message = choice.get("message").cloned().unwrap_or_else(|| json!({}));
    let mut output: Vec<Value> = Vec::new();

    let reasoning = message
        .get("reasoning_content")
        .and_then(|v| v.as_str())
        .or_else(|| message.get("reasoning").and_then(|v| v.as_str()));
    if let Some(r) = reasoning {
        if !r.is_empty() {
            output.push(json!({
                "id": new_id("rs"),
                "type": "reasoning",
                "status": "completed",
                "summary": [{"type": "summary_text", "text": r}]
            }));
        }
    }

    let mut text = message.get("content").cloned().unwrap_or(Value::Null);
    if let Value::Array(items) = &text {
        let joined: String = items
            .iter()
            .filter_map(|p| p.get("text").and_then(|t| t.as_str()))
            .collect();
        text = Value::String(joined);
    }
    if let Some(t) = text.as_str() {
        if !t.is_empty() {
            output.push(json!({
                "id": new_id("msg"),
                "type": "message",
                "role": "assistant",
                "status": "completed",
                "content": [{"type": "output_text", "text": t, "annotations": []}]
            }));
        }
    }

    if let Some(Value::Array(calls)) = message.get("tool_calls") {
        for call in calls {
            let fnv = call.get("function").cloned().unwrap_or_else(|| json!({}));
            output.push(json!({
                "id": new_id("fc"),
                "type": "function_call",
                "status": "completed",
                "call_id": call.get("id").and_then(|v| v.as_str()).map(|s| s.to_string()).unwrap_or_else(|| short_id("call")),
                "name": fnv.get("name").and_then(|v| v.as_str()).unwrap_or(""),
                "arguments": fnv.get("arguments").and_then(|v| v.as_str()).unwrap_or("{}"),
            }));
        }
    }

    let finish = choice.get("finish_reason").and_then(|v| v.as_str());
    let status = if finish == Some("length") {
        "incomplete"
    } else {
        "completed"
    };
    let created = chat
        .get("created")
        .and_then(|v| v.as_i64())
        .unwrap_or_else(|| chrono::Utc::now().timestamp());
    let usage = chat
        .get("usage")
        .map(|u| {
            let tu = TokenUsage::from_chat_usage(u);
            json!({
                "input_tokens": tu.input_tokens,
                "input_tokens_details": {"cached_tokens": tu.cache_read_tokens},
                "output_tokens": tu.output_tokens,
                "output_tokens_details": {"reasoning_tokens": tu.reasoning_tokens},
                "total_tokens": tu.total_tokens(),
            })
        })
        .unwrap_or_else(|| json!({}));
    json!({
        "id": chat.get("id").and_then(|v| v.as_str()).map(|s| s.to_string()).unwrap_or_else(|| new_id("resp")),
        "object": "response",
        "created_at": created,
        "status": status,
        "model": alias,
        "output": output,
        "parallel_tool_calls": true,
        "tool_choice": "auto",
        "tools": [],
        "usage": usage,
        "error": Value::Null,
        "incomplete_details": if status == "incomplete" { json!({"reason":"max_output_tokens"}) } else { Value::Null }
    })
}

// ================================================================ SSE helpers

pub fn sse_event(name: &str, data: &Value) -> Vec<u8> {
    let mut out = Vec::with_capacity(64);
    out.extend_from_slice(b"event: ");
    out.extend_from_slice(name.as_bytes());
    out.extend_from_slice(b"\ndata: ");
    out.extend_from_slice(data.to_string().as_bytes());
    out.extend_from_slice(b"\n\n");
    out
}

pub fn anthropic_event(name: &str, data: &Value) -> Vec<u8> {
    sse_event(name, data)
}

// ================================================================ Chat SSE -> Responses SSE

#[derive(Debug, Default)]
struct ToolState {
    id: String,
    call_id: String,
    name: String,
    args: String,
    index: usize,
    opened: bool,
}

pub struct ChatStreamTranslator {
    client_model: String,
    resp_id: String,
    created_at: i64,
    seq: u64,
    started: bool,
    finished: bool,
    output_items: Vec<Value>,
    next_index: usize,
    msg_id: Option<String>,
    msg_index: Option<usize>,
    msg_parts: String,
    rs_id: Option<String>,
    rs_index: Option<usize>,
    rs_parts: String,
    tools: BTreeMap<u64, ToolState>,
    finish_reason: Option<String>,
    terminal_seen: bool,
    error_message: Option<String>,
    usage: TokenUsage,
    pending: Vec<u8>,
}

impl ChatStreamTranslator {
    pub fn new(alias: &str) -> Self {
        Self {
            client_model: alias.to_string(),
            resp_id: new_id("resp"),
            created_at: chrono::Utc::now().timestamp(),
            seq: 0,
            started: false,
            finished: false,
            output_items: Vec::new(),
            next_index: 0,
            msg_id: None,
            msg_index: None,
            msg_parts: String::new(),
            rs_id: None,
            rs_index: None,
            rs_parts: String::new(),
            tools: BTreeMap::new(),
            finish_reason: None,
            terminal_seen: false,
            error_message: None,
            usage: TokenUsage::default(),
            pending: Vec::new(),
        }
    }

    fn ev(&mut self, name: &str, mut fields: Map<String, Value>) -> Vec<u8> {
        self.seq += 1;
        fields.insert("type".into(), Value::String(name.into()));
        fields.insert("sequence_number".into(), json!(self.seq));
        sse_event(name, &Value::Object(fields))
    }

    fn response_obj(&self, status: &str) -> Value {
        json!({
            "id": self.resp_id,
            "object": "response",
            "created_at": self.created_at,
            "status": status,
            "model": self.client_model,
            "output": self.output_items,
            "parallel_tool_calls": true,
            "tool_choice": "auto",
            "tools": [],
            "usage": Value::Null,
            "error": Value::Null,
            "incomplete_details": Value::Null,
        })
    }

    fn start(&mut self) -> Vec<u8> {
        if self.started {
            return Vec::new();
        }
        self.started = true;
        let mut out = Vec::new();
        let resp = self.response_obj("in_progress");
        out.extend(self.ev("response.created", Map::from_iter([("response".into(), resp.clone())])));
        out.extend(self.ev("response.in_progress", Map::from_iter([("response".into(), resp)])));
        out
    }

    fn open_message(&mut self) -> Vec<u8> {
        if self.msg_id.is_some() {
            return Vec::new();
        }
        let id = new_id("msg");
        let idx = self.next_index;
        self.next_index += 1;
        self.msg_id = Some(id.clone());
        self.msg_index = Some(idx);
        let item = json!({"id": id, "type": "message", "role": "assistant", "status": "in_progress", "content": []});
        let mut out = self.ev(
            "response.output_item.added",
            Map::from_iter([
                ("output_index".into(), json!(idx)),
                ("item".into(), item),
            ]),
        );
        let mut f = Map::new();
        f.insert("item_id".into(), json!(id));
        f.insert("output_index".into(), json!(idx));
        f.insert("content_index".into(), json!(0));
        f.insert(
            "part".into(),
            json!({"type": "output_text", "text": "", "annotations": []}),
        );
        out.extend(self.ev("response.content_part.added", f));
        out
    }

    fn open_reasoning(&mut self) -> Vec<u8> {
        if self.rs_id.is_some() {
            return Vec::new();
        }
        let id = new_id("rs");
        let idx = self.next_index;
        self.next_index += 1;
        self.rs_id = Some(id.clone());
        self.rs_index = Some(idx);
        let item = json!({"id": id, "type": "reasoning", "summary": []});
        let mut out = self.ev(
            "response.output_item.added",
            Map::from_iter([("output_index".into(), json!(idx)), ("item".into(), item)]),
        );
        let mut f = Map::new();
        f.insert("item_id".into(), json!(id));
        f.insert("output_index".into(), json!(idx));
        f.insert("summary_index".into(), json!(0));
        f.insert("part".into(), json!({"type": "summary_text", "text": ""}));
        out.extend(self.ev("response.reasoning_summary_part.added", f));
        out
    }

    fn open_tool(&mut self, chat_index: u64, call: &Value) -> Vec<u8> {
        if let Some(state) = self.tools.get_mut(&chat_index) {
            if state.opened {
                let fnv = call.get("function").cloned().unwrap_or_else(|| json!({}));
                if state.name.is_empty() {
                    if let Some(n) = fnv.get("name").and_then(|v| v.as_str()) {
                        state.name = n.to_string();
                    }
                }
                if state.call_id.is_empty() {
                    if let Some(id) = call.get("id").and_then(|v| v.as_str()) {
                        state.call_id = id.to_string();
                    }
                }
                return Vec::new();
            }
        }
        if !self.tools.contains_key(&chat_index) {
            let idx = self.next_index;
            self.next_index += 1;
            self.tools.insert(
                chat_index,
                ToolState {
                    id: new_id("fc"),
                    call_id: String::new(),
                    name: String::new(),
                    args: String::new(),
                    index: idx,
                    opened: false,
                },
            );
        }
        let fnv = call.get("function").cloned().unwrap_or_else(|| json!({}));
        let state = self.tools.get_mut(&chat_index).unwrap();
        if state.call_id.is_empty() {
            state.call_id = call
                .get("id")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string())
                .unwrap_or_else(|| short_id("call"));
        }
        if state.name.is_empty() {
            state.name = fnv
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
        }
        state.opened = true;
        let item = json!({
            "id": state.id,
            "type": "function_call",
            "status": "in_progress",
            "call_id": state.call_id,
            "name": state.name,
            "arguments": ""
        });
        let idx = state.index;
        self.ev(
            "response.output_item.added",
            Map::from_iter([("output_index".into(), json!(idx)), ("item".into(), item)]),
        )
    }

    fn close_message(&mut self) -> Vec<u8> {
        let Some(id) = self.msg_id.take() else {
            return Vec::new();
        };
        let idx = self.msg_index.take().unwrap_or(0);
        let text = std::mem::take(&mut self.msg_parts);
        let item = json!({
            "id": id, "type": "message", "role": "assistant", "status": "completed",
            "content": [{"type": "output_text", "text": text, "annotations": []}]
        });
        self.output_items.push(item.clone());
        let mut out = Vec::new();
        let mut f = Map::new();
        f.insert("item_id".into(), json!(id));
        f.insert("output_index".into(), json!(idx));
        f.insert("content_index".into(), json!(0));
        f.insert("text".into(), json!(text));
        f.insert("logprobs".into(), json!([]));
        out.extend(self.ev("response.output_text.done", f));
        let mut f = Map::new();
        f.insert("item_id".into(), json!(id));
        f.insert("output_index".into(), json!(idx));
        f.insert("content_index".into(), json!(0));
        f.insert("part".into(), json!({"type": "output_text", "text": text, "annotations": []}));
        out.extend(self.ev("response.content_part.done", f));
        out.extend(self.ev(
            "response.output_item.done",
            Map::from_iter([("output_index".into(), json!(idx)), ("item".into(), item)]),
        ));
        out
    }

    fn close_reasoning(&mut self) -> Vec<u8> {
        let Some(id) = self.rs_id.take() else {
            return Vec::new();
        };
        let idx = self.rs_index.take().unwrap_or(0);
        let text = std::mem::take(&mut self.rs_parts);
        let item = json!({"id": id, "type": "reasoning", "summary": [{"type": "summary_text", "text": text}]});
        self.output_items.push(item.clone());
        let mut out = Vec::new();
        let mut f = Map::new();
        f.insert("item_id".into(), json!(id));
        f.insert("output_index".into(), json!(idx));
        f.insert("summary_index".into(), json!(0));
        f.insert("text".into(), json!(text));
        out.extend(self.ev("response.reasoning_summary_text.done", f));
        let mut f = Map::new();
        f.insert("item_id".into(), json!(id));
        f.insert("output_index".into(), json!(idx));
        f.insert("summary_index".into(), json!(0));
        f.insert("part".into(), json!({"type": "summary_text", "text": text}));
        out.extend(self.ev("response.reasoning_summary_part.done", f));
        out.extend(self.ev(
            "response.output_item.done",
            Map::from_iter([("output_index".into(), json!(idx)), ("item".into(), item)]),
        ));
        out
    }

    fn close_tools(&mut self) -> Vec<u8> {
        let mut states: Vec<ToolState> = std::mem::take(&mut self.tools).into_values().collect();
        states.sort_by_key(|s| s.index);
        let mut out = Vec::new();
        for state in states {
            if !state.opened {
                continue;
            }
            let item = json!({
                "id": state.id, "type": "function_call", "status": "completed",
                "call_id": state.call_id, "name": state.name, "arguments": state.args
            });
            let mut f = Map::new();
            f.insert("item_id".into(), json!(state.id));
            f.insert("output_index".into(), json!(state.index));
            f.insert("arguments".into(), json!(state.args));
            out.extend(self.ev("response.function_call_arguments.done", f));
            out.extend(self.ev(
                "response.output_item.done",
                Map::from_iter([
                    ("output_index".into(), json!(state.index)),
                    ("item".into(), item.clone()),
                ]),
            ));
            self.output_items.push(item);
        }
        out
    }

    pub fn feed(&mut self, raw: &[u8]) -> Vec<u8> {
        if raw.is_empty() {
            return Vec::new();
        }
        self.pending.extend_from_slice(raw);
        let mut out = self.start();
        while let Some(pos) = self.pending.iter().position(|b| *b == b'\n') {
            let mut line: Vec<u8> = self.pending.drain(..=pos).collect();
            line.pop();
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            out.extend(self.feed_line(&line));
        }
        out
    }

    fn feed_line(&mut self, line: &[u8]) -> Vec<u8> {
        let Ok(text) = std::str::from_utf8(line) else {
            return Vec::new();
        };
        let Some(rest) = text.strip_prefix("data:") else {
            return Vec::new();
        };
        let data = rest.trim();
        if data.is_empty() {
            return Vec::new();
        }
        if data == "[DONE]" {
            self.terminal_seen = true;
            return self.finish();
        }
        let Ok(chunk) = serde_json::from_str::<Value>(data) else {
            return Vec::new();
        };
        if let Some(err) = chunk.get("error").filter(|v| !v.is_null()) {
            let msg = err
                .get("message")
                .and_then(|v| v.as_str())
                .map(str::to_string)
                .unwrap_or_else(|| err.to_string());
            self.error_message = Some(msg.clone());
            self.terminal_seen = true;
            if self.finished {
                return Vec::new();
            }
            let mut out = self.start();
            let mut resp = self.response_obj("failed");
            resp["error"] = json!({"message": msg, "type": err.get("type").cloned().unwrap_or(json!("api_error"))});
            out.extend(self.ev("response.failed", Map::from_iter([("response".into(), resp)])));
            self.finished = true;
            return out;
        }
        let mut out = Vec::new();
        if let Some(usage) = chunk.get("usage") {
            if !usage.is_null() {
                self.usage = TokenUsage::from_chat_usage(usage);
            }
        }
        if let Some(choices) = chunk.get("choices").and_then(|c| c.as_array()) {
            for choice in choices {
                let delta = choice.get("delta").cloned().unwrap_or_else(|| json!({}));
                let reasoning = delta
                    .get("reasoning_content")
                    .and_then(|v| v.as_str())
                    .or_else(|| delta.get("reasoning").and_then(|v| v.as_str()));
                if let Some(r) = reasoning {
                    if !r.is_empty() {
                        out.extend(self.open_reasoning());
                        self.rs_parts.push_str(r);
                        let mut f = Map::new();
                        f.insert("item_id".into(), json!(self.rs_id.clone().unwrap_or_default()));
                        f.insert("output_index".into(), json!(self.rs_index.unwrap_or(0)));
                        f.insert("summary_index".into(), json!(0));
                        f.insert("delta".into(), json!(r));
                        out.extend(self.ev("response.reasoning_summary_text.delta", f));
                    }
                }
                let content = match delta.get("content") {
                    Some(Value::String(s)) => s.clone(),
                    Some(Value::Array(items)) => items
                        .iter()
                        .filter_map(|p| p.get("text").and_then(|t| t.as_str()))
                        .collect(),
                    _ => String::new(),
                };
                if !content.is_empty() {
                    out.extend(self.open_message());
                    self.msg_parts.push_str(&content);
                    let mut f = Map::new();
                    f.insert("item_id".into(), json!(self.msg_id.clone().unwrap_or_default()));
                    f.insert("output_index".into(), json!(self.msg_index.unwrap_or(0)));
                    f.insert("content_index".into(), json!(0));
                    f.insert("delta".into(), json!(content));
                    f.insert("logprobs".into(), json!([]));
                    out.extend(self.ev("response.output_text.delta", f));
                }
                if let Some(calls) = delta.get("tool_calls").and_then(|v| v.as_array()) {
                    for call in calls {
                        let idx = call.get("index").and_then(|v| v.as_u64()).unwrap_or(0);
                        out.extend(self.open_tool(idx, call));
                        let args = call
                            .get("function")
                            .and_then(|f| f.get("arguments"))
                            .and_then(|v| v.as_str())
                            .unwrap_or("");
                        if !args.is_empty() {
                            if let Some(state) = self.tools.get_mut(&idx) {
                                state.args.push_str(args);
                                let item_id = state.id.clone();
                                let oidx = state.index;
                                let mut f = Map::new();
                                f.insert("item_id".into(), json!(item_id));
                                f.insert("output_index".into(), json!(oidx));
                                f.insert("delta".into(), json!(args));
                                out.extend(self.ev("response.function_call_arguments.delta", f));
                            }
                        }
                    }
                }
                if let Some(fr) = choice.get("finish_reason").and_then(|v| v.as_str()) {
                    self.finish_reason = Some(fr.to_string());
                    self.terminal_seen = true;
                }
            }
        }
        out
    }

    pub fn finish(&mut self) -> Vec<u8> {
        if self.finished {
            return Vec::new();
        }
        let mut out = self.start();
        out.extend(self.close_reasoning());
        out.extend(self.close_message());
        out.extend(self.close_tools());
        self.finished = true;
        let status = if self.finish_reason.as_deref() == Some("length") {
            "incomplete"
        } else {
            "completed"
        };
        let mut resp = self.response_obj(status);
        resp["usage"] = json!({
            "input_tokens": self.usage.input_tokens,
            "input_tokens_details": {"cached_tokens": self.usage.cache_read_tokens},
            "output_tokens": self.usage.output_tokens,
            "output_tokens_details": {"reasoning_tokens": self.usage.reasoning_tokens},
            "total_tokens": self.usage.total_tokens(),
        });
        if status == "incomplete" {
            resp["incomplete_details"] = json!({"reason": "max_output_tokens"});
        }
        out.extend(self.ev("response.completed", Map::from_iter([("response".into(), resp)])));
        out
    }

    pub fn usage_summary(&self) -> TokenUsage {
        self.usage.clone()
    }

    pub fn has_terminal_event(&self) -> bool {
        self.terminal_seen
    }

    pub fn error_message(&self) -> Option<&str> {
        self.error_message.as_deref()
    }

    pub fn is_finished(&self) -> bool {
        self.finished
    }
}

// ================================================================ Responsese usage tap

/// 从 Responses SSE 行增量解析 usage 并统计流式输出字符数。
/// 不能只保留末尾固定窗口：Codex 会携带很大的 instructions/tools，`response.completed`
/// 单行可达数百 KB；截断后既解析不到 usage，也让兜底估算把 SSE 帧字节算成输出 token。
#[derive(Default)]
pub struct UsageTap {
    line: Vec<u8>,
    usage: Option<TokenUsage>,
    output_chars: usize,
    saw_delta: bool,
}

impl UsageTap {
    pub fn feed(&mut self, raw: &[u8]) {
        if raw.is_empty() {
            return;
        }
        let mut start = 0usize;
        while let Some(pos) = raw[start..].iter().position(|&b| b == b'\n') {
            let end = start + pos;
            self.line.extend_from_slice(&raw[start..end]);
            if self.line.last() == Some(&b'\r') {
                self.line.pop();
            }
            self.process_line();
            self.line.clear();
            start = end + 1;
        }
        if start < raw.len() {
            self.line.extend_from_slice(&raw[start..]);
        }
    }

    fn flush_line(&mut self) {
        if self.line.is_empty() {
            return;
        }
        if self.line.last() == Some(&b'\r') {
            self.line.pop();
        }
        self.process_line();
        self.line.clear();
    }

    fn process_line(&mut self) {
        let Ok(text) = std::str::from_utf8(&self.line) else {
            return;
        };
        let Some(rest) = text.strip_prefix("data:") else {
            return;
        };
        let data = rest.trim();
        if data.is_empty() || data == "[DONE]" {
            return;
        }
        let Ok(chunk) = serde_json::from_str::<Value>(data) else {
            return;
        };
        let usage = chunk
            .get("usage")
            .filter(|v| !v.is_null())
            .or_else(|| chunk.get("response").and_then(|r| r.get("usage")))
            .filter(|v| !v.is_null());
        if let Some(usage) = usage {
            let parsed = TokenUsage::from_responses_usage(usage);
            if parsed.total_tokens() > 0 {
                self.usage = Some(parsed);
            }
        }
        let kind = chunk.get("type").and_then(|v| v.as_str()).unwrap_or("");
        match kind {
            "response.output_text.delta"
            | "response.reasoning_summary_text.delta"
            | "response.reasoning_text.delta"
            | "response.function_call_arguments.delta" => {
                if let Some(delta) = chunk.get("delta").and_then(|v| v.as_str()) {
                    self.output_chars += delta.chars().count();
                    self.saw_delta = true;
                }
            }
            "response.output_text.done"
            | "response.reasoning_summary_text.done"
            | "response.reasoning_text.done"
            | "response.function_call_arguments.done"
                if !self.saw_delta =>
            {
                let text = chunk
                    .get("text")
                    .or_else(|| chunk.get("arguments"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                self.output_chars += text.chars().count();
            }
            _ => {}
        }
    }

    pub fn usage(&mut self) -> Option<TokenUsage> {
        self.flush_line();
        self.usage.clone()
    }

    /// SSE 流没有携带 usage 时的兜底：优先用已观测到的文本增量字符数，避免把 SSE
    /// 帧和 metadata 字节当成输出 token（否则会出现 1000+ tok/s 的假速度）。
    pub fn fallback_usage(&mut self, input_chars: usize, raw_bytes: usize) -> TokenUsage {
        self.flush_line();
        let output_chars = if self.output_chars > 0 {
            self.output_chars
        } else {
            raw_bytes / 8
        };
        TokenUsage::estimate(input_chars, output_chars)
    }
}

/// Codex 新版开启 concurrent_reasoning_summaries 后会发送
/// `stream_options.reasoning_summary_delivery = "sequential_cutoff"`：客户端会忽略
/// `response.reasoning_summary_text.delta`，只在 `...done` 时把整段摘要一次性显示。
/// 第三方 Responses 上游不实现该投递语义，导致 Codex 思考过程只显示“思考中”。
/// 这里把上游逐条 delta 改写成逐段 done 文本块，让客户端按顺序追加显示成流式。
#[derive(Default)]
pub struct SequentialReasoningStream {
    pending: Vec<u8>,
    pending_event: Option<String>,
    accumulated: HashMap<(String, i64), String>,
    skip_blank: bool,
}

enum SequentialRewrite {
    Pass,
    Drop,
    Replace(Value, &'static str),
}

impl SequentialReasoningStream {
    pub fn feed(&mut self, raw: &[u8]) -> Vec<u8> {
        if raw.is_empty() {
            return Vec::new();
        }
        self.pending.extend_from_slice(raw);
        let mut out = Vec::new();
        while let Some(pos) = self.pending.iter().position(|&b| b == b'\n') {
            let mut line: Vec<u8> = self.pending.drain(..=pos).collect();
            line.pop();
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            self.process_line(&line, &mut out);
        }
        out
    }

    pub fn finish(&mut self) -> Vec<u8> {
        let mut out = Vec::new();
        if !self.pending.is_empty() {
            let mut line = std::mem::take(&mut self.pending);
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            self.process_line(&line, &mut out);
        }
        if let Some(ev) = self.pending_event.take() {
            self.emit_event_line(&mut out, &ev);
        }
        out
    }

    fn emit_event_line(&self, out: &mut Vec<u8>, name: &str) {
        out.extend_from_slice(b"event: ");
        out.extend_from_slice(name.as_bytes());
        out.push(b'\n');
    }

    fn process_line(&mut self, line: &[u8], out: &mut Vec<u8>) {
        if line.is_empty() {
            if self.skip_blank {
                self.skip_blank = false;
                self.pending_event = None;
                return;
            }
            if let Some(ev) = self.pending_event.take() {
                self.emit_event_line(out, &ev);
            }
            out.push(b'\n');
            return;
        }
        self.skip_blank = false;
        if let Ok(text) = std::str::from_utf8(line) {
            if let Some(name) = text.strip_prefix("event:") {
                self.pending_event = Some(name.trim().to_string());
                return;
            }
            if let Some(rest) = text.strip_prefix("data:") {
                let data = rest.trim();
                if !data.is_empty() && data != "[DONE]" {
                    if let Ok(ev) = serde_json::from_str::<Value>(data) {
                        match self.rewrite_event(&ev) {
                            SequentialRewrite::Pass => {}
                            SequentialRewrite::Drop => {
                                self.pending_event = None;
                                self.skip_blank = true;
                                return;
                            }
                            SequentialRewrite::Replace(new_ev, kind) => {
                                self.pending_event = None;
                                self.emit_event_line(out, kind);
                                out.extend_from_slice(b"data: ");
                                out.extend_from_slice(new_ev.to_string().as_bytes());
                                out.push(b'\n');
                                return;
                            }
                        }
                    }
                }
            }
        }
        if let Some(ev) = self.pending_event.take() {
            self.emit_event_line(out, &ev);
        }
        out.extend_from_slice(line);
        out.push(b'\n');
    }

    fn rewrite_event(&mut self, ev: &Value) -> SequentialRewrite {
        let kind = ev.get("type").and_then(|v| v.as_str()).unwrap_or("");
        match kind {
            "response.reasoning_summary_text.delta" => {
                let delta = ev.get("delta").and_then(|v| v.as_str()).unwrap_or("");
                if delta.is_empty() {
                    return SequentialRewrite::Drop;
                }
                let item_id = ev
                    .get("item_id")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let summary_index = ev.get("summary_index").and_then(|v| v.as_i64()).unwrap_or(0);
                self.accumulated
                    .entry((item_id, summary_index))
                    .or_default()
                    .push_str(delta);
                let mut done = ev.clone();
                if let Some(obj) = done.as_object_mut() {
                    obj.insert(
                        "type".into(),
                        Value::String("response.reasoning_summary_text.done".into()),
                    );
                    obj.remove("delta");
                    obj.insert("text".into(), Value::String(delta.to_string()));
                    obj.insert("summary_index".into(), json!(summary_index));
                }
                SequentialRewrite::Replace(done, "response.reasoning_summary_text.done")
            }
            "response.reasoning_summary_text.done" => {
                let text = ev.get("text").and_then(|v| v.as_str()).unwrap_or("");
                let item_id = ev
                    .get("item_id")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let summary_index = ev.get("summary_index").and_then(|v| v.as_i64()).unwrap_or(0);
                let key = (item_id, summary_index);
                let acc = self.accumulated.get(&key).cloned().unwrap_or_default();
                if acc.is_empty() {
                    if text.is_empty() {
                        return SequentialRewrite::Drop;
                    }
                    self.accumulated.insert(key, text.to_string());
                    return SequentialRewrite::Pass;
                }
                if let Some(rem) = text.strip_prefix(&acc) {
                    if rem.is_empty() {
                        return SequentialRewrite::Drop;
                    }
                    self.accumulated.insert(key, text.to_string());
                    let mut done = ev.clone();
                    if let Some(obj) = done.as_object_mut() {
                        obj.insert("text".into(), Value::String(rem.to_string()));
                    }
                    SequentialRewrite::Replace(done, "response.reasoning_summary_text.done")
                } else {
                    // 上游 done 文本与增量累计不一致时宁可不重复追加，最终 output_item.done 仍带完整摘要。
                    SequentialRewrite::Drop
                }
            }
            _ => SequentialRewrite::Pass,
        }
    }
}

// ================================================================ Codex 远程压缩 V2（池内兜底）

/// 写入 compaction 输出项 `encrypted_content` 的内部前缀。Codex 将其视为不透明字符串
/// 原样回传，Tierbend 在后续请求中据此还原为纯文本摘要上下文。
pub const COMPACTION_MARKER: &str = "tierbend-compaction:v1\n";

/// 历史里是别家签发、当前模型无法解开的压缩密文时，回放的占位说明（与 CC Switch
/// `OPAQUE_COMPACTION_NOTE` 对齐）：不把 base64 密文当正文塞进模型上下文。
const OPAQUE_COMPACTION_NOTE: &str =
    "[earlier conversation was compacted; the summary is stored in a format this model cannot read]";

fn is_compaction_item_type(item_type: Option<&str>) -> bool {
    matches!(
        item_type,
        Some("compaction" | "compaction_summary" | "context_compaction")
    )
}

fn opaque_compaction_note_message() -> Value {
    json!({
        "type": "message",
        "role": "user",
        "content": [{
            "type": "input_text",
            "text": OPAQUE_COMPACTION_NOTE
        }]
    })
}

const COMPACTION_PROMPT: &str = "You are performing a CONTEXT CHECKPOINT COMPACTION. Create a handoff summary for another LLM that will resume the task.\n\nInclude:\n- Current progress and key decisions made\n- Important context, constraints, or user preferences\n- What remains to be done (clear next steps)\n- Any critical data, examples, or references needed to continue\n\nBe concise, structured, and focused on helping the next LLM seamlessly continue the work. Reply with the summary text only; do not call any tools.";

const COMPACTION_SUMMARY_PREFIX: &str = "Another language model started to solve this problem and produced a summary of its thinking process. You also have access to the state of the tools that were used by that language model. Use this to build on the work that has already been done and avoid duplicating work. Here is the summary produced by the other language model, use the information in this summary to assist with your own analysis:";

fn compaction_summary_message(summary: &str) -> Value {
    json!({
        "type": "message",
        "role": "user",
        "content": [{
            "type": "input_text",
            "text": format!("{COMPACTION_SUMMARY_PREFIX}\n{summary}")
        }]
    })
}

pub fn compaction_output_item(summary: &str) -> Value {
    json!({
        "id": format!("cmp_{}", Uuid::new_v4().simple()),
        "type": "compaction",
        "encrypted_content": format!("{COMPACTION_MARKER}{}", summary.trim()),
    })
}

pub fn has_compaction_trigger(payload: &Value) -> bool {
    payload
        .get("input")
        .and_then(|v| v.as_array())
        .map(|items| {
            items.iter().any(|item| {
                item.get("type").and_then(|v| v.as_str()) == Some("compaction_trigger")
            })
        })
        .unwrap_or(false)
}

/// 池内 Responses 请求预处理：
/// - 历史里的 `compaction` / `context_compaction` 项还原成摘要用户消息（第三方 chat-only
///   上游不认识这些不透明项）；
/// - 带 `compaction_trigger` 时，把触发器替换成摘要指令并去掉工具/结构化输出约束，
///   让任意上游模型（含 openai-chat 网关）都能生成摘要，返回 true。
pub fn prepare_responses_input_for_pool(payload: &mut Value) -> bool {
    let Some(obj) = payload.as_object_mut() else {
        return false;
    };
    let items = match obj.remove("input") {
        Some(Value::Array(items)) => items,
        Some(other) => {
            obj.insert("input".into(), other);
            return false;
        }
        None => return false,
    };
    let mut had_trigger = false;
    let mut rewritten: Vec<Value> = Vec::with_capacity(items.len() + 1);
    for item in items {
        match item.get("type").and_then(|v| v.as_str()) {
            Some("compaction_trigger") => {
                had_trigger = true;
            }
            Some("compaction") | Some("compaction_summary") | Some("context_compaction") => {
                if let Some(enc) = item.get("encrypted_content").and_then(|v| v.as_str()) {
                    if let Some(summary) = enc.strip_prefix(COMPACTION_MARKER) {
                        if !summary.trim().is_empty() {
                            rewritten.push(compaction_summary_message(summary.trim()));
                        }
                    } else if !enc.trim().is_empty() {
                        // 官方或别家原生 Responses 签发的压缩密文，池内模型解不开：回放占位说明，
                        // 不把密文原文当摘要正文发送。
                        rewritten.push(opaque_compaction_note_message());
                    }
                }
            }
            _ => rewritten.push(item),
        }
    }
    if had_trigger {
        rewritten.push(json!({
            "type": "message",
            "role": "user",
            "content": [{"type": "input_text", "text": COMPACTION_PROMPT}]
        }));
        obj.remove("tools");
        obj.remove("tool_choice");
        obj.remove("parallel_tool_calls");
        obj.remove("text");
    }
    obj.insert("input".into(), Value::Array(rewritten));
    had_trigger
}

/// 官方（ChatGPT 后端）转发前清理 Tierbend 自己生成的压缩条目：Tierbend 给池内模型
/// 压缩产生的 `compaction` 条目（`encrypted_content` 以 `COMPACTION_MARKER` 开头）只由
/// Tierbend 自己识别，官方后端会把 `cmp_...` 当成自己的密文校验并回 400
/// `The encrypted content for item cmp_... could not be verified`。这里把这类条目还原为
/// 摘要用户消息；官方自己签发的压缩条目、纯官方线程的请求保持不变。返回是否改写。
pub fn scrub_tierbend_compaction_for_official(payload: &mut Value) -> bool {
    let Some(items) = payload.get_mut("input").and_then(Value::as_array_mut) else {
        return false;
    };
    let mut changed = false;
    let mut rewritten: Vec<Value> = Vec::with_capacity(items.len());
    for item in std::mem::take(items) {
        if is_compaction_item_type(item.get("type").and_then(Value::as_str)) {
            if let Some(enc) = item.get("encrypted_content").and_then(Value::as_str) {
                if let Some(summary) = enc.strip_prefix(COMPACTION_MARKER) {
                    changed = true;
                    let summary = summary.trim();
                    if !summary.is_empty() {
                        rewritten.push(compaction_summary_message(summary));
                    }
                    continue;
                }
            }
        }
        rewritten.push(item);
    }
    *items = rewritten;
    changed
}

fn content_text(content: Option<&Value>) -> String {
    match content {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(parts)) => parts
            .iter()
            .filter_map(|part| part.get("text").and_then(|v| v.as_str()))
            .collect::<Vec<_>>()
            .join(""),
        _ => String::new(),
    }
}

fn response_output_text(resp: &Value) -> String {
    let Some(items) = resp.get("output").and_then(|v| v.as_array()) else {
        return String::new();
    };
    let mut out = String::new();
    for item in items {
        if item.get("type").and_then(|v| v.as_str()) == Some("message") {
            out.push_str(&content_text(item.get("content")));
        }
    }
    out
}

/// 把普通 Responses 响应改写成单个 compaction 输出项（非流式压缩请求使用）。
pub fn rewrap_compaction_response(resp: &mut Value) -> bool {
    let summary = response_output_text(resp);
    let summary = summary.trim();
    if summary.is_empty() {
        return false;
    }
    let item = compaction_output_item(summary);
    if let Some(obj) = resp.as_object_mut() {
        obj.insert("output".into(), json!([item]));
        obj.insert("status".into(), Value::String("completed".into()));
    }
    true
}

/// 流式压缩响应改写器：上游返回的是普通助手文本流，Codex 远程压缩 V2 只接受且必须
/// 恰好一个 `response.output_item.done` 的 `compaction` 项；这里收集输出文本并在
/// `response.completed` 前合成该事件，同时保留 usage/响应 id 供客户端与统计使用。
#[derive(Default)]
pub struct CompactionStreamRewriter {
    line: Vec<u8>,
    data_lines: Vec<String>,
    summary: String,
    done: bool,
}

impl CompactionStreamRewriter {
    pub fn feed(&mut self, raw: &[u8]) -> Vec<u8> {
        if raw.is_empty() || self.done {
            return Vec::new();
        }
        let mut out = Vec::new();
        let mut start = 0usize;
        while let Some(pos) = raw[start..].iter().position(|&b| b == b'\n') {
            let end = start + pos;
            self.line.extend_from_slice(&raw[start..end]);
            if self.line.last() == Some(&b'\r') {
                self.line.pop();
            }
            self.process_line(&mut out);
            self.line.clear();
            start = end + 1;
            if self.done {
                return out;
            }
        }
        if start < raw.len() {
            self.line.extend_from_slice(&raw[start..]);
        }
        out
    }

    pub fn finish(&mut self) -> Vec<u8> {
        let mut out = Vec::new();
        if !self.line.is_empty() {
            if self.line.last() == Some(&b'\r') {
                self.line.pop();
            }
            self.process_line(&mut out);
            self.line.clear();
        }
        if !self.data_lines.is_empty() {
            self.flush_event(&mut out);
        }
        out
    }

    fn process_line(&mut self, out: &mut Vec<u8>) {
        if self.line.is_empty() {
            self.flush_event(out);
            return;
        }
        let Ok(text) = std::str::from_utf8(&self.line) else {
            return;
        };
        if let Some(rest) = text.strip_prefix("data:") {
            let data = rest.trim();
            if !data.is_empty() {
                self.data_lines.push(data.to_string());
            }
        }
    }

    fn flush_event(&mut self, out: &mut Vec<u8>) {
        if self.data_lines.is_empty() {
            return;
        }
        let data = std::mem::take(&mut self.data_lines).join("\n");
        if data == "[DONE]" {
            return;
        }
        let Ok(ev) = serde_json::from_str::<Value>(&data) else {
            return;
        };
        let kind = ev
            .get("type")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        if kind.is_empty() || self.done {
            return;
        }
        match kind.as_str() {
            "response.created" | "response.in_progress" => {
                out.extend(sse_event(&kind, &ev));
            }
            "response.output_text.delta" => {
                if let Some(delta) = ev.get("delta").and_then(|v| v.as_str()) {
                    self.summary.push_str(delta);
                }
                // 保留增量事件既能让客户端连接保持活跃，也不会被压缩收集器当作输出项。
                out.extend(sse_event(&kind, &ev));
            }
            "response.output_text.done" => {
                if self.summary.is_empty() {
                    if let Some(text) = ev.get("text").and_then(|v| v.as_str()) {
                        self.summary.push_str(text);
                    }
                }
            }
            "response.output_item.done" => {
                if self.summary.is_empty() {
                    let item = ev.get("item").cloned().unwrap_or_else(|| json!({}));
                    if item.get("type").and_then(|v| v.as_str()) == Some("message") {
                        self.summary
                            .push_str(&content_text(item.get("content")));
                    }
                }
            }
            "response.completed" => {
                let mut resp = ev
                    .get("response")
                    .cloned()
                    .unwrap_or_else(|| json!({}));
                if self.summary.trim().is_empty() {
                    self.summary = response_output_text(&resp);
                }
                let summary = self.summary.trim().to_string();
                if summary.is_empty() {
                    let message = "上游模型未返回可用的压缩摘要";
                    let err = json!({
                        "type": "error",
                        "status": 502,
                        "message": message,
                        "error": {
                            "type": "upstream_error",
                            "code": "compaction_empty_summary",
                            "message": message
                        }
                    });
                    out.extend(sse_event("error", &err));
                    self.done = true;
                    return;
                }
                let item = compaction_output_item(&summary);
                if let Some(obj) = resp.as_object_mut() {
                    let missing_id = obj
                        .get("id")
                        .and_then(|v| v.as_str())
                        .map(|s| s.is_empty())
                        .unwrap_or(true);
                    if missing_id {
                        obj.insert(
                            "id".into(),
                            Value::String(format!("resp_compact_{}", Uuid::new_v4().simple())),
                        );
                    }
                    obj.insert("status".into(), Value::String("completed".into()));
                    obj.insert("output".into(), json!([item.clone()]));
                } else {
                    resp = json!({
                        "id": format!("resp_compact_{}", Uuid::new_v4().simple()),
                        "object": "response",
                        "status": "completed",
                        "output": [item.clone()],
                    });
                }
                let done_ev = json!({
                    "type": "response.output_item.done",
                    "output_index": 0,
                    "item": item,
                });
                out.extend(sse_event("response.output_item.done", &done_ev));
                let completed = json!({
                    "type": "response.completed",
                    "response": resp,
                });
                out.extend(sse_event("response.completed", &completed));
                self.done = true;
            }
            "response.failed" | "response.incomplete" | "error" => {
                out.extend(sse_event(&kind, &ev));
                self.done = true;
            }
            _ => {}
        }
    }
}

// ================================================================ Anthropic Messages -> Responses

/// Claude Code 在 system 首个文本块开头注入的计费/版本标记。原文进上游会随 `cch=` 等
/// 动态值变化打断前缀缓存（CC Switch #2350），翻译到非 Anthropic 上游时剥掉第一行。
const ANTHROPIC_BILLING_HEADER_PREFIX: &str = "x-anthropic-billing-header:";

fn strip_leading_anthropic_billing_header(text: &str) -> &str {
    if !text.starts_with(ANTHROPIC_BILLING_HEADER_PREFIX) {
        return text;
    }
    let Some(line_end) = text
        .as_bytes()
        .iter()
        .position(|b| *b == b'\n' || *b == b'\r')
    else {
        return "";
    };
    let bytes = text.as_bytes();
    let mut rest_start = line_end + 1;
    if bytes[line_end] == b'\r' && bytes.get(line_end + 1) == Some(&b'\n') {
        rest_start += 1;
    }
    let rest = &text[rest_start..];
    if let Some(stripped) = rest.strip_prefix("\r\n") {
        stripped
    } else if let Some(stripped) = rest.strip_prefix('\n') {
        stripped
    } else if let Some(stripped) = rest.strip_prefix('\r') {
        stripped
    } else {
        rest
    }
}

fn has_http_url_scheme(value: &str) -> bool {
    value
        .get(.."http://".len())
        .is_some_and(|scheme| scheme.eq_ignore_ascii_case("http://"))
        || value
            .get(.."https://".len())
            .is_some_and(|scheme| scheme.eq_ignore_ascii_case("https://"))
}

fn anthropic_text_document_as_text(block: &Value) -> Option<String> {
    let source = block.get("source")?;
    if source.get("type").and_then(|v| v.as_str()) != Some("text") {
        return None;
    }
    let data = source.get("data").and_then(|v| v.as_str())?;
    let title = block
        .get("title")
        .or_else(|| block.get("filename"))
        .and_then(|v| v.as_str())
        .filter(|title| !title.is_empty());
    Some(match title {
        Some(title) => format!("<document title=\"{title}\">\n{data}\n</document>"),
        None => format!("<document>\n{data}\n</document>"),
    })
}

fn anthropic_image_to_input_part(block: &Value) -> Option<Value> {
    let source = block.get("source")?;
    match source.get("type").and_then(|v| v.as_str()) {
        Some("base64") | None => {
            let data = source.get("data").and_then(|v| v.as_str())?;
            if data.is_empty() {
                return None;
            }
            let media = source
                .get("media_type")
                .and_then(|v| v.as_str())
                .unwrap_or("image/png");
            Some(json!({
                "type": "input_image",
                "image_url": format!("data:{media};base64,{data}"),
            }))
        }
        Some("url") => source
            .get("url")
            .and_then(|v| v.as_str())
            .filter(|url| !url.is_empty())
            .map(|url| json!({"type": "input_image", "image_url": url})),
        _ => None,
    }
}

fn anthropic_document_to_input_part(block: &Value) -> Option<Value> {
    if let Some(text) = anthropic_text_document_as_text(block) {
        return Some(json!({"type": "input_text", "text": text}));
    }
    let source = block.get("source")?;
    let filename = block
        .get("title")
        .or_else(|| block.get("filename"))
        .and_then(|v| v.as_str())
        .filter(|title| !title.is_empty())
        .unwrap_or("document.pdf");
    match source.get("type").and_then(|v| v.as_str()) {
        Some("url") => source
            .get("url")
            .and_then(|v| v.as_str())
            .filter(|url| has_http_url_scheme(url))
            .map(|url| json!({"type": "input_file", "file_url": url, "filename": filename})),
        Some("base64") => {
            let data = source.get("data").and_then(|v| v.as_str())?;
            if data.is_empty() {
                return None;
            }
            let media = source
                .get("media_type")
                .and_then(|v| v.as_str())
                .unwrap_or("application/pdf");
            Some(json!({
                "type": "input_file",
                "file_data": format!("data:{media};base64,{data}"),
                "filename": filename,
            }))
        }
        _ => None,
    }
}

/// Claude Code 对 5.x 模型在省略 `thinking` 时仍默认开启 adaptive thinking；映射到第三方
/// 模型后没有这层默认，需要显式补 reasoning effort（CC Switch 同款判断）。
fn anthropic_adaptive_thinking_is_default(model: &str) -> bool {
    let normalized = model.trim().to_ascii_lowercase();
    // 5.x 起的 Claude 家族（fable/mythos/opus/sonnet）默认开启 adaptive thinking；
    // 按“家族-主版本号”解析而非写死具体小版本，后续 6.x 等新模型自动沿用该默认。
    for family in ["fable", "mythos", "opus", "sonnet"] {
        let needle = format!("{family}-");
        let mut rest = normalized.as_str();
        while let Some(at) = rest.find(&needle) {
            let tail = &rest[at + needle.len()..];
            let digits: String = tail.chars().take_while(|c| c.is_ascii_digit()).collect();
            if let Ok(major) = digits.parse::<u32>() {
                if major >= 5 {
                    return true;
                }
            }
            rest = tail;
        }
    }
    normalized.contains("mythos-preview")
}

/// Anthropic `thinking` / `output_config.effort` → 上游 Responses/Chat 的 reasoning effort。
/// 对齐 CC Switch 的解析：显式 `output_config.effort` 优先；没有时按 `thinking.type`
/// （adaptive → high，enabled 按 budget_tokens 分档）；5.x 客户端模型省略 thinking 视为
/// adaptive；thinking 明确关闭/缺失时不注入。
fn anthropic_reasoning_effort(payload: &Value) -> Option<String> {
    let thinking_present = payload
        .get("thinking")
        .is_some_and(|value| !value.is_null());
    let thinking_type = payload
        .pointer("/thinking/type")
        .and_then(|v| v.as_str());
    let adaptive_default = !thinking_present
        && payload
            .get("model")
            .and_then(|v| v.as_str())
            .is_some_and(anthropic_adaptive_thinking_is_default);
    if let Some(raw) = payload
        .pointer("/output_config/effort")
        .and_then(|v| v.as_str())
    {
        // 保留上游原生档位（含 xhigh / max）；是否支持由供应商 reasoning_effort_levels 钳制。
        let mapped = match raw {
            "low" => Some("low"),
            "medium" => Some("medium"),
            "high" => Some("high"),
            "xhigh" => Some("xhigh"),
            "max" => Some("max"),
            _ => None,
        };
        let thinking_off = !adaptive_default && matches!(thinking_type, None | Some("disabled"));
        return if thinking_off {
            mapped.map(|_| "low".to_string())
        } else {
            mapped.map(str::to_string)
        };
    }
    if adaptive_default {
        return Some("high".to_string());
    }
    let thinking = payload.get("thinking")?;
    match thinking.get("type").and_then(|v| v.as_str()) {
        Some("adaptive") => Some("high".to_string()),
        Some("enabled") => {
            let budget = thinking.get("budget_tokens").and_then(|b| b.as_u64());
            match budget {
                Some(b) if b < 4_000 => Some("low".to_string()),
                Some(b) if b < 16_000 => Some("medium".to_string()),
                Some(_) => Some("high".to_string()),
                None => Some("high".to_string()),
            }
        }
        _ => None,
    }
}

/// 按供应商声明把出站请求里的思考强度映射到上游原生档位；不支持的档位被移除。
/// Responses 出站直接改 `reasoning.effort`，Chat 出站由 [`responses_to_chat`] 读取。
pub fn apply_provider_reasoning_effort(payload: &mut Value, provider: &ProviderConfig) {
    let Some(obj) = payload.as_object_mut() else {
        return;
    };
    let Some(reasoning) = obj.get_mut("reasoning").and_then(Value::as_object_mut) else {
        return;
    };
    let Some(raw) = reasoning.get("effort").and_then(Value::as_str).map(str::to_string) else {
        return;
    };
    match provider.clamp_reasoning_effort(&raw) {
        Some(mapped) => {
            reasoning.insert("effort".into(), Value::String(mapped));
        }
        None => {
            reasoning.remove("effort");
            if reasoning.is_empty() {
                obj.remove("reasoning");
            }
        }
    }
}

fn estimate_text_tokens(text: &str) -> u64 {
    let mut ascii = 0u64;
    let mut wide = 0u64;
    for ch in text.chars() {
        if ch.is_ascii() {
            ascii += 1;
        } else {
            wide += 1;
        }
    }
    wide + (ascii + 3) / 4
}

fn estimate_anthropic_blocks_tokens(blocks: &[Value]) -> u64 {
    let mut total = 0u64;
    for block in blocks {
        if let Some(text) = block.as_str() {
            total += estimate_text_tokens(text);
            continue;
        }
        match block.get("type").and_then(|v| v.as_str()).unwrap_or("") {
            "text" => {
                total += estimate_text_tokens(
                    block.get("text").and_then(|v| v.as_str()).unwrap_or(""),
                );
            }
            "thinking" => {
                total += estimate_text_tokens(
                    block.get("thinking").and_then(|v| v.as_str()).unwrap_or(""),
                );
            }
            "redacted_thinking" => total += 64,
            "image" => total += 1_000,
            "document" => {
                if let Some(text) = anthropic_text_document_as_text(block) {
                    total += estimate_text_tokens(&text);
                } else {
                    total += 1_500;
                }
            }
            "tool_use" | "server_tool_use" => {
                total += 8;
                total += estimate_text_tokens(
                    block.get("name").and_then(|v| v.as_str()).unwrap_or(""),
                );
                if let Some(input) = block.get("input") {
                    total += estimate_text_tokens(&input.to_string());
                }
            }
            "tool_result" => {
                total += 6;
                if let Some(id) = block.get("tool_use_id").and_then(|v| v.as_str()) {
                    total += estimate_text_tokens(id);
                }
                match block.get("content") {
                    Some(Value::String(text)) => total += estimate_text_tokens(text),
                    Some(Value::Array(items)) => total += estimate_anthropic_blocks_tokens(items),
                    Some(other) if !other.is_null() => {
                        total += estimate_text_tokens(&other.to_string());
                    }
                    _ => {}
                }
            }
            _ => {
                if let Some(text) = block.get("text").and_then(|v| v.as_str()) {
                    total += estimate_text_tokens(text);
                }
            }
        }
    }
    total
}

/// `/v1/messages/count_tokens` 的本地结构估算：按真实文本/工具/图片块计数，避免把 JSON
/// 键名、base64 长度或整包字符数当 token。中文等宽字符按 1 token/字，ASCII 约 4 字符/token。
pub fn estimate_anthropic_input_tokens(payload: &Value) -> u64 {
    let mut total = 0u64;
    match payload.get("system") {
        Some(Value::String(text)) => total += estimate_text_tokens(text),
        Some(Value::Array(blocks)) => total += estimate_anthropic_blocks_tokens(blocks),
        _ => {}
    }
    if let Some(messages) = payload.get("messages").and_then(|v| v.as_array()) {
        for message in messages {
            total += 4;
            match message.get("content") {
                Some(Value::String(text)) => total += estimate_text_tokens(text),
                Some(Value::Array(blocks)) => total += estimate_anthropic_blocks_tokens(blocks),
                _ => {}
            }
        }
    }
    if let Some(tools) = payload.get("tools").and_then(|v| v.as_array()) {
        for tool in tools {
            total += 8;
            total += estimate_text_tokens(
                tool.get("name").and_then(|v| v.as_str()).unwrap_or(""),
            );
            total += estimate_text_tokens(
                tool.get("description").and_then(|v| v.as_str()).unwrap_or(""),
            );
            if let Some(schema) = tool.get("input_schema") {
                total += estimate_text_tokens(&schema.to_string());
            }
        }
    }
    total.max(1)
}

pub fn anthropic_to_responses(payload: &Value, alias: &str) -> Result<Value, TranslationError> {
    let instructions = match payload.get("system") {
        Some(Value::String(s)) => strip_leading_anthropic_billing_header(s).to_string(),
        Some(Value::Array(blocks)) => blocks
            .iter()
            .filter_map(|b| {
                if b.get("type").and_then(|v| v.as_str()) == Some("text") {
                    b.get("text")
                        .and_then(|t| t.as_str())
                        .map(strip_leading_anthropic_billing_header)
                        .map(|s| s.to_string())
                } else {
                    None
                }
            })
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    };

    let mut input_items: Vec<Value> = Vec::new();
    if let Some(Value::Array(messages)) = payload.get("messages") {
        for msg in messages {
            let role = msg
                .get("role")
                .and_then(|v| v.as_str())
                .unwrap_or("user")
                .to_string();
            let blocks: Vec<Value> = match msg.get("content") {
                Some(Value::String(s)) => vec![json!({"type": "text", "text": s})],
                Some(Value::Array(a)) => a.clone(),
                _ => Vec::new(),
            };
            let mut parts: Vec<Value> = Vec::new();
            let mut pending_media: Vec<Value> = Vec::new();
            let flush_parts = |parts: &mut Vec<Value>, input_items: &mut Vec<Value>, role: &str| {
                if parts.is_empty() {
                    return;
                }
                let ptype = if role == "assistant" {
                    "output_text"
                } else {
                    "input_text"
                };
                let mut out_blocks = Vec::new();
                for part in parts.drain(..) {
                    if matches!(
                        part.get("type").and_then(|v| v.as_str()),
                        Some("input_image") | Some("input_file")
                    ) {
                        out_blocks.push(part);
                    } else {
                        out_blocks.push(json!({"type": ptype, "text": part.get("text").and_then(|v| v.as_str()).unwrap_or("")}));
                    }
                }
                input_items.push(json!({"type": "message", "role": role, "content": out_blocks}));
            };
            let flush_tool_media = |pending: &mut Vec<Value>, input_items: &mut Vec<Value>| {
                if !pending.is_empty() {
                    input_items.push(json!({
                        "type": "message",
                        "role": "user",
                        "content": Value::Array(std::mem::take(pending)),
                    }));
                }
            };
            for block in blocks {
                if let Some(s) = block.as_str() {
                    parts.push(json!({"type": "text", "text": s}));
                    continue;
                }
                let btype = block.get("type").and_then(|v| v.as_str()).unwrap_or("");
                match btype {
                    "text" => {
                        parts.push(json!({"type": "text", "text": block.get("text").and_then(|v| v.as_str()).unwrap_or("")}));
                    }
                    "tool_use" => {
                        flush_parts(&mut parts, &mut input_items, &role);
                        let input = block.get("input").cloned().unwrap_or_else(|| json!({}));
                        input_items.push(json!({
                            "type": "function_call",
                            "call_id": block.get("id").and_then(|v| v.as_str()).unwrap_or(""),
                            "name": block.get("name").and_then(|v| v.as_str()).unwrap_or(""),
                            "arguments": input.to_string(),
                        }));
                    }
                    "tool_result" => {
                        flush_parts(&mut parts, &mut input_items, &role);
                        let call_id = block
                            .get("tool_use_id")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string();
                        let mut media: Vec<Value> = Vec::new();
                        let mut output = match block.get("content") {
                            Some(Value::String(s)) => s.clone(),
                            Some(Value::Array(items)) => {
                                let mut lines: Vec<String> = Vec::new();
                                for item in items {
                                    if let Some(s) = item.as_str() {
                                        lines.push(s.to_string());
                                        continue;
                                    }
                                    match item.get("type").and_then(|v| v.as_str()).unwrap_or("") {
                                        "text" => {
                                            if let Some(text) = item.get("text").and_then(|v| v.as_str()) {
                                                lines.push(text.to_string());
                                            }
                                        }
                                        "image" => {
                                            if let Some(image) = anthropic_image_to_input_part(item) {
                                                media.push(image);
                                            }
                                        }
                                        "document" => {
                                            if let Some(text) = anthropic_text_document_as_text(item) {
                                                lines.push(text);
                                            } else if let Some(part) = anthropic_document_to_input_part(item) {
                                                media.push(part);
                                            }
                                        }
                                        _ => {}
                                    }
                                }
                                lines.join("\n")
                            }
                            Some(v) => v.to_string(),
                            None => String::new(),
                        };
                        if !media.is_empty() {
                            if !output.is_empty() {
                                output.push('\n');
                            }
                            output.push_str(TOOL_RESULT_MEDIA_MOVED_MARKER);
                            pending_media.push(tool_media_output_marker(&call_id));
                            pending_media.extend(media);
                        }
                        input_items.push(json!({
                            "type": "function_call_output",
                            "call_id": call_id,
                            "output": output,
                        }));
                    }
                    "image" => {
                        if let Some(image) = anthropic_image_to_input_part(&block) {
                            parts.push(image);
                        }
                    }
                    "document" => {
                        if let Some(part) = anthropic_document_to_input_part(&block) {
                            parts.push(part);
                        }
                    }
                    _ => {}
                }
            }
            flush_tool_media(&mut pending_media, &mut input_items);
            flush_parts(&mut parts, &mut input_items, &role);
        }
    }

    let mut req = Map::new();
    req.insert("model".into(), alias.into());
    req.insert("input".into(), Value::Array(input_items));
    req.insert(
        "stream".into(),
        json!(payload.get("stream").and_then(|v| v.as_bool()).unwrap_or(false)),
    );
    if !instructions.is_empty() {
        req.insert("instructions".into(), instructions.into());
    }
    if let Some(mt) = payload.get("max_tokens").and_then(|v| v.as_u64()) {
        req.insert("max_output_tokens".into(), json!(mt));
    }
    for key in ["temperature", "top_p"] {
        if let Some(v) = payload.get(key) {
            if !v.is_null() {
                req.insert(key.into(), v.clone());
            }
        }
    }
    if let Some(meta) = payload.get("metadata") {
        if meta.is_object() {
            req.insert("metadata".into(), meta.clone());
        }
    }
    if let Some(effort) = anthropic_reasoning_effort(payload) {
        req.insert("reasoning".into(), json!({"effort": effort}));
    }
    if let Some(stop) = payload
        .get("stop_sequences")
        .filter(|v| v.as_array().is_some_and(|a| !a.is_empty()))
    {
        // Responses API 不支持 stop_sequences；保留在内部载荷里供 Chat 翻译成 stop，
        // 池内 Responses 出站前由 server 移除。
        req.insert("stop_sequences".into(), stop.clone());
    }

    let mut tools: Vec<Value> = Vec::new();
    if let Some(Value::Array(list)) = payload.get("tools") {
        for tool in list {
            let ttype = tool.get("type").and_then(|v| v.as_str());
            if (ttype.is_none() || ttype == Some("custom"))
                && tool.get("name").and_then(|v| v.as_str()).is_some()
            {
                let name = tool.get("name").and_then(|v| v.as_str()).unwrap_or("");
                let params = tool
                    .get("input_schema")
                    .cloned()
                    .unwrap_or_else(|| json!({"type": "object", "properties": {}}));
                let mut fnv = Map::new();
                fnv.insert("type".into(), "function".into());
                fnv.insert("name".into(), name.into());
                fnv.insert("parameters".into(), params);
                if let Some(desc) = tool.get("description").and_then(|v| v.as_str()) {
                    fnv.insert("description".into(), desc.into());
                }
                tools.push(Value::Object(fnv));
            } else {
                return Err(TranslationError(format!(
                    "Anthropic 工具类型 {} 无法翻译到 Responses",
                    ttype.unwrap_or("?")
                )));
            }
        }
    }
    if !tools.is_empty() {
        req.insert("tools".into(), Value::Array(tools));
        if let Some(choice) = payload.get("tool_choice") {
            let mapped = match choice {
                Value::String(s) => match s.as_str() {
                    "any" => json!("required"),
                    "auto" | "none" | "required" => json!(s),
                    _ => Value::Null,
                },
                Value::Object(o) => match o.get("type").and_then(|v| v.as_str()) {
                    Some("auto") => json!("auto"),
                    Some("any") => json!("required"),
                    Some("none") => json!("none"),
                    Some("function") | Some("tool") => o
                        .get("name")
                        .or_else(|| o.get("function").and_then(|f| f.get("name")))
                        .and_then(|v| v.as_str())
                        .filter(|s| !s.is_empty())
                        .map(|name| json!({"type": "function", "name": name}))
                        .unwrap_or(Value::Null),
                    _ => Value::Null,
                },
                _ => Value::Null,
            };
            if !mapped.is_null() {
                req.insert("tool_choice".into(), mapped);
            }
        }
    }
    Ok(Value::Object(req))
}

// ================================================================ Responses -> Anthropic 非流式

pub fn responses_to_anthropic(resp: &Value, alias: &str) -> Value {
    let mut content: Vec<Value> = Vec::new();
    let mut has_tool = false;
    if let Some(items) = resp.get("output").and_then(|v| v.as_array()) {
        for item in items {
            match item.get("type").and_then(|v| v.as_str()) {
                Some("message") => {
                    if let Some(parts) = item.get("content").and_then(|v| v.as_array()) {
                        for part in parts {
                            if matches!(
                                part.get("type").and_then(|v| v.as_str()),
                                Some("output_text") | Some("text")
                            ) {
                                let text = part.get("text").and_then(|v| v.as_str()).unwrap_or("");
                                if !text.is_empty() {
                                    content.push(json!({"type": "text", "text": text}));
                                }
                            }
                        }
                    }
                }
                Some("function_call") => {
                    has_tool = true;
                    let raw_args = item.get("arguments").cloned().unwrap_or_else(|| json!("{}"));
                    let parsed = match raw_args.clone() {
                        Value::String(s) => serde_json::from_str::<Value>(&s)
                            .unwrap_or_else(|_| json!({"raw": s})),
                        other => other,
                    };
                    let input = if parsed.is_object() {
                        parsed
                    } else {
                        json!({"raw": parsed})
                    };
                    let id = item
                        .get("call_id")
                        .and_then(|v| v.as_str())
                        .or_else(|| item.get("id").and_then(|v| v.as_str()))
                        .map(|s| s.to_string())
                        .unwrap_or_else(|| short_id("toolu"));
                    content.push(json!({
                        "type": "tool_use",
                        "id": id,
                        "name": item.get("name").and_then(|v| v.as_str()).unwrap_or(""),
                        "input": input,
                    }));
                }
                _ => {}
            }
        }
    }
    let stop_reason = if has_tool {
        "tool_use"
    } else if resp.get("status").and_then(|v| v.as_str()) == Some("incomplete")
        || resp
            .get("incomplete_details")
            .and_then(|v| v.get("reason"))
            .and_then(|v| v.as_str())
            == Some("max_output_tokens")
    {
        "max_tokens"
    } else {
        "end_turn"
    };
    let usage = TokenUsage::from_responses_usage(resp.get("usage").unwrap_or(&Value::Null));
    let out_usage = anthropic_usage_from_responses(&usage);
    let rid = resp.get("id").and_then(|v| v.as_str()).unwrap_or("");
    let msg_id = if let Some(rest) = rid.strip_prefix("resp_") {
        format!("msg_{rest}")
    } else if !rid.is_empty() {
        rid.to_string()
    } else {
        new_id("msg")
    };
    json!({
        "id": msg_id,
        "type": "message",
        "role": "assistant",
        "model": alias,
        "content": content,
        "stop_reason": stop_reason,
        "stop_sequence": Value::Null,
        "usage": out_usage,
    })
}

// ================================================================ Responses SSE -> Anthropic SSE

#[derive(Debug, Default)]
struct AnthropicToolBlock {
    index: usize,
}

pub struct ResponsesToAnthropicStream {
    alias: String,
    buf: Vec<u8>,
    started: bool,
    finished: bool,
    terminal_seen: bool,
    error_message: Option<String>,
    pub message_id: String,
    next_index: usize,
    text_index: Option<usize>,
    tool_blocks: IndexMap<String, AnthropicToolBlock>,
    saw_tool: bool,
    pub last_usage: TokenUsage,
}

impl ResponsesToAnthropicStream {
    pub fn new(alias: &str) -> Self {
        Self {
            alias: alias.to_string(),
            buf: Vec::new(),
            started: false,
            finished: false,
            terminal_seen: false,
            error_message: None,
            message_id: new_id("msg"),
            next_index: 0,
            text_index: None,
            tool_blocks: IndexMap::new(),
            saw_tool: false,
            last_usage: TokenUsage::default(),
        }
    }

    fn next_index(&mut self) -> usize {
        let idx = self.next_index;
        self.next_index += 1;
        idx
    }

    fn start(&mut self) -> Vec<u8> {
        if self.started {
            return Vec::new();
        }
        self.started = true;
        anthropic_event(
            "message_start",
            &json!({
                "type": "message_start",
                "message": {
                    "id": self.message_id,
                    "type": "message",
                    "role": "assistant",
                    "model": self.alias,
                    "content": [],
                    "stop_reason": Value::Null,
                    "stop_sequence": Value::Null,
                    "usage": {"input_tokens": 0, "output_tokens": 0}
                }
            }),
        )
    }

    fn close_text(&mut self) -> Vec<u8> {
        let Some(idx) = self.text_index.take() else {
            return Vec::new();
        };
        anthropic_event(
            "content_block_stop",
            &json!({"type": "content_block_stop", "index": idx}),
        )
    }

    fn close_all_blocks(&mut self) -> Vec<u8> {
        let mut out = self.close_text();
        let mut blocks: Vec<AnthropicToolBlock> = std::mem::take(&mut self.tool_blocks).into_values().collect();
        blocks.sort_by_key(|b| b.index);
        for b in blocks {
            out.extend(anthropic_event(
                "content_block_stop",
                &json!({"type": "content_block_stop", "index": b.index}),
            ));
        }
        out
    }

    fn usage_from_response(&mut self, usage: &Value) -> Value {
        let tu = TokenUsage::from_responses_usage(usage);
        self.last_usage = tu.clone();
        anthropic_usage_from_responses(&tu)
    }

    fn stop_reason(&self, resp: &Value) -> &'static str {
        if self.saw_tool {
            return "tool_use";
        }
        if let Some(items) = resp.get("output").and_then(|v| v.as_array()) {
            if items
                .iter()
                .any(|it| it.get("type").and_then(|v| v.as_str()) == Some("function_call"))
            {
                return "tool_use";
            }
        }
        if resp.get("status").and_then(|v| v.as_str()) == Some("incomplete")
            || resp
                .get("incomplete_details")
                .and_then(|v| v.get("reason"))
                .and_then(|v| v.as_str())
                == Some("max_output_tokens")
        {
            return "max_tokens";
        }
        "end_turn"
    }

    fn handle_event(&mut self, ev: &Value) -> Vec<u8> {
        let etype = ev.get("type").and_then(|v| v.as_str()).unwrap_or("");
        match etype {
            "response.created" => {
                if let Some(resp) = ev.get("response") {
                    if let Some(rid) = resp.get("id").and_then(|v| v.as_str()) {
                        if let Some(rest) = rid.strip_prefix("resp_") {
                            self.message_id = format!("msg_{rest}");
                        } else if !rid.is_empty() {
                            self.message_id = rid.to_string();
                        }
                    }
                }
                self.start()
            }
            "response.output_text.delta" => {
                let mut out = self.start();
                if self.text_index.is_none() {
                    let idx = self.next_index();
                    self.text_index = Some(idx);
                    out.extend(anthropic_event(
                        "content_block_start",
                        &json!({
                            "type": "content_block_start",
                            "index": idx,
                            "content_block": {"type": "text", "text": ""}
                        }),
                    ));
                }
                let delta = ev.get("delta").and_then(|v| v.as_str()).unwrap_or("");
                if !delta.is_empty() {
                    out.extend(anthropic_event(
                        "content_block_delta",
                        &json!({
                            "type": "content_block_delta",
                            "index": self.text_index.unwrap_or(0),
                            "delta": {"type": "text_delta", "text": delta}
                        }),
                    ));
                }
                out
            }
            "response.output_item.added" => {
                let item = ev.get("item").cloned().unwrap_or_else(|| json!({}));
                if item.get("type").and_then(|v| v.as_str()) != Some("function_call") {
                    return Vec::new();
                }
                let mut out = self.start();
                out.extend(self.close_text());
                let item_id = item
                    .get("id")
                    .and_then(|v| v.as_str())
                    .or_else(|| item.get("call_id").and_then(|v| v.as_str()))
                    .unwrap_or("")
                    .to_string();
                if !item_id.is_empty() && self.tool_blocks.contains_key(&item_id) {
                    return out;
                }
                let idx = self.next_index();
                let key = if item_id.is_empty() {
                    format!("__anon_{idx}")
                } else {
                    item_id
                };
                self.tool_blocks.insert(key, AnthropicToolBlock { index: idx });
                self.saw_tool = true;
                let tool_id = item
                    .get("call_id")
                    .and_then(|v| v.as_str())
                    .or_else(|| item.get("id").and_then(|v| v.as_str()))
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| short_id("toolu"));
                out.extend(anthropic_event(
                    "content_block_start",
                    &json!({
                        "type": "content_block_start",
                        "index": idx,
                        "content_block": {
                            "type": "tool_use",
                            "id": tool_id,
                            "name": item.get("name").and_then(|v| v.as_str()).unwrap_or(""),
                            "input": {}
                        }
                    }),
                ));
                out
            }
            "response.function_call_arguments.delta" => {
                let item_id = ev.get("item_id").and_then(|v| v.as_str()).unwrap_or("");
                let index = self
                    .tool_blocks
                    .get(item_id)
                    .map(|b| b.index)
                    .or_else(|| {
                        if self.tool_blocks.len() == 1 {
                            self.tool_blocks.values().next().map(|b| b.index)
                        } else {
                            None
                        }
                    });
                let Some(index) = index else {
                    return Vec::new();
                };
                let delta = ev.get("delta").and_then(|v| v.as_str()).unwrap_or("");
                if delta.is_empty() {
                    return Vec::new();
                }
                anthropic_event(
                    "content_block_delta",
                    &json!({
                        "type": "content_block_delta",
                        "index": index,
                        "delta": {"type": "input_json_delta", "partial_json": delta}
                    }),
                )
            }
            "response.output_item.done" => {
                let item = ev.get("item").cloned().unwrap_or_else(|| json!({}));
                match item.get("type").and_then(|v| v.as_str()) {
                    Some("message") => self.close_text(),
                    Some("function_call") => {
                        let item_id = item
                            .get("id")
                            .and_then(|v| v.as_str())
                            .or_else(|| item.get("call_id").and_then(|v| v.as_str()))
                            .unwrap_or("")
                            .to_string();
                        let mut block = self.tool_blocks.shift_remove(&item_id);
                        if block.is_none() && self.tool_blocks.len() == 1 {
                            let key = self.tool_blocks.keys().next().cloned().unwrap();
                            block = self.tool_blocks.shift_remove(&key);
                        }
                        match block {
                            Some(b) => anthropic_event(
                                "content_block_stop",
                                &json!({"type": "content_block_stop", "index": b.index}),
                            ),
                            None => Vec::new(),
                        }
                    }
                    _ => Vec::new(),
                }
            }
            "response.completed" | "response.incomplete" => {
                self.terminal_seen = true;
                let resp = ev.get("response").cloned().unwrap_or_else(|| json!({}));
                let mut out = self.start();
                out.extend(self.close_all_blocks());
                let usage = self.usage_from_response(resp.get("usage").unwrap_or(&Value::Null));
                let stop_reason = self.stop_reason(&resp);
                out.extend(anthropic_event(
                    "message_delta",
                    &json!({
                        "type": "message_delta",
                        "delta": {"stop_reason": stop_reason, "stop_sequence": Value::Null},
                        "usage": usage
                    }),
                ));
                out.extend(anthropic_event("message_stop", &json!({"type": "message_stop"})));
                self.finished = true;
                out
            }
            "response.failed" | "error" => {
                self.terminal_seen = true;
                let err = ev
                    .get("error")
                    .or_else(|| ev.get("response").and_then(|r| r.get("error")))
                    .cloned()
                    .unwrap_or_else(|| json!({}));
                let message = err
                    .get("message")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| err.to_string());
                self.error_message = Some(message.clone());
                self.finished = true;
                let mut out = self.start();
                out.extend(anthropic_event(
                    "error",
                    &json!({"type": "error", "error": {"type": "api_error", "message": message}}),
                ));
                out
            }
            _ => Vec::new(),
        }
    }

    pub fn feed(&mut self, raw: &[u8]) -> Vec<u8> {
        if raw.is_empty() {
            return Vec::new();
        }
        for b in raw {
            if *b == b'\r' {
                continue;
            }
            self.buf.push(*b);
        }
        let mut out = Vec::new();
        loop {
            let Some(pos) = self.buf.windows(2).position(|w| w == b"\n\n") else {
                break;
            };
            let block: Vec<u8> = self.buf.drain(..pos + 2).collect();
            let block = &block[..block.len() - 2];
            let text = String::from_utf8_lossy(block);
            let data: String = text
                .lines()
                .filter_map(|line| line.strip_prefix("data:"))
                .map(|s| s.trim().to_string())
                .collect::<Vec<_>>()
                .join("\n");
            if data.is_empty() || data == "[DONE]" {
                continue;
            }
            let Ok(ev) = serde_json::from_str::<Value>(&data) else {
                continue;
            };
            if ev.is_object() {
                out.extend(self.handle_event(&ev));
            }
        }
        out
    }

    pub fn finish(&mut self) -> Vec<u8> {
        if self.finished {
            return Vec::new();
        }
        let mut out = self.start();
        out.extend(self.close_all_blocks());
        let stop_reason = if self.saw_tool { "tool_use" } else { "end_turn" };
        out.extend(anthropic_event(
            "message_delta",
            &json!({
                "type": "message_delta",
                "delta": {"stop_reason": stop_reason, "stop_sequence": Value::Null},
                "usage": {"input_tokens": 0, "output_tokens": 0}
            }),
        ));
        out.extend(anthropic_event("message_stop", &json!({"type": "message_stop"})));
        self.finished = true;
        out
    }

    pub fn usage_summary(&self) -> TokenUsage {
        self.last_usage.clone()
    }

    pub fn has_terminal_event(&self) -> bool {
        self.terminal_seen
    }

    pub fn error_message(&self) -> Option<&str> {
        self.error_message.as_deref()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::AuthKind;

    fn provider(wire: crate::config::Wire) -> ProviderConfig {
        ProviderConfig {
            name: "demo".into(),
            wire,
            base_url: "http://127.0.0.1:1".into(),
            usage_url: None,
            auth: AuthKind::Bearer,
            headers: IndexMap::new(),
            forward_headers: Vec::new(),
            supports_reasoning_effort: true,
            reasoning_effort_levels: Vec::new(),
            default_reasoning_effort: None,
            max_tokens_param: "max_tokens".into(),
            billing_mode: None,
            proxy: None,
            input_includes_cache: true,
            preset: None,
            accounts: Vec::new(),
        }
    }

    #[test]
    fn responses_to_chat_basic() {
        let payload = json!({
            "model": "m",
            "instructions": "be brief",
            "input": "hi",
            "max_output_tokens": 32,
            "stream": true,
            "tools": [{"type": "function", "name": "f", "parameters": {"type": "object"}}]
        });
        let out = responses_to_chat(&payload, "up-m", &provider(crate::config::Wire::Chat)).unwrap();
        assert_eq!(out["model"], "up-m");
        assert_eq!(out["messages"][0]["role"], "system");
        assert_eq!(out["messages"][1]["content"], "hi");
        assert_eq!(out["max_tokens"], 32);
        assert_eq!(out["stream"], true);
        assert_eq!(out["stream_options"]["include_usage"], true);
        assert_eq!(out["tools"][0]["function"]["name"], "f");
    }

    #[test]
    fn responses_to_chat_rejects_hosted_tool() {
        let payload = json!({"input": "hi", "tools": [{"type": "web_search"}]});
        let err = responses_to_chat(&payload, "up", &provider(crate::config::Wire::Chat)).unwrap_err();
        assert!(err.0.contains("web_search"));
    }

    #[test]
    fn chat_to_responses_nonstream() {
        let chat = json!({
            "id": "chatcmpl-1",
            "created": 123,
            "model": "up",
            "choices": [{"message": {"role": "assistant", "content": "hi", "reasoning_content": "think",
                "tool_calls": [{"id": "call_1", "type": "function", "function": {"name": "f", "arguments": "{\"a\":1}"}}]},
                "finish_reason": "tool_calls"}],
            "usage": {"prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15,
                "prompt_tokens_details": {"cached_tokens": 4}}
        });
        let resp = chat_to_responses(&chat, "alias");
        assert_eq!(resp["object"], "response");
        assert_eq!(resp["model"], "alias");
        assert_eq!(resp["output"][0]["type"], "reasoning");
        assert_eq!(resp["output"][1]["content"][0]["text"], "hi");
        assert_eq!(resp["output"][2]["type"], "function_call");
        assert_eq!(resp["usage"]["input_tokens"], 10);
        assert_eq!(resp["usage"]["input_tokens_details"]["cached_tokens"], 4);
    }

    #[test]
    fn anthropic_roundtrip_nonstream() {
        let req = json!({
            "model": "claude", "max_tokens": 100,
            "system": [{"type": "text", "text": "sys"}],
            "messages": [{"role": "user", "content": [{"type": "text", "text": "hello"}]}],
            "tools": [{"name": "lookup", "description": "d", "input_schema": {"type": "object"}}]
        });
        let r = anthropic_to_responses(&req, "alias").unwrap();
        assert_eq!(r["instructions"], "sys");
        assert_eq!(r["input"][0]["content"][0]["type"], "input_text");
        assert_eq!(r["tools"][0]["name"], "lookup");

        let resp = json!({
            "id": "resp_abc", "status": "completed", "model": "alias",
            "output": [{"type": "message", "content": [{"type": "output_text", "text": "world"}]},
                       {"type": "function_call", "id": "fc1", "call_id": "call_1", "name": "lookup", "arguments": "{\"q\":\"x\"}"}],
            "usage": {"input_tokens": 20, "output_tokens": 7, "input_tokens_details": {"cached_tokens": 5}}
        });
        let a = responses_to_anthropic(&resp, "alias");
        assert_eq!(a["id"], "msg_abc");
        assert_eq!(a["stop_reason"], "tool_use");
        assert_eq!(a["content"][0]["text"], "world");
        assert_eq!(a["content"][1]["input"]["q"], "x");
        // Anthropic input_tokens 不含缓存命中，缓存单列，三桶互斥
        assert_eq!(a["usage"]["input_tokens"], 15);
        assert_eq!(a["usage"]["cache_read_input_tokens"], 5);
    }

    #[test]
    fn anthropic_translation_strips_billing_header_and_maps_reasoning_stop_and_tool_choice() {
        let req = json!({
            "model": "claude-sonnet-5",
            "max_tokens": 100,
            "system": [
                {"type": "text", "text": "x-anthropic-billing-header: cc_version=2.1.352; cch=abc;\n\nYou are Claude Code."},
                {"type": "text", "text": "Second block"}
            ],
            "messages": [{"role": "user", "content": "hi"}],
            "thinking": {"type": "adaptive", "display": "omitted"},
            "output_config": {"effort": "high"},
            "stop_sequences": ["END"],
            "tools": [{"name": "Bash", "input_schema": {"type": "object"}}],
            "tool_choice": {"type": "none"}
        });
        let r = anthropic_to_responses(&req, "alias").unwrap();
        assert_eq!(r["instructions"], "You are Claude Code.\nSecond block");
        assert_eq!(r["reasoning"]["effort"], "high");
        assert_eq!(r["stop_sequences"], json!(["END"]));
        assert_eq!(r["tool_choice"], "none");

        let chat = responses_to_chat(&r, "up", &provider(crate::config::Wire::Chat)).unwrap();
        assert_eq!(chat["stop"], json!(["END"]));
        assert_eq!(chat["tool_choice"], "none");
        assert_eq!(chat["reasoning_effort"], "high");

        let disabled = json!({
            "model": "claude-sonnet-5",
            "messages": [{"role": "user", "content": "hi"}],
            "thinking": {"type": "disabled"},
            "output_config": {"effort": "high"}
        });
        let d = anthropic_to_responses(&disabled, "alias").unwrap();
        assert_eq!(d["reasoning"]["effort"], "low");
    }

    #[test]
    fn anthropic_reasoning_effort_handles_omitted_thinking_for_point_release_models() {
        let omitted = json!({
            "model": "claude-opus-5-5",
            "messages": [{"role": "user", "content": "hi"}]
        });
        let r = anthropic_to_responses(&omitted, "alias").unwrap();
        assert_eq!(r["reasoning"]["effort"], "high");

        let explicit = json!({
            "model": "claude-sonnet-5-5",
            "messages": [{"role": "user", "content": "hi"}],
            "output_config": {"effort": "medium"}
        });
        let r = anthropic_to_responses(&explicit, "alias").unwrap();
        assert_eq!(r["reasoning"]["effort"], "medium");

        let disabled = json!({
            "model": "claude-haiku-5-5",
            "messages": [{"role": "user", "content": "hi"}],
            "thinking": {"type": "disabled"},
            "output_config": {"effort": "medium"}
        });
        let r = anthropic_to_responses(&disabled, "alias").unwrap();
        assert_eq!(r["reasoning"]["effort"], "low");
    }

    #[test]
    fn provider_reasoning_levels_clamp_requested_effort() {
        let mut p = provider(crate::config::Wire::Chat);
        p.reasoning_effort_levels = vec!["low".into(), "high".into(), "max".into()];
        assert_eq!(p.clamp_reasoning_effort("minimal").as_deref(), Some("low"));
        assert_eq!(p.clamp_reasoning_effort("low").as_deref(), Some("low"));
        assert_eq!(p.clamp_reasoning_effort("medium").as_deref(), Some("high"));
        assert_eq!(p.clamp_reasoning_effort("high").as_deref(), Some("high"));
        assert_eq!(p.clamp_reasoning_effort("xhigh").as_deref(), Some("max"));
        assert_eq!(p.clamp_reasoning_effort("max").as_deref(), Some("max"));
        assert_eq!(p.clamp_reasoning_effort("ultra").as_deref(), Some("max"));
        assert_eq!(p.clamp_reasoning_effort("none"), None);
        assert_eq!(p.clamp_reasoning_effort("bogus").as_deref(), Some("high"));
        // 客户端别名 enabled/adaptive 视为 high；默认档位不会被压到 high 以下
        assert_eq!(p.clamp_reasoning_effort("enabled").as_deref(), Some("high"));
        assert_eq!(p.clamp_reasoning_effort("adaptive").as_deref(), Some("high"));
        let mut custom_default = p.clone();
        custom_default.default_reasoning_effort = Some("low".into());
        assert_eq!(custom_default.clamp_reasoning_effort("bogus").as_deref(), Some("low"));

        let mut with_none = p.clone();
        with_none.reasoning_effort_levels = vec!["none".into(), "high".into()];
        assert_eq!(with_none.clamp_reasoning_effort("none").as_deref(), Some("none"));

        let mut no_levels = p.clone();
        no_levels.reasoning_effort_levels.clear();
        assert_eq!(no_levels.clamp_reasoning_effort("xhigh").as_deref(), Some("xhigh"));
        assert_eq!(no_levels.clamp_reasoning_effort("none").as_deref(), Some("none"));

        let mut unsupported = p.clone();
        unsupported.supports_reasoning_effort = false;
        assert_eq!(unsupported.clamp_reasoning_effort("high"), None);
    }

    #[test]
    fn preset_reasoning_levels_fallback_and_chat_effort_aliases() {
        let mut p = provider(crate::config::Wire::Chat);
        p.name = "opencode-go".into();
        // 未显式声明档位时按 assets/config/presets.yaml 预设回落
        assert_eq!(p.effective_reasoning_levels(), vec!["low", "high", "max"]);
        assert_eq!(p.clamp_reasoning_effort("medium").as_deref(), Some("high"));
        assert_eq!(p.clamp_reasoning_effort("xhigh").as_deref(), Some("max"));

        // Chat 入站兼容多家字段：reasoning_effort / reasoning.effort / thinking / enable_thinking
        let a = chat_request_to_responses(
            &json!({"model": "m", "messages": [], "reasoning_effort": "low"}),
            "m",
        ).unwrap();
        assert_eq!(a["reasoning"]["effort"], "low");
        let b = chat_request_to_responses(
            &json!({"model": "m", "messages": [], "reasoning": {"effort": "max"}}),
            "m",
        ).unwrap();
        assert_eq!(b["reasoning"]["effort"], "max");
        let c = chat_request_to_responses(
            &json!({"model": "m", "messages": [], "thinking": {"type": "disabled"}}),
            "m",
        ).unwrap();
        assert_eq!(c["reasoning"]["effort"], "disabled");
        let d = chat_request_to_responses(
            &json!({"model": "m", "messages": [], "enable_thinking": true}),
            "m",
        ).unwrap();
        assert_eq!(d["reasoning"]["effort"], "enabled");
    }

    #[test]
    fn anthropic_effort_preserves_native_xhigh_and_max() {
        let xhigh = json!({
            "model": "claude-opus-5-5",
            "messages": [{"role": "user", "content": "hi"}],
            "thinking": {"type": "adaptive"},
            "output_config": {"effort": "xhigh"}
        });
        let r = anthropic_to_responses(&xhigh, "alias").unwrap();
        assert_eq!(r["reasoning"]["effort"], "xhigh");

        let max = json!({
            "model": "claude-opus-5-5",
            "messages": [{"role": "user", "content": "hi"}],
            "thinking": {"type": "adaptive"},
            "output_config": {"effort": "max"}
        });
        let r = anthropic_to_responses(&max, "alias").unwrap();
        assert_eq!(r["reasoning"]["effort"], "max");

        let mut chat_provider = provider(crate::config::Wire::Chat);
        chat_provider.reasoning_effort_levels = vec!["low".into(), "high".into(), "max".into()];
        let chat = responses_to_chat(&r, "up", &chat_provider).unwrap();
        assert_eq!(chat["reasoning_effort"], "max");
    }

    #[test]
    fn responses_outbound_clamps_reasoning_effort_by_provider_levels() {
        let mut p = provider(crate::config::Wire::Responses);
        p.reasoning_effort_levels = vec!["low".into(), "high".into(), "max".into()];
        let mut body = json!({"model": "m", "reasoning": {"effort": "xhigh", "summary": "auto"}});
        apply_provider_reasoning_effort(&mut body, &p);
        assert_eq!(body["reasoning"]["effort"], "max");
        assert_eq!(body["reasoning"]["summary"], "auto");

        let mut body = json!({"model": "m", "reasoning": {"effort": "none"}});
        apply_provider_reasoning_effort(&mut body, &p);
        assert!(body.get("reasoning").is_none(), "{body}");

        let mut no_levels = p.clone();
        no_levels.reasoning_effort_levels.clear();
        let mut body = json!({"model": "m", "reasoning": {"effort": "xhigh"}});
        apply_provider_reasoning_effort(&mut body, &no_levels);
        assert_eq!(body["reasoning"]["effort"], "xhigh");
    }

    #[test]
    fn anthropic_tool_result_media_and_text_documents_convert() {
        let req = json!({
            "model": "claude-sonnet-5-5",
            "max_tokens": 128000,
            "messages": [
                {"role": "assistant", "content": [
                    {"type": "tool_use", "id": "call_img", "name": "Read", "input": {"path": "a.png"}},
                    {"type": "tool_use", "id": "call_doc", "name": "Read", "input": {"path": "a.log"}}
                ]},
                {"role": "user", "content": [
                    {"type": "tool_result", "tool_use_id": "call_img", "content": [
                        {"type": "text", "text": "caption"},
                        {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "QUJD"}}
                    ]},
                    {"type": "tool_result", "tool_use_id": "call_doc", "content": [
                        {"type": "document", "title": "app.log", "source": {"type": "text", "media_type": "text/plain", "data": "boot ok"}}
                    ]},
                    {"type": "text", "text": "continue"}
                ]},
                {"role": "user", "content": [
                    {"type": "document", "title": "notes.txt", "source": {"type": "text", "media_type": "text/plain", "data": "hello doc"}}
                ]}
            ]
        });
        let out = anthropic_to_responses(&req, "pool").unwrap();
        let input = out["input"].as_array().unwrap();
        assert_eq!(input[0]["type"], "function_call");
        assert_eq!(input[1]["type"], "function_call");
        assert_eq!(input[2]["type"], "function_call_output");
        assert_eq!(input[2]["call_id"], "call_img");
        let img_output = input[2]["output"].as_str().unwrap();
        assert!(img_output.contains("caption"), "{img_output}");
        assert!(img_output.contains("tool result media moved"), "{img_output}");
        assert!(!img_output.contains("QUJD"), "{img_output}");
        assert_eq!(input[3]["type"], "function_call_output");
        assert_eq!(input[3]["call_id"], "call_doc");
        assert!(input[3]["output"]
            .as_str()
            .unwrap()
            .contains("<document title=\"app.log\">\nboot ok\n</document>"));
        assert_eq!(input[4]["type"], "message");
        assert_eq!(input[4]["role"], "user");
        assert_eq!(input[4]["content"][0]["type"], "input_text");
        assert!(input[4]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("call_img"));
        assert_eq!(input[4]["content"][1]["type"], "input_image");
        assert_eq!(input[4]["content"][1]["image_url"], "data:image/png;base64,QUJD");
        assert_eq!(input[5]["role"], "user");
        assert_eq!(input[5]["content"][0]["text"], "continue");
        assert!(input[6]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("<document title=\"notes.txt\">\nhello doc\n</document>"));

        let chat = responses_to_chat(&out, "up", &provider(crate::config::Wire::Chat)).unwrap();
        let messages = chat["messages"].as_array().unwrap();
        let tool = messages
            .iter()
            .find(|m| m["role"] == "tool" && m["tool_call_id"] == "call_img")
            .unwrap();
        assert!(tool["content"].as_str().unwrap().contains("caption"));
        let media_message = messages
            .iter()
            .find(|m| {
                m["role"] == "user"
                    && m["content"]
                        .as_array()
                        .is_some_and(|parts| parts.iter().any(|p| p["type"] == "image_url"))
            })
            .unwrap();
        let image = media_message["content"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["type"] == "image_url")
            .unwrap();
        assert_eq!(image["image_url"]["url"], "data:image/png;base64,QUJD");
    }

    #[test]
    fn responses_to_chat_moves_function_call_output_array_media_to_user_message() {
        let req = json!({
            "model": "m",
            "input": [
                {"type": "function_call", "call_id": "c1", "name": "read", "arguments": "{}"},
                {"type": "function_call_output", "call_id": "c1", "output": [
                    {"type": "input_text", "text": "caption"},
                    {"type": "input_image", "image_url": "data:image/png;base64,QUJD"}
                ]}
            ]
        });
        let chat = responses_to_chat(&req, "up", &provider(crate::config::Wire::Chat)).unwrap();
        let messages = chat["messages"].as_array().unwrap();
        assert_eq!(messages[0]["role"], "assistant");
        assert_eq!(messages[1]["role"], "tool");
        let tool_content = messages[1]["content"].as_str().unwrap();
        assert!(tool_content.contains("caption"), "{tool_content}");
        assert!(tool_content.contains("tool result media moved"), "{tool_content}");
        assert!(!tool_content.contains("QUJD"), "{tool_content}");
        assert_eq!(messages[2]["role"], "user");
        let parts = messages[2]["content"].as_array().unwrap();
        assert_eq!(parts[0]["type"], "text");
        assert!(parts[0]["text"].as_str().unwrap().contains("c1"));
        assert_eq!(parts[1]["type"], "image_url");
        assert_eq!(parts[1]["image_url"]["url"], "data:image/png;base64,QUJD");
    }

    #[test]
    fn estimate_anthropic_input_tokens_counts_text_media_and_tools() {
        let ascii = json!({
            "model": "m",
            "messages": [{"role": "user", "content": "hello"}]
        });
        let ascii_tokens = estimate_anthropic_input_tokens(&ascii);
        assert!((5..=20).contains(&ascii_tokens), "ascii={ascii_tokens}");
        let cjk = json!({
            "model": "m",
            "messages": [{"role": "user", "content": "你好世界"}]
        });
        assert!(estimate_anthropic_input_tokens(&cjk) > ascii_tokens);
        let with_image = json!({
            "model": "m",
            "messages": [{"role": "user", "content": [
                {"type": "text", "text": "hi"},
                {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "QUJD"}}
            ]}]
        });
        assert!(estimate_anthropic_input_tokens(&with_image) > 1_000);
        let with_tools = json!({
            "model": "m",
            "messages": [{"role": "user", "content": "hi"}],
            "tools": [{"name": "read", "description": "read file", "input_schema": {"type": "object", "properties": {"path": {"type": "string"}}}}]
        });
        let plain = json!({
            "model": "m",
            "messages": [{"role": "user", "content": "hi"}]
        });
        assert!(
            estimate_anthropic_input_tokens(&with_tools)
                > estimate_anthropic_input_tokens(&plain) + 10
        );
    }

    #[test]
    fn chat_stream_translator_emits_sse() {
        let mut tr = ChatStreamTranslator::new("alias");
        let mut out = Vec::new();
        out.extend(tr.feed(b"data: {\"choices\":[{\"delta\":{\"content\":\"he\"}}]}\n\n"));
        out.extend(tr.feed(b"data: {\"choices\":[{\"delta\":{\"content\":\"llo\"},\"finish_reason\":\"stop\"}]}\n\n"));
        out.extend(tr.feed(b"data: {\"usage\":{\"prompt_tokens\":8,\"completion_tokens\":2}}\n\n"));
        out.extend(tr.feed(b"data: [DONE]\n\n"));
        let text = String::from_utf8_lossy(&out);
        assert!(text.contains("event: response.created"));
        assert!(text.contains("response.output_text.delta"));
        assert!(text.contains("hello"));
        assert!(text.contains("event: response.completed"));
        assert_eq!(tr.usage_summary().input_tokens, 8);
        assert_eq!(tr.usage_summary().output_tokens, 2);
    }

    #[test]
    fn responses_stream_to_anthropic_translator() {
        let mut tr = ResponsesToAnthropicStream::new("alias");
        let mut out = Vec::new();
        out.extend(tr.feed(b"data: {\"type\":\"response.created\",\"response\":{\"id\":\"resp_x\"}}\n\n"));
        out.extend(tr.feed(b"data: {\"type\":\"response.output_text.delta\",\"delta\":\"hi\"}\n\n"));
        out.extend(tr.feed(b"data: {\"type\":\"response.output_item.added\",\"item\":{\"type\":\"function_call\",\"id\":\"fc1\",\"call_id\":\"call_1\",\"name\":\"f\"}}\n\n"));
        out.extend(tr.feed(b"data: {\"type\":\"response.function_call_arguments.delta\",\"item_id\":\"fc1\",\"delta\":\"{\\\"a\\\":\"}\n\n"));
        out.extend(tr.feed(b"data: {\"type\":\"response.output_item.done\",\"item\":{\"type\":\"function_call\",\"id\":\"fc1\"}}\n\n"));
        out.extend(tr.feed(b"data: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\",\"usage\":{\"input_tokens\":1000,\"output_tokens\":3,\"input_tokens_details\":{\"cached_tokens\":800}}}}\n\n"));
        let text = String::from_utf8_lossy(&out);
        assert!(text.contains("event: message_start"));
        assert!(text.contains("text_delta"));
        assert!(text.contains("input_json_delta"));
        assert!(text.contains("\"stop_reason\":\"tool_use\""));
        assert!(text.contains("event: message_stop"));
        // message_delta 的 usage 同样减去缓存命中的 input，缓存单列
        assert!(text.contains("\"input_tokens\":200"), "{text}");
        assert!(text.contains("\"cache_read_input_tokens\":800"), "{text}");
        assert_eq!(tr.usage_summary().input_tokens, 1000);
    }

    #[test]
    fn responses_to_anthropic_stream_marks_incomplete_and_failed_terminal_events() {
        let mut tr = ResponsesToAnthropicStream::new("alias");
        let mut out = Vec::new();
        out.extend(tr.feed(b"data: {\"type\":\"response.created\",\"response\":{\"id\":\"resp_x\"}}\n\n"));
        out.extend(tr.feed(b"data: {\"type\":\"response.output_text.delta\",\"delta\":\"hi\"}\n\n"));
        out.extend(tr.feed(b"data: {\"type\":\"response.incomplete\",\"response\":{\"status\":\"incomplete\",\"incomplete_details\":{\"reason\":\"max_output_tokens\"},\"usage\":{\"input_tokens\":5,\"output_tokens\":2}}}\n\n"));
        let text = String::from_utf8_lossy(&out);
        assert!(text.contains("\"stop_reason\":\"max_tokens\""), "{text}");
        assert!(text.contains("event: message_stop"), "{text}");
        assert!(tr.has_terminal_event());
        assert!(tr.error_message().is_none());

        let mut failed = ResponsesToAnthropicStream::new("alias");
        let out = failed.feed(b"data: {\"type\":\"response.failed\",\"response\":{\"error\":{\"message\":\"boom\"}}}\n\n");
        let text = String::from_utf8_lossy(&out);
        assert!(text.contains("event: error"), "{text}");
        assert!(text.contains("boom"), "{text}");
        assert!(failed.has_terminal_event());
        assert_eq!(failed.error_message(), Some("boom"));

        let mut truncated = ResponsesToAnthropicStream::new("alias");
        truncated.feed(b"data: {\"type\":\"response.output_text.delta\",\"delta\":\"PARTIAL\"}\n\n");
        assert!(!truncated.has_terminal_event());
    }
}

// ================================================================ Responses <-> Chat 客户端入口（/v1/chat/completions）

fn chat_text_of(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(items) => items
            .iter()
            .filter_map(|p| {
                p.as_str().map(|s| s.to_string()).or_else(|| {
                    p.get("text")
                        .and_then(|t| t.as_str())
                        .map(|s| s.to_string())
                })
            })
            .collect::<Vec<_>>()
            .join(""),
        _ => String::new(),
    }
}

fn chat_content_to_responses(content: &Value, role: &str) -> Value {
    match content {
        Value::String(s) => Value::String(s.clone()),
        Value::Array(parts) => {
            let mut out: Vec<Value> = Vec::new();
            for part in parts {
                if let Some(s) = part.as_str() {
                    out.push(json!({"type": if role == "assistant" { "output_text" } else { "input_text" }, "text": s}));
                    continue;
                }
                let ptype = part.get("type").and_then(|v| v.as_str()).unwrap_or("");
                match ptype {
                    "text" => {
                        let text = part.get("text").and_then(|v| v.as_str()).unwrap_or("");
                        out.push(json!({"type": if role == "assistant" { "output_text" } else { "input_text" }, "text": text}));
                    }
                    "image_url" => {
                        let url = part
                            .get("image_url")
                            .and_then(|v| v.get("url").or(Some(v)))
                            .and_then(|v| v.as_str())
                            .unwrap_or("");
                        out.push(json!({"type": "input_image", "image_url": url}));
                    }
                    _ => {}
                }
            }
            Value::Array(out)
        }
        _ => Value::String(String::new()),
    }
}

/// 入站 Chat Completions 请求 -> 内部 Responses 请求。
pub fn chat_request_to_responses(chat: &Value, alias: &str) -> Result<Value, TranslationError> {
    let messages = chat
        .get("messages")
        .and_then(|v| v.as_array())
        .ok_or_else(|| TranslationError("messages 必须是数组".into()))?;
    let mut instructions_parts: Vec<String> = Vec::new();
    let mut input: Vec<Value> = Vec::new();
    for msg in messages {
        let role = msg.get("role").and_then(|v| v.as_str()).unwrap_or("user");
        let content = msg.get("content").cloned().unwrap_or(Value::Null);
        match role {
            "system" | "developer" => {
                let text = chat_text_of(&content);
                if !text.is_empty() {
                    instructions_parts.push(text);
                }
            }
            "user" => {
                input.push(json!({"role": "user", "content": chat_content_to_responses(&content, "user")}));
            }
            "assistant" => {
                let text = chat_text_of(&content);
                if !text.is_empty() {
                    input.push(json!({"role": "assistant", "content": text}));
                }
                if let Some(calls) = msg.get("tool_calls").and_then(|v| v.as_array()) {
                    for call in calls {
                        let fnv = call.get("function").cloned().unwrap_or_else(|| json!({}));
                        input.push(json!({
                            "type": "function_call",
                            "call_id": call.get("id").and_then(|v| v.as_str()).unwrap_or(""),
                            "name": fnv.get("name").and_then(|v| v.as_str()).unwrap_or(""),
                            "arguments": fnv.get("arguments").and_then(|v| v.as_str()).unwrap_or("{}"),
                        }));
                    }
                }
            }
            "tool" => {
                let text = chat_text_of(&content);
                input.push(json!({
                    "type": "function_call_output",
                    "call_id": msg.get("tool_call_id").and_then(|v| v.as_str()).unwrap_or(""),
                    "output": text,
                }));
            }
            _ => {
                input.push(json!({"role": "user", "content": chat_content_to_responses(&content, "user")}));
            }
        }
    }
    let mut out = Map::new();
    out.insert("model".into(), json!(alias));
    out.insert("input".into(), Value::Array(input));
    if !instructions_parts.is_empty() {
        out.insert("instructions".into(), json!(instructions_parts.join("\n\n")));
    }
    if let Some(max) = chat
        .get("max_completion_tokens")
        .or_else(|| chat.get("max_tokens"))
        .and_then(|v| v.as_u64())
    {
        out.insert("max_output_tokens".into(), json!(max));
    }
    for key in ["temperature", "top_p", "stream", "parallel_tool_calls"] {
        if let Some(v) = chat.get(key) {
            if !v.is_null() {
                out.insert(key.into(), v.clone());
            }
        }
    }
    if let Some(tools) = chat.get("tools").and_then(|v| v.as_array()) {
        let mut converted = Vec::new();
        for tool in tools {
            if tool.get("type").and_then(|v| v.as_str()) == Some("function") {
                let fnv = tool.get("function").cloned().unwrap_or_else(|| json!({}));
                let mut item = Map::new();
                item.insert("type".into(), json!("function"));
                item.insert("name".into(), fnv.get("name").cloned().unwrap_or(json!("")));
                if let Some(d) = fnv.get("description") {
                    item.insert("description".into(), d.clone());
                }
                if let Some(p) = fnv.get("parameters") {
                    item.insert("parameters".into(), p.clone());
                }
                converted.push(Value::Object(item));
            }
        }
        if !converted.is_empty() {
            out.insert("tools".into(), Value::Array(converted));
        }
    }
    if let Some(tc) = chat.get("tool_choice") {
        match tc {
            Value::String(s) => {
                out.insert("tool_choice".into(), json!(s));
            }
            Value::Object(o) => {
                if let Some(name) = o
                    .get("function")
                    .and_then(|f| f.get("name"))
                    .and_then(|n| n.as_str())
                {
                    out.insert("tool_choice".into(), json!({"type": "function", "name": name}));
                }
            }
            _ => {}
        }
    }
    if let Some(effort) = chat_reasoning_effort_field(chat) {
        out.insert("reasoning".into(), json!({"effort": effort}));
    }
    Ok(Value::Object(out))
}

/// 从 Chat 入站请求里提取客户端思考档位，兼容各家字段写法：
/// `reasoning_effort`、`reasoning.effort`、`reasoning.enabled=false`、`thinking.type`、`enable_thinking`。
/// 无法识别为已知档位时原样返回，交由供应商钳制/默认档位兜底。
fn chat_reasoning_effort_field(chat: &Value) -> Option<String> {
    let non_empty = |s: Option<&str>| s.map(str::trim).filter(|v| !v.is_empty()).map(str::to_string);
    if let Some(v) = non_empty(chat.get("reasoning_effort").and_then(|v| v.as_str())) {
        return Some(v);
    }
    if let Some(v) = non_empty(
        chat.pointer("/reasoning/effort")
            .and_then(|v| v.as_str()),
    ) {
        return Some(v);
    }
    if let Some(enabled) = chat.pointer("/reasoning/enabled").and_then(|v| v.as_bool()) {
        return Some(if enabled { "enabled".into() } else { "disabled".into() });
    }
    if let Some(kind) = non_empty(chat.pointer("/thinking/type").and_then(|v| v.as_str())) {
        return match kind.as_str() {
            "enabled" | "adaptive" => Some("enabled".into()),
            "disabled" => Some("disabled".into()),
            _ => None,
        };
    }
    if let Some(enabled) = chat.get("enable_thinking").and_then(|v| v.as_bool()) {
        return Some(if enabled { "enabled".into() } else { "disabled".into() });
    }
    None
}

fn responses_usage_to_chat(usage: &Value) -> Value {
    let t = TokenUsage::from_responses_usage(usage);
    let mut out = Map::new();
    out.insert("prompt_tokens".into(), json!(t.input_tokens));
    out.insert("completion_tokens".into(), json!(t.output_tokens));
    out.insert("total_tokens".into(), json!(t.total_tokens()));
    out.insert(
        "prompt_tokens_details".into(),
        json!({"cached_tokens": t.cache_read_tokens}),
    );
    out.insert(
        "completion_tokens_details".into(),
        json!({"reasoning_tokens": t.reasoning_tokens}),
    );
    Value::Object(out)
}

/// 内部 Responses 非流式响应 -> Chat Completions 响应。
pub fn responses_to_chat_response(resp: &Value, alias: &str) -> Value {
    let mut text = String::new();
    let mut reasoning = String::new();
    let mut tool_calls: Vec<Value> = Vec::new();
    if let Some(items) = resp.get("output").and_then(|v| v.as_array()) {
        for item in items {
            match item.get("type").and_then(|v| v.as_str()).unwrap_or("") {
                "message" => {
                    if let Some(content) = item.get("content").and_then(|v| v.as_array()) {
                        for part in content {
                            if let Some(t) = part.get("text").and_then(|v| v.as_str()) {
                                text.push_str(t);
                            }
                        }
                    }
                }
                "reasoning" => {
                    if let Some(summary) = item.get("summary").and_then(|v| v.as_array()) {
                        for part in summary {
                            if let Some(t) = part.get("text").and_then(|v| v.as_str()) {
                                reasoning.push_str(t);
                            }
                        }
                    }
                }
                "function_call" => {
                    tool_calls.push(json!({
                        "id": item.get("call_id").and_then(|v| v.as_str()).unwrap_or(""),
                        "type": "function",
                        "function": {
                            "name": item.get("name").and_then(|v| v.as_str()).unwrap_or(""),
                            "arguments": item.get("arguments").and_then(|v| v.as_str()).unwrap_or("{}"),
                        }
                    }));
                }
                _ => {}
            }
        }
    }
    let finish_reason = if !tool_calls.is_empty() {
        "tool_calls"
    } else if resp.get("status").and_then(|v| v.as_str()) == Some("incomplete")
        && resp
            .get("incomplete_details")
            .and_then(|d| d.get("reason"))
            .and_then(|v| v.as_str())
            == Some("max_output_tokens")
    {
        "length"
    } else {
        "stop"
    };
    let mut message = Map::new();
    message.insert("role".into(), json!("assistant"));
    message.insert("content".into(), json!(text));
    if !reasoning.is_empty() {
        message.insert("reasoning_content".into(), json!(reasoning));
    }
    if !tool_calls.is_empty() {
        message.insert("tool_calls".into(), Value::Array(tool_calls));
    }
    let id = resp
        .get("id")
        .and_then(|v| v.as_str())
        .map(|rid| {
            if let Some(rest) = rid.strip_prefix("resp_") {
                format!("chatcmpl-{rest}")
            } else {
                rid.to_string()
            }
        })
        .unwrap_or_else(|| format!("chatcmpl-{}", Uuid::new_v4().simple()));
    let created = resp
        .get("created_at")
        .and_then(|v| v.as_i64())
        .unwrap_or_else(|| chrono::Utc::now().timestamp());
    let usage = resp
        .get("usage")
        .filter(|u| !u.is_null())
        .map(responses_usage_to_chat)
        .unwrap_or_else(|| json!({"prompt_tokens": 0, "completion_tokens": 0, "total_tokens": 0}));
    json!({
        "id": id,
        "object": "chat.completion",
        "created": created,
        "model": alias,
        "choices": [{
            "index": 0,
            "message": Value::Object(message),
            "finish_reason": finish_reason,
        }],
        "usage": usage,
    })
}

/// Responses SSE 流 -> Chat Completions `chat.completion.chunk` 流。
pub struct ResponsesToChatStream {
    alias: String,
    buf: Vec<u8>,
    id: String,
    created: i64,
    started: bool,
    finished: bool,
    terminal_seen: bool,
    error_message: Option<String>,
    tool_indices: IndexMap<String, usize>,
    next_tool: usize,
    saw_tool: bool,
    last_usage: TokenUsage,
}

impl ResponsesToChatStream {
    pub fn new(alias: &str) -> Self {
        Self {
            alias: alias.to_string(),
            buf: Vec::new(),
            id: format!("chatcmpl-{}", Uuid::new_v4().simple()),
            created: chrono::Utc::now().timestamp(),
            started: false,
            finished: false,
            terminal_seen: false,
            error_message: None,
            tool_indices: IndexMap::new(),
            next_tool: 0,
            saw_tool: false,
            last_usage: TokenUsage::default(),
        }
    }

    fn chat_event(&mut self, delta: Value, finish_reason: Option<&str>, usage: Option<Value>) -> Vec<u8> {
        let mut obj = Map::new();
        obj.insert("id".into(), json!(self.id));
        obj.insert("object".into(), json!("chat.completion.chunk"));
        obj.insert("created".into(), json!(self.created));
        obj.insert("model".into(), json!(self.alias));
        obj.insert(
            "choices".into(),
            json!([{
                "index": 0,
                "delta": delta,
                "finish_reason": finish_reason,
            }]),
        );
        if let Some(u) = usage {
            obj.insert("usage".into(), u);
        }
        let mut out = format!("data: {}\n\n", Value::Object(obj)).into_bytes();
        if finish_reason.is_some() {
            out.extend_from_slice(b"data: [DONE]\n\n");
            self.finished = true;
        }
        out
    }

    fn start(&mut self) -> Vec<u8> {
        if self.started {
            return Vec::new();
        }
        self.started = true;
        self.chat_event(json!({"role": "assistant", "content": ""}), None, None)
    }

    fn handle_event(&mut self, ev: &Value) -> Vec<u8> {
        let etype = ev.get("type").and_then(|v| v.as_str()).unwrap_or("");
        match etype {
            "response.created" => {
                if let Some(rid) = ev
                    .get("response")
                    .and_then(|r| r.get("id"))
                    .and_then(|v| v.as_str())
                {
                    if let Some(rest) = rid.strip_prefix("resp_") {
                        self.id = format!("chatcmpl-{rest}");
                    } else if !rid.is_empty() {
                        self.id = rid.to_string();
                    }
                }
                self.start()
            }
            "response.output_text.delta" => {
                let mut out = self.start();
                let delta = ev.get("delta").and_then(|v| v.as_str()).unwrap_or("");
                if !delta.is_empty() {
                    out.extend(self.chat_event(json!({"content": delta}), None, None));
                }
                out
            }
            "response.reasoning_summary_text.delta" | "response.reasoning_text.delta" => {
                let mut out = self.start();
                let delta = ev.get("delta").and_then(|v| v.as_str()).unwrap_or("");
                if !delta.is_empty() {
                    out.extend(self.chat_event(json!({"reasoning_content": delta}), None, None));
                }
                out
            }
            "response.output_item.added" => {
                let item = ev.get("item").cloned().unwrap_or_else(|| json!({}));
                if item.get("type").and_then(|v| v.as_str()) == Some("function_call") {
                    let mut out = self.start();
                    let key = item
                        .get("call_id")
                        .or_else(|| item.get("id"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    let idx = self.next_tool;
                    self.next_tool += 1;
                    self.saw_tool = true;
                    if let Some(id) = item.get("id").and_then(|v| v.as_str()) {
                        self.tool_indices.insert(id.to_string(), idx);
                    }
                    if !key.is_empty() {
                        self.tool_indices.insert(key, idx);
                    }
                    let call_id = item
                        .get("call_id")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    let name = item.get("name").and_then(|v| v.as_str()).unwrap_or("");
                    out.extend(self.chat_event(
                        json!({"tool_calls": [{
                            "index": idx,
                            "id": call_id,
                            "type": "function",
                            "function": {"name": name, "arguments": ""},
                        }]}),
                        None,
                        None,
                    ));
                    out
                } else {
                    Vec::new()
                }
            }
            "response.function_call_arguments.delta" => {
                let out = Vec::new();
                let item_id = ev.get("item_id").and_then(|v| v.as_str()).unwrap_or("");
                let delta = ev.get("delta").and_then(|v| v.as_str()).unwrap_or("");
                if delta.is_empty() {
                    return out;
                }
                let idx = self
                    .tool_indices
                    .get(item_id)
                    .copied()
                    .or_else(|| self.tool_indices.values().next().copied())
                    .unwrap_or(0);
                self.chat_event(
                    json!({"tool_calls": [{"index": idx, "function": {"arguments": delta}}]}),
                    None,
                    None,
                )
            }
            "response.completed" | "response.incomplete" => {
                self.terminal_seen = true;
                let resp = ev.get("response").cloned().unwrap_or_else(|| json!({}));
                if let Some(usage) = resp.get("usage").filter(|u| !u.is_null()) {
                    self.last_usage = TokenUsage::from_responses_usage(usage);
                }
                let finish = if self.saw_tool {
                    "tool_calls"
                } else if etype == "response.incomplete"
                    && resp
                        .get("incomplete_details")
                        .and_then(|d| d.get("reason"))
                        .and_then(|v| v.as_str())
                        == Some("max_output_tokens")
                {
                    "length"
                } else {
                    "stop"
                };
                let usage = if self.last_usage.total_tokens() > 0 {
                    Some(json!({
                        "prompt_tokens": self.last_usage.input_tokens,
                        "completion_tokens": self.last_usage.output_tokens,
                        "total_tokens": self.last_usage.total_tokens(),
                        "prompt_tokens_details": {"cached_tokens": self.last_usage.cache_read_tokens},
                        "completion_tokens_details": {"reasoning_tokens": self.last_usage.reasoning_tokens},
                    }))
                } else {
                    None
                };
                let mut out = Vec::new();
                if !self.finished {
                    out.extend(self.chat_event(json!({}), Some(finish), usage));
                }
                out
            }
            "response.failed" | "error" => {
                self.terminal_seen = true;
                let msg = ev
                    .get("response")
                    .and_then(|r| r.get("error"))
                    .and_then(|e| e.get("message"))
                    .and_then(|v| v.as_str())
                    .or_else(|| ev.get("message").and_then(|v| v.as_str()))
                    .unwrap_or("upstream stream error");
                self.error_message = Some(msg.to_string());
                let mut out = Vec::new();
                if !self.finished {
                    out.extend(format!("data: {}\n\n", json!({"error": {"message": msg, "type": "api_error"}})).into_bytes());
                    out.extend_from_slice(b"data: [DONE]\n\n");
                    self.finished = true;
                }
                out
            }
            _ => Vec::new(),
        }
    }

    pub fn feed(&mut self, raw: &[u8]) -> Vec<u8> {
        if raw.is_empty() {
            return Vec::new();
        }
        for b in raw {
            if *b == b'\r' {
                continue;
            }
            self.buf.push(*b);
        }
        let mut out = Vec::new();
        loop {
            let Some(pos) = self.buf.windows(2).position(|w| w == b"\n\n") else {
                break;
            };
            let block: Vec<u8> = self.buf.drain(..pos + 2).collect();
            let block = &block[..block.len() - 2];
            let text = String::from_utf8_lossy(block);
            let data: String = text
                .lines()
                .filter_map(|line| line.strip_prefix("data:"))
                .map(|s| s.trim().to_string())
                .collect::<Vec<_>>()
                .join("\n");
            if data.is_empty() || data == "[DONE]" {
                continue;
            }
            let Ok(ev) = serde_json::from_str::<Value>(&data) else {
                continue;
            };
            if ev.is_object() {
                out.extend(self.handle_event(&ev));
            }
        }
        out
    }

    pub fn finish(&mut self) -> Vec<u8> {
        if self.finished {
            return Vec::new();
        }
        let finish = if self.saw_tool { "tool_calls" } else { "stop" };
        self.chat_event(json!({}), Some(finish), None)
    }

    pub fn usage_summary(&self) -> TokenUsage {
        self.last_usage.clone()
    }

    pub fn has_terminal_event(&self) -> bool {
        self.terminal_seen
    }

    pub fn error_message(&self) -> Option<&str> {
        self.error_message.as_deref()
    }
}

#[cfg(test)]
mod stream_tests {
    use super::*;

    fn feed_sse(tap: &mut UsageTap, sse: &str, chunk: usize) {
        for part in sse.as_bytes().chunks(chunk.max(1)) {
            tap.feed(part);
        }
    }

    #[test]
    fn usage_tap_parses_usage_from_oversized_completed_line() {
        let big = "x".repeat(320_000);
        let delta = json!({"type":"response.reasoning_summary_text.delta","delta":"hello"});
        let completed = json!({
            "type": "response.completed",
            "response": {
                "instructions": big,
                "usage": {
                    "input_tokens": 1000,
                    "input_tokens_details": {"cached_tokens": 300},
                    "output_tokens": 20,
                    "output_tokens_details": {"reasoning_tokens": 10},
                    "total_tokens": 1020
                }
            }
        });
        let sse = format!("data: {delta}\n\ndata: {completed}\n\n");
        let mut tap = UsageTap::default();
        feed_sse(&mut tap, &sse, 4096);
        let u = tap.usage().expect("usage parsed");
        assert_eq!(u.input_tokens, 1000);
        assert_eq!(u.output_tokens, 20);
        assert_eq!(u.cache_read_tokens, 300);
        assert_eq!(u.reasoning_tokens, 10);
        assert!(!u.estimated);
    }

    #[test]
    fn usage_tap_fallback_uses_text_deltas_not_raw_sse_bytes() {
        let mut tap = UsageTap::default();
        let sse = "data: {\"type\":\"response.output_text.delta\",\"delta\":\"hello world\"}\n\n";
        feed_sse(&mut tap, sse, 17);
        let u = tap.fallback_usage(4000, 500_000);
        assert!(u.estimated);
        assert_eq!(u.input_tokens, 1000);
        assert_eq!(u.output_tokens, 3);
    }

    fn parse_sse_events(bytes: &[u8]) -> Vec<Value> {
        String::from_utf8_lossy(bytes)
            .lines()
            .filter_map(|line| line.strip_prefix("data:"))
            .filter_map(|data| serde_json::from_str::<Value>(data.trim()).ok())
            .collect()
    }

    #[test]
    fn sequential_reasoning_stream_rewrites_deltas_and_drops_duplicate_done() {
        let mut bridge = SequentialReasoningStream::default();
        let input = concat!(
            "event: response.reasoning_summary_text.delta\n",
            "data: {\"type\":\"response.reasoning_summary_text.delta\",\"item_id\":\"rs_1\",\"summary_index\":0,\"delta\":\"Hel\"}\n\n",
            "event: response.reasoning_summary_text.delta\n",
            "data: {\"type\":\"response.reasoning_summary_text.delta\",\"item_id\":\"rs_1\",\"summary_index\":0,\"delta\":\"lo\"}\n\n",
            "event: response.reasoning_summary_text.done\n",
            "data: {\"type\":\"response.reasoning_summary_text.done\",\"item_id\":\"rs_1\",\"summary_index\":0,\"text\":\"Hello\"}\n\n",
            "event: response.output_text.delta\n",
            "data: {\"type\":\"response.output_text.delta\",\"delta\":\"ok\"}\n\n"
        );
        let out = bridge.feed(input.as_bytes());
        let events = parse_sse_events(&out);
        let done: Vec<_> = events
            .iter()
            .filter(|e| e["type"] == "response.reasoning_summary_text.done")
            .collect();
        assert_eq!(done.len(), 2, "{}", String::from_utf8_lossy(&out));
        assert_eq!(done[0]["text"], "Hel");
        assert_eq!(done[0]["item_id"], "rs_1");
        assert_eq!(done[1]["text"], "lo");
        assert!(events.iter().any(|e| e["type"] == "response.output_text.delta"));
    }

    #[test]
    fn sequential_reasoning_stream_passes_through_done_without_deltas() {
        let mut bridge = SequentialReasoningStream::default();
        let input = "event: response.reasoning_summary_text.done\ndata: {\"type\":\"response.reasoning_summary_text.done\",\"item_id\":\"rs_1\",\"summary_index\":0,\"text\":\"full\"}\n\n";
        let out = bridge.feed(input.as_bytes());
        let events = parse_sse_events(&out);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0]["type"], "response.reasoning_summary_text.done");
        assert_eq!(events[0]["text"], "full");
    }

    #[test]
    fn prepare_pool_payload_handles_trigger_and_replay_compaction_item() {
        let mut payload = json!({
            "model": "m",
            "instructions": "sys",
            "tools": [{"type": "function", "name": "shell"}],
            "tool_choice": "auto",
            "text": {"format": {"type": "json_schema", "name": "x", "schema": {}}},
            "input": [
                {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "hi"}]},
                {"type": "compaction", "encrypted_content": format!("{COMPACTION_MARKER}old summary")},
                {"type": "compaction_trigger"}
            ],
            "stream": true
        });
        assert!(prepare_responses_input_for_pool(&mut payload));
        assert!(payload.get("tools").is_none());
        assert!(payload.get("tool_choice").is_none());
        assert!(payload.get("text").is_none());
        let items = payload["input"].as_array().unwrap();
        assert!(items.iter().all(|it| it["type"] != "compaction_trigger"));
        assert!(items.iter().all(|it| it["type"] != "compaction"));
        assert!(items.iter().any(|it| it.to_string().contains("old summary")));
        assert!(items
            .last()
            .unwrap()
            .to_string()
            .contains("CONTEXT CHECKPOINT COMPACTION"));

        let mut replay = json!({
            "input": [
                {"type": "compaction", "encrypted_content": format!("{COMPACTION_MARKER}summary x")}
            ]
        });
        assert!(!prepare_responses_input_for_pool(&mut replay));
        assert!(replay["input"][0].to_string().contains("summary x"));
        assert!(replay["input"][0].to_string().contains("use the information in this summary"));
    }

    #[test]
    fn compaction_stream_rewriter_emits_single_compaction_item() {
        let upstream = concat!(
            "event: response.created\ndata: {\"type\":\"response.created\",\"response\":{\"id\":\"resp_1\"}}\n\n",
            "event: response.output_item.added\ndata: {\"type\":\"response.output_item.added\",\"item\":{\"type\":\"message\"}}\n\n",
            "event: response.output_text.delta\ndata: {\"type\":\"response.output_text.delta\",\"delta\":\"hello \"}\n\n",
            "event: response.output_text.delta\ndata: {\"type\":\"response.output_text.delta\",\"delta\":\"world\"}\n\n",
            "event: response.output_item.done\ndata: {\"type\":\"response.output_item.done\",\"item\":{\"type\":\"message\",\"content\":[{\"type\":\"output_text\",\"text\":\"hello world\"}]}}\n\n",
            "event: response.completed\ndata: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_1\",\"status\":\"completed\",\"output\":[{\"type\":\"message\",\"content\":[{\"type\":\"output_text\",\"text\":\"hello world\"}]}],\"usage\":{\"input_tokens\":12,\"output_tokens\":3,\"total_tokens\":15}}}\n\n"
        );
        let mut rw = CompactionStreamRewriter::default();
        let mut out = Vec::new();
        for chunk in upstream.as_bytes().chunks(11) {
            out.extend(rw.feed(chunk));
        }
        out.extend(rw.finish());
        let events = parse_sse_events(&out);
        let done: Vec<_> = events
            .iter()
            .filter(|e| e["type"] == "response.output_item.done")
            .collect();
        assert_eq!(done.len(), 1, "{}", String::from_utf8_lossy(&out));
        assert_eq!(done[0]["item"]["type"], "compaction");
        let encrypted = done[0]["item"]["encrypted_content"].as_str().unwrap();
        assert_eq!(encrypted, format!("{COMPACTION_MARKER}hello world"));
        let completed = events
            .iter()
            .find(|e| e["type"] == "response.completed")
            .unwrap();
        assert_eq!(completed["response"]["output"].as_array().unwrap().len(), 1);
        assert_eq!(completed["response"]["output"][0]["type"], "compaction");
        assert_eq!(completed["response"]["usage"]["input_tokens"], 12);
    }

    #[test]
    fn rewrap_compaction_response_replaces_message_output() {
        let mut resp = json!({
            "id": "resp_1",
            "status": "completed",
            "output": [{"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": " sum "}]}],
            "usage": {"input_tokens": 1, "output_tokens": 2, "total_tokens": 3}
        });
        assert!(rewrap_compaction_response(&mut resp));
        assert_eq!(resp["output"].as_array().unwrap().len(), 1);
        assert_eq!(resp["output"][0]["type"], "compaction");
        assert_eq!(
            resp["output"][0]["encrypted_content"].as_str().unwrap(),
            format!("{COMPACTION_MARKER}sum")
        );
        assert_eq!(resp["usage"]["input_tokens"], 1);
    }

    #[test]
    fn pool_replay_marks_foreign_compaction_blob_instead_of_leaking_ciphertext() {
        let mut payload = json!({
            "input": [
                {"type": "compaction", "id": "cmp_official", "encrypted_content": "gAAAA-openai-opaque"},
                {"type": "context_compaction"}
            ]
        });
        assert!(!prepare_responses_input_for_pool(&mut payload));
        let items = payload["input"].as_array().unwrap();
        assert_eq!(items.len(), 1, "{payload}");
        assert!(items[0].to_string().contains(OPAQUE_COMPACTION_NOTE), "{payload}");
        assert!(!items[0].to_string().contains("gAAAA-openai-opaque"), "{payload}");
    }

    #[test]
    fn official_scrub_rewrites_only_tierbend_compaction_items() {
        let mut payload = json!({
            "input": [
                {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "hi"}]},
                {"type": "compaction", "id": "cmp_subagent", "encrypted_content": format!("{COMPACTION_MARKER}pool summary")},
                {"type": "reasoning", "id": "rs_off", "summary": [], "encrypted_content": "gAAAA-official"},
                {"type": "compaction", "id": "cmp_official", "encrypted_content": "gAAAA-official-cmp"},
                {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "next"}]}
            ]
        });
        let before: Vec<Value> = payload["input"].as_array().unwrap().clone();
        assert!(scrub_tierbend_compaction_for_official(&mut payload));
        let items = payload["input"].as_array().unwrap();
        assert_eq!(items.len(), 5, "{payload}");
        assert_eq!(items[0], before[0]);
        assert_eq!(items[1]["type"], "message");
        assert!(items[1].to_string().contains("pool summary"), "{payload}");
        assert!(items[1].to_string().contains(COMPACTION_SUMMARY_PREFIX), "{payload}");
        assert_eq!(items[2], before[2]);
        assert_eq!(items[3], before[3]);
        assert_eq!(items[4], before[4]);

        // 纯官方线程不产生任何改写。
        let mut official = json!({"input": [before[0], before[2], before[3]]});
        let unchanged = official.clone();
        assert!(!scrub_tierbend_compaction_for_official(&mut official));
        assert_eq!(official, unchanged);
    }
}

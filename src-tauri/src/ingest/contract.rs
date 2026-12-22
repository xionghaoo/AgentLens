use chrono::{SecondsFormat, TimeZone, Utc};
use serde_json::Value;
use std::sync::OnceLock;

pub const TOKENIZER_FALLBACK_ID: &str = "utf8_char_approx_v1";
pub const MAX_SAFE_NONNEG_INT: u64 = 9_007_199_254_740_991;
pub const MAX_LINE_BYTES: usize = 16 * 1024 * 1024;
pub const READ_CHUNK_BYTES: usize = 64 * 1024;
pub const MAX_BATCH_RECORDS: usize = 500;
pub const DEFAULT_SCAN_DAYS: i64 = 30;
pub const ANCHOR_WINDOW_BYTES: usize = 512;

pub fn now_utc() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)
}

pub fn mtime_to_utc(mtime: std::time::SystemTime) -> String {
    let datetime: chrono::DateTime<Utc> = mtime.into();
    datetime.to_rfc3339_opts(SecondsFormat::Millis, true)
}

#[derive(Debug, Clone)]
pub struct SourceFileInput {
    pub source_id: String,
    pub file_id: String,
    pub file_alias: String,
    pub relative_path: String,
    pub generation: i64,
    pub offset: i64,
    pub byte_length: i64,
    pub observed_utc: String,
    pub mtime_utc: Option<String>,
}

#[derive(Debug, Clone)]
pub struct UsageDraft {
    pub fact_key: String,
    pub scope: String,
    pub mode: String,
    pub semantics: String,
    pub counted: bool,
    pub model: Option<String>,
    pub response_id: Option<String>,
    pub input_raw: Option<i64>,
    pub cache_read_raw: Option<i64>,
    pub cache_write_raw: Option<i64>,
    pub uncached_derived: Option<i64>,
    pub output_raw: Option<i64>,
    pub reasoning_raw: Option<i64>,
    pub total_input_value: Option<i64>,
    pub context_window_capacity: Option<i64>,
    pub quality_map: serde_json::Map<String, Value>,
    pub formula_note: String,
    pub is_snapshot: bool,
    pub cumulative_input: Option<i64>,
    pub cumulative_cache_read: Option<i64>,
    pub cumulative_output: Option<i64>,
    pub cumulative_reasoning: Option<i64>,
}

#[derive(Debug, Clone)]
pub struct ToolCallDraft {
    pub phase: String,
    pub call_id: Option<String>,
    pub tool: String,
    pub server: Option<String>,
    pub is_mcp: bool,
    pub status: String,
    pub result_length: Option<i64>,
    pub arg_fingerprint_input: Option<String>,
    pub result_fingerprint_input: Option<String>,
    pub file_key: Option<String>,
    pub range_key: Option<String>,
    pub truncated: bool,
    pub duration_ms: Option<i64>,
}

#[derive(Debug, Clone)]
pub struct ContextItemDraft {
    pub category: String,
    pub length_chars: i64,
    pub length_bytes: i64,
    pub token_estimate: Option<i64>,
    pub tokenizer_id: String,
    pub content_hash_input: String,
    pub item_name: Option<String>,
    pub evidence_kind: Option<String>,
    pub truncated: bool,
}

#[derive(Debug, Clone)]
pub struct ParseIssueDraft {
    pub code: String,
    pub message: String,
}

#[derive(Debug, Clone)]
pub struct ParsedEventDraft {
    pub ordinal: i64,
    pub session_external_id: String,
    pub parent_session_external_id: Option<String>,
    pub project_key: Option<String>,
    pub turn_external_id: Option<String>,
    pub starts_new_turn: bool,
    pub ends_turn: bool,
    pub turn_status: Option<String>,
    pub turn_basis: Option<String>,
    pub request_id: Option<String>,
    pub kind: String,
    pub role: Option<String>,
    pub model: Option<String>,
    pub status: Option<String>,
    pub step_index: Option<i64>,
    pub occurred_at_utc: Option<String>,
    pub time_basis: String,
    pub quality: String,
    pub link_level: String,
    pub summary: String,
    pub truncated: bool,
    pub has_compaction: bool,
    pub has_cancellation: bool,
    pub meta: Option<Value>,
    pub usage: Option<UsageDraft>,
    pub tool_call: Option<ToolCallDraft>,
    pub context_items: Vec<ContextItemDraft>,
}

impl ParsedEventDraft {
    pub fn base(
        ordinal: i64,
        session_external_id: String,
        kind: &str,
        occurred_at_utc: Option<String>,
        time_basis: &str,
        summary: String,
    ) -> Self {
        Self {
            ordinal,
            session_external_id,
            parent_session_external_id: None,
            project_key: None,
            turn_external_id: None,
            starts_new_turn: false,
            ends_turn: false,
            turn_status: None,
            turn_basis: None,
            request_id: None,
            kind: kind.to_string(),
            role: None,
            model: None,
            status: None,
            step_index: None,
            occurred_at_utc,
            time_basis: time_basis.to_string(),
            quality: "reported".to_string(),
            link_level: "exact".to_string(),
            summary,
            truncated: false,
            has_compaction: false,
            has_cancellation: false,
            meta: None,
            usage: None,
            tool_call: None,
            context_items: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct ParseRecordResult {
    pub events: Vec<ParsedEventDraft>,
    pub issues: Vec<ParseIssueDraft>,
}

pub trait AgentAdapter {
    fn agent(&self) -> &'static str;
    fn version(&self) -> &'static str;
    fn default_capabilities_json(&self) -> String;
    fn matches_file(&self, relative_path: &str) -> bool;
    fn parse_record(&self, raw_obj: &Value, ctx: &SourceFileInput) -> ParseRecordResult;
}

#[derive(Debug, Clone, Copy)]
pub struct SafeIntResult {
    pub value: Option<i64>,
    pub overflow: bool,
    pub invalid_type: bool,
}

pub fn parse_non_neg_int(raw: Option<&Value>) -> SafeIntResult {
    let Some(raw) = raw else {
        return SafeIntResult {
            value: None,
            overflow: false,
            invalid_type: false,
        };
    };
    if raw.is_null() {
        return SafeIntResult {
            value: None,
            overflow: false,
            invalid_type: false,
        };
    }
    if let Some(n) = raw.as_i64() {
        if n < 0 || (n as u64) > MAX_SAFE_NONNEG_INT {
            return SafeIntResult {
                value: None,
                overflow: true,
                invalid_type: false,
            };
        }
        return SafeIntResult {
            value: Some(n),
            overflow: false,
            invalid_type: false,
        };
    }
    if let Some(n) = raw.as_u64() {
        if n > MAX_SAFE_NONNEG_INT {
            return SafeIntResult {
                value: None,
                overflow: true,
                invalid_type: false,
            };
        }
        return SafeIntResult {
            value: Some(n as i64),
            overflow: false,
            invalid_type: false,
        };
    }
    if let Some(n) = raw.as_f64() {
        if !n.is_finite() || n.fract() != 0.0 {
            return SafeIntResult {
                value: None,
                overflow: false,
                invalid_type: true,
            };
        }
        if n < 0.0 || n > MAX_SAFE_NONNEG_INT as f64 {
            return SafeIntResult {
                value: None,
                overflow: true,
                invalid_type: false,
            };
        }
        return SafeIntResult {
            value: Some(n as i64),
            overflow: false,
            invalid_type: false,
        };
    }
    if let Some(s) = raw.as_str() {
        let trimmed = s.trim();
        if trimmed.is_empty() || !trimmed.chars().all(|c| c.is_ascii_digit()) {
            return SafeIntResult {
                value: None,
                overflow: false,
                invalid_type: true,
            };
        }
        match trimmed.parse::<u64>() {
            Ok(n) if n <= MAX_SAFE_NONNEG_INT => SafeIntResult {
                value: Some(n as i64),
                overflow: false,
                invalid_type: false,
            },
            _ => SafeIntResult {
                value: None,
                overflow: true,
                invalid_type: false,
            },
        }
    } else {
        SafeIntResult {
            value: None,
            overflow: false,
            invalid_type: true,
        }
    }
}

pub fn parse_timestamp_utc(raw: Option<&Value>) -> Option<String> {
    let raw = raw?;
    if raw.is_null() {
        return None;
    }
    if let Some(s) = raw.as_str() {
        let trimmed = s.trim();
        if trimmed.is_empty() {
            return None;
        }
        if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(trimmed) {
            return Some(dt.with_timezone(&Utc).to_rfc3339_opts(SecondsFormat::Millis, true));
        }
        if let Ok(dt) = chrono::NaiveDateTime::parse_from_str(trimmed, "%Y-%m-%dT%H:%M:%S%.f") {
            return Some(Utc.from_utc_datetime(&dt).to_rfc3339_opts(SecondsFormat::Millis, true));
        }
        if let Ok(dt) = chrono::NaiveDateTime::parse_from_str(trimmed, "%Y-%m-%d %H:%M:%S%.f") {
            return Some(Utc.from_utc_datetime(&dt).to_rfc3339_opts(SecondsFormat::Millis, true));
        }
        if let Ok(date) = chrono::NaiveDate::parse_from_str(trimmed, "%Y-%m-%d") {
            let dt = date.and_hms_opt(0, 0, 0)?;
            return Some(Utc.from_utc_datetime(&dt).to_rfc3339_opts(SecondsFormat::Millis, true));
        }
        return None;
    }
    if let Some(n) = raw.as_f64() {
        if !n.is_finite() {
            return None;
        }
        let ms = if n > 1e12 {
            n
        } else if n > 1e9 {
            n * 1000.0
        } else {
            return None;
        };
        let secs = (ms / 1000.0).trunc() as i64;
        let nsecs = ((ms % 1000.0) * 1_000_000.0).round() as u32;
        return Utc
            .timestamp_opt(secs, nsecs)
            .single()
            .map(|dt| dt.to_rfc3339_opts(SecondsFormat::Millis, true));
    }
    if let Some(n) = raw.as_i64() {
        return parse_timestamp_utc(Some(&Value::from(n as f64)));
    }
    None
}

pub fn js_string_len(text: &str) -> usize {
    text.encode_utf16().count()
}

pub fn estimate_tokens_approx(text: &str) -> (i64, i64, i64) {
    let chars = js_string_len(text) as i64;
    let bytes = text.len() as i64;
    let tokens = if chars == 0 {
        0
    } else {
        std::cmp::max(1, ((bytes as f64) / 3.6).ceil() as i64)
    };
    (chars, bytes, tokens)
}

pub fn as_obj(val: Option<&Value>) -> Option<&serde_json::Map<String, Value>> {
    val.and_then(|v| v.as_object())
}

pub fn str_or_null(val: Option<&Value>) -> Option<String> {
    val.and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn read_non_empty_string_field(obj: &serde_json::Map<String, Value>, keys: &[&str]) -> Option<String> {
    for key in keys {
        if let Some(value) = str_or_null(obj.get(*key)) {
            return Some(value);
        }
    }
    None
}

fn cached_regex(cell: &'static OnceLock<Option<regex::Regex>>, pattern: &'static str) -> Option<&'static regex::Regex> {
    cell.get_or_init(|| regex::Regex::new(pattern).ok()).as_ref()
}

fn mcp_double_underscore_re() -> Option<&'static regex::Regex> {
    static RE: OnceLock<Option<regex::Regex>> = OnceLock::new();
    cached_regex(&RE, r"(?i)^mcp__([^_]+(?:_[^_]+)*)__(.+)$")
}

fn mcp_colon_re() -> Option<&'static regex::Regex> {
    static RE: OnceLock<Option<regex::Regex>> = OnceLock::new();
    cached_regex(&RE, r"(?i)^mcp:([^:]+):(.+)$")
}

fn mcp_slash_re() -> Option<&'static regex::Regex> {
    static RE: OnceLock<Option<regex::Regex>> = OnceLock::new();
    cached_regex(&RE, r"^([a-zA-Z0-9._-]+)/([a-zA-Z0-9._-]+)$")
}

pub fn parse_mcp_tool_name(tool_name: &str) -> (String, Option<String>, bool) {
    if tool_name.is_empty() {
        return ("unknown_tool".to_string(), None, false);
    }
    if let Some(re) = mcp_double_underscore_re() {
        if let Some(caps) = re.captures(tool_name) {
            return (
                caps.get(2).map(|m| m.as_str().to_string()).unwrap_or_default(),
                caps.get(1).map(|m| m.as_str().to_string()),
                true,
            );
        }
    }
    if let Some(re) = mcp_colon_re() {
        if let Some(caps) = re.captures(tool_name) {
            return (
                caps.get(2).map(|m| m.as_str().to_string()).unwrap_or_default(),
                caps.get(1).map(|m| m.as_str().to_string()),
                true,
            );
        }
    }
    if let Some(re) = mcp_slash_re() {
        if let Some(caps) = re.captures(tool_name) {
            let server = caps.get(1).map(|m| m.as_str()).unwrap_or("");
            if !server.starts_with('.') {
                return (
                    caps.get(2).map(|m| m.as_str().to_string()).unwrap_or_default(),
                    Some(server.to_string()),
                    true,
                );
            }
        }
    }
    (tool_name.to_string(), None, false)
}

pub fn resolve_nested_mcp_tool_call(raw_tool_name: &str, raw_input: Option<&Value>) -> (String, Option<String>, bool) {
    let normalized: String = raw_tool_name
        .trim()
        .to_lowercase()
        .chars()
        .filter(|c| *c != '-' && *c != '_' && !c.is_whitespace())
        .collect();
    if normalized != "callmcptool" {
        return parse_mcp_tool_name(raw_tool_name);
    }
    let mut input_obj: Option<serde_json::Map<String, Value>> = None;
    if let Some(Value::Object(map)) = raw_input {
        input_obj = Some(map.clone());
    } else if let Some(Value::String(s)) = raw_input {
        let trimmed = s.trim();
        if trimmed.starts_with('{') && trimmed.ends_with('}') {
            if let Ok(Value::Object(map)) = serde_json::from_str::<Value>(trimmed) {
                input_obj = Some(map);
            }
        }
    }
    let Some(input_obj) = input_obj else {
        let tool = if raw_tool_name.is_empty() {
            "unknown_tool".to_string()
        } else {
            raw_tool_name.to_string()
        };
        return (tool, None, true);
    };
    let server = read_non_empty_string_field(
        &input_obj,
        &[
            "server",
            "ServerName",
            "serverName",
            "server_name",
            "mcp_server",
            "mcpServer",
        ],
    );
    let nested_tool = read_non_empty_string_field(
        &input_obj,
        &["toolName", "ToolName", "tool_name", "tool", "Tool", "name"],
    );
    if let Some(nested_tool) = nested_tool {
        if let Some(server) = server {
            return (nested_tool, Some(server), true);
        }
        let parsed = parse_mcp_tool_name(&nested_tool);
        return (parsed.0, parsed.1, true);
    }
    let tool = if raw_tool_name.is_empty() {
        "unknown_tool".to_string()
    } else {
        raw_tool_name.to_string()
    };
    (tool, server, true)
}

pub fn extract_text_from_unknown(value: Option<&Value>) -> String {
    let Some(value) = value else {
        return String::new();
    };
    match value {
        Value::String(s) => s.clone(),
        Value::Array(items) => {
            let mut parts: Vec<String> = Vec::new();
            for item in items {
                if let Some(s) = item.as_str() {
                    parts.push(s.to_string());
                    continue;
                }
                let Some(obj) = item.as_object() else {
                    continue;
                };
                let type_name = obj.get("type").and_then(|v| v.as_str()).unwrap_or("");
                if matches!(
                    type_name,
                    "thinking" | "image" | "audio" | "binary" | "tool_use" | "tool_call" | "tool_result"
                ) {
                    continue;
                }
                if let Some(s) = obj.get("text").and_then(|v| v.as_str()) {
                    parts.push(s.to_string());
                } else if let Some(s) = obj.get("content").and_then(|v| v.as_str()) {
                    parts.push(s.to_string());
                } else if let Some(s) = obj.get("input_text").and_then(|v| v.as_str()) {
                    parts.push(s.to_string());
                } else if let Some(s) = obj.get("output_text").and_then(|v| v.as_str()) {
                    parts.push(s.to_string());
                }
            }
            parts.join("\n")
        }
        Value::Object(obj) => {
            if let Some(s) = obj.get("text").and_then(|v| v.as_str()) {
                return s.to_string();
            }
            if let Some(s) = obj.get("content").and_then(|v| v.as_str()) {
                return s.to_string();
            }
            if let Some(content) = obj.get("content") {
                if content.is_array() {
                    return extract_text_from_unknown(Some(content));
                }
            }
            String::new()
        }
        _ => String::new(),
    }
}

pub fn json_stringify(value: &Value) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| "{}".to_string())
}

pub fn quality_map(pairs: &[(&str, &str)]) -> serde_json::Map<String, Value> {
    let mut map = serde_json::Map::new();
    for (k, v) in pairs {
        map.insert((*k).to_string(), Value::String((*v).to_string()));
    }
    map
}

pub fn get_adapter(agent: &str) -> Option<Box<dyn AgentAdapter>> {
    match agent {
        "codex" => Some(Box::new(super::codex::CodexAdapter)),
        "cursor" => Some(Box::new(super::cursor::CursorAdapter)),
        "antigravity" => Some(Box::new(super::antigravity::AntigravityAdapter)),
        _ => None,
    }
}

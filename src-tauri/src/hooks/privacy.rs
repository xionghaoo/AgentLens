use serde_json::{Map, Value};

const CURSOR_EVENTS: &[&str] = &[
    "sessionStart",
    "sessionEnd",
    "preToolUse",
    "postToolUse",
    "postToolUseFailure",
    "preCompact",
];

const ANTIGRAVITY_EVENTS: &[&str] = &[
    "SessionStart",
    "PreToolUse",
    "PostToolUse",
    "Stop",
    "PreInvocation",
    "PostInvocation",
];

const ALLOWED_KEYS: &[&str] = &[
    "hook_event_name",
    "hookEventName",
    "event",
    "event_name",
    "eventName",
    "conversation_id",
    "conversationId",
    "session_id",
    "sessionId",
    "generation_id",
    "generationId",
    "rootConversationId",
    "root_conversation_id",
    "tool_name",
    "toolName",
    "tool",
    "tool_call_id",
    "toolCallId",
    "call_id",
    "callId",
    "timestamp",
    "occurred_at",
    "occurredAt",
    "created_at",
    "createdAt",
    "duration_ms",
    "durationMs",
    "status",
    "model",
    "invocationNum",
    "invocation_num",
    "step_index",
    "stepIndex",
    "is_error",
    "isError",
];

pub fn cursor_events() -> &'static [&'static str] {
    CURSOR_EVENTS
}

pub fn antigravity_events() -> &'static [&'static str] {
    ANTIGRAVITY_EVENTS
}

pub fn is_supported_client(client: &str) -> bool {
    client == "cursor" || client == "antigravity"
}

pub fn is_allowed_event(client: &str, event_name: &str) -> bool {
    match client {
        "cursor" => CURSOR_EVENTS.iter().any(|item| *item == event_name),
        "antigravity" => ANTIGRAVITY_EVENTS.iter().any(|item| *item == event_name),
        _ => false,
    }
}

pub fn extract_whitelist_fields(raw: &Value) -> Map<String, Value> {
    let mut out = Map::new();
    let Some(obj) = raw.as_object() else {
        return out;
    };
    for key in ALLOWED_KEYS {
        if let Some(value) = obj.get(*key) {
            if let Some(clean) = sanitize_allowed_value(value) {
                out.insert((*key).to_string(), clean);
            }
        }
    }
    out
}

fn sanitize_allowed_value(value: &Value) -> Option<Value> {
    match value {
        Value::Null => None,
        Value::Bool(flag) => Some(Value::Bool(*flag)),
        Value::Number(number) => Some(Value::Number(number.clone())),
        Value::String(text) => {
            let trimmed = text.trim();
            if trimmed.is_empty() || trimmed.len() > 256 {
                return None;
            }
            if looks_like_secret(trimmed) {
                return None;
            }
            Some(Value::String(trimmed.to_string()))
        }
        _ => None,
    }
}

fn looks_like_secret(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.contains("bearer ")
        || lower.contains("api_key")
        || lower.contains("apikey")
        || lower.contains("authorization")
        || lower.starts_with("sk-")
}

pub fn first_string(fields: &Map<String, Value>, keys: &[&str]) -> Option<String> {
    for key in keys {
        if let Some(Value::String(text)) = fields.get(*key) {
            if !text.is_empty() {
                return Some(text.clone());
            }
        }
    }
    None
}

pub fn first_i64(fields: &Map<String, Value>, keys: &[&str]) -> Option<i64> {
    for key in keys {
        match fields.get(*key) {
            Some(Value::Number(number)) => {
                if let Some(value) = number.as_i64() {
                    return Some(value);
                }
            }
            Some(Value::String(text)) => {
                if let Ok(value) = text.parse::<i64>() {
                    return Some(value);
                }
            }
            _ => {}
        }
    }
    None
}

pub fn infer_event_name(client: &str, fields: &Map<String, Value>, fallback: &str) -> Option<String> {
    let candidate = first_string(
        fields,
        &[
            "hook_event_name",
            "hookEventName",
            "event_name",
            "eventName",
            "event",
        ],
    )
    .unwrap_or_else(|| fallback.to_string());
    if is_allowed_event(client, &candidate) {
        Some(candidate)
    } else {
        None
    }
}

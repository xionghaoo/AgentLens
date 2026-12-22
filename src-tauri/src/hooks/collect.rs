use super::paths::resolve_paths;
use super::privacy::{extract_whitelist_fields, infer_event_name, is_supported_client};
use super::queue::{enqueue_event, record_gap, MAX_STDIN_BYTES};
use chrono::{SecondsFormat, Utc};
use serde_json::{json, Value};
use std::io::Read;
use uuid::Uuid;

pub fn run_collect(args: &[String]) {
    let _ = collect_from_reader(args, &mut std::io::stdin());
}

pub fn collect_from_reader(args: &[String], reader: &mut dyn Read) -> Result<(), ()> {
    let parsed = parse_cli_args(args);
    let mut buffer = Vec::new();
    let mut limited = reader.take((MAX_STDIN_BYTES as u64) + 1);
    if limited.read_to_end(&mut buffer).is_err() {
        return Ok(());
    }
    if buffer.len() > MAX_STDIN_BYTES {
        let paths = resolve_paths();
        let _ = record_gap(&paths, "stdin_over_limit", 1, buffer.len() as u64);
        return Ok(());
    }
    collect_from_bytes(parsed.0.as_deref(), parsed.1.as_deref(), &buffer);
    Ok(())
}

pub fn collect_from_bytes(client_arg: Option<&str>, event_arg: Option<&str>, stdin_bytes: &[u8]) {
    let paths = resolve_paths();
    if stdin_bytes.len() > MAX_STDIN_BYTES {
        let _ = record_gap(&paths, "stdin_over_limit", 1, stdin_bytes.len() as u64);
        return;
    }
    let raw: Value = match serde_json::from_slice(stdin_bytes) {
        Ok(value) => value,
        Err(_) => {
            let _ = record_gap(&paths, "stdin_invalid_json", 1, stdin_bytes.len() as u64);
            return;
        }
    };
    let fields = extract_whitelist_fields(&raw);
    let client = client_arg
        .map(str::trim)
        .filter(|value| is_supported_client(value))
        .map(|value| value.to_string())
        .or_else(|| infer_client_from_fields(&fields));
    let Some(client) = client else {
        return;
    };
    let fallback_event = event_arg.unwrap_or("");
    let Some(event_name) = infer_event_name(&client, &fields, fallback_event) else {
        return;
    };
    let payload = json!({
        "schema_version": 1,
        "local_event_id": Uuid::new_v4().to_string(),
        "client": client,
        "event_name": event_name,
        "received_utc": Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true),
        "fields": fields
    });
    let _ = enqueue_event(&paths, &payload);
}

fn parse_cli_args(args: &[String]) -> (Option<String>, Option<String>) {
    let mut client = None;
    let mut event = None;
    let mut index = 0;
    while index < args.len() {
        let current = args[index].as_str();
        if current == "--client" && index + 1 < args.len() {
            client = Some(args[index + 1].clone());
            index += 2;
            continue;
        }
        if current == "--event" && index + 1 < args.len() {
            event = Some(args[index + 1].clone());
            index += 2;
            continue;
        }
        if client.is_none() && is_supported_client(current) {
            client = Some(current.to_string());
            index += 1;
            continue;
        }
        if event.is_none() && !current.starts_with('-') {
            event = Some(current.to_string());
        }
        index += 1;
    }
    (client, event)
}

fn infer_client_from_fields(fields: &serde_json::Map<String, Value>) -> Option<String> {
    if fields.contains_key("conversationId")
        || fields.contains_key("invocationNum")
        || fields.contains_key("rootConversationId")
    {
        return Some("antigravity".to_string());
    }
    if fields.contains_key("conversation_id") || fields.contains_key("generation_id") {
        return Some("cursor".to_string());
    }
    None
}

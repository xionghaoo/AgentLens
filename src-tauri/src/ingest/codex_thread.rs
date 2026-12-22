use regex::Regex;
use serde_json::Value;
use std::path::Path;
use std::sync::OnceLock;

fn str_or_null(val: Option<&Value>) -> Option<String> {
    val.and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn rollout_date_prefix_regex() -> &'static Regex {
    static DATE_RE: OnceLock<Regex> = OnceLock::new();
    DATE_RE.get_or_init(|| {
        Regex::new(r"(?i)^rollout-(?:\d{4}-\d{2}-\d{2}|\d{8})").expect("valid rollout date prefix regex")
    })
}

fn rollout_uuid_regex() -> &'static Regex {
    static UUID_RE: OnceLock<Regex> = OnceLock::new();
    UUID_RE.get_or_init(|| {
        Regex::new(
            r"(?:^|[^0-9a-fA-F])([0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12})(?:[^0-9a-fA-F]|$)",
        )
        .expect("valid rollout uuid regex")
    })
}

pub fn derive_codex_session_id_from_path(relative_path: &str) -> String {
    let path = Path::new(relative_path);
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(relative_path);
    if stem.is_empty() {
        relative_path.to_string()
    } else {
        stem.to_string()
    }
}

pub fn extract_rollout_uuid_from_path(relative_path: &str) -> Option<String> {
    let normalized = relative_path.replace('\\', "/");
    let base = Path::new(&normalized)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("");
    let date_match = rollout_date_prefix_regex().find(base)?;
    let after_date = &base[date_match.end()..];
    rollout_uuid_regex()
        .captures(after_date)
        .and_then(|captures| captures.get(1).map(|matched| matched.as_str().to_string()))
}

pub fn resolve_codex_session_external_id(
    record_type: &str,
    payload_type: Option<&str>,
    raw_obj: &serde_json::Map<String, Value>,
    payload: &serde_json::Map<String, Value>,
    relative_path: &str,
) -> String {
    let rollout_file_uuid = extract_rollout_uuid_from_path(relative_path);
    let fallback_existing = || {
        str_or_null(raw_obj.get("session_id"))
            .or_else(|| str_or_null(raw_obj.get("thread_id")))
            .or_else(|| str_or_null(payload.get("session_id")))
            .or_else(|| str_or_null(payload.get("thread_id")))
            .or_else(|| {
                if record_type == "session_meta" {
                    str_or_null(payload.get("id"))
                } else {
                    None
                }
            })
            .unwrap_or_else(|| derive_codex_session_id_from_path(relative_path))
    };
    if record_type == "session_meta" {
        return str_or_null(payload.get("id"))
            .or_else(|| str_or_null(payload.get("thread_id")))
            .or_else(|| str_or_null(raw_obj.get("thread_id")))
            .or(rollout_file_uuid)
            .unwrap_or_else(fallback_existing);
    }
    if record_type == "token_usage_record" || payload_type == Some("token_usage_record") {
        return str_or_null(payload.get("thread_id"))
            .or_else(|| str_or_null(raw_obj.get("thread_id")))
            .or(rollout_file_uuid)
            .unwrap_or_else(fallback_existing);
    }
    rollout_file_uuid
        .or_else(|| str_or_null(payload.get("thread_id")))
        .or_else(|| str_or_null(raw_obj.get("thread_id")))
        .unwrap_or_else(fallback_existing)
}

#[cfg(test)]
mod tests {
    use super::{
        extract_rollout_uuid_from_path, resolve_codex_session_external_id, rollout_date_prefix_regex,
        rollout_uuid_regex,
    };
    use serde_json::{json, Map, Value};

    fn object_from(value: Value) -> Map<String, Value> {
        value.as_object().cloned().unwrap_or_default()
    }

    #[test]
    fn cached_regexes_compile_without_lookahead() {
        let date_re = rollout_date_prefix_regex();
        let uuid_re = rollout_uuid_regex();
        assert!(date_re.is_match("rollout-2026-12-22T10-00-00-0195a1b2-c3d4-7e5f-8901-23456789abcd"));
        assert!(uuid_re.is_match("-0195a1b2-c3d4-7e5f-8901-23456789abcd"));
        assert!(std::ptr::eq(date_re, rollout_date_prefix_regex()));
        assert!(std::ptr::eq(uuid_re, rollout_uuid_regex()));
    }

    #[test]
    fn extracts_first_uuid_after_date_and_keeps_synthetic_fallback() {
        let uuid_a = "0195a1b2-c3d4-7e5f-8901-23456789abcd";
        let uuid_b = "0195f9e8-d7c6-7b5a-4321-fedcba987654";
        let extra_uuid = "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee";
        assert_eq!(
            extract_rollout_uuid_from_path(&format!("rollout-2026-12-22T10-00-00-{uuid_a}.jsonl")),
            Some(uuid_a.to_string())
        );
        assert_eq!(
            extract_rollout_uuid_from_path(&format!(
                "sessions\\2026\\12\\22\\rollout-2026-12-22T10-05-00-{uuid_b}-{extra_uuid}.jsonl"
            )),
            Some(uuid_b.to_string())
        );
        assert_eq!(
            extract_rollout_uuid_from_path(&format!("rollout-2026-12-22-{uuid_a}.jsonl")),
            Some(uuid_a.to_string())
        );
        assert_eq!(
            extract_rollout_uuid_from_path(&format!("rollout-20261222-{uuid_a}.jsonl")),
            Some(uuid_a.to_string())
        );
        assert_eq!(extract_rollout_uuid_from_path("rollout-1.jsonl"), None);
        assert_eq!(extract_rollout_uuid_from_path("rollout-spec91.jsonl"), None);
        assert_eq!(extract_rollout_uuid_from_path("rollout-at08-renamed.jsonl"), None);
    }

    #[test]
    fn resolve_prefers_payload_ids_then_rollout_uuid() {
        let thread_a = "11111111-2222-7333-8444-555555555555";
        let extra_tail = "99999999-8888-4777-8666-555555555555";
        let rollout_path = format!("rollout-2026-12-22T10-00-00-{thread_a}-{extra_tail}.jsonl");
        let raw = object_from(json!({ "thread_id": "raw-thread" }));
        let meta_payload = object_from(json!({
            "id": thread_a,
            "session_id": "global_shared_session_01"
        }));
        assert_eq!(
            resolve_codex_session_external_id(
                "session_meta",
                None,
                &raw,
                &meta_payload,
                &rollout_path
            ),
            thread_a
        );
        let usage_payload = object_from(json!({ "thread_id": thread_a }));
        assert_eq!(
            resolve_codex_session_external_id(
                "token_usage_record",
                Some("token_usage_record"),
                &raw,
                &usage_payload,
                &rollout_path
            ),
            thread_a
        );
        let empty = Map::new();
        assert_eq!(
            resolve_codex_session_external_id("event_msg", None, &empty, &empty, &rollout_path),
            thread_a
        );
        assert_eq!(
            resolve_codex_session_external_id("event_msg", None, &empty, &empty, "rollout-1.jsonl"),
            "rollout-1"
        );
    }
}

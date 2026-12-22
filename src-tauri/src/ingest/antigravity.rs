use super::contract::{
    as_obj, estimate_tokens_approx, extract_text_from_unknown, json_stringify, parse_mcp_tool_name,
    parse_non_neg_int, parse_timestamp_utc, quality_map, resolve_nested_mcp_tool_call, str_or_null,
    AgentAdapter, ContextItemDraft, ParseIssueDraft, ParseRecordResult, ParsedEventDraft, SourceFileInput,
    ToolCallDraft, UsageDraft, TOKENIZER_FALLBACK_ID,
};
use super::path_guard::sanitize_path_to_alias;
use serde_json::Value;
use std::path::Path;

pub struct AntigravityAdapter;

fn extract_folder_conversation_id(relative_path: &str) -> String {
    let normalized = relative_path.replace('\\', "/");
    let parts: Vec<&str> = normalized.split('/').filter(|p| !p.is_empty()).collect();
    if let Some(sys_idx) = parts.iter().position(|p| *p == ".system_generated") {
        if sys_idx > 0 {
            return parts[sys_idx - 1].to_string();
        }
    }
    if parts.len() >= 2 {
        return parts[0].to_string();
    }
    Path::new(&normalized)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(&normalized)
        .to_string()
}

impl AgentAdapter for AntigravityAdapter {
    fn agent(&self) -> &'static str {
        "antigravity"
    }
    fn version(&self) -> &'static str {
        "antigravity-v1.1.0"
    }
    fn default_capabilities_json(&self) -> String {
        serde_json::json!({
            "historyAndIncremental": "available",
            "turnsAndRequests": "partial",
            "usageMetrics": "partial",
            "toolsAndMcp": "available",
            "contextWindow": "unavailable",
            "skillsAndFiles": "partial",
            "notes": [
                "仅匹配主 brain/*/.system_generated/logs/transcript.jsonl，忽略 transcript_full.jsonl、数字分片及无关 jsonl",
                "保留 PLANNER_RESPONSE 源端原始字段，严禁套用 Codex 缓存减法公式或盲目相加",
                "CHECKPOINT 仅保留核对，不参与步骤加总",
                "含 truncated_fields 时自动标注截断并关闭完整度断言"
            ]
        })
        .to_string()
    }
    fn matches_file(&self, relative_path: &str) -> bool {
        let mut normalized = relative_path.replace('\\', "/").to_lowercase();
        while normalized.starts_with("./") || normalized.starts_with('/') {
            if let Some(stripped) = normalized.strip_prefix("./") {
                normalized = stripped.to_string();
            } else if let Some(stripped) = normalized.strip_prefix('/') {
                normalized = stripped.to_string();
            } else {
                break;
            }
        }
        if normalized.is_empty() {
            return false;
        }
        let base = Path::new(&normalized)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("");
        if base != "transcript.jsonl" {
            return false;
        }
        normalized == "transcript.jsonl"
            || normalized == "logs/transcript.jsonl"
            || normalized == ".system_generated/logs/transcript.jsonl"
            || normalized.ends_with("/.system_generated/logs/transcript.jsonl")
    }
    fn parse_record(&self, raw_obj: &Value, ctx: &SourceFileInput) -> ParseRecordResult {
        let mut events = Vec::new();
        let mut issues = Vec::new();
        let Some(raw_map) = raw_obj.as_object() else {
            return ParseRecordResult { events, issues };
        };
        let record_type = str_or_null(raw_map.get("type"))
            .unwrap_or_else(|| "UNKNOWN".to_string())
            .to_uppercase();
        let step_index = parse_non_neg_int(raw_map.get("step_index").or_else(|| raw_map.get("stepIndex"))).value;
        let occurred_at_utc = parse_timestamp_utc(raw_map.get("created_at"))
            .or_else(|| parse_timestamp_utc(raw_map.get("createdAt")))
            .or_else(|| parse_timestamp_utc(raw_map.get("timestamp")));
        let time_basis = if occurred_at_utc.is_some() { "source" } else { "missing" };
        let folder_conv_id = extract_folder_conversation_id(&ctx.relative_path);
        let session_external_id = str_or_null(raw_map.get("conversationId"))
            .or_else(|| str_or_null(raw_map.get("conversation_id")))
            .unwrap_or(folder_conv_id);
        let root_conv_id =
            str_or_null(raw_map.get("rootConversationId")).or_else(|| str_or_null(raw_map.get("root_conversation_id")));
        let parent_session_external_id = match root_conv_id {
            Some(root) if root != session_external_id => Some(root),
            _ => None,
        };
        let project_raw = str_or_null(raw_map.get("workspace"))
            .or_else(|| str_or_null(raw_map.get("project")))
            .or_else(|| str_or_null(raw_map.get("cwd")));
        let project_key = project_raw.as_ref().map(|p| sanitize_path_to_alias(Some(p)));
        let model = str_or_null(raw_map.get("model"))
            .or_else(|| as_obj(raw_map.get("metadata")).and_then(|m| str_or_null(m.get("model"))));
        let status = str_or_null(raw_map.get("status")).unwrap_or_else(|| "unknown".to_string());
        let truncated_fields: Vec<String> = raw_map
            .get("truncated_fields")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|x| x.as_str().map(|s| s.to_string()))
                    .collect()
            })
            .unwrap_or_default();
        let is_truncated = !truncated_fields.is_empty() || raw_map.get("truncated").and_then(|v| v.as_bool()) == Some(true);
        let mut next_ordinal = 0i64;

        if record_type == "USER_INPUT" {
            let text = extract_text_from_unknown(
                raw_map
                    .get("content")
                    .or_else(|| raw_map.get("text"))
                    .or_else(|| raw_map.get("message")),
            );
            let mut context_items = Vec::new();
            if !text.is_empty() {
                let (chars, bytes, tokens) = estimate_tokens_approx(&text);
                context_items.push(ContextItemDraft {
                    category: "user_input".to_string(),
                    length_chars: chars,
                    length_bytes: bytes,
                    token_estimate: Some(tokens),
                    tokenizer_id: TOKENIZER_FALLBACK_ID.to_string(),
                    content_hash_input: text,
                    item_name: None,
                    evidence_kind: Some("content".to_string()),
                    truncated: is_truncated,
                });
            }
            let mut ev = ParsedEventDraft::base(
                next_ordinal,
                session_external_id,
                "user_message",
                occurred_at_utc,
                time_basis,
                format!(
                    "Antigravity 用户输入{}",
                    step_index.map(|s| format!(" (step #{})", s)).unwrap_or_default()
                ),
            );
            ev.parent_session_external_id = parent_session_external_id;
            ev.project_key = project_key;
            ev.starts_new_turn = true;
            ev.turn_basis = Some("user_input".to_string());
            ev.role = Some("user".to_string());
            ev.model = model;
            ev.status = Some(status);
            ev.step_index = step_index;
            ev.truncated = is_truncated;
            if is_truncated {
                ev.meta = Some(serde_json::json!({ "truncated_fields": truncated_fields }));
            }
            ev.context_items = context_items;
            events.push(ev);
            return ParseRecordResult { events, issues };
        }

        if record_type == "PLANNER_RESPONSE" || record_type == "CHECKPOINT" {
            let is_checkpoint = record_type == "CHECKPOINT";
            let usage_owned;
            let usage_container = if let Some(map) = as_obj(raw_map.get("usage")).or_else(|| as_obj(raw_map.get("token_usage")))
            {
                map
            } else {
                usage_owned = raw_map.clone();
                &usage_owned
            };
            let in_res = parse_non_neg_int(usage_container.get("input_tokens").or_else(|| usage_container.get("inputTokens")));
            let cache_read_res = parse_non_neg_int(
                usage_container
                    .get("cache_read_tokens")
                    .or_else(|| usage_container.get("cacheReadTokens"))
                    .or_else(|| usage_container.get("cached_tokens")),
            );
            let cache_write_res = parse_non_neg_int(
                usage_container
                    .get("cache_write_tokens")
                    .or_else(|| usage_container.get("cacheWriteTokens")),
            );
            let out_res = parse_non_neg_int(usage_container.get("output_tokens").or_else(|| usage_container.get("outputTokens")));
            let reason_res =
                parse_non_neg_int(usage_container.get("reasoning_tokens").or_else(|| usage_container.get("reasoningTokens")));
            if in_res.overflow || cache_read_res.overflow || out_res.overflow || reason_res.overflow {
                issues.push(ParseIssueDraft {
                    code: "INTEGER_OVERFLOW".to_string(),
                    message: format!("Antigravity {} 存在超限整数字段", record_type),
                });
            }
            if in_res.invalid_type || cache_read_res.invalid_type || out_res.invalid_type {
                issues.push(ParseIssueDraft {
                    code: "SCHEMA_CHANGED".to_string(),
                    message: format!("Antigravity {} 用量字段类型变化", record_type),
                });
            }
            let has_any_usage = in_res.value.is_some()
                || cache_read_res.value.is_some()
                || cache_write_res.value.is_some()
                || out_res.value.is_some()
                || reason_res.value.is_some();
            let fact_key = if is_checkpoint {
                format!("ag:checkpoint:{}:{}:{}", ctx.file_id, ctx.generation, ctx.offset)
            } else {
                format!("ag:step:{}:{}:{}", ctx.file_id, ctx.generation, ctx.offset)
            };
            let usage_draft = if has_any_usage {
                Some(UsageDraft {
                    fact_key,
                    scope: if is_checkpoint {
                        "checkpoint".to_string()
                    } else {
                        "step".to_string()
                    },
                    mode: "raw".to_string(),
                    semantics: "unknown".to_string(),
                    counted: !is_checkpoint,
                    model: model.clone(),
                    response_id: None,
                    input_raw: in_res.value,
                    cache_read_raw: cache_read_res.value,
                    cache_write_raw: cache_write_res.value,
                    uncached_derived: None,
                    output_raw: out_res.value,
                    reasoning_raw: reason_res.value,
                    total_input_value: None,
                    context_window_capacity: None,
                    quality_map: quality_map(&[
                        ("input", if in_res.value.is_some() { "reported" } else { "unknown" }),
                        ("cacheRead", if cache_read_res.value.is_some() { "reported" } else { "unknown" }),
                        ("cacheWrite", if cache_write_res.value.is_some() { "reported" } else { "unknown" }),
                        ("uncached", "unknown"),
                        ("output", if out_res.value.is_some() { "reported" } else { "unknown" }),
                        ("reasoning", if reason_res.value.is_some() { "reported" } else { "unknown" }),
                        ("totalInput", "unknown"),
                    ]),
                    formula_note: if is_checkpoint {
                        "Antigravity CHECKPOINT 核对点（不参与步骤加总，禁套 Codex 公式）".to_string()
                    } else {
                        "Antigravity PLANNER_RESPONSE 源端原始字段（缓存口径未证实：未缓存、命中率、总输入均保持未知，禁套 Codex 公式）".to_string()
                    },
                    is_snapshot: false,
                    cumulative_input: None,
                    cumulative_cache_read: None,
                    cumulative_output: None,
                    cumulative_reasoning: None,
                })
            } else {
                None
            };
            let visible_text = extract_text_from_unknown(
                raw_map
                    .get("response")
                    .or_else(|| raw_map.get("text"))
                    .or_else(|| raw_map.get("content")),
            );
            let mut context_items = Vec::new();
            if !is_checkpoint && !visible_text.is_empty() {
                let (chars, bytes, tokens) = estimate_tokens_approx(&visible_text);
                context_items.push(ContextItemDraft {
                    category: "history_reply".to_string(),
                    length_chars: chars,
                    length_bytes: bytes,
                    token_estimate: Some(tokens),
                    tokenizer_id: TOKENIZER_FALLBACK_ID.to_string(),
                    content_hash_input: visible_text,
                    item_name: None,
                    evidence_kind: Some("content".to_string()),
                    truncated: is_truncated,
                });
            }
            let mut ev = ParsedEventDraft::base(
                next_ordinal,
                session_external_id.clone(),
                if is_checkpoint { "checkpoint" } else { "planner_response" },
                occurred_at_utc.clone(),
                time_basis,
                if is_checkpoint {
                    format!(
                        "Antigravity 检查点{} · 仅核对不累加",
                        step_index.map(|s| format!(" (step #{})", s)).unwrap_or_default()
                    )
                } else {
                    format!(
                        "Antigravity 规划步骤{}{}{}",
                        step_index.map(|s| format!(" #{}", s)).unwrap_or_default(),
                        model.as_ref().map(|m| format!(" · {}", m)).unwrap_or_default(),
                        if is_truncated { " [已截断]" } else { "" }
                    )
                },
            );
            next_ordinal += 1;
            ev.parent_session_external_id = parent_session_external_id.clone();
            ev.project_key = project_key.clone();
            if !is_checkpoint {
                ev.request_id = Some(format!("step_{}_{}", step_index.unwrap_or(ctx.offset), ctx.offset));
            }
            ev.role = Some("assistant".to_string());
            ev.model = model.clone();
            ev.status = Some(status.clone());
            ev.step_index = step_index;
            ev.quality = if has_any_usage {
                "reported".to_string()
            } else {
                "unknown".to_string()
            };
            ev.truncated = is_truncated;
            let mut meta = serde_json::Map::new();
            if is_truncated {
                meta.insert(
                    "truncated_fields".to_string(),
                    Value::Array(truncated_fields.iter().cloned().map(Value::String).collect()),
                );
            }
            meta.insert("step_status".to_string(), Value::String(status.clone()));
            ev.meta = Some(Value::Object(meta));
            ev.usage = usage_draft;
            ev.context_items = context_items;
            events.push(ev);

            if let Some(tool_calls) = raw_map.get("tool_calls").and_then(|v| v.as_array()) {
                for tc_raw in tool_calls {
                    let Some(tc) = tc_raw.as_object() else {
                        continue;
                    };
                    let raw_tool = str_or_null(tc.get("name"))
                        .or_else(|| str_or_null(tc.get("tool")))
                        .or_else(|| as_obj(tc.get("function")).and_then(|f| str_or_null(f.get("name"))))
                        .unwrap_or_else(|| "unknown_tool".to_string());
                    let call_id = str_or_null(tc.get("id"))
                        .or_else(|| str_or_null(tc.get("call_id")))
                        .or_else(|| str_or_null(tc.get("tool_call_id")));
                    let args_val = tc
                        .get("arguments")
                        .or_else(|| tc.get("args"))
                        .or_else(|| tc.get("input"))
                        .or_else(|| as_obj(tc.get("function")).and_then(|f| f.get("arguments")));
                    let parsed = resolve_nested_mcp_tool_call(&raw_tool, args_val);
                    let args_str = match args_val {
                        Some(Value::String(s)) => s.clone(),
                        Some(v) => json_stringify(v),
                        None => String::new(),
                    };
                    let mut child = ParsedEventDraft::base(
                        next_ordinal,
                        session_external_id.clone(),
                        "tool_call",
                        occurred_at_utc.clone(),
                        time_basis,
                        format!(
                            "Antigravity 工具调用: {}{}",
                            parsed.1.as_ref().map(|s| format!("{}/", s)).unwrap_or_default(),
                            parsed.0
                        ),
                    );
                    next_ordinal += 1;
                    child.parent_session_external_id = parent_session_external_id.clone();
                    child.project_key = project_key.clone();
                    child.model = model.clone();
                    child.status = Some("incomplete".to_string());
                    child.step_index = step_index;
                    child.link_level = if call_id.is_some() {
                        "exact".to_string()
                    } else {
                        "inferred".to_string()
                    };
                    child.truncated = is_truncated;
                    child.tool_call = Some(ToolCallDraft {
                        phase: "begin".to_string(),
                        call_id,
                        tool: parsed.0.clone(),
                        server: parsed.1.clone(),
                        is_mcp: parsed.2,
                        status: "incomplete".to_string(),
                        result_length: None,
                        arg_fingerprint_input: Some(format!(
                            "{}:{}:{}",
                            parsed.1.clone().unwrap_or_default(),
                            parsed.0,
                            args_str
                        )),
                        result_fingerprint_input: None,
                        file_key: None,
                        range_key: None,
                        truncated: is_truncated,
                        duration_ms: None,
                    });
                    events.push(child);
                }
            }
            return ParseRecordResult { events, issues };
        }

        if record_type == "GENERIC" {
            let call_id = str_or_null(raw_map.get("tool_call_id"))
                .or_else(|| str_or_null(raw_map.get("call_id")))
                .or_else(|| str_or_null(raw_map.get("callId")));
            let raw_tool = str_or_null(raw_map.get("tool"))
                .or_else(|| str_or_null(raw_map.get("tool_name")))
                .or_else(|| str_or_null(raw_map.get("name")));
            let out_text = extract_text_from_unknown(
                raw_map
                    .get("output")
                    .or_else(|| raw_map.get("result"))
                    .or_else(|| raw_map.get("content")),
            );
            let (chars, bytes, tokens) = estimate_tokens_approx(&out_text);
            if call_id.is_some() || raw_map.get("is_tool_result").and_then(|v| v.as_bool()) == Some(true) {
                let parsed = if let Some(name) = raw_tool {
                    parse_mcp_tool_name(&name)
                } else {
                    ("unknown_tool".to_string(), None, false)
                };
                let is_err = status.eq_ignore_ascii_case("error")
                    || status.eq_ignore_ascii_case("failed")
                    || raw_map.get("is_error").and_then(|v| v.as_bool()) == Some(true);
                let mut ev = ParsedEventDraft::base(
                    next_ordinal,
                    session_external_id,
                    "tool_result",
                    occurred_at_utc,
                    time_basis,
                    format!("Antigravity GENERIC 工具结果 ({} B)", bytes),
                );
                ev.parent_session_external_id = parent_session_external_id;
                ev.project_key = project_key;
                ev.model = model;
                ev.status = Some(if is_err { "failure" } else { "success" }.to_string());
                ev.step_index = step_index;
                ev.link_level = if call_id.is_some() {
                    "exact".to_string()
                } else {
                    "unlinked".to_string()
                };
                ev.truncated = is_truncated;
                ev.tool_call = Some(ToolCallDraft {
                    phase: "end".to_string(),
                    call_id,
                    tool: parsed.0,
                    server: parsed.1,
                    is_mcp: parsed.2,
                    status: if is_err { "failure" } else { "success" }.to_string(),
                    result_length: Some(bytes),
                    arg_fingerprint_input: None,
                    result_fingerprint_input: Some(out_text.clone()),
                    file_key: None,
                    range_key: None,
                    truncated: is_truncated,
                    duration_ms: parse_non_neg_int(raw_map.get("duration_ms")).value,
                });
                if bytes > 0 {
                    ev.context_items = vec![ContextItemDraft {
                        category: "tool_output".to_string(),
                        length_chars: chars,
                        length_bytes: bytes,
                        token_estimate: Some(tokens),
                        tokenizer_id: TOKENIZER_FALLBACK_ID.to_string(),
                        content_hash_input: out_text,
                        item_name: None,
                        evidence_kind: Some(if is_err { "error" } else { "content" }.to_string()),
                        truncated: is_truncated,
                    }];
                }
                events.push(ev);
            } else {
                let mut ev = ParsedEventDraft::base(
                    next_ordinal,
                    session_external_id,
                    "generic_step",
                    occurred_at_utc,
                    time_basis,
                    format!(
                        "Antigravity 通用步骤{}{}",
                        step_index.map(|s| format!(" #{}", s)).unwrap_or_default(),
                        if is_truncated { " [已截断]" } else { "" }
                    ),
                );
                ev.parent_session_external_id = parent_session_external_id;
                ev.project_key = project_key;
                ev.model = model;
                ev.status = Some(status);
                ev.step_index = step_index;
                ev.link_level = "unlinked".to_string();
                ev.truncated = is_truncated;
                events.push(ev);
            }
            return ParseRecordResult { events, issues };
        }

        if record_type == "ERROR_MESSAGE" {
            let mut ev = ParsedEventDraft::base(
                next_ordinal,
                session_external_id,
                "error_message",
                occurred_at_utc,
                time_basis,
                format!(
                    "Antigravity 错误事件{}",
                    step_index.map(|s| format!(" (step #{})", s)).unwrap_or_default()
                ),
            );
            ev.parent_session_external_id = parent_session_external_id;
            ev.project_key = project_key;
            ev.model = model;
            ev.status = Some("failure".to_string());
            ev.step_index = step_index;
            ev.truncated = is_truncated;
            events.push(ev);
            return ParseRecordResult { events, issues };
        }

        if record_type == "SYSTEM_MESSAGE" {
            let mut ev = ParsedEventDraft::base(
                next_ordinal,
                session_external_id,
                "system_message",
                occurred_at_utc,
                time_basis,
                format!(
                    "Antigravity 系统消息{}",
                    step_index.map(|s| format!(" (step #{})", s)).unwrap_or_default()
                ),
            );
            ev.parent_session_external_id = parent_session_external_id;
            ev.project_key = project_key;
            ev.role = Some("system".to_string());
            ev.model = model;
            ev.status = Some(status);
            ev.step_index = step_index;
            ev.truncated = is_truncated;
            events.push(ev);
            return ParseRecordResult { events, issues };
        }

        ParseRecordResult { events, issues }
    }
}

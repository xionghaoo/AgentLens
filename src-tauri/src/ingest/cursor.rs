use super::contract::{
    as_obj, estimate_tokens_approx, extract_text_from_unknown, json_stringify, parse_mcp_tool_name,
    parse_non_neg_int, parse_timestamp_utc, quality_map, resolve_nested_mcp_tool_call, str_or_null,
    AgentAdapter, ContextItemDraft, ParseIssueDraft, ParseRecordResult, ParsedEventDraft, SourceFileInput,
    ToolCallDraft, UsageDraft, TOKENIZER_FALLBACK_ID,
};
use super::path_guard::sanitize_path_to_alias;
use serde_json::{Map, Value};

pub struct CursorAdapter;

fn extract_project_from_relative_path(relative_path: &str) -> Option<String> {
    let normalized = relative_path.replace('\\', "/");
    let parts: Vec<&str> = normalized
        .split('/')
        .filter(|p| !p.is_empty())
        .collect();
    if let Some(idx) = parts.iter().position(|p| p.eq_ignore_ascii_case("agent-transcripts")) {
        if idx > 0 {
            return Some(parts[idx - 1].to_string());
        }
    }
    if parts.len() > 1 {
        Some(parts[0].to_string())
    } else {
        None
    }
}

fn collect_embedded_tool_blocks(val: Option<&Value>, depth: usize) -> Vec<Map<String, Value>> {
    if depth > 4 {
        return Vec::new();
    }
    let Some(val) = val else {
        return Vec::new();
    };
    let mut results = Vec::new();
    if let Some(arr) = val.as_array() {
        for item in arr {
            let Some(obj) = item.as_object() else {
                continue;
            };
            let b_type = str_or_null(obj.get("type"));
            if matches!(b_type.as_deref(), Some("tool_use") | Some("tool_call") | Some("tool_result")) {
                results.push(obj.clone());
            } else if obj.get("content").is_some() {
                results.extend(collect_embedded_tool_blocks(obj.get("content"), depth + 1));
            }
        }
        return results;
    }
    let Some(obj) = val.as_object() else {
        return Vec::new();
    };
    let v_type = str_or_null(obj.get("type"));
    if matches!(v_type.as_deref(), Some("tool_use") | Some("tool_call") | Some("tool_result")) {
        results.push(obj.clone());
        return results;
    }
    if obj.get("content").is_some() {
        results.extend(collect_embedded_tool_blocks(obj.get("content"), depth + 1));
    }
    if let Some(tool_calls) = obj.get("tool_calls").and_then(|v| v.as_array()) {
        for tc in tool_calls {
            if let Some(tc_obj) = tc.as_object() {
                let mut cloned = tc_obj.clone();
                cloned.insert("type".to_string(), Value::String("tool_call".to_string()));
                results.push(cloned);
            }
        }
    }
    results
}

fn extract_file_and_range_from_tool_input(input_raw: Option<&Value>) -> (Option<String>, Option<String>) {
    let mut obj_owned: Option<Map<String, Value>> = None;
    let obj = if let Some(Value::Object(map)) = input_raw {
        Some(map)
    } else if let Some(Value::String(s)) = input_raw {
        if let Ok(Value::Object(map)) = serde_json::from_str::<Value>(s) {
            obj_owned = Some(map);
            obj_owned.as_ref()
        } else {
            None
        }
    } else {
        None
    };
    let Some(obj) = obj else {
        return (None, None);
    };
    let raw_path = str_or_null(obj.get("path"))
        .or_else(|| str_or_null(obj.get("file_path")))
        .or_else(|| str_or_null(obj.get("target_file")))
        .or_else(|| str_or_null(obj.get("filename")))
        .or_else(|| str_or_null(obj.get("file")));
    let Some(raw_path) = raw_path else {
        return (None, None);
    };
    let offset = obj
        .get("offset")
        .or_else(|| obj.get("start_line"))
        .or_else(|| obj.get("startLine"));
    let limit = obj
        .get("limit")
        .or_else(|| obj.get("end_line"))
        .or_else(|| obj.get("endLine"));
    let range_key = if offset.is_some() || limit.is_some() {
        let offset_s = offset
            .map(|v| v.to_string().trim_matches('"').to_string())
            .unwrap_or_else(|| "0".to_string());
        let limit_s = limit
            .map(|v| v.to_string().trim_matches('"').to_string())
            .unwrap_or_else(|| "eof".to_string());
        format!("{}:{}", offset_s, limit_s)
    } else {
        "full".to_string()
    };
    (Some(sanitize_path_to_alias(Some(&raw_path))), Some(range_key))
}

impl AgentAdapter for CursorAdapter {
    fn agent(&self) -> &'static str {
        "cursor"
    }
    fn version(&self) -> &'static str {
        "cursor-v1.1.0"
    }
    fn default_capabilities_json(&self) -> String {
        serde_json::json!({
            "historyAndIncremental": "available",
            "turnsAndRequests": "partial",
            "usageMetrics": "partial",
            "toolsAndMcp": "partial",
            "contextWindow": "unavailable",
            "skillsAndFiles": "partial",
            "notes": [
                "支持 agent-transcripts 扁平及多级目录 JSONL 历史与增量读取，识别 message.content 嵌套 tool_use/tool_result",
                "缺少时间戳时按文件偏移保持顺序（每文件最多提示一次），不虚构日期与耗时",
                "Cursor CLI result 用量四项 (inputTokens/outputTokens/cacheReadTokens/cacheWriteTokens) 单独展示，禁止盲加",
                "无用量样本保持未知，不能由消息条数推断模型请求次数"
            ]
        })
        .to_string()
    }
    fn matches_file(&self, relative_path: &str) -> bool {
        relative_path.replace('\\', "/").to_lowercase().ends_with(".jsonl")
    }
    fn parse_record(&self, raw_obj: &Value, ctx: &SourceFileInput) -> ParseRecordResult {
        let mut events = Vec::new();
        let mut issues = Vec::new();
        let Some(raw_map) = raw_obj.as_object() else {
            return ParseRecordResult { events, issues };
        };
        let record_type = str_or_null(raw_map.get("type"));
        let role = str_or_null(raw_map.get("role")).or_else(|| {
            as_obj(raw_map.get("message")).and_then(|m| str_or_null(m.get("role")))
        });
        let occurred_at_utc = parse_timestamp_utc(raw_map.get("timestamp"))
            .or_else(|| parse_timestamp_utc(raw_map.get("created_at")))
            .or_else(|| parse_timestamp_utc(raw_map.get("createdAt")))
            .or_else(|| parse_timestamp_utc(raw_map.get("time")));
        let time_basis = if occurred_at_utc.is_some() { "source" } else { "missing" };
        if occurred_at_utc.is_none() {
            issues.push(ParseIssueDraft {
                code: "MISSING_TIMESTAMP".to_string(),
                message: "Cursor 转录缺少时间戳，已按文件字节偏移保持顺序（每文件仅提示一次）".to_string(),
            });
        }
        let session_external_id = str_or_null(raw_map.get("session_id"))
            .or_else(|| str_or_null(raw_map.get("sessionId")))
            .or_else(|| str_or_null(raw_map.get("conversation_id")))
            .or_else(|| str_or_null(raw_map.get("conversationId")))
            .unwrap_or_else(|| format!("cursor_path:{}", ctx.relative_path.replace('\\', "/")));
        let parent_session_external_id =
            str_or_null(raw_map.get("parent_session_id")).or_else(|| str_or_null(raw_map.get("parentConversationId")));
        let project_key = str_or_null(raw_map.get("workspace"))
            .map(|w| sanitize_path_to_alias(Some(&w)))
            .or_else(|| str_or_null(raw_map.get("cwd")).map(|c| sanitize_path_to_alias(Some(&c))))
            .or_else(|| extract_project_from_relative_path(&ctx.relative_path));
        let model = str_or_null(raw_map.get("model"))
            .or_else(|| as_obj(raw_map.get("message")).and_then(|m| str_or_null(m.get("model"))))
            .or_else(|| as_obj(raw_map.get("metadata")).and_then(|m| str_or_null(m.get("model"))));

        if record_type.as_deref() == Some("result") && as_obj(raw_map.get("usage")).is_some() {
            let usage_obj = as_obj(raw_map.get("usage")).unwrap();
            let in_res = parse_non_neg_int(usage_obj.get("inputTokens").or_else(|| usage_obj.get("input_tokens")));
            let out_res = parse_non_neg_int(usage_obj.get("outputTokens").or_else(|| usage_obj.get("output_tokens")));
            let cr_res = parse_non_neg_int(usage_obj.get("cacheReadTokens").or_else(|| usage_obj.get("cache_read_tokens")));
            let cw_res = parse_non_neg_int(usage_obj.get("cacheWriteTokens").or_else(|| usage_obj.get("cache_write_tokens")));
            if in_res.overflow || out_res.overflow || cr_res.overflow || cw_res.overflow {
                issues.push(ParseIssueDraft {
                    code: "INTEGER_OVERFLOW".to_string(),
                    message: "Cursor CLI result 用量字段超出安全整数范围".to_string(),
                });
            }
            if in_res.invalid_type || out_res.invalid_type || cr_res.invalid_type || cw_res.invalid_type {
                issues.push(ParseIssueDraft {
                    code: "SCHEMA_CHANGED".to_string(),
                    message: "Cursor CLI result 用量字段类型异常".to_string(),
                });
            }
            let request_id = str_or_null(raw_map.get("request_id"))
                .or_else(|| str_or_null(raw_map.get("requestId")))
                .or_else(|| str_or_null(raw_map.get("id")));
            let fact_key = if let Some(req) = request_id.as_ref() {
                format!("cursor:cli_res:{}:{}", session_external_id, req)
            } else {
                format!("cursor:cli_res:{}:{}:{}", ctx.file_id, ctx.generation, ctx.offset)
            };
            let mut ev = ParsedEventDraft::base(
                0,
                session_external_id,
                "usage_reported",
                occurred_at_utc,
                time_basis,
                "Cursor CLI result 用量记录（四字段独立展示，不盲加）".to_string(),
            );
            ev.parent_session_external_id = parent_session_external_id;
            ev.project_key = project_key;
            ev.request_id = Some(request_id.clone().unwrap_or_else(|| format!("cli_{}", ctx.offset)));
            ev.model = model.clone();
            ev.status = str_or_null(raw_map.get("subtype"))
                .or_else(|| str_or_null(raw_map.get("status")))
                .or_else(|| Some("unknown".to_string()));
            ev.link_level = if request_id.is_some() {
                "exact".to_string()
            } else {
                "inferred".to_string()
            };
            ev.usage = Some(UsageDraft {
                fact_key,
                scope: "request".to_string(),
                mode: "raw".to_string(),
                semantics: "separate_fields".to_string(),
                counted: true,
                model,
                response_id: request_id,
                input_raw: in_res.value,
                cache_read_raw: cr_res.value,
                cache_write_raw: cw_res.value,
                uncached_derived: None,
                output_raw: out_res.value,
                reasoning_raw: None,
                total_input_value: None,
                context_window_capacity: None,
                quality_map: quality_map(&[
                    ("input", if in_res.value.is_some() { "reported" } else { "unknown" }),
                    ("output", if out_res.value.is_some() { "reported" } else { "unknown" }),
                    ("cacheRead", if cr_res.value.is_some() { "reported" } else { "unknown" }),
                    ("cacheWrite", if cw_res.value.is_some() { "reported" } else { "unknown" }),
                    ("uncached", "unknown"),
                    ("totalInput", "unknown"),
                ]),
                formula_note: "Cursor CLI result 原生四字段 (inputTokens / outputTokens / cacheReadTokens / cacheWriteTokens) 单独展示，未证实包含关系故不盲加也不推导未缓存".to_string(),
                is_snapshot: false,
                cumulative_input: None,
                cumulative_cache_read: None,
                cumulative_output: None,
                cumulative_reasoning: None,
            });
            events.push(ev);
            return ParseRecordResult { events, issues };
        }

        if record_type.as_deref() == Some("turn_ended") || raw_map.get("turn_ended").and_then(|v| v.as_bool()) == Some(true)
        {
            let raw_status = str_or_null(raw_map.get("status")).or_else(|| str_or_null(raw_map.get("reason")));
            let status = match raw_status.as_deref() {
                Some("completed") | Some("success") => "success",
                Some("cancelled") | Some("aborted") => "cancelled",
                Some("error") | Some("failed") => "failure",
                _ => "completed_unverified",
            };
            let mut ev = ParsedEventDraft::base(
                0,
                session_external_id,
                "turn_end",
                occurred_at_utc,
                time_basis,
                "Cursor 轮次结束 (turn_ended)".to_string(),
            );
            ev.parent_session_external_id = parent_session_external_id;
            ev.project_key = project_key;
            ev.ends_turn = true;
            ev.turn_status = Some(status.to_string());
            ev.model = model;
            ev.status = Some(status.to_string());
            ev.has_cancellation = status == "cancelled";
            ev.link_level = "inferred".to_string();
            events.push(ev);
            return ParseRecordResult { events, issues };
        }

        if record_type.as_deref() == Some("preCompact") || record_type.as_deref() == Some("compaction") {
            let mut ev = ParsedEventDraft::base(
                0,
                session_external_id,
                "compaction",
                occurred_at_utc,
                time_basis,
                "Cursor 上下文压缩标记".to_string(),
            );
            ev.parent_session_external_id = parent_session_external_id;
            ev.project_key = project_key;
            ev.model = model;
            ev.has_compaction = true;
            ev.link_level = "inferred".to_string();
            events.push(ev);
            return ParseRecordResult { events, issues };
        }

        if role.is_some() || raw_map.get("message").is_some() || raw_map.get("content").map(|v| v.is_array()).unwrap_or(false)
        {
            let eff_role = role.clone().unwrap_or_else(|| {
                if matches!(record_type.as_deref(), Some("user") | Some("assistant") | Some("system")) {
                    record_type.clone().unwrap()
                } else {
                    "assistant".to_string()
                }
            });
            let msg_val = raw_map
                .get("message")
                .or_else(|| raw_map.get("content"))
                .or_else(|| raw_map.get("text"));
            let text = extract_text_from_unknown(msg_val);
            let mut context_items = Vec::new();
            if !text.is_empty() {
                let (chars, bytes, tokens) = estimate_tokens_approx(&text);
                context_items.push(ContextItemDraft {
                    category: if eff_role == "user" {
                        "user_input".to_string()
                    } else if eff_role == "assistant" {
                        "history_reply".to_string()
                    } else {
                        "base_instructions".to_string()
                    },
                    length_chars: chars,
                    length_bytes: bytes,
                    token_estimate: Some(tokens),
                    tokenizer_id: TOKENIZER_FALLBACK_ID.to_string(),
                    content_hash_input: text.clone(),
                    item_name: None,
                    evidence_kind: Some("content".to_string()),
                    truncated: false,
                });
            }
            let mut tool_blocks = collect_embedded_tool_blocks(msg_val, 0);
            if tool_blocks.is_empty() && raw_map.get("message").is_some() && raw_map.get("content").is_some() {
                tool_blocks.extend(collect_embedded_tool_blocks(raw_map.get("content"), 0));
            }
            let has_tool_use = tool_blocks.iter().any(|b| {
                matches!(str_or_null(b.get("type")).as_deref(), Some("tool_use") | Some("tool_call"))
            });
            let has_tool_result = tool_blocks
                .iter()
                .any(|b| str_or_null(b.get("type")).as_deref() == Some("tool_result"));
            let is_tool_result_only_user_msg =
                eff_role == "user" && text.is_empty() && has_tool_result && !has_tool_use;
            let is_tool_only_assistant_msg =
                eff_role == "assistant" && text.is_empty() && !tool_blocks.is_empty();
            let mut next_ordinal = 0i64;
            if !is_tool_result_only_user_msg && !is_tool_only_assistant_msg {
                let mut ev = ParsedEventDraft::base(
                    next_ordinal,
                    session_external_id.clone(),
                    if eff_role == "user" {
                        "user_message"
                    } else if eff_role == "assistant" {
                        "assistant_message"
                    } else {
                        "system_message"
                    },
                    occurred_at_utc.clone(),
                    time_basis,
                    format!(
                        "Cursor {} ({} 字符)",
                        if eff_role == "user" {
                            "用户消息"
                        } else if eff_role == "assistant" {
                            "助手输出段"
                        } else {
                            "系统消息"
                        },
                        super::contract::js_string_len(&text)
                    ),
                );
                next_ordinal += 1;
                ev.parent_session_external_id = parent_session_external_id.clone();
                ev.project_key = project_key.clone();
                ev.starts_new_turn = eff_role == "user";
                ev.turn_basis = if eff_role == "user" {
                    Some("user_message".to_string())
                } else {
                    None
                };
                ev.role = Some(eff_role.clone());
                ev.model = model.clone();
                ev.link_level = "inferred".to_string();
                ev.context_items = context_items;
                events.push(ev);
            }
            for b in tool_blocks {
                let b_type = str_or_null(b.get("type"));
                if matches!(b_type.as_deref(), Some("tool_use") | Some("tool_call")) {
                    let fn_obj = as_obj(b.get("function"));
                    let raw_tool = str_or_null(b.get("name"))
                        .or_else(|| str_or_null(b.get("tool")))
                        .or_else(|| fn_obj.and_then(|f| str_or_null(f.get("name"))))
                        .unwrap_or_else(|| "unknown_tool".to_string());
                    let call_id = str_or_null(b.get("id"))
                        .or_else(|| str_or_null(b.get("call_id")))
                        .or_else(|| str_or_null(b.get("tool_use_id")));
                    let raw_input = b
                        .get("input")
                        .or_else(|| b.get("arguments"))
                        .or_else(|| b.get("args"))
                        .or_else(|| fn_obj.and_then(|f| f.get("arguments")));
                    let parsed = resolve_nested_mcp_tool_call(&raw_tool, raw_input);
                    let args_str = match raw_input {
                        Some(Value::String(s)) => s.clone(),
                        Some(v) => json_stringify(v),
                        None => "{}".to_string(),
                    };
                    let file_meta = extract_file_and_range_from_tool_input(raw_input);
                    let mut ev = ParsedEventDraft::base(
                        next_ordinal,
                        session_external_id.clone(),
                        "tool_call",
                        occurred_at_utc.clone(),
                        time_basis,
                        format!(
                            "Cursor 工具调用: {}{}",
                            parsed.1.as_ref().map(|s| format!("{}/", s)).unwrap_or_default(),
                            parsed.0
                        ),
                    );
                    next_ordinal += 1;
                    ev.parent_session_external_id = parent_session_external_id.clone();
                    ev.project_key = project_key.clone();
                    ev.model = model.clone();
                    ev.status = Some("incomplete".to_string());
                    ev.link_level = if call_id.is_some() {
                        "exact".to_string()
                    } else {
                        "inferred".to_string()
                    };
                    ev.tool_call = Some(ToolCallDraft {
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
                        file_key: file_meta.0,
                        range_key: file_meta.1,
                        truncated: false,
                        duration_ms: None,
                    });
                    events.push(ev);
                } else if b_type.as_deref() == Some("tool_result") {
                    let call_id = str_or_null(b.get("tool_use_id"))
                        .or_else(|| str_or_null(b.get("call_id")))
                        .or_else(|| str_or_null(b.get("id")));
                    let raw_tool_name = str_or_null(b.get("name")).or_else(|| str_or_null(b.get("tool")));
                    let parsed_tool = if let Some(name) = raw_tool_name {
                        parse_mcp_tool_name(&name)
                    } else {
                        ("unknown_tool".to_string(), None, false)
                    };
                    let out_text = extract_text_from_unknown(
                        b.get("content").or_else(|| b.get("output")).or_else(|| b.get("result")),
                    );
                    let (chars, bytes, tokens) = estimate_tokens_approx(&out_text);
                    let status_str = str_or_null(b.get("status")).map(|s| s.to_lowercase());
                    let is_err = b.get("is_error").and_then(|v| v.as_bool()) == Some(true)
                        || matches!(status_str.as_deref(), Some("error") | Some("failed"));
                    let is_truncated = b.get("truncated").and_then(|v| v.as_bool()).unwrap_or(false);
                    let mut ev = ParsedEventDraft::base(
                        next_ordinal,
                        session_external_id.clone(),
                        "tool_result",
                        occurred_at_utc.clone(),
                        time_basis,
                        format!("Cursor 工具返回 ({} B)", bytes),
                    );
                    next_ordinal += 1;
                    ev.parent_session_external_id = parent_session_external_id.clone();
                    ev.project_key = project_key.clone();
                    ev.model = model.clone();
                    ev.status = Some(if is_err { "failure" } else { "success" }.to_string());
                    ev.link_level = if call_id.is_some() {
                        "exact".to_string()
                    } else {
                        "unlinked".to_string()
                    };
                    ev.truncated = is_truncated;
                    ev.tool_call = Some(ToolCallDraft {
                        phase: "end".to_string(),
                        call_id,
                        tool: parsed_tool.0,
                        server: parsed_tool.1,
                        is_mcp: parsed_tool.2,
                        status: if is_err { "failure" } else { "success" }.to_string(),
                        result_length: Some(bytes),
                        arg_fingerprint_input: None,
                        result_fingerprint_input: Some(out_text.clone()),
                        file_key: None,
                        range_key: None,
                        truncated: is_truncated,
                        duration_ms: parse_non_neg_int(b.get("duration_ms").or_else(|| b.get("durationMs"))).value,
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
                }
            }
            if raw_map.get("turn_ended").and_then(|v| v.as_bool()) == Some(true) {
                let mut ev = ParsedEventDraft::base(
                    next_ordinal,
                    session_external_id,
                    "turn_end",
                    occurred_at_utc,
                    time_basis,
                    "Cursor 轮次结束 (turn_ended)".to_string(),
                );
                ev.parent_session_external_id = parent_session_external_id;
                ev.project_key = project_key;
                ev.ends_turn = true;
                ev.turn_status = Some("completed_unverified".to_string());
                ev.model = model;
                ev.link_level = "inferred".to_string();
                events.push(ev);
            }
            return ParseRecordResult { events, issues };
        }

        ParseRecordResult { events, issues }
    }
}

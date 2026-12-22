use super::codex_thread::resolve_codex_session_external_id;
use super::contract::{
    as_obj, estimate_tokens_approx, extract_text_from_unknown, json_stringify, parse_mcp_tool_name,
    parse_non_neg_int, parse_timestamp_utc, quality_map, str_or_null, AgentAdapter, ContextItemDraft,
    ParseIssueDraft, ParseRecordResult, ParsedEventDraft, SourceFileInput, ToolCallDraft, UsageDraft,
    TOKENIZER_FALLBACK_ID,
};
use super::path_guard::sanitize_path_to_alias;
use serde_json::{Map, Value};
use std::path::Path;
use std::sync::OnceLock;

pub struct CodexAdapter;

fn cached_regex(cell: &'static OnceLock<Option<regex::Regex>>, pattern: &'static str) -> Option<&'static regex::Regex> {
    cell.get_or_init(|| regex::Regex::new(pattern).ok()).as_ref()
}

fn skill_dir_re() -> Option<&'static regex::Regex> {
    static RE: OnceLock<Option<regex::Regex>> = OnceLock::new();
    cached_regex(&RE, r"(?i)[/\\]skills[/\\]([^/\\]+)")
}

fn skill_path_re() -> Option<&'static regex::Regex> {
    static RE: OnceLock<Option<regex::Regex>> = OnceLock::new();
    cached_regex(&RE, r"(?i)skills[/\\]([a-zA-Z0-9._-]+)[/\\]SKILL\.md")
}

fn skill_tag_re() -> Option<&'static regex::Regex> {
    static RE: OnceLock<Option<regex::Regex>> = OnceLock::new();
    cached_regex(&RE, r#"(?i)<skill[^>]*name=["']([^"']+)["']"#)
}

fn env_wrapper_re() -> Option<&'static regex::Regex> {
    static RE: OnceLock<Option<regex::Regex>> = OnceLock::new();
    cached_regex(
        &RE,
        r"(?i)<(?:environment_context|user_info)>[\s\S]*?</(?:environment_context|user_info)>",
    )
}

fn extract_file_and_range_from_args(
    _tool_name: &str,
    args_raw: Option<&Value>,
) -> (Option<String>, Option<String>, bool, Option<String>) {
    let mut obj_owned: Option<Map<String, Value>> = None;
    let obj = if let Some(Value::Object(map)) = args_raw {
        Some(map)
    } else if let Some(Value::String(s)) = args_raw {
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
        return (None, None, false, None);
    };
    let raw_path = str_or_null(obj.get("path"))
        .or_else(|| str_or_null(obj.get("file_path")))
        .or_else(|| str_or_null(obj.get("target_file")))
        .or_else(|| str_or_null(obj.get("filename")))
        .or_else(|| str_or_null(obj.get("file")));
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
            .map(|v| match v {
                Value::Null => "0".to_string(),
                other => other.to_string().trim_matches('"').to_string(),
            })
            .unwrap_or_else(|| "0".to_string());
        let limit_s = limit
            .map(|v| match v {
                Value::Null => "eof".to_string(),
                other => other.to_string().trim_matches('"').to_string(),
            })
            .unwrap_or_else(|| "eof".to_string());
        Some(format!("{}:{}", offset_s, limit_s))
    } else {
        Some("full".to_string())
    };
    let file_key = raw_path.as_ref().map(|p| sanitize_path_to_alias(Some(p)));
    let is_skill_read = raw_path.as_ref().map(|p| {
        let lower = p.to_lowercase();
        lower.ends_with("skill.md") || lower.contains("/skills/") || lower.contains("\\skills\\")
    }).unwrap_or(false);
    let mut skill_name = None;
    if let Some(raw) = raw_path.as_ref() {
        if is_skill_read {
            if let Some(re) = skill_dir_re() {
                skill_name = re.captures(raw).and_then(|c| c.get(1).map(|m| m.as_str().to_string()));
            }
            if skill_name.is_none() {
                skill_name = Path::new(raw)
                    .file_name()
                    .and_then(|s| s.to_str())
                    .map(|s| s.to_string());
            }
        }
    }
    (file_key, range_key, is_skill_read, skill_name)
}

fn extract_skill_catalog_from_text(text: &str) -> Vec<String> {
    let mut names = Vec::new();
    if let Some(re) = skill_path_re() {
        for caps in re.captures_iter(text) {
            if let Some(m) = caps.get(1) {
                let name = m.as_str().to_string();
                if !names.contains(&name) {
                    names.push(name);
                }
            }
        }
    }
    if let Some(re) = skill_tag_re() {
        for caps in re.captures_iter(text) {
            if let Some(m) = caps.get(1) {
                let name = m.as_str().to_string();
                if !names.contains(&name) {
                    names.push(name);
                }
            }
        }
    }
    names
}

fn push_base_instructions(context_items: &mut Vec<ContextItemDraft>, base_instr: &str) {
    let (chars, bytes, tokens) = estimate_tokens_approx(base_instr);
    context_items.push(ContextItemDraft {
        category: "base_instructions".to_string(),
        length_chars: chars,
        length_bytes: bytes,
        token_estimate: Some(tokens),
        tokenizer_id: TOKENIZER_FALLBACK_ID.to_string(),
        content_hash_input: base_instr.to_string(),
        item_name: None,
        evidence_kind: Some("content".to_string()),
        truncated: false,
    });
    for sk in extract_skill_catalog_from_text(base_instr) {
        context_items.push(ContextItemDraft {
            category: "skill_catalog".to_string(),
            length_chars: super::contract::js_string_len(&sk) as i64,
            length_bytes: sk.len() as i64,
            token_estimate: None,
            tokenizer_id: TOKENIZER_FALLBACK_ID.to_string(),
            content_hash_input: format!("skill_catalog:{}", sk),
            item_name: Some(sk),
            evidence_kind: Some("directory_only".to_string()),
            truncated: false,
        });
    }
}

impl AgentAdapter for CodexAdapter {
    fn agent(&self) -> &'static str {
        "codex"
    }
    fn version(&self) -> &'static str {
        "codex-v1.0.0"
    }
    fn default_capabilities_json(&self) -> String {
        serde_json::json!({
            "historyAndIncremental": "available",
            "turnsAndRequests": "available",
            "usageMetrics": "available",
            "toolsAndMcp": "available",
            "contextWindow": "partial",
            "skillsAndFiles": "partial",
            "notes": [
                "支持 rollout-*.jsonl 历史与增量读取",
                "优先采用 token_usage_record 请求明细，event_msg/token_count 用于对账或纯快照差分",
                "未缓存输入仅在 0 ≤ cache_read ≤ input 时推导"
            ]
        })
        .to_string()
    }
    fn matches_file(&self, relative_path: &str) -> bool {
        let normalized = relative_path.replace('\\', "/").to_lowercase();
        let base = Path::new(&normalized)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("");
        base.ends_with(".jsonl") && (base.starts_with("rollout-") || !normalized.contains("/."))
    }
    fn parse_record(&self, raw_obj: &Value, ctx: &SourceFileInput) -> ParseRecordResult {
        let mut events = Vec::new();
        let mut issues = Vec::new();
        let Some(raw_map) = raw_obj.as_object() else {
            return ParseRecordResult { events, issues };
        };
        let record_type = str_or_null(raw_map.get("type")).unwrap_or_else(|| "unknown".to_string());
        let payload_owned;
        let payload = if let Some(map) = as_obj(raw_map.get("payload")) {
            map
        } else {
            payload_owned = raw_map.clone();
            &payload_owned
        };
        let payload_type = str_or_null(payload.get("type"));
        let occurred_at_utc = parse_timestamp_utc(raw_map.get("timestamp"))
            .or_else(|| parse_timestamp_utc(raw_map.get("created_at")))
            .or_else(|| parse_timestamp_utc(payload.get("timestamp")))
            .or_else(|| parse_timestamp_utc(payload.get("created_at")));
        let time_basis = if occurred_at_utc.is_some() { "source" } else { "missing" };
        let session_external_id = resolve_codex_session_external_id(
            &record_type,
            payload_type.as_deref(),
            raw_map,
            payload,
            &ctx.relative_path,
        );
        let parent_session_external_id = str_or_null(payload.get("parent_session_id"))
            .or_else(|| str_or_null(payload.get("parent_thread_id")))
            .or_else(|| str_or_null(raw_map.get("parent_session_id")));
        let turn_external_id = str_or_null(raw_map.get("turn_id"))
            .or_else(|| str_or_null(payload.get("turn_id")))
            .or_else(|| str_or_null(payload.get("turnId")));
        let model = str_or_null(payload.get("model"))
            .or_else(|| str_or_null(raw_map.get("model")))
            .or_else(|| as_obj(payload.get("info")).and_then(|info| str_or_null(info.get("model"))));
        let cwd_raw = str_or_null(payload.get("cwd")).or_else(|| str_or_null(raw_map.get("cwd")));
        let project_key = cwd_raw.as_ref().map(|c| sanitize_path_to_alias(Some(c)));

        if record_type == "session_meta" {
            let mut context_items = Vec::new();
            if let Some(base_instr) =
                str_or_null(payload.get("instructions")).or_else(|| str_or_null(payload.get("base_instructions")))
            {
                push_base_instructions(&mut context_items, &base_instr);
            }
            let mut ev = ParsedEventDraft::base(
                0,
                session_external_id,
                "session_meta",
                occurred_at_utc,
                time_basis,
                format!("Codex 会话元数据{}", model.as_ref().map(|m| format!(" · {}", m)).unwrap_or_default()),
            );
            ev.parent_session_external_id = parent_session_external_id;
            ev.project_key = project_key;
            ev.model = model;
            ev.context_items = context_items;
            events.push(ev);
            return ParseRecordResult { events, issues };
        }

        if record_type == "turn_context" {
            let mut context_items = Vec::new();
            if let Some(base_instr) =
                str_or_null(payload.get("base_instructions")).or_else(|| str_or_null(payload.get("instructions")))
            {
                push_base_instructions(&mut context_items, &base_instr);
            }
            if let Some(approval_policy) =
                str_or_null(payload.get("approval_policy")).or_else(|| str_or_null(payload.get("sandbox_policy")))
            {
                let (chars, bytes, tokens) = estimate_tokens_approx(&approval_policy);
                context_items.push(ContextItemDraft {
                    category: "permissions".to_string(),
                    length_chars: chars,
                    length_bytes: bytes,
                    token_estimate: Some(tokens),
                    tokenizer_id: TOKENIZER_FALLBACK_ID.to_string(),
                    content_hash_input: approval_policy,
                    item_name: None,
                    evidence_kind: Some("content".to_string()),
                    truncated: false,
                });
            }
            let mut ev = ParsedEventDraft::base(
                0,
                session_external_id,
                "turn_start",
                occurred_at_utc,
                time_basis,
                format!("轮次上下文{}", model.as_ref().map(|m| format!(" · {}", m)).unwrap_or_default()),
            );
            ev.project_key = project_key;
            ev.turn_external_id = turn_external_id.clone();
            ev.starts_new_turn = true;
            ev.turn_basis = Some(if turn_external_id.is_some() {
                "source_turn_id".to_string()
            } else {
                "turn_context".to_string()
            });
            ev.model = model;
            ev.link_level = if turn_external_id.is_some() {
                "exact".to_string()
            } else {
                "inferred".to_string()
            };
            ev.context_items = context_items;
            events.push(ev);
            return ParseRecordResult { events, issues };
        }

        if record_type == "token_usage_record" || payload_type.as_deref() == Some("token_usage_record") {
            let usage_owned;
            let usage_obj = if let Some(map) = as_obj(payload.get("usage")).or_else(|| as_obj(raw_map.get("usage"))) {
                map
            } else {
                usage_owned = payload.clone();
                &usage_owned
            };
            let response_id = str_or_null(payload.get("response_id"))
                .or_else(|| str_or_null(raw_map.get("response_id")))
                .or_else(|| str_or_null(payload.get("request_id")))
                .or_else(|| str_or_null(raw_map.get("request_id")));
            let input_res = parse_non_neg_int(usage_obj.get("input_tokens").or_else(|| usage_obj.get("input")));
            let cache_res = parse_non_neg_int(
                usage_obj
                    .get("cached_input_tokens")
                    .or_else(|| usage_obj.get("cache_read_input_tokens"))
                    .or_else(|| usage_obj.get("cache_read_tokens"))
                    .or_else(|| usage_obj.get("cache_read")),
            );
            let cache_write_res = parse_non_neg_int(
                usage_obj
                    .get("cache_write_input_tokens")
                    .or_else(|| usage_obj.get("cache_write_tokens"))
                    .or_else(|| usage_obj.get("cache_creation_input_tokens")),
            );
            let output_res = parse_non_neg_int(usage_obj.get("output_tokens").or_else(|| usage_obj.get("output")));
            let reasoning_res =
                parse_non_neg_int(usage_obj.get("reasoning_output_tokens").or_else(|| usage_obj.get("reasoning_tokens")));
            if input_res.overflow || cache_res.overflow || output_res.overflow || reasoning_res.overflow {
                issues.push(ParseIssueDraft {
                    code: "INTEGER_OVERFLOW".to_string(),
                    message: "Codex token_usage_record 存在超出安全范围的整数字段".to_string(),
                });
            }
            if input_res.invalid_type || cache_res.invalid_type || output_res.invalid_type {
                issues.push(ParseIssueDraft {
                    code: "SCHEMA_CHANGED".to_string(),
                    message: "Codex token_usage_record 关键计量字段类型异常".to_string(),
                });
            }
            let input_raw = input_res.value;
            let cache_read_raw = cache_res.value;
            let output_raw = output_res.value;
            let reasoning_raw = reasoning_res.value;
            let cache_write_raw = cache_write_res.value;
            let mut uncached_derived = None;
            let mut uncached_quality = "unknown";
            let mut formula_note = "Codex token_usage_record 请求明细；总输入 = input_tokens（包含缓存）".to_string();
            if let (Some(input), Some(cache)) = (input_raw, cache_read_raw) {
                if cache <= input {
                    uncached_derived = Some(input - cache);
                    uncached_quality = "derived";
                    formula_note = "uncached = input_tokens − cached_input_tokens (0 ≤ cache ≤ input)".to_string();
                } else {
                    issues.push(ParseIssueDraft {
                        code: "USAGE_CONFLICT".to_string(),
                        message: format!(
                            "Codex 明细记录出现 cache_read({}) > input({})，未推导未缓存输入",
                            cache, input
                        ),
                    });
                    formula_note = "检测到 cache_read > input 异常，保留源端原值，未缓存输入保持未知".to_string();
                }
            }
            let fact_key = if let Some(resp) = response_id.as_ref() {
                format!("codex:resp:{}:{}", session_external_id, resp)
            } else {
                format!("codex:loc:{}:{}:{}", ctx.file_id, ctx.generation, ctx.offset)
            };
            let ctx_window = parse_non_neg_int(
                payload
                    .get("model_context_window")
                    .or_else(|| raw_map.get("model_context_window")),
            );
            let mut ev = ParsedEventDraft::base(
                0,
                session_external_id.clone(),
                "usage_reported",
                occurred_at_utc.clone(),
                time_basis,
                format!(
                    "Codex 请求用量{}{}",
                    input_raw.map(|v| format!(" · 输入 {}", v)).unwrap_or_default(),
                    output_raw.map(|v| format!(" / 输出 {}", v)).unwrap_or_default()
                ),
            );
            ev.project_key = project_key.clone();
            ev.turn_external_id = turn_external_id.clone();
            ev.request_id = Some(response_id.clone().unwrap_or_else(|| format!("loc_{}", ctx.offset)));
            ev.model = model.clone();
            ev.quality = if input_raw.is_some() {
                "reported".to_string()
            } else {
                "unknown".to_string()
            };
            ev.link_level = if response_id.is_some() {
                "exact".to_string()
            } else {
                "inferred".to_string()
            };
            ev.usage = Some(UsageDraft {
                fact_key,
                scope: "request".to_string(),
                mode: "delta".to_string(),
                semantics: "includes_cache".to_string(),
                counted: true,
                model: model.clone(),
                response_id: response_id.clone(),
                input_raw,
                cache_read_raw,
                cache_write_raw,
                uncached_derived,
                output_raw,
                reasoning_raw,
                total_input_value: input_raw,
                context_window_capacity: ctx_window.value,
                quality_map: quality_map(&[
                    ("input", if input_raw.is_some() { "reported" } else { "unknown" }),
                    ("cacheRead", if cache_read_raw.is_some() { "reported" } else { "unknown" }),
                    ("cacheWrite", if cache_write_raw.is_some() { "reported" } else { "unknown" }),
                    ("uncached", uncached_quality),
                    ("output", if output_raw.is_some() { "reported" } else { "unknown" }),
                    ("reasoning", if reasoning_raw.is_some() { "reported" } else { "unknown" }),
                    ("totalInput", if input_raw.is_some() { "reported" } else { "unknown" }),
                ]),
                formula_note,
                is_snapshot: false,
                cumulative_input: None,
                cumulative_cache_read: None,
                cumulative_output: None,
                cumulative_reasoning: None,
            });
            events.push(ev);
            if let Some(turn_usage) = as_obj(payload.get("turn_token_usage")) {
                let ti = parse_non_neg_int(turn_usage.get("input_tokens").or_else(|| turn_usage.get("input"))).value;
                let to = parse_non_neg_int(turn_usage.get("output_tokens").or_else(|| turn_usage.get("output"))).value;
                let mut snap = ParsedEventDraft::base(
                    1,
                    session_external_id.clone(),
                    "usage_snapshot",
                    occurred_at_utc,
                    time_basis,
                    "Codex 轮次累计对账快照（不参与请求加总）".to_string(),
                );
                snap.turn_external_id = turn_external_id.clone();
                snap.request_id = response_id.clone();
                snap.model = model.clone();
                snap.link_level = if response_id.is_some() {
                    "exact".to_string()
                } else {
                    "inferred".to_string()
                };
                snap.usage = Some(UsageDraft {
                    fact_key: format!(
                        "codex:turn_recon:{}:{}:{}",
                        session_external_id,
                        turn_external_id.clone().unwrap_or_else(|| ctx.offset.to_string()),
                        ctx.offset
                    ),
                    scope: "turn".to_string(),
                    mode: "cumulative".to_string(),
                    semantics: "includes_cache".to_string(),
                    counted: false,
                    model: model.clone(),
                    response_id: None,
                    input_raw: ti,
                    cache_read_raw: parse_non_neg_int(
                        turn_usage
                            .get("cached_input_tokens")
                            .or_else(|| turn_usage.get("cache_read_tokens")),
                    )
                    .value,
                    cache_write_raw: None,
                    uncached_derived: None,
                    output_raw: to,
                    reasoning_raw: parse_non_neg_int(turn_usage.get("reasoning_output_tokens")).value,
                    total_input_value: ti,
                    context_window_capacity: None,
                    quality_map: quality_map(&[
                        ("input", if ti.is_some() { "reported" } else { "unknown" }),
                        ("output", if to.is_some() { "reported" } else { "unknown" }),
                    ]),
                    formula_note: "turn_token_usage 仅用于对账，不参与请求累计".to_string(),
                    is_snapshot: false,
                    cumulative_input: None,
                    cumulative_cache_read: None,
                    cumulative_output: None,
                    cumulative_reasoning: None,
                });
                events.push(snap);
            }
            return ParseRecordResult { events, issues };
        }

        if record_type == "event_msg" || payload_type.as_deref() == Some("token_count") {
            let ev_type = payload_type.clone().unwrap_or_else(|| record_type.clone());
            if ev_type == "token_count" {
                let info_owned;
                let info = if let Some(map) = as_obj(payload.get("info")) {
                    map
                } else {
                    info_owned = payload.clone();
                    &info_owned
                };
                let last_usage = as_obj(info.get("last_token_usage"));
                let total_usage = as_obj(info.get("total_token_usage"));
                let response_id = str_or_null(payload.get("response_id"))
                    .or_else(|| str_or_null(info.get("response_id")))
                    .or_else(|| str_or_null(raw_map.get("response_id")));
                let ctx_cap = parse_non_neg_int(
                    info.get("model_context_window")
                        .or_else(|| payload.get("model_context_window")),
                )
                .value;
                let last_in = last_usage.and_then(|u| parse_non_neg_int(u.get("input_tokens").or_else(|| u.get("input"))).value);
                let last_cache = last_usage.and_then(|u| {
                    parse_non_neg_int(
                        u.get("cached_input_tokens")
                            .or_else(|| u.get("cache_read_input_tokens"))
                            .or_else(|| u.get("cache_read_tokens")),
                    )
                    .value
                });
                let last_out = last_usage.and_then(|u| parse_non_neg_int(u.get("output_tokens").or_else(|| u.get("output"))).value);
                let last_reason = last_usage.and_then(|u| {
                    parse_non_neg_int(u.get("reasoning_output_tokens").or_else(|| u.get("reasoning_tokens"))).value
                });
                let cum_in = total_usage.and_then(|u| parse_non_neg_int(u.get("input_tokens").or_else(|| u.get("input"))).value);
                let cum_cache = total_usage.and_then(|u| {
                    parse_non_neg_int(
                        u.get("cached_input_tokens")
                            .or_else(|| u.get("cache_read_input_tokens"))
                            .or_else(|| u.get("cache_read_tokens")),
                    )
                    .value
                });
                let cum_out = total_usage.and_then(|u| parse_non_neg_int(u.get("output_tokens").or_else(|| u.get("output"))).value);
                let cum_reason = total_usage.and_then(|u| {
                    parse_non_neg_int(u.get("reasoning_output_tokens").or_else(|| u.get("reasoning_tokens"))).value
                });
                let mut uncached = None;
                let mut uncached_q = "unknown";
                if let (Some(li), Some(lc)) = (last_in, last_cache) {
                    if lc <= li {
                        uncached = Some(li - lc);
                        uncached_q = "derived";
                    }
                }
                let fact_key = if let Some(resp) = response_id.as_ref() {
                    format!("codex:resp:{}:{}", session_external_id, resp)
                } else {
                    format!("codex:snap:{}:{}:{}", ctx.file_id, ctx.generation, ctx.offset)
                };
                let mut ev = ParsedEventDraft::base(
                    0,
                    session_external_id,
                    "usage_snapshot",
                    occurred_at_utc,
                    time_basis,
                    format!(
                        "Codex token_count 快照{}",
                        last_in.map(|v| format!(" · 最近输入 {}", v)).unwrap_or_default()
                    ),
                );
                ev.project_key = project_key;
                ev.turn_external_id = turn_external_id;
                ev.request_id = Some(response_id.clone().unwrap_or_else(|| format!("snap_{}", ctx.offset)));
                ev.model = model.clone();
                ev.quality = if last_in.is_some() || cum_in.is_some() {
                    "reported".to_string()
                } else {
                    "unknown".to_string()
                };
                ev.link_level = if response_id.is_some() {
                    "exact".to_string()
                } else {
                    "inferred".to_string()
                };
                ev.usage = Some(UsageDraft {
                    fact_key,
                    scope: "request".to_string(),
                    mode: if last_in.is_some() {
                        "delta".to_string()
                    } else {
                        "cumulative".to_string()
                    },
                    semantics: "includes_cache".to_string(),
                    counted: true,
                    model,
                    response_id,
                    input_raw: last_in,
                    cache_read_raw: last_cache,
                    cache_write_raw: None,
                    uncached_derived: uncached,
                    output_raw: last_out,
                    reasoning_raw: last_reason,
                    total_input_value: last_in,
                    context_window_capacity: ctx_cap,
                    quality_map: quality_map(&[
                        ("input", if last_in.is_some() { "reported" } else { "derived" }),
                        ("cacheRead", if last_cache.is_some() { "reported" } else { "derived" }),
                        ("uncached", uncached_q),
                        ("output", if last_out.is_some() { "reported" } else { "derived" }),
                        ("reasoning", if last_reason.is_some() { "reported" } else { "unknown" }),
                        ("totalInput", if last_in.is_some() { "reported" } else { "derived" }),
                    ]),
                    formula_note: if last_in.is_some() {
                        "event_msg/token_count (若同请求已有 token_usage_record 则仅对账)".to_string()
                    } else {
                        "event_msg/token_count 累计快照相邻差分（首条为基线）".to_string()
                    },
                    is_snapshot: true,
                    cumulative_input: cum_in,
                    cumulative_cache_read: cum_cache,
                    cumulative_output: cum_out,
                    cumulative_reasoning: cum_reason,
                });
                events.push(ev);
                return ParseRecordResult { events, issues };
            }
            if ev_type == "task_started" || ev_type == "turn_started" {
                let mut ev = ParsedEventDraft::base(
                    0,
                    session_external_id,
                    "turn_start",
                    occurred_at_utc,
                    time_basis,
                    "Codex 任务开始".to_string(),
                );
                ev.project_key = project_key;
                ev.turn_external_id = turn_external_id;
                ev.starts_new_turn = true;
                ev.turn_basis = Some("task_started".to_string());
                ev.model = model;
                ev.status = Some("running".to_string());
                events.push(ev);
                return ParseRecordResult { events, issues };
            }
            if ev_type == "task_complete" || ev_type == "turn_complete" {
                let raw_status = str_or_null(payload.get("status")).or_else(|| str_or_null(payload.get("reason")));
                let normalized_status = match raw_status.as_deref() {
                    Some("completed") | Some("success") => "success",
                    Some("cancelled") | Some("aborted") => "cancelled",
                    Some("failed") | Some("error") => "failure",
                    _ => "unknown",
                };
                let mut ev = ParsedEventDraft::base(
                    0,
                    session_external_id,
                    "turn_end",
                    occurred_at_utc,
                    time_basis,
                    format!("Codex 任务结束 ({})", normalized_status),
                );
                ev.project_key = project_key;
                ev.turn_external_id = turn_external_id;
                ev.ends_turn = true;
                ev.turn_status = Some(normalized_status.to_string());
                ev.model = model;
                ev.status = Some(normalized_status.to_string());
                ev.has_cancellation = normalized_status == "cancelled";
                events.push(ev);
                return ParseRecordResult { events, issues };
            }
            if ev_type == "compaction" || ev_type == "context_compacted" || ev_type == "compact" {
                let mut ev = ParsedEventDraft::base(
                    0,
                    session_external_id,
                    "compaction",
                    occurred_at_utc,
                    time_basis,
                    "上下文压缩事件（切分上下文对比区间）".to_string(),
                );
                ev.project_key = project_key;
                ev.turn_external_id = turn_external_id;
                ev.model = model;
                ev.has_compaction = true;
                events.push(ev);
                return ParseRecordResult { events, issues };
            }
            if ev_type == "turn_aborted" || ev_type == "cancelled" || ev_type == "task_cancelled" {
                let mut ev = ParsedEventDraft::base(
                    0,
                    session_external_id,
                    "cancellation",
                    occurred_at_utc,
                    time_basis,
                    "Codex 轮次取消".to_string(),
                );
                ev.project_key = project_key;
                ev.turn_external_id = turn_external_id;
                ev.ends_turn = true;
                ev.turn_status = Some("cancelled".to_string());
                ev.status = Some("cancelled".to_string());
                ev.has_cancellation = true;
                events.push(ev);
                return ParseRecordResult { events, issues };
            }
        }

        if record_type == "response_item"
            || payload_type.as_deref() == Some("message")
            || payload_type.as_deref() == Some("function_call")
            || payload_type.as_deref() == Some("custom_tool_call")
            || payload_type.as_deref() == Some("function_call_output")
            || payload_type.as_deref() == Some("custom_tool_call_output")
        {
            let item_type = payload_type
                .clone()
                .or_else(|| str_or_null(raw_map.get("item_type")))
                .unwrap_or_else(|| "message".to_string());
            if item_type == "message" {
                let role = str_or_null(payload.get("role"))
                    .or_else(|| str_or_null(raw_map.get("role")))
                    .unwrap_or_else(|| "assistant".to_string());
                let text = extract_text_from_unknown(
                    payload
                        .get("content")
                        .or_else(|| payload.get("message"))
                        .or_else(|| payload.get("text")),
                );
                let mut context_items = Vec::new();
                let is_env_wrapped = text.contains("<environment_context>") || text.contains("<user_info>");
                if role == "user" {
                    if is_env_wrapped {
                        let env_re = env_wrapper_re();
                        let env_combined = env_re
                            .map(|re| {
                                re.find_iter(&text)
                                    .map(|m| m.as_str().to_string())
                                    .collect::<Vec<_>>()
                                    .join("\n")
                            })
                            .unwrap_or_default();
                        let (chars, bytes, tokens) = estimate_tokens_approx(&env_combined);
                        if chars > 0 {
                            context_items.push(ContextItemDraft {
                                category: "app_environment".to_string(),
                                length_chars: chars,
                                length_bytes: bytes,
                                token_estimate: Some(tokens),
                                tokenizer_id: TOKENIZER_FALLBACK_ID.to_string(),
                                content_hash_input: env_combined,
                                item_name: None,
                                evidence_kind: Some("content".to_string()),
                                truncated: false,
                            });
                        }
                        let cleaned_user = env_re
                            .map(|re| re.replace_all(&text, "").trim().to_string())
                            .unwrap_or_else(|| text.clone());
                        if !cleaned_user.is_empty() {
                            let (chars, bytes, tokens) = estimate_tokens_approx(&cleaned_user);
                            context_items.push(ContextItemDraft {
                                category: "user_input".to_string(),
                                length_chars: chars,
                                length_bytes: bytes,
                                token_estimate: Some(tokens),
                                tokenizer_id: TOKENIZER_FALLBACK_ID.to_string(),
                                content_hash_input: cleaned_user,
                                item_name: None,
                                evidence_kind: Some("content".to_string()),
                                truncated: false,
                            });
                        }
                    } else if !text.is_empty() {
                        let (chars, bytes, tokens) = estimate_tokens_approx(&text);
                        context_items.push(ContextItemDraft {
                            category: "user_input".to_string(),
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
                } else if role == "assistant" {
                    if !text.is_empty() {
                        let (chars, bytes, tokens) = estimate_tokens_approx(&text);
                        context_items.push(ContextItemDraft {
                            category: "history_reply".to_string(),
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
                } else if !text.is_empty() {
                    let (chars, bytes, tokens) = estimate_tokens_approx(&text);
                    context_items.push(ContextItemDraft {
                        category: "base_instructions".to_string(),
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
                for sk in extract_skill_catalog_from_text(&text) {
                    context_items.push(ContextItemDraft {
                        category: "skill_catalog".to_string(),
                        length_chars: super::contract::js_string_len(&sk) as i64,
                        length_bytes: sk.len() as i64,
                        token_estimate: None,
                        tokenizer_id: TOKENIZER_FALLBACK_ID.to_string(),
                        content_hash_input: format!("skill_catalog:{}", sk),
                        item_name: Some(sk),
                        evidence_kind: Some("directory_only".to_string()),
                        truncated: false,
                    });
                }
                let kind = if role == "user" {
                    "user_message"
                } else if role == "assistant" {
                    "assistant_message"
                } else {
                    "system_message"
                };
                let mut ev = ParsedEventDraft::base(
                    0,
                    session_external_id,
                    kind,
                    occurred_at_utc,
                    time_basis,
                    format!(
                        "{} ({} 字符)",
                        if role == "user" {
                            "用户输入"
                        } else if role == "assistant" {
                            "助手回复"
                        } else {
                            "系统消息"
                        },
                        super::contract::js_string_len(&text)
                    ),
                );
                ev.project_key = project_key;
                ev.turn_external_id = turn_external_id.clone();
                ev.starts_new_turn = role == "user";
                ev.turn_basis = if role == "user" {
                    Some("user_message".to_string())
                } else {
                    None
                };
                ev.role = Some(role);
                ev.model = model;
                ev.status = str_or_null(payload.get("phase")).or_else(|| str_or_null(payload.get("status")));
                ev.link_level = if turn_external_id.is_some() {
                    "exact".to_string()
                } else {
                    "inferred".to_string()
                };
                ev.context_items = context_items;
                events.push(ev);
                return ParseRecordResult { events, issues };
            }
            if item_type == "additional_tools" || item_type == "tool_definitions" {
                let tools_arr = payload
                    .get("tools")
                    .and_then(|v| v.as_array())
                    .cloned()
                    .unwrap_or_default();
                let serialized = json_stringify(&Value::Array(tools_arr.clone()));
                let (chars, bytes, tokens) = estimate_tokens_approx(&serialized);
                let is_deferred = payload.get("deferred").and_then(|v| v.as_bool()).unwrap_or(false)
                    || payload.get("is_deferred").and_then(|v| v.as_bool()).unwrap_or(false);
                let mut ev = ParsedEventDraft::base(
                    0,
                    session_external_id,
                    "tool_definitions",
                    occurred_at_utc,
                    time_basis,
                    format!(
                        "{} ({} 项)",
                        if is_deferred { "延迟工具目录" } else { "工具定义声明" },
                        tools_arr.len()
                    ),
                );
                ev.project_key = project_key;
                ev.turn_external_id = turn_external_id;
                ev.model = model;
                ev.context_items = vec![ContextItemDraft {
                    category: if is_deferred {
                        "deferred_tool_catalog".to_string()
                    } else {
                        "tool_definitions".to_string()
                    },
                    length_chars: chars,
                    length_bytes: bytes,
                    token_estimate: Some(tokens),
                    tokenizer_id: TOKENIZER_FALLBACK_ID.to_string(),
                    content_hash_input: serialized,
                    item_name: None,
                    evidence_kind: Some("content".to_string()),
                    truncated: false,
                }];
                events.push(ev);
                return ParseRecordResult { events, issues };
            }
            if item_type == "function_call" || item_type == "custom_tool_call" {
                let raw_tool = str_or_null(payload.get("name"))
                    .or_else(|| str_or_null(payload.get("tool")))
                    .unwrap_or_else(|| "unknown_tool".to_string());
                let parsed_tool = parse_mcp_tool_name(&raw_tool);
                let call_id = str_or_null(payload.get("call_id")).or_else(|| str_or_null(payload.get("id")));
                let args_raw = payload
                    .get("arguments")
                    .or_else(|| payload.get("input"))
                    .or_else(|| payload.get("args"));
                let args_str = match args_raw {
                    Some(Value::String(s)) => s.clone(),
                    Some(v) => json_stringify(v),
                    None => String::new(),
                };
                let file_info = extract_file_and_range_from_args(&parsed_tool.0, args_raw);
                let mut context_items = Vec::new();
                if let Some(file_key) = file_info.0.clone() {
                    context_items.push(ContextItemDraft {
                        category: if file_info.2 {
                            "skill_body".to_string()
                        } else {
                            "tool_output".to_string()
                        },
                        length_chars: 0,
                        length_bytes: 0,
                        token_estimate: None,
                        tokenizer_id: TOKENIZER_FALLBACK_ID.to_string(),
                        content_hash_input: format!("file_ref:{}:{}", file_key, file_info.1.clone().unwrap_or_default()),
                        item_name: Some(if file_info.2 {
                            file_info.3.clone().unwrap_or(file_key)
                        } else {
                            file_key
                        }),
                        evidence_kind: Some("explicit_read".to_string()),
                        truncated: false,
                    });
                }
                let mut ev = ParsedEventDraft::base(
                    0,
                    session_external_id,
                    "tool_call",
                    occurred_at_utc,
                    time_basis,
                    format!(
                        "工具调用: {}{}",
                        parsed_tool.1.as_ref().map(|s| format!("{}/", s)).unwrap_or_default(),
                        parsed_tool.0
                    ),
                );
                ev.project_key = project_key;
                ev.turn_external_id = turn_external_id;
                ev.model = model;
                ev.status = Some("incomplete".to_string());
                ev.link_level = if call_id.is_some() {
                    "exact".to_string()
                } else {
                    "inferred".to_string()
                };
                ev.tool_call = Some(ToolCallDraft {
                    phase: "begin".to_string(),
                    call_id,
                    tool: parsed_tool.0.clone(),
                    server: parsed_tool.1.clone(),
                    is_mcp: parsed_tool.2,
                    status: "incomplete".to_string(),
                    result_length: None,
                    arg_fingerprint_input: Some(format!(
                        "{}:{}:{}",
                        parsed_tool.1.clone().unwrap_or_default(),
                        parsed_tool.0,
                        args_str
                    )),
                    result_fingerprint_input: None,
                    file_key: file_info.0,
                    range_key: file_info.1,
                    truncated: false,
                    duration_ms: None,
                });
                ev.context_items = context_items;
                events.push(ev);
                return ParseRecordResult { events, issues };
            }
            if item_type == "function_call_output" || item_type == "custom_tool_call_output" {
                let call_id = str_or_null(payload.get("call_id")).or_else(|| str_or_null(payload.get("id")));
                let raw_tool = str_or_null(payload.get("name"))
                    .or_else(|| str_or_null(payload.get("tool")))
                    .unwrap_or_default();
                let parsed_tool = if raw_tool.is_empty() {
                    ("".to_string(), None, false)
                } else {
                    parse_mcp_tool_name(&raw_tool)
                };
                let output_text = extract_text_from_unknown(
                    payload
                        .get("output")
                        .or_else(|| payload.get("result"))
                        .or_else(|| payload.get("content")),
                );
                let (chars, bytes, tokens) = estimate_tokens_approx(&output_text);
                let truncated = payload.get("truncated").and_then(|v| v.as_bool()).unwrap_or(false)
                    || payload.get("is_truncated").and_then(|v| v.as_bool()).unwrap_or(false);
                let explicit_error = payload.get("is_error").and_then(|v| v.as_bool()) == Some(true)
                    || payload.get("status").and_then(|v| v.as_str()) == Some("error")
                    || payload.get("status").and_then(|v| v.as_str()) == Some("failed")
                    || payload.get("exit_code").and_then(|v| v.as_i64()).map(|c| c != 0).unwrap_or(false);
                let explicit_cancel = payload.get("status").and_then(|v| v.as_str()) == Some("cancelled")
                    || payload.get("status").and_then(|v| v.as_str()) == Some("aborted");
                let explicit_ok = payload.get("is_error").and_then(|v| v.as_bool()) == Some(false)
                    || payload.get("status").and_then(|v| v.as_str()) == Some("ok")
                    || payload.get("status").and_then(|v| v.as_str()) == Some("success")
                    || payload.get("exit_code").and_then(|v| v.as_i64()) == Some(0)
                    || (!explicit_error
                        && !explicit_cancel
                        && payload.get("status").and_then(|v| v.as_str()) != Some("unknown"));
                let status = if explicit_cancel {
                    "cancelled"
                } else if explicit_error {
                    "failure"
                } else if explicit_ok {
                    "success"
                } else {
                    "unknown"
                };
                let mut ev = ParsedEventDraft::base(
                    0,
                    session_external_id,
                    "tool_result",
                    occurred_at_utc,
                    time_basis,
                    format!(
                        "工具返回{} ({} B · {})",
                        if parsed_tool.0.is_empty() {
                            String::new()
                        } else {
                            format!(": {}", parsed_tool.0)
                        },
                        bytes,
                        status
                    ),
                );
                ev.project_key = project_key;
                ev.turn_external_id = turn_external_id;
                ev.model = model;
                ev.status = Some(status.to_string());
                ev.truncated = truncated;
                ev.link_level = if call_id.is_some() {
                    "exact".to_string()
                } else {
                    "unlinked".to_string()
                };
                ev.tool_call = Some(ToolCallDraft {
                    phase: "end".to_string(),
                    call_id,
                    tool: if parsed_tool.0.is_empty() {
                        "unknown_tool".to_string()
                    } else {
                        parsed_tool.0
                    },
                    server: parsed_tool.1,
                    is_mcp: parsed_tool.2,
                    status: status.to_string(),
                    result_length: Some(bytes),
                    arg_fingerprint_input: None,
                    result_fingerprint_input: Some(output_text.clone()),
                    file_key: None,
                    range_key: None,
                    truncated,
                    duration_ms: parse_non_neg_int(payload.get("duration_ms")).value,
                });
                if bytes > 0 {
                    ev.context_items = vec![ContextItemDraft {
                        category: "tool_output".to_string(),
                        length_chars: chars,
                        length_bytes: bytes,
                        token_estimate: Some(tokens),
                        tokenizer_id: TOKENIZER_FALLBACK_ID.to_string(),
                        content_hash_input: output_text,
                        item_name: None,
                        evidence_kind: Some(if status == "failure" {
                            "error".to_string()
                        } else {
                            "content".to_string()
                        }),
                        truncated,
                    }];
                }
                events.push(ev);
                return ParseRecordResult { events, issues };
            }
        }

        if record_type == "compaction" || record_type == "context_compacted" {
            let mut ev = ParsedEventDraft::base(
                0,
                session_external_id,
                "compaction",
                occurred_at_utc,
                time_basis,
                "上下文压缩事件".to_string(),
            );
            ev.project_key = project_key;
            ev.turn_external_id = turn_external_id;
            ev.model = model;
            ev.has_compaction = true;
            events.push(ev);
            return ParseRecordResult { events, issues };
        }

        ParseRecordResult { events, issues }
    }
}

use agentlens_lib::{db, ingest, insights, metrics, sessions};
use rusqlite::{Connection, OpenFlags};
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;
use uuid::Uuid;

const SPEC_91_INPUT: i64 = 131492;
const SPEC_91_CACHE: i64 = 122468;
const SPEC_91_UNCACHED: i64 = 9024;
const SPEC_91_OUTPUT: i64 = 1235;
const SPEC_91_LATEST_INPUT: i64 = 20398;
const SPEC_91_DELTA: i64 = 652;
const SPEC_91_REQUESTS: i64 = 7;

const CAPABILITIES_JSON: &str = r#"{"historyAndIncremental":"available","turnsAndRequests":"available","usageMetrics":"available","toolsAndMcp":"available","contextWindow":"partial","skillsAndFiles":"partial","notes":[]}"#;

struct Spec91Call {
    response_id: &'static str,
    input: i64,
    cache_read: i64,
    output: i64,
    timestamp: &'static str,
}

const SPEC_91_CALLS: &[Spec91Call] = &[
    Spec91Call {
        response_id: "resp_01",
        input: 16980,
        cache_read: 11392,
        output: 108,
        timestamp: "2026-12-22T10:00:01.000Z",
    },
    Spec91Call {
        response_id: "resp_02",
        input: 17740,
        cache_read: 16977,
        output: 99,
        timestamp: "2026-12-22T10:00:10.000Z",
    },
    Spec91Call {
        response_id: "resp_03",
        input: 17888,
        cache_read: 17737,
        output: 109,
        timestamp: "2026-12-22T10:00:20.000Z",
    },
    Spec91Call {
        response_id: "resp_04",
        input: 18765,
        cache_read: 17885,
        output: 169,
        timestamp: "2026-12-22T10:00:30.000Z",
    },
    Spec91Call {
        response_id: "resp_05",
        input: 19523,
        cache_read: 18762,
        output: 171,
        timestamp: "2026-12-22T10:00:40.000Z",
    },
    Spec91Call {
        response_id: "resp_06",
        input: 20198,
        cache_read: 19520,
        output: 38,
        timestamp: "2026-12-22T10:00:50.000Z",
    },
    Spec91Call {
        response_id: "resp_07",
        input: 20398,
        cache_read: 20195,
        output: 541,
        timestamp: "2026-12-22T10:01:00.000Z",
    },
];

struct TempWorkspace {
    root: PathBuf,
    db_path: PathBuf,
}

impl TempWorkspace {
    fn create(prefix: &str) -> Self {
        let root = std::env::temp_dir().join(format!("agentlens-{prefix}-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).expect("create temp workspace");
        let db_path = root.join("agentlens.db");
        Self { root, db_path }
    }
}

impl Drop for TempWorkspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn now_utc() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

fn adapter_version(agent: &str) -> &'static str {
    match agent {
        "codex" => "codex-v1.0.0",
        "cursor" => "cursor-v1.1.0",
        "antigravity" => "antigravity-v1.1.0",
        _ => "unknown",
    }
}

fn insert_source(conn: &Connection, source_id: &str, agent: &str, root_alias: &str, real_root: &Path) {
    conn.execute(
        "INSERT INTO sources
         (id, agent, root_alias, adapter_version, capabilities_json, state, scan_range_mode, scan_since_utc, created_utc)
         VALUES (?1, ?2, ?3, ?4, ?5, 'active', 'all', NULL, ?6)",
        rusqlite::params![
            source_id,
            agent,
            root_alias,
            adapter_version(agent),
            CAPABILITIES_JSON,
            now_utc()
        ],
    )
    .expect("insert sources");
    conn.execute(
        "INSERT INTO source_paths (source_id, real_root_path) VALUES (?1, ?2)",
        rusqlite::params![source_id, real_root.to_string_lossy().as_ref()],
    )
    .expect("insert source_paths");
}

fn scan_source(conn: &mut Connection, source_id: &str, rebuild: bool) -> Value {
    ingest::scan(conn, source_id, rebuild, &mut |_scanned, _bytes, _errors| true).expect("ingest::scan")
}

fn json_get<'a>(value: &'a Value, camel: &str, snake: &str) -> Option<&'a Value> {
    value.get(camel).or_else(|| value.get(snake))
}

fn json_i64(value: &Value, camel: &str, snake: &str) -> Option<i64> {
    json_get(value, camel, snake).and_then(Value::as_i64)
}

fn json_f64(value: &Value, camel: &str, snake: &str) -> Option<f64> {
    json_get(value, camel, snake).and_then(Value::as_f64)
}

fn json_str<'a>(value: &'a Value, camel: &str, snake: &str) -> Option<&'a str> {
    json_get(value, camel, snake).and_then(Value::as_str)
}

fn json_bool(value: &Value, camel: &str, snake: &str) -> Option<bool> {
    json_get(value, camel, snake).and_then(Value::as_bool)
}

fn json_array<'a>(value: &'a Value, camel: &str, snake: &str) -> &'a [Value] {
    json_get(value, camel, snake)
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[])
}

fn metric_value(slice: &Value, camel: &str, snake: &str) -> Option<i64> {
    json_get(slice, camel, snake).and_then(|metric| json_i64(metric, "value", "value"))
}

fn metric_f64(slice: &Value, camel: &str, snake: &str) -> Option<f64> {
    json_get(slice, camel, snake).and_then(|metric| json_f64(metric, "value", "value"))
}

fn query_overview(conn: &mut Connection, filter: Value) -> Value {
    metrics::handle(conn, "query_overview", &json!({ "filter": filter })).expect("query_overview")
}

fn query_usage(conn: &mut Connection, filter: Value) -> Value {
    metrics::handle(
        conn,
        "query_usage",
        &json!({
            "filter": filter,
            "granularity": "day",
            "groupBy": "agent"
        }),
    )
    .expect("query_usage")
}

fn list_sessions(conn: &mut Connection, filter: Value) -> Value {
    sessions::handle(
        conn,
        "list_sessions",
        &json!({
            "filter": filter,
            "limit": 200
        }),
    )
    .expect("list_sessions")
}

fn session_timeline(conn: &mut Connection, session_id: &str) -> Value {
    sessions::handle(conn, "get_session_timeline", &json!({ "sessionId": session_id })).expect("get_session_timeline")
}

fn compare_context(conn: &mut Connection, session_id: &str, from_event_id: &str, to_event_id: &str) -> Value {
    sessions::handle(
        conn,
        "compare_context",
        &json!({
            "sessionId": session_id,
            "fromEventId": from_event_id,
            "toEventId": to_event_id
        }),
    )
    .expect("compare_context")
}

fn query_tools(conn: &mut Connection, filter: Value) -> Value {
    insights::handle(conn, "query_tools_and_skills", &json!({ "filter": filter })).expect("query_tools_and_skills")
}

fn query_diagnostics(conn: &mut Connection, source_id: Option<&str>) -> Value {
    let payload = match source_id {
        Some(id) => json!({ "sourceId": id }),
        None => json!({}),
    };
    insights::handle(conn, "query_diagnostics", &payload).expect("query_diagnostics")
}

fn read_evidence(conn: &mut Connection, event_id: &str, load_preview: bool) -> Value {
    insights::handle(
        conn,
        "read_evidence",
        &json!({
            "eventId": event_id,
            "loadPreview": load_preview,
            "previewBytes": 4096
        }),
    )
    .expect("read_evidence")
}

fn export_report(conn: &mut Connection, format: &str, target_path: &Path) -> Value {
    export_report_with(conn, format, target_path, json!({}), None)
}

fn export_report_with(
    conn: &mut Connection,
    format: &str,
    target_path: &Path,
    filter: Value,
    report_kind: Option<&str>,
) -> Value {
    let mut payload = json!({
        "filter": filter,
        "format": format,
        "targetPath": target_path.to_string_lossy()
    });
    if let Some(kind) = report_kind {
        payload["reportKind"] = json!(kind);
    }
    insights::handle(conn, "export_report", &payload).expect("export_report")
}

fn daily_day_map(days: &[Value]) -> Vec<(String, i64, i64, i64, i64)> {
    days.iter()
        .map(|day| {
            (
                json_str(day, "date", "date").unwrap_or("").to_string(),
                json_i64(day, "input", "input").unwrap_or(-1),
                json_i64(day, "output", "output").unwrap_or(-1),
                json_i64(day, "total", "total").unwrap_or(-1),
                json_i64(day, "recordCount", "record_count").unwrap_or(-1),
            )
        })
        .collect()
}

fn parse_daily_csv(text: &str) -> Vec<(String, i64, i64, i64, i64)> {
    let mut rows = Vec::new();
    for (index, line) in text.lines().enumerate() {
        if index == 0 || line.trim().is_empty() {
            continue;
        }
        let cells: Vec<&str> = line.split(',').collect();
        assert!(cells.len() >= 5, "daily csv row should have 5 columns");
        rows.push((
            cells[0].to_string(),
            cells[1].parse::<i64>().unwrap_or(-1),
            cells[2].parse::<i64>().unwrap_or(-1),
            cells[3].parse::<i64>().unwrap_or(-1),
            cells[4].parse::<i64>().unwrap_or(-1),
        ));
    }
    rows
}

fn shanghai_local_day_filter(date: &str) -> Value {
    let day = chrono::NaiveDate::parse_from_str(date, "%Y-%m-%d").expect("shanghai day");
    let prev = day - chrono::Duration::days(1);
    json!({
        "timezone": "Asia/Shanghai",
        "startUtc": format!("{prev}T16:00:00.000Z"),
        "endUtc": format!("{day}T16:00:00.000Z")
    })
}

fn sum_screen_tool_calls(tools: &Value) -> i64 {
    let mut total = 0;
    for row in json_array(tools, "mcpTools", "mcp_tools") {
        total += json_i64(row, "totalCalls", "total_calls").unwrap_or(0);
    }
    for row in json_array(tools, "shellAndBuiltinTools", "shell_and_builtin_tools") {
        total += json_i64(row, "totalCalls", "total_calls").unwrap_or(0);
    }
    total
}

fn sum_exported_tool_calls(rows: &[Value]) -> i64 {
    rows.iter()
        .map(|row| json_i64(row, "total_calls", "totalCalls").unwrap_or(0))
        .sum()
}

fn find_source_slice<'a>(overview: &'a Value, agent: &str) -> &'a Value {
    json_array(overview, "bySource", "by_source")
        .iter()
        .find(|slice| json_str(slice, "agent", "agent") == Some(agent))
        .unwrap_or_else(|| panic!("missing overview slice for {agent}"))
}

fn first_session_id(list: &Value) -> String {
    json_array(list, "items", "items")
        .first()
        .and_then(|item| json_str(item, "id", "id"))
        .expect("session id")
        .to_string()
}

fn count_timeline_events(timeline: &Value) -> i64 {
    let mut total = json_array(timeline, "unassignedEvents", "unassigned_events").len() as i64;
    for turn in json_array(timeline, "turns", "turns") {
        total += json_array(turn, "events", "events").len() as i64;
    }
    total
}

fn sql_count(conn: &Connection, sql: &str) -> i64 {
    conn.query_row(sql, [], |row| row.get(0)).unwrap_or(0)
}

fn sql_count_for_source(conn: &Connection, sql: &str, source_id: &str) -> i64 {
    conn.query_row(sql, [source_id], |row| row.get(0)).unwrap_or(0)
}

fn dump_table(conn: &Connection, sql: &str) -> String {
    let mut stmt = conn.prepare(sql).expect("prepare dump");
    let column_count = stmt.column_count();
    let rows = stmt
        .query_map([], |row| {
            let mut values = Vec::new();
            for idx in 0..column_count {
                let value: rusqlite::types::Value = row.get(idx)?;
                values.push(format!("{value:?}"));
            }
            Ok(values.join("|"))
        })
        .expect("query dump");
    let mut out = String::new();
    for row in rows {
        out.push_str(&row.expect("dump row"));
        out.push('\n');
    }
    out
}

fn write_file(path: &Path, contents: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create parent");
    }
    fs::write(path, contents).expect("write fixture");
}

fn build_codex_spec91_jsonl(session_id: &str, include_snapshots: bool, include_duplicate: bool, trailing_newline: bool) -> String {
    let mut lines: Vec<String> = Vec::new();
    lines.push(
        json!({
            "type": "session_meta",
            "timestamp": "2026-12-22T10:00:00.000Z",
            "payload": {
                "id": session_id,
                "cwd": "C:\\Users\\synthetic_dev\\workspace\\demo-app",
                "model": "gpt-5-codex",
                "instructions": "Synthetic base instructions for AgentLens parity."
            }
        })
        .to_string(),
    );
    lines.push(
        json!({
            "type": "turn_context",
            "timestamp": "2026-12-22T10:00:00.500Z",
            "payload": {
                "session_id": session_id,
                "turn_id": "turn_01",
                "model": "gpt-5-codex"
            }
        })
        .to_string(),
    );
    let mut cum_input = 0;
    let mut cum_cache = 0;
    let mut cum_output = 0;
    for call in SPEC_91_CALLS {
        cum_input += call.input;
        cum_cache += call.cache_read;
        cum_output += call.output;
        lines.push(
            json!({
                "type": "token_usage_record",
                "timestamp": call.timestamp,
                "payload": {
                    "session_id": session_id,
                    "turn_id": "turn_01",
                    "response_id": call.response_id,
                    "model": "gpt-5-codex",
                    "model_context_window": 200000,
                    "usage": {
                        "input_tokens": call.input,
                        "cached_input_tokens": call.cache_read,
                        "output_tokens": call.output
                    }
                }
            })
            .to_string(),
        );
        if include_snapshots {
            lines.push(
                json!({
                    "type": "event_msg",
                    "timestamp": call.timestamp,
                    "payload": {
                        "type": "token_count",
                        "session_id": session_id,
                        "turn_id": "turn_01",
                        "response_id": call.response_id,
                        "model": "gpt-5-codex",
                        "info": {
                            "model_context_window": 200000,
                            "last_token_usage": {
                                "input_tokens": call.input,
                                "cached_input_tokens": call.cache_read,
                                "output_tokens": call.output
                            },
                            "total_token_usage": {
                                "input_tokens": cum_input,
                                "cached_input_tokens": cum_cache,
                                "output_tokens": cum_output
                            }
                        }
                    }
                })
                .to_string(),
            );
        }
    }
    if include_duplicate {
        let dup = &SPEC_91_CALLS[0];
        lines.push(
            json!({
                "type": "token_usage_record",
                "timestamp": dup.timestamp,
                "payload": {
                    "session_id": session_id,
                    "turn_id": "turn_01",
                    "response_id": dup.response_id,
                    "model": "gpt-5-codex",
                    "usage": {
                        "input_tokens": dup.input,
                        "cached_input_tokens": dup.cache_read,
                        "output_tokens": dup.output
                    }
                }
            })
            .to_string(),
        );
    }
    let mut body = lines.join("\n");
    if trailing_newline {
        body.push('\n');
    }
    body
}

fn build_codex_spec91_prefix(session_id: &str, call_count: usize) -> String {
    let mut lines: Vec<String> = Vec::new();
    lines.push(
        json!({
            "type": "session_meta",
            "timestamp": "2026-12-22T10:00:00.000Z",
            "payload": {
                "id": session_id,
                "cwd": "C:\\Users\\synthetic_dev\\workspace\\demo-app",
                "model": "gpt-5-codex"
            }
        })
        .to_string(),
    );
    lines.push(
        json!({
            "type": "turn_context",
            "timestamp": "2026-12-22T10:00:00.500Z",
            "payload": {
                "session_id": session_id,
                "turn_id": "turn_01",
                "model": "gpt-5-codex"
            }
        })
        .to_string(),
    );
    for call in SPEC_91_CALLS.iter().take(call_count) {
        lines.push(
            json!({
                "type": "token_usage_record",
                "timestamp": call.timestamp,
                "payload": {
                    "session_id": session_id,
                    "turn_id": "turn_01",
                    "response_id": call.response_id,
                    "model": "gpt-5-codex",
                    "usage": {
                        "input_tokens": call.input,
                        "cached_input_tokens": call.cache_read,
                        "output_tokens": call.output
                    }
                }
            })
            .to_string(),
        );
    }
    let mut body = lines.join("\n");
    body.push('\n');
    body
}

fn build_codex_spec91_suffix(session_id: &str, from_index: usize) -> String {
    let mut lines: Vec<String> = Vec::new();
    for call in SPEC_91_CALLS.iter().skip(from_index) {
        lines.push(
            json!({
                "type": "token_usage_record",
                "timestamp": call.timestamp,
                "payload": {
                    "session_id": session_id,
                    "turn_id": "turn_01",
                    "response_id": call.response_id,
                    "model": "gpt-5-codex",
                    "usage": {
                        "input_tokens": call.input,
                        "cached_input_tokens": call.cache_read,
                        "output_tokens": call.output
                    }
                }
            })
            .to_string(),
        );
    }
    let mut body = lines.join("\n");
    body.push('\n');
    body
}

fn build_cursor_at03_jsonl(trailing_newline: bool) -> String {
    let lines = [
        json!({ "role": "user", "message": "请检查合成样本结构" }).to_string(),
        json!({ "role": "assistant", "message": "第一段助手输出" }).to_string(),
        json!({ "role": "assistant", "message": [{ "type": "text", "text": "第二段助手输出" }] }).to_string(),
        json!({ "role": "assistant", "message": { "content": "第三段助手输出" } }).to_string(),
        json!({ "type": "turn_ended" }).to_string(),
    ];
    let mut body = lines.join("\n");
    if trailing_newline {
        body.push('\n');
    }
    body
}

fn build_cursor_cli_result_jsonl() -> String {
    format!(
        "{}\n",
        json!({
            "type": "result",
            "session_id": "cursor_cli_s1",
            "request_id": "cli_req_01",
            "model": "claude-sonnet-4",
            "timestamp": "2026-12-22T11:00:00.000Z",
            "usage": {
                "inputTokens": 1200,
                "outputTokens": 350,
                "cacheReadTokens": 8000,
                "cacheWriteTokens": 450
            }
        })
    )
}

fn build_antigravity_at04_jsonl() -> String {
    let lines = [
        json!({
            "type": "USER_INPUT",
            "conversationId": "ag_conv_at04",
            "step_index": 1,
            "created_at": "2026-12-22T12:00:00.000Z",
            "content": "请分析模块依赖"
        })
        .to_string(),
        json!({
            "type": "PLANNER_RESPONSE",
            "conversationId": "ag_conv_at04",
            "step_index": 2,
            "created_at": "2026-12-22T12:00:02.000Z",
            "status": "COMPLETED",
            "model": "gemini-2.5-pro",
            "input_tokens": 100,
            "cache_read_tokens": 500,
            "output_tokens": 20,
            "response": "合成规划输出"
        })
        .to_string(),
        json!({
            "type": "CHECKPOINT",
            "conversationId": "ag_conv_at04",
            "step_index": 2,
            "created_at": "2026-12-22T12:00:03.000Z",
            "status": "COMPLETED",
            "model": "gemini-2.5-pro",
            "input_tokens": 100,
            "cache_read_tokens": 500,
            "output_tokens": 20
        })
        .to_string(),
    ];
    format!("{}\n", lines.join("\n"))
}

fn assert_spec91_overview(overview: &Value) {
    let codex = find_source_slice(overview, "codex");
    assert_eq!(json_i64(codex, "confirmedRequests", "confirmed_requests"), Some(SPEC_91_REQUESTS));
    assert_eq!(metric_value(codex, "totalInput", "total_input"), Some(SPEC_91_INPUT));
    assert_eq!(metric_value(codex, "cacheRead", "cache_read"), Some(SPEC_91_CACHE));
    assert_eq!(metric_value(codex, "uncachedInput", "uncached_input"), Some(SPEC_91_UNCACHED));
    assert_eq!(metric_value(codex, "output", "output"), Some(SPEC_91_OUTPUT));
    let total_input = metric_value(codex, "totalInput", "total_input").unwrap_or(0);
    let output = metric_value(codex, "output", "output").unwrap_or(0);
    assert_eq!(total_input + output, 132727);
    let hit_rate = metric_f64(codex, "cacheHitRate", "cache_hit_rate").expect("cache hit rate");
    assert!((hit_rate - (SPEC_91_CACHE as f64 / SPEC_91_INPUT as f64)).abs() < 1e-6);
}

#[test]
fn spec91_codex_totals_snapshots_duplicate_and_restart_replay() {
    let ws = TempWorkspace::create("spec91");
    let codex_dir = ws.root.join("codex");
    fs::create_dir_all(&codex_dir).expect("codex dir");
    write_file(
        &codex_dir.join("rollout-spec91.jsonl"),
        &build_codex_spec91_jsonl("codex_spec91_session", true, true, true),
    );
    let source_id = format!("src_{}", Uuid::new_v4());
    {
        let mut conn = db::open(&ws.db_path).expect("open db");
        insert_source(&conn, &source_id, "codex", "CODEX · synthetic", &codex_dir);
        scan_source(&mut conn, &source_id, false);
    }
    let mut conn = db::open(&ws.db_path).expect("reopen db");
    scan_source(&mut conn, &source_id, false);
    let overview = query_overview(&mut conn, json!({}));
    assert_spec91_overview(&overview);
    let sessions_page = list_sessions(&mut conn, json!({}));
    assert_eq!(json_i64(&sessions_page, "totalCount", "total_count"), Some(1));
    let session = &json_array(&sessions_page, "items", "items")[0];
    assert_eq!(json_i64(session, "latestRequestInput", "latest_request_input"), Some(SPEC_91_LATEST_INPUT));
    let timeline = session_timeline(&mut conn, json_str(session, "id", "id").unwrap());
    assert_eq!(json_array(&timeline, "comparableRequests", "comparable_requests").len(), 7);
    let comparable = json_array(&timeline, "comparableRequests", "comparable_requests");
    let from_event_id = json_str(&comparable[0], "eventId", "event_id").unwrap();
    let to_event_id = json_str(&comparable[1], "eventId", "event_id").unwrap();
    let comparison = compare_context(
        &mut conn,
        json_str(session, "id", "id").unwrap(),
        from_event_id,
        to_event_id,
    );
    assert_eq!(json_bool(&comparison, "comparable", "comparable"), Some(true));
    assert_eq!(metric_value(&comparison, "netDeltaReference", "net_delta_reference"), Some(SPEC_91_DELTA));
}

#[test]
fn three_platform_ingest_keeps_unselected_unread_and_preserves_semantics() {
    let ws = TempWorkspace::create("three");
    let nonce = Uuid::new_v4();
    let codex_dir = ws.root.join(format!("codex-{nonce}"));
    let cursor_root = ws.root.join(format!("cursor-{nonce}"));
    let cursor_dir = cursor_root.join("projA").join("agent-transcripts");
    let ag_root = ws.root.join(format!("brain-{nonce}"));
    let ag_logs = ag_root.join("ag_conv_at04").join(".system_generated").join("logs");
    let unselected = ws.root.join(format!("unselected-{nonce}"));
    fs::create_dir_all(&codex_dir).unwrap();
    fs::create_dir_all(&cursor_dir).unwrap();
    fs::create_dir_all(&ag_logs).unwrap();
    fs::create_dir_all(&unselected).unwrap();
    write_file(
        &codex_dir.join("rollout-1.jsonl"),
        &build_codex_spec91_jsonl("codex_three_session", false, false, true),
    );
    write_file(&cursor_dir.join("t1.jsonl"), &build_cursor_at03_jsonl(true));
    write_file(&cursor_dir.join("cli-result.jsonl"), &build_cursor_cli_result_jsonl());
    write_file(&ag_logs.join("transcript.jsonl"), &build_antigravity_at04_jsonl());
    write_file(
        &unselected.join("rollout-secret.jsonl"),
        &build_codex_spec91_jsonl("MUST_NEVER_BE_READ", false, false, true),
    );
    let mut conn = db::open(&ws.db_path).expect("open db");
    let codex_id = format!("src_{}", Uuid::new_v4());
    let cursor_id = format!("src_{}", Uuid::new_v4());
    let ag_id = format!("src_{}", Uuid::new_v4());
    insert_source(&conn, &codex_id, "codex", "CODEX · synthetic", &codex_dir);
    insert_source(&conn, &cursor_id, "cursor", "CURSOR · synthetic", &cursor_root);
    insert_source(&conn, &ag_id, "antigravity", "ANTIGRAVITY · synthetic", &ag_root);
    scan_source(&mut conn, &codex_id, false);
    scan_source(&mut conn, &cursor_id, false);
    scan_source(&mut conn, &ag_id, false);
    let overview = query_overview(&mut conn, json!({}));
    assert_eq!(json_i64(&overview, "totalSourceCount", "total_source_count"), Some(3));
    assert_eq!(json_i64(find_source_slice(&overview, "codex"), "sessionCount", "session_count"), Some(1));
    assert_eq!(json_i64(find_source_slice(&overview, "antigravity"), "sessionCount", "session_count"), Some(1));
    assert!(json_i64(find_source_slice(&overview, "cursor"), "sessionCount", "session_count").unwrap_or(0) >= 1);
    let all_sessions = list_sessions(&mut conn, json!({}));
    assert!(!json_array(&all_sessions, "items", "items")
        .iter()
        .any(|item| json_str(item, "externalId", "external_id") == Some("MUST_NEVER_BE_READ")));
    let undated = list_sessions(&mut conn, json!({ "undatedOnly": true }));
    assert_eq!(json_array(&undated, "items", "items").len(), 1);
    let cursor_session = &json_array(&undated, "items", "items")[0];
    assert_eq!(json_i64(cursor_session, "turnsCount", "turns_count"), Some(1));
    assert!(json_get(cursor_session, "confirmedRequests", "confirmed_requests").unwrap().is_null());
    assert!(json_get(cursor_session, "startUtc", "start_utc").unwrap().is_null());
    assert!(json_get(cursor_session, "durationMs", "duration_ms").unwrap().is_null());
    assert!(json_get(cursor_session, "knownTotalInput", "known_total_input").unwrap().is_null());
    let cursor_timeline = session_timeline(&mut conn, json_str(cursor_session, "id", "id").unwrap());
    let turns = json_array(&cursor_timeline, "turns", "turns");
    assert_eq!(turns.len(), 1);
    let events = json_array(&turns[0], "events", "events");
    assert_eq!(events.len(), 5);
    assert_eq!(json_str(&events[0], "kind", "kind"), Some("user_message"));
    assert_eq!(json_str(&events[4], "kind", "kind"), Some("turn_end"));
    let cursor_usage = query_usage(&mut conn, json!({ "agent": "cursor" }));
    let cli_rows = json_array(&cursor_usage, "cursorCliSeparateRecords", "cursor_cli_separate_records");
    assert_eq!(cli_rows.len(), 1);
    assert_eq!(json_i64(&cli_rows[0], "inputTokens", "input_tokens"), Some(1200));
    assert_eq!(json_i64(&cli_rows[0], "outputTokens", "output_tokens"), Some(350));
    assert_eq!(json_i64(&cli_rows[0], "cacheReadTokens", "cache_read_tokens"), Some(8000));
    assert_eq!(json_i64(&cli_rows[0], "cacheWriteTokens", "cache_write_tokens"), Some(450));
    let cursor_row = json_array(&cursor_usage, "rows", "rows")
        .iter()
        .find(|row| json_str(row, "agent", "agent") == Some("cursor"))
        .expect("cursor usage row");
    assert!(metric_value(cursor_row, "totalInput", "total_input").is_none());
    assert!(metric_value(cursor_row, "uncached", "uncached").is_none());
    let ag_usage = query_usage(&mut conn, json!({ "agent": "antigravity" }));
    let raw_steps = json_array(&ag_usage, "antigravityRawSteps", "antigravity_raw_steps");
    assert_eq!(raw_steps.len(), 2);
    let planner = raw_steps
        .iter()
        .find(|step| json_str(step, "kind", "kind") == Some("planner_response"))
        .expect("planner step");
    let checkpoint = raw_steps
        .iter()
        .find(|step| json_str(step, "kind", "kind") == Some("checkpoint"))
        .expect("checkpoint step");
    assert_eq!(json_i64(planner, "inputRaw", "input_raw"), Some(100));
    assert_eq!(json_i64(planner, "cacheReadRaw", "cache_read_raw"), Some(500));
    assert_eq!(json_i64(planner, "outputRaw", "output_raw"), Some(20));
    assert_eq!(json_bool(planner, "counted", "counted"), Some(true));
    assert_eq!(json_bool(checkpoint, "counted", "counted"), Some(false));
    let ag_slice = find_source_slice(&overview, "antigravity");
    assert!(metric_value(ag_slice, "totalInput", "total_input").is_none());
    assert!(metric_value(ag_slice, "uncachedInput", "uncached_input").is_none());
    assert!(metric_f64(ag_slice, "cacheHitRate", "cache_hit_rate").is_none());
    let mixed = query_overview(&mut conn, json!({}));
    assert_eq!(json_i64(json_get(&mixed, "verifiableInputSummary", "verifiable_input_summary").unwrap(), "value", "value"), Some(SPEC_91_INPUT));
    let included = json_array(
        json_get(&mixed, "verifiableInputSummary", "verifiable_input_summary").unwrap(),
        "includedAgents",
        "included_agents",
    );
    assert!(included.iter().any(|agent| agent.as_str() == Some("codex")));
    let cache_summary = json_get(&mixed, "cacheHitSummary", "cache_hit_summary").unwrap();
    let mixed_rate = json_f64(cache_summary, "rate", "rate").expect("mixed cache rate");
    assert!((mixed_rate - (SPEC_91_CACHE as f64 / SPEC_91_INPUT as f64)).abs() < 1e-6);
    assert_eq!(json_i64(cache_summary, "sampleCount", "sample_count"), Some(SPEC_91_REQUESTS));
}

#[test]
fn incremental_append_counts_new_codex_records_once() {
    let ws = TempWorkspace::create("incr");
    let codex_dir = ws.root.join(format!("codex-{}", Uuid::new_v4()));
    fs::create_dir_all(&codex_dir).unwrap();
    let log_path = codex_dir.join("rollout-incr.jsonl");
    write_file(&log_path, &build_codex_spec91_prefix("codex_incr_session", 3));
    let mut conn = db::open(&ws.db_path).expect("open db");
    let source_id = format!("src_{}", Uuid::new_v4());
    insert_source(&conn, &source_id, "codex", "CODEX · incr", &codex_dir);
    scan_source(&mut conn, &source_id, false);
    let first = query_overview(&mut conn, json!({}));
    assert_eq!(
        json_i64(find_source_slice(&first, "codex"), "confirmedRequests", "confirmed_requests"),
        Some(3)
    );
    let mut existing = fs::read_to_string(&log_path).unwrap();
    existing.push_str(&build_codex_spec91_suffix("codex_incr_session", 3));
    fs::write(&log_path, existing).unwrap();
    scan_source(&mut conn, &source_id, false);
    let second = query_overview(&mut conn, json!({}));
    assert_spec91_overview(&second);
    scan_source(&mut conn, &source_id, false);
    let third = query_overview(&mut conn, json!({}));
    assert_spec91_overview(&third);
}

#[test]
fn trailing_line_without_newline_follows_original_cursor_and_codex_rules() {
    let ws = TempWorkspace::create("nonewline");
    let cursor_root = ws.root.join(format!("cursor-{}", Uuid::new_v4()));
    let cursor_dir = cursor_root.join("projN").join("agent-transcripts");
    fs::create_dir_all(&cursor_dir).unwrap();
    write_file(&cursor_dir.join("no-nl.jsonl"), &build_cursor_at03_jsonl(false));
    let mut conn = db::open(&ws.db_path).expect("open db");
    let cursor_id = format!("src_{}", Uuid::new_v4());
    insert_source(&conn, &cursor_id, "cursor", "CURSOR · nonewline", &cursor_root);
    scan_source(&mut conn, &cursor_id, false);
    let undated = list_sessions(&mut conn, json!({ "undatedOnly": true, "agent": "cursor" }));
    assert_eq!(json_array(&undated, "items", "items").len(), 1);
    let timeline = session_timeline(&mut conn, first_session_id(&undated).as_str());
    let events = json_array(&json_array(&timeline, "turns", "turns")[0], "events", "events");
    assert_eq!(events.len(), 5);
    assert_eq!(json_str(&events[4], "kind", "kind"), Some("turn_end"));

    let codex_dir = ws.root.join(format!("codex-{}", Uuid::new_v4()));
    fs::create_dir_all(&codex_dir).unwrap();
    let log_path = codex_dir.join("rollout-nonewline.jsonl");
    let complete_meta = json!({
        "type": "session_meta",
        "timestamp": "2026-12-22T10:00:00.000Z",
        "payload": { "id": "codex_nonewline", "model": "gpt-5-codex" }
    })
    .to_string();
    let usage = json!({
        "type": "token_usage_record",
        "timestamp": "2026-12-22T10:00:01.000Z",
        "payload": {
            "session_id": "codex_nonewline",
            "response_id": "resp_nl",
            "model": "gpt-5-codex",
            "usage": { "input_tokens": 1000, "cached_input_tokens": 400, "output_tokens": 20 }
        }
    })
    .to_string();
    write_file(&log_path, &format!("{complete_meta}\n{usage}"));
    let codex_id = format!("src_{}", Uuid::new_v4());
    insert_source(&conn, &codex_id, "codex", "CODEX · nonewline", &codex_dir);
    scan_source(&mut conn, &codex_id, false);
    let before = query_overview(&mut conn, json!({ "sourceId": codex_id }));
    assert_eq!(
        json_i64(find_source_slice(&before, "codex"), "confirmedRequests", "confirmed_requests").unwrap_or(0),
        0
    );
    let diagnostics = query_diagnostics(&mut conn, Some(&codex_id));
    let by_code = json_get(&diagnostics, "byCode", "by_code").cloned().unwrap_or(json!({}));
    assert!(json_i64(&by_code, "PARTIAL_LINE", "PARTIAL_LINE").unwrap_or(0) >= 1);
    fs::write(&log_path, format!("{complete_meta}\n{usage}\n")).unwrap();
    scan_source(&mut conn, &codex_id, false);
    let after = query_overview(&mut conn, json!({ "sourceId": codex_id }));
    assert_eq!(
        json_i64(find_source_slice(&after, "codex"), "confirmedRequests", "confirmed_requests"),
        Some(1)
    );
    assert_eq!(metric_value(find_source_slice(&after, "codex"), "totalInput", "total_input"), Some(1000));
}

#[test]
fn mcp_parallel_calls_keep_exact_links_and_unkeyed_unlinked() {
    let ws = TempWorkspace::create("mcp");
    let codex_dir = ws.root.join(format!("codex-{}", Uuid::new_v4()));
    fs::create_dir_all(&codex_dir).unwrap();
    let lines = [
        json!({ "type": "session_meta", "timestamp": "2026-12-22T10:00:00Z", "payload": { "id": "ses_mcp" } }).to_string(),
        json!({
            "type": "response_item",
            "timestamp": "2026-12-22T10:00:01.000Z",
            "payload": { "type": "function_call", "session_id": "ses_mcp", "call_id": "call_A", "name": "mcp__git__status", "arguments": "{\"a\":1}" }
        }).to_string(),
        json!({
            "type": "response_item",
            "timestamp": "2026-12-22T10:00:02.000Z",
            "payload": { "type": "function_call", "session_id": "ses_mcp", "call_id": "call_B", "name": "mcp__git__status", "arguments": "{\"a\":2}" }
        }).to_string(),
        json!({
            "type": "response_item",
            "timestamp": "2026-12-22T10:00:03.500Z",
            "payload": { "type": "function_call_output", "session_id": "ses_mcp", "call_id": "call_B", "output": "ok B", "is_error": false }
        }).to_string(),
        json!({
            "type": "response_item",
            "timestamp": "2026-12-22T10:00:05.000Z",
            "payload": { "type": "function_call_output", "session_id": "ses_mcp", "call_id": "call_A", "output": "ok A", "is_error": false }
        }).to_string(),
        json!({
            "type": "response_item",
            "timestamp": "2026-12-22T10:00:06.000Z",
            "payload": { "type": "function_call", "session_id": "ses_mcp", "name": "shell", "arguments": "{\"cmd\":\"ls\"}" }
        }).to_string(),
        json!({
            "type": "response_item",
            "timestamp": "2026-12-22T10:00:06.100Z",
            "payload": { "type": "function_call", "session_id": "ses_mcp", "name": "shell", "arguments": "{\"cmd\":\"pwd\"}" }
        }).to_string(),
        json!({
            "type": "response_item",
            "timestamp": "2026-12-22T10:00:07.000Z",
            "payload": { "type": "function_call_output", "session_id": "ses_mcp", "name": "shell", "output": "done" }
        }).to_string(),
        json!({
            "type": "response_item",
            "timestamp": "2026-12-22T10:00:08.000Z",
            "payload": { "type": "function_call_output", "session_id": "ses_mcp", "call_id": "call_ORPHAN", "output": "stray" }
        }).to_string(),
    ];
    write_file(&codex_dir.join("rollout-mcp.jsonl"), &format!("{}\n", lines.join("\n")));
    let mut conn = db::open(&ws.db_path).expect("open db");
    let source_id = format!("src_{}", Uuid::new_v4());
    insert_source(&conn, &source_id, "codex", "CODEX · mcp", &codex_dir);
    scan_source(&mut conn, &source_id, false);
    let mut stmt = conn
        .prepare("SELECT call_key, tool, server, is_mcp, status, link_level, duration_ms FROM tool_calls")
        .unwrap();
    let rows: Vec<(Option<String>, String, Option<String>, i64, String, String, Option<i64>)> = stmt
        .query_map([], |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
                row.get(5)?,
                row.get(6)?,
            ))
        })
        .unwrap()
        .map(|row| row.unwrap())
        .collect();
    drop(stmt);
    let call_a = rows.iter().find(|row| row.0.as_deref() == Some("call_A")).expect("call_A");
    let call_b = rows.iter().find(|row| row.0.as_deref() == Some("call_B")).expect("call_B");
    assert_eq!(call_a.5, "exact");
    assert_eq!(call_a.6, Some(4000));
    assert_eq!(call_a.3, 1);
    assert_eq!(call_a.2.as_deref(), Some("git"));
    assert_eq!(call_b.5, "exact");
    assert_eq!(call_b.6, Some(1500));
    let shell_rows: Vec<_> = rows.iter().filter(|row| row.1 == "shell").collect();
    assert_eq!(shell_rows.len(), 3);
    assert!(shell_rows.iter().all(|row| row.5 == "unlinked" && row.6.is_none()));
    let orphan = rows.iter().find(|row| row.0.as_deref() == Some("call_ORPHAN")).expect("orphan");
    assert_eq!(orphan.4, "orphan_result");
    assert_eq!(orphan.5, "unlinked");
    let tools = query_tools(&mut conn, json!({}));
    let mcp_tools = json_array(&tools, "mcpTools", "mcp_tools");
    assert!(mcp_tools.iter().any(|row| {
        json_bool(row, "isMcp", "is_mcp") == Some(true) && json_str(row, "server", "server") == Some("git")
    }));
}

#[test]
fn context_delta_is_reference_only_and_stops_after_compaction_or_model_switch() {
    let ws = TempWorkspace::create("ctx");
    let codex_dir = ws.root.join(format!("codex-{}", Uuid::new_v4()));
    fs::create_dir_all(&codex_dir).unwrap();
    write_file(
        &codex_dir.join("rollout-spec91.jsonl"),
        &build_codex_spec91_jsonl("codex_ctx_session", false, false, true),
    );
    let switch_lines = [
        json!({ "type": "session_meta", "timestamp": "2026-12-22T10:00:00Z", "payload": { "id": "ses_at06", "model": "gpt-5-codex" } }).to_string(),
        json!({
            "type": "token_usage_record",
            "timestamp": "2026-12-22T10:00:01Z",
            "payload": { "session_id": "ses_at06", "response_id": "r1", "model": "gpt-5-codex", "usage": { "input_tokens": 16980, "cached_input_tokens": 11392, "output_tokens": 108 } }
        }).to_string(),
        json!({
            "type": "token_usage_record",
            "timestamp": "2026-12-22T10:00:10Z",
            "payload": { "session_id": "ses_at06", "response_id": "r2", "model": "gpt-5-codex", "usage": { "input_tokens": 17740, "cached_input_tokens": 16977, "output_tokens": 99 } }
        }).to_string(),
        json!({
            "type": "event_msg",
            "timestamp": "2026-12-22T10:00:15Z",
            "payload": { "type": "compaction", "session_id": "ses_at06" }
        }).to_string(),
        json!({
            "type": "token_usage_record",
            "timestamp": "2026-12-22T10:00:20Z",
            "payload": { "session_id": "ses_at06", "response_id": "r3", "model": "gpt-5-mini", "usage": { "input_tokens": 9500, "cached_input_tokens": 4000, "output_tokens": 80 } }
        }).to_string(),
    ];
    write_file(&codex_dir.join("rollout-at06.jsonl"), &format!("{}\n", switch_lines.join("\n")));
    let mut conn = db::open(&ws.db_path).expect("open db");
    let source_id = format!("src_{}", Uuid::new_v4());
    insert_source(&conn, &source_id, "codex", "CODEX · context", &codex_dir);
    scan_source(&mut conn, &source_id, false);
    let sessions_page = list_sessions(&mut conn, json!({ "search": "codex_ctx_session" }));
    let spec_session_id = first_session_id(&sessions_page);
    let spec_timeline = session_timeline(&mut conn, &spec_session_id);
    let comparable = json_array(&spec_timeline, "comparableRequests", "comparable_requests");
    assert_eq!(comparable.len(), 7);
    let ok = compare_context(
        &mut conn,
        &spec_session_id,
        json_str(&comparable[0], "eventId", "event_id").unwrap(),
        json_str(&comparable[1], "eventId", "event_id").unwrap(),
    );
    assert_eq!(json_bool(&ok, "comparable", "comparable"), Some(true));
    assert_eq!(metric_value(&ok, "netDeltaReference", "net_delta_reference"), Some(SPEC_91_DELTA));
    let switch_page = list_sessions(&mut conn, json!({ "search": "ses_at06" }));
    let switch_id = first_session_id(&switch_page);
    let switch_timeline = session_timeline(&mut conn, &switch_id);
    let switch_reqs = json_array(&switch_timeline, "comparableRequests", "comparable_requests");
    assert_eq!(switch_reqs.len(), 3);
    let first_pair = compare_context(
        &mut conn,
        &switch_id,
        json_str(&switch_reqs[0], "eventId", "event_id").unwrap(),
        json_str(&switch_reqs[1], "eventId", "event_id").unwrap(),
    );
    assert_eq!(json_bool(&first_pair, "comparable", "comparable"), Some(true));
    assert_eq!(metric_value(&first_pair, "netDeltaReference", "net_delta_reference"), Some(SPEC_91_DELTA));
    let crossed = compare_context(
        &mut conn,
        &switch_id,
        json_str(&switch_reqs[1], "eventId", "event_id").unwrap(),
        json_str(&switch_reqs[2], "eventId", "event_id").unwrap(),
    );
    assert_eq!(json_bool(&crossed, "comparable", "comparable"), Some(false));
    assert_eq!(json_str(&crossed, "viewMode", "view_mode"), Some("event_delta_only"));
    assert_eq!(json_bool(&crossed, "hasCompactionBetween", "has_compaction_between"), Some(true));
    assert_eq!(json_bool(&crossed, "hasModelSwitch", "has_model_switch"), Some(true));
    assert!(json_array(&crossed, "incomparableReasons", "incomparable_reasons").len() >= 2);
    let context_count = sql_count(&conn, "SELECT COUNT(*) FROM context_items");
    assert!(context_count >= 1);
}

#[test]
fn export_redacts_secrets_escapes_csv_and_keeps_raw_text_out_of_index() {
    let ws = TempWorkspace::create("export");
    let codex_dir = ws.root.join(format!("codex-{}", Uuid::new_v4()));
    fs::create_dir_all(&codex_dir).unwrap();
    let secret_key = "sk-proj-SYNTHETIC9999888877776666";
    let raw_prompt = format!("Please call <script>alert(1)</script> with {secret_key} at C:\\Users\\test_alice\\secret.txt");
    let session_id = "=CMD|' /C calc'!A0";
    let lines = [
        json!({
            "type": "session_meta",
            "timestamp": "2026-12-22T10:00:00Z",
            "payload": { "id": session_id, "cwd": "C:\\Users\\test_alice\\=proj" }
        })
        .to_string(),
        json!({
            "type": "response_item",
            "timestamp": "2026-12-22T10:00:01Z",
            "payload": { "type": "message", "session_id": session_id, "role": "user", "content": raw_prompt }
        })
        .to_string(),
    ];
    let log_path = codex_dir.join("rollout-export.jsonl");
    write_file(&log_path, &format!("{}\n", lines.join("\n")));
    let mut conn = db::open(&ws.db_path).expect("open db");
    let source_id = format!("src_{}", Uuid::new_v4());
    insert_source(&conn, &source_id, "codex", "CODEX · export", &codex_dir);
    scan_source(&mut conn, &source_id, false);
    let event_dump = dump_table(&conn, "SELECT * FROM events");
    assert!(!event_dump.contains(secret_key));
    assert!(!event_dump.contains("<script>"));
    let csv_path = ws.root.join("export.csv");
    let exported = export_report(&mut conn, "csv", &csv_path);
    assert_eq!(json_i64(&exported, "exportedRows", "exported_rows"), Some(1));
    let csv_text = fs::read_to_string(&csv_path).expect("read csv");
    assert!(csv_text.contains("\"'=CMD") || csv_text.contains("'=CMD"));
    assert!(!csv_text.contains(secret_key));
    assert!(!csv_text.contains(&raw_prompt));
    let json_path = ws.root.join("export.json");
    let exported_json = export_report(&mut conn, "json", &json_path);
    assert_eq!(json_str(&exported_json, "format", "format"), Some("json"));
    let json_text = fs::read_to_string(&json_path).expect("read json export");
    assert!(!json_text.contains(secret_key));
    let event_id: String = conn
        .query_row("SELECT id FROM events WHERE kind = 'user_message' LIMIT 1", [], |row| row.get(0))
        .expect("user message event");
    let preview = read_evidence(&mut conn, &event_id, true);
    let preview_obj = json_get(&preview, "preview", "preview").expect("preview");
    assert_eq!(json_bool(preview_obj, "loaded", "loaded"), Some(true));
    let redacted = json_str(preview_obj, "redactedText", "redacted_text").unwrap_or("");
    assert!(!redacted.contains(secret_key));
    assert!(!redacted.contains("test_alice"));
    assert!(redacted.contains("[REDACTED_API_KEY]"));
    fs::write(&log_path, "{\"replaced\":\"completely different content to invalidate anchor\"}\n").unwrap();
    let after_replace = read_evidence(&mut conn, &event_id, true);
    let after_preview = json_get(&after_replace, "preview", "preview").expect("preview after replace");
    assert_eq!(json_bool(after_preview, "loaded", "loaded"), Some(false));
    let error = json_get(after_preview, "error", "error").expect("preview error");
    assert_eq!(json_str(error, "code", "code"), Some("FILE_REPLACED"));
}

#[test]
#[ignore]
fn real_qa_incremental_scan_and_query_timings() {
    let db_path = std::env::var("AL_QA_DB").expect("AL_QA_DB");
    let path = PathBuf::from(&db_path);
    assert!(path.is_absolute(), "AL_QA_DB must be an absolute path");
    let mut conn = db::open(&path).expect("open qa db");
    let mut sources: Vec<(String, String)> = Vec::new();
    {
        let mut stmt = conn
            .prepare("SELECT id, agent FROM sources ORDER BY created_utc ASC, id ASC")
            .expect("list sources");
        let rows = stmt
            .query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))
            .expect("query sources");
        for row in rows {
            sources.push(row.expect("source row"));
        }
    }
    assert!(!sources.is_empty(), "qa index has no configured sources");
    println!("qa_source_count={}", sources.len());
    for (index, (source_id, agent)) in sources.iter().enumerate() {
        let started = Instant::now();
        let summary = ingest::scan(&mut conn, source_id, false, &mut |_a, _b, _c| true).expect("qa scan");
        let elapsed_ms = started.elapsed().as_millis();
        let file_count = sql_count_for_source(&conn, "SELECT COUNT(*) FROM files WHERE source_id = ?1 AND active = 1", source_id);
        let session_count = sql_count_for_source(&conn, "SELECT COUNT(*) FROM sessions WHERE source_id = ?1", source_id);
        let event_count = sql_count_for_source(&conn, "SELECT COUNT(*) FROM events WHERE source_id = ?1", source_id);
        let usage_count = sql_count_for_source(&conn, "SELECT COUNT(*) FROM usage_facts WHERE source_id = ?1 AND counted = 1", source_id);
        let tool_count = sql_count_for_source(&conn, "SELECT COUNT(*) FROM tool_calls WHERE source_id = ?1", source_id);
        let issue_count = sql_count_for_source(&conn, "SELECT COUNT(*) FROM issues WHERE source_id = ?1", source_id);
        println!(
            "qa_source index={} agent={} elapsed_ms={} scanned_files={} total_files={} bytes_read={} events_ingested={} error_count={} file_count={} session_count={} event_count={} usage_count={} tool_count={} issue_count={}",
            index + 1,
            agent,
            elapsed_ms,
            json_i64(&summary, "scannedFiles", "scanned_files").unwrap_or(0),
            json_i64(&summary, "totalFiles", "total_files").unwrap_or(0),
            json_i64(&summary, "bytesRead", "bytes_read").unwrap_or(0),
            json_i64(&summary, "eventsIngested", "events_ingested").unwrap_or(0),
            json_i64(&summary, "errorCount", "error_count").unwrap_or(0),
            file_count,
            session_count,
            event_count,
            usage_count,
            tool_count,
            issue_count
        );
    }
    let longest: Option<(String, i64, Option<i64>)> = conn
        .query_row(
            "SELECT s.id,
                    (SELECT COUNT(*) FROM events e WHERE e.session_id = s.id) AS event_count,
                    CASE
                      WHEN s.start_utc IS NOT NULL AND s.end_utc IS NOT NULL AND s.time_basis = 'source'
                      THEN CAST((julianday(s.end_utc) - julianday(s.start_utc)) * 86400000 AS INTEGER)
                      ELSE NULL
                    END AS duration_ms
             FROM sessions s
             ORDER BY event_count DESC, duration_ms DESC
             LIMIT 1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .ok();
    if let Some((session_id, sql_event_count, duration_ms)) = longest {
        let started = Instant::now();
        let timeline = session_timeline(&mut conn, &session_id);
        let timeline_ms = started.elapsed().as_millis();
        let timeline_event_count = count_timeline_events(&timeline);
        let comparable_count = json_array(&timeline, "comparableRequests", "comparable_requests").len() as i64;
        let turn_count = json_array(&timeline, "turns", "turns").len() as i64;
        println!(
            "qa_longest_session elapsed_ms={} sql_event_count={} timeline_event_count={} turn_count={} comparable_request_count={} duration_ms={}",
            timeline_ms,
            sql_event_count,
            timeline_event_count,
            turn_count,
            comparable_count,
            duration_ms.unwrap_or(-1)
        );
        assert_eq!(timeline_event_count, sql_event_count);
        if comparable_count >= 2 {
            let comparable = json_array(&timeline, "comparableRequests", "comparable_requests");
            let from_event_id = json_str(&comparable[0], "eventId", "event_id").unwrap_or("");
            let to_event_id = json_str(&comparable[1], "eventId", "event_id").unwrap_or("");
            if !from_event_id.is_empty() && !to_event_id.is_empty() {
                let cmp_started = Instant::now();
                let comparison = compare_context(&mut conn, &session_id, from_event_id, to_event_id);
                println!(
                    "qa_longest_context elapsed_ms={} comparable={} reason_count={}",
                    cmp_started.elapsed().as_millis(),
                    json_bool(&comparison, "comparable", "comparable").unwrap_or(false),
                    json_array(&comparison, "incomparableReasons", "incomparable_reasons").len()
                );
            }
        }
    } else {
        println!("qa_longest_session elapsed_ms=0 sql_event_count=0 timeline_event_count=0 turn_count=0 comparable_request_count=0 duration_ms=-1");
    }
    let overview_started = Instant::now();
    let overview = query_overview(&mut conn, json!({}));
    println!(
        "qa_overview elapsed_ms={} total_source_count={} total_sessions={} confirmed_requests={} tool_failure_count={} by_source_count={}",
        overview_started.elapsed().as_millis(),
        json_i64(&overview, "totalSourceCount", "total_source_count").unwrap_or(0),
        json_i64(&overview, "totalSessions", "total_sessions").unwrap_or(0),
        json_get(&overview, "confirmedRequests", "confirmed_requests")
            .and_then(|metric| json_i64(metric, "value", "value"))
            .unwrap_or(-1),
        json_i64(&overview, "toolFailureCount", "tool_failure_count").unwrap_or(0),
        json_array(&overview, "bySource", "by_source").len()
    );
    let usage_started = Instant::now();
    let usage = query_usage(&mut conn, json!({}));
    println!(
        "qa_usage elapsed_ms={} row_count={} series_count={} antigravity_raw_steps={} cursor_cli_records={} warning_count={}",
        usage_started.elapsed().as_millis(),
        json_array(&usage, "rows", "rows").len(),
        json_array(&usage, "series", "series").len(),
        json_array(&usage, "antigravityRawSteps", "antigravity_raw_steps").len(),
        json_array(&usage, "cursorCliSeparateRecords", "cursor_cli_separate_records").len(),
        json_array(&usage, "warnings", "warnings").len()
    );
    let tools_started = Instant::now();
    let tools = query_tools(&mut conn, json!({}));
    println!(
        "qa_tools elapsed_ms={} mcp_tool_count={} builtin_tool_count={} file_count={} skill_count={} clue_count={}",
        tools_started.elapsed().as_millis(),
        json_array(&tools, "mcpTools", "mcp_tools").len(),
        json_array(&tools, "shellAndBuiltinTools", "shell_and_builtin_tools").len(),
        json_array(&tools, "files", "files").len(),
        json_array(&tools, "skills", "skills").len(),
        json_array(&tools, "clues", "clues").len()
    );
    let diagnostics_started = Instant::now();
    let diagnostics = query_diagnostics(&mut conn, None);
    println!(
        "qa_diagnostics elapsed_ms={} total_issues={} issue_row_count={} source_count={}",
        diagnostics_started.elapsed().as_millis(),
        json_i64(&diagnostics, "totalIssues", "total_issues").unwrap_or(0),
        json_array(&diagnostics, "issues", "issues").len(),
        json_array(&diagnostics, "sources", "sources").len()
    );
    println!(
        "qa_totals sessions={} events={} usage_facts={} tool_calls={} issues={}",
        sql_count(&conn, "SELECT COUNT(*) FROM sessions"),
        sql_count(&conn, "SELECT COUNT(*) FROM events"),
        sql_count(&conn, "SELECT COUNT(*) FROM usage_facts"),
        sql_count(&conn, "SELECT COUNT(*) FROM tool_calls"),
        sql_count(&conn, "SELECT COUNT(*) FROM issues")
    );
}

#[test]
fn daily_usage_export_matches_screen_for_shanghai_local_day_and_cross_utc() {
    let ws = TempWorkspace::create("daily-export");
    let codex_dir = ws.root.join("codex");
    fs::create_dir_all(&codex_dir).expect("codex dir");
    let session_id = "0195c0de-0122-7e5f-8901-23456789abcd";
    let lines = [
        json!({
            "type": "session_meta",
            "timestamp": "2026-12-20T01:00:00.000Z",
            "payload": {
                "id": session_id,
                "cwd": "C:\\Users\\synthetic_dev\\workspace\\demo-app",
                "model": "gpt-5-codex"
            }
        })
        .to_string(),
        json!({
            "type": "turn_context",
            "timestamp": "2026-12-20T01:00:00.500Z",
            "payload": {
                "thread_id": session_id,
                "session_id": session_id,
                "turn_id": "turn_01",
                "model": "gpt-5-codex"
            }
        })
        .to_string(),
        json!({
            "type": "token_usage_record",
            "timestamp": "2026-12-21T15:59:59.000Z",
            "payload": {
                "thread_id": session_id,
                "session_id": session_id,
                "turn_id": "turn_01",
                "response_id": "resp_before",
                "model": "gpt-5-codex",
                "usage": { "input_tokens": 11, "cached_input_tokens": 1, "output_tokens": 1 }
            }
        })
        .to_string(),
        json!({
            "type": "token_usage_record",
            "timestamp": "2026-12-21T16:00:00.000Z",
            "payload": {
                "thread_id": session_id,
                "session_id": session_id,
                "turn_id": "turn_01",
                "response_id": "resp_start",
                "model": "gpt-5-codex",
                "usage": { "input_tokens": 100, "cached_input_tokens": 10, "output_tokens": 10 }
            }
        })
        .to_string(),
        json!({
            "type": "token_usage_record",
            "timestamp": "2026-12-22T15:59:59.000Z",
            "payload": {
                "thread_id": session_id,
                "session_id": session_id,
                "turn_id": "turn_01",
                "response_id": "resp_end",
                "model": "gpt-5-codex",
                "usage": { "input_tokens": 200, "cached_input_tokens": 20, "output_tokens": 20 }
            }
        })
        .to_string(),
        json!({
            "type": "token_usage_record",
            "timestamp": "2026-12-22T16:00:00.000Z",
            "payload": {
                "thread_id": session_id,
                "session_id": session_id,
                "turn_id": "turn_01",
                "response_id": "resp_after",
                "model": "gpt-5-codex",
                "usage": { "input_tokens": 300, "cached_input_tokens": 30, "output_tokens": 30 }
            }
        })
        .to_string(),
    ];
    write_file(
        &codex_dir.join(format!("rollout-2026-12-20T01-00-00-{session_id}.jsonl")),
        &format!("{}\n", lines.join("\n")),
    );
    let mut conn = db::open(&ws.db_path).expect("open db");
    let source_id = format!("src_{}", Uuid::new_v4());
    insert_source(&conn, &source_id, "codex", "CODEX · daily", &codex_dir);
    scan_source(&mut conn, &source_id, false);

    let filter = shanghai_local_day_filter("2026-12-22");
    let usage = query_usage(&mut conn, filter.clone());
    let daily = json_get(&usage, "dailyTotals", "daily_totals").expect("dailyTotals");
    let screen_days = daily_day_map(json_array(daily, "days", "days"));
    assert_eq!(screen_days.len(), 1);
    assert_eq!(screen_days[0].0, "2026-12-22");
    assert_eq!(screen_days[0].1, 300);
    assert_eq!(screen_days[0].2, 30);
    assert_eq!(screen_days[0].3, 330);
    assert_eq!(screen_days[0].4, 2);

    let date_only_usage = query_usage(
        &mut conn,
        json!({
            "timezone": "Asia/Shanghai",
            "startUtc": "2026-12-22",
            "endUtc": "2026-12-22"
        }),
    );
    let date_only_daily = json_get(&date_only_usage, "dailyTotals", "daily_totals").expect("date-only dailyTotals");
    let date_only_days = daily_day_map(json_array(date_only_daily, "days", "days"));
    assert_eq!(date_only_days, screen_days);

    let precise_utc_usage = query_usage(
        &mut conn,
        json!({
            "timezone": "Asia/Shanghai",
            "startUtc": "2026-12-22T00:00:00.000Z",
            "endUtc": "2026-12-23T00:00:00.000Z"
        }),
    );
    let precise_utc_daily = json_get(&precise_utc_usage, "dailyTotals", "daily_totals").expect("precise utc dailyTotals");
    let precise_utc_days = daily_day_map(json_array(precise_utc_daily, "days", "days"));
    assert_eq!(precise_utc_days.len(), 2);
    assert_eq!(precise_utc_days.iter().find(|row| row.0 == "2026-12-22").map(|row| row.3), Some(220));
    assert_eq!(precise_utc_days.iter().find(|row| row.0 == "2026-12-23").map(|row| row.3), Some(330));

    let csv_path = ws.root.join("daily.csv");
    let json_path = ws.root.join("daily.json");
    let exported_csv = export_report_with(&mut conn, "csv", &csv_path, filter.clone(), Some("daily_usage"));
    let exported_json = export_report_with(&mut conn, "json", &json_path, filter.clone(), Some("daily_usage"));
    assert_eq!(json_str(&exported_csv, "reportKind", "report_kind"), Some("daily_usage"));
    assert_eq!(json_bool(&exported_csv, "truncated", "truncated"), Some(false));
    assert_eq!(json_i64(&exported_csv, "exportedRows", "exported_rows"), Some(1));
    let csv_rows = parse_daily_csv(&fs::read_to_string(&csv_path).expect("read daily csv"));
    assert_eq!(csv_rows, screen_days);
    let json_payload: Value = serde_json::from_str(&fs::read_to_string(&json_path).expect("read daily json")).expect("parse daily json");
    let json_rows = daily_day_map(json_array(&json_payload, "rows", "rows"));
    assert_eq!(json_rows, screen_days);
    assert_eq!(json_str(&exported_json, "timezone", "timezone"), Some("Asia/Shanghai"));

    let tools_path = ws.root.join("tools.json");
    let tools_exported = export_report_with(&mut conn, "json", &tools_path, json!({ "timezone": "Asia/Shanghai" }), Some("tools"));
    assert_eq!(json_str(&tools_exported, "reportKind", "report_kind"), Some("tools"));
    let tools_text = fs::read_to_string(&tools_path).expect("read tools export");
    assert!(!tools_text.contains("input_tokens"));
    assert!(!tools_text.contains("cached_input_tokens"));

    let sessions_path = ws.root.join("sessions.json");
    let sessions_exported = export_report_with(&mut conn, "json", &sessions_path, json!({}), None);
    assert_eq!(json_i64(&sessions_exported, "exportedRows", "exported_rows"), Some(1));
    assert_eq!(json_bool(&sessions_exported, "truncated", "truncated"), Some(false));
    let sessions_payload: Value =
        serde_json::from_str(&fs::read_to_string(&sessions_path).expect("read sessions json")).expect("parse sessions json");
    assert_eq!(json_array(&sessions_payload, "rows", "rows").len(), 1);
    assert_eq!(json_bool(&sessions_payload, "truncated", "truncated"), Some(false));
}

#[test]
#[ignore]
fn qa_export_daily_usage_matches_screen() {
    let db_path = std::env::var("AL_QA_DB").expect("AL_QA_DB");
    let path = PathBuf::from(&db_path);
    assert!(path.is_absolute(), "AL_QA_DB must be an absolute path");
    let mut conn = Connection::open_with_flags(
        &path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .expect("open readonly qa db");
    let usage = query_usage(&mut conn, json!({}));
    let daily = json_get(&usage, "dailyTotals", "daily_totals").expect("dailyTotals");
    let timezone = json_str(daily, "timezone", "timezone").unwrap_or("UTC").to_string();
    let screen_days = daily_day_map(json_array(daily, "days", "days"));
    let export_root = std::env::temp_dir().join(format!("agentlens-qa-daily-export-{}", Uuid::new_v4()));
    fs::create_dir_all(&export_root).expect("create qa export temp dir");
    let csv_path = export_root.join("daily.csv");
    let json_path = export_root.join("daily.json");
    let filter = json!({ "timezone": timezone });
    export_report_with(&mut conn, "csv", &csv_path, filter.clone(), Some("daily_usage"));
    export_report_with(&mut conn, "json", &json_path, filter.clone(), Some("daily_usage"));
    let csv_rows = parse_daily_csv(&fs::read_to_string(&csv_path).expect("read qa daily csv"));
    let json_payload: Value =
        serde_json::from_str(&fs::read_to_string(&json_path).expect("read qa daily json")).expect("parse qa daily json");
    let json_rows = daily_day_map(json_array(&json_payload, "rows", "rows"));
    println!(
        "qa_daily_export timezone={} day_count={} csv_count={} json_count={}",
        timezone,
        screen_days.len(),
        csv_rows.len(),
        json_rows.len()
    );
    assert_eq!(csv_rows, screen_days);
    assert_eq!(json_rows, screen_days);
    for day in &screen_days {
        println!(
            "qa_daily_export date={} input={} output={} total={} recordCount={}",
            day.0, day.1, day.2, day.3, day.4
        );
    }

    let day_filter = if timezone == "Asia/Shanghai" {
        json!({
            "timezone": timezone,
            "startUtc": "2026-12-21T16:00:00.000Z",
            "endUtc": "2026-12-22T16:00:00.000Z"
        })
    } else {
        json!({
            "timezone": timezone,
            "startUtc": "2026-12-22",
            "endUtc": "2026-12-22"
        })
    };
    let day_usage = query_usage(&mut conn, day_filter.clone());
    let day_daily = json_get(&day_usage, "dailyTotals", "daily_totals").expect("day dailyTotals");
    let day_screen = daily_day_map(json_array(day_daily, "days", "days"));
    let day_csv_path = export_root.join("daily-2026-12-22.csv");
    let day_json_path = export_root.join("daily-2026-12-22.json");
    export_report_with(
        &mut conn,
        "csv",
        &day_csv_path,
        day_filter.clone(),
        Some("daily_usage"),
    );
    export_report_with(
        &mut conn,
        "json",
        &day_json_path,
        day_filter,
        Some("daily_usage"),
    );
    let day_csv_rows = parse_daily_csv(&fs::read_to_string(&day_csv_path).expect("read qa day csv"));
    let day_json_payload: Value = serde_json::from_str(
        &fs::read_to_string(&day_json_path).expect("read qa day json"),
    )
    .expect("parse qa day json");
    let day_json_rows = daily_day_map(json_array(&day_json_payload, "rows", "rows"));
    let day_row = day_screen
        .iter()
        .find(|row| row.0 == "2026-12-22")
        .cloned()
        .unwrap_or(("2026-12-22".to_string(), 0, 0, 0, 0));
    println!(
        "qa_daily_export date=2026-12-22 screen_total={} csv_total={} json_total={} recordCount={} day_count={}",
        day_row.3,
        day_csv_rows.iter().find(|row| row.0 == "2026-12-22").map(|row| row.3).unwrap_or(0),
        day_json_rows.iter().find(|row| row.0 == "2026-12-22").map(|row| row.3).unwrap_or(0),
        day_row.4,
        day_screen.len()
    );
    assert_eq!(day_csv_rows, day_screen);
    assert_eq!(day_json_rows, day_screen);

    let utc_filter = json!({
        "timezone": timezone,
        "startUtc": "2026-12-22T00:00:00.000Z",
        "endUtc": "2026-12-23T00:00:00.000Z"
    });
    let utc_usage = query_usage(&mut conn, utc_filter.clone());
    let utc_daily = json_get(&utc_usage, "dailyTotals", "daily_totals").expect("utc dailyTotals");
    let utc_screen = daily_day_map(json_array(utc_daily, "days", "days"));
    let utc_csv_path = export_root.join("daily-utc-2026-12-22.csv");
    let utc_json_path = export_root.join("daily-utc-2026-12-22.json");
    export_report_with(&mut conn, "csv", &utc_csv_path, utc_filter.clone(), Some("daily_usage"));
    export_report_with(&mut conn, "json", &utc_json_path, utc_filter, Some("daily_usage"));
    let utc_csv_rows = parse_daily_csv(&fs::read_to_string(&utc_csv_path).expect("read qa utc csv"));
    let utc_json_payload: Value = serde_json::from_str(
        &fs::read_to_string(&utc_json_path).expect("read qa utc json"),
    )
    .expect("parse qa utc json");
    let utc_json_rows = daily_day_map(json_array(&utc_json_payload, "rows", "rows"));
    println!(
        "qa_daily_export precise_utc day_count={} csv_count={} json_count={}",
        utc_screen.len(),
        utc_csv_rows.len(),
        utc_json_rows.len()
    );
    assert_eq!(utc_csv_rows, utc_screen);
    assert_eq!(utc_json_rows, utc_screen);

    let tools = query_tools(&mut conn, json!({ "timezone": timezone }));
    let screen_tool_calls = sum_screen_tool_calls(&tools);
    let tools_json_path = export_root.join("tools.json");
    let tools_exported = export_report_with(
        &mut conn,
        "json",
        &tools_json_path,
        json!({ "timezone": timezone }),
        Some("tools"),
    );
    let tools_payload: Value = serde_json::from_str(
        &fs::read_to_string(&tools_json_path).expect("read qa tools json"),
    )
    .expect("parse qa tools json");
    let exported_tool_calls = sum_exported_tool_calls(json_array(&tools_payload, "rows", "rows"));
    println!(
        "qa_tools_export screen_total_calls={} export_total_calls={} export_rows={} truncated={}",
        screen_tool_calls,
        exported_tool_calls,
        json_array(&tools_payload, "rows", "rows").len(),
        json_bool(&tools_exported, "truncated", "truncated").unwrap_or(false)
    );
    if json_bool(&tools_exported, "truncated", "truncated") == Some(false) {
        assert_eq!(exported_tool_calls, screen_tool_calls);
    }
    let _ = fs::remove_dir_all(&export_root);
}

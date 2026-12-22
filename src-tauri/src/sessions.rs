use std::collections::HashMap;

use anyhow::{anyhow, bail};
use rusqlite::types::Value as SqlValue;
use rusqlite::{params_from_iter, Connection, OptionalExtension, Row};
use serde::Serialize;
use serde_json::{Map, Value};

const DEFAULT_PAGE_LIMIT: i64 = 50;
const MAX_PAGE_LIMIT: i64 = 200;
const TOKENIZER_FALLBACK_ID: &str = "utf8_char_approx_v1";
const CONTEXT_ITEM_CHUNK_SIZE: usize = 500;

const LATEST_REQUEST_INPUT_SUBQUERY: &str = "(
  SELECT uf.total_input_value
  FROM usage_facts uf
  JOIN events e ON e.id = uf.event_id
  JOIN files f ON f.id = e.file_id
  WHERE uf.session_id = s.id
    AND uf.counted = 1
    AND uf.scope IN ('request', 'step')
    AND uf.semantics IN ('includes_cache', 'excludes_cache')
    AND uf.total_input_value IS NOT NULL
  ORDER BY CASE WHEN e.time_utc IS NULL THEN 1 ELSE 0 END ASC,
           e.time_utc DESC,
           f.generation DESC,
           e.offset DESC,
           e.ordinal DESC
  LIMIT 1
)";

const SESSION_AGG_SELECT: &str = "
      s.id,
      s.source_id,
      src.agent,
      src.root_alias,
      s.external_id,
      s.parent_id,
      s.project_key,
      s.model,
      s.status,
      s.start_utc,
      s.end_utc,
      s.file_last_activity_utc,
      s.time_basis,
      s.has_compaction,
      s.has_truncation,
      CASE
        WHEN s.start_utc IS NOT NULL AND s.end_utc IS NOT NULL AND s.time_basis = 'source'
        THEN CAST((julianday(s.end_utc) - julianday(s.start_utc)) * 86400000 AS INTEGER)
        ELSE NULL
      END AS duration_ms,
      (SELECT COUNT(*) FROM turns t WHERE t.session_id = s.id) AS turns_count,
      (SELECT COUNT(*) FROM usage_facts uf WHERE uf.session_id = s.id AND uf.counted = 1 AND uf.scope = 'request') AS confirmed_requests,
      (SELECT SUM(uf.total_input_value) FROM usage_facts uf WHERE uf.session_id = s.id AND uf.counted = 1 AND uf.semantics IN ('includes_cache', 'excludes_cache') AND uf.total_input_value IS NOT NULL) AS known_total_input,
      (SELECT SUM(uf.output_raw) FROM usage_facts uf WHERE uf.session_id = s.id AND uf.counted = 1 AND uf.semantics IN ('includes_cache', 'excludes_cache', 'separate_fields') AND uf.output_raw IS NOT NULL) AS known_output,
      {latest} AS latest_request_input,
      (SELECT CASE WHEN COUNT(DISTINCT uf.semantics) > 1 THEN 'mixed' ELSE MAX(uf.semantics) END FROM usage_facts uf WHERE uf.session_id = s.id AND uf.counted = 1) AS semantics_kind,
      (SELECT COUNT(*) FROM tool_calls tc WHERE tc.session_id = s.id) AS tool_call_count,
      (SELECT COUNT(*) FROM tool_calls tc WHERE tc.session_id = s.id AND tc.status = 'failure') AS tool_failure_count
";

const CHILD_SESSION_AGG_SELECT: &str = "
      s.id,
      s.source_id,
      src.agent,
      src.root_alias,
      s.external_id,
      s.parent_id,
      s.project_key,
      s.model,
      s.status,
      s.start_utc,
      s.end_utc,
      s.file_last_activity_utc,
      s.time_basis,
      s.has_compaction,
      s.has_truncation,
      NULL AS duration_ms,
      (SELECT COUNT(*) FROM turns t WHERE t.session_id = s.id) AS turns_count,
      (SELECT COUNT(*) FROM usage_facts uf WHERE uf.session_id = s.id AND uf.counted = 1 AND uf.scope = 'request') AS confirmed_requests,
      (SELECT SUM(uf.total_input_value) FROM usage_facts uf WHERE uf.session_id = s.id AND uf.counted = 1 AND uf.semantics IN ('includes_cache', 'excludes_cache') AND uf.total_input_value IS NOT NULL) AS known_total_input,
      (SELECT SUM(uf.output_raw) FROM usage_facts uf WHERE uf.session_id = s.id AND uf.counted = 1 AND uf.semantics IN ('includes_cache', 'excludes_cache', 'separate_fields') AND uf.output_raw IS NOT NULL) AS known_output,
      {latest} AS latest_request_input,
      NULL AS semantics_kind,
      (SELECT COUNT(*) FROM tool_calls tc WHERE tc.session_id = s.id) AS tool_call_count,
      (SELECT COUNT(*) FROM tool_calls tc WHERE tc.session_id = s.id AND tc.status = 'failure') AS tool_failure_count
";

pub fn handle(db: &mut Connection, cmd: &str, p: &Value) -> anyhow::Result<Value> {
    match normalize_cmd(cmd) {
        "list_sessions" => list_sessions(db, p),
        "get_session_timeline" => get_session_timeline(db, p),
        "compare_context" => compare_context(db, p),
        other => bail!("UNKNOWN_COMMAND:{other}"),
    }
}

fn normalize_cmd(cmd: &str) -> &str {
    cmd.strip_prefix("agentlens:").unwrap_or(cmd)
}

fn list_sessions(db: &mut Connection, p: &Value) -> anyhow::Result<Value> {
    let query = if p.is_object() { p } else { &Value::Null };
    let filter = json_get(query, "filter", "filter").unwrap_or(&Value::Null);
    let limit = clamp_page_limit(json_i64(query, "limit", "limit"));
    let offset = decode_cursor(json_str(query, "cursor", "cursor").as_deref());
    let sort_by = json_str(query, "sortBy", "sort_by").unwrap_or_else(|| "recent_activity".to_string());
    let sort_dir = if json_str(query, "sortDir", "sort_dir").as_deref() == Some("asc") {
        "ASC"
    } else {
        "DESC"
    };
    let mut clauses: Vec<String> = vec!["1 = 1".to_string()];
    let mut params: Vec<SqlValue> = Vec::new();
    push_eq_filter(&mut clauses, &mut params, filter, "agent", "agent", "src.agent");
    push_eq_filter(&mut clauses, &mut params, filter, "sourceId", "source_id", "s.source_id");
    push_eq_filter(&mut clauses, &mut params, filter, "projectKey", "project_key", "s.project_key");
    push_eq_filter(&mut clauses, &mut params, filter, "model", "model", "s.model");
    push_eq_filter(&mut clauses, &mut params, filter, "status", "status", "s.status");
    let undated_only = json_bool(filter, "undatedOnly", "undated_only").unwrap_or(false);
    let include_undated = json_bool(filter, "includeUndated", "include_undated").unwrap_or(false);
    if undated_only {
        clauses.push("s.start_utc IS NULL".to_string());
    } else {
        if let Some(start_utc) = json_nonempty_str(filter, "startUtc", "start_utc") {
            if include_undated {
                clauses.push("(s.end_utc IS NULL OR s.end_utc >= ?)".to_string());
            } else {
                clauses.push("s.end_utc >= ?".to_string());
            }
            params.push(SqlValue::Text(start_utc));
        }
        if let Some(end_utc) = json_nonempty_str(filter, "endUtc", "end_utc") {
            if include_undated {
                clauses.push("(s.start_utc IS NULL OR s.start_utc < ?)".to_string());
            } else {
                clauses.push("s.start_utc < ?".to_string());
            }
            params.push(SqlValue::Text(end_utc));
        }
    }
    if let Some(search) = json_str(filter, "search", "search") {
        let trimmed = search.trim();
        if !trimmed.is_empty() {
            let like = format!("%{trimmed}%");
            clauses.push(
                "(s.external_id LIKE ? OR COALESCE(s.project_key, '') LIKE ? OR COALESCE(s.model, '') LIKE ?)"
                    .to_string(),
            );
            params.push(SqlValue::Text(like.clone()));
            params.push(SqlValue::Text(like.clone()));
            params.push(SqlValue::Text(like));
        }
    }
    let where_sql = clauses.join(" AND ");
    let count_sql = format!(
        "SELECT COUNT(*) AS cnt
         FROM sessions s
         JOIN sources src ON src.id = s.source_id
         WHERE {where_sql}"
    );
    let total_count: i64 = db.query_row(&count_sql, params_from_iter(params.iter()), |row| row.get(0))?;
    let order_by_sql = if sort_by == "duration" {
        format!("CASE WHEN duration_ms IS NULL THEN 1 ELSE 0 END ASC, duration_ms {sort_dir}, s.id ASC")
    } else if sort_by == "known_usage" {
        format!("CASE WHEN known_total_input IS NULL THEN 1 ELSE 0 END ASC, known_total_input {sort_dir}, s.id ASC")
    } else {
        format!(
            "CASE WHEN COALESCE(s.end_utc, s.file_last_activity_utc) IS NULL THEN 1 ELSE 0 END ASC, COALESCE(s.end_utc, s.file_last_activity_utc) {sort_dir}, s.id ASC"
        )
    };
    let select_cols = SESSION_AGG_SELECT.replace("{latest}", LATEST_REQUEST_INPUT_SUBQUERY);
    let list_sql = format!(
        "SELECT
      {select_cols}
    FROM sessions s
    JOIN sources src ON src.id = s.source_id
    WHERE {where_sql}
    ORDER BY {order_by_sql}
    LIMIT ? OFFSET ?"
    );
    let mut list_params = params;
    list_params.push(SqlValue::Integer(limit));
    list_params.push(SqlValue::Integer(offset));
    let mut stmt = db.prepare(&list_sql)?;
    let rows = stmt.query_map(params_from_iter(list_params.iter()), map_session_row)?;
    let mut items: Vec<SessionListItem> = Vec::new();
    for row in rows {
        items.push(row?);
    }
    let next_offset = offset + items.len() as i64;
    let next_cursor = if next_offset < total_count {
        Some(encode_cursor(next_offset))
    } else {
        None
    };
    Ok(serde_json::to_value(PaginatedSessions {
        items,
        next_cursor,
        total_count,
    })?)
}

fn get_session_timeline(db: &mut Connection, p: &Value) -> anyhow::Result<Value> {
    let session_id = json_str(p, "sessionId", "session_id")
        .filter(|s| !s.is_empty())
        .ok_or_else(|| anyhow!("SESSION_NOT_FOUND:"))?;
    let select_cols = SESSION_AGG_SELECT.replace("{latest}", LATEST_REQUEST_INPUT_SUBQUERY);
    let session_sql = format!(
        "SELECT
      {select_cols}
     FROM sessions s
     JOIN sources src ON src.id = s.source_id
     WHERE s.id = ?"
    );
    let session = {
        let mut stmt = db.prepare(&session_sql)?;
        let mut rows = stmt.query_map([&session_id], map_session_row)?;
        match rows.next() {
            Some(row) => row?,
            None => bail!("SESSION_NOT_FOUND:{session_id}"),
        }
    };
    let child_cols = CHILD_SESSION_AGG_SELECT.replace("{latest}", LATEST_REQUEST_INPUT_SUBQUERY);
    let child_sql = format!(
        "SELECT
      {child_cols}
     FROM sessions s
     JOIN sources src ON src.id = s.source_id
     WHERE s.parent_id = ?"
    );
    let child_sessions = {
        let mut stmt = db.prepare(&child_sql)?;
        let rows = stmt.query_map([&session_id], map_session_row)?;
        let mut items = Vec::new();
        for row in rows {
            items.push(row?);
        }
        items
    };
    let mut turns: Vec<TimelineTurnGroup> = Vec::new();
    let mut turn_index: HashMap<String, usize> = HashMap::new();
    {
        let mut stmt = db.prepare(
            "SELECT id, external_id, sequence, status, basis, start_utc, end_utc FROM turns WHERE session_id = ? ORDER BY sequence ASC",
        )?;
        let rows = stmt.query_map([&session_id], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, Option<String>>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, Option<String>>(5)?,
                row.get::<_, Option<String>>(6)?,
            ))
        })?;
        for row in rows {
            let (id, external_id, sequence, status, basis, start_utc, end_utc) = row?;
            turn_index.insert(id.clone(), turns.len());
            turns.push(TimelineTurnGroup {
                turn_id: id,
                external_id,
                sequence,
                status,
                basis,
                started_at_utc: start_utc,
                ended_at_utc: end_utc,
                events: Vec::new(),
            });
        }
    }
    let event_count: i64 = db.query_row(
        "SELECT COUNT(*) FROM events WHERE session_id = ?",
        [&session_id],
        |row| row.get(0),
    )?;
    let mut usage_by_event: HashMap<String, TimelineUsage> =
        HashMap::with_capacity((event_count as usize).min(65_536));
    {
        let mut stmt = db.prepare(
            "SELECT event_id, fact_key, scope, mode, semantics, counted,
                    input_raw, cache_read_raw, cache_write_raw, uncached_derived,
                    output_raw, reasoning_raw, total_input_value, context_window_capacity,
                    quality_json, formula_note
             FROM usage_facts
             WHERE session_id = ?",
        )?;
        let rows = stmt.query_map([&session_id], |row| {
            Ok(UsageFactRow {
                event_id: row.get(0)?,
                fact_key: row.get(1)?,
                scope: row.get(2)?,
                mode: row.get(3)?,
                semantics: row.get(4)?,
                counted: row.get::<_, i64>(5)? != 0,
                input_raw: row.get(6)?,
                cache_read_raw: row.get(7)?,
                cache_write_raw: row.get(8)?,
                uncached_derived: row.get(9)?,
                output_raw: row.get(10)?,
                reasoning_raw: row.get(11)?,
                total_input_value: row.get(12)?,
                context_window_capacity: row.get(13)?,
                quality_json: row.get(14)?,
                formula_note: row.get(15)?,
            })
        })?;
        for row in rows {
            let usage_row = row?;
            usage_by_event.insert(usage_row.event_id.clone(), map_usage(&usage_row));
        }
    }
    let mut tc_by_event: HashMap<String, Vec<TimelineToolCall>> = HashMap::new();
    {
        let mut stmt = db.prepare(
            "SELECT id, call_key, begin_event_id, end_event_id, tool, server, is_mcp, status, link_level, duration_ms, result_length, truncated
             FROM tool_calls
             WHERE session_id = ?",
        )?;
        let rows = stmt.query_map([&session_id], |row| {
            Ok(TimelineToolCall {
                id: row.get(0)?,
                call_key: row.get(1)?,
                begin_event_id: row.get(2)?,
                end_event_id: row.get(3)?,
                tool: row.get(4)?,
                server: row.get(5)?,
                is_mcp: row.get::<_, i64>(6)? != 0,
                status: row.get(7)?,
                link_level: row.get(8)?,
                duration_ms: row.get(9)?,
                result_length: row.get(10)?,
                truncated: row.get::<_, i64>(11)? != 0,
            })
        })?;
        for row in rows {
            let mapped = row?;
            let attach_id = mapped
                .begin_event_id
                .clone()
                .or_else(|| mapped.end_event_id.clone());
            if let Some(evt_id) = attach_id {
                tc_by_event.entry(evt_id).or_default().push(mapped);
            }
        }
    }
    let mut unassigned_events: Vec<TimelineEventItem> = Vec::new();
    let mut comparable_requests: Vec<ComparableRequest> = Vec::new();
    let mut req_seq: i64 = 0;
    {
        let mut stmt = db.prepare(
            "SELECT e.id, e.session_id, e.turn_id, e.request_id, e.file_id, f.file_alias, f.generation,
                    e.offset, e.byte_length, e.ordinal, e.kind, e.role, e.model, e.status, e.step_index,
                    e.time_utc, e.observed_utc, e.time_basis, e.quality, e.link_level, e.adapter_version,
                    e.summary, e.truncated, e.has_compaction, e.has_cancellation
             FROM events e
             JOIN files f ON f.id = e.file_id
             WHERE e.session_id = ?
             ORDER BY CASE WHEN e.time_utc IS NULL THEN 1 ELSE 0 END ASC, e.time_utc ASC, f.generation ASC, e.offset ASC, e.ordinal ASC",
        )?;
        let rows = stmt.query_map([&session_id], map_event_row)?;
        for row in rows {
            let er = row?;
            let usage = usage_by_event.remove(&er.id);
            let tool_calls = tc_by_event.remove(&er.id).unwrap_or_default();
            if let Some(usage_ref) = usage.as_ref() {
                if usage_ref.counted && (usage_ref.scope == "request" || usage_ref.scope == "step") {
                    req_seq += 1;
                    let model = er.model.clone().or_else(|| session.model.clone());
                    let input_label = match usage_ref.metrics.input.value {
                        Some(v) => format!(" (输入 {v})"),
                        None => String::new(),
                    };
                    let model_label = er
                        .model
                        .clone()
                        .or_else(|| session.model.clone())
                        .unwrap_or_else(|| "未知模型".to_string());
                    comparable_requests.push(ComparableRequest {
                        event_id: er.id.clone(),
                        request_id: er
                            .request_id
                            .clone()
                            .unwrap_or_else(|| format!("#{req_seq}")),
                        label: format!("#{req_seq} · {model_label}{input_label}"),
                        model,
                        occurred_at_utc: er.time_utc.clone(),
                        input_value: usage_ref
                            .metrics
                            .total_input
                            .value
                            .or(usage_ref.metrics.input.value),
                        output_value: usage_ref.metrics.output.value,
                        semantics: usage_ref.semantics.clone(),
                        sequence: req_seq,
                    });
                }
            }
            let item = TimelineEventItem {
                id: er.id,
                session_id: er.session_id,
                turn_id: er.turn_id.clone(),
                request_id: er.request_id,
                kind: er.kind,
                role: er.role,
                model: er.model,
                status: er.status,
                step_index: er.step_index,
                occurred_at_utc: er.time_utc,
                observed_at_utc: er.observed_utc,
                time_basis: er.time_basis,
                quality: er.quality,
                link_level: er.link_level,
                locator: EventLocator {
                    file_id: er.file_id,
                    file_alias: Some(er.file_alias),
                    generation: er.generation,
                    offset: er.offset,
                    byte_length: er.byte_length,
                    ordinal: er.ordinal,
                },
                adapter_version: er.adapter_version,
                summary: er.summary,
                truncated: er.truncated,
                has_compaction: er.has_compaction,
                has_cancellation: er.has_cancellation,
                usage,
                tool_calls,
            };
            if let Some(turn_id) = er.turn_id.as_ref() {
                if let Some(idx) = turn_index.get(turn_id) {
                    turns[*idx].events.push(item);
                    continue;
                }
            }
            unassigned_events.push(item);
        }
    }
    Ok(serde_json::to_value(SessionTimelineResponse {
        session,
        child_sessions,
        turns,
        unassigned_events,
        comparable_requests,
    })?)
}

fn compare_context(db: &mut Connection, p: &Value) -> anyhow::Result<Value> {
    let session_id = json_str(p, "sessionId", "session_id").unwrap_or_default();
    let from_event_id = json_str(p, "fromEventId", "from_event_id").unwrap_or_default();
    let to_event_id = json_str(p, "toEventId", "to_event_id").unwrap_or_default();
    let mut events: Vec<EventWithUsageRow> = Vec::new();
    {
        let mut stmt = db.prepare(
            "SELECT e.id, e.session_id, e.offset, e.ordinal, e.kind, e.model, e.time_utc, e.summary,
                    e.truncated, e.has_compaction,
                    uf.semantics, uf.input_raw, uf.total_input_value, uf.output_raw
             FROM events e
             LEFT JOIN usage_facts uf ON uf.event_id = e.id AND uf.counted = 1
             WHERE e.session_id = ?
             ORDER BY CASE WHEN e.time_utc IS NULL THEN 1 ELSE 0 END ASC, e.time_utc ASC, e.offset ASC, e.ordinal ASC",
        )?;
        let rows = stmt.query_map([&session_id], |row| {
            Ok(EventWithUsageRow {
                id: row.get(0)?,
                session_id: row.get(1)?,
                offset: row.get(2)?,
                ordinal: row.get(3)?,
                kind: row.get(4)?,
                model: row.get(5)?,
                time_utc: row.get(6)?,
                summary: row.get(7)?,
                truncated: row.get::<_, i64>(8)? != 0,
                has_compaction: row.get::<_, i64>(9)? != 0,
                semantics: row.get(10)?,
                input_raw: row.get(11)?,
                total_input_value: row.get(12)?,
                output_raw: row.get(13)?,
            })
        })?;
        for row in rows {
            events.push(row?);
        }
    }
    let from_idx = events.iter().position(|e| e.id == from_event_id);
    let to_idx = events.iter().position(|e| e.id == to_event_id);
    let (from_idx, to_idx) = match (from_idx, to_idx) {
        (Some(a), Some(b)) => (a, b),
        _ => bail!("CONTEXT_EVENTS_NOT_FOUND"),
    };
    let start_idx = from_idx.min(to_idx);
    let end_idx = from_idx.max(to_idx);
    let from_ev = &events[start_idx];
    let to_ev = &events[end_idx];
    let between_events: &[EventWithUsageRow] = if start_idx < end_idx {
        &events[start_idx + 1..=end_idx]
    } else {
        &[]
    };
    let session_model: Option<String> = db
        .query_row(
            "SELECT model FROM sessions WHERE id = ?",
            [&session_id],
            |row| row.get::<_, Option<String>>(0),
        )
        .optional()?
        .flatten();
    let from_model = from_ev.model.clone().or_else(|| session_model.clone());
    let to_model = to_ev.model.clone().or_else(|| session_model.clone());
    let has_compaction_between = between_events
        .iter()
        .any(|e| e.kind == "compaction" || e.has_compaction);
    let has_model_switch = matches!((&from_model, &to_model), (Some(a), Some(b)) if a != b);
    let has_truncation = from_ev.truncated
        || to_ev.truncated
        || between_events.iter().any(|e| e.truncated);
    let has_branch_switch = false;
    let from_input_val = comparable_input(from_ev);
    let to_input_val = comparable_input(to_ev);
    let from_output_val = from_ev.output_raw;
    let mut incomparable_reasons: Vec<String> = Vec::new();
    if from_idx == to_idx {
        incomparable_reasons.push("所选为同一条响应，请选择同会话内两条不同请求".to_string());
    }
    let from_sem = from_ev.semantics.as_deref();
    let to_sem = to_ev.semantics.as_deref();
    if from_sem.is_none()
        || to_sem.is_none()
        || from_sem == Some("unknown")
        || to_sem == Some("unknown")
    {
        incomparable_reasons.push("所选请求缺少可验证的总输入口径（或缓存语义未证实）".to_string());
    } else if from_sem != to_sem {
        incomparable_reasons.push(format!(
            "两次请求的输入语义不一致 ({} vs {})",
            from_sem.unwrap_or(""),
            to_sem.unwrap_or("")
        ));
    } else if from_sem == Some("separate_fields") {
        incomparable_reasons
            .push("Cursor CLI result 四字段未证实合并规则，不能作为可比总输入".to_string());
    }
    if has_compaction_between {
        incomparable_reasons
            .push("两次响应之间存在上下文压缩事件，已切分比较区间并停止简单归因".to_string());
    }
    if has_model_switch {
        incomparable_reasons.push(format!(
            "两次响应之间发生模型切换 ({} → {})，停止跨模型简单归因",
            from_model.clone().unwrap_or_default(),
            to_model.clone().unwrap_or_default()
        ));
    }
    if has_truncation {
        incomparable_reasons.push("区间内存在内容截断标记 (truncated)，完整度不可断言".to_string());
    }
    let mut net_delta_ref: Option<i64> = None;
    if let (Some(from_in), Some(to_in), Some(from_out)) = (from_input_val, to_input_val, from_output_val)
    {
        let delta = to_in - from_in - from_out;
        net_delta_ref = Some(delta);
        if delta < 0 {
            incomparable_reasons.push(format!(
                "净变化参考值为负 ({delta})，可能存在上下文裁剪、分支切换或隐藏推理"
            ));
        }
    } else {
        incomparable_reasons
            .push("缺少上次输入、上次输出或本次输入数值，无法计算净变化参考值".to_string());
    }
    let mut category_map: HashMap<String, ContextCategoryDelta> = HashMap::new();
    let mut category_order: Vec<String> = Vec::new();
    let mut intermediate_events: Vec<IntermediateEvent> = Vec::new();
    if !between_events.is_empty() {
        let between_ids: Vec<String> = between_events.iter().map(|e| e.id.clone()).collect();
        let mut items: Vec<ContextItemRow> = Vec::new();
        let mut chunk_start = 0;
        while chunk_start < between_ids.len() {
            let chunk_end = (chunk_start + CONTEXT_ITEM_CHUNK_SIZE).min(between_ids.len());
            let chunk = &between_ids[chunk_start..chunk_end];
            let placeholders = vec!["?"; chunk.len()].join(",");
            let sql = format!(
                "SELECT event_id, category, length_chars, length_bytes, token_estimate, tokenizer_id, truncated
                 FROM context_items
                 WHERE session_id = ? AND event_id IN ({placeholders})"
            );
            let mut chunk_params: Vec<SqlValue> = Vec::with_capacity(chunk.len() + 1);
            chunk_params.push(SqlValue::Text(session_id.clone()));
            for id in chunk {
                chunk_params.push(SqlValue::Text(id.clone()));
            }
            let mut stmt = db.prepare(&sql)?;
            let rows = stmt.query_map(params_from_iter(chunk_params.iter()), |row| {
                Ok(ContextItemRow {
                    event_id: row.get(0)?,
                    category: row.get(1)?,
                    length_chars: row.get(2)?,
                    length_bytes: row.get(3)?,
                    token_estimate: row.get(4)?,
                    tokenizer_id: row.get(5)?,
                    truncated: row.get::<_, i64>(6)? != 0,
                })
            })?;
            for row in rows {
                items.push(row?);
            }
            chunk_start = chunk_end;
        }
        let mut items_by_event: HashMap<String, Vec<usize>> = HashMap::new();
        for (idx, it) in items.iter().enumerate() {
            items_by_event.entry(it.event_id.clone()).or_default().push(idx);
            if !category_map.contains_key(&it.category) {
                category_order.push(it.category.clone());
                category_map.insert(
                    it.category.clone(),
                    ContextCategoryDelta {
                        category: it.category.clone(),
                        label: context_category_label(&it.category),
                        from_chars: 0,
                        to_chars: 0,
                        delta_chars: 0,
                        delta_bytes: 0,
                        delta_token_estimate: None,
                        tokenizer_id: if it.tokenizer_id.is_empty() {
                            TOKENIZER_FALLBACK_ID.to_string()
                        } else {
                            it.tokenizer_id.clone()
                        },
                        truncated: false,
                        evidence_event_ids: Vec::new(),
                    },
                );
            }
            if let Some(cat) = category_map.get_mut(&it.category) {
                cat.to_chars += it.length_chars;
                cat.delta_chars += it.length_chars;
                cat.delta_bytes += it.length_bytes;
                if let Some(est) = it.token_estimate {
                    cat.delta_token_estimate = Some(cat.delta_token_estimate.unwrap_or(0) + est);
                }
                if it.truncated {
                    cat.truncated = true;
                }
                if !cat.evidence_event_ids.iter().any(|id| id == &it.event_id) {
                    cat.evidence_event_ids.push(it.event_id.clone());
                }
            }
        }
        for bev in between_events {
            let empty: Vec<usize> = Vec::new();
            let idxs = items_by_event.get(&bev.id).unwrap_or(&empty);
            let bytes: i64 = idxs.iter().map(|i| items[*i].length_bytes).sum();
            let category = idxs.first().map(|i| items[*i].category.clone());
            let item_truncated = idxs.iter().any(|i| items[*i].truncated);
            intermediate_events.push(IntermediateEvent {
                event_id: bev.id.clone(),
                kind: bev.kind.clone(),
                occurred_at_utc: bev.time_utc.clone(),
                summary: bev.summary.clone(),
                category,
                length_bytes: bytes,
                truncated: bev.truncated || item_truncated,
            });
        }
    }
    let mut categories: Vec<ContextCategoryDelta> = category_order
        .into_iter()
        .filter_map(|key| category_map.remove(&key))
        .collect();
    categories.sort_by(|a, b| b.delta_bytes.cmp(&a.delta_bytes));
    let mut observed_estimate_total_delta: Option<i64> = None;
    for cat in &categories {
        if let Some(est) = cat.delta_token_estimate {
            observed_estimate_total_delta = Some(observed_estimate_total_delta.unwrap_or(0) + est);
        }
    }
    let comparable = incomparable_reasons.is_empty()
        && net_delta_ref.is_some()
        && net_delta_ref.unwrap_or(-1) >= 0;
    let estimation_exceeds_input = comparable
        && net_delta_ref.is_some()
        && observed_estimate_total_delta.is_some()
        && observed_estimate_total_delta.unwrap_or(0) > net_delta_ref.unwrap_or(0);
    let residual_value = if comparable {
        match (net_delta_ref, observed_estimate_total_delta) {
            (Some(net), Some(est)) => Some(net - est),
            _ => None,
        }
    } else {
        None
    };
    let formula_text = match (to_input_val, from_input_val, from_output_val, net_delta_ref) {
        (Some(to_in), Some(from_in), Some(from_out), Some(net)) => format!(
            "净变化参考值 = {to_in} − {from_in} − {from_out} = {net}（包含包装、工具结果与其他变化，不直接归因于单一工具）"
        ),
        _ => "净变化参考值 = 本次输入 − 上次输入 − 上次输出（当前缺少完整字段）".to_string(),
    };
    let reasons_joined = incomparable_reasons.join("；");
    Ok(serde_json::to_value(ContextComparisonResponse {
        session_id,
        from_event_id: from_ev.id.clone(),
        to_event_id: to_ev.id.clone(),
        from_model,
        to_model,
        from_input: if let Some(v) = from_input_val {
            MetricValue {
                value: Some(v),
                quality: "reported".to_string(),
                reason: None,
            }
        } else {
            MetricValue {
                value: None,
                quality: "unknown".to_string(),
                reason: Some("缺少上次可比输入".to_string()),
            }
        },
        from_output: if let Some(v) = from_output_val {
            MetricValue {
                value: Some(v),
                quality: "reported".to_string(),
                reason: None,
            }
        } else {
            MetricValue {
                value: None,
                quality: "unknown".to_string(),
                reason: Some("缺少上次输出".to_string()),
            }
        },
        to_input: if let Some(v) = to_input_val {
            MetricValue {
                value: Some(v),
                quality: "reported".to_string(),
                reason: None,
            }
        } else {
            MetricValue {
                value: None,
                quality: "unknown".to_string(),
                reason: Some("缺少本次可比输入".to_string()),
            }
        },
        net_delta_reference: if let Some(v) = net_delta_ref {
            MetricValue {
                value: Some(v),
                quality: if comparable {
                    "derived".to_string()
                } else {
                    "unknown".to_string()
                },
                reason: Some(if comparable {
                    "同区间参考值，非单一工具精确归因".to_string()
                } else {
                    reasons_joined.clone()
                }),
            }
        } else {
            MetricValue {
                value: None,
                quality: "unknown".to_string(),
                reason: Some(reasons_joined.clone()),
            }
        },
        formula_text,
        comparable,
        view_mode: if comparable {
            "attribution".to_string()
        } else {
            "event_delta_only".to_string()
        },
        incomparable_reasons,
        has_compaction_between,
        has_model_switch,
        has_branch_switch,
        has_truncation,
        estimation_method: format!("{TOKENIZER_FALLBACK_ID}（本地 UTF-8 字节/字符估算，不覆盖源端计量）"),
        categories,
        observed_estimate_total_delta,
        unattributed_residual: if let Some(v) = residual_value {
            MetricValue {
                value: Some(v),
                quality: "estimated".to_string(),
                reason: Some(if estimation_exceeds_input {
                    "本地估算高于净变化参考值（可能含模板折叠或分词偏差），未强行缩放饼图".to_string()
                } else {
                    "未归因残差（含协议包装、隐藏系统模板或分词差异）".to_string()
                }),
            }
        } else {
            MetricValue {
                value: None,
                quality: "unknown".to_string(),
                reason: Some("不可直接归因，隐藏占比图并切换事件增量视图".to_string()),
            }
        },
        estimation_exceeds_input,
        intermediate_events,
    })?)
}

fn comparable_input(ev: &EventWithUsageRow) -> Option<i64> {
    match ev.semantics.as_deref() {
        Some("includes_cache") | Some("excludes_cache") => ev.total_input_value,
        _ => None,
    }
}

fn context_category_label(category: &str) -> String {
    match category {
        "base_instructions" => "基础指令".to_string(),
        "app_environment" => "应用环境".to_string(),
        "permissions" => "权限说明".to_string(),
        "tool_definitions" => "工具定义".to_string(),
        "deferred_tool_catalog" => "延迟工具目录".to_string(),
        "skill_catalog" => "技能目录".to_string(),
        "skill_body" => "技能正文".to_string(),
        "user_input" => "用户输入".to_string(),
        "history_reply" => "历史回复".to_string(),
        "tool_output" => "工具返回".to_string(),
        other => other.to_string(),
    }
}

fn map_session_row(row: &Row<'_>) -> rusqlite::Result<SessionListItem> {
    let confirmed_requests_raw: i64 = row.get("confirmed_requests")?;
    let known_total_input: Option<i64> = row.get("known_total_input")?;
    let known_output: Option<i64> = row.get("known_output")?;
    let latest_request_input: Option<i64> = row.get("latest_request_input")?;
    let semantics_kind: Option<String> = row.get("semantics_kind")?;
    let semantics = match semantics_kind {
        Some(s) if !s.is_empty() => s,
        _ => "unknown".to_string(),
    };
    Ok(SessionListItem {
        id: row.get("id")?,
        source_id: row.get("source_id")?,
        agent: row.get("agent")?,
        root_alias: row.get("root_alias")?,
        external_id: row.get("external_id")?,
        parent_id: row.get("parent_id")?,
        project_key: row.get("project_key")?,
        model: row.get("model")?,
        status: row.get("status")?,
        start_utc: row.get("start_utc")?,
        end_utc: row.get("end_utc")?,
        file_last_activity_utc: row.get("file_last_activity_utc")?,
        time_basis: row.get("time_basis")?,
        duration_ms: row.get("duration_ms")?,
        turns_count: row.get::<_, i64>("turns_count").unwrap_or(0),
        confirmed_requests: if confirmed_requests_raw > 0 {
            Some(confirmed_requests_raw)
        } else {
            None
        },
        known_total_input,
        known_output,
        latest_request_input,
        input_semantics: semantics,
        usage_quality: if known_total_input.is_some() || known_output.is_some() {
            "reported".to_string()
        } else {
            "unknown".to_string()
        },
        tool_call_count: row.get::<_, i64>("tool_call_count").unwrap_or(0),
        tool_failure_count: row.get::<_, i64>("tool_failure_count").unwrap_or(0),
        has_compaction: row.get::<_, i64>("has_compaction")? != 0,
        has_truncation: row.get::<_, i64>("has_truncation")? != 0,
    })
}

fn map_event_row(row: &Row<'_>) -> rusqlite::Result<EventRow> {
    Ok(EventRow {
        id: row.get(0)?,
        session_id: row.get(1)?,
        turn_id: row.get(2)?,
        request_id: row.get(3)?,
        file_id: row.get(4)?,
        file_alias: row.get(5)?,
        generation: row.get(6)?,
        offset: row.get(7)?,
        byte_length: row.get(8)?,
        ordinal: row.get(9)?,
        kind: row.get(10)?,
        role: row.get(11)?,
        model: row.get(12)?,
        status: row.get(13)?,
        step_index: row.get(14)?,
        time_utc: row.get(15)?,
        observed_utc: row.get(16)?,
        time_basis: row.get(17)?,
        quality: row.get(18)?,
        link_level: row.get(19)?,
        adapter_version: row.get(20)?,
        summary: row.get(21)?,
        truncated: row.get::<_, i64>(22)? != 0,
        has_compaction: row.get::<_, i64>(23)? != 0,
        has_cancellation: row.get::<_, i64>(24)? != 0,
    })
}

fn map_usage(u: &UsageFactRow) -> TimelineUsage {
    let q_map = parse_quality_map(&u.quality_json);
    TimelineUsage {
        fact_key: u.fact_key.clone(),
        scope: u.scope.clone(),
        mode: u.mode.clone(),
        semantics: u.semantics.clone(),
        counted: u.counted,
        metrics: UsageMetrics {
            input: metric_from_raw(u.input_raw, q_map.get("input"), "reported"),
            cache_read: metric_from_raw(u.cache_read_raw, q_map.get("cacheRead"), "reported"),
            cache_write: metric_from_raw(u.cache_write_raw, q_map.get("cacheWrite"), "reported"),
            uncached: metric_from_raw(u.uncached_derived, q_map.get("uncached"), "derived"),
            output: metric_from_raw(u.output_raw, q_map.get("output"), "reported"),
            reasoning: metric_from_raw(u.reasoning_raw, q_map.get("reasoning"), "reported"),
            total_input: metric_from_raw(u.total_input_value, q_map.get("totalInput"), "reported"),
            context_window: u.context_window_capacity.map(|v| MetricValue {
                value: Some(v),
                quality: "reported".to_string(),
                reason: None,
            }),
        },
        formula_note: u.formula_note.clone(),
    }
}

fn metric_from_raw(value: Option<i64>, quality: Option<&String>, present_quality: &str) -> MetricValue {
    MetricValue {
        value,
        quality: quality.cloned().unwrap_or_else(|| {
            if value.is_some() {
                present_quality.to_string()
            } else {
                "unknown".to_string()
            }
        }),
        reason: None,
    }
}

fn parse_quality_map(raw: &str) -> HashMap<String, String> {
    let parsed: Value = serde_json::from_str(raw).unwrap_or(Value::Object(Map::new()));
    let mut out = HashMap::new();
    if let Some(obj) = parsed.as_object() {
        for (k, v) in obj {
            if let Some(s) = v.as_str() {
                out.insert(k.clone(), s.to_string());
            }
        }
    }
    out
}

fn push_eq_filter(
    clauses: &mut Vec<String>,
    params: &mut Vec<SqlValue>,
    filter: &Value,
    camel: &str,
    snake: &str,
    column: &str,
) {
    if let Some(value) = json_str(filter, camel, snake) {
        if value != "all" {
            clauses.push(format!("{column} = ?"));
            params.push(SqlValue::Text(value));
        }
    }
}

fn clamp_page_limit(limit: Option<i64>) -> i64 {
    let raw = limit.unwrap_or(DEFAULT_PAGE_LIMIT);
    raw.clamp(1, MAX_PAGE_LIMIT)
}

fn json_get<'a>(v: &'a Value, camel: &str, snake: &str) -> Option<&'a Value> {
    if !v.is_object() {
        return None;
    }
    v.get(camel).or_else(|| {
        if camel != snake {
            v.get(snake)
        } else {
            None
        }
    })
}

fn json_str(v: &Value, camel: &str, snake: &str) -> Option<String> {
    match json_get(v, camel, snake) {
        Some(Value::String(s)) => Some(s.clone()),
        Some(Value::Number(n)) => Some(n.to_string()),
        Some(Value::Bool(b)) => Some(b.to_string()),
        _ => None,
    }
}

fn json_nonempty_str(v: &Value, camel: &str, snake: &str) -> Option<String> {
    json_str(v, camel, snake).and_then(|s| if s.is_empty() { None } else { Some(s) })
}

fn json_bool(v: &Value, camel: &str, snake: &str) -> Option<bool> {
    match json_get(v, camel, snake) {
        Some(Value::Bool(b)) => Some(*b),
        Some(Value::Number(n)) => n.as_i64().map(|i| i != 0),
        Some(Value::String(s)) => Some(!s.is_empty() && s != "false" && s != "0"),
        _ => None,
    }
}

fn json_i64(v: &Value, camel: &str, snake: &str) -> Option<i64> {
    match json_get(v, camel, snake) {
        Some(Value::Number(n)) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)),
        Some(Value::String(s)) => s.parse::<i64>().ok(),
        _ => None,
    }
}

fn decode_cursor(cursor: Option<&str>) -> i64 {
    let Some(cursor) = cursor.filter(|s| !s.is_empty()) else {
        return 0;
    };
    let Ok(bytes) = base64_decode(cursor) else {
        return 0;
    };
    let Ok(raw) = String::from_utf8(bytes) else {
        return 0;
    };
    match raw.parse::<f64>() {
        Ok(parsed) if parsed.is_finite() && parsed.fract() == 0.0 && parsed >= 0.0 => parsed as i64,
        _ => 0,
    }
}

fn encode_cursor(offset: i64) -> String {
    base64_encode(offset.to_string().as_bytes())
}

fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    let mut i = 0;
    while i < input.len() {
        let b0 = input[i];
        let b1 = if i + 1 < input.len() { input[i + 1] } else { 0 };
        let b2 = if i + 2 < input.len() { input[i + 2] } else { 0 };
        out.push(TABLE[(b0 >> 2) as usize] as char);
        out.push(TABLE[(((b0 & 0x03) << 4) | (b1 >> 4)) as usize] as char);
        if i + 1 < input.len() {
            out.push(TABLE[(((b1 & 0x0f) << 2) | (b2 >> 6)) as usize] as char);
        } else {
            out.push('=');
        }
        if i + 2 < input.len() {
            out.push(TABLE[(b2 & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
        i += 3;
    }
    out
}

fn base64_decode(input: &str) -> anyhow::Result<Vec<u8>> {
    fn val(c: u8) -> Option<u8> {
        match c {
            b'A'..=b'Z' => Some(c - b'A'),
            b'a'..=b'z' => Some(c - b'a' + 26),
            b'0'..=b'9' => Some(c - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    }
    let cleaned: Vec<u8> = input.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    if cleaned.len() % 4 != 0 {
        bail!("invalid base64");
    }
    let mut out = Vec::with_capacity(cleaned.len() / 4 * 3);
    let mut i = 0;
    while i < cleaned.len() {
        let c0 = cleaned[i];
        let c1 = cleaned[i + 1];
        let c2 = cleaned[i + 2];
        let c3 = cleaned[i + 3];
        let v0 = val(c0).ok_or_else(|| anyhow!("invalid base64"))?;
        let v1 = val(c1).ok_or_else(|| anyhow!("invalid base64"))?;
        out.push((v0 << 2) | (v1 >> 4));
        if c2 != b'=' {
            let v2 = val(c2).ok_or_else(|| anyhow!("invalid base64"))?;
            out.push(((v1 & 0x0f) << 4) | (v2 >> 2));
            if c3 != b'=' {
                let v3 = val(c3).ok_or_else(|| anyhow!("invalid base64"))?;
                out.push(((v2 & 0x03) << 6) | v3);
            }
        }
        i += 4;
    }
    Ok(out)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PaginatedSessions {
    items: Vec<SessionListItem>,
    next_cursor: Option<String>,
    total_count: i64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SessionListItem {
    id: String,
    source_id: String,
    agent: String,
    root_alias: String,
    external_id: String,
    parent_id: Option<String>,
    project_key: Option<String>,
    model: Option<String>,
    status: String,
    start_utc: Option<String>,
    end_utc: Option<String>,
    file_last_activity_utc: Option<String>,
    time_basis: String,
    duration_ms: Option<i64>,
    turns_count: i64,
    confirmed_requests: Option<i64>,
    known_total_input: Option<i64>,
    known_output: Option<i64>,
    latest_request_input: Option<i64>,
    input_semantics: String,
    usage_quality: String,
    tool_call_count: i64,
    tool_failure_count: i64,
    has_compaction: bool,
    has_truncation: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SessionTimelineResponse {
    session: SessionListItem,
    child_sessions: Vec<SessionListItem>,
    turns: Vec<TimelineTurnGroup>,
    unassigned_events: Vec<TimelineEventItem>,
    comparable_requests: Vec<ComparableRequest>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct TimelineTurnGroup {
    turn_id: String,
    external_id: Option<String>,
    sequence: i64,
    status: String,
    basis: String,
    started_at_utc: Option<String>,
    ended_at_utc: Option<String>,
    events: Vec<TimelineEventItem>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct TimelineEventItem {
    id: String,
    session_id: String,
    turn_id: Option<String>,
    request_id: Option<String>,
    kind: String,
    role: Option<String>,
    model: Option<String>,
    status: Option<String>,
    step_index: Option<i64>,
    occurred_at_utc: Option<String>,
    observed_at_utc: String,
    time_basis: String,
    quality: String,
    link_level: String,
    locator: EventLocator,
    adapter_version: String,
    summary: String,
    truncated: bool,
    has_compaction: bool,
    has_cancellation: bool,
    usage: Option<TimelineUsage>,
    tool_calls: Vec<TimelineToolCall>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct EventLocator {
    file_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    file_alias: Option<String>,
    generation: i64,
    offset: i64,
    byte_length: i64,
    ordinal: i64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct TimelineUsage {
    fact_key: String,
    scope: String,
    mode: String,
    semantics: String,
    counted: bool,
    metrics: UsageMetrics,
    formula_note: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct UsageMetrics {
    input: MetricValue,
    cache_read: MetricValue,
    cache_write: MetricValue,
    uncached: MetricValue,
    output: MetricValue,
    reasoning: MetricValue,
    total_input: MetricValue,
    #[serde(skip_serializing_if = "Option::is_none")]
    context_window: Option<MetricValue>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct MetricValue {
    value: Option<i64>,
    quality: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct TimelineToolCall {
    id: String,
    call_key: Option<String>,
    tool: String,
    server: Option<String>,
    status: String,
    duration_ms: Option<i64>,
    result_length: Option<i64>,
    link_level: String,
    begin_event_id: Option<String>,
    end_event_id: Option<String>,
    truncated: bool,
    is_mcp: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ComparableRequest {
    event_id: String,
    request_id: String,
    label: String,
    model: Option<String>,
    occurred_at_utc: Option<String>,
    input_value: Option<i64>,
    output_value: Option<i64>,
    semantics: String,
    sequence: i64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ContextComparisonResponse {
    session_id: String,
    from_event_id: String,
    to_event_id: String,
    from_model: Option<String>,
    to_model: Option<String>,
    from_input: MetricValue,
    from_output: MetricValue,
    to_input: MetricValue,
    net_delta_reference: MetricValue,
    formula_text: String,
    comparable: bool,
    view_mode: String,
    incomparable_reasons: Vec<String>,
    has_compaction_between: bool,
    has_model_switch: bool,
    has_branch_switch: bool,
    has_truncation: bool,
    estimation_method: String,
    categories: Vec<ContextCategoryDelta>,
    observed_estimate_total_delta: Option<i64>,
    unattributed_residual: MetricValue,
    estimation_exceeds_input: bool,
    intermediate_events: Vec<IntermediateEvent>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ContextCategoryDelta {
    category: String,
    label: String,
    from_chars: i64,
    to_chars: i64,
    delta_chars: i64,
    delta_bytes: i64,
    delta_token_estimate: Option<i64>,
    tokenizer_id: String,
    truncated: bool,
    evidence_event_ids: Vec<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct IntermediateEvent {
    event_id: String,
    kind: String,
    occurred_at_utc: Option<String>,
    summary: String,
    category: Option<String>,
    length_bytes: i64,
    truncated: bool,
}

struct UsageFactRow {
    event_id: String,
    fact_key: String,
    scope: String,
    mode: String,
    semantics: String,
    counted: bool,
    input_raw: Option<i64>,
    cache_read_raw: Option<i64>,
    cache_write_raw: Option<i64>,
    uncached_derived: Option<i64>,
    output_raw: Option<i64>,
    reasoning_raw: Option<i64>,
    total_input_value: Option<i64>,
    context_window_capacity: Option<i64>,
    quality_json: String,
    formula_note: String,
}

struct EventRow {
    id: String,
    session_id: String,
    turn_id: Option<String>,
    request_id: Option<String>,
    file_id: String,
    file_alias: String,
    generation: i64,
    offset: i64,
    byte_length: i64,
    ordinal: i64,
    kind: String,
    role: Option<String>,
    model: Option<String>,
    status: Option<String>,
    step_index: Option<i64>,
    time_utc: Option<String>,
    observed_utc: String,
    time_basis: String,
    quality: String,
    link_level: String,
    adapter_version: String,
    summary: String,
    truncated: bool,
    has_compaction: bool,
    has_cancellation: bool,
}

#[allow(dead_code)]
struct EventWithUsageRow {
    id: String,
    session_id: String,
    offset: i64,
    ordinal: i64,
    kind: String,
    model: Option<String>,
    time_utc: Option<String>,
    summary: String,
    truncated: bool,
    has_compaction: bool,
    semantics: Option<String>,
    input_raw: Option<i64>,
    total_input_value: Option<i64>,
    output_raw: Option<i64>,
}

struct ContextItemRow {
    event_id: String,
    category: String,
    length_chars: i64,
    length_bytes: i64,
    token_estimate: Option<i64>,
    tokenizer_id: String,
    truncated: bool,
}

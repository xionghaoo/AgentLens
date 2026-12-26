use std::collections::{HashMap, HashSet};
#[cfg(windows)]
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use anyhow::{anyhow, bail};
use rusqlite::types::Value as SqlValue;
use rusqlite::{params, params_from_iter, Connection, OpenFlags, OptionalExtension, Row};
use serde::Serialize;
use serde_json::{Map, Value};

const DEFAULT_PAGE_LIMIT: i64 = 50;
const MAX_PAGE_LIMIT: i64 = 200;
const DEFAULT_TIMELINE_PAGE_SIZE: i64 = 200;
const MAX_TIMELINE_PAGE_SIZE: i64 = 200;
const TOKENIZER_FALLBACK_ID: &str = "utf8_char_approx_v1";
const CONTEXT_ITEM_CHUNK_SIZE: usize = 500;
const TIMELINE_EVENT_ID_CHUNK_SIZE: usize = 200;
const TIMELINE_PAGE_CACHE_MAX_SESSIONS: usize = 2;
#[cfg(test)]
const TIMELINE_QA_COMPARE_PAGE_SIZE: i64 = 1000;

const TIMELINE_WITHIN_TURN_ORDER_SQL: &str = "CASE WHEN e.time_utc IS NULL THEN 1 ELSE 0 END ASC,
           e.time_utc ASC,
           f.generation ASC,
           e.offset ASC,
           e.ordinal ASC,
           e.id ASC";

const TIMELINE_GLOBAL_ORDER_SQL: &str = "CASE WHEN e.time_utc IS NULL THEN 1 ELSE 0 END ASC,
           e.time_utc ASC,
           f.generation ASC,
           e.offset ASC,
           e.ordinal ASC,
           e.id ASC";

#[cfg(test)]
const TIMELINE_DISPLAY_ORDER_SQL: &str = "CASE WHEN t.sequence IS NULL THEN 1 ELSE 0 END ASC,
           t.sequence ASC,
           CASE WHEN e.time_utc IS NULL THEN 1 ELSE 0 END ASC,
           e.time_utc ASC,
           f.generation ASC,
           e.offset ASC,
           e.ordinal ASC,
           e.id ASC";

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
    let query = if p.is_object() { p } else { &Value::Null };
    let comparable_only =
        json_bool(query, "comparableRequestsOnly", "comparable_requests_only").unwrap_or(false);
    let page = json_i64(query, "page", "page");
    let page_size = json_i64(query, "pageSize", "page_size");
    if comparable_only {
        return get_session_timeline_comparable_only(db, query);
    }
    if page.is_some() || page_size.is_some() {
        return get_session_timeline_page(db, query);
    }
    get_session_timeline_full(db, query)
}

fn get_session_timeline_full(db: &mut Connection, p: &Value) -> anyhow::Result<Value> {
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
             ORDER BY CASE WHEN e.time_utc IS NULL THEN 1 ELSE 0 END ASC, e.time_utc ASC, f.generation ASC, e.offset ASC, e.ordinal ASC, e.id ASC",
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
        event_count: None,
        comparable_request_count: None,
        pagination: None,
        turn_index: None,
    })?)
}

fn get_session_timeline_comparable_only(db: &mut Connection, p: &Value) -> anyhow::Result<Value> {
    let session_id = require_session_id(p)?;
    let session = load_timeline_session(db, &session_id)?;
    let child_sessions = load_timeline_child_sessions(db, &session_id)?;
    let event_count = count_session_events(db, &session_id)?;
    let comparable_requests = load_comparable_requests(db, &session_id, session.model.as_deref())?;
    let comparable_request_count = comparable_requests.len() as i64;
    Ok(serde_json::to_value(SessionTimelineResponse {
        session,
        child_sessions,
        turns: Vec::new(),
        unassigned_events: Vec::new(),
        comparable_requests,
        event_count: Some(event_count),
        comparable_request_count: Some(comparable_request_count),
        pagination: None,
        turn_index: None,
    })?)
}

fn get_session_timeline_page(db: &mut Connection, p: &Value) -> anyhow::Result<Value> {
    let session_id = require_session_id(p)?;
    let page_size = clamp_timeline_page_size(json_i64(p, "pageSize", "page_size"));
    let requested_page = json_i64(p, "page", "page").unwrap_or(1).max(1);
    let locate_event_id = json_nonempty_str(p, "locateEventId", "locate_event_id");
    let include_comparable =
        json_bool(p, "includeComparableRequests", "include_comparable_requests").unwrap_or(false);
    with_timeline_page_cache(db, &session_id, |cache| {
        render_session_timeline_page(
            cache,
            db,
            &session_id,
            page_size,
            requested_page,
            locate_event_id.as_deref(),
            include_comparable,
        )
    })
}

fn with_timeline_page_cache<T>(
    db: &Connection,
    session_id: &str,
    use_cache: impl FnOnce(&TimelinePageCache) -> anyhow::Result<T>,
) -> anyhow::Result<T> {
    let lookup = timeline_cache_lookup(db);
    let mut cache_guard = lock_timeline_page_cache();
    if let Some(lookup_key) = lookup.as_ref() {
        if reuse_timeline_page_cache(&mut cache_guard, lookup_key, session_id) {
            let cache = cache_guard.last().expect("timeline cache entry");
            return use_cache(cache);
        }
    }
    let observer_snapshot = lookup
        .as_ref()
        .and_then(open_timeline_observer_snapshot);
    let built = build_timeline_page_cache(db, session_id)?;
    if let (Some(lookup_key), Some((observer, version_before))) = (lookup, observer_snapshot) {
        if let Some(data_version) =
            finish_timeline_observer_snapshot(&lookup_key, &observer, version_before)
        {
            store_timeline_page_cache(
                &mut cache_guard,
                lookup_key,
                built,
                observer,
                data_version,
            );
            let cache = cache_guard.last().expect("timeline cache entry");
            return use_cache(cache);
        }
        drop(cache_guard);
        return use_cache(&built);
    }
    drop(cache_guard);
    use_cache(&built)
}

fn render_session_timeline_page(
    cache: &TimelinePageCache,
    db: &Connection,
    session_id: &str,
    page_size: i64,
    requested_page: i64,
    locate_event_id: Option<&str>,
    include_comparable: bool,
) -> anyhow::Result<Value> {
    let total_events = cache.total_events;
    let total_pages = timeline_total_pages(total_events, page_size);
    let page = requested_page.min(total_pages);
    let start_index = (page - 1) * page_size;
    let (turn_index, turn_event_count, unassigned_event_count, unassigned_start_index) =
        build_turn_index(&cache.turns, &cache.turn_event_counts, total_events);
    let page_event_ids = collect_timeline_page_event_ids(cache, start_index, page_size);
    let page_rows = load_events_by_ordered_ids(db, &page_event_ids)?;
    let mut usage_by_event = load_usage_for_event_ids(db, &page_event_ids)?;
    let mut tools_by_event = load_tool_calls_for_event_ids(db, session_id, &page_event_ids)?;
    let turn_lookup: HashMap<String, TimelineTurnRow> = cache
        .turns
        .iter()
        .map(|turn| (turn.id.clone(), turn.clone()))
        .collect();
    let mut turns: Vec<TimelineTurnGroup> = Vec::new();
    let mut page_turn_index: HashMap<String, usize> = HashMap::new();
    let mut unassigned_events: Vec<TimelineEventItem> = Vec::new();
    for event_row in page_rows {
        let usage = usage_by_event.remove(&event_row.id);
        let tool_calls = tools_by_event.remove(&event_row.id).unwrap_or_default();
        let turn_id = event_row.turn_id.clone();
        let item = map_timeline_event_item(event_row, usage, tool_calls);
        if let Some(assigned_turn_id) = turn_id.as_ref() {
            if let Some(turn_meta) = turn_lookup.get(assigned_turn_id) {
                if let Some(idx) = page_turn_index.get(assigned_turn_id) {
                    turns[*idx].events.push(item);
                    continue;
                }
                page_turn_index.insert(assigned_turn_id.clone(), turns.len());
                turns.push(TimelineTurnGroup {
                    turn_id: turn_meta.id.clone(),
                    external_id: turn_meta.external_id.clone(),
                    sequence: turn_meta.sequence,
                    status: turn_meta.status.clone(),
                    basis: turn_meta.basis.clone(),
                    started_at_utc: turn_meta.start_utc.clone(),
                    ended_at_utc: turn_meta.end_utc.clone(),
                    events: vec![item],
                });
                continue;
            }
        }
        unassigned_events.push(item);
    }
    let session = cache.session.clone();
    let child_sessions = cache.child_sessions.clone();
    let comparable_requests = if include_comparable {
        load_comparable_requests(db, session_id, session.model.as_deref())?
    } else {
        Vec::new()
    };
    let comparable_request_count = if include_comparable {
        comparable_requests.len() as i64
    } else {
        cache.comparable_request_count
    };
    let selected_event_global_index = locate_event_id
        .and_then(|event_id| locate_timeline_event_index_cached(cache, event_id));
    let selected_event_page = selected_event_global_index.map(|idx| (idx / page_size) + 1);
    let end_index = start_index + page_event_ids.len() as i64;
    Ok(serde_json::to_value(SessionTimelineResponse {
        session,
        child_sessions,
        turns,
        unassigned_events,
        comparable_requests,
        event_count: Some(total_events),
        comparable_request_count: Some(comparable_request_count),
        pagination: Some(TimelinePagination {
            page,
            page_size,
            total_events,
            total_pages,
            start_index,
            end_index,
            turn_event_count,
            unassigned_event_count,
            unassigned_start_index,
            selected_event_global_index,
            selected_event_page,
        }),
        turn_index: Some(turn_index),
    })?)
}

fn require_session_id(p: &Value) -> anyhow::Result<String> {
    json_str(p, "sessionId", "session_id")
        .filter(|s| !s.is_empty())
        .ok_or_else(|| anyhow!("SESSION_NOT_FOUND:"))
}

fn load_timeline_session(db: &Connection, session_id: &str) -> anyhow::Result<SessionListItem> {
    let select_cols = SESSION_AGG_SELECT.replace("{latest}", LATEST_REQUEST_INPUT_SUBQUERY);
    let session_sql = format!(
        "SELECT
      {select_cols}
     FROM sessions s
     JOIN sources src ON src.id = s.source_id
     WHERE s.id = ?"
    );
    let mut stmt = db.prepare(&session_sql)?;
    let mut rows = stmt.query_map([session_id], map_session_row)?;
    match rows.next() {
        Some(row) => Ok(row?),
        None => bail!("SESSION_NOT_FOUND:{session_id}"),
    }
}

fn load_timeline_child_sessions(
    db: &Connection,
    session_id: &str,
) -> anyhow::Result<Vec<SessionListItem>> {
    let child_cols = CHILD_SESSION_AGG_SELECT.replace("{latest}", LATEST_REQUEST_INPUT_SUBQUERY);
    let child_sql = format!(
        "SELECT
      {child_cols}
     FROM sessions s
     JOIN sources src ON src.id = s.source_id
     WHERE s.parent_id = ?"
    );
    let mut stmt = db.prepare(&child_sql)?;
    let rows = stmt.query_map([session_id], map_session_row)?;
    let mut items = Vec::new();
    for row in rows {
        items.push(row?);
    }
    Ok(items)
}

fn clamp_timeline_page_size(page_size: Option<i64>) -> i64 {
    page_size
        .unwrap_or(DEFAULT_TIMELINE_PAGE_SIZE)
        .clamp(1, MAX_TIMELINE_PAGE_SIZE)
}

fn timeline_total_pages(total_events: i64, page_size: i64) -> i64 {
    if total_events <= 0 {
        1
    } else {
        (total_events + page_size - 1) / page_size
    }
}

fn count_session_events(db: &Connection, session_id: &str) -> anyhow::Result<i64> {
    let count = db.query_row(
        "SELECT COUNT(*) FROM events WHERE session_id = ?",
        [session_id],
        |row| row.get(0),
    )?;
    Ok(count)
}

#[derive(Clone)]
struct TimelineTurnRow {
    id: String,
    external_id: Option<String>,
    sequence: i64,
    status: String,
    basis: String,
    start_utc: Option<String>,
    end_utc: Option<String>,
}

fn load_timeline_turns(db: &Connection, session_id: &str) -> anyhow::Result<Vec<TimelineTurnRow>> {
    let mut stmt = db.prepare(
        "SELECT id, external_id, sequence, status, basis, start_utc, end_utc
         FROM turns WHERE session_id = ? ORDER BY sequence ASC, id ASC",
    )?;
    let rows = stmt.query_map([session_id], |row| {
        Ok(TimelineTurnRow {
            id: row.get(0)?,
            external_id: row.get(1)?,
            sequence: row.get(2)?,
            status: row.get(3)?,
            basis: row.get(4)?,
            start_utc: row.get(5)?,
            end_utc: row.get(6)?,
        })
    })?;
    let mut turns = Vec::new();
    for row in rows {
        turns.push(row?);
    }
    Ok(turns)
}

fn build_turn_index(
    turns: &[TimelineTurnRow],
    turn_event_counts: &HashMap<String, i64>,
    total_events: i64,
) -> (Vec<TimelineTurnIndexItem>, i64, i64, Option<i64>) {
    let mut turn_index = Vec::with_capacity(turns.len());
    let mut next_index: i64 = 0;
    let mut turn_event_count: i64 = 0;
    for turn in turns {
        let event_count = *turn_event_counts.get(&turn.id).unwrap_or(&0);
        let first_global_index = if event_count > 0 {
            Some(next_index)
        } else {
            None
        };
        if event_count > 0 {
            next_index += event_count;
            turn_event_count += event_count;
        }
        turn_index.push(TimelineTurnIndexItem {
            turn_id: turn.id.clone(),
            external_id: turn.external_id.clone(),
            sequence: turn.sequence,
            status: turn.status.clone(),
            basis: turn.basis.clone(),
            started_at_utc: turn.start_utc.clone(),
            ended_at_utc: turn.end_utc.clone(),
            event_count,
            first_global_index,
        });
    }
    let unassigned_event_count = (total_events - turn_event_count).max(0);
    let unassigned_start_index = if unassigned_event_count > 0 {
        Some(next_index)
    } else {
        None
    };
    (
        turn_index,
        turn_event_count,
        unassigned_event_count,
        unassigned_start_index,
    )
}

struct TimelineCacheLookup {
    path: String,
    identity: String,
}

struct TimelinePageCache {
    db_path: String,
    db_identity: String,
    session_id: String,
    data_version: i64,
    observer: Option<Connection>,
    session: SessionListItem,
    child_sessions: Vec<SessionListItem>,
    turns: Vec<TimelineTurnRow>,
    turn_event_counts: HashMap<String, i64>,
    page_unassigned_event_count: i64,
    total_events: i64,
    comparable_request_count: i64,
    turn_ordered_ids: HashMap<String, Vec<String>>,
    unassigned_ordered_ids: Vec<String>,
}

static TIMELINE_PAGE_CACHE: OnceLock<Mutex<Vec<TimelinePageCache>>> = OnceLock::new();

fn lock_timeline_page_cache() -> std::sync::MutexGuard<'static, Vec<TimelinePageCache>> {
    TIMELINE_PAGE_CACHE
        .get_or_init(|| Mutex::new(Vec::new()))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn is_memory_database_path(path: &str) -> bool {
    let trimmed = path.trim();
    trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case(":memory:")
        || trimmed.contains("mode=memory")
}

fn normalize_database_path(path: &str) -> String {
    let path_buf = PathBuf::from(path);
    std::fs::canonicalize(&path_buf)
        .unwrap_or(path_buf)
        .to_string_lossy()
        .into_owned()
}

fn timeline_physical_file_identity(path: &Path) -> Option<String> {
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        #[repr(C)]
        struct FileTime {
            low: u32,
            high: u32,
        }
        #[repr(C)]
        struct ByHandleFileInformation {
            file_attributes: u32,
            creation_time: FileTime,
            last_access_time: FileTime,
            last_write_time: FileTime,
            volume_serial_number: u32,
            file_size_high: u32,
            file_size_low: u32,
            number_of_links: u32,
            file_index_high: u32,
            file_index_low: u32,
        }
        extern "system" {
            fn GetFileInformationByHandle(
                handle: *mut std::ffi::c_void,
                info: *mut ByHandleFileInformation,
            ) -> i32;
        }
        let file = File::open(path).ok()?;
        let mut info = ByHandleFileInformation {
            file_attributes: 0,
            creation_time: FileTime { low: 0, high: 0 },
            last_access_time: FileTime { low: 0, high: 0 },
            last_write_time: FileTime { low: 0, high: 0 },
            volume_serial_number: 0,
            file_size_high: 0,
            file_size_low: 0,
            number_of_links: 0,
            file_index_high: 0,
            file_index_low: 0,
        };
        let ok = unsafe {
            GetFileInformationByHandle(file.as_raw_handle() as *mut std::ffi::c_void, &mut info)
        };
        if ok == 0 {
            return None;
        }
        let ino = ((info.file_index_high as u64) << 32) | (info.file_index_low as u64);
        return Some(format!("{}:{}", info.volume_serial_number, ino));
    }
    #[cfg(not(windows))]
    {
        use std::os::unix::fs::MetadataExt;
        let meta = std::fs::metadata(path).ok()?;
        Some(format!("{}:{}", meta.dev(), meta.ino()))
    }
}

fn timeline_cache_lookup(db: &Connection) -> Option<TimelineCacheLookup> {
    if !db.is_autocommit() {
        return None;
    }
    let raw_path = db.path()?;
    if is_memory_database_path(raw_path) {
        return None;
    }
    let path = normalize_database_path(raw_path);
    let identity = timeline_physical_file_identity(Path::new(&path))?;
    Some(TimelineCacheLookup { path, identity })
}

fn open_timeline_observer_connection(path: &str) -> Option<Connection> {
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .ok()?;
    conn.busy_timeout(std::time::Duration::from_millis(5000)).ok()?;
    conn.execute_batch("PRAGMA query_only = ON;").ok()?;
    Some(conn)
}

fn read_timeline_observer_data_version(conn: &Connection) -> Option<i64> {
    conn.query_row("PRAGMA data_version", [], |row| row.get(0)).ok()
}

fn timeline_cache_identity_matches(cache: &TimelinePageCache, lookup: &TimelineCacheLookup) -> bool {
    cache.db_path == lookup.path && cache.db_identity == lookup.identity
}

fn reuse_timeline_page_cache(
    caches: &mut Vec<TimelinePageCache>,
    lookup: &TimelineCacheLookup,
    session_id: &str,
) -> bool {
    caches.retain(|cache| cache.db_path != lookup.path || cache.db_identity == lookup.identity);
    let Some(index) = caches.iter().position(|cache| {
        timeline_cache_identity_matches(cache, lookup) && cache.session_id == session_id
    }) else {
        return false;
    };
    let current_identity = timeline_physical_file_identity(Path::new(&lookup.path));
    if current_identity.as_deref() != Some(lookup.identity.as_str()) {
        caches.retain(|cache| cache.db_identity != lookup.identity);
        return false;
    }
    let Some(observer) = caches[index].observer.as_ref() else {
        caches.retain(|cache| !timeline_cache_identity_matches(cache, lookup));
        return false;
    };
    let Some(current_version) = read_timeline_observer_data_version(observer) else {
        caches.retain(|cache| !timeline_cache_identity_matches(cache, lookup));
        return false;
    };
    if caches[index].data_version != current_version {
        caches.retain(|cache| !timeline_cache_identity_matches(cache, lookup));
        return false;
    }
    let entry = caches.remove(index);
    caches.push(entry);
    true
}

fn open_timeline_observer_snapshot(lookup: &TimelineCacheLookup) -> Option<(Connection, i64)> {
    let current_identity = timeline_physical_file_identity(Path::new(&lookup.path))?;
    if current_identity != lookup.identity {
        return None;
    }
    let observer = open_timeline_observer_connection(&lookup.path)?;
    let version = read_timeline_observer_data_version(&observer)?;
    Some((observer, version))
}

fn finish_timeline_observer_snapshot(
    lookup: &TimelineCacheLookup,
    observer: &Connection,
    version_before: i64,
) -> Option<i64> {
    let current_identity = timeline_physical_file_identity(Path::new(&lookup.path))?;
    if current_identity != lookup.identity {
        return None;
    }
    let version_after = read_timeline_observer_data_version(observer)?;
    if version_before != version_after {
        return None;
    }
    Some(version_after)
}

fn store_timeline_page_cache(
    caches: &mut Vec<TimelinePageCache>,
    lookup: TimelineCacheLookup,
    mut cache: TimelinePageCache,
    observer: Connection,
    data_version: i64,
) {
    cache.db_path = lookup.path.clone();
    cache.db_identity = lookup.identity.clone();
    cache.data_version = data_version;
    cache.observer = Some(observer);
    caches.retain(|entry| {
        entry.db_path != lookup.path
            || entry.db_identity != lookup.identity
            || entry.session_id != cache.session_id
    });
    caches.retain(|entry| entry.db_path != lookup.path || entry.db_identity == lookup.identity);
    caches.push(cache);
    while caches.len() > TIMELINE_PAGE_CACHE_MAX_SESSIONS {
        caches.remove(0);
    }
}

fn load_session_thin_timeline_events(
    db: &Connection,
    session_id: &str,
) -> anyhow::Result<Vec<(String, Option<String>)>> {
    let sql = format!(
        "SELECT e.id, e.turn_id
         FROM events e
         JOIN files f ON f.id = e.file_id
         WHERE e.session_id = ?
         ORDER BY {TIMELINE_WITHIN_TURN_ORDER_SQL}"
    );
    let mut stmt = db.prepare(&sql)?;
    let rows = stmt.query_map([session_id], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
    })?;
    let mut events = Vec::new();
    for row in rows {
        events.push(row?);
    }
    Ok(events)
}

fn bucket_timeline_events(
    turns: &[TimelineTurnRow],
    events: Vec<(String, Option<String>)>,
) -> (
    HashMap<String, Vec<String>>,
    Vec<String>,
    HashMap<String, i64>,
    i64,
    i64,
) {
    let known_turn_ids: HashSet<&str> = turns.iter().map(|turn| turn.id.as_str()).collect();
    let mut turn_ordered_ids: HashMap<String, Vec<String>> = HashMap::new();
    let mut unassigned_ordered_ids = Vec::new();
    for (event_id, turn_id) in events {
        if let Some(assigned_turn_id) = turn_id.as_deref() {
            if known_turn_ids.contains(assigned_turn_id) {
                turn_ordered_ids
                    .entry(assigned_turn_id.to_string())
                    .or_default()
                    .push(event_id);
                continue;
            }
        }
        unassigned_ordered_ids.push(event_id);
    }
    let mut turn_event_counts = HashMap::new();
    let mut assigned_event_count: i64 = 0;
    for turn in turns {
        let event_count = turn_ordered_ids
            .get(&turn.id)
            .map(|ids| ids.len() as i64)
            .unwrap_or(0);
        if event_count > 0 {
            turn_event_counts.insert(turn.id.clone(), event_count);
            assigned_event_count += event_count;
        }
    }
    let unassigned_event_count = unassigned_ordered_ids.len() as i64;
    let total_events = assigned_event_count + unassigned_event_count;
    (
        turn_ordered_ids,
        unassigned_ordered_ids,
        turn_event_counts,
        unassigned_event_count,
        total_events,
    )
}

fn build_timeline_page_cache(
    db: &Connection,
    session_id: &str,
) -> anyhow::Result<TimelinePageCache> {
    let session = load_timeline_session(db, session_id)?;
    let child_sessions = load_timeline_child_sessions(db, session_id)?;
    let turns = load_timeline_turns(db, session_id)?;
    let thin_events = load_session_thin_timeline_events(db, session_id)?;
    let (
        turn_ordered_ids,
        unassigned_ordered_ids,
        turn_event_counts,
        page_unassigned_event_count,
        total_events,
    ) = bucket_timeline_events(&turns, thin_events);
    let comparable_request_count = count_comparable_requests(db, session_id)?;
    Ok(TimelinePageCache {
        db_path: String::new(),
        db_identity: String::new(),
        session_id: session_id.to_string(),
        data_version: 0,
        observer: None,
        session,
        child_sessions,
        turns,
        turn_event_counts,
        page_unassigned_event_count,
        total_events,
        comparable_request_count,
        turn_ordered_ids,
        unassigned_ordered_ids,
    })
}

fn append_page_ids_from_bucket(
    page_ids: &mut Vec<String>,
    bucket_ids: &[String],
    bucket_start: i64,
    start_index: i64,
    end_index: i64,
) {
    let bucket_end = bucket_start + bucket_ids.len() as i64;
    if bucket_end <= start_index || bucket_start >= end_index {
        return;
    }
    let local_start = (start_index - bucket_start).max(0) as usize;
    let local_end = (end_index - bucket_start).min(bucket_ids.len() as i64) as usize;
    if local_start < local_end && local_end <= bucket_ids.len() {
        page_ids.extend(bucket_ids[local_start..local_end].iter().cloned());
    }
}

fn collect_timeline_page_event_ids(
    cache: &TimelinePageCache,
    start_index: i64,
    page_size: i64,
) -> Vec<String> {
    let end_index = start_index + page_size;
    let mut page_ids = Vec::new();
    let mut bucket_start: i64 = 0;
    for turn in &cache.turns {
        let ids = cache
            .turn_ordered_ids
            .get(&turn.id)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        if ids.is_empty() {
            continue;
        }
        let bucket_end = bucket_start + ids.len() as i64;
        if bucket_end > start_index && bucket_start < end_index {
            append_page_ids_from_bucket(&mut page_ids, ids, bucket_start, start_index, end_index);
        }
        bucket_start = bucket_end;
        if bucket_start >= end_index {
            return page_ids;
        }
    }
    if cache.page_unassigned_event_count > 0 && bucket_start < end_index {
        append_page_ids_from_bucket(
            &mut page_ids,
            &cache.unassigned_ordered_ids,
            bucket_start,
            start_index,
            end_index,
        );
    }
    page_ids
}

#[cfg(test)]
fn load_timeline_page_display_ids(
    db: &Connection,
    session_id: &str,
    start_index: i64,
    page_size: i64,
) -> anyhow::Result<Vec<String>> {
    with_timeline_page_cache(db, session_id, |cache| {
        Ok(collect_timeline_page_event_ids(cache, start_index, page_size))
    })
}

fn load_events_by_ordered_ids(
    db: &Connection,
    event_ids: &[String],
) -> anyhow::Result<Vec<EventRow>> {
    if event_ids.is_empty() {
        return Ok(Vec::new());
    }
    let mut by_id: HashMap<String, EventRow> = HashMap::with_capacity(event_ids.len());
    for chunk in event_ids.chunks(TIMELINE_EVENT_ID_CHUNK_SIZE) {
        let placeholders = vec!["?"; chunk.len()].join(",");
        let sql = format!(
            "SELECT e.id, e.session_id, e.turn_id, e.request_id, e.file_id, f.file_alias, f.generation,
                    e.offset, e.byte_length, e.ordinal, e.kind, e.role, e.model, e.status, e.step_index,
                    e.time_utc, e.observed_utc, e.time_basis, e.quality, e.link_level, e.adapter_version,
                    e.summary, e.truncated, e.has_compaction, e.has_cancellation
             FROM events e
             JOIN files f ON f.id = e.file_id
             WHERE e.id IN ({placeholders})"
        );
        let mut stmt = db.prepare(&sql)?;
        let rows = stmt.query_map(params_from_iter(chunk.iter()), map_event_row)?;
        for row in rows {
            let event_row = row?;
            by_id.insert(event_row.id.clone(), event_row);
        }
    }
    let mut events = Vec::with_capacity(event_ids.len());
    for event_id in event_ids {
        if let Some(event_row) = by_id.remove(event_id) {
            events.push(event_row);
        }
    }
    Ok(events)
}

fn load_usage_for_event_ids(
    db: &Connection,
    event_ids: &[String],
) -> anyhow::Result<HashMap<String, TimelineUsage>> {
    let mut usage_by_event = HashMap::new();
    if event_ids.is_empty() {
        return Ok(usage_by_event);
    }
    for chunk in event_ids.chunks(TIMELINE_EVENT_ID_CHUNK_SIZE) {
        let placeholders = vec!["?"; chunk.len()].join(",");
        let sql = format!(
            "SELECT event_id, fact_key, scope, mode, semantics, counted,
                    input_raw, cache_read_raw, cache_write_raw, uncached_derived,
                    output_raw, reasoning_raw, total_input_value, context_window_capacity,
                    quality_json, formula_note
             FROM usage_facts
             WHERE event_id IN ({placeholders})"
        );
        let mut stmt = db.prepare(&sql)?;
        let rows = stmt.query_map(params_from_iter(chunk.iter()), |row| {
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
    Ok(usage_by_event)
}

fn load_tool_calls_for_event_ids(
    db: &Connection,
    session_id: &str,
    event_ids: &[String],
) -> anyhow::Result<HashMap<String, Vec<TimelineToolCall>>> {
    let mut tools_by_event: HashMap<String, Vec<TimelineToolCall>> = HashMap::new();
    if event_ids.is_empty() {
        return Ok(tools_by_event);
    }
    let page_ids: HashMap<&str, ()> = event_ids.iter().map(|id| (id.as_str(), ())).collect();
    for chunk in event_ids.chunks(TIMELINE_EVENT_ID_CHUNK_SIZE) {
        let placeholders = vec!["?"; chunk.len()].join(",");
        let sql = format!(
            "SELECT id, call_key, begin_event_id, end_event_id, tool, server, is_mcp, status, link_level, duration_ms, result_length, truncated
             FROM tool_calls
             WHERE session_id = ?
               AND (
                 begin_event_id IN ({placeholders})
                 OR (begin_event_id IS NULL AND end_event_id IN ({placeholders}))
               )"
        );
        let mut params: Vec<SqlValue> = Vec::with_capacity(chunk.len() * 2 + 1);
        params.push(SqlValue::Text(session_id.to_string()));
        for id in chunk {
            params.push(SqlValue::Text(id.clone()));
        }
        for id in chunk {
            params.push(SqlValue::Text(id.clone()));
        }
        let mut stmt = db.prepare(&sql)?;
        let rows = stmt.query_map(params_from_iter(params.iter()), |row| {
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
                if page_ids.contains_key(evt_id.as_str()) {
                    tools_by_event.entry(evt_id).or_default().push(mapped);
                }
            }
        }
    }
    Ok(tools_by_event)
}

fn map_timeline_event_item(
    er: EventRow,
    usage: Option<TimelineUsage>,
    tool_calls: Vec<TimelineToolCall>,
) -> TimelineEventItem {
    TimelineEventItem {
        id: er.id,
        session_id: er.session_id,
        turn_id: er.turn_id,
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
    }
}

fn load_session_usage_map(
    db: &Connection,
    session_id: &str,
) -> anyhow::Result<HashMap<String, UsageFactRow>> {
    let mut stmt = db.prepare(
        "SELECT event_id, fact_key, scope, mode, semantics, counted,
                input_raw, cache_read_raw, cache_write_raw, uncached_derived,
                output_raw, reasoning_raw, total_input_value, context_window_capacity,
                quality_json, formula_note
         FROM usage_facts
         WHERE session_id = ?",
    )?;
    let rows = stmt.query_map([session_id], |row| {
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
    let mut usage_by_event = HashMap::new();
    for row in rows {
        let usage_row = row?;
        usage_by_event.insert(usage_row.event_id.clone(), usage_row);
    }
    Ok(usage_by_event)
}

fn is_comparable_usage(usage: &UsageFactRow) -> bool {
    usage.counted && (usage.scope == "request" || usage.scope == "step")
}

fn count_comparable_requests(db: &Connection, session_id: &str) -> anyhow::Result<i64> {
    let mut stmt = db.prepare(
        "SELECT event_id, scope, counted
         FROM usage_facts
         WHERE session_id = ?",
    )?;
    let rows = stmt.query_map([session_id], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, i64>(2)? != 0,
        ))
    })?;
    let mut usage_by_event: HashMap<String, (String, bool)> = HashMap::new();
    for row in rows {
        let (event_id, scope, counted) = row?;
        usage_by_event.insert(event_id, (scope, counted));
    }
    let mut count = 0;
    for (scope, counted) in usage_by_event.values() {
        if *counted && (scope == "request" || scope == "step") {
            count += 1;
        }
    }
    Ok(count)
}

fn load_comparable_requests(
    db: &Connection,
    session_id: &str,
    session_model: Option<&str>,
) -> anyhow::Result<Vec<ComparableRequest>> {
    let usage_by_event = load_session_usage_map(db, session_id)?;
    let sql = format!(
        "SELECT e.id, e.request_id, e.model, e.time_utc
         FROM events e
         JOIN files f ON f.id = e.file_id
         WHERE e.session_id = ?
         ORDER BY {TIMELINE_GLOBAL_ORDER_SQL}"
    );
    let mut stmt = db.prepare(&sql)?;
    let rows = stmt.query_map([session_id], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, Option<String>>(1)?,
            row.get::<_, Option<String>>(2)?,
            row.get::<_, Option<String>>(3)?,
        ))
    })?;
    let mut comparable_requests = Vec::new();
    let mut req_seq: i64 = 0;
    for row in rows {
        let (event_id, request_id, model, time_utc) = row?;
        let Some(usage_row) = usage_by_event.get(&event_id) else {
            continue;
        };
        if !is_comparable_usage(usage_row) {
            continue;
        }
        req_seq += 1;
        comparable_requests.push(build_comparable_request(
            event_id,
            request_id,
            model,
            time_utc,
            session_model,
            usage_row,
            req_seq,
        ));
    }
    Ok(comparable_requests)
}

fn build_comparable_request(
    event_id: String,
    request_id: Option<String>,
    event_model: Option<String>,
    occurred_at_utc: Option<String>,
    session_model: Option<&str>,
    usage_row: &UsageFactRow,
    req_seq: i64,
) -> ComparableRequest {
    let usage = map_usage(usage_row);
    let model = event_model
        .clone()
        .or_else(|| session_model.map(|value| value.to_string()));
    let input_label = match usage.metrics.input.value {
        Some(v) => format!(" (输入 {v})"),
        None => String::new(),
    };
    let model_label = event_model
        .or_else(|| session_model.map(|value| value.to_string()))
        .unwrap_or_else(|| "未知模型".to_string());
    ComparableRequest {
        event_id,
        request_id: request_id.unwrap_or_else(|| format!("#{req_seq}")),
        label: format!("#{req_seq} · {model_label}{input_label}"),
        model,
        occurred_at_utc,
        input_value: usage
            .metrics
            .total_input
            .value
            .or(usage.metrics.input.value),
        output_value: usage.metrics.output.value,
        semantics: usage.semantics,
        sequence: req_seq,
    }
}

fn locate_timeline_event_index_cached(cache: &TimelinePageCache, event_id: &str) -> Option<i64> {
    let mut bucket_start: i64 = 0;
    for turn in &cache.turns {
        let ids = cache
            .turn_ordered_ids
            .get(&turn.id)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        if let Some(offset) = ids.iter().position(|id| id == event_id) {
            return Some(bucket_start + offset as i64);
        }
        bucket_start += ids.len() as i64;
    }
    cache
        .unassigned_ordered_ids
        .iter()
        .position(|id| id == event_id)
        .map(|offset| bucket_start + offset as i64)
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

#[derive(Clone, Serialize)]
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
    #[serde(skip_serializing_if = "Option::is_none")]
    event_count: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    comparable_request_count: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pagination: Option<TimelinePagination>,
    #[serde(skip_serializing_if = "Option::is_none")]
    turn_index: Option<Vec<TimelineTurnIndexItem>>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct TimelinePagination {
    page: i64,
    page_size: i64,
    total_events: i64,
    total_pages: i64,
    start_index: i64,
    end_index: i64,
    turn_event_count: i64,
    unassigned_event_count: i64,
    unassigned_start_index: Option<i64>,
    selected_event_global_index: Option<i64>,
    selected_event_page: Option<i64>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct TimelineTurnIndexItem {
    turn_id: String,
    external_id: Option<String>,
    sequence: i64,
    status: String,
    basis: String,
    started_at_utc: Option<String>,
    ended_at_utc: Option<String>,
    event_count: i64,
    first_global_index: Option<i64>,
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

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::{params, Connection, OpenFlags, OptionalExtension};
    use serde_json::json;
    use std::path::Path;
    use std::time::Instant;

    const TEST_SOURCE_ID: &str = "src-timeline";
    const TEST_FILE_ID: &str = "file-timeline";
    const TEST_SESSION_ID: &str = "ses-timeline";

    fn open_memory() -> Connection {
        crate::db::open(Path::new(":memory:")).expect("open memory db")
    }

    fn seed_base(db: &Connection) {
        db.execute(
            "INSERT INTO sources(id, agent, root_alias, adapter_version, capabilities_json, state, created_utc)
             VALUES(?1, 'codex', 'codex-alias', 'test', '{}', 'active', '2026-01-01T00:00:00Z')",
            params![TEST_SOURCE_ID],
        )
        .expect("insert source");
        db.execute(
            "INSERT INTO files(id, source_id, physical_id, relative_path, file_alias, generation, active)
             VALUES(?1, ?2, 'phys-timeline', 'synthetic.jsonl', 'alias.jsonl', 1, 1)",
            params![TEST_FILE_ID, TEST_SOURCE_ID],
        )
        .expect("insert file");
        db.execute(
            "INSERT INTO sessions(id, source_id, external_id, project_key, model, status, start_utc, end_utc, time_basis)
             VALUES(?1, ?2, 'ext-timeline', 'proj', 'gpt-test', 'completed', '2026-01-01T00:00:00Z', '2026-01-01T01:00:00Z', 'source')",
            params![TEST_SESSION_ID, TEST_SOURCE_ID],
        )
        .expect("insert session");
    }

    fn insert_turn(db: &Connection, turn_id: &str, sequence: i64) {
        db.execute(
            "INSERT INTO turns(id, session_id, source_id, sequence, status, basis, start_utc, end_utc)
             VALUES(?1, ?2, ?3, ?4, 'completed', 'source', '2026-01-01T00:00:00Z', '2026-01-01T00:10:00Z')",
            params![turn_id, TEST_SESSION_ID, TEST_SOURCE_ID, sequence],
        )
        .expect("insert turn");
    }

    fn insert_event(
        db: &Connection,
        event_id: &str,
        turn_id: Option<&str>,
        offset: i64,
        time_utc: Option<&str>,
        kind: &str,
    ) {
        db.execute(
            "INSERT INTO events(
                id, source_id, session_id, turn_id, request_id, file_id, offset, byte_length, ordinal,
                kind, model, time_utc, observed_utc, time_basis, adapter_version, summary
             ) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, 10, 0, ?8, 'gpt-test', ?9, '2026-01-01T00:00:00Z', 'source', 'test', ?10)",
            params![
                event_id,
                TEST_SOURCE_ID,
                TEST_SESSION_ID,
                turn_id,
                format!("req-{event_id}"),
                TEST_FILE_ID,
                offset,
                kind,
                time_utc,
                format!("summary-{event_id}")
            ],
        )
        .expect("insert event");
    }

    fn insert_usage(db: &Connection, event_id: &str, input: i64, output: i64) {
        db.execute(
            "INSERT INTO usage_facts(
                id, source_id, session_id, event_id, fact_key, scope, mode, semantics, model,
                input_raw, output_raw, total_input_value, quality_json, counted, time_utc
             ) VALUES(?1, ?2, ?3, ?4, ?5, 'request', 'delta', 'includes_cache', 'gpt-test',
                      ?6, ?7, ?6, '{}', 1, '2026-01-01T00:00:00Z')",
            params![
                format!("usage-{event_id}"),
                TEST_SOURCE_ID,
                TEST_SESSION_ID,
                event_id,
                format!("fact-{event_id}"),
                input,
                output
            ],
        )
        .expect("insert usage");
    }

    fn insert_tool(db: &Connection, tool_id: &str, begin_event_id: &str, end_event_id: Option<&str>) {
        db.execute(
            "INSERT INTO tool_calls(
                id, source_id, session_id, begin_event_id, end_event_id, tool, status, link_level
             ) VALUES(?1, ?2, ?3, ?4, ?5, 'read_file', 'success', 'exact')",
            params![tool_id, TEST_SOURCE_ID, TEST_SESSION_ID, begin_event_id, end_event_id],
        )
        .expect("insert tool");
    }

    fn seed_paged_session(db: &Connection) {
        seed_base(db);
        insert_turn(db, "turn-1", 1);
        insert_turn(db, "turn-2", 2);
        insert_turn(db, "turn-empty", 3);
        insert_event(db, "e-t1-a", Some("turn-1"), 10, Some("2026-01-01T00:00:02Z"), "user_message");
        insert_event(db, "e-t1-b", Some("turn-1"), 20, Some("2026-01-01T00:00:04Z"), "assistant_message");
        insert_event(db, "e-t1-c", Some("turn-1"), 30, Some("2026-01-01T00:00:06Z"), "assistant_message");
        insert_event(db, "e-t1-d", Some("turn-1"), 40, Some("2026-01-01T00:00:08Z"), "tool_call");
        insert_event(db, "e-t2-a", Some("turn-2"), 50, Some("2026-01-01T00:00:01Z"), "user_message");
        insert_event(db, "e-t2-b", Some("turn-2"), 60, Some("2026-01-01T00:00:03Z"), "assistant_message");
        insert_event(db, "e-t2-c", Some("turn-2"), 70, Some("2026-01-01T00:00:05Z"), "tool_result");
        insert_event(db, "e-u-a", None, 80, Some("2026-01-01T00:00:07Z"), "session_meta");
        insert_event(db, "e-u-b", None, 90, None, "other");
        insert_usage(db, "e-t1-b", 100, 10);
        insert_usage(db, "e-t2-b", 140, 12);
        insert_usage(db, "e-t1-c", 180, 8);
        insert_tool(db, "tool-1", "e-t1-d", Some("e-t2-c"));
        insert_tool(db, "tool-orphan", "e-u-a", None);
    }

    fn timeline(db: &mut Connection, payload: Value) -> Value {
        handle(db, "get_session_timeline", &payload).expect("get_session_timeline")
    }

    fn json_array<'a>(value: &'a Value, key: &str) -> &'a Vec<Value> {
        value
            .get(key)
            .and_then(Value::as_array)
            .unwrap_or_else(|| panic!("missing array {key}"))
    }

    fn flatten_display_ids(timeline: &Value) -> Vec<String> {
        let mut ids = Vec::new();
        for turn in json_array(timeline, "turns") {
            for event in json_array(turn, "events") {
                ids.push(
                    event
                        .get("id")
                        .and_then(Value::as_str)
                        .expect("event id")
                        .to_string(),
                );
            }
        }
        for event in json_array(timeline, "unassignedEvents") {
            ids.push(
                event
                    .get("id")
                    .and_then(Value::as_str)
                    .expect("unassigned id")
                    .to_string(),
            );
        }
        ids
    }

    fn collect_paged_ids(db: &mut Connection, page_size: i64) -> (Vec<String>, i64, i64) {
        let first = timeline(
            db,
            json!({ "sessionId": TEST_SESSION_ID, "page": 1, "pageSize": page_size }),
        );
        let total_pages = first
            .get("pagination")
            .and_then(|page| page.get("totalPages"))
            .and_then(Value::as_i64)
            .expect("totalPages");
        let total_events = first
            .get("pagination")
            .and_then(|page| page.get("totalEvents"))
            .and_then(Value::as_i64)
            .expect("totalEvents");
        let mut ids = flatten_display_ids(&first);
        for page in 2..=total_pages {
            let next = timeline(
                db,
                json!({ "sessionId": TEST_SESSION_ID, "page": page, "pageSize": page_size }),
            );
            ids.extend(flatten_display_ids(&next));
        }
        (ids, total_pages, total_events)
    }

    #[test]
    fn full_timeline_without_params_returns_all_events() {
        let mut db = open_memory();
        seed_paged_session(&db);
        let full = timeline(&mut db, json!({ "sessionId": TEST_SESSION_ID }));
        assert!(full.get("pagination").is_none());
        assert!(full.get("eventCount").is_none());
        let ids = flatten_display_ids(&full);
        assert_eq!(
            ids,
            vec![
                "e-t1-a", "e-t1-b", "e-t1-c", "e-t1-d", "e-t2-a", "e-t2-b", "e-t2-c", "e-u-a", "e-u-b"
            ]
        );
        assert_eq!(json_array(&full, "comparableRequests").len(), 3);
        let turn1_tools = json_array(&json_array(&full, "turns")[0], "events")[3]
            .get("toolCalls")
            .and_then(Value::as_array)
            .expect("toolCalls");
        assert_eq!(turn1_tools.len(), 1);
    }

    #[test]
    fn paged_timeline_matches_full_ids_without_gaps_or_duplicates() {
        let mut db = open_memory();
        seed_paged_session(&db);
        let full_ids = flatten_display_ids(&timeline(&mut db, json!({ "sessionId": TEST_SESSION_ID })));
        let (paged_ids, total_pages, total_events) = collect_paged_ids(&mut db, 3);
        assert_eq!(total_events, 9);
        assert_eq!(total_pages, 3);
        assert_eq!(paged_ids, full_ids);
        let mut unique = paged_ids.clone();
        unique.sort();
        unique.dedup();
        assert_eq!(unique.len(), paged_ids.len());
    }

    #[test]
    fn paged_timeline_loads_page_tools_and_locates_event() {
        let mut db = open_memory();
        seed_paged_session(&db);
        let page1 = timeline(
            &mut db,
            json!({
                "sessionId": TEST_SESSION_ID,
                "page": 1,
                "pageSize": 3,
                "locateEventId": "e-u-b"
            }),
        );
        assert_eq!(flatten_display_ids(&page1), vec!["e-t1-a", "e-t1-b", "e-t1-c"]);
        assert_eq!(
            page1
                .get("pagination")
                .and_then(|page| page.get("selectedEventPage"))
                .and_then(Value::as_i64),
            Some(3)
        );
        assert_eq!(
            page1
                .get("comparableRequestCount")
                .and_then(Value::as_i64),
            Some(3)
        );
        assert!(json_array(&page1, "comparableRequests").is_empty());
        let page2 = timeline(
            &mut db,
            json!({ "sessionId": TEST_SESSION_ID, "page": 2, "pageSize": 3 }),
        );
        let page2_ids = flatten_display_ids(&page2);
        assert_eq!(page2_ids, vec!["e-t1-d", "e-t2-a", "e-t2-b"]);
        let turn_with_tool = json_array(&page2, "turns")
            .iter()
            .find(|turn| turn.get("turnId").and_then(Value::as_str) == Some("turn-1"))
            .expect("turn-1 on page 2");
        let tool_event = json_array(turn_with_tool, "events")
            .iter()
            .find(|event| event.get("id").and_then(Value::as_str) == Some("e-t1-d"))
            .expect("tool event");
        assert_eq!(
            tool_event
                .get("toolCalls")
                .and_then(Value::as_array)
                .map(|items| items.len()),
            Some(1)
        );
        let page3 = timeline(
            &mut db,
            json!({ "sessionId": TEST_SESSION_ID, "page": 3, "pageSize": 3 }),
        );
        assert_eq!(flatten_display_ids(&page3), vec!["e-t2-c", "e-u-a", "e-u-b"]);
        let turn_index = json_array(&page1, "turnIndex");
        assert_eq!(turn_index.len(), 3);
        assert_eq!(
            turn_index[2].get("eventCount").and_then(Value::as_i64),
            Some(0)
        );
    }

    #[test]
    fn comparable_requests_only_keeps_all_requests_without_events() {
        let mut db = open_memory();
        seed_paged_session(&db);
        let full = timeline(&mut db, json!({ "sessionId": TEST_SESSION_ID }));
        let comparable_only = timeline(
            &mut db,
            json!({ "sessionId": TEST_SESSION_ID, "comparableRequestsOnly": true }),
        );
        assert_eq!(flatten_display_ids(&comparable_only).len(), 0);
        assert_eq!(
            json_array(&comparable_only, "comparableRequests"),
            json_array(&full, "comparableRequests")
        );
        assert_eq!(
            comparable_only.get("eventCount").and_then(Value::as_i64),
            Some(9)
        );
        assert_eq!(
            comparable_only
                .get("comparableRequestCount")
                .and_then(Value::as_i64),
            Some(3)
        );
    }

    #[test]
    fn paged_timeline_clamps_page_and_page_size() {
        let mut db = open_memory();
        seed_paged_session(&db);
        let clamped = timeline(
            &mut db,
            json!({ "sessionId": TEST_SESSION_ID, "page": 99, "pageSize": 3 }),
        );
        assert_eq!(
            clamped
                .get("pagination")
                .and_then(|page| page.get("page"))
                .and_then(Value::as_i64),
            Some(3)
        );
        assert_eq!(flatten_display_ids(&clamped), vec!["e-t2-c", "e-u-a", "e-u-b"]);
    }

    fn flatten_ids_from_pages(pages: &[Value]) -> Vec<String> {
        let mut ids = Vec::new();
        for page in pages {
            ids.extend(flatten_display_ids(page));
        }
        ids
    }

    fn load_global_display_ids(db: &Connection, session_id: &str) -> Vec<String> {
        let sql = format!(
            "SELECT e.id
             FROM events e
             JOIN files f ON f.id = e.file_id
             LEFT JOIN turns t ON t.id = e.turn_id AND t.session_id = e.session_id
             WHERE e.session_id = ?
             ORDER BY {TIMELINE_DISPLAY_ORDER_SQL}"
        );
        let mut stmt = db.prepare(&sql).expect("prepare global display ids");
        let rows = stmt
            .query_map([session_id], |row| row.get::<_, String>(0))
            .expect("query global display ids");
        let mut ids = Vec::new();
        for row in rows {
            ids.push(row.expect("display id"));
        }
        ids
    }

    fn assert_id_order_slice(actual: &[String], expected: &[String], start_index: usize) {
        if actual.len() != expected.len() {
            panic!(
                "id page length mismatch at index {start_index}: actual={} expected={}",
                actual.len(),
                expected.len()
            );
        }
        for (offset, (left, right)) in actual.iter().zip(expected.iter()).enumerate() {
            if left != right {
                panic!("id order mismatch at index {}", start_index + offset);
            }
        }
    }

    #[test]
    #[ignore]
    fn qa_timeline_longest_session_first_page_and_id_compare() {
        let db_path = std::env::var("AL_QA_DB").expect("AL_QA_DB");
        let path = Path::new(&db_path);
        assert!(path.is_absolute(), "AL_QA_DB must be an absolute path");
        let mut conn = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .expect("open readonly qa db");
        let longest: Option<(String, i64)> = conn
            .query_row(
                "SELECT session_id, COUNT(*) AS event_count
                 FROM events
                 GROUP BY session_id
                 ORDER BY event_count DESC, session_id ASC
                 LIMIT 1",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .expect("longest session");
        let Some((session_id, sql_event_count)) = longest else {
            println!("qa_timeline_page first_page_ms=0 sql_event_count=0 page_event_count=0 total_pages=0 comparable_request_count=0");
            return;
        };
        let first_started = Instant::now();
        let first_page = timeline(
            &mut conn,
            json!({ "sessionId": session_id, "page": 1, "pageSize": 200 }),
        );
        let first_page_ms = first_started.elapsed().as_millis();
        let pagination = first_page.get("pagination").expect("pagination");
        let total_pages = pagination
            .get("totalPages")
            .and_then(Value::as_i64)
            .unwrap_or(0);
        let page_event_count = flatten_display_ids(&first_page).len() as i64;
        let comparable_request_count = first_page
            .get("comparableRequestCount")
            .and_then(Value::as_i64)
            .unwrap_or(-1);
        println!(
            "qa_timeline_page first_page_ms={} sql_event_count={} page_event_count={} total_pages={} comparable_request_count={}",
            first_page_ms, sql_event_count, page_event_count, total_pages, comparable_request_count
        );
        let mut sample_pages = vec![1_i64];
        if total_pages >= 2 {
            sample_pages.push(2);
        }
        if total_pages >= 3 {
            sample_pages.push((total_pages + 1) / 2);
        }
        if total_pages >= 2 {
            sample_pages.push(total_pages);
        }
        sample_pages.sort();
        sample_pages.dedup();
        let expected_ids = load_global_display_ids(&conn, &session_id);
        let mut sampled = Vec::new();
        for page in &sample_pages {
            let started = Instant::now();
            let payload = timeline(
                &mut conn,
                json!({ "sessionId": session_id, "page": page, "pageSize": 200 }),
            );
            let page_ids = flatten_display_ids(&payload);
            println!(
                "qa_timeline_sample page={} elapsed_ms={} event_count={}",
                page,
                started.elapsed().as_millis(),
                page_ids.len()
            );
            let start_index = ((*page - 1) * 200) as usize;
            let end_index = (start_index + page_ids.len()).min(expected_ids.len());
            if start_index <= expected_ids.len() {
                assert_id_order_slice(&page_ids, &expected_ids[start_index..end_index], start_index);
            }
            sampled.push(payload);
        }
        let compare_started = Instant::now();
        let compare_page_size = TIMELINE_QA_COMPARE_PAGE_SIZE;
        let compare_total_pages = if expected_ids.is_empty() {
            1
        } else {
            (expected_ids.len() as i64 + compare_page_size - 1) / compare_page_size
        };
        let mut compared_count = 0usize;
        for page in 1..=compare_total_pages.max(1) {
            let start_index = ((page - 1) * compare_page_size) as usize;
            let page_ids = load_timeline_page_display_ids(
                &conn,
                &session_id,
                start_index as i64,
                compare_page_size,
            )
            .expect("compare page ids");
            let end_index = (start_index + page_ids.len()).min(expected_ids.len());
            if start_index < expected_ids.len() || !page_ids.is_empty() {
                let expected_slice = if start_index < expected_ids.len() {
                    &expected_ids[start_index..end_index]
                } else {
                    &[]
                };
                assert_id_order_slice(&page_ids, expected_slice, start_index);
            }
            compared_count += page_ids.len();
        }
        let compare_ms = compare_started.elapsed().as_millis();
        let mismatch = if compared_count == expected_ids.len() { 0 } else { 1 };
        if compared_count != expected_ids.len() {
            panic!(
                "id order length mismatch at index {compared_count}: compared={} expected={}",
                compared_count,
                expected_ids.len()
            );
        }
        println!(
            "qa_timeline_id_compare compare_ms={} expected_count={} compared_count={} mismatch={} sampled_page_count={} sampled_event_count={}",
            compare_ms,
            expected_ids.len(),
            compared_count,
            mismatch,
            sampled.len(),
            flatten_ids_from_pages(&sampled).len()
        );
        let comparable_started = Instant::now();
        let comparable_only = timeline(
            &mut conn,
            json!({ "sessionId": session_id, "comparableRequestsOnly": true }),
        );
        println!(
            "qa_timeline_comparable elapsed_ms={} comparable_count={} event_count={}",
            comparable_started.elapsed().as_millis(),
            json_array(&comparable_only, "comparableRequests").len(),
            flatten_display_ids(&comparable_only).len()
        );
        assert_eq!(expected_ids.len() as i64, sql_event_count);
        assert_eq!(mismatch, 0);
        drop(sampled);
        drop(expected_ids);
        drop(first_page);
    }

    #[test]
    fn paged_timeline_cache_refreshes_after_same_connection_write() {
        let mut db = open_memory();
        seed_paged_session(&db);
        let first = timeline(
            &mut db,
            json!({ "sessionId": TEST_SESSION_ID, "page": 1, "pageSize": 3 }),
        );
        assert_eq!(
            first
                .get("pagination")
                .and_then(|page| page.get("totalEvents"))
                .and_then(Value::as_i64),
            Some(9)
        );
        insert_event(
            &db,
            "e-u-c",
            None,
            100,
            Some("2026-01-01T00:00:09Z"),
            "other",
        );
        let page3 = timeline(
            &mut db,
            json!({ "sessionId": TEST_SESSION_ID, "page": 3, "pageSize": 3 }),
        );
        assert_eq!(
            page3
                .get("pagination")
                .and_then(|page| page.get("totalEvents"))
                .and_then(Value::as_i64),
            Some(10)
        );
        assert_eq!(
            flatten_display_ids(&page3),
            vec!["e-t2-c", "e-u-a", "e-u-c"]
        );
        let refreshed = timeline(
            &mut db,
            json!({ "sessionId": TEST_SESSION_ID, "page": 4, "pageSize": 3 }),
        );
        assert_eq!(
            refreshed
                .get("pagination")
                .and_then(|page| page.get("totalEvents"))
                .and_then(Value::as_i64),
            Some(10)
        );
        assert_eq!(flatten_display_ids(&refreshed), vec!["e-u-b"]);
    }

    #[test]
    fn paged_timeline_cache_refreshes_after_cross_connection_write() {
        let db_path = std::env::temp_dir().join(format!(
            "agentlens-timeline-cache-{}.db",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("time")
                .as_nanos()
        ));
        let mut reader = crate::db::open(&db_path).expect("open reader");
        seed_paged_session(&reader);
        let first = timeline(
            &mut reader,
            json!({ "sessionId": TEST_SESSION_ID, "page": 1, "pageSize": 3 }),
        );
        assert_eq!(flatten_display_ids(&first), vec!["e-t1-a", "e-t1-b", "e-t1-c"]);
        let writer = crate::db::open(&db_path).expect("open writer");
        insert_event(
            &writer,
            "e-u-c",
            None,
            100,
            Some("2026-01-01T00:00:09Z"),
            "other",
        );
        let page3 = timeline(
            &mut reader,
            json!({ "sessionId": TEST_SESSION_ID, "page": 3, "pageSize": 3 }),
        );
        assert_eq!(
            page3
                .get("pagination")
                .and_then(|page| page.get("totalEvents"))
                .and_then(Value::as_i64),
            Some(10)
        );
        assert_eq!(
            flatten_display_ids(&page3),
            vec!["e-t2-c", "e-u-a", "e-u-c"]
        );
        let refreshed = timeline(
            &mut reader,
            json!({ "sessionId": TEST_SESSION_ID, "page": 4, "pageSize": 3 }),
        );
        assert_eq!(
            refreshed
                .get("pagination")
                .and_then(|page| page.get("totalEvents"))
                .and_then(Value::as_i64),
            Some(10)
        );
        assert_eq!(flatten_display_ids(&refreshed), vec!["e-u-b"]);
        drop(writer);
        drop(reader);
        let _ = std::fs::remove_file(&db_path);
        let _ = std::fs::remove_file(db_path.with_extension("db-wal"));
        let _ = std::fs::remove_file(db_path.with_extension("db-shm"));
    }

    #[test]
    fn paged_timeline_cache_invalidates_after_closed_reader_write_and_new_reader() {
        let db_path = std::env::temp_dir().join(format!(
            "agentlens-timeline-cache-ipc-{}.db",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("time")
                .as_nanos()
        ));
        {
            let mut reader_a = crate::db::open(&db_path).expect("open reader a");
            seed_paged_session(&reader_a);
            let first = timeline(
                &mut reader_a,
                json!({ "sessionId": TEST_SESSION_ID, "page": 1, "pageSize": 3 }),
            );
            assert_eq!(flatten_display_ids(&first), vec!["e-t1-a", "e-t1-b", "e-t1-c"]);
        }
        {
            let writer_b = crate::db::open(&db_path).expect("open writer b");
            insert_event(
                &writer_b,
                "e-u-c",
                None,
                100,
                Some("2026-01-01T00:00:09Z"),
                "other",
            );
        }
        let mut reader_c = crate::db::open(&db_path).expect("open reader c");
        let page3 = timeline(
            &mut reader_c,
            json!({ "sessionId": TEST_SESSION_ID, "page": 3, "pageSize": 3 }),
        );
        assert_eq!(
            page3
                .get("pagination")
                .and_then(|page| page.get("totalEvents"))
                .and_then(Value::as_i64),
            Some(10)
        );
        assert_eq!(
            flatten_display_ids(&page3),
            vec!["e-t2-c", "e-u-a", "e-u-c"]
        );
        let refreshed = timeline(
            &mut reader_c,
            json!({ "sessionId": TEST_SESSION_ID, "page": 4, "pageSize": 3 }),
        );
        assert_eq!(
            refreshed
                .get("pagination")
                .and_then(|page| page.get("totalEvents"))
                .and_then(Value::as_i64),
            Some(10)
        );
        assert_eq!(flatten_display_ids(&refreshed), vec!["e-u-b"]);
        drop(reader_c);
        let _ = std::fs::remove_file(&db_path);
        let _ = std::fs::remove_file(db_path.with_extension("db-wal"));
        let _ = std::fs::remove_file(db_path.with_extension("db-shm"));
    }
}

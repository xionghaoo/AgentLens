use super::codex_reconciliation::{
    has_primary_usage_detail_in_file, is_codex_anonymous_snapshot, is_codex_primary_usage_detail,
    mark_file_has_detail_and_suppress_historical_anonymous_snapshots,
};
use super::contract::{now_utc, ParseIssueDraft, ParsedEventDraft, SourceFileInput};
use super::crypto::{hmac_fingerprint, make_stable_id};
use rusqlite::{params, Connection, OptionalExtension};
use std::collections::HashSet;

#[derive(Debug, Clone)]
pub struct PurgeExclusionRow {
    pub source_id: String,
    pub start_utc: Option<String>,
    pub end_utc: Option<String>,
}

#[derive(Debug, Default)]
pub struct NormalizationBatchStats {
    pub events_inserted: u64,
    pub usage_facts_inserted: u64,
    pub tool_calls_updated: u64,
    pub issues_recorded: u64,
    pub affected_session_ids: HashSet<String>,
}

pub fn load_purge_exclusions(db: &Connection, source_id: &str) -> anyhow::Result<Vec<PurgeExclusionRow>> {
    let mut stmt = db.prepare(
        "SELECT source_id, start_utc, end_utc FROM purge_exclusions WHERE source_id = ?1 OR source_id = ?2",
    )?;
    let rows = stmt.query_map(params![source_id, "all"], |row| {
        Ok(PurgeExclusionRow {
            source_id: row.get(0)?,
            start_utc: row.get(1)?,
            end_utc: row.get(2)?,
        })
    })?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

pub fn record_diagnostic_issue_once_per_file(
    db: &Connection,
    source_id: &str,
    file_id: Option<&str>,
    file_alias: Option<&str>,
    code: &str,
    message: &str,
) -> anyhow::Result<bool> {
    let now = now_utc();
    let id = make_stable_id(
        "iss",
        &[source_id, file_id.unwrap_or("none"), "-1", code],
    );
    let changes = db.execute(
        "INSERT OR IGNORE INTO issues (id, source_id, file_id, file_alias, offset, code, message, count, first_seen_utc, last_seen_utc)
         VALUES (?1, ?2, ?3, ?4, NULL, ?5, ?6, 1, ?7, ?8)",
        params![id, source_id, file_id, file_alias, code, message, now, now],
    )?;
    Ok(changes > 0)
}

pub fn record_diagnostic_issue(
    db: &Connection,
    source_id: &str,
    file_id: Option<&str>,
    file_alias: Option<&str>,
    offset: Option<i64>,
    code: &str,
    message: &str,
) -> anyhow::Result<()> {
    let now = now_utc();
    let offset_part = offset.unwrap_or(-1).to_string();
    let id = make_stable_id("iss", &[source_id, file_id.unwrap_or("none"), &offset_part, code]);
    let existing: Option<(String, i64)> = db
        .query_row(
            "SELECT id, count FROM issues WHERE id = ?1",
            params![id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    if existing.is_some() {
        db.execute(
            "UPDATE issues SET count = count + 1, message = ?1, last_seen_utc = ?2 WHERE id = ?3",
            params![message, now, id],
        )?;
    } else {
        db.execute(
            "INSERT INTO issues (id, source_id, file_id, file_alias, offset, code, message, count, first_seen_utc, last_seen_utc)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 1, ?8, ?9)",
            params![id, source_id, file_id, file_alias, offset, code, message, now, now],
        )?;
    }
    Ok(())
}

fn is_excluded_by_purge(exclusions: &[PurgeExclusionRow], occurred_at_utc: Option<&str>) -> bool {
    for ex in exclusions {
        if ex.start_utc.is_none() && ex.end_utc.is_none() {
            return true;
        }
        if let Some(occurred) = occurred_at_utc {
            let after_start = ex.start_utc.as_ref().map(|s| occurred >= s.as_str()).unwrap_or(true);
            let before_end = ex.end_utc.as_ref().map(|s| occurred < s.as_str()).unwrap_or(true);
            if after_start && before_end {
                return true;
            }
        }
    }
    false
}

fn opt_i64_from_quality(map: &mut serde_json::Map<String, serde_json::Value>, key: &str, value: &str) {
    map.insert(key.to_string(), serde_json::Value::String(value.to_string()));
}

fn persist_usage_fact(
    db: &Connection,
    source_id: &str,
    agent: &str,
    session_id: &str,
    event_id: &str,
    file_ctx: &SourceFileInput,
    ev: &ParsedEventDraft,
) -> anyhow::Result<bool> {
    let u = ev.usage.as_ref().expect("usage present");
    let mut effective_input = u.input_raw;
    let mut effective_cache_read = u.cache_read_raw;
    let mut effective_uncached = u.uncached_derived;
    let mut effective_output = u.output_raw;
    let mut effective_reasoning = u.reasoning_raw;
    let mut effective_total_input = u.total_input_value;
    let mut effective_counted = if u.counted { 1 } else { 0 };
    let mut effective_fact_key = u.fact_key.clone();
    let mut effective_formula_note = u.formula_note.clone();
    let mut quality_map = u.quality_map.clone();

    if u.is_snapshot && u.mode == "cumulative" && effective_input.is_none() {
        if let Some(cum_in) = u.cumulative_input {
            let baseline: Option<(Option<i64>, Option<i64>, Option<i64>, Option<i64>)> = db
                .query_row(
                    "SELECT last_total_input, last_cache_read, last_output, last_reasoning FROM snapshot_baselines WHERE source_id = ?1 AND session_id = ?2 AND file_id = ?3",
                    params![source_id, session_id, file_ctx.file_id],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
                )
                .optional()?;
            let cum_cache = u.cumulative_cache_read;
            let cum_out = u.cumulative_output;
            let cum_reason = u.cumulative_reasoning;
            if baseline.is_none()
                || baseline.as_ref().and_then(|b| b.0).is_none()
                || cum_in < baseline.as_ref().and_then(|b| b.0).unwrap_or(0)
            {
                effective_counted = 0;
                effective_formula_note = if baseline.is_none() {
                    "累计快照首条基线（不反推早期请求）".to_string()
                } else {
                    "检测到累计值回退，重建基线（不计入请求增量）".to_string()
                };
            } else {
                let last_in = baseline.as_ref().and_then(|b| b.0).unwrap();
                let d_in = cum_in - last_in;
                let d_cache = match (cum_cache, baseline.as_ref().and_then(|b| b.1)) {
                    (Some(c), Some(prev)) if c >= prev => Some(c - prev),
                    _ => None,
                };
                let d_out = match (cum_out, baseline.as_ref().and_then(|b| b.2)) {
                    (Some(c), Some(prev)) if c >= prev => Some(c - prev),
                    _ => None,
                };
                let d_reason = match (cum_reason, baseline.as_ref().and_then(|b| b.3)) {
                    (Some(c), Some(prev)) if c >= prev => Some(c - prev),
                    _ => None,
                };
                if d_in == 0 && (d_out.is_none() || d_out == Some(0)) {
                    effective_counted = 0;
                    effective_formula_note = "累计快照无新增变化，仅保留对账".to_string();
                } else {
                    effective_input = Some(d_in);
                    effective_total_input = Some(d_in);
                    effective_cache_read = d_cache;
                    effective_output = d_out;
                    effective_reasoning = d_reason;
                    if let Some(dc) = d_cache {
                        if dc <= d_in {
                            effective_uncached = Some(d_in - dc);
                            opt_i64_from_quality(&mut quality_map, "uncached", "derived");
                        } else {
                            effective_uncached = None;
                            opt_i64_from_quality(&mut quality_map, "uncached", "unknown");
                        }
                    } else {
                        effective_uncached = None;
                        opt_i64_from_quality(&mut quality_map, "uncached", "unknown");
                    }
                    opt_i64_from_quality(&mut quality_map, "input", "derived");
                    opt_i64_from_quality(&mut quality_map, "totalInput", "derived");
                }
            }
            db.execute(
                "INSERT OR REPLACE INTO snapshot_baselines
                 (source_id, session_id, file_id, last_total_input, last_cache_read, last_output, last_reasoning, last_offset)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    source_id,
                    session_id,
                    file_ctx.file_id,
                    cum_in,
                    cum_cache,
                    cum_out,
                    cum_reason,
                    file_ctx.offset
                ],
            )?;
        }
    }

    if is_codex_primary_usage_detail(agent, ev) {
        mark_file_has_detail_and_suppress_historical_anonymous_snapshots(db, source_id, file_ctx)?;
    } else if is_codex_anonymous_snapshot(agent, ev) && has_primary_usage_detail_in_file(db, source_id, &file_ctx.file_id)? {
        if effective_counted == 1 {
            effective_counted = 0;
            effective_formula_note = format!(
                "{}（同文件已有 token_usage_record 明细，匿名快照仅作对账）",
                effective_formula_note
            );
        }
    }

    if effective_counted == 1 {
        let existing: Option<(String, String, String, String, String)> = db
            .query_row(
                "SELECT uf.id, uf.event_id, uf.mode, uf.scope, uf.formula_note
                 FROM usage_facts uf
                 WHERE uf.source_id = ?1 AND uf.fact_key = ?2 AND uf.counted = 1",
                params![source_id, effective_fact_key],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)),
            )
            .optional()?;
        if let Some(existing) = existing {
            let existing_kind: Option<String> = db
                .query_row(
                    "SELECT kind FROM events WHERE id = ?1",
                    params![existing.1],
                    |row| row.get(0),
                )
                .optional()?;
            if !u.is_snapshot && existing_kind.as_deref() == Some("usage_snapshot") {
                db.execute(
                    "UPDATE usage_facts
                     SET counted = 0,
                         fact_key = fact_key || ':superseded:' || id,
                         formula_note = formula_note || '（已被同请求 token_usage_record 替代，仅作对账）'
                     WHERE id = ?1",
                    params![existing.0],
                )?;
            } else {
                effective_counted = 0;
                effective_fact_key = format!("{}:dup:{}", effective_fact_key, event_id);
                if !u.is_snapshot {
                    effective_formula_note = format!("{}（重复响应已去重，不重复计入汇总）", effective_formula_note);
                    record_diagnostic_issue(
                        db,
                        source_id,
                        Some(&file_ctx.file_id),
                        Some(&file_ctx.file_alias),
                        Some(file_ctx.offset),
                        "DUPLICATE_RECORD",
                        &format!("检测到重复用量事实 ({})，已保留主事实并防止重复计数", u.fact_key),
                    )?;
                } else {
                    effective_formula_note = format!("{}（同请求已有明细，快照仅作对账）", effective_formula_note);
                }
            }
        }
    } else {
        effective_fact_key = format!("{}:nc:{}", effective_fact_key, event_id);
    }

    let fact_id = make_stable_id("usg", &[event_id, &effective_fact_key]);
    let quality_json = serde_json::Value::Object(quality_map).to_string();
    let changes = db.execute(
        "INSERT OR IGNORE INTO usage_facts
         (id, source_id, session_id, event_id, fact_key, scope, mode, semantics, model,
          input_raw, cache_read_raw, cache_write_raw, uncached_derived, output_raw, reasoning_raw,
          total_input_value, context_window_capacity, quality_json, formula_note, counted, time_utc)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21)",
        params![
            fact_id,
            source_id,
            session_id,
            event_id,
            effective_fact_key,
            u.scope,
            u.mode,
            u.semantics,
            u.model,
            effective_input,
            effective_cache_read,
            u.cache_write_raw,
            effective_uncached,
            effective_output,
            effective_reasoning,
            effective_total_input,
            u.context_window_capacity,
            quality_json,
            effective_formula_note,
            effective_counted,
            ev.occurred_at_utc
        ],
    )?;
    Ok(changes > 0)
}

fn compute_duration_ms(begin_utc: Option<&str>, end_utc: Option<&str>, explicit_ms: Option<i64>) -> Option<i64> {
    if let Some(ms) = explicit_ms {
        if ms >= 0 {
            return Some(ms);
        }
    }
    let (Some(begin), Some(end)) = (begin_utc, end_utc) else {
        return None;
    };
    let a = chrono::DateTime::parse_from_rfc3339(begin).ok()?.timestamp_millis();
    let b = chrono::DateTime::parse_from_rfc3339(end).ok()?.timestamp_millis();
    if b < a {
        return None;
    }
    Some(b - a)
}

fn persist_tool_call(
    db: &Connection,
    secret: &str,
    source_id: &str,
    session_id: &str,
    turn_id: Option<&str>,
    event_id: &str,
    file_ctx: &SourceFileInput,
    ev: &ParsedEventDraft,
) -> anyhow::Result<()> {
    let tc = ev.tool_call.as_ref().expect("tool call present");
    let arg_fp = tc
        .arg_fingerprint_input
        .as_ref()
        .map(|input| hmac_fingerprint(secret, &["arg", input]));
    let res_fp = tc
        .result_fingerprint_input
        .as_ref()
        .map(|input| hmac_fingerprint(secret, &["res", input]));

    if tc.phase == "begin" {
        if let Some(call_id) = tc.call_id.as_ref() {
            let orphan: Option<(String, Option<String>, Option<i64>, String, Option<i64>)> = db
                .query_row(
                    "SELECT id, end_time_utc, duration_ms, status, result_length
                     FROM tool_calls
                     WHERE session_id = ?1 AND call_key = ?2 AND begin_event_id IS NULL
                     LIMIT 1",
                    params![session_id, call_id],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)),
                )
                .optional()?;
            if let Some(orphan) = orphan {
                let dur = compute_duration_ms(ev.occurred_at_utc.as_deref(), orphan.1.as_deref(), orphan.2);
                let restored_status = if orphan.3 == "orphan_result" {
                    "success".to_string()
                } else {
                    orphan.3
                };
                db.execute(
                    "UPDATE tool_calls
                     SET begin_event_id = ?1,
                         turn_id = COALESCE(turn_id, ?2),
                         tool = ?3,
                         server = ?4,
                         is_mcp = ?5,
                         status = ?6,
                         link_level = 'exact',
                         duration_ms = ?7,
                         arg_fingerprint = ?8,
                         file_key = ?9,
                         range_key = ?10,
                         begin_time_utc = ?11
                     WHERE id = ?12",
                    params![
                        event_id,
                        turn_id,
                        tc.tool,
                        tc.server,
                        if tc.is_mcp { 1 } else { 0 },
                        restored_status,
                        dur,
                        arg_fp,
                        tc.file_key,
                        tc.range_key,
                        ev.occurred_at_utc,
                        orphan.0
                    ],
                )?;
                return Ok(());
            }
        }
        let tc_id = make_stable_id("tc", &[event_id]);
        db.execute(
            "INSERT INTO tool_calls
             (id, source_id, session_id, turn_id, call_key, begin_event_id, end_event_id,
              tool, server, is_mcp, status, link_level, duration_ms, result_length,
              arg_fingerprint, result_fingerprint, file_key, range_key, truncated, begin_time_utc, end_time_utc)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, NULL, ?7, ?8, ?9, 'incomplete', ?10, NULL, NULL, ?11, NULL, ?12, ?13, ?14, ?15, NULL)",
            params![
                tc_id,
                source_id,
                session_id,
                turn_id,
                tc.call_id,
                event_id,
                tc.tool,
                tc.server,
                if tc.is_mcp { 1 } else { 0 },
                if tc.call_id.is_some() { "exact" } else { "unlinked" },
                arg_fp,
                tc.file_key,
                tc.range_key,
                if tc.truncated { 1 } else { 0 },
                ev.occurred_at_utc
            ],
        )?;
        return Ok(());
    }

    if let Some(call_id) = tc.call_id.as_ref() {
        let open: Option<(String, Option<String>)> = db
            .query_row(
                "SELECT id, begin_time_utc
                 FROM tool_calls
                 WHERE session_id = ?1 AND call_key = ?2 AND end_event_id IS NULL
                 LIMIT 1",
                params![session_id, call_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        if let Some(open) = open {
            let dur = compute_duration_ms(open.1.as_deref(), ev.occurred_at_utc.as_deref(), tc.duration_ms);
            db.execute(
                "UPDATE tool_calls
                 SET end_event_id = ?1,
                     status = ?2,
                     link_level = 'exact',
                     duration_ms = ?3,
                     result_length = ?4,
                     result_fingerprint = ?5,
                     truncated = MAX(truncated, ?6),
                     end_time_utc = ?7
                 WHERE id = ?8",
                params![
                    event_id,
                    tc.status,
                    dur,
                    tc.result_length,
                    res_fp,
                    if tc.truncated { 1 } else { 0 },
                    ev.occurred_at_utc,
                    open.0
                ],
            )?;
            return Ok(());
        }
        let orphan_id = make_stable_id("tc", &[event_id]);
        db.execute(
            "INSERT INTO tool_calls
             (id, source_id, session_id, turn_id, call_key, begin_event_id, end_event_id,
              tool, server, is_mcp, status, link_level, duration_ms, result_length,
              arg_fingerprint, result_fingerprint, file_key, range_key, truncated, begin_time_utc, end_time_utc)
             VALUES (?1, ?2, ?3, ?4, ?5, NULL, ?6, ?7, ?8, ?9, ?10, 'unlinked', ?11, ?12, NULL, ?13, NULL, NULL, ?14, NULL, ?15)",
            params![
                orphan_id,
                source_id,
                session_id,
                turn_id,
                call_id,
                event_id,
                tc.tool,
                tc.server,
                if tc.is_mcp { 1 } else { 0 },
                if tc.status == "failure" { "failure" } else { "orphan_result" },
                tc.duration_ms,
                tc.result_length,
                res_fp,
                if tc.truncated { 1 } else { 0 },
                ev.occurred_at_utc
            ],
        )?;
        record_diagnostic_issue(
            db,
            source_id,
            Some(&file_ctx.file_id),
            Some(&file_ctx.file_alias),
            Some(file_ctx.offset),
            "UNLINKED_TOOL_CALL",
            &format!("工具返回 (call_id={}) 尚未匹配到调用起点，已暂存为未关联结果", call_id),
        )?;
        return Ok(());
    }

    let mut stmt = db.prepare(
        "SELECT id, begin_time_utc
         FROM tool_calls
         WHERE session_id = ?1 AND call_key IS NULL AND end_event_id IS NULL
           AND (?2 = 'unknown_tool' OR tool = ?3)",
    )?;
    let open_unkeyed: Vec<(String, Option<String>)> = stmt
        .query_map(params![session_id, tc.tool, tc.tool], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })?
        .filter_map(|r| r.ok())
        .collect();
    if open_unkeyed.len() == 1 {
        let match_row = &open_unkeyed[0];
        let dur = compute_duration_ms(match_row.1.as_deref(), ev.occurred_at_utc.as_deref(), tc.duration_ms);
        db.execute(
            "UPDATE tool_calls
             SET end_event_id = ?1,
                 status = ?2,
                 link_level = 'inferred',
                 duration_ms = ?3,
                 result_length = ?4,
                 result_fingerprint = ?5,
                 truncated = MAX(truncated, ?6),
                 end_time_utc = ?7
             WHERE id = ?8",
            params![
                event_id,
                tc.status,
                dur,
                tc.result_length,
                res_fp,
                if tc.truncated { 1 } else { 0 },
                ev.occurred_at_utc,
                match_row.0
            ],
        )?;
        return Ok(());
    }
    let orphan_id = make_stable_id("tc", &[event_id]);
    db.execute(
        "INSERT INTO tool_calls
         (id, source_id, session_id, turn_id, call_key, begin_event_id, end_event_id,
          tool, server, is_mcp, status, link_level, duration_ms, result_length,
          arg_fingerprint, result_fingerprint, file_key, range_key, truncated, begin_time_utc, end_time_utc)
         VALUES (?1, ?2, ?3, ?4, NULL, NULL, ?5, ?6, ?7, ?8, 'orphan_result', 'unlinked', NULL, ?9, NULL, ?10, NULL, NULL, ?11, NULL, ?12)",
        params![
            orphan_id,
            source_id,
            session_id,
            turn_id,
            event_id,
            tc.tool,
            tc.server,
            if tc.is_mcp { 1 } else { 0 },
            tc.result_length,
            res_fp,
            if tc.truncated { 1 } else { 0 },
            ev.occurred_at_utc
        ],
    )?;
    let reason = if open_unkeyed.len() >= 2 {
        format!(
            "存在 {} 个缺少 call_id 的同名并发调用 ({})，保持未关联且不计算单次耗时",
            open_unkeyed.len(),
            tc.tool
        )
    } else {
        format!("孤立工具返回 ({}) 无对应调用起点，保持未关联", tc.tool)
    };
    record_diagnostic_issue(
        db,
        source_id,
        Some(&file_ctx.file_id),
        Some(&file_ctx.file_alias),
        Some(file_ctx.offset),
        "UNLINKED_TOOL_CALL",
        &reason,
    )?;
    Ok(())
}

pub fn ingest_normalized_batch(
    db: &Connection,
    source_id: &str,
    agent: &str,
    adapter_version: &str,
    file_ctx: &SourceFileInput,
    events: &[ParsedEventDraft],
    issues: &[ParseIssueDraft],
    purge_exclusions: &[PurgeExclusionRow],
    recorded_per_file_issue_codes: &mut HashSet<String>,
    secret: &str,
) -> anyhow::Result<NormalizationBatchStats> {
    let mut stats = NormalizationBatchStats::default();
    for issue in issues {
        if issue.code == "MISSING_TIMESTAMP" {
            if recorded_per_file_issue_codes.contains("MISSING_TIMESTAMP") {
                continue;
            }
            let inserted = record_diagnostic_issue_once_per_file(
                db,
                source_id,
                Some(&file_ctx.file_id),
                Some(&file_ctx.file_alias),
                &issue.code,
                &issue.message,
            )?;
            recorded_per_file_issue_codes.insert("MISSING_TIMESTAMP".to_string());
            if inserted {
                stats.issues_recorded += 1;
            }
            continue;
        }
        record_diagnostic_issue(
            db,
            source_id,
            Some(&file_ctx.file_id),
            Some(&file_ctx.file_alias),
            Some(file_ctx.offset),
            &issue.code,
            &issue.message,
        )?;
        stats.issues_recorded += 1;
    }

    for ev in events {
        if is_excluded_by_purge(purge_exclusions, ev.occurred_at_utc.as_deref()) {
            continue;
        }
        let session_id = make_stable_id("ses", &[source_id, &ev.session_external_id]);
        let parent_session_id = ev
            .parent_session_external_id
            .as_ref()
            .map(|p| make_stable_id("ses", &[source_id, p]));
        let existing_session: Option<(
            String,
            Option<String>,
            Option<String>,
            Option<String>,
            String,
            Option<String>,
            Option<String>,
            Option<String>,
            String,
            i64,
            i64,
        )> = db
            .query_row(
                "SELECT id, parent_id, project_key, model, status, start_utc, end_utc, file_last_activity_utc, time_basis, has_compaction, has_truncation FROM sessions WHERE id = ?1",
                params![session_id],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                        row.get(5)?,
                        row.get(6)?,
                        row.get(7)?,
                        row.get(8)?,
                        row.get(9)?,
                        row.get(10)?,
                    ))
                },
            )
            .optional()?;
        if existing_session.is_none() {
            db.execute(
                "INSERT INTO sessions
                 (id, source_id, external_id, parent_id, project_key, model, status, start_utc, end_utc, file_last_activity_utc, time_basis, has_compaction, has_truncation)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
                params![
                    session_id,
                    source_id,
                    ev.session_external_id,
                    parent_session_id,
                    ev.project_key,
                    ev.model,
                    ev.status.clone().unwrap_or_else(|| "unobserved_end".to_string()),
                    ev.occurred_at_utc,
                    ev.occurred_at_utc,
                    file_ctx.mtime_utc,
                    ev.time_basis,
                    if ev.has_compaction { 1 } else { 0 },
                    if ev.truncated { 1 } else { 0 }
                ],
            )?;
        } else if let Some(existing) = existing_session {
            let next_start = match (&ev.occurred_at_utc, &existing.5) {
                (Some(occurred), Some(start)) if occurred < start => Some(occurred.clone()),
                (Some(occurred), None) => Some(occurred.clone()),
                _ => existing.5.clone(),
            };
            let next_end = match (&ev.occurred_at_utc, &existing.6) {
                (Some(occurred), Some(end)) if occurred > end => Some(occurred.clone()),
                (Some(occurred), None) => Some(occurred.clone()),
                _ => existing.6.clone(),
            };
            let next_mtime = match (&file_ctx.mtime_utc, &existing.7) {
                (Some(mtime), Some(prev)) if mtime > prev => Some(mtime.clone()),
                (Some(mtime), None) => Some(mtime.clone()),
                _ => existing.7.clone(),
            };
            let next_status = if ev.kind == "turn_end" || ev.kind == "cancellation" || ev.kind == "error_message" {
                ev.status.clone().unwrap_or(existing.4.clone())
            } else {
                existing.4.clone()
            };
            db.execute(
                "UPDATE sessions
                 SET parent_id = COALESCE(parent_id, ?1),
                     project_key = COALESCE(?2, project_key),
                     model = COALESCE(?3, model),
                     status = ?4,
                     start_utc = ?5,
                     end_utc = ?6,
                     file_last_activity_utc = ?7,
                     time_basis = CASE WHEN ?8 = 'source' THEN 'source' ELSE time_basis END,
                     has_compaction = MAX(has_compaction, ?9),
                     has_truncation = MAX(has_truncation, ?10)
                 WHERE id = ?11",
                params![
                    parent_session_id,
                    ev.project_key,
                    ev.model,
                    next_status,
                    next_start,
                    next_end,
                    next_mtime,
                    ev.time_basis,
                    if ev.has_compaction { 1 } else { 0 },
                    if ev.truncated { 1 } else { 0 },
                    session_id
                ],
            )?;
        }
        stats.affected_session_ids.insert(session_id.clone());

        let mut turn_id: Option<String> = None;
        if let Some(turn_ext) = ev.turn_external_id.as_ref() {
            let existing_turn: Option<String> = db
                .query_row(
                    "SELECT id FROM turns WHERE session_id = ?1 AND external_id = ?2",
                    params![session_id, turn_ext],
                    |row| row.get(0),
                )
                .optional()?;
            if let Some(id) = existing_turn {
                turn_id = Some(id);
            } else {
                let max_seq: Option<i64> = db.query_row(
                    "SELECT MAX(sequence) FROM turns WHERE session_id = ?1",
                    params![session_id],
                    |row| row.get(0),
                )?;
                let next_seq = max_seq.unwrap_or(0) + 1;
                let next_seq_s = next_seq.to_string();
                let new_id = make_stable_id("trn", &[&session_id, &next_seq_s, turn_ext]);
                db.execute(
                    "INSERT INTO turns (id, session_id, source_id, external_id, sequence, status, basis, start_utc, end_utc)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                    params![
                        new_id,
                        session_id,
                        source_id,
                        turn_ext,
                        next_seq,
                        ev.turn_status.clone().unwrap_or_else(|| "unobserved_end".to_string()),
                        ev.turn_basis.clone().unwrap_or_else(|| "source_turn_id".to_string()),
                        ev.occurred_at_utc,
                        ev.occurred_at_utc
                    ],
                )?;
                turn_id = Some(new_id);
            }
        } else if ev.starts_new_turn {
            let max_seq: Option<i64> = db.query_row(
                "SELECT MAX(sequence) FROM turns WHERE session_id = ?1",
                params![session_id],
                |row| row.get(0),
            )?;
            let next_seq = max_seq.unwrap_or(0) + 1;
            let next_seq_s = next_seq.to_string();
            let new_id = make_stable_id("trn", &[&session_id, &next_seq_s]);
            db.execute(
                "INSERT INTO turns (id, session_id, source_id, external_id, sequence, status, basis, start_utc, end_utc)
                 VALUES (?1, ?2, ?3, NULL, ?4, ?5, ?6, ?7, ?8)",
                params![
                    new_id,
                    session_id,
                    source_id,
                    next_seq,
                    ev.turn_status.clone().unwrap_or_else(|| "unobserved_end".to_string()),
                    ev.turn_basis.clone().unwrap_or_else(|| "user_message".to_string()),
                    ev.occurred_at_utc,
                    ev.occurred_at_utc
                ],
            )?;
            turn_id = Some(new_id);
        } else {
            turn_id = db
                .query_row(
                    "SELECT id FROM turns WHERE session_id = ?1 ORDER BY sequence DESC LIMIT 1",
                    params![session_id],
                    |row| row.get(0),
                )
                .optional()?;
        }

        if let Some(tid) = turn_id.as_ref() {
            if ev.ends_turn || ev.occurred_at_utc.is_some() {
                let status_update = if ev.ends_turn {
                    Some(
                        ev.turn_status
                            .clone()
                            .unwrap_or_else(|| "completed_unverified".to_string()),
                    )
                } else {
                    None
                };
                db.execute(
                    "UPDATE turns
                     SET status = COALESCE(?1, status),
                         start_utc = COALESCE(start_utc, ?2),
                         end_utc = CASE WHEN ?3 IS NOT NULL AND (end_utc IS NULL OR ?4 > end_utc) THEN ?5 ELSE end_utc END
                     WHERE id = ?6",
                    params![
                        status_update,
                        ev.occurred_at_utc,
                        ev.occurred_at_utc,
                        ev.occurred_at_utc,
                        ev.occurred_at_utc,
                        tid
                    ],
                )?;
            }
        }

        let offset_s = file_ctx.offset.to_string();
        let ordinal_s = ev.ordinal.to_string();
        let event_id = make_stable_id("evt", &[&file_ctx.file_id, &offset_s, &ordinal_s]);
        let meta_json = ev.meta.as_ref().map(|m| m.to_string());
        let changes = db.execute(
            "INSERT OR IGNORE INTO events
             (id, source_id, session_id, turn_id, request_id, file_id, offset, byte_length, ordinal,
              kind, role, model, status, step_index, time_utc, observed_utc, time_basis, quality,
              link_level, adapter_version, summary, truncated, has_compaction, has_cancellation, meta_json)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23, ?24, ?25)",
            params![
                event_id,
                source_id,
                session_id,
                turn_id,
                ev.request_id,
                file_ctx.file_id,
                file_ctx.offset,
                file_ctx.byte_length,
                ev.ordinal,
                ev.kind,
                ev.role,
                ev.model,
                ev.status,
                ev.step_index,
                ev.occurred_at_utc,
                file_ctx.observed_utc,
                ev.time_basis,
                ev.quality,
                ev.link_level,
                adapter_version,
                ev.summary,
                if ev.truncated { 1 } else { 0 },
                if ev.has_compaction { 1 } else { 0 },
                if ev.has_cancellation { 1 } else { 0 },
                meta_json
            ],
        )?;
        if changes == 0 {
            continue;
        }
        stats.events_inserted += 1;
        if ev.usage.is_some() {
            if persist_usage_fact(db, source_id, agent, &session_id, &event_id, file_ctx, ev)? {
                stats.usage_facts_inserted += 1;
            }
        }
        if ev.tool_call.is_some() {
            persist_tool_call(
                db,
                secret,
                source_id,
                &session_id,
                turn_id.as_deref(),
                &event_id,
                file_ctx,
                ev,
            )?;
            stats.tool_calls_updated += 1;
        }
        for (idx, ci) in ev.context_items.iter().enumerate() {
            let content_key = hmac_fingerprint(secret, &[&ci.category, &ci.content_hash_input]);
            if ci.category == "base_instructions" {
                let dup: Option<String> = db
                    .query_row(
                        "SELECT id FROM context_items WHERE session_id = ?1 AND category = ?2 AND content_key = ?3 LIMIT 1",
                        params![session_id, "base_instructions", content_key],
                        |row| row.get(0),
                    )
                    .optional()?;
                if dup.is_some() {
                    continue;
                }
            }
            let idx_s = idx.to_string();
            let ci_id = make_stable_id("ctx", &[&event_id, &idx_s]);
            db.execute(
                "INSERT OR IGNORE INTO context_items
                 (id, source_id, session_id, turn_id, event_id, category, length_chars, length_bytes,
                  token_estimate, tokenizer_id, content_key, item_name, evidence_kind, truncated)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
                params![
                    ci_id,
                    source_id,
                    session_id,
                    turn_id,
                    event_id,
                    ci.category,
                    ci.length_chars,
                    ci.length_bytes,
                    ci.token_estimate,
                    ci.tokenizer_id,
                    content_key,
                    ci.item_name,
                    ci.evidence_kind.clone().unwrap_or_else(|| "content".to_string()),
                    if ci.truncated { 1 } else { 0 }
                ],
            )?;
        }
    }
    Ok(stats)
}

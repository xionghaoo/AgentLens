use super::link::link_hook_event;
use super::paths::{resolve_paths, HookPaths};
use super::privacy::{first_i64, first_string};
use super::queue::{enforce_limits, list_gap_files, list_queue_files, MAX_EVENT_FILE_BYTES};
use super::schema::{ensure_schema, is_enabled};
use anyhow::Result;
use chrono::{SecondsFormat, Utc};
use rusqlite::{Connection, OptionalExtension};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Path, PathBuf};
use uuid::Uuid;

pub fn consume_pending(db: &mut Connection) -> Result<Value> {
    ensure_schema(db)?;
    let paths = resolve_paths();
    persist_gap_files(db, &paths)?;
    if !is_enabled(db)? {
        return Ok(json!({
            "consumed": 0,
            "duplicates": 0,
            "skippedDisabled": true
        }));
    }
    enforce_limits(&paths)?;
    persist_gap_files(db, &paths)?;
    let mut consumed = 0_i64;
    let mut duplicates = 0_i64;
    for file in list_queue_files(&paths.queue_dir) {
        match consume_one_file(db, &file) {
            Ok(ConsumeOutcome::Inserted) => {
                consumed += 1;
                let _ = fs::remove_file(&file);
            }
            Ok(ConsumeOutcome::Duplicate) => {
                duplicates += 1;
                let _ = fs::remove_file(&file);
            }
            Err(err) => {
                if is_permanent_consume_failure(&file, &err) {
                    isolate_invalid_queue_file(&paths, &file, &err);
                }
            }
        }
    }
    persist_gap_files(db, &paths)?;
    Ok(json!({
        "consumed": consumed,
        "duplicates": duplicates,
        "skippedDisabled": false
    }))
}

pub(super) enum ConsumeOutcome {
    Inserted,
    Duplicate,
}

fn consume_one_file(db: &mut Connection, path: &Path) -> Result<ConsumeOutcome> {
    let file_bytes = fs::metadata(path)?.len();
    if file_bytes > MAX_EVENT_FILE_BYTES as u64 {
        anyhow::bail!("event_too_large");
    }
    let bytes = fs::read(path)?;
    if bytes.len() > MAX_EVENT_FILE_BYTES {
        anyhow::bail!("event_too_large");
    }
    let payload: Value = serde_json::from_slice(&bytes).map_err(|_| anyhow::anyhow!("invalid_json"))?;
    consume_payload(db, &payload)
}

fn is_permanent_consume_failure(path: &Path, err: &anyhow::Error) -> bool {
    if queue_file_exceeds_limit(path) {
        return true;
    }
    for cause in err.chain() {
        if cause.downcast_ref::<serde_json::Error>().is_some() {
            return true;
        }
        if cause.downcast_ref::<rusqlite::Error>().is_some() {
            return false;
        }
        if cause.downcast_ref::<std::io::Error>().is_some() {
            return false;
        }
    }
    let message = format!("{err:#}");
    message.contains("event_too_large")
        || message.contains("invalid_json")
        || message.contains("missing_local_event_id")
}

fn queue_file_exceeds_limit(path: &Path) -> bool {
    fs::metadata(path)
        .map(|meta| meta.len() > MAX_EVENT_FILE_BYTES as u64)
        .unwrap_or(false)
}

fn isolate_invalid_queue_file(paths: &HookPaths, path: &Path, err: &anyhow::Error) {
    let dropped_bytes = fs::metadata(path).map(|meta| meta.len()).unwrap_or(0);
    if isolate_queue_file(path).is_err() {
        return;
    }
    let reason = permanent_gap_reason(err);
    let _ = super::queue::record_gap(paths, reason, 1, dropped_bytes);
}

fn isolate_queue_file(path: &Path) -> Result<PathBuf> {
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("invalid.json");
    let isolated = path.with_file_name(format!("{file_name}.isolated"));
    if isolated.exists() {
        let unique = path.with_file_name(format!("{file_name}.{}.isolated", Uuid::new_v4()));
        fs::rename(path, &unique)?;
        return Ok(unique);
    }
    fs::rename(path, &isolated)?;
    Ok(isolated)
}

fn permanent_gap_reason(err: &anyhow::Error) -> &'static str {
    let message = format!("{err:#}");
    if message.contains("event_too_large") {
        "event_too_large"
    } else {
        "consume_invalid"
    }
}

pub fn consume_payload(db: &mut Connection, payload: &Value) -> Result<ConsumeOutcome> {
    ensure_schema(db)?;
    let local_event_id = payload
        .get("local_event_id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if local_event_id.is_empty() {
        anyhow::bail!("missing_local_event_id");
    }
    if event_exists_by_local_id(db, &local_event_id)? {
        return Ok(ConsumeOutcome::Duplicate);
    }
    let client = payload
        .get("client")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let event_name = payload
        .get("event_name")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let received_utc = payload
        .get("received_utc")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let fields = payload
        .get("fields")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let conversation_id = first_string(
        &fields,
        &["conversation_id", "conversationId", "session_id", "sessionId"],
    );
    let generation_id = first_string(&fields, &["generation_id", "generationId"]);
    let call_id = first_string(&fields, &["tool_call_id", "toolCallId", "call_id", "callId"]);
    let tool_name = first_string(&fields, &["tool_name", "toolName", "tool"]);
    let model = first_string(&fields, &["model"]);
    let status = first_string(&fields, &["status"]);
    let occurred_utc = first_string(
        &fields,
        &["timestamp", "occurred_at", "occurredAt", "created_at", "createdAt"],
    );
    let invocation_num = first_i64(&fields, &["invocationNum", "invocation_num"]);
    let stable_dedup_key = build_stable_dedup_key(
        &client,
        &event_name,
        conversation_id.as_deref(),
        generation_id.as_deref(),
        call_id.as_deref(),
        occurred_utc.as_deref(),
        invocation_num,
    );
    if let Some(key) = stable_dedup_key.as_ref() {
        if event_exists_by_stable_key(db, key)? {
            return Ok(ConsumeOutcome::Duplicate);
        }
    }
    let link = link_hook_event(
        db,
        &client,
        conversation_id.as_deref(),
        call_id.as_deref(),
    )?;
    let session_status = derive_session_status(&client, &event_name, &link.session_status);
    let consumed_utc = Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true);
    let supplement = json!({
        "source": "hook",
        "supplementsTranscript": !link.overlay_only,
        "countedInMetrics": false,
        "note": if link.overlay_only {
            "无稳定 ID 或尚未匹配转录，仅在独立覆盖视图展示，不与原计量叠加"
        } else {
            "已按稳定 ID 关联转录，Hook 只补字段，不增加请求或工具次数"
        }
    });
    let tx = db.transaction()?;
    tx.execute(
        "INSERT INTO hook_events(
            id, local_event_id, stable_dedup_key, client, event_name, conversation_id, generation_id,
            call_id, tool_name, invocation_num, model, status, occurred_utc, received_utc, consumed_utc,
            linked_session_id, linked_tool_call_id, link_level, overlay_only, counted, coverage_start,
            session_status, supplement_json
         ) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, 0, ?20, ?21, ?22)",
        rusqlite::params![
            Uuid::new_v4().to_string(),
            local_event_id,
            stable_dedup_key,
            client,
            event_name,
            conversation_id,
            generation_id,
            call_id,
            tool_name,
            invocation_num,
            model,
            status,
            occurred_utc,
            received_utc,
            consumed_utc,
            link.linked_session_id,
            link.linked_tool_call_id,
            link.link_level,
            if link.overlay_only { 1 } else { 0 },
            if link.coverage_start { 1 } else { 0 },
            session_status,
            supplement.to_string()
        ],
    )?;
    if let Some(conversation) = conversation_id.as_deref() {
        upsert_hook_session(
            &tx,
            &client,
            conversation,
            link.linked_session_id.as_deref(),
            &event_name,
            &consumed_utc,
            link.coverage_start,
            &session_status,
        )?;
    }
    tx.commit()?;
    Ok(ConsumeOutcome::Inserted)
}

fn event_exists_by_local_id(db: &Connection, local_event_id: &str) -> Result<bool> {
    let found: Option<String> = db
        .query_row(
            "SELECT id FROM hook_events WHERE local_event_id = ?1 LIMIT 1",
            [local_event_id],
            |row| row.get(0),
        )
        .optional()?;
    Ok(found.is_some())
}

fn event_exists_by_stable_key(db: &Connection, key: &str) -> Result<bool> {
    let found: Option<String> = db
        .query_row(
            "SELECT id FROM hook_events WHERE stable_dedup_key = ?1 LIMIT 1",
            [key],
            |row| row.get(0),
        )
        .optional()?;
    Ok(found.is_some())
}

fn build_stable_dedup_key(
    client: &str,
    event_name: &str,
    conversation_id: Option<&str>,
    generation_id: Option<&str>,
    call_id: Option<&str>,
    occurred_utc: Option<&str>,
    invocation_num: Option<i64>,
) -> Option<String> {
    let conversation = conversation_id.filter(|value| !value.is_empty());
    let call = call_id.filter(|value| !value.is_empty());
    let _ = (generation_id, occurred_utc);
    if let (Some(conversation), Some(call)) = (conversation, call) {
        return Some(hash_key(&format!(
            "{client}|{event_name}|call|{conversation}|{call}"
        )));
    }
    if let (Some(conversation), Some(invocation)) = (conversation, invocation_num) {
        return Some(hash_key(&format!(
            "{client}|{event_name}|inv|{conversation}|{invocation}"
        )));
    }
    if matches!(event_name, "sessionStart" | "sessionEnd" | "SessionStart") {
        if let Some(conversation) = conversation {
            return Some(hash_key(&format!(
                "{client}|{event_name}|life|{conversation}"
            )));
        }
    }
    None
}

fn hash_key(raw: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(raw.as_bytes());
    hex::encode(hasher.finalize())
}

fn derive_session_status(client: &str, event_name: &str, transcript_status: &str) -> String {
    if client == "antigravity" && event_name == "Stop" {
        return "loop_ended".to_string();
    }
    if client == "cursor" && event_name == "sessionEnd" {
        return "ended".to_string();
    }
    if transcript_status.is_empty() {
        "unobserved_end".to_string()
    } else {
        transcript_status.to_string()
    }
}

fn upsert_hook_session(
    tx: &rusqlite::Transaction<'_>,
    client: &str,
    conversation_id: &str,
    linked_session_id: Option<&str>,
    event_name: &str,
    now_utc: &str,
    coverage_start: bool,
    status: &str,
) -> Result<()> {
    let existing: Option<(i64, i64, Option<String>)> = tx
        .query_row(
            "SELECT loop_ended, session_ended, coverage_start_utc FROM hook_sessions
             WHERE client = ?1 AND conversation_id = ?2",
            rusqlite::params![client, conversation_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    let mut loop_ended = existing.as_ref().map(|item| item.0).unwrap_or(0);
    let mut session_ended = existing.as_ref().map(|item| item.1).unwrap_or(0);
    if client == "antigravity" && event_name == "Stop" {
        loop_ended = 1;
    }
    if client == "cursor" && event_name == "sessionEnd" {
        session_ended = 1;
    }
    let coverage_start_utc = existing
        .as_ref()
        .and_then(|item| item.2.clone())
        .or_else(|| {
            if coverage_start {
                Some(now_utc.to_string())
            } else {
                None
            }
        });
    let stored_status = if session_ended == 1 {
        "ended"
    } else if loop_ended == 1 {
        "loop_ended"
    } else if status.is_empty() {
        "unobserved_end"
    } else {
        status
    };
    tx.execute(
        "INSERT INTO hook_sessions(
            client, conversation_id, linked_session_id, coverage_start_utc, last_event_utc,
            loop_ended, session_ended, status
         ) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
         ON CONFLICT(client, conversation_id) DO UPDATE SET
            linked_session_id = COALESCE(excluded.linked_session_id, hook_sessions.linked_session_id),
            coverage_start_utc = COALESCE(hook_sessions.coverage_start_utc, excluded.coverage_start_utc),
            last_event_utc = excluded.last_event_utc,
            loop_ended = excluded.loop_ended,
            session_ended = excluded.session_ended,
            status = excluded.status",
        rusqlite::params![
            client,
            conversation_id,
            linked_session_id,
            coverage_start_utc,
            now_utc,
            loop_ended,
            session_ended,
            stored_status
        ],
    )?;
    Ok(())
}

fn persist_gap_files(db: &Connection, paths: &HookPaths) -> Result<()> {
    for file in list_gap_files(&paths.gap_dir) {
        let Ok(bytes) = fs::read(&file) else {
            continue;
        };
        let Ok(payload) = serde_json::from_slice::<Value>(&bytes) else {
            let _ = fs::remove_file(&file);
            continue;
        };
        let id = payload
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if id.is_empty() {
            let _ = fs::remove_file(&file);
            continue;
        }
        let reason = payload
            .get("reason")
            .and_then(Value::as_str)
            .unwrap_or("unknown");
        let dropped_count = payload.get("dropped_count").and_then(Value::as_i64).unwrap_or(0);
        let dropped_bytes = payload.get("dropped_bytes").and_then(Value::as_i64).unwrap_or(0);
        let recorded_utc = payload
            .get("recorded_utc")
            .and_then(Value::as_str)
            .unwrap_or("");
        db.execute(
            "INSERT OR IGNORE INTO hook_gaps(id, reason, dropped_count, dropped_bytes, recorded_utc)
             VALUES(?1, ?2, ?3, ?4, ?5)",
            rusqlite::params![id, reason, dropped_count, dropped_bytes, recorded_utc],
        )?;
        let _ = fs::remove_file(&file);
    }
    Ok(())
}

pub fn list_groups(db: &Connection) -> Result<Value> {
    ensure_schema(db)?;
    let mut stmt = db.prepare(
        "SELECT client, conversation_id, event_name, tool_name, call_id, link_level, overlay_only,
                coverage_start, session_status, occurred_utc, received_utc, linked_session_id,
                linked_tool_call_id, generation_id, invocation_num, model, status
         FROM hook_events
         WHERE overlay_only = 0
         ORDER BY received_utc DESC
         LIMIT 500",
    )?;
    let rows = stmt.query_map([], |row| {
        Ok(json!({
            "client": row.get::<_, String>(0)?,
            "conversationId": row.get::<_, Option<String>>(1)?,
            "eventName": row.get::<_, String>(2)?,
            "toolName": row.get::<_, Option<String>>(3)?,
            "callId": row.get::<_, Option<String>>(4)?,
            "linkLevel": row.get::<_, String>(5)?,
            "overlayOnly": row.get::<_, i64>(6)? == 1,
            "coverageStart": row.get::<_, i64>(7)? == 1,
            "sessionStatus": row.get::<_, Option<String>>(8)?,
            "occurredUtc": row.get::<_, Option<String>>(9)?,
            "receivedUtc": row.get::<_, String>(10)?,
            "linkedSessionId": row.get::<_, Option<String>>(11)?,
            "linkedToolCallId": row.get::<_, Option<String>>(12)?,
            "generationId": row.get::<_, Option<String>>(13)?,
            "invocationNum": row.get::<_, Option<i64>>(14)?,
            "model": row.get::<_, Option<String>>(15)?,
            "status": row.get::<_, Option<String>>(16)?,
            "countedInMetrics": false
        }))
    })?;
    let mut events = Vec::new();
    for row in rows {
        events.push(row?);
    }
    let mut session_stmt = db.prepare(
        "SELECT client, conversation_id, linked_session_id, coverage_start_utc, last_event_utc,
                loop_ended, session_ended, status
         FROM hook_sessions
         ORDER BY last_event_utc DESC
         LIMIT 200",
    )?;
    let session_rows = session_stmt.query_map([], |row| {
        Ok(json!({
            "client": row.get::<_, String>(0)?,
            "conversationId": row.get::<_, String>(1)?,
            "linkedSessionId": row.get::<_, Option<String>>(2)?,
            "coverageStartUtc": row.get::<_, Option<String>>(3)?,
            "lastEventUtc": row.get::<_, Option<String>>(4)?,
            "loopEnded": row.get::<_, i64>(5)? == 1,
            "sessionEnded": row.get::<_, i64>(6)? == 1,
            "status": row.get::<_, String>(7)?,
            "statusLabel": status_label(&row.get::<_, String>(7)?)
        }))
    })?;
    let mut sessions = Vec::new();
    for row in session_rows {
        sessions.push(row?);
    }
    Ok(json!({
        "events": events,
        "sessions": sessions,
        "countedInMetrics": false
    }))
}

pub fn list_overlay(db: &Connection) -> Result<Value> {
    ensure_schema(db)?;
    let mut stmt = db.prepare(
        "SELECT client, event_name, conversation_id, call_id, tool_name, received_utc, coverage_start,
                session_status, link_level
         FROM hook_events
         WHERE overlay_only = 1
         ORDER BY received_utc DESC
         LIMIT 500",
    )?;
    let rows = stmt.query_map([], |row| {
        Ok(json!({
            "client": row.get::<_, String>(0)?,
            "eventName": row.get::<_, String>(1)?,
            "conversationId": row.get::<_, Option<String>>(2)?,
            "callId": row.get::<_, Option<String>>(3)?,
            "toolName": row.get::<_, Option<String>>(4)?,
            "receivedUtc": row.get::<_, String>(5)?,
            "coverageStart": row.get::<_, i64>(6)? == 1,
            "sessionStatus": row.get::<_, Option<String>>(7)?,
            "linkLevel": row.get::<_, String>(8)?,
            "countedInMetrics": false,
            "note": "独立覆盖视图，不与原计量叠加"
        }))
    })?;
    let mut events = Vec::new();
    for row in rows {
        events.push(row?);
    }
    Ok(json!({
        "events": events,
        "countedInMetrics": false
    }))
}

pub fn list_gaps(db: &Connection) -> Result<Value> {
    ensure_schema(db)?;
    let mut stmt = db.prepare(
        "SELECT id, reason, dropped_count, dropped_bytes, recorded_utc
         FROM hook_gaps
         ORDER BY recorded_utc DESC
         LIMIT 200",
    )?;
    let rows = stmt.query_map([], |row| {
        Ok(json!({
            "id": row.get::<_, String>(0)?,
            "reason": row.get::<_, String>(1)?,
            "reasonLabel": gap_reason_label(&row.get::<_, String>(1)?),
            "droppedCount": row.get::<_, i64>(2)?,
            "droppedBytes": row.get::<_, i64>(3)?,
            "recordedUtc": row.get::<_, String>(4)?
        }))
    })?;
    let mut gaps = Vec::new();
    for row in rows {
        gaps.push(row?);
    }
    Ok(json!({ "gaps": gaps }))
}

fn status_label(status: &str) -> &'static str {
    match status {
        "ended" => "已观察到会话结束",
        "loop_ended" => "执行循环已结束（对话未关闭）",
        "unobserved_end" => "未观察到结束",
        other if other == "unknown" => "未知",
        _ => "沿用转录状态",
    }
}

fn gap_reason_label(reason: &str) -> &'static str {
    match reason {
        "queue_full" => "队列达到 50 MB 上限，已丢弃最旧未处理项",
        "expired" => "队列项超过 24 小时，已丢弃并记录缺口",
        "stdin_over_limit" => "Hook 输入超过上限，已丢弃且未干预客户端",
        "stdin_invalid_json" => "Hook 输入不是合法 JSON，已忽略且未干预客户端",
        "event_too_large" => "最小元数据仍超过单条上限，已丢弃",
        "consume_failed" => "主程序消费失败，队列项保留待重试",
        "consume_invalid" => "队列文件损坏或无法解析，已隔离且未删除原始内容",
        _ => "采集缺口",
    }
}

pub fn hook_event_count(db: &Connection) -> Result<i64> {
    ensure_schema(db)?;
    let count: i64 = db.query_row("SELECT COUNT(1) FROM hook_events", [], |row| row.get(0))?;
    Ok(count)
}

#[cfg(test)]
mod tests {
    use super::{build_stable_dedup_key, consume_payload, hook_event_count};
    use super::super::schema::ensure_schema;
    use rusqlite::Connection;
    use serde_json::json;

    fn memory_db() -> Connection {
        let db = Connection::open_in_memory().expect("memory db");
        ensure_schema(&db).expect("hook schema");
        db
    }

    fn tool_payload(
        local_event_id: &str,
        conversation_id: &str,
        generation_id: &str,
        occurred_utc: &str,
        call_id: Option<&str>,
        invocation_num: Option<i64>,
    ) -> serde_json::Value {
        let mut fields = json!({
            "conversation_id": conversation_id,
            "generation_id": generation_id,
            "timestamp": occurred_utc,
            "tool_name": "read_file"
        });
        if let Some(call_id) = call_id {
            fields["tool_call_id"] = json!(call_id);
        }
        if let Some(invocation_num) = invocation_num {
            fields["invocationNum"] = json!(invocation_num);
        }
        json!({
            "schema_version": 1,
            "local_event_id": local_event_id,
            "client": "cursor",
            "event_name": "preToolUse",
            "received_utc": occurred_utc,
            "fields": fields
        })
    }

    #[test]
    fn same_round_tools_without_call_id_are_kept() {
        let mut db = memory_db();
        let first = tool_payload(
            "round-tool-a",
            "conv-round",
            "gen-same",
            "2026-12-22T01:00:00Z",
            None,
            None,
        );
        let second = tool_payload(
            "round-tool-b",
            "conv-round",
            "gen-same",
            "2026-12-22T01:00:00Z",
            None,
            None,
        );
        consume_payload(&mut db, &first).expect("first tool");
        consume_payload(&mut db, &second).expect("second tool");
        assert_eq!(hook_event_count(&db).expect("count"), 2);
        let overlay_count: i64 = db
            .query_row(
                "SELECT COUNT(1) FROM hook_events WHERE overlay_only = 1",
                [],
                |row| row.get(0),
            )
            .expect("overlay count");
        assert_eq!(overlay_count, 2);
        assert!(build_stable_dedup_key(
            "cursor",
            "preToolUse",
            Some("conv-round"),
            Some("gen-same"),
            None,
            Some("2026-12-22T01:00:00Z"),
            None,
        )
        .is_none());
    }

    #[test]
    fn call_id_dedup_includes_session_scope() {
        let first = build_stable_dedup_key(
            "cursor",
            "preToolUse",
            Some("conv-a"),
            Some("gen-1"),
            Some("shared-call"),
            Some("2026-12-22T01:00:00Z"),
            None,
        );
        let second = build_stable_dedup_key(
            "cursor",
            "preToolUse",
            Some("conv-b"),
            Some("gen-1"),
            Some("shared-call"),
            Some("2026-12-22T01:00:00Z"),
            None,
        );
        let replay = build_stable_dedup_key(
            "cursor",
            "preToolUse",
            Some("conv-a"),
            Some("gen-2"),
            Some("shared-call"),
            Some("2026-12-22T01:00:01Z"),
            None,
        );
        assert!(first.is_some());
        assert_ne!(first, second);
        assert_eq!(first, replay);
        let mut db = memory_db();
        consume_payload(
            &mut db,
            &tool_payload(
                "scope-a",
                "conv-a",
                "gen-1",
                "2026-12-22T01:00:00Z",
                Some("shared-call"),
                None,
            ),
        )
        .expect("session a");
        consume_payload(
            &mut db,
            &tool_payload(
                "scope-b",
                "conv-b",
                "gen-1",
                "2026-12-22T01:00:00Z",
                Some("shared-call"),
                None,
            ),
        )
        .expect("session b");
        consume_payload(
            &mut db,
            &tool_payload(
                "scope-a-replay",
                "conv-a",
                "gen-1",
                "2026-12-22T01:00:02Z",
                Some("shared-call"),
                None,
            ),
        )
        .expect("session a replay");
        assert_eq!(hook_event_count(&db).expect("count"), 2);
    }

    #[test]
    fn invocation_and_lifecycle_dedup_remain() {
        let invocation = build_stable_dedup_key(
            "antigravity",
            "PreInvocation",
            Some("ag-conv"),
            None,
            None,
            None,
            Some(3),
        );
        let invocation_replay = build_stable_dedup_key(
            "antigravity",
            "PreInvocation",
            Some("ag-conv"),
            Some("gen-other"),
            None,
            Some("2026-12-22T02:00:00Z"),
            Some(3),
        );
        assert!(invocation.is_some());
        assert_eq!(invocation, invocation_replay);
        let start = build_stable_dedup_key(
            "cursor",
            "sessionStart",
            Some("conv-life"),
            Some("gen-life"),
            None,
            Some("2026-12-22T03:00:00Z"),
            None,
        );
        let start_replay = build_stable_dedup_key(
            "cursor",
            "sessionStart",
            Some("conv-life"),
            Some("gen-other"),
            None,
            Some("2026-12-22T03:00:01Z"),
            None,
        );
        assert!(start.is_some());
        assert_eq!(start, start_replay);
        let stop = build_stable_dedup_key(
            "antigravity",
            "Stop",
            Some("ag-conv"),
            Some("gen-stop"),
            None,
            Some("2026-12-22T04:00:00Z"),
            None,
        );
        assert!(stop.is_none());
    }
}

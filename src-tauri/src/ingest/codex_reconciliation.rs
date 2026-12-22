use super::contract::{now_utc, ParsedEventDraft, SourceFileInput};
use rusqlite::{params, Connection, OptionalExtension};

const CODEX_ANON_SNAPSHOT_PREFIX: &str = "codex:snap:";

pub fn is_codex_anonymous_snapshot(agent: &str, ev: &ParsedEventDraft) -> bool {
    if agent != "codex" {
        return false;
    }
    let Some(u) = ev.usage.as_ref() else {
        return false;
    };
    if !u.is_snapshot {
        return false;
    }
    if u.response_id.is_some() {
        return false;
    }
    u.fact_key.starts_with(CODEX_ANON_SNAPSHOT_PREFIX)
}

pub fn is_codex_primary_usage_detail(agent: &str, ev: &ParsedEventDraft) -> bool {
    if agent != "codex" {
        return false;
    }
    let Some(u) = ev.usage.as_ref() else {
        return false;
    };
    if u.is_snapshot {
        return false;
    }
    ev.kind == "usage_reported" && u.scope == "request"
}

pub fn has_primary_usage_detail_in_file(db: &Connection, source_id: &str, file_id: &str) -> anyhow::Result<bool> {
    let flagged: Option<i64> = db
        .query_row(
            "SELECT has_detail FROM file_detail_flags WHERE file_id = ?1",
            params![file_id],
            |row| row.get(0),
        )
        .optional()?;
    if flagged == Some(1) {
        return Ok(true);
    }
    let existing: Option<i64> = db
        .query_row(
            "SELECT 1 FROM events WHERE file_id = ?1 AND kind = 'usage_reported' LIMIT 1",
            params![file_id],
            |row| row.get(0),
        )
        .optional()?;
    if existing.is_some() {
        db.execute(
            "INSERT OR IGNORE INTO file_detail_flags (file_id, source_id, has_detail, updated_utc) VALUES (?1, ?2, 1, ?3)",
            params![file_id, source_id, now_utc()],
        )?;
        return Ok(true);
    }
    Ok(false)
}

pub fn mark_file_has_detail_and_suppress_historical_anonymous_snapshots(
    db: &Connection,
    source_id: &str,
    file_ctx: &SourceFileInput,
) -> anyhow::Result<usize> {
    let changes = db.execute(
        "INSERT OR IGNORE INTO file_detail_flags (file_id, source_id, has_detail, updated_utc) VALUES (?1, ?2, 1, ?3)",
        params![file_ctx.file_id, source_id, now_utc()],
    )?;
    if changes == 0 {
        return Ok(0);
    }
    let mut stmt = db.prepare(
        "SELECT uf.id
         FROM events e
         JOIN usage_facts uf ON uf.event_id = e.id
         WHERE e.file_id = ?1
           AND e.kind = 'usage_snapshot'
           AND uf.counted = 1
           AND uf.fact_key LIKE 'codex:snap:%'",
    )?;
    let ids: Vec<String> = stmt
        .query_map(params![file_ctx.file_id], |row| row.get(0))?
        .filter_map(|r| r.ok())
        .collect();
    for id in &ids {
        db.execute(
            "UPDATE usage_facts
             SET counted = 0,
                 fact_key = fact_key || ':superseded_file:' || id,
                 formula_note = formula_note || '（同文件已有 token_usage_record 明细，匿名快照已取消计入，仅作对账）'
             WHERE id = ?1",
            params![id],
        )?;
    }
    Ok(ids.len())
}

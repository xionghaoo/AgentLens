use anyhow::Result;
use rusqlite::Connection;

pub fn ensure_schema(db: &Connection) -> Result<()> {
    db.execute_batch(
        r#"
        CREATE TABLE IF NOT EXISTS hook_settings (
          key TEXT PRIMARY KEY,
          value TEXT NOT NULL,
          updated_utc TEXT NOT NULL
        );

        CREATE TABLE IF NOT EXISTS hook_events (
          id TEXT PRIMARY KEY,
          local_event_id TEXT NOT NULL UNIQUE,
          stable_dedup_key TEXT UNIQUE,
          client TEXT NOT NULL,
          event_name TEXT NOT NULL,
          conversation_id TEXT,
          generation_id TEXT,
          call_id TEXT,
          tool_name TEXT,
          invocation_num INTEGER,
          model TEXT,
          status TEXT,
          occurred_utc TEXT,
          received_utc TEXT NOT NULL,
          consumed_utc TEXT NOT NULL,
          linked_session_id TEXT,
          linked_tool_call_id TEXT,
          link_level TEXT NOT NULL,
          overlay_only INTEGER NOT NULL DEFAULT 0,
          counted INTEGER NOT NULL DEFAULT 0,
          coverage_start INTEGER NOT NULL DEFAULT 0,
          session_status TEXT,
          supplement_json TEXT
        );

        CREATE TABLE IF NOT EXISTS hook_gaps (
          id TEXT PRIMARY KEY,
          reason TEXT NOT NULL,
          dropped_count INTEGER NOT NULL DEFAULT 0,
          dropped_bytes INTEGER NOT NULL DEFAULT 0,
          recorded_utc TEXT NOT NULL
        );

        CREATE TABLE IF NOT EXISTS hook_sessions (
          client TEXT NOT NULL,
          conversation_id TEXT NOT NULL,
          linked_session_id TEXT,
          coverage_start_utc TEXT,
          last_event_utc TEXT,
          loop_ended INTEGER NOT NULL DEFAULT 0,
          session_ended INTEGER NOT NULL DEFAULT 0,
          status TEXT NOT NULL DEFAULT 'unobserved_end',
          PRIMARY KEY (client, conversation_id)
        );

        CREATE INDEX IF NOT EXISTS idx_hook_events_client_time
          ON hook_events(client, received_utc);
        CREATE INDEX IF NOT EXISTS idx_hook_events_conversation
          ON hook_events(client, conversation_id);
        CREATE INDEX IF NOT EXISTS idx_hook_events_overlay
          ON hook_events(overlay_only, received_utc);
        "#,
    )?;
    Ok(())
}

pub fn setting_or_default(db: &Connection, key: &str, default_value: &str) -> Result<String> {
    let mut stmt = db.prepare("SELECT value FROM hook_settings WHERE key = ?1")?;
    let mut rows = stmt.query([key])?;
    if let Some(row) = rows.next()? {
        let value: String = row.get(0)?;
        return Ok(value);
    }
    Ok(default_value.to_string())
}

pub fn put_setting(db: &Connection, key: &str, value: &str, updated_utc: &str) -> Result<()> {
    db.execute(
        "INSERT INTO hook_settings(key, value, updated_utc) VALUES(?1, ?2, ?3)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_utc = excluded.updated_utc",
        rusqlite::params![key, value, updated_utc],
    )?;
    Ok(())
}

pub fn is_enabled(db: &Connection) -> Result<bool> {
    Ok(setting_or_default(db, "enabled", "0")? == "1")
}

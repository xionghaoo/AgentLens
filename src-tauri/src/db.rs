use anyhow::{Context, Result};
use chrono::{SecondsFormat, Utc};
use rusqlite::{Connection, OptionalExtension};
use sha2::{Digest, Sha256};
use std::fs;
use std::path::Path;
use uuid::Uuid;

const MIGRATION_1_NAME: &str = "initial_agentlens_schema";
const MIGRATION_2_NAME: &str = "perf_indexes_v2";
const MIGRATION_3_NAME: &str = "codex_reconciliation_and_context_index_v3";

const MIGRATION_1_SQL: &str = r#"
      CREATE TABLE IF NOT EXISTS schema_migrations (
        version INTEGER PRIMARY KEY,
        name TEXT NOT NULL,
        applied_utc TEXT NOT NULL
      );

      CREATE TABLE IF NOT EXISTS app_settings (
        key TEXT PRIMARY KEY,
        value TEXT NOT NULL,
        updated_utc TEXT NOT NULL
      );

      CREATE TABLE IF NOT EXISTS sources (
        id TEXT PRIMARY KEY,
        agent TEXT NOT NULL CHECK(agent IN ('codex', 'cursor', 'antigravity')),
        root_alias TEXT NOT NULL,
        adapter_version TEXT NOT NULL,
        capabilities_json TEXT NOT NULL,
        state TEXT NOT NULL CHECK(state IN ('active', 'paused', 'error', 'offline')),
        scan_range_mode TEXT NOT NULL DEFAULT 'last_30_days',
        scan_since_utc TEXT,
        last_scan_utc TEXT,
        last_success_utc TEXT,
        last_error TEXT,
        created_utc TEXT NOT NULL
      );

      CREATE TABLE IF NOT EXISTS source_paths (
        source_id TEXT PRIMARY KEY REFERENCES sources(id) ON DELETE CASCADE,
        real_root_path TEXT NOT NULL
      );

      CREATE TABLE IF NOT EXISTS files (
        id TEXT PRIMARY KEY,
        source_id TEXT NOT NULL REFERENCES sources(id) ON DELETE CASCADE,
        physical_id TEXT NOT NULL,
        generation INTEGER NOT NULL DEFAULT 1,
        relative_path TEXT NOT NULL,
        file_alias TEXT NOT NULL,
        offset INTEGER NOT NULL DEFAULT 0,
        file_size INTEGER NOT NULL DEFAULT 0,
        mtime_utc TEXT,
        anchor_hash TEXT,
        anchor_offset INTEGER NOT NULL DEFAULT 0,
        overlap_isolated INTEGER NOT NULL DEFAULT 0,
        active INTEGER NOT NULL DEFAULT 1,
        last_scanned_utc TEXT,
        UNIQUE(source_id, physical_id, generation)
      );

      CREATE TABLE IF NOT EXISTS sessions (
        id TEXT PRIMARY KEY,
        source_id TEXT NOT NULL REFERENCES sources(id) ON DELETE CASCADE,
        external_id TEXT NOT NULL,
        parent_id TEXT,
        project_key TEXT,
        model TEXT,
        status TEXT NOT NULL DEFAULT 'unknown',
        start_utc TEXT,
        end_utc TEXT,
        file_last_activity_utc TEXT,
        time_basis TEXT NOT NULL DEFAULT 'missing',
        has_compaction INTEGER NOT NULL DEFAULT 0,
        has_truncation INTEGER NOT NULL DEFAULT 0,
        UNIQUE(source_id, external_id)
      );

      CREATE TABLE IF NOT EXISTS turns (
        id TEXT PRIMARY KEY,
        session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
        source_id TEXT NOT NULL REFERENCES sources(id) ON DELETE CASCADE,
        external_id TEXT,
        sequence INTEGER NOT NULL,
        status TEXT NOT NULL DEFAULT 'unobserved_end',
        basis TEXT NOT NULL DEFAULT 'inferred',
        start_utc TEXT,
        end_utc TEXT,
        UNIQUE(session_id, sequence)
      );

      CREATE TABLE IF NOT EXISTS events (
        id TEXT PRIMARY KEY,
        source_id TEXT NOT NULL REFERENCES sources(id) ON DELETE CASCADE,
        session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
        turn_id TEXT REFERENCES turns(id) ON DELETE SET NULL,
        request_id TEXT,
        file_id TEXT NOT NULL REFERENCES files(id) ON DELETE CASCADE,
        offset INTEGER NOT NULL,
        byte_length INTEGER NOT NULL DEFAULT 0,
        ordinal INTEGER NOT NULL DEFAULT 0,
        kind TEXT NOT NULL,
        role TEXT,
        model TEXT,
        status TEXT,
        step_index INTEGER,
        time_utc TEXT,
        observed_utc TEXT NOT NULL,
        time_basis TEXT NOT NULL DEFAULT 'missing',
        quality TEXT NOT NULL DEFAULT 'unknown',
        link_level TEXT NOT NULL DEFAULT 'unlinked',
        adapter_version TEXT NOT NULL,
        summary TEXT NOT NULL DEFAULT '',
        truncated INTEGER NOT NULL DEFAULT 0,
        has_compaction INTEGER NOT NULL DEFAULT 0,
        has_cancellation INTEGER NOT NULL DEFAULT 0,
        meta_json TEXT,
        UNIQUE(file_id, offset, ordinal)
      );

      CREATE TABLE IF NOT EXISTS usage_facts (
        id TEXT PRIMARY KEY,
        source_id TEXT NOT NULL REFERENCES sources(id) ON DELETE CASCADE,
        session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
        event_id TEXT NOT NULL REFERENCES events(id) ON DELETE CASCADE,
        fact_key TEXT NOT NULL,
        scope TEXT NOT NULL,
        mode TEXT NOT NULL,
        semantics TEXT NOT NULL,
        model TEXT,
        input_raw INTEGER,
        cache_read_raw INTEGER,
        cache_write_raw INTEGER,
        uncached_derived INTEGER,
        output_raw INTEGER,
        reasoning_raw INTEGER,
        total_input_value INTEGER,
        context_window_capacity INTEGER,
        quality_json TEXT NOT NULL,
        formula_note TEXT NOT NULL DEFAULT '',
        counted INTEGER NOT NULL DEFAULT 1,
        time_utc TEXT,
        UNIQUE(source_id, fact_key, counted)
      );

      CREATE TABLE IF NOT EXISTS tool_calls (
        id TEXT PRIMARY KEY,
        source_id TEXT NOT NULL REFERENCES sources(id) ON DELETE CASCADE,
        session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
        turn_id TEXT REFERENCES turns(id) ON DELETE SET NULL,
        call_key TEXT,
        begin_event_id TEXT REFERENCES events(id) ON DELETE SET NULL,
        end_event_id TEXT REFERENCES events(id) ON DELETE SET NULL,
        tool TEXT NOT NULL,
        server TEXT,
        is_mcp INTEGER NOT NULL DEFAULT 0,
        status TEXT NOT NULL DEFAULT 'incomplete',
        link_level TEXT NOT NULL DEFAULT 'unlinked',
        duration_ms INTEGER,
        result_length INTEGER,
        arg_fingerprint TEXT,
        result_fingerprint TEXT,
        file_key TEXT,
        range_key TEXT,
        truncated INTEGER NOT NULL DEFAULT 0,
        begin_time_utc TEXT,
        end_time_utc TEXT
      );

      CREATE TABLE IF NOT EXISTS context_items (
        id TEXT PRIMARY KEY,
        source_id TEXT NOT NULL REFERENCES sources(id) ON DELETE CASCADE,
        session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
        turn_id TEXT REFERENCES turns(id) ON DELETE SET NULL,
        event_id TEXT NOT NULL REFERENCES events(id) ON DELETE CASCADE,
        category TEXT NOT NULL,
        length_chars INTEGER NOT NULL DEFAULT 0,
        length_bytes INTEGER NOT NULL DEFAULT 0,
        token_estimate INTEGER,
        tokenizer_id TEXT NOT NULL,
        content_key TEXT NOT NULL,
        item_name TEXT,
        evidence_kind TEXT,
        truncated INTEGER NOT NULL DEFAULT 0
      );

      CREATE TABLE IF NOT EXISTS imports (
        id TEXT PRIMARY KEY,
        source_id TEXT NOT NULL REFERENCES sources(id) ON DELETE CASCADE,
        digest TEXT NOT NULL,
        mapping_version TEXT NOT NULL,
        imported_utc TEXT NOT NULL,
        row_count INTEGER NOT NULL DEFAULT 0,
        UNIQUE(source_id, digest)
      );

      CREATE TABLE IF NOT EXISTS issues (
        id TEXT PRIMARY KEY,
        source_id TEXT NOT NULL REFERENCES sources(id) ON DELETE CASCADE,
        file_id TEXT REFERENCES files(id) ON DELETE SET NULL,
        file_alias TEXT,
        offset INTEGER,
        code TEXT NOT NULL,
        message TEXT NOT NULL,
        count INTEGER NOT NULL DEFAULT 1,
        first_seen_utc TEXT NOT NULL,
        last_seen_utc TEXT NOT NULL
      );

      CREATE TABLE IF NOT EXISTS daily_rollups (
        day TEXT NOT NULL,
        timezone TEXT NOT NULL,
        source_id TEXT NOT NULL REFERENCES sources(id) ON DELETE CASCADE,
        project_key TEXT NOT NULL,
        model TEXT NOT NULL,
        semantics TEXT NOT NULL,
        rule_version TEXT NOT NULL,
        values_json TEXT NOT NULL,
        updated_utc TEXT NOT NULL,
        PRIMARY KEY (day, timezone, source_id, project_key, model, semantics, rule_version)
      );

      CREATE TABLE IF NOT EXISTS purge_exclusions (
        id TEXT PRIMARY KEY,
        source_id TEXT NOT NULL,
        start_utc TEXT,
        end_utc TEXT,
        purged_utc TEXT NOT NULL
      );

      CREATE TABLE IF NOT EXISTS rule_settings (
        rule_id TEXT PRIMARY KEY,
        enabled INTEGER NOT NULL DEFAULT 1,
        threshold_json TEXT NOT NULL,
        updated_utc TEXT NOT NULL
      );

      CREATE TABLE IF NOT EXISTS snapshot_baselines (
        source_id TEXT NOT NULL REFERENCES sources(id) ON DELETE CASCADE,
        session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
        file_id TEXT NOT NULL REFERENCES files(id) ON DELETE CASCADE,
        last_total_input INTEGER,
        last_cache_read INTEGER,
        last_output INTEGER,
        last_reasoning INTEGER,
        last_offset INTEGER NOT NULL DEFAULT 0,
        PRIMARY KEY (source_id, session_id, file_id)
      );

      CREATE INDEX IF NOT EXISTS idx_files_source_active ON files(source_id, active);
      CREATE INDEX IF NOT EXISTS idx_sessions_source_start ON sessions(source_id, start_utc);
      CREATE INDEX IF NOT EXISTS idx_events_session_time_offset ON events(session_id, time_utc, offset);
      CREATE INDEX IF NOT EXISTS idx_events_kind_time ON events(kind, time_utc);
      CREATE INDEX IF NOT EXISTS idx_events_source_time ON events(source_id, time_utc);
      CREATE INDEX IF NOT EXISTS idx_usage_facts_scope_counted ON usage_facts(scope, counted);
      CREATE INDEX IF NOT EXISTS idx_usage_facts_source_time ON usage_facts(source_id, time_utc);
      CREATE INDEX IF NOT EXISTS idx_usage_facts_session_counted ON usage_facts(session_id, counted);
      CREATE INDEX IF NOT EXISTS idx_tool_calls_server_tool_status ON tool_calls(server, tool, status);
      CREATE INDEX IF NOT EXISTS idx_tool_calls_session_callkey ON tool_calls(session_id, call_key);
      CREATE INDEX IF NOT EXISTS idx_context_items_session_event ON context_items(session_id, event_id);
      CREATE INDEX IF NOT EXISTS idx_context_items_category ON context_items(category, evidence_kind);
      CREATE INDEX IF NOT EXISTS idx_issues_source_code ON issues(source_id, code);
"#;

const MIGRATION_2_SQL: &str = r#"
      CREATE INDEX IF NOT EXISTS idx_files_source_relpath_active ON files(source_id, relative_path, active);
      CREATE INDEX IF NOT EXISTS idx_turns_session_external ON turns(session_id, external_id);
      CREATE INDEX IF NOT EXISTS idx_context_items_session_cat_key ON context_items(session_id, category, content_key);
      CREATE INDEX IF NOT EXISTS idx_usage_facts_source_counted ON usage_facts(source_id, counted);
      CREATE INDEX IF NOT EXISTS idx_issues_source_last_seen ON issues(source_id, last_seen_utc DESC);
      CREATE INDEX IF NOT EXISTS idx_issues_last_seen ON issues(last_seen_utc DESC);
      CREATE INDEX IF NOT EXISTS idx_events_file_offset ON events(file_id, offset);
      CREATE INDEX IF NOT EXISTS idx_tool_calls_source_status ON tool_calls(source_id, status);
"#;

const MIGRATION_3_SQL: &str = r#"
      CREATE TABLE IF NOT EXISTS file_detail_flags (
        file_id TEXT PRIMARY KEY REFERENCES files(id) ON DELETE CASCADE,
        source_id TEXT NOT NULL REFERENCES sources(id) ON DELETE CASCADE,
        has_detail INTEGER NOT NULL DEFAULT 1,
        updated_utc TEXT NOT NULL
      );

      CREATE INDEX IF NOT EXISTS idx_usage_facts_event_counted ON usage_facts(event_id, counted);
      CREATE INDEX IF NOT EXISTS idx_events_file_kind ON events(file_id, kind);
"#;

struct Migration {
    version: i64,
    name: &'static str,
    sql: &'static str,
}

const MIGRATIONS: &[Migration] = &[
    Migration {
        version: 1,
        name: MIGRATION_1_NAME,
        sql: MIGRATION_1_SQL,
    },
    Migration {
        version: 2,
        name: MIGRATION_2_NAME,
        sql: MIGRATION_2_SQL,
    },
    Migration {
        version: 3,
        name: MIGRATION_3_NAME,
        sql: MIGRATION_3_SQL,
    },
];

struct DefaultRuleSetting {
    rule_id: &'static str,
    enabled: i64,
    threshold_json: &'static str,
}

const DEFAULT_RULE_SETTINGS: &[DefaultRuleSetting] = &[
    DefaultRuleSetting {
        rule_id: "repeated_read",
        enabled: 1,
        threshold_json: r#"{"minCount":3}"#,
    },
    DefaultRuleSetting {
        rule_id: "large_output",
        enabled: 1,
        threshold_json: r#"{"minTokens":8000,"minBytes":32768}"#,
    },
    DefaultRuleSetting {
        rule_id: "tool_retry",
        enabled: 1,
        threshold_json: r#"{"minFailures":2,"windowSeconds":60}"#,
    },
    DefaultRuleSetting {
        rule_id: "low_usage_skill",
        enabled: 1,
        threshold_json: r#"{"minDays":30,"minSessions":10}"#,
    },
];

pub fn open(path: &std::path::Path) -> anyhow::Result<rusqlite::Connection> {
    if path.as_os_str() != ":memory:" {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)
                    .with_context(|| format!("无法创建数据库目录: {}", parent.display()))?;
            }
        }
    }
    let conn = Connection::open(path).with_context(|| format!("无法打开数据库: {}", path.display()))?;
    conn.execute_batch("PRAGMA busy_timeout = 5000;")?;
    if is_initialized(&conn)? {
        configure_runtime_pragmas(&conn, path)?;
        return Ok(conn);
    }
    configure_pragmas(&conn, path)?;
    migrate(&conn, path)?;
    ensure_defaults(&conn)?;
    Ok(conn)
}

fn configure_runtime_pragmas(conn: &Connection, path: &Path) -> Result<()> {
    conn.execute_batch("PRAGMA foreign_keys = ON;")?;
    if path.as_os_str() != ":memory:" {
        let journal_mode: String = conn.query_row("PRAGMA journal_mode;", [], |row| row.get(0))?;
        if !journal_mode.eq_ignore_ascii_case("wal") {
            conn.execute_batch("PRAGMA journal_mode = WAL;")?;
        }
        conn.execute_batch("PRAGMA synchronous = NORMAL;")?;
    }
    conn.execute_batch("PRAGMA busy_timeout = 5000;")?;
    conn.execute_batch("PRAGMA temp_store = MEMORY;")?;
    conn.execute_batch("PRAGMA cache_size = -32000;")?;
    Ok(())
}

fn configure_pragmas(conn: &Connection, path: &Path) -> Result<()> {
    configure_runtime_pragmas(conn, path)
}

fn is_initialized(conn: &Connection) -> Result<bool> {
    if !table_exists(conn, "schema_migrations")? {
        return Ok(false);
    }
    let applied: i64 = conn.query_row(
        "SELECT COUNT(*) FROM schema_migrations WHERE version IN (1, 2, 3)",
        [],
        |row| row.get(0),
    )?;
    if applied < MIGRATIONS.len() as i64 {
        return Ok(false);
    }
    are_defaults_ready(conn)
}

fn are_defaults_ready(conn: &Connection) -> Result<bool> {
    if !table_exists(conn, "app_settings")? || !table_exists(conn, "rule_settings")? {
        return Ok(false);
    }
    let existing_secret: Option<String> = conn
        .query_row(
            "SELECT value FROM app_settings WHERE key = ?1",
            ["hmac_secret_hex"],
            |row| row.get(0),
        )
        .optional()?;
    if existing_secret.as_ref().map(|value| !value.is_empty()).unwrap_or(false) == false {
        return Ok(false);
    }
    for rule in DEFAULT_RULE_SETTINGS {
        let present: i64 = conn.query_row(
            "SELECT COUNT(*) FROM rule_settings WHERE rule_id = ?1",
            [rule.rule_id],
            |row| row.get(0),
        )?;
        if present == 0 {
            return Ok(false);
        }
    }
    Ok(true)
}

fn table_exists(conn: &Connection, name: &str) -> Result<bool> {
    let count: i64 = conn.query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
        [name],
        |row| row.get(0),
    )?;
    Ok(count > 0)
}

fn migrate(conn: &Connection, path: &Path) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS schema_migrations (
            version INTEGER PRIMARY KEY,
            name TEXT NOT NULL,
            applied_utc TEXT NOT NULL
        );",
    )?;
    let mut applied = std::collections::HashSet::new();
    {
        let mut stmt = conn.prepare("SELECT version FROM schema_migrations")?;
        let rows = stmt.query_map([], |row| row.get::<_, i64>(0))?;
        for row in rows {
            applied.insert(row?);
        }
    }
    let pending: Vec<&Migration> = MIGRATIONS
        .iter()
        .filter(|migration| !applied.contains(&migration.version))
        .collect();
    if pending.is_empty() {
        return Ok(());
    }
    backup_before_migrate(path, !applied.is_empty())?;
    for migration in pending {
        let tx = conn.unchecked_transaction()?;
        tx.execute_batch(migration.sql)?;
        tx.execute(
            "INSERT INTO schema_migrations (version, name, applied_utc) VALUES (?1, ?2, ?3)",
            rusqlite::params![migration.version, migration.name, now_utc()],
        )?;
        tx.commit()?;
    }
    Ok(())
}

fn backup_before_migrate(path: &Path, has_applied: bool) -> Result<()> {
    if path.as_os_str() == ":memory:" || !has_applied {
        return Ok(());
    }
    if !path.exists() {
        return Ok(());
    }
    let metadata = fs::metadata(path)?;
    if metadata.len() == 0 {
        return Ok(());
    }
    let backup_path = path.with_file_name(format!(
        "{}.bak-{}",
        path.file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("agentlens.db"),
        Utc::now().timestamp_millis()
    ));
    let _ = fs::copy(path, backup_path);
    Ok(())
}

fn ensure_defaults(conn: &Connection) -> Result<()> {
    let existing_secret: Option<String> = conn
        .query_row(
            "SELECT value FROM app_settings WHERE key = ?1",
            ["hmac_secret_hex"],
            |row| row.get(0),
        )
        .optional()?;
    if existing_secret.as_ref().map(|value| !value.is_empty()).unwrap_or(false) {
        // keep existing secret
    } else {
        let key = generate_random_key_hex(32);
        conn.execute(
            "INSERT OR REPLACE INTO app_settings (key, value, updated_utc) VALUES (?1, ?2, ?3)",
            rusqlite::params!["hmac_secret_hex", key, now_utc()],
        )?;
    }
    let now = now_utc();
    for rule in DEFAULT_RULE_SETTINGS {
        conn.execute(
            "INSERT OR IGNORE INTO rule_settings (rule_id, enabled, threshold_json, updated_utc)
             VALUES (?1, ?2, ?3, ?4)",
            rusqlite::params![rule.rule_id, rule.enabled, rule.threshold_json, now],
        )?;
    }
    Ok(())
}

fn generate_random_key_hex(byte_len: usize) -> String {
    let mut bytes = Vec::with_capacity(byte_len);
    while bytes.len() < byte_len {
        let uuid = Uuid::new_v4();
        let mut hasher = Sha256::new();
        hasher.update(uuid.as_bytes());
        hasher.update(Uuid::new_v4().as_bytes());
        hasher.update(now_utc().as_bytes());
        bytes.extend_from_slice(&hasher.finalize());
    }
    bytes.truncate(byte_len);
    hex::encode(bytes)
}

fn now_utc() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)
}

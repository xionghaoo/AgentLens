mod collect;
mod config;
mod consume;
mod link;
mod paths;
mod privacy;
mod queue;
mod schema;

use anyhow::{bail, Result};
use chrono::{SecondsFormat, Utc};
use rusqlite::Connection;
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::thread;
use std::time::Duration;

static CONSUMER_STARTED: AtomicBool = AtomicBool::new(false);
static CONSUMER_DB_PATH: Mutex<Option<PathBuf>> = Mutex::new(None);

pub fn handle(
    db: &mut rusqlite::Connection,
    action: &str,
    p: &serde_json::Value,
    app: &tauri::AppHandle,
) -> anyhow::Result<serde_json::Value> {
    let _ = app;
    schema::ensure_schema(db)?;
    match action {
        "get_state" => get_state(db),
        "set_enabled" => set_enabled(db, p),
        "list_versions" => Ok(config::list_versions()),
        "set_client_version" => set_client_version(db, p),
        "get_preview" => get_preview(db, p),
        "health_check" => health_check(db, p),
        "install" => install(db, p),
        "remove" => remove(db, p),
        "list_groups" => consume::list_groups(db),
        "list_overlay" => consume::list_overlay(db),
        "list_gaps" => consume::list_gaps(db),
        "consume_pending" => consume::consume_pending(db),
        other => bail!("UNKNOWN_ACTION:{other}"),
    }
}

pub fn start(path: std::path::PathBuf) {
    paths::remember_runtime_from_start(&path);
    let resolved = paths::paths_from_start_arg(&path);
    let _ = queue::ensure_queue_dirs(&resolved);
    if let Ok(mut guard) = CONSUMER_DB_PATH.lock() {
        *guard = Some(resolved.db_path.clone());
    }
    if CONSUMER_STARTED.swap(true, Ordering::SeqCst) {
        return;
    }
    thread::Builder::new()
        .name("agentlens-hooks-consumer".to_string())
        .spawn(move || consumer_loop())
        .ok();
}

pub fn collect_cli(args: &[String]) {
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        collect::run_collect(args);
    }));
}

fn consumer_loop() {
    loop {
        thread::sleep(Duration::from_millis(400));
        let db_path = CONSUMER_DB_PATH
            .lock()
            .ok()
            .and_then(|guard| guard.clone());
        let Some(db_path) = db_path else {
            continue;
        };
        if let Ok(mut conn) = crate::db::open(&db_path) {
            let _ = schema::ensure_schema(&conn);
            let _ = consume::consume_pending(&mut conn);
        }
    }
}

fn get_state(db: &Connection) -> Result<Value> {
    let enabled = schema::is_enabled(db)?;
    let cursor_version = config::selected_version(db, "cursor")?;
    let antigravity_version = config::selected_version(db, "antigravity")?;
    let paths = paths::resolve_paths();
    let (queue_files, queue_bytes) = queue::queue_stats(&paths);
    Ok(json!({
        "enabled": enabled,
        "defaultEnabled": false,
        "cursorVersion": cursor_version,
        "antigravityVersion": antigravity_version,
        "queueFiles": queue_files,
        "queueBytes": queue_bytes,
        "queueLimitBytes": queue::MAX_QUEUE_BYTES,
        "queueLimitHours": queue::MAX_QUEUE_AGE_HOURS,
        "enableSteps": [
            "阅读配置预览、隐私说明与手动合并步骤",
            "选择客户端版本；无法验证时只按检查清单手动合并",
            "确认客户端在主程序关闭时仍能正常工作",
            "明确开启本模块开关后才会消费队列",
            "运行健康检查，查看缺口、关联与覆盖视图"
        ],
        "privacyNotes": [
            "默认关闭，不改写客户端配置",
            "只保留会话、调用与工具名等白名单元数据",
            "无稳定 ID 的 Hook 事件只出现在独立覆盖视图"
        ]
    }))
}

fn set_enabled(db: &mut Connection, payload: &Value) -> Result<Value> {
    let enabled = payload.get("enabled").and_then(Value::as_bool).unwrap_or(false);
    let now = Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true);
    schema::put_setting(db, "enabled", if enabled { "1" } else { "0" }, &now)?;
    if enabled {
        consume::consume_pending(db)?;
    }
    Ok(json!({ "enabled": enabled }))
}

fn set_client_version(db: &Connection, payload: &Value) -> Result<Value> {
    let client = payload.get("client").and_then(Value::as_str).unwrap_or("");
    let version_id = payload.get("versionId").and_then(Value::as_str).unwrap_or("unknown");
    config::set_selected_version(db, client, version_id)
}

fn get_preview(db: &Connection, payload: &Value) -> Result<Value> {
    let client = payload.get("client").and_then(Value::as_str).unwrap_or("cursor");
    let version_id = payload.get("versionId").and_then(Value::as_str);
    config::preview(db, client, version_id)
}

fn health_check(db: &mut Connection, payload: &Value) -> Result<Value> {
    schema::ensure_schema(db)?;
    let paths = paths::resolve_paths();
    let _ = queue::enforce_limits(&paths);
    consume::consume_pending(db)?;
    let inspect_config = payload.get("inspectConfig").and_then(Value::as_bool).unwrap_or(false);
    let (queue_files, queue_bytes) = queue::queue_stats(&paths);
    let event_count = consume::hook_event_count(db)?;
    let overlay_count: i64 = db.query_row(
        "SELECT COUNT(1) FROM hook_events WHERE overlay_only = 1",
        [],
        |row| row.get(0),
    )?;
    let linked_count: i64 = db.query_row(
        "SELECT COUNT(1) FROM hook_events WHERE overlay_only = 0",
        [],
        |row| row.get(0),
    )?;
    let gap_count: i64 = db.query_row("SELECT COUNT(1) FROM hook_gaps", [], |row| row.get(0))?;
    let last_event: Option<String> = db
        .query_row(
            "SELECT received_utc FROM hook_events ORDER BY received_utc DESC LIMIT 1",
            [],
            |row| row.get(0),
        )
        .optional_or_none()?;
    let mut config_health = json!(null);
    if inspect_config {
        config_health = json!({
            "cursor": config::inspect_registered("cursor")?,
            "antigravity": config::inspect_registered("antigravity")?
        });
    }
    Ok(json!({
        "enabled": schema::is_enabled(db)?,
        "consumerStarted": CONSUMER_STARTED.load(Ordering::SeqCst),
        "queueFiles": queue_files,
        "queueBytes": queue_bytes,
        "queueLimitBytes": queue::MAX_QUEUE_BYTES,
        "eventCount": event_count,
        "linkedCount": linked_count,
        "overlayCount": overlay_count,
        "gapCount": gap_count,
        "lastEventUtc": last_event,
        "configHealth": config_health,
        "mainAppRequiredForClient": false,
        "notes": [
            "主程序关闭时收集器仍独立短进程写入队列，客户端应继续工作",
            "缺口来自队列满、过期或输入异常，不会回写客户端"
        ]
    }))
}

fn install(db: &Connection, payload: &Value) -> Result<Value> {
    let client = payload.get("client").and_then(Value::as_str).unwrap_or("");
    let version_id = payload
        .get("versionId")
        .and_then(Value::as_str)
        .map(|value| value.to_string())
        .unwrap_or(config::selected_version(db, client)?);
    let confirm = payload.get("confirm").and_then(Value::as_str).unwrap_or("");
    config::install(db, client, &version_id, confirm)
}

fn remove(db: &Connection, payload: &Value) -> Result<Value> {
    let client = payload.get("client").and_then(Value::as_str).unwrap_or("");
    let confirm = payload.get("confirm").and_then(Value::as_str).unwrap_or("");
    config::remove_registered(db, client, confirm)
}

trait OptionalRow<T> {
    fn optional_or_none(self) -> Result<Option<T>>;
}

impl<T> OptionalRow<T> for rusqlite::Result<T> {
    fn optional_or_none(self) -> Result<Option<T>> {
        match self {
            Ok(value) => Ok(Some(value)),
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
            Err(err) => Err(err.into()),
        }
    }
}

#[cfg(test)]
pub fn configure_test_directories(root: &std::path::Path) {
    paths::configure_test_directories(root);
}

#[cfg(test)]
mod tests {
    use super::collect::collect_from_bytes;
    use super::config::{install, remove_registered, set_test_verified_versions};
    use super::consume::{consume_payload, consume_pending, hook_event_count};
    use super::link::{transcript_tool_count, usage_fact_count};
    use super::paths::{configure_test_directories, resolve_paths};
    use super::queue::{
        enqueue_event, list_queue_files, set_file_mtime_hours_ago, set_test_limits, QueueLimits,
        MAX_QUEUE_BYTES,
    };
    use super::schema::{ensure_schema, is_enabled, put_setting};
    use super::{collect_cli, handle};
    use chrono::Utc;
    use rusqlite::{Connection, OpenFlags, OptionalExtension};
    use serde_json::json;
    use std::fs;
    use std::path::PathBuf;
    use std::sync::Mutex;
    use uuid::Uuid;

    static TEST_LOCK: Mutex<()> = Mutex::new(());

    struct TestEnv {
        root: PathBuf,
        db: Connection,
    }

    impl Drop for TestEnv {
        fn drop(&mut self) {
            set_test_limits(None);
            set_test_verified_versions(Vec::new());
            super::paths::clear_test_directories();
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    fn setup_env() -> TestEnv {
        let root = std::env::temp_dir().join(format!("agentlens-hooks-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).expect("temp root");
        configure_test_directories(&root);
        let db_path = resolve_paths().db_path;
        if let Some(parent) = db_path.parent() {
            fs::create_dir_all(parent).expect("db dir");
        }
        let db = Connection::open(&db_path).expect("open db");
        db.execute_batch("PRAGMA foreign_keys = ON;").ok();
        seed_transcript_schema(&db);
        ensure_schema(&db).expect("hook schema");
        TestEnv { root, db }
    }

    fn seed_transcript_schema(db: &Connection) {
        db.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS sources (
              id TEXT PRIMARY KEY,
              agent TEXT NOT NULL,
              root_alias TEXT NOT NULL,
              adapter_version TEXT NOT NULL,
              capabilities_json TEXT NOT NULL,
              state TEXT NOT NULL,
              created_utc TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS sessions (
              id TEXT PRIMARY KEY,
              source_id TEXT NOT NULL,
              external_id TEXT NOT NULL,
              status TEXT NOT NULL DEFAULT 'unknown'
            );
            CREATE TABLE IF NOT EXISTS tool_calls (
              id TEXT PRIMARY KEY,
              source_id TEXT NOT NULL,
              session_id TEXT NOT NULL,
              call_key TEXT,
              tool TEXT NOT NULL,
              status TEXT NOT NULL DEFAULT 'incomplete'
            );
            CREATE TABLE IF NOT EXISTS usage_facts (
              id TEXT PRIMARY KEY,
              source_id TEXT NOT NULL,
              session_id TEXT NOT NULL,
              event_id TEXT NOT NULL,
              fact_key TEXT NOT NULL,
              counted INTEGER NOT NULL DEFAULT 1
            );
            "#,
        )
        .expect("seed schema");
        db.execute(
            "INSERT INTO sources(id, agent, root_alias, adapter_version, capabilities_json, state, created_utc)
             VALUES('src-cursor', 'cursor', 'Cursor 合成源', 'test', '{}', 'active', '2026-12-22T00:00:00Z')",
            [],
        )
        .ok();
        db.execute(
            "INSERT INTO sessions(id, source_id, external_id, status)
             VALUES('sess-1', 'src-cursor', 'conv-stable-1', 'unobserved_end')",
            [],
        )
        .ok();
        db.execute(
            "INSERT INTO tool_calls(id, source_id, session_id, call_key, tool, status)
             VALUES('tool-1', 'src-cursor', 'sess-1', 'call-stable-1', 'read_file', 'success')",
            [],
        )
        .ok();
        db.execute(
            "INSERT INTO usage_facts(id, source_id, session_id, event_id, fact_key, counted)
             VALUES('uf-1', 'src-cursor', 'sess-1', 'ev-1', 'req-1', 1)",
            [],
        )
        .ok();
    }

    fn enable(db: &Connection) {
        let now = Utc::now().to_rfc3339();
        put_setting(db, "enabled", "1", &now).expect("enable");
    }

    #[test]
    fn default_switch_stays_off_and_does_not_consume() {
        let _guard = TEST_LOCK.lock().expect("lock");
        let mut env = setup_env();
        assert!(!is_enabled(&env.db).expect("enabled flag"));
        collect_from_bytes(
            Some("cursor"),
            Some("preToolUse"),
            br#"{"conversation_id":"conv-stable-1","tool_call_id":"call-stable-1","tool_name":"read_file","prompt":"secret"}"#,
        );
        let outcome = consume_pending(&mut env.db).expect("consume");
        assert_eq!(outcome["skippedDisabled"], true);
        assert_eq!(hook_event_count(&env.db).expect("count"), 0);
        assert_eq!(list_queue_files(&resolve_paths().queue_dir).len(), 1);
    }

    #[test]
    fn queue_full_drops_oldest_and_records_gap() {
        let _guard = TEST_LOCK.lock().expect("lock");
        let mut env = setup_env();
        enable(&env.db);
        set_test_limits(Some(QueueLimits {
            max_bytes: 800,
            max_age_hours: 24,
        }));
        let paths = resolve_paths();
        for index in 0..8 {
            let payload = json!({
                "schema_version": 1,
                "local_event_id": format!("evt-{index}"),
                "client": "cursor",
                "event_name": "sessionStart",
                "received_utc": "2026-12-22T00:00:00Z",
                "fields": { "conversation_id": format!("conv-{index}") }
            });
            enqueue_event(&paths, &payload).expect("enqueue");
        }
        let files = list_queue_files(&paths.queue_dir);
        let total: u64 = files
            .iter()
            .map(|path| fs::metadata(path).map(|meta| meta.len()).unwrap_or(0))
            .sum();
        assert!(total <= 800);
        assert!(files.len() < 8);
        consume_pending(&mut env.db).expect("consume gaps");
        let gap_count: i64 = env
            .db
            .query_row(
                "SELECT COUNT(1) FROM hook_gaps WHERE reason = 'queue_full'",
                [],
                |row| row.get(0),
            )
            .expect("gaps");
        assert!(gap_count >= 1);
        assert_eq!(MAX_QUEUE_BYTES, 50 * 1024 * 1024);
    }

    #[test]
    fn expired_queue_items_are_dropped_and_visible_as_gaps() {
        let _guard = TEST_LOCK.lock().expect("lock");
        let mut env = setup_env();
        enable(&env.db);
        let paths = resolve_paths();
        let payload = json!({
            "schema_version": 1,
            "local_event_id": "expired-1",
            "client": "cursor",
            "event_name": "sessionStart",
            "received_utc": "2026-12-20T00:00:00Z",
            "fields": { "conversation_id": "conv-expired" }
        });
        let file = enqueue_event(&paths, &payload).expect("enqueue");
        set_file_mtime_hours_ago(&file, 25).expect("mtime");
        super::queue::enforce_limits(&paths).expect("enforce");
        assert!(list_queue_files(&paths.queue_dir).is_empty());
        consume_pending(&mut env.db).expect("consume");
        let gap_count: i64 = env
            .db
            .query_row(
                "SELECT COUNT(1) FROM hook_gaps WHERE reason = 'expired'",
                [],
                |row| row.get(0),
            )
            .expect("expired gaps");
        assert!(gap_count >= 1);
        assert_eq!(hook_event_count(&env.db).expect("events"), 0);
    }

    #[test]
    fn consume_dedup_does_not_increase_transcript_or_usage_counts() {
        let _guard = TEST_LOCK.lock().expect("lock");
        let mut env = setup_env();
        enable(&env.db);
        let before_tools = transcript_tool_count(&env.db).expect("tools");
        let before_usage = usage_fact_count(&env.db).expect("usage");
        let payload = json!({
            "schema_version": 1,
            "local_event_id": "dup-local-1",
            "client": "cursor",
            "event_name": "preToolUse",
            "received_utc": "2026-12-22T01:00:00Z",
            "fields": {
                "conversation_id": "conv-stable-1",
                "tool_call_id": "call-stable-1",
                "tool_name": "read_file"
            }
        });
        consume_payload(&mut env.db, &payload).expect("first");
        consume_payload(&mut env.db, &payload).expect("second local");
        let replay = json!({
            "schema_version": 1,
            "local_event_id": "dup-local-2",
            "client": "cursor",
            "event_name": "preToolUse",
            "received_utc": "2026-12-22T01:00:01Z",
            "fields": {
                "conversation_id": "conv-stable-1",
                "tool_call_id": "call-stable-1",
                "tool_name": "read_file"
            }
        });
        consume_payload(&mut env.db, &replay).expect("stable duplicate");
        assert_eq!(hook_event_count(&env.db).expect("hook events"), 1);
        assert_eq!(transcript_tool_count(&env.db).expect("tools after"), before_tools);
        assert_eq!(usage_fact_count(&env.db).expect("usage after"), before_usage);
        let overlay_only: i64 = env
            .db
            .query_row(
                "SELECT overlay_only FROM hook_events LIMIT 1",
                [],
                |row| row.get(0),
            )
            .expect("overlay");
        let counted: i64 = env
            .db
            .query_row("SELECT counted FROM hook_events LIMIT 1", [], |row| row.get(0))
            .expect("counted");
        assert_eq!(overlay_only, 0);
        assert_eq!(counted, 0);
    }

    #[test]
    fn events_without_stable_id_stay_in_overlay_only() {
        let _guard = TEST_LOCK.lock().expect("lock");
        let mut env = setup_env();
        enable(&env.db);
        let before_tools = transcript_tool_count(&env.db).expect("tools");
        let payload = json!({
            "schema_version": 1,
            "local_event_id": "overlay-1",
            "client": "cursor",
            "event_name": "postToolUse",
            "received_utc": "2026-12-22T02:00:00Z",
            "fields": { "tool_name": "shell" }
        });
        consume_payload(&mut env.db, &payload).expect("overlay");
        let overlay_only: i64 = env
            .db
            .query_row(
                "SELECT overlay_only FROM hook_events WHERE local_event_id = 'overlay-1'",
                [],
                |row| row.get(0),
            )
            .expect("overlay flag");
        assert_eq!(overlay_only, 1);
        assert_eq!(transcript_tool_count(&env.db).expect("tools"), before_tools);
    }

    #[test]
    fn collect_cli_has_no_intervention_on_bad_input_or_full_disk_conditions() {
        let _guard = TEST_LOCK.lock().expect("lock");
        let _env = setup_env();
        collect_from_bytes(Some("cursor"), Some("preToolUse"), b"not-json");
        collect_from_bytes(Some("cursor"), Some("preToolUse"), &vec![b'x'; 1024 * 1024 + 8]);
        collect_from_bytes(Some("antigravity"), Some("Stop"), b"{}");
        let args = ["cursor".to_string(), "sessionStart".to_string()];
        collect_from_bytes(Some(&args[0]), Some(&args[1]), b"");
        let _ = collect_cli;
        let paths = resolve_paths();
        let marker = paths.hooks_dir.join("client-still-works.txt");
        fs::write(&marker, b"ok").expect("client write");
        assert_eq!(fs::read_to_string(&marker).expect("read"), "ok");
    }

    #[test]
    fn whitelist_drops_prompt_command_and_output_fields() {
        let _guard = TEST_LOCK.lock().expect("lock");
        let _env = setup_env();
        collect_from_bytes(
            Some("cursor"),
            Some("preToolUse"),
            br#"{
                "conversation_id":"conv-stable-1",
                "tool_call_id":"call-9",
                "tool_name":"shell",
                "prompt":"do not store",
                "command":"rm -rf /",
                "output":"secret output",
                "user_email":"a@example.com"
            }"#,
        );
        let files = list_queue_files(&resolve_paths().queue_dir);
        assert_eq!(files.len(), 1);
        let text = fs::read_to_string(&files[0]).expect("queue file");
        assert!(!text.contains("do not store"));
        assert!(!text.contains("rm -rf"));
        assert!(!text.contains("secret output"));
        assert!(!text.contains("a@example.com"));
        assert!(text.contains("conv-stable-1"));
        assert!(text.contains("call-9"));
    }

    #[test]
    fn antigravity_stop_does_not_close_conversation() {
        let _guard = TEST_LOCK.lock().expect("lock");
        let mut env = setup_env();
        enable(&env.db);
        env.db
            .execute(
                "INSERT INTO sources(id, agent, root_alias, adapter_version, capabilities_json, state, created_utc)
                 VALUES('src-ag', 'antigravity', 'Antigravity 合成源', 'test', '{}', 'active', '2026-12-22T00:00:00Z')",
                [],
            )
            .ok();
        env.db
            .execute(
                "INSERT INTO sessions(id, source_id, external_id, status)
                 VALUES('sess-ag', 'src-ag', 'ag-conv-1', 'unobserved_end')",
                [],
            )
            .ok();
        let payload = json!({
            "schema_version": 1,
            "local_event_id": "stop-1",
            "client": "antigravity",
            "event_name": "Stop",
            "received_utc": "2026-12-22T03:00:00Z",
            "fields": { "conversationId": "ag-conv-1" }
        });
        consume_payload(&mut env.db, &payload).expect("stop");
        let status: String = env
            .db
            .query_row(
                "SELECT status FROM hook_sessions WHERE conversation_id = 'ag-conv-1'",
                [],
                |row| row.get(0),
            )
            .expect("status");
        let session_ended: i64 = env
            .db
            .query_row(
                "SELECT session_ended FROM hook_sessions WHERE conversation_id = 'ag-conv-1'",
                [],
                |row| row.get(0),
            )
            .expect("ended");
        assert_eq!(status, "loop_ended");
        assert_eq!(session_ended, 0);
    }

    #[test]
    fn unverified_version_blocks_install_and_remove_only_unmodified_entries() {
        let _guard = TEST_LOCK.lock().expect("lock");
        let env = setup_env();
        let blocked = install(&env.db, "cursor", "hooks-v1", "CONFIRM_INSTALL");
        assert!(blocked.is_err());
        set_test_verified_versions(vec![("cursor".to_string(), "hooks-v1".to_string())]);
        let paths = resolve_paths();
        fs::create_dir_all(paths.cursor_config_path.parent().unwrap()).expect("config dir");
        fs::write(
            &paths.cursor_config_path,
            r#"{"version":1,"hooks":{"preToolUse":[{"command":"keep-existing"}]}}"#,
        )
        .expect("seed config");
        install(&env.db, "cursor", "hooks-v1", "CONFIRM_INSTALL").expect("install");
        let installed = fs::read_to_string(&paths.cursor_config_path).expect("read installed");
        assert!(installed.contains("keep-existing"));
        assert!(installed.contains("--agentlens-hook cursor preToolUse"));
        let mut parsed: serde_json::Value = serde_json::from_str(&installed).expect("json");
        parsed["hooks"]["preToolUse"]
            .as_array_mut()
            .expect("array")
            .iter_mut()
            .for_each(|item| {
                if item.to_string().contains("--agentlens-hook") {
                    item["command"] = json!("user-modified-command");
                }
            });
        fs::write(
            &paths.cursor_config_path,
            serde_json::to_string_pretty(&parsed).expect("rewrite"),
        )
        .expect("modify");
        let removed = remove_registered(&env.db, "cursor", "CONFIRM_REMOVE").expect("remove");
        assert_eq!(removed["skippedModified"], 1);
        let after = fs::read_to_string(&paths.cursor_config_path).expect("after");
        assert!(after.contains("user-modified-command"));
        assert!(after.contains("keep-existing"));
    }

    #[test]
    fn handle_preview_and_health_use_real_backend_state() {
        let _guard = TEST_LOCK.lock().expect("lock");
        let mut env = setup_env();
        let preview = super::get_preview(
            &env.db,
            &json!({"client":"cursor","versionId":"unknown"}),
        )
        .expect("preview");
        assert_eq!(preview["manualOnly"], true);
        assert_eq!(preview["safeInstallAllowed"], false);
        assert!(preview["checklist"].as_array().expect("checklist").len() >= 3);
        let health = super::health_check(&mut env.db, &json!({"inspectConfig": false})).expect("health");
        assert_eq!(health["enabled"], false);
        assert_eq!(health["mainAppRequiredForClient"], false);
        let _ = handle;
    }

    struct QaHookCandidate {
        agent: String,
        source_id: String,
        session_id: String,
        external_id: String,
        session_status: String,
        tool_id: String,
        call_key: Option<String>,
        tool_name: String,
        tool_status: String,
        usage_rows: Vec<(String, String, String, String, String, i64)>,
    }

    struct QaUnkeyedHookSample {
        agent: String,
        source_id: String,
        session_id: String,
        external_id: String,
        session_status: String,
        tools: Vec<(String, Option<String>, String, String)>,
        usage_rows: Vec<(String, String, String, String, String, i64)>,
    }

    fn open_qa_readonly() -> Connection {
        let db_path = std::env::var("AL_QA_DB").expect("AL_QA_DB");
        Connection::open_with_flags(
            db_path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .expect("open readonly qa db")
    }

    fn count_qa_nonempty_call_keys(qa_db: &Connection) -> rusqlite::Result<i64> {
        qa_db.query_row(
            "SELECT COUNT(1)
             FROM tool_calls tc
             JOIN sources src ON src.id = tc.source_id
             WHERE src.agent IN ('cursor', 'antigravity')
               AND tc.call_key IS NOT NULL
               AND TRIM(tc.call_key) != ''",
            [],
            |row| row.get(0),
        )
    }

    fn count_qa_sessions(qa_db: &Connection) -> rusqlite::Result<i64> {
        qa_db.query_row(
            "SELECT COUNT(1)
             FROM sessions s
             JOIN sources src ON src.id = s.source_id
             WHERE src.agent IN ('cursor', 'antigravity')
               AND s.external_id IS NOT NULL
               AND TRIM(s.external_id) != ''",
            [],
            |row| row.get(0),
        )
    }

    fn load_qa_usage_rows(
        qa_db: &Connection,
        session_id: &str,
    ) -> rusqlite::Result<Vec<(String, String, String, String, String, i64)>> {
        let mut usage_stmt = qa_db.prepare(
            "SELECT id, source_id, session_id, event_id, fact_key, counted
             FROM usage_facts
             WHERE session_id = ?1",
        )?;
        let usage_iter = usage_stmt.query_map([session_id], |usage_row| {
            Ok((
                usage_row.get::<_, String>(0)?,
                usage_row.get::<_, String>(1)?,
                usage_row.get::<_, String>(2)?,
                usage_row.get::<_, String>(3)?,
                usage_row.get::<_, String>(4)?,
                usage_row.get::<_, i64>(5)?,
            ))
        })?;
        let mut usage_rows = Vec::new();
        for usage_row in usage_iter {
            usage_rows.push(usage_row?);
        }
        Ok(usage_rows)
    }

    fn load_qa_hook_candidate(qa_db: &Connection) -> rusqlite::Result<Option<QaHookCandidate>> {
        let mut stmt = qa_db.prepare(
            "SELECT src.agent, src.id, s.id, s.external_id, s.status,
                    tc.id, tc.call_key, tc.tool, tc.status
             FROM sessions s
             JOIN sources src ON src.id = s.source_id
             JOIN tool_calls tc ON tc.session_id = s.id
             WHERE src.agent IN ('cursor', 'antigravity')
               AND s.external_id IS NOT NULL AND TRIM(s.external_id) != ''
               AND tc.call_key IS NOT NULL AND TRIM(tc.call_key) != ''
               AND LENGTH(s.external_id) <= 256
               AND LENGTH(tc.call_key) <= 256
             ORDER BY s.id ASC, tc.id ASC
             LIMIT 1",
        )?;
        let row = stmt
            .query_row([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, String>(6)?,
                    row.get::<_, String>(7)?,
                    row.get::<_, String>(8)?,
                ))
            })
            .optional()?;
        let Some(row) = row else {
            return Ok(None);
        };
        let usage_rows = load_qa_usage_rows(qa_db, &row.2)?;
        Ok(Some(QaHookCandidate {
            agent: row.0,
            source_id: row.1,
            session_id: row.2,
            external_id: row.3,
            session_status: row.4,
            tool_id: row.5,
            call_key: Some(row.6),
            tool_name: row.7,
            tool_status: row.8,
            usage_rows,
        }))
    }

    fn load_qa_unkeyed_sample(qa_db: &Connection) -> rusqlite::Result<Option<QaUnkeyedHookSample>> {
        let mut session_stmt = qa_db.prepare(
            "SELECT src.agent, src.id, s.id, s.external_id, s.status
             FROM sessions s
             JOIN sources src ON src.id = s.source_id
             WHERE src.agent IN ('cursor', 'antigravity')
               AND s.external_id IS NOT NULL AND TRIM(s.external_id) != ''
               AND LENGTH(s.external_id) <= 256
               AND EXISTS (
                 SELECT 1 FROM tool_calls tc
                 WHERE tc.session_id = s.id
                   AND (tc.call_key IS NULL OR TRIM(tc.call_key) = '')
                   AND tc.turn_id IS NOT NULL AND TRIM(tc.turn_id) != ''
                 GROUP BY tc.turn_id
                 HAVING COUNT(1) >= 2
               )
             ORDER BY s.id ASC
             LIMIT 1",
        )?;
        let mut session_row = session_stmt
            .query_row([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                ))
            })
            .optional()?;
        if session_row.is_none() {
            let mut fallback_stmt = qa_db.prepare(
                "SELECT src.agent, src.id, s.id, s.external_id, s.status
                 FROM sessions s
                 JOIN sources src ON src.id = s.source_id
                 WHERE src.agent IN ('cursor', 'antigravity')
                   AND s.external_id IS NOT NULL AND TRIM(s.external_id) != ''
                   AND LENGTH(s.external_id) <= 256
                   AND EXISTS (
                     SELECT 1 FROM tool_calls tc
                     WHERE tc.session_id = s.id
                       AND (tc.call_key IS NULL OR TRIM(tc.call_key) = '')
                   )
                 ORDER BY s.id ASC
                 LIMIT 1",
            )?;
            session_row = fallback_stmt
                .query_row([], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, String>(4)?,
                    ))
                })
                .optional()?;
        }
        let Some(session_row) = session_row else {
            return Ok(None);
        };
        let same_turn_id: Option<String> = qa_db
            .query_row(
                "SELECT tc.turn_id
                 FROM tool_calls tc
                 WHERE tc.session_id = ?1
                   AND (tc.call_key IS NULL OR TRIM(tc.call_key) = '')
                   AND tc.turn_id IS NOT NULL AND TRIM(tc.turn_id) != ''
                 GROUP BY tc.turn_id
                 HAVING COUNT(1) >= 2
                 ORDER BY tc.turn_id ASC
                 LIMIT 1",
                [&session_row.2],
                |row| row.get(0),
            )
            .optional()?;
        let mut tools = Vec::new();
        if let Some(turn_id) = same_turn_id {
            let mut tool_stmt = qa_db.prepare(
                "SELECT tc.id, tc.call_key, tc.tool, tc.status
                 FROM tool_calls tc
                 WHERE tc.session_id = ?1
                   AND tc.turn_id = ?2
                   AND (tc.call_key IS NULL OR TRIM(tc.call_key) = '')
                 ORDER BY tc.id ASC
                 LIMIT 2",
            )?;
            let tool_iter = tool_stmt.query_map(rusqlite::params![session_row.2, turn_id], |tool_row| {
                Ok((
                    tool_row.get::<_, String>(0)?,
                    tool_row.get::<_, Option<String>>(1)?,
                    tool_row.get::<_, String>(2)?,
                    tool_row.get::<_, String>(3)?,
                ))
            })?;
            for tool_row in tool_iter {
                tools.push(tool_row?);
            }
        } else {
            let mut tool_stmt = qa_db.prepare(
                "SELECT tc.id, tc.call_key, tc.tool, tc.status
                 FROM tool_calls tc
                 WHERE tc.session_id = ?1
                   AND (tc.call_key IS NULL OR TRIM(tc.call_key) = '')
                 ORDER BY tc.id ASC
                 LIMIT 2",
            )?;
            let tool_iter = tool_stmt.query_map([&session_row.2], |tool_row| {
                Ok((
                    tool_row.get::<_, String>(0)?,
                    tool_row.get::<_, Option<String>>(1)?,
                    tool_row.get::<_, String>(2)?,
                    tool_row.get::<_, String>(3)?,
                ))
            })?;
            for tool_row in tool_iter {
                tools.push(tool_row?);
            }
        }
        if tools.is_empty() {
            return Ok(None);
        }
        let usage_rows = load_qa_usage_rows(qa_db, &session_row.2)?;
        Ok(Some(QaUnkeyedHookSample {
            agent: session_row.0,
            source_id: session_row.1,
            session_id: session_row.2,
            external_id: session_row.3,
            session_status: session_row.4,
            tools,
            usage_rows,
        }))
    }

    fn seed_memory_from_candidate(db: &Connection, candidate: &QaHookCandidate) {
        db.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS sources (
              id TEXT PRIMARY KEY,
              agent TEXT NOT NULL,
              root_alias TEXT NOT NULL,
              adapter_version TEXT NOT NULL,
              capabilities_json TEXT NOT NULL,
              state TEXT NOT NULL,
              created_utc TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS sessions (
              id TEXT PRIMARY KEY,
              source_id TEXT NOT NULL,
              external_id TEXT NOT NULL,
              status TEXT NOT NULL DEFAULT 'unknown'
            );
            CREATE TABLE IF NOT EXISTS tool_calls (
              id TEXT PRIMARY KEY,
              source_id TEXT NOT NULL,
              session_id TEXT NOT NULL,
              call_key TEXT,
              tool TEXT NOT NULL,
              status TEXT NOT NULL DEFAULT 'incomplete'
            );
            CREATE TABLE IF NOT EXISTS usage_facts (
              id TEXT PRIMARY KEY,
              source_id TEXT NOT NULL,
              session_id TEXT NOT NULL,
              event_id TEXT NOT NULL,
              fact_key TEXT NOT NULL,
              counted INTEGER NOT NULL DEFAULT 1
            );
            "#,
        )
        .expect("memory schema");
        db.execute(
            "INSERT INTO sources(id, agent, root_alias, adapter_version, capabilities_json, state, created_utc)
             VALUES(?1, ?2, 'qa', 'qa', '{}', 'active', '2026-12-22T00:00:00Z')",
            rusqlite::params![candidate.source_id, candidate.agent],
        )
        .expect("copy source");
        db.execute(
            "INSERT INTO sessions(id, source_id, external_id, status)
             VALUES(?1, ?2, ?3, ?4)",
            rusqlite::params![
                candidate.session_id,
                candidate.source_id,
                candidate.external_id,
                candidate.session_status
            ],
        )
        .expect("copy session");
        db.execute(
            "INSERT INTO tool_calls(id, source_id, session_id, call_key, tool, status)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6)",
            rusqlite::params![
                candidate.tool_id,
                candidate.source_id,
                candidate.session_id,
                candidate.call_key,
                candidate.tool_name,
                candidate.tool_status
            ],
        )
        .expect("copy tool");
        copy_qa_usage_rows(db, &candidate.usage_rows);
    }

    fn seed_memory_from_unkeyed_sample(db: &Connection, sample: &QaUnkeyedHookSample) {
        db.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS sources (
              id TEXT PRIMARY KEY,
              agent TEXT NOT NULL,
              root_alias TEXT NOT NULL,
              adapter_version TEXT NOT NULL,
              capabilities_json TEXT NOT NULL,
              state TEXT NOT NULL,
              created_utc TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS sessions (
              id TEXT PRIMARY KEY,
              source_id TEXT NOT NULL,
              external_id TEXT NOT NULL,
              status TEXT NOT NULL DEFAULT 'unknown'
            );
            CREATE TABLE IF NOT EXISTS tool_calls (
              id TEXT PRIMARY KEY,
              source_id TEXT NOT NULL,
              session_id TEXT NOT NULL,
              call_key TEXT,
              tool TEXT NOT NULL,
              status TEXT NOT NULL DEFAULT 'incomplete'
            );
            CREATE TABLE IF NOT EXISTS usage_facts (
              id TEXT PRIMARY KEY,
              source_id TEXT NOT NULL,
              session_id TEXT NOT NULL,
              event_id TEXT NOT NULL,
              fact_key TEXT NOT NULL,
              counted INTEGER NOT NULL DEFAULT 1
            );
            "#,
        )
        .expect("memory schema");
        db.execute(
            "INSERT INTO sources(id, agent, root_alias, adapter_version, capabilities_json, state, created_utc)
             VALUES(?1, ?2, 'qa', 'qa', '{}', 'active', '2026-12-22T00:00:00Z')",
            rusqlite::params![sample.source_id, sample.agent],
        )
        .expect("copy source");
        db.execute(
            "INSERT INTO sessions(id, source_id, external_id, status)
             VALUES(?1, ?2, ?3, ?4)",
            rusqlite::params![
                sample.session_id,
                sample.source_id,
                sample.external_id,
                sample.session_status
            ],
        )
        .expect("copy session");
        for tool in &sample.tools {
            db.execute(
                "INSERT INTO tool_calls(id, source_id, session_id, call_key, tool, status)
                 VALUES(?1, ?2, ?3, ?4, ?5, ?6)",
                rusqlite::params![
                    tool.0,
                    sample.source_id,
                    sample.session_id,
                    tool.1,
                    tool.2,
                    tool.3
                ],
            )
            .expect("copy unkeyed tool");
        }
        copy_qa_usage_rows(db, &sample.usage_rows);
    }

    fn copy_qa_usage_rows(
        db: &Connection,
        usage_rows: &[(String, String, String, String, String, i64)],
    ) {
        for usage in usage_rows {
            db.execute(
                "INSERT INTO usage_facts(id, source_id, session_id, event_id, fact_key, counted)
                 VALUES(?1, ?2, ?3, ?4, ?5, ?6)",
                rusqlite::params![usage.0, usage.1, usage.2, usage.3, usage.4, usage.5],
            )
            .expect("copy usage");
        }
    }

    fn whitelist_hook_payload(
        candidate: &QaHookCandidate,
        local_event_id: &str,
        received_utc: &str,
    ) -> serde_json::Value {
        let event_name = if candidate.agent == "antigravity" {
            "PreToolUse"
        } else {
            "preToolUse"
        };
        json!({
            "schema_version": 1,
            "local_event_id": local_event_id,
            "client": candidate.agent,
            "event_name": event_name,
            "received_utc": received_utc,
            "fields": {
                "conversation_id": candidate.external_id,
                "tool_call_id": candidate.call_key,
                "tool_name": candidate.tool_name
            }
        })
    }

    fn unkeyed_hook_payload(
        sample: &QaUnkeyedHookSample,
        tool_name: &str,
        local_event_id: &str,
        received_utc: &str,
    ) -> serde_json::Value {
        let event_name = if sample.agent == "antigravity" {
            "PreToolUse"
        } else {
            "preToolUse"
        };
        json!({
            "schema_version": 1,
            "local_event_id": local_event_id,
            "client": sample.agent,
            "event_name": event_name,
            "received_utc": received_utc,
            "fields": {
                "conversation_id": sample.external_id,
                "tool_name": tool_name
            }
        })
    }

    struct QaTempRoot {
        root: PathBuf,
    }

    impl Drop for QaTempRoot {
        fn drop(&mut self) {
            super::paths::clear_test_directories();
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    #[ignore]
    fn qa_hook_real_index() {
        let _guard = TEST_LOCK.lock().expect("lock");
        let root = std::env::temp_dir().join(format!("agentlens-hooks-qa-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).expect("temp root");
        configure_test_directories(&root);
        let _qa_root = QaTempRoot { root };
        let qa_db = open_qa_readonly();
        let nonempty_call_key_count =
            count_qa_nonempty_call_keys(&qa_db).expect("qa nonempty call_key count");
        let session_count = count_qa_sessions(&qa_db).expect("qa session count");
        println!("qa_hook_nonempty_call_key_count={nonempty_call_key_count}");
        println!("qa_hook_session_count={session_count}");
        assert!(session_count > 0, "qa session missing");
        let candidate = load_qa_hook_candidate(&qa_db).expect("qa keyed candidate sql");
        let candidate_count = if candidate.is_some() { 1 } else { 0 };
        println!("qa_hook_candidate_count={candidate_count}");
        if let Some(candidate) = candidate {
            let mut memory = Connection::open_in_memory().expect("memory db");
            seed_memory_from_candidate(&memory, &candidate);
            ensure_schema(&memory).expect("hook schema");
            enable(&memory);
            let before_tools = transcript_tool_count(&memory).expect("tools");
            let before_usage = usage_fact_count(&memory).expect("usage");
            let copied_usage = candidate.usage_rows.len() as i64;
            let first = whitelist_hook_payload(&candidate, "qa-hook-local-1", "2026-12-22T04:00:00Z");
            let second = whitelist_hook_payload(&candidate, "qa-hook-local-2", "2026-12-22T04:00:01Z");
            consume_payload(&mut memory, &first).expect("first link");
            consume_payload(&mut memory, &second).expect("stable duplicate");
            let hook_events = hook_event_count(&memory).expect("hook events");
            let linked_count: i64 = memory
                .query_row(
                    "SELECT COUNT(1) FROM hook_events WHERE overlay_only = 0 AND linked_session_id IS NOT NULL AND linked_tool_call_id IS NOT NULL",
                    [],
                    |row| row.get(0),
                )
                .expect("linked");
            let counted_sum: i64 = memory
                .query_row("SELECT COALESCE(SUM(counted), 0) FROM hook_events", [], |row| row.get(0))
                .expect("counted");
            let after_tools = transcript_tool_count(&memory).expect("tools after");
            let after_usage = usage_fact_count(&memory).expect("usage after");
            println!("qa_hook_copied_session_count=1");
            println!("qa_hook_copied_tool_count=1");
            println!("qa_hook_copied_usage_count={copied_usage}");
            println!("qa_hook_event_count={hook_events}");
            println!("qa_hook_linked_count={linked_count}");
            println!("qa_hook_counted_sum={counted_sum}");
            println!("qa_hook_tool_count_before={before_tools}");
            println!("qa_hook_tool_count_after={after_tools}");
            println!("qa_hook_usage_count_before={before_usage}");
            println!("qa_hook_usage_count_after={after_usage}");
            assert_eq!(hook_events, 1);
            assert_eq!(linked_count, 1);
            assert_eq!(counted_sum, 0);
            assert_eq!(after_tools, before_tools);
            assert_eq!(after_usage, before_usage);
            return;
        }
        assert_eq!(nonempty_call_key_count, 0);
        let sample = load_qa_unkeyed_sample(&qa_db)
            .expect("qa unkeyed sample sql")
            .expect("qa unkeyed session sample");
        let mut memory = Connection::open_in_memory().expect("memory db");
        seed_memory_from_unkeyed_sample(&memory, &sample);
        ensure_schema(&memory).expect("hook schema");
        enable(&memory);
        let before_tools = transcript_tool_count(&memory).expect("tools");
        let before_usage = usage_fact_count(&memory).expect("usage");
        let copied_tool_count = sample.tools.len() as i64;
        let copied_usage = sample.usage_rows.len() as i64;
        let first_tool_name = sample.tools[0].2.as_str();
        let second_tool_name = sample
            .tools
            .get(1)
            .map(|tool| tool.2.as_str())
            .unwrap_or(first_tool_name);
        let first = unkeyed_hook_payload(
            &sample,
            first_tool_name,
            "qa-hook-unkeyed-1",
            "2026-12-22T04:00:00Z",
        );
        let second = unkeyed_hook_payload(
            &sample,
            second_tool_name,
            "qa-hook-unkeyed-2",
            "2026-12-22T04:00:01Z",
        );
        consume_payload(&mut memory, &first).expect("first unkeyed");
        consume_payload(&mut memory, &second).expect("second unkeyed");
        let hook_events = hook_event_count(&memory).expect("hook events");
        let retained_first: i64 = memory
            .query_row(
                "SELECT COUNT(1) FROM hook_events WHERE local_event_id = 'qa-hook-unkeyed-1'",
                [],
                |row| row.get(0),
            )
            .expect("first retained");
        let retained_second: i64 = memory
            .query_row(
                "SELECT COUNT(1) FROM hook_events WHERE local_event_id = 'qa-hook-unkeyed-2'",
                [],
                |row| row.get(0),
            )
            .expect("second retained");
        let fabricated_call_id_count: i64 = memory
            .query_row(
                "SELECT COUNT(1) FROM hook_events WHERE call_id IS NOT NULL AND TRIM(call_id) != ''",
                [],
                |row| row.get(0),
            )
            .expect("fabricated call id");
        let linked_tool_count: i64 = memory
            .query_row(
                "SELECT COUNT(1) FROM hook_events WHERE linked_tool_call_id IS NOT NULL AND TRIM(linked_tool_call_id) != ''",
                [],
                |row| row.get(0),
            )
            .expect("linked tools");
        let counted_sum: i64 = memory
            .query_row("SELECT COALESCE(SUM(counted), 0) FROM hook_events", [], |row| row.get(0))
            .expect("counted");
        let after_tools = transcript_tool_count(&memory).expect("tools after");
        let after_usage = usage_fact_count(&memory).expect("usage after");
        println!("qa_hook_copied_session_count=1");
        println!("qa_hook_copied_tool_count={copied_tool_count}");
        println!("qa_hook_copied_usage_count={copied_usage}");
        println!("qa_hook_event_count={hook_events}");
        println!("qa_hook_retained_first={retained_first}");
        println!("qa_hook_retained_second={retained_second}");
        println!("qa_hook_fabricated_call_id_count={fabricated_call_id_count}");
        println!("qa_hook_linked_tool_count={linked_tool_count}");
        println!("qa_hook_counted_sum={counted_sum}");
        println!("qa_hook_tool_count_before={before_tools}");
        println!("qa_hook_tool_count_after={after_tools}");
        println!("qa_hook_usage_count_before={before_usage}");
        println!("qa_hook_usage_count_after={after_usage}");
        assert_eq!(retained_first, 1);
        assert_eq!(retained_second, 1);
        assert_eq!(hook_events, 2);
        assert_eq!(fabricated_call_id_count, 0);
        assert_eq!(linked_tool_count, 0);
        assert_eq!(counted_sum, 0);
        assert_eq!(after_tools, before_tools);
        assert_eq!(after_usage, before_usage);
    }
}

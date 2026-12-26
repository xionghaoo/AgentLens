use anyhow::{bail, Context, Result};
use chrono::{DateTime, Utc};
use rusqlite::{Connection, OptionalExtension};
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

const CONFIRM_VACUUM: &str = "CONFIRM_VACUUM";
const INDEX_DB_FILE_NAME: &str = "agentlens.db";
const LOCK_WAIT: Duration = Duration::from_millis(12_000);
const LOCK_RETRY: Duration = Duration::from_millis(200);
const SCAN_IDLE_WINDOW: Duration = Duration::from_secs(5);
const VACUUM_BUSY_TIMEOUT_MS: i64 = 8_000;
const DEFAULT_BUSY_TIMEOUT_MS: i64 = 5_000;
const MIN_FS_BLOCK_BYTES: u64 = 512;
const MAX_FS_BLOCK_BYTES: u64 = 1024 * 1024;
const FORBIDDEN_PATH_KEYS: [&str; 16] = [
    "realPath",
    "real_path",
    "rootPath",
    "root_path",
    "path",
    "dbPath",
    "db_path",
    "targetPath",
    "target_path",
    "outputPath",
    "output_path",
    "filePath",
    "file_path",
    "databasePath",
    "database_path",
    "indexPath",
];

static MAINTENANCE_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

#[derive(Clone, Debug)]
struct IndexStorageStats {
    index_bytes: u64,
    wal_bytes: u64,
    shm_bytes: u64,
    total_bytes: u64,
    page_size: i64,
    page_count: i64,
    freelist_count: i64,
    reclaimable_bytes: u64,
    journal_mode: String,
    available_disk_bytes: Option<u64>,
    scan_recently_active: bool,
}

#[derive(Clone, Debug)]
struct DataFingerprint {
    source_count: i64,
    session_count: i64,
    event_count: i64,
    file_count: i64,
}

pub fn handle(db: &Connection, cmd: &str, payload: &Value) -> Result<Value> {
    reject_frontend_paths(payload)?;
    match cmd {
        "query_index_storage" => query_index_storage(db),
        "vacuum_index" => vacuum_index(db, payload, LOCK_WAIT),
        other => bail!("UNKNOWN_COMMAND:{other}"),
    }
}

fn query_index_storage(db: &Connection) -> Result<Value> {
    let stats = collect_storage_stats(db)?;
    Ok(stats_to_json(&stats))
}

fn vacuum_index(db: &Connection, payload: &Value, lock_wait: Duration) -> Result<Value> {
    require_vacuum_confirmation(payload)?;
    let _guard = acquire_maintenance_lock()?;
    let db_path = resolve_index_db_path(db)?;
    wait_until_safe_to_vacuum(db, lock_wait)?;
    ensure_vacuum_disk_space(db, &db_path)?;
    let before_fingerprint = read_data_fingerprint(db)?;
    let before = collect_storage_stats(db)?;
    let started = Instant::now();
    run_sqlite_vacuum(db)?;
    let duration_ms = started.elapsed().as_millis() as u64;
    let after_fingerprint = read_data_fingerprint(db)?;
    assert_user_data_preserved(&before_fingerprint, &after_fingerprint)?;
    let after = collect_storage_stats(db)?;
    let reclaimed_bytes = before.total_bytes.saturating_sub(after.total_bytes);
    Ok(json!({
        "durationMs": duration_ms,
        "reclaimedBytes": reclaimed_bytes,
        "userDataPreserved": true,
        "sourceCount": after_fingerprint.source_count,
        "sessionCount": after_fingerprint.session_count,
        "eventCount": after_fingerprint.event_count,
        "fileCount": after_fingerprint.file_count,
        "before": stats_to_json(&before),
        "after": stats_to_json(&after)
    }))
}

fn require_vacuum_confirmation(payload: &Value) -> Result<()> {
    let confirmation = payload
        .get("confirmationToken")
        .or_else(|| payload.get("confirmation_token"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let confirmed = payload
        .get("confirmed")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if confirmation != CONFIRM_VACUUM || !confirmed {
        bail!("VACUUM_CONFIRMATION_REQUIRED:压缩本地索引前需要明确确认");
    }
    Ok(())
}

fn acquire_maintenance_lock() -> Result<std::sync::MutexGuard<'static, ()>> {
    match maintenance_lock().try_lock() {
        Ok(guard) => Ok(guard),
        Err(std::sync::TryLockError::WouldBlock) => {
            bail!("INDEX_MAINTENANCE_BUSY:已有压缩任务正在执行，请稍后再试")
        }
        Err(std::sync::TryLockError::Poisoned(err)) => Ok(err.into_inner()),
    }
}

fn maintenance_lock() -> &'static Mutex<()> {
    MAINTENANCE_LOCK.get_or_init(|| Mutex::new(()))
}

fn wait_until_safe_to_vacuum(db: &Connection, lock_wait: Duration) -> Result<()> {
    set_busy_timeout(db, LOCK_RETRY.as_millis() as i64)?;
    let wait_result = wait_until_safe_to_vacuum_inner(db, lock_wait);
    let restore_result = set_busy_timeout(db, DEFAULT_BUSY_TIMEOUT_MS);
    wait_result?;
    restore_result
}

fn wait_until_safe_to_vacuum_inner(db: &Connection, lock_wait: Duration) -> Result<()> {
    let deadline = Instant::now() + lock_wait;
    loop {
        if is_scan_recently_active(db)? {
            if Instant::now() >= deadline {
                bail!("INDEX_SCAN_IN_PROGRESS:正在扫描或写入索引，已安全取消压缩，请等待扫描完成后再试");
            }
            thread::sleep(LOCK_RETRY);
            continue;
        }
        match try_exclusive_lock(db) {
            Ok(()) => return Ok(()),
            Err(err) if is_busy_or_locked(&err) => {
                if Instant::now() >= deadline {
                    bail!("INDEX_BUSY:数据库正在写入或扫描，已安全取消压缩，请稍后重试");
                }
                thread::sleep(LOCK_RETRY);
            }
            Err(err) => return Err(err),
        }
    }
}

fn try_exclusive_lock(db: &Connection) -> Result<()> {
    db.execute_batch("BEGIN EXCLUSIVE;")?;
    db.execute_batch("ROLLBACK;")?;
    Ok(())
}

fn ensure_vacuum_disk_space(db: &Connection, db_path: &Path) -> Result<()> {
    let stats = collect_storage_stats(db)?;
    let Some(available) = available_disk_bytes(db_path) else {
        return Ok(());
    };
    let required = stats.index_bytes.max(stats.page_size.max(0) as u64);
    if available < required {
        bail!(
            "DISK_FULL:可用磁盘空间不足，压缩大约需要至少 {} 字节空闲空间，当前可用 {} 字节",
            required,
            available
        );
    }
    Ok(())
}

fn run_sqlite_vacuum(db: &Connection) -> Result<()> {
    set_busy_timeout(db, VACUUM_BUSY_TIMEOUT_MS)?;
    let vacuum_result = (|| -> Result<()> {
        checkpoint_wal(db, "TRUNCATE")?;
        if let Err(err) = db.execute_batch("VACUUM;") {
            let anyhow_err = anyhow::Error::from(err);
            if is_busy_or_locked(&anyhow_err) {
                bail!("INDEX_BUSY:数据库正在写入或扫描，已安全取消压缩，请稍后重试");
            }
            bail!("SQLite VACUUM 压缩失败: {anyhow_err}");
        }
        checkpoint_wal(db, "TRUNCATE")?;
        Ok(())
    })();
    let restore_result = set_busy_timeout(db, DEFAULT_BUSY_TIMEOUT_MS);
    vacuum_result?;
    restore_result?;
    Ok(())
}

fn checkpoint_wal(db: &Connection, mode: &str) -> Result<()> {
    let sql = format!("PRAGMA wal_checkpoint({mode});");
    let mut stmt = db.prepare(&sql)?;
    let mut rows = stmt.query([])?;
    if let Some(row) = rows.next()? {
        let busy: i64 = row.get(0)?;
        if busy != 0 {
            bail!("INDEX_BUSY:WAL 检查点被占用，已安全取消压缩，请稍后重试");
        }
    }
    Ok(())
}

fn set_busy_timeout(db: &Connection, timeout_ms: i64) -> Result<()> {
    db.execute_batch(&format!("PRAGMA busy_timeout = {timeout_ms};"))?;
    Ok(())
}

fn collect_storage_stats(db: &Connection) -> Result<IndexStorageStats> {
    let db_path = resolve_index_db_path(db)?;
    let wal_path = sqlite_sidecar_path(&db_path, "-wal");
    let shm_path = sqlite_sidecar_path(&db_path, "-shm");
    let index_bytes = file_size_or_zero(&db_path);
    let wal_bytes = file_size_or_zero(&wal_path);
    let shm_bytes = file_size_or_zero(&shm_path);
    let page_size = pragma_i64(db, "page_size")?;
    let page_count = pragma_i64(db, "page_count")?;
    let freelist_count = pragma_i64(db, "freelist_count")?;
    let journal_mode = pragma_string(db, "journal_mode")?;
    let reclaimable_bytes = reclaimable_bytes(page_size, freelist_count);
    Ok(IndexStorageStats {
        index_bytes,
        wal_bytes,
        shm_bytes,
        total_bytes: index_bytes
            .saturating_add(wal_bytes)
            .saturating_add(shm_bytes),
        page_size,
        page_count,
        freelist_count,
        reclaimable_bytes,
        journal_mode,
        available_disk_bytes: available_disk_bytes(&db_path),
        scan_recently_active: is_scan_recently_active(db)?,
    })
}

fn reclaimable_bytes(page_size: i64, freelist_count: i64) -> u64 {
    if page_size <= 0 || freelist_count <= 0 {
        return 0;
    }
    (page_size as u64).saturating_mul(freelist_count as u64)
}

fn stats_to_json(stats: &IndexStorageStats) -> Value {
    json!({
        "indexBytes": stats.index_bytes,
        "walBytes": stats.wal_bytes,
        "shmBytes": stats.shm_bytes,
        "totalBytes": stats.total_bytes,
        "pageSize": stats.page_size,
        "pageCount": stats.page_count,
        "freelistCount": stats.freelist_count,
        "reclaimableBytes": stats.reclaimable_bytes,
        "journalMode": stats.journal_mode,
        "availableDiskBytes": stats.available_disk_bytes,
        "scanRecentlyActive": stats.scan_recently_active
    })
}

fn resolve_index_db_path(db: &Connection) -> Result<PathBuf> {
    let mut stmt = db.prepare("PRAGMA database_list")?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let name: String = row.get(1)?;
        let file: String = row.get(2)?;
        if name != "main" {
            continue;
        }
        if file.is_empty() {
            bail!("无法解析本地索引数据库路径");
        }
        let path = PathBuf::from(file);
        assert_index_db_file_name(&path)?;
        return Ok(path);
    }
    bail!("无法解析本地索引数据库路径")
}

fn assert_index_db_file_name(path: &Path) -> Result<()> {
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("");
    if file_name != INDEX_DB_FILE_NAME {
        bail!("SOURCE_DENIED:仅允许维护本应用本地索引库");
    }
    Ok(())
}

fn sqlite_sidecar_path(path: &Path, suffix: &str) -> PathBuf {
    let mut raw = path.as_os_str().to_os_string();
    raw.push(suffix);
    PathBuf::from(raw)
}

fn file_size_or_zero(path: &Path) -> u64 {
    fs::metadata(path).map(|metadata| metadata.len()).unwrap_or(0)
}

fn pragma_i64(db: &Connection, name: &str) -> Result<i64> {
    let sql = format!("PRAGMA {name};");
    db.query_row(&sql, [], |row| row.get(0))
        .with_context(|| format!("无法读取 PRAGMA {name}"))
}

fn pragma_string(db: &Connection, name: &str) -> Result<String> {
    let sql = format!("PRAGMA {name};");
    db.query_row(&sql, [], |row| row.get(0))
        .with_context(|| format!("无法读取 PRAGMA {name}"))
}

fn is_scan_recently_active(db: &Connection) -> Result<bool> {
    if !table_exists(db, "files")? {
        return Ok(false);
    }
    let last_scanned: Option<String> = db
        .query_row("SELECT MAX(last_scanned_utc) FROM files", [], |row| row.get(0))
        .optional()?
        .flatten();
    let Some(raw) = last_scanned else {
        return Ok(false);
    };
    let Ok(parsed) = DateTime::parse_from_rfc3339(&raw) else {
        return Ok(false);
    };
    let scanned_at = parsed.with_timezone(&Utc);
    let elapsed = Utc::now().signed_duration_since(scanned_at);
    Ok(elapsed.to_std().map(|value| value <= SCAN_IDLE_WINDOW).unwrap_or(false))
}

fn table_exists(db: &Connection, table: &str) -> Result<bool> {
    let count: i64 = db.query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
        [table],
        |row| row.get(0),
    )?;
    Ok(count > 0)
}

fn read_data_fingerprint(db: &Connection) -> Result<DataFingerprint> {
    Ok(DataFingerprint {
        source_count: count_table(db, "sources")?,
        session_count: count_table(db, "sessions")?,
        event_count: count_table(db, "events")?,
        file_count: count_table(db, "files")?,
    })
}

fn count_table(db: &Connection, table: &str) -> Result<i64> {
    if !table_exists(db, table)? {
        return Ok(0);
    }
    let sql = format!("SELECT COUNT(*) FROM {table}");
    db.query_row(&sql, [], |row| row.get(0))
        .with_context(|| format!("无法统计 {table}"))
}

fn assert_user_data_preserved(before: &DataFingerprint, after: &DataFingerprint) -> Result<()> {
    if before.source_count != after.source_count
        || before.session_count != after.session_count
        || before.event_count != after.event_count
        || before.file_count != after.file_count
    {
        bail!("INDEX_VACUUM_INTEGRITY:压缩后索引计数发生变化，已停止并请检查本地数据库");
    }
    Ok(())
}

fn reject_frontend_paths(payload: &Value) -> Result<()> {
    for key in FORBIDDEN_PATH_KEYS {
        if payload.get(key).is_some() {
            bail!("SOURCE_DENIED:不接受前端传入的任意磁盘路径");
        }
    }
    Ok(())
}

fn is_busy_or_locked(err: &anyhow::Error) -> bool {
    if let Some(sqlite_err) = err.downcast_ref::<rusqlite::Error>() {
        return sqlite_failure_is_busy(sqlite_err);
    }
    let text = err.to_string().to_lowercase();
    text.contains("busy")
        || text.contains("locked")
        || text.contains("database is locked")
        || text.contains("sql statements in progress")
}

fn sqlite_failure_is_busy(err: &rusqlite::Error) -> bool {
    match err {
        rusqlite::Error::SqliteFailure(code, message) => {
            if code.code == rusqlite::ErrorCode::DatabaseBusy
                || code.code == rusqlite::ErrorCode::DatabaseLocked
            {
                return true;
            }
            message
                .as_deref()
                .map(|text| {
                    let lower = text.to_lowercase();
                    lower.contains("busy") || lower.contains("locked")
                })
                .unwrap_or(false)
        }
        _ => {
            let text = err.to_string().to_lowercase();
            text.contains("busy") || text.contains("locked")
        }
    }
}

fn available_disk_bytes(db_path: &Path) -> Option<u64> {
    let probe = db_path.parent().filter(|parent| !parent.as_os_str().is_empty())?;
    available_disk_bytes_for_dir(probe)
}

#[cfg(windows)]
fn available_disk_bytes_for_dir(dir: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    let wide: Vec<u16> = dir
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let mut free_available: u64 = 0;
    let mut total_bytes: u64 = 0;
    let mut total_free: u64 = 0;
    let ok = unsafe {
        GetDiskFreeSpaceExW(
            wide.as_ptr(),
            &mut free_available,
            &mut total_bytes,
            &mut total_free,
        )
    };
    if ok == 0 {
        return None;
    }
    Some(free_available)
}

#[cfg(windows)]
#[link(name = "kernel32")]
extern "system" {
    fn GetDiskFreeSpaceExW(
        lpDirectoryName: *const u16,
        lpFreeBytesAvailableToCaller: *mut u64,
        lpTotalNumberOfBytes: *mut u64,
        lpTotalNumberOfFreeBytes: *mut u64,
    ) -> i32;
}

#[cfg(unix)]
fn available_disk_bytes_for_dir(dir: &Path) -> Option<u64> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let c_path = CString::new(dir.as_os_str().as_bytes()).ok()?;
    let mut stats: libc::statvfs = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::statvfs(c_path.as_ptr(), &mut stats) };
    if rc != 0 {
        return None;
    }
    let block_size = if stats.f_frsize > 0 {
        stats.f_frsize as u64
    } else {
        stats.f_bsize as u64
    };
    if !(MIN_FS_BLOCK_BYTES..=MAX_FS_BLOCK_BYTES).contains(&block_size) {
        return None;
    }
    (stats.f_bavail as u64).checked_mul(block_size)
}

#[cfg(not(any(windows, unix)))]
fn available_disk_bytes_for_dir(_dir: &Path) -> Option<u64> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db;
    use rusqlite::params;
    use std::sync::{mpsc, Mutex};
    use uuid::Uuid;

    static TEST_VACUUM_LOCK: Mutex<()> = Mutex::new(());

    fn acquire_test_vacuum_lock() -> std::sync::MutexGuard<'static, ()> {
        match TEST_VACUUM_LOCK.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    fn temp_dir(prefix: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("agentlens-{}-{}", prefix, Uuid::new_v4()));
        fs::create_dir_all(&dir).expect("temp dir");
        dir
    }

    fn canonical_synthetic_db_path(path: &Path) -> PathBuf {
        let parent = path.parent().unwrap_or(path);
        let canonical_parent = fs::canonicalize(parent).unwrap_or_else(|_| parent.to_path_buf());
        match path.file_name() {
            Some(file_name) => canonical_parent.join(file_name),
            None => canonical_parent,
        }
    }

    fn assert_temp_synthetic_db(path: &Path) {
        let temp_root = std::env::temp_dir();
        let canonical_temp = fs::canonicalize(&temp_root).unwrap_or(temp_root);
        let canonical_path = canonical_synthetic_db_path(path);
        assert!(
            canonical_path.starts_with(&canonical_temp),
            "maintenance tests must use a temporary synthetic database"
        );
        let normalized = canonical_path
            .to_string_lossy()
            .replace('\\', "/")
            .to_lowercase();
        assert!(
            !normalized.contains("/agentlenstauri/data/agentlens.db"),
            "maintenance tests must not open the real user database"
        );
    }

    fn open_synthetic_db(prefix: &str) -> (PathBuf, Connection) {
        let dir = temp_dir(prefix);
        let db_path = dir.join(INDEX_DB_FILE_NAME);
        assert_temp_synthetic_db(&db_path);
        let conn = db::open(&db_path).expect("open synthetic db");
        (dir, conn)
    }

    fn seed_source_and_events(conn: &Connection, event_count: i64) {
        conn.execute(
            "INSERT INTO sources(id, agent, root_alias, adapter_version, capabilities_json, state, created_utc)
             VALUES ('src-1', 'codex', 'Codex · synthetic', 'codex-v1.0.0', '{}', 'active', '2026-01-01T00:00:00.000Z')",
            [],
        )
        .expect("insert source");
        conn.execute(
            "INSERT INTO files(id, source_id, physical_id, relative_path, file_alias, active, last_scanned_utc)
             VALUES ('file-1', 'src-1', 'phys-1', 'synthetic.jsonl', 'synthetic.jsonl', 1, '2020-01-01T00:00:00.000Z')",
            [],
        )
        .expect("insert file");
        conn.execute(
            "INSERT INTO sessions(id, source_id, external_id, status, time_basis)
             VALUES ('sess-1', 'src-1', 'ext-1', 'unknown', 'missing')",
            [],
        )
        .expect("insert session");
        for index in 0..event_count {
            conn.execute(
                "INSERT INTO events(id, source_id, session_id, file_id, offset, kind, time_utc, observed_utc, adapter_version, summary)
                 VALUES (?1, 'src-1', 'sess-1', 'file-1', ?2, 'message', '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z', 'codex-v1.0.0', ?3)",
                params![format!("evt-{index}"), index, format!("synthetic-{index}-{}", "x".repeat(200))],
            )
            .expect("insert event");
        }
    }

    fn vacuum_payload() -> Value {
        json!({
            "confirmed": true,
            "confirmationToken": CONFIRM_VACUUM
        })
    }

    #[test]
    fn query_index_storage_reports_file_and_wal_usage() {
        let (dir, conn) = open_synthetic_db("storage-stats");
        seed_source_and_events(&conn, 8);
        let value = handle(&conn, "query_index_storage", &json!({})).expect("query storage");
        assert!(value.get("indexBytes").and_then(Value::as_u64).unwrap_or(0) > 0);
        assert!(value.get("totalBytes").and_then(Value::as_u64).unwrap_or(0) > 0);
        assert!(value.get("pageSize").and_then(Value::as_i64).unwrap_or(0) > 0);
        assert_eq!(
            value.get("journalMode").and_then(Value::as_str).unwrap_or(""),
            "wal"
        );
        assert!(value.get("path").is_none());
        assert!(value.get("dbPath").is_none());
        drop(conn);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_frontend_file_paths() {
        let _test_vacuum_lock = acquire_test_vacuum_lock();
        let (dir, conn) = open_synthetic_db("reject-path");
        let err = handle(
            &conn,
            "query_index_storage",
            &json!({ "dbPath": "C:/secret/agentlens.db" }),
        )
        .expect_err("path must be rejected");
        assert!(err.to_string().contains("SOURCE_DENIED"));
        let vacuum_err = handle(
            &conn,
            "vacuum_index",
            &json!({
                "confirmed": true,
                "confirmationToken": CONFIRM_VACUUM,
                "path": "/tmp/other.db"
            }),
        )
        .expect_err("vacuum path must be rejected");
        assert!(vacuum_err.to_string().contains("SOURCE_DENIED"));
        drop(conn);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn vacuum_requires_explicit_confirmation() {
        let _test_vacuum_lock = acquire_test_vacuum_lock();
        let (dir, conn) = open_synthetic_db("confirm");
        let missing = handle(&conn, "vacuum_index", &json!({})).expect_err("confirmation required");
        assert!(missing.to_string().contains("VACUUM_CONFIRMATION_REQUIRED"));
        let token_only = handle(
            &conn,
            "vacuum_index",
            &json!({ "confirmationToken": CONFIRM_VACUUM }),
        )
        .expect_err("confirmed flag required");
        assert!(token_only
            .to_string()
            .contains("VACUUM_CONFIRMATION_REQUIRED"));
        drop(conn);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn vacuum_preserves_synthetic_user_data() {
        let _test_vacuum_lock = acquire_test_vacuum_lock();
        let (dir, conn) = open_synthetic_db("vacuum-keep");
        seed_source_and_events(&conn, 40);
        conn.execute("DELETE FROM events WHERE offset >= 10", [])
            .expect("create free pages");
        let before_events: i64 = conn
            .query_row("SELECT COUNT(*) FROM events", [], |row| row.get(0))
            .expect("count before");
        let result = vacuum_index(&conn, &vacuum_payload(), Duration::from_secs(3)).expect("vacuum");
        assert_eq!(result.get("userDataPreserved").and_then(Value::as_bool), Some(true));
        assert!(result.get("durationMs").and_then(Value::as_u64).is_some());
        assert!(result.get("before").is_some());
        assert!(result.get("after").is_some());
        let after_events: i64 = conn
            .query_row("SELECT COUNT(*) FROM events", [], |row| row.get(0))
            .expect("count after");
        assert_eq!(before_events, after_events);
        let source_alias: String = conn
            .query_row("SELECT root_alias FROM sources WHERE id = 'src-1'", [], |row| {
                row.get(0)
            })
            .expect("source remains");
        assert_eq!(source_alias, "Codex · synthetic");
        drop(conn);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn vacuum_waits_for_short_write_conflict_then_succeeds() {
        let _test_vacuum_lock = acquire_test_vacuum_lock();
        let (dir, conn) = open_synthetic_db("vacuum-wait");
        seed_source_and_events(&conn, 6);
        let db_path = dir.join(INDEX_DB_FILE_NAME);
        assert_temp_synthetic_db(&db_path);
        let (ready_tx, ready_rx) = mpsc::channel();
        let writer = thread::spawn(move || {
            let writer_conn = db::open(&db_path).expect("writer open");
            writer_conn
                .execute_batch("BEGIN IMMEDIATE;")
                .expect("hold write lock");
            ready_tx.send(()).expect("signal lock");
            thread::sleep(Duration::from_millis(400));
            writer_conn.execute_batch("COMMIT;").expect("release lock");
        });
        ready_rx.recv().expect("writer ready");
        let result = vacuum_index(&conn, &vacuum_payload(), Duration::from_secs(4)).expect("vacuum after wait");
        assert_eq!(result.get("userDataPreserved").and_then(Value::as_bool), Some(true));
        writer.join().expect("writer thread");
        drop(conn);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn vacuum_rejects_when_write_conflict_exceeds_wait() {
        let _test_vacuum_lock = acquire_test_vacuum_lock();
        let (dir, conn) = open_synthetic_db("vacuum-busy");
        seed_source_and_events(&conn, 4);
        let db_path = dir.join(INDEX_DB_FILE_NAME);
        assert_temp_synthetic_db(&db_path);
        let (ready_tx, ready_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let writer = thread::spawn(move || {
            let writer_conn = db::open(&db_path).expect("writer open");
            writer_conn
                .execute_batch("BEGIN IMMEDIATE;")
                .expect("hold write lock");
            ready_tx.send(()).expect("signal lock");
            release_rx.recv().expect("wait release");
            writer_conn.execute_batch("COMMIT;").expect("release lock");
        });
        ready_rx.recv().expect("writer ready");
        let err = vacuum_index(&conn, &vacuum_payload(), Duration::from_millis(500))
            .expect_err("busy vacuum should reject");
        let message = err.to_string();
        assert!(
            message.contains("INDEX_BUSY") || message.contains("INDEX_SCAN_IN_PROGRESS"),
            "unexpected error: {message}"
        );
        release_tx.send(()).expect("release writer");
        writer.join().expect("writer thread");
        let events: i64 = conn
            .query_row("SELECT COUNT(*) FROM events", [], |row| row.get(0))
            .expect("events remain");
        assert_eq!(events, 4);
        drop(conn);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn vacuum_rejects_recent_scan_activity() {
        let _test_vacuum_lock = acquire_test_vacuum_lock();
        let (dir, conn) = open_synthetic_db("vacuum-scan");
        seed_source_and_events(&conn, 2);
        conn.execute(
            "UPDATE files SET last_scanned_utc = ?1 WHERE id = 'file-1'",
            params![Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)],
        )
        .expect("mark file as recently scanned");
        let err = vacuum_index(&conn, &vacuum_payload(), Duration::from_millis(400))
            .expect_err("recent scan should reject");
        assert!(err.to_string().contains("INDEX_SCAN_IN_PROGRESS"));
        drop(conn);
        let _ = fs::remove_dir_all(&dir);
    }
}

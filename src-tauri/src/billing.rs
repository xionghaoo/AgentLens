use anyhow::{anyhow, bail, Result};
use chrono::{DateTime, LocalResult, NaiveDate, NaiveDateTime, NaiveTime, SecondsFormat, TimeZone, Utc};
use chrono_tz::Tz;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::Cursor;
use std::path::Path;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use tauri::AppHandle;
use uuid::Uuid;

const MODULE_KEY_ENABLED: &str = "enabled";
const TOKEN_TTL: Duration = Duration::from_secs(15 * 60);
const MAX_CSV_BYTES: usize = 32 * 1024 * 1024;
const MAX_CSV_ROWS: usize = 100_000;
const PREVIEW_SAMPLE_LIMIT: usize = 50;
const VIEW_ROW_LIMIT: i64 = 200;
const MAPPING_DASHBOARD_V1: &str = "cursor-dashboard-v1";
const MAPPING_TOKENS_V2: &str = "cursor-tokens-v2";
const MAPPING_MANUAL: &str = "manual-v1";
const PREFERRED_HEADER_WEIGHT: i64 = 8;
const AUTO_MAPPING_MIN_SCORE: i64 = 4;
const COST_CURRENCY_USD: &str = "USD";
const MICROS_PER_USD: i64 = 1_000_000;

#[derive(Clone)]
struct CsvAuth {
    alias: String,
    digest: String,
    bytes: Vec<u8>,
    expires_at: Instant,
}

#[derive(Clone, Debug, Default)]
struct ColumnMapping {
    version: String,
    occurred_at: Option<String>,
    model: Option<String>,
    kind: Option<String>,
    max_mode: Option<String>,
    input_with_cache_write: Option<String>,
    input_without_cache_write: Option<String>,
    cache_read: Option<String>,
    cache_write: Option<String>,
    input_tokens: Option<String>,
    output_tokens: Option<String>,
    total_tokens: Option<String>,
    cost: Option<String>,
    session_id: Option<String>,
    row_id: Option<String>,
    user: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CostUnit {
    Auto,
    Usd,
    Cents,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TokenUnit {
    Tokens,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DstPolicy {
    Reject,
    Earlier,
    Later,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OverlapPolicy {
    KeepAll,
    SkipFingerprintMatches,
}

#[derive(Clone, Debug)]
struct ImportOptions {
    timezone: Option<String>,
    mapping_version: Option<String>,
    mapping: Option<ColumnMapping>,
    cost_unit: CostUnit,
    token_unit: TokenUnit,
    billing_basis: Option<String>,
    dst_policy: DstPolicy,
    confirm_conflicts: bool,
    overlap_policy: OverlapPolicy,
}

#[derive(Clone, Debug)]
struct ParsedRow {
    row_index: i64,
    stable_row_id: Option<String>,
    fingerprint: String,
    occurred_raw: Option<String>,
    occurred_utc: Option<String>,
    time_basis: String,
    timezone: Option<String>,
    timezone_issue: Option<String>,
    model: Option<String>,
    kind: Option<String>,
    max_mode: Option<String>,
    input_with_cache_write: Option<i64>,
    input_without_cache_write: Option<i64>,
    cache_read: Option<i64>,
    cache_write: Option<i64>,
    input_tokens: Option<i64>,
    output_tokens: Option<i64>,
    total_tokens: Option<i64>,
    cost_micros: Option<i64>,
    billing_basis: Option<String>,
    session_external_id: Option<String>,
    parse_issues: Vec<String>,
}

#[derive(Clone, Debug)]
struct PreviewReport {
    digest: String,
    file_alias: String,
    headers: Vec<String>,
    mapping: ColumnMapping,
    mapping_auto: bool,
    timezone_required: bool,
    timezone: Option<String>,
    cost_unit: String,
    token_unit: String,
    billing_basis: String,
    duplicate_file: bool,
    existing_batch_id: Option<String>,
    row_count: i64,
    parsed_count: i64,
    issue_count: i64,
    missing_id_count: i64,
    same_value_conflict_count: i64,
    stable_id_duplicate_count: i64,
    cross_batch_overlap_count: i64,
    dst_issue_count: i64,
    linked_preview_count: i64,
    unlinked_preview_count: i64,
    can_import: bool,
    block_reasons: Vec<String>,
    sample_rows: Vec<Value>,
    same_value_groups: Vec<Value>,
    overlap_samples: Vec<Value>,
}

fn token_store() -> &'static Mutex<HashMap<String, CsvAuth>> {
    static STORE: OnceLock<Mutex<HashMap<String, CsvAuth>>> = OnceLock::new();
    STORE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn lock_tokens() -> std::sync::MutexGuard<'static, HashMap<String, CsvAuth>> {
    token_store().lock().unwrap_or_else(|err| err.into_inner())
}

pub fn handle(
    db: &mut Connection,
    action: &str,
    p: &Value,
    app: &AppHandle,
) -> Result<Value> {
    let _ = app;
    db.execute_batch("PRAGMA foreign_keys = ON;")?;
    ensure_schema(db)?;
    purge_expired_tokens();
    match normalize_action(action) {
        "get_status" | "status" => handle_get_status(db),
        "set_enabled" => handle_set_enabled(db, p),
        "pick_csv" => handle_pick_csv(db, p),
        "preview" => handle_preview(db, p),
        "import_batch" | "import" => handle_import(db, p),
        "list_batches" => handle_list_batches(db),
        "get_batch" => handle_get_batch(db, p),
        "revoke_batch" | "revoke" => handle_revoke(db, p),
        "query_view" | "list_rows" => handle_query_view(db, p),
        "save_mapping" => handle_save_mapping(db, p),
        "list_mappings" => handle_list_mappings(db),
        other => bail!("UNKNOWN_BILLING_ACTION:{other}"),
    }
}

fn normalize_action(action: &str) -> &str {
    action.trim()
}

fn ensure_schema(db: &Connection) -> Result<()> {
    db.execute_batch(
        r#"
        CREATE TABLE IF NOT EXISTS billing_settings (
          key TEXT PRIMARY KEY,
          value TEXT NOT NULL,
          updated_utc TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS billing_mappings (
          version TEXT PRIMARY KEY,
          name TEXT NOT NULL,
          columns_json TEXT NOT NULL,
          builtin INTEGER NOT NULL DEFAULT 0,
          updated_utc TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS billing_batches (
          id TEXT PRIMARY KEY,
          digest TEXT NOT NULL,
          file_alias TEXT NOT NULL,
          mapping_version TEXT NOT NULL,
          timezone TEXT,
          cost_unit TEXT NOT NULL,
          token_unit TEXT NOT NULL,
          billing_basis TEXT NOT NULL,
          imported_utc TEXT NOT NULL,
          row_count INTEGER NOT NULL DEFAULT 0,
          linked_count INTEGER NOT NULL DEFAULT 0,
          unlinked_count INTEGER NOT NULL DEFAULT 0,
          conflict_count INTEGER NOT NULL DEFAULT 0,
          overlap_count INTEGER NOT NULL DEFAULT 0,
          missing_id_count INTEGER NOT NULL DEFAULT 0,
          revoked INTEGER NOT NULL DEFAULT 0,
          revoked_utc TEXT
        );
        CREATE TABLE IF NOT EXISTS billing_rows (
          id TEXT PRIMARY KEY,
          batch_id TEXT NOT NULL REFERENCES billing_batches(id) ON DELETE CASCADE,
          row_index INTEGER NOT NULL,
          stable_row_id TEXT,
          fingerprint TEXT NOT NULL,
          occurred_utc TEXT,
          occurred_raw TEXT,
          time_basis TEXT NOT NULL,
          timezone TEXT,
          model TEXT,
          kind TEXT,
          max_mode TEXT,
          input_with_cache_write INTEGER,
          input_without_cache_write INTEGER,
          cache_read INTEGER,
          cache_write INTEGER,
          input_tokens INTEGER,
          output_tokens INTEGER,
          total_tokens INTEGER,
          cost_micros INTEGER,
          cost_currency TEXT,
          billing_basis TEXT,
          session_external_id TEXT,
          linked_session_id TEXT,
          link_level TEXT NOT NULL,
          same_value_group TEXT,
          UNIQUE(batch_id, row_index)
        );
        CREATE INDEX IF NOT EXISTS idx_billing_batches_digest_active
          ON billing_batches(digest, revoked);
        CREATE INDEX IF NOT EXISTS idx_billing_rows_batch ON billing_rows(batch_id, row_index);
        CREATE INDEX IF NOT EXISTS idx_billing_rows_fingerprint ON billing_rows(fingerprint);
        CREATE INDEX IF NOT EXISTS idx_billing_rows_stable ON billing_rows(stable_row_id);
        CREATE INDEX IF NOT EXISTS idx_billing_rows_session ON billing_rows(linked_session_id);
        "#,
    )?;
    seed_builtin_mappings(db)?;
    Ok(())
}

fn seed_builtin_mappings(db: &Connection) -> Result<()> {
    let now = utc_now();
    let dashboard = mapping_to_json(&builtin_dashboard_mapping());
    let tokens = mapping_to_json(&builtin_tokens_mapping());
    db.execute(
        "INSERT OR IGNORE INTO billing_mappings (version, name, columns_json, builtin, updated_utc)
         VALUES (?1, ?2, ?3, 1, ?4)",
        params![
            MAPPING_DASHBOARD_V1,
            "Cursor 用量导出（含缓存写入拆分）",
            dashboard.to_string(),
            now
        ],
    )?;
    db.execute(
        "INSERT OR IGNORE INTO billing_mappings (version, name, columns_json, builtin, updated_utc)
         VALUES (?1, ?2, ?3, 1, ?4)",
        params![
            MAPPING_TOKENS_V2,
            "Cursor Token 明细导出",
            tokens.to_string(),
            now
        ],
    )?;
    Ok(())
}

fn builtin_dashboard_mapping() -> ColumnMapping {
    ColumnMapping {
        version: MAPPING_DASHBOARD_V1.to_string(),
        occurred_at: Some("Date".to_string()),
        model: Some("Model".to_string()),
        kind: Some("Kind".to_string()),
        max_mode: Some("Max Mode".to_string()),
        input_with_cache_write: Some("Input (w/ Cache Write)".to_string()),
        input_without_cache_write: Some("Input (w/o Cache Write)".to_string()),
        cache_read: Some("Cache Read".to_string()),
        cache_write: None,
        input_tokens: None,
        output_tokens: Some("Output Tokens".to_string()),
        total_tokens: Some("Total Tokens".to_string()),
        cost: Some("Cost".to_string()),
        session_id: Some("Conversation ID".to_string()),
        row_id: Some("Request ID".to_string()),
        user: Some("User".to_string()),
    }
}

fn builtin_tokens_mapping() -> ColumnMapping {
    ColumnMapping {
        version: MAPPING_TOKENS_V2.to_string(),
        occurred_at: Some("timestamp".to_string()),
        model: Some("model".to_string()),
        kind: Some("kind".to_string()),
        max_mode: None,
        input_with_cache_write: None,
        input_without_cache_write: None,
        cache_read: Some("cacheReadTokens".to_string()),
        cache_write: Some("cacheWriteTokens".to_string()),
        input_tokens: Some("inputTokens".to_string()),
        output_tokens: Some("outputTokens".to_string()),
        total_tokens: Some("totalTokens".to_string()),
        cost: Some("totalCents".to_string()),
        session_id: Some("conversationId".to_string()),
        row_id: Some("id".to_string()),
        user: Some("user".to_string()),
    }
}

fn handle_get_status(db: &Connection) -> Result<Value> {
    let enabled = is_enabled(db)?;
    let batch_count: i64 = db.query_row(
        "SELECT COUNT(*) FROM billing_batches WHERE revoked = 0",
        [],
        |row| row.get(0),
    )?;
    let row_count: i64 = db.query_row(
        "SELECT COUNT(*) FROM billing_rows r
         JOIN billing_batches b ON b.id = r.batch_id
         WHERE b.revoked = 0",
        [],
        |row| row.get(0),
    )?;
    Ok(json!({
        "module": "billing",
        "enabled": enabled,
        "defaultEnabled": false,
        "activeBatchCount": batch_count,
        "activeRowCount": row_count,
        "independentView": true,
        "pollutesMainUsage": false,
        "enableSteps": enable_steps(),
        "previewNotes": preview_notes(),
        "mappingVersions": [MAPPING_DASHBOARD_V1, MAPPING_TOKENS_V2, MAPPING_MANUAL],
        "privacy": {
            "storesFullPath": false,
            "storesUserIdentity": false,
            "storesPromptOrBody": false
        }
    }))
}

fn enable_steps() -> Vec<&'static str> {
    vec![
        "阅读说明：导入结果只进入本地独立账单视图，不会写入主用量或按时间摊派到会话。",
        "打开本模块开关。开关默认关闭，状态会持久保存。",
        "使用系统文件选择器挑选 Cursor 导出的本地 CSV，后端只发放短时授权令牌。",
        "核对自动或手动表头映射、时区、夏令时、单位和计费口径。时区不明确时必须指定。",
        "审阅无稳定行 ID 的同值冲突和跨批重叠。同值合法记录不会被自动删除。",
        "确认后导入。整文件哈希防止重复导入，可按批次撤销。",
    ]
}

fn preview_notes() -> Vec<&'static str> {
    vec![
        "支持 UTF-8 BOM、引号字段、金额符号、缓存列和用量列。",
        "没有精确会话 ID 的账单行保持未关联，只在本页展示。",
        "预览和导入都必须携带选文件后获得的短时令牌，前端不能提交本地路径。",
    ]
}

fn handle_set_enabled(db: &Connection, p: &Value) -> Result<Value> {
    let enabled = payload_bool(p, &["enabled"]).unwrap_or(false);
    upsert_setting(db, MODULE_KEY_ENABLED, if enabled { "1" } else { "0" })?;
    handle_get_status(db)
}

fn handle_pick_csv(db: &Connection, p: &Value) -> Result<Value> {
    require_enabled(db)?;
    reject_frontend_paths(p)?;
    let picked = rfd::FileDialog::new()
        .set_title("选择 Cursor 用量账单 CSV")
        .add_filter("CSV", &["csv"])
        .pick_file();
    let Some(path) = picked else {
        return Ok(json!({ "cancelled": true }));
    };
    let (alias, digest, bytes) = read_user_csv(&path)?;
    let token = format!("csv_{}", Uuid::new_v4());
    lock_tokens().insert(
        token.clone(),
        CsvAuth {
            alias: alias.clone(),
            digest: digest.clone(),
            bytes,
            expires_at: Instant::now() + TOKEN_TTL,
        },
    );
    Ok(json!({
        "cancelled": false,
        "authToken": token,
        "fileAlias": alias,
        "digest": digest,
        "expiresInSeconds": TOKEN_TTL.as_secs()
    }))
}

fn handle_preview(db: &Connection, p: &Value) -> Result<Value> {
    require_enabled(db)?;
    reject_frontend_paths(p)?;
    let auth = take_auth_token(p, false)?;
    let options = parse_import_options(p)?;
    let report = build_preview(db, &auth.alias, &auth.digest, &auth.bytes, &options)?;
    Ok(preview_to_json(&report))
}

fn handle_import(db: &mut Connection, p: &Value) -> Result<Value> {
    require_enabled(db)?;
    reject_frontend_paths(p)?;
    let auth = take_auth_token(p, true)?;
    let options = parse_import_options(p)?;
    import_bytes(db, &auth.alias, &auth.digest, &auth.bytes, &options)
}

fn handle_list_batches(db: &Connection) -> Result<Value> {
    let mut stmt = db.prepare(
        "SELECT id, digest, file_alias, mapping_version, timezone, cost_unit, token_unit,
                billing_basis, imported_utc, row_count, linked_count, unlinked_count,
                conflict_count, overlap_count, missing_id_count, revoked, revoked_utc
         FROM billing_batches
         ORDER BY imported_utc DESC",
    )?;
    let rows = stmt.query_map([], |row| {
        Ok(json!({
            "id": row.get::<_, String>(0)?,
            "digest": row.get::<_, String>(1)?,
            "fileAlias": row.get::<_, String>(2)?,
            "mappingVersion": row.get::<_, String>(3)?,
            "timezone": row.get::<_, Option<String>>(4)?,
            "costUnit": row.get::<_, String>(5)?,
            "tokenUnit": row.get::<_, String>(6)?,
            "billingBasis": row.get::<_, String>(7)?,
            "importedUtc": row.get::<_, String>(8)?,
            "rowCount": row.get::<_, i64>(9)?,
            "linkedCount": row.get::<_, i64>(10)?,
            "unlinkedCount": row.get::<_, i64>(11)?,
            "conflictCount": row.get::<_, i64>(12)?,
            "overlapCount": row.get::<_, i64>(13)?,
            "missingIdCount": row.get::<_, i64>(14)?,
            "revoked": row.get::<_, i64>(15)? == 1,
            "revokedUtc": row.get::<_, Option<String>>(16)?
        }))
    })?;
    let mut items = Vec::new();
    for row in rows {
        items.push(row?);
    }
    Ok(json!({ "batches": items }))
}

fn handle_get_batch(db: &Connection, p: &Value) -> Result<Value> {
    let batch_id = payload_str(p, &["batchId", "batch_id", "id"])
        .ok_or_else(|| anyhow!("BATCH_ID_REQUIRED"))?;
    let batch = load_batch_json(db, batch_id)?;
    let rows = load_batch_rows(db, batch_id, VIEW_ROW_LIMIT)?;
    Ok(json!({ "batch": batch, "rows": rows }))
}

fn handle_revoke(db: &mut Connection, p: &Value) -> Result<Value> {
    let batch_id = payload_str(p, &["batchId", "batch_id", "id"])
        .ok_or_else(|| anyhow!("BATCH_ID_REQUIRED"))?
        .to_string();
    revoke_batch(db, &batch_id)
}

fn handle_query_view(db: &Connection, p: &Value) -> Result<Value> {
    let limit = payload_i64(p, &["limit"]).unwrap_or(VIEW_ROW_LIMIT).clamp(1, VIEW_ROW_LIMIT);
    let totals = query_totals(db)?;
    let by_model = query_group(db, "model")?;
    let by_kind = query_group(db, "kind")?;
    let rows = load_active_rows(db, limit)?;
    let batches = handle_list_batches(db)?;
    Ok(json!({
        "independentView": true,
        "pollutesMainUsage": false,
        "totals": totals,
        "byModel": by_model,
        "byKind": by_kind,
        "rows": rows,
        "batches": batches.get("batches").cloned().unwrap_or_else(|| json!([]))
    }))
}

fn handle_save_mapping(db: &Connection, p: &Value) -> Result<Value> {
    require_enabled(db)?;
    let mapping = parse_manual_mapping(p)?;
    let version = payload_str(p, &["mappingVersion", "mapping_version", "version"])
        .unwrap_or(MAPPING_MANUAL)
        .to_string();
    if version == MAPPING_DASHBOARD_V1 || version == MAPPING_TOKENS_V2 {
        bail!("MAPPING_READONLY:内置映射版本不可覆盖");
    }
    let name = payload_str(p, &["name"]).unwrap_or("手动列映射");
    db.execute(
        "INSERT INTO billing_mappings (version, name, columns_json, builtin, updated_utc)
         VALUES (?1, ?2, ?3, 0, ?4)
         ON CONFLICT(version) DO UPDATE SET
           name = excluded.name,
           columns_json = excluded.columns_json,
           updated_utc = excluded.updated_utc",
        params![version, name, mapping_to_json(&mapping).to_string(), utc_now()],
    )?;
    Ok(json!({
        "saved": true,
        "mappingVersion": version,
        "mapping": mapping_to_json(&mapping)
    }))
}

fn handle_list_mappings(db: &Connection) -> Result<Value> {
    let mut stmt = db.prepare(
        "SELECT version, name, columns_json, builtin, updated_utc
         FROM billing_mappings
         ORDER BY builtin DESC, version ASC",
    )?;
    let rows = stmt.query_map([], |row| {
        let columns_json: String = row.get(2)?;
        let columns: Value = serde_json::from_str(&columns_json).unwrap_or_else(|_| json!({}));
        Ok(json!({
            "version": row.get::<_, String>(0)?,
            "name": row.get::<_, String>(1)?,
            "columns": columns,
            "builtin": row.get::<_, i64>(3)? == 1,
            "updatedUtc": row.get::<_, String>(4)?
        }))
    })?;
    let mut items = Vec::new();
    for row in rows {
        items.push(row?);
    }
    Ok(json!({ "mappings": items }))
}

fn is_enabled(db: &Connection) -> Result<bool> {
    let value: Option<String> = db
        .query_row(
            "SELECT value FROM billing_settings WHERE key = ?1",
            params![MODULE_KEY_ENABLED],
            |row| row.get(0),
        )
        .optional()?;
    Ok(matches!(value.as_deref(), Some("1") | Some("true")))
}

fn require_enabled(db: &Connection) -> Result<()> {
    if is_enabled(db)? {
        return Ok(());
    }
    bail!("MODULE_DISABLED:Cursor 账单导入默认关闭，请先启用该模块")
}

fn upsert_setting(db: &Connection, key: &str, value: &str) -> Result<()> {
    db.execute(
        "INSERT INTO billing_settings (key, value, updated_utc) VALUES (?1, ?2, ?3)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_utc = excluded.updated_utc",
        params![key, value, utc_now()],
    )?;
    Ok(())
}

fn reject_frontend_paths(p: &Value) -> Result<()> {
    const FORBIDDEN: &[&str] = &[
        "path",
        "filePath",
        "file_path",
        "csvPath",
        "csv_path",
        "realPath",
        "real_path",
        "absolutePath",
        "absolute_path",
    ];
    if let Some(obj) = p.as_object() {
        for key in FORBIDDEN {
            if obj.contains_key(*key) {
                bail!("SOURCE_DENIED:账单导入拒绝前端提交的本地路径");
            }
        }
    }
    Ok(())
}

fn read_user_csv(path: &Path) -> Result<(String, String, Vec<u8>)> {
    let real = fs::canonicalize(path).map_err(|_| anyhow!("SOURCE_DENIED:无法解析所选 CSV"))?;
    if !real.is_file() {
        bail!("SOURCE_DENIED:所选路径不是文件");
    }
    let alias = real
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("usage.csv")
        .to_string();
    let bytes = fs::read(&real).map_err(|_| anyhow!("SOURCE_DENIED:无法读取所选 CSV"))?;
    if bytes.len() > MAX_CSV_BYTES {
        bail!("CSV_TOO_LARGE:文件超过 32 MiB 上限");
    }
    if bytes.is_empty() {
        bail!("CSV_EMPTY:文件为空");
    }
    let digest = sha256_hex(&bytes);
    Ok((alias, digest, bytes))
}

fn take_auth_token(p: &Value, consume: bool) -> Result<CsvAuth> {
    let token = payload_str(p, &["authToken", "auth_token", "token"])
        .ok_or_else(|| anyhow!("AUTH_TOKEN_REQUIRED:缺少短时授权令牌"))?
        .to_string();
    let mut store = lock_tokens();
    let auth = store
        .get(&token)
        .cloned()
        .ok_or_else(|| anyhow!("AUTH_TOKEN_INVALID:授权令牌无效或已过期"))?;
    if Instant::now() > auth.expires_at {
        store.remove(&token);
        bail!("AUTH_TOKEN_EXPIRED:授权令牌已过期，请重新选择 CSV");
    }
    if consume {
        store.remove(&token);
    }
    Ok(auth)
}

fn purge_expired_tokens() {
    let now = Instant::now();
    lock_tokens().retain(|_, auth| auth.expires_at > now);
}

fn parse_import_options(p: &Value) -> Result<ImportOptions> {
    let timezone = payload_str(p, &["timezone", "timeZone"]).map(|s| s.to_string());
    if let Some(tz) = timezone.as_deref() {
        parse_timezone(tz)?;
    }
    let mapping_version = payload_str(p, &["mappingVersion", "mapping_version"]).map(|s| s.to_string());
    let mapping = if p.get("mapping").is_some() || p.get("columns").is_some() {
        Some(parse_manual_mapping(p)?)
    } else {
        None
    };
    Ok(ImportOptions {
        timezone,
        mapping_version,
        mapping,
        cost_unit: parse_cost_unit(payload_str(p, &["costUnit", "cost_unit"]).unwrap_or("auto"))?,
        token_unit: parse_token_unit(payload_str(p, &["tokenUnit", "token_unit"]).unwrap_or("tokens"))?,
        billing_basis: payload_str(p, &["billingBasis", "billing_basis"]).map(|s| s.to_string()),
        dst_policy: parse_dst_policy(payload_str(p, &["dstPolicy", "dst_policy"]).unwrap_or("reject"))?,
        confirm_conflicts: payload_bool(p, &["confirmConflicts", "confirm_conflicts"]).unwrap_or(false),
        overlap_policy: parse_overlap_policy(
            payload_str(p, &["overlapPolicy", "overlap_policy"]).unwrap_or("keep_all"),
        )?,
    })
}

fn parse_manual_mapping(p: &Value) -> Result<ColumnMapping> {
    let src = p
        .get("mapping")
        .or_else(|| p.get("columns"))
        .cloned()
        .unwrap_or_else(|| p.clone());
    let version = payload_str(&src, &["version", "mappingVersion"])
        .unwrap_or(MAPPING_MANUAL)
        .to_string();
    Ok(ColumnMapping {
        version,
        occurred_at: owned_field(&src, &["occurredAt", "occurred_at", "date", "timestamp"]),
        model: owned_field(&src, &["model"]),
        kind: owned_field(&src, &["kind"]),
        max_mode: owned_field(&src, &["maxMode", "max_mode"]),
        input_with_cache_write: owned_field(&src, &["inputWithCacheWrite", "input_with_cache_write"]),
        input_without_cache_write: owned_field(
            &src,
            &["inputWithoutCacheWrite", "input_without_cache_write"],
        ),
        cache_read: owned_field(&src, &["cacheRead", "cache_read"]),
        cache_write: owned_field(&src, &["cacheWrite", "cache_write"]),
        input_tokens: owned_field(&src, &["inputTokens", "input_tokens"]),
        output_tokens: owned_field(&src, &["outputTokens", "output_tokens"]),
        total_tokens: owned_field(&src, &["totalTokens", "total_tokens"]),
        cost: owned_field(&src, &["cost"]),
        session_id: owned_field(&src, &["sessionId", "session_id", "conversationId"]),
        row_id: owned_field(&src, &["rowId", "row_id", "requestId"]),
        user: owned_field(&src, &["user"]),
    })
}

fn owned_field(value: &Value, keys: &[&str]) -> Option<String> {
    payload_str(value, keys).map(|s| s.to_string())
}

fn parse_cost_unit(raw: &str) -> Result<CostUnit> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "" | "auto" => Ok(CostUnit::Auto),
        "usd" | "dollar" | "dollars" => Ok(CostUnit::Usd),
        "cent" | "cents" => Ok(CostUnit::Cents),
        other => bail!("COST_UNIT_INVALID:{other}"),
    }
}

fn parse_token_unit(raw: &str) -> Result<TokenUnit> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "" | "tokens" | "token" => Ok(TokenUnit::Tokens),
        other => bail!("TOKEN_UNIT_INVALID:{other}"),
    }
}

fn parse_dst_policy(raw: &str) -> Result<DstPolicy> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "" | "reject" => Ok(DstPolicy::Reject),
        "earlier" => Ok(DstPolicy::Earlier),
        "later" => Ok(DstPolicy::Later),
        other => bail!("DST_POLICY_INVALID:{other}"),
    }
}

fn parse_overlap_policy(raw: &str) -> Result<OverlapPolicy> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "" | "keep_all" | "keep-all" => Ok(OverlapPolicy::KeepAll),
        "skip_fingerprint_matches" | "skip-fingerprint-matches" => {
            Ok(OverlapPolicy::SkipFingerprintMatches)
        }
        other => bail!("OVERLAP_POLICY_INVALID:{other}"),
    }
}

fn parse_timezone(raw: &str) -> Result<Tz> {
    raw.trim()
        .parse::<Tz>()
        .map_err(|_| anyhow!("TIMEZONE_INVALID:无法识别时区 {raw}"))
}

fn build_preview(
    db: &Connection,
    alias: &str,
    digest: &str,
    bytes: &[u8],
    options: &ImportOptions,
) -> Result<PreviewReport> {
    let parsed = parse_csv_bytes(bytes, options)?;
    let existing = find_active_batch_by_digest(db, digest)?;
    let fingerprints = load_active_fingerprints(db)?;
    let stable_ids = load_active_stable_ids(db)?;
    let mut same_value_groups: HashMap<String, Vec<i64>> = HashMap::new();
    let mut stable_seen: HashMap<String, i64> = HashMap::new();
    let mut same_value_conflict_count = 0_i64;
    let mut stable_id_duplicate_count = 0_i64;
    let mut cross_batch_overlap_count = 0_i64;
    let mut missing_id_count = 0_i64;
    let mut dst_issue_count = 0_i64;
    let mut issue_count = 0_i64;
    let mut linked_preview_count = 0_i64;
    let mut unlinked_preview_count = 0_i64;
    let mut overlap_samples = Vec::new();
    let mut sample_rows = Vec::new();
    for row in &parsed.rows {
        if row.stable_row_id.is_none() {
            missing_id_count += 1;
            same_value_groups
                .entry(row.fingerprint.clone())
                .or_default()
                .push(row.row_index);
        }
        if let Some(stable) = row.stable_row_id.as_ref() {
            if stable_seen.contains_key(stable) || stable_ids.contains(stable) {
                stable_id_duplicate_count += 1;
            }
            stable_seen.insert(stable.clone(), row.row_index);
        } else if fingerprints.contains(&row.fingerprint) {
            cross_batch_overlap_count += 1;
            if overlap_samples.len() < 20 {
                overlap_samples.push(json!({
                    "rowIndex": row.row_index,
                    "fingerprint": row.fingerprint,
                    "reason": "跨批同值重叠，缺少稳定行 ID，不会自动删除"
                }));
            }
        }
        if row.timezone_issue.is_some() {
            dst_issue_count += 1;
        }
        if !row.parse_issues.is_empty() {
            issue_count += 1;
        }
        let link = resolve_exact_session(db, row.session_external_id.as_deref())?;
        if link.is_some() {
            linked_preview_count += 1;
        } else {
            unlinked_preview_count += 1;
        }
        if sample_rows.len() < PREVIEW_SAMPLE_LIMIT {
            sample_rows.push(row_preview_json(row, link.as_deref()));
        }
    }
    let mut group_json = Vec::new();
    for (fingerprint, indexes) in &same_value_groups {
        if indexes.len() > 1 {
            same_value_conflict_count += indexes.len() as i64;
            if group_json.len() < 20 {
                group_json.push(json!({
                    "fingerprint": fingerprint,
                    "rowIndexes": indexes,
                    "count": indexes.len(),
                    "reason": "无稳定行 ID 的同值记录，预览冲突并全部保留"
                }));
            }
        }
    }
    let mut block_reasons = Vec::new();
    if existing.is_some() {
        block_reasons.push("DUPLICATE_FILE:相同文件哈希的账单批次仍有效，已阻止重复导入".to_string());
    }
    if parsed.timezone_required && options.timezone.is_none() {
        block_reasons.push("TIMEZONE_REQUIRED:账单时间缺少时区或偏移，必须明确指定时区".to_string());
    }
    if dst_issue_count > 0 && options.dst_policy == DstPolicy::Reject {
        block_reasons.push("DST_UNRESOLVED:存在夏令时缺口或重叠的本地时间，需选择处理策略".to_string());
    }
    if parsed.mapping.occurred_at.is_none() {
        block_reasons.push("MAPPING_INCOMPLETE:至少需要映射时间列".to_string());
    }
    if !mapping_has_measure(&parsed.mapping) {
        block_reasons.push("MAPPING_INCOMPLETE:至少需要映射用量或金额列".to_string());
    }
    let can_import = block_reasons.is_empty();
    Ok(PreviewReport {
        digest: digest.to_string(),
        file_alias: alias.to_string(),
        headers: parsed.headers,
        mapping: parsed.mapping,
        mapping_auto: parsed.mapping_auto,
        timezone_required: parsed.timezone_required,
        timezone: options.timezone.clone(),
        cost_unit: cost_unit_label(options.cost_unit).to_string(),
        token_unit: "tokens".to_string(),
        billing_basis: options
            .billing_basis
            .clone()
            .unwrap_or_else(|| "from_kind".to_string()),
        duplicate_file: existing.is_some(),
        existing_batch_id: existing,
        row_count: parsed.rows.len() as i64,
        parsed_count: parsed.rows.len() as i64,
        issue_count,
        missing_id_count,
        same_value_conflict_count,
        stable_id_duplicate_count,
        cross_batch_overlap_count,
        dst_issue_count,
        linked_preview_count,
        unlinked_preview_count,
        can_import,
        block_reasons,
        sample_rows,
        same_value_groups: group_json,
        overlap_samples,
    })
}

fn mapping_has_measure(mapping: &ColumnMapping) -> bool {
    mapping.input_tokens.is_some()
        || mapping.output_tokens.is_some()
        || mapping.total_tokens.is_some()
        || mapping.cache_read.is_some()
        || mapping.cache_write.is_some()
        || mapping.input_with_cache_write.is_some()
        || mapping.input_without_cache_write.is_some()
        || mapping.cost.is_some()
}

struct ParsedCsv {
    headers: Vec<String>,
    mapping: ColumnMapping,
    mapping_auto: bool,
    timezone_required: bool,
    rows: Vec<ParsedRow>,
}

fn parse_csv_bytes(bytes: &[u8], options: &ImportOptions) -> Result<ParsedCsv> {
    let body = strip_bom(bytes);
    let mut reader = csv::ReaderBuilder::new()
        .flexible(true)
        .has_headers(true)
        .from_reader(Cursor::new(body));
    let headers: Vec<String> = reader
        .headers()
        .map_err(|err| anyhow!("CSV_HEADER_INVALID:{err}"))?
        .iter()
        .map(|h| h.trim().to_string())
        .collect();
    if headers.iter().all(|h| h.is_empty()) {
        bail!("CSV_HEADER_INVALID:缺少表头");
    }
    let (mapping, mapping_auto) = resolve_mapping(&headers, options)?;
    let header_index = index_headers(&headers);
    let mut rows = Vec::new();
    let mut timezone_required = false;
    let mut row_index = 0_i64;
    for record in reader.records() {
        let record = record.map_err(|err| anyhow!("CSV_ROW_INVALID:{err}"))?;
        if record.iter().all(|cell| cell.trim().is_empty()) {
            continue;
        }
        row_index += 1;
        if row_index as usize > MAX_CSV_ROWS {
            bail!("CSV_TOO_MANY_ROWS:超过 {MAX_CSV_ROWS} 行上限");
        }
        let parsed = parse_record(
            row_index,
            &record,
            &header_index,
            &mapping,
            options,
            &mut timezone_required,
        )?;
        rows.push(parsed);
    }
    Ok(ParsedCsv {
        headers,
        mapping,
        mapping_auto,
        timezone_required,
        rows,
    })
}

fn resolve_mapping(headers: &[String], options: &ImportOptions) -> Result<(ColumnMapping, bool)> {
    if let Some(manual) = options.mapping.clone() {
        let mut mapping = manual;
        if mapping.version.is_empty() {
            mapping.version = MAPPING_MANUAL.to_string();
        }
        bind_mapping_to_headers(&mut mapping, headers);
        return Ok((mapping, false));
    }
    if let Some(version) = options.mapping_version.as_deref() {
        if version == MAPPING_DASHBOARD_V1 {
            let mut mapping = builtin_dashboard_mapping();
            bind_mapping_to_headers(&mut mapping, headers);
            return Ok((mapping, false));
        }
        if version == MAPPING_TOKENS_V2 {
            let mut mapping = builtin_tokens_mapping();
            bind_mapping_to_headers(&mut mapping, headers);
            return Ok((mapping, false));
        }
        if version != MAPPING_MANUAL {
            bail!("MAPPING_VERSION_UNKNOWN:{version}");
        }
    }
    let dashboard_score = score_mapping(headers, &builtin_dashboard_mapping());
    let tokens_score = score_mapping(headers, &builtin_tokens_mapping());
    if has_tokens_v2_signature(headers)
        && tokens_score >= AUTO_MAPPING_MIN_SCORE
        && tokens_score >= dashboard_score
    {
        let mut mapping = builtin_tokens_mapping();
        bind_mapping_to_headers(&mut mapping, headers);
        mapping.version = MAPPING_TOKENS_V2.to_string();
        return Ok((mapping, true));
    }
    if dashboard_score >= AUTO_MAPPING_MIN_SCORE && dashboard_score >= tokens_score {
        let mut mapping = builtin_dashboard_mapping();
        bind_mapping_to_headers(&mut mapping, headers);
        mapping.version = MAPPING_DASHBOARD_V1.to_string();
        return Ok((mapping, true));
    }
    if tokens_score >= AUTO_MAPPING_MIN_SCORE {
        let mut mapping = builtin_tokens_mapping();
        bind_mapping_to_headers(&mut mapping, headers);
        mapping.version = MAPPING_TOKENS_V2.to_string();
        return Ok((mapping, true));
    }
    let mut guessed = guess_mapping(headers);
    guessed.version = MAPPING_MANUAL.to_string();
    Ok((guessed, true))
}

fn bind_mapping_to_headers(mapping: &mut ColumnMapping, headers: &[String]) {
    mapping.occurred_at = resolve_header(headers, mapping.occurred_at.as_deref(), DATE_ALIASES);
    mapping.model = resolve_header(headers, mapping.model.as_deref(), MODEL_ALIASES);
    mapping.kind = resolve_header(headers, mapping.kind.as_deref(), KIND_ALIASES);
    mapping.max_mode = resolve_header(headers, mapping.max_mode.as_deref(), MAX_MODE_ALIASES);
    mapping.input_with_cache_write = resolve_header(
        headers,
        mapping.input_with_cache_write.as_deref(),
        INPUT_WITH_CACHE_WRITE_ALIASES,
    );
    mapping.input_without_cache_write = resolve_header(
        headers,
        mapping.input_without_cache_write.as_deref(),
        INPUT_WITHOUT_CACHE_WRITE_ALIASES,
    );
    mapping.cache_read = resolve_header(headers, mapping.cache_read.as_deref(), CACHE_READ_ALIASES);
    mapping.cache_write = resolve_header(headers, mapping.cache_write.as_deref(), CACHE_WRITE_ALIASES);
    mapping.input_tokens = resolve_header(headers, mapping.input_tokens.as_deref(), INPUT_TOKEN_ALIASES);
    mapping.output_tokens =
        resolve_header(headers, mapping.output_tokens.as_deref(), OUTPUT_TOKEN_ALIASES);
    mapping.total_tokens = resolve_header(headers, mapping.total_tokens.as_deref(), TOTAL_TOKEN_ALIASES);
    mapping.cost = resolve_header(headers, mapping.cost.as_deref(), COST_ALIASES);
    mapping.session_id = resolve_header(headers, mapping.session_id.as_deref(), SESSION_ALIASES);
    mapping.row_id = resolve_header(headers, mapping.row_id.as_deref(), ROW_ID_ALIASES);
    mapping.user = resolve_header(headers, mapping.user.as_deref(), USER_ALIASES);
}

fn resolve_header(headers: &[String], preferred: Option<&str>, aliases: &[&str]) -> Option<String> {
    if let Some(name) = preferred {
        if let Some(found) = find_header(headers, name) {
            return Some(found);
        }
    }
    for alias in aliases {
        if let Some(found) = find_header(headers, alias) {
            return Some(found);
        }
    }
    None
}

fn find_header(headers: &[String], wanted: &str) -> Option<String> {
    let needle = normalize_header(wanted);
    headers
        .iter()
        .find(|header| normalize_header(header) == needle)
        .cloned()
}

fn has_tokens_v2_signature(headers: &[String]) -> bool {
    let has_input_tokens = find_header(headers, "inputTokens").is_some();
    let has_cache_write = find_header(headers, "cacheWriteTokens").is_some();
    let has_cents = find_header(headers, "totalCents").is_some();
    has_input_tokens && (has_cache_write || has_cents)
}

fn score_mapping(headers: &[String], mapping: &ColumnMapping) -> i64 {
    let preferred_score = score_preferred_mapping(headers, mapping);
    let mut bound = mapping.clone();
    bind_mapping_to_headers(&mut bound, headers);
    preferred_score.saturating_mul(PREFERRED_HEADER_WEIGHT) + score_bound_mapping(&bound)
}

fn score_preferred_mapping(headers: &[String], mapping: &ColumnMapping) -> i64 {
    let mut score = 0;
    score += preferred_header_score(headers, mapping.occurred_at.as_deref(), 2);
    score += preferred_header_score(headers, mapping.model.as_deref(), 1);
    score += preferred_header_score(headers, mapping.kind.as_deref(), 1);
    score += preferred_header_score(headers, mapping.max_mode.as_deref(), 2);
    score += preferred_header_score(headers, mapping.input_with_cache_write.as_deref(), 2);
    score += preferred_header_score(headers, mapping.input_without_cache_write.as_deref(), 1);
    score += preferred_header_score(headers, mapping.cache_read.as_deref(), 1);
    score += preferred_header_score(headers, mapping.cache_write.as_deref(), 2);
    score += preferred_header_score(headers, mapping.input_tokens.as_deref(), 2);
    score += preferred_header_score(headers, mapping.output_tokens.as_deref(), 1);
    score += preferred_header_score(headers, mapping.total_tokens.as_deref(), 1);
    score += preferred_header_score(headers, mapping.cost.as_deref(), 2);
    score += preferred_header_score(headers, mapping.session_id.as_deref(), 1);
    score
}

fn preferred_header_score(headers: &[String], preferred: Option<&str>, weight: i64) -> i64 {
    match preferred {
        Some(name) if find_header(headers, name).is_some() => weight,
        _ => 0,
    }
}

fn score_bound_mapping(bound: &ColumnMapping) -> i64 {
    let mut score = 0;
    if bound.occurred_at.is_some() {
        score += 2;
    }
    if bound.model.is_some() {
        score += 1;
    }
    if bound.kind.is_some() {
        score += 1;
    }
    if bound.cost.is_some() {
        score += 1;
    }
    if bound.cache_read.is_some() {
        score += 1;
    }
    if bound.cache_write.is_some() {
        score += 1;
    }
    if bound.output_tokens.is_some() {
        score += 1;
    }
    if bound.input_with_cache_write.is_some() || bound.input_tokens.is_some() {
        score += 2;
    }
    score
}

fn guess_mapping(headers: &[String]) -> ColumnMapping {
    let mut mapping = ColumnMapping {
        version: MAPPING_MANUAL.to_string(),
        ..ColumnMapping::default()
    };
    bind_mapping_to_headers(&mut mapping, headers);
    mapping
}

const DATE_ALIASES: &[&str] = &[
    "Date",
    "Timestamp",
    "Time",
    "datetime",
    "date",
    "timestamp",
    "createdAt",
    "created_at",
];
const MODEL_ALIASES: &[&str] = &["Model", "model", "modelName"];
const KIND_ALIASES: &[&str] = &["Kind", "kind", "Type", "type", "Usage Type"];
const MAX_MODE_ALIASES: &[&str] = &["Max Mode", "MaxMode", "max_mode", "maxMode"];
const INPUT_WITH_CACHE_WRITE_ALIASES: &[&str] = &[
    "Input (w/ Cache Write)",
    "Input (w/ Cache Write) Tokens",
    "inputWithCacheWrite",
];
const INPUT_WITHOUT_CACHE_WRITE_ALIASES: &[&str] = &[
    "Input (w/o Cache Write)",
    "Input (w/o Cache Write) Tokens",
    "inputWithoutCacheWrite",
];
const CACHE_READ_ALIASES: &[&str] = &[
    "Cache Read",
    "Cache Read Tokens",
    "cacheReadTokens",
    "cache_read_tokens",
    "Cache Read Input Tokens",
];
const CACHE_WRITE_ALIASES: &[&str] = &[
    "Cache Write",
    "Cache Write Tokens",
    "cacheWriteTokens",
    "cache_write_tokens",
];
const INPUT_TOKEN_ALIASES: &[&str] = &[
    "inputTokens",
    "Input Tokens",
    "input_tokens",
    "Input",
];
const OUTPUT_TOKEN_ALIASES: &[&str] = &[
    "Output Tokens",
    "outputTokens",
    "output_tokens",
    "Output",
];
const TOTAL_TOKEN_ALIASES: &[&str] = &["Total Tokens", "totalTokens", "total_tokens", "Total"];
const COST_ALIASES: &[&str] = &[
    "Cost",
    "cost",
    "Cost to you",
    "totalCents",
    "total_cents",
    "Amount",
];
const SESSION_ALIASES: &[&str] = &[
    "Conversation ID",
    "Conversation Id",
    "conversationId",
    "conversation_id",
    "Session ID",
    "Session Id",
    "sessionId",
    "session_id",
];
const ROW_ID_ALIASES: &[&str] = &[
    "Request ID",
    "Request Id",
    "requestId",
    "request_id",
    "Usage ID",
    "usageId",
    "id",
    "ID",
];
const USER_ALIASES: &[&str] = &["User", "user", "Email", "email"];

fn parse_record(
    row_index: i64,
    record: &csv::StringRecord,
    header_index: &HashMap<String, usize>,
    mapping: &ColumnMapping,
    options: &ImportOptions,
    timezone_required: &mut bool,
) -> Result<ParsedRow> {
    let mut issues = Vec::new();
    let occurred_raw = cell(record, header_index, mapping.occurred_at.as_deref());
    let time = parse_occurred_at(occurred_raw.as_deref(), options, timezone_required);
    if let Some(issue) = time.issue.clone() {
        issues.push(issue);
    }
    let cost_header = mapping.cost.clone().unwrap_or_default();
    let cost_micros = match parse_cost_micros(
        cell(record, header_index, mapping.cost.as_deref()).as_deref(),
        options.cost_unit,
        &cost_header,
    ) {
        Ok(value) => value,
        Err(err) => {
            issues.push(err.to_string());
            None
        }
    };
    let session_external_id = cell(record, header_index, mapping.session_id.as_deref())
        .and_then(|value| nonempty(value));
    let stable_row_id =
        cell(record, header_index, mapping.row_id.as_deref()).and_then(|value| nonempty(value));
    let kind = cell(record, header_index, mapping.kind.as_deref()).and_then(nonempty);
    let billing_basis = options
        .billing_basis
        .clone()
        .filter(|value| value != "from_kind" && value != "auto")
        .or_else(|| kind.clone());
    let mut row = ParsedRow {
        row_index,
        stable_row_id,
        fingerprint: String::new(),
        occurred_raw,
        occurred_utc: time.utc,
        time_basis: time.basis,
        timezone: time.timezone,
        timezone_issue: time.issue,
        model: cell(record, header_index, mapping.model.as_deref()).and_then(nonempty),
        kind,
        max_mode: cell(record, header_index, mapping.max_mode.as_deref()).and_then(nonempty),
        input_with_cache_write: parse_token_cell(
            record,
            header_index,
            mapping.input_with_cache_write.as_deref(),
            &mut issues,
        ),
        input_without_cache_write: parse_token_cell(
            record,
            header_index,
            mapping.input_without_cache_write.as_deref(),
            &mut issues,
        ),
        cache_read: parse_token_cell(
            record,
            header_index,
            mapping.cache_read.as_deref(),
            &mut issues,
        ),
        cache_write: parse_token_cell(
            record,
            header_index,
            mapping.cache_write.as_deref(),
            &mut issues,
        ),
        input_tokens: parse_token_cell(
            record,
            header_index,
            mapping.input_tokens.as_deref(),
            &mut issues,
        ),
        output_tokens: parse_token_cell(
            record,
            header_index,
            mapping.output_tokens.as_deref(),
            &mut issues,
        ),
        total_tokens: parse_token_cell(
            record,
            header_index,
            mapping.total_tokens.as_deref(),
            &mut issues,
        ),
        cost_micros,
        billing_basis,
        session_external_id,
        parse_issues: issues,
    };
    row.fingerprint = fingerprint_row(&row);
    Ok(row)
}

fn parse_token_cell(
    record: &csv::StringRecord,
    header_index: &HashMap<String, usize>,
    column: Option<&str>,
    issues: &mut Vec<String>,
) -> Option<i64> {
    match parse_token_value(cell(record, header_index, column).as_deref()) {
        Ok(value) => value,
        Err(err) => {
            issues.push(err.to_string());
            None
        }
    }
}

struct TimeParse {
    utc: Option<String>,
    basis: String,
    timezone: Option<String>,
    issue: Option<String>,
}

fn parse_occurred_at(
    raw: Option<&str>,
    options: &ImportOptions,
    timezone_required: &mut bool,
) -> TimeParse {
    let Some(raw) = raw.map(str::trim).filter(|value| !value.is_empty()) else {
        return TimeParse {
            utc: None,
            basis: "missing".to_string(),
            timezone: options.timezone.clone(),
            issue: Some("MISSING_TIMESTAMP".to_string()),
        };
    };
    if let Some(utc) = parse_explicit_utc(raw) {
        return TimeParse {
            utc: Some(utc),
            basis: "explicit_offset".to_string(),
            timezone: options.timezone.clone(),
            issue: None,
        };
    }
    *timezone_required = true;
    let Some(tz_name) = options.timezone.as_deref() else {
        return TimeParse {
            utc: None,
            basis: "timezone_required".to_string(),
            timezone: None,
            issue: Some("TIMEZONE_REQUIRED".to_string()),
        };
    };
    let tz = match parse_timezone(tz_name) {
        Ok(tz) => tz,
        Err(err) => {
            return TimeParse {
                utc: None,
                basis: "timezone_invalid".to_string(),
                timezone: Some(tz_name.to_string()),
                issue: Some(err.to_string()),
            };
        }
    };
    match parse_naive_datetime(raw) {
        Some(naive) => convert_local_datetime(naive, tz, tz_name, options.dst_policy),
        None => TimeParse {
            utc: None,
            basis: "unparsed".to_string(),
            timezone: Some(tz_name.to_string()),
            issue: Some("TIMESTAMP_UNPARSED".to_string()),
        },
    }
}

fn convert_local_datetime(
    naive: NaiveDateTime,
    tz: Tz,
    tz_name: &str,
    policy: DstPolicy,
) -> TimeParse {
    match tz.from_local_datetime(&naive) {
        LocalResult::Single(dt) => TimeParse {
            utc: Some(dt.with_timezone(&Utc).to_rfc3339_opts(SecondsFormat::Millis, true)),
            basis: "zoned_local".to_string(),
            timezone: Some(tz_name.to_string()),
            issue: None,
        },
        LocalResult::Ambiguous(earlier, later) => {
            if policy == DstPolicy::Reject {
                return TimeParse {
                    utc: None,
                    basis: "dst_ambiguous".to_string(),
                    timezone: Some(tz_name.to_string()),
                    issue: Some("DST_AMBIGUOUS".to_string()),
                };
            }
            let chosen = if policy == DstPolicy::Earlier {
                earlier
            } else {
                later
            };
            TimeParse {
                utc: Some(
                    chosen
                        .with_timezone(&Utc)
                        .to_rfc3339_opts(SecondsFormat::Millis, true),
                ),
                basis: "zoned_local_dst".to_string(),
                timezone: Some(tz_name.to_string()),
                issue: None,
            }
        }
        LocalResult::None => TimeParse {
            utc: None,
            basis: "dst_gap".to_string(),
            timezone: Some(tz_name.to_string()),
            issue: Some("DST_GAP".to_string()),
        },
    }
}

fn parse_explicit_utc(raw: &str) -> Option<String> {
    if let Ok(dt) = DateTime::parse_from_rfc3339(raw) {
        return Some(dt.with_timezone(&Utc).to_rfc3339_opts(SecondsFormat::Millis, true));
    }
    let candidates = [
        "%Y-%m-%dT%H:%M:%S%.fZ",
        "%Y-%m-%dT%H:%M:%SZ",
        "%Y-%m-%d %H:%M:%S%.fZ",
        "%Y-%m-%d %H:%M:%SZ",
    ];
    for fmt in candidates {
        if let Ok(naive) = NaiveDateTime::parse_from_str(raw, fmt) {
            return Some(
                DateTime::<Utc>::from_naive_utc_and_offset(naive, Utc)
                    .to_rfc3339_opts(SecondsFormat::Millis, true),
            );
        }
    }
    None
}

fn parse_naive_datetime(raw: &str) -> Option<NaiveDateTime> {
    let formats = [
        "%Y-%m-%dT%H:%M:%S%.f",
        "%Y-%m-%dT%H:%M:%S",
        "%Y-%m-%d %H:%M:%S%.f",
        "%Y-%m-%d %H:%M:%S",
        "%Y/%m/%d %H:%M:%S",
        "%m/%d/%Y %H:%M:%S",
        "%Y-%m-%d %H:%M",
        "%Y-%m-%dT%H:%M",
    ];
    for fmt in formats {
        if let Ok(naive) = NaiveDateTime::parse_from_str(raw, fmt) {
            return Some(naive);
        }
    }
    if let Ok(date) = NaiveDate::parse_from_str(raw, "%Y-%m-%d") {
        return Some(NaiveDateTime::new(date, NaiveTime::from_hms_opt(0, 0, 0)?));
    }
    if let Ok(date) = NaiveDate::parse_from_str(raw, "%m/%d/%Y") {
        return Some(NaiveDateTime::new(date, NaiveTime::from_hms_opt(0, 0, 0)?));
    }
    None
}

fn parse_token_value(raw: Option<&str>) -> Result<Option<i64>> {
    let Some(raw) = raw.map(str::trim).filter(|value| !value.is_empty()) else {
        return Ok(None);
    };
    let cleaned = raw.replace(',', "").replace('_', "");
    if cleaned.contains('.') {
        bail!("TOKEN_NOT_INTEGER:{raw}");
    }
    let value: i64 = cleaned
        .parse()
        .map_err(|_| anyhow!("TOKEN_INVALID:{raw}"))?;
    if value < 0 {
        bail!("TOKEN_NEGATIVE:{raw}");
    }
    Ok(Some(value))
}

fn parse_cost_micros(raw: Option<&str>, unit: CostUnit, header: &str) -> Result<Option<i64>> {
    let Some(raw) = raw.map(str::trim).filter(|value| !value.is_empty()) else {
        return Ok(None);
    };
    let mut text = raw.to_string();
    let mut negative = false;
    if text.starts_with('(') && text.ends_with(')') {
        negative = true;
        text = text[1..text.len() - 1].trim().to_string();
    }
    if text.starts_with('-') {
        negative = true;
        text = text[1..].trim().to_string();
    }
    for prefix in ["$", "US$", "USD", "usd", "￥", "¥"] {
        if let Some(stripped) = text.strip_prefix(prefix) {
            text = stripped.trim().to_string();
        }
    }
    text = text.replace(',', "").replace(' ', "");
    if text.is_empty() {
        return Ok(None);
    }
    let header_norm = normalize_header(header);
    let resolved = match unit {
        CostUnit::Usd => CostUnit::Usd,
        CostUnit::Cents => CostUnit::Cents,
        CostUnit::Auto => {
            if header_norm.contains("cent") {
                CostUnit::Cents
            } else {
                CostUnit::Usd
            }
        }
    };
    let micros = if resolved == CostUnit::Cents {
        let cents: i64 = if text.contains('.') {
            let dollars_as_cents = parse_decimal_to_scaled(&text, 0)?;
            dollars_as_cents
        } else {
            text.parse()
                .map_err(|_| anyhow!("COST_INVALID:{raw}"))?
        };
        cents.saturating_mul(10_000)
    } else {
        parse_decimal_to_scaled(&text, 6)?
    };
    Ok(Some(if negative { -micros } else { micros }))
}

fn parse_decimal_to_scaled(text: &str, scale: u32) -> Result<i64> {
    let negative = text.starts_with('-');
    let unsigned = text.trim_start_matches('-');
    let mut parts = unsigned.split('.');
    let whole = parts.next().unwrap_or("0");
    let frac = parts.next().unwrap_or("");
    if parts.next().is_some() {
        bail!("COST_INVALID:{text}");
    }
    if !whole.chars().all(|ch| ch.is_ascii_digit()) || !frac.chars().all(|ch| ch.is_ascii_digit()) {
        bail!("COST_INVALID:{text}");
    }
    let whole_value: i64 = if whole.is_empty() {
        0
    } else {
        whole.parse().map_err(|_| anyhow!("COST_INVALID:{text}"))?
    };
    let factor = 10_i64.pow(scale);
    let mut frac_value = 0_i64;
    if scale > 0 {
        let mut digits = frac.chars().take(scale as usize).collect::<String>();
        while digits.len() < scale as usize {
            digits.push('0');
        }
        if !digits.is_empty() {
            frac_value = digits.parse().unwrap_or(0);
        }
    }
    let scaled = whole_value
        .checked_mul(factor)
        .and_then(|value| value.checked_add(frac_value))
        .ok_or_else(|| anyhow!("COST_OVERFLOW:{text}"))?;
    Ok(if negative { -scaled } else { scaled })
}

fn fingerprint_row(row: &ParsedRow) -> String {
    let material = format!(
        "{}|{}|{}|{}|{}|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}",
        row.occurred_utc.as_deref().unwrap_or(""),
        row.occurred_raw.as_deref().unwrap_or(""),
        row.model.as_deref().unwrap_or(""),
        row.kind.as_deref().unwrap_or(""),
        row.max_mode.as_deref().unwrap_or(""),
        row.input_with_cache_write,
        row.input_without_cache_write,
        row.cache_read,
        row.cache_write,
        row.input_tokens,
        row.output_tokens,
        row.total_tokens,
        row.cost_micros
    );
    sha256_hex(material.as_bytes())
}

fn import_bytes(
    db: &mut Connection,
    alias: &str,
    digest: &str,
    bytes: &[u8],
    options: &ImportOptions,
) -> Result<Value> {
    let preview = build_preview(db, alias, digest, bytes, options)?;
    if preview.duplicate_file {
        bail!("DUPLICATE_FILE:相同文件哈希的账单批次仍有效，已阻止重复导入");
    }
    if preview.timezone_required && options.timezone.is_none() {
        bail!("TIMEZONE_REQUIRED:账单时间缺少时区或偏移，必须明确指定时区");
    }
    if preview.dst_issue_count > 0 && options.dst_policy == DstPolicy::Reject {
        bail!("DST_UNRESOLVED:存在夏令时缺口或重叠的本地时间，需选择处理策略");
    }
    if !preview.can_import {
        bail!(
            "IMPORT_BLOCKED:{}",
            preview.block_reasons.join("；")
        );
    }
    let needs_confirm = preview.same_value_conflict_count > 0 || preview.cross_batch_overlap_count > 0;
    if needs_confirm && !options.confirm_conflicts {
        bail!("CONFLICT_PREVIEW_REQUIRED:存在同值冲突或跨批重叠，需确认后导入");
    }
    let parsed = parse_csv_bytes(bytes, options)?;
    let existing_fingerprints = load_active_fingerprints(db)?;
    let existing_stable = load_active_stable_ids(db)?;
    let tx = db.transaction()?;
    let batch_id = format!("bill_{}", Uuid::new_v4());
    let imported_utc = utc_now();
    let mut imported_rows = 0_i64;
    let mut linked_count = 0_i64;
    let mut skipped_stable = 0_i64;
    let mut skipped_overlap = 0_i64;
    tx.execute(
        "INSERT INTO billing_batches (
            id, digest, file_alias, mapping_version, timezone, cost_unit, token_unit, billing_basis,
            imported_utc, row_count, linked_count, unlinked_count, conflict_count, overlap_count,
            missing_id_count, revoked
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 0, 0, 0, ?10, ?11, ?12, 0)",
        params![
            batch_id,
            digest,
            alias,
            parsed.mapping.version,
            options.timezone,
            cost_unit_label(options.cost_unit),
            "tokens",
            options
                .billing_basis
                .clone()
                .unwrap_or_else(|| "from_kind".to_string()),
            imported_utc,
            preview.same_value_conflict_count,
            preview.cross_batch_overlap_count,
            preview.missing_id_count
        ],
    )?;
    let mut same_value_counts: HashMap<String, i64> = HashMap::new();
    for row in &parsed.rows {
        if row.stable_row_id.is_none() {
            *same_value_counts.entry(row.fingerprint.clone()).or_insert(0) += 1;
        }
    }
    for row in &parsed.rows {
        if let Some(stable) = row.stable_row_id.as_ref() {
            if existing_stable.contains(stable) {
                skipped_stable += 1;
                continue;
            }
        } else if options.overlap_policy == OverlapPolicy::SkipFingerprintMatches
            && existing_fingerprints.contains(&row.fingerprint)
        {
            skipped_overlap += 1;
            continue;
        }
        if row.occurred_utc.is_none() && row.timezone_issue.is_some() {
            bail!("IMPORT_BLOCKED:存在无法落地的时间字段");
        }
        let linked_session_id = resolve_exact_session(&tx, row.session_external_id.as_deref())?;
        let link_level = if linked_session_id.is_some() {
            linked_count += 1;
            "exact"
        } else {
            "unlinked"
        };
        let same_value_group = if row.stable_row_id.is_none()
            && same_value_counts.get(&row.fingerprint).copied().unwrap_or(0) > 1
        {
            Some(row.fingerprint.clone())
        } else {
            None
        };
        tx.execute(
            "INSERT INTO billing_rows (
                id, batch_id, row_index, stable_row_id, fingerprint, occurred_utc, occurred_raw,
                time_basis, timezone, model, kind, max_mode, input_with_cache_write,
                input_without_cache_write, cache_read, cache_write, input_tokens, output_tokens,
                total_tokens, cost_micros, cost_currency, billing_basis, session_external_id,
                linked_session_id, link_level, same_value_group
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23, ?24, ?25, ?26)",
            params![
                format!("brow_{}", Uuid::new_v4()),
                batch_id,
                row.row_index,
                row.stable_row_id,
                row.fingerprint,
                row.occurred_utc,
                row.occurred_raw,
                row.time_basis,
                row.timezone,
                row.model,
                row.kind,
                row.max_mode,
                row.input_with_cache_write,
                row.input_without_cache_write,
                row.cache_read,
                row.cache_write,
                row.input_tokens,
                row.output_tokens,
                row.total_tokens,
                row.cost_micros,
                COST_CURRENCY_USD,
                row.billing_basis,
                row.session_external_id,
                linked_session_id,
                link_level,
                same_value_group
            ],
        )?;
        imported_rows += 1;
    }
    let unlinked_count = imported_rows - linked_count;
    tx.execute(
        "UPDATE billing_batches
         SET row_count = ?1, linked_count = ?2, unlinked_count = ?3
         WHERE id = ?4",
        params![imported_rows, linked_count, unlinked_count, batch_id],
    )?;
    tx.commit()?;
    Ok(json!({
        "imported": true,
        "batchId": batch_id,
        "digest": digest,
        "fileAlias": alias,
        "mappingVersion": parsed.mapping.version,
        "rowCount": imported_rows,
        "linkedCount": linked_count,
        "unlinkedCount": unlinked_count,
        "skippedStableIdCount": skipped_stable,
        "skippedOverlapCount": skipped_overlap,
        "conflictCount": preview.same_value_conflict_count,
        "overlapCount": preview.cross_batch_overlap_count,
        "independentView": true,
        "pollutesMainUsage": false
    }))
}

fn revoke_batch(db: &mut Connection, batch_id: &str) -> Result<Value> {
    let exists: Option<(i64, i64)> = db
        .query_row(
            "SELECT revoked, row_count FROM billing_batches WHERE id = ?1",
            params![batch_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let Some((revoked, row_count)) = exists else {
        bail!("BATCH_NOT_FOUND");
    };
    if revoked == 1 {
        bail!("BATCH_ALREADY_REVOKED");
    }
    let tx = db.transaction()?;
    tx.execute("DELETE FROM billing_rows WHERE batch_id = ?1", params![batch_id])?;
    tx.execute(
        "UPDATE billing_batches SET revoked = 1, revoked_utc = ?1, row_count = 0, linked_count = 0, unlinked_count = 0 WHERE id = ?2",
        params![utc_now(), batch_id],
    )?;
    tx.commit()?;
    Ok(json!({
        "revoked": true,
        "batchId": batch_id,
        "removedRowCount": row_count
    }))
}

fn resolve_exact_session(db: &Connection, session_external_id: Option<&str>) -> Result<Option<String>> {
    let Some(external) = session_external_id.map(str::trim).filter(|value| !value.is_empty()) else {
        return Ok(None);
    };
    if !table_exists(db, "sessions")? {
        return Ok(None);
    }
    let mut stmt = db.prepare(
        "SELECT s.id
         FROM sessions s
         JOIN sources src ON src.id = s.source_id
         WHERE src.agent = 'cursor' AND (s.external_id = ?1 OR s.id = ?1)",
    )?;
    let ids = stmt.query_map(params![external], |row| row.get::<_, String>(0))?;
    let mut matches = Vec::new();
    for id in ids {
        matches.push(id?);
    }
    if matches.len() == 1 {
        return Ok(Some(matches.remove(0)));
    }
    Ok(None)
}

fn table_exists(db: &Connection, name: &str) -> Result<bool> {
    let found: Option<String> = db
        .query_row(
            "SELECT name FROM sqlite_master WHERE type = 'table' AND name = ?1",
            params![name],
            |row| row.get(0),
        )
        .optional()?;
    Ok(found.is_some())
}

fn find_active_batch_by_digest(db: &Connection, digest: &str) -> Result<Option<String>> {
    db.query_row(
        "SELECT id FROM billing_batches WHERE digest = ?1 AND revoked = 0 LIMIT 1",
        params![digest],
        |row| row.get(0),
    )
    .optional()
    .map_err(Into::into)
}

fn load_active_fingerprints(db: &Connection) -> Result<HashSet<String>> {
    let mut stmt = db.prepare(
        "SELECT r.fingerprint
         FROM billing_rows r
         JOIN billing_batches b ON b.id = r.batch_id
         WHERE b.revoked = 0 AND r.stable_row_id IS NULL",
    )?;
    let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
    let mut set = HashSet::new();
    for row in rows {
        set.insert(row?);
    }
    Ok(set)
}

fn load_active_stable_ids(db: &Connection) -> Result<HashSet<String>> {
    let mut stmt = db.prepare(
        "SELECT r.stable_row_id
         FROM billing_rows r
         JOIN billing_batches b ON b.id = r.batch_id
         WHERE b.revoked = 0 AND r.stable_row_id IS NOT NULL",
    )?;
    let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
    let mut set = HashSet::new();
    for row in rows {
        set.insert(row?);
    }
    Ok(set)
}

fn query_totals(db: &Connection) -> Result<Value> {
    db.query_row(
        "SELECT
            COUNT(*),
            SUM(CASE WHEN r.link_level = 'exact' THEN 1 ELSE 0 END),
            SUM(CASE WHEN r.link_level != 'exact' THEN 1 ELSE 0 END),
            SUM(r.input_tokens),
            SUM(r.output_tokens),
            SUM(r.cache_read),
            SUM(r.cache_write),
            SUM(r.input_with_cache_write),
            SUM(r.input_without_cache_write),
            SUM(r.total_tokens),
            SUM(r.cost_micros),
            SUM(CASE WHEN r.input_tokens IS NULL THEN 1 ELSE 0 END),
            SUM(CASE WHEN r.cost_micros IS NULL THEN 1 ELSE 0 END)
         FROM billing_rows r
         JOIN billing_batches b ON b.id = r.batch_id
         WHERE b.revoked = 0",
        [],
        |row| {
            let row_count: i64 = row.get(0)?;
            Ok(json!({
                "rowCount": row_count,
                "linkedCount": row.get::<_, Option<i64>>(1)?.unwrap_or(0),
                "unlinkedCount": row.get::<_, Option<i64>>(2)?.unwrap_or(0),
                "inputTokens": opt_i64_json(row.get(3)?),
                "outputTokens": opt_i64_json(row.get(4)?),
                "cacheRead": opt_i64_json(row.get(5)?),
                "cacheWrite": opt_i64_json(row.get(6)?),
                "inputWithCacheWrite": opt_i64_json(row.get(7)?),
                "inputWithoutCacheWrite": opt_i64_json(row.get(8)?),
                "totalTokens": opt_i64_json(row.get(9)?),
                "costUsd": cost_micros_to_usd_json(row.get(10)?),
                "unknownInputCount": row.get::<_, Option<i64>>(11)?.unwrap_or(0),
                "unknownCostCount": row.get::<_, Option<i64>>(12)?.unwrap_or(0)
            }))
        },
    )
    .map_err(Into::into)
}

fn query_group(db: &Connection, column: &str) -> Result<Value> {
    let sql = format!(
        "SELECT COALESCE(r.{column}, '—') AS grp,
                COUNT(*),
                SUM(r.output_tokens),
                SUM(r.cache_read),
                SUM(r.cost_micros)
         FROM billing_rows r
         JOIN billing_batches b ON b.id = r.batch_id
         WHERE b.revoked = 0
         GROUP BY grp
         ORDER BY COUNT(*) DESC, grp ASC"
    );
    let mut stmt = db.prepare(&sql)?;
    let rows = stmt.query_map([], |row| {
        Ok(json!({
            "key": row.get::<_, String>(0)?,
            "rowCount": row.get::<_, i64>(1)?,
            "outputTokens": opt_i64_json(row.get(2)?),
            "cacheRead": opt_i64_json(row.get(3)?),
            "costUsd": cost_micros_to_usd_json(row.get(4)?)
        }))
    })?;
    let mut items = Vec::new();
    for row in rows {
        items.push(row?);
    }
    Ok(Value::Array(items))
}

fn load_active_rows(db: &Connection, limit: i64) -> Result<Vec<Value>> {
    let mut stmt = db.prepare(
        "SELECT r.id, r.batch_id, r.row_index, r.stable_row_id, r.occurred_utc, r.occurred_raw,
                r.time_basis, r.timezone, r.model, r.kind, r.max_mode, r.input_with_cache_write,
                r.input_without_cache_write, r.cache_read, r.cache_write, r.input_tokens,
                r.output_tokens, r.total_tokens, r.cost_micros, r.billing_basis,
                r.session_external_id, r.linked_session_id, r.link_level, r.same_value_group
         FROM billing_rows r
         JOIN billing_batches b ON b.id = r.batch_id
         WHERE b.revoked = 0
         ORDER BY COALESCE(r.occurred_utc, r.occurred_raw) DESC, r.row_index DESC
         LIMIT ?1",
    )?;
    let rows = stmt.query_map(params![limit], map_billing_row)?;
    let mut items = Vec::new();
    for row in rows {
        items.push(row?);
    }
    Ok(items)
}

fn load_batch_rows(db: &Connection, batch_id: &str, limit: i64) -> Result<Vec<Value>> {
    let mut stmt = db.prepare(
        "SELECT r.id, r.batch_id, r.row_index, r.stable_row_id, r.occurred_utc, r.occurred_raw,
                r.time_basis, r.timezone, r.model, r.kind, r.max_mode, r.input_with_cache_write,
                r.input_without_cache_write, r.cache_read, r.cache_write, r.input_tokens,
                r.output_tokens, r.total_tokens, r.cost_micros, r.billing_basis,
                r.session_external_id, r.linked_session_id, r.link_level, r.same_value_group
         FROM billing_rows r
         WHERE r.batch_id = ?1
         ORDER BY r.row_index ASC
         LIMIT ?2",
    )?;
    let rows = stmt.query_map(params![batch_id, limit], map_billing_row)?;
    let mut items = Vec::new();
    for row in rows {
        items.push(row?);
    }
    Ok(items)
}

fn map_billing_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Value> {
    Ok(json!({
        "id": row.get::<_, String>(0)?,
        "batchId": row.get::<_, String>(1)?,
        "rowIndex": row.get::<_, i64>(2)?,
        "stableRowId": row.get::<_, Option<String>>(3)?,
        "occurredUtc": row.get::<_, Option<String>>(4)?,
        "occurredRaw": row.get::<_, Option<String>>(5)?,
        "timeBasis": row.get::<_, String>(6)?,
        "timezone": row.get::<_, Option<String>>(7)?,
        "model": row.get::<_, Option<String>>(8)?,
        "kind": row.get::<_, Option<String>>(9)?,
        "maxMode": row.get::<_, Option<String>>(10)?,
        "inputWithCacheWrite": opt_i64_json(row.get(11)?),
        "inputWithoutCacheWrite": opt_i64_json(row.get(12)?),
        "cacheRead": opt_i64_json(row.get(13)?),
        "cacheWrite": opt_i64_json(row.get(14)?),
        "inputTokens": opt_i64_json(row.get(15)?),
        "outputTokens": opt_i64_json(row.get(16)?),
        "totalTokens": opt_i64_json(row.get(17)?),
        "costUsd": cost_micros_to_usd_json(row.get(18)?),
        "billingBasis": row.get::<_, Option<String>>(19)?,
        "sessionExternalId": row.get::<_, Option<String>>(20)?,
        "linkedSessionId": row.get::<_, Option<String>>(21)?,
        "linkLevel": row.get::<_, String>(22)?,
        "sameValueGroup": row.get::<_, Option<String>>(23)?
    }))
}

fn load_batch_json(db: &Connection, batch_id: &str) -> Result<Value> {
    db.query_row(
        "SELECT id, digest, file_alias, mapping_version, timezone, cost_unit, token_unit,
                billing_basis, imported_utc, row_count, linked_count, unlinked_count,
                conflict_count, overlap_count, missing_id_count, revoked, revoked_utc
         FROM billing_batches WHERE id = ?1",
        params![batch_id],
        |row| {
            Ok(json!({
                "id": row.get::<_, String>(0)?,
                "digest": row.get::<_, String>(1)?,
                "fileAlias": row.get::<_, String>(2)?,
                "mappingVersion": row.get::<_, String>(3)?,
                "timezone": row.get::<_, Option<String>>(4)?,
                "costUnit": row.get::<_, String>(5)?,
                "tokenUnit": row.get::<_, String>(6)?,
                "billingBasis": row.get::<_, String>(7)?,
                "importedUtc": row.get::<_, String>(8)?,
                "rowCount": row.get::<_, i64>(9)?,
                "linkedCount": row.get::<_, i64>(10)?,
                "unlinkedCount": row.get::<_, i64>(11)?,
                "conflictCount": row.get::<_, i64>(12)?,
                "overlapCount": row.get::<_, i64>(13)?,
                "missingIdCount": row.get::<_, i64>(14)?,
                "revoked": row.get::<_, i64>(15)? == 1,
                "revokedUtc": row.get::<_, Option<String>>(16)?
            }))
        },
    )
    .optional()?
    .ok_or_else(|| anyhow!("BATCH_NOT_FOUND"))
}

fn preview_to_json(report: &PreviewReport) -> Value {
    json!({
        "digest": report.digest,
        "fileAlias": report.file_alias,
        "headers": report.headers,
        "mappingVersion": report.mapping.version,
        "mappingAuto": report.mapping_auto,
        "mapping": mapping_to_json(&report.mapping),
        "timezoneRequired": report.timezone_required,
        "timezone": report.timezone,
        "costUnit": report.cost_unit,
        "tokenUnit": report.token_unit,
        "billingBasis": report.billing_basis,
        "duplicateFile": report.duplicate_file,
        "existingBatchId": report.existing_batch_id,
        "rowCount": report.row_count,
        "parsedCount": report.parsed_count,
        "issueCount": report.issue_count,
        "missingIdCount": report.missing_id_count,
        "sameValueConflictCount": report.same_value_conflict_count,
        "stableIdDuplicateCount": report.stable_id_duplicate_count,
        "crossBatchOverlapCount": report.cross_batch_overlap_count,
        "dstIssueCount": report.dst_issue_count,
        "linkedPreviewCount": report.linked_preview_count,
        "unlinkedPreviewCount": report.unlinked_preview_count,
        "canImport": report.can_import,
        "blockReasons": report.block_reasons,
        "sampleRows": report.sample_rows,
        "sameValueGroups": report.same_value_groups,
        "overlapSamples": report.overlap_samples,
        "independentView": true,
        "userColumnDetected": report.mapping.user.is_some(),
        "userColumnPersisted": false
    })
}

fn row_preview_json(row: &ParsedRow, linked_session_id: Option<&str>) -> Value {
    json!({
        "rowIndex": row.row_index,
        "stableRowId": row.stable_row_id,
        "occurredRaw": row.occurred_raw,
        "occurredUtc": row.occurred_utc,
        "timeBasis": row.time_basis,
        "timezoneIssue": row.timezone_issue,
        "model": row.model,
        "kind": row.kind,
        "maxMode": row.max_mode,
        "inputWithCacheWrite": opt_i64_json(row.input_with_cache_write),
        "inputWithoutCacheWrite": opt_i64_json(row.input_without_cache_write),
        "cacheRead": opt_i64_json(row.cache_read),
        "cacheWrite": opt_i64_json(row.cache_write),
        "inputTokens": opt_i64_json(row.input_tokens),
        "outputTokens": opt_i64_json(row.output_tokens),
        "totalTokens": opt_i64_json(row.total_tokens),
        "costUsd": cost_micros_to_usd_json(row.cost_micros),
        "billingBasis": row.billing_basis,
        "sessionExternalId": row.session_external_id,
        "linkLevel": if linked_session_id.is_some() { "exact" } else { "unlinked" },
        "linkedSessionId": linked_session_id,
        "parseIssues": row.parse_issues
    })
}

fn mapping_to_json(mapping: &ColumnMapping) -> Value {
    json!({
        "version": mapping.version,
        "occurredAt": mapping.occurred_at,
        "model": mapping.model,
        "kind": mapping.kind,
        "maxMode": mapping.max_mode,
        "inputWithCacheWrite": mapping.input_with_cache_write,
        "inputWithoutCacheWrite": mapping.input_without_cache_write,
        "cacheRead": mapping.cache_read,
        "cacheWrite": mapping.cache_write,
        "inputTokens": mapping.input_tokens,
        "outputTokens": mapping.output_tokens,
        "totalTokens": mapping.total_tokens,
        "cost": mapping.cost,
        "sessionId": mapping.session_id,
        "rowId": mapping.row_id,
        "userDetected": mapping.user.is_some()
    })
}

fn index_headers(headers: &[String]) -> HashMap<String, usize> {
    let mut map = HashMap::new();
    for (idx, header) in headers.iter().enumerate() {
        map.insert(normalize_header(header), idx);
        map.insert(header.clone(), idx);
    }
    map
}

fn cell(
    record: &csv::StringRecord,
    header_index: &HashMap<String, usize>,
    column: Option<&str>,
) -> Option<String> {
    let column = column?;
    let idx = header_index
        .get(column)
        .copied()
        .or_else(|| header_index.get(&normalize_header(column)).copied())?;
    record.get(idx).map(|value| value.to_string())
}

fn nonempty(value: String) -> Option<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn normalize_header(value: &str) -> String {
    value
        .trim()
        .trim_matches('"')
        .to_ascii_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn strip_bom(bytes: &[u8]) -> &[u8] {
    if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        &bytes[3..]
    } else {
        bytes
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

fn utc_now() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)
}

fn cost_unit_label(unit: CostUnit) -> &'static str {
    match unit {
        CostUnit::Auto => "auto",
        CostUnit::Usd => "usd",
        CostUnit::Cents => "cents",
    }
}

fn opt_i64_json(value: Option<i64>) -> Value {
    match value {
        Some(number) => json!(number.to_string()),
        None => Value::Null,
    }
}

fn cost_micros_to_usd_json(value: Option<i64>) -> Value {
    match value {
        Some(micros) => {
            let sign = if micros < 0 { "-" } else { "" };
            let abs = micros.abs();
            let whole = abs / MICROS_PER_USD;
            let frac = abs % MICROS_PER_USD;
            json!(format!("{sign}{whole}.{frac:06}"))
        }
        None => Value::Null,
    }
}

fn payload_str<'a>(payload: &'a Value, keys: &[&str]) -> Option<&'a str> {
    for key in keys {
        if let Some(value) = payload.get(*key).and_then(Value::as_str) {
            let trimmed = value.trim();
            if !trimmed.is_empty() {
                return Some(trimmed);
            }
        }
    }
    None
}

fn payload_bool(payload: &Value, keys: &[&str]) -> Option<bool> {
    for key in keys {
        if let Some(value) = payload.get(*key) {
            if let Some(flag) = value.as_bool() {
                return Some(flag);
            }
            if let Some(text) = value.as_str() {
                if text.eq_ignore_ascii_case("true") || text == "1" {
                    return Some(true);
                }
                if text.eq_ignore_ascii_case("false") || text == "0" {
                    return Some(false);
                }
            }
        }
    }
    None
}

fn payload_i64(payload: &Value, keys: &[&str]) -> Option<i64> {
    for key in keys {
        if let Some(value) = payload.get(*key) {
            if let Some(number) = value.as_i64() {
                return Some(number);
            }
            if let Some(text) = value.as_str() {
                if let Ok(number) = text.parse::<i64>() {
                    return Some(number);
                }
            }
        }
    }
    None
}

#[cfg(test)]
fn enable_for_test(db: &Connection) {
    ensure_schema(db).expect("schema");
    upsert_setting(db, MODULE_KEY_ENABLED, "1").expect("enable");
}

#[cfg(test)]
fn open_memory() -> Connection {
    crate::db::open(Path::new(":memory:")).expect("memory db")
}

#[cfg(test)]
fn default_options() -> ImportOptions {
    ImportOptions {
        timezone: None,
        mapping_version: None,
        mapping: None,
        cost_unit: CostUnit::Auto,
        token_unit: TokenUnit::Tokens,
        billing_basis: None,
        dst_policy: DstPolicy::Reject,
        confirm_conflicts: true,
        overlap_policy: OverlapPolicy::KeepAll,
    }
}

#[cfg(test)]
fn typical_cursor_csv() -> Vec<u8> {
    let mut bytes = vec![0xEF, 0xBB, 0xBF];
    bytes.extend_from_slice(
        br#"Date,Kind,Model,Max Mode,Input (w/ Cache Write),Input (w/o Cache Write),Cache Read,Output Tokens,Total Tokens,Cost
2026-12-01T10:00:00.000Z,Included,"claude-4.5-sonnet",No,"1,200",800,400,50,1250,$0.12
2026-12-01T11:00:00.000Z,On-Demand,gpt-5,Yes,300,300,0,20,320,$0.04
"#,
    );
    bytes
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::params;

    fn usage_fact_count(db: &Connection) -> i64 {
        db.query_row("SELECT COUNT(*) FROM usage_facts", [], |row| row.get(0))
            .unwrap_or(0)
    }

    fn insert_cursor_session(db: &Connection, external_id: &str, start_utc: &str) {
        db.execute(
            "INSERT INTO sources (id, agent, root_alias, adapter_version, capabilities_json, state, created_utc)
             VALUES ('src-cursor', 'cursor', 'Cursor 项目', 'test', '{}', 'active', '2026-12-01T00:00:00.000Z')",
            [],
        )
        .ok();
        db.execute(
            "INSERT INTO sessions (id, source_id, external_id, status, start_utc, time_basis)
             VALUES ('ses-cursor-1', 'src-cursor', ?1, 'unknown', ?2, 'source')",
            params![external_id, start_utc],
        )
        .expect("insert session");
    }

    #[test]
    fn typical_cursor_export_preview_and_import_keeps_cache_and_cost() {
        let mut db = open_memory();
        enable_for_test(&db);
        let bytes = typical_cursor_csv();
        let digest = sha256_hex(&bytes);
        let preview = build_preview(&db, "usage.csv", &digest, &bytes, &default_options()).expect("preview");
        assert_eq!(preview.mapping.version, MAPPING_DASHBOARD_V1);
        assert!(preview.mapping_auto);
        assert!(!preview.timezone_required);
        assert_eq!(preview.row_count, 2);
        assert_eq!(preview.missing_id_count, 2);
        assert_eq!(preview.unlinked_preview_count, 2);
        assert!(preview.can_import);
        let imported = import_bytes(&mut db, "usage.csv", &digest, &bytes, &default_options()).expect("import");
        assert_eq!(imported["rowCount"], 2);
        assert_eq!(imported["unlinkedCount"], 2);
        assert_eq!(imported["linkedCount"], 0);
        let cache_read: i64 = db
            .query_row(
                "SELECT cache_read FROM billing_rows WHERE row_index = 1",
                [],
                |row| row.get(0),
            )
            .expect("cache");
        assert_eq!(cache_read, 400);
        let cost: i64 = db
            .query_row(
                "SELECT cost_micros FROM billing_rows WHERE row_index = 1",
                [],
                |row| row.get(0),
            )
            .expect("cost");
        assert_eq!(cost, 120_000);
        let input_split: i64 = db
            .query_row(
                "SELECT input_with_cache_write FROM billing_rows WHERE row_index = 1",
                [],
                |row| row.get(0),
            )
            .expect("input");
        assert_eq!(input_split, 1200);
        assert_eq!(usage_fact_count(&db), 0);
    }

    #[test]
    fn duplicate_file_hash_is_rejected_until_revoke() {
        let mut db = open_memory();
        enable_for_test(&db);
        let bytes = typical_cursor_csv();
        let digest = sha256_hex(&bytes);
        import_bytes(&mut db, "usage.csv", &digest, &bytes, &default_options()).expect("first");
        let preview = build_preview(&db, "usage.csv", &digest, &bytes, &default_options()).expect("preview");
        assert!(preview.duplicate_file);
        assert!(!preview.can_import);
        let err = import_bytes(&mut db, "usage.csv", &digest, &bytes, &default_options()).unwrap_err();
        assert!(err.to_string().contains("DUPLICATE_FILE"));
        let batch_id: String = db
            .query_row(
                "SELECT id FROM billing_batches WHERE digest = ?1 AND revoked = 0",
                params![digest],
                |row| row.get(0),
            )
            .expect("batch");
        let revoked = revoke_batch(&mut db, &batch_id).expect("revoke");
        assert_eq!(revoked["removedRowCount"], 2);
        let remaining: i64 = db
            .query_row("SELECT COUNT(*) FROM billing_rows", [], |row| row.get(0))
            .expect("count");
        assert_eq!(remaining, 0);
        let again = import_bytes(&mut db, "usage.csv", &digest, &bytes, &default_options()).expect("reimport");
        assert_eq!(again["rowCount"], 2);
    }

    #[test]
    fn naive_timestamp_requires_explicit_timezone() {
        let db = open_memory();
        enable_for_test(&db);
        let csv = b"Date,Kind,Model,Max Mode,Input (w/ Cache Write),Input (w/o Cache Write),Cache Read,Output Tokens,Total Tokens,Cost\n2026-12-01 10:00:00,Included,claude-4.5-sonnet,No,10,10,0,1,11,$0.01\n";
        let digest = sha256_hex(csv);
        let preview = build_preview(&db, "naive.csv", &digest, csv, &default_options()).expect("preview");
        assert!(preview.timezone_required);
        assert!(!preview.can_import);
        assert!(preview
            .block_reasons
            .iter()
            .any(|reason| reason.contains("TIMEZONE_REQUIRED")));
        let mut options = default_options();
        options.timezone = Some("Asia/Shanghai".to_string());
        let ready = build_preview(&db, "naive.csv", &digest, csv, &options).expect("tz preview");
        assert!(ready.can_import);
        assert_eq!(
            ready.sample_rows[0]["occurredUtc"].as_str().unwrap(),
            "2026-12-01T02:00:00.000Z"
        );
    }

    #[test]
    fn missing_session_id_is_not_linked_by_time() {
        let mut db = open_memory();
        enable_for_test(&db);
        insert_cursor_session(&db, "conv-exact-1", "2026-12-01T10:00:00.000Z");
        let csv = b"Date,Kind,Model,Max Mode,Input (w/ Cache Write),Input (w/o Cache Write),Cache Read,Output Tokens,Total Tokens,Cost\n2026-12-01T10:00:00.000Z,Included,claude-4.5-sonnet,No,10,10,0,1,11,$0.01\n";
        let digest = sha256_hex(csv);
        let imported = import_bytes(&mut db, "noid.csv", &digest, csv, &default_options()).expect("import");
        assert_eq!(imported["linkedCount"], 0);
        assert_eq!(imported["unlinkedCount"], 1);
        let link: String = db
            .query_row("SELECT link_level FROM billing_rows", [], |row| row.get(0))
            .expect("link");
        assert_eq!(link, "unlinked");
        assert_eq!(usage_fact_count(&db), 0);
    }

    #[test]
    fn exact_session_id_links_only_on_exact_match() {
        let mut db = open_memory();
        enable_for_test(&db);
        insert_cursor_session(&db, "conv-exact-1", "2026-12-01T10:00:00.000Z");
        let csv = b"Date,Kind,Model,Conversation ID,Input (w/ Cache Write),Input (w/o Cache Write),Cache Read,Output Tokens,Total Tokens,Cost\n2026-12-01T10:00:00.000Z,Included,claude-4.5-sonnet,conv-exact-1,10,10,0,1,11,$0.01\n2026-12-01T10:00:00.000Z,Included,claude-4.5-sonnet,conv-other,10,10,0,1,11,$0.01\n";
        let digest = sha256_hex(csv);
        let imported = import_bytes(&mut db, "ids.csv", &digest, csv, &default_options()).expect("import");
        assert_eq!(imported["linkedCount"], 1);
        assert_eq!(imported["unlinkedCount"], 1);
    }

    #[test]
    fn same_value_rows_without_stable_id_are_previewed_and_kept() {
        let mut db = open_memory();
        enable_for_test(&db);
        let csv = b"Date,Kind,Model,Max Mode,Input (w/ Cache Write),Input (w/o Cache Write),Cache Read,Output Tokens,Total Tokens,Cost\n2026-12-01T10:00:00.000Z,Included,claude-4.5-sonnet,No,10,10,0,1,11,$0.01\n2026-12-01T10:00:00.000Z,Included,claude-4.5-sonnet,No,10,10,0,1,11,$0.01\n";
        let digest = sha256_hex(csv);
        let preview = build_preview(&db, "dup-rows.csv", &digest, csv, &default_options()).expect("preview");
        assert_eq!(preview.same_value_conflict_count, 2);
        let mut blocked = default_options();
        blocked.confirm_conflicts = false;
        let err = import_bytes(&mut db, "dup-rows.csv", &digest, csv, &blocked).unwrap_err();
        assert!(err.to_string().contains("CONFLICT_PREVIEW_REQUIRED"));
        let imported = import_bytes(&mut db, "dup-rows.csv", &digest, csv, &default_options()).expect("import");
        assert_eq!(imported["rowCount"], 2);
    }

    #[test]
    fn cross_batch_overlap_without_stable_id_requires_confirmation() {
        let mut db = open_memory();
        enable_for_test(&db);
        let first = b"Date,Kind,Model,Max Mode,Input (w/ Cache Write),Input (w/o Cache Write),Cache Read,Output Tokens,Total Tokens,Cost\n2026-12-01T10:00:00.000Z,Included,claude-4.5-sonnet,No,10,10,0,1,11,$0.01\n";
        let second = b"Date,Kind,Model,Max Mode,Input (w/ Cache Write),Input (w/o Cache Write),Cache Read,Output Tokens,Total Tokens,Cost\n2026-12-01T10:00:00.000Z,Included,claude-4.5-sonnet,No,10,10,0,1,11,$0.01\n2026-12-02T10:00:00.000Z,Included,claude-4.5-sonnet,No,11,11,0,1,12,$0.02\n";
        import_bytes(
            &mut db,
            "a.csv",
            &sha256_hex(first),
            first,
            &default_options(),
        )
        .expect("first");
        let preview = build_preview(
            &db,
            "b.csv",
            &sha256_hex(second),
            second,
            &default_options(),
        )
        .expect("preview");
        assert_eq!(preview.cross_batch_overlap_count, 1);
        let mut blocked = default_options();
        blocked.confirm_conflicts = false;
        let err = import_bytes(
            &mut db,
            "b.csv",
            &sha256_hex(second),
            second,
            &blocked,
        )
        .unwrap_err();
        assert!(err.to_string().contains("CONFLICT_PREVIEW_REQUIRED"));
        let imported = import_bytes(
            &mut db,
            "b.csv",
            &sha256_hex(second),
            second,
            &default_options(),
        )
        .expect("keep");
        assert_eq!(imported["rowCount"], 2);
        let total: i64 = db
            .query_row("SELECT COUNT(*) FROM billing_rows", [], |row| row.get(0))
            .expect("total");
        assert_eq!(total, 3);
    }

    #[test]
    fn dst_ambiguous_local_time_requires_policy() {
        let db = open_memory();
        enable_for_test(&db);
        let csv = b"Date,Kind,Model,Max Mode,Input (w/ Cache Write),Input (w/o Cache Write),Cache Read,Output Tokens,Total Tokens,Cost\n2026-11-01 01:30:00,Included,claude-4.5-sonnet,No,10,10,0,1,11,$0.01\n";
        let digest = sha256_hex(csv);
        let mut options = default_options();
        options.timezone = Some("America/New_York".to_string());
        let preview = build_preview(&db, "dst.csv", &digest, csv, &options).expect("preview");
        assert_eq!(preview.dst_issue_count, 1);
        assert!(!preview.can_import);
        options.dst_policy = DstPolicy::Earlier;
        let ready = build_preview(&db, "dst.csv", &digest, csv, &options).expect("ready");
        assert!(ready.can_import);
        assert_eq!(
            ready.sample_rows[0]["occurredUtc"].as_str().unwrap(),
            "2026-11-01T05:30:00.000Z"
        );
    }

    #[test]
    fn tokens_v2_export_maps_cache_write_and_cents_header() {
        let mut db = open_memory();
        enable_for_test(&db);
        let csv = b"timestamp,model,kind,inputTokens,outputTokens,cacheReadTokens,cacheWriteTokens,totalTokens,totalCents,conversationId\n2026-12-01T10:00:00.000Z,gpt-5,Usage-based,100,20,40,5,160,12,conv-exact-1\n";
        insert_cursor_session(&db, "conv-exact-1", "2026-12-01T10:00:00.000Z");
        let digest = sha256_hex(csv);
        let preview = build_preview(&db, "tokens.csv", &digest, csv, &default_options()).expect("preview");
        assert_eq!(preview.mapping.version, MAPPING_TOKENS_V2);
        let imported = import_bytes(&mut db, "tokens.csv", &digest, csv, &default_options()).expect("import");
        assert_eq!(imported["linkedCount"], 1);
        let cost: i64 = db
            .query_row("SELECT cost_micros FROM billing_rows", [], |row| row.get(0))
            .expect("cost");
        assert_eq!(cost, 120_000);
        let cache_write: i64 = db
            .query_row("SELECT cache_write FROM billing_rows", [], |row| row.get(0))
            .expect("cache write");
        assert_eq!(cache_write, 5);
    }

    #[test]
    fn disabled_module_blocks_preview_import() {
        let db = open_memory();
        ensure_schema(&db).expect("schema");
        assert!(!is_enabled(&db).expect("flag"));
        let err = require_enabled(&db).unwrap_err();
        assert!(err.to_string().contains("MODULE_DISABLED"));
    }

    #[test]
    fn quoted_user_column_is_detected_but_not_persisted() {
        let mut db = open_memory();
        enable_for_test(&db);
        let csv = b"Date,User,Kind,Model,Max Mode,Input (w/ Cache Write),Input (w/o Cache Write),Cache Read,Output Tokens,Total Tokens,Cost\n2026-12-01T10:00:00.000Z,\"user@example.com\",Included,claude-4.5-sonnet,No,10,10,0,1,11,$0.01\n";
        let digest = sha256_hex(csv);
        let preview = build_preview(&db, "user.csv", &digest, csv, &default_options()).expect("preview");
        assert!(preview.mapping.user.is_some());
        import_bytes(&mut db, "user.csv", &digest, csv, &default_options()).expect("import");
        let cols: i64 = db
            .query_row(
                "SELECT COUNT(*) FROM pragma_table_info('billing_rows') WHERE name LIKE '%user%' OR name LIKE '%email%'",
                [],
                |row| row.get(0),
            )
            .expect("cols");
        assert_eq!(cols, 0);
        let stored: String = db
            .query_row(
                "SELECT COALESCE(model,'') || COALESCE(kind,'') || COALESCE(session_external_id,'') FROM billing_rows",
                [],
                |row| row.get(0),
            )
            .expect("stored");
        assert!(!stored.contains("user@example.com"));
    }

    #[test]
    #[ignore]
    fn qa_local_csv_preview_import_revoke_prints_aggregates_only() {
        let raw = match std::env::var("AL_QA_CSV") {
            Ok(value) if !value.trim().is_empty() => value,
            _ => panic!("AL_QA_CSV is required"),
        };
        let bytes = std::fs::read(raw).unwrap_or_else(|_| panic!("unable to read QA csv"));
        let mut db = open_memory();
        enable_for_test(&db);
        let digest = sha256_hex(&bytes);
        let mut options = default_options();
        let preview = build_preview(&db, "qa.csv", &digest, &bytes, &options).expect("preview");
        if preview.timezone_required {
            options.timezone = Some("UTC".to_string());
        }
        if preview.dst_issue_count > 0 {
            options.dst_policy = DstPolicy::Earlier;
        }
        options.confirm_conflicts = true;
        let preview = build_preview(&db, "qa.csv", &digest, &bytes, &options).expect("preview2");
        let imported = import_bytes(&mut db, "qa.csv", &digest, &bytes, &options).expect("import");
        let batch_id = imported["batchId"].as_str().expect("batch").to_string();
        let revoked = revoke_batch(&mut db, &batch_id).expect("revoke");
        let remaining: i64 = db
            .query_row("SELECT COUNT(*) FROM billing_rows", [], |row| row.get(0))
            .expect("remain");
        println!(
            "qa_csv preview_rows={} timezone_required={} missing_id={} same_value={} overlap={} linked_preview={} unlinked_preview={} imported_rows={} linked={} unlinked={} revoked_rows={} remaining_rows={}",
            preview.row_count,
            if preview.timezone_required { 1 } else { 0 },
            preview.missing_id_count,
            preview.same_value_conflict_count,
            preview.cross_batch_overlap_count,
            preview.linked_preview_count,
            preview.unlinked_preview_count,
            imported["rowCount"].as_i64().unwrap_or(-1),
            imported["linkedCount"].as_i64().unwrap_or(-1),
            imported["unlinkedCount"].as_i64().unwrap_or(-1),
            revoked["removedRowCount"].as_i64().unwrap_or(-1),
            remaining
        );
        assert_eq!(remaining, 0);
    }
}

use anyhow::{anyhow, bail, Result};
use chrono::{DateTime, Local, Offset, SecondsFormat, Utc};
use chrono_tz::Tz;
use notify::{Event, RecommendedWatcher, RecursiveMode, Watcher};
use regex::Regex;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tauri::{AppHandle, Emitter};
use uuid::Uuid;
use walkdir::WalkDir;

const WATCH_DEBOUNCE_MS: u64 = 250;
const SCAN_PROGRESS_THROTTLE_MS: u64 = 250;
const PERIODIC_RESCAN_MS: u64 = 60_000;
const WATCH_RETRY_MS: u64 = 5_000;
const WATCH_ERROR_PREFIX: &str = "目录监听失败:";
const MAX_QUEUE_FILES: usize = 2_048;
const PROBE_MAX_DEPTH: usize = 5;
const PROBE_MAX_ENTRIES: usize = 2_000;
const TEST_READ_MAX_FILES: usize = 1_000;
const RULE_VERSION: &str = "v1.0.0";
const CONFIRM_PURGE: &str = "CONFIRM_PURGE";
const ALL_VIEWS: [&str; 7] = [
    "overview",
    "sessions",
    "usage",
    "context",
    "tools",
    "diagnostics",
    "sources",
];

struct DirectoryAuth {
    real_path: PathBuf,
    display_alias: String,
}

struct ProbeAuth {
    agent: String,
    real_path: PathBuf,
    root_alias: String,
}

struct JobControl {
    paused: AtomicBool,
    cancelled: AtomicBool,
    pause_lock: Mutex<()>,
    pause_cv: Condvar,
}

struct ActiveJob {
    job_id: String,
    source_id: String,
    control: Arc<JobControl>,
}

struct WatchSlot {
    root_path: PathBuf,
    pending: usize,
    overflowed: bool,
    last_event: Instant,
    watcher: Option<RecommendedWatcher>,
    watching: bool,
    watch_error: Option<String>,
}

#[cfg(test)]
static FORCE_WATCH_FAILURE: AtomicBool = AtomicBool::new(false);

struct RuntimeState {
    app: Option<AppHandle>,
    db_path: Option<PathBuf>,
    directory_tokens: HashMap<String, DirectoryAuth>,
    probe_tokens: HashMap<String, ProbeAuth>,
    export_tokens: HashMap<String, PathBuf>,
    jobs: HashMap<String, ActiveJob>,
    jobs_by_source: HashMap<String, String>,
    global_paused: bool,
    watches: HashMap<String, WatchSlot>,
    supervisor_started: bool,
    started: bool,
}

impl RuntimeState {
    fn new() -> Self {
        Self {
            app: None,
            db_path: None,
            directory_tokens: HashMap::new(),
            probe_tokens: HashMap::new(),
            export_tokens: HashMap::new(),
            jobs: HashMap::new(),
            jobs_by_source: HashMap::new(),
            global_paused: false,
            watches: HashMap::new(),
            supervisor_started: false,
            started: false,
        }
    }
}

impl JobControl {
    fn new() -> Self {
        Self {
            paused: AtomicBool::new(false),
            cancelled: AtomicBool::new(false),
            pause_lock: Mutex::new(()),
            pause_cv: Condvar::new(),
        }
    }
    fn pause(&self) {
        let _guard = self.pause_lock.lock().unwrap_or_else(|err| err.into_inner());
        self.paused.store(true, Ordering::SeqCst);
    }
    fn resume(&self) {
        let _guard = self.pause_lock.lock().unwrap_or_else(|err| err.into_inner());
        self.paused.store(false, Ordering::SeqCst);
        self.pause_cv.notify_all();
    }
    fn cancel(&self) {
        let _guard = self.pause_lock.lock().unwrap_or_else(|err| err.into_inner());
        self.cancelled.store(true, Ordering::SeqCst);
        self.paused.store(false, Ordering::SeqCst);
        self.pause_cv.notify_all();
    }
    fn wait_if_paused(&self) {
        let mut guard = self.pause_lock.lock().unwrap_or_else(|err| err.into_inner());
        while self.paused.load(Ordering::SeqCst) && !self.cancelled.load(Ordering::SeqCst) {
            let waited = self
                .pause_cv
                .wait_timeout(guard, Duration::from_millis(200))
                .unwrap_or_else(|err| err.into_inner());
            guard = waited.0;
        }
    }
    fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }
}

fn runtime() -> &'static Mutex<RuntimeState> {
    static RUNTIME: OnceLock<Mutex<RuntimeState>> = OnceLock::new();
    RUNTIME.get_or_init(|| Mutex::new(RuntimeState::new()))
}

fn lock_runtime() -> std::sync::MutexGuard<'static, RuntimeState> {
    runtime().lock().unwrap_or_else(|err| err.into_inner())
}

fn scan_write_lock() -> &'static Mutex<()> {
    static SCAN_WRITE: OnceLock<Mutex<()>> = OnceLock::new();
    SCAN_WRITE.get_or_init(|| Mutex::new(()))
}

fn lock_scan_write() -> std::sync::MutexGuard<'static, ()> {
    scan_write_lock()
        .lock()
        .unwrap_or_else(|err| err.into_inner())
}

fn now_utc() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)
}

fn now_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

fn make_stable_id(prefix: &str, parts: &[&str]) -> String {
    let mut hasher = Sha256::new();
    for part in parts {
        hasher.update(part.as_bytes());
        hasher.update([0x1f]);
    }
    let digest = hex::encode(hasher.finalize());
    format!("{}_{}", prefix, &digest[..20])
}

fn random_token(prefix: &str) -> String {
    format!("{}_{}", prefix, Uuid::new_v4().simple())
}

fn normalize_cmd(cmd: &str) -> &str {
    cmd.strip_prefix("agentlens:").unwrap_or(cmd)
}

fn param_str<'a>(payload: &'a Value, keys: &[&str]) -> Option<&'a str> {
    for key in keys {
        if let Some(value) = payload.get(*key).and_then(Value::as_str) {
            return Some(value);
        }
    }
    None
}

fn param_bool(payload: &Value, keys: &[&str], default: bool) -> bool {
    for key in keys {
        if let Some(value) = payload.get(*key) {
            if let Some(flag) = value.as_bool() {
                return flag;
            }
            if let Some(num) = value.as_i64() {
                return num != 0;
            }
            if let Some(text) = value.as_str() {
                return text == "1" || text.eq_ignore_ascii_case("true");
            }
        }
    }
    default
}

fn param_opt_string(payload: &Value, keys: &[&str]) -> Option<String> {
    for key in keys {
        match payload.get(*key) {
            Some(Value::Null) => return None,
            Some(Value::String(text)) => return Some(text.clone()),
            Some(other) if !other.is_null() => return Some(other.to_string()),
            _ => {}
        }
    }
    None
}

fn json_u64(value: &Value, keys: &[&str]) -> u64 {
    for key in keys {
        if let Some(found) = value.get(*key) {
            if let Some(num) = found.as_u64() {
                return num;
            }
            if let Some(num) = found.as_i64() {
                return num.max(0) as u64;
            }
        }
    }
    0
}

fn json_bool(value: &Value, keys: &[&str]) -> bool {
    for key in keys {
        if let Some(found) = value.get(*key).and_then(Value::as_bool) {
            return found;
        }
    }
    false
}

fn json_string_list(value: &Value, keys: &[&str]) -> Vec<String> {
    for key in keys {
        if let Some(items) = value.get(*key).and_then(Value::as_array) {
            return items
                .iter()
                .filter_map(|item| item.as_str().map(ToOwned::to_owned))
                .collect();
        }
    }
    Vec::new()
}

fn reject_frontend_paths(payload: &Value) -> Result<()> {
    const FORBIDDEN: [&str; 10] = [
        "realPath",
        "real_path",
        "rootPath",
        "root_path",
        "path",
        "targetPath",
        "target_path",
        "outputPath",
        "output_path",
        "filePath",
    ];
    for key in FORBIDDEN {
        if payload.get(key).is_some() {
            bail!("SOURCE_DENIED:不接受前端传入的任意磁盘路径");
        }
    }
    Ok(())
}

fn is_known_agent(agent: &str) -> bool {
    matches!(agent, "codex" | "cursor" | "antigravity")
}

fn adapter_version(agent: &str) -> &'static str {
    match agent {
        "codex" => "codex-v1.0.0",
        "cursor" => "cursor-v1.1.0",
        "antigravity" => "antigravity-v1.1.0",
        _ => "unknown",
    }
}

fn default_capabilities(agent: &str) -> Value {
    match agent {
        "codex" => json!({
            "historyAndIncremental": "available",
            "turnsAndRequests": "available",
            "usageMetrics": "available",
            "toolsAndMcp": "available",
            "contextWindow": "partial",
            "skillsAndFiles": "partial",
            "notes": [
                "支持 rollout-*.jsonl 历史与增量读取",
                "优先采用 token_usage_record 请求明细，event_msg/token_count 用于对账或纯快照差分",
                "未缓存输入仅在 0 ≤ cache_read ≤ input 时推导"
            ]
        }),
        "cursor" => json!({
            "historyAndIncremental": "available",
            "turnsAndRequests": "partial",
            "usageMetrics": "partial",
            "toolsAndMcp": "partial",
            "contextWindow": "unavailable",
            "skillsAndFiles": "partial",
            "notes": [
                "支持 agent-transcripts 扁平及多级目录 JSONL 历史与增量读取，识别 message.content 嵌套 tool_use/tool_result",
                "缺少时间戳时按文件偏移保持顺序（每文件最多提示一次），不虚构日期与耗时",
                "Cursor CLI result 用量四项 (inputTokens/outputTokens/cacheReadTokens/cacheWriteTokens) 单独展示，禁止盲加",
                "无用量样本保持未知，不能由消息条数推断模型请求次数"
            ]
        }),
        _ => json!({
            "historyAndIncremental": "available",
            "turnsAndRequests": "partial",
            "usageMetrics": "partial",
            "toolsAndMcp": "available",
            "contextWindow": "unavailable",
            "skillsAndFiles": "partial",
            "notes": [
                "仅匹配主 brain/*/.system_generated/logs/transcript.jsonl，忽略 transcript_full.jsonl、数字分片及无关 jsonl",
                "保留 PLANNER_RESPONSE 源端原始字段，严禁套用 Codex 缓存减法公式或盲目相加",
                "CHECKPOINT 仅保留核对，不参与步骤加总",
                "含 truncated_fields 时自动标注截断并关闭完整度断言"
            ]
        }),
    }
}

fn fallback_capabilities() -> Value {
    json!({
        "historyAndIncremental": "partial",
        "turnsAndRequests": "partial",
        "usageMetrics": "unavailable",
        "toolsAndMcp": "unavailable",
        "contextWindow": "unavailable",
        "skillsAndFiles": "unavailable",
        "notes": []
    })
}

fn posix_basename(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

fn matches_file(agent: &str, relative_path: &str) -> bool {
    let normalized = relative_path.replace('\\', "/").to_lowercase();
    match agent {
        "codex" => {
            let base = posix_basename(&normalized);
            base.ends_with(".jsonl")
                && (base.starts_with("rollout-") || !normalized.contains("/."))
        }
        "cursor" => normalized.ends_with(".jsonl"),
        "antigravity" => {
            let trimmed = normalized.trim_start_matches("./").trim_start_matches('/');
            if trimmed.is_empty() {
                return false;
            }
            let base = posix_basename(trimmed);
            if base != "transcript.jsonl" {
                return false;
            }
            trimmed == "transcript.jsonl"
                || trimmed == "logs/transcript.jsonl"
                || trimmed == ".system_generated/logs/transcript.jsonl"
                || trimmed.ends_with("/.system_generated/logs/transcript.jsonl")
        }
        _ => false,
    }
}

fn sanitize_path_to_alias(raw_path: &str) -> String {
    let cleaned = raw_path
        .strip_prefix(r"\\?\")
        .unwrap_or(raw_path)
        .replace('\\', "/")
        .trim()
        .to_string();
    if cleaned.is_empty() {
        return "unknown".to_string();
    }
    let no_home = cleaned;
    let stripped = {
        let lower = no_home.to_lowercase();
        if let Some(idx) = lower.find(":/users/") {
            if idx == 1 {
                let rest = &no_home[idx + ":/users/".len()..];
                if let Some(slash) = rest.find('/') {
                    format!("~{}", &rest[slash..])
                } else {
                    "~".to_string()
                }
            } else {
                no_home.clone()
            }
        } else if lower.starts_with("/users/") {
            let rest = &no_home["/users/".len()..];
            if let Some(slash) = rest.find('/') {
                format!("~{}", &rest[slash..])
            } else {
                "~".to_string()
            }
        } else if lower.starts_with("/home/") {
            let rest = &no_home["/home/".len()..];
            if let Some(slash) = rest.find('/') {
                format!("~{}", &rest[slash..])
            } else {
                "~".to_string()
            }
        } else {
            no_home.clone()
        }
    };
    let parts: Vec<&str> = stripped.split('/').filter(|part| !part.is_empty()).collect();
    if parts.len() <= 3 {
        parts.join("/")
    } else {
        format!("…/{}", parts[parts.len() - 3..].join("/"))
    }
}

fn redact_diagnostic(input: &str) -> String {
    static RULES: OnceLock<Vec<(Regex, &'static str)>> = OnceLock::new();
    let rules = RULES.get_or_init(|| {
        vec![
            (
                Regex::new(r"(?i)\bBearer\s+[A-Za-z0-9._\-+/=]{12,}").unwrap(),
                "Bearer [REDACTED_TOKEN]",
            ),
            (
                Regex::new(r"\beyJ[A-Za-z0-9_-]{8,}\.eyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}\b")
                    .unwrap(),
                "[REDACTED_JWT]",
            ),
            (
                Regex::new(r"\bsk-(?:proj-|live-|test-)?[A-Za-z0-9_-]{16,}\b").unwrap(),
                "[REDACTED_API_KEY]",
            ),
            (
                Regex::new(r"\b(?:ghp|gho|ghu|ghs|ghr|github_pat)_[A-Za-z0-9_]{16,}\b").unwrap(),
                "[REDACTED_GH_TOKEN]",
            ),
            (
                Regex::new(r"\bAIza[0-9A-Za-z\-_]{24,}\b").unwrap(),
                "[REDACTED_GOOGLE_KEY]",
            ),
            (
                Regex::new(r"\bAKIA[0-9A-Z]{16}\b").unwrap(),
                "[REDACTED_AWS_KEY]",
            ),
            (
                Regex::new(
                    r#"(?i)(\b(?:api[_-]?key|access[_-]?token|refresh[_-]?token|secret[_-]?key|client[_-]?secret|password|passwd|authorization|cookie)\b\s*[:=]\s*["']?)([^\s"',;}{]{6,})(["']?)"#,
                )
                .unwrap(),
                "$1[REDACTED_SECRET]$3",
            ),
            (
                Regex::new(r"\b[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}\b").unwrap(),
                "[REDACTED_EMAIL]",
            ),
            (
                Regex::new(r#"(?i)[A-Za-z]:\\+Users\\+[^\\/:*?"'<>|\r\n\s]+"#).unwrap(),
                "<USER_HOME>",
            ),
            (
                Regex::new(r#"(?i)[A-Za-z]:(?:\\?/)+Users(?:\\?/)+[^\\/:*?"'<>|\r\n\s]+"#).unwrap(),
                "<USER_HOME>",
            ),
            (
                Regex::new(r#"(?:\\?/)(?:Users|home)(?:\\?/)[^/\\\s"'`<>|]+"#).unwrap(),
                "<USER_HOME>",
            ),
        ]
    });
    let mut text = input.to_string();
    for (pattern, replacement) in rules {
        text = pattern.replace_all(&text, *replacement).into_owned();
    }
    text.chars()
        .filter(|ch| {
            let code = *ch as u32;
            code == 0x09 || code == 0x0a || code == 0x0d || (code >= 0x20 && code != 0x7f)
        })
        .collect()
}

fn home_dir() -> PathBuf {
    dirs::home_dir().unwrap_or_else(|| PathBuf::from("."))
}

#[cfg(windows)]
fn local_app_data(home: &Path) -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join("AppData").join("Local"))
}

#[cfg(windows)]
fn roaming_app_data(home: &Path) -> PathBuf {
    std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join("AppData").join("Roaming"))
}

fn resolve_real_dir(path: &Path) -> Result<PathBuf> {
    let real = fs::canonicalize(path).map_err(|_| anyhow!("SOURCE_DENIED:目录不存在或不可访问"))?;
    if !real.is_dir() {
        bail!("SOURCE_DENIED:目录不存在或不可访问");
    }
    Ok(real)
}

fn source_id_for(agent: &str, real_path: &Path) -> String {
    let raw = real_path.to_string_lossy();
    #[cfg(windows)]
    let key = raw.to_lowercase();
    #[cfg(not(windows))]
    let key = raw.to_string();
    make_stable_id("src", &[agent, &key])
}

fn detect_timezone() -> String {
    if let Ok(tz) = std::env::var("TZ") {
        let trimmed = tz.trim().trim_start_matches(':');
        if trimmed.parse::<Tz>().is_ok() {
            return trimmed.to_string();
        }
    }
    if let Ok(target) = fs::read_link("/etc/localtime") {
        let rendered = target.to_string_lossy();
        if let Some(idx) = rendered.find("zoneinfo/") {
            let name = &rendered[idx + "zoneinfo/".len()..];
            if name.parse::<Tz>().is_ok() {
                return name.to_string();
            }
        }
    }
    let offset = Local::now().offset().local_minus_utc();
    let sign = if offset >= 0 { "+" } else { "-" };
    let abs = offset.abs();
    format!("UTC{}{:02}:{:02}", sign, abs / 3600, (abs % 3600) / 60)
}

fn format_day_key(iso_utc: &str, timezone: &str) -> String {
    let parsed = DateTime::parse_from_rfc3339(iso_utc)
        .or_else(|_| DateTime::parse_from_rfc3339(&iso_utc.replace('Z', "+00:00")));
    let Ok(dt) = parsed else {
        return "undated".to_string();
    };
    if let Ok(tz) = timezone.parse::<Tz>() {
        return dt.with_timezone(&tz).format("%Y-%m-%d").to_string();
    }
    dt.with_timezone(&Local).format("%Y-%m-%d").to_string()
}

fn enable_foreign_keys(db: &Connection) -> Result<()> {
    db.execute_batch("PRAGMA foreign_keys = ON;")?;
    Ok(())
}

fn db_path_from_connection(db: &Connection) -> Result<PathBuf> {
    {
        let state = lock_runtime();
        if let Some(path) = &state.db_path {
            return Ok(path.clone());
        }
    }
    let mut stmt = db.prepare("PRAGMA database_list")?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let name: String = row.get(1)?;
        let file: String = row.get(2)?;
        if name == "main" && !file.is_empty() {
            let path = PathBuf::from(file);
            lock_runtime().db_path = Some(path.clone());
            return Ok(path);
        }
    }
    bail!("SOURCE_DENIED:无法解析本地索引数据库路径")
}

fn remember_app_and_path(app: &AppHandle, db: &Connection) {
    let mut state = lock_runtime();
    if state.app.is_none() {
        state.app = Some(app.clone());
    }
    if state.db_path.is_none() {
        if let Ok(path) = (|| -> Result<PathBuf> {
            let mut stmt = db.prepare("PRAGMA database_list")?;
            let mut rows = stmt.query([])?;
            while let Some(row) = rows.next()? {
                let name: String = row.get(1)?;
                let file: String = row.get(2)?;
                if name == "main" && !file.is_empty() {
                    return Ok(PathBuf::from(file));
                }
            }
            bail!("missing")
        })() {
            state.db_path = Some(path);
        }
    }
}

fn emit_event(app: &AppHandle, channel: &str, payload: Value) {
    let _ = app.emit(channel, payload);
}

fn emit_scan_progress(app: &AppHandle, payload: Value) {
    emit_event(app, "scan_progress", payload);
}

fn emit_source_health(app: &AppHandle, db: &Connection, source_id: &str) {
    if let Ok(Some(record)) = load_source_record(db, source_id) {
        emit_event(
            app,
            "source_health",
            json!({
                "sourceId": source_id,
                "state": record.get("state").cloned().unwrap_or(json!("error")),
                "lastSuccessUtc": record.get("lastSuccessUtc").cloned().unwrap_or(Value::Null),
                "lastError": record.get("lastError").cloned().unwrap_or(Value::Null),
                "issueCount": record.get("issueCount").cloned().unwrap_or(json!(0))
            }),
        );
    }
}

fn emit_view_invalidated(app: &AppHandle, views: &[&str], source_id: Option<&str>, session_ids: Option<&[String]>) {
    let mut payload = Map::new();
    payload.insert("views".to_string(), json!(views));
    if let Some(id) = source_id {
        payload.insert("sourceId".to_string(), json!(id));
    }
    if let Some(ids) = session_ids {
        payload.insert("sessionIds".to_string(), json!(ids));
    }
    emit_event(app, "view_invalidated", Value::Object(payload));
}

fn get_setting(db: &Connection, key: &str) -> Result<Option<String>> {
    let value = db
        .query_row(
            "SELECT value FROM app_settings WHERE key = ?1",
            params![key],
            |row| row.get::<_, String>(0),
        )
        .optional()?;
    Ok(value)
}

fn set_setting(db: &Connection, key: &str, value: &str) -> Result<()> {
    db.execute(
        "INSERT OR REPLACE INTO app_settings (key, value, updated_utc) VALUES (?1, ?2, ?3)",
        params![key, value, now_utc()],
    )?;
    Ok(())
}

fn load_global_paused(db: &Connection) -> bool {
    get_setting(db, "global_paused")
        .ok()
        .flatten()
        .map(|value| value == "1")
        .unwrap_or(false)
}

fn parse_capabilities(raw: &str) -> Value {
    serde_json::from_str(raw).unwrap_or_else(|_| fallback_capabilities())
}

fn load_source_record(db: &Connection, source_id: &str) -> Result<Option<Value>> {
    let records = list_source_records(db)?;
    Ok(records
        .into_iter()
        .find(|item| item.get("id").and_then(Value::as_str) == Some(source_id)))
}

fn list_source_records(db: &Connection) -> Result<Vec<Value>> {
    let mut stmt = db.prepare(
        "SELECT
           src.id, src.agent, src.root_alias, src.adapter_version, src.capabilities_json,
           src.state, src.scan_range_mode, src.scan_since_utc, src.last_scan_utc,
           src.last_success_utc, src.last_error,
           (SELECT COUNT(*) FROM files f WHERE f.source_id = src.id AND f.active = 1) AS file_count,
           (SELECT COUNT(*) FROM events e WHERE e.source_id = src.id) AS event_count,
           (SELECT COUNT(*) FROM sessions s WHERE s.source_id = src.id) AS session_count,
           (SELECT COALESCE(SUM(i.count), 0) FROM issues i WHERE i.source_id = src.id) AS issue_count
         FROM sources src
         ORDER BY src.created_utc ASC",
    )?;
    let mut rows = stmt.query([])?;
    let mut records = Vec::new();
    while let Some(row) = rows.next()? {
        let id: String = row.get(0)?;
        let agent: String = row.get(1)?;
        let root_alias: String = row.get(2)?;
        let adapter_version_value: String = row.get(3)?;
        let capabilities_json: String = row.get(4)?;
        let state: String = row.get(5)?;
        let scan_range_mode: String = row.get(6)?;
        let scan_since_utc: Option<String> = row.get(7)?;
        let last_scan_utc: Option<String> = row.get(8)?;
        let last_success_utc: Option<String> = row.get(9)?;
        let last_error: Option<String> = row.get(10)?;
        let file_count: i64 = row.get(11)?;
        let event_count: i64 = row.get(12)?;
        let session_count: i64 = row.get(13)?;
        let issue_count: i64 = row.get(14)?;
        let mut file_stmt =
            db.prepare("SELECT relative_path FROM files WHERE source_id = ?1 AND active = 1")?;
        let mut file_rows = file_stmt.query(params![id])?;
        let mut mismatched = 0i64;
        while let Some(file_row) = file_rows.next()? {
            let relative_path: String = file_row.get(0)?;
            if !matches_file(&agent, &relative_path) {
                mismatched += 1;
            }
        }
        let current_adapter = adapter_version(&agent);
        let mut rebuild_recommended = false;
        let mut rebuild_reason: Option<String> = None;
        if mismatched > 0 {
            rebuild_recommended = true;
            rebuild_reason = Some(if agent == "antigravity" {
                format!(
                    "检测到旧版索引包含 {} 个非主 transcript.jsonl 的副本或分片文件，请点击「重建索引」以清理重复记录与误报诊断。",
                    mismatched
                )
            } else {
                format!(
                    "检测到旧版索引包含 {} 个不符合当前匹配规则的文件，建议点击「重建索引」。",
                    mismatched
                )
            });
        } else if adapter_version_value != current_adapter && file_count > 0 {
            rebuild_recommended = true;
            rebuild_reason = Some(format!(
                "适配器已升级至 {}（当前索引版本 {}），建议点击「重建索引」以应用最新解析与去重规则。",
                current_adapter, adapter_version_value
            ));
        }
        records.push(json!({
            "id": id,
            "agent": agent,
            "rootAlias": root_alias,
            "adapterVersion": adapter_version_value,
            "capabilities": parse_capabilities(&capabilities_json),
            "state": state,
            "scanRangeMode": scan_range_mode,
            "scanSinceUtc": scan_since_utc,
            "lastScanUtc": last_scan_utc,
            "lastSuccessUtc": last_success_utc,
            "lastError": last_error.as_deref().map(redact_diagnostic),
            "fileCount": file_count,
            "eventCount": event_count,
            "sessionCount": session_count,
            "issueCount": issue_count,
            "rebuildRecommended": rebuild_recommended,
            "rebuildReason": rebuild_reason
        }));
    }
    Ok(records)
}

fn probe_directory_metadata(root: &Path, agent: &str) -> (i64, Option<String>) {
    let mut matched = 0i64;
    let mut latest_mtime: Option<SystemTime> = None;
    let mut visited = 0usize;
    let walker = WalkDir::new(root)
        .follow_links(false)
        .max_depth(PROBE_MAX_DEPTH)
        .into_iter();
    for entry in walker {
        if visited >= PROBE_MAX_ENTRIES {
            break;
        }
        let Ok(entry) = entry else {
            continue;
        };
        if entry.depth() == 0 {
            continue;
        }
        visited += 1;
        let file_type = entry.file_type();
        if file_type.is_symlink() {
            continue;
        }
        if !file_type.is_file() {
            continue;
        }
        let Ok(relative) = entry.path().strip_prefix(root) else {
            continue;
        };
        let relative_text = relative.to_string_lossy().replace('\\', "/");
        if !matches_file(agent, &relative_text) {
            continue;
        }
        matched += 1;
        if let Ok(meta) = entry.metadata() {
            if let Ok(mtime) = meta.modified() {
                latest_mtime = Some(match latest_mtime {
                    Some(current) if current >= mtime => current,
                    _ => mtime,
                });
            }
        }
    }
    let latest_utc = latest_mtime.and_then(|mtime| {
        let datetime: DateTime<Utc> = mtime.into();
        Some(datetime.to_rfc3339_opts(SecondsFormat::Millis, true))
    });
    (matched, latest_utc)
}

struct CandidateDef {
    agent: &'static str,
    variant: &'static str,
    root_alias: &'static str,
    display_path: &'static str,
    real_path: PathBuf,
    note: &'static str,
}

fn default_candidates() -> Vec<CandidateDef> {
    let home = home_dir();
    #[cfg_attr(not(windows), allow(unused_mut))]
    let mut candidates = vec![
        CandidateDef {
            agent: "codex",
            variant: "CLI / App 默认会话目录",
            root_alias: "Codex · ~/.codex/sessions",
            display_path: "~/.codex/sessions",
            real_path: home.join(".codex").join("sessions"),
            note: "仅探测目录与文件元数据，授权前不解析任何会话正文",
        },
        CandidateDef {
            agent: "cursor",
            variant: "Agent 转录默认目录",
            root_alias: "Cursor · ~/.cursor/projects",
            display_path: "~/.cursor/projects",
            real_path: home.join(".cursor").join("projects"),
            note: "匹配 */agent-transcripts/**/*.jsonl；授权前不读取内容",
        },
        CandidateDef {
            agent: "antigravity",
            variant: "Antigravity Brain (主目录)",
            root_alias: "Antigravity · ~/.gemini/antigravity/brain",
            display_path: "~/.gemini/antigravity/brain",
            real_path: home.join(".gemini").join("antigravity").join("brain"),
            note: "匹配 */.system_generated/logs/transcript.jsonl；与 IDE/CLI 路径分别探测",
        },
    ];
    #[cfg(windows)]
    {
        let local = local_app_data(&home);
        let roaming = roaming_app_data(&home);
        candidates.push(CandidateDef {
            agent: "antigravity",
            variant: "Antigravity IDE (AppData)",
            root_alias: "Antigravity IDE · %APPDATA%/Antigravity",
            display_path: "%APPDATA%/Antigravity",
            real_path: roaming.join("Antigravity"),
            note: "独立探测 IDE 数据路径，不与 Brain 路径混用",
        });
        candidates.push(CandidateDef {
            agent: "antigravity",
            variant: "Antigravity CLI (LocalAppData)",
            root_alias: "Antigravity CLI · %LOCALAPPDATA%/Antigravity",
            display_path: "%LOCALAPPDATA%/Antigravity",
            real_path: local.join("Antigravity"),
            note: "独立探测 CLI 数据路径，不与 Brain 路径混用",
        });
    }
    candidates
}

fn handle_probe_sources(payload: &Value) -> Result<Value> {
    let agents: Vec<String> = payload
        .get("agents")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str().map(ToOwned::to_owned))
                .collect()
        })
        .unwrap_or_else(|| {
            vec![
                "codex".to_string(),
                "cursor".to_string(),
                "antigravity".to_string(),
            ]
        });
    let mut results = Vec::new();
    let mut probe_map = HashMap::new();
    for def in default_candidates() {
        if !agents.iter().any(|agent| agent == def.agent) {
            continue;
        }
        let mut exists = false;
        let mut is_directory = false;
        let mut matched_file_count: Option<i64> = None;
        let mut latest_mtime_utc: Option<String> = None;
        let mut summary = "unavailable";
        if let Ok(meta) = fs::metadata(&def.real_path) {
            exists = true;
            is_directory = meta.is_dir();
            if is_directory {
                let (matched, latest) = probe_directory_metadata(&def.real_path, def.agent);
                matched_file_count = Some(matched);
                latest_mtime_utc = latest;
                summary = if matched > 0 {
                    if def.agent == "codex" {
                        "available"
                    } else {
                        "partial"
                    }
                } else {
                    "needs_config"
                };
            }
        }
        let real_text = def.real_path.to_string_lossy().to_string();
        let probe_token = make_stable_id("probe", &[def.agent, &real_text]);
        probe_map.insert(
            probe_token.clone(),
            ProbeAuth {
                agent: def.agent.to_string(),
                real_path: def.real_path.clone(),
                root_alias: def.root_alias.to_string(),
            },
        );
        let note = if exists {
            if matched_file_count == Some(0) {
                "目录存在但未匹配到日志文件，可手动选择其他路径"
            } else {
                def.note
            }
        } else {
            "默认目录不存在，可点击手动选择已授权目录"
        };
        results.push(json!({
            "agent": def.agent,
            "variant": def.variant,
            "rootAlias": def.root_alias,
            "displayPath": def.display_path,
            "exists": exists,
            "isDirectory": is_directory,
            "matchedFileCount": matched_file_count,
            "latestMtimeUtc": latest_mtime_utc,
            "capabilitySummary": summary,
            "capabilities": default_capabilities(def.agent),
            "probeToken": probe_token,
            "note": note
        }));
    }
    lock_runtime().probe_tokens = probe_map;
    Ok(Value::Array(results))
}

fn handle_pick_directory() -> Result<Value> {
    let picked = rfd::FileDialog::new()
        .set_title("选择已授权的 Agent 本地日志目录")
        .pick_folder();
    let Some(path) = picked else {
        return Ok(json!({ "cancelled": true }));
    };
    let real = resolve_real_dir(&path)?;
    let display_alias = sanitize_path_to_alias(&real.to_string_lossy());
    let auth_token = random_token("dir");
    lock_runtime().directory_tokens.insert(
        auth_token.clone(),
        DirectoryAuth {
            real_path: real,
            display_alias: display_alias.clone(),
        },
    );
    Ok(json!({
        "cancelled": false,
        "authToken": auth_token,
        "displayAlias": display_alias
    }))
}

fn safe_default_name(default_name: Option<&str>, ext: &str) -> String {
    if let Some(name) = default_name {
        let trimmed = name.trim();
        if !trimmed.is_empty() {
            let base = Path::new(trimmed)
                .file_name()
                .and_then(|value| value.to_str())
                .unwrap_or(trimmed);
            if !base.is_empty() && !base.contains("..") {
                return base.to_string();
            }
        }
    }
    format!(
        "agentlens-export-{}.{}",
        Utc::now().format("%Y-%m-%d"),
        ext
    )
}

fn handle_pick_export_path(payload: &Value) -> Result<Value> {
    reject_frontend_paths(payload)?;
    let format = param_str(payload, &["format"]).unwrap_or("json");
    let ext = if format == "csv" { "csv" } else { "json" };
    let default_name = safe_default_name(param_str(payload, &["defaultName", "default_name"]), ext);
    let picked = rfd::FileDialog::new()
        .set_title(&format!("导出脱敏报告 ({})", ext.to_uppercase()))
        .set_file_name(&default_name)
        .add_filter(&ext.to_uppercase(), &[ext])
        .save_file();
    let Some(path) = picked else {
        return Ok(json!({ "cancelled": true }));
    };
    let token = random_token("exp");
    let display_name = path
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or("export")
        .to_string();
    lock_runtime().export_tokens.insert(token.clone(), path);
    Ok(json!({
        "cancelled": false,
        "targetFileToken": token,
        "displayName": display_name
    }))
}

fn consume_directory_or_probe(auth_token: &str) -> Result<(String, PathBuf, String)> {
    let mut state = lock_runtime();
    if auth_token.starts_with("probe_") {
        let entry = state
            .probe_tokens
            .get(auth_token)
            .ok_or_else(|| anyhow!("SOURCE_DENIED:探测令牌无效或已过期，请重新探测目录"))?;
        return Ok((
            entry.agent.clone(),
            entry.real_path.clone(),
            entry.root_alias.clone(),
        ));
    }
    let entry = state.directory_tokens.remove(auth_token).ok_or_else(|| {
        anyhow!("SOURCE_DENIED:目录授权令牌无效或已失效，请通过本机目录选择器重新授权")
    })?;
    Ok((String::new(), entry.real_path, entry.display_alias))
}

fn upsert_source(
    db: &mut Connection,
    agent: &str,
    real_path: &Path,
    root_alias: &str,
    scan_range_mode: &str,
    scan_since_utc: Option<&str>,
) -> Result<String> {
    let resolved = resolve_real_dir(real_path)?;
    let source_id = source_id_for(agent, &resolved);
    let now = now_utc();
    let capabilities = default_capabilities(agent).to_string();
    let tx = db.transaction()?;
    let existing: Option<String> = tx
        .query_row(
            "SELECT id FROM sources WHERE id = ?1",
            params![source_id],
            |row| row.get(0),
        )
        .optional()?;
    if existing.is_none() {
        tx.execute(
            "INSERT INTO sources
             (id, agent, root_alias, adapter_version, capabilities_json, state, scan_range_mode, scan_since_utc, created_utc)
             VALUES (?1, ?2, ?3, ?4, ?5, 'active', ?6, ?7, ?8)",
            params![
                source_id,
                agent,
                root_alias,
                adapter_version(agent),
                capabilities,
                scan_range_mode,
                scan_since_utc,
                now
            ],
        )?;
    } else {
        tx.execute(
            "UPDATE sources
             SET root_alias = ?1, state = 'active', scan_range_mode = ?2, scan_since_utc = ?3, last_error = NULL
             WHERE id = ?4",
            params![root_alias, scan_range_mode, scan_since_utc, source_id],
        )?;
    }
    tx.execute(
        "INSERT OR REPLACE INTO source_paths (source_id, real_root_path) VALUES (?1, ?2)",
        params![source_id, resolved.to_string_lossy().as_ref()],
    )?;
    tx.execute(
        "DELETE FROM purge_exclusions WHERE source_id = ?1 AND start_utc IS NULL AND end_utc IS NULL",
        params![source_id],
    )?;
    tx.commit()?;
    Ok(source_id)
}

fn source_root_path(db: &Connection, source_id: &str) -> Result<Option<PathBuf>> {
    let path = db
        .query_row(
            "SELECT real_root_path FROM source_paths WHERE source_id = ?1",
            params![source_id],
            |row| row.get::<_, String>(0),
        )
        .optional()?;
    Ok(path.map(PathBuf::from))
}

fn source_state(db: &Connection, source_id: &str) -> Result<Option<String>> {
    let state = db
        .query_row(
            "SELECT state FROM sources WHERE id = ?1",
            params![source_id],
            |row| row.get::<_, String>(0),
        )
        .optional()?;
    Ok(state)
}

fn collect_job_controls(source_id: Option<&str>) -> Vec<Arc<JobControl>> {
    let state = lock_runtime();
    state
        .jobs
        .values()
        .filter(|job| source_id.map(|id| job.source_id == id).unwrap_or(true))
        .map(|job| job.control.clone())
        .collect()
}

fn cancel_jobs_for_source(source_id: Option<&str>) {
    for control in collect_job_controls(source_id) {
        control.cancel();
    }
}

fn control_job_inner(job_id: &str, action: &str) -> bool {
    let control = {
        let state = lock_runtime();
        state.jobs.get(job_id).map(|job| job.control.clone())
    };
    let Some(control) = control else {
        return false;
    };
    match action {
        "pause" => control.pause(),
        "resume" => control.resume(),
        "cancel" => control.cancel(),
        _ => return false,
    }
    true
}

fn pause_jobs_for_source(source_id: &str, paused: bool) {
    for control in collect_job_controls(Some(source_id)) {
        if paused {
            control.pause();
        } else {
            control.resume();
        }
    }
}

fn pause_all_jobs(paused: bool) {
    for control in collect_job_controls(None) {
        if paused {
            control.pause();
        } else {
            control.resume();
        }
    }
}

fn unwatch_source(source_id: &str) {
    let slot = lock_runtime().watches.remove(source_id);
    drop(slot);
}

fn stop_all_watches() {
    let watches = {
        let mut state = lock_runtime();
        std::mem::take(&mut state.watches)
    };
    drop(watches);
}

fn watch_error_message(detail: &str) -> String {
    format!("{}{}", WATCH_ERROR_PREFIX, detail)
}

fn is_watch_diagnostic(message: &str) -> bool {
    message.starts_with(WATCH_ERROR_PREFIX)
}

fn persist_watch_diagnostic(source_id: &str, error: Option<&str>) {
    let db_path = lock_runtime().db_path.clone();
    let Some(db_path) = db_path else {
        return;
    };
    let Ok(db) = crate::db::open(&db_path) else {
        return;
    };
    let _ = enable_foreign_keys(&db);
    match error {
        Some(message) => {
            let _ = db.execute(
                "UPDATE sources SET last_error = ?1 WHERE id = ?2",
                params![message, source_id],
            );
        }
        None => {
            let existing: Option<String> = db
                .query_row(
                    "SELECT last_error FROM sources WHERE id = ?1",
                    params![source_id],
                    |row| row.get::<_, Option<String>>(0),
                )
                .ok()
                .flatten();
            if existing.as_deref().map(is_watch_diagnostic).unwrap_or(false) {
                let _ = db.execute(
                    "UPDATE sources SET last_error = NULL WHERE id = ?1",
                    params![source_id],
                );
            }
        }
    }
    if let Some(app) = lock_runtime().app.clone() {
        emit_source_health(&app, &db, source_id);
    }
}

fn restore_watch_diagnostic_if_needed(db: &Connection, source_id: &str) {
    let watch_error = {
        let state = lock_runtime();
        state
            .watches
            .get(source_id)
            .and_then(|slot| slot.watch_error.clone())
    };
    if let Some(message) = watch_error {
        let _ = db.execute(
            "UPDATE sources SET last_error = ?1 WHERE id = ?2",
            params![message, source_id],
        );
    }
}

fn watch_slot_is_healthy(slot: &WatchSlot, root_path: &Path) -> bool {
    slot.watching
        && slot.watcher.is_some()
        && slot.watch_error.is_none()
        && slot.root_path == root_path
        && root_path.is_dir()
}

fn insert_failed_watch_slot(source_id: &str, root_path: &Path, message: String) {
    let slot = WatchSlot {
        root_path: root_path.to_path_buf(),
        pending: 0,
        overflowed: false,
        last_event: Instant::now(),
        watcher: None,
        watching: false,
        watch_error: Some(message.clone()),
    };
    lock_runtime()
        .watches
        .insert(source_id.to_string(), slot);
    persist_watch_diagnostic(source_id, Some(&message));
}

fn watch_source(source_id: &str, root_path: &Path) {
    {
        let state = lock_runtime();
        if let Some(slot) = state.watches.get(source_id) {
            if watch_slot_is_healthy(slot, root_path) {
                return;
            }
        }
    }
    unwatch_source(source_id);
    #[cfg(test)]
    if FORCE_WATCH_FAILURE.load(Ordering::SeqCst) {
        insert_failed_watch_slot(
            source_id,
            root_path,
            watch_error_message("监听注册失败，将定期重试"),
        );
        return;
    }
    if !root_path.is_dir() {
        insert_failed_watch_slot(
            source_id,
            root_path,
            watch_error_message("授权目录当前不可访问，恢复后将重建监听"),
        );
        return;
    }
    let source_id_owned = source_id.to_string();
    let callback_id = source_id_owned.clone();
    let watcher = notify::recommended_watcher(move |result: notify::Result<Event>| {
        let mut state = lock_runtime();
        if state.global_paused {
            return;
        }
        let Some(slot) = state.watches.get_mut(&callback_id) else {
            return;
        };
        match result {
            Ok(event) => {
                if event.paths.is_empty() {
                    slot.overflowed = true;
                } else if slot.pending >= MAX_QUEUE_FILES {
                    slot.overflowed = true;
                    slot.pending = 0;
                } else if !slot.overflowed {
                    slot.pending += event.paths.len();
                }
                slot.last_event = Instant::now();
            }
            Err(_) => {
                let message = watch_error_message("监听事件中断，将定期重试");
                slot.overflowed = true;
                slot.watching = false;
                slot.watch_error = Some(message.clone());
                slot.last_event = Instant::now();
                drop(state);
                persist_watch_diagnostic(&callback_id, Some(&message));
                return;
            }
        }
        drop(state);
    });
    let mut watcher = match watcher {
        Ok(watcher) => watcher,
        Err(err) => {
            insert_failed_watch_slot(
                source_id,
                root_path,
                watch_error_message(&format!("无法创建目录监听器（{}），将定期重试", err)),
            );
            return;
        }
    };
    if let Err(err) = watcher.watch(root_path, RecursiveMode::Recursive) {
        drop(watcher);
        insert_failed_watch_slot(
            source_id,
            root_path,
            watch_error_message(&format!("监听注册失败（{}），将定期重试", err)),
        );
        return;
    }
    let slot = WatchSlot {
        root_path: root_path.to_path_buf(),
        pending: 0,
        overflowed: false,
        last_event: Instant::now(),
        watcher: Some(watcher),
        watching: true,
        watch_error: None,
    };
    lock_runtime().watches.insert(source_id_owned, slot);
    persist_watch_diagnostic(source_id, None);
}

fn start_watch_active_sources(db: &Connection) -> Result<()> {
    if lock_runtime().global_paused {
        stop_all_watches();
        return Ok(());
    }
    let mut stmt = db.prepare(
        "SELECT s.id, sp.real_root_path
         FROM sources s
         JOIN source_paths sp ON sp.source_id = s.id
         WHERE s.state = 'active'",
    )?;
    let mut rows = stmt.query([])?;
    let mut active = Vec::new();
    while let Some(row) = rows.next()? {
        let id: String = row.get(0)?;
        let path: String = row.get(1)?;
        active.push((id, PathBuf::from(path)));
    }
    let current: HashSet<String> = lock_runtime().watches.keys().cloned().collect();
    let wanted: HashSet<String> = active.iter().map(|(id, _)| id.clone()).collect();
    for stale in current.difference(&wanted) {
        unwatch_source(stale);
    }
    for (id, path) in active {
        let healthy = {
            let state = lock_runtime();
            state
                .watches
                .get(&id)
                .map(|slot| watch_slot_is_healthy(slot, &path))
                .unwrap_or(false)
        };
        if !healthy {
            watch_source(&id, &path);
        }
    }
    Ok(())
}

fn ensure_supervisor() {
    let mut state = lock_runtime();
    if state.supervisor_started {
        return;
    }
    state.supervisor_started = true;
    drop(state);
    thread::spawn(|| supervisor_loop());
}

fn supervisor_loop() {
    let mut last_periodic = Instant::now();
    let mut last_watch_retry = Instant::now();
    loop {
        thread::sleep(Duration::from_millis(50));
        let due_sources = {
            let mut state = lock_runtime();
            if !state.started && state.app.is_none() {
                continue;
            }
            let debounce = Duration::from_millis(WATCH_DEBOUNCE_MS);
            let mut due = Vec::new();
            for (source_id, slot) in state.watches.iter_mut() {
                if (slot.pending > 0 || slot.overflowed) && slot.last_event.elapsed() >= debounce {
                    slot.pending = 0;
                    slot.overflowed = false;
                    due.push(source_id.clone());
                }
            }
            due
        };
        for source_id in due_sources {
            let _ = trigger_incremental_scan(&source_id);
        }
        if last_watch_retry.elapsed() >= Duration::from_millis(WATCH_RETRY_MS) {
            last_watch_retry = Instant::now();
            retry_missing_watchers();
        }
        if last_periodic.elapsed() >= Duration::from_millis(PERIODIC_RESCAN_MS) {
            last_periodic = Instant::now();
            let ids: Vec<String> = lock_runtime().watches.keys().cloned().collect();
            for source_id in ids {
                let _ = trigger_incremental_scan(&source_id);
            }
            retry_missing_watchers();
        }
    }
}

fn retry_missing_watchers() {
    let snapshot: Vec<(String, PathBuf, bool)> = {
        let state = lock_runtime();
        state
            .watches
            .iter()
            .map(|(id, slot)| {
                (
                    id.clone(),
                    slot.root_path.clone(),
                    watch_slot_is_healthy(slot, &slot.root_path),
                )
            })
            .collect()
    };
    for (source_id, root, healthy) in snapshot {
        if !healthy {
            watch_source(&source_id, &root);
        }
        let watch_error = {
            let state = lock_runtime();
            state
                .watches
                .get(&source_id)
                .and_then(|slot| slot.watch_error.clone())
        };
        if let Some(message) = watch_error {
            persist_watch_diagnostic(&source_id, Some(&message));
        }
    }
}

fn trigger_incremental_scan(source_id: &str) -> Result<()> {
    let (app, db_path, paused) = {
        let state = lock_runtime();
        (
            state.app.clone(),
            state.db_path.clone(),
            state.global_paused,
        )
    };
    if paused {
        return Ok(());
    }
    let Some(app) = app else {
        return Ok(());
    };
    let Some(db_path) = db_path else {
        return Ok(());
    };
    let mut db = crate::db::open(&db_path)?;
    enable_foreign_keys(&db)?;
    let Some(state_value) = source_state(&db, source_id)? else {
        unwatch_source(source_id);
        return Ok(());
    };
    if state_value != "active" {
        return Ok(());
    }
    let _ = start_scan_job(&mut db, &app, source_id, false)?;
    Ok(())
}

fn rebuild_daily_rollups(db: &mut Connection, source_id: Option<&str>) -> Result<()> {
    let timezone = detect_timezone();
    let sql = if source_id.is_some() {
        "SELECT uf.source_id, s.project_key, COALESCE(uf.model, s.model, 'unknown') AS model,
                uf.semantics, uf.scope, uf.time_utc,
                uf.input_raw, uf.cache_read_raw, uf.cache_write_raw, uf.uncached_derived,
                uf.output_raw, uf.reasoning_raw, uf.total_input_value
         FROM usage_facts uf
         JOIN sessions s ON s.id = uf.session_id
         WHERE uf.counted = 1 AND uf.source_id = ?1"
    } else {
        "SELECT uf.source_id, s.project_key, COALESCE(uf.model, s.model, 'unknown') AS model,
                uf.semantics, uf.scope, uf.time_utc,
                uf.input_raw, uf.cache_read_raw, uf.cache_write_raw, uf.uncached_derived,
                uf.output_raw, uf.reasoning_raw, uf.total_input_value
         FROM usage_facts uf
         JOIN sessions s ON s.id = uf.session_id
         WHERE uf.counted = 1"
    };
    let mut stmt = db.prepare(sql)?;
    let mut rows = if let Some(id) = source_id {
        stmt.query(params![id])?
    } else {
        stmt.query([])?
    };
    struct Bucket {
        day: String,
        source_id: String,
        project_key: String,
        model: String,
        semantics: String,
        confirmed_requests: i64,
        verified_usage_records: i64,
        input_sum: Option<i64>,
        cache_read_sum: Option<i64>,
        cache_write_sum: Option<i64>,
        uncached_sum: Option<i64>,
        output_sum: Option<i64>,
        reasoning_sum: Option<i64>,
        total_input_sum: Option<i64>,
        cache_hit_num: i64,
        cache_hit_den: i64,
        cache_hit_count: i64,
    }
    let mut buckets: HashMap<String, Bucket> = HashMap::new();
    while let Some(row) = rows.next()? {
        let row_source: String = row.get(0)?;
        let project_key: Option<String> = row.get(1)?;
        let model: String = row.get(2)?;
        let semantics: String = row.get(3)?;
        let scope: String = row.get(4)?;
        let time_utc: Option<String> = row.get(5)?;
        let input_raw: Option<i64> = row.get(6)?;
        let cache_read_raw: Option<i64> = row.get(7)?;
        let cache_write_raw: Option<i64> = row.get(8)?;
        let uncached_derived: Option<i64> = row.get(9)?;
        let output_raw: Option<i64> = row.get(10)?;
        let reasoning_raw: Option<i64> = row.get(11)?;
        let total_input_value: Option<i64> = row.get(12)?;
        let day = time_utc
            .as_deref()
            .map(|value| format_day_key(value, &timezone))
            .unwrap_or_else(|| "undated".to_string());
        let project = project_key.unwrap_or_else(|| "__none__".to_string());
        let key = format!("{}|{}|{}|{}|{}", day, row_source, project, model, semantics);
        let bucket = buckets.entry(key).or_insert(Bucket {
            day,
            source_id: row_source,
            project_key: project,
            model,
            semantics: semantics.clone(),
            confirmed_requests: 0,
            verified_usage_records: 0,
            input_sum: None,
            cache_read_sum: None,
            cache_write_sum: None,
            uncached_sum: None,
            output_sum: None,
            reasoning_sum: None,
            total_input_sum: None,
            cache_hit_num: 0,
            cache_hit_den: 0,
            cache_hit_count: 0,
        });
        if scope == "request" {
            bucket.confirmed_requests += 1;
        }
        bucket.verified_usage_records += 1;
        if let Some(value) = input_raw {
            bucket.input_sum = Some(bucket.input_sum.unwrap_or(0) + value);
        }
        if let Some(value) = cache_read_raw {
            bucket.cache_read_sum = Some(bucket.cache_read_sum.unwrap_or(0) + value);
        }
        if let Some(value) = cache_write_raw {
            bucket.cache_write_sum = Some(bucket.cache_write_sum.unwrap_or(0) + value);
        }
        if let Some(value) = uncached_derived {
            if semantics == "includes_cache" {
                bucket.uncached_sum = Some(bucket.uncached_sum.unwrap_or(0) + value);
            }
        }
        if let Some(value) = output_raw {
            bucket.output_sum = Some(bucket.output_sum.unwrap_or(0) + value);
        }
        if let Some(value) = reasoning_raw {
            bucket.reasoning_sum = Some(bucket.reasoning_sum.unwrap_or(0) + value);
        }
        if let Some(total) = total_input_value {
            if semantics == "includes_cache" || semantics == "excludes_cache" {
                bucket.total_input_sum = Some(bucket.total_input_sum.unwrap_or(0) + total);
                if let Some(cache_read) = cache_read_raw {
                    if total > 0 && cache_read <= total {
                        bucket.cache_hit_num += cache_read;
                        bucket.cache_hit_den += total;
                        bucket.cache_hit_count += 1;
                    }
                }
            }
        }
    }
    drop(rows);
    drop(stmt);
    let now = now_utc();
    let tx = db.transaction()?;
    if let Some(id) = source_id {
        tx.execute(
            "DELETE FROM daily_rollups WHERE timezone = ?1 AND source_id = ?2",
            params![timezone, id],
        )?;
    } else {
        tx.execute(
            "DELETE FROM daily_rollups WHERE timezone = ?1",
            params![timezone],
        )?;
    }
    for bucket in buckets.values() {
        let values = json!({
            "confirmedRequests": bucket.confirmed_requests,
            "verifiedUsageRecords": bucket.verified_usage_records,
            "inputSum": bucket.input_sum,
            "cacheReadSum": bucket.cache_read_sum,
            "cacheWriteSum": bucket.cache_write_sum,
            "uncachedSum": bucket.uncached_sum,
            "outputSum": bucket.output_sum,
            "reasoningSum": bucket.reasoning_sum,
            "totalInputSum": bucket.total_input_sum,
            "cacheHitNum": bucket.cache_hit_num,
            "cacheHitDen": bucket.cache_hit_den,
            "cacheHitCount": bucket.cache_hit_count
        });
        tx.execute(
            "INSERT OR REPLACE INTO daily_rollups
             (day, timezone, source_id, project_key, model, semantics, rule_version, values_json, updated_utc)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                bucket.day,
                timezone,
                bucket.source_id,
                bucket.project_key,
                bucket.model,
                bucket.semantics,
                RULE_VERSION,
                values.to_string(),
                now
            ],
        )?;
    }
    tx.commit()?;
    Ok(())
}

fn start_scan_job(
    db: &mut Connection,
    app: &AppHandle,
    source_id: &str,
    rebuild: bool,
) -> Result<String> {
    if source_state(db, source_id)?.is_none() {
        bail!("SOURCE_NOT_FOUND:{}", source_id);
    }
    let job_id = make_stable_id(
        "job",
        &[source_id, &now_ms().to_string(), &Uuid::new_v4().to_string()],
    );
    let control = Arc::new(JobControl::new());
    let prior_job_ids;
    {
        let mut state = lock_runtime();
        if !rebuild {
            if let Some(existing_id) = state.jobs_by_source.get(source_id).cloned() {
                if state.jobs.contains_key(&existing_id) {
                    return Ok(existing_id);
                }
            }
        }
        prior_job_ids = state
            .jobs
            .values()
            .filter(|job| job.source_id == source_id)
            .map(|job| job.job_id.clone())
            .collect::<Vec<String>>();
        state.jobs.insert(
            job_id.clone(),
            ActiveJob {
                job_id: job_id.clone(),
                source_id: source_id.to_string(),
                control: control.clone(),
            },
        );
        state
            .jobs_by_source
            .insert(source_id.to_string(), job_id.clone());
        if state.app.is_none() {
            state.app = Some(app.clone());
        }
    }
    if rebuild {
        let prior_controls = {
            let state = lock_runtime();
            prior_job_ids
                .iter()
                .filter_map(|prior_id| state.jobs.get(prior_id).map(|job| job.control.clone()))
                .collect::<Vec<Arc<JobControl>>>()
        };
        for prior_control in prior_controls {
            prior_control.cancel();
        }
    }
    let wait_job_ids = if rebuild { prior_job_ids } else { Vec::new() };
    let db_path = db_path_from_connection(db)?;
    let app_clone = app.clone();
    let source_owned = source_id.to_string();
    let job_owned = job_id.clone();
    thread::spawn(move || {
        run_scan_job(
            app_clone,
            db_path,
            source_owned,
            job_owned,
            rebuild,
            control,
            wait_job_ids,
        );
    });
    emit_scan_progress(
        app,
        json!({
            "jobId": job_id,
            "sourceId": source_id,
            "status": "queued",
            "scannedFiles": 0,
            "totalFiles": 0,
            "bytesRead": 0,
            "eventsIngested": 0,
            "errorCount": 0
        }),
    );
    Ok(job_id)
}

fn run_scan_job(
    app: AppHandle,
    db_path: PathBuf,
    source_id: String,
    job_id: String,
    rebuild: bool,
    control: Arc<JobControl>,
    wait_job_ids: Vec<String>,
) {
    for wait_id in wait_job_ids {
        loop {
            let still_running = lock_runtime().jobs.contains_key(&wait_id);
            if !still_running {
                break;
            }
            if control.is_cancelled() {
                break;
            }
            thread::sleep(Duration::from_millis(40));
        }
    }
    let finish = |status: &str, scanned: u64, total: u64, bytes: u64, events: u64, errors: u64, message: Option<&str>| {
        emit_scan_progress(
            &app,
            json!({
                "jobId": job_id,
                "sourceId": source_id,
                "status": status,
                "scannedFiles": scanned,
                "totalFiles": total,
                "bytesRead": bytes,
                "eventsIngested": events,
                "errorCount": errors,
                "message": message
            }),
        );
    };
    let result = (|| -> Result<Value> {
        if control.is_cancelled() {
            finish("cancelled", 0, 0, 0, 0, 0, Some("扫描已取消"));
            return Ok(json!({ "cancelled": true }));
        }
        let mut write_guard = Some(lock_scan_write());
        let mut db = crate::db::open(&db_path)?;
        enable_foreign_keys(&db)?;
        if let Some(root) = source_root_path(&db, &source_id)? {
            if !root.exists() {
                let now = now_utc();
                db.execute(
                    "UPDATE sources SET state = ?1, last_scan_utc = ?2, last_error = ?3 WHERE id = ?4",
                    params![
                        "offline",
                        now,
                        "授权目录当前不可访问（已保留历史索引，恢复后自动补采）",
                        source_id
                    ],
                )?;
                finish("error", 0, 0, 0, 0, 1, Some("目录离线或暂不可访问"));
                emit_source_health(&app, &db, &source_id);
                return Ok(json!({ "offline": true, "errorCount": 1 }));
            }
        } else {
            bail!("SOURCE_DENIED:{}", source_id);
        }
        finish("running", 0, 0, 0, 0, 0, None);
        let mut last_emit = Instant::now()
            .checked_sub(Duration::from_millis(SCAN_PROGRESS_THROTTLE_MS))
            .unwrap_or_else(Instant::now);
        let mut last_scanned = 0u64;
        let mut last_bytes = 0u64;
        let mut last_errors = 0u64;
        let app_progress = app.clone();
        let job_progress = job_id.clone();
        let source_progress = source_id.clone();
        let control_progress = control.clone();
        let mut progress = |scanned: u64, bytes: u64, errors: u64| -> bool {
            let should_pause = control_progress.paused.load(Ordering::SeqCst)
                && !control_progress.is_cancelled();
            if should_pause {
                emit_scan_progress(
                    &app_progress,
                    json!({
                        "jobId": job_progress,
                        "sourceId": source_progress,
                        "status": "paused",
                        "scannedFiles": scanned,
                        "totalFiles": scanned,
                        "bytesRead": bytes,
                        "eventsIngested": 0,
                        "errorCount": errors,
                        "message": "扫描已暂停"
                    }),
                );
                write_guard.take();
                control_progress.wait_if_paused();
                if write_guard.is_none() {
                    write_guard = Some(lock_scan_write());
                }
            } else {
                control_progress.wait_if_paused();
            }
            if control_progress.is_cancelled() {
                return false;
            }
            last_scanned = scanned;
            last_bytes = bytes;
            last_errors = errors;
            if last_emit.elapsed() >= Duration::from_millis(SCAN_PROGRESS_THROTTLE_MS) {
                last_emit = Instant::now();
                emit_scan_progress(
                    &app_progress,
                    json!({
                        "jobId": job_progress,
                        "sourceId": source_progress,
                        "status": "running",
                        "scannedFiles": scanned,
                        "totalFiles": scanned,
                        "bytesRead": bytes,
                        "eventsIngested": 0,
                        "errorCount": errors
                    }),
                );
            }
            true
        };
        let summary = crate::ingest::scan(&mut db, &source_id, rebuild, &mut progress)?;
        let cancelled = control.is_cancelled() || json_bool(&summary, &["cancelled"]);
        let scanned = json_u64(&summary, &["scannedFiles", "scanned_files"]).max(last_scanned);
        let total = json_u64(&summary, &["totalFiles", "total_files"]).max(scanned);
        let bytes = json_u64(&summary, &["bytesRead", "bytes_read"]).max(last_bytes);
        let events = json_u64(&summary, &["eventsIngested", "events_ingested"]);
        let errors = json_u64(&summary, &["errorCount", "error_count"]).max(last_errors);
        let session_ids = json_string_list(&summary, &["affectedSessionIds", "affected_session_ids"]);
        if cancelled {
            finish(
                "cancelled",
                scanned,
                total,
                bytes,
                events,
                errors,
                Some("扫描已取消"),
            );
        } else {
            let now = now_utc();
            db.execute(
                "UPDATE sources SET last_scan_utc = ?1, last_success_utc = ?2, last_error = NULL, state = CASE WHEN state = 'offline' THEN 'active' ELSE state END WHERE id = ?3",
                params![now, now, source_id],
            )?;
            if events > 0 || rebuild {
                let _ = rebuild_daily_rollups(&mut db, Some(&source_id));
            }
            restore_watch_diagnostic_if_needed(&db, &source_id);
            finish("completed", scanned, total, bytes, events, errors, None);
        }
        emit_source_health(&app, &db, &source_id);
        if events > 0 || rebuild || cancelled {
            emit_view_invalidated(&app, &ALL_VIEWS, Some(&source_id), Some(&session_ids));
        }
        Ok(summary)
    })();
    if let Err(err) = result {
        let message = err.to_string();
        {
            let _write_guard = lock_scan_write();
            if let Ok(db) = crate::db::open(&db_path) {
                let _ = db.execute(
                    "UPDATE sources SET last_scan_utc = ?1, last_error = ?2, state = CASE WHEN state = 'paused' THEN state ELSE 'error' END WHERE id = ?3",
                    params![now_utc(), message, source_id],
                );
                emit_source_health(&app, &db, &source_id);
            }
        }
        finish("error", 0, 0, 0, 0, 1, Some(&message));
    }
    let mut state = lock_runtime();
    state.jobs.remove(&job_id);
    if state.jobs_by_source.get(&source_id) == Some(&job_id) {
        state.jobs_by_source.remove(&source_id);
    }
}

fn handle_register_source(db: &mut Connection, app: &AppHandle, payload: &Value) -> Result<Value> {
    reject_frontend_paths(payload)?;
    let auth_token = param_str(payload, &["authToken", "auth_token"])
        .ok_or_else(|| anyhow!("SOURCE_DENIED:缺少目录授权令牌"))?;
    let requested_agent = param_str(payload, &["agent"])
        .ok_or_else(|| anyhow!("SOURCE_DENIED:缺少目录授权令牌"))?;
    if !is_known_agent(requested_agent) {
        bail!("SOURCE_DENIED:未知客户端类型");
    }
    let (_probe_agent, real_path, default_alias) = consume_directory_or_probe(auth_token)?;
    let agent = requested_agent.to_string();
    let scan_range_mode = param_str(payload, &["scanRangeMode", "scan_range_mode"]).unwrap_or("last_30_days");
    if !matches!(scan_range_mode, "last_30_days" | "all" | "since_date") {
        bail!("SOURCE_DENIED:无效扫描范围");
    }
    let scan_since = param_opt_string(payload, &["scanSinceUtc", "scan_since_utc"]);
    let root_alias = param_str(payload, &["rootAlias", "root_alias"])
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| {
            if default_alias.contains('·') {
                default_alias.clone()
            } else {
                format!("{} · {}", agent.to_uppercase(), default_alias)
            }
        });
    let source_id = upsert_source(
        db,
        &agent,
        &real_path,
        &root_alias,
        scan_range_mode,
        scan_since.as_deref(),
    )?;
    let job_id = start_scan_job(db, app, &source_id, false)?;
    if !lock_runtime().global_paused {
        if let Some(root) = source_root_path(db, &source_id)? {
            watch_source(&source_id, &root);
        }
    }
    ensure_supervisor();
    let source = load_source_record(db, &source_id)?
        .ok_or_else(|| anyhow!("SOURCE_NOT_FOUND:{}", source_id))?;
    emit_view_invalidated(app, &ALL_VIEWS, Some(&source_id), None);
    Ok(json!({ "source": source, "jobId": job_id }))
}

fn handle_scan_source(db: &mut Connection, app: &AppHandle, payload: &Value) -> Result<Value> {
    reject_frontend_paths(payload)?;
    let source_id = param_str(payload, &["sourceId", "source_id"])
        .ok_or_else(|| anyhow!("SOURCE_NOT_FOUND:"))?;
    let rebuild = param_bool(payload, &["rebuild"], false);
    let job_id = start_scan_job(db, app, source_id, rebuild)?;
    Ok(json!({ "jobId": job_id }))
}

fn handle_set_source_paused(db: &mut Connection, app: &AppHandle, payload: &Value) -> Result<Value> {
    let source_id = param_str(payload, &["sourceId", "source_id"])
        .ok_or_else(|| anyhow!("SOURCE_NOT_FOUND:"))?;
    let paused = param_bool(payload, &["paused"], false);
    let next_state = if paused { "paused" } else { "active" };
    pause_jobs_for_source(source_id, paused);
    let changed = db.execute(
        "UPDATE sources SET state = ?1 WHERE id = ?2",
        params![next_state, source_id],
    )?;
    if changed == 0 {
        pause_jobs_for_source(source_id, false);
        bail!("SOURCE_NOT_FOUND:{}", source_id);
    }
    if paused {
        unwatch_source(source_id);
    } else if !lock_runtime().global_paused {
        if let Some(root) = source_root_path(db, source_id)? {
            watch_source(source_id, &root);
        }
    }
    let updated = load_source_record(db, source_id)?
        .ok_or_else(|| anyhow!("SOURCE_NOT_FOUND:{}", source_id))?;
    emit_source_health(app, db, source_id);
    emit_view_invalidated(app, &["overview", "sources", "diagnostics"], Some(source_id), None);
    Ok(updated)
}

fn handle_update_source_range(db: &mut Connection, app: &AppHandle, payload: &Value) -> Result<Value> {
    let source_id = param_str(payload, &["sourceId", "source_id"])
        .ok_or_else(|| anyhow!("SOURCE_NOT_FOUND:"))?;
    let mode = param_str(payload, &["scanRangeMode", "scan_range_mode"])
        .ok_or_else(|| anyhow!("SOURCE_DENIED:无效扫描范围"))?;
    if !matches!(mode, "last_30_days" | "all" | "since_date") {
        bail!("SOURCE_DENIED:无效扫描范围");
    }
    let since = param_opt_string(payload, &["scanSinceUtc", "scan_since_utc"]);
    let changed = db.execute(
        "UPDATE sources SET scan_range_mode = ?1, scan_since_utc = ?2 WHERE id = ?3",
        params![mode, since, source_id],
    )?;
    if changed == 0 {
        bail!("SOURCE_NOT_FOUND:{}", source_id);
    }
    let updated = load_source_record(db, source_id)?
        .ok_or_else(|| anyhow!("SOURCE_NOT_FOUND:{}", source_id))?;
    emit_view_invalidated(app, &["sources"], Some(source_id), None);
    Ok(updated)
}

fn handle_remove_source(db: &mut Connection, app: &AppHandle, payload: &Value) -> Result<Value> {
    reject_frontend_paths(payload)?;
    let source_id = param_str(payload, &["sourceId", "source_id"])
        .ok_or_else(|| anyhow!("SOURCE_NOT_FOUND:"))?;
    cancel_jobs_for_source(Some(source_id));
    unwatch_source(source_id);
    let removed = db.execute("DELETE FROM sources WHERE id = ?1", params![source_id])?;
    emit_view_invalidated(app, &ALL_VIEWS, None, None);
    Ok(json!({
        "removed": removed > 0,
        "sourceFilesUntouched": true
    }))
}

fn handle_test_read_source(db: &Connection, payload: &Value) -> Result<Value> {
    let source_id = param_str(payload, &["sourceId", "source_id"])
        .ok_or_else(|| anyhow!("SOURCE_NOT_FOUND:"))?;
    let agent: Option<String> = db
        .query_row(
            "SELECT agent FROM sources WHERE id = ?1",
            params![source_id],
            |row| row.get(0),
        )
        .optional()?;
    let root = source_root_path(db, source_id)?;
    let (Some(agent), Some(root)) = (agent, root) else {
        return Ok(json!({
            "sourceId": source_id,
            "exists": false,
            "readableFiles": 0,
            "sampleFileAliases": [],
            "error": "未找到数据源路径"
        }));
    };
    if !root.exists() {
        return Ok(json!({
            "sourceId": source_id,
            "exists": false,
            "readableFiles": 0,
            "sampleFileAliases": [],
            "error": "目录当前不可访问"
        }));
    }
    let mut samples = Vec::new();
    let mut count = 0usize;
    for entry in WalkDir::new(&root).follow_links(false) {
        if count >= TEST_READ_MAX_FILES {
            break;
        }
        let Ok(entry) = entry else {
            continue;
        };
        if entry.file_type().is_symlink() || !entry.file_type().is_file() {
            continue;
        }
        let Ok(relative) = entry.path().strip_prefix(&root) else {
            continue;
        };
        let relative_text = relative.to_string_lossy().replace('\\', "/");
        if matches_file(&agent, &relative_text) {
            count += 1;
            if samples.len() < 5 {
                samples.push(relative_text);
            }
        }
    }
    Ok(json!({
        "sourceId": source_id,
        "exists": true,
        "readableFiles": count,
        "sampleFileAliases": samples,
        "error": Value::Null
    }))
}

fn handle_control_job(payload: &Value) -> Result<Value> {
    let job_id = param_str(payload, &["jobId", "job_id"]).unwrap_or("");
    let action = param_str(payload, &["action"]).unwrap_or("");
    Ok(json!(control_job_inner(job_id, action)))
}

fn handle_purge_index(db: &mut Connection, app: &AppHandle, payload: &Value) -> Result<Value> {
    reject_frontend_paths(payload)?;
    let confirmation = param_str(payload, &["confirmationToken", "confirmation_token"]).unwrap_or("");
    if confirmation != CONFIRM_PURGE {
        bail!("PURGE_CONFIRMATION_REQUIRED");
    }
    let source_raw = param_str(payload, &["sourceId", "source_id"]);
    let target_source = match source_raw {
        Some("all") | None => None,
        Some(id) => Some(id.to_string()),
    };
    let start_utc = param_opt_string(payload, &["startUtc", "start_utc"]);
    let end_utc = param_opt_string(payload, &["endUtc", "end_utc"]);
    let pause_ingestion = param_bool(payload, &["pauseIngestion", "pause_ingestion"], false);
    cancel_jobs_for_source(target_source.as_deref());
    let has_time_range = start_utc.is_some() || end_utc.is_some();
    let now = now_utc();
    let mut paused_source_ids: Vec<String> = Vec::new();
    let mut deleted_events = 0i64;
    let mut deleted_sessions = 0i64;
    let mut deleted_usage = 0i64;
    let mut deleted_tools = 0i64;
    {
        let tx = db.transaction()?;
        if target_source.is_none() && !has_time_range {
            deleted_usage = tx.execute("DELETE FROM usage_facts", [])? as i64;
            deleted_tools = tx.execute("DELETE FROM tool_calls", [])? as i64;
            tx.execute("DELETE FROM context_items", [])?;
            deleted_events = tx.execute("DELETE FROM events", [])? as i64;
            tx.execute("DELETE FROM turns", [])?;
            deleted_sessions = tx.execute("DELETE FROM sessions", [])? as i64;
            tx.execute("DELETE FROM snapshot_baselines", [])?;
            tx.execute("DELETE FROM daily_rollups", [])?;
            tx.execute("DELETE FROM issues", [])?;
            tx.execute("DELETE FROM imports", [])?;
            let mut stmt = tx.prepare("SELECT id FROM sources")?;
            let ids: Vec<String> = stmt
                .query_map([], |row| row.get(0))?
                .filter_map(|item| item.ok())
                .collect();
            drop(stmt);
            for id in ids {
                tx.execute(
                    "INSERT INTO purge_exclusions (id, source_id, start_utc, end_utc, purged_utc)
                     VALUES (?1, ?2, NULL, NULL, ?3)",
                    params![make_stable_id("pex", &[&id, &now]), id, now],
                )?;
                if pause_ingestion {
                    tx.execute("UPDATE sources SET state = 'paused' WHERE id = ?1", params![id])?;
                    paused_source_ids.push(id);
                }
            }
            if pause_ingestion {
                tx.execute(
                    "INSERT OR REPLACE INTO app_settings (key, value, updated_utc) VALUES ('global_paused', '1', ?1)",
                    params![now],
                )?;
            }
        } else if let Some(source_id) = target_source.as_ref() {
            if !has_time_range {
                deleted_usage = tx.execute(
                    "DELETE FROM usage_facts WHERE source_id = ?1",
                    params![source_id],
                )? as i64;
                deleted_tools = tx.execute(
                    "DELETE FROM tool_calls WHERE source_id = ?1",
                    params![source_id],
                )? as i64;
                tx.execute(
                    "DELETE FROM context_items WHERE source_id = ?1",
                    params![source_id],
                )?;
                deleted_events =
                    tx.execute("DELETE FROM events WHERE source_id = ?1", params![source_id])? as i64;
                tx.execute("DELETE FROM turns WHERE source_id = ?1", params![source_id])?;
                deleted_sessions = tx.execute(
                    "DELETE FROM sessions WHERE source_id = ?1",
                    params![source_id],
                )? as i64;
                tx.execute(
                    "DELETE FROM snapshot_baselines WHERE source_id = ?1",
                    params![source_id],
                )?;
                tx.execute(
                    "DELETE FROM daily_rollups WHERE source_id = ?1",
                    params![source_id],
                )?;
                tx.execute("DELETE FROM issues WHERE source_id = ?1", params![source_id])?;
                tx.execute(
                    "INSERT INTO purge_exclusions (id, source_id, start_utc, end_utc, purged_utc)
                     VALUES (?1, ?2, NULL, NULL, ?3)",
                    params![make_stable_id("pex", &[source_id, &now]), source_id, now],
                )?;
                if pause_ingestion {
                    tx.execute(
                        "UPDATE sources SET state = 'paused' WHERE id = ?1",
                        params![source_id],
                    )?;
                    paused_source_ids.push(source_id.clone());
                }
            }
        }
        if has_time_range {
            let mut clauses = vec!["1 = 1".to_string()];
            if target_source.is_some() {
                clauses.push("source_id = ?".to_string());
            }
            if start_utc.is_some() {
                clauses.push("time_utc >= ?".to_string());
            }
            if end_utc.is_some() {
                clauses.push("time_utc < ?".to_string());
            }
            let where_sql = clauses.join(" AND ");
            let mut bind: Vec<String> = Vec::new();
            if let Some(id) = &target_source {
                bind.push(id.clone());
            }
            if let Some(start) = &start_utc {
                bind.push(start.clone());
            }
            if let Some(end) = &end_utc {
                bind.push(end.clone());
            }
            let usage_sql = format!("DELETE FROM usage_facts WHERE {}", where_sql);
            deleted_usage = match bind.len() {
                0 => tx.execute(&usage_sql, [])? as i64,
                1 => tx.execute(&usage_sql, params![bind[0]])? as i64,
                2 => tx.execute(&usage_sql, params![bind[0], bind[1]])? as i64,
                _ => tx.execute(&usage_sql, params![bind[0], bind[1], bind[2]])? as i64,
            };
            let select_sql = format!("SELECT id FROM events WHERE {}", where_sql);
            let mut stmt = tx.prepare(&select_sql)?;
            let event_ids: Vec<String> = match bind.len() {
                0 => stmt
                    .query_map([], |row| row.get(0))?
                    .filter_map(|item| item.ok())
                    .collect(),
                1 => stmt
                    .query_map(params![bind[0]], |row| row.get(0))?
                    .filter_map(|item| item.ok())
                    .collect(),
                2 => stmt
                    .query_map(params![bind[0], bind[1]], |row| row.get(0))?
                    .filter_map(|item| item.ok())
                    .collect(),
                _ => stmt
                    .query_map(params![bind[0], bind[1], bind[2]], |row| row.get(0))?
                    .filter_map(|item| item.ok())
                    .collect(),
            };
            drop(stmt);
            for event_id in &event_ids {
                deleted_tools += tx.execute(
                    "DELETE FROM tool_calls WHERE begin_event_id = ?1 OR end_event_id = ?1",
                    params![event_id],
                )? as i64;
                tx.execute(
                    "DELETE FROM context_items WHERE event_id = ?1",
                    params![event_id],
                )?;
            }
            if !event_ids.is_empty() {
                let delete_sql = format!("DELETE FROM events WHERE {}", where_sql);
                deleted_events = match bind.len() {
                    0 => tx.execute(&delete_sql, [])? as i64,
                    1 => tx.execute(&delete_sql, params![bind[0]])? as i64,
                    2 => tx.execute(&delete_sql, params![bind[0], bind[1]])? as i64,
                    _ => tx.execute(&delete_sql, params![bind[0], bind[1], bind[2]])? as i64,
                };
            }
            deleted_sessions = tx.execute(
                "DELETE FROM sessions WHERE NOT EXISTS (SELECT 1 FROM events e WHERE e.session_id = sessions.id)",
                [],
            )? as i64;
            let exclusion_source = target_source.clone().unwrap_or_else(|| "all".to_string());
            tx.execute(
                "INSERT INTO purge_exclusions (id, source_id, start_utc, end_utc, purged_utc)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    make_stable_id(
                        "pex",
                        &[
                            &exclusion_source,
                            start_utc.as_deref().unwrap_or("min"),
                            end_utc.as_deref().unwrap_or("max"),
                            &now
                        ]
                    ),
                    exclusion_source,
                    start_utc,
                    end_utc,
                    now
                ],
            )?;
            if pause_ingestion {
                if let Some(source_id) = &target_source {
                    tx.execute(
                        "UPDATE sources SET state = 'paused' WHERE id = ?1",
                        params![source_id],
                    )?;
                    paused_source_ids.push(source_id.clone());
                }
            }
        }
        tx.commit()?;
    }
    if pause_ingestion && target_source.is_none() && !has_time_range {
        lock_runtime().global_paused = true;
        stop_all_watches();
        pause_all_jobs(true);
    }
    for source_id in &paused_source_ids {
        unwatch_source(source_id);
    }
    let _ = rebuild_daily_rollups(db, None);
    emit_view_invalidated(app, &ALL_VIEWS, None, None);
    Ok(json!({
        "deletedEvents": deleted_events,
        "deletedSessions": deleted_sessions,
        "deletedUsageFacts": deleted_usage,
        "deletedToolCalls": deleted_tools,
        "pausedSourceIds": paused_source_ids,
        "exclusionRecorded": true,
        "sourceFilesUntouched": true
    }))
}

fn handle_set_global_paused(db: &mut Connection, payload: &Value) -> Result<Value> {
    let paused = param_bool(payload, &["paused"], false);
    lock_runtime().global_paused = paused;
    pause_all_jobs(paused);
    set_setting(db, "global_paused", if paused { "1" } else { "0" })?;
    if paused {
        stop_all_watches();
    } else {
        start_watch_active_sources(db)?;
        ensure_supervisor();
    }
    Ok(json!({ "paused": paused }))
}

fn handle_get_global_paused(db: &Connection) -> Result<Value> {
    let paused = {
        let state = lock_runtime();
        if state.started {
            state.global_paused
        } else {
            load_global_paused(db)
        }
    };
    lock_runtime().global_paused = paused;
    Ok(json!({ "paused": paused }))
}

fn resume_incremental(app: &AppHandle, db_path: &Path) {
    if let Ok(mut db) = crate::db::open(db_path) {
        let _ = enable_foreign_keys(&db);
        let paused = load_global_paused(&db);
        lock_runtime().global_paused = paused;
        if paused {
            return;
        }
        let _ = start_watch_active_sources(&db);
        let ids: Vec<String> = {
            let mut collected = Vec::new();
            if let Ok(mut stmt) = db.prepare("SELECT id FROM sources WHERE state = 'active'") {
                if let Ok(rows) = stmt.query_map([], |row| row.get::<_, String>(0)) {
                    collected = rows.filter_map(|item| item.ok()).collect();
                }
            }
            collected
        };
        for source_id in ids {
            let _ = start_scan_job(&mut db, app, &source_id, false);
        }
    }
}

pub fn take_export(token: &str) -> Result<PathBuf> {
    lock_runtime()
        .export_tokens
        .remove(token)
        .ok_or_else(|| anyhow!("SOURCE_DENIED:导出目标令牌无效"))
}

pub fn start(app: AppHandle, path: PathBuf) {
    {
        let mut state = lock_runtime();
        state.app = Some(app.clone());
        state.db_path = Some(path.clone());
        state.started = true;
    }
    ensure_supervisor();
    resume_incremental(&app, &path);
}

pub fn handle(
    db: &mut Connection,
    cmd: &str,
    p: &Value,
    app: &AppHandle,
) -> Result<Value> {
    remember_app_and_path(app, db);
    enable_foreign_keys(db)?;
    let started = lock_runtime().started;
    if !started {
        let paused = load_global_paused(db);
        lock_runtime().global_paused = paused;
    }
    match normalize_cmd(cmd) {
        "probe_sources" => handle_probe_sources(p),
        "pick_directory" => handle_pick_directory(),
        "register_source" => handle_register_source(db, app, p),
        "list_sources" => Ok(Value::Array(list_source_records(db)?)),
        "scan_source" => handle_scan_source(db, app, p),
        "set_source_paused" => handle_set_source_paused(db, app, p),
        "update_source_range" => handle_update_source_range(db, app, p),
        "remove_source" => handle_remove_source(db, app, p),
        "test_read_source" => handle_test_read_source(db, p),
        "control_job" => handle_control_job(p),
        "pick_export_path" => handle_pick_export_path(p),
        "purge_index" => handle_purge_index(db, app, p),
        "set_global_paused" => handle_set_global_paused(db, p),
        "get_global_paused" => handle_get_global_paused(db),
        other => bail!("UNKNOWN_METHOD:{}", other),
    }
}

#[cfg(test)]
mod tests {
    use super::{
        default_candidates, lock_runtime, retry_missing_watchers, unwatch_source, watch_source,
        watch_slot_is_healthy, JobControl, RuntimeState, FORCE_WATCH_FAILURE, WATCH_ERROR_PREFIX,
    };
    use rusqlite::params;
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::Ordering;
    use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
    use std::thread;
    use std::time::Duration;
    use uuid::Uuid;

    fn watch_test_lock() -> MutexGuard<'static, ()> {
        static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
        LOCK.get_or_init(|| Mutex::new(()))
            .lock()
            .unwrap_or_else(|err| err.into_inner())
    }

    fn temp_dir(prefix: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("agentlens-{}-{}", prefix, Uuid::new_v4()));
        fs::create_dir_all(&dir).expect("temp dir");
        dir
    }

    fn reset_runtime(db_path: PathBuf) {
        super::stop_all_watches();
        FORCE_WATCH_FAILURE.store(false, Ordering::SeqCst);
        let mut state = lock_runtime();
        *state = RuntimeState::new();
        state.db_path = Some(db_path);
        state.started = true;
    }

    fn seed_source(db_path: &PathBuf, source_id: &str, root: &PathBuf) {
        let db = crate::db::open(db_path).expect("open synthetic db");
        db.execute(
            "INSERT INTO sources
             (id, agent, root_alias, adapter_version, capabilities_json, state, scan_range_mode, created_utc)
             VALUES (?1, 'codex', 'synthetic', 'codex-v1.0.0', '{}', 'active', 'all', '2026-01-01T00:00:00.000Z')",
            params![source_id],
        )
        .expect("insert source");
        db.execute(
            "INSERT INTO source_paths (source_id, real_root_path) VALUES (?1, ?2)",
            params![source_id, root.to_string_lossy().as_ref()],
        )
        .expect("insert path");
    }

    fn last_error(db_path: &PathBuf, source_id: &str) -> Option<String> {
        let db = crate::db::open(db_path).expect("open synthetic db");
        db.query_row(
            "SELECT last_error FROM sources WHERE id = ?1",
            params![source_id],
            |row| row.get::<_, Option<String>>(0),
        )
        .expect("last_error")
    }

    fn slot_healthy(source_id: &str, root: &PathBuf) -> bool {
        let state = lock_runtime();
        state
            .watches
            .get(source_id)
            .map(|slot| watch_slot_is_healthy(slot, root))
            .unwrap_or(false)
    }

    fn slot_count() -> usize {
        lock_runtime().watches.len()
    }

    #[test]
    fn default_candidates_keep_home_sources_and_gate_windows_paths() {
        let candidates = default_candidates();
        let display_paths: Vec<&str> = candidates.iter().map(|item| item.display_path).collect();
        assert!(display_paths.contains(&"~/.codex/sessions"));
        assert!(display_paths.contains(&"~/.cursor/projects"));
        assert!(display_paths.contains(&"~/.gemini/antigravity/brain"));
        #[cfg(windows)]
        {
            assert!(display_paths.contains(&"%APPDATA%/Antigravity"));
            assert!(display_paths.contains(&"%LOCALAPPDATA%/Antigravity"));
        }
        #[cfg(not(windows))]
        {
            assert_eq!(candidates.len(), 3);
            assert!(display_paths.iter().all(|path| {
                !path.contains("APPDATA") && !path.contains("AppData") && !path.contains("LOCALAPPDATA")
            }));
        }
    }

    #[test]
    fn pause_wait_releases_without_blocking_resume() {
        let control = Arc::new(JobControl::new());
        control.pause();
        let waiter = control.clone();
        let handle = thread::spawn(move || {
            waiter.wait_if_paused();
            waiter.is_cancelled()
        });
        thread::sleep(Duration::from_millis(30));
        control.resume();
        let cancelled = handle.join().expect("pause waiter");
        assert!(!cancelled);
    }

    #[test]
    fn watch_registration_failure_is_not_success_and_retries_after_recovery() {
        let _guard = watch_test_lock();
        let root = temp_dir("watch-recover");
        let db_path = root.join("agentlens.db");
        let source_id = "src_watch_recover";
        reset_runtime(db_path.clone());
        seed_source(&db_path, source_id, &root);

        FORCE_WATCH_FAILURE.store(true, Ordering::SeqCst);
        watch_source(source_id, &root);
        assert!(!slot_healthy(source_id, &root));
        let failed = last_error(&db_path, source_id).expect("watch diagnostic");
        assert!(failed.starts_with(WATCH_ERROR_PREFIX));
        assert_eq!(slot_count(), 1);

        watch_source(source_id, &root);
        assert_eq!(slot_count(), 1);
        assert!(!slot_healthy(source_id, &root));

        FORCE_WATCH_FAILURE.store(false, Ordering::SeqCst);
        retry_missing_watchers();
        assert!(slot_healthy(source_id, &root));
        assert_eq!(last_error(&db_path, source_id), None);
        assert_eq!(slot_count(), 1);

        watch_source(source_id, &root);
        retry_missing_watchers();
        assert_eq!(slot_count(), 1);
        assert!(slot_healthy(source_id, &root));

        unwatch_source(source_id);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn missing_directory_rebuilds_watch_after_restore() {
        let _guard = watch_test_lock();
        let parent = temp_dir("watch-missing");
        let root = parent.join("logs");
        fs::create_dir_all(&root).expect("logs dir");
        let db_path = parent.join("agentlens.db");
        let source_id = "src_watch_missing";
        reset_runtime(db_path.clone());
        seed_source(&db_path, source_id, &root);

        watch_source(source_id, &root);
        assert!(slot_healthy(source_id, &root));

        if fs::remove_dir_all(&root).is_err() {
            {
                let mut state = lock_runtime();
                if let Some(slot) = state.watches.get_mut(source_id) {
                    slot.watcher = None;
                    slot.watching = false;
                }
            }
            fs::remove_dir_all(&root).expect("remove watched dir");
        }
        retry_missing_watchers();
        assert!(!slot_healthy(source_id, &root));
        let missing = last_error(&db_path, source_id).expect("missing diagnostic");
        assert!(missing.starts_with(WATCH_ERROR_PREFIX));

        fs::create_dir_all(&root).expect("restore watched dir");
        retry_missing_watchers();
        assert!(slot_healthy(source_id, &root));
        assert_eq!(last_error(&db_path, source_id), None);
        assert_eq!(slot_count(), 1);

        unwatch_source(source_id);
        let _ = fs::remove_dir_all(&parent);
    }
}

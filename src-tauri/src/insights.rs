use anyhow::{anyhow, bail, Context, Result};
use chrono::{SecondsFormat, TimeZone, Utc};
use regex::Regex;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::OnceLock;

const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
const DEFAULT_PREVIEW_BYTES: i64 = 4 * 1024;
const MAX_PREVIEW_BYTES: i64 = 64 * 1024;
const ANCHOR_WINDOW_BYTES: i64 = 512;
const EXPORT_PAGE_LIMIT: i64 = 200;
const EXPORT_MAX_ROWS: usize = 10_000;
const REDACTION_POLICY: &str = "metadata_only_no_raw_text_v1（仅导出脱敏元数据与可验证计量数值，禁止包含原始提示词、工具输出或本地绝对路径；CSV 已启用公式注入转义）";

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

pub fn handle(db: &mut Connection, cmd: &str, p: &Value) -> Result<Value> {
    match normalize_cmd(cmd) {
        "query_tools_and_skills" => query_tools_and_skills(db, extract_filter(p)),
        "update_rule_setting" => update_rule_setting_cmd(db, p),
        "query_diagnostics" => {
            let source_id = json_opt_str(p, &["sourceId", "source_id"]);
            query_diagnostics(db, source_id.as_deref())
        }
        "read_evidence" => read_evidence_cmd(db, p),
        "export_report" | "export_diagnostic_bundle" => {
            let path = json_opt_str(p, &["targetPath", "target_path", "outputPath", "output_path"])
                .ok_or_else(|| anyhow!("EXPORT_REQUIRES_HOST_PATH"))?;
            handle_export(db, cmd, p, Path::new(&path))
        }
        other => bail!("UNKNOWN_METHOD:{other}"),
    }
}

pub fn handle_export(db: &mut Connection, cmd: &str, p: &Value, path: &Path) -> Result<Value> {
    if path.as_os_str().is_empty() {
        bail!("EXPORT_TARGET_REQUIRED");
    }
    match normalize_cmd(cmd) {
        "export_report" => export_filtered_report(db, p, path),
        "export_diagnostic_bundle" => export_diagnostic_bundle(db, path),
        other => bail!("UNKNOWN_EXPORT_METHOD:{other}"),
    }
}

fn normalize_cmd(cmd: &str) -> &str {
    cmd.strip_prefix("agentlens:").unwrap_or(cmd)
}

fn now_utc() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)
}

fn json_get<'a>(v: &'a Value, keys: &[&str]) -> Option<&'a Value> {
    for key in keys {
        if let Some(found) = v.get(*key) {
            return Some(found);
        }
    }
    None
}

fn json_opt_str(v: &Value, keys: &[&str]) -> Option<String> {
    match json_get(v, keys) {
        Some(Value::String(s)) if !s.is_empty() => Some(s.clone()),
        Some(Value::Number(n)) => Some(n.to_string()),
        _ => None,
    }
}

fn json_str_or<'a>(v: &'a Value, keys: &[&str], default: &'a str) -> String {
    json_opt_str(v, keys).unwrap_or_else(|| default.to_string())
}

fn json_bool(v: &Value, keys: &[&str], default: bool) -> bool {
    match json_get(v, keys) {
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_i64().unwrap_or(0) != 0,
        Some(Value::String(s)) => !s.is_empty() && s != "false" && s != "0",
        Some(Value::Null) | None => default,
        Some(_) => true,
    }
}

fn json_i64(v: &Value, keys: &[&str]) -> Option<i64> {
    match json_get(v, keys) {
        Some(Value::Number(n)) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)),
        Some(Value::String(s)) => s.parse::<i64>().ok(),
        _ => None,
    }
}

fn extract_filter(p: &Value) -> Value {
    match p.get("filter") {
        Some(Value::Object(_)) => p.get("filter").cloned().unwrap_or_else(|| json!({})),
        Some(Value::Null) | None => {
            if p.get("agent").is_some()
                || p.get("sourceId").is_some()
                || p.get("source_id").is_some()
                || p.get("projectKey").is_some()
            {
                p.clone()
            } else {
                json!({})
            }
        }
        Some(other) => other.clone(),
    }
}

fn filter_field(filter: &Value, keys: &[&str]) -> Option<String> {
    json_opt_str(filter, keys).filter(|s| s != "all")
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

fn make_stable_id(prefix: &str, parts: &[&str]) -> String {
    let mut hasher = Sha256::new();
    for part in parts {
        hasher.update(part.as_bytes());
        hasher.update(b"\x1f");
    }
    let digest = hex::encode(hasher.finalize());
    format!("{prefix}_{}", &digest[..20])
}

struct RedactionResult {
    text: String,
    redaction_count: i64,
    redaction_types: Vec<String>,
}

struct CompiledRule {
    name: &'static str,
    pattern: Regex,
    replacement: &'static str,
    sensitive_kv: bool,
}

fn redaction_rules() -> &'static [CompiledRule] {
    static RULES: OnceLock<Vec<CompiledRule>> = OnceLock::new();
    RULES.get_or_init(|| {
        vec![
            CompiledRule {
                name: "bearer_token",
                pattern: Regex::new(r"(?i)\bBearer\s+[A-Za-z0-9._\-+/=]{12,}").unwrap(),
                replacement: "Bearer [REDACTED_TOKEN]",
                sensitive_kv: false,
            },
            CompiledRule {
                name: "jwt",
                pattern: Regex::new(r"\beyJ[A-Za-z0-9_-]{8,}\.eyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}\b").unwrap(),
                replacement: "[REDACTED_JWT]",
                sensitive_kv: false,
            },
            CompiledRule {
                name: "openai_key",
                pattern: Regex::new(r"\bsk-(?:proj-|live-|test-)?[A-Za-z0-9_-]{16,}\b").unwrap(),
                replacement: "[REDACTED_API_KEY]",
                sensitive_kv: false,
            },
            CompiledRule {
                name: "github_token",
                pattern: Regex::new(r"\b(?:ghp|gho|ghu|ghs|ghr|github_pat)_[A-Za-z0-9_]{16,}\b").unwrap(),
                replacement: "[REDACTED_GH_TOKEN]",
                sensitive_kv: false,
            },
            CompiledRule {
                name: "google_api_key",
                pattern: Regex::new(r"\bAIza[0-9A-Za-z\-_]{24,}\b").unwrap(),
                replacement: "[REDACTED_GOOGLE_KEY]",
                sensitive_kv: false,
            },
            CompiledRule {
                name: "aws_access_key",
                pattern: Regex::new(r"\bAKIA[0-9A-Z]{16}\b").unwrap(),
                replacement: "[REDACTED_AWS_KEY]",
                sensitive_kv: false,
            },
            CompiledRule {
                name: "private_key_block",
                pattern: Regex::new(r"(?s)-----BEGIN [A-Z ]*PRIVATE KEY-----.*?-----END [A-Z ]*PRIVATE KEY-----").unwrap(),
                replacement: "[REDACTED_PRIVATE_KEY]",
                sensitive_kv: false,
            },
            CompiledRule {
                name: "sensitive_kv",
                pattern: Regex::new(r#"(?i)(\b(?:api[_-]?key|access[_-]?token|refresh[_-]?token|secret[_-]?key|client[_-]?secret|password|passwd|authorization|cookie)\b\s*[:=]\s*["']?)([^\s"',;}{]{6,})(["']?)"#).unwrap(),
                replacement: "",
                sensitive_kv: true,
            },
            CompiledRule {
                name: "email",
                pattern: Regex::new(r"\b[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}\b").unwrap(),
                replacement: "[REDACTED_EMAIL]",
                sensitive_kv: false,
            },
            CompiledRule {
                name: "windows_user_path",
                pattern: Regex::new(r#"(?i)[A-Za-z]:\\+Users\\+[^\\/:*?"'<>|\r\n\s]+"#).unwrap(),
                replacement: "<USER_HOME>",
                sensitive_kv: false,
            },
            CompiledRule {
                name: "windows_user_path_slash",
                pattern: Regex::new(r#"(?i)[A-Za-z]:(?:\\?/)+Users(?:\\?/)+[^\\/:*?"'<>|\r\n\s]+"#).unwrap(),
                replacement: "<USER_HOME>",
                sensitive_kv: false,
            },
            CompiledRule {
                name: "unix_user_path",
                pattern: Regex::new(r#"(?:\\?/)+(?:Users|home)(?:\\?/)+[^/\\\s"'`<>|]+"#).unwrap(),
                replacement: "<USER_HOME>",
                sensitive_kv: false,
            },
        ]
    })
}

fn redact_text(input: &str) -> RedactionResult {
    let mut text = input.to_string();
    let mut redaction_count = 0i64;
    let mut hit_types: Vec<String> = Vec::new();
    for rule in redaction_rules() {
        let mut rule_hits = 0i64;
        if rule.sensitive_kv {
            text = rule
                .pattern
                .replace_all(&text, |caps: &regex::Captures| {
                    rule_hits += 1;
                    format!(
                        "{}[REDACTED_SECRET]{}",
                        caps.get(1).map(|m| m.as_str()).unwrap_or(""),
                        caps.get(3).map(|m| m.as_str()).unwrap_or("")
                    )
                })
                .into_owned();
        } else {
            text = rule
                .pattern
                .replace_all(&text, |_: &regex::Captures| {
                    rule_hits += 1;
                    rule.replacement
                })
                .into_owned();
        }
        if rule_hits > 0 {
            redaction_count += rule_hits;
            hit_types.push(rule.name.to_string());
        }
    }
    text = text
        .chars()
        .filter(|ch| {
            let code = *ch as u32;
            !(code <= 0x08 || code == 0x0B || code == 0x0C || (0x0E..=0x1F).contains(&code) || code == 0x7F)
        })
        .collect();
    RedactionResult {
        text,
        redaction_count,
        redaction_types: hit_types,
    }
}

fn redact_diagnostic_string(input: &str) -> String {
    redact_text(input).text
}

fn escape_csv_cell(value: &Value) -> String {
    if value.is_null() {
        return String::new();
    }
    let mut text = match value {
        Value::String(s) => s.clone(),
        Value::Bool(b) => {
            if *b {
                "true".to_string()
            } else {
                "false".to_string()
            }
        }
        Value::Number(n) => n.to_string(),
        other => other.to_string(),
    };
    text = text.replace("\r\n", " ").replace(['\r', '\n'], " ");
    let trimmed_start = text.trim_start_matches(' ');
    let formula_start = trimmed_start
        .chars()
        .next()
        .map(|ch| matches!(ch, '=' | '+' | '-' | '@' | '\t' | '\r'))
        .unwrap_or(false);
    let raw_tab_or_cr = text.starts_with('\t') || text.starts_with('\r');
    if formula_start || raw_tab_or_cr {
        text = format!("'{text}");
    }
    if text.contains(['"', ',', '\n', '\r']) || text.starts_with('\'') {
        format!("\"{}\"", text.replace('"', "\"\""))
    } else {
        text
    }
}

fn strip_verbatim_prefix(path: &Path) -> PathBuf {
    let raw = path.to_string_lossy();
    if let Some(stripped) = raw.strip_prefix(r"\\?\") {
        if let Some(unc) = stripped.strip_prefix(r"UNC\") {
            return PathBuf::from(format!(r"\\{unc}"));
        }
        return PathBuf::from(stripped);
    }
    path.to_path_buf()
}

fn normalize_for_compare(path: &Path) -> String {
    let resolved = strip_verbatim_prefix(path);
    let text = resolved
        .to_string_lossy()
        .replace('/', std::path::MAIN_SEPARATOR_STR);
    if cfg!(windows) {
        text.to_lowercase()
    } else {
        text
    }
}

fn is_path_inside_root(candidate_resolved: &Path, root_resolved: &Path) -> bool {
    let cand = normalize_for_compare(candidate_resolved);
    let root = normalize_for_compare(root_resolved);
    if cand == root {
        return true;
    }
    let sep = std::path::MAIN_SEPARATOR;
    let root_with_sep = if root.ends_with(sep) {
        root
    } else {
        format!("{root}{sep}")
    };
    cand.starts_with(&root_with_sep)
}

fn resolve_real_path_safe(target_path: &Path) -> Option<PathBuf> {
    fs::canonicalize(target_path)
        .ok()
        .map(|p| strip_verbatim_prefix(&p))
}

fn lexical_resolve(approved_root: &Path, candidate_path: &Path) -> PathBuf {
    if candidate_path.is_absolute() {
        return candidate_path.to_path_buf();
    }
    let mut out = approved_root.to_path_buf();
    for component in candidate_path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(part) => out.push(part),
            Component::Prefix(_) | Component::RootDir => {
                out = PathBuf::from(component.as_os_str());
            }
        }
    }
    out
}

fn relative_unix(root_real: &Path, target_real: &Path) -> Option<String> {
    let root_norm = strip_verbatim_prefix(root_real);
    let target_norm = strip_verbatim_prefix(target_real);
    let rel = if cfg!(windows) {
        let root_s = root_norm.to_string_lossy().to_lowercase();
        let target_s = target_norm.to_string_lossy().to_lowercase();
        if target_s == root_s {
            String::new()
        } else {
            let prefix = if root_s.ends_with('\\') || root_s.ends_with('/') {
                root_s.clone()
            } else {
                format!("{root_s}\\")
            };
            if !target_s.starts_with(&prefix) {
                return None;
            }
            target_norm
                .to_string_lossy()
                .chars()
                .skip(root_norm.to_string_lossy().chars().count())
                .collect::<String>()
                .trim_start_matches(['\\', '/'])
                .to_string()
        }
    } else {
        target_norm
            .strip_prefix(&root_norm)
            .ok()?
            .to_string_lossy()
            .to_string()
    };
    if rel.starts_with("..") || Path::new(&rel).is_absolute() {
        return None;
    }
    Some(rel.replace('\\', "/"))
}

struct PathCheckResult {
    allowed: bool,
    resolved_path: Option<PathBuf>,
    reason: Option<&'static str>,
}

fn validate_path_within_root(approved_root: &Path, candidate_path: &Path) -> PathCheckResult {
    if approved_root.as_os_str().is_empty() || candidate_path.as_os_str().is_empty() {
        return PathCheckResult {
            allowed: false,
            resolved_path: None,
            reason: Some("SOURCE_DENIED"),
        };
    }
    let Some(root_real) = resolve_real_path_safe(approved_root) else {
        return PathCheckResult {
            allowed: false,
            resolved_path: None,
            reason: Some("NOT_FOUND"),
        };
    };
    let lexical_target = lexical_resolve(approved_root, candidate_path);
    let lexical_root = if approved_root.is_absolute() {
        approved_root.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|cwd| lexical_resolve(&cwd, approved_root))
            .unwrap_or_else(|_| approved_root.to_path_buf())
    };
    if !is_path_inside_root(&lexical_target, &lexical_root) {
        return PathCheckResult {
            allowed: false,
            resolved_path: None,
            reason: Some("SOURCE_DENIED"),
        };
    }
    if fs::symlink_metadata(&lexical_target).is_err() {
        return PathCheckResult {
            allowed: false,
            resolved_path: None,
            reason: Some("NOT_FOUND"),
        };
    }
    let Some(target_real) = resolve_real_path_safe(&lexical_target) else {
        return PathCheckResult {
            allowed: false,
            resolved_path: None,
            reason: Some("NOT_FOUND"),
        };
    };
    if !is_path_inside_root(&target_real, &root_real) {
        return PathCheckResult {
            allowed: false,
            resolved_path: None,
            reason: Some("SYMLINK_BLOCKED"),
        };
    }
    if relative_unix(&root_real, &target_real).is_none() {
        return PathCheckResult {
            allowed: false,
            resolved_path: None,
            reason: Some("SYMLINK_BLOCKED"),
        };
    }
    PathCheckResult {
        allowed: true,
        resolved_path: Some(target_real),
        reason: None,
    }
}

fn current_physical_id(path: &Path) -> Result<String> {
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
        let file = File::open(path)?;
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
            bail!("GetFileInformationByHandle failed");
        }
        let ino = ((info.file_index_high as u64) << 32) | (info.file_index_low as u64);
        return Ok(format!("{}:{}", info.volume_serial_number, ino));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let meta = fs::metadata(path)?;
        return Ok(format!("{}:{}", meta.dev(), meta.ino()));
    }
    #[cfg(not(any(windows, unix)))]
    {
        let meta = fs::metadata(path)?;
        Ok(format!("{}:0", meta.len()))
    }
}

fn physical_id_matches(stored: &str, path: &Path) -> bool {
    current_physical_id(path).map(|current| current == stored).unwrap_or(false)
}

fn compute_end_anchor_hash(file: &mut File, offset: i64) -> Option<String> {
    if offset <= 0 {
        return None;
    }
    let window_len = offset.min(ANCHOR_WINDOW_BYTES) as usize;
    let start = (offset - window_len as i64) as u64;
    if file.seek(SeekFrom::Start(start)).is_err() {
        return None;
    }
    let mut buf = vec![0u8; window_len];
    let n = file.read(&mut buf).ok()?;
    if n == 0 {
        return None;
    }
    Some(sha256_hex(&buf[..n]))
}

fn format_bytes(bytes: i64) -> String {
    if bytes < 0 {
        return "—".to_string();
    }
    if bytes == 0 {
        return "0 B".to_string();
    }
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    if bytes < 1024 * 1024 {
        return format!("{:.1} KiB", bytes as f64 / 1024.0);
    }
    if bytes < 1024 * 1024 * 1024 {
        return format!("{:.2} MiB", bytes as f64 / (1024.0 * 1024.0));
    }
    format!("{:.2} GiB", bytes as f64 / (1024.0 * 1024.0 * 1024.0))
}

fn parse_utc_millis(iso: &str) -> Option<i64> {
    if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(iso) {
        return Some(dt.timestamp_millis());
    }
    if let Ok(naive) = chrono::NaiveDateTime::parse_from_str(iso, "%Y-%m-%dT%H:%M:%S%.f") {
        return Some(Utc.from_utc_datetime(&naive).timestamp_millis());
    }
    if let Ok(naive) = chrono::NaiveDateTime::parse_from_str(iso, "%Y-%m-%d %H:%M:%S") {
        return Some(Utc.from_utc_datetime(&naive).timestamp_millis());
    }
    None
}

fn detect_local_timezone() -> String {
    if let Ok(tz) = std::env::var("TZ") {
        let trimmed = tz.trim().trim_start_matches(':');
        if trimmed.parse::<chrono_tz::Tz>().is_ok() {
            return trimmed.to_string();
        }
    }
    #[cfg(unix)]
    {
        if let Ok(link) = fs::read_link("/etc/localtime") {
            let text = link.to_string_lossy();
            if let Some(idx) = text.find("zoneinfo/") {
                let zone = &text[idx + "zoneinfo/".len()..];
                if zone.parse::<chrono_tz::Tz>().is_ok() {
                    return zone.to_string();
                }
            }
        }
        if let Ok(text) = fs::read_to_string("/etc/timezone") {
            let zone = text.trim();
            if zone.parse::<chrono_tz::Tz>().is_ok() {
                return zone.to_string();
            }
        }
    }
    let offset_secs = chrono::Local::now().offset().local_minus_utc();
    match offset_secs {
        28800 => "Asia/Shanghai".to_string(),
        32400 => "Asia/Tokyo".to_string(),
        0 => "UTC".to_string(),
        _ => "UTC".to_string(),
    }
}

fn format_local_time(iso_utc: &str, timezone: &str) -> String {
    let Some(ms) = parse_utc_millis(iso_utc) else {
        return "—".to_string();
    };
    let Some(utc) = chrono::DateTime::from_timestamp_millis(ms) else {
        return "—".to_string();
    };
    if let Ok(tz) = timezone.parse::<chrono_tz::Tz>() {
        return utc.with_timezone(&tz).format("%Y/%m/%d %H:%M:%S").to_string();
    }
    utc.format("%Y/%m/%d %H:%M:%S").to_string()
}

fn percentile(sorted: &[i64], p: f64) -> Option<i64> {
    if sorted.is_empty() {
        return None;
    }
    let idx = ((sorted.len() as f64 * p).ceil() as isize - 1)
        .max(0)
        .min(sorted.len() as isize - 1) as usize;
    Some(sorted[idx])
}

fn row_opt_string(row: &rusqlite::Row, idx: usize) -> rusqlite::Result<Option<String>> {
    row.get::<_, Option<String>>(idx)
}

fn row_i64(row: &rusqlite::Row, idx: usize) -> rusqlite::Result<i64> {
    match row.get::<_, Option<i64>>(idx)? {
        Some(v) => Ok(v),
        None => Ok(0),
    }
}

fn row_opt_i64(row: &rusqlite::Row, idx: usize) -> rusqlite::Result<Option<i64>> {
    row.get::<_, Option<i64>>(idx)
}

fn default_capabilities() -> Value {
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

fn adapter_version(agent: &str) -> &'static str {
    match agent {
        "codex" => "codex-v1.0.0",
        "cursor" => "cursor-v1.1.0",
        "antigravity" => "antigravity-v1.1.0",
        _ => "unknown",
    }
}

fn adapter_matches_file(agent: &str, relative_path: &str) -> bool {
    let normalized = relative_path.replace('\\', "/").to_lowercase();
    match agent {
        "codex" => {
            let base = normalized.rsplit('/').next().unwrap_or(&normalized);
            base.ends_with(".jsonl") && (base.starts_with("rollout-") || !normalized.contains("/."))
        }
        "cursor" => normalized.ends_with(".jsonl"),
        "antigravity" => {
            let trimmed = normalized.trim_start_matches("./").trim_start_matches('/');
            if trimmed.is_empty() {
                return false;
            }
            let base = trimmed.rsplit('/').next().unwrap_or(trimmed);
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

fn issue_hint(code: &str) -> &'static str {
    match code {
        "PARSE_ERROR" => "单行损坏已跳过并保留字节偏移，不影响后续行解析；可检查客户端写入是否中断。",
        "SCHEMA_CHANGED" => "关键字段类型与当前适配器版本不一致，对应指标已停止计算并降级为未知。",
        "PARTIAL_LINE" => "活动文件末尾尚未写入换行符，游标未前进，补齐后将自动解析。",
        "LINE_TOO_LONG" => "超大记录已流式跳过，建议在工具调用侧限制单次输出体积。",
        "DUPLICATE_RECORD" => "检测到同源同响应/偏移的重复记录，统计口径仅保留主事实。",
        "UNLINKED_TOOL_CALL" => "存在缺少调用 ID 的并发调用或孤立工具返回，已保留在未关联列表且不估算单次耗时。",
        "PERMISSION_DENIED" => "已触发指数退避重试（最长 60 秒），请确认文件未被独占锁定或当前用户有只读权限。",
        "MISSING_TIMESTAMP" => "已按文件字节偏移保持顺序，可在「未定日期」筛选下查看，不虚构日期与耗时。",
        "USAGE_CONFLICT" => "检测到缓存大于输入或明细与快照不一致，保留源端原始字段并禁止非法相减。",
        "INTEGER_OVERFLOW" => "非负 64 位整数字段异常，该项已置为未知并记录诊断。",
        "FILE_REPLACED" => "文件物理标识或内容锚点已变化，已建立新代次并拒绝基于旧定位回读原文。",
        "FILE_TRUNCATED" => "文件长度小于已提交偏移，已自动建立新代次并隔离重叠区间。",
        "QUEUE_OVERFLOW" => "单批变更超过 2,048 个文件上限，已标记目录待全量校对。",
        "SYMLINK_BLOCKED" => "检测到指向授权根目录之外的符号链接或重解析点，已按安全边界拒绝读取。",
        "SOURCE_DENIED" => "仅允许通过本机目录选择器或明确授权探测结果登记的数据源路径。",
        "DISK_FULL" => "SQLite 写入受阻，请释放本机应用数据目录空间后重试。",
        _ => "请检查数据源状态或重新扫描。",
    }
}

fn default_rule_settings() -> Vec<Value> {
    vec![
        json!({
            "ruleId": "repeated_read",
            "enabled": true,
            "label": "重复读取检测",
            "description": "同轮、同文件标识、相同范围和内容指纹重复读取达到阈值时提示",
            "thresholdJson": { "minCount": 3 }
        }),
        json!({
            "ruleId": "large_output",
            "enabled": true,
            "label": "大体积工具输出",
            "description": "单次工具结果达到估算 Token 或字节数阈值时提示分页或字段裁剪",
            "thresholdJson": { "minTokens": 8000, "minBytes": 32768 }
        }),
        json!({
            "ruleId": "tool_retry",
            "enabled": true,
            "label": "高频错误重试",
            "description": "相同工具与参数指纹在时间窗口内连续明确失败达到阈值时合并建议",
            "thresholdJson": { "minFailures": 2, "windowSeconds": 60 }
        }),
        json!({
            "ruleId": "low_usage_skill",
            "enabled": true,
            "label": "长期仅见目录的技能",
            "description": "覆盖足够天数和会话数后，仅见目录出现但未观察到明确读取时提示",
            "thresholdJson": { "minDays": 30, "minSessions": 10 }
        }),
    ]
}

fn merge_threshold(defaults: &Value, stored_json: &str) -> Value {
    let mut merged = defaults.clone();
    if let Ok(Value::Object(parsed)) = serde_json::from_str::<Value>(stored_json) {
        if let Some(obj) = merged.as_object_mut() {
            for (k, v) in parsed {
                if v.is_number() {
                    obj.insert(k, v);
                }
            }
        }
    }
    merged
}

fn get_rule_settings(db: &Connection) -> Result<Vec<Value>> {
    let mut stmt = db.prepare("SELECT rule_id, enabled, threshold_json FROM rule_settings")?;
    let mut stored: HashMap<String, (bool, String)> = HashMap::new();
    let rows = stmt.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, i64>(1)? != 0,
            row.get::<_, String>(2)?,
        ))
    })?;
    for row in rows {
        let (rule_id, enabled, threshold_json) = row?;
        stored.insert(rule_id, (enabled, threshold_json));
    }
    let mut out = Vec::new();
    for def in default_rule_settings() {
        let rule_id = def["ruleId"].as_str().unwrap_or("").to_string();
        if let Some((enabled, threshold_json)) = stored.get(&rule_id) {
            let mut item = def.clone();
            item["enabled"] = json!(*enabled);
            item["thresholdJson"] = merge_threshold(&def["thresholdJson"], threshold_json);
            out.push(item);
        } else {
            out.push(def);
        }
    }
    Ok(out)
}

fn threshold_number(rule: &Value, key: &str, default: f64) -> f64 {
    rule.get("thresholdJson")
        .and_then(|t| t.get(key))
        .and_then(|v| v.as_f64().or_else(|| v.as_i64().map(|n| n as f64)))
        .unwrap_or(default)
}

fn rule_enabled(rules: &[Value], rule_id: &str) -> Option<Value> {
    rules.iter().find(|r| r["ruleId"] == rule_id).cloned()
}

fn push_filter_clause(
    clauses: &mut Vec<String>,
    params_out: &mut Vec<String>,
    filter: &Value,
    source_col: &str,
) {
    if let Some(agent) = filter_field(filter, &["agent"]) {
        clauses.push("src.agent = ?".to_string());
        params_out.push(agent);
    }
    if let Some(source_id) = filter_field(filter, &["sourceId", "source_id"]) {
        clauses.push(format!("{source_col} = ?"));
        params_out.push(source_id);
    }
    if let Some(project_key) = filter_field(filter, &["projectKey", "project_key"]) {
        clauses.push("s.project_key = ?".to_string());
        params_out.push(project_key);
    }
}

fn bind_text_params(params_out: &[String]) -> Vec<&dyn rusqlite::ToSql> {
    params_out.iter().map(|s| s as &dyn rusqlite::ToSql).collect()
}

struct ToolAcc {
    tool: String,
    server: Option<String>,
    is_mcp: bool,
    agent: String,
    project_key: Option<String>,
    total: i64,
    success: i64,
    failure: i64,
    cancelled: i64,
    unknown: i64,
    orphan: i64,
    durations: Vec<i64>,
    result_lengths: Vec<i64>,
    arg_counts: HashMap<String, i64>,
    sample_event_ids: Vec<String>,
}

struct EvidenceAcc {
    kind: &'static str,
    name: String,
    agent: String,
    project_key: Option<String>,
    dir_count: i64,
    read_count: i64,
    invoke_count: i64,
    error_count: i64,
    seen_content_keys: HashSet<String>,
    duplicate_count: i64,
    last_seen_utc: Option<String>,
    sample_event_ids: Vec<String>,
}

fn map_evidence(acc: &EvidenceAcc) -> Value {
    let presence = if acc.read_count > 0 && acc.invoke_count > 0 {
        "read_and_invoke"
    } else if acc.invoke_count > 0 {
        "explicit_invoke"
    } else if acc.read_count > 0 {
        "explicit_read"
    } else {
        "directory_only"
    };
    let note = if presence == "directory_only" {
        "仅在目录/声明中出现，未观察到明确读取或调用（禁止虚构调用次数）".to_string()
    } else if presence == "explicit_read" {
        format!("观察到 {} 次明确读取", acc.read_count)
    } else {
        format!(
            "观察到明确使用证据（读取 {} / 调用 {}）",
            acc.read_count, acc.invoke_count
        )
    };
    json!({
        "kind": acc.kind,
        "name": redact_diagnostic_string(&acc.name),
        "agent": acc.agent,
        "projectKey": acc.project_key.as_ref().map(|s| redact_diagnostic_string(s)),
        "presenceStatus": presence,
        "directoryAppearances": acc.dir_count,
        "explicitReadCount": acc.read_count,
        "explicitInvokeCount": acc.invoke_count,
        "errorCount": acc.error_count,
        "duplicateContentCount": acc.duplicate_count,
        "lastSeenUtc": acc.last_seen_utc,
        "sampleEventIds": acc.sample_event_ids,
        "note": note
    })
}

fn query_tools_and_skills(db: &Connection, filter: Value) -> Result<Value> {
    let filter = crate::metrics::normalize_filter_json(&filter);
    let mut clauses = vec!["1 = 1".to_string()];
    let mut sql_params: Vec<String> = Vec::new();
    push_filter_clause(&mut clauses, &mut sql_params, &filter, "tc.source_id");
    if let Some(model) = filter_field(&filter, &["model"]) {
        clauses.push("s.model = ?".to_string());
        sql_params.push(model);
    }
    push_tool_time_filter(&mut clauses, &mut sql_params, &filter);
    let where_sql = clauses.join(" AND ");
    let sql = format!(
        "SELECT tc.id, tc.tool, tc.server, tc.is_mcp, src.agent, s.project_key,
                tc.status, tc.duration_ms, tc.result_length, tc.arg_fingerprint,
                tc.begin_event_id, tc.end_event_id
         FROM tool_calls tc
         JOIN sessions s ON s.id = tc.session_id
         JOIN sources src ON src.id = tc.source_id
         WHERE {where_sql}"
    );
    let mut stmt = db.prepare(&sql)?;
    let binds = bind_text_params(&sql_params);
    let mut tool_order: Vec<String> = Vec::new();
    let mut tool_map: HashMap<String, ToolAcc> = HashMap::new();
    let rows = stmt.query_map(binds.as_slice(), |row| {
        Ok((
            row.get::<_, String>(1)?,
            row_opt_string(row, 2)?,
            row_i64(row, 3)? != 0,
            row.get::<_, String>(4)?,
            row_opt_string(row, 5)?,
            row.get::<_, String>(6)?,
            row_opt_i64(row, 7)?,
            row_opt_i64(row, 8)?,
            row_opt_string(row, 9)?,
            row_opt_string(row, 10)?,
            row_opt_string(row, 11)?,
        ))
    })?;
    for row in rows {
        let (tool, server, is_mcp, agent, project_key, status, duration_ms, result_length, arg_fingerprint, begin_event_id, end_event_id) = row?;
        let key = format!(
            "{}|{}|{}|{}|{}",
            if is_mcp { 1 } else { 0 },
            server.clone().unwrap_or_default(),
            tool,
            agent,
            project_key.clone().unwrap_or_default()
        );
        if !tool_map.contains_key(&key) {
            tool_order.push(key.clone());
            tool_map.insert(
                key.clone(),
                ToolAcc {
                    tool: tool.clone(),
                    server: server.clone(),
                    is_mcp,
                    agent: agent.clone(),
                    project_key: project_key.clone(),
                    total: 0,
                    success: 0,
                    failure: 0,
                    cancelled: 0,
                    unknown: 0,
                    orphan: 0,
                    durations: Vec::new(),
                    result_lengths: Vec::new(),
                    arg_counts: HashMap::new(),
                    sample_event_ids: Vec::new(),
                },
            );
        }
        let acc = tool_map.get_mut(&key).unwrap();
        acc.total += 1;
        match status.as_str() {
            "success" => acc.success += 1,
            "failure" => acc.failure += 1,
            "cancelled" => acc.cancelled += 1,
            "orphan_result" => acc.orphan += 1,
            _ => acc.unknown += 1,
        }
        if let Some(d) = duration_ms {
            acc.durations.push(d);
        }
        if let Some(len) = result_length {
            acc.result_lengths.push(len);
        }
        if let Some(fp) = arg_fingerprint {
            *acc.arg_counts.entry(fp).or_insert(0) += 1;
        }
        if let Some(ev_id) = begin_event_id.or(end_event_id) {
            if acc.sample_event_ids.len() < 5 && !acc.sample_event_ids.contains(&ev_id) {
                acc.sample_event_ids.push(ev_id);
            }
        }
    }
    let mut mcp_tools = Vec::new();
    let mut shell_and_builtin = Vec::new();
    for key in tool_order {
        let mut acc = tool_map.remove(&key).unwrap();
        acc.durations.sort();
        let known_den = acc.success + acc.failure;
        let mut repeated_calls = 0i64;
        for cnt in acc.arg_counts.values() {
            if *cnt > 1 {
                repeated_calls += *cnt - 1;
            }
        }
        let avg_result = if acc.result_lengths.is_empty() {
            None
        } else {
            let sum: i64 = acc.result_lengths.iter().sum();
            Some(((sum as f64) / (acc.result_lengths.len() as f64)).round() as i64)
        };
        let max_result = acc.result_lengths.iter().copied().max();
        let row = json!({
            "tool": redact_diagnostic_string(&acc.tool),
            "server": acc.server.as_ref().map(|s| redact_diagnostic_string(s)),
            "isMcp": acc.is_mcp,
            "agent": acc.agent,
            "projectKey": acc.project_key.as_ref().map(|s| redact_diagnostic_string(s)),
            "totalCalls": acc.total,
            "successCount": acc.success,
            "failureCount": acc.failure,
            "cancelledCount": acc.cancelled,
            "unknownCount": acc.unknown,
            "orphanCount": acc.orphan,
            "knownSuccessRate": if known_den > 0 { json!(acc.success as f64 / known_den as f64) } else { Value::Null },
            "medianDurationMs": percentile(&acc.durations, 0.5),
            "p95DurationMs": percentile(&acc.durations, 0.95),
            "avgResultLength": avg_result,
            "maxResultLength": max_result,
            "repeatRate": if acc.total > 0 { json!(repeated_calls as f64 / acc.total as f64) } else { Value::Null },
            "sampleEventIds": acc.sample_event_ids
        });
        if acc.is_mcp {
            mcp_tools.push(row);
        } else {
            shell_and_builtin.push(row);
        }
    }
    mcp_tools.sort_by(|a, b| b["totalCalls"].as_i64().cmp(&a["totalCalls"].as_i64()));
    shell_and_builtin.sort_by(|a, b| b["totalCalls"].as_i64().cmp(&a["totalCalls"].as_i64()));

    let mut ci_clauses = vec!["ci.item_name IS NOT NULL".to_string()];
    let mut ci_params: Vec<String> = Vec::new();
    push_filter_clause(&mut ci_clauses, &mut ci_params, &filter, "ci.source_id");
    let ci_sql = format!(
        "SELECT ci.event_id, ci.category, ci.item_name, ci.evidence_kind, ci.content_key,
                src.agent, s.project_key, e.time_utc
         FROM context_items ci
         JOIN events e ON e.id = ci.event_id
         JOIN sessions s ON s.id = ci.session_id
         JOIN sources src ON src.id = ci.source_id
         WHERE {}",
        ci_clauses.join(" AND ")
    );
    let mut skill_order: Vec<String> = Vec::new();
    let mut file_order: Vec<String> = Vec::new();
    let mut skill_map: HashMap<String, EvidenceAcc> = HashMap::new();
    let mut file_map: HashMap<String, EvidenceAcc> = HashMap::new();
    {
        let mut stmt = db.prepare(&ci_sql)?;
        let binds = bind_text_params(&ci_params);
        let rows = stmt.query_map(binds.as_slice(), |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row_opt_string(row, 3)?,
                row.get::<_, String>(4)?,
                row.get::<_, String>(5)?,
                row_opt_string(row, 6)?,
                row_opt_string(row, 7)?,
            ))
        })?;
        for row in rows {
            let (event_id, category, item_name, evidence_kind, content_key, agent, project_key, time_utc) = row?;
            let is_skill = category == "skill_catalog" || category == "skill_body";
            let key = format!(
                "{}|{}|{}",
                item_name,
                agent,
                project_key.clone().unwrap_or_default()
            );
            let (order, map, kind) = if is_skill {
                (&mut skill_order, &mut skill_map, "skill")
            } else {
                (&mut file_order, &mut file_map, "file")
            };
            if !map.contains_key(&key) {
                order.push(key.clone());
                map.insert(
                    key.clone(),
                    EvidenceAcc {
                        kind,
                        name: item_name,
                        agent,
                        project_key,
                        dir_count: 0,
                        read_count: 0,
                        invoke_count: 0,
                        error_count: 0,
                        seen_content_keys: HashSet::new(),
                        duplicate_count: 0,
                        last_seen_utc: None,
                        sample_event_ids: Vec::new(),
                    },
                );
            }
            let acc = map.get_mut(&key).unwrap();
            match evidence_kind.as_deref() {
                Some("directory_only") => acc.dir_count += 1,
                Some("explicit_read") => acc.read_count += 1,
                Some("explicit_invoke") => acc.invoke_count += 1,
                Some("error") => acc.error_count += 1,
                _ => {}
            }
            if acc.seen_content_keys.contains(&content_key) {
                acc.duplicate_count += 1;
            } else {
                acc.seen_content_keys.insert(content_key);
            }
            if let Some(ts) = time_utc {
                if acc.last_seen_utc.as_ref().map(|cur| ts > *cur).unwrap_or(true) {
                    acc.last_seen_utc = Some(ts);
                }
            }
            if acc.sample_event_ids.len() < 5 && !acc.sample_event_ids.contains(&event_id) {
                acc.sample_event_ids.push(event_id);
            }
        }
    }

    let file_sql = format!(
        "SELECT tc.file_key, src.agent, s.project_key, tc.status, tc.result_fingerprint,
                tc.begin_event_id, tc.end_event_id, tc.begin_time_utc
         FROM tool_calls tc
         JOIN sessions s ON s.id = tc.session_id
         JOIN sources src ON src.id = tc.source_id
         WHERE tc.file_key IS NOT NULL AND {where_sql}"
    );
    {
        let mut stmt = db.prepare(&file_sql)?;
        let binds = bind_text_params(&sql_params);
        let rows = stmt.query_map(binds.as_slice(), |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row_opt_string(row, 2)?,
                row.get::<_, String>(3)?,
                row_opt_string(row, 4)?,
                row_opt_string(row, 5)?,
                row_opt_string(row, 6)?,
                row_opt_string(row, 7)?,
            ))
        })?;
        for row in rows {
            let (file_key, agent, project_key, status, result_fingerprint, begin_event_id, end_event_id, begin_time_utc) = row?;
            let key = format!(
                "{}|{}|{}",
                file_key,
                agent,
                project_key.clone().unwrap_or_default()
            );
            if !file_map.contains_key(&key) {
                file_order.push(key.clone());
                file_map.insert(
                    key.clone(),
                    EvidenceAcc {
                        kind: "file",
                        name: file_key,
                        agent,
                        project_key,
                        dir_count: 0,
                        read_count: 0,
                        invoke_count: 0,
                        error_count: 0,
                        seen_content_keys: HashSet::new(),
                        duplicate_count: 0,
                        last_seen_utc: None,
                        sample_event_ids: Vec::new(),
                    },
                );
            }
            let acc = file_map.get_mut(&key).unwrap();
            if status == "failure" {
                acc.error_count += 1;
            }
            if let Some(fp) = result_fingerprint {
                if acc.seen_content_keys.contains(&fp) {
                    acc.duplicate_count += 1;
                } else {
                    acc.seen_content_keys.insert(fp);
                }
            }
            if let Some(ts) = begin_time_utc {
                if acc.last_seen_utc.as_ref().map(|cur| ts > *cur).unwrap_or(true) {
                    acc.last_seen_utc = Some(ts);
                }
            }
            if let Some(ev_id) = begin_event_id.or(end_event_id) {
                if acc.sample_event_ids.len() < 5 && !acc.sample_event_ids.contains(&ev_id) {
                    acc.sample_event_ids.push(ev_id);
                }
            }
        }
    }

    let skills: Vec<Value> = skill_order
        .iter()
        .filter_map(|k| skill_map.get(k).map(map_evidence))
        .collect();
    let files: Vec<Value> = file_order
        .iter()
        .filter_map(|k| file_map.get(k).map(map_evidence))
        .collect();
    let rule_settings = get_rule_settings(db)?;
    let clues = evaluate_optimization_clues(db, &filter, &skills, &rule_settings)?;
    Ok(json!({
        "mcpTools": mcp_tools,
        "shellAndBuiltinTools": shell_and_builtin,
        "files": files,
        "skills": skills,
        "clues": clues,
        "ruleSettings": rule_settings
    }))
}

fn evaluate_optimization_clues(
    db: &Connection,
    filter: &Value,
    skills: &[Value],
    rule_settings: &[Value],
) -> Result<Vec<Value>> {
    let mut clues = Vec::new();
    let mut base_clauses = vec!["1 = 1".to_string()];
    let mut base_params: Vec<String> = Vec::new();
    push_filter_clause(&mut base_clauses, &mut base_params, filter, "s.source_id");
    let base_where = base_clauses.join(" AND ");

    if let Some(rep_rule) = rule_enabled(rule_settings, "repeated_read") {
        if json_bool(&rep_rule, &["enabled"], true) {
            let min_count = threshold_number(&rep_rule, "minCount", 3.0) as i64;
            let sql = format!(
                "SELECT tc.session_id, tc.turn_id, tc.file_key, COALESCE(tc.range_key, 'full') AS range_key,
                        tc.result_fingerprint, src.agent, s.project_key,
                        COUNT(*) AS cnt,
                        SUM(COALESCE(tc.result_length, 0)) AS total_bytes,
                        MIN(COALESCE(tc.result_length, 0)) AS first_bytes,
                        GROUP_CONCAT(COALESCE(tc.end_event_id, tc.begin_event_id)) AS event_ids
                 FROM tool_calls tc
                 JOIN sessions s ON s.id = tc.session_id
                 JOIN sources src ON src.id = tc.source_id
                 WHERE tc.file_key IS NOT NULL
                   AND tc.result_fingerprint IS NOT NULL
                   AND tc.truncated = 0
                   AND {base_where}
                 GROUP BY tc.session_id, COALESCE(tc.turn_id, 'no_turn'), tc.file_key, COALESCE(tc.range_key, 'full'), tc.result_fingerprint
                 HAVING COUNT(*) >= ?"
            );
            let mut stmt = db.prepare(&sql)?;
            let params_owned = base_params.clone();
            let mut binds: Vec<&dyn rusqlite::ToSql> = params_owned.iter().map(|s| s as &dyn rusqlite::ToSql).collect();
            binds.push(&min_count);
            let rows = stmt.query_map(binds.as_slice(), |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row_opt_string(row, 1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, String>(5)?,
                    row_opt_string(row, 6)?,
                    row_i64(row, 7)?,
                    row_i64(row, 8)?,
                    row_i64(row, 9)?,
                    row_opt_string(row, 10)?,
                ))
            })?;
            for row in rows {
                let (session_id, turn_id, file_key, range_key, fingerprint, agent, project_key, cnt, total_bytes, first_bytes, event_ids) = row?;
                let ev_ids: Vec<String> = event_ids
                    .unwrap_or_default()
                    .split(',')
                    .filter(|s| !s.is_empty())
                    .map(|s| s.to_string())
                    .collect();
                let repeated_bytes = (total_bytes - first_bytes).max(0);
                let safe_file = redact_diagnostic_string(&file_key);
                clues.push(json!({
                    "id": make_stable_id("clue", &["repeated_read", &session_id, turn_id.as_deref().unwrap_or("none"), &file_key, &fingerprint]),
                    "ruleId": "repeated_read",
                    "severity": "warning",
                    "title": format!("同轮重复读取文件：{safe_file}"),
                    "description": format!("在同一轮次内对相同范围 ({range_key}) 读取到相同内容指纹 {cnt} 次，首读后重复返回 {}。", format_bytes(repeated_bytes)),
                    "agent": agent,
                    "projectKey": project_key.as_ref().map(|s| redact_diagnostic_string(s)),
                    "sessionId": session_id,
                    "metricSummary": format!("重复 {cnt} 次 · 冗余返回 {}", format_bytes(repeated_bytes)),
                    "limitationNote": "已排除 truncated 截断记录；实际 Token 节省需经控制变量实测验证，不与其他规则累加节省量。",
                    "evidenceEventIds": ev_ids
                }));
            }
        }
    }

    if let Some(large_rule) = rule_enabled(rule_settings, "large_output") {
        if json_bool(&large_rule, &["enabled"], true) {
            let min_tokens = threshold_number(&large_rule, "minTokens", 8000.0) as i64;
            let min_bytes = threshold_number(&large_rule, "minBytes", 32768.0) as i64;
            let sql = format!(
                "SELECT ci.event_id, ci.session_id, ci.length_bytes, ci.token_estimate,
                        src.agent, s.project_key, e.summary
                 FROM context_items ci
                 JOIN events e ON e.id = ci.event_id
                 JOIN sessions s ON s.id = ci.session_id
                 JOIN sources src ON src.id = ci.source_id
                 WHERE ci.category = 'tool_output'
                   AND (ci.length_bytes >= ? OR COALESCE(ci.token_estimate, 0) >= ?)
                   AND {base_where}
                 ORDER BY ci.length_bytes DESC
                 LIMIT 30"
            );
            let mut stmt = db.prepare(&sql)?;
            let mut binds: Vec<&dyn rusqlite::ToSql> = Vec::new();
            binds.push(&min_bytes);
            binds.push(&min_tokens);
            for p in &base_params {
                binds.push(p);
            }
            let rows = stmt.query_map(binds.as_slice(), |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row_i64(row, 2)?,
                    row_opt_i64(row, 3)?,
                    row.get::<_, String>(4)?,
                    row_opt_string(row, 5)?,
                    row.get::<_, String>(6)?,
                ))
            })?;
            for row in rows {
                let (event_id, session_id, length_bytes, token_estimate, agent, project_key, summary) = row?;
                let safe_summary = redact_diagnostic_string(&summary);
                let token_part = token_estimate
                    .map(|t| format!(" · ≈ {t} Token"))
                    .unwrap_or_default();
                clues.push(json!({
                    "id": make_stable_id("clue", &["large_output", &event_id]),
                    "ruleId": "large_output",
                    "severity": "warning",
                    "title": format!("大体积工具输出 ({})", format_bytes(length_bytes)),
                    "description": format!("{safe_summary}，达到大输出阈值（≥ {min_tokens} 估算 Token 或 ≥ {}），建议分页、过滤字段或限定行数。", format_bytes(min_bytes)),
                    "agent": agent,
                    "projectKey": project_key.as_ref().map(|s| redact_diagnostic_string(s)),
                    "sessionId": session_id,
                    "metricSummary": format!("{}{token_part}", format_bytes(length_bytes)),
                    "limitationNote": "字节阈值不直接换算为供应商计费 Token。",
                    "evidenceEventIds": [event_id]
                }));
            }
        }
    }

    if let Some(retry_rule) = rule_enabled(rule_settings, "tool_retry") {
        if json_bool(&retry_rule, &["enabled"], true) {
            let min_failures = threshold_number(&retry_rule, "minFailures", 2.0) as usize;
            let window_ms = (threshold_number(&retry_rule, "windowSeconds", 60.0) * 1000.0) as i64;
            let sql = format!(
                "SELECT tc.session_id, tc.tool, tc.server, tc.arg_fingerprint,
                        src.agent, s.project_key,
                        COALESCE(tc.end_event_id, tc.begin_event_id) AS event_id,
                        COALESCE(tc.end_time_utc, tc.begin_time_utc) AS ts_utc
                 FROM tool_calls tc
                 JOIN sessions s ON s.id = tc.session_id
                 JOIN sources src ON src.id = tc.source_id
                 WHERE tc.status = 'failure'
                   AND tc.arg_fingerprint IS NOT NULL
                   AND {base_where}
                 ORDER BY tc.session_id, tc.tool, tc.arg_fingerprint, ts_utc ASC"
            );
            let mut stmt = db.prepare(&sql)?;
            let binds = bind_text_params(&base_params);
            let rows = stmt.query_map(binds.as_slice(), |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row_opt_string(row, 2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                    row_opt_string(row, 5)?,
                    row_opt_string(row, 6)?,
                    row_opt_string(row, 7)?,
                ))
            })?;
            let mut group_order: Vec<String> = Vec::new();
            let mut grouped: HashMap<String, Vec<(String, String, Option<String>, String, String, Option<String>, Option<String>, Option<String>)>> = HashMap::new();
            for row in rows {
                let item = row?;
                let key = format!(
                    "{}|{}|{}|{}",
                    item.0,
                    item.2.clone().unwrap_or_default(),
                    item.1,
                    item.3
                );
                if !grouped.contains_key(&key) {
                    group_order.push(key.clone());
                }
                grouped.entry(key).or_default().push(item);
            }
            for key in group_order {
                let list = grouped.remove(&key).unwrap_or_default();
                if list.len() < min_failures {
                    continue;
                }
                let mut matched_events: Vec<String> = Vec::new();
                for i in 0..list.len() {
                    let t0 = list[i].7.as_deref().and_then(parse_utc_millis);
                    let mut cluster = vec![&list[i]];
                    for j in (i + 1)..list.len() {
                        let tj = list[j].7.as_deref().and_then(parse_utc_millis);
                        if let (Some(a), Some(b)) = (t0, tj) {
                            if b - a <= window_ms {
                                cluster.push(&list[j]);
                            }
                        }
                    }
                    if cluster.len() >= min_failures {
                        for c in cluster {
                            if let Some(ev) = &c.6 {
                                if !matched_events.contains(ev) {
                                    matched_events.push(ev.clone());
                                }
                            }
                        }
                        break;
                    }
                }
                if matched_events.len() >= min_failures {
                    let first = &list[0];
                    let tool_label = if let Some(server) = &first.2 {
                        format!("{}/{}", redact_diagnostic_string(server), redact_diagnostic_string(&first.1))
                    } else {
                        redact_diagnostic_string(&first.1)
                    };
                    let window_seconds = (window_ms as f64 / 1000.0).round() as i64;
                    clues.push(json!({
                        "id": make_stable_id("clue", &["tool_retry", &key]),
                        "ruleId": "tool_retry",
                        "severity": "warning",
                        "title": format!("工具连续失败重试：{tool_label}"),
                        "description": format!("相同工具与参数指纹在 {window_seconds} 秒内明确失败 {} 次，已合并为一条诊断建议。", matched_events.len()),
                        "agent": first.4,
                        "projectKey": first.5.as_ref().map(|s| redact_diagnostic_string(s)),
                        "sessionId": first.0,
                        "metricSummary": format!("{} 次明确失败 / {window_seconds}s 内", matched_events.len()),
                        "limitationNote": "仅统计有明确失败标记的调用，不包含取消或未知结果。",
                        "evidenceEventIds": matched_events
                    }));
                }
            }
        }
    }

    if let Some(skill_rule) = rule_enabled(rule_settings, "low_usage_skill") {
        if json_bool(&skill_rule, &["enabled"], true) {
            let min_days = threshold_number(&skill_rule, "minDays", 30.0);
            let min_sessions = threshold_number(&skill_rule, "minSessions", 10.0) as i64;
            let sql = format!(
                "SELECT MIN(s.start_utc) AS min_ts, MAX(s.end_utc) AS max_ts, COUNT(*) AS ses_cnt
                 FROM sessions s
                 JOIN sources src ON src.id = s.source_id
                 WHERE {base_where}"
            );
            let mut stmt = db.prepare(&sql)?;
            let binds = bind_text_params(&base_params);
            let span = stmt.query_row(binds.as_slice(), |row| {
                Ok((
                    row_opt_string(row, 0)?,
                    row_opt_string(row, 1)?,
                    row_i64(row, 2)?,
                ))
            })?;
            let ses_cnt = span.2;
            let span_days = match (span.0.as_deref().and_then(parse_utc_millis), span.1.as_deref().and_then(parse_utc_millis)) {
                (Some(min_ts), Some(max_ts)) => (max_ts - min_ts) as f64 / 86_400_000.0,
                _ => 0.0,
            };
            if ses_cnt >= min_sessions && span_days >= min_days {
                for sk in skills {
                    let dir_count = sk["directoryAppearances"].as_i64().unwrap_or(0);
                    let read_count = sk["explicitReadCount"].as_i64().unwrap_or(0);
                    let invoke_count = sk["explicitInvokeCount"].as_i64().unwrap_or(0);
                    if dir_count > 0 && read_count == 0 && invoke_count == 0 {
                        let name = sk["name"].as_str().unwrap_or("");
                        let agent = sk["agent"].as_str().unwrap_or("");
                        let project_key = sk["projectKey"].as_str();
                        clues.push(json!({
                            "id": make_stable_id("clue", &["low_usage_skill", agent, name, project_key.unwrap_or("all")]),
                            "ruleId": "low_usage_skill",
                            "severity": "info",
                            "title": format!("技能「{name}」长期未观察到读取"),
                            "description": format!("在已覆盖 {} 天、{ses_cnt} 个会话范围内，该技能目录出现 {dir_count} 次，但未观察到明确读取或显式调用。", span_days.floor() as i64),
                            "agent": agent,
                            "projectKey": sk["projectKey"].clone(),
                            "sessionId": Value::Null,
                            "metricSummary": format!("目录出现 {dir_count} 次 · 明确读取 0 次"),
                            "limitationNote": "仅表示「未观察到读取」，不能据此断言从未使用，本工具亦不会执行删除操作。",
                            "evidenceEventIds": sk["sampleEventIds"].clone()
                        }));
                    }
                }
            }
        }
    }
    Ok(clues)
}

fn update_rule_setting_cmd(db: &mut Connection, p: &Value) -> Result<Value> {
    let rule_id = json_opt_str(p, &["ruleId", "rule_id"]).ok_or_else(|| anyhow!("RULE_ID_REQUIRED"))?;
    let enabled = json_bool(p, &["enabled"], false);
    let existing = get_rule_settings(db)?;
    let existing_threshold = existing
        .iter()
        .find(|r| r["ruleId"] == rule_id)
        .map(|r| r["thresholdJson"].clone())
        .unwrap_or_else(|| json!({}));
    let merged = match json_get(p, &["thresholdJson", "threshold_json"]) {
        Some(Value::Object(map)) => {
            let mut obj = Map::new();
            for (k, v) in map {
                if let Some(n) = v.as_f64().or_else(|| v.as_i64().map(|i| i as f64)) {
                    if n.fract() == 0.0 {
                        obj.insert(k.clone(), json!(n as i64));
                    } else {
                        obj.insert(k.clone(), json!(n));
                    }
                }
            }
            Value::Object(obj)
        }
        _ => existing_threshold,
    };
    db.execute(
        "INSERT OR REPLACE INTO rule_settings (rule_id, enabled, threshold_json, updated_utc) VALUES (?1, ?2, ?3, ?4)",
        params![rule_id, if enabled { 1 } else { 0 }, merged.to_string(), now_utc()],
    )?;
    Ok(Value::Array(get_rule_settings(db)?))
}

fn list_registered_sources(db: &Connection) -> Result<Vec<Value>> {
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
    let rows = stmt.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, String>(3)?,
            row.get::<_, String>(4)?,
            row.get::<_, String>(5)?,
            row.get::<_, String>(6)?,
            row_opt_string(row, 7)?,
            row_opt_string(row, 8)?,
            row_opt_string(row, 9)?,
            row_opt_string(row, 10)?,
            row_i64(row, 11)?,
            row_i64(row, 12)?,
            row_i64(row, 13)?,
            row_i64(row, 14)?,
        ))
    })?;
    let mut sources = Vec::new();
    for row in rows {
        let (id, agent, root_alias, adapter_ver, capabilities_json, state, scan_range_mode, scan_since_utc, last_scan_utc, last_success_utc, last_error, file_count, event_count, session_count, issue_count) = row?;
        let caps = serde_json::from_str::<Value>(&capabilities_json).unwrap_or_else(|_| default_capabilities());
        let mut file_stmt = db.prepare("SELECT relative_path FROM files WHERE source_id = ?1 AND active = 1")?;
        let file_rows = file_stmt.query_map(params![id], |r| r.get::<_, String>(0))?;
        let mut mismatched = 0i64;
        for f in file_rows {
            let rel = f?;
            if !adapter_matches_file(&agent, &rel) {
                mismatched += 1;
            }
        }
        let current_adapter = adapter_version(&agent);
        let mut rebuild_recommended = false;
        let mut rebuild_reason: Option<String> = None;
        if mismatched > 0 {
            rebuild_recommended = true;
            rebuild_reason = Some(if agent == "antigravity" {
                format!("检测到旧版索引包含 {mismatched} 个非主 transcript.jsonl 的副本或分片文件，请点击「重建索引」以清理重复记录与误报诊断。")
            } else {
                format!("检测到旧版索引包含 {mismatched} 个不符合当前匹配规则的文件，建议点击「重建索引」。")
            });
        } else if adapter_ver != current_adapter && file_count > 0 {
            rebuild_recommended = true;
            rebuild_reason = Some(format!(
                "适配器已升级至 {current_adapter}（当前索引版本 {adapter_ver}），建议点击「重建索引」以应用最新解析与去重规则。"
            ));
        }
        sources.push(json!({
            "id": id,
            "agent": agent,
            "rootAlias": redact_diagnostic_string(&root_alias),
            "adapterVersion": adapter_ver,
            "capabilities": caps,
            "state": state,
            "scanRangeMode": scan_range_mode,
            "scanSinceUtc": scan_since_utc,
            "lastScanUtc": last_scan_utc,
            "lastSuccessUtc": last_success_utc,
            "lastError": last_error.as_ref().map(|s| redact_diagnostic_string(s)),
            "fileCount": file_count,
            "eventCount": event_count,
            "sessionCount": session_count,
            "issueCount": issue_count,
            "rebuildRecommended": rebuild_recommended,
            "rebuildReason": rebuild_reason
        }));
    }
    Ok(sources)
}

fn query_diagnostics(db: &Connection, source_id: Option<&str>) -> Result<Value> {
    let sources = list_registered_sources(db)?;
    let filtered = source_id.filter(|s| *s != "all");
    let mut issues = Vec::new();
    if let Some(sid) = filtered {
        let mut stmt = db.prepare(
            "SELECT i.id, i.source_id, src.agent, i.file_alias, i.offset, i.code, i.message, i.count, i.last_seen_utc
             FROM issues i
             JOIN sources src ON src.id = i.source_id
             WHERE i.source_id = ?1
             ORDER BY i.last_seen_utc DESC
             LIMIT 500",
        )?;
        let rows = stmt.query_map(params![sid], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row_opt_string(row, 3)?,
                row_opt_i64(row, 4)?,
                row.get::<_, String>(5)?,
                row.get::<_, String>(6)?,
                row_i64(row, 7)?,
                row.get::<_, String>(8)?,
            ))
        })?;
        for row in rows {
            let (id, source_id, agent, file_alias, offset, code, message, count, last_seen_utc) = row?;
            issues.push(json!({
                "id": id,
                "sourceId": source_id,
                "agent": agent,
                "fileAlias": file_alias.as_ref().map(|s| redact_diagnostic_string(s)),
                "offset": offset,
                "code": code,
                "count": if count == 0 { 1 } else { count },
                "message": redact_diagnostic_string(&message),
                "lastSeenUtc": last_seen_utc,
                "repairHint": issue_hint(&code)
            }));
        }
    } else {
        let mut stmt = db.prepare(
            "SELECT i.id, i.source_id, src.agent, i.file_alias, i.offset, i.code, i.message, i.count, i.last_seen_utc
             FROM issues i
             JOIN sources src ON src.id = i.source_id
             ORDER BY i.last_seen_utc DESC
             LIMIT 500",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row_opt_string(row, 3)?,
                row_opt_i64(row, 4)?,
                row.get::<_, String>(5)?,
                row.get::<_, String>(6)?,
                row_i64(row, 7)?,
                row.get::<_, String>(8)?,
            ))
        })?;
        for row in rows {
            let (id, source_id, agent, file_alias, offset, code, message, count, last_seen_utc) = row?;
            issues.push(json!({
                "id": id,
                "sourceId": source_id,
                "agent": agent,
                "fileAlias": file_alias.as_ref().map(|s| redact_diagnostic_string(s)),
                "offset": offset,
                "code": code,
                "count": if count == 0 { 1 } else { count },
                "message": redact_diagnostic_string(&message),
                "lastSeenUtc": last_seen_utc,
                "repairHint": issue_hint(&code)
            }));
        }
    }
    let mut by_code = Map::new();
    let mut total_issues = 0i64;
    if let Some(sid) = filtered {
        let mut stmt = db.prepare("SELECT code, COALESCE(SUM(count), 0) AS total FROM issues WHERE source_id = ?1 GROUP BY code")?;
        let rows = stmt.query_map(params![sid], |row| Ok((row.get::<_, String>(0)?, row_i64(row, 1)?)))?;
        for row in rows {
            let (code, total) = row?;
            if total > 0 {
                by_code.insert(code, json!(total));
                total_issues += total;
            }
        }
    } else {
        let mut stmt = db.prepare("SELECT code, COALESCE(SUM(count), 0) AS total FROM issues GROUP BY code")?;
        let rows = stmt.query_map([], |row| Ok((row.get::<_, String>(0)?, row_i64(row, 1)?)))?;
        for row in rows {
            let (code, total) = row?;
            if total > 0 {
                by_code.insert(code, json!(total));
                total_issues += total;
            }
        }
    }
    Ok(json!({
        "totalIssues": total_issues,
        "byCode": by_code,
        "issues": issues,
        "sources": sources
    }))
}

fn metric_pair(value: Option<i64>, quality: &str) -> Value {
    json!({ "value": value, "quality": quality })
}

fn quality_from_map(q: &Value, key: &str) -> String {
    q.get(key)
        .and_then(|v| v.as_str())
        .unwrap_or("unknown")
        .to_string()
}

fn preview_error(code: &str, message: &str, retryable: bool) -> Value {
    json!({
        "code": code,
        "message": message,
        "retryable": retryable
    })
}

fn read_evidence_cmd(db: &Connection, p: &Value) -> Result<Value> {
    let event_id = json_opt_str(p, &["eventId", "event_id"]).ok_or_else(|| anyhow!("EVENT_NOT_FOUND:"))?;
    let load_preview = json_bool(p, &["loadPreview", "load_preview"], false);
    let preview_bytes = json_i64(p, &["previewBytes", "preview_bytes"]).unwrap_or(DEFAULT_PREVIEW_BYTES);
    read_evidence_detail(db, &event_id, load_preview, preview_bytes)
}

fn read_evidence_detail(
    db: &Connection,
    event_id: &str,
    load_preview: bool,
    requested_preview_bytes: i64,
) -> Result<Value> {
    let row = db
        .query_row(
            "SELECT e.id, e.source_id, src.agent, e.file_id, f.file_alias, f.relative_path,
                    f.physical_id, f.generation, f.anchor_hash, f.anchor_offset, f.active,
                    e.offset, e.byte_length, e.ordinal, e.kind, e.adapter_version,
                    e.time_utc, e.time_basis, e.quality, e.link_level
             FROM events e
             JOIN files f ON f.id = e.file_id
             JOIN sources src ON src.id = e.source_id
             WHERE e.id = ?1",
            params![event_id],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, String>(6)?,
                    row_i64(row, 7)?,
                    row_opt_string(row, 8)?,
                    row_i64(row, 9)?,
                    row_i64(row, 10)?,
                    row_i64(row, 11)?,
                    row_i64(row, 12)?,
                    row_i64(row, 13)?,
                    row.get::<_, String>(14)?,
                    row.get::<_, String>(15)?,
                    row_opt_string(row, 16)?,
                    row.get::<_, String>(17)?,
                    row.get::<_, String>(18)?,
                    row.get::<_, String>(19)?,
                ))
            },
        )
        .optional()
        .context("read evidence event")?;
    let Some((
        id,
        source_id,
        agent,
        _file_id,
        file_alias,
        relative_path,
        physical_id,
        generation,
        anchor_hash,
        anchor_offset,
        active,
        offset,
        byte_length,
        ordinal,
        kind,
        adapter_version,
        time_utc,
        time_basis,
        quality,
        link_level,
    )) = row
    else {
        bail!("EVENT_NOT_FOUND:{event_id}");
    };

    let usage_row = db
        .query_row(
            "SELECT fact_key, scope, mode, semantics, counted, input_raw, cache_read_raw, cache_write_raw,
                    uncached_derived, output_raw, reasoning_raw, total_input_value, context_window_capacity,
                    quality_json, formula_note
             FROM usage_facts WHERE event_id = ?1 LIMIT 1",
            params![event_id],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row_i64(row, 4)?,
                    row_opt_i64(row, 5)?,
                    row_opt_i64(row, 6)?,
                    row_opt_i64(row, 7)?,
                    row_opt_i64(row, 8)?,
                    row_opt_i64(row, 9)?,
                    row_opt_i64(row, 10)?,
                    row_opt_i64(row, 11)?,
                    row_opt_i64(row, 12)?,
                    row.get::<_, String>(13)?,
                    row.get::<_, String>(14)?,
                ))
            },
        )
        .optional()?;
    let usage = if let Some((fact_key, scope, mode, semantics, counted, input_raw, cache_read_raw, cache_write_raw, uncached_derived, output_raw, reasoning_raw, total_input_value, context_window_capacity, quality_json, formula_note)) = usage_row {
        let q_map = serde_json::from_str::<Value>(&quality_json).unwrap_or_else(|_| json!({}));
        let mut metrics = json!({
            "input": metric_pair(input_raw, &quality_from_map(&q_map, "input")),
            "cacheRead": metric_pair(cache_read_raw, &quality_from_map(&q_map, "cacheRead")),
            "cacheWrite": metric_pair(cache_write_raw, &quality_from_map(&q_map, "cacheWrite")),
            "uncached": metric_pair(uncached_derived, &quality_from_map(&q_map, "uncached")),
            "output": metric_pair(output_raw, &quality_from_map(&q_map, "output")),
            "reasoning": metric_pair(reasoning_raw, &quality_from_map(&q_map, "reasoning")),
            "totalInput": metric_pair(total_input_value, &quality_from_map(&q_map, "totalInput"))
        });
        if let Some(cap) = context_window_capacity {
            metrics["contextWindow"] = json!({ "value": cap, "quality": "reported" });
        }
        json!({
            "factKey": fact_key,
            "scope": scope,
            "mode": mode,
            "semantics": semantics,
            "counted": counted != 0,
            "formulaNote": redact_diagnostic_string(&formula_note),
            "metrics": metrics
        })
    } else {
        Value::Null
    };

    let mut ctx_stmt = db.prepare(
        "SELECT category, length_chars, length_bytes, token_estimate, tokenizer_id, truncated FROM context_items WHERE event_id = ?1",
    )?;
    let ctx_rows = ctx_stmt.query_map(params![event_id], |row| {
        Ok(json!({
            "category": row.get::<_, String>(0)?,
            "lengthChars": row_i64(row, 1)?,
            "lengthBytes": row_i64(row, 2)?,
            "tokenEstimate": row_opt_i64(row, 3)?,
            "tokenizerId": row.get::<_, String>(4)?,
            "truncated": row_i64(row, 5)? != 0
        }))
    })?;
    let mut context_items = Vec::new();
    for item in ctx_rows {
        context_items.push(item?);
    }

    let mut preview = json!({
        "loaded": false,
        "redactedText": Value::Null,
        "redactionCount": 0,
        "redactionTypes": [],
        "previewBytes": 0,
        "truncated": false,
        "error": Value::Null
    });

    if load_preview {
        let cap_bytes = requested_preview_bytes.max(256).min(MAX_PREVIEW_BYTES);
        let path_row: Option<String> = db
            .query_row(
                "SELECT real_root_path FROM source_paths WHERE source_id = ?1",
                params![source_id],
                |row| row.get(0),
            )
            .optional()?;
        if path_row.is_none() {
            preview["error"] = preview_error("SOURCE_DENIED", "该来源根目录未在本地授权列表中，拒绝回读", false);
        } else if active == 0 {
            preview["error"] = preview_error(
                "FILE_REPLACED",
                "源文件已被替换或截断（旧代次定位已失效），为避免误读已拒绝回读正文",
                false,
            );
        } else {
            let root = path_row.unwrap();
            let check = validate_path_within_root(Path::new(&root), Path::new(&relative_path));
            if !check.allowed || check.resolved_path.is_none() {
                let code = if check.reason == Some("SYMLINK_BLOCKED") {
                    "SYMLINK_BLOCKED"
                } else {
                    "SOURCE_DENIED"
                };
                preview["error"] = preview_error(
                    code,
                    "源文件超出授权根目录边界或符号链接越界，已拦截回读",
                    false,
                );
            } else {
                let resolved = check.resolved_path.unwrap();
                match load_redacted_preview(
                    &resolved,
                    &physical_id,
                    offset,
                    byte_length,
                    anchor_hash.as_deref(),
                    anchor_offset,
                    cap_bytes,
                ) {
                    Ok(loaded) => preview = loaded,
                    Err(err) => preview["error"] = err,
                }
            }
        }
    }

    Ok(json!({
        "eventId": id,
        "sourceId": source_id,
        "agent": agent,
        "fileAlias": redact_diagnostic_string(&file_alias),
        "generation": generation,
        "offset": offset,
        "byteLength": byte_length,
        "ordinal": ordinal,
        "eventKind": kind,
        "adapterVersion": adapter_version,
        "occurredAtUtc": time_utc,
        "timeBasis": time_basis,
        "quality": quality,
        "linkLevel": link_level,
        "usage": usage,
        "contextItems": context_items,
        "preview": preview
    }))
}

fn load_redacted_preview(
    resolved: &Path,
    stored_physical_id: &str,
    offset: i64,
    byte_length: i64,
    anchor_hash: Option<&str>,
    anchor_offset: i64,
    cap_bytes: i64,
) -> std::result::Result<Value, Value> {
    let meta = fs::metadata(resolved).map_err(|_| {
        preview_error(
            "PERMISSION_DENIED",
            "源文件不可读或已被客户端移除，无法加载脱敏预览",
            true,
        )
    })?;
    if !physical_id_matches(stored_physical_id, resolved) {
        return Err(preview_error(
            "FILE_REPLACED",
            "检测到源文件物理标识已变化（文件已被替换），拒绝基于旧偏移回读正文",
            false,
        ));
    }
    if (meta.len() as i64) < offset + byte_length {
        return Err(preview_error(
            "FILE_REPLACED",
            "检测到源文件已被截断或缩短，原有字节偏移已失效，拒绝回读",
            false,
        ));
    }
    let mut file = File::open(resolved).map_err(|_| {
        preview_error(
            "PERMISSION_DENIED",
            "源文件不可读或已被客户端移除，无法加载脱敏预览",
            true,
        )
    })?;
    if let Some(expected) = anchor_hash {
        if anchor_offset > 0 {
            let live = compute_end_anchor_hash(&mut file, anchor_offset);
            if live.as_deref() != Some(expected) {
                return Err(preview_error(
                    "FILE_REPLACED",
                    "源文件锚点校验不匹配（内容已被修改或替换），已拒绝回读以防定位错位",
                    false,
                ));
            }
        }
    }
    let read_len = if byte_length == 0 { cap_bytes } else { byte_length.min(cap_bytes) };
    if file.seek(SeekFrom::Start(offset as u64)).is_err() {
        return Err(preview_error(
            "PERMISSION_DENIED",
            "源文件不可读或已被客户端移除，无法加载脱敏预览",
            true,
        ));
    }
    let mut buf = vec![0u8; read_len as usize];
    let actual = file.read(&mut buf).map_err(|_| {
        preview_error(
            "PERMISSION_DENIED",
            "源文件不可读或已被客户端移除，无法加载脱敏预览",
            true,
        )
    })?;
    let raw_text = String::from_utf8_lossy(&buf[..actual]).into_owned();
    let redacted = redact_text(&raw_text);
    Ok(json!({
        "loaded": true,
        "redactedText": redacted.text,
        "redactionCount": redacted.redaction_count,
        "redactionTypes": redacted.redaction_types,
        "previewBytes": actual,
        "truncated": byte_length > read_len,
        "error": Value::Null
    }))
}

fn push_tool_time_filter(clauses: &mut Vec<String>, params_out: &mut Vec<String>, filter: &Value) {
    let undated_only = json_bool(filter, &["undatedOnly", "undated_only"], false);
    if undated_only {
        clauses.push("COALESCE(tc.begin_time_utc, tc.end_time_utc) IS NULL".to_string());
        return;
    }
    let include_undated = json_bool(filter, &["includeUndated", "include_undated"], false);
    if let Some(start) = json_opt_str(filter, &["startUtc", "start_utc"]) {
        if include_undated {
            clauses.push(
                "(COALESCE(tc.begin_time_utc, tc.end_time_utc) IS NULL OR COALESCE(tc.begin_time_utc, tc.end_time_utc) >= ?)"
                    .to_string(),
            );
        } else {
            clauses.push("COALESCE(tc.begin_time_utc, tc.end_time_utc) >= ?".to_string());
        }
        params_out.push(start);
    }
    if let Some(end) = json_opt_str(filter, &["endUtc", "end_utc"]) {
        if include_undated {
            clauses.push(
                "(COALESCE(tc.begin_time_utc, tc.end_time_utc) IS NULL OR COALESCE(tc.begin_time_utc, tc.end_time_utc) < ?)"
                    .to_string(),
            );
        } else {
            clauses.push("COALESCE(tc.begin_time_utc, tc.end_time_utc) < ?".to_string());
        }
        params_out.push(end);
    }
}

fn session_filter_sql(filter: &Value) -> (String, Vec<String>) {
    let filter = crate::metrics::normalize_filter_json(filter);
    let mut clauses = vec!["1 = 1".to_string()];
    let mut params_out: Vec<String> = Vec::new();
    if let Some(agent) = filter_field(&filter, &["agent"]) {
        clauses.push("src.agent = ?".to_string());
        params_out.push(agent);
    }
    if let Some(source_id) = filter_field(&filter, &["sourceId", "source_id"]) {
        clauses.push("s.source_id = ?".to_string());
        params_out.push(source_id);
    }
    if let Some(project_key) = filter_field(&filter, &["projectKey", "project_key"]) {
        clauses.push("s.project_key = ?".to_string());
        params_out.push(project_key);
    }
    if let Some(model) = filter_field(&filter, &["model"]) {
        clauses.push("s.model = ?".to_string());
        params_out.push(model);
    }
    if let Some(status) = filter_field(&filter, &["status"]) {
        clauses.push("s.status = ?".to_string());
        params_out.push(status);
    }
    let undated_only = json_bool(&filter, &["undatedOnly", "undated_only"], false);
    if undated_only {
        clauses.push("s.start_utc IS NULL".to_string());
    } else {
        let include_undated = json_bool(&filter, &["includeUndated", "include_undated"], false);
        if let Some(start) = json_opt_str(&filter, &["startUtc", "start_utc"]) {
            if include_undated {
                clauses.push("(s.end_utc IS NULL OR s.end_utc >= ?)".to_string());
            } else {
                clauses.push("s.end_utc >= ?".to_string());
            }
            params_out.push(start);
        }
        if let Some(end) = json_opt_str(&filter, &["endUtc", "end_utc"]) {
            if include_undated {
                clauses.push("(s.start_utc IS NULL OR s.start_utc < ?)".to_string());
            } else {
                clauses.push("s.start_utc < ?".to_string());
            }
            params_out.push(end);
        }
    }
    if let Some(search) = json_opt_str(&filter, &["search"]) {
        let trimmed = search.trim();
        if !trimmed.is_empty() {
            let like = format!("%{trimmed}%");
            clauses.push("(s.external_id LIKE ? OR COALESCE(s.project_key, '') LIKE ? OR COALESCE(s.model, '') LIKE ?)".to_string());
            params_out.push(like.clone());
            params_out.push(like.clone());
            params_out.push(like);
        }
    }
    (clauses.join(" AND "), params_out)
}

fn list_sessions_page(db: &Connection, filter: &Value, offset: i64, limit: i64) -> Result<Vec<Value>> {
    let (where_sql, params_out) = session_filter_sql(filter);
    let sql = format!(
        "SELECT
          s.id, s.source_id, src.agent, src.root_alias, s.external_id, s.parent_id,
          s.project_key, s.model, s.status, s.start_utc, s.end_utc, s.file_last_activity_utc,
          s.time_basis, s.has_compaction, s.has_truncation,
          CASE
            WHEN s.start_utc IS NOT NULL AND s.end_utc IS NOT NULL AND s.time_basis = 'source'
            THEN CAST((julianday(s.end_utc) - julianday(s.start_utc)) * 86400000 AS INTEGER)
            ELSE NULL
          END AS duration_ms,
          (SELECT COUNT(*) FROM turns t WHERE t.session_id = s.id) AS turns_count,
          (SELECT COUNT(*) FROM usage_facts uf WHERE uf.session_id = s.id AND uf.counted = 1 AND uf.scope = 'request') AS confirmed_requests,
          (SELECT SUM(uf.total_input_value) FROM usage_facts uf WHERE uf.session_id = s.id AND uf.counted = 1 AND uf.semantics IN ('includes_cache', 'excludes_cache') AND uf.total_input_value IS NOT NULL) AS known_total_input,
          (SELECT SUM(uf.output_raw) FROM usage_facts uf WHERE uf.session_id = s.id AND uf.counted = 1 AND uf.semantics IN ('includes_cache', 'excludes_cache', 'separate_fields') AND uf.output_raw IS NOT NULL) AS known_output,
          {LATEST_REQUEST_INPUT_SUBQUERY} AS latest_request_input,
          (SELECT CASE WHEN COUNT(DISTINCT uf.semantics) > 1 THEN 'mixed' ELSE MAX(uf.semantics) END FROM usage_facts uf WHERE uf.session_id = s.id AND uf.counted = 1) AS semantics_kind,
          (SELECT COUNT(*) FROM tool_calls tc WHERE tc.session_id = s.id) AS tool_call_count,
          (SELECT COUNT(*) FROM tool_calls tc WHERE tc.session_id = s.id AND tc.status = 'failure') AS tool_failure_count
        FROM sessions s
        JOIN sources src ON src.id = s.source_id
        WHERE {where_sql}
        ORDER BY CASE WHEN COALESCE(s.end_utc, s.file_last_activity_utc) IS NULL THEN 1 ELSE 0 END ASC,
                 COALESCE(s.end_utc, s.file_last_activity_utc) DESC, s.id ASC
        LIMIT ? OFFSET ?"
    );
    let mut stmt = db.prepare(&sql)?;
    let mut binds: Vec<&dyn rusqlite::ToSql> = params_out.iter().map(|s| s as &dyn rusqlite::ToSql).collect();
    binds.push(&limit);
    binds.push(&offset);
    let rows = stmt.query_map(binds.as_slice(), |row| {
        let confirmed = row_i64(row, 17)?;
        let known_total_input = row_opt_i64(row, 18)?;
        let known_output = row_opt_i64(row, 19)?;
        Ok(json!({
            "id": row.get::<_, String>(0)?,
            "sourceId": row.get::<_, String>(1)?,
            "agent": row.get::<_, String>(2)?,
            "rootAlias": row.get::<_, String>(3)?,
            "externalId": row.get::<_, String>(4)?,
            "parentId": row_opt_string(row, 5)?,
            "projectKey": row_opt_string(row, 6)?,
            "model": row_opt_string(row, 7)?,
            "status": row.get::<_, String>(8)?,
            "startUtc": row_opt_string(row, 9)?,
            "endUtc": row_opt_string(row, 10)?,
            "fileLastActivityUtc": row_opt_string(row, 11)?,
            "timeBasis": row.get::<_, String>(12)?,
            "durationMs": row_opt_i64(row, 15)?,
            "turnsCount": row_i64(row, 16)?,
            "confirmedRequests": if confirmed > 0 { json!(confirmed) } else { Value::Null },
            "knownTotalInput": known_total_input,
            "knownOutput": known_output,
            "latestRequestInput": row_opt_i64(row, 20)?,
            "inputSemantics": row_opt_string(row, 21)?.unwrap_or_else(|| "unknown".to_string()),
            "usageQuality": if known_total_input.is_some() || known_output.is_some() { "reported" } else { "unknown" },
            "toolCallCount": row_i64(row, 22)?,
            "toolFailureCount": row_i64(row, 23)?,
            "hasCompaction": row_i64(row, 13)? != 0,
            "hasTruncation": row_i64(row, 14)? != 0
        }))
    })?;
    let mut items = Vec::new();
    for row in rows {
        items.push(row?);
    }
    Ok(items)
}

fn count_sessions(db: &Connection, filter: &Value) -> Result<i64> {
    let (where_sql, params_out) = session_filter_sql(filter);
    let sql = format!(
        "SELECT COUNT(*) AS cnt FROM sessions s JOIN sources src ON src.id = s.source_id WHERE {where_sql}"
    );
    let mut stmt = db.prepare(&sql)?;
    let binds = bind_text_params(&params_out);
    let cnt = stmt.query_row(binds.as_slice(), |row| row_i64(row, 0))?;
    Ok(cnt)
}

fn empty_to_blank(v: &Value) -> Value {
    if v.is_null() {
        json!("")
    } else {
        v.clone()
    }
}

fn prepare_export_parent(path: &Path) -> Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    if path.exists() {
        let meta = fs::symlink_metadata(path)?;
        if meta.is_dir() {
            bail!("EXPORT_TARGET_IS_DIRECTORY");
        }
    }
    Ok(())
}

fn write_authorized_file(path: &Path, contents: &str) -> Result<()> {
    prepare_export_parent(path)?;
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(path)
        .with_context(|| "EXPORT_WRITE_FAILED")?;
    file.write_all(contents.as_bytes())?;
    file.flush()?;
    Ok(())
}

fn output_alias(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "export".to_string())
}

fn report_kind(req: &Value) -> String {
    json_str_or(req, &["reportKind", "report_kind"], "sessions")
}

fn export_format(req: &Value) -> String {
    let format = json_str_or(req, &["format"], "json");
    if format == "csv" {
        "csv".to_string()
    } else {
        "json".to_string()
    }
}

fn write_export_rows(
    path: &Path,
    format: &str,
    report_kind: &str,
    timezone: &str,
    generated_at: &str,
    headers: &[&str],
    rows: &[Value],
    truncated: bool,
    missing: &Value,
) -> Result<()> {
    if format == "csv" {
        let mut lines = vec![headers.join(",")];
        for row in rows {
            let cells: Vec<String> = headers.iter().map(|h| escape_csv_cell(&row[*h])).collect();
            lines.push(cells.join(","));
        }
        write_authorized_file(path, &(lines.join("\r\n") + "\r\n"))?;
        return Ok(());
    }
    let payload = json!({
        "schema": "agentlens-export-v1",
        "reportKind": report_kind,
        "generatedAtUtc": generated_at,
        "timezone": timezone,
        "redactionPolicy": REDACTION_POLICY,
        "exportedRows": rows.len(),
        "truncated": truncated,
        "missingFieldStats": missing,
        "rows": rows
    });
    write_authorized_file(path, &serde_json::to_string_pretty(&payload)?)?;
    Ok(())
}

fn export_result(
    path: &Path,
    format: &str,
    report_kind: &str,
    timezone: &str,
    generated_at: &str,
    exported_rows: usize,
    truncated: bool,
    missing: Value,
) -> Value {
    json!({
        "exportedRows": exported_rows,
        "format": format,
        "reportKind": report_kind,
        "outputPathAlias": output_alias(path),
        "redactionPolicy": REDACTION_POLICY,
        "timezone": timezone,
        "missingFieldStats": missing,
        "generatedAtUtc": generated_at,
        "truncated": truncated
    })
}

fn cap_export_rows(rows: &mut Vec<Value>) -> bool {
    if rows.len() > EXPORT_MAX_ROWS {
        rows.truncate(EXPORT_MAX_ROWS);
        true
    } else {
        false
    }
}

fn export_filtered_report(db: &mut Connection, req: &Value, path: &Path) -> Result<Value> {
    let kind = report_kind(req);
    match kind.as_str() {
        "daily_usage" => export_daily_usage_report(db, req, path),
        "tools" => export_tools_report(db, req, path),
        _ => export_sessions_report(db, req, path),
    }
}

fn export_daily_usage_report(db: &mut Connection, req: &Value, path: &Path) -> Result<Value> {
    let filter = crate::metrics::normalize_filter_json(&extract_filter(req));
    let format = export_format(req);
    let generated_at = now_utc();
    let usage = crate::metrics::handle(
        db,
        "query_usage",
        &json!({
            "filter": filter,
            "granularity": "day",
            "groupBy": "agent"
        }),
    )?;
    let timezone = usage
        .get("timezone")
        .and_then(Value::as_str)
        .unwrap_or("UTC")
        .to_string();
    let daily = usage.get("dailyTotals").cloned().unwrap_or_else(|| json!({}));
    let mut rows = Vec::new();
    if let Some(days) = daily.get("days").and_then(Value::as_array) {
        for day in days {
            rows.push(json!({
                "date": day.get("date").cloned().unwrap_or(Value::Null),
                "input": day.get("input").cloned().unwrap_or(Value::Null),
                "output": day.get("output").cloned().unwrap_or(Value::Null),
                "total": day.get("total").cloned().unwrap_or(Value::Null),
                "recordCount": day.get("recordCount").cloned().unwrap_or(json!(0))
            }));
        }
    }
    let truncated = cap_export_rows(&mut rows);
    let missing = daily.get("excluded").cloned().unwrap_or_else(|| json!({}));
    let headers = ["date", "input", "output", "total", "recordCount"];
    write_export_rows(
        path,
        &format,
        "daily_usage",
        &timezone,
        &generated_at,
        &headers,
        &rows,
        truncated,
        &missing,
    )?;
    Ok(export_result(
        path,
        &format,
        "daily_usage",
        &timezone,
        &generated_at,
        rows.len(),
        truncated,
        missing,
    ))
}

fn export_tools_report(db: &Connection, req: &Value, path: &Path) -> Result<Value> {
    let filter = crate::metrics::normalize_filter_json(&extract_filter(req));
    let format = export_format(req);
    let timezone = json_opt_str(&filter, &["timezone"]).unwrap_or_else(detect_local_timezone);
    let generated_at = now_utc();
    let detail = json_bool(req, &["toolDetail", "tool_detail"], false)
        || json_str_or(req, &["toolsMode", "tools_mode"], "stats") == "calls";
    let (mut rows, headers): (Vec<Value>, Vec<&str>) = if detail {
        (
            list_filtered_tool_call_rows(db, &filter)?,
            vec![
                "call_id",
                "session_id",
                "tool",
                "server",
                "is_mcp",
                "agent",
                "project_alias",
                "status",
                "duration_ms",
                "result_length",
                "begin_time_utc",
                "end_time_utc",
                "link_level",
            ],
        )
    } else {
        (
            list_filtered_tool_stat_rows(db, &filter)?,
            vec![
                "tool",
                "server",
                "is_mcp",
                "agent",
                "project_alias",
                "total_calls",
                "success_count",
                "failure_count",
                "cancelled_count",
                "unknown_count",
                "orphan_count",
                "median_duration_ms",
                "p95_duration_ms",
                "avg_result_length",
                "max_result_length",
            ],
        )
    };
    let truncated = cap_export_rows(&mut rows);
    let missing = json!({});
    write_export_rows(
        path,
        &format,
        "tools",
        &timezone,
        &generated_at,
        &headers,
        &rows,
        truncated,
        &missing,
    )?;
    Ok(export_result(
        path,
        &format,
        "tools",
        &timezone,
        &generated_at,
        rows.len(),
        truncated,
        missing,
    ))
}

fn list_filtered_tool_stat_rows(db: &Connection, filter: &Value) -> Result<Vec<Value>> {
    let tools = query_tools_and_skills(db, filter.clone())?;
    let mut rows = Vec::new();
    for key in ["mcpTools", "shellAndBuiltinTools"] {
        if let Some(items) = tools.get(key).and_then(Value::as_array) {
            for item in items {
                rows.push(json!({
                    "tool": item.get("tool").cloned().unwrap_or(json!("")),
                    "server": item.get("server").cloned().unwrap_or(json!("")),
                    "is_mcp": item.get("isMcp").cloned().unwrap_or(json!(false)),
                    "agent": item.get("agent").cloned().unwrap_or(json!("")),
                    "project_alias": item.get("projectKey").cloned().unwrap_or(json!("")),
                    "total_calls": item.get("totalCalls").cloned().unwrap_or(json!(0)),
                    "success_count": item.get("successCount").cloned().unwrap_or(json!(0)),
                    "failure_count": item.get("failureCount").cloned().unwrap_or(json!(0)),
                    "cancelled_count": item.get("cancelledCount").cloned().unwrap_or(json!(0)),
                    "unknown_count": item.get("unknownCount").cloned().unwrap_or(json!(0)),
                    "orphan_count": item.get("orphanCount").cloned().unwrap_or(json!(0)),
                    "median_duration_ms": empty_to_blank(item.get("medianDurationMs").unwrap_or(&Value::Null)),
                    "p95_duration_ms": empty_to_blank(item.get("p95DurationMs").unwrap_or(&Value::Null)),
                    "avg_result_length": empty_to_blank(item.get("avgResultLength").unwrap_or(&Value::Null)),
                    "max_result_length": empty_to_blank(item.get("maxResultLength").unwrap_or(&Value::Null))
                }));
            }
        }
    }
    Ok(rows)
}

fn list_filtered_tool_call_rows(db: &Connection, filter: &Value) -> Result<Vec<Value>> {
    let mut clauses = vec!["1 = 1".to_string()];
    let mut sql_params: Vec<String> = Vec::new();
    push_filter_clause(&mut clauses, &mut sql_params, filter, "tc.source_id");
    if let Some(model) = filter_field(filter, &["model"]) {
        clauses.push("s.model = ?".to_string());
        sql_params.push(model);
    }
    push_tool_time_filter(&mut clauses, &mut sql_params, filter);
    let sql = format!(
        "SELECT tc.id, tc.session_id, tc.tool, tc.server, tc.is_mcp, src.agent, s.project_key,
                tc.status, tc.duration_ms, tc.result_length, tc.begin_time_utc, tc.end_time_utc, tc.link_level
         FROM tool_calls tc
         JOIN sessions s ON s.id = tc.session_id
         JOIN sources src ON src.id = tc.source_id
         WHERE {}
         ORDER BY COALESCE(tc.begin_time_utc, tc.end_time_utc) DESC, tc.id ASC
         LIMIT {}",
        clauses.join(" AND "),
        EXPORT_MAX_ROWS + 1
    );
    let mut stmt = db.prepare(&sql)?;
    let binds = bind_text_params(&sql_params);
    let rows = stmt.query_map(binds.as_slice(), |row| {
        Ok(json!({
            "call_id": row.get::<_, String>(0)?,
            "session_id": row.get::<_, String>(1)?,
            "tool": redact_diagnostic_string(&row.get::<_, String>(2)?),
            "server": row_opt_string(row, 3)?.map(|s| redact_diagnostic_string(&s)).unwrap_or_default(),
            "is_mcp": row_i64(row, 4)? != 0,
            "agent": row.get::<_, String>(5)?,
            "project_alias": row_opt_string(row, 6)?.map(|s| redact_diagnostic_string(&s)).unwrap_or_default(),
            "status": row.get::<_, String>(7)?,
            "duration_ms": match row_opt_i64(row, 8)? {
                Some(value) => json!(value),
                None => json!(""),
            },
            "result_length": match row_opt_i64(row, 9)? {
                Some(value) => json!(value),
                None => json!(""),
            },
            "begin_time_utc": row_opt_string(row, 10)?.unwrap_or_default(),
            "end_time_utc": row_opt_string(row, 11)?.unwrap_or_default(),
            "link_level": row.get::<_, String>(12)?
        }))
    })?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

fn export_sessions_report(db: &Connection, req: &Value, path: &Path) -> Result<Value> {
    let filter = crate::metrics::normalize_filter_json(&extract_filter(req));
    let format = export_format(req);
    let timezone = json_opt_str(&filter, &["timezone"]).unwrap_or_else(detect_local_timezone);
    let generated_at = now_utc();
    let total = count_sessions(db, &filter)?;
    let mut all_sessions = Vec::new();
    let mut offset = 0i64;
    loop {
        let page = list_sessions_page(db, &filter, offset, EXPORT_PAGE_LIMIT)?;
        let page_len = page.len();
        all_sessions.extend(page);
        offset += page_len as i64;
        if page_len == 0 || all_sessions.len() > EXPORT_MAX_ROWS || offset >= total {
            break;
        }
    }
    let matched_total = total.max(0) as usize;
    let truncated = matched_total > EXPORT_MAX_ROWS || all_sessions.len() > EXPORT_MAX_ROWS;
    if all_sessions.len() > EXPORT_MAX_ROWS {
        all_sessions.truncate(EXPORT_MAX_ROWS);
    }
    let mut missing = json!({
        "missingStartUtc": 0,
        "missingDurationMs": 0,
        "missingConfirmedRequests": 0,
        "missingKnownTotalInput": 0,
        "missingKnownOutput": 0,
        "missingModel": 0
    });
    let mut safe_rows = Vec::new();
    for s in &all_sessions {
        if s["startUtc"].is_null() {
            missing["missingStartUtc"] = json!(missing["missingStartUtc"].as_i64().unwrap_or(0) + 1);
        }
        if s["durationMs"].is_null() {
            missing["missingDurationMs"] = json!(missing["missingDurationMs"].as_i64().unwrap_or(0) + 1);
        }
        if s["confirmedRequests"].is_null() {
            missing["missingConfirmedRequests"] = json!(missing["missingConfirmedRequests"].as_i64().unwrap_or(0) + 1);
        }
        if s["knownTotalInput"].is_null() {
            missing["missingKnownTotalInput"] = json!(missing["missingKnownTotalInput"].as_i64().unwrap_or(0) + 1);
        }
        if s["knownOutput"].is_null() {
            missing["missingKnownOutput"] = json!(missing["missingKnownOutput"].as_i64().unwrap_or(0) + 1);
        }
        if s["model"].is_null() {
            missing["missingModel"] = json!(missing["missingModel"].as_i64().unwrap_or(0) + 1);
        }
        let start_utc = s["startUtc"].as_str().unwrap_or("");
        let end_utc = s["endUtc"].as_str().unwrap_or("");
        safe_rows.push(json!({
            "session_id": s["id"],
            "external_id": redact_diagnostic_string(s["externalId"].as_str().unwrap_or("")),
            "agent": s["agent"],
            "source_alias": redact_diagnostic_string(s["rootAlias"].as_str().unwrap_or("")),
            "project_alias": s["projectKey"].as_str().map(redact_diagnostic_string).unwrap_or_default(),
            "model": s["model"].as_str().map(redact_diagnostic_string).unwrap_or_default(),
            "status": s["status"],
            "start_utc": start_utc,
            "start_local": if start_utc.is_empty() { "".to_string() } else { format_local_time(start_utc, &timezone) },
            "end_utc": end_utc,
            "end_local": if end_utc.is_empty() { "".to_string() } else { format_local_time(end_utc, &timezone) },
            "timezone": timezone,
            "time_basis": s["timeBasis"],
            "duration_ms": empty_to_blank(&s["durationMs"]),
            "turns_count": s["turnsCount"],
            "confirmed_requests": empty_to_blank(&s["confirmedRequests"]),
            "known_total_input": empty_to_blank(&s["knownTotalInput"]),
            "known_output": empty_to_blank(&s["knownOutput"]),
            "latest_request_input": empty_to_blank(&s["latestRequestInput"]),
            "input_semantics": s["inputSemantics"],
            "usage_quality": s["usageQuality"],
            "tool_call_count": s["toolCallCount"],
            "tool_failure_count": s["toolFailureCount"],
            "has_compaction": s["hasCompaction"],
            "has_truncation": s["hasTruncation"]
        }));
    }
    let headers = [
        "session_id",
        "external_id",
        "agent",
        "source_alias",
        "project_alias",
        "model",
        "status",
        "start_utc",
        "start_local",
        "end_utc",
        "end_local",
        "timezone",
        "time_basis",
        "duration_ms",
        "turns_count",
        "confirmed_requests",
        "known_total_input",
        "known_output",
        "latest_request_input",
        "input_semantics",
        "usage_quality",
        "tool_call_count",
        "tool_failure_count",
        "has_compaction",
        "has_truncation",
    ];
    write_export_rows(
        path,
        &format,
        "sessions",
        &timezone,
        &generated_at,
        &headers,
        &safe_rows,
        truncated,
        &missing,
    )?;
    Ok(export_result(
        path,
        &format,
        "sessions",
        &timezone,
        &generated_at,
        safe_rows.len(),
        truncated,
        missing,
    ))
}

fn platform_name() -> &'static str {
    match std::env::consts::OS {
        "windows" => "win32",
        "macos" => "darwin",
        other => other,
    }
}

fn arch_name() -> &'static str {
    match std::env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        other => other,
    }
}

fn export_diagnostic_bundle(db: &Connection, path: &Path) -> Result<Value> {
    let diag = query_diagnostics(db, None)?;
    let generated_at = now_utc();
    let sources = diag["sources"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .map(|s| {
            json!({
                "id": s["id"],
                "agent": s["agent"],
                "rootAlias": s["rootAlias"],
                "adapterVersion": s["adapterVersion"],
                "state": s["state"],
                "scanRangeMode": s["scanRangeMode"],
                "lastScanUtc": s["lastScanUtc"],
                "lastSuccessUtc": s["lastSuccessUtc"],
                "fileCount": s["fileCount"],
                "sessionCount": s["sessionCount"],
                "eventCount": s["eventCount"],
                "issueCount": s["issueCount"],
                "capabilities": s["capabilities"]
            })
        })
        .collect::<Vec<_>>();
    let issues = diag["issues"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .map(|i| {
            json!({
                "sourceId": i["sourceId"],
                "agent": i["agent"],
                "fileAlias": i["fileAlias"],
                "offset": i["offset"],
                "code": i["code"],
                "count": i["count"],
                "message": redact_diagnostic_string(i["message"].as_str().unwrap_or("")),
                "lastSeenUtc": i["lastSeenUtc"]
            })
        })
        .collect::<Vec<_>>();
    let bundle = json!({
        "schema": "agentlens-diagnostic-bundle-v1",
        "appVersion": APP_VERSION,
        "platform": platform_name(),
        "arch": arch_name(),
        "nodeVersion": "tauri-2",
        "generatedAtUtc": generated_at,
        "containsRawContent": false,
        "containsFullPaths": false,
        "summary": {
            "totalIssues": diag["totalIssues"],
            "byCode": diag["byCode"]
        },
        "sources": sources,
        "issues": issues
    });
    write_authorized_file(path, &serde_json::to_string_pretty(&bundle)?)?;
    Ok(json!({
        "outputPathAlias": output_alias(path),
        "generatedAtUtc": generated_at,
        "issueCount": diag["totalIssues"],
        "containsRawContent": false,
        "containsFullPaths": false
    }))
}

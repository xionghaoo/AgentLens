pub mod billing;
pub mod db;
pub mod experiments;
pub mod hooks;
pub mod ingest;
pub mod insights;
pub mod maintenance;
pub mod metrics;
pub mod sessions;
pub mod sources;
pub mod tray;

use anyhow::{anyhow, bail, Result};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use tauri::{AppHandle, Manager, WebviewWindow};

const APP_DATA_DIR_NAME: &str = "AgentLensTauri";
const DB_FILE_NAME: &str = "agentlens.db";
const LOCAL_WINDOW_LABEL: &str = "main";

const METRICS_COMMANDS: &[&str] = &["query_overview", "query_usage"];
const SESSIONS_COMMANDS: &[&str] = &[
    "list_sessions",
    "get_session_timeline",
    "compare_context",
];
const INSIGHTS_COMMANDS: &[&str] = &[
    "query_tools_and_skills",
    "update_rule_setting",
    "query_diagnostics",
    "read_evidence",
    "export_report",
    "export_diagnostic_bundle",
];
const SOURCES_COMMANDS: &[&str] = &[
    "probe_sources",
    "pick_directory",
    "register_source",
    "list_sources",
    "scan_source",
    "set_source_paused",
    "update_source_range",
    "remove_source",
    "test_read_source",
    "control_job",
    "pick_export_path",
    "purge_index",
    "set_global_paused",
    "get_global_paused",
];
const MAINTENANCE_COMMANDS: &[&str] = &["query_index_storage", "vacuum_index"];
const P1_COMMANDS: &[&str] = &["p1"];
const P1_MODULES: &[&str] = &["hooks", "billing", "experiments", "tray"];

#[derive(Clone)]
struct AppState {
    db_path: PathBuf,
}

pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_notification::init())
        .setup(|app| {
            let db_path = resolve_tauri_db_path()?;
            {
                let _conn = db::open(&db_path)?;
            }
            sources::start(app.handle().clone(), db_path.clone());
            hooks::start(db_path.clone());
            tray::start(app.handle().clone(), db_path.clone());
            app.manage(AppState { db_path });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            probe_sources,
            pick_directory,
            register_source,
            list_sources,
            scan_source,
            set_source_paused,
            update_source_range,
            remove_source,
            test_read_source,
            control_job,
            query_overview,
            list_sessions,
            get_session_timeline,
            read_evidence,
            query_usage,
            compare_context,
            query_tools_and_skills,
            update_rule_setting,
            query_diagnostics,
            pick_export_path,
            export_report,
            export_diagnostic_bundle,
            purge_index,
            set_global_paused,
            get_global_paused,
            query_index_storage,
            vacuum_index,
            p1
        ])
        .run(tauri::generate_context!())
        .expect("error while running AgentLens");
}

macro_rules! define_ipc_command {
    ($fn_name:ident) => {
        #[tauri::command]
        async fn $fn_name(
            window: WebviewWindow,
            app: AppHandle,
            payload: Option<Value>,
        ) -> Result<Value, String> {
            run_ipc(window, app, stringify!($fn_name), payload).await
        }
    };
}

define_ipc_command!(probe_sources);
define_ipc_command!(pick_directory);
define_ipc_command!(register_source);
define_ipc_command!(list_sources);
define_ipc_command!(scan_source);
define_ipc_command!(set_source_paused);
define_ipc_command!(update_source_range);
define_ipc_command!(remove_source);
define_ipc_command!(test_read_source);
define_ipc_command!(control_job);
define_ipc_command!(query_overview);
define_ipc_command!(list_sessions);
define_ipc_command!(get_session_timeline);
define_ipc_command!(read_evidence);
define_ipc_command!(query_usage);
define_ipc_command!(compare_context);
define_ipc_command!(query_tools_and_skills);
define_ipc_command!(update_rule_setting);
define_ipc_command!(query_diagnostics);
define_ipc_command!(pick_export_path);
define_ipc_command!(export_report);
define_ipc_command!(export_diagnostic_bundle);
define_ipc_command!(purge_index);
define_ipc_command!(set_global_paused);
define_ipc_command!(get_global_paused);
define_ipc_command!(query_index_storage);
define_ipc_command!(vacuum_index);
define_ipc_command!(p1);

async fn run_ipc(
    window: WebviewWindow,
    app: AppHandle,
    cmd: &str,
    payload: Option<Value>,
) -> Result<Value, String> {
    if let Err(err) = assert_local_caller(&window) {
        return Err(err.to_string());
    }
    if !is_whitelisted_command(cmd) {
        return Err(format!("UNKNOWN_COMMAND:{cmd}"));
    }
    let state = app.state::<AppState>();
    let db_path = state.db_path.clone();
    let payload = payload.unwrap_or_else(|| json!({}));
    let app_handle = app.clone();
    let cmd_owned = cmd.to_string();
    let join = tauri::async_runtime::spawn_blocking(move || {
        let mut conn = db::open(&db_path)?;
        dispatch_command(&mut conn, &cmd_owned, &payload, &app_handle)
    })
    .await;
    match join {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(err)) => Err(err.to_string()),
        Err(err) => Err(format!("后台任务失败: {err}")),
    }
}

fn dispatch_command(
    db: &mut rusqlite::Connection,
    cmd: &str,
    payload: &Value,
    app: &AppHandle,
) -> Result<Value> {
    if METRICS_COMMANDS.contains(&cmd) {
        return metrics::handle(db, cmd, payload);
    }
    if SESSIONS_COMMANDS.contains(&cmd) {
        return sessions::handle(db, cmd, payload);
    }
    if cmd == "export_report" || cmd == "export_diagnostic_bundle" {
        let token = extract_export_token(cmd, payload)?;
        let export_path = sources::take_export(&token)?;
        return insights::handle_export(db, cmd, payload, &export_path);
    }
    if INSIGHTS_COMMANDS.contains(&cmd) {
        return insights::handle(db, cmd, payload);
    }
    if SOURCES_COMMANDS.contains(&cmd) {
        return sources::handle(db, cmd, payload, app);
    }
    if MAINTENANCE_COMMANDS.contains(&cmd) {
        return maintenance::handle(db, cmd, payload);
    }
    if P1_COMMANDS.contains(&cmd) {
        return dispatch_p1(db, payload, app);
    }
    bail!("UNKNOWN_COMMAND:{cmd}")
}

fn dispatch_p1(
    db: &mut rusqlite::Connection,
    payload: &Value,
    app: &AppHandle,
) -> Result<Value> {
    let module = payload
        .get("module")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let action = payload
        .get("action")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if module.is_empty() {
        bail!("UNKNOWN_P1_MODULE:缺少模块名");
    }
    if !is_p1_module(module) {
        bail!("UNKNOWN_P1_MODULE:{module}");
    }
    if action.is_empty() {
        bail!("P1_ACTION_REQUIRED");
    }
    let inner = payload.get("payload").cloned().unwrap_or_else(|| json!({}));
    match module {
        "hooks" => hooks::handle(db, action, &inner, app),
        "billing" => billing::handle(db, action, &inner, app),
        "experiments" => experiments::handle(db, action, &inner, app),
        "tray" => tray::handle(db, action, &inner, app),
        _ => bail!("UNKNOWN_P1_MODULE:{module}"),
    }
}

fn is_p1_module(module: &str) -> bool {
    P1_MODULES.contains(&module)
}

fn extract_export_token(cmd: &str, payload: &Value) -> Result<String> {
    let token = payload
        .get("targetFileToken")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    if token.is_empty() {
        if cmd == "export_diagnostic_bundle" {
            bail!("SOURCE_DENIED:诊断包导出目标令牌无效");
        }
        bail!("SOURCE_DENIED:缺少导出目标文件令牌");
    }
    Ok(token)
}

fn is_whitelisted_command(cmd: &str) -> bool {
    METRICS_COMMANDS.contains(&cmd)
        || SESSIONS_COMMANDS.contains(&cmd)
        || INSIGHTS_COMMANDS.contains(&cmd)
        || SOURCES_COMMANDS.contains(&cmd)
        || MAINTENANCE_COMMANDS.contains(&cmd)
        || P1_COMMANDS.contains(&cmd)
}

fn resolve_tauri_db_path() -> Result<PathBuf> {
    let base = if cfg!(target_os = "macos") {
        dirs::data_dir()
    } else {
        dirs::data_local_dir().or_else(dirs::data_dir)
    }
    .ok_or_else(|| anyhow!("无法解析独立应用数据目录"))?;
    let db_path = base.join(APP_DATA_DIR_NAME).join("data").join(DB_FILE_NAME);
    reject_legacy_electron_db_path(&db_path)?;
    Ok(db_path)
}

fn reject_legacy_electron_db_path(db_path: &Path) -> Result<()> {
    let normalized = db_path.to_string_lossy().replace('\\', "/").to_lowercase();
    let looks_like_legacy = normalized.contains("/agentlens/data/agentlens.db")
        && !normalized.contains("/agentlenstauri/data/agentlens.db");
    if looks_like_legacy {
        bail!("拒绝打开旧版 Electron 数据库路径");
    }
    Ok(())
}

fn assert_local_caller(window: &WebviewWindow) -> Result<()> {
    if window.label() != LOCAL_WINDOW_LABEL {
        bail!("SOURCE_DENIED:仅允许本地主窗口调用");
    }
    let url = window
        .url()
        .map_err(|err| anyhow!("无法读取调用窗口地址: {err}"))?;
    if !is_local_app_url(url.scheme(), url.host_str().unwrap_or(""), url.port()) {
        bail!("SOURCE_DENIED:拒绝非本地调用");
    }
    Ok(())
}

fn is_local_app_url(scheme: &str, host: &str, port: Option<u16>) -> bool {
    if scheme == "tauri" && host == "localhost" {
        return true;
    }
    if (scheme == "https" || scheme == "http") && host == "tauri.localhost" {
        return true;
    }
    if cfg!(debug_assertions)
        && (scheme == "http" || scheme == "https")
        && host == "localhost"
        && port == Some(5173)
    {
        return true;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn p1_command_is_whitelisted() {
        assert!(is_whitelisted_command("p1"));
        assert!(!is_whitelisted_command("hooks"));
        assert!(!is_whitelisted_command("billing"));
    }

    #[test]
    fn maintenance_commands_are_whitelisted() {
        assert!(is_whitelisted_command("query_index_storage"));
        assert!(is_whitelisted_command("vacuum_index"));
        assert!(!is_whitelisted_command("vacuum"));
        assert!(!is_whitelisted_command("maintenance"));
    }

    #[test]
    fn p1_modules_match_source_file_names() {
        assert!(is_p1_module("hooks"));
        assert!(is_p1_module("billing"));
        assert!(is_p1_module("experiments"));
        assert!(is_p1_module("tray"));
        assert!(!is_p1_module("sources"));
        assert!(!is_p1_module("p1"));
        assert!(!is_p1_module(""));
    }

    #[test]
    fn p1_payload_requires_whitelisted_module_and_action() {
        let missing_module = json!({ "action": "status", "payload": {} });
        assert_eq!(
            missing_module
                .get("module")
                .and_then(Value::as_str)
                .unwrap_or(""),
            ""
        );
        let unknown = json!({ "module": "sources", "action": "status", "payload": {} });
        assert!(!is_p1_module(
            unknown.get("module").and_then(Value::as_str).unwrap_or("")
        ));
        let valid = json!({
            "module": "hooks",
            "action": "status",
            "payload": { "preview": true }
        });
        assert!(is_p1_module(
            valid.get("module").and_then(Value::as_str).unwrap_or("")
        ));
        assert_eq!(
            valid.get("action").and_then(Value::as_str).unwrap_or(""),
            "status"
        );
        assert!(valid.get("payload").is_some());
    }
}

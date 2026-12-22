use anyhow::{anyhow, bail, Result};
use chrono::{Local, SecondsFormat, Utc};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::thread;
use std::time::Duration;
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager, WindowEvent};
use tauri_plugin_notification::NotificationExt;

const TRAY_ID: &str = "agentlens-tray";
const MAIN_WINDOW_LABEL: &str = "main";
const OPEN_TRAY_EVENT: &str = "p1_open_tray";
const REFRESH_INTERVAL_SECS: u64 = 5;
const DEFAULT_NOTIFY_THRESHOLD_PERCENT: i64 = 80;
const MIN_NOTIFY_THRESHOLD_PERCENT: i64 = 1;
const MAX_NOTIFY_THRESHOLD_PERCENT: i64 = 100;
const UNKNOWN_LABEL: &str = "未知";
const NO_SOURCE_LABEL: &str = "尚无已授权来源";

const MENU_STATUS_SOURCE: &str = "tray_status_source";
const MENU_STATUS_UPDATED: &str = "tray_status_updated";
const MENU_STATUS_CONTEXT: &str = "tray_status_context";
const MENU_SHOW: &str = "tray_show";
const MENU_HIDE: &str = "tray_hide";
const MENU_PAUSE: &str = "tray_pause";
const MENU_CLOSE_TO_TRAY: &str = "tray_close_to_tray";
const MENU_SETTINGS: &str = "tray_settings";
const MENU_QUIT: &str = "tray_quit";

struct TrayRuntime {
    app: Option<AppHandle>,
    db_path: Option<PathBuf>,
    started: bool,
    refresh_loop_started: bool,
    close_handler_installed: bool,
    last_presentation_key: String,
}

#[derive(Clone)]
struct TraySettings {
    enabled: bool,
    close_to_tray: bool,
    notify_enabled: bool,
    notify_threshold_percent: i64,
    last_alert_key: String,
}

#[derive(Clone)]
struct TraySnapshot {
    source_count: i64,
    current_agent: Option<String>,
    current_agent_label: String,
    current_source_state: Option<String>,
    last_updated_utc: Option<String>,
    last_updated_local: String,
    latest_input: Option<i64>,
    context_capacity: Option<i64>,
    occupancy_ratio: Option<f64>,
    occupancy_label: String,
    occupancy_reason: String,
    ingest_paused: bool,
    tooltip: String,
    menu_source: String,
    menu_updated: String,
    menu_context: String,
}

struct LatestContextFact {
    total_input: Option<i64>,
    capacity: Option<i64>,
    semantics: String,
}

struct AvailableCounts {
    source_count: i64,
    sources_with_last_success: i64,
    facts_with_trusted_occupancy: i64,
    facts_with_input_without_capacity: i64,
}

static RUNTIME: OnceLock<Mutex<TrayRuntime>> = OnceLock::new();
static REFRESH_STOP: AtomicBool = AtomicBool::new(false);

fn runtime() -> &'static Mutex<TrayRuntime> {
    RUNTIME.get_or_init(|| {
        Mutex::new(TrayRuntime {
            app: None,
            db_path: None,
            started: false,
            refresh_loop_started: false,
            close_handler_installed: false,
            last_presentation_key: String::new(),
        })
    })
}

fn lock_runtime() -> std::sync::MutexGuard<'static, TrayRuntime> {
    runtime().lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn run_on_ui_thread<F>(app: &AppHandle, task: F)
where
    F: FnOnce() + Send + 'static,
{
    let _ = app.run_on_main_thread(task);
}

fn presentation_key(settings: &TraySettings, snapshot: &TraySnapshot) -> String {
    format!(
        "{}||{}||{}||{}||{}||{}",
        snapshot.tooltip,
        snapshot.menu_source,
        snapshot.menu_updated,
        snapshot.menu_context,
        snapshot.ingest_paused,
        settings.close_to_tray
    )
}

pub fn start(app: tauri::AppHandle, path: std::path::PathBuf) {
    if start_inner(app, path).is_err() {
        return;
    }
}

fn start_inner(app: AppHandle, path: PathBuf) -> Result<()> {
    {
        let mut state = lock_runtime();
        state.app = Some(app.clone());
        state.db_path = Some(path.clone());
        state.started = true;
    }
    if let Ok(conn) = crate::db::open(&path) {
        let _ = ensure_schema(&conn);
    }
    install_close_handler(&app);
    apply_runtime_from_disk(&app, &path);
    ensure_refresh_loop();
    Ok(())
}

pub fn handle(
    db: &mut rusqlite::Connection,
    action: &str,
    p: &serde_json::Value,
    app: &tauri::AppHandle,
) -> anyhow::Result<serde_json::Value> {
    remember_app(app, db);
    ensure_schema(db)?;
    match action {
        "get_state" | "refresh_snapshot" => handle_get_state(db, app),
        "set_enabled" => handle_set_enabled(db, app, p),
        "set_close_to_tray" => handle_set_close_to_tray(db, app, p),
        "set_notify_enabled" => handle_set_notify_enabled(db, app, p),
        "set_notify_threshold" => handle_set_notify_threshold(db, app, p),
        "set_ingest_paused" => handle_set_ingest_paused(db, app, p),
        "show_main_window" => handle_show_main_window(db, app),
        "hide_main_window" => handle_hide_main_window(db, app),
        "quit_app" => handle_quit_app(app),
        other => bail!("UNKNOWN_METHOD:{other}"),
    }
}

fn remember_app(app: &AppHandle, db: &Connection) {
    let discovered_path = if let Some(path) = db.path() {
        if path.is_empty() {
            None
        } else {
            Some(PathBuf::from(path))
        }
    } else {
        None
    };
    let mut state = lock_runtime();
    state.app = Some(app.clone());
    if state.db_path.is_none() {
        if let Some(path) = discovered_path {
            state.db_path = Some(path);
        }
    }
}

fn handle_get_state(db: &Connection, app: &AppHandle) -> Result<Value> {
    let settings = load_settings(db)?;
    let snapshot = build_snapshot(db)?;
    let _ = sync_tray_presentation(app, db, &settings, &snapshot);
    Ok(state_payload(&settings, &snapshot))
}

fn handle_set_enabled(db: &Connection, app: &AppHandle, payload: &Value) -> Result<Value> {
    let enabled = param_bool(payload, &["enabled"], false);
    save_setting_flag(db, "enabled", enabled)?;
    if !enabled {
        save_setting_flag(db, "close_to_tray", false)?;
        let _ = show_main_window(app);
    }
    apply_runtime_from_connection(app, db);
    handle_get_state(db, app)
}

fn handle_set_close_to_tray(db: &Connection, app: &AppHandle, payload: &Value) -> Result<Value> {
    let settings = load_settings(db)?;
    if !settings.enabled {
        bail!("TRAY_DISABLED:请先启用系统托盘后再设置关闭到托盘");
    }
    let enabled = param_bool(payload, &["enabled", "closeToTray"], false);
    save_setting_flag(db, "close_to_tray", enabled)?;
    apply_runtime_from_connection(app, db);
    handle_get_state(db, app)
}

fn handle_set_notify_enabled(db: &Connection, app: &AppHandle, payload: &Value) -> Result<Value> {
    let enabled = param_bool(payload, &["enabled", "notifyEnabled"], false);
    save_setting_flag(db, "notify_enabled", enabled)?;
    if enabled {
        request_notification_permission(app);
    }
    apply_runtime_from_connection(app, db);
    handle_get_state(db, app)
}

fn handle_set_notify_threshold(db: &Connection, app: &AppHandle, payload: &Value) -> Result<Value> {
    let threshold = param_i64(payload, &["thresholdPercent", "notifyThresholdPercent"])
        .unwrap_or(DEFAULT_NOTIFY_THRESHOLD_PERCENT);
    let clamped = clamp_threshold(threshold);
    save_setting_text(db, "notify_threshold_percent", &clamped.to_string())?;
    apply_runtime_from_connection(app, db);
    handle_get_state(db, app)
}

fn handle_set_ingest_paused(db: &mut Connection, app: &AppHandle, payload: &Value) -> Result<Value> {
    let paused = param_bool(payload, &["paused"], false);
    crate::sources::handle(db, "set_global_paused", &json!({ "paused": paused }), app)?;
    apply_runtime_from_connection(app, db);
    handle_get_state(db, app)
}

fn handle_show_main_window(db: &Connection, app: &AppHandle) -> Result<Value> {
    show_main_window(app)?;
    handle_get_state(db, app)
}

fn handle_hide_main_window(db: &Connection, app: &AppHandle) -> Result<Value> {
    let settings = load_settings(db)?;
    if !settings.enabled {
        bail!("TRAY_DISABLED:托盘未启用，无法隐藏到托盘");
    }
    hide_main_window(app)?;
    handle_get_state(db, app)
}

fn handle_quit_app(app: &AppHandle) -> Result<Value> {
    app.exit(0);
    Ok(json!({ "exiting": true }))
}

fn apply_runtime_from_disk(app: &AppHandle, path: &Path) {
    if let Ok(conn) = crate::db::open(path) {
        apply_runtime_from_connection(app, &conn);
    }
}

fn apply_runtime_from_connection(app: &AppHandle, db: &Connection) {
    let settings = match load_settings(db) {
        Ok(value) => value,
        Err(_) => return,
    };
    let snapshot = match build_snapshot(db) {
        Ok(value) => value,
        Err(_) => return,
    };
    let _ = maybe_send_occupancy_alert(app, db, &settings, &snapshot);
    schedule_tray_presentation(app, settings, snapshot);
}

fn schedule_tray_presentation(app: &AppHandle, settings: TraySettings, snapshot: TraySnapshot) {
    let app_handle = app.clone();
    run_on_ui_thread(app, move || {
        present_tray_now(&app_handle, &settings, &snapshot);
    });
}

fn present_tray_now(app: &AppHandle, settings: &TraySettings, snapshot: &TraySnapshot) {
    if settings.enabled {
        let _ = ensure_tray_icon(app, settings, snapshot);
        return;
    }
    let _ = restore_main_window_if_needed(app);
    let _ = remove_tray_icon(app);
}

fn ensure_schema(db: &Connection) -> Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS tray_settings (
            key TEXT PRIMARY KEY,
            value TEXT NOT NULL,
            updated_utc TEXT NOT NULL
        );",
    )?;
    insert_default_setting(db, "enabled", "0")?;
    insert_default_setting(db, "close_to_tray", "0")?;
    insert_default_setting(db, "notify_enabled", "0")?;
    insert_default_setting(
        db,
        "notify_threshold_percent",
        &DEFAULT_NOTIFY_THRESHOLD_PERCENT.to_string(),
    )?;
    insert_default_setting(db, "last_alert_key", "")?;
    Ok(())
}

fn insert_default_setting(db: &Connection, key: &str, value: &str) -> Result<()> {
    db.execute(
        "INSERT OR IGNORE INTO tray_settings (key, value, updated_utc) VALUES (?1, ?2, ?3)",
        params![key, value, now_utc()],
    )?;
    Ok(())
}

fn load_settings(db: &Connection) -> Result<TraySettings> {
    ensure_schema(db)?;
    Ok(TraySettings {
        enabled: read_flag(db, "enabled")?,
        close_to_tray: read_flag(db, "close_to_tray")?,
        notify_enabled: read_flag(db, "notify_enabled")?,
        notify_threshold_percent: clamp_threshold(
            read_text(db, "notify_threshold_percent")?
                .parse::<i64>()
                .unwrap_or(DEFAULT_NOTIFY_THRESHOLD_PERCENT),
        ),
        last_alert_key: read_text(db, "last_alert_key")?,
    })
}

fn read_flag(db: &Connection, key: &str) -> Result<bool> {
    Ok(read_text(db, key)? == "1")
}

fn read_text(db: &Connection, key: &str) -> Result<String> {
    let value = db
        .query_row(
            "SELECT value FROM tray_settings WHERE key = ?1",
            params![key],
            |row| row.get::<_, String>(0),
        )
        .optional()?;
    Ok(value.unwrap_or_default())
}

fn save_setting_flag(db: &Connection, key: &str, enabled: bool) -> Result<()> {
    save_setting_text(db, key, if enabled { "1" } else { "0" })
}

fn save_setting_text(db: &Connection, key: &str, value: &str) -> Result<()> {
    db.execute(
        "INSERT OR REPLACE INTO tray_settings (key, value, updated_utc) VALUES (?1, ?2, ?3)",
        params![key, value, now_utc()],
    )?;
    Ok(())
}

fn build_snapshot(db: &Connection) -> Result<TraySnapshot> {
    let source_count = count_sources(db)?;
    let current = load_current_source(db)?;
    let ingest_paused = load_ingest_paused(db);
    let (current_agent, current_agent_label, current_source_state, last_updated_utc, source_id) =
        match current {
            Some(row) => {
                let label = agent_display_name(&row.agent);
                let updated = pick_last_updated(&row);
                (Some(row.agent), label, Some(row.state), updated, Some(row.id))
            }
            None => (
                None,
                NO_SOURCE_LABEL.to_string(),
                None,
                None,
                None,
            ),
        };
    let fact = match source_id.as_deref() {
        Some(id) => load_latest_context_fact(db, id)?,
        None => None,
    };
    let latest_input = fact.as_ref().and_then(|item| item.total_input);
    let context_capacity = fact.as_ref().and_then(|item| item.capacity);
    let occupancy_ratio = trusted_occupancy(latest_input, context_capacity, fact.as_ref());
    let occupancy_reason = occupancy_reason(latest_input, context_capacity, fact.as_ref());
    let occupancy_label = format_occupancy_label(occupancy_ratio);
    let last_updated_local = format_local_time(last_updated_utc.as_deref());
    let tooltip = build_tooltip(
        &current_agent_label,
        &last_updated_local,
        &occupancy_label,
        ingest_paused,
    );
    let menu_source = format!("当前来源：{current_agent_label}");
    let menu_updated = format!("最后更新：{last_updated_local}");
    let menu_context = format!("上下文占比：{occupancy_label}");
    Ok(TraySnapshot {
        source_count,
        current_agent,
        current_agent_label,
        current_source_state,
        last_updated_utc,
        last_updated_local,
        latest_input,
        context_capacity,
        occupancy_ratio,
        occupancy_label,
        occupancy_reason,
        ingest_paused,
        tooltip,
        menu_source,
        menu_updated,
        menu_context,
    })
}

struct CurrentSourceRow {
    id: String,
    agent: String,
    state: String,
    last_success_utc: Option<String>,
    last_scan_utc: Option<String>,
}

fn count_sources(db: &Connection) -> Result<i64> {
    if !table_exists(db, "sources")? {
        return Ok(0);
    }
    let count = db.query_row("SELECT COUNT(*) FROM sources", [], |row| row.get(0))?;
    Ok(count)
}

fn load_current_source(db: &Connection) -> Result<Option<CurrentSourceRow>> {
    if !table_exists(db, "sources")? {
        return Ok(None);
    }
    let row = db
        .query_row(
            "SELECT id, agent, state, last_success_utc, last_scan_utc
             FROM sources
             ORDER BY COALESCE(last_success_utc, last_scan_utc, created_utc) DESC, id DESC
             LIMIT 1",
            [],
            |row| {
                Ok(CurrentSourceRow {
                    id: row.get(0)?,
                    agent: row.get(1)?,
                    state: row.get(2)?,
                    last_success_utc: row.get(3)?,
                    last_scan_utc: row.get(4)?,
                })
            },
        )
        .optional()?;
    Ok(row)
}

fn pick_last_updated(row: &CurrentSourceRow) -> Option<String> {
    row.last_success_utc
        .clone()
        .filter(|value| !value.trim().is_empty())
        .or_else(|| {
            row.last_scan_utc
                .clone()
                .filter(|value| !value.trim().is_empty())
        })
}

fn load_latest_context_fact(db: &Connection, source_id: &str) -> Result<Option<LatestContextFact>> {
    if !table_exists(db, "usage_facts")? || !table_exists(db, "events")? {
        return Ok(None);
    }
    let row = db
        .query_row(
            "SELECT uf.total_input_value, uf.context_window_capacity, uf.semantics
             FROM usage_facts uf
             JOIN events e ON e.id = uf.event_id
             JOIN files f ON f.id = e.file_id
             WHERE uf.source_id = ?1
               AND uf.counted = 1
               AND uf.scope IN ('request', 'step')
               AND uf.semantics IN ('includes_cache', 'excludes_cache')
               AND uf.total_input_value IS NOT NULL
             ORDER BY CASE WHEN COALESCE(uf.time_utc, e.time_utc) IS NULL THEN 1 ELSE 0 END ASC,
                      COALESCE(uf.time_utc, e.time_utc) DESC,
                      f.generation DESC,
                      e.offset DESC,
                      e.ordinal DESC
             LIMIT 1",
            params![source_id],
            |row| {
                Ok(LatestContextFact {
                    total_input: row.get(0)?,
                    capacity: row.get(1)?,
                    semantics: row.get(2)?,
                })
            },
        )
        .optional()?;
    Ok(row)
}

fn trusted_occupancy(
    latest_input: Option<i64>,
    capacity: Option<i64>,
    fact: Option<&LatestContextFact>,
) -> Option<f64> {
    let fact = fact?;
    if fact.semantics != "includes_cache" && fact.semantics != "excludes_cache" {
        return None;
    }
    match (latest_input, capacity) {
        (Some(input), Some(cap)) if cap > 0 && input >= 0 => Some(input as f64 / cap as f64),
        _ => None,
    }
}

fn occupancy_reason(
    latest_input: Option<i64>,
    capacity: Option<i64>,
    fact: Option<&LatestContextFact>,
) -> String {
    if fact.is_none() {
        return "当前来源没有可信的最近请求输入，占比保持未知".to_string();
    }
    if latest_input.is_none() {
        return "最近请求输入未知，不估算上下文占比".to_string();
    }
    if capacity.is_none() || capacity == Some(0) {
        return "日志未记录可用的模型上下文容量，不显示虚构占比".to_string();
    }
    "最近一次请求输入除以同一条用量事实中的上下文容量".to_string()
}

fn format_occupancy_label(ratio: Option<f64>) -> String {
    match ratio {
        Some(value) if value.is_finite() => format!("{:.1}%", value * 100.0),
        _ => UNKNOWN_LABEL.to_string(),
    }
}

fn format_local_time(utc: Option<&str>) -> String {
    let Some(raw) = utc.map(str::trim).filter(|value| !value.is_empty()) else {
        return UNKNOWN_LABEL.to_string();
    };
    if let Ok(parsed) = chrono::DateTime::parse_from_rfc3339(raw) {
        return parsed.with_timezone(&Local).format("%Y-%m-%d %H:%M:%S").to_string();
    }
    UNKNOWN_LABEL.to_string()
}

fn build_tooltip(
    source_label: &str,
    updated_label: &str,
    occupancy_label: &str,
    ingest_paused: bool,
) -> String {
    let pause = if ingest_paused { " · 采集已暂停" } else { "" };
    let text = format!(
        "AgentLens · {source_label} · 更新 {updated_label} · 上下文 {occupancy_label}{pause}"
    );
    sanitize_public_text(&text)
}

fn sanitize_public_text(raw: &str) -> String {
    let mut cleaned = raw.replace('\\', "/");
    if looks_sensitive(&cleaned) {
        return "AgentLens".to_string();
    }
    cleaned = cleaned.replace('\n', " ");
    cleaned
}

fn looks_sensitive(text: &str) -> bool {
    let lowered = text.to_lowercase();
    lowered.contains(".jsonl")
        || lowered.contains("prompt")
        || lowered.contains("api_key")
        || lowered.contains("authorization")
        || text.contains(":\\")
        || text.contains(":/")
        || text.contains("~/")
}

fn agent_display_name(agent: &str) -> String {
    match agent {
        "codex" => "Codex".to_string(),
        "cursor" => "Cursor".to_string(),
        "antigravity" => "Antigravity".to_string(),
        _ => "已授权来源".to_string(),
    }
}

fn load_ingest_paused(db: &Connection) -> bool {
    db.query_row(
        "SELECT value FROM app_settings WHERE key = 'global_paused'",
        [],
        |row| row.get::<_, String>(0),
    )
    .optional()
    .ok()
    .flatten()
    .map(|value| value == "1")
    .unwrap_or(false)
}

fn table_exists(db: &Connection, name: &str) -> Result<bool> {
    let count: i64 = db.query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
        params![name],
        |row| row.get(0),
    )?;
    Ok(count > 0)
}

fn state_payload(settings: &TraySettings, snapshot: &TraySnapshot) -> Value {
    json!({
        "enabled": settings.enabled,
        "closeToTray": settings.close_to_tray,
        "notifyEnabled": settings.notify_enabled,
        "notifyThresholdPercent": settings.notify_threshold_percent,
        "ingestPaused": snapshot.ingest_paused,
        "preview": {
            "tooltip": snapshot.tooltip,
            "menuSource": snapshot.menu_source,
            "menuUpdated": snapshot.menu_updated,
            "menuContext": snapshot.menu_context,
            "privacyNote": "托盘与通知仅显示客户端名称、更新时间和可信上下文占比，不显示提示词、项目路径或文件名。"
        },
        "snapshot": {
            "sourceCount": snapshot.source_count,
            "currentAgent": snapshot.current_agent,
            "currentAgentLabel": snapshot.current_agent_label,
            "currentSourceState": snapshot.current_source_state,
            "lastUpdatedUtc": snapshot.last_updated_utc,
            "lastUpdatedLocal": snapshot.last_updated_local,
            "latestInput": snapshot.latest_input,
            "contextCapacity": snapshot.context_capacity,
            "occupancyRatio": snapshot.occupancy_ratio,
            "occupancyLabel": snapshot.occupancy_label,
            "occupancyReason": snapshot.occupancy_reason,
            "occupancyKnown": snapshot.occupancy_ratio.is_some()
        },
        "enableSteps": [
            "阅读下方实时预览，确认不会出现提示词、路径或文件名。",
            "打开「启用系统托盘」。Windows 显示任务栏托盘，macOS 显示菜单栏图标。",
            "按需开启「关闭窗口时隐藏到托盘」，主窗口关闭后仍可从托盘操作。",
            "主动提醒为独立开关，默认关闭；仅在可信占比达到阈值时发送不含敏感信息的系统通知。"
        ],
        "platformHint": platform_hint()
    })
}

fn platform_hint() -> &'static str {
    if cfg!(target_os = "macos") {
        "当前平台使用 macOS 菜单栏。"
    } else {
        "当前平台使用 Windows 系统托盘。"
    }
}

fn ensure_tray_icon(app: &AppHandle, settings: &TraySettings, snapshot: &TraySnapshot) -> Result<()> {
    if app.tray_by_id(TRAY_ID).is_some() {
        update_existing_tray(app, settings, snapshot)?;
        return Ok(());
    }
    let menu = build_tray_menu(app, settings, snapshot)?;
    let mut builder = TrayIconBuilder::with_id(TRAY_ID)
        .menu(&menu)
        .tooltip(&snapshot.tooltip)
        .on_menu_event(|app_handle, event| {
            handle_menu_event(app_handle, event.id.as_ref());
        })
        .on_tray_icon_event(|tray, event| {
            handle_tray_icon_event(tray.app_handle(), event);
        });
    if let Some(icon) = app.default_window_icon() {
        builder = builder.icon(icon.clone());
    }
    #[cfg(target_os = "macos")]
    {
        builder = builder.icon_as_template(true);
    }
    #[cfg(not(target_os = "macos"))]
    {
        builder = builder.show_menu_on_left_click(false);
    }
    builder.build(app)?;
    lock_runtime().last_presentation_key = presentation_key(settings, snapshot);
    Ok(())
}

fn update_existing_tray(app: &AppHandle, settings: &TraySettings, snapshot: &TraySnapshot) -> Result<()> {
    let Some(tray) = app.tray_by_id(TRAY_ID) else {
        return Ok(());
    };
    let _ = tray.set_tooltip(Some(&snapshot.tooltip));
    let key = presentation_key(settings, snapshot);
    let unchanged = lock_runtime().last_presentation_key == key;
    if unchanged {
        return Ok(());
    }
    let menu = build_tray_menu(app, settings, snapshot)?;
    tray.set_menu(Some(menu))?;
    lock_runtime().last_presentation_key = key;
    Ok(())
}

fn build_tray_menu(app: &AppHandle, settings: &TraySettings, snapshot: &TraySnapshot) -> Result<Menu<tauri::Wry>> {
    let status_source = MenuItem::with_id(app, MENU_STATUS_SOURCE, &snapshot.menu_source, false, None::<&str>)?;
    let status_updated = MenuItem::with_id(app, MENU_STATUS_UPDATED, &snapshot.menu_updated, false, None::<&str>)?;
    let status_context = MenuItem::with_id(app, MENU_STATUS_CONTEXT, &snapshot.menu_context, false, None::<&str>)?;
    let show = MenuItem::with_id(app, MENU_SHOW, "显示主窗口", true, None::<&str>)?;
    let hide = MenuItem::with_id(app, MENU_HIDE, "隐藏主窗口", true, None::<&str>)?;
    let pause_label = if snapshot.ingest_paused {
        "恢复采集"
    } else {
        "暂停采集"
    };
    let pause = MenuItem::with_id(app, MENU_PAUSE, pause_label, true, None::<&str>)?;
    let close_label = if settings.close_to_tray {
        "关闭到托盘：开"
    } else {
        "关闭到托盘：关"
    };
    let close_to_tray = MenuItem::with_id(app, MENU_CLOSE_TO_TRAY, close_label, true, None::<&str>)?;
    let settings_item = MenuItem::with_id(app, MENU_SETTINGS, "托盘设置", true, None::<&str>)?;
    let quit = MenuItem::with_id(app, MENU_QUIT, "完全退出", true, None::<&str>)?;
    let separator_a = PredefinedMenuItem::separator(app)?;
    let separator_b = PredefinedMenuItem::separator(app)?;
    let menu = Menu::with_items(
        app,
        &[
            &status_source,
            &status_updated,
            &status_context,
            &separator_a,
            &show,
            &hide,
            &pause,
            &close_to_tray,
            &settings_item,
            &separator_b,
            &quit,
        ],
    )?;
    Ok(menu)
}

fn remove_tray_icon(app: &AppHandle) -> Result<()> {
    if app.tray_by_id(TRAY_ID).is_some() {
        app.remove_tray_by_id(TRAY_ID);
    }
    lock_runtime().last_presentation_key.clear();
    Ok(())
}

fn handle_menu_event(app: &AppHandle, menu_id: &str) {
    let app_handle = app.clone();
    let menu_id = menu_id.to_string();
    thread::spawn(move || {
        let _ = run_menu_action(&app_handle, &menu_id);
    });
}

fn run_menu_action(app: &AppHandle, menu_id: &str) -> Result<()> {
    match menu_id {
        MENU_SHOW => show_main_window(app),
        MENU_HIDE => hide_main_window(app),
        MENU_PAUSE => toggle_ingest_from_tray(app),
        MENU_CLOSE_TO_TRAY => toggle_close_to_tray_from_tray(app),
        MENU_SETTINGS => open_tray_settings(app),
        MENU_QUIT => {
            let app_handle = app.clone();
            run_on_ui_thread(app, move || {
                app_handle.exit(0);
            });
            Ok(())
        }
        _ => Ok(()),
    }
}

fn handle_tray_icon_event(app: &AppHandle, event: TrayIconEvent) {
    if let TrayIconEvent::Click {
        button: MouseButton::Left,
        button_state: MouseButtonState::Up,
        ..
    } = event
    {
        #[cfg(not(target_os = "macos"))]
        {
            let app_handle = app.clone();
            thread::spawn(move || {
                let _ = show_main_window(&app_handle);
            });
        }
        #[cfg(target_os = "macos")]
        {
            let _ = app;
        }
    }
}

fn toggle_ingest_from_tray(app: &AppHandle) -> Result<()> {
    with_db(app, |db, app_handle| {
        let paused = load_ingest_paused(db);
        crate::sources::handle(
            db,
            "set_global_paused",
            &json!({ "paused": !paused }),
            app_handle,
        )?;
        apply_runtime_from_connection(app_handle, db);
        Ok(())
    })
}

fn toggle_close_to_tray_from_tray(app: &AppHandle) -> Result<()> {
    with_db(app, |db, app_handle| {
        let settings = load_settings(db)?;
        if !settings.enabled {
            return Ok(());
        }
        save_setting_flag(db, "close_to_tray", !settings.close_to_tray)?;
        apply_runtime_from_connection(app_handle, db);
        Ok(())
    })
}

fn open_tray_settings(app: &AppHandle) -> Result<()> {
    let app_handle = app.clone();
    run_on_ui_thread(app, move || {
        let _ = show_main_window_now(&app_handle);
        let _ = app_handle.emit(OPEN_TRAY_EVENT, json!({ "page": "tray" }));
    });
    Ok(())
}

fn show_main_window(app: &AppHandle) -> Result<()> {
    if app.get_webview_window(MAIN_WINDOW_LABEL).is_none() {
        bail!("主窗口不可用");
    }
    let app_handle = app.clone();
    run_on_ui_thread(app, move || {
        let _ = show_main_window_now(&app_handle);
    });
    Ok(())
}

fn show_main_window_now(app: &AppHandle) -> Result<()> {
    let window = app
        .get_webview_window(MAIN_WINDOW_LABEL)
        .ok_or_else(|| anyhow!("主窗口不可用"))?;
    #[cfg(target_os = "macos")]
    {
        let _ = app.show();
    }
    window.show()?;
    window.unminimize()?;
    window.set_focus()?;
    Ok(())
}

fn restore_main_window_if_needed(app: &AppHandle) -> Result<()> {
    let Some(window) = app.get_webview_window(MAIN_WINDOW_LABEL) else {
        return Ok(());
    };
    let hidden = !window.is_visible().unwrap_or(true);
    let minimized = window.is_minimized().unwrap_or(false);
    if hidden || minimized {
        show_main_window_now(app)?;
    }
    Ok(())
}

fn hide_main_window(app: &AppHandle) -> Result<()> {
    if app.get_webview_window(MAIN_WINDOW_LABEL).is_none() {
        bail!("主窗口不可用");
    }
    let app_handle = app.clone();
    run_on_ui_thread(app, move || {
        let _ = hide_main_window_now(&app_handle);
    });
    Ok(())
}

fn hide_main_window_now(app: &AppHandle) -> Result<()> {
    let window = app
        .get_webview_window(MAIN_WINDOW_LABEL)
        .ok_or_else(|| anyhow!("主窗口不可用"))?;
    window.hide()?;
    Ok(())
}

fn install_close_handler(app: &AppHandle) {
    {
        let mut state = lock_runtime();
        if state.close_handler_installed {
            return;
        }
        state.close_handler_installed = true;
    }
    let Some(window) = app.get_webview_window(MAIN_WINDOW_LABEL) else {
        lock_runtime().close_handler_installed = false;
        return;
    };
    let app_handle = app.clone();
    window.on_window_event(move |event| {
        if let WindowEvent::CloseRequested { api, .. } = event {
            if should_hide_on_close(&app_handle) {
                api.prevent_close();
                let _ = hide_main_window_now(&app_handle);
            }
        }
    });
}

fn should_hide_on_close(app: &AppHandle) -> bool {
    let path = { lock_runtime().db_path.clone() };
    let Some(path) = path else {
        return false;
    };
    let Ok(conn) = crate::db::open(&path) else {
        return false;
    };
    let Ok(settings) = load_settings(&conn) else {
        return false;
    };
    let _ = app;
    settings.enabled && settings.close_to_tray
}

fn ensure_refresh_loop() {
    let mut state = lock_runtime();
    if state.refresh_loop_started {
        return;
    }
    state.refresh_loop_started = true;
    drop(state);
    REFRESH_STOP.store(false, Ordering::SeqCst);
    thread::spawn(|| {
        while !REFRESH_STOP.load(Ordering::SeqCst) {
            refresh_from_runtime();
            thread::sleep(Duration::from_secs(REFRESH_INTERVAL_SECS));
        }
    });
}

fn refresh_from_runtime() {
    let (app, path) = {
        let state = lock_runtime();
        if !state.started {
            return;
        }
        (state.app.clone(), state.db_path.clone())
    };
    let (Some(app), Some(path)) = (app, path) else {
        return;
    };
    apply_runtime_from_disk(&app, &path);
}

fn maybe_send_occupancy_alert(
    app: &AppHandle,
    db: &Connection,
    settings: &TraySettings,
    snapshot: &TraySnapshot,
) -> Result<()> {
    if !settings.notify_enabled {
        return Ok(());
    }
    let Some(ratio) = snapshot.occupancy_ratio else {
        if !settings.last_alert_key.is_empty() {
            save_setting_text(db, "last_alert_key", "")?;
        }
        return Ok(());
    };
    let percent = ratio * 100.0;
    if percent + f64::EPSILON < settings.notify_threshold_percent as f64 {
        if !settings.last_alert_key.is_empty() {
            save_setting_text(db, "last_alert_key", "")?;
        }
        return Ok(());
    }
    let alert_key = format!(
        "{}|{:.1}|{}",
        snapshot.current_agent_label,
        percent,
        snapshot.last_updated_utc.clone().unwrap_or_default()
    );
    if alert_key == settings.last_alert_key {
        return Ok(());
    }
    send_safe_notification(app, snapshot, settings.notify_threshold_percent)?;
    save_setting_text(db, "last_alert_key", &alert_key)?;
    Ok(())
}

fn send_safe_notification(app: &AppHandle, snapshot: &TraySnapshot, threshold: i64) -> Result<()> {
    let body = sanitize_public_text(&format!(
        "当前来源 {} 的上下文占比为 {}，已达到提醒阈值 {}%。请打开主窗口查看详情。",
        snapshot.current_agent_label, snapshot.occupancy_label, threshold
    ));
    app.notification()
        .builder()
        .title("AgentLens")
        .body(&body)
        .show()?;
    Ok(())
}

fn request_notification_permission(app: &AppHandle) {
    let _ = app.notification().request_permission();
}

fn sync_tray_presentation(
    app: &AppHandle,
    db: &Connection,
    settings: &TraySettings,
    snapshot: &TraySnapshot,
) -> Result<()> {
    schedule_tray_presentation(app, settings.clone(), snapshot.clone());
    maybe_send_occupancy_alert(app, db, settings, snapshot)?;
    Ok(())
}

fn with_db<F>(app: &AppHandle, worker: F) -> Result<()>
where
    F: FnOnce(&mut Connection, &AppHandle) -> Result<()>,
{
    let path = {
        let state = lock_runtime();
        state.db_path.clone()
    }
    .ok_or_else(|| anyhow!("托盘数据路径尚未就绪"))?;
    let mut db = crate::db::open(&path)?;
    worker(&mut db, app)
}

fn param_bool(payload: &Value, keys: &[&str], default: bool) -> bool {
    for key in keys {
        if let Some(value) = payload.get(*key) {
            if let Some(flag) = value.as_bool() {
                return flag;
            }
            if let Some(text) = value.as_str() {
                return text == "1" || text.eq_ignore_ascii_case("true");
            }
            if let Some(number) = value.as_i64() {
                return number != 0;
            }
        }
    }
    default
}

fn param_i64(payload: &Value, keys: &[&str]) -> Option<i64> {
    for key in keys {
        if let Some(value) = payload.get(*key) {
            if let Some(number) = value.as_i64() {
                return Some(number);
            }
            if let Some(number) = value.as_f64() {
                return Some(number.round() as i64);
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

fn clamp_threshold(value: i64) -> i64 {
    value.clamp(MIN_NOTIFY_THRESHOLD_PERCENT, MAX_NOTIFY_THRESHOLD_PERCENT)
}

fn now_utc() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)
}

fn query_available_counts(db: &Connection) -> Result<AvailableCounts> {
    let source_count = if table_exists(db, "sources")? {
        db.query_row("SELECT COUNT(*) FROM sources", [], |row| row.get(0))?
    } else {
        0
    };
    let sources_with_last_success = if table_exists(db, "sources")? {
        db.query_row(
            "SELECT COUNT(*) FROM sources WHERE last_success_utc IS NOT NULL AND trim(last_success_utc) != ''",
            [],
            |row| row.get(0),
        )?
    } else {
        0
    };
    let facts_with_trusted_occupancy = if table_exists(db, "usage_facts")? {
        db.query_row(
            "SELECT COUNT(*) FROM usage_facts
             WHERE counted = 1
               AND scope IN ('request', 'step')
               AND semantics IN ('includes_cache', 'excludes_cache')
               AND total_input_value IS NOT NULL
               AND context_window_capacity IS NOT NULL
               AND context_window_capacity > 0",
            [],
            |row| row.get(0),
        )?
    } else {
        0
    };
    let facts_with_input_without_capacity = if table_exists(db, "usage_facts")? {
        db.query_row(
            "SELECT COUNT(*) FROM usage_facts
             WHERE counted = 1
               AND scope IN ('request', 'step')
               AND semantics IN ('includes_cache', 'excludes_cache')
               AND total_input_value IS NOT NULL
               AND (context_window_capacity IS NULL OR context_window_capacity <= 0)",
            [],
            |row| row.get(0),
        )?
    } else {
        0
    };
    Ok(AvailableCounts {
        source_count,
        sources_with_last_success,
        facts_with_trusted_occupancy,
        facts_with_input_without_capacity,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::params;
    use std::path::PathBuf;

    fn open_memory() -> Connection {
        let conn = crate::db::open(Path::new(":memory:")).expect("memory db");
        ensure_schema(&conn).expect("tray schema");
        conn
    }

    fn insert_source(conn: &Connection, id: &str, agent: &str, last_success: Option<&str>) {
        conn.execute(
            "INSERT INTO sources (id, agent, root_alias, adapter_version, capabilities_json, state, created_utc, last_success_utc)
             VALUES (?1, ?2, ?3, 'test', '{}', 'active', '2026-12-22T00:00:00.000Z', ?4)",
            params![id, agent, format!("{agent}-alias"), last_success],
        )
        .expect("insert source");
        conn.execute(
            "INSERT INTO source_paths (source_id, real_root_path) VALUES (?1, ?2)",
            params![id, "C:/hidden/secret-root"],
        )
        .expect("insert source path");
    }

    fn insert_usage_chain(
        conn: &Connection,
        source_id: &str,
        input: Option<i64>,
        capacity: Option<i64>,
        semantics: &str,
        time_utc: &str,
    ) {
        conn.execute(
            "INSERT INTO files (id, source_id, physical_id, generation, relative_path, file_alias, offset, file_size, active)
             VALUES ('file-1', ?1, 'phys-1', 1, 'rollout-secret.jsonl', 'alias-1', 0, 10, 1)",
            params![source_id],
        )
        .expect("insert file");
        conn.execute(
            "INSERT INTO sessions (id, source_id, external_id, project_key, model, status, start_utc)
             VALUES ('ses-1', ?1, 'ext-1', 'proj-secret', 'model-a', 'ok', ?2)",
            params![source_id, time_utc],
        )
        .expect("insert session");
        conn.execute(
            "INSERT INTO events (id, source_id, session_id, file_id, offset, kind, time_utc, observed_utc, adapter_version, summary)
             VALUES ('evt-1', ?1, 'ses-1', 'file-1', 0, 'usage_reported', ?2, ?2, 'test', 'secret prompt text')",
            params![source_id, time_utc],
        )
        .expect("insert event");
        conn.execute(
            "INSERT INTO usage_facts (
                id, source_id, session_id, event_id, fact_key, scope, mode, semantics, model,
                input_raw, total_input_value, context_window_capacity, quality_json, counted, time_utc
             ) VALUES (
                'uf-1', ?1, 'ses-1', 'evt-1', 'fact-1', 'request', 'delta', ?2, 'model-a',
                ?3, ?3, ?4, '{}', 1, ?5
             )",
            params![source_id, semantics, input, capacity, time_utc],
        )
        .expect("insert usage");
    }

    #[test]
    fn default_switches_stay_off() {
        let conn = open_memory();
        let settings = load_settings(&conn).expect("settings");
        assert!(!settings.enabled);
        assert!(!settings.close_to_tray);
        assert!(!settings.notify_enabled);
        assert_eq!(settings.notify_threshold_percent, DEFAULT_NOTIFY_THRESHOLD_PERCENT);
    }

    #[test]
    fn occupancy_stays_unknown_without_capacity() {
        let conn = open_memory();
        insert_source(&conn, "src-1", "codex", Some("2026-12-22T04:00:00.000Z"));
        insert_usage_chain(
            &conn,
            "src-1",
            Some(20398),
            None,
            "includes_cache",
            "2026-12-22T04:00:00.000Z",
        );
        let snapshot = build_snapshot(&conn).expect("snapshot");
        assert_eq!(snapshot.latest_input, Some(20398));
        assert_eq!(snapshot.context_capacity, None);
        assert_eq!(snapshot.occupancy_ratio, None);
        assert_eq!(snapshot.occupancy_label, UNKNOWN_LABEL);
        assert!(!snapshot.tooltip.contains('%') || snapshot.tooltip.contains(UNKNOWN_LABEL));
    }

    #[test]
    fn occupancy_uses_same_fact_input_and_capacity() {
        let conn = open_memory();
        insert_source(&conn, "src-1", "codex", Some("2026-12-22T04:00:00.000Z"));
        insert_usage_chain(
            &conn,
            "src-1",
            Some(20000),
            Some(100000),
            "includes_cache",
            "2026-12-22T04:00:00.000Z",
        );
        let snapshot = build_snapshot(&conn).expect("snapshot");
        let ratio = snapshot.occupancy_ratio.expect("trusted occupancy");
        assert!((ratio - 0.2).abs() < 0.0001);
        assert_eq!(snapshot.occupancy_label, "20.0%");
        assert_eq!(snapshot.current_agent_label, "Codex");
    }

    #[test]
    fn unknown_semantics_do_not_fabricate_occupancy() {
        let conn = open_memory();
        insert_source(&conn, "src-1", "antigravity", Some("2026-12-22T04:00:00.000Z"));
        insert_usage_chain(
            &conn,
            "src-1",
            Some(100),
            Some(200),
            "unknown",
            "2026-12-22T04:00:00.000Z",
        );
        let snapshot = build_snapshot(&conn).expect("snapshot");
        assert_eq!(snapshot.occupancy_ratio, None);
        assert_eq!(snapshot.occupancy_label, UNKNOWN_LABEL);
    }

    #[test]
    fn public_preview_hides_paths_prompts_and_filenames() {
        let conn = open_memory();
        insert_source(&conn, "src-1", "cursor", Some("2026-12-22T04:00:00.000Z"));
        insert_usage_chain(
            &conn,
            "src-1",
            Some(10),
            None,
            "includes_cache",
            "2026-12-22T04:00:00.000Z",
        );
        let snapshot = build_snapshot(&conn).expect("snapshot");
        let public = format!(
            "{} {} {} {}",
            snapshot.tooltip, snapshot.menu_source, snapshot.menu_updated, snapshot.menu_context
        );
        assert!(!public.contains("secret"));
        assert!(!public.contains("jsonl"));
        assert!(!public.contains("C:/"));
        assert!(!public.contains("prompt"));
        assert!(!public.contains("proj-secret"));
        assert!(public.contains("Cursor"));
        assert!(looks_sensitive("C:\\Users\\demo\\rollout.jsonl"));
        assert_eq!(sanitize_public_text("path C:\\secret\\a.jsonl"), "AgentLens");
    }

    #[test]
    fn current_source_prefers_latest_success_time() {
        let conn = open_memory();
        insert_source(&conn, "src-old", "cursor", Some("2026-12-21T00:00:00.000Z"));
        insert_source(&conn, "src-new", "codex", Some("2026-12-22T08:00:00.000Z"));
        let snapshot = build_snapshot(&conn).expect("snapshot");
        assert_eq!(snapshot.current_agent.as_deref(), Some("codex"));
        assert_eq!(snapshot.source_count, 2);
        assert_eq!(snapshot.last_updated_utc.as_deref(), Some("2026-12-22T08:00:00.000Z"));
    }

    #[test]
    fn threshold_is_clamped_and_alert_key_dedups() {
        assert_eq!(clamp_threshold(0), MIN_NOTIFY_THRESHOLD_PERCENT);
        assert_eq!(clamp_threshold(140), MAX_NOTIFY_THRESHOLD_PERCENT);
        let conn = open_memory();
        save_setting_text(&conn, "last_alert_key", "Codex|85.0|t1").expect("save");
        let settings = load_settings(&conn).expect("settings");
        assert_eq!(settings.last_alert_key, "Codex|85.0|t1");
    }

    #[test]
    fn available_counts_ignore_unknown_capacity() {
        let conn = open_memory();
        insert_source(&conn, "src-1", "codex", Some("2026-12-22T04:00:00.000Z"));
        insert_usage_chain(
            &conn,
            "src-1",
            Some(100),
            None,
            "includes_cache",
            "2026-12-22T04:00:00.000Z",
        );
        let counts = query_available_counts(&conn).expect("counts");
        assert_eq!(counts.source_count, 1);
        assert_eq!(counts.sources_with_last_success, 1);
        assert_eq!(counts.facts_with_trusted_occupancy, 0);
        assert_eq!(counts.facts_with_input_without_capacity, 1);
    }

    #[test]
    #[ignore]
    fn qa_real_index_prints_available_counts_only() {
        let raw = std::env::var("AL_QA_DB").expect("AL_QA_DB");
        let path = PathBuf::from(raw);
        let conn = Connection::open_with_flags(
            &path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .expect("open qa db");
        let counts = query_available_counts(&conn).expect("counts");
        println!("source_count={}", counts.source_count);
        println!("sources_with_last_success={}", counts.sources_with_last_success);
        println!(
            "facts_with_trusted_occupancy={}",
            counts.facts_with_trusted_occupancy
        );
        println!(
            "facts_with_input_without_capacity={}",
            counts.facts_with_input_without_capacity
        );
        assert!(counts.source_count >= 0);
        assert!(counts.facts_with_trusted_occupancy >= 0);
    }
}

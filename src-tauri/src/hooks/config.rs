use super::paths::{config_path_for_client, resolve_paths, HookPaths};
use super::privacy::{antigravity_events, cursor_events};
use super::queue::atomic_write;
use super::schema::{put_setting, setting_or_default};
use anyhow::{bail, Result};
use chrono::{SecondsFormat, Utc};
use rusqlite::Connection;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::fs;
use std::path::Path;
use std::sync::Mutex;

const CONFIRM_INSTALL: &str = "CONFIRM_INSTALL";
const CONFIRM_REMOVE: &str = "CONFIRM_REMOVE";
const ANTIGRAVITY_GROUP_NAME: &str = "AgentLens";
const ANTIGRAVITY_GLOBAL_CONFIG_ALIAS: &str = "~/.gemini/config/hooks.json";
const ANTIGRAVITY_PROJECT_CONFIG_ALIAS: &str = ".agents/hooks.json";
const CURSOR_CONFIG_ALIAS: &str = "~/.cursor/hooks.json";

static TEST_VERIFIED: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());

#[derive(Clone, Debug)]
struct VersionProfile {
    client: &'static str,
    version_id: &'static str,
    label: &'static str,
    format_known: bool,
}

fn profiles() -> Vec<VersionProfile> {
    vec![
        VersionProfile {
            client: "cursor",
            version_id: "hooks-v1",
            label: "Cursor Hooks 配置格式 v1（文档线索，待本机样本验证）",
            format_known: true,
        },
        VersionProfile {
            client: "cursor",
            version_id: "unknown",
            label: "未知或未验证版本",
            format_known: false,
        },
        VersionProfile {
            client: "antigravity",
            version_id: "cli-hooks-v1",
            label: "Antigravity App/CLI/IDE Hooks 文档格式（待本机样本验证）",
            format_known: true,
        },
        VersionProfile {
            client: "antigravity",
            version_id: "unknown",
            label: "未知或未验证版本",
            format_known: false,
        },
    ]
}

pub fn list_versions() -> Value {
    let items: Vec<Value> = profiles()
        .into_iter()
        .map(|profile| {
            json!({
                "client": profile.client,
                "versionId": profile.version_id,
                "label": profile.label,
                "formatKnown": profile.format_known,
                "locallyVerified": is_locally_verified(profile.client, profile.version_id)
            })
        })
        .collect();
    json!({ "versions": items })
}

pub fn selected_version(db: &Connection, client: &str) -> Result<String> {
    let key = format!("version_{client}");
    setting_or_default(db, &key, "unknown")
}

pub fn set_selected_version(db: &Connection, client: &str, version_id: &str) -> Result<Value> {
    if client != "cursor" && client != "antigravity" {
        bail!("不支持的客户端");
    }
    let known = profiles()
        .iter()
        .any(|profile| profile.client == client && profile.version_id == version_id);
    if !known {
        bail!("未知版本选项");
    }
    let now = Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true);
    put_setting(db, &format!("version_{client}"), version_id, &now)?;
    Ok(json!({
        "client": client,
        "versionId": version_id,
        "safeInstallAllowed": safe_install_allowed(client, version_id)
    }))
}

pub fn preview(db: &Connection, client: &str, version_id: Option<&str>) -> Result<Value> {
    if client != "cursor" && client != "antigravity" {
        bail!("不支持的客户端");
    }
    let selected = match version_id {
        Some(value) if !value.is_empty() => value.to_string(),
        _ => selected_version(db, client)?,
    };
    let exe = current_exe_display();
    let snippet = build_snippet(client, &exe);
    let verified = is_locally_verified(client, &selected);
    let format_known = profiles()
        .iter()
        .any(|profile| profile.client == client && profile.version_id == selected && profile.format_known);
    let safe_allowed = safe_install_allowed(client, &selected);
    Ok(json!({
        "client": client,
        "versionId": selected,
        "formatKnown": format_known,
        "locallyVerified": verified,
        "safeInstallAllowed": safe_allowed,
        "manualOnly": !safe_allowed,
        "exePathAlias": alias_exe(&exe),
        "snippet": snippet,
        "manualMergeSteps": manual_merge_steps(client),
        "checklist": checklist(client, format_known, verified),
        "subscribedEvents": subscribed_events(client),
        "privacyNotes": [
            "默认不收集命令正文、提示、模型输出或身份字段",
            "收集器只写入白名单元数据，异常时静默退出且不拦截客户端",
            "未经明确操作不会改写客户端配置"
        ],
        "configPathAlias": config_alias(client)
    }))
}

pub fn install(db: &Connection, client: &str, version_id: &str, confirm: &str) -> Result<Value> {
    if confirm != CONFIRM_INSTALL {
        bail!("需要明确确认后才能安装 Hook 配置");
    }
    if !safe_install_allowed(client, version_id) {
        bail!("当前无法验证客户端版本，仅提供手动合并说明及检查清单");
    }
    let paths = resolve_paths();
    let config_path = config_path_for_client(&paths, client);
    let exe = current_exe_display();
    let existing = read_optional_json(&config_path)?;
    backup_existing(&paths, client, existing.as_ref())?;
    let merged = merge_config(client, existing, &exe)?;
    if let Some(parent) = config_path.parent() {
        fs::create_dir_all(parent)?;
    }
    atomic_write(&config_path, serde_json::to_string_pretty(&merged)?.as_bytes())?;
    register_install(&paths, client, &config_path, &exe)?;
    let now = Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true);
    put_setting(db, &format!("installed_{client}"), "1", &now)?;
    Ok(json!({
        "installed": true,
        "client": client,
        "configPathAlias": config_alias(client),
        "preservedExistingOrder": true
    }))
}

pub fn remove_registered(db: &Connection, client: &str, confirm: &str) -> Result<Value> {
    if confirm != CONFIRM_REMOVE {
        bail!("需要明确确认后才能移除已登记 Hook");
    }
    let paths = resolve_paths();
    let config_path = config_path_for_client(&paths, client);
    let registry = load_registry(&paths)?;
    let Some(entries) = registry.get(client).and_then(Value::as_array) else {
        return Ok(json!({
            "removed": 0,
            "skippedModified": 0,
            "message": "没有本工具登记的条目"
        }));
    };
    if !config_path.exists() {
        clear_registry_client(&paths, client)?;
        return Ok(json!({
            "removed": 0,
            "skippedModified": 0,
            "message": "配置文件不存在，已清理登记"
        }));
    }
    let mut config = read_optional_json(&config_path)?.unwrap_or_else(|| json!({}));
    let mut removed = 0_i64;
    let mut skipped_modified = 0_i64;
    for entry in entries {
        let event_name = entry.get("event").and_then(Value::as_str).unwrap_or("");
        let command = entry.get("command").and_then(Value::as_str).unwrap_or("");
        let expected_hash = entry.get("entryHash").and_then(Value::as_str).unwrap_or("");
        match remove_unmodified_entry(&mut config, client, event_name, command, expected_hash) {
            RemoveResult::Removed => removed += 1,
            RemoveResult::Modified => skipped_modified += 1,
            RemoveResult::Missing => {}
        }
    }
    atomic_write(&config_path, serde_json::to_string_pretty(&config)?.as_bytes())?;
    if skipped_modified == 0 {
        clear_registry_client(&paths, client)?;
        let now = Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true);
        put_setting(db, &format!("installed_{client}"), "0", &now)?;
    }
    Ok(json!({
        "removed": removed,
        "skippedModified": skipped_modified,
        "message": if skipped_modified > 0 {
            "已跳过被改动的登记项，未删除用户修改后的内容"
        } else {
            "已移除未改动的登记项"
        }
    }))
}

pub fn inspect_registered(client: &str) -> Result<Value> {
    let paths = resolve_paths();
    let config_path = config_path_for_client(&paths, client);
    let registry = load_registry(&paths)?;
    let registered = registry
        .get(client)
        .and_then(Value::as_array)
        .map(|items| items.len())
        .unwrap_or(0);
    if registered == 0 {
        return Ok(json!({
            "client": client,
            "registered": 0,
            "presentUnmodified": 0,
            "modifiedOrMissing": 0,
            "configExists": config_path.exists()
        }));
    }
    if !config_path.exists() {
        return Ok(json!({
            "client": client,
            "registered": registered,
            "presentUnmodified": 0,
            "modifiedOrMissing": registered,
            "configExists": false
        }));
    }
    let config = read_optional_json(&config_path)?.unwrap_or_else(|| json!({}));
    let mut present = 0_i64;
    let mut changed = 0_i64;
    if let Some(entries) = registry.get(client).and_then(Value::as_array) {
        for entry in entries {
            let event_name = entry.get("event").and_then(Value::as_str).unwrap_or("");
            let command = entry.get("command").and_then(Value::as_str).unwrap_or("");
            let expected_hash = entry.get("entryHash").and_then(Value::as_str).unwrap_or("");
            if current_entry_hash(&config, client, event_name, command).as_deref() == Some(expected_hash) {
                present += 1;
            } else {
                changed += 1;
            }
        }
    }
    Ok(json!({
        "client": client,
        "registered": registered,
        "presentUnmodified": present,
        "modifiedOrMissing": changed,
        "configExists": true
    }))
}

fn safe_install_allowed(client: &str, version_id: &str) -> bool {
    is_locally_verified(client, version_id)
}

fn is_locally_verified(client: &str, version_id: &str) -> bool {
    if let Ok(guard) = TEST_VERIFIED.lock() {
        if guard.iter().any(|item| item.0 == client && item.1 == version_id) {
            return true;
        }
    }
    false
}

fn current_exe_display() -> String {
    std::env::current_exe()
        .ok()
        .map(|path| path.to_string_lossy().to_string())
        .unwrap_or_else(|| "AgentLens".to_string())
}

fn alias_exe(path: &str) -> String {
    Path::new(path)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("AgentLens")
        .to_string()
}

#[cfg_attr(all(not(test), not(windows)), allow(dead_code))]
fn quote_windows_exe(exe: &str) -> String {
    format!("\"{}\"", exe.replace('"', "\\\""))
}

#[cfg_attr(all(not(test), windows), allow(dead_code))]
fn quote_unix_exe(exe: &str) -> String {
    format!("'{}'", exe.replace('\'', "'\\''"))
}

fn quote_exe_path(exe: &str) -> String {
    if cfg!(windows) {
        quote_windows_exe(exe)
    } else {
        quote_unix_exe(exe)
    }
}

fn quote_command(exe: &str, client: &str, event_name: &str) -> String {
    format!("{} --agentlens-hook {client} {event_name}", quote_exe_path(exe))
}

fn subscribed_events(client: &str) -> Vec<&'static str> {
    if client == "antigravity" {
        antigravity_events().to_vec()
    } else {
        cursor_events().to_vec()
    }
}

fn antigravity_uses_matcher(event_name: &str) -> bool {
    event_name == "PreToolUse" || event_name == "PostToolUse"
}

fn cursor_hook_entry(command: &str) -> Value {
    json!({
        "command": command,
        "failClosed": false
    })
}

fn antigravity_command_hook(command: &str) -> Value {
    json!({
        "type": "command",
        "command": command
    })
}

fn antigravity_hook_entry(event_name: &str, command: &str) -> Value {
    if antigravity_uses_matcher(event_name) {
        json!({
            "matcher": "*",
            "hooks": [antigravity_command_hook(command)]
        })
    } else {
        antigravity_command_hook(command)
    }
}

fn hook_entry_value(client: &str, event_name: &str, command: &str) -> Value {
    if client == "antigravity" {
        antigravity_hook_entry(event_name, command)
    } else {
        cursor_hook_entry(command)
    }
}

fn build_snippet(client: &str, exe: &str) -> Value {
    if client == "antigravity" {
        let mut group = Map::new();
        for event_name in antigravity_events() {
            let command = quote_command(exe, client, event_name);
            group.insert(
                (*event_name).to_string(),
                json!([antigravity_hook_entry(event_name, &command)]),
            );
        }
        let mut root = Map::new();
        root.insert(ANTIGRAVITY_GROUP_NAME.to_string(), Value::Object(group));
        Value::Object(root)
    } else {
        let mut hooks = Map::new();
        for event_name in cursor_events() {
            let command = quote_command(exe, client, event_name);
            hooks.insert((*event_name).to_string(), json!([cursor_hook_entry(&command)]));
        }
        json!({
            "version": 1,
            "hooks": hooks
        })
    }
}

fn manual_merge_steps(client: &str) -> Vec<String> {
    if client == "antigravity" {
        vec![
            "保持本模块关闭，先完成客户端版本确认。".to_string(),
            format!(
                "Antigravity App、CLI 与 IDE 的全局 Hook 配置均为 {ANTIGRAVITY_GLOBAL_CONFIG_ALIAS}，项目级为 {ANTIGRAVITY_PROJECT_CONFIG_ALIAS}。"
            ),
            "复制预览片段。顶层是自命名 Hook 组，本工具使用 AgentLens；组内 SessionStart、Stop、PreInvocation、PostInvocation 为直接 command 对象数组，PreToolUse 与 PostToolUse 为带 matcher 和 hooks 数组的结构。".to_string(),
            "只新增或追加 AgentLens 组内命令，保留其他组的名称、顺序与内容。".to_string(),
            "不要删除或改写其他工具的 Hook 组。".to_string(),
            "保存后在客户端执行一次普通操作，确认客户端仍可正常完成任务。".to_string(),
            "回到本页开启模块并运行健康检查，确认队列、缺口与关联状态。".to_string(),
        ]
    } else {
        vec![
            "保持本模块关闭，先完成客户端版本确认。".to_string(),
            format!("Cursor 全局 Hook 配置路径为 {CURSOR_CONFIG_ALIAS}。"),
            "复制预览片段，仅追加本工具命令，保留已有 Hook 的顺序与内容。".to_string(),
            "Cursor 条目保持默认无输出，并设置 failClosed 为 false，收集器失败时不阻止客户端。".to_string(),
            "不要删除或改写其他工具的 Hook。".to_string(),
            "保存后在客户端执行一次普通操作，确认客户端仍可正常完成任务。".to_string(),
            "回到本页开启模块并运行健康检查，确认队列、缺口与关联状态。".to_string(),
        ]
    }
}

fn checklist(client: &str, format_known: bool, verified: bool) -> Vec<String> {
    let mut items = vec![
        format!("已确认本机 {client} 版本号，并与所选版本一致"),
        "已阅读手动合并说明，理解只会追加命令".to_string(),
        "已确认配置中原有 Hook 仍按原顺序保留".to_string(),
        "已确认收集器失败不会阻止 Agent 继续执行".to_string(),
        "已确认默认不采集提示词、命令正文和模型输出".to_string(),
    ];
    if !format_known || !verified {
        items.insert(
            0,
            "当前无法验证本机客户端版本，因此只提供手动合并及检查清单，不执行自动安装".to_string(),
        );
    }
    items
}

fn config_alias(client: &str) -> String {
    if client == "antigravity" {
        ANTIGRAVITY_GLOBAL_CONFIG_ALIAS.to_string()
    } else {
        CURSOR_CONFIG_ALIAS.to_string()
    }
}

fn read_optional_json(path: &Path) -> Result<Option<Value>> {
    if !path.exists() {
        return Ok(None);
    }
    let text = fs::read_to_string(path)?;
    if text.trim().is_empty() {
        return Ok(Some(json!({})));
    }
    let value = serde_json::from_str(&text)?;
    Ok(Some(value))
}

fn backup_existing(paths: &HookPaths, client: &str, existing: Option<&Value>) -> Result<()> {
    let Some(value) = existing else {
        return Ok(());
    };
    fs::create_dir_all(&paths.backup_dir)?;
    let dest = paths.backup_dir.join(format!(
        "{client}-{}.json",
        Utc::now().format("%Y%m%dT%H%M%S")
    ));
    atomic_write(&dest, serde_json::to_string_pretty(value)?.as_bytes())?;
    Ok(())
}

fn merge_config(client: &str, existing: Option<Value>, exe: &str) -> Result<Value> {
    let mut root = existing.unwrap_or_else(|| json!({}));
    if !root.is_object() {
        bail!("现有配置不是 JSON 对象，请改用手动合并");
    }
    if client == "antigravity" {
        merge_antigravity_group(&mut root, exe)?;
        return Ok(root);
    }
    if root.get("version").is_none() {
        root["version"] = json!(1);
    }
    if root.get("hooks").is_none() {
        root["hooks"] = json!({});
    }
    for event_name in subscribed_events(client) {
        let command = quote_command(exe, client, event_name);
        append_cursor_hook_entry(&mut root, event_name, &command)?;
    }
    Ok(root)
}

fn merge_antigravity_group(root: &mut Value, exe: &str) -> Result<()> {
    if root.get(ANTIGRAVITY_GROUP_NAME).is_none() {
        root[ANTIGRAVITY_GROUP_NAME] = json!({});
    }
    let Some(group) = root.get_mut(ANTIGRAVITY_GROUP_NAME) else {
        bail!("AgentLens 组无效，请改用手动合并");
    };
    if !group.is_object() {
        bail!("AgentLens 组不是对象，请改用手动合并");
    }
    for event_name in antigravity_events() {
        let command = quote_command(exe, "antigravity", event_name);
        append_antigravity_hook_entry(group, event_name, &command)?;
    }
    Ok(())
}

fn append_cursor_hook_entry(root: &mut Value, event_name: &str, command: &str) -> Result<()> {
    let hooks = root
        .get_mut("hooks")
        .and_then(Value::as_object_mut)
        .ok_or_else(|| anyhow::anyhow!("hooks 字段无效"))?;
    let entry = hooks.entry(event_name.to_string()).or_insert_with(|| json!([]));
    let Some(array) = entry.as_array_mut() else {
        bail!("事件 {event_name} 的现有配置不是数组，请改用手动合并");
    };
    if array_contains_command(array, command) {
        return Ok(());
    }
    array.push(cursor_hook_entry(command));
    Ok(())
}

fn append_antigravity_hook_entry(group: &mut Value, event_name: &str, command: &str) -> Result<()> {
    let Some(object) = group.as_object_mut() else {
        bail!("AgentLens 组不是对象，请改用手动合并");
    };
    let entry = object.entry(event_name.to_string()).or_insert_with(|| json!([]));
    let Some(array) = entry.as_array_mut() else {
        bail!("事件 {event_name} 的现有配置不是数组，请改用手动合并");
    };
    if array_contains_command(array, command) {
        return Ok(());
    }
    array.push(antigravity_hook_entry(event_name, command));
    Ok(())
}

fn array_contains_command(array: &[Value], command: &str) -> bool {
    array.iter().any(|item| value_contains_command(item, command))
}

fn value_contains_command(value: &Value, command: &str) -> bool {
    if value.get("command").and_then(Value::as_str) == Some(command) {
        return true;
    }
    if let Some(nested) = value.get("hooks").and_then(Value::as_array) {
        return nested.iter().any(|item| value_contains_command(item, command));
    }
    false
}

fn register_install(paths: &HookPaths, client: &str, config_path: &Path, exe: &str) -> Result<()> {
    let mut registry = load_registry(paths)?;
    let mut entries = Vec::new();
    for event_name in subscribed_events(client) {
        let command = quote_command(exe, client, event_name);
        let entry_value = hook_entry_value(client, event_name, &command);
        entries.push(json!({
            "event": event_name,
            "command": command,
            "entryHash": hash_value(&entry_value),
            "configAlias": config_alias(client)
        }));
    }
    if !registry.is_object() {
        registry = json!({});
    }
    registry[client] = Value::Array(entries);
    let _ = config_path;
    atomic_write(&paths.registry_path, serde_json::to_string_pretty(&registry)?.as_bytes())?;
    Ok(())
}

fn load_registry(paths: &HookPaths) -> Result<Value> {
    if !paths.registry_path.exists() {
        return Ok(json!({}));
    }
    let text = fs::read_to_string(&paths.registry_path)?;
    if text.trim().is_empty() {
        return Ok(json!({}));
    }
    Ok(serde_json::from_str(&text)?)
}

fn clear_registry_client(paths: &HookPaths, client: &str) -> Result<()> {
    let mut registry = load_registry(paths)?;
    if let Some(obj) = registry.as_object_mut() {
        obj.remove(client);
    }
    atomic_write(&paths.registry_path, serde_json::to_string_pretty(&registry)?.as_bytes())?;
    Ok(())
}

enum RemoveResult {
    Removed,
    Modified,
    Missing,
}

fn event_array_mut<'a>(
    config: &'a mut Value,
    client: &str,
    event_name: &str,
) -> Option<&'a mut Vec<Value>> {
    if client == "antigravity" {
        config
            .get_mut(ANTIGRAVITY_GROUP_NAME)
            .and_then(Value::as_object_mut)
            .and_then(|group| group.get_mut(event_name))
            .and_then(Value::as_array_mut)
    } else {
        config
            .get_mut("hooks")
            .and_then(Value::as_object_mut)
            .and_then(|hooks| hooks.get_mut(event_name))
            .and_then(Value::as_array_mut)
    }
}

fn event_array<'a>(config: &'a Value, client: &str, event_name: &str) -> Option<&'a Vec<Value>> {
    if client == "antigravity" {
        config
            .get(ANTIGRAVITY_GROUP_NAME)
            .and_then(Value::as_object)
            .and_then(|group| group.get(event_name))
            .and_then(Value::as_array)
    } else {
        config
            .get("hooks")
            .and_then(Value::as_object)
            .and_then(|hooks| hooks.get(event_name))
            .and_then(Value::as_array)
    }
}

fn prune_empty_antigravity_event(config: &mut Value, event_name: &str) {
    let group_empty = {
        let Some(group) = config
            .get_mut(ANTIGRAVITY_GROUP_NAME)
            .and_then(Value::as_object_mut)
        else {
            return;
        };
        let is_empty = group
            .get(event_name)
            .and_then(Value::as_array)
            .map(|array| array.is_empty())
            .unwrap_or(false);
        if is_empty {
            group.remove(event_name);
        }
        group.is_empty()
    };
    if group_empty {
        if let Some(root) = config.as_object_mut() {
            root.remove(ANTIGRAVITY_GROUP_NAME);
        }
    }
}

fn remove_unmodified_entry(
    config: &mut Value,
    client: &str,
    event_name: &str,
    command: &str,
    expected_hash: &str,
) -> RemoveResult {
    let remove_outcome = {
        let Some(array) = event_array_mut(config, client, event_name) else {
            return RemoveResult::Missing;
        };
        let Some(index) = array.iter().position(|item| value_contains_command(item, command)) else {
            return RemoveResult::Modified;
        };
        let current_hash = hash_value(&array[index]);
        if current_hash != expected_hash {
            return RemoveResult::Modified;
        }
        array.remove(index);
        RemoveResult::Removed
    };
    if client == "antigravity" {
        prune_empty_antigravity_event(config, event_name);
    }
    remove_outcome
}

fn current_entry_hash(config: &Value, client: &str, event_name: &str, command: &str) -> Option<String> {
    let array = event_array(config, client, event_name)?;
    let item = array.iter().find(|entry| value_contains_command(entry, command))?;
    Some(hash_value(item))
}

fn hash_value(value: &Value) -> String {
    let mut hasher = Sha256::new();
    hasher.update(value.to_string().as_bytes());
    hex::encode(hasher.finalize())
}

#[cfg(test)]
pub fn set_test_verified_versions(items: Vec<(String, String)>) {
    if let Ok(mut guard) = TEST_VERIFIED.lock() {
        *guard = items;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const SYNTHETIC_WINDOWS_EXE: &str = r"C:\Program Files\AgentLens\agentlens.exe";
    const SYNTHETIC_UNIX_EXE: &str = "/Users/demo/My App/AgentLens";
    const SYNTHETIC_UNIX_SPECIAL_EXE: &str = "/tmp/agent$len's/hook";

    #[test]
    fn antigravity_alias_uses_gemini_config_hooks() {
        assert_eq!(config_alias("antigravity"), "~/.gemini/config/hooks.json");
        assert!(!config_alias("antigravity").contains("antigravity/hooks.json"));
        let steps = manual_merge_steps("antigravity").join("\n");
        assert!(steps.contains("~/.gemini/config/hooks.json"));
        assert!(steps.contains(".agents/hooks.json"));
        assert!(steps.contains("AgentLens"));
    }

    #[test]
    fn antigravity_snippet_uses_named_group_and_native_event_shapes() {
        let snippet = build_snippet("antigravity", SYNTHETIC_WINDOWS_EXE);
        assert!(snippet.get("hooks").is_none());
        let group = snippet.get("AgentLens").expect("AgentLens group");
        for event_name in ["SessionStart", "Stop", "PreInvocation", "PostInvocation"] {
            let array = group[event_name].as_array().expect("direct command array");
            assert_eq!(array.len(), 1);
            assert_eq!(array[0]["type"], "command");
            assert!(array[0]["command"]
                .as_str()
                .expect("command")
                .contains(&format!("--agentlens-hook antigravity {event_name}")));
            assert!(array[0].get("matcher").is_none());
            assert!(array[0].get("hooks").is_none());
        }
        for event_name in ["PreToolUse", "PostToolUse"] {
            let array = group[event_name].as_array().expect("matcher array");
            assert_eq!(array.len(), 1);
            assert_eq!(array[0]["matcher"], "*");
            let nested = array[0]["hooks"].as_array().expect("nested hooks");
            assert_eq!(nested[0]["type"], "command");
            assert!(nested[0]["command"]
                .as_str()
                .expect("command")
                .contains(&format!("--agentlens-hook antigravity {event_name}")));
        }
    }

    #[test]
    fn cursor_snippet_defaults_to_no_output_and_fail_closed_false() {
        let snippet = build_snippet("cursor", SYNTHETIC_WINDOWS_EXE);
        assert_eq!(snippet["version"], 1);
        let entry = &snippet["hooks"]["preToolUse"][0];
        assert_eq!(entry["failClosed"], false);
        assert!(entry.get("timeout").is_none());
        assert!(entry["command"]
            .as_str()
            .expect("command")
            .contains("--agentlens-hook cursor preToolUse"));
        let steps = manual_merge_steps("cursor").join("\n");
        assert!(steps.contains("failClosed"));
        assert!(steps.contains("无输出"));
    }

    #[test]
    fn command_quoting_covers_windows_spaces_and_unix_shell_characters() {
        let windows_command = format!(
            "{} --agentlens-hook cursor sessionStart",
            quote_windows_exe(SYNTHETIC_WINDOWS_EXE)
        );
        assert_eq!(
            windows_command,
            "\"C:\\Program Files\\AgentLens\\agentlens.exe\" --agentlens-hook cursor sessionStart"
        );
        let unix_command = quote_unix_exe(SYNTHETIC_UNIX_EXE);
        assert_eq!(unix_command, "'/Users/demo/My App/AgentLens'");
        let unix_special = quote_unix_exe(SYNTHETIC_UNIX_SPECIAL_EXE);
        assert_eq!(unix_special, "'/tmp/agent$len'\\''s/hook'");
        assert!(!unix_special.contains("$("));
    }

    #[test]
    fn antigravity_merge_register_and_remove_keep_foreign_groups() {
        let existing = json!({
            "OtherTeam": {
                "Stop": [{ "type": "command", "command": "keep-other-group" }]
            }
        });
        let merged = merge_config("antigravity", Some(existing), SYNTHETIC_WINDOWS_EXE).expect("merge");
        assert_eq!(merged["OtherTeam"]["Stop"][0]["command"], "keep-other-group");
        assert!(merged.get("hooks").is_none());
        let session_command = quote_command(SYNTHETIC_WINDOWS_EXE, "antigravity", "SessionStart");
        let session_entry = hook_entry_value("antigravity", "SessionStart", &session_command);
        assert_eq!(
            current_entry_hash(&merged, "antigravity", "SessionStart", &session_command).as_deref(),
            Some(hash_value(&session_entry).as_str())
        );
        let tool_command = quote_command(SYNTHETIC_WINDOWS_EXE, "antigravity", "PreToolUse");
        let tool_entry = hook_entry_value("antigravity", "PreToolUse", &tool_command);
        assert_eq!(merged["AgentLens"]["PreToolUse"][0], tool_entry);
        let mut removable = merged.clone();
        let removed = remove_unmodified_entry(
            &mut removable,
            "antigravity",
            "SessionStart",
            &session_command,
            &hash_value(&session_entry),
        );
        assert!(matches!(removed, RemoveResult::Removed));
        assert_eq!(removable["OtherTeam"]["Stop"][0]["command"], "keep-other-group");
        assert!(removable["AgentLens"].get("SessionStart").is_none());
        let mut modified = merged;
        modified["AgentLens"]["PreToolUse"][0]["hooks"][0]["command"] = json!("user-modified-command");
        let skipped = remove_unmodified_entry(
            &mut modified,
            "antigravity",
            "PreToolUse",
            &tool_command,
            &hash_value(&tool_entry),
        );
        assert!(matches!(skipped, RemoveResult::Modified));
        assert_eq!(
            modified["AgentLens"]["PreToolUse"][0]["hooks"][0]["command"],
            "user-modified-command"
        );
        assert_eq!(modified["OtherTeam"]["Stop"][0]["command"], "keep-other-group");
    }
}

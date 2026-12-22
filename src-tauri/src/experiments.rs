use anyhow::{anyhow, bail, Result};
use chrono::{SecondsFormat, Utc};
use rusqlite::types::Value as SqlValue;
use rusqlite::{params, params_from_iter, Connection, OptionalExtension};
use serde::Serialize;
use serde_json::{json, Map, Value};
use std::collections::{BTreeSet, HashSet};
use uuid::Uuid;

const MODULE_NAME: &str = "experiments";
const SETTING_ENABLED_KEY: &str = "enabled";
const DEFAULT_PAGE_LIMIT: i64 = 50;
const MAX_PAGE_LIMIT: i64 = 200;
const MIN_RECOMMENDED_SAMPLES: i64 = 5;
const MAX_SAMPLES_PER_GROUP: usize = 200;
const MAX_LABEL_LEN: usize = 120;
const MAX_NAME_LEN: usize = 80;
const MAX_CRITERION_LEN: usize = 240;
const MAX_NOTES_LEN: usize = 500;
const MAX_SEARCH_LEN: usize = 80;

const SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS experiments_module_settings (
  key TEXT PRIMARY KEY,
  value TEXT NOT NULL,
  updated_utc TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS experiments (
  id TEXT PRIMARY KEY,
  name TEXT NOT NULL,
  task_label TEXT NOT NULL,
  completion_criterion TEXT NOT NULL,
  notes TEXT NOT NULL DEFAULT '',
  created_utc TEXT NOT NULL,
  updated_utc TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS experiment_groups (
  id TEXT PRIMARY KEY,
  experiment_id TEXT NOT NULL REFERENCES experiments(id) ON DELETE CASCADE,
  side TEXT NOT NULL CHECK(side IN ('a', 'b')),
  config_label TEXT NOT NULL,
  model_label TEXT,
  model_version TEXT,
  UNIQUE(experiment_id, side)
);

CREATE TABLE IF NOT EXISTS experiment_samples (
  id TEXT PRIMARY KEY,
  experiment_id TEXT NOT NULL REFERENCES experiments(id) ON DELETE CASCADE,
  group_id TEXT NOT NULL REFERENCES experiment_groups(id) ON DELETE CASCADE,
  session_id TEXT NOT NULL,
  completion_status TEXT NOT NULL CHECK(completion_status IN ('completed', 'incomplete', 'unknown')),
  added_utc TEXT NOT NULL,
  UNIQUE(experiment_id, session_id)
);

CREATE INDEX IF NOT EXISTS idx_experiment_samples_experiment ON experiment_samples(experiment_id);
CREATE INDEX IF NOT EXISTS idx_experiment_samples_group ON experiment_samples(group_id);
CREATE INDEX IF NOT EXISTS idx_experiment_samples_session ON experiment_samples(session_id);
CREATE INDEX IF NOT EXISTS idx_experiments_updated ON experiments(updated_utc DESC);
"#;

pub fn handle(
    db: &mut rusqlite::Connection,
    action: &str,
    p: &serde_json::Value,
    _app: &tauri::AppHandle,
) -> anyhow::Result<serde_json::Value> {
    dispatch(db, action, p)
}

fn dispatch(db: &mut Connection, action: &str, p: &Value) -> Result<Value> {
    ensure_schema(db)?;
    let action = normalize_action(action);
    match action {
        "get_status" | "preview" => get_status(db),
        "set_enabled" => set_enabled(db, p),
        "list_candidate_sessions" => {
            require_enabled(db)?;
            list_candidate_sessions(db, p)
        }
        "list_experiments" => {
            require_enabled(db)?;
            list_experiments(db)
        }
        "get_experiment" => {
            require_enabled(db)?;
            get_experiment(db, p)
        }
        "save_experiment" => {
            require_enabled(db)?;
            save_experiment(db, p)
        }
        "delete_experiment" => {
            require_enabled(db)?;
            delete_experiment(db, p)
        }
        "compare_experiment" => {
            require_enabled(db)?;
            compare_experiment(db, p)
        }
        other => bail!("UNKNOWN_COMMAND:{MODULE_NAME}.{other}"),
    }
}

fn normalize_action(action: &str) -> &str {
    action
        .strip_prefix("experiments.")
        .or_else(|| action.strip_prefix("experiments:"))
        .unwrap_or(action)
}

fn ensure_schema(db: &Connection) -> Result<()> {
    db.execute_batch("PRAGMA foreign_keys = ON;")?;
    db.execute_batch(SCHEMA_SQL)?;
    Ok(())
}

fn now_utc() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)
}

fn is_enabled(db: &Connection) -> Result<bool> {
    let value: Option<String> = db
        .query_row(
            "SELECT value FROM experiments_module_settings WHERE key = ?1",
            [SETTING_ENABLED_KEY],
            |row| row.get(0),
        )
        .optional()?;
    Ok(matches!(value.as_deref(), Some("1") | Some("true")))
}

fn require_enabled(db: &Connection) -> Result<()> {
    if is_enabled(db)? {
        Ok(())
    } else {
        bail!("FEATURE_DISABLED:对照实验默认关闭，请先阅读预览并手动启用")
    }
}

fn get_status(db: &Connection) -> Result<Value> {
    let enabled = is_enabled(db)?;
    let session_count: i64 = db.query_row("SELECT COUNT(*) FROM sessions", [], |row| row.get(0))?;
    let dated_session_count: i64 = db.query_row(
        "SELECT COUNT(*) FROM sessions WHERE start_utc IS NOT NULL",
        [],
        |row| row.get(0),
    )?;
    let undated_session_count = session_count - dated_session_count;
    let experiment_count: i64 = if table_exists(db, "experiments")? {
        db.query_row("SELECT COUNT(*) FROM experiments", [], |row| row.get(0))?
    } else {
        0
    };
    let mut agent_counts = Map::new();
    {
        let mut stmt = db.prepare(
            "SELECT src.agent, COUNT(*) FROM sessions s JOIN sources src ON src.id = s.source_id GROUP BY src.agent",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
        })?;
        for row in rows {
            let (agent, count) = row?;
            agent_counts.insert(agent, json!(count));
        }
    }
    Ok(json!({
        "module": MODULE_NAME,
        "enabled": enabled,
        "defaultEnabled": false,
        "sessionCount": session_count,
        "datedSessionCount": dated_session_count,
        "undatedSessionCount": undated_session_count,
        "experimentCount": experiment_count,
        "agentSessionCounts": agent_counts,
        "minRecommendedSamples": MIN_RECOMMENDED_SAMPLES,
        "preview": {
            "title": "对照实验（A/B）",
            "summary": "人工选取同类任务会话，按配置标签、模型与版本分组，比较输入、缓存、输出、耗时与完成情况。未知数值保持未知，不补零。",
            "privacy": "仅读取已索引的会话元数据与用量数字，不展示提示词、工具参数、文件路径或源日志正文。",
            "rules": [
                "样本须由用户人工判定为同类任务，系统不自动配对。",
                "建议每组至少 5 个样本。",
                "两组模型或版本不同、组内混模型、用量口径不一致时，提示不可直接比较，不宣称收益。",
                "未知用量、未知日期与未知完成状态保持未知，不记为 0。",
                "对照结果仅为观察差异，不自动给出优化收益结论。"
            ]
        },
        "enableSteps": [
            "确认数据源已完成本地索引，会话列表中能看到真实会话。",
            "阅读不可比规则与隐私说明。",
            "手动打开本模块开关；开关状态会持久保存，默认关闭。",
            "新建实验，填写同类任务名称与完成判据。",
            "搜索并多选真实会话，分别加入 A/B 组，标注配置标签、模型/版本和完成状态。",
            "保存后可重开查看中位数、离散程度、差异与不可比原因；不需要时可删除实验。"
        ]
    }))
}

fn set_enabled(db: &Connection, p: &Value) -> Result<Value> {
    let enabled = json_bool(p, "enabled", "enabled")
        .ok_or_else(|| anyhow!("INVALID_ARGUMENT:缺少 enabled"))?;
    let now = now_utc();
    db.execute(
        "INSERT INTO experiments_module_settings(key, value, updated_utc) VALUES(?1, ?2, ?3)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_utc = excluded.updated_utc",
        params![SETTING_ENABLED_KEY, if enabled { "1" } else { "0" }, now],
    )?;
    get_status(db)
}

fn list_candidate_sessions(db: &Connection, p: &Value) -> Result<Value> {
    let query = if p.is_object() { p } else { &Value::Null };
    let filter = json_get(query, "filter", "filter").unwrap_or(query);
    let limit = clamp_page_limit(json_i64(query, "limit", "limit"));
    let offset = decode_cursor(json_str(query, "cursor", "cursor").as_deref());
    let mut clauses: Vec<String> = vec!["1 = 1".to_string()];
    let mut params: Vec<SqlValue> = Vec::new();
    push_eq_filter(&mut clauses, &mut params, filter, "agent", "agent", "src.agent");
    push_eq_filter(
        &mut clauses,
        &mut params,
        filter,
        "projectKey",
        "project_key",
        "s.project_key",
    );
    push_eq_filter(&mut clauses, &mut params, filter, "model", "model", "s.model");
    let undated_only = json_bool(filter, "undatedOnly", "undated_only").unwrap_or(false);
    if undated_only {
        clauses.push("s.start_utc IS NULL".to_string());
    } else {
        if let Some(start_utc) = json_nonempty_str(filter, "startUtc", "start_utc") {
            clauses.push("(s.start_utc IS NULL OR s.end_utc IS NULL OR s.end_utc >= ?)".to_string());
            params.push(SqlValue::Text(start_utc));
        }
        if let Some(end_utc) = json_nonempty_str(filter, "endUtc", "end_utc") {
            clauses.push("(s.start_utc IS NULL OR s.start_utc < ?)".to_string());
            params.push(SqlValue::Text(end_utc));
        }
    }
    if let Some(search) = json_str(filter, "search", "search") {
        let trimmed = search.trim();
        if !trimmed.is_empty() {
            if trimmed.len() > MAX_SEARCH_LEN {
                bail!("INVALID_ARGUMENT:搜索词过长");
            }
            let like = format!("%{trimmed}%");
            clauses.push(
                "(s.external_id LIKE ? OR COALESCE(s.project_key, '') LIKE ? OR COALESCE(s.model, '') LIKE ? OR src.agent LIKE ?)"
                    .to_string(),
            );
            params.push(SqlValue::Text(like.clone()));
            params.push(SqlValue::Text(like.clone()));
            params.push(SqlValue::Text(like.clone()));
            params.push(SqlValue::Text(like));
        }
    }
    let where_sql = clauses.join(" AND ");
    let count_sql = format!(
        "SELECT COUNT(*) FROM sessions s JOIN sources src ON src.id = s.source_id WHERE {where_sql}"
    );
    let total_count: i64 = db.query_row(&count_sql, params_from_iter(params.iter()), |row| row.get(0))?;
    let list_sql = format!(
        "SELECT
            s.id,
            src.agent,
            src.root_alias,
            src.adapter_version,
            s.external_id,
            s.project_key,
            s.model,
            s.status,
            s.start_utc,
            s.end_utc,
            s.time_basis,
            CASE
              WHEN s.start_utc IS NOT NULL AND s.end_utc IS NOT NULL AND s.time_basis = 'source'
              THEN CAST((julianday(s.end_utc) - julianday(s.start_utc)) * 86400000 AS INTEGER)
              ELSE NULL
            END AS duration_ms,
            (SELECT SUM(uf.total_input_value) FROM usage_facts uf
              WHERE uf.session_id = s.id AND uf.counted = 1
                AND uf.semantics IN ('includes_cache', 'excludes_cache')
                AND uf.total_input_value IS NOT NULL) AS known_total_input,
            (SELECT SUM(uf.output_raw) FROM usage_facts uf
              WHERE uf.session_id = s.id AND uf.counted = 1
                AND uf.semantics IN ('includes_cache', 'excludes_cache', 'separate_fields')
                AND uf.output_raw IS NOT NULL) AS known_output,
            (SELECT SUM(uf.cache_read_raw) FROM usage_facts uf
              WHERE uf.session_id = s.id AND uf.counted = 1
                AND uf.semantics IN ('includes_cache', 'excludes_cache', 'separate_fields')
                AND uf.cache_read_raw IS NOT NULL) AS known_cache_read,
            (SELECT CASE WHEN COUNT(DISTINCT uf.semantics) > 1 THEN 'mixed' ELSE MAX(uf.semantics) END
              FROM usage_facts uf WHERE uf.session_id = s.id AND uf.counted = 1) AS semantics_kind
         FROM sessions s
         JOIN sources src ON src.id = s.source_id
         WHERE {where_sql}
         ORDER BY CASE WHEN COALESCE(s.end_utc, s.start_utc) IS NULL THEN 1 ELSE 0 END ASC,
                  COALESCE(s.end_utc, s.start_utc) DESC,
                  s.id ASC
         LIMIT ? OFFSET ?"
    );
    let mut list_params = params;
    list_params.push(SqlValue::Integer(limit));
    list_params.push(SqlValue::Integer(offset));
    let mut stmt = db.prepare(&list_sql)?;
    let rows = stmt.query_map(params_from_iter(list_params.iter()), |row| {
        let start_utc: Option<String> = row.get(8)?;
        let known_total_input: Option<i64> = row.get(12)?;
        let known_output: Option<i64> = row.get(13)?;
        let known_cache_read: Option<i64> = row.get(14)?;
        let semantics_kind: Option<String> = row.get(15)?;
        Ok(CandidateSession {
            id: row.get(0)?,
            agent: row.get(1)?,
            root_alias: row.get(2)?,
            adapter_version: row.get(3)?,
            external_id: row.get(4)?,
            project_key: row.get(5)?,
            model: row.get(6)?,
            status: row.get(7)?,
            start_utc: start_utc.clone(),
            end_utc: row.get(9)?,
            time_basis: row.get(10)?,
            date_unknown: start_utc.is_none(),
            duration_ms: row.get(11)?,
            known_total_input,
            known_output,
            known_cache_read,
            input_semantics: semantics_kind
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "unknown".to_string()),
            usage_unknown: known_total_input.is_none() && known_output.is_none(),
        })
    })?;
    let mut items = Vec::new();
    for row in rows {
        items.push(row?);
    }
    let next_offset = offset + items.len() as i64;
    let next_cursor = if next_offset < total_count {
        Some(encode_cursor(next_offset))
    } else {
        None
    };
    Ok(serde_json::to_value(PaginatedCandidates {
        items,
        next_cursor,
        total_count,
        limit,
    })?)
}

fn list_experiments(db: &Connection) -> Result<Value> {
    let mut stmt = db.prepare(
        "SELECT e.id, e.name, e.task_label, e.completion_criterion, e.updated_utc,
                (SELECT COUNT(*) FROM experiment_samples s WHERE s.experiment_id = e.id) AS sample_count
         FROM experiments e
         ORDER BY e.updated_utc DESC, e.id ASC",
    )?;
    let rows = stmt.query_map([], |row| {
        Ok(ExperimentListItem {
            id: row.get(0)?,
            name: row.get(1)?,
            task_label: row.get(2)?,
            completion_criterion: row.get(3)?,
            updated_utc: row.get(4)?,
            sample_count: row.get(5)?,
        })
    })?;
    let mut items = Vec::new();
    for row in rows {
        items.push(row?);
    }
    Ok(json!({ "items": items }))
}

fn get_experiment(db: &Connection, p: &Value) -> Result<Value> {
    let experiment_id = require_id(p, "experimentId", "experiment_id")?;
    let experiment = load_experiment(db, &experiment_id)?;
    let comparison = build_comparison(db, &experiment)?;
    Ok(json!({
        "experiment": experiment,
        "comparison": comparison
    }))
}

fn save_experiment(db: &mut Connection, p: &Value) -> Result<Value> {
    let draft = parse_experiment_draft(p)?;
    validate_sessions_exist(db, &draft)?;
    let now = now_utc();
    let experiment_id = draft
        .id
        .clone()
        .filter(|id| !id.is_empty())
        .unwrap_or_else(|| Uuid::new_v4().to_string());
    let tx = db.transaction()?;
    let exists: i64 = tx.query_row(
        "SELECT COUNT(*) FROM experiments WHERE id = ?1",
        [&experiment_id],
        |row| row.get(0),
    )?;
    if exists == 0 {
        tx.execute(
            "INSERT INTO experiments(id, name, task_label, completion_criterion, notes, created_utc, updated_utc)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?6)",
            params![
                experiment_id,
                draft.name,
                draft.task_label,
                draft.completion_criterion,
                draft.notes,
                now
            ],
        )?;
    } else {
        tx.execute(
            "UPDATE experiments SET name = ?1, task_label = ?2, completion_criterion = ?3, notes = ?4, updated_utc = ?5 WHERE id = ?6",
            params![
                draft.name,
                draft.task_label,
                draft.completion_criterion,
                draft.notes,
                now,
                experiment_id
            ],
        )?;
        tx.execute(
            "DELETE FROM experiment_samples WHERE experiment_id = ?1",
            [&experiment_id],
        )?;
        tx.execute(
            "DELETE FROM experiment_groups WHERE experiment_id = ?1",
            [&experiment_id],
        )?;
    }
    insert_group_with_samples(&tx, &experiment_id, "a", &draft.group_a, &now)?;
    insert_group_with_samples(&tx, &experiment_id, "b", &draft.group_b, &now)?;
    tx.commit()?;
    get_experiment(db, &json!({ "experimentId": experiment_id }))
}

fn delete_experiment(db: &Connection, p: &Value) -> Result<Value> {
    let experiment_id = require_id(p, "experimentId", "experiment_id")?;
    let deleted = db.execute("DELETE FROM experiments WHERE id = ?1", [&experiment_id])?;
    if deleted == 0 {
        bail!("EXPERIMENT_NOT_FOUND:实验不存在或已删除");
    }
    Ok(json!({ "deleted": true, "experimentId": experiment_id }))
}

fn compare_experiment(db: &Connection, p: &Value) -> Result<Value> {
    let experiment_id = require_id(p, "experimentId", "experiment_id")?;
    let experiment = load_experiment(db, &experiment_id)?;
    let comparison = build_comparison(db, &experiment)?;
    Ok(serde_json::to_value(comparison)?)
}

fn insert_group_with_samples(
    tx: &rusqlite::Transaction<'_>,
    experiment_id: &str,
    side: &str,
    group: &GroupDraft,
    now: &str,
) -> Result<()> {
    let group_id = Uuid::new_v4().to_string();
    tx.execute(
        "INSERT INTO experiment_groups(id, experiment_id, side, config_label, model_label, model_version)
         VALUES(?1, ?2, ?3, ?4, ?5, ?6)",
        params![
            group_id,
            experiment_id,
            side,
            group.config_label,
            group.model_label,
            group.model_version
        ],
    )?;
    for sample in &group.samples {
        tx.execute(
            "INSERT INTO experiment_samples(id, experiment_id, group_id, session_id, completion_status, added_utc)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                Uuid::new_v4().to_string(),
                experiment_id,
                group_id,
                sample.session_id,
                sample.completion_status,
                now
            ],
        )?;
    }
    Ok(())
}

fn parse_experiment_draft(p: &Value) -> Result<ExperimentDraft> {
    let name = require_label(p, "name", "name", MAX_NAME_LEN)?;
    let task_label = require_label(p, "taskLabel", "task_label", MAX_LABEL_LEN)?;
    let completion_criterion =
        require_label(p, "completionCriterion", "completion_criterion", MAX_CRITERION_LEN)?;
    let notes = json_str(p, "notes", "notes").unwrap_or_default();
    if notes.chars().count() > MAX_NOTES_LEN {
        bail!("INVALID_ARGUMENT:备注过长");
    }
    let group_a = parse_group_draft(json_get(p, "groupA", "group_a").unwrap_or(&Value::Null), "A")?;
    let group_b = parse_group_draft(json_get(p, "groupB", "group_b").unwrap_or(&Value::Null), "B")?;
    let mut seen = HashSet::new();
    for sample in group_a.samples.iter().chain(group_b.samples.iter()) {
        if !seen.insert(sample.session_id.clone()) {
            bail!("INVALID_ARGUMENT:同一会话不能同时加入 A/B 两组");
        }
    }
    Ok(ExperimentDraft {
        id: json_nonempty_str(p, "id", "id").or_else(|| json_nonempty_str(p, "experimentId", "experiment_id")),
        name,
        task_label,
        completion_criterion,
        notes,
        group_a,
        group_b,
    })
}

fn parse_group_draft(value: &Value, side_label: &str) -> Result<GroupDraft> {
    if !value.is_object() {
        bail!("INVALID_ARGUMENT:缺少 {side_label} 组配置");
    }
    let config_label = require_label(value, "configLabel", "config_label", MAX_LABEL_LEN)?;
    let model_label = json_nonempty_str(value, "modelLabel", "model_label");
    let model_version = json_nonempty_str(value, "modelVersion", "model_version");
    if let Some(label) = &model_label {
        if label.chars().count() > MAX_LABEL_LEN {
            bail!("INVALID_ARGUMENT:{side_label} 组模型名称过长");
        }
    }
    if let Some(version) = &model_version {
        if version.chars().count() > MAX_LABEL_LEN {
            bail!("INVALID_ARGUMENT:{side_label} 组模型版本过长");
        }
    }
    let samples_value = json_get(value, "samples", "samples").cloned().unwrap_or(Value::Array(vec![]));
    let samples_arr = samples_value
        .as_array()
        .ok_or_else(|| anyhow!("INVALID_ARGUMENT:{side_label} 组样本格式无效"))?;
    if samples_arr.is_empty() {
        bail!("INVALID_ARGUMENT:{side_label} 组至少选择 1 个真实会话样本");
    }
    if samples_arr.len() > MAX_SAMPLES_PER_GROUP {
        bail!("INVALID_ARGUMENT:{side_label} 组样本数超过上限 {MAX_SAMPLES_PER_GROUP}");
    }
    let mut samples = Vec::new();
    let mut seen = HashSet::new();
    for item in samples_arr {
        let session_id = if let Some(id) = item.as_str() {
            id.trim().to_string()
        } else {
            json_nonempty_str(item, "sessionId", "session_id")
                .ok_or_else(|| anyhow!("INVALID_ARGUMENT:{side_label} 组样本缺少 sessionId"))?
        };
        if session_id.is_empty() {
            bail!("INVALID_ARGUMENT:{side_label} 组样本 sessionId 无效");
        }
        if !seen.insert(session_id.clone()) {
            bail!("INVALID_ARGUMENT:{side_label} 组存在重复会话");
        }
        let completion_status = json_str(item, "completionStatus", "completion_status")
            .unwrap_or_else(|| "unknown".to_string());
        if !matches!(
            completion_status.as_str(),
            "completed" | "incomplete" | "unknown"
        ) {
            bail!("INVALID_ARGUMENT:完成状态仅支持 completed / incomplete / unknown");
        }
        samples.push(SampleDraft {
            session_id,
            completion_status,
        });
    }
    Ok(GroupDraft {
        config_label,
        model_label,
        model_version,
        samples,
    })
}

fn validate_sessions_exist(db: &Connection, draft: &ExperimentDraft) -> Result<()> {
    for sample in draft
        .group_a
        .samples
        .iter()
        .chain(draft.group_b.samples.iter())
    {
        let exists: i64 = db.query_row(
            "SELECT COUNT(*) FROM sessions WHERE id = ?1",
            [&sample.session_id],
            |row| row.get(0),
        )?;
        if exists == 0 {
            bail!("SESSION_NOT_FOUND:样本会话不在当前索引中");
        }
    }
    Ok(())
}

fn load_experiment(db: &Connection, experiment_id: &str) -> Result<ExperimentRecord> {
    let row = db
        .query_row(
            "SELECT id, name, task_label, completion_criterion, notes, created_utc, updated_utc
             FROM experiments WHERE id = ?1",
            [experiment_id],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, String>(6)?,
                ))
            },
        )
        .optional()?;
    let Some((id, name, task_label, completion_criterion, notes, created_utc, updated_utc)) = row else {
        bail!("EXPERIMENT_NOT_FOUND:实验不存在或已删除");
    };
    let group_a = load_group(db, experiment_id, "a")?;
    let group_b = load_group(db, experiment_id, "b")?;
    Ok(ExperimentRecord {
        id,
        name,
        task_label,
        completion_criterion,
        notes,
        created_utc,
        updated_utc,
        group_a,
        group_b,
    })
}

fn load_group(db: &Connection, experiment_id: &str, side: &str) -> Result<GroupRecord> {
    let group = db
        .query_row(
            "SELECT id, config_label, model_label, model_version FROM experiment_groups WHERE experiment_id = ?1 AND side = ?2",
            params![experiment_id, side],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, Option<String>>(3)?,
                ))
            },
        )
        .optional()?;
    let Some((group_id, config_label, model_label, model_version)) = group else {
        bail!("EXPERIMENT_NOT_FOUND:实验分组缺失");
    };
    let mut stmt = db.prepare(
        "SELECT session_id, completion_status FROM experiment_samples WHERE group_id = ?1 ORDER BY added_utc ASC, session_id ASC",
    )?;
    let rows = stmt.query_map([&group_id], |row| {
        Ok(SampleRecord {
            session_id: row.get(0)?,
            completion_status: row.get(1)?,
        })
    })?;
    let mut samples = Vec::new();
    for row in rows {
        samples.push(row?);
    }
    Ok(GroupRecord {
        id: group_id,
        side: side.to_string(),
        config_label,
        model_label,
        model_version,
        samples,
    })
}

fn build_comparison(db: &Connection, experiment: &ExperimentRecord) -> Result<ComparisonResult> {
    let metrics_a = load_group_metrics(db, &experiment.group_a)?;
    let metrics_b = load_group_metrics(db, &experiment.group_b)?;
    Ok(compare_groups(
        experiment,
        &metrics_a,
        &metrics_b,
    ))
}

fn load_group_metrics(db: &Connection, group: &GroupRecord) -> Result<Vec<SampleMetrics>> {
    let mut items = Vec::new();
    for sample in &group.samples {
        items.push(load_sample_metrics(db, sample)?);
    }
    Ok(items)
}

fn load_sample_metrics(db: &Connection, sample: &SampleRecord) -> Result<SampleMetrics> {
    let session = db
        .query_row(
            "SELECT s.id, src.agent, src.adapter_version, s.model, s.start_utc, s.end_utc, s.time_basis
             FROM sessions s
             JOIN sources src ON src.id = s.source_id
             WHERE s.id = ?1",
            [&sample.session_id],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, Option<String>>(3)?,
                    row.get::<_, Option<String>>(4)?,
                    row.get::<_, Option<String>>(5)?,
                    row.get::<_, String>(6)?,
                ))
            },
        )
        .optional()?;
    let Some((session_id, agent, adapter_version, model, start_utc, end_utc, time_basis)) = session else {
        return Ok(SampleMetrics {
            session_id: sample.session_id.clone(),
            present: false,
            agent: None,
            adapter_version: None,
            model: None,
            start_utc: None,
            date_unknown: true,
            duration_ms: None,
            input_tokens: None,
            cache_read: None,
            output_tokens: None,
            semantics: "missing".to_string(),
            completion_status: sample.completion_status.clone(),
        });
    };
    let usage = load_session_usage(db, &session_id)?;
    let duration_ms = duration_from_source_times(start_utc.as_deref(), end_utc.as_deref(), &time_basis);
    Ok(SampleMetrics {
        session_id,
        present: true,
        agent: Some(agent),
        adapter_version: Some(adapter_version),
        model,
        date_unknown: start_utc.is_none(),
        start_utc,
        duration_ms,
        input_tokens: usage.input_tokens,
        cache_read: usage.cache_read,
        output_tokens: usage.output_tokens,
        semantics: usage.semantics,
        completion_status: sample.completion_status.clone(),
    })
}

fn load_session_usage(db: &Connection, session_id: &str) -> Result<SessionUsage> {
    let mut stmt = db.prepare(
        "SELECT semantics, total_input_value, cache_read_raw, output_raw
         FROM usage_facts
         WHERE session_id = ?1 AND counted = 1",
    )?;
    let rows = stmt.query_map([session_id], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, Option<i64>>(1)?,
            row.get::<_, Option<i64>>(2)?,
            row.get::<_, Option<i64>>(3)?,
        ))
    })?;
    let mut semantics_set: BTreeSet<String> = BTreeSet::new();
    let mut input_sum: Option<i64> = None;
    let mut cache_sum: Option<i64> = None;
    let mut output_sum: Option<i64> = None;
    let mut input_semantics_ok = true;
    for row in rows {
        let (semantics, total_input, cache_read, output_raw) = row?;
        semantics_set.insert(semantics.clone());
        match semantics.as_str() {
            "includes_cache" | "excludes_cache" => {
                if let Some(value) = total_input {
                    input_sum = Some(input_sum.unwrap_or(0) + value);
                }
            }
            "separate_fields" => {
                input_semantics_ok = false;
            }
            _ => {
                input_semantics_ok = false;
            }
        }
        if matches!(
            semantics.as_str(),
            "includes_cache" | "excludes_cache" | "separate_fields"
        ) {
            if let Some(value) = cache_read {
                cache_sum = Some(cache_sum.unwrap_or(0) + value);
            }
            if let Some(value) = output_raw {
                output_sum = Some(output_sum.unwrap_or(0) + value);
            }
        }
    }
    let semantics = if semantics_set.is_empty() {
        "unknown".to_string()
    } else if semantics_set.len() > 1 {
        "mixed".to_string()
    } else {
        semantics_set.iter().next().cloned().unwrap_or_else(|| "unknown".to_string())
    };
    if !input_semantics_ok {
        input_sum = None;
    }
    if semantics == "mixed" {
        input_sum = None;
        cache_sum = None;
        output_sum = None;
    }
    Ok(SessionUsage {
        input_tokens: input_sum,
        cache_read: cache_sum,
        output_tokens: output_sum,
        semantics,
    })
}

fn duration_from_source_times(
    start_utc: Option<&str>,
    end_utc: Option<&str>,
    time_basis: &str,
) -> Option<i64> {
    if time_basis != "source" {
        return None;
    }
    let start = start_utc?;
    let end = end_utc?;
    let start_ms = parse_utc_millis(start)?;
    let end_ms = parse_utc_millis(end)?;
    if end_ms < start_ms {
        return None;
    }
    Some(end_ms - start_ms)
}

fn parse_utc_millis(value: &str) -> Option<i64> {
    chrono::DateTime::parse_from_rfc3339(value)
        .ok()
        .map(|dt| dt.timestamp_millis())
}

fn compare_groups(
    experiment: &ExperimentRecord,
    samples_a: &[SampleMetrics],
    samples_b: &[SampleMetrics],
) -> ComparisonResult {
    let stats_a = summarize_group(&experiment.group_a, samples_a);
    let stats_b = summarize_group(&experiment.group_b, samples_b);
    let mut reasons: Vec<IncomparableReason> = Vec::new();
    collect_group_reasons("A", &stats_a, &mut reasons);
    collect_group_reasons("B", &stats_b, &mut reasons);
    if stats_a.observed_models.len() == 1
        && stats_b.observed_models.len() == 1
        && stats_a.observed_models[0] != stats_b.observed_models[0]
    {
        reasons.push(reason(
            "DIFFERENT_MODELS",
            "两组观察到的模型不同，不可直接比较，不宣称收益。",
        ));
    }
    if declared_differs(
        experiment.group_a.model_label.as_deref(),
        experiment.group_b.model_label.as_deref(),
    ) {
        reasons.push(reason(
            "DIFFERENT_DECLARED_MODELS",
            "两组人工标注的模型不同，不可直接比较，不宣称收益。",
        ));
    }
    if declared_differs(
        experiment.group_a.model_version.as_deref(),
        experiment.group_b.model_version.as_deref(),
    ) {
        reasons.push(reason(
            "DIFFERENT_MODEL_VERSIONS",
            "两组模型版本不同，不可直接比较，不宣称收益。",
        ));
    }
    if stats_a.observed_versions.len() == 1
        && stats_b.observed_versions.len() == 1
        && stats_a.observed_versions[0] != stats_b.observed_versions[0]
    {
        reasons.push(reason(
            "DIFFERENT_ADAPTER_VERSIONS",
            "两组适配器版本不同，计量口径可能不一致，不可直接比较。",
        ));
    }
    if !stats_a.semantics_set.is_empty()
        && !stats_b.semantics_set.is_empty()
        && stats_a.semantics_set != stats_b.semantics_set
    {
        reasons.push(reason(
            "DIFFERENT_SEMANTICS",
            "两组用量口径不同，不能把输入或缓存数字直接相减，不宣称收益。",
        ));
    }
    if stats_a.sample_count < MIN_RECOMMENDED_SAMPLES || stats_b.sample_count < MIN_RECOMMENDED_SAMPLES
    {
        reasons.push(reason(
            "INSUFFICIENT_SAMPLES",
            "建议每组至少 5 个同类任务样本；当前样本量不足，不宣称收益。",
        ));
    }
    if experiment.completion_criterion.trim().is_empty() {
        reasons.push(reason(
            "CRITERION_MISSING",
            "缺少完成判据，完成率不可解释。",
        ));
    }
    let hard_block = reasons.iter().any(|item| item.code != "INSUFFICIENT_SAMPLES");
    let comparable = !hard_block
        && stats_a.valid_session_count > 0
        && stats_b.valid_session_count > 0
        && stats_a.sample_count >= MIN_RECOMMENDED_SAMPLES
        && stats_b.sample_count >= MIN_RECOMMENDED_SAMPLES;
    let differences = MetricDifferences {
        input_median: diff_if_comparable(comparable, stats_a.input.median, stats_b.input.median),
        cache_median: diff_if_comparable(comparable, stats_a.cache.median, stats_b.cache.median),
        output_median: diff_if_comparable(comparable, stats_a.output.median, stats_b.output.median),
        duration_median: diff_if_comparable(
            comparable,
            stats_a.duration.median,
            stats_b.duration.median,
        ),
        completion_rate: diff_if_comparable(
            comparable,
            stats_a.completion_rate,
            stats_b.completion_rate,
        ),
    };
    ComparisonResult {
        experiment_id: experiment.id.clone(),
        task_label: experiment.task_label.clone(),
        completion_criterion: experiment.completion_criterion.clone(),
        comparable,
        can_claim_benefit: false,
        benefit_note: if comparable {
            "两组在模型、版本与口径上未发现硬性冲突。下列差异仅为观察值，不宣称优化收益。".to_string()
        } else {
            "当前对照不可直接比较，不显示收益结论，也不把未知值补成 0。".to_string()
        },
        reasons,
        group_a: stats_a,
        group_b: stats_b,
        differences,
        min_recommended_samples: MIN_RECOMMENDED_SAMPLES,
    }
}

fn declared_differs(left: Option<&str>, right: Option<&str>) -> bool {
    match (left.map(str::trim).filter(|s| !s.is_empty()), right.map(str::trim).filter(|s| !s.is_empty())) {
        (Some(a), Some(b)) => a != b,
        _ => false,
    }
}

fn collect_group_reasons(side: &str, stats: &GroupStats, reasons: &mut Vec<IncomparableReason>) {
    if stats.missing_session_count > 0 {
        reasons.push(reason(
            "MISSING_SESSIONS",
            &format!("{side} 组有样本已不在当前索引中，有效数不含这些会话。"),
        ));
    }
    if stats.observed_models.len() > 1 {
        reasons.push(reason(
            "MIXED_MODELS",
            &format!("{side} 组内混有多个模型，不可直接比较，不宣称收益。"),
        ));
    }
    if stats.unknown_model_count > 0 {
        reasons.push(reason(
            "UNKNOWN_MODEL",
            &format!("{side} 组存在模型未知的会话，不能当作同一模型。"),
        ));
    }
    if stats.semantics_set.len() > 1 || stats.semantics_set.iter().any(|s| s == "mixed") {
        reasons.push(reason(
            "MIXED_SEMANTICS",
            &format!("{side} 组用量口径混杂，未知口径不参与合计，不宣称收益。"),
        ));
    }
    if stats.undated_count > 0 {
        reasons.push(reason(
            "UNKNOWN_DATES",
            &format!("{side} 组有日期未知的会话，耗时保持未知，不编造日期。"),
        ));
    }
    if stats.input.valid_count == 0 && stats.sample_count > 0 {
        reasons.push(reason(
            "UNKNOWN_USAGE",
            &format!("{side} 组没有可核对的输入用量，未知不补零。"),
        ));
    }
}

fn summarize_group(group: &GroupRecord, samples: &[SampleMetrics]) -> GroupStats {
    let sample_count = samples.len() as i64;
    let missing_session_count = samples.iter().filter(|s| !s.present).count() as i64;
    let valid_session_count = sample_count - missing_session_count;
    let undated_count = samples.iter().filter(|s| s.present && s.date_unknown).count() as i64;
    let unknown_model_count = samples
        .iter()
        .filter(|s| s.present && s.model.as_ref().map(|m| m.trim().is_empty()).unwrap_or(true))
        .count() as i64;
    let mut observed_models: BTreeSet<String> = BTreeSet::new();
    let mut observed_versions: BTreeSet<String> = BTreeSet::new();
    let mut observed_agents: BTreeSet<String> = BTreeSet::new();
    let mut semantics_set: BTreeSet<String> = BTreeSet::new();
    let mut input_values = Vec::new();
    let mut cache_values = Vec::new();
    let mut output_values = Vec::new();
    let mut duration_values = Vec::new();
    let mut completed = 0i64;
    let mut incomplete = 0i64;
    let mut unknown_completion = 0i64;
    for sample in samples {
        if !sample.present {
            continue;
        }
        if let Some(model) = sample.model.as_ref().map(|m| m.trim()).filter(|m| !m.is_empty()) {
            observed_models.insert(model.to_string());
        }
        if let Some(version) = sample.adapter_version.as_ref() {
            observed_versions.insert(version.clone());
        }
        if let Some(agent) = sample.agent.as_ref() {
            observed_agents.insert(agent.clone());
        }
        if sample.semantics != "unknown" && sample.semantics != "missing" {
            semantics_set.insert(sample.semantics.clone());
        }
        if let Some(value) = sample.input_tokens {
            input_values.push(value as f64);
        }
        if let Some(value) = sample.cache_read {
            cache_values.push(value as f64);
        }
        if let Some(value) = sample.output_tokens {
            output_values.push(value as f64);
        }
        if let Some(value) = sample.duration_ms {
            duration_values.push(value as f64);
        }
        match sample.completion_status.as_str() {
            "completed" => completed += 1,
            "incomplete" => incomplete += 1,
            _ => unknown_completion += 1,
        }
    }
    let known_completion = completed + incomplete;
    let completion_rate = if known_completion > 0 {
        Some(completed as f64 / known_completion as f64)
    } else {
        None
    };
    GroupStats {
        side: group.side.clone(),
        config_label: group.config_label.clone(),
        declared_model: group.model_label.clone(),
        declared_version: group.model_version.clone(),
        sample_count,
        valid_session_count,
        missing_session_count,
        undated_count,
        unknown_model_count,
        observed_models: observed_models.into_iter().collect(),
        observed_versions: observed_versions.into_iter().collect(),
        observed_agents: observed_agents.into_iter().collect(),
        semantics_set: semantics_set.into_iter().collect(),
        input: summarize_metric(&input_values, sample_count),
        cache: summarize_metric(&cache_values, sample_count),
        output: summarize_metric(&output_values, sample_count),
        duration: summarize_metric(&duration_values, sample_count),
        completed_count: completed,
        incomplete_count: incomplete,
        unknown_completion_count: unknown_completion,
        completion_rate,
        samples: samples
            .iter()
            .map(|sample| SampleView {
                session_id: sample.session_id.clone(),
                present: sample.present,
                agent: sample.agent.clone(),
                model: sample.model.clone(),
                adapter_version: sample.adapter_version.clone(),
                date_unknown: sample.date_unknown,
                start_utc: sample.start_utc.clone(),
                duration_ms: sample.duration_ms,
                input_tokens: sample.input_tokens,
                cache_read: sample.cache_read,
                output_tokens: sample.output_tokens,
                semantics: sample.semantics.clone(),
                completion_status: sample.completion_status.clone(),
            })
            .collect(),
    }
}

fn summarize_metric(values: &[f64], sample_count: i64) -> MetricSummary {
    let valid_count = values.len() as i64;
    if values.is_empty() {
        return MetricSummary {
            sample_count,
            valid_count: 0,
            unknown_count: sample_count,
            median: None,
            dispersion_iqr: None,
            min: None,
            max: None,
        };
    }
    let mut sorted = values.to_vec();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    MetricSummary {
        sample_count,
        valid_count,
        unknown_count: sample_count - valid_count,
        median: Some(median_sorted(&sorted)),
        dispersion_iqr: iqr_sorted(&sorted),
        min: sorted.first().copied(),
        max: sorted.last().copied(),
    }
}

fn median_sorted(sorted: &[f64]) -> f64 {
    let n = sorted.len();
    if n % 2 == 1 {
        sorted[n / 2]
    } else {
        (sorted[n / 2 - 1] + sorted[n / 2]) / 2.0
    }
}

fn iqr_sorted(sorted: &[f64]) -> Option<f64> {
    if sorted.len() < 2 {
        return None;
    }
    let q1 = percentile_nearest(sorted, 0.25);
    let q3 = percentile_nearest(sorted, 0.75);
    Some(q3 - q1)
}

fn percentile_nearest(sorted: &[f64], percentile: f64) -> f64 {
    let n = sorted.len();
    let rank = ((percentile * n as f64).ceil() as usize).clamp(1, n);
    sorted[rank - 1]
}

fn diff_if_comparable(comparable: bool, left: Option<f64>, right: Option<f64>) -> Option<f64> {
    if !comparable {
        return None;
    }
    match (left, right) {
        (Some(a), Some(b)) => Some(b - a),
        _ => None,
    }
}

fn reason(code: &str, message: &str) -> IncomparableReason {
    IncomparableReason {
        code: code.to_string(),
        message: message.to_string(),
    }
}

fn table_exists(db: &Connection, name: &str) -> Result<bool> {
    let count: i64 = db.query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
        [name],
        |row| row.get(0),
    )?;
    Ok(count > 0)
}

fn clamp_page_limit(limit: Option<i64>) -> i64 {
    match limit {
        Some(value) if value > 0 => value.min(MAX_PAGE_LIMIT),
        _ => DEFAULT_PAGE_LIMIT,
    }
}

fn encode_cursor(offset: i64) -> String {
    offset.to_string()
}

fn decode_cursor(cursor: Option<&str>) -> i64 {
    cursor
        .and_then(|value| value.parse::<i64>().ok())
        .filter(|value| *value >= 0)
        .unwrap_or(0)
}

fn require_id(p: &Value, camel: &str, snake: &str) -> Result<String> {
    json_nonempty_str(p, camel, snake).ok_or_else(|| anyhow!("INVALID_ARGUMENT:缺少 {camel}"))
}

fn require_label(p: &Value, camel: &str, snake: &str, max_len: usize) -> Result<String> {
    let value = json_nonempty_str(p, camel, snake)
        .ok_or_else(|| anyhow!("INVALID_ARGUMENT:缺少 {camel}"))?;
    if value.chars().count() > max_len {
        bail!("INVALID_ARGUMENT:{camel} 过长");
    }
    Ok(value)
}

fn json_get<'a>(value: &'a Value, camel: &str, snake: &str) -> Option<&'a Value> {
    value.get(camel).or_else(|| value.get(snake))
}

fn json_str(value: &Value, camel: &str, snake: &str) -> Option<String> {
    json_get(value, camel, snake).and_then(|item| {
        if item.is_null() {
            None
        } else {
            item.as_str().map(|s| s.to_string()).or_else(|| {
                if item.is_number() || item.is_boolean() {
                    Some(item.to_string())
                } else {
                    None
                }
            })
        }
    })
}

fn json_nonempty_str(value: &Value, camel: &str, snake: &str) -> Option<String> {
    json_str(value, camel, snake)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn json_i64(value: &Value, camel: &str, snake: &str) -> Option<i64> {
    json_get(value, camel, snake).and_then(|item| {
        item.as_i64()
            .or_else(|| item.as_u64().and_then(|n| i64::try_from(n).ok()))
            .or_else(|| item.as_str().and_then(|s| s.parse().ok()))
    })
}

fn json_bool(value: &Value, camel: &str, snake: &str) -> Option<bool> {
    json_get(value, camel, snake).and_then(|item| {
        item.as_bool().or_else(|| match item.as_str() {
            Some("true") | Some("1") => Some(true),
            Some("false") | Some("0") => Some(false),
            _ => None,
        })
    })
}

fn push_eq_filter(
    clauses: &mut Vec<String>,
    params: &mut Vec<SqlValue>,
    filter: &Value,
    camel: &str,
    snake: &str,
    column: &str,
) {
    if let Some(value) = json_nonempty_str(filter, camel, snake) {
        if value != "all" {
            clauses.push(format!("{column} = ?"));
            params.push(SqlValue::Text(value));
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PaginatedCandidates {
    items: Vec<CandidateSession>,
    next_cursor: Option<String>,
    total_count: i64,
    limit: i64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct CandidateSession {
    id: String,
    agent: String,
    root_alias: String,
    adapter_version: String,
    external_id: String,
    project_key: Option<String>,
    model: Option<String>,
    status: String,
    start_utc: Option<String>,
    end_utc: Option<String>,
    time_basis: String,
    date_unknown: bool,
    duration_ms: Option<i64>,
    known_total_input: Option<i64>,
    known_output: Option<i64>,
    known_cache_read: Option<i64>,
    input_semantics: String,
    usage_unknown: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ExperimentListItem {
    id: String,
    name: String,
    task_label: String,
    completion_criterion: String,
    updated_utc: String,
    sample_count: i64,
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
struct ExperimentRecord {
    id: String,
    name: String,
    task_label: String,
    completion_criterion: String,
    notes: String,
    created_utc: String,
    updated_utc: String,
    group_a: GroupRecord,
    group_b: GroupRecord,
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
struct GroupRecord {
    id: String,
    side: String,
    config_label: String,
    model_label: Option<String>,
    model_version: Option<String>,
    samples: Vec<SampleRecord>,
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
struct SampleRecord {
    session_id: String,
    completion_status: String,
}

struct ExperimentDraft {
    id: Option<String>,
    name: String,
    task_label: String,
    completion_criterion: String,
    notes: String,
    group_a: GroupDraft,
    group_b: GroupDraft,
}

struct GroupDraft {
    config_label: String,
    model_label: Option<String>,
    model_version: Option<String>,
    samples: Vec<SampleDraft>,
}

struct SampleDraft {
    session_id: String,
    completion_status: String,
}

struct SessionUsage {
    input_tokens: Option<i64>,
    cache_read: Option<i64>,
    output_tokens: Option<i64>,
    semantics: String,
}

#[derive(Clone)]
struct SampleMetrics {
    session_id: String,
    present: bool,
    agent: Option<String>,
    adapter_version: Option<String>,
    model: Option<String>,
    start_utc: Option<String>,
    date_unknown: bool,
    duration_ms: Option<i64>,
    input_tokens: Option<i64>,
    cache_read: Option<i64>,
    output_tokens: Option<i64>,
    semantics: String,
    completion_status: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ComparisonResult {
    experiment_id: String,
    task_label: String,
    completion_criterion: String,
    comparable: bool,
    can_claim_benefit: bool,
    benefit_note: String,
    reasons: Vec<IncomparableReason>,
    group_a: GroupStats,
    group_b: GroupStats,
    differences: MetricDifferences,
    min_recommended_samples: i64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct IncomparableReason {
    code: String,
    message: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct GroupStats {
    side: String,
    config_label: String,
    declared_model: Option<String>,
    declared_version: Option<String>,
    sample_count: i64,
    valid_session_count: i64,
    missing_session_count: i64,
    undated_count: i64,
    unknown_model_count: i64,
    observed_models: Vec<String>,
    observed_versions: Vec<String>,
    observed_agents: Vec<String>,
    semantics_set: Vec<String>,
    input: MetricSummary,
    cache: MetricSummary,
    output: MetricSummary,
    duration: MetricSummary,
    completed_count: i64,
    incomplete_count: i64,
    unknown_completion_count: i64,
    completion_rate: Option<f64>,
    samples: Vec<SampleView>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct MetricSummary {
    sample_count: i64,
    valid_count: i64,
    unknown_count: i64,
    median: Option<f64>,
    dispersion_iqr: Option<f64>,
    min: Option<f64>,
    max: Option<f64>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct MetricDifferences {
    input_median: Option<f64>,
    cache_median: Option<f64>,
    output_median: Option<f64>,
    duration_median: Option<f64>,
    completion_rate: Option<f64>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SampleView {
    session_id: String,
    present: bool,
    agent: Option<String>,
    model: Option<String>,
    adapter_version: Option<String>,
    date_unknown: bool,
    start_utc: Option<String>,
    duration_ms: Option<i64>,
    input_tokens: Option<i64>,
    cache_read: Option<i64>,
    output_tokens: Option<i64>,
    semantics: String,
    completion_status: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::OpenFlags;
    use std::path::Path;

    fn open_memory() -> Connection {
        let conn = crate::db::open(Path::new(":memory:")).expect("open memory db");
        ensure_schema(&conn).expect("experiments schema");
        conn
    }

    fn enable(db: &mut Connection) {
        dispatch(db, "set_enabled", &json!({ "enabled": true })).expect("enable");
    }

    fn insert_source(db: &Connection, source_id: &str, agent: &str, adapter_version: &str) {
        db.execute(
            "INSERT INTO sources(id, agent, root_alias, adapter_version, capabilities_json, state, created_utc)
             VALUES(?1, ?2, ?3, ?4, '{}', 'active', '2026-01-01T00:00:00Z')",
            params![source_id, agent, format!("{agent}-alias"), adapter_version],
        )
        .expect("insert source");
        db.execute(
            "INSERT INTO files(id, source_id, physical_id, relative_path, file_alias, active)
             VALUES(?1, ?2, ?3, 'synthetic.jsonl', 'alias.jsonl', 1)",
            params![format!("file-{source_id}"), source_id, format!("phys-{source_id}")],
        )
        .expect("insert file");
    }

    fn insert_session(
        db: &Connection,
        session_id: &str,
        source_id: &str,
        model: Option<&str>,
        start_utc: Option<&str>,
        end_utc: Option<&str>,
        time_basis: &str,
        project_key: &str,
    ) {
        db.execute(
            "INSERT INTO sessions(id, source_id, external_id, project_key, model, status, start_utc, end_utc, time_basis)
             VALUES(?1, ?2, ?3, ?4, ?5, 'completed', ?6, ?7, ?8)",
            params![
                session_id,
                source_id,
                format!("ext-{session_id}"),
                project_key,
                model,
                start_utc,
                end_utc,
                time_basis
            ],
        )
        .expect("insert session");
        let file_id = format!("file-{source_id}");
        let event_offset: i64 = db
            .query_row(
                "SELECT COALESCE(MAX(offset), -1) + 1 FROM events WHERE file_id = ?1",
                [&file_id],
                |row| row.get(0),
            )
            .expect("next event offset");
        db.execute(
            "INSERT INTO events(id, source_id, session_id, file_id, offset, kind, observed_utc, adapter_version, summary)
             VALUES(?1, ?2, ?3, ?4, ?5, 'usage_reported', '2026-01-01T00:00:00Z', 'test', '')",
            params![
                format!("event-{session_id}"),
                source_id,
                session_id,
                file_id,
                event_offset
            ],
        )
        .expect("insert event");
    }

    fn insert_usage(
        db: &Connection,
        session_id: &str,
        source_id: &str,
        semantics: &str,
        input: Option<i64>,
        cache: Option<i64>,
        output: Option<i64>,
    ) {
        db.execute(
            "INSERT INTO usage_facts(
                id, source_id, session_id, event_id, fact_key, scope, mode, semantics,
                input_raw, cache_read_raw, output_raw, total_input_value, quality_json, counted
             ) VALUES(?1, ?2, ?3, ?4, ?5, 'request', 'delta', ?6, ?7, ?8, ?9, ?10, '{}', 1)",
            params![
                format!("usage-{session_id}"),
                source_id,
                session_id,
                format!("event-{session_id}"),
                format!("fact-{session_id}"),
                semantics,
                input,
                cache,
                output,
                input
            ],
        )
        .expect("insert usage");
    }

    fn seed_comparable_codex(db: &Connection) {
        insert_source(db, "src-codex", "codex", "codex-v1");
        for i in 0..5 {
            let id = format!("a{i}");
            insert_session(
                db,
                &id,
                "src-codex",
                Some("gpt-test"),
                Some("2026-01-01T00:00:00Z"),
                Some("2026-01-01T00:10:00Z"),
                "source",
                "proj-alpha",
            );
            insert_usage(db, &id, "src-codex", "includes_cache", Some(1000 + i * 10), Some(100), Some(20));
        }
        for i in 0..5 {
            let id = format!("b{i}");
            insert_session(
                db,
                &id,
                "src-codex",
                Some("gpt-test"),
                Some("2026-01-02T00:00:00Z"),
                Some("2026-01-02T00:08:00Z"),
                "source",
                "proj-alpha",
            );
            insert_usage(db, &id, "src-codex", "includes_cache", Some(800 + i * 10), Some(80), Some(18));
        }
    }

    fn sample_payload(ids: &[&str], status: &str) -> Vec<Value> {
        ids.iter()
            .map(|id| json!({ "sessionId": id, "completionStatus": status }))
            .collect()
    }

    fn save_two_groups(
        db: &mut Connection,
        a_ids: &[&str],
        b_ids: &[&str],
        model_a: &str,
        model_b: &str,
    ) -> Value {
        dispatch(
            db,
            "save_experiment",
            &json!({
                "name": "合成对照",
                "taskLabel": "同类修复任务",
                "completionCriterion": "用户确认任务完成",
                "groupA": {
                    "configLabel": "基线配置",
                    "modelLabel": model_a,
                    "modelVersion": "1",
                    "samples": sample_payload(a_ids, "completed")
                },
                "groupB": {
                    "configLabel": "优化配置",
                    "modelLabel": model_b,
                    "modelVersion": "1",
                    "samples": sample_payload(b_ids, "completed")
                }
            }),
        )
        .expect("save experiment")
    }

    #[test]
    fn default_switch_is_off_and_blocks_queries() {
        let mut db = open_memory();
        let status = dispatch(&mut db, "get_status", &json!({})).expect("status");
        assert_eq!(status["enabled"], json!(false));
        assert_eq!(status["defaultEnabled"], json!(false));
        let err = dispatch(&mut db, "list_experiments", &json!({})).unwrap_err();
        assert!(err.to_string().contains("FEATURE_DISABLED"));
        let preview = dispatch(&mut db, "preview", &json!({})).expect("preview");
        assert!(preview["enableSteps"].as_array().unwrap().len() >= 4);
        assert!(preview["preview"]["rules"].as_array().unwrap().len() >= 3);
    }

    #[test]
    fn persist_reopen_and_delete_experiment() {
        let mut db = open_memory();
        seed_comparable_codex(&db);
        enable(&mut db);
        let saved = save_two_groups(
            &mut db,
            &["a0", "a1", "a2", "a3", "a4"],
            &["b0", "b1", "b2", "b3", "b4"],
            "gpt-test",
            "gpt-test",
        );
        let experiment_id = saved["experiment"]["id"].as_str().unwrap().to_string();
        let listed = dispatch(&mut db, "list_experiments", &json!({})).expect("list");
        assert_eq!(listed["items"].as_array().unwrap().len(), 1);
        let reopened = dispatch(
            &mut db,
            "get_experiment",
            &json!({ "experimentId": experiment_id }),
        )
        .expect("reopen");
        assert_eq!(reopened["experiment"]["taskLabel"], json!("同类修复任务"));
        assert_eq!(
            reopened["experiment"]["groupA"]["samples"]
                .as_array()
                .unwrap()
                .len(),
            5
        );
        dispatch(
            &mut db,
            "delete_experiment",
            &json!({ "experimentId": experiment_id }),
        )
        .expect("delete");
        let listed_after = dispatch(&mut db, "list_experiments", &json!({})).expect("list after");
        assert_eq!(listed_after["items"].as_array().unwrap().len(), 0);
        let missing = dispatch(
            &mut db,
            "get_experiment",
            &json!({ "experimentId": experiment_id }),
        )
        .unwrap_err();
        assert!(missing.to_string().contains("EXPERIMENT_NOT_FOUND"));
    }

    #[test]
    fn at14_different_models_are_incomparable_and_do_not_claim_benefit() {
        let mut db = open_memory();
        insert_source(&db, "src-codex", "codex", "codex-v1");
        for i in 0..5 {
            let id = format!("a{i}");
            insert_session(
                &db,
                &id,
                "src-codex",
                Some("model-alpha"),
                Some("2026-01-01T00:00:00Z"),
                Some("2026-01-01T00:10:00Z"),
                "source",
                "proj-alpha",
            );
            insert_usage(
                &db,
                &id,
                "src-codex",
                "includes_cache",
                Some(1200),
                Some(100),
                Some(20),
            );
        }
        for i in 0..5 {
            let id = format!("b{i}");
            insert_session(
                &db,
                &id,
                "src-codex",
                Some("model-beta"),
                Some("2026-01-02T00:00:00Z"),
                Some("2026-01-02T00:08:00Z"),
                "source",
                "proj-alpha",
            );
            insert_usage(
                &db,
                &id,
                "src-codex",
                "includes_cache",
                Some(900),
                Some(80),
                Some(18),
            );
        }
        enable(&mut db);
        let saved = save_two_groups(
            &mut db,
            &["a0", "a1", "a2", "a3", "a4"],
            &["b0", "b1", "b2", "b3", "b4"],
            "model-alpha",
            "model-beta",
        );
        let comparison = &saved["comparison"];
        assert_eq!(comparison["comparable"], json!(false));
        assert_eq!(comparison["canClaimBenefit"], json!(false));
        assert!(comparison["differences"]["inputMedian"].is_null());
        let reasons = comparison["reasons"].as_array().unwrap();
        assert!(reasons.iter().any(|item| item["code"] == json!("DIFFERENT_MODELS")));
        let encoded = comparison.to_string();
        assert!(!encoded.contains("prompt"));
        assert!(!encoded.contains(":\\"));
        assert!(!encoded.contains("/Users/"));
    }

    #[test]
    fn unknown_usage_is_not_treated_as_zero() {
        let mut db = open_memory();
        insert_source(&db, "src-cursor", "cursor", "cursor-v1");
        insert_source(&db, "src-codex", "codex", "codex-v1");
        for i in 0..5 {
            let id = format!("c{i}");
            insert_session(
                &db,
                &id,
                "src-cursor",
                Some("cursor-model"),
                None,
                None,
                "missing",
                "proj-cursor",
            );
        }
        for i in 0..5 {
            let id = format!("d{i}");
            insert_session(
                &db,
                &id,
                "src-codex",
                Some("cursor-model"),
                Some("2026-01-01T00:00:00Z"),
                Some("2026-01-01T00:05:00Z"),
                "source",
                "proj-codex",
            );
            insert_usage(
                &db,
                &id,
                "src-codex",
                "includes_cache",
                Some(500),
                Some(10),
                Some(5),
            );
        }
        enable(&mut db);
        let saved = save_two_groups(
            &mut db,
            &["c0", "c1", "c2", "c3", "c4"],
            &["d0", "d1", "d2", "d3", "d4"],
            "cursor-model",
            "cursor-model",
        );
        let group_a = &saved["comparison"]["groupA"];
        assert_eq!(group_a["input"]["validCount"], json!(0));
        assert!(group_a["input"]["median"].is_null());
        assert_eq!(group_a["undatedCount"], json!(5));
        assert!(group_a["duration"]["median"].is_null());
        assert_eq!(saved["comparison"]["canClaimBenefit"], json!(false));
        let reasons = saved["comparison"]["reasons"].as_array().unwrap();
        assert!(reasons.iter().any(|item| item["code"] == json!("UNKNOWN_USAGE")));
        assert!(reasons.iter().any(|item| item["code"] == json!("UNKNOWN_DATES")));
    }

    #[test]
    fn mixed_semantics_do_not_claim_benefit() {
        let mut db = open_memory();
        insert_source(&db, "src-codex", "codex", "codex-v1");
        insert_source(&db, "src-anti", "antigravity", "antigravity-v1.1.0");
        for i in 0..5 {
            let id = format!("a{i}");
            insert_session(
                &db,
                &id,
                "src-codex",
                Some("shared-model"),
                Some("2026-01-01T00:00:00Z"),
                Some("2026-01-01T00:10:00Z"),
                "source",
                "proj-alpha",
            );
            insert_usage(
                &db,
                &id,
                "src-codex",
                "includes_cache",
                Some(1100),
                Some(90),
                Some(12),
            );
        }
        for i in 0..5 {
            let id = format!("b{i}");
            insert_session(
                &db,
                &id,
                "src-anti",
                Some("shared-model"),
                Some("2026-01-02T00:00:00Z"),
                Some("2026-01-02T00:09:00Z"),
                "source",
                "proj-anti",
            );
            insert_usage(
                &db,
                &id,
                "src-anti",
                "separate_fields",
                Some(100),
                Some(500),
                Some(20),
            );
        }
        enable(&mut db);
        let saved = save_two_groups(
            &mut db,
            &["a0", "a1", "a2", "a3", "a4"],
            &["b0", "b1", "b2", "b3", "b4"],
            "shared-model",
            "shared-model",
        );
        assert_eq!(saved["comparison"]["comparable"], json!(false));
        assert_eq!(saved["comparison"]["canClaimBenefit"], json!(false));
        assert!(saved["comparison"]["groupB"]["input"]["median"].is_null());
        let reasons = saved["comparison"]["reasons"].as_array().unwrap();
        assert!(reasons
            .iter()
            .any(|item| item["code"] == json!("DIFFERENT_SEMANTICS")));
    }

    #[test]
    fn comparable_same_model_reports_median_dispersion_and_difference() {
        let mut db = open_memory();
        seed_comparable_codex(&db);
        enable(&mut db);
        let saved = save_two_groups(
            &mut db,
            &["a0", "a1", "a2", "a3", "a4"],
            &["b0", "b1", "b2", "b3", "b4"],
            "gpt-test",
            "gpt-test",
        );
        let comparison = &saved["comparison"];
        assert_eq!(comparison["comparable"], json!(true));
        assert_eq!(comparison["canClaimBenefit"], json!(false));
        assert_eq!(comparison["groupA"]["sampleCount"], json!(5));
        assert_eq!(comparison["groupA"]["input"]["validCount"], json!(5));
        assert_eq!(comparison["groupA"]["input"]["median"], json!(1020.0));
        assert_eq!(comparison["groupB"]["input"]["median"], json!(820.0));
        assert_eq!(comparison["differences"]["inputMedian"], json!(-200.0));
        assert!(comparison["groupA"]["input"]["dispersionIqr"].as_f64().unwrap() > 0.0);
        assert_eq!(comparison["groupA"]["completionRate"], json!(1.0));
    }

    #[test]
    fn search_pagination_and_three_agents() {
        let mut db = open_memory();
        insert_source(&db, "src-codex", "codex", "codex-v1");
        insert_source(&db, "src-cursor", "cursor", "cursor-v1");
        insert_source(&db, "src-anti", "antigravity", "antigravity-v1");
        for i in 0..30 {
            insert_session(
                &db,
                &format!("codex-{i:02}"),
                "src-codex",
                Some("m-codex"),
                Some("2026-01-01T00:00:00Z"),
                Some("2026-01-01T00:01:00Z"),
                "source",
                "alpha-project",
            );
        }
        insert_session(
            &db,
            "cursor-1",
            "src-cursor",
            Some("m-cursor"),
            None,
            None,
            "missing",
            "beta-project",
        );
        insert_session(
            &db,
            "anti-1",
            "src-anti",
            Some("m-anti"),
            Some("2026-01-03T00:00:00Z"),
            Some("2026-01-03T00:02:00Z"),
            "source",
            "gamma-project",
        );
        enable(&mut db);
        let page1 = dispatch(
            &mut db,
            "list_candidate_sessions",
            &json!({ "limit": 10, "filter": { "agent": "codex" } }),
        )
        .expect("page1");
        assert_eq!(page1["items"].as_array().unwrap().len(), 10);
        assert_eq!(page1["totalCount"], json!(30));
        assert!(page1["nextCursor"].as_str().is_some());
        let page2 = dispatch(
            &mut db,
            "list_candidate_sessions",
            &json!({ "limit": 10, "cursor": page1["nextCursor"], "filter": { "agent": "codex" } }),
        )
        .expect("page2");
        assert_eq!(page2["items"].as_array().unwrap().len(), 10);
        let search = dispatch(
            &mut db,
            "list_candidate_sessions",
            &json!({ "filter": { "search": "beta-project" } }),
        )
        .expect("search");
        assert_eq!(search["totalCount"], json!(1));
        assert_eq!(search["items"][0]["agent"], json!("cursor"));
        assert_eq!(search["items"][0]["dateUnknown"], json!(true));
        assert!(search["items"][0]["knownTotalInput"].is_null());
        let anti = dispatch(
            &mut db,
            "list_candidate_sessions",
            &json!({ "filter": { "agent": "antigravity" } }),
        )
        .expect("anti");
        assert_eq!(anti["totalCount"], json!(1));
        let encoded = search.to_string();
        assert!(!encoded.contains("synthetic.jsonl"));
        assert!(!encoded.contains("relative_path"));
    }

    #[test]
    fn unknown_completion_excluded_from_rate_denominator() {
        let mut db = open_memory();
        seed_comparable_codex(&db);
        enable(&mut db);
        let saved = dispatch(
            &mut db,
            "save_experiment",
            &json!({
                "name": "完成率",
                "taskLabel": "同类任务",
                "completionCriterion": "人工确认完成",
                "groupA": {
                    "configLabel": "A",
                    "modelLabel": "gpt-test",
                    "samples": [
                        { "sessionId": "a0", "completionStatus": "completed" },
                        { "sessionId": "a1", "completionStatus": "incomplete" },
                        { "sessionId": "a2", "completionStatus": "unknown" },
                        { "sessionId": "a3", "completionStatus": "unknown" },
                        { "sessionId": "a4", "completionStatus": "completed" }
                    ]
                },
                "groupB": {
                    "configLabel": "B",
                    "modelLabel": "gpt-test",
                    "samples": sample_payload(&["b0", "b1", "b2", "b3", "b4"], "completed")
                }
            }),
        )
        .expect("save");
        assert_eq!(saved["comparison"]["groupA"]["completedCount"], json!(2));
        assert_eq!(saved["comparison"]["groupA"]["unknownCompletionCount"], json!(2));
        let rate = saved["comparison"]["groupA"]["completionRate"].as_f64().unwrap();
        assert!((rate - (2.0 / 3.0)).abs() < 1e-9);
    }

    #[test]
    fn listing_performance_on_synthetic_index() {
        let mut db = open_memory();
        insert_source(&db, "src-codex", "codex", "codex-v1");
        for i in 0..400 {
            insert_session(
                &db,
                &format!("perf-{i:03}"),
                "src-codex",
                Some("perf-model"),
                Some("2026-01-01T00:00:00Z"),
                Some("2026-01-01T00:01:00Z"),
                "source",
                "perf-project",
            );
        }
        enable(&mut db);
        let started = std::time::Instant::now();
        let page = dispatch(
            &mut db,
            "list_candidate_sessions",
            &json!({ "limit": 50, "filter": { "search": "perf-project" } }),
        )
        .expect("perf list");
        let elapsed_ms = started.elapsed().as_millis();
        assert_eq!(page["items"].as_array().unwrap().len(), 50);
        assert_eq!(page["totalCount"], json!(400));
        assert!(
            elapsed_ms < 500,
            "candidate listing exceeded 500ms budget: {elapsed_ms}"
        );
    }

    fn load_readonly_metrics(db: &Connection) -> Result<Vec<SampleMetrics>> {
        let mut stmt = db.prepare("SELECT id FROM sessions ORDER BY id ASC")?;
        let ids = stmt.query_map([], |row| row.get::<_, String>(0))?;
        let mut items = Vec::new();
        for id in ids {
            let session_id = id?;
            items.push(load_sample_metrics(
                db,
                &SampleRecord {
                    session_id,
                    completion_status: "unknown".to_string(),
                },
            )?);
        }
        Ok(items)
    }

    #[test]
    #[ignore]
    fn qa_real_index_in_memory_compare_stats_only() {
        let db_path = std::env::var("AL_QA_DB").expect("AL_QA_DB");
        let conn = Connection::open_with_flags(
            db_path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .expect("open readonly qa db");
        let metrics = load_readonly_metrics(&conn).expect("load metrics");
        let session_count = metrics.len() as i64;
        let present_count = metrics.iter().filter(|item| item.present).count() as i64;
        let undated_count = metrics.iter().filter(|item| item.date_unknown).count() as i64;
        let unknown_input_count = metrics.iter().filter(|item| item.input_tokens.is_none()).count() as i64;
        let mid = metrics.len() / 2;
        let left = &metrics[..mid];
        let right = &metrics[mid..];
        let left_inputs: Vec<f64> = left.iter().filter_map(|item| item.input_tokens.map(|v| v as f64)).collect();
        let right_inputs: Vec<f64> = right
            .iter()
            .filter_map(|item| item.input_tokens.map(|v| v as f64))
            .collect();
        let left_summary = summarize_metric(&left_inputs, left.len() as i64);
        let right_summary = summarize_metric(&right_inputs, right.len() as i64);
        let dummy_experiment = ExperimentRecord {
            id: "qa-memory".to_string(),
            name: "qa".to_string(),
            task_label: "qa".to_string(),
            completion_criterion: "qa".to_string(),
            notes: String::new(),
            created_utc: now_utc(),
            updated_utc: now_utc(),
            group_a: GroupRecord {
                id: "qa-a".to_string(),
                side: "a".to_string(),
                config_label: "qa-a".to_string(),
                model_label: None,
                model_version: None,
                samples: left
                    .iter()
                    .map(|item| SampleRecord {
                        session_id: item.session_id.clone(),
                        completion_status: "unknown".to_string(),
                    })
                    .collect(),
            },
            group_b: GroupRecord {
                id: "qa-b".to_string(),
                side: "b".to_string(),
                config_label: "qa-b".to_string(),
                model_label: None,
                model_version: None,
                samples: right
                    .iter()
                    .map(|item| SampleRecord {
                        session_id: item.session_id.clone(),
                        completion_status: "unknown".to_string(),
                    })
                    .collect(),
            },
        };
        let comparison = compare_groups(&dummy_experiment, left, right);
        println!(
            "qa_session_count={} present={} undated={} unknown_input={} left_n={} right_n={} left_valid={} right_valid={} comparable={} reason_count={} benefit={}",
            session_count,
            present_count,
            undated_count,
            unknown_input_count,
            left.len(),
            right.len(),
            left_summary.valid_count,
            right_summary.valid_count,
            if comparison.comparable { 1 } else { 0 },
            comparison.reasons.len(),
            if comparison.can_claim_benefit { 1 } else { 0 }
        );
        if let Some(median) = left_summary.median {
            println!("qa_left_input_median_x1000={}", (median * 1000.0).round() as i64);
        } else {
            println!("qa_left_input_median_unknown=1");
        }
        if let Some(median) = right_summary.median {
            println!("qa_right_input_median_x1000={}", (median * 1000.0).round() as i64);
        } else {
            println!("qa_right_input_median_unknown=1");
        }
        assert_eq!(comparison.can_claim_benefit, false);
        assert!(session_count >= 0);
    }
}

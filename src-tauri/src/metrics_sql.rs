use super::{format_day_key, row_i64, row_opt_string, row_string, QueryFilter};
use anyhow::{anyhow, Result};
use rusqlite::functions::{Aggregate, Context, FunctionFlags};
use rusqlite::types::Value as SqlValue;
use rusqlite::{params_from_iter, Connection, Row};
use std::collections::{HashMap, HashSet};

const SUM_I128_FN: &str = "agentlens_sum_i128";

const INCOMPARABLE_SQL: &str = "(src.agent = 'cursor' OR src.agent = 'antigravity' OR (uf.semantics != 'includes_cache' AND uf.semantics != 'excludes_cache'))";
const SNAPSHOT_SQL: &str = "(uf.scope != 'request' OR uf.mode = 'cumulative' OR uf.scope = 'snapshot')";
const EMPTY_TIME_SQL: &str = "(uf.time_utc IS NULL OR uf.time_utc = '')";
const MISSING_FIELDS_SQL: &str = "(uf.total_input_value IS NULL OR uf.output_raw IS NULL)";

#[derive(Default)]
struct I128Acc {
    total: i128,
    seen: bool,
}

struct I128SumAgg;

impl Aggregate<I128Acc, Option<String>> for I128SumAgg {
    fn init(&self, _ctx: &mut Context<'_>) -> rusqlite::Result<I128Acc> {
        Ok(I128Acc::default())
    }

    fn step(&self, ctx: &mut Context<'_>, acc: &mut I128Acc) -> rusqlite::Result<()> {
        let value: Option<i64> = ctx.get(0)?;
        if let Some(number) = value {
            acc.total += i128::from(number);
            acc.seen = true;
        }
        Ok(())
    }

    fn finalize(
        &self,
        _ctx: &mut Context<'_>,
        acc: Option<I128Acc>,
    ) -> rusqlite::Result<Option<String>> {
        Ok(acc.and_then(|state| {
            if state.seen {
                Some(state.total.to_string())
            } else {
                None
            }
        }))
    }
}

#[derive(Clone, Default)]
pub(in crate::metrics) struct DailyDayAcc {
    pub input: i128,
    pub output: i128,
    pub record_count: i64,
    pub cache_read: Option<i128>,
}

pub(in crate::metrics) struct DailyAggResult {
    pub days_desc: Vec<(String, DailyDayAcc)>,
    pub excluded_incomparable: i64,
    pub excluded_snapshot_or_cumulative: i64,
    pub excluded_undated: i64,
    pub excluded_missing_fields: i64,
}

pub(in crate::metrics) struct RankAcc {
    pub key: String,
    pub total: i128,
    pub record_count: i64,
}

pub(in crate::metrics) struct DashboardAgg {
    pub days_asc: Vec<(String, DailyDayAcc)>,
    pub agent_ranks: Vec<RankAcc>,
    pub model_ranks: Vec<RankAcc>,
    pub project_ranks: Vec<RankAcc>,
    pub excluded_agents: Vec<String>,
}

pub(in crate::metrics) fn register_metrics_sql_helpers(db: &Connection) -> Result<()> {
    let flags = FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC;
    db.create_aggregate_function(SUM_I128_FN, 1, flags, I128SumAgg)?;
    Ok(())
}

pub(in crate::metrics) fn query_daily_aggregates(
    db: &Connection,
    where_sql: &str,
    params: &[SqlValue],
    needs_session_join: bool,
    timezone: &str,
) -> Result<DailyAggResult> {
    register_metrics_sql_helpers(db)?;
    let session_join = session_join_sql(needs_session_join);
    let sql = format!(
        "SELECT
           uf.time_utc,
           CASE WHEN {INCOMPARABLE_SQL} THEN 1 ELSE 0 END AS is_incomparable,
           CASE WHEN NOT {INCOMPARABLE_SQL} AND {SNAPSHOT_SQL} THEN 1 ELSE 0 END AS is_snapshot,
           CASE WHEN NOT {INCOMPARABLE_SQL} AND NOT {SNAPSHOT_SQL} AND {EMPTY_TIME_SQL} THEN 1 ELSE 0 END AS is_empty_time,
           CASE WHEN NOT {INCOMPARABLE_SQL} AND NOT {SNAPSHOT_SQL} AND NOT {EMPTY_TIME_SQL} AND {MISSING_FIELDS_SQL} THEN 1 ELSE 0 END AS is_missing_fields,
           COUNT(*) AS row_count,
           {SUM_I128_FN}(uf.total_input_value) AS sum_input,
           {SUM_I128_FN}(uf.output_raw) AS sum_output,
           {SUM_I128_FN}(uf.cache_read_raw) AS sum_cache_read
         FROM usage_facts uf
         JOIN sources src ON src.id = uf.source_id
         {session_join}
         WHERE {where_sql} AND uf.counted = 1
         GROUP BY
           uf.time_utc,
           CASE WHEN {INCOMPARABLE_SQL} THEN 1 ELSE 0 END,
           CASE WHEN NOT {INCOMPARABLE_SQL} AND {SNAPSHOT_SQL} THEN 1 ELSE 0 END,
           CASE WHEN NOT {INCOMPARABLE_SQL} AND NOT {SNAPSHOT_SQL} AND {EMPTY_TIME_SQL} THEN 1 ELSE 0 END,
           CASE WHEN NOT {INCOMPARABLE_SQL} AND NOT {SNAPSHOT_SQL} AND NOT {EMPTY_TIME_SQL} AND {MISSING_FIELDS_SQL} THEN 1 ELSE 0 END"
    );
    let mut stmt = db.prepare(&sql)?;
    let rows = stmt.query_map(params_from_iter(params.iter()), |row| {
        Ok((
            row_opt_string(row, 0)?,
            row_i64(row, 1)?.unwrap_or(0),
            row_i64(row, 2)?.unwrap_or(0),
            row_i64(row, 3)?.unwrap_or(0),
            row_i64(row, 4)?.unwrap_or(0),
            row_i64(row, 5)?.unwrap_or(0),
            row_i128(row, 6)?,
            row_i128(row, 7)?,
            row_i128(row, 8)?,
        ))
    })?;

    let mut day_map: HashMap<String, DailyDayAcc> = HashMap::new();
    let mut day_key_cache: HashMap<String, String> = HashMap::new();
    let mut excluded_incomparable: i64 = 0;
    let mut excluded_snapshot_or_cumulative: i64 = 0;
    let mut excluded_undated: i64 = 0;
    let mut excluded_missing_fields: i64 = 0;

    for row in rows {
        let (
            time_utc,
            is_incomparable,
            is_snapshot,
            is_empty_time,
            is_missing_fields,
            row_count,
            sum_input,
            sum_output,
            sum_cache_read,
        ) = row?;
        if is_incomparable == 1 {
            excluded_incomparable += row_count;
            continue;
        }
        if is_snapshot == 1 {
            excluded_snapshot_or_cumulative += row_count;
            continue;
        }
        if is_empty_time == 1 {
            excluded_undated += row_count;
            continue;
        }
        if is_missing_fields == 1 {
            excluded_missing_fields += row_count;
            continue;
        }
        let Some(day) = local_day_from_time(time_utc.as_deref(), timezone, &mut day_key_cache) else {
            excluded_undated += row_count;
            continue;
        };
        let acc = day_map.entry(day).or_insert_with(DailyDayAcc::default);
        acc.input += sum_input.unwrap_or(0);
        acc.output += sum_output.unwrap_or(0);
        acc.record_count += row_count;
        if let Some(cache_read) = sum_cache_read {
            acc.cache_read = Some(acc.cache_read.unwrap_or(0) + cache_read);
        }
    }

    let mut days_desc: Vec<(String, DailyDayAcc)> = day_map.into_iter().collect();
    days_desc.sort_by(|left, right| right.0.cmp(&left.0));
    Ok(DailyAggResult {
        days_desc,
        excluded_incomparable,
        excluded_snapshot_or_cumulative,
        excluded_undated,
        excluded_missing_fields,
    })
}

pub(in crate::metrics) fn query_dashboard_aggregates(
    db: &Connection,
    filter: &QueryFilter,
    days_where_sql: &str,
    days_params: &[SqlValue],
    rank_where_sql: &str,
    rank_params: &[SqlValue],
    timezone: &str,
    include_days: bool,
) -> Result<DashboardAgg> {
    register_metrics_sql_helpers(db)?;
    let (scan_where_sql, scan_params) = if include_days {
        (days_where_sql, days_params)
    } else {
        (rank_where_sql, rank_params)
    };
    let grouped = query_included_usage_groups(db, scan_where_sql, scan_params)?;
    let mut day_map: HashMap<String, DailyDayAcc> = HashMap::new();
    let mut group_map: HashMap<(String, String, String), GroupTotalRow> = HashMap::new();
    let mut day_key_cache: HashMap<String, String> = HashMap::new();
    for row in grouped {
        let Some(day) = local_day_from_time(row.time_utc.as_deref(), timezone, &mut day_key_cache)
        else {
            continue;
        };
        if include_days {
            let day_acc = day_map.entry(day).or_insert_with(DailyDayAcc::default);
            day_acc.input += row.input;
            day_acc.output += row.output;
            day_acc.record_count += row.record_count;
            if let Some(cache_read) = row.cache_read {
                day_acc.cache_read = Some(day_acc.cache_read.unwrap_or(0) + cache_read);
            }
        }
        if !time_matches_rank_filter(row.time_utc.as_deref(), filter) {
            continue;
        }
        let group_key = (
            row.agent.clone(),
            row.model.clone().unwrap_or_default(),
            row.project_key.clone().unwrap_or_default(),
        );
        let group_acc = group_map.entry(group_key).or_insert(GroupTotalRow {
            agent: row.agent,
            model: row.model,
            project_key: row.project_key,
            input: 0,
            output: 0,
            record_count: 0,
        });
        group_acc.input += row.input;
        group_acc.output += row.output;
        group_acc.record_count += row.record_count;
    }
    let mut days_asc: Vec<(String, DailyDayAcc)> = day_map.into_iter().collect();
    days_asc.sort_by(|left, right| left.0.cmp(&right.0));
    let grouped_rows: Vec<GroupTotalRow> = group_map.into_values().collect();
    let agent_ranks = rollup_ranks(&grouped_rows, RankDimension::Agent);
    let excluded_agents = query_excluded_agents_without_comparable_usage(db, filter, &agent_ranks)?;
    Ok(DashboardAgg {
        days_asc,
        model_ranks: rollup_ranks(&grouped_rows, RankDimension::Model),
        project_ranks: rollup_ranks(&grouped_rows, RankDimension::Project),
        agent_ranks,
        excluded_agents,
    })
}

struct IncludedUsageGroup {
    time_utc: Option<String>,
    agent: String,
    model: Option<String>,
    project_key: Option<String>,
    input: i128,
    output: i128,
    record_count: i64,
    cache_read: Option<i128>,
}

struct GroupTotalRow {
    agent: String,
    model: Option<String>,
    project_key: Option<String>,
    input: i128,
    output: i128,
    record_count: i64,
}

enum RankDimension {
    Agent,
    Model,
    Project,
}

fn query_included_usage_groups(
    db: &Connection,
    where_sql: &str,
    params: &[SqlValue],
) -> Result<Vec<IncludedUsageGroup>> {
    let sql = format!(
        "SELECT
           uf.time_utc,
           src.agent,
           COALESCE(uf.model, s.model) AS model,
           s.project_key,
           {SUM_I128_FN}(uf.total_input_value) AS sum_input,
           {SUM_I128_FN}(uf.output_raw) AS sum_output,
           COUNT(*) AS record_count,
           {SUM_I128_FN}(uf.cache_read_raw) AS sum_cache_read
         FROM usage_facts uf
         JOIN sources src ON src.id = uf.source_id
         JOIN sessions s ON s.id = uf.session_id
         WHERE {where_sql}
           AND uf.counted = 1
           AND {included_daily_sql}
         GROUP BY uf.time_utc, src.agent, COALESCE(uf.model, s.model), s.project_key",
        included_daily_sql = included_daily_predicate_sql()
    );
    let mut stmt = db.prepare(&sql)?;
    let rows = stmt.query_map(params_from_iter(params.iter()), |row| {
        Ok(IncludedUsageGroup {
            time_utc: row_opt_string(row, 0)?,
            agent: row_string(row, 1)?,
            model: empty_to_none(row_opt_string(row, 2)?),
            project_key: empty_to_none(row_opt_string(row, 3)?),
            input: row_i128(row, 4)?.unwrap_or(0),
            output: row_i128(row, 5)?.unwrap_or(0),
            record_count: row_i64(row, 6)?.unwrap_or(0),
            cache_read: row_i128(row, 7)?,
        })
    })?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

fn query_excluded_agents_without_comparable_usage(
    db: &Connection,
    filter: &QueryFilter,
    agent_ranks: &[RankAcc],
) -> Result<Vec<String>> {
    let ranked: HashSet<&str> = agent_ranks.iter().map(|rank| rank.key.as_str()).collect();
    let connected_agents = query_connected_filtered_agents(db, filter)?;
    let mut excluded_agents = Vec::new();
    for agent in connected_agents {
        if agent.is_empty() || ranked.contains(agent.as_str()) {
            continue;
        }
        if !excluded_agents.iter().any(|existing| existing == &agent) {
            excluded_agents.push(agent);
        }
    }
    excluded_agents.sort();
    Ok(excluded_agents)
}

fn query_connected_filtered_agents(db: &Connection, filter: &QueryFilter) -> Result<Vec<String>> {
    let mut clauses = vec!["1 = 1".to_string()];
    let mut params: Vec<SqlValue> = Vec::new();
    if let Some(agent) = filter.agent.as_deref() {
        if agent != "all" {
            clauses.push("agent = ?".to_string());
            params.push(SqlValue::Text(agent.to_string()));
        }
    }
    if let Some(source_id) = filter.source_id.as_deref() {
        if source_id != "all" {
            clauses.push("id = ?".to_string());
            params.push(SqlValue::Text(source_id.to_string()));
        }
    }
    let sql = format!(
        "SELECT DISTINCT agent FROM sources WHERE {} ORDER BY agent ASC",
        clauses.join(" AND ")
    );
    let mut stmt = db.prepare(&sql)?;
    let rows = stmt.query_map(params_from_iter(params.iter()), |row| row_string(row, 0))?;
    let mut agents = Vec::new();
    for row in rows {
        agents.push(row?);
    }
    Ok(agents)
}

fn time_matches_rank_filter(time_utc: Option<&str>, filter: &QueryFilter) -> bool {
    if filter.undated_only {
        return time_utc.is_none();
    }
    if let Some(start) = filter.start_utc.as_deref() {
        match time_utc {
            Some(value) if value >= start => {}
            Some(_) => return false,
            None => {
                if !filter.include_undated {
                    return false;
                }
            }
        }
    }
    if let Some(end) = filter.end_utc.as_deref() {
        match time_utc {
            Some(value) if value < end => {}
            Some(_) => return false,
            None => {
                if !filter.include_undated {
                    return false;
                }
            }
        }
    }
    true
}

fn local_day_from_time(
    time_utc: Option<&str>,
    timezone: &str,
    cache: &mut HashMap<String, String>,
) -> Option<String> {
    let value = time_utc.filter(|text| !text.is_empty())?;
    if let Some(cached) = cache.get(value) {
        if cached == "undated" {
            return None;
        }
        return Some(cached.clone());
    }
    let day = format_day_key(value, timezone);
    cache.insert(value.to_string(), day.clone());
    if day == "undated" {
        None
    } else {
        Some(day)
    }
}

fn rollup_ranks(rows: &[GroupTotalRow], dimension: RankDimension) -> Vec<RankAcc> {
    let mut map: HashMap<String, RankAcc> = HashMap::new();
    for row in rows {
        let key = match dimension {
            RankDimension::Agent => row.agent.clone(),
            RankDimension::Model => row.model.clone().unwrap_or_default(),
            RankDimension::Project => row.project_key.clone().unwrap_or_default(),
        };
        let acc = map.entry(key.clone()).or_insert(RankAcc {
            key,
            total: 0,
            record_count: 0,
        });
        acc.total += row.input + row.output;
        acc.record_count += row.record_count;
    }
    let mut ranks: Vec<RankAcc> = map.into_values().collect();
    ranks.sort_by(|left, right| right.total.cmp(&left.total).then(left.key.cmp(&right.key)));
    ranks
}

fn included_daily_predicate_sql() -> String {
    format!(
        "NOT {INCOMPARABLE_SQL}
         AND NOT {SNAPSHOT_SQL}
         AND NOT {EMPTY_TIME_SQL}
         AND NOT {MISSING_FIELDS_SQL}"
    )
}

fn session_join_sql(needs_session_join: bool) -> &'static str {
    if needs_session_join {
        "JOIN sessions s ON s.id = uf.session_id"
    } else {
        ""
    }
}

fn empty_to_none(value: Option<String>) -> Option<String> {
    value.and_then(|text| {
        if text.is_empty() {
            None
        } else {
            Some(text)
        }
    })
}

fn row_i128(row: &Row, idx: usize) -> rusqlite::Result<Option<i128>> {
    match row.get_ref(idx)? {
        rusqlite::types::ValueRef::Null => Ok(None),
        rusqlite::types::ValueRef::Integer(value) => Ok(Some(i128::from(value))),
        rusqlite::types::ValueRef::Real(value) => Ok(Some(value as i128)),
        rusqlite::types::ValueRef::Text(value) => {
            let text = String::from_utf8_lossy(value);
            text.parse::<i128>()
                .map(Some)
                .map_err(|err| rusqlite::Error::ToSqlConversionFailure(Box::new(err)))
        }
        rusqlite::types::ValueRef::Blob(_) => Ok(None),
    }
}

pub(in crate::metrics) fn i128_to_i64(value: i128) -> Result<i64> {
    i64::try_from(value).map_err(|_| anyhow!("daily token total overflow"))
}

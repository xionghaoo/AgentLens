use super::metrics_sql::{
    i128_to_i64, query_dashboard_aggregates, DailyDayAcc, RankAcc,
};
use super::{
    agent_display_name, build_usage_fact_where, local_today_key, QueryFilter,
};
use anyhow::Result;
use rusqlite::Connection;
use serde_json::{json, Value};

const UNKNOWN_GROUP_LABEL: &str = "未标注";

pub(super) fn query_dashboard(
    db: &Connection,
    filter: &QueryFilter,
    timezone: &str,
) -> Result<Value> {
    let today = local_today_key(timezone);
    if filter.undated_only {
        let rank_where = build_usage_fact_where(filter, false);
        let aggregates = query_dashboard_aggregates(
            db,
            filter,
            "1 = 0",
            &[],
            &rank_where.sql,
            &rank_where.params,
            timezone,
            false,
        )?;
        return dashboard_json(
            &today,
            &[],
            &aggregates.agent_ranks,
            &aggregates.model_ranks,
            &aggregates.project_ranks,
            &aggregates.excluded_agents,
        );
    }

    let days_where = build_usage_fact_where(filter, true);
    let rank_where = build_usage_fact_where(filter, false);
    let aggregates = query_dashboard_aggregates(
        db,
        filter,
        &days_where.sql,
        &days_where.params,
        &rank_where.sql,
        &rank_where.params,
        timezone,
        true,
    )?;
    dashboard_json(
        &today,
        &aggregates.days_asc,
        &aggregates.agent_ranks,
        &aggregates.model_ranks,
        &aggregates.project_ranks,
        &aggregates.excluded_agents,
    )
}

fn dashboard_json(
    today: &str,
    days: &[(String, DailyDayAcc)],
    agent_ranks: &[RankAcc],
    model_ranks: &[RankAcc],
    project_ranks: &[RankAcc],
    excluded_agents: &[String],
) -> Result<Value> {
    let mut days_json = Vec::with_capacity(days.len());
    for (date, acc) in days {
        days_json.push(json!({
            "date": date,
            "input": i128_to_i64(acc.input)?,
            "output": i128_to_i64(acc.output)?,
            "total": i128_to_i64(acc.input + acc.output)?,
            "recordCount": acc.record_count,
            "cacheRead": match acc.cache_read {
                Some(value) => json!(i128_to_i64(value)?),
                None => Value::Null,
            }
        }));
    }
    Ok(json!({
        "today": today,
        "days": days_json,
        "rankings": {
            "agent": ranks_json(agent_ranks, RankKind::Agent)?,
            "model": ranks_json(model_ranks, RankKind::Plain)?,
            "project": ranks_json(project_ranks, RankKind::Plain)?
        },
        "excludedAgents": excluded_agents
    }))
}

enum RankKind {
    Agent,
    Plain,
}

fn ranks_json(ranks: &[RankAcc], kind: RankKind) -> Result<Vec<Value>> {
    let mut out = Vec::with_capacity(ranks.len());
    for rank in ranks {
        out.push(json!({
            "key": rank.key,
            "label": rank_label(&rank.key, &kind),
            "total": i128_to_i64(rank.total)?,
            "recordCount": rank.record_count
        }));
    }
    Ok(out)
}

fn rank_label(key: &str, kind: &RankKind) -> String {
    if key.is_empty() {
        return UNKNOWN_GROUP_LABEL.to_string();
    }
    match kind {
        RankKind::Agent => agent_display_name(key).to_string(),
        RankKind::Plain => key.to_string(),
    }
}

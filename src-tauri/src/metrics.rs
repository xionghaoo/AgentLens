use anyhow::{anyhow, Result};
use chrono::{Datelike, Duration, LocalResult, NaiveDate, SecondsFormat, TimeZone, Utc};
use rusqlite::types::{Value as SqlValue, ValueRef};
use rusqlite::{params_from_iter, Connection, OptionalExtension, Row};
use serde_json::{json, Map, Value};
use std::collections::HashMap;

#[path = "metrics_sql.rs"]
mod metrics_sql;
#[path = "metrics_dashboard.rs"]
mod metrics_dashboard;
#[path = "metrics_cache.rs"]
mod metrics_cache;

const TIME_SLOT_UTC_SQL: &str = "CASE
  WHEN uf.time_utc IS NULL THEN NULL
  WHEN uf.time_utc >= '1972-01-01T00:00:00Z'
   AND substr(uf.time_utc, 1, 19) GLOB '[0-9][0-9][0-9][0-9]-[0-9][0-9]-[0-9][0-9]T[0-2][0-9]:[0-5][0-9]:[0-5][0-9]'
   AND (
     substr(uf.time_utc, 20) = 'Z'
     OR (
       length(uf.time_utc) >= 22
       AND substr(uf.time_utc, 20, 1) = '.'
       AND substr(uf.time_utc, -1) = 'Z'
       AND trim(substr(uf.time_utc, 21, length(uf.time_utc) - 21), '0123456789') = ''
     )
   ) THEN
    substr(uf.time_utc, 1, 14) ||
    CASE
      WHEN substr(uf.time_utc, 15, 2) < '15' THEN '00:00Z'
      WHEN substr(uf.time_utc, 15, 2) < '30' THEN '15:00Z'
      WHEN substr(uf.time_utc, 15, 2) < '45' THEN '30:00Z'
      ELSE '45:00Z'
    END
  ELSE uf.time_utc
END";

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

const WINDOWS_TZ_TO_IANA: &[(&str, &str)] = &[
    ("Dateline Standard Time", "Etc/GMT+12"),
    ("UTC-11", "Etc/GMT+11"),
    ("Aleutian Standard Time", "America/Adak"),
    ("Hawaiian Standard Time", "Pacific/Honolulu"),
    ("Marquesas Standard Time", "Pacific/Marquesas"),
    ("Alaskan Standard Time", "America/Anchorage"),
    ("UTC-09", "Etc/GMT+9"),
    ("Pacific Standard Time (Mexico)", "America/Tijuana"),
    ("UTC-08", "Etc/GMT+8"),
    ("Pacific Standard Time", "America/Los_Angeles"),
    ("US Mountain Standard Time", "America/Phoenix"),
    ("Mountain Standard Time (Mexico)", "America/Chihuahua"),
    ("Mountain Standard Time", "America/Denver"),
    ("Yukon Standard Time", "America/Whitehorse"),
    ("Central America Standard Time", "America/Guatemala"),
    ("Central Standard Time", "America/Chicago"),
    ("Easter Island Standard Time", "Pacific/Easter"),
    ("Central Standard Time (Mexico)", "America/Mexico_City"),
    ("Canada Central Standard Time", "America/Regina"),
    ("SA Pacific Standard Time", "America/Bogota"),
    ("Eastern Standard Time (Mexico)", "America/Cancun"),
    ("Eastern Standard Time", "America/New_York"),
    ("Haiti Standard Time", "America/Port-au-Prince"),
    ("Cuba Standard Time", "America/Havana"),
    ("US Eastern Standard Time", "America/Indianapolis"),
    ("Turks And Caicos Standard Time", "America/Grand_Turk"),
    ("Paraguay Standard Time", "America/Asuncion"),
    ("Atlantic Standard Time", "America/Halifax"),
    ("Venezuela Standard Time", "America/Caracas"),
    ("Central Brazilian Standard Time", "America/Cuiaba"),
    ("SA Western Standard Time", "America/La_Paz"),
    ("Pacific SA Standard Time", "America/Santiago"),
    ("Newfoundland Standard Time", "America/St_Johns"),
    ("Tocantins Standard Time", "America/Araguaina"),
    ("E. South America Standard Time", "America/Sao_Paulo"),
    ("SA Eastern Standard Time", "America/Cayenne"),
    ("Argentina Standard Time", "America/Buenos_Aires"),
    ("Greenland Standard Time", "America/Godthab"),
    ("Montevideo Standard Time", "America/Montevideo"),
    ("Magallanes Standard Time", "America/Punta_Arenas"),
    ("Saint Pierre Standard Time", "America/Miquelon"),
    ("Bahia Standard Time", "America/Bahia"),
    ("UTC-02", "Etc/GMT+2"),
    ("Azores Standard Time", "Atlantic/Azores"),
    ("Cape Verde Standard Time", "Atlantic/Cape_Verde"),
    ("UTC", "UTC"),
    ("GMT Standard Time", "Europe/London"),
    ("Greenwich Standard Time", "Atlantic/Reykjavik"),
    ("Sao Tome Standard Time", "Africa/Sao_Tome"),
    ("Morocco Standard Time", "Africa/Casablanca"),
    ("W. Europe Standard Time", "Europe/Berlin"),
    ("Central Europe Standard Time", "Europe/Budapest"),
    ("Romance Standard Time", "Europe/Paris"),
    ("Central European Standard Time", "Europe/Warsaw"),
    ("W. Central Africa Standard Time", "Africa/Lagos"),
    ("Jordan Standard Time", "Asia/Amman"),
    ("GTB Standard Time", "Europe/Bucharest"),
    ("Middle East Standard Time", "Asia/Beirut"),
    ("Egypt Standard Time", "Africa/Cairo"),
    ("E. Europe Standard Time", "Europe/Chisinau"),
    ("Syria Standard Time", "Asia/Damascus"),
    ("West Bank Standard Time", "Asia/Hebron"),
    ("South Africa Standard Time", "Africa/Johannesburg"),
    ("FLE Standard Time", "Europe/Kiev"),
    ("Israel Standard Time", "Asia/Jerusalem"),
    ("South Sudan Standard Time", "Africa/Juba"),
    ("Kaliningrad Standard Time", "Europe/Kaliningrad"),
    ("Sudan Standard Time", "Africa/Khartoum"),
    ("Libya Standard Time", "Africa/Tripoli"),
    ("Namibia Standard Time", "Africa/Windhoek"),
    ("Arabic Standard Time", "Asia/Baghdad"),
    ("Turkey Standard Time", "Europe/Istanbul"),
    ("Arab Standard Time", "Asia/Riyadh"),
    ("Belarus Standard Time", "Europe/Minsk"),
    ("Russian Standard Time", "Europe/Moscow"),
    ("E. Africa Standard Time", "Africa/Nairobi"),
    ("Iran Standard Time", "Asia/Tehran"),
    ("Arabian Standard Time", "Asia/Dubai"),
    ("Astrakhan Standard Time", "Europe/Astrakhan"),
    ("Azerbaijan Standard Time", "Asia/Baku"),
    ("Russia Time Zone 3", "Europe/Samara"),
    ("Mauritius Standard Time", "Indian/Mauritius"),
    ("Saratov Standard Time", "Europe/Saratov"),
    ("Georgian Standard Time", "Asia/Tbilisi"),
    ("Volgograd Standard Time", "Europe/Volgograd"),
    ("Caucasus Standard Time", "Asia/Yerevan"),
    ("Afghanistan Standard Time", "Asia/Kabul"),
    ("West Asia Standard Time", "Asia/Tashkent"),
    ("Ekaterinburg Standard Time", "Asia/Yekaterinburg"),
    ("Pakistan Standard Time", "Asia/Karachi"),
    ("Qyzylorda Standard Time", "Asia/Qyzylorda"),
    ("India Standard Time", "Asia/Kolkata"),
    ("Sri Lanka Standard Time", "Asia/Colombo"),
    ("Nepal Standard Time", "Asia/Kathmandu"),
    ("Central Asia Standard Time", "Asia/Almaty"),
    ("Bangladesh Standard Time", "Asia/Dhaka"),
    ("Omsk Standard Time", "Asia/Omsk"),
    ("Myanmar Standard Time", "Asia/Yangon"),
    ("SE Asia Standard Time", "Asia/Bangkok"),
    ("Altai Standard Time", "Asia/Barnaul"),
    ("W. Mongolia Standard Time", "Asia/Hovd"),
    ("North Asia Standard Time", "Asia/Krasnoyarsk"),
    ("N. Central Asia Standard Time", "Asia/Novosibirsk"),
    ("Tomsk Standard Time", "Asia/Tomsk"),
    ("China Standard Time", "Asia/Shanghai"),
    ("North Asia East Standard Time", "Asia/Irkutsk"),
    ("Singapore Standard Time", "Asia/Singapore"),
    ("W. Australia Standard Time", "Australia/Perth"),
    ("Taipei Standard Time", "Asia/Taipei"),
    ("Ulaanbaatar Standard Time", "Asia/Ulaanbaatar"),
    ("Aus Central W. Standard Time", "Australia/Eucla"),
    ("Transbaikal Standard Time", "Asia/Chita"),
    ("Tokyo Standard Time", "Asia/Tokyo"),
    ("North Korea Standard Time", "Asia/Pyongyang"),
    ("Korea Standard Time", "Asia/Seoul"),
    ("Yakutsk Standard Time", "Asia/Yakutsk"),
    ("Cen. Australia Standard Time", "Australia/Adelaide"),
    ("AUS Central Standard Time", "Australia/Darwin"),
    ("E. Australia Standard Time", "Australia/Brisbane"),
    ("AUS Eastern Standard Time", "Australia/Sydney"),
    ("West Pacific Standard Time", "Pacific/Port_Moresby"),
    ("Tasmania Standard Time", "Australia/Hobart"),
    ("Vladivostok Standard Time", "Asia/Vladivostok"),
    ("Lord Howe Standard Time", "Australia/Lord_Howe"),
    ("Bougainville Standard Time", "Pacific/Bougainville"),
    ("Russia Time Zone 10", "Asia/Srednekolymsk"),
    ("Magadan Standard Time", "Asia/Magadan"),
    ("Norfolk Standard Time", "Pacific/Norfolk"),
    ("Sakhalin Standard Time", "Asia/Sakhalin"),
    ("Central Pacific Standard Time", "Pacific/Guadalcanal"),
    ("Russia Time Zone 11", "Asia/Kamchatka"),
    ("New Zealand Standard Time", "Pacific/Auckland"),
    ("UTC+12", "Etc/GMT-12"),
    ("Fiji Standard Time", "Pacific/Fiji"),
    ("Chatham Islands Standard Time", "Pacific/Chatham"),
    ("UTC+13", "Etc/GMT-13"),
    ("Tonga Standard Time", "Pacific/Tongatapu"),
    ("Samoa Standard Time", "Pacific/Apia"),
    ("Line Islands Standard Time", "Pacific/Kiritimati"),
];

#[derive(Clone, Default)]
struct QueryFilter {
    agent: Option<String>,
    source_id: Option<String>,
    project_key: Option<String>,
    model: Option<String>,
    status: Option<String>,
    start_utc: Option<String>,
    end_utc: Option<String>,
    timezone: Option<String>,
    include_undated: bool,
    undated_only: bool,
    search: Option<String>,
}

struct SourceRow {
    id: String,
    agent: String,
    root_alias: String,
    state: String,
    last_success_utc: Option<String>,
}

struct UsageBucketRow {
    time_slot_utc: Option<String>,
    semantics: String,
    row_count: i64,
    req_count: i64,
    verified_req_count: i64,
    sum_total_input: Option<i64>,
    sum_uncached: Option<i64>,
    sum_cache_read: Option<i64>,
    sum_cache_write: Option<i64>,
    sum_output: Option<i64>,
    sum_reasoning: Option<i64>,
    cache_num: i64,
    cache_den: i64,
    cache_samples: i64,
}

struct TrendPoint {
    bucket: String,
    agent: String,
    source_id: String,
    confirmed_requests: Option<i64>,
    events_count: i64,
    total_input: Option<i64>,
    cache_read: Option<i64>,
    output: Option<i64>,
    semantics: String,
}

struct UsageAggRow {
    time_slot_utc: Option<String>,
    dim_value: Option<String>,
    agent: String,
    semantics: String,
    confirmed_requests: i64,
    verified_records: i64,
    sum_input: Option<i64>,
    sum_cache_read: Option<i64>,
    sum_cache_write: Option<i64>,
    sum_output: Option<i64>,
    sum_reasoning: Option<i64>,
    sum_total_input: Option<i64>,
    sum_uncached: Option<i64>,
    cache_num: i64,
    cache_den: i64,
    latest_context_encoded: Option<String>,
    latest_capacity_encoded: Option<String>,
}

struct GroupAcc {
    group_key: String,
    agent: String,
    project_key: Option<String>,
    model: Option<String>,
    semantics: String,
    confirmed_requests: i64,
    verified_records: i64,
    input: Option<i64>,
    cache_read: Option<i64>,
    cache_write: Option<i64>,
    uncached: Option<i64>,
    output: Option<i64>,
    reasoning: Option<i64>,
    total_input: Option<i64>,
    cache_num: i64,
    cache_den: i64,
    latest_context_encoded: Option<String>,
    latest_capacity_encoded: Option<String>,
}

struct SeriesAcc {
    bucket: String,
    agent: String,
    semantics: String,
    total_input: Option<i64>,
    cache_read: Option<i64>,
    cache_write: Option<i64>,
    uncached: Option<i64>,
    output: Option<i64>,
    reasoning: Option<i64>,
    raw_input: Option<i64>,
}

pub fn handle(db: &mut Connection, cmd: &str, p: &Value) -> Result<Value> {
    let normalized = cmd.strip_prefix("agentlens:").unwrap_or(cmd);
    match normalized {
        "query_overview" => metrics_cache::run_cached(db, "query_overview", p, query_overview),
        "query_usage" => metrics_cache::run_cached(db, "query_usage", p, query_usage),
        other => Err(anyhow!("unsupported metrics command: {other}")),
    }
}

fn query_overview(db: &Connection, p: &Value) -> Result<Value> {
    let filter = parse_overview_filter(p);
    let timezone = resolve_timezone(filter.timezone.as_deref());
    metrics_sql::register_metrics_sql_helpers(db)?;
    let sources = load_sources(db)?;
    let filtered_sources: Vec<SourceRow> = sources
        .into_iter()
        .filter(|s| source_matches_filter(s, &filter))
        .collect();
    let source_ids: Vec<String> = filtered_sources.iter().map(|s| s.id.clone()).collect();
    let session_counts = query_overview_session_counts(db, &filter, &source_ids)?;
    let turn_counts = query_overview_turn_counts(db, &filter, &source_ids)?;
    let usage_buckets_by_source = query_overview_usage_buckets(db, &filter, &source_ids)?;
    let tool_failures_by_source = query_overview_tool_failures(db, &filter, &source_ids)?;
    let fallback_source_ids: Vec<String> = filtered_sources
        .iter()
        .filter(|src| {
            usage_buckets_by_source
                .get(&src.id)
                .map(|rows| rows.is_empty())
                .unwrap_or(true)
                && session_counts.get(&src.id).copied().unwrap_or(0) > 0
        })
        .map(|src| src.id.clone())
        .collect();
    let event_days_by_source = query_overview_event_days(db, &filter, &fallback_source_ids)?;

    let mut by_source: Vec<Value> = Vec::new();
    let mut coverage_notices: Vec<String> = Vec::new();
    let mut included_input_agents: Vec<String> = Vec::new();
    let mut excluded_input_agents: Vec<Value> = Vec::new();
    let mut included_output_agents: Vec<String> = Vec::new();
    let mut included_cache_agents: Vec<String> = Vec::new();

    let mut total_sessions: i64 = 0;
    let mut verifiable_input_total: i64 = 0;
    let mut has_verifiable_input = false;
    let mut verifiable_output_total: i64 = 0;
    let mut has_verifiable_output = false;
    let mut global_cache_num: i64 = 0;
    let mut global_cache_den: i64 = 0;
    let mut global_cache_samples: i64 = 0;
    let mut global_tool_failures: i64 = 0;
    let mut confirmed_req_sum: i64 = 0;
    let mut has_confirmed_req = false;
    let mut has_unknown_req_source = false;

    let mut trend_map: HashMap<String, TrendPoint> = HashMap::new();
    let mut day_key_cache: HashMap<String, String> = HashMap::new();

    for src in &filtered_sources {
        let session_count = session_counts.get(&src.id).copied().unwrap_or(0);
        total_sessions += session_count;
        let turns_count = turn_counts.get(&src.id).copied().unwrap_or(0);
        let empty_buckets: Vec<UsageBucketRow> = Vec::new();
        let usage_buckets = usage_buckets_by_source
            .get(&src.id)
            .unwrap_or(&empty_buckets);
        let tool_failures = tool_failures_by_source.get(&src.id).copied().unwrap_or(0);
        global_tool_failures += tool_failures;

        let mut semantics_set: Vec<String> = Vec::new();
        let mut req_count: i64 = 0;
        let mut verified_usage_reqs: i64 = 0;
        let mut sum_total_input: Option<i64> = None;
        let mut sum_cache_read: Option<i64> = None;
        let mut sum_cache_write: Option<i64> = None;
        let mut sum_uncached: Option<i64> = None;
        let mut sum_output: Option<i64> = None;
        let mut sum_reasoning: Option<i64> = None;
        let mut src_cache_num: i64 = 0;
        let mut src_cache_den: i64 = 0;
        let mut src_cache_samples: i64 = 0;

        for r in usage_buckets.iter() {
            if !semantics_set.iter().any(|s| s == &r.semantics) {
                semantics_set.push(r.semantics.clone());
            }
            req_count += r.req_count;
            verified_usage_reqs += r.verified_req_count;

            if r.semantics == "includes_cache" || r.semantics == "excludes_cache" {
                if let Some(v) = r.sum_total_input {
                    sum_total_input = Some(sum_total_input.unwrap_or(0) + v);
                }
                if r.sum_uncached.is_some() && r.semantics == "includes_cache" {
                    sum_uncached = Some(sum_uncached.unwrap_or(0) + r.sum_uncached.unwrap_or(0));
                }
                if let Some(v) = r.sum_cache_read {
                    sum_cache_read = Some(sum_cache_read.unwrap_or(0) + v);
                }
                if let Some(v) = r.sum_cache_write {
                    sum_cache_write = Some(sum_cache_write.unwrap_or(0) + v);
                }
                src_cache_num += r.cache_num;
                src_cache_den += r.cache_den;
                src_cache_samples += r.cache_samples;
            } else if r.semantics == "separate_fields" {
                if let Some(v) = r.sum_cache_read {
                    sum_cache_read = Some(sum_cache_read.unwrap_or(0) + v);
                }
                if let Some(v) = r.sum_cache_write {
                    sum_cache_write = Some(sum_cache_write.unwrap_or(0) + v);
                }
            }

            if r.sum_output.is_some()
                && (r.semantics == "includes_cache"
                    || r.semantics == "excludes_cache"
                    || r.semantics == "separate_fields")
            {
                sum_output = Some(sum_output.unwrap_or(0) + r.sum_output.unwrap_or(0));
            }
            if let Some(v) = r.sum_reasoning {
                sum_reasoning = Some(sum_reasoning.unwrap_or(0) + v);
            }

            let day_bucket = resolve_day_bucket(r.time_slot_utc.as_deref(), &timezone, &mut day_key_cache);
            let t_key = format!("{day_bucket}|{}", src.id);
            let tp = trend_map.entry(t_key).or_insert_with(|| TrendPoint {
                bucket: day_bucket.clone(),
                agent: src.agent.clone(),
                source_id: src.id.clone(),
                confirmed_requests: if r.req_count > 0 { Some(0) } else { None },
                events_count: 0,
                total_input: None,
                cache_read: None,
                output: None,
                semantics: r.semantics.clone(),
            });
            tp.events_count += r.row_count;
            if r.req_count > 0 {
                tp.confirmed_requests = Some(tp.confirmed_requests.unwrap_or(0) + r.req_count);
            }
            if r.sum_total_input.is_some()
                && (r.semantics == "includes_cache" || r.semantics == "excludes_cache")
            {
                tp.total_input = Some(tp.total_input.unwrap_or(0) + r.sum_total_input.unwrap_or(0));
            }
            if r.sum_cache_read.is_some() && r.semantics != "unknown" {
                tp.cache_read = Some(tp.cache_read.unwrap_or(0) + r.sum_cache_read.unwrap_or(0));
            }
            if r.sum_output.is_some() && r.semantics != "unknown" {
                tp.output = Some(tp.output.unwrap_or(0) + r.sum_output.unwrap_or(0));
            }
        }

        if usage_buckets.is_empty() && session_count > 0 {
            if let Some(ev_days) = event_days_by_source.get(&src.id) {
                for (time_utc, cnt) in ev_days {
                    let day_bucket = resolve_day_bucket(time_utc.as_deref(), &timezone, &mut day_key_cache);
                    let t_key = format!("{day_bucket}|{}", src.id);
                    trend_map.entry(t_key).or_insert_with(|| TrendPoint {
                        bucket: day_bucket,
                        agent: src.agent.clone(),
                        source_id: src.id.clone(),
                        confirmed_requests: None,
                        events_count: *cnt,
                        total_input: None,
                        cache_read: None,
                        output: None,
                        semantics: "unknown".to_string(),
                    });
                }
            }
        }

        let source_semantics = if semantics_set.is_empty() {
            "unknown".to_string()
        } else if semantics_set.len() == 1 {
            semantics_set[0].clone()
        } else {
            "mixed".to_string()
        };

        let confirmed_requests: Option<i64> = if req_count > 0 {
            Some(req_count)
        } else if session_count == 0 {
            Some(0)
        } else {
            None
        };

        if confirmed_requests.is_some() && req_count > 0 {
            confirmed_req_sum += confirmed_requests.unwrap_or(0);
            has_confirmed_req = true;
        } else if session_count > 0 {
            has_unknown_req_source = true;
        }

        if let Some(v) = sum_total_input {
            verifiable_input_total += v;
            has_verifiable_input = true;
            push_unique(&mut included_input_agents, &src.agent);
        } else if session_count > 0 {
            let reason = if src.agent == "antigravity" {
                "缓存口径未证实（仅保留源端原始字段，不纳入总输入加总）"
            } else if src.agent == "cursor" {
                if source_semantics == "separate_fields" {
                    "Cursor CLI 四字段独立展示（不盲加为总输入）"
                } else {
                    "未检测到可验证用量记录"
                }
            } else {
                "当前筛选范围缺少可验证输入用量"
            };
            excluded_input_agents.push(json!({ "agent": src.agent, "reason": reason }));
            coverage_notices.push(format!(
                "{} ({})：{reason}",
                agent_display_name(&src.agent),
                src.root_alias
            ));
        } else if src.state == "active" {
            coverage_notices.push(format!(
                "{} ({})：授权目录暂无匹配会话记录",
                agent_display_name(&src.agent),
                src.root_alias
            ));
        }

        if let Some(v) = sum_output {
            verifiable_output_total += v;
            has_verifiable_output = true;
            push_unique(&mut included_output_agents, &src.agent);
        }

        if src_cache_den > 0 {
            global_cache_num += src_cache_num;
            global_cache_den += src_cache_den;
            global_cache_samples += src_cache_samples;
            push_unique(&mut included_cache_agents, &src.agent);
        }

        let coverage_ratio = match confirmed_requests {
            Some(n) if n > 0 => Some(verified_usage_reqs as f64 / n as f64),
            _ => None,
        };
        let coverage_note = if session_count == 0 {
            "目录为空或当前筛选无记录".to_string()
        } else if confirmed_requests.is_none() {
            format!("已覆盖 {session_count} 个会话 / {turns_count} 轮次（请求次数未知，保留事件分析）")
        } else if src.agent == "antigravity" {
            format!("已覆盖 {session_count} 个会话（原始字段单独展示，不计入命中率分母）")
        } else {
            format!(
                "已核对 {verified_usage_reqs}/{} 次请求",
                confirmed_requests.unwrap_or(0)
            )
        };

        by_source.push(json!({
            "sourceId": src.id,
            "agent": src.agent,
            "rootAlias": src.root_alias,
            "state": src.state,
            "sessionCount": session_count,
            "confirmedRequests": confirmed_requests,
            "turnsCount": turns_count,
            "verifiedUsageRequests": verified_usage_reqs,
            "inputSemantics": source_semantics,
            "totalInput": if let Some(v) = sum_total_input {
                metric_reported_i64(v)
            } else {
                unknown_metric(if src.agent == "antigravity" {
                    "Antigravity 口径未证实，禁套公式"
                } else {
                    "缺少可核对总输入记录"
                })
            },
            "cacheRead": opt_reported(sum_cache_read, "缺少缓存读取记录"),
            "cacheWrite": opt_reported(sum_cache_write, "无缓存写入字段"),
            "uncachedInput": if let Some(v) = sum_uncached {
                metric_derived_i64(v)
            } else {
                unknown_metric("未证实包含关系或缺少缓存字段")
            },
            "output": opt_reported(sum_output, "缺少输出用量记录"),
            "reasoning": opt_reported(sum_reasoning, "缺少推理用量字段"),
            "cacheHitRate": if src_cache_den > 0 {
                metric_derived_f64(src_cache_num as f64 / src_cache_den as f64)
            } else {
                unknown_metric("分母为零或缓存语义未证实")
            },
            "cacheHitSampleCount": src_cache_samples,
            "toolFailures": tool_failures,
            "coverageRatio": coverage_ratio,
            "coverageNote": coverage_note,
            "lastSuccessUtc": src.last_success_utc,
        }));
    }

    let delay_rows = query_delay_rows(db)?;
    let mut delay_sum: i64 = 0;
    let mut delay_count: i64 = 0;
    for (time_utc, observed_utc) in delay_rows {
        if let (Some(observed), Some(event_time)) =
            (parse_utc_millis(&observed_utc), parse_utc_millis(&time_utc))
        {
            let diff = observed - event_time;
            if diff >= 0 && diff < 3_600_000 {
                delay_sum += diff;
                delay_count += 1;
            }
        }
    }

    let input_label = if included_input_agents.is_empty() {
        "可核对输入 · 暂无可用来源".to_string()
    } else if included_input_agents.len() == filtered_sources.len() && excluded_input_agents.is_empty()
    {
        format!(
            "可核对输入 · {}",
            join_agent_names(&included_input_agents)
        )
    } else {
        format!(
            "可核对输入 · 仅 {}",
            join_agent_names(&included_input_agents)
        )
    };

    let output_label = if included_output_agents.is_empty() {
        "已报告输出 · 暂无".to_string()
    } else {
        format!("已报告输出 · {}", join_agent_names(&included_output_agents))
    };

    let mut excluded_cache_names: Vec<String> = Vec::new();
    for s in &filtered_sources {
        if !included_cache_agents.iter().any(|a| a == &s.agent) {
            let name = agent_display_name(&s.agent).to_string();
            if !excluded_cache_names.iter().any(|n| n == &name) {
                excluded_cache_names.push(name);
            }
        }
    }

    let recent_sessions = list_recent_sessions(db, &filter, 8)?;
    let available_projects = query_string_list(
        db,
        "SELECT DISTINCT project_key FROM sessions WHERE project_key IS NOT NULL ORDER BY project_key ASC",
    )?;
    let available_models = query_string_list(
        db,
        "SELECT DISTINCT model FROM sessions WHERE model IS NOT NULL ORDER BY model ASC",
    )?;

    let mut trends: Vec<TrendPoint> = trend_map.into_values().collect();
    trends.sort_by(|a, b| a.bucket.cmp(&b.bucket));
    let trends_json: Vec<Value> = trends
        .into_iter()
        .map(|t| {
            json!({
                "bucket": t.bucket,
                "agent": t.agent,
                "sourceId": t.source_id,
                "confirmedRequests": t.confirmed_requests,
                "eventsCount": t.events_count,
                "totalInput": t.total_input,
                "cacheRead": t.cache_read,
                "output": t.output,
                "semantics": t.semantics,
            })
        })
        .collect();

    let confirmed_requests_metric = if has_confirmed_req {
        let mut m = Map::new();
        m.insert("value".to_string(), json!(confirmed_req_sum));
        m.insert("quality".to_string(), json!("reported"));
        if has_unknown_req_source {
            m.insert(
                "reason".to_string(),
                json!("部分来源请求数未知，未计入此汇总"),
            );
        }
        Value::Object(m)
    } else {
        unknown_metric("当前来源缺少可确认的模型请求计数")
    };

    Ok(json!({
        "generatedAtUtc": Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true),
        "timezone": timezone,
        "filterSummary": {
            "startUtc": filter.start_utc,
            "endUtc": filter.end_utc,
            "scanRangeNote": "扫描范围按文件修改时间控制（默认最近 30 天，可在数据源管理切换全量）",
            "statRangeNote": if filter.start_utc.is_some() || filter.end_utc.is_some() {
                "统计范围按事件时间戳筛选（左闭右开）"
            } else {
                "统计范围覆盖已索引的全部事件时间"
            }
        },
        "activeSourceCount": filtered_sources.iter().filter(|s| s.state == "active").count(),
        "totalSourceCount": filtered_sources.len(),
        "totalSessions": total_sessions,
        "confirmedRequests": confirmed_requests_metric,
        "verifiableInputSummary": {
            "label": input_label,
            "value": if has_verifiable_input { json!(verifiable_input_total) } else { Value::Null },
            "quality": if has_verifiable_input { "reported" } else { "unknown" },
            "includedAgents": included_input_agents,
            "excludedAgents": excluded_input_agents
        },
        "verifiableOutputSummary": {
            "label": output_label,
            "value": if has_verifiable_output { json!(verifiable_output_total) } else { Value::Null },
            "quality": if has_verifiable_output { "reported" } else { "unknown" },
            "includedAgents": included_output_agents
        },
        "cacheHitSummary": {
            "rate": if global_cache_den > 0 { json!(global_cache_num as f64 / global_cache_den as f64) } else { Value::Null },
            "quality": if global_cache_den > 0 { "derived" } else { "unknown" },
            "sampleCount": global_cache_samples,
            "includedAgents": included_cache_agents,
            "excludedNote": if excluded_cache_names.is_empty() {
                "全部已接入来源均具备同口径缓存记录".to_string()
            } else {
                format!("{} 缺失同口径缓存数据，未计入分母", excluded_cache_names.join("、"))
            }
        },
        "toolFailureCount": global_tool_failures,
        "avgIngestDelayMs": if delay_count > 0 { json!((delay_sum as f64 / delay_count as f64).round() as i64) } else { Value::Null },
        "coverageNotices": coverage_notices,
        "bySource": by_source,
        "trends": trends_json,
        "recentSessions": recent_sessions,
        "availableProjects": available_projects,
        "availableModels": available_models,
        "dashboard": metrics_dashboard::query_dashboard(db, &filter, &timezone)?
    }))
}

fn query_usage(db: &Connection, p: &Value) -> Result<Value> {
    let filter = parse_filter_value(p.get("filter").unwrap_or(&Value::Null));
    let timezone = resolve_timezone(filter.timezone.as_deref());
    metrics_sql::register_metrics_sql_helpers(db)?;
    let granularity = nonempty_str(p, &["granularity"]).unwrap_or_else(|| "day".to_string());
    let group_by = nonempty_str(p, &["groupBy", "group_by"]).unwrap_or_else(|| "agent".to_string());
    let usage_where = build_usage_fact_where(&filter, false);
    let where_sql = usage_where.sql;
    let params = usage_where.params;
    let filter_needs_session_join = usage_where.needs_session_join;
    let needs_session_join =
        filter_needs_session_join || group_by == "project" || group_by == "model";
    let dim_expr = if group_by == "project" {
        "s.project_key"
    } else if group_by == "model" {
        "COALESCE(uf.model, s.model)"
    } else {
        "src.agent"
    };

    let agg_sql = format!(
        "SELECT
           {TIME_SLOT_UTC_SQL} AS time_slot_utc,
           {dim_expr} AS dim_value,
           src.agent AS agent,
           uf.semantics AS semantics,
           SUM(CASE WHEN uf.scope = 'request' THEN 1 ELSE 0 END) AS confirmed_requests,
           COUNT(*) AS verified_records,
           SUM(CASE WHEN uf.semantics != 'unknown' THEN uf.input_raw END) AS sum_input,
           SUM(CASE WHEN uf.semantics != 'unknown' THEN uf.cache_read_raw END) AS sum_cache_read,
           SUM(CASE WHEN uf.semantics != 'unknown' THEN uf.cache_write_raw END) AS sum_cache_write,
           SUM(CASE WHEN uf.semantics != 'unknown' THEN uf.output_raw END) AS sum_output,
           SUM(CASE WHEN uf.semantics != 'unknown' THEN uf.reasoning_raw END) AS sum_reasoning,
           SUM(CASE WHEN uf.semantics IN ('includes_cache', 'excludes_cache') THEN uf.total_input_value END) AS sum_total_input,
           SUM(CASE WHEN uf.semantics = 'includes_cache' THEN uf.uncached_derived END) AS sum_uncached,
           SUM(
             CASE
               WHEN uf.semantics IN ('includes_cache', 'excludes_cache')
                AND uf.total_input_value > 0
                AND uf.cache_read_raw IS NOT NULL
                AND uf.cache_read_raw <= uf.total_input_value
               THEN uf.cache_read_raw
               ELSE 0
             END
           ) AS cache_num,
           SUM(
             CASE
               WHEN uf.semantics IN ('includes_cache', 'excludes_cache')
                AND uf.total_input_value > 0
                AND uf.cache_read_raw IS NOT NULL
                AND uf.cache_read_raw <= uf.total_input_value
               THEN uf.total_input_value
               ELSE 0
             END
           ) AS cache_den,
           MAX(
             CASE
               WHEN uf.semantics IN ('includes_cache', 'excludes_cache')
                AND uf.total_input_value IS NOT NULL
               THEN COALESCE(uf.time_utc, '') || char(1) || printf('%020d', uf.rowid) || char(1) || uf.total_input_value
             END
           ) AS latest_context_encoded,
           MAX(
             CASE
               WHEN uf.semantics != 'unknown'
                AND uf.context_window_capacity IS NOT NULL
               THEN COALESCE(uf.time_utc, '') || char(1) || printf('%020d', uf.rowid) || char(1) || uf.context_window_capacity
             END
           ) AS latest_capacity_encoded
         FROM usage_facts uf
         {}
         JOIN sources src ON src.id = uf.source_id
         WHERE {where_sql} AND uf.counted = 1
         GROUP BY time_slot_utc, dim_value, src.agent, uf.semantics",
        if needs_session_join {
            "JOIN sessions s ON s.id = uf.session_id"
        } else {
            ""
        }
    );
    let agg_rows = query_usage_agg(db, &agg_sql, &params)?;

    let mut group_map: HashMap<String, GroupAcc> = HashMap::new();
    let mut group_order: Vec<String> = Vec::new();
    let mut series_map: HashMap<String, SeriesAcc> = HashMap::new();
    let mut bucket_cache: HashMap<String, String> = HashMap::new();
    let mut has_antigravity = false;
    let mut has_cursor_separate_fields = false;
    let mut warnings: Vec<String> = Vec::new();

    for r in &agg_rows {
        if r.agent == "antigravity" {
            has_antigravity = true;
        }
        if r.agent == "cursor" && r.semantics == "separate_fields" {
            has_cursor_separate_fields = true;
        }

        let dim_label = if group_by == "project" {
            r.dim_value.clone().unwrap_or_else(|| "未标注项目".to_string())
        } else if group_by == "model" {
            r.dim_value.clone().unwrap_or_else(|| "未知模型".to_string())
        } else {
            r.agent.clone()
        };
        let g_key = format!("{dim_label}|{}|{}", r.agent, r.semantics);
        if !group_map.contains_key(&g_key) {
            group_order.push(g_key.clone());
            group_map.insert(
                g_key.clone(),
                GroupAcc {
                    group_key: dim_label,
                    agent: r.agent.clone(),
                    project_key: if group_by == "project" {
                        r.dim_value.clone()
                    } else {
                        None
                    },
                    model: if group_by == "model" {
                        r.dim_value.clone()
                    } else {
                        None
                    },
                    semantics: r.semantics.clone(),
                    confirmed_requests: 0,
                    verified_records: 0,
                    input: None,
                    cache_read: None,
                    cache_write: None,
                    uncached: None,
                    output: None,
                    reasoning: None,
                    total_input: None,
                    cache_num: 0,
                    cache_den: 0,
                    latest_context_encoded: None,
                    latest_capacity_encoded: None,
                },
            );
        }
        let acc = group_map.get_mut(&g_key).expect("group acc");
        acc.confirmed_requests += r.confirmed_requests;
        acc.verified_records += r.verified_records;

        if r.semantics != "unknown" {
            add_opt(&mut acc.input, r.sum_input);
            add_opt(&mut acc.cache_read, r.sum_cache_read);
            add_opt(&mut acc.cache_write, r.sum_cache_write);
            add_opt(&mut acc.output, r.sum_output);
            add_opt(&mut acc.reasoning, r.sum_reasoning);

            if r.semantics == "includes_cache" || r.semantics == "excludes_cache" {
                add_opt(&mut acc.total_input, r.sum_total_input);
                if r.sum_uncached.is_some() && r.semantics == "includes_cache" {
                    add_opt(&mut acc.uncached, r.sum_uncached);
                }
                acc.cache_num += r.cache_num;
                acc.cache_den += r.cache_den;
                if let Some(encoded) = &r.latest_context_encoded {
                    if acc
                        .latest_context_encoded
                        .as_ref()
                        .map(|cur| encoded > cur)
                        .unwrap_or(true)
                    {
                        acc.latest_context_encoded = Some(encoded.clone());
                    }
                }
            }
            if let Some(encoded) = &r.latest_capacity_encoded {
                if acc
                    .latest_capacity_encoded
                    .as_ref()
                    .map(|cur| encoded > cur)
                    .unwrap_or(true)
                {
                    acc.latest_capacity_encoded = Some(encoded.clone());
                }
            }
        }

        let bucket = resolve_series_bucket(
            r.time_slot_utc.as_deref(),
            &timezone,
            &granularity,
            &mut bucket_cache,
        );
        let s_key = format!("{bucket}|{}|{}", r.agent, r.semantics);
        let s_acc = series_map.entry(s_key).or_insert_with(|| SeriesAcc {
            bucket,
            agent: r.agent.clone(),
            semantics: r.semantics.clone(),
            total_input: None,
            cache_read: None,
            cache_write: None,
            uncached: None,
            output: None,
            reasoning: None,
            raw_input: None,
        });
        if r.semantics != "unknown" {
            if r.sum_total_input.is_some()
                && (r.semantics == "includes_cache" || r.semantics == "excludes_cache")
            {
                add_opt(&mut s_acc.total_input, r.sum_total_input);
            }
            add_opt(&mut s_acc.raw_input, r.sum_input);
            add_opt(&mut s_acc.cache_read, r.sum_cache_read);
            add_opt(&mut s_acc.cache_write, r.sum_cache_write);
            if r.sum_uncached.is_some() && r.semantics == "includes_cache" {
                add_opt(&mut s_acc.uncached, r.sum_uncached);
            }
            add_opt(&mut s_acc.output, r.sum_output);
            add_opt(&mut s_acc.reasoning, r.sum_reasoning);
        }
    }

    if !has_antigravity
        && filter
            .agent
            .as_deref()
            .map(|a| a == "all" || a == "antigravity")
            .unwrap_or(true)
    {
        let probe_sql = format!(
            "SELECT 1 AS found
             FROM sources src
             JOIN usage_facts uf ON uf.source_id = src.id
             {}
             WHERE src.agent = 'antigravity' AND {where_sql}
             LIMIT 1",
            if filter_needs_session_join {
                "JOIN sessions s ON s.id = uf.session_id"
            } else {
                ""
            }
        );
        if query_exists(db, &probe_sql, &params)? {
            has_antigravity = true;
        }
    }

    if has_antigravity {
        warnings.push(
            "Antigravity 缓存语义未证实：仅保留源端原始字段，禁套 Codex 减法公式，CHECKPOINT 不参与累加"
                .to_string(),
        );
    }

    let mut cursor_cli_separate_records: Vec<Value> = if has_cursor_separate_fields {
        let sql = format!(
            "SELECT uf.event_id, uf.session_id, uf.time_utc, COALESCE(uf.model, s.model) AS model,
                    uf.input_raw, uf.output_raw, uf.cache_read_raw, uf.cache_write_raw, uf.formula_note
             FROM usage_facts uf
             JOIN sessions s ON s.id = uf.session_id
             JOIN sources src ON src.id = uf.source_id
             WHERE {where_sql} AND uf.counted = 1 AND src.agent = 'cursor' AND uf.semantics = 'separate_fields'"
        );
        query_cursor_cli_records(db, &sql, &params)?
    } else {
        Vec::new()
    };

    if !cursor_cli_separate_records.is_empty() {
        warnings.push(
            "Cursor CLI result 的 inputTokens / outputTokens / cacheReadTokens / cacheWriteTokens 单独展示，不盲目相加"
                .to_string(),
        );
    }

    let rows: Vec<Value> = group_order
        .iter()
        .filter_map(|k| group_map.get(k))
        .map(|a| {
            let latest_context_input = decode_latest_numeric(a.latest_context_encoded.as_deref());
            let context_capacity = decode_latest_numeric(a.latest_capacity_encoded.as_deref());
            let mut row = Map::new();
            row.insert("groupKey".to_string(), json!(a.group_key));
            row.insert("agent".to_string(), json!(a.agent));
            row.insert("projectKey".to_string(), json!(a.project_key));
            row.insert("model".to_string(), json!(a.model));
            row.insert("semantics".to_string(), json!(a.semantics));
            row.insert(
                "confirmedRequests".to_string(),
                if a.confirmed_requests > 0 {
                    json!(a.confirmed_requests)
                } else {
                    Value::Null
                },
            );
            row.insert("verifiedUsageRecords".to_string(), json!(a.verified_records));
            row.insert(
                "input".to_string(),
                opt_reported(a.input, "语义未证实或无输入数据"),
            );
            row.insert(
                "cacheRead".to_string(),
                opt_reported(a.cache_read, "无缓存读取数据"),
            );
            row.insert(
                "cacheWrite".to_string(),
                opt_reported(a.cache_write, "无缓存写入数据"),
            );
            row.insert(
                "uncached".to_string(),
                if let Some(v) = a.uncached {
                    metric_derived_i64(v)
                } else {
                    unknown_metric("仅 includes_cache 且 0 ≤ 缓存 ≤ 输入时推导")
                },
            );
            row.insert("output".to_string(), opt_reported(a.output, "无输出数据"));
            row.insert(
                "reasoning".to_string(),
                opt_reported(a.reasoning, "缺失推理字段，不显示为 0"),
            );
            row.insert(
                "totalInput".to_string(),
                if let Some(v) = a.total_input {
                    metric_reported_i64(v)
                } else {
                    unknown_metric(if a.semantics == "separate_fields" {
                        "Cursor CLI 四字段独立展示，不盲加"
                    } else {
                        "缓存口径未证实，总输入保持未知"
                    })
                },
            );
            row.insert(
                "cacheHitRate".to_string(),
                if a.cache_den > 0 {
                    metric_derived_f64(a.cache_num as f64 / a.cache_den as f64)
                } else {
                    unknown_metric("分母为零或缓存语义未证实")
                },
            );
            row.insert(
                "latestContextInput".to_string(),
                if let Some(v) = latest_context_input {
                    json!({
                        "value": v,
                        "quality": "reported",
                        "reason": "最近一次请求输入（近似当前上下文，非累计值）"
                    })
                } else {
                    unknown_metric("无最近请求输入")
                },
            );
            row.insert(
                "contextCapacity".to_string(),
                opt_reported(context_capacity, "日志未记录模型上下文容量"),
            );
            if a.semantics == "separate_fields" {
                row.insert(
                    "separateFieldsNote".to_string(),
                    json!("四项字段独立列示，不合并为总输入"),
                );
            } else if a.semantics == "unknown" {
                row.insert(
                    "separateFieldsNote".to_string(),
                    json!("请查看下方 Antigravity 原始步骤明细表，关闭步骤加总"),
                );
            }
            Value::Object(row)
        })
        .collect();

    let antigravity_raw_steps: Vec<Value> = if has_antigravity {
        let sql = format!(
            "SELECT uf.event_id, uf.session_id, e.step_index,
                    COALESCE(uf.model, s.model) AS model,
                    uf.time_utc, e.kind AS event_kind, uf.counted,
                    uf.input_raw, uf.cache_read_raw, uf.output_raw, uf.reasoning_raw, uf.formula_note
             FROM usage_facts uf
             JOIN sessions s ON s.id = uf.session_id
             JOIN sources src ON src.id = uf.source_id
             JOIN events e ON e.id = uf.event_id
             WHERE {where_sql} AND src.agent = 'antigravity'
             ORDER BY COALESCE(uf.time_utc, '') ASC, e.offset ASC"
        );
        query_antigravity_steps(db, &sql, &params)?
    } else {
        Vec::new()
    };

    if cursor_cli_separate_records.len() > 1 {
        cursor_cli_separate_records.sort_by(|a, b| {
            let left = a
                .get("occurredAtUtc")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let right = b
                .get("occurredAtUtc")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            left.cmp(right)
        });
    }

    let mut series: Vec<SeriesAcc> = series_map.into_values().collect();
    series.sort_by(|a, b| a.bucket.cmp(&b.bucket));
    let series_json: Vec<Value> = series
        .into_iter()
        .map(|s| {
            json!({
                "bucket": s.bucket,
                "agent": s.agent,
                "semantics": s.semantics,
                "totalInput": s.total_input,
                "cacheRead": s.cache_read,
                "cacheWrite": s.cache_write,
                "uncached": s.uncached,
                "output": s.output,
                "reasoning": s.reasoning,
                "rawInput": s.raw_input
            })
        })
        .collect();

    let daily_totals = query_daily_token_totals(
        db,
        &where_sql,
        &params,
        filter_needs_session_join,
        &timezone,
    )?;

    Ok(json!({
        "granularity": granularity,
        "timezone": timezone,
        "rows": rows,
        "series": series_json,
        "antigravityRawSteps": antigravity_raw_steps,
        "cursorCliSeparateRecords": cursor_cli_separate_records,
        "warnings": warnings,
        "dailyTotals": daily_totals
    }))
}

const DAILY_TOTALS_FORMULA: &str =
    "逐条合计 total_input_value + output_raw；输入已含缓存，不再叠加 cache_read_raw / cache_write_raw / reasoning_raw";

struct DailyTokenAcc {
    input: i128,
    output: i128,
    record_count: i64,
}

struct DailyTokenTotals {
    today_date: String,
    days: Vec<(String, DailyTokenAcc)>,
    excluded_incomparable: i64,
    excluded_snapshot_or_cumulative: i64,
    excluded_undated: i64,
    excluded_missing_fields: i64,
}

fn query_daily_token_totals(
    db: &Connection,
    where_sql: &str,
    params: &[SqlValue],
    needs_session_join: bool,
    timezone: &str,
) -> Result<Value> {
    let aggregates = metrics_sql::query_daily_aggregates(
        db,
        where_sql,
        params,
        needs_session_join,
        timezone,
    )?;
    let days = aggregates
        .days_desc
        .into_iter()
        .map(|(date, acc)| {
            (
                date,
                DailyTokenAcc {
                    input: acc.input,
                    output: acc.output,
                    record_count: acc.record_count,
                },
            )
        })
        .collect();
    let totals = DailyTokenTotals {
        today_date: local_today_key(timezone),
        days,
        excluded_incomparable: aggregates.excluded_incomparable,
        excluded_snapshot_or_cumulative: aggregates.excluded_snapshot_or_cumulative,
        excluded_undated: aggregates.excluded_undated,
        excluded_missing_fields: aggregates.excluded_missing_fields,
    };
    daily_totals_to_json(&totals, timezone)
}

fn local_today_key(timezone: &str) -> String {
    let now = Utc::now();
    if let Ok(tz) = timezone.parse::<chrono_tz::Tz>() {
        let local = now.with_timezone(&tz);
        return format!("{:04}-{:02}-{:02}", local.year(), local.month(), local.day());
    }
    now.format("%Y-%m-%d").to_string()
}

fn daily_totals_to_json(totals: &DailyTokenTotals, timezone: &str) -> Result<Value> {
    let mut range_input: i128 = 0;
    let mut range_output: i128 = 0;
    let mut range_records: i64 = 0;
    let mut today_acc: Option<&DailyTokenAcc> = None;
    let mut days_json: Vec<Value> = Vec::with_capacity(totals.days.len());

    for (date, acc) in &totals.days {
        range_input += acc.input;
        range_output += acc.output;
        range_records += acc.record_count;
        if date == &totals.today_date {
            today_acc = Some(acc);
        }
        days_json.push(daily_day_json(date, acc)?);
    }

    let range_json = if totals.days.is_empty() {
        json!({
            "input": Value::Null,
            "output": Value::Null,
            "total": Value::Null,
            "recordCount": 0
        })
    } else {
        json!({
            "input": i128_to_i64(range_input)?,
            "output": i128_to_i64(range_output)?,
            "total": i128_to_i64(range_input + range_output)?,
            "recordCount": range_records
        })
    };

    let today_json = if let Some(acc) = today_acc {
        daily_day_json(&totals.today_date, acc)?
    } else {
        json!({
            "date": totals.today_date,
            "input": Value::Null,
            "output": Value::Null,
            "total": Value::Null,
            "recordCount": 0
        })
    };

    Ok(json!({
        "timezone": timezone,
        "todayDate": totals.today_date,
        "formula": DAILY_TOTALS_FORMULA,
        "today": today_json,
        "range": range_json,
        "days": days_json,
        "excluded": {
            "incomparable": totals.excluded_incomparable,
            "snapshotOrCumulative": totals.excluded_snapshot_or_cumulative,
            "undated": totals.excluded_undated,
            "missingFields": totals.excluded_missing_fields
        },
        "notes": {
            "timezone": format!("按使用记录 time_utc 转换到本地时区 {timezone} 的自然日划分，不使用会话开始时间"),
            "formula": DAILY_TOTALS_FORMULA,
            "missingData": "仅统计去重后 counted=1 的有效主请求，且同一行同时具备 total_input_value 与 output_raw。缺字段、未定日期的记录不计入，也不与其他行互相补齐。无核算结果显示 —，明确 0 显示 0",
            "excludedSources": "未纳入 Cursor、Antigravity 等不可比来源，以及快照、累计、非 request 范围记录"
        }
    }))
}

fn daily_day_json(date: &str, acc: &DailyTokenAcc) -> Result<Value> {
    Ok(json!({
        "date": date,
        "input": i128_to_i64(acc.input)?,
        "output": i128_to_i64(acc.output)?,
        "total": i128_to_i64(acc.input + acc.output)?,
        "recordCount": acc.record_count
    }))
}

fn i128_to_i64(value: i128) -> Result<i64> {
    i64::try_from(value).map_err(|_| anyhow!("daily token total overflow"))
}

struct UsageFactWhere {
    sql: String,
    params: Vec<SqlValue>,
    needs_session_join: bool,
}

fn build_usage_fact_where(filter: &QueryFilter, ignore_dates: bool) -> UsageFactWhere {
    let mut clauses: Vec<String> = vec!["1 = 1".to_string()];
    let mut params: Vec<SqlValue> = Vec::new();
    let mut needs_session_join = false;
    if let Some(agent) = filter.agent.as_deref() {
        if agent != "all" {
            clauses.push("src.agent = ?".to_string());
            params.push(SqlValue::Text(agent.to_string()));
        }
    }
    if let Some(source_id) = filter.source_id.as_deref() {
        if source_id != "all" {
            clauses.push("uf.source_id = ?".to_string());
            params.push(SqlValue::Text(source_id.to_string()));
        }
    }
    if let Some(project_key) = filter.project_key.as_deref() {
        if project_key != "all" {
            clauses.push("s.project_key = ?".to_string());
            params.push(SqlValue::Text(project_key.to_string()));
            needs_session_join = true;
        }
    }
    if let Some(model) = filter.model.as_deref() {
        if model != "all" {
            clauses.push("COALESCE(uf.model, s.model) = ?".to_string());
            params.push(SqlValue::Text(model.to_string()));
            needs_session_join = true;
        }
    }
    if !ignore_dates {
        if filter.undated_only {
            clauses.push("uf.time_utc IS NULL".to_string());
        } else {
            if let Some(start) = filter.start_utc.as_deref() {
                clauses.push(if filter.include_undated {
                    "(uf.time_utc IS NULL OR uf.time_utc >= ?)".to_string()
                } else {
                    "uf.time_utc >= ?".to_string()
                });
                params.push(SqlValue::Text(start.to_string()));
            }
            if let Some(end) = filter.end_utc.as_deref() {
                clauses.push(if filter.include_undated {
                    "(uf.time_utc IS NULL OR uf.time_utc < ?)".to_string()
                } else {
                    "uf.time_utc < ?".to_string()
                });
                params.push(SqlValue::Text(end.to_string()));
            }
        }
    }
    UsageFactWhere {
        sql: clauses.join(" AND "),
        params,
        needs_session_join,
    }
}

fn parse_overview_filter(p: &Value) -> QueryFilter {
    if let Some(filter) = p.get("filter") {
        parse_filter_value(filter)
    } else {
        parse_filter_value(p)
    }
}

fn parse_filter_value(v: &Value) -> QueryFilter {
    if v.is_null() {
        return QueryFilter::default();
    }
    let mut filter = QueryFilter {
        agent: nonempty_str(v, &["agent"]),
        source_id: nonempty_str(v, &["sourceId", "source_id"]),
        project_key: nonempty_str(v, &["projectKey", "project_key"]),
        model: nonempty_str(v, &["model"]),
        status: nonempty_str(v, &["status"]),
        start_utc: nonempty_str(v, &["startUtc", "start_utc"]),
        end_utc: nonempty_str(v, &["endUtc", "end_utc"]),
        timezone: nonempty_str(v, &["timezone"]),
        include_undated: bool_field(v, &["includeUndated", "include_undated"]),
        undated_only: bool_field(v, &["undatedOnly", "undated_only"]),
        search: nonempty_str(v, &["search"]),
    };
    normalize_filter_time_bounds(&mut filter);
    filter
}

pub(crate) fn normalize_filter_json(filter: &Value) -> Value {
    let parsed = parse_filter_value(filter);
    let mut out = if filter.is_object() {
        filter.clone()
    } else {
        json!({})
    };
    if let Some(obj) = out.as_object_mut() {
        if let Some(start) = parsed.start_utc {
            obj.insert("startUtc".to_string(), json!(start));
        }
        if let Some(end) = parsed.end_utc {
            obj.insert("endUtc".to_string(), json!(end));
        }
        obj.insert(
            "timezone".to_string(),
            json!(resolve_timezone(parsed.timezone.as_deref())),
        );
        obj.insert("includeUndated".to_string(), json!(parsed.include_undated));
        obj.insert("undatedOnly".to_string(), json!(parsed.undated_only));
    }
    out
}

fn normalize_filter_time_bounds(filter: &mut QueryFilter) {
    let timezone = resolve_timezone(filter.timezone.as_deref());
    if filter.timezone.is_none() {
        filter.timezone = Some(timezone.clone());
    }
    if let Some(start) = filter.start_utc.clone() {
        filter.start_utc = Some(normalize_start_bound(&start, &timezone));
    }
    if let Some(end) = filter.end_utc.clone() {
        filter.end_utc = Some(normalize_end_bound(&end, &timezone));
    }
}

fn normalize_start_bound(value: &str, timezone: &str) -> String {
    if let Some(date) = calendar_date_if_date_only(value) {
        if let Some(bound) = local_midnight_utc_rfc3339(date, timezone) {
            return bound;
        }
    }
    value.to_string()
}

fn normalize_end_bound(value: &str, timezone: &str) -> String {
    if let Some(date) = calendar_date_if_date_only(value) {
        if let Some(next) = date.succ_opt() {
            if let Some(bound) = local_midnight_utc_rfc3339(next, timezone) {
                return bound;
            }
        }
    }
    value.to_string()
}

fn calendar_date_if_date_only(value: &str) -> Option<NaiveDate> {
    if value.len() == 10 {
        return NaiveDate::parse_from_str(value, "%Y-%m-%d").ok();
    }
    None
}

fn local_midnight_utc_rfc3339(date: NaiveDate, timezone: &str) -> Option<String> {
    let tz = timezone.parse::<chrono_tz::Tz>().ok()?;
    let mut naive = date.and_hms_opt(0, 0, 0)?;
    for _ in 0..180 {
        match tz.from_local_datetime(&naive) {
            LocalResult::Single(local) => {
                return Some(
                    local
                        .with_timezone(&Utc)
                        .to_rfc3339_opts(SecondsFormat::Millis, true),
                );
            }
            LocalResult::Ambiguous(earliest, _) => {
                return Some(
                    earliest
                        .with_timezone(&Utc)
                        .to_rfc3339_opts(SecondsFormat::Millis, true),
                );
            }
            LocalResult::None => {
                naive += Duration::minutes(1);
            }
        }
    }
    None
}

fn nonempty_str(v: &Value, keys: &[&str]) -> Option<String> {
    for key in keys {
        if let Some(s) = v.get(*key).and_then(|x| x.as_str()) {
            if !s.is_empty() {
                return Some(s.to_string());
            }
        }
    }
    None
}

fn bool_field(v: &Value, keys: &[&str]) -> bool {
    for key in keys {
        if let Some(b) = v.get(*key).and_then(|x| x.as_bool()) {
            return b;
        }
    }
    false
}

fn source_matches_filter(src: &SourceRow, filter: &QueryFilter) -> bool {
    if let Some(agent) = filter.agent.as_deref() {
        if agent != "all" && src.agent != agent {
            return false;
        }
    }
    if let Some(source_id) = filter.source_id.as_deref() {
        if source_id != "all" && src.id != source_id {
            return false;
        }
    }
    true
}

fn source_in_clause(source_ids: &[String]) -> (String, Vec<SqlValue>) {
    let placeholders = source_ids.iter().map(|_| "?").collect::<Vec<_>>().join(", ");
    let params = source_ids
        .iter()
        .map(|id| SqlValue::Text(id.clone()))
        .collect();
    (placeholders, params)
}

fn append_overview_session_filters(
    filter: &QueryFilter,
    clauses: &mut Vec<String>,
    params: &mut Vec<SqlValue>,
) {
    if let Some(project_key) = filter.project_key.as_deref() {
        if project_key != "all" {
            clauses.push("s.project_key = ?".to_string());
            params.push(SqlValue::Text(project_key.to_string()));
        }
    }
    if let Some(model) = filter.model.as_deref() {
        if model != "all" {
            clauses.push("s.model = ?".to_string());
            params.push(SqlValue::Text(model.to_string()));
        }
    }
    if filter.undated_only {
        clauses.push("s.start_utc IS NULL".to_string());
    } else {
        if let Some(start) = filter.start_utc.as_deref() {
            clauses.push(if filter.include_undated {
                "(s.start_utc IS NULL OR s.end_utc >= ?)".to_string()
            } else {
                "s.end_utc >= ?".to_string()
            });
            params.push(SqlValue::Text(start.to_string()));
        }
        if let Some(end) = filter.end_utc.as_deref() {
            clauses.push(if filter.include_undated {
                "(s.start_utc IS NULL OR s.start_utc < ?)".to_string()
            } else {
                "s.start_utc < ?".to_string()
            });
            params.push(SqlValue::Text(end.to_string()));
        }
    }
}

fn append_overview_fact_filters(
    filter: &QueryFilter,
    table_alias: &str,
    session_alias: &str,
    clauses: &mut Vec<String>,
    params: &mut Vec<SqlValue>,
    needs_session_join: &mut bool,
) {
    if let Some(project_key) = filter.project_key.as_deref() {
        if project_key != "all" {
            clauses.push(format!("{session_alias}.project_key = ?"));
            params.push(SqlValue::Text(project_key.to_string()));
            *needs_session_join = true;
        }
    }
    if let Some(model) = filter.model.as_deref() {
        if model != "all" {
            clauses.push(format!(
                "COALESCE({table_alias}.model, {session_alias}.model) = ?"
            ));
            params.push(SqlValue::Text(model.to_string()));
            *needs_session_join = true;
        }
    }
    if filter.undated_only {
        clauses.push(format!("{table_alias}.time_utc IS NULL"));
    } else {
        if let Some(start) = filter.start_utc.as_deref() {
            clauses.push(if filter.include_undated {
                format!("({table_alias}.time_utc IS NULL OR {table_alias}.time_utc >= ?)")
            } else {
                format!("{table_alias}.time_utc >= ?")
            });
            params.push(SqlValue::Text(start.to_string()));
        }
        if let Some(end) = filter.end_utc.as_deref() {
            clauses.push(if filter.include_undated {
                format!("({table_alias}.time_utc IS NULL OR {table_alias}.time_utc < ?)")
            } else {
                format!("{table_alias}.time_utc < ?")
            });
            params.push(SqlValue::Text(end.to_string()));
        }
    }
}

fn query_overview_session_counts(
    db: &Connection,
    filter: &QueryFilter,
    source_ids: &[String],
) -> Result<HashMap<String, i64>> {
    if source_ids.is_empty() {
        return Ok(HashMap::new());
    }
    let (placeholders, mut params) = source_in_clause(source_ids);
    let mut clauses = vec![format!("s.source_id IN ({placeholders})")];
    append_overview_session_filters(filter, &mut clauses, &mut params);
    let sql = format!(
        "SELECT s.source_id, COUNT(*) AS cnt
         FROM sessions s
         WHERE {}
         GROUP BY s.source_id",
        clauses.join(" AND ")
    );
    query_grouped_counts(db, &sql, &params)
}

fn query_overview_turn_counts(
    db: &Connection,
    filter: &QueryFilter,
    source_ids: &[String],
) -> Result<HashMap<String, i64>> {
    if source_ids.is_empty() {
        return Ok(HashMap::new());
    }
    let (placeholders, mut params) = source_in_clause(source_ids);
    let mut clauses = vec![format!("s.source_id IN ({placeholders})")];
    append_overview_session_filters(filter, &mut clauses, &mut params);
    let sql = format!(
        "SELECT s.source_id, COUNT(*) AS cnt
         FROM turns t
         JOIN sessions s ON s.id = t.session_id
         WHERE {}
         GROUP BY s.source_id",
        clauses.join(" AND ")
    );
    query_grouped_counts(db, &sql, &params)
}

fn query_overview_usage_buckets(
    db: &Connection,
    filter: &QueryFilter,
    source_ids: &[String],
) -> Result<HashMap<String, Vec<UsageBucketRow>>> {
    if source_ids.is_empty() {
        return Ok(HashMap::new());
    }
    let (placeholders, mut params) = source_in_clause(source_ids);
    let mut clauses = vec![format!("uf.source_id IN ({placeholders})")];
    let mut needs_session_join = false;
    append_overview_fact_filters(
        filter,
        "uf",
        "s",
        &mut clauses,
        &mut params,
        &mut needs_session_join,
    );
    let sql = format!(
        "SELECT
           uf.source_id,
           {TIME_SLOT_UTC_SQL} AS time_slot_utc,
           uf.semantics AS semantics,
           COUNT(*) AS row_count,
           SUM(CASE WHEN uf.scope = 'request' THEN 1 ELSE 0 END) AS req_count,
           SUM(CASE WHEN uf.scope = 'request' AND (uf.input_raw IS NOT NULL OR uf.total_input_value IS NOT NULL) THEN 1 ELSE 0 END) AS verified_req_count,
           SUM(CASE WHEN uf.semantics IN ('includes_cache', 'excludes_cache') THEN uf.total_input_value END) AS sum_total_input,
           SUM(CASE WHEN uf.semantics = 'includes_cache' THEN uf.uncached_derived END) AS sum_uncached,
           SUM(CASE WHEN uf.semantics IN ('includes_cache', 'excludes_cache', 'separate_fields') THEN uf.cache_read_raw END) AS sum_cache_read,
           SUM(CASE WHEN uf.semantics IN ('includes_cache', 'excludes_cache', 'separate_fields') THEN uf.cache_write_raw END) AS sum_cache_write,
           SUM(CASE WHEN uf.semantics IN ('includes_cache', 'excludes_cache', 'separate_fields') THEN uf.output_raw END) AS sum_output,
           SUM(uf.reasoning_raw) AS sum_reasoning,
           SUM(
             CASE
               WHEN uf.semantics IN ('includes_cache', 'excludes_cache')
                AND uf.total_input_value > 0
                AND uf.cache_read_raw IS NOT NULL
                AND uf.cache_read_raw <= uf.total_input_value
               THEN uf.cache_read_raw
               ELSE 0
             END
           ) AS cache_num,
           SUM(
             CASE
               WHEN uf.semantics IN ('includes_cache', 'excludes_cache')
                AND uf.total_input_value > 0
                AND uf.cache_read_raw IS NOT NULL
                AND uf.cache_read_raw <= uf.total_input_value
               THEN uf.total_input_value
               ELSE 0
             END
           ) AS cache_den,
           SUM(
             CASE
               WHEN uf.semantics IN ('includes_cache', 'excludes_cache')
                AND uf.total_input_value > 0
                AND uf.cache_read_raw IS NOT NULL
                AND uf.cache_read_raw <= uf.total_input_value
               THEN 1
               ELSE 0
             END
           ) AS cache_samples
         FROM usage_facts uf
         {}
         WHERE uf.counted = 1 AND {}
         GROUP BY uf.source_id, time_slot_utc, uf.semantics",
        if needs_session_join {
            "JOIN sessions s ON s.id = uf.session_id"
        } else {
            ""
        },
        clauses.join(" AND ")
    );
    let mut stmt = db.prepare(&sql)?;
    let rows = stmt.query_map(params_from_iter(params.iter()), |row| {
        Ok((
            row_string(row, 0)?,
            UsageBucketRow {
                time_slot_utc: row_opt_string(row, 1)?,
                semantics: row_string(row, 2)?,
                row_count: row_i64(row, 3)?.unwrap_or(0),
                req_count: row_i64(row, 4)?.unwrap_or(0),
                verified_req_count: row_i64(row, 5)?.unwrap_or(0),
                sum_total_input: row_i64(row, 6)?,
                sum_uncached: row_i64(row, 7)?,
                sum_cache_read: row_i64(row, 8)?,
                sum_cache_write: row_i64(row, 9)?,
                sum_output: row_i64(row, 10)?,
                sum_reasoning: row_i64(row, 11)?,
                cache_num: row_i64(row, 12)?.unwrap_or(0),
                cache_den: row_i64(row, 13)?.unwrap_or(0),
                cache_samples: row_i64(row, 14)?.unwrap_or(0),
            },
        ))
    })?;
    let mut out: HashMap<String, Vec<UsageBucketRow>> = HashMap::new();
    for row in rows {
        let (source_id, bucket) = row?;
        out.entry(source_id).or_default().push(bucket);
    }
    Ok(out)
}

fn query_overview_tool_failures(
    db: &Connection,
    filter: &QueryFilter,
    source_ids: &[String],
) -> Result<HashMap<String, i64>> {
    if source_ids.is_empty() {
        return Ok(HashMap::new());
    }
    let (placeholders, mut params) = source_in_clause(source_ids);
    let mut clauses = vec![
        format!("tc.source_id IN ({placeholders})"),
        "tc.status = 'failure'".to_string(),
    ];
    let mut needs_session_join = false;
    if let Some(project_key) = filter.project_key.as_deref() {
        if project_key != "all" {
            clauses.push("s.project_key = ?".to_string());
            params.push(SqlValue::Text(project_key.to_string()));
            needs_session_join = true;
        }
    }
    if let Some(start) = filter.start_utc.as_deref() {
        clauses.push("(tc.end_time_utc IS NULL OR tc.end_time_utc >= ?)".to_string());
        params.push(SqlValue::Text(start.to_string()));
    }
    if let Some(end) = filter.end_utc.as_deref() {
        clauses.push("(tc.end_time_utc IS NULL OR tc.end_time_utc < ?)".to_string());
        params.push(SqlValue::Text(end.to_string()));
    }
    let sql = format!(
        "SELECT tc.source_id, COUNT(*) AS cnt
         FROM tool_calls tc
         {}
         WHERE {}
         GROUP BY tc.source_id",
        if needs_session_join {
            "JOIN sessions s ON s.id = tc.session_id"
        } else {
            ""
        },
        clauses.join(" AND ")
    );
    query_grouped_counts(db, &sql, &params)
}

fn query_overview_event_days(
    db: &Connection,
    filter: &QueryFilter,
    source_ids: &[String],
) -> Result<HashMap<String, Vec<(Option<String>, i64)>>> {
    if source_ids.is_empty() {
        return Ok(HashMap::new());
    }
    let (placeholders, mut params) = source_in_clause(source_ids);
    let mut clauses = vec![format!("e.source_id IN ({placeholders})")];
    let mut needs_session_join = false;
    append_overview_fact_filters(
        filter,
        "e",
        "s",
        &mut clauses,
        &mut params,
        &mut needs_session_join,
    );
    let sql = format!(
        "SELECT e.source_id, e.time_utc, COUNT(*) AS cnt
         FROM events e
         {}
         WHERE {}
         GROUP BY e.source_id, COALESCE(substr(e.time_utc, 1, 10), 'undated')",
        if needs_session_join {
            "JOIN sessions s ON s.id = e.session_id"
        } else {
            ""
        },
        clauses.join(" AND ")
    );
    let mut stmt = db.prepare(&sql)?;
    let rows = stmt.query_map(params_from_iter(params.iter()), |row| {
        Ok((
            row_string(row, 0)?,
            row_opt_string(row, 1)?,
            row_i64(row, 2)?.unwrap_or(0),
        ))
    })?;
    let mut out: HashMap<String, Vec<(Option<String>, i64)>> = HashMap::new();
    for row in rows {
        let (source_id, time_utc, cnt) = row?;
        out.entry(source_id).or_default().push((time_utc, cnt));
    }
    Ok(out)
}

fn query_grouped_counts(
    db: &Connection,
    sql: &str,
    params: &[SqlValue],
) -> Result<HashMap<String, i64>> {
    let mut stmt = db.prepare(sql)?;
    let rows = stmt.query_map(params_from_iter(params.iter()), |row| {
        Ok((row_string(row, 0)?, row_i64(row, 1)?.unwrap_or(0)))
    })?;
    let mut out = HashMap::new();
    for row in rows {
        let (key, cnt) = row?;
        out.insert(key, cnt);
    }
    Ok(out)
}

fn list_recent_sessions(db: &Connection, filter: &QueryFilter, limit: i64) -> Result<Vec<Value>> {
    let mut clauses: Vec<String> = vec!["1 = 1".to_string()];
    let mut params: Vec<SqlValue> = Vec::new();
    if let Some(agent) = filter.agent.as_deref() {
        if agent != "all" {
            clauses.push("src.agent = ?".to_string());
            params.push(SqlValue::Text(agent.to_string()));
        }
    }
    if let Some(source_id) = filter.source_id.as_deref() {
        if source_id != "all" {
            clauses.push("s.source_id = ?".to_string());
            params.push(SqlValue::Text(source_id.to_string()));
        }
    }
    if let Some(project_key) = filter.project_key.as_deref() {
        if project_key != "all" {
            clauses.push("s.project_key = ?".to_string());
            params.push(SqlValue::Text(project_key.to_string()));
        }
    }
    if let Some(model) = filter.model.as_deref() {
        if model != "all" {
            clauses.push("s.model = ?".to_string());
            params.push(SqlValue::Text(model.to_string()));
        }
    }
    if let Some(status) = filter.status.as_deref() {
        if status != "all" {
            clauses.push("s.status = ?".to_string());
            params.push(SqlValue::Text(status.to_string()));
        }
    }
    if filter.undated_only {
        clauses.push("s.start_utc IS NULL".to_string());
    } else {
        if let Some(start) = filter.start_utc.as_deref() {
            clauses.push(if filter.include_undated {
                "(s.end_utc IS NULL OR s.end_utc >= ?)".to_string()
            } else {
                "s.end_utc >= ?".to_string()
            });
            params.push(SqlValue::Text(start.to_string()));
        }
        if let Some(end) = filter.end_utc.as_deref() {
            clauses.push(if filter.include_undated {
                "(s.start_utc IS NULL OR s.start_utc < ?)".to_string()
            } else {
                "s.start_utc < ?".to_string()
            });
            params.push(SqlValue::Text(end.to_string()));
        }
    }
    if let Some(search) = filter.search.as_deref() {
        let trimmed = search.trim();
        if !trimmed.is_empty() {
            let like = format!("%{trimmed}%");
            clauses.push(
                "(s.external_id LIKE ? OR COALESCE(s.project_key, '') LIKE ? OR COALESCE(s.model, '') LIKE ?)"
                    .to_string(),
            );
            params.push(SqlValue::Text(like.clone()));
            params.push(SqlValue::Text(like.clone()));
            params.push(SqlValue::Text(like));
        }
    }
    let where_sql = clauses.join(" AND ");
    let sql = format!(
        "SELECT
           s.id,
           s.source_id,
           src.agent,
           src.root_alias,
           s.external_id,
           s.parent_id,
           s.project_key,
           s.model,
           s.status,
           s.start_utc,
           s.end_utc,
           s.file_last_activity_utc,
           s.time_basis,
           s.has_compaction,
           s.has_truncation,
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
                  COALESCE(s.end_utc, s.file_last_activity_utc) DESC,
                  s.id ASC
         LIMIT ? OFFSET 0"
    );
    params.push(SqlValue::Integer(limit));
    let mut stmt = db.prepare(&sql)?;
    let rows = stmt.query_map(params_from_iter(params.iter()), |row| {
        let confirmed_requests_raw = row_i64(row, 17)?.unwrap_or(0);
        let known_total_input = row_i64(row, 18)?;
        let known_output = row_i64(row, 19)?;
        let latest_request_input = row_i64(row, 20)?;
        let semantics_kind = row_opt_string(row, 21)?.unwrap_or_else(|| "unknown".to_string());
        Ok(json!({
            "id": row_string(row, 0)?,
            "sourceId": row_string(row, 1)?,
            "agent": row_string(row, 2)?,
            "rootAlias": row_string(row, 3)?,
            "externalId": row_string(row, 4)?,
            "parentId": row_opt_string(row, 5)?,
            "projectKey": row_opt_string(row, 6)?,
            "model": row_opt_string(row, 7)?,
            "status": row_string(row, 8)?,
            "startUtc": row_opt_string(row, 9)?,
            "endUtc": row_opt_string(row, 10)?,
            "fileLastActivityUtc": row_opt_string(row, 11)?,
            "timeBasis": row_string(row, 12)?,
            "durationMs": row_i64(row, 15)?,
            "turnsCount": row_i64(row, 16)?.unwrap_or(0),
            "confirmedRequests": if confirmed_requests_raw > 0 { json!(confirmed_requests_raw) } else { Value::Null },
            "knownTotalInput": known_total_input,
            "knownOutput": known_output,
            "latestRequestInput": latest_request_input,
            "inputSemantics": semantics_kind,
            "usageQuality": if known_total_input.is_some() || known_output.is_some() { "reported" } else { "unknown" },
            "toolCallCount": row_i64(row, 22)?.unwrap_or(0),
            "toolFailureCount": row_i64(row, 23)?.unwrap_or(0),
            "hasCompaction": row_i64(row, 13)?.unwrap_or(0) != 0,
            "hasTruncation": row_i64(row, 14)?.unwrap_or(0) != 0
        }))
    })?;
    let mut items = Vec::new();
    for row in rows {
        items.push(row?);
    }
    Ok(items)
}

fn load_sources(db: &Connection) -> Result<Vec<SourceRow>> {
    let mut stmt = db.prepare(
        "SELECT id, agent, root_alias, state, last_success_utc, scan_range_mode, last_error FROM sources ORDER BY created_utc ASC",
    )?;
    let rows = stmt.query_map([], |row| {
        Ok(SourceRow {
            id: row_string(row, 0)?,
            agent: row_string(row, 1)?,
            root_alias: row_string(row, 2)?,
            state: row_string(row, 3)?,
            last_success_utc: row_opt_string(row, 4)?,
        })
    })?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

fn query_usage_agg(db: &Connection, sql: &str, params: &[SqlValue]) -> Result<Vec<UsageAggRow>> {
    let mut stmt = db.prepare(sql)?;
    let rows = stmt.query_map(params_from_iter(params.iter()), |row| {
        Ok(UsageAggRow {
            time_slot_utc: row_opt_string(row, 0)?,
            dim_value: row_opt_string(row, 1)?,
            agent: row_string(row, 2)?,
            semantics: row_string(row, 3)?,
            confirmed_requests: row_i64(row, 4)?.unwrap_or(0),
            verified_records: row_i64(row, 5)?.unwrap_or(0),
            sum_input: row_i64(row, 6)?,
            sum_cache_read: row_i64(row, 7)?,
            sum_cache_write: row_i64(row, 8)?,
            sum_output: row_i64(row, 9)?,
            sum_reasoning: row_i64(row, 10)?,
            sum_total_input: row_i64(row, 11)?,
            sum_uncached: row_i64(row, 12)?,
            cache_num: row_i64(row, 13)?.unwrap_or(0),
            cache_den: row_i64(row, 14)?.unwrap_or(0),
            latest_context_encoded: row_opt_string(row, 15)?,
            latest_capacity_encoded: row_opt_string(row, 16)?,
        })
    })?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

fn query_delay_rows(db: &Connection) -> Result<Vec<(String, String)>> {
    let mut stmt = db.prepare(
        "SELECT time_utc, observed_utc
         FROM (
           SELECT time_utc, observed_utc, time_basis
           FROM events
           ORDER BY rowid DESC
           LIMIT 500
         )
         WHERE time_basis = 'source' AND time_utc IS NOT NULL
         LIMIT 100",
    )?;
    let rows = stmt.query_map([], |row| Ok((row_string(row, 0)?, row_string(row, 1)?)))?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

fn query_cursor_cli_records(db: &Connection, sql: &str, params: &[SqlValue]) -> Result<Vec<Value>> {
    let mut stmt = db.prepare(sql)?;
    let rows = stmt.query_map(params_from_iter(params.iter()), |row| {
        Ok(json!({
            "eventId": row_string(row, 0)?,
            "sessionId": row_string(row, 1)?,
            "occurredAtUtc": row_opt_string(row, 2)?,
            "model": row_opt_string(row, 3)?,
            "inputTokens": row_i64(row, 4)?,
            "outputTokens": row_i64(row, 5)?,
            "cacheReadTokens": row_i64(row, 6)?,
            "cacheWriteTokens": row_i64(row, 7)?,
            "note": row_string(row, 8)?
        }))
    })?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

fn query_antigravity_steps(db: &Connection, sql: &str, params: &[SqlValue]) -> Result<Vec<Value>> {
    let mut stmt = db.prepare(sql)?;
    let rows = stmt.query_map(params_from_iter(params.iter()), |row| {
        Ok(json!({
            "eventId": row_string(row, 0)?,
            "sessionId": row_string(row, 1)?,
            "stepIndex": row_i64(row, 2)?,
            "model": row_opt_string(row, 3)?,
            "occurredAtUtc": row_opt_string(row, 4)?,
            "kind": row_string(row, 5)?,
            "counted": row_i64(row, 6)?.unwrap_or(0) != 0,
            "inputRaw": row_i64(row, 7)?,
            "cacheReadRaw": row_i64(row, 8)?,
            "outputRaw": row_i64(row, 9)?,
            "reasoningRaw": row_i64(row, 10)?,
            "note": row_string(row, 11)?
        }))
    })?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

fn query_exists(db: &Connection, sql: &str, params: &[SqlValue]) -> Result<bool> {
    let mut stmt = db.prepare(sql)?;
    let found = stmt
        .query_row(params_from_iter(params.iter()), |_| Ok(()))
        .optional()?;
    Ok(found.is_some())
}

fn query_string_list(db: &Connection, sql: &str) -> Result<Vec<String>> {
    let mut stmt = db.prepare(sql)?;
    let rows = stmt.query_map([], |row| row_string(row, 0))?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

fn row_string(row: &Row, idx: usize) -> rusqlite::Result<String> {
    match row.get_ref(idx)? {
        ValueRef::Null => Ok(String::new()),
        ValueRef::Integer(v) => Ok(v.to_string()),
        ValueRef::Real(v) => Ok(v.to_string()),
        ValueRef::Text(v) => Ok(String::from_utf8_lossy(v).into_owned()),
        ValueRef::Blob(v) => Ok(String::from_utf8_lossy(v).into_owned()),
    }
}

fn row_opt_string(row: &Row, idx: usize) -> rusqlite::Result<Option<String>> {
    match row.get_ref(idx)? {
        ValueRef::Null => Ok(None),
        ValueRef::Integer(v) => Ok(Some(v.to_string())),
        ValueRef::Real(v) => Ok(Some(v.to_string())),
        ValueRef::Text(v) => Ok(Some(String::from_utf8_lossy(v).into_owned())),
        ValueRef::Blob(v) => Ok(Some(String::from_utf8_lossy(v).into_owned())),
    }
}

fn row_i64(row: &Row, idx: usize) -> rusqlite::Result<Option<i64>> {
    match row.get_ref(idx)? {
        ValueRef::Null => Ok(None),
        ValueRef::Integer(v) => Ok(Some(v)),
        ValueRef::Real(v) => Ok(Some(v as i64)),
        ValueRef::Text(v) => {
            let s = String::from_utf8_lossy(v);
            Ok(s.parse::<i64>().ok().or_else(|| s.parse::<f64>().ok().map(|n| n as i64)))
        }
        ValueRef::Blob(_) => Ok(None),
    }
}

fn unknown_metric(reason: &str) -> Value {
    json!({ "value": null, "quality": "unknown", "reason": reason })
}

fn metric_reported_i64(value: i64) -> Value {
    json!({ "value": value, "quality": "reported" })
}

fn metric_derived_i64(value: i64) -> Value {
    json!({ "value": value, "quality": "derived" })
}

fn metric_derived_f64(value: f64) -> Value {
    json!({ "value": value, "quality": "derived" })
}

fn opt_reported(value: Option<i64>, reason: &str) -> Value {
    match value {
        Some(v) => metric_reported_i64(v),
        None => unknown_metric(reason),
    }
}

fn add_opt(target: &mut Option<i64>, value: Option<i64>) {
    if let Some(v) = value {
        *target = Some(target.unwrap_or(0) + v);
    }
}

fn decode_latest_numeric(encoded: Option<&str>) -> Option<i64> {
    let encoded = encoded?;
    if encoded.is_empty() {
        return None;
    }
    let sep_idx = encoded.rfind('\u{0001}')?;
    encoded[sep_idx + 1..].parse::<f64>().ok().and_then(|n| {
        if n.is_nan() {
            None
        } else {
            Some(n as i64)
        }
    })
}

fn resolve_day_bucket(
    time_slot_utc: Option<&str>,
    timezone: &str,
    cache: &mut HashMap<String, String>,
) -> String {
    let Some(slot) = time_slot_utc else {
        return "未定日期".to_string();
    };
    if let Some(cached) = cache.get(slot) {
        return cached.clone();
    }
    let formatted = format_day_key(slot, timezone);
    cache.insert(slot.to_string(), formatted.clone());
    formatted
}

fn resolve_series_bucket(
    time_slot_utc: Option<&str>,
    timezone: &str,
    granularity: &str,
    cache: &mut HashMap<String, String>,
) -> String {
    let Some(slot) = time_slot_utc else {
        return "未定日期".to_string();
    };
    if let Some(cached) = cache.get(slot) {
        return cached.clone();
    }
    let formatted = if granularity == "month" {
        format_month_key(slot, timezone)
    } else if granularity == "week" {
        format_week_key(slot, timezone)
    } else {
        format_day_key(slot, timezone)
    };
    cache.insert(slot.to_string(), formatted.clone());
    formatted
}

fn format_day_key(iso_utc: &str, timezone: &str) -> String {
    let Some(utc) = parse_utc_datetime(iso_utc) else {
        return "undated".to_string();
    };
    if let Ok(tz) = timezone.parse::<chrono_tz::Tz>() {
        let local = utc.with_timezone(&tz);
        return format!("{:04}-{:02}-{:02}", local.year(), local.month(), local.day());
    }
    utc.format("%Y-%m-%d").to_string()
}

fn format_week_key(iso_utc: &str, timezone: &str) -> String {
    let day_key = format_day_key(iso_utc, timezone);
    if day_key == "undated" {
        return "undated".to_string();
    }
    let Ok(date) = NaiveDate::parse_from_str(&day_key, "%Y-%m-%d") else {
        return "undated".to_string();
    };
    let day_of_week = date.weekday().num_days_from_monday() as i64 + 1;
    let monday = date - Duration::days(day_of_week - 1);
    format!(
        "{}-W{:02} ({})",
        monday.year(),
        iso_week_number(monday),
        monday.format("%Y-%m-%d")
    )
}

fn format_month_key(iso_utc: &str, timezone: &str) -> String {
    let day_key = format_day_key(iso_utc, timezone);
    if day_key == "undated" {
        return "undated".to_string();
    }
    day_key.chars().take(7).collect()
}

fn iso_week_number(date: NaiveDate) -> u32 {
    let day_num = date.weekday().num_days_from_monday() as i64 + 1;
    let thursday = date + Duration::days(4 - day_num);
    let year_start = NaiveDate::from_ymd_opt(thursday.year(), 1, 1).unwrap_or(thursday);
    let days = (thursday - year_start).num_days() + 1;
    ((days as f64) / 7.0).ceil() as u32
}

fn resolve_timezone(requested: Option<&str>) -> String {
    if let Some(tz) = requested {
        if !tz.is_empty() {
            return tz.to_string();
        }
    }
    get_local_timezone()
}

fn get_local_timezone() -> String {
    if let Ok(tz) = std::env::var("TZ") {
        let trimmed = tz.trim().trim_start_matches(':');
        if !trimmed.is_empty() && trimmed.parse::<chrono_tz::Tz>().is_ok() {
            return trimmed.to_string();
        }
    }
    if let Some(tz) = detect_windows_timezone() {
        return tz;
    }
    if let Some(tz) = detect_unix_timezone() {
        return tz;
    }
    "UTC".to_string()
}

fn detect_unix_timezone() -> Option<String> {
    if let Ok(target) = std::fs::read_link("/etc/localtime") {
        let text = target.to_string_lossy();
        if let Some(idx) = text.rfind("zoneinfo/") {
            let name = &text[idx + "zoneinfo/".len()..];
            if name.parse::<chrono_tz::Tz>().is_ok() {
                return Some(name.to_string());
            }
        }
    }
    if let Ok(text) = std::fs::read_to_string("/etc/timezone") {
        let name = text.trim();
        if name.parse::<chrono_tz::Tz>().is_ok() {
            return Some(name.to_string());
        }
    }
    None
}

#[cfg(windows)]
fn detect_windows_timezone() -> Option<String> {
    #[repr(C)]
    struct SystemTime {
        year: u16,
        month: u16,
        day_of_week: u16,
        day: u16,
        hour: u16,
        minute: u16,
        second: u16,
        milliseconds: u16,
    }
    #[repr(C)]
    struct DynamicTimeZoneInformation {
        bias: i32,
        standard_name: [u16; 32],
        standard_date: SystemTime,
        standard_bias: i32,
        daylight_name: [u16; 32],
        daylight_date: SystemTime,
        daylight_bias: i32,
        time_zone_key_name: [u16; 128],
        dynamic_daylight_time_disabled: u8,
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn GetDynamicTimeZoneInformation(
            lp_time_zone_information: *mut DynamicTimeZoneInformation,
        ) -> u32;
    }
    let mut info = DynamicTimeZoneInformation {
        bias: 0,
        standard_name: [0; 32],
        standard_date: SystemTime {
            year: 0,
            month: 0,
            day_of_week: 0,
            day: 0,
            hour: 0,
            minute: 0,
            second: 0,
            milliseconds: 0,
        },
        standard_bias: 0,
        daylight_name: [0; 32],
        daylight_date: SystemTime {
            year: 0,
            month: 0,
            day_of_week: 0,
            day: 0,
            hour: 0,
            minute: 0,
            second: 0,
            milliseconds: 0,
        },
        daylight_bias: 0,
        time_zone_key_name: [0; 128],
        dynamic_daylight_time_disabled: 0,
    };
    let status = unsafe { GetDynamicTimeZoneInformation(&mut info) };
    if status == 0xFFFFFFFF {
        return None;
    }
    let key = utf16_to_string(&info.time_zone_key_name);
    WINDOWS_TZ_TO_IANA
        .iter()
        .find(|(windows, _)| *windows == key)
        .map(|(_, iana)| (*iana).to_string())
}

#[cfg(not(windows))]
fn detect_windows_timezone() -> Option<String> {
    None
}

#[cfg(windows)]
fn utf16_to_string(buf: &[u16]) -> String {
    let len = buf.iter().position(|c| *c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..len])
}

fn parse_utc_datetime(value: &str) -> Option<chrono::DateTime<Utc>> {
    if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(value) {
        return Some(dt.with_timezone(&Utc));
    }
    if let Ok(naive) = chrono::NaiveDateTime::parse_from_str(value, "%Y-%m-%dT%H:%M:%S%.f") {
        return Some(Utc.from_utc_datetime(&naive));
    }
    if let Ok(naive) = chrono::NaiveDateTime::parse_from_str(value, "%Y-%m-%dT%H:%M:%S") {
        return Some(Utc.from_utc_datetime(&naive));
    }
    if let Ok(date) = NaiveDate::parse_from_str(value, "%Y-%m-%d") {
        return date.and_hms_opt(0, 0, 0).map(|naive| Utc.from_utc_datetime(&naive));
    }
    None
}

fn parse_utc_millis(value: &str) -> Option<i64> {
    parse_utc_datetime(value).map(|dt| dt.timestamp_millis())
}

fn agent_display_name(agent: &str) -> &'static str {
    match agent {
        "codex" => "Codex",
        "cursor" => "Cursor",
        "antigravity" => "Antigravity",
        _ => "Unknown",
    }
}

fn join_agent_names(agents: &[String]) -> String {
    agents
        .iter()
        .map(|a| agent_display_name(a))
        .collect::<Vec<_>>()
        .join(" / ")
}

fn push_unique(list: &mut Vec<String>, value: &str) {
    if !list.iter().any(|v| v == value) {
        list.push(value.to_string());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::{params, Connection, OpenFlags};
    use serde_json::json;
    use std::path::Path;

    struct UsageSeed<'a> {
        id: &'a str,
        source_id: &'a str,
        session_id: &'a str,
        project_key: &'a str,
        model: &'a str,
        session_start_utc: Option<&'a str>,
        time_utc: Option<&'a str>,
        scope: &'a str,
        mode: &'a str,
        semantics: &'a str,
        counted: i64,
        total_input: Option<i64>,
        output: Option<i64>,
        cache_read: Option<i64>,
        reasoning: Option<i64>,
    }

    fn open_memory() -> Connection {
        crate::db::open(Path::new(":memory:")).expect("open memory db")
    }

    fn insert_source(db: &Connection, source_id: &str, agent: &str) {
        db.execute(
            "INSERT INTO sources(id, agent, root_alias, adapter_version, capabilities_json, state, created_utc)
             VALUES(?1, ?2, ?3, 'test', '{}', 'active', '2026-01-01T00:00:00Z')",
            params![source_id, agent, format!("{agent}-alias")],
        )
        .expect("insert source");
        db.execute(
            "INSERT INTO files(id, source_id, physical_id, relative_path, file_alias, active)
             VALUES(?1, ?2, ?3, 'synthetic.jsonl', 'alias.jsonl', 1)",
            params![format!("file-{source_id}"), source_id, format!("phys-{source_id}")],
        )
        .expect("insert file");
    }

    fn insert_usage_seed(db: &Connection, seed: &UsageSeed<'_>) {
        db.execute(
            "INSERT OR IGNORE INTO sessions(id, source_id, external_id, project_key, model, status, start_utc, time_basis)
             VALUES(?1, ?2, ?3, ?4, ?5, 'completed', ?6, 'source')",
            params![
                seed.session_id,
                seed.source_id,
                format!("ext-{}", seed.session_id),
                seed.project_key,
                seed.model,
                seed.session_start_utc
            ],
        )
        .expect("insert session");
        let event_offset: i64 = db
            .query_row(
                "SELECT COALESCE(MAX(offset), -1) + 1 FROM events WHERE file_id = ?1",
                params![format!("file-{}", seed.source_id)],
                |row| row.get(0),
            )
            .expect("next event offset");
        db.execute(
            "INSERT INTO events(id, source_id, session_id, file_id, offset, kind, time_utc, observed_utc, adapter_version, summary)
             VALUES(?1, ?2, ?3, ?4, ?5, 'usage_reported', ?6, '2026-01-01T00:00:00Z', 'test', '')",
            params![
                format!("event-{}", seed.id),
                seed.source_id,
                seed.session_id,
                format!("file-{}", seed.source_id),
                event_offset,
                seed.time_utc
            ],
        )
        .expect("insert event");
        db.execute(
            "INSERT INTO usage_facts(
                id, source_id, session_id, event_id, fact_key, scope, mode, semantics, model,
                input_raw, cache_read_raw, output_raw, reasoning_raw, total_input_value,
                quality_json, counted, time_utc
             ) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, '{}', ?15, ?16)",
            params![
                format!("usage-{}", seed.id),
                seed.source_id,
                seed.session_id,
                format!("event-{}", seed.id),
                format!("fact-{}", seed.id),
                seed.scope,
                seed.mode,
                seed.semantics,
                seed.model,
                seed.total_input,
                seed.cache_read,
                seed.output,
                seed.reasoning,
                seed.total_input,
                seed.counted,
                seed.time_utc
            ],
        )
        .expect("insert usage");
    }

    fn query_usage_with(db: &mut Connection, filter: Value, granularity: &str) -> Value {
        handle(
            db,
            "query_usage",
            &json!({
                "filter": filter,
                "granularity": granularity,
                "groupBy": "agent"
            }),
        )
        .expect("query_usage")
    }

    fn daily_totals(usage: &Value) -> &Value {
        usage.get("dailyTotals").expect("dailyTotals")
    }

    fn json_i64_field(value: &Value, key: &str) -> Option<i64> {
        value.get(key).and_then(Value::as_i64)
    }

    fn day_row<'a>(daily: &'a Value, date: &str) -> &'a Value {
        daily
            .get("days")
            .and_then(Value::as_array)
            .expect("days")
            .iter()
            .find(|row| row.get("date").and_then(Value::as_str) == Some(date))
            .unwrap_or_else(|| panic!("missing day {date}"))
    }

    fn seed_codex_source(db: &Connection) {
        insert_source(db, "src-codex", "codex");
    }

    #[test]
    fn daily_totals_split_by_usage_local_day_not_session_start() {
        let mut db = open_memory();
        seed_codex_source(&db);
        insert_usage_seed(
            &db,
            &UsageSeed {
                id: "cross-a",
                source_id: "src-codex",
                session_id: "ses-cross",
                project_key: "proj-a",
                model: "gpt-test",
                session_start_utc: Some("2026-12-20T01:00:00Z"),
                time_utc: Some("2026-12-21T16:30:00Z"),
                scope: "request",
                mode: "delta",
                semantics: "includes_cache",
                counted: 1,
                total_input: Some(100),
                output: Some(10),
                cache_read: Some(40),
                reasoning: Some(3),
            },
        );
        insert_usage_seed(
            &db,
            &UsageSeed {
                id: "cross-b",
                source_id: "src-codex",
                session_id: "ses-cross",
                project_key: "proj-a",
                model: "gpt-test",
                session_start_utc: Some("2026-12-20T01:00:00Z"),
                time_utc: Some("2026-12-22T16:30:00Z"),
                scope: "request",
                mode: "delta",
                semantics: "includes_cache",
                counted: 1,
                total_input: Some(200),
                output: Some(20),
                cache_read: Some(80),
                reasoning: Some(4),
            },
        );

        let usage = query_usage_with(&mut db, json!({ "timezone": "Asia/Shanghai" }), "day");
        let daily = daily_totals(&usage);
        let days = daily.get("days").and_then(Value::as_array).expect("days");
        assert_eq!(days.len(), 2);
        assert_eq!(days[0].get("date").and_then(Value::as_str), Some("2026-12-23"));
        assert_eq!(days[1].get("date").and_then(Value::as_str), Some("2026-12-22"));
        assert_eq!(json_i64_field(day_row(daily, "2026-12-22"), "input"), Some(100));
        assert_eq!(json_i64_field(day_row(daily, "2026-12-22"), "output"), Some(10));
        assert_eq!(json_i64_field(day_row(daily, "2026-12-22"), "total"), Some(110));
        assert_eq!(json_i64_field(day_row(daily, "2026-12-23"), "input"), Some(200));
        assert_eq!(json_i64_field(day_row(daily, "2026-12-23"), "output"), Some(20));
        assert_eq!(json_i64_field(day_row(daily, "2026-12-23"), "total"), Some(220));
        assert_eq!(
            json_i64_field(daily.get("range").expect("range"), "total"),
            Some(330)
        );
    }

    #[test]
    fn daily_totals_skip_partial_rows_without_filling_from_others() {
        let mut db = open_memory();
        seed_codex_source(&db);
        insert_usage_seed(
            &db,
            &UsageSeed {
                id: "complete",
                source_id: "src-codex",
                session_id: "ses-miss",
                project_key: "proj-a",
                model: "gpt-test",
                session_start_utc: Some("2026-12-22T01:00:00Z"),
                time_utc: Some("2026-12-22T02:00:00Z"),
                scope: "request",
                mode: "delta",
                semantics: "includes_cache",
                counted: 1,
                total_input: Some(50),
                output: Some(5),
                cache_read: Some(10),
                reasoning: None,
            },
        );
        insert_usage_seed(
            &db,
            &UsageSeed {
                id: "missing-output",
                source_id: "src-codex",
                session_id: "ses-miss",
                project_key: "proj-a",
                model: "gpt-test",
                session_start_utc: Some("2026-12-22T01:00:00Z"),
                time_utc: Some("2026-12-22T03:00:00Z"),
                scope: "request",
                mode: "delta",
                semantics: "includes_cache",
                counted: 1,
                total_input: Some(999),
                output: None,
                cache_read: Some(10),
                reasoning: None,
            },
        );
        insert_usage_seed(
            &db,
            &UsageSeed {
                id: "missing-input",
                source_id: "src-codex",
                session_id: "ses-miss",
                project_key: "proj-a",
                model: "gpt-test",
                session_start_utc: Some("2026-12-22T01:00:00Z"),
                time_utc: Some("2026-12-22T04:00:00Z"),
                scope: "request",
                mode: "delta",
                semantics: "includes_cache",
                counted: 1,
                total_input: None,
                output: Some(888),
                cache_read: None,
                reasoning: None,
            },
        );
        insert_usage_seed(
            &db,
            &UsageSeed {
                id: "undated",
                source_id: "src-codex",
                session_id: "ses-miss",
                project_key: "proj-a",
                model: "gpt-test",
                session_start_utc: Some("2026-12-22T01:00:00Z"),
                time_utc: None,
                scope: "request",
                mode: "delta",
                semantics: "includes_cache",
                counted: 1,
                total_input: Some(70),
                output: Some(7),
                cache_read: None,
                reasoning: None,
            },
        );

        let usage = query_usage_with(
            &mut db,
            json!({ "timezone": "UTC", "includeUndated": true }),
            "day",
        );
        let daily = daily_totals(&usage);
        let days = daily.get("days").and_then(Value::as_array).expect("days");
        assert_eq!(days.len(), 1);
        assert_eq!(json_i64_field(&days[0], "input"), Some(50));
        assert_eq!(json_i64_field(&days[0], "output"), Some(5));
        assert_eq!(json_i64_field(&days[0], "total"), Some(55));
        assert_eq!(
            json_i64_field(daily.get("excluded").expect("excluded"), "missingFields"),
            Some(2)
        );
        assert_eq!(
            json_i64_field(daily.get("excluded").expect("excluded"), "undated"),
            Some(1)
        );
    }

    #[test]
    fn daily_totals_ignore_uncounted_duplicates_snapshots_and_keep_explicit_zero() {
        let mut db = open_memory();
        seed_codex_source(&db);
        insert_usage_seed(
            &db,
            &UsageSeed {
                id: "kept",
                source_id: "src-codex",
                session_id: "ses-dedup",
                project_key: "proj-a",
                model: "gpt-test",
                session_start_utc: Some("2026-12-22T01:00:00Z"),
                time_utc: Some("2026-12-22T02:00:00Z"),
                scope: "request",
                mode: "delta",
                semantics: "includes_cache",
                counted: 1,
                total_input: Some(0),
                output: Some(0),
                cache_read: Some(0),
                reasoning: Some(0),
            },
        );
        insert_usage_seed(
            &db,
            &UsageSeed {
                id: "dup",
                source_id: "src-codex",
                session_id: "ses-dedup",
                project_key: "proj-a",
                model: "gpt-test",
                session_start_utc: Some("2026-12-22T01:00:00Z"),
                time_utc: Some("2026-12-22T02:00:00Z"),
                scope: "request",
                mode: "delta",
                semantics: "includes_cache",
                counted: 0,
                total_input: Some(500),
                output: Some(50),
                cache_read: Some(10),
                reasoning: None,
            },
        );
        insert_usage_seed(
            &db,
            &UsageSeed {
                id: "turn-snap",
                source_id: "src-codex",
                session_id: "ses-dedup",
                project_key: "proj-a",
                model: "gpt-test",
                session_start_utc: Some("2026-12-22T01:00:00Z"),
                time_utc: Some("2026-12-22T02:10:00Z"),
                scope: "turn",
                mode: "cumulative",
                semantics: "includes_cache",
                counted: 1,
                total_input: Some(900),
                output: Some(90),
                cache_read: None,
                reasoning: None,
            },
        );
        insert_usage_seed(
            &db,
            &UsageSeed {
                id: "cumul",
                source_id: "src-codex",
                session_id: "ses-dedup",
                project_key: "proj-a",
                model: "gpt-test",
                session_start_utc: Some("2026-12-22T01:00:00Z"),
                time_utc: Some("2026-12-22T02:20:00Z"),
                scope: "request",
                mode: "cumulative",
                semantics: "includes_cache",
                counted: 1,
                total_input: Some(800),
                output: Some(80),
                cache_read: None,
                reasoning: None,
            },
        );

        let usage = query_usage_with(&mut db, json!({ "timezone": "UTC" }), "day");
        let daily = daily_totals(&usage);
        let row = day_row(daily, "2026-12-22");
        assert_eq!(json_i64_field(row, "input"), Some(0));
        assert_eq!(json_i64_field(row, "output"), Some(0));
        assert_eq!(json_i64_field(row, "total"), Some(0));
        assert_eq!(json_i64_field(row, "recordCount"), Some(1));
        assert_eq!(
            json_i64_field(daily.get("range").expect("range"), "total"),
            Some(0)
        );
        assert_eq!(
            json_i64_field(
                daily.get("excluded").expect("excluded"),
                "snapshotOrCumulative"
            ),
            Some(2)
        );
    }

    #[test]
    fn daily_totals_follow_filters_and_exclude_incomparable_sources() {
        let mut db = open_memory();
        seed_codex_source(&db);
        insert_source(&db, "src-cursor", "cursor");
        insert_source(&db, "src-ag", "antigravity");
        insert_usage_seed(
            &db,
            &UsageSeed {
                id: "codex-keep",
                source_id: "src-codex",
                session_id: "ses-keep",
                project_key: "proj-keep",
                model: "gpt-keep",
                session_start_utc: Some("2026-12-22T01:00:00Z"),
                time_utc: Some("2026-12-22T02:00:00Z"),
                scope: "request",
                mode: "delta",
                semantics: "includes_cache",
                counted: 1,
                total_input: Some(30),
                output: Some(3),
                cache_read: Some(1000),
                reasoning: Some(1000),
            },
        );
        insert_usage_seed(
            &db,
            &UsageSeed {
                id: "codex-other",
                source_id: "src-codex",
                session_id: "ses-other",
                project_key: "proj-other",
                model: "gpt-other",
                session_start_utc: Some("2026-12-22T01:00:00Z"),
                time_utc: Some("2026-12-22T03:00:00Z"),
                scope: "request",
                mode: "delta",
                semantics: "includes_cache",
                counted: 1,
                total_input: Some(40),
                output: Some(4),
                cache_read: None,
                reasoning: None,
            },
        );
        insert_usage_seed(
            &db,
            &UsageSeed {
                id: "cursor-row",
                source_id: "src-cursor",
                session_id: "ses-cursor",
                project_key: "proj-keep",
                model: "gpt-keep",
                session_start_utc: Some("2026-12-22T01:00:00Z"),
                time_utc: Some("2026-12-22T04:00:00Z"),
                scope: "request",
                mode: "raw",
                semantics: "separate_fields",
                counted: 1,
                total_input: None,
                output: Some(350),
                cache_read: Some(8000),
                reasoning: None,
            },
        );
        insert_usage_seed(
            &db,
            &UsageSeed {
                id: "ag-row",
                source_id: "src-ag",
                session_id: "ses-ag",
                project_key: "proj-keep",
                model: "gpt-keep",
                session_start_utc: Some("2026-12-22T01:00:00Z"),
                time_utc: Some("2026-12-22T05:00:00Z"),
                scope: "step",
                mode: "raw",
                semantics: "unknown",
                counted: 1,
                total_input: None,
                output: Some(20),
                cache_read: Some(500),
                reasoning: None,
            },
        );

        let filtered = query_usage_with(
            &mut db,
            json!({
                "timezone": "UTC",
                "agent": "codex",
                "projectKey": "proj-keep",
                "model": "gpt-keep",
                "startUtc": "2026-12-22T00:00:00Z",
                "endUtc": "2026-12-23T00:00:00Z"
            }),
            "day",
        );
        let daily = daily_totals(&filtered);
        assert_eq!(
            json_i64_field(daily.get("range").expect("range"), "input"),
            Some(30)
        );
        assert_eq!(
            json_i64_field(daily.get("range").expect("range"), "output"),
            Some(3)
        );
        assert_eq!(
            json_i64_field(daily.get("range").expect("range"), "total"),
            Some(33)
        );

        let all = query_usage_with(&mut db, json!({ "timezone": "UTC" }), "day");
        let all_daily = daily_totals(&all);
        assert_eq!(
            json_i64_field(all_daily.get("range").expect("range"), "total"),
            Some(77)
        );
        assert_eq!(
            json_i64_field(all_daily.get("excluded").expect("excluded"), "incomparable"),
            Some(2)
        );
    }

    #[test]
    fn daily_totals_stay_daily_when_usage_granularity_is_week_or_month() {
        let mut db = open_memory();
        seed_codex_source(&db);
        insert_usage_seed(
            &db,
            &UsageSeed {
                id: "week-a",
                source_id: "src-codex",
                session_id: "ses-week",
                project_key: "proj-a",
                model: "gpt-test",
                session_start_utc: Some("2026-12-21T01:00:00Z"),
                time_utc: Some("2026-12-21T02:00:00Z"),
                scope: "request",
                mode: "delta",
                semantics: "includes_cache",
                counted: 1,
                total_input: Some(11),
                output: Some(1),
                cache_read: None,
                reasoning: None,
            },
        );
        insert_usage_seed(
            &db,
            &UsageSeed {
                id: "week-b",
                source_id: "src-codex",
                session_id: "ses-week",
                project_key: "proj-a",
                model: "gpt-test",
                session_start_utc: Some("2026-12-21T01:00:00Z"),
                time_utc: Some("2026-12-22T02:00:00Z"),
                scope: "request",
                mode: "delta",
                semantics: "includes_cache",
                counted: 1,
                total_input: Some(22),
                output: Some(2),
                cache_read: None,
                reasoning: None,
            },
        );

        for granularity in ["week", "month"] {
            let usage = query_usage_with(&mut db, json!({ "timezone": "UTC" }), granularity);
            assert_eq!(
                usage.get("granularity").and_then(Value::as_str),
                Some(granularity)
            );
            let daily = daily_totals(&usage);
            let days = daily.get("days").and_then(Value::as_array).expect("days");
            assert_eq!(days.len(), 2);
            assert_eq!(days[0].get("date").and_then(Value::as_str), Some("2026-12-22"));
            assert_eq!(days[1].get("date").and_then(Value::as_str), Some("2026-12-21"));
            let series = usage.get("series").and_then(Value::as_array).expect("series");
            assert!(!series.is_empty());
            let bucket = series[0].get("bucket").and_then(Value::as_str).unwrap_or("");
            if granularity == "week" {
                assert!(bucket.contains("-W"), "week bucket should stay weekly: {bucket}");
            } else {
                assert_eq!(bucket, "2026-12");
            }
        }
    }

    #[test]
    fn daily_totals_shanghai_local_day_filter_crosses_utc_and_cross_day_session() {
        let mut db = open_memory();
        seed_codex_source(&db);
        insert_usage_seed(
            &db,
            &UsageSeed {
                id: "before-local-day",
                source_id: "src-codex",
                session_id: "ses-cross-day",
                project_key: "proj-a",
                model: "gpt-test",
                session_start_utc: Some("2026-12-20T01:00:00Z"),
                time_utc: Some("2026-12-21T15:59:59.000Z"),
                scope: "request",
                mode: "delta",
                semantics: "includes_cache",
                counted: 1,
                total_input: Some(11),
                output: Some(1),
                cache_read: None,
                reasoning: None,
            },
        );
        insert_usage_seed(
            &db,
            &UsageSeed {
                id: "local-day-start",
                source_id: "src-codex",
                session_id: "ses-cross-day",
                project_key: "proj-a",
                model: "gpt-test",
                session_start_utc: Some("2026-12-20T01:00:00Z"),
                time_utc: Some("2026-12-21T16:00:00.000Z"),
                scope: "request",
                mode: "delta",
                semantics: "includes_cache",
                counted: 1,
                total_input: Some(100),
                output: Some(10),
                cache_read: None,
                reasoning: None,
            },
        );
        insert_usage_seed(
            &db,
            &UsageSeed {
                id: "local-day-end",
                source_id: "src-codex",
                session_id: "ses-cross-day",
                project_key: "proj-a",
                model: "gpt-test",
                session_start_utc: Some("2026-12-20T01:00:00Z"),
                time_utc: Some("2026-12-22T15:59:59.000Z"),
                scope: "request",
                mode: "delta",
                semantics: "includes_cache",
                counted: 1,
                total_input: Some(200),
                output: Some(20),
                cache_read: None,
                reasoning: None,
            },
        );
        insert_usage_seed(
            &db,
            &UsageSeed {
                id: "after-local-day",
                source_id: "src-codex",
                session_id: "ses-cross-day",
                project_key: "proj-a",
                model: "gpt-test",
                session_start_utc: Some("2026-12-20T01:00:00Z"),
                time_utc: Some("2026-12-22T16:00:00.000Z"),
                scope: "request",
                mode: "delta",
                semantics: "includes_cache",
                counted: 1,
                total_input: Some(300),
                output: Some(30),
                cache_read: None,
                reasoning: None,
            },
        );

        let unfiltered = query_usage_with(&mut db, json!({ "timezone": "Asia/Shanghai" }), "day");
        let unfiltered_daily = daily_totals(&unfiltered);
        let unfiltered_days = unfiltered_daily
            .get("days")
            .and_then(Value::as_array)
            .expect("days");
        assert_eq!(unfiltered_days.len(), 3);
        assert_eq!(
            json_i64_field(day_row(unfiltered_daily, "2026-12-21"), "total"),
            Some(12)
        );
        assert_eq!(
            json_i64_field(day_row(unfiltered_daily, "2026-12-22"), "input"),
            Some(300)
        );
        assert_eq!(
            json_i64_field(day_row(unfiltered_daily, "2026-12-22"), "output"),
            Some(30)
        );
        assert_eq!(
            json_i64_field(day_row(unfiltered_daily, "2026-12-22"), "total"),
            Some(330)
        );
        assert_eq!(
            json_i64_field(day_row(unfiltered_daily, "2026-12-22"), "recordCount"),
            Some(2)
        );
        assert_eq!(
            json_i64_field(day_row(unfiltered_daily, "2026-12-23"), "total"),
            Some(330)
        );

        for filter in [
            json!({
                "timezone": "Asia/Shanghai",
                "startUtc": "2026-12-21T16:00:00.000Z",
                "endUtc": "2026-12-22T16:00:00.000Z"
            }),
            json!({
                "timezone": "Asia/Shanghai",
                "startUtc": "2026-12-22",
                "endUtc": "2026-12-22"
            }),
        ] {
            let usage = query_usage_with(&mut db, filter, "day");
            let daily = daily_totals(&usage);
            let days = daily.get("days").and_then(Value::as_array).expect("days");
            assert_eq!(days.len(), 1);
            assert_eq!(days[0].get("date").and_then(Value::as_str), Some("2026-12-22"));
            assert_eq!(json_i64_field(&days[0], "input"), Some(300));
            assert_eq!(json_i64_field(&days[0], "output"), Some(30));
            assert_eq!(json_i64_field(&days[0], "total"), Some(330));
            assert_eq!(json_i64_field(&days[0], "recordCount"), Some(2));
            assert_eq!(
                json_i64_field(daily.get("range").expect("range"), "total"),
                Some(330)
            );
        }

        let precise_utc = query_usage_with(
            &mut db,
            json!({
                "timezone": "Asia/Shanghai",
                "startUtc": "2026-12-22T00:00:00.000Z",
                "endUtc": "2026-12-23T00:00:00.000Z"
            }),
            "day",
        );
        let precise_daily = daily_totals(&precise_utc);
        let precise_days = precise_daily.get("days").and_then(Value::as_array).expect("days");
        assert_eq!(precise_days.len(), 2);
        assert_eq!(json_i64_field(day_row(precise_daily, "2026-12-22"), "input"), Some(200));
        assert_eq!(json_i64_field(day_row(precise_daily, "2026-12-22"), "output"), Some(20));
        assert_eq!(json_i64_field(day_row(precise_daily, "2026-12-22"), "total"), Some(220));
        assert_eq!(json_i64_field(day_row(precise_daily, "2026-12-22"), "recordCount"), Some(1));
        assert_eq!(json_i64_field(day_row(precise_daily, "2026-12-23"), "input"), Some(300));
        assert_eq!(json_i64_field(day_row(precise_daily, "2026-12-23"), "output"), Some(30));
        assert_eq!(json_i64_field(day_row(precise_daily, "2026-12-23"), "total"), Some(330));
        assert_eq!(json_i64_field(day_row(precise_daily, "2026-12-23"), "recordCount"), Some(1));
        assert_eq!(
            json_i64_field(precise_daily.get("range").expect("range"), "total"),
            Some(550)
        );
    }

    #[test]
    fn daily_totals_empty_range_uses_null_not_zero() {
        let mut db = open_memory();
        seed_codex_source(&db);
        let usage = query_usage_with(&mut db, json!({ "timezone": "UTC" }), "day");
        let daily = daily_totals(&usage);
        assert!(daily.get("days").and_then(Value::as_array).expect("days").is_empty());
        assert!(daily
            .get("range")
            .and_then(|range| range.get("total"))
            .expect("range total")
            .is_null());
        assert!(daily
            .get("today")
            .and_then(|today| today.get("total"))
            .expect("today total")
            .is_null());
    }

    #[test]
    #[ignore]
    fn qa_print_daily_token_totals() {
        let db_path = std::env::var("AL_QA_DB").expect("AL_QA_DB");
        let path = Path::new(&db_path);
        assert!(path.is_absolute(), "AL_QA_DB must be an absolute path");
        let mut conn = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .expect("open readonly qa db");
        let usage = query_usage_with(&mut conn, json!({}), "day");
        let daily = daily_totals(&usage);
        println!(
            "daily_totals timezone={} today_date={} formula={}",
            daily.get("timezone").and_then(Value::as_str).unwrap_or(""),
            daily.get("todayDate").and_then(Value::as_str).unwrap_or(""),
            daily.get("formula").and_then(Value::as_str).unwrap_or("")
        );
        if let Some(days) = daily.get("days").and_then(Value::as_array) {
            for day in days {
                println!(
                    "daily_total date={} input={} output={} total={}",
                    day.get("date").and_then(Value::as_str).unwrap_or(""),
                    json_i64_field(day, "input").unwrap_or(-1),
                    json_i64_field(day, "output").unwrap_or(-1),
                    json_i64_field(day, "total").unwrap_or(-1)
                );
            }
        }
        let range = daily.get("range").expect("range");
        println!(
            "daily_total_range input={} output={} total={}",
            json_i64_field(range, "input").unwrap_or(-1),
            json_i64_field(range, "output").unwrap_or(-1),
            json_i64_field(range, "total").unwrap_or(-1)
        );
    }

    fn query_overview_with(db: &mut Connection, filter: Value) -> Value {
        handle(db, "query_overview", &json!({ "filter": filter })).expect("query_overview")
    }

    fn dashboard_of(overview: &Value) -> &Value {
        overview.get("dashboard").expect("dashboard")
    }

    fn dashboard_day<'a>(dashboard: &'a Value, date: &str) -> &'a Value {
        dashboard
            .get("days")
            .and_then(Value::as_array)
            .expect("dashboard days")
            .iter()
            .find(|row| row.get("date").and_then(Value::as_str) == Some(date))
            .unwrap_or_else(|| panic!("missing dashboard day {date}"))
    }

    fn ranking_total(dashboard: &Value, dimension: &str) -> i64 {
        dashboard
            .get("rankings")
            .and_then(|rankings| rankings.get(dimension))
            .and_then(Value::as_array)
            .expect("rankings")
            .iter()
            .map(|row| json_i64_field(row, "total").unwrap_or(0))
            .sum()
    }

    fn seed_dashboard_fixture(db: &Connection) {
        seed_codex_source(db);
        insert_source(db, "src-cursor", "cursor");
        insert_source(db, "src-ag", "antigravity");
        insert_usage_seed(
            db,
            &UsageSeed {
                id: "dash-a",
                source_id: "src-codex",
                session_id: "ses-dash-a",
                project_key: "proj-a",
                model: "gpt-a",
                session_start_utc: Some("2026-12-21T01:00:00Z"),
                time_utc: Some("2026-12-21T16:30:00Z"),
                scope: "request",
                mode: "delta",
                semantics: "includes_cache",
                counted: 1,
                total_input: Some(100),
                output: Some(10),
                cache_read: Some(40),
                reasoning: Some(3),
            },
        );
        insert_usage_seed(
            db,
            &UsageSeed {
                id: "dash-b",
                source_id: "src-codex",
                session_id: "ses-dash-b",
                project_key: "proj-b",
                model: "gpt-b",
                session_start_utc: Some("2026-12-22T01:00:00Z"),
                time_utc: Some("2026-12-22T16:30:00Z"),
                scope: "request",
                mode: "delta",
                semantics: "includes_cache",
                counted: 1,
                total_input: Some(200),
                output: Some(20),
                cache_read: Some(80),
                reasoning: Some(4),
            },
        );
        insert_usage_seed(
            db,
            &UsageSeed {
                id: "dash-unknown",
                source_id: "src-codex",
                session_id: "ses-dash-unknown",
                project_key: "proj-unknown",
                model: "gpt-unknown",
                session_start_utc: Some("2026-12-22T02:00:00Z"),
                time_utc: Some("2026-12-22T03:00:00Z"),
                scope: "request",
                mode: "delta",
                semantics: "excludes_cache",
                counted: 1,
                total_input: Some(50),
                output: Some(5),
                cache_read: None,
                reasoning: None,
            },
        );
        db.execute(
            "UPDATE sessions SET project_key = NULL, model = NULL WHERE id = 'ses-dash-unknown'",
            [],
        )
        .expect("clear unknown session dims");
        db.execute(
            "UPDATE usage_facts SET model = NULL WHERE session_id = 'ses-dash-unknown'",
            [],
        )
        .expect("clear unknown usage model");
        insert_usage_seed(
            db,
            &UsageSeed {
                id: "dash-cursor",
                source_id: "src-cursor",
                session_id: "ses-dash-cursor",
                project_key: "proj-a",
                model: "gpt-a",
                session_start_utc: Some("2026-12-22T01:00:00Z"),
                time_utc: Some("2026-12-22T04:00:00Z"),
                scope: "request",
                mode: "raw",
                semantics: "separate_fields",
                counted: 1,
                total_input: None,
                output: Some(350),
                cache_read: Some(8000),
                reasoning: None,
            },
        );
        insert_usage_seed(
            db,
            &UsageSeed {
                id: "dash-ag",
                source_id: "src-ag",
                session_id: "ses-dash-ag",
                project_key: "proj-a",
                model: "gpt-a",
                session_start_utc: Some("2026-12-22T01:00:00Z"),
                time_utc: Some("2026-12-22T05:00:00Z"),
                scope: "step",
                mode: "raw",
                semantics: "unknown",
                counted: 1,
                total_input: None,
                output: Some(20),
                cache_read: Some(500),
                reasoning: None,
            },
        );
        insert_usage_seed(
            db,
            &UsageSeed {
                id: "dash-trillion",
                source_id: "src-codex",
                session_id: "ses-dash-trillion",
                project_key: "proj-a",
                model: "gpt-a",
                session_start_utc: Some("2026-12-24T01:00:00Z"),
                time_utc: Some("2026-12-24T02:00:00Z"),
                scope: "request",
                mode: "delta",
                semantics: "includes_cache",
                counted: 1,
                total_input: Some(1_000_000_000_000),
                output: Some(2_000_000_000_000),
                cache_read: Some(10),
                reasoning: None,
            },
        );
    }

    #[test]
    fn dashboard_days_match_daily_totals_and_ignore_date_range() {
        let mut db = open_memory();
        seed_dashboard_fixture(&db);
        let overview = query_overview_with(
            &mut db,
            json!({
                "timezone": "Asia/Shanghai",
                "startUtc": "2026-12-22T00:00:00Z",
                "endUtc": "2026-12-23T00:00:00Z"
            }),
        );
        let dashboard = dashboard_of(&overview);
        let days = dashboard.get("days").and_then(Value::as_array).expect("days");
        assert_eq!(days.len(), 3);
        assert_eq!(days[0].get("date").and_then(Value::as_str), Some("2026-12-22"));
        assert_eq!(days[1].get("date").and_then(Value::as_str), Some("2026-12-23"));
        assert_eq!(days[2].get("date").and_then(Value::as_str), Some("2026-12-24"));
        assert_eq!(json_i64_field(dashboard_day(dashboard, "2026-12-22"), "input"), Some(150));
        assert_eq!(json_i64_field(dashboard_day(dashboard, "2026-12-22"), "output"), Some(15));
        assert_eq!(json_i64_field(dashboard_day(dashboard, "2026-12-22"), "total"), Some(165));
        assert_eq!(json_i64_field(dashboard_day(dashboard, "2026-12-22"), "recordCount"), Some(2));
        assert_eq!(json_i64_field(dashboard_day(dashboard, "2026-12-22"), "cacheRead"), Some(40));
        assert_eq!(
            json_i64_field(dashboard_day(dashboard, "2026-12-24"), "total"),
            Some(3_000_000_000_000)
        );
        assert_eq!(
            json_i64_field(dashboard_day(dashboard, "2026-12-23"), "input"),
            Some(200)
        );

        let usage = query_usage_with(&mut db, json!({ "timezone": "Asia/Shanghai" }), "day");
        let daily = daily_totals(&usage);
        assert_eq!(
            json_i64_field(day_row(daily, "2026-12-22"), "total"),
            json_i64_field(dashboard_day(dashboard, "2026-12-22"), "total")
        );
        assert_eq!(
            json_i64_field(daily.get("range").expect("range"), "total"),
            Some(
                days.iter()
                    .map(|row| json_i64_field(row, "total").unwrap_or(0))
                    .sum::<i64>()
            )
        );
        assert_eq!(ranking_total(dashboard, "agent"), 275);
        assert_eq!(ranking_total(dashboard, "model"), 275);
        assert_eq!(ranking_total(dashboard, "project"), 275);
    }

    #[test]
    fn dashboard_rankings_follow_filters_unknown_labels_and_exclude_incomparable() {
        let mut db = open_memory();
        seed_dashboard_fixture(&db);
        let overview = query_overview_with(
            &mut db,
            json!({
                "timezone": "UTC",
                "startUtc": "2026-12-22T00:00:00Z",
                "endUtc": "2026-12-23T00:00:00Z"
            }),
        );
        let dashboard = dashboard_of(&overview);
        let agent_ranks = dashboard
            .get("rankings")
            .and_then(|rankings| rankings.get("agent"))
            .and_then(Value::as_array)
            .expect("agent ranks");
        assert_eq!(agent_ranks.len(), 1);
        assert_eq!(agent_ranks[0].get("key").and_then(Value::as_str), Some("codex"));
        assert_eq!(json_i64_field(&agent_ranks[0], "total"), Some(275));
        let model_ranks = dashboard
            .get("rankings")
            .and_then(|rankings| rankings.get("model"))
            .and_then(Value::as_array)
            .expect("model ranks");
        assert_eq!(model_ranks[0].get("key").and_then(Value::as_str), Some("gpt-b"));
        assert_eq!(json_i64_field(&model_ranks[0], "total"), Some(220));
        let unknown_model = model_ranks
            .iter()
            .find(|row| row.get("key").and_then(Value::as_str) == Some(""))
            .expect("unknown model");
        assert_eq!(unknown_model.get("label").and_then(Value::as_str), Some("未标注"));
        assert_eq!(json_i64_field(unknown_model, "total"), Some(55));
        let project_ranks = dashboard
            .get("rankings")
            .and_then(|rankings| rankings.get("project"))
            .and_then(Value::as_array)
            .expect("project ranks");
        let unknown_project = project_ranks
            .iter()
            .find(|row| row.get("key").and_then(Value::as_str) == Some(""))
            .expect("unknown project");
        assert_eq!(
            unknown_project.get("label").and_then(Value::as_str),
            Some("未标注")
        );
        let excluded = dashboard
            .get("excludedAgents")
            .and_then(Value::as_array)
            .expect("excludedAgents");
        assert!(excluded.iter().any(|agent| agent.as_str() == Some("cursor")));
        assert!(excluded.iter().any(|agent| agent.as_str() == Some("antigravity")));

        let filtered = query_overview_with(
            &mut db,
            json!({
                "timezone": "UTC",
                "agent": "codex",
                "projectKey": "proj-a",
                "model": "gpt-a"
            }),
        );
        let filtered_dashboard = dashboard_of(&filtered);
        let filtered_days = filtered_dashboard
            .get("days")
            .and_then(Value::as_array)
            .expect("filtered days");
        assert_eq!(filtered_days.len(), 2);
        assert_eq!(
            json_i64_field(dashboard_day(filtered_dashboard, "2026-12-21"), "total"),
            Some(110)
        );
        assert_eq!(
            json_i64_field(dashboard_day(filtered_dashboard, "2026-12-24"), "total"),
            Some(3_000_000_000_000)
        );
    }

    #[test]
    fn dashboard_undated_only_returns_empty_days() {
        let mut db = open_memory();
        seed_dashboard_fixture(&db);
        insert_usage_seed(
            &db,
            &UsageSeed {
                id: "dash-undated",
                source_id: "src-codex",
                session_id: "ses-dash-undated",
                project_key: "proj-a",
                model: "gpt-a",
                session_start_utc: None,
                time_utc: None,
                scope: "request",
                mode: "delta",
                semantics: "includes_cache",
                counted: 1,
                total_input: Some(70),
                output: Some(7),
                cache_read: None,
                reasoning: None,
            },
        );
        let overview = query_overview_with(
            &mut db,
            json!({ "timezone": "UTC", "undatedOnly": true }),
        );
        let dashboard = dashboard_of(&overview);
        assert!(dashboard
            .get("days")
            .and_then(Value::as_array)
            .expect("days")
            .is_empty());
        assert_eq!(ranking_total(dashboard, "agent"), 0);
    }

    fn print_qa_rankings(label: &str, dashboard: &Value) {
        for dimension in ["agent", "model", "project"] {
            if let Some(ranks) = dashboard
                .get("rankings")
                .and_then(|rankings| rankings.get(dimension))
                .and_then(Value::as_array)
            {
                println!(
                    "qa_dashboard {label} ranking_{dimension} count={} total={} recordCount={}",
                    ranks.len(),
                    ranks
                        .iter()
                        .map(|row| json_i64_field(row, "total").unwrap_or(0))
                        .sum::<i64>(),
                    ranks
                        .iter()
                        .map(|row| json_i64_field(row, "recordCount").unwrap_or(0))
                        .sum::<i64>()
                );
            }
        }
    }

    fn reconcile_qa_scope(conn: &mut Connection, label: &str, filter: Value) {
        let overview = query_overview_with(conn, filter.clone());
        let dashboard = dashboard_of(&overview);
        let usage = query_usage_with(conn, filter, "day");
        let daily = daily_totals(&usage);
        let range_total = json_i64_field(daily.get("range").expect("range"), "total");
        println!(
            "qa_dashboard {label} today={} day_count={} ranking_total={} usage_range_total={} excluded={}",
            dashboard.get("today").and_then(Value::as_str).unwrap_or(""),
            dashboard
                .get("days")
                .and_then(Value::as_array)
                .map(|days| days.len())
                .unwrap_or(0),
            ranking_total(dashboard, "agent"),
            range_total.unwrap_or(-1),
            dashboard
                .get("excludedAgents")
                .and_then(Value::as_array)
                .map(|agents| agents.len())
                .unwrap_or(0)
        );
        if let Some(days) = daily.get("days").and_then(Value::as_array) {
            for day in days {
                println!(
                    "qa_dashboard {label} usage_day date={} input={} output={} total={} recordCount={}",
                    day.get("date").and_then(Value::as_str).unwrap_or(""),
                    json_i64_field(day, "input").unwrap_or(-1),
                    json_i64_field(day, "output").unwrap_or(-1),
                    json_i64_field(day, "total").unwrap_or(-1),
                    json_i64_field(day, "recordCount").unwrap_or(-1)
                );
            }
        }
        print_qa_rankings(label, dashboard);
        assert_eq!(ranking_total(dashboard, "agent"), range_total.unwrap_or(0));
        assert_eq!(ranking_total(dashboard, "model"), range_total.unwrap_or(0));
        assert_eq!(ranking_total(dashboard, "project"), range_total.unwrap_or(0));
    }

    #[test]
    #[ignore]
    fn qa_dashboard_reconcile_and_timings() {
        let db_path = std::env::var("AL_QA_DB").expect("AL_QA_DB");
        let path = Path::new(&db_path);
        assert!(path.is_absolute(), "AL_QA_DB must be an absolute path");
        let mut conn = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .expect("open readonly qa db");
        let timezone = "Asia/Shanghai";
        let today = local_today_key(timezone);
        let last_day = json!({
            "timezone": timezone,
            "startUtc": today,
            "endUtc": today
        });
        let last_7_start = chrono::NaiveDate::parse_from_str(&today, "%Y-%m-%d")
            .ok()
            .and_then(|date| date.checked_sub_signed(chrono::Duration::days(6)))
            .map(|date| date.format("%Y-%m-%d").to_string())
            .unwrap_or_else(|| today.clone());
        let last_7 = json!({
            "timezone": timezone,
            "startUtc": last_7_start,
            "endUtc": today
        });
        let whole = json!({ "timezone": timezone });
        let shanghai_day = json!({
            "timezone": timezone,
            "startUtc": "2026-12-22",
            "endUtc": "2026-12-22"
        });

        let whole_overview = query_overview_with(&mut conn, whole.clone());
        let whole_dashboard = dashboard_of(&whole_overview);
        if let Some(days) = whole_dashboard.get("days").and_then(Value::as_array) {
            for day in days {
                println!(
                    "qa_dashboard whole dashboard_day date={} input={} output={} total={} recordCount={} cacheRead={}",
                    day.get("date").and_then(Value::as_str).unwrap_or(""),
                    json_i64_field(day, "input").unwrap_or(-1),
                    json_i64_field(day, "output").unwrap_or(-1),
                    json_i64_field(day, "total").unwrap_or(-1),
                    json_i64_field(day, "recordCount").unwrap_or(-1),
                    json_i64_field(day, "cacheRead").unwrap_or(-1)
                );
            }
        }
        let whole_usage = query_usage_with(&mut conn, whole.clone(), "day");
        let whole_daily = daily_totals(&whole_usage);
        let dashboard_sum: i64 = whole_dashboard
            .get("days")
            .and_then(Value::as_array)
            .expect("whole days")
            .iter()
            .map(|row| json_i64_field(row, "total").unwrap_or(0))
            .sum();
        assert_eq!(
            dashboard_sum,
            json_i64_field(whole_daily.get("range").expect("range"), "total").unwrap_or(0)
        );

        reconcile_qa_scope(&mut conn, "last_1_day", last_day);
        reconcile_qa_scope(&mut conn, "last_7_days", last_7);
        reconcile_qa_scope(&mut conn, "whole", whole.clone());
        reconcile_qa_scope(&mut conn, "shanghai_2026_12_22", shanghai_day);

        for run in 1..=5 {
            let overview_started = std::time::Instant::now();
            let _ = query_overview_with(&mut conn, whole.clone());
            let overview_ms = overview_started.elapsed().as_millis();
            let usage_started = std::time::Instant::now();
            let _ = query_usage_with(&mut conn, whole.clone(), "day");
            let usage_ms = usage_started.elapsed().as_millis();
            println!(
                "qa_dashboard timing run={} overview_ms={} usage_ms={}",
                run, overview_ms, usage_ms
            );
        }
    }

    fn temp_metrics_db_path(prefix: &str) -> std::path::PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("time")
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("agentlens-metrics-{prefix}-{nanos}"));
        std::fs::create_dir_all(&dir).expect("temp dir");
        dir.join("agentlens.db")
    }

    fn overview_total_sessions(overview: &Value) -> i64 {
        overview
            .get("totalSessions")
            .and_then(Value::as_i64)
            .expect("totalSessions")
    }

    fn usage_range_records(usage: &Value) -> i64 {
        json_i64_field(daily_totals(usage).get("range").expect("range"), "recordCount").unwrap_or(0)
    }

    #[test]
    fn dashboard_excluded_agents_include_connected_sources_without_comparable_usage() {
        let mut db = open_memory();
        seed_codex_source(&db);
        insert_source(&db, "src-cursor", "cursor");
        insert_usage_seed(
            &db,
            &UsageSeed {
                id: "codex-only",
                source_id: "src-codex",
                session_id: "ses-codex-only",
                project_key: "proj-a",
                model: "gpt-a",
                session_start_utc: Some("2026-12-22T01:00:00Z"),
                time_utc: Some("2026-12-22T02:00:00Z"),
                scope: "request",
                mode: "delta",
                semantics: "includes_cache",
                counted: 1,
                total_input: Some(40),
                output: Some(4),
                cache_read: Some(10),
                reasoning: None,
            },
        );
        let overview = query_overview_with(&mut db, json!({ "timezone": "UTC" }));
        let excluded = dashboard_of(&overview)
            .get("excludedAgents")
            .and_then(Value::as_array)
            .expect("excludedAgents");
        assert!(excluded.iter().any(|agent| agent.as_str() == Some("cursor")));
        assert!(!excluded.iter().any(|agent| agent.as_str() == Some("codex")));
    }

    #[test]
    fn metrics_cache_invalidates_after_cross_connection_write() {
        let db_path = temp_metrics_db_path("cross-write");
        let mut conn = crate::db::open(&db_path).expect("open file db");
        seed_codex_source(&conn);
        insert_usage_seed(
            &conn,
            &UsageSeed {
                id: "cache-a",
                source_id: "src-codex",
                session_id: "ses-cache-a",
                project_key: "proj-a",
                model: "gpt-a",
                session_start_utc: Some("2026-12-22T01:00:00Z"),
                time_utc: Some("2026-12-22T02:00:00Z"),
                scope: "request",
                mode: "delta",
                semantics: "includes_cache",
                counted: 1,
                total_input: Some(40),
                output: Some(4),
                cache_read: Some(10),
                reasoning: None,
            },
        );
        let first_overview = query_overview_with(&mut conn, json!({ "timezone": "UTC" }));
        let first_usage = query_usage_with(&mut conn, json!({ "timezone": "UTC" }), "day");
        assert_eq!(overview_total_sessions(&first_overview), 1);
        assert_eq!(usage_range_records(&first_usage), 1);
        let cached_overview = query_overview_with(&mut conn, json!({ "timezone": "UTC" }));
        let cached_usage = query_usage_with(&mut conn, json!({ "timezone": "UTC" }), "day");
        assert_eq!(overview_total_sessions(&cached_overview), 1);
        assert_eq!(usage_range_records(&cached_usage), 1);

        let writer = crate::db::open(&db_path).expect("open writer");
        insert_usage_seed(
            &writer,
            &UsageSeed {
                id: "cache-b",
                source_id: "src-codex",
                session_id: "ses-cache-b",
                project_key: "proj-a",
                model: "gpt-a",
                session_start_utc: Some("2026-12-22T03:00:00Z"),
                time_utc: Some("2026-12-22T04:00:00Z"),
                scope: "request",
                mode: "delta",
                semantics: "includes_cache",
                counted: 1,
                total_input: Some(50),
                output: Some(5),
                cache_read: Some(12),
                reasoning: None,
            },
        );
        drop(writer);

        let after_overview = query_overview_with(&mut conn, json!({ "timezone": "UTC" }));
        let after_usage = query_usage_with(&mut conn, json!({ "timezone": "UTC" }), "day");
        assert_eq!(overview_total_sessions(&after_overview), 2);
        assert_eq!(usage_range_records(&after_usage), 2);
        drop(conn);
        let _ = std::fs::remove_dir_all(db_path.parent().expect("temp parent"));
    }

    #[test]
    fn metrics_cache_skips_transactions_and_same_connection_writes_stay_fresh() {
        let db_path = temp_metrics_db_path("tx-write");
        let mut conn = crate::db::open(&db_path).expect("open file db");
        seed_codex_source(&conn);
        insert_usage_seed(
            &conn,
            &UsageSeed {
                id: "tx-a",
                source_id: "src-codex",
                session_id: "ses-tx-a",
                project_key: "proj-a",
                model: "gpt-a",
                session_start_utc: Some("2026-12-22T01:00:00Z"),
                time_utc: Some("2026-12-22T02:00:00Z"),
                scope: "request",
                mode: "delta",
                semantics: "includes_cache",
                counted: 1,
                total_input: Some(40),
                output: Some(4),
                cache_read: Some(10),
                reasoning: None,
            },
        );
        let before = query_overview_with(&mut conn, json!({ "timezone": "UTC" }));
        assert_eq!(overview_total_sessions(&before), 1);

        conn.execute_batch("BEGIN IMMEDIATE").expect("begin");
        insert_usage_seed(
            &conn,
            &UsageSeed {
                id: "tx-b",
                source_id: "src-codex",
                session_id: "ses-tx-b",
                project_key: "proj-a",
                model: "gpt-a",
                session_start_utc: Some("2026-12-22T03:00:00Z"),
                time_utc: Some("2026-12-22T04:00:00Z"),
                scope: "request",
                mode: "delta",
                semantics: "includes_cache",
                counted: 1,
                total_input: Some(50),
                output: Some(5),
                cache_read: Some(12),
                reasoning: None,
            },
        );
        let during_tx = query_overview_with(&mut conn, json!({ "timezone": "UTC" }));
        assert_eq!(overview_total_sessions(&during_tx), 2);
        conn.execute_batch("ROLLBACK").expect("rollback");
        let after_rollback = query_overview_with(&mut conn, json!({ "timezone": "UTC" }));
        assert_eq!(overview_total_sessions(&after_rollback), 1);

        insert_usage_seed(
            &conn,
            &UsageSeed {
                id: "tx-c",
                source_id: "src-codex",
                session_id: "ses-tx-c",
                project_key: "proj-a",
                model: "gpt-a",
                session_start_utc: Some("2026-12-22T05:00:00Z"),
                time_utc: Some("2026-12-22T06:00:00Z"),
                scope: "request",
                mode: "delta",
                semantics: "includes_cache",
                counted: 1,
                total_input: Some(60),
                output: Some(6),
                cache_read: Some(14),
                reasoning: None,
            },
        );
        let after_same_connection_write = query_overview_with(&mut conn, json!({ "timezone": "UTC" }));
        assert_eq!(overview_total_sessions(&after_same_connection_write), 2);
        drop(conn);
        let _ = std::fs::remove_dir_all(db_path.parent().expect("temp parent"));
    }
}

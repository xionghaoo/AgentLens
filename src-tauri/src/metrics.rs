use anyhow::{anyhow, Result};
use chrono::{Datelike, Duration, NaiveDate, SecondsFormat, TimeZone, Utc};
use rusqlite::types::{Value as SqlValue, ValueRef};
use rusqlite::{params_from_iter, Connection, OptionalExtension, Row};
use serde_json::{json, Map, Value};
use std::collections::HashMap;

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
        "query_overview" => query_overview(db, p),
        "query_usage" => query_usage(db, p),
        other => Err(anyhow!("unsupported metrics command: {other}")),
    }
}

fn query_overview(db: &Connection, p: &Value) -> Result<Value> {
    let filter = parse_overview_filter(p);
    let timezone = resolve_timezone(filter.timezone.as_deref());
    let sources = load_sources(db)?;
    let filtered_sources: Vec<SourceRow> = sources
        .into_iter()
        .filter(|s| source_matches_filter(s, &filter))
        .collect();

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
        let mut src_filter = filter.clone();
        src_filter.source_id = Some(src.id.clone());

        let (ses_clauses, ses_params) = build_overview_session_where(&filter, &src.id);
        let session_count = query_count(
            db,
            &format!(
                "SELECT COUNT(*) AS cnt FROM sessions s WHERE {}",
                ses_clauses.join(" AND ")
            ),
            &ses_params,
        )?;
        total_sessions += session_count;

        let turns_count = if ses_clauses.len() == 1 {
            query_count(
                db,
                "SELECT COUNT(*) AS cnt FROM turns WHERE source_id = ?",
                &[SqlValue::Text(src.id.clone())],
            )?
        } else {
            query_count(
                db,
                &format!(
                    "SELECT COUNT(*) AS cnt
                     FROM turns t
                     JOIN sessions s ON s.id = t.session_id
                     WHERE {}",
                    ses_clauses.join(" AND ")
                ),
                &ses_params,
            )?
        };

        let (uf_sql, uf_params, uf_needs_session_join) =
            build_source_scoped_where(&src_filter, &src.id, "uf", "s");
        let usage_sql = format!(
            "SELECT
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
             WHERE uf.counted = 1 {uf_sql}
             GROUP BY time_slot_utc, uf.semantics",
            if uf_needs_session_join {
                "JOIN sessions s ON s.id = uf.session_id"
            } else {
                ""
            }
        );
        let usage_buckets = query_usage_buckets(db, &usage_sql, &uf_params)?;

        let tool_failures = count_tool_failures(db, &filter, &src.id)?;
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

        for r in &usage_buckets {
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
            let (ev_sql, ev_params, ev_needs_session_join) =
                build_source_scoped_where(&src_filter, &src.id, "e", "s");
            let ev_query = format!(
                "SELECT e.time_utc, COUNT(*) AS cnt
                 FROM events e
                 {}
                 WHERE 1=1 {ev_sql}
                 GROUP BY COALESCE(substr(e.time_utc, 1, 10), 'undated')",
                if ev_needs_session_join {
                    "JOIN sessions s ON s.id = e.session_id"
                } else {
                    ""
                }
            );
            let ev_days = query_event_days(db, &ev_query, &ev_params)?;
            for (time_utc, cnt) in ev_days {
                let day_bucket = resolve_day_bucket(time_utc.as_deref(), &timezone, &mut day_key_cache);
                let t_key = format!("{day_bucket}|{}", src.id);
                trend_map.entry(t_key).or_insert_with(|| TrendPoint {
                    bucket: day_bucket,
                    agent: src.agent.clone(),
                    source_id: src.id.clone(),
                    confirmed_requests: None,
                    events_count: cnt,
                    total_input: None,
                    cache_read: None,
                    output: None,
                    semantics: "unknown".to_string(),
                });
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
        "availableModels": available_models
    }))
}

fn query_usage(db: &Connection, p: &Value) -> Result<Value> {
    let filter = parse_filter_value(p.get("filter").unwrap_or(&Value::Null));
    let timezone = resolve_timezone(filter.timezone.as_deref());
    let granularity = nonempty_str(p, &["granularity"]).unwrap_or_else(|| "day".to_string());
    let group_by = nonempty_str(p, &["groupBy", "group_by"]).unwrap_or_else(|| "agent".to_string());

    let mut clauses: Vec<String> = vec!["1 = 1".to_string()];
    let mut params: Vec<SqlValue> = Vec::new();
    let mut filter_needs_session_join = false;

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
            filter_needs_session_join = true;
        }
    }
    if let Some(model) = filter.model.as_deref() {
        if model != "all" {
            clauses.push("COALESCE(uf.model, s.model) = ?".to_string());
            params.push(SqlValue::Text(model.to_string()));
            filter_needs_session_join = true;
        }
    }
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

    let where_sql = clauses.join(" AND ");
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

    Ok(json!({
        "granularity": granularity,
        "timezone": timezone,
        "rows": rows,
        "series": series_json,
        "antigravityRawSteps": antigravity_raw_steps,
        "cursorCliSeparateRecords": cursor_cli_separate_records,
        "warnings": warnings
    }))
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
    QueryFilter {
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
    }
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

fn build_overview_session_where(filter: &QueryFilter, source_id: &str) -> (Vec<String>, Vec<SqlValue>) {
    let mut clauses = vec!["s.source_id = ?".to_string()];
    let mut params = vec![SqlValue::Text(source_id.to_string())];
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
    (clauses, params)
}

fn build_source_scoped_where(
    filter: &QueryFilter,
    source_id: &str,
    table_alias: &str,
    session_alias: &str,
) -> (String, Vec<SqlValue>, bool) {
    let mut clauses = vec![format!("{table_alias}.source_id = ?")];
    let mut params = vec![SqlValue::Text(source_id.to_string())];
    let mut needs_session_join = false;
    if let Some(project_key) = filter.project_key.as_deref() {
        if project_key != "all" {
            clauses.push(format!("{session_alias}.project_key = ?"));
            params.push(SqlValue::Text(project_key.to_string()));
            needs_session_join = true;
        }
    }
    if let Some(model) = filter.model.as_deref() {
        if model != "all" {
            clauses.push(format!(
                "COALESCE({table_alias}.model, {session_alias}.model) = ?"
            ));
            params.push(SqlValue::Text(model.to_string()));
            needs_session_join = true;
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
    (
        format!(" AND {}", clauses.join(" AND ")),
        params,
        needs_session_join,
    )
}

fn count_tool_failures(db: &Connection, filter: &QueryFilter, source_id: &str) -> Result<i64> {
    let mut clauses = vec![
        "tc.source_id = ?".to_string(),
        "tc.status = 'failure'".to_string(),
    ];
    let mut params = vec![SqlValue::Text(source_id.to_string())];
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
        "SELECT COUNT(*) AS cnt
         FROM tool_calls tc
         {}
         WHERE {}",
        if needs_session_join {
            "JOIN sessions s ON s.id = tc.session_id"
        } else {
            ""
        },
        clauses.join(" AND ")
    );
    query_count(db, &sql, &params)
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

fn query_usage_buckets(db: &Connection, sql: &str, params: &[SqlValue]) -> Result<Vec<UsageBucketRow>> {
    let mut stmt = db.prepare(sql)?;
    let rows = stmt.query_map(params_from_iter(params.iter()), |row| {
        Ok(UsageBucketRow {
            time_slot_utc: row_opt_string(row, 0)?,
            semantics: row_string(row, 1)?,
            row_count: row_i64(row, 2)?.unwrap_or(0),
            req_count: row_i64(row, 3)?.unwrap_or(0),
            verified_req_count: row_i64(row, 4)?.unwrap_or(0),
            sum_total_input: row_i64(row, 5)?,
            sum_uncached: row_i64(row, 6)?,
            sum_cache_read: row_i64(row, 7)?,
            sum_cache_write: row_i64(row, 8)?,
            sum_output: row_i64(row, 9)?,
            sum_reasoning: row_i64(row, 10)?,
            cache_num: row_i64(row, 11)?.unwrap_or(0),
            cache_den: row_i64(row, 12)?.unwrap_or(0),
            cache_samples: row_i64(row, 13)?.unwrap_or(0),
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

fn query_event_days(
    db: &Connection,
    sql: &str,
    params: &[SqlValue],
) -> Result<Vec<(Option<String>, i64)>> {
    let mut stmt = db.prepare(sql)?;
    let rows = stmt.query_map(params_from_iter(params.iter()), |row| {
        Ok((row_opt_string(row, 0)?, row_i64(row, 1)?.unwrap_or(0)))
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

fn query_count(db: &Connection, sql: &str, params: &[SqlValue]) -> Result<i64> {
    let mut stmt = db.prepare(sql)?;
    let cnt = stmt.query_row(params_from_iter(params.iter()), |row| row_i64(row, 0))?;
    Ok(cnt.unwrap_or(0))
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

use anyhow::Result;
use rusqlite::Connection;

#[derive(Clone, Debug)]
pub struct LinkResult {
    pub linked_session_id: Option<String>,
    pub linked_tool_call_id: Option<String>,
    pub link_level: String,
    pub overlay_only: bool,
    pub coverage_start: bool,
    pub session_status: String,
}

pub fn link_hook_event(
    db: &Connection,
    client: &str,
    conversation_id: Option<&str>,
    call_id: Option<&str>,
) -> Result<LinkResult> {
    let conversation = conversation_id.filter(|value| !value.is_empty());
    let call_key = call_id.filter(|value| !value.is_empty());
    let has_stable_id = conversation.is_some() || call_key.is_some();
    if !has_stable_id {
        return Ok(LinkResult {
            linked_session_id: None,
            linked_tool_call_id: None,
            link_level: "unlinked".to_string(),
            overlay_only: true,
            coverage_start: false,
            session_status: "unobserved_end".to_string(),
        });
    }
    let session = match conversation {
        Some(external_id) => find_unique_session(db, client, external_id)?,
        None => None,
    };
    let mut linked_tool_call_id = None;
    if let Some(call_key) = call_key {
        if let Some(session_id) = session.as_ref().map(|item| item.0.as_str()) {
            linked_tool_call_id = find_unique_tool_call(db, session_id, call_key)?;
        } else if conversation.is_none() {
            linked_tool_call_id = find_unique_tool_call_for_client(db, client, call_key)?;
        }
    }
    let overlay_only = session.is_none() && linked_tool_call_id.is_none();
    let coverage_start = overlay_only && conversation.is_some();
    let link_level = if linked_tool_call_id.is_some() || session.is_some() {
        if linked_tool_call_id.is_some() {
            "exact".to_string()
        } else {
            "inferred".to_string()
        }
    } else {
        "unlinked".to_string()
    };
    let session_status = session
        .as_ref()
        .map(|item| item.1.clone())
        .unwrap_or_else(|| "unobserved_end".to_string());
    Ok(LinkResult {
        linked_session_id: session.map(|item| item.0),
        linked_tool_call_id,
        link_level,
        overlay_only,
        coverage_start,
        session_status,
    })
}

fn find_unique_session(
    db: &Connection,
    client: &str,
    external_id: &str,
) -> Result<Option<(String, String)>> {
    if !table_exists(db, "sessions")? || !table_exists(db, "sources")? {
        return Ok(None);
    }
    let mut stmt = db.prepare(
        "SELECT s.id, s.status
         FROM sessions s
         JOIN sources src ON src.id = s.source_id
         WHERE src.agent = ?1 AND s.external_id = ?2",
    )?;
    let rows = stmt.query_map(rusqlite::params![client, external_id], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
    })?;
    let mut matches = Vec::new();
    for row in rows {
        matches.push(row?);
        if matches.len() > 1 {
            return Ok(None);
        }
    }
    Ok(matches.into_iter().next())
}

fn find_unique_tool_call(db: &Connection, session_id: &str, call_key: &str) -> Result<Option<String>> {
    if !table_exists(db, "tool_calls")? {
        return Ok(None);
    }
    if call_key.trim().is_empty() {
        return Ok(None);
    }
    let mut stmt = db.prepare(
        "SELECT id FROM tool_calls
         WHERE session_id = ?1
           AND call_key IS NOT NULL
           AND TRIM(call_key) != ''
           AND call_key = ?2",
    )?;
    let rows = stmt.query_map(rusqlite::params![session_id, call_key], |row| {
        row.get::<_, String>(0)
    })?;
    unique_single_id(rows)
}

fn find_unique_tool_call_for_client(
    db: &Connection,
    client: &str,
    call_key: &str,
) -> Result<Option<String>> {
    if !table_exists(db, "tool_calls")? || !table_exists(db, "sources")? {
        return Ok(None);
    }
    if call_key.trim().is_empty() {
        return Ok(None);
    }
    let mut stmt = db.prepare(
        "SELECT tc.id
         FROM tool_calls tc
         JOIN sources src ON src.id = tc.source_id
         WHERE src.agent = ?1
           AND tc.call_key IS NOT NULL
           AND TRIM(tc.call_key) != ''
           AND tc.call_key = ?2",
    )?;
    let rows = stmt.query_map(rusqlite::params![client, call_key], |row| row.get::<_, String>(0))?;
    unique_single_id(rows)
}

fn unique_single_id<I>(rows: I) -> Result<Option<String>>
where
    I: Iterator<Item = rusqlite::Result<String>>,
{
    let mut matches = Vec::new();
    for row in rows {
        matches.push(row?);
        if matches.len() > 1 {
            return Ok(None);
        }
    }
    Ok(matches.into_iter().next())
}

pub fn table_exists(db: &Connection, name: &str) -> Result<bool> {
    let count: i64 = db.query_row(
        "SELECT COUNT(1) FROM sqlite_master WHERE type = 'table' AND name = ?1",
        [name],
        |row| row.get(0),
    )?;
    Ok(count > 0)
}

pub fn transcript_tool_count(db: &Connection) -> Result<i64> {
    if !table_exists(db, "tool_calls")? {
        return Ok(0);
    }
    let count: i64 = db.query_row("SELECT COUNT(1) FROM tool_calls", [], |row| row.get(0))?;
    Ok(count)
}

pub fn usage_fact_count(db: &Connection) -> Result<i64> {
    if !table_exists(db, "usage_facts")? {
        return Ok(0);
    }
    let count: i64 = db.query_row("SELECT COUNT(1) FROM usage_facts", [], |row| row.get(0))?;
    Ok(count)
}

#[cfg(test)]
mod tests {
    use super::link_hook_event;
    use rusqlite::{Connection, OpenFlags};

    fn seed_link_schema(db: &Connection) {
        db.execute_batch(
            r#"
            CREATE TABLE sources (
              id TEXT PRIMARY KEY,
              agent TEXT NOT NULL,
              root_alias TEXT NOT NULL,
              adapter_version TEXT NOT NULL,
              capabilities_json TEXT NOT NULL,
              state TEXT NOT NULL,
              created_utc TEXT NOT NULL
            );
            CREATE TABLE sessions (
              id TEXT PRIMARY KEY,
              source_id TEXT NOT NULL,
              external_id TEXT NOT NULL,
              status TEXT NOT NULL DEFAULT 'unknown'
            );
            CREATE TABLE tool_calls (
              id TEXT PRIMARY KEY,
              source_id TEXT NOT NULL,
              session_id TEXT NOT NULL,
              call_key TEXT,
              tool TEXT NOT NULL,
              status TEXT NOT NULL DEFAULT 'incomplete'
            );
            "#,
        )
        .expect("seed link schema");
    }

    fn insert_source(db: &Connection, source_id: &str, agent: &str) {
        db.execute(
            "INSERT INTO sources(id, agent, root_alias, adapter_version, capabilities_json, state, created_utc)
             VALUES(?1, ?2, 'test', 'test', '{}', 'active', '2026-12-22T00:00:00Z')",
            rusqlite::params![source_id, agent],
        )
        .expect("insert source");
    }

    fn insert_session(db: &Connection, session_id: &str, source_id: &str, external_id: &str) {
        db.execute(
            "INSERT INTO sessions(id, source_id, external_id, status)
             VALUES(?1, ?2, ?3, 'unobserved_end')",
            rusqlite::params![session_id, source_id, external_id],
        )
        .expect("insert session");
    }

    fn insert_tool(
        db: &Connection,
        tool_id: &str,
        source_id: &str,
        session_id: &str,
        call_key: Option<&str>,
        tool_name: &str,
    ) {
        db.execute(
            "INSERT INTO tool_calls(id, source_id, session_id, call_key, tool, status)
             VALUES(?1, ?2, ?3, ?4, ?5, 'success')",
            rusqlite::params![tool_id, source_id, session_id, call_key, tool_name],
        )
        .expect("insert tool");
    }

    #[test]
    fn unique_stable_call_id_links_to_tool() {
        let db = Connection::open_in_memory().expect("memory");
        seed_link_schema(&db);
        insert_source(&db, "src-cursor", "cursor");
        insert_session(&db, "sess-1", "src-cursor", "conv-1");
        insert_tool(
            &db,
            "tool-1",
            "src-cursor",
            "sess-1",
            Some("call-stable-1"),
            "read_file",
        );
        let linked = link_hook_event(&db, "cursor", Some("conv-1"), Some("call-stable-1"))
            .expect("unique link");
        assert_eq!(linked.linked_session_id.as_deref(), Some("sess-1"));
        assert_eq!(linked.linked_tool_call_id.as_deref(), Some("tool-1"));
        assert_eq!(linked.link_level, "exact");
        assert!(!linked.overlay_only);
    }

    #[test]
    fn same_round_tools_without_call_key_are_not_linked() {
        let db = Connection::open_in_memory().expect("memory");
        seed_link_schema(&db);
        insert_source(&db, "src-cursor", "cursor");
        insert_session(&db, "sess-1", "src-cursor", "conv-round");
        insert_tool(&db, "tool-a", "src-cursor", "sess-1", None, "read_file");
        insert_tool(&db, "tool-b", "src-cursor", "sess-1", None, "shell");
        let without_call =
            link_hook_event(&db, "cursor", Some("conv-round"), None).expect("session only");
        assert_eq!(without_call.linked_session_id.as_deref(), Some("sess-1"));
        assert_eq!(without_call.linked_tool_call_id, None);
        assert_eq!(without_call.link_level, "inferred");
        let unmatched = link_hook_event(&db, "cursor", Some("conv-round"), Some("missing-call"))
            .expect("unmatched call");
        assert_eq!(unmatched.linked_session_id.as_deref(), Some("sess-1"));
        assert_eq!(unmatched.linked_tool_call_id, None);
        let overlay = link_hook_event(&db, "cursor", None, None).expect("overlay");
        assert!(overlay.overlay_only);
        assert_eq!(overlay.linked_tool_call_id, None);
        assert_eq!(overlay.link_level, "unlinked");
    }

    #[test]
    fn ambiguous_same_name_calls_are_not_linked() {
        let db = Connection::open_in_memory().expect("memory");
        seed_link_schema(&db);
        insert_source(&db, "src-cursor", "cursor");
        insert_session(&db, "sess-1", "src-cursor", "conv-1");
        insert_tool(
            &db,
            "tool-1",
            "src-cursor",
            "sess-1",
            Some("shared-call"),
            "read_file",
        );
        insert_tool(
            &db,
            "tool-2",
            "src-cursor",
            "sess-1",
            Some("shared-call"),
            "shell",
        );
        let linked = link_hook_event(&db, "cursor", Some("conv-1"), Some("shared-call"))
            .expect("ambiguous tools");
        assert_eq!(linked.linked_session_id.as_deref(), Some("sess-1"));
        assert_eq!(linked.linked_tool_call_id, None);
        assert_eq!(linked.link_level, "inferred");
    }

    #[test]
    fn ambiguous_sessions_or_cross_session_call_ids_are_not_linked() {
        let db = Connection::open_in_memory().expect("memory");
        seed_link_schema(&db);
        insert_source(&db, "src-cursor", "cursor");
        insert_session(&db, "sess-1", "src-cursor", "conv-dup");
        insert_session(&db, "sess-2", "src-cursor", "conv-dup");
        insert_tool(
            &db,
            "tool-1",
            "src-cursor",
            "sess-1",
            Some("call-shared"),
            "read_file",
        );
        insert_tool(
            &db,
            "tool-2",
            "src-cursor",
            "sess-2",
            Some("call-shared"),
            "shell",
        );
        let duplicate_sessions =
            link_hook_event(&db, "cursor", Some("conv-dup"), Some("call-shared"))
                .expect("duplicate sessions");
        assert_eq!(duplicate_sessions.linked_session_id, None);
        assert_eq!(duplicate_sessions.linked_tool_call_id, None);
        insert_session(&db, "sess-3", "src-cursor", "conv-a");
        insert_session(&db, "sess-4", "src-cursor", "conv-b");
        insert_tool(
            &db,
            "tool-3",
            "src-cursor",
            "sess-3",
            Some("cross-call"),
            "read_file",
        );
        insert_tool(
            &db,
            "tool-4",
            "src-cursor",
            "sess-4",
            Some("cross-call"),
            "shell",
        );
        let cross_session =
            link_hook_event(&db, "cursor", None, Some("cross-call")).expect("cross session");
        assert_eq!(cross_session.linked_session_id, None);
        assert_eq!(cross_session.linked_tool_call_id, None);
        let scoped = link_hook_event(&db, "cursor", Some("conv-a"), Some("cross-call"))
            .expect("scoped unique");
        assert_eq!(scoped.linked_session_id.as_deref(), Some("sess-3"));
        assert_eq!(scoped.linked_tool_call_id.as_deref(), Some("tool-3"));
    }

    fn count_agent_rows(db: &Connection, sql: &str, agent: &str) -> i64 {
        db.query_row(sql, [agent], |row| row.get(0)).unwrap_or(0)
    }

    fn count_unkeyed_tools(db: &Connection, agent: &str) -> i64 {
        count_agent_rows(
            db,
            "SELECT COUNT(1)
             FROM tool_calls tc
             JOIN sessions s ON s.id = tc.session_id
             JOIN sources src ON src.id = s.source_id
             WHERE src.agent = ?1
               AND (tc.call_key IS NULL OR TRIM(tc.call_key) = '')",
            agent,
        )
    }

    fn count_keyed_tools(db: &Connection, agent: &str) -> i64 {
        count_agent_rows(
            db,
            "SELECT COUNT(1)
             FROM tool_calls tc
             JOIN sessions s ON s.id = tc.session_id
             JOIN sources src ON src.id = s.source_id
             WHERE src.agent = ?1
               AND tc.call_key IS NOT NULL
               AND TRIM(tc.call_key) != ''",
            agent,
        )
    }

    fn load_session_external_ids(db: &Connection, agent: &str) -> Vec<String> {
        let mut stmt = match db.prepare(
            "SELECT s.external_id
             FROM sessions s
             JOIN sources src ON src.id = s.source_id
             WHERE src.agent = ?1
               AND s.external_id IS NOT NULL
               AND TRIM(s.external_id) != ''",
        ) {
            Ok(stmt) => stmt,
            Err(_) => return Vec::new(),
        };
        let rows = match stmt.query_map([agent], |row| row.get::<_, String>(0)) {
            Ok(rows) => rows,
            Err(_) => return Vec::new(),
        };
        let mut external_ids = Vec::new();
        for row in rows {
            if let Ok(external_id) = row {
                external_ids.push(external_id);
            }
        }
        external_ids
    }

    fn session_unkeyed_tool_count(db: &Connection, agent: &str, external_id: &str) -> i64 {
        db.query_row(
            "SELECT COUNT(1)
             FROM tool_calls tc
             JOIN sessions s ON s.id = tc.session_id
             JOIN sources src ON src.id = s.source_id
             WHERE src.agent = ?1
               AND s.external_id = ?2
               AND (tc.call_key IS NULL OR TRIM(tc.call_key) = '')",
            rusqlite::params![agent, external_id],
            |row| row.get(0),
        )
        .unwrap_or(0)
    }

    #[test]
    #[ignore]
    fn qa_real_hook_sessions() {
        let db_path = std::env::var("AL_QA_DB").expect("AL_QA_DB");
        let db = Connection::open_with_flags(
            db_path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .expect("open readonly qa db");
        let agents = ["cursor", "antigravity"];
        let mut total_session_count = 0_i64;
        let mut total_unkeyed_tool_count = 0_i64;
        let mut total_keyed_tool_count = 0_i64;
        let mut total_linked_session_count = 0_i64;
        let mut total_fabricated_tool_link_count = 0_i64;
        let mut total_unkeyed_session_probe_count = 0_i64;
        for agent in agents {
            let session_external_ids = load_session_external_ids(&db, agent);
            let session_count = session_external_ids.len() as i64;
            let unkeyed_tool_count = count_unkeyed_tools(&db, agent);
            let keyed_tool_count = count_keyed_tools(&db, agent);
            let mut linked_session_count = 0_i64;
            let mut fabricated_tool_link_count = 0_i64;
            let mut unkeyed_session_probe_count = 0_i64;
            for external_id in &session_external_ids {
                let without_call =
                    link_hook_event(&db, agent, Some(external_id.as_str()), None).expect("link session");
                if without_call.linked_session_id.is_some() {
                    linked_session_count += 1;
                }
                if without_call.linked_tool_call_id.is_some() {
                    fabricated_tool_link_count += 1;
                }
                let unkeyed_in_session = session_unkeyed_tool_count(&db, agent, external_id);
                if unkeyed_in_session > 0 {
                    unkeyed_session_probe_count += 1;
                    let unmatched = link_hook_event(
                        &db,
                        agent,
                        Some(external_id.as_str()),
                        Some("qa-unmatched-call"),
                    )
                    .expect("link unmatched");
                    if let Some(tool_id) = unmatched.linked_tool_call_id.as_deref() {
                        let linked_call_key: Option<String> = db
                            .query_row(
                                "SELECT call_key FROM tool_calls WHERE id = ?1",
                                [tool_id],
                                |row| row.get(0),
                            )
                            .ok()
                            .flatten();
                        if linked_call_key.as_deref() != Some("qa-unmatched-call") {
                            fabricated_tool_link_count += 1;
                        }
                    }
                }
            }
            println!("qa_real_hook_{agent}_session_count={session_count}");
            println!("qa_real_hook_{agent}_unkeyed_tool_count={unkeyed_tool_count}");
            println!("qa_real_hook_{agent}_keyed_tool_count={keyed_tool_count}");
            println!("qa_real_hook_{agent}_linked_session_count={linked_session_count}");
            println!("qa_real_hook_{agent}_unkeyed_session_probe_count={unkeyed_session_probe_count}");
            println!("qa_real_hook_{agent}_fabricated_tool_link_count={fabricated_tool_link_count}");
            total_session_count += session_count;
            total_unkeyed_tool_count += unkeyed_tool_count;
            total_keyed_tool_count += keyed_tool_count;
            total_linked_session_count += linked_session_count;
            total_fabricated_tool_link_count += fabricated_tool_link_count;
            total_unkeyed_session_probe_count += unkeyed_session_probe_count;
        }
        println!("qa_real_hook_session_count={total_session_count}");
        println!("qa_real_hook_unkeyed_tool_count={total_unkeyed_tool_count}");
        println!("qa_real_hook_keyed_tool_count={total_keyed_tool_count}");
        println!("qa_real_hook_linked_session_count={total_linked_session_count}");
        println!("qa_real_hook_unkeyed_session_probe_count={total_unkeyed_session_probe_count}");
        println!("qa_real_hook_fabricated_tool_link_count={total_fabricated_tool_link_count}");
        assert_eq!(total_fabricated_tool_link_count, 0);
    }
}

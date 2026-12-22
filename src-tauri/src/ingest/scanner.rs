use super::contract::{
    get_adapter, now_utc, AgentAdapter, SourceFileInput, DEFAULT_SCAN_DAYS, MAX_BATCH_RECORDS, MAX_LINE_BYTES,
    READ_CHUNK_BYTES,
};
use super::crypto::{load_or_create_hmac_secret, make_stable_id};
use super::line_reader::{compute_end_anchor_hash, read_jsonl_lines_from_file, LineChunkItem, ReadLinesOptions};
use super::normalizer::{
    ingest_normalized_batch, load_purge_exclusions, record_diagnostic_issue, PurgeExclusionRow,
};
use super::path_guard::validate_path_within_root;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::json;
use std::collections::HashSet;
use std::fs::File;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
struct DiscoveredFile {
    real_path: PathBuf,
    relative_path: String,
    file_alias: String,
    physical_id: String,
    size: u64,
    mtime_ms: i64,
    mtime_utc: String,
}

#[derive(Debug, Clone)]
struct StoredFileRow {
    id: String,
    physical_id: String,
    generation: i64,
    relative_path: String,
    file_alias: String,
    offset: i64,
    anchor_hash: Option<String>,
}

fn physical_file_id(path: &Path) -> anyhow::Result<String> {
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
        let ok = unsafe { GetFileInformationByHandle(file.as_raw_handle() as *mut std::ffi::c_void, &mut info) };
        if ok == 0 {
            anyhow::bail!("GetFileInformationByHandle failed for {}", path.display());
        }
        let ino = ((info.file_index_high as u64) << 32) | (info.file_index_low as u64);
        return Ok(format!("{}:{}", info.volume_serial_number, ino));
    }
    #[cfg(not(windows))]
    {
        use std::os::unix::fs::MetadataExt;
        let meta = std::fs::metadata(path)?;
        Ok(format!("{}:{}", meta.dev(), meta.ino()))
    }
}

fn mtime_ms_and_utc(path: &Path) -> anyhow::Result<(i64, String)> {
    let meta = std::fs::metadata(path)?;
    let modified = meta.modified()?;
    let datetime: chrono::DateTime<chrono::Utc> = modified.into();
    Ok((
        datetime.timestamp_millis(),
        super::contract::mtime_to_utc(modified),
    ))
}

fn inspect_file(
    db: &Connection,
    source_id: &str,
    root_path: &Path,
    adapter: &dyn AgentAdapter,
    cutoff_ms: Option<i64>,
    candidate_path: &Path,
    discovered: &mut Vec<DiscoveredFile>,
) -> anyhow::Result<()> {
    let check = validate_path_within_root(root_path, candidate_path);
    if !check.allowed || check.resolved_path.is_none() || check.relative_path.is_none() {
        if matches!(check.reason, Some("SYMLINK_BLOCKED") | Some("SOURCE_DENIED")) {
            let alias = candidate_path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("unknown");
            record_diagnostic_issue(
                db,
                source_id,
                None,
                Some(alias),
                None,
                check.reason.unwrap_or("SOURCE_DENIED"),
                "路径越界或符号链接指向授权目录之外，已拒绝访问",
            )?;
        }
        return Ok(());
    }
    let relative_path = check.relative_path.unwrap();
    let resolved = check.resolved_path.unwrap();
    if !adapter.matches_file(&relative_path) {
        return Ok(());
    }
    match std::fs::metadata(&resolved) {
        Ok(st) => {
            if !st.is_file() {
                return Ok(());
            }
            let (mtime_ms, mtime_utc) = mtime_ms_and_utc(&resolved)?;
            if let Some(cutoff) = cutoff_ms {
                if mtime_ms < cutoff {
                    return Ok(());
                }
            }
            let physical_id = match physical_file_id(&resolved) {
                Ok(id) => id,
                Err(err) => {
                    record_diagnostic_issue(
                        db,
                        source_id,
                        None,
                        Some(&relative_path),
                        None,
                        "PERMISSION_DENIED",
                        &format!("无法读取文件物理标识 ({})", err),
                    )?;
                    return Ok(());
                }
            };
            discovered.push(DiscoveredFile {
                real_path: resolved.clone(),
                relative_path: relative_path.clone(),
                file_alias: relative_path,
                physical_id,
                size: st.len(),
                mtime_ms,
                mtime_utc,
            });
        }
        Err(err) => {
            if matches!(
                err.kind(),
                std::io::ErrorKind::PermissionDenied | std::io::ErrorKind::WouldBlock
            ) {
                record_diagnostic_issue(
                    db,
                    source_id,
                    None,
                    Some(&relative_path),
                    None,
                    "PERMISSION_DENIED",
                    &format!("无法读取文件元数据 ({})", err),
                )?;
            }
        }
    }
    Ok(())
}

fn discover_source_files(
    db: &Connection,
    source_id: &str,
    root_path: &Path,
    adapter: &dyn AgentAdapter,
    range_mode: &str,
    scan_since_utc: Option<&str>,
) -> anyhow::Result<Vec<DiscoveredFile>> {
    let mut discovered = Vec::new();
    let cutoff_ms = if range_mode == "all" {
        None
    } else if range_mode == "since_date" {
        scan_since_utc.and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok().map(|d| d.timestamp_millis()))
    } else {
        Some(chrono::Utc::now().timestamp_millis() - DEFAULT_SCAN_DAYS * 86_400_000)
    };
    let mut stack = vec![root_path.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(err) => {
                if err.kind() == std::io::ErrorKind::PermissionDenied {
                    let rel = dir
                        .strip_prefix(root_path)
                        .ok()
                        .map(|p| p.to_string_lossy().replace('\\', "/"))
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| ".".to_string());
                    record_diagnostic_issue(
                        db,
                        source_id,
                        None,
                        Some(&rel),
                        None,
                        "PERMISSION_DENIED",
                        &format!("无法枚举目录 ({})", err),
                    )?;
                }
                continue;
            }
        };
        for entry in entries.flatten() {
            let full = entry.path();
            let file_type = match entry.file_type() {
                Ok(ft) => ft,
                Err(_) => continue,
            };
            if file_type.is_symlink() {
                let check = validate_path_within_root(root_path, &full);
                if !check.allowed {
                    record_diagnostic_issue(
                        db,
                        source_id,
                        None,
                        entry.file_name().to_str(),
                        None,
                        "SYMLINK_BLOCKED",
                        "发现指向授权根目录之外的符号链接或重解析点，已拦截",
                    )?;
                    continue;
                }
                if let Some(resolved) = check.resolved_path {
                    match std::fs::metadata(&resolved) {
                        Ok(st) if st.is_dir() => stack.push(resolved),
                        Ok(st) if st.is_file() => {
                            inspect_file(db, source_id, root_path, adapter, cutoff_ms, &resolved, &mut discovered)?;
                        }
                        _ => {}
                    }
                }
                continue;
            }
            if file_type.is_dir() {
                stack.push(full);
            } else if file_type.is_file() {
                inspect_file(db, source_id, root_path, adapter, cutoff_ms, &full, &mut discovered)?;
            }
        }
    }
    discovered.sort_by(|a, b| b.mtime_ms.cmp(&a.mtime_ms));
    Ok(discovered)
}

fn load_file_row(db: &Connection, sql: &str, params: impl rusqlite::Params) -> anyhow::Result<Option<StoredFileRow>> {
    db.query_row(sql, params, |row| {
        Ok(StoredFileRow {
            id: row.get(0)?,
            physical_id: row.get(1)?,
            generation: row.get(2)?,
            relative_path: row.get(3)?,
            file_alias: row.get(4)?,
            offset: row.get(5)?,
            anchor_hash: row.get(6)?,
        })
    })
    .optional()
    .map_err(Into::into)
}

fn insert_file_generation(
    db: &Connection,
    source_id: &str,
    file: &DiscoveredFile,
    generation: i64,
    overlap_isolated: i64,
) -> anyhow::Result<StoredFileRow> {
    let gen_s = generation.to_string();
    let new_id = make_stable_id("fil", &[source_id, &file.physical_id, &gen_s]);
    db.execute(
        "INSERT INTO files
         (id, source_id, physical_id, generation, relative_path, file_alias, offset, file_size, mtime_utc, anchor_hash, anchor_offset, overlap_isolated, active, last_scanned_utc)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, 0, ?7, ?8, NULL, 0, ?9, 1, ?10)",
        params![
            new_id,
            source_id,
            file.physical_id,
            generation,
            file.relative_path,
            file.file_alias,
            file.size as i64,
            file.mtime_utc,
            overlap_isolated,
            now_utc()
        ],
    )?;
    load_file_row(
        db,
        "SELECT id, physical_id, generation, relative_path, file_alias, offset, anchor_hash FROM files WHERE id = ?1",
        params![new_id],
    )?
    .ok_or_else(|| anyhow::anyhow!("failed to load newly inserted file row"))
}

fn resolve_or_create_file_row(
    db: &mut Connection,
    source_id: &str,
    file_handle: &mut File,
    file: &DiscoveredFile,
) -> anyhow::Result<StoredFileRow> {
    let mut file_row = load_file_row(
        db,
        "SELECT id, physical_id, generation, relative_path, file_alias, offset, anchor_hash FROM files WHERE source_id = ?1 AND physical_id = ?2 AND active = 1 ORDER BY generation DESC LIMIT 1",
        params![source_id, file.physical_id],
    )?;
    if file_row.is_none() {
        let same_path = load_file_row(
            db,
            "SELECT id, physical_id, generation, relative_path, file_alias, offset, anchor_hash FROM files WHERE source_id = ?1 AND relative_path = ?2 AND active = 1 ORDER BY generation DESC LIMIT 1",
            params![source_id, file.relative_path],
        )?;
        if let Some(same_path_row) = same_path {
            let next_gen = same_path_row.generation + 1;
            let tx = db.transaction()?;
            tx.execute("UPDATE files SET active = 0 WHERE id = ?1", params![same_path_row.id])?;
            let created = insert_file_generation(&tx, source_id, file, next_gen, 1)?;
            record_diagnostic_issue(
                &tx,
                source_id,
                Some(&created.id),
                Some(&file.file_alias),
                Some(0),
                "FILE_REPLACED",
                &format!(
                    "文件物理标识变更，已从第 {} 代切换为第 {} 代并隔离重叠区间",
                    same_path_row.generation, next_gen
                ),
            )?;
            tx.commit()?;
            return Ok(created);
        }
        return insert_file_generation(db, source_id, file, 1, 0);
    }
    let mut row = file_row.take().unwrap();
    if row.relative_path != file.relative_path {
        db.execute(
            "UPDATE files SET relative_path = ?1, file_alias = ?2 WHERE id = ?3",
            params![file.relative_path, file.file_alias, row.id],
        )?;
        row.relative_path = file.relative_path.clone();
        row.file_alias = file.file_alias.clone();
    }
    if (file.size as i64) < row.offset {
        let next_gen = row.generation + 1;
        let tx = db.transaction()?;
        tx.execute("UPDATE files SET active = 0 WHERE id = ?1", params![row.id])?;
        let created = insert_file_generation(&tx, source_id, file, next_gen, 1)?;
        record_diagnostic_issue(
            &tx,
            source_id,
            Some(&created.id),
            Some(&file.file_alias),
            Some(0),
            "FILE_TRUNCATED",
            &format!(
                "文件长度 ({}) 小于已提交偏移 ({})，已建立第 {} 代并重新读取",
                file.size, row.offset, next_gen
            ),
        )?;
        tx.commit()?;
        return Ok(created);
    }
    if row.offset > 0 {
        if let Some(anchor) = row.anchor_hash.as_ref() {
            let current_anchor = compute_end_anchor_hash(file_handle, row.offset as u64)?;
            if current_anchor.as_deref() != Some(anchor.as_str()) {
                let next_gen = row.generation + 1;
                let tx = db.transaction()?;
                tx.execute("UPDATE files SET active = 0 WHERE id = ?1", params![row.id])?;
                let created = insert_file_generation(&tx, source_id, file, next_gen, 1)?;
                record_diagnostic_issue(
                    &tx,
                    source_id,
                    Some(&created.id),
                    Some(&file.file_alias),
                    Some(0),
                    "FILE_REPLACED",
                    &format!("已读末端内容锚点校验不一致，已建立第 {} 代", next_gen),
                )?;
                tx.commit()?;
                return Ok(created);
            }
        }
    }
    Ok(row)
}

fn process_line_batch(
    db: &mut Connection,
    source_id: &str,
    adapter: &dyn AgentAdapter,
    file_handle: &mut File,
    file: &DiscoveredFile,
    file_row: &StoredFileRow,
    batch_items: &[LineChunkItem],
    file_size: u64,
    observed_utc: &str,
    purge_exclusions: &[PurgeExclusionRow],
    recorded_per_file_issue_codes: &mut HashSet<String>,
    secret: &str,
) -> anyhow::Result<(u64, u64, HashSet<String>, u64)> {
    let last = batch_items.last().expect("batch not empty");
    let (last_offset, last_len) = match last {
        LineChunkItem::Line { offset, byte_length, .. } => (*offset, *byte_length),
        LineChunkItem::Oversized { offset, byte_length } => (*offset, *byte_length),
    };
    let batch_end_offset = last_offset + last_len;
    let new_anchor_hash = compute_end_anchor_hash(file_handle, batch_end_offset)?;
    let mut events_ingested = 0u64;
    let mut error_count = 0u64;
    let mut affected = HashSet::new();
    let tx = db.transaction()?;
    for item in batch_items {
        match item {
            LineChunkItem::Oversized { offset, byte_length } => {
                record_diagnostic_issue(
                    &tx,
                    source_id,
                    Some(&file_row.id),
                    Some(&file_row.file_alias),
                    Some(*offset as i64),
                    "LINE_TOO_LONG",
                    &format!(
                        "单行长度 {} 字节超过单行预算上限，已流式跳过并继续后续行",
                        byte_length
                    ),
                )?;
                error_count += 1;
            }
            LineChunkItem::Line {
                offset,
                byte_length,
                text,
            } => {
                let trimmed = text.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let parsed_obj: serde_json::Value = match serde_json::from_str(trimmed) {
                    Ok(v) => v,
                    Err(_) => {
                        record_diagnostic_issue(
                            &tx,
                            source_id,
                            Some(&file_row.id),
                            Some(&file_row.file_alias),
                            Some(*offset as i64),
                            "PARSE_ERROR",
                            &format!(
                                "JSON 语法损坏（偏移 {}，长度 {} B），已跳过该行且不保存原文",
                                offset, byte_length
                            ),
                        )?;
                        error_count += 1;
                        continue;
                    }
                };
                if !parsed_obj.is_object() {
                    record_diagnostic_issue(
                        &tx,
                        source_id,
                        Some(&file_row.id),
                        Some(&file_row.file_alias),
                        Some(*offset as i64),
                        "SCHEMA_CHANGED",
                        &format!("JSON 顶层非对象结构（偏移 {}），已跳过", offset),
                    )?;
                    error_count += 1;
                    continue;
                }
                let file_ctx = SourceFileInput {
                    source_id: source_id.to_string(),
                    file_id: file_row.id.clone(),
                    file_alias: file_row.file_alias.clone(),
                    relative_path: file_row.relative_path.clone(),
                    generation: file_row.generation,
                    offset: *offset as i64,
                    byte_length: *byte_length as i64,
                    observed_utc: observed_utc.to_string(),
                    mtime_utc: Some(file.mtime_utc.clone()),
                };
                let parsed = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    adapter.parse_record(&parsed_obj, &file_ctx)
                })) {
                    Ok(result) => result,
                    Err(_) => {
                        record_diagnostic_issue(
                            &tx,
                            source_id,
                            Some(&file_row.id),
                            Some(&file_row.file_alias),
                            Some(*offset as i64),
                            "SCHEMA_CHANGED",
                            &format!("适配器解析异常（偏移 {}），已安全跳过", offset),
                        )?;
                        error_count += 1;
                        continue;
                    }
                };
                let stats = ingest_normalized_batch(
                    &tx,
                    source_id,
                    adapter.agent(),
                    adapter.version(),
                    &file_ctx,
                    &parsed.events,
                    &parsed.issues,
                    purge_exclusions,
                    recorded_per_file_issue_codes,
                    secret,
                )?;
                events_ingested += stats.events_inserted;
                for sid in stats.affected_session_ids {
                    affected.insert(sid);
                }
            }
        }
    }
    tx.execute(
        "UPDATE files
         SET offset = ?1, file_size = ?2, mtime_utc = ?3, anchor_hash = ?4, anchor_offset = ?5, last_scanned_utc = ?6
         WHERE id = ?7",
        params![
            batch_end_offset as i64,
            file_size as i64,
            file.mtime_utc,
            new_anchor_hash,
            batch_end_offset as i64,
            observed_utc,
            file_row.id
        ],
    )?;
    tx.commit()?;
    Ok((events_ingested, error_count, affected, batch_end_offset))
}

fn ingest_single_file(
    db: &mut Connection,
    source_id: &str,
    adapter: &dyn AgentAdapter,
    file: &DiscoveredFile,
    purge_exclusions: &[PurgeExclusionRow],
    secret: &str,
    progress: &mut dyn FnMut(u64, u64, u64) -> bool,
    scanned_files: u64,
    bytes_so_far: &mut u64,
    errors_so_far: &mut u64,
) -> anyhow::Result<(u64, u64, u64, HashSet<String>, bool)> {
    let mut affected = HashSet::new();
    let mut file_handle = match File::open(&file.real_path) {
        Ok(f) => f,
        Err(err) => {
            record_diagnostic_issue(
                db,
                source_id,
                None,
                Some(&file.file_alias),
                None,
                "PERMISSION_DENIED",
                &format!("打开文件失败 ({})", err),
            )?;
            *errors_so_far += 1;
            return Ok((0, 0, 1, affected, false));
        }
    };
    let file_row = resolve_or_create_file_row(db, source_id, &mut file_handle, file)?;
    let mut recorded_per_file_issue_codes = HashSet::new();
    let mut current_offset = file_row.offset as u64;
    let mut total_bytes_read = 0u64;
    let mut total_events = 0u64;
    let mut total_errors = 0u64;
    let observed_utc = now_utc();
    loop {
        let read_res = read_jsonl_lines_from_file(
            &mut file_handle,
            &ReadLinesOptions {
                start_offset: current_offset,
                max_line_bytes: MAX_LINE_BYTES,
                chunk_bytes: READ_CHUNK_BYTES,
                allow_incomplete_final_line: false,
                allow_valid_json_final_line: adapter.agent() == "cursor",
                max_items: MAX_BATCH_RECORDS,
            },
        )?;
        total_bytes_read += read_res.bytes_read;
        *bytes_so_far += read_res.bytes_read;
        if read_res.has_partial_line {
            record_diagnostic_issue(
                db,
                source_id,
                Some(&file_row.id),
                Some(&file_row.file_alias),
                read_res.partial_line_offset.map(|v| v as i64),
                "PARTIAL_LINE",
                &format!(
                    "文件末尾存在 {} 字节未换行半行，游标停留在偏移 {}",
                    read_res.partial_line_bytes, read_res.next_offset
                ),
            )?;
        }
        if read_res.items.is_empty() {
            db.execute(
                "UPDATE files SET file_size = ?1, mtime_utc = ?2, last_scanned_utc = ?3 WHERE id = ?4",
                params![read_res.file_size as i64, file.mtime_utc, observed_utc, file_row.id],
            )?;
            break;
        }
        let (events, errors, sessions, batch_end) = process_line_batch(
            db,
            source_id,
            adapter,
            &mut file_handle,
            file,
            &file_row,
            &read_res.items,
            read_res.file_size,
            &observed_utc,
            purge_exclusions,
            &mut recorded_per_file_issue_codes,
            secret,
        )?;
        total_events += events;
        total_errors += errors;
        *errors_so_far += errors;
        for sid in sessions {
            affected.insert(sid);
        }
        current_offset = batch_end;
        if !progress(scanned_files, *bytes_so_far, *errors_so_far) {
            return Ok((total_bytes_read, total_events, total_errors, affected, true));
        }
        if read_res.eof {
            break;
        }
    }
    Ok((total_bytes_read, total_events, total_errors, affected, false))
}

pub fn scan_source(
    db: &mut Connection,
    source_id: &str,
    rebuild: bool,
    progress: &mut dyn FnMut(u64, u64, u64) -> bool,
) -> anyhow::Result<serde_json::Value> {
    let source: Option<(String, String, String, Option<String>)> = db
        .query_row(
            "SELECT id, agent, scan_range_mode, scan_since_utc FROM sources WHERE id = ?1",
            params![source_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()?;
    let Some((_, agent, scan_range_mode, scan_since_utc)) = source else {
        anyhow::bail!("SOURCE_NOT_FOUND:{}", source_id);
    };
    let path_row: Option<String> = db
        .query_row(
            "SELECT real_root_path FROM source_paths WHERE source_id = ?1",
            params![source_id],
            |row| row.get(0),
        )
        .optional()?;
    let Some(real_root_path) = path_row else {
        anyhow::bail!("SOURCE_DENIED:{}", source_id);
    };
    let adapter = get_adapter(&agent).ok_or_else(|| anyhow::anyhow!("UNKNOWN_AGENT:{}", agent))?;
    if rebuild {
        let tx = db.transaction()?;
        tx.execute("DELETE FROM snapshot_baselines WHERE source_id = ?1", params![source_id])?;
        tx.execute("DELETE FROM usage_facts WHERE source_id = ?1", params![source_id])?;
        tx.execute("DELETE FROM tool_calls WHERE source_id = ?1", params![source_id])?;
        tx.execute("DELETE FROM context_items WHERE source_id = ?1", params![source_id])?;
        tx.execute("DELETE FROM events WHERE source_id = ?1", params![source_id])?;
        tx.execute("DELETE FROM turns WHERE source_id = ?1", params![source_id])?;
        tx.execute("DELETE FROM sessions WHERE source_id = ?1", params![source_id])?;
        let _ = tx.execute("DELETE FROM file_detail_flags WHERE source_id = ?1", params![source_id]);
        tx.execute("DELETE FROM files WHERE source_id = ?1", params![source_id])?;
        tx.execute("DELETE FROM issues WHERE source_id = ?1", params![source_id])?;
        tx.execute("DELETE FROM daily_rollups WHERE source_id = ?1", params![source_id])?;
        tx.execute("DELETE FROM purge_exclusions WHERE source_id = ?1", params![source_id])?;
        tx.execute(
            "UPDATE sources SET adapter_version = ?1, capabilities_json = ?2 WHERE id = ?3",
            params![adapter.version(), adapter.default_capabilities_json(), source_id],
        )?;
        tx.commit()?;
    }
    let root_path = PathBuf::from(&real_root_path);
    if !root_path.exists() {
        let now = now_utc();
        db.execute(
            "UPDATE sources SET state = ?1, last_scan_utc = ?2, last_error = ?3 WHERE id = ?4",
            params![
                "offline",
                now,
                "授权目录当前不可访问（已保留历史索引，恢复后自动补采）",
                source_id
            ],
        )?;
        return Ok(json!({
            "scannedFiles": 0,
            "totalFiles": 0,
            "bytesRead": 0,
            "eventsIngested": 0,
            "errorCount": 1,
            "affectedSessionIds": [],
            "cancelled": false,
            "paused": false
        }));
    }
    let files = discover_source_files(
        db,
        source_id,
        &root_path,
        adapter.as_ref(),
        &scan_range_mode,
        scan_since_utc.as_deref(),
    )?;
    let purge_exclusions = load_purge_exclusions(db, source_id)?;
    let secret = load_or_create_hmac_secret(db)?;
    let mut scanned_files = 0u64;
    let mut total_bytes_read = 0u64;
    let mut total_events = 0u64;
    let mut total_errors = 0u64;
    let mut affected = HashSet::new();
    let mut cancelled = false;
    if !progress(0, 0, 0) {
        cancelled = true;
    }
    if !cancelled {
        for file in &files {
            if !progress(scanned_files, total_bytes_read, total_errors) {
                cancelled = true;
                break;
            }
            let (bytes, events, errors, sessions, file_cancelled) = ingest_single_file(
                db,
                source_id,
                adapter.as_ref(),
                file,
                &purge_exclusions,
                &secret,
                progress,
                scanned_files,
                &mut total_bytes_read,
                &mut total_errors,
            )?;
            let _ = (bytes, errors);
            total_events += events;
            for sid in sessions {
                affected.insert(sid);
            }
            if file_cancelled {
                cancelled = true;
                break;
            }
            scanned_files += 1;
            if !progress(scanned_files, total_bytes_read, total_errors) {
                cancelled = true;
                break;
            }
        }
    }
    if !cancelled {
        let now = now_utc();
        db.execute(
            "UPDATE sources SET last_scan_utc = ?1, last_success_utc = ?2, last_error = NULL, state = CASE WHEN state = 'offline' THEN 'active' ELSE state END WHERE id = ?3",
            params![now, now, source_id],
        )?;
        let _ = progress(scanned_files, total_bytes_read, total_errors);
    }
    let mut session_ids: Vec<String> = affected.into_iter().collect();
    session_ids.sort();
    Ok(json!({
        "scannedFiles": scanned_files,
        "totalFiles": files.len(),
        "bytesRead": total_bytes_read,
        "eventsIngested": total_events,
        "errorCount": total_errors,
        "affectedSessionIds": session_ids,
        "cancelled": cancelled,
        "paused": false
    }))
}

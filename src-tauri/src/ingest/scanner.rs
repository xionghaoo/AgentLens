use super::contract::{
    get_adapter, now_utc, AgentAdapter, SourceFileInput, DEFAULT_SCAN_DAYS, MAX_BATCH_RECORDS, MAX_LINE_BYTES,
    READ_CHUNK_BYTES,
};
use super::crypto::{load_or_create_hmac_secret, make_stable_id};
use super::line_reader::{compute_end_anchor_hash, read_jsonl_lines_from_file, LineChunkItem, ReadLinesOptions};
use super::normalizer::{
    ingest_normalized_batch, load_purge_exclusions, record_diagnostic_issue, PurgeExclusionRow,
};
use super::path_guard::{
    resolve_approved_root, resolve_real_path_safe, validate_path_within_resolved_root, PathCheckResult,
    ResolvedApprovedRoot,
};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::json;
use std::collections::{HashMap, HashSet};
use std::fs::{File, Metadata};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

#[derive(Debug, Clone)]
struct DiscoveredFile {
    real_path: PathBuf,
    relative_path: String,
    file_alias: String,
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
    file_size: i64,
    mtime_utc: Option<String>,
    anchor_hash: Option<String>,
}

struct FileIndex {
    by_physical_id: HashMap<String, StoredFileRow>,
    by_relative_path: HashMap<String, StoredFileRow>,
}

impl FileIndex {
    fn load(db: &Connection, source_id: &str) -> anyhow::Result<Self> {
        let mut stmt = db.prepare(
            "SELECT id, physical_id, generation, relative_path, file_alias, offset, file_size, mtime_utc, anchor_hash
             FROM files WHERE source_id = ?1 AND active = 1 ORDER BY generation ASC",
        )?;
        let rows = stmt.query_map(params![source_id], |row| {
            Ok(StoredFileRow {
                id: row.get(0)?,
                physical_id: row.get(1)?,
                generation: row.get(2)?,
                relative_path: row.get(3)?,
                file_alias: row.get(4)?,
                offset: row.get(5)?,
                file_size: row.get(6)?,
                mtime_utc: row.get(7)?,
                anchor_hash: row.get(8)?,
            })
        })?;
        let mut index = Self {
            by_physical_id: HashMap::new(),
            by_relative_path: HashMap::new(),
        };
        for row in rows {
            index.upsert(row?);
        }
        Ok(index)
    }
    fn upsert(&mut self, row: StoredFileRow) {
        self.by_relative_path.insert(row.relative_path.clone(), row.clone());
        self.by_physical_id.insert(row.physical_id.clone(), row);
    }
    fn remove(&mut self, row: &StoredFileRow) {
        if self
            .by_physical_id
            .get(&row.physical_id)
            .map(|stored| stored.id == row.id)
            .unwrap_or(false)
        {
            self.by_physical_id.remove(&row.physical_id);
        }
        if self
            .by_relative_path
            .get(&row.relative_path)
            .map(|stored| stored.id == row.id)
            .unwrap_or(false)
        {
            self.by_relative_path.remove(&row.relative_path);
        }
    }
    fn get_by_physical_id(&self, physical_id: &str) -> Option<StoredFileRow> {
        self.by_physical_id.get(physical_id).cloned()
    }
    fn get_by_relative_path(&self, relative_path: &str) -> Option<StoredFileRow> {
        self.by_relative_path.get(relative_path).cloned()
    }
}

fn physical_file_id_from_handle(file: &File, path: &Path) -> anyhow::Result<String> {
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
        let _ = file;
        let meta = std::fs::metadata(path)?;
        Ok(format!("{}:{}", meta.dev(), meta.ino()))
    }
}

fn mtime_ms_and_utc_from_metadata(meta: &Metadata) -> anyhow::Result<(i64, String)> {
    let modified = meta.modified()?;
    mtime_ms_and_utc_from_system_time(modified)
}

fn mtime_ms_and_utc_from_system_time(modified: SystemTime) -> anyhow::Result<(i64, String)> {
    let datetime: chrono::DateTime<chrono::Utc> = modified.into();
    Ok((
        datetime.timestamp_millis(),
        super::contract::mtime_to_utc(modified),
    ))
}

fn path_identity_key(path: &Path) -> String {
    let text = path.to_string_lossy().replace('/', std::path::MAIN_SEPARATOR_STR);
    if cfg!(windows) {
        text.to_lowercase()
    } else {
        text
    }
}

fn directory_visit_key(path: &Path) -> String {
    let resolved = resolve_real_path_safe(path).unwrap_or_else(|| path.to_path_buf());
    path_identity_key(&resolved)
}

fn record_path_denial(
    db: &Connection,
    source_id: &str,
    alias: Option<&str>,
    check: &PathCheckResult,
) -> anyhow::Result<()> {
    if matches!(check.reason, Some("SYMLINK_BLOCKED") | Some("SOURCE_DENIED")) {
        record_diagnostic_issue(
            db,
            source_id,
            None,
            alias,
            None,
            check.reason.unwrap_or("SOURCE_DENIED"),
            "路径越界或符号链接指向授权目录之外，已拒绝访问",
        )?;
    }
    Ok(())
}

fn inspect_discovered_file(
    adapter: &dyn AgentAdapter,
    cutoff_ms: Option<i64>,
    check: PathCheckResult,
    meta: Metadata,
    discovered: &mut Vec<DiscoveredFile>,
    seen_physical_paths: &mut HashSet<String>,
) -> anyhow::Result<()> {
    if !check.allowed || check.resolved_path.is_none() || check.relative_path.is_none() {
        return Ok(());
    }
    let relative_path = check.relative_path.unwrap();
    let resolved = check.resolved_path.unwrap();
    if !adapter.matches_file(&relative_path) {
        return Ok(());
    }
    if !meta.is_file() {
        return Ok(());
    }
    let visit_key = path_identity_key(&resolved);
    if !seen_physical_paths.insert(visit_key) {
        return Ok(());
    }
    let (mtime_ms, mtime_utc) = mtime_ms_and_utc_from_metadata(&meta)?;
    if let Some(cutoff) = cutoff_ms {
        if mtime_ms < cutoff {
            return Ok(());
        }
    }
    discovered.push(DiscoveredFile {
        real_path: resolved,
        relative_path: relative_path.clone(),
        file_alias: relative_path,
        size: meta.len(),
        mtime_ms,
        mtime_utc,
    });
    Ok(())
}

fn discover_source_files(
    db: &Connection,
    source_id: &str,
    root: &ResolvedApprovedRoot,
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
    let walk_root = root.root_real.clone();
    let mut stack = vec![walk_root.clone()];
    let mut visited_dirs = HashSet::new();
    let mut seen_physical_paths = HashSet::new();
    visited_dirs.insert(path_identity_key(&walk_root));
    while let Some(dir) = stack.pop() {
        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(err) => {
                if err.kind() == std::io::ErrorKind::PermissionDenied {
                    let rel = dir
                        .strip_prefix(&walk_root)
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
                let check = validate_path_within_resolved_root(root, &full);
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
                if let Some(resolved) = check.resolved_path.clone() {
                    match std::fs::metadata(&resolved) {
                        Ok(st) if st.is_dir() => {
                            let key = directory_visit_key(&resolved);
                            if visited_dirs.insert(key) {
                                stack.push(resolved);
                            }
                        }
                        Ok(st) if st.is_file() => {
                            inspect_discovered_file(
                                adapter,
                                cutoff_ms,
                                check,
                                st,
                                &mut discovered,
                                &mut seen_physical_paths,
                            )?;
                        }
                        _ => {}
                    }
                }
                continue;
            }
            if file_type.is_dir() {
                let check = validate_path_within_resolved_root(root, &full);
                if !check.allowed {
                    let alias = entry.file_name();
                    record_path_denial(db, source_id, alias.to_str(), &check)?;
                    continue;
                }
                if let Some(resolved) = check.resolved_path {
                    match std::fs::metadata(&resolved) {
                        Ok(st) if st.is_dir() => {
                            let key = directory_visit_key(&resolved);
                            if visited_dirs.insert(key) {
                                stack.push(resolved);
                            }
                        }
                        _ => {}
                    }
                }
                continue;
            }
            if file_type.is_file() {
                let check = validate_path_within_resolved_root(root, &full);
                if !check.allowed {
                    let alias = entry.file_name();
                    record_path_denial(db, source_id, alias.to_str(), &check)?;
                    continue;
                }
                let meta = match entry.metadata() {
                    Ok(meta) => meta,
                    Err(_) => match std::fs::metadata(&full) {
                        Ok(meta) => meta,
                        Err(err) => {
                            if matches!(
                                err.kind(),
                                std::io::ErrorKind::PermissionDenied | std::io::ErrorKind::WouldBlock
                            ) {
                                record_diagnostic_issue(
                                    db,
                                    source_id,
                                    None,
                                    check.relative_path.as_deref(),
                                    None,
                                    "PERMISSION_DENIED",
                                    &format!("无法读取文件元数据 ({})", err),
                                )?;
                            }
                            continue;
                        }
                    },
                };
                inspect_discovered_file(
                    adapter,
                    cutoff_ms,
                    check,
                    meta,
                    &mut discovered,
                    &mut seen_physical_paths,
                )?;
            }
        }
    }
    discovered.sort_by(|a, b| b.mtime_ms.cmp(&a.mtime_ms));
    Ok(discovered)
}

fn insert_file_generation(
    db: &Connection,
    source_id: &str,
    file: &DiscoveredFile,
    physical_id: &str,
    generation: i64,
    overlap_isolated: i64,
) -> anyhow::Result<StoredFileRow> {
    let gen_s = generation.to_string();
    let new_id = make_stable_id("fil", &[source_id, physical_id, &gen_s]);
    db.execute(
        "INSERT INTO files
         (id, source_id, physical_id, generation, relative_path, file_alias, offset, file_size, mtime_utc, anchor_hash, anchor_offset, overlap_isolated, active, last_scanned_utc)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, 0, ?7, ?8, NULL, 0, ?9, 1, ?10)",
        params![
            new_id,
            source_id,
            physical_id,
            generation,
            file.relative_path,
            file.file_alias,
            file.size as i64,
            file.mtime_utc,
            overlap_isolated,
            now_utc()
        ],
    )?;
    Ok(StoredFileRow {
        id: new_id,
        physical_id: physical_id.to_string(),
        generation,
        relative_path: file.relative_path.clone(),
        file_alias: file.file_alias.clone(),
        offset: 0,
        file_size: file.size as i64,
        mtime_utc: Some(file.mtime_utc.clone()),
        anchor_hash: None,
    })
}

fn rotate_file_generation(
    db: &mut Connection,
    index: &mut FileIndex,
    source_id: &str,
    file: &DiscoveredFile,
    physical_id: &str,
    previous: &StoredFileRow,
    code: &str,
    message: &str,
) -> anyhow::Result<StoredFileRow> {
    let next_gen = previous.generation + 1;
    let tx = db.transaction()?;
    tx.execute("UPDATE files SET active = 0 WHERE id = ?1", params![previous.id])?;
    let created = insert_file_generation(&tx, source_id, file, physical_id, next_gen, 1)?;
    record_diagnostic_issue(
        &tx,
        source_id,
        Some(&created.id),
        Some(&file.file_alias),
        Some(0),
        code,
        message,
    )?;
    tx.commit()?;
    index.remove(previous);
    index.upsert(created.clone());
    Ok(created)
}

fn resolve_or_create_file_row(
    db: &mut Connection,
    index: &mut FileIndex,
    source_id: &str,
    file_handle: &mut File,
    file: &DiscoveredFile,
    physical_id: &str,
) -> anyhow::Result<StoredFileRow> {
    if let Some(mut row) = index.get_by_physical_id(physical_id) {
        if row.relative_path != file.relative_path || row.file_alias != file.file_alias {
            db.execute(
                "UPDATE files SET relative_path = ?1, file_alias = ?2 WHERE id = ?3",
                params![file.relative_path, file.file_alias, row.id],
            )?;
            index.remove(&row);
            row.relative_path = file.relative_path.clone();
            row.file_alias = file.file_alias.clone();
            index.upsert(row.clone());
        }
        if (file.size as i64) < row.offset {
            return rotate_file_generation(
                db,
                index,
                source_id,
                file,
                physical_id,
                &row,
                "FILE_TRUNCATED",
                &format!(
                    "文件长度 ({}) 小于已提交偏移 ({})，已建立第 {} 代并重新读取",
                    file.size,
                    row.offset,
                    row.generation + 1
                ),
            );
        }
        if row.offset > 0 {
            if let Some(anchor) = row.anchor_hash.as_ref() {
                let current_anchor = compute_end_anchor_hash(file_handle, row.offset as u64)?;
                if current_anchor.as_deref() != Some(anchor.as_str()) {
                    return rotate_file_generation(
                        db,
                        index,
                        source_id,
                        file,
                        physical_id,
                        &row,
                        "FILE_REPLACED",
                        &format!("已读末端内容锚点校验不一致，已建立第 {} 代", row.generation + 1),
                    );
                }
            }
        }
        return Ok(row);
    }
    if let Some(same_path_row) = index.get_by_relative_path(&file.relative_path) {
        return rotate_file_generation(
            db,
            index,
            source_id,
            file,
            physical_id,
            &same_path_row,
            "FILE_REPLACED",
            &format!(
                "文件物理标识变更，已从第 {} 代切换为第 {} 代并隔离重叠区间",
                same_path_row.generation,
                same_path_row.generation + 1
            ),
        );
    }
    let created = insert_file_generation(db, source_id, file, physical_id, 1, 0)?;
    index.upsert(created.clone());
    Ok(created)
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

fn file_snapshot_unchanged(file: &DiscoveredFile, row: &StoredFileRow) -> bool {
    row.file_size == file.size as i64
        && row.mtime_utc.as_deref() == Some(file.mtime_utc.as_str())
        && row.relative_path == file.relative_path
}

fn can_skip_content_read(file: &DiscoveredFile, row: &StoredFileRow) -> bool {
    if !file_snapshot_unchanged(file, row) {
        return false;
    }
    if row.offset as u64 == file.size {
        return true;
    }
    row.offset > 0 && (file.size as i64) > row.offset
}

fn persist_idle_file_metadata(
    db: &Connection,
    file: &DiscoveredFile,
    file_row: &StoredFileRow,
    file_size: u64,
    observed_utc: &str,
) -> anyhow::Result<()> {
    if file_row.file_size == file_size as i64
        && file_row.mtime_utc.as_deref() == Some(file.mtime_utc.as_str())
    {
        return Ok(());
    }
    db.execute(
        "UPDATE files SET file_size = ?1, mtime_utc = ?2, last_scanned_utc = ?3 WHERE id = ?4",
        params![file_size as i64, file.mtime_utc, observed_utc, file_row.id],
    )?;
    Ok(())
}

fn ingest_single_file(
    db: &mut Connection,
    index: &mut FileIndex,
    source_id: &str,
    adapter: &dyn AgentAdapter,
    file: &DiscoveredFile,
    purge_exclusions: &[PurgeExclusionRow],
    secret: &str,
    progress: &mut dyn FnMut(u64, u64, u64) -> bool,
    scanned_files: u64,
    bytes_so_far: &mut u64,
    errors_so_far: &mut u64,
    observed_utc: &str,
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
    let live_meta = match file_handle.metadata() {
        Ok(meta) => meta,
        Err(err) => {
            record_diagnostic_issue(
                db,
                source_id,
                None,
                Some(&file.file_alias),
                None,
                "PERMISSION_DENIED",
                &format!("无法读取文件元数据 ({})", err),
            )?;
            *errors_so_far += 1;
            return Ok((0, 0, 1, affected, false));
        }
    };
    let (live_mtime_ms, live_mtime_utc) = mtime_ms_and_utc_from_metadata(&live_meta)?;
    let mut live_file = file.clone();
    live_file.size = live_meta.len();
    live_file.mtime_ms = live_mtime_ms;
    live_file.mtime_utc = live_mtime_utc;
    let physical_id = match physical_file_id_from_handle(&file_handle, &live_file.real_path) {
        Ok(id) => id,
        Err(err) => {
            record_diagnostic_issue(
                db,
                source_id,
                None,
                Some(&live_file.relative_path),
                None,
                "PERMISSION_DENIED",
                &format!("无法读取文件物理标识 ({})", err),
            )?;
            *errors_so_far += 1;
            return Ok((0, 0, 1, affected, false));
        }
    };
    let file_row = resolve_or_create_file_row(
        db,
        index,
        source_id,
        &mut file_handle,
        &live_file,
        &physical_id,
    )?;
    if can_skip_content_read(&live_file, &file_row) {
        return Ok((0, 0, 0, affected, false));
    }
    let mut recorded_per_file_issue_codes = HashSet::new();
    let mut current_offset = file_row.offset as u64;
    let mut total_bytes_read = 0u64;
    let mut total_events = 0u64;
    let mut total_errors = 0u64;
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
            persist_idle_file_metadata(db, &live_file, &file_row, read_res.file_size, observed_utc)?;
            break;
        }
        let (events, errors, sessions, batch_end) = process_line_batch(
            db,
            source_id,
            adapter,
            &mut file_handle,
            &live_file,
            &file_row,
            &read_res.items,
            read_res.file_size,
            observed_utc,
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
    if let Some(updated) = index.get_by_physical_id(&physical_id) {
        let mut next = updated;
        next.offset = current_offset as i64;
        next.file_size = live_file.size as i64;
        next.mtime_utc = Some(live_file.mtime_utc.clone());
        index.upsert(next);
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
    let Some(resolved_input) = resolve_approved_root(&root_path) else {
        anyhow::bail!("SOURCE_DENIED:{}", source_id);
    };
    let Some(root) = resolve_approved_root(&resolved_input.root_real) else {
        anyhow::bail!("SOURCE_DENIED:{}", source_id);
    };
    let files = discover_source_files(
        db,
        source_id,
        &root,
        adapter.as_ref(),
        &scan_range_mode,
        scan_since_utc.as_deref(),
    )?;
    let purge_exclusions = load_purge_exclusions(db, source_id)?;
    let secret = load_or_create_hmac_secret(db)?;
    let mut file_index = FileIndex::load(db, source_id)?;
    let mut scanned_files = 0u64;
    let mut total_bytes_read = 0u64;
    let mut total_events = 0u64;
    let mut total_errors = 0u64;
    let mut affected = HashSet::new();
    let mut cancelled = false;
    let observed_utc = now_utc();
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
                &mut file_index,
                source_id,
                adapter.as_ref(),
                file,
                &purge_exclusions,
                &secret,
                progress,
                scanned_files,
                &mut total_bytes_read,
                &mut total_errors,
                &observed_utc,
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

#[cfg(test)]
mod tests {
    use super::scan_source;
    use crate::db;
    use rusqlite::Connection;
    use serde_json::Value;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::time::{SystemTime, UNIX_EPOCH};

    const CAPABILITIES_JSON: &str = r#"{"historyAndIncremental":"available","turnsAndRequests":"available","usageMetrics":"available","toolsAndMcp":"available","contextWindow":"partial","skillsAndFiles":"partial","notes":[]}"#;

    struct TempWorkspace {
        root: PathBuf,
        db_path: PathBuf,
    }

    impl TempWorkspace {
        fn create(prefix: &str) -> Self {
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .expect("time")
                .as_nanos();
            let root = std::env::temp_dir().join(format!("agentlens-scan-{prefix}-{nanos}"));
            fs::create_dir_all(&root).expect("temp workspace");
            let db_path = root.join("agentlens.db");
            Self { root, db_path }
        }
    }

    impl Drop for TempWorkspace {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    fn insert_source(conn: &Connection, source_id: &str, agent: &str, real_root: &Path) {
        conn.execute(
            "INSERT INTO sources
             (id, agent, root_alias, adapter_version, capabilities_json, state, scan_range_mode, scan_since_utc, created_utc)
             VALUES (?1, ?2, ?3, ?4, ?5, 'active', 'all', NULL, ?6)",
            rusqlite::params![
                source_id,
                agent,
                format!("{agent} · synthetic"),
                "cursor-v1.1.0",
                CAPABILITIES_JSON,
                "2026-12-22T00:00:00.000Z"
            ],
        )
        .expect("insert source");
        conn.execute(
            "INSERT INTO source_paths (source_id, real_root_path) VALUES (?1, ?2)",
            rusqlite::params![source_id, real_root.to_string_lossy().as_ref()],
        )
        .expect("insert source path");
    }

    fn cursor_line(session_id: &str, role: &str, text: &str, timestamp: &str) -> String {
        format!(
            "{{\"role\":\"{role}\",\"text\":\"{text}\",\"timestamp\":\"{timestamp}\",\"session_id\":\"{session_id}\"}}"
        )
    }

    fn write_cursor_transcript(path: &Path, session_id: &str, lines: &[(&str, &str, &str)]) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("parent dir");
        }
        let body = lines
            .iter()
            .map(|(role, text, timestamp)| cursor_line(session_id, role, text, timestamp))
            .collect::<Vec<_>>()
            .join("\n");
        fs::write(path, format!("{body}\n")).expect("write transcript");
    }

    fn scan(conn: &mut Connection, source_id: &str) -> Value {
        scan_source(conn, source_id, false, &mut |_a, _b, _c| true).expect("scan")
    }

    fn json_u64(value: &Value, key: &str) -> u64 {
        value.get(key).and_then(Value::as_u64).unwrap_or(0)
    }

    fn count_events(conn: &Connection, source_id: &str) -> i64 {
        conn.query_row(
            "SELECT COUNT(*) FROM events WHERE source_id = ?1",
            [source_id],
            |row| row.get(0),
        )
        .expect("count events")
    }

    fn active_generation(conn: &Connection, source_id: &str, relative_path: &str) -> i64 {
        conn.query_row(
            "SELECT generation FROM files WHERE source_id = ?1 AND relative_path = ?2 AND active = 1",
            rusqlite::params![source_id, relative_path],
            |row| row.get(0),
        )
        .expect("generation")
    }

    fn issue_count(conn: &Connection, source_id: &str, code: &str) -> i64 {
        conn.query_row(
            "SELECT COUNT(*) FROM issues WHERE source_id = ?1 AND code = ?2",
            rusqlite::params![source_id, code],
            |row| row.get(0),
        )
        .expect("issue count")
    }

    #[test]
    fn unchanged_rescan_reads_zero_bytes_and_keeps_event_count() {
        let ws = TempWorkspace::create("unchanged");
        let cursor_root = ws.root.join("cursor");
        for index in 0..24 {
            let path = cursor_root
                .join(format!("proj{index}"))
                .join("agent-transcripts")
                .join(format!("t{index}.jsonl"));
            write_cursor_transcript(
                &path,
                &format!("ses_unchanged_{index}"),
                &[
                    ("user", "hello", "2026-12-22T10:00:00.000Z"),
                    ("assistant", "world", "2026-12-22T10:00:01.000Z"),
                ],
            );
        }
        let mut conn = db::open(&ws.db_path).expect("open db");
        let source_id = "src_scan_unchanged";
        insert_source(&conn, source_id, "cursor", &cursor_root);
        let first = scan(&mut conn, source_id);
        assert!(json_u64(&first, "bytesRead") > 0);
        let events_after_first = count_events(&conn, source_id);
        assert!(events_after_first >= 24);
        let second = scan(&mut conn, source_id);
        assert_eq!(json_u64(&second, "bytesRead"), 0);
        assert_eq!(json_u64(&second, "eventsIngested"), 0);
        assert_eq!(count_events(&conn, source_id), events_after_first);
        assert_eq!(json_u64(&second, "scannedFiles"), 24);
    }

    #[test]
    fn append_only_reads_new_bytes_once() {
        let ws = TempWorkspace::create("append");
        let cursor_root = ws.root.join("cursor");
        let path = cursor_root
            .join("projA")
            .join("agent-transcripts")
            .join("append.jsonl");
        write_cursor_transcript(
            &path,
            "ses_append",
            &[("user", "first", "2026-12-22T10:00:00.000Z")],
        );
        let mut conn = db::open(&ws.db_path).expect("open db");
        let source_id = "src_scan_append";
        insert_source(&conn, source_id, "cursor", &cursor_root);
        scan(&mut conn, source_id);
        let events_after_first = count_events(&conn, source_id);
        let mut existing = fs::read_to_string(&path).expect("read transcript");
        existing.push_str(&cursor_line(
            "ses_append",
            "assistant",
            "second",
            "2026-12-22T10:00:02.000Z",
        ));
        existing.push('\n');
        fs::write(&path, existing).expect("append transcript");
        let second = scan(&mut conn, source_id);
        assert!(json_u64(&second, "bytesRead") > 0);
        assert!(count_events(&conn, source_id) > events_after_first);
        let events_after_append = count_events(&conn, source_id);
        let third = scan(&mut conn, source_id);
        assert_eq!(json_u64(&third, "bytesRead"), 0);
        assert_eq!(count_events(&conn, source_id), events_after_append);
    }

    #[test]
    fn truncation_creates_new_generation() {
        let ws = TempWorkspace::create("truncate");
        let cursor_root = ws.root.join("cursor");
        let path = cursor_root
            .join("projT")
            .join("agent-transcripts")
            .join("truncate.jsonl");
        write_cursor_transcript(
            &path,
            "ses_truncate",
            &[
                ("user", "keep-me-long-enough", "2026-12-22T10:00:00.000Z"),
                ("assistant", "drop-this-line-too", "2026-12-22T10:00:01.000Z"),
            ],
        );
        let mut conn = db::open(&ws.db_path).expect("open db");
        let source_id = "src_scan_truncate";
        insert_source(&conn, source_id, "cursor", &cursor_root);
        scan(&mut conn, source_id);
        write_cursor_transcript(
            &path,
            "ses_truncate",
            &[("user", "short", "2026-12-22T10:00:03.000Z")],
        );
        scan(&mut conn, source_id);
        assert_eq!(
            active_generation(&conn, source_id, "projT/agent-transcripts/truncate.jsonl"),
            2
        );
        assert!(issue_count(&conn, source_id, "FILE_TRUNCATED") >= 1);
    }

    #[test]
    fn same_length_replace_detects_anchor_mismatch() {
        let ws = TempWorkspace::create("replace");
        let cursor_root = ws.root.join("cursor");
        let path = cursor_root
            .join("projR")
            .join("agent-transcripts")
            .join("replace.jsonl");
        let original = format!(
            "{}\n",
            cursor_line("ses_replace", "user", "original-bytes", "2026-12-22T10:00:00.000Z")
        );
        fs::create_dir_all(path.parent().unwrap()).expect("parent");
        fs::write(&path, &original).expect("write original");
        let mut conn = db::open(&ws.db_path).expect("open db");
        let source_id = "src_scan_replace";
        insert_source(&conn, source_id, "cursor", &cursor_root);
        scan(&mut conn, source_id);
        let replacement_line = cursor_line("ses_replace", "user", "replaced-bytes", "2026-12-22T10:00:00.000Z");
        let mut replacement = replacement_line;
        if replacement.len() < original.len() - 1 {
            replacement.push_str(&"x".repeat(original.len() - 1 - replacement.len()));
        }
        replacement.truncate(original.len() - 1);
        replacement.push('\n');
        assert_eq!(replacement.len(), original.len());
        fs::write(&path, replacement).expect("write replacement");
        scan(&mut conn, source_id);
        assert_eq!(
            active_generation(&conn, source_id, "projR/agent-transcripts/replace.jsonl"),
            2
        );
        assert!(issue_count(&conn, source_id, "FILE_REPLACED") >= 1);
    }

    #[test]
    fn nested_relative_paths_are_stored_and_outside_files_are_ignored() {
        let ws = TempWorkspace::create("paths");
        let cursor_root = ws.root.join("cursor");
        let inside = cursor_root
            .join("projP")
            .join("agent-transcripts")
            .join("nested.jsonl");
        write_cursor_transcript(
            &inside,
            "ses_nested",
            &[("user", "inside", "2026-12-22T10:00:00.000Z")],
        );
        let outside = ws.root.join("outside").join("secret.jsonl");
        write_cursor_transcript(
            &outside,
            "ses_outside",
            &[("user", "MUST_NEVER_BE_READ", "2026-12-22T10:00:00.000Z")],
        );
        let mut conn = db::open(&ws.db_path).expect("open db");
        let source_id = "src_scan_paths";
        insert_source(&conn, source_id, "cursor", &cursor_root);
        scan(&mut conn, source_id);
        let stored_path: String = conn
            .query_row(
                "SELECT relative_path FROM files WHERE source_id = ?1 AND active = 1",
                [source_id],
                |row| row.get(0),
            )
            .expect("relative path");
        assert_eq!(stored_path, "projP/agent-transcripts/nested.jsonl");
        let leaked: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sessions WHERE source_id = ?1 AND external_id = ?2",
                rusqlite::params![source_id, "ses_outside"],
                |row| row.get(0),
            )
            .expect("leaked sessions");
        assert_eq!(leaked, 0);
        let file_count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM files WHERE source_id = ?1 AND active = 1",
                [source_id],
                |row| row.get(0),
            )
            .expect("file count");
        assert_eq!(file_count, 1);
        let escaped = cursor_root.join("escape.jsonl");
        let linked = create_file_symlink(&outside, &escaped);
        if linked {
            scan(&mut conn, source_id);
            let leaked_after_link: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM sessions WHERE source_id = ?1 AND external_id = ?2",
                    rusqlite::params![source_id, "ses_outside"],
                    |row| row.get(0),
                )
                .expect("leaked sessions after symlink");
            assert_eq!(leaked_after_link, 0);
            assert!(issue_count(&conn, source_id, "SYMLINK_BLOCKED") >= 1);
        }
    }

    fn create_file_symlink(target: &Path, link: &Path) -> bool {
        #[cfg(windows)]
        {
            std::os::windows::fs::symlink_file(target, link).is_ok()
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(target, link).is_ok()
        }
        #[cfg(not(any(windows, unix)))]
        {
            let _ = (target, link);
            false
        }
    }

    fn create_dir_link(target: &Path, link: &Path) -> bool {
        #[cfg(windows)]
        {
            if std::os::windows::fs::symlink_dir(target, link).is_ok() {
                return true;
            }
            std::process::Command::new("cmd")
                .args([
                    "/C",
                    "mklink",
                    "/J",
                    &link.to_string_lossy(),
                    &target.to_string_lossy(),
                ])
                .output()
                .map(|output| output.status.success())
                .unwrap_or(false)
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(target, link).is_ok()
        }
        #[cfg(not(any(windows, unix)))]
        {
            let _ = (target, link);
            false
        }
    }

    #[test]
    fn external_directory_link_is_blocked_and_outside_files_are_ignored() {
        let ws = TempWorkspace::create("extdir");
        let cursor_root = ws.root.join("cursor");
        let inside = cursor_root
            .join("projD")
            .join("agent-transcripts")
            .join("inside.jsonl");
        write_cursor_transcript(
            &inside,
            "ses_inside_dir",
            &[("user", "inside", "2026-12-22T10:00:00.000Z")],
        );
        let outside_dir = ws.root.join("outside-dir");
        let outside = outside_dir
            .join("agent-transcripts")
            .join("secret.jsonl");
        write_cursor_transcript(
            &outside,
            "ses_outside_dir",
            &[("user", "MUST_NEVER_BE_READ", "2026-12-22T10:00:00.000Z")],
        );
        let linked_dir = cursor_root.join("escape-dir");
        if !create_dir_link(&outside_dir, &linked_dir) {
            return;
        }
        let mut conn = db::open(&ws.db_path).expect("open db");
        let source_id = "src_scan_extdir";
        insert_source(&conn, source_id, "cursor", &cursor_root);
        scan(&mut conn, source_id);
        let leaked: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sessions WHERE source_id = ?1 AND external_id = ?2",
                rusqlite::params![source_id, "ses_outside_dir"],
                |row| row.get(0),
            )
            .expect("leaked sessions");
        assert_eq!(leaked, 0);
        let stored_path: String = conn
            .query_row(
                "SELECT relative_path FROM files WHERE source_id = ?1 AND active = 1",
                [source_id],
                |row| row.get(0),
            )
            .expect("relative path");
        assert_eq!(stored_path, "projD/agent-transcripts/inside.jsonl");
        assert!(issue_count(&conn, source_id, "SYMLINK_BLOCKED") >= 1);
    }

    #[test]
    fn internal_directory_link_cycle_does_not_reingest() {
        let ws = TempWorkspace::create("dircycle");
        let cursor_root = ws.root.join("cursor");
        let inside = cursor_root
            .join("projC")
            .join("agent-transcripts")
            .join("cycle.jsonl");
        write_cursor_transcript(
            &inside,
            "ses_cycle",
            &[("user", "cycle", "2026-12-22T10:00:00.000Z")],
        );
        let loop_link = cursor_root.join("loop-back");
        if !create_dir_link(&cursor_root, &loop_link) {
            return;
        }
        let mut conn = db::open(&ws.db_path).expect("open db");
        let source_id = "src_scan_dircycle";
        insert_source(&conn, source_id, "cursor", &cursor_root);
        let result = scan(&mut conn, source_id);
        assert_eq!(json_u64(&result, "scannedFiles"), 1);
        let file_count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM files WHERE source_id = ?1 AND active = 1",
                [source_id],
                |row| row.get(0),
            )
            .expect("file count");
        assert_eq!(file_count, 1);
    }

    #[test]
    fn missing_source_path_is_denied() {
        let ws = TempWorkspace::create("denied");
        let mut conn = db::open(&ws.db_path).expect("open db");
        conn.execute(
            "INSERT INTO sources
             (id, agent, root_alias, adapter_version, capabilities_json, state, scan_range_mode, scan_since_utc, created_utc)
             VALUES (?1, 'cursor', 'CURSOR · denied', 'cursor-v1.1.0', ?2, 'active', 'all', NULL, ?3)",
            rusqlite::params!["src_scan_denied", CAPABILITIES_JSON, "2026-12-22T00:00:00.000Z"],
        )
        .expect("insert source");
        let err = scan_source(&mut conn, "src_scan_denied", false, &mut |_a, _b, _c| true)
            .expect_err("denied");
        assert!(err.to_string().contains("SOURCE_DENIED"));
    }
}

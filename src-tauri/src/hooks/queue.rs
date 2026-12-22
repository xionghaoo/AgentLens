use super::paths::HookPaths;
use anyhow::Result;
use chrono::{Duration, SecondsFormat, Utc};
use serde_json::{json, Value};
use std::fs::{self, File};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;
use uuid::Uuid;

pub const MAX_QUEUE_BYTES: u64 = 50 * 1024 * 1024;
pub const MAX_QUEUE_AGE_HOURS: i64 = 24;
pub const MAX_STDIN_BYTES: usize = 1024 * 1024;
pub const MAX_EVENT_FILE_BYTES: usize = 64 * 1024;

#[derive(Clone, Copy, Debug)]
pub struct QueueLimits {
    pub max_bytes: u64,
    pub max_age_hours: i64,
}

struct QueueFile {
    path: PathBuf,
    size: u64,
    modified: SystemTime,
}

static TEST_LIMITS: Mutex<Option<QueueLimits>> = Mutex::new(None);

pub fn current_limits() -> QueueLimits {
    if let Ok(guard) = TEST_LIMITS.lock() {
        if let Some(limits) = *guard {
            return limits;
        }
    }
    QueueLimits {
        max_bytes: MAX_QUEUE_BYTES,
        max_age_hours: MAX_QUEUE_AGE_HOURS,
    }
}

pub fn ensure_queue_dirs(paths: &HookPaths) -> Result<()> {
    ensure_plain_dir(&paths.hooks_dir, false)?;
    ensure_plain_dir(&paths.queue_dir, true)?;
    ensure_plain_dir(&paths.gap_dir, true)?;
    Ok(())
}

pub fn enqueue_event(paths: &HookPaths, payload: &Value) -> Result<PathBuf> {
    ensure_queue_dirs(paths)?;
    let bytes = serde_json::to_vec(payload)?;
    if bytes.len() > MAX_EVENT_FILE_BYTES {
        record_gap(paths, "event_too_large", 1, bytes.len() as u64)?;
        anyhow::bail!("event_too_large");
    }
    let file_name = format!(
        "{}_{}.json",
        Utc::now().timestamp_millis(),
        Uuid::new_v4()
    );
    let dest = paths.queue_dir.join(&file_name);
    atomic_write(&dest, &bytes)?;
    enforce_limits(paths)?;
    Ok(dest)
}

pub fn atomic_write(dest: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = dest.with_extension(format!("tmp.{}", Uuid::new_v4()));
    {
        let mut file = File::options().write(true).create_new(true).open(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
    }
    fs::rename(&tmp, dest)?;
    Ok(())
}

pub fn list_queue_files(queue_dir: &Path) -> Vec<PathBuf> {
    list_json_files(queue_dir)
}

pub fn queue_stats(paths: &HookPaths) -> (usize, u64) {
    let files = collect_queue_files(&paths.queue_dir);
    let bytes = files.iter().fold(0_u64, |total, file| total.saturating_add(file.size));
    (files.len(), bytes)
}

pub fn enforce_limits(paths: &HookPaths) -> Result<()> {
    ensure_queue_dirs(paths)?;
    let limits = current_limits();
    let cutoff = Utc::now() - Duration::hours(limits.max_age_hours);
    let mut remaining = Vec::new();
    let mut total = 0_u64;
    let mut expired_count = 0_u64;
    let mut expired_bytes = 0_u64;
    for file in collect_queue_files(&paths.queue_dir) {
        if file_is_older_than(file.modified, cutoff) {
            match remove_queue_file(&file.path) {
                RemoveOutcome::Removed => {
                    expired_count += 1;
                    expired_bytes = expired_bytes.saturating_add(file.size);
                }
                RemoveOutcome::Missing => {}
                RemoveOutcome::Failed => {
                    total = total.saturating_add(file.size);
                    remaining.push(file);
                }
            }
            continue;
        }
        total = total.saturating_add(file.size);
        remaining.push(file);
    }
    if expired_count > 0 {
        record_gap(paths, "expired", expired_count, expired_bytes)?;
    }
    if total <= limits.max_bytes {
        return Ok(());
    }
    remaining.sort_by(|left, right| left.path.cmp(&right.path));
    let mut dropped_count = 0_u64;
    let mut dropped_bytes = 0_u64;
    let mut index = 0_usize;
    while total > limits.max_bytes && index < remaining.len() {
        let file = &remaining[index];
        index += 1;
        match remove_queue_file(&file.path) {
            RemoveOutcome::Removed => {
                dropped_count += 1;
                dropped_bytes = dropped_bytes.saturating_add(file.size);
                total = total.saturating_sub(file.size);
            }
            RemoveOutcome::Missing => {
                total = total.saturating_sub(file.size);
            }
            RemoveOutcome::Failed => break,
        }
    }
    if dropped_count > 0 {
        record_gap(paths, "queue_full", dropped_count, dropped_bytes)?;
    }
    Ok(())
}

pub fn record_gap(paths: &HookPaths, reason: &str, dropped_count: u64, dropped_bytes: u64) -> Result<()> {
    ensure_queue_dirs(paths)?;
    let payload = json!({
        "id": Uuid::new_v4().to_string(),
        "reason": reason,
        "dropped_count": dropped_count,
        "dropped_bytes": dropped_bytes,
        "recorded_utc": Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)
    });
    let dest = paths.gap_dir.join(format!("{}.json", Uuid::new_v4()));
    atomic_write(&dest, &serde_json::to_vec(&payload)?)?;
    Ok(())
}

pub fn list_gap_files(gap_dir: &Path) -> Vec<PathBuf> {
    list_json_files(gap_dir)
}

#[cfg(test)]
pub fn set_test_limits(limits: Option<QueueLimits>) {
    if let Ok(mut guard) = TEST_LIMITS.lock() {
        *guard = limits;
    }
}

#[cfg(test)]
pub fn set_file_mtime_hours_ago(path: &Path, hours_ago: i64) -> Result<()> {
    let target = SystemTime::now()
        .checked_sub(std::time::Duration::from_secs((hours_ago.max(0) as u64) * 3600))
        .unwrap_or(SystemTime::UNIX_EPOCH);
    let file = File::options().write(true).open(path)?;
    file.set_modified(target)?;
    Ok(())
}

enum RemoveOutcome {
    Removed,
    Missing,
    Failed,
}

fn ensure_plain_dir(path: &Path, private_app_dir: bool) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            reject_symlink_or_non_dir(path, &meta)?;
            Ok(())
        }
        Err(err) if err.kind() == ErrorKind::NotFound => create_plain_dir(path, private_app_dir),
        Err(err) => Err(err.into()),
    }
}

fn create_plain_dir(path: &Path, private_app_dir: bool) -> Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
            reject_if_symlink_dir(parent)?;
        }
    }
    match create_dir_once(path, private_app_dir) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == ErrorKind::AlreadyExists => {
            let meta = fs::symlink_metadata(path)?;
            reject_symlink_or_non_dir(path, &meta)?;
            Ok(())
        }
        Err(err) => Err(err.into()),
    }
}

fn create_dir_once(path: &Path, private_app_dir: bool) -> std::io::Result<()> {
    #[cfg(target_os = "macos")]
    {
        if private_app_dir {
            use std::os::unix::fs::DirBuilderExt;
            return fs::DirBuilder::new().mode(0o700).create(path);
        }
    }
    let _ = private_app_dir;
    fs::create_dir(path)
}

fn reject_if_symlink_dir(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) => reject_symlink_or_non_dir(path, &meta),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err.into()),
    }
}

fn reject_symlink_or_non_dir(path: &Path, meta: &fs::Metadata) -> Result<()> {
    if meta.file_type().is_symlink() {
        anyhow::bail!("refusing to follow symlink: {}", path.display());
    }
    if !meta.is_dir() {
        anyhow::bail!("path is not a directory: {}", path.display());
    }
    Ok(())
}

fn list_json_files(dir: &Path) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = collect_queue_files(dir)
        .into_iter()
        .map(|file| file.path)
        .collect();
    files.sort();
    files
}

fn collect_queue_files(dir: &Path) -> Vec<QueueFile> {
    let mut files = Vec::new();
    if !is_plain_dir(dir) {
        return files;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return files;
    };
    for entry in entries.flatten() {
        if let Some(file) = queue_file_from_entry(entry) {
            files.push(file);
        }
    }
    files
}

fn queue_file_from_entry(entry: fs::DirEntry) -> Option<QueueFile> {
    let file_type = entry.file_type().ok()?;
    if file_type.is_symlink() || !file_type.is_file() {
        return None;
    }
    let path = entry.path();
    if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
        return None;
    }
    let meta = entry.metadata().ok()?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return None;
    }
    Some(QueueFile {
        path,
        size: meta.len(),
        modified: meta.modified().unwrap_or(SystemTime::UNIX_EPOCH),
    })
}

fn is_plain_dir(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .map(|meta| meta.is_dir() && !meta.file_type().is_symlink())
        .unwrap_or(false)
}

fn file_is_older_than(modified: SystemTime, cutoff: chrono::DateTime<Utc>) -> bool {
    let datetime: chrono::DateTime<Utc> = modified.into();
    datetime < cutoff
}

fn remove_queue_file(path: &Path) -> RemoveOutcome {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() || !meta.is_file() => RemoveOutcome::Failed,
        Ok(_) => match fs::remove_file(path) {
            Ok(()) => RemoveOutcome::Removed,
            Err(err) if err.kind() == ErrorKind::NotFound => RemoveOutcome::Missing,
            Err(_) => RemoveOutcome::Failed,
        },
        Err(err) if err.kind() == ErrorKind::NotFound => RemoveOutcome::Missing,
        Err(_) => RemoveOutcome::Failed,
    }
}

mod antigravity;
mod codex;
mod codex_reconciliation;
mod codex_thread;
mod contract;
mod crypto;
mod cursor;
mod line_reader;
mod normalizer;
mod path_guard;
mod scanner;

/// Incremental three-client JSONL scan, parse, normalize, and persist.
/// `progress(scanned_files, bytes_read, error_count)` returning `false` cancels the job.
/// Returns a camelCase `ScanSummary` matching the original Electron response.
pub fn scan(
    db: &mut rusqlite::Connection,
    source_id: &str,
    rebuild: bool,
    progress: &mut dyn FnMut(u64, u64, u64) -> bool,
) -> anyhow::Result<serde_json::Value> {
    scanner::scan_source(db, source_id, rebuild, progress)
}

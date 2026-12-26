use super::{
    local_today_key, parse_filter_value, parse_overview_filter, resolve_timezone,
};
use anyhow::Result;
use rusqlite::{Connection, OpenFlags};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

const MAX_CACHE_ENTRIES: usize = 24;
const MAX_CACHE_BYTES: usize = 32 * 1024 * 1024;
const MAX_OBSERVERS: usize = 8;
const OBSERVER_BUSY_TIMEOUT_MS: u64 = 100;

static QUERY_CACHE: OnceLock<Mutex<QueryCache>> = OnceLock::new();

fn query_cache() -> &'static Mutex<QueryCache> {
    QUERY_CACHE.get_or_init(|| Mutex::new(QueryCache::new()))
}

struct QueryCache {
    entries: Vec<CacheEntry>,
    observers: HashMap<String, ObserverState>,
    next_observer_generation: u64,
    observer_use_clock: u64,
}

struct CacheEntry {
    command: String,
    path: String,
    identity: String,
    params_key: String,
    timezone: String,
    today: String,
    observer_generation: u64,
    data_version: i64,
    value: Value,
    approx_bytes: usize,
}

struct ObserverState {
    path: String,
    identity: String,
    generation: u64,
    conn: Connection,
    last_used: u64,
}

struct CacheLookupKey {
    command: String,
    path: String,
    identity: String,
    params_key: String,
    timezone: String,
    today: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct ObserverToken {
    generation: u64,
    data_version: i64,
}

impl QueryCache {
    fn new() -> Self {
        Self {
            entries: Vec::new(),
            observers: HashMap::new(),
            next_observer_generation: 1,
            observer_use_clock: 0,
        }
    }
}

pub(super) fn run_cached(
    db: &Connection,
    command: &str,
    payload: &Value,
    compute: fn(&Connection, &Value) -> Result<Value>,
) -> Result<Value> {
    let Some(prepared) = prepare_cache_lookup(db, command, payload) else {
        return compute(db, payload);
    };
    if let Some(cached) = lookup_cached_value(&prepared) {
        return Ok(refresh_cached_overview(command, cached));
    }
    let token_before = snapshot_observer_token(&prepared.lookup);
    let value = compute(db, payload)?;
    let token_after = snapshot_observer_token(&prepared.lookup);
    if token_before.is_some() && token_before == token_after {
        store_cached_value(&prepared, token_after.expect("observer token"), &value);
    } else {
        invalidate_identity(&prepared.lookup.identity);
    }
    Ok(value)
}

struct PreparedLookup {
    lookup: CacheLookupKey,
}

fn prepare_cache_lookup(
    db: &Connection,
    command: &str,
    payload: &Value,
) -> Option<PreparedLookup> {
    if !db.is_autocommit() {
        return None;
    }
    let raw_path = db.path()?;
    if is_memory_database_path(raw_path) {
        return None;
    }
    let path = normalize_database_path(raw_path);
    let identity = physical_file_identity(Path::new(&path))?;
    let timezone = resolve_query_timezone(command, payload);
    let today = local_today_key(&timezone);
    let params_key = canonical_payload_key(payload);
    Some(PreparedLookup {
        lookup: CacheLookupKey {
            command: command.to_string(),
            path,
            identity,
            params_key,
            timezone,
            today,
        },
    })
}

fn lookup_cached_value(prepared: &PreparedLookup) -> Option<Value> {
    let mut cache = query_cache().lock().ok()?;
    let current_token = match ensure_observer(&mut cache, &prepared.lookup) {
        Some(token) => token,
        None => {
            drop_identity_locked(&mut cache, &prepared.lookup.identity);
            return None;
        }
    };
    if observer_identity_changed(&cache, &prepared.lookup) {
        drop_identity_locked(&mut cache, &prepared.lookup.identity);
        return None;
    }
    let position = cache.entries.iter().position(|entry| {
        entry_matches(entry, &prepared.lookup)
            && entry.observer_generation == current_token.generation
            && entry.data_version == current_token.data_version
    })?;
    let entry = cache.entries.remove(position);
    let value = entry.value.clone();
    cache.entries.push(entry);
    Some(value)
}

fn store_cached_value(prepared: &PreparedLookup, token: ObserverToken, value: &Value) {
    let Ok(mut cache) = query_cache().lock() else {
        return;
    };
    let Some(current_token) = current_observer_token(&mut cache, &prepared.lookup) else {
        drop_identity_locked(&mut cache, &prepared.lookup.identity);
        return;
    };
    if current_token != token {
        drop_identity_locked(&mut cache, &prepared.lookup.identity);
        return;
    }
    cache.entries.retain(|entry| !entry_matches(entry, &prepared.lookup));
    let approx_bytes = estimate_value_bytes(value);
    if approx_bytes > MAX_CACHE_BYTES {
        return;
    }
    cache.entries.push(CacheEntry {
        command: prepared.lookup.command.clone(),
        path: prepared.lookup.path.clone(),
        identity: prepared.lookup.identity.clone(),
        params_key: prepared.lookup.params_key.clone(),
        timezone: prepared.lookup.timezone.clone(),
        today: prepared.lookup.today.clone(),
        observer_generation: token.generation,
        data_version: token.data_version,
        value: value.clone(),
        approx_bytes,
    });
    evict_overflow_locked(&mut cache);
}

fn refresh_cached_overview(command: &str, mut value: Value) -> Value {
    if command != "query_overview" {
        return value;
    }
    if let Some(object) = value.as_object_mut() {
        object.insert(
            "generatedAtUtc".to_string(),
            json!(chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)),
        );
    }
    value
}

fn resolve_query_timezone(command: &str, payload: &Value) -> String {
    let filter = if command == "query_overview" {
        parse_overview_filter(payload)
    } else {
        parse_filter_value(payload.get("filter").unwrap_or(&Value::Null))
    };
    resolve_timezone(filter.timezone.as_deref())
}

fn canonical_payload_key(payload: &Value) -> String {
    serde_json::to_string(payload).unwrap_or_else(|_| payload.to_string())
}

fn is_memory_database_path(path: &str) -> bool {
    let trimmed = path.trim();
    trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case(":memory:")
        || trimmed.contains("mode=memory")
}

fn normalize_database_path(path: &str) -> String {
    let path_buf = PathBuf::from(path);
    std::fs::canonicalize(&path_buf)
        .unwrap_or(path_buf)
        .to_string_lossy()
        .into_owned()
}

fn physical_file_identity(path: &Path) -> Option<String> {
    #[cfg(windows)]
    {
        use std::fs::File;
        let file = File::open(path).ok()?;
        physical_file_id_from_handle(&file, path).ok()
    }
    #[cfg(not(windows))]
    {
        unix_physical_file_identity(path)
    }
}

#[cfg(windows)]
fn physical_file_id_from_handle(file: &std::fs::File, path: &Path) -> Result<String> {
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
    let ok = unsafe {
        GetFileInformationByHandle(file.as_raw_handle() as *mut std::ffi::c_void, &mut info)
    };
    if ok == 0 {
        anyhow::bail!("GetFileInformationByHandle failed for {}", path.display());
    }
    let ino = ((info.file_index_high as u64) << 32) | (info.file_index_low as u64);
    Ok(format!("{}:{}", info.volume_serial_number, ino))
}

#[cfg(not(windows))]
fn unix_physical_file_identity(path: &Path) -> Option<String> {
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::metadata(path).ok()?;
    Some(format!("{}:{}", meta.dev(), meta.ino()))
}

fn ensure_observer(cache: &mut QueryCache, lookup: &CacheLookupKey) -> Option<ObserverToken> {
    drop_stale_path_identity_locked(cache, lookup);
    let observer_key = observer_map_key(&lookup.path, &lookup.identity);
    let needs_reopen = match cache.observers.get(&observer_key) {
        Some(observer) => observer.path != lookup.path || observer.identity != lookup.identity,
        None => true,
    };
    if needs_reopen {
        if cache.observers.contains_key(&observer_key) {
            drop_observer_locked(cache, &observer_key);
        }
        evict_observers_for_insert_locked(cache, &observer_key);
        let conn = open_observer_connection(&lookup.path)?;
        let generation = next_observer_generation(cache);
        cache.observers.insert(
            observer_key.clone(),
            ObserverState {
                path: lookup.path.clone(),
                identity: lookup.identity.clone(),
                generation,
                conn,
                last_used: 0,
            },
        );
        drop_identity_entries_locked(cache, &lookup.identity);
    }
    current_observer_token(cache, lookup)
}

fn current_observer_token(cache: &mut QueryCache, lookup: &CacheLookupKey) -> Option<ObserverToken> {
    let observer_key = observer_map_key(&lookup.path, &lookup.identity);
    let last_used = next_observer_use_clock(cache);
    let observer = cache.observers.get_mut(&observer_key)?;
    if observer.path != lookup.path || observer.identity != lookup.identity {
        return None;
    }
    observer.last_used = last_used;
    let data_version = read_data_version(&observer.conn)?;
    Some(ObserverToken {
        generation: observer.generation,
        data_version,
    })
}

fn snapshot_observer_token(lookup: &CacheLookupKey) -> Option<ObserverToken> {
    let mut cache = query_cache().lock().ok()?;
    current_observer_token(&mut cache, lookup)
}

fn open_observer_connection(path: &str) -> Option<Connection> {
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .ok()?;
    conn.busy_timeout(std::time::Duration::from_millis(OBSERVER_BUSY_TIMEOUT_MS))
        .ok()?;
    conn.execute_batch("PRAGMA query_only = ON;").ok()?;
    Some(conn)
}

fn read_data_version(conn: &Connection) -> Option<i64> {
    conn.query_row("PRAGMA data_version", [], |row| row.get(0)).ok()
}

fn observer_identity_changed(cache: &QueryCache, lookup: &CacheLookupKey) -> bool {
    cache.entries.iter().any(|entry| {
        entry.path == lookup.path && entry.identity != lookup.identity
    })
}

fn entry_matches(entry: &CacheEntry, lookup: &CacheLookupKey) -> bool {
    entry.command == lookup.command
        && entry.path == lookup.path
        && entry.identity == lookup.identity
        && entry.params_key == lookup.params_key
        && entry.timezone == lookup.timezone
        && entry.today == lookup.today
}

fn invalidate_identity(identity: &str) {
    if let Ok(mut cache) = query_cache().lock() {
        drop_identity_locked(&mut cache, identity);
    }
}

fn drop_identity_locked(cache: &mut QueryCache, identity: &str) {
    cache.entries.retain(|entry| entry.identity != identity);
    cache.observers.retain(|_, observer| observer.identity != identity);
}

fn drop_identity_entries_locked(cache: &mut QueryCache, identity: &str) {
    cache.entries.retain(|entry| entry.identity != identity);
}

fn drop_stale_path_identity_locked(cache: &mut QueryCache, lookup: &CacheLookupKey) {
    cache.entries.retain(|entry| entry.path != lookup.path || entry.identity == lookup.identity);
    let stale_keys: Vec<String> = cache
        .observers
        .iter()
        .filter(|(_, observer)| observer.path == lookup.path && observer.identity != lookup.identity)
        .map(|(key, _)| key.clone())
        .collect();
    for key in stale_keys {
        drop_observer_locked(cache, &key);
    }
}

fn drop_observer_locked(cache: &mut QueryCache, observer_key: &str) {
    if let Some(observer) = cache.observers.remove(observer_key) {
        cache.entries.retain(|entry| {
            entry.path != observer.path || entry.identity != observer.identity
        });
    }
}

fn evict_observers_for_insert_locked(cache: &mut QueryCache, incoming_key: &str) {
    while cache.observers.len() >= MAX_OBSERVERS {
        let Some(evict_key) = lru_observer_key(cache, incoming_key) else {
            break;
        };
        drop_observer_locked(cache, &evict_key);
    }
}

fn lru_observer_key(cache: &QueryCache, incoming_key: &str) -> Option<String> {
    cache
        .observers
        .iter()
        .filter(|(key, _)| key.as_str() != incoming_key)
        .min_by_key(|(_, observer)| observer.last_used)
        .map(|(key, _)| key.clone())
}

fn next_observer_generation(cache: &mut QueryCache) -> u64 {
    let generation = cache.next_observer_generation;
    cache.next_observer_generation = cache.next_observer_generation.saturating_add(1);
    generation
}

fn next_observer_use_clock(cache: &mut QueryCache) -> u64 {
    cache.observer_use_clock = cache.observer_use_clock.saturating_add(1);
    cache.observer_use_clock
}

fn evict_overflow_locked(cache: &mut QueryCache) {
    while cache.entries.len() > MAX_CACHE_ENTRIES || cache_bytes(cache) > MAX_CACHE_BYTES {
        if cache.entries.is_empty() {
            break;
        }
        cache.entries.remove(0);
    }
}

fn cache_bytes(cache: &QueryCache) -> usize {
    cache.entries.iter().map(|entry| entry.approx_bytes).sum()
}

fn estimate_value_bytes(value: &Value) -> usize {
    serde_json::to_vec(value).map(|bytes| bytes.len()).unwrap_or(0)
}

fn observer_map_key(path: &str, identity: &str) -> String {
    format!("{path}|{identity}")
}

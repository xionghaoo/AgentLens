#![cfg(feature = "qa-hook")]

use rusqlite::Connection;
use serde_json::Value;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Instant;
use uuid::Uuid;

const HOOK_PROCESS_COUNT: usize = 1000;
const HOOK_P95_BUDGET_MS: f64 = 100.0;
const HOOK_TEST_ROOT_ENV: &str = "AGENTLENS_HOOK_TEST_ROOT";
const SENSITIVE_SENTINELS: &[&str] = &[
    "SENSITIVE_PROMPT_SENTINEL",
    "SENSITIVE_COMMAND_SENTINEL",
    "SENSITIVE_OUTPUT_SENTINEL",
    "sentinel.user@example.com",
    "sk-SENSITIVE_API_KEY_SENTINEL",
    "Bearer SENSITIVE_TOKEN_SENTINEL",
    "SENSITIVE_REASONING_SENTINEL",
];
const ALLOWED_FIELD_KEYS: &[&str] = &[
    "hook_event_name",
    "hookEventName",
    "event",
    "event_name",
    "eventName",
    "conversation_id",
    "conversationId",
    "session_id",
    "sessionId",
    "generation_id",
    "generationId",
    "rootConversationId",
    "root_conversation_id",
    "tool_name",
    "toolName",
    "tool",
    "tool_call_id",
    "toolCallId",
    "call_id",
    "callId",
    "timestamp",
    "occurred_at",
    "occurredAt",
    "created_at",
    "createdAt",
    "duration_ms",
    "durationMs",
    "status",
    "model",
    "invocationNum",
    "invocation_num",
    "step_index",
    "stepIndex",
    "is_error",
    "isError",
];
const ALLOWED_PAYLOAD_KEYS: &[&str] = &[
    "schema_version",
    "local_event_id",
    "client",
    "event_name",
    "received_utc",
    "fields",
];

struct IsolatedHookRoot {
    root: PathBuf,
}

impl IsolatedHookRoot {
    fn create() -> Self {
        let root = std::env::temp_dir().join(format!("agentlens-hook-process-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).expect("create isolated hook root");
        enable_hook_switch(&root);
        Self { root }
    }

    fn queue_dir(&self) -> PathBuf {
        self.root.join("hooks").join("queue")
    }

    fn gap_dir(&self) -> PathBuf {
        self.root.join("hooks").join("gaps")
    }
}

impl Drop for IsolatedHookRoot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn enable_hook_switch(root: &Path) {
    let db_path = root.join("data").join("agentlens.db");
    if let Some(parent) = db_path.parent() {
        fs::create_dir_all(parent).expect("create isolated db dir");
    }
    let connection = Connection::open(&db_path).expect("open isolated hook db");
    connection
        .execute_batch(
            "CREATE TABLE IF NOT EXISTS hook_settings (
                key TEXT PRIMARY KEY,
                value TEXT NOT NULL,
                updated_utc TEXT NOT NULL
            );",
        )
        .expect("create hook_settings");
    connection
        .execute(
            "INSERT INTO hook_settings(key, value, updated_utc) VALUES('enabled', '1', '2026-12-23T00:00:00Z')
             ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_utc = excluded.updated_utc",
            [],
        )
        .expect("enable isolated hook switch");
}

fn synthetic_stdin_payload() -> Vec<u8> {
    serde_json::to_vec(&serde_json::json!({
        "hook_event_name": "postToolUse",
        "conversation_id": "conv-qa-hook-process",
        "generation_id": "gen-qa-hook-process",
        "tool_call_id": "call-qa-hook-process",
        "tool_name": "read_file",
        "status": "success",
        "duration_ms": 12,
        "prompt": "SENSITIVE_PROMPT_SENTINEL",
        "command": "SENSITIVE_COMMAND_SENTINEL",
        "output": "SENSITIVE_OUTPUT_SENTINEL",
        "user_email": "sentinel.user@example.com",
        "api_key": "sk-SENSITIVE_API_KEY_SENTINEL",
        "authorization": "Bearer SENSITIVE_TOKEN_SENTINEL",
        "thinking": "SENSITIVE_REASONING_SENTINEL"
    }))
    .expect("serialize synthetic stdin")
}

fn list_json_files(dir: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let Ok(entries) = fs::read_dir(dir) else {
        return files;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) == Some("json") {
            files.push(path);
        }
    }
    files.sort();
    files
}

fn copy_isolated_hook_binary(root: &Path) -> PathBuf {
    let source_binary = PathBuf::from(env!("CARGO_BIN_EXE_agentlens"));
    let binary_name = source_binary
        .file_name()
        .expect("isolated hook binary name");
    let isolated_binary = root.join(binary_name);
    fs::copy(&source_binary, &isolated_binary).expect("copy isolated hook binary");
    isolated_binary
}

fn run_hook_process(binary: &Path, root: &Path, stdin_payload: &[u8]) -> (f64, Vec<u8>, Vec<u8>, i32) {
    let started = Instant::now();
    let mut child = Command::new(binary)
        .args(["--agentlens-hook", "cursor", "postToolUse"])
        .env(HOOK_TEST_ROOT_ENV, root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn hook process");
    {
        let stdin = child.stdin.as_mut().expect("hook stdin");
        stdin.write_all(stdin_payload).expect("write synthetic stdin");
    }
    let output = child.wait_with_output().expect("wait hook process");
    let elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
    let exit_code = output.status.code().unwrap_or(-1);
    (elapsed_ms, output.stdout, output.stderr, exit_code)
}

fn median_ms(sorted: &[f64]) -> f64 {
    let count = sorted.len();
    if count == 0 {
        return 0.0;
    }
    if count % 2 == 1 {
        return sorted[count / 2];
    }
    (sorted[count / 2 - 1] + sorted[count / 2]) / 2.0
}

fn percentile_ms(sorted: &[f64], percentile: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let rank = ((percentile / 100.0) * sorted.len() as f64).ceil() as usize;
    let index = rank.saturating_sub(1).min(sorted.len() - 1);
    sorted[index]
}

fn assert_whitelist_payload(payload: &Value, raw_text: &str) {
    for sentinel in SENSITIVE_SENTINELS {
        assert!(
            !raw_text.contains(sentinel),
            "queue payload leaked sensitive sentinel {sentinel}"
        );
    }
    let object = payload.as_object().expect("queue payload object");
    for key in object.keys() {
        assert!(
            ALLOWED_PAYLOAD_KEYS.contains(&key.as_str()),
            "queue payload contains non-whitelist key {key}"
        );
    }
    assert_eq!(payload.get("client").and_then(Value::as_str), Some("cursor"));
    assert_eq!(
        payload.get("event_name").and_then(Value::as_str),
        Some("postToolUse")
    );
    let fields = payload
        .get("fields")
        .and_then(Value::as_object)
        .expect("whitelist fields");
    for key in fields.keys() {
        assert!(
            ALLOWED_FIELD_KEYS.contains(&key.as_str()),
            "queue fields contain non-whitelist key {key}"
        );
    }
    assert_eq!(
        fields.get("conversation_id").and_then(Value::as_str),
        Some("conv-qa-hook-process")
    );
    assert_eq!(
        fields.get("tool_name").and_then(Value::as_str),
        Some("read_file")
    );
    assert!(fields.get("prompt").is_none());
    assert!(fields.get("command").is_none());
    assert!(fields.get("output").is_none());
    assert!(fields.get("user_email").is_none());
    assert!(fields.get("api_key").is_none());
    assert!(fields.get("authorization").is_none());
    assert!(fields.get("thinking").is_none());
}

#[test]
#[ignore]
fn hook_process_acceptance_v1_8_3() {
    let isolated = IsolatedHookRoot::create();
    let isolated_binary = copy_isolated_hook_binary(&isolated.root);
    let stdin_payload = synthetic_stdin_payload();
    let mut elapsed_ms = Vec::with_capacity(HOOK_PROCESS_COUNT);
    let (precheck_duration_ms, precheck_stdout, precheck_stderr, precheck_exit_code) =
        run_hook_process(&isolated_binary, &isolated.root, &stdin_payload);
    assert!(
        precheck_stdout.is_empty(),
        "hook process 0 wrote stdout: {}",
        String::from_utf8_lossy(&precheck_stdout)
    );
    assert!(
        precheck_stderr.is_empty(),
        "hook process 0 wrote stderr: {}",
        String::from_utf8_lossy(&precheck_stderr)
    );
    assert_eq!(precheck_exit_code, 0, "hook process 0 exit code");
    elapsed_ms.push(precheck_duration_ms);
    let precheck_queue_files = list_json_files(&isolated.queue_dir());
    assert_eq!(
        precheck_queue_files.len(),
        1,
        "isolation precheck did not write a queue file into the test directory"
    );
    for file in &precheck_queue_files {
        assert!(
            file.starts_with(&isolated.root),
            "queue file escaped isolated root: {}",
            file.display()
        );
        assert!(
            file.starts_with(isolated.queue_dir()),
            "queue file did not land in the isolated queue directory: {}",
            file.display()
        );
    }
    for index in 1..HOOK_PROCESS_COUNT {
        let (duration_ms, stdout, stderr, exit_code) =
            run_hook_process(&isolated_binary, &isolated.root, &stdin_payload);
        assert!(
            stdout.is_empty(),
            "hook process {index} wrote stdout: {}",
            String::from_utf8_lossy(&stdout)
        );
        assert!(
            stderr.is_empty(),
            "hook process {index} wrote stderr: {}",
            String::from_utf8_lossy(&stderr)
        );
        assert_eq!(exit_code, 0, "hook process {index} exit code");
        elapsed_ms.push(duration_ms);
    }
    let queue_files = list_json_files(&isolated.queue_dir());
    assert_eq!(
        queue_files.len(),
        HOOK_PROCESS_COUNT,
        "queue lost events while main program was not running"
    );
    assert!(
        list_json_files(&isolated.gap_dir()).is_empty(),
        "hook collector recorded gaps during isolated writes"
    );
    for file in &queue_files {
        assert!(
            file.starts_with(&isolated.root),
            "queue file escaped isolated root: {}",
            file.display()
        );
        let raw_text = fs::read_to_string(file).expect("read queue file");
        let payload: Value = serde_json::from_str(&raw_text).expect("parse queue json");
        assert_whitelist_payload(&payload, &raw_text);
    }
    elapsed_ms.sort_by(|left, right| left.partial_cmp(right).unwrap_or(std::cmp::Ordering::Equal));
    let median = median_ms(&elapsed_ms);
    let p95 = percentile_ms(&elapsed_ms, 95.0);
    let budget_met = p95 <= HOOK_P95_BUDGET_MS;
    println!("hook_process_count={HOOK_PROCESS_COUNT}");
    println!("hook_process_median_ms={median:.3}");
    println!("hook_process_p95_ms={p95:.3}");
    println!("hook_process_p95_budget_ms={HOOK_P95_BUDGET_MS:.0}");
    println!("hook_process_p95_met={budget_met}");
}

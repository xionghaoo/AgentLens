use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;

const APP_DATA_DIR_NAME: &str = "AgentLensTauri";
const DB_FILE_NAME: &str = "agentlens.db";
const QUEUE_DIR_NAME: &str = "queue";
const GAP_DIR_NAME: &str = "gaps";
const HOOKS_DIR_NAME: &str = "hooks";

#[derive(Clone, Debug)]
pub struct HookPaths {
    pub data_dir: PathBuf,
    pub db_path: PathBuf,
    pub hooks_dir: PathBuf,
    pub queue_dir: PathBuf,
    pub gap_dir: PathBuf,
    pub registry_path: PathBuf,
    pub backup_dir: PathBuf,
    pub cursor_config_path: PathBuf,
    pub antigravity_config_path: PathBuf,
}

static TEST_PATHS: Mutex<Option<HookPaths>> = Mutex::new(None);
static RUNTIME_PATHS: Mutex<Option<HookPaths>> = Mutex::new(None);

#[cfg(feature = "qa-hook")]
const QA_HOOK_TEST_ROOT_ENV: &str = "AGENTLENS_HOOK_TEST_ROOT";

pub fn resolve_paths() -> HookPaths {
    #[cfg(feature = "qa-hook")]
    {
        if let Some(paths) = resolve_qa_hook_test_paths() {
            return paths;
        }
    }
    if let Ok(guard) = TEST_PATHS.lock() {
        if let Some(paths) = guard.as_ref() {
            return paths.clone();
        }
    }
    if let Ok(guard) = RUNTIME_PATHS.lock() {
        if let Some(paths) = guard.as_ref() {
            return paths.clone();
        }
    }
    default_paths()
}

#[cfg(feature = "qa-hook")]
fn resolve_qa_hook_test_paths() -> Option<HookPaths> {
    let raw = std::env::var_os(QA_HOOK_TEST_ROOT_ENV)?;
    if raw.is_empty() {
        return None;
    }
    let root = PathBuf::from(raw);
    if !is_allowed_qa_hook_test_root(&root) {
        return None;
    }
    Some(build_qa_hook_test_paths(root))
}

#[cfg(feature = "qa-hook")]
fn is_allowed_qa_hook_test_root(path: &Path) -> bool {
    if !path.is_absolute() {
        return false;
    }
    if path.components().any(|component| component == Component::ParentDir) {
        return false;
    }
    let temp_dir = canonical_or_original(std::env::temp_dir());
    let candidate = canonical_or_original(path.to_path_buf());
    is_strict_descendant(&candidate, &temp_dir)
}

#[cfg(feature = "qa-hook")]
fn canonical_or_original(path: PathBuf) -> PathBuf {
    if let Ok(canonical) = path.canonicalize() {
        return canonical;
    }
    if let Some(parent) = path.parent() {
        if let Ok(canonical_parent) = parent.canonicalize() {
            if let Some(name) = path.file_name() {
                return canonical_parent.join(name);
            }
        }
    }
    path
}

#[cfg(feature = "qa-hook")]
fn is_strict_descendant(path: &Path, ancestor: &Path) -> bool {
    let path_text = normalize_path_text(path);
    let ancestor_text = normalize_path_text(ancestor);
    if path_text == ancestor_text {
        return false;
    }
    let prefix = format!("{ancestor_text}/");
    path_text.starts_with(&prefix)
}

#[cfg(feature = "qa-hook")]
fn normalize_path_text(path: &Path) -> String {
    let mut text = path.to_string_lossy().replace('\\', "/");
    if let Some(stripped) = text.strip_prefix("//?/") {
        text = stripped.to_string();
        if let Some(unc) = text.strip_prefix("UNC/") {
            text = format!("//{unc}");
        }
    }
    let trimmed = text.trim_end_matches('/');
    #[cfg(windows)]
    {
        return trimmed.to_ascii_lowercase();
    }
    #[cfg(not(windows))]
    {
        trimmed.to_string()
    }
}

#[cfg(feature = "qa-hook")]
fn build_qa_hook_test_paths(root: PathBuf) -> HookPaths {
    let db_path = root.join("data").join(DB_FILE_NAME);
    let mut paths = build_paths(root.clone(), db_path);
    paths.cursor_config_path = root.join("client").join("cursor").join("hooks.json");
    paths.antigravity_config_path = root.join("client").join("antigravity").join("hooks.json");
    paths
}

pub fn remember_runtime_from_start(path: &Path) {
    let paths = paths_from_start_arg(path);
    if let Ok(mut guard) = RUNTIME_PATHS.lock() {
        *guard = Some(paths);
    }
}

pub fn paths_from_start_arg(path: &Path) -> HookPaths {
    if path.is_file() || path.extension().and_then(|ext| ext.to_str()) == Some("db") {
        let data_dir = path
            .parent()
            .and_then(|parent| parent.parent())
            .map(Path::to_path_buf)
            .unwrap_or_else(|| path.parent().unwrap_or(path).to_path_buf());
        return build_paths(data_dir, path.to_path_buf());
    }
    if path.file_name().and_then(|name| name.to_str()) == Some("data") {
        let data_dir = path.parent().unwrap_or(path).to_path_buf();
        return build_paths(data_dir, path.join(DB_FILE_NAME));
    }
    build_paths(path.to_path_buf(), path.join("data").join(DB_FILE_NAME))
}

pub fn default_paths() -> HookPaths {
    let data_dir = default_app_data_dir();
    let db_path = data_dir.join("data").join(DB_FILE_NAME);
    build_paths(data_dir, db_path)
}

fn default_app_data_dir() -> PathBuf {
    let base = if cfg!(target_os = "macos") {
        dirs::data_dir()
    } else {
        dirs::data_local_dir().or_else(dirs::data_dir)
    };
    base.unwrap_or_else(std::env::temp_dir).join(APP_DATA_DIR_NAME)
}

fn cursor_global_config_path(home: &Path) -> PathBuf {
    home.join(".cursor").join("hooks.json")
}

fn antigravity_global_config_path(home: &Path) -> PathBuf {
    home.join(".gemini").join("config").join("hooks.json")
}

#[cfg(test)]
fn antigravity_project_config_path(project_root: &Path) -> PathBuf {
    project_root.join(".agents").join("hooks.json")
}

fn build_paths(data_dir: PathBuf, db_path: PathBuf) -> HookPaths {
    let hooks_dir = data_dir.join(HOOKS_DIR_NAME);
    let home = dirs::home_dir().unwrap_or_else(std::env::temp_dir);
    HookPaths {
        queue_dir: hooks_dir.join(QUEUE_DIR_NAME),
        gap_dir: hooks_dir.join(GAP_DIR_NAME),
        registry_path: hooks_dir.join("install_registry.json"),
        backup_dir: hooks_dir.join("backups"),
        cursor_config_path: cursor_global_config_path(&home),
        antigravity_config_path: antigravity_global_config_path(&home),
        hooks_dir,
        data_dir,
        db_path,
    }
}

pub fn config_path_for_client(paths: &HookPaths, client: &str) -> PathBuf {
    if client == "antigravity" {
        paths.antigravity_config_path.clone()
    } else {
        paths.cursor_config_path.clone()
    }
}

#[cfg(test)]
pub fn configure_test_directories(root: &Path) {
    let data_dir = root.join("appdata");
    let db_path = data_dir.join("data").join(DB_FILE_NAME);
    let mut paths = build_paths(data_dir, db_path);
    paths.cursor_config_path = root.join("client").join("cursor").join("hooks.json");
    paths.antigravity_config_path = root.join("client").join("antigravity").join("hooks.json");
    if let Ok(mut guard) = TEST_PATHS.lock() {
        *guard = Some(paths);
    }
}

#[cfg(test)]
pub fn clear_test_directories() {
    if let Ok(mut guard) = TEST_PATHS.lock() {
        *guard = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn synthetic_home_maps_antigravity_global_hooks_to_gemini_config() {
        let home = PathBuf::from("synthetic-home");
        let global_path = antigravity_global_config_path(&home);
        assert_eq!(
            global_path,
            home.join(".gemini").join("config").join("hooks.json")
        );
        assert!(!global_path
            .to_string_lossy()
            .replace('\\', "/")
            .contains(".gemini/antigravity/hooks.json"));
        let cursor_path = cursor_global_config_path(&home);
        assert_eq!(cursor_path, home.join(".cursor").join("hooks.json"));
    }

    #[test]
    fn synthetic_project_maps_antigravity_hooks_to_agents_directory() {
        let project_root = PathBuf::from("synthetic-project");
        let project_path = antigravity_project_config_path(&project_root);
        assert_eq!(
            project_path,
            project_root.join(".agents").join("hooks.json")
        );
    }

    #[test]
    fn client_config_path_selects_isolated_test_override_without_touching_real_files() {
        let root = PathBuf::from("synthetic-test-root");
        let mut paths = HookPaths {
            data_dir: root.join("appdata"),
            db_path: root.join("appdata").join("data").join(DB_FILE_NAME),
            hooks_dir: root.join("appdata").join(HOOKS_DIR_NAME),
            queue_dir: root.join("appdata").join(HOOKS_DIR_NAME).join(QUEUE_DIR_NAME),
            gap_dir: root.join("appdata").join(HOOKS_DIR_NAME).join(GAP_DIR_NAME),
            registry_path: root
                .join("appdata")
                .join(HOOKS_DIR_NAME)
                .join("install_registry.json"),
            backup_dir: root.join("appdata").join(HOOKS_DIR_NAME).join("backups"),
            cursor_config_path: root.join("client").join("cursor").join("hooks.json"),
            antigravity_config_path: root.join("client").join("antigravity").join("hooks.json"),
        };
        assert_eq!(
            config_path_for_client(&paths, "antigravity"),
            root.join("client").join("antigravity").join("hooks.json")
        );
        paths.antigravity_config_path = antigravity_global_config_path(Path::new("synthetic-home"));
        assert_eq!(
            config_path_for_client(&paths, "antigravity"),
            PathBuf::from("synthetic-home")
                .join(".gemini")
                .join("config")
                .join("hooks.json")
        );
    }
}

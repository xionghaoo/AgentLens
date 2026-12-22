use std::path::{Component, Path, PathBuf};
use std::sync::OnceLock;

#[derive(Debug, Clone)]
pub struct PathCheckResult {
    pub allowed: bool,
    pub resolved_path: Option<PathBuf>,
    pub relative_path: Option<String>,
    pub reason: Option<&'static str>,
}

fn strip_verbatim_prefix(path: &Path) -> PathBuf {
    let raw = path.to_string_lossy();
    if let Some(stripped) = raw.strip_prefix(r"\\?\") {
        if let Some(unc) = stripped.strip_prefix(r"UNC\") {
            return PathBuf::from(format!(r"\\{}", unc));
        }
        return PathBuf::from(stripped);
    }
    path.to_path_buf()
}

fn normalize_for_compare(path: &Path) -> String {
    let resolved = strip_verbatim_prefix(path);
    let text = resolved.to_string_lossy().replace('/', std::path::MAIN_SEPARATOR_STR);
    if cfg!(windows) {
        text.to_lowercase()
    } else {
        text
    }
}

pub fn is_path_inside_root(candidate_resolved: &Path, root_resolved: &Path) -> bool {
    let cand = normalize_for_compare(candidate_resolved);
    let root = normalize_for_compare(root_resolved);
    if cand == root {
        return true;
    }
    let sep = std::path::MAIN_SEPARATOR;
    let root_with_sep = if root.ends_with(sep) {
        root
    } else {
        format!("{}{}", root, sep)
    };
    cand.starts_with(&root_with_sep)
}

pub fn resolve_real_path_safe(target_path: &Path) -> Option<PathBuf> {
    std::fs::canonicalize(target_path)
        .ok()
        .map(|p| strip_verbatim_prefix(&p))
}

fn lexical_resolve(approved_root: &Path, candidate_path: &Path) -> PathBuf {
    if candidate_path.is_absolute() {
        return candidate_path.to_path_buf();
    }
    let mut out = approved_root.to_path_buf();
    for component in candidate_path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(part) => out.push(part),
            Component::Prefix(_) | Component::RootDir => {
                out = PathBuf::from(component.as_os_str());
            }
        }
    }
    out
}

fn relative_unix(root_real: &Path, target_real: &Path) -> Option<String> {
    let root_norm = strip_verbatim_prefix(root_real);
    let target_norm = strip_verbatim_prefix(target_real);
    let rel = if cfg!(windows) {
        let root_s = root_norm.to_string_lossy().to_lowercase();
        let target_s = target_norm.to_string_lossy().to_lowercase();
        if target_s == root_s {
            String::new()
        } else {
            let prefix = if root_s.ends_with('\\') || root_s.ends_with('/') {
                root_s.clone()
            } else {
                format!("{}\\", root_s)
            };
            if !target_s.starts_with(&prefix) {
                return None;
            }
            skip_utf8_chars(
                &target_norm.to_string_lossy(),
                root_norm.to_string_lossy().chars().count(),
            )
            .trim_start_matches(['\\', '/'])
            .to_string()
        }
    } else {
        target_norm
            .strip_prefix(&root_norm)
            .ok()?
            .to_string_lossy()
            .to_string()
    };
    if rel.starts_with("..") || Path::new(&rel).is_absolute() {
        return None;
    }
    Some(rel.replace('\\', "/"))
}

pub fn validate_path_within_root(approved_root: &Path, candidate_path: &Path) -> PathCheckResult {
    if approved_root.as_os_str().is_empty() || candidate_path.as_os_str().is_empty() {
        return PathCheckResult {
            allowed: false,
            resolved_path: None,
            relative_path: None,
            reason: Some("SOURCE_DENIED"),
        };
    }
    let Some(root_real) = resolve_real_path_safe(approved_root) else {
        return PathCheckResult {
            allowed: false,
            resolved_path: None,
            relative_path: None,
            reason: Some("NOT_FOUND"),
        };
    };
    let lexical_target = lexical_resolve(approved_root, candidate_path);
    let lexical_root = if approved_root.is_absolute() {
        approved_root.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|cwd| lexical_resolve(&cwd, approved_root))
            .unwrap_or_else(|_| approved_root.to_path_buf())
    };
    if !is_path_inside_root(&lexical_target, &lexical_root) {
        return PathCheckResult {
            allowed: false,
            resolved_path: None,
            relative_path: None,
            reason: Some("SOURCE_DENIED"),
        };
    }
    if std::fs::symlink_metadata(&lexical_target).is_err() {
        return PathCheckResult {
            allowed: false,
            resolved_path: None,
            relative_path: None,
            reason: Some("NOT_FOUND"),
        };
    }
    let Some(target_real) = resolve_real_path_safe(&lexical_target) else {
        return PathCheckResult {
            allowed: false,
            resolved_path: None,
            relative_path: None,
            reason: Some("NOT_FOUND"),
        };
    };
    if !is_path_inside_root(&target_real, &root_real) {
        return PathCheckResult {
            allowed: false,
            resolved_path: None,
            relative_path: None,
            reason: Some("SYMLINK_BLOCKED"),
        };
    }
    let Some(relative_path) = relative_unix(&root_real, &target_real) else {
        return PathCheckResult {
            allowed: false,
            resolved_path: None,
            relative_path: None,
            reason: Some("SYMLINK_BLOCKED"),
        };
    };
    PathCheckResult {
        allowed: true,
        resolved_path: Some(target_real),
        relative_path: Some(relative_path),
        reason: None,
    }
}

fn cached_regex(cell: &'static OnceLock<Option<regex::Regex>>, pattern: &'static str) -> Option<&'static regex::Regex> {
    cell.get_or_init(|| regex::Regex::new(pattern).ok()).as_ref()
}

fn win_users_home_re() -> Option<&'static regex::Regex> {
    static RE: OnceLock<Option<regex::Regex>> = OnceLock::new();
    cached_regex(&RE, r"(?i)^[a-zA-Z]:/Users/[^/]+")
}

fn unix_users_home_re() -> Option<&'static regex::Regex> {
    static RE: OnceLock<Option<regex::Regex>> = OnceLock::new();
    cached_regex(&RE, r"^/Users/[^/]+")
}

fn unix_home_re() -> Option<&'static regex::Regex> {
    static RE: OnceLock<Option<regex::Regex>> = OnceLock::new();
    cached_regex(&RE, r"^/home/[^/]+")
}

fn floor_char_boundary(text: &str, mut index: usize) -> usize {
    if index >= text.len() {
        return text.len();
    }
    while index > 0 && !text.is_char_boundary(index) {
        index -= 1;
    }
    index
}

fn skip_utf8_chars(text: &str, skip_chars: usize) -> String {
    let mut seen = 0usize;
    for (idx, _) in text.char_indices() {
        if seen >= skip_chars {
            let safe_index = floor_char_boundary(text, idx);
            return text.get(safe_index..).unwrap_or("").to_string();
        }
        seen += 1;
    }
    String::new()
}

pub fn sanitize_path_to_alias(raw_path: Option<&str>) -> String {
    let Some(raw) = raw_path else {
        return "unknown".to_string();
    };
    let cleaned = raw.replace('\\', "/").trim().to_string();
    if cleaned.is_empty() {
        return "unknown".to_string();
    }
    let no_home = win_users_home_re()
        .map(|re| re.replace(&cleaned, "~").into_owned())
        .unwrap_or(cleaned.clone());
    let no_home = unix_users_home_re()
        .map(|re| re.replace(&no_home, "~").into_owned())
        .unwrap_or(no_home);
    let no_home = unix_home_re()
        .map(|re| re.replace(&no_home, "~").into_owned())
        .unwrap_or(no_home);
    let parts: Vec<&str> = no_home.split('/').filter(|p| !p.is_empty()).collect();
    if parts.len() <= 3 {
        return parts.join("/");
    }
    format!("…/{}", parts[parts.len() - 3..].join("/"))
}

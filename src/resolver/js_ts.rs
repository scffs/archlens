pub(super) mod imports;

pub use self::imports::{AliasFallback, resolve_js_ts_import_with_aliases};
pub use crate::resolver::web_defaults::resolve_js_ts_import;

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::paths::{join_posix, normalize_rel_path};
use crate::resolver::index::{
    JsPackageInfo, PackageManifest, ProjectIndex, ResolveOutcome, TsConfigInfo,
};

/// Load a package and its root entry candidates. Use [`ProjectIndex::build`] to
/// resolve subpath exports against the files in the workspace.
pub fn load_package_json(abs_path: &Path, dir: &str) -> Option<(PackageManifest, JsPackageInfo)> {
    package_info(&read_package_json(abs_path)?, dir)
}

fn read_package_json(path: &Path) -> Option<Value> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

pub(super) fn index_package_json(index: &mut ProjectIndex, path: &Path, dir: &str) {
    let Some(json) = read_package_json(path) else {
        return;
    };
    let Some((manifest, package)) = package_info(&json, dir) else {
        return;
    };
    if let Some(exports) = json.get("exports").and_then(Value::as_object) {
        for (key, value) in exports {
            let Some(subpath) = key.strip_prefix("./") else {
                continue;
            };
            if subpath.contains('*') {
                continue;
            }
            let mut targets = Vec::new();
            collect_export_entries(value, &mut targets);
            let specifier = format!("{}/{subpath}", package.name);
            let resolution = targets
                .iter()
                .find_map(|target| imports::resolve_export_target(index, dir, target))
                .unwrap_or_else(|| ResolveOutcome::Unresolved(specifier.clone()));
            index.js_package_exports.insert(specifier, resolution);
        }
    }
    index.packages.push(manifest);
    index.js_packages.insert(package.name.clone(), package);
}

fn package_info(json: &Value, dir: &str) -> Option<(PackageManifest, JsPackageInfo)> {
    let name = json.get("name")?.as_str()?.to_string();

    let mut entry_candidates = Vec::new();

    if let Some(exports) = json.get("exports") {
        collect_export_entries(exports, &mut entry_candidates);
    }
    for key in ["source", "module", "main", "types"] {
        if let Some(val) = json.get(key).and_then(Value::as_str) {
            entry_candidates.push(val.to_string());
        }
    }
    entry_candidates.extend([
        "src/index.ts".to_string(),
        "src/index.tsx".to_string(),
        "src/index.js".to_string(),
        "src/main.ts".to_string(),
        "index.ts".to_string(),
        "index.js".to_string(),
    ]);

    let manifest = PackageManifest {
        name: name.clone(),
        dir: dir.to_string(),
    };
    let info = JsPackageInfo {
        name,
        dir: dir.to_string(),
        entry_candidates,
    };

    Some((manifest, info))
}

fn collect_export_entries(exports: &Value, out: &mut Vec<String>) {
    match exports {
        Value::String(s) => out.push(s.clone()),
        Value::Array(entries) => {
            for entry in entries {
                collect_export_entries(entry, out);
            }
        }
        Value::Object(map) => {
            if let Some(dot) = map.get(".") {
                collect_export_entries(dot, out);
            } else {
                for key in ["import", "default", "types", "require"] {
                    if let Some(v) = map.get(key) {
                        collect_export_entries(v, out);
                    }
                }
            }
        }
        _ => {}
    }
}

/// Load a `tsconfig.json` / `jsconfig.json`, supporting JSONC, `extends`, and project `references`
/// (including generated configs explicitly referenced by the project).
pub fn load_tsconfig(root: &Path, abs_path: &Path, dir: &str) -> Option<TsConfigInfo> {
    let canonical_root = root.canonicalize().ok()?;
    let canonical_path = resolve_tsconfig_target(&canonical_root, abs_path)?;
    let mut base_dir: Option<String> = None;
    let mut paths: Vec<(String, Vec<String>)> = Vec::new();
    load_tsconfig_chain(
        &canonical_root,
        &canonical_path,
        &mut HashSet::new(),
        &mut base_dir,
        &mut paths,
    );

    let has_base_url = base_dir.is_some();
    let resolved_base = base_dir.unwrap_or_else(|| dir.to_string());

    if !has_base_url && paths.is_empty() {
        return None;
    }

    Some(TsConfigInfo {
        dir: dir.to_string(),
        base_dir: resolved_base,
        paths,
        has_base_url,
    })
}

fn resolve_tsconfig_target(canonical_root: &Path, candidate: &Path) -> Option<PathBuf> {
    let canonical = candidate.canonicalize().ok()?;
    (canonical.starts_with(canonical_root) && canonical.is_file()).then_some(canonical)
}

fn with_json_fallback(target: PathBuf) -> PathBuf {
    if target.is_file() {
        return target;
    }
    let ends_with_json = target
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("json"));
    if !ends_with_json {
        let mut with_json = target.as_os_str().to_os_string();
        with_json.push(".json");
        return PathBuf::from(with_json);
    }
    target
}

fn load_tsconfig_chain(
    canonical_root: &Path,
    abs_path: &Path,
    active: &mut HashSet<PathBuf>,
    base_dir: &mut Option<String>,
    paths: &mut Vec<(String, Vec<String>)>,
) {
    if active.len() > 6 || active.contains(abs_path) {
        return;
    }
    let Ok(raw) = std::fs::read_to_string(abs_path) else {
        return;
    };
    let Some(cleaned) = strip_jsonc(&raw) else {
        return;
    };
    let Ok(json) = serde_json::from_str::<Value>(&cleaned) else {
        return;
    };

    // Only the active chain is cyclic. A later parent may intentionally override
    // an earlier one, so keep the order of the extends array.
    active.insert(abs_path.to_owned());
    let cfg_dir = abs_path
        .parent()
        .map_or_else(String::new, |p| normalize_rel_path(canonical_root, p));

    // Follow `extends` chain (supports both single string and TS 5.0+ array of strings).
    let mut extends_entries: Vec<&str> = match json.get("extends") {
        Some(Value::String(s)) => vec![s.as_str()],
        Some(Value::Array(arr)) => arr.iter().filter_map(Value::as_str).collect(),
        _ => Vec::new(),
    };
    if let Some(parent) = abs_path.parent() {
        extends_entries.dedup();
        for extends_val in extends_entries {
            if !extends_val.starts_with('.') {
                continue;
            }
            let target = with_json_fallback(parent.join(extends_val));
            if let Some(canonical_target) = resolve_tsconfig_target(canonical_root, &target) {
                load_tsconfig_chain(canonical_root, &canonical_target, active, base_dir, paths);
            }
        }
    }

    // Follow explicitly referenced configs, including generated files.
    if let Some(refs) = json.get("references").and_then(Value::as_array)
        && let Some(parent) = abs_path.parent()
    {
        let mut referenced = HashSet::new();
        for r in refs {
            if let Some(ref_path) = r.get("path").and_then(Value::as_str) {
                let target = parent.join(ref_path);
                let target = if target.is_dir() {
                    target.join("tsconfig.json")
                } else {
                    with_json_fallback(target)
                };
                if let Some(canonical_target) = resolve_tsconfig_target(canonical_root, &target)
                    && referenced.insert(canonical_target.clone())
                {
                    let mut ref_paths = Vec::new();
                    load_tsconfig_chain(
                        canonical_root,
                        &canonical_target,
                        active,
                        &mut None,
                        &mut ref_paths,
                    );
                    for (pattern, targets) in ref_paths {
                        // The referenced config has already made its targets repository-relative.
                        if !paths.iter().any(|(existing, _)| existing == &pattern) {
                            paths.push((pattern, targets));
                        }
                    }
                }
            }
        }
    }

    if let Some(opts) = json.get("compilerOptions").and_then(Value::as_object) {
        let local_base = if let Some(bu) = opts.get("baseUrl").and_then(Value::as_str) {
            let joined = join_posix(&cfg_dir, bu);
            *base_dir = Some(joined.clone());
            joined
        } else {
            base_dir.clone().unwrap_or_else(|| cfg_dir.clone())
        };

        if let Some(paths_obj) = opts.get("paths").and_then(Value::as_object) {
            for (pattern, targets_val) in paths_obj {
                if let Some(arr) = targets_val.as_array() {
                    let targets: Vec<String> = arr
                        .iter()
                        .filter_map(Value::as_str)
                        .map(|rep| join_posix(&local_base, rep))
                        .collect();
                    if !targets.is_empty() {
                        paths.retain(|(existing, _)| existing != pattern);
                        paths.push((pattern.clone(), targets));
                    }
                }
            }
        }
    }
    active.remove(abs_path);
}

/// Keep quoted text intact and replace comments with whitespace so tokens cannot merge.
fn strip_jsonc(input: &str) -> Option<String> {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars();
    let mut comma = None;

    while let Some(ch) = chars.next() {
        let token = match ch {
            '/' if chars.as_str().starts_with('/') => {
                let _ = chars
                    .by_ref()
                    .find(|c| matches!(c, '\r' | '\n' | '\u{2028}' | '\u{2029}'));
                ' '
            }
            '/' if let Some(comment) = chars.as_str().strip_prefix('*') => {
                chars = comment.split_once("*/")?.1.chars();
                ' '
            }
            // TypeScript treats zero-width spaces and the byte order mark as trivia.
            '\u{200b}' | '\u{feff}' => ' ',
            c if c.is_whitespace() => ' ',
            other => other,
        };
        if token == ' ' {
            out.push(' ');
            continue;
        }

        // The next non-whitespace token decides whether a comma was trailing.
        if matches!(token, ']' | '}')
            && let Some(offset) = comma
        {
            out.truncate(offset);
        }
        comma = (token == ',').then_some(out.len());
        out.push(token);
        if token == '"' {
            loop {
                let literal = chars.next()?;
                out.push(literal);
                match literal {
                    '"' => break,
                    '\\' => out.push(chars.next()?),
                    _ => {}
                }
            }
        }
    }
    Some(out)
}

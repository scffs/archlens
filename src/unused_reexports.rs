//! Workspace-wide detection of unused named re-exports (`pub use` in Rust,
//! `export { ... } from` / `export * as ... from` in JS/TS).

mod extract;

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};

use crate::config::AnalysisConfig;
use crate::domain::model::Language;
use crate::error::{ArchLensError, Result};
use crate::parser;
use crate::paths::build_glob_set;
use crate::resolver::{ProjectIndex, ResolveOutcome, js_ts, rust};
use crate::scanner;

use self::extract::{FileExtraction, ReExportItem, extract_file};

/// A named re-export that is not referenced by any file (including tests) in the workspace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnusedReexport {
    /// Relative POSIX path of the file containing the re-export.
    pub file: String,
    /// 1-based line number of the re-exported symbol.
    pub line: usize,
    /// Exported symbol name (or alias when renamed with `as`).
    pub symbol: String,
    /// Original module/symbol specifier in the re-export statement.
    pub specifier: String,
    /// Enclosing inline module path within `file` (Rust `mod foo { pub use ... }`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub module_path: Vec<String>,
}

/// Summary report of an unused re-exports scan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnusedReexportsReport {
    pub root: String,
    pub files_scanned: usize,
    pub reexports_checked: usize,
    pub unused: Vec<UnusedReexport>,
}

/// Scan the workspace (always including tests) and report named re-exports with no references.
pub fn find_unused_reexports(config: &AnalysisConfig) -> Result<UnusedReexportsReport> {
    let canonical_root = config
        .root
        .canonicalize()
        .unwrap_or_else(|_| config.root.clone());

    let mut scan_config = config.clone();
    scan_config.include_tests = true;

    let scanned = scanner::scan_repository(&scan_config)?;
    let entry_points = build_glob_set(&config.unused_reexports.entry_points)?;
    let ignored = build_glob_set(&config.unused_reexports.ignore)?;

    let mut parsed_files = Vec::with_capacity(scanned.len());
    let mut extractions: Vec<(String, Language, FileExtraction)> =
        Vec::with_capacity(scanned.len());

    for file in &scanned {
        let source =
            std::fs::read_to_string(&file.abs_path).map_err(|source| ArchLensError::Io {
                path: file.abs_path.clone(),
                source,
            })?;
        let mut parsed = parser::parse_source(&file.rel_path, &source, file.language, true)?;
        parsed.path.clone_from(&file.rel_path);
        parsed.language = file.language;
        parsed_files.push(parsed);

        let extracted = extract_file(&file.rel_path, &source, file.language)?;
        extractions.push((file.rel_path.clone(), file.language, extracted));
    }

    let index = ProjectIndex::build(&config.root, &parsed_files);

    let mut used_symbols: HashSet<(String, Vec<String>, String)> = HashSet::new();
    let mut wildcard_used: HashSet<(String, Vec<String>)> = HashSet::new();

    for (caller_path, lang, extraction) in &extractions {
        match lang {
            Language::Rust => {
                collect_rust_usages(
                    &index,
                    caller_path,
                    extraction,
                    &mut used_symbols,
                    &mut wildcard_used,
                );
            }
            Language::TypeScript | Language::JavaScript | Language::Vue => {
                collect_js_ts_usages(
                    &index,
                    caller_path,
                    extraction,
                    &mut used_symbols,
                    &mut wildcard_used,
                );
            }
            Language::Python | Language::Go => {}
        }
    }

    let mut reexports_checked = 0usize;
    let mut unused = Vec::new();

    for (file_path, _, extraction) in &extractions {
        if entry_points.is_match(file_path) || ignored.is_match(file_path) {
            continue;
        }
        for item in &extraction.reexports {
            reexports_checked += 1;
            if is_reexport_used(item, extraction, &used_symbols, &wildcard_used) {
                continue;
            }
            unused.push(UnusedReexport {
                file: item.file.clone(),
                line: item.line,
                symbol: item.symbol.clone(),
                specifier: item.specifier.clone(),
                module_path: item.module_path.clone(),
            });
        }
    }

    unused.sort_by(|a, b| {
        a.file
            .cmp(&b.file)
            .then_with(|| a.line.cmp(&b.line))
            .then_with(|| a.symbol.cmp(&b.symbol))
    });

    Ok(UnusedReexportsReport {
        root: canonical_root.display().to_string(),
        files_scanned: scanned.len(),
        reexports_checked,
        unused,
    })
}

fn collect_rust_usages(
    index: &ProjectIndex,
    caller_path: &str,
    extraction: &FileExtraction,
    used_symbols: &mut HashSet<(String, Vec<String>, String)>,
    wildcard_used: &mut HashSet<(String, Vec<String>)>,
) {
    let mut local_module_bindings: HashMap<String, (String, Vec<String>)> = HashMap::new();

    for r in &extraction.rust_refs {
        let Some((target_file, tail_owned, is_wildcard)) =
            rust::resolve_rust_import_with_tail(index, caller_path, &r.specifier)
        else {
            continue;
        };

        if target_file == caller_path {
            if r.is_reexport || is_wildcard {
                continue;
            }
            // Cross-inline-module reference within the same file (e.g. `use super::foo::Bar;`).
            for i in 0..tail_owned.len() {
                let mod_prefix = tail_owned[..i].to_vec();
                if mod_prefix != r.in_mod_path {
                    used_symbols.insert((target_file.clone(), mod_prefix, tail_owned[i].clone()));
                }
            }
            continue;
        }

        if is_wildcard {
            wildcard_used.insert((target_file, tail_owned));
            continue;
        }

        if let Some(binding) = &r.local_binding {
            local_module_bindings
                .insert(binding.clone(), (target_file.clone(), tail_owned.clone()));
        }

        for i in 0..tail_owned.len() {
            used_symbols.insert((
                target_file.clone(),
                tail_owned[..i].to_vec(),
                tail_owned[i].clone(),
            ));
        }
    }

    // Resolve `binding::Symbol` or `binding::submod::Symbol` for imported modules/namespaces.
    for segs in &extraction.scoped_paths {
        let Some(first) = segs.first() else {
            continue;
        };
        let Some((target_file, base_mod)) = local_module_bindings.get(first) else {
            continue;
        };
        for i in 1..segs.len() {
            let mut mod_prefix = base_mod.clone();
            mod_prefix.extend_from_slice(&segs[1..i]);
            used_symbols.insert((target_file.clone(), mod_prefix, segs[i].clone()));
        }
    }
}

fn collect_js_ts_usages(
    index: &ProjectIndex,
    caller_path: &str,
    extraction: &FileExtraction,
    used_symbols: &mut HashSet<(String, Vec<String>, String)>,
    wildcard_used: &mut HashSet<(String, Vec<String>)>,
) {
    for imp in &extraction.js_imports {
        let ResolveOutcome::Internal(target_file) =
            js_ts::resolve_js_ts_import(index, caller_path, &imp.specifier)
        else {
            continue;
        };
        if target_file == caller_path {
            continue;
        }

        if imp.is_wildcard {
            wildcard_used.insert((target_file, Vec::new()));
            continue;
        }

        for name in &imp.imported_names {
            used_symbols.insert((target_file.clone(), Vec::new(), name.clone()));
        }

        if let Some(ns) = &imp.namespace_binding {
            if let Some(props) = extraction.member_accesses.get(ns)
                && !props.is_empty()
            {
                for prop in props {
                    used_symbols.insert((target_file.clone(), Vec::new(), prop.clone()));
                }
            } else {
                wildcard_used.insert((target_file, Vec::new()));
            }
        }
    }
}

fn is_reexport_used(
    item: &ReExportItem,
    extraction: &FileExtraction,
    used_symbols: &HashSet<(String, Vec<String>, String)>,
    wildcard_used: &HashSet<(String, Vec<String>)>,
) -> bool {
    if used_symbols.contains(&(
        item.file.clone(),
        item.module_path.clone(),
        item.symbol.clone(),
    )) {
        return true;
    }

    if wildcard_used.contains(&(item.file.clone(), item.module_path.clone())) {
        return true;
    }

    // Same-file usage inside the re-export's own inline module (or any child inline module, such as
    // `#[cfg(test)] mod tests`): Rust `pub use` also brings the symbol into local scope.
    for (mod_path, idents) in &extraction.local_identifiers {
        if mod_path.starts_with(&item.module_path) && idents.contains(&item.symbol) {
            return true;
        }
    }

    false
}

/// Render a human-readable terminal report of unused re-exports.
pub fn render_unused_reexports_terminal(report: &UnusedReexportsReport) -> String {
    use std::fmt::Write;

    let mut out = String::new();
    let _ = writeln!(
        out,
        "Unused Re-exports ({} scanned files, {} re-exports checked)",
        report.files_scanned, report.reexports_checked
    );

    if report.unused.is_empty() {
        let _ = writeln!(out, "  PASS: no unused re-exports found.");
        return out;
    }

    for item in &report.unused {
        if item.module_path.is_empty() {
            let _ = writeln!(
                out,
                "  {}:{}  {}  (from {})",
                item.file, item.line, item.symbol, item.specifier
            );
        } else {
            let _ = writeln!(
                out,
                "  {}:{}  {}::{}  (from {})",
                item.file,
                item.line,
                item.module_path.join("::"),
                item.symbol,
                item.specifier
            );
        }
    }
    let _ = writeln!(out, "\nFound {} unused re-export(s).", report.unused.len());
    out
}

//! Workspace-wide detection of unused named re-exports (`pub use` in Rust,
//! `export { ... } from` / `export * as ... from` in JS/TS and Vue SFC `<script>` blocks).
//!
//! Only named re-exports are checked; wildcard re-exports are not flagged, and wildcard
//! imports/re-exports mark target re-exports as used. Test files and `#[cfg(test)]` modules are
//! always scanned as callers, while files matching `entry_points` or `ignore` are skipped from
//! reporting yet still scanned for usages. Python and Go files are currently skipped.

mod extract;

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};

use crate::config::AnalysisConfig;
use crate::domain::model::{ImportKind, RawImport};
use crate::error::{ArchLensError, Result};
use crate::language::Language;
use crate::parser;
use crate::paths::build_glob_set;
use crate::resolver::{BuiltinResolvers, ImportResolver, ProjectIndex, ResolveOutcome, rust};
use crate::scanner;

use self::extract::{FileExtraction, ReExportItem, extract_file};

type UsedSymbolsMap = HashMap<String, HashMap<Vec<String>, HashSet<String>>>;
type WildcardUsedMap = HashMap<String, HashSet<Vec<String>>>;

/// A named re-export that is not referenced by any file (including tests) in the workspace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnusedReexport {
    /// Relative POSIX path of the file containing the re-export.
    pub file: String,
    /// 1-based line number of the re-exported symbol.
    pub line: usize,
    /// Exported symbol name (or alias when renamed with `as`).
    pub symbol: String,
    /// Original specifier in the re-export statement (expanded `use`-tree path in Rust,
    /// or module specifier string in JS/TS/Vue).
    pub specifier: String,
    /// Enclosing inline module path within `file` (Rust `mod foo { pub use ... }`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub module_path: Vec<String>,
}

/// Summary report of an unused re-exports scan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnusedReexportsReport {
    /// Canonicalized workspace root path that was scanned.
    pub root: String,
    /// Total number of source files scanned across the workspace.
    pub files_scanned: usize,
    /// Number of named re-export items checked (excluding `entry_points` and `ignore` files).
    pub reexports_checked: usize,
    /// Unused named re-exports sorted deterministically by `(file, line, symbol)`.
    pub unused: Vec<UnusedReexport>,
}

/// Scan the workspace and report named re-exports with no internal references.
///
/// Analyzes Rust, TypeScript, JavaScript, and Vue SFC `<script>` blocks (Python and Go are
/// currently skipped). Always sets `include_tests = true` internally so test callers count as
/// usages, while files matching `config.unused_reexports.entry_points` or `ignore` are omitted
/// from reporting but still scanned as callers (unlike `config.exclude`, which skips scanning).
/// Results in `unused` are sorted deterministically by `(file, line, symbol)`.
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
        let parsed = parser::parse_source(&file.rel_path, &source, file.language, true)?;
        parsed_files.push(parsed);

        let extracted = extract_file(&file.rel_path, &source, file.language)?;
        extractions.push((file.rel_path.clone(), file.language, extracted));
    }

    let index = ProjectIndex::build(&config.root, &parsed_files);
    let resolvers = BuiltinResolvers::new(&config.root);

    let mut used_symbols: UsedSymbolsMap = HashMap::new();
    let mut wildcard_used: WildcardUsedMap = HashMap::new();

    for (parsed_file, (caller_path, lang, extraction)) in parsed_files.iter().zip(&extractions) {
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
                let resolver = resolvers.for_file(parsed_file);
                collect_js_ts_usages(
                    &index,
                    resolver,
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

fn mark_symbol_used(
    used_symbols: &mut UsedSymbolsMap,
    file: &str,
    mod_path: &[String],
    symbol: &str,
) {
    if let Some(mods) = used_symbols.get_mut(file) {
        if let Some(syms) = mods.get_mut(mod_path) {
            if !syms.contains(symbol) {
                syms.insert(symbol.to_string());
            }
        } else {
            let mut syms = HashSet::new();
            syms.insert(symbol.to_string());
            mods.insert(mod_path.to_vec(), syms);
        }
    } else {
        let mut syms = HashSet::new();
        syms.insert(symbol.to_string());
        let mut mods = HashMap::new();
        mods.insert(mod_path.to_vec(), syms);
        used_symbols.insert(file.to_string(), mods);
    }
}

fn mark_wildcard_used(wildcard_used: &mut WildcardUsedMap, file: &str, mod_path: &[String]) {
    if let Some(mods) = wildcard_used.get_mut(file) {
        if !mods.contains(mod_path) {
            mods.insert(mod_path.to_vec());
        }
    } else {
        let mut mods = HashSet::new();
        mods.insert(mod_path.to_vec());
        wildcard_used.insert(file.to_string(), mods);
    }
}

fn collect_rust_usages(
    index: &ProjectIndex,
    caller_path: &str,
    extraction: &FileExtraction,
    used_symbols: &mut UsedSymbolsMap,
    wildcard_used: &mut WildcardUsedMap,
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
                let mod_prefix = &tail_owned[..i];
                if mod_prefix != r.in_mod_path.as_slice() {
                    mark_symbol_used(used_symbols, &target_file, mod_prefix, &tail_owned[i]);
                }
            }
            continue;
        }

        if is_wildcard {
            mark_wildcard_used(wildcard_used, &target_file, &tail_owned);
            continue;
        }

        if let Some(binding) = &r.local_binding {
            local_module_bindings
                .insert(binding.clone(), (target_file.clone(), tail_owned.clone()));
        }

        for i in 0..tail_owned.len() {
            mark_symbol_used(used_symbols, &target_file, &tail_owned[..i], &tail_owned[i]);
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
            mark_symbol_used(used_symbols, target_file, &mod_prefix, &segs[i]);
        }
    }
}

fn collect_js_ts_usages(
    index: &ProjectIndex,
    resolver: &dyn ImportResolver,
    caller_path: &str,
    extraction: &FileExtraction,
    used_symbols: &mut UsedSymbolsMap,
    wildcard_used: &mut WildcardUsedMap,
) {
    for imp in &extraction.js_imports {
        let raw = RawImport {
            specifier: imp.specifier.clone(),
            kind: ImportKind::Import,
            line: 0,
            symbols: Vec::new(),
        };
        let ResolveOutcome::Internal(target_file) = resolver.resolve(index, caller_path, &raw)
        else {
            continue;
        };
        if target_file == caller_path {
            continue;
        }

        if imp.is_wildcard {
            mark_wildcard_used(wildcard_used, &target_file, &[]);
            continue;
        }

        for name in &imp.imported_names {
            mark_symbol_used(used_symbols, &target_file, &[], name);
        }

        if let Some(ns) = &imp.namespace_binding {
            if let Some(props) = extraction.member_accesses.get(ns)
                && !props.is_empty()
            {
                for prop in props {
                    mark_symbol_used(used_symbols, &target_file, &[], prop);
                }
            } else {
                mark_wildcard_used(wildcard_used, &target_file, &[]);
            }
        }
    }
}

fn is_reexport_used(
    item: &ReExportItem,
    extraction: &FileExtraction,
    used_symbols: &UsedSymbolsMap,
    wildcard_used: &WildcardUsedMap,
) -> bool {
    if used_symbols
        .get(item.file.as_str())
        .and_then(|mods| mods.get(item.module_path.as_slice()))
        .is_some_and(|syms| syms.contains(item.symbol.as_str()))
    {
        return true;
    }

    if wildcard_used
        .get(item.file.as_str())
        .is_some_and(|mods| mods.contains(item.module_path.as_slice()))
    {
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

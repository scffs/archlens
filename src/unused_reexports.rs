//! Workspace-wide detection of unused named re-exports (`pub use` in Rust,
//! `export { ... } from` / `export * as ... from` in JS/TS and Vue SFC `<script>` blocks).
//!
//! Only named re-exports are checked; wildcard re-exports are not flagged, and wildcard
//! imports/re-exports mark target re-exports as used. Test files and `#[cfg(test)]` modules are
//! always scanned as callers, while files matching `entry_points` or `ignore` are skipped from
//! reporting yet still scanned for usages. Python and Go files are currently skipped.

mod extract;

use std::collections::{HashMap, HashSet, VecDeque};

use serde::{Deserialize, Serialize};

use crate::config::AnalysisConfig;
use crate::domain::model::{ImportKind, RawImport};
use crate::error::{ArchLensError, Result};
use crate::language::Language;
use crate::paths::build_glob_set;
use crate::resolver::{BuiltinResolvers, ImportResolver, ProjectIndex, ResolveOutcome, rust};
use crate::scanner;

use self::extract::{FileExtraction, ReExportItem, extract_file};

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct SymbolKey {
    file: String,
    mod_path: Vec<String>,
    symbol: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct ModuleKey {
    file: String,
    mod_path: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum ReexportTarget {
    Symbol(SymbolKey),
    Wildcard(ModuleKey),
}

impl ReExportItem {
    fn key(&self) -> SymbolKey {
        SymbolKey {
            file: self.file.clone(),
            mod_path: self.module_path.clone(),
            symbol: self.symbol.clone(),
        }
    }
}

type ModuleTarget = (String, Vec<String>);
type LocalModuleBindings = HashMap<(Vec<String>, String), Vec<ModuleTarget>>;

/// Keep the resolved path once. Constructing a separate module path for
/// every possible symbol on it would copy a quadratic number of segments.
#[derive(Debug, PartialEq, Eq, Hash)]
struct ResolvedRustPath {
    file: String,
    segments: Vec<String>,
    first_symbol: usize,
    // Most paths are ordinary references and need no forwarding key.
    forwarded_by: Option<Box<SymbolKey>>,
}

#[derive(Debug, Default)]
struct UsageGraph {
    rust_paths: HashSet<ResolvedRustPath>,
    used_symbols: HashSet<SymbolKey>,
    wildcard_used: HashSet<ModuleKey>,
    reexport_edges: HashMap<SymbolKey, Vec<ReexportTarget>>,
}

impl UsageGraph {
    fn mark_symbol(&mut self, file: String, mod_path: Vec<String>, symbol: String) {
        self.used_symbols.insert(SymbolKey {
            file,
            mod_path,
            symbol,
        });
    }

    fn mark_wildcard(&mut self, file: String, mod_path: Vec<String>) {
        self.wildcard_used.insert(ModuleKey { file, mod_path });
    }

    fn add_edge(&mut self, from: SymbolKey, target: ReexportTarget) {
        self.reexport_edges.entry(from).or_default().push(target);
    }
}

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

    let scanned = scanner::scan_repository_with(&scan_config, |ext| {
        Language::from_extension(ext)
            .filter(|lang| !matches!(lang, Language::Python | Language::Go))
    })?;
    let entry_points = build_glob_set(&config.unused_reexports.entry_points)?;
    let ignored = build_glob_set(&config.unused_reexports.ignore)?;
    let index = ProjectIndex::from_paths(
        &config.root,
        scanned
            .iter()
            .map(|file| (file.rel_path.as_str(), file.language)),
    );
    let resolvers = BuiltinResolvers::new(&config.root);
    let mut graph = UsageGraph::default();
    let mut test_files = HashSet::new();
    let mut reexports = Vec::new();
    let mut reexports_by_module: HashMap<ModuleKey, Vec<SymbolKey>> = HashMap::new();

    for file in &scanned {
        let source =
            std::fs::read_to_string(&file.abs_path).map_err(|source| ArchLensError::Io {
                path: file.abs_path.clone(),
                source,
            })?;
        let caller = &file.rel_path;
        let extraction = extract_file(caller, &source, file.language)?;
        match file.language {
            Language::Rust => {
                for name in &extraction.test_modules {
                    test_files.extend(rust::collect_cfg_test_mod_files(
                        &index.known_files,
                        caller,
                        name,
                    ));
                }
                collect_rust_usages(&index, caller, &extraction, &mut graph);
            }
            Language::TypeScript | Language::JavaScript | Language::Vue => {
                let resolver = resolvers.for_language(file.language);
                collect_js_ts_usages(&index, resolver, caller, &extraction, &mut graph);
            }
            Language::Python | Language::Go => continue,
        }

        for item in &extraction.reexports {
            if has_local_identifier_use(item, &extraction) {
                graph.used_symbols.insert(item.key());
            }
        }
        reexports.extend(extraction.reexports);
    }

    // A test module can be declared in a file scanned after the module itself.
    let mut candidates = Vec::new();
    for item in reexports {
        let key = item.key();
        let module = ModuleKey {
            file: item.file.clone(),
            mod_path: item.module_path.clone(),
        };
        reexports_by_module
            .entry(module)
            .or_default()
            .push(key.clone());
        if test_files.contains(&item.file)
            || entry_points.is_match(&item.file)
            || ignored.is_match(&item.file)
        {
            graph.used_symbols.insert(key);
        } else {
            candidates.push((key, item));
        }
    }

    match_rust_paths(&mut graph, &reexports_by_module);
    propagate_usages(&mut graph, &reexports_by_module);

    let reexports_checked = candidates.len();
    let mut unused = Vec::new();
    for (key, item) in candidates {
        if !graph.used_symbols.contains(&key) {
            unused.push(UnusedReexport {
                file: item.file,
                line: item.line,
                symbol: item.symbol,
                specifier: item.specifier,
                module_path: item.module_path,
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

fn match_rust_paths(graph: &mut UsageGraph, reexports: &HashMap<ModuleKey, Vec<SymbolKey>>) {
    // All declarations are known now, including ones scanned after their callers.
    let mut by_name: HashMap<(&str, &str), Vec<&SymbolKey>> = HashMap::new();
    for key in reexports.values().flatten() {
        by_name
            .entry((&key.file, &key.symbol))
            .or_default()
            .push(key);
    }
    for path in std::mem::take(&mut graph.rust_paths) {
        for (depth, name) in path.segments.iter().enumerate().skip(path.first_symbol) {
            let Some(keys) = by_name.get(&(path.file.as_str(), name.as_str())) else {
                continue;
            };
            let Some(target) = keys
                .iter()
                .copied()
                .find(|key| key.mod_path == path.segments[..depth])
            else {
                continue;
            };
            if let Some(from) = path.forwarded_by.as_deref() {
                if target != from {
                    graph.add_edge(from.clone(), ReexportTarget::Symbol(target.clone()));
                }
            } else {
                graph.used_symbols.insert(target.clone());
            }
        }
    }
}

fn propagate_usages(
    graph: &mut UsageGraph,
    reexports_by_module: &HashMap<ModuleKey, Vec<SymbolKey>>,
) {
    let mut queue: VecDeque<ReexportTarget> = graph
        .wildcard_used
        .iter()
        .cloned()
        .map(ReexportTarget::Wildcard)
        .chain(
            graph
                .used_symbols
                .iter()
                .cloned()
                .map(ReexportTarget::Symbol),
        )
        .collect();

    while let Some(item) = queue.pop_front() {
        match item {
            ReexportTarget::Wildcard(mod_key) => {
                if let Some(syms) = reexports_by_module.get(&mod_key) {
                    for sym in syms {
                        if graph.used_symbols.insert(sym.clone()) {
                            queue.push_back(ReexportTarget::Symbol(sym.clone()));
                        }
                    }
                }
            }
            ReexportTarget::Symbol(sym_key) => {
                if let Some(targets) = graph.reexport_edges.get(&sym_key) {
                    for target in targets {
                        match target {
                            ReexportTarget::Symbol(target_sym) => {
                                if graph.used_symbols.insert(target_sym.clone()) {
                                    queue.push_back(ReexportTarget::Symbol(target_sym.clone()));
                                }
                            }
                            ReexportTarget::Wildcard(target_mod) => {
                                if graph.wildcard_used.insert(target_mod.clone()) {
                                    queue.push_back(ReexportTarget::Wildcard(target_mod.clone()));
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

fn resolve_rust_ref_with_mod_path(
    index: &ProjectIndex,
    caller_path: &str,
    in_mod_path: &[String],
    specifier: &str,
    inline_modules: &HashMap<Vec<String>, HashSet<String>>,
) -> Option<(String, Vec<String>, bool)> {
    let first = specifier
        .split_once("::")
        .map_or(specifier, |(name, _)| name);
    if inline_modules
        .get(in_mod_path)
        .is_some_and(|children| children.contains(first))
    {
        let prefix = std::iter::once("self").chain(in_mod_path.iter().map(String::as_str));
        let path = prefix
            .chain(std::iter::once(specifier))
            .collect::<Vec<_>>()
            .join("::");
        return rust::resolve_rust_import_with_tail(index, caller_path, &path);
    }
    if !in_mod_path.is_empty() {
        let segments: Vec<&str> = specifier.split("::").filter(|s| !s.is_empty()).collect();

        match segments.first().copied() {
            Some("self") => {
                let mut rewritten: Vec<&str> = Vec::new();
                rewritten.push("self");
                rewritten.extend(in_mod_path.iter().map(String::as_str));
                rewritten.extend_from_slice(&segments[1..]);
                return rust::resolve_rust_import_with_tail(
                    index,
                    caller_path,
                    &rewritten.join("::"),
                );
            }
            Some("super") => {
                let ups = segments.iter().take_while(|s| **s == "super").count();
                let mut rewritten: Vec<&str> = Vec::new();
                if ups <= in_mod_path.len() {
                    rewritten.push("self");
                    rewritten.extend(
                        in_mod_path[..in_mod_path.len() - ups]
                            .iter()
                            .map(String::as_str),
                    );
                } else {
                    rewritten.extend(std::iter::repeat_n("super", ups - in_mod_path.len()));
                }
                rewritten.extend_from_slice(&segments[ups..]);
                return rust::resolve_rust_import_with_tail(
                    index,
                    caller_path,
                    &rewritten.join("::"),
                );
            }
            _ => {}
        }
    }

    rust::resolve_rust_import_with_tail(index, caller_path, specifier)
}

fn collect_rust_usages(
    index: &ProjectIndex,
    caller_path: &str,
    extraction: &FileExtraction,
    graph: &mut UsageGraph,
) {
    let mut local_module_bindings: LocalModuleBindings = HashMap::new();

    for r in &extraction.rust_refs {
        let Some((target_file, tail_owned, is_wildcard)) = resolve_rust_ref_with_mod_path(
            index,
            caller_path,
            &r.in_mod_path,
            &r.specifier,
            &extraction.inline_modules,
        ) else {
            continue;
        };

        if is_wildcard {
            // Skip child/same-module glob imports of an ancestor in the same file (e.g.
            // `#[cfg(test)] mod tests { use super::*; }`), which are tracked per-symbol via
            // `local_identifiers`.
            if target_file == caller_path && r.in_mod_path.starts_with(&tail_owned) {
                continue;
            }
            graph.mark_wildcard(target_file, tail_owned);
            continue;
        }

        if let Some(binding) = &r.local_binding {
            local_module_bindings
                .entry((r.in_mod_path.clone(), binding.clone()))
                .or_default()
                .push((target_file.clone(), tail_owned.clone()));
        }

        graph.rust_paths.insert(ResolvedRustPath {
            file: target_file,
            segments: tail_owned,
            first_symbol: 0,
            forwarded_by: r.reexport_symbol.as_ref().map(|name| {
                Box::new(SymbolKey {
                    file: caller_path.to_string(),
                    mod_path: r.in_mod_path.clone(),
                    symbol: name.clone(),
                })
            }),
        });
    }

    // Resolve `binding::Symbol` or `binding::submod::Symbol` for imported modules/namespaces,
    // searching from the innermost enclosing inline module up to the file root.
    for scoped in &extraction.scoped_paths {
        let Some(first) = scoped.segments.first() else {
            continue;
        };
        let Some(targets) =
            resolve_scoped_binding(&local_module_bindings, &scoped.in_mod_path, first)
        else {
            continue;
        };
        for (target_file, base_mod) in targets {
            // A qualified use through a module alias counts even if the alias
            // refers back to the enclosing module.
            let mut segments = base_mod.clone();
            segments.extend_from_slice(&scoped.segments[1..]);
            graph.rust_paths.insert(ResolvedRustPath {
                file: target_file.clone(),
                segments,
                first_symbol: base_mod.len(),
                forwarded_by: None,
            });
        }
    }
}

fn resolve_scoped_binding<'a>(
    bindings: &'a LocalModuleBindings,
    in_mod_path: &[String],
    name: &str,
) -> Option<&'a Vec<ModuleTarget>> {
    for depth in (0..=in_mod_path.len()).rev() {
        let key = (in_mod_path[..depth].to_vec(), name.to_string());
        if let Some(targets) = bindings.get(&key) {
            return Some(targets);
        }
    }
    None
}

fn collect_js_ts_usages(
    index: &ProjectIndex,
    resolver: &dyn ImportResolver,
    caller_path: &str,
    extraction: &FileExtraction,
    graph: &mut UsageGraph,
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
            graph.mark_wildcard(target_file, Vec::new());
            continue;
        }

        for name in &imp.imported_names {
            graph.mark_symbol(target_file.clone(), Vec::new(), name.clone());
        }

        if let Some(ns) = &imp.namespace_binding {
            if extraction.opaque_ident_uses.contains(ns) {
                graph.mark_wildcard(target_file, Vec::new());
            } else if let Some(props) = extraction.member_accesses.get(ns)
                && !props.is_empty()
            {
                for prop in props {
                    graph.mark_symbol(target_file.clone(), Vec::new(), prop.clone());
                }
            } else {
                graph.mark_wildcard(target_file, Vec::new());
            }
        }
    }

    for reexp in &extraction.js_reexports {
        let raw = RawImport {
            specifier: reexp.specifier.clone(),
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

        if reexp.is_bare_wildcard {
            graph.mark_wildcard(target_file, Vec::new());
            continue;
        }

        for (exported, orig) in &reexp.named_pairs {
            let from = SymbolKey {
                file: caller_path.to_string(),
                mod_path: Vec::new(),
                symbol: exported.clone(),
            };
            let target = SymbolKey {
                file: target_file.clone(),
                mod_path: Vec::new(),
                symbol: orig.clone(),
            };
            if target != from {
                graph.add_edge(from, ReexportTarget::Symbol(target));
            }
        }

        if let Some(ns_name) = &reexp.namespace_export {
            let from = SymbolKey {
                file: caller_path.to_string(),
                mod_path: Vec::new(),
                symbol: ns_name.clone(),
            };
            graph.add_edge(
                from,
                ReexportTarget::Wildcard(ModuleKey {
                    file: target_file,
                    mod_path: Vec::new(),
                }),
            );
        }
    }
}

fn has_local_identifier_use(item: &ReExportItem, extraction: &FileExtraction) -> bool {
    // Same-file usage inside the re-export's own inline module (or any child inline module, such as
    // `#[cfg(test)] mod tests`): Rust `pub use` also brings the symbol into local scope.
    extraction
        .local_identifiers
        .iter()
        .any(|(mod_path, idents)| {
            mod_path.starts_with(&item.module_path) && idents.contains(&item.symbol)
        })
}

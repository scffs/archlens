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
use crate::error::Result;
use crate::language::Language;
use crate::paths::build_glob_set;
use crate::resolver::{
    BuiltinResolvers, ImportResolver, ProjectIndex, ResolveOutcome, RustModulePaths, rust,
};
use crate::scanner;

use self::extract::{
    BindingScope, FileExtraction, ReExportItem, RustRef, ScopedPathRef, extract_file,
};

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

struct RustCaller {
    file: String,
    modules: Vec<String>,
    references: Vec<RustRef>,
    scoped: Vec<ScopedPathRef>,
}

type LocalModuleBindings<'a> = HashMap<(&'a [String], &'a str), Vec<String>>;

type ExportsByName<'a> = HashMap<(&'a str, &'a str), Vec<&'a SymbolKey>>;

#[derive(Debug, Default)]
struct UsageGraph {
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
    let mut index = ProjectIndex::from_paths(
        &config.root,
        scanned
            .iter()
            .map(|file| (file.rel_path.as_str(), file.language)),
    );
    let resolvers = BuiltinResolvers::new(&config.root);
    let mut graph = UsageGraph::default();
    let mut test_files = HashSet::new();
    // A bare module name must occur in a scanned path or be a workspace
    // crate. The extractor already qualifies declared children (including
    // #[path] overrides) with self:: and follows local use aliases.
    let mut roots = HashSet::from(["self", "super", "crate"]);
    roots.extend(index.rust_crates.keys().map(String::as_str));
    roots.extend(
        scanned
            .iter()
            .filter_map(|file| file.rel_path.strip_suffix(".rs"))
            .flat_map(|path| path.split('/')),
    );
    let mut module_paths = RustModulePaths::default();
    let mut rust_callers = Vec::new();
    let mut reexports = Vec::new();
    let mut reexports_by_module: HashMap<ModuleKey, Vec<SymbolKey>> = HashMap::new();

    scanner::process_sources(
        &scanned,
        |file, source| extract_file(&file.rel_path, source, file.language, &roots),
        |file, extraction| {
            let caller = &file.rel_path;
            for item in &extraction.reexports {
                if has_local_identifier_use(item, &extraction) {
                    graph.used_symbols.insert(item.key());
                }
            }

            match file.language {
                Language::Rust => {
                    for name in &extraction.test_modules {
                        test_files.extend(rust::collect_cfg_test_mod_files(
                            &index.known_files,
                            caller,
                            name,
                        ));
                    }
                    if !extraction.rust_module_paths.is_empty() {
                        module_paths.register(caller, extraction.rust_module_paths);
                    }
                    rust_callers.push(RustCaller {
                        file: caller.clone(),
                        modules: extraction.rust_modules,
                        references: extraction.rust_refs,
                        scoped: extraction.scoped_paths,
                    });
                }
                Language::TypeScript | Language::JavaScript | Language::Vue => {
                    let resolver = resolvers.for_language(file.language);
                    collect_js_ts_usages(&index, resolver, caller, &extraction, &mut graph);
                }
                Language::Python | Language::Go => return,
            }
            reexports.extend(extraction.reexports);
        },
    )?;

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

    index.rust_module_paths = module_paths;
    resolve_rust_callers(&mut index, rust_callers, &mut graph, &reexports_by_module);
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

fn resolve_rust_callers(
    index: &mut ProjectIndex,
    callers: Vec<RustCaller>,
    graph: &mut UsageGraph,
    reexports: &HashMap<ModuleKey, Vec<SymbolKey>>,
) {
    // Declarations can be scanned after their callers. Connect them before
    // resolving imports so that each source needs only one parse.
    index.connect_rust_modules(callers.iter().flat_map(|caller| {
        caller
            .modules
            .iter()
            .map(|name| (caller.file.as_str(), name.as_str()))
    }));
    connect_module_bindings(index, &callers);

    let mut by_name = ExportsByName::new();
    for key in reexports.values().flatten() {
        by_name
            .entry((&key.file, &key.symbol))
            .or_default()
            .push(key);
    }
    for caller in callers {
        collect_rust_usages(index, &caller, graph, &by_name);
    }
}

fn connect_module_bindings(index: &mut ProjectIndex, callers: &[RustCaller]) {
    // File imports are visible to their descendants. Only unrestricted
    // pub use declarations can supply names for another crate.
    let mut imports = HashMap::new();
    let mut public = Vec::new();
    for caller in callers {
        let mut bindings = HashMap::new();
        for r in &caller.references {
            let Some(name) = r.local_binding.as_deref() else {
                continue;
            };
            match r.scope {
                BindingScope::Local => continue,
                BindingScope::Public => public.push((caller.file.as_str(), name)),
                BindingScope::File | BindingScope::Restricted => {}
            }
            bindings
                .entry(Box::<str>::from(name))
                .and_modify(|previous| *previous = None)
                .or_insert_with(|| Some(r.specifier.as_str().into()));
        }
        if !bindings.is_empty() {
            imports.insert(caller.file.clone(), bindings);
        }
    }
    index.connect_rust_bindings(&imports, public);
}

// Probe the declared names as each path is resolved. Neither unrelated
// paths nor a copy of every possible prefix needs to live in the graph.
fn match_rust_path(
    graph: &mut UsageGraph,
    by_name: &ExportsByName<'_>,
    file: &str,
    segments: &[String],
    first_symbol: usize,
    forwarded_by: Option<&SymbolKey>,
) {
    for (depth, name) in segments.iter().enumerate().skip(first_symbol) {
        match_rust_symbol(graph, by_name, file, &segments[..depth], name, forwarded_by);
    }
}

fn match_rust_symbol(
    graph: &mut UsageGraph,
    by_name: &ExportsByName<'_>,
    file: &str,
    module: &[String],
    name: &str,
    forwarded_by: Option<&SymbolKey>,
) {
    let Some(target) = by_name
        .get(&(file, name))
        .and_then(|keys| keys.iter().copied().find(|key| key.mod_path == module))
    else {
        return;
    };
    if let Some(from) = forwarded_by {
        if target != from {
            graph.add_edge(from.clone(), ReexportTarget::Symbol(target.clone()));
        }
    } else {
        graph.used_symbols.insert(target.clone());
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

fn collect_rust_usages(
    index: &ProjectIndex,
    caller: &RustCaller,
    graph: &mut UsageGraph,
    by_name: &ExportsByName<'_>,
) {
    let caller_path = caller.file.as_str();
    let mut local_module_bindings = LocalModuleBindings::new();

    for r in &caller.references {
        let path = crate::inline_modules::file_relative_path(&r.in_mod_path, &r.specifier);
        let forwarded_by = r.reexport_symbol.as_ref().map(|name| SymbolKey {
            file: caller_path.to_string(),
            mod_path: r.in_mod_path.clone(),
            symbol: name.clone(),
        });
        let Some((target_file, tail_owned, is_wildcard)) = rust::resolve_rust_usage(
            index,
            caller_path,
            &path,
            Some(&mut |file, alias| {
                match_rust_symbol(graph, by_name, file, &[], alias, forwarded_by.as_ref());
            }),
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
                .entry((&r.in_mod_path, binding))
                .or_default()
                .push(path.into_owned());
        }

        match_rust_path(
            graph,
            by_name,
            &target_file,
            &tail_owned,
            0,
            forwarded_by.as_ref(),
        );
    }

    // Resolve `binding::Symbol` or `binding::submod::Symbol` for imported modules/namespaces,
    // searching from the innermost enclosing inline module up to the file root.
    for scoped in &caller.scoped {
        let Some((first, rest)) = scoped.segments.split_first() else {
            continue;
        };
        let Some(targets) =
            resolve_scoped_binding(&local_module_bindings, &scoped.in_mod_path, first)
        else {
            continue;
        };
        // A child after an alias can be a separate file with its own
        // #[path]. Resolve the whole spelling in the importing file.
        let suffix = rest.join("::");
        for prefix in targets {
            let path = format!("{prefix}::{suffix}");
            let Some((file, segments, _)) = rust::resolve_rust_usage(
                index,
                caller_path,
                &path,
                Some(&mut |file, alias| {
                    match_rust_symbol(graph, by_name, file, &[], alias, None);
                }),
            ) else {
                continue;
            };
            let first_symbol = segments.len().saturating_sub(rest.len());
            match_rust_path(graph, by_name, &file, &segments, first_symbol, None);
        }
    }
}

fn resolve_scoped_binding<'a>(
    bindings: &'a LocalModuleBindings<'_>,
    in_mod_path: &'a [String],
    name: &'a str,
) -> Option<&'a Vec<String>> {
    for depth in (0..=in_mod_path.len()).rev() {
        let key = (&in_mod_path[..depth], name);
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

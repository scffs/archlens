use std::collections::HashSet;
use std::path::Path;

use tree_sitter::{Node, Parser};

use crate::domain::model::{ImportKind, RawImport};
use crate::paths::{join_posix, parent_dir, path_is_under};
use crate::resolver::index::{PackageManifest, ProjectIndex, ResolveOutcome, RustCrateInfo};

#[derive(Debug)]
pub(crate) struct AliasedReExport {
    pub(crate) specifier: String,
    pub(crate) alias: String,
    pub(crate) line: usize,
}

#[derive(Debug, Default)]
pub(crate) struct RustResolutionSymbols {
    pub(crate) extra_decls: Vec<String>,
    pub(crate) aliased_reexports: Vec<AliasedReExport>,
}

/// Extract additional top-level symbol names needed for import/re-export resolution
/// (concrete `type` aliases, `const`, `static`, `macro_rules!`) and aliased `pub use ... as Alias`
/// entries without altering `ParsedFile::declarations` or `ParsedFile::raw_imports`.
pub(crate) fn extract_rust_resolution_symbols(source: &str) -> RustResolutionSymbols {
    let mut out = RustResolutionSymbols::default();
    let mut parser = Parser::new();
    if parser
        .set_language(&tree_sitter_rust::LANGUAGE.into())
        .is_err()
    {
        return out;
    }
    if let Some(tree) = parser.parse(source, None) {
        walk_resolution_symbols(tree.root_node(), source, &mut out);
    }
    out
}

fn node_text<'a>(node: Node<'_>, source: &'a str) -> &'a str {
    source.get(node.byte_range()).unwrap_or("")
}

fn walk_resolution_symbols(container: Node<'_>, source: &str, out: &mut RustResolutionSymbols) {
    let mut cursor = container.walk();
    let mut pending_cfg_test = false;

    for child in container.children(&mut cursor) {
        let kind = child.kind();

        if kind == "attribute_item" {
            if is_cfg_test_attr(child, source) {
                pending_cfg_test = true;
            }
            continue;
        }

        if matches!(
            kind,
            "line_comment" | "block_comment" | "inner_attribute_item"
        ) {
            continue;
        }

        let skip_test_item = pending_cfg_test;
        pending_cfg_test = false;
        if skip_test_item {
            continue;
        }

        match kind {
            "type_item" | "const_item" | "static_item" | "macro_definition" => {
                if let Some(name_node) = child.child_by_field_name("name") {
                    let name = node_text(name_node, source).trim();
                    if !name.is_empty() {
                        out.extra_decls.push(name.to_string());
                    }
                }
            }
            "use_declaration" => {
                let mut uc = child.walk();
                let is_pub = child
                    .children(&mut uc)
                    .any(|c| c.kind() == "visibility_modifier");
                if is_pub && let Some(arg) = child.child_by_field_name("argument") {
                    let line = child.start_position().row + 1;
                    let mut expanded = Vec::new();
                    expand_use_tree_with_aliases(arg, source, &[], &mut expanded);
                    for (specifier, alias) in expanded {
                        if !specifier.is_empty()
                            && let Some(alias) = alias
                        {
                            out.aliased_reexports.push(AliasedReExport {
                                specifier,
                                alias,
                                line,
                            });
                        }
                    }
                }
            }
            "mod_item" => {
                if let Some(body) = child.child_by_field_name("body") {
                    let mod_name = child
                        .child_by_field_name("name")
                        .map_or("", |n| node_text(n, source));
                    if !matches!(mod_name, "tests" | "test") {
                        walk_resolution_symbols(body, source, out);
                    }
                }
            }
            _ => {}
        }
    }
}

fn expand_use_tree_with_aliases(
    node: Node<'_>,
    source: &str,
    prefix: &[String],
    out: &mut Vec<(String, Option<String>)>,
) {
    match node.kind() {
        "identifier" | "crate" | "super" | "self" => {
            let seg = node_text(node, source).trim().to_string();
            let mut path = prefix.to_vec();
            if seg != "self" {
                path.push(seg);
            }
            out.push((path.join("::"), None));
        }
        "scoped_identifier" => {
            let mut path = prefix.to_vec();
            collect_path_segments(node, source, &mut path);
            out.push((path.join("::"), None));
        }
        "use_as_clause" => {
            let alias = node
                .child_by_field_name("alias")
                .map(|n| node_text(n, source).trim().to_string())
                .filter(|s| !s.is_empty());
            if let Some(path_node) = node.child_by_field_name("path") {
                let before = out.len();
                expand_use_tree_with_aliases(path_node, source, prefix, out);
                for (_, item_alias) in &mut out[before..] {
                    item_alias.clone_from(&alias);
                }
            }
        }
        "scoped_use_list" => {
            let mut new_prefix = prefix.to_vec();
            if let Some(path_node) = node.child_by_field_name("path") {
                collect_path_segments(path_node, source, &mut new_prefix);
            }
            if let Some(list_node) = node.child_by_field_name("list") {
                expand_use_tree_with_aliases(list_node, source, &new_prefix, out);
            }
        }
        "use_list" => {
            let mut cursor = node.walk();
            for child in node.named_children(&mut cursor) {
                expand_use_tree_with_aliases(child, source, prefix, out);
            }
        }
        _ => {}
    }
}

fn collect_path_segments(node: Node<'_>, source: &str, out: &mut Vec<String>) {
    match node.kind() {
        "identifier" | "crate" | "super" | "self" | "type_identifier" => {
            let seg = node_text(node, source).trim();
            if !seg.is_empty() {
                out.push(seg.to_string());
            }
        }
        "scoped_identifier" | "scoped_type_identifier" => {
            if let Some(path_node) = node.child_by_field_name("path") {
                collect_path_segments(path_node, source, out);
            }
            if let Some(name_node) = node.child_by_field_name("name") {
                collect_path_segments(name_node, source, out);
            }
        }
        _ => {}
    }
}

fn is_cfg_test_attr(node: Node<'_>, source: &str) -> bool {
    let Some(attr) = node.named_child(0) else {
        return false;
    };
    let Some(name) = attr.named_child(0) else {
        return false;
    };
    let Some(args) = attr.child_by_field_name("arguments") else {
        return false;
    };
    node_text(name, source) == "cfg" && cfg_token_tree_contains_test(args, source)
}

fn cfg_token_tree_contains_test(tree: Node<'_>, source: &str) -> bool {
    let mut cursor = tree.walk();
    let mut children = tree.named_children(&mut cursor).peekable();
    while let Some(child) = children.next() {
        if child.kind() == "identifier" {
            match node_text(child, source) {
                "test" => return true,
                "all" | "any" => {
                    if let Some(sub) = children.next()
                        && cfg_token_tree_contains_test(sub, source)
                    {
                        return true;
                    }
                }
                _ => {}
            }
        }
    }
    false
}

/// Parse a `Cargo.toml` manifest if it defines a `[package]`.
pub fn load_cargo_manifest<S: std::hash::BuildHasher>(
    abs_path: &Path,
    dir: &str,
    known_files: &HashSet<String, S>,
) -> Option<(PackageManifest, RustCrateInfo)> {
    let raw = std::fs::read_to_string(abs_path).ok()?;
    let value: toml::Value = toml::from_str(&raw).ok()?;
    let package = value.get("package")?.as_table()?;
    let pkg_name = package.get("name")?.as_str()?.to_string();

    let lib_name = value
        .get("lib")
        .and_then(|v| v.get("name"))
        .and_then(toml::Value::as_str)
        .map_or_else(|| pkg_name.replace('-', "_"), ToString::to_string);

    let lib_path_custom = value
        .get("lib")
        .and_then(|v| v.get("path"))
        .and_then(toml::Value::as_str)
        .map(|p| join_posix(dir, p));

    let default_lib = join_posix(dir, "src/lib.rs");
    let lib_entry = lib_path_custom
        .filter(|p| known_files.contains(p))
        .or_else(|| known_files.contains(&default_lib).then_some(default_lib));

    let default_bin = join_posix(dir, "src/main.rs");
    let bin_entry = known_files.contains(&default_bin).then_some(default_bin);

    let src_dir = lib_entry
        .as_deref()
        .or(bin_entry.as_deref())
        .map_or_else(|| join_posix(dir, "src"), parent_dir);

    let manifest = PackageManifest {
        name: pkg_name,
        dir: dir.to_string(),
    };
    let crate_info = RustCrateInfo {
        crate_ident: lib_name.replace('-', "_"),
        dir: dir.to_string(),
        src_dir,
        lib_entry,
        bin_entry,
    };

    Some((manifest, crate_info))
}

/// Collect all known file paths belonging to a `#[cfg(test)] mod <mod_name>;` subtree.
pub fn collect_cfg_test_mod_files<S: std::hash::BuildHasher>(
    known_files: &HashSet<String, S>,
    from_file: &str,
    mod_name: &str,
) -> Vec<String> {
    let mut matched = Vec::new();
    let bases = [current_module_dir(from_file), parent_dir(from_file)];

    for base in bases {
        let single = join_posix(&base, &format!("{mod_name}.rs"));
        let subdir = join_posix(&base, mod_name);

        if known_files.contains(&single) {
            matched.push(single);
        }
        for file in known_files {
            if path_is_under(file, &subdir) {
                matched.push(file.clone());
            }
        }
        if !matched.is_empty() {
            break;
        }
    }

    matched
}

/// Resolve a Rust `use` or `mod` specifier to an internal file or external crate.
pub fn resolve_rust_import(
    index: &ProjectIndex,
    from_file: &str,
    raw: &RawImport,
) -> ResolveOutcome {
    resolve_rust_import_inner(index, from_file, raw, true)
}

/// Resolve a Rust import without following re-export tables (used when building the re-export table).
pub fn resolve_rust_import_direct(
    index: &ProjectIndex,
    from_file: &str,
    raw: &RawImport,
) -> ResolveOutcome {
    resolve_rust_import_inner(index, from_file, raw, false)
}

enum RustPathMatch<'a> {
    /// Matched a concrete module file with trailing item/submodule segments.
    Module { file: String, tail: &'a [&'a str] },
    /// Fell back to the enclosing crate entry (`lib.rs`/`main.rs`) for `crate::...`.
    CrateEntry { entry: String, tail: &'a [&'a str] },
    /// Fell back to `from_file` itself for `self::...`.
    SelfFile { file: String, tail: &'a [&'a str] },
    /// Fell back to a parent module file (`super::...`) or external workspace crate entry.
    DirectFile { file: String, tail: &'a [&'a str] },
    /// Looks crate-local (`crate::`, `self::`, `super::`) but no matching file was found.
    UnresolvedLocal,
    /// Unmatched leading identifier (third-party / stdlib crate).
    External(&'a str),
}

fn resolve_rust_path_core<'a>(
    index: &ProjectIndex,
    from_file: &str,
    segments: &'a [&'a str],
) -> RustPathMatch<'a> {
    match segments[0] {
        "crate" => {
            let (src_dir, entry) = integration_test_crate_root(index, from_file).map_or_else(
                || {
                    (
                        crate_src_dir_for(index, from_file),
                        crate_entry_file_for(index, from_file),
                    )
                },
                |(dir, main_file)| (dir, Some(main_file)),
            );
            if let Some((file, tail)) =
                resolve_module_segments_with_tail(index, &src_dir, &segments[1..])
            {
                return RustPathMatch::Module { file, tail };
            }
            if let Some(entry) = entry {
                return RustPathMatch::CrateEntry {
                    entry,
                    tail: &segments[1..],
                };
            }
            RustPathMatch::UnresolvedLocal
        }
        "self" => {
            let mod_dir = current_module_dir(from_file);
            if let Some((file, tail)) =
                resolve_module_segments_with_tail(index, &mod_dir, &segments[1..])
            {
                return RustPathMatch::Module { file, tail };
            }
            if index.known_files.contains(from_file) {
                return RustPathMatch::SelfFile {
                    file: from_file.to_string(),
                    tail: &segments[1..],
                };
            }
            RustPathMatch::UnresolvedLocal
        }
        "super" => {
            let mut ups = 0usize;
            while ups < segments.len() && segments[ups] == "super" {
                ups += 1;
            }
            let mut base = current_module_dir(from_file);
            for _ in 0..ups {
                base = parent_dir(&base);
            }
            if let Some((file, tail)) =
                resolve_module_segments_with_tail(index, &base, &segments[ups..])
            {
                return RustPathMatch::Module { file, tail };
            }
            // Parent module file itself (e.g. `use super::SharedType;`).
            for candidate in [
                format!("{base}.rs"),
                join_posix(&base, "mod.rs"),
                join_posix(&base, "lib.rs"),
                join_posix(&base, "main.rs"),
            ] {
                if index.known_files.contains(&candidate) {
                    return RustPathMatch::DirectFile {
                        file: candidate,
                        tail: &segments[ups..],
                    };
                }
            }
            RustPathMatch::UnresolvedLocal
        }
        first => {
            if let Some(krate) = index.rust_crates.get(first) {
                if let Some((file, tail)) =
                    resolve_module_segments_with_tail(index, &krate.src_dir, &segments[1..])
                {
                    return RustPathMatch::Module { file, tail };
                }
                if let Some(entry) = krate.lib_entry.clone().or_else(|| krate.bin_entry.clone()) {
                    return RustPathMatch::DirectFile {
                        file: entry,
                        tail: &segments[1..],
                    };
                }
            }
            // Local child module path without `self::`/`crate::` prefix (common in `main.rs` / `lib.rs`,
            // e.g. `controllers::setup::openapi()` or `telemetry::init(...)`).
            let mod_dir = current_module_dir(from_file);
            if let Some((file, tail)) = resolve_module_segments_with_tail(index, &mod_dir, segments)
            {
                return RustPathMatch::Module { file, tail };
            }
            RustPathMatch::External(first)
        }
    }
}

/// Resolve a Rust path specifier directly to its target file plus any remaining path segments
/// (inline submodules and/or symbol name) and whether the path ended with `::*`.
///
/// Unlike [`resolve_rust_import`], this never follows re-export chains so callers can identify
/// which re-exporting file and inline module a reference passed through.
pub fn resolve_rust_import_with_tail(
    index: &ProjectIndex,
    from_file: &str,
    specifier: &str,
) -> Option<(String, Vec<String>, bool)> {
    let cleaned = specifier.trim_start_matches("::");
    let is_wildcard = cleaned == "*" || cleaned.ends_with("::*");
    let segments: Vec<&str> = cleaned
        .split("::")
        .filter(|s| !s.is_empty() && *s != "*")
        .collect();
    if segments.is_empty() {
        return None;
    }

    let (file, tail) = match resolve_rust_path_core(index, from_file, &segments) {
        RustPathMatch::Module { file, tail }
        | RustPathMatch::SelfFile { file, tail }
        | RustPathMatch::DirectFile { file, tail } => (file, tail),
        RustPathMatch::CrateEntry { entry, tail } => (entry, tail),
        RustPathMatch::UnresolvedLocal | RustPathMatch::External(_) => return None,
    };

    let owned_tail = tail.iter().map(|s| (*s).to_string()).collect();
    Some((file, owned_tail, is_wildcard))
}

fn resolve_rust_import_inner(
    index: &ProjectIndex,
    from_file: &str,
    raw: &RawImport,
    follow_reexports: bool,
) -> ResolveOutcome {
    if raw.kind == ImportKind::ModuleDecl
        && let Some(mod_name) = raw.specifier.strip_prefix("mod::")
    {
        return resolve_mod_decl(index, from_file, mod_name);
    }

    let cleaned = raw.specifier.trim_start_matches("::");
    let segments: Vec<&str> = cleaned
        .split("::")
        .filter(|s| !s.is_empty() && *s != "*")
        .collect();
    if segments.is_empty() {
        return ResolveOutcome::External(String::new());
    }

    let (file, tail, require_symbol) = match resolve_rust_path_core(index, from_file, &segments) {
        RustPathMatch::Module { file, tail } | RustPathMatch::DirectFile { file, tail } => {
            (file, tail, false)
        }
        // A crate entry is only a fallback. A blind match creates false cycles.
        RustPathMatch::CrateEntry { entry, tail } => (entry, tail, true),
        RustPathMatch::SelfFile { .. } | RustPathMatch::UnresolvedLocal => {
            return ResolveOutcome::Unresolved(raw.specifier.clone());
        }
        RustPathMatch::External(first) => return ResolveOutcome::External(first.to_string()),
    };

    // When indexing a direct re-export, record the module even if the crate
    // root exports the name via another facade. Its table is not built yet.
    if follow_reexports
        && let Some(&symbol) = tail.first()
        && !index.file_declares_symbol(&file, symbol)
    {
        if let Some(target) = resolve_reexport_symbol(index, &file, symbol) {
            return ResolveOutcome::Internal(target.to_owned());
        }
        if require_symbol {
            return ResolveOutcome::Unresolved(raw.specifier.clone());
        }
    }
    ResolveOutcome::Internal(file)
}

fn integration_test_crate_root(index: &ProjectIndex, from_file: &str) -> Option<(String, String)> {
    let parts: Vec<&str> = from_file.split('/').collect();
    for (i, &seg) in parts.iter().enumerate() {
        if seg == "tests" && i + 2 < parts.len() {
            let test_dir = parts[..=i + 1].join("/");
            let main_rs = join_posix(&test_dir, "main.rs");
            if index.known_files.contains(&main_rs) {
                return Some((test_dir, main_rs));
            }
        }
    }
    None
}

fn resolve_reexport_symbol<'a>(
    index: &'a ProjectIndex,
    file: &'a str,
    symbol: &'a str,
) -> Option<&'a str> {
    let mut pending = vec![(file, symbol)];
    let mut seen = HashSet::new();
    let mut named_target = None;
    while let Some((file, symbol)) = pending.pop() {
        if !seen.insert((file, symbol)) {
            continue;
        }
        if index.file_declares_symbol(file, symbol) {
            return Some(file);
        }
        let key = (file.to_owned(), symbol.to_owned());
        if let Some(target) = index.reexports.get(&key) {
            let original = index
                .reexport_originals
                .get(&key)
                .map_or(symbol, String::as_str);
            named_target = Some(target.as_str());
            pending.push((target, original));
        } else if let Some(wildcards) = index.wildcard_reexports.get(file) {
            // Search wildcard branches in source order but never infer a match
            // from a wildcard alone.
            pending.extend(wildcards.iter().rev().map(|path| (path.as_str(), symbol)));
        }
    }
    // A named re-export may target a macro-generated item without a declaration.
    named_target
}

fn resolve_mod_decl(index: &ProjectIndex, from_file: &str, mod_name: &str) -> ResolveOutcome {
    let mod_dir = current_module_dir(from_file);
    let primary_candidates = [
        join_posix(&mod_dir, &format!("{mod_name}.rs")),
        join_posix(&mod_dir, &format!("{mod_name}/mod.rs")),
    ];
    for candidate in primary_candidates {
        if index.known_files.contains(&candidate) {
            return ResolveOutcome::Internal(candidate);
        }
    }

    let dir = parent_dir(from_file);
    for candidate in [
        join_posix(&dir, &format!("{mod_name}.rs")),
        join_posix(&dir, &format!("{mod_name}/mod.rs")),
    ] {
        if index.known_files.contains(&candidate) {
            return ResolveOutcome::Internal(candidate);
        }
    }

    ResolveOutcome::Unresolved(format!("mod {mod_name}"))
}

/// Directory containing child modules of `file_path`:
/// - `a/b/lib.rs`, `a/b/main.rs`, `a/b/mod.rs` -> `a/b`
/// - `a/b/foo.rs` -> `a/b/foo` (Rust 2018 submodule directory convention)
pub fn current_module_dir(file_path: &str) -> String {
    let file_name = file_path.rsplit('/').next().unwrap_or(file_path);
    if matches!(file_name, "lib.rs" | "main.rs" | "mod.rs") {
        parent_dir(file_path)
    } else if let Some(stem) = file_path.strip_suffix(".rs") {
        stem.to_string()
    } else {
        parent_dir(file_path)
    }
}

fn crate_src_dir_for(index: &ProjectIndex, from_file: &str) -> String {
    if let Some(krate) = index.enclosing_rust_crate(from_file) {
        return krate.src_dir.clone();
    }
    if let Some(idx) = from_file.find("/src/") {
        return from_file[..idx + 4].to_string();
    }
    if from_file.starts_with("src/") {
        return "src".to_string();
    }
    parent_dir(from_file)
}

fn crate_entry_file_for(index: &ProjectIndex, from_file: &str) -> Option<String> {
    if let Some(krate) = index.enclosing_rust_crate(from_file)
        && let Some(entry) = krate.lib_entry.clone().or_else(|| krate.bin_entry.clone())
    {
        return Some(entry);
    }
    let src = crate_src_dir_for(index, from_file);
    [join_posix(&src, "lib.rs"), join_posix(&src, "main.rs")]
        .into_iter()
        .find(|candidate| index.known_files.contains(candidate))
}

/// Longest-prefix matching of Rust path segments against `.rs` and `/mod.rs` files,
/// returning both the matched file and the trailing item segments.
fn resolve_module_segments_with_tail<'a>(
    index: &ProjectIndex,
    base_dir: &str,
    segments: &'a [&'a str],
) -> Option<(String, &'a [&'a str])> {
    // Probing every prefix copies a quadratic number of bytes. Budget
    // direct probes by index size so short paths never scan a wide workspace.
    let mut prefix_limit = index.known_files.len().isqrt().max(32);
    if segments.len() >= prefix_limit {
        // A real module can exceed the direct budget, but every identifier
        // contributes at least one byte to its filename. Custom paths with
        // relative components must be normalized by join_posix first.
        prefix_limit = if segments.iter().any(|name| name.contains(['.', '/'])) {
            segments.len()
        } else {
            index.known_files.iter().map(String::len).max()?
        };
    }
    let depth = segments.len().min(prefix_limit);
    for len in (1..=depth).rev() {
        let sub = segments[..len].join("/");
        let file_candidate = join_posix(base_dir, &format!("{sub}.rs"));
        if index.known_files.contains(&file_candidate) {
            return Some((file_candidate, &segments[len..]));
        }
        let mod_candidate = join_posix(base_dir, &format!("{sub}/mod.rs"));
        if index.known_files.contains(&mod_candidate) {
            return Some((mod_candidate, &segments[len..]));
        }
    }
    None
}

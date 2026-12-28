use std::collections::HashSet;
use std::path::Path;

use tree_sitter::{Node, Parser, Tree};

use super::module_paths::{ModuleImports, RustModulePaths};
use crate::domain::model::{ImportKind, RawImport};
pub use crate::inline_modules::current_module_dir;
use crate::paths::{join_posix, parent_dir, path_is_under};
use crate::resolver::index::{PackageManifest, ProjectIndex, ResolveOutcome, RustCrateInfo};

#[derive(Debug)]
pub(crate) struct AliasedReExport {
    pub(crate) specifier: String,
    pub(crate) alias: String,
    pub(crate) scope: String,
    pub(crate) line: usize,
}

#[derive(Debug, Default)]
pub(crate) struct RustResolutionSymbols {
    pub(crate) module_paths: Vec<(String, Option<String>)>,
    pub(super) imports: ModuleImports,
    pub(super) alias_references: Vec<(bool, RawImport)>,
    pub(crate) extra_decls: Vec<String>,
    pub(crate) local_bindings: HashSet<String>,
    pub(crate) aliased_reexports: Vec<AliasedReExport>,
}

/// Extract additional top-level symbol names needed for import/re-export resolution
/// (concrete `type` aliases, `const`, `static`, `macro_rules!`) and aliased `pub use ... as Alias`
/// entries without altering `ParsedFile::declarations` or `ParsedFile::raw_imports`.
pub(crate) fn extract_rust_resolution_symbols(
    file: &str,
    source: &str,
    imports: &[RawImport],
) -> RustResolutionSymbols {
    let mut parser = Parser::new();
    if parser
        .set_language(&tree_sitter_rust::LANGUAGE.into())
        .is_err()
    {
        return RustResolutionSymbols::default();
    }
    symbols_from_tree(parser.parse(source, None).as_ref(), file, source, imports)
}

pub(crate) fn symbols_from_tree(
    tree: Option<&Tree>,
    file: &str,
    source: &str,
    imports: &[RawImport],
) -> RustResolutionSymbols {
    let mut out = RustResolutionSymbols::default();
    if let Some(tree) = tree {
        let root = tree.root_node();
        walk_resolution_symbols(root, file, source, imports, &mut out);
        out.imports = local_module_imports(out.imports, imports);
        // An explicitly renamed module can start with an uppercase or non-ASCII
        // character. Normal type references such as Option::Some stay excluded.
        let aliases: HashSet<_> = out
            .imports
            .iter()
            .filter_map(|(name, path)| {
                let name = name.as_ref();
                let original = path.as_deref()?.rsplit("::").next()?;
                (name != original).then_some(name)
            })
            .filter(|name| !crate::rust_use::is_rust_path_candidate(name))
            .collect();
        if !aliases.is_empty() {
            out.alias_references = crate::rust_use::alias_references(root, source, &aliases);
        }
        let local: HashSet<_> = imports
            .iter()
            .filter_map(|raw| raw.specifier.strip_prefix("self::"))
            .filter_map(|path| path.split("::").next())
            .filter(|&name| name != "*")
            .collect();
        if !local.is_empty() {
            collect_local_bindings(root, source, &local, &mut out.local_bindings);
        }
    }
    out
}

// Only declared children and other imports can be bare prefixes of
// local module paths. Avoid retaining external paths in every parsed file.
fn local_module_imports(mut bindings: ModuleImports, imports: &[RawImport]) -> ModuleImports {
    let mut roots = HashSet::from(["crate", "self", "super"]);
    for raw in imports {
        if let Some(name) = raw.specifier.strip_prefix("mod::") {
            roots.insert(name.split('/').next().unwrap_or(name));
        } else if let Some(prefix) = raw.specifier.split("::").next()
            && bindings.contains_key(prefix)
        {
            roots.insert(prefix);
        }
    }
    bindings.retain(|_, path| {
        path.as_deref().is_none_or(|value| {
            let prefix = value.split_once("::").map_or(value, |(first, _)| first);
            roots.contains(prefix)
        })
    });
    bindings.shrink_to_fit();
    bindings
}

fn node_text<'a>(node: Node<'_>, source: &'a str) -> &'a str {
    source.get(node.byte_range()).unwrap_or("")
}

fn walk_resolution_symbols(
    container: Node<'_>,
    file: &str,
    source: &str,
    imports: &[RawImport],
    out: &mut RustResolutionSymbols,
) {
    let active_modules = std::cell::OnceCell::new();
    let test_imports = std::cell::OnceCell::new();
    let visit = |item: &crate::inline_modules::Item<'_, '_>| {
        if item.node.kind() == "mod_item" {
            if let Some((name, path)) = item.path_override(file, source) {
                // Use the parser's active declarations, including test modules
                // only when the caller asked to include them.
                let active = active_modules.get_or_init(|| {
                    imports
                        .iter()
                        .filter_map(|raw| {
                            raw.specifier
                                .strip_prefix("mod::")
                                .map(|name| (raw.line, name))
                        })
                        .collect::<HashSet<_>>()
                });
                if active.contains(&(item.node.start_position().row + 1, name.as_str())) {
                    out.module_paths.push((name, path));
                }
            }
            return;
        }
        let child = item.node;
        if item.test_only {
            if child.kind() != "use_declaration" {
                return;
            }
            let active = test_imports.get_or_init(|| {
                imports
                    .iter()
                    .map(|raw| (raw.line, raw.specifier.as_str()))
                    .collect::<HashSet<_>>()
            });
            collect_use_bindings(item, source, out, Some(active));
            return;
        }
        let kind = child.kind();
        match kind {
            "type_item" | "const_item" | "static_item" | "macro_definition" => {
                if let Some(name_node) = child.child_by_field_name("name") {
                    let name = node_text(name_node, source).trim();
                    if !name.is_empty() {
                        out.extra_decls.push(name.to_string());
                    }
                }
            }
            "use_declaration" => collect_use_bindings(item, source, out, None),
            _ => {}
        }
    };
    crate::inline_modules::for_each_item(container, source, false, visit);
}

fn collect_use_bindings(
    item: &crate::inline_modules::Item<'_, '_>,
    source: &str,
    out: &mut RustResolutionSymbols,
    active: Option<&HashSet<(usize, &str)>>,
) {
    let child = item.node;
    let Some(arg) = child.child_by_field_name("argument") else {
        return;
    };
    let mut cursor = child.walk();
    let public = child
        .children(&mut cursor)
        .any(|node| node.kind() == "visibility_modifier");
    let line = child.start_position().row + 1;
    let scope = if item.path.is_empty() {
        None
    } else if public {
        Some(item.path.join("::"))
    } else {
        return;
    };
    crate::rust_use::for_each_use(arg, source, |path, alias, _| {
        let Some(name) = alias.or_else(|| path.last().map(String::as_str)) else {
            return;
        };
        let mut specifier = path.join("::");
        item.bind_file_path(source, &mut specifier);
        if active.is_some_and(|uses| !uses.contains(&(line, specifier.as_str()))) {
            return;
        }
        let scope = if let Some(scope) = &scope {
            out.local_bindings.insert(item.path[0].clone());
            out.local_bindings.insert(scope.clone());
            scope.clone()
        } else {
            // Different conditional imports can occupy the same name.
            // Avoid guessing which one the compiler enables.
            if !matches!(name, "*" | "_") {
                out.imports
                    .entry(name.into())
                    .and_modify(|previous| *previous = None)
                    .or_insert_with(|| Some(specifier.as_str().into()));
            }
            if !public || alias.is_none() {
                return;
            }
            String::new()
        };
        out.aliased_reexports.push(AliasedReExport {
            specifier,
            alias: name.to_owned(),
            scope,
            line,
        });
    });
}

// Imports, inline modules and names introduced by item macros are
// visible to inline children. Do not expose them through wildcard re-exports.
fn collect_local_bindings(
    root: Node<'_>,
    source: &str,
    wanted: &HashSet<&str>,
    names: &mut HashSet<String>,
) {
    let mut remember = |name: &str| {
        if wanted.contains(name) {
            names.insert(name.to_owned());
        }
    };
    let mut cursor = root.walk();
    for child in root.named_children(&mut cursor) {
        match child.kind() {
            "mod_item" if child.child_by_field_name("body").is_some() => {
                if let Some(name) = child.child_by_field_name("name") {
                    remember(node_text(name, source));
                }
            }
            "use_declaration" => {
                if let Some(arg) = child.child_by_field_name("argument") {
                    crate::rust_use::for_each_use(arg, source, |path, alias, _| {
                        if let Some(name) = alias.or_else(|| path.last().map(String::as_str))
                            && !matches!(path, [first, last] if first == "self" && last == name)
                        {
                            remember(name);
                        }
                    });
                }
            }
            "macro_invocation" => collect_macro_bindings(child, source, &mut remember),
            _ => {}
        }
    }
}

// Read explicitly named items in a macro input without expanding the macro.
fn collect_macro_bindings(node: Node<'_>, source: &str, remember: &mut impl FnMut(&str)) {
    let mut cursor = node.walk();
    let Some(tokens) = node
        .named_children(&mut cursor)
        .find(|c| c.kind() == "token_tree")
    else {
        return;
    };
    let mut cursor = tokens.walk();
    for token in tokens.children(&mut cursor) {
        if matches!(token.kind(), "enum" | "struct" | "type" | "trait" | "fn")
            && let Some(name) = token.next_named_sibling()
            && name.kind() == "identifier"
        {
            remember(node_text(name, source));
        }
    }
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

/// Match a test-only module stem or the root-relative file from a literal `#[path]`.
pub fn collect_cfg_test_mod_files<S: std::hash::BuildHasher>(
    known_files: &HashSet<String, S>,
    from_file: &str,
    mod_name: &str,
) -> Vec<String> {
    // A literal #[path] names exactly one file. Its neighbors may be production modules.
    if Path::new(mod_name).extension().is_some() {
        return known_files.get(mod_name).cloned().into_iter().collect();
    }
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

impl<'a> RustPathMatch<'a> {
    fn file_and_tail(self) -> Option<(String, &'a [&'a str])> {
        match self {
            Self::Module { file, tail }
            | Self::SelfFile { file, tail }
            | Self::DirectFile { file, tail } => Some((file, tail)),
            Self::CrateEntry { entry, tail } => Some((entry, tail)),
            Self::UnresolvedLocal | Self::External(_) => None,
        }
    }
}

impl RustModulePaths {
    // Follow declarations in source namespaces. Each hop consumes part of
    // the import, including when a malformed module points back to itself.
    fn resolve<'a>(
        &self,
        index: &ProjectIndex,
        file: &str,
        segments: &'a [&'a str],
    ) -> Option<RustPathMatch<'a>> {
        let mut current = file;
        let mut tail = segments;
        let mut redirected = self.uses_parent(file);
        while let Some((name, rest)) = self.child(current, tail) {
            let Some(target) = name.and_then(|path| index.known_files.get(path)) else {
                return Some(RustPathMatch::UnresolvedLocal);
            };
            current = target;
            redirected |= self.uses_parent(target);
            tail = rest;
        }
        if redirected && tail.len() != segments.len() {
            return Some(RustPathMatch::Module {
                file: current.to_owned(),
                tail,
            });
        }
        None
    }
}

fn module_match<'a>(
    index: &ProjectIndex,
    owner: Option<&str>,
    base: &str,
    segments: &'a [&'a str],
) -> Option<RustPathMatch<'a>> {
    if let Some(file) = owner {
        let mapped = index.rust_module_paths.resolve(index, file, segments);
        if mapped.is_some() || index.rust_module_paths.uses_parent(file) {
            return mapped;
        }
    }
    resolve_module_segments_with_tail(index, base, segments)
        .map(|(file, tail)| RustPathMatch::Module { file, tail })
}

pub(super) fn crate_root(
    index: &ProjectIndex,
    from_file: &str,
) -> Option<(String, Option<String>)> {
    let context = match index.rust_module_paths.owner(from_file) {
        Some(owner) => owner.root.as_deref()?,
        None => from_file,
    };
    Some(integration_test_crate_root(index, context).map_or_else(
        || {
            (
                crate_src_dir_for(index, context),
                crate_entry_file_for(index, context),
            )
        },
        |(dir, main_file)| (dir, Some(main_file)),
    ))
}

pub(super) struct ParentModule<'a> {
    base: String,
    pub(super) file: Option<&'a str>,
    pub(super) inline_scope: &'a str,
}

pub(super) fn parent_module<'a>(
    index: &'a ProjectIndex,
    from_file: &'a str,
    ups: usize,
) -> Option<ParentModule<'a>> {
    let mut base = module_dir(index, from_file);
    let mut parent = Some(from_file);
    let mut inline_scope = "";
    for _ in 0..ups {
        // A single file can declare multiple levels of inline modules.
        // Each super consumes one module, even when the file stays the same.
        if !inline_scope.is_empty() {
            inline_scope = inline_scope.rsplit_once('/').map_or("", |(scope, _)| scope);
        } else if let Some(owner) = parent.and_then(|file| index.rust_module_paths.owner(file)) {
            let file = owner.parent.as_deref()?;
            inline_scope = &owner.inline_scope;
            parent = Some(file);
            base = module_dir(index, file);
        } else {
            base = parent_dir(&base);
            parent = [
                format!("{base}.rs"),
                join_posix(&base, "mod.rs"),
                join_posix(&base, "lib.rs"),
                join_posix(&base, "main.rs"),
            ]
            .iter()
            .find_map(|path| index.known_files.get(path).map(String::as_str));
        }
    }
    Some(ParentModule {
        base,
        file: parent,
        inline_scope,
    })
}

#[derive(Clone, Copy)]
enum ModuleLookup {
    // The unused-export API needs the binding site to count references.
    Binding,
    // Graph edges point at the module behind the binding.
    Target,
}

fn imported_module<'a>(
    index: &ProjectIndex,
    owner: &str,
    segments: &'a [&'a str],
    lookup: ModuleLookup,
) -> Option<RustPathMatch<'a>> {
    let (name, rest) = segments.split_first()?;
    let target = index
        .rust_module_paths
        .imports
        .get(owner)?
        .get(*name)?
        .as_ref();
    if matches!(lookup, ModuleLookup::Binding) {
        return Some(RustPathMatch::DirectFile {
            file: owner.to_owned(),
            tail: segments,
        });
    }
    // A named module wins over a guessed filename. Keep the next binding
    // visible to the caller and avoid probing the entire suffix at each hop.
    let next_binding = rest.first().is_some_and(|next| {
        index
            .rust_module_paths
            .imports
            .get(target)
            .is_some_and(|names| names.contains_key(*next))
    });
    if !next_binding {
        let dir = module_dir(index, target);
        if let Some(found) = module_match(index, Some(target), &dir, rest) {
            return Some(found);
        }
    }
    Some(RustPathMatch::Module {
        file: target.to_owned(),
        tail: rest,
    })
}

// A private import belongs to its module. Crossing a crate boundary uses
// the public re-export table instead.
fn local_module_match<'a>(
    index: &ProjectIndex,
    owner: Option<&str>,
    base: &str,
    segments: &'a [&'a str],
    lookup: ModuleLookup,
) -> Option<RustPathMatch<'a>> {
    owner
        .and_then(|file| imported_module(index, file, segments, lookup))
        .or_else(|| module_match(index, owner, base, segments))
}

fn resolve_rust_path_core<'a, 'path>(
    index: &'path ProjectIndex,
    from_file: &'path str,
    segments: &'a mut Vec<&'path str>,
    lookup: ModuleLookup,
) -> RustPathMatch<'a> {
    match segments[0] {
        "crate" => {
            let Some((src_dir, entry)) = crate_root(index, from_file) else {
                return RustPathMatch::UnresolvedLocal;
            };
            if let Some(found) =
                local_module_match(index, entry.as_deref(), &src_dir, &segments[1..], lookup)
            {
                return found;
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
            let mod_dir = module_dir(index, from_file);
            if let Some(found) =
                local_module_match(index, Some(from_file), &mod_dir, &segments[1..], lookup)
            {
                return found;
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
            let Some(parent) = parent_module(index, from_file, ups) else {
                return RustPathMatch::UnresolvedLocal;
            };
            let tail = if parent.inline_scope.is_empty() {
                &segments[ups..]
            } else {
                segments.splice(..ups, parent.inline_scope.split('/'));
                segments.as_slice()
            };
            if let Some(found) = local_module_match(index, parent.file, &parent.base, tail, lookup)
            {
                return found;
            }
            if let Some(file) = parent.file {
                return RustPathMatch::DirectFile {
                    file: file.to_owned(),
                    tail,
                };
            }
            RustPathMatch::UnresolvedLocal
        }
        first => {
            if let Some(found) = imported_module(index, from_file, segments, lookup) {
                return found;
            }
            if let Some(krate) = index.rust_crates.get(first) {
                let entry = krate.lib_entry.as_deref().or(krate.bin_entry.as_deref());
                // An exported module can have a namesake file that the crate
                // never declares. Private imports do not cross this boundary.
                if let Some(owner) = entry
                    && let Some(found) = imported_module(index, owner, &segments[1..], lookup)
                    && index
                        .reexports
                        .contains_key(&(owner.to_owned(), segments[1].to_owned()))
                {
                    return found;
                }
                if let Some(found) = module_match(index, entry, &krate.src_dir, &segments[1..]) {
                    return found;
                }
                if let Some(entry) = entry {
                    return RustPathMatch::DirectFile {
                        file: entry.to_owned(),
                        tail: &segments[1..],
                    };
                }
            }
            // Local child module path without `self::`/`crate::` prefix (common in `main.rs` / `lib.rs`,
            // e.g. `controllers::setup::openapi()` or `telemetry::init(...)`).
            let local = index
                .rust_local_bindings
                .get(from_file)
                .is_some_and(|names| names.contains(first));
            let mod_dir = match flat_test_dir(index, from_file) {
                // Other files directly under tests/ are independent binaries.
                Some(_) if !local => return RustPathMatch::External(first),
                Some(dir) => dir.to_owned(),
                None => module_dir(index, from_file),
            };
            if let Some(found) = module_match(index, Some(from_file), &mod_dir, segments) {
                return found;
            }
            if local {
                return RustPathMatch::SelfFile {
                    file: from_file.to_owned(),
                    tail: segments,
                };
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
    resolve_rust_usage(index, from_file, specifier, None)
}

type ModuleVisitor<'a> = dyn FnMut(&str, &str) + 'a;

/// With a visitor, follow re-exported modules and report each binding on
/// the way to the member. Otherwise return the first binding site.
pub(crate) fn resolve_rust_usage(
    index: &ProjectIndex,
    from_file: &str,
    specifier: &str,
    visit: Option<&mut ModuleVisitor<'_>>,
) -> Option<(String, Vec<String>, bool)> {
    let cleaned = specifier.trim_start_matches("::");
    let is_wildcard = cleaned == "*" || cleaned.ends_with("::*");
    let mut segments: Vec<&str> = cleaned
        .split("::")
        .filter(|s| !s.is_empty() && *s != "*")
        .collect();
    if segments.is_empty() {
        return None;
    }

    let prefix = segments[0];
    let (mut file, mut tail) =
        resolve_rust_path_core(index, from_file, &mut segments, ModuleLookup::Binding)
            .file_and_tail()?;
    if let Some(visit) = visit {
        // Each hop consumes at least the name of the module, even in a cycle.
        while let Some(found) = imported_module(index, &file, tail, ModuleLookup::Target) {
            if index.rust_crates.contains_key(prefix)
                && !index
                    .reexports
                    .contains_key(&(file.clone(), tail[0].to_owned()))
            {
                return None;
            }
            visit(&file, tail[0]);
            (file, tail) = found.file_and_tail()?;
        }
    }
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
    let mut segments: Vec<&str> = cleaned
        .split("::")
        .filter(|s| !s.is_empty() && *s != "*")
        .collect();
    if segments.is_empty() {
        return ResolveOutcome::External(String::new());
    }

    let resolved = resolve_rust_path_core(index, from_file, &mut segments, ModuleLookup::Target);
    let (file, tail, require_symbol) = match resolved {
        RustPathMatch::Module { file, tail } | RustPathMatch::DirectFile { file, tail } => {
            (file, tail, false)
        }
        // Neither the crate root nor the current file proves that a name
        // exists. Follow re-exports and keep unknown local imports visible.
        RustPathMatch::CrateEntry { entry, tail } => (entry, tail, true),
        RustPathMatch::SelfFile { file, tail } => {
            let local = tail.first().is_some_and(|name| {
                index
                    .rust_local_bindings
                    .get(&file)
                    .is_some_and(|names| names.contains(*name))
            });
            (file, tail, !local)
        }
        RustPathMatch::UnresolvedLocal => {
            return ResolveOutcome::Unresolved(raw.specifier.clone());
        }
        RustPathMatch::External(first) => return ResolveOutcome::External(first.to_string()),
    };

    if follow_reexports
        && let Some((module, name)) = scoped_name(index, &file, tail)
        && let Some(target) = resolve_reexport_symbol(index, &module, &name)
    {
        return ResolveOutcome::Internal(target.to_owned());
    }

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

// Inline scopes are distinct modules for name lookup. Only physical files
// can become targets in the resulting file graph.
pub(super) fn module_key(file: &str, scope: &str) -> String {
    if scope.is_empty() {
        file.to_owned()
    } else {
        format!("{file}::{scope}")
    }
}

fn scoped_name(index: &ProjectIndex, file: &str, tail: &[&str]) -> Option<(String, String)> {
    let [first, _, ..] = tail else { return None };
    let names = index.rust_local_bindings.get(file)?;
    if !names.contains(*first) {
        return None;
    }
    let path = tail.join("::");
    // Probe prefixes from the exported name toward the root. Bound the number
    // of probes by the known names, so a deep path with few scopes does not
    // repeatedly hash all of its segments.
    let scope = path
        .rmatch_indices("::")
        .take(names.len())
        .find_map(|(i, _)| names.get(&path[..i]))
        .or_else(|| {
            names
                .iter()
                .filter(|scope| {
                    path.strip_prefix(scope.as_str())
                        .is_some_and(|s| s.starts_with("::"))
                })
                .max_by_key(|scope| scope.len())
        })?;
    let suffix = path.strip_prefix(scope)?.strip_prefix("::")?;
    Some((
        module_key(file, scope),
        suffix.split("::").next()?.to_owned(),
    ))
}

pub(super) fn forwarded_name(
    index: &ProjectIndex,
    from: &str,
    target: &str,
    specifier: &str,
) -> Option<(String, String)> {
    if !index.rust_local_bindings.contains_key(target) {
        return None;
    }
    let mut parts: Vec<_> = specifier.split("::").filter(|p| !p.is_empty()).collect();
    if parts.is_empty() {
        return None;
    }
    let (file, tail) =
        resolve_rust_path_core(index, from, &mut parts, ModuleLookup::Target).file_and_tail()?;
    if file != target {
        return None;
    }
    scoped_name(index, target, tail)
}

fn integration_test_path<'a>(index: &ProjectIndex, file: &'a str) -> Option<(&'a str, &'a str)> {
    let (package, relative) = match file.strip_prefix("tests/") {
        Some(path) => ("", path),
        None => file.split_once("/tests/")?,
    };
    if index
        .enclosing_rust_crate(file)
        .is_some_and(|krate| krate.dir != package)
    {
        return None;
    }
    Some((file.strip_suffix(relative)?.strip_suffix('/')?, relative))
}

pub(super) fn flat_test_dir<'a>(index: &ProjectIndex, file: &'a str) -> Option<&'a str> {
    let (dir, relative) = integration_test_path(index, file)?;
    (!relative.contains('/')).then_some(dir)
}

// Cargo treats tests/name.rs as a crate root, so its children are siblings
// of the entry file, just as they are for tests/name/main.rs.
fn module_dir(index: &ProjectIndex, file: &str) -> String {
    if index.rust_module_paths.uses_parent(file) {
        return parent_dir(file);
    }
    flat_test_dir(index, file).map_or_else(|| current_module_dir(file), str::to_owned)
}

fn integration_test_crate_root(index: &ProjectIndex, from_file: &str) -> Option<(String, String)> {
    let (dir, relative) = integration_test_path(index, from_file)?;
    let Some((suite, _)) = relative.split_once('/') else {
        return Some((dir.to_owned(), from_file.to_owned()));
    };
    let suite_dir = join_posix(dir, suite);
    let main = join_posix(&suite_dir, "main.rs");
    if index.known_files.contains(&main) {
        return Some((suite_dir, main));
    }
    let flat = format!("{suite_dir}.rs");
    index
        .known_files
        .contains(&flat)
        .then(|| (dir.to_owned(), flat))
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
            if index.known_files.contains(target) {
                named_target = Some(target.as_str());
            }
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

pub(super) fn resolve_mod_decl(
    index: &ProjectIndex,
    from_file: &str,
    mod_name: &str,
) -> ResolveOutcome {
    if let Some(target) = index.rust_module_paths.declared(from_file, mod_name) {
        return target
            .as_ref()
            .and_then(|path| index.known_files.get(path))
            .map_or_else(
                || ResolveOutcome::Unresolved(format!("mod {mod_name}")),
                |path| ResolveOutcome::Internal(path.clone()),
            );
    }
    let mod_dir = module_dir(index, from_file);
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
    if let Some(krate) = index.enclosing_rust_crate(from_file) {
        if krate.bin_entry.as_deref() == Some(from_file) {
            return krate.bin_entry.clone();
        }
        if let Some(entry) = krate.lib_entry.as_ref().or(krate.bin_entry.as_ref()) {
            return Some(entry.clone());
        }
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

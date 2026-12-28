use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::path::Path;

use ignore::WalkBuilder;

use crate::domain::model::{ImportKind, Language, ParsedFile};
use crate::paths::{join_posix, normalize_rel_path, parent_dir};
use crate::resolver::dispatch::BuiltinResolvers;
use crate::resolver::index::{ImportResolver, ProjectIndex, ResolveOutcome};
use crate::resolver::module_paths::{ModuleImports, ResolvedImports};
use crate::resolver::rust::{AliasedReExport, extract_rust_resolution_symbols};
use crate::resolver::{go, js_ts, python, rust};

impl ProjectIndex {
    /// Build a repository index from `root` and the list of parsed source files.
    pub fn build(root: &Path, parsed_files: &[ParsedFile]) -> Self {
        let resolvers = BuiltinResolvers::new(root);
        Self::build_for_files(root, parsed_files.iter(), HashMap::new(), |file| {
            resolvers.for_language(file.language)
        })
    }

    pub(super) fn build_for_files<'a, 'r>(
        root: &Path,
        parsed_files: impl Iterator<Item = &'a ParsedFile> + Clone,
        mut rust_symbols: HashMap<String, rust::RustResolutionSymbols>,
        resolver_for: impl Fn(&ParsedFile) -> &'r dyn ImportResolver,
    ) -> Self {
        let mut index = Self::from_paths(
            root,
            parsed_files
                .clone()
                .map(|file| (file.path.as_str(), file.language)),
        );
        let mut rust_aliased_reexports: HashMap<String, Vec<AliasedReExport>> = HashMap::new();

        let mut rust_imports = HashMap::new();
        for pf in parsed_files.clone() {
            let mut decl_set: HashSet<String> =
                pf.declarations.iter().map(|d| d.name.clone()).collect();
            if pf.language == Language::Rust {
                // Files supplied directly or by custom parsers have no saved Rust syntax facts.
                let mut extra = rust_symbols.remove(&pf.path).unwrap_or_else(|| {
                    std::fs::read_to_string(root.join(&pf.path)).map_or_default(|source| {
                        extract_rust_resolution_symbols(&pf.path, &source, &pf.raw_imports)
                    })
                });
                decl_set.extend(extra.extra_decls);
                if !extra.imports.is_empty() {
                    rust_imports.insert(pf.path.clone(), extra.imports);
                }
                if !extra.alias_references.is_empty() {
                    index
                        .rust_module_paths
                        .alias_references
                        .insert(pf.path.clone(), extra.alias_references);
                }
                if !extra.module_paths.is_empty() {
                    index
                        .rust_module_paths
                        .register(&pf.path, extra.module_paths);
                }
                if rust::flat_test_dir(&index, &pf.path).is_some() {
                    for raw in &pf.raw_imports {
                        if let Some(name) = raw.specifier.strip_prefix("mod::") {
                            let child = name.split('/').next().unwrap_or(name);
                            extra.local_bindings.insert(child.to_owned());
                        }
                    }
                }
                if !extra.local_bindings.is_empty() {
                    index
                        .rust_local_bindings
                        .insert(pf.path.clone(), extra.local_bindings);
                }
                if !extra.aliased_reexports.is_empty() {
                    rust_aliased_reexports.insert(pf.path.clone(), extra.aliased_reexports);
                }
            }
            let abs_set: HashSet<String> = pf
                .declarations
                .iter()
                .filter(|d| d.is_abstract)
                .map(|d| d.name.clone())
                .collect();
            index.file_decls.insert(pf.path.clone(), decl_set);
            index.abstract_decls.insert(pf.path.clone(), abs_set);
        }
        index.connect_rust_modules(
            parsed_files
                .clone()
                .filter(|pf| pf.language == Language::Rust)
                .flat_map(|pf| {
                    pf.raw_imports.iter().filter_map(|raw| {
                        raw.specifier
                            .strip_prefix("mod::")
                            .map(|name| (pf.path.as_str(), name))
                    })
                }),
        );
        index.rust_module_paths.imports = module_imports(&index, &rust_imports);
        // Populate re-export index for Rust (`pub use`) and TS/JS (`export ... from`).
        index.build_reexport_table(parsed_files, resolver_for, &rust_aliased_reexports);

        index
    }

    pub(crate) fn connect_rust_modules<'a>(
        &mut self,
        declarations: impl Iterator<Item = (&'a str, &'a str)>,
    ) {
        // A conventional child can lead to a redirected file or be declared
        // inside one. Only declared children can shadow a symbol at that site.
        for (file, name) in declarations {
            if self.rust_module_paths.declared(file, name).is_none()
                && let ResolveOutcome::Internal(path) = rust::resolve_mod_decl(self, file, name)
            {
                self.rust_module_paths.link(file, name, path);
            }
        }
        self.rust_module_paths.connect_roots();
    }

    // The unused-export scan only needs re-export entries for modules.
    pub(crate) fn connect_rust_bindings<'a>(
        &mut self,
        imports: &HashMap<String, ModuleImports>,
        public: impl IntoIterator<Item = (&'a str, &'a str)>,
    ) {
        let modules = module_imports(self, imports);
        for (file, name) in public {
            if let Some(target) = modules.get(file).and_then(|names| names.get(name)) {
                self.reexports
                    .insert((file.to_owned(), name.to_owned()), target.to_string());
            }
        }
        self.rust_module_paths.imports = modules;
    }

    /// Build just the path and manifest information needed to resolve direct imports.
    pub(crate) fn from_paths<'a>(
        root: &Path,
        files: impl Iterator<Item = (&'a str, Language)>,
    ) -> Self {
        let mut index = Self::default();
        let mut py_roots = BTreeSet::new();
        py_roots.insert(String::new());
        for (path, language) in files {
            index.known_files.insert(path.to_owned());
            index
                .dir_files
                .entry(parent_dir(path))
                .or_default()
                .push(path.to_owned());
            if language == Language::Python {
                if let Some(idx) = path.find("/src/") {
                    py_roots.insert(path[..idx + 4].to_string());
                } else if path.starts_with("src/") {
                    py_roots.insert("src".to_string());
                }
            }
        }

        for files in index.dir_files.values_mut() {
            files.sort();
        }

        let mut tsconfig_entries = Vec::new();

        let walker = WalkBuilder::new(root)
            .standard_filters(true)
            .hidden(true)
            .filter_entry(|entry| {
                !matches!(entry.file_name().to_str(), Some("node_modules" | "target"))
            })
            .build();

        for entry_result in walker {
            let Ok(entry) = entry_result else {
                continue;
            };
            if !entry.file_type().is_some_and(|ft| ft.is_file()) {
                continue;
            }
            let path = entry.path();
            let Some(file_name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };

            let dir = normalize_rel_path(root, path.parent().unwrap_or(root));
            match file_name {
                "Cargo.toml" => {
                    if let Some((manifest, crate_info)) =
                        rust::load_cargo_manifest(path, &dir, &index.known_files)
                    {
                        index.packages.push(manifest);
                        index
                            .rust_crates
                            .insert(crate_info.crate_ident.clone(), crate_info.clone());
                        index.rust_crates_by_dir.push(crate_info);
                    }
                }
                "package.json" => {
                    if let Some((manifest, js_pkg)) = js_ts::load_package_json(path, &dir) {
                        index.packages.push(manifest);
                        index.js_packages.insert(js_pkg.name.clone(), js_pkg);
                    }
                }
                "tsconfig.json" | "jsconfig.json" | "tsconfig.app.json" => {
                    if let Some(tsconfig) = js_ts::load_tsconfig(root, path, &dir) {
                        tsconfig_entries.push((tsconfig_name_priority(file_name), tsconfig));
                    }
                }
                "pyproject.toml" => {
                    if let Some(manifest) = python::load_pyproject(path, &dir) {
                        index.packages.push(manifest);
                    }
                    py_roots.insert(dir.clone());
                    let src_sub = join_posix(&dir, "src");
                    py_roots.insert(src_sub);
                }
                "go.mod" => {
                    if let Some((manifest, go_mod)) = go::load_go_mod(path, &dir) {
                        index.packages.push(manifest);
                        index.go_modules.push(go_mod);
                    }
                }
                _ => {}
            }
        }

        index.packages.sort_by(|a, b| {
            b.dir
                .len()
                .cmp(&a.dir.len())
                .then_with(|| a.dir.cmp(&b.dir))
        });
        index.rust_crates_by_dir.sort_by(|a, b| {
            b.dir
                .len()
                .cmp(&a.dir.len())
                .then_with(|| a.dir.cmp(&b.dir))
        });
        tsconfig_entries.sort_by(|(prio_a, a), (prio_b, b)| {
            b.dir
                .len()
                .cmp(&a.dir.len())
                .then_with(|| a.dir.cmp(&b.dir))
                .then_with(|| b.paths.len().cmp(&a.paths.len()))
                .then_with(|| b.has_base_url.cmp(&a.has_base_url))
                .then_with(|| prio_a.cmp(prio_b))
                .then_with(|| a.base_dir.cmp(&b.base_dir))
        });
        index.tsconfigs = tsconfig_entries.into_iter().map(|(_, cfg)| cfg).collect();
        index
            .go_modules
            .sort_by_key(|m| std::cmp::Reverse(m.module_path.len()));
        index.python_roots = py_roots.into_iter().collect();

        index
    }

    fn build_reexport_table<'a, 'r>(
        &mut self,
        parsed_files: impl Iterator<Item = &'a ParsedFile>,
        resolver_for: impl Fn(&ParsedFile) -> &'r dyn ImportResolver,
        rust_aliased_reexports: &HashMap<String, Vec<AliasedReExport>>,
    ) {
        let mut direct = Vec::new();
        let mut wildcards = Vec::new();

        for pf in parsed_files {
            // Match each import once. A use group can export the same path
            // under several names on the same line, in source order.
            let mut remaining_aliases = HashMap::new();
            if let Some(entries) = rust_aliased_reexports.get(&pf.path) {
                for entry in entries {
                    remaining_aliases
                        .entry((entry.line, entry.specifier.as_str()))
                        .or_insert_with(VecDeque::new)
                        .push_back(entry);
                }
            }

            for raw in &pf.raw_imports {
                if raw.kind != ImportKind::ReExport {
                    continue;
                }
                let aliased = remaining_aliases
                    .get_mut(&(raw.line, raw.specifier.as_str()))
                    .and_then(VecDeque::pop_front);
                let outcome = resolver_for(pf).resolve_reexport(self, &pf.path, raw);
                if let Some(ResolveOutcome::Internal(target)) = outcome
                    && self.known_files.contains(&target)
                {
                    let forwarded = if pf.language == Language::Rust {
                        rust::forwarded_name(self, &pf.path, &target, &raw.specifier)
                    } else {
                        None
                    };
                    let (target, original) = match forwarded {
                        Some((module, name)) => (module, Some(name)),
                        None if target == pf.path => continue,
                        None => (target, None),
                    };
                    if let Some(aliased) = aliased {
                        let facade = rust::module_key(&pf.path, &aliased.scope);
                        match aliased.alias.as_str() {
                            "*" => wildcards.push((facade, target)),
                            "_" => {}
                            _ => direct.push((
                                (facade, aliased.alias.clone()),
                                target,
                                original.or_else(|| raw.symbols.first().cloned()),
                            )),
                        }
                    } else if raw.specifier.ends_with("::*") || raw.symbols.is_empty() {
                        wildcards.push((pf.path.clone(), target));
                    } else {
                        for sym in &raw.symbols {
                            direct.push((
                                (pf.path.clone(), sym.clone()),
                                target.clone(),
                                original.clone(),
                            ));
                        }
                    }
                }
            }
        }

        for (key, target, original) in direct {
            if let Some(name) = original {
                self.reexport_originals.insert(key.clone(), name);
            }
            self.reexports.insert(key, target);
        }
        for (src, tgt) in wildcards {
            self.wildcard_reexports.entry(src).or_default().push(tgt);
        }
    }
}

// Only link named imports whose entire path leads to declared files.
// An enum or a function in a module does not introduce a new module.
fn declared_path<'a>(
    index: &'a ProjectIndex,
    mut file: &'a str,
    scope: &str,
    path: &str,
) -> Option<&'a str> {
    let segments: Vec<_> = scope
        .split('/')
        .chain(path.split("::"))
        .filter(|name| !name.is_empty())
        .collect();
    let mut tail = segments.as_slice();
    while !tail.is_empty() {
        let (target, rest) = index.rust_module_paths.child(file, tail)?;
        file = target?;
        tail = rest;
    }
    index.known_files.get(file).map(String::as_str)
}

fn module_imports(index: &ProjectIndex, uses: &HashMap<String, ModuleImports>) -> ResolvedImports {
    type Binding<'a> = (&'a str, &'a str);
    let mut result = ResolvedImports::new();
    let mut pending = HashMap::<Binding<'_>, Vec<(Binding<'_>, &str)>>::new();
    for (file, items) in uses {
        let mut direct = HashMap::new();
        let root = std::cell::OnceCell::new();
        for (name, spelling) in items {
            let Some(path) = spelling.as_deref() else {
                continue;
            };
            let (owner, scope, path) = if let Some(path) = path.strip_prefix("crate::") {
                let Some(entry) = root
                    .get_or_init(|| rust::crate_root(index, file).and_then(|(_, entry)| entry))
                    .as_ref()
                    .and_then(|entry| index.known_files.get(entry))
                else {
                    continue;
                };
                (entry.as_str(), "", path)
            } else if path.starts_with("super::") {
                let ups = path
                    .split("::")
                    .take_while(|part| matches!(*part, "super"))
                    .count();
                let Some(rust::ParentModule {
                    file: Some(parent),
                    inline_scope,
                    ..
                }) = rust::parent_module(index, file, ups)
                else {
                    continue;
                };
                (parent, inline_scope, path.trim_start_matches("super::"))
            } else {
                (
                    file.as_str(),
                    "",
                    path.strip_prefix("self::").unwrap_or(path),
                )
            };
            let key = (file.as_str(), name.as_ref());
            let (prefix, rest) = path.split_once("::").unwrap_or((path, ""));
            if scope.is_empty()
                && uses
                    .get(owner)
                    .is_some_and(|bindings| bindings.contains_key(prefix))
            {
                pending
                    .entry((owner, prefix))
                    .or_default()
                    .push((key, rest));
            } else if let Some(target) = declared_path(index, owner, scope, path) {
                direct.insert(name.clone(), Box::from(target));
            }
        }
        if !direct.is_empty() {
            result.insert(file.clone(), direct);
        }
    }
    // Only modules that other bindings depend on need a worklist entry.
    let mut ready: Vec<_> = pending
        .keys()
        .filter_map(|&key| {
            let path = result.get(key.0)?.get(key.1)?;
            Some((key, index.known_files.get(path.as_ref())?.as_str()))
        })
        .collect();
    // A binding depends on at most one leading name. Visit it once, in
    // dependency order. A cycle without a concrete file never becomes ready.
    while let Some((key, target)) = ready.pop() {
        if let Some(users) = pending.remove(&key) {
            for (user, rest) in users {
                if let Some(child) = declared_path(index, target, "", rest) {
                    result
                        .entry(user.0.to_owned())
                        .or_default()
                        .insert(user.1.into(), child.into());
                    ready.push((user, child));
                }
            }
        }
    }
    result
}

fn tsconfig_name_priority(file_name: &str) -> u8 {
    match file_name {
        "tsconfig.json" => 0,
        "tsconfig.app.json" => 1,
        _ => 2,
    }
}

use std::collections::{BTreeMap, HashMap, HashSet};

use crate::domain::model::RawImport;

pub(super) type ModuleImports = HashMap<Box<str>, Option<Box<str>>>;
pub(super) type ResolvedImports = HashMap<String, HashMap<Box<str>, Box<str>>>;

// Group declarations by the number of segments they consume. Even for a
// very long import we only probe actual declaration depths in this file.
#[derive(Debug, Default)]
pub(super) struct Children(BTreeMap<usize, HashMap<String, Option<String>>>);

impl Children {
    fn insert(&mut self, name: String, target: Option<String>) {
        self.0
            .entry(name.split('/').count())
            .or_default()
            .insert(name, target);
    }

    fn declarations(&self) -> impl Iterator<Item = (&str, &str)> {
        self.0
            .values()
            .flat_map(|paths| paths.iter())
            .filter_map(|(name, path)| Some((name.as_str(), path.as_deref()?)))
    }

    fn lookup(&self, name: &str) -> Option<&Option<String>> {
        self.0.get(&name.split('/').count())?.get(name)
    }

    fn child<'a>(&self, segments: &'a [&'a str]) -> Option<(Option<&str>, &'a [&'a str])> {
        for (&depth, paths) in self.0.range(..=segments.len()) {
            let (prefix, rest) = segments.split_at(depth);
            if let Some(target) = paths.get(&prefix.join("/")) {
                return Some((target.as_deref(), rest));
            }
        }
        None
    }
}

#[derive(Debug)]
pub(super) struct Owner {
    pub(super) parent: Option<Box<str>>,
    pub(super) inline_scope: Box<str>,
    pub(super) root: Option<Box<str>>,
}

/// Module paths and imported module names are local to each file. Two Cargo test
/// binaries can share a directory and assign the same name to different files.
#[derive(Debug, Default)]
pub struct RustModulePaths {
    pub(super) children: HashMap<String, Children>,
    owners: HashMap<Box<str>, Owner>,
    relocated: HashSet<String>,
    // Only accessible by local paths, never via another workspace crate.
    pub(super) imports: ResolvedImports,
    pub(super) alias_references: HashMap<String, Vec<(bool, RawImport)>>,
}

impl RustModulePaths {
    pub(super) fn module_references(
        &self,
        file: &str,
        include_tests: bool,
    ) -> impl Iterator<Item = &RawImport> {
        self.alias_references
            .get(file)
            .into_iter()
            .flatten()
            .filter_map(move |(test_only, raw)| {
                if *test_only && !include_tests {
                    return None;
                }
                let (alias, _) = raw.specifier.split_once("::")?;
                self.imports.get(file)?.get(alias)?;
                Some(raw)
            })
    }

    pub(crate) fn register(&mut self, file: &str, paths: Vec<(String, Option<String>)>) {
        let entries = self.children.entry(file.to_string()).or_default();
        for (name, path) in paths {
            if let Some(target) = &path {
                self.relocated.insert(target.clone());
            }
            entries.insert(name, path);
        }
    }

    pub(super) fn connect_roots(&mut self) {
        for (file, children) in &self.children {
            for (name, target) in children.declarations() {
                let scope = name.rsplit_once('/').map_or("", |(scope, _)| scope);
                self.owners
                    .entry(target.into())
                    .and_modify(|owner| {
                        if owner.parent.as_deref() != Some(file)
                            || owner.inline_scope.as_ref() != scope
                        {
                            owner.parent = None;
                        }
                    })
                    .or_insert_with(|| Owner {
                        parent: Some(file.as_str().into()),
                        inline_scope: scope.into(),
                        root: None,
                    });
            }
        }
        // A shared file can have different parents in the same crate. Propagate
        // once for the first root and once more if another crate also loads it.
        let mut pending: Vec<_> = self
            .children
            .keys()
            .filter(|file| !self.owners.contains_key(file.as_str()))
            .map(|file| (file.as_str(), Some(file.as_str())))
            .collect();
        let mut seen = HashSet::new();
        while let Some((file, root)) = pending.pop() {
            let Some(children) = self.children.get(file) else {
                continue;
            };
            for (_, child) in children.declarations() {
                let Some(owner) = self.owners.get_mut(child) else {
                    continue;
                };
                if seen.insert(child) {
                    owner.root = root.map(Into::into);
                    pending.push((child, root));
                } else if let Some(previous) = owner.root.as_deref()
                    && Some(previous) != root
                {
                    owner.root = None;
                    pending.push((child, None));
                }
            }
        }
    }

    pub(super) fn uses_parent(&self, file: &str) -> bool {
        self.relocated.contains(file)
    }

    pub(super) fn owner(&self, file: &str) -> Option<&Owner> {
        self.owners.get(file)
    }

    pub(super) fn declared(&self, file: &str, name: &str) -> Option<&Option<String>> {
        self.children.get(file)?.lookup(name)
    }

    pub(super) fn link(&mut self, file: &str, name: &str, target: String) {
        self.children
            .entry(file.to_owned())
            .or_default()
            .insert(name.to_owned(), Some(target));
    }

    pub(super) fn child<'a>(
        &self,
        file: &str,
        segments: &'a [&'a str],
    ) -> Option<(Option<&str>, &'a [&'a str])> {
        self.children.get(file)?.child(segments)
    }
}

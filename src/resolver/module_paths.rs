use std::collections::{BTreeMap, HashMap};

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

/// Module paths and imported module names are local to each file. Two Cargo test
/// binaries can share a directory and assign the same name to different files.
#[derive(Debug, Default)]
pub struct RustModulePaths {
    pub(super) children: HashMap<String, Children>,
    relocated: HashMap<String, Option<String>>,
    // Only accessible by local paths, never via another workspace crate.
    pub(super) imports: ResolvedImports,
}

impl RustModulePaths {
    pub(crate) fn register(&mut self, file: &str, paths: Vec<(String, Option<String>)>) {
        let entries = self.children.entry(file.to_string()).or_default();
        for (name, path) in paths {
            if let Some(target) = &path {
                // Shared helpers can have several parents. In that case the
                // path alone does not identify a unique enclosing module.
                self.relocated
                    .entry(target.clone())
                    .and_modify(|parent| {
                        if parent.as_deref() != Some(file) {
                            *parent = None;
                        }
                    })
                    .or_insert_with(|| Some(file.to_owned()));
            }
            entries.insert(name, path);
        }
    }

    pub(super) fn uses_parent(&self, file: &str) -> bool {
        self.relocated.contains_key(file)
    }

    pub(super) fn parent(&self, file: &str) -> Option<&str> {
        self.relocated.get(file)?.as_deref()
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

use std::{borrow::Cow, cell::OnceCell, collections::HashSet, path::Path};

use tree_sitter::{Node, TreeCursor};

use crate::paths::parent_dir;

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

fn node_text<'a>(node: Node<'_>, source: &'a str) -> &'a str {
    source.get(node.byte_range()).unwrap_or("")
}

struct Module<'tree> {
    body: Node<'tree>,
    cursor: TreeCursor<'tree>,
    test_only: bool,
    next_is_test: bool,
    path_value: Option<Node<'tree>>,
    children: OnceCell<HashSet<String>>,
}

impl<'tree> Module<'tree> {
    fn new(body: Node<'tree>, test_only: bool) -> Self {
        Self {
            body,
            cursor: body.walk(),
            test_only,
            next_is_test: false,
            path_value: None,
            children: OnceCell::new(),
        }
    }

    fn next_item(&mut self, source: &str) -> Option<(Node<'tree>, bool)> {
        self.path_value = None;
        loop {
            let advanced = if self.cursor.node() == self.body {
                self.cursor.goto_first_child()
            } else {
                self.cursor.goto_next_sibling()
            };
            if !advanced {
                return None;
            }
            let child = self.cursor.node();
            match child.kind() {
                "attribute_item" => {
                    self.next_is_test |= is_cfg_test_attr(child, source);
                    if let Some(attr) = child.named_child(0)
                        && let Some(value) = attr.child_by_field_name("value")
                        && let Some(name) = attr.named_child(0)
                        && node_text(name, source) == "path"
                    {
                        self.path_value = Some(value);
                    }
                }
                "inner_attribute_item" => self.test_only |= is_cfg_test_attr(child, source),
                "line_comment" | "block_comment" | "{" | "}" => {}
                _ => {
                    let test_only = std::mem::take(&mut self.next_is_test) || self.test_only;
                    return Some((child, test_only));
                }
            }
        }
    }
}

pub(crate) struct Item<'tree, 'path> {
    pub node: Node<'tree>,
    scope: &'path Module<'tree>,
    pub path: &'path [String],
    pub test_only: bool,
}

impl Item<'_, '_> {
    /// Resolve a bare child name in this scope, even when its declaration
    /// occurs after the caller. Only modules with references need an index.
    pub fn bind_child(&self, source: &str, specifier: &mut String) {
        let first = specifier
            .split_once("::")
            .map_or(specifier.as_str(), |(name, _)| name);
        let names = self.scope.children.get_or_init(|| {
            let mut cursor = self.scope.body.walk();
            self.scope
                .body
                .named_children(&mut cursor)
                .filter(|child| child.kind() == "mod_item")
                .filter_map(|child| child.child_by_field_name("name"))
                .map(|name| node_text(name, source).to_owned())
                .collect()
        });
        if names.contains(first) {
            specifier.insert_str(0, "self::");
        }
    }

    /// Use the same file-relative specifier for an import and its exported name.
    pub fn bind_file_path(&self, source: &str, specifier: &mut String) {
        if self.path.is_empty() {
            return;
        }
        self.bind_child(source, specifier);
        if let Cow::Owned(path) = file_relative_path(self.path, specifier) {
            *specifier = path;
        }
    }

    /// Keep a declared override even if its file cannot be scanned. Falling
    /// back to the module name in that case would select a different file.
    pub fn path_override(&self, file: &str, source: &str) -> Option<(String, Option<String>)> {
        self.scope.path_value?;
        Some((self.external_path(source)?, self.test_path(file, source)))
    }

    /// Prefer the literal source location over the conventional module stem.
    pub fn test_path(&self, file: &str, source: &str) -> Option<String> {
        let Some(value) = self.scope.path_value else {
            return self.external_path(source);
        };
        let content = value.named_child(0)?;
        if content.kind() != "string_content" || value.named_child_count() != 1 {
            return None;
        }
        let literal = node_text(content, source);
        if literal.starts_with('/') || !Path::new(literal).extension()?.eq_ignore_ascii_case("rs") {
            return None;
        }

        // At file scope rustc starts beside the declaring file. Inside an
        // inline module it starts in that module's child directory.
        let base = if self.path.is_empty() {
            parent_dir(file)
        } else {
            current_module_dir(file)
        };
        let mut parts: Vec<_> = base.split('/').filter(|part| !part.is_empty()).collect();
        parts.extend(self.path.iter().map(String::as_str));
        for part in literal.split('/') {
            match part {
                "" | "." => {}
                ".." => {
                    parts.pop()?;
                }
                _ => parts.push(part),
            }
        }
        Some(parts.join("/"))
    }

    /// File stem relative to the containing Rust file's module directory.
    pub fn external_path(&self, source: &str) -> Option<String> {
        let name = node_text(self.node.child_by_field_name("name")?, source).trim();
        if name.is_empty() {
            return None;
        }
        let mut path = self.path.join("/");
        if !path.is_empty() {
            path.push('/');
        }
        path.push_str(name);
        Some(path)
    }
}

/// Walk inline modules in source order. Each scope owns its attributes and cursor,
/// while all scopes share a single path. External modules are visited as leaf items.
pub(crate) fn for_each_item(
    root: Node<'_>,
    source: &str,
    include_named_tests: bool,
    mut visit: impl FnMut(&Item<'_, '_>),
) {
    let mut scopes = vec![Module::new(root, false)];
    let mut path = Vec::new();
    while let Some(scope) = scopes.last_mut() {
        let Some((child, test_only)) = scope.next_item(source) else {
            scopes.pop();
            path.pop();
            continue;
        };
        if child.kind() == "mod_item"
            && let Some(body) = child.child_by_field_name("body")
        {
            if let Some(name) = child.child_by_field_name("name") {
                let name = node_text(name, source);
                let named_test = !include_named_tests && matches!(name, "tests" | "test");
                path.push(name.to_owned());
                scopes.push(Module::new(body, test_only || named_test));
            }
        } else {
            visit(&Item {
                node: child,
                scope,
                path: &path,
                test_only,
            });
        }
    }
}

/// Expand self and super across inline scopes before resolving against files.
pub(crate) fn file_relative_path<'a>(mut path: &[String], specifier: &'a str) -> Cow<'a, str> {
    if path.is_empty() {
        return Cow::Borrowed(specifier);
    }
    let mut segments = specifier.split("::").peekable();
    match segments.peek() {
        Some(&"self") => {
            segments.next();
        }
        Some(&"super") => {
            while segments.peek() == Some(&"super") {
                let Some((_, parent)) = path.split_last() else {
                    return Cow::Owned(segments.collect::<Vec<_>>().join("::"));
                };
                path = parent;
                segments.next();
            }
        }
        _ => return Cow::Borrowed(specifier),
    }
    Cow::Owned(
        std::iter::once("self")
            .chain(path.iter().map(String::as_str))
            .chain(segments)
            .collect::<Vec<_>>()
            .join("::"),
    )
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
    let mut pending = vec![tree];
    while let Some(group) = pending.pop() {
        let mut cursor = group.walk();
        let mut children = group.named_children(&mut cursor);
        while let Some(child) = children.next() {
            if child.kind() == "identifier" {
                match node_text(child, source) {
                    "test" => return true,
                    "all" | "any" => pending.extend(children.next()),
                    _ => {}
                }
            }
        }
    }
    false
}

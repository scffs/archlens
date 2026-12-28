use tree_sitter::Node;

use crate::domain::model::{ImportKind, RawImport};

/// Visit each import in source order. Sibling groups share the prefix up
/// to their saved depth, so nesting never copies an entire prefix.
pub(crate) fn for_each_use(
    argument: Node<'_>,
    source: &str,
    mut emit: impl FnMut(&[String], Option<&str>, usize),
) {
    let mut pending = vec![(argument, 0)];
    let mut path = Vec::new();
    while let Some((node, depth)) = pending.pop() {
        path.truncate(depth);
        match node.kind() {
            "use_list" => {
                let start = pending.len();
                let mut cursor = node.walk();
                pending.extend(node.named_children(&mut cursor).map(|child| (child, depth)));
                pending[start..].reverse();
            }
            "scoped_use_list" => {
                if let Some(prefix) = node.child_by_field_name("path") {
                    collect_path_segments(prefix, source, &mut path);
                }
                if let Some(list) = node.child_by_field_name("list") {
                    pending.push((list, path.len()));
                }
            }
            _ => visit_use(node, source, &mut path, &mut emit),
        }
    }
}

fn visit_use(
    node: Node<'_>,
    source: &str,
    path: &mut Vec<String>,
    emit: &mut impl FnMut(&[String], Option<&str>, usize),
) {
    let (target, alias) = if node.kind() == "use_as_clause" {
        let Some(target) = node.child_by_field_name("path") else {
            return;
        };
        let name = node
            .child_by_field_name("alias")
            .and_then(|name| name.utf8_text(source.as_bytes()).ok())
            .map(str::trim)
            .filter(|name| !name.is_empty());
        (target, name)
    } else {
        (node, None)
    };
    match target.kind() {
        "self" if !path.is_empty() => {}
        "use_wildcard" => {
            let mut cursor = target.walk();
            for child in target.named_children(&mut cursor) {
                collect_path_segments(child, source, path);
            }
            if path.is_empty() {
                return;
            }
            path.push("*".to_owned());
        }
        "identifier" | "crate" | "super" | "self" | "scoped_identifier" => {
            collect_path_segments(target, source, path);
        }
        _ => return,
    }
    if !path.is_empty() {
        emit(path, alias, node.start_position().row + 1);
    }
}

pub(crate) fn collect_path_segments(node: Node<'_>, source: &str, out: &mut Vec<String>) {
    // The path is left-associative. Walk to its root, then restore source
    // order without reversing any prefix that belongs to an outer use list.
    let start = out.len();
    let mut current = Some(node);
    while let Some(segment) = current {
        let (name, prefix) = match segment.kind() {
            "scoped_identifier" | "scoped_type_identifier" => (
                segment.child_by_field_name("name"),
                segment.child_by_field_name("path"),
            ),
            "identifier" | "crate" | "super" | "self" | "type_identifier" => (Some(segment), None),
            _ => break,
        };
        if let Some(text) = name
            .and_then(|name| name.utf8_text(source.as_bytes()).ok())
            .map(str::trim)
            .filter(|text| !text.is_empty())
        {
            out.push(text.to_owned());
        }
        current = prefix;
    }
    out[start..].reverse();
}

pub(crate) fn is_rust_path_candidate(first: &str) -> bool {
    if matches!(first, "crate" | "super" | "self") {
        return true;
    }
    if matches!(first, "std" | "core" | "alloc" | "Self") {
        return false;
    }
    // Lowercase-starting path segments are module or crate identifiers (not Types/Enums like `Option::Some`).
    first
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_lowercase() || c == '_')
}

pub(crate) fn extract_symbol_hint(segs: &[String]) -> Vec<String> {
    segs.last()
        .map_or_else(Vec::new, |last| symbol_hint_from_last(last))
}

fn symbol_hint_from_last(last: &str) -> Vec<String> {
    if matches!(last, "self" | "super" | "crate" | "*") || last.is_empty() {
        return Vec::new();
    }
    vec![last.to_string()]
}

pub(crate) fn qualified_reference(
    node: Node<'_>,
    source: &str,
    accept: impl FnOnce(&str) -> bool,
) -> Option<RawImport> {
    let mut segments = Vec::new();
    collect_path_segments(node, source, &mut segments);
    let [first, _, ..] = segments.as_slice() else {
        return None;
    };
    if !accept(first) {
        return None;
    }
    Some(RawImport {
        specifier: segments.join("::"),
        kind: ImportKind::Import,
        line: node.start_position().row + 1,
        symbols: extract_symbol_hint(&segments),
    })
}

/// Collect references to explicitly renamed modules outside the usual
/// naming convention. Inline children have their own import scope.
pub(crate) fn alias_references(
    root: Node<'_>,
    source: &str,
    aliases: &std::collections::HashSet<&str>,
) -> Vec<(bool, RawImport)> {
    let mut references = Vec::new();
    crate::inline_modules::for_each_item(root, source, false, |item| {
        if !item.path.is_empty() {
            return;
        }
        let mut pending = vec![item.node];
        while let Some(node) = pending.pop() {
            match node.kind() {
                "use_declaration" | "mod_item" => {}
                "scoped_identifier" | "scoped_type_identifier" => {
                    if let Some(raw) =
                        qualified_reference(node, source, |first| aliases.contains(first))
                    {
                        references.push((item.test_only, raw));
                    }
                }
                _ => pending.extend(node.named_children(&mut node.walk())),
            }
        }
    });
    references
}

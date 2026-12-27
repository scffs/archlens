use tree_sitter::Node;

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

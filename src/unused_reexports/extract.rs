use std::collections::{HashMap, HashSet};

use tree_sitter::Node;

use crate::error::Result;
use crate::language::Language;
use crate::parser::js_ts::{extract_vue_script_blocks, ts_language_for_path};
use crate::parser::rust::{collect_path_segments, is_cfg_test_attr, is_rust_path_candidate};
use crate::parser::{Walk, node_text, parse_tree, unquote, walk_tree};

#[derive(Debug, Clone)]
pub(super) struct ReExportItem {
    pub file: String,
    pub line: usize,
    pub symbol: String,
    pub specifier: String,
    pub module_path: Vec<String>,
}

#[derive(Debug, Clone)]
pub(super) struct RustRef {
    pub specifier: String,
    pub local_binding: Option<String>,
    pub reexport_symbol: Option<String>,
    pub in_mod_path: Vec<String>,
}

#[derive(Debug, Clone)]
pub(super) struct ScopedPathRef {
    pub segments: Vec<String>,
    pub in_mod_path: Vec<String>,
}

#[derive(Debug, Clone)]
pub(super) struct JsImportRef {
    pub specifier: String,
    pub imported_names: Vec<String>,
    pub is_wildcard: bool,
    pub namespace_binding: Option<String>,
}

#[derive(Debug, Clone)]
pub(super) struct JsReexportRef {
    pub specifier: String,
    pub named_pairs: Vec<(String, String)>,
    pub namespace_export: Option<String>,
    pub is_bare_wildcard: bool,
}

#[derive(Debug, Default)]
pub(super) struct FileExtraction {
    pub reexports: Vec<ReExportItem>,
    pub inline_modules: HashMap<Vec<String>, HashSet<String>>,
    pub test_modules: Vec<String>,
    pub rust_refs: Vec<RustRef>,
    pub js_imports: Vec<JsImportRef>,
    pub js_reexports: Vec<JsReexportRef>,
    pub local_identifiers: HashMap<Vec<String>, HashSet<String>>,
    pub scoped_paths: Vec<ScopedPathRef>,
    pub member_accesses: HashMap<String, HashSet<String>>,
    pub opaque_ident_uses: HashSet<String>,
}

pub(super) fn extract_file(
    rel_path: &str,
    source: &str,
    language: Language,
) -> Result<FileExtraction> {
    match language {
        Language::Rust => extract_rust(rel_path, source),
        Language::TypeScript => extract_js_ts(rel_path, source, &ts_language_for_path(rel_path), 0),
        Language::JavaScript => extract_js_ts(
            rel_path,
            source,
            &tree_sitter_javascript::LANGUAGE.into(),
            0,
        ),
        Language::Vue => extract_vue(rel_path, source),
        Language::Python | Language::Go => Ok(FileExtraction::default()),
    }
}

fn extract_rust(rel_path: &str, source: &str) -> Result<FileExtraction> {
    let mut out = FileExtraction::default();
    let Some(tree) = parse_tree(&tree_sitter_rust::LANGUAGE.into(), "rust", source)? else {
        return Ok(out);
    };

    let mut mod_stack = Vec::new();
    walk_rust_items(
        tree.root_node(),
        rel_path,
        source,
        &mut mod_stack,
        false,
        &mut out,
    );
    resolve_use_aliases(&mut out.rust_refs);
    Ok(out)
}

/// Resolve imports after collecting the entire module. Keep the original
/// spelling in the public report.
fn resolve_use_aliases(references: &mut Vec<RustRef>) {
    let mut bindings = HashMap::<(&[String], &str), Option<usize>>::new();
    for (index, reference) in references.iter().enumerate() {
        if let Some(name) = reference.local_binding.as_deref() {
            // Different block-local imports can use the same name.
            bindings
                .entry((&reference.in_mod_path, name))
                .and_modify(|previous| *previous = None)
                .or_insert(Some(index));
        }
    }

    let mut dependents = HashMap::<usize, Vec<usize>>::new();
    let mut ready = Vec::new();
    for (index, reference) in references.iter().enumerate() {
        if reference.local_binding.is_none() && !reference.specifier.ends_with("::*") {
            continue;
        }
        let first = reference.specifier.split("::").next().unwrap_or_default();
        let key = (reference.in_mod_path.as_slice(), first);
        if let Some(&Some(parent)) = bindings.get(&key) {
            dependents.entry(parent).or_default().push(index);
        } else {
            ready.push(index);
        }
    }

    // Every import has at most one prefix. Visit each once, in dependency
    // order. Cycles have no resolved root and retain their original paths.
    while let Some(parent) = ready.pop() {
        if let Some(children) = dependents.remove(&parent) {
            for child in children {
                qualify_use(references, parent, child);
                ready.push(child);
            }
        }
    }
}

fn qualify_use(references: &mut Vec<RustRef>, parent: usize, child: usize) {
    let binding = &references[parent];
    let import = &references[child];
    let path = match import.specifier.split_once("::") {
        Some((_, tail)) => format!("{}::{tail}", binding.specifier),
        None => binding.specifier.clone(),
    };
    if let Some(name) = &binding.reexport_symbol {
        // The alias is itself a re-export. Only a live forwarding chain
        // should count it as used.
        references.push(RustRef {
            specifier: format!("self::{name}"),
            local_binding: None,
            reexport_symbol: import.reexport_symbol.clone(),
            in_mod_path: import.in_mod_path.clone(),
        });
    }
    references[child].specifier = path;
}

fn walk_rust_items(
    container: Node<'_>,
    rel_path: &str,
    source: &str,
    mod_stack: &mut Vec<String>,
    in_cfg_test: bool,
    out: &mut FileExtraction,
) {
    let mut cursor = container.walk();
    let mut container_in_cfg_test = in_cfg_test;
    let mut pending_cfg_test = false;

    for child in container.children(&mut cursor) {
        let kind = child.kind();
        if kind == "attribute_item" {
            if is_cfg_test_attr(child, source) {
                pending_cfg_test = true;
            }
            continue;
        }
        if kind == "inner_attribute_item" {
            if is_cfg_test_attr(child, source) {
                container_in_cfg_test = true;
            }
            continue;
        }
        if matches!(kind, "line_comment" | "block_comment") {
            continue;
        }

        let child_in_cfg_test = container_in_cfg_test || pending_cfg_test;
        pending_cfg_test = false;

        match kind {
            "use_declaration" => {
                collect_rust_use(child, rel_path, source, mod_stack, child_in_cfg_test, out);
            }
            "mod_item" => {
                let Some(name) = child.child_by_field_name("name") else {
                    continue;
                };
                let name = node_text(name, source).trim();
                if let Some(body) = child.child_by_field_name("body") {
                    out.inline_modules
                        .entry(mod_stack.clone())
                        .or_default()
                        .insert(name.to_owned());
                    mod_stack.push(name.to_owned());
                    walk_rust_items(body, rel_path, source, mod_stack, child_in_cfg_test, out);
                    mod_stack.pop();
                } else if child_in_cfg_test {
                    mod_stack.push(name.to_owned());
                    out.test_modules.push(mod_stack.join("/"));
                    mod_stack.pop();
                }
            }
            _ => {
                collect_rust_body(child, rel_path, source, mod_stack, child_in_cfg_test, out);
            }
        }
    }
}

fn collect_rust_body(
    node: Node<'_>,
    rel_path: &str,
    source: &str,
    mod_stack: &mut Vec<String>,
    in_cfg_test: bool,
    out: &mut FileExtraction,
) {
    walk_tree(node, |child| {
        inspect_rust_node(child, rel_path, source, mod_stack, in_cfg_test, out)
    });
}

fn inspect_rust_node(
    node: Node<'_>,
    rel_path: &str,
    source: &str,
    mod_stack: &mut Vec<String>,
    in_cfg_test: bool,
    out: &mut FileExtraction,
) -> Walk {
    match node.kind() {
        "use_declaration" => {
            collect_rust_use(node, rel_path, source, mod_stack, in_cfg_test, out);
            return Walk::SkipChildren;
        }
        "scoped_identifier" | "scoped_type_identifier" => {
            let mut segs = Vec::new();
            collect_path_segments(node, source, &mut segs);
            // Only the leading name is looked up locally. A qualified suffix can
            // name a different item with the same spelling in a child module.
            if let Some(first) = segs.first() {
                record_local_ident(out, mod_stack, first);
            }
            if segs.len() >= 2 {
                if let Some(first) = segs.first().map(String::as_str)
                    && is_rust_path_candidate(first)
                {
                    out.rust_refs.push(RustRef {
                        specifier: segs.join("::"),
                        local_binding: None,
                        reexport_symbol: None,
                        in_mod_path: mod_stack.clone(),
                    });
                }
                out.scoped_paths.push(ScopedPathRef {
                    segments: segs,
                    in_mod_path: mod_stack.clone(),
                });
            }
            collect_rust_scoped_nested(node, rel_path, source, mod_stack, in_cfg_test, out);
            return Walk::SkipChildren;
        }
        "identifier" | "type_identifier" => {
            let text = node_text(node, source).trim();
            if !text.is_empty() {
                record_local_ident(out, mod_stack, text);
            }
            return Walk::SkipChildren;
        }
        "token_tree" => {
            collect_rust_token_tree_paths(node, source, mod_stack, out);
        }
        _ => {}
    }

    Walk::Descend
}

fn collect_rust_scoped_nested(
    mut node: Node<'_>,
    rel_path: &str,
    source: &str,
    mod_stack: &mut Vec<String>,
    in_cfg_test: bool,
    out: &mut FileExtraction,
) {
    while matches!(node.kind(), "scoped_identifier" | "scoped_type_identifier") {
        let Some(path) = node.child_by_field_name("path") else {
            break;
        };
        if matches!(
            path.kind(),
            "identifier" | "crate" | "super" | "self" | "type_identifier"
        ) {
            break;
        }
        if matches!(path.kind(), "scoped_identifier" | "scoped_type_identifier") {
            node = path;
            continue;
        }
        collect_rust_body(path, rel_path, source, mod_stack, in_cfg_test, out);
        break;
    }
}

fn collect_rust_token_tree_paths(
    node: Node<'_>,
    source: &str,
    mod_stack: &[String],
    out: &mut FileExtraction,
) {
    let mut cursor = node.walk();
    let children: Vec<Node<'_>> = node.children(&mut cursor).collect();
    let mut i = 0;

    while i < children.len() {
        if is_rust_path_token(children[i]) {
            let mut segs = vec![node_text(children[i], source).trim().to_string()];
            let mut j = i + 1;
            while j + 1 < children.len()
                && node_text(children[j], source).trim() == "::"
                && is_rust_path_token(children[j + 1])
            {
                segs.push(node_text(children[j + 1], source).trim().to_string());
                j += 2;
            }
            if segs.len() >= 2 {
                if let Some(first) = segs.first().map(String::as_str)
                    && is_rust_path_candidate(first)
                {
                    out.rust_refs.push(RustRef {
                        specifier: segs.join("::"),
                        local_binding: None,
                        reexport_symbol: None,
                        in_mod_path: mod_stack.to_vec(),
                    });
                }
                out.scoped_paths.push(ScopedPathRef {
                    segments: segs,
                    in_mod_path: mod_stack.to_vec(),
                });
            }
            i = j;
        } else {
            i += 1;
        }
    }
}

fn is_rust_path_token(node: Node<'_>) -> bool {
    matches!(
        node.kind(),
        "identifier" | "type_identifier" | "crate" | "super" | "self"
    )
}

struct ExpandedRustUse {
    specifier: String,
    exported_name: Option<String>,
    line: usize,
    is_wildcard: bool,
}

fn collect_rust_use(
    node: Node<'_>,
    rel_path: &str,
    source: &str,
    mod_stack: &[String],
    in_cfg_test: bool,
    out: &mut FileExtraction,
) {
    let mut is_pub = false;
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if child.kind() == "visibility_modifier" {
            is_pub = true;
            break;
        }
    }

    let Some(arg) = node.child_by_field_name("argument") else {
        return;
    };
    let mut expanded = Vec::new();
    expand_rust_use_tree(arg, source, &[], &mut expanded);

    for item in expanded {
        if item.specifier.is_empty() {
            continue;
        }
        let reexport_symbol = if is_pub
            && !in_cfg_test
            && !item.is_wildcard
            && let Some(symbol) = &item.exported_name
            && !matches!(symbol.as_str(), "_" | "self" | "super" | "crate" | "*")
        {
            out.reexports.push(ReExportItem {
                file: rel_path.to_string(),
                line: item.line,
                symbol: symbol.clone(),
                specifier: item.specifier.clone(),
                module_path: mod_stack.to_vec(),
            });
            Some(symbol.clone())
        } else {
            None
        };

        out.rust_refs.push(RustRef {
            specifier: item.specifier,
            local_binding: item.exported_name,
            reexport_symbol,
            in_mod_path: mod_stack.to_vec(),
        });
    }
}

fn expand_rust_use_tree(
    node: Node<'_>,
    source: &str,
    prefix: &[String],
    out: &mut Vec<ExpandedRustUse>,
) {
    let line = node.start_position().row + 1;
    match node.kind() {
        "identifier" | "crate" | "super" | "self" => {
            let seg = node_text(node, source).trim().to_string();
            let mut path = prefix.to_vec();
            let exported_name = if seg == "self" && !path.is_empty() {
                path.last().cloned()
            } else {
                path.push(seg.clone());
                Some(seg)
            };
            out.push(ExpandedRustUse {
                specifier: path.join("::"),
                exported_name,
                line,
                is_wildcard: false,
            });
        }
        "scoped_identifier" => {
            let mut path = prefix.to_vec();
            collect_path_segments(node, source, &mut path);
            let exported_name = path.last().cloned();
            out.push(ExpandedRustUse {
                specifier: path.join("::"),
                exported_name,
                line,
                is_wildcard: false,
            });
        }
        "use_as_clause" => {
            let alias = node
                .child_by_field_name("alias")
                .map(|n| node_text(n, source).trim().to_string())
                .filter(|s| !s.is_empty());
            if let Some(path_node) = node.child_by_field_name("path") {
                let before = out.len();
                expand_rust_use_tree(path_node, source, prefix, out);
                for item in &mut out[before..] {
                    item.exported_name.clone_from(&alias);
                    item.line = line;
                }
            }
        }
        "use_wildcard" => {
            let mut path = prefix.to_vec();
            let mut cursor = node.walk();
            for child in node.named_children(&mut cursor) {
                collect_path_segments(child, source, &mut path);
            }
            if !path.is_empty() {
                path.push("*".to_string());
                out.push(ExpandedRustUse {
                    specifier: path.join("::"),
                    exported_name: None,
                    line,
                    is_wildcard: true,
                });
            }
        }
        "scoped_use_list" => {
            let mut new_prefix = prefix.to_vec();
            if let Some(path_node) = node.child_by_field_name("path") {
                collect_path_segments(path_node, source, &mut new_prefix);
            }
            if let Some(list_node) = node.child_by_field_name("list") {
                expand_rust_use_tree(list_node, source, &new_prefix, out);
            }
        }
        "use_list" => {
            let mut cursor = node.walk();
            for child in node.named_children(&mut cursor) {
                expand_rust_use_tree(child, source, prefix, out);
            }
        }
        _ => {}
    }
}

fn record_local_ident(out: &mut FileExtraction, mod_stack: &[String], ident: &str) {
    if let Some(set) = out.local_identifiers.get_mut(mod_stack) {
        if !set.contains(ident) {
            set.insert(ident.to_string());
        }
    } else {
        let mut set = HashSet::new();
        set.insert(ident.to_string());
        out.local_identifiers.insert(mod_stack.to_vec(), set);
    }
}

fn record_member_access(out: &mut FileExtraction, obj: &str, prop: &str) {
    if obj.is_empty() || prop.is_empty() {
        return;
    }
    if let Some(props) = out.member_accesses.get_mut(obj) {
        if !props.contains(prop) {
            props.insert(prop.to_string());
        }
    } else {
        let mut props = HashSet::new();
        props.insert(prop.to_string());
        out.member_accesses.insert(obj.to_string(), props);
    }
}

fn extract_vue(rel_path: &str, source: &str) -> Result<FileExtraction> {
    let mut combined = FileExtraction::default();
    for block in extract_vue_script_blocks(source) {
        let lang = match block.lang {
            "tsx" => tree_sitter_typescript::LANGUAGE_TSX.into(),
            "ts" => tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
            _ => tree_sitter_javascript::LANGUAGE.into(),
        };
        let part = extract_js_ts(rel_path, &block.content, &lang, block.start_line_offset)?;
        combined.reexports.extend(part.reexports);
        combined.js_imports.extend(part.js_imports);
        combined.js_reexports.extend(part.js_reexports);
        for (k, v) in part.member_accesses {
            combined.member_accesses.entry(k).or_default().extend(v);
        }
        combined.opaque_ident_uses.extend(part.opaque_ident_uses);
    }
    collect_vue_template_identifiers(source, &mut combined.opaque_ident_uses);
    Ok(combined)
}

fn collect_vue_template_identifiers(source: &str, out: &mut HashSet<String>) {
    let lower = source.to_ascii_lowercase();
    let Some(open_pos) = lower.find("<template") else {
        return;
    };
    let Some(close_pos) = lower.rfind("</template>") else {
        return;
    };
    let Some(section) = source.get(open_pos..close_pos) else {
        return;
    };
    let Some((_, template)) = section.split_once('>') else {
        return;
    };

    for token in template.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '$')) {
        if !token.is_empty() {
            out.insert(token.to_string());
        }
    }
}

fn extract_js_ts(
    rel_path: &str,
    source: &str,
    lang: &tree_sitter::Language,
    line_offset: usize,
) -> Result<FileExtraction> {
    let mut out = FileExtraction::default();
    let Some(tree) = parse_tree(lang, "js_ts", source)? else {
        return Ok(out);
    };

    walk_tree(tree.root_node(), |node| {
        inspect_js_node(node, rel_path, source, line_offset, &mut out)
    });
    Ok(out)
}

fn inspect_js_node(
    node: Node<'_>,
    rel_path: &str,
    source: &str,
    line_offset: usize,
    out: &mut FileExtraction,
) -> Walk {
    match node.kind() {
        "import_statement" => {
            if let Some(src) = node.child_by_field_name("source") {
                let specifier = unquote(node_text(src, source));
                if !specifier.is_empty() {
                    let (imported_names, namespace_binding) = collect_js_import_names(node, source);
                    out.js_imports.push(JsImportRef {
                        specifier,
                        imported_names,
                        is_wildcard: false,
                        namespace_binding,
                    });
                }
            }
            return Walk::SkipChildren;
        }
        "export_statement" => {
            if let Some(src) = node.child_by_field_name("source") {
                let specifier = unquote(node_text(src, source));
                if !specifier.is_empty() {
                    collect_js_reexport(node, rel_path, &specifier, source, line_offset, out);
                }
                return Walk::SkipChildren;
            }
        }
        "member_expression" | "nested_identifier" => {
            if let (Some(obj), Some(prop)) = (
                node.child_by_field_name("object"),
                node.child_by_field_name("property"),
            ) && obj.kind() == "identifier"
            {
                record_member_access(
                    out,
                    node_text(obj, source).trim(),
                    node_text(prop, source).trim(),
                );
                return Walk::SkipChildren;
            }
        }
        "nested_type_identifier" => {
            if let (Some(module), Some(name)) = (
                node.child_by_field_name("module"),
                node.child_by_field_name("name"),
            ) && module.kind() == "identifier"
            {
                record_member_access(
                    out,
                    node_text(module, source).trim(),
                    node_text(name, source).trim(),
                );
                return Walk::SkipChildren;
            }
        }
        "identifier" | "shorthand_property_identifier" => {
            let text = node_text(node, source).trim();
            if !text.is_empty() {
                out.opaque_ident_uses.insert(text.to_string());
            }
            return Walk::SkipChildren;
        }
        _ => {}
    }

    Walk::Descend
}

fn collect_js_import_names(import_node: Node<'_>, source: &str) -> (Vec<String>, Option<String>) {
    let mut names = Vec::new();
    let mut namespace = None;
    let mut cursor = import_node.walk();
    for child in import_node.named_children(&mut cursor) {
        if child.kind() == "import_clause" {
            collect_js_import_clause(child, source, &mut names, &mut namespace);
        }
    }
    (names, namespace)
}

fn collect_js_import_clause(
    node: Node<'_>,
    source: &str,
    names: &mut Vec<String>,
    namespace: &mut Option<String>,
) {
    match node.kind() {
        "import_specifier" => {
            if let Some(name) = node.child_by_field_name("name") {
                let s = node_text(name, source).trim();
                if !s.is_empty() {
                    names.push(s.to_string());
                }
            }
        }
        "namespace_import" => {
            let mut cursor = node.walk();
            for child in node.named_children(&mut cursor) {
                if child.kind() == "identifier" {
                    let s = node_text(child, source).trim();
                    if !s.is_empty() {
                        *namespace = Some(s.to_string());
                    }
                }
            }
        }
        "identifier" => {
            // Default import: `import Foo from './bar'` imports `default`.
            names.push("default".to_string());
        }
        _ => {
            let mut cursor = node.walk();
            for child in node.named_children(&mut cursor) {
                collect_js_import_clause(child, source, names, namespace);
            }
        }
    }
}

fn collect_js_reexport(
    export_node: Node<'_>,
    rel_path: &str,
    specifier: &str,
    source: &str,
    line_offset: usize,
    out: &mut FileExtraction,
) {
    let mut named_pairs = Vec::new();
    let mut namespace_export = None;
    let mut has_export_clause = false;
    let mut has_namespace_export = false;
    let mut cursor = export_node.walk();

    for child in export_node.named_children(&mut cursor) {
        match child.kind() {
            "export_clause" => {
                has_export_clause = true;
                let mut inner = child.walk();
                for spec in child.named_children(&mut inner) {
                    if spec.kind() == "export_specifier" {
                        let Some(name_node) = spec.child_by_field_name("name") else {
                            continue;
                        };
                        let orig = node_text(name_node, source).trim().to_string();
                        if orig.is_empty() {
                            continue;
                        }
                        let exported = spec
                            .child_by_field_name("alias")
                            .map(|n| node_text(n, source).trim().to_string())
                            .filter(|s| !s.is_empty())
                            .unwrap_or_else(|| orig.clone());
                        named_pairs.push((exported.clone(), orig));
                        out.reexports.push(ReExportItem {
                            file: rel_path.to_string(),
                            line: spec.start_position().row + 1 + line_offset,
                            symbol: exported,
                            specifier: specifier.to_string(),
                            module_path: Vec::new(),
                        });
                    }
                }
            }
            "namespace_export" => {
                has_namespace_export = true;
                let mut inner = child.walk();
                for id in child.named_children(&mut inner) {
                    if id.kind() == "identifier" {
                        let name = node_text(id, source).trim();
                        if !name.is_empty() {
                            namespace_export = Some(name.to_string());
                            out.reexports.push(ReExportItem {
                                file: rel_path.to_string(),
                                line: id.start_position().row + 1 + line_offset,
                                symbol: name.to_string(),
                                specifier: specifier.to_string(),
                                module_path: Vec::new(),
                            });
                        }
                    }
                }
            }
            _ => {}
        }
    }

    let is_bare_wildcard = !has_export_clause && !has_namespace_export;
    out.js_reexports.push(JsReexportRef {
        specifier: specifier.to_string(),
        named_pairs,
        namespace_export,
        is_bare_wildcard,
    });
}

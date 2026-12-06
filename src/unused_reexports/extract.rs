use std::collections::{HashMap, HashSet};

use tree_sitter::Node;

use crate::domain::model::Language;
use crate::error::{ArchLensError, Result};
use crate::parser::{node_text, unquote};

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
    pub is_reexport: bool,
    pub in_mod_path: Vec<String>,
}

#[derive(Debug, Clone)]
pub(super) struct JsImportRef {
    pub specifier: String,
    pub imported_names: Vec<String>,
    pub is_wildcard: bool,
    pub namespace_binding: Option<String>,
}

#[derive(Debug, Default)]
pub(super) struct FileExtraction {
    pub reexports: Vec<ReExportItem>,
    pub rust_refs: Vec<RustRef>,
    pub js_imports: Vec<JsImportRef>,
    pub local_identifiers: HashMap<Vec<String>, HashSet<String>>,
    pub scoped_paths: Vec<Vec<String>>,
    pub member_accesses: HashMap<String, HashSet<String>>,
}

pub(super) fn extract_file(
    rel_path: &str,
    source: &str,
    language: Language,
) -> Result<FileExtraction> {
    match language {
        Language::Rust => extract_rust(rel_path, source),
        Language::TypeScript => extract_js_ts(rel_path, source, &ts_language(rel_path), 0),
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

fn ts_language(rel_path: &str) -> tree_sitter::Language {
    let is_tsx = std::path::Path::new(rel_path)
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("tsx") || ext.eq_ignore_ascii_case("mts"));
    if is_tsx {
        tree_sitter_typescript::LANGUAGE_TSX.into()
    } else {
        tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into()
    }
}

fn parse_with_language(
    lang: &tree_sitter::Language,
    name: &'static str,
    source: &str,
) -> Result<Option<tree_sitter::Tree>> {
    let mut parser = tree_sitter::Parser::new();
    parser
        .set_language(lang)
        .map_err(|err| ArchLensError::ParserInit {
            language: name,
            message: err.to_string(),
        })?;
    Ok(parser.parse(source, None))
}

fn extract_rust(rel_path: &str, source: &str) -> Result<FileExtraction> {
    let mut out = FileExtraction::default();
    let Some(tree) = parse_with_language(&tree_sitter_rust::LANGUAGE.into(), "rust", source)?
    else {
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
    Ok(out)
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
    let children: Vec<Node<'_>> = container.children(&mut cursor).collect();
    let mut pending_cfg_test = false;

    for child in children {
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

        let child_in_cfg_test = in_cfg_test || pending_cfg_test;
        pending_cfg_test = false;

        match kind {
            "use_declaration" => {
                collect_rust_use(child, rel_path, source, mod_stack, child_in_cfg_test, out);
            }
            "mod_item" => {
                if let Some(body) = child.child_by_field_name("body") {
                    let mod_name = child
                        .child_by_field_name("name")
                        .map_or_default(|n| node_text(n, source).trim().to_string());
                    let pushed = !mod_name.is_empty();
                    if pushed {
                        mod_stack.push(mod_name);
                    }
                    walk_rust_items(body, rel_path, source, mod_stack, child_in_cfg_test, out);
                    if pushed {
                        mod_stack.pop();
                    }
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
    match node.kind() {
        "use_declaration" => {
            collect_rust_use(node, rel_path, source, mod_stack, in_cfg_test, out);
            return;
        }
        "scoped_identifier" | "scoped_type_identifier" => {
            let mut segs = Vec::new();
            collect_rust_path_segments(node, source, &mut segs);
            if segs.len() >= 2 {
                out.scoped_paths.push(segs.clone());
                if let Some(first) = segs.first().map(String::as_str)
                    && is_rust_path_candidate(first)
                {
                    out.rust_refs.push(RustRef {
                        specifier: segs.join("::"),
                        local_binding: None,
                        is_reexport: false,
                        in_mod_path: mod_stack.clone(),
                    });
                }
            }
            // Also record bare identifiers for local usage tracking.
            for seg in &segs {
                out.local_identifiers
                    .entry(mod_stack.clone())
                    .or_default()
                    .insert(seg.clone());
            }
            return;
        }
        "identifier" | "type_identifier" => {
            let text = node_text(node, source).trim();
            if !text.is_empty() {
                out.local_identifiers
                    .entry(mod_stack.clone())
                    .or_default()
                    .insert(text.to_string());
            }
            return;
        }
        "token_tree" => {
            collect_rust_token_tree_paths(node, source, mod_stack, out);
        }
        _ => {}
    }

    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        collect_rust_body(child, rel_path, source, mod_stack, in_cfg_test, out);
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
                out.scoped_paths.push(segs.clone());
                if let Some(first) = segs.first().map(String::as_str)
                    && is_rust_path_candidate(first)
                {
                    out.rust_refs.push(RustRef {
                        specifier: segs.join("::"),
                        local_binding: None,
                        is_reexport: false,
                        in_mod_path: mod_stack.to_vec(),
                    });
                }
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
        if is_pub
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
        }

        out.rust_refs.push(RustRef {
            specifier: item.specifier,
            local_binding: item.exported_name,
            is_reexport: is_pub,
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
            collect_rust_path_segments(node, source, &mut path);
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
                collect_rust_path_segments(child, source, &mut path);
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
                collect_rust_path_segments(path_node, source, &mut new_prefix);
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

fn collect_rust_path_segments(node: Node<'_>, source: &str, out: &mut Vec<String>) {
    match node.kind() {
        "identifier" | "crate" | "super" | "self" | "type_identifier" => {
            let seg = node_text(node, source).trim();
            if !seg.is_empty() {
                out.push(seg.to_string());
            }
        }
        "scoped_identifier" | "scoped_type_identifier" => {
            if let Some(path_node) = node.child_by_field_name("path") {
                collect_rust_path_segments(path_node, source, out);
            }
            if let Some(name_node) = node.child_by_field_name("name") {
                collect_rust_path_segments(name_node, source, out);
            }
        }
        _ => {}
    }
}

fn is_rust_path_candidate(first: &str) -> bool {
    if matches!(first, "crate" | "super" | "self") {
        return true;
    }
    if matches!(first, "std" | "core" | "alloc" | "Self") {
        return false;
    }
    first
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_lowercase() || c == '_')
}

fn is_cfg_test_attr(node: Node<'_>, source: &str) -> bool {
    let text = node_text(node, source);
    let compact: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    compact.contains("cfg(test)")
}

fn extract_vue(rel_path: &str, source: &str) -> Result<FileExtraction> {
    let mut combined = FileExtraction::default();
    let mut offset = 0usize;
    while let Some(open_rel) = source[offset..].find("<script") {
        let tag_start = offset + open_rel;
        let Some(gt_rel) = source[tag_start..].find('>') else {
            break;
        };
        let header = &source[tag_start..tag_start + gt_rel];
        let content_start = tag_start + gt_rel + 1;
        let Some(close_rel) = source[content_start..].find("</script>") else {
            break;
        };
        let content_end = content_start + close_rel;
        let script = &source[content_start..content_end];
        let line_offset = source[..content_start]
            .bytes()
            .filter(|&b| b == b'\n')
            .count();
        let lang = if header.contains("ts") {
            tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into()
        } else {
            tree_sitter_javascript::LANGUAGE.into()
        };
        let part = extract_js_ts(rel_path, script, &lang, line_offset)?;
        combined.reexports.extend(part.reexports);
        combined.js_imports.extend(part.js_imports);
        for (k, v) in part.member_accesses {
            combined.member_accesses.entry(k).or_default().extend(v);
        }
        offset = content_end + "</script>".len();
    }
    Ok(combined)
}

fn extract_js_ts(
    rel_path: &str,
    source: &str,
    lang: &tree_sitter::Language,
    line_offset: usize,
) -> Result<FileExtraction> {
    let mut out = FileExtraction::default();
    let Some(tree) = parse_with_language(lang, "js_ts", source)? else {
        return Ok(out);
    };

    walk_js_node(tree.root_node(), rel_path, source, line_offset, &mut out);
    Ok(out)
}

fn walk_js_node(
    node: Node<'_>,
    rel_path: &str,
    source: &str,
    line_offset: usize,
    out: &mut FileExtraction,
) {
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
            return;
        }
        "export_statement" => {
            if let Some(src) = node.child_by_field_name("source") {
                let specifier = unquote(node_text(src, source));
                if !specifier.is_empty() {
                    collect_js_reexport(node, rel_path, &specifier, source, line_offset, out);
                }
            }
            return;
        }
        "member_expression" => {
            if let (Some(obj), Some(prop)) = (
                node.child_by_field_name("object"),
                node.child_by_field_name("property"),
            ) && obj.kind() == "identifier"
            {
                let obj_name = node_text(obj, source).trim();
                let prop_name = node_text(prop, source).trim();
                if !obj_name.is_empty() && !prop_name.is_empty() {
                    out.member_accesses
                        .entry(obj_name.to_string())
                        .or_default()
                        .insert(prop_name.to_string());
                }
            }
        }
        _ => {}
    }

    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        walk_js_node(child, rel_path, source, line_offset, out);
    }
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
    let mut imported_names = Vec::new();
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
                        let orig = spec
                            .child_by_field_name("name")
                            .map_or_default(|n| node_text(n, source).trim().to_string());
                        let alias = spec
                            .child_by_field_name("alias")
                            .map(|n| node_text(n, source).trim().to_string())
                            .filter(|s| !s.is_empty());
                        let exported = alias.unwrap_or_else(|| orig.clone());
                        if !orig.is_empty() {
                            imported_names.push(orig);
                        }
                        if !exported.is_empty() {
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
            }
            "namespace_export" => {
                has_namespace_export = true;
                let mut inner = child.walk();
                for id in child.named_children(&mut inner) {
                    if id.kind() == "identifier" {
                        let name = node_text(id, source).trim();
                        if !name.is_empty() {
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

    let is_wildcard = !has_export_clause && !has_namespace_export;
    out.js_imports.push(JsImportRef {
        specifier: specifier.to_string(),
        imported_names,
        is_wildcard: is_wildcard || has_namespace_export,
        namespace_binding: None,
    });
}

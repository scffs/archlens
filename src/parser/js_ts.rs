use std::path::Path;

use tree_sitter::{Language as TsLanguage, Node};

use crate::domain::model::{
    ImportKind, Language, ParsedFile, RawImport, SymbolCounts, SymbolDecl, SymbolKind, Visibility,
};
use crate::error::Result;
use crate::parser::syntax::{
    LanguageParser, count_non_empty_lines, node_text, parse_tree, unquote,
};

#[derive(Debug, Clone, Copy)]
enum JsDialect {
    JavaScript,
    TypeScript,
    Tsx,
}

#[derive(Debug, Clone, Copy)]
pub struct JsTsParser {
    dialect: JsDialect,
}

struct JsWalkState {
    imports: Vec<RawImport>,
    declarations: Vec<SymbolDecl>,
    implemented_traits: Vec<(String, usize)>,
}

impl JsTsParser {
    pub const fn javascript() -> Self {
        Self {
            dialect: JsDialect::JavaScript,
        }
    }

    pub fn typescript(is_tsx: bool) -> Self {
        Self {
            dialect: if is_tsx {
                JsDialect::Tsx
            } else {
                JsDialect::TypeScript
            },
        }
    }

    fn ts_language(self) -> TsLanguage {
        match self.dialect {
            JsDialect::JavaScript => tree_sitter_javascript::LANGUAGE.into(),
            JsDialect::TypeScript => tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
            JsDialect::Tsx => tree_sitter_typescript::LANGUAGE_TSX.into(),
        }
    }

    fn parse_script(self, source: &str, line_offset: usize, state: &mut JsWalkState) -> Result<()> {
        if let Some(tree) = parse_tree(&self.ts_language(), "js/ts", source)? {
            walk_program(tree.root_node(), source, line_offset, state);
        }
        Ok(())
    }
}

impl LanguageParser for JsTsParser {
    fn parse(&self, rel_path: &str, source: &str, _include_tests: bool) -> Result<ParsedFile> {
        let mut state = JsWalkState {
            imports: Vec::new(),
            declarations: Vec::new(),
            implemented_traits: Vec::new(),
        };

        self.parse_script(source, 0, &mut state)?;

        let language = match self.dialect {
            JsDialect::JavaScript => Language::JavaScript,
            JsDialect::TypeScript | JsDialect::Tsx => Language::TypeScript,
        };
        let symbols = SymbolCounts::from_declarations(&state.declarations);

        Ok(ParsedFile {
            path: rel_path.to_string(),
            language,
            loc: count_non_empty_lines(source),
            symbols,
            declarations: state.declarations,
            raw_imports: state.imports,
            cfg_test_mods: Vec::new(),
            implemented_traits: state.implemented_traits,
        })
    }
}

pub(crate) fn ts_language_for_path(rel_path: &str) -> TsLanguage {
    if is_tsx_path(rel_path) {
        tree_sitter_typescript::LANGUAGE_TSX.into()
    } else {
        tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into()
    }
}

fn is_tsx_path(rel_path: &str) -> bool {
    Path::new(rel_path)
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("tsx"))
}

pub(super) struct TypeScriptParser;

impl LanguageParser for TypeScriptParser {
    fn parse(&self, rel_path: &str, source: &str, include_tests: bool) -> Result<ParsedFile> {
        JsTsParser::typescript(is_tsx_path(rel_path)).parse(rel_path, source, include_tests)
    }
}

/// Parser for Vue Single File Components (`.vue`), extracting all `<script>` / `<script setup>` blocks.
pub struct VueParser;

impl LanguageParser for VueParser {
    fn parse(&self, rel_path: &str, source: &str, _include_tests: bool) -> Result<ParsedFile> {
        let mut state = JsWalkState {
            imports: Vec::new(),
            declarations: Vec::new(),
            implemented_traits: Vec::new(),
        };

        let blocks = extract_vue_script_blocks(source);
        for block in &blocks {
            let parser = match block.lang {
                "tsx" => JsTsParser::typescript(true),
                "ts" => JsTsParser::typescript(false),
                _ => JsTsParser::javascript(),
            };
            parser.parse_script(&block.content, block.start_line_offset, &mut state)?;
        }

        // A Vue SFC defines a concrete public UI component.
        if source.contains("<template") || !blocks.is_empty() {
            let comp_name = Path::new(rel_path)
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("Component")
                .to_string();
            state.declarations.push(SymbolDecl {
                name: comp_name,
                kind: SymbolKind::Component,
                visibility: Visibility::Public,
                is_abstract: false,
                line: 1,
            });
        }

        let symbols = SymbolCounts::from_declarations(&state.declarations);

        Ok(ParsedFile {
            path: rel_path.to_string(),
            language: Language::Vue,
            loc: count_non_empty_lines(source),
            symbols,
            declarations: state.declarations,
            raw_imports: state.imports,
            cfg_test_mods: Vec::new(),
            implemented_traits: state.implemented_traits,
        })
    }
}

pub(crate) struct ScriptBlock {
    pub(crate) lang: &'static str,
    pub(crate) content: String,
    pub(crate) start_line_offset: usize,
}

pub(crate) fn extract_vue_script_blocks(source: &str) -> Vec<ScriptBlock> {
    let mut blocks = Vec::new();
    let mut rest = source;

    while let Some((_, after_lt)) = rest.split_once('<') {
        if let Some(after_comment) = after_lt.strip_prefix("!--") {
            let Some((_, after_end)) = after_comment.split_once("-->") else {
                break;
            };
            rest = after_end;
            continue;
        }

        let Some((tag_name, after_name)) = after_lt.split_at_checked("script".len()) else {
            rest = after_lt;
            continue;
        };
        if !tag_name.eq_ignore_ascii_case("script")
            || !matches!(
                after_name.as_bytes().first(),
                None | Some(b'>' | b'/' | b' ' | b'\t' | b'\n' | b'\r')
            )
        {
            rest = after_lt;
            continue;
        }

        let Some((attrs, after_open)) = split_open_tag(after_name) else {
            break;
        };
        if attrs.trim_end().ends_with('/') {
            rest = after_open;
            continue;
        }

        let Some((content, after_close)) = split_script_body(after_open).or_else(|| {
            after_open.char_indices().find_map(|(idx, _)| {
                strip_close_script(&after_open[idx..]).map(|after| (&after_open[..idx], after))
            })
        }) else {
            break;
        };

        let content_start = source.len() - after_open.len();
        let start_line_offset = source[..content_start]
            .bytes()
            .filter(|&b| b == b'\n')
            .count();

        blocks.push(ScriptBlock {
            lang: detect_script_lang(&attrs.to_ascii_lowercase()),
            content: content.to_string(),
            start_line_offset,
        });

        rest = after_close;
    }

    blocks
}

fn split_open_tag(s: &str) -> Option<(&str, &str)> {
    let mut quote = None;
    for (idx, ch) in s.char_indices() {
        match (quote, ch) {
            (Some(q), c) if c == q => quote = None,
            (None, '"' | '\'') => quote = Some(ch),
            (None, '>') => return s[idx..].strip_prefix('>').map(|after| (&s[..idx], after)),
            _ => {}
        }
    }
    None
}

fn strip_close_script(s: &str) -> Option<&str> {
    let (head, tail) = s.split_at_checked("</script".len())?;
    if !head.eq_ignore_ascii_case("</script") {
        return None;
    }
    match tail.as_bytes().first() {
        None | Some(b'>' | b' ' | b'\t' | b'\n' | b'\r') => {
            Some(tail.split_once('>').map_or(tail, |(_, after)| after))
        }
        _ => None,
    }
}

fn split_script_body(s: &str) -> Option<(&str, &str)> {
    let mut rest = s;
    let mut brace_stack: Vec<bool> = Vec::new();
    let mut in_template = false;

    while !rest.is_empty() {
        if in_template {
            if let Some(after) = rest.strip_prefix('\\') {
                let mut chars = after.chars();
                chars.next();
                rest = chars.as_str();
            } else if let Some(after) = rest.strip_prefix('`') {
                in_template = false;
                rest = after;
            } else if let Some(after) = rest.strip_prefix("${") {
                brace_stack.push(true);
                in_template = false;
                rest = after;
            } else {
                let mut chars = rest.chars();
                chars.next();
                rest = chars.as_str();
            }
            continue;
        }

        if let Some(after_close) = strip_close_script(rest) {
            return Some((&s[..s.len() - rest.len()], after_close));
        }

        if let Some(after) = rest.strip_prefix("//") {
            rest = after.split_once('\n').map_or("", |(_, tail)| tail);
        } else if let Some(after) = rest.strip_prefix("/*") {
            rest = after.split_once("*/").map_or("", |(_, tail)| tail);
        } else if let Some(after) = rest.strip_prefix('"') {
            rest = skip_quoted(after, '"');
        } else if let Some(after) = rest.strip_prefix('\'') {
            rest = skip_quoted(after, '\'');
        } else if let Some(after) = rest.strip_prefix('`') {
            in_template = true;
            rest = after;
        } else if let Some(after) = rest.strip_prefix('{') {
            brace_stack.push(false);
            rest = after;
        } else if let Some(after) = rest.strip_prefix('}') {
            if let Some(true) = brace_stack.pop() {
                in_template = true;
            }
            rest = after;
        } else {
            let mut chars = rest.chars();
            chars.next();
            rest = chars.as_str();
        }
    }

    None
}

fn skip_quoted(s: &str, quote: char) -> &str {
    let mut chars = s.chars();
    while let Some(ch) = chars.next() {
        match ch {
            '\\' => {
                chars.next();
            }
            '\n' | '\r' => break,
            c if c == quote => break,
            _ => {}
        }
    }
    chars.as_str()
}

fn detect_script_lang(open_tag_lower: &str) -> &'static str {
    if open_tag_lower.contains("lang=\"tsx\"") || open_tag_lower.contains("lang='tsx'") {
        "tsx"
    } else if open_tag_lower.contains("lang=\"ts\"") || open_tag_lower.contains("lang='ts'") {
        "ts"
    } else {
        "js"
    }
}

fn walk_program(root: Node<'_>, source: &str, line_offset: usize, state: &mut JsWalkState) {
    let mut cursor = root.walk();
    for child in root.children(&mut cursor) {
        inspect_top_level(child, source, line_offset, state);
    }

    collect_dynamic_imports(root, source, line_offset, &mut state.imports);
}

fn inspect_top_level(node: Node<'_>, source: &str, line_offset: usize, state: &mut JsWalkState) {
    match node.kind() {
        "import_statement" => {
            if let Some(src) = node.child_by_field_name("source") {
                let mut cursor = node.walk();
                let is_type_only = node
                    .children(&mut cursor)
                    .any(|child| child.kind() == "type");
                let kind = if is_type_only {
                    ImportKind::TypeOnly
                } else {
                    ImportKind::Import
                };
                let symbols = collect_import_clause_symbols(node, source);
                push_import(src, source, kind, line_offset, symbols, &mut state.imports);
            }
        }
        "export_statement" => {
            if let Some(src) = node.child_by_field_name("source") {
                let symbols = collect_export_clause_symbols(node, source);
                push_import(
                    src,
                    source,
                    ImportKind::ReExport,
                    line_offset,
                    symbols,
                    &mut state.imports,
                );
            }
            if let Some(decl) = node.child_by_field_name("declaration") {
                classify_declaration(decl, source, line_offset, Visibility::Public, state);
            }
        }
        _ => classify_declaration(node, source, line_offset, Visibility::Private, state),
    }
}

fn collect_import_clause_symbols(import_node: Node<'_>, source: &str) -> Vec<String> {
    let mut symbols = Vec::new();
    let mut cursor = import_node.walk();
    for child in import_node.named_children(&mut cursor) {
        if child.kind() == "import_clause" {
            collect_specifier_names(child, source, &mut symbols);
        }
    }
    symbols
}

fn collect_export_clause_symbols(export_node: Node<'_>, source: &str) -> Vec<String> {
    let mut symbols = Vec::new();
    let mut cursor = export_node.walk();
    for child in export_node.named_children(&mut cursor) {
        if child.kind() == "export_clause" {
            collect_specifier_names(child, source, &mut symbols);
        }
    }
    symbols
}

fn collect_specifier_names(node: Node<'_>, source: &str, out: &mut Vec<String>) {
    match node.kind() {
        "import_specifier" | "export_specifier" => {
            if let Some(name) = node.child_by_field_name("name") {
                let s = node_text(name, source).trim();
                if !s.is_empty() {
                    out.push(s.to_string());
                }
            }
        }
        "identifier" => {
            let s = node_text(node, source).trim();
            if !s.is_empty() {
                out.push(s.to_string());
            }
        }
        _ => {
            let mut cursor = node.walk();
            for child in node.named_children(&mut cursor) {
                collect_specifier_names(child, source, out);
            }
        }
    }
}

fn classify_declaration(
    node: Node<'_>,
    source: &str,
    line_offset: usize,
    visibility: Visibility,
    state: &mut JsWalkState,
) {
    let line = node.start_position().row + 1 + line_offset;
    match node.kind() {
        "interface_declaration" => {
            push_named_decl(
                node,
                source,
                SymbolKind::Interface,
                visibility,
                true,
                line,
                &mut state.declarations,
            );
        }
        "abstract_class_declaration" => {
            push_named_decl(
                node,
                source,
                SymbolKind::AbstractClass,
                visibility,
                true,
                line,
                &mut state.declarations,
            );
            collect_implements_clauses(node, source, line_offset, &mut state.implemented_traits);
        }
        "type_alias_declaration" => {
            if let Some(value) = node.child_by_field_name("value")
                && is_abstract_type_shape(value)
            {
                push_named_decl(
                    node,
                    source,
                    SymbolKind::TypeAlias,
                    visibility,
                    true,
                    line,
                    &mut state.declarations,
                );
            }
        }
        "class_declaration" => {
            push_named_decl(
                node,
                source,
                SymbolKind::Class,
                visibility,
                false,
                line,
                &mut state.declarations,
            );
            collect_implements_clauses(node, source, line_offset, &mut state.implemented_traits);
        }
        "enum_declaration" => {
            push_named_decl(
                node,
                source,
                SymbolKind::Enum,
                visibility,
                false,
                line,
                &mut state.declarations,
            );
        }
        "function_declaration" | "generator_function_declaration" => {
            push_named_decl(
                node,
                source,
                SymbolKind::Function,
                visibility,
                false,
                line,
                &mut state.declarations,
            );
        }
        "lexical_declaration" | "variable_declaration" => {
            let mut cursor = node.walk();
            for child in node.named_children(&mut cursor) {
                if child.kind() == "variable_declarator"
                    && let Some(value) = child.child_by_field_name("value")
                    && matches!(
                        value.kind(),
                        "arrow_function" | "function_expression" | "class"
                    )
                {
                    let name = child
                        .child_by_field_name("name")
                        .map_or("anonymous", |n| node_text(n, source).trim());
                    let kind = if value.kind() == "class" {
                        SymbolKind::Class
                    } else {
                        SymbolKind::Function
                    };
                    state.declarations.push(SymbolDecl {
                        name: name.to_string(),
                        kind,
                        visibility,
                        is_abstract: false,
                        line: child.start_position().row + 1 + line_offset,
                    });
                }
            }
        }
        "ambient_declaration" => {
            let mut cursor = node.walk();
            for child in node.named_children(&mut cursor) {
                classify_declaration(child, source, line_offset, Visibility::Public, state);
            }
        }
        _ => {}
    }
}

fn push_named_decl(
    node: Node<'_>,
    source: &str,
    kind: SymbolKind,
    visibility: Visibility,
    is_abstract: bool,
    line: usize,
    declarations: &mut Vec<SymbolDecl>,
) {
    let name = node
        .child_by_field_name("name")
        .map_or("default", |n| node_text(n, source).trim());
    if !name.is_empty() {
        declarations.push(SymbolDecl {
            name: name.to_string(),
            kind,
            visibility,
            is_abstract,
            line,
        });
    }
}

fn collect_implements_clauses(
    class_node: Node<'_>,
    source: &str,
    line_offset: usize,
    out: &mut Vec<(String, usize)>,
) {
    let mut cursor = class_node.walk();
    for child in class_node.named_children(&mut cursor) {
        if child.kind() == "class_heritage" {
            let mut hc = child.walk();
            for clause in child.named_children(&mut hc) {
                if clause.kind() == "implements_clause" {
                    let mut ic = clause.walk();
                    for item in clause.named_children(&mut ic) {
                        let raw = node_text(item, source);
                        let base = raw.split('<').next().unwrap_or(raw).trim();
                        if !base.is_empty() {
                            out.push((
                                base.to_string(),
                                item.start_position().row + 1 + line_offset,
                            ));
                        }
                    }
                }
            }
        }
    }
}

fn is_abstract_type_shape(node: Node<'_>) -> bool {
    match node.kind() {
        "object_type" | "function_type" => true,
        "parenthesized_type" => node.named_child(0).is_some_and(is_abstract_type_shape),
        "intersection_type" => {
            let mut cursor = node.walk();
            node.named_children(&mut cursor).any(is_abstract_type_shape)
        }
        _ => false,
    }
}

fn collect_dynamic_imports(
    node: Node<'_>,
    source: &str,
    line_offset: usize,
    imports: &mut Vec<RawImport>,
) {
    if node.kind() == "call_expression"
        && let Some(func) = node.child_by_field_name("function")
    {
        let is_dynamic = func.kind() == "import"
            || (func.kind() == "identifier" && node_text(func, source) == "require");
        if is_dynamic
            && let Some(args) = node.child_by_field_name("arguments")
            && let Some(first_arg) = args
                .named_children(&mut args.walk())
                .find(|arg| !arg.is_extra())
            && (first_arg.kind() == "string" || first_arg.kind() == "template_string")
        {
            let spec = unquote(node_text(first_arg, source));
            if !spec.is_empty() && !spec.contains("${") {
                imports.push(RawImport {
                    specifier: spec,
                    kind: ImportKind::Dynamic,
                    line: node.start_position().row + 1 + line_offset,
                    symbols: Vec::new(),
                });
            }
        }
    }

    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if child.child_count() > 0 || child.kind() == "call_expression" {
            collect_dynamic_imports(child, source, line_offset, imports);
        }
    }
}

fn push_import(
    src_node: Node<'_>,
    source: &str,
    kind: ImportKind,
    line_offset: usize,
    symbols: Vec<String>,
    imports: &mut Vec<RawImport>,
) {
    let specifier = unquote(node_text(src_node, source));
    if !specifier.is_empty() {
        imports.push(RawImport {
            specifier,
            kind,
            line: src_node.start_position().row + 1 + line_offset,
            symbols,
        });
    }
}

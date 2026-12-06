use archlens::Language;
use archlens::domain::model::{ImportKind, SymbolDecl, SymbolKind, Visibility};
use archlens::parser::parse_source;

#[test]
fn vue_parses_adjacent_scripts_with_original_file_line_numbers() {
    let source = "\
<template>
  <script-preview />
</template>
<script>
import { normal } from './normal'</script><script setup>
import { setup } from './setup'
</script>
";
    let parsed =
        parse_source("src/Panel.vue", source, Language::Vue, false).expect("parse Vue SFC");
    let imports: Vec<_> = parsed
        .raw_imports
        .iter()
        .map(|import| (import.specifier.as_str(), import.kind, import.line))
        .collect();

    assert_eq!(
        imports,
        [
            ("./normal", ImportKind::Import, 5),
            ("./setup", ImportKind::Import, 6),
        ]
    );
}

#[test]
fn vue_uses_the_script_lang_for_typescript_and_tsx() {
    for (attribute, body) in [
        ("lang='ts'", "export interface Props { title: string }"),
        (
            "lang=\"tsx\"",
            "export interface Props { title: string }\nexport function render() { return <section />; }",
        ),
    ] {
        let source = format!("<script setup {attribute}>\n{body}\n</script>");
        let parsed =
            parse_source("src/Panel.vue", &source, Language::Vue, false).expect("parse Vue SFC");

        assert!(parsed.declarations.contains(&SymbolDecl {
            name: "Props".into(),
            kind: SymbolKind::Interface,
            visibility: Visibility::Public,
            is_abstract: true,
            line: 2,
        }));
    }
}

#[test]
fn vue_reports_a_component_for_template_or_script() {
    for (source, is_component) in [
        ("<template><main /></template>", true),
        ("<script></script>", true),
        ("<style scoped>main { color: black }</style>", false),
    ] {
        let parsed =
            parse_source("src/Panel.vue", source, Language::Vue, false).expect("parse Vue SFC");
        let component = SymbolDecl {
            name: "Panel".into(),
            kind: SymbolKind::Component,
            visibility: Visibility::Public,
            is_abstract: false,
            line: 1,
        };

        assert_eq!(parsed.declarations.contains(&component), is_component);
    }
}

#[test]
fn vue_imports_keep_lines_relative_to_the_component_file() {
    let source = r#"<template><button>Open</button></template>

<script setup lang="ts">

import './register';
async function open() {
    return import('./panel');
}
</script>
"#;
    let parsed = parse_source("src/Panel.vue", source, Language::Vue, false).unwrap();
    let imports: Vec<_> = parsed
        .raw_imports
        .iter()
        .map(|import| (import.specifier.as_str(), import.kind, import.line))
        .collect();

    assert_eq!(
        imports,
        [
            ("./register", ImportKind::Import, 5),
            ("./panel", ImportKind::Dynamic, 7),
        ],
    );
}

#[test]
fn vue_handles_generic_attribute_angle_brackets_script_literals_and_html_comments() {
    let source = r#"<template><slot /></template>
<!--
<script lang="ts">
import { ignored } from './commented-out';
</script>
-->
<script setup generic="T extends Record<string, unknown>" lang="ts">
import { first } from './first';
const closeDouble = "</script>";
const closeEscaped = "keep \" </script>";
const closeSingle = '</script>';
const closeTemplate = `prefix ${"</script>"} </script>`;
// </script>
/* </script> */
import { second } from './second';
export interface RowProps {
    item: T;
}
</script>
"#;
    let parsed = parse_source("src/Table.vue", source, Language::Vue, false).unwrap();
    let imports: Vec<_> = parsed
        .raw_imports
        .iter()
        .map(|import| (import.specifier.as_str(), import.kind, import.line))
        .collect();

    assert_eq!(
        imports,
        [
            ("./first", ImportKind::Import, 8),
            ("./second", ImportKind::Import, 15),
        ]
    );
    assert!(parsed.declarations.contains(&SymbolDecl {
        name: "RowProps".into(),
        kind: SymbolKind::Interface,
        visibility: Visibility::Public,
        is_abstract: true,
        line: 16,
    }));
}

#[test]
fn vue_recovers_script_close_after_unterminated_single_line_quote() {
    let source = "\
<script>
const broken = \"unterminated
const closeLiteral = \"</script>\";
import { recovered } from './recovered';
</script>
";
    let parsed = parse_source("src/Broken.vue", source, Language::Vue, false).unwrap();
    let imports: Vec<_> = parsed
        .raw_imports
        .iter()
        .map(|import| (import.specifier.as_str(), import.kind, import.line))
        .collect();

    assert_eq!(imports, [("./recovered", ImportKind::Import, 4)]);
}

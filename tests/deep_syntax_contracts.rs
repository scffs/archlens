use std::fs;

use archlens::parser::parse_source;
use archlens::{AnalysisConfig, Language, find_unused_reexports};

#[test]
fn deeply_nested_expressions_keep_inner_references_and_sibling_imports() {
    let chain = ".field".repeat(8192);
    for (path, language, source, expected) in [
        (
            "entry.ts",
            Language::TypeScript,
            format!("const x = import('./inner'){chain}; require('./next');"),
            ["./inner", "./next"],
        ),
        (
            "entry.rs",
            Language::Rust,
            format!("fn run() {{ let x = crate::inner::read(){chain}; crate::next::run(); }}"),
            ["crate::inner::read", "crate::next::run"],
        ),
        (
            "entry.py",
            Language::Python,
            format!("if obj{chain}:\n    import inner\nimport next\n"),
            ["inner", "next"],
        ),
    ] {
        let parsed = parse_source(path, &source, language, false).unwrap();
        let imports: Vec<_> = parsed
            .raw_imports
            .iter()
            .map(|import| import.specifier.as_str())
            .collect();
        assert_eq!(imports, expected, "{path}");
    }
}

#[test]
fn reexports_used_at_the_base_of_a_long_chain_stay_live() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let chain = ".field".repeat(8192);
    for (file, source) in [
        ("model.ts", "export const item = {}, spare = {};"),
        ("api.ts", "export { item, spare } from './model';"),
        (
            "Cargo.toml",
            "[package]\nname = 'nested'\nversion = '0.1.0'\n",
        ),
        (
            "src/model.rs",
            "pub fn read() {} pub fn reset() {} pub fn other() {}",
        ),
        ("src/api.rs", "pub use crate::model::{read, reset, other};"),
    ] {
        let path = root.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, source).unwrap();
    }
    fs::write(
        root.join("entry.ts"),
        format!("import * as api from './api'; const x = api.item{chain};"),
    )
    .unwrap();
    fs::write(
        root.join("src/lib.rs"),
        format!(
            "pub mod model; pub mod api;
        fn run() {{
            let x = crate::api::read(){chain};
            use crate::api::{{reset as clear}};
            clear();
        }}"
        ),
    )
    .unwrap();

    let report = find_unused_reexports(&AnalysisConfig::new(root)).unwrap();
    let mut unused: Vec<_> = report
        .unused
        .iter()
        .map(|item| item.symbol.as_str())
        .collect();
    unused.sort_unstable();
    assert_eq!(report.reexports_checked, 5);
    assert_eq!(unused, ["other", "spare"]);
}

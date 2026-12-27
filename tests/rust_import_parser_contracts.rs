use archlens::parser::parse_source;
use archlens::{ImportKind, Language};

#[test]
fn rust_parser_preserves_nested_use_symbols_and_qualified_body_references() {
    let source = r"pub use crate::api::{self, Original as Alias, nested::*};
use super::local::Type;
impl Runner {
    fn execute(input: crate::model::Input) {
        use crate::helpers::{configure as enable, diagnostics::*};
        if ready() {
            _hooks::run();
            adapters::apply();
            Option::Some(input);
            std::mem::drop(0);
            Self::from(0);
        }
    }
}
";
    let parsed = parse_source("src/runner.rs", source, Language::Rust, false).expect("parse Rust");
    let imports: Vec<_> = parsed
        .raw_imports
        .iter()
        .map(|entry| {
            (
                entry.specifier.as_str(),
                entry.kind,
                entry.line,
                entry.symbols.iter().map(String::as_str).collect::<Vec<_>>(),
            )
        })
        .collect();

    assert_eq!(
        imports,
        [
            ("crate::api", ImportKind::ReExport, 1, vec!["api"]),
            (
                "crate::api::Original",
                ImportKind::ReExport,
                1,
                vec!["Original"]
            ),
            ("crate::api::nested::*", ImportKind::ReExport, 1, vec![]),
            ("super::local::Type", ImportKind::Import, 2, vec!["Type"]),
            ("crate::model::Input", ImportKind::Import, 4, vec!["Input"]),
            (
                "crate::helpers::configure",
                ImportKind::Import,
                5,
                vec!["configure"]
            ),
            (
                "crate::helpers::diagnostics::*",
                ImportKind::Import,
                5,
                vec![]
            ),
            ("_hooks::run", ImportKind::Import, 7, vec!["run"]),
            ("adapters::apply", ImportKind::Import, 8, vec!["apply"]),
        ]
    );
}

#[test]
fn deeply_grouped_rust_uses_keep_siblings_aliases_and_line_numbers() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("src");
    std::fs::create_dir(&src).unwrap();
    std::fs::write(
        src.join("lib.rs"),
        "pub mod api; pub mod model; pub mod client;",
    )
    .unwrap();
    std::fs::write(
        src.join("model.rs"),
        "pub struct Original; pub struct Spare; pub struct Other;",
    )
    .unwrap();
    let open = "{".repeat(8192);
    let close = "}".repeat(8192);
    let facade = format!(
        "pub use crate::{{model::{{{open}\nOriginal as First,\nSpare as Second{close}}},\nmodel::Other}};"
    );
    std::fs::write(src.join("api.rs"), &facade).unwrap();
    std::fs::write(src.join("client.rs"), "use crate::api::First;").unwrap();

    let mut config = archlens::AnalysisConfig::new(dir.path());
    config.git.enabled = false;
    let graph = archlens::analyze(&config).unwrap().file_graph;
    assert!(graph.edges.iter().any(|edge| {
        edge.from == "src/client.rs" && edge.to == "src/model.rs" && edge.symbols == ["First"]
    }));

    let report = archlens::find_unused_reexports(&config).unwrap();
    let unused: Vec<_> = report
        .unused
        .iter()
        .map(|item| (item.line, item.symbol.as_str(), item.specifier.as_str()))
        .collect();
    assert_eq!(report.reexports_checked, 3);
    assert_eq!(
        unused,
        [
            (3, "Second", "crate::model::Spare"),
            (4, "Other", "crate::model::Other"),
        ]
    );
}

#[test]
fn long_qualified_rust_paths_preserve_the_whole_path_and_the_next_import() {
    let path = format!("crate::{}Name", "part::".repeat(16384));
    let source = format!("use {path} as Exported;\nuse self as local;\nuse crate::model::Other;");
    let parsed = parse_source("src/lib.rs", &source, Language::Rust, false).unwrap();
    let imports: Vec<_> = parsed
        .raw_imports
        .iter()
        .map(|item| item.specifier.as_str())
        .collect();
    assert_eq!(imports, [path.as_str(), "self", "crate::model::Other"]);
}

use std::{fs, path::Path};

use archlens::parser::parse_source;
use archlens::resolver::ProjectIndex;
use archlens::resolver::rust::resolve_rust_import_with_tail;
use archlens::{AnalysisConfig, ImportKind, Language, analyze};

fn write_fixture(root: &Path, files: &[(&str, &str)]) {
    for (path, source) in files {
        let file = root.join(path);
        fs::create_dir_all(file.parent().expect("parent directory"))
            .expect("create fixture directory");
        fs::write(file, source).expect("write fixture source");
    }
}

#[test]
fn resolves_rust_paths_from_the_custom_library_entry_and_through_reexports() {
    let temp = tempfile::tempdir().expect("tempdir");
    let root = temp.path();
    write_fixture(
        root,
        &[
            (
                "Cargo.toml",
                "[package]\nname = 'library-fixture'\nversion = '0.1.0'\nedition = '2024'\n[lib]\npath = 'library/lib.rs'\n",
            ),
            (
                "library/lib.rs",
                "pub mod consumer;\npub mod facade;\npub mod feature;\nmod model;\npub struct RootType;\npub use model::*;",
            ),
            (
                "library/model.rs",
                "pub struct Record;\npub struct RootRecord;",
            ),
            ("library/facade.rs", "pub use crate::model::Record;"),
            (
                "library/consumer.rs",
                "use crate::{RootType, RootRecord, facade::Record};",
            ),
            ("library/feature.rs", "pub mod deeper;\npub struct Feature;"),
            ("library/feature/deeper.rs", "pub mod entry;"),
            (
                "library/feature/deeper/entry.rs",
                "use super::super as ancestor;\nuse super::super::Feature;\nuse crate::*;",
            ),
        ],
    );
    let mut config = AnalysisConfig::new(root);
    config.git.enabled = false;
    config.include_mod_decls = true;
    let graph = analyze(&config).expect("analyze Rust crate").file_graph;
    let edge = |from: &str, to: &str| {
        graph
            .edges
            .iter()
            .find(|edge| edge.from == from && edge.to == to)
            .unwrap_or_else(|| panic!("missing {from} -> {to}, graph: {:?}", graph.edges))
    };

    assert_eq!(
        edge("library/lib.rs", "library/feature.rs").kind,
        ImportKind::ModuleDecl
    );
    assert_eq!(
        edge("library/consumer.rs", "library/lib.rs").symbols,
        ["RootType"]
    );
    assert_eq!(
        edge("library/consumer.rs", "library/model.rs").symbols,
        ["Record", "RootRecord"]
    );
    let nested = "library/feature/deeper/entry.rs";
    assert_eq!(edge(nested, "library/feature.rs").lines, [1, 2]);
    assert_eq!(edge(nested, "library/lib.rs").lines, [3]);
}

#[test]
fn keeps_a_production_module_with_the_same_name_as_a_nested_test_module() {
    let temp = tempfile::tempdir().expect("tempdir");
    let root = temp.path();
    write_fixture(
        root,
        &[
            (
                "standalone/src/lib.rs",
                "pub mod billing;\npub mod definitions;\npub mod diagnostics;",
            ),
            (
                "standalone/src/billing.rs",
                "#[cfg(test)]\nmod diagnostics;\nuse crate::definitions::Invoice;\npub fn archive(_: Invoice) {}",
            ),
            ("standalone/src/definitions.rs", "pub struct Invoice;"),
            ("standalone/src/diagnostics.rs", "pub struct Log;"),
            ("standalone/src/billing/diagnostics/mod.rs", "mod helpers;"),
            (
                "standalone/src/billing/diagnostics/helpers.rs",
                "pub struct TestLog;",
            ),
        ],
    );
    let mut config = AnalysisConfig::new(root);
    config.git.enabled = false;
    let graph = analyze(&config)
        .expect("analyze standalone source")
        .file_graph;
    let files: Vec<_> = graph.files.iter().map(|file| file.path.as_str()).collect();
    assert_eq!(
        files,
        [
            "standalone/src/billing.rs",
            "standalone/src/definitions.rs",
            "standalone/src/diagnostics.rs",
            "standalone/src/lib.rs",
        ]
    );
    assert!(graph.edges.iter().any(|edge| {
        edge.from == "standalone/src/billing.rs"
            && edge.to == "standalone/src/definitions.rs"
            && edge.symbols == ["Invoice"]
    }));
}

#[test]
fn resolve_rust_import_with_tail_handles_empty_self_super_bin_and_integration_roots() {
    let temp = tempfile::tempdir().expect("tempdir");
    let root = temp.path();
    let files = [
        (
            "Cargo.toml",
            "[package]\nname = 'bin-app'\nversion = '0.1.0'\nedition = '2024'\n",
        ),
        (
            "src/main.rs",
            "mod feature;\npub struct AppConfig;\nfn main() {}\n",
        ),
        ("src/feature.rs", "pub mod deeper;\npub struct Feature;\n"),
        ("src/feature/deeper.rs", "pub mod leaf;\n"),
        ("src/feature/deeper/leaf.rs", "pub struct Leaf;\n"),
        ("tests/flat.rs", "pub struct Flat;\n"),
        ("tests/suite/main.rs", "mod sub;\npub struct SuiteRoot;\n"),
        ("tests/suite/sub.rs", "pub struct Sub;\n"),
        ("tests/no_main/sub.rs", "pub struct NoMainSub;\n"),
    ];
    write_fixture(root, &files);

    let parsed: Vec<_> = files
        .iter()
        .filter(|(path, _)| {
            Path::new(path)
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("rs"))
        })
        .map(|(path, source)| {
            parse_source(path, source, Language::Rust, true).expect("parse rust fixture")
        })
        .collect();
    let index = ProjectIndex::build(root, &parsed);

    // Empty and wildcard-only specifiers return None.
    for empty in ["", "::", "*", "::*"] {
        assert_eq!(
            resolve_rust_import_with_tail(&index, "src/main.rs", empty),
            None,
            "expected None for {empty:?}"
        );
    }

    // Wildcard crate root resolves to bin_entry (`src/main.rs`) with empty tail.
    assert_eq!(
        resolve_rust_import_with_tail(&index, "src/feature.rs", "crate::*"),
        Some(("src/main.rs".into(), vec![], true))
    );

    // `self::` resolves child module or falls back to `from_file` for local symbols.
    assert_eq!(
        resolve_rust_import_with_tail(&index, "src/feature.rs", "self::deeper::leaf::Leaf"),
        Some((
            "src/feature/deeper/leaf.rs".into(),
            vec!["Leaf".into()],
            false
        ))
    );
    assert_eq!(
        resolve_rust_import_with_tail(&index, "src/feature.rs", "self::Feature"),
        Some(("src/feature.rs".into(), vec!["Feature".into()], false))
    );

    // Multi-level `super::super::` resolves parent file fallback (`{base}.rs`).
    assert_eq!(
        resolve_rust_import_with_tail(
            &index,
            "src/feature/deeper/leaf.rs",
            "super::super::Feature"
        ),
        Some(("src/feature.rs".into(), vec!["Feature".into()], false))
    );

    // Crate name falls back to `bin_entry` when `lib_entry` is absent.
    assert_eq!(
        resolve_rust_import_with_tail(&index, "tests/flat.rs", "bin_app::AppConfig"),
        Some(("src/main.rs".into(), vec!["AppConfig".into()], false))
    );

    // Local child module without `self::`/`crate::` prefix.
    assert_eq!(
        resolve_rust_import_with_tail(&index, "src/main.rs", "feature::Feature"),
        Some(("src/feature.rs".into(), vec!["Feature".into()], false))
    );

    // Integration test crate root: `tests/suite/sub.rs` resolves `crate::` to `tests/suite/main.rs`,
    // whereas `tests/flat.rs` and `tests/no_main/sub.rs` do not have a test `main.rs` root.
    assert_eq!(
        resolve_rust_import_with_tail(&index, "tests/suite/sub.rs", "crate::SuiteRoot"),
        Some((
            "tests/suite/main.rs".into(),
            vec!["SuiteRoot".into()],
            false
        ))
    );
    assert_eq!(
        resolve_rust_import_with_tail(&index, "tests/flat.rs", "crate::feature::Feature"),
        Some(("src/feature.rs".into(), vec!["Feature".into()], false))
    );
    assert_eq!(
        resolve_rust_import_with_tail(&index, "tests/no_main/sub.rs", "crate::feature::Feature"),
        Some(("src/feature.rs".into(), vec!["Feature".into()], false))
    );
}

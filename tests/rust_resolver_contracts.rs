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

#[test]
fn resolves_rust_type_aliases_consts_statics_macros_and_aliased_reexports() {
    let temp = tempfile::tempdir().expect("tempdir");
    let root = temp.path();
    write_fixture(
        root,
        &[
            (
                "Cargo.toml",
                "[package]\nname = 'symbols-fixture'\nversion = '0.1.0'\nedition = '2024'\n",
            ),
            (
                "src/lib.rs",
                concat!(
                    "pub mod consumer;\n",
                    "pub mod defs;\n",
                    "pub mod facade;\n",
                    "mod model;\n",
                    "pub type AppResult<T> = std::result::Result<T, String>;\n",
                    "pub const MAX_ITEMS: usize = 8;\n",
                    "pub static DEFAULT_TAG: &str = \"v1\";\n",
                    "macro_rules! build_id { () => { 1 }; }\n",
                    "pub use defs::*;\n",
                    "pub use crate::model::Record as PublicRecord;\n",
                    "pub use crate::model::Secret as _;\n",
                ),
            ),
            (
                "src/defs.rs",
                "pub type WildAlias = u64;\npub const WILD_LIMIT: usize = 4;\n",
            ),
            (
                "src/model.rs",
                "pub struct Record;\npub struct Secret;\npub struct ConstDep;\n",
            ),
            (
                "src/facade.rs",
                "pub use crate::model::Record as FacadeRecord;\n",
            ),
            (
                "src/consumer.rs",
                concat!(
                    "use crate::AppResult;\n",
                    "use crate::MAX_ITEMS;\n",
                    "use crate::DEFAULT_TAG;\n",
                    "use crate::build_id;\n",
                    "use crate::WildAlias;\n",
                    "use crate::WILD_LIMIT;\n",
                    "use crate::PublicRecord;\n",
                    "use crate::facade::FacadeRecord;\n",
                    "pub const DEP_REF: Option<crate::model::ConstDep> = None;\n",
                ),
            ),
        ],
    );

    let mut config = AnalysisConfig::new(root);
    config.git.enabled = false;
    let graph = analyze(&config).expect("analyze Rust crate").file_graph;

    let consumer_node = graph
        .files
        .iter()
        .find(|f| f.path == "src/consumer.rs")
        .expect("consumer node");
    assert!(
        consumer_node.unresolved_imports.is_empty(),
        "unexpected unresolved imports: {:?}",
        consumer_node.unresolved_imports
    );

    let edge = |from: &str, to: &str| {
        graph
            .edges
            .iter()
            .find(|e| e.from == from && e.to == to)
            .unwrap_or_else(|| panic!("missing {from} -> {to}, edges: {:?}", graph.edges))
    };

    let lib_edge = edge("src/consumer.rs", "src/lib.rs");
    for sym in ["AppResult", "MAX_ITEMS", "DEFAULT_TAG", "build_id"] {
        assert!(
            lib_edge.symbols.contains(&sym.to_string()),
            "expected {sym} on consumer -> lib edge, got {:?}",
            lib_edge.symbols
        );
    }

    let defs_edge = edge("src/consumer.rs", "src/defs.rs");
    for sym in ["WildAlias", "WILD_LIMIT"] {
        assert!(
            defs_edge.symbols.contains(&sym.to_string()),
            "expected {sym} on consumer -> defs edge, got {:?}",
            defs_edge.symbols
        );
    }

    let model_edge = edge("src/consumer.rs", "src/model.rs");
    for sym in ["PublicRecord", "FacadeRecord", "ConstDep"] {
        assert!(
            model_edge.symbols.contains(&sym.to_string()),
            "expected {sym} on consumer -> model edge, got {:?}",
            model_edge.symbols
        );
    }
}

#[test]
fn excludes_compound_cfg_test_modules_while_keeping_cfg_not_test() {
    let temp = tempfile::tempdir().expect("tempdir");
    let root = temp.path();
    write_fixture(
        root,
        &[
            (
                "Cargo.toml",
                "[package]\nname = 'cfg-fixture'\nversion = '0.1.0'\nedition = '2024'\n",
            ),
            (
                "src/lib.rs",
                concat!(
                    "#[cfg(all(test, feature = \"extra\"))]\n",
                    "mod all_test_mod;\n",
                    "#[cfg(any(test, feature = \"bench\"))]\n",
                    "mod any_test_mod;\n",
                    "#[cfg(not(test))]\n",
                    "pub mod prod_only;\n",
                    "#[cfg_attr(test, allow(dead_code))]\n",
                    "pub mod prod_with_cfg_attr;\n",
                ),
            ),
            ("src/all_test_mod.rs", "pub struct AllTestHelper;\n"),
            ("src/any_test_mod.rs", "pub struct AnyTestHelper;\n"),
            ("src/prod_only.rs", "pub struct ProdOnly;\n"),
            ("src/prod_with_cfg_attr.rs", "pub struct ProdCfgAttr;\n"),
        ],
    );

    let mut config = AnalysisConfig::new(root);
    config.git.enabled = false;
    let graph = analyze(&config).expect("analyze cfg crate").file_graph;
    let files: Vec<_> = graph.files.iter().map(|f| f.path.as_str()).collect();

    assert_eq!(
        files,
        [
            "src/lib.rs",
            "src/prod_only.rs",
            "src/prod_with_cfg_attr.rs",
        ]
    );
}

#[test]
fn rust_resolution_symbols_respect_visibility_cfg_test_inline_mods_and_grouped_aliases() {
    let temp = tempfile::tempdir().expect("tempdir");
    let root = temp.path();
    write_fixture(
        root,
        &[
            (
                "Cargo.toml",
                "[package]\nname = 'resolution-symbols'\nversion = '0.1.0'\nedition = '2024'\n",
            ),
            (
                "src/lib.rs",
                concat!(
                    "pub mod consumer;\n",
                    "pub mod defs;\n",
                    "pub mod facade;\n",
                    "pub mod fallback;\n",
                    "pub mod model;\n",
                    "pub mod private_check;\n",
                    "pub use crate::defs::*;\n",
                    "pub use crate::fallback::*;\n",
                ),
            ),
            ("src/model.rs", "pub struct Record;\npub struct Other;\n"),
            (
                "src/defs.rs",
                concat!(
                    "#[cfg(test)]\n",
                    "pub type TestOnlyType = u8;\n",
                    "#[cfg(all(test, feature = \"extra\"))]\n",
                    "pub type AllTestType = u8;\n",
                    "#[cfg(not(test))]\n",
                    "pub type ProdCfgType = u8;\n",
                    "#[cfg_attr(test, allow(dead_code))]\n",
                    "pub type CfgAttrType = u8;\n",
                    "pub mod inline_defs {\n",
                    "    pub type InlineType = u8;\n",
                    "}\n",
                    "mod tests {\n",
                    "    pub type ModTestsType = u8;\n",
                    "}\n",
                ),
            ),
            (
                "src/fallback.rs",
                concat!(
                    "pub struct TestOnlyType;\n",
                    "pub struct AllTestType;\n",
                    "pub struct ModTestsType;\n",
                ),
            ),
            (
                "src/facade.rs",
                concat!(
                    "use crate::model::Record as PrivateAlias; pub use crate::model::Record;\n",
                    "pub use crate::model::{Record as GroupedRecord, self as model_mod};\n",
                    "pub use crate::model::Other; pub use crate::model::Record as SameLineAlias;\n",
                    "pub fn touch(_: PrivateAlias) {}\n",
                ),
            ),
            (
                "src/consumer.rs",
                concat!(
                    "use crate::{AllTestType, CfgAttrType, InlineType, ModTestsType, ProdCfgType, TestOnlyType};\n",
                    "use crate::facade::{GroupedRecord, Other, Record, SameLineAlias, model_mod};\n",
                    "pub fn use_all(_: ProdCfgType, _: CfgAttrType, _: InlineType, _: TestOnlyType, _: AllTestType, _: ModTestsType, _: Record, _: GroupedRecord, _: SameLineAlias, _: Other, _: model_mod::Record) {}\n",
                ),
            ),
            (
                "src/private_check.rs",
                "use crate::facade::PrivateAlias;\npub fn check(_: PrivateAlias) {}\n",
            ),
        ],
    );

    let mut config = AnalysisConfig::new(root);
    config.git.enabled = false;
    let graph = analyze(&config)
        .expect("analyze resolution symbols crate")
        .file_graph;

    let edge = |from: &str, to: &str| {
        graph
            .edges
            .iter()
            .find(|e| e.from == from && e.to == to)
            .unwrap_or_else(|| {
                let edges: Vec<_> = graph
                    .edges
                    .iter()
                    .map(|e| format!("{} -> {} ({:?})", e.from, e.to, e.symbols))
                    .collect();
                panic!("missing edge {from} -> {to}; edges:\n{}", edges.join("\n"))
            })
    };

    let defs_edge = edge("src/consumer.rs", "src/defs.rs");
    for sym in ["ProdCfgType", "CfgAttrType", "InlineType"] {
        assert!(
            defs_edge.symbols.contains(&sym.to_string()),
            "expected {sym} on consumer -> defs edge, got {:?}",
            defs_edge.symbols
        );
    }
    for excluded in ["TestOnlyType", "AllTestType", "ModTestsType"] {
        assert!(
            !defs_edge.symbols.contains(&excluded.to_string()),
            "did not expect {excluded} on consumer -> defs edge, got {:?}",
            defs_edge.symbols
        );
    }

    let fallback_edge = edge("src/consumer.rs", "src/fallback.rs");
    for sym in ["TestOnlyType", "AllTestType", "ModTestsType"] {
        assert!(
            fallback_edge.symbols.contains(&sym.to_string()),
            "expected {sym} on consumer -> fallback edge, got {:?}",
            fallback_edge.symbols
        );
    }

    let model_edge = edge("src/consumer.rs", "src/model.rs");
    for sym in [
        "Record",
        "GroupedRecord",
        "SameLineAlias",
        "Other",
        "model_mod",
    ] {
        assert!(
            model_edge.symbols.contains(&sym.to_string()),
            "expected {sym} on consumer -> model edge, got {:?}",
            model_edge.symbols
        );
    }

    assert!(
        !graph
            .edges
            .iter()
            .any(|e| e.from == "src/private_check.rs" && e.to == "src/model.rs"),
        "private `use ... as PrivateAlias` must not be treated as a re-export"
    );
}

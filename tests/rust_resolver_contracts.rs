use std::{fs, path::Path};

use archlens::parser::{parse_file, parse_source};
use archlens::resolver::rust::resolve_rust_import_with_tail;
use archlens::resolver::{ProjectIndex, resolve_file_graph};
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
fn rust_module_lookup_preserves_long_tails_and_deep_module_priority() {
    let mut index = ProjectIndex::default();
    let module = format!("{}leaf", "feature/".repeat(48));
    let nested = format!("src/{module}/mod.rs");
    let direct = format!("src/{module}.rs");
    index
        .known_files
        .extend(["src/lib.rs".into(), "src/feature.rs".into(), nested.clone()]);
    let suffix = format!("{}Item", "inner::".repeat(4096));
    let path = format!("crate::{}::{suffix}::*", module.replace('/', "::"));
    let expected: Vec<_> = suffix.split("::").map(str::to_owned).collect();
    assert_eq!(
        resolve_rust_import_with_tail(&index, "src/lib.rs", &path),
        Some((nested, expected.clone(), true))
    );
    index.known_files.insert(direct.clone());
    assert_eq!(
        resolve_rust_import_with_tail(&index, "src/lib.rs", &path),
        Some((direct, expected, true))
    );
}

#[test]
fn rust_module_lookup_keeps_normalization_for_custom_specifiers() {
    let mut index = ProjectIndex::default();
    index.known_files.insert("src/model.rs".into());
    let path = format!("self::{}model::Record", "nested::..::".repeat(21));
    assert_eq!(
        resolve_rust_import_with_tail(&index, "src/lib.rs", &path),
        Some((
            "src/model.rs".to_string(),
            vec!["Record".to_string()],
            false
        ))
    );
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

    // Both Cargo layouts start their own crates. A helper with no test root
    // still uses the enclosing package.
    assert_eq!(
        resolve_rust_import_with_tail(&index, "tests/suite/sub.rs", "crate::SuiteRoot"),
        Some((
            "tests/suite/main.rs".into(),
            vec!["SuiteRoot".into()],
            false
        ))
    );
    assert_eq!(
        resolve_rust_import_with_tail(&index, "tests/flat.rs", "crate::Flat"),
        Some(("tests/flat.rs".into(), vec!["Flat".into()], false))
    );
    assert_eq!(
        resolve_rust_import_with_tail(&index, "tests/flat.rs", "bin_app::feature::Feature"),
        Some(("src/feature.rs".into(), vec!["Feature".into()], false))
    );
    assert_eq!(
        resolve_rust_import_with_tail(&index, "tests/no_main/sub.rs", "crate::feature::Feature"),
        Some(("src/feature.rs".into(), vec!["Feature".into()], false))
    );
}

#[test]
fn flat_integration_tests_resolve_sibling_modules_from_the_test_crate() {
    let temp = tempfile::tempdir().unwrap();
    write_fixture(
        temp.path(),
        &[
            (
                "pkg/Cargo.toml",
                "[package]\nname = 'demo'\nversion = '0.1.0'\nedition = '2024'",
            ),
            ("pkg/src/lib.rs", "pub mod support;"),
            ("pkg/src/support.rs", "pub struct FromLibrary;"),
            (
                "pkg/tests/case.rs",
                "mod support;\nuse support::A;\nuse self::support::B;\nuse crate::support::C;\nmod case { mod probe; }",
            ),
            (
                "pkg/tests/support/mod.rs",
                "pub struct A; pub struct B; pub struct C;",
            ),
            ("pkg/tests/case/probe.rs", "use crate::support::A;"),
            ("pkg/tests/case/support.rs", "pub struct Decoy;"),
        ],
    );
    let mut config = AnalysisConfig::new(temp.path());
    config.git.enabled = false;
    config.include_tests = true;
    config.include_mod_decls = true;
    let report = analyze(&config).unwrap();
    let edges: Vec<_> = report
        .file_graph
        .edges
        .iter()
        .filter(|edge| edge.from.starts_with("pkg/tests/"))
        .map(|edge| (edge.from.as_str(), edge.to.as_str(), edge.lines.as_slice()))
        .collect();
    assert_eq!(
        edges,
        [
            ("pkg/tests/case.rs", "pkg/tests/case/probe.rs", &[5][..]),
            (
                "pkg/tests/case.rs",
                "pkg/tests/support/mod.rs",
                &[1, 2, 3, 4]
            ),
            ("pkg/tests/case/probe.rs", "pkg/tests/support/mod.rs", &[1]),
        ]
    );
}

#[test]
fn another_test_binary_is_not_an_imported_library_module() {
    let temp = tempfile::tempdir().unwrap();
    write_fixture(
        temp.path(),
        &[
            (
                "Cargo.toml",
                "[package]\nname = 'demo'\nversion = '0.1.0'\nedition = '2024'",
            ),
            ("src/lib.rs", "pub mod profiles; mod tests { mod unit; }"),
            ("src/profiles.rs", "pub struct Profile;"),
            ("src/tests/unit.rs", "use crate::profiles::Profile;"),
            ("tests/profiles.rs", "pub struct Other;"),
            (
                "tests/engine.rs",
                "use demo::profiles;\nuse profiles::Profile;",
            ),
        ],
    );
    let mut config = AnalysisConfig::new(temp.path());
    config.git.enabled = false;
    config.include_tests = true;
    let report = analyze(&config).unwrap();
    let edges: Vec<_> = report
        .file_graph
        .edges
        .iter()
        .map(|edge| (edge.from.as_str(), edge.to.as_str()))
        .collect();
    assert_eq!(
        edges,
        [
            ("src/tests/unit.rs", "src/profiles.rs"),
            ("tests/engine.rs", "src/profiles.rs"),
        ]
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

    // Callers that supply parsed files directly must resolve the same aliases
    // and extra declarations as an end-to-end scan.
    let parsed: Vec<_> = graph
        .files
        .iter()
        .map(|file| {
            parse_file(
                &root.join(&file.path),
                &file.path,
                file.language,
                config.include_tests,
            )
            .expect("parse Rust source")
        })
        .collect();
    let standalone = resolve_file_graph(
        root,
        &parsed,
        config.include_mod_decls,
        config.include_tests,
    );
    assert_eq!(standalone.edges, graph.edges);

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

#[test]
fn rust_reexports_track_original_names_through_long_and_wildcard_chains() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write_fixture(
        root,
        &[
            (
                "Cargo.toml",
                "[package]\nname = 'facades'\nversion = '0.1.0'\n",
            ),
            (
                "src/lib.rs",
                "mod client; mod first; mod second; mod model; mod other; mod all; mod exports; mod chain;\nmod step0; mod step1; mod step2; mod step3; mod step4; mod step5; mod step6; mod step7;\npub use crate::first::Original as Public;",
            ),
            (
                "src/client.rs",
                "use crate::{Public, all::Shared, chain::Deep, exports::ViaRoot};",
            ),
            (
                "src/first.rs",
                "pub use crate::second::Input as Original;\npub use crate::other::Public;",
            ),
            ("src/second.rs", "pub use crate::model::Input;"),
            (
                "src/model.rs",
                "pub struct Input;\npub struct Deep;\npub struct Shared;",
            ),
            ("src/other.rs", "pub struct Public;"),
            ("src/all.rs", "pub use crate::exports::*;"),
            (
                "src/exports.rs",
                "pub use crate::model::Shared;\npub use crate::Public as ViaRoot;",
            ),
            ("src/chain.rs", "pub use crate::step0::Deep;"),
        ],
    );
    for i in 0..8 {
        let next = if i == 7 {
            "model".to_owned()
        } else {
            format!("step{}", i + 1)
        };
        fs::write(
            root.join(format!("src/step{i}.rs")),
            format!("pub use crate::{next}::Deep;"),
        )
        .unwrap();
    }
    let mut config = AnalysisConfig::new(root);
    config.git.enabled = false;
    let report = analyze(&config).unwrap();
    let dependencies: Vec<_> = report
        .file_graph
        .edges
        .iter()
        .filter(|edge| edge.from == "src/client.rs")
        .collect();
    assert_eq!(dependencies.len(), 1, "{dependencies:?}");
    assert_eq!(dependencies[0].to, "src/model.rs");
    assert_eq!(
        dependencies[0].symbols,
        ["Deep", "Public", "Shared", "ViaRoot"]
    );
}

#[test]
fn rust_imports_can_revisit_a_facade_under_a_different_name() {
    let dir = tempfile::tempdir().unwrap();
    write_fixture(
        dir.path(),
        &[
            (
                "Cargo.toml",
                "[package]\nname = 'facades'\nversion = '0.1.0'\n",
            ),
            ("src/lib.rs", "mod client; mod a; mod b; mod model;"),
            ("src/client.rs", "use crate::a::Public;"),
            (
                "src/a.rs",
                "pub use crate::b::Middle as Public;\npub use crate::model::Item;",
            ),
            ("src/b.rs", "pub use crate::a::Item as Middle;"),
            ("src/model.rs", "pub struct Item;"),
        ],
    );
    let mut config = AnalysisConfig::new(dir.path());
    config.git.enabled = false;
    let graph = analyze(&config).unwrap().file_graph;
    let edge = graph
        .edges
        .iter()
        .find(|edge| edge.from == "src/client.rs")
        .unwrap();
    assert_eq!(edge.to, "src/model.rs");
    assert_eq!(edge.symbols, ["Public"]);
}

#[test]
fn rust_wildcard_cycles_search_other_branches_without_inventing_missing_exports() {
    let dir = tempfile::tempdir().unwrap();
    write_fixture(
        dir.path(),
        &[
            (
                "Cargo.toml",
                "[package]\nname = 'facades'\nversion = '0.1.0'\n",
            ),
            (
                "src/lib.rs",
                "mod client; mod a; mod b; mod model;\npub use crate::a::*;",
            ),
            ("src/client.rs", "use crate::{Item, Missing};"),
            ("src/a.rs", "pub use crate::b::*;\npub use crate::model::*;"),
            ("src/b.rs", "pub use crate::a::*;"),
            ("src/model.rs", "pub struct Item;"),
        ],
    );
    let mut config = AnalysisConfig::new(dir.path());
    config.git.enabled = false;
    let graph = analyze(&config).unwrap().file_graph;
    let client = graph
        .files
        .iter()
        .find(|f| f.path == "src/client.rs")
        .unwrap();
    assert_eq!(client.unresolved_imports, ["crate::Missing"]);
    let edge = graph
        .edges
        .iter()
        .find(|edge| edge.from == "src/client.rs")
        .unwrap();
    assert_eq!(edge.to, "src/model.rs");
    assert_eq!(edge.symbols, ["Item"]);
}

#[test]
fn rust_inline_modules_preserve_sibling_paths_and_test_scope() {
    let dir = tempfile::tempdir().expect("tempdir");
    write_fixture(
        dir.path(),
        &[
            (
                "src/lib.rs",
                r"pub mod feature {
    pub mod io {
        #[cfg(test)]
        // The helper belongs to this module, not the crate root.
        mod helper;
        pub mod leaf;
    }
    #[cfg(test)]
    mod support {
        mod extra;
    }
}
pub mod helper;
",
            ),
            ("src/helper.rs", "pub struct Live;"),
            ("src/feature/io/helper.rs", "pub struct Mock;"),
            ("src/feature/io/leaf/mod.rs", "pub struct Leaf;"),
            ("src/feature/support/extra.rs", "pub struct Extra;"),
        ],
    );
    let mut config = AnalysisConfig::new(dir.path());
    config.git.enabled = false;
    config.include_mod_decls = true;
    for include_tests in [false, true] {
        config.include_tests = include_tests;
        let graph = analyze(&config).expect("analyze nested modules").file_graph;
        let mut children = vec!["src/feature/io/leaf/mod.rs", "src/helper.rs"];
        if include_tests {
            children.extend(["src/feature/io/helper.rs", "src/feature/support/extra.rs"]);
        }
        children.sort_unstable();
        let paths: Vec<_> = graph.files.iter().map(|file| file.path.as_str()).collect();
        let mut expected = children.clone();
        expected.push("src/lib.rs");
        assert_eq!(paths, expected);
        let mut targets: Vec<_> = graph
            .edges
            .iter()
            .filter(|edge| edge.from == "src/lib.rs")
            .map(|edge| edge.to.as_str())
            .collect();
        targets.sort_unstable();
        assert_eq!(targets, children);
    }
}

#[test]
fn rust_inline_modules_preserve_deep_items_and_return_to_the_outer_scope() {
    let dir = tempfile::tempdir().expect("tempdir");
    let depth = 4_096;
    let source = format!(
        "{}pub struct Deep; pub use std::io::Read;{}\n#[cfg({}test{})] mod helpers;\npub use std::io::Write;",
        "pub mod child {".repeat(depth),
        "}".repeat(depth),
        "all(".repeat(depth),
        ")".repeat(depth),
    );
    write_fixture(dir.path(), &[("src/lib.rs", &source)]);
    let parsed = parse_source("src/lib.rs", &source, Language::Rust, false).expect("parse Rust");
    assert_eq!(parsed.cfg_test_mods, ["helpers"]);
    let imports: Vec<_> = parsed
        .raw_imports
        .iter()
        .map(|item| item.specifier.as_str())
        .collect();
    assert_eq!(imports, ["std::io::Read", "std::io::Write"]);
    let mut config = AnalysisConfig::new(dir.path());
    config.git.enabled = false;
    let graph = analyze(&config)
        .expect("resolve the nested module")
        .file_graph;
    assert_eq!(graph.files[0].declarations[0].name, "Deep");
    let report = archlens::find_unused_reexports(&config).expect("scan Rust");
    let [inner, outer] = report.unused.as_slice() else {
        panic!("expected the two unused imports");
    };
    assert_eq!(inner.symbol, "Read");
    assert_eq!(inner.module_path.len(), depth);
    assert!(inner.module_path.iter().all(|part| part == "child"));
    assert_eq!(outer.symbol, "Write");
    assert_eq!(outer.module_path, [] as [String; 0]);
}

#[test]
fn rust_inline_module_paths_bind_before_an_equally_named_crate_module() {
    let dir = tempfile::tempdir().expect("tempdir");
    write_fixture(
        dir.path(),
        &[
            (
                "src/lib.rs",
                r"pub mod helper;
pub mod outer {
    pub fn first(_: helper::Error) {}
    pub fn second(_: self::helper::Result<()>) {}
    pub mod nested {
        use super::helper::Write;
        pub fn third(_: &dyn Write) {}
    }
    pub mod helper;
}
",
            ),
            ("src/helper.rs", "pub use std::fmt::{Error, Result, Write};"),
            (
                "src/outer/helper.rs",
                "pub use std::io::{Error, Result, Write};",
            ),
        ],
    );
    let mut config = AnalysisConfig::new(dir.path());
    config.git.enabled = false;
    let graph = analyze(&config)
        .expect("analyze local module paths")
        .file_graph;
    let dependencies: Vec<_> = graph
        .edges
        .iter()
        .filter(|edge| edge.from == "src/lib.rs")
        .map(|edge| (edge.to.as_str(), edge.lines.as_slice()))
        .collect();
    let report = archlens::find_unused_reexports(&config).expect("scan Rust");
    let unused: Vec<_> = report
        .unused
        .iter()
        .map(|item| (item.file.as_str(), item.symbol.as_str()))
        .collect();
    assert_eq!(
        unused,
        [
            ("src/helper.rs", "Error"),
            ("src/helper.rs", "Result"),
            ("src/helper.rs", "Write")
        ]
    );
    assert_eq!(
        dependencies,
        [("src/outer/helper.rs", [3, 4, 6].as_slice())]
    );
}

#[test]
fn rust_inline_super_keeps_local_bindings_in_the_same_file() {
    let dir = tempfile::tempdir().expect("tempdir");
    write_fixture(
        dir.path(),
        &[
            ("src/lib.rs", "pub mod feature;"),
            (
                "src/feature.rs",
                r"use std::io::Read as Reader;
pub use std::io::Write as Writer;
pub use worker::Task as Alias;
pub fn run() {}
const LIMIT: usize = 1;
macro_rules! define_error { (enum $name:ident {}) => { enum $name {} } }
define_error! { enum Generated {} }
#[cfg(test)]
mod support { pub struct Context; }
#[cfg(test)]
mod tests {
    use super::{run, LIMIT, Reader, Writer, Generated, support::Context, Alias};
    use super::*;
    use super::worker::Task;
}
mod worker;",
            ),
            ("src/feature/worker.rs", "pub struct Task;"),
        ],
    );
    let mut config = AnalysisConfig::new(dir.path());
    config.git.enabled = false;
    config.include_tests = true;
    let graph = analyze(&config).expect("analyze test imports").file_graph;
    let feature = graph
        .files
        .iter()
        .find(|f| f.path == "src/feature.rs")
        .unwrap();
    assert_eq!(feature.unresolved_imports, [] as [String; 0]);
    let edges: Vec<_> = graph
        .edges
        .iter()
        .map(|edge| (edge.from.as_str(), edge.to.as_str()))
        .collect();
    assert_eq!(edges, [("src/feature.rs", "src/feature/worker.rs")]);
    assert_eq!(graph.edges[0].lines, [3, 12, 14]);
}

#[test]
fn rust_inline_super_preserves_unresolved_references() {
    let dir = tempfile::tempdir().expect("tempdir");
    write_fixture(
        dir.path(),
        &[(
            "src/lib.rs",
            "mod missing; use self::Missing; mod caller { use super::{Missing, missing::Item, absent::*}; use crate::Unknown; }",
        )],
    );
    let mut config = AnalysisConfig::new(dir.path());
    config.git.enabled = false;
    let graph = analyze(&config)
        .expect("analyze missing imports")
        .file_graph;
    assert_eq!(
        graph.files[0].unresolved_imports,
        [
            "crate::Unknown",
            "self::Missing",
            "self::absent::*",
            "self::missing::Item"
        ]
    );
    assert_eq!(graph.edges, [] as [archlens::FileEdge; 0]);
}

#[test]
fn rust_inline_reexports_resolve_qualified_names_and_forwarding_aliases() {
    let dir = tempfile::tempdir().expect("tempdir");
    write_fixture(
        dir.path(),
        &[
            (
                "src/lib.rs",
                r"pub mod east {
    pub mod store;
    pub use self::store::{Record as Entry, Stamp, Record as Ticket};
}
pub mod west {
    pub mod store;
    pub use store::Record as Entry;
}
pub use east::Entry as Primary;
pub use west::Entry as Secondary;
pub mod client;",
            ),
            ("src/east/store.rs", "pub struct Record; pub struct Stamp;"),
            ("src/west/store.rs", "pub struct Record;"),
            (
                "src/client.rs",
                r"use crate::east::{Entry, Stamp};
use crate::west::Entry as Other;
use crate::Primary;
use crate::Secondary;
use crate::east::Ticket;
pub fn use_all(_: Entry, _: Other, _: Stamp, _: Primary, _: Secondary, _: Ticket) {}
",
            ),
        ],
    );
    let mut config = AnalysisConfig::new(dir.path());
    config.git.enabled = false;
    let graph = analyze(&config)
        .expect("analyze scoped public names")
        .file_graph;
    let edges: Vec<_> = graph
        .edges
        .iter()
        .filter(|edge| edge.from == "src/client.rs")
        .map(|edge| (edge.to.as_str(), edge.lines.as_slice()))
        .collect();
    assert_eq!(
        edges,
        [
            ("src/east/store.rs", [1, 3, 5].as_slice()),
            ("src/west/store.rs", [2, 4].as_slice()),
        ]
    );
    for file in graph.files {
        assert_eq!(file.unresolved_imports, [] as [String; 0]);
        assert_eq!(file.external_imports, [] as [String; 0]);
    }
}

#[test]
fn rust_inline_reexports_do_not_leak_names_into_the_parent() {
    let dir = tempfile::tempdir().expect("tempdir");
    write_fixture(
        dir.path(),
        &[
            (
                "src/lib.rs",
                r"pub mod model;
pub mod client;
pub mod inner { pub use crate::model::{Row as Entry, Stamp}; }
pub use crate::model::Row as _;
pub use crate::Missing;",
            ),
            ("src/model.rs", "pub struct Row; pub struct Stamp;"),
            ("src/client.rs", "use crate::{Entry, Stamp, Missing, _};"),
        ],
    );
    let mut config = AnalysisConfig::new(dir.path());
    config.git.enabled = false;
    let graph = analyze(&config)
        .expect("check unqualified names")
        .file_graph;
    let client = graph
        .files
        .iter()
        .find(|f| f.path == "src/client.rs")
        .unwrap();
    assert_eq!(
        client.unresolved_imports,
        ["crate::Entry", "crate::Missing", "crate::Stamp", "crate::_"]
    );
    assert!(!graph.edges.iter().any(|e| e.from == "src/client.rs"));
}

#[test]
fn rust_inline_reexports_follow_members_and_keep_wildcards_scoped() {
    let dir = tempfile::tempdir().expect("tempdir");
    write_fixture(
        dir.path(),
        &[
            (
                "src/lib.rs",
                r"pub mod store;
pub mod client;
pub mod outer {
    pub mod named { pub use crate::store::{self as storage, Record as Entry}; }
    pub mod all { pub use crate::store::*; }
}",
            ),
            (
                "src/store.rs",
                "pub struct Record; pub struct Stamp; impl Record { pub fn new() -> Self { Record } }",
            ),
            (
                "src/client.rs",
                r"use crate::outer::all::Stamp;
pub fn make(_: Stamp) { let _ = crate::outer::named::Entry::new(); }
pub fn indirect() { let _ = crate::outer::named::storage::Record::new(); }
use crate::Stamp as Unknown;",
            ),
        ],
    );
    let mut config = AnalysisConfig::new(dir.path());
    config.git.enabled = false;
    let graph = analyze(&config).expect("analyze wildcard scope").file_graph;
    let dep = graph
        .edges
        .iter()
        .find(|e| e.from == "src/client.rs")
        .expect("store dependency");
    assert_eq!(dep.to, "src/store.rs");
    assert_eq!(dep.lines, [1, 2, 3]);
    let client = graph
        .files
        .iter()
        .find(|f| f.path == "src/client.rs")
        .unwrap();
    assert_eq!(client.unresolved_imports, ["crate::Stamp"]);
}

#[test]
fn rust_inline_reexports_forward_a_wildcard_from_the_same_file() {
    let dir = tempfile::tempdir().expect("tempdir");
    write_fixture(
        dir.path(),
        &[
            (
                "src/lib.rs",
                "pub mod store; pub mod client; mod exports { pub use crate::store::Record as Entry; } pub use exports::*;",
            ),
            ("src/store.rs", "pub struct Record; pub struct Private;"),
            ("src/client.rs", "use crate::{Entry, Private};"),
        ],
    );
    let mut config = AnalysisConfig::new(dir.path());
    config.git.enabled = false;
    let graph = analyze(&config)
        .expect("analyze wildcard forwarding")
        .file_graph;
    let client = graph
        .files
        .iter()
        .find(|f| f.path == "src/client.rs")
        .unwrap();
    assert_eq!(client.unresolved_imports, ["crate::Private"]);
    let targets: Vec<_> = graph
        .edges
        .iter()
        .filter(|e| e.from == "src/client.rs")
        .map(|e| e.to.as_str())
        .collect();
    assert_eq!(targets, ["src/store.rs"]);
}

#[test]
fn explicit_module_aliases_preserve_qualified_calls_regardless_of_case() {
    let dir = tempfile::tempdir().unwrap();
    let files = [
        ("src/lib.rs", "pub mod api; pub mod model; pub mod client;"),
        ("src/api.rs", "pub use crate::model::{LIVE, TEST};"),
        ("src/model.rs", "pub const LIVE:u8=1;pub const TEST:u8=2;"),
        (
            "src/client.rs",
            "pub fn first() -> u8 { Portal::LIVE }
use crate::api as Portal;
use crate::api as хранилище;
pub fn second() -> u8 { хранилище::LIVE }
#[cfg(test)] pub fn helper() -> u8 { Portal::TEST }
use std::collections::BTreeMap as Map;
pub fn map() -> Map<u8,u8> { Map::new() }
mod child { pub struct Portal; impl Portal { pub const LIVE:u8=8; } pub fn read()->u8 {Portal::LIVE} }",
        ),
        ("src/client/Map.rs", "pub fn new() {}"),
    ];
    write_fixture(dir.path(), &files);
    let mut config = AnalysisConfig::new(dir.path());
    config.git.enabled = false;
    for include_tests in [false, true] {
        config.include_tests = include_tests;
        let parsed: Vec<_> = files
            .iter()
            .map(|(path, src)| parse_source(path, src, Language::Rust, include_tests).unwrap())
            .collect();
        for graph in [
            analyze(&config).unwrap().file_graph,
            resolve_file_graph(dir.path(), &parsed, false, include_tests),
        ] {
            let client = graph
                .files
                .iter()
                .find(|f| f.path == "src/client.rs")
                .unwrap();
            assert_eq!(client.unresolved_imports, [] as [String; 0]);
            assert_eq!(client.external_imports, ["std"]);
            let mut edges: Vec<_> = graph
                .edges
                .iter()
                .filter(|e| e.from == "src/client.rs")
                .map(|e| (e.to.as_str(), e.lines.clone()))
                .collect();
            edges.sort_unstable();
            let lines = if include_tests {
                vec![1, 4, 5]
            } else {
                vec![1, 4]
            };
            assert_eq!(edges, [("src/api.rs", vec![2, 3]), ("src/model.rs", lines)]);
        }
    }
}

#[test]
fn an_explicit_module_alias_preserves_the_reexport_kind() {
    let dir = tempfile::tempdir().unwrap();
    write_fixture(
        dir.path(),
        &[
            ("src/lib.rs", "pub mod api; pub mod model; pub mod facade;"),
            ("src/api.rs", "pub use crate::model::ID;"),
            ("src/model.rs", "pub const ID:u8=1;"),
            (
                "src/facade.rs",
                "use crate::api as Store;\npub use Store::ID;",
            ),
        ],
    );
    let mut config = AnalysisConfig::new(dir.path());
    config.git.enabled = false;
    let report = analyze(&config).unwrap();
    let edge = report
        .file_graph
        .edges
        .iter()
        .find(|e| e.from == "src/facade.rs" && e.to == "src/model.rs")
        .unwrap();
    assert_eq!(edge.kind, ImportKind::ReExport);
}

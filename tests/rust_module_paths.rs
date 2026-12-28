use std::fs;

use archlens::{AnalysisConfig, analyze, find_unused_reexports};
use tempfile::TempDir;

fn project(files: &[(&str, &str)]) -> TempDir {
    let dir = TempDir::new().unwrap();
    for (name, body) in files {
        let path = dir.path().join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap();
    }
    dir
}

#[test]
fn cfg_test_follows_the_path_attribute_instead_of_the_module_name() {
    let root = project(&[
        ("src/lib.rs", "pub mod feature; pub mod shared;"),
        ("src/shared.rs", "pub struct Public; pub struct TestOnly;"),
        (
            "src/feature.rs",
            r##"#[cfg(test)]
#[path = r#"helpers/data.rs"#]
// Keep this attribute attached to the module.
mod fixture;
pub mod nested {
    #[path = "assets.rs"]
    #[cfg(test)]
    mod entry;
}"##,
        ),
        ("src/helpers/data.rs", "pub use crate::shared::TestOnly;"),
        ("src/feature/nested/assets.rs", "pub fn helper() {}"),
        ("src/feature/fixture.rs", "pub use crate::shared::Public;"),
    ]);
    let mut config = AnalysisConfig::new(root.path());
    config.git.enabled = false;
    let report = analyze(&config).unwrap();
    let paths: Vec<_> = report
        .file_graph
        .files
        .iter()
        .map(|file| file.path.as_str())
        .collect();
    assert_eq!(
        paths,
        [
            "src/feature.rs",
            "src/feature/fixture.rs",
            "src/lib.rs",
            "src/shared.rs",
        ]
    );

    let exports = find_unused_reexports(&config).unwrap();
    let unused: Vec<_> = exports
        .unused
        .iter()
        .map(|item| item.symbol.as_str())
        .collect();
    assert_eq!(unused, ["Public"]);

    config.include_tests = true;
    assert_eq!(analyze(&config).unwrap().total_files, 6);
}

#[test]
fn test_paths_keep_their_own_scope_and_stay_under_the_scan_root() {
    let source = r#"
        #[cfg(test)] #[path = ".././fixtures//support.rs"] mod helper;
        #[cfg(test)] #[doc = "keep.rs"] mod regular;
        #[cfg(test)] #[path = "/src/absolute.rs"] mod absolute;
        #[cfg(test)] #[path = "../../outside.rs"] mod outside;
        #[cfg(test)] #[path = "prefix.rs\ttail.rs"] mod escaped;
        #[cfg(test)] #[path = "generated.inc"] mod generated;
    "#;
    let parsed =
        archlens::parser::parse_source("src/lib.rs", source, archlens::Language::Rust, false)
            .unwrap();
    assert_eq!(parsed.cfg_test_mods, ["fixtures/support.rs", "regular"]);
}

fn targets<'a>(report: &'a archlens::AnalysisReport, caller: &str) -> Vec<&'a str> {
    let mut files: Vec<_> = report
        .file_graph
        .edges
        .iter()
        .filter(|edge| edge.from == caller)
        .map(|edge| edge.to.as_str())
        .collect();
    files.sort_unstable();
    files
}

#[test]
fn explicit_modules_win_over_namesakes_and_forward_to_the_real_definitions() {
    let root = project(&[
        (
            "src/lib.rs",
            r##"#[path = r#"types/live.rs"#]
pub mod api;
pub mod user;
mod records;
#[cfg(test)]
#[path = "fixtures/helpers.rs"]
mod smoke;
#[cfg(test)]
use crate::smoke::probe;"##,
        ),
        (
            "src/user.rs",
            "use crate::api::VALUE;\nuse crate::api::child::ID;",
        ),
        (
            "src/types/live.rs",
            "pub use crate::records::VALUE;\npub mod child;",
        ),
        ("src/types/child.rs", "pub const ID:u8 = 42;"),
        ("src/types/live/child.rs", "pub const ID:u8 = 12;"),
        ("src/api.rs", "pub const VALUE:u8 = 12;"),
        ("src/api/child.rs", "pub const ID:u8 = 10;"),
        ("src/records.rs", "pub const VALUE:u8 = 27;"),
        ("src/fixtures/helpers.rs", "pub fn probe() {}"),
    ]);
    let mut config = AnalysisConfig::new(root.path());
    config.git.enabled = false;
    let report = analyze(&config).unwrap();
    assert_eq!(
        targets(&report, "src/user.rs"),
        ["src/records.rs", "src/types/child.rs"]
    );
    assert_eq!(targets(&report, "src/lib.rs"), [] as [&str; 0]);

    config.include_tests = true;
    config.include_mod_decls = true;
    let report = analyze(&config).unwrap();
    assert_eq!(
        targets(&report, "src/lib.rs"),
        [
            "src/fixtures/helpers.rs",
            "src/records.rs",
            "src/types/live.rs",
            "src/user.rs"
        ]
    );
    assert_eq!(
        targets(&report, "src/types/live.rs"),
        ["src/records.rs", "src/types/child.rs"]
    );
    assert_eq!(report.unresolved_import_count, 0);
}

#[test]
fn mappings_follow_the_declaring_crate_and_are_visible_to_earlier_files() {
    let root = project(&[
        ("src/lib.rs", "pub fn entry() {}"),
        (
            "tests/group/main.rs",
            r#"#[path = "../support/mod.rs"] mod support;
pub use support::infra::id;
mod check;"#,
        ),
        (
            "tests/group/check.rs",
            "use crate::id;\nuse crate::support::infra::id as sibling;",
        ),
        ("tests/support/mod.rs", "pub mod infra;"),
        ("tests/support/infra.rs", "pub fn id() {}"),
        (
            "tests/alpha.rs",
            r#"#[path = "one.rs"] mod service;
use service::ID;"#,
        ),
        (
            "tests/beta.rs",
            r#"#[path = "two.rs"] mod service;
use self::service::ID;"#,
        ),
        ("tests/one.rs", "pub const ID:u8 = 1;"),
        ("tests/two.rs", "pub const ID:u8 = 2;"),
    ]);
    let mut config = AnalysisConfig::new(root.path());
    config.git.enabled = false;
    config.include_tests = true;
    let report = analyze(&config).unwrap();
    assert_eq!(
        targets(&report, "tests/group/check.rs"),
        ["tests/support/infra.rs"]
    );
    assert_eq!(
        targets(&report, "tests/group/main.rs"),
        ["tests/support/infra.rs"]
    );
    assert_eq!(targets(&report, "tests/alpha.rs"), ["tests/one.rs"]);
    assert_eq!(targets(&report, "tests/beta.rs"), ["tests/two.rs"]);
    assert_eq!(report.unresolved_import_count, 0);
}

#[test]
fn a_missing_explicit_file_cannot_fall_back_to_a_different_module() {
    let root = project(&[
        (
            "src/lib.rs",
            r#"#[path = "missing.rs"] mod api;
#[path = "../../outside.rs"] mod outside;
pub mod caller;"#,
        ),
        (
            "src/caller.rs",
            "use crate::api::A;\nuse crate::outside::B;",
        ),
        ("src/api.rs", "pub struct A;"),
        ("src/outside.rs", "pub struct B;"),
    ]);
    let mut config = AnalysisConfig::new(root.path());
    config.git.enabled = false;
    config.include_mod_decls = true;
    let report = analyze(&config).unwrap();
    assert_eq!(targets(&report, "src/caller.rs"), [] as [&str; 0]);
    assert_eq!(targets(&report, "src/lib.rs"), ["src/caller.rs"]);
    assert_eq!(report.unresolved_import_count, 4);
}

#[test]
fn parent_and_crate_paths_follow_the_declaring_module_even_outside_its_directory() {
    let root = project(&[
        ("src/lib.rs", "pub fn local() {}"),
        (
            "tests/group/main.rs",
            r#"#[path = "../shared/check.rs"] mod check;
pub fn local() {}
mod sibling;
pub use check::TOKEN;"#,
        ),
        (
            "tests/shared/check.rs",
            r"use super::local;
use crate::TOKEN as ROOT_TOKEN;
pub const TOKEN:u8=42;",
        ),
        ("tests/group/sibling.rs", "use crate::check::TOKEN;"),
        (
            "tests/flat.rs",
            r#"#[path = "flat/helper.rs"] mod helper;
pub fn request() {}"#,
        ),
        ("tests/flat/helper.rs", "use super::request;"),
    ]);
    let mut config = AnalysisConfig::new(root.path());
    config.git.enabled = false;
    config.include_tests = true;
    let report = analyze(&config).unwrap();
    assert_eq!(targets(&report, "tests/flat/helper.rs"), ["tests/flat.rs"]);
    assert_eq!(
        targets(&report, "tests/shared/check.rs"),
        ["tests/group/main.rs"]
    );
    assert_eq!(
        targets(&report, "tests/group/sibling.rs"),
        ["tests/shared/check.rs"]
    );
    assert_eq!(report.unresolved_import_count, 0);
}

#[test]
fn conventional_children_and_inline_modules_can_declare_overrides() {
    let root = project(&[
        ("src/lib.rs", "mod consumer; pub mod feature;"),
        (
            "src/feature.rs",
            r#"pub mod inline {
    #[path = "types.rs"] pub mod external;
}
#[path = "handles/live.rs"] pub mod handle;"#,
        ),
        ("src/feature/inline/types.rs", "pub const A:u8 = 1;"),
        ("src/handles/live.rs", "pub const B:u8 = 2;"),
        ("src/handles/B.rs", "pub const DECOY:bool=true;"),
        (
            "src/consumer.rs",
            "use crate::feature::inline::external::A;\nuse crate::feature::handle::B;",
        ),
    ]);
    let mut config = AnalysisConfig::new(root.path());
    config.git.enabled = false;
    let report = analyze(&config).unwrap();
    assert_eq!(
        targets(&report, "src/consumer.rs"),
        ["src/feature/inline/types.rs", "src/handles/live.rs"]
    );
}

#[test]
fn parent_imports_see_redirects_without_guessing_a_parent_for_a_shared_file() {
    let root = project(&[
        (
            "src/lib.rs",
            r#"pub mod caller;
#[path="shared/mapped.rs"] pub mod api;"#,
        ),
        ("src/caller.rs", "use super::api::VALUE;"),
        ("src/shared/mapped.rs", "pub const VALUE:u8 = 12;"),
        ("src/api.rs", "pub const VALUE:u8 = 8;"),
        (
            "tests/group_a/main.rs",
            r#"#[path="../shared/helper.rs"] mod helper;
pub fn validate() {}"#,
        ),
        (
            "tests/group_b/main.rs",
            r#"#[path="../shared/helper.rs"] mod helper;
pub fn validate() {}"#,
        ),
        ("tests/shared/helper.rs", "use super::validate;"),
    ]);
    let mut config = AnalysisConfig::new(root.path());
    config.git.enabled = false;
    config.include_tests = true;
    let report = analyze(&config).unwrap();
    assert_eq!(targets(&report, "src/caller.rs"), ["src/shared/mapped.rs"]);
    assert_eq!(targets(&report, "tests/shared/helper.rs"), [] as [&str; 0]);
}

#[test]
fn binary_and_library_roots_can_map_the_same_name_independently() {
    let root = project(&[
        (
            "Cargo.toml",
            "[package]\nname=\"alias-model\"\nversion=\"0.1.0\"",
        ),
        (
            "src/lib.rs",
            r#"#[path="public/lib_api.rs"] pub mod api; use crate::api::ID;"#,
        ),
        (
            "src/main.rs",
            r#"#[path="private/bin_api.rs"] mod api; use crate::api::ID;"#,
        ),
        ("src/public/lib_api.rs", "pub const ID:u8 = 1;"),
        ("src/private/bin_api.rs", "pub const ID:u8 = 2;"),
    ]);
    let mut config = AnalysisConfig::new(root.path());
    config.git.enabled = false;
    let report = analyze(&config).unwrap();
    assert_eq!(targets(&report, "src/lib.rs"), ["src/public/lib_api.rs"]);
    assert_eq!(targets(&report, "src/main.rs"), ["src/private/bin_api.rs"]);
}

#[test]
fn private_imports_of_exported_modules_follow_the_declaring_test_binary() {
    let root = project(&[
        (
            "Cargo.toml",
            r#"[package]
name = "alias-model"
version = "0.1.0"
edition = "2024""#,
        ),
        ("src/lib.rs", "pub mod url;"),
        ("src/url.rs", "pub const VALUE:u8 = 0;"),
        (
            "tests/suite/main.rs",
            r#"#[path="../support/mod.rs"] mod support;
use db::url;
use db::marker as tag;
pub use support::database as db;
mod reader;"#,
        ),
        ("tests/support/mod.rs", "pub mod database;"),
        (
            "tests/support/database.rs",
            r#"#[path="postgres_url.rs"] pub mod url;
#[path="marker.rs"] pub mod marker;"#,
        ),
        ("tests/support/postgres_url.rs", "pub const VALUE:u8 = 60;"),
        ("tests/support/marker.rs", "pub const EXTRA:u8 = 3;"),
        (
            "tests/suite/reader.rs",
            "use crate::url;
use crate::tag;
pub fn value() -> u8 {url::VALUE + tag::EXTRA}",
        ),
    ]);
    let mut config = AnalysisConfig::new(root.path());
    config.include_tests = true;
    config.git.enabled = false;
    let report = analyze(&config).unwrap();
    assert_eq!(report.unresolved_import_count, 0);
    assert_eq!(
        targets(&report, "tests/suite/main.rs"),
        [
            "tests/support/database.rs",
            "tests/support/marker.rs",
            "tests/support/postgres_url.rs"
        ]
    );
    assert_eq!(
        targets(&report, "tests/suite/reader.rs"),
        ["tests/support/marker.rs", "tests/support/postgres_url.rs"]
    );
    for file in &report.file_graph.files {
        assert!(
            file.external_imports.is_empty(),
            "{}: {:?}",
            file.path,
            file.external_imports
        );
    }
}

#[test]
fn imported_modules_stay_local_to_their_owning_crate() {
    let root = project(&[
        (
            "library/Cargo.toml",
            r#"[package]
name="tools"
version="0.1.0""#,
        ),
        (
            "library/src/lib.rs",
            "pub mod shelf;
use self::shelf::records as private;
mod reader;",
        ),
        ("library/src/shelf.rs", "pub mod records;"),
        ("library/src/shelf/records.rs", "pub const VALUE:u8=11;"),
        (
            "library/src/reader.rs",
            "use super::private as local;
pub fn read()->u8{local::VALUE}",
        ),
        ("client/main.rs", "use tools::private::VALUE;"),
    ]);
    let mut config = AnalysisConfig::new(root.path());
    config.git.enabled = false;
    let report = analyze(&config).unwrap();
    assert_eq!(
        targets(&report, "library/src/reader.rs"),
        ["library/src/shelf/records.rs"]
    );
    let reader = report
        .file_graph
        .edges
        .iter()
        .find(|e| e.from == "library/src/reader.rs")
        .unwrap();
    assert_eq!(reader.lines, [1, 2]);
    assert!(!targets(&report, "client/main.rs").contains(&"library/src/shelf/records.rs"));
}

#[test]
fn cyclic_aliases_and_nested_or_inactive_imports_cannot_supply_root_modules() {
    let root = project(&[
        (
            "src/lib.rs",
            "mod details; mod reader;
use a as b;
use b as a;
mod inner {use crate::details::data as hidden;}
#[cfg(test)] use details::data as testing;
fn run(){use crate::details::data as block;}",
        ),
        ("src/details.rs", "pub mod data;"),
        ("src/details/data.rs", "pub const VALUE:u8=1;"),
        (
            "src/reader.rs",
            "use crate::a;
use crate::hidden;
use crate::testing;
use crate::block;",
        ),
    ]);
    let mut config = AnalysisConfig::new(root.path());
    config.git.enabled = false;
    let report = analyze(&config).unwrap();
    let reader = report
        .file_graph
        .files
        .iter()
        .find(|f| f.path == "src/reader.rs")
        .unwrap();
    assert_eq!(
        reader.unresolved_imports,
        [
            "crate::a",
            "crate::block",
            "crate::hidden",
            "crate::testing"
        ]
    );
    assert_eq!(targets(&report, "src/reader.rs"), [] as [&str; 0]);
}

#[test]
fn active_test_aliases_and_flat_test_bindings_resolve_scoped_references() {
    let root = project(&[
        (
            "Cargo.toml",
            r#"[package]
name="test-bindings"
version="0.1.0""#,
        ),
        (
            "src/lib.rs",
            "mod details;\n#[cfg(test)] use details::data as temp;\nmod reader;",
        ),
        ("src/details.rs", "pub mod data;"),
        ("src/details/data.rs", "pub const VALUE:u8=1;"),
        (
            "src/reader.rs",
            "#[cfg(test)] use crate::temp;\n#[cfg(test)] pub fn read()->u8{temp::VALUE}",
        ),
        (
            "tests/suite.rs",
            r#"#[path="shared/mod.rs"] mod kit;
use kit::data as values;
fn get() -> u8 { values::VALUE }"#,
        ),
        ("tests/shared/mod.rs", "pub mod data;"),
        ("tests/shared/data.rs", "pub const VALUE:u8=3;"),
    ]);
    let mut config = AnalysisConfig::new(root.path());
    config.git.enabled = false;
    assert_eq!(
        targets(&analyze(&config).unwrap(), "src/reader.rs"),
        [] as [&str; 0]
    );
    config.include_tests = true;
    let report = analyze(&config).unwrap();
    assert_eq!(report.unresolved_import_count, 0);
    for (from, to, lines) in [
        ("tests/suite.rs", "tests/shared/data.rs", [2, 3]),
        ("src/reader.rs", "src/details/data.rs", [1, 2]),
    ] {
        let edge = report
            .file_graph
            .edges
            .iter()
            .find(|e| e.from == from && e.to == to)
            .unwrap();
        assert_eq!(edge.lines, lines);
    }
}

#[test]
fn ambiguous_imports_and_values_do_not_create_module_links() {
    let root = project(&[
        (
            "src/lib.rs",
            "mod a;
mod b;
mod reader;
#[cfg(unix)] use a::nested as selected;
#[cfg(windows)] use b::nested as selected;
use a::Data as value;",
        ),
        ("src/a.rs", "pub struct Data; pub mod nested;"),
        ("src/a/nested.rs", "pub const VALUE:u8=1;"),
        ("src/a/Data.rs", "pub const VALUE:u8=99;"),
        ("src/b.rs", "pub mod nested;"),
        ("src/b/nested.rs", "pub const VALUE:u8=2;"),
        (
            "src/reader.rs",
            "use crate::selected::VALUE;\nuse crate::value::VALUE as OTHER;",
        ),
    ]);
    let mut config = AnalysisConfig::new(root.path());
    config.git.enabled = false;
    let report = analyze(&config).unwrap();
    assert_eq!(targets(&report, "src/reader.rs"), [] as [&str; 0]);
    assert_eq!(report.unresolved_import_count, 2);
}

#[test]
fn private_alias_cannot_take_a_public_name_from_the_same_line() {
    let root = project(&[
        (
            "src/lib.rs",
            "mod records; mod reader;\nuse records::Entry as Local; pub use records::Entry as Public;",
        ),
        ("src/records.rs", "pub struct Entry;"),
        ("src/reader.rs", "use crate::Public;"),
    ]);
    let mut config = AnalysisConfig::new(root.path());
    config.git.enabled = false;
    let report = analyze(&config).unwrap();
    assert_eq!(report.unresolved_import_count, 0);
    assert_eq!(targets(&report, "src/reader.rs"), ["src/records.rs"]);
}

#[test]
fn direct_lookup_keeps_the_reexport_site_and_analysis_follows_its_target() {
    let files = [
        (
            "src/lib.rs",
            "mod records; pub use records::shelf as public; mod reader;",
        ),
        ("src/records.rs", "pub mod shelf;"),
        ("src/records/shelf.rs", "pub struct Value;"),
        ("src/reader.rs", "use crate::public::Value;"),
    ];
    let root = project(&files);
    let parsed = files
        .iter()
        .map(|(path, source)| {
            archlens::parser::parse_source(path, source, archlens::Language::Rust, false).unwrap()
        })
        .collect::<Vec<_>>();
    let index = archlens::resolver::ProjectIndex::build(root.path(), &parsed);
    assert_eq!(
        archlens::resolver::rust::resolve_rust_import_with_tail(
            &index,
            "src/reader.rs",
            "crate::public::Value"
        ),
        Some((
            "src/lib.rs".into(),
            vec!["public".into(), "Value".into()],
            false
        ))
    );
    let mut config = AnalysisConfig::new(root.path());
    config.git.enabled = false;
    assert_eq!(
        targets(&analyze(&config).unwrap(), "src/reader.rs"),
        ["src/records/shelf.rs"]
    );
}

#[test]
fn an_unresolved_self_path_in_a_redirected_file_is_still_a_diagnostic() {
    let root = project(&[
        ("src/lib.rs", r#"#[path = "real/values.rs"] mod api;"#),
        ("src/real/values.rs", "use self::missing::T;"),
        ("src/real/missing.rs", "pub struct T;"),
    ]);
    let mut config = AnalysisConfig::new(root.path());
    config.git.enabled = false;
    let report = analyze(&config).unwrap();
    let values = report
        .file_graph
        .files
        .iter()
        .find(|f| f.path == "src/real/values.rs")
        .unwrap();
    assert_eq!(values.unresolved_imports, ["self::missing::T"]);
    assert_eq!(targets(&report, "src/real/values.rs"), [] as [&str; 0]);
}

#[test]
fn callers_before_the_module_owner_use_the_redirected_exports() {
    let root = project(&[
        (
            "src/consumer.rs",
            r"use crate::api::VALUE;
use crate::api as public;
fn read() -> u8 { VALUE + public::ALIAS }",
        ),
        (
            "src/lib.rs",
            r#"pub mod consumer;
#[path="types/live.rs"] pub mod api;
mod definitions;"#,
        ),
        ("src/api.rs", "pub use crate::definitions::VALUE;"),
        (
            "src/types/live.rs",
            r"pub use crate::definitions::VALUE;
pub use crate::definitions::ALIAS;
pub use crate::definitions::UNUSED;",
        ),
        (
            "src/definitions.rs",
            r"pub const VALUE:u8=27;
pub const ALIAS:u8=2;
pub const UNUSED:u8=7;",
        ),
    ]);
    let result = find_unused_reexports(&AnalysisConfig::new(root.path())).unwrap();
    let unused: Vec<_> = result
        .unused
        .iter()
        .map(|item| (item.file.as_str(), item.symbol.as_str()))
        .collect();
    assert_eq!(
        unused,
        [("src/api.rs", "VALUE"), ("src/types/live.rs", "UNUSED")]
    );
}

#[test]
fn glob_imports_and_test_callers_follow_nested_module_declarations() {
    let root = project(&[
        (
            "src/lib.rs",
            r#"#[path="shared/mod.rs"] pub mod api;
mod definitions;
#[cfg(test)]
#[path="fixtures/helper.rs"] mod smoke;"#,
        ),
        (
            "src/fixtures/helper.rs",
            r"use crate::api::public::*;
use crate::api::other::USED;",
        ),
        ("src/shared/mod.rs", "pub mod public; pub mod other;"),
        (
            "src/shared/public.rs",
            "pub use crate::definitions::EXPORTED;",
        ),
        (
            "src/shared/other.rs",
            "pub use crate::definitions::{USED, UNUSED};",
        ),
        (
            "src/definitions.rs",
            "pub const EXPORTED:u8=1;pub const USED:u8=2;pub const UNUSED:u8=3;",
        ),
    ]);
    let result = find_unused_reexports(&AnalysisConfig::new(root.path())).unwrap();
    let unused: Vec<_> = result
        .unused
        .iter()
        .map(|item| item.symbol.as_str())
        .collect();
    assert_eq!(unused, ["UNUSED"]);
}

#[test]
fn comments_and_raw_identifiers_do_not_hide_file_modules() {
    let root = project(&[
        (
            "src/lib.rs",
            r#"#[path="internal.rs"]pub mod/* {} */r#struct;
use crate::r#struct::Display;"#,
        ),
        ("src/internal.rs", "pub use std::fmt::Display;"),
    ]);
    let result = find_unused_reexports(&AnalysisConfig::new(root.path())).unwrap();
    assert_eq!(result.reexports_checked, 1);
    assert_eq!(result.unused, []);
}

#[test]
fn an_alias_can_cross_another_file_boundary_before_the_export() {
    let root = project(&[
        (
            "src/lib.rs",
            r#"#[path="shared/mod.rs"] pub mod api;
pub mod model;
pub mod caller;"#,
        ),
        (
            "src/model.rs",
            "pub const ONE:u32 = 41; pub const TWO:u32 = 2;",
        ),
        (
            "src/shared/mod.rs",
            r#"pub mod store;
#[path="conn.rs"] pub mod storage;"#,
        ),
        ("src/shared/store.rs", "pub use crate::model::{ONE,TWO};"),
        ("src/shared/conn.rs", "pub use crate::model::{ONE,TWO};"),
        (
            "src/caller.rs",
            "use crate::api as relay;
pub fn read()->u32 {relay::store::ONE + relay::storage::TWO}",
        ),
    ]);
    let result = find_unused_reexports(&AnalysisConfig::new(root.path())).unwrap();
    let unused: Vec<_> = result
        .unused
        .iter()
        .map(|item| (item.file.as_str(), item.symbol.as_str()))
        .collect();
    assert_eq!(
        unused,
        [
            ("src/shared/conn.rs", "ONE"),
            ("src/shared/store.rs", "TWO")
        ]
    );
}

#[test]
fn cargo_library_names_and_bare_redirects_survive_alias_resolution() {
    let root = project(&[
        (
            "Cargo.toml",
            r#"[package]
name="different-project"
version="0.1.0"
[lib]
name="public_api""#,
        ),
        (
            "src/lib.rs",
            r#"#[path="internal.rs"] pub mod exports;
use exports::Display;"#,
        ),
        (
            "src/internal.rs",
            "pub use std::fmt::{Debug, Display, Write};",
        ),
        ("tests/external.rs", "use public_api::exports::Debug;"),
    ]);
    let result = find_unused_reexports(&AnalysisConfig::new(root.path())).unwrap();
    assert_eq!(result.reexports_checked, 3);
    assert_eq!(
        result
            .unused
            .iter()
            .map(|item| item.symbol.as_str())
            .collect::<Vec<_>>(),
        ["Write"]
    );
}

fn unused_through_module(reader: &str) -> Vec<String> {
    let dir = project(&[
        (
            "src/lib.rs",
            r#"mod values;
#[path="storage/mod.rs"] pub mod hidden;
pub use hidden::data as exported;
mod reader;"#,
        ),
        ("src/values.rs", "pub const LIVE:u8=7; pub const IDLE:u8=9;"),
        ("src/storage/mod.rs", "pub mod data;"),
        (
            "src/storage/data.rs",
            "pub use crate::values::{LIVE, IDLE};",
        ),
        ("src/exported.rs", "pub use crate::values::LIVE as DECOY;"),
        ("src/reader.rs", reader),
    ]);
    find_unused_reexports(&AnalysisConfig::new(dir.path()))
        .unwrap()
        .unused
        .into_iter()
        .map(|item| item.symbol)
        .collect()
}

#[test]
fn accessing_a_reexported_module_marks_its_binding_and_only_the_selected_member() {
    for source in [
        "use crate::exported as public; pub fn read()->u8 {public::LIVE}",
        "use super::exported::LIVE; pub fn read()->u8 {LIVE}",
        "pub fn read()->u8 {crate::exported::LIVE}",
    ] {
        assert_eq!(unused_through_module(source), ["DECOY", "IDLE"], "{source}");
    }
    assert_eq!(
        unused_through_module("use crate::exported::*; pub fn read()->u8 {LIVE}"),
        ["DECOY"]
    );
}

#[test]
fn forwarding_a_member_does_not_make_a_dead_module_live() {
    assert_eq!(
        unused_through_module("pub use crate::exported::LIVE as Forward;"),
        ["DECOY", "exported", "Forward", "IDLE", "LIVE"]
    );
    assert_eq!(
        unused_through_module(
            "pub use crate::exported::LIVE as Forward; pub fn read()->u8 {Forward}"
        ),
        ["DECOY", "IDLE"]
    );
}

#[test]
fn a_workspace_import_uses_the_exported_module_instead_of_a_namesake_file() {
    let dir = project(&[
        (
            "library/Cargo.toml",
            "[package]\nname=\"tools\"\nversion=\"0.1.0\"",
        ),
        (
            "library/src/lib.rs",
            "pub mod storage; mod model; pub use storage::records as api;",
        ),
        ("library/src/storage.rs", "pub mod records;"),
        (
            "library/src/storage/records.rs",
            "pub use crate::model::{LIVE, IDLE};",
        ),
        (
            "library/src/model.rs",
            "pub const LIVE:u8=1; pub const IDLE:u8=2;",
        ),
        ("library/src/api.rs", "pub use crate::model::LIVE as DECOY;"),
        (
            "client/main.rs",
            "use tools::api as public; fn main(){let _ = public::LIVE;}",
        ),
    ]);
    let mut config = AnalysisConfig::new(dir.path());
    config.git.enabled = false;
    let unused: Vec<_> = find_unused_reexports(&config)
        .unwrap()
        .unused
        .into_iter()
        .map(|u| u.symbol)
        .collect();
    assert_eq!(unused, ["DECOY", "IDLE"]);
    let graph = analyze(&config).unwrap();
    let files = targets(&graph, "client/main.rs");
    assert!(!files.contains(&"library/src/api.rs"), "{files:?}");
    assert!(
        files.contains(&"library/src/storage/records.rs"),
        "{files:?}"
    );
}

#[test]
fn a_path_can_cross_several_exported_modules() {
    let dir = project(&[
        (
            "src/lib.rs",
            "pub mod root; pub mod inner; mod values; mod caller; pub use root::gateway as api;",
        ),
        ("src/root.rs", "pub mod gateway;"),
        (
            "src/root/gateway.rs",
            "pub use crate::inner::data as store;",
        ),
        ("src/root/gateway/store.rs", "pub const LIVE:u8=42;"),
        ("src/inner.rs", "pub mod data;"),
        ("src/inner/data.rs", "pub use crate::values::{LIVE, IDLE};"),
        ("src/values.rs", "pub const LIVE:u8=1; pub const IDLE:u8=2;"),
        (
            "src/caller.rs",
            "pub fn get()->u8 {crate::api::store::LIVE}",
        ),
    ]);
    let unused: Vec<_> = find_unused_reexports(&AnalysisConfig::new(dir.path()))
        .unwrap()
        .unused
        .into_iter()
        .map(|u| u.symbol)
        .collect();
    assert_eq!(unused, ["IDLE"]);
}

#[test]
fn children_can_use_private_module_aliases_without_exporting_them_to_other_crates() {
    let dir = project(&[
        (
            "library/Cargo.toml",
            "[package]\nname=\"tools\"\nversion=\"0.1.0\"",
        ),
        (
            "library/src/lib.rs",
            "pub mod storage; mod model; mod reader;
use storage::records as api;
pub(crate) use storage::records as internal;
fn local() { use storage::records as scoped; }",
        ),
        ("library/src/storage.rs", "pub mod records;"),
        (
            "library/src/storage/records.rs",
            "pub use crate::model::{LIVE, BLOCK, PRIVATE, HIDDEN};",
        ),
        (
            "library/src/model.rs",
            "pub const LIVE:u8=1;pub const BLOCK:u8=2;pub const PRIVATE:u8=3;pub const HIDDEN:u8=4;",
        ),
        (
            "library/src/reader.rs",
            "use crate::api as public; pub fn read()->u8 {public::LIVE}
use super::scoped::BLOCK;",
        ),
        (
            "client/main.rs",
            "use tools::api::PRIVATE; use tools::internal::HIDDEN;",
        ),
    ]);
    let unused: Vec<_> = find_unused_reexports(&AnalysisConfig::new(dir.path()))
        .unwrap()
        .unused
        .into_iter()
        .map(|u| u.symbol)
        .collect();
    assert_eq!(unused, ["internal", "BLOCK", "HIDDEN", "PRIVATE"]);
}

#[test]
fn a_file_alias_can_be_addressed_through_self_or_from_an_inline_child() {
    let dir = project(&[
        ("src/lib.rs", "pub mod storage; mod model; mod reader;"),
        (
            "src/reader.rs",
            "use crate::storage::records as api;
pub fn get()->u8 {self::api::A}
mod child {use super::api::B;}",
        ),
        ("src/storage.rs", "pub mod records;"),
        (
            "src/storage/records.rs",
            "pub use crate::model::{A, B, IDLE};",
        ),
        (
            "src/model.rs",
            "pub const A:u8=1;pub const B:u8=2;pub const IDLE:u8=3;",
        ),
    ]);
    let unused: Vec<_> = find_unused_reexports(&AnalysisConfig::new(dir.path()))
        .unwrap()
        .unused
        .into_iter()
        .map(|u| u.symbol)
        .collect();
    assert_eq!(unused, ["IDLE"]);
}

#[test]
fn sibling_modules_can_reach_members_of_restricted_reexports() {
    for visibility in ["pub(crate)", "pub(super)", "pub(in crate)"] {
        let facade = format!("{visibility} use crate::storage as api;");
        let dir = project(&[
            (
                "src/lib.rs",
                "mod model; mod storage; mod facade; mod reader;",
            ),
            ("src/facade.rs", &facade),
            ("src/storage.rs", "pub use crate::model::{LIVE, IDLE};"),
            ("src/model.rs", "pub const LIVE:u8=1; pub const IDLE:u8=2;"),
            (
                "src/reader.rs",
                "use crate::facade::api as data; pub fn read()->u8 {data::LIVE}",
            ),
        ]);
        let unused: Vec<_> = find_unused_reexports(&AnalysisConfig::new(dir.path()))
            .unwrap()
            .unused
            .into_iter()
            .map(|item| item.symbol)
            .collect();
        assert_eq!(unused, ["IDLE"], "{visibility}");
    }
}

#[test]
fn nested_files_use_the_binary_that_declares_them() {
    let source = "use crate::ROOT;\nuse super::super::ROOT as OUTER;";
    let root = project(&[
        (
            "Cargo.toml",
            "[package]\nname=\"owners\"\nversion=\"0.1.0\"",
        ),
        ("src/lib.rs", "pub const ROOT:u32 = 1;"),
        (
            "src/main.rs",
            "pub const ROOT:u32 = 2;mod group; fn main() {}",
        ),
        ("src/group.rs", "mod nested;"),
        ("src/group/nested.rs", source),
        (
            "tests/suite/main.rs",
            r#"pub const ROOT:u32 = 3; #[path="../outside/nested.rs"] mod group;"#,
        ),
        (
            "tests/outside/nested.rs",
            r#"#[path="storage/actual.rs"] mod other; mod standard;"#,
        ),
        ("tests/outside/storage/actual.rs", source),
        ("tests/outside/standard.rs", source),
        ("tests/flat.rs", "pub const ROOT:u32 = 4;mod support;"),
        (
            "tests/support/mod.rs",
            "use crate::ROOT;\nuse super::ROOT as OUTER;",
        ),
    ]);
    let mut config = AnalysisConfig::new(root.path());
    config.git.enabled = false;
    config.include_tests = true;
    let report = analyze(&config).unwrap();
    for (from, to) in [
        ("src/group/nested.rs", "src/main.rs"),
        ("tests/outside/storage/actual.rs", "tests/suite/main.rs"),
        ("tests/outside/standard.rs", "tests/suite/main.rs"),
        ("tests/support/mod.rs", "tests/flat.rs"),
    ] {
        assert_eq!(targets(&report, from), [to], "{from}");
        let edge = report
            .file_graph
            .edges
            .iter()
            .find(|e| e.from == from)
            .unwrap();
        assert_eq!(edge.lines, [1, 2], "{from}");
    }
    assert_eq!(report.unresolved_import_count, 0);
}

#[test]
fn a_binary_consumer_keeps_its_own_export_alive() {
    let root = project(&[
        (
            "Cargo.toml",
            "[package]\nname=\"owners\"\nversion=\"0.1.0\"\nedition=\"2024\"",
        ),
        ("src/lib.rs", "mod shared; pub use shared::VALUE;"),
        ("src/shared.rs", "pub const VALUE:u32 = 80;"),
        (
            "src/main.rs",
            "mod actual; pub use actual::VALUE; mod group; fn main() {}",
        ),
        ("src/actual.rs", "pub const VALUE:u32 = 42;"),
        ("src/group.rs", "mod reader;"),
        ("src/group/reader.rs", "use crate::VALUE;"),
    ]);
    let mut config = AnalysisConfig::new(root.path());
    config.git.enabled = false;
    let report = analyze(&config).unwrap();
    assert_eq!(targets(&report, "src/group/reader.rs"), ["src/actual.rs"]);
    let exports = find_unused_reexports(&config).unwrap();
    assert_eq!(exports.reexports_checked, 2);
    assert_eq!(exports.unused.len(), 1);
    assert_eq!(exports.unused[0].file, "src/lib.rs");
}

#[test]
fn shared_test_helpers_cannot_borrow_the_library_root() {
    let root = project(&[
        (
            "Cargo.toml",
            "[package]\nname=\"owners\"\nversion=\"0.1.0\"",
        ),
        ("src/lib.rs", "pub const ROOT:u32 = 0; pub mod model;"),
        ("src/model.rs", "pub const VALUE:u32 = 0;"),
        (
            "tests/left.rs",
            r#"pub const ROOT:u32=1; mod support; #[path="a/data.rs"] mod model;"#,
        ),
        (
            "tests/right.rs",
            r#"pub const ROOT:u32=2; mod support; #[path="b/data.rs"] mod model;"#,
        ),
        ("tests/a/data.rs", "pub const VALUE:u32 = 1;"),
        ("tests/b/data.rs", "pub const VALUE:u32 = 2;"),
        (
            "tests/support/mod.rs",
            "use crate::ROOT;\nuse super::ROOT as OTHER;\nmod deeper;",
        ),
        ("tests/support/deeper.rs", "use crate::model::VALUE;"),
    ]);
    let mut config = AnalysisConfig::new(root.path());
    config.include_tests = true;
    config.git.enabled = false;
    let report = analyze(&config).unwrap();
    assert_eq!(report.total_internal_edges, 0);
    assert_eq!(report.unresolved_import_count, 3);
}

#[test]
fn shared_sources_in_one_crate_retain_their_common_root() {
    let root = project(&[
        (
            "Cargo.toml",
            "[package]\nname=\"owners\"\nversion=\"0.1.0\"",
        ),
        ("src/lib.rs", "pub const ROOT:u32=0;"),
        (
            "src/main.rs",
            "pub const ROOT:u32=1; mod a; mod b; fn main() {}",
        ),
        ("src/a.rs", r#"#[path="nested/shared.rs"] mod helper;"#),
        ("src/b.rs", r#"#[path="nested/shared.rs"] mod helper;"#),
        ("src/nested/shared.rs", "use crate::ROOT;"),
    ]);
    let mut config = AnalysisConfig::new(root.path());
    config.git.enabled = false;
    let report = analyze(&config).unwrap();
    assert_eq!(targets(&report, "src/nested/shared.rs"), ["src/main.rs"]);
    assert_eq!(report.unresolved_import_count, 0);
}

#[test]
fn super_counts_inline_parents_for_both_conventional_and_redirected_files() {
    let source = "use super::model::ID;
use super::super::model::ID as MID;
use super::super::super::model::ID as ROOT;";
    let root = project(&[
        (
            "src/lib.rs",
            r#"pub mod model;
pub mod api {
    pub mod model;
    pub mod layer {
        #[path="storage/actual.rs"] pub mod model;
        pub mod reader;
        #[path="storage/other.rs"] pub mod shifted;
    }
}"#,
        ),
        ("src/model.rs", "pub const ID:u8 = 0;"),
        ("src/api/model.rs", "pub const ID:u8 = 1;"),
        ("src/api/layer/storage/actual.rs", "pub const ID:u8 = 2;"),
        ("src/api/layer/reader.rs", source),
        ("src/api/layer/storage/other.rs", source),
    ]);
    let mut config = AnalysisConfig::new(root.path());
    config.git.enabled = false;
    let report = analyze(&config).unwrap();
    for caller in ["src/api/layer/reader.rs", "src/api/layer/storage/other.rs"] {
        let mut edges: Vec<_> = report
            .file_graph
            .edges
            .iter()
            .filter(|edge| edge.from == caller)
            .map(|edge| (edge.to.as_str(), edge.lines.as_slice()))
            .collect();
        edges.sort_unstable();
        assert_eq!(
            edges,
            [
                ("src/api/layer/storage/actual.rs", &[1][..]),
                ("src/api/model.rs", &[2][..]),
                ("src/model.rs", &[3][..]),
            ],
            "{caller}"
        );
    }
    assert_eq!(report.unresolved_import_count, 0);
}

#[test]
fn super_in_an_inline_parent_keeps_only_the_selected_export_alive() {
    let root = project(&[
        (
            "src/lib.rs",
            "pub mod model; pub mod data; pub mod api { pub mod model; mod reader; }",
        ),
        ("src/data.rs", "pub const LIVE:u8=1;pub const OTHER:u8=2;"),
        ("src/model.rs", "pub use crate::data::OTHER as VALUE;"),
        ("src/api/model.rs", "pub use crate::data::LIVE as VALUE;"),
        (
            "src/api/reader.rs",
            "use super::model as selected;\npub fn read()->u8 {selected::VALUE}",
        ),
    ]);
    let mut config = AnalysisConfig::new(root.path());
    config.git.enabled = false;
    let unused = find_unused_reexports(&config).unwrap();
    assert_eq!(unused.unused.len(), 1);
    assert_eq!(unused.unused[0].file, "src/model.rs");
    let report = analyze(&config).unwrap();
    assert_eq!(
        targets(&report, "src/api/reader.rs"),
        ["src/api/model.rs", "src/data.rs"]
    );
}

#[test]
fn distinct_inline_parents_in_the_same_file_are_ambiguous() {
    let root = project(&[
        (
            "src/lib.rs",
            r#"pub const ROOT:u8=1;
mod a { pub const ID:u8=2; #[path="../shared.rs"] mod reader; }
mod b { pub const ID:u8=3; #[path="../shared.rs"] mod reader; }"#,
        ),
        ("src/shared.rs", "use crate::ROOT;\nuse super::ID;"),
    ]);
    let mut config = AnalysisConfig::new(root.path());
    config.git.enabled = false;
    let report = analyze(&config).unwrap();
    assert_eq!(targets(&report, "src/shared.rs"), ["src/lib.rs"]);
    assert_eq!(report.unresolved_import_count, 1);
}

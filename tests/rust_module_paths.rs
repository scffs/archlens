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

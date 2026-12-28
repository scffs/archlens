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

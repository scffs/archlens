use std::fs;
use std::path::Path;
use std::process::Command;

use archlens::{
    AnalysisConfig, UnusedReexportsConfig, find_unused_reexports, render_unused_reexports_terminal,
};

fn write(root: &Path, rel: &str, content: &str) {
    let full = root.join(rel);
    if let Some(parent) = full.parent() {
        fs::create_dir_all(parent).expect("create parent dirs");
    }
    fs::write(full, content).expect("write fixture file");
}

#[test]
fn detects_unused_rust_reexport_in_inline_test_support_module() {
    let dir = tempfile::tempdir().expect("tempdir");
    write(
        dir.path(),
        "Cargo.toml",
        r#"[package]
name = "demo-app"
version = "0.1.0"
edition = "2024"
"#,
    );
    write(
        dir.path(),
        "src/lib.rs",
        "pub mod friends;\npub mod test_support;\n",
    );
    write(dir.path(), "src/friends/mod.rs", "pub mod db;\n");
    write(
        dir.path(),
        "src/friends/db.rs",
        "pub struct PgFriendsRepository;\npub fn accept_invitation() {}\npub fn list_friends() {}\n",
    );
    write(
        dir.path(),
        "src/test_support.rs",
        r"pub mod friends {
    pub use crate::friends::db::{
        PgFriendsRepository, accept_invitation, list_friends,
    };
}
",
    );
    write(
        dir.path(),
        "tests/integration/friends.rs",
        r"use demo_app::test_support::friends::{accept_invitation, list_friends};

#[test]
fn works() {
    accept_invitation();
    list_friends();
}
",
    );

    let cfg = AnalysisConfig {
        root: dir.path().to_path_buf(),
        ..Default::default()
    };

    let report = find_unused_reexports(&cfg).expect("scan succeeds");
    assert_eq!(report.reexports_checked, 3);
    assert_eq!(report.unused.len(), 1);
    assert_eq!(report.unused[0].file, "src/test_support.rs");
    assert_eq!(report.unused[0].line, 3);
    assert_eq!(report.unused[0].symbol, "PgFriendsRepository");
    assert_eq!(report.unused[0].module_path, vec!["friends".to_string()]);
}

#[test]
fn rust_handles_aliases_qualified_paths_module_bindings_local_use_and_same_file_tests() {
    let dir = tempfile::tempdir().expect("tempdir");
    write(
        dir.path(),
        "Cargo.toml",
        r#"[package]
name = "demo-app"
version = "0.1.0"
edition = "2024"
"#,
    );
    write(
        dir.path(),
        "src/lib.rs",
        "pub mod facade;\nmod inner;\nmod consumer;\n",
    );
    write(
        dir.path(),
        "src/inner.rs",
        r"pub enum MyError { NotFound }
pub struct Aliased;
pub struct LocalOnly;
pub struct ModuleBound;
pub struct DeadOne;
pub trait Marker {}
",
    );
    write(
        dir.path(),
        "src/facade.rs",
        r"pub use crate::inner::MyError;
pub use crate::inner::Aliased as Renamed;
pub use crate::inner::LocalOnly;
pub use crate::inner::ModuleBound;
pub use crate::inner::DeadOne;
pub use crate::inner::Marker as _;

pub fn uses_local() -> LocalOnly {
    LocalOnly
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dummy() {
        let _ = uses_local();
    }
}
",
    );
    write(
        dir.path(),
        "src/consumer.rs",
        r"use crate::facade;
use crate::facade::Renamed;

pub fn run() {
    let _ = crate::facade::MyError::NotFound;
    let _ = Renamed;
    let _ = facade::ModuleBound;
}
",
    );

    let cfg = AnalysisConfig {
        root: dir.path().to_path_buf(),
        ..Default::default()
    };

    let report = find_unused_reexports(&cfg).expect("scan succeeds");
    let unused_names: Vec<&str> = report.unused.iter().map(|u| u.symbol.as_str()).collect();
    assert_eq!(unused_names, vec!["DeadOne"]);
}

#[test]
fn rust_tracks_paths_inside_macros_and_multifile_integration_test_roots() {
    let dir = tempfile::tempdir().expect("tempdir");
    write(
        dir.path(),
        "Cargo.toml",
        r#"[package]
name = "demo-app"
version = "0.1.0"
edition = "2024"
"#,
    );
    write(dir.path(), "src/lib.rs", "pub mod test_support;\nmod db;\n");
    write(
        dir.path(),
        "src/db.rs",
        "pub fn check_valid() -> bool { true }\npub fn check_revoked() -> bool { false }\npub fn dead_helper() {}\n",
    );
    write(
        dir.path(),
        "src/test_support.rs",
        r"pub mod auth {
    pub mod recovery {
        pub use crate::db::{check_valid, check_revoked, dead_helper};
    }
}
",
    );
    write(dir.path(), "tests/support/mod.rs", "pub struct TestDb;\n");
    write(
        dir.path(),
        "tests/integration/main.rs",
        r"#[path = '../support/mod.rs']
mod support;
pub use support::TestDb;
mod suite;
",
    );
    write(
        dir.path(),
        "tests/integration/suite.rs",
        r"use demo_app::test_support::auth::recovery;
use crate::TestDb;

#[test]
fn checks() {
    let _ = TestDb;
    assert!(recovery::check_valid());
    assert!(!demo_app::test_support::auth::recovery::check_revoked());
}
",
    );

    let cfg = AnalysisConfig {
        root: dir.path().to_path_buf(),
        ..Default::default()
    };

    let report = find_unused_reexports(&cfg).expect("scan succeeds");
    let unused_names: Vec<&str> = report.unused.iter().map(|u| u.symbol.as_str()).collect();
    assert_eq!(unused_names, vec!["dead_helper"]);
}

#[test]
fn rust_external_wildcard_import_marks_reexports_used() {
    let dir = tempfile::tempdir().expect("tempdir");
    write(
        dir.path(),
        "Cargo.toml",
        r#"[package]
name = "demo-app"
version = "0.1.0"
edition = "2024"
"#,
    );
    write(dir.path(), "src/lib.rs", "pub mod api;\nmod inner;\n");
    write(
        dir.path(),
        "src/inner.rs",
        "pub struct Alpha;\npub struct Beta;\n",
    );
    write(
        dir.path(),
        "src/api.rs",
        "pub use crate::inner::{Alpha, Beta};\n",
    );
    write(dir.path(), "tests/smoke.rs", "use demo_app::api::*;\n");

    let cfg = AnalysisConfig {
        root: dir.path().to_path_buf(),
        ..Default::default()
    };

    let report = find_unused_reexports(&cfg).expect("scan succeeds");
    assert!(
        report.unused.is_empty(),
        "expected no unused re-exports: {:?}",
        report.unused
    );
}

#[test]
fn detects_unused_ts_reexports_including_aliases_and_namespaces() {
    let dir = tempfile::tempdir().expect("tempdir");
    write(
        dir.path(),
        "src/impl.ts",
        "export const used = 1;\nexport const unused = 2;\nexport const orig = 3;\nexport const nsItem = 4;\n",
    );
    write(
        dir.path(),
        "src/barrel.ts",
        r"export { used, unused, orig as aliased } from './impl';
export * as ns from './impl';
",
    );
    write(
        dir.path(),
        "src/app.ts",
        r"import { used, aliased as localAlias } from './barrel';
import * as b from './barrel';

console.log(used, localAlias, b.ns);
",
    );

    let cfg = AnalysisConfig {
        root: dir.path().to_path_buf(),
        ..Default::default()
    };

    let report = find_unused_reexports(&cfg).expect("scan succeeds");
    assert_eq!(report.reexports_checked, 4);
    assert_eq!(report.unused.len(), 1);
    assert_eq!(report.unused[0].file, "src/barrel.ts");
    assert_eq!(report.unused[0].symbol, "unused");
}

#[test]
fn respects_entry_points_and_cli_fail_on_unused_and_json() {
    let dir = tempfile::tempdir().expect("tempdir");
    write(
        dir.path(),
        "Cargo.toml",
        r#"[package]
name = "demo-lib"
version = "0.1.0"
edition = "2024"
"#,
    );
    write(
        dir.path(),
        "src/lib.rs",
        "mod inner;\npub use crate::inner::PublicApi;\n",
    );
    write(
        dir.path(),
        "src/inner.rs",
        "pub struct PublicApi;\npub struct DeadInternal;\n",
    );
    write(
        dir.path(),
        "src/facade.rs",
        "pub use crate::inner::DeadInternal;\n",
    );

    let cfg = AnalysisConfig {
        root: dir.path().to_path_buf(),
        unused_reexports: UnusedReexportsConfig {
            entry_points: vec!["src/lib.rs".to_string()],
            ..Default::default()
        },
        ..Default::default()
    };

    let report = find_unused_reexports(&cfg).expect("scan succeeds");
    assert_eq!(report.unused.len(), 1);
    assert_eq!(report.unused[0].symbol, "DeadInternal");
    let rendered = render_unused_reexports_terminal(&report);
    assert!(rendered.contains("DeadInternal"));

    let bin = env!("CARGO_BIN_EXE_archlens");
    let output = Command::new(bin)
        .args([
            "unused-reexports",
            dir.path().to_str().expect("utf8 path"),
            "--entry-point",
            "src/lib.rs",
            "--json",
            "--fail-on-unused",
        ])
        .output()
        .expect("run archlens binary");
    assert_eq!(output.status.code(), Some(1));
    let parsed: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("valid json output");
    assert_eq!(parsed["unused"][0]["symbol"], "DeadInternal");
}

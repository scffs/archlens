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
        r"pub use crate::inner::Alpha;
pub mod first {
    pub use crate::inner::Alpha;
}
pub mod second {
    pub use crate::inner::Beta;
}
",
    );
    write(
        dir.path(),
        "tests/smoke.rs",
        "use demo_app::api::*;\nuse demo_app::api::first::*;\nuse demo_app::api::second::*;\n",
    );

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

#[test]
fn rust_same_file_cross_inline_module_usage_and_reexport_isolation() {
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
    write(dir.path(), "src/lib.rs", "pub mod inner;\npub mod mods;\n");
    write(
        dir.path(),
        "src/inner.rs",
        "pub struct UsedBySibling;\npub struct DeadInA;\npub struct ReexportedOnly;\n",
    );
    write(
        dir.path(),
        "src/mods.rs",
        r"pub mod a {
    pub use crate::inner::UsedBySibling;
    pub use crate::inner::DeadInA;
}

pub mod b {
    use crate::mods::a::UsedBySibling;

    pub fn call() -> UsedBySibling {
        UsedBySibling
    }
}

pub mod c {
    pub use crate::inner::ReexportedOnly;
}

pub mod d {
    pub use crate::mods::c::ReexportedOnly;
}
",
    );

    let cfg = AnalysisConfig {
        root: dir.path().to_path_buf(),
        ..Default::default()
    };

    let report = find_unused_reexports(&cfg).expect("scan succeeds");
    let unused: Vec<(&[String], &str)> = report
        .unused
        .iter()
        .map(|u| (u.module_path.as_slice(), u.symbol.as_str()))
        .collect();
    assert_eq!(
        unused,
        vec![
            (&["a".to_string()][..], "DeadInA"),
            (&["c".to_string()][..], "ReexportedOnly"),
            (&["d".to_string()][..], "ReexportedOnly"),
        ]
    );
}

#[test]
fn rust_cfg_test_reexports_use_self_and_function_body_use() {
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
        "pub mod inner;\npub mod facade;\nmod consumer;\n",
    );
    write(
        dir.path(),
        "src/inner.rs",
        "pub struct Bar;\npub struct FnBodyUsed;\npub struct TestOnlyReexport;\n",
    );
    write(
        dir.path(),
        "src/facade.rs",
        r"pub use crate::inner::{self, Bar};
pub use crate::inner::FnBodyUsed;

#[cfg(test)]
mod tests {
    pub use crate::inner::TestOnlyReexport;
}
",
    );
    write(
        dir.path(),
        "src/consumer.rs",
        r"use crate::facade::inner;

pub fn run() {
    use crate::facade::FnBodyUsed;
    let _ = FnBodyUsed;
    let _ = inner::Bar;
}
",
    );

    let cfg = AnalysisConfig {
        root: dir.path().to_path_buf(),
        ..Default::default()
    };

    let report = find_unused_reexports(&cfg).expect("scan succeeds");
    let unused_names: Vec<&str> = report.unused.iter().map(|u| u.symbol.as_str()).collect();
    assert_eq!(unused_names, vec!["Bar"]);
}

#[test]
fn ignore_globs_deterministic_sorting_and_terminal_rendering() {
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
        "mod inner;\npub mod a_mod;\npub mod b_mod;\npub mod ignored_mod;\n",
    );
    write(
        dir.path(),
        "src/inner.rs",
        "pub struct Zeta;\npub struct Alpha;\npub struct Beta;\npub struct Ignored;\n",
    );
    write(dir.path(), "src/b_mod.rs", "pub use crate::inner::Beta;\n");
    write(
        dir.path(),
        "src/a_mod.rs",
        r"pub mod nested {
    pub use crate::inner::{Zeta, Alpha};
}
",
    );
    write(
        dir.path(),
        "src/ignored_mod.rs",
        "pub use crate::inner::Ignored;\n",
    );

    let cfg = AnalysisConfig {
        root: dir.path().to_path_buf(),
        unused_reexports: UnusedReexportsConfig {
            ignore: vec!["src/ignored_mod.rs".to_string()],
            ..Default::default()
        },
        ..Default::default()
    };

    let report = find_unused_reexports(&cfg).expect("scan succeeds");
    let ordered: Vec<(&str, usize, &str)> = report
        .unused
        .iter()
        .map(|u| (u.file.as_str(), u.line, u.symbol.as_str()))
        .collect();
    assert_eq!(
        ordered,
        vec![
            ("src/a_mod.rs", 2, "Alpha"),
            ("src/a_mod.rs", 2, "Zeta"),
            ("src/b_mod.rs", 1, "Beta"),
        ]
    );

    let rendered = render_unused_reexports_terminal(&report);
    assert!(
        rendered.contains("src/a_mod.rs:2  nested::Alpha"),
        "expected inline module path in terminal output:\n{rendered}"
    );
    assert!(rendered.contains("Found 3 unused re-export(s)."));

    let clean_cfg = AnalysisConfig {
        root: dir.path().to_path_buf(),
        unused_reexports: UnusedReexportsConfig {
            ignore: vec![
                "src/a_mod.rs".to_string(),
                "src/b_mod.rs".to_string(),
                "src/ignored_mod.rs".to_string(),
            ],
            ..Default::default()
        },
        ..Default::default()
    };
    let clean_report = find_unused_reexports(&clean_cfg).expect("clean scan");
    assert_eq!(clean_report.unused, []);
    let clean_rendered = render_unused_reexports_terminal(&clean_report);
    assert!(
        clean_rendered.contains("PASS: no unused re-exports found."),
        "expected PASS line:\n{clean_rendered}"
    );

    let bin = env!("CARGO_BIN_EXE_archlens");
    let output = Command::new(bin)
        .args([
            "unused-reexports",
            dir.path().to_str().expect("utf8 path"),
            "--ignore",
            "src/a_mod.rs",
            "--ignore",
            "src/b_mod.rs",
            "--ignore",
            "src/ignored_mod.rs",
            "--fail-on-unused",
        ])
        .output()
        .expect("run archlens binary");
    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("PASS: no unused re-exports found."),
        "{stdout}"
    );
}

#[test]
fn js_ts_exported_bodies_namespace_types_wildcards_default_tsx_mts_and_vue() {
    let dir = tempfile::tempdir().expect("tempdir");
    write(
        dir.path(),
        "src/impl.ts",
        r"export const fnUsed = 1;
export const deadExport = 2;
export type MyType = { id: number };
export const wildA = 3;
export const wildB = 4;
export const reexpStar = 5;
export const defOrig = 6;
export const mtsVal = 7;
export const tsxVal = 8;
export const vueTsVal = 9;
export const vueJsVal = 10;
export const vueDead = 11;
",
    );
    write(
        dir.path(),
        "src/ns_barrel.ts",
        "export { fnUsed, deadExport, MyType } from './impl';\n",
    );
    write(
        dir.path(),
        "src/wild_barrel.ts",
        "export { wildA, wildB } from './impl';\n",
    );
    write(
        dir.path(),
        "src/star_source.ts",
        "export { reexpStar } from './impl';\n",
    );
    write(
        dir.path(),
        "src/star_barrel.ts",
        "export * from './star_source';\n",
    );
    write(
        dir.path(),
        "src/default_barrel.ts",
        "export { defOrig as default } from './impl';\n",
    );
    write(
        dir.path(),
        "src/mod_barrel.mts",
        "export { mtsVal } from './impl';\n",
    );
    write(
        dir.path(),
        "src/ui_barrel.tsx",
        "export { tsxVal } from './impl';\n",
    );
    write(
        dir.path(),
        "src/consumer.ts",
        r"import * as ns from './ns_barrel';
import * as allWild from './wild_barrel';
import defItem from './default_barrel';
import { reexpStar } from './star_barrel';

export type ExportedAlias = ns.MyType;
export function exportedReader() {
    return [ns.fnUsed, allWild, defItem, reexpStar];
}
",
    );
    write(
        dir.path(),
        "src/use_mts.mts",
        r"import * as m from './mod_barrel.mts';
export const castVal = <number>m.mtsVal;
",
    );
    write(
        dir.path(),
        "src/use_tsx.tsx",
        r"import { tsxVal } from './ui_barrel';
export function View() {
    return <span>{tsxVal}</span>;
}
",
    );
    write(
        dir.path(),
        "src/Comp.vue",
        r#"<template><div /></template>
<script lang="ts">
export { vueTsVal, vueDead } from './impl';
</script>
<script>
export { vueJsVal } from './impl';
</script>
"#,
    );
    write(
        dir.path(),
        "src/vue_consumer.ts",
        "import { vueTsVal, vueJsVal } from './Comp.vue';\nexport const v = [vueTsVal, vueJsVal];\n",
    );

    let cfg = AnalysisConfig {
        root: dir.path().to_path_buf(),
        ..Default::default()
    };

    let report = find_unused_reexports(&cfg).expect("scan succeeds");
    let unused: Vec<(&str, usize, &str)> = report
        .unused
        .iter()
        .map(|u| (u.file.as_str(), u.line, u.symbol.as_str()))
        .collect();
    assert_eq!(
        unused,
        vec![
            ("src/Comp.vue", 3, "vueDead"),
            ("src/ns_barrel.ts", 1, "deadExport"),
        ]
    );
}

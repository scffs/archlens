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
fn rust_uses_through_public_module_aliases_follow_only_live_exports() {
    let dir = tempfile::tempdir().expect("tempdir");
    write(
        dir.path(),
        "src/lib.rs",
        r"
        pub mod source { pub use std::io::{Error, ErrorKind}; }
        pub mod live {
            pub use short::Error;
            pub use crate::source as short;
        }
        pub mod dead {
            pub use short::ErrorKind;
            pub use crate::source as short;
        }
        pub fn consume(_: live::Error) {}
        ",
    );

    let report = find_unused_reexports(&AnalysisConfig::new(dir.path())).expect("scan succeeds");
    let unused: Vec<_> = report
        .unused
        .iter()
        .map(|item| {
            (
                item.module_path[0].as_str(),
                item.symbol.as_str(),
                item.specifier.as_str(),
            )
        })
        .collect();
    assert_eq!(
        unused,
        [
            ("source", "ErrorKind", "std::io::ErrorKind"),
            ("dead", "ErrorKind", "short::ErrorKind"),
            ("dead", "short", "crate::source"),
        ]
    );
}

#[test]
fn rust_module_aliases_resolve_chained_and_wildcard_imports_in_their_own_scope() {
    let dir = tempfile::tempdir().expect("tempdir");
    write(
        dir.path(),
        "src/lib.rs",
        r"
        pub mod source {
            pub mod first { pub use std::io::{Error, ErrorKind}; }
            pub mod second { pub use std::fmt::{Error, Write}; }
        }
        mod one {
            use short::Error;
            use outer::first as short;
            use crate::source as outer;
            pub fn read(_: Error) {}
        }
        pub mod two {
            pub use short::*;
            use crate::source::second as short;
        }
        ",
    );

    let report = find_unused_reexports(&AnalysisConfig::new(dir.path())).expect("scan succeeds");
    let unused: Vec<_> = report
        .unused
        .iter()
        .map(|item| item.symbol.as_str())
        .collect();
    assert_eq!(unused, ["ErrorKind"]);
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
        "pub struct UsedBySibling;\npub struct UsedBySiblingScoped;\npub struct DeadInA;\npub struct ReexportedOnly;\n",
    );
    write(
        dir.path(),
        "src/mods.rs",
        r"pub mod a {
    pub use crate::inner::UsedBySibling;
    pub use crate::inner::UsedBySiblingScoped;
    pub use crate::inner::DeadInA;
}

pub mod b {
    use crate::mods::a;
    use crate::mods::a::UsedBySibling;

    pub fn call() -> (UsedBySibling, a::UsedBySiblingScoped) {
        (UsedBySibling, a::UsedBySiblingScoped)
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

#[test]
fn rust_same_file_inline_reexport_chains_wildcards_and_super_resolution() {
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
        "pub mod inner;\npub mod other;\npub mod mods;\nmod consumer;\n",
    );
    write(
        dir.path(),
        "src/inner.rs",
        r"pub struct UsedChain;
pub struct WildTarget;
pub struct SuperTarget;
pub struct SuperWild;
pub struct SelfTarget;
pub struct EscapedSuper;
pub struct DeadItem;
",
    );
    write(
        dir.path(),
        "src/other.rs",
        "pub use crate::inner::EscapedSuper;\n",
    );
    write(
        dir.path(),
        "src/mods.rs",
        r"pub mod c {
    pub use crate::inner::UsedChain;
    pub use crate::inner::DeadItem;
}

pub mod d {
    pub use crate::mods::c::UsedChain;
}

pub mod a {
    pub use crate::inner::WildTarget;
}

pub mod b {
    use crate::mods::a::*;

    pub fn f() -> WildTarget {
        WildTarget
    }
}

pub mod e {
    pub use crate::inner::SuperTarget;
}

pub mod f {
    use super::e::SuperTarget;

    pub fn g() -> SuperTarget {
        SuperTarget
    }
}

pub mod g {
    pub use crate::inner::SuperWild;
}

pub mod h {
    use super::g::*;

    pub fn k() -> SuperWild {
        SuperWild
    }
}

pub mod outer {
    pub mod inner_m {
        pub use crate::inner::SelfTarget;
    }

    pub fn use_self() -> self::inner_m::SelfTarget {
        self::inner_m::SelfTarget
    }

    pub fn use_escaped() {
        use super::super::other::EscapedSuper;
        let _ = EscapedSuper;
    }
}
",
    );
    write(
        dir.path(),
        "src/consumer.rs",
        r"use crate::mods::d::UsedChain;

pub fn run() -> UsedChain {
    UsedChain
}
",
    );

    let cfg = AnalysisConfig {
        root: dir.path().to_path_buf(),
        ..Default::default()
    };

    let report = find_unused_reexports(&cfg).expect("scan succeeds");
    let unused_names: Vec<&str> = report.unused.iter().map(|u| u.symbol.as_str()).collect();
    assert_eq!(unused_names, vec!["DeadItem"]);
}

#[test]
fn rust_ufcs_and_turbofish_scoped_paths() {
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
        "mod inner;\npub mod facade;\npub mod other;\nmod consumer;\n",
    );
    write(
        dir.path(),
        "src/inner.rs",
        r"pub struct Wrapper<T>(pub T);
impl<T> Wrapper<T> {
    pub fn new() -> Self { todo!() }
}
pub struct Arg;
pub trait MyTrait {
    type Assoc;
}
pub struct DeadItem;
",
    );
    write(
        dir.path(),
        "src/facade.rs",
        r"pub use crate::inner::Wrapper;
pub use crate::inner::MyTrait;
pub use crate::inner::DeadItem;
",
    );
    write(dir.path(), "src/other.rs", "pub use crate::inner::Arg;\n");
    write(
        dir.path(),
        "src/consumer.rs",
        r"pub struct Local;
impl crate::facade::MyTrait for Local {
    type Assoc = ();
}

pub fn call_turbofish() {
    let _ = crate::facade::Wrapper::<crate::other::Arg>::new();
}

pub fn use_ufcs(_: <Local as crate::facade::MyTrait>::Assoc) {}
",
    );

    let cfg = AnalysisConfig {
        root: dir.path().to_path_buf(),
        ..Default::default()
    };

    let report = find_unused_reexports(&cfg).expect("scan succeeds");
    let unused_names: Vec<&str> = report.unused.iter().map(|u| u.symbol.as_str()).collect();
    assert_eq!(unused_names, vec!["DeadItem"]);
}

#[test]
fn js_ts_vue_mixed_namespace_usage() {
    let dir = tempfile::tempdir().expect("tempdir");
    write(
        dir.path(),
        "src/impl.ts",
        r"export const foo = 1;
export const bar = 2;
export const extra = 3;
export const dead = 4;
export namespace Sub {
    export type Item = string;
}
",
    );
    write(
        dir.path(),
        "src/barrel_destruct.ts",
        "export { foo, bar, extra } from './impl';\n",
    );
    write(
        dir.path(),
        "src/barrel_index.ts",
        "export { foo, bar } from './impl';\n",
    );
    write(
        dir.path(),
        "src/barrel_value.ts",
        "export { foo, bar } from './impl';\n",
    );
    write(
        dir.path(),
        "src/barrel_vue.ts",
        "export { foo, bar } from './impl';\n",
    );
    write(
        dir.path(),
        "src/barrel_vue_script_only.ts",
        "export { foo, dead } from './impl';\n",
    );
    write(
        dir.path(),
        "src/barrel_pure.ts",
        "export { foo, dead } from './impl';\n",
    );
    write(
        dir.path(),
        "src/barrel_nested_type.ts",
        "export { Sub, dead } from './impl';\n",
    );
    write(
        dir.path(),
        "src/consumer.ts",
        r"import * as destructured from './barrel_destruct';
import * as indexed from './barrel_index';
import * as passed from './barrel_value';
import * as pure from './barrel_pure';
import * as deepNs from './barrel_nested_type';

export type DeepItem = deepNs.Sub.Item;

const key = 'bar';
export function run() {
    destructured.foo;
    const { bar } = destructured;
    indexed.foo;
    const v = indexed[key];
    passed.foo;
    console.log(bar, v, passed, pure.foo);
}
",
    );
    write(
        dir.path(),
        "src/App.vue",
        r#"<script setup lang="ts">
import * as $api_1 from './barrel_vue';
import * as scriptOnly from './barrel_vue_script_only';
console.log($api_1.foo, scriptOnly.foo);
</script>
<template lang="html" data-view="main">
  <div class="box" :title="$api_1.bar">{{ $api_1.bar }}</div>
</template>
<style scoped>
/* scriptOnly mentioned outside template must not mark barrel_vue_script_only wildcard-used */
.scriptOnly { color: red; }
</style>
"#,
    );

    let cfg = AnalysisConfig {
        root: dir.path().to_path_buf(),
        ..Default::default()
    };

    let report = find_unused_reexports(&cfg).expect("scan succeeds");
    let unused: Vec<(&str, &str)> = report
        .unused
        .iter()
        .map(|u| (u.file.as_str(), u.symbol.as_str()))
        .collect();
    assert_eq!(
        unused,
        vec![
            ("src/barrel_nested_type.ts", "dead"),
            ("src/barrel_pure.ts", "dead"),
            ("src/barrel_vue_script_only.ts", "dead"),
        ]
    );
}

#[test]
fn dead_barrel_chains_and_mutual_reexport_cycles_rust_and_ts() {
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
        r"mod inner;
pub mod a;
pub mod b;
pub mod cyc_a;
pub mod cyc_b;
mod consumer;
pub use crate::a::EntryChain;
",
    );
    write(
        dir.path(),
        "src/inner.rs",
        "pub struct DeadChain;\npub struct LiveChain;\npub struct EntryChain;\n",
    );
    write(
        dir.path(),
        "src/a.rs",
        r"pub use crate::inner::DeadChain;
pub use crate::inner::LiveChain;
pub use crate::inner::EntryChain;
",
    );
    write(
        dir.path(),
        "src/b.rs",
        r"pub use crate::a::DeadChain;
pub use crate::a::LiveChain;
",
    );
    write(dir.path(), "src/cyc_a.rs", "pub use crate::cyc_b::Cyc;\n");
    write(dir.path(), "src/cyc_b.rs", "pub use crate::cyc_a::Cyc;\n");
    write(
        dir.path(),
        "src/consumer.rs",
        "use crate::b::LiveChain;\npub fn run() -> LiveChain { LiveChain }\n",
    );

    // TypeScript dead chain, live chain, mutual cycle, and dead `export * as ns`.
    write(
        dir.path(),
        "web/impl.ts",
        "export const deadChain = 1;\nexport const liveChain = 2;\nexport const viaDeadNs = 3;\n",
    );
    write(
        dir.path(),
        "web/a.ts",
        "export { deadChain, liveChain, viaDeadNs } from './impl';\n",
    );
    write(
        dir.path(),
        "web/b.ts",
        "export { deadChain, liveChain } from './a';\nexport * as deadNs from './a';\n",
    );
    write(dir.path(), "web/ca.ts", "export { cyc } from './cb';\n");
    write(dir.path(), "web/cb.ts", "export { cyc } from './ca';\n");
    write(
        dir.path(),
        "web/consumer.ts",
        "import { liveChain } from './b';\nconsole.log(liveChain);\n",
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
    let unused: Vec<(&str, &str)> = report
        .unused
        .iter()
        .map(|u| (u.file.as_str(), u.symbol.as_str()))
        .collect();
    assert_eq!(
        unused,
        vec![
            ("src/a.rs", "DeadChain"),
            ("src/b.rs", "DeadChain"),
            ("src/cyc_a.rs", "Cyc"),
            ("src/cyc_b.rs", "Cyc"),
            ("web/a.ts", "deadChain"),
            ("web/a.ts", "viaDeadNs"),
            ("web/b.ts", "deadChain"),
            ("web/b.ts", "deadNs"),
            ("web/ca.ts", "cyc"),
            ("web/cb.ts", "cyc"),
        ]
    );
}

#[test]
fn rust_scoped_local_module_bindings_do_not_overwrite_across_modules() {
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
        "mod inner;\npub mod a;\npub mod b;\nmod consumer;\n",
    );
    write(
        dir.path(),
        "src/inner.rs",
        "pub struct Alpha;\npub struct Beta;\npub struct DeadA;\npub struct DeadB;\n",
    );
    write(
        dir.path(),
        "src/a.rs",
        r"pub mod sub {
    pub use crate::inner::Alpha;
    pub use crate::inner::DeadA;
}
",
    );
    write(
        dir.path(),
        "src/b.rs",
        r"pub mod sub {
    pub use crate::inner::Beta;
    pub use crate::inner::DeadB;
}
",
    );
    write(
        dir.path(),
        "src/consumer.rs",
        r"mod m1 {
    use crate::a::sub;

    pub fn f() -> sub::Alpha {
        sub::Alpha
    }
}

mod m2 {
    use crate::b::sub;

    pub fn g() -> sub::Beta {
        sub::Beta
    }
}
",
    );

    let cfg = AnalysisConfig {
        root: dir.path().to_path_buf(),
        ..Default::default()
    };

    let report = find_unused_reexports(&cfg).expect("scan succeeds");
    let unused: Vec<(&str, &str)> = report
        .unused
        .iter()
        .map(|u| (u.file.as_str(), u.symbol.as_str()))
        .collect();
    assert_eq!(unused, vec![("src/a.rs", "DeadA"), ("src/b.rs", "DeadB")]);
}

#[test]
fn rust_inner_cfg_test_and_pub_crate_reexports() {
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
        "mod inner;\npub mod facade;\nmod test_only_file;\nmod consumer;\n",
    );
    write(
        dir.path(),
        "src/inner.rs",
        "pub struct UsedCrate;\npub struct DeadCrate;\npub struct FileCfgTest;\npub struct ModCfgTest;\n",
    );
    write(
        dir.path(),
        "src/test_only_file.rs",
        "#![cfg(test)]\npub use crate::inner::FileCfgTest;\n",
    );
    write(
        dir.path(),
        "src/facade.rs",
        r"pub(crate) use crate::inner::{UsedCrate, DeadCrate};

mod inner_tests {
    #![cfg(test)]
    pub use crate::inner::ModCfgTest;
}
",
    );
    write(
        dir.path(),
        "src/consumer.rs",
        "use crate::facade::UsedCrate;\npub fn run() -> UsedCrate { UsedCrate }\n",
    );

    let cfg = AnalysisConfig {
        root: dir.path().to_path_buf(),
        ..Default::default()
    };

    let report = find_unused_reexports(&cfg).expect("scan succeeds");
    let unused_names: Vec<&str> = report.unused.iter().map(|u| u.symbol.as_str()).collect();
    assert_eq!(unused_names, vec!["DeadCrate"]);
}

#[test]
fn ts_import_type_export_type_and_cli_exit_code_2() {
    let dir = tempfile::tempdir().expect("tempdir");
    write(
        dir.path(),
        "src/types.ts",
        "export type UsedType = { a: number };\nexport type DeadType = { b: string };\n",
    );
    write(
        dir.path(),
        "src/barrel.ts",
        "export type { UsedType, DeadType } from './types';\n",
    );
    write(
        dir.path(),
        "src/consumer.ts",
        "import type { UsedType } from './barrel';\nexport type Local = UsedType;\n",
    );

    let cfg = AnalysisConfig {
        root: dir.path().to_path_buf(),
        ..Default::default()
    };

    let report = find_unused_reexports(&cfg).expect("scan succeeds");
    let unused_names: Vec<&str> = report.unused.iter().map(|u| u.symbol.as_str()).collect();
    assert_eq!(unused_names, vec!["DeadType"]);

    let bin = env!("CARGO_BIN_EXE_archlens");
    let output = Command::new(bin)
        .args([
            "unused-reexports",
            dir.path().to_str().expect("utf8 path"),
            "--ignore",
            "[unclosed",
        ])
        .output()
        .expect("run archlens binary");
    assert_eq!(output.status.code(), Some(2));
}

#[test]
fn skipped_languages_are_neither_read_nor_counted() {
    let dir = tempfile::tempdir().expect("tempdir");
    write(dir.path(), "index.ts", "export { Button } from './ui';");
    write(dir.path(), "ui.ts", "export class Button {}");
    write(dir.path(), "main.go", "package main");
    fs::write(
        dir.path().join("legacy.py"),
        b"# coding: latin-1\ns = '\xe9'\n",
    )
    .unwrap();

    let mut config = AnalysisConfig::new(dir.path());
    let report = find_unused_reexports(&config).unwrap();
    assert_eq!(report.files_scanned, 2);
    assert_eq!(report.unused[0].symbol, "Button");

    config.languages = vec![archlens::Language::Python];
    let report = find_unused_reexports(&config).unwrap();
    assert_eq!(report.files_scanned, 0);
    assert_eq!(report.unused, []);
}

#[test]
fn rust_bare_paths_resolve_to_the_correct_inline_module() {
    let dir = tempfile::tempdir().expect("tempdir");
    write(
        dir.path(),
        "src/lib.rs",
        r"
        pub use std::io::Error;
        pub fn handle(_: api::Error) {}
        mod api { pub use std::fmt::Error; }
        mod outer {
            mod api { pub use std::io::{Error, Result, Write}; }
            use api::Result as LocalResult;
            use api as local;
            fn run(_: &dyn local::Write) -> LocalResult<()> { Ok(()) }
        }
    ",
    );
    let report = find_unused_reexports(&AnalysisConfig::new(dir.path())).unwrap();
    assert_eq!(report.reexports_checked, 5);
    let unused: Vec<_> = report
        .unused
        .iter()
        .map(|item| (item.module_path.join("::"), item.symbol.as_str()))
        .collect();
    assert_eq!(
        unused,
        [(String::new(), "Error"), ("outer::api".into(), "Error")]
    );
}

#[test]
fn rust_external_test_modules_are_callers_only_including_their_children() {
    let dir = tempfile::tempdir().expect("tempdir");
    write(
        dir.path(),
        "src/lib.rs",
        r"
        #[cfg(test)] mod support;
        pub use std::fmt::{Error, Result};
    ",
    );
    write(
        dir.path(),
        "src/support.rs",
        "mod nested;\npub use std::io::Write;",
    );
    write(
        dir.path(),
        "src/support/nested.rs",
        "pub use std::io::Read;\nfn call(_: super::super::Error) {}",
    );
    let report = find_unused_reexports(&AnalysisConfig::new(dir.path())).unwrap();
    assert_eq!(report.files_scanned, 3);
    assert_eq!(report.reexports_checked, 2);
    assert_eq!(report.unused.len(), 1);
    assert_eq!(report.unused[0].symbol, "Result");
}

#[test]
fn rust_matches_qualified_reexports_in_later_files_without_mixing_siblings() {
    let dir = tempfile::tempdir().expect("tempdir");
    write(
        dir.path(),
        "src/lib.rs",
        "mod caller; mod facade; mod source;\n",
    );
    write(
        dir.path(),
        "src/caller.rs",
        r"
        use crate::facade::visible as selected;
        fn read() {
            selected::Item::new();
            crate::facade::Alias::new();
        }
        ",
    );
    write(
        dir.path(),
        "src/facade.rs",
        r"
        pub mod hidden { pub use crate::source::Item; }
        pub mod visible { pub use crate::source::Item; }
        pub use crate::source::first::Value as Alias;
        pub use crate::source::second::Value as Other;
        ",
    );
    write(
        dir.path(),
        "src/source.rs",
        r"
        pub struct Item;
        impl Item { pub fn new() -> Self { Self } }
        pub mod first { pub use super::Item as Value; }
        pub mod second { pub use super::Item as Value; }
        ",
    );

    let report = find_unused_reexports(&AnalysisConfig::new(dir.path())).expect("scan succeeds");
    let unused: Vec<_> = report
        .unused
        .iter()
        .map(|item| (item.module_path.join("::"), item.symbol.as_str()))
        .collect();
    assert_eq!(
        unused,
        [
            ("hidden".into(), "Item"),
            (String::new(), "Other"),
            ("second".into(), "Value"),
        ]
    );
}

#[test]
fn rust_counts_qualified_uses_through_an_alias_of_the_current_module() {
    let dir = tempfile::tempdir().expect("tempdir");
    write(
        dir.path(),
        "src/lib.rs",
        r"
        pub struct Item;
        pub struct Other;
        pub mod facade {
            pub use crate::{Item, Other};
            use crate::facade as home;
            pub fn make() -> home::Item { home::Item }
        }
        ",
    );

    let report = find_unused_reexports(&AnalysisConfig::new(dir.path())).expect("scan succeeds");
    let unused: Vec<_> = report
        .unused
        .iter()
        .map(|item| item.symbol.as_str())
        .collect();
    assert_eq!(unused, ["Other"]);
}

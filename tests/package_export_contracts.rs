use std::fs;

use archlens::resolver::js_ts::{load_package_json, resolve_js_ts_import};
use archlens::resolver::{ProjectIndex, ResolveOutcome};
use archlens::{AnalysisConfig, analyze, find_unused_reexports};

#[test]
fn workspace_imports_prefer_root_exports_to_legacy_entries() {
    let temp = tempfile::tempdir().expect("tempdir");
    let root = temp.path();
    for (folder, manifest, export) in [
        (
            "direct",
            r#"{ "name": "@workspace/direct", "exports": "./public.ts", "main": "./fallback.ts" }"#,
            "public.ts",
        ),
        (
            "conditional",
            r#"{
                "name": "@workspace/conditional",
                "exports": { ".": { "import": "./browser.ts", "require": "./fallback.ts" } },
                "main": "./fallback.ts"
            }"#,
            "browser.ts",
        ),
    ] {
        let path = root.join(folder);
        fs::create_dir(&path).unwrap();
        fs::write(path.join("package.json"), manifest).unwrap();
        fs::write(path.join(export), "export function selected() {}").unwrap();
        fs::write(path.join("fallback.ts"), "export function fallback() {}").unwrap();
    }
    fs::write(
        root.join("entry.ts"),
        "import '@workspace/direct'; import '@workspace/conditional';",
    )
    .unwrap();

    let mut config = AnalysisConfig::new(root);
    config.git.enabled = false;
    let report = analyze(&config).expect("analyze workspace");
    let edges: Vec<_> = report
        .file_graph
        .edges
        .iter()
        .map(|edge| (edge.from.as_str(), edge.to.as_str()))
        .collect();
    assert_eq!(
        edges,
        [
            ("entry.ts", "conditional/browser.ts"),
            ("entry.ts", "direct/public.ts"),
        ],
    );
}

fn workspace(files: &[(&str, &str)]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("workspace");
    for (name, body) in files {
        let path = dir.path().join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap();
    }
    dir
}

fn workspace_config(dir: &tempfile::TempDir) -> AnalysisConfig {
    let mut config = AnalysisConfig::new(dir.path());
    config.git.enabled = false;
    config
}

#[test]
fn explicit_subpaths_resolve_before_guessed_files_and_the_root_entry() {
    let dir = workspace(&[
        (
            "lib/package.json",
            r#"{
            "name":"lib",
            "exports":{".":"./index.ts","./read":"./api/reader.ts",
                       "./write":{"import":"./api/writer.js","default":"./index.ts"}}
        }"#,
        ),
        ("lib/index.ts", "export const fallback = 0"),
        ("lib/read.ts", "export const decoy = 1"),
        ("lib/src/write.ts", "export const decoy = 2"),
        ("lib/api/reader.ts", "export const read = 3"),
        ("lib/api/writer.ts", "export const write = 4"),
        (
            "main.ts",
            "import 'lib/read';\nimport 'lib/write';\nimport 'lib';",
        ),
    ]);
    let graph = analyze(&workspace_config(&dir)).unwrap().file_graph;
    let targets: Vec<_> = graph
        .edges
        .iter()
        .map(|edge| (edge.to.as_str(), edge.lines.as_slice()))
        .collect();
    assert_eq!(
        targets,
        [
            ("lib/api/reader.ts", &[1][..]),
            ("lib/api/writer.ts", &[2][..]),
            ("lib/index.ts", &[3][..]),
        ]
    );
}

#[test]
fn imports_through_an_unbuilt_package_reach_the_matching_source_barrel() {
    let dir = workspace(&[
        (
            "core/package.json",
            r#"{
            "name": "@workspace/core",
            "exports": {"./ports": {
                "import": "./dist/application/ports/index.js",
                "types": "./dist/application/ports/index.d.ts"
            }}
        }"#,
        ),
        ("core/src/index.ts", "export type { Live } from './model'"),
        (
            "core/src/model.ts",
            "export type Live = string; export type Dead = number;",
        ),
        (
            "core/src/application/ports/index.ts",
            "export type { Live, Dead } from '../../model'",
        ),
        (
            "app.ts",
            "import type { Live } from '@workspace/core/ports'; export type Id = Live;",
        ),
    ]);
    let config = workspace_config(&dir);
    let unused = find_unused_reexports(&config).unwrap().unused;
    let names: Vec<_> = unused
        .iter()
        .map(|item| (item.file.as_str(), item.symbol.as_str()))
        .collect();
    assert_eq!(
        names,
        [
            ("core/src/application/ports/index.ts", "Dead"),
            ("core/src/index.ts", "Live"),
        ]
    );
    let graph = analyze(&config).unwrap().file_graph;
    let targets: Vec<_> = graph
        .edges
        .iter()
        .filter(|edge| edge.from == "app.ts")
        .map(|edge| edge.to.as_str())
        .collect();
    assert_eq!(targets, ["core/src/application/ports/index.ts"]);
}

#[test]
fn unavailable_subpath_exports_do_not_link_to_unrelated_files() {
    let dir = workspace(&[
        (
            "lib/package.json",
            r#"{
            "name":"lib",
            "exports":{"./missing":"./not-built.js","./hidden":null,"./outside":"./../main.ts"}
        }"#,
        ),
        ("lib/index.ts", "export const fallback = 0"),
        ("lib/hidden.ts", "export const hidden = 1"),
        (
            "main.ts",
            "import 'lib/missing'; import 'lib/hidden'; import 'lib/outside';",
        ),
    ]);
    let report = analyze(&workspace_config(&dir)).unwrap();
    assert_eq!(report.total_internal_edges, 0);
    assert_eq!(report.unresolved_import_count, 3);
}

#[test]
fn subpath_exports_can_refer_to_assets_and_alternate_sources() {
    let dir = workspace(&[
        (
            "lib/package.json",
            r#"{
            "name":"lib",
            "exports": {
                "./style":"./assets/widget.css",
                "./contracts":[{"import":"./missing.js"},{"types":"./types/ports.d.ts"}],
                "./api":{"import":"./api/runtime.js","types":"./types/ports.d.ts"}
            }
        }"#,
        ),
        ("lib/api/runtime.js", "export const item = 1"),
        ("lib/types/ports.d.ts", "export type Port = string"),
        (
            "main.ts",
            "import 'lib/style';\nimport type { Port } from 'lib/contracts';\nconst mod = import('lib/api')",
        ),
    ]);
    let report = analyze(&workspace_config(&dir)).unwrap();
    let targets: Vec<_> = report
        .file_graph
        .edges
        .iter()
        .map(|edge| edge.to.as_str())
        .collect();
    assert_eq!(targets, ["lib/api/runtime.js", "lib/types/ports.d.ts"]);
    assert_eq!(report.unresolved_import_count, 0);
}

#[test]
fn a_manually_loaded_manifest_preserves_the_public_package_entry() {
    let dir = workspace(&[
        (
            "lib/package.json",
            r#"{"name":"@demo/lib","exports":{".":"./api.ts","./more":"./extra.ts"}}"#,
        ),
        ("lib/api.ts", "export const item = 1"),
    ]);
    let (manifest, package) =
        load_package_json(&dir.path().join("lib/package.json"), "lib").unwrap();
    let index = ProjectIndex {
        js_packages: [(manifest.name, package)].into(),
        known_files: ["lib/api.ts".to_owned(), "lib/extra.ts".to_owned()].into(),
        ..ProjectIndex::default()
    };
    assert_eq!(
        resolve_js_ts_import(&index, "app.ts", "@demo/lib"),
        ResolveOutcome::Internal("lib/api.ts".into())
    );
}

#[test]
fn repeated_package_imports_respect_each_callers_tsconfig() {
    let dir = workspace(&[
        (
            "lib/package.json",
            r#"{"name":"@demo/lib","exports":{"./id":"./src/identity.ts"}}"#,
        ),
        ("lib/src/identity.ts", "export const id = 'shared'"),
        ("app.ts", "import { id } from '@demo/lib/id'"),
        ("sub/app.ts", "import { id } from '@demo/lib/id'"),
        (
            "sub/tsconfig.json",
            r#"{"compilerOptions":{"paths":{"@demo/lib/id":["./local.ts"]}}}"#,
        ),
        ("sub/local.ts", "export const id = 'local'"),
        ("worker.ts", "import { id } from '@demo/lib/id'"),
    ]);
    let graph = analyze(&workspace_config(&dir)).unwrap().file_graph;
    let targets: Vec<_> = graph
        .edges
        .iter()
        .map(|edge| (edge.from.as_str(), edge.to.as_str()))
        .collect();
    assert_eq!(
        targets,
        [
            ("app.ts", "lib/src/identity.ts"),
            ("sub/app.ts", "sub/local.ts"),
            ("worker.ts", "lib/src/identity.ts"),
        ]
    );
}

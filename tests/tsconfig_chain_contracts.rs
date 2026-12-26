use std::{fs, path::Path};

use archlens::{AnalysisConfig, analyze, resolver::js_ts::load_tsconfig};

fn write(root: &Path, path: &str, contents: &str) {
    let file = root.join(path);
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(file, contents).unwrap();
}

#[test]
fn extends_and_references_prefer_the_exact_config_and_infer_missing_extensions() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    for (path, content) in [
        (
            "tsconfig.json",
            r#"{
                "extends": "./config/base",
                "references": [{ "path": "./config/app" }, { "path": "./config/extra" }]
            }"#,
        ),
        (
            "config/base",
            r#"{
                "extends": "./inherited",
                "compilerOptions": { "paths": { "alias/base": ["../src/base"] } }
            }"#,
        ),
        (
            "config/base.json",
            r#"{ "compilerOptions": { "paths": { "alias/base": ["../src/wrong"] } } }"#,
        ),
        (
            "config/inherited.json",
            r#"{ "compilerOptions": { "paths": { "alias/inherited": ["../src/inherited"] } } }"#,
        ),
        (
            "config/app",
            r#"{ "compilerOptions": { "paths": { "alias/app": ["../src/app"] } } }"#,
        ),
        (
            "config/app.json",
            r#"{ "compilerOptions": { "paths": { "alias/app": ["../src/wrong"] } } }"#,
        ),
        (
            "config/extra.json",
            r#"{ "compilerOptions": { "paths": { "alias/extra": ["../src/extra"] } } }"#,
        ),
        (
            "entry.ts",
            "import 'alias/base'; import 'alias/inherited'; import 'alias/app'; import 'alias/extra';",
        ),
    ] {
        write(root, path, content);
    }
    for name in ["app", "base", "extra", "inherited", "wrong"] {
        write(
            root,
            &format!("src/{name}.ts"),
            "export const ready = true;",
        );
    }

    let mut config = AnalysisConfig::new(root);
    config.git.enabled = false;
    let report = analyze(&config).unwrap();
    let targets: Vec<_> = report
        .file_graph
        .edges
        .iter()
        .filter(|edge| edge.from == "entry.ts")
        .map(|edge| edge.to.as_str())
        .collect();

    assert_eq!(
        targets,
        [
            "src/app.ts",
            "src/base.ts",
            "src/extra.ts",
            "src/inherited.ts"
        ],
    );
}

#[test]
fn config_loads_the_last_allowed_parent_and_stops_before_the_next_reference() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    for level in 0..6 {
        let next = level + 1;
        write(
            root,
            &format!("config-{level}.json"),
            &format!(r#"{{ "extends": "./config-{next}.json" }}"#),
        );
    }
    write(
        root,
        "config-6.json",
        r#"{
            "references": [{ "path": "./config-7.json" }],
            "compilerOptions": { "paths": { "available": ["./src/available"] } }
        }"#,
    );
    write(
        root,
        "config-7.json",
        r#"{ "compilerOptions": { "paths": { "too-deep": ["./src/too-deep"] } } }"#,
    );

    let config = load_tsconfig(root, &root.join("config-0.json"), "").unwrap();
    assert_eq!(
        config.paths,
        [("available".to_owned(), vec!["src/available".to_owned()])],
    );
}

#[test]
fn base_url_stands_on_its_own_and_references_stay_in_the_project() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("project");
    let external = temp.path().join("external.json");
    write(
        temp.path(),
        "external.json",
        r#"{ "compilerOptions": { "paths": { "outside": ["./private"] } } }"#,
    );
    let config = serde_json::json!({
        "compilerOptions": { "baseUrl": "src" },
        "references": [{ "path": external }],
    });
    write(&root, "tsconfig.json", &config.to_string());
    write(&root, "empty.json", "{}");

    let config = load_tsconfig(&root, &root.join("tsconfig.json"), "").unwrap();
    assert!(config.has_base_url);
    assert_eq!(config.base_dir, "src");
    assert_eq!(config.paths, Vec::<(String, Vec<String>)>::new());
    assert!(load_tsconfig(&root, &root.join("empty.json"), "").is_none());
}

#[test]
fn extends_and_references_block_parent_traversal_outside_project_root() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("workspace/project");
    write(
        temp.path(),
        "outside.json",
        r#"{ "compilerOptions": { "paths": { "leaked/*": ["./secret/*"] } } }"#,
    );
    write(
        &root,
        "tsconfig.json",
        r#"{
            "extends": "../../outside.json",
            "references": [{ "path": "../../outside.json" }],
            "compilerOptions": { "paths": { "local/*": ["./src/*"] } }
        }"#,
    );

    let config = load_tsconfig(&root, &root.join("tsconfig.json"), "").unwrap();
    assert_eq!(
        config.paths,
        [("local/*".to_owned(), vec!["src/*".to_owned()])],
        "paths from ../../outside.json must not be loaded"
    );
}

#[test]
fn supports_dotted_json_inference_and_ts5_array_extends() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    for (path, content) in [
        (
            "tsconfig.json",
            r#"{
                "extends": ["./tsconfig.base", "./tsconfig.override"],
                "references": [{ "path": "./tsconfig.app" }],
                "compilerOptions": {
                    "paths": {
                        "@child/*": ["./src/child/*"]
                    }
                }
            }"#,
        ),
        (
            "tsconfig.base.json",
            r#"{
                "compilerOptions": {
                    "paths": {
                        "@shared/*": ["./src/base_shared/*"],
                        "@base/*": ["./src/base/*"]
                    }
                }
            }"#,
        ),
        (
            "tsconfig.override.json",
            r#"{
                "compilerOptions": {
                    "paths": {
                        "@shared/*": ["./src/override_shared/*"]
                    }
                }
            }"#,
        ),
        (
            "tsconfig.app.json",
            r#"{
                "compilerOptions": {
                    "paths": {
                        "@app/*": ["./src/app/*"]
                    }
                }
            }"#,
        ),
        (
            "src/entry.ts",
            concat!(
                "import '@base/a';\n",
                "import '@shared/b';\n",
                "import '@app/c';\n",
                "import '@child/d';\n",
            ),
        ),
        ("src/base/a.ts", "export const a = 1;"),
        ("src/base_shared/b.ts", "export const b = 0;"),
        ("src/override_shared/b.ts", "export const b = 1;"),
        ("src/app/c.ts", "export const c = 1;"),
        ("src/child/d.ts", "export const d = 1;"),
    ] {
        write(root, path, content);
    }

    let mut config = AnalysisConfig::new(root);
    config.git.enabled = false;
    let report = analyze(&config).unwrap();
    let targets: Vec<_> = report
        .file_graph
        .edges
        .iter()
        .filter(|edge| edge.from == "src/entry.ts")
        .map(|edge| edge.to.as_str())
        .collect();

    assert_eq!(
        targets,
        [
            "src/app/c.ts",
            "src/base/a.ts",
            "src/child/d.ts",
            "src/override_shared/b.ts",
        ]
    );
}

#[test]
fn breaks_same_dir_tsconfig_ties_deterministically_and_ranks_paths_by_specificity() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    for (path, content) in [
        (
            "tsconfig.json",
            r#"{
                "compilerOptions": {
                    "paths": {
                        "*": ["./src/fallback/*"],
                        "@app/*": ["./src/app/*"],
                        "@app/special/*": ["./src/special/*"],
                        "@app/special/exact": ["./src/exact.ts"]
                    }
                }
            }"#,
        ),
        // Same dir, same paths count (4), different targets — tsconfig.json must win deterministically.
        (
            "tsconfig.app.json",
            r#"{
                "compilerOptions": {
                    "paths": {
                        "*": ["./src/wrong/*"],
                        "@app/*": ["./src/wrong/*"],
                        "@app/special/*": ["./src/wrong/*"],
                        "@app/special/exact": ["./src/wrong/exact.ts"]
                    }
                }
            }"#,
        ),
        (
            "src/entry.ts",
            concat!(
                "import '@app/special/exact';\n",
                "import '@app/special/item';\n",
                "import '@app/general';\n",
                "import 'catchall';\n",
            ),
        ),
        ("src/exact.ts", "export const exact = true;"),
        ("src/special/item.ts", "export const item = true;"),
        ("src/app/general.ts", "export const general = true;"),
        ("src/fallback/catchall.ts", "export const catchall = true;"),
        // Shadowing traps under fallback/ and wrong/ to ensure specificity and tie-breaking work.
        (
            "src/fallback/@app/general.ts",
            "export const shadowed = true;",
        ),
        (
            "src/fallback/@app/special/item.ts",
            "export const shadowed = true;",
        ),
        (
            "src/fallback/@app/special/exact.ts",
            "export const shadowed = true;",
        ),
        ("src/wrong/exact.ts", "export const wrong = true;"),
        ("src/wrong/item.ts", "export const wrong = true;"),
        ("src/wrong/general.ts", "export const wrong = true;"),
        ("src/wrong/catchall.ts", "export const wrong = true;"),
    ] {
        write(root, path, content);
    }

    let mut config = AnalysisConfig::new(root);
    config.git.enabled = false;
    let report = analyze(&config).unwrap();
    let targets: Vec<_> = report
        .file_graph
        .edges
        .iter()
        .filter(|edge| edge.from == "src/entry.ts")
        .map(|edge| edge.to.as_str())
        .collect();

    assert_eq!(
        targets,
        [
            "src/app/general.ts",
            "src/exact.ts",
            "src/fallback/catchall.ts",
            "src/special/item.ts",
        ]
    );
}

#[test]
fn prefers_tsconfig_app_json_over_jsconfig_json_in_same_directory() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    for (path, content) in [
        (
            "tsconfig.app.json",
            r#"{ "compilerOptions": { "paths": { "@app/*": ["./src/from_tsconfig_app/*"] } } }"#,
        ),
        (
            "jsconfig.json",
            r#"{ "compilerOptions": { "paths": { "@app/*": ["./src/from_jsconfig/*"] } } }"#,
        ),
        ("src/entry.ts", "import '@app/item';"),
        (
            "src/from_tsconfig_app/item.ts",
            "export const fromTsApp = true;",
        ),
        ("src/from_jsconfig/item.ts", "export const fromJs = true;"),
    ] {
        write(root, path, content);
    }

    let mut config = AnalysisConfig::new(root);
    config.git.enabled = false;
    let report = analyze(&config).unwrap();
    let targets: Vec<_> = report
        .file_graph
        .edges
        .iter()
        .filter(|edge| edge.from == "src/entry.ts")
        .map(|edge| edge.to.as_str())
        .collect();

    assert_eq!(targets, ["src/from_tsconfig_app/item.ts"]);
}

#[test]
fn circular_configs_do_not_inherit_the_child_base_or_override_reference_order() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(
        root,
        "tsconfig.json",
        r#"{
        "extends": ["./base", "./override", "./base"],
        "references": [{"path":"."},{"path":"./shared"},{"path":"./shared/tsconfig.json"},{"path":"./extra"}],
        "compilerOptions": {"baseUrl":"./child"}
    }"#,
    );
    write(
        root,
        "base.json",
        r#"{
        "extends":"./tsconfig",
        "compilerOptions":{"paths":{"@base":["base.ts"],"@override":["winner.ts"]}}
    }"#,
    );
    write(
        root,
        "override.json",
        r#"{"compilerOptions":{"paths":{"@override":["loser.ts"]}}}"#,
    );
    write(
        root,
        "shared/tsconfig.json",
        r#"{
        "references":[{"path":".."}],
        "compilerOptions":{"paths":{"@service":["shared.ts"]}}
    }"#,
    );
    write(
        root,
        "extra.json",
        r#"{"compilerOptions":{"paths":{"@service":["other.ts"]}}}"#,
    );
    write(
        root,
        "entry.ts",
        "import '@base'; import '@override'; import '@service';",
    );
    for file in [
        "base.ts",
        "child/base.ts",
        "winner.ts",
        "loser.ts",
        "shared/shared.ts",
        "other.ts",
    ] {
        write(root, file, "export const active = true;");
    }
    let mut config = AnalysisConfig::new(root);
    config.git.enabled = false;
    let report = analyze(&config).unwrap();
    let targets: Vec<_> = report
        .file_graph
        .edges
        .iter()
        .map(|edge| edge.to.as_str())
        .collect();
    assert_eq!(targets, ["base.ts", "shared/shared.ts", "winner.ts"]);
}

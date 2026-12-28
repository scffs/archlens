use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use archlens::AnalysisConfig;
use archlens::error::ArchLensError;
use archlens::scanner::{normalize_rel_path, scan_repository};
use tempfile::TempDir;

#[test]
fn scanner_excludes_test_paths_only_in_the_default_scan() {
    let temp = TempDir::new().expect("temporary repository");
    let root = temp.path();
    let test_paths = [
        "tests/helpers.rs",
        "src/module_tests.rs",
        "src/module_test.rs",
        "src/TESTS.rs",
        "src/test_support.rs",
        "src/test_utils.rs",
        "src/widget.test.ts",
        "src/widget.test.tsx",
        "src/widget.test.js",
        "src/widget.test.jsx",
        "src/widget.test.mjs",
        "src/widget.test.cjs",
        "src/widget.test.mts",
        "src/widget.test.cts",
        "src/widget.spec.ts",
        "src/widget.spec.tsx",
        "src/widget.spec.js",
        "src/widget.spec.jsx",
        "src/widget.SPEC.MJS",
        "src/widget.spec.cjs",
        "src/widget.spec.mts",
        "src/widget.spec.cts",
        "src/widget.stories.ts",
        "src/widget.stories.tsx",
        "src/widget.stories.js",
        "src/widget.stories.jsx",
        "src/widget.stories.mjs",
        "src/widget.stories.cts",
        "src/module_test.go",
        "src/module_test.py",
        "src/test_module.py",
        "src/conftest.py",
    ];
    let production_paths = [
        "src/contests.rs",
        "src/testimony.ts",
        "src/spec.ts",
        "src/test.mjs",
        "src/contest.cjs",
        "src/widget.test.helper.mts",
        "src/widget.spec.rs",
    ];
    let all_paths = test_paths.into_iter().chain(production_paths);
    for path in all_paths.clone() {
        let file = root.join(path);
        fs::create_dir_all(file.parent().expect("file parent")).expect("create fixture folder");
        fs::write(file, "").expect("create fixture file");
    }

    let scan = |include_tests| {
        let mut config = AnalysisConfig::new(root);
        config.include_tests = include_tests;
        scan_repository(&config)
            .expect("scan fixture")
            .into_iter()
            .map(|file| file.rel_path)
            .collect::<BTreeSet<_>>()
    };
    assert_eq!(
        scan(false),
        production_paths.into_iter().map(String::from).collect()
    );
    assert_eq!(scan(true), all_paths.map(String::from).collect());
}

#[test]
fn scanner_rejects_non_directory_and_missing_roots() {
    let temp = TempDir::new().expect("temporary repository");
    let file = temp.path().join("single.rs");
    fs::write(&file, "pub fn main() {}\n").expect("create fixture file");

    let file_err = scan_repository(&AnalysisConfig::new(&file))
        .expect_err("file root must be rejected as non-directory");
    assert!(
        matches!(file_err, ArchLensError::InvalidRoot(ref path) if path == &file),
        "unexpected error: {file_err:?}"
    );

    let missing = temp.path().join("does_not_exist");
    let missing_err =
        scan_repository(&AnalysisConfig::new(&missing)).expect_err("missing root must be rejected");
    assert!(
        matches!(missing_err, ArchLensError::InvalidRoot(ref path) if path == &missing),
        "unexpected error: {missing_err:?}"
    );
}

#[test]
fn normalize_rel_path_handles_paths_outside_root_without_double_slashes() {
    assert_eq!(
        normalize_rel_path(Path::new("/repo"), Path::new("/repo/src/lib.rs")),
        "src/lib.rs"
    );
    assert_eq!(
        normalize_rel_path(Path::new("/repo"), Path::new("/other/a/b.rs")),
        "other/a/b.rs"
    );
    assert_eq!(
        normalize_rel_path(Path::new("repo"), Path::new("./a/b.rs")),
        "a/b.rs"
    );
    assert_eq!(
        normalize_rel_path(Path::new("/repo"), Path::new("/repo")),
        ""
    );
}

#[test]
fn excluding_whole_directories_preserves_partial_globs_and_explicit_opt_in() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    for file in [
        "vendor/pkg/module.ts",
        "src/generated/skip.ts",
        "src/generated/keep.rs",
        "src/vendor_name.ts",
    ] {
        let path = root.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "").unwrap();
    }
    let mut config = AnalysisConfig::new(root);
    config.exclude.push("src/generated/*.ts".to_owned());
    let paths = scan_repository(&config)
        .unwrap()
        .into_iter()
        .map(|file| file.rel_path)
        .collect::<Vec<_>>();
    assert_eq!(paths, ["src/generated/keep.rs", "src/vendor_name.ts"]);
    config.exclude.clear();
    assert_eq!(scan_repository(&config).unwrap().len(), 4);
}

#[cfg(unix)]
#[test]
fn incomplete_walks_cannot_pass_as_empty_scans() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    let nested = root.join("src/a/b/c/d/e/f/g/h/i/j");
    fs::create_dir_all(&nested).unwrap();
    fs::write(nested.join("lib.rs"), "pub use std::fmt::Error;").unwrap();
    // Leave descriptors for the loader, but too few for the complete directory walk.
    for command in ["analyze", "unused-reexports"] {
        let mut cli = std::process::Command::new("sh");
        cli.args([
            "-c",
            r#"ulimit -n 10 && exec "$@""#,
            "sh",
            env!("CARGO_BIN_EXE_archlens"),
            command,
        ])
        .arg(root);
        let result = cli.output().unwrap();
        assert_eq!(result.status.code(), Some(2), "{result:?}");
        assert!(
            String::from_utf8_lossy(&result.stderr).contains(root.to_string_lossy().as_ref()),
            "{result:?}"
        );
        assert_eq!(result.stdout, b"");

        // Fully excluded subtrees need no readable descendants.
        let excluded = cli.args(["--exclude", "**/src/**"]).output().unwrap();
        assert!(excluded.status.success(), "{excluded:?}");
    }
}

#[test]
fn repository_scans_keep_source_order_across_many_files_and_report_the_first_unreadable_file() {
    let temp = TempDir::new().expect("temporary repository");
    let root = temp.path();
    let mut config = AnalysisConfig::new(root);
    config.git.enabled = false;
    fs::write(root.join("source.ts"), "export const value = 1;\n").unwrap();
    let paths: Vec<_> = (0..97).map(|id| format!("api_{id:03}.ts")).collect();
    for path in paths.iter().rev() {
        fs::write(root.join(path), "export { value } from './source';\n").unwrap();
    }
    fs::write(
        root.join("caller.ts"),
        "import { value } from './api_032';\n",
    )
    .unwrap();

    let report = archlens::analyze(&config).expect("analyze all entry points");
    let edges: Vec<_> = report
        .file_graph
        .edges
        .iter()
        .filter(|edge| edge.to == "source.ts")
        .map(|edge| &edge.from)
        .collect();
    assert_eq!(edges, paths.iter().collect::<Vec<_>>());

    let unused = archlens::find_unused_reexports(&config).expect("check entry points");
    let unused_paths: Vec<_> = unused.unused.iter().map(|item| &item.file).collect();
    let expected: Vec<_> = paths.iter().filter(|path| *path != "api_032.ts").collect();
    assert_eq!(unused_paths, expected);

    let first = root.join("api_017.ts");
    fs::write(&first, [0xff]).unwrap();
    fs::write(root.join("api_018.ts"), [0xff]).unwrap();
    for error in [
        archlens::analyze(&config).unwrap_err(),
        archlens::find_unused_reexports(&config).unwrap_err(),
    ] {
        assert!(matches!(error, ArchLensError::Io { path, .. } if path == first));
    }
}

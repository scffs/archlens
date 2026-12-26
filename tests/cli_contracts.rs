use std::fs;
use std::process::Command;

use tempfile::TempDir;

#[test]
fn invalid_metric_fractions_fail_before_generating_a_snapshot() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    let path = root.join("report.json");
    let mut cli = Command::new(env!("CARGO_BIN_EXE_archlens"));
    cli.arg("analyze")
        .arg(root)
        .args(["--no-git", "--quiet", "--json"])
        .arg(&path);
    fs::write(
        root.join("archlens.toml"),
        "[thresholds]\nmax_propagation_cost = nan",
    )
    .unwrap();
    let output = cli.output().unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&output.stderr).contains("max_propagation_cost"));
    assert!(!path.exists());
    cli.args(["--max-propagation-cost", "1.0", "--band", "0"]);
    assert!(cli.output().unwrap().status.success());
    archlens::report::json::load_report_json(&path).unwrap();

    fs::remove_file(root.join("archlens.toml")).unwrap();
    for option in [
        "--max-distance=inf",
        "--max-propagation-cost=NaN",
        "--band=NaN",
        "--sdp-tolerance=1.1",
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_archlens"))
            .arg("analyze")
            .arg(root)
            .arg(option)
            .args(["--quiet", "--no-git"])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2), "{option}");
        let name = option
            .split('=')
            .next()
            .unwrap()
            .trim_start_matches('-')
            .replace('-', "_");
        assert!(
            String::from_utf8_lossy(&output.stderr).contains(&name),
            "{output:?}"
        );
    }
}

#[test]
fn analyze_checks_the_requested_view_and_warns_about_unknown_views() {
    let temp = TempDir::new().expect("tempdir");
    let src = temp.path().join("src");
    fs::create_dir(&src).expect("create source directory");
    fs::write(src.join("a.ts"), "import './b';\n").expect("write a.ts");
    fs::write(src.join("b.ts"), "import './a';\n").expect("write b.ts");

    let analyze = |view| {
        Command::new(env!("CARGO_BIN_EXE_archlens"))
            .arg("analyze")
            .arg(temp.path())
            .args(["--view", view, "--fail-on-cycles", "--no-git", "--quiet"])
            .output()
            .expect("run archlens")
    };

    assert!(analyze("modules").status.success());
    assert_eq!(analyze("files").status.code(), Some(1));
    let unknown = analyze("unknown");
    assert!(unknown.status.success());
    let warning = String::from_utf8_lossy(&unknown.stderr);
    assert!(warning.contains("view 'unknown' not found"), "{warning}");
}

#[test]
fn init_creates_a_readable_config_and_keeps_an_existing_file() {
    let temp = TempDir::new().expect("tempdir");
    let init = || {
        Command::new(env!("CARGO_BIN_EXE_archlens"))
            .arg("init")
            .arg(temp.path())
            .output()
            .expect("run archlens init")
    };
    assert!(init().status.success());
    let path = temp.path().join("archlens.toml");
    archlens::AnalysisConfig::from_toml_file(&path, temp.path()).expect("read starter config");

    fs::write(&path, "# local settings\n").expect("write local config");
    assert_eq!(init().status.code(), Some(1));
    assert_eq!(
        fs::read_to_string(&path).expect("read local config"),
        "# local settings\n"
    );
    fs::remove_file(&path).expect("remove temporary config");
    fs::create_dir(&path).expect("occupy config path with a directory");
    assert_eq!(init().status.code(), Some(1));
    assert!(path.is_dir());
}

#[cfg(unix)]
#[test]
fn init_treats_an_existing_dangling_link_as_occupied() {
    let temp = TempDir::new().expect("tempdir");
    let config_path = temp.path().join("archlens.toml");
    let link_target = temp.path().join("missing.toml");
    std::os::unix::fs::symlink(&link_target, &config_path).expect("create temporary symlink");

    let output = Command::new(env!("CARGO_BIN_EXE_archlens"))
        .arg("init")
        .arg(temp.path())
        .output()
        .expect("run archlens init");

    assert_eq!(output.status.code(), Some(1));
    assert!(!link_target.exists());
    assert_eq!(fs::read_link(config_path).expect("read link"), link_target);
}

#[test]
fn diff_gate_detects_new_cycles_and_rule_violations_independently() {
    let temp = TempDir::new().expect("tempdir");
    let root = temp.path();
    fs::write(root.join("a.ts"), "import './b';\n").expect("write a.ts");
    fs::write(root.join("b.ts"), "export const b = 1;\n").expect("write b.ts");

    let snapshot = |name| {
        let path = root.join(name);
        let output = Command::new(env!("CARGO_BIN_EXE_archlens"))
            .arg("analyze")
            .arg(root)
            .args(["--no-git", "--quiet", "--json"])
            .arg(&path)
            .output()
            .expect("write snapshot");
        assert!(output.status.success(), "{output:?}");
        assert!(output.stdout.is_empty(), "{output:?}");
        path
    };

    let baseline = snapshot("base.json");
    let checked = root.join("checked.json");
    let analyze = |base: &std::path::Path, enforce: bool| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_archlens"));
        command
            .arg("analyze")
            .arg(root)
            .args(["--no-git", "--quiet", "--view", "files", "--baseline"])
            .arg(base)
            .arg("--json")
            .arg(&checked);
        if enforce {
            command.arg("--fail-on-regression");
        }
        command.output().expect("compare during analysis")
    };
    assert!(analyze(&baseline, true).status.success());
    fs::write(root.join("b.ts"), "import './a';\n").expect("introduce cycle");
    let with_cycle = snapshot("cycle.json");
    assert!(analyze(&baseline, false).status.success());
    assert_eq!(analyze(&baseline, true).status.code(), Some(1));
    let report = archlens::report::json::load_report_json(&checked).unwrap();
    let diff = report.baseline_diff.expect("delta even on failure");
    assert_eq!(diff.baseline_view, "files");
    assert_eq!(diff.new_cycles, [["a.ts", "b.ts"]]);
    assert!(analyze(&with_cycle, true).status.success());

    fs::write(root.join("b.ts"), "export const b = 1;\n").expect("remove cycle");
    assert!(analyze(&with_cycle, true).status.success());
    fs::write(
        root.join("archlens.toml"),
        "[[rules]]\nname = 'a-must-not-import-b'\nkind = 'forbid'\nfrom = ['a.ts']\nto = ['b.ts']\n",
    )
    .expect("add rule");
    let with_rule_violation = snapshot("rule.json");
    assert_eq!(analyze(&baseline, true).status.code(), Some(1));
    assert!(analyze(&with_rule_violation, true).status.success());

    let diff = |current: &std::path::Path, enforce: bool| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_archlens"));
        command
            .arg("diff")
            .arg(&baseline)
            .arg(current)
            .args(["--view", "files"]);
        if enforce {
            command.arg("--fail-on-regression");
        }
        command.output().expect("run archlens diff")
    };

    let unchanged = diff(&baseline, true);
    assert!(unchanged.status.success(), "{unchanged:?}");
    assert_eq!(
        diff(&root.join("missing.json"), true).status.code(),
        Some(2)
    );
    for (current, expected, absent) in [
        (&with_cycle, "NEW cycles (1)", "NEW rule violations"),
        (&with_rule_violation, "[a-must-not-import-b]", "NEW cycles"),
    ] {
        let enforced = diff(current, true);
        assert_eq!(enforced.status.code(), Some(1), "{enforced:?}");
        let stdout = String::from_utf8_lossy(&enforced.stdout);
        assert!(stdout.contains("Baseline Diff (view: files)"), "{stdout}");
        assert!(stdout.contains(expected), "{stdout}");
        assert!(!stdout.contains(absent), "{stdout}");
        let advisory = diff(current, false);
        assert!(advisory.status.success(), "{advisory:?}");
        assert_eq!(advisory.stdout, enforced.stdout);
    }
}

#[test]
fn init_reports_a_missing_project_as_an_io_error() {
    let temp = TempDir::new().expect("tempdir");
    let missing = temp.path().join("missing");

    let output = Command::new(env!("CARGO_BIN_EXE_archlens"))
        .arg("init")
        .arg(&missing)
        .output()
        .expect("run archlens init");

    assert_eq!(output.status.code(), Some(2), "{output:?}");
    assert!(output.stdout.is_empty(), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("error:"), "{stderr}");
    assert!(stderr.contains("archlens.toml"), "{stderr}");
    assert!(!missing.exists());
}

#[test]
fn analyze_applies_cli_filters_and_announces_the_html_report() {
    let temp = TempDir::new().expect("temporary project");
    let root = temp.path();
    fs::write(root.join("keep.rs"), "pub fn keep() {}").expect("write Rust source");
    fs::write(root.join("skip.rs"), "pub fn skip() {}").expect("write excluded source");
    fs::write(root.join("also.ts"), "export function other() {}").expect("write TypeScript");

    let html = root.join("report.html");
    let json = root.join("report.json");
    let output = Command::new(env!("CARGO_BIN_EXE_archlens"))
        .arg("analyze")
        .arg(root)
        .args([
            "--lang",
            "rust",
            "--exclude",
            "skip.rs",
            "--no-git",
            "--html",
        ])
        .arg(&html)
        .arg("--json")
        .arg(&json)
        .output()
        .expect("run archlens analyze");

    assert!(output.status.success(), "{output:?}");
    assert!(html.is_file());
    assert!(String::from_utf8_lossy(&output.stdout).contains("HTML report written to"));
    let report = archlens::diff::load_report_json(&json).expect("read report");
    let paths: Vec<_> = report
        .file_graph
        .files
        .iter()
        .map(|file| file.path.as_str())
        .collect();
    assert_eq!(paths, ["keep.rs"]);
}

#[test]
fn baseline_checks_require_both_reports_to_contain_the_selected_view() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    let baseline = root.join("before.json");
    let current = root.join("after.json");
    fs::write(root.join("api.ts"), "export class API {}").unwrap();
    let mut analyze = Command::new(env!("CARGO_BIN_EXE_archlens"));
    analyze
        .arg("analyze")
        .arg(root)
        .args(["--quiet", "--no-git", "--json"])
        .arg(&baseline);
    assert!(analyze.output().unwrap().status.success());
    fs::write(
        root.join("archlens.toml"),
        "[[components]]\nname = 'api'\npatterns = ['api.ts']\n",
    )
    .unwrap();
    let mut analyze = Command::new(env!("CARGO_BIN_EXE_archlens"));
    analyze
        .arg("analyze")
        .arg(root)
        .args(["--quiet", "--no-git", "--json"])
        .arg(&current);
    assert!(analyze.output().unwrap().status.success());
    let mut diff = Command::new(env!("CARGO_BIN_EXE_archlens"));
    diff.arg("diff")
        .arg(&baseline)
        .arg(&current)
        .arg("--fail-on-regression");
    let mut reverse = Command::new(env!("CARGO_BIN_EXE_archlens"));
    reverse
        .arg("diff")
        .arg(&current)
        .arg(&baseline)
        .args(["--view", "components"]);
    let missing_baseline = analyze.arg("--fail-on-regression").output().unwrap();
    assert_eq!(missing_baseline.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&missing_baseline.stderr).contains("--baseline"));
    analyze.arg("--baseline").arg(&baseline);
    for cmd in [&mut analyze, &mut diff, &mut reverse] {
        let result = cmd.output().unwrap();
        assert_eq!(result.status.code(), Some(2), "{result:?}");
        assert!(String::from_utf8_lossy(&result.stderr).contains("components"));
    }
    for cmd in [&mut analyze, &mut diff] {
        let result = cmd.args(["--view", "modules"]).output().unwrap();
        assert!(result.status.success(), "{result:?}");
    }
}

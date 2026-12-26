use std::fs;

use archlens::checks::evaluate_thresholds;
use archlens::{AnalysisConfig, ArchitectureView, RuleViolation, ThresholdConfig, analyze};
use tempfile::TempDir;

fn reference_view() -> ArchitectureView {
    let temp = TempDir::new().expect("tempdir");
    for (file, source) in [
        (
            "caller.ts",
            "import './gateway'; export interface Port {} export class Caller {}",
        ),
        (
            "gateway.ts",
            "import './worker'; import './core'; export interface Port {} export class Gateway {} export class Store {}",
        ),
        (
            "worker.ts",
            "import './caller'; export interface Port {} export class Worker {}",
        ),
        (
            "core.ts",
            "export interface Port {} export class Core {} export class Model {} export class Engine {}",
        ),
    ] {
        fs::write(temp.path().join(file), source).expect("write TypeScript fixture");
    }
    let mut config = AnalysisConfig::new(temp.path());
    config.git.enabled = false;
    analyze(&config)
        .expect("analyze fixture")
        .views
        .into_iter()
        .find(|view| view.id == "files")
        .expect("files view")
}

fn assert_threshold<Limit>(
    view: &ArchitectureView,
    [below, equal, above]: [Limit; 3],
    thresholds: impl Fn(Limit) -> ThresholdConfig,
    expected: (&str, &str),
) {
    let violations = evaluate_thresholds(view, &thresholds(below), &[]);
    let reported: Vec<_> = violations
        .iter()
        .map(|violation| (violation.rule.as_str(), violation.message.as_str()))
        .collect();
    assert_eq!(reported, [expected]);
    assert!(
        evaluate_thresholds(view, &thresholds(equal), &[]).is_empty(),
        "{} should allow equality",
        expected.0
    );
    assert!(
        evaluate_thresholds(view, &thresholds(above), &[]).is_empty(),
        "{} should allow a higher limit",
        expected.0
    );
}

#[test]
fn numeric_thresholds_fail_only_when_the_report_exceeds_the_limit() {
    let view = reference_view();
    assert!(evaluate_thresholds(&view, &ThresholdConfig::default(), &[]).is_empty());

    assert_threshold(
        &view,
        [0.5, 0.75, 1.0],
        |limit| ThresholdConfig {
            max_distance: Some(limit),
            ..ThresholdConfig::default()
        },
        (
            "max_distance",
            "component 'core.ts' has distance D=0.75 > 0.50 (I=0.00, A=0.25)",
        ),
    );
    assert_threshold(
        &view,
        [0, 1, 2],
        |limit| ThresholdConfig {
            max_sdp_violations: Some(limit),
            ..ThresholdConfig::default()
        },
        (
            "max_sdp_violations",
            "found 1 SDP violation(s) in 'files' (limit: 0)",
        ),
    );
    assert_threshold(
        &view,
        [0, 1, 2],
        |limit| ThresholdConfig {
            max_zone_of_pain: Some(limit),
            ..ThresholdConfig::default()
        },
        (
            "max_zone_of_pain",
            "found 1 component(s) in the Zone of Pain in 'files' (limit: 0)",
        ),
    );
    // The three members of the cycle can each reach four files, and core reaches only itself.
    assert_threshold(
        &view,
        [0.5, 0.8125, 1.0],
        |limit| ThresholdConfig {
            max_propagation_cost: Some(limit),
            ..ThresholdConfig::default()
        },
        (
            "max_propagation_cost",
            "propagation cost in 'files' is 81.2% > 50.0%",
        ),
    );
}

#[test]
fn rule_threshold_reports_the_first_ten_and_counts_only_the_remainder() {
    let view = reference_view();
    let violations: Vec<_> = (1..=12)
        .map(|line| RuleViolation {
            rule_name: "no-core".into(),
            kind: "forbid".into(),
            from_file: "caller.ts".into(),
            to_file: "core.ts".into(),
            from_module: "caller".into(),
            to_module: "core".into(),
            line,
            symbols: Vec::new(),
            message: "forbidden dependency".into(),
        })
        .collect();

    assert!(evaluate_thresholds(&view, &ThresholdConfig::default(), &violations).is_empty());
    let thresholds = ThresholdConfig {
        fail_on_rule_violations: true,
        ..ThresholdConfig::default()
    };
    assert_eq!(
        evaluate_thresholds(&view, &thresholds, &violations[..10]).len(),
        10
    );

    let reported = evaluate_thresholds(&view, &thresholds, &violations);
    assert_eq!(reported.len(), 11);
    assert_eq!(reported[0].rule, "arch_rule:no-core");
    assert_eq!(
        reported[0].message,
        "caller.ts:1 -> core.ts (forbidden dependency)"
    );
    assert_eq!(
        reported[9].message,
        "caller.ts:10 -> core.ts (forbidden dependency)"
    );
    assert_eq!(reported[10].rule, "arch_rule");
    assert_eq!(
        reported[10].message,
        "...and 2 more architecture rule violation(s)"
    );
}

#[test]
fn cycle_threshold_truncates_preview_to_three_and_distance_ignores_isolated_nodes() {
    let temp = TempDir::new().expect("tempdir");
    for idx in 1..=4 {
        fs::write(
            temp.path().join(format!("c{idx}_a.ts")),
            format!("import './c{idx}_b'; export class A{idx} {{}}"),
        )
        .expect("write cycle A");
        fs::write(
            temp.path().join(format!("c{idx}_b.ts")),
            format!("import './c{idx}_a'; export class B{idx} {{}}"),
        )
        .expect("write cycle B");
    }
    fs::write(temp.path().join("isolated.ts"), "export class Isolated {}")
        .expect("write isolated file");

    let mut config = AnalysisConfig::new(temp.path());
    config.git.enabled = false;
    let view = analyze(&config)
        .expect("analyze fixture")
        .views
        .into_iter()
        .find(|view| view.id == "files")
        .expect("files view");
    assert_eq!(view.cycles.len(), 4);
    assert!(
        view.nodes
            .iter()
            .find(|n| n.id == "isolated.ts")
            .expect("isolated node")
            .distance
            .is_none()
    );

    // Disabled cycle gate reports nothing.
    assert!(evaluate_thresholds(&view, &ThresholdConfig::default(), &[]).is_empty());

    // Enabled cycle gate reports all 4 cycles in count, but previews at most 3.
    let cycle_violations = evaluate_thresholds(
        &view,
        &ThresholdConfig {
            fail_on_cycles: true,
            ..ThresholdConfig::default()
        },
        &[],
    );
    assert_eq!(cycle_violations.len(), 1);
    assert_eq!(cycle_violations[0].rule, "fail_on_cycles");
    assert!(
        cycle_violations[0]
            .message
            .starts_with("found 4 dependency cycle(s) in 'files': "),
        "{}",
        cycle_violations[0].message
    );
    let preview = cycle_violations[0]
        .message
        .split_once(": ")
        .expect("preview separator")
        .1;
    assert_eq!(
        preview.split("; ").count(),
        3,
        "expected preview capped at 3 cycles: {preview}"
    );

    // Nodes with `distance == None` (isolated) must not trigger `max_distance: Some(0.0)`.
    let distance_violations = evaluate_thresholds(
        &view,
        &ThresholdConfig {
            max_distance: Some(0.0),
            ..ThresholdConfig::default()
        },
        &[],
    );
    assert!(
        !distance_violations
            .iter()
            .any(|v| v.message.contains("isolated.ts")),
        "isolated node should not fail max_distance: {distance_violations:?}"
    );
}

#[test]
fn sdp_checks_use_the_reported_delta_at_the_tolerance_boundary() {
    let dir = TempDir::new().unwrap();
    let mut config = AnalysisConfig::new(dir.path());
    config.git.enabled = false;
    for (name, imports) in [
        ("a", "import './b'; import './c'; import './d';"),
        (
            "b",
            "import './a'; import './c'; import './d'; import './e';",
        ),
        ("c", ""),
        ("d", ""),
        ("e", ""),
    ] {
        fs::write(dir.path().join(format!("{name}.ts")), imports).unwrap();
    }
    for (tolerance, expected) in [(0.0499, 1), (0.05, 0), (0.0501, 0)] {
        config.sdp_tolerance = tolerance;
        let report = analyze(&config).unwrap();
        let view = report.view("files").unwrap();
        assert_eq!(view.sdp_violations.len(), expected, "{tolerance}");
        let edge = view
            .edges
            .iter()
            .find(|edge| edge.from == "a.ts" && edge.to == "b.ts")
            .unwrap();
        assert_eq!(edge.is_sdp_violation, expected == 1);
    }
}

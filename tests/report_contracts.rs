use std::fs;
use std::path::Path;

use archlens::diff::load_report_json;
use archlens::report::html::write_html_report;
use archlens::report::json::write_json_report;
use archlens::{AnalysisConfig, AnalysisReport, analyze};
use tempfile::TempDir;

fn empty_report(root: &Path) -> AnalysisReport {
    let mut config = AnalysisConfig::new(root);
    config.git.enabled = false;
    analyze(&config).expect("analyze empty directory")
}

#[test]
fn report_exports_preserve_data_and_create_parent_directories() {
    let temp = TempDir::new().expect("tempdir");
    let mut report = empty_report(temp.path());
    report.project_name = "project __ARCHLENS_SCRIPT_JS__ <!--<script></script>".into();

    let json_path = temp.path().join("json/nested/report.json");
    write_json_report(&report, &json_path).expect("write JSON");
    let roundtrip = load_report_json(&json_path).expect("load JSON through the public diff path");
    assert_eq!(roundtrip.project_name, report.project_name);

    let html_path = temp.path().join("html/nested/report.html");
    write_html_report(&report, &html_path).expect("write HTML");
    let html = fs::read_to_string(html_path).expect("read HTML");
    for placeholder in ["__ARCHLENS_STYLE_CSS__", "__ARCHLENS_REPORT_JSON__"] {
        assert!(
            !html.contains(placeholder),
            "unsubstituted template placeholder {placeholder}"
        );
    }
    let data_start = r#"<script id="archlens-data" type="application/json">"#;
    let (_, after_start) = html.split_once(data_start).expect("HTML report data tag");
    let (payload, after_data) = after_start.split_once("</script>").expect("data tag end");
    assert!(
        !after_data.contains("__ARCHLENS_SCRIPT_JS__"),
        "unsubstituted __ARCHLENS_SCRIPT_JS__ placeholder outside JSON payload"
    );
    assert!(
        payload.contains(r"\u003c!--\u003cscript>\u003c/script>"),
        "expected HTML-unsafe `<` sequences to be escaped in embedded JSON: {payload}"
    );
    assert!(!payload.contains("<!--"));
    assert!(!payload.contains("<script"));
    let embedded: AnalysisReport = serde_json::from_str(payload).expect("valid embedded JSON");
    assert_eq!(embedded.project_name, roundtrip.project_name);
}

#[test]
fn report_loader_accepts_snapshots_without_later_optional_fields() {
    let temp = TempDir::new().expect("tempdir");
    let report = empty_report(temp.path());
    let mut snapshot = serde_json::to_value(&report).expect("serialize report");
    let fields = snapshot.as_object_mut().expect("snapshot object");
    for key in [
        "file_graph",
        "git",
        "misplaced_files",
        "rule_violations",
        "baseline_diff",
    ] {
        fields.remove(key);
    }
    let path = temp.path().join("old.json");
    fs::write(&path, snapshot.to_string()).expect("write old snapshot");

    let loaded = load_report_json(&path).expect("load old snapshot");
    assert_eq!(loaded.default_view, report.default_view);
    assert!(loaded.file_graph.files.is_empty());
    assert!(loaded.rule_violations.is_empty());
    assert!(loaded.git.is_none());
}

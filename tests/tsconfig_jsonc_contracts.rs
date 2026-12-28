use std::collections::BTreeMap;
use std::fs;

use archlens::resolver::{TsConfigInfo, js_ts::load_tsconfig};
use tempfile::TempDir;

fn tsconfig(text: &str) -> Option<TsConfigInfo> {
    let repo = TempDir::new().expect("temporary repository");
    let file = repo.path().join("tsconfig.json");
    fs::write(&file, text).expect("write tsconfig");
    load_tsconfig(repo.path(), &file, ".")
}

#[test]
fn tsconfig_accepts_jsonc_without_changing_quoted_aliases() {
    let config = tsconfig(
        r#"/* Leading comment on two lines.
   A bare * or / does not end it. */{
  "compilerOptions": {
    "baseUrl": "./src",// Paths are relative to this base.
    "paths": {/* Keep a comment next to a token. */
      "@models/*": ["types/*",],
      "registry://pkg/*slot*/,} \"quoted // literal\" \\edge": ["registry/index.ts",],
    },
  },
}// final line comment"#,
    )
    .expect("read JSONC configuration");
    assert!(config.has_base_url);
    assert_eq!(config.base_dir, "src");
    let paths: BTreeMap<_, _> = config.paths.into_iter().collect();
    assert_eq!(
        paths,
        BTreeMap::from([
            ("@models/*".into(), vec!["src/types/*".into()]),
            (
                r#"registry://pkg/*slot*/,} "quoted // literal" \edge"#.into(),
                vec!["src/registry/index.ts".into()],
            ),
        ])
    );
}

#[test]
fn tsconfig_accepts_a_line_comment_before_the_first_token() {
    let config = tsconfig(
        r#"// Shared TypeScript options
{"compilerOptions": {"baseUrl": "./src"}}"#,
    )
    .expect("read JSONC configuration");
    assert_eq!(config.base_dir, "src");
}

#[test]
fn tsconfig_ignores_an_incomplete_file_without_panicking() {
    for text in [
        r#"{"compilerOptions":{"paths":{"x": ["./file",   "#,
        r#"{"compilerOptions": { /* unfinished *"#,
        r#"{"compilerOptions":{"baseUrl":"."}}/"#,
    ] {
        let config = tsconfig(text);
        assert!(config.is_none(), "incomplete JSONC produced {config:?}");
    }
}

#[test]
fn config_accepts_a_utf8_byte_order_mark_without_stripping_quoted_characters() {
    let config =
        tsconfig("\u{feff}{\"compilerOptions\":{\"paths\":{\"@a\u{feff}b\":[\"./target.ts\"]}}}")
            .expect("read a UTF-8 config with BOM");
    assert_eq!(
        config.paths,
        [("@a\u{feff}b".into(), vec!["target.ts".into()])]
    );
}

#[test]
fn a_line_comment_stops_at_each_typescript_line_terminator() {
    for end in ["\r", "\r\n", "\n", "\u{2028}", "\u{2029}"] {
        let text = format!(
            "{{// defaults{end}\"compilerOptions\":{{\"baseUrl\":\"./lib\",// end{end}}}}}"
        );
        let config = tsconfig(&text).unwrap_or_else(|| panic!("lost options after {end:?}"));
        assert_eq!(config.base_dir, "lib");
    }
}

#[test]
fn comments_cannot_join_tokens_or_hide_an_unterminated_block() {
    for text in [
        r#"{"compilerOptions":{"baseUrl":"src","strict":tr/* split */ue}}"#,
        r#"{"compilerOptions":{"baseUrl":"src"}} /* unfinished"#,
    ] {
        assert!(tsconfig(text).is_none());
    }
}

#[test]
fn config_accepts_typescript_whitespace_around_tokens() {
    let text = "{\u{200b}\"compilerOptions\": {\"baseUrl\": \"./data\", \u{a0}}}";
    assert_eq!(tsconfig(text).expect("read spaced config").base_dir, "data");
}

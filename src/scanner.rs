use std::path::PathBuf;

use ignore::WalkBuilder;

use crate::config::AnalysisConfig;
use crate::domain::model::Language;
use crate::error::{ArchLensError, Result};
pub use crate::paths::{build_glob_set, normalize_rel_path};

/// A discovered source file ready for parsing.
#[derive(Debug, Clone)]
pub struct ScannedFile {
    pub abs_path: PathBuf,
    /// Normalized forward-slash path relative to analysis root.
    pub rel_path: String,
    pub language: Language,
}

/// Walk `config.root` respecting `.gitignore`, exclude patterns, and language filters.
pub fn scan_repository(config: &AnalysisConfig) -> Result<Vec<ScannedFile>> {
    scan_repository_with(config, Language::from_extension)
}

pub(crate) fn scan_repository_with(
    config: &AnalysisConfig,
    detect_language: impl Fn(&str) -> Option<Language>,
) -> Result<Vec<ScannedFile>> {
    if !config.root.is_dir() {
        return Err(ArchLensError::InvalidRoot(config.root.clone()));
    }

    let exclude_set = build_glob_set(&config.exclude)?;
    // Only prune patterns that cover every descendant. A file glob can also
    // match a directory name without excluding the files below that directory.
    let subtree_patterns: Vec<_> = config
        .exclude
        .iter()
        .filter(|pattern| pattern.ends_with("/**"))
        .cloned()
        .collect();
    let subtrees = build_glob_set(&subtree_patterns)?;
    let root = config.root.clone();
    let mut files = Vec::new();

    let walker = WalkBuilder::new(&config.root)
        .standard_filters(true)
        .hidden(true)
        .filter_entry(move |entry| {
            if !entry.file_type().is_some_and(|ty| ty.is_dir()) {
                return true;
            }
            let mut dir = normalize_rel_path(&root, entry.path());
            dir.push('/');
            !subtrees.is_match(dir)
        })
        .build();

    for entry_result in walker {
        let entry = entry_result?;

        if !entry.file_type().is_some_and(|ft| ft.is_file()) {
            continue;
        }
        let path = entry.path();

        let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
            continue;
        };
        let Some(language) = detect_language(ext) else {
            continue;
        };

        if !config.languages.is_empty() && !config.languages.contains(&language) {
            continue;
        }

        let rel_path = normalize_rel_path(&config.root, path);
        if exclude_set.is_match(&rel_path) {
            continue;
        }

        if !config.include_tests && is_test_path(&rel_path, language) {
            continue;
        }

        files.push(ScannedFile {
            abs_path: path.to_path_buf(),
            rel_path,
            language,
        });
    }

    files.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));
    Ok(files)
}

/// Read and parse independent sources in parallel, consuming results in scan order.
/// Each worker can queue only one result, including when a large file stalls the caller.
pub(crate) fn process_sources<T: Send>(
    files: &[ScannedFile],
    parse: impl Fn(&ScannedFile, &str) -> Result<T> + Sync,
    mut consume: impl FnMut(&ScannedFile, T),
) -> Result<()> {
    // Trees can take many times the source size. Parse one file of 256 KiB or more at a time.
    const LARGE_SOURCE_BYTES: usize = 262_144;
    // Reserve 16 MiB of address space for nested syntax, committed only as needed.
    const WORKER_STACK_BYTES: usize = 16_777_216;
    let large_source = std::sync::Mutex::new(());
    let read = |file: &ScannedFile| {
        let source =
            std::fs::read_to_string(&file.abs_path).map_err(|source| ArchLensError::Io {
                path: file.abs_path.clone(),
                source,
            })?;
        let _permit = matches!(source.len(), LARGE_SOURCE_BYTES..)
            .then(|| large_source.lock().expect("large source parser panicked"));
        parse(file, &source)
    };
    let workers = std::thread::available_parallelism()
        .map_or(1, usize::from)
        .min(4)
        .min(files.len().div_ceil(32));
    if matches!(workers, 0 | 1) {
        for file in files {
            consume(file, read(file)?);
        }
        return Ok(());
    }

    std::thread::scope(|scope| {
        let read = &read;
        let mut streams = Vec::with_capacity(workers);
        for offset in 0..workers {
            let (send, receive) = std::sync::mpsc::sync_channel(1);
            let worker = std::thread::Builder::new()
                .stack_size(WORKER_STACK_BYTES)
                .spawn_scoped(scope, move || {
                    for file in files.iter().skip(offset).step_by(workers) {
                        if send.send(read(file)).is_err() {
                            break;
                        }
                    }
                });
            // Fall back to the caller for this slice if the OS cannot create a thread.
            streams.push(worker.ok().map(|_| receive));
        }
        for (file, stream) in files.iter().zip(streams.iter().cycle()) {
            let result = match stream {
                Some(stream) => stream
                    .recv()
                    .expect("source worker exited before sending a result"),
                None => read(file),
            };
            consume(file, result?);
        }
        Ok(())
    })
}

/// Heuristic check for dedicated test files and test directories across supported languages.
fn is_test_path(rel_path: &str, language: Language) -> bool {
    let (dir, file_name) = match rel_path.rsplit_once('/') {
        Some((dir, file_name)) => (Some(dir), file_name),
        None => (None, rel_path),
    };

    if let Some(dir) = dir
        && dir.split('/').any(is_test_dir_segment)
    {
        return true;
    }

    is_test_file_name(file_name, language)
}

fn is_test_dir_segment(seg: &str) -> bool {
    [
        "tests",
        "test",
        "__tests__",
        "__mocks__",
        "e2e",
        "fixtures",
        "benches",
        "loadtests",
        "storybook",
    ]
    .iter()
    .any(|&candidate| seg.eq_ignore_ascii_case(candidate))
}

fn is_test_file_name(file_name: &str, language: Language) -> bool {
    const EXACT: &[&str] = &[
        "tests.rs",
        "test_support.rs",
        "test_utils.rs",
        "conftest.py",
    ];
    const SUFFIXES: &[&str] = &["_tests.rs", "_test.rs", "_test.go", "_test.py"];

    if matches!(language, Language::JavaScript | Language::TypeScript)
        && let Some((stem, _)) = file_name.rsplit_once('.')
        && [".test", ".spec", ".stories"]
            .iter()
            .any(|suffix| ends_with_ignore_ascii_case(stem, suffix))
    {
        return true;
    }

    EXACT
        .iter()
        .any(|&candidate| file_name.eq_ignore_ascii_case(candidate))
        || starts_with_ignore_ascii_case(file_name, "test_")
        || SUFFIXES
            .iter()
            .any(|&suffix| ends_with_ignore_ascii_case(file_name, suffix))
}

fn starts_with_ignore_ascii_case(text: &str, prefix: &str) -> bool {
    text.len() >= prefix.len()
        && text.is_char_boundary(prefix.len())
        && text[..prefix.len()].eq_ignore_ascii_case(prefix)
}

fn ends_with_ignore_ascii_case(text: &str, suffix: &str) -> bool {
    let Some(start) = text.len().checked_sub(suffix.len()) else {
        return false;
    };
    text.is_char_boundary(start) && text[start..].eq_ignore_ascii_case(suffix)
}

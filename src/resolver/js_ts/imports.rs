use crate::language::js_ts_extensions;
use crate::paths::{join_posix, parent_dir, path_is_under};
use crate::resolver::index::{ProjectIndex, ResolveOutcome};

const NON_CODE_ASSET_EXTENSIONS: &[&str] = &[
    "css", "scss", "sass", "less", "styl", "pcss", "svg", "png", "jpg", "jpeg", "gif", "webp",
    "avif", "ico", "woff", "woff2", "ttf", "eot", "otf", "json", "yaml", "yml", "toml", "md",
    "mdx", "txt", "html", "wasm", "mp4", "webm", "mp3", "wav",
];

/// Fallback policy for an alias after project-configured paths have been tried.
pub enum AliasFallback {
    /// Repository-relative candidates. An alias without a matching file remains unresolved.
    Candidates(Vec<String>),
    /// An alias supplied outside the scanned source graph.
    Virtual,
}

/// Resolve an import with caller-supplied fallback alias candidates.
///
/// Matching TypeScript paths take precedence. Return `None` when the fallback
/// does not recognize an alias.
pub fn resolve_js_ts_import_with_aliases(
    index: &ProjectIndex,
    from_file: &str,
    raw_specifier: &str,
    alias_candidates: impl FnOnce(&ProjectIndex, &str, &str) -> Option<AliasFallback>,
) -> ResolveOutcome {
    let raw_specifier = raw_specifier.trim_start();
    let private_alias = raw_specifier.starts_with('#');
    let suffix_search_start = usize::from(private_alias);
    let clean = raw_specifier[suffix_search_start..]
        .find(['?', '#'])
        .map_or(raw_specifier, |index| {
            &raw_specifier[..suffix_search_start + index]
        })
        .trim_end();

    if clean.is_empty() || clean.starts_with("http://") || clean.starts_with("https://") {
        return ResolveOutcome::External(clean.to_string());
    }

    if !private_alias && is_non_code_asset(clean) {
        return ResolveOutcome::External(format!("asset:{clean}"));
    }

    // 1. Relative path (`./...` or `../...`)
    if clean.starts_with("./") || clean.starts_with("../") || clean == "." || clean == ".." {
        let dir = parent_dir(from_file);
        let candidate = join_posix(&dir, clean);
        if let Some(found) = try_resolve_file_candidate(index, &candidate) {
            return ResolveOutcome::Internal(found);
        }
        return ResolveOutcome::Unresolved(clean.to_string());
    }

    // 2. Nearest enclosing tsconfig `paths` and `baseUrl`
    let mut configured_alias = false;
    for tsconfig in &index.tsconfigs {
        if !path_is_under(from_file, &tsconfig.dir) {
            continue;
        }
        let mut matched_paths: Vec<(&str, &[String], &str)> = tsconfig
            .paths
            .iter()
            .filter_map(|(pattern, replacements)| {
                match_tsconfig_pattern(pattern, clean).map(|matched_wildcard| {
                    (pattern.as_str(), replacements.as_slice(), matched_wildcard)
                })
            })
            .collect();
        matched_paths.sort_by(|(pat_a, _, _), (pat_b, _, _)| {
            tsconfig_pattern_specificity(pat_b).cmp(&tsconfig_pattern_specificity(pat_a))
        });

        for (_, replacements, matched_wildcard) in matched_paths {
            configured_alias = true;
            for repl in replacements {
                let candidate = repl.replace('*', matched_wildcard);
                if let Some(found) = try_resolve_file_candidate(index, &candidate) {
                    return ResolveOutcome::Internal(found);
                }
            }
        }
        if !private_alias && tsconfig.has_base_url {
            let candidate = join_posix(&tsconfig.base_dir, clean);
            if let Some(found) = try_resolve_file_candidate(index, &candidate) {
                return ResolveOutcome::Internal(found);
            }
        }
        break;
    }

    match alias_candidates(index, from_file, clean) {
        Some(AliasFallback::Virtual) => return ResolveOutcome::External(String::new()),
        Some(AliasFallback::Candidates(candidates)) => {
            if is_non_code_asset(clean) {
                return ResolveOutcome::External(format!("asset:{clean}"));
            }
            for candidate in candidates {
                if let Some(found) = try_resolve_file_candidate(index, &candidate) {
                    return ResolveOutcome::Internal(found);
                }
            }
            return ResolveOutcome::Unresolved(clean.to_string());
        }
        None => {}
    }
    if private_alias {
        return if configured_alias {
            ResolveOutcome::Unresolved(clean.to_string())
        } else {
            ResolveOutcome::External(String::new())
        };
    }

    // Resolve monorepo workspace package imports (`@scope/pkg` or `@scope/pkg/subpath`)
    let pkg_name = extract_npm_package_name(clean);
    if let Some(pkg) = index.js_packages.get(pkg_name) {
        if let Some(entry) = index.js_package_exports.get(clean) {
            return entry
                .resolved
                .get_or_init(|| {
                    entry
                        .targets
                        .iter()
                        .find_map(|target| resolve_export_target(index, &pkg.dir, target))
                        .unwrap_or_else(|| ResolveOutcome::Unresolved(clean.to_string()))
                })
                .clone();
        }
        if let Some(subpath) = clean
            .strip_prefix(pkg_name)
            .and_then(|tail| tail.strip_prefix('/'))
        {
            for base in [
                join_posix(&pkg.dir, subpath),
                join_posix(&join_posix(&pkg.dir, "src"), subpath),
            ] {
                if let Some(found) = try_resolve_file_candidate(index, &base) {
                    return ResolveOutcome::Internal(found);
                }
            }
        }
        for entry in &pkg.entry_candidates {
            let candidate = join_posix(&pkg.dir, entry);
            if let Some(found) = try_resolve_file_candidate(index, &candidate) {
                return ResolveOutcome::Internal(found);
            }
        }
    }

    ResolveOutcome::External(pkg_name.to_string())
}

fn resolve_export_target(index: &ProjectIndex, dir: &str, target: &str) -> Option<ResolveOutcome> {
    let path = target.strip_prefix("./")?;
    if path
        .split('/')
        .any(|part| matches!(part, ".." | "node_modules"))
    {
        return None;
    }
    let candidate = join_posix(dir, path);
    if is_non_code_asset(path) {
        return Some(ResolveOutcome::External(format!("asset:{candidate}")));
    }
    try_resolve_file_candidate(index, &candidate)
        .or_else(|| {
            // A clean checkout may only contain the sources mirrored by dist.
            let source = path.strip_prefix("dist/")?;
            try_resolve_file_candidate(index, &join_posix(dir, &format!("src/{source}")))
        })
        .map(ResolveOutcome::Internal)
}

fn try_resolve_file_candidate(index: &ProjectIndex, candidate: &str) -> Option<String> {
    if index.known_files.contains(candidate) {
        return Some(candidate.to_string());
    }

    if let Some((stem, ext)) = candidate.rsplit_once('.') {
        let replacements: &[&str] = match ext {
            "js" => &["ts", "tsx", "mts", "vue", "d.ts"],
            "jsx" => &["tsx", "ts", "d.ts"],
            "mjs" => &["mts", "ts", "d.mts"],
            "cjs" => &["cts", "ts", "d.cts"],
            "ts" | "tsx" => &["d.ts"],
            "mts" => &["d.mts"],
            "cts" => &["d.cts"],
            _ => &[],
        };
        for repl in replacements {
            let alt = format!("{stem}.{repl}");
            if index.known_files.contains(&alt) {
                return Some(alt);
            }
        }
    }

    resolve_with_extension(index, candidate)
        .or_else(|| resolve_with_extension(index, &join_posix(candidate, "index")))
}

fn resolve_with_extension(index: &ProjectIndex, stem: &str) -> Option<String> {
    // Keep implementation edges when a declaration exists alongside the source.
    js_ts_extensions()
        .chain(["d.ts"])
        .map(|ext| format!("{stem}.{ext}"))
        .find(|path| index.known_files.contains(path))
}

fn tsconfig_pattern_specificity(pattern: &str) -> (u8, usize, usize) {
    if let Some((prefix, suffix)) = pattern.split_once('*') {
        (0, prefix.len(), suffix.len())
    } else {
        (1, pattern.len(), 0)
    }
}

fn match_tsconfig_pattern<'a>(pattern: &str, specifier: &'a str) -> Option<&'a str> {
    if let Some((prefix, suffix)) = pattern.split_once('*') {
        if specifier.starts_with(prefix)
            && specifier.ends_with(suffix)
            && specifier.len() >= prefix.len() + suffix.len()
        {
            return Some(&specifier[prefix.len()..specifier.len() - suffix.len()]);
        }
        None
    } else if pattern == specifier {
        Some("")
    } else {
        None
    }
}

fn extract_npm_package_name(specifier: &str) -> &str {
    if specifier.starts_with('@') {
        let mut parts = specifier.splitn(3, '/');
        if let (Some(scope), Some(name)) = (parts.next(), parts.next()) {
            let len = scope.len() + 1 + name.len();
            return &specifier[..len];
        }
    }
    specifier.split('/').next().unwrap_or(specifier)
}

fn is_non_code_asset(specifier: &str) -> bool {
    let Some((_, ext)) = specifier.rsplit_once('.') else {
        return false;
    };
    if ext.contains('/') {
        return false;
    }
    NON_CODE_ASSET_EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str())
}

mod history;

use std::collections::{HashMap, HashSet};
use std::path::Path;

use crate::domain::metrics::round4;
pub use crate::domain::model::{GitAnalysis, TemporalCoupling};

use crate::domain::model::{FileContributors, FileGitMetrics, FileGraph};
use crate::git::history::{HistoryLog, HistoryRecord};

const MAX_FILES_PER_COCHANGE_COMMIT: usize = 25;
const MIN_COCHANGE_COMMITS: usize = 3;
const MIN_TEMPORAL_COUPLING_STRENGTH: f64 = 0.35;
const MAX_TEMPORAL_COUPLINGS: usize = 80;

struct FileAccumulator {
    commits: usize,
    lines_added: usize,
    lines_deleted: usize,
    authors: HashMap<String, usize>,
    last_ts: u64,
}

/// Enrich `graph.files` with Git churn/hotspot/ownership metrics and return temporal couplings.
///
/// A successful Git read replaces any previous per-file metrics, including when
/// the selected window is empty. Returns `None` for no commits or unavailable Git.
pub fn analyze_git_history(
    root: &Path,
    graph: &mut FileGraph,
    lookback_days: u32,
    max_commits: usize,
) -> Option<GitAnalysis> {
    analyze_history(root, graph, lookback_days, max_commits).map(|history| history.summary)
}

pub(crate) struct History {
    pub summary: GitAnalysis,
    pub contributors: FileContributors,
}

pub(crate) fn analyze_history(
    root: &Path,
    graph: &mut FileGraph,
    lookback_days: u32,
    max_commits: usize,
) -> Option<History> {
    let history = HistoryLog::read(root, lookback_days, max_commits)?;
    let mut degree = vec![0usize; graph.files.len()];
    let mut file_index = HashMap::with_capacity(graph.files.len());
    for (idx, file) in graph.files.iter_mut().enumerate() {
        file.git = None;
        file_index.insert(file.path.as_str(), idx);
    }

    let mut static_pairs: HashSet<(usize, usize)> = HashSet::with_capacity(graph.edges.len());
    for e in &graph.edges {
        let from_idx = file_index.get(e.from.as_str()).copied();
        let to_idx = file_index.get(e.to.as_str()).copied();
        if let Some(fi) = from_idx {
            degree[fi] += 1;
        }
        if let Some(ti) = to_idx {
            degree[ti] += 1;
        }
        if let (Some(fi), Some(ti)) = (from_idx, to_idx) {
            static_pairs.insert(ordered_index_pair(fi, ti));
        }
    }

    let mut acc: HashMap<usize, FileAccumulator> = HashMap::new();
    let mut cochanges: HashMap<(usize, usize), usize> = HashMap::new();
    let mut commits_analyzed = 0usize;
    let mut latest_ts = 0u64;

    let mut cur_ts = 0u64;
    let mut cur_author = String::new();
    let mut cur_files: Vec<usize> = Vec::new();

    let flush_commit = |files: &mut Vec<usize>, cochanges: &mut HashMap<(usize, usize), usize>| {
        files.sort_unstable();
        files.dedup();
        if files.len() >= 2 && files.len() <= MAX_FILES_PER_COCHANGE_COMMIT {
            for i in 0..files.len() {
                for j in (i + 1)..files.len() {
                    *cochanges.entry((files[i], files[j])).or_insert(0) += 1;
                }
            }
        }
        files.clear();
    };

    for record in history.records() {
        let (path, added, deleted) = match record {
            HistoryRecord::Commit { timestamp, author } => {
                flush_commit(&mut cur_files, &mut cochanges);
                commits_analyzed += 1;
                cur_ts = timestamp;
                cur_author.clear();
                cur_author.push_str(author.trim());
                latest_ts = latest_ts.max(timestamp);
                continue;
            }
            HistoryRecord::File {
                path,
                added,
                deleted,
            } => (path, added, deleted),
        };

        let Some(&idx) = file_index.get(path.as_ref()) else {
            continue;
        };

        let entry = acc.entry(idx).or_insert_with(|| FileAccumulator {
            commits: 0,
            lines_added: 0,
            lines_deleted: 0,
            authors: HashMap::new(),
            last_ts: 0,
        });
        entry.commits += 1;
        entry.lines_added += added;
        entry.lines_deleted += deleted;
        if let Some(count) = entry.authors.get_mut(cur_author.as_str()) {
            *count += 1;
        } else {
            entry.authors.insert(cur_author.clone(), 1);
        }
        if cur_ts > entry.last_ts {
            entry.last_ts = cur_ts;
        }
        cur_files.push(idx);
    }
    flush_commit(&mut cur_files, &mut cochanges);

    if commits_analyzed == 0 {
        return None;
    }

    let mut raw_hotspots: Vec<(usize, f64)> = Vec::new();
    let mut max_raw_hotspot = 0.0_f64;

    for (idx, file) in graph.files.iter().enumerate() {
        if let Some(a) = acc.get(&idx) {
            let deg = degree[idx];
            let structural = (file.loc as f64).ln_1p() * (1.0 + 0.15 * deg as f64);
            let raw = structural * (a.commits as f64).ln_1p();
            if raw > max_raw_hotspot {
                max_raw_hotspot = raw;
            }
            raw_hotspots.push((idx, raw));
        }
    }

    let hotspot_map: HashMap<usize, f64> = raw_hotspots
        .into_iter()
        .map(|(idx, raw)| {
            let norm = if max_raw_hotspot > 0.0 {
                round4(raw / max_raw_hotspot)
            } else {
                0.0
            };
            (idx, norm)
        })
        .collect();

    // Build temporal couplings before consuming the per-file counts.
    let mut temporal_couplings: Vec<TemporalCoupling> = cochanges
        .into_iter()
        .filter_map(|((idx_a, idx_b), shared)| {
            if shared < MIN_COCHANGE_COMMITS {
                return None;
            }
            let (idx_a, idx_b) = if graph.files[idx_a].path <= graph.files[idx_b].path {
                (idx_a, idx_b)
            } else {
                (idx_b, idx_a)
            };
            let commits_a = acc.get(&idx_a)?.commits;
            let commits_b = acc.get(&idx_b)?.commits;
            let strength = (2.0 * shared as f64) / (commits_a + commits_b) as f64;
            if strength < MIN_TEMPORAL_COUPLING_STRENGTH {
                return None;
            }
            let node_a = &graph.files[idx_a];
            let node_b = &graph.files[idx_b];
            let has_static_edge = static_pairs.contains(&ordered_index_pair(idx_a, idx_b));
            let cross_module = node_a.module_id != node_b.module_id;

            Some(TemporalCoupling {
                file_a: node_a.path.clone(),
                file_b: node_b.path.clone(),
                module_a: node_a.module_id.clone(),
                module_b: node_b.module_id.clone(),
                shared_commits: shared,
                commits_a,
                commits_b,
                strength: round4(strength),
                has_static_edge,
                cross_module,
            })
        })
        .collect();

    // Prioritize hidden cross-module couplings first, then highest strength and shared count.
    temporal_couplings.sort_by(|a, b| {
        let a_hidden_cross = !a.has_static_edge && a.cross_module;
        let b_hidden_cross = !b.has_static_edge && b.cross_module;
        b_hidden_cross
            .cmp(&a_hidden_cross)
            .then_with(|| (!b.has_static_edge).cmp(&(!a.has_static_edge)))
            .then_with(|| b.strength.total_cmp(&a.strength))
            .then_with(|| b.shared_commits.cmp(&a.shared_commits))
            .then_with(|| a.file_a.cmp(&b.file_a))
            .then_with(|| a.file_b.cmp(&b.file_b))
    });
    temporal_couplings.truncate(MAX_TEMPORAL_COUPLINGS);

    let active_files = acc.len();
    let mut contributors = FileContributors::new();
    for (idx, file) in graph.files.iter_mut().enumerate() {
        if let Some(a) = acc.remove(&idx) {
            let (top_author, top_count) = a
                .authors
                .iter()
                .max_by(|(name_a, cnt_a), (name_b, cnt_b)| {
                    cnt_a.cmp(cnt_b).then_with(|| name_b.cmp(name_a))
                })
                .map_or_else(
                    || ("unknown".to_string(), 0usize),
                    |(name, &cnt)| (name.clone(), cnt),
                );
            let top_author_share = if a.commits > 0 {
                round4(top_count as f64 / a.commits as f64)
            } else {
                0.0
            };
            let days_since_last_change = latest_ts.saturating_sub(a.last_ts) / 86_400;

            file.git = Some(FileGitMetrics {
                commits: a.commits,
                lines_added: a.lines_added,
                lines_deleted: a.lines_deleted,
                authors: a.authors.len(),
                top_author_share,
                top_author,
                days_since_last_change,
                hotspot_score: hotspot_map.get(&idx).copied().unwrap_or(0.0),
            });
            // The file summary already covers every touch when one person made them all.
            if top_count != a.commits {
                contributors.insert(idx, a.authors);
            }
        }
    }

    Some(History {
        summary: GitAnalysis {
            lookback_days,
            commits_analyzed,
            active_files,
            temporal_couplings,
        },
        contributors,
    })
}

fn ordered_index_pair(a: usize, b: usize) -> (usize, usize) {
    if a <= b { (a, b) } else { (b, a) }
}

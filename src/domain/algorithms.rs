use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};

use petgraph::algo::kosaraju_scc;
use petgraph::graph::{DiGraph, EdgeIndex, NodeIndex};

use crate::domain::components::{Components, dependency_metrics};
use crate::domain::metrics::{CycleBreakEdge, DetailedFileEdge, MisplacedFile, round4};
use crate::domain::model::FileGraph;

/// Compute propagation cost (`0.0..=1.0`), Lakos ACD, and Lakos NCCD
/// from the exact transitive reachability of the directed graph.
pub fn compute_propagation_and_nccd(n: usize, edges: &[(usize, usize)]) -> (f64, f64, f64) {
    if edges.is_empty() {
        return dependency_metrics(n, n as f64);
    }
    // A single outgoing edge per vertex means every walk is a path,
    // possibly ending in a cycle. No component graph is needed.
    let mut nodes = vec![Successor::Counted(1); n];
    for &(from, to) in edges {
        if to < n
            && let Some(slot) = nodes.get_mut(from)
        {
            if matches!(slot, Successor::Next(_)) {
                drop(nodes);
                return Components::new(n, edges.iter().copied()).propagation_and_nccd();
            }
            *slot = Successor::Next(to);
        }
    }
    dependency_metrics(n, path_dependency(&mut nodes))
}

#[derive(Clone, Copy)]
enum Successor {
    Next(usize),
    Visiting(usize),
    Counted(usize),
}

fn path_dependency(nodes: &mut [Successor]) -> f64 {
    let mut total = 0.0;
    let mut path = Vec::new();
    for start in 0..nodes.len() {
        let mut current = start;
        let mut count = loop {
            match nodes[current] {
                Successor::Counted(size) => break size,
                Successor::Next(next) => {
                    nodes[current] = Successor::Visiting(path.len());
                    path.push(current);
                    current = next;
                }
                Successor::Visiting(entry) => {
                    // Every member reaches exactly the vertices in its cycle.
                    let size = path.len() - entry;
                    for member in path.drain(entry..) {
                        nodes[member] = Successor::Counted(size);
                    }
                    break size;
                }
            }
        };
        while let Some(node) = path.pop() {
            count += 1;
            nodes[node] = Successor::Counted(count);
        }
        total += count as f64;
    }
    total
}

struct SccInternalEdge<'a> {
    lu: usize,
    lv: usize,
    gu: usize,
    gv: usize,
    details: &'a [DetailedFileEdge],
}

/// Compute a minimal-weight set of edges whose removal breaks every cycle inside an SCC.
///
/// Prefers removing edges with the smallest file-edge weight while ensuring the returned set is
/// minimal (no redundant removals).
pub fn compute_cycle_break_edges(
    scc_members: &[usize],
    node_ids: &[String],
    agg_edges: &BTreeMap<(usize, usize), Vec<DetailedFileEdge>>,
) -> Vec<CycleBreakEdge> {
    if scc_members.len() < 2 {
        return Vec::new();
    }

    let local_idx: HashMap<usize, usize> = scc_members
        .iter()
        .enumerate()
        .map(|(li, &global)| (global, li))
        .collect();

    let mut internal: Vec<SccInternalEdge<'_>> = Vec::new();
    for (&(u, v), details) in agg_edges {
        if let (Some(&lu), Some(&lv)) = (local_idx.get(&u), local_idx.get(&v))
            && lu != lv
        {
            internal.push(SccInternalEdge {
                lu,
                lv,
                gu: u,
                gv: v,
                details: details.as_slice(),
            });
        }
    }

    compute_cycle_break_edges_inner(scc_members.len(), node_ids, &internal)
}

pub(crate) fn compute_cycle_break_edges_for_scc(
    scc_members: &[usize],
    node_ids: &[String],
    scc_edges: &[(usize, usize, &[DetailedFileEdge])],
) -> Vec<CycleBreakEdge> {
    if scc_members.len() < 2 {
        return Vec::new();
    }

    let local_idx: HashMap<usize, usize> = scc_members
        .iter()
        .enumerate()
        .map(|(li, &global)| (global, li))
        .collect();

    let mut internal = Vec::with_capacity(scc_edges.len());
    for &(u, v, details) in scc_edges {
        if let (Some(&lu), Some(&lv)) = (local_idx.get(&u), local_idx.get(&v))
            && lu != lv
        {
            internal.push(SccInternalEdge {
                lu,
                lv,
                gu: u,
                gv: v,
                details,
            });
        }
    }

    compute_cycle_break_edges_inner(scc_members.len(), node_ids, &internal)
}

fn compute_cycle_break_edges_inner(
    k: usize,
    node_ids: &[String],
    internal: &[SccInternalEdge<'_>],
) -> Vec<CycleBreakEdge> {
    let mut g = DiGraph::<(), usize>::with_capacity(k, internal.len());
    let nodes: Vec<NodeIndex> = (0..k).map(|_| g.add_node(())).collect();
    let mut edge_ids: Vec<Option<EdgeIndex>> = internal
        .iter()
        .enumerate()
        .map(|(ei, edge)| Some(g.add_edge(nodes[edge.lu], nodes[edge.lv], ei)))
        .collect();

    let mut active: Vec<bool> = vec![true; internal.len()];
    let mut removed_indices: Vec<usize> = Vec::new();
    let mut scc_of = vec![0usize; k];
    let mut scc_sizes = vec![0usize; k];

    // Iteratively remove the cheapest edge that still lies inside a non-trivial SCC.
    loop {
        fill_local_scc_map(&g, &mut scc_of, &mut scc_sizes);

        let mut best_edge: Option<(usize, usize)> = None;
        for (ei, edge) in internal.iter().enumerate() {
            if !active[ei] {
                continue;
            }
            if scc_of[edge.lu] == scc_of[edge.lv] && scc_sizes[scc_of[edge.lu]] >= 2 {
                let weight = edge.details.len();
                let replace = match best_edge {
                    None => true,
                    Some((_, best_w)) => weight < best_w,
                };
                if replace {
                    best_edge = Some((ei, weight));
                }
            }
        }

        match best_edge {
            Some((ei, _)) => {
                active[ei] = false;
                removed_indices.push(ei);
                if let Some(eidx) = edge_ids[ei].take() {
                    g.remove_edge(eidx);
                    // `DiGraph::remove_edge` swap-removes the last edge into `eidx`.
                    if let Some(&moved_ei) = g.edge_weight(eidx) {
                        edge_ids[moved_ei] = Some(eidx);
                    }
                }
            }
            None => break,
        }
    }

    // Prune any removed edge that is no longer needed (keep set minimal, checking heaviest first).
    removed_indices.sort_by(|&a, &b| internal[b].details.len().cmp(&internal[a].details.len()));

    // The remaining active edges form a DAG; re-adding `(lu, lv)` creates a cycle iff `lu` is
    // reachable from `lv` in the current DAG.
    let mut adj: Vec<Vec<usize>> = vec![Vec::new(); k];
    for (ei, edge) in internal.iter().enumerate() {
        if active[ei] {
            adj[edge.lu].push(edge.lv);
        }
    }
    let mut visited = vec![0usize; k];
    let mut queue = VecDeque::with_capacity(k);
    let mut stamp = 0usize;

    let mut minimal_removed = Vec::new();
    for ei in removed_indices {
        let edge = &internal[ei];
        stamp += 1;
        if is_reachable(&adj, edge.lv, edge.lu, &mut visited, &mut queue, stamp) {
            minimal_removed.push(ei);
        } else {
            // Re-adding did not reintroduce a cycle — this cut was redundant.
            adj[edge.lu].push(edge.lv);
        }
    }

    let mut suggestions: Vec<CycleBreakEdge> = minimal_removed
        .into_iter()
        .map(|ei| {
            let edge = &internal[ei];
            CycleBreakEdge {
                from: node_ids[edge.gu].clone(),
                to: node_ids[edge.gv].clone(),
                weight: edge.details.len(),
                file_edges: edge.details.iter().take(10).cloned().collect(),
            }
        })
        .collect();

    suggestions.sort_by(|a, b| {
        a.weight
            .cmp(&b.weight)
            .then_with(|| a.from.cmp(&b.from))
            .then_with(|| a.to.cmp(&b.to))
    });
    suggestions
}

fn fill_local_scc_map(g: &DiGraph<(), usize>, scc_of: &mut [usize], scc_sizes: &mut [usize]) {
    let sccs = kosaraju_scc(g);
    scc_sizes.fill(0);
    for (cid, comp) in sccs.iter().enumerate() {
        scc_sizes[cid] = comp.len();
        for &n in comp {
            scc_of[n.index()] = cid;
        }
    }
}

fn is_reachable(
    adj: &[Vec<usize>],
    start: usize,
    target: usize,
    visited: &mut [usize],
    queue: &mut VecDeque<usize>,
    stamp: usize,
) -> bool {
    queue.clear();
    visited[start] = stamp;
    queue.push_back(start);
    while let Some(cur) = queue.pop_front() {
        if cur == target {
            return true;
        }
        for &next in &adj[cur] {
            if visited[next] != stamp {
                visited[next] = stamp;
                queue.push_back(next);
            }
        }
    }
    false
}

/// Run Louvain modularity clustering on the undirected file coupling graph and detect
/// files whose actual coupling belongs much more strongly to a different architectural module.
pub fn detect_louvain_and_misplaced(
    graph: &FileGraph,
) -> (HashMap<String, usize>, Vec<MisplacedFile>) {
    let n = graph.files.len();
    if n == 0 {
        return (HashMap::new(), Vec::new());
    }

    let path_to_idx: HashMap<&str, usize> = graph
        .files
        .iter()
        .enumerate()
        .map(|(i, f)| (f.path.as_str(), i))
        .collect();

    // Build undirected weighted adjacency list (weight = 1 + symbol count factor).
    let mut adj: Vec<HashMap<usize, f64>> = vec![HashMap::new(); n];
    let mut deg = vec![0.0_f64; n];
    let mut total_w = 0.0_f64;

    for e in &graph.edges {
        let (Some(&u), Some(&v)) = (
            path_to_idx.get(e.from.as_str()),
            path_to_idx.get(e.to.as_str()),
        ) else {
            continue;
        };
        if u == v {
            continue;
        }
        let w = 1.0 + (e.symbols.len().min(6) as f64) * 0.2;
        *adj[u].entry(v).or_insert(0.0) += w;
        *adj[v].entry(u).or_insert(0.0) += w;
        deg[u] += w;
        deg[v] += w;
        total_w += w;
    }

    let two_m = 2.0 * total_w;
    let mut comm: Vec<usize> = (0..n).collect();
    let mut sigma_tot: Vec<f64> = deg.clone();

    if two_m > 0.0 {
        let mut neigh_weights: HashMap<usize, f64> = HashMap::new();
        let mut candidates: Vec<(usize, f64)> = Vec::new();
        for _pass in 0..18 {
            let mut moved = false;
            for i in 0..n {
                if adj[i].is_empty() {
                    continue;
                }
                let cur_c = comm[i];
                let ki = deg[i];
                sigma_tot[cur_c] -= ki;

                neigh_weights.clear();
                for (&nb, &w) in &adj[i] {
                    *neigh_weights.entry(comm[nb]).or_insert(0.0) += w;
                }

                let mut best_c = cur_c;
                let mut best_gain = 0.0_f64;
                let k_i_in_cur = neigh_weights.get(&cur_c).copied().unwrap_or(0.0);
                let cur_score = k_i_in_cur - (sigma_tot[cur_c] * ki) / two_m;

                // Deterministic tie-breaking by community ID.
                candidates.clear();
                candidates.extend(neigh_weights.drain());
                candidates.sort_by_key(|&(c, _)| c);

                for &(cand_c, k_i_in) in &candidates {
                    if cand_c == cur_c {
                        continue;
                    }
                    let gain = (k_i_in - (sigma_tot[cand_c] * ki) / two_m) - cur_score;
                    if gain > best_gain + 1e-9 {
                        best_gain = gain;
                        best_c = cand_c;
                    }
                }

                comm[i] = best_c;
                sigma_tot[best_c] += ki;
                if best_c != cur_c {
                    moved = true;
                }
            }
            if !moved {
                break;
            }
        }
    }

    // Renumber communities deterministically by size (largest cluster = 0).
    let mut comm_sizes: HashMap<usize, usize> = HashMap::new();
    for &c in &comm {
        *comm_sizes.entry(c).or_insert(0) += 1;
    }
    let mut ranked_comms: Vec<(usize, usize)> = comm_sizes.into_iter().collect();
    ranked_comms.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let remap: HashMap<usize, usize> = ranked_comms
        .into_iter()
        .enumerate()
        .map(|(new_id, (old_id, _))| (old_id, new_id))
        .collect();

    let mut file_cluster = HashMap::with_capacity(n);
    for (i, f) in graph.files.iter().enumerate() {
        file_cluster.insert(f.path.clone(), remap[&comm[i]]);
    }

    // Identify files exhibiting module-level Feature Envy:
    // strong OUTGOING coupling to a single foreign module while NOT being a multi-consumer shared core.
    let mut misplaced = Vec::new();
    let mut module_file_counts: HashMap<&str, usize> = HashMap::new();
    for f in &graph.files {
        *module_file_counts.entry(f.module_id.as_str()).or_insert(0) += 1;
    }

    let mut outgoing_targets: Vec<HashSet<usize>> = vec![HashSet::new(); n];
    let mut incoming_modules: Vec<HashSet<&str>> = vec![HashSet::new(); n];
    for e in &graph.edges {
        if let (Some(&u), Some(&v)) = (
            path_to_idx.get(e.from.as_str()),
            path_to_idx.get(e.to.as_str()),
        ) && u != v
        {
            outgoing_targets[u].insert(v);
            let from_mod = graph.files[u].module_id.as_str();
            let to_mod = graph.files[v].module_id.as_str();
            if from_mod != to_mod {
                incoming_modules[v].insert(from_mod);
            }
        }
    }

    for (i, file) in graph.files.iter().enumerate() {
        let own_mod = file.module_id.as_str();
        // Skip single-file entrypoint/utility modules and multi-consumer shared cores.
        if module_file_counts.get(own_mod).copied().unwrap_or(0) <= 2
            || incoming_modules[i].len() >= 2
        {
            continue;
        }
        let mut by_mod: HashMap<&str, usize> = HashMap::new();
        for &nb in &outgoing_targets[i] {
            *by_mod
                .entry(graph.files[nb].module_id.as_str())
                .or_insert(0) += 1;
        }
        let internal = by_mod.get(own_mod).copied().unwrap_or(0);
        let total: usize = by_mod.values().sum();
        if total < 3 {
            continue;
        }

        if let Some((&top_mod, &top_cnt)) = by_mod
            .iter()
            .filter(|(m, _)| **m != own_mod)
            .max_by(|(ma, ca), (mb, cb)| ca.cmp(cb).then_with(|| mb.cmp(ma)))
            && top_cnt >= 3
            && top_cnt >= internal.saturating_mul(2).max(3)
        {
            let affinity = round4(top_cnt as f64 / total as f64);
            if affinity >= 0.60 {
                misplaced.push(MisplacedFile {
                    file: file.path.clone(),
                    current_module: own_mod.to_string(),
                    suggested_module: top_mod.to_string(),
                    internal_edges: internal,
                    suggested_module_edges: top_cnt,
                    affinity,
                });
            }
        }
    }

    misplaced.sort_by(|a, b| {
        b.suggested_module_edges
            .cmp(&a.suggested_module_edges)
            .then_with(|| b.affinity.total_cmp(&a.affinity))
            .then_with(|| a.file.cmp(&b.file))
    });
    misplaced.truncate(30);

    (file_cluster, misplaced)
}

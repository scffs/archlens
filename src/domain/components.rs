use petgraph::algo::kosaraju_scc;
use petgraph::graph::{DiGraph, NodeIndex};
use petgraph::visit::Reversed;

use super::metrics::{round3, round4};

pub(super) fn dependency_metrics(n: usize, ccd: f64) -> (f64, f64, f64) {
    if n == 0 {
        return (0.0, 0.0, 0.0);
    }
    let count = n as f64;
    (
        round4(ccd / (count * count)),
        round3(ccd / count),
        round3(ccd / balanced_binary_tree_ccd(n)),
    )
}

/// Strongly connected components in dependency-first order. All members of
/// a component reach the same nodes, including every member of that component.
pub(super) struct Components {
    pub members: Vec<Vec<NodeIndex>>,
    pub component_of: Vec<usize>,
    pub dependencies: Vec<Vec<usize>>,
}

impl Components {
    pub fn new(
        n: usize,
        edges: impl DoubleEndedIterator<Item = (usize, usize)> + ExactSizeIterator,
    ) -> Self {
        let mut graph = DiGraph::<(), ()>::with_capacity(n, edges.len());
        for _ in 0..n {
            graph.add_node(());
        }
        // Kosaraju's first pass uses an explicit stack. Visit the original
        // graph first and push neighbors in reverse order to retain DSM ties.
        for (u, v) in edges.rev() {
            if u < n && v < n && u != v {
                graph.add_edge(NodeIndex::new(u), NodeIndex::new(v), ());
            }
        }
        let mut members = kosaraju_scc(Reversed(&graph));
        members.reverse();
        let mut component_of = vec![0; n];
        for (id, nodes) in members.iter().enumerate() {
            for node in nodes {
                component_of[node.index()] = id;
            }
        }

        let mut dependencies = vec![Vec::new(); members.len()];
        for edge in graph.raw_edges() {
            let from = component_of[edge.source().index()];
            let to = component_of[edge.target().index()];
            if from != to {
                dependencies[from].push(to);
            }
        }
        for targets in &mut dependencies {
            targets.sort_unstable();
            targets.dedup();
        }
        Self {
            members,
            component_of,
            dependencies,
        }
    }

    pub fn propagation_and_nccd(&self) -> (f64, f64, f64) {
        dependency_metrics(self.component_of.len(), self.cumulative_dependency())
    }

    fn cumulative_dependency(&self) -> f64 {
        let n = self.members.len();
        let mut reachable = vec![0; n];
        if self
            .dependencies
            .iter()
            .all(|targets| matches!(targets.as_slice(), [] | [_]))
        {
            // A forest has no overlapping branches to track.
            for (id, targets) in self.dependencies.iter().enumerate() {
                reachable[id] =
                    self.members[id].len() + targets.first().map_or(0, |&target| reachable[target]);
            }
        } else {
            self.count_branching_dependencies(&mut reachable);
        }
        self.members
            .iter()
            .zip(reachable)
            .map(|(nodes, count)| nodes.len() as f64 * count as f64)
            .sum()
    }

    fn count_branching_dependencies(&self, reachable: &mut [usize]) {
        let n = self.members.len();
        let mut first: Vec<_> = (0..n).collect();
        let (order, position) = self.dependency_order();
        let mut prefixes: Vec<ReachablePrefix> = Vec::with_capacity(n);
        let mut visited = vec![usize::MAX; n];
        let mut stack = Vec::new();
        for (id, targets) in self.dependencies.iter().enumerate() {
            let weight = self.members[id].len();
            let mut count = weight;
            let pos = position[id];
            let mut prefix = ReachablePrefix {
                start: pos,
                end: pos,
                weight: 0,
            };
            if let Some((&last, others)) = targets.split_last() {
                // In dependency-first order an adjacent edge extends the
                // contiguous run of reachable components ending at this node.
                if id.abs_diff(last) == 1 {
                    first[id] = first[last];
                }
                // A sole dependency always supplies the complete answer.
                // Shortcuts into its contiguous run cannot add new nodes.
                if others
                    .first()
                    .is_none_or(|&earliest| earliest >= first[last])
                {
                    count += reachable[last];
                    prefix = prefixes[last];
                } else {
                    // Start with the lowest reachable component. All edges point
                    // to lower IDs, so no path through this prefix can leave it.
                    prefix = targets
                        .iter()
                        .map(|&i| prefixes[i])
                        .min_by_key(|p| (p.start, std::cmp::Reverse(p.end)))
                        .expect("at least two dependencies");
                    count += prefix.weight;
                    stack.push(id);
                    while let Some(node) = stack.pop() {
                        for &next in &self.dependencies[node] {
                            let index = position[next];
                            if index >= prefix.end && visited[index] != id {
                                visited[index] = id;
                                count += self.members[next].len();
                                stack.push(next);
                            }
                        }
                    }
                    // Newly joined branches can fill gaps for subsequent walks.
                    for (node, &stamp) in visited.iter().enumerate().skip(prefix.end) {
                        if stamp != id {
                            break;
                        }
                        prefix.weight += self.members[order[node]].len();
                        prefix.end = node + 1;
                    }
                }
            }
            if prefix.end == pos {
                prefix.end = pos + 1;
                prefix.weight = count;
            }
            prefixes.push(prefix);
            reachable[id] = count;
        }
    }

    /// Visit dependents first so separate subgraphs stay contiguous even when
    /// their source files are interleaved. Keep the report's DSM order intact.
    fn dependency_order(&self) -> (Vec<usize>, Vec<usize>) {
        let n = self.members.len();
        let mut order = Vec::with_capacity(n);
        let mut position = vec![usize::MAX; n];
        let mut stack = Vec::new();
        for start in (0..n).rev() {
            if position[start] != usize::MAX {
                continue;
            }
            stack.push((start, self.dependencies[start].iter()));
            while let Some((id, targets)) = stack.last_mut() {
                if let Some(&next) = targets.next_back() {
                    if position[next] == usize::MAX {
                        stack.push((next, self.dependencies[next].iter()));
                    }
                } else {
                    position[*id] = order.len();
                    order.push(*id);
                    stack.pop();
                }
            }
        }
        (order, position)
    }
}

/// A contiguous prefix of the sorted reachable SCCs, including its file count.
/// The interval is half-open and must start at the lowest reachable ID.
#[derive(Clone, Copy)]
struct ReachablePrefix {
    start: usize,
    end: usize,
    weight: usize,
}

/// Cumulative Component Dependency of a balanced binary tree with `n` nodes (Lakos reference).
fn balanced_binary_tree_ccd(n: usize) -> f64 {
    let mut remaining = n;
    let mut level = 0u32;
    let mut ccd = 0.0_f64;
    while remaining > 0 {
        let nodes_at_level = (1usize << level).min(remaining);
        // Each node at depth `level` has `level + 1` nodes on its path to the root (including self).
        ccd += (nodes_at_level as f64) * f64::from(level + 1);
        remaining -= nodes_at_level;
        level += 1;
    }
    ccd
}

use archlens::domain::algorithms::compute_propagation_and_nccd;

#[test]
fn propagation_includes_transitive_reachability_and_counts_each_node_once() {
    let edges = [
        (0, 1),
        (0, 2),
        (1, 3),
        (2, 3),
        (3, 1),
        (3, 4),
        (0, 1),
        (4, 4),
    ];

    // Reachability including self is [5, 3, 4, 3, 1, 1]. The balanced-tree reference is 14.
    assert_eq!(
        compute_propagation_and_nccd(6, &edges),
        (0.4722, 2.833, 1.214)
    );
}

#[test]
fn propagation_counts_disconnected_paths_entering_a_cycle_or_sharing_a_suffix() {
    // 0 and 4 enter the same two-node cycle from different sides.
    // 7 -> 6 -> 5 ends in a self-loop, while 3 has no edges.
    let edges = [
        (0, 1),
        (1, 2),
        (2, 1),
        (4, 2),
        (7, 6),
        (6, 5),
        (5, 5),
        (8, 7),
        (3, 8),
    ];

    // Including self, the reachable counts are [3, 2, 2, 1, 3, 1, 2, 3].
    assert_eq!(
        compute_propagation_and_nccd(8, &edges),
        (0.2656, 2.125, 0.81)
    );
}

#[test]
fn propagation_ignores_edges_with_unknown_endpoints() {
    let edges = [(0, 1), (3, 0), (0, 3)];

    assert_eq!(
        compute_propagation_and_nccd(3, &edges),
        (0.4444, 1.333, 0.8)
    );
}

#[test]
fn propagation_includes_self_in_small_and_edgeless_graphs() {
    assert_eq!(compute_propagation_and_nccd(0, &[]), (0.0, 0.0, 0.0));
    assert_eq!(compute_propagation_and_nccd(1, &[(0, 0)]), (1.0, 1.0, 1.0));
    assert_eq!(compute_propagation_and_nccd(3, &[]), (0.3333, 1.0, 0.6));
}

#[test]
fn every_four_node_graph_matches_independent_transitive_closure() {
    let pairs: Vec<_> = (0..4)
        .flat_map(|u| (0..4).map(move |v| (u, v)))
        .filter(|(u, v)| u != v)
        .collect();
    for mask in 0..(1 << pairs.len()) {
        let edges: Vec<_> = pairs
            .iter()
            .copied()
            .enumerate()
            .filter_map(|(bit, edge)| (mask & (1 << bit) != 0).then_some(edge))
            .collect();
        let mut paths = [[false; 4]; 4];
        for (i, row) in paths.iter_mut().enumerate() {
            row[i] = true;
        }
        for &(from, to) in &edges {
            paths[from][to] = true;
        }
        for via in 0..4 {
            for from in 0..4 {
                for to in 0..4 {
                    paths[from][to] |= paths[from][via] && paths[via][to];
                }
            }
        }
        let count = paths
            .into_iter()
            .flatten()
            .filter(|reachable| *reachable)
            .count() as f64;
        // A four-node balanced tree has path lengths 1, 2, 2 and 3.
        assert_eq!(
            compute_propagation_and_nccd(4, &edges),
            (count / 16.0, count / 4.0, count / 8.0),
            "{edges:?}"
        );
    }
}

#[test]
fn deep_chains_and_cycles_keep_self_reachability_without_quadratic_storage() {
    let n = 100_000;
    let mut edges: Vec<_> = (1..n).map(|node| (node - 1, node)).collect();
    let (cost, acd, _) = compute_propagation_and_nccd(n, &edges);
    assert_eq!((cost, acd), (0.5, 50_000.5));

    edges.push((n - 1, 0));
    let (cost, acd, _) = compute_propagation_and_nccd(n, &edges);
    assert_eq!((cost, acd), (1.0, 100_000.0));
}

#[test]
fn repeated_joins_count_each_shared_component_once() {
    // Each diamond branches into two incomparable components that rejoin.
    // Replace each component with a two-file cycle to check the weights too.
    let diamonds = 10_000;
    let components = 3 * diamonds + 1;
    let n = 2 * components;
    let mut edges = Vec::new();
    for i in (0..n).step_by(2) {
        edges.extend([(i, i + 1), (i + 1, i)]);
    }
    for i in (0..n - 2).step_by(6) {
        edges.extend([(i, i + 2), (i, i + 4), (i + 2, i + 6), (i + 4, i + 6)]);
    }

    // Compared with a chain, exactly one pair per diamond is unreachable.
    let pairs = components * (components + 1) / 2 - diamonds;
    let expected = 4.0 * pairs as f64 / n as f64;
    let (_, acd, _) = compute_propagation_and_nccd(n, &edges);
    assert!((acd - expected).abs() <= 0.0005);
}

#[test]
fn shared_dependencies_do_not_include_an_unreachable_sibling() {
    // One entry point reaches three siblings. The other reaches only two,
    // including one available through both a direct and an indirect edge.
    for sibling in [0, 1] {
        let edges = [
            (3, 2),
            (3, sibling),
            (4, 3),
            (4, sibling),
            (5, 0),
            (5, 1),
            (5, 2),
        ];
        // Reachable counts are 1, 1, 1, 3, 4, 4. A six-node balanced tree has CCD 14.
        assert_eq!(
            compute_propagation_and_nccd(6, &edges),
            (0.3889, 2.333, 1.0),
            "{edges:?}"
        );
    }
}

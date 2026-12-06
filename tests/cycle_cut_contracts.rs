use std::collections::BTreeMap;

use archlens::ImportKind;
use archlens::domain::algorithms::compute_cycle_break_edges;
use archlens::domain::metrics::DetailedFileEdge;
use petgraph::algo::is_cyclic_directed;
use petgraph::graph::DiGraph;
use petgraph::graphmap::DiGraphMap;

#[test]
fn cycle_cut_suggestions_remove_the_shared_edge_and_prune_redundant_cuts() {
    let names = ["api", "booking", "cache", "database"].map(str::to_owned);
    // Both cycles share api -> booking. The cheaper booking -> cache edge
    // breaks only the first cycle, so it must be restored after cutting the shared edge.
    let weights = [
        ((0, 1), 2),
        ((1, 2), 1),
        ((2, 0), 4),
        ((1, 3), 3),
        ((3, 0), 4),
    ];
    let edges = dependency_edges(&names, &weights);

    let original = DiGraph::<(), (), usize>::from_edges(edges.keys().copied());
    assert!(is_cyclic_directed(&original));
    let suggestions = compute_cycle_break_edges(&[0, 1, 2, 3], &names, &edges);
    assert_eq!(suggestions.len(), 1);
    let cut = &suggestions[0];
    assert_eq!(
        (cut.from.as_str(), cut.to.as_str(), cut.weight),
        ("api", "booking", 2)
    );
    let mut reported_pairs: Vec<_> = cut
        .file_edges
        .iter()
        .map(|edge| (edge.from.as_str(), edge.to.as_str()))
        .collect();
    reported_pairs.sort_unstable();
    assert_eq!(
        reported_pairs,
        [
            ("api/source_1.rs", "booking/target_1.rs"),
            ("api/source_2.rs", "booking/target_2.rs"),
        ],
    );

    let remaining = DiGraph::<(), (), usize>::from_edges(
        edges
            .keys()
            .copied()
            .filter(|&(from, to)| names[from] != cut.from || names[to] != cut.to),
    );
    assert!(!is_cyclic_directed(&remaining));
}

#[test]
fn cycle_cut_prefers_the_cheapest_link_in_a_single_cycle() {
    let names = ["api", "booking", "cache"].map(str::to_owned);
    let edges = dependency_edges(&names, &[((0, 1), 4), ((1, 2), 1), ((2, 0), 3)]);

    let suggestions = compute_cycle_break_edges(&[0, 1, 2], &names, &edges);
    assert_eq!(suggestions.len(), 1);
    let cut = &suggestions[0];
    assert_eq!(
        (cut.from.as_str(), cut.to.as_str(), cut.weight),
        ("booking", "cache", 1)
    );
}

type OverlapCase<'a> = (&'a str, &'a [((usize, usize), usize)], usize);

#[test]
fn cycle_cuts_keep_the_total_cost_of_overlapping_cycles_low() {
    let names = ["api", "booking", "cache"].map(str::to_owned);
    let cases: &[OverlapCase<'_>] = &[
        (
            "one shared dependency breaks both cycles",
            &[((0, 1), 3), ((1, 0), 3), ((1, 2), 3), ((2, 0), 3)],
            3,
        ),
        (
            "two cuts are enough even with a cheaper alternative link",
            &[
                ((0, 1), 2),
                ((1, 0), 1),
                ((1, 2), 6),
                ((2, 0), 2),
                ((2, 1), 5),
            ],
            7,
        ),
    ];

    for &(case, weights, expected_cost) in cases {
        let edges = dependency_edges(&names, weights);
        let cuts = compute_cycle_break_edges(&[0, 1, 2], &names, &edges);
        let mut remaining = DiGraphMap::<&str, usize>::from_edges(
            weights
                .iter()
                .map(|&((from, to), weight)| (names[from].as_str(), names[to].as_str(), weight)),
        );
        assert!(is_cyclic_directed(&remaining), "{case}");
        let mut cost = 0;
        for cut in &cuts {
            cost += remaining
                .remove_edge(cut.from.as_str(), cut.to.as_str())
                .expect("each suggestion removes a distinct dependency");
        }
        assert!(!is_cyclic_directed(&remaining), "{case}");
        assert_eq!(cost, expected_cost, "{case}");
    }
}

#[test]
fn cycle_cuts_break_multi_cycle_scc_minimally_and_deterministically() {
    let names = ["a", "b", "c", "d", "e"].map(str::to_owned);
    let weights = [
        ((0, 1), 2),
        ((1, 2), 1),
        ((2, 0), 3),
        ((1, 3), 2),
        ((3, 4), 1),
        ((4, 1), 4),
        ((2, 3), 2),
        ((4, 0), 1),
        ((3, 2), 3),
    ];
    let edges = dependency_edges(&names, &weights);

    let cuts = compute_cycle_break_edges(&[0, 1, 2, 3, 4], &names, &edges);
    assert_eq!(
        cuts.iter()
            .map(|c| (c.from.as_str(), c.to.as_str(), c.weight))
            .collect::<Vec<_>>(),
        compute_cycle_break_edges(&[0, 1, 2, 3, 4], &names, &edges)
            .iter()
            .map(|c| (c.from.as_str(), c.to.as_str(), c.weight))
            .collect::<Vec<_>>(),
        "repeated runs must produce identical deterministic cuts"
    );

    let mut remaining = DiGraphMap::<&str, usize>::from_edges(
        weights
            .iter()
            .map(|&((from, to), weight)| (names[from].as_str(), names[to].as_str(), weight)),
    );
    assert!(is_cyclic_directed(&remaining));
    for cut in &cuts {
        remaining
            .remove_edge(cut.from.as_str(), cut.to.as_str())
            .expect("each cut must exist in graph");
    }
    assert!(!is_cyclic_directed(&remaining));

    // Verify minimality: restoring any single cut must reintroduce a cycle.
    for cut in &cuts {
        let mut restored = remaining.clone();
        restored.add_edge(cut.from.as_str(), cut.to.as_str(), cut.weight);
        assert!(
            is_cyclic_directed(&restored),
            "cut {} -> {} should not be redundant",
            cut.from,
            cut.to
        );
    }
}

fn dependency_edges(
    names: &[String],
    weights: &[((usize, usize), usize)],
) -> BTreeMap<(usize, usize), Vec<DetailedFileEdge>> {
    weights
        .iter()
        .copied()
        .map(|((from, to), weight)| {
            let details = (1..=weight)
                .map(|index| DetailedFileEdge {
                    from: format!("{}/source_{index}.rs", names[from]),
                    to: format!("{}/target_{index}.rs", names[to]),
                    line: 1,
                    lines: vec![1],
                    symbols: Vec::new(),
                    kind: ImportKind::Import,
                    is_dip: false,
                })
                .collect();
            ((from, to), details)
        })
        .collect()
}

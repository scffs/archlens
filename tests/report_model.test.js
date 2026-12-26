import { expect, test } from 'bun:test';

// The HTML embeds this script without module exports. Expose its existing API for Bun.
Bun.plugin({
  name: 'load the report model',
  setup(build) {
    build.onLoad({ filter: /[/]report[/]assets[/]model[.]js$/ }, async ({ path }) => ({
      contents: await Bun.file(path).text() + '\nexport default ArchModel;',
      loader: 'js',
    }));
  },
});
const { default: model } = await import('../src/report/assets/model.js');

function sourceFile(filePath, moduleId = filePath) {
  return { path: filePath, module_id: moduleId, language: 'javascript' };
}

test('file edges with an arrow in a path retain separate cuts and rule violations', () => {
  const first = { from: 'a.js', to: 'b.js→c.js' };
  const second = { from: 'a.js→b.js', to: 'c.js' };
  const report = {
    file_graph: {
      files: [first.from, first.to, second.from, second.to].map(file => sourceFile(file)),
      edges: [first, second],
    },
    rule_violations: [{ from_file: first.from, to_file: first.to }],
  };

  const before = model.buildHierarchy(report);
  const cutEdges = new Set([before.fileEdges[0].key]);
  const after = model.buildHierarchy(report, { cutEdges });

  expect(after.fileEdges[0].isCut).toBe(true);
  expect(after.fileEdges[0].isRuleViolation).toBe(true);
  expect(after.fileEdges[1].isCut).toBe(false);
  expect(after.fileEdges[1].isRuleViolation).toBe(false);
});

test('visible edges with an arrow in a module ID stay distinct', () => {
  const report = {
    file_graph: {
      files: [
        sourceFile('from-a.js', 'a'),
        sourceFile('to-bc.js', 'b→mod:c'),
        sourceFile('from-ab.js', 'a→mod:b'),
        sourceFile('to-c.js', 'c'),
      ],
      edges: [
        { from: 'from-a.js', to: 'to-bc.js' },
        { from: 'from-ab.js', to: 'to-c.js' },
      ],
    },
  };

  const hierarchy = model.buildHierarchy(report);
  const graph = model.projectCompoundGraph(hierarchy, { expandedIds: new Set(), report });

  expect(graph.edges.length).toBe(2);
  expect(graph.edges[0].weight).toBe(1);
  expect(graph.edges[1].weight).toBe(1);
});

test('focus follows active dependencies in each direction and keeps the shortest hop', () => {
  const edges = [
    { from: 'a', to: 'b' },
    { from: 'b', to: 'c' },
    { from: 'c', to: 'a' },
    { from: 'b', to: 'd' },
    { from: 'a', to: 'cut', isAllCut: true },
    { from: 'temporal', to: 'a', isTemporal: true },
  ];
  expect([...model.computeBlastRadius(edges, 'a', 1, 'downstream').keys()]).toEqual(['a', 'b']);
  expect([...model.computeBlastRadius(edges, 'a', 1, 'upstream').keys()]).toEqual(['a', 'c']);
  expect(model.computeBlastRadius(edges, 'a')).toEqual(new Map([
    ['a', { hop: 0, dir: 'self' }],
    ['b', { hop: 1, dir: 'both' }],
    ['c', { hop: 1, dir: 'both' }],
    ['d', { hop: 2, dir: 'downstream' }],
  ]));
});

test('Path Finder finds the shortest route beyond the old depth and breadth limits', () => {
  const ids = Array.from({ length: 20 }, (_, i) => String(i));
  const links = ids.slice(1).map((to, i) => ({ from: ids[i], to }));
  const deadEnds = Array.from({ length: 4100 }, (_, i) => ({ from: '0', to: 'dead' + i }));
  expect(model.findPaths([...deadEnds, ...links], '0', '19')).toEqual([ids]);
  expect(model.findPaths(links, '19', '0')).toEqual([]);
});

test('Path Finder orders distinct simple paths and ignores cut and temporal links', () => {
  const edges = [
    { from: 'a', to: 'd', isAllCut: true },
    { from: 'a', to: 'd', isTemporal: true },
    ...['ab', 'ab', 'ac', 'ba', 'bc', 'cd', 'bd'].map(([from, to]) => ({ from, to })),
  ];
  const paths = [['a', 'b', 'd'], ['a', 'c', 'd'], ['a', 'b', 'c', 'd']];
  expect(model.findPaths(edges, 'a', 'd')).toEqual(paths);
  expect(model.findPaths(edges, 'a', 'd', 1)).toEqual(paths.slice(0, 1));
  expect(model.findPaths(edges, 'a', 'd', 0)).toEqual([]);
  expect(model.findPaths(edges, 'a', 'a')).toEqual([]);
});

test('an explicitly zero Main Sequence band is used in the projected graph', () => {
  const target = sourceFile('core.js');
  target.symbols = { abstract_declarations: 3, concrete_declarations: 1 };
  const report = {
    main_sequence_band: 0,
    file_graph: {
      files: [sourceFile('entry.js'), target],
      edges: [{ from: 'entry.js', to: target.path }],
    },
  };

  const hierarchy = model.buildHierarchy(report);
  const graph = model.projectCompoundGraph(hierarchy, { expandedIds: new Set(), report });
  const core = graph.nodes.find(node => node.id === 'mod:core.js');

  expect(core.metrics.distance).toBe(0.25);
  expect(core.metrics.zone).toBe('zone_of_pain');
});

test('an explicitly zero SDP tolerance is used in both report graph and simulation', () => {
  const edges = [
    { from: 'source', to: 'target' },
    { from: 'source', to: 'source-dependency' },
    { from: 'source-caller', to: 'source' },
    { from: 'target-caller', to: 'target' },
    ...Array.from({ length: 5 }, (_, i) => ({ from: 'target', to: 'target-dependency-' + i })),
  ];
  const paths = new Set(edges.flatMap(edge => [edge.from, edge.to]));
  const report = {
    sdp_tolerance: 0,
    file_graph: { files: [...paths].map(file => sourceFile(file)), edges },
  };

  const hierarchy = model.buildHierarchy(report);
  const graph = model.projectCompoundGraph(hierarchy, { expandedIds: new Set(), report });
  const edge = graph.edges.find(edge => edge.from === 'mod:source' && edge.to === 'mod:target');

  expect(hierarchy.moduleMetrics.sdpCount).toBe(1);
  expect(edge.isSdpViolation).toBe(true);
});

test('the Main Sequence band includes the displayed four-decimal distance', () => {
  const node = { abstractCount: 0, concreteCount: 1, hotspot: 0.35 };
  expect(model.nodeMetrics(node, 3, 7, 0.3)).toMatchObject({
    distance: 0.3, zone: 'main_sequence', activePain: false,
  });
  expect(model.nodeMetrics({ ...node, abstractCount: 2 }, 2, 1, 0)).toMatchObject({
    abstractness: 0.6667, instability: 0.3333, distance: 0, zone: 'main_sequence',
  });
});

test('both SDP calculations compare the rounded instability delta with the tolerance', () => {
  const files = ['a', 'b', 'c', 'd', 'e'].map(id => sourceFile(id));
  const edges = [
    ...['b', 'c', 'd'].map(to => ({ from: 'a', to })),
    ...['a', 'c', 'd', 'e'].map(to => ({ from: 'b', to })),
  ];
  for (const [tolerance, expected] of [[0.0499, true], [0.05, false], [0.0501, false]]) {
    const report = { sdp_tolerance: tolerance, file_graph: { files, edges } };
    const hierarchy = model.buildHierarchy(report);
    const graph = model.projectCompoundGraph(hierarchy, { expandedIds: new Set(), report });
    const edge = graph.edges.find(edge => edge.from === 'mod:a' && edge.to === 'mod:b');
    expect(edge.isSdpViolation).toBe(expected);
    expect(hierarchy.moduleMetrics.sdpCount).toBe(expected ? 1 : 0);
  }
});

test('cycles and propagation measure the same directed graph', () => {
  const ids = ['a', 'b', 'c'];
  const edges = [
    { from: 'a', to: 'b' },
    { from: 'a', to: 'b' },
    { from: 'b', to: 'a' },
    { from: 'c', to: 'c' },
    { from: 'c', to: 'unknown' },
    { from: 'unknown', to: 'a' },
  ];

  const { inCycle } = model.computeTarjanScc(ids, edges);
  expect([...inCycle].sort()).toEqual(['a', 'b']);
  expect(model.computePropagationCost(ids, edges)).toBe(5 / 9);
});

test('deep dependency chains and cycles work without recursive traversal', () => {
  const size = 20000;
  const ids = Array.from({ length: size }, (_, i) => String(i));
  const edges = ids.slice(1).map((to, i) => ({ from: ids[i], to }));
  const chain = model.computeTarjanScc(ids, edges);
  expect(chain.inCycle.size).toBe(0);
  expect(model.computePropagationCost(ids, edges)).toBe((size + 1) / (2 * size));

  edges.push({ from: ids.at(-1), to: ids[0] });
  const loop = model.computeTarjanScc(ids, edges);
  expect(loop.cycles).toHaveLength(1);
  expect(loop.inCycle.size).toBe(size);
  expect(model.computePropagationCost(ids, edges)).toBe(1);
});

test('overlapping branches count downstream cycle members once, including shortcut edges', () => {
  const ids = ['a', 'b', 'c', 'd', 'e', 'f'];
  const edges = ['ab', 'ac', 'bd', 'cd', 'db', 'de', 'ae', 'ab']
    .map(([from, to]) => ({ from, to }));
  expect(model.computePropagationCost(ids, edges)).toBe(17 / 36);
});

function randomFrom(seed) {
  let state = seed;
  return limit => {
    state = (Math.imul(1664525, state) + 1013904223) >>> 0;
    return Math.floor(state / 2 ** 32 * limit);
  };
}

test('generated directed graphs agree with independent reachability', () => {
  const labels = ['entry', 'a→b', 'модуль', '中', '空 格', 'line\nbreak', 'leaf'];
  const pick = randomFrom(0x45f613);

  for (let sample = 0; sample < 64; sample++) {
    const ids = labels.slice(0, sample % (labels.length + 1));
    const edges = [];
    const reachable = ids.map((_, from) => ids.map((_, to) => from === to));

    for (const [from, source] of ids.entries()) {
      for (const [to, target] of ids.entries()) {
        if (pick(7) > sample % 7) continue;
        edges.push({ from: source, to: target });
        if (pick(4) === 0) edges.push({ from: source, to: target });
        reachable[from][to] = true;
      }
      edges.push({ from: source, to: 'unknown' }, { from: 'unknown', to: source });
    }

    for (const via of ids.keys()) {
      for (const from of ids.keys()) {
        for (const to of ids.keys()) {
          reachable[from][to] ||= reachable[from][via] && reachable[via][to];
        }
      }
    }

    const { nodeScc, inCycle } = model.computeTarjanScc(ids, edges);
    expect(nodeScc.size, `sample ${sample}: component membership`).toBe(ids.length);
    for (const [from, source] of ids.entries()) {
      const cyclic = ids.some((_, to) => from !== to && reachable[from][to] && reachable[to][from]);
      expect(inCycle.has(source), `sample ${sample}: cycle at ${source}`).toBe(cyclic);
      for (const [to, target] of ids.entries()) {
        expect(nodeScc.get(source) === nodeScc.get(target), `sample ${sample}: ${source} and ${target}`)
          .toBe(reachable[from][to] && reachable[to][from]);
      }
    }

    const cost = ids.length === 0 ? 0 : reachable.flat().filter(Boolean).length / ids.length ** 2;
    expect(model.computePropagationCost(ids, edges), `sample ${sample}: propagation`).toBe(cost);
  }
});

test('generated What-If edits retain exactly the visible imports and cuts', () => {
  const files = ['a.js', 'b.js→c.js', 'a.js→b.js', 'c.js', 'файл.ts', '空 格.js']
    .map((file, index) => sourceFile(file, index % 2 === 0 ? 'left' : 'right'));
  const pick = randomFrom(0x2b7d10);

  for (let sample = 0; sample < 48; sample++) {
    const edges = files.flatMap(({ path: from }) => files
      .map(({ path: to }) => ({ from, to }))
      .filter(() => pick(4) === 0));
    const movedFiles = new Map(files.filter(() => pick(3) === 0).map(({ path: file }) => [
      file, pick(2) === 0 ? 'left' : 'right',
    ]));
    const cutEdges = new Set(edges.filter(() => pick(2) === 0)
      .map(({ from, to }) => JSON.stringify([from, to])));
    const report = { file_graph: { files, edges } };
    const hierarchy = model.buildHierarchy(report, { movedFiles, cutEdges });
    const modules = new Map(files.map(file => [file.path, movedFiles.get(file.path) ?? file.module_id]));

    for (const showCutEdges of [true, false]) {
      const expected = new Map();
      for (const { from, to } of edges) {
        const cut = cutEdges.has(JSON.stringify([from, to]));
        const source = modules.get(from);
        const target = modules.get(to);
        if (source === target || (cut && !showCutEdges)) continue;
        const key = JSON.stringify([`mod:${source}`, `mod:${target}`]);
        const counts = expected.get(key) ?? [0, 0, 0];
        counts[0]++;
        counts[cut ? 2 : 1]++;
        expected.set(key, counts);
      }

      const projected = model.projectCompoundGraph(hierarchy, {
        expandedIds: new Set(), hideIsolated: false, report, showCutEdges,
      });
      const actual = new Map();
      for (const edge of projected.edges) {
        const key = JSON.stringify([edge.from, edge.to]);
        expect(edge.id).toBe(key);
        actual.set(key, [edge.weight, edge.activeWeight, edge.cutCount]);
      }
      expect(actual.size, `sample ${sample}: unique edges`).toBe(projected.edges.length);
      expect(actual, `sample ${sample}: showCutEdges=${showCutEdges}`).toEqual(expected);
    }
  }
});

test('reports isolated nodes, empty modules and the Main Sequence boundary', () => {
  const node = { abstractCount: 1, concreteCount: 3, hotspot: 1 };
  expect(model.nodeMetrics(node, 0, 0, 0.25)).toMatchObject({
    abstractness: 0.25, instability: null, distance: null,
    zone: 'isolated', activePain: false, inCycle: false,
  });
  expect(model.nodeMetrics({ abstractCount: 0, concreteCount: 0, hotspot: 1 }, 1, 1, 0.25))
    .toMatchObject({
      abstractness: null, instability: 0.5, distance: null,
      zone: 'no_entities', activePain: false,
    });
  expect(model.nodeMetrics(node, 1, 1, 0.25)).toMatchObject({
    abstractness: 0.25, instability: 0.5, distance: 0.25,
    zone: 'main_sequence', activePain: false, inCycle: false,
  });
});

test('marks active pain at the hotspot boundary only inside the Zone of Pain', () => {
  const node = { abstractCount: 1, concreteCount: 3, hotspot: 0.30 };
  expect(model.nodeMetrics(node, 3, 1, 0.25, true)).toMatchObject({
    abstractness: 0.25, instability: 0.25, distance: 0.5,
    zone: 'zone_of_pain', activePain: true, inCycle: true,
  });
  expect(model.nodeMetrics({ ...node, hotspot: 0.29 }, 3, 1, 0.25).activePain).toBe(false);
  expect(model.nodeMetrics({ abstractCount: 3, concreteCount: 1, hotspot: 1 }, 1, 3, 0.25))
    .toMatchObject({
      abstractness: 0.75, instability: 0.75, distance: 0.5,
      zone: 'zone_of_uselessness', activePain: false,
    });
});

test('What-If moves use the original destination package in either file order', () => {
  const a = { ...sourceFile('a.js', 'alpha/m'), package: 'alpha' };
  const b = { ...sourceFile('b.js', 'beta/n'), package: 'beta' };
  const z = { ...sourceFile('z.js', 'alpha/k'), package: 'alpha' };
  const movedFiles = new Map([['a.js', 'beta/n']]);
  for (const files of [[a, b, z], [z, b, a]]) {
    const report = { file_graph: { files, edges: [{ from: 'a.js', to: 'b.js' }] } };
    const h = model.buildHierarchy(report, { movedFiles });
    expect(h.roots).toEqual(['pkg:alpha', 'pkg:beta']);
    expect(h.nodes.get('pkg:alpha').files).toEqual(['z.js']);
    expect(h.nodes.get('pkg:beta').files.sort()).toEqual(['a.js', 'b.js']);
    expect(h.nodes.get('mod:beta/n').parentId).toBe('pkg:beta');
    expect(h.fileMap.get('a.js').pkgName).toBe('beta');
    expect(h.nodes.get('file:a.js').pkgName).toBe('beta');
    expect(model.buildHierarchy(report).nodes.get('file:a.js').parentId).toBe('mod:alpha/m');
  }
});

test('moving out of a package does not assign that package to a loose module', () => {
  const app = { ...sourceFile('app/a.js', 'app/a'), package: 'app' };
  const tool = sourceFile('tools/run.js', 'tools');
  const movedFiles = new Map([[app.path, 'tools']]);
  for (const files of [[app, tool], [tool, app]]) {
    const hierarchy = model.buildHierarchy({ file_graph: { files } }, { movedFiles });
    expect(hierarchy.roots).toEqual(['mod:tools']);
    expect(hierarchy.nodes.get('file:app/a.js').pkgName).toBe('tools');
    expect(hierarchy.nodes.get('mod:tools').files.sort()).toEqual(['app/a.js', 'tools/run.js']);
  }
});

test('each graph level uses its own Louvain community, preserving zero and older file fallbacks', () => {
  const report = {
    file_graph: {
      files: [
        { ...sourceFile('a.js', 'alpha/m'), package: 'alpha' },
        { ...sourceFile('b.js', 'alpha/m'), package: 'alpha' },
        { ...sourceFile('z.js', 'beta/n'), package: 'beta' },
      ],
    },
    views: [
      { id: 'packages', nodes: [{ id: 'alpha', louvain_cluster: 7 }] },
      { id: 'modules', nodes: [{ id: 'alpha/m', files: ['a.js', 'b.js'], louvain_cluster: 3 }] },
      { id: 'files', nodes: [{ id: 'a.js', louvain_cluster: 0 }, { id: 'b.js', louvain_cluster: 1 }] },
    ],
  };
  const { nodes } = model.buildHierarchy(report);
  expect(nodes.get('pkg:alpha').louvainCluster).toBe(7);
  expect(nodes.get('mod:alpha/m').louvainCluster).toBe(3);
  expect(nodes.get('file:a.js').louvainCluster).toBe(0);
  expect(nodes.get('file:b.js').louvainCluster).toBe(1);
  expect(nodes.get('file:z.js').louvainCluster).toBe(0);
  const old = model.buildHierarchy({ ...report, views: report.views.slice(0, 2) });
  expect(old.nodes.get('file:a.js').louvainCluster).toBe(3);
});

// Core graph data engine: compound hierarchy, Tarjan SCC, What-If simulator, Blast Radius, Path Finder.

const ArchModel = (() => {
  const esc = str =>
    String(str).replace(/[&<>"']/g, c => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));

  const fmt = (v, d = 2) => (v == null || Number.isNaN(v) ? '—' : Number(v).toFixed(d));

  const edgeKey = (from, to) => JSON.stringify([from, to]);

  function ideUri(rootPath, relPath, line = 1) {
    const cleanRoot = (rootPath || '').replace(/\/+$/, '');
    const abs = cleanRoot ? `${cleanRoot}/${relPath}` : relPath;
    return `vscode://file/${encodeURI(abs)}:${line || 1}`;
  }

  function directedAdjacency(ids, edges) {
    const adj = new Map(ids.map(id => [id, []]));
    for (const e of edges) {
      if (adj.has(e.from) && adj.has(e.to) && e.from !== e.to) {
        adj.get(e.from).push(e.to);
      }
    }
    return adj;
  }

  // Tarjan SCC on directed graph (ids: string[], edges: {from, to}[])
  function computeTarjanScc(ids, edges) {
    const adj = directedAdjacency(ids, edges);
    let idx = 0;
    const indexMap = new Map();
    const lowlink = new Map();
    const onStack = new Set();
    const stack = [];
    const sccs = [];

    // Explicit DFS frames keep long dependency chains off the browser call stack.
    const frames = [];
    for (const id of ids) {
      if (indexMap.has(id)) continue;
      frames.push({ id, next: 0 });
      while (frames.length) {
        const frame = frames[frames.length - 1];
        const v = frame.id;
        if (frame.next === 0) {
          indexMap.set(v, idx);
          lowlink.set(v, idx++);
          stack.push(v);
          onStack.add(v);
        }

        const children = adj.get(v);
        if (frame.next < children.length) {
          const w = children[frame.next++];
          if (!indexMap.has(w)) {
            frames.push({ id: w, next: 0 });
          } else if (onStack.has(w)) {
            lowlink.set(v, Math.min(lowlink.get(v), indexMap.get(w)));
          }
          continue;
        }

        frames.pop();
        if (frames.length) {
          const parent = frames[frames.length - 1].id;
          lowlink.set(parent, Math.min(lowlink.get(parent), lowlink.get(v)));
        }
        if (lowlink.get(v) === indexMap.get(v)) {
          const comp = [];
          let member;
          do {
            member = stack.pop();
            onStack.delete(member);
            comp.push(member);
          } while (member !== v);
          sccs.push(comp);
        }
      }
    }

    const nodeScc = new Map();
    const inCycle = new Set();
    const cycles = [];
    sccs.forEach((comp, cid) => {
      for (const id of comp) nodeScc.set(id, cid);
      if (comp.length >= 2) {
        cycles.push([...comp].sort());
        for (const id of comp) inCycle.add(id);
      }
    });
    return { sccs, nodeScc, inCycle, cycles };
  }

  function computePropagationCost(ids, edges, components = computeTarjanScc(ids, edges)) {
    if (!ids.length) return 0;
    const { sccs, nodeScc } = components;
    const dependencies = sccs.map(() => []);
    for (const edge of edges) {
      const from = nodeScc.get(edge.from);
      const to = nodeScc.get(edge.to);
      if (from != null && to != null && from !== to) dependencies[from].push(to);
    }

    // Tarjan emits dependencies first. All members of an SCC share one reachability count.
    const reachable = new Uint32Array(sccs.length);
    const first = new Uint32Array(sccs.length);
    const visited = new Uint32Array(sccs.length);
    const stack = [];
    let ccd = 0;
    for (let id = 0; id < sccs.length; id++) {
      const weight = sccs[id].length;
      let count = weight;
      const targets = dependencies[id];
      first[id] = id;
      if (targets.length) {
        targets.sort((a, b) => a - b);
        const last = targets[targets.length - 1];
        if (last + 1 === id) first[id] = first[last];
        // Reuse a chain's total if its last component already reaches every other target.
        if (targets[0] >= first[last]) {
          count += reachable[last];
        } else {
          stack.push(id);
          while (stack.length) {
            for (const next of dependencies[stack.pop()]) {
              if (visited[next] === id) continue;
              visited[next] = id;
              count += sccs[next].length;
              stack.push(next);
            }
          }
        }
      }
      reachable[id] = count;
      ccd += weight * count;
    }
    return ccd / (ids.length * ids.length);
  }

  const HOTSPOT_THRESHOLD = 0.30;
  const mainSequenceBand = report => report?.main_sequence_band ?? 0.30;
  const sdpTolerance = report => report?.sdp_tolerance ?? 0.05;
  // Use the same precision as saved snapshots for all threshold comparisons.
  const round4 = value => Math.round(value * 10000) / 10000;
  const computeInstability = (ca, ce) => ca + ce === 0 ? null : round4(ce / (ca + ce));
  const exceedsTolerance = (from, to, tolerance) =>
    from != null && to != null && round4(to - from) > tolerance;

  function nodeMetrics(node, ca, ce, band, inCycle = false) {
    const instability = computeInstability(ca, ce);
    const totalSyms = node.abstractCount + node.concreteCount;
    const abstractness = totalSyms === 0 ? null : round4(node.abstractCount / totalSyms);
    const distance =
      instability != null && abstractness != null
        ? round4(Math.abs(abstractness + instability - 1.0))
        : null;

    let zone = 'isolated';
    if (instability != null) {
      if (abstractness == null) zone = 'no_entities';
      else if (distance <= band) zone = 'main_sequence';
      else if (abstractness + instability < 1.0) zone = 'zone_of_pain';
      else zone = 'zone_of_uselessness';
    }
    const activePain = zone === 'zone_of_pain' && node.hotspot >= HOTSPOT_THRESHOLD;
    return { ca, ce, instability, abstractness, distance, zone, activePain, inCycle };
  }

  // Build hierarchical tree: package -> module -> file -> symbol
  function viewClusters(report, viewId) {
    const view = report.views?.find(v => v.id === viewId);
    return new Map((view?.nodes || []).map(node => [node.id, node.louvain_cluster]));
  }

  const moduleIdOf = file => file.module_id || file.package || '<root>';

  function buildHierarchy(report, whatIf) {
    const fg = report.file_graph || { files: [], edges: [] };
    const ruleViolPairs = new Set(
      (report.rule_violations || []).map(rv => edgeKey(rv.from_file, rv.to_file))
    );

    const movedFiles = (whatIf && whatIf.movedFiles) || new Map();
    const cutEdges = (whatIf && whatIf.cutEdges) || new Set();

    const files = fg.files || [];
    const fileMap = new Map();
    const distinctPkgs = new Set(files.map(f => f.package || '<root>'));
    const multiPkg = distinctPkgs.size > 1;

    const packageClusters = viewClusters(report, 'packages');
    const moduleClusters = viewClusters(report, 'modules');
    const fileClusters = viewClusters(report, 'files');
    const roots = [];
    const moduleRoots = [];
    const nodes = new Map();
    function ensureNode(id, label, kind, parentId, pkgName, louvainCluster = 0) {
      if (!nodes.has(id)) {
        nodes.set(id, {
          id,
          label,
          kind, // 'package' | 'module' | 'file' | 'symbol'
          pkgName,
          parentId: parentId || null,
          children: [],
          files: [],
          loc: 0,
          commits: 0,
          churn: 0,
          hotspot: 0,
          abstractCount: 0,
          concreteCount: 0,
          language: '',
          languages: {},
          louvainCluster,
          declarations: [],
          fileNode: null,
          symbolDecl: null,
        });
        if (parentId) nodes.get(parentId).children.push(id);
        else roots.push(id);
        if (kind === 'module') moduleRoots.push(id);
      }
      return nodes.get(id);
    }

    // Resolve moves against the original hierarchy, even if the moved file is
    // encountered before the first file that belongs to the destination.
    const moduleOwners = new Map();
    if (movedFiles.size) {
      for (const f of files) moduleOwners.set(moduleIdOf(f), f);
    }

    for (const f of files) {
      const originalMod = moduleIdOf(f);
      const destination = movedFiles.get(f.path);
      const effectiveMod = destination || originalMod;
      const owner = moduleOwners.get(destination) || f;
      const pkgName = owner.package || effectiveMod.split('/')[0] || '<root>';
      fileMap.set(f.path, { ...f, effectiveMod, pkgName });

      let parentForMod = null;
      if (multiPkg && effectiveMod !== pkgName) {
        const pkgId = `pkg:${pkgName}`;
        ensureNode(pkgId, pkgName, 'package', null, pkgName, packageClusters.get(pkgName));
        parentForMod = pkgId;
      }

      const modId = `mod:${effectiveMod}`;
      const modLabel =
        parentForMod && effectiveMod.startsWith(pkgName + '/')
          ? effectiveMod.slice(pkgName.length + 1)
          : effectiveMod;
      ensureNode(modId, modLabel, 'module', parentForMod, pkgName, moduleClusters.get(effectiveMod));

      const fileId = `file:${f.path}`;
      const shortFile = f.path.split('/').slice(-2).join('/');
      const cluster = fileClusters.get(f.path) ?? moduleClusters.get(originalMod);
      const fn = ensureNode(fileId, shortFile, 'file', modId, pkgName, cluster);
      fn.fileNode = f;
      fn.declarations = f.declarations || [];
      fn.language = f.language || '';

      // Add top-level exported (or all if none exported) symbols under file for symbol-level drilldown
      const decls = f.declarations || [];
      const hasPub = decls.some(d => d.visibility !== 'private');
      const visibleDecls = decls.filter(d => !hasPub || d.visibility !== 'private').slice(0, 28);
      for (const d of visibleDecls) {
        const symId = `sym:${f.path}#${d.name}`;
        const sn = ensureNode(symId, d.name, 'symbol', fileId, pkgName, cluster);
        sn.symbolDecl = d;
        sn.loc = 1;
        sn.language = f.language || '';
        sn.abstractCount = d.is_abstract ? 1 : 0;
        sn.concreteCount = d.is_abstract ? 0 : 1;
      }

      // Propagate stats up to file -> module -> package
      const commits = f.git ? f.git.commits : 0;
      const churn = f.git ? f.git.lines_added + f.git.lines_deleted : 0;
      const hotspot = f.git ? f.git.hotspot_score : 0;
      const absC = (f.symbols && f.symbols.abstract_declarations) || 0;
      const conC = (f.symbols && f.symbols.concrete_declarations) || 0;

      let curId = fileId;
      while (curId) {
        const cur = nodes.get(curId);
        cur.files.push(f.path);
        cur.loc += f.loc || 0;
        cur.commits += commits;
        cur.churn += churn;
        cur.hotspot = Math.max(cur.hotspot, hotspot);
        cur.abstractCount += absC;
        cur.concreteCount += conC;
        cur.languages[f.language] = (cur.languages[f.language] || 0) + 1;
        curId = cur.parentId;
      }
    }

    for (const node of nodes.values()) {
      const langs = Object.entries(node.languages).sort((a, b) => b[1] - a[1]);
      if (langs.length > 0 && !node.language) node.language = langs[0][0];
      node.children.sort();
    }
    roots.sort();
    moduleRoots.sort();

    // Active file edges (with What-If cut flags)
    const fileEdges = (fg.edges || []).map(e => {
      const key = edgeKey(e.from, e.to);
      return {
        ...e,
        key,
        isCut: cutEdges.has(key),
        isRuleViolation: ruleViolPairs.has(key),
      };
    });

    // Compute live module-level summary for What-If comparison
    const activeEdges = fileEdges.filter(e => !e.isCut);
    const modIds = moduleRoots.map(id => id.slice('mod:'.length));
    const modEdgeMap = new Map();
    const caSets = new Map(modIds.map(id => [id, new Set()]));
    const ceSets = new Map(modIds.map(id => [id, new Set()]));

    for (const e of activeEdges) {
      const sf = fileMap.get(e.from);
      const tf = fileMap.get(e.to);
      if (!sf || !tf || sf.effectiveMod === tf.effectiveMod) continue;
      caSets.get(tf.effectiveMod).add(e.from);
      ceSets.get(sf.effectiveMod).add(e.to);
      const k = edgeKey(sf.effectiveMod, tf.effectiveMod);
      if (!modEdgeMap.has(k)) modEdgeMap.set(k, { from: sf.effectiveMod, to: tf.effectiveMod, weight: 0 });
      modEdgeMap.get(k).weight += 1;
    }

    const modEdgesArr = [...modEdgeMap.values()];
    const modScc = computeTarjanScc(modIds, modEdgesArr);
    const modInst = new Map();
    for (const id of modIds) {
      const ca = caSets.get(id).size;
      const ce = ceSets.get(id).size;
      modInst.set(id, computeInstability(ca, ce));
    }
    let sdpCount = 0;
    const tol = sdpTolerance(report);
    for (const e of modEdgesArr) {
      const iF = modInst.get(e.from);
      const iT = modInst.get(e.to);
      if (exceedsTolerance(iF, iT, tol)) sdpCount++;
    }
    const propCost = computePropagationCost(modIds, modEdgesArr, modScc);

    return {
      nodes,
      roots,
      moduleRoots,
      fileMap,
      fileEdges,
      moduleMetrics: {
        modIds,
        cycles: modScc.cycles,
        sdpCount,
        propCost,
      },
    };
  }

  // Project compound graph for the currently expanded container IDs
  function projectCompoundGraph(hierarchy, options) {
    const {
      expandedIds,
      groupByPackage = false,
      hideIsolated = true,
      search = '',
      lang = 'all',
      edgeFilter = 'all',
      minWeight = 1,
      showTemporal = false,
      showCutEdges = true,
      report,
    } = options;

    const q = search.trim().toLowerCase();
    const visibleNodes = [];
    const visibleLeaves = new Set();
    const expandedContainers = new Set();

    function matchesFilter(node) {
      if (lang !== 'all') {
        const has = Object.keys(node.languages || {}).some(k => k.toLowerCase() === lang);
        if (!has && (node.language || '').toLowerCase() !== lang) return false;
      }
      if (!q) return true;
      if (node.id.toLowerCase().includes(q) || node.label.toLowerCase().includes(q)) return true;
      return (node.files || []).some(f => f.toLowerCase().includes(q));
    }

    function walk(id, depth) {
      const node = hierarchy.nodes.get(id);
      if (!node || !matchesFilter(node)) return;
      const canExpand = node.children.length > 0;
      const isExpanded = canExpand && expandedIds.has(id);

      visibleNodes.push({
        id: node.id,
        label: node.label,
        kind: node.kind,
        pkgName: node.pkgName || '',
        parentId: node.parentId && expandedContainers.has(node.parentId) ? node.parentId : null,
        depth,
        canExpand,
        isExpanded,
        data: node,
      });

      if (isExpanded) {
        expandedContainers.add(id);
        for (const childId of node.children) walk(childId, depth + 1);
      } else {
        visibleLeaves.add(id);
      }
    }

    const startRoots = groupByPackage ? hierarchy.roots : hierarchy.moduleRoots;
    for (const rootId of startRoots) walk(rootId, 0);

    // Map any file (or file+symbol) to its deepest visible leaf node in the compound graph
    function resolveVisibleLeaf(filePath, symbolName) {
      if (symbolName) {
        const symId = `sym:${filePath}#${symbolName}`;
        if (visibleLeaves.has(symId)) return symId;
      }
      let cur = `file:${filePath}`;
      while (cur) {
        if (visibleLeaves.has(cur)) return cur;
        const n = hierarchy.nodes.get(cur);
        cur = n ? n.parentId : null;
      }
      return null;
    }

    const edgeAcc = new Map();
    const caSets = new Map([...visibleLeaves].map(id => [id, new Set()]));
    const ceSets = new Map([...visibleLeaves].map(id => [id, new Set()]));

    for (const fe of hierarchy.fileEdges) {
      if (fe.isCut && !showCutEdges) continue;

      const srcLeaf = resolveVisibleLeaf(fe.from, null);
      if (!srcLeaf) continue;

      // If target file is expanded into symbols and we know imported symbols, wire directly to symbols!
      const tgtFileId = `file:${fe.to}`;
      let targets = [];
      if (expandedContainers.has(tgtFileId) && fe.symbols && fe.symbols.length > 0) {
        for (const sym of fe.symbols) {
          const symLeaf = resolveVisibleLeaf(fe.to, sym);
          if (symLeaf && symLeaf !== srcLeaf) targets.push(symLeaf);
        }
      }
      if (targets.length === 0) {
        const tgtLeaf = resolveVisibleLeaf(fe.to, null);
        if (tgtLeaf && tgtLeaf !== srcLeaf) targets.push(tgtLeaf);
      }

      for (const tgtLeaf of targets) {
        if (!fe.isCut) {
          caSets.get(tgtLeaf)?.add(fe.from);
          ceSets.get(srcLeaf)?.add(fe.to);
        }
        const key = edgeKey(srcLeaf, tgtLeaf);
        if (!edgeAcc.has(key)) {
          edgeAcc.set(key, {
            id: key,
            from: srcLeaf,
            to: tgtLeaf,
            weight: 0,
            activeWeight: 0,
            dipWeight: 0,
            cutCount: 0,
            isRuleViolation: false,
            isTemporal: false,
            fileEdges: [],
          });
        }
        const agg = edgeAcc.get(key);
        agg.weight += 1;
        if (fe.isCut) agg.cutCount += 1;
        else agg.activeWeight += 1;
        if (fe.is_dip) agg.dipWeight += 1;
        if (fe.isRuleViolation) agg.isRuleViolation = true;
        agg.fileEdges.push(fe);
      }
    }

    // Compute live Instability, Abstractness, Distance, Zone, Tarjan SCC on visible leaves
    const leafIds = [...visibleLeaves];
    const activeEdgesForScc = [...edgeAcc.values()].filter(e => e.activeWeight > 0);
    const { nodeScc, inCycle } = computeTarjanScc(leafIds, activeEdgesForScc);
    const band = mainSequenceBand(report);
    const tol = sdpTolerance(report);

    const leafMetrics = new Map();
    for (const id of leafIds) {
      const node = hierarchy.nodes.get(id);
      const ca = caSets.get(id)?.size || 0;
      const ce = ceSets.get(id)?.size || 0;
      leafMetrics.set(id, nodeMetrics(node, ca, ce, band, inCycle.has(id)));
    }

    // Also attach metrics to containers (rolled up)
    for (const vn of visibleNodes) {
      vn.metrics = leafMetrics.get(vn.id) || {
        ca: 0,
        ce: 0,
        instability: null,
        abstractness: null,
        distance: null,
        zone: 'container',
        activePain: vn.data.hotspot >= HOTSPOT_THRESHOLD,
        inCycle: false,
      };
    }

    let edges = [...edgeAcc.values()].map(e => {
      const mFrom = leafMetrics.get(e.from);
      const mTo = leafMetrics.get(e.to);
      const isAllCut = e.activeWeight === 0 && e.cutCount > 0;
      const isCycleEdge =
        !isAllCut && inCycle.has(e.from) && nodeScc.get(e.from) === nodeScc.get(e.to);
      const isSdpViolation =
        !isAllCut &&
        mFrom &&
        mTo &&
        exceedsTolerance(mFrom.instability, mTo.instability, tol);
      const isDipOnly = e.weight > 0 && e.dipWeight === e.weight;
      return {
        ...e,
        isAllCut,
        isCycleEdge,
        isSdpViolation,
        isDipOnly,
      };
    });

    // Optional hidden temporal coupling edges overlay (from Git history)
    if (showTemporal && report && report.git && report.git.temporal_couplings) {
      const existingPairs = new Set(edges.map(e => e.id));
      const addedTemp = new Set();
      for (const tc of report.git.temporal_couplings) {
        if (tc.has_static_edge) continue;
        const a = resolveVisibleLeaf(tc.file_a, null);
        const b = resolveVisibleLeaf(tc.file_b, null);
        if (!a || !b || a === b) continue;
        const pairKey = a < b ? edgeKey(a, b) : edgeKey(b, a);
        if (addedTemp.has(pairKey) || existingPairs.has(edgeKey(a, b)) || existingPairs.has(edgeKey(b, a))) {
          continue;
        }
        addedTemp.add(pairKey);
        edges.push({
          id: `temp:${pairKey}`,
          from: a,
          to: b,
          weight: tc.shared_commits,
          activeWeight: tc.shared_commits,
          dipWeight: 0,
          cutCount: 0,
          isAllCut: false,
          isCycleEdge: false,
          isSdpViolation: false,
          isDipOnly: false,
          isRuleViolation: false,
          isTemporal: true,
          temporalStrength: tc.strength,
          fileEdges: [],
          temporalInfo: tc,
        });
      }
    }

    // Apply edge filter + minWeight
    edges = edges.filter(e => {
      if (e.isTemporal) return true;
      if (e.weight < minWeight) return false;
      if (edgeFilter === 'cycles' && !e.isCycleEdge) return false;
      if (edgeFilter === 'sdp' && !e.isSdpViolation) return false;
      if (edgeFilter === 'rules' && !e.isRuleViolation) return false;
      if (edgeFilter === 'dip' && e.dipWeight === 0) return false;
      return true;
    });

    // Count & optionally hide isolated leaf nodes (zero incident edges) to keep the graph clean
    const connectedIds = new Set();
    for (const e of edges) {
      connectedIds.add(e.from);
      connectedIds.add(e.to);
    }

    let hiddenIsolatedCount = 0;
    let finalNodes = visibleNodes;
    if (edgeFilter !== 'all' || (hideIsolated && !q)) {
      const kept = new Set();
      for (const n of visibleNodes) {
        if (n.isExpanded) continue;
        const isConn = connectedIds.has(n.id);
        if (edgeFilter !== 'all') {
          if (isConn) kept.add(n.id);
        } else if (hideIsolated) {
          if (isConn) kept.add(n.id);
          else hiddenIsolatedCount++;
        } else {
          kept.add(n.id);
        }
      }
      // Keep parent containers that have at least one kept descendant
      const byId = new Map(visibleNodes.map(n => [n.id, n]));
      for (const id of [...kept]) {
        let p = byId.get(id)?.parentId;
        while (p) {
          kept.add(p);
          p = byId.get(p)?.parentId;
        }
      }
      // If everything would be hidden (e.g. a purely isolated repo), keep all nodes
      if (kept.size > 0 || edgeFilter !== 'all') {
        finalNodes = visibleNodes.filter(n => kept.has(n.id));
      } else {
        hiddenIsolatedCount = 0;
      }
    }

    return {
      nodes: finalNodes,
      edges,
      leafIds: finalNodes.filter(n => !n.isExpanded).map(n => n.id),
      hiddenIsolatedCount,
    };
  }

  // Compute N-hop upstream / downstream blast radius from startId
  function computeBlastRadius(edges, startId, maxDepth = Infinity, direction = 'both') {
    const outAdj = new Map();
    const inAdj = new Map();
    for (const e of edges) {
      if (e.isTemporal || e.isAllCut) continue;
      if (!outAdj.has(e.from)) outAdj.set(e.from, []);
      if (!inAdj.has(e.to)) inAdj.set(e.to, []);
      outAdj.get(e.from).push(e.to);
      inAdj.get(e.to).push(e.from);
    }

    const result = new Map([[startId, { hop: 0, dir: 'self' }]]);

    function bfs(adj, dirLabel) {
      const queue = [[startId, 0]];
      const visited = new Set([startId]);
      for (let i = 0; i < queue.length; i++) {
        const [cur, d] = queue[i];
        if (d >= maxDepth) continue;
        for (const nxt of adj.get(cur) || []) {
          if (!visited.has(nxt)) {
            visited.add(nxt);
            const prev = result.get(nxt);
            if (!prev || d + 1 < prev.hop) {
              result.set(nxt, { hop: d + 1, dir: prev && prev.dir !== dirLabel ? 'both' : dirLabel });
            } else if (prev.dir !== dirLabel && prev.dir !== 'self') {
              prev.dir = 'both';
            }
            queue.push([nxt, d + 1]);
          }
        }
      }
    }

    if (direction === 'downstream' || direction === 'both') bfs(outAdj, 'downstream');
    if (direction === 'upstream' || direction === 'both') bfs(inAdj, 'upstream');
    return result;
  }

  function distancesToTarget(incoming, targetId) {
    const distances = new Map([[targetId, 0]]);
    const queue = [targetId];
    for (let i = 0; i < queue.length; i++) {
      const current = queue[i];
      for (const previous of incoming.get(current) || []) {
        if (distances.has(previous)) continue;
        distances.set(previous, distances.get(current) + 1);
        queue.push(previous);
      }
    }
    return distances;
  }

  // Find simple paths in increasing length, including routes up to two edges longer.
  function findPaths(edges, sourceId, targetId, maxPaths = 6) {
    if (!sourceId || !targetId || sourceId === targetId || maxPaths <= 0) return [];
    const outgoing = new Map();
    const incoming = new Map();
    for (const { from, to, isTemporal, isAllCut } of edges) {
      if (isTemporal || isAllCut) continue;
      if (!outgoing.has(from)) outgoing.set(from, new Set());
      if (!incoming.has(to)) incoming.set(to, new Set());
      outgoing.get(from).add(to);
      incoming.get(to).add(from);
    }

    const distances = distancesToTarget(incoming, targetId);
    const shortest = distances.get(sourceId);
    if (shortest == null) return [];

    // A shortest route always decreases the remaining distance at each step.
    // Only spend the search budget on alternatives once a route is known.
    const found = [];
    let remainingSteps = 4000;
    for (let length = shortest; length <= shortest + 2; length++) {
      const path = [sourceId];
      const onPath = new Set(path);
      const choices = [outgoing.get(sourceId).values()];
      while (choices.length) {
        if (found.length && --remainingSteps < 0) return found;
        const { value: next, done } = choices[choices.length - 1].next();
        if (done) {
          choices.pop();
          onPath.delete(path.pop());
        } else if (next === targetId) {
          if (path.length === length) found.push([...path, next]);
          if (found.length >= maxPaths) return found;
        } else if (!onPath.has(next) && (distances.get(next) ?? Infinity) <= length - path.length) {
          path.push(next);
          onPath.add(next);
          choices.push(outgoing.get(next).values());
        }
      }
    }
    return found;
  }

  return {
    esc,
    fmt,
    ideUri,
    edgeKey,
    computeTarjanScc,
    computePropagationCost,
    buildHierarchy,
    mainSequenceBand,
    nodeMetrics,
    projectCompoundGraph,
    computeBlastRadius,
    findPaths,
  };
})();

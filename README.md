# archlens

Standalone Rust library and CLI architecture intelligence tool that combines static dependency analysis, Clean Architecture metrics, Git behavioral hotspots, declarative architectural rules, and a zero-dependency interactive HTML workbench.

## Features

- **Multi-language AST parsing via Tree-sitter**:
  - **Rust**: `use`, `pub use` re-export chain resolution, local & cross-crate qualified paths, `#[cfg(test)] mod` + `*_tests.rs` exclusion, Rust 2018 module-root pairing (`foo.rs` + `foo/`), composition-root separation, public-first Abstractness, and DIP (`impl Trait`) detection
  - **TypeScript / TSX / JavaScript / JSX / Vue SFC**: `import`, `import type` (DIP), `export ... from`, `require`/`import()`, JSONC `tsconfig.json` `extends` + project `references` (including Nuxt 4 `.nuxt/tsconfig.app.json`), workspace packages
  - **Python** & **Go**: internal package resolution, `Protocol`/`ABC`/`interface` abstraction & symbol extraction
- **Architecture & behavioral metrics**:
  - Clean Architecture **Ca**, **Ce**, **I**, **A**, **D**, **Relational Cohesion H**, **DIP ratio**, **Active Pain** (Zone of Pain weighted by Git hotspot activity)
  - System coupling metrics: **Propagation Cost**, **ACD**, **NCCD**
  - **Strongly connected components** and suggested edges to cut to break cycles
  - **Louvain community detection** + module-level Feature Envy (misplaced files)
  - **Git behavioral analysis**: commit churn, hotspot scores, bus factor (top author share), and **Temporal / Logical Coupling** (hidden co-changes without static imports)
- **Declarative architecture rules & PR diff**:
  - `[[layers]]` strict top-down layering + `[[rules]]` (`forbid`, `allow_only`, `public_api` facade checks, optional `allow_dip`)
  - `--baseline <old.json>` and `archlens diff <old.json> <new.json>` for CI drift tracking
- **Workspace-wide unused re-export detection (`archlens unused-reexports`)**:
  - Finds unused named re-exports across Rust (`pub use` / `pub(...) use`) and TypeScript / TSX / JavaScript / JSX / Vue SFC (`export { ... } from`, `export * as ... from`), always scanning test files and `#[cfg(test)]` modules for usages
- **Self-contained interactive HTML workbench** (works offline from `file://`):
  - **Compound Sugiyama Layered Graph** (`Crate -> Module -> File -> Symbol` double-click drill-down), **Blast Radius (Ego)** layout, **Cluster Force** layout, minimap, preserved drag positions
  - **Edge Inspector** (exact `file:line`, imported symbols, DIP/cycle/rule badges, `vscode://` links), **Path Finder** (`Shift+Click` A → B), and **Git Temporal Coupling overlay**
  - **Hierarchical Expandable DSM** with SCC cycle boxes
  - **What-If Refactoring Sandbox**: virtually cut edges or move files between modules, watch cycles/SDP/Propagation Cost recompute live, and export a Markdown Action List
  - **Squarified Hotspot Treemap** + **Main Sequence (A/I)** chart + **Diagnostics & Cycle-Breaker** tables

## Installation

```bash
cargo install --locked --git https://github.com/scffs/archlens archlens
```

## Usage

```bash
# Analyze a repository and generate the interactive HTML workbench + JSON snapshot
archlens analyze /path/to/repo --html report.html --json snapshot.json

# Compare current branch against a saved baseline snapshot
archlens analyze /path/to/repo --baseline base.json --fail-on-regression --html diff-report.html
archlens diff base.json snapshot.json --fail-on-regression

# Run as a CI architectural gate
archlens analyze /path/to/repo --view modules --fail-on-cycles --fail-on-rules --max-propagation-cost 0.45

# Find unused named re-exports across the workspace (CI gate + JSON output)
archlens unused-reexports /path/to/repo --entry-point "src/lib.rs" --fail-on-unused
archlens unused-reexports /path/to/repo --json

# Create a starter archlens.toml (layers, rules, git lookback, thresholds, unused_reexports)
archlens init /path/to/repo
```

With `--baseline`, analysis compares the selected `--view` or the current report’s default view.
Both snapshots must contain that view. If either lacks it, `analyze` and `diff` exit with code 2.
On either command, `--fail-on-regression` returns code 1 for a new cycle or a new rule violation.
Existing issues can remain in the baseline. Analysis still writes the requested reports and
applies any configured thresholds.

## Unused re-exports

`archlens unused-reexports [PATH]` scans a workspace for named re-exports that are never referenced by any file in the workspace.

### CLI flags & exit codes

- `-c, --config <FILE>`: path to `archlens.toml` (defaults to `<PATH>/archlens.toml` if present)
- `--lang <LANGS>`: comma-separated or repeated language filter (`rust`, `ts`, `js`, `vue`; `python` and `go` are currently skipped)
- `--exclude <GLOB>`: extra glob patterns excluded from scanning altogether (neither reported nor scanned for usages)
- `--entry-point <GLOB>`: glob patterns for public API entry points whose re-exports are not flagged (still scanned as callers)
- `--ignore <GLOB>`: glob patterns for files ignored when reporting unused re-exports (still scanned as callers)
- `--json`: print the JSON report to stdout
- `--fail-on-unused`: exit with code `1` if any unused re-exports are found (`0` when clean; `2` on I/O or config errors)

### Configuration (`archlens.toml`)

Glob patterns are matched against repository-relative POSIX paths. Unlike top-level `exclude`, files matching `entry_points` or `ignore` are still scanned for usages of other re-exports.

```toml
[unused_reexports]
entry_points = ["src/lib.rs", "packages/*/src/index.ts"]
ignore = ["**/fixtures/**"]
```

### JSON output schema

With `--json`, `archlens unused-reexports` prints a `UnusedReexportsReport` object to stdout (sorted by `file`, `line`, `symbol`):

```json
{
  "root": "/abs/path/to/repo",
  "files_scanned": 42,
  "reexports_checked": 18,
  "unused": [
    {
      "file": "src/api/mod.rs",
      "line": 12,
      "symbol": "LegacyDto",
      "specifier": "crate::api::dto::LegacyDto",
      "module_path": ["v1"]
    }
  ]
}
```

- `specifier` is the expanded use-tree path in Rust and the module specifier string (e.g. `./dto`) in JS/TS/Vue.
- `module_path` is omitted when empty and lists enclosing Rust inline `mod` names when present.

### Supported languages & limitations

- **Rust**: checks named and aliased `pub use` / `pub(...) use` (including nested use lists and inline `mod`), resolving cross-crate/workspace paths, scoped paths, and simple `a::b` paths inside macro token trees.
- **TypeScript / TSX / JavaScript / JSX / Vue SFC**: checks `export { ... } from`, `export { a as b } from`, and `export * as ns from` (including Vue `<script>` / `<script lang="ts">` blocks), resolving `import`, `import type`, `tsconfig.json` / workspace / Nuxt aliases, and namespace member accesses (`ns.prop`, `ns.MyType`).
- **Tests**: test files and `#[cfg(test)]` modules are always scanned for usages regardless of `include_tests`, while re-exports declared inside `#[cfg(test)]` are not flagged.
- **Limitations**:
  - Only **named** re-exports are checked. Wildcard re-exports (`pub use foo::*;`, `export * from './foo'`) are not flagged, and any wildcard import/re-export marks all re-exports in the target module as used.
  - **Python** and **Go** are not supported yet (silently skipped).
  - Static AST-only: dynamic JS/TS accesses (`ns[key]`, `require()`, `import()`) and Rust macro-generated re-exports are not tracked; external downstream consumers must be protected via `entry_points`.
  - A JS/TS namespace import (`import * as ns from './mod'`) with no detected `ns.prop` / `ns.Type` accesses conservatively marks the target module as wildcard-used.
  - Library entry point `archlens::find_unused_reexports` uses built-in parsers and resolvers (not `AnalysisPlugins`).

## Extending the library

Build an `AnalysisPlugins` value and pass it to `analyze_with_plugins`. Each
analysis receives its own registrations.

- Implement `parser::LanguageParser` to extract imports and declarations.
  `register_source` attaches a parser to one extension. Use `register_parser`
  to replace a parser for an existing report language.
- Implement `resolver::ImportResolver` to resolve regular imports and
  re-exports. Register it for an extension or a report language.
  `register_language` installs a parser, resolver, and extension list together.
- Implement `ViewProvider` to append a projection with a unique ID.
  `analyze_file_graph_with_plugins` also accepts view providers for graphs
  constructed by another tool.

A source registration uses an existing `Language` ID in reports. Adding a new
built-in report language also requires an ID in the language inventory and
bindings for the built-in parser, resolver, and CLI. The public parser and
resolver contracts can be used by custom integrations without changing the
analysis pipeline.

## Development

With [mise](https://mise.jdx.dev/) and [rustup](https://rustup.rs/) installed, run
these commands from the checkout. On Windows, use Git Bash.

```sh
mise trust
mise install
mise exec -- just setup
mise exec -- just check
```

`just setup` installs the stable Rust components and the repository's Git hooks.
Prek installs both hooks from `.pre-commit-config.yaml`. The pre-commit hook
checks formatting for Rust changes and runs Bun tests for report changes. The
pre-push hook runs the local quality gate.

Use `mise exec -- just` to list recipes. To analyze a project with the checkout,
run `mise exec -- just -- run analyze path/to/project --html report.html`.

To generate a local Rust coverage report, install the coverage tool once, then
open `target/llvm-cov/html/index.html` after the run.

```sh
rustup component add --toolchain stable llvm-tools-preview
cargo +stable install cargo-llvm-cov --locked --version 0.9.1
mise exec -- just coverage
```

## Mutation testing

The Robustness workflow tests mutations of the Rust code changed by a pull
request. Its weekly and manual runs test mutations across the whole crate in
eight shards. Each shard saves the verdicts and logs as an Actions artifact,
including when a mutant survives or times out. Run the full check on a branch
that changes only tests to see whether its assertions still catch the same
mutants.

With [cargo-mutants](https://mutants.rs/) installed, run the full check with
`cargo +stable mutants` or select a module with
`cargo +stable mutants --file 'src/domain/**'`. Review `mutants.out/missed.txt`
for survived mutations and the corresponding diffs and test logs for the
behavior to assert. To check a test's individual contribution, rerun its
mutants with the named test skipped and compare the verdicts.

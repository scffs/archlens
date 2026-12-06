[private]
default:
    @just --list

# Install Rust components and Git hooks for this checkout.
setup:
    rustup toolchain install stable --profile minimal --no-self-update --no-update
    rustup component add --toolchain stable clippy rustfmt
    prek install

# Apply Rust formatting.
fmt:
    cargo +stable fmt --all
    cargo +stable fmt --manifest-path fuzz/Cargo.toml --all

# Check Rust formatting.
fmt-check:
    cargo +stable fmt --all -- --check
    cargo +stable fmt --manifest-path fuzz/Cargo.toml --all -- --check

# Run strict Clippy with the project's configured lints.
lint:
    cargo +stable clippy --locked --all-targets -- -D warnings

# Run the Rust and Bun tests.
test: test-rust test-report

# Run the Rust tests, optionally passing selectors and flags to Cargo.
[positional-arguments]
test-rust *args:
    # Git hooks export repository-specific variables that must not reach temporary test repositories.
    unset $(git rev-parse --local-env-vars) && cargo +stable test --locked "$@"

# Check report asset syntax and run the Bun tests.
test-report:
    bun build --target=browser --no-bundle --outdir target/report-syntax src/report/assets/*.js
    bun test --coverage ./tests/report_model.test.js

# Check the repository for dependency cycles using Archlens itself.
self-check:
    cargo +stable run --locked --quiet -- analyze . --view modules --no-git --fail-on-cycles --quiet

# Run the local quality gate used by the pre-push hook.
check: fmt-check lint test self-check

# Run Archlens from the checkout.
[positional-arguments]
run *args:
    cargo +stable run --locked -- "$@"

# Write line coverage to target/llvm-cov/html/index.html.
coverage:
    cargo +stable llvm-cov --locked --html

# Run cargo-mutants, optionally passing filters.
[positional-arguments]
mutants *args:
    cargo +stable mutants "$@"

# Prepare a release commit and annotated tag (e.g. `just release 0.2.0`); prints the push command.
release version:
    #!/usr/bin/env bash
    set -euo pipefail

    version="{{ version }}"
    version="${version#v}"
    if [[ ! "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+([+-][0-9A-Za-z.-]+)?$ ]]; then
        printf 'Invalid semver version: %s (expected e.g. 0.2.0)\n' "$version" >&2
        exit 1
    fi
    tag="v$version"

    branch="$(git rev-parse --abbrev-ref HEAD)"
    if [[ "$branch" != "main" ]]; then
        printf 'Release must run on main (currently on %s)\n' "$branch" >&2
        exit 1
    fi
    if [[ -n "$(git status --porcelain)" ]]; then
        printf 'Working tree must be clean before releasing\n' >&2
        exit 1
    fi
    git fetch --tags origin main
    if [[ "$(git rev-parse HEAD)" != "$(git rev-parse origin/main)" ]]; then
        printf 'Local main is not in sync with origin/main\n' >&2
        exit 1
    fi
    if git rev-parse -q --verify "refs/tags/$tag" >/dev/null; then
        printf 'Tag %s already exists\n' "$tag" >&2
        exit 1
    fi

    python3 - "$version" <<'PY'
    import pathlib, re, sys, tomllib

    new_version = sys.argv[1]
    cargo_toml = pathlib.Path("Cargo.toml")
    text = cargo_toml.read_text(encoding="utf-8")
    current = tomllib.loads(text)["package"]["version"]
    if current == new_version:
        sys.exit(f"Cargo.toml is already at version {new_version}")

    updated, count = re.subn(
        r'(?m)^(\[package\][\s\S]*?^version\s*=\s*")([^"]+)(")',
        lambda m: f"{m.group(1)}{new_version}{m.group(3)}",
        text,
        count=1,
    )
    if count != 1:
        sys.exit("Failed to update [package].version in Cargo.toml")
    cargo_toml.write_text(updated, encoding="utf-8")
    PY

    cargo +stable update --workspace --offline
    cargo +stable update --manifest-path fuzz/Cargo.toml --package archlens --offline
    just check

    git add Cargo.toml Cargo.lock fuzz/Cargo.lock
    git commit -m "Release $version"
    git tag -a "$tag" -m "Release $version"

    printf '\nPrepared %s (%s). To publish, run:\n  git push origin main %s\n' "$tag" "$(git rev-parse --short HEAD)" "$tag"

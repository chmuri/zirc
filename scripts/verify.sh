#!/usr/bin/env bash
# Deterministic offline quality gate for zirc.
# Must pass with zero warnings before any handoff or commit.

set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT_DIR"

echo "[1/5] Checking Zero-Bloat invariant on core crates..."
ZERO_DEP_CRATES=(
  "crates/irc-proto/Cargo.toml"
  "crates/irc-format/Cargo.toml"
  "crates/irc-store/Cargo.toml"
  "crates/irc-core/Cargo.toml"
  "crates/irc-testkit/Cargo.toml"
)

for manifest in "${ZERO_DEP_CRATES[@]}"; do
  # Allow only workspace internal dependencies (lines ending with '.workspace = true') inside [dependencies].
  bad_deps="$(
    awk '
      /^\[dependencies\]/ { in_deps = 1; next }
      /^\[/ { in_deps = 0 }
      in_deps && /^[[:space:]]*[a-zA-Z0-9_-]+[[:space:]]*=/ {
        if ($0 !~ /\.workspace[[:space:]]*=[[:space:]]*true/) {
          print FILENAME ":" NR ": " $0
        }
      }
    ' "$manifest"
  )"
  if [[ -n "$bad_deps" ]]; then
    echo "ERROR: Unauthorized external dependency in zero-dep crate $manifest:" >&2
    echo "$bad_deps" >&2
    exit 1
  fi
done
echo "  OK: Zero external dependencies in core crates."

echo "[2/5] Checking formatting (cargo fmt --all -- --check)..."
cargo fmt --all -- --check

echo "[3/5] Running Clippy with -D warnings (--offline)..."
cargo clippy --workspace --all-targets --offline -- -D warnings

echo "[4/5] Running all unit and integration tests (--offline)..."
cargo test --workspace --offline

echo "[5/5] Running binary headless smoke check (--offline)..."
cargo run --quiet --offline -p irc-ui --bin zirc -- --version
cargo run --quiet --offline -p irc-ui --bin zirc -- --headless-smoke

echo "=========================================="
echo " ALL VERIFICATION CHECKS PASSED (OFFLINE)"
echo "=========================================="

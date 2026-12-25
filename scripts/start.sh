#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

# arb_control supervises sibling executables; build every binary so none can
# be left at an older version after pulling source changes.
cargo build --release --locked --bins

exec "$ROOT/target/release/arb_control"

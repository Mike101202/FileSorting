#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

# arb_control supervises sibling executables; build every supervised service binary so none can
# be left at an older version after pulling source changes.
cargo build --release --locked \
  --bin arb_control \
  --bin arb_configure \
  --bin arb_catalogue \
  --bin arb_setup \
  --bin market_collector \
  --bin arb_engine \
  --bin explorer

exec "$ROOT/target/release/arb_control"

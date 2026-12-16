#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

if [[ ! -f normalized_market_data/markets.jsonl ]]; then
  echo "Missing normalized_market_data/markets.jsonl" >&2
  echo "Run the catalogue/normalization preparation first; see docs/RUN_DISCOVERY.md." >&2
  exit 2
fi
if [[ ! -f normalized_market_data/exchange_asset_registry.jsonl ]]; then
  echo "Missing normalized_market_data/exchange_asset_registry.jsonl" >&2
  echo "Build the exchange asset registry first; see docs/RUN_DISCOVERY.md." >&2
  exit 2
fi

export CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-2}"
export CARGO_INCREMENTAL=0
export CARGO_PROFILE_RELEASE_DEBUG=0
export CARGO_PROFILE_RELEASE_STRIP=symbols
export ARB_FEED_DATA_DIR="${ARB_FEED_DATA_DIR:-data}"
export ARB_ENABLE_REST_DISCOVERY="${ARB_ENABLE_REST_DISCOVERY:-1}"
mkdir -p "$ARB_FEED_DATA_DIR/feed_health"

echo "Building the monitor-only market collector..."
cargo build --release --locked --bin market_collector

echo "Starting public market-data collection."
echo "Press Ctrl-C to stop. No private API credentials or trading endpoints are used."
exec ./target/release/market_collector

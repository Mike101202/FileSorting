# Arbitrage engine — current implementation

This branch extends the existing project work; it does not replace the REST collector or raw exchange catalogues.

## Inputs already produced by the project

- orderbooks_*.jsonl: JSONL output from exchange_book_probe; the importer reads the full raw_payload.bids and raw_payload.asks depth, not just the top-five display fields. It also accepts the normalised {market,bids,asks,received_at_ms} shape.
- normalized_market_data/markets.jsonl: existing 17,351-record market catalogue; used to admit only recognised spot/tradable markets and extract common market constraints.
- asset_registry.jsonl: explicit exchange-code to canonical-asset mappings. Cross-venue matching is blocked unless identity is marked verified and class is crypto or stablecoin. This prevents ticker-only false matches and excludes fiat/unknown assets.
- fee_registry.json: account/venue taker rates. Only verified rates with output-asset fee convention are currently admitted by the first simulator.
- treasury.json: venue-specific available balances. Assets held at different venues are not treated as interchangeable.

Raw catalogues and existing collector output are inputs and should remain immutable.

## Implemented modules

| Module | Responsibility |
|---|---|
| assets | Verified canonical identity, asset class and denomination scale |
| market_registry | Spot/tradable eligibility and extraction of amount/price increments and minimum/maximum constraints |
| feed | Normalised snapshot/delta events, local book store, sequence/checksum invalidation and per-venue retry supervisor interface |
| execution | Decimal depth consumption, individual fills, VWAP, unfilled amount, slippage and market constraints |
| fees | Versionable fee registry and fail-closed fee verification |
| direct | Cross-exchange direct opportunity evaluation with verified asset identity and pre-positioned inventory at both venues |
| route | Same-venue cycles, 2–5 trading legs, using actual simulated output from each preceding leg |
| treasury | Separate venue/asset balances, reservations and fill balance movements |
| ripple | Independent up/down market-shock detection |
| journal / monitor | Append-only JSONL journal and complete-line byte-offset reader |
| risk | Fail-closed stop, freshness, balance, fee, notional and return gates |
| reconcile | Fill-ID deduplication and expected-versus-actual fee variance |

## Research patterns incorporated

- NautilusTrader: event-driven boundaries and deterministic live/replay calculations.
- Hummingbot: connector isolation, fill deduplication and actual-fee reconciliation.
- HftBacktest / ABIDES / OrderBookSim: execution realism, depth, latency and replay as separate concerns.
- SteveParadox: Rust spot route scanning and depth-aware triangular paths.
- AlexSilka: exchange-independent models, Decimal arithmetic, parallel-leg risk and orphan exposure concepts.
- rust-orderbook-feed: sequence/checksum invalidation and resynchronisation.
- Arbitrage Inspector: graph-oriented route discovery.

These are design references, not dependencies copied wholesale.

## Run the current historical monitor

From the repository root, after placing the existing project data/configuration files alongside the checkout:

    cargo run --release --bin arb_engine -- \
      orderbooks_20261212T080000Z.jsonl \
      fee_registry.json \
      treasury.json \
      asset_registry.jsonl \
      normalized_market_data/markets.jsonl

Arguments are, in order: book JSONL, fee registry, treasury, verified asset registry, normalised market registry.

The examples fee_registry.example.json, treasury.example.json and asset_registry.example.jsonl are templates only. The example asset mappings are deliberately unverified; do not change that flag until the identity has been checked. The engine will correctly produce no executable cross-venue candidate where fees, identity, market status or balances are unknown.

## Important implementation boundary

This is a monitor/replay and simulation engine. It does not submit live orders. The feed supervisor and normalised snapshot/delta contract are present, but the production WebSocket adapters for all 13 venues, REST bootstrap/resync wiring, full fee-currency handling (base/quote/third-token), transfer-aware multi-venue paths, incremental dependency-indexed route recalculation, and live order state machine still need implementation. The existing eight-venue REST feed remains the proven data source and is now directly importable. No handshake-only diagnostic is treated as a market-data feed.

# Multi-exchange crypto arbitrage engine (Rust)

This repository contains the market-data collector and the event-driven arbitrage engine. The original REST snapshot collector remains available as the historical data baseline; the continuous engine is a separate binary built around the existing exchange catalogue and asset identity work.

## Operating model

- The codebase has adapter support for 23 venues: 13 established multiplexed/native WebSocket venues plus 10 additional CCXT Pro venues. A venue only starts feeds when its markets are present in the normalized market catalogue; the current catalogue may contain fewer than 23 venues. The additional 10 use one connection per selected market, with a default cap of five markets per venue; these are real WebSocket feeds but are not yet multiplexed.
- CCXT Pro multiplexed WebSocket adapters for Binance, Bybit, Bitget, OKX, KuCoin and Crypto.com. Native WebSocket adapters cover Coinbase Exchange, Kraken, Gate.io, Bitstamp, CoinJar, BTC Markets and MEXC. MEXC uses its native Protobuf depth feed, with up to 30 markets per connection and REST snapshot/version alignment.
- All eligible spot crypto/crypto markets are loaded from the existing normalized catalogue. Stablecoins remain eligible; fiat quote and base currencies are excluded. No fixed coin or quote whitelist is applied by the engine.
- Per-venue feeds are independent and reconnect independently. The market-data event loop journals snapshots, deltas and adapter faults.
- Books are sequence/checksum gated where the venue adapter supplies those controls. Invalid or incomplete books are rejected; a sequence gap moves the book to recovery rather than silently accepting corrupted depth.
- Direct cross-exchange opportunities are split into two views: inventory-funded candidates use the real treasury; a separate research scan tests 1%, 5%, 10%, 25%, 50% and 100% of visible depth under an explicit pre-positioned-inventory assumption. Both use market rules, VWAP/depth and fee currency. Unknown fees and unverified asset identities block cross-exchange calculations; estimated fees can rank research candidates but cannot pass the paper risk gate.
- Same-venue conversion cycles of two to five trading legs are implemented and can be enabled with `ARB_ENABLE_CYCLE_SCAN=1`. A separate cross-venue route search now treats verified withdrawals/deposits as explicit graph edges, prices their fees and delays, and can be enabled with `ARB_ENABLE_TRANSFER_SCAN=1` (up to five trading legs and four transfer hops).
- The ripple engine is a separate journal consumer from the direct and transfer-aware opportunity monitor. It records per-market shocks even before identity mapping is complete, and only joins cross-market/cross-venue responses when both asset identities are verified. Its observations are empirical; no fixed causal relationship is assumed.
- Append-only JSONL journals preserve market events (including adapter payloads), exchange and local receive timestamps, sequence context and a monotonic ingest clock. A byte-offset monitor reads complete new events independently; the journal repairs only an incomplete trailing line after a crash.
- Live order placement is intentionally not implemented. The default mode is monitor-only, with the stop-new-trades switch engaged. Paper execution additionally requires positive `ARB_MAX_ROUTE_NOTIONAL` and `ARB_MAX_SINGLE_VENUE_EXPOSURE` limits; both default to zero and therefore fail closed.

## Additional CCXT Pro WebSocket venues

WOO X is deliberately excluded from this CCXT Pro group: its current API requires an account API key/secret, and its WebSocket V2 was decommissioned on 19 November 2026. It needs a dedicated authenticated WebSocket V3 adapter rather than an unauthenticated CCXT Pro V2 feed.

The live engine and collector launch CCXT Pro order-book streams for BingX, Bitfinex, Bitrue, Bitvavo, LBank, Phemex, Poloniex, Toobit, Upbit and WhiteBIT. Each selected market currently has its own exchange instance and WebSocket connection. The default is five selected markets per venue (up to 50 additional connections across all ten venues); this is a conservative bring-up cap, not a liquidity ranking or a statement of exchange subscription limits.

Market selection currently prioritises major base assets and common stablecoin/fiat quote markets because the normalized market catalogue does not yet provide a consistent cross-venue 24-hour turnover measure. It must not be described as volume-ranked. Override a venue's cap with `ARB_WS_MAX_MARKETS_<VENUE>` (1–200). Before increasing the cap, validate the venue's connection/subscription limits and monitor reconnects, message rates and stale books.

The collector reconnects each stream independently with exponential backoff and quarantines a venue's books after feed faults. The public smoke-test binary checks two successive order-book updates without credentials or trading:

```bash
cargo run --release --bin exchange_ws_smoke
```

This validates connectivity and basic top-of-book sanity; it does not prove checksum verification, full-depth correctness, sustained uptime, fee eligibility or executable liquidity. The normal CI job runs this probe against all ten venues.

## Public feed smoke test

Before running the full engine, validate the exchange feeds without account credentials or trading. Use the selected market list so the collector does not subscribe to the entire catalogue:

```bash
ARB_FEED_DATA_DIR=data/feed_smoke \
cargo run --release --bin market_collector -- \
  data/setup/selected_markets.jsonl \
  normalized_market_data/exchange_asset_registry.jsonl
```

Leave it running for 10–15 minutes, then stop it with Ctrl+C. It writes isolated test data under `data/feed_smoke/`:

- `live_events.jsonl` — raw normalised snapshots, deltas, heartbeats and faults.
- `live_books.jsonl` — validated reconstructed books.
- `feed_health/status.jsonl` — per-venue message rates, faults, stale books, queue capacity and exchange-to-local-receive latency statistics.

The latency metric includes exchange clock skew; negative samples are counted separately. Check that all expected venues are receiving snapshots and continuing deltas, that active markets keep receiving deltas, that stale-book counts are explainable by quiet pairs, and that there are no repeated sequence-gap or reconnect faults. This test uses public market data only and places no orders. The collector also writes a durable `live_events.jsonl` journal for multi-day analysis.

## Multi-day public-feed benchmark

After a successful short smoke test, run the collector on the dedicated fibre-connected test machine for 72 hours to seven days. No exchange API keys, account balances or trading permissions are needed. Keep the process running and retain the entire `data/` directory for replay and analysis.

When the run is stopped, generate a per-venue benchmark report:

```bash
cargo run --release --bin benchmark_report -- \
  data/live_events.jsonl \
  data/benchmark_report.json
```

The report includes event counts, feed faults, observed run span, exchange-timestamp-to-local-receipt latency percentiles (p50/p95/p99), negative clock-skew samples, and per-market update interval statistics. Quantiles use a deterministic reservoir capped at 100,000 samples per venue; sample counts are included in the report, while counts, means and extrema use every valid observation. An unterminated final journal record is ignored. It deliberately does not label exchange timestamp latency as pure network latency: exchange clock synchronisation and feed publication delay are included. Periodic status records in `data/feed_health/status.jsonl` provide the live operational view while the collector is running.

The benchmark report is descriptive, not proof of executable profit. Profitability testing must additionally use simultaneous valid order books, full available depth, market rules, conservative fee scenarios and inventory/rebalancing assumptions. Public data alone cannot verify account-specific fees or available balances.

## Existing data files

Keep the collected and normalized JSON files in place. The runtime expects:

- `normalized_market_data/markets.jsonl` — normalized native spot-market catalogue produced by `normalize_markets.py` (the older `market_eligibility.jsonl` name remains a fallback).
- `normalized_market_data/exchange_asset_registry.jsonl` — exchange-code inventory used only for feed filtering and fiat exclusion.
- `asset_registry.jsonl` — separate curated asset-identity register used for cross-venue comparisons. It must contain verified canonical mappings; the exchange inventory is not a substitute.
- `config/fees.json`
- `config/treasury.json`
- `config/trade_control.json`

Set `ARB_DATA_DIR` if these files are stored outside the repository (the earlier collector/normaliser data may remain in `~/Downloads/arbitrage/arb14_exchange_sweep`). The JSONL files are inputs, not disposable build artifacts. The engine does not regenerate or overwrite them. The runtime reads the exchange-code inventory separately from the curated identity registry. The separately collected `asset_metadata_20261214_033555.jsonl` can be supplied with `ARB_ASSET_METADATA`; it is indexed into `data/transfer/` without being treated as proof of asset identity.

The curated `asset_registry.jsonl` is deliberately separate from the exchange-code inventory. Start from `asset_registry.example.jsonl` only as a schema example, then add reviewed mappings for each venue/asset. The engine will collect market data with the exchange inventory even when no identities are verified, but it will not report cross-venue opportunities until the curated register is populated. The feed inventory and curated identity registry are deliberately separate. The feed inventory lets the collector subscribe to the full non-fiat spot universe. The curated `asset_registry.jsonl` controls cross-exchange joins and must distinguish candidate ticker matches from verified identity mappings. If it is absent, per-market monitoring and shock detection still run, but direct cross-exchange profitability and transfer-route matching remain disabled. Do not mark a match verified merely because two exchanges use the same ticker. Wrapped assets, bridged tokens and contract variants need their own identity/chain treatment.

## Asset metadata and identity

Run the public metadata pipeline from the repository root:

```bash
cargo run --release --bin asset_metadata_collector
cargo run --release --bin asset_metadata_normalizer
python3 enrich_asset_names.py
python3 build_exchange_asset_registry.py
```

The collector also retrieves Crypto.com public instrument metadata and extracts spot base/quote currencies; it does not infer wallet networks from trading instruments. Binance capital configuration, Bybit coin/network information, OKX currency configuration and Crypto.com wallet network data require authenticated access. The display-name enrichment compares exchange metadata with CoinPaprika and CoinLore catalogues. A unique symbol/name candidate may fill a missing display label, but it never verifies an asset identity or creates a canonical cross-exchange mapping. Ambiguous symbols remain unassigned. CoinLore reference data is provided by [CoinLore](https://www.coinlore.com/); retain this attribution when redistributing derived catalogue data.

## Fee registry

`config/fees.json` uses a top-level `venues` map. Each venue record supports:

- `taker_rate` and `maker_rate` as decimal fractions (0.001 = 0.10%)
- `confidence` (`verified`, `estimated`, `unknown`), the backward-compatible `verified` flag, and `fee_currency` (`input`, `output`, `base`, `quote`, or a configured third-token fee)
- account tier, source, effective dates and version
- fee rounding increment, minimum fee, third-token conversion rate
- per-market taker-rate and fee-currency overrides

Estimated schedules can rank research candidates and are labelled on each simulated conversion. Only verified rates can pass the paper-trading risk gate. Do not set `verified: true` until the rate and fee currency are confirmed for the actual account, market and fee tier. Actual fills must be reconciled against these expected fees; the reconciliation ledger is part of the engine model.

## Treasury

`config/treasury.json` stores balances keyed as `VENUE|ASSET`, each with `total`, `available`, `reserved`, `in_flight` and `updated_at_ms`. Direct cross-exchange calculations are inventory-aware: quote currency must be available at the buy venue and base currency at the sell venue. Do not treat a paper/test balance as real inventory.

## Explorer: live market-screening dashboard

Explorer is a read-only browser dashboard for comparing live order books across
selected exchanges and pairs. It does not place orders or change Trade-mode
market selections.

### Prepare the market catalogue first

From the repository root, run:

```bash
cargo run --release --bin arb_catalogue
```

This collects and normalises the public spot-market catalogues and builds
`normalized_market_data/markets.jsonl` and
`normalized_market_data/exchange_asset_registry.jsonl`. Review the catalogue
and asset-identity audit before relying on cross-exchange comparisons. Explorer
cannot create these prerequisite files itself.

### Start Explorer

Use two terminals, both opened in the repository root.

**Terminal 1 — market-data collector:**

```bash
cargo run --release --bin market_collector
```

**Terminal 2 — Explorer dashboard:**

```bash
cargo run --release --bin explorer
```

Then open [http://127.0.0.1:8787](http://127.0.0.1:8787) in your browser
(or use the address printed by Explorer).

Start the collector before Explorer. The collector writes validated order
books to `data/live_books.jsonl`; Explorer reads new records from that file.
Explorer starts at the end of the file and does not treat old records as live
data. Keep both processes running while using the dashboard.

For dashboard controls, scoring intervals, feed freshness, score persistence
and the configurable gross-spread cutoff, see
[docs/EXPLORER.md](docs/EXPLORER.md). The cutoff is currently operator-set;
it is not an automatic account-specific fee calculation. Do not expose the
unauthenticated dashboard to the public internet.

---

## Run on Linux

From the repository root:

```bash
cargo run --release --bin arb_engine
```

To replay the already-collected REST JSONL snapshots (all depth returned by each endpoint; some endpoints supplied top-five only) through the same book store, fee simulator and ripple path:

```bash
cargo run --release --bin arb_engine -- --replay /path/to/orderbooks_20261212T082020Z.jsonl
# or the earlier 14-venue collector session:
cargo run --release --bin arb_engine -- --replay /path/to/orderbooks_20261213T082642Z.jsonl
```

Replay requires the normalized market catalogue and exchange-code inventory under `ARB_DATA_DIR`; the curated identity registry is optional but required before cross-exchange joins are enabled. It accepts both the eight-venue probe schema and the earlier 14-venue REST sweep schema, resolves legacy coin/quote records to native market IDs from the catalogue, and uses the recorded receive timestamps. Older books naturally age out rather than being compared as if they were simultaneous.

Optional settings:

- `ARB_DATA_DIR=/path/to/data`
- `ARB_ASSET_METADATA=/path/to/asset_metadata_20261214_033555.jsonl`
- `ARB_MIN_NET_RETURN_PCT=0.20`
- `ARB_MAX_ROUTE_NOTIONAL=0` (maximum route notional in the route quote asset; zero keeps paper execution fail-closed)
- `ARB_MAX_SINGLE_VENUE_EXPOSURE=0` (maximum proposed notional per venue in the same quote asset; zero keeps paper execution fail-closed)
- `ARB_DEPTH_FRACTIONS=0.01,0.05,0.10,0.25,0.50,1.00`
- `ARB_SHOCK_THRESHOLD_PCT=0.35`
- `ARB_ENABLE_CYCLE_SCAN=1` (same-venue two-to-five-leg scan)
- `ARB_ENABLE_TRANSFER_SCAN=1` (cross-venue routes using only verified transfer edges)
- `ARB_ROUTE_SEED=1` (starting amount in canonical units for transfer-aware route research)

Output is appended beneath `data/`:

- `journal/market_events.jsonl`
- `opportunities/direct.jsonl`
- `opportunities/cycles.jsonl`
- `ripple/shocks.jsonl`
- `ripple/responses.jsonl`
- `opportunities/multi_venue.jsonl` (when transfer-aware route search is enabled)
- `orders/paper_orders.jsonl`
- `trade_history/fills.jsonl` — append-only normalized fills imported from exchange trade history (venue, account, trade/order IDs, market, side, liquidity, quantity, price, actual fee amount/currency, and optional expected fee).
- `reconciliation/fee_variances.jsonl` — rebuilt from the fill history at startup and updated as new fills arrive; duplicate venue/trade IDs are ignored.

The market event journal is append-only and suitable for independent monitoring, replay and later research. The arbitrage monitor and ripple monitor independently tail only new complete records from the current session; replay is explicit and uses the same calculation functions. Paper-mode balances are isolated from live inventory and resume from the latest successful paper-order snapshot in `data/orders/paper_orders.jsonl`. Paper fills are also tracked by venue, symbol, side and price level; later scans subtract previously simulated quantities, and the consumption ledger is reconstructed from the order journal after restart. A price level releases its old consumption only after it disappears from the current book, so replenishment at an unchanged price is deliberately undercounted. Each completed pair and resulting inventory snapshot are synced to the order journal before the in-memory paper treasury advances. Paper execution selects one candidate size per venue pair using a convex profit-sensitive allocation curve: near-threshold returns target a small pool fraction and stronger returns target progressively more, capped at 50% by default. Configure `ARB_ALLOCATION_FULL_RETURN_PCT` (default `1.0`), `ARB_ALLOCATION_MIN_POOL_FRACTION` (default `0.01`) and `ARB_ALLOCATION_MAX_POOL_FRACTION` (default `0.50`). Candidate sizes remain in the research output; they are not stacked as multiple paper fills against the same book. Set `ARB_PAPER_RESET=1` for one startup to seed a fresh paper portfolio from the current treasury; unset it afterwards. Exchange timestamps, local receive timestamps and monotonic ingest time are stored separately.


## Actual fills and fee reconciliation

Append normalized exchange fills to `data/trade_history/fills.jsonl` (one JSON object per fill). The independent tailer reads only complete new lines and deduplicates on venue + account + trade ID. It rebuilds `data/reconciliation/fee_variances.jsonl` from the durable input history on startup, then appends new expected-versus-actual fee results while the market feeds continue.

Required fields:

- `venue`, `account`, `trade_id`, `order_id`, `market`
- `side`, `liquidity`, `quantity`, `price`
- `actual_fee`, `actual_fee_currency`, `received_at_ms`

If optional `expected_fee` and `expected_fee_currency` are absent, the reconciler derives the expected charge from the fee registry, native market, side, quantity, price and fill timestamp for both taker fees and maker rebates. Use decimal strings for monetary values. The output records the fee-confidence level; a missing schedule or currency mismatch is an exception, not silently treated as a match. The opportunity engine itself remains taker-only until passive fill probability is modelled. The fill file is an append-only input; do not edit or truncate it while the engine is running.

## Safety and implementation boundary

This is a market-data, monitoring, replay and paper-accounting engine. It does not place live orders, withdraw funds, transfer assets or read exchange API secrets. Live trading requires a separate execution adapter, account-specific balance and fee reconciliation, venue-specific order-state recovery, and explicit risk approval. Do not enable a live mode by changing a config string; no live order path exists.

The original REST collector's JSONL snapshots remain useful for offline replay and baseline comparison. A WebSocket HTTP 101 handshake alone is not considered a market-data feed: a venue is operational only after successful subscription and valid book updates.


### Live feed capability and health

The target is 13 venues and all 13 now have a feed path. CCXT Pro multi-symbol order books are enabled for Binance, Bybit, Bitget, Crypto.com, KuCoin and OKX. Native adapters cover Coinbase Exchange (public level2_batch), Kraken v2 (CRC32-validated L2), Gate.io (100-level snapshots), Bitstamp (full-book snapshots), CoinJar, BTC Markets and MEXC (Protobuf incremental depth, 30 subscriptions per connection, REST snapshot alignment). All feeds still require live validation.

The initial CCXT batch size is 20 markets per connection. Override per venue with `ARB_FEED_CHUNK_BINANCE`, `ARB_FEED_CHUNK_BYBIT`, `ARB_FEED_CHUNK_BITGET`, `ARB_FEED_CHUNK_CRYPTOCOM`, `ARB_FEED_CHUNK_KUCOIN`, `ARB_FEED_CHUNK_OKX`, `ARB_FEED_CHUNK_KRAKEN`, `ARB_FEED_CHUNK_COINBASE`, `ARB_FEED_CHUNK_BITSTAMP` or `ARB_FEED_CHUNK_GATE` (1–100). Set `ARB_EVENT_CHANNEL_CAPACITY` to tune the bounded event queue (1,000–500,000; default 50,000).

The collector writes periodic feed counters and health data to `data/feed_health/status.jsonl`. These settings are starting points, not claims about exchange-published subscription limits. Run a sustained soak and inspect event rates, queue pressure, reconnects and stale-book counts before increasing them.

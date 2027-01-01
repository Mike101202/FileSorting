# Integrated crypto arbitrage engine

This branch extends the existing project and preserves the successful REST collector and its raw data. It is not a replacement collector and does not modify the original catalogues.

## Existing data now consumed

- exchange_book_probe JSONL: importer accepts the original record shape and reads full raw_payload bids/asks, not just the top-five display fields. It also accepts normalised Book JSONL.
- normalized_market_data/markets.jsonl: existing market catalogue, used for spot/tradable filtering and common amount, price, minimum and maximum constraints.
- normalized_market_data/exchange_asset_registry.jsonl: existing exchange asset inventory. The collector uses it to exclude known fiat currencies while still collecting unverified crypto assets.
- asset_registry.jsonl: curated canonical asset registry for arbitrage evaluation. Trading comparisons require identity_verified=true and asset_class crypto or stablecoin. Ticker-only matches are never treated as proof. unit_scale supports exchange denomination differences.
- fee_registry.json: account/venue fee schedules with market overrides, effective dates, fee currency, third-token conversion, rounding and minimum fee.
- treasury.json: venue-specific available balances. Balances at different venues are not interchangeable.

## Programs

### market_collector

The target and implemented adapter registry contain 13 venues:
- CCXT Pro multi-symbol: Binance, Bybit, Bitget, OKX, KuCoin and Crypto.com.
- Native multiplexed WebSocket: Coinbase Exchange level2_batch, Kraken v2, Gate.io, Bitstamp, CoinJar, BTC Markets and MEXC. MEXC uses its native Protobuf aggregated-depth channel, groups up to 30 markets per connection, fetches REST snapshots after subscription, buffers early deltas, aligns versions and reconnects on sequence gaps.

The collector writes:
- data/live_events.jsonl — append-only raw normalised event journal, including separate exchange and local receive timestamps.
- data/live_books.jsonl — append-only full book snapshots for the independent monitor.

BTC Markets uses orderbookUpdate with sequence and CRC32 checksum validation. CoinJar uses the native_book channel and reconnects/rejoins on a stream failure. CCXT Pro maintains its exchange-specific order books and resynchronisation.

### arb_monitor

A separate process tails complete JSONL records using a byte offset. It evaluates:
- direct cross-exchange opportunities with verified asset identity, fee policy and pre-positioned inventory at both venues;
- same-venue cycles of two or three trading legs, using each leg's net output as the next leg's input and checking the starting treasury balance;
- market shocks, BTC-to-altcoin response timing and cross-venue reaction lags;
- opportunity open/update/expiry events, including observed duration and best net return.

It writes data/opportunities.jsonl. It does not block the collector.

### arb_engine

Historical monitor/replay mode for the existing exchange_book_probe snapshots. It accepts the original collector JSONL schema and uses the latest book per venue/native market for executable snapshot analysis, while replaying the event history for market-shock detection.

## Engine modules

| Module | Responsibility |
|---|---|
| assets / market_registry | Asset identity, fiat exclusion, stablecoin inclusion, spot eligibility, native symbol preservation and market rules |
| ccxt_feed / native_feed / feed | Six CCXT multi-symbol adapters, three native multiplexed adapters, bounded event flow, reconnect, book state, sequence and checksum invalidation |
| execution / fees | Decimal full-depth execution, per-fill fees in base, quote, input/output or configured third token, VWAP, slippage, market limits and fee-token balance checks |
| direct | Direct cross-exchange arbitrage, canonical asset equivalence and pre-positioned inventory |
| route | Same-venue cycles up to three legs with actual depth and fee output |
| transfer | Explicit network, withdrawal fee, minimum, maximum and delay model; not yet connected to route search |
| treasury | Venue/asset balances, reservations and fill movements |
| ripple / opportunity | Market shock detection, BTC-to-alt response study, cross-venue lag, opportunity persistence and expiry |
| journal / monitor | Append-only JSONL event history and independent complete-line tail reader |
| risk / orders | Fail-closed risk gate, persistent stop control and paper order lifecycle |
| reconcile | Fill-ID deduplication and expected-versus-actual fee variance |

## Research patterns incorporated

- NautilusTrader: event-driven boundaries and deterministic live/replay calculations.
- Hummingbot: connector isolation, fill deduplication and actual-fee reconciliation.
- HftBacktest, ABIDES and OrderBookSim: execution realism, depth, latency and replay as separate concerns.
- SteveParadox: Rust spot route scanning and depth-aware triangular paths.
- AlexSilka: exchange-independent models, Decimal arithmetic and parallel-leg risk.
- rust-orderbook-feed: sequence/checksum invalidation and resynchronisation.
- Arbitrage Inspector: graph-oriented route discovery.

These are design references, not dependencies copied wholesale.

## Commands

Historical snapshot analysis:

    cargo run --release --bin arb_engine -- \
      orderbooks_20261212T080000Z.jsonl \
      fee_registry.json treasury.json asset_registry.jsonl \
      normalized_market_data/markets.jsonl

Start live data collection:

    cargo run --release --bin market_collector -- \
      normalized_market_data/markets.jsonl \
      normalized_market_data/exchange_asset_registry.jsonl

Start the independent live monitor in another terminal:

    cargo run --release --bin arb_monitor -- \
      data/live_books.jsonl fee_registry.json treasury.json \
      asset_registry.jsonl normalized_market_data/markets.jsonl

The asset registry supplied to the collector can be unverified because it is only used to exclude known fiat. The registry supplied to arb_engine and arb_monitor must contain verified canonical mappings for every asset that can be traded. Unverified fees or assets fail closed. The example asset registry intentionally has identity_verified=false.

## Safety and current boundary

No live orders are submitted. The default execution mode is monitor-only and stop_new_trades is true.

The WebSocket adapter code has been authored but not yet compile-verified end-to-end against every venue. Exchange subscription limits, native CoinJar payload details and CCXT Pro runtime behaviour still need validation. The BTC Markets CRC32 path is implemented from its published checksum format.

Same-venue cycles and optional inventory-backed cross-venue routes with explicit transfer edges are implemented; transfer routes still need verified network-specific fee, minimum and delay data. Live scanning coalesces book events within each monitor batch, runs direct comparisons once per changed canonical market pair, cycle searches once per changed venue, and transfer-aware searches once per batch. It still scans the current eligible book set rather than maintaining a dependency-indexed incremental route graph. The paper order ledger and risk gate are present, but no live order API, exchange credentials, cancel/replace manager or exchange reconciliation loop is enabled.

## Feed capability audit — 14 December 2026

The previous collector launched `watch_order_book_for_symbols` against every CCXT Pro connector. That was not a valid assumption: CCXT implements this method only for a subset of connectors. The current adapter coverage is all 13 target venues: six multiplexed CCXT Pro adapters and seven native WebSocket adapters, including MEXC's native Protobuf stream:
- CCXT Pro multi-symbol: Binance, Bybit, Bitget, Crypto.com, KuCoin and OKX.
- Native multiplexed WebSocket: Coinbase Exchange level2, Kraken v2, Gate.io, Bitstamp, CoinJar and BTC Markets.
- MEXC: native Protobuf depth stream multiplexed in groups of up to 30 markets, with REST snapshot/version alignment and strict incremental sequence checks.

The initial multiplexed batch size is 20 markets per connection. It can be changed independently per venue with `ARB_FEED_CHUNK_<VENUE>` for the CCXT venues and native Kraken, Coinbase, Bitstamp and Gate.io adapters (valid range 1–100). MEXC uses its own `ARB_FEED_CHUNK_MEXC` setting (1–30, default 30) to respect its 30-subscription connection limit. These are conservative starting values, not claimed exchange limits. The event channel capacity is configurable with `ARB_EVENT_CHANNEL_CAPACITY` (1,000–500,000; default 50,000).

The collector now:
- Uses Coinbase Exchange's native multi-product public level2_batch WebSocket channel with snapshot-plus-delta book maintenance and heartbeat subscription. This channel has no per-update sequence field in its payload, so reconnects reseed from a new snapshot.
- Uses Bitstamp's native full order-book WebSocket channel, with multiple markets multiplexed over each socket.
- Uses a native Kraken v2 multiplexed L2 book adapter (depth 100) with per-symbol snapshots, incremental updates, top-10 CRC32 validation and explicit depth trimming.
- Uses Gate.io's native spot.order_book channel for 100-level full snapshots at the 100 ms update interval, multiplexing multiple pair subscriptions over each connection.
- Creates output directories before opening append-only journals.
- Writes periodic per-venue counters, last-event age, fault count, last fault, validated/stale-book counts, queue capacity and exchange-to-local-receive latency statistics to `data/feed_health/status.jsonl`. Negative latency samples are counted separately because exchange clock skew can make this metric negative.
- The main event journal drains queued bursts and writes JSONL records in bounded batches, capturing each event's monotonic ingest timestamp before the batched write.
- Uses local receive time separately from the exchange timestamp for BTC Markets events.
- Includes published BTC Markets checksum regression vectors.
- Uses the CoinJar `native_book:` channel, which is the documented full native order book channel. The 30-second Phoenix heartbeat remains below the documented 45-second timeout.

Important: this is a capability correction and instrumentation pass, not a claim that all 13 venues are now online. MEXC now uses a native multiplexed Protobuf adapter. All 13 feed paths need actual subscription, message-rate, disconnect and stale-book measurements on the target network. The native BTC Markets and CoinJar protocols also need live validation.

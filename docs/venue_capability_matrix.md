# Venue capability matrix

**Status:** source-level capability inventory. It is not proof of live feed acceptance.  
**Last reconciled:** 17 December 2026, architecture-rebuild branch.

## Integration counts

Cargo enables 23 CCXT exchange implementations. CoinJar has a separate native adapter. This is 24 integrations represented in project configuration/source, not 24 proven working exchange feeds.

The collector's launch plan is:
- 6 CCXT Pro multiplexed WebSocket venues.
- 7 native WebSocket venues.
- 10 additional venues handled by either bounded single-symbol CCXT Pro WebSockets or (when ARB_ENABLE_REST_DISCOVERY=1) low-frequency REST snapshot pollers. These two modes are mutually exclusive to avoid duplicate feeds.
- No live order placement.

A launcher/task being present is not evidence that a subscription succeeded. Runtime evidence must include a valid book snapshot, subsequent updates where supported, health and reconnect behaviour.

## Multiplexed WebSocket feeds

| Venue | Adapter | Notes |
|---|---|---|
| Binance | CCXT Pro multi-symbol | Chunked subscriptions; connection and message quotas must be observed. |
| Bybit | CCXT Pro multi-symbol | Chunked subscriptions; public spot endpoint. |
| Bitget | CCXT Pro multi-symbol | Chunked subscriptions; keep below per-connection channel/message quotas. |
| Crypto.com Exchange | CCXT Pro multi-symbol | CCXT Pro order-book path; verify book continuity and rate behaviour. |
| KuCoin | CCXT Pro multi-symbol | API generation and public token/endpoint rules must match current documentation. |
| OKX | CCXT Pro multi-symbol | Subscription request quota and heartbeat behaviour apply. |

## Native WebSocket feeds

| Venue | Adapter | Notes |
|---|---|---|
| Coinbase Exchange | Native WebSocket | Level 2 batch and heartbeat channels. |
| Kraken | Native WebSocket v2 | L2 book checksum handling and regression tests. |
| Gate.io | Native WebSocket | Current adapter uses order-book snapshots; confirm whether delta reconstruction is required for the chosen observation use. |
| Bitstamp | Native WebSocket | Per-market order-book channel. |
| CoinJar Exchange | Native Phoenix WebSocket | Heartbeat required; confirm the user's product/account is CoinJar Exchange. |
| BTC Markets | Native WebSocket | Order-book update parsing and checksum tests. |
| MEXC | Native Protobuf depth feed | REST snapshot alignment and versioned delta handling. |

## Additional CCXT venues: mutually exclusive runtime modes

| Venue | CCXT feature | Single-symbol WS mode | REST snapshot mode |
|---|---|---|---|
| BingX | bingx | Yes | Yes |
| Bitfinex | bitfinex | Yes | Yes |
| Bitrue | bitrue | Yes | Yes |
| Bitvavo | bitvavo | Yes | Yes |
| LBank | lbank | Yes | Yes |
| Phemex | phemex | Yes | Yes |
| Poloniex | poloniex | Yes | Yes |
| Toobit | toobit | Yes | Yes |
| Upbit | upbit | Yes | Yes |
| WhiteBIT | whitebit | Yes | Yes |

Single-symbol WebSocket mode is bounded to five markets per venue by default. It uses a static asset/quote priority list because the catalogue does not yet provide comparable liquidity ranking. This is a sample, not full-market coverage.

REST snapshot mode discovers active spot markets from each venue's live CCXT catalogue and polls one market at a time per venue. Default delay is 1,000 ms after each request, configurable through ARB_REST_POLL_INTERVAL_MS_<VENUE> within 250..60000 ms. CCXT's own rate limiter also applies. REST snapshots are discovery inputs, not continuous streams or execution-grade data. REST mode is enabled by setting ARB_ENABLE_REST_DISCOVERY=1; the supplied run script enables it by default.

WOO is **not** in the enabled CCXT feature list in the current Cargo.toml and has no adapter in either additional-feed launcher. Do not count it as an implemented feed.

## Other previously discussed candidates

Independent Reserve, HTX, WEEX and XT.com remain candidate research items, not active adapters in the current Cargo configuration. Coinmill's exact exchange/service identity must be confirmed before treating it as a venue. Revolut must not be assumed to provide a conventional public exchange order-book API.

## Required evidence states

For every venue and market, record these states independently:

1. Catalogue source known and current.
2. CCXT/native adapter implementation present.
3. Launcher wired for the selected runtime mode.
4. Connection/handshake succeeded.
5. Subscription accepted.
6. First valid snapshot received.
7. Subsequent updates received (where the channel provides them).
8. Snapshot/delta sequence or checksum validation passed.
9. Reconnect/resnapshot recovery passed.
10. Bounded soak test passed with measured staleness, faults, latency, rate-limit events and resource use.

Do not promote a venue from one state to the next based on a Cargo feature, startup banner, task count or HTTP 101 response.

## Local verification

From the repository root:

```sh
cargo fmt --all -- --check
cargo check --locked --all-targets
cargo test --locked --all-targets
cargo clippy --locked --all-targets --all-features
python3 -m py_compile normalize_markets.py build_exchange_asset_registry.py enrich_asset_names.py scripts/discovery_report.py
```

A successful build/test run does not replace a live public-feed soak test. The current collector is monitor-only and does not submit orders.


## Latest network smoke evidence

The GitHub Actions public WebSocket smoke probe on 17 December 2026 returned valid two-update books for BingX, Bitfinex, Bitrue, Bitvavo, Phemex, Poloniex, Toobit, Upbit and WhiteBIT. LBank timed out twice on a 20-second probe and was marked failed by that run. This is a failed probe from the GitHub runner's network/location; it does not establish whether the cause is endpoint availability, regional routing, exchange-side behaviour or adapter handling. Do not count LBank's single-symbol WebSocket path as accepted until it passes again on the target network. The standard discovery launcher defaults to the REST snapshot path for the ten additional venues, including LBank.

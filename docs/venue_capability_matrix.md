# Venue capability matrix

Internal engineering note. This file is deliberately separate from the public README.

## Scope count

The current dependency configuration enables 23 CCXT exchange implementations. CoinJar is implemented as a native venue adapter, giving 24 venue integrations represented in the project configuration.

That count must not be confused with live market-data coverage:

- **13 venues have a launched streaming market-data path** in the current engine.
- **11 additional venues are enabled as CCXT exchange implementations in Cargo**, but are not yet connected to a running market-data adapter in `market_collector`.
- No venue has live order placement enabled. The engine remains monitor/paper-only.

## Streaming paths currently launched

| Venue | Market-data path |
|---|---|
| Binance | CCXT Pro multi-symbol order book |
| Bybit | CCXT Pro multi-symbol order book |
| Bitget | CCXT Pro multi-symbol order book |
| OKX | CCXT Pro multi-symbol order book |
| KuCoin | CCXT Pro multi-symbol order book |
| Crypto.com Exchange | CCXT Pro multi-symbol order book |
| Bitstamp | Native WebSocket |
| Coinbase Exchange | Native WebSocket |
| Kraken | Native WebSocket v2 |
| MEXC | Native Protobuf depth feed |
| Gate.io | Native WebSocket |
| CoinJar | Native Phoenix WebSocket |
| BTC Markets | Native WebSocket with checksum validation |

These paths are implemented in `src/engine/ccxt_feed.rs` and `src/engine/native_feed.rs`. They still require live subscription, continuity, reconnect, stale-book and message-rate validation on the deployment network.

## Additional CCXT exchange implementations enabled in Cargo

| Venue | Cargo feature | Runtime market-data adapter |
|---|---|---|
| BingX | `bingx` | Not wired |
| Bitfinex | `bitfinex` | Not wired |
| Bitrue | `bitrue` | Not wired |
| Bitvavo | `bitvavo` | Not wired |
| LBank | `lbank` | Not wired |
| Phemex | `phemex` | Not wired |
| Poloniex | `poloniex` | Not wired |
| Toobit | `toobit` | Not wired |
| Upbit | `upbit` | Not wired |
| WhiteBIT | `whitebit` | Not wired |
| WOO | `woo` | Not wired |

The Cargo feature means the CCXT crate is built with that exchange implementation. It does **not** mean that this engine currently subscribes to its market data, validates its book sequence/checksum, or can trade on it. These 11 must not be presented as live feeds until an adapter is implemented, registered, and tested.

## Required admission checklist for each additional venue

1. Confirm current spot-market availability and applicable account/jurisdiction eligibility.
2. Confirm public market-data endpoint, authentication requirements, subscription limits and rate limits from official documentation.
3. Implement snapshot and delta parsing, exchange timestamps, local monotonic receive timestamps, sequence/checksum handling where supplied, and reconnect/resnapshot behaviour.
4. Add deterministic parser and sequence-gap regression tests using documented or captured fixtures.
5. Add the adapter to the runtime launcher and capability registry. A dependency feature alone is insufficient.
6. Run a live public-feed soak test and record message rate, reconnects, stale-book time, sequence faults and clock skew.
7. Before any account integration, separately verify spot trading permissions, order rules, fee schedule, deposit/withdrawal availability and supported transfer networks.

## Local verification commands

Run from the repository root:

```bash
cargo fmt --all -- --check
cargo check --locked --all-targets
cargo test --locked --all-targets
cargo clippy --locked --all-targets --all-features
```

A successful build does not substitute for the live-feed soak test. The live engine currently does not submit orders.

# 14-exchange public order-book sweep (Rust)

A fresh standalone REST snapshot collector. It uses public market-data endpoints only: no API keys, no account access, and no order placement.

## Exchanges configured

Original comparison venues: Binance, Bybit, Kraken, Bitstamp, CoinJar, Bitget, Coinbase, OKX.
Added venues: MEXC, Gate.io, KuCoin, Crypto.com Exchange, BTC Markets, Independent Reserve.

## Assets / quote currencies

BTC, ETH, SOL, XRP, DOGE, ADA, LTC. Quote mapping intentionally mirrors the earlier experiment where possible: USDT on Binance/Bybit/Bitget/OKX/MEXC/Gate/KuCoin/Crypto.com; USD on Kraken/Bitstamp/Coinbase/Independent Reserve; AUD on CoinJar/BTC Markets.

## Install and run (Linux)

Install Rust if needed, then:

```bash
cd arb14_exchange_sweep
cargo build --release
./target/release/arb14_exchange_sweep
```

To take repeated rounds:

```bash
./target/release/arb14_exchange_sweep 10
```

Each round writes an `orderbooks_<UTC timestamp>.jsonl` file in the current directory. The program prints the first bid/ask and request duration for each parsed book.

## Important limitations

- This is a new implementation, not a continuation of the previous compiled binary. It has not been tested against your account/network in this environment.
- Exchange APIs and regional access can change. Some endpoints or pair listings may reject a market; those failures are recorded rather than silently treated as valid books.
- CoinJar, BTC Markets and Independent Reserve response schemas may require adjustment if their current public endpoints differ from the parser assumptions. A returned HTTP 200 is not by itself proof that the parser understood the book; inspect `ok` and the `error` fields.
- Kraken's response parser extracts the first result object; pair aliases may vary. BTC is mapped to XBT.
- The initial implementation does not yet calculate cross-exchange arbitrage, fees, AUD/USD/USDT conversions, synchronised WebSocket books, or executable multi-arm allocations. It is a data-collection baseline.
- REST requests run concurrently but are not simultaneous. Request timestamps and elapsed durations are recorded.

## Output schema

Each JSONL record includes exchange, coin, quote, request/receive timestamps, elapsed milliseconds, parse status, top bid/ask, parsed depth arrays, error and raw response. Keep the raw response for parser verification and replay.

A second file, `opportunities_<UTC timestamp>.csv`, lists positive best-ask-to-best-bid differences between different venues for the same coin and same quote currency. These are gross screening candidates only, not confirmed profitable trades: no fees, depth matching, FX conversion, inventory constraints, or latency alignment is applied.

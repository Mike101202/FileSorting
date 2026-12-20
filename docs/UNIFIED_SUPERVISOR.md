# Unified supervisor

The consolidated application has one HTTP entry point. Build all service binaries once:

```bash
cargo build --release --locked --bins
```

Then launch only the supervisor:

```bash
./target/release/arb_supervisor
```

Open `http://127.0.0.1:8766`.

The supervisor reads the full spot-market catalogue at
`normalized_market_data/markets.jsonl` and the verified exchange asset
registry at `normalized_market_data/exchange_asset_registry.jsonl`.
The HTTP page lets the operator choose exchanges and assets and saves
`config/setup.json`. On Start, `arb_setup` generates
`data/setup/selected_markets.jsonl`, then the supervisor starts:

- `market_collector`: selected public order-book feeds and feed health.
- `arb_engine`: the earlier direct/cycle/multi-venue arbitrage scanner and
  paper/research analysis.
- `explorer`: the separate Explorer scoreboard interface on localhost port 8787.

The scanner and Explorer remain separate sections in the same supervisor page.
Stop terminates all three managed services. The supervisor binds to localhost
only. Live order placement, withdrawals and transfers remain disabled.

Required local catalogue and registry files must already exist; this application
does not invent missing exchange market or asset identity data. A selected
universe with no verified matching markets is rejected by `arb_setup`.

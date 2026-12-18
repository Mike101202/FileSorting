# Run ticker-first discovery and candidate verification

This guide describes the current working branch:

`work/arbitrage-discovery-execution`

The current milestone is public-market discovery and candidate verification. It does **not** place live orders.

## 1. Preserve your local work

Before switching branches or pulling:

```bash
git status --short
git branch --show-current
```

Commit or back up any local changes first. Do not use `git reset --hard`, `git clean` or overwrite untracked files as a shortcut.

Fetch and switch to the working branch:

```bash
git fetch origin
git switch work/arbitrage-discovery-execution
git pull --ff-only origin work/arbitrage-discovery-execution
```

If Git refuses because of local changes, stop and inspect them. Preserve local recovery files and metadata snapshots.

## 2. Check prerequisites

```bash
rustc --version
cargo --version
python3 --version
```

Use the committed `Cargo.lock`; do not run `cargo update` for this test.

## 3. Prepare the market catalogue and asset identities

Use the setup and preparation sequence in [INITIAL_SETUP.md](INITIAL_SETUP.md). At minimum:

```bash
cargo run --release --locked --bin arb_configure
# Open http://127.0.0.1:8765, select venues/assets, save, then Ctrl-C.
cargo run --release --locked --bin arb_catalogue
```

Review the catalogue and asset identity reports before relying on cross-venue comparisons. If asset metadata snapshots are missing or identity coverage is inadequate, run the metadata collection/normalisation pipeline described in [INITIAL_SETUP.md](INITIAL_SETUP.md).

Do not assume two tokens are identical because their tickers or display names match. Cross-exchange comparisons require verified canonical asset identity.

The engine also uses the configured fee, market and treasury registers. Keep `config/fees.json` and `config/treasury.json` under review. An empty fee register is not a zero-fee schedule.

## 4. Build and run the engine

Build all targets first:

```bash
cargo check --locked --all-targets
cargo test --locked
```

Then start the engine:

```bash
cargo run --release --locked --bin arb_engine
```

The ticker-first discovery path is started by the engine. It compares the latest bid/ask observations for matching base/quote pairs across supported venues and emits gross-spread candidates.

A gross spread is only a lead. It is not proof of executable arbitrage. Ticker discovery does not by itself establish sufficient market depth, fee-adjusted profitability, available account inventory, or the cost of restoring inventory.

## 5. Candidate-only depth verification

The candidate verifier requests REST depth only for the two markets involved in a promising ticker discrepancy. It then runs the existing execution simulator against the buy and sell books, applying the configured taker fee policies and market rules.

Depth verification requires a positive budget for the candidate's quote currency. Configure budgets as a JSON object in `ARB_DEPTH_QUOTE_BUDGETS`. For example:

```bash
export ARB_DEPTH_QUOTE_BUDGETS='{"USDT":"1000","USDC":"1000","USD":"1000","AUD":"1000"}'
cargo run --release --locked --bin arb_engine
```

These are example values only; set amounts appropriate to the intended test and the actual account/market. Do not apply one numeric budget indiscriminately to BTC-, ETH-, USD- and stablecoin-quoted markets. A quote currency omitted from the map is rejected rather than assigned a guessed amount.

Optional controls:

```bash
export ARB_MIN_GROSS_SPREAD_PCT=0.15
export ARB_TICKER_MAX_AGE_MS=3000
export ARB_DEPTH_MAX_AGE_MS=2000
```

The default gross spread threshold is 0.15 percent. Ticker and depth age settings are bounded by the program.

**Current limitation:** the repository's `config/fees.json` has previously been empty. With no resolvable fee policies, candidate depth verification correctly rejects candidates. Do not fill the register with guessed fees. Enter the actual account/venue/market schedule and record its source, tier and effective date.

## 6. Discovery feed design

The intended discovery architecture is ticker-first:

1. Subscribe to broad ticker/price updates where supported.
2. Normalise the pair and canonical asset identity.
3. Compare latest bid/ask prices across venues.
4. Queue only promising discrepancies.
5. Request depth for the two candidate markets.
6. Simulate the trade using fees and market rules.

Market-wide full order-book feeds are deliberately disabled by default in this path. Do not enable them across every market as a substitute for ticker discovery. The legacy full-book feed path can be explicitly enabled with `ARB_ENABLE_BOOK_FEEDS=1` for controlled testing where required.

A feed task starting or a WebSocket handshake succeeding is not proof of a healthy feed. Check actual received ticker events, timestamps, stale-data rejections, reconnects and venue rate-limit errors.

## 7. What the current verifier does not include

A successful candidate depth simulation is a two-venue, two-market trading-cost estimate. It is not the final system route profit.

It does not yet fully include:

- Account-specific available and reserved balances.
- Opportunity cost of inventory tied up on each venue.
- Eventual rebalance and transfer/network costs.
- Cross-currency funding costs.
- Tax/CGT effects.
- Latency, queue position and execution race risk.
- Multi-leg route completion and failure recovery.
- Live order submission or cancellation.

No live orders are submitted by this milestone. The engine must remain in discovery/monitoring mode until authenticated execution, partial-fill handling, cancellation, private fill reconciliation and recovery are implemented and tested.

## 8. Data and safety

Keep the normalized market catalogue, verified asset registry, fee register, treasury register and append-only trade history intact. Back up data before changing register formats or clearing any output.

Use separate output directories for separate research runs where supported. Do not delete historical trade or reconciliation records to make a test appear clean.

The next development stages are to validate live ticker coverage, make candidate depth requests efficient through persistent clients, populate verified fee and identity data, incorporate inventory/rebalancing costs, and complete the unified three-to-five-leg route evaluator.

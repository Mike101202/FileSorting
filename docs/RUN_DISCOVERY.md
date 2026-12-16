# Run the public market-data discovery collector

This is the first runnable milestone: public market-data observation only. It does not place orders, read account balances, deposit, withdraw, or transfer funds.

## 1. Preserve your existing working directory

Do not run git reset, git clean, or overwrite untracked files. The repository history includes local untracked recovery material that is not part of the GitHub branch. Make a separate copy/backup before switching branches or pulling changes.

The implementation is on the GitHub branch: architecture-rebuild.

## 2. Update the local checkout

From your existing project directory:

```bash
git status --short
git branch --show-current
git fetch origin
git switch architecture-rebuild
git pull --ff-only origin architecture-rebuild
```

If Git refuses to switch because of local changes, stop and inspect the changes. Do not discard them. Preserve the local untracked asset_metadata_v2, recovered_from_git_20261215, and src/bin/exchange_catalogue_collector.rs files.

## 3. Install/check prerequisites

On Zorin/Linux:

```bash
rustc --version
cargo --version
python3 --version
```

The project uses the committed Cargo.lock. Do not run cargo update for this test.

## 4. Prepare the public market catalogue

The catalogue collector reads config/setup.json. Create it from the example:

```bash
cp -n config/setup.example.json config/setup.json
```

Review config/setup.json. The example lists 13 public catalogue sources. This file controls which of those catalogue endpoints are fetched; it does not authorise trading.

Then run:

```bash
cargo run --release --locked --bin arb_catalogue
```

This downloads/normalises the public market catalogues and attempts to build the exchange asset registry. Check:

- market_catalogues/download_report.json
- normalized_market_data/normalization_report.json
- normalized_market_data/asset_identity_audit.json
- normalized_market_data/exchange_asset_registry.jsonl
- normalized_market_data/markets.jsonl

Do not continue if catalogue collection failed or either required JSONL file is missing/empty. Review unresolved asset identities. Unverified identity mappings are not proof that two exchange tickers represent the same asset.

## 5. Build and start discovery

The standard launcher builds the release binary with the locked dependencies and starts the monitor:

```bash
bash scripts/run_discovery.sh
```

The standard launcher enables the ten additional CCXT REST snapshot pollers by default. These poll one market at a time per venue and are deliberately treated as low-frequency discovery inputs, not latency-grade streaming. To run without REST pollers:

```bash
ARB_ENABLE_REST_DISCOVERY=0 bash scripts/run_discovery.sh
```

To change the output directory:

```bash
ARB_FEED_DATA_DIR=data/discovery_trial_01 bash scripts/run_discovery.sh
```

To change a REST poller's delay, set a venue-specific value in milliseconds, for example:

```bash
ARB_REST_POLL_INTERVAL_MS_PHEMEX=2000 bash scripts/run_discovery.sh
```

The allowed configured delay is 250 to 60,000 ms. CCXT's per-exchange rate limiter also applies. Start with the default 1,000 ms. Do not reduce it to chase speed.

For a bounded test, build first and then run:

```bash
ARB_RUN_FOR_SECS=900 ./target/release/market_collector
```

The collector also stops on Ctrl-C. It cancels feed tasks, waits for their cancellation and flushes output files before exiting.

## 6. Output files

The collector appends:

- data/live_events.jsonl — normalized snapshots, deltas, heartbeats and adapter faults.
- data/live_books.jsonl — validated latest full book state after accepted book updates.
- data/feed_health/status.jsonl — periodic per-venue health, event counts, latency estimates, stale-book counts and queue capacity.

These files are append-only across runs if the same output directory is reused. Use a new ARB_FEED_DATA_DIR for a separate trial. Check free disk space before a long run. This version does not automatically rotate old JSONL files; do not leave an unattended multi-day run until retention/rotation is implemented.

The health file reports venue-level aggregates, not a complete per-market SLA. The event and book journals retain market-level records.

## 7. Generate the observation report

After stopping the collector:

```bash
python3 scripts/discovery_report.py --books data/live_books.jsonl
```

It creates:

- data/discovery_report/summary.json
- data/discovery_report/market_summary.csv
- data/discovery_report/cross_venue_gross_candidates.csv

The report calculates market observation counts, observed spread statistics and gross cross-venue top-of-book differences using recent books.

**Important:** gross candidates are not net arbitrage opportunities. This report does not subtract fees, slippage, inventory opportunity cost, rebalancing, transfer costs, or prove cross-venue token/network equivalence. Do not trade from this report. It is an initial discovery diagnostic to identify markets and feeds worth studying.

## 8. Check whether the feeds actually work

A started task or FEED_PLAN line is not proof of a working book. Inspect:

```bash
tail -n 30 data/feed_health/status.jsonl
tail -n 30 data/live_events.jsonl
```

Look for:
- book_snapshot or book_delta events for the venue/market;
- repeated feed_fault events;
- last_book_ms advancing;
- validated_books and stale_books_over_2s;
- reconnects and rate-limit errors;
- whether the output market count matches the markets you expected.

A REST poller reports a snapshot, not a continuous WebSocket delta stream. Keep the feed type visible when interpreting the data.

## 9. What this milestone does not do

- No live orders.
- No paper orders.
- No private API credentials.
- No balances or treasury import.
- No deposits, withdrawals or transfers.
- No fee-aware profit ranking yet.
- No automatic activation of user-selected operational markets.
- No claim that every enabled Cargo exchange feature is a working adapter.

The next development milestone is a validated discovery ranking with per-market feed quality, opportunity frequency/duration, executable depth and verified fee inputs. Only after that does the user select markets for intensive monitoring and paper execution.

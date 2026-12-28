# PaperTrade — Multi-Exchange Arbitrage Research System

**Branch:** `PaperTrade`  
**Purpose:** discover cross-exchange spot-market price differences, request fresh exchange order books to test whether those differences persist, and record the results for research.  
**Execution status:** read-only. PaperTrade does not submit, cancel or amend exchange orders and does not transfer assets.

This README describes the `PaperTrade` branch. It is not a description of `main`, and changes on this branch must remain separate unless the repository owner explicitly requests otherwise.

> **Important:** a detected spread is a research observation, not proof that a trade could be filled profitably. The current workflow validates fresh top-of-book prices and records response timing. It is not a complete order-fill simulator and does not establish executable quantity, queue position, partial-fill behaviour or realised net profit.

## Contents

- [Project purpose](#project-purpose)
- [What PaperTrade does](#what-papertrade-does)
- [End-to-end workflow](#end-to-end-workflow)
- [Market discovery and pair selection](#market-discovery-and-pair-selection)
- [Fresh bounce requests](#fresh-bounce-requests)
- [Direction and reverse opportunities](#direction-and-reverse-opportunities)
- [Scoring](#scoring)
- [Trend and response-time measurements](#trend-and-response-time-measurements)
- [Explorer controls and diagnostics](#explorer-controls-and-diagnostics)
- [Architecture and source layout](#architecture-and-source-layout)
- [Build and start](#build-and-start)
- [Runtime data](#runtime-data)
- [Testing](#testing)
- [Operational test procedure](#operational-test-procedure)
- [Known limitations and live-validation status](#known-limitations-and-live-validation-status)
- [Security and operating boundaries](#security-and-operating-boundaries)

## Project purpose

PaperTrade tests a specific question:

**When the market-data scanner detects a cross-exchange opportunity, does a newly requested order book from each exchange still show that opportunity, and does it remain present on a second immediate check?**

The ordinary market-data feed is used to discover a candidate. It is not reused as the bounce result. Each bounce stage sends new requests to the exchanges involved and scores the resulting fresh books.

This separates three different observations:

1. **Detection:** the normal Explorer feed identifies a candidate spread.
2. **Bounce 1:** both exchanges are asked for a new order-book snapshot.
3. **Bounce 2:** after Bounce 1 has completed, both exchanges are asked for another new snapshot without an intentional delay.

The purpose is to measure persistence and decay, not to claim that an order was placed or filled.

## What PaperTrade does

- Discovers actual exchange-listed spot markets involving selected target assets.
- Compares validated books for the same canonical asset pair across different venues.
- Applies a configurable minimum percentage gap.
- Uses a fresh CCXT order-book request for each exchange leg at each bounce stage.
- Requests the two legs within a stage concurrently.
- Starts Bounce 2 immediately after Bounce 1 has completed.
- Rejects empty, non-finite, non-positive, locked or crossed bounce books.
- Records successful and failed request attempts.
- Records the signed gap, score, elapsed detection-to-response time and per-stage statistics.
- Keeps positive and negative direction results distinct.
- Calculates an improving, holding or closing trend from the two fresh gap observations.
- Persists the PaperTrade scoreboard so results can be reviewed after a restart.

It does **not** place live orders, simulate exchange matching engines, reserve balances, move assets or guarantee that the displayed spread is available for a particular trade size.

## End-to-end workflow

```text
Exchange public market data
          |
          v
Validated market-data books
          |
          v
Explorer market database
(selected target assets and venues)
          |
          v
Cross-venue bid / ask comparison
          |
          v
Qualifying opportunity detected
          |
          +------------------------------+
          |                              |
          v                              v
  Fresh request: buy venue       Fresh request: sell venue
          |                              |
          +--------------+---------------+
                         |
                         v
                  Bounce 1 result
              validate both books
              calculate signed gap
              record attempts/results
                         |
                         v
          Immediately request both venues again
                         |
                         v
                  Bounce 2 result
              validate both books
              calculate signed gap
              record attempts/results
                         |
                         v
               Persist PaperTrade data
```

The initial opportunity is only a trigger. The score is calculated from the fresh bounce response, not from the cached book that caused detection.

A separate opportunity identifier links the initial detection, both stages and both exchange legs. This makes it possible to distinguish repeated detections from the two validation stages belonging to one detection.

## Market discovery and pair selection

Explorer requires the prepared market catalogue and exchange asset registry:

- `normalized_market_data/markets.jsonl`
- `normalized_market_data/exchange_asset_registry.jsonl`

These are prepared by the catalogue and asset-identity workflow. Explorer does not manufacture missing catalogue or identity data.

### Target assets

Select between two and seven target assets in the Explorer interface, together with one or more venues. The selected assets are the assets of interest; the other side of a market is discovered from the exchange catalogue.

For example, selecting BTC does not mean that only BTC/USDT markets are eligible. A verified BTC market quoted in USD, USDC, ETH or another accepted asset can be included. The selected asset can be on either side of the native market.

This is intentional: requiring both sides of every market to be selected would exclude useful BTC/quote markets and sharply reduce venue coverage.

### Canonical pair identity and native markets

The same asset pair can be listed with different native symbol orientations on different exchanges. Explorer maps exchange-native assets to canonical identities and stores the native market details used to request the book.

A native market can therefore be marked as normal or reversed relative to the canonical pair. Reversed markets must have their bid/ask prices converted correctly before comparing directions or assigning scores. Do not infer equivalence from ticker text alone; the asset registry and its reviewed identity evidence govern cross-venue matching.

### Pair database scope

At discovery, Explorer builds its own selected market database from the master catalogue. This is an Explorer filter; it does not rewrite the master catalogue or the Trade-mode selection.

The database is limited to selected venues and markets involving at least one selected target asset. The live collector and Explorer selection have distinct responsibilities: the collector obtains its configured feed set, while Explorer filters the observations used for its selected pair comparisons.

Clear Scoreboard also clears the Explorer pair database and restarts discovery. It does not delete or rebuild the master catalogue or asset registry.

## Fresh bounce requests

### Request behaviour

For each detected opportunity, PaperTrade requests a new order book from:

- the venue identified as the buy venue; and
- the venue identified as the sell venue.

The two requests for a stage run concurrently. Bounce 2 begins after both Bounce 1 legs have returned or failed. There is no intentional sleep between stages.

The bounce request path uses the collector's direct CCXT request/response bridge. It does not fall back to a cached market-feed book if a bounce request fails.

Each request includes an identifier, opportunity identifier, stage, venue and native symbol. The worker response is checked against the request identity before it is accepted. The runner waits up to five seconds for a response.

### Book validation

A bounce response is rejected if it has:

- an exchange/request error;
- an empty bid or ask side;
- no finite, positive best bid or ask; or
- a best bid greater than or equal to the best ask (locked or crossed book).

A rejected response is recorded as a failed attempt and cannot earn points.

A successful response records the request latency supplied by the worker and the response receipt time. The runner also records a failure reason when a leg fails or times out.

### Independent stages

Bounce 1 and Bounce 2 are separate fresh requests. A failure in one stage does not suppress the attempt to run the next stage. A failed leg means that stage cannot produce a paired spread score, but the successful leg and failed leg are both represented in the attempt history.

This is deliberate: failed requests and disappearing opportunities must remain visible in the data rather than being silently discarded.

## Direction and reverse opportunities

A spread has two possible trading directions. The reverse direction is not a penalty for the worst venue and is not simply the negative of the forward score.

For a canonical pair with a buy-side book and sell-side book, the two raw directional gaps are:

[
G_{forward} = left(\frac{BestBid_{sell}}{BestAsk_{buy}} - 1\right) \times 100
]

[
G_{reverse} = \left(\frac{BestBid_{buy}}{BestAsk_{sell}} - 1\right) \times 100
]

Only positive raw gaps represent a positive price difference in that direction. The bounce calculation retains the stronger positive direction and expresses the reverse direction as a negative signed gap. The native market orientation is then accounted for when the canonical result is recorded for each venue.

**Interpretation:**

- A positive result means the initially detected forward direction remains the stronger direction.
- A negative result means the reverse direction is stronger.
- A result below the configured cutoff is still retained as a measurement, but receives zero points.
- A negative score is awarded only when the reverse-direction gap itself clears the same configured cutoff.

Both directions must use distinct buy and sell venues. The reverse direction must satisfy the same venue-separation and minimum-gap rules as the forward direction.

## Scoring

The configured minimum gap is expressed in percentage points. Each bounce stage is scored independently.

The point magnitude is:

[
Points = \left\lfloor (|GapPct| - MinimumGapPct) \times 100 \right\rfloor
]

If the gap does not exceed the cutoff, the point magnitude is zero. Otherwise, the sign follows the direction after native-market orientation is normalised:

- **Positive points:** qualifying opportunity in the canonical forward direction.
- **Negative points:** qualifying opportunity in the canonical reverse direction.

The factor of 100 means each additional 0.01 percentage point beyond the cutoff earns one point. For example, with a 0.20% cutoff:

| Fresh gap | Points |
|---:|---:|
| +0.19% | 0 |
| +0.20% | 0 |
| +0.21% | +1 |
| +0.30% | +10 |
| -0.21% | -1 |
| -0.30% | -10 |

The equality case does not score: the gap must be strictly greater than the cutoff.

### Per-venue rows

The scoreboard keeps a row for each canonical pair and venue. The initial opportunity registers the two involved venues before the bounce results arrive, so a pair remains visible even when a request fails.

Each row reports:

- Bounce 1 points;
- Bounce 2 points;
- combined points;
- positive and negative point totals by stage;
- successful reading counts by stage;
- average detection-to-response time by stage; and
- average signed fresh gap by stage.

Scores are cumulative until the scoreboard is cleared. The scoreboard also stores individual bounce records and request attempts. The in-memory history is bounded: the implementation retains at most 20,000 scored records and 40,000 request attempts, removing the oldest excess entries.

## Trend and response-time measurements

Trend is based on the actual signed fresh gap measurements, not merely on whether points were awarded.

- **Improving:** the magnitude of the second fresh gap is greater than the first.
- **Holding:** the magnitudes are equal.
- **Closing:** the second magnitude is smaller, or the direction changes sign.

This means two readings can both be below the scoring cutoff and still show a meaningful improving or closing trend.

Response time is measured from the initial opportunity receipt to the bounce response receipt and averaged separately for Bounce 1 and Bounce 2. The worker's individual request latency is also retained with each attempt where available. These are different measurements: detection-to-response includes time after the original opportunity was received, while request latency describes the individual exchange request.

A fast response does not prove a fill. It only describes the observed request/response timing.

## Explorer controls and diagnostics

The Explorer page is served by the `explorer` process (default `http://127.0.0.1:8787` when run standalone). The unified supervisor dashboard is served at `http://127.0.0.1:8766`.

The current Explorer controls include:

| Control | Behaviour |
|---|---|
| Start / Stop | Starts or stops interval-based Explorer screening |
| Clear scoreboard | Clears Explorer scores and PaperTrade history and restarts Explorer pair discovery |
| Scoreboard interval | Interval length in seconds |
| Minimum gap | Percentage cutoff used for Explorer qualification and bounce scoring |
| Maximum book age | Live freshness limit; 0.1–300 seconds |
| Exchanges | Venue filter |
| Target assets | Selected assets, maximum seven |
| REST polling interval | Live setting from 0.1–1.5 seconds for the sequential REST polling path |

The page also displays:

- latest qualifying opportunity;
- selected live-book and multi-venue pair coverage;
- discovered native markets and canonical pairs;
- per-venue LIVE/STALE book age;
- REST request counts, successes, failures, latency and actual request-start gaps where applicable;
- rate-limit (429) and ban (418) responses;
- network ping, average RTT, jitter and packet loss when available;
- Explorer interval awards and cumulative scores; and
- PaperTrade stage scores, average gaps, response times, reading counts and recent bounce failures.

REST request metrics apply to REST-polled venues. WebSocket venues do not have REST polling counters. A stale book indicates that no sufficiently recent validated book has arrived; by itself it does not identify whether the cause is a disconnect, quiet market, rate limit or missing subscription.

The configured REST interval is a request-start-to-request-start target per exchange. The REST scheduler rotates through eligible native markets sequentially for each exchange. The setting is not a promise that every market is refreshed at that frequency: actual per-market refresh time depends on the number of eligible markets and exchange response times.

The Explorer maximum book age is a research-screening control, not an execution-grade freshness guarantee. Raising it can increase the number of comparisons while also allowing older prices into the analysis.

## Architecture and source layout

The principal PaperTrade components are:

| File | Responsibility |
|---|---|
| `src/bin/arb_control.rs` | Local HTTP supervisor and dashboard |
| `src/bin/market_collector.rs` | Public market-data collection and validated book output |
| `src/bin/explorer.rs` | Explorer UI/API, market selection, opportunity detection and PaperTrade coordination |
| `src/engine/explorer.rs` | Canonical pairs, observations, opportunity comparison and Explorer scoreboard |
| `src/engine/papertrade.rs` | Bounce records, attempts, per-venue scores, trends and bounded history |
| `src/engine/papertrade_runner.rs` | Two-stage bounce sequence, validation and score persistence |
| `src/engine/ccxt_bounce_feed.rs` | CCXT bounce request/response bridge and exchange worker integration |
| `src/engine/ccxt_rest_feed.rs` | Sequential REST market polling |
| `src/engine/market_registry.rs` | Market metadata normalisation and native market orientation |
| `src/engine/native_feed.rs` | Native feed handling and checksum-related logic |

The collector writes live book observations to `data/live_books.jsonl`. Explorer consumes new records from that stream; it does not treat old records already in the file as fresh live books on startup.

## Build and start

Use the `PaperTrade` branch. Do not substitute `main` when following these instructions.

From an existing local checkout:

```bash
cd ~/Downloads/arbitrage/FileSorting

git fetch origin
git switch PaperTrade
git reset --hard origin/PaperTrade

bash scripts/start.sh
```

The startup script builds the seven supervised release binaries with the locked dependency set, then starts `target/release/arb_control`. The dashboard is normally available at:

**http://127.0.0.1:8766**

Keep the terminal session running while the supervisor is in use. Stop the services from the dashboard or terminate the supervisor process cleanly.

For a manual build without starting the supervisor:

```bash
cargo build --release --locked \
  --bin arb_control \
  --bin arb_configure \
  --bin arb_catalogue \
  --bin arb_setup \
  --bin market_collector \
  --bin arb_engine \
  --bin explorer
```

The script changes to the repository root before building and starting, so it can be invoked from another working directory.

### Standalone Explorer

The Explorer documentation also describes a standalone workflow after the market catalogue and asset registry have been prepared:

```bash
cargo run --bin market_collector
```

In a second terminal:

```bash
cargo run --bin explorer
```

Open `http://127.0.0.1:8787`. Start the collector before Explorer. The unified supervisor workflow is the normal integrated application path.

## Runtime data

The main runtime paths include:

| Path | Purpose |
|---|---|
| `config/setup.json` | Saved exchange, asset and feed-mode selection |
| `normalized_market_data/markets.jsonl` | Normalised exchange market catalogue |
| `normalized_market_data/exchange_asset_registry.jsonl` | Exchange-native to canonical asset identity data |
| `data/live_books.jsonl` | Validated live order-book stream consumed by Explorer |
| `data/papertrade/` | Bounce request/response bridge files |
| `data/logs/` | Supervisor-managed process logs |
| `data/` | Explorer state, scoreboard and other runtime outputs |

PaperTrade request files are written under `papertrade/requests` below its configured data root. Matching worker responses are read from `papertrade/responses` and removed after consumption. Scoreboard state is persisted separately from the transient request/response files.

Runtime files may be appended, replaced or cleared by the application. Back up any research data that must be retained before using Clear Scoreboard or manually cleaning runtime directories. Do not delete the catalogue or asset registry when intending only to reset PaperTrade results.

## Testing

Run the Rust test suite:

```bash
cargo test --locked
```

Check formatting:

```bash
cargo fmt --all -- --check
```

Check all targets compile:

```bash
cargo check --locked --all-targets
```

Run the asset identity regression tests:

```bash
python3 tests/test_asset_identity_names.py
```

The PaperTrade tests cover, among other cases:

- registration of venues before bounce results exist;
- retention of failed exchange-leg attempts;
- strict minimum-gap scoring and zero points at the cutoff;
- positive forward and negative reverse scores;
- reversed native-market orientation;
- crossed-book rejection;
- below-cutoff readings contributing to trend;
- improving, holding, closing and direction-flip trends; and
- independent Bounce 1 and Bounce 2 response-time averages.

A passing unit test or successful build verifies code paths covered by those checks. It does not prove that every exchange is reachable or that the live request bridge behaves correctly under real exchange conditions.

## Operational test procedure

For a controlled live-data validation run:

1. Update the local checkout to the intended `origin/PaperTrade` commit.
2. Start the application and confirm that the supervisor and Explorer report running.
3. Select a small set of target assets and a limited number of venues initially.
4. Confirm that discovery produces actual native markets and canonical pair coverage.
5. Check that at least two venues have fresh books for the same canonical pair.
6. Confirm the configured minimum gap and maximum book age are the intended values.
7. Observe an initial opportunity and verify that both exchange legs produce Bounce 1 attempts.
8. Verify that Bounce 2 attempts follow Bounce 1 without an intentional inter-stage delay.
9. Check the attempt totals and recent failure reasons. A failed request must remain visible and must not be mistaken for a successful bounce.
10. Compare the two fresh gap measurements, stage response times and signed scores.
11. Repeat across different pairs, venues and both market orientations.
12. Preserve the resulting logs and scoreboard before clearing the test data.

Do not interpret one successful opportunity as validation of all selected exchanges. Test feed stability, request latency, symbol orientation, malformed books, rate limits, disconnects and recovery separately.

## Known limitations and live-validation status

The following boundaries are important when interpreting results:

1. **No live order placement.** PaperTrade requests public order books only. It does not send an order to an exchange.
2. **No fill simulation.** The current score uses validated top-of-book prices. Although the response can contain depth levels, the current PaperTrade scoring does not calculate a maximum executable quantity, walk the depth for a requested notional, or model partial fills.
3. **No account-specific fee calculation in the bounce score.** The minimum gap is an operator-set percentage. It is not automatically derived from each account's maker/taker tier, trade size, fee currency or actual fill fees.
4. **No transfer execution.** Network and rebalancing research does not move assets.
5. **Public data only for this workflow.** No exchange API keys are required for the public market-data and bounce requests described here.
6. **Exchange behaviour varies.** A venue can return stale, empty, crossed, malformed or delayed books, reject requests, impose rate limits or change its API.
7. **Coverage is not uniform.** A venue being selectable does not mean every market or feed type is available and healthy.
8. **Identity evidence remains a constraint.** Unverified assets must not be joined across venues merely to increase pair counts.
9. **Freshness is not execution certainty.** A bounce is a new snapshot, but the market can move again before an order could reach the exchange.
10. **No profitability guarantee.** Slippage, depth, latency, fees, spread changes, inventory location, exchange restrictions and partial fills can eliminate an apparent opportunity.

### Live validation still required

Compilation and automated tests are necessary but not sufficient. The current branch still requires repeatable live testing of:

- bounce request/response behaviour on each selected venue;
- the actual timing between detection, Bounce 1 and Bounce 2;
- exchange-specific malformed or crossed-book responses;
- native market orientation on venues with unusual symbol metadata;
- stale-feed detection and recovery after reconnects;
- REST polling cadence and rate-limit behaviour under the selected market load; and
- persistence and restart behaviour with a meaningful volume of observations.

Treat any item not directly demonstrated in the current live run as unverified. Do not describe the system as production-ready or as an autonomous trading bot.

## Security and operating boundaries

- Keep the control page bound to localhost unless there is a specific, secured reason to expose it on a trusted network.
- The Explorer control page does not provide authentication; do not expose it to the public internet.
- Do not commit credentials, tokens, private keys or account data.
- The PaperTrade public-market workflow does not require exchange API keys.
- Do not enable exchange trading, withdrawals or transfers for this research workflow.
- Back up logs and research outputs before clearing or deleting runtime data.
- Treat exchange responses as untrusted input and rely on validated, timestamped books for analysis.

## Related documentation

- [Explorer controls, scoring and feed details](docs/EXPLORER.md)
- [Initial setup and inventory workflow](docs/INITIAL_SETUP.md)
- [Consolidation audit](docs/CONSOLIDATION_AUDIT.md)
- [HTTP control dashboard](docs/HTTP_CONTROL_DASHBOARD.md)
- [Route cost accounting](docs/ROUTE_COST_ACCOUNTING.md)
- [Venue capability matrix](docs/venue_capability_matrix.md)

## License

No license file is currently specified in this repository. Unless and until a license is added, do not assume unrestricted reuse, redistribution or commercial-use rights.

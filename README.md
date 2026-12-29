# 3waytest — Dynamic Multi-Leg Arbitrage Research Scanner

**Branch:** `3waytest`  
**Purpose:** discover and evaluate closed spot-market conversion cycles of 2, 3, 4 or 5 legs from current market books.  
**Execution:** research/paper scanning only. The cycle scanner does not place, amend or cancel exchange orders and does not transfer assets.

This README describes the `3waytest` branch. It is not a description of `main` or `PaperTrade`. Keep this work on `3waytest` unless the repository owner explicitly requests otherwise.

> A qualifying cycle is a calculated market-data observation, not proof that all legs could be filled. The scanner uses current top-of-book prices and available top-level quantity; it does not model queue position, partial fills, order-book movement during execution or exchange matching behaviour.

## What this branch adds

The branch contains a dynamic multi-leg cycle scanner alongside the existing Explorer and PaperTrade pair-bounce workflow.

The cycle scanner:

- discovers candidate paths from the currently available spot-market books rather than relying on a list of hand-written route examples;
- supports cycles of 2 through 5 legs;
- evaluates only the cycle lengths selected in the Explorer **Cycle test controls**;
- permits an exchange to appear on more than one leg, so same-exchange and cross-exchange combinations can be discovered;
- does not require each leg to be individually profitable;
- applies the fee on every leg and judges the complete compounded cycle;
- requires an asset path to close back to its starting asset;
- avoids reusing the same venue/native market more than once in one candidate;
- validates book health, age, timestamps, price levels and spread integrity before using a market;
- requires an acceptable taker-fee record for every leg; and
- records cycle observations separately from the legacy two-stage PaperTrade bounce scoreboard.

There are no hardcoded Gate–KuCoin–Toobit routes or other example routes used as required fixtures. The scanner builds possible paths from the eligible market graph.

## Cycle-length controls

The Explorer page includes a **Cycle test controls** selector. It offers these six presets:

| Selection | Lengths searched |
|---|---|
| 2 | 2-leg cycles |
| 3 | 3-leg cycles |
| 3 and 4 | 3- and 4-leg cycles |
| 4 | 4-leg cycles |
| 3, 4 and 5 | 3-, 4- and 5-leg cycles |
| 5 | 5-leg cycles |

Changing the selector sends the selected `step_lengths` to the Explorer API. The server validates the values (only 2, 3, 4 and 5 are accepted), saves the updated scanner configuration to `config/three_way_cycles.json`, and applies it to subsequent scans.

If `step_lengths` is absent from the JSON configuration, the scanner's backward-compatible default is `[3]`. The UI selection is therefore the way to change the active cycle lengths.

## How path discovery works

Each eligible market contributes two directed conversion edges:

- base asset to quote asset; and
- quote asset to base asset.

The evaluator later chooses the correct side of the order book for the requested conversion. Candidate discovery starts from each asset in the graph and walks connected directed edges until it returns to the starting asset.

The current discovery rules are:

1. A candidate must close on its starting asset.
2. Candidate length must be one of the selected step lengths and cannot exceed five legs.
3. The same venue/native-symbol market cannot be used twice in one candidate.
4. An asset already visited in the path cannot be revisited as an intermediate asset; returning to the start asset closes the cycle.
5. A venue may be used on multiple different legs. Venue uniqueness is not required.
6. Rotations of the same directed cycle are deduplicated.
7. Discovery is bounded by the `max_cycles` limit supplied by the caller.

This is a market-graph search, not a route template. Which cycles can be found depends on the markets, book freshness, venue fee records and selected cycle lengths available at scan time.

## Leg conversion and cycle profitability

For a market quoted as BASE/QUOTE:

- Selling BASE for QUOTE uses the best bid.
- Selling QUOTE for BASE uses the inverse of the best ask.

For an inverse conversion, the input capacity is converted from the ask-side base quantity into quote-asset quantity. Native market orientation is retained in the result.

For each leg:

`net_rate = gross_conversion_rate × (1 − taker_fee_rate)`

The complete cycle is evaluated by multiplying every leg's net rate:

`net_product = product(net_rate for every leg)`

The configured threshold is `min_net_product`. A cycle is marked profitable only when:

`net_product > min_net_product`

The current checked-in configuration sets `min_net_product` to `1.0020`, equivalent to requiring a net return strictly greater than 0.20% over the complete cycle. Equality does not qualify.

**Individual legs are not screened for profitability.** A leg may have a zero or negative contribution (a conversion rate below 1 after fees) and remain in the candidate. The result is determined by the compounded return across all legs. Do not reject a path merely because one intermediate conversion loses value.

## Fees and market-data requirements

The current configuration requires verified fees:

- `require_verified_fees: true`
- the scanner uses the taker fee record;
- it first looks for an exact `venue|native_symbol` fee key and then allows a venue-level fee record;
- when verified fees are required, an unverified fee is not accepted;
- a missing or unacceptable fee makes that leg unavailable and prevents the cycle from receiving a valid evaluation.

No fee should be guessed or substituted. If the required verified fee schedule is not loaded, the scanner will report no evaluable cycle rather than treating the fee as zero.

A book is eligible only when it is online, within the configured maximum age and future timestamp tolerance, has non-empty bid and ask sides, contains positive prices and quantities, is correctly price-sorted, and is neither locked nor crossed.

The scanner evaluates a coherent set of supplied books at the scan timestamp. A book that fails validation is excluded from path discovery or leg evaluation.

## Inventory and capacity interpretation

Each leg records its venue, sell asset, buy asset, native market symbol, conversion rate, fee, input capacity and calculated input amount. The outcome also records the per-venue asset inventory requirements implied by the path.

The cycle is a sequence of conversions across the venues attached to its legs. The required starting asset for each leg must already be available at that venue; the scanner does not transfer assets between venues or wait for withdrawals and deposits. Rebalancing and transfer costs are separate from the immediate cycle calculation.

The current capacity calculation is based on the best available level of each book. It estimates the maximum starting amount supported by those top levels after accounting for preceding leg conversion rates. It is **not** a full-depth order-book walk or a guarantee that the displayed amount can be executed.

Minimum order USD checks depend on explicit USD prices supplied to the evaluator. The code does not assume that a stablecoin is exactly one US dollar. If a required USD price is missing, the relevant minimum-notional check cannot be confirmed and the cycle is not marked tradeable at top of book.

## Cycle results and scoreboard

The cycle outcome reports:

- gross compounded product;
- net compounded product after leg fees;
- excess percentage over 1;
- whether the evaluation is valid;
- whether the complete cycle clears the configured profitability threshold;
- top-of-book tradeability and estimated maximum starting amount;
- per-leg conversion, fee, capacity and availability information;
- inventory requirements by venue and asset; and
- an unavailable reason when a leg cannot be evaluated.

The cycle scoreboard tracks attempts, evaluable and unavailable samples, profitable samples, profitable streaks, observation duration, mean excess, maximum excess and bounded sample history. It is separate from the existing PaperTrade pair-bounce scoreboard; pair bounce results must not be interpreted as completed multi-leg cycle results.

## Existing PaperTrade workflow

The branch also retains the earlier PaperTrade pair-bounce system. That workflow tests a detected cross-exchange pair opportunity using two consecutive fresh order-book request stages (Bounce 1 and Bounce 2), records request successes and failures, and scores the fresh signed gap.

That pair-bounce workflow is not the multi-leg cycle scanner:

- a pair bounce measures whether a two-venue spread persists across fresh requests;
- a cycle outcome evaluates a complete 2–5-leg asset-conversion path after applying each leg's fee.

Keep their scoreboards and conclusions distinct.

## Configuration

The cycle scanner configuration is stored in:

`config/three_way_cycles.json`

Relevant fields:

| Field | Meaning |
|---|---|
| `cycles` | Optional explicitly configured cycles; dynamic discovery does not depend on example route fixtures |
| `min_net_product` | Strict minimum compounded net product |
| `max_book_age_ms` | Maximum permitted age of a market book |
| `max_future_skew_ms` | Permitted future timestamp skew |
| `require_verified_fees` | Whether every leg must use a verified taker fee |
| `max_history_per_cycle` | Maximum retained samples per cycle |
| `step_lengths` | Selected cycle lengths, from 2 through 5 |

Current checked-in values:

- `cycles`: empty;
- `min_net_product`: `1.0020`;
- `max_book_age_ms`: `20000`;
- `max_future_skew_ms`: `1000`;
- `require_verified_fees`: `true`;
- `max_history_per_cycle`: `2000`;
- `step_lengths`: omitted, so the code default is `[3]` until changed in the UI.

The scanner also receives a maximum candidate count from its caller. That limit bounds discovery work and the number of candidates returned; it is not a profitability filter.

## Build and start

Use the `3waytest` branch:

```bash
cd ~/Downloads/arbitrage/FileSorting

git fetch origin
git switch 3waytest
git reset --hard origin/3waytest

bash scripts/start.sh
```

The supervisor dashboard is normally available at:

`http://127.0.0.1:8766`

The Explorer page/API is normally available at:

`http://127.0.0.1:8787`

Keep the terminal session running while the supervisor is in use. The startup script builds and starts the supervised application.

A manual test run can use:

```bash
cargo test --locked
cargo fmt --all -- --check
cargo check --locked --all-targets
```

A passing build or automated test verifies only the code paths covered by those checks. It does not establish live exchange availability or executable trading performance.

## Runtime data and safety

Important files and directories include:

| Path | Purpose |
|---|---|
| `config/three_way_cycles.json` | Cycle scanner threshold, freshness, fee and selected-length configuration |
| `config/fees.json` | Fee registry consumed by the scanner when present |
| `normalized_market_data/` | Market catalogue and asset identity data |
| `data/live_books.jsonl` | Live market-book observations |
| `data/` | Explorer state, cycle scoreboard and other runtime outputs |

Back up research data before clearing or manually deleting runtime files. Do not remove the market catalogue or asset registry when intending only to reset test results.

The control pages are intended for local use. Keep them bound to localhost; do not expose unauthenticated control endpoints to the public internet.

## Current limitations and validation still required

1. **No live orders or transfers.** The cycle scanner is read-only research/paper functionality.
2. **No atomic multi-leg execution.** Even if every leg is individually available, market prices can change between conversions.
3. **No full-depth simulation.** Capacity is based on best-level quantities, not a complete depth walk.
4. **No queue or partial-fill model.** Exchange matching behaviour, queue position, partial fills and order rejection are not simulated.
5. **Fee coverage is a hard dependency.** With verified fees required, missing or unverified taker fees make a path unavailable.
6. **Inventory is assumed to be pre-positioned.** The scanner records inventory requirements but does not rebalance assets.
7. **Asset identity remains critical.** Markets must represent the same canonical asset where they are joined across venues; ticker text alone is not sufficient evidence.
8. **Candidate bounds matter.** The maximum candidate count limits search output. A bound that is too low can prevent later candidates from being returned.
9. **Live exchange validation remains necessary.** Feed stability, stale-book handling, symbol orientation, fee accuracy, rate limits, reconnect behaviour and restart persistence must be tested against real venue responses.
10. **Profitability is not guaranteed.** Slippage, depth, latency, fees, price movement, inventory constraints and exchange restrictions can eliminate an apparent opportunity.

Do not describe this branch as production-ready or as an autonomous trading bot.

## Related documentation

- [Explorer controls and feed details](docs/EXPLORER.md)
- [Initial setup and inventory workflow](docs/INITIAL_SETUP.md)
- [HTTP control dashboard](docs/HTTP_CONTROL_DASHBOARD.md)
- [Route cost accounting](docs/ROUTE_COST_ACCOUNTING.md)
- [Venue capability matrix](docs/venue_capability_matrix.md)

## License

No license file is currently specified in this repository. Unless and until a license is added, do not assume unrestricted reuse, redistribution or commercial-use rights.

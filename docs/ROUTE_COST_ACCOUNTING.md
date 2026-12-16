# Route cost accounting

The route-cost module provides an auditable breakdown of costs already present
in route simulations. It is deliberately separate from route discovery.

## What it records

- Trading leg count and distinct exchanges used.
- Trading fees grouped by fee asset and by exchange, using the per-fill fee
  records produced by the existing execution simulator.
- Cross-exchange transfer fees grouped by asset.
- Estimated transfer time.
- An optional rebalancing liability, stored separately from transfer fees
  already incurred in the candidate route.

Example use from Rust:

```rust
use arb14_exchange_sweep::engine::route_cost::{
    set_rebalance_estimate, summarize_conversions,
};

let mut costs = summarize_conversions(&route.conversions);
// Only set this when a separate inventory/rebalancing model has produced
// a defensible estimate in the stated asset.
set_rebalance_estimate(&mut costs, "USDT", estimated_cost)?;
```

For a multi-venue route, use
`summarize_multi_venue_steps(&route.steps)`.

## Important accounting rules

1. Fee amounts remain denominated in the asset actually charged. The module
   does not add BTC, USDT, BNB or other fee quantities together or pretend
   they are directly comparable.
2. A later valuation layer must convert each fee into a chosen reporting
   currency using a timestamped, executable conversion price.
3. Transfer fees on the candidate route are recorded separately from the
   cost of restoring the resulting inventory imbalance. Do not charge both
   for the same transfer.
4. `rebalance_cost_complete` starts false. A route must not be described as
   fully costed until a separate rebalancing model supplies an estimate (or
   explicitly determines that no rebalance is required).
5. The summary is an accounting component, not yet a scanner ranking or
   trading permission. Existing route simulation already applies trading
   fees to net conversion amounts; this module exposes their per-fill detail.

## Not yet implemented

- Account-specific fee schedules where one venue has multiple accounts.
- Automatic ingestion and verification of each exchange's current fee tier.
- A common-currency valuation of fee assets and transfer costs.
- A live inventory-aware optimiser that chooses whether to rebalance, wait
  for reverse flow, or use another route.
- Calibration of expected rebalance costs against actual transfer history.

Those items are intentionally not guessed. In particular, the engine must
not use an advertised default exchange fee as though it were the user's
verified account fee.


## Actual-fill feedback and inventory accounting

Every unique record in `data/trade_history/fills.jsonl` is processed once by
the reconciler, keyed by venue, account and trade ID.

- Fee feedback compares expected and actual commission, including the fee
  currency. A currency mismatch or material variance opens a circuit breaker.
- When `expected_price` is supplied on an observed fill, the engine calculates
  adverse execution slippage (buy fills above estimate; sell fills below it),
  maintains a running mean of measured slippage and a running actual/expected
  fee multiplier for matching fee currencies. The default slippage breaker is
  0.5%. A fill without an expected price is recorded but cannot be used to
  measure slippage. These are empirical calibration observations, not an
  automatic rewrite of the official fee schedule.
- Actual inventory movements are recorded by venue, account and asset. The
  fee is deducted from base, quote or a third-token balance according to the
  currency actually charged.
- `inventory_movements.jsonl` and `inventory_deltas.json` are rebuildable
  projections of the immutable fill history. The latter contains cumulative
  signed movements, not absolute spendable balances. Combine it with a
  timestamped account balance snapshot before using it for funding decisions.
  The existing venue-level treasury is not silently mixed across multiple
  accounts.

### Operator circuit-breaker reset

A breaker is not cleared by editing the fee schedule. After investigating the
exchange statement, fee currency, account tier and fill, an operator may append
a reset record to `data/reconciliation/circuit_breaker_resets.jsonl`:

```json
{"venue":"bitstamp","account":"primary","market":"BTC/USDT","operator":"operator-id","reason":"Verified actual fee tier and corrected fee configuration","approved_at_ms":1797350400000}
```

Use the actual UTC approval time in Unix milliseconds. The reset is rejected
if it predates the most recent observed fill for that venue/account/market.
Accepted and rejected reset attempts are written to
`circuit_breaker_reset_audit.jsonl`. A later faulty fill can reopen the
breaker.

### Integration boundary

The current engine is still monitor/paper mode and does not place live exchange
orders. The fill-history pipeline is ready to consume exchange-reported fills,
but the live order adapter must supply a pre-trade expected price on each fill
(or associate it by order ID) for measured slippage to be meaningful. Inventory
deltas are account-scoped; they are not yet merged into spendable route balances
because the current treasury model is venue-scoped. That merge must wait for
account-scoped starting balance snapshots and reconciliation rather than
guessing which account owns a balance.


## Timestamped account inventory baselines

The read-only inventory collector now writes
`data/inventory/account_balances.json` alongside the venue-level
`treasury.json`. Each baseline carries an account identifier, capture time,
and per-asset total/available/reserved/in-flight amounts. The default account
identifier is `primary`; fill-history records must use the same account value
to match the baseline.

The treasury reconciliation primitive in `engine::treasury` combines each
account baseline with only movements strictly newer than its capture time.
It rejects stale/future baselines, duplicate account baselines, fills without
a matching account baseline, and movements that would make spendable or total
balances negative. Multiple accounts are aggregated to a venue-level scanner
treasury only after this account-level validation.

**Integration status:** the baseline file and reconciliation primitive are in
place and tested independently. The live scanner has not yet been switched to
consume the reconciled result continuously; until that wiring is complete,
the existing venue-level treasury snapshot remains the scanner's funding
source. Do not treat `account_balances.json` or `inventory_deltas.json`
alone as proof that the scanner is using live reconciled balances.

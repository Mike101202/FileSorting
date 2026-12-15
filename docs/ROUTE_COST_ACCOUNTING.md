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

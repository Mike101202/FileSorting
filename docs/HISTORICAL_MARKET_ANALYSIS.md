# Historical market analysis

This analysis reuses an existing collector JSONL file. It does not start feeds,
connect to exchanges, or modify source data.

Run from the repository root:

```bash
python3 scripts/historical_market_analysis.py \
  --books data/discovery_trial_03/live_books.jsonl \
  --output data/historical_analysis
```

Outputs:

- `summary.json`: input quality, venues, markets and result counts.
- `market_returns.csv`: per-market mid-price returns over 5s, 30s, 60s and
  300s windows where the observations support that interval.
- `relative_coin_strength.csv`: aligned return comparisons between different
  coins sharing a venue and quote currency. This is the first direct measure of
  one coin moving relative to the rest of the market.
- `cross_venue_reactions.csv`: same canonical base/quote market movements
  observed later on another venue, with measured lag.

Interpretation limits:

- Relative strength compares observed price returns; it is not automatically a
  trade signal.
- Cross-venue reaction ordering is descriptive, not proof of causation.
- The top-of-book notional field is only a small liquidity indicator, not a
  depth-walk execution calculation.
- This first pass does not yet calculate fees, inventory feasibility, asset
  equivalence, transfer/rebalancing costs or multi-leg route profitability.
- No result should be labelled executable arbitrage until those checks are
  added and validated.

The script keeps only the latest observation per market in each alignment
bucket for pairwise relative comparisons, limiting duplicate pair explosions.

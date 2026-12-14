# Initial setup: market universe and working inventory

## 1. Select exchanges and assets

Copy `config/setup.example.json` to `config/setup.json`, then edit the
exchange and asset lists. Asset entries are exchange ticker codes at present;
ambiguous tickers must be resolved through the curated asset identity registry
before cross-exchange routes are considered verified.

## 2. Download and catalogue selected exchanges

Run:

```sh
cargo run --release --bin arb_catalogue
```

The collector fetches public spot-market metadata for selected venues, saves
raw responses under `market_catalogues/`, runs the existing normaliser, and
rebuilds `normalized_market_data/exchange_asset_registry.jsonl`. Review
`market_catalogues/download_report.json`. Failed venues are explicitly
reported and their last good raw snapshots are not overwritten. The current
collector makes one public request per venue; paginated endpoints and full
coverage must be checked before relying on the result. Bybit's instrument
endpoint in particular needs pagination verification.

## 3. Build selected-market availability

Run:

```sh
cargo run --release --bin arb_setup
```

Outputs:
- `data/setup/selected_markets.jsonl`
- `data/setup/setup_report.json`
- `data/setup/setup_report.html`

The live engine prefers this selected catalogue. Fiat-quoted markets are
excluded; stablecoin markets remain.

## 4. Assess working inventory

The normalized account snapshot format is shown in
`config/inventory_import.example.json`. Copy it to
`config/inventory_import.json`, replace the examples with verified exchange
balance exports, and run:

```sh
cargo run --release --bin arb_inventory
```

Outputs:
- `data/inventory/treasury.json`
- `data/inventory/inventory_report.json`

Classifications:
- `trading`: available amount is passed to the working treasury.
- `reserved`: retained in the report but not made available to arbitrage.
- `excluded`: excluded from trading availability.

Decimal values must be quoted strings. Available + reserved + in-flight
must not exceed total. The engine loads this assessed treasury when present;
otherwise it retains the legacy `config/treasury.json` fallback.

**Current limitation:** the importer consumes a normalized balance snapshot;
it does not yet authenticate to exchanges or retrieve balances itself. Do not
put API credentials in the JSON file. Read-only exchange balance adapters,
secret handling, refresh scheduling, open-order reconciliation and
deposit/withdrawal detection remain to be implemented. Do not enable live
execution on the basis of a manually imported or stale snapshot.

## Setup command sequence

```sh
cargo run --release --bin arb_catalogue
cargo run --release --bin arb_setup
cargo run --release --bin arb_inventory
cargo run --release --bin arb_engine
```

Only run inventory assessment after replacing the example snapshot with
verified account balances.

# Multi-Exchange Cryptocurrency Arbitrage Research System

A Rust-based, multi-exchange **market-data, arbitrage-discovery and route-analysis system**. It collects public spot-market data, builds a conservative cross-exchange asset identity catalogue, analyses order books and candidate routes, and presents the results through a local HTTP control page.

The current unified application is a **discovery and monitoring build**. It is not a production trading bot: live order placement, withdrawals and transfers are not enabled by the unified supervisor. The presence of execution, paper-trading, inventory and reconciliation modules does not mean that unattended live execution is available or safe.

> **Current status:** consolidated into the `main` branch. Build and runtime verification should be completed on the target machine before relying on live feed coverage or analytical results. See [known boundaries](#known-limitations-and-work-not-yet-complete).

## Contents

- [What it does](#what-it-does)
- [Architecture](#architecture)
- [Exchange coverage](#exchange-coverage)
- [Requirements](#requirements)
- [Build and run](#build-and-run)
- [Use the control page](#use-the-control-page)
- [How market selection works](#how-market-selection-works)
- [Asset identity and network safety](#asset-identity-and-network-safety)
- [Inventory and account data](#inventory-and-account-data)
- [Analysis and route features](#analysis-and-route-features)
- [Data files and runtime outputs](#data-files-and-runtime-outputs)
- [Configuration and environment](#configuration-and-environment)
- [Testing and diagnostics](#testing-and-diagnostics)
- [Security](#security)
- [Known limitations and work not yet complete](#known-limitations-and-work-not-yet-complete)
- [Project documentation](#project-documentation)

## What it does

The project brings several research and engineering streams into one Rust codebase:

1. **Exchange and market discovery** — obtains public spot-market catalogues from selected exchanges and normalises them into a common market representation.
2. **Asset identity screening** — distinguishes exchange-native asset codes and uses reviewed identity evidence rather than assuming that matching tickers represent the same asset.
3. **Live market monitoring** — collects order-book and ticker data through exchange-specific WebSocket integrations, CCXT-based feeds, or an optional lower-frequency REST snapshot mode for supported venues.
4. **Arbitrage discovery** — analyses direct cross-venue price differences, same-venue cycles, linked inventory routes and multi-venue routes.
5. **Cost and risk analysis** — includes fee policies, route costs, candidate depth checks, inventory constraints and risk checks in the analysis pipeline.
6. **Inventory and reconciliation foundations** — supports read-only account balance collection and reconciliation of recorded fills against a balance baseline.
7. **Market behaviour research** — includes an Explorer scoreboard and ripple analysis intended to help study venue differences and time-dependent market movements.
8. **Unified control** — provides one local HTTP page to select exchanges/assets, start and stop the supervised monitoring system, and inspect recent outputs and logs.

The system is designed to compare opportunities using available market and cost data. An apparent bid/ask spread is not, by itself, proof of an executable or profitable trade.

## Architecture

The normal application entry point is the **`arb_control` supervisor**.

```text
Browser
  |
  v
arb_control  http://127.0.0.1:8766
  |
  +-- /setup  exchange and asset selector
  |
  +-- catalogue collection
  |     +-- exchange public market endpoints
  |     +-- CCXT catalogue adapters
  |     +-- market normalisation
  |     +-- exchange asset/network registry build
  |
  +-- market_collector
  |     +-- exchange WebSocket / CCXT feeds
  |     +-- optional REST snapshot mode
  |     +-- validated order-book snapshots
  |
  +-- arb_engine
  |     +-- market event and book processing
  |     +-- direct opportunities
  |     +-- same-venue cycles
  |     +-- linked inventory and multi-venue routes
  |     +-- fee, depth, inventory and risk analysis
  |     +-- journals and opportunity output
  |
  +-- Explorer service (separate scoreboard section)
        +-- interval-based bid/ask comparisons
        +-- persistent cumulative venue scores
```

The supervisor coordinates the catalogue, collector, scanner and Explorer processes. The collector is the owner of the live order-book connections; the scanner consumes the collector's JSONL book stream and sends validated snapshots through its market-event pipeline. This avoids intentionally opening a duplicate set of market-wide order-book connections for the scanner.

The dashboard is served locally. The Explorer panel is a separate service/panel and has its own Start/Stop controls while the supervisor is running.

### Main Rust components

- `src/bin/arb_control.rs` — local HTTP supervisor and dashboard API.
- `src/bin/arb_catalogue.rs` — selected-exchange public market catalogue collection, validation and normalisation orchestration.
- `src/bin/market_collector.rs` — live market-data collection.
- `src/bin/arb_engine.rs` — scanner and analysis runtime.
- `src/bin/arb_setup.rs` — creates the selected market universe.
- `src/bin/explorer.rs` and `src/engine/explorer.rs` — interval scoreboard and Explorer service.
- `src/bin/arb_configure.rs` — standalone legacy/configuration selector; the normal workflow uses the selector embedded in the supervisor page.
- `src/engine/` — reusable feed, market, fee, route, allocation, risk, inventory, reconciliation, ripple and journal modules.

Other binaries provide separate utilities, diagnostics and manual workflows; they are not all launched by the unified supervisor.

## Exchange coverage

The setup page contains these 23 exchange selections:

| Exchange | Selection ID |
|---|---|
| Binance | `binance` |
| Bybit | `bybit` |
| Bitstamp | `bitstamp` |
| CoinJar Exchange | `coinjar` |
| Bitget | `bitget` |
| Coinbase Exchange | `coinbase` |
| OKX | `okx` |
| Kraken | `kraken` |
| MEXC | `mexc` |
| Gate.io | `gate` |
| KuCoin | `kucoin` |
| Crypto.com | `cryptocom` |
| BTC Markets | `btcmarkets` |
| BingX | `bingx` |
| Bitfinex | `bitfinex` |
| Bitrue | `bitrue` |
| Bitvavo | `bitvavo` |
| LBank | `lbank` |
| Phemex | `phemex` |
| Poloniex | `poloniex` |
| Toobit | `toobit` |
| Upbit | `upbit` |
| WhiteBIT | `whitebit` |

Coverage is not identical across venues. The codebase combines native exchange WebSocket adapters, CCXT multiplexed feeds, CCXT single-symbol WebSocket feeds and an optional REST snapshot alternative. Which path is used depends on the venue and the selected feed mode. The existence of a venue in the selector does not guarantee that its API is reachable, that every market is supported by its feed, or that every selected asset has a verified cross-exchange identity.

The optional REST mode is a lower-frequency alternative for the ten additional CCXT catalogue venues that otherwise use single-symbol WebSocket feeds. It is not equivalent to a low-latency streaming feed.

**CoinJar note:** the account and market integration is for **CoinJar Exchange**, not the separate consumer CoinJar wallet. Confirm that the account has CoinJar Exchange access and that its current API access is suitable before configuring it.

## Requirements

The documented development/runtime environment is Linux with:

- Rust toolchain (stable; install using [rustup](https://rustup.rs/)).
- Cargo, included with the Rust toolchain.
- Python 3 for catalogue normalisation and asset-registry scripts.
- Internet access to the selected exchanges' public market-data/catalogue APIs.
- A modern browser for the local dashboard.

The Rust project pins dependencies in `Cargo.lock`; use `--locked` for reproducible dependency resolution.

Check the installed tools:

```sh
rustc --version
cargo --version
python3 --version
```

## Build and run

Clone the repository and enter it:

```sh
git clone https://github.com/Mike101202/FileSorting.git
cd FileSorting
git checkout main
```

Start the unified supervisor (the script first builds every supervised binary from the checked-out source, then runs the controller):

```sh
bash scripts/start.sh
```

This is the recommended startup command after every pull. Do not start with `cargo run --release --locked --bin arb_control` alone: Cargo builds only the requested binary, while the controller launches the other services as separate sibling executables.

Open:

**http://127.0.0.1:8766**

Keep the terminal/session running while using the application. Stop the supervisor from the dashboard or with Ctrl-C in the terminal.

The supervisor expects the other binaries to be built alongside it. Building with `--bins` ensures the required executables are available in the release binary directory.

### Data directory

By default, runtime files are stored relative to the current working directory (the repository root when started as above). Set `ARB_DATA_DIR` to use another writable data directory:

```sh
ARB_DATA_DIR=/path/to/arb-data cargo run --release --locked --bin arb_control
```

Ensure the required configuration and input files are present in that directory when using a separate data directory. Do not point it at an empty directory and assume repository configuration will automatically be copied there.

## Use the control page

1. Start `arb_control` as described above.
2. Open `http://127.0.0.1:8766`.
3. In **Exchange and coin selection**, choose the exchanges and assets to monitor.
4. Choose the feed mode:
   - Leave REST discovery unchecked to use the single-symbol WebSocket option for the ten additional venues.
   - Enable REST discovery to use lower-frequency REST snapshots instead for those venues.
5. Optionally enable **multi-venue transfer-route and rebalancing-cost research**. This is route research using verified network information; it does not initiate transfers.
6. Save selections.
7. Press **Start system**.

When Start is pressed, the supervisor runs the catalogue and normalisation stages, builds the asset/network registry, applies the selection to create the selected market universe, and then starts the market collector, scanner and Explorer service. If catalogue collection or normalisation fails, the supervisor is designed not to proceed to start the feeds and scanner. Review the catalogue/normalisation log shown on the page.

The dashboard displays:
- supervisor running/stopped status and uptime;
- recent direct opportunities;
- recent same-exchange cycles;
- recent multi-venue routes;
- catalogue/normalisation output;
- engine and collector logs;
- the exchange/asset selector;
- the Explorer scoreboard panel.

The Explorer's own Start/Stop controls manage its interval scoreboard while the main supervisor is running. Stopping the main engine stops the supervised services.

## How market selection works

The setup configuration is stored in `config/setup.json`. The browser selector writes:

- selected exchange IDs;
- selected asset symbols;
- `market_type: "spot"`;
- the REST discovery option;
- the transfer-route research option.

The selector's default asset list is a starting point, not a promise that each asset is listed on each selected exchange.

The setup builder currently admits **tradable spot crypto/crypto markets** when either the base or quote asset is selected and both assets have accepted crypto identities. Fiat markets are excluded by the current filter; stablecoins such as USDT and USDC can remain as crypto candidates when their identities are verified. Unverified assets are deliberately excluded rather than being matched by ticker alone.

If a selection produces no eligible markets, setup fails rather than installing an empty selected catalogue. Review the generated setup report to see market counts and assets that had no matching market.

## Asset identity and network safety

A ticker symbol is not a globally reliable asset identifier. Different tokens can share symbols, and wrapped or bridged tokens are not automatically interchangeable with their underlying assets.

The registry workflow therefore distinguishes:
- exchange-native asset codes;
- canonical display labels;
- canonical cross-exchange asset identifiers;
- fiat classifications;
- chain/network information;
- verified identities and entries requiring review.

Automatic cross-venue token verification is conservative: it requires matching chain and exact contract-address evidence that is unambiguous for the relevant venue assets and appears on at least two exchanges. Native assets and major stablecoins that do not have contract addresses can also be verified against a small curated reference, but only when BOTH the exchange-native code and the exchange-supplied full name match. Ticker-only matches, external ticker search results, and wrapped/bridged variants are not promoted into the underlying asset identity. Kraken legacy aliases are handled explicitly rather than by blindly stripping prefixes.

The catalogue collector also stores CCXT currency metadata (where the venue exposes it), including exchange-supplied names and raw network/contract fields. Currency metadata collection is supplementary: an unavailable currency endpoint does not invalidate a successfully collected market catalogue. Check the asset metadata audit and unresolved review queue to see which venues supplied usable definitions.

Review these generated files after catalogue collection:

- `normalized_market_data/exchange_asset_registry.jsonl`
- `normalized_market_data/verified_asset_registry.jsonl`
- `normalized_market_data/asset_identity_review_required.jsonl`
- `normalized_market_data/asset_identity_audit.json`

Manual, evidence-backed mappings can be added to `config/asset_identity_overrides.jsonl`. Start from `config/asset_identity_overrides.example.jsonl`. Only add an override after checking the exchange's actual asset definition and network. Do not map a wrapped or bridged asset to its underlying asset without deliberately verified equivalence.

The optional transfer-route research must only be treated as meaningful where the asset and network identity is verified. A network name match alone is not sufficient evidence that deposits and withdrawals are compatible.

## Inventory and account data

The repository includes read-only account inventory collection and reconciliation foundations. These are separate from the default unified market-monitoring startup workflow.

For account configuration, copy an example file:

```sh
cp config/account_connections.example.json config/account_connections.json
```

For a Bitstamp-only initial configuration:

```sh
cp config/account_connections.bitstamp.example.json config/account_connections.json
```

Edit the file to include only accounts you intend to query. Credentials are referenced through environment-variable names; do not put API secrets directly into the JSON file.

Run the read-only account collector separately:

```sh
cargo run --release --locked --bin arb_inventory_live
```

Use exchange API keys with **balance-read permission only**. Disable trading, withdrawals and transfers at the exchange. The collector uses balance reads; it is not an order or transfer client.

The current live inventory collector supports typed CCXT REST balance adapters for Binance, Bybit, Bitstamp, Bitget, Coinbase, OKX, Kraken, MEXC, Gate.io, KuCoin, Crypto.com and BTC Markets, plus a dedicated CoinJar Exchange read-only Bearer-token adapter. CoinJar Exchange uses `ARB_COINJAR_API_KEY`; it does not use a separate secret in this adapter. Check the current example configuration and source before enabling any additional account.

Example for Bitstamp credentials without putting them in shell history:

```sh
read -rsp "Bitstamp API key: " ARB_BITSTAMP_API_KEY; echo
export ARB_BITSTAMP_API_KEY
read -rsp "Bitstamp API secret: " ARB_BITSTAMP_SECRET; echo

cargo run --release --locked --bin arb_inventory_live

unset ARB_BITSTAMP_API_KEY ARB_BITSTAMP_SECRET
```

The collector writes a treasury snapshot, an inventory report and per-account balance baselines under `data/inventory/`. The engine can reconcile post-baseline fill records in `data/trade_history/fills.jsonl` into working inventory. The default baseline age limit is 24 hours and can be adjusted with `ARB_INVENTORY_MAX_AGE_MS`.

Important boundaries:
- only spot account balances are currently supported;
- margin, derivatives, separate funding wallets, open-order reconciliation, deposits, withdrawals and full exchange-ledger history are not covered by this baseline workflow;
- external balance changes require a fresh read-only inventory snapshot and engine restart;
- the baseline expires by default after 24 hours;
- invalid, stale or unmatched account data is intended to stop funded opportunity reconciliation rather than silently use partial inventory.

See [Initial setup](docs/INITIAL_SETUP.md) for the detailed inventory and asset-registry workflow.

## Analysis and route features

The engine code includes the following analysis areas:

- **Direct opportunities:** compares available bid/ask books across venues for the same market and checks candidate depth.
- **Same-venue cycles:** searches multi-step conversion cycles within one venue.
- **Linked inventory routes:** analyses routes using balances pre-positioned across venues.
- **Multi-venue routes:** searches paths across venues and currencies.
- **Fee registry and route cost:** applies venue/market fee policy and route-cost inputs when evaluating candidate paths.
- **Allocation and risk:** applies configured allocation policy and risk checks to candidate opportunities.
- **Treasury and reconciliation:** models available/reserved inventory and applies reconciled fill movements.
- **Ripple analysis:** studies cross-market and cross-venue responses to market movements.
- **Event journal and opportunity tracking:** records market and opportunity events for analysis.

The route engine is intended to evaluate a sequence as a whole. An individual leg that loses value can still be part of a potentially beneficial overall route, but it must not be treated as profitable without accounting for the complete route's costs, constraints and final asset valuation.

The Explorer is a separate screening tool. It compares fresh bid/ask observations for a pair across venues over fixed intervals. When the best bid and best ask are on different venues and the configured gap threshold is met, it awards positive points to the best-bid venue and negative points to the best-ask venue. It is a venue/pair scoreboard, not a trade executor or proof of realised profit.

Fee configuration and route-cost research are documented separately. Do not assume that static/example fee values reflect your actual account tier, negotiated rates, trade size, fee currency or current exchange schedule. Those values must be verified and reconciled against actual fills before using profitability estimates for decisions.

## Data files and runtime outputs

Important repository inputs and generated runtime paths include:

| Path | Purpose |
|---|---|
| `config/setup.json` | Saved exchange, asset and feed-mode selection |
| `config/account_connections.json` | Optional read-only account connection configuration; create from an example |
| `config/asset_identity_overrides.jsonl` | Optional reviewed asset identity overrides |
| `config/fees.json` / `fee_registry.example.json` | Fee configuration/example data |
| `market_catalogues/` | Raw public market catalogue snapshots and download report |
| `normalized_market_data/markets.jsonl` | Normalised market catalogue |
| `normalized_market_data/*registry*.jsonl` | Asset identity registry outputs |
| `data/setup/` | Selected market catalogue and setup reports |
| `data/live_books.jsonl` | Collector order-book snapshot stream consumed by the scanner |
| `data/logs/` | Supervisor-managed process logs |
| `data/inventory/` | Read-only inventory snapshots and reports |
| `data/trade_history/fills.jsonl` | Fill-history input used by reconciliation |
| `data/reconciliation/` | Reconciled inventory movements |
| `data/` | Additional journals, opportunity outputs and runtime state |

Generated data may be overwritten or appended to by subsequent runs. Back up any data you need before cleaning runtime directories or rerunning manual collection workflows. Do not assume that every generated output is committed to Git.

## Configuration and environment

The primary configuration path is `config/setup.json`, written by the browser selector. The example is `config/setup.example.json`.

Optional environment settings referenced by the code include:

| Variable | Purpose |
|---|---|
| `ARB_DATA_DIR` | Root directory for configuration and runtime data |
| `ARB_ENABLE_REST_DISCOVERY` | Supervisor-to-collector setting for REST snapshot mode |
| `ARB_ENABLE_TRANSFER_SCAN` | Enables transfer/rebalancing route research |
| `ARB_ENABLE_BOOK_FEEDS` | Controls scanner's own book-feed path; unified collector integration is used when its book stream is available |
| `ARB_WS_MAX_MARKETS_<VENUE>` | Optional explicit positive per-venue WebSocket market cap; there is no arbitrary default five-market cap |
| `ARB_INVENTORY_MAX_AGE_MS` | Maximum age for an account inventory baseline |
| `ARB_BITSTAMP_API_KEY`, `ARB_BITSTAMP_SECRET` | Bitstamp read-only account credentials |
| `ARB_COINJAR_API_KEY` | CoinJar Exchange read-only Bearer token |

Additional exchange credentials and optional settings are described in the example account configuration and source. Environment-variable defaults and venue-specific names should be checked against the current code before deployment.

## Testing and diagnostics

Run the curated asset identity regression tests with:

```sh
python3 tests/test_asset_identity_names.py
```


Compile all binaries:

```sh
cargo check --locked --all-targets
cargo build --release --locked --bins
```

Run Rust tests:

```sh
cargo test --locked
```

Run formatting check:

```sh
cargo fmt --all -- --check
```

Run Clippy:

```sh
cargo clippy --locked --all-targets -- -D warnings
```

Run Python tests:

```sh
python3 -m unittest discover -s tests -p 'test_*.py'
python3 test_ir_pairs.py
```

Some repository workflows may use a different Clippy warning policy; treat the command above as a strict local check, not a statement that the current CI uses exactly the same flags.

Useful diagnostic binaries include:

- `exchange_ws_smoke`
- `ccxt_ws_test`
- `ws_capacity`
- `benchmark_report`
- `market_eligibility`
- `asset_identity_candidates`
- `arb_monitor`
- `fee_watch`

Check each binary's source and arguments before running it; these are standalone diagnostic or support tools, not dashboard-managed services.

## Security

- Keep the dashboard bound to localhost. Do not expose port `8766` or the Explorer service directly to the public internet.
- Do not commit API credentials, private keys, account secrets or personal data.
- Use read-only API keys for account inventory.
- Disable trading, withdrawals and transfers on exchange API keys used for this project.
- Keep configuration files containing account details out of source control.
- Back up inventory, fill-history and audit data before changing or removing runtime files.
- Treat public market data as untrusted input and verify exchange status, timestamps, book health, liquidity and fees before interpreting an opportunity.

## Known limitations and work not yet complete

This repository is an evolving research and engineering project. It must not be described as production-ready or as an autonomous arbitrage trading system.

The following are important current boundaries:

1. **No live order execution from the unified application.** The supervisor is a discovery/monitoring system. It does not place live orders, withdraw assets or transfer funds.
2. **No autonomous rebalancer.** Transfer and rebalancing route research can be enabled, but the application does not move funds between exchanges.
3. **No complete tax/CGT reporting product.** Trade-history and reconciliation foundations exist, but they are not a complete Australian CGT calculation or tax-reporting system.
4. **Inventory is not a complete live ledger.** The current baseline/fill reconciliation does not continuously poll every exchange for deposits, withdrawals, open orders or other external balance changes.
5. **Exchange coverage must be tested in the target environment.** Exchange API behaviour, rate limits, symbol support, WebSocket subscription capacity and network conditions can change.
6. **Identity coverage is deliberately incomplete where evidence is insufficient.** Review unresolved assets and overrides; do not weaken identity checks just to increase the number of markets.
7. **Fee accuracy requires account-specific verification.** Actual fees can vary by venue, market, tier, volume, maker/taker status, promotions, fee currency and order size. Expected fees should be reconciled with actual fill fees.
8. **Runtime integration still needs end-to-end verification.** Successful compilation and unit tests alone do not prove that the full multi-exchange system starts reliably, receives every intended feed, handles disconnects correctly or produces economically executable routes.
9. **No profitability guarantee.** Slippage, depth, latency, stale books, partial fills, exchange outages, transfer restrictions, conversion costs and changing prices can eliminate an apparent spread.

Before considering any live execution work, complete the runtime smoke tests, validate feed health and market coverage, reconcile expected versus actual fees, test failure and restart behaviour, and independently review execution, custody, security and tax controls.

## Project documentation

The following documents contain the deeper design and operational details:

- [Initial setup and inventory workflow](docs/INITIAL_SETUP.md)
- [Consolidation audit and outstanding verification](docs/CONSOLIDATION_AUDIT.md)
- [Engine implementation notes](ENGINE_IMPLEMENTATION.md)
- [Rebuild architecture](docs/REBUILD_ARCHITECTURE.md)
- [HTTP control dashboard](docs/HTTP_CONTROL_DASHBOARD.md)
- [Explorer scoreboard](docs/EXPLORER.md)
- [Route cost accounting](docs/ROUTE_COST_ACCOUNTING.md)
- [Venue capability matrix](docs/venue_capability_matrix.md)
- [Discovery workflow](docs/RUN_DISCOVERY.md)
- [Historical market analysis](docs/HISTORICAL_MARKET_ANALYSIS.md)
- [Docker sandbox notes](docs/DOCKER_SANDBOX.md)
- [Fee schedule monitoring](docs/fee-schedule-monitoring.md)

## License

No license file is currently specified in this repository. Unless and until a license is added, do not assume that the project is licensed for unrestricted reuse, redistribution or commercial use.

# Arbitrage System Rebuild Architecture

**Status:** Architecture proposal for review; not an implementation specification until accepted.  
**Base audited:** `engine-core` branch, as inspected on 17 December 2026.  
**Purpose:** Re-establish the agreed system design before further engine implementation.

## 1. Governing requirements

The system is user-directed. The existence of an exchange, asset, market, adapter, or balance in a registry never authorises the system to activate or trade it.

The user must be able to configure, without editing or recompiling Rust:

- Which exchanges are in scope.
- Which assets/coins are in scope.
- Which discovered markets are active.
- Which venues are permitted for monitoring, paper trading, and (only in a later explicitly authorised phase) live trading.
- The maximum fraction and absolute amount of treasury that one arbitrage cycle may commit.
- Per-venue and per-asset exposure limits.
- Minimum net profit, liquidity and confidence requirements.
- Maximum route length (one to five legs), concurrent cycles and order sizes.
- Rebalancing policy and whether transfers are permitted.
- Operating mode and emergency stop.

**Default-deny rule:** an exchange or market not explicitly selected is inactive. A market selected for monitoring is not thereby approved for trading.

## 2. Discovery-first operation (the original strategy)

The first operational stage is broad discovery and observation, not user-selected soft-start monitoring. The purpose is to establish empirically which venues and markets produce worthwhile opportunities and which data feeds are reliable.

### Stage 1 — discovery and observation
1. Build/refresh broad candidate exchange, spot-market, asset-identity and venue-capability catalogues.
2. Observe the broad candidate market universe using quota-aware multiplexed WebSockets where available and conservative REST snapshot sampling where a suitable stream adapter is not yet wired.
3. Record market-level books, exchange/local timestamps, spread, top-of-book and depth, update cadence, data gaps, sequence/checksum faults, reconnects, rate limits and coverage.
4. Compare cross-venue books only where asset identity is sufficiently verified; report unverified ticker matches separately.
5. Measure how often gross opportunities occur, how long they persist and whether they survive executable depth, verified fees, slippage and inventory/rebalancing costs.
6. Rank venues, markets and route families with sample size, data quality and confidence visible. Poor coverage or stale books must not promote a market.
7. Let the observation window be evidence-led; do not assume a short fixed period is statistically sufficient.

Discovery monitoring is public-data research only. It does not authorise paper or live orders, and does not require the user to preselect a tiny set of markets. Broad discovery must still respect each exchange's documented request, connection and subscription limits.

### Stage 2 — user-selected operational universe
After reviewing the discovery report, the user chooses exchanges, assets and exact markets for intensive monitoring and later paper operation.

1. Load the passive catalogues and discovery ranking.
2. Present venues, market-data capabilities, feed quality, fees and identity confidence.
3. User selects exchanges, canonical assets and exact spot markets.
4. Resolve selected assets to verified canonical identities; show ambiguous identities rather than silently matching them.
5. Preview exact markets, unsupported selections, connection/subscription load, account eligibility and catalogue age warnings.
6. User confirms activation. Only selected operational markets are started for intensive monitoring.
7. Monitoring permission remains separate from paper and live permission.
8. Persist selection and activation history; never silently broaden it on restart.
9. Apply add/remove changes through controlled subscription changes or restart only affected adapters where required.

The existing arb_setup utility is a candidate for Stage 2. It must not suppress the broad Stage 1 discovery universe.

## 3. Separate catalogues from active configuration

These concepts must not be conflated:

| Data | Meaning | Does it activate a feed? |
|---|---|---|
| Exchange catalogue | Known venues, adapter support and capabilities | No |
| Asset identity registry | Venue-specific codes mapped to canonical assets, with verification evidence | No |
| Market catalogue | Discovered venue symbols, status, limits and precision | No |
| Fee schedule/register | Maker/taker, tier, special rates, withdrawal/network fees and confidence/effective dates | No |
| Active selection | User-approved venues, assets and exact markets for this run | Yes, for monitoring only |
| Trading permissions | Separate explicit authorisation for paper/live execution | Only the relevant mode |

Catalogues are research/reference data. Active selection is user intent. Permissions are safety controls. Keep them separate in storage, code and user interface.

## 4. Configuration model

Use versioned, validated configuration with migration support. The exact JSON/TOML representation can be settled during implementation, but the logical model must include:

### 4.1 Operating profile
- Profile name and schema version.
- Mode: catalogue-only, monitor, paper, or live (live unavailable until separately implemented and approved).
- Explicit selected venue IDs.
- Explicit selected canonical assets.
- Optional exact market allow-list/deny-list.
- Market type (initially spot only).
- Auto-start policy and configuration revision.

### 4.2 Venue and market permissions
Each venue has independent flags for catalogue discovery, monitoring, paper execution and live execution. Each market has its own active/disabled state and reason. Live permission defaults false and cannot be inferred from monitor or paper permission.

### 4.3 Risk and treasury controls
- Maximum treasury fraction per cycle (user-set hard ceiling).
- Maximum absolute notional per cycle.
- Maximum total committed capital across concurrent cycles.
- Per-venue and per-asset exposure caps.
- Minimum net profit in quote currency and percentage, after trading fees, slippage, expected transfer/rebalancing cost and other known costs.
- Profit-scaled allocation curve with configurable minimum/maximum fractions, always bounded by the user's hard cap.
- Maximum order size, minimum liquidity/depth and maximum permitted book age.
- Maximum route legs, from one through five.
- Maximum simultaneous cycles and outstanding orders.
- Explicit policy for third-asset fees and uncertain fee estimates.
- Stop-new-cycles and emergency stop controls.

The cycle cap is calculated against a defined treasury valuation snapshot and reserve policy. It applies to the aggregate capital committed across all legs of that cycle, not independently to every leg. Reservations must prevent two concurrent cycles from each spending the same available capital.

### 4.4 Treasury and inventory
Track balances by venue and asset: total, available, reserved, in-flight, liabilities/fees, timestamp, source and confidence. Distinguish exchange-reported balances from internal estimates. No balance is assumed available merely because it appears in an import file.

## 5. Target component architecture

1. **Configuration and control plane** — validates user settings, manages profiles, revisions, permissions and runtime changes.
2. **Catalogue services** — exchange capabilities, market discovery, canonical asset identity and market rules. No trading authority.
3. **Fee and cost service** — expected maker/taker fees, volume tiers, negotiated rates, withdrawal/network costs, conversion costs and confidence/validity dates. Reconcile expected fees against actual fills.
4. **Market-data service** — starts only selected feeds; normalises snapshots/deltas; validates sequence/checksum; tracks freshness, latency and faults; provides bounded backpressure and controlled recovery.
5. **Order-book store** — maintains only active market books, with explicit synchronisation/health state. Invalid or stale books cannot be used for route decisions.
6. **Opportunity and route engine** — finds direct and multi-leg routes (up to five legs), including cross-venue and same-venue routes. A route may contain a negative-return intermediate leg only when the complete route's net result meets policy.
7. **Cost and profitability engine** — calculates executable size using order-book depth, precision, fees, slippage, transfer/rebalancing costs and uncertainty. No gross-spread-only ranking.
8. **Treasury and allocation engine** — reserves capital atomically, enforces aggregate cycle and exposure caps, scales allocation by net return and liquidity, and accounts for inventory already held.
9. **Execution state machine** — later phase; order intent, acknowledgement, partial fill, cancellation, timeout, recovery and reconciliation. No live order placement in the current market-data collector.
10. **Rebalancing engine** — evaluates inventory drift and transfer costs; can identify a second arbitrage/rebalancing opportunity, but includes all costs and never transfers without separate permission.
11. **Trade/event ledger and audit** — append-only event history for market observations, decisions, orders, fills, fee estimates/actuals, balance changes, transfers and configuration changes. Preserve enough detail for later tax/CGT accounting; do not present it as tax advice.
12. **Health and operator interface** — shows selected universe, active connections/markets, feed health, latency, queue pressure, treasury usage, route decisions, rejections and fault history.

Components communicate through typed events/interfaces. Exchange-specific code remains behind adapters; strategy and risk logic must not depend on a particular exchange library's types.

## 6. Required invariants

- No unselected venue or market starts.
- No live order is possible unless live mode and the specific venue/market permissions are explicitly enabled; current release remains monitor/paper only.
- No route may use a stale, unsynchronised, incomplete or invalid book.
- No cycle may exceed either its percentage cap or absolute notional cap.
- Concurrent reservations cannot over-allocate treasury.
- Profitability is net of all known costs; unknown material costs lower confidence or disqualify the route.
- A route is not actionable solely because its displayed spread is positive.
- Every decision records the configuration revision, input book timestamps, fee schedule version, treasury snapshot, estimated costs and rejection/selection reason.
- Configuration changes are validated atomically; invalid changes do not partially activate.
- Restart and recovery must not duplicate orders or reservations (when execution is eventually implemented).

## 7. Current repository audit: verified observations

The following observations are based on the inspected architecture-rebuild source, based on engine-core commit 1f20931.

### Existing pieces worth preserving and evaluating
- Market catalogue collection and normalization, including paginated Bybit and Coinbase catalogue handling.
- Exchange asset registry generation, conservative identity mapping and unresolved-identity reports.
- Native WebSocket adapters for Coinbase Exchange, Kraken v2, Gate.io, Bitstamp, CoinJar, BTC Markets and MEXC.
- CCXT Pro multi-symbol adapters for Binance, Bybit, Bitget, Crypto.com, KuCoin and OKX.
- CCXT Pro single-symbol adapters for BingX, Bitfinex, Bitrue, Bitvavo, LBank, Phemex, Poloniex, Toobit, Upbit and WhiteBIT.
- CCXT REST snapshot pollers for ten venues. These are low-frequency discovery inputs, not streaming feeds.
- Typed market events, BookStore validation, Kraken/BTC Markets checksum work, MEXC Protobuf snapshot/delta alignment, event journal and venue health monitoring.
- Existing fee, direct opportunity, multi-leg route, treasury, allocation, transfer, paper, risk and reconciliation modules. End-to-end correctness still needs to be established.
- arb_setup selection utility for the later user-selected operational universe.
- Monitor-only trade-control default. Live order placement is not implemented/enabled.

### Confirmed implementation gaps and corrections
- Broad discovery and selected operational markets are different universes. market_collector loads the broad market registry for discovery. arb_setup's selected_markets.jsonl belongs to the later operational stage; it must not prematurely restrict discovery.
- Single-symbol CCXT Pro feeds default to five markets per venue using static asset/quote priority. This is a bounded sample, not a liquidity ranking.
- The REST poller module covers ten venues, not eleven. REST snapshots must be reported separately from WebSocket streams.
- The collector now supports Ctrl-C and optional bounded runs, cancels and joins feed tasks, and flushes output files. Automatic JSONL rotation/retention is still not implemented.
- REST discovery is opt-in through ARB_ENABLE_REST_DISCOVERY=1. When enabled, ten REST pollers replace (rather than duplicate) the ten single-symbol CCXT Pro feeds.
- Capability records must distinguish Cargo feature, adapter source, launcher wiring, first valid snapshot, continuous deltas and soak-test evidence. None may be inferred from another.

### Not yet verified
- Full runtime feed acceptance for every exchange and subscribed market.
- Complete market-by-market coverage and feed provenance in rankings.
- Automatic log rotation and bounded multi-day disk retention.
- Fee-aware cross-exchange ranking using verified account fee tiers and actual depth/slippage.
- Complete integration of transfer/rebalancing costs into every route.
- End-to-end five-leg route, aggregate treasury cap and concurrent reservation correctness.
- Live order placement and reconciliation. Live execution remains outside the current scope.

## 8. Rebuild plan and acceptance gates

### Phase 0 — preserve and reconcile
Preserve branches and untracked local work; inventory modules, binaries, registries, schemas, tests and CI; reconcile capability documentation with actual launchers.

**Gate:** reproducible source inventory and truthful feed capability report.

### Phase 1 — runnable discovery and observation
Refresh broad public spot catalogues and asset identity records; use multiplexed WebSockets where implemented and conservative REST snapshots for additional discovery venues; add graceful shutdown and bounded runs; record market observations and health; measure coverage, book quality, latency, spreads, depth, reconnects and rate limits.

**Gate:** a bounded local run produces valid books, health records and a reproducible diagnostic report.

### Phase 2 — discovery analytics and empirical ranking
Measure frequency, duration and depth of cross-venue opportunities; apply verified fees and conservative slippage estimates; study cross-exchange BTC/altcoin ripple and reversal behaviour; publish rankings with sample size and data-quality confidence.

**Gate:** replayable ranking report; unknown fees and uncertain asset identity are never treated as known/profitable.

### Phase 3 — user-selected operational universe
Use discovery results for user selection of venues, assets and exact markets; persist selection and preview subscription load; enforce independent monitor, paper and live permissions.

**Gate:** only user-confirmed operational markets are activated for intensive monitoring; broad discovery remains unaffected.

### Phase 4 — fees, costs and treasury
Normalise venue fee schedules, account tiers and special rates; reconcile actual fees by fill; verify balances and atomic reservations; add valuation, exposure, reserve and aggregate cycle-cap enforcement.

**Gate:** deterministic tests for base/quote/third-asset fees, volume tiers, partial fills, concurrent reservations and cycle caps.

### Phase 5 — opportunity and route engine
Validate direct opportunities against executable depth; verify paths up to five legs; allow negative intermediate legs only where the complete route is net profitable; include rebalancing/inventory costs and opportunity cost.

**Gate:** replay tests with known books and fee schedules, including profitable, unprofitable, stale, illiquid and partial-depth cases.

### Phase 6 — paper execution and accounting
Simulate order lifecycle against live/replayed books; record decisions, simulated fills, costs and treasury movements; reconcile expected versus actual/simulated fees; export transaction records.

**Gate:** reproducible paper sessions and ledger reconciliation.

### Phase 7 — rebalancing and operational controls
Model inventory targets and transfer routes, fees, limits and delays; search for rebalancing opportunities that can also create arbitrage value; require explicit transfer permissions; add alerts, kill switch and recovery.

**Gate:** simulation demonstrates no hidden transfer assumption and complete cost attribution.

### Phase 8 — live trading readiness (separate approval)
Not part of the current build. Requires exchange-specific order integration, credential security, idempotency, partial-fill recovery, cancel/replace correctness, rate-limit compliance, reconciliation, hard risk limits, extensive paper/sandbox evidence and separate explicit user approval.

## 9. Initial soft-start example (illustrative only)

A small operational profile may be selected only after discovery ranking. Any example venue, asset or allocation is illustrative, not a default. The user chooses the actual venues, assets and limits.

## 10. Immediate next engineering task

The immediate task is to run a bounded public-data discovery trial using docs/RUN_DISCOVERY.md, then inspect the resulting feed coverage and data quality. Do not start paper or live execution from gross-spread diagnostics.

**No live orders, deposits, withdrawals or transfers are enabled by this milestone.**

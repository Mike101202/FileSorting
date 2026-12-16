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

## 2. Soft-start operation (a core requirement)

The first run is deliberately small. The user selects a few exchanges and a few assets; the system validates what is available and activates only the resulting selected markets. It must not launch every supported venue or every catalogue market by default.

Expected workflow:

1. Load the complete, passive exchange, asset, market, fee and capability catalogues. Loading a registry does not open exchange connections.
2. Present available exchanges and their capabilities/status to the user.
3. User selects exchanges and assets, and chooses spot market scope initially.
4. Resolve selected assets to verified canonical identities; show ambiguous/unverified identities rather than silently matching them.
5. Derive the exact market set on the selected venues that contains the selected assets, subject to explicit pair-selection rules.
6. Show a preview: selected venues, markets per venue, assets, unsupported selections, estimated connection/subscription load and any catalogue age warnings.
7. User confirms activation. Only those selected market feeds are started.
8. Start in monitor-only mode. Validate snapshots, sequence/checksum behaviour, freshness, latency, liquidity and feed health.
9. User may add/remove venues, assets or individual markets at runtime. Apply a controlled subscription change or restart only the affected adapter where dynamic changes are unsupported. Do not restart unrelated feeds.
10. Persist the selection and activation history. On restart, restore the saved selection, but require explicit policy for whether feeds auto-start; never silently broaden it.

A soft start is a first-class operating mode, not a temporary testing hack.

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

The following are observations from the inspected `engine-core` source, not assumptions about uninspected files:

### Existing pieces worth preserving and evaluating
- `src/bin/arb_setup.rs` reads `config/setup.json`, selects exchanges/assets, filters a market catalogue and writes `data/setup/selected_markets.jsonl`, a JSON report and HTML report.
- `config/setup.example.json` already demonstrates exchange and asset selection.
- `src/bin/market_collector.rs` loads `normalized_market_data/markets.jsonl` and the asset registry, then calls all three feed launch functions.
- `src/engine/market_registry.rs` has market lookup and per-venue subscription generation.
- `src/engine/treasury.rs` has a balance ledger with available/reserved/in-flight fields and fill application logic.
- `config/trade_control.json` defaults to monitor mode and stop-new-trades; its reason says live order placement is not implemented.
- `src/engine` includes existing book, execution, fee, allocation, direct-opportunity and multi-leg-related work that should be assessed and tested rather than discarded wholesale.

### Confirmed architecture gap
The setup utility writes a selected catalogue to `data/setup/selected_markets.jsonl`, but the inspected `market_collector.rs` does not read that file. It loads the full market registry and passes it to the feed launch functions. Therefore the existence of setup selection does not, by itself, constrain the collector's active subscriptions. This is the concrete mismatch that must be corrected.

The setup utility's current selection logic includes a market when either its base or quote asset is selected (after identity checks); it does not require both assets to be selected. The intended rule should be made explicit in the UI/configuration and tests rather than left implicit.

The collector's startup message lists broad venue coverage, and the feed modules have shared CCXT bootstrap gating and fault-recovery work. Those mechanisms do not implement user-directed selection. A serialized catalogue bootstrap is not a substitute for selecting a small set of markets.

### Not yet verified
This document does not claim that every existing engine module is correct, complete, integrated or safe. The full dependency graph, all route-engine behaviour, fee reconciliation, runtime reconfiguration, execution safety, disk retention/rotation, graceful shutdown and end-to-end tests still require a source-level audit.

## 8. Rebuild plan and acceptance gates

### Phase 0 — Freeze and audit
- Preserve current branches and untracked local work; no destructive reset/clean.
- Inventory modules, binaries, registries, schemas, tests and CI.
- Trace the actual data path from user config to subscriptions and from books to route candidates.
- Classify every component: keep, refactor, rewrite, retire, or unknown.
- Record each finding with file/test evidence.

**Gate:** reviewed component inventory and dependency map. No speculative rewrite.

### Phase 1 — Configuration/control plane and soft start
- Define versioned schemas and validation.
- Make setup selection the single source of active-market intent.
- Add preview/dry-run output showing exact markets before connection.
- Make collector consume only the selected market set.
- Enforce venue/asset/market allow-lists in every adapter launch path.
- Add tests proving unselected markets never subscribe.
- Add safe runtime add/remove behaviour or documented affected-feed restart.

**Gate:** tests demonstrate that selecting 2 venues and 3 assets starts only the exact validated market set; empty, ambiguous or invalid selection fails closed.

### Phase 2 — Reliable market data
- Test adapter-specific snapshot/delta sequence semantics and checksums.
- Control REST bootstrap and WebSocket rate limits per venue.
- Bound retries, backoff, event queues and logs.
- Add per-market health and stale-book invalidation.
- Add graceful shutdown and durable flush behaviour.

**Gate:** stable selected-market soak test with measured event loss, stale books, latency, CPU, memory and disk growth.

### Phase 3 — Fees, costs and treasury
- Normalise venue fee schedules, account tiers and special rates.
- Estimate and reconcile actual fees by fill.
- Import/verify balances and maintain atomic reservations.
- Add valuation, exposure, reserve and cycle-cap enforcement.

**Gate:** deterministic tests for fees in base/quote/third asset, volume tiers, partial fills, concurrent reservations and cycle caps.

### Phase 4 — Opportunity and route engine
- Validate direct opportunities against executable order-book depth.
- Implement/verify paths up to five legs.
- Include negative intermediate legs where total net route is positive and policy-compliant.
- Include rebalancing/inventory costs and opportunity cost.
- Rank by net expected return, confidence, liquidity and capital use.

**Gate:** replay tests with known books and fee schedules, including profitable, unprofitable, stale, illiquid and partial-depth cases.

### Phase 5 — Paper execution and accounting
- Implement order lifecycle simulation against live/replayed books.
- Record decisions, simulated fills, costs and treasury movements.
- Reconcile expected versus actual/simulated fees.
- Export complete transaction records for accounting review.

**Gate:** reproducible paper sessions and ledger reconciliation.

### Phase 6 — Rebalancing and operational controls
- Model inventory targets and transfer routes, fees, limits and delays.
- Search for rebalancing opportunities that can also create arbitrage value.
- Require explicit transfer permissions and safeguards.
- Add alerts, kill switch, recovery and operational reports.

**Gate:** replay/simulation demonstrates no hidden transfer assumption and complete cost attribution.

### Phase 7 — Live trading readiness (separate approval)
Not part of the current build. Requires exchange-specific order integration, credentials security, idempotency, partial-fill recovery, cancel/replace correctness, rate-limit compliance, reconciliation, hard risk limits, extensive paper/live-sandbox evidence and a separate explicit user decision. No automatic transition from paper to live.

## 9. Initial soft-start example (illustrative only)

A small first profile might select Bitstamp and Kraken, BTC and ETH, spot markets, monitor-only mode, and a 5% maximum treasury cycle allocation. These are examples, not defaults or recommendations. The user chooses the actual venues, assets and limits.

The system should report exactly which markets were selected from the current catalogue. It must not invent missing pairs or quietly expand the universe.

## 10. Immediate next engineering task

Implement Phase 0 audit and Phase 1 selection enforcement before resuming broad collector testing. Specifically, trace every feed launcher and make the active-market set an explicit input, not an implicit side effect of loading the full registry. Add tests at the boundary where subscriptions are created.

**No more broad all-exchange/all-market collector runs until the soft-start invariant is enforced and tested.**

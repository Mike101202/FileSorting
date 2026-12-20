# Consolidation audit

**Target:** `consolidated-unified-system`  
**Repository:** `Mike101202/FileSorting`  
**Purpose:** Record the branch inventory, implementation choices, integration work and outstanding verification before any source branches are removed.

## Branch inventory

The repository had 21 source branches at the time of this audit:

| Source branch | Audited head |
|---|---|
| `analysis/historical-relative-market-scanner` | `81d54f6430b6560c2a3c0671cdc36aaf36373317` |
| `architecture-rebuild` | `53ab4a535a752c525afd6f5c087996cc5c104ea6` |
| `asset-registry-audit-fixes` | `900924ebd978f16e4bbf874a7e5fc1c7696adb76` |
| `catalogue-expand-10-ccxt` | `58698f7f7dca5ceaf15c7bb99b4a73818ea2829f` |
| `engine-core` | `4f63a46ae97f520660914dc274df6b2dedeedb53` |
| `explorer-scoreboard` | `d79082847d01cc79a7e5bffb4beb8a67945d2d6d` |
| `feat/http-control-dashboard` | `5980901592f1778e1ff5c029eb4448315a27be55` |
| `feat/pair-ranking-cycle-pipeline` | `50d361d270063a10348e522c964f0fc5d08fa4fa` |
| `fee-registry-account-volume` | `5bf27008cc774c6ea5cd4004696f2a9f9828944b` |
| `fee-registry-final` | `ba353f471f0d8f3c30442183ae6ba59b1dc3d595` |
| `fee-registry-final-v2` | `44e1977657a188b81f840c3d1ebff022ad68e568` |
| `fee-registry-final-v3` | `c332b737bb4953d3900a12ea1529f280fe69dbf2` |
| `fee-registry-final-v4` | `da0f3b06f9686abbc08cce22cee32764ad135062` |
| `fee-registry-on-current-metadata` | `f75f0882f491fedb9cd6b980caefa85bcd4488b6` |
| `feed-stability-fix` | `b94576dda72e11767ef117b5122db4153b4cafca` |
| `fix/live-feed-reliability-2026-12-18` | `082dfe90b01493157eca54faee8e68d79b768b10` |
| `main` | `243223ff7f0bdb5eb3fad876221ef8f6a5d1590b` |
| `perf/event-driven-market-monitors` | `d67aa3ebca51ef4eaa660fbb23b49afdb5deceea` |
| `recovery/trial03-feed-restoration` | `f78101ea0e90dba606516fc5457eefd7f6558c75` |
| `refactor/single-market-state` | `42940caf95fe28c3285fc9ba33cbbdabeb812d79` |
| `work/arbitrage-discovery-execution` | `3dfe085d451d255dda8f87d85d1ce14729b30512` |

## File inventory comparison

The recursive Git tree at each of the 21 source branch heads was compared with the consolidated branch tree. Every tracked file path present at those source heads is represented in the consolidated tree; no source-branch-only file path was found.

This is a path-level result, not proof that all implementations are equivalent. Numerous files have different blob contents between branches, so the substantive comparison must be based on code and behaviour rather than filenames.

The main branch's tracked asset metadata snapshots and audit files were also checked by blob SHA. The raw exchange snapshots, normalised asset/network data and supporting research files in that tree were identical in the consolidated tree.

## Implementation choices verified so far

- The pair-ranking pipeline versions of allocation, ripple, route and route-cost code are retained in the consolidated branch.
- The fee registry retains the more capable current-metadata implementation: market-specific overrides, maker/taker overrides, account schedules, volume tiers, third-token fees, minimum fees and fee rounding.
- The single-symbol CCXT Pro feed has no arbitrary default five-market cap. A cap is applied only when explicitly configured by the operator.
- The Coinbase native feed contains market-scoped invalid-book recovery, so one malformed product does not automatically quarantine every product on the multiplexed connection.
- The collector supports six CCXT multiplexed WebSocket venues, seven native WebSocket venues and ten additional venues through single-symbol WebSocket feeds or the selectable REST polling alternative.
- The scanner includes direct opportunities, same-venue cycles, linked pre-positioned inventory routes, multi-venue routes, fee reconciliation, treasury accounting, allocation, risk checks and ripple analysis.
- Explorer remains a separate scoreboard/analysis section; the earlier scanner dashboard remains present as its own section.

## Unified integration changes made during this audit

1. The exchange/asset selector is now served under the main control server at `/setup`. Its API calls are proxied through the same origin, rather than requiring the user to open a second browser address.
2. First-run setup no longer requires a pre-existing normalised market catalogue merely to save an exchange/asset selection.
3. The unified Start operation now runs `arb_catalogue` first, including market downloads, normalisation and asset/network registry generation; it then runs `arb_setup` and starts the runtime services. A failed catalogue or normalisation step prevents the scanner and feeds from starting.
4. The setup page exposes the choice between single-symbol WebSockets and the lower-frequency REST alternative for the ten additional venues.
5. The setup page exposes the optional multi-venue transfer-route/rebalancing-cost research switch, which is passed to the scanner process.
6. The collector writes validated full-book snapshots to `data/live_books.jsonl`. The scanner now tails that stream and feeds those books into its existing journal and opportunity-analysis pipeline. This avoids launching a duplicate set of market-wide order-book connections just to feed the scanner.
7. Catalogue, scanner and collector logs are exposed on the unified dashboard.

## Outstanding verification and known boundaries

This document is an audit record, not a completion certificate.

- The latest CI run must finish successfully on the latest consolidated commit, including all-target compilation, explicit service compilation, Rust tests, Clippy and Python tests.
- The unified application still needs a runtime smoke test against actual selected exchange catalogues and public market feeds.
- The route/transfer research is implemented, but automated withdrawals/transfers are not enabled. No private-key order execution is enabled by this monitoring build.
- The current project has inventory baselines and fill reconciliation; it does not yet provide a complete Australian CGT/tax-reporting product.
- The multi-venue route scanner prices verified transfer/rebalancing paths; a separate autonomous fund-moving rebalancer is not enabled.
- The original branches are source material until all code-level differences and runtime checks have been reconciled. Do not delete them based solely on this path inventory.


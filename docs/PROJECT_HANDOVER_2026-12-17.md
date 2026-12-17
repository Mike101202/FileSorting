# Cryptocurrency Arbitrage System — Project Handover and Recovery Record

**Prepared:** 17 December 2026  
**Repository:** [Mike101202/FileSorting](https://github.com/Mike101202/FileSorting)  
**Document branch:** `architecture-rebuild`  
**Purpose:** Consolidate the system concept, agreed requirements, exchange research, actual repository state, recoverable work, known failures, and the next implementation sequence after an extended development history.

> **Evidence rule:** This document deliberately distinguishes source-code facts, CI results, user-reported live tests, official exchange documentation, historical research notes, and unresolved questions. A dependency feature, a WebSocket HTTP 101 handshake, a successful market-catalogue load, or a green compile is not proof of a reliable live order book. Where an exchange limit has not been verified from current official documentation, it is marked **not verified** rather than guessed.

---

## 1. Executive summary

The project is a Rust-based, multi-exchange cryptocurrency arbitrage research and execution system. The intended system is not a simple spread scanner. It is a multi-venue, multi-asset route engine with pre-positioned treasury, fee-aware executable sizing, inventory/rebalancing costs, a persistent trade and decision ledger, and eventually controlled paper and live execution.

The original development sequence matters:

1. Discover a broad universe of exchanges and spot markets.
2. Observe that universe over a meaningful period.
3. Measure real market-data quality and the frequency, size, persistence and liquidity of apparent opportunities.
4. Rank exchanges, pairs and routes using measured evidence and known costs.
5. The user then chooses the exchanges, assets and markets worth pursuing intensively.
6. Build the selected operational universe, then route analysis and paper execution.
7. Only after separate approval and extensive validation consider live orders.

**The first stage is not to force the user to choose a tiny set of markets.** The first stage is to find out where the opportunities are. Discovery monitoring is not trading permission. A market can be observed without being approved for paper or live execution.

The GitHub repository contains useful and substantial work: market/asset catalogues, multiple feed adapters, order-book state and validation, fee-aware conversion/route logic, treasury structures, paper/execution/risk modules, journaling and monitoring. There is also a material mismatch between some documentation and the actual launcher. The current collector does not launch the REST poller module, despite the capability document saying it does. The collector also has no visible Ctrl-C/shutdown branch in the inspected source. Those discrepancies must be resolved before any long-duration collection test.

**Current safe status:** no live order placement is enabled. Treat all exchange data as research/monitoring only until each adapter has passed live acceptance tests. Do not deposit or transfer funds as part of data-feed testing.

---

## 2. The concept and trading strategy

### 2.1 Main objective

Find and exploit price/flow differences across exchanges and across trading pairs, while calculating whether a complete executable sequence is profitable after all relevant costs.

The system is intended to compare:
- The same asset on different exchanges.
- Different quote currencies for the same asset.
- Direct cross-exchange opportunities using balances already held at both venues.
- Same-exchange triangular or multi-leg conversions.
- Multi-exchange routes where the necessary balances are pre-positioned.
- Up to five trading legs in a route.
- Rebalancing routes and opportunities that can restore inventory while potentially earning an additional arbitrage return.

A route can contain a negative-return intermediate conversion if the complete sequence is better and the whole route clears all risk and net-profit requirements. The engine must not reject a route merely because one intermediate leg loses a small amount.

### 2.2 Pre-positioned capital

The design deliberately avoids relying on moving funds between exchanges after detecting an opportunity. Deposits and withdrawals are too slow and uncertain for immediate arbitrage.

Capital is therefore pre-positioned across several exchanges and, where appropriate, across several currencies. The route engine must know which asset is available at which venue. A BTC balance on Bitstamp is not automatically available to fund a trade on Kraken.

The user originally described approximately 20,000 in Bitcoin as seed capital and identified Bitstamp as the initial venue. The user also has an existing CoinJar account. CoinJar must remain a candidate, but the account product/type and its API/trading eligibility must be checked before assuming access to CoinJar Exchange functionality. The user is willing to open accounts at other exchanges; the exchange shortlist must not be limited to current accounts.

A separate rebalancing engine is required because repeated arbitrage changes the distribution of inventory across venues and assets.

### 2.3 Cost model — a core differentiator

Gross spread is not profit. Every route must account for:
- Maker/taker fees, according to the actual account tier and order type.
- Negotiated or promotional fee schedules.
- Fee currency (base, quote, or third token).
- Minimum fees, rounding and fee-token availability.
- Order-book depth and executable volume.
- Slippage and market impact at the intended trade size.
- Market precision, minimum notional, minimum/maximum amount and lot rules.
- Conversion costs between quote currencies.
- Cross-exchange transfer/network fees where a transfer is actually part of the route.
- Inventory restoration/rebalancing costs after the route.
- Time delay and the risk that an opportunity expires before execution.
- Uncertainty in any fee, balance, market-data or transfer assumption.

The user specifically requires expected fees to be compared with actual fees after each trade. Trade history is not merely an audit log; it is a feedback source for improving future cost estimates and fund allocation.

Do not add fees denominated in different assets without converting them using a timestamped, executable valuation. Do not charge the same transfer twice: distinguish a transfer that is part of a route from the later cost of restoring inventory.

### 2.4 Treasury allocation and limits

The user must control:
- Maximum fraction of treasury committed by one complete arbitrage cycle.
- Maximum absolute amount committed by one cycle.
- Maximum total capital reserved across concurrent cycles.
- Venue and asset exposure limits.
- Maximum order sizes.
- Minimum net profit and minimum liquidity.
- Maximum route length (one to five legs).
- Maximum simultaneous cycles.
- Rebalancing and transfer permissions.

The cycle percentage cap applies to the **aggregate capital committed by the entire route**, not separately to each leg. A reservation system must stop concurrent cycles from spending the same available funds.

Allocation should scale with net profit percentage: a small edge receives a smaller allocation; a materially larger, robust edge can receive a larger allocation, always below the user’s hard cap. Liquidity and confidence should break ties between similar expected returns. Prefer routes that use inventory already held at a venue when that avoids an otherwise necessary rebalance.

### 2.5 Market shocks and ripple research

The user proposed studying exchange-specific price spikes and the propagation of those movements:
- A BTC spike on one exchange may propagate to other exchanges.
- The movement may create opportunities in several altcoins, not just BTC.
- A negative BTC shock may create a reverse or symmetric flow.
- Some venues, possibly including higher-fee venues, may react more slowly and provide longer-lived opportunities.

These are hypotheses to test, not assumptions to build into the ranking. The discovery/observation engine should record event timestamps, exchange reaction lags, cross-asset response, spread duration, book depth and net executable value. It must also test the reverse direction and avoid survivorship bias.

---

## 3. Agreed operating principles

1. **Discovery before selection.** Broad observation is the first strategy stage. User selection comes after evidence-based ranking.
2. **Monitoring is not trading permission.** A market may be monitored without being approved for paper or live orders.
3. **No assumed exchange support.** A library feature or adapter file is not proof of working market data.
4. **No assumed asset identity.** Matching ticker symbols is not enough to establish that two assets are the same transferable/tradable asset.
5. **Fail closed.** Unknown material fees, uncertain asset mappings, stale books, sequence gaps or incomplete routes must lower confidence or reject the candidate.
6. **WebSockets for continuous data.** Slow sequential REST order-book polling is useful for discovery, diagnostics or fallback, but it is not a substitute for continuous WebSocket market data in latency-sensitive arbitrage.
7. **Multiplex where the exchange supports it.** Do not create one connection per market unnecessarily. Respect the specific exchange's limits.
8. **Keep Rust lean.** Avoid excessive tasks, duplicate market subscriptions, uncontrolled logging and unnecessary work in the hot path.
9. **Persist decisions and configuration.** Every result must be explainable later.
10. **No live trading in the current milestone.** No live orders, deposits, withdrawals or transfers during public-data testing.
11. **Do not ask the user to test unfinished work.** Only request a test when the code is ready, its purpose is clear, and the acceptance criteria are defined.
12. **Do not erase existing local work.** The local working tree previously contained untracked `asset_metadata_v2/`, `recovered_from_git_20261215/` and `src/bin/exchange_catalogue_collector.rs`. Those files are not present in the inspected GitHub branch tree and must be preserved on the user's machine.

---

## 4. Discovery-first implementation strategy

### Stage A — broad exchange and market catalogue

Build a catalogue of candidate venues, spot markets, market rules, native symbols, canonical base/quote assets, and data-access capabilities.

The catalogue should record, for each venue:
- Public REST and WebSocket endpoints.
- Whether public market data requires authentication.
- Available channels: ticker, trades, top-of-book, depth snapshot, incremental depth.
- Whether depth updates are snapshots or deltas.
- Snapshot/delta sequence and checksum rules.
- Heartbeat/ping requirements.
- Maximum connections, subscriptions, messages and connection-establishment rates.
- REST endpoint weights/rates and whether limits are per IP, API key, UID or endpoint.
- Market status, spot/derivative classification, native symbol, precision and minimum trade rules.
- Documentation URL, date checked and verification status.

The catalogue must not activate every venue for trading. It provides the candidate universe for the observation stage.

### Stage B — broad observation

Observe candidate public spot markets using the best supported feed path:
- Multiplexed WebSocket where supported.
- Native WebSocket adapters where the library implementation is insufficient or exchange-specific features are needed.
- REST snapshots only as a clearly labelled lower-frequency discovery/fallback path.
- A bounded sampling policy for very large universes, with transparent coverage reporting.

Do not assume that one WebSocket connection can subscribe to every market. The discovery scheduler must calculate a connection/subscription plan per exchange using documented limits and observed server behaviour.

For every market, measure:
- First successful connection and first valid book.
- Snapshot count and delta count.
- Update frequency and inter-arrival distribution.
- Best bid/ask spread and spread distribution.
- Depth at fixed notional bands.
- Apparent cross-venue spread and executable depth.
- Opportunity count, duration, recurrence and net return after known fees.
- Feed latency, local receive time, exchange timestamp and clock-skew uncertainty.
- Stale-book time, gaps, checksum/sequence faults, reconnects and rate-limit errors.
- Coverage: how much of the intended market universe was actually observed.

### Stage C — evidence-based ranking

Rank exchanges and markets using measured evidence, not brand reputation or a static list.

Candidate metrics:
- Number of valid observation minutes and data completeness.
- Median and tail update latency.
- Reconnects and outage time.
- Valid-book percentage and sequence/checksum fault rate.
- Frequency of apparent spreads.
- Frequency of **net-positive executable** spreads after verified fees.
- Duration of net-positive windows.
- Depth available at useful trade sizes.
- Realistic route capacity after fee, slippage and inventory costs.
- Data-feed stability and request-limit headroom.
- Cross-venue asset identity and transferability confidence.

Separate a high raw-spread market from a genuinely useful market. Do not rank a market highly merely because one side of its book is stale or thin. Display sample size and confidence next to every ranking.

### Stage D — user selection and intensive monitoring

After the observation period, show the user a report of the best-performing exchanges, assets, markets and route families. The user chooses which ones to pursue.

Only the chosen markets then enter the intensive operational universe. The user can add/remove markets or venues without rebuilding the software. A change may require restarting only an affected adapter if dynamic subscription changes are not supported.

### Stage E — costs, routes, treasury and paper execution

Integrate:
- Verified account fee schedules and special rates.
- Full-depth order simulation and executable sizing.
- Direct cross-exchange opportunities.
- Same-exchange routes up to five legs.
- Multi-venue routes where pre-positioned inventory supports them.
- Rebalancing costs and inventory opportunity cost.
- Profit-scaled allocation under hard treasury limits.
- Paper order lifecycle, partial fills, timeouts and reconciliation.
- Expected-versus-actual fee and slippage calibration.

### Stage F — live readiness (separate future decision)

Live trading is outside the current objective. It requires exchange-specific order APIs, secure credentials, idempotency, partial-fill recovery, cancel/replace correctness, balance/order reconciliation, rate-limit compliance, kill switches, paper evidence and explicit approval. There must be no automatic transition from monitor or paper mode to live mode.

---

## 5. Exchanges investigated and current integration map

### 5.1 The 24 integrations represented in the current Cargo configuration

The repository's `docs/venue_capability_matrix.md` states that the project enables 23 CCXT exchange implementations and has a native CoinJar adapter, giving 24 integrations represented in the project configuration. The inspected `Cargo.toml` and source tree support the following classification.

#### A. Thirteen initial streaming venues

| Exchange | Current code path | Important implementation detail / outstanding issue |
|---|---|---|
| Binance | CCXT Pro multi-symbol order book | Public combined streams support multiplexing. Must handle 24-hour connection rollover, ping/pong and diff-depth snapshot alignment. |
| Bybit | CCXT Pro multi-symbol order book | Public spot WebSocket. Heartbeat required; reconnect and snapshot/delta continuity need live validation. |
| Bitget | CCXT Pro multi-symbol order book | Public market data; connection and subscription quotas are material. Keep subscription batches conservative. |
| OKX | CCXT Pro multi-symbol order book | Public WebSocket; subscribe/unsubscribe/login request quota and idle ping/pong behaviour matter. |
| KuCoin | CCXT Pro multi-symbol order book | Public spot connection bootstrap/token and subscription rules vary by API generation; confirm current endpoint and product-specific limits. |
| Crypto.com Exchange | CCXT Pro multi-symbol order book | Public market-data WebSocket has a documented command/request limit; validate CCXT's channel implementation and book reconstruction. |
| Coinbase Exchange | Native WebSocket | Code uses public `level2_batch` and heartbeat subscription. Public feed subscription limits are product/channel-specific; sequence semantics differ from other venues. |
| Kraken | Native WebSocket v2 | Code includes L2 book handling and CRC32 checksum logic. Checksum and depth-trimming tests exist; live continuity still needs validation. |
| Gate.io | Native WebSocket | Code currently subscribes to `spot.order_book` snapshots at 100 ms with 100 levels. Official docs also provide `spot.order_book_update` with U/u update IDs and REST snapshot alignment; verify that the current snapshot-only path meets discovery needs and do not mistake it for a fully reconstructed delta book. |
| Bitstamp | Native WebSocket | Code subscribes to per-market `order_book_<symbol>` channels and parses full book snapshots. |
| CoinJar Exchange | Native Phoenix WebSocket | Code uses native book channel; client must send Phoenix heartbeat at least every 45 seconds. CoinJar's API/account product eligibility must be confirmed. |
| BTC Markets | Native WebSocket | Code has order-book update parsing and CRC32 checksum tests. Exchange documentation provides dynamic add/remove subscriptions and a strict connection-establishment limit. |
| MEXC | Native Protobuf depth feed | Code parses Protobuf aggregated-depth updates, obtains REST snapshots, buffers early deltas and aligns version numbers; 30 streams per connection is a documented constraint. |

These 13 are **implemented adapter paths**, not 13 proven stable production feeds. The user-reported probe on 14 December 2026 established HTTP 101 handshakes to all 13, but only OKX, Kraken and KuCoin returned frames during that probe. That probe is useful evidence of network reachability only; it did not prove subscription acceptance or order-book updates for the other ten.

User-reported probe timings (milliseconds): Binance 1669; Bybit 2028; Bitstamp 2643; CoinJar 1243; Bitget 1165; Coinbase 2088; OKX 6027; Kraken 2197; MEXC 1443; Gate.io 1940; Crypto.com 1221; BTC Markets 582; KuCoin 3102. These are single-run measurements, not a statistically meaningful latency ranking. The saved file was reported as `diagnostics/ws_probe_1797230880.csv`.

#### B. Eleven additional CCXT integrations

| Exchange | Cargo feature / code evidence | Current state from source audit |
|---|---|---|
| BingX | `bingx` | Single-symbol CCXT Pro feed module contains a runner; REST poller runner also exists. Actual launcher/selection must be verified. |
| Bitfinex | `bitfinex` | Single-symbol CCXT Pro runner and REST poller runner exist. Earlier live trial reportedly rejected a requested depth; exact error and current fix require confirmation. |
| Bitrue | `bitrue` | Single-symbol CCXT Pro runner and REST poller runner exist; live acceptance not established. |
| Bitvavo | `bitvavo` | Single-symbol CCXT Pro runner and REST poller runner exist; live acceptance not established. |
| LBank | `lbank` | Single-symbol CCXT Pro runner and REST poller runner exist; live acceptance not established. |
| Phemex | `phemex` | Single-symbol CCXT Pro runner and REST poller runner exist; exchange has tight documented per-connection subscription and heartbeat rules. |
| Poloniex | `poloniex` | Single-symbol CCXT Pro runner and REST poller runner exist; live acceptance not established. |
| Toobit | `toobit` | Single-symbol CCXT Pro runner and REST poller runner exist; live acceptance not established. |
| Upbit | `upbit` | Single-symbol CCXT Pro runner and REST poller runner exist; regional endpoint and market availability must be checked. |
| WhiteBIT | `whitebit` | Single-symbol CCXT Pro runner and REST poller runner exist; live acceptance not established. |
| WOO | `woo` | Cargo feature exists, but the inspected REST poller file does not define a WOO poller and the single-symbol launcher does not list WOO. Do not claim a working WOO feed. |

**Important source/document mismatch:** the capability matrix says 11 additional venues have launched REST pollers. The inspected `ccxt_rest_feed.rs` defines pollers for only ten of these (BingX, Bitfinex, Bitrue, Bitvavo, LBank, Phemex, Poloniex, Toobit, Upbit and WhiteBIT); it does not define WOO. More importantly, the inspected `market_collector.rs` does not import or call `launch_ccxt_rest_feeds` at all. Therefore the statement that those REST pollers are currently launched is not supported by the inspected launcher source. The REST poller module is reusable code, but it is not currently wired into the inspected collector entry point.

The inspected `market_collector.rs` does call `launch_ccxt_pro_single_symbol_feeds`, whose source contains ten additional single-symbol WebSocket runners. Its current default cap is five markets per venue, chosen by a hard-coded asset/quote priority list rather than observed turnover. This is not broad market discovery and must not be described as a liquidity-ranked sample.

### 5.2 Other exchanges and services previously considered

These were discussed as candidates or research subjects, but are not part of the 24 integrations above unless explicitly noted.

| Name | Previous context | Current status |
|---|---|---|
| Independent Reserve | Included in an earlier 14-venue Australian/international shortlist; user asked to investigate it. | Candidate only; current Cargo configuration inspected here does not show it as one of the enabled 23 CCXT features. |
| HTX (Huobi) | Mentioned for further investigation. | Candidate only; no current project adapter acceptance evidence. |
| WEEX | Mentioned for further investigation. | Candidate only; no current project adapter acceptance evidence. |
| XT.com | Mentioned for further investigation. | Candidate only; no current project adapter acceptance evidence. |
| Coinmill | User previously named it as an Australian exchange candidate. | Identity and exact service/API must be clarified before treating it as an exchange. No adapter evidence. |
| Revolut | Discussed as a possible financial platform. | Do not assume it offers the exchange-style public order-book API and market access required by this project. |
| CoinJar | User already has an account. | Native adapter exists in code; verify the user's account product and eligibility before account-specific assumptions. |

Earlier comparison work looked at CCXT, Hummingbot and NautilusTrader connector coverage. A prior comparison reported CCXT as the broadest among the three for the 14-venue candidate set, Hummingbot covering 11 and NautilusTrader 5. Those figures were a dated comparison, not a permanent statement of current connector support. CCXT Rust and CCXT Pro version 4.5.97 were used in the repository. Presence of an exchange feature does not guarantee support for the particular WebSocket method required by this engine.

---

## 6. Exchange-specific public market-data limits and requirements

### How to read this section

- Limits below are taken from official documentation pages found during this handover research where a source is linked.
- Limits can change, and different API generations/product lines may have different quotas.
- REST limits and WebSocket limits are different. A REST request budget must not be applied to a WebSocket feed unless the exchange says it is shared.
- IP-, UID-, account-, API-key-, connection- and endpoint-scoped quotas are not interchangeable.
- The values are admission-planning constraints, not targets. The program should run comfortably below the published maximum and use response headers/error signals where available.
- Where no reliable current official limit was found in this research pass, the entry says **not verified**. The exchange must remain conservatively throttled until the exact current documentation is recorded.

### 6.1 Initial thirteen

| Exchange | Verified public data constraints located | Feed requirements / engineering notes | Source |
|---|---|---|---|
| Binance | Spot WebSocket: max 1,024 streams per connection; max 5 incoming messages/sec per connection (including ping/pong and subscribe/unsubscribe); max 300 connection attempts per 5 minutes per IP. Connection lifetime is 24 hours; server ping frame every 20 seconds and pong response required. REST Spot API uses request weights and IP limits; current limit should be read from exchangeInfo/response headers, not hard-coded. | Use combined streams. Implement planned 24-hour rotation, ping/pong, reconnect, REST snapshot + diff-depth update-ID alignment, and IP-wide connection scheduler. | [Official WebSocket streams](https://github.com/binance/binance-spot-api-docs/blob/master/web-socket-streams.md); [general limits](https://developers.binance.com/en/docs/products/common/sapi/general-info). |
| Bybit | Public WS IP limit: do not exceed 500 connection attempts in 5 minutes; public spot subscription request allows up to 10 args per request; args payload max 21,000 characters per public connection. HTTP IP limit is 600 requests in 5 seconds by default, with a 10-minute wait after 403 access-too-frequent. | Public spot endpoint is `wss://stream.bybit.com/v5/public/spot`; heartbeat packet required; reconnect at any time. Respect per-connection args limits and use book snapshot/delta sequence rules. | [V5 WS connect](https://bybit-exchange.github.io/docs/v5/ws/connect); [rate limits](https://bybit-exchange.github.io/docs/v5/rate-limit). |
| OKX | WebSocket connection establishment: 3 requests/sec per IP. Total subscribe/unsubscribe/login requests: 480 per hour per connection. | Public market-data endpoint; keepalive by sending text `ping` if no data/response for less than 30 seconds, expect `pong`. Reconnect on server/network disable. | [Official API v5 guide](https://www.okx.com/docs-v5/en/). |
| Kraken | Current exact public WS connection/subscription quota was **not verified in this research pass**. | Native v2 L2 book adapter uses checksum validation in code; tests cover checksum ordering and depth trimming. Must confirm current v2 subscription limits and checksum rules from Kraken docs and capture live fixtures. | [Kraken API documentation](https://docs.kraken.com/api/). |
| Coinbase Exchange | WebSocket subscriptions: 10 subscriptions per product, per channel for standard accounts; higher limits can be purchased. Subscription requests: 10 requests/sec with 1,000-request burst. | Public market data does not require account trading credentials. Code uses `level2_batch` and heartbeat. Subscription limit is defined per product/channel, not simply number of products. Verify current subscription tier and channel semantics. | [Coinbase market-data connections](https://help.coinbase.com/en/exchange/managing-my-account/market-data-connections); [Exchange WebSocket docs](https://docs.cdp.coinbase.com/exchange/docs/websocket-overview). |
| Bitstamp | Public REST standard rate: 400 requests/sec; default threshold 10,000 requests per 10 minutes. Higher limits may be available by agreement. | Bitstamp directs real-time market data users to WebSocket. Code subscribes to `order_book_<pair>`; exact WebSocket connection/subscription quotas were not verified here. | [Bitstamp API](https://www.bitstamp.net/api/). |
| MEXC | Spot REST: IP-weighted endpoints share 300 weight per 10 seconds; UID-weighted endpoints share 500 weight per 10 seconds. WebSocket: max 100 requests/sec; max 30 streams per connection. 429 must cause the client to stop and back off; repeated violations can cause IP bans. | Native Protobuf aggregated-depth stream. Code has versioned delta parser, REST snapshot alignment, early-delta buffer and gap rejection tests. Limit each connection to 30 streams. | [MEXC Spot API introduction](https://www.mexc.io/api-docs/spot-v3/introduction). |
| Gate.io | Current official API v4 docs found in this pass list public REST endpoints at 200 requests/10 seconds per endpoint/IP (some other official page variants show different values; use the endpoint-specific current docs/headers). WebSocket connection limit: 300 per IP. The docs describe spot order-book snapshots at 100ms or 1000ms and a delta channel with U/u update IDs. | For a reconstructed local book, prefer `spot.order_book_update` plus REST snapshot ID alignment and U/u gap detection. The current code's `spot.order_book` subscription is a periodic snapshot, not the same delta reconstruction. | [Gate API v4 WebSocket](https://www.gate.com/docs/developers/apiv4/ws/en/); [API v4 limits](https://www.gate.com/docs/developers/apiv4/en/). |
| KuCoin | Current Pro API change log (9 Feb 2026) lists max 512 concurrent public connections and 512 private connections (1,024 total), 30 new connections/minute, 100 client messages/10 seconds/connection, and up to 200 topics/connection. Other KuCoin API generations have different documented limits (Classic docs list different concurrent/topic limits). | Must pin the exact Spot API generation/endpoint used by CCXT. Obtain the public connection token/endpoint as required by the selected generation; do not mix Classic, UTA and Pro limits. | [KuCoin Pro rate-limit change log](https://www.kucoin.com/docs-new/change-log); [Classic limits](https://www.kucoin.com/docs-new/rate-limit-rule-classic). |
| Crypto.com Exchange | Public market-data REST: 100 requests/sec per method per IP. WebSocket market-data command rate: 100 requests/sec. | Public market-data endpoint is `wss://stream.crypto.com/exchange/v1/market`. No authentication needed for public channels. Validate CCXT Pro order-book subscription and snapshot/update handling. | [Official API v1 docs](https://exchange-developer.crypto.com/exchange/v1/docs/api/websocket-single-page/). |
| Bitget | WS: 300 connection requests/IP/5 minutes; maximum 100 connections/IP; 240 subscription requests/hour/connection; up to 1,000 channel subscriptions/connection. Recommended fewer than 50 channels per connection. Server disconnects after 2 minutes without client ping; ping every 30 seconds. Older/current docs specify up to 10 client messages/sec and a forced 24-hour disconnect. | Keep per-connection subscription count well below the absolute maximum; implement 24-hour rotation, 30-second ping and reconnection. Confirm exact current message-rate table for the Spot product version. | [Bitget Quick Start](https://www.bitget.com/docs/uta/quick-start); [2024 connection-limit change](https://www.bitget.com/docs/classic/changelog/2024-11). |
| CoinJar Exchange | Most API calls: 600 requests/10 minutes/user. Market-data API calls and order placement/cancellation are stated as not rate-limited, but CoinJar reserves the right to restrict excessive usage. All sources, including the website, count toward applicable per-user limits. | Public data-feed endpoint: `wss://feed.exchange.coinjar.com/socket/websocket`. Phoenix protocol; raw clients must heartbeat at least every 45 seconds. Public market data does not require the private-channel token. | [CoinJar rate limits](https://docs.exchange.coinjar.com/docs/rate-limits); [data feed setup](https://docs.exchange.coinjar.com/reference/getting-started-data-feed). |
| BTC Markets | Public APIs default to 150 calls per 10 seconds per IP; batch order-book/ticker endpoint 30 calls per 10 seconds. New WebSocket connections limited to 3 attempts per 10 seconds per IP. Documentation recommends refreshing connections every 24 hours or after disconnect. | Public WS supports subscribe/addSubscription/removeSubscription. Code includes sequence and CRC32 checksum handling. Use WS rather than repeated REST polling for continuous books. | [BTC Markets API v3](https://docs.btcmarkets.net/); [WebSocket documentation](https://docs.btcmarkets.net/doc/). |

### 6.2 Additional eleven

| Exchange | Verified public data constraints located | Feed requirements / engineering notes | Source |
|---|---|---|---|
| BingX | Exact current public Spot WS connection and topic caps were **not verified** in this pass. | Official Spot market WS sends compressed GZIP data; client must decompress. Server sends heartbeat ping (documented examples around 5 seconds); client must reply pong. Public market data does not require account authentication. | [BingX API docs](https://developers.bingx.com/); [Spot WS reference](https://github.com/BingX-API/api-ai-skills/blob/main/skills/spot-ws-market/api-reference.md). |
| Bitfinex | Public REST: roughly 10–90 requests/minute depending on endpoint; IP can be blocked for 60 seconds when rate limited. Public WS: max 20 new connections/minute on `api-pub`; max 25 channels/connection. | Use public endpoint for market data; do not reconnect aggressively. Prior project trial reportedly had a depth rejection; validate supported book precision/depth and CCXT parameters. | [Bitfinex requirements and limits](https://docs.bitfinex.com/docs/requirements-and-limitations). |
| Bitrue | Exact current public REST/WS limits **not verified** in this pass. | CCXT implementation is present, but feature presence is not evidence that the chosen watch-order-book method works. Verify endpoint, subscription cap, heartbeat and snapshot semantics. | [Bitrue API documentation](https://www.bitrue.com/api-docs). |
| Bitvavo | Default REST/WS rate budget: 1,000 weight points/minute. Authenticated quota tracked across accounts; unauthenticated public quota by IP. Exceeding limit blocks authenticated users for 1 minute and unauthenticated users for 15 minutes. Standard WS session throttle: 5,000 messages/sec. Market Data Pro session throttle: 50 messages/sec. | Track weight points, not just request count; WebSocket response does not expose the REST rate-limit headers, so query REST headers for remaining quota where appropriate. | [Bitvavo rate limits](https://docs.bitvavo.com/docs/rate-limits/). |
| LBank | Exact current public REST/WS limits **not verified** in this pass. | CCXT adapter/poller code exists. Verify public WS endpoint, subscription caps, heartbeat, compression, order-book snapshot/delta and reconnect semantics before treating it as a usable source. | [LBank API documentation](https://www.lbank.com/en-US/docs/). |
| Phemex | Max 5 concurrent connections/client; max 20 subscriptions/connection; max 20 requests/sec/connection. Client heartbeat must be sent in less than 30 seconds; recommended 5 seconds. | These limits are tight. Use few markets per connection and active ping/pong. Public market-data books are available without user authentication. | [Phemex public Spot API](https://github.com/phemex/phemex-api-docs/blob/master/Public-Spot-API-en.md). |
| Poloniex | Public and private WS endpoints are separate. Up to 2,000 simultaneous connections per IP on each public/private endpoint; up to 500 requests/sec per connection. Server expects a message or ping every 30 seconds. | Use the public endpoint for public channels; send client ping (server does not initiate ping). Verify the exact spot book channel and delta semantics. | [Poloniex Spot WebSocket](https://api-docs.poloniex.com/spot/websocket/). |
| Toobit | Exact current public REST/WS limits **not verified** in this pass. | CCXT adapter/poller code exists. Need official confirmation of public spot market data endpoint, connection/subscription caps, heartbeat, book sequencing and geographic/account restrictions. | [Toobit API documentation](https://toobit.com/). |
| Upbit | Exact current public WS connection/subscription quotas were **not verified** in this pass. Upbit has region-specific services/markets and request groups; the applicable region must be selected. | Verify regional endpoint, public order-book channel and subscription limits. Do not treat the global CCXT market list as proof of availability in the user's region. | [Upbit Developer Center](https://docs.upbit.com/). |
| WhiteBIT | Exact current public REST/WS limits **not verified** in this pass. | CCXT adapter/poller code exists. Verify public WS channel, connection cap, heartbeat, subscription cap and book snapshot/delta continuity. | [WhiteBIT API documentation](https://docs.whitebit.com/). |
| WOO | Exact current public REST/WS limits **not verified** in this pass. | Cargo feature is present, but no WOO poller runner was found in the inspected REST module and no WOO single-symbol runner was found in the inspected WS module. Treat as catalogue-only/unwired until proven otherwise. | [WOO API documentation](https://docs.woo.org/). |

### 6.3 Other previously considered candidates

| Exchange | Status of limits/API research |
|---|---|
| Independent Reserve | Not included in current inspected Cargo feature set. Exact current public market-data request limits and streaming support must be verified from its official API documentation before implementation. |
| HTX | Candidate only; current Spot WS/REST quotas and snapshot/delta rules not verified in this handover. |
| WEEX | Candidate only; current Spot WS/REST quotas and snapshot/delta rules not verified in this handover. |
| XT.com | Candidate only; current Spot WS/REST quotas and snapshot/delta rules not verified in this handover. |
| Coinmill | Not enough verified information to establish that this is the intended exchange/service. |
| Revolut | Not treated as a conventional exchange order-book venue; first establish whether the relevant product exposes the required public order-book market data and trading API. |

**Action required:** turn this table into a versioned machine-readable venue policy file. Every limit should carry a documentation URL, last-checked date, API generation/product, quota scope, and confidence. Do not leave the values scattered through adapter code.

---

## 7. What has actually been achieved in the repository

This section is based on the inspected GitHub source and project records. It does not claim that every module is integrated or production-ready.

### 7.1 Catalogue and asset identity work

Reusable:
- Exchange and market catalogue tooling.
- Market normalization and market eligibility utilities.
- Exchange-specific asset registry generation and identity override examples.
- Canonical asset registry and asset metadata collection/normalization tools.
- Kraken alias registry tooling.
- Asset identity candidate tooling.
- Existing normalized market catalogue and exchange-asset registry file formats.

Important safeguards already present:
- Native exchange symbols are retained.
- Crypto/fiat classification and stablecoin handling are represented.
- Asset identity verification is separate from ticker text matching.
- Market rules include precision/minimum/maximum fields where available.

Audit still required:
- Validate every source dataset's freshness and provenance.
- Confirm that asset identity mappings do not collapse wrapped, bridged, pegged or chain-specific assets incorrectly.
- Confirm that market eligibility and asset identity rules are consistent between discovery and route evaluation.

### 7.2 Market-data and order-book work

Source files include:
- `src/engine/feed.rs`
- `src/engine/ccxt_feed.rs`
- `src/engine/ccxt_pro_single_feed.rs`
- `src/engine/ccxt_rest_feed.rs`
- `src/engine/native_feed.rs`
- `src/engine/market_registry.rs`
- `src/engine/journal.rs`
- `src/bin/market_collector.rs`
- `src/bin/exchange_ws_smoke.rs`
- `src/bin/ccxt_ws_test.rs`

Existing work includes:
- Typed market events for snapshots, deltas, heartbeats and faults.
- Order-book validation and health state.
- Per-venue adapter supervision and reconnect backoff.
- A bounded event channel.
- Exchange timestamps and local receive timestamps.
- Event journal and append-only book output.
- Per-venue counters, last-event age, message rate, queue capacity, fault counts, stale-book counts and exchange-to-local timestamp difference.
- Native Kraken checksum handling and tests.
- BTC Markets checksum regression tests.
- MEXC Protobuf parser and snapshot/delta version alignment tests.
- Coinbase, Bitstamp, Gate.io and CoinJar native WebSocket paths.
- CCXT Pro multi-symbol and single-symbol feed paths.

**Known caveat:** in the inspected CCXT paths, the normalized CCXT order-book nonce is deliberately not treated as a portable monotonic sequence. This avoids false rejections across exchanges/reconnects, but it also means the engine is relying on CCXT's internal order-book maintenance for those feeds. That reliance needs exchange-by-exchange live validation; it is not a substitute for checking each adapter's sequence integrity.

### 7.3 Fee, execution, routes and treasury

Existing source modules include:
- `fees.rs`
- `execution.rs`
- `direct.rs`
- `route.rs`
- `route_cost.rs`
- `allocation.rs`
- `treasury.rs`
- `transfer.rs`
- `reconcile.rs`
- `risk.rs`
- `orders.rs`
- `paper.rs`
- `opportunity.rs`
- `ripple.rs`
- `monitor.rs)

The repository documentation describes:
- Decimal arithmetic and full-depth order execution simulation.
- Fee charging in base, quote, input/output or configured third-party fee asset.
- Direct cross-exchange comparisons with pre-positioned inventory.
- Same-venue routes up to five legs.
- Transfer cost structures and estimated delays.
- Treasury balances separated by venue and asset.
- Reservation/fill movement logic.
- Paper order lifecycle and risk gate.
- Fill-ID deduplication and expected-versus-actual fee variance.
- Market shock and cross-venue reaction-lag analysis.

However, this is not proof that all those components form a correct, tested, end-to-end operating system. The following remain explicitly incomplete or need source/test verification:
- Automatic verified ingestion of each user's actual account fee tier and negotiated rates.
- Common-currency valuation of all fee assets and transfer/rebalancing costs.
- Live inventory-aware rebalancing optimizer.
- Complete connection from transfer cost model into route search and route ranking.
- End-to-end tests proving the complete five-leg path with actual fee, depth, inventory, rebalancing and concurrent treasury constraints.
- Actual exchange order placement and reconciliation. No live order placement is enabled.

### 7.4 User configuration and control

Existing:
- `src/bin/arb_setup.rs`
- `config/setup.example.json`
- `config/trade_control.json`
- `config/treasury.json`
- Example account connection and fee configuration files.

The setup utility can filter a market catalogue by selected venues/assets and writes a selected-market file/report. But the collector's inspected entry point reads the full normalized market registry and launches feed functions from that registry; it does not load `data/setup/selected_markets.jsonl`.

For the original discovery-first design, the solution is not simply to force selected-market filtering at the start. The system needs two explicit universes:
1. A discovery universe for broad observation.
2. A user-approved operational universe for intensive monitoring and subsequent paper execution.

The current setup utility is potentially reusable for universe 2, after the discovery/ranking stage.

### 7.5 Current collector launch discrepancy

The inspected `engine-core/src/bin/market_collector.rs` launches:
- `launch_ccxt_feeds`
- `launch_native_feeds`
- `launch_ccxt_pro_single_symbol_feeds`

It does **not** import or call `launch_ccxt_rest_feeds`. Therefore the REST poller code exists but is not started by this collector as inspected.

The source also ends the main receive loop when the event channel closes and then drops task handles. No explicit `tokio::signal::ctrl_c()` branch was visible in the inspected collector. A controlled shutdown, task cancellation/join, journal flush and output rotation policy must be implemented and tested before a long unattended run.

The single-symbol CCXT module selects a limited set of markets using a fixed asset/quote priority list and defaults to five markets per venue. The comments explicitly say this is not a liquidity ranking because the catalogue lacks a consistently comparable 24-hour turnover field. This is a temporary sampling rule, not the agreed broad discovery strategy.

---

## 8. Test and runtime evidence — what it does and does not prove

### 8.1 User-reported tests

A test run reported on 14 December passed five tests covering:
- 13 planned exchange registrations.
- Fee-aware cross-exchange and triangular arbitrage logic.
- Unknown fees blocked.
- Stale and crossed books rejected.

That was useful logic evidence, but there was no proof of live market-data ingestion at that point.

A later local test report recorded 39/41 passing, with two direct-scanner tests returning nine candidates rather than the one expected by old assertions. The subsequent change reportedly updated the expectation to allow more than one candidate. This must be rechecked on the exact current commit before treating the test suite as green.

### 8.2 User-reported WebSocket probe

On 14 December, all 13 initial venue connection attempts received HTTP 101. Only OKX, Kraken and KuCoin produced frames during that probe. This proves the TCP/TLS/WebSocket upgrade path was reachable for all 13 from that network at that time. It does not prove:
- A valid market subscription was accepted.
- A full order-book snapshot arrived.
- Deltas were applied correctly.
- Sequence/checksum continuity was maintained.
- The stream stayed alive.
- The selected market was actually tradable.
- The exchange account can trade or transfer the asset.

### 8.3 GitHub Actions evidence

The latest inspected workflow runs on `engine-core` commit `1f20931f709160cc16437c3bc3643e681a80da48`:
- Run 595: completed successfully.
- Run 596: completed successfully.

This is positive CI evidence for that commit and workflow. It is not a live exchange soak test and does not prove the exchange feeds are functioning on the user's laptop/network.

Earlier runs on an older shutdown-sync change failed; the subsequent change was reverted and later CI runs succeeded. Do not use the failed older run as the current CI status.

### 8.4 No 24-hour acceptance run yet established

A 24-hour market-data-only run has been discussed, but it should not be started until:
- The correct discovery universe and feed launch paths are explicit.
- All intended exchange subscriptions are confirmed.
- REST-only data is clearly distinguished from continuous WebSocket feeds.
- Ctrl-C and graceful shutdown are tested.
- Output rotation/retention and disk growth are measured.
- Per-market health and feed-coverage reporting are available.
- Rate-limit backoff and reconnect storms are controlled.

---

## 9. What can be saved and recycled

The project should not be discarded and rewritten from scratch. A large amount of useful work can be retained, but it must be classified and tested.

| Existing component | Recommendation | Reason / next action |
|---|---|---|
| Canonical asset registry and exchange asset registry | **Keep, audit and improve** | Important foundation for preventing false cross-exchange matches. Add provenance, verification date and confidence. |
| Market catalogue and normalization scripts | **Keep** | Reusable discovery foundation. Add source timestamps, market status and data provenance. |
| Venue capability matrix | **Keep but correct** | Useful inventory, but its REST-launch statement conflicts with the actual collector launcher and it should distinguish code path from runtime proof. |
| Native BTC Markets adapter/checksum | **Keep and live-validate** | Exchange-specific checksum tests are valuable. |
| Native Kraken v2 adapter/checksum | **Keep and live-validate** | Checksum and depth-trimming tests provide a good foundation. |
| Native MEXC Protobuf adapter | **Keep and live-validate** | Snapshot/delta version alignment is nontrivial work worth retaining. |
| CoinJar Phoenix adapter | **Keep and verify** | Native protocol and 45-second heartbeat handling are useful; confirm current product and account access. |
| Coinbase/Bitstamp/Gate native adapters | **Keep but validate** | Reuse parsing and subscription code only after checking current official protocol semantics. Gate snapshot-vs-delta choice needs attention. |
| CCXT Pro six-venue multi-symbol adapter | **Keep but test each venue** | Reuse common logic; prove each exchange's watch method, book freshness and recovery. |
| CCXT Pro single-symbol adapter | **Keep as a bounded adapter option** | It is currently limited to a small hard-priority subset. Do not use it as the discovery ranking engine. |
| CCXT REST poller module | **Keep as optional discovery/fallback** | It is not wired into the inspected collector. Add only under an explicit REST sampling policy and never present it as low-latency streaming. |
| Feed event model and BookStore | **Keep, audit invariants** | Useful typed boundary and common validation point. Check snapshot/delta semantics per exchange. |
| Event journal and monitor | **Keep, improve shutdown/retention** | Append-only event history is essential for replay and research. Add bounded rotation/compression and a tested shutdown. |
| Fee and execution simulation | **Keep, test end-to-end** | Decimal full-depth fee-aware simulation is core. Verify actual account fees and third-token fee handling. |
| Direct and route engines | **Keep, audit and extend** | Existing multi-leg work may be reusable. Prove five-leg path and inventory constraints with deterministic fixtures. |
| Treasury and allocation | **Keep, harden** | Existing available/reserved/in-flight model is useful. Verify atomic aggregate cycle caps and concurrency. |
| Transfer/rebalancing | **Keep as a model, integrate carefully** | Do not let incomplete estimates be counted as completed route costs. |
| Paper/risk/orders/reconcile | **Keep but treat as non-live** | Useful foundation, but live order APIs are not implemented/approved. |
| `arb_setup` | **Keep for post-discovery selection** | It can generate the selected operational universe after Stage B/C ranking. |
| Existing example configs | **Keep as examples only** | They are not user-approved settings and must not be silently activated. |
| Local untracked recovered files | **Preserve untouched** | They may contain useful recovery work; inspect and merge selectively, never reset/clean them. |

### 9.1 The most important immediate source correction

Do not immediately bolt on more exchanges or start a 24-hour run. First reconcile these three sources:
1. `src/bin/market_collector.rs`
2. `src/engine/ccxt_pro_single_feed.rs`
3. `src/engine/ccxt_rest_feed.rs`

Create a truthful runtime capability report showing for each exchange:
- adapter implementation present?
- launcher calls it?
- feed type (native WS / CCXT Pro WS / REST snapshot)?
- market count selected?
- connection count?
- successful subscription confirmation?
- first valid snapshot received?
- deltas received?
- sequence/checksum validation status?
- last book timestamp and stale duration?
- last error and reconnect count?

This report should be generated from actual runtime events, not from a hard-coded startup banner.

---

## 10. Required discovery engine design

The next implementation should create a genuine discovery and observation pipeline, not another hard-coded exchange list.

### 10.1 Components

1. **Venue capability registry** — official API endpoints, auth needs, quotas, heartbeat, subscription and book semantics.
2. **Market catalogue collector** — retrieves venue market lists and normalizes spot markets and asset identities.
3. **Observation planner** — selects feed method, market batches and connection plan within documented quotas.
4. **Feed adapters** — native WS, CCXT Pro WS, or labelled REST fallback.
5. **Book synchronizer** — handles snapshots, deltas, sequence/checksum validation and resnapshot recovery.
6. **Observation recorder** — records raw normalized events and market-level health.
7. **Opportunity sampler** — computes spreads and depth-aware executable estimates without trading.
8. **Cost estimator** — applies only verified fee schedules; unknown fees remain unknown.
9. **Ranking/report engine** — calculates opportunity frequency, duration, net size, feed quality, coverage and confidence.
10. **Operator report** — makes the evidence understandable so the user can choose what to pursue.

### 10.2 Discovery record schema

Each observation should include at least:
- observation ID and schema version;
- venue and native market symbol;
- canonical base and quote asset IDs, with identity confidence;
- feed adapter and endpoint/channel;
- exchange timestamp, local wall-clock receive timestamp and local monotonic timestamp;
- snapshot/delta type and sequence/version;
- best bid/ask and spread;
- depth at defined notional bands;
- book age and synchronization/health state;
- raw/normalized payload reference;
- fee schedule ID and confidence;
- gross and net executable opportunity estimate;
- rejection reason where not eligible;
- observation coverage and data-quality state.

### 10.3 Ranking must be robust

A market with a large apparent spread but poor feed coverage must not outrank a smaller but consistently observed, liquid, net-positive market. Report both:
- **Opportunity quality:** how often, how large, how long, and at what executable depth.
- **Data quality:** how complete, fresh and reliable the observations were.

Use separate scores or a transparent combined score. Never hide low sample count behind one number.

### 10.4 Observation period

Do not hard-code a claim that a short period is statistically sufficient. Start with a defined trial window, inspect coverage and time-of-day effects, then decide whether to extend. The output should show whether the observation sample is sufficient to compare venues.

---

## 11. Implementation roadmap and acceptance gates

### Milestone 0 — reconcile and freeze the baseline
- Preserve branches and local untracked files.
- Compare `main`, `engine-core` and `architecture-rebuild`.
- Correct the architecture document to discovery-first.
- Reconcile capability docs with actual launcher calls.
- Inventory all binaries, data files, tests and current CI.

**Acceptance:** a truthful source inventory and no destructive changes.

### Milestone 1 — venue policy and catalogue
- Store official endpoint and limit metadata per venue.
- Separate implemented adapter, wired launcher, live-tested and approved states.
- Verify all 24 integrations individually.
- Resolve candidate-only venues separately.

**Acceptance:** generated capability report with documentation provenance and no implied support from Cargo feature names.

### Milestone 2 — discovery observation collector
- Use broad candidate universe and quota-aware multiplexing.
- Record snapshots/deltas, feed health, latency, market coverage and faults.
- Avoid one task/connection per market where multiplexing is available.
- Add bounded queues, log rotation and graceful shutdown.
- Clearly label REST fallback data.

**Acceptance:** per-market first valid book, continuous updates, valid sequence/checksum state, recoverable disconnects and bounded resource use.

### Milestone 3 — discovery analytics and rankings
- Calculate spread distributions, opportunity counts/durations and depth.
- Apply verified fees and conservative slippage estimates.
- Measure BTC/altcoin and cross-exchange ripple behaviour.
- Publish ranked markets with sample size and confidence.

**Acceptance:** repeatable report from recorded event data; no ranking based on unverified fees or stale books.

### Milestone 4 — user-selected operational universe
- Use the discovery report to select exchanges, assets and exact markets.
- Persist selections in user-editable configuration.
- Show a preview of market count, feed plan and risk limits.
- Activate only the selected operational universe.

**Acceptance:** selected universe is reproducible and separate from broad discovery.

### Milestone 5 — fee, treasury and route validation
- Verify account-specific fees and special rates.
- Complete common-currency fee valuation.
- Integrate transfer/rebalancing cost estimates.
- Verify direct and up-to-five-leg routes.
- Enforce aggregate cycle caps and concurrent reservations.

**Acceptance:** deterministic route replay tests with known books, fees, balances and costs.

### Milestone 6 — paper execution and audit
- Simulate order lifecycle and partial fills.
- Reconcile expected and actual fee data.
- Record every decision and treasury movement.
- Export auditable transaction history for Australian tax/CGT review.

**Acceptance:** paper sessions can be replayed and fully reconciled.

### Milestone 7 — live readiness (not currently authorised)
Separate approval only. Requires secure exchange credentials, order APIs, idempotency, cancellation, partial-fill recovery, reconciliation, rate-limit safety, extensive paper validation and a live kill switch. No live mode is enabled by this handover.

---

## 12. Immediate next actions

The next coding sequence should be:

1. Correct `docs/REBUILD_ARCHITECTURE.md` to make discovery/observation and empirical ranking the first implementation stage.
2. Correct `docs/venue_capability_matrix.md` so it matches the actual source: the REST poller module exists but is not called by the inspected collector; WOO is not implemented in that poller; the single-symbol WebSocket module has ten additional runners and uses a fixed priority cap.
3. Build a runtime capability/health report from actual feed events.
4. Add explicit discovery observation planning and per-exchange quotas.
5. Add graceful Ctrl-C shutdown, task cancellation/join, journal flush and bounded log rotation.
6. Add per-market observation records and discovery ranking.
7. Only after these are ready, run the controlled public-data soak test.

Do not ask the user to run a 24-hour test until the shutdown, storage and feed-coverage acceptance criteria have been met.

---

## 13. Source and reference index

### Repository evidence
- [Repository](https://github.com/Mike101202/FileSorting)
- [engine-core branch](https://github.com/Mike101202/FileSorting/tree/engine-core)
- [architecture-rebuild branch](https://github.com/Mike101202/FileSorting/tree/architecture-rebuild)
- [Venue capability matrix](https://github.com/Mike101202/FileSorting/blob/engine-core/docs/venue_capability_matrix.md)
- [Engine implementation notes](https://github.com/Mike101202/FileSorting/blob/engine-core/ENGINE_IMPLEMENTATION.md)
- [Route cost accounting](https://github.com/Mike101202/FileSorting/blob/engine-core/docs/ROUTE_COST_ACCOUNTING.md)
- [Market collector](https://github.com/Mike101202/FileSorting/blob/engine-core/src/bin/market_collector.rs)
- [Native feed adapters](https://github.com/Mike101202/FileSorting/blob/engine-core/src/engine/native_feed.rs)
- [CCXT Pro feed adapters](https://github.com/Mike101202/FileSorting/blob/engine-core/src/engine/ccxt_feed.rs)
- [CCXT single-symbol feeds](https://github.com/Mike101202/FileSorting/blob/engine-core/src/engine/ccxt_pro_single_feed.rs)
- [CCXT REST pollers](https://github.com/Mike101202/FileSorting/blob/engine-core/src/engine/ccxt_rest_feed.rs)

### Exchange documentation used for this handover
- Binance: [Spot WebSocket streams](https://github.com/binance/binance-spot-api-docs/blob/master/web-socket-streams.md)
- Bybit: [V5 WebSocket connect](https://bybit-exchange.github.io/docs/v5/ws/connect), [rate limits](https://bybit-exchange.github.io/docs/v5/rate-limit)
- OKX: [API v5 documentation](https://www.okx.com/docs-v5/en/)
- Kraken: [API documentation](https://docs.kraken.com/api/)
- Coinbase Exchange: [Market-data connection limits](https://help.coinbase.com/en/exchange/managing-my-account/market-data-connections), [WebSocket overview](https://docs.cdp.coinbase.com/exchange/docs/websocket-overview)
- Bitstamp: [API documentation](https://www.bitstamp.net/api/)
- MEXC: [Spot API introduction and limits](https://www.mexc.io/api-docs/spot-v3/introduction)
- Gate.io: [WebSocket API](https://www.gate.com/docs/developers/apiv4/ws/en/), [API v4](https://www.gate.com/docs/developers/apiv4/en/)
- KuCoin: [Pro API change log](https://www.kucoin.com/docs-new/change-log), [Classic rate limits](https://www.kucoin.com/docs-new/rate-limit-rule-classic)
- Crypto.com: [Exchange WebSocket API](https://exchange-developer.crypto.com/exchange/v1/docs/api/websocket-single-page/)
- Bitget: [Quick Start](https://www.bitget.com/docs/uta/quick-start), [connection-limit change](https://www.bitget.com/docs/classic/changelog/2024-11)
- CoinJar: [Rate limits](https://docs.exchange.coinjar.com/docs/rate-limits), [data feed setup](https://docs.exchange.coinjar.com/reference/getting-started-data-feed)
- BTC Markets: [API v3 docs](https://docs.btcmarkets.net/), [WebSocket docs](https://docs.btcmarkets.net/doc/)
- BingX: [API docs](https://developers.bingx.com/), [Spot WS reference](https://github.com/BingX-API/api-ai-skills/blob/main/skills/spot-ws-market/api-reference.md)
- Bitfinex: [Requirements and limitations](https://docs.bitfinex.com/docs/requirements-and-limitations)
- Bitrue: [API docs](https://www.bitrue.com/api-docs)
- Bitvavo: [Rate limits](https://docs.bitvavo.com/docs/rate-limits/)
- LBank: [API docs](https://www.lbank.com/en-US/docs/)
- Phemex: [Public Spot API](https://github.com/phemex/phemex-api-docs/blob/master/Public-Spot-API-en.md)
- Poloniex: [Spot WebSocket API](https://api-docs.poloniex.com/spot/websocket/)
- Toobit: [API documentation entry](https://toobit.com/)
- Upbit: [Developer documentation](https://docs.upbit.com/)
- WhiteBIT: [API docs](https://docs.whitebit.com/)
- WOO: [API docs](https://docs.woo.org/)

---

## 14. Final status statement

This project has not been a waste. It has accumulated reusable catalogue, asset identity, adapter, order-book, fee, route, treasury and audit work. But it has also suffered from inaccurate status descriptions, assumptions that a library feature equals a working feed, and an architecture document that put user selection before the agreed discovery stage.

The recovery path is not to throw everything away or to continue adding exchanges blindly. It is to establish one truthful baseline, preserve what works, repair the capability records, and build the discovery/observation/ranking stage that was the original first objective.

**The next deliverable should be a working discovery report based on measured exchange data — not another list of claimed integrations.**


---

## Addendum — 17 December 2026: discovery collector implementation and CI

The branch now includes a runnable monitor-only discovery collector path:

- market_collector supports Unix SIGINT/SIGTERM handling, a bounded run duration through ARB_RUN_FOR_SECS, clean task cancellation/join and output flush.
- The ten CCXT REST snapshot pollers are wired behind ARB_ENABLE_REST_DISCOVERY=1. They are mutually exclusive with the ten single-symbol CCXT Pro WebSocket feeds, preventing duplicate book writes for the same venues.
- The REST pollers share the process-wide CCXT market-bootstrap gate and their supervisors catch panics.
- scripts/run_discovery.sh builds the release collector with bounded Cargo build resources and starts it in monitor-only mode. The script enables REST discovery by default.
- scripts/discovery_report.py produces per-market observation summaries and gross cross-venue top-of-book candidates. It parses the actual serialized Rust Level objects. The report is explicitly gross-only, not a net arbitrage signal.
- docs/RUN_DISCOVERY.md contains the local preparation and run instructions.

Validation from GitHub Actions on the pull-request merge commit:
- Rust formatting check: passed.
- cargo check --locked --all-targets: passed.
- cargo test --locked --all-targets: passed.
- The external WebSocket smoke probe returned valid two-update books for nine additional venues. LBank timed out twice and failed that probe. This is not treated as adapter acceptance; it remains unverified from the runner's network.
- The workflow's external exchange smoke probe has been changed to best-effort/non-blocking so an exchange/network timeout does not prevent Clippy and Python validation from running. The failure remains visible in the job log.

This addendum does not claim that the full arbitrage trading system is complete. The runnable milestone is public-data discovery/monitoring only. Live order placement remains unimplemented and disabled.

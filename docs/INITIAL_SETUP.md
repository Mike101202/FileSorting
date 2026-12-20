# Initial setup: choose exchanges, assets and working inventory

## Unified one-program startup

For normal operation, use the unified supervisor. Build all binaries once, then start the complete application with one command:

```sh
cargo build --release --bins
cargo run --release --bin arb_control
```

Open **http://127.0.0.1:8766**. The exchange/asset selector is embedded in that page and is served through the same address. Choose the exchanges and assets, select either single-symbol WebSocket feeds or the optional REST snapshot mode for the ten additional venues, then save.

Press **Start system**. The supervisor then:
1. Downloads public market catalogues for the selected exchanges.
2. Normalises market data and builds the verified exchange asset/network registry.
3. Applies the saved exchange and asset selections to produce the selected market catalogue.
4. Starts the market collector, the earlier arbitrage scanner, and the Explorer service.
5. Exposes their logs and scanner outputs on the unified page. Explorer's own Start/Stop controls govern its interval scoreboard.

A failed or incomplete catalogue/normalisation stage prevents the market feeds and scanner from starting. Inspect the catalogue log and download report on the same page. This is monitor/discovery mode; live order placement, withdrawals and transfers remain disabled.

The separate commands below remain available for diagnostics and manual recovery, but they are not required for normal one-program startup.

## 1. Open the pre-run selection page

From the repository root, start the local setup page:

```sh
cargo run --release --bin arb_configure
```

Open **http://127.0.0.1:8765** in your browser. Select the exchanges and crypto assets to include, then choose **Save selections**. The page writes `config/setup.json`. It is bound to localhost only and does not expose an internet-facing service.

The page includes the supported exchange catalogue and a selectable asset list, plus a field for additional asset symbols. Start with a small group of exchanges and assets while validating market availability. Saving selections does not start the scanner, connect private accounts, or place trades. Stop the setup server with Ctrl-C after saving.

## 2. Collect complete market catalogues

Run:

```sh
cargo run --release --bin arb_catalogue
```

The collector fetches public spot-market metadata for the selected venues. Bybit instruments are collected using the `nextPageCursor` cursor, OKX spot instruments use the `after` cursor, and Coinbase products follow the `CB-AFTER` response cursor. The collector deduplicates rows, checks API error fields, validates non-empty pages and writes snapshots atomically.

The collector writes `market_catalogues/download_report.json`. It will not run normalisation if any selected exchange fails or is unsupported. A failed exchange's previous raw snapshot is retained, but the report marks the run incomplete and setup must not be run from that incomplete collection.

The remaining public endpoints are treated as single-response catalogues because their current endpoints return the full spot catalogue. Their response shape and non-empty content are validated; this is not a guarantee that an exchange will never introduce pagination. The report records page counts so that unexpected changes can be detected.

## 3. Build verified asset identities

The catalogue step runs `build_exchange_asset_registry.py` after market normalisation. It writes:

- `normalized_market_data/exchange_asset_registry.jsonl` (all exchange assets, including unresolved entries)
- `normalized_market_data/verified_asset_registry.jsonl` (verified identities only; consumed by the engine)
- `normalized_market_data/asset_identity_review_required.jsonl`
- `normalized_market_data/asset_identity_audit.json`

Identity rules are deliberately conservative:

- Kraken's documented legacy asset-code aliases are normalised.
- Fiat currencies are classified separately.
- Tokens are auto-verified across venues only when the same chain and exact contract address are unambiguous for each venue asset and appear on at least two exchanges.
- A ticker or name match alone is never treated as proof.
- Manual, reviewed mappings can be supplied in `config/asset_identity_overrides.jsonl`. Start from `config/asset_identity_overrides.example.jsonl`; copy it and add one record per venue-specific asset after checking the exchange's asset definition. Each record must explicitly set `identity_verified: true` and include evidence. Do not map wrapped or bridged assets to their underlying asset unless that equivalence has been deliberately verified.

The asset registry stores both a human-readable `canonical_asset` and a separate `canonical_asset_id`. The latter is used for cross-exchange identity; the former is a display/selection label. Review the unresolved queue before expecting a broad market universe. Unverified markets are deliberately excluded from arbitrage subscriptions.

## 4. Build selected-market availability

Run:

```sh
cargo run --release --bin arb_setup
```

Outputs:

- `data/setup/selected_markets.jsonl`
- `data/setup/setup_report.json`
- `data/setup/setup_report.html`

Only selected spot crypto/crypto markets with verified base and quote asset identities are admitted. Fiat markets are excluded; stablecoins remain when their identities are verified. The setup report counts markets skipped because one or both asset identities were unresolved.

## 5. Connect exchange accounts with read-only API keys

For the initial Bitstamp-only test, copy
`config/account_connections.bitstamp.example.json` to `config/account_connections.json`. For a broader multi-exchange setup, use `config/account_connections.example.json` and remove every account you are not ready to connect. Credentials are read from environment variables; they are not stored in the JSON file or written to reports.

Enter credentials without putting them in shell history:

```sh
read -rsp "Bitstamp API key: " ARB_BITSTAMP_API_KEY; echo
export ARB_BITSTAMP_API_KEY
read -rsp "Bitstamp API secret: " ARB_BITSTAMP_SECRET; echo
export ARB_BITSTAMP_SECRET
cargo run --release --bin arb_inventory_live
unset ARB_BITSTAMP_API_KEY ARB_BITSTAMP_SECRET
```

Some exchanges also require a passphrase or UID. The account configuration supports `password_env` and `uid_env`; their default variable names are `ARB_<EXCHANGE>_PASSWORD` and `ARB_<EXCHANGE>_UID`. CoinJar Exchange uses `ARB_COINJAR_API_KEY` as a Bearer token and does not need a separate secret.

**Important security settings at the exchange:** create API keys with balance read permission only. Disable trading, withdrawals and transfers. The Rust collector itself only calls CCXT's spot `fetch_balance` method; it contains no order-placement, transfer or withdrawal call.

The account collector uses CCXT's typed REST adapters for Binance, Bybit, Bitstamp, Bitget, Coinbase, OKX, Kraken, MEXC, Gate.io, KuCoin, Crypto.com and BTC Markets. CoinJar Exchange has a dedicated Bearer-token GET-only adapter. The CoinJar adapter is for **CoinJar Exchange**, not the separate consumer CoinJar wallet. CoinJar Exchange documents a `readonly` API-key scope; use that scope rather than a trading or all-access key. If any configured account fails, the new treasury snapshot is not installed.

Run:

```sh
cargo run --release --bin arb_inventory_live
```

Outputs:

- `data/inventory/treasury.json`
- `data/inventory/inventory_report.json`
- `data/inventory/account_balances.json` (timestamped per-account baseline)

Available balances are used as trading inventory. Exchange-reported used balances are retained as reserved. Verified identity mappings translate CCXT unified currency codes back to the exchange-native market codes used by the market catalogue (for example, a Kraken BTC balance can map to its native XBT market code). Unverified assets are not silently remapped. Assets listed in `reserved_assets` or `excluded_assets`, or accounts classified as `reserved` or `excluded`, are not made available to the arbitrage engine. Use `reserved_assets` for individual holdings you want tracked but not deployed; use `excluded_assets` for holdings the engine should ignore as working inventory. Only spot account balances are currently supported; margin, derivatives, separate funding wallets, open-order reconciliation, deposits, withdrawals and ledger history remain separate work.

The collector also writes `data/inventory/account_balances.json`, preserving each account's balance baseline and capture timestamp. At engine startup, the fill-history reconciler first rebuilds `data/reconciliation/inventory_movements.jsonl`; the scanner then reconstructs venue-level spendable inventory by applying only post-baseline fills to each account baseline. Invalid, stale or unmatched account data stops this reconciliation rather than silently funding from a partial result. The default baseline age limit is 24 hours and can be changed with `ARB_INVENTORY_MAX_AGE_MS` (milliseconds).

**Current integration boundary:** post-baseline fill records appended to `data/trade_history/fills.jsonl` are reconciled by the running process and propagated into the scanner's shared working treasury. The engine does not yet poll the exchange for new balance snapshots or reconcile deposits, withdrawals, open orders, or other external balance changes. Refresh the read-only account snapshot and restart the engine after any such external change. The baseline expires after 24 hours by default; once expired, the scanner stops using that inventory for funded opportunities until a fresh snapshot is installed.

## 6. Manual snapshot fallback

The older `arb_inventory` binary remains available for importing a verified snapshot from `config/inventory_import.json`. It is a manual fallback, not a live exchange connector.

## Command sequence

```sh
cargo run --release --bin arb_configure
# Open http://127.0.0.1:8765, select exchanges/assets, save, then Ctrl-C.
cargo run --release --bin arb_catalogue
# Review the identity audit and add reviewed overrides if required.
cargo run --release --bin arb_setup
cargo run --release --bin arb_inventory_live
cargo run --release --bin arb_engine
```

Do not start the scanner if the catalogue report is incomplete or if the verified identity coverage is insufficient for the assets you selected. Do not enable live execution on the basis of an unreviewed or stale inventory.

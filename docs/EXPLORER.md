# Explorer

Explorer is a read-only market screening process. It never places orders and does not change Trade-mode market selections.

## Prerequisites

Complete the market catalogue and asset-registry preparation in
[INITIAL_SETUP.md](INITIAL_SETUP.md), through the market normalisation step.
Explorer's collector expects both files to exist:

- `normalized_market_data/markets.jsonl`
- `normalized_market_data/exchange_asset_registry.jsonl`

The collector does not create these catalogue inputs itself.

## Start

Run the market-data collector in one terminal:

```bash
cargo run --bin market_collector
```

In a second terminal, start Explorer:

```bash
cargo run --bin explorer
```

Open the address printed by Explorer (default `http://127.0.0.1:8787`) in a browser.

The collector writes validated, normalised order books to `data/live_books.jsonl`. Explorer tails new records from that file. Start the collector before Explorer. Explorer begins at the end of the file and does not replay old books as live data. Explorer retains and compares only the currently selected unordered coin pairs and selected venues; the collector continues collecting its separately configured broad market universe. This prevents the screening process from building a second in-memory copy of every market in the catalogue.

## Controls

- Choose the exchange venues and pairs in the multi-select lists. An empty selection means all discovered venues or pairs.
- Set the scoring interval in seconds.
- Set the minimum cross-exchange bid/ask gap in percent (the initial default is 0.20%).
- Apply settings while stopped, then press Start.
- Stop preserves cumulative scores and discards the unfinished interval.
- Start begins a fresh interval. A stopped/unfinished interval is never partially scored.
- Interval progress is shown in the page; the interval closes automatically and resets to a fresh interval.
- At interval close, Explorer independently ranks qualifying opportunities in both directions for each pair.
- Forward opportunities are ranked by their best valid spread for each distinct sell venue. The top three sell venues receive +3, +2, and +1.
- Reverse opportunities are separately calculated in the inverse pair direction (reciprocal prices with bid/ask sides swapped), then ranked by their best valid spread for each distinct reverse sell venue. The top three reverse sell venues receive -3, -2, and -1. Negative points therefore reward the strongest qualifying reverse-direction opportunities; they are not penalties for the worst venues.
- Every ranked opportunity must use different buy and sell venues, simultaneously fresh books, and meet the same configured minimum-gap cutoff. A candidate that fails the venue split or cutoff cannot receive points.
- Each venue can appear only once in each directional ranking for a pair in an interval. Ties are resolved deterministically by venue name. If fewer than three venues qualify in a direction, only the available ranks are awarded.

## Score persistence

The cumulative scoreboard is stored in `data/explorer_scoreboard.json` and restored at startup. It is saved when each scoring interval closes.

## Feed and freshness

Explorer consumes the collector's validated book output and ignores books older than the configured maximum age at ingest. It also removes observations older than that limit before awarding interval scores, and ignores out-of-order updates so a delayed message cannot roll a venue's book backwards. The default is 20 seconds to accommodate slower public WebSocket and sequential REST feeds; this is a research-screening tolerance, not an execution-grade freshness guarantee. Operators can set a stricter or wider limit (up to 300 seconds). The page shows the age of the latest validated book per venue; a venue is marked stale when it exceeds the configured maximum book age. The current collector launches its configured feed set; the Explorer venue/pair controls filter which observations are scored, they do not start or stop collector connections.

The collector must be running before Explorer. Explorer tails the live file from its current end, so it does not replay old records at startup. The display's feed-health indicator reflects validated book arrival, not a complete exchange connection diagnosis: a stale venue may be disconnected, rate-limited, quiet, or waiting for a fresh snapshot.

## Network access

The default bind address is localhost only. To make the page reachable from another device on a trusted LAN:

```bash
EXPLORER_BIND=0.0.0.0:8787 cargo run --bin explorer
```

There is no login or authentication on this control page. Do not expose it to the public internet or an untrusted network.

## Fee cutoff

The cutoff is an operator-configured percentage. It is not yet calculated automatically from per-account exchange fee schedules. The current fee register contains estimates marked unverified, so it must not be treated as an authoritative fee source.


REST target-market selection rotates through every verified native market containing at least one selected target asset. The other side may be any verified crypto, stablecoin, tokenized asset, or fiat quote. The configured polling interval is a request-start-to-request-start target per exchange; request latency is not added as an extra full interval.

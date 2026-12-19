# Explorer

Explorer is a read-only market screening process. It never places orders and does not change Trade-mode market selections.

## Start

Run the existing validated market-data collector in one terminal:

```bash
cargo run --bin market_collector
```

In a second terminal, start Explorer:

```bash
cargo run --bin explorer
```

Open the address printed by Explorer (default `http://127.0.0.1:8787`) in a browser.

The collector writes validated, normalised order books to `data/live_books.jsonl`. Explorer tails new records from that file. Start the collector before Explorer. Explorer begins at the end of the file and does not replay old books as live data.

## Controls

- Choose the exchange venues and pairs in the multi-select lists. An empty selection means all discovered venues or pairs.
- Set the scoring interval in seconds.
- Set the minimum cross-exchange bid/ask gap in percent.
- Apply settings while stopped, then press Start.
- Stop preserves cumulative scores and discards the unfinished interval.
- Start begins a fresh interval.
- At most one award per pair per interval: +3 to the venue with the highest bid and -3 to the venue with the lowest ask, provided they are different venues and the gap meets the cutoff.

## Score persistence

The cumulative scoreboard is stored in `data/explorer_scoreboard.json` and restored at startup. It is saved when each scoring interval closes.

## Feed and freshness

Explorer consumes the collector's validated book output and ignores books older than two seconds at ingest. The current collector launches its configured feed set; the Explorer venue/pair controls filter which observations are scored, they do not start or stop collector connections.

## Network access

The default bind address is localhost only. To make the page reachable from another device on a trusted LAN:

```bash
EXPLORER_BIND=0.0.0.0:8787 cargo run --bin explorer
```

There is no login or authentication on this control page. Do not expose it to the public internet or an untrusted network.

## Fee cutoff

The cutoff is an operator-configured percentage. It is not yet calculated automatically from per-account exchange fee schedules. The current fee register contains estimates marked unverified, so it must not be treated as an authoritative fee source.

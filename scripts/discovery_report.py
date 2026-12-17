#!/usr/bin/env python3
"""Summarise observed order books and gross cross-venue spreads.

This is a discovery diagnostic, not a fee-aware arbitrage signal. It deliberately
does not assume fee schedules, transfer costs, asset equivalence, or executable
size beyond the currently observed top of book.
"""
from __future__ import annotations

import argparse
import csv
import json
from collections import defaultdict
from decimal import Decimal, InvalidOperation
from pathlib import Path


def dec(value: object) -> Decimal | None:
    try:
        return Decimal(str(value))
    except (InvalidOperation, ValueError, TypeError):
        return None


def level_values(level: object) -> tuple[Decimal | None, Decimal | None]:
    if isinstance(level, dict):
        return dec(level.get("price")), dec(level.get("amount"))
    if isinstance(level, (list, tuple)) and len(level) >= 2:
        return dec(level[0]), dec(level[1])
    return None, None


def read_book(row: dict) -> dict | None:
    market = row.get("market") or {}
    venue = market.get("venue")
    symbol = market.get("native_symbol")
    base = market.get("base")
    quote = market.get("quote")
    bids = row.get("bids") or []
    asks = row.get("asks") or []
    if not all(isinstance(x, str) and x for x in (venue, symbol, base, quote)):
        return None
    if not bids or not asks:
        return None
    bid, bid_size = level_values(bids[0])
    ask, ask_size = level_values(asks[0])
    received = row.get("received_at_ms")
    if bid is None or ask is None or bid <= 0 or ask <= 0 or not isinstance(received, int):
        return None
    if bid_size is None or ask_size is None:
        return None
    midpoint = (bid + ask) / Decimal(2)
    spread_bps = ((ask - bid) / midpoint) * Decimal(10000)
    return {
        "venue": venue, "symbol": symbol, "base": base, "quote": quote,
        "received_at_ms": received, "bid": bid, "bid_size": bid_size,
        "ask": ask, "ask_size": ask_size, "spread_bps": spread_bps,
    }


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--books", default="data/live_books.jsonl")
    parser.add_argument("--output", default="data/discovery_report")
    parser.add_argument("--max-age-ms", type=int, default=5000)
    args = parser.parse_args()

    source = Path(args.books)
    if not source.is_file():
        parser.error(f"book file not found: {source}")
    out = Path(args.output)
    out.mkdir(parents=True, exist_ok=True)

    stats: dict[tuple[str, str], dict] = {}
    latest: dict[tuple[str, str], dict] = {}
    malformed = 0
    records = 0

    with source.open("r", encoding="utf-8") as handle:
        for line in handle:
            if not line.strip():
                continue
            try:
                row = json.loads(line)
                book = read_book(row)
            except (json.JSONDecodeError, TypeError, KeyError, IndexError):
                malformed += 1
                continue
            if book is None:
                malformed += 1
                continue
            records += 1
            key = (book["venue"], book["symbol"])
            item = stats.get(key)
            if item is None:
                item = {
                    "venue": book["venue"], "symbol": book["symbol"],
                    "base": book["base"], "quote": book["quote"],
                    "samples": 0, "first_seen_ms": book["received_at_ms"],
                    "last_seen_ms": book["received_at_ms"],
                    "spread_bps_sum": Decimal(0),
                    "spread_bps_min": book["spread_bps"],
                    "spread_bps_max": book["spread_bps"],
                    "crossed_samples": 0,
                }
                stats[key] = item
            item["samples"] += 1
            item["last_seen_ms"] = book["received_at_ms"]
            item["spread_bps_sum"] += book["spread_bps"]
            item["spread_bps_min"] = min(item["spread_bps_min"], book["spread_bps"])
            item["spread_bps_max"] = max(item["spread_bps_max"], book["spread_bps"])
            if book["bid"] >= book["ask"]:
                item["crossed_samples"] += 1
            latest[key] = book

    market_rows = []
    for item in stats.values():
        duration_ms = max(0, item["last_seen_ms"] - item["first_seen_ms"])
        samples = item["samples"]
        market_rows.append({
            "venue": item["venue"], "symbol": item["symbol"],
            "base": item["base"], "quote": item["quote"],
            "samples": samples, "duration_seconds": round(duration_ms / 1000, 3),
            "updates_per_second": round(samples / (duration_ms / 1000), 4) if duration_ms else 0,
            "mean_spread_bps": str(item["spread_bps_sum"] / samples),
            "min_spread_bps": str(item["spread_bps_min"]),
            "max_spread_bps": str(item["spread_bps_max"]),
            "crossed_samples": item["crossed_samples"],
            "last_seen_ms": item["last_seen_ms"],
        })
    market_rows.sort(key=lambda row: (-row["samples"], row["venue"], row["symbol"]))

    now_ms = max((b["received_at_ms"] for b in latest.values()), default=0)
    by_pair: dict[tuple[str, str], list[dict]] = defaultdict(list)
    for book in latest.values():
        if now_ms - book["received_at_ms"] <= args.max_age_ms:
            by_pair[(book["base"], book["quote"])].append(book)

    candidates = []
    for (base, quote), books in by_pair.items():
        if len(books) < 2:
            continue
        for buy in books:
            for sell in books:
                if buy["venue"] == sell["venue"] or sell["bid"] <= buy["ask"]:
                    continue
                gross_pct = ((sell["bid"] - buy["ask"]) / buy["ask"]) * Decimal(100)
                candidates.append({
                    "base": base, "quote": quote,
                    "buy_venue": buy["venue"], "buy_symbol": buy["symbol"],
                    "buy_ask": str(buy["ask"]), "buy_top_size": str(buy["ask_size"]),
                    "sell_venue": sell["venue"], "sell_symbol": sell["symbol"],
                    "sell_bid": str(sell["bid"]), "sell_top_size": str(sell["bid_size"]),
                    "gross_spread_pct": str(gross_pct),
                    "buy_book_age_ms": now_ms - buy["received_at_ms"],
                    "sell_book_age_ms": now_ms - sell["received_at_ms"],
                    "warning": "GROSS ONLY: excludes fees, slippage, inventory, transfer and asset-identity checks",
                })
    candidates.sort(key=lambda row: Decimal(row["gross_spread_pct"]), reverse=True)

    if market_rows:
        with (out / "market_summary.csv").open("w", newline="", encoding="utf-8") as handle:
            writer = csv.DictWriter(handle, fieldnames=list(market_rows[0]))
            writer.writeheader()
            writer.writerows(market_rows)
    else:
        (out / "market_summary.csv").write_text("", encoding="utf-8")

    candidate_fields = [
        "base", "quote", "buy_venue", "buy_symbol", "buy_ask", "buy_top_size",
        "sell_venue", "sell_symbol", "sell_bid", "sell_top_size",
        "gross_spread_pct", "buy_book_age_ms", "sell_book_age_ms", "warning",
    ]
    with (out / "cross_venue_gross_candidates.csv").open("w", newline="", encoding="utf-8") as handle:
        writer = csv.DictWriter(handle, fieldnames=candidate_fields)
        writer.writeheader()
        writer.writerows(candidates)

    summary = {
        "source": str(source), "records_read": records,
        "malformed_or_incomplete_records": malformed,
        "markets_observed": len(market_rows),
        "fresh_markets_at_end": sum(1 for b in latest.values() if now_ms - b["received_at_ms"] <= args.max_age_ms),
        "gross_cross_venue_candidates": len(candidates),
        "max_book_age_ms": args.max_age_ms,
        "as_of_ms": now_ms,
        "interpretation": "Discovery diagnostics only. Gross candidates are not net arbitrage opportunities.",
    }
    (out / "summary.json").write_text(json.dumps(summary, indent=2) + "\n", encoding="utf-8")
    print(json.dumps(summary, indent=2))
    print(f"Reports written to {out}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())

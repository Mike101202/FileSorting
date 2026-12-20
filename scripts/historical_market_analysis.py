#!/usr/bin/env python3
"""Historical relative-market and cross-venue ripple analysis.

Reads existing live_books.jsonl snapshots; does not connect to exchanges or write
back to the source. Outputs price-return history, relative coin strength and
cross-venue reaction lags. Signals are research observations, not executable
arbitrage until depth, fees, inventory and asset identity are validated.
"""
from __future__ import annotations

import argparse
import csv
import json
from collections import defaultdict
from decimal import Decimal, InvalidOperation
from pathlib import Path
from bisect import bisect_right

WINDOWS_MS = (5_000, 30_000, 60_000, 300_000)
STABLE_QUOTES = {"USD", "USDT", "USDC", "DAI", "FDUSD", "TUSD", "USDE", "USDS", "PYUSD"}


def dec(value):
    try:
        result = Decimal(str(value))
        return result if result.is_finite() else None
    except (InvalidOperation, ValueError, TypeError):
        return None


def level(level):
    if isinstance(level, dict):
        return dec(level.get("price")), dec(level.get("amount", level.get("qty", level.get("size"))))
    if isinstance(level, (list, tuple)) and len(level) >= 2:
        return dec(level[0]), dec(level[1])
    return None, None


def parse(row):
    market = row.get("market") or {}
    venue, symbol = market.get("venue"), market.get("native_symbol")
    base, quote = market.get("base"), market.get("quote")
    bids, asks = row.get("bids") or [], row.get("asks") or []
    ts = row.get("received_at_ms")
    if not all(isinstance(x, str) and x for x in (venue, symbol, base, quote)):
        return None
    if not isinstance(ts, int) or not bids or not asks:
        return None
    bid, bqty = level(bids[0])
    ask, aqty = level(asks[0])
    if bid is None or ask is None or bid <= 0 or ask <= 0 or bid >= ask:
        return None
    if bqty is None or aqty is None or bqty <= 0 or aqty <= 0:
        return None
    return (venue, symbol, base, quote), {
        "ts": ts, "mid": (bid + ask) / Decimal(2),
        "bid": bid, "ask": ask, "bid_qty": bqty, "ask_qty": aqty,
    }


def write_csv(path, rows, fields):
    with path.open("w", newline="", encoding="utf-8") as f:
        writer = csv.DictWriter(f, fieldnames=fields)
        writer.writeheader()
        writer.writerows(rows)


def main():
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--books", default="data/discovery_trial_03/live_books.jsonl")
    ap.add_argument("--output", default="data/historical_analysis")
    ap.add_argument("--alignment-ms", type=int, default=2_000,
                    help="maximum timestamp gap when comparing coin returns")
    ap.add_argument("--min-samples", type=int, default=3)
    args = ap.parse_args()
    source = Path(args.books)
    if not source.is_file():
        ap.error(f"book file not found: {source}")
    out = Path(args.output)
    out.mkdir(parents=True, exist_ok=True)

    histories = defaultdict(list)
    read = malformed = rejected = 0
    with source.open("r", encoding="utf-8") as f:
        for line in f:
            if not line.strip():
                continue
            read += 1
            try:
                parsed = parse(json.loads(line))
            except (json.JSONDecodeError, TypeError, AttributeError):
                malformed += 1
                continue
            if parsed is None:
                rejected += 1
                continue
            key, observation = parsed
            series = histories[key]
            # Keep input order; sort after ingestion to handle interleaved feeds.
            series.append(observation)

    returns = []
    # Store each return observation for later aligned relative-strength comparisons.
    return_index = defaultdict(list)
    for (venue, symbol, base, quote), series in histories.items():
        series.sort(key=lambda x: x["ts"])
        times = [x["ts"] for x in series]
        if len(series) < args.min_samples:
            continue
        for i, current in enumerate(series):
            for window in WINDOWS_MS:
                j = bisect_right(times, current["ts"] - window, 0, i + 1) - 1
                if j < 0:
                    continue
                previous = series[j]
                elapsed = current["ts"] - previous["ts"]
                if elapsed < window * 0.75 or elapsed > window * 1.5:
                    continue
                pct = (current["mid"] / previous["mid"] - 1) * 100
                row = {
                    "venue": venue, "symbol": symbol, "base": base, "quote": quote,
                    "window_ms": window, "start_ms": previous["ts"],
                    "end_ms": current["ts"], "elapsed_ms": elapsed,
                    "return_pct": str(pct), "mid_start": str(previous["mid"]),
                    "mid_end": str(current["mid"]),
                    "top_book_notional_quote": str(min(
                        current["ask"] * current["ask_qty"],
                        current["bid"] * current["bid_qty"])),
                }
                returns.append(row)
                return_index[(venue, quote, window)].append(
                    (current["ts"], base, pct, symbol, row)
                )

    # Compare all coin returns sharing venue, quote currency and observation window.
    relative = []
    for (venue, quote, window), points in return_index.items():
        points.sort(key=lambda x: x[0])
        by_time = defaultdict(list)
        for ts, base, pct, symbol, row in points:
            bucket = ts // args.alignment_ms
            # Retain only the latest observation for each market in each bucket.
            by_time[bucket] = by_time.get(bucket, {})
            by_time[bucket][symbol] = (ts, base, pct, symbol)
        for group_map in by_time.values():
            group = list(group_map.values())
            if len(group) < 2:
                continue
            for a in range(len(group)):
                for b in range(a + 1, len(group)):
                    ta, ba, ra, sa = group[a]
                    tb, bb, rb, sb = group[b]
                    if ba == bb or abs(ta - tb) > args.alignment_ms:
                        continue
                    relative.append({
                        "venue": venue, "quote": quote, "window_ms": window,
                        "coin_a": ba, "market_a": sa, "return_a_pct": str(ra),
                        "coin_b": bb, "market_b": sb, "return_b_pct": str(rb),
                        "relative_a_minus_b_pct_points": str(ra - rb),
                        "timestamp_a_ms": ta, "timestamp_b_ms": tb,
                        "alignment_gap_ms": abs(ta - tb),
                    })

    # For the same canonical pair, identify first observed venue reactions
    # after a price change; this is descriptive and not a causal assertion.
    cross_lags = []
    by_market = defaultdict(list)
    for (venue, symbol, base, quote), series in histories.items():
        by_market[(base, quote)].append((venue, symbol, series))
    for (base, quote), venue_series in by_market.items():
        if len(venue_series) < 2:
            continue
        # Compare successive mid changes between adjacent observations per venue.
        reactions = []
        for venue, symbol, series in venue_series:
            for prev, cur in zip(series, series[1:]):
                if cur["ts"] <= prev["ts"]:
                    continue
                change = (cur["mid"] / prev["mid"] - 1) * 100
                if abs(change) >= Decimal("0.10"):
                    reactions.append((cur["ts"], venue, symbol, change))
        reactions.sort()
        # For each reaction, retain only the first same-direction response from
        # each other venue within 60 seconds; avoids quadratic duplicate output.
        venue_reactions = defaultdict(list)
        for reaction in reactions:
            venue_reactions[reaction[1]].append(reaction)
        venue_times = {v: [r[0] for r in rows]
                       for v, rows in venue_reactions.items()}
        for ts, venue, symbol, change in reactions:
            for later_venue, candidates in venue_reactions.items():
                if later_venue == venue:
                    continue
                times = venue_times[later_venue]
                pos = bisect_right(times, ts)
                first = None
                while pos < len(candidates) and candidates[pos][0] <= ts + 60_000:
                    candidate = candidates[pos]
                    if (change > 0) == (candidate[3] > 0):
                        first = candidate
                        break
                    pos += 1
                if first is None:
                    continue
                later_ts, _, later_symbol, later_change = first
                cross_lags.append({
                    "base": base, "quote": quote, "leader_venue": venue,
                    "leader_market": symbol, "leader_change_pct": str(change),
                    "leader_ts_ms": ts, "later_venue": later_venue,
                    "later_market": later_symbol, "later_change_pct": str(later_change),
                    "later_ts_ms": later_ts, "lag_ms": later_ts - ts,
                })

    write_csv(out / "market_returns.csv", returns, [
        "venue","symbol","base","quote","window_ms","start_ms","end_ms",
        "elapsed_ms","return_pct","mid_start","mid_end","top_book_notional_quote"])
    write_csv(out / "relative_coin_strength.csv", relative, [
        "venue","quote","window_ms","coin_a","market_a","return_a_pct",
        "coin_b","market_b","return_b_pct","relative_a_minus_b_pct_points",
        "timestamp_a_ms","timestamp_b_ms","alignment_gap_ms"])
    write_csv(out / "cross_venue_reactions.csv", cross_lags, [
        "base","quote","leader_venue","leader_market","leader_change_pct",
        "leader_ts_ms","later_venue","later_market","later_change_pct",
        "later_ts_ms","lag_ms"])

    venues = sorted({key[0] for key in histories})
    markets = len(histories)
    summary = {
        "source": str(source), "input_records": read,
        "malformed_json_records": malformed, "invalid_or_crossed_books": rejected,
        "usable_venues": venues, "usable_venue_count": len(venues),
        "usable_market_count": markets,
        "return_observations": len(returns),
        "relative_coin_comparisons": len(relative),
        "cross_venue_reaction_pairs": len(cross_lags),
        "return_windows_ms": list(WINDOWS_MS),
        "alignment_ms": args.alignment_ms,
        "stable_quote_markets": sum(1 for k in histories if k[3] in STABLE_QUOTES),
        "warning": "Historical research only. Top-of-book notional is not depth execution; fees, slippage, inventory, asset identity and causal lead/lag validation are not applied.",
    }
    (out / "summary.json").write_text(json.dumps(summary, indent=2) + "\n", encoding="utf-8")
    print(json.dumps(summary, indent=2))
    print(f"Reports written to {out}")


if __name__ == "__main__":
    main()

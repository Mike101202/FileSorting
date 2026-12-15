#!/usr/bin/env python3
"""Enrich missing exchange asset display names from CoinPaprika.

A unique ticker match is display metadata only. It is NEVER identity proof and
must never set canonical_asset_id or identity_verified.
"""
import json
import urllib.request
from collections import defaultdict
from pathlib import Path

ROOT = Path(".")
ASSET_METADATA = ROOT / "asset_metadata" / "normalised"
API_URL = "https://api.coinpaprika.com/v1/coins"


def read_jsonl(path):
    rows = []
    with path.open(encoding="utf-8") as handle:
        for line_number, line in enumerate(handle, 1):
            if line.strip():
                try:
                    rows.append(json.loads(line))
                except json.JSONDecodeError as exc:
                    raise ValueError(f"{path}:{line_number}: {exc}") from exc
    return rows


def reference_index(coins):
    by_symbol = defaultdict(list)
    for coin in coins:
        symbol = str(coin.get("symbol") or "").strip().upper()
        name = str(coin.get("name") or "").strip()
        if symbol and name and coin.get("is_active") is True:
            by_symbol[symbol].append({
                "id": coin.get("id"),
                "name": name,
                "symbol": symbol,
                "type": coin.get("type"),
                "rank": coin.get("rank"),
            })
    return by_symbol


def lookup_candidate(by_symbol, symbol):
    candidates = by_symbol.get(str(symbol or "").strip().upper(), [])
    if len(candidates) == 1:
        return "unique_candidate", candidates[0], len(candidates)
    if len(candidates) > 1:
        return "ambiguous", None, len(candidates)
    return "not_found", None, 0


def main():
    asset_files = sorted(ASSET_METADATA.glob("exchange_assets_*.jsonl"))
    if not asset_files:
        raise SystemExit("No exchange_assets_*.jsonl found; run asset_metadata_normalizer first.")

    latest_assets = asset_files[-1]
    assets = read_jsonl(latest_assets)

    request = urllib.request.Request(
        API_URL,
        headers={"User-Agent": "arb14-asset-name-enrichment/1.0", "Accept": "application/json"},
    )
    with urllib.request.urlopen(request, timeout=30) as response:
        if response.status != 200:
            raise RuntimeError(f"CoinPaprika returned HTTP {response.status}")
        coins = json.loads(response.read().decode("utf-8"))

    by_symbol = reference_index(coins)
    output = ASSET_METADATA / "coinpaprika_name_candidates.jsonl"
    counts = {"unique_candidate": 0, "ambiguous": 0, "not_found": 0}
    with output.open("w", encoding="utf-8") as handle:
        for asset in sorted(assets, key=lambda row: (
            str(row.get("exchange") or ""), str(row.get("asset_code") or "")
        )):
            symbol = str(asset.get("asset_code") or "").strip().upper()
            status, candidate, candidate_count = lookup_candidate(by_symbol, symbol)
            counts[status] += 1
            record = {
                "exchange": asset.get("exchange"),
                "asset_code": symbol,
                "reference_status": status,
                "candidate_name": candidate["name"] if candidate else None,
                "coinpaprika_id": candidate["id"] if candidate else None,
                "candidate_type": candidate["type"] if candidate else None,
                "candidate_rank": candidate["rank"] if candidate else None,
                "candidate_count": candidate_count,
                "identity_verified": False,
                "identity_evidence": None,
                "source": "CoinPaprika /v1/coins; unique active ticker candidate for display enrichment only",
            }
            handle.write(json.dumps(record, separators=(",", ":")) + "\n")

    print("COINPAPRIKA NAME ENRICHMENT")
    print("===========================")
    print(f"Exchange asset records: {len(assets)}")
    print(f"Unique display-name candidates: {counts['unique_candidate']}")
    print(f"Ambiguous ticker matches: {counts['ambiguous']}")
    print(f"No reference match: {counts['not_found']}")
    print(f"Output: {output}")
    print("Identity verification changed: NO")


if __name__ == "__main__":
    main()

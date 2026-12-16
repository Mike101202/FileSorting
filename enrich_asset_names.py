#!/usr/bin/env python3
"""Enrich display names from CoinPaprika and CoinLore reference catalogues.

Ticker matches are display metadata only. They are NEVER identity proof and
must never set canonical_asset_id or identity_verified.
"""
import json
import urllib.request
from collections import defaultdict
from pathlib import Path

ROOT = Path(".")
ASSET_METADATA = ROOT / "asset_metadata" / "normalised"
COINPAPRIKA_URL = "https://api.coinpaprika.com/v1/coins"
COINLORE_URL = "https://api.coinlore.net/api/v2/assets/"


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


def fetch_json(url, label):
    request = urllib.request.Request(
        url,
        headers={"User-Agent": "arb14-asset-name-enrichment/1.1", "Accept": "application/json"},
    )
    with urllib.request.urlopen(request, timeout=30) as response:
        if response.status != 200:
            raise RuntimeError(f"{label} returned HTTP {response.status}")
        return json.loads(response.read().decode("utf-8"))


def reference_rows(payload, provider):
    if isinstance(payload, dict):
        payload = payload.get("data")
    if not isinstance(payload, list):
        raise ValueError(f"{provider} reference catalogue must contain an asset list")
    return payload


def reference_index(coins, provider="coinpaprika"):
    by_symbol = defaultdict(list)
    for coin in coins:
        if provider == "coinpaprika" and coin.get("is_active") is not True:
            continue
        symbol = str(coin.get("symbol") or "").strip().upper()
        name = str(coin.get("name") or "").strip()
        if symbol and name:
            by_symbol[symbol].append({
                "id": coin.get("id"),
                "name": name,
                "symbol": symbol,
                "type": coin.get("type"),
                "rank": coin.get("rank"),
                "provider": provider,
            })
    return by_symbol


def combine_reference_indexes(indexes):
    """Merge same-name display candidates while retaining provider evidence."""
    combined = defaultdict(dict)
    for provider, index in indexes:
        for symbol, candidates in index.items():
            for candidate in candidates:
                name_key = candidate["name"].casefold()
                merged = combined[symbol].setdefault(name_key, {
                    "name": candidate["name"],
                    "sources": [],
                    "reference_ids": {},
                    "types": [],
                    "ranks": [],
                })
                if provider not in merged["sources"]:
                    merged["sources"].append(provider)
                if candidate.get("id") is not None:
                    merged["reference_ids"].setdefault(provider, []).append(candidate["id"])
                if candidate.get("type") and candidate["type"] not in merged["types"]:
                    merged["types"].append(candidate["type"])
                if candidate.get("rank") is not None:
                    merged["ranks"].append(candidate["rank"])
    return {
        symbol: list(candidates.values())
        for symbol, candidates in combined.items()
    }


def lookup_candidate(by_symbol, symbol):
    candidates = by_symbol.get(str(symbol or "").strip().upper(), [])
    if len(candidates) == 1:
        return "unique_candidate", candidates[0], 1
    if len(candidates) > 1:
        return "ambiguous", None, len(candidates)
    return "not_found", None, 0


def load_coinpaprika():
    snapshots = sorted(
        (ROOT / "market_catalogues" / "external").glob("coinpaprika_coins_*.json")
    )
    if snapshots:
        with snapshots[-1].open(encoding="utf-8") as handle:
            payload = json.load(handle)
        return reference_rows(payload, "CoinPaprika"), str(snapshots[-1])
    return reference_rows(fetch_json(COINPAPRIKA_URL, "CoinPaprika"), "CoinPaprika"), COINPAPRIKA_URL


def load_coinlore():
    snapshots = sorted(
        (ROOT / "market_catalogues" / "external").glob("coinlore_assets_*.json")
    )
    if snapshots:
        with snapshots[-1].open(encoding="utf-8") as handle:
            payload = json.load(handle)
        return reference_rows(payload, "CoinLore"), str(snapshots[-1])
    return reference_rows(fetch_json(COINLORE_URL, "CoinLore"), "CoinLore"), COINLORE_URL


def main():
    asset_files = sorted(ASSET_METADATA.glob("exchange_assets_*.jsonl"))
    if not asset_files:
        raise SystemExit("No exchange_assets_*.jsonl found; run asset_metadata_normalizer first.")

    assets = read_jsonl(asset_files[-1])
    indexes = []
    sources = []
    failures = []

    for provider, loader in (("coinpaprika", load_coinpaprika), ("coinlore", load_coinlore)):
        try:
            rows, source = loader()
            indexes.append((provider, reference_index(rows, provider)))
            sources.append(source)
        except Exception as exc:
            failures.append(f"{provider}: {exc}")

    if not indexes:
        raise SystemExit("No external reference catalogue could be loaded: " + "; ".join(failures))

    by_symbol = combine_reference_indexes(indexes)
    output = ASSET_METADATA / "external_name_candidates.jsonl"
    counts = {"unique_candidate": 0, "ambiguous": 0, "not_found": 0}

    with output.open("w", encoding="utf-8") as handle:
        for asset in sorted(assets, key=lambda row: (
            str(row.get("exchange") or ""), str(row.get("asset_code") or "")
        )):
            symbol = str(asset.get("asset_code") or "").strip().upper()
            status, candidate, candidate_count = lookup_candidate(by_symbol, symbol)
            counts[status] += 1
            ids = candidate["reference_ids"] if candidate else {}
            record = {
                "exchange": asset.get("exchange"),
                "asset_code": symbol,
                "reference_status": status,
                "candidate_name": candidate["name"] if candidate else None,
                "candidate_sources": candidate["sources"] if candidate else [],
                "candidate_reference_ids": ids,
                "coinpaprika_id": (ids.get("coinpaprika") or [None])[0],
                "coinlore_id": (ids.get("coinlore") or [None])[0],
                "candidate_type": candidate["types"] if candidate else [],
                "candidate_rank": candidate["ranks"] if candidate else [],
                "candidate_count": candidate_count,
                "identity_verified": False,
                "identity_evidence": None,
                "source": sources + ["unique symbol/name candidate for display enrichment only"],
            }
            handle.write(json.dumps(record, separators=(",", ":")) + "\n")

    print("EXTERNAL ASSET NAME ENRICHMENT")
    print("==============================")
    print(f"Exchange asset records: {len(assets)}")
    print(f"Reference catalogues loaded: {len(indexes)}")
    for source in sources:
        print(f"  Source: {source}")
    for failure in failures:
        print(f"  WARNING: {failure}")
    print(f"Unique display-name candidates: {counts['unique_candidate']}")
    print(f"Ambiguous ticker matches: {counts['ambiguous']}")
    print(f"No reference match: {counts['not_found']}")
    print(f"Output: {output}")
    print("Identity verification changed: NO")


if __name__ == "__main__":
    main()

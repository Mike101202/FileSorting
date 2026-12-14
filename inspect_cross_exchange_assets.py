import json
from collections import defaultdict
from pathlib import Path

path = Path("normalized_market_data/exchange_asset_registry.jsonl")

groups = defaultdict(list)

with path.open() as f:
    for line in f:
        if line.strip():
            a = json.loads(line)
            groups[a["exchange_asset_code"]].append(a)

ranked = []

for code, records in groups.items():
    exchanges = sorted(a["exchange"] for a in records)
    total_markets = sum(a["total_market_count"] for a in records)
    tradable_markets = sum(a["tradable_market_count"] for a in records)

    ranked.append({
        "code": code,
        "exchange_count": len(exchanges),
        "exchanges": exchanges,
        "markets": total_markets,
        "tradable": tradable_markets
    })

ranked.sort(
    key=lambda x: (x["exchange_count"], x["tradable"]),
    reverse=True
)

print("UNIQUE NATIVE ASSET CODES:", len(ranked))
print("\nMOST WIDELY LISTED ASSET CODES")

for a in ranked[:60]:
    print(
        f'{a["code"]:14} '
        f'exchanges={a["exchange_count"]:2} '
        f'markets={a["markets"]:5} '
        f'tradable={a["tradable"]:5}'
    )
    print("   ", ", ".join(a["exchanges"]))

print("\nCODES APPEARING ON ONLY ONE EXCHANGE:",
      sum(1 for a in ranked if a["exchange_count"] == 1))

print("CODES APPEARING ON TWO OR MORE EXCHANGES:",
      sum(1 for a in ranked if a["exchange_count"] >= 2))

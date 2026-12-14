import json
from collections import Counter, defaultdict
from pathlib import Path

path = Path("normalized_market_data/markets.jsonl")

markets = []
with path.open() as f:
    for line in f:
        if line.strip():
            markets.append(json.loads(line))

print(f"TOTAL MARKETS: {len(markets)}")

print("\nMARKETS BY EXCHANGE")
by_exchange = defaultdict(list)
for m in markets:
    by_exchange[m["exchange"]].append(m)

for exchange, records in sorted(by_exchange.items()):
    tradable = sum(m["tradable"] is True for m in records)
    unknown = sum(m["tradable"] is None for m in records)
    print(f"{exchange:16} total={len(records):5} tradable={tradable:5} unknown={unknown:5}")

print("\nTOP ASSETS BY NUMBER OF MARKETS")
asset_counts = Counter()
for m in markets:
    if m["tradable"] is True:
        asset_counts[m["base_asset_code"]] += 1
        asset_counts[m["quote_asset_code"]] += 1

for asset, count in asset_counts.most_common(40):
    print(f"{asset:16} {count:5}")

print("\nMARKETS WITH UNKNOWN TRADING STATUS")
unknown_by_exchange = Counter(
    m["exchange"] for m in markets if m["tradable"] is None
)
for exchange, count in sorted(unknown_by_exchange.items()):
    print(f"{exchange:16} {count:5}")

print("\nSAMPLE EXCHANGE RULE FIELDS")
for exchange in sorted(by_exchange):
    sample = by_exchange[exchange][0]
    rules = sample.get("exchange_rules_raw") or {}
    print(f"\n{exchange}:")
    print("  Native symbol:", sample["native_symbol"])
    print("  Base / quote:", sample["base_asset_code"], "/", sample["quote_asset_code"])
    print("  Rule fields:", ", ".join(sorted(rules.keys())[:30]))

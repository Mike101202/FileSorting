import json
from collections import defaultdict
from pathlib import Path

source = Path("normalized_market_data/markets.jsonl")
out = Path("normalized_market_data")
out.mkdir(exist_ok=True)

assets = defaultdict(lambda: {
    "exchange": None,
    "exchange_asset_code": None,
    "base_market_count": 0,
    "quote_market_count": 0,
    "total_market_count": 0,
    "tradable_market_count": 0,
    "source_snapshots": set()
})

with source.open() as f:
    for line in f:
        if not line.strip():
            continue

        m = json.loads(line)
        exchange = m["exchange"]

        for role, field in (
            ("base", "base_asset_code"),
            ("quote", "quote_asset_code")
        ):
            code = m[field]
            key = (exchange, code)

            a = assets[key]
            a["exchange"] = exchange
            a["exchange_asset_code"] = code

            if role == "base":
                a["base_market_count"] += 1
            else:
                a["quote_market_count"] += 1

            a["source_snapshots"].add(m.get("source_snapshot"))

        # Count a market once for each asset, even if codes happen to match.
        for code in {m["base_asset_code"], m["quote_asset_code"]}:
            a = assets[(exchange, code)]
            a["total_market_count"] += 1

            if m.get("tradable") is True:
                a["tradable_market_count"] += 1

records = []

for key, a in sorted(assets.items()):
    a["source_snapshots"] = sorted(
        x for x in a["source_snapshots"] if x
    )

    # Deliberately unresolved until identity research is completed.
    a["canonical_asset_id"] = None
    a["classification"] = "unclassified"
    a["identity_confidence"] = "unverified"

    records.append(a)

registry = out / "exchange_asset_registry.jsonl"

with registry.open("w") as f:
    for a in records:
        f.write(json.dumps(a, separators=(",", ":")) + "\n")

print("EXCHANGE ASSET REGISTRY CREATED")
print("Exchange-specific asset records:", len(records))
print("Output:", registry)

print("\nTOP 30 ASSETS BY MARKET APPEARANCES")
for a in sorted(
    records,
    key=lambda x: x["total_market_count"],
    reverse=True
)[:30]:
    print(
        f'{a["exchange"]:16} '
        f'{a["exchange_asset_code"]:12} '
        f'markets={a["total_market_count"]:5} '
        f'tradable={a["tradable_market_count"]:5}'
    )

print("\nKRAKEN SPECIAL CODES")
for a in records:
    if a["exchange"] == "Kraken" and (
        a["exchange_asset_code"].startswith("X") or
        a["exchange_asset_code"].startswith("Z")
    ):
        print(a["exchange_asset_code"])

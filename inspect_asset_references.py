import json
from collections import Counter, defaultdict
from pathlib import Path

folder = Path("market_catalogues/external")

coins_file = max(folder.glob("coinpaprika_coins_*.json"))
platforms_file = max(folder.glob("coinpaprika_contract_platforms_*.json"))

coins = json.loads(coins_file.read_text())
platforms = json.loads(platforms_file.read_text())

print("COINPAPRIKA REFERENCE ANALYSIS")
print("=============================")

print("\nTOTAL COIN RECORDS:", len(coins))

print("\nRECORD TYPES")
for name, count in Counter(
    c.get("type", "missing") for c in coins
).most_common():
    print(f"{name:20} {count:8}")

print("\nACTIVE STATUS")
for name, count in Counter(
    str(c.get("is_active", "missing")) for c in coins
).most_common():
    print(f"{name:20} {count:8}")

active = [c for c in coins if c.get("is_active") is True]
print("\nACTIVE RECORDS:", len(active))

symbols = defaultdict(list)
for coin in active:
    symbol = (coin.get("symbol") or "").upper()
    if symbol:
        symbols[symbol].append(coin)

duplicates = {
    symbol: records
    for symbol, records in symbols.items()
    if len(records) > 1
}

print("\nUNIQUE ACTIVE SYMBOLS:", len(symbols))
print("SYMBOLS WITH MULTIPLE ASSETS:", len(duplicates))

print("\nEXAMPLES OF DUPLICATE SYMBOLS")
for symbol, records in sorted(
    duplicates.items(),
    key=lambda item: len(item[1]),
    reverse=True
)[:25]:
    print(f"\n{symbol}: {len(records)} records")
    for coin in records[:6]:
        print(
            " ",
            coin.get("id"),
            "|",
            coin.get("name"),
            "|",
            coin.get("type")
        )

print("\nCONTRACT PLATFORM DATA")
print("Entries:", len(platforms))
print("First 15 entries:")
for platform in platforms[:15]:
    print(" ", platform)

print("\nSAMPLE ACTIVE COIN RECORDS")
for coin in active[:5]:
    print(json.dumps(coin, indent=2))

print("\nANALYSIS COMPLETE")

import json
import shutil
from pathlib import Path

market_file = Path("normalized_market_data/markets.jsonl")
coinjar_file = Path("market_catalogues/coinjar_active_refresh.json")

backup = market_file.with_name("markets_before_coinjar_update.jsonl")
shutil.copy2(market_file, backup)

with market_file.open() as f:
    markets = [json.loads(line) for line in f if line.strip()]

# Remove the old CoinJar records, which had unknown trading status.
markets = [m for m in markets if m["exchange"] != "CoinJar"]

with coinjar_file.open() as f:
    products = json.load(f)

for p in products:
    markets.append({
        "exchange": "CoinJar",
        "native_symbol": p["id"],
        "base_asset_code": p["base_currency"]["iso_code"],
        "quote_asset_code": p["counter_currency"]["iso_code"],
        "market_type": "spot",
        "status_raw": "present_in_active_products_endpoint",
        "tradable": True,
        "source_snapshot": "coinjar_active_refresh.json",
        "exchange_rules_raw": p
    })

with market_file.open("w") as f:
    for market in markets:
        f.write(json.dumps(market, separators=(",", ":")) + "\n")

print("CoinJar normalisation updated")
print("CoinJar active products:", len(products))
print("Total normalised markets:", len(markets))
print("Backup:", backup)

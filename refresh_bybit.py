import json
import urllib.request
from pathlib import Path
from datetime import datetime, timezone

catalogue = Path("market_catalogues")
old_file = catalogue / "bybit.json"
backup_file = catalogue / "bybit_before_refresh.json"
new_file = catalogue / "bybit_no_limit.json"

# Preserve the existing catalogue without changing it.
if old_file.exists() and not backup_file.exists():
    backup_file.write_bytes(old_file.read_bytes())
    print("Original Bybit catalogue backed up.")

url = "https://api.bybit.com/v5/market/instruments-info?category=spot"

request = urllib.request.Request(
    url,
    headers={"User-Agent": "arb-market-discovery/0.3"}
)

with urllib.request.urlopen(request, timeout=30) as response:
    data = json.loads(response.read().decode("utf-8"))

if data.get("retCode") != 0:
    raise RuntimeError(f"Bybit API error: {data.get('retCode')} {data.get('retMsg')}")

result = data.get("result", {})
instruments = result.get("list", [])

if not instruments:
    raise RuntimeError("No instruments returned. Existing catalogue preserved.")

new_file.write_text(json.dumps(data, indent=2) + "\n")

old_count = None
if old_file.exists():
    old = json.loads(old_file.read_text())
    old_count = len(old.get("result", {}).get("list", []))

print("\nBYBIT REFRESH COMPLETE")
print("Category: spot")
print("Pagination parameters: none")
print("Old catalogue instruments:", old_count)
print("New catalogue instruments:", len(instruments))
print("Next page cursor:", bool(result.get("nextPageCursor")))
print("Saved new raw catalogue:", new_file)

print("\nSample instruments:")
for item in instruments[:10]:
    print(
        item.get("symbol"),
        item.get("status"),
        item.get("baseCoin"),
        item.get("quoteCoin")
    )

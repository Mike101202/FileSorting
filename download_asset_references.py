import json
import time
from datetime import datetime, timezone
from pathlib import Path
from urllib.request import Request, urlopen

base = "https://api.coinpaprika.com/v1"
out = Path("market_catalogues/external")
out.mkdir(parents=True, exist_ok=True)

def fetch(endpoint):
    url = base + endpoint
    request = Request(
        url,
        headers={"Accept": "application/json",
                 "User-Agent": "ArbitrageAssetResearch/1.0"}
    )

    for attempt in range(3):
        try:
            with urlopen(request, timeout=30) as response:
                return json.load(response)
        except Exception:
            if attempt == 2:
                raise
            time.sleep(2 ** attempt)

stamp = datetime.now(timezone.utc).strftime("%Y%m%d_%H%M%S")

datasets = {
    "coins": "/coins",
    "contract_platforms": "/contracts"
}

for name, endpoint in datasets.items():
    print("Downloading", name)
    data = fetch(endpoint)

    path = out / f"coinpaprika_{name}_{stamp}.json"
    path.write_text(json.dumps(data, indent=2))

    print("  Records:", len(data) if isinstance(data, list) else "not a list")
    print("  Saved:", path)

    if isinstance(data, list) and data:
        print("  First record:")
        print(json.dumps(data[0], indent=2)[:1200])

print("\nDOWNLOAD COMPLETE")

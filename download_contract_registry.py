import json
import time
from datetime import datetime, timezone
from pathlib import Path
from urllib.request import Request, urlopen

folder = Path("market_catalogues/external")
folder.mkdir(parents=True, exist_ok=True)

platform_file = max(folder.glob("coinpaprika_contract_platforms_*.json"))
platforms = json.loads(platform_file.read_text())

stamp = datetime.now(timezone.utc).strftime("%Y%m%d_%H%M%S")

records = []
errors = []

print("PLATFORMS TO QUERY:", len(platforms))

for index, platform in enumerate(platforms, 1):
    url = f"https://api.coinpaprika.com/v1/contracts/{platform}"

    request = Request(
        url,
        headers={
            "Accept": "application/json",
            "User-Agent": "ArbitrageAssetResearch/1.0"
        }
    )

    success = False

    for attempt in range(3):
        try:
            with urlopen(request, timeout=30) as response:
                data = json.load(response)

            if not isinstance(data, list):
                raise ValueError("Unexpected response format")

            for item in data:
                item["platform_id"] = platform
                records.append(item)

            success = True
            break

        except Exception as exc:
            if attempt < 2:
                time.sleep(2 ** attempt)
            else:
                errors.append({
                    "platform": platform,
                    "error": str(exc)
                })

    if index % 20 == 0 or index == len(platforms):
        print(
            f"Progress: {index}/{len(platforms)} "
            f"| contracts: {len(records)} "
            f"| errors: {len(errors)}"
        )

    time.sleep(0.5)

raw_path = folder / f"coinpaprika_contracts_all_{stamp}.json"
raw_path.write_text(json.dumps(records, indent=2))

jsonl_path = folder / f"coinpaprika_contracts_all_{stamp}.jsonl"
jsonl_path.write_text(
    "".join(json.dumps(r) + "\n" for r in records)
)

error_path = folder / f"coinpaprika_contract_errors_{stamp}.json"
error_path.write_text(json.dumps(errors, indent=2))

print("\nCONTRACT DOWNLOAD COMPLETE")
print("Platforms:", len(platforms))
print("Contracts:", len(records))
print("Errors:", len(errors))
print("Raw file:", raw_path)
print("JSONL file:", jsonl_path)
print("Error file:", error_path)

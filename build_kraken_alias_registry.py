import json
from collections import defaultdict
from pathlib import Path

source = Path("market_catalogues/kraken.json")
output = Path("normalized_market_data/kraken_asset_aliases.jsonl")

data = json.loads(source.read_text())
markets = data.get("result", {})

aliases = defaultdict(lambda: {
    "display_codes": set(),
    "example_pairs": set()
})

for pair, record in markets.items():
    wsname = record.get("wsname")
    if not wsname or "/" not in wsname:
        continue

    display_base, display_quote = wsname.split("/", 1)

    for native, display in (
        (record.get("base"), display_base),
        (record.get("quote"), display_quote)
    ):
        if native and display:
            aliases[native]["display_codes"].add(display)
            aliases[native]["example_pairs"].add(pair)

records = []

for native, details in sorted(aliases.items()):
    displays = sorted(details["display_codes"])

    records.append({
        "exchange": "Kraken",
        "exchange_asset_code": native,
        "exchange_display_codes": displays,
        "mapping_status": (
            "unambiguous" if len(displays) == 1 else "ambiguous"
        ),
        "canonical_asset_id": None,
        "identity_confidence": "exchange_metadata_alias_only",
        "source": "Kraken market catalogue wsname/base/quote",
        "example_pairs": sorted(details["example_pairs"])[:5]
    })

output.write_text(
    "".join(json.dumps(r) + "\n" for r in records)
)

print("KRAKEN ALIAS REGISTER CREATED")
print("Records:", len(records))
print("Unambiguous:", sum(
    r["mapping_status"] == "unambiguous" for r in records
))
print("Ambiguous:", sum(
    r["mapping_status"] == "ambiguous" for r in records
))
print("Output:", output)

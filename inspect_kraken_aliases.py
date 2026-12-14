import json
from collections import defaultdict
from pathlib import Path

path = Path("market_catalogues/kraken.json")
data = json.loads(path.read_text())

result = data.get("result", {})
mappings = defaultdict(set)
examples = defaultdict(list)

for pair, record in result.items():
    wsname = record.get("wsname")
    base = record.get("base")
    quote = record.get("quote")

    if not wsname or "/" not in wsname:
        continue

    display_base, display_quote = wsname.split("/", 1)

    if base:
        mappings[base].add(display_base)
        examples[base].append(pair)

    if quote:
        mappings[quote].add(display_quote)
        examples[quote].append(pair)

print("KRAKEN INTERNAL CODE -> DISPLAY CODE")
print("====================================")

for code in sorted(mappings):
    displays = sorted(mappings[code])
    if code != displays[0] or len(displays) > 1:
        print(
            f"{code:14} -> {', '.join(displays):20} "
            f"examples: {', '.join(examples[code][:3])}"
        )

print("\nTOTAL INTERNAL ASSET CODES:", len(mappings))

print("\nAMBIGUOUS MAPPINGS")
for code, displays in sorted(mappings.items()):
    if len(displays) > 1:
        print(code, "->", sorted(displays))

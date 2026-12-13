import json
from pathlib import Path

folder = Path("market_catalogues")

def inspect(obj, path="$", depth=0):
    if depth > 4:
        return

    if isinstance(obj, dict):
        print(f"\n  OBJECT {path}")
        print("  Keys:", list(obj.keys())[:30])

        for key, value in obj.items():
            if isinstance(value, list) and value:
                print(f"\n  LIST {path}.{key}: {len(value)} entries")
                first = value[0]
                if isinstance(first, dict):
                    print("  First entry keys:", list(first.keys())[:40])
                    print("  First entry sample:",
                          json.dumps(first, indent=2)[:900])
                else:
                    print("  First entry:", repr(first)[:300])
                inspect(value[0], f"{path}.{key}[0]", depth + 1)

            elif isinstance(value, dict):
                inspect(value, f"{path}.{key}", depth + 1)

    elif isinstance(obj, list) and obj:
        print(f"\n  LIST {path}: {len(obj)} entries")
        inspect(obj[0], f"{path}[0]", depth + 1)

for file in sorted(folder.glob("*.json")):
    print("\n" + "=" * 75)
    print("FILE:", file.name)

    try:
        with file.open() as f:
            data = json.load(f)
        inspect(data)
    except Exception as e:
        print("ERROR:", e)

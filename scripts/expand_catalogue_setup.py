#!/usr/bin/env python3
"""Safely add the ten CCXT catalogue venues to an existing setup.json.

Existing exchange selections and all other settings are preserved. A timestamped
backup is written before the atomic replacement. Safe to run more than once.
"""
import json
import shutil
from datetime import datetime, timezone
from pathlib import Path

CONFIG = Path("config/setup.json")
ADDITIONAL_EXCHANGES = [
    "bingx",
    "bitfinex",
    "bitrue",
    "bitvavo",
    "lbank",
    "phemex",
    "poloniex",
    "toobit",
    "upbit",
    "whitebit",
]


def main():
    if not CONFIG.exists():
        raise SystemExit(
            "config/setup.json not found. First run: "
            "cp config/setup.example.json config/setup.json"
        )
    data = json.loads(CONFIG.read_text(encoding="utf-8"))
    exchanges = data.get("exchanges")
    if not isinstance(exchanges, list) or not all(
        isinstance(item, str) for item in exchanges
    ):
        raise SystemExit("config/setup.json must contain an exchanges string array")

    added = [venue for venue in ADDITIONAL_EXCHANGES if venue not in exchanges]
    if not added:
        print("Catalogue setup already includes all ten additional CCXT venues.")
        return

    stamp = datetime.now(timezone.utc).strftime("%Y%m%dT%H%M%SZ")
    backup = CONFIG.with_name(f"setup.json.backup.{stamp}")
    shutil.copy2(CONFIG, backup)
    data["exchanges"] = exchanges + added

    temporary = CONFIG.with_suffix(".json.tmp")
    temporary.write_text(
        json.dumps(data, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8",
    )
    temporary.replace(CONFIG)

    print(f"Added {len(added)} CCXT catalogue venues: {', '.join(added)}")
    print(f"Backup preserved at: {backup}")


if __name__ == "__main__":
    main()

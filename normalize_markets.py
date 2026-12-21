import json
from pathlib import Path
from collections import Counter, defaultdict
from datetime import datetime, timezone

ROOT = Path("market_catalogues")
OUT = Path("normalized_market_data")
OUT.mkdir(exist_ok=True)

# Exchange, source file, and extraction method.
SOURCES = [
    ("Binance", "binance.json", "binance"),
    ("Bybit", "bybit_no_limit.json", "bybit"),
    ("Bitstamp", "bitstamp.json", "bitstamp"),
    ("CoinJar", "coinjar.json", "coinjar"),
    ("Bitget", "bitget.json", "bitget"),
    ("Coinbase", "coinbase_complete.json", "coinbase"),
    ("OKX", "okx.json", "okx"),
    ("Kraken", "kraken.json", "kraken"),
    ("MEXC", "mexc.json", "mexc"),
    ("Gate.io", "gateio.json", "gateio"),
    ("KuCoin", "kucoin.json", "kucoin"),
    ("Crypto.com", "cryptocom.json", "cryptocom"),
    ("BTC Markets", "btc_markets.json", "btcmarkets"),
    ("BingX", "bingx_ccxt.json", "ccxt"),
    ("Bitfinex", "bitfinex_ccxt.json", "ccxt"),
    ("Bitrue", "bitrue_ccxt.json", "ccxt"),
    ("Bitvavo", "bitvavo_ccxt.json", "ccxt"),
    ("LBank", "lbank_ccxt.json", "ccxt"),
    ("Phemex", "phemex_ccxt.json", "ccxt"),
    ("Poloniex", "poloniex_ccxt.json", "ccxt"),
    ("Toobit", "toobit_ccxt.json", "ccxt"),
    ("Upbit", "upbit_ccxt.json", "ccxt"),
    ("WhiteBIT", "whitebit_ccxt.json", "ccxt"),
]

markets = []
assets = {}
report = {
    "generated_at": datetime.now(timezone.utc).isoformat(),
    "sources": {},
    "errors": [],
    "excluded_products": {},
    "invalid_market_records": {},
}

def add_market(exchange, symbol, base, quote, status, tradable, raw):
    # Exchange catalogues can contain placeholders and pre-launch listings.
    # A malformed row must never discard the valid markets from that exchange.
    missing = [
        field for field, value in (
            ("symbol", symbol), ("base", base), ("quote", quote)
        )
        if value is None or not str(value).strip()
    ]
    if missing:
        entry = report["invalid_market_records"].setdefault(
            exchange, {"count": 0, "examples": []}
        )
        entry["count"] += 1
        if len(entry["examples"]) < 10:
            entry["examples"].append({
                "missing_fields": missing,
                "native_symbol": symbol,
                "status": status,
                "reason": (
                    "pre-opening listing without base/quote metadata"
                    if str(status).lower() == "preopen"
                    else "required market identity field is missing"
                ),
            })
        return False

    record = {
        "exchange": exchange,
        "native_symbol": str(symbol),
        "base_asset_code": str(base),
        "quote_asset_code": str(quote),
        "market_type": "spot",
        "status_raw": status,
        "tradable": tradable,
        "source_snapshot": None,
        "exchange_rules_raw": raw,
    }
    markets.append(record)

    for code in (str(base), str(quote)):
        key = (exchange, code)
        if key not in assets:
            assets[key] = {
                "exchange": exchange,
                "exchange_asset_code": code,
            }

def extract(exchange, method, data):
    if method == "binance":
        rows = data["symbols"]
        for x in rows:
            add_market(
                exchange, x.get("symbol"), x.get("baseAsset"),
                x.get("quoteAsset"), x.get("status"),
                x.get("status") == "TRADING"
                and x.get("isSpotTradingAllowed") is True, x
            )
        return len(rows)

    if method == "bybit":
        rows = data["result"]["list"]
        for x in rows:
            add_market(
                exchange, x.get("symbol"), x.get("baseCoin"),
                x.get("quoteCoin"), x.get("status"),
                x.get("status") == "Trading", x
            )
        return len(rows)

    if method == "bitstamp":
        rows = data
        for x in rows:
            # name is the exchange's human-readable BASE/QUOTE pair.
            pair = x.get("name", "").split("/")
            if len(pair) != 2:
                raise ValueError(f"Unrecognised Bitstamp pair: {x.get('name')}")
            add_market(
                exchange, x.get("url_symbol"), pair[0], pair[1],
                x.get("trading"),
                x.get("trading") == "Enabled", x
            )
        return len(rows)

    if method == "coinjar":
        rows = data
        for x in rows:
            base = x.get("base_currency", {}).get("iso_code")
            quote = x.get("counter_currency", {}).get("iso_code")
            status = x.get("status") or x.get("state") or x.get("trading_status") or "listed"
            enabled = x.get("trading_enabled")
            if enabled is None:
                tradable = str(status).lower() in {"listed", "active", "online", "trading", "enabled"}
            else:
                tradable = enabled is True or str(enabled).lower() in {"true", "1", "yes", "enabled"}
            add_market(
                exchange, x.get("id"), base, quote,
                status, tradable, x
            )
        return len(rows)

    if method == "bitget":
        rows = data["data"]
        for x in rows:
            add_market(
                exchange, x.get("symbol"), x.get("baseCoin"),
                x.get("quoteCoin"), x.get("status"),
                x.get("status") == "online", x
            )
        return len(rows)

    if method == "coinbase":
        # Coinbase Exchange REST /products uses id/base_currency/quote_currency.
        # (The *_currency_id/product_id fields belong to a different Coinbase API.)
        rows = data
        for index, x in enumerate(rows):
            add_market(
                exchange, x.get("id"),
                x.get("base_currency"), x.get("quote_currency"),
                x.get("status"),
                x.get("status") == "online"
                and not x.get("trading_disabled", False)
                and not x.get("is_disabled", False), x
            )
        return len(rows)

    if method == "okx":
        rows = data["data"]
        for x in rows:
            if x.get("instType") != "SPOT":
                continue
            add_market(
                exchange, x.get("instId"), x.get("baseCcy"),
                x.get("quoteCcy"), x.get("state"),
                x.get("state") == "live", x
            )
        return len(rows)

    if method == "kraken":
        rows = data["result"]
        for symbol, x in rows.items():
            add_market(
                exchange, symbol, x.get("base"), x.get("quote"),
                x.get("status"),
                x.get("status") == "online", x
            )
        return len(rows)

    if method == "mexc":
        rows = data["symbols"]
        for x in rows:
            add_market(
                exchange, x.get("symbol"), x.get("baseAsset"),
                x.get("quoteAsset"), x.get("status"),
                x.get("status") == "1"
                and x.get("isSpotTradingAllowed") is True
                and "SPOT" in x.get("permissions", []), x
            )
        return len(rows)

    if method == "gateio":
        rows = data
        for x in rows:
            add_market(
                exchange, x.get("id"), x.get("base"),
                x.get("quote"), x.get("trade_status"),
                x.get("trade_status") == "tradable"
                and x.get("type") == "normal", x
            )
        return len(rows)

    if method == "kucoin":
        rows = data["data"]
        for x in rows:
            add_market(
                exchange, x.get("symbol"), x.get("baseCurrency"),
                x.get("quoteCurrency"), x.get("enableTrading"),
                x.get("enableTrading") is True, x
            )
        return len(rows)

    if method == "cryptocom":
        rows = data["result"]["data"]
        spot_rows = [x for x in rows if x.get("inst_type") == "CCY_PAIR"]
        for x in spot_rows:
            add_market(
                exchange, x.get("symbol"), x.get("base_ccy"),
                x.get("quote_ccy"), x.get("tradable"),
                x.get("tradable") is True, x
            )
        report["excluded_products"][exchange] = (
            len(rows) - len(spot_rows)
        )
        return len(spot_rows)

    if method == "btcmarkets":
        rows = data
        for x in rows:
            add_market(
                exchange, x.get("marketId"), x.get("baseAssetName"),
                x.get("quoteAssetName"), x.get("status"),
                x.get("status") == "Online", x
            )
        return len(rows)

    if method == "ccxt":
        # CCXT Rust's Market.raw retains the unified market descriptor returned
        # by load_markets, including native ID, base/quote, activity, limits,
        # precision, maker/taker fees and the exchange-specific raw payload.
        rows = data.get("markets")
        if not isinstance(rows, list) or not rows:
            raise ValueError("CCXT catalogue has no non-empty markets array")
        spot_rows = [
            x for x in rows
            if isinstance(x, dict)
            and x.get("spot") is True
            and str(x.get("type") or "spot").lower() == "spot"
        ]
        if not spot_rows:
            raise ValueError("CCXT catalogue contains no explicitly identified spot markets")
        for x in spot_rows:
            active = x.get("active")
            status = "active" if active is True else (
                "inactive" if active is False else "unknown"
            )
            add_market(
                exchange, x.get("id"), x.get("base"), x.get("quote"),
                status, active is True, x
            )
        return len(spot_rows)

    raise ValueError(f"Unknown extraction method: {method}")


# Read every source and preserve its filename in each market record.
for exchange, filename, method in SOURCES:
    path = ROOT / filename

    if not path.exists():
        report["errors"].append(
            f"{exchange}: missing source file {path}"
        )
        continue

    try:
        data = json.loads(path.read_text())
        before = len(markets)
        extracted = extract(exchange, method, data)

        for market in markets[before:]:
            market["source_snapshot"] = filename

        report["sources"][exchange] = {
            "file": filename,
            "source_records": extracted,
            "normalised_markets": len(markets) - before,
        }

        print(
            f"{exchange:15} "
            f"{len(markets) - before:5} markets"
        )

    except Exception as e:
        report["errors"].append(
            f"{exchange}: {type(e).__name__}: {e}"
        )
        print(f"{exchange:15} ERROR: {e}")


# Write outputs only after extraction.
with (OUT / "markets.jsonl").open("w") as f:
    for item in markets:
        f.write(json.dumps(item, separators=(",", ":")) + "\n")

with (OUT / "assets.jsonl").open("w") as f:
    for item in sorted(
        assets.values(),
        key=lambda x: (x["exchange"], x["exchange_asset_code"])
    ):
        f.write(json.dumps(item, separators=(",", ":")) + "\n")

report["total_markets"] = len(markets)
report["unique_exchange_asset_codes"] = len(assets)
report["tradable_markets"] = sum(
    x["tradable"] is True for x in markets
)
report["non_tradable_or_unknown"] = sum(
    x["tradable"] is not True for x in markets
)
report["status_counts"] = dict(
    Counter(str(x["status_raw"]) for x in markets)
)

(OUT / "normalization_report.json").write_text(
    json.dumps(report, indent=2) + "\n"
)

print("\nNORMALISATION SUMMARY")
print("---------------------")
print("Markets:", len(markets))
print("Exchange-specific asset codes:", len(assets))
print("Tradable:", report["tradable_markets"])
print("Not tradable or unknown:", report["non_tradable_or_unknown"])
print("Errors:", len(report["errors"]))
print("Output directory:", OUT)

if report["errors"]:
    print("\nERRORS:")
    for error in report["errors"]:
        print(" -", error)

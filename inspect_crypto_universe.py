import json
from collections import Counter, defaultdict
from pathlib import Path

# Fiat classification only. This is NOT a quote-currency whitelist.
FIAT = {
    "USD", "AUD", "NZD", "EUR", "GBP", "CAD", "CHF",
    "JPY", "SGD", "HKD", "KRW", "TRY", "BRL", "PLN",
    "MXN", "ZAR", "AED", "SAR", "RUB", "UAH", "VND",
    "IDR", "PHP", "NGN", "ARS", "COP", "CZK", "HUF",
    "RON", "BGN", "DKK", "NOK", "SEK", "THB", "ILS",
    "TWD", "INR", "PKR", "KZT", "GEL", "MAD", "CLP",
    "PEN", "UYU", "BDT", "LKR", "KES", "EGP"
}

# Kraken's exchange-specific fiat prefixes.
KRAKEN_FIAT = {
    "ZUSD", "ZEUR", "ZAUD", "ZGBP", "ZCAD", "ZJPY",
    "ZCHF"
}

# Kraken's exchange-specific crypto aliases.
KRAKEN_CRYPTO_ALIASES = {
    "XXBT": "BTC",
    "XBT": "BTC",
    "XETH": "ETH",
}

def is_fiat(exchange, code):
    if code in FIAT:
        return True
    if exchange == "Kraken" and code in KRAKEN_FIAT:
        return True
    return False

path = Path("normalized_market_data/markets.jsonl")

markets = []
with path.open() as f:
    for line in f:
        if line.strip():
            markets.append(json.loads(line))

eligible = []
unknown_status = []
excluded_fiat = []
nontradable = []

for m in markets:
    if m["tradable"] is None:
        unknown_status.append(m)
        continue

    if m["tradable"] is not True:
        nontradable.append(m)
        continue

    base = m["base_asset_code"]
    quote = m["quote_asset_code"]
    exchange = m["exchange"]

    if is_fiat(exchange, base) or is_fiat(exchange, quote):
        excluded_fiat.append(m)
        continue

    eligible.append(m)

print("===== CRYPTO-TO-CRYPTO MARKET SUMMARY =====")
print("All normalised markets:", len(markets))
print("Unknown trading status:", len(unknown_status))
print("Not tradable:", len(nontradable))
print("Tradable markets involving fiat:", len(excluded_fiat))
print("Potential crypto-to-crypto markets:", len(eligible))

print("\n===== POTENTIAL MARKETS BY EXCHANGE =====")
by_exchange = defaultdict(list)
for m in eligible:
    by_exchange[m["exchange"]].append(m)

for exchange, records in sorted(by_exchange.items()):
    print(f"{exchange:16} {len(records):6}")

print("\n===== MOST COMMON CRYPTO ASSET CODES =====")
assets = Counter()
for m in eligible:
    assets[(m["exchange"], m["base_asset_code"])] += 1
    assets[(m["exchange"], m["quote_asset_code"])] += 1

global_codes = Counter()
for (exchange, code), count in assets.items():
    global_codes[code] += count

for code, count in global_codes.most_common(60):
    print(f"{code:16} {count:6}")

print("\n===== EXCHANGE-SPECIFIC KRAKEN CODES =====")
for m in eligible:
    if m["exchange"] == "Kraken":
        if m["base_asset_code"] in KRAKEN_CRYPTO_ALIASES or \
           m["quote_asset_code"] in KRAKEN_CRYPTO_ALIASES:
            print(
                m["native_symbol"],
                m["base_asset_code"],
                m["quote_asset_code"]
            )

print("\n===== COINJAR UNKNOWN PRODUCTS =====")
coinjar = [m for m in unknown_status if m["exchange"] == "CoinJar"]
print("CoinJar products requiring verification:", len(coinjar))
for m in coinjar:
    if m["base_asset_code"] != "AUD" and m["quote_asset_code"] != "AUD":
        print(m["native_symbol"], m["base_asset_code"], "/", m["quote_asset_code"])

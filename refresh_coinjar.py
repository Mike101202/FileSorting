import json
import urllib.request
from pathlib import Path

BASE = "https://api.exchange.coinjar.com/products"

def fetch(url):
    request = urllib.request.Request(
        url,
        headers={"User-Agent": "ArbitrageMarketResearch/1.0"}
    )
    with urllib.request.urlopen(request, timeout=30) as response:
        return json.loads(response.read().decode())

active = fetch(BASE)
all_products = fetch(BASE + "?all=true")

if not isinstance(active, list) or not isinstance(all_products, list):
    raise RuntimeError("Unexpected CoinJar API response structure")

out = Path("market_catalogues")
out.mkdir(exist_ok=True)

(out / "coinjar_active_refresh.json").write_text(
    json.dumps(active, indent=2)
)
(out / "coinjar_all_refresh.json").write_text(
    json.dumps(all_products, indent=2)
)

active_ids = {p["id"] for p in active}
all_ids = {p["id"] for p in all_products}

print("COINJAR PRODUCT REFRESH")
print("Active endpoint:", len(active))
print("All-products endpoint:", len(all_products))
print("Active IDs also in full list:", len(active_ids & all_ids))
print("IDs in full list but not active:", len(all_ids - active_ids))
print("Active products missing from full list:", len(active_ids - all_ids))

print("\nPRODUCTS NOT IN ACTIVE LIST")
for p in all_products:
    if p["id"] not in active_ids:
        print(p["id"], p.get("name", ""))

print("\nCRYPTO-TO-CRYPTO PRODUCTS IN ACTIVE LIST")
fiat = {
    "USD", "AUD", "NZD", "EUR", "GBP", "CAD", "CHF",
    "JPY", "SGD", "HKD", "KRW", "TRY", "BRL", "PLN",
    "MXN", "ZAR", "AED", "SAR", "RUB", "UAH", "VND",
    "IDR", "PHP", "NGN", "ARS", "COP", "CZK", "HUF",
    "RON", "BGN", "DKK", "NOK", "SEK", "THB", "ILS",
    "TWD", "INR", "PKR", "KZT", "GEL", "MAD", "CLP",
    "PEN", "UYU", "BDT", "LKR", "KES", "EGP"
}

crypto_crypto = []
for p in active:
    base = p["base_currency"]["iso_code"]
    quote = p["counter_currency"]["iso_code"]
    if base not in fiat and quote not in fiat:
        crypto_crypto.append((p["id"], base, quote))

print("Active crypto-to-crypto candidates:", len(crypto_crypto))
for product in crypto_crypto:
    print(*product)

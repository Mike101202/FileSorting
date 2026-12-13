import json
import urllib.request
import urllib.error
import time

coins = [
    "Xbt", "Eth", "Sol", "Xrp", "Doge", "Ada",
    "Ltc", "Bch", "Link", "Dot", "Avax", "Xlm"
]

quotes = ["Aud", "Usd", "Nzd", "Sgd"]

results = []

for coin in coins:
    for quote in quotes:
        url = (
            "https://api.independentreserve.com/Public/GetOrderBook"
            f"?primaryCurrencyCode={coin}"
            f"&secondaryCurrencyCode={quote}"
        )

        try:
            req = urllib.request.Request(
                url, headers={"User-Agent": "arb-market-discovery/0.3"}
            )
            with urllib.request.urlopen(req, timeout=15) as response:
                data = json.loads(response.read())

            if isinstance(data, dict) and "BuyOrders" in data:
                status = "AVAILABLE"
                bids = len(data.get("BuyOrders", []))
                asks = len(data.get("SellOrders", []))
            else:
                status = "UNCONFIRMED"
                bids = asks = 0

        except urllib.error.HTTPError as e:
            status = f"HTTP_{e.code}"
            bids = asks = 0
        except Exception as e:
            status = type(e).__name__
            bids = asks = 0

        results.append({
            "exchange": "Independent Reserve",
            "coin": coin.upper(),
            "quote": quote.upper(),
            "status": status,
            "bids": bids,
            "asks": asks
        })

        print(f"{coin.upper():5} / {quote.upper():4} {status:12} bids={bids} asks={asks}")
        time.sleep(0.25)

with open("independent_reserve_pairs.json", "w") as f:
    json.dump(results, f, indent=2)

print("\nSaved independent_reserve_pairs.json")

import json
import urllib.request
import time
from pathlib import Path

tests = [
    ("Binance", "https://api.binance.com/api/v3/exchangeInfo"),
    ("Bybit", "https://api.bybit.com/v5/market/instruments-info?category=spot&limit=1000"),
    ("Bitstamp", "https://www.bitstamp.net/api/v2/trading-pairs-info/"),
    ("CoinJar", "https://api.exchange.coinjar.com/products"),
    ("Bitget", "https://api.bitget.com/api/v2/spot/public/symbols"),
    ("Coinbase", "https://api.coinbase.com/api/v3/brokerage/market/products?limit=10"),
    ("OKX", "https://www.okx.com/api/v5/public/instruments?instType=SPOT"),
    ("Kraken", "https://api.kraken.com/0/public/AssetPairs"),
    ("MEXC", "https://api.mexc.com/api/v3/exchangeInfo"),
    ("Gate.io", "https://api.gateio.ws/api/v4/spot/currency_pairs"),
    ("KuCoin", "https://api.kucoin.com/api/v2/symbols"),
    ("Crypto.com", "https://api.crypto.com/exchange/v1/public/get-instruments"),
    ("BTC Markets", "https://api.btcmarkets.net/v3/markets"),
    ("Independent Reserve currencies",
     "https://api.independentreserve.com/Public/GetValidPrimaryCurrencyCodes"),
    ("Independent Reserve quotes",
     "https://api.independentreserve.com/Public/GetValidSecondaryCurrencyCodes"),
]

out = Path("market_catalogues")
out.mkdir(exist_ok=True)

for name, url in tests:
    filename = name.lower().replace(" ", "_").replace(".", "") + ".json"
    try:
        req = urllib.request.Request(
            url, headers={"User-Agent": "arb-market-discovery/0.2"}
        )
        with urllib.request.urlopen(req, timeout=25) as response:
            data = json.loads(response.read())

        (out / filename).write_text(json.dumps(data, indent=2))

        print(f"\n--- {name} ---")
        if isinstance(data, list):
            print(f"List: {len(data)} entries")
            sample = data[:2]
        elif isinstance(data, dict):
            print(f"Object keys: {list(data.keys())}")
            sample = data
            for key in ("symbols", "products", "data", "result"):
                if key in data:
                    value = data[key]
                    if isinstance(value, list):
                        print(f"{key}: {len(value)} entries")
                        sample = value[:2]
                    elif isinstance(value, dict):
                        print(f"{key}: object keys {list(value.keys())}")
                        sample = value
                    break
        else:
            sample = data

        print(json.dumps(sample, indent=2)[:1800])
        print(f"Saved: {out / filename}")

    except Exception as e:
        print(f"\n--- {name}: FAILED: {type(e).__name__}: {e} ---")

    time.sleep(0.3)

print("\nCatalogue inspection complete.")

import json
import urllib.request
import urllib.error
import time

tests = [
    ("Binance", "https://api.binance.com/api/v3/exchangeInfo"),
    ("Bybit", "https://api.bybit.com/v5/market/instruments-info?category=spot"),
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

for name, url in tests:
    try:
        req = urllib.request.Request(
            url,
            headers={"User-Agent": "arb-market-discovery/0.1"}
        )
        with urllib.request.urlopen(req, timeout=15) as response:
            body = response.read()
            data = json.loads(body)

            if isinstance(data, list):
                shape = f"list, {len(data)} entries"
            elif isinstance(data, dict):
                shape = f"object, keys: {', '.join(list(data.keys())[:8])}"
            else:
                shape = type(data).__name__

            print(f"OK       {name:28} HTTP {response.status}  {shape}")

    except urllib.error.HTTPError as e:
        print(f"HTTP ERR {name:28} HTTP {e.code}  {e.reason}")
    except Exception as e:
        print(f"FAILED   {name:28} {type(e).__name__}: {e}")

    time.sleep(0.25)

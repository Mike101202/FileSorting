import json
import time
from pathlib import Path
from urllib.parse import urlencode
from urllib.request import Request, urlopen

BASE_URL = "https://api.coinbase.com/api/v3/brokerage/market/products"
OUT_DIR = Path("market_catalogues/coinbase_complete_pages")
OUT_DIR.mkdir(parents=True, exist_ok=True)

products = []
seen_cursors = set()
cursor = None
page_number = 0

while True:
    params = {"limit": 250, "product_type": "SPOT"}
    if cursor:
        params["cursor"] = cursor

    url = BASE_URL + "?" + urlencode(params)
    request = Request(url, headers={"User-Agent": "crypto-market-discovery/1.0"})

    for attempt in range(3):
        try:
            with urlopen(request, timeout=30) as response:
                page = json.loads(response.read().decode("utf-8"))
            break
        except Exception:
            if attempt == 2:
                raise
            time.sleep(2 ** attempt)

    page_number += 1
    page_file = OUT_DIR / f"page_{page_number:03d}.json"
    page_file.write_text(json.dumps(page, indent=2) + "\n")

    batch = page.get("products", [])
    products.extend(batch)

    pagination = page.get("pagination", {})
    has_next = pagination.get("has_next", False)
    next_cursor = pagination.get("next_cursor")

    print(
        f"Page {page_number}: {len(batch)} products; "
        f"{len(products)} collected so far; has_next={has_next}"
    )

    if not has_next:
        break

    if not next_cursor:
        raise RuntimeError("Coinbase says another page exists but supplied no next_cursor.")

    if next_cursor in seen_cursors:
        raise RuntimeError("Repeated Coinbase cursor detected; stopping to avoid a loop.")

    seen_cursors.add(next_cursor)
    cursor = next_cursor
    time.sleep(0.25)

product_ids = [p.get("product_id") for p in products]
if len(product_ids) != len(set(product_ids)):
    raise RuntimeError("Duplicate product IDs detected. Aggregate file not written.")

result = {
    "source": BASE_URL,
    "product_type_requested": "SPOT",
    "pages_collected": page_number,
    "num_products": len(products),
    "products": products,
}

output = Path("market_catalogues/coinbase_complete.json")
output.write_text(json.dumps(result, indent=2) + "\n")

print("\nCOMPLETE")
print(f"Pages collected: {page_number}")
print(f"Unique products: {len(products)}")
print(f"Saved: {output}")
print(f"Raw pages: {OUT_DIR}")

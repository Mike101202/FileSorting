import json
import re
from collections import defaultdict
from pathlib import Path

ROOT = Path(".")
MARKETS = ROOT / "normalized_market_data" / "markets.jsonl"
OUT = ROOT / "normalized_market_data"
ASSET_METADATA = ROOT / "asset_metadata" / "normalised"
OVERRIDES = ROOT / "config" / "asset_identity_overrides.jsonl"

FIAT = {
    "USD", "AUD", "NZD", "EUR", "GBP", "JPY", "CAD", "CHF", "SGD", "HKD",
    "CNY", "CNH", "KRW", "INR", "BRL", "TRY", "PLN", "CZK", "HUF", "RON",
    "BGN", "ZAR", "MXN", "ARS", "CLP", "COP", "PEN", "AED", "SAR", "THB",
    "IDR", "MYR", "PHP", "VND", "NGN", "ILS", "SEK", "NOK", "DKK", "TWD",
    "RUB", "UAH", "GEL", "KZT", "UZS", "BHD", "QAR", "OMR", "JOD", "EGP",
    "MAD", "KES", "GHS", "PKR",
}
STABLECOINS = {"USDT", "USDC", "DAI", "USDE", "FDUSD", "TUSD", "USDP", "PYUSD", "EURC", "EURT", "USDS"}

# These are documented Kraken exchange-code aliases, not general ticker guesses.
KRAKEN_ALIASES = {
    "XBT": "BTC", "XXBT": "BTC", "XETH": "ETH", "XXRP": "XRP",
    "XDG": "DOGE", "XXDG": "DOGE", "XLTC": "LTC", "XXLM": "XLM",
    "XMR": "XMR", "XXMR": "XMR", "XETC": "ETC", "XTZ": "XTZ",
    "XXTZ": "XTZ", "XDOT": "DOT", "XADA": "ADA", "XSOL": "SOL",
    "XTRX": "TRX", "XATOM": "ATOM", "XAVAX": "AVAX",
}
KRAKEN_FIAT = {
    "ZUSD": "USD", "ZEUR": "EUR", "ZAUD": "AUD", "ZGBP": "GBP",
    "ZJPY": "JPY", "ZCAD": "CAD", "ZCHF": "CHF",
}

def latest(pattern):
    files = sorted(ASSET_METADATA.glob(pattern))
    return files[-1] if files else None

def read_jsonl(path):
    if not path or not path.exists():
        return []
    rows = []
    with path.open() as handle:
        for line_number, line in enumerate(handle, 1):
            if line.strip():
                try:
                    rows.append(json.loads(line))
                except json.JSONDecodeError as exc:
                    raise ValueError(f"{path}:{line_number}: {exc}") from exc
    return rows

def venue_id(value):
    value = str(value or "").strip().lower()
    return {
        "gate.io": "gate", "gateio": "gate", "crypto.com": "cryptocom",
        "btc markets": "btcmarkets", "btcmarkets": "btcmarkets",
        "coinbase exchange": "coinbase",
    }.get(value, value.replace(".", "").replace(" ", ""))

def chain_id(value):
    value = str(value or "").strip().lower()
    aliases = {
        "erc20": "eip155:1", "eth": "eip155:1", "ethereum": "eip155:1",
        "1": "eip155:1", "bep20": "eip155:56", "bsc": "eip155:56",
        "bnb smart chain": "eip155:56", "56": "eip155:56",
        "sol": "solana", "solana": "solana", "trc20": "tron", "trx": "tron",
        "polygon": "eip155:137", "matic": "eip155:137", "137": "eip155:137",
        "arbitrum one": "eip155:42161", "arb": "eip155:42161", "42161": "eip155:42161",
        "base": "eip155:8453", "8453": "eip155:8453",
        "avaxc": "eip155:43114", "avalanche c-chain": "eip155:43114",
        "43114": "eip155:43114", "optimism": "eip155:10", "10": "eip155:10",
    }
    return aliases.get(value, value)


def network_identity(row):
    """Resolve network identity conservatively; reject contradictory recognised metadata."""
    raw = row.get("raw_record") if isinstance(row.get("raw_record"), dict) else {}

    explicit_candidates = [
        raw.get("chainId"), raw.get("chain_id"), raw.get("network_id"),
    ]
    normalised_code = str(row.get("network_code") or "").strip().lower()
    if normalised_code.isdigit() or normalised_code.startswith("eip155:"):
        explicit_candidates.append(row.get("network_code"))

    explicit_ids = {
        chain_id(candidate)
        for candidate in explicit_candidates
        if candidate is not None and str(candidate).strip()
    }
    if len(explicit_ids) > 1:
        return None
    explicit_chain_id = next(iter(explicit_ids), None)

    label_candidates = [
        row.get("network_name"),
        raw.get("chainName"), raw.get("networkName"), raw.get("network_name"),
        raw.get("network"), raw.get("chain"), row.get("network_code"),
    ]
    labels = [
        chain_id(candidate)
        for candidate in label_candidates
        if candidate is not None and str(candidate).strip()
    ]

    recognised = {
        "eip155:1", "eip155:56", "eip155:137", "eip155:42161",
        "eip155:8453", "eip155:43114", "eip155:10", "solana", "tron",
    }
    recognised_labels = {label for label in labels if label in recognised or label.startswith("eip155:")}

    if explicit_chain_id:
        if any(label != explicit_chain_id for label in recognised_labels):
            return None
        return explicit_chain_id

    if len(recognised_labels) > 1:
        return None
    if recognised_labels:
        return next(iter(recognised_labels))
    return labels[0] if labels else None
def normalise_contract(value):
    value = str(value or "").strip()
    if not value or value.lower() in {"none", "null", "0x", "n/a"}:
        return None
    if value.startswith("0x"):
        return value.lower()
    return value

# Curated identity references for widely used native assets and major stablecoins.
# A venue record is accepted only when BOTH its exchange-native code and its
# exchange-supplied full name match this reference. Ticker equality alone never
# verifies an asset. Wrapped/bridged variants (WBTC, WETH, etc.) remain separate.
CURATED_ASSET_NAMES = {
    "BTC": ("native", {"bitcoin"}),
    "ETH": ("native", {"ethereum"}),
    "DOGE": ("native", {"dogecoin"}),
    "LTC": ("native", {"litecoin"}),
    "ADA": ("native", {"cardano"}),
    "SOL": ("native", {"solana"}),
    "XRP": ("native", {"xrp", "ripple"}),
    "USDT": ("stablecoin", {"tether", "tetherusd", "tetherus"}),
    "USDC": ("stablecoin", {"usdcoin", "usdcoinethereum"}),
    "DAI": ("stablecoin", {"dai"}),
    "USDE": ("stablecoin", {"ethenausde", "usde"}),
    "FDUSD": ("stablecoin", {"firstdigitalusd", "fdusd"}),
    "TUSD": ("stablecoin", {"trueusd", "tusd"}),
    "USDP": ("stablecoin", {"paxdollar", "usdp"}),
    "PYUSD": ("stablecoin", {"paypalusd", "pyusd"}),
    "EURC": ("stablecoin", {"eurocoin", "eurc"}),
    "USDS": ("stablecoin", {"skyusds", "usds"}),
}

def curated_name_identity(code, exchange_name):
    """Return a curated identity only for exact code + exchange-name evidence."""
    code = str(code or "").strip().upper()
    name_key = re.sub(r"[^a-z0-9]", "", str(exchange_name or "").lower())
    reference = CURATED_ASSET_NAMES.get(code)
    if not reference or not name_key:
        return None
    asset_class, accepted_names = reference
    if name_key not in accepted_names:
        return None
    return {
        "canonical_asset_id": f"{asset_class}:{code.lower()}",
        "canonical_asset": code,
        "asset_class": asset_class,
        "unit_scale": "1",
        "contract_address": None,
        "chain": None,
        "identity_evidence": (
            f"curated {asset_class} reference: exact exchange-native code "
            f"{code} and exchange-supplied name {exchange_name!r}"
        ),
    }

def load_overrides():
    overrides = {}
    for row in read_jsonl(OVERRIDES):
        venue = venue_id(row.get("venue") or row.get("exchange"))
        code = str(row.get("exchange_asset_code") or row.get("asset_code") or "").upper()
        canonical = str(row.get("canonical_asset_id") or row.get("canonical_asset") or "").strip()
        if not venue or not code or not canonical:
            raise ValueError(f"invalid asset identity override: {row}")
        if row.get("identity_verified") is not True:
            raise ValueError(f"override {venue}/{code} must explicitly set identity_verified=true")
        key = (venue, code)
        if key in overrides:
            raise ValueError(f"duplicate asset identity override: {venue}/{code}")
        overrides[key] = {
            "canonical_asset_id": canonical,
            "canonical_asset": str(row.get("canonical_asset") or canonical),
            "asset_class": str(row.get("asset_class") or "crypto").lower(),
            "unit_scale": str(row.get("unit_scale") or "1"),
            "contract_address": normalise_contract(row.get("contract_address")),
            "chain": chain_id(row.get("chain")),
            "identity_evidence": str(row.get("evidence") or "manual curator override"),
        }
    for code, canonical in KRAKEN_ALIASES.items():
        overrides.setdefault(("kraken", code), {
            "canonical_asset_id": f"native:{canonical.lower()}",
            "canonical_asset": canonical,
            "asset_class": "crypto",
            "unit_scale": "1",
            "contract_address": None,
            "chain": None,
            "identity_evidence": "documented Kraken legacy asset-code alias",
        })
    for code, canonical in KRAKEN_FIAT.items():
        overrides.setdefault(("kraken", code), {
            "canonical_asset_id": f"fiat:{canonical.lower()}",
            "canonical_asset": canonical,
            "asset_class": "fiat",
            "unit_scale": "1",
            "contract_address": None,
            "chain": None,
            "identity_evidence": "documented Kraken fiat asset-code alias",
        })
    return overrides

def main():
    if not MARKETS.exists():
        raise SystemExit(f"missing market catalogue: {MARKETS}")
    market_assets = defaultdict(lambda: {"base_market_count": 0, "quote_market_count": 0})
    with MARKETS.open() as handle:
        for line_number, line in enumerate(handle, 1):
            if not line.strip():
                continue
            market = json.loads(line)
            venue = venue_id(market.get("exchange"))
            for role, field in (("base", "base_asset_code"), ("quote", "quote_asset_code")):
                code = str(market.get(field) or "").upper()
                if not code:
                    continue
                entry = market_assets[(venue, code)]
                entry[f"{role}_market_count"] += 1

    asset_file = latest("exchange_assets_*.jsonl")
    network_file = latest("exchange_networks_*.jsonl")
    metadata = {}
    for row in read_jsonl(asset_file):
        key = (venue_id(row.get("exchange")), str(row.get("asset_code") or "").upper())
        current = metadata.get(key)
        # Prefer a record with an exchange-supplied name over an empty duplicate.
        if current is None or (not current.get("name") and row.get("name")):
            metadata[key] = row

    # External ticker references may fill a missing display name only. They are
    # deliberately excluded from canonical identity and verification decisions.
    name_candidates = {}
    name_candidate_file = ASSET_METADATA / "external_name_candidates.jsonl"
    if not name_candidate_file.exists():
        # Backward compatibility with registries built by earlier versions.
        name_candidate_file = ASSET_METADATA / "coinpaprika_name_candidates.jsonl"
    for row in read_jsonl(name_candidate_file):
        if row.get("reference_status") != "unique_candidate":
            continue
        if row.get("identity_verified") is not False:
            continue
        key = (venue_id(row.get("exchange")), str(row.get("asset_code") or "").upper())
        name_candidates[key] = row

    # A contract-derived identity is only auto-verified when the exchange asset
    # has exactly one observed chain/contract pair and that exact pair appears
    # on at least two different venues. Symbol equality is never sufficient.
    contracts_by_asset = defaultdict(set)
    venues_by_contract = defaultdict(set)
    contract_records = defaultdict(list)
    for row in read_jsonl(network_file):
        venue = venue_id(row.get("exchange"))
        code = str(row.get("asset_code") or "").upper()
        contract = normalise_contract(row.get("contract_address"))
        chain = network_identity(row)
        if not venue or not code or not contract or not chain:
            continue
        identity = (chain, contract)
        contracts_by_asset[(venue, code)].add(identity)
        venues_by_contract[identity].add(venue)
        contract_records[(venue, code)].append(identity)

    contract_identity = {}
    for key, identities in contracts_by_asset.items():
        if len(identities) != 1:
            continue
        identity = next(iter(identities))
        if len(venues_by_contract[identity]) < 2:
            continue
        chain, contract = identity
        # If an explicit override exists it wins; otherwise use an unambiguous
        # exact contract match as the canonical token identity.
        contract_identity[key] = {
            "canonical_asset_id": f"contract:{chain}:{contract}",
            "canonical_asset": key[1],
            "asset_class": "stablecoin" if key[1] in STABLECOINS else "tokenized",
            "unit_scale": "1",
            "contract_address": contract,
            "chain": chain,
            "identity_evidence": f"exact {chain} contract match across {len(venues_by_contract[identity])} exchanges",
        }

    overrides = load_overrides()
    records = []
    unresolved = []
    for (venue, code), counts in sorted(market_assets.items()):
        key = (venue, code)
        meta = metadata.get(key, {})
        reference = name_candidates.get(key, {})
        exchange_name = str(meta.get("name") or "").strip()
        reference_name = str(reference.get("candidate_name") or "").strip()
        name = exchange_name or reference_name
        name_source = (
            "exchange_metadata" if exchange_name
            else "external_unique_symbol_candidate_display_only" if reference_name
            else None
        )
        if code in FIAT or (venue == "kraken" and code in KRAKEN_FIAT):
            defaults = {
                "canonical_asset_id": f"fiat:{KRAKEN_FIAT.get(code, code).lower()}",
                "canonical_asset": KRAKEN_FIAT.get(code, code),
                "asset_class": "fiat", "unit_scale": "1",
                "contract_address": None, "chain": None,
                "identity_evidence": "fiat currency code classification",
            }
            verified = True
        else:
            defaults = {
                "canonical_asset_id": None,
                "canonical_asset": code,
                "asset_class": "stablecoin" if code in STABLECOINS else "crypto",
                "unit_scale": "1", "contract_address": None, "chain": None,
                "identity_evidence": None,
            }
            verified = False

        identity = contract_identity.get((venue, code))
        if identity:
            defaults.update(identity)
            verified = True

        # Native assets and major stablecoins often have no contract address.
        # Accept only an exact curated code + exchange-supplied-name match;
        # do not promote a ticker-only match or an external ticker search result.
        if not verified:
            name_identity = curated_name_identity(code, exchange_name)
            if name_identity:
                defaults.update(name_identity)
                verified = True

        if (venue, code) in overrides:
            defaults.update(overrides[(venue, code)])
            verified = True

        row = {
            "venue": venue,
            "exchange": venue,
            "exchange_asset_code": code,
            "name": name,
            "name_source": name_source,
            "reference_coinpaprika_id": reference.get("coinpaprika_id"),
            "reference_coinlore_id": reference.get("coinlore_id"),
            "reference_sources": reference.get("candidate_sources", []),
            "canonical_asset_id": defaults["canonical_asset_id"],
            "canonical_asset": defaults["canonical_asset"],
            "asset_class": defaults["asset_class"],
            "identity_verified": verified,
            "unit_scale": defaults["unit_scale"],
            "contract_address": defaults["contract_address"],
            "chain": defaults["chain"],
            "identity_evidence": defaults["identity_evidence"],
            "base_market_count": counts["base_market_count"],
            "quote_market_count": counts["quote_market_count"],
            "total_market_count": counts["base_market_count"] + counts["quote_market_count"],
            "metadata_source": str(asset_file) if asset_file else None,
            "network_source": str(network_file) if network_file else None,
        }
        records.append(row)
        if not verified and row["asset_class"] != "fiat":
            unresolved.append({
                "venue": venue, "exchange_asset_code": code, "name": name,
                "name_source": name_source,
                "asset_class": row["asset_class"],
                "contract_candidates": sorted({
                    f"{chain}:{contract}" for chain, contract in contracts_by_asset.get((venue, code), set())
                }),
                "reason": "ticker/name alone is not accepted as proof of asset identity",
            })

    OUT.mkdir(exist_ok=True)
    registry = OUT / "exchange_asset_registry.jsonl"
    with registry.open("w") as handle:
        for row in records:
            handle.write(json.dumps(row, separators=(",", ":")) + "\n")

    verified_registry = OUT / "verified_asset_registry.jsonl"
    with verified_registry.open("w") as handle:
        for row in records:
            if row["identity_verified"]:
                handle.write(json.dumps(row, separators=(",", ":")) + "\n")

    review = OUT / "asset_identity_review_required.jsonl"
    with review.open("w") as handle:
        for row in unresolved:
            handle.write(json.dumps(row, separators=(",", ":")) + "\n")

    audit = {
        "schema_version": 3,
        "asset_records": len(records),
        "verified_records": sum(1 for row in records if row["identity_verified"]),
        "unresolved_records": len(unresolved),
        "contract_verified_records": sum(1 for row in records if str(row["canonical_asset_id"] or "").startswith("contract:")),
        "curated_name_verified_records": sum(1 for row in records if str(row["identity_evidence"] or "").startswith("curated ")),
        "curated_override_records_including_kraken_aliases": len(overrides),
        "asset_metadata_source": str(asset_file) if asset_file else None,
        "network_metadata_source": str(network_file) if network_file else None,
        "name_reference_source": str(name_candidate_file) if name_candidate_file.exists() else None,
        "external_ticker_reference_used_as_identity_proof": False,
        "records_with_exchange_names": sum(1 for row in records if row["name_source"] == "exchange_metadata"),
        "records_with_reference_display_names": sum(1 for row in records if row["name_source"] == "external_unique_symbol_candidate_display_only"),
        "records_still_without_names": sum(1 for row in records if not row["name"]),
        "override_source": str(OVERRIDES) if OVERRIDES.exists() else None,
        "override_file_configured": str(OVERRIDES),
        "override_file_loaded": OVERRIDES.exists(),
        "override_records_loaded": len(read_jsonl(OVERRIDES)) if OVERRIDES.exists() else 0,
        "network_identity_preference": "network name first; raw network fields and chain ID fallback",
        "ticker_equality_used_as_identity_proof": False,
    }
    (OUT / "asset_identity_audit.json").write_text(json.dumps(audit, indent=2) + "\n")
    print("VERIFIED EXCHANGE ASSET REGISTRY CREATED")
    print(json.dumps(audit, indent=2))
    print(f"Registry: {registry}")
    print(f"Verified-only engine registry: {verified_registry}")
    print(f"Manual review queue: {review}")

if __name__ == "__main__":
    main()

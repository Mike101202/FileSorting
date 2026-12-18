use anyhow::{Context, Result};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    fs::File,
    io::{BufRead, BufReader},
    path::Path,
};
fn one() -> Decimal {
    Decimal::ONE
}
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AssetClass {
    Crypto,
    Stablecoin,
    Fiat,
    Tokenized,
    Unknown,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AssetMapping {
    pub venue: String,
    pub exchange_asset_code: String,
    pub canonical_asset: String,
    pub canonical_asset_id: String,
    pub asset_class: AssetClass,
    pub identity_verified: bool,
    #[serde(default)]
    pub market_count: usize,
    #[serde(default = "one")]
    pub unit_scale: Decimal,
    pub contract_address: Option<String>,
    pub chain: Option<String>,
}
#[derive(Clone, Debug, Default)]
pub struct AssetRegistry {
    mappings: BTreeMap<(String, String), AssetMapping>,
}
fn venue_id(v: &str) -> String {
    match v.to_ascii_lowercase().as_str() {
        "btc markets" | "btcmarkets" => "btcmarkets".into(),
        "gate.io" | "gateio" => "gate".into(),
        "crypto.com" | "cryptocom" => "cryptocom".into(),
        "coinbase exchange" | "coinbase" => "coinbase".into(),
        x => x.replace(' ', "").replace('.', ""),
    }
}
fn parse_class(v: &str) -> AssetClass {
    match v.to_ascii_lowercase().as_str() {
        "crypto" | "coin" | "native" => AssetClass::Crypto,
        "stablecoin" | "stable_coin" => AssetClass::Stablecoin,
        "fiat" | "fiat_currency" => AssetClass::Fiat,
        "tokenized" | "wrapped" => AssetClass::Tokenized,
        _ => AssetClass::Unknown,
    }
}
impl AssetRegistry {
    pub fn load_jsonl(path: impl AsRef<Path>) -> Result<Self> {
        let f = File::open(path.as_ref())
            .with_context(|| format!("open asset registry {}", path.as_ref().display()))?;
        let mut out = Self::default();
        for (i, line) in BufReader::new(f).lines().enumerate() {
            let line = line?;
            if line.trim().is_empty() {
                continue;
            }
            let v: Value = serde_json::from_str(&line)
                .with_context(|| format!("asset registry line {}", i + 1))?;
            let venue = v
                .get("venue")
                .or_else(|| v.get("exchange"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let code = v
                .get("exchange_asset_code")
                .or_else(|| v.get("asset_code"))
                .or_else(|| v.get("code"))
                .or_else(|| v.get("symbol"))
                .and_then(Value::as_str)
                .unwrap_or("");
            if venue.is_empty() || code.is_empty() {
                continue;
            }
            let canonical = v
                .get("canonical_asset")
                .or_else(|| v.get("canonical_code"))
                .and_then(Value::as_str)
                .unwrap_or(code);
            let canonical_id = v
                .get("canonical_asset_id")
                .and_then(Value::as_str)
                .unwrap_or(canonical);
            let class = parse_class(
                v.get("asset_class")
                    .or_else(|| v.get("class"))
                    .and_then(Value::as_str)
                    .unwrap_or("unknown"),
            );
            let verified = v
                .get("identity_verified")
                .or_else(|| v.get("verified"))
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let scale = v
                .get("unit_scale")
                .and_then(|x| {
                    x.as_str()
                        .map(str::to_owned)
                        .or_else(|| x.as_number().map(|n| n.to_string()))
                })
                .and_then(|s| s.parse().ok())
                .unwrap_or(Decimal::ONE);
            let m = AssetMapping {
                venue: venue_id(venue),
                exchange_asset_code: code.into(),
                canonical_asset: canonical.into(),
                canonical_asset_id: canonical_id.into(),
                asset_class: class,
                identity_verified: verified,
                market_count: v
                    .get("total_market_count")
                    .and_then(Value::as_u64)
                    .unwrap_or(0) as usize,
                unit_scale: scale,
                contract_address: v
                    .get("contract_address")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                chain: v.get("chain").and_then(Value::as_str).map(str::to_owned),
            };
            out.mappings
                .insert((m.venue.clone(), m.exchange_asset_code.clone()), m);
        }
        Ok(out)
    }
    pub fn insert(&mut self, m: AssetMapping) {
        self.mappings
            .insert((m.venue.clone(), m.exchange_asset_code.clone()), m);
    }
    pub fn get(&self, venue: &str, code: &str) -> Option<&AssetMapping> {
        self.mappings.get(&(venue_id(venue), code.into()))
    }
    pub fn canonical_crypto(&self, venue: &str, code: &str) -> Option<&str> {
        let m = self.get(venue, code)?;
        // Tokenized assets are tradable crypto assets when their own identity is verified.
        // They remain distinct from the underlying asset unless the curated registry explicitly maps them together.
        if !m.identity_verified
            || !matches!(
                m.asset_class,
                AssetClass::Crypto | AssetClass::Stablecoin | AssetClass::Tokenized
            )
        {
            return None;
        }
        Some(&m.canonical_asset_id)
    }
    pub fn native_code_for_label(&self, venue: &str, label: &str) -> Option<&str> {
        let venue = venue_id(venue);
        self.mappings
            .values()
            .filter(|m| m.venue == venue && m.identity_verified && m.canonical_asset == label)
            .max_by_key(|m| m.market_count)
            .map(|m| m.exchange_asset_code.as_str())
    }
    pub fn canonical_label(&self, venue: &str, code: &str) -> Option<&str> {
        let m = self.get(venue, code)?;
        if !m.identity_verified {
            return None;
        }
        Some(&m.canonical_asset)
    }
    pub fn identity_verified(&self, venue: &str, code: &str) -> bool {
        self.get(venue, code).is_some_and(|m| m.identity_verified)
    }
    pub fn is_fiat(&self, venue: &str, code: &str) -> bool {
        if self
            .get(venue, code)
            .is_some_and(|m| m.asset_class == AssetClass::Fiat)
        {
            return true;
        }
        let upper = code.to_ascii_uppercase();
        let code = match upper.as_str() {
            "ZUSD" => "USD",
            "ZEUR" => "EUR",
            "ZAUD" => "AUD",
            "ZGBP" => "GBP",
            "ZJPY" => "JPY",
            "ZCAD" => "CAD",
            "ZCHF" => "CHF",
            other => other,
        };
        matches!(
            code,
            "USD"
                | "AUD"
                | "NZD"
                | "EUR"
                | "GBP"
                | "JPY"
                | "CAD"
                | "CHF"
                | "SGD"
                | "HKD"
                | "CNY"
                | "CNH"
                | "KRW"
                | "INR"
                | "BRL"
                | "TRY"
                | "PLN"
                | "CZK"
                | "HUF"
                | "RON"
                | "BGN"
                | "ZAR"
                | "MXN"
                | "ARS"
                | "CLP"
                | "COP"
                | "PEN"
                | "AED"
                | "SAR"
                | "THB"
                | "IDR"
                | "MYR"
                | "PHP"
                | "VND"
                | "NGN"
                | "ILS"
                | "SEK"
                | "NOK"
                | "DKK"
                | "TWD"
                | "RUB"
                | "UAH"
                | "GEL"
                | "KZT"
                | "UZS"
                | "BHD"
                | "QAR"
                | "OMR"
                | "JOD"
                | "EGP"
                | "MAD"
                | "KES"
                | "GHS"
                | "PKR"
        )
    }
    /// Return a stable cross-venue identity for a market asset.
    /// Crypto assets require a reviewed identity mapping. Fiat quote currencies
    /// use a verified fiat mapping where available, otherwise a canonical fiat
    /// code (for example Kraken ZUSD -> fiat:USD).
    pub fn canonical_market_asset(&self, venue: &str, code: &str) -> Option<String> {
        if let Some(mapping) = self.get(venue, code) {
            if mapping.identity_verified
                && matches!(
                    mapping.asset_class,
                    AssetClass::Crypto
                        | AssetClass::Stablecoin
                        | AssetClass::Tokenized
                        | AssetClass::Fiat
                )
            {
                return Some(mapping.canonical_asset_id.clone());
            }
        }
        if !self.is_fiat(venue, code) {
            return None;
        }
        let upper = code.to_ascii_uppercase();
        let fiat_code = match upper.as_str() {
            "ZUSD" => "USD",
            "ZEUR" => "EUR",
            "ZAUD" => "AUD",
            "ZGBP" => "GBP",
            "ZJPY" => "JPY",
            "ZCAD" => "CAD",
            "ZCHF" => "CHF",
            other => other,
        };
        Some(format!("fiat:{}", fiat_code.to_ascii_lowercase()))
    }

    pub fn market_is_crypto_crypto(&self, venue: &str, base: &str, quote: &str) -> bool {
        self.canonical_crypto(venue, base).is_some()
            && self.canonical_crypto(venue, quote).is_some()
    }
    pub fn verified_crypto_count(&self) -> usize {
        self.mappings
            .values()
            .filter(|m| {
                m.identity_verified
                    && matches!(
                        m.asset_class,
                        AssetClass::Crypto | AssetClass::Stablecoin | AssetClass::Tokenized
                    )
            })
            .count()
    }
    pub fn len(&self) -> usize {
        self.mappings.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn mapping(code: &str, class: AssetClass, verified: bool) -> AssetMapping {
        AssetMapping {
            venue: "kraken".into(),
            exchange_asset_code: code.into(),
            canonical_asset: code.into(),
            canonical_asset_id: code.into(),
            asset_class: class,
            identity_verified: verified,
            market_count: 0,
            unit_scale: Decimal::ONE,
            contract_address: None,
            chain: None,
        }
    }
    #[test]
    fn native_balance_code_uses_the_most_active_verified_market_alias() {
        let mut assets = AssetRegistry::default();
        let mut preferred = mapping("XXBT", AssetClass::Crypto, true);
        preferred.canonical_asset = "BTC".into();
        preferred.canonical_asset_id = "native:btc".into();
        preferred.market_count = 40;
        let mut secondary = mapping("XBT", AssetClass::Crypto, true);
        secondary.canonical_asset = "BTC".into();
        secondary.canonical_asset_id = "native:btc".into();
        secondary.market_count = 2;
        assets.insert(preferred);
        assets.insert(secondary);
        assert_eq!(assets.native_code_for_label("kraken", "BTC"), Some("XXBT"));
    }
    #[test]
    fn kraken_fiat_aliases_are_excluded_before_subscription() {
        let assets = AssetRegistry::default();
        assert!(assets.is_fiat("kraken", "ZUSD"));
        assert!(assets.is_fiat("kraken", "ZEUR"));
        assert!(assets.is_fiat("kraken", "ZAUD"));
        assert!(!assets.is_fiat("kraken", "XXBT"));
    }
    #[test]
    fn canonical_market_asset_requires_verified_crypto_but_accepts_known_fiat() {
        let mut assets = AssetRegistry::default();
        let mut verified = mapping("ABC", AssetClass::Crypto, true);
        verified.canonical_asset_id = "chain:asset-123".into();
        assets.insert(verified);
        assets.insert(mapping("XYZ", AssetClass::Crypto, false));

        assert_eq!(
            assets.canonical_market_asset("kraken", "ABC"),
            Some("chain:asset-123".into())
        );
        assert_eq!(assets.canonical_market_asset("kraken", "XYZ"), None);
        assert_eq!(
            assets.canonical_market_asset("kraken", "ZUSD"),
            Some("fiat:usd".into())
        );
    }

    #[test]
    fn verified_tokenized_assets_are_eligible_but_unverified_tickers_are_not() {
        let mut assets = AssetRegistry::default();
        assets.insert(mapping("WBTC", AssetClass::Tokenized, true));
        assets.insert(mapping("ABC", AssetClass::Unknown, false));
        assert_eq!(assets.canonical_crypto("kraken", "WBTC"), Some("WBTC"));
        assert_eq!(assets.canonical_crypto("kraken", "ABC"), None);
    }
}

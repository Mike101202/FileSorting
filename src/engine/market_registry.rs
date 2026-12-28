use super::{assets::AssetRegistry, discovery::PairKey, execution::MarketRules, MarketKey};
use anyhow::{Context, Result};
use rust_decimal::Decimal;
use serde_json::Value;
use std::{
    collections::BTreeMap,
    fs::File,
    io::{BufRead, BufReader},
    path::Path,
};

#[derive(Clone, Debug)]
pub struct MarketRecord {
    pub venue: String,
    pub native_symbol: String,
    pub base: String,
    pub quote: String,
    pub spot: bool,
    pub tradable: bool,
    pub status: String,
    pub rules: MarketRules,
}
#[derive(Clone, Debug)]
pub struct MarketSubscription {
    pub ccxt_symbol: String,
    pub market: MarketKey,
}

#[derive(Clone, Debug)]
pub struct TickerSubscription {
    pub ccxt_symbol: String,
    pub market: MarketKey,
    /// Canonical identities, not exchange tickers, are used for cross-venue joins.
    pub pair: PairKey,
}
#[derive(Clone, Debug, Default)]
pub struct MarketRegistry {
    markets: BTreeMap<(String, String), MarketRecord>,
}
fn find<'a>(v: &'a Value, keys: &[&str]) -> Option<&'a Value> {
    if let Some(o) = v.as_object() {
        for k in keys {
            if let Some(x) = o.get(*k) {
                if !x.is_null() {
                    return Some(x);
                }
            }
        }
        for x in o.values() {
            if let Some(y) = find(x, keys) {
                return Some(y);
            }
        }
    }
    if let Some(a) = v.as_array() {
        for x in a {
            if let Some(y) = find(x, keys) {
                return Some(y);
            }
        }
    }
    None
}
fn s(v: &Value, keys: &[&str]) -> String {
    find(v, keys)
        .and_then(|x| {
            x.as_str()
                .map(str::to_owned)
                .or_else(|| x.as_bool().map(|b| b.to_string()))
        })
        .unwrap_or_default()
}
fn d(v: &Value, keys: &[&str]) -> Option<Decimal> {
    find(v, keys)
        .and_then(|x| {
            x.as_str()
                .map(str::to_owned)
                .or_else(|| x.as_number().map(|n| n.to_string()))
        })
        .and_then(|x| x.parse().ok())
}
fn ccxt_asset(code: &str) -> String {
    match code {
        "XBT" | "XXBT" => "BTC".into(),
        "XETH" => "ETH".into(),
        "XXRP" => "XRP".into(),
        "XDG" | "XXDG" => "DOGE".into(),
        "XLTC" => "LTC".into(),
        "XXLM" => "XLM".into(),
        "XXMR" => "XMR".into(),
        "XETC" => "ETC".into(),
        "XREP" => "REP".into(),
        "XTZ" | "XXTZ" => "XTZ".into(),
        "XEOS" => "EOS".into(),
        "XDOT" => "DOT".into(),
        "XADA" => "ADA".into(),
        "XSOL" => "SOL".into(),
        "XTRX" => "TRX".into(),
        "XATOM" => "ATOM".into(),
        "XAVAX" => "AVAX".into(),
        "ZEUR" => "EUR".into(),
        "ZUSD" => "USD".into(),
        "ZAUD" => "AUD".into(),
        "ZGBP" => "GBP".into(),
        "ZJPY" => "JPY".into(),
        "ZCAD" => "CAD".into(),
        _ => code.into(),
    }
}
fn venue(v: &str) -> String {
    match v.to_ascii_lowercase().as_str() {
        "btc markets" | "btcmarkets" => "btcmarkets".into(),
        "gate.io" | "gateio" => "gate".into(),
        "crypto.com" | "cryptocom" => "cryptocom".into(),
        "coinbase exchange" | "coinbase" => "coinbase".into(),
        x => x.replace(' ', "").replace('.', ""),
    }
}
fn correct_native_market_orientation(
    exchange: &str,
    native_symbol: &str,
    base: String,
    quote: String,
) -> (String, String) {
    // Gate's spot market ID is the explicit BASE_QUOTE pair. Some normalized
    // catalogue rows have been observed with base/quote metadata reversed;
    // align those fields to the exchange-native ID before interpreting prices.
    if venue(exchange) == "gate" {
        if let Some((symbol_base, symbol_quote)) = native_symbol.split_once('_') {
            if symbol_base.eq_ignore_ascii_case(&quote)
                && symbol_quote.eq_ignore_ascii_case(&base)
            {
                return (quote, base);
            }
        }
    }
    (base, quote)
}

fn is_spot(v: &Value) -> bool {
    let t = s(
        v,
        &[
            "market_type",
            "type",
            "inst_type",
            "instType",
            "product_type",
            "category",
        ],
    )
    .to_ascii_lowercase();
    if t.is_empty() {
        return find(v, &["spot"]).and_then(Value::as_bool).unwrap_or(false);
    }
    t == "spot" || t == "ccy_pair" || t == "spot trading" || t == "spot_market"
}
fn is_tradable(v: &Value) -> (bool, String) {
    let explicit = find(
        v,
        &[
            "tradable",
            "is_tradable",
            "isTradingAllowed",
            "isSpotTradingAllowed",
        ],
    )
    .and_then(Value::as_bool);
    if explicit == Some(false) {
        return (false, "explicit_false".into());
    }
    let status = s(
        v,
        &[
            "status",
            "state",
            "trading_status",
            "trade_status",
            "trading",
        ],
    );
    let st = status.to_ascii_lowercase();
    let ok = if !st.is_empty() {
        matches!(
            st.as_str(),
            "trading" | "enabled" | "online" | "live" | "tradable" | "active"
        )
    } else {
        explicit
            .or_else(|| find(v, &["enabled", "enableTrading"]).and_then(Value::as_bool))
            .unwrap_or(false)
    };
    (ok, status)
}
impl MarketRegistry {
    pub fn load_jsonl(path: impl AsRef<Path>) -> Result<Self> {
        let f = File::open(path.as_ref())
            .with_context(|| format!("open market registry {}", path.as_ref().display()))?;
        let mut out = Self::default();
        for (i, line) in BufReader::new(f).lines().enumerate() {
            let line = line?;
            if line.trim().is_empty() {
                continue;
            }
            let v: Value = serde_json::from_str(&line)
                .with_context(|| format!("market registry line {}", i + 1))?;
            let ex = s(&v, &["exchange", "venue"]);
            let symbol = s(
                &v,
                &[
                    "native_symbol",
                    "exchange_symbol",
                    "symbol",
                    "market_id",
                    "marketId",
                    "id",
                ],
            );
            let base = s(
                &v,
                &[
                    "base",
                    "base_asset",
                    "base_asset_code",
                    "baseAsset",
                    "baseCoin",
                    "base_coin",
                    "base_currency",
                ],
            );
            let quote = s(
                &v,
                &[
                    "quote",
                    "quote_asset",
                    "quote_asset_code",
                    "quoteAsset",
                    "quoteCoin",
                    "quote_coin",
                    "quote_currency",
                ],
            );
            let (base, quote) = correct_native_market_orientation(&ex, &symbol, base, quote);
            if ex.is_empty() || symbol.is_empty() || base.is_empty() || quote.is_empty() {
                continue;
            }
            let (tradable, status) = is_tradable(&v);
            let rules = MarketRules {
                amount_step: d(
                    &v,
                    &[
                        "amount_step",
                        "stepSize",
                        "base_increment",
                        "baseIncrement",
                        "qty_tick_size",
                        "qtyStep",
                    ],
                ),
                price_tick: d(
                    &v,
                    &[
                        "price_tick",
                        "tickSize",
                        "price_increment",
                        "priceIncrement",
                        "tick_size",
                        "price_tick_size",
                    ],
                ),
                min_amount: d(
                    &v,
                    &[
                        "min_amount",
                        "minQty",
                        "base_min_size",
                        "baseMinSize",
                        "minOrderQty",
                        "ordermin",
                        "minSz",
                        "minOrderAmount",
                    ],
                ),
                min_cost: d(
                    &v,
                    &[
                        "min_cost",
                        "minNotional",
                        "minFunds",
                        "quote_min_size",
                        "minOrderAmt",
                        "costmin",
                        "min_quote_amount",
                        "min_order_value",
                    ],
                ),
                max_amount: d(
                    &v,
                    &[
                        "max_amount",
                        "maxQty",
                        "base_max_size",
                        "baseMaxSize",
                        "maxOrderQty",
                        "maxSz",
                    ],
                ),
                max_cost: d(
                    &v,
                    &[
                        "max_cost",
                        "maxNotional",
                        "maxFunds",
                        "quote_max_size",
                        "maxOrderAmt",
                        "max_quote_amount",
                    ],
                ),
            };
            let rec = MarketRecord {
                venue: venue(&ex),
                native_symbol: symbol.clone(),
                base,
                quote,
                spot: is_spot(&v),
                tradable,
                status,
                rules,
            };
            out.markets.insert((rec.venue.clone(), symbol), rec);
        }
        Ok(out)
    }
    pub fn get(&self, venue: &str, symbol: &str) -> Option<&MarketRecord> {
        self.markets.get(&(venue.into(), symbol.into()))
    }
    pub fn find_by_assets(
        &self,
        venue_name: &str,
        base: &str,
        quote: &str,
    ) -> Option<&MarketRecord> {
        let venue_id = venue(venue_name);
        self.markets.values().find(|m| {
            m.venue == venue_id
                && m.spot
                && m.tradable
                && ccxt_asset(&m.base).eq_ignore_ascii_case(base)
                && ccxt_asset(&m.quote).eq_ignore_ascii_case(quote)
        })
    }
    pub fn eligible(&self, venue: &str, symbol: &str) -> bool {
        self.get(venue, symbol)
            .map(|m| m.spot && m.tradable)
            .unwrap_or(false)
    }
    pub fn rules_map(&self) -> BTreeMap<(String, String), MarketRules> {
        self.markets
            .iter()
            .filter(|(_, m)| m.spot && m.tradable)
            .map(|(k, m)| (k.clone(), m.rules.clone()))
            .collect()
    }
    pub fn subscriptions_for_venue(
        &self,
        venue_id: &str,
        assets: &AssetRegistry,
    ) -> Vec<MarketSubscription> {
        self.markets
            .values()
            .filter(|m| {
                m.venue == venue_id
                    && m.spot
                    && m.tradable
                    // Fiat is valid as a quote currency (USD, EUR, AUD, etc.).
                    // Only fiat base assets are excluded from crypto spot feeds.
                    && !assets.is_fiat(&m.venue, &m.base)
            })
            .map(|m| {
                let base = ccxt_asset(&m.base);
                let quote = ccxt_asset(&m.quote);
                MarketSubscription {
                    ccxt_symbol: format!("{base}/{quote}"),
                    market: MarketKey {
                        venue: m.venue.clone(),
                        native_symbol: m.native_symbol.clone(),
                        base: m.base.clone(),
                        quote: m.quote.clone(),
                    },
                }
            })
            .collect()
    }
    /// Ticker discovery includes fiat-quoted spot markets, but only when
    /// the base asset has a verified crypto identity and the quote asset has
    /// a verified crypto/stablecoin identity or a recognised fiat identity.
    /// Canonical IDs prevent unrelated assets with the same ticker from joining.
    pub fn ticker_subscriptions_for_venue(
        &self,
        venue_id: &str,
        assets: &AssetRegistry,
    ) -> Vec<TickerSubscription> {
        self.markets
            .values()
            .filter_map(|m| {
                if m.venue != venue_id || !m.spot || !m.tradable {
                    return None;
                }
                let base_identity = assets.canonical_crypto(&m.venue, &m.base)?.to_owned();
                let quote_identity = assets.canonical_market_asset(&m.venue, &m.quote)?;
                let base = ccxt_asset(&m.base);
                let quote = ccxt_asset(&m.quote);
                Some(TickerSubscription {
                    ccxt_symbol: format!("{base}/{quote}"),
                    market: MarketKey {
                        venue: m.venue.clone(),
                        native_symbol: m.native_symbol.clone(),
                        base: m.base.clone(),
                        quote: m.quote.clone(),
                    },
                    pair: PairKey {
                        base: base_identity,
                        quote: quote_identity,
                    },
                })
            })
            .collect()
    }
    /// Keep spot markets involving at least one selected target asset.
    /// The other side may be any verified crypto, stablecoin, tokenized asset,
    /// or fiat quote. Native symbols and native asset codes remain unchanged.
    pub fn filtered_for_selected_coins(
        &self,
        assets: &AssetRegistry,
        selected: &std::collections::BTreeSet<String>,
    ) -> Self {
        if selected.is_empty() {
            return self.clone();
        }
        let markets = self.markets.iter().filter_map(|(key, market)| {
            if !market.spot || !market.tradable {
                return None;
            }
            let base = assets.canonical_market_asset(&market.venue, &market.base)?;
            let quote = assets.canonical_market_asset(&market.venue, &market.quote)?;
            if base == quote || (!selected.contains(&base) && !selected.contains(&quote)) {
                return None;
            }
            Some((key.clone(), market.clone()))
        }).collect();
        Self { markets }
    }

    pub fn len(&self) -> usize {
        self.markets.len()
    }
    /// Number of distinct native base/quote asset codes represented by the catalogue.
    pub fn unique_asset_count(&self) -> usize {
        self.markets.values()
            .flat_map(|market| [market.base.as_str(), market.quote.as_str()])
            .collect::<std::collections::BTreeSet<_>>()
            .len()
    }
}

#[cfg(test)]
mod alias_tests {
    use super::ccxt_asset;

    #[test]
    fn gate_native_symbol_corrects_reversed_normalized_base_quote_metadata() {
        let (base, quote) = super::correct_native_market_orientation(
            "gate", "ADA_USDT", "USDT".into(), "ADA".into(),
        );
        assert_eq!(base, "ADA");
        assert_eq!(quote, "USDT");
    }

    #[test]
    fn gate_native_symbol_preserves_correct_market_orientation() {
        let (base, quote) = super::correct_native_market_orientation(
            "gate.io", "ADA_USDT", "ADA".into(), "USDT".into(),
        );
        assert_eq!(base, "ADA");
        assert_eq!(quote, "USDT");
    }

    #[test]
    fn selected_coin_filter_keeps_both_orientations_and_native_symbols() {
        use super::{MarketRecord, MarketRegistry};
        use crate::engine::assets::{AssetClass, AssetMapping, AssetRegistry};
        use crate::engine::execution::MarketRules;
        use rust_decimal::Decimal;
        use std::collections::{BTreeMap, BTreeSet};

        let mut assets = AssetRegistry::default();
        for (venue, code, label, id, class) in [
            ("venue_a", "BTC", "Bitcoin", "asset:btc", AssetClass::Crypto),
            ("venue_a", "ETH", "Ether", "asset:eth", AssetClass::Crypto),
            ("venue_a", "USDT", "Tether", "asset:usdt", AssetClass::Stablecoin),
        ] {
            assets.insert(AssetMapping {
                venue: venue.into(), exchange_asset_code: code.into(), canonical_asset: label.into(),
                canonical_asset_id: id.into(), asset_class: class, identity_verified: true,
                market_count: 1, unit_scale: Decimal::ONE, contract_address: None, chain: None,
            });
        }
        let record = |symbol: &str, base: &str, quote: &str| MarketRecord {
            venue: "venue_a".into(), native_symbol: symbol.into(), base: base.into(), quote: quote.into(),
            spot: true, tradable: true, status: "active".into(), rules: MarketRules::default(),
        };
        let markets = MarketRegistry { markets: BTreeMap::from([
            (("venue_a".into(), "BTCETH".into()), record("BTCETH", "BTC", "ETH")),
            (("venue_a".into(), "ETHBTC".into()), record("ETHBTC", "ETH", "BTC")),
            (("venue_a".into(), "BTCUSDT".into()), record("BTCUSDT", "BTC", "USDT")),
        ])};
        let selected = BTreeSet::from(["asset:btc".to_string(), "asset:eth".to_string()]);
        let filtered = markets.filtered_for_selected_coins(&assets, &selected);
        assert_eq!(filtered.len(), 3);
        assert!(filtered.get("venue_a", "BTCETH").is_some());
        assert!(filtered.get("venue_a", "ETHBTC").is_some());
        assert!(filtered.get("venue_a", "BTCUSDT").is_some());
    }

    #[test]
    fn kraken_legacy_aliases_are_explicit_and_unknown_prefixes_are_not_stripped() {
        assert_eq!(ccxt_asset("XXBT"), "BTC");
        assert_eq!(ccxt_asset("XXRP"), "XRP");
        assert_eq!(ccxt_asset("XDG"), "DOGE");
        assert_eq!(ccxt_asset("XXDG"), "DOGE");
        assert_eq!(ccxt_asset("ZUSD"), "USD");
        assert_eq!(ccxt_asset("XUNKNOWN"), "XUNKNOWN");
    }
}

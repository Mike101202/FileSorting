use crate::engine::{
    assets::AssetRegistry,
    execution::{simulate, Conversion, MarketRules, Side},
    fees::FeePolicy,
    treasury::Treasury,
    Book,
};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DirectOpportunity {
    pub base: String,
    pub quote: String,
    pub buy_venue: String,
    pub sell_venue: String,
    pub base_quantity: Decimal,
    pub quote_cost: Decimal,
    pub quote_proceeds: Decimal,
    pub profit: Decimal,
    pub net_return_pct: Decimal,
    pub buy: Conversion,
    pub sell: Conversion,
}
pub fn scan_direct(
    books: &[Book],
    fees: &BTreeMap<(String, String), FeePolicy>,
    rules: &BTreeMap<(String, String), MarketRules>,
    assets: &AssetRegistry,
    treasury: &Treasury,
    max_age_ms: i64,
    now_ms: i64,
    min_return_pct: Decimal,
) -> Vec<DirectOpportunity> {
    let mut out = Vec::new();
    for buy_book in books {
        if buy_book.validate(max_age_ms, now_ms).is_err() {
            continue;
        }
        let (Some(base_id), Some(quote_id)) = (
            assets.canonical_crypto(&buy_book.market.venue, &buy_book.market.base),
            assets.canonical_crypto(&buy_book.market.venue, &buy_book.market.quote),
        ) else {
            continue;
        };
        let Some(buy_fee) = fees.get(&(
            buy_book.market.venue.clone(),
            buy_book.market.native_symbol.clone(),
        )) else {
            continue;
        };
        let quote_budget = treasury.available(&buy_book.market.venue, &buy_book.market.quote);
        if quote_budget <= Decimal::ZERO {
            continue;
        }
        let buy_rule = rules
            .get(&(
                buy_book.market.venue.clone(),
                buy_book.market.native_symbol.clone(),
            ))
            .cloned()
            .unwrap_or_default();
        let Ok(buy_full) = simulate(
            buy_book,
            Side::BuyBase,
            quote_budget,
            buy_fee,
            &buy_rule,
            max_age_ms,
            now_ms,
        ) else {
            continue;
        };
        for sell_book in books
            .iter()
            .filter(|b| b.market.venue != buy_book.market.venue)
        {
            if sell_book.validate(max_age_ms, now_ms).is_err() {
                continue;
            }
            let (Some(sell_base_id), Some(sell_quote_id)) = (
                assets.canonical_crypto(&sell_book.market.venue, &sell_book.market.base),
                assets.canonical_crypto(&sell_book.market.venue, &sell_book.market.quote),
            ) else {
                continue;
            };
            if base_id != sell_base_id || quote_id != sell_quote_id {
                continue;
            }
            let Some(sell_fee) = fees.get(&(
                sell_book.market.venue.clone(),
                sell_book.market.native_symbol.clone(),
            )) else {
                continue;
            };
            let buy_base_scale = assets
                .get(&buy_book.market.venue, &buy_book.market.base)
                .map(|m| m.unit_scale)
                .unwrap_or(Decimal::ONE);
            let sell_base_scale = assets
                .get(&sell_book.market.venue, &sell_book.market.base)
                .map(|m| m.unit_scale)
                .unwrap_or(Decimal::ONE);
            let buy_quote_scale = assets
                .get(&buy_book.market.venue, &buy_book.market.quote)
                .map(|m| m.unit_scale)
                .unwrap_or(Decimal::ONE);
            let sell_quote_scale = assets
                .get(&sell_book.market.venue, &sell_book.market.quote)
                .map(|m| m.unit_scale)
                .unwrap_or(Decimal::ONE);
            let base_available =
                treasury.available(&sell_book.market.venue, &sell_book.market.base);
            let target_native =
                (buy_full.output_amount * buy_base_scale / sell_base_scale).min(base_available);
            if target_native <= Decimal::ZERO {
                continue;
            }
            let target_buy_native = target_native * sell_base_scale / buy_base_scale;
            let budget = if target_buy_native < buy_full.output_amount {
                buy_full.input_amount * target_buy_native / buy_full.output_amount
            } else {
                buy_full.input_amount
            };
            let Ok(buy) = simulate(
                buy_book,
                Side::BuyBase,
                budget,
                buy_fee,
                &buy_rule,
                max_age_ms,
                now_ms,
            ) else {
                continue;
            };
            let bought_canonical = buy.output_amount * buy_base_scale;
            let sell_qty = (bought_canonical / sell_base_scale).min(base_available);
            let sell_rule = rules
                .get(&(
                    sell_book.market.venue.clone(),
                    sell_book.market.native_symbol.clone(),
                ))
                .cloned()
                .unwrap_or_default();
            let Ok(sell) = simulate(
                sell_book,
                Side::SellBase,
                sell_qty,
                sell_fee,
                &sell_rule,
                max_age_ms,
                now_ms,
            ) else {
                continue;
            };
            let cost = buy.input_amount * buy_quote_scale;
            let proceeds = sell.output_amount * sell_quote_scale;
            if cost <= Decimal::ZERO {
                continue;
            }
            let profit = proceeds - cost;
            let pct = profit / cost * Decimal::from(100);
            if pct >= min_return_pct {
                out.push(DirectOpportunity {
                    base: base_id.into(),
                    quote: quote_id.into(),
                    buy_venue: buy_book.market.venue.clone(),
                    sell_venue: sell_book.market.venue.clone(),
                    base_quantity: sell.filled_base * sell_base_scale,
                    quote_cost: cost,
                    quote_proceeds: proceeds,
                    profit,
                    net_return_pct: pct,
                    buy,
                    sell,
                });
            }
        }
    }
    out.sort_by(|a, b| b.net_return_pct.cmp(&a.net_return_pct));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::{
        assets::{AssetClass, AssetMapping},
        fees::FeePolicy,
        treasury::Balance,
        BookHealth, Level, MarketKey,
    };
    fn d(v: &str) -> Decimal {
        v.parse().unwrap()
    }
    fn mapping(venue: &str, code: &str, class: AssetClass) -> AssetMapping {
        AssetMapping {
            venue: venue.into(),
            exchange_asset_code: code.into(),
            canonical_asset: code.into(),
            canonical_asset_id: code.into(),
            market_count: 1,
            asset_class: class,
            identity_verified: true,
            unit_scale: Decimal::ONE,
            contract_address: None,
            chain: None,
        }
    }
    fn book(venue: &str, bid: &str, ask: &str) -> Book {
        Book {
            market: MarketKey {
                venue: venue.into(),
                native_symbol: "BTC/USDT".into(),
                base: "BTC".into(),
                quote: "USDT".into(),
            },
            bids: vec![Level {
                price: d(bid),
                amount: d("10"),
            }],
            asks: vec![Level {
                price: d(ask),
                amount: d("10"),
            }],
            received_at_ms: 10_000,
            sequence: Some(1),
            health: BookHealth::Online,
        }
    }
    fn fee() -> FeePolicy {
        FeePolicy {
            rate: d("0.001"),
            fee_currency: "output".into(),
            rounding_increment: None,
            minimum_fee: None,
            third_token: None,
            third_token_per_quote: None,
            available_fee_token: None,
            confidence: "verified".into(),
            verified: true,
        }
    }
    fn fixture() -> (
        Vec<Book>,
        BTreeMap<(String, String), FeePolicy>,
        BTreeMap<(String, String), MarketRules>,
        AssetRegistry,
        Treasury,
    ) {
        let books = vec![book("buy", "99", "100"), book("sell", "105", "106")];
        let mut fees = BTreeMap::new();
        fees.insert(("buy".into(), "BTC/USDT".into()), fee());
        fees.insert(("sell".into(), "BTC/USDT".into()), fee());
        let mut assets = AssetRegistry::default();
        for venue in ["buy", "sell"] {
            assets.insert(mapping(venue, "BTC", AssetClass::Crypto));
            assets.insert(mapping(venue, "USDT", AssetClass::Stablecoin));
        }
        let mut treasury = Treasury::default();
        treasury.balances.insert(
            "buy|USDT".into(),
            Balance {
                total: d("1000"),
                available: d("1000"),
                reserved: Decimal::ZERO,
                in_flight: Decimal::ZERO,
                updated_at_ms: 10_000,
            },
        );
        treasury.balances.insert(
            "sell|BTC".into(),
            Balance {
                total: d("10"),
                available: d("10"),
                reserved: Decimal::ZERO,
                in_flight: Decimal::ZERO,
                updated_at_ms: 10_000,
            },
        );
        (books, fees, BTreeMap::new(), assets, treasury)
    }
    #[test]
    fn direct_scan_requires_verified_identity_and_prepositioned_inventory() {
        let (books, fees, rules, assets, treasury) = fixture();
        let found = scan_direct(
            &books,
            &fees,
            &rules,
            &assets,
            &treasury,
            2_000,
            10_000,
            d("0"),
        );
        assert_eq!(found.len(), 1);
        assert!(found[0].profit > d("0"));
        let mut no_sell_inventory = treasury.clone();
        no_sell_inventory
            .balances
            .get_mut("sell|BTC")
            .unwrap()
            .available = Decimal::ZERO;
        assert!(scan_direct(
            &books,
            &fees,
            &rules,
            &assets,
            &no_sell_inventory,
            2_000,
            10_000,
            d("0")
        )
        .is_empty());
        let mut unverified = assets.clone();
        let mut btc = unverified.get("buy", "BTC").unwrap().clone();
        btc.identity_verified = false;
        unverified.insert(btc);
        assert!(scan_direct(
            &books,
            &fees,
            &rules,
            &unverified,
            &treasury,
            2_000,
            10_000,
            d("0")
        )
        .is_empty());
    }
    #[test]
    fn direct_scan_rejects_stale_books_but_keeps_estimated_fee_research_candidates() {
        let (mut books, mut fees, rules, assets, treasury) = fixture();
        books[0].received_at_ms = 1;
        assert!(scan_direct(
            &books,
            &fees,
            &rules,
            &assets,
            &treasury,
            2_000,
            10_000,
            d("0")
        )
        .is_empty());
        books[0].received_at_ms = 10_000;
        fees.get_mut(&("sell".into(), "BTC/USDT".into()))
            .unwrap()
            .verified = false;
        let research = scan_direct(
            &books,
            &fees,
            &rules,
            &assets,
            &treasury,
            2_000,
            10_000,
            d("0"),
        );
        assert_eq!(
            research.len(),
            1,
            "estimated fee schedules remain visible in research mode"
        );
        assert!(
            !fees
                .get(&("sell".into(), "BTC/USDT".into()))
                .unwrap()
                .verified,
            "the separate paper risk gate must not treat this fee as verified"
        );
    }
}

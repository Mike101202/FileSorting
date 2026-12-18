use crate::engine::{
    assets::AssetRegistry,
    execution::{simulate, Conversion, MarketRules, Side},
    fees::FeePolicy,
    route_cost::{estimate_base_rebalance_cost, estimate_direct_rebalance_cost, summarize_conversions, RouteCostSummary},
    transfer::TransferRoute,
    treasury::Treasury,
    Book,
};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Select the live books for one canonical asset pair across every venue.
/// Identity is resolved per venue; matching ticker text alone is never sufficient.
pub fn books_for_pair(
    books: &[Book],
    assets: &AssetRegistry,
    base_id: &str,
    quote_id: &str,
) -> Vec<Book> {
    books
        .iter()
        .filter(|book| {
            assets.canonical_crypto(&book.market.venue, &book.market.base)
                == Some(base_id)
                && assets.canonical_crypto(&book.market.venue, &book.market.quote)
                    == Some(quote_id)
        })
        .cloned()
        .collect()
}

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
    #[serde(default)]
    pub base_rebalance_cost_quote: Option<Decimal>,
    #[serde(default)]
    pub base_rebalance_cost_complete: bool,
    /// Trading fees are itemised; false rebalance completeness means the
    /// displayed return is not yet a fully rebalanced portfolio return.
    pub route_cost: RouteCostSummary,
    pub buy: Conversion,
    pub sell: Conversion,
}
/// Analyse an already-selected canonical pair across its venue books.
/// Returns the complete ranked candidate set, not just the single best result,
/// so later route construction can use a lower-ranked candidate when needed.
pub fn scan_pair_direct(
    pair_books: &[Book],
    fees: &BTreeMap<(String, String), FeePolicy>,
    rules: &BTreeMap<(String, String), MarketRules>,
    assets: &AssetRegistry,
    transfers: &[TransferRoute],
    treasury: &Treasury,
    max_age_ms: i64,
    now_ms: i64,
    min_return_pct: Decimal,
) -> Vec<DirectOpportunity> {
    let mut candidates = scan_pair_direct_candidates(
        pair_books, fees, rules, assets, transfers, treasury, max_age_ms, now_ms,
    );
    candidates.retain(|candidate| {
        !candidate.route_cost.rebalance_cost_complete || candidate.net_return_pct >= min_return_pct
    });
    candidates
}

/// Return every executable size candidate for a selected pair, including
/// negative-return legs. The route linker needs those alternatives because a
/// losing intermediate leg can still belong to a profitable complete cycle.
pub fn scan_pair_direct_candidates(
    pair_books: &[Book],
    fees: &BTreeMap<(String, String), FeePolicy>,
    rules: &BTreeMap<(String, String), MarketRules>,
    assets: &AssetRegistry,
    transfers: &[TransferRoute],
    treasury: &Treasury,
    max_age_ms: i64,
    now_ms: i64,
) -> Vec<DirectOpportunity> {
    let mut candidates = scan_direct(
        pair_books, fees, rules, assets, treasury, max_age_ms, now_ms, Decimal::MIN,
    );
    for candidate in &mut candidates {
        let base_scale = assets
            .get(&candidate.buy_venue, &candidate.buy.output_asset)
            .map(|mapping| mapping.unit_scale)
            .unwrap_or(Decimal::ONE);
        let quote_scale = assets
            .get(&candidate.buy_venue, &candidate.buy.input_asset)
            .map(|mapping| mapping.unit_scale)
            .unwrap_or(Decimal::ONE);
        let base_source_available = (treasury.available(
            &candidate.buy_venue,
            &candidate.buy.output_asset,
        ) + candidate.buy.output_amount) * base_scale;
        if let Ok((base_cost, _base_fee)) = estimate_base_rebalance_cost(
            transfers,
            &candidate.buy_venue,
            &candidate.sell_venue,
            &candidate.base,
            candidate.base_quantity,
            base_source_available,
            candidate.buy.vwap,
            base_scale,
            quote_scale,
        ) {
            candidate.base_rebalance_cost_quote = Some(base_cost);
            candidate.base_rebalance_cost_complete = true;
        }
        if let Ok(rebalance_cost) = estimate_direct_rebalance_cost(
            &mut candidate.route_cost,
            transfers,
            &candidate.buy_venue,
            &candidate.sell_venue,
            &candidate.base,
            &candidate.quote,
            candidate.base_quantity,
            base_source_available,
            candidate.quote_cost,
            candidate.quote_proceeds,
            candidate.buy.vwap,
            base_scale,
            quote_scale,
        ) {
            candidate.profit -= rebalance_cost;
            candidate.net_return_pct = candidate.profit / candidate.quote_cost * Decimal::from(100);
        }
    }
    candidates.sort_by(|a, b| {
        b.net_return_pct
            .cmp(&a.net_return_pct)
            .then_with(|| b.profit.cmp(&a.profit))
    });
    candidates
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
    // A fixed, bounded size ladder avoids a combinatorial search while making
    // the inventory-funded scan sensitive to shallow profitable top-of-book
    // liquidity. Cumulative ask-level notionals add exact depth boundaries.
    const FRACTIONS: &[u32] = &[1, 2, 5, 10, 20, 25, 35, 50, 75, 100];

    for buy_book in books {
        if buy_book.validate(max_age_ms, now_ms).is_err() { continue; }
        let (Some(base_id), Some(quote_id)) = (
            assets.canonical_crypto(&buy_book.market.venue, &buy_book.market.base),
            assets.canonical_crypto(&buy_book.market.venue, &buy_book.market.quote),
        ) else { continue; };
        let buy_key = (buy_book.market.venue.clone(), buy_book.market.native_symbol.clone());
        let Some(buy_fee) = fees.get(&buy_key) else { continue; };
        let quote_budget = treasury.available(&buy_book.market.venue, &buy_book.market.quote);
        if quote_budget <= Decimal::ZERO { continue; }
        let buy_rule = rules.get(&buy_key).cloned().unwrap_or_default();
        let Ok(buy_full) = simulate(buy_book, Side::BuyBase, quote_budget, buy_fee,
            &buy_rule, max_age_ms, now_ms) else { continue; };
        if buy_full.input_amount <= Decimal::ZERO || buy_full.output_amount <= Decimal::ZERO { continue; }

        for sell_book in books.iter().filter(|b| b.market.venue != buy_book.market.venue) {
            if sell_book.validate(max_age_ms, now_ms).is_err() { continue; }
            let (Some(sell_base_id), Some(sell_quote_id)) = (
                assets.canonical_crypto(&sell_book.market.venue, &sell_book.market.base),
                assets.canonical_crypto(&sell_book.market.venue, &sell_book.market.quote),
            ) else { continue; };
            if base_id != sell_base_id || quote_id != sell_quote_id { continue; }
            let sell_key = (sell_book.market.venue.clone(), sell_book.market.native_symbol.clone());
            let Some(sell_fee) = fees.get(&sell_key) else { continue; };
            let buy_base_scale = assets.get(&buy_book.market.venue, &buy_book.market.base)
                .map(|m| m.unit_scale).unwrap_or(Decimal::ONE);
            let sell_base_scale = assets.get(&sell_book.market.venue, &sell_book.market.base)
                .map(|m| m.unit_scale).unwrap_or(Decimal::ONE);
            let buy_quote_scale = assets.get(&buy_book.market.venue, &buy_book.market.quote)
                .map(|m| m.unit_scale).unwrap_or(Decimal::ONE);
            let sell_quote_scale = assets.get(&sell_book.market.venue, &sell_book.market.quote)
                .map(|m| m.unit_scale).unwrap_or(Decimal::ONE);
            if buy_base_scale <= Decimal::ZERO || sell_base_scale <= Decimal::ZERO { continue; }
            let base_available = treasury.available(&sell_book.market.venue, &sell_book.market.base);
            if base_available <= Decimal::ZERO { continue; }

            let mut budgets = std::collections::BTreeSet::new();
            for pct in FRACTIONS {
                let candidate = buy_full.input_amount * Decimal::from(*pct) / Decimal::from(100u32);
                if candidate > Decimal::ZERO { budgets.insert(candidate); }
            }
            // Include exact cumulative visible-depth boundaries. This helps the
            // scanner test the point before a worse price level is consumed.
            let mut cumulative = Decimal::ZERO;
            for level in &buy_book.asks {
                cumulative += level.price * level.amount;
                let candidate = cumulative.min(buy_full.input_amount);
                if candidate > Decimal::ZERO { budgets.insert(candidate); }
                if cumulative >= buy_full.input_amount { break; }
            }

            let sell_rule = rules.get(&sell_key).cloned().unwrap_or_default();
            for budget in budgets {
                let Ok(mut buy) = simulate(buy_book, Side::BuyBase, budget, buy_fee,
                    &buy_rule, max_age_ms, now_ms) else { continue; };
                if buy.output_amount <= Decimal::ZERO { continue; }

                // The buy leg may not create more base than is already funded
                // on the sell venue. Scale down and re-simulate so both legs
                // remain executable from pre-positioned inventory.
                let max_buy_native = base_available * sell_base_scale / buy_base_scale;
                if buy.output_amount > max_buy_native {
                    let adjusted_budget = buy.input_amount * max_buy_native / buy.output_amount;
                    let Ok(adjusted) = simulate(buy_book, Side::BuyBase, adjusted_budget,
                        buy_fee, &buy_rule, max_age_ms, now_ms) else { continue; };
                    buy = adjusted;
                }
                // Match both legs to actual executable depth. If the sell book
                // cannot absorb the full buy output, reduce and re-simulate the buy
                // rather than reporting a spread with stranded base inventory.
                let mut matched_sell = None;
                for _ in 0..6 {
                    let sell_qty = (buy.output_amount * buy_base_scale / sell_base_scale)
                        .min(base_available);
                    if sell_qty <= Decimal::ZERO {
                        break;
                    }
                    let Ok(sell) = simulate(
                        sell_book,
                        Side::SellBase,
                        sell_qty,
                        sell_fee,
                        &sell_rule,
                        max_age_ms,
                        now_ms,
                    ) else {
                        break;
                    };
                    let buy_base_canonical = buy.output_amount * buy_base_scale;
                    let sell_base_canonical = sell.input_amount * sell_base_scale;
                    let dust_tolerance = sell_rule.amount_step.unwrap_or(Decimal::ZERO)
                        * sell_base_scale
                        + buy_rule.amount_step.unwrap_or(Decimal::ZERO) * buy_base_scale;
                    if sell.unfilled_input.is_zero()
                        && buy_base_canonical >= sell_base_canonical
                        && buy_base_canonical - sell_base_canonical <= dust_tolerance
                    {
                        matched_sell = Some(sell);
                        break;
                    }
                    if sell.input_amount <= Decimal::ZERO
                        || buy_base_canonical <= Decimal::ZERO
                        || sell_base_canonical >= buy_base_canonical
                    {
                        break;
                    }
                    let adjusted_budget = buy.requested_input
                        * sell_base_canonical
                        / buy_base_canonical;
                    let Ok(adjusted_buy) = simulate(
                        buy_book,
                        Side::BuyBase,
                        adjusted_budget,
                        buy_fee,
                        &buy_rule,
                        max_age_ms,
                        now_ms,
                    ) else {
                        break;
                    };
                    if adjusted_buy.output_amount >= buy.output_amount {
                        break;
                    }
                    buy = adjusted_buy;
                }
                let Some(sell) = matched_sell else {
                    continue;
                };
                let cost = buy.input_amount * buy_quote_scale;
                let proceeds = sell.output_amount * sell_quote_scale;
                if cost <= Decimal::ZERO || sell.filled_base <= Decimal::ZERO { continue; }
                let profit = proceeds - cost;
                let pct = profit / cost * Decimal::from(100);
                if pct >= min_return_pct {
                    let route_cost = summarize_conversions(&[buy.clone(), sell.clone()]);
                    out.push(DirectOpportunity {
                        base: base_id.into(), quote: quote_id.into(),
                        buy_venue: buy_book.market.venue.clone(),
                        sell_venue: sell_book.market.venue.clone(),
                        base_quantity: sell.filled_base * sell_base_scale,
                        quote_cost: cost, quote_proceeds: proceeds, profit,
                        net_return_pct: pct,
                        base_rebalance_cost_quote: None,
                        base_rebalance_cost_complete: false,
                        route_cost, buy, sell,
                    });
                }
            }
        }
    }
    // Deduplicate near-identical candidates generated by overlapping depth
    // boundaries, then rank by absolute profit first and return second.
    out.sort_by(|a, b| b.profit.cmp(&a.profit).then_with(|| b.net_return_pct.cmp(&a.net_return_pct)));
    out.dedup_by(|a, b| a.buy_venue == b.buy_venue && a.sell_venue == b.sell_venue
        && a.base_quantity == b.base_quantity && a.quote_cost == b.quote_cost);
    out.sort_by(|a, b| b.net_return_pct.cmp(&a.net_return_pct).then_with(|| b.profit.cmp(&a.profit)));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;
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
            "buy|BTC".into(),
            Balance {
                total: d("1"),
                available: d("1"),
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
    fn pair_selector_collects_the_same_canonical_pair_across_venues() {
        let (books, _fees, _rules, assets, _treasury) = fixture();
        let selected = books_for_pair(&books, &assets, "BTC", "USDT");
        assert_eq!(selected.len(), 2);
        assert_eq!(
            selected.iter().map(|book| book.market.venue.as_str()).collect::<BTreeSet<_>>(),
            BTreeSet::from(["buy", "sell"])
        );
    }

    #[test]
    fn pair_selector_rejects_unverified_ticker_matches() {
        let (books, _fees, _rules, mut assets, _treasury) = fixture();
        let mut unverified = mapping("sell", "BTC", AssetClass::Crypto);
        unverified.identity_verified = false;
        assets.insert(unverified);
        let selected = books_for_pair(&books, &assets, "BTC", "USDT");
        assert_eq!(selected.len(), 1);
        assert_eq!(selected[0].market.venue, "buy");
    }

    #[test]
    fn pair_scan_returns_ranked_candidates_from_the_selected_pair_only() {
        let (mut books, fees, rules, assets, treasury) = fixture();
        let mut unrelated = book("other", "99", "100");
        unrelated.market.native_symbol = "ETH/USDT".into();
        unrelated.market.base = "ETH".into();
        books.push(unrelated);
        let mut assets = assets;
        assets.insert(mapping("other", "ETH", AssetClass::Crypto));
        assets.insert(mapping("other", "USDT", AssetClass::Stablecoin));
        let pair_books = books_for_pair(&books, &assets, "BTC", "USDT");
        let found = scan_pair_direct(
            &pair_books, &fees, &rules, &assets, &[], &treasury, 2_000, 10_000, d("0")
        );
        assert!(found.len() > 1);
        assert!(found.iter().all(|candidate| candidate.base == "BTC" && candidate.quote == "USDT"));
        assert!(found.windows(2).all(|pair| pair[0].net_return_pct >= pair[1].net_return_pct));
    }

    #[test]
    fn pair_scan_deducts_verified_two_way_rebalance_cost() {
        let (books, fees, rules, assets, treasury) = fixture();
        let transfers = vec![
            TransferRoute {
                source_venue: "buy".into(), destination_venue: "sell".into(),
                asset: "BTC".into(), network: "chain".into(),
                withdrawal_fee: d("0.001"), minimum: d("0.001"), maximum: None,
                estimated_seconds: 60, enabled: true, verified: true,
            },
            TransferRoute {
                source_venue: "sell".into(), destination_venue: "buy".into(),
                asset: "USDT".into(), network: "chain".into(),
                withdrawal_fee: d("0.1"), minimum: d("0.1"), maximum: None,
                estimated_seconds: 60, enabled: true, verified: true,
            },
        ];
        let raw = scan_direct(&books, &fees, &rules, &assets, &treasury, 2_000, 10_000, d("0"));
        let priced = scan_pair_direct(
            &books, &fees, &rules, &assets, &transfers, &treasury, 2_000, 10_000, d("0")
        );
        assert!(!priced.is_empty());
        assert!(priced.iter().all(|candidate| candidate.base_rebalance_cost_complete));
        assert!(priced.iter().all(|candidate| candidate.base_rebalance_cost_quote.is_some()));
        assert!(priced.iter().all(|candidate| candidate.route_cost.rebalance_cost_complete));
        assert!(priced[0].net_return_pct < raw[0].net_return_pct);
        assert_eq!(priced[0].route_cost.transfer_hops, 2);
    }

    #[test]
    fn linked_inventory_cycle_can_include_a_negative_intermediate_leg() {
        let (books, fees, rules, assets, treasury) = fixture();
        let mut first = scan_direct(
            &books, &fees, &rules, &assets, &treasury, 2_000, 10_000, Decimal::MIN,
        ).into_iter().next().unwrap();
        first.buy_venue = "venue-a".into();
        first.sell_venue = "venue-b".into();
        first.quote_cost = d("100");
        first.quote_proceeds = d("98");
        first.profit = d("-2");
        first.net_return_pct = d("-2");
        first.base_rebalance_cost_quote = Some(d("0"));
        first.base_rebalance_cost_complete = true;

        let mut second = first.clone();
        second.buy_venue = "venue-b".into();
        second.sell_venue = "venue-a".into();
        second.quote_cost = d("98");
        second.quote_proceeds = d("113");
        second.profit = d("15");
        second.net_return_pct = d("15.306122448979591836734693877");

        let routes = crate::engine::route::find_linked_inventory_routes(
            &[first, second], 5, d("10"),
        );
        assert!(routes.iter().any(|route| {
            route.start_venue == "venue-a"
                && route.pair_opportunities == 2
                && route.exchange_orders == 4
                && route.input_amount == d("100")
                && route.output_amount == d("113")
                && route.profit == d("13")
        }));
    }

    #[test]
    fn linked_inventory_cycle_supports_five_trade_opportunities() {
        let (books, fees, rules, assets, treasury) = fixture();
        let template = scan_direct(
            &books, &fees, &rules, &assets, &treasury, 2_000, 10_000, Decimal::MIN,
        ).into_iter().next().unwrap();
        let venues = ["A", "B", "C", "D", "E"];
        let mut candidates = Vec::new();
        for index in 0..5 {
            let mut candidate = template.clone();
            candidate.buy_venue = venues[index].into();
            candidate.sell_venue = venues[(index + 1) % venues.len()].into();
            candidate.base = format!("COIN{index}");
            candidate.quote_cost = d("100");
            candidate.quote_proceeds = d("101");
            candidate.profit = d("1");
            candidate.net_return_pct = d("1");
            candidate.base_rebalance_cost_quote = Some(d("0"));
            candidate.base_rebalance_cost_complete = true;
            candidates.push(candidate);
        }
        let routes = crate::engine::route::find_linked_inventory_routes(
            &candidates, 5, d("0"),
        );
        assert!(routes.iter().any(|route| route.pair_opportunities == 5 && route.exchange_orders == 10));
    }

    #[test]
    fn linked_inventory_cycle_rejects_unpriced_rebalancing() {
        let (books, fees, rules, assets, treasury) = fixture();
        let mut first = scan_direct(
            &books, &fees, &rules, &assets, &treasury, 2_000, 10_000, Decimal::MIN,
        ).into_iter().next().unwrap();
        first.buy_venue = "venue-a".into();
        first.sell_venue = "venue-b".into();
        first.profit = d("5");
        let mut second = first.clone();
        second.buy_venue = "venue-b".into();
        second.sell_venue = "venue-a".into();
        let routes = crate::engine::route::find_linked_inventory_routes(
            &[first, second], 5, d("0"),
        );
        assert!(routes.is_empty());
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
        assert!(found.len() > 1, "the size ladder should retain multiple executable candidate sizes");
        assert!(found[0].profit > d("0"));
        assert!(!found[0].route_cost.rebalance_cost_complete);
        assert!(
            !found[0].route_cost.fees_by_asset.is_empty(),
            "direct candidate should retain the simulated trading fees by asset"
        );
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
    fn shallow_sell_depth_reduces_the_buy_leg_instead_of_counting_unmatched_base() {
        let (mut books, fees, rules, assets, treasury) = fixture();
        books[1].bids[0].amount = d("0.25");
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
        assert!(!found.is_empty());
        for opportunity in found {
            assert!(opportunity.base_quantity <= d("0.25"));
            let buy_base = opportunity.buy.output_amount;
            let sell_input = opportunity.sell.input_amount;
            assert!(
                buy_base >= sell_input && buy_base - sell_input <= d("0.000000000001"),
                "buy output {buy_base} must be matched to sell input {sell_input}"
            );
        }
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
        assert!(
            research.len() > 1,
            "estimated fee schedules and multiple candidate sizes remain visible in research mode"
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

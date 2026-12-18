use crate::engine::{assets::AssetRegistry, direct::DirectOpportunity, treasury::Treasury};
use rust_decimal::Decimal;
use std::collections::{BTreeMap, BTreeSet};

/// Profit-sensitive capital sizing for pre-positioned inventory arbitrage.
/// The convex curve assigns small allocations to near-threshold margins and
/// progressively larger allocations to stronger margins, subject to a cap.
#[derive(Clone, Debug)]
pub struct AllocationPolicy {
    pub full_allocation_return_pct: Decimal,
    pub min_pool_fraction: Decimal,
    pub max_pool_fraction: Decimal,
}

impl Default for AllocationPolicy {
    fn default() -> Self {
        Self {
            full_allocation_return_pct: Decimal::ONE,
            min_pool_fraction: Decimal::new(1, 2),
            max_pool_fraction: Decimal::new(5, 1),
        }
    }
}

impl AllocationPolicy {
    pub fn target_fraction(&self, net_return_pct: Decimal, min_return_pct: Decimal) -> Decimal {
        if net_return_pct <= min_return_pct {
            return Decimal::ZERO;
        }
        let min_fraction = self.min_pool_fraction.clamp(Decimal::ZERO, Decimal::ONE);
        let max_fraction = self.max_pool_fraction.clamp(min_fraction, Decimal::ONE);
        if self.full_allocation_return_pct <= min_return_pct {
            return min_fraction;
        }
        let progress = ((net_return_pct - min_return_pct)
            / (self.full_allocation_return_pct - min_return_pct))
            .clamp(Decimal::ZERO, Decimal::ONE);
        min_fraction + (max_fraction - min_fraction) * progress * progress
    }
}

/// Select one size per venue pair. Other candidate sizes remain available for
/// research, but are not stacked as repeated paper fills against one book.
pub fn select_paper_candidates(
    opportunities: &[DirectOpportunity],
    treasury: &Treasury,
    assets: &AssetRegistry,
    min_return_pct: Decimal,
    policy: &AllocationPolicy,
) -> BTreeSet<usize> {
    type Pair = (String, String, String, String);
    let mut selected: BTreeMap<Pair, (usize, Decimal, Decimal)> = BTreeMap::new();
    for (index, opportunity) in opportunities.iter().enumerate() {
        let scale = assets
            .get(&opportunity.buy_venue, &opportunity.buy.input_asset)
            .map(|mapping| mapping.unit_scale)
            .unwrap_or(Decimal::ONE);
        if scale <= Decimal::ZERO {
            continue;
        }
        let available = treasury.available(&opportunity.buy_venue, &opportunity.buy.input_asset) * scale;
        if available <= Decimal::ZERO || opportunity.quote_cost <= Decimal::ZERO {
            continue;
        }
        let actual_fraction = (opportunity.quote_cost / available).clamp(Decimal::ZERO, Decimal::ONE);
        let target_fraction = policy.target_fraction(opportunity.net_return_pct, min_return_pct);
        if target_fraction <= Decimal::ZERO || actual_fraction > target_fraction {
            // Never round an allocation upward beyond its profit-derived
            // budget. If the smallest executable lot is too large, skip it.
            continue;
        }
        let distance = target_fraction - actual_fraction;
        let key = (
            opportunity.base.clone(),
            opportunity.quote.clone(),
            opportunity.buy_venue.clone(),
            opportunity.sell_venue.clone(),
        );
        let replace = selected.get(&key).is_none_or(|(_, best_distance, best_return)| {
            distance < *best_distance
                || (distance == *best_distance && opportunity.net_return_pct > *best_return)
        });
        if replace {
            selected.insert(key, (index, distance, opportunity.net_return_pct));
        }
    }
    selected.into_values().map(|(index, _, _)| index).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::{
        direct::DirectOpportunity,
        execution::{Conversion, Side},
    };

    fn d(value: &str) -> Decimal {
        value.parse().unwrap()
    }

    fn opportunity(cost: &str, return_pct: &str) -> DirectOpportunity {
        let conversion = Conversion {
            venue: "buy".into(),
            symbol: "BTC/USDT".into(),
            side: Side::BuyBase,
            input_asset: "USDT".into(),
            output_asset: "BTC".into(),
            requested_input: d(cost),
            input_amount: d(cost),
            output_amount: Decimal::ONE,
            gross_output: Decimal::ONE,
            fee_amount: Decimal::ZERO,
            fee_asset: "BTC".into(),
            third_fee_amount: Decimal::ZERO,
            third_fee_asset: None,
            third_fee_quote_equivalent: Decimal::ZERO,
            fee_confidence: "verified".into(),
            fee_verified: true,
            vwap: d("100"),
            best_price: d("100"),
            slippage_pct: Decimal::ZERO,
            filled_base: Decimal::ONE,
            unfilled_input: Decimal::ZERO,
            fills: Vec::new(),
        };
        DirectOpportunity {
            base: "BTC".into(),
            quote: "USDT".into(),
            buy_venue: "buy".into(),
            sell_venue: "sell".into(),
            base_quantity: Decimal::ONE,
            quote_cost: d(cost),
            quote_proceeds: d(cost) + Decimal::ONE,
            profit: Decimal::ONE,
            net_return_pct: d(return_pct),
            base_rebalance_cost_quote: None,
            base_rebalance_cost_complete: false,
            route_cost: Default::default(),
            buy: conversion.clone(),
            sell: Conversion {
                venue: "sell".into(),
                symbol: "BTC/USDT".into(),
                side: Side::SellBase,
                input_asset: "BTC".into(),
                output_asset: "USDT".into(),
                ..conversion
            },
        }
    }

    #[test]
    fn target_allocation_increases_convexly_with_profit_and_is_capped() {
        let policy = AllocationPolicy::default();
        let low = policy.target_fraction(d("0.2"), d("0.1"));
        let medium = policy.target_fraction(d("0.55"), d("0.1"));
        let high = policy.target_fraction(d("1.0"), d("0.1"));
        assert!(low > Decimal::ZERO);
        assert!(medium > low);
        assert!(high > medium);
        assert_eq!(high, d("0.5"));
        assert_eq!(policy.target_fraction(d("0.1"), d("0.1")), Decimal::ZERO);
    }

    #[test]
    fn paper_selector_never_rounds_up_past_profit_derived_cap() {
        let opportunities = vec![opportunity("100", "0.2")];
        let mut treasury = Treasury::default();
        treasury.balances.insert(
            "buy|USDT".into(),
            crate::engine::treasury::Balance {
                total: d("1000"),
                available: d("1000"),
                reserved: Decimal::ZERO,
                in_flight: Decimal::ZERO,
                updated_at_ms: 1,
            },
        );
        let mut assets = AssetRegistry::default();
        assets.insert(crate::engine::assets::AssetMapping {
            venue: "buy".into(),
            exchange_asset_code: "USDT".into(),
            canonical_asset: "USDT".into(),
            canonical_asset_id: "USDT".into(),
            market_count: 1,
            asset_class: crate::engine::assets::AssetClass::Stablecoin,
            identity_verified: true,
            unit_scale: Decimal::ONE,
            contract_address: None,
            chain: None,
        });
        let selected = select_paper_candidates(
            &opportunities,
            &treasury,
            &assets,
            d("0.1"),
            &AllocationPolicy::default(),
        );
        assert!(selected.is_empty(), "10% allocation exceeds the 1.6% target for this margin");
    }

    #[test]
    fn paper_selector_chooses_candidate_closest_to_profit_scaled_pool_fraction() {
        let opportunities = vec![
            opportunity("10", "0.2"),
            opportunity("250", "1.0"),
            opportunity("132.5", "0.55"),
        ];
        let mut treasury = Treasury::default();
        treasury.balances.insert(
            "buy|USDT".into(),
            crate::engine::treasury::Balance {
                total: d("1000"),
                available: d("1000"),
                reserved: Decimal::ZERO,
                in_flight: Decimal::ZERO,
                updated_at_ms: 1,
            },
        );
        let mut assets = AssetRegistry::default();
        assets.insert(crate::engine::assets::AssetMapping {
            venue: "buy".into(),
            exchange_asset_code: "USDT".into(),
            canonical_asset: "USDT".into(),
            canonical_asset_id: "USDT".into(),
            market_count: 1,
            asset_class: crate::engine::assets::AssetClass::Stablecoin,
            identity_verified: true,
            unit_scale: Decimal::ONE,
            contract_address: None,
            chain: None,
        });
        let selected = select_paper_candidates(
            &opportunities,
            &treasury,
            &assets,
            d("0.1"),
            &AllocationPolicy::default(),
        );
        assert_eq!(selected, BTreeSet::from([2]));
    }
}

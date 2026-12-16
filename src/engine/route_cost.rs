use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

use crate::engine::{execution::Conversion, route::MultiVenueRouteStep};

/// Cost totals are kept in the asset in which the exchange charged them.
/// They are deliberately not collapsed into a single currency without an
/// explicit, timestamped conversion price.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct AssetCost {
    pub asset: String,
    pub amount: Decimal,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct VenueCost {
    pub venue: String,
    pub fees: Vec<AssetCost>,
    pub trading_legs: usize,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct RouteCostSummary {
    pub trading_legs: usize,
    pub exchanges_used: usize,
    pub transfer_hops: usize,
    pub estimated_transfer_seconds: u64,
    pub fees_by_asset: Vec<AssetCost>,
    pub fees_by_venue: Vec<VenueCost>,
    pub transfer_fees_by_asset: Vec<AssetCost>,
    /// An optional externally calculated rebalance liability. It is kept
    /// separate from executed transfer fees to prevent double-counting.
    pub estimated_rebalance_cost: Option<AssetCost>,
    /// False until the caller has supplied a defensible rebalance estimate.
    pub rebalance_cost_complete: bool,
}

fn add_cost(map: &mut BTreeMap<String, Decimal>, asset: &str, amount: Decimal) {
    if amount > Decimal::ZERO {
        *map.entry(asset.to_string()).or_insert(Decimal::ZERO) += amount;
    }
}

fn costs(map: BTreeMap<String, Decimal>) -> Vec<AssetCost> {
    map.into_iter()
        .map(|(asset, amount)| AssetCost { asset, amount })
        .collect()
}

/// Summarise the actual fee amounts embedded in the fill simulation for a
/// same-exchange or other trade-only route.
pub fn summarize_conversions(conversions: &[Conversion]) -> RouteCostSummary {
    let mut all = BTreeMap::new();
    let mut venues: BTreeMap<String, (BTreeMap<String, Decimal>, usize)> = BTreeMap::new();
    for conversion in conversions {
        let venue = venues.entry(conversion.venue.clone()).or_default();
        venue.1 += 1;
        for fill in &conversion.fills {
            add_cost(&mut all, &fill.fee_asset, fill.fee);
            add_cost(&mut venue.0, &fill.fee_asset, fill.fee);
        }
    }
    let exchanges: BTreeSet<_> = conversions.iter().map(|c| c.venue.clone()).collect();
    RouteCostSummary {
        trading_legs: conversions.len(),
        exchanges_used: exchanges.len(),
        fees_by_asset: costs(all),
        fees_by_venue: venues
            .into_iter()
            .map(|(venue, (fees, trading_legs))| VenueCost {
                venue,
                fees: costs(fees),
                trading_legs,
            })
            .collect(),
        rebalance_cost_complete: false,
        ..RouteCostSummary::default()
    }
}

/// Summarise a cross-venue route. Withdrawal fees are actual simulated
/// transfer charges; they are not treated as an estimate of future inventory
/// rebalancing. Rebalancing remains a separate, explicit liability.
pub fn summarize_multi_venue_steps(steps: &[MultiVenueRouteStep]) -> RouteCostSummary {
    let mut summary = RouteCostSummary::default();
    let mut all = BTreeMap::new();
    let mut venues: BTreeMap<String, (BTreeMap<String, Decimal>, usize)> = BTreeMap::new();
    let mut transfer_fees = BTreeMap::new();
    let mut exchanges = BTreeSet::new();

    for step in steps {
        match step {
            MultiVenueRouteStep::Trade {
                venue, conversion, ..
            } => {
                summary.trading_legs += 1;
                exchanges.insert(venue.clone());
                let venue_cost = venues.entry(venue.clone()).or_default();
                venue_cost.1 += 1;
                for fill in &conversion.fills {
                    add_cost(&mut all, &fill.fee_asset, fill.fee);
                    add_cost(&mut venue_cost.0, &fill.fee_asset, fill.fee);
                }
            }
            MultiVenueRouteStep::Transfer { transfer } => {
                summary.transfer_hops += 1;
                summary.estimated_transfer_seconds = summary
                    .estimated_transfer_seconds
                    .saturating_add(transfer.estimated_seconds);
                exchanges.insert(transfer.source_venue.clone());
                exchanges.insert(transfer.destination_venue.clone());
                add_cost(&mut transfer_fees, &transfer.asset, transfer.fee);
            }
        }
    }

    summary.exchanges_used = exchanges.len();
    summary.fees_by_asset = costs(all);
    summary.fees_by_venue = venues
        .into_iter()
        .map(|(venue, (fees, trading_legs))| VenueCost {
            venue,
            fees: costs(fees),
            trading_legs,
        })
        .collect();
    summary.transfer_fees_by_asset = costs(transfer_fees);
    summary.rebalance_cost_complete = false;
    summary
}

/// Attach a separately calculated rebalancing liability. The amount remains
/// denominated in its native asset until an explicit valuation is provided.
pub fn set_rebalance_estimate(
    summary: &mut RouteCostSummary,
    asset: impl Into<String>,
    amount: Decimal,
) -> Result<(), String> {
    if amount < Decimal::ZERO {
        return Err("rebalancing estimate cannot be negative".into());
    }
    summary.estimated_rebalance_cost = if amount.is_zero() {
        None
    } else {
        Some(AssetCost {
            asset: asset.into(),
            amount,
        })
    };
    summary.rebalance_cost_complete = true;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::execution::{Fill, Side};

    fn d(value: &str) -> Decimal {
        value.parse().unwrap()
    }

    fn conversion(venue: &str, fee_asset: &str, fee: &str) -> Conversion {
        Conversion {
            venue: venue.into(),
            symbol: "BTC/USDT".into(),
            side: Side::BuyBase,
            input_asset: "USDT".into(),
            output_asset: "BTC".into(),
            requested_input: d("100"),
            input_amount: d("100"),
            output_amount: d("0.99"),
            gross_output: d("1"),
            fee_amount: d(fee),
            fee_asset: fee_asset.into(),
            third_fee_amount: Decimal::ZERO,
            third_fee_asset: None,
            third_fee_quote_equivalent: Decimal::ZERO,
            fee_confidence: "verified".into(),
            fee_verified: true,
            vwap: d("100"),
            best_price: d("100"),
            slippage_pct: Decimal::ZERO,
            filled_base: d("1"),
            unfilled_input: Decimal::ZERO,
            fills: vec![Fill {
                price: d("100"),
                quantity: d("1"),
                gross_quote: d("100"),
                fee: d(fee),
                fee_asset: fee_asset.into(),
            }],
        }
    }

    #[test]
    fn same_exchange_fees_are_grouped_by_asset_and_venue() {
        let result = summarize_conversions(&[
            conversion("bitstamp", "BTC", "0.001"),
            conversion("bitstamp", "USDT", "0.02"),
        ]);
        assert_eq!(result.trading_legs, 2);
        assert_eq!(result.exchanges_used, 1);
        assert_eq!(result.fees_by_asset.len(), 2);
        assert_eq!(result.fees_by_venue.len(), 1);
        assert_eq!(result.fees_by_venue[0].trading_legs, 2);
    }

    #[test]
    fn rebalancing_estimate_is_separate_and_cannot_be_negative() {
        let mut result = summarize_conversions(&[conversion("a", "USDT", "0.01")]);
        assert!(!result.rebalance_cost_complete);
        set_rebalance_estimate(&mut result, "USDT", d("2")).unwrap();
        assert!(result.rebalance_cost_complete);
        assert_eq!(
            result.estimated_rebalance_cost.as_ref().unwrap().amount,
            d("2")
        );
        assert!(set_rebalance_estimate(&mut result, "USDT", d("-1")).is_err());
    }
}

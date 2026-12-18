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

/// Price only the base-asset inventory movement needed by a linked cycle.
/// Quote proceeds remain at the sell venue and fund the next edge, so a quote
/// withdrawal is not required unless the cycle is broken before it closes.
pub fn estimate_base_rebalance_cost(
    transfers: &[crate::engine::transfer::TransferRoute],
    buy_venue: &str,
    sell_venue: &str,
    base_asset: &str,
    base_quantity: Decimal,
    base_source_available: Decimal,
    base_quote_rate: Decimal,
    base_unit_scale: Decimal,
    quote_unit_scale: Decimal,
) -> Result<(Decimal, Decimal), String> {
    if base_quantity <= Decimal::ZERO
        || base_source_available <= Decimal::ZERO
        || base_quote_rate <= Decimal::ZERO
        || base_unit_scale <= Decimal::ZERO
        || quote_unit_scale <= Decimal::ZERO
    {
        return Err("invalid base rebalance amounts or conversion scales".into());
    }
    let mut best: Option<(Decimal, Decimal)> = None;
    for route in transfers.iter().filter(|route| {
        route.source_venue == buy_venue
            && route.destination_venue == sell_venue
            && route.asset == base_asset
            && route.enabled
            && route.verified
    }) {
        let requested = base_quantity + route.withdrawal_fee;
        if requested > base_source_available {
            continue;
        }
        let Ok(simulation) = route.simulate(requested) else {
            continue;
        };
        if simulation.received < base_quantity {
            continue;
        }
        let quote_cost = simulation.fee * base_quote_rate * quote_unit_scale / base_unit_scale;
        if best.map_or(true, |current| quote_cost < current.0) {
            best = Some((quote_cost, simulation.fee));
        }
    }
    best.ok_or_else(|| {
        format!("no feasible verified base rebalance from {buy_venue} to {sell_venue} for {base_asset}")
    })
}

/// Estimate the cost of restoring a direct cross-venue trade's inventory
/// distribution by moving the acquired base asset back to the sell venue and
/// enough quote asset back to the buy venue. Both transfer routes must be
/// explicitly verified and satisfy their published limits.
pub fn estimate_direct_rebalance_cost(
    summary: &mut RouteCostSummary,
    transfers: &[crate::engine::transfer::TransferRoute],
    buy_venue: &str,
    sell_venue: &str,
    base_asset: &str,
    quote_asset: &str,
    base_quantity: Decimal,
    base_source_available: Decimal,
    quote_cost: Decimal,
    quote_proceeds: Decimal,
    base_quote_rate: Decimal,
    base_unit_scale: Decimal,
    quote_unit_scale: Decimal,
) -> Result<Decimal, String> {
    if base_quantity <= Decimal::ZERO
        || base_source_available <= Decimal::ZERO
        || quote_cost <= Decimal::ZERO
        || quote_proceeds <= Decimal::ZERO
        || base_quote_rate <= Decimal::ZERO
        || base_unit_scale <= Decimal::ZERO
        || quote_unit_scale <= Decimal::ZERO
    {
        return Err("invalid direct-route amounts or conversion scales".into());
    }
    let mut best: Option<(Decimal, Decimal, Decimal, u64)> = None;
    for base_route in transfers.iter().filter(|route| {
        route.source_venue == buy_venue
            && route.destination_venue == sell_venue
            && route.asset == base_asset
            && route.enabled
            && route.verified
    }) {
        // The withdrawal fee is deducted from the requested amount. Request
        // enough to deliver the full sold quantity, and require that the buy
        // venue actually has the additional fee inventory available.
        let base_request = base_quantity + base_route.withdrawal_fee;
        if base_request > base_source_available {
            continue;
        }
        let Ok(base_transfer) = base_route.simulate(base_request) else {
            continue;
        };
        if base_transfer.received < base_quantity {
            continue;
        }
        let base_fee_in_quote = base_transfer.fee * base_quote_rate
            * quote_unit_scale / base_unit_scale;
        for quote_route in transfers.iter().filter(|route| {
            route.source_venue == sell_venue
                && route.destination_venue == buy_venue
                && route.asset == quote_asset
                && route.enabled
                && route.verified
        }) {
            let quote_request = quote_cost + quote_route.withdrawal_fee;
            if quote_request > quote_proceeds {
                continue;
            }
            let Ok(quote_transfer) = quote_route.simulate(quote_request) else {
                continue;
            };
            if quote_transfer.received < quote_cost {
                continue;
            }
            let total = base_fee_in_quote + quote_transfer.fee;
            if best.map_or(true, |current| total < current.0) {
                best = Some((
                    total,
                    base_transfer.fee,
                    quote_transfer.fee,
                    base_route.estimated_seconds.saturating_add(quote_route.estimated_seconds),
                ));
            }
        }
    }
    let (total_quote_cost, base_fee, quote_fee, estimated_seconds) = best.ok_or_else(|| {
        format!(
            "no feasible verified two-way rebalance for {base_asset}/{quote_asset} between {buy_venue} and {sell_venue}"
        )
    })?;
    set_rebalance_estimate(summary, quote_asset, total_quote_cost)?;
    summary.transfer_hops = 2;
    summary.estimated_transfer_seconds = estimated_seconds;
    summary.transfer_fees_by_asset = costs(BTreeMap::from([
        (base_asset.to_owned(), base_fee),
        (quote_asset.to_owned(), quote_fee),
    ]));
    Ok(total_quote_cost)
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
    fn base_rebalance_requires_inventory_for_the_withdrawal_fee() {
        let transfers = vec![crate::engine::transfer::TransferRoute {
            source_venue: "buy".into(), destination_venue: "sell".into(),
            asset: "BTC".into(), network: "chain".into(),
            withdrawal_fee: d("0.001"), minimum: d("0.001"), maximum: None,
            estimated_seconds: 60, enabled: true, verified: true,
        }];
        let priced = estimate_base_rebalance_cost(
            &transfers, "buy", "sell", "BTC", d("0.5"), d("0.501"),
            d("100"), Decimal::ONE, Decimal::ONE,
        ).unwrap();
        assert_eq!(priced, (d("0.1"), d("0.001")));
        assert!(estimate_base_rebalance_cost(
            &transfers, "buy", "sell", "BTC", d("0.5"), d("0.5"),
            d("100"), Decimal::ONE, Decimal::ONE,
        ).is_err());
    }

    #[test]
    fn direct_rebalance_cost_prices_both_verified_transfer_fees() {
        let mut summary = summarize_conversions(&[conversion("buy", "BTC", "0.001")]);
        let transfers = vec![
            crate::engine::transfer::TransferRoute {
                source_venue: "buy".into(), destination_venue: "sell".into(),
                asset: "BTC".into(), network: "expensive".into(),
                withdrawal_fee: d("0.01"), minimum: d("0.01"), maximum: None,
                estimated_seconds: 60, enabled: true, verified: true,
            },
            crate::engine::transfer::TransferRoute {
                source_venue: "sell".into(), destination_venue: "buy".into(),
                asset: "USDT".into(), network: "expensive".into(),
                withdrawal_fee: d("0.5"), minimum: d("0.5"), maximum: None,
                estimated_seconds: 60, enabled: true, verified: true,
            },
            crate::engine::transfer::TransferRoute {
                source_venue: "buy".into(), destination_venue: "sell".into(),
                asset: "BTC".into(), network: "chain".into(),
                withdrawal_fee: d("0.001"), minimum: d("0.001"), maximum: None,
                estimated_seconds: 60, enabled: true, verified: true,
            },
            crate::engine::transfer::TransferRoute {
                source_venue: "sell".into(), destination_venue: "buy".into(),
                asset: "USDT".into(), network: "chain".into(),
                withdrawal_fee: d("0.1"), minimum: d("0.1"), maximum: None,
                estimated_seconds: 60, enabled: true, verified: true,
            },
        ];
        let cost = estimate_direct_rebalance_cost(
            &mut summary, &transfers, "buy", "sell", "BTC", "USDT",
            d("0.5"), d("0.6"), d("50"), d("55"), d("100"), Decimal::ONE, Decimal::ONE,
        ).unwrap();
        assert_eq!(cost, d("0.2"));
        assert!(summary.rebalance_cost_complete);
        assert_eq!(summary.estimated_rebalance_cost.unwrap().asset, "USDT");
        assert_eq!(summary.transfer_hops, 2);
        assert_eq!(summary.estimated_transfer_seconds, 120);
        assert_eq!(summary.transfer_fees_by_asset.len(), 2);
    }

    #[test]
    fn direct_rebalance_cost_requires_both_verified_directions() {
        let mut summary = summarize_conversions(&[conversion("buy", "BTC", "0.001")]);
        let error = estimate_direct_rebalance_cost(
            &mut summary, &[], "buy", "sell", "BTC", "USDT",
            d("0.5"), d("0.6"), d("50"), d("55"), d("100"), Decimal::ONE, Decimal::ONE,
        );
        assert!(error.is_err());
        assert!(!summary.rebalance_cost_complete);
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

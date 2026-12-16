use crate::engine::{
    execution::{Conversion, Side},
    treasury::Treasury,
};

fn apply_conversion(
    treasury: &mut Treasury,
    conversion: &Conversion,
    now_ms: i64,
) -> Result<(), String> {
    if conversion.fills.is_empty() {
        return Err("paper conversion contains no fills".into());
    }
    let (base, quote, side) = match conversion.side {
        Side::BuyBase => (
            conversion.output_asset.as_str(),
            conversion.input_asset.as_str(),
            "buy",
        ),
        Side::SellBase => (
            conversion.input_asset.as_str(),
            conversion.output_asset.as_str(),
            "sell",
        ),
    };
    for fill in &conversion.fills {
        treasury.apply_observed_trade_fill(
            &conversion.venue,
            side,
            base,
            quote,
            fill.quantity,
            fill.price,
            fill.fee,
            &fill.fee_asset,
            now_ms,
        )?;
    }
    Ok(())
}

/// Apply a two-venue arbitrage to the paper treasury atomically. All individual
/// depth fills and commissions are applied; if either leg cannot settle, neither
/// leg changes the portfolio.
pub fn apply_pair(
    treasury: &mut Treasury,
    buy: &Conversion,
    sell: &Conversion,
    now_ms: i64,
) -> Result<(), String> {
    if buy.side != Side::BuyBase || sell.side != Side::SellBase {
        return Err("paper arbitrage must contain one buy-base and one sell-base leg".into());
    }
    if buy.unfilled_input > rust_decimal::Decimal::ZERO
        || sell.unfilled_input > rust_decimal::Decimal::ZERO
    {
        return Err("paper arbitrage cannot settle a partially filled leg".into());
    }
    if buy.filled_base != sell.filled_base {
        return Err(format!(
            "paper arbitrage base quantities do not match: buy {}, sell {}",
            buy.filled_base, sell.filled_base
        ));
    }
    if buy.output_asset != sell.input_asset || buy.input_asset.is_empty() || sell.output_asset.is_empty() {
        return Err("paper arbitrage asset flow is inconsistent between legs".into());
    }
    let mut candidate = treasury.clone();
    apply_conversion(&mut candidate, buy, now_ms)?;
    apply_conversion(&mut candidate, sell, now_ms)?;
    *treasury = candidate;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::{
        execution::{Fill, Side},
        treasury::Balance,
    };
    use rust_decimal::Decimal;

    fn d(value: &str) -> Decimal {
        value.parse().unwrap()
    }

    #[allow(clippy::too_many_arguments)]
    fn conversion(
        venue: &str,
        side: Side,
        input_asset: &str,
        output_asset: &str,
        price: &str,
        quantity: &str,
        fee: &str,
        fee_asset: &str,
    ) -> Conversion {
        Conversion {
            venue: venue.into(),
            symbol: "BTC/USDT".into(),
            side,
            input_asset: input_asset.into(),
            output_asset: output_asset.into(),
            requested_input: d("100"),
            input_amount: d("100"),
            output_amount: d("1"),
            gross_output: d("1"),
            fee_amount: d(fee),
            fee_asset: fee_asset.into(),
            third_fee_amount: Decimal::ZERO,
            third_fee_asset: None,
            third_fee_quote_equivalent: Decimal::ZERO,
            fee_confidence: "verified".into(),
            fee_verified: true,
            vwap: d(price),
            best_price: d(price),
            slippage_pct: Decimal::ZERO,
            filled_base: d(quantity),
            unfilled_input: Decimal::ZERO,
            fills: vec![Fill {
                price: d(price),
                quantity: d(quantity),
                gross_quote: d(price) * d(quantity),
                fee: d(fee),
                fee_asset: fee_asset.into(),
            }],
        }
    }

    fn treasury(sell_btc: &str) -> Treasury {
        Treasury {
            balances: std::collections::BTreeMap::from([
                (
                    "buy|USDT".into(),
                    Balance {
                        total: d("1000"),
                        available: d("1000"),
                        reserved: Decimal::ZERO,
                        in_flight: Decimal::ZERO,
                        updated_at_ms: 1,
                    },
                ),
                (
                    "sell|BTC".into(),
                    Balance {
                        total: d(sell_btc),
                        available: d(sell_btc),
                        reserved: Decimal::ZERO,
                        in_flight: Decimal::ZERO,
                        updated_at_ms: 1,
                    },
                ),
            ]),
        }
    }

    #[test]
    fn pair_updates_both_venues_and_charges_output_asset_fees() {
        let buy = conversion("buy", Side::BuyBase, "USDT", "BTC", "100", "1", "0.001", "BTC");
        let sell = conversion("sell", Side::SellBase, "BTC", "USDT", "105", "1", "0.105", "USDT");
        let mut balances = treasury("1");
        apply_pair(&mut balances, &buy, &sell, 2).unwrap();
        assert_eq!(balances.available("buy", "USDT"), d("900"));
        assert_eq!(balances.available("buy", "BTC"), d("0.999"));
        assert_eq!(balances.available("sell", "BTC"), Decimal::ZERO);
        assert_eq!(balances.available("sell", "USDT"), d("104.895"));
    }

    #[test]
    fn failed_second_leg_leaves_first_leg_unapplied() {
        let buy = conversion("buy", Side::BuyBase, "USDT", "BTC", "100", "1", "0.001", "BTC");
        let sell = conversion("sell", Side::SellBase, "BTC", "USDT", "105", "1", "0.105", "USDT");
        let mut balances = treasury("0.5");
        assert!(apply_pair(&mut balances, &buy, &sell, 2).is_err());
        assert_eq!(balances.available("buy", "USDT"), d("1000"));
        assert_eq!(balances.available("buy", "BTC"), Decimal::ZERO);
        assert_eq!(balances.available("sell", "BTC"), d("0.5"));
    }

    #[test]
    fn rejects_partially_filled_leg() {
        let mut buy = conversion("buy", Side::BuyBase, "USDT", "BTC", "100", "1", "0.001", "BTC");
        let sell = conversion("sell", Side::SellBase, "BTC", "USDT", "105", "1", "0.105", "USDT");
        buy.unfilled_input = d("10");
        let mut balances = treasury("1");
        assert!(apply_pair(&mut balances, &buy, &sell, 2).is_err());
        assert_eq!(balances.available("buy", "USDT"), d("1000"));
    }

    #[test]
    fn rejects_mismatched_base_quantities() {
        let buy = conversion("buy", Side::BuyBase, "USDT", "BTC", "100", "1", "0.001", "BTC");
        let sell = conversion("sell", Side::SellBase, "BTC", "USDT", "105", "0.9", "0.0945", "USDT");
        let mut balances = treasury("1");
        assert!(apply_pair(&mut balances, &buy, &sell, 2).is_err());
        assert_eq!(balances.available("buy", "USDT"), d("1000"));
    }

    #[test]
    fn rejects_wrong_leg_order() {
        let buy = conversion("buy", Side::BuyBase, "USDT", "BTC", "100", "1", "0.001", "BTC");
        let mut balances = treasury("1");
        assert!(apply_pair(&mut balances, &buy, &buy, 2).is_err());
    }
}

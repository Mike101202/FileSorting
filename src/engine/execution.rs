use crate::engine::{
    fees::{calculate_taker_fee, FeePolicy},
    Book,
};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Side {
    BuyBase,
    SellBase,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Fill {
    pub price: Decimal,
    pub quantity: Decimal,
    pub gross_quote: Decimal,
    pub fee: Decimal,
    pub fee_asset: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Conversion {
    pub venue: String,
    pub symbol: String,
    pub side: Side,
    pub input_asset: String,
    pub output_asset: String,
    pub requested_input: Decimal,
    pub input_amount: Decimal,
    pub output_amount: Decimal,
    pub gross_output: Decimal,
    pub fee_amount: Decimal,
    pub fee_asset: String,
    #[serde(default)]
    pub third_fee_amount: Decimal,
    #[serde(default)]
    pub third_fee_asset: Option<String>,
    #[serde(default)]
    pub third_fee_quote_equivalent: Decimal,
    pub fee_confidence: String,
    pub fee_verified: bool,
    pub vwap: Decimal,
    pub best_price: Decimal,
    pub slippage_pct: Decimal,
    pub filled_base: Decimal,
    pub unfilled_input: Decimal,
    pub fills: Vec<Fill>,
}
#[derive(Clone, Debug, Default)]
pub struct MarketRules {
    pub amount_step: Option<Decimal>,
    pub price_tick: Option<Decimal>,
    pub min_amount: Option<Decimal>,
    pub min_cost: Option<Decimal>,
    pub max_amount: Option<Decimal>,
    pub max_cost: Option<Decimal>,
}
fn floor_step(v: Decimal, step: Option<Decimal>) -> Decimal {
    match step {
        Some(s) if s > Decimal::ZERO => (v / s).floor() * s,
        _ => v,
    }
}
pub fn simulate(
    book: &Book,
    side: Side,
    input: Decimal,
    fee: &FeePolicy,
    rules: &MarketRules,
    max_age_ms: i64,
    now_ms: i64,
) -> Result<Conversion, String> {
    book.validate(max_age_ms, now_ms)?;
    if input <= Decimal::ZERO {
        return Err("input must be positive".into());
    }
    let (levels, input_asset, output_asset, side_name) = match side {
        Side::BuyBase => (
            &book.asks,
            book.market.quote.clone(),
            book.market.base.clone(),
            "buy",
        ),
        Side::SellBase => (
            &book.bids,
            book.market.base.clone(),
            book.market.quote.clone(),
            "sell",
        ),
    };
    let best = levels.first().ok_or("empty book side")?.price;
    let mut remaining = input;
    let mut gross = Decimal::ZERO;
    let mut filled = Decimal::ZERO;
    let mut fills = Vec::new();
    let mut quote_total = Decimal::ZERO;
    let mut input_fees = Decimal::ZERO;
    let mut output_fees = Decimal::ZERO;
    let mut third_fees = Decimal::ZERO;
    let mut fee_asset = String::new();
    for level in levels {
        if remaining <= Decimal::ZERO {
            break;
        }
        let cap = rules
            .max_amount
            .map(|m| (m - filled).max(Decimal::ZERO))
            .unwrap_or(Decimal::MAX);
        let available = floor_step(level.amount.min(cap), rules.amount_step);
        if available <= Decimal::ZERO {
            break;
        }
        let mut qty = floor_step(
            match side {
                Side::BuyBase => (remaining / level.price).min(available),
                Side::SellBase => remaining.min(available),
            },
            rules.amount_step,
        );
        if qty <= Decimal::ZERO {
            continue;
        }
        let mut quote = qty * level.price;
        if let Some(max_cost) = rules.max_cost {
            let room = (max_cost - quote_total).max(Decimal::ZERO);
            if quote > room {
                qty = floor_step((room / level.price).min(qty), rules.amount_step);
                quote = qty * level.price;
            }
        }
        if qty <= Decimal::ZERO {
            break;
        }
        let mut charge = calculate_taker_fee(
            fee,
            &book.market.base,
            &book.market.quote,
            side_name,
            qty,
            level.price,
        )?;
        let is_third = charge.asset == fee.third_token.clone().unwrap_or_default()
            || fee.fee_currency.to_ascii_lowercase().starts_with("third:");
        // A third-token fee is a separate balance movement, but its quote value
        // still consumes economic budget on buys. Keep that value inside the input
        // budget; on sells it is deducted from quote proceeds below.
        let input_fee = if charge.asset == input_asset {
            charge.amount
        } else {
            Decimal::ZERO
        };
        let third_quote_cost = if is_third && side == Side::BuyBase {
            charge.amount
                / fee
                    .third_token_per_quote
                    .ok_or("third-token quote conversion is missing")?
        } else {
            Decimal::ZERO
        };
        let consumed = match side {
            Side::BuyBase => quote,
            Side::SellBase => qty,
        };
        if consumed + input_fee + third_quote_cost > remaining {
            let factor = remaining / (consumed + input_fee + third_quote_cost);
            qty = floor_step(qty * factor, rules.amount_step);
            if qty <= Decimal::ZERO {
                continue;
            }
            quote = qty * level.price;
            charge = calculate_taker_fee(
                fee,
                &book.market.base,
                &book.market.quote,
                side_name,
                qty,
                level.price,
            )?;
        }
        let consumed = match side {
            Side::BuyBase => quote,
            Side::SellBase => qty,
        };
        let input_fee = if charge.asset == input_asset {
            charge.amount
        } else {
            Decimal::ZERO
        };
        let is_third = charge.asset == fee.third_token.clone().unwrap_or_default()
            || fee.fee_currency.to_ascii_lowercase().starts_with("third:");
        let third_quote_cost = if is_third && side == Side::BuyBase {
            charge.amount
                / fee
                    .third_token_per_quote
                    .ok_or("third-token quote conversion is missing")?
        } else {
            Decimal::ZERO
        };
        if consumed + input_fee + third_quote_cost > remaining {
            continue;
        }
        let output = match side {
            Side::BuyBase => qty,
            Side::SellBase => quote,
        };
        if charge.asset != input_asset
            && charge.asset != output_asset
            && charge.asset != fee.third_token.clone().unwrap_or_default()
            && !fee.fee_currency.to_ascii_lowercase().starts_with("third:")
        {
            return Err(format!(
                "fee asset {} is neither input nor output and is not configured as third token",
                charge.asset
            ));
        }
        if charge.asset == input_asset {
            input_fees += charge.amount;
        } else if charge.asset == output_asset {
            output_fees += charge.amount;
        } else {
            third_fees += charge.amount;
        }
        fee_asset = charge.asset.clone();
        gross += output;
        filled += qty;
        quote_total += quote;
        remaining -= consumed + input_fee + third_quote_cost;
        fills.push(Fill {
            price: level.price,
            quantity: qty,
            gross_quote: quote,
            fee: charge.amount,
            fee_asset: charge.asset,
        });
    }
    if fills.is_empty() {
        return Err("no executable depth after market constraints".into());
    }
    if third_fees > Decimal::ZERO && fee.available_fee_token.is_none_or(|b| b < third_fees) {
        return Err("insufficient or unknown third-token fee balance".into());
    }
    // Third-token charges are valued in the market's quote currency. Fold that
    // value into the conversion's input (buy) or output (sell), so every route
    // leg carries the true net amount into the next leg.
    let third_fee_quote_equivalent = if third_fees > Decimal::ZERO {
        let token_per_quote = fee
            .third_token_per_quote
            .ok_or("third-token quote conversion is missing")?;
        if token_per_quote <= Decimal::ZERO {
            return Err("third-token quote conversion must be positive".into());
        }
        third_fees / token_per_quote
    } else {
        Decimal::ZERO
    };
    let net = gross
        - output_fees
        - if side == Side::SellBase {
            third_fee_quote_equivalent
        } else {
            Decimal::ZERO
        };
    if net <= Decimal::ZERO {
        return Err("fees consume output".into());
    }
    if rules.min_amount.is_some_and(|m| filled < m) {
        return Err("below market minimum amount".into());
    }
    if rules.min_cost.is_some_and(|m| quote_total < m) {
        return Err("below market minimum cost".into());
    }
    let used = match side {
        Side::BuyBase => quote_total + input_fees + third_fee_quote_equivalent,
        Side::SellBase => filled + input_fees,
    };
    let vwap = quote_total / filled;
    let slippage = match side {
        Side::BuyBase => (vwap / best - Decimal::ONE) * Decimal::from(100),
        Side::SellBase => (Decimal::ONE - vwap / best) * Decimal::from(100),
    };
    Ok(Conversion {
        venue: book.market.venue.clone(),
        symbol: book.market.native_symbol.clone(),
        side,
        input_asset,
        output_asset,
        requested_input: input,
        input_amount: used,
        output_amount: net,
        gross_output: gross,
        fee_amount: input_fees + output_fees + third_fees,
        fee_asset,
        third_fee_amount: third_fees,
        third_fee_asset: if third_fees > Decimal::ZERO {
            fee.third_token.clone()
        } else {
            None
        },
        third_fee_quote_equivalent,
        fee_confidence: fee.confidence.clone(),
        fee_verified: fee.verified,
        vwap,
        best_price: best,
        slippage_pct: slippage,
        filled_base: filled,
        unfilled_input: remaining.max(Decimal::ZERO),
        fills,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::{BookHealth, Level, MarketKey};
    fn d(s: &str) -> Decimal {
        s.parse().unwrap()
    }
    fn fixture() -> (Book, MarketRules, FeePolicy) {
        let book = Book {
            market: MarketKey {
                venue: "venue".into(),
                native_symbol: "BTC/USDT".into(),
                base: "BTC".into(),
                quote: "USDT".into(),
            },
            bids: vec![Level {
                price: d("99"),
                amount: d("10"),
            }],
            asks: vec![Level {
                price: d("100"),
                amount: d("10"),
            }],
            received_at_ms: 1,
            sequence: Some(1),
            health: BookHealth::Online,
        };
        let rules = MarketRules::default();
        let fee = FeePolicy {
            rate: d("0.01"),
            fee_currency: "third:BNB".into(),
            rounding_increment: None,
            minimum_fee: None,
            third_token: Some("BNB".into()),
            third_token_per_quote: Some(d("0.01")),
            available_fee_token: Some(d("10")),
            confidence: "verified".into(),
            verified: true,
        };
        (book, rules, fee)
    }
    #[test]
    fn third_token_fee_is_included_in_buy_input_cost() {
        let (book, rules, fee) = fixture();
        let result = simulate(&book, Side::BuyBase, d("1000"), &fee, &rules, 2_000, 1).unwrap();
        let tolerance = d("0.000000000000000000000001");
        assert!((result.third_fee_amount - d("0.099009900990099009900990099")).abs() < tolerance);
        assert!(
            (result.third_fee_quote_equivalent - d("9.9009900990099009900990099")).abs()
                < tolerance
        );
        assert!((result.input_amount - d("1000")).abs() < tolerance);
        assert!((result.output_amount - d("9.9009900990099009900990099")).abs() < tolerance);
    }
    #[test]
    fn third_token_fee_is_deducted_from_sell_output() {
        let (book, rules, fee) = fixture();
        let result = simulate(&book, Side::SellBase, d("1"), &fee, &rules, 2_000, 1).unwrap();
        assert_eq!(result.third_fee_amount, d("0.0099"));
        assert_eq!(result.third_fee_quote_equivalent, d("0.99"));
        assert_eq!(result.input_amount, d("1"));
        assert_eq!(result.output_amount, d("98.01"));
    }

    #[test]
    fn buy_uses_multiple_ask_levels_and_reports_depth_vwap() {
        let (mut book, rules, mut fee) = fixture();
        book.asks = vec![
            Level {
                price: d("100"),
                amount: d("5"),
            },
            Level {
                price: d("110"),
                amount: d("10"),
            },
        ];
        fee.rate = Decimal::ZERO;
        fee.fee_currency = "output".into();
        fee.third_token = None;
        fee.third_token_per_quote = None;
        fee.available_fee_token = None;
        let result = simulate(&book, Side::BuyBase, d("1050"), &fee, &rules, 2_000, 1).unwrap();
        let expected_filled = d("10");
        assert_eq!(result.filled_base, expected_filled);
        assert_eq!(result.vwap, d("105"));
        assert_eq!(result.output_amount, expected_filled);
        assert_eq!(result.unfilled_input, Decimal::ZERO);
        assert!(result.slippage_pct > Decimal::ZERO);
    }
    #[test]
    fn sell_walks_multiple_bid_levels_and_reports_partial_input() {
        let (mut book, rules, mut fee) = fixture();
        book.bids = vec![
            Level {
                price: d("110"),
                amount: d("5"),
            },
            Level {
                price: d("100"),
                amount: d("5"),
            },
        ];
        book.asks = vec![
            Level {
                price: d("120"),
                amount: d("5"),
            },
            Level {
                price: d("121"),
                amount: d("5"),
            },
        ];
        fee.rate = Decimal::ZERO;
        fee.fee_currency = "output".into();
        fee.third_token = None;
        fee.third_token_per_quote = None;
        fee.available_fee_token = None;
        let result = simulate(&book, Side::SellBase, d("7"), &fee, &rules, 2_000, 1).unwrap();
        assert_eq!(result.filled_base, d("7"));
        assert_eq!(result.gross_output, d("750"));
        assert_eq!(result.output_amount, d("750"));
        assert_eq!(result.vwap, d("750") / d("7"));
        assert_eq!(result.unfilled_input, Decimal::ZERO);
    }
    #[test]
    fn insufficient_visible_depth_is_reported_as_unfilled_input() {
        let (mut book, rules, mut fee) = fixture();
        book.asks = vec![Level {
            price: d("100"),
            amount: d("1"),
        }];
        fee.rate = Decimal::ZERO;
        fee.fee_currency = "output".into();
        fee.third_token = None;
        fee.third_token_per_quote = None;
        fee.available_fee_token = None;
        let result = simulate(&book, Side::BuyBase, d("500"), &fee, &rules, 2_000, 1).unwrap();
        assert_eq!(result.filled_base, d("1"));
        assert_eq!(result.input_amount, d("100"));
        assert_eq!(result.unfilled_input, d("400"));
    }
}

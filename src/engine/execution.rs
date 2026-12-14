use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use crate::engine::{Book, Level, VenueFee};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all="snake_case")]
pub enum Side { BuyBase, SellBase }

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Fill {
    pub price: Decimal,
    pub quantity: Decimal,
    pub gross_quote: Decimal,
    pub fee: Decimal,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Conversion {
    pub venue: String,
    pub symbol: String,
    pub side: Side,
    pub input_asset: String,
    pub output_asset: String,
    pub input_amount: Decimal,
    pub output_amount: Decimal,
    pub gross_output: Decimal,
    pub fee_amount: Decimal,
    pub vwap: Decimal,
    pub filled_base: Decimal,
    pub unfilled_input: Decimal,
    pub fills: Vec<Fill>,
}

#[derive(Clone, Debug)]
pub struct MarketRules {
    pub amount_step: Option<Decimal>,
    pub price_tick: Option<Decimal>,
    pub min_amount: Option<Decimal>,
    pub min_cost: Option<Decimal>,
}
impl Default for MarketRules {
    fn default() -> Self { Self { amount_step: None, price_tick: None, min_amount: None, min_cost: None } }
}

fn floor_step(v: Decimal, step: Option<Decimal>) -> Decimal {
    match step { Some(s) if s > Decimal::ZERO => (v / s).floor() * s, _ => v }
}

/// Simulates a taker conversion against every available level. Fee is deducted from
/// the received asset; third-token fee schedules must be converted before use.
pub fn simulate(
    book: &Book, side: Side, input: Decimal, fee: &VenueFee,
    rules: &MarketRules, max_age_ms: i64, now_ms: i64,
) -> Result<Conversion, String> {
    book.validate(max_age_ms, now_ms)?;
    let rate = fee.verified_taker().ok_or("missing or unverified taker fee")?;
    if rate < Decimal::ZERO || rate >= Decimal::ONE { return Err("invalid taker fee".into()); }
    if input <= Decimal::ZERO { return Err("input must be positive".into()); }
    let (levels, input_asset, output_asset) = match side {
        Side::BuyBase => (&book.asks, book.market.quote.clone(), book.market.base.clone()),
        Side::SellBase => (&book.bids, book.market.base.clone(), book.market.quote.clone()),
    };
    let mut remaining = input;
    let mut gross = Decimal::ZERO;
    let mut filled = Decimal::ZERO;
    let mut fills = Vec::new();
    for level in levels {
        if remaining <= Decimal::ZERO { break; }
        let available = floor_step(level.amount, rules.amount_step);
        if available <= Decimal::ZERO { continue; }
        let qty = match side {
            Side::BuyBase => (remaining / level.price).min(available),
            Side::SellBase => remaining.min(available),
        };
        if qty <= Decimal::ZERO { continue; }
        let quote = qty * level.price;
        let consumed = match side { Side::BuyBase => quote, Side::SellBase => qty };
        let output = match side { Side::BuyBase => qty, Side::SellBase => quote };
        let fee_amount = output * rate;
        gross += output;
        filled += qty;
        remaining -= consumed;
        fills.push(Fill { price: level.price, quantity: qty, gross_quote: quote, fee: fee_amount });
    }
    if fills.is_empty() { return Err("no executable depth".into()); }
    let fee_total: Decimal = fills.iter().map(|f| f.fee).sum();
    let net = gross - fee_total;
    if net <= Decimal::ZERO { return Err("fees consume output".into()); }
    let used_input = match side { Side::BuyBase => fills.iter().map(|f| f.gross_quote).sum(), Side::SellBase => filled };
    let vwap = if filled > Decimal::ZERO { fills.iter().map(|f| f.gross_quote).sum::<Decimal>() / filled } else { Decimal::ZERO };
    if rules.min_amount.is_some_and(|m| filled < m) { return Err("below market minimum amount".into()); }
    if rules.min_cost.is_some_and(|m| fills.iter().map(|f| f.gross_quote).sum::<Decimal>() < m) { return Err("below market minimum cost".into()); }
    let _ = levels as &[Level];
    Ok(Conversion {
        venue: book.market.venue.clone(), symbol: book.market.native_symbol.clone(), side,
        input_asset, output_asset, input_amount: used_input, output_amount: net, gross_output: gross,
        fee_amount: fee_total, vwap, filled_base: filled, unfilled_input: (input - used_input).max(Decimal::ZERO), fills,
    })
}

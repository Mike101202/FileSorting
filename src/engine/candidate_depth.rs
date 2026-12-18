//! Candidate-only REST depth verification.
//!
//! This is intentionally not a market-wide order-book service. A ticker
//! discrepancy triggers two bounded depth requests; only then do we calculate
//! whether the visible depth can execute the same quantity on both venues.
use ccxt::{ExchangeRuntime, Params};
use rust_decimal::Decimal;
use std::str::FromStr;

use crate::engine::discovery::PriceDifference;

#[derive(Clone, Debug)]
pub struct DepthLevel {
    pub price: Decimal,
    pub amount: Decimal,
}

#[derive(Clone, Debug)]
pub struct DepthSnapshot {
    pub venue: String,
    pub symbol: String,
    pub received_at_ms: i64,
    pub bids: Vec<DepthLevel>,
    pub asks: Vec<DepthLevel>,
}

fn dec(value: f64) -> Option<Decimal> {
    if !value.is_finite() || value <= 0.0 { return None; }
    Decimal::from_str(&value.to_string()).ok()
}

macro_rules! rest_book {
    ($exchange:ty, $symbol:expr) => {{
        async {
            let mut exchange = <$exchange>::new(None);
            exchange.load_markets(false, ()).await?;
            let book = exchange.fetch_order_book($symbol, Some(100), Params::none()).await?;
            let now = chrono::Utc::now().timestamp_millis();
            let bids = book.bids.iter().filter_map(|[p,q]| Some(DepthLevel {
                price: dec(*p)?, amount: dec(*q)?
            })).collect();
            let asks = book.asks.iter().filter_map(|[p,q]| Some(DepthLevel {
                price: dec(*p)?, amount: dec(*q)?
            })).collect();
            anyhow::Ok(DepthSnapshot {
                venue: String::new(),
                symbol: $symbol.to_string(),
                received_at_ms: now,
                bids,
                asks,
            })
        }.await
    }};
}

pub async fn fetch_depth(venue: &str, symbol: &str) -> anyhow::Result<DepthSnapshot> {
    let mut snapshot = match venue.to_ascii_lowercase().as_str() {
        "binance" => rest_book!(ccxt::Binance, symbol)?,
        "mexc" => rest_book!(ccxt::Mexc, symbol)?,
        "coinbase" => rest_book!(ccxt::Coinbase, symbol)?,
        "kraken" => rest_book!(ccxt::Kraken, symbol)?,
        "gate" => rest_book!(ccxt::Gate, symbol)?,
        "bybit" => rest_book!(ccxt::Bybit, symbol)?,
        "bitget" => rest_book!(ccxt::Bitget, symbol)?,
        "okx" => rest_book!(ccxt::Okx, symbol)?,
        "kucoin" => rest_book!(ccxt::Kucoin, symbol)?,
        "cryptocom" => rest_book!(ccxt::Cryptocom, symbol)?,
        other => anyhow::bail!("no candidate depth adapter for venue {other}"),
    };
    snapshot.venue = venue.to_string();
    Ok(snapshot)
}

fn consume_buy(levels: &[DepthLevel], quote_budget: Decimal) -> (Decimal, Decimal) {
    let mut remaining = quote_budget;
    let mut acquired = Decimal::ZERO;
    let mut spent = Decimal::ZERO;
    for level in levels {
        if remaining <= Decimal::ZERO { break; }
        let cost_per_base = level.price;
        let quantity = (remaining / cost_per_base).min(level.amount);
        if quantity <= Decimal::ZERO { continue; }
        let cost = quantity * cost_per_base;
        acquired += quantity;
        spent += cost;
        remaining -= cost;
    }
    (acquired, spent)
}

fn consume_sell(levels: &[DepthLevel], base_quantity: Decimal) -> (Decimal, Decimal) {
    let mut remaining = base_quantity;
    let mut received = Decimal::ZERO;
    let mut sold = Decimal::ZERO;
    for level in levels {
        if remaining <= Decimal::ZERO { break; }
        let quantity = remaining.min(level.amount);
        if quantity <= Decimal::ZERO { continue; }
        received += quantity * level.price;
        sold += quantity;
        remaining -= quantity;
    }
    (received, sold)
}

#[derive(Clone, Debug)]
pub struct DepthVerification {
    pub candidate: PriceDifference,
    pub quote_budget: Decimal,
    pub base_quantity: Decimal,
    pub quote_spent: Decimal,
    pub quote_received: Decimal,
    pub gross_profit: Decimal,
    pub gross_profit_pct: Decimal,
    pub buy_book_age_ms: i64,
    pub sell_book_age_ms: i64,
}

pub async fn verify(
    candidate: PriceDifference,
    quote_budget: Decimal,
    max_age_ms: i64,
) -> anyhow::Result<DepthVerification> {
    if quote_budget <= Decimal::ZERO { anyhow::bail!("quote budget must be positive"); }
    let (buy, sell) = tokio::try_join!(
        fetch_depth(&candidate.buy_venue, &candidate.buy_symbol),
        fetch_depth(&candidate.sell_venue, &candidate.sell_symbol)
    )?;
    let now = chrono::Utc::now().timestamp_millis();
    if buy.bids.is_empty() || buy.asks.is_empty() || sell.bids.is_empty() || sell.asks.is_empty() {
        anyhow::bail!("candidate depth snapshot has an empty side");
    }
    for book in [&buy, &sell] {
        if now.saturating_sub(book.received_at_ms) > max_age_ms {
            anyhow::bail!("candidate depth snapshot is stale");
        }
    }
    let (base_quantity, quote_spent) = consume_buy(&buy.asks, quote_budget);
    if base_quantity <= Decimal::ZERO || quote_spent <= Decimal::ZERO {
        anyhow::bail!("buy side has no executable depth");
    }
    let (quote_received, sold) = consume_sell(&sell.bids, base_quantity);
    if sold < base_quantity {
        anyhow::bail!("sell side depth is insufficient for the acquired quantity");
    }
    let gross_profit = quote_received - quote_spent;
    let gross_profit_pct = gross_profit / quote_spent * Decimal::from(100);
    Ok(DepthVerification {
        candidate,
        quote_budget,
        base_quantity,
        quote_spent,
        quote_received,
        gross_profit,
        gross_profit_pct,
        buy_book_age_ms: now.saturating_sub(buy.received_at_ms),
        sell_book_age_ms: now.saturating_sub(sell.received_at_ms),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    fn d(s: &str) -> Decimal { s.parse().unwrap() }
    fn levels(rows: &[(&str, &str)]) -> Vec<DepthLevel> {
        rows.iter().map(|(p,q)| DepthLevel { price:d(p), amount:d(q) }).collect()
    }
    #[test]
    fn buy_and_sell_walk_multiple_levels_for_same_quantity() {
        let (qty, spent) = consume_buy(&levels(&[("100","2"),("101","10")]), d("300"));
        assert_eq!(qty, d("2.9702970297029702970297029703"));
        assert_eq!(spent, d("300"));
        let (received, sold) = consume_sell(&levels(&[("103","1"),("102","10")]), qty);
        assert_eq!(sold, qty);
        assert!(received > spent);
    }
    #[test]
    fn buy_respects_visible_depth_instead_of_assuming_budget_filled() {
        let (qty, spent) = consume_buy(&levels(&[("100","1")]), d("500"));
        assert_eq!(qty, d("1"));
        assert_eq!(spent, d("100"));
    }
}

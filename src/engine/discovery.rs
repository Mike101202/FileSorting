//! Lightweight cross-venue price discovery.
//!
//! This index deliberately stores only ticker top-of-book prices. It is a
//! candidate generator, not an execution simulator: candidates must be checked
//! against current executable depth, venue fees, balances and market rules
//! before any order is considered.
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

use super::MarketKey;

#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd, Hash, Serialize, Deserialize)]
pub struct PairKey {
    pub base: String,
    pub quote: String,
}

impl PairKey {
    pub fn new(base: impl Into<String>, quote: impl Into<String>) -> Self {
        Self { base: base.into().trim().to_ascii_uppercase(), quote: quote.into().trim().to_ascii_uppercase() }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TickerQuote {
    pub venue: String,
    pub symbol: String,
    pub market: MarketKey,
    pub pair: PairKey,
    pub bid: Decimal,
    pub ask: Decimal,
    /// Local receipt time. Exchange timestamp is retained separately because
    /// a recently received ticker can still contain an old exchange update.
    pub received_at_ms: i64,
    pub exchange_at_ms: Option<i64>,
}

impl TickerQuote {
    pub fn validate(&self, now_ms: i64, max_age_ms: i64) -> Result<(), String> {
        if self.bid <= Decimal::ZERO || self.ask <= Decimal::ZERO {
            return Err("ticker bid and ask must be positive".into());
        }
        if self.bid > self.ask {
            return Err("ticker is crossed".into());
        }
        if self.received_at_ms > now_ms {
            return Err("ticker receipt time is in the future".into());
        }
        if now_ms.saturating_sub(self.received_at_ms) > max_age_ms {
            return Err("ticker is stale".into());
        }
        if let Some(ts) = self.exchange_at_ms {
            // CCXT ticker timestamps often represent the last trade time, not
            // the bid/ask update time. Use local receipt age for stream health;
            // only reject impossible future exchange timestamps here.
            if ts > now_ms.saturating_add(5_000) { return Err("exchange timestamp is in the future".into()); }
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PriceDifference {
    pub pair: PairKey,
    pub buy_venue: String,
    pub buy_symbol: String,
    pub sell_venue: String,
    pub sell_symbol: String,
    pub buy_market: MarketKey,
    pub sell_market: MarketKey,
    pub buy_ask: Decimal,
    pub sell_bid: Decimal,
    /// Gross spread as a percentage of the buy ask. Fees and depth are not
    /// included; this is intentionally a discovery signal only.
    pub gross_spread_pct: Decimal,
    pub buy_received_at_ms: i64,
    pub sell_received_at_ms: i64,
}

#[derive(Default)]
pub struct PriceIndex {
    quotes: BTreeMap<(PairKey, String), TickerQuote>,
}

impl PriceIndex {
    pub fn update(&mut self, quote: TickerQuote, now_ms: i64, max_age_ms: i64) -> Result<(), String> {
        quote.validate(now_ms, max_age_ms)?;
        let key = (quote.pair.clone(), quote.venue.to_ascii_lowercase());
        if let Some(old) = self.quotes.get(&key) {
            // Ignore out-of-order updates; do not let a delayed packet roll the
            // price index backwards.
            let old_ts = old.exchange_at_ms.unwrap_or(old.received_at_ms);
            let new_ts = quote.exchange_at_ms.unwrap_or(quote.received_at_ms);
            if new_ts < old_ts { return Err("out-of-order ticker update".into()); }
        }
        self.quotes.insert(key, quote);
        Ok(())
    }

    pub fn candidates(&self, now_ms: i64, max_age_ms: i64, min_gross_spread_pct: Decimal) -> Vec<PriceDifference> {
        let mut grouped: BTreeMap<PairKey, Vec<&TickerQuote>> = BTreeMap::new();
        for quote in self.quotes.values() {
            if quote.validate(now_ms, max_age_ms).is_ok() {
                grouped.entry(quote.pair.clone()).or_default().push(quote);
            }
        }
        let mut out = Vec::new();
        for (pair, quotes) in grouped {
            for buy in &quotes {
                for sell in &quotes {
                    if buy.venue.eq_ignore_ascii_case(&sell.venue) { continue; }
                    if sell.bid <= buy.ask { continue; }
                    let spread = (sell.bid - buy.ask) / buy.ask * Decimal::from(100);
                    if spread < min_gross_spread_pct { continue; }
                    out.push(PriceDifference {
                        pair: pair.clone(), buy_venue: buy.venue.clone(), buy_symbol: buy.symbol.clone(),
                        sell_venue: sell.venue.clone(), sell_symbol: sell.symbol.clone(),
                        buy_market: buy.market.clone(), sell_market: sell.market.clone(),
                        buy_ask: buy.ask, sell_bid: sell.bid, gross_spread_pct: spread,
                        buy_received_at_ms: buy.received_at_ms, sell_received_at_ms: sell.received_at_ms,
                    });
                }
            }
        }
        out.sort_by(|a,b| b.gross_spread_pct.cmp(&a.gross_spread_pct));
        out
    }

    pub fn retain_fresh(&mut self, now_ms: i64, max_age_ms: i64) {
        self.quotes.retain(|_, q| q.validate(now_ms, max_age_ms).is_ok());
    }

    pub fn len(&self) -> usize { self.quotes.len() }
    pub fn is_empty(&self) -> bool { self.quotes.is_empty() }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn d(s: &str) -> Decimal { s.parse().unwrap() }
    fn q(venue: &str, bid: &str, ask: &str, ts: i64) -> TickerQuote {
        TickerQuote {
            venue: venue.into(),
            symbol: "BTC/USDT".into(),
            market: MarketKey {
                venue: venue.into(),
                native_symbol: "BTCUSDT".into(),
                base: "BTC".into(),
                quote: "USDT".into(),
            },
            pair: PairKey::new("btc","usdt"),
            bid:d(bid), ask:d(ask), received_at_ms:ts, exchange_at_ms:Some(ts)
        }
    }
    #[test]
    fn discovers_cross_venue_difference_without_order_books() {
        let mut index=PriceIndex::default();
        index.update(q("venue-a","99","100",1_000),1_000,2_000).unwrap();
        index.update(q("venue-b","102","103",1_000),1_000,2_000).unwrap();
        let found=index.candidates(1_000,2_000,d("1"));
        assert_eq!(found.len(),1);
        assert_eq!(found[0].buy_venue,"venue-a");
        assert_eq!(found[0].sell_venue,"venue-b");
        assert_eq!(found[0].gross_spread_pct,d("2"));
    }
    #[test]
    fn identical_tickers_with_different_canonical_ids_do_not_join() {
        let mut index = PriceIndex::default();
        let mut first = q("venue-a", "99", "100", 1_000);
        first.pair = PairKey { base: "chain-a:asset-1".into(), quote: "fiat:USD".into() };
        let mut second = q("venue-b", "102", "103", 1_000);
        second.pair = PairKey { base: "chain-b:asset-2".into(), quote: "fiat:USD".into() };
        index.update(first, 1_000, 2_000).unwrap();
        index.update(second, 1_000, 2_000).unwrap();
        assert!(index.candidates(1_000, 2_000, d("0")).is_empty());
    }

    #[test]
    fn stale_and_out_of_order_prices_are_rejected() {
        let mut index=PriceIndex::default();
        index.update(q("venue-a","99","100",2_000),2_000,1_000).unwrap();
        assert!(index.update(q("venue-a","98","101",1_500),2_000,1_000).is_err());
        assert!(index.candidates(4_000,1_000,d("0")).is_empty());
    }
}

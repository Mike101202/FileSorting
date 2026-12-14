use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use crate::engine::Book;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Shock {
    pub venue: String, pub market: String, pub base: String, pub quote: String,
    pub previous_mid: Decimal, pub current_mid: Decimal, pub change_pct: Decimal,
    pub direction: String, pub exchange_ts_ms: Option<i64>, pub received_ts_ms: i64,
}

#[derive(Clone, Debug)]
pub struct RippleConfig {
    pub shock_threshold_pct: Decimal,
    pub max_book_age_ms: i64,
}
impl Default for RippleConfig {
    fn default() -> Self { Self { shock_threshold_pct: Decimal::from(1), max_book_age_ms: 2_000 } }
}

/// Independent event detector. Feed it validated book updates from its own bounded
/// consumer; never run statistical work on the market-data ingestion task.
#[derive(Default)]
pub struct RippleEngine { previous: BTreeMap<(String,String), Decimal> }
impl RippleEngine {
    pub fn on_book(&mut self, book: &Book, now_ms: i64, cfg: &RippleConfig) -> Option<Shock> {
        if book.validate(cfg.max_book_age_ms, now_ms).is_err() { return None; }
        let bid = book.bids.first()?.price;
        let ask = book.asks.first()?.price;
        let mid = (bid + ask) / Decimal::from(2);
        let key = (book.market.venue.clone(), book.market.native_symbol.clone());
        let old = self.previous.insert(key, mid)?;
        if old <= Decimal::ZERO { return None; }
        let pct = (mid - old) / old * Decimal::from(100);
        if pct.abs() < cfg.shock_threshold_pct { return None; }
        Some(Shock {
            venue: book.market.venue.clone(), market: book.market.native_symbol.clone(),
            base: book.market.base.clone(), quote: book.market.quote.clone(),
            previous_mid: old, current_mid: mid, change_pct: pct,
            direction: if pct > Decimal::ZERO { "up" } else { "down" }.into(),
            exchange_ts_ms: None, received_ts_ms: book.received_at_ms,
        })
    }
    pub fn tracked_markets(&self) -> usize { self.previous.len() }
}

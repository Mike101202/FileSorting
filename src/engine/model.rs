use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd, Hash, Serialize, Deserialize)]
pub struct MarketKey {
    pub venue: String,
    pub native_symbol: String,
    pub base: String,
    pub quote: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Level {
    pub price: Decimal,
    pub amount: Decimal,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BookHealth {
    Online,
    Degraded,
    Stale,
    Offline,
    Recovering,
    Quarantined,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Book {
    pub market: MarketKey,
    pub bids: Vec<Level>,
    pub asks: Vec<Level>,
    pub received_at_ms: i64,
    pub sequence: Option<u64>,
    pub health: BookHealth,
}

impl Book {
    pub fn validate(&self, max_age_ms: i64, now_ms: i64) -> Result<(), String> {
        if self.health != BookHealth::Online {
            return Err(format!("book health is {:?}", self.health));
        }
        if self.received_at_ms > now_ms {
            return Err("book receive timestamp is in the future".into());
        }
        if now_ms.saturating_sub(self.received_at_ms) > max_age_ms {
            return Err("book is stale".into());
        }
        if self.bids.is_empty() || self.asks.is_empty() {
            return Err("book has an empty side".into());
        }
        if self
            .bids
            .iter()
            .any(|l| l.price <= Decimal::ZERO || l.amount <= Decimal::ZERO)
            || self
                .asks
                .iter()
                .any(|l| l.price <= Decimal::ZERO || l.amount <= Decimal::ZERO)
        {
            return Err("book contains non-positive price or quantity".into());
        }
        if self.bids.windows(2).any(|w| w[0].price < w[1].price) {
            return Err("bids are not sorted descending".into());
        }
        if self.asks.windows(2).any(|w| w[0].price > w[1].price) {
            return Err("asks are not sorted ascending".into());
        }
        if self.bids[0].price >= self.asks[0].price {
            return Err("crossed or locked book".into());
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FeeRate {
    /// Fractional rate: 0.001 means 0.10%.
    pub rate: Decimal,
    pub verified: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct VenueFee {
    pub maker: Option<FeeRate>,
    pub taker: Option<FeeRate>,
}

impl VenueFee {
    pub fn verified_taker(&self) -> Option<Decimal> {
        self.taker.as_ref().filter(|f| f.verified).map(|f| f.rate)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Opportunity {
    pub kind: String,
    pub start_asset: String,
    pub end_asset: String,
    pub venue_buy: Option<String>,
    pub venue_sell: Option<String>,
    pub legs: Vec<RouteLeg>,
    pub input_amount: Decimal,
    pub output_amount: Decimal,
    pub net_return_pct: Decimal,
    pub books_received_at_ms: Vec<i64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RouteLeg {
    pub venue: String,
    pub symbol: String,
    pub from_asset: String,
    pub to_asset: String,
    pub reference_rate: Decimal,
    pub taker_fee: Decimal,
}

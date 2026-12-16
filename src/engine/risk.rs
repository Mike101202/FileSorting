use crate::engine::{treasury::Treasury, Book, BookHealth};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

/// Risk limits are expressed in the quote/settlement asset supplied to
/// `assess`. A zero or negative hard limit is deliberately invalid when the
/// stop switch is released: it never means "unlimited".
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RiskConfig {
    pub stop_new_trades: bool,
    pub max_book_age_ms: i64,
    pub min_net_return_pct: Decimal,
    pub max_route_notional: Decimal,
    /// Maximum proposed notional on one venue, measured in `asset`.
    pub max_single_venue_exposure: Decimal,
}
impl Default for RiskConfig {
    fn default() -> Self {
        Self {
            stop_new_trades: true,
            max_book_age_ms: 1_000,
            min_net_return_pct: Decimal::ZERO,
            max_route_notional: Decimal::ZERO,
            max_single_venue_exposure: Decimal::ZERO,
        }
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct GateDecision {
    pub approved: bool,
    pub reasons: Vec<String>,
}
pub fn assess(
    books: &[&Book],
    treasury: &Treasury,
    venue: &str,
    asset: &str,
    required: Decimal,
    fee_verified: bool,
    net_return_pct: Decimal,
    notional: Decimal,
    cfg: &RiskConfig,
    now_ms: i64,
) -> GateDecision {
    let mut reasons = Vec::new();
    if cfg.stop_new_trades {
        reasons.push("persistent stop-new-trades is active".into());
    }
    if !fee_verified {
        reasons.push("fee is unknown or unverified".into());
    }
    if net_return_pct < cfg.min_net_return_pct {
        reasons.push("net return below configured minimum".into());
    }
    if cfg.max_route_notional <= Decimal::ZERO {
        reasons.push("maximum route notional is unset or invalid; trading fails closed".into());
    } else if notional <= Decimal::ZERO || notional > cfg.max_route_notional {
        reasons.push("route notional is non-positive or exceeds maximum".into());
    }
    if cfg.max_single_venue_exposure <= Decimal::ZERO {
        reasons.push("maximum single-venue exposure is unset or invalid; trading fails closed".into());
    } else if notional > cfg.max_single_venue_exposure {
        reasons.push("proposed notional exceeds maximum single-venue exposure".into());
    }
    if cfg.max_book_age_ms <= 0 {
        reasons.push("maximum book age is unset or invalid".into());
    }
    if required > Decimal::ZERO && !treasury.can_fund(venue, asset, required) {
        reasons.push("insufficient pre-positioned balance".into());
    }
    for b in books {
        if b.health != BookHealth::Online {
            reasons.push(format!(
                "{} {} is not online",
                b.market.venue, b.market.native_symbol
            ));
        }
        if b.received_at_ms > now_ms {
            reasons.push(format!(
                "{} {} has a future receive timestamp",
                b.market.venue, b.market.native_symbol
            ));
        } else if now_ms.saturating_sub(b.received_at_ms) > cfg.max_book_age_ms {
            reasons.push(format!(
                "{} {} is stale",
                b.market.venue, b.market.native_symbol
            ));
        }
        if b.bids.is_empty() || b.asks.is_empty() {
            reasons.push(format!(
                "{} {} has incomplete depth",
                b.market.venue, b.market.native_symbol
            ));
        }
    }
    GateDecision { approved: reasons.is_empty(), reasons }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::{Level, MarketKey};

    fn d(value: &str) -> Decimal {
        value.parse().unwrap()
    }

    #[test]
    fn future_dated_book_fails_the_risk_gate() {
        let book = Book {
            market: MarketKey {
                venue: "venue".into(),
                native_symbol: "BTC/USDT".into(),
                base: "BTC".into(),
                quote: "USDT".into(),
            },
            bids: vec![Level { price: d("99"), amount: d("1") }],
            asks: vec![Level { price: d("100"), amount: d("1") }],
            received_at_ms: 1_001,
            sequence: Some(1),
            health: BookHealth::Online,
        };
        let config = RiskConfig {
            stop_new_trades: false,
            max_book_age_ms: 1_000,
            min_net_return_pct: Decimal::ZERO,
            max_route_notional: d("1000"),
            max_single_venue_exposure: d("1000"),
        };
        let decision = assess(
            &[&book],
            &Treasury::default(),
            "venue",
            "USDT",
            Decimal::ZERO,
            true,
            Decimal::ONE,
            d("100"),
            &config,
            1_000,
        );
        assert!(!decision.approved);
        assert!(decision
            .reasons
            .iter()
            .any(|reason| reason.contains("future receive timestamp")));
    }
}

use crate::engine::Book;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Shock {
    pub venue: String,
    pub market: String,
    pub base: String,
    pub quote: String,
    pub previous_mid: Decimal,
    pub current_mid: Decimal,
    pub change_pct: Decimal,
    pub direction: String,
    pub exchange_ts_ms: Option<i64>,
    pub received_ts_ms: i64,
}

#[derive(Clone, Debug)]
pub struct RippleConfig {
    pub shock_threshold_pct: Decimal,
    pub max_book_age_ms: i64,
}
impl Default for RippleConfig {
    fn default() -> Self {
        Self {
            shock_threshold_pct: Decimal::from(1),
            max_book_age_ms: 2_000,
        }
    }
}

/// Independent event detector. Feed it validated book updates from its own bounded
/// consumer; never run statistical work on the market-data ingestion task.
#[derive(Default)]
pub struct RippleEngine {
    previous: BTreeMap<(String, String), Decimal>,
}
impl RippleEngine {
    pub fn on_book(&mut self, book: &Book, now_ms: i64, cfg: &RippleConfig) -> Option<Shock> {
        if book.validate(cfg.max_book_age_ms, now_ms).is_err() {
            return None;
        }
        let bid = book.bids.first()?.price;
        let ask = book.asks.first()?.price;
        let mid = (bid + ask) / Decimal::from(2);
        let key = (book.market.venue.clone(), book.market.native_symbol.clone());
        let Some(old) = self.previous.get(&key).copied() else {
            self.previous.insert(key, mid);
            return None;
        };
        if old <= Decimal::ZERO {
            self.previous.insert(key, mid);
            return None;
        }
        let pct = (mid - old) / old * Decimal::from(100);
        if pct.abs() < cfg.shock_threshold_pct {
            // Keep the last shock baseline so small consecutive moves accumulate.
            return None;
        }
        self.previous.insert(key, mid);
        Some(Shock {
            venue: book.market.venue.clone(),
            market: book.market.native_symbol.clone(),
            base: book.market.base.clone(),
            quote: book.market.quote.clone(),
            previous_mid: old,
            current_mid: mid,
            change_pct: pct,
            direction: if pct > Decimal::ZERO { "up" } else { "down" }.into(),
            exchange_ts_ms: None,
            received_ts_ms: book.received_at_ms,
        })
    }
    pub fn tracked_markets(&self) -> usize {
        self.previous.len()
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RippleResponse {
    pub response_type: String,
    pub root_venue: String,
    pub root_market: String,
    pub target_venue: String,
    pub target_market: String,
    pub lag_ms: i64,
    pub root_change_pct: Decimal,
    pub target_change_pct: Decimal,
    pub expected_relation: String,
    pub actual_relation: String,
    pub root_fee_rate: Option<Decimal>,
    pub target_fee_rate: Option<Decimal>,
}
#[derive(Clone)]
struct TimedShock {
    shock: Shock,
    base: String,
    quote: String,
    fee_rate: Option<Decimal>,
}
#[derive(Default)]
pub struct RippleStudy {
    recent: Vec<TimedShock>,
}
impl RippleStudy {
    pub fn ingest(
        &mut self,
        shock: Shock,
        base: &str,
        quote: &str,
        fee_rate: Option<Decimal>,
        window_ms: i64,
    ) -> Vec<RippleResponse> {
        let now = shock.received_ts_ms;
        self.recent.retain(|x| {
            now.saturating_sub(x.shock.received_ts_ms) <= window_ms && now >= x.shock.received_ts_ms
        });
        let mut out = Vec::new();
        let stable = matches!(
            quote,
            "USDT" | "USDC" | "DAI" | "FDUSD" | "TUSD" | "USDE" | "USDS" | "USD1" | "PYUSD"
        );
        if base == "BTC" && stable {
            // BTC/stablecoin markets are often the leading signal. Compare a
            // venue's first reaction with earlier reactions on every other
            // venue before adding this shock to the rolling window.
            let mut first_by_venue: BTreeMap<String, TimedShock> = BTreeMap::new();
            for root in self.recent.iter().filter(|r| {
                r.base == base
                    && r.quote == quote
                    && r.shock.venue != shock.venue
                    && r.shock.direction == shock.direction
                    && now >= r.shock.received_ts_ms
            }) {
                let venue = root.shock.venue.clone();
                let replace = first_by_venue.get(&venue).is_none_or(|existing| {
                    root.shock.received_ts_ms < existing.shock.received_ts_ms
                });
                if replace {
                    first_by_venue.insert(venue, root.clone());
                }
            }
            for root in first_by_venue.values() {
                out.push(RippleResponse {
                    response_type: "cross_venue_lag".into(),
                    root_venue: root.shock.venue.clone(),
                    root_market: root.shock.market.clone(),
                    target_venue: shock.venue.clone(),
                    target_market: shock.market.clone(),
                    lag_ms: now - root.shock.received_ts_ms,
                    root_change_pct: root.shock.change_pct,
                    target_change_pct: shock.change_pct,
                    expected_relation: "same_direction".into(),
                    actual_relation: shock.direction.clone(),
                    root_fee_rate: root.fee_rate,
                    target_fee_rate: fee_rate,
                });
            }
            self.recent.push(TimedShock {
                shock: shock.clone(),
                base: base.into(),
                quote: quote.into(),
                fee_rate,
            });
        } else {
            // BTC-denominated altcoin markets should often move inversely to a BTC/stablecoin shock.
            if quote == "BTC" && base != "BTC" {
                if let Some(root) = self
                    .recent
                    .iter()
                    .filter(|r| r.base == "BTC" && now >= r.shock.received_ts_ms)
                    .min_by_key(|r| now - r.shock.received_ts_ms)
                {
                    let expected = if root.shock.direction == "up" {
                        "down"
                    } else {
                        "up"
                    };
                    out.push(RippleResponse {
                        response_type: "btc_to_alt_btc_pair".into(),
                        root_venue: root.shock.venue.clone(),
                        root_market: root.shock.market.clone(),
                        target_venue: shock.venue.clone(),
                        target_market: shock.market.clone(),
                        lag_ms: now - root.shock.received_ts_ms,
                        root_change_pct: root.shock.change_pct,
                        target_change_pct: shock.change_pct,
                        expected_relation: expected.into(),
                        actual_relation: shock.direction.clone(),
                        root_fee_rate: root.fee_rate,
                        target_fee_rate: fee_rate,
                    });
                }
            }
            if stable && base != "BTC" {
                if let Some(root) = self
                    .recent
                    .iter()
                    .filter(|r| r.base == "BTC" && now >= r.shock.received_ts_ms)
                    .min_by_key(|r| now - r.shock.received_ts_ms)
                {
                    out.push(RippleResponse {
                        response_type: "btc_to_alt_stable_pair".into(),
                        root_venue: root.shock.venue.clone(),
                        root_market: root.shock.market.clone(),
                        target_venue: shock.venue.clone(),
                        target_market: shock.market.clone(),
                        lag_ms: now - root.shock.received_ts_ms,
                        root_change_pct: root.shock.change_pct,
                        target_change_pct: shock.change_pct,
                        expected_relation: "empirical".into(),
                        actual_relation: shock.direction.clone(),
                        root_fee_rate: root.fee_rate,
                        target_fee_rate: fee_rate,
                    });
                }
            }
            // Compare the same canonical market's response time between venues. This is the
            // empirical basis for testing whether higher-fee venues react later.
            // Keep one earliest preceding reaction per source venue. Emitting all
            // pairwise venue lags is more useful than comparing only with the nearest
            // preceding update, which can hide the actual leader of a market move.
            let mut first_by_venue: BTreeMap<String, TimedShock> = BTreeMap::new();
            for root in self.recent.iter().filter(|r| {
                r.base == base
                    && r.quote == quote
                    && r.shock.venue != shock.venue
                    && r.shock.direction == shock.direction
                    && now >= r.shock.received_ts_ms
            }) {
                let venue = root.shock.venue.clone();
                let replace = first_by_venue.get(&venue).is_none_or(|existing| {
                    root.shock.received_ts_ms < existing.shock.received_ts_ms
                });
                if replace {
                    first_by_venue.insert(venue, root.clone());
                }
            }
            for root in first_by_venue.values() {
                out.push(RippleResponse {
                    response_type: "cross_venue_lag".into(),
                    root_venue: root.shock.venue.clone(),
                    root_market: root.shock.market.clone(),
                    target_venue: shock.venue.clone(),
                    target_market: shock.market.clone(),
                    lag_ms: now - root.shock.received_ts_ms,
                    root_change_pct: root.shock.change_pct,
                    target_change_pct: shock.change_pct,
                    expected_relation: "same_direction".into(),
                    actual_relation: shock.direction.clone(),
                    root_fee_rate: root.fee_rate,
                    target_fee_rate: fee_rate,
                });
            }
            self.recent.push(TimedShock {
                shock,
                base: base.into(),
                quote: quote.into(),
                fee_rate,
            });
        }
        out
    }
}

#[cfg(test)]
mod cross_venue_lag_tests {
    use super::*;
    fn shock(venue: &str, received: i64) -> Shock {
        Shock {
            venue: venue.into(),
            market: "ETH/USDT".into(),
            base: "ETH".into(),
            quote: "USDT".into(),
            previous_mid: Decimal::from(100),
            current_mid: Decimal::from(101),
            change_pct: Decimal::ONE,
            direction: "up".into(),
            exchange_ts_ms: None,
            received_ts_ms: received,
        }
    }
    #[test]
    fn small_book_moves_accumulate_until_the_shock_threshold_is_crossed() {
        let mut detector = RippleEngine::default();
        let cfg = RippleConfig {
            shock_threshold_pct: "0.35".parse().unwrap(),
            max_book_age_ms: 2_000,
        };
        let mut book = Book {
            market: crate::engine::MarketKey {
                venue: "venue_a".into(),
                native_symbol: "BTC/USDT".into(),
                base: "BTC".into(),
                quote: "USDT".into(),
            },
            bids: vec![crate::engine::Level {
                price: "99.99".parse().unwrap(),
                amount: Decimal::ONE,
            }],
            asks: vec![crate::engine::Level {
                price: "100.01".parse().unwrap(),
                amount: Decimal::ONE,
            }],
            received_at_ms: 1_000,
            sequence: Some(1),
            health: crate::engine::BookHealth::Online,
        };
        assert!(detector.on_book(&book, 1_000, &cfg).is_none());
        for (sequence, price) in [(2, "100.10"), (3, "100.20"), (4, "100.30")] {
            let mid: Decimal = price.parse().unwrap();
            book.bids[0].price = mid - "0.01".parse::<Decimal>().unwrap();
            book.asks[0].price = mid + "0.01".parse::<Decimal>().unwrap();
            book.received_at_ms += 100;
            book.sequence = Some(sequence);
            assert!(detector.on_book(&book, book.received_at_ms, &cfg).is_none());
        }
        book.bids[0].price = "100.39".parse().unwrap();
        book.asks[0].price = "100.41".parse().unwrap();
        book.received_at_ms += 100;
        book.sequence = Some(5);
        let shock = detector.on_book(&book, book.received_at_ms, &cfg).unwrap();
        assert!(shock.change_pct > "0.35".parse().unwrap());
        assert_eq!(shock.previous_mid, Decimal::from(100));
        assert_eq!(shock.current_mid, "100.40".parse().unwrap());
        // The baseline resets only after a shock, preventing duplicate emission
        // for the same cumulative move on the next unchanged update.
        book.received_at_ms += 100;
        book.sequence = Some(6);
        assert!(detector.on_book(&book, book.received_at_ms, &cfg).is_none());
    }

    #[test]
    fn measures_cross_venue_lag_for_btc_stablecoin_leading_markets() {
        let mut study = RippleStudy::default();
        let mut root = shock("venue_a", 1_000);
        root.market = "BTC/USDT".into();
        study.ingest(
            root,
            "BTC",
            "USDT",
            Some("0.001".parse().unwrap()),
            60_000,
        );
        let mut target = shock("venue_b", 1_075);
        target.market = "BTC/USDT".into();
        let responses = study.ingest(
            target,
            "BTC",
            "USDT",
            Some("0.002".parse().unwrap()),
            60_000,
        );
        let lag = responses
            .iter()
            .find(|response| response.response_type == "cross_venue_lag")
            .expect("BTC/stablecoin venue reaction should be measured");
        assert_eq!(lag.root_venue, "venue_a");
        assert_eq!(lag.target_venue, "venue_b");
        assert_eq!(lag.lag_ms, 75);
        assert_eq!(lag.root_fee_rate, Some("0.001".parse().unwrap()));
        assert_eq!(lag.target_fee_rate, Some("0.002".parse().unwrap()));
    }

    #[test]
    fn emits_pairwise_lags_from_each_source_venue_using_its_first_reaction() {
        let mut study = RippleStudy::default();
        study.ingest(
            shock("venue_a", 1_000),
            "ETH",
            "USDT",
            Some("0.001".parse().unwrap()),
            60_000,
        );
        study.ingest(
            shock("venue_a", 1_020),
            "ETH",
            "USDT",
            Some("0.001".parse().unwrap()),
            60_000,
        );
        study.ingest(
            shock("venue_b", 1_050),
            "ETH",
            "USDT",
            Some("0.002".parse().unwrap()),
            60_000,
        );
        let responses = study.ingest(
            shock("venue_c", 1_100),
            "ETH",
            "USDT",
            Some("0.003".parse().unwrap()),
            60_000,
        );
        let lags: BTreeMap<String, i64> = responses
            .into_iter()
            .filter(|r| r.response_type == "cross_venue_lag")
            .map(|r| (r.root_venue, r.lag_ms))
            .collect();
        assert_eq!(lags.get("venue_a"), Some(&100));
        assert_eq!(lags.get("venue_b"), Some(&50));
    }
}

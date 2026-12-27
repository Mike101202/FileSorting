//! PaperTrade bounce scoring.
//!
//! A bounce is a separately requested order-book read made after an initial
//! Explorer opportunity. The caller supplies the canonical-direction gap
//! calculated from the completed bounce read(s), plus the exact native market
//! identity for the venue whose row is being scored.
use crate::engine::explorer::{NativeMarket, PairKey};
use rust_decimal::prelude::ToPrimitive;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct BounceScoreRow {
    pub pair: PairKey,
    pub venue: String,
    pub points: i64,
    pub positive_points: i64,
    pub negative_points: i64,
    pub successful_bounces: u64,
    /// Mean elapsed milliseconds from initial opportunity receipt to bounce receipt.
    pub average_bounce_ms: u64,
    pub total_bounce_ms: u128,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct BounceRecord {
    pub pair: PairKey,
    pub venue: String,
    pub native_market: NativeMarket,
    /// Signed gap in percentage points, expressed in canonical alphabetical pair direction.
    pub canonical_gap_pct: Decimal,
    pub minimum_gap_pct: Decimal,
    pub initial_opportunity_received_at_ms: i64,
    pub bounce_received_at_ms: i64,
    pub awarded_points: i64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct PaperTradeScoreboard {
    rows: BTreeMap<(PairKey, String), BounceScoreRow>,
    #[serde(default)]
    records: Vec<BounceRecord>,
}

impl PaperTradeScoreboard {
    pub fn clear(&mut self) {
        self.rows.clear();
        self.records.clear();
    }

    pub fn rows(&self) -> Vec<BounceScoreRow> {
        self.rows.values().cloned().collect()
    }

    pub fn records(&self) -> &[BounceRecord] {
        &self.records
    }

    /// Record one completed venue bounce. canonical_gap_pct must be recomputed
    /// from the requested fresh order-book reading(s), not copied from the
    /// initial opportunity. The score threshold is read from the live UI config.
    ///
    /// Each 0.01 percentage-point improvement beyond the configured minimum
    /// earns one point. A native market whose base/quote is reversed relative
    /// to the alphabetical canonical pair has its score sign inverted.
    pub fn record_bounce(
        &mut self,
        pair: PairKey,
        venue: impl Into<String>,
        native_market: NativeMarket,
        canonical_gap_pct: Decimal,
        minimum_gap_pct: Decimal,
        initial_opportunity_received_at_ms: i64,
        bounce_received_at_ms: i64,
    ) -> Result<BounceRecord, String> {
        if minimum_gap_pct < Decimal::ZERO {
            return Err("minimum gap cannot be negative".into());
        }
        if initial_opportunity_received_at_ms < 0
            || bounce_received_at_ms < initial_opportunity_received_at_ms
        {
            return Err("bounce receipt time precedes the initial opportunity".into());
        }
        let elapsed = (bounce_received_at_ms - initial_opportunity_received_at_ms) as u64;
        let excess = canonical_gap_pct.abs() - minimum_gap_pct;
        let magnitude = if excess <= Decimal::ZERO {
            0
        } else {
            (excess * Decimal::from(100)).floor().to_i64()
                .ok_or_else(|| "bounce score is outside the supported integer range".to_string())?
        };
        let canonical_points = if canonical_gap_pct < Decimal::ZERO {
            -magnitude
        } else {
            magnitude
        };
        let awarded_points = if native_market.reversed {
            -canonical_points
        } else {
            canonical_points
        };
        let venue = venue.into();
        let key = (pair.clone(), venue.clone());
        let row = self.rows.entry(key).or_insert_with(|| BounceScoreRow {
            pair: pair.clone(),
            venue: venue.clone(),
            points: 0,
            positive_points: 0,
            negative_points: 0,
            successful_bounces: 0,
            average_bounce_ms: 0,
            total_bounce_ms: 0,
        });
        row.points += awarded_points;
        if awarded_points > 0 {
            row.positive_points += awarded_points;
        } else if awarded_points < 0 {
            row.negative_points += awarded_points;
        }
        row.successful_bounces += 1;
        row.total_bounce_ms += elapsed as u128;
        row.average_bounce_ms =
            (row.total_bounce_ms / row.successful_bounces as u128).min(u64::MAX as u128) as u64;

        let record = BounceRecord {
            pair,
            venue,
            native_market,
            canonical_gap_pct,
            minimum_gap_pct,
            initial_opportunity_received_at_ms,
            bounce_received_at_ms,
            awarded_points,
        };
        self.records.push(record.clone());
        Ok(record)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pair() -> PairKey { PairKey::new("BTC", "ETH") }
    fn native(reversed: bool) -> NativeMarket {
        NativeMarket {
            symbol: if reversed { "ETH/BTC" } else { "BTC/ETH" }.into(),
            base: if reversed { "ETH" } else { "BTC" }.into(),
            quote: if reversed { "BTC" } else { "ETH" }.into(),
            reversed,
        }
    }
    fn d(value: &str) -> Decimal { value.parse().unwrap() }

    #[test]
    fn points_are_based_on_bounce_excess_over_the_live_cutoff() {
        let mut board = PaperTradeScoreboard::default();
        let cases = [("0.19", 0), ("0.20", 0), ("0.21", 1), ("0.30", 10)];
        for (gap, expected) in cases {
            let row = board.record_bounce(
                pair(), "bitrue", native(false), d(gap), d("0.20"), 1_000, 1_250
            ).unwrap();
            assert_eq!(row.awarded_points, expected);
        }
    }

    #[test]
    fn negative_bounce_awards_negative_points() {
        let mut board = PaperTradeScoreboard::default();
        let row = board.record_bounce(
            pair(), "bitrue", native(false), d("-0.30"), d("0.20"), 1_000, 1_100
        ).unwrap();
        assert_eq!(row.awarded_points, -10);
    }

    #[test]
    fn reversed_native_pair_inverts_the_score_sign() {
        let mut board = PaperTradeScoreboard::default();
        let normal = board.record_bounce(
            pair(), "bitrue", native(false), d("0.30"), d("0.20"), 1_000, 1_100
        ).unwrap();
        let reversed = board.record_bounce(
            pair(), "bitfinex", native(true), d("0.30"), d("0.20"), 1_000, 1_100
        ).unwrap();
        assert_eq!(normal.awarded_points, 10);
        assert_eq!(reversed.awarded_points, -10);
    }

    #[test]
    fn average_bounce_time_is_independent_per_pair_and_venue() {
        let mut board = PaperTradeScoreboard::default();
        board.record_bounce(
            pair(), "bitrue", native(false), d("0.21"), d("0.20"), 1_000, 1_200
        ).unwrap();
        board.record_bounce(
            pair(), "bitrue", native(false), d("0.19"), d("0.20"), 2_000, 2_400
        ).unwrap();
        board.record_bounce(
            pair(), "bitfinex", native(true), d("0.21"), d("0.20"), 1_000, 1_500
        ).unwrap();
        let rows = board.rows();
        let bitrue = rows.iter().find(|row| row.venue == "bitrue").unwrap();
        let bitfinex = rows.iter().find(|row| row.venue == "bitfinex").unwrap();
        assert_eq!(bitrue.average_bounce_ms, 300);
        assert_eq!(bitrue.successful_bounces, 2);
        assert_eq!(bitfinex.average_bounce_ms, 500);
        assert_eq!(bitfinex.successful_bounces, 1);
    }

    #[test]
    fn invalid_timestamp_is_rejected_without_scoring() {
        let mut board = PaperTradeScoreboard::default();
        assert!(board.record_bounce(
            pair(), "bitrue", native(false), d("0.30"), d("0.20"), 2_000, 1_999
        ).is_err());
        assert!(board.rows().is_empty());
    }
}

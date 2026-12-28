//! PaperTrade two-stage bounce scoring.
//!
//! The initial Explorer opportunity is only a trigger. Bounce 1 and Bounce 2
//! must each be based on a separately requested fresh exchange order-book read.
//! This module deliberately contains no cached-book fallback: its caller must
//! supply the gap calculated from the completed fresh request.

use crate::engine::explorer::{NativeMarket, PairKey};
use rust_decimal::prelude::ToPrimitive;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BounceStage {
    First,
    Second,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OpportunityTrend {
    Improving,
    Holding,
    Closing,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct BounceScoreRow {
    pub pair: PairKey,
    pub venue: String,
    /// Combined score from both bounce stages.
    pub points: i64,
    pub bounce1_points: i64,
    pub bounce2_points: i64,
    pub bounce1_positive_points: i64,
    pub bounce1_negative_points: i64,
    pub bounce2_positive_points: i64,
    pub bounce2_negative_points: i64,
    pub bounce1_readings: u64,
    pub bounce2_readings: u64,
    /// Average detection-to-receipt time, independently maintained by stage.
    pub bounce1_average_ms: u64,
    pub bounce2_average_ms: u64,
    /// Average signed, venue-normalized fresh gap, including below-cutoff readings.
    #[serde(default)]
    pub bounce1_average_gap_pct: Decimal,
    #[serde(default)]
    pub bounce2_average_gap_pct: Decimal,
    pub bounce1_total_ms: u128,
    pub bounce2_total_ms: u128,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct BounceRecord {
    /// Stable ID shared by both bounce stages for one initial opportunity.
    pub opportunity_id: String,
    pub pair: PairKey,
    pub venue: String,
    pub stage: BounceStage,
    pub native_market: NativeMarket,
    /// Signed gap in percentage points, in canonical alphabetical pair direction.
    pub canonical_gap_pct: Decimal,
    pub minimum_gap_pct: Decimal,
    pub initial_opportunity_received_at_ms: i64,
    pub bounce_received_at_ms: i64,
    pub elapsed_ms: u64,
    pub awarded_points: i64,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct BounceAttempt {
    pub opportunity_id: String,
    pub pair: PairKey,
    pub venue: String,
    pub stage: BounceStage,
    pub native_market: NativeMarket,
    pub completed_at_ms: i64,
    pub request_latency_ms: Option<u64>,
    pub success: bool,
    pub error: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct PaperTradeScoreboard {
    rows: BTreeMap<String, BounceScoreRow>,
    #[serde(default)]
    records: Vec<BounceRecord>,
    #[serde(default)]
    attempts: Vec<BounceAttempt>,
}

impl PaperTradeScoreboard {
    pub fn clear(&mut self) {
        self.rows.clear();
        self.records.clear();
        self.attempts.clear();
    }

    pub fn rows(&self) -> Vec<BounceScoreRow> {
        self.rows.values().cloned().collect()
    }

    pub fn records(&self) -> &[BounceRecord] {
        &self.records
    }

    pub fn attempts(&self) -> &[BounceAttempt] {
        &self.attempts
    }

    /// Register both venues as soon as an Explorer opportunity triggers PaperTrade.
    /// This keeps the pair visible even when a bounce request fails or returns no usable book.
    pub fn register_pair(&mut self, pair: PairKey, venue: impl Into<String>) {
        let venue = venue.into();
        let key = format!("{}:{}:{}", pair.base, pair.quote, venue);
        self.rows.entry(key).or_insert_with(|| BounceScoreRow {
            pair,
            venue,
            points: 0,
            bounce1_points: 0,
            bounce2_points: 0,
            bounce1_positive_points: 0,
            bounce1_negative_points: 0,
            bounce2_positive_points: 0,
            bounce2_negative_points: 0,
            bounce1_readings: 0,
            bounce2_readings: 0,
            bounce1_average_ms: 0,
            bounce2_average_ms: 0,
            bounce1_average_gap_pct: Decimal::ZERO,
            bounce2_average_gap_pct: Decimal::ZERO,
            bounce1_total_ms: 0,
            bounce2_total_ms: 0,
        });
    }

    /// Record every exchange-leg attempt, including failures and timeouts.
    /// Successful attempts are retained here as well as in the scored records,
    /// so the attempt totals can be reconciled with the scored reading totals.
    pub fn record_attempt(
        &mut self,
        opportunity_id: impl Into<String>,
        pair: PairKey,
        venue: impl Into<String>,
        stage: BounceStage,
        native_market: NativeMarket,
        completed_at_ms: i64,
        request_latency_ms: Option<u64>,
        error: Option<String>,
    ) {
        let attempt = BounceAttempt {
            opportunity_id: opportunity_id.into(),
            pair,
            venue: venue.into(),
            stage,
            native_market,
            completed_at_ms,
            request_latency_ms,
            success: error.is_none(),
            error,
        };
        self.attempts.push(attempt);
        if self.attempts.len() > 40_000 {
            let excess = self.attempts.len() - 40_000;
            self.attempts.drain(0..excess);
        }
    }

    /// Compare the two readings belonging to the same initial opportunity
    /// and exchange. This avoids comparing unrelated cumulative totals.
    pub fn trend_for_opportunity(
        &self,
        opportunity_id: &str,
        venue: &str,
    ) -> Option<OpportunityTrend> {
        let first = self.records.iter().find(|record| {
            record.opportunity_id == opportunity_id
                && record.venue == venue
                && record.stage == BounceStage::First
        })?;
        let second = self.records.iter().find(|record| {
            record.opportunity_id == opportunity_id
                && record.venue == venue
                && record.stage == BounceStage::Second
        })?;
        // Trend follows the actual fresh gaps, not awarded points. A pair of
        // below-cutoff readings can still be improving or closing.
        let first_gap = if first.native_market.reversed {
            -first.canonical_gap_pct
        } else {
            first.canonical_gap_pct
        };
        let second_gap = if second.native_market.reversed {
            -second.canonical_gap_pct
        } else {
            second.canonical_gap_pct
        };
        // A direction flip means the originally detected trade has closed.
        if first_gap != Decimal::ZERO
            && second_gap != Decimal::ZERO
            && (first_gap > Decimal::ZERO) != (second_gap > Decimal::ZERO)
        {
            return Some(OpportunityTrend::Closing);
        }
        let first_magnitude = first_gap.abs();
        let second_magnitude = second_gap.abs();
        Some(if second_magnitude > first_magnitude {
            OpportunityTrend::Improving
        } else if second_magnitude < first_magnitude {
            OpportunityTrend::Closing
        } else {
            OpportunityTrend::Holding
        })
    }

    /// Record one completed bounce stage. The caller must calculate
    /// canonical_gap_pct from that stage's fresh exchange response, not from
    /// the initial opportunity or the normal feed's cached order book.
    ///
    /// Each 0.01 percentage-point beyond the configured minimum earns one
    /// point. The score sign is inverted for a reversed native market so that
    /// all rows use the same alphabetical canonical pair orientation.
    pub fn record_bounce(
        &mut self,
        opportunity_id: impl Into<String>,
        stage: BounceStage,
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
        let elapsed_ms = (bounce_received_at_ms - initial_opportunity_received_at_ms) as u64;
        let excess = canonical_gap_pct.abs() - minimum_gap_pct;
        let magnitude = if excess <= Decimal::ZERO {
            0
        } else {
            (excess * Decimal::from(100)).floor().to_i64()
                .ok_or_else(|| "bounce score is outside the supported integer range".to_string())?
        };
        let canonical_points = if canonical_gap_pct < Decimal::ZERO { -magnitude } else { magnitude };
        let awarded_points = if native_market.reversed { -canonical_points } else { canonical_points };
        let venue = venue.into();
        let key = format!("{}:{}:{}", pair.base, pair.quote, venue);
        let row = self.rows.entry(key).or_insert_with(|| BounceScoreRow {
            pair: pair.clone(),
            venue: venue.clone(),
            points: 0,
            bounce1_points: 0,
            bounce2_points: 0,
            bounce1_positive_points: 0,
            bounce1_negative_points: 0,
            bounce2_positive_points: 0,
            bounce2_negative_points: 0,
            bounce1_readings: 0,
            bounce2_readings: 0,
            bounce1_average_ms: 0,
            bounce2_average_ms: 0,
            bounce1_average_gap_pct: Decimal::ZERO,
            bounce2_average_gap_pct: Decimal::ZERO,
            bounce1_total_ms: 0,
            bounce2_total_ms: 0,
        });

        let (stage_points, positive, negative, readings, total_ms, average_ms, average_gap_pct) = match stage {
            BounceStage::First => (
                &mut row.bounce1_points,
                &mut row.bounce1_positive_points,
                &mut row.bounce1_negative_points,
                &mut row.bounce1_readings,
                &mut row.bounce1_total_ms,
                &mut row.bounce1_average_ms,
                &mut row.bounce1_average_gap_pct,
            ),
            BounceStage::Second => (
                &mut row.bounce2_points,
                &mut row.bounce2_positive_points,
                &mut row.bounce2_negative_points,
                &mut row.bounce2_readings,
                &mut row.bounce2_total_ms,
                &mut row.bounce2_average_ms,
                &mut row.bounce2_average_gap_pct,
            ),
        };
        let directional_gap = if native_market.reversed { -canonical_gap_pct } else { canonical_gap_pct };
        *average_gap_pct = ((*average_gap_pct * Decimal::from(*readings)) + directional_gap)
            / Decimal::from(*readings + 1);
        *stage_points += awarded_points;
        if awarded_points > 0 {
            *positive += awarded_points;
        } else if awarded_points < 0 {
            *negative += awarded_points;
        }
        *readings += 1;
        *total_ms += elapsed_ms as u128;
        *average_ms = (*total_ms / *readings as u128).min(u64::MAX as u128) as u64;
        row.points = row.bounce1_points + row.bounce2_points;

        let record = BounceRecord {
            opportunity_id: opportunity_id.into(),
            pair,
            venue,
            stage,
            native_market,
            canonical_gap_pct,
            minimum_gap_pct,
            initial_opportunity_received_at_ms,
            bounce_received_at_ms,
            elapsed_ms,
            awarded_points,
        };
        self.records.push(record.clone());
        if self.records.len() > 20_000 {
            let excess = self.records.len() - 20_000;
            self.records.drain(0..excess);
        }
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
    fn opportunity_registration_creates_zero_score_rows_before_bounce_results() {
        let mut board = PaperTradeScoreboard::default();
        board.register_pair(pair(), "kucoin");
        board.register_pair(pair(), "toobit");
        let rows = board.rows();
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().all(|row| row.points == 0));
        assert!(rows.iter().all(|row| row.bounce1_readings == 0 && row.bounce2_readings == 0));
        // Re-registering the same opportunity route must not reset accumulated scores.
        board.register_pair(pair(), "kucoin");
        assert_eq!(board.rows().len(), 2);
    }

    #[test]
    fn failed_exchange_leg_attempts_are_retained_without_scoring() {
        let mut board = PaperTradeScoreboard::default();
        board.record_attempt(
            "opp-failed", pair(), "kucoin", BounceStage::First, native(false),
            1_250, None, Some("request timed out".into())
        );
        board.record_attempt(
            "opp-failed", pair(), "toobit", BounceStage::First, native(false),
            1_200, Some(100), None
        );
        assert_eq!(board.attempts().len(), 2);
        assert!(!board.attempts()[0].success);
        assert_eq!(board.attempts()[0].error.as_deref(), Some("request timed out"));
        assert!(board.attempts()[1].success);
        assert!(board.rows().is_empty());
    }

    #[test]
    fn each_bounce_stage_scores_against_the_live_cutoff_independently() {
        let mut board = PaperTradeScoreboard::default();
        for (stage, gap, expected) in [
            (BounceStage::First, "0.21", 1),
            (BounceStage::Second, "0.30", 10),
            (BounceStage::First, "0.20", 0),
            (BounceStage::Second, "0.19", 0),
        ] {
            let record = board.record_bounce(
                "opportunity-1", stage, pair(), "bitrue", native(false), d(gap), d("0.20"), 1_000, 1_250
            ).unwrap();
            assert_eq!(record.awarded_points, expected);
        }
        let rows = board.rows();
        let row = &rows[0];
        assert_eq!(row.bounce1_points, 1);
        assert_eq!(row.bounce2_points, 10);
        assert_eq!(row.points, 11);
        assert_eq!(row.bounce1_readings, 2);
        assert_eq!(row.bounce2_readings, 2);
    }

    #[test]
    fn second_bounce_lower_score_marks_opportunity_as_closing() {
        let mut board = PaperTradeScoreboard::default();
        board.record_bounce(
            "opportunity-2", BounceStage::First, pair(), "bitrue", native(false), d("0.30"), d("0.20"), 1_000, 1_100
        ).unwrap();
        board.record_bounce(
            "opportunity-2", BounceStage::Second, pair(), "bitrue", native(false), d("0.24"), d("0.20"), 1_000, 1_180
        ).unwrap();
        let rows = board.rows();
        let row = &rows[0];
        assert_eq!(row.bounce1_points, 10);
        assert_eq!(row.bounce2_points, 4);
        assert_eq!(board.trend_for_opportunity("opportunity-2", "bitrue"), Some(OpportunityTrend::Closing));
    }

    #[test]
    fn trend_detects_improving_holding_and_disappearing_opportunities() {
        let mut board = PaperTradeScoreboard::default();
        let p = pair();
        board.record_bounce("opp-a",BounceStage::First,p.clone(),"a",native(false),d("0.25"),d("0.20"),1_000,1_100).unwrap();
        board.record_bounce("opp-a",BounceStage::Second,p.clone(),"a",native(false),d("0.28"),d("0.20"),1_000,1_200).unwrap();
        board.record_bounce("opp-b",BounceStage::First,p.clone(),"b",native(false),d("0.25"),d("0.20"),1_000,1_100).unwrap();
        board.record_bounce("opp-b",BounceStage::Second,p.clone(),"b",native(false),d("0.25"),d("0.20"),1_000,1_200).unwrap();
        board.record_bounce("opp-c",BounceStage::First,p.clone(),"c",native(false),d("0.25"),d("0.20"),1_000,1_100).unwrap();
        board.record_bounce("opp-c",BounceStage::Second,p,"c",native(false),d("0.19"),d("0.20"),1_000,1_200).unwrap();
        assert_eq!(board.trend_for_opportunity("opp-a","a"),Some(OpportunityTrend::Improving));
        assert_eq!(board.trend_for_opportunity("opp-b","b"),Some(OpportunityTrend::Holding));
        assert_eq!(board.trend_for_opportunity("opp-c","c"),Some(OpportunityTrend::Closing));
    }

    #[test]
    fn subthreshold_readings_still_determine_trend() {
        let mut board = PaperTradeScoreboard::default();
        board.record_bounce(
            "opp-subthreshold", BounceStage::First, pair(), "a", native(false),
            d("0.19"), d("0.20"), 1_000, 1_100
        ).unwrap();
        board.record_bounce(
            "opp-subthreshold", BounceStage::Second, pair(), "a", native(false),
            d("0.05"), d("0.20"), 1_000, 1_200
        ).unwrap();
        assert_eq!(
            board.trend_for_opportunity("opp-subthreshold", "a"),
            Some(OpportunityTrend::Closing)
        );
        let row = &board.rows()[0];
        assert_eq!(row.bounce1_points, 0);
        assert_eq!(row.bounce2_points, 0);
        assert_eq!(row.bounce1_average_gap_pct, d("0.19"));
        assert_eq!(row.bounce2_average_gap_pct, d("0.05"));
    }

    #[test]
    fn direction_flip_is_closing_for_the_initially_detected_opportunity() {
        let mut board = PaperTradeScoreboard::default();
        board.record_bounce(
            "opp-flip", BounceStage::First, pair(), "a", native(false),
            d("0.30"), d("0.20"), 1_000, 1_100
        ).unwrap();
        board.record_bounce(
            "opp-flip", BounceStage::Second, pair(), "a", native(false),
            d("-0.30"), d("0.20"), 1_000, 1_200
        ).unwrap();
        assert_eq!(
            board.trend_for_opportunity("opp-flip", "a"),
            Some(OpportunityTrend::Closing)
        );
    }

    #[test]
    fn negative_and_reversed_pair_scores_keep_canonical_direction() {
        let mut board=PaperTradeScoreboard::default();
        let normal=board.record_bounce("opportunity-3",BounceStage::First,pair(),"bitrue",native(false),d("-0.30"),d("0.20"),1_000,1_100).unwrap();
        let reversed=board.record_bounce("opportunity-3",BounceStage::First,pair(),"bitfinex",native(true),d("0.30"),d("0.20"),1_000,1_100).unwrap();
        assert_eq!(normal.awarded_points,-10);
        assert_eq!(reversed.awarded_points,-10);
    }

    #[test]
    fn stage_response_times_are_averaged_separately_including_zero_score_reads() {
        let mut board=PaperTradeScoreboard::default();
        board.record_bounce("opportunity-4",BounceStage::First,pair(),"bitrue",native(false),d("0.21"),d("0.20"),1_000,1_200).unwrap();
        board.record_bounce("opportunity-5",BounceStage::First,pair(),"bitrue",native(false),d("0.19"),d("0.20"),2_000,2_400).unwrap();
        board.record_bounce("opportunity-4",BounceStage::Second,pair(),"bitrue",native(false),d("0.30"),d("0.20"),1_000,1_500).unwrap();
        let rows=board.rows();
        let row=&rows[0];
        assert_eq!(row.bounce1_average_ms,300);
        assert_eq!(row.bounce2_average_ms,500);
        assert_eq!(row.bounce1_readings,2);
        assert_eq!(row.bounce2_readings,1);
    }

    #[test]
    fn invalid_timestamp_is_rejected_without_scoring() {
        let mut board=PaperTradeScoreboard::default();
        assert!(board.record_bounce("bad-time",BounceStage::First,pair(),"bitrue",native(false),d("0.30"),d("0.20"),2_000,1_999).is_err());
        assert!(board.rows().is_empty());
    }
}

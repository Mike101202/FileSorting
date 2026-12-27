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
    pub bounce1_total_ms: u128,
    pub bounce2_total_ms: u128,
}

impl BounceScoreRow {
    /// Change in signed score from Bounce 1 to Bounce 2.
    pub fn score_change(&self) -> i64 {
        self.bounce2_points - self.bounce1_points
    }

    /// Compare the absolute surviving opportunity scores. A zero second score
    /// means the opportunity no longer meets the configured minimum gap.
    pub fn trend(&self) -> Option<OpportunityTrend> {
        if self.bounce1_readings == 0 || self.bounce2_readings == 0 {
            return None;
        }
        let first = self.bounce1_points.unsigned_abs();
        let second = self.bounce2_points.unsigned_abs();
        Some(if second > first {
            OpportunityTrend::Improving
        } else if second < first {
            OpportunityTrend::Closing
        } else {
            OpportunityTrend::Holding
        })
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct BounceRecord {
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

    /// Record one completed bounce stage. The caller must calculate
    /// canonical_gap_pct from that stage's fresh exchange response, not from
    /// the initial opportunity or the normal feed's cached order book.
    ///
    /// Each 0.01 percentage-point beyond the configured minimum earns one
    /// point. The score sign is inverted for a reversed native market so that
    /// all rows use the same alphabetical canonical pair orientation.
    pub fn record_bounce(
        &mut self,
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
        let key = (pair.clone(), venue.clone());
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
            bounce1_total_ms: 0,
            bounce2_total_ms: 0,
        });

        let (stage_points, positive, negative, readings, total_ms, average_ms) = match stage {
            BounceStage::First => (
                &mut row.bounce1_points,
                &mut row.bounce1_positive_points,
                &mut row.bounce1_negative_points,
                &mut row.bounce1_readings,
                &mut row.bounce1_total_ms,
                &mut row.bounce1_average_ms,
            ),
            BounceStage::Second => (
                &mut row.bounce2_points,
                &mut row.bounce2_positive_points,
                &mut row.bounce2_negative_points,
                &mut row.bounce2_readings,
                &mut row.bounce2_total_ms,
                &mut row.bounce2_average_ms,
            ),
        };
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
    fn each_bounce_stage_scores_against_the_live_cutoff_independently() {
        let mut board = PaperTradeScoreboard::default();
        for (stage, gap, expected) in [
            (BounceStage::First, "0.21", 1),
            (BounceStage::Second, "0.30", 10),
            (BounceStage::First, "0.20", 0),
            (BounceStage::Second, "0.19", 0),
        ] {
            let record = board.record_bounce(
                stage, pair(), "bitrue", native(false), d(gap), d("0.20"), 1_000, 1_250
            ).unwrap();
            assert_eq!(record.awarded_points, expected);
        }
        let row = &board.rows()[0];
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
            BounceStage::First, pair(), "bitrue", native(false), d("0.30"), d("0.20"), 1_000, 1_100
        ).unwrap();
        board.record_bounce(
            BounceStage::Second, pair(), "bitrue", native(false), d("0.24"), d("0.20"), 1_000, 1_180
        ).unwrap();
        let row = &board.rows()[0];
        assert_eq!(row.bounce1_points, 10);
        assert_eq!(row.bounce2_points, 4);
        assert_eq!(row.score_change(), -6);
        assert_eq!(row.trend(), Some(OpportunityTrend::Closing));
    }

    #[test]
    fn trend_detects_improving_holding_and_disappearing_opportunities() {
        let mut board = PaperTradeScoreboard::default();
        let p = pair();
        board.record_bounce(BounceStage::First,p.clone(),"a",native(false),d("0.25"),d("0.20"),1_000,1_100).unwrap();
        board.record_bounce(BounceStage::Second,p.clone(),"a",native(false),d("0.28"),d("0.20"),1_000,1_200).unwrap();
        board.record_bounce(BounceStage::First,p.clone(),"b",native(false),d("0.25"),d("0.20"),1_000,1_100).unwrap();
        board.record_bounce(BounceStage::Second,p.clone(),"b",native(false),d("0.25"),d("0.20"),1_000,1_200).unwrap();
        board.record_bounce(BounceStage::First,p.clone(),"c",native(false),d("0.25"),d("0.20"),1_000,1_100).unwrap();
        board.record_bounce(BounceStage::Second,p,"c",native(false),d("0.19"),d("0.20"),1_000,1_200).unwrap();
        let rows=board.rows();
        assert_eq!(rows.iter().find(|r|r.venue=="a").unwrap().trend(),Some(OpportunityTrend::Improving));
        assert_eq!(rows.iter().find(|r|r.venue=="b").unwrap().trend(),Some(OpportunityTrend::Holding));
        assert_eq!(rows.iter().find(|r|r.venue=="c").unwrap().trend(),Some(OpportunityTrend::Closing));
    }

    #[test]
    fn negative_and_reversed_pair_scores_keep_canonical_direction() {
        let mut board=PaperTradeScoreboard::default();
        let normal=board.record_bounce(BounceStage::First,pair(),"bitrue",native(false),d("-0.30"),d("0.20"),1_000,1_100).unwrap();
        let reversed=board.record_bounce(BounceStage::First,pair(),"bitfinex",native(true),d("0.30"),d("0.20"),1_000,1_100).unwrap();
        assert_eq!(normal.awarded_points,-10);
        assert_eq!(reversed.awarded_points,-10);
    }

    #[test]
    fn stage_response_times_are_averaged_separately_including_zero_score_reads() {
        let mut board=PaperTradeScoreboard::default();
        board.record_bounce(BounceStage::First,pair(),"bitrue",native(false),d("0.21"),d("0.20"),1_000,1_200).unwrap();
        board.record_bounce(BounceStage::First,pair(),"bitrue",native(false),d("0.19"),d("0.20"),2_000,2_400).unwrap();
        board.record_bounce(BounceStage::Second,pair(),"bitrue",native(false),d("0.30"),d("0.20"),1_000,1_500).unwrap();
        let row=&board.rows()[0];
        assert_eq!(row.bounce1_average_ms,300);
        assert_eq!(row.bounce2_average_ms,500);
        assert_eq!(row.bounce1_readings,2);
        assert_eq!(row.bounce2_readings,1);
    }

    #[test]
    fn invalid_timestamp_is_rejected_without_scoring() {
        let mut board=PaperTradeScoreboard::default();
        assert!(board.record_bounce(BounceStage::First,pair(),"bitrue",native(false),d("0.30"),d("0.20"),2_000,1_999).is_err());
        assert!(board.rows().is_empty());
    }
}

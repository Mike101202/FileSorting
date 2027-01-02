//! Scoreboard-driven seed scheduling for the Explorer route search.
//!
//! A seed is one direction of one canonical pair across an exact venue pair.
//! The scheduler owns the required 2-leg -> 3-leg -> bounce -> retry/retire
//! progression; it deliberately does not perform market evaluation itself.

use crate::engine::explorer::{NativeMarket, PairKey, PairOpportunity};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

pub const SEED_HISTORY_WINDOW_MS: i64 = 24 * 60 * 60 * 1_000;

#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd, Hash, Serialize, Deserialize)]
pub struct SeedId {
    pub pair: PairKey,
    pub buy_venue: String,
    pub sell_venue: String,
    pub buy_symbol: String,
    pub sell_symbol: String,
}

impl SeedId {
    pub fn from_opportunity(row: &PairOpportunity) -> Self {
        Self {
            pair: row.pair.clone(),
            buy_venue: row.buy_venue.to_ascii_lowercase(),
            sell_venue: row.sell_venue.to_ascii_lowercase(),
            buy_symbol: row.buy_market.symbol.to_ascii_uppercase(),
            sell_symbol: row.sell_market.symbol.to_ascii_uppercase(),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SeedStage {
    TwoLeg,
    ThreeLeg,
    Bounce,
    BounceRunning,
    RetryTwoLeg,
    Retired,
    Qualified,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct SeedWork {
    pub id: SeedId,
    pub pair: PairKey,
    pub buy_venue: String,
    pub sell_venue: String,
    pub buy_market: NativeMarket,
    pub sell_market: NativeMarket,
    pub last_gap_pct: rust_decimal::Decimal,
    /// Sum of the Explorer's per-award score contributions for this direction.
    pub historical_score: rust_decimal::Decimal,
    pub award_count: u32,
    pub awarded_at_ms: i64,
    pub stage: SeedStage,
    pub attempts: u32,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct SeedScheduler {
    pending: Vec<SeedWork>,
    retired_this_cycle: BTreeSet<SeedId>,
    qualified_this_cycle: BTreeSet<SeedId>,
    active: Option<SeedWork>,
    cycle_started_at_ms: i64,
}

impl SeedScheduler {
    /// Rebuild the pending queue from directional awards in the rolling 24h
    /// window. New awards are admitted even while older seeds remain queued.
    /// Repeated awards update the evidence timestamp/spread without duplicating
    /// the same exact pair/venue/direction/native-market identity.
    pub fn refresh_from_scoreboard(&mut self, awards: &[PairOpportunity], now_ms: i64) {
        let cutoff = now_ms.saturating_sub(SEED_HISTORY_WINDOW_MS);
        let mut merged = BTreeMap::<SeedId, SeedWork>::new();
        for row in awards.iter().filter(|row| row.awarded_at_ms >= cutoff && row.awarded_at_ms <= now_ms
            && !row.buy_venue.trim().is_empty() && !row.sell_venue.trim().is_empty()
            && !row.buy_market.symbol.trim().is_empty() && !row.sell_market.symbol.trim().is_empty()) {
            let id = SeedId::from_opportunity(row);
            if self.retired_this_cycle.contains(&id) || self.qualified_this_cycle.contains(&id) {
                continue;
            }
            let candidate = SeedWork {
                id: id.clone(),
                pair: row.pair.clone(),
                buy_venue: row.buy_venue.clone(),
                sell_venue: row.sell_venue.clone(),
                buy_market: row.buy_market.clone(),
                sell_market: row.sell_market.clone(),
                last_gap_pct: row.gap_pct,
                // Explorer stores the spread magnitude as positive for both directions.
                // Be defensive with restored/legacy rows that may carry a signed gap:
                // ranking must be symmetric for the forward and return direction.
                historical_score: (row.gap_pct.abs() - rust_decimal::Decimal::new(20, 2))
                    .max(rust_decimal::Decimal::ZERO) * rust_decimal::Decimal::from(10),
                award_count: 1,
                awarded_at_ms: row.awarded_at_ms,
                stage: SeedStage::TwoLeg,
                attempts: 0,
            };
            merged.entry(id).and_modify(|old| {
                old.award_count = old.award_count.saturating_add(1);
                old.historical_score += candidate.historical_score;
                if candidate.awarded_at_ms > old.awarded_at_ms {
                    old.last_gap_pct = candidate.last_gap_pct;
                    old.awarded_at_ms = candidate.awarded_at_ms;
                    old.buy_market = candidate.buy_market.clone();
                    old.sell_market = candidate.sell_market.clone();
                }
            }).or_insert(candidate);
        }
        let mut rows: Vec<_> = merged.into_values().collect();
        // Prioritize strongest recent spread evidence, then recency. Never
        // permanently suppress new or lower-ranked seeds.
        rows.sort_by(|a, b| b.historical_score.cmp(&a.historical_score)
            .then_with(|| b.award_count.cmp(&a.award_count))
            .then_with(|| b.last_gap_pct.cmp(&a.last_gap_pct))
            .then_with(|| b.awarded_at_ms.cmp(&a.awarded_at_ms))
            .then_with(|| a.id.cmp(&b.id)));
        let active_id = self.active.as_ref().map(|work| work.id.clone());
        self.pending = rows.into_iter()
            .filter(|work| active_id.as_ref() != Some(&work.id))
            .collect();
    }

    pub fn begin_cycle(&mut self, now_ms: i64) {
        self.cycle_started_at_ms = now_ms;
        self.retired_this_cycle.clear();
        self.qualified_this_cycle.clear();
        // Preserve an in-flight seed's current stage across Explorer scoreboard
        // intervals; only its per-cycle retired/qualified exclusions are reset.
    }

    pub fn next_seed(&mut self) -> Option<&SeedWork> {
        if self.active.is_none() {
            self.active = if self.pending.is_empty() { None } else { Some(self.pending.remove(0)) };
        }
        self.active.as_ref()
    }

    pub fn active(&self) -> Option<&SeedWork> { self.active.as_ref() }

    pub fn two_leg_result(&mut self, qualifies: bool) -> Option<SeedStage> {
        let work = self.active.as_mut()?;
        work.attempts = work.attempts.saturating_add(1);
        if qualifies {
            work.stage = SeedStage::Qualified;
            let id = work.id.clone();
            self.qualified_this_cycle.insert(id);
            self.active = None;
            Some(SeedStage::Qualified)
        } else {
            work.stage = SeedStage::ThreeLeg;
            Some(SeedStage::ThreeLeg)
        }
    }

    pub fn three_leg_result(&mut self, qualifies: bool) -> Option<SeedStage> {
        let work = self.active.as_mut()?;
        if qualifies {
            work.stage = SeedStage::Qualified;
            let id = work.id.clone();
            self.qualified_this_cycle.insert(id);
            self.active = None;
            Some(SeedStage::Qualified)
        } else {
            work.stage = SeedStage::Bounce;
            Some(SeedStage::Bounce)
        }
    }

    pub fn mark_bounce_running(&mut self) -> bool {
        let Some(work) = self.active.as_mut() else { return false; };
        if work.stage != SeedStage::Bounce { return false; }
        work.stage = SeedStage::BounceRunning;
        true
    }

    /// Bounce success retries the same seed's two-leg evaluation. Bounce
    /// failure retires only this seed for the current cycle and advances.
    pub fn bounce_result(&mut self, passed: bool) -> Option<SeedStage> {
        let work = self.active.as_mut()?;
        if passed {
            work.stage = SeedStage::RetryTwoLeg;
            Some(SeedStage::RetryTwoLeg)
        } else {
            work.stage = SeedStage::Retired;
            let id = work.id.clone();
            self.retired_this_cycle.insert(id);
            self.active = None;
            None
        }
    }

    pub fn retry_result(&mut self, qualifies: bool) -> Option<SeedStage> {
        let work = self.active.as_mut()?;
        if qualifies {
            work.stage = SeedStage::Qualified;
            let id = work.id.clone();
            self.qualified_this_cycle.insert(id);
            self.active = None;
            Some(SeedStage::Qualified)
        } else {
            work.stage = SeedStage::Retired;
            let id = work.id.clone();
            self.retired_this_cycle.insert(id);
            self.active = None;
            None
        }
    }

    pub fn pending_count(&self) -> usize { self.pending.len() }
    pub fn retired_count(&self) -> usize { self.retired_this_cycle.len() }
    pub fn qualified_count(&self) -> usize { self.qualified_this_cycle.len() }
    pub fn cycle_started_at_ms(&self) -> i64 { self.cycle_started_at_ms }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal::Decimal;

    fn opportunity(buy: &str, sell: &str, gap: &str, at: i64) -> PairOpportunity {
        PairOpportunity {
            pair: PairKey::new("BTC", "USDT"),
            buy_venue: buy.into(), sell_venue: sell.into(),
            bid: Decimal::ONE, ask: Decimal::ONE,
            gap_pct: gap.parse().unwrap(), awarded_at_ms: at,
            buy_market: NativeMarket { symbol: format!("BTCUSDT-{buy}"), base: "BTC".into(), quote: "USDT".into(), reversed: false },
            sell_market: NativeMarket { symbol: format!("BTCUSDT-{sell}"), base: "BTC".into(), quote: "USDT".into(), reversed: false },
        }
    }

    #[test]
    fn seed_progression_is_two_three_bounce_retry_or_retire() {
        let mut scheduler = SeedScheduler::default();
        scheduler.refresh_from_scoreboard(&[opportunity("a", "b", "0.8", 100)], 100);
        assert_eq!(scheduler.next_seed().unwrap().stage, SeedStage::TwoLeg);
        assert_eq!(scheduler.two_leg_result(false), Some(SeedStage::ThreeLeg));
        assert_eq!(scheduler.three_leg_result(false), Some(SeedStage::Bounce));
        assert_eq!(scheduler.bounce_result(true), Some(SeedStage::RetryTwoLeg));
        assert_eq!(scheduler.retry_result(false), None);
        assert_eq!(scheduler.retired_count(), 1);
        assert!(scheduler.next_seed().is_none());
    }

    #[test]
    fn a_qualifying_two_leg_stops_expansion() {
        let mut scheduler = SeedScheduler::default();
        scheduler.refresh_from_scoreboard(&[opportunity("a", "b", "0.8", 100)], 100);
        scheduler.next_seed();
        assert_eq!(scheduler.two_leg_result(true), Some(SeedStage::Qualified));
        assert_eq!(scheduler.qualified_count(), 1);
        assert!(scheduler.next_seed().is_none());
    }

    #[test]
    fn lower_ranked_and_new_seeds_are_not_starved_by_a_failed_seed() {
        let mut scheduler = SeedScheduler::default();
        scheduler.refresh_from_scoreboard(&[
            opportunity("a", "b", "0.8", 100),
            opportunity("c", "d", "0.3", 100),
        ], 100);
        scheduler.next_seed();
        scheduler.two_leg_result(false);
        scheduler.three_leg_result(false);
        scheduler.bounce_result(false);
        assert_eq!(scheduler.next_seed().unwrap().buy_venue, "c");
        scheduler.refresh_from_scoreboard(&[
            opportunity("a", "b", "0.8", 100),
            opportunity("c", "d", "0.3", 100),
            opportunity("e", "f", "0.2", 100),
        ], 100);
        assert!(scheduler.pending_count() >= 1);
    }

    #[test]
    fn historical_directional_score_prioritizes_repeated_awards() {
        let mut scheduler = SeedScheduler::default();
        let mut awards = vec![opportunity("a", "b", "0.8", 100)];
        for at in 101..=108 {
            awards.push(opportunity("c", "d", "0.3", at));
        }
        scheduler.refresh_from_scoreboard(&awards, 108);
        assert_eq!(scheduler.next_seed().unwrap().buy_venue, "c");
        let active = scheduler.active().unwrap();
        assert_eq!(active.award_count, 8);
        assert_eq!(active.historical_score, Decimal::from(8));
    }

    #[test]
    fn historical_directional_score_is_symmetric_for_signed_return_spreads() {
        let mut scheduler = SeedScheduler::default();
        scheduler.refresh_from_scoreboard(&[
            opportunity("a", "b", "0.30", 100),
            opportunity("c", "d", "-0.30", 100),
        ], 100);
        let mut seeds = Vec::new();
        while let Some(seed) = scheduler.next_seed() {
            seeds.push((seed.buy_venue.clone(), seed.historical_score));
            scheduler.active = None;
        }
        assert_eq!(seeds.len(), 2);
        assert!(seeds.iter().all(|(_, score)| *score == Decimal::ONE));
    }

    #[test]
    fn expired_awards_are_not_queued() {
        let mut scheduler = SeedScheduler::default();
        scheduler.refresh_from_scoreboard(&[
            opportunity("a", "b", "0.8", 1),
            opportunity("c", "d", "0.3", 100),
        ], 100 + SEED_HISTORY_WINDOW_MS);
        assert_eq!(scheduler.pending_count(), 1);
    }
}

//! Explorer: interval-based historical exchange/pair scoring.
//!
//! This module screens markets only. It does not select or execute trades.
//! Positive points reward the venue with the strongest bid; negative points
//! reward the venue with the strongest ask. A score is awarded only when the
//! best bid and ask are on different venues and exceed the configured cutoff.
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

pub const EXPLORER_SCORE: i64 = 3;

#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd, Hash, Serialize, Deserialize)]
pub struct PairKey { pub base: String, pub quote: String }
impl PairKey {
    pub fn new(base: impl Into<String>, quote: impl Into<String>) -> Self {
        Self { base: base.into().to_ascii_uppercase(), quote: quote.into().to_ascii_uppercase() }
    }
}
/// The exact exchange-native market identifiers needed to reconstruct a later order.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct NativeMarket {
    pub symbol: String,
    pub base: String,
    pub quote: String,
    /// True when native base/quote is opposite to the canonical pair orientation.
    pub reversed: bool,
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MarketObservation {
    pub venue: String, pub pair: PairKey, pub bid: Decimal, pub ask: Decimal,
    pub received_at_ms: i64, pub native_market: NativeMarket,
}
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct VenueScore {
    pub positive_points: i64, pub negative_points: i64,
    pub positive_awards: u64, pub negative_awards: u64,
}
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct PairScore {
    pub pair: PairKey, pub venue: String,
    pub positive_points: i64, pub negative_points: i64,
    pub positive_awards: u64, pub negative_awards: u64,
}
#[derive(Clone, Debug)]
struct IntervalWinner {
    positive_venue: String, negative_venue: String, gap_pct: Decimal, bid: Decimal, ask: Decimal,
    buy_market: NativeMarket, sell_market: NativeMarket,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct PairOpportunity {
    pub pair: PairKey, pub buy_venue: String, pub sell_venue: String,
    pub bid: Decimal, pub ask: Decimal, pub gap_pct: Decimal, pub awarded_at_ms: i64,
    /// Native market on the buy venue, including whether that venue lists the inverse pair.
    #[serde(default)]
    pub buy_market: NativeMarket,
    /// Native market on the sell venue, including whether that venue lists the inverse pair.
    #[serde(default)]
    pub sell_market: NativeMarket,
}
#[derive(Clone, Debug)]
pub struct ExplorerConfig {
    pub interval_ms: i64,
    /// Minimum bid/ask gap as a percentage (0.20 means 0.20%).
    pub minimum_gap_pct: Decimal,
    /// Empty sets mean all venues/pairs.
    pub venues: BTreeSet<String>,
    pub pairs: BTreeSet<PairKey>,
}
impl Default for ExplorerConfig {
    fn default() -> Self {
        Self { interval_ms: 60_000, minimum_gap_pct: Decimal::ZERO,
            venues: BTreeSet::new(), pairs: BTreeSet::new() }
    }
}
#[derive(Clone, Debug)]
pub struct Explorer {
    config: ExplorerConfig, max_book_age_ms: i64, running: bool, interval_started_ms: Option<i64>,
    latest: BTreeMap<(PairKey, String), MarketObservation>,
    interval_winners: BTreeMap<PairKey, IntervalWinner>,
    scoreboard: BTreeMap<(PairKey, String), VenueScore>,
    awarded_opportunities: Vec<PairOpportunity>,
}
impl Explorer {
    pub fn new(config: ExplorerConfig) -> Self {
        Self { config, max_book_age_ms: 20_000, running: false, interval_started_ms: None,
            latest: BTreeMap::new(), interval_winners: BTreeMap::new(),
            scoreboard: BTreeMap::new(), awarded_opportunities: Vec::new() }
    }
    pub fn start(&mut self, now_ms: i64) {
        if !self.running {
            // A stopped interval is abandoned; resume with a fresh full interval.
            self.latest.clear();
            self.interval_winners.clear();
            self.interval_started_ms = Some(now_ms);
            self.running = true;
        }
    }
    /// Stop scanning without clearing cumulative scores or retaining a partial interval.
    pub fn stop(&mut self) {
        self.running = false;
        self.latest.clear();
        self.interval_winners.clear();
        self.interval_started_ms = None;
    }
    /// Clear cumulative scores without changing the active interval.
    pub fn clear_scoreboard(&mut self) { self.scoreboard.clear(); self.awarded_opportunities.clear(); }
    pub fn restore_awarded_opportunities(&mut self, rows: Vec<PairOpportunity>) { self.awarded_opportunities = rows; self.awarded_opportunities.sort_by(|a,b| b.awarded_at_ms.cmp(&a.awarded_at_ms)); }
    pub fn awarded_opportunities(&self) -> &[PairOpportunity] { &self.awarded_opportunities }
    /// Restore a previously persisted cumulative scoreboard.
    pub fn restore_scoreboard(&mut self, rows: Vec<PairScore>) {
        self.scoreboard.clear();
        for row in rows {
            self.scoreboard.insert((row.pair, row.venue), VenueScore {
                positive_points: row.positive_points,
                negative_points: row.negative_points,
                positive_awards: row.positive_awards,
                negative_awards: row.negative_awards,
            });
        }
    }
    pub fn set_max_book_age_ms(&mut self, age_ms: i64) { self.max_book_age_ms = age_ms.max(1); }
    pub fn is_running(&self) -> bool { self.running }
    fn accepts(&self, o: &MarketObservation) -> bool {
        (self.config.venues.is_empty() || self.config.venues.contains(&o.venue))
            && (self.config.pairs.is_empty() || self.config.pairs.contains(&o.pair))
    }
    pub fn observe(&mut self, observation: MarketObservation) {
        if !self.running || !self.accepts(&observation) { return; }
        if observation.received_at_ms < 0 || observation.bid <= Decimal::ZERO
            || observation.ask <= Decimal::ZERO || observation.bid > observation.ask { return; }
        let pair = observation.pair.clone();
        let key = (pair.clone(), observation.venue.clone());
        // Delayed/out-of-order feed messages must not roll a venue's book backwards.
        if self.latest.get(&key)
            .map(|old| observation.received_at_ms < old.received_at_ms)
            .unwrap_or(false) { return; }
        let received_at_ms = observation.received_at_ms;
        self.latest.insert(key, observation);
        self.recalculate_pair(&pair, received_at_ms);
    }
    fn recalculate_pair(&mut self, pair: &PairKey, reference_time_ms: i64) {
        // Compare only books that were simultaneously fresh when this observation
        // arrived. This preserves valid historical interval opportunities without
        // combining a fresh quote with an old, expired quote from another venue.
        let rows: Vec<&MarketObservation> = self.latest.values()
            .filter(|o| {
                if &o.pair != pair { return false; }
                let age = reference_time_ms.saturating_sub(o.received_at_ms);
                age >= 0 && age <= self.max_book_age_ms
            }).collect();
        if rows.len() < 2 { return; }
        let mut best: Option<(String, String, Decimal, Decimal, Decimal, NativeMarket, NativeMarket)> = None;
        for bid in &rows {
            for ask in &rows {
                if bid.venue == ask.venue { continue; }
                let gap = (bid.bid / ask.ask - Decimal::ONE) * Decimal::from(100);
                if gap <= Decimal::ZERO { continue; }
                if best.as_ref().map(|(_, _, old, _, _, _, _)| gap > *old).unwrap_or(true) {
                    best = Some((bid.venue.clone(), ask.venue.clone(), gap, bid.bid, ask.ask,
                        ask.native_market.clone(), bid.native_market.clone()));
                }
            }
        }
        if let Some((positive_venue, negative_venue, gap_pct, bid, ask, buy_market, sell_market)) = best {
            if gap_pct >= self.config.minimum_gap_pct {
                let replace = self.interval_winners.get(pair)
                    .map(|old| gap_pct > old.gap_pct).unwrap_or(true);
                if replace {
                    self.interval_winners.insert(pair.clone(),
                        IntervalWinner { positive_venue, negative_venue, gap_pct, bid, ask, buy_market, sell_market });
                }
            }
        }
    }
    /// Close an elapsed interval, award at most one +3/-3 pair of points per
    /// pair, purge interval observations, and retain the cumulative scoreboard.
    pub fn close_interval(&mut self, now_ms: i64) -> bool {
        let Some(started) = self.interval_started_ms else {
            self.interval_started_ms = Some(now_ms); return false;
        };
        if now_ms.saturating_sub(started) < self.config.interval_ms { return false; }
        for (pair, winner) in std::mem::take(&mut self.interval_winners) {
            self.awarded_opportunities.push(PairOpportunity { pair: pair.clone(), buy_venue: winner.negative_venue.clone(), sell_venue: winner.positive_venue.clone(), bid: winner.bid, ask: winner.ask, gap_pct: winner.gap_pct, awarded_at_ms: now_ms, buy_market: winner.buy_market, sell_market: winner.sell_market });
            let positive = self.scoreboard.entry((pair.clone(), winner.positive_venue)).or_default();
            positive.positive_points += EXPLORER_SCORE;
            positive.positive_awards += 1;
            let negative = self.scoreboard.entry((pair, winner.negative_venue)).or_default();
            negative.negative_points -= EXPLORER_SCORE;
            negative.negative_awards += 1;
        }
        self.awarded_opportunities.sort_by(|a,b| b.awarded_at_ms.cmp(&a.awarded_at_ms));
        self.latest.clear();
        self.interval_started_ms = Some(now_ms);
        true
    }
    pub fn scoreboard(&self) -> Vec<PairScore> {
        self.scoreboard.iter().map(|((pair, venue), score)| PairScore {
            pair: pair.clone(), venue: venue.clone(),
            positive_points: score.positive_points, negative_points: score.negative_points,
            positive_awards: score.positive_awards, negative_awards: score.negative_awards,
        }).collect()
    }
    pub fn interval_started_ms(&self) -> Option<i64> { self.interval_started_ms }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn obs(venue: &str, bid: &str, ask: &str, t: i64) -> MarketObservation {
        MarketObservation { venue: venue.into(), pair: PairKey::new("BTC", "ETH"),
            bid: bid.parse().unwrap(), ask: ask.parse().unwrap(), received_at_ms: t,
            native_market: NativeMarket { symbol: "BTCETH".into(), base: "BTC".into(), quote: "ETH".into(), reversed: false } }
    }

    #[test]
    fn opportunity_retains_each_venues_native_symbol_and_orientation() {
        let mut e = Explorer::new(ExplorerConfig { interval_ms: 100, ..Default::default() });
        e.start(0);
        let normal = MarketObservation {
            venue: "normal_venue".into(), pair: PairKey::new("NATIVE:BTC", "NATIVE:ETH"),
            bid: "0.55".parse().unwrap(), ask: "0.56".parse().unwrap(), received_at_ms: 1,
            native_market: NativeMarket { symbol: "BTC/ETH".into(), base: "BTC".into(), quote: "ETH".into(), reversed: false },
        };
        let reversed = MarketObservation {
            venue: "reversed_venue".into(), pair: PairKey::new("NATIVE:BTC", "NATIVE:ETH"),
            bid: "0.45".parse().unwrap(), ask: "0.50".parse().unwrap(), received_at_ms: 2,
            native_market: NativeMarket { symbol: "ETH/BTC".into(), base: "ETH".into(), quote: "BTC".into(), reversed: true },
        };
        e.observe(normal);
        e.observe(reversed);
        assert!(e.close_interval(100));
        let opportunity = e.awarded_opportunities().first().unwrap();
        assert_eq!(opportunity.buy_venue, "reversed_venue");
        assert_eq!(opportunity.buy_market.symbol, "ETH/BTC");
        assert!(opportunity.buy_market.reversed);
        assert_eq!(opportunity.sell_venue, "normal_venue");
        assert_eq!(opportunity.sell_market.symbol, "BTC/ETH");
        assert!(!opportunity.sell_market.reversed);
    }

    #[test]
    fn configured_book_age_is_used_by_scoring() {
        let mut e = Explorer::new(ExplorerConfig { interval_ms: 1_000, ..Default::default() });
        e.set_max_book_age_ms(5_000);
        e.start(0);
        e.observe(obs("A", "11", "12", 100));
        e.observe(obs("B", "9", "10", 3_000));
        assert!(e.close_interval(4_000));
        assert_eq!(e.scoreboard().iter().find(|r| r.venue == "A").unwrap().positive_points, 3);
    }

    #[test]
    fn qualifying_winner_survives_later_one_sided_feed_update() {
        let mut e = Explorer::new(ExplorerConfig { interval_ms: 1_000, ..Default::default() });
        e.set_max_book_age_ms(2_000);
        e.start(0);
        e.observe(obs("A", "11", "12", 100));
        e.observe(obs("B", "9", "10", 101));
        e.observe(obs("A", "11.5", "12", 2_202));
        assert!(e.close_interval(2_300));
        assert_eq!(e.scoreboard().iter().find(|r| r.venue == "A").unwrap().positive_points, 3);
    }

    #[test]
    fn completed_opportunity_is_recorded_and_clear_removes_it() {
        let mut e = Explorer::new(ExplorerConfig { interval_ms: 100, ..Default::default() });
        e.start(0);
        e.observe(obs("A", "11", "12", 1));
        e.observe(obs("B", "9", "10", 2));
        assert!(e.close_interval(100));
        let row = e.awarded_opportunities().first().unwrap();
        assert_eq!(row.buy_venue, "B");
        assert_eq!(row.sell_venue, "A");
        assert_eq!(row.awarded_at_ms, 100);
        e.clear_scoreboard();
        assert!(e.awarded_opportunities().is_empty());
    }

    #[test]
    fn awards_three_positive_and_negative_points_after_interval() {
        let mut e = Explorer::new(ExplorerConfig { interval_ms: 1_000,
            minimum_gap_pct: "0.1".parse().unwrap(), ..Default::default() });
        e.start(0);
        e.observe(obs("A", "10.20", "10.30", 10));
        e.observe(obs("B", "10.00", "10.05", 11));
        assert!(!e.close_interval(999));
        assert!(e.close_interval(1_000));
        let scores = e.scoreboard();
        assert_eq!(scores.iter().find(|s| s.venue == "A").unwrap().positive_points, 3);
        assert_eq!(scores.iter().find(|s| s.venue == "B").unwrap().negative_points, -3);
    }
    #[test]
    fn below_cutoff_does_not_score() {
        let mut e = Explorer::new(ExplorerConfig { interval_ms: 100,
            minimum_gap_pct: "1.0".parse().unwrap(), ..Default::default() });
        e.start(0);
        e.observe(obs("A", "10.01", "10.02", 1));
        e.observe(obs("B", "10.00", "10.03", 2));
        assert!(e.close_interval(100));
        assert!(e.scoreboard().is_empty());
    }
    #[test]
    fn older_observation_cannot_replace_a_newer_book() {
        let mut e = Explorer::new(ExplorerConfig {
            interval_ms: 1_000,
            ..Default::default()
        });
        e.start(0);
        e.observe(obs("A", "11", "12", 200));
        e.observe(obs("A", "8", "9", 100));
        e.observe(obs("B", "10", "10.5", 201));
        assert!(e.close_interval(1_000));
        let rows=e.scoreboard();
        assert_eq!(rows.iter().find(|r|r.venue=="A").unwrap().positive_points,3);
    }

    #[test]
    fn stale_venue_quote_cannot_be_combined_with_a_fresh_quote() {
        let mut e = Explorer::new(ExplorerConfig {
            interval_ms: 1_000,
            minimum_gap_pct: Decimal::ZERO,
            ..Default::default()
        });
        e.set_max_book_age_ms(2_000);
        e.start(0);
        e.observe(obs("A", "11", "12", 100));
        // More than two seconds later, A's old quote is no longer eligible.
        e.observe(obs("B", "9", "10", 2_101));
        assert!(e.close_interval(3_000));
        assert!(e.scoreboard().is_empty());
    }

    #[test]
    fn stop_preserves_scores_and_prevents_new_observations() {
        let mut e = Explorer::new(ExplorerConfig { interval_ms: 10, ..Default::default() });
        e.start(0);
        e.observe(obs("A", "11", "12", 1));
        e.observe(obs("B", "9", "10", 2));
        e.close_interval(10);
        let before = e.scoreboard();
        e.stop();
        e.observe(obs("C", "20", "21", 11));
        assert_eq!(e.scoreboard(), before);
    }
}

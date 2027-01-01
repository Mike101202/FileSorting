//! Explorer: interval-based historical exchange/pair scoring.
//!
//! This module screens markets only. It does not select or execute trades.
//! Each interval records the strongest qualifying spread for every exchange pair
//! in both asset directions. Directional scores accumulate independently.
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// Historical score starts above 0.20% net spread; each additional 0.01
/// percentage point contributes 0.1 score units.
pub const EXPLORER_SCORE_BASELINE_PCT: Decimal = Decimal::from_parts(20, 0, 0, false, 2);
pub const EXPLORER_SCORE_PER_EXCESS_PCT: Decimal = Decimal::from(10);

fn score_for_spread(gap_pct: Decimal) -> Decimal {
    let excess = gap_pct - EXPLORER_SCORE_BASELINE_PCT;
    if excess <= Decimal::ZERO { Decimal::ZERO } else { excess * EXPLORER_SCORE_PER_EXCESS_PCT }
}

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
    pub positive_score: Decimal,
    pub negative_score: Decimal,
    pub positive_awards: u64,
    pub negative_awards: u64,
    pub latest_positive_gap_pct: Option<Decimal>,
    pub latest_negative_gap_pct: Option<Decimal>,
    pub legacy_positive_points: i64,
    pub legacy_negative_points: i64,
}
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct PairScore {
    pub pair: PairKey,
    /// Sorted exchange names identify one exchange combination, independent of direction.
    #[serde(default)]
    pub exchange_a: String,
    #[serde(default)]
    pub exchange_b: String,
    /// Retained to load old venue-only score files without discarding their history.
    #[serde(default)]
    pub venue: String,
    #[serde(default)]
    pub positive_score: Decimal,
    #[serde(default)]
    pub negative_score: Decimal,
    #[serde(default)]
    pub positive_awards: u64,
    #[serde(default)]
    pub negative_awards: u64,
    #[serde(default)]
    pub latest_positive_gap_pct: Option<Decimal>,
    #[serde(default)]
    pub latest_negative_gap_pct: Option<Decimal>,
    #[serde(default)]
    pub positive_points: i64,
    #[serde(default)]
    pub negative_points: i64,
}
#[derive(Clone, Debug)]
struct IntervalWinner {
    positive_venue: String,
    negative_venue: String,
    gap_pct: Decimal,
    bid: Decimal,
    ask: Decimal,
    buy_market: NativeMarket,
    sell_market: NativeMarket,
}
#[derive(Clone, Debug, Default)]
struct IntervalRanking {
    /// Best forward opportunity for each directed exchange combination.
    forward_by_exchange_pair: BTreeMap<(String, String), IntervalWinner>,
    /// Best inverse-direction opportunity for each directed exchange combination.
    reverse_by_exchange_pair: BTreeMap<(String, String), IntervalWinner>,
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
    interval_winners: BTreeMap<PairKey, IntervalRanking>,
    scoreboard: BTreeMap<(PairKey, String, String), VenueScore>,
    awarded_opportunities: Vec<PairOpportunity>,
    /// Verified taker fee rates keyed by lower-case venue and native market symbol.
    taker_fee_rates: BTreeMap<(String, String), Decimal>,
}
impl Explorer {
    pub fn new(config: ExplorerConfig) -> Self {
        Self { config, max_book_age_ms: 20_000, running: false, interval_started_ms: None,
            latest: BTreeMap::new(), interval_winners: BTreeMap::new(),
            scoreboard: BTreeMap::new(), awarded_opportunities: Vec::new(),
            taker_fee_rates: BTreeMap::new() }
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
            // Legacy rows were keyed only by venue. Keep them visible as legacy
            // history, but do not merge them into the new exchange-combination scores.
            if row.exchange_a.is_empty() || row.exchange_b.is_empty() {
                self.scoreboard.insert((row.pair, String::new(), row.venue), VenueScore {
                    positive_score: Decimal::ZERO,
                    negative_score: Decimal::ZERO,
                    positive_awards: row.positive_awards,
                    negative_awards: row.negative_awards,
                    latest_positive_gap_pct: None,
                    latest_negative_gap_pct: None,
                    legacy_positive_points: row.positive_points,
                    legacy_negative_points: row.negative_points,
                });
            } else {
                self.scoreboard.insert((row.pair, row.exchange_a, row.exchange_b), VenueScore {
                    positive_score: row.positive_score,
                    negative_score: row.negative_score,
                    positive_awards: row.positive_awards,
                    negative_awards: row.negative_awards,
                    latest_positive_gap_pct: row.latest_positive_gap_pct,
                    latest_negative_gap_pct: row.latest_negative_gap_pct,
                    legacy_positive_points: 0,
                    legacy_negative_points: 0,
                });
            }
        }
    }
    pub fn set_max_book_age_ms(&mut self, age_ms: i64) { self.max_book_age_ms = age_ms.max(1); }
    /// Install or remove a verified taker rate for one exact exchange-native market.
    /// Markets without a rate are deliberately ineligible for historical awards.
    pub fn set_taker_fee_rate(&mut self, venue: &str, native_symbol: &str, rate: Option<Decimal>) {
        let key = (venue.to_ascii_lowercase(), native_symbol.to_ascii_uppercase());
        if let Some(rate) = rate.filter(|v| *v >= Decimal::ZERO && *v < Decimal::ONE) {
            self.taker_fee_rates.insert(key, rate);
        } else {
            self.taker_fee_rates.remove(&key);
        }
    }
    /// Return compounded two-leg net return after both verified output-asset taker fees.
    /// None means at least one exact native market has no usable verified fee rate.
    pub fn net_gap_pct(
        &self,
        buy_venue: &str,
        buy_symbol: &str,
        sell_venue: &str,
        sell_symbol: &str,
        sell_bid: Decimal,
        buy_ask: Decimal,
    ) -> Option<Decimal> {
        if sell_bid <= Decimal::ZERO || buy_ask <= Decimal::ZERO { return None; }
        let buy_fee = self.taker_fee_rates.get(&(
            buy_venue.to_ascii_lowercase(), buy_symbol.to_ascii_uppercase()
        ))?;
        let sell_fee = self.taker_fee_rates.get(&(
            sell_venue.to_ascii_lowercase(), sell_symbol.to_ascii_uppercase()
        ))?;
        let net_multiplier = (Decimal::ONE - *buy_fee) * (Decimal::ONE - *sell_fee);
        Some(((sell_bid * net_multiplier / buy_ask) - Decimal::ONE) * Decimal::from(100))
    }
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
        // Build a separate qualifying opportunity for every possible forward
        // sell venue and every possible reverse buy venue. A venue is never
        // paired with itself, and the configured cutoff applies to each candidate.
        let mut forward: BTreeMap<(String, String), IntervalWinner> = BTreeMap::new();
        let mut reverse: BTreeMap<(String, String), IntervalWinner> = BTreeMap::new();
        for bid in &rows {
            for ask in &rows {
                if bid.venue == ask.venue { continue; }
                // A historical two-leg result is retained only when both exact
                // native markets have verified taker rates. Fees are charged on
                // output: buy receives base net of fee; sell receives quote net
                // of fee. This computes the compounded net return, not gross spread.
                let Some(gap) = self.net_gap_pct(
                    &ask.venue, &ask.native_market.symbol,
                    &bid.venue, &bid.native_market.symbol,
                    bid.bid, ask.ask,
                ) else { continue; };
                if gap < self.config.minimum_gap_pct || gap <= Decimal::ZERO { continue; }
                let candidate = IntervalWinner {
                    positive_venue: bid.venue.clone(),
                    negative_venue: ask.venue.clone(),
                    gap_pct: gap,
                    bid: bid.bid,
                    ask: ask.ask,
                    buy_market: ask.native_market.clone(),
                    sell_market: bid.native_market.clone(),
                };
                // Forward ranking is by sell venue: retain that venue's strongest
                // valid spread, even if a different buy venue is its best counterparty.
                let forward_key = (ask.venue.clone(), bid.venue.clone());
                let replace_forward = forward.get(&forward_key)
                    .map(|old| gap > old.gap_pct)
                    .unwrap_or(true);
                if replace_forward { forward.insert(forward_key, candidate.clone()); }

                // Inverse direction swaps the market sides: the canonical ask venue
                // becomes the reverse sell venue, and the canonical bid venue
                // becomes the reverse buy venue. The reciprocal prices preserve
                // the same executable spread in the opposite asset flow.
                let reverse_key = (bid.venue.clone(), ask.venue.clone());
                let replace_reverse = reverse.get(&reverse_key)
                    .map(|old| gap > old.gap_pct)
                    .unwrap_or(true);
                if replace_reverse { reverse.insert(reverse_key, candidate); }
            }
        }
        let ranking = self.interval_winners.entry(pair.clone()).or_default();
        for (exchange_pair, candidate) in forward {
            let replace = ranking.forward_by_exchange_pair.get(&exchange_pair)
                .map(|old| candidate.gap_pct > old.gap_pct)
                .unwrap_or(true);
            if replace { ranking.forward_by_exchange_pair.insert(exchange_pair, candidate); }
        }
        for (exchange_pair, candidate) in reverse {
            let replace = ranking.reverse_by_exchange_pair.get(&exchange_pair)
                .map(|old| candidate.gap_pct > old.gap_pct)
                .unwrap_or(true);
            if replace { ranking.reverse_by_exchange_pair.insert(exchange_pair, candidate); }
        }
    }
    /// Close an elapsed interval, rank up to three qualifying opportunities in
    /// each direction independently, purge interval observations, and retain scores.
    pub fn close_interval(&mut self, now_ms: i64) -> bool {
        let Some(started) = self.interval_started_ms else {
            self.interval_started_ms = Some(now_ms); return false;
        };
        if now_ms.saturating_sub(started) < self.config.interval_ms { return false; }
        for ( (pair, ranking) ) in std::mem::take(&mut self.interval_winners) {
            for winner in ranking.forward_by_exchange_pair.into_values() {
                let score_delta = score_for_spread(winner.gap_pct);
                if score_delta <= Decimal::ZERO { continue; }
                self.awarded_opportunities.push(PairOpportunity {
                    pair: pair.clone(), buy_venue: winner.negative_venue.clone(),
                    sell_venue: winner.positive_venue.clone(), bid: winner.bid, ask: winner.ask,
                    gap_pct: winner.gap_pct, awarded_at_ms: now_ms,
                    buy_market: winner.buy_market, sell_market: winner.sell_market,
                });
                let (exchange_a, exchange_b) = if winner.negative_venue <= winner.positive_venue {
                    (winner.negative_venue.clone(), winner.positive_venue.clone())
                } else {
                    (winner.positive_venue.clone(), winner.negative_venue.clone())
                };
                let score = self.scoreboard.entry((pair.clone(), exchange_a, exchange_b)).or_default();
                score.positive_score += score_delta;
                score.positive_awards += 1;
                score.latest_positive_gap_pct = Some(winner.gap_pct);
            }

            for winner in ranking.reverse_by_exchange_pair.into_values() {
                let score_delta = score_for_spread(winner.gap_pct);
                if score_delta <= Decimal::ZERO { continue; }
                // Reverse flow is retained independently; it never subtracts from
                // the positive-direction score for the same pair of exchanges.
                self.awarded_opportunities.push(PairOpportunity {
                    pair: pair.clone(), buy_venue: winner.positive_venue.clone(),
                    sell_venue: winner.negative_venue.clone(),
                    bid: Decimal::ONE / winner.ask,
                    ask: Decimal::ONE / winner.bid,
                    gap_pct: winner.gap_pct, awarded_at_ms: now_ms,
                    buy_market: winner.sell_market, sell_market: winner.buy_market,
                });
                let (exchange_a, exchange_b) = if winner.positive_venue <= winner.negative_venue {
                    (winner.positive_venue.clone(), winner.negative_venue.clone())
                } else {
                    (winner.negative_venue.clone(), winner.positive_venue.clone())
                };
                let score = self.scoreboard.entry((pair.clone(), exchange_a, exchange_b)).or_default();
                score.negative_score += score_delta;
                score.negative_awards += 1;
                score.latest_negative_gap_pct = Some(winner.gap_pct);
            }
        }
        self.awarded_opportunities.sort_by(|a,b| b.awarded_at_ms.cmp(&a.awarded_at_ms));
        self.latest.clear();
        self.interval_started_ms = Some(now_ms);
        true
    }
    pub fn scoreboard(&self) -> Vec<PairScore> {
        self.scoreboard.iter().map(|((pair, exchange_a, exchange_b), score)| PairScore {
            pair: pair.clone(),
            exchange_a: exchange_a.clone(),
            exchange_b: exchange_b.clone(),
            venue: if exchange_a.is_empty() { exchange_b.clone() } else { String::new() },
            positive_score: score.positive_score,
            negative_score: score.negative_score,
            positive_awards: score.positive_awards,
            negative_awards: score.negative_awards,
            latest_positive_gap_pct: score.latest_positive_gap_pct,
            latest_negative_gap_pct: score.latest_negative_gap_pct,
            positive_points: score.legacy_positive_points,
            negative_points: score.legacy_negative_points,
        }).collect()
    }
    pub fn interval_started_ms(&self) -> Option<i64> { self.interval_started_ms }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn d(value: &str) -> Decimal { value.parse().unwrap() }

    fn test_explorer(config: ExplorerConfig) -> Explorer {
        let mut explorer = Explorer::new(config);
        for venue in ["A", "B", "C", "D"] {
            explorer.set_taker_fee_rate(venue, "BTCETH", Some(Decimal::ZERO));
        }
        explorer.set_taker_fee_rate("normal_venue", "BTC/ETH", Some(Decimal::ZERO));
        explorer.set_taker_fee_rate("reversed_venue", "ETH/BTC", Some(Decimal::ZERO));
        explorer
    }

    fn obs(venue: &str, bid: &str, ask: &str, t: i64) -> MarketObservation {
        MarketObservation { venue: venue.into(), pair: PairKey::new("BTC", "ETH"),
            bid: bid.parse().unwrap(), ask: ask.parse().unwrap(), received_at_ms: t,
            native_market: NativeMarket { symbol: "BTCETH".into(), base: "BTC".into(), quote: "ETH".into(), reversed: false } }
    }

    #[test]
    fn net_gap_requires_exact_fees_for_both_native_markets() {
        let mut e = Explorer::new(ExplorerConfig::default());
        e.set_taker_fee_rate("buy", "BTCUSDT", Some(d("0.001")));
        assert!(e.net_gap_pct("buy", "BTCUSDT", "sell", "BTCUSDT", d("102"), d("100")).is_none());
        e.set_taker_fee_rate("sell", "BTCUSDT", Some(d("0.001")));
        let gap = e.net_gap_pct("buy", "BTCUSDT", "sell", "BTCUSDT", d("102"), d("100")).unwrap();
        let expected = ((d("102") * d("0.999") * d("0.999") / d("100")) - Decimal::ONE)
            * Decimal::from(100);
        assert_eq!(gap, expected);
    }

    #[test]
    fn unpriced_markets_are_never_retained_as_historical_opportunities() {
        let mut e = Explorer::new(ExplorerConfig { interval_ms: 100, ..Default::default() });
        e.start(0);
        e.observe(obs("A", "101", "102", 1));
        e.observe(obs("B", "99", "100", 2));
        assert!(e.close_interval(100));
        assert!(e.scoreboard().is_empty());
        assert!(e.awarded_opportunities().is_empty());
    }

    #[test]
    fn gross_spread_below_combined_taker_fees_is_not_retained() {
        let mut e = Explorer::new(ExplorerConfig { interval_ms: 100, ..Default::default() });
        e.set_taker_fee_rate("A", "BTCETH", Some("0.001".parse().unwrap()));
        e.set_taker_fee_rate("B", "BTCETH", Some("0.001".parse().unwrap()));
        e.start(0);
        e.observe(obs("A", "100.10", "100.20", 1));
        e.observe(obs("B", "100.00", "100.05", 2));
        assert!(e.close_interval(100));
        assert!(e.scoreboard().is_empty());
        assert!(e.awarded_opportunities().is_empty());
    }

    #[test]
    fn only_positive_net_of_both_venue_taker_fees_is_retained() {
        let mut e = Explorer::new(ExplorerConfig { interval_ms: 100, ..Default::default() });
        e.set_taker_fee_rate("A", "BTCETH", Some("0.001".parse().unwrap()));
        e.set_taker_fee_rate("B", "BTCETH", Some("0.001".parse().unwrap()));
        e.start(0);
        e.observe(obs("A", "102", "103", 1));
        e.observe(obs("B", "99", "100", 2));
        assert!(e.close_interval(100));
        assert!(!e.scoreboard().is_empty());
        let opportunity=e.awarded_opportunities().first().unwrap();
        assert!(opportunity.gap_pct > Decimal::ZERO);
        assert!(opportunity.gap_pct < Decimal::from(2));
    }

    #[test]
    fn opportunity_retains_each_venues_native_symbol_and_orientation() {
        let mut e = test_explorer(ExplorerConfig { interval_ms: 100, ..Default::default() });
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
        let mut e = test_explorer(ExplorerConfig { interval_ms: 1_000, ..Default::default() });
        e.set_max_book_age_ms(5_000);
        e.start(0);
        e.observe(obs("A", "11", "12", 100));
        e.observe(obs("B", "9", "10", 3_000));
        assert!(e.close_interval(4_000));
        assert!(e.scoreboard().iter().any(|r| r.positive_score > Decimal::ZERO));
    }

    #[test]
    fn qualifying_winner_survives_later_one_sided_feed_update() {
        let mut e = test_explorer(ExplorerConfig { interval_ms: 1_000, ..Default::default() });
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
        let mut e = test_explorer(ExplorerConfig { interval_ms: 100, ..Default::default() });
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
    fn spread_score_is_linear_and_positive_and_negative_directions_never_cancel() {
        let mut e = test_explorer(ExplorerConfig {
            interval_ms: 100,
            minimum_gap_pct: "0.20".parse().unwrap(),
            ..Default::default()
        });
        e.start(0);
        // A is the higher-priced venue: buying on B and selling on A gives +0.30%.
        e.observe(obs("A", "100.30", "100.31", 1));
        e.observe(obs("B", "99.99", "100.00", 2));
        assert!(e.close_interval(100));
        let first = e.scoreboard().into_iter().find(|row| row.exchange_a == "A" && row.exchange_b == "B").unwrap();
        assert_eq!(first.positive_score, d("1.0"));
        assert_eq!(first.negative_score, d("1.0"));
        assert_eq!(first.positive_awards, 1);
        assert_eq!(first.negative_awards, 1);

        // A further +0.01 percentage point adds 0.1, not another rank tier.
        e.start(101);
        e.observe(obs("A", "100.31", "100.32", 102));
        e.observe(obs("B", "99.99", "100.00", 103));
        assert!(e.close_interval(201));
        let second = e.scoreboard().into_iter().find(|row| row.exchange_a == "A" && row.exchange_b == "B").unwrap();
        assert!(second.positive_score > first.positive_score);
        assert!(second.negative_score > first.negative_score);
    }

    #[test]
    fn score_is_zero_at_or_below_twenty_basis_points() {
        assert_eq!(score_for_spread(d("0.20")), Decimal::ZERO);
        assert_eq!(score_for_spread(d("0.19")), Decimal::ZERO);
        assert_eq!(score_for_spread(d("0.21")), d("0.1"));
        assert_eq!(score_for_spread(d("0.30")), d("1.0"));
    }

    #[test]
    fn reverse_rank_requires_a_real_split_and_the_same_cutoff() {
        let mut e = Explorer::new(ExplorerConfig { interval_ms: 100,
            minimum_gap_pct: "2.0".parse().unwrap(), ..Default::default() });
        e.start(0);
        e.observe(obs("A", "10.00", "10.10", 1));
        e.observe(obs("B", "10.00", "10.10", 2));
        e.observe(obs("C", "10.00", "10.10", 3));
        assert!(e.close_interval(100));
        assert!(e.scoreboard().is_empty());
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
        let mut e = test_explorer(ExplorerConfig {
            interval_ms: 1_000,
            ..Default::default()
        });
        e.start(0);
        e.observe(obs("A", "11", "12", 200));
        e.observe(obs("A", "8", "9", 100));
        e.observe(obs("B", "10", "10.5", 201));
        assert!(e.close_interval(1_000));
        let rows=e.scoreboard();
        assert!(rows.iter().any(|r| r.positive_score > Decimal::ZERO));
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

//! Three-leg, pre-positioned cycle scanner.
//!
//! Uses the PaperTrade engine's canonical Book and VenueFee types. It is a
//! research/paper-scanning component only: it does not place orders.
//! Unlike PaperTrade's pair bounce scoreboard, this scoreboard records the
//! complete three-leg cycle as one observation. Both systems remain separate
//! so a pair bounce cannot be mistaken for a completed three-leg cycle.

use super::model::{Book, BookHealth, VenueFee};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use std::{collections::{BTreeMap, BTreeSet}, fs, io, path::Path};

fn default_future_skew() -> i64 { 1_000 }
fn default_history() -> usize { 2_000 }
fn default_verified() -> bool { true }
fn default_step_lengths() -> Vec<usize> { vec![2, 3] }

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CycleLegConfig {
    pub venue: String,
    pub sell_asset: String,
    pub buy_asset: String,
    #[serde(default)]
    pub min_order_usd: Decimal,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CycleConfig {
    pub name: String,
    pub legs: Vec<CycleLegConfig>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CycleScannerConfig {
    #[serde(default)]
    pub cycles: Vec<CycleConfig>,
    pub min_net_product: Decimal,
    pub max_book_age_ms: i64,
    #[serde(default = "default_future_skew")]
    pub max_future_skew_ms: i64,
    #[serde(default = "default_history")]
    pub max_history_per_cycle: usize,
    #[serde(default = "default_verified")]
    pub require_verified_fees: bool,
    #[serde(default = "default_step_lengths")]
    pub step_lengths: Vec<usize>,
}

impl CycleScannerConfig {
    pub fn validate(&self) -> Result<(), String> {
        if self.min_net_product <= Decimal::ZERO {
            return Err("min_net_product must be positive".into());
        }
        if self.max_book_age_ms < 0 || self.max_future_skew_ms < 0 {
            return Err("book age and future skew limits cannot be negative".into());
        }
        if self.step_lengths.is_empty() || self.step_lengths.iter().any(|n| !(2..=3).contains(n)) {
            return Err("step_lengths must contain one or more values from 2 to 3".into());
        }
        for cycle in &self.cycles { validate_cycle(cycle)?; }
        Ok(())
    }
}

pub fn validate_cycle(cycle: &CycleConfig) -> Result<(), String> {
    if !(2..=3).contains(&cycle.legs.len()) {
        return Err(format!("{}: cycle must contain 2 to 3 legs", cycle.name));
    }
    for leg in &cycle.legs {
        if leg.venue.trim().is_empty() || leg.sell_asset.trim().is_empty()
            || leg.buy_asset.trim().is_empty()
            || leg.sell_asset.eq_ignore_ascii_case(&leg.buy_asset)
            || leg.min_order_usd < Decimal::ZERO {
            return Err(format!("{}: invalid leg configuration", cycle.name));
        }
    }
    for index in 0..cycle.legs.len() {
        let next=(index+1)%cycle.legs.len();
        if !cycle.legs[index].buy_asset.eq_ignore_ascii_case(&cycle.legs[next].sell_asset) {
            return Err(format!("{}: asset chain does not close", cycle.name));
        }
    }
    Ok(())
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CycleLegResult {
    pub venue: String,
    pub sell_asset: String,
    pub buy_asset: String,
    pub market_symbol: String,
    pub used_inverse_ask: bool,
    pub gross_rate: Decimal,
    pub fee_rate: Decimal,
    pub net_rate: Decimal,
    pub input_capacity: Decimal,
    pub input_amount: Decimal,
    pub input_notional_usd: Option<Decimal>,
    pub min_order_usd: Decimal,
    pub available: bool,
    pub fee_verified: bool,
    pub reason: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct InventoryRequirement {
    pub venue: String,
    pub asset: String,
    pub amount: Decimal,
    pub usd_value: Option<Decimal>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CycleOutcome {
    pub cycle_id: String,
    pub evaluated_at_ms: i64,
    pub gross_product: Decimal,
    pub net_product: Decimal,
    pub excess_pct: Decimal,
    pub profitable: bool,
    pub evaluation_valid: bool,
    pub tradeable_at_top: bool,
    pub max_start_amount_at_top: Decimal,
    pub max_start_notional_usd: Option<Decimal>,
    pub legs: Vec<CycleLegResult>,
    pub inventory_requirements: Vec<InventoryRequirement>,
    pub unavailable_reason: Option<String>,
}

fn book_is_valid(book: &Book, now_ms: i64, cfg: &CycleScannerConfig) -> Result<(), String> {
    if book.health != BookHealth::Online {
        return Err(format!("book health is {:?}", book.health));
    }
    let age = now_ms.saturating_sub(book.received_at_ms);
    if age > cfg.max_book_age_ms {
        return Err(format!("stale book: {}ms", age));
    }
    if age < -cfg.max_future_skew_ms {
        return Err(format!("future book timestamp: {}ms", -age));
    }
    if book.bids.is_empty() || book.asks.is_empty() {
        return Err("book has an empty side".into());
    }
    if book.bids.iter().chain(book.asks.iter())
        .any(|l| l.price <= Decimal::ZERO || l.amount <= Decimal::ZERO)
    {
        return Err("book contains non-positive price or quantity".into());
    }
    if book.bids.windows(2).any(|w| w[0].price < w[1].price)
        || book.asks.windows(2).any(|w| w[0].price > w[1].price)
    {
        return Err("book levels are not price sorted".into());
    }
    if book.bids[0].price >= book.asks[0].price {
        return Err("book is crossed or locked".into());
    }
    Ok(())
}

fn evaluate_leg(
    leg: &CycleLegConfig,
    books: &[Book],
    fees: &BTreeMap<String, VenueFee>,
    cfg: &CycleScannerConfig,
    now_ms: i64,
) -> Result<CycleLegResult, String> {
    let direct = books.iter().find(|b| {
        b.market.venue.eq_ignore_ascii_case(&leg.venue)
            && b.market.base.eq_ignore_ascii_case(&leg.sell_asset)
            && b.market.quote.eq_ignore_ascii_case(&leg.buy_asset)
    });
    let inverse = books.iter().find(|b| {
        b.market.venue.eq_ignore_ascii_case(&leg.venue)
            && b.market.base.eq_ignore_ascii_case(&leg.buy_asset)
            && b.market.quote.eq_ignore_ascii_case(&leg.sell_asset)
    });
    let (book, inverse_side) = if let Some(b) = direct { (b, false) }
        else if let Some(b) = inverse { (b, true) }
        else { return Err(format!("{}: market {}/{} not found", leg.venue, leg.sell_asset, leg.buy_asset)); };

    // Prefer the exact venue/native-symbol fee. Venue-wide fallback remains
    // available for callers that only have a verified venue schedule.
    let market_fee_key = format!("{}|{}", book.market.venue.to_ascii_lowercase(), book.market.native_symbol);
    let fee_record = fees.get(&market_fee_key).or_else(|| fees.get(&leg.venue))
        .and_then(|venue_fee| venue_fee.taker.as_ref())
        .filter(|fee| !cfg.require_verified_fees || fee.verified)
        .ok_or_else(|| format!("{} {}: no acceptable taker fee", leg.venue, book.market.native_symbol))?;
    let fee = fee_record.rate;
    let fee_verified = fee_record.verified;
    if fee < Decimal::ZERO || fee >= Decimal::ONE {
        return Err(format!("{}: invalid taker fee rate {}", leg.venue, fee));
    }
    book_is_valid(book, now_ms, cfg)?;
    let (rate, capacity) = if !inverse_side {
        (book.bids[0].price, book.bids[0].amount)
    } else {
        // Selling the quote asset means buying the base asset at ask.
        let ask = &book.asks[0];
        (Decimal::ONE / ask.price, ask.amount * ask.price)
    };
    Ok(CycleLegResult {
        venue: leg.venue.clone(),
        sell_asset: leg.sell_asset.clone(),
        buy_asset: leg.buy_asset.clone(),
        market_symbol: book.market.native_symbol.clone(),
        used_inverse_ask: inverse_side,
        gross_rate: rate,
        fee_rate: fee,
        net_rate: rate * (Decimal::ONE - fee),
        input_capacity: capacity,
        input_amount: Decimal::ZERO,
        input_notional_usd: None,
        min_order_usd: leg.min_order_usd,
        available: true,
        fee_verified,
        reason: None,
    })
}

/// Evaluate one configured cycle against one coherent snapshot of books.
/// USD prices are explicit inputs; missing prices disable minimum-notional
/// validation and inventory USD values rather than assuming a stablecoin is $1.
pub fn evaluate_cycle(
    cycle: &CycleConfig,
    books: &[Book],
    fees: &BTreeMap<String, VenueFee>,
    usd_prices: &BTreeMap<String, Decimal>,
    cfg: &CycleScannerConfig,
    now_ms: i64,
) -> CycleOutcome {
    let invalid = validate_cycle(cycle).err();
    let mut results = Vec::with_capacity(cycle.legs.len());
    let mut failure = invalid;
    if failure.is_none() {
        for leg in &cycle.legs {
            match evaluate_leg(leg, books, fees, cfg, now_ms) {
                Ok(result) => results.push(result),
                Err(error) => { failure = Some(error); break; }
            }
        }
    }

    if failure.is_some() || results.len() != cycle.legs.len() {
        return CycleOutcome {
            cycle_id: cycle.name.clone(), evaluated_at_ms: now_ms,
            gross_product: Decimal::ZERO, net_product: Decimal::ZERO,
            excess_pct: Decimal::ZERO, profitable: false, evaluation_valid: false,
            tradeable_at_top: false, max_start_amount_at_top: Decimal::ZERO,
            max_start_notional_usd: None, legs: results,
            inventory_requirements: Vec::new(), unavailable_reason: failure,
        };
    }

    let gross_product = results.iter().fold(Decimal::ONE, |p, l| p * l.gross_rate);
    let net_product = results.iter().fold(Decimal::ONE, |p, l| p * l.net_rate);

    // Convert each leg's top-level capacity back into a maximum starting-asset
    // amount. The smallest constraint governs the complete three-leg cycle.
    let mut prior_product = Decimal::ONE;
    let mut max_start = Decimal::MAX;
    for leg in &results {
        let limit = leg.input_capacity / prior_product;
        if limit < max_start { max_start = limit; }
        prior_product *= leg.net_rate;
    }
    if max_start == Decimal::MAX || max_start <= Decimal::ZERO {
        max_start = Decimal::ZERO;
    }

    let mut running = max_start;
    let mut inventory = Vec::with_capacity(results.len());
    let mut all_minimums_met = max_start > Decimal::ZERO;
    for leg in &mut results {
        leg.input_amount = running;
        leg.input_notional_usd = usd_prices.get(&leg.sell_asset)
            .filter(|p| **p > Decimal::ZERO)
            .map(|p| running * *p);
        if leg.min_order_usd > Decimal::ZERO {
            match leg.input_notional_usd {
                Some(n) if n >= leg.min_order_usd => {}
                _ => all_minimums_met = false,
            }
        }
        inventory.push(InventoryRequirement {
            venue: leg.venue.clone(),
            asset: leg.sell_asset.clone(),
            amount: running,
            usd_value: leg.input_notional_usd,
        });
        running *= leg.net_rate;
    }

    let start_asset = &cycle.legs[0].sell_asset;
    let start_usd = usd_prices.get(start_asset)
        .filter(|p| **p > Decimal::ZERO)
        .map(|p| max_start * *p);
    let minimum_prices_present = results.iter().all(|l|
        l.min_order_usd <= Decimal::ZERO || l.input_notional_usd.is_some()
    );
    let tradeable_at_top = all_minimums_met && minimum_prices_present;
    let excess_pct = (net_product - Decimal::ONE) * Decimal::from(100);
    CycleOutcome {
        cycle_id: cycle.name.clone(), evaluated_at_ms: now_ms,
        gross_product, net_product,
        excess_pct,
        profitable: net_product > cfg.min_net_product,
        evaluation_valid: true,
        tradeable_at_top,
        max_start_amount_at_top: max_start,
        max_start_notional_usd: start_usd,
        legs: results, inventory_requirements: inventory,
        unavailable_reason: None,
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CycleSample {
    pub at_ms: i64,
    pub net_product: Decimal,
    pub excess_pct: Decimal,
    pub profitable: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct CycleScoreRow {
    pub cycle_id: String,
    pub attempts: u64,
    pub evaluable_samples: u64,
    pub unavailable_samples: u64,
    pub profitable_samples: u64,
    pub current_profitable_streak: u64,
    pub max_profitable_streak: u64,
    pub first_sample_at_ms: i64,
    pub last_sample_at_ms: i64,
    pub total_profitable_ms: i64,
    pub sum_excess_pct: Decimal,
    pub max_excess_pct: Decimal,
    pub history: Vec<CycleSample>,
}

impl CycleScoreRow {
    fn record(&mut self, outcome: &CycleOutcome, max_history: usize, max_gap_ms: i64) {
        self.attempts += 1;
        if !outcome.evaluation_valid {
            self.unavailable_samples += 1;
            return;
        }
        let previous_at = self.last_sample_at_ms;
        let previous_profitable = self.history.last().map(|s| s.profitable).unwrap_or(false);
        if self.evaluable_samples == 0 { self.first_sample_at_ms = outcome.evaluated_at_ms; }
        self.evaluable_samples += 1;
        self.last_sample_at_ms = outcome.evaluated_at_ms;
        self.sum_excess_pct += outcome.excess_pct;
        if outcome.excess_pct > self.max_excess_pct { self.max_excess_pct = outcome.excess_pct; }
        if outcome.profitable {
            self.profitable_samples += 1;
            self.current_profitable_streak += 1;
            self.max_profitable_streak = self.max_profitable_streak.max(self.current_profitable_streak);
            if previous_profitable {
                let delta = outcome.evaluated_at_ms.saturating_sub(previous_at);
                if delta > 0 && delta <= max_gap_ms {
                    self.total_profitable_ms = self.total_profitable_ms.saturating_add(delta);
                }
            }
        } else {
            self.current_profitable_streak = 0;
        }
        self.history.push(CycleSample {
            at_ms: outcome.evaluated_at_ms, net_product: outcome.net_product,
            excess_pct: outcome.excess_pct, profitable: outcome.profitable,
        });
        if max_history > 0 && self.history.len() > max_history {
            let remove = self.history.len() - max_history;
            self.history.drain(0..remove);
        }
    }

    pub fn profitable_rate(&self) -> Decimal {
        if self.evaluable_samples == 0 { Decimal::ZERO }
        else { Decimal::from(self.profitable_samples) / Decimal::from(self.evaluable_samples) }
    }
    pub fn mean_excess_pct(&self) -> Decimal {
        if self.evaluable_samples == 0 { Decimal::ZERO }
        else { self.sum_excess_pct / Decimal::from(self.evaluable_samples) }
    }
    pub fn observation_duration_ms(&self) -> i64 {
        self.last_sample_at_ms.saturating_sub(self.first_sample_at_ms)
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct CycleScoreboard {
    pub rows: BTreeMap<String, CycleScoreRow>,
}

impl CycleScoreboard {
    pub fn load(path: impl AsRef<Path>) -> io::Result<Self> {
        let raw = fs::read_to_string(path)?;
        serde_json::from_str(&raw)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
    }

    pub fn save_atomic(&self, path: impl AsRef<Path>) -> io::Result<()> {
        let path = path.as_ref();
        if let Some(parent) = path.parent() { fs::create_dir_all(parent)?; }
        let temporary = path.with_extension("json.tmp");
        let raw = serde_json::to_vec_pretty(self)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        fs::write(&temporary, raw)?;
        fs::rename(temporary, path)
    }

    pub fn record(&mut self, outcome: &CycleOutcome, cfg: &CycleScannerConfig) {
        let row = self.rows.entry(outcome.cycle_id.clone()).or_insert_with(|| CycleScoreRow {
            cycle_id: outcome.cycle_id.clone(), ..CycleScoreRow::default()
        });
        row.record(outcome, cfg.max_history_per_cycle, cfg.max_book_age_ms);
    }
    /// Evaluate only explicitly configured cycles. Kept for deterministic
    /// fixtures and targeted diagnostics; production discovery uses scan_discovered.
    pub fn evaluate_all(
        &mut self, cfg: &CycleScannerConfig, books: &[Book],
        fees: &BTreeMap<String, VenueFee>, usd_prices: &BTreeMap<String, Decimal>, now_ms: i64,
    ) -> Vec<CycleOutcome> {
        let outcomes: Vec<_> = cfg.cycles.iter()
            .map(|cycle| evaluate_cycle(cycle, books, fees, usd_prices, cfg, now_ms))
            .collect();
        for outcome in &outcomes { self.record(outcome, cfg); }
        outcomes
    }

    /// Discover and evaluate every eligible three-venue cycle from the current
    /// live book set. Configured example cycles are deliberately not consulted.
    pub fn scan_discovered(
        &mut self, cfg: &CycleScannerConfig, books: &[Book],
        fees: &BTreeMap<String, VenueFee>, usd_prices: &BTreeMap<String, Decimal>,
        now_ms: i64, max_cycles: usize,
    ) -> Vec<CycleOutcome> {
        let candidates = generate_cycles(books, fees, cfg, now_ms, max_cycles);
        let outcomes: Vec<_> = candidates.iter()
            .map(|cycle| evaluate_cycle(cycle, books, fees, usd_prices, cfg, now_ms))
            .collect();
        for outcome in &outcomes { self.record(outcome, cfg); }
        outcomes
    }
}

/// Discover closed directed cycles of two or three legs from live spot books.
/// Exchanges may repeat; the complete cycle is evaluated as one compounded return.
pub fn generate_cycles(
    books: &[Book], _fees: &BTreeMap<String, VenueFee>, cfg: &CycleScannerConfig,
    now_ms: i64, max_cycles: usize,
) -> Vec<CycleConfig> {
    #[derive(Clone)]
    struct Edge { venue:String, symbol:String, from:String, to:String }
    let mut outgoing=BTreeMap::<String,Vec<Edge>>::new();
    for book in books {
        if book_is_valid(book,now_ms,cfg).is_err(){continue;}
        // Candidate discovery is independent of fee availability. The evaluator
        // marks a route unavailable until every leg has an acceptable fee record;
        // this lets Explorer test path discovery without inventing zero fees.
        let (base,quote)=(book.market.base.clone(),book.market.quote.clone());
        outgoing.entry(base.clone()).or_default().push(Edge{venue:book.market.venue.clone(),symbol:book.market.native_symbol.clone(),from:base.clone(),to:quote.clone()});
        outgoing.entry(quote.clone()).or_default().push(Edge{venue:book.market.venue.clone(),symbol:book.market.native_symbol.clone(),from:quote,to:base});
    }
    for edges in outgoing.values_mut(){edges.sort_by(|a,b|(&a.venue,&a.symbol,&a.to).cmp(&(&b.venue,&b.symbol,&b.to)));}
    fn walk(start:&str,current:&str,outgoing:&BTreeMap<String,Vec<Edge>>,path:&mut Vec<Edge>,
        used:&mut BTreeSet<(String,String)>,seen:&mut BTreeSet<String>,out:&mut Vec<CycleConfig>,limit:usize,step_lengths:&[usize]){
        if out.len()>=limit{return;}
        if current==start&&path.len()>=2{
            let legs:Vec<CycleLegConfig>=path.iter().map(|e|CycleLegConfig{venue:e.venue.clone(),sell_asset:e.from.clone(),buy_asset:e.to.clone(),min_order_usd:Decimal::ZERO}).collect();
            let rotations:Vec<String>=(0..legs.len()).map(|i|(0..legs.len()).map(|j|{
                let l=&legs[(i+j)%legs.len()];format!("{}:{}>{}",l.venue.to_ascii_lowercase(),l.sell_asset,l.buy_asset)
            }).collect::<Vec<_>>().join("|")).collect();
            let signature=rotations.iter().min().cloned().unwrap_or_default();
            // Two-leg cross-venue arbitrage is the base case of this same route graph.
            // It must never be disabled by the optional three-leg path-length filter.
            if (legs.len()==2 || step_lengths.contains(&legs.len())) && seen.insert(signature.clone()){out.push(CycleConfig{name:signature,legs});}
            return;
        }
        if path.len()>=3{return;}
        if let Some(edges)=outgoing.get(current){for edge in edges{
            if out.len()>=limit{break;}
            let market=(edge.venue.to_ascii_lowercase(),edge.symbol.to_ascii_lowercase());
            if used.contains(&market){continue;}
            if edge.to!=start&&path.iter().any(|p|p.from==edge.to){continue;}
            path.push(edge.clone());used.insert(market.clone());
            walk(start,&edge.to,outgoing,path,used,seen,out,limit,step_lengths);
            used.remove(&market);path.pop();
        }}
    }
    let mut out=Vec::new();if max_cycles==0{return out;}
    let mut seen=BTreeSet::new();
    for start in outgoing.keys(){walk(start,start,&outgoing,&mut Vec::new(),&mut BTreeSet::new(),&mut seen,&mut out,max_cycles,&cfg.step_lengths);if out.len()>=max_cycles{break;}}
    out
}


/// Generate only three-leg cycles that contain one of the exact directional
/// seed markets. Every leg must have a verified, supported taker-fee record.
/// This avoids enumerating unrelated cycles and reporting thousands of routes
/// that can never be evaluated.
pub fn generate_seeded_three_leg_cycles(
    books: &[Book],
    fees: &BTreeMap<String, VenueFee>,
    cfg: &CycleScannerConfig,
    now_ms: i64,
    max_cycles: usize,
    seed_markets: &[(String, String)],
) -> Vec<CycleConfig> {
    #[derive(Clone)]
    struct Edge {
        venue: String,
        symbol: String,
        from: String,
        to: String,
    }

    if max_cycles == 0 || !cfg.step_lengths.contains(&3) {
        return Vec::new();
    }

    let fee_available = |book: &Book| {
        let key = format!("{}|{}", book.market.venue.to_ascii_lowercase(), book.market.native_symbol);
        fees.get(&key)
            .and_then(|fee| fee.taker.as_ref())
            .map(|rate| rate.verified)
            .unwrap_or(false)
    };

    let mut edges = Vec::<Edge>::new();
    let mut anchors = BTreeSet::<(String, String)>::new();
    for (venue, symbol) in seed_markets {
        anchors.insert((venue.to_ascii_lowercase(), symbol.to_ascii_lowercase()));
    }

    for book in books {
        if book_is_valid(book, now_ms, cfg).is_err() || !fee_available(book) {
            continue;
        }
        let venue = book.market.venue.to_ascii_lowercase();
        let symbol = book.market.native_symbol.to_ascii_lowercase();
        if anchors.contains(&(venue.clone(), symbol.clone())) {
            // The exact seed book is included below in both directed orientations.
        }
        edges.push(Edge {
            venue: venue.clone(), symbol: symbol.clone(),
            from: book.market.base.clone(), to: book.market.quote.clone(),
        });
        edges.push(Edge {
            venue, symbol,
            from: book.market.quote.clone(), to: book.market.base.clone(),
        });
    }

    let mut output = Vec::<CycleConfig>::new();
    let mut seen = BTreeSet::<String>::new();

    for anchor in edges.iter().filter(|edge| anchors.contains(&(edge.venue.clone(), edge.symbol.clone()))) {
        for first in edges.iter().filter(|edge| edge.from == anchor.to
            && edge.to != anchor.from
            && (edge.venue.as_str(), edge.symbol.as_str()) != (anchor.venue.as_str(), anchor.symbol.as_str())) {
            for last in edges.iter().filter(|edge| edge.from == first.to
                && edge.to == anchor.from
                && (edge.venue.as_str(), edge.symbol.as_str()) != (anchor.venue.as_str(), anchor.symbol.as_str())
                && (edge.venue.as_str(), edge.symbol.as_str()) != (first.venue.as_str(), first.symbol.as_str())) {
                let legs = [&*anchor, first, last].into_iter().map(|edge| CycleLegConfig {
                    venue: edge.venue.clone(),
                    sell_asset: edge.from.clone(),
                    buy_asset: edge.to.clone(),
                    min_order_usd: Decimal::ZERO,
                }).collect::<Vec<_>>();
                let rotations = (0..legs.len()).map(|offset| {
                    (0..legs.len()).map(|index| {
                        let leg = &legs[(offset + index) % legs.len()];
                        format!("{}:{}>{}", leg.venue, leg.sell_asset, leg.buy_asset)
                    }).collect::<Vec<_>>().join("|")
                }).collect::<Vec<_>>();
                let signature = rotations.into_iter().min().unwrap_or_default();
                if seen.insert(signature.clone()) {
                    output.push(CycleConfig { name: signature, legs });
                    if output.len() >= max_cycles {
                        return output;
                    }
                }
            }
        }
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::model::{FeeRate, Level, MarketKey};

    fn d(s: &str) -> Decimal { s.parse().unwrap() }
    fn mk_book(v: &str, symbol: &str, base: &str, quote: &str, bid: &str, ask: &str, t: i64) -> Book {
        Book {
            market: MarketKey { venue: v.into(), native_symbol: symbol.into(), base: base.into(), quote: quote.into() },
            bids: vec![Level { price: d(bid), amount: d("1000") }],
            asks: vec![Level { price: d(ask), amount: d("1000") }],
            received_at_ms: t, sequence: None, health: BookHealth::Online,
        }
    }
    fn fees() -> BTreeMap<String, VenueFee> {
        ["venue_a", "venue_b", "venue_c"].into_iter().map(|v| (v.into(), VenueFee {
            maker: None, taker: Some(FeeRate { rate: d("0.001"), verified: true })
        })).collect()
    }
    fn cycle() -> CycleConfig {
        CycleConfig { name: "ASSET_A-ASSET_B-ASSET_C:venue_a->venue_b->venue_c".into(), legs: vec![
            CycleLegConfig { venue: "venue_a".into(), sell_asset: "ASSET_A".into(), buy_asset: "ASSET_B".into(), min_order_usd: d("3") },
            CycleLegConfig { venue: "venue_b".into(), sell_asset: "ASSET_B".into(), buy_asset: "ASSET_C".into(), min_order_usd: d("5") },
            CycleLegConfig { venue: "venue_c".into(), sell_asset: "ASSET_C".into(), buy_asset: "ASSET_A".into(), min_order_usd: d("1") },
        ]}
    }
    fn config() -> CycleScannerConfig {
        CycleScannerConfig { cycles: vec![cycle()], min_net_product: d("1.0020"),
            max_book_age_ms: 20_000, max_future_skew_ms: 1_000,
            max_history_per_cycle: 2_000, require_verified_fees: true, step_lengths: vec![2,3] }
    }

    #[test]
    fn checked_in_configuration_matches_supplied_cycle() {
        let cfg: CycleScannerConfig = serde_json::from_str(
            include_str!("../../config/three_way_cycles.json")
        ).unwrap();
        cfg.validate().unwrap();
        assert!(cfg.cycles.is_empty(), "production config must not pin the example route");
        assert_eq!(cfg.min_net_product, d("1.0020"));
        assert_eq!(cfg.max_future_skew_ms, 1_000);
        assert!(cfg.require_verified_fees);
        assert_eq!(cfg.step_lengths, vec![2, 3]);
    }

    #[test]
    fn cycle_validation_enforces_the_three_leg_ceiling() {
        let mut oversized = cycle();
        oversized.legs.push(CycleLegConfig {
            venue: "venue_d".into(),
            sell_asset: "ASSET_A".into(),
            buy_asset: "ASSET_D".into(),
            min_order_usd: Decimal::ZERO,
        });
        assert!(validate_cycle(&oversized).is_err());
    }

    #[test]
    fn generated_asset_cycle_validates_and_closes() {
        assert!(validate_cycle(&cycle()).is_ok());
        assert_eq!(cycle().legs[0].sell_asset, "ASSET_A");
        assert_eq!(cycle().legs[2].buy_asset, "ASSET_A");
    }

    #[test]
    fn inverse_last_leg_uses_the_ask_side_for_quote_to_base_conversion() {
        let books = vec![
            mk_book("venue_a","COIN_X/COIN_Y","COIN_X","COIN_Y","20","21",10_000),
            mk_book("venue_b","COIN_Y/COIN_Z","COIN_Y","COIN_Z","100","101",10_000),
            mk_book("venue_c","COIN_X/COIN_Z","COIN_X","COIN_Z","50_000","50_100",10_000),
        ];
        let generic_cycle = CycleConfig { name: "COIN_X-COIN_Y-COIN_Z".into(), legs: vec![
            CycleLegConfig { venue: "venue_a".into(), sell_asset: "COIN_X".into(), buy_asset: "COIN_Y".into(), min_order_usd: Decimal::ZERO },
            CycleLegConfig { venue: "venue_b".into(), sell_asset: "COIN_Y".into(), buy_asset: "COIN_Z".into(), min_order_usd: Decimal::ZERO },
            CycleLegConfig { venue: "venue_c".into(), sell_asset: "COIN_Z".into(), buy_asset: "COIN_X".into(), min_order_usd: Decimal::ZERO },
        ]};
        let mut cfg = config();
        cfg.min_net_product = Decimal::ZERO;
        let result = evaluate_cycle(&generic_cycle, &books, &fees(), &BTreeMap::from([
            ("ASSET_A".into(), d("50000")), ("ASSET_B".into(), d("100")), ("ASSET_C".into(), d("1"))
        ]), &cfg, 10_000);
        assert!(result.evaluation_valid);
        assert!(result.legs[2].used_inverse_ask);
        assert_eq!(result.legs[2].gross_rate, Decimal::ONE / d("50100"));
    }

    #[test]
    fn stale_or_too_far_future_books_are_rejected() {
        let books = vec![
            mk_book("venue_a","ASSET_A/ASSET_B","ASSET_A","ASSET_B","20","21",1),
            mk_book("venue_b","ASSET_B/ASSET_C","ASSET_B","ASSET_C","100","101",10_000),
            mk_book("venue_c","ASSET_A/ASSET_C","ASSET_A","ASSET_C","50000","50100",10_000),
        ];
        let mut cfg = config();
        cfg.max_book_age_ms = 5_000;
        let result = evaluate_cycle(&cycle(), &books, &fees(), &BTreeMap::new(), &cfg, 10_000);
        assert!(!result.evaluation_valid);
    }

    #[test]
    fn missing_books_do_not_count_as_losses() {
        let result = evaluate_cycle(&cycle(), &[], &fees(), &BTreeMap::new(), &config(), 10_000);
        let mut board = CycleScoreboard::default();
        board.record(&result, &config());
        let row = board.rows.values().next().unwrap();
        assert_eq!(row.attempts, 1);
        assert_eq!(row.evaluable_samples, 0);
        assert_eq!(row.unavailable_samples, 1);
    }

    #[test]
    fn scoreboard_tracks_consecutive_profitable_windows() {
        let mut board = CycleScoreboard::default();
        let mut cfg = config();
        cfg.max_book_age_ms = 2_000;
        for (t, profitable) in [(1_000, true), (2_000, true), (3_000, false)] {
            let outcome = CycleOutcome {
                cycle_id: "x".into(), evaluated_at_ms: t,
                gross_product: Decimal::ONE, net_product: if profitable { d("1.01") } else { d("0.99") },
                excess_pct: if profitable { d("1") } else { d("-1") }, profitable,
                evaluation_valid: true, tradeable_at_top: true, max_start_amount_at_top: Decimal::ONE,
                max_start_notional_usd: Some(Decimal::ONE), legs: vec![], inventory_requirements: vec![],
                unavailable_reason: None,
            };
            board.record(&outcome, &cfg);
        }
        let row = board.rows.get("x").unwrap();
        assert_eq!(row.max_profitable_streak, 2);
        assert_eq!(row.total_profitable_ms, 1_000);
    }

    #[test]
    fn two_leg_cross_venue_routes_are_always_scanned_with_longer_cycles_enabled() {
        let books = vec![
            mk_book("venue_a", "BTC/USDT", "BTC", "USDT", "101", "102", 10_000),
            mk_book("venue_b", "BTC/USDT", "BTC", "USDT", "99", "100", 10_000),
        ];
        let fee = |rate: &str| VenueFee {
            maker: None,
            taker: Some(FeeRate { rate: d(rate), verified: true }),
        };
        let fees = BTreeMap::from([
            ("venue_a".to_string(), fee("0.001")),
            ("venue_b".to_string(), fee("0.001")),
        ]);
        let mut cfg = config();
        cfg.step_lengths = vec![3];
        cfg.min_net_product = d("1.002");

        let candidates = generate_cycles(&books, &fees, &cfg, 10_000, 100);
        let two_leg = candidates.iter()
            .find(|candidate| candidate.legs.len() == 2)
            .expect("same-market books on two venues must create a two-leg route");
        assert_eq!(two_leg.legs.iter().map(|leg| leg.venue.as_str()).collect::<BTreeSet<_>>().len(), 2);

        let outcome = evaluate_cycle(two_leg, &books, &fees, &BTreeMap::new(), &cfg, 10_000);
        assert!(outcome.evaluation_valid, "{:?}", outcome.unavailable_reason);
        assert!(outcome.profitable, "net product was {}", outcome.net_product);
        assert_eq!(outcome.legs.len(), 2);
    }

    #[test]
    fn matched_two_leg_markets_remain_candidates_without_a_profitable_spread() {
        let books = vec![
            mk_book("venue_a", "DOGE/USDT", "DOGE", "USDT", "0.100", "0.101", 10_000),
            mk_book("venue_b", "DOGEUSDT", "DOGE", "USDT", "0.099", "0.102", 10_000),
        ];
        let mut cfg = config();
        cfg.step_lengths = vec![3];
        let candidates = generate_cycles(&books, &fees(), &cfg, 10_000, 100);
        assert!(candidates.iter().any(|candidate| candidate.legs.len() == 2),
            "market matching must be reported independently of whether a spread is profitable");
    }

    #[test]
    fn seeded_generator_only_returns_fee_verified_cycles_containing_the_exact_seed_market() {
        let books = vec![
            mk_book("venue_a", "A/B", "A", "B", "2", "2.1", 10_000),
            mk_book("venue_b", "B/C", "B", "C", "3", "3.1", 10_000),
            mk_book("venue_c", "C/A", "C", "A", "4", "4.1", 10_000),
            mk_book("venue_d", "D/E", "D", "E", "5", "5.1", 10_000),
        ];
        let fees = books.iter().map(|book| (
            format!("{}|{}", book.market.venue, book.market.native_symbol),
            VenueFee { maker: None, taker: Some(FeeRate { rate: d("0.001"), verified: true }) }
        )).collect::<BTreeMap<_, _>>();
        let anchors = vec![("venue_a".to_string(), "A/B".to_string())];
        let generated = generate_seeded_three_leg_cycles(&books, &fees, &config(), 10_000, 100, &anchors);
        assert!(!generated.is_empty());
        assert!(generated.iter().all(|route| route.legs.len() == 3
            && route.legs.iter().any(|leg| leg.venue == "venue_a"
                && leg.sell_asset == "A" && leg.buy_asset == "B")));
        let mut missing_fee = fees.clone();
        missing_fee.remove("venue_c|C/A");
        assert!(generate_seeded_three_leg_cycles(&books, &missing_fee, &config(), 10_000, 100, &anchors).is_empty());
    }

    #[test]
    fn automatic_generator_discovers_cycles_from_unconfigured_market_graphs() {
        let books = vec![
            mk_book("venue_a","ASSET_A/ASSET_B","ASSET_A","ASSET_B","20","21",10_000),
            mk_book("venue_b","ASSET_B/ASSET_C","ASSET_B","ASSET_C","100","101",10_000),
            mk_book("venue_c","ASSET_A/ASSET_C","ASSET_A","ASSET_C","50000","50100",10_000),
        ];
        let generated = generate_cycles(&books, &fees(), &config(), 10_000, 100);
        assert!(generated.iter().any(|c| validate_cycle(c).is_ok()
            && c.legs.iter().map(|l| l.venue.as_str()).collect::<BTreeSet<_>>().len() == 3));
        let mut board = CycleScoreboard::default();
        let outcomes = board.scan_discovered(&config(), &books, &fees(),
            &BTreeMap::new(), 10_000, 100);
        assert!(!outcomes.is_empty(), "scanner must discover a closed route from supplied books without a configured route");
    }
}

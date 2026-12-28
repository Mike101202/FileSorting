//! Three-exchange, three-leg spot-cycle screening for pre-positioned inventory.
//! Top-of-book only: a depth-aware sizing pass is required before trading.

use rust_decimal::Decimal;
use std::collections::{BTreeMap, BTreeSet};
use super::model::{Book, Opportunity, RouteLeg, VenueFee};

#[derive(Clone)]
struct DirectedEdge {
    venue: String, symbol: String, from: String, to: String,
    rate: Decimal, fee: Decimal, received_at_ms: i64,
}

fn verified_taker_fee(fees: &BTreeMap<String, VenueFee>, venue: &str) -> Option<Decimal> {
    let rate = fees.get(venue)?.verified_taker()?;
    (rate >= Decimal::ZERO && rate < Decimal::ONE).then_some(rate)
}

/// Find A -> B -> C -> A cycles using exactly three distinct venues.
/// Base-to-quote sells at best bid; quote-to-base buys at best ask.
/// Only fresh online books with verified taker fees are considered.
/// Each rotation is retained because its starting asset is a distinct
/// pre-positioning requirement. Returns are normalized to one input unit.
pub fn three_venue_cycle_opportunities(
    books: &[Book], fees: &BTreeMap<String, VenueFee>,
    max_age_ms: i64, now_ms: i64, min_net_return_pct: Decimal,
) -> Vec<Opportunity> {
    let mut edges = Vec::<DirectedEdge>::new();
    let mut assets = BTreeSet::<String>::new();

    for book in books {
        if book.validate(max_age_ms, now_ms).is_err() { continue; }
        let Some(fee) = verified_taker_fee(fees, &book.market.venue) else { continue; };
        let base = book.market.base.clone();
        let quote = book.market.quote.clone();
        assets.insert(base.clone());
        assets.insert(quote.clone());
        edges.push(DirectedEdge {
            venue: book.market.venue.clone(), symbol: book.market.native_symbol.clone(),
            from: base.clone(), to: quote.clone(), rate: book.bids[0].price,
            fee, received_at_ms: book.received_at_ms,
        });
        edges.push(DirectedEdge {
            venue: book.market.venue.clone(), symbol: book.market.native_symbol.clone(),
            from: quote, to: base, rate: Decimal::ONE / book.asks[0].price,
            fee, received_at_ms: book.received_at_ms,
        });
    }

    let mut out = Vec::new();
    for start in assets {
        let mut legs = Vec::with_capacity(3);
        let mut used_assets = BTreeSet::from([start.clone()]);
        let mut used_venues = BTreeSet::new();
        walk(&start, &start, &edges, &mut legs, &mut used_assets,
             &mut used_venues, Decimal::ONE, min_net_return_pct, &mut out);
    }
    out.sort_by(|a, b| b.net_return_pct.cmp(&a.net_return_pct)
        .then_with(|| a.start_asset.cmp(&b.start_asset)));
    out
}

fn walk(
    start: &str, current: &str, edges: &[DirectedEdge],
    legs: &mut Vec<RouteLeg>, used_assets: &mut BTreeSet<String>,
    used_venues: &mut BTreeSet<String>, amount: Decimal,
    min_return_pct: Decimal, out: &mut Vec<Opportunity>,
) {
    if legs.len() == 3 {
        if current == start {
            let pct = (amount - Decimal::ONE) * Decimal::from(100u32);
            if pct >= min_return_pct {
                let timestamps = legs.iter().filter_map(|leg| edges.iter().find(|edge|
                    edge.venue == leg.venue && edge.symbol == leg.symbol
                    && edge.from == leg.from_asset && edge.to == leg.to_asset
                ).map(|edge| edge.received_at_ms)).collect();
                out.push(Opportunity {
                    kind: "three_venue_prepositioned_cycle".into(),
                    start_asset: start.into(), end_asset: start.into(),
                    venue_buy: None, venue_sell: None, legs: legs.clone(),
                    input_amount: Decimal::ONE, output_amount: amount,
                    net_return_pct: pct, books_received_at_ms: timestamps,
                });
            }
        }
        return;
    }

    for edge in edges.iter().filter(|edge| edge.from == current) {
        if used_venues.contains(&edge.venue) { continue; }
        let closes = edge.to == start;
        if closes && legs.len() != 2 { continue; }
        if !closes && used_assets.contains(&edge.to) { continue; }
        let next_amount = amount * edge.rate * (Decimal::ONE - edge.fee);
        if next_amount <= Decimal::ZERO { continue; }

        legs.push(RouteLeg {
            venue: edge.venue.clone(), symbol: edge.symbol.clone(),
            from_asset: edge.from.clone(), to_asset: edge.to.clone(),
            reference_rate: edge.rate, taker_fee: edge.fee,
        });
        used_venues.insert(edge.venue.clone());
        if !closes { used_assets.insert(edge.to.clone()); }
        walk(start, &edge.to, edges, legs, used_assets, used_venues,
             next_amount, min_return_pct, out);
        if !closes { used_assets.remove(&edge.to); }
        used_venues.remove(&edge.venue);
        legs.pop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::model::{BookHealth, FeeRate, Level, MarketKey};
    fn d(s: &str) -> Decimal { s.parse().unwrap() }
    fn book(v: &str, sym: &str, base: &str, quote: &str, bid: &str, ask: &str) -> Book {
        Book {
            market: MarketKey { venue: v.into(), native_symbol: sym.into(),
                base: base.into(), quote: quote.into() },
            bids: vec![Level { price: d(bid), amount: d("100") }],
            asks: vec![Level { price: d(ask), amount: d("100") }],
            received_at_ms: 9_000, sequence: None, health: BookHealth::Online,
        }
    }
    fn fees() -> BTreeMap<String, VenueFee> {
        ["venue_a", "venue_b", "venue_c"].into_iter().map(|v| (v.into(),
            VenueFee { maker: None, taker: Some(FeeRate { rate: d("0.001"), verified: true }) }
        )).collect()
    }

    #[test]
    fn finds_cycle_across_three_distinct_venues() {
        let books = vec![
            book("venue_a", "A/B", "A", "B", "2.00", "2.01"),
            book("venue_b", "B/C", "B", "C", "3.00", "3.01"),
            book("venue_c", "C/A", "C", "A", "0.18", "0.181"),
        ];
        let found = three_venue_cycle_opportunities(&books, &fees(), 2_000, 10_000, d("0"));
        assert!(found.iter().any(|op| op.start_asset == "A" && op.legs.len() == 3
            && op.legs.iter().map(|leg| leg.venue.as_str()).collect::<BTreeSet<_>>().len() == 3
            && op.net_return_pct > Decimal::ZERO));
    }

    #[test]
    fn rejects_reusing_a_venue_for_two_legs() {
        let books = vec![
            book("venue_a", "A/B", "A", "B", "2.00", "2.01"),
            book("venue_a", "B/C", "B", "C", "3.00", "3.01"),
            book("venue_c", "C/A", "C", "A", "0.18", "0.181"),
        ];
        assert!(three_venue_cycle_opportunities(&books, &fees(), 2_000, 10_000, d("0")).is_empty());
    }

    #[test]
    fn requires_verified_fees_and_fresh_books() {
        let books = vec![
            book("venue_a", "A/B", "A", "B", "2.00", "2.01"),
            book("venue_b", "B/C", "B", "C", "3.00", "3.01"),
            book("venue_c", "C/A", "C", "A", "0.18", "0.181"),
        ];
        let mut missing = fees();
        missing.remove("venue_b");
        assert!(three_venue_cycle_opportunities(&books, &missing, 2_000, 10_000, d("0")).is_empty());
        assert!(three_venue_cycle_opportunities(&books, &fees(), 500, 10_000, d("0")).is_empty());
    }
}

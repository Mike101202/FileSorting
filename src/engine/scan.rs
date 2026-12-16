use rust_decimal::Decimal;
use std::collections::{BTreeMap, BTreeSet};

use super::model::{Book, FeeRate, Opportunity, RouteLeg, VenueFee};

fn fee(fees: &BTreeMap<String, VenueFee>, venue: &str) -> Option<Decimal> {
    fees.get(venue)?.verified_taker()
}

pub fn cross_exchange_opportunities(
    books: &[Book],
    fees: &BTreeMap<String, VenueFee>,
    max_age_ms: i64,
    now_ms: i64,
    min_net_return_pct: Decimal,
) -> Vec<Opportunity> {
    let mut groups: BTreeMap<(String, String), Vec<&Book>> = BTreeMap::new();
    for book in books {
        if book.validate(max_age_ms, now_ms).is_ok() {
            groups
                .entry((book.market.base.clone(), book.market.quote.clone()))
                .or_default()
                .push(book);
        }
    }

    let mut out = Vec::new();
    for ((base, quote), group) in groups {
        for buy in &group {
            for sell in &group {
                if buy.market.venue == sell.market.venue {
                    continue;
                }
                let (Some(buy_fee), Some(sell_fee)) =
                    (fee(fees, &buy.market.venue), fee(fees, &sell.market.venue))
                else {
                    continue;
                };
                let ask = &buy.asks[0];
                let bid = &sell.bids[0];
                if bid.price <= ask.price {
                    continue;
                }
                let qty = ask.amount.min(bid.amount);
                let cost = qty * ask.price;
                let proceeds = qty * bid.price;
                let total_cost = cost * (Decimal::ONE + buy_fee);
                let net_proceeds = proceeds * (Decimal::ONE - sell_fee);
                if total_cost <= Decimal::ZERO {
                    continue;
                }
                let net_pct = (net_proceeds / total_cost - Decimal::ONE) * Decimal::from(100u32);
                if net_pct < min_net_return_pct {
                    continue;
                }
                out.push(Opportunity {
                    kind: "cross_exchange_spot".into(),
                    start_asset: quote.clone(),
                    end_asset: quote.clone(),
                    venue_buy: Some(buy.market.venue.clone()),
                    venue_sell: Some(sell.market.venue.clone()),
                    legs: vec![
                        RouteLeg {
                            venue: buy.market.venue.clone(),
                            symbol: buy.market.native_symbol.clone(),
                            from_asset: quote.clone(),
                            to_asset: base.clone(),
                            reference_rate: Decimal::ONE / ask.price,
                            taker_fee: buy_fee,
                        },
                        RouteLeg {
                            venue: sell.market.venue.clone(),
                            symbol: sell.market.native_symbol.clone(),
                            from_asset: base.clone(),
                            to_asset: quote.clone(),
                            reference_rate: bid.price,
                            taker_fee: sell_fee,
                        },
                    ],
                    input_amount: total_cost,
                    output_amount: net_proceeds,
                    net_return_pct: net_pct,
                    books_received_at_ms: vec![buy.received_at_ms, sell.received_at_ms],
                });
            }
        }
    }
    out.sort_by(|a, b| b.net_return_pct.cmp(&a.net_return_pct));
    out
}

#[derive(Clone)]
struct Edge {
    symbol: String,
    from: String,
    to: String,
    rate: Decimal,
    fee: Decimal,
    timestamp: i64,
}

pub fn triangular_opportunities(
    books: &[Book],
    fees: &BTreeMap<String, VenueFee>,
    max_age_ms: i64,
    now_ms: i64,
    max_legs: usize,
    min_net_return_pct: Decimal,
) -> Vec<Opportunity> {
    let max_legs = max_legs.clamp(2, 5);
    let mut by_venue: BTreeMap<String, Vec<Edge>> = BTreeMap::new();
    for book in books {
        if book.validate(max_age_ms, now_ms).is_err() {
            continue;
        }
        let Some(taker_fee) = fee(fees, &book.market.venue) else {
            continue;
        };
        let bid = &book.bids[0];
        let ask = &book.asks[0];
        by_venue
            .entry(book.market.venue.clone())
            .or_default()
            .extend([
                Edge {
                    symbol: book.market.native_symbol.clone(),
                    from: book.market.base.clone(),
                    to: book.market.quote.clone(),
                    rate: bid.price,
                    fee: taker_fee,
                    timestamp: book.received_at_ms,
                },
                Edge {
                    symbol: book.market.native_symbol.clone(),
                    from: book.market.quote.clone(),
                    to: book.market.base.clone(),
                    rate: Decimal::ONE / ask.price,
                    fee: taker_fee,
                    timestamp: book.received_at_ms,
                },
            ]);
    }

    let mut out = Vec::new();
    for (venue, edges) in &by_venue {
        let mut assets = BTreeSet::new();
        for e in edges {
            assets.insert(e.from.clone());
        }
        for start in assets {
            let mut path = Vec::new();
            let mut visited = BTreeSet::new();
            visited.insert(start.clone());
            walk(
                venue,
                &start,
                &start,
                &edges,
                &mut path,
                &mut visited,
                Decimal::ONE,
                max_legs,
                min_net_return_pct,
                &mut out,
            );
        }
    }
    out.sort_by(|a, b| b.net_return_pct.cmp(&a.net_return_pct));
    out
}

fn walk(
    venue: &str,
    start: &str,
    current: &str,
    edges: &[Edge],
    path: &mut Vec<RouteLeg>,
    visited: &mut BTreeSet<String>,
    amount: Decimal,
    max_legs: usize,
    min_return: Decimal,
    out: &mut Vec<Opportunity>,
) {
    if path.len() >= max_legs {
        return;
    }
    for edge in edges.iter().filter(|e| e.from == current) {
        let closes = edge.to == start && path.len() >= 1;
        if !closes && visited.contains(&edge.to) {
            continue;
        }
        let output = amount * edge.rate * (Decimal::ONE - edge.fee);
        if output <= Decimal::ZERO {
            continue;
        }
        path.push(RouteLeg {
            venue: venue.to_string(),
            symbol: edge.symbol.clone(),
            from_asset: edge.from.clone(),
            to_asset: edge.to.clone(),
            reference_rate: edge.rate,
            taker_fee: edge.fee,
        });
        if closes {
            let pct = (output - Decimal::ONE) * Decimal::from(100u32);
            if pct >= min_return {
                out.push(Opportunity {
                    kind: "same_exchange_cycle".into(),
                    start_asset: start.to_string(),
                    end_asset: start.to_string(),
                    venue_buy: Some(venue.to_string()),
                    venue_sell: Some(venue.to_string()),
                    legs: path.clone(),
                    input_amount: Decimal::ONE,
                    output_amount: output,
                    net_return_pct: pct,
                    books_received_at_ms: edges
                        .iter()
                        .filter(|e| path.iter().any(|p| p.symbol == e.symbol))
                        .map(|e| e.timestamp)
                        .collect(),
                });
            }
        } else {
            visited.insert(edge.to.clone());
            walk(
                venue, start, &edge.to, edges, path, visited, output, max_legs, min_return, out,
            );
            visited.remove(&edge.to);
        }
        path.pop();
    }
}

#[allow(dead_code)]
fn _fee_rate(rate: Decimal) -> FeeRate {
    FeeRate {
        rate,
        verified: true,
    }
}

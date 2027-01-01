use crate::engine::{
    execution::{simulate, Conversion, MarketRules, Side},
    fees::FeePolicy,
    treasury::Treasury,
    Book,
};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RouteResult {
    pub venue: String,
    pub start_asset: String,
    pub input_amount: Decimal,
    pub output_amount: Decimal,
    pub net_return_pct: Decimal,
    pub conversions: Vec<Conversion>,
}
#[derive(Clone)]
struct Edge<'a> {
    book: &'a Book,
    from: String,
    to: String,
    side: Side,
}

/// Same-venue executable cycles. Each conversion consumes the actual net output
/// of the previous leg; all paths are bounded to three trades.
pub fn find_cycles(
    books: &[Book],
    fees: &BTreeMap<(String, String), FeePolicy>,
    rules: &BTreeMap<(String, String), MarketRules>,
    treasury: &Treasury,
    max_age_ms: i64,
    now_ms: i64,
    max_legs: usize,
    seed: Decimal,
    min_return_pct: Decimal,
) -> Vec<RouteResult> {
    let mut venues: BTreeMap<String, Vec<Edge>> = BTreeMap::new();
    for b in books {
        if b.validate(max_age_ms, now_ms).is_err() {
            continue;
        }
        if !fees.contains_key(&(b.market.venue.clone(), b.market.native_symbol.clone())) {
            continue;
        }
        venues.entry(b.market.venue.clone()).or_default().extend([
            Edge {
                book: b,
                from: b.market.base.clone(),
                to: b.market.quote.clone(),
                side: Side::SellBase,
            },
            Edge {
                book: b,
                from: b.market.quote.clone(),
                to: b.market.base.clone(),
                side: Side::BuyBase,
            },
        ]);
    }
    let mut out = Vec::new();
    for (venue, edges) in venues {
        let assets: BTreeSet<String> = edges.iter().map(|e| e.from.clone()).collect();
        for start in assets {
            let available = treasury.available(&venue, &start);
            if available <= Decimal::ZERO {
                continue;
            }
            let route_seed = seed.min(available);
            let mut path = Vec::new();
            let mut used = BTreeSet::new();
            used.insert(start.clone());
            walk(
                &venue,
                &start,
                &start,
                route_seed,
                &edges,
                fees,
                rules,
                max_age_ms,
                now_ms,
                max_legs.clamp(2, 3),
                min_return_pct,
                &mut path,
                &mut used,
                &mut out,
            );
        }
    }
    out.sort_by(|a, b| b.net_return_pct.cmp(&a.net_return_pct));
    out
}
#[allow(clippy::too_many_arguments)]
fn walk(
    venue: &str,
    start: &str,
    current: &str,
    amount: Decimal,
    edges: &[Edge<'_>],
    fees: &BTreeMap<(String, String), FeePolicy>,
    rules: &BTreeMap<(String, String), MarketRules>,
    age: i64,
    now: i64,
    max: usize,
    min: Decimal,
    path: &mut Vec<Conversion>,
    used: &mut BTreeSet<String>,
    out: &mut Vec<RouteResult>,
) {
    if path.len() >= max {
        return;
    }
    for e in edges.iter().filter(|e| e.from == current) {
        let closes = e.to == start && !path.is_empty();
        if !closes && used.contains(&e.to) {
            continue;
        }
        let key = (venue.to_string(), e.book.market.native_symbol.clone());
        let Some(fee) = fees.get(&key) else {
            continue;
        };
        let rule = rules.get(&key).cloned().unwrap_or_default();
        let Ok(c) = simulate(e.book, e.side, amount, fee, &rule, age, now) else {
            continue;
        };
        // A route is executable only when every intermediate leg consumes the
        // complete output of the previous leg. Carrying a partial fill forward
        // would silently strand inventory in an intermediate asset.
        if !c.unfilled_input.is_zero() {
            continue;
        }
        let next = c.output_amount;
        path.push(c);
        if closes {
            let initial = path.first().map(|p| p.input_amount).unwrap_or(Decimal::ONE);
            let pct = (next / initial - Decimal::ONE) * Decimal::from(100);
            if pct >= min {
                out.push(RouteResult {
                    venue: venue.into(),
                    start_asset: start.into(),
                    input_amount: initial,
                    output_amount: next,
                    net_return_pct: pct,
                    conversions: path.clone(),
                });
            }
        } else {
            used.insert(e.to.clone());
            walk(
                venue, start, &e.to, next, edges, fees, rules, age, now, max, min, path, used, out,
            );
            used.remove(&e.to);
        }
        path.pop();
    }
}

/// A linked sequence of direct cross-exchange trades funded by balances already
/// present at each venue. Each edge consumes quote inventory at its buy venue,
/// sells against pre-positioned base inventory at its sell venue, and carries
/// the resulting quote balance into the next edge. Every edge must have a
/// complete, verified rebalance estimate; this deliberately makes the first
/// implementation conservative rather than pretending inventory is transferred.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LinkedInventoryRouteStep {
    pub opportunity: crate::engine::direct::DirectOpportunity,
    pub net_profit: Decimal,
    pub net_return_pct: Decimal,
    pub base_rebalance_cost_quote: Decimal,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LinkedInventoryRoute {
    pub start_venue: String,
    pub quote_asset: String,
    pub input_amount: Decimal,
    pub output_amount: Decimal,
    pub profit: Decimal,
    pub net_return_pct: Decimal,
    pub pair_opportunities: usize,
    pub exchange_orders: usize,
    pub steps: Vec<LinkedInventoryRouteStep>,
}

fn linked_inventory_edge_profit(
    candidate: &crate::engine::direct::DirectOpportunity,
) -> Option<Decimal> {
    if !candidate.base_rebalance_cost_complete {
        return None;
    }
    let base_cost = candidate.base_rebalance_cost_quote?;
    Some(candidate.quote_proceeds - candidate.quote_cost - base_cost)
}

/// Link ranked pair opportunities into venue-to-venue quote-currency cycles.
/// Negative-return legs are allowed when the complete cycle remains profitable.
/// Each edge pays the verified base-asset restoration fee; quote proceeds stay
/// at the sell venue and fund the next edge, returning to the start venue when
/// the cycle closes. No quote principal is double-counted as a transfer.
pub fn find_linked_inventory_routes(
    candidates: &[crate::engine::direct::DirectOpportunity],
    max_legs: usize,
    min_return_pct: Decimal,
) -> Vec<LinkedInventoryRoute> {
    let max_legs = max_legs.clamp(2, 3);
    let mut by_buy_venue: BTreeMap<(String, String), Vec<usize>> = BTreeMap::new();
    for (index, candidate) in candidates.iter().enumerate() {
        if candidate.base_rebalance_cost_complete
            && candidate.base_rebalance_cost_quote.is_some()
            && candidate.quote_cost > Decimal::ZERO
            && candidate.buy_venue != candidate.sell_venue
        {
            by_buy_venue
                .entry((candidate.buy_venue.clone(), candidate.quote.clone()))
                .or_default()
                .push(index);
        }
    }

    fn walk_linked(
        start_venue: &str,
        current_venue: &str,
        quote: &str,
        amount: Decimal,
        initial: Decimal,
        candidates: &[crate::engine::direct::DirectOpportunity],
        edges: &BTreeMap<(String, String), Vec<usize>>,
        max_legs: usize,
        min_return_pct: Decimal,
        path: &mut Vec<usize>,
        used: &mut BTreeSet<usize>,
        visited: &mut BTreeSet<String>,
        out: &mut Vec<LinkedInventoryRoute>,
    ) {
        if path.len() >= max_legs || out.len() >= 1_000 {
            return;
        }
        let Some(next_edges) = edges.get(&(current_venue.to_owned(), quote.to_owned())) else {
            return;
        };
        for &index in next_edges {
            if used.contains(&index) {
                continue;
            }
            let candidate = &candidates[index];
            if candidate.quote_cost > amount {
                continue;
            }
            let Some(edge_profit) = linked_inventory_edge_profit(candidate) else {
                continue;
            };
            let next_amount = amount + edge_profit;
            if next_amount <= Decimal::ZERO {
                continue;
            }
            let closes = candidate.sell_venue == start_venue;
            if !closes && visited.contains(&candidate.sell_venue) {
                continue;
            }
            path.push(index);
            used.insert(index);
            if closes && path.len() >= 2 {
                let pct = (next_amount / initial - Decimal::ONE) * Decimal::from(100);
                if pct >= min_return_pct {
                    let steps: Vec<LinkedInventoryRouteStep> = path
                        .iter()
                        .filter_map(|i| {
                            let opportunity = candidates[*i].clone();
                            let net_profit = linked_inventory_edge_profit(&opportunity)?;
                            let base_rebalance_cost_quote = opportunity.base_rebalance_cost_quote?;
                            Some(LinkedInventoryRouteStep {
                                net_return_pct: net_profit / opportunity.quote_cost * Decimal::from(100),
                                opportunity,
                                net_profit,
                                base_rebalance_cost_quote,
                            })
                        })
                        .collect();
                    if steps.len() == path.len() {
                        out.push(LinkedInventoryRoute {
                            start_venue: start_venue.to_owned(),
                            quote_asset: quote.to_owned(),
                            input_amount: initial,
                            output_amount: next_amount,
                            profit: next_amount - initial,
                            net_return_pct: pct,
                            pair_opportunities: path.len(),
                            exchange_orders: path.len() * 2,
                            steps,
                        });
                    }
                }
            } else if !closes {
                visited.insert(candidate.sell_venue.clone());
                walk_linked(
                    start_venue, &candidate.sell_venue, quote, next_amount, initial,
                    candidates, edges, max_legs, min_return_pct, path, used, visited, out,
                );
                visited.remove(&candidate.sell_venue);
            }
            used.remove(&index);
            path.pop();
            if out.len() >= 1_000 {
                break;
            }
        }
    }

    let mut out = Vec::new();
    for (index, candidate) in candidates.iter().enumerate() {
        if !candidate.base_rebalance_cost_complete
            || candidate.base_rebalance_cost_quote.is_none()
            || candidate.quote_cost <= Decimal::ZERO
            || candidate.buy_venue == candidate.sell_venue
        {
            continue;
        }
        let mut path = vec![index];
        let mut used = BTreeSet::from([index]);
        let mut visited = BTreeSet::from([
            candidate.buy_venue.clone(),
            candidate.sell_venue.clone(),
        ]);
        let Some(edge_profit) = linked_inventory_edge_profit(candidate) else {
            continue;
        };
        let next_amount = candidate.quote_cost + edge_profit;
        if next_amount <= Decimal::ZERO {
            continue;
        }
        walk_linked(
            &candidate.buy_venue,
            &candidate.sell_venue,
            &candidate.quote,
            next_amount,
            candidate.quote_cost,
            candidates,
            &by_buy_venue,
            max_legs,
            min_return_pct,
            &mut path,
            &mut used,
            &mut visited,
            &mut out,
        );
    }
    out.sort_by(|a, b| {
        b.net_return_pct
            .cmp(&a.net_return_pct)
            .then_with(|| b.profit.cmp(&a.profit))
    });
    out.dedup_by(|a, b| {
        a.steps.iter().map(|s| (&s.opportunity.buy_venue, &s.opportunity.sell_venue, &s.opportunity.base))
            .eq(b.steps.iter().map(|s| (&s.opportunity.buy_venue, &s.opportunity.sell_venue, &s.opportunity.base)))
    });
    out
}

/// A cross-venue route step. Trade amounts are shown in canonical asset units;
/// the embedded Conversion retains the exchange-native quantities and fills.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum MultiVenueRouteStep {
    Trade {
        venue: String,
        market: String,
        from_asset: String,
        to_asset: String,
        canonical_input: Decimal,
        canonical_output: Decimal,
        conversion: Conversion,
    },
    Transfer {
        transfer: crate::engine::transfer::TransferSimulation,
    },
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MultiVenueRouteResult {
    pub start_venue: String,
    pub start_asset: String,
    pub input_amount: Decimal,
    pub output_amount: Decimal,
    pub net_return_pct: Decimal,
    pub trading_legs: usize,
    pub transfer_hops: usize,
    pub estimated_transfer_seconds: u64,
    pub steps: Vec<MultiVenueRouteStep>,
}
type Node = (String, String);
#[derive(Clone)]
enum MultiEdge<'a> {
    Trade {
        book: &'a Book,
        from: String,
        to: String,
        from_scale: Decimal,
        to_scale: Decimal,
        side: Side,
    },
    Transfer(&'a crate::engine::transfer::TransferRoute),
}

/// Search inventory-backed cross-venue cycles. Each node is (venue, canonical
/// asset); trading stays on one venue, while a verified withdrawal/deposit route
/// is an explicit edge with its own fee, limits and delay. A cycle is never
/// allowed to teleport inventory between exchanges.
pub fn find_multi_venue_routes(
    books: &[Book],
    fees: &BTreeMap<(String, String), FeePolicy>,
    rules: &BTreeMap<(String, String), MarketRules>,
    assets: &crate::engine::assets::AssetRegistry,
    transfers: &[crate::engine::transfer::TransferRoute],
    treasury: &Treasury,
    max_age_ms: i64,
    now_ms: i64,
    max_trading_legs: usize,
    seed: Decimal,
    min_return_pct: Decimal,
) -> Vec<MultiVenueRouteResult> {
    let mut graph: BTreeMap<Node, Vec<MultiEdge<'_>>> = BTreeMap::new();
    let mut start_codes: BTreeMap<Node, (String, Decimal)> = BTreeMap::new();
    for book in books {
        if book.validate(max_age_ms, now_ms).is_err() {
            continue;
        }
        let (Some(base), Some(quote)) = (
            assets.canonical_crypto(&book.market.venue, &book.market.base),
            assets.canonical_crypto(&book.market.venue, &book.market.quote),
        ) else {
            continue;
        };
        let base_scale = assets
            .get(&book.market.venue, &book.market.base)
            .map(|m| m.unit_scale)
            .unwrap_or(Decimal::ONE);
        let quote_scale = assets
            .get(&book.market.venue, &book.market.quote)
            .map(|m| m.unit_scale)
            .unwrap_or(Decimal::ONE);
        let base_node = (book.market.venue.clone(), base.to_string());
        let quote_node = (book.market.venue.clone(), quote.to_string());
        start_codes
            .entry(base_node.clone())
            .or_insert((book.market.base.clone(), base_scale));
        start_codes
            .entry(quote_node.clone())
            .or_insert((book.market.quote.clone(), quote_scale));
        if fees.contains_key(&(book.market.venue.clone(), book.market.native_symbol.clone())) {
            graph.entry(base_node).or_default().push(MultiEdge::Trade {
                book,
                from: base.into(),
                to: quote.into(),
                from_scale: base_scale,
                to_scale: quote_scale,
                side: Side::SellBase,
            });
            graph.entry(quote_node).or_default().push(MultiEdge::Trade {
                book,
                from: quote.into(),
                to: base.into(),
                from_scale: quote_scale,
                to_scale: base_scale,
                side: Side::BuyBase,
            });
        }
    }
    for transfer in transfers.iter().filter(|t| t.enabled && t.verified) {
        let from = (transfer.source_venue.clone(), transfer.asset.clone());
        graph
            .entry(from)
            .or_default()
            .push(MultiEdge::Transfer(transfer));
    }
    let max_trading_legs = max_trading_legs.clamp(2, 3);
    let mut out = Vec::new();
    for (start, (native_asset, scale)) in start_codes {
        let available = treasury.available(&start.0, &native_asset) * scale;
        if available <= Decimal::ZERO {
            continue;
        }
        let initial = if seed > Decimal::ZERO {
            seed.min(available)
        } else {
            available
        };
        if initial <= Decimal::ZERO {
            continue;
        }
        let mut path = Vec::new();
        let mut visited = BTreeSet::new();
        visited.insert(start.clone());
        walk_multi(
            &start,
            &start,
            initial,
            initial,
            0,
            0,
            0,
            &graph,
            fees,
            rules,
            treasury,
            max_age_ms,
            now_ms,
            max_trading_legs,
            4,
            min_return_pct,
            &mut path,
            &mut visited,
            &mut out,
        );
    }
    out.sort_by(|a, b| b.net_return_pct.cmp(&a.net_return_pct));
    out
}

#[allow(clippy::too_many_arguments)]
fn walk_multi(
    start: &Node,
    current: &Node,
    amount: Decimal,
    initial: Decimal,
    trading_legs: usize,
    transfer_hops: usize,
    transfer_seconds: u64,
    graph: &BTreeMap<Node, Vec<MultiEdge<'_>>>,
    fees: &BTreeMap<(String, String), FeePolicy>,
    rules: &BTreeMap<(String, String), MarketRules>,
    _treasury: &Treasury,
    age: i64,
    now: i64,
    max_trading_legs: usize,
    max_transfer_hops: usize,
    min_return: Decimal,
    path: &mut Vec<MultiVenueRouteStep>,
    visited: &mut BTreeSet<Node>,
    out: &mut Vec<MultiVenueRouteResult>,
) {
    if path.len() >= max_trading_legs + max_transfer_hops {
        return;
    }
    let Some(edges) = graph.get(current) else {
        return;
    };
    for edge in edges {
        let (next_node, next_amount, next_trades, next_transfers, next_seconds, step) = match edge {
            MultiEdge::Trade {
                book,
                from,
                to,
                from_scale,
                to_scale,
                side,
            } => {
                if trading_legs >= max_trading_legs {
                    continue;
                }
                let key = (book.market.venue.clone(), book.market.native_symbol.clone());
                let Some(fee) = fees.get(&key) else {
                    continue;
                };
                let rule = rules.get(&key).cloned().unwrap_or_default();
                let native_input = amount / *from_scale;
                let Ok(conversion) = simulate(book, *side, native_input, fee, &rule, age, now)
                else {
                    continue;
                };
                // Do not silently strand a partially filled amount at an intermediate venue.
                if conversion.unfilled_input > Decimal::ZERO {
                    continue;
                }
                let canonical_input = conversion.input_amount * *from_scale;
                let canonical_output = conversion.output_amount * *to_scale;
                if canonical_output <= Decimal::ZERO || canonical_input > amount {
                    continue;
                }
                let next = (book.market.venue.clone(), to.clone());
                let step = MultiVenueRouteStep::Trade {
                    venue: book.market.venue.clone(),
                    market: book.market.native_symbol.clone(),
                    from_asset: from.clone(),
                    to_asset: to.clone(),
                    canonical_input,
                    canonical_output,
                    conversion,
                };
                (
                    next,
                    canonical_output,
                    trading_legs + 1,
                    transfer_hops,
                    transfer_seconds,
                    step,
                )
            }
            MultiEdge::Transfer(route) => {
                if transfer_hops >= max_transfer_hops {
                    continue;
                }
                let Ok(simulation) = route.simulate(amount) else {
                    continue;
                };
                let next = (route.destination_venue.clone(), route.asset.clone());
                let seconds = transfer_seconds.saturating_add(simulation.estimated_seconds);
                let step = MultiVenueRouteStep::Transfer {
                    transfer: simulation.clone(),
                };
                (
                    next,
                    simulation.received,
                    trading_legs,
                    transfer_hops + 1,
                    seconds,
                    step,
                )
            }
        };
        if next_amount <= Decimal::ZERO {
            continue;
        }
        path.push(step);
        if next_node == *start && next_trades >= 2 && next_transfers > 0 {
            let pct = (next_amount / initial - Decimal::ONE) * Decimal::from(100);
            if pct >= min_return {
                out.push(MultiVenueRouteResult {
                    start_venue: start.0.clone(),
                    start_asset: start.1.clone(),
                    input_amount: initial,
                    output_amount: next_amount,
                    net_return_pct: pct,
                    trading_legs: next_trades,
                    transfer_hops: next_transfers,
                    estimated_transfer_seconds: next_seconds,
                    steps: path.clone(),
                });
            }
        } else if !visited.contains(&next_node) {
            visited.insert(next_node.clone());
            walk_multi(
                start,
                &next_node,
                next_amount,
                initial,
                next_trades,
                next_transfers,
                next_seconds,
                graph,
                fees,
                rules,
                _treasury,
                age,
                now,
                max_trading_legs,
                max_transfer_hops,
                min_return,
                path,
                visited,
                out,
            );
            visited.remove(&next_node);
        }
        path.pop();
    }
}

#[cfg(test)]
mod multi_venue_tests {
    use super::*;
    use crate::engine::{
        assets::{AssetClass, AssetMapping, AssetRegistry},
        fees::FeePolicy,
        transfer::TransferRoute,
        treasury::Balance,
    };
    fn d(s: &str) -> Decimal {
        s.parse().unwrap()
    }
    fn book(venue: &str, bid: &str, ask: &str) -> Book {
        Book {
            market: crate::engine::MarketKey {
                venue: venue.into(),
                native_symbol: "BTC/USDT".into(),
                base: "BTC".into(),
                quote: "USDT".into(),
            },
            bids: vec![crate::engine::Level {
                price: d(bid),
                amount: d("10"),
            }],
            asks: vec![crate::engine::Level {
                price: d(ask),
                amount: d("10"),
            }],
            received_at_ms: 10_000,
            sequence: Some(1),
            health: crate::engine::BookHealth::Online,
        }
    }
    fn mapping(venue: &str, code: &str, class: AssetClass) -> AssetMapping {
        AssetMapping {
            venue: venue.into(),
            exchange_asset_code: code.into(),
            canonical_asset: code.into(),
            canonical_asset_id: code.into(),
            market_count: 0,
            asset_class: class,
            identity_verified: true,
            unit_scale: Decimal::ONE,
            contract_address: None,
            chain: None,
        }
    }
    fn policy() -> FeePolicy {
        FeePolicy {
            rate: d("0.001"),
            fee_currency: "output".into(),
            rounding_increment: None,
            minimum_fee: None,
            third_token: None,
            third_token_per_quote: None,
            available_fee_token: None,
            confidence: "verified".into(),
            verified: true,
        }
    }
    #[test]
    fn same_venue_cycle_rejects_partial_intermediate_fill() {
        let mut shallow = book("a", "99", "100");
        shallow.bids[0].amount = d("0.1");
        let books = vec![shallow];
        let mut fees = BTreeMap::new();
        fees.insert(("a".into(), "BTC/USDT".into()), policy());
        let mut treasury = Treasury::default();
        treasury.balances.insert(
            "a|USDT".into(),
            Balance {
                total: d("1000"),
                available: d("1000"),
                reserved: Decimal::ZERO,
                in_flight: Decimal::ZERO,
                updated_at_ms: 10_000,
            },
        );
        let found = find_cycles(
            &books,
            &fees,
            &BTreeMap::new(),
            &treasury,
            2_000,
            10_000,
            3,
            d("1000"),
            d("-100"),
        );
        assert!(
            found.is_empty(),
            "a buy leg must not be followed by a sell that can consume only a fraction of its BTC"
        );
    }

    #[test]
    fn cross_venue_cycle_requires_and_prices_verified_transfers() {
        let books = vec![book("a", "99", "100"), book("b", "105", "106")];
        let mut assets = AssetRegistry::default();
        for venue in ["a", "b"] {
            assets.insert(mapping(venue, "BTC", AssetClass::Crypto));
            assets.insert(mapping(venue, "USDT", AssetClass::Stablecoin));
        }
        let mut fees = BTreeMap::new();
        fees.insert(("a".into(), "BTC/USDT".into()), policy());
        fees.insert(("b".into(), "BTC/USDT".into()), policy());
        let transfers = vec![
            TransferRoute {
                source_venue: "a".into(),
                destination_venue: "b".into(),
                asset: "BTC".into(),
                network: "chain".into(),
                withdrawal_fee: d("0.001"),
                minimum: d("0.001"),
                maximum: None,
                estimated_seconds: 60,
                enabled: true,
                verified: true,
            },
            TransferRoute {
                source_venue: "b".into(),
                destination_venue: "a".into(),
                asset: "USDT".into(),
                network: "chain".into(),
                withdrawal_fee: d("0.001"),
                minimum: d("0.001"),
                maximum: None,
                estimated_seconds: 60,
                enabled: true,
                verified: true,
            },
        ];
        let mut treasury = Treasury::default();
        treasury.balances.insert(
            "a|USDT".into(),
            Balance {
                total: d("10"),
                available: d("10"),
                reserved: Decimal::ZERO,
                in_flight: Decimal::ZERO,
                updated_at_ms: 10_000,
            },
        );
        let without_transfers = find_multi_venue_routes(
            &books,
            &fees,
            &BTreeMap::new(),
            &assets,
            &[],
            &treasury,
            2_000,
            10_000,
            3,
            d("10"),
            d("0.1"),
        );
        assert!(
            without_transfers.is_empty(),
            "cross-venue scan must not teleport assets"
        );
        let found = find_multi_venue_routes(
            &books,
            &fees,
            &BTreeMap::new(),
            &assets,
            &transfers,
            &treasury,
            2_000,
            10_000,
            3,
            d("10"),
            d("0.1"),
        );
        assert!(found.iter().any(|r| r.start_venue == "a"
            && r.start_asset == "USDT"
            && r.trading_legs == 2
            && r.transfer_hops == 2
            && r.net_return_pct > d("0")));
    }
}

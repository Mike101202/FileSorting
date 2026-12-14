use std::collections::BTreeMap;
use rust_decimal::Decimal;
use arb14_exchange_sweep::engine::{cross_exchange_opportunities, triangular_opportunities, Book, BookHealth, FeeRate, Level, MarketKey, VenueFee, planned_venues, AdapterKind};

fn d(s: &str) -> Decimal { s.parse().unwrap() }
fn book(venue: &str, base: &str, quote: &str, bid: &str, ask: &str) -> Book {
    Book {
        market: MarketKey { venue: venue.into(), native_symbol: format!("{base}/{quote}"), base: base.into(), quote: quote.into() },
        bids: vec![Level { price: d(bid), amount: d("10") }],
        asks: vec![Level { price: d(ask), amount: d("10") }],
        received_at_ms: 10_000, sequence: Some(1), health: BookHealth::Online,
    }
}
fn fee(rate: &str) -> VenueFee {
    VenueFee { maker: None, taker: Some(FeeRate { rate: d(rate), verified: true }) }
}

#[test]
fn venue_registry_contains_all_thirteen_planned_exchanges() {
    let venues = planned_venues();
    assert_eq!(venues.len(), 13);
    assert_eq!(venues.iter().filter(|v| v.adapter == AdapterKind::CcxtPro).count(), 11);
    assert_eq!(venues.iter().filter(|v| v.adapter == AdapterKind::NativeWebSocket).count(), 2);
}

#[test]
fn cross_exchange_scan_applies_both_verified_taker_fees() {
    let books = vec![book("buy", "BTC", "USDT", "99", "100"), book("sell", "BTC", "USDT", "102", "103")];
    let mut fees = BTreeMap::new();
    fees.insert("buy".into(), fee("0.001"));
    fees.insert("sell".into(), fee("0.001"));
    let found = cross_exchange_opportunities(&books, &fees, 2_000, 10_000, d("0"));
    assert_eq!(found.len(), 1);
    assert!(found[0].net_return_pct < d("2"));
    assert!(found[0].net_return_pct > d("1"));
}

#[test]
fn unknown_or_unverified_fee_blocks_opportunity() {
    let books = vec![book("buy", "BTC", "USDT", "99", "100"), book("sell", "BTC", "USDT", "102", "103")];
    let mut fees = BTreeMap::new();
    fees.insert("buy".into(), fee("0.001"));
    fees.insert("sell".into(), VenueFee { maker: None, taker: Some(FeeRate { rate: d("0"), verified: false }) });
    assert!(cross_exchange_opportunities(&books, &fees, 2_000, 10_000, d("0")).is_empty());
}

#[test]
fn stale_and_crossed_books_are_rejected() {
    let mut stale = book("buy", "BTC", "USDT", "99", "100");
    stale.received_at_ms = 1;
    assert!(stale.validate(2_000, 10_000).is_err());
    let mut crossed = book("buy", "BTC", "USDT", "99", "100");
    crossed.asks[0].price = d("98");
    assert!(crossed.validate(2_000, 10_000).is_err());
}

#[test]
fn same_venue_triangular_cycle_finds_profitable_cycle() {
    let books = vec![
        book("venue", "A", "B", "2.0", "2.01"),
        book("venue", "B", "C", "2.0", "2.01"),
        book("venue", "A", "C", "3.0", "3.01"),
    ];
    let mut fees = BTreeMap::new();
    fees.insert("venue".into(), fee("0"));
    let found = triangular_opportunities(&books, &fees, 2_000, 10_000, 3, d("0"));
    assert!(found.iter().any(|o| o.legs.len() == 3 && o.net_return_pct > d("0")));
}

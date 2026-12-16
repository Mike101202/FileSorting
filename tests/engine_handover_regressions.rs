//! Regression tests for the engine handover requirements (API as of 16 Dec 2026).
use arb14_exchange_sweep::engine::{
    assets::{AssetClass, AssetMapping, AssetRegistry},
    direct::scan_direct,
    execution::{simulate, MarketRules, Side},
    fees::FeePolicy,
    feed::{BookStore, LevelUpdate},
    journal::{replay, EventJournal, JournalEvent},
    risk::{assess, RiskConfig},
    treasury::{Balance, Treasury},
    Book, BookHealth, Level, MarketKey,
};
use rust_decimal::Decimal;
use std::collections::BTreeMap;

fn d(s: &str) -> Decimal {
    s.parse().unwrap()
}

fn lv(rows: &[(&str, &str)]) -> Vec<Level> {
    rows.iter()
        .map(|(p, a)| Level {
            price: d(p),
            amount: d(a),
        })
        .collect()
}

fn book(venue: &str, bids: &[(&str, &str)], asks: &[(&str, &str)]) -> Book {
    Book {
        market: MarketKey {
            venue: venue.into(),
            native_symbol: "BTC/USDT".into(),
            base: "BTC".into(),
            quote: "USDT".into(),
        },
        bids: lv(bids),
        asks: lv(asks),
        received_at_ms: 10_000,
        sequence: Some(5),
        health: BookHealth::Online,
    }
}

fn fee(rate: &str) -> FeePolicy {
    FeePolicy {
        rate: d(rate),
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

fn bal(x: &str) -> Balance {
    Balance {
        total: d(x),
        available: d(x),
        reserved: d("0"),
        in_flight: d("0"),
        updated_at_ms: 10_000,
    }
}

fn mapping(venue: &str, code: &str, class: AssetClass) -> AssetMapping {
    AssetMapping {
        venue: venue.into(),
        exchange_asset_code: code.into(),
        canonical_asset: code.into(),
        canonical_asset_id: code.into(),
        market_count: 1,
        asset_class: class,
        identity_verified: true,
        unit_scale: d("1"),
        contract_address: None,
        chain: None,
    }
}

#[test]
fn simulator_rounds_quantity_down_to_the_step() {
    let b = book("v", &[("99", "10")], &[("100", "10")]);
    let rules = MarketRules {
        amount_step: Some(d("0.1")),
        ..Default::default()
    };
    let buy = simulate(
        &b,
        Side::BuyBase,
        d("55.55"),
        &fee("0.001"),
        &rules,
        2_000,
        10_000,
    )
    .unwrap();
    assert_eq!(buy.filled_base % d("0.1"), d("0"));
    let sell = simulate(
        &b,
        Side::SellBase,
        d("0.5555"),
        &fee("0.001"),
        &rules,
        2_000,
        10_000,
    )
    .unwrap();
    assert_eq!(sell.filled_base % d("0.1"), d("0"));
}

#[test]
fn direct_scan_finds_a_profitable_small_size_when_the_full_size_is_not() {
    let buy = book("buyv", &[("99", "10")], &[("100", "1"), ("110", "10")]);
    let sell = book("sellv", &[("104", "11")], &[("105", "11")]);
    let mut assets = AssetRegistry::default();
    for v in ["buyv", "sellv"] {
        assets.insert(mapping(v, "BTC", AssetClass::Crypto));
        assets.insert(mapping(v, "USDT", AssetClass::Stablecoin));
    }
    let mut t = Treasury::default();
    t.balances.insert("buyv|USDT".into(), bal("1100"));
    t.balances.insert("sellv|BTC".into(), bal("11"));
    let mut fees = BTreeMap::new();
    fees.insert(
        ("buyv".to_string(), "BTC/USDT".to_string()),
        fee("0.001"),
    );
    fees.insert(
        ("sellv".to_string(), "BTC/USDT".to_string()),
        fee("0.001"),
    );
    let found = scan_direct(
        &[buy, sell],
        &fees,
        &BTreeMap::new(),
        &assets,
        &t,
        2_000,
        10_000,
        d("0"),
    );
    assert!(!found.is_empty(), "profitable smaller trade was missed");
}

#[test]
fn failed_snapshot_invalidates_existing_book() {
    let mut s = BookStore::default();
    let b = book("v", &[("99", "1")], &[("100", "1")]);
    let key = b.market.clone();
    s.snapshot(b.clone(), None, true, true).unwrap();
    assert!(s.snapshot(b, None, false, false).is_err());
    assert_ne!(s.get(&key).unwrap().health, BookHealth::Online);
}

#[test]
fn delta_without_sequence_on_a_sequenced_book_is_rejected() {
    let mut s = BookStore::default();
    let b = book("v", &[("99", "1")], &[("100", "1")]);
    let key = b.market.clone();
    s.snapshot(b, None, true, true).unwrap();
    let r = s.delta(
        &key,
        10_100,
        None,
        None,
        None,
        &[LevelUpdate {
            price: d("99"),
            amount: d("2"),
        }],
        &[],
        true,
    );
    assert!(
        r.is_err(),
        "unsequenced delta was applied to a sequenced book"
    );
}

#[test]
fn journal_recovers_from_a_torn_final_line() {
    let path =
        std::env::temp_dir().join(format!("review2_journal_{}.jsonl", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let ev = |id: &str| JournalEvent {
        schema: 2,
        event_id: id.into(),
        event_type: "snap".into(),
        venue: None,
        market: None,
        exchange_ts_ms: None,
        received_ts_ms: 1,
        ingest_monotonic_ns: 0,
        sequence: None,
        payload: serde_json::json!({}),
    };
    {
        let mut j = EventJournal::open(&path).unwrap();
        j.append(&ev("e1")).unwrap();
    }
    use std::io::Write;
    std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap()
        .write_all(b"{\"schema\":2,\"event_id\":\"e2\",\"ev")
        .unwrap();
    {
        let mut j = EventJournal::open(&path).unwrap();
        j.append(&ev("e3")).unwrap();
    }
    let n = replay(&path, |_| Ok(())).expect("replay after open repair");
    assert_eq!(n, 2);
    let _ = std::fs::remove_file(&path);
}

#[test]
fn replay_alone_tolerates_a_torn_final_line() {
    let path =
        std::env::temp_dir().join(format!("review2_replay_{}.jsonl", std::process::id()));
    let _ = std::fs::remove_file(&path);
    std::fs::write(
        &path,
        b"{\"schema\":2,\"event_id\":\"e1\",\"event_type\":\"s\",\"venue\":null,\"market\":null,\"exchange_ts_ms\":null,\"received_ts_ms\":1,\"sequence\":null,\"payload\":{}}\n{\"schema\":2,\"ev",
    )
    .unwrap();
    let n = replay(&path, |_| Ok(())).expect("replay must tolerate a torn trailing record");
    assert_eq!(n, 1);
    let _ = std::fs::remove_file(&path);
}

#[test]
fn default_limits_do_not_approve_unbounded_notional() {
    let mut cfg = RiskConfig::default();
    cfg.stop_new_trades = false;
    let g = assess(
        &[],
        &Treasury::default(),
        "v",
        "USDT",
        d("0"),
        true,
        d("1"),
        d("1000000000000"),
        &cfg,
        10_000,
    );
    assert!(!g.approved, "unbounded notional approved with default limits");
}

#[test]
fn single_venue_exposure_limit_is_enforced() {
    let mut cfg = RiskConfig::default();
    cfg.stop_new_trades = false;
    cfg.max_route_notional = d("1000000");
    cfg.max_single_venue_exposure = d("10");
    let mut t = Treasury::default();
    t.balances.insert("v|USDT".into(), bal("100000"));
    let g = assess(
        &[],
        &t,
        "v",
        "USDT",
        d("50000"),
        true,
        d("1"),
        d("50000"),
        &cfg,
        10_000,
    );
    assert!(
        !g.approved,
        "trade exceeded the configured venue exposure cap"
    );
}

#[test]
fn default_risk_config_blocks_trading() {
    let g = assess(
        &[],
        &Treasury::default(),
        "v",
        "USDT",
        d("0"),
        true,
        d("1"),
        d("1"),
        &RiskConfig::default(),
        10_000,
    );
    assert!(!g.approved);
}

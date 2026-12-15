use anyhow::Result;
use arb14_exchange_sweep::engine::{
    assets::AssetRegistry,
    direct::scan_direct,
    fees::{FeePolicy, FeeRegistry},
    journal::{EventJournal, JournalEvent},
    market_registry::MarketRegistry,
    monitor::JsonlTail,
    opportunity::OpportunityTracker,
    ripple::{RippleConfig, RippleEngine, RippleStudy},
    route::find_cycles,
    treasury::Treasury,
    Book,
};
use rust_decimal::Decimal;
use std::{collections::BTreeMap, time::Duration};

fn load_treasury(path: &str) -> Result<Treasury> {
    Ok(serde_json::from_str(&std::fs::read_to_string(path)?)?)
}
fn fee_policies(
    books: &[Book],
    registry: &FeeRegistry,
    treasury: &Treasury,
    now: i64,
) -> BTreeMap<(String, String), FeePolicy> {
    let mut out = BTreeMap::new();
    for b in books {
        let token = registry
            .venues
            .get(&b.market.venue)
            .and_then(|r| {
                r.third_token.clone().or_else(|| {
                    r.fee_currency
                        .get(6..)
                        .filter(|_| r.fee_currency.to_ascii_lowercase().starts_with("third:"))
                        .map(str::to_owned)
                })
            })
            .map(|t| treasury.available(&b.market.venue, &t));
        if let Some(p) =
            registry.resolve_taker(&b.market.venue, &b.market.native_symbol, now, token)
        {
            out.insert((b.market.venue.clone(), b.market.native_symbol.clone()), p);
        }
    }
    out
}
fn record(
    journal: &mut EventJournal,
    ev: arb14_exchange_sweep::engine::opportunity::OpportunityEvent,
    now: i64,
) -> Result<()> {
    journal.append(&JournalEvent {
        schema: 1,
        event_id: format!("{}:{}:{}", ev.opportunity_id, ev.state, now),
        event_type: format!("opportunity_{}", ev.state),
        venue: None,
        market: None,
        exchange_ts_ms: None,
        received_ts_ms: now,
        ingest_monotonic_ns: 0,
        sequence: None,
        payload: serde_json::to_value(ev)?,
    })?;
    Ok(())
}
#[tokio::main]
async fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().collect();
    let book_path = args
        .get(1)
        .map(String::as_str)
        .unwrap_or("data/live_books.jsonl");
    let fee_path = args
        .get(2)
        .map(String::as_str)
        .unwrap_or("fee_registry.json");
    let treasury_path = args.get(3).map(String::as_str).unwrap_or("treasury.json");
    let asset_path = args
        .get(4)
        .map(String::as_str)
        .unwrap_or("asset_registry.jsonl");
    let market_path = args
        .get(5)
        .map(String::as_str)
        .unwrap_or("normalized_market_data/markets.jsonl");
    let assets = AssetRegistry::load_jsonl(asset_path)?;
    let markets = MarketRegistry::load_jsonl(market_path)?;
    let fee_registry = FeeRegistry::load(fee_path)?;
    let treasury = load_treasury(treasury_path)?;
    let rules = markets.rules_map();
    let mut tail = JsonlTail::open(book_path)?;
    let mut latest: BTreeMap<(String, String), Book> = BTreeMap::new();
    let mut tracker = OpportunityTracker::default();
    let mut ripple = RippleEngine::default();
    let ripple_cfg = RippleConfig::default();
    let mut ripple_study = RippleStudy::default();
    let mut journal = EventJournal::open("data/opportunities.jsonl")?;
    let mut ticker = tokio::time::interval(Duration::from_millis(250));
    println!(
        "Independent arbitrage monitor started; reading completed JSONL records from {book_path}"
    );
    loop {
        ticker.tick().await;
        let new_books: Vec<Book> = tail.read_new()?;
        let mut shocks = Vec::new();
        if new_books.is_empty() {
            let now = chrono::Utc::now().timestamp_millis();
            for ev in tracker.expire(now, 1_500) {
                record(&mut journal, ev, now)?;
            }
            continue;
        }
        for b in new_books {
            if markets.eligible(&b.market.venue, &b.market.native_symbol)
                && assets.market_is_crypto_crypto(&b.market.venue, &b.market.base, &b.market.quote)
            {
                if let Some(s) = ripple.on_book(&b, b.received_at_ms, &ripple_cfg) {
                    shocks.push(s);
                }
                latest.insert((b.market.venue.clone(), b.market.native_symbol.clone()), b);
            }
        }
        let books: Vec<Book> = latest.values().cloned().collect();
        let now = chrono::Utc::now().timestamp_millis();
        let fees = fee_policies(&books, &fee_registry, &treasury, now);
        for shock in shocks {
            let base = assets
                .canonical_crypto(&shock.venue, &shock.base)
                .unwrap_or(shock.base.as_str());
            let quote = assets
                .canonical_crypto(&shock.venue, &shock.quote)
                .unwrap_or(shock.quote.as_str());
            let fee_rate = fees
                .get(&(shock.venue.clone(), shock.market.clone()))
                .map(|p| p.rate);
            journal.append(&JournalEvent {
                schema: 1,
                event_id: format!(
                    "shock:{}:{}:{}",
                    shock.venue, shock.market, shock.received_ts_ms
                ),
                event_type: "market_shock".into(),
                venue: Some(shock.venue.clone()),
                market: Some(shock.market.clone()),
                exchange_ts_ms: shock.exchange_ts_ms,
                received_ts_ms: shock.received_ts_ms,
                ingest_monotonic_ns: 0,
                sequence: None,
                payload: serde_json::to_value(&shock)?,
            })?;
            for response in ripple_study.ingest(shock.clone(), base, quote, fee_rate, 5_000) {
                journal.append(&JournalEvent {
                    schema: 1,
                    event_id: format!(
                        "ripple:{}:{}:{}",
                        response.response_type, response.target_venue, response.target_market
                    ),
                    event_type: "ripple_response".into(),
                    venue: Some(response.target_venue.clone()),
                    market: Some(response.target_market.clone()),
                    exchange_ts_ms: None,
                    received_ts_ms: now,
                    ingest_monotonic_ns: 0,
                    sequence: None,
                    payload: serde_json::to_value(response)?,
                })?;
            }
        }
        let direct = scan_direct(
            &books,
            &fees,
            &rules,
            &assets,
            &treasury,
            2_000,
            now,
            Decimal::ZERO,
        );
        let cycles = find_cycles(
            &books,
            &fees,
            &rules,
            &treasury,
            2_000,
            now,
            5,
            Decimal::ONE,
            Decimal::ZERO,
        );
        for o in direct.iter().take(20) {
            let id = format!(
                "direct:{}:{}:{}:{}",
                o.base, o.quote, o.buy_venue, o.sell_venue
            );
            if let Some(ev) = tracker.observe(id, o.net_return_pct, now) {
                record(&mut journal, ev, now)?;
                println!(
                    "DIRECT {:>9}% {} {} -> {} profit={} {}",
                    o.net_return_pct, o.base, o.buy_venue, o.sell_venue, o.profit, o.quote
                );
            }
        }
        for o in cycles.iter().take(20) {
            let path = o
                .conversions
                .iter()
                .map(|c| c.symbol.as_str())
                .collect::<Vec<_>>()
                .join(">");
            let id = format!("cycle:{}:{}:{}", o.venue, o.start_asset, path);
            if let Some(ev) = tracker.observe(id, o.net_return_pct, now) {
                record(&mut journal, ev, now)?;
                println!(
                    "CYCLE {:>9}% {} {} -> {} legs={}",
                    o.net_return_pct,
                    o.venue,
                    o.start_asset,
                    o.output_amount,
                    o.conversions.len()
                );
            }
        }
        for ev in tracker.expire(now, 1_500) {
            record(&mut journal, ev, now)?;
        }
    }
}

use anyhow::{Context, Result};
use chrono::Utc;
use rust_decimal::Decimal;
use serde::Serialize;
use serde_json::json;
use std::{
    collections::BTreeMap,
    env,
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};
use tokio::sync::mpsc;

use arb14_exchange_sweep::engine::{
    assets::AssetRegistry,
    ccxt_feed::launch_ccxt_feeds,
    direct::scan_direct,
    execution::MarketRules,
    feed::{BookStore, MarketEvent},
    fees::{FeePolicy, FeeRegistry},
    journal::{EventJournal, JournalEvent},
    market_registry::MarketRegistry,
    native_feed::launch_native_feeds,
    opportunity::{OpportunityEvent, OpportunityTracker},
    orders::{ExecutionMode, OrderLedger, TradeControl},
    risk::{self, RiskConfig},
    ripple::{RippleEngine, RippleResponse, RippleStudy},
    route::find_cycles,
    treasury::Treasury,
    Book, BookHealth,
};

static EVENT_ID: AtomicU64 = AtomicU64::new(1);

fn decimal_env(name: &str, default: &str) -> Decimal {
    env::var(name).ok().and_then(|s| s.parse().ok()).unwrap_or_else(|| default.parse().unwrap())
}

fn append_jsonl<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    if let Some(parent) = path.parent() { fs::create_dir_all(parent)?; }
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    serde_json::to_writer(&mut file, value)?;
    file.write_all(b"\n")?;
    file.flush()?;
    Ok(())
}

fn journal_event(journal: &mut EventJournal, event: &MarketEvent) -> Result<()> {
    let (event_type, venue, market, exchange_ts_ms, received_ts_ms, sequence) = match event {
        MarketEvent::Snapshot { book, exchange_ts_ms, .. } =>
            ("snapshot", Some(book.market.venue.clone()), Some(book.market.native_symbol.clone()),
             *exchange_ts_ms, book.received_at_ms, book.sequence),
        MarketEvent::Delta { market, exchange_ts_ms, received_at_ms, sequence, .. } =>
            ("delta", Some(market.venue.clone()), Some(market.native_symbol.clone()),
             *exchange_ts_ms, *received_at_ms, *sequence),
        MarketEvent::Heartbeat { venue, received_at_ms } =>
            ("heartbeat", Some(venue.clone()), None, None, *received_at_ms, None),
        MarketEvent::Fault { venue, received_at_ms, .. } =>
            ("fault", Some(venue.clone()), None, None, *received_at_ms, None),
    };
    let n = EVENT_ID.fetch_add(1, Ordering::Relaxed);
    journal.append(&JournalEvent {
        schema: 1,
        event_id: format!("{received_ts_ms}-{n}"),
        event_type: event_type.into(),
        venue,
        market,
        exchange_ts_ms,
        received_ts_ms,
        sequence,
        payload: serde_json::to_value(event)?,
    })
}

fn load_treasury(path: &Path) -> Result<Treasury> {
    if !path.exists() { return Ok(Treasury::default()); }
    Ok(serde_json::from_slice(&fs::read(path)?)?)
}

fn load_trade_control(path: &Path) -> TradeControl {
    TradeControl::load(path)
}

fn append_direct_opportunities(
    changed: &Book,
    store: &BookStore,
    assets: &AssetRegistry,
    fees: &FeeRegistry,
    rules: &BTreeMap<(String, String), MarketRules>,
    treasury: &Treasury,
    tracker: &mut OpportunityTracker,
    control: &TradeControl,
    risk_config: &RiskConfig,
    order_ledger: &mut OrderLedger,
    out_path: &Path,
    cycle_path: &Path,
    order_path: &Path,
    now_ms: i64,
) -> Result<()> {
    let Some(base_id) = assets.canonical_crypto(&changed.market.venue, &changed.market.base).map(str::to_owned) else { return Ok(()); };
    let Some(quote_id) = assets.canonical_crypto(&changed.market.venue, &changed.market.quote).map(str::to_owned) else { return Ok(()); };

    let all = store.all();
    // Only compare books whose base and quote have verified canonical identities.
    // This prevents a coincidentally matching ticker from being treated as one asset.
    let relevant: Vec<Book> = all.iter().filter(|b| {
        assets.canonical_crypto(&b.market.venue, &b.market.base) == Some(base_id.as_str())
            && assets.canonical_crypto(&b.market.venue, &b.market.quote) == Some(quote_id.as_str())
    }).cloned().collect();

    let mut policies: BTreeMap<(String, String), FeePolicy> = BTreeMap::new();
    for b in &relevant {
        if let Some(policy) = fees.resolve_taker(&b.market.venue, &b.market.native_symbol, now_ms, None) {
            policies.insert((b.market.venue.clone(), b.market.native_symbol.clone()), policy);
        }
    }

    if !policies.is_empty() {
        let opportunities = scan_direct(
            &relevant, &policies, rules, assets, treasury,
            risk_config.max_book_age_ms, now_ms, risk_config.min_net_return_pct,
        );

        for opportunity in opportunities {
            let id = format!("{}|{}|{}|{}", opportunity.base, opportunity.quote,
                opportunity.buy_venue, opportunity.sell_venue);
            if let Some(event) = tracker.observe(id, opportunity.net_return_pct, now_ms) {
                append_jsonl(out_path, &json!({"event": event, "opportunity": opportunity}))?;
            }

            // Paper execution is opt-in. This runtime contains no live order adapter.
            if control.mode == ExecutionMode::Paper && !control.stop_new_trades {
                if let (Some(buy_book), Some(sell_book)) = (
                    relevant.iter().find(|b| b.market.venue == opportunity.buy_venue && b.market.native_symbol == opportunity.buy.symbol),
                    relevant.iter().find(|b| b.market.venue == opportunity.sell_venue && b.market.native_symbol == opportunity.sell.symbol),
                ) {
                    let buy_gate = risk::assess(
                        &[buy_book], treasury, &opportunity.buy_venue, &opportunity.buy.input_asset,
                        opportunity.buy.input_amount, true, opportunity.net_return_pct,
                        opportunity.quote_cost, risk_config, now_ms,
                    );
                    let sell_gate = risk::assess(
                        &[sell_book], treasury, &opportunity.sell_venue, &opportunity.sell.input_asset,
                        opportunity.sell.input_amount, true, opportunity.net_return_pct,
                        opportunity.quote_cost, risk_config, now_ms,
                    );
                    if buy_gate.approved && sell_gate.approved {
                        let n = EVENT_ID.fetch_add(1, Ordering::Relaxed);
                        let buy = order_ledger.paper_order(format!("paper-{now_ms}-{n}-buy"), &opportunity.buy, &buy_gate, now_ms);
                        let sell = order_ledger.paper_order(format!("paper-{now_ms}-{n}-sell"), &opportunity.sell, &sell_gate, now_ms);
                        if let (Ok(buy), Ok(sell)) = (buy, sell) {
                            append_jsonl(order_path, &json!({"buy": buy, "sell": sell, "opportunity": opportunity}))?;
                        }
                    }
                }
            }
        }
    }

    // Same-venue, depth-aware multi-leg cycles are available as a separate,
    // opt-in workload. It is intentionally isolated from the direct scanner so
    // graph expansion cannot delay market-data ingestion.
    if env::var("ARB_ENABLE_CYCLE_SCAN").as_deref() == Ok("1") {
        let venue_books: Vec<Book> = all.into_iter().filter(|b| {
            b.market.venue == changed.market.venue
                && assets.canonical_crypto(&b.market.venue, &b.market.base).is_some()
                && assets.canonical_crypto(&b.market.venue, &b.market.quote).is_some()
        }).collect();
        let mut venue_fees = BTreeMap::new();
        for b in &venue_books {
            if let Some(policy) = fees.resolve_taker(&b.market.venue, &b.market.native_symbol, now_ms, None) {
                venue_fees.insert((b.market.venue.clone(), b.market.native_symbol.clone()), policy);
            }
        }
        if !venue_fees.is_empty() {
            for cycle in find_cycles(
                &venue_books, &venue_fees, rules, treasury,
                risk_config.max_book_age_ms, now_ms, 5, Decimal::ONE,
                risk_config.min_net_return_pct,
            ) {
                append_jsonl(cycle_path, &cycle)?;
            }
        }
    }

    for closed in tracker.expire(now_ms, risk_config.max_book_age_ms.saturating_mul(3)) {
        append_jsonl::<OpportunityEvent>(out_path, &closed)?;
    }
    Ok(())
}

fn process_ripple(
    book: &Book,
    assets: &AssetRegistry,
    fees: &FeeRegistry,
    detector: &mut RippleEngine,
    study: &mut RippleStudy,
    shock_path: &Path,
    response_path: &Path,
    now_ms: i64,
) -> Result<()> {
    let Some(base) = assets.canonical_crypto(&book.market.venue, &book.market.base) else { return Ok(()); };
    let Some(quote) = assets.canonical_crypto(&book.market.venue, &book.market.quote) else { return Ok(()); };
    let cfg = arb14_exchange_sweep::engine::ripple::RippleConfig {
        shock_threshold_pct: decimal_env("ARB_SHOCK_THRESHOLD_PCT", "0.35"),
        max_book_age_ms: 2_000,
    };
    if let Some(shock) = detector.on_book(book, now_ms, &cfg) {
        let fee_rate = fees.resolve_taker(&book.market.venue, &book.market.native_symbol, now_ms, None).map(|p| p.rate);
        append_jsonl(shock_path, &shock)?;
        let responses: Vec<RippleResponse> = study.ingest(shock, base, quote, fee_rate, 60_000);
        for response in responses { append_jsonl(response_path, &response)?; }
    }
    Ok(())
}

#[tokio::main]
async fn main() -> Result<()> {
    let root = PathBuf::from(env::var("ARB_DATA_DIR").unwrap_or_else(|_| ".".into()));
    let market_path = root.join("normalized_market_data/market_eligibility.jsonl");
    let asset_path = root.join("normalized_market_data/exchange_asset_registry.jsonl");
    let fee_path = root.join("config/fees.json");
    let treasury_path = root.join("config/treasury.json");
    let control_path = root.join("config/trade_control.json");

    let markets = MarketRegistry::load_jsonl(&market_path)
        .with_context(|| format!("market catalogue unavailable at {}; retain the existing normalized JSONL data beside the project", market_path.display()))?;
    let assets = AssetRegistry::load_jsonl(&asset_path)
        .with_context(|| format!("asset registry unavailable at {}; ticker-only matches must remain unverified", asset_path.display()))?;
    let fees = if fee_path.exists() { FeeRegistry::load(&fee_path)? } else { FeeRegistry::default() };
    let treasury = load_treasury(&treasury_path)?;
    let control = load_trade_control(&control_path);
    let rules = markets.rules_map();

    let risk_config = RiskConfig {
        stop_new_trades: control.stop_new_trades,
        max_book_age_ms: 1_500,
        min_net_return_pct: decimal_env("ARB_MIN_NET_RETURN_PCT", "0.20"),
        max_route_notional: Decimal::ZERO,
        max_single_venue_exposure: Decimal::ZERO,
    };

    let journal_path = root.join("data/journal/market_events.jsonl");
    let opportunity_path = root.join("data/opportunities/direct.jsonl");
    let cycle_path = root.join("data/opportunities/cycles.jsonl");
    let shock_path = root.join("data/ripple/shocks.jsonl");
    let response_path = root.join("data/ripple/responses.jsonl");
    let order_path = root.join("data/orders/paper_orders.jsonl");
    let mut journal = EventJournal::open(&journal_path)?;
    let (tx, mut rx) = mpsc::channel::<MarketEvent>(100_000);

    // Independent venue tasks: a failure or reconnect at one exchange does not
    // stop the other feeds. Each adapter owns its own connection lifecycle.
    let ccxt_tasks = launch_ccxt_feeds(&markets, &assets, tx.clone());
    let native_tasks = launch_native_feeds(&markets, &assets, tx.clone());
    drop(tx);

    let subscriptions: usize = arb14_exchange_sweep::engine::planned_venues().iter()
        .map(|v| markets.subscriptions_for_venue(v.id, &assets).len()).sum();
    eprintln!(
        "ARB engine started: {} market records, {} non-fiat crypto/crypto subscriptions, {} venue feed tasks ({} CCXT, {} native). Mode={:?}; live order placement is disabled.",
        markets.len(), subscriptions, ccxt_tasks.len() + native_tasks.len(),
        ccxt_tasks.len(), native_tasks.len(), control.mode
    );
    if assets.len() == 0 {
        eprintln!("WARNING: asset registry is empty. Identity-safe arbitrage requires verified asset mappings.");
    }
    if fees.venues.is_empty() {
        eprintln!("WARNING: fee registry is empty. Unknown fees correctly block profitability calculations.");
    }
    if treasury.balances.is_empty() {
        eprintln!("INFO: treasury is empty. Market data and ripple research run; inventory-funded direct opportunities require config/treasury.json.");
    }

    let mut books = BookStore::default();
    let mut tracker = OpportunityTracker::default();
    let mut ripple_detector = RippleEngine::default();
    let mut ripple_study = RippleStudy::default();
    let mut order_ledger = OrderLedger::default();

    while let Some(event) = rx.recv().await {
        journal_event(&mut journal, &event)?;
        match event {
            MarketEvent::Snapshot { book, exchange_ts_ms, complete, checksum_valid } => {
                let venue = book.market.venue.clone();
                match books.snapshot(book.clone(), exchange_ts_ms, complete, checksum_valid) {
                    Ok(()) => {
                        let now = Utc::now().timestamp_millis();
                        process_ripple(&book, &assets, &fees, &mut ripple_detector, &mut ripple_study,
                            &shock_path, &response_path, now)?;
                        append_direct_opportunities(&book, &books, &assets, &fees, &rules, &treasury,
                            &mut tracker, &control, &risk_config, &mut order_ledger,
                            &opportunity_path, &cycle_path, &order_path, now)?;
                    }
                    Err(error) => {
                        books.mark_venue(&venue, BookHealth::Recovering);
                        eprintln!("Rejected snapshot {venue} {}: {error}", book.market.native_symbol);
                    }
                }
            }
            MarketEvent::Delta { market, exchange_ts_ms, received_at_ms, sequence, previous_sequence, bids, asks, checksum_valid } => {
                if let Err(error) = books.delta(&market, received_at_ms, exchange_ts_ms, sequence,
                    previous_sequence, &bids, &asks, checksum_valid) {
                    books.mark_venue(&market.venue, BookHealth::Recovering);
                    eprintln!("Book resync required {} {}: {error}", market.venue, market.native_symbol);
                } else if let Some(book) = books.get(&market).cloned() {
                    let now = Utc::now().timestamp_millis();
                    process_ripple(&book, &assets, &fees, &mut ripple_detector, &mut ripple_study,
                        &shock_path, &response_path, now)?;
                    append_direct_opportunities(&book, &books, &assets, &fees, &rules, &treasury,
                        &mut tracker, &control, &risk_config, &mut order_ledger,
                        &opportunity_path, &cycle_path, &order_path, now)?;
                }
            }
            MarketEvent::Fault { venue, category, detail, .. } => {
                books.mark_venue(&venue, BookHealth::Degraded);
                eprintln!("Venue {venue} fault [{category}]: {detail}");
            }
            MarketEvent::Heartbeat { .. } => {}
        }
    }

    Ok(())
}

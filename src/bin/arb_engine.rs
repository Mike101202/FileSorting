use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{hash_map::DefaultHasher, BTreeMap, BTreeSet},
    hash::{Hash, Hasher},
    env,
    fs::{self, File, OpenOptions},
    io::{BufRead, BufReader, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    str::FromStr,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex, OnceLock, RwLock,
    },
    time::{Duration, Instant},
};
use tokio::sync::{mpsc, watch};

use arb14_exchange_sweep::engine::{
    allocation::{select_paper_candidates, AllocationPolicy},
    asset_networks::AssetNetworkRegistry,
    assets::AssetRegistry,
    ccxt_feed::launch_ccxt_feeds,
    ccxt_pro_single_feed::launch_ccxt_pro_single_symbol_feeds,
    ccxt_ticker_feed::launch_ccxt_ticker_feeds,
    discovery::{PairKey, PriceIndex, PriceDifference, TickerQuote},
    candidate_depth::verify as verify_candidate_depth,
    direct::{books_for_pair, scan_direct, scan_pair_direct_candidates, DirectOpportunity},
    execution::{MarketRules, Side},
    paper::{apply_pair, PaperLiquidityLedger},
    feed::{BookStore, MarketEvent},
    fees::{FeePolicy, FeeRecord, FeeRegistry},
    journal::{EventJournal, JournalEvent},
    market_registry::MarketRegistry,
    monitor::JsonlTail,
    native_feed::launch_native_feeds,
    opportunity::{OpportunityEvent, OpportunityTracker},
    orders::{ExecutionMode, OrderLedger, TradeControl},
    reconcile::{CircuitResetEvent, FillLedger, ObservedFill},
    ripple::{RippleEngine, RippleResponse, RippleStudy},
    risk::{self, RiskConfig},
    route::{find_cycles, find_linked_inventory_routes, find_multi_venue_routes},
    transfer::TransferRoute,
    treasury::{
        reconcile_account_inventory, AccountBalanceBaseline, Balance, InventoryDeltaLedger,
        InventoryMovement, Treasury,
    },
    Book, BookHealth, Level, MarketKey,
};

static EVENT_ID: AtomicU64 = AtomicU64::new(1);
static PROCESS_START: OnceLock<Instant> = OnceLock::new();
static DIRECT_BEST: OnceLock<Mutex<BTreeMap<(String, String), (i64, Option<DirectOpportunity>)>>> =
    OnceLock::new();
static DIRECT_PAIR_CANDIDATES: OnceLock<
    Mutex<BTreeMap<(String, String), (i64, Vec<DirectOpportunity>)>>,
> = OnceLock::new();
static LAST_STATUS_PRINT_MS: AtomicU64 = AtomicU64::new(0);

#[derive(Default)]
struct EngineCounters {
    events: AtomicU64,
    snapshots: AtomicU64,
    deltas: AtomicU64,
    faults: AtomicU64,
    last_event_ns: AtomicU64,
    queue_depth: AtomicU64,
}

fn monotonic_ns() -> u64 {
    PROCESS_START
        .get_or_init(Instant::now)
        .elapsed()
        .as_nanos()
        .min(u64::MAX as u128) as u64
}

fn decimal_env(name: &str, default: &str) -> Decimal {
    env::var(name)
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or_else(|| default.parse().unwrap())
}

/// Consume validated full-book snapshots written by the unified market collector.
/// The collector remains the sole order-book feed owner; this bridge fans its
/// durable JSONL output into the scanner's existing event/journal pipeline.
fn launch_collector_book_reader(
    path: PathBuf,
    tx: mpsc::Sender<MarketEvent>,
) -> Result<std::thread::JoinHandle<()>> {
    let mut file = File::open(&path)
        .with_context(|| format!("open collector book stream {}", path.display()))?;
    file.seek(SeekFrom::End(0))
        .with_context(|| format!("seek collector book stream {}", path.display()))?;
    let generation_path = path.with_file_name("live_books.generation");
    let initial_generation = fs::read_to_string(&generation_path)
        .ok()
        .and_then(|value| value.trim().parse::<u64>().ok())
        .unwrap_or(0);
    Ok(std::thread::spawn(move || {
        let mut reader = BufReader::new(file);
        let mut pending = String::new();
        let mut generation = initial_generation;
        loop {
            // The collector rewrites this rolling file periodically. A
            // generation sidecar detects truncate-and-regrow races where the
            // new file is already longer than our old read position.
            let current_generation = fs::read_to_string(&generation_path)
                .ok()
                .and_then(|value| value.trim().parse::<u64>().ok())
                .unwrap_or(generation);
            let position = reader.stream_position().unwrap_or(0);
            let length = reader.get_ref().metadata().map(|m| m.len()).unwrap_or(position);
            if current_generation != generation || length < position {
                pending.clear();
                if reader.seek(SeekFrom::Start(0)).is_err() {
                    std::thread::sleep(Duration::from_millis(100));
                    continue;
                }
                generation = current_generation;
            }
            let mut chunk = String::new();
            match reader.read_line(&mut chunk) {
                Ok(0) => std::thread::sleep(Duration::from_millis(20)),
                Ok(_) => {
                    pending.push_str(&chunk);
                    // The collector writes JSON and its trailing newline in
                    // separate calls. Never discard a record read mid-write.
                    if !pending.ends_with('\n') {
                        if pending.len() > 8 * 1024 * 1024 {
                            eprintln!("Collector book bridge discarded an oversized unterminated record");
                            pending.clear();
                        }
                        continue;
                    }
                    let line = std::mem::take(&mut pending);
                    let Ok(book) = serde_json::from_str::<Book>(&line) else { continue; };
                    let now = Utc::now().timestamp_millis();
                    if book.validate(2_000, now).is_err() {
                        continue;
                    }
                    let event = MarketEvent::Snapshot {
                        book,
                        exchange_ts_ms: None,
                        complete: true,
                        checksum_valid: true,
                        raw_payload: None,
                    };
                    if tx.blocking_send(event).is_err() {
                        break;
                    }
                }
                Err(error) => {
                    eprintln!("Collector book bridge read failed: {error}");
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
        }
    }))
}

fn append_jsonl<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    serde_json::to_writer(&mut file, value)?;
    file.write_all(b"\n")?;
    file.flush()?;
    Ok(())
}

/// Append a critical paper-ledger record and request stable storage before
/// allowing the in-memory paper portfolio to advance. This is intentionally
/// separate from high-volume market-data journaling.
fn append_jsonl_durable<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    serde_json::to_writer(&mut file, value)?;
    file.write_all(b"\n")?;
    file.flush()?;
    file.sync_data()?;
    Ok(())
}

fn replace_jsonl<T: Serialize>(path: &Path, values: &[T]) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut bytes = Vec::new();
    for value in values {
        serde_json::to_writer(&mut bytes, value)?;
        bytes.push(b'\n');
    }
    fs::write(path, bytes)?;
    Ok(())
}

fn journal_event(event: &MarketEvent, ingest_monotonic_ns: u64) -> Result<JournalEvent> {
    let (event_type, venue, market, exchange_ts_ms, received_ts_ms, sequence) = match event {
        MarketEvent::Snapshot {
            book,
            exchange_ts_ms,
            ..
        } => (
            "snapshot",
            Some(book.market.venue.clone()),
            Some(book.market.native_symbol.clone()),
            *exchange_ts_ms,
            book.received_at_ms,
            book.sequence,
        ),
        MarketEvent::Delta {
            market,
            exchange_ts_ms,
            received_at_ms,
            sequence,
            ..
        } => (
            "delta",
            Some(market.venue.clone()),
            Some(market.native_symbol.clone()),
            *exchange_ts_ms,
            *received_at_ms,
            *sequence,
        ),
        MarketEvent::Heartbeat {
            venue,
            received_at_ms,
        } => (
            "heartbeat",
            Some(venue.clone()),
            None,
            None,
            *received_at_ms,
            None,
        ),
        MarketEvent::Fault {
            venue,
            received_at_ms,
            ..
        } => (
            "fault",
            Some(venue.clone()),
            None,
            None,
            *received_at_ms,
            None,
        ),
        MarketEvent::MarketFault { market, received_at_ms, .. } => (
            "market_fault",
            Some(market.venue.clone()),
            Some(market.native_symbol.clone()),
            None,
            *received_at_ms,
            None,
        ),
        MarketEvent::PollMetric { venue, market, received_at_ms, .. } => (
            "poll_metric",
            Some(venue.clone()),
            Some(market.clone()),
            None,
            *received_at_ms,
            None,
        ),
    };
    let n = EVENT_ID.fetch_add(1, Ordering::Relaxed);
    Ok(JournalEvent {
        schema: 2,
        event_id: format!("{received_ts_ms}-{n}"),
        event_type: event_type.into(),
        venue,
        market,
        exchange_ts_ms,
        received_ts_ms,
        ingest_monotonic_ns,
        sequence,
        payload: serde_json::to_value(event)?,
    })
}

fn venue_id(value: &str) -> String {
    match value.to_ascii_lowercase().as_str() {
        "btc markets" | "btcmarkets" => "btcmarkets".into(),
        "gate.io" | "gateio" => "gate".into(),
        "crypto.com" | "cryptocom" => "cryptocom".into(),
        "coinbase exchange" | "coinbase" => "coinbase".into(),
        other => other.replace(' ', "").replace('.', ""),
    }
}

fn decimal_value(value: &Value) -> Result<Decimal> {
    let text = value
        .as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| value.to_string());
    Decimal::from_str(&text).with_context(|| format!("invalid decimal in order-book JSON: {text}"))
}

fn parse_levels(value: &Value) -> Result<Vec<Level>> {
    let rows = value
        .as_array()
        .context("order-book side is not an array")?;
    rows.iter()
        .map(|row| {
            if let Some(pair) = row.as_array() {
                Ok(Level {
                    price: decimal_value(pair.first().context("missing level price")?)?,
                    amount: decimal_value(pair.get(1).context("missing level amount")?)?,
                })
            } else {
                Ok(Level {
                    price: decimal_value(row.get("price").context("missing object level price")?)?,
                    amount: decimal_value(
                        row.get("amount")
                            .or_else(|| row.get("qty"))
                            .or_else(|| row.get("size"))
                            .context("missing object level amount")?,
                    )?,
                })
            }
        })
        .collect()
}

fn timestamp_value(value: &Value) -> Option<i64> {
    if let Some(n) = value.as_i64() {
        return Some(n);
    }
    let text = value.as_str()?;
    if let Ok(n) = text.parse::<i64>() {
        return Some(n);
    }
    DateTime::parse_from_rfc3339(text)
        .ok()
        .map(|dt| dt.timestamp_millis())
}

/// Parse the original exchange_book_probe / arb14 JSONL record without
/// discarding the raw full-depth payload or relying on the old CSV summary.
fn parse_snapshot_record(value: &Value) -> Result<Book> {
    let exchange = value
        .get("exchange")
        .and_then(Value::as_str)
        .context("snapshot has no exchange")?;
    let native_symbol = value
        .get("market")
        .and_then(Value::as_str)
        .context("snapshot has no native market")?;
    let base = value
        .get("base")
        .and_then(Value::as_str)
        .context("snapshot has no base asset")?;
    let quote = value
        .get("quote")
        .and_then(Value::as_str)
        .context("snapshot has no quote asset")?;
    let raw = value.get("raw_payload").unwrap_or(&Value::Null);
    let bids_value = raw
        .get("bids")
        .filter(|v| v.is_array())
        .or_else(|| value.get("bids_top_5"))
        .context("snapshot has no bid depth")?;
    let asks_value = raw
        .get("asks")
        .filter(|v| v.is_array())
        .or_else(|| value.get("asks_top_5"))
        .context("snapshot has no ask depth")?;
    // Prefer an explicit body/headers receive timestamp. The original REST
    // probe records captured_at_utc plus request_elapsed_ms; for those records,
    // derive the local receive time instead of treating request start as receipt.
    let captured_at = timestamp_value(value.get("captured_at_utc").unwrap_or(&Value::Null));
    let elapsed_ms = value
        .get("request_elapsed_ms")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let received = timestamp_value(
        value
            .get("response_body_received_at_utc")
            .unwrap_or(&Value::Null),
    )
    .or_else(|| {
        timestamp_value(
            value
                .get("response_headers_received_at_utc")
                .unwrap_or(&Value::Null),
        )
    })
    .or_else(|| captured_at.map(|t| t.saturating_add(elapsed_ms)))
    .context("snapshot has no usable local receive timestamp")?;
    let _exchange_ts = timestamp_value(value.get("exchange_timestamp_raw").unwrap_or(&Value::Null))
        .filter(|t| *t > 1_000_000_000_000);
    let sequence = value.get("sequence_raw").and_then(|v| {
        v.as_str()
            .and_then(|s| s.parse().ok())
            .or_else(|| v.as_u64())
    });
    let valid = value
        .get("valid_shape")
        .and_then(Value::as_bool)
        .unwrap_or(true)
        && value
            .get("http_status")
            .and_then(Value::as_i64)
            .unwrap_or(200)
            == 200;
    let book = Book {
        market: MarketKey {
            venue: venue_id(exchange),
            native_symbol: native_symbol.into(),
            base: base.into(),
            quote: quote.into(),
        },
        bids: parse_levels(bids_value)?,
        asks: parse_levels(asks_value)?,
        received_at_ms: received,
        sequence,
        health: if valid {
            BookHealth::Online
        } else {
            BookHealth::Offline
        },
    };
    Ok(book)
}

/// Parse the earlier 14-venue sweep schema (exchange/coin/quote/received_at).
/// The native market ID is resolved against the saved market catalogue, not
/// guessed from a ticker string.
fn parse_legacy_sweep_record(value: &Value, markets: &MarketRegistry) -> Result<Book> {
    let exchange = value
        .get("exchange")
        .and_then(Value::as_str)
        .context("legacy snapshot has no exchange")?;
    let base = value
        .get("coin")
        .and_then(Value::as_str)
        .context("legacy snapshot has no coin")?;
    let quote = value
        .get("quote")
        .and_then(Value::as_str)
        .context("legacy snapshot has no quote")?;
    let market = markets
        .find_by_assets(exchange, base, quote)
        .with_context(|| format!("no eligible native market for {exchange} {base}/{quote}"))?;
    let raw = value
        .get("raw")
        .or_else(|| value.get("raw_payload"))
        .unwrap_or(&Value::Null);
    let bids = raw
        .get("bids")
        .filter(|v| v.is_array())
        .or_else(|| value.get("bids"))
        .context("legacy snapshot has no bid levels")?;
    let asks = raw
        .get("asks")
        .filter(|v| v.is_array())
        .or_else(|| value.get("asks"))
        .context("legacy snapshot has no ask levels")?;
    let received = timestamp_value(value.get("received_at").unwrap_or(&Value::Null))
        .or_else(|| {
            timestamp_value(
                value
                    .get("response_body_received_at_utc")
                    .unwrap_or(&Value::Null),
            )
        })
        .or_else(|| {
            timestamp_value(value.get("requested_at").unwrap_or(&Value::Null)).map(|t| {
                t.saturating_add(value.get("elapsed_ms").and_then(Value::as_i64).unwrap_or(0))
            })
        })
        .context("legacy snapshot has no receive timestamp")?;
    let sequence = raw
        .get("lastUpdateId")
        .and_then(Value::as_u64)
        .or_else(|| raw.get("sequence").and_then(Value::as_u64))
        .or_else(|| value.get("sequence").and_then(Value::as_u64));
    let ok = value.get("ok").and_then(Value::as_bool).unwrap_or(true);
    Ok(Book {
        market: MarketKey {
            venue: market.venue.clone(),
            native_symbol: market.native_symbol.clone(),
            base: market.base.clone(),
            quote: market.quote.clone(),
        },
        bids: parse_levels(bids)?,
        asks: parse_levels(asks)?,
        received_at_ms: received,
        sequence,
        health: if ok {
            BookHealth::Online
        } else {
            BookHealth::Offline
        },
    })
}

#[derive(Deserialize)]
struct AccountInventoryFile {
    schema_version: u32,
    accounts: Vec<AccountBalanceBaseline>,
}

/// Rebuild spendable scanner inventory from timestamped per-account exchange
/// baselines plus the fill movements replayed from immutable trade history.
/// A legacy venue-level treasury remains a compatibility fallback only when
/// no account baseline file exists.
fn load_account_baselines(root: &Path) -> Result<Option<Vec<AccountBalanceBaseline>>> {
    let baseline_path = root.join("data/inventory/account_balances.json");
    if !baseline_path.exists() {
        return Ok(None);
    }
    let file: AccountInventoryFile = serde_json::from_slice(&fs::read(&baseline_path)?)
        .with_context(|| {
            format!(
                "decode account inventory baseline {}",
                baseline_path.display()
            )
        })?;
    if file.schema_version != 1 {
        anyhow::bail!(
            "unsupported account inventory baseline schema version {}",
            file.schema_version
        );
    }
    Ok(Some(file.accounts))
}

fn inventory_max_age_ms() -> i64 {
    env::var("ARB_INVENTORY_MAX_AGE_MS")
        .ok()
        .and_then(|value| value.parse::<i64>().ok())
        .filter(|value| *value > 0)
        .unwrap_or(86_400_000)
}

fn rebuild_account_treasury(
    baselines: &[AccountBalanceBaseline],
    movements: &[InventoryMovement],
    max_age_ms: i64,
) -> Result<Treasury> {
    reconcile_account_inventory(
        baselines,
        movements,
        Utc::now().timestamp_millis(),
        max_age_ms,
    )
    .map_err(anyhow::Error::msg)
    .context("account inventory reconciliation failed; refusing to fund opportunities")
}

fn publish_account_treasury(
    baselines: &[AccountBalanceBaseline],
    movements: &[InventoryMovement],
    max_age_ms: i64,
    shared: &Arc<RwLock<Treasury>>,
) -> Result<()> {
    let rebuilt = rebuild_account_treasury(baselines, movements, max_age_ms)?;
    *shared
        .write()
        .map_err(|_| anyhow::anyhow!("working treasury lock poisoned"))? = rebuilt;
    Ok(())
}

fn load_treasury(path: &Path) -> Result<Treasury> {
    if !path.exists() {
        return Ok(Treasury::default());
    }
    Ok(serde_json::from_slice(&fs::read(path)?)?)
}

fn paper_book_fingerprint(book: &Book) -> u64 {
    let mut hasher = DefaultHasher::new();
    book.market.venue.hash(&mut hasher);
    book.market.native_symbol.hash(&mut hasher);
    for level in book.bids.iter().chain(book.asks.iter()) {
        level.price.normalize().to_string().hash(&mut hasher);
        level.amount.normalize().to_string().hash(&mut hasher);
    }
    hasher.finish()
}

fn load_paper_order_ids(path: &Path, ledger: &mut OrderLedger) -> Result<()> {
    // An explicit reset starts a fresh paper epoch. The reset marker is
    // appended by load_paper_treasury immediately afterwards; on later
    // restarts it also tells recovery to ignore identifiers from older epochs.
    if env::var("ARB_PAPER_RESET").ok().as_deref() == Some("1") || !path.exists() {
        ledger.clear_seen_order_ids();
        return Ok(());
    }
    let file = File::open(path).with_context(|| format!("open paper order journal {}", path.display()))?;
    let mut reader = BufReader::new(file);
    let mut bytes = Vec::new();
    loop {
        bytes.clear();
        if reader.read_until(b'\n', &mut bytes)? == 0 {
            break;
        }
        if bytes.last() != Some(&b'\n') {
            break;
        }
        let line = std::str::from_utf8(&bytes).context("paper order journal is not UTF-8")?;
        if line.trim().is_empty() {
            continue;
        }
        let record: Value = serde_json::from_str(line).context("decode paper order journal record")?;
        if record.get("paper_inventory_reset").and_then(Value::as_bool) == Some(true) {
            ledger.clear_seen_order_ids();
            continue;
        }
        for side in ["buy", "sell"] {
            if let Some(id) = record
                .get(side)
                .and_then(|order| order.get("order_id"))
                .and_then(Value::as_str)
            {
                ledger.remember_order_id(id.to_string());
            }
        }
    }
    Ok(())
}

fn load_paper_liquidity(path: &Path, ledger: &mut PaperLiquidityLedger) -> Result<()> {
    if env::var("ARB_PAPER_RESET").ok().as_deref() == Some("1") || !path.exists() {
        ledger.clear();
        return Ok(());
    }
    let file = File::open(path)
        .with_context(|| format!("open paper order journal {}", path.display()))?;
    let mut reader = BufReader::new(file);
    let mut bytes = Vec::new();
    loop {
        bytes.clear();
        if reader.read_until(b'\n', &mut bytes)? == 0 {
            break;
        }
        if bytes.last() != Some(&b'\n') {
            break;
        }
        let line = std::str::from_utf8(&bytes).context("paper order journal is not UTF-8")?;
        if line.trim().is_empty() {
            continue;
        }
        let record: Value =
            serde_json::from_str(line).context("decode paper order journal record")?;
        if record.get("paper_inventory_reset").and_then(Value::as_bool) == Some(true) {
            ledger.clear();
            continue;
        }
        for name in ["buy", "sell"] {
            let Some(order) = record.get(name) else {
                continue;
            };
            let venue = order
                .get("venue")
                .and_then(Value::as_str)
                .context("paper order has no venue")?;
            let symbol = order
                .get("symbol")
                .and_then(Value::as_str)
                .context("paper order has no symbol")?;
            let side: Side = serde_json::from_value(
                order.get("side").context("paper order has no side")?.clone(),
            )
            .context("decode paper order side")?;
            for fill in order
                .get("fills")
                .and_then(Value::as_array)
                .context("paper order has no fills")?
            {
                let price = decimal_value(fill.get("price").context("paper fill has no price")?)?;
                let quantity =
                    decimal_value(fill.get("quantity").context("paper fill has no quantity")?)?;
                ledger.record_fill(venue, symbol, side, price, quantity);
            }
        }
    }
    Ok(())
}

fn load_paper_treasury(path: &Path, seed: &Treasury) -> Result<Treasury> {
    if env::var("ARB_PAPER_RESET").ok().as_deref() == Some("1") || !path.exists() {
        append_jsonl_durable(
            path,
            &json!({
                "paper_inventory_reset": true,
                "paper_inventory_after": seed,
                "timestamp_ms": Utc::now().timestamp_millis()
            }),
        )?;
        return Ok(seed.clone());
    }

    let file = File::open(path).with_context(|| format!("open paper order journal {}", path.display()))?;
    let mut reader = BufReader::new(file);
    let mut bytes = Vec::new();
    let mut latest: Option<Treasury> = None;
    loop {
        bytes.clear();
        if reader.read_until(b'\n', &mut bytes)? == 0 {
            break;
        }
        if bytes.last() != Some(&b'\n') {
            break;
        }
        let line = std::str::from_utf8(&bytes).context("paper order journal is not UTF-8")?;
        if line.trim().is_empty() {
            continue;
        }
        let record: Value = serde_json::from_str(line).context("decode paper order journal record")?;
        if let Some(snapshot) = record.get("paper_inventory_after") {
            latest = Some(
                serde_json::from_value(snapshot.clone())
                    .context("decode paper inventory snapshot")?,
            );
        }
    }
    Ok(latest.unwrap_or_else(|| seed.clone()))
}

fn load_trade_control(path: &Path) -> TradeControl {
    TradeControl::load(path)
}

fn launch_opportunity_monitor(
    journal_path: PathBuf,
    mut journal_updates: watch::Receiver<u64>,
    assets: AssetRegistry,
    fees: FeeRegistry,
    rules: BTreeMap<(String, String), MarketRules>,
    treasury: Arc<RwLock<Treasury>>,
    inventory_valid_until_ms: Option<i64>,
    control: TradeControl,
    risk_config: RiskConfig,
    opportunity_path: PathBuf,
    research_path: PathBuf,
    cycle_path: PathBuf,
    multi_venue_path: PathBuf,
    transfer_routes: Vec<TransferRoute>,
    order_path: PathBuf,
    blocked_markets: Arc<RwLock<BTreeSet<(String, String)>>>,
) -> Result<tokio::task::JoinHandle<()>> {
    let mut tail = JsonlTail::open_from_end(&journal_path)?;
    let handle = tokio::spawn(async move {
        let mut books = BookStore::default();
        let mut tracker = OpportunityTracker::default();
        let mut research_tracker = OpportunityTracker::default();
        let mut cycle_tracker = OpportunityTracker::default();
        let mut multi_tracker = OpportunityTracker::default();
        let mut order_ledger = OrderLedger::default();
        let mut paper_liquidity = PaperLiquidityLedger::default();
        let mut paper_recovery_ok = true;
        if control.mode == ExecutionMode::Paper {
            if let Err(error) = load_paper_order_ids(&order_path, &mut order_ledger) {
                eprintln!("Paper order recovery failed; paper execution disabled: {error}");
                paper_recovery_ok = false;
            }
            if let Err(error) = load_paper_liquidity(&order_path, &mut paper_liquidity) {
                eprintln!("Paper liquidity recovery failed; paper execution disabled: {error}");
                paper_recovery_ok = false;
            }
        }
        // Paper balances are isolated from live inventory and resume from the
        // latest snapshot recorded with a successful paper order.
        let seed_treasury = treasury.read().map(|value| value.clone()).unwrap_or_default();
        let mut paper_treasury = if control.mode != ExecutionMode::Paper || !paper_recovery_ok {
            if control.mode == ExecutionMode::Paper {
                Treasury::default()
            } else {
                seed_treasury
            }
        } else {
            match load_paper_treasury(&order_path, &seed_treasury) {
                Ok(value) => value,
                Err(error) => {
                    eprintln!("Paper inventory recovery failed; paper execution disabled: {error}");
                    paper_recovery_ok = false;
                    Treasury::default()
                }
            }
        };
        loop {
            if journal_updates.changed().await.is_err() {
                break;
            }
            let records = match tail.read_new::<JournalEvent>() {
                Ok(records) => records,
                Err(error) => {
                    eprintln!("Opportunity monitor journal read failed: {error}");
                    continue;
                }
            };
            let mut pending_books: BTreeMap<MarketKey, Book> = BTreeMap::new();
            for record in records {
                let received_at_ms = record.received_ts_ms;
                let event: MarketEvent = match serde_json::from_value(record.payload) {
                    Ok(event) => event,
                    Err(error) => {
                        eprintln!(
                            "Opportunity monitor rejected journal event {}: {error}",
                            record.event_id
                        );
                        continue;
                    }
                };
                match event {
                    MarketEvent::Snapshot {
                        book,
                        exchange_ts_ms,
                        complete,
                        checksum_valid,
                        ..
                    } => {
                        let venue = book.market.venue.clone();
                        if let Err(error) =
                            books.snapshot(book.clone(), exchange_ts_ms, complete, checksum_valid)
                        {
                            books.mark_venue(&venue, BookHealth::Recovering);
                            eprintln!(
                                "Monitor rejected snapshot {venue} {}: {error}",
                                book.market.native_symbol
                            );
                            continue;
                        }
                        if let Some(current) = books.get(&book.market).cloned() {
                            pending_books.insert(current.market.clone(), current);
                        }
                    }
                    MarketEvent::Delta {
                        market,
                        exchange_ts_ms,
                        received_at_ms: _,
                        sequence,
                        previous_sequence,
                        bids,
                        asks,
                        checksum_valid,
                        ..
                    } => {
                        if let Err(error) = books.delta(
                            &market,
                            received_at_ms,
                            exchange_ts_ms,
                            sequence,
                            previous_sequence,
                            &bids,
                            &asks,
                            checksum_valid,
                        ) {
                            books.mark_venue(&market.venue, BookHealth::Recovering);
                            eprintln!(
                                "Monitor book resync required {} {}: {error}",
                                market.venue, market.native_symbol
                            );
                            continue;
                        }
                        if let Some(book) = books.get(&market).cloned() {
                            pending_books.insert(book.market.clone(), book);
                        }
                    }
                    MarketEvent::Fault {
                        venue,
                        category,
                        detail,
                        ..
                    } => {
                        books.mark_venue(&venue, BookHealth::Degraded);
                        eprintln!("Monitor venue fault {venue} [{category}]: {detail}");
                    }
                    MarketEvent::MarketFault { market, category, detail, .. } => {
                        books.mark_market(&market, BookHealth::Recovering);
                        eprintln!("Monitor market fault {} {} [{category}]: {detail}", market.venue, market.native_symbol);
                    }
                    MarketEvent::Heartbeat { .. } | MarketEvent::PollMetric { .. } => {}
                }
            }
            // Execution-side books are short-lived; do not retain every market
            // ever seen in the full discovery stream.
            let book_retention_ms = risk_config.max_book_age_ms.max(2_000).saturating_mul(3);
            books.prune_stale(Utc::now().timestamp_millis(), book_retention_ms);
            if !pending_books.is_empty() {
                let inventory_stale = inventory_valid_until_ms
                    .is_some_and(|until| Utc::now().timestamp_millis() > until);
                let mut treasury_snapshot = if inventory_stale {
                    Treasury::default()
                } else if control.mode == ExecutionMode::Paper {
                    paper_treasury.clone()
                } else {
                    treasury.read().map(|value| value.clone()).unwrap_or_default()
                };
                let mut scanned_pairs = BTreeSet::new();
                let mut scanned_venues = BTreeSet::new();
                let mut transfer_scanned = false;
                for book in pending_books.values() {
                    let pair = assets
                        .canonical_crypto(&book.market.venue, &book.market.base)
                        .zip(assets.canonical_crypto(&book.market.venue, &book.market.quote))
                        .map(|(base, quote)| (base.to_string(), quote.to_string()));
                    let scan_pair = pair.is_some_and(|key| scanned_pairs.insert(key));
                    let scan_venue = scanned_venues.insert(book.market.venue.clone());
                    let scan_transfer = !transfer_scanned;
                    transfer_scanned = true;
                    if let Err(error) = append_direct_opportunities(
                        book,
                        &books,
                        &assets,
                        &fees,
                        &rules,
                        &mut treasury_snapshot,
                        &mut tracker,
                        &mut research_tracker,
                        &mut cycle_tracker,
                        &mut multi_tracker,
                        &control,
                        &risk_config,
                        &mut order_ledger,
                        paper_recovery_ok,
                        &mut paper_liquidity,
                        &opportunity_path,
                        &research_path,
                        &cycle_path,
                        &order_path,
                        &multi_venue_path,
                        &transfer_routes,
                        &blocked_markets,
                        Utc::now().timestamp_millis(),
                        scan_pair,
                        scan_venue,
                        scan_transfer,
                    ) {
                        eprintln!("Opportunity scan error: {error}");
                    }
                }
                if control.mode == ExecutionMode::Paper && !inventory_stale {
                    paper_treasury = treasury_snapshot;
                }
            }
            let now_ms = Utc::now().timestamp_millis();
            for closed in
                cycle_tracker.expire(now_ms, risk_config.max_book_age_ms.saturating_mul(3))
            {
                if let Err(error) = append_jsonl::<OpportunityEvent>(&cycle_path, &closed) {
                    eprintln!("Cycle opportunity expiry write failed: {error}");
                }
            }
            for closed in
                research_tracker.expire(now_ms, risk_config.max_book_age_ms.saturating_mul(3))
            {
                if let Err(error) = append_jsonl::<OpportunityEvent>(&research_path, &closed) {
                    eprintln!("Research opportunity expiry write failed: {error}");
                }
            }
            for closed in
                multi_tracker.expire(now_ms, risk_config.max_book_age_ms.saturating_mul(3))
            {
                if let Err(error) = append_jsonl::<OpportunityEvent>(&multi_venue_path, &closed) {
                    eprintln!("Multi-venue opportunity expiry write failed: {error}");
                }
            }
            for closed in tracker.expire(now_ms, risk_config.max_book_age_ms.saturating_mul(3)) {
                if let Err(error) = append_jsonl::<OpportunityEvent>(&opportunity_path, &closed) {
                    eprintln!("Opportunity expiry write failed: {error}");
                }
            }
        }
    });
    Ok(handle)
}

fn launch_ripple_monitor(
    mut journal_updates: watch::Receiver<u64>,
    journal_path: PathBuf,
    assets: AssetRegistry,
    fees: FeeRegistry,
    shock_path: PathBuf,
    response_path: PathBuf,
) -> Result<tokio::task::JoinHandle<()>> {
    let mut tail = JsonlTail::open_from_end(&journal_path)?;
    let handle = tokio::spawn(async move {
        let mut books = BookStore::default();
        let mut detector = RippleEngine::default();
        let mut study = RippleStudy::default();
        loop {
            if journal_updates.changed().await.is_err() {
                break;
            }
            let records = match tail.read_new::<JournalEvent>() {
                Ok(records) => records,
                Err(error) => {
                    eprintln!("Ripple monitor journal read failed: {error}");
                    continue;
                }
            };
            for record in records {
                let received_at_ms = record.received_ts_ms;
                let event: MarketEvent = match serde_json::from_value(record.payload) {
                    Ok(event) => event,
                    Err(error) => {
                        eprintln!(
                            "Ripple monitor rejected journal event {}: {error}",
                            record.event_id
                        );
                        continue;
                    }
                };
                match event {
                    MarketEvent::Snapshot {
                        book,
                        exchange_ts_ms,
                        complete,
                        checksum_valid,
                        ..
                    } => {
                        if books
                            .snapshot(book.clone(), exchange_ts_ms, complete, checksum_valid)
                            .is_ok()
                        {
                            if let Err(error) = process_ripple(
                                &book,
                                &assets,
                                &fees,
                                &mut detector,
                                &mut study,
                                &shock_path,
                                &response_path,
                                received_at_ms,
                            ) {
                                eprintln!("Ripple monitor processing error: {error}");
                            }
                        }
                    }
                    MarketEvent::Delta {
                        market,
                        exchange_ts_ms,
                        sequence,
                        previous_sequence,
                        bids,
                        asks,
                        checksum_valid,
                        ..
                    } => {
                        if books
                            .delta(
                                &market,
                                received_at_ms,
                                exchange_ts_ms,
                                sequence,
                                previous_sequence,
                                &bids,
                                &asks,
                                checksum_valid,
                            )
                            .is_ok()
                        {
                            if let Some(book) = books.get(&market).cloned() {
                                if let Err(error) = process_ripple(
                                    &book,
                                    &assets,
                                    &fees,
                                    &mut detector,
                                    &mut study,
                                    &shock_path,
                                    &response_path,
                                    received_at_ms,
                                ) {
                                    eprintln!("Ripple monitor processing error: {error}");
                                }
                            }
                        }
                    }
                    MarketEvent::Fault { venue, .. } => {
                        books.mark_venue(&venue, BookHealth::Degraded)
                    }
                    MarketEvent::MarketFault { market, .. } => {
                        books.mark_market(&market, BookHealth::Recovering)
                    }
                    MarketEvent::Heartbeat { .. } | MarketEvent::PollMetric { .. } => {}
                }
            }
        }
    });
    Ok(handle)
}

fn populate_expected_fill_fee(
    fill: &mut ObservedFill,
    fees: &FeeRegistry,
    markets: &MarketRegistry,
) {
    if fill.expected_fee.is_some() {
        return;
    }
    let venue = venue_id(&fill.venue);
    let Some(market) = markets.get(&venue, &fill.market) else {
        return;
    };
    // Reconciliation is account-aware even though route scanning still uses
    // venue defaults until the treasury and route graph are account-isolated.
    // Volume-tier schedules fail closed here until rolling account volume is supplied.
    let policy = if fill.liquidity.eq_ignore_ascii_case("taker") {
        fees.resolve_taker_research_for_account(
            &venue, &fill.account, &fill.market, fill.received_at_ms, None, None,
        )
    } else if fill.liquidity.eq_ignore_ascii_case("maker") {
        fees.resolve_maker_research_for_account(
            &venue, &fill.account, &fill.market, fill.received_at_ms, None,
        )
    } else {
        None
    };
    let Some(policy) = policy else {
        return;
    };
    let side = fill.side.to_ascii_lowercase();
    let quantity = fill.quantity;
    let quote_notional = quantity * fill.price;
    if quantity <= Decimal::ZERO || fill.price <= Decimal::ZERO {
        return;
    }

    let fee_currency = policy.fee_currency.to_ascii_lowercase();
    let (fee_basis, currency) = if fee_currency == "input" || fee_currency == "spent" {
        if side == "buy" {
            (quote_notional, market.quote.clone())
        } else if side == "sell" {
            (quantity, market.base.clone())
        } else {
            return;
        }
    } else if fee_currency == "output" || fee_currency == "received" {
        if side == "buy" {
            (quantity, market.base.clone())
        } else if side == "sell" {
            (quote_notional, market.quote.clone())
        } else {
            return;
        }
    } else if fee_currency == "base" || fee_currency == market.base.to_ascii_lowercase() {
        (quantity, market.base.clone())
    } else if fee_currency == "quote" || fee_currency == market.quote.to_ascii_lowercase() {
        (quote_notional, market.quote.clone())
    } else if fee_currency.starts_with("third")
        || policy
            .third_token
            .as_deref()
            .is_some_and(|t| t.eq_ignore_ascii_case(&policy.fee_currency))
    {
        let Some(token) = policy.third_token.clone() else {
            return;
        };
        let Some(token_per_quote) = policy.third_token_per_quote else {
            return;
        };
        (quote_notional * token_per_quote, token)
    } else {
        return;
    };

    let mut expected = fee_basis * policy.rate;
    if let Some(increment) = policy.rounding_increment.filter(|v| *v > Decimal::ZERO) {
        expected = if expected >= Decimal::ZERO {
            (expected / increment).ceil() * increment
        } else {
            (expected / increment).trunc() * increment
        };
    }
    if expected > Decimal::ZERO {
        if let Some(minimum) = policy.minimum_fee.filter(|v| *v > Decimal::ZERO) {
            expected = expected.max(minimum);
        }
    }
    fill.expected_fee = Some(expected);
    fill.expected_fee_currency = Some(currency);
    fill.expected_fee_confidence = Some(policy.confidence);
}

fn apply_circuit_resets(
    resets: Vec<CircuitResetEvent>,
    feedback: &mut arb14_exchange_sweep::engine::reconcile::CostFeedbackEngine,
    blocked_markets: &Arc<RwLock<BTreeSet<(String, String)>>>,
    audit_path: &Path,
) -> Result<()> {
    for reset in resets {
        let key = (
            reset.venue.to_ascii_lowercase(),
            reset.market.to_ascii_uppercase(),
        );
        let cleared = feedback.reset(&reset).map_err(anyhow::Error::msg)?;
        if cleared && !feedback.is_venue_market_blocked(&reset.venue, &reset.market) {
            if let Ok(mut blocked) = blocked_markets.write() {
                blocked.remove(&key);
            }
        }
        append_jsonl(audit_path, &json!({"reset": reset, "cleared": cleared}))?;
    }
    Ok(())
}

fn process_observed_fills(
    fills: Vec<ObservedFill>,
    ledger: &mut FillLedger,
    feedback: &mut arb14_exchange_sweep::engine::reconcile::CostFeedbackEngine,
    fees: &FeeRegistry,
    markets: &MarketRegistry,
    output_path: &Path,
    feedback_path: &Path,
    blocked_markets: &Arc<RwLock<BTreeSet<(String, String)>>>,
    inventory: &mut InventoryDeltaLedger,
    movements: &mut Vec<InventoryMovement>,
    inventory_movements_path: &Path,
    inventory_snapshot_path: &Path,
) -> Result<()> {
    for mut fill in fills {
        populate_expected_fill_fee(&mut fill, fees, markets);
        if ledger.has_seen(&fill) {
            continue;
        }

        // Inventory movement is applied before the fill is marked reconciled.
        // On restart the projection is rebuilt from fills.jsonl, so an
        // interrupted write cannot permanently lose or double-apply a fill.
        if let Some(market) = markets.get(&venue_id(&fill.venue), &fill.market) {
            let movement = inventory
                .apply_fill(
                    &fill.venue,
                    &fill.account,
                    &fill.trade_id,
                    &fill.market,
                    &fill.side,
                    &market.base,
                    &market.quote,
                    fill.quantity,
                    fill.price,
                    fill.actual_fee,
                    &fill.actual_fee_currency,
                    fill.received_at_ms,
                )
                .map_err(anyhow::Error::msg)?;
            append_jsonl(inventory_movements_path, &movement)?;
            movements.push(movement);
            fs::write(
                inventory_snapshot_path,
                serde_json::to_vec_pretty(inventory)?,
            )?;
        } else {
            eprintln!("INVENTORY WARNING: no market metadata for {} {}; fill {} not applied to inventory deltas",
                fill.venue, fill.market, fill.trade_id);
        }

        if let Some(variance) = ledger.ingest(&fill) {
            append_jsonl(output_path, &variance)?;
            let event = feedback.observe(&fill, &variance);
            if event.circuit_open {
                if let Ok(mut blocked) = blocked_markets.write() {
                    blocked.insert((
                        event.venue.to_ascii_lowercase(),
                        event.market.to_ascii_uppercase(),
                    ));
                }
                eprintln!(
                    "COST CIRCUIT BREAKER: {} {} {} trade {}: {}",
                    event.venue,
                    event.account,
                    event.market,
                    event.trade_id,
                    event
                        .reason
                        .as_deref()
                        .unwrap_or("fee or slippage variance")
                );
            }
            append_jsonl(feedback_path, &event)?;
        }
    }
    Ok(())
}

fn launch_fill_reconciler(
    input_path: PathBuf,
    output_path: PathBuf,
    feedback_path: PathBuf,
    fees: FeeRegistry,
    markets: MarketRegistry,
    blocked_markets: Arc<RwLock<BTreeSet<(String, String)>>>,
    shared_treasury: Arc<RwLock<Treasury>>,
    account_baselines: Option<Vec<AccountBalanceBaseline>>,
    max_inventory_age_ms: i64,
) -> Result<tokio::task::JoinHandle<()>> {
    if let Some(parent) = input_path.parent() {
        fs::create_dir_all(parent)?;
    }
    OpenOptions::new()
        .create(true)
        .append(true)
        .open(&input_path)?;
    if let Some(parent) = output_path.parent() {
        fs::create_dir_all(parent)?;
    }
    // Derived reports are rebuilt from immutable fill history at startup.
    File::create(&output_path)?;
    if let Some(parent) = feedback_path.parent() {
        fs::create_dir_all(parent)?;
    }
    File::create(&feedback_path)?;

    let inventory_movements_path = feedback_path.with_file_name("inventory_movements.jsonl");
    let inventory_snapshot_path = feedback_path.with_file_name("inventory_deltas.json");
    // This is a rebuildable projection of the immutable fill history.
    File::create(&inventory_movements_path)?;
    let reset_path = feedback_path.with_file_name("circuit_breaker_resets.jsonl");
    let reset_audit_path = feedback_path.with_file_name("circuit_breaker_reset_audit.jsonl");
    OpenOptions::new()
        .create(true)
        .append(true)
        .open(&reset_path)?;
    let mut reset_tail = JsonlTail::open(&reset_path)?;
    let mut tail = JsonlTail::open(&input_path)?;
    let mut ledger = FillLedger::default();
    let mut feedback = arb14_exchange_sweep::engine::reconcile::CostFeedbackEngine::default();
    let mut inventory = InventoryDeltaLedger::default();
    let mut movements = Vec::<InventoryMovement>::new();

    // Complete historical replay synchronously before the opportunity scanner
    // starts. This prevents a brief startup window in which known-bad markets
    // could still be ranked or paper-traded.
    let historical_fills = tail.read_new::<ObservedFill>()?;
    process_observed_fills(
        historical_fills,
        &mut ledger,
        &mut feedback,
        &fees,
        &markets,
        &output_path,
        &feedback_path,
        &blocked_markets,
        &mut inventory,
        &mut movements,
        &inventory_movements_path,
        &inventory_snapshot_path,
    )?;
    if let Some(ref baselines) = account_baselines {
        publish_account_treasury(
            baselines,
            &movements,
            max_inventory_age_ms,
            &shared_treasury,
        )?;
    }
    let historical_resets = reset_tail.read_new::<CircuitResetEvent>()?;
    apply_circuit_resets(
        historical_resets,
        &mut feedback,
        &blocked_markets,
        &reset_audit_path,
    )?;

    let handle = tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_millis(500));
        loop {
            interval.tick().await;
            match reset_tail.read_new::<CircuitResetEvent>() {
                Ok(resets) => {
                    if let Err(error) = apply_circuit_resets(
                        resets,
                        &mut feedback,
                        &blocked_markets,
                        &reset_audit_path,
                    ) {
                        eprintln!("Circuit-breaker reset rejected: {error}");
                    }
                }
                Err(error) => eprintln!("Circuit-breaker reset journal read failed: {error}"),
            }
            match tail.read_new::<ObservedFill>() {
                Ok(fills) => {
                    let has_new_fills = !fills.is_empty();
                    if let Err(error) = process_observed_fills(
                        fills,
                        &mut ledger,
                        &mut feedback,
                        &fees,
                        &markets,
                        &output_path,
                        &feedback_path,
                        &blocked_markets,
                        &mut inventory,
                        &mut movements,
                        &inventory_movements_path,
                        &inventory_snapshot_path,
                    ) {
                        eprintln!("Trade-history reconciliation failed: {error}");
                    } else if has_new_fills {
                        if let Some(ref baselines) = account_baselines {
                            if let Err(error) = publish_account_treasury(
                                baselines,
                                &movements,
                                max_inventory_age_ms,
                                &shared_treasury,
                            ) {
                                if let Ok(mut current) = shared_treasury.write() {
                                    *current = Treasury::default();
                                }
                                eprintln!("WORKING INVENTORY DISABLED: {error}");
                            }
                        }
                    }
                }
                Err(error) => eprintln!("Trade-history monitor read failed: {error}"),
            }
        }
    });
    Ok(handle)
}

fn fee_token_balance(fees: &FeeRegistry, treasury: &Treasury, venue: &str) -> Option<Decimal> {
    let token = fees.venues.get(venue).and_then(|record| {
        record.third_token.clone().or_else(|| {
            record
                .fee_currency
                .strip_prefix("third:")
                .map(str::to_owned)
        })
    })?;
    Some(treasury.available(venue, &token))
}

fn depth_research_treasury(books: &[Book], fraction: Decimal, now_ms: i64) -> Treasury {
    let mut treasury = Treasury::default();
    for book in books {
        let quote_capacity = book
            .asks
            .iter()
            .map(|level| level.price * level.amount)
            .sum::<Decimal>()
            * fraction;
        let base_capacity = book.bids.iter().map(|level| level.amount).sum::<Decimal>() * fraction;
        for (asset, amount) in [
            (&book.market.quote, quote_capacity),
            (&book.market.base, base_capacity),
        ] {
            if amount <= Decimal::ZERO {
                continue;
            }
            let key = format!("{}|{}", book.market.venue, asset);
            let balance = treasury.balances.entry(key).or_insert(Balance {
                total: Decimal::ZERO,
                available: Decimal::ZERO,
                reserved: Decimal::ZERO,
                in_flight: Decimal::ZERO,
                updated_at_ms: now_ms,
            });
            // Multiple native symbols can alias the same pair. Use the largest
            // visible capacity rather than double-counting duplicate books.
            if amount > balance.available {
                balance.total = amount;
                balance.available = amount;
                balance.updated_at_ms = now_ms;
            }
        }
    }
    treasury
}

/// Maintain a tiny per-asset-pair best-candidate cache and print a throttled
/// one-line status. This is deliberately outside the feed ingestion path.
fn update_and_print_best(
    opportunity: Option<DirectOpportunity>,
    base: &str,
    quote: &str,
    now_ms: i64,
    max_age_ms: i64,
) {
    let cache = DIRECT_BEST.get_or_init(|| Mutex::new(BTreeMap::new()));
    if let Ok(mut cache) = cache.lock() {
        cache.insert((base.to_owned(), quote.to_owned()), (now_ms, opportunity));
        cache.retain(|_, (seen, _)| now_ms.saturating_sub(*seen) <= max_age_ms.saturating_mul(3));
    } else {
        return;
    }

    let previous = LAST_STATUS_PRINT_MS.load(Ordering::Relaxed);
    if now_ms.saturating_sub(previous as i64) < 1_000
        || LAST_STATUS_PRINT_MS
            .compare_exchange(
                previous,
                now_ms.max(0) as u64,
                Ordering::Relaxed,
                Ordering::Relaxed,
            )
            .is_err()
    {
        return;
    }

    let best = cache.lock().ok().and_then(|cache| {
        cache
            .values()
            .filter_map(|(_, candidate)| candidate.as_ref())
            .max_by(|a, b| a.net_return_pct.cmp(&b.net_return_pct))
            .cloned()
    });
    match best {
        Some(best) => {
            let rebalance_status = if best.route_cost.rebalance_cost_complete {
                "rebalance priced"
            } else {
                "rebalance unpriced"
            };
            print!(
                "\r\x1b[2KBEST TRADE NET ({}) : {} {} | BUY {} ({}) -> SELL {} ({}) | size {} | profit {} {} | +{}%",
                rebalance_status, best.base, best.quote, best.buy_venue, best.buy.symbol,
                best.sell_venue, best.sell.symbol, best.base_quantity, best.profit,
                best.quote, best.net_return_pct
            );
        }
        None => print!("\r\x1b[2KNo currently viable direct arbitrage opportunity (waiting for fresh, verified books and fee/inventory coverage)."),
    }
    let _ = std::io::stdout().flush();
}

fn append_direct_opportunities(
    changed: &Book,
    store: &BookStore,
    assets: &AssetRegistry,
    fees: &FeeRegistry,
    rules: &BTreeMap<(String, String), MarketRules>,
    treasury: &mut Treasury,
    tracker: &mut OpportunityTracker,
    research_tracker: &mut OpportunityTracker,
    cycle_tracker: &mut OpportunityTracker,
    multi_tracker: &mut OpportunityTracker,
    control: &TradeControl,
    risk_config: &RiskConfig,
    order_ledger: &mut OrderLedger,
    paper_recovery_ok: bool,
    paper_liquidity: &mut PaperLiquidityLedger,
    out_path: &Path,
    research_path: &Path,
    cycle_path: &Path,
    order_path: &Path,
    multi_venue_path: &Path,
    transfer_routes: &[TransferRoute],
    blocked_markets: &Arc<RwLock<BTreeSet<(String, String)>>>,
    now_ms: i64,
    run_direct_scan: bool,
    scan_cycles: bool,
    scan_transfers: bool,
) -> Result<()> {
    let base_id = assets
        .canonical_crypto(&changed.market.venue, &changed.market.base)
        .map(str::to_owned);
    let quote_id = assets
        .canonical_crypto(&changed.market.venue, &changed.market.quote)
        .map(str::to_owned);
    let blocked = blocked_markets
        .read()
        .map(|set| set.clone())
        .unwrap_or_default();
    // A fee fault blocks that venue/market conservatively across accounts until
    // an explicit operator reset is implemented.
    let all: Vec<Book> = store
        .all()
        .into_iter()
        .filter(|book| {
            !blocked.contains(&(
                book.market.venue.to_ascii_lowercase(),
                book.market.native_symbol.to_ascii_uppercase(),
            ))
        })
        .collect();

    // Cross-exchange comparisons require verified canonical identities. Same-venue
    // cycles below may still be analysed using exchange-local asset codes.
    if run_direct_scan {
        if let (Some(base_id), Some(quote_id)) = (base_id, quote_id) {
            // Only compare books whose base and quote have verified canonical identities.
            // This prevents a coincidentally matching ticker from being treated as one asset.
            let mut relevant = books_for_pair(&all, assets, &base_id, &quote_id);
            if control.mode == ExecutionMode::Paper && paper_recovery_ok {
                for book in &mut relevant {
                    paper_liquidity.apply_book(book);
                }
            }

            let mut policies: BTreeMap<(String, String), FeePolicy> = BTreeMap::new();
            for b in &relevant {
                let token_balance = fee_token_balance(fees, treasury, &b.market.venue);
                if let Some(policy) = fees.resolve_taker_research(
                    &b.market.venue,
                    &b.market.native_symbol,
                    now_ms,
                    token_balance,
                ) {
                    policies.insert(
                        (b.market.venue.clone(), b.market.native_symbol.clone()),
                        policy,
                    );
                }
            }

            if !policies.is_empty() {
                let mut pair_candidates = scan_pair_direct_candidates(
                    &relevant,
                    &policies,
                    rules,
                    assets,
                    transfer_routes,
                    treasury,
                    risk_config.max_book_age_ms,
                    now_ms,
                );
                // Keep a bounded size ladder for every directed venue pair.
                // A global top-N would discard weaker edges that may complete a cycle.
                let mut retained_by_venue_pair: BTreeMap<(String, String), usize> = BTreeMap::new();
                pair_candidates.retain(|candidate| {
                    let count = retained_by_venue_pair
                        .entry((candidate.buy_venue.clone(), candidate.sell_venue.clone()))
                        .or_insert(0);
                    if *count >= 5 {
                        false
                    } else {
                        *count += 1;
                        true
                    }
                });
                let opportunities: Vec<DirectOpportunity> = pair_candidates
                    .iter()
                    .filter(|candidate| {
                        !candidate.route_cost.rebalance_cost_complete
                            || candidate.net_return_pct >= risk_config.min_net_return_pct
                    })
                    .cloned()
                    .collect();
                let candidate_cache = DIRECT_PAIR_CANDIDATES.get_or_init(|| Mutex::new(BTreeMap::new()));
                if let Ok(mut cache) = candidate_cache.lock() {
                    cache.insert((base_id.clone(), quote_id.clone()), (now_ms, pair_candidates));
                    cache.retain(|_, (updated, _)| {
                        now_ms.saturating_sub(*updated)
                            <= risk_config.max_book_age_ms.saturating_mul(3)
                    });
                    while cache.len() > 64 {
                        let oldest = cache.iter()
                            .min_by_key(|(_, (updated, _))| *updated)
                            .map(|(key, _)| (*key).clone());
                        if let Some(key) = oldest {
                            cache.remove(&key);
                        } else {
                            break;
                        }
                    }
                    let all_candidates: Vec<DirectOpportunity> = cache
                        .values()
                        .flat_map(|(_, candidates)| candidates.iter().cloned())
                        .collect();
                    let linked = find_linked_inventory_routes(
                        &all_candidates,
                        5,
                        risk_config.min_net_return_pct,
                    );
                    for route in linked.into_iter().take(20) {
                        let signature = route.steps.iter()
                            .map(|step| {
                                let leg = &step.opportunity;
                                format!("{}:{}:{}>{}:{}", leg.base, leg.buy_venue, leg.sell_venue, leg.quote, leg.quote_cost)
                            })
                            .collect::<Vec<_>>()
                            .join("|");
                        let id = format!("inventory-cycle:{}:{}:{}", route.start_venue, route.quote_asset, signature);
                        if let Some(event) = multi_tracker.observe(id, route.net_return_pct, now_ms) {
                            append_jsonl(
                                multi_venue_path,
                                &json!({"event": event, "route_type": "prepositioned_inventory", "route": route}),
                            )?;
                        }
                    }
                }
                let pair_best = opportunities
                    .iter()
                    .find(|candidate| candidate.net_return_pct >= risk_config.min_net_return_pct)
                    .cloned();
                update_and_print_best(
                    pair_best,
                    &base_id,
                    &quote_id,
                    now_ms,
                    risk_config.max_book_age_ms,
                );
                let paper_selection = if control.mode == ExecutionMode::Paper
                    && paper_recovery_ok
                    && !control.stop_new_trades
                {
                    let policy = AllocationPolicy {
                        full_allocation_return_pct: decimal_env(
                            "ARB_ALLOCATION_FULL_RETURN_PCT",
                            "1.0",
                        ),
                        min_pool_fraction: decimal_env(
                            "ARB_ALLOCATION_MIN_POOL_FRACTION",
                            "0.01",
                        ),
                        max_pool_fraction: decimal_env(
                            "ARB_ALLOCATION_MAX_POOL_FRACTION",
                            "0.50",
                        ),
                    };
                    let eligible_indices: Vec<usize> = opportunities
                        .iter()
                        .enumerate()
                        .filter_map(|(index, candidate)| {
                            candidate.route_cost.rebalance_cost_complete.then_some(index)
                        })
                        .collect();
                    let eligible: Vec<DirectOpportunity> = eligible_indices
                        .iter()
                        .map(|index| opportunities[*index].clone())
                        .collect();
                    let selected = select_paper_candidates(
                        &eligible,
                        treasury,
                        assets,
                        risk_config.min_net_return_pct,
                        &policy,
                    );
                    eligible_indices
                        .into_iter()
                        .enumerate()
                        .filter_map(|(eligible_index, original_index)| {
                            selected.contains(&eligible_index).then_some(original_index)
                        })
                        .collect()
                } else {
                    BTreeSet::new()
                };

                for (opportunity_index, opportunity) in opportunities.into_iter().enumerate() {
                    let id = format!(
                        "{}|{}|{}|{}",
                        opportunity.base,
                        opportunity.quote,
                        opportunity.buy_venue,
                        opportunity.sell_venue
                    );
                    if let Some(event) = tracker.observe(id, opportunity.net_return_pct, now_ms) {
                        append_jsonl(
                            out_path,
                            &json!({"event": event, "opportunity": opportunity}),
                        )?;
                    }

                    // Estimated fees may rank research candidates, but paper execution
                    // requires verified rates and fee currencies on both venues.
                    let buy_fee_verified = policies
                        .get(&(
                            opportunity.buy_venue.clone(),
                            opportunity.buy.symbol.clone(),
                        ))
                        .is_some_and(|policy| policy.verified);
                    let sell_fee_verified = policies
                        .get(&(
                            opportunity.sell_venue.clone(),
                            opportunity.sell.symbol.clone(),
                        ))
                        .is_some_and(|policy| policy.verified);
                    if control.mode == ExecutionMode::Paper
                        && paper_recovery_ok
                        && !control.stop_new_trades
                        && paper_selection.contains(&opportunity_index)
                        && opportunity.route_cost.rebalance_cost_complete
                    {
                        if let (Some(buy_book), Some(sell_book)) = (
                            relevant.iter().find(|b| {
                                b.market.venue == opportunity.buy_venue
                                    && b.market.native_symbol == opportunity.buy.symbol
                            }),
                            relevant.iter().find(|b| {
                                b.market.venue == opportunity.sell_venue
                                    && b.market.native_symbol == opportunity.sell.symbol
                            }),
                        ) {
                            let buy_gate = risk::assess(
                                &[buy_book],
                                treasury,
                                &opportunity.buy_venue,
                                &opportunity.buy.input_asset,
                                opportunity.buy.input_amount,
                                buy_fee_verified,
                                opportunity.net_return_pct,
                                opportunity.quote_cost,
                                risk_config,
                                now_ms,
                            );
                            let sell_gate = risk::assess(
                                &[sell_book],
                                treasury,
                                &opportunity.sell_venue,
                                &opportunity.sell.input_asset,
                                opportunity.sell.input_amount,
                                sell_fee_verified,
                                opportunity.net_return_pct,
                                opportunity.quote_cost,
                                risk_config,
                                now_ms,
                            );
                            if buy_gate.approved && sell_gate.approved {
                                let buy_id = format!(
                                    "paper-{}-{}-{:016x}-buy",
                                    opportunity.buy_venue,
                                    opportunity.buy.symbol,
                                    paper_book_fingerprint(buy_book)
                                );
                                let sell_id = format!(
                                    "paper-{}-{}-{:016x}-sell",
                                    opportunity.sell_venue,
                                    opportunity.sell.symbol,
                                    paper_book_fingerprint(sell_book)
                                );
                                // Do not count the same unchanged displayed depth twice.
                                if order_ledger.has_order_id(&buy_id)
                                    || order_ledger.has_order_id(&sell_id)
                                {
                                    continue;
                                }
                                // Simulate both legs against a private copy first. Neither
                                // inventory movement is committed unless both legs are fundable.
                                let mut next_treasury = treasury.clone();
                                match apply_pair(
                                    &mut next_treasury,
                                    &opportunity.buy,
                                    &opportunity.sell,
                                    now_ms,
                                ) {
                                    Ok(()) => {
                                        let buy = order_ledger.paper_order(
                                            buy_id,
                                            &opportunity.buy,
                                            &buy_gate,
                                            now_ms,
                                        );
                                        let sell = order_ledger.paper_order(
                                            sell_id,
                                            &opportunity.sell,
                                            &sell_gate,
                                            now_ms,
                                        );
                                        if let (Ok(buy), Ok(sell)) = (buy, sell) {
                                            // Persist the completed pair and its resulting
                                            // inventory before publishing that inventory in
                                            // memory. If the journal write fails, the running
                                            // treasury must not advance ahead of recoverable state.
                                            append_jsonl_durable(
                                                order_path,
                                                &json!({
                                                    "buy": buy,
                                                    "sell": sell,
                                                    "opportunity": opportunity,
                                                    "paper_inventory_after": next_treasury
                                                }),
                                            )?;
                                            paper_liquidity.record_conversion(&opportunity.buy);
                                            paper_liquidity.record_conversion(&opportunity.sell);
                                            *treasury = next_treasury;
                                        }
                                    }
                                    Err(error) => {
                                        append_jsonl(
                                            order_path,
                                            &json!({
                                                "paper_rejected": true,
                                                "reason": error,
                                                "opportunity": opportunity
                                            }),
                                        )?;
                                    }
                                }
                            }
                        }
                    }
                }

                // Research-only sizing assumes inventory is already pre-positioned on
                // both venues, but limits every leg to a fraction of observed depth.
                // These candidates are never sent to the paper-order ledger.
                let fractions = env::var("ARB_DEPTH_FRACTIONS")
                    .unwrap_or_else(|_| "0.01,0.05,0.10,0.25,0.50,1.00".into());
                for raw_fraction in fractions.split(',') {
                    let Ok(fraction) = Decimal::from_str(raw_fraction.trim()) else {
                        continue;
                    };
                    if fraction <= Decimal::ZERO || fraction > Decimal::ONE {
                        continue;
                    }
                    let research_treasury = depth_research_treasury(&relevant, fraction, now_ms);
                    for opportunity in scan_direct(
                        &relevant,
                        &policies,
                        rules,
                        assets,
                        &research_treasury,
                        risk_config.max_book_age_ms,
                        now_ms,
                        risk_config.min_net_return_pct,
                    ) {
                        let id = format!(
                            "{}|{}|{}|{}|depth:{}",
                            opportunity.base,
                            opportunity.quote,
                            opportunity.buy_venue,
                            opportunity.sell_venue,
                            fraction
                        );
                        if let Some(event) =
                            research_tracker.observe(id, opportunity.net_return_pct, now_ms)
                        {
                            append_jsonl(
                                research_path,
                                &json!({
                                    "event": event,
                                    "opportunity": opportunity,
                                    "inventory_assumption": "prepositioned_visible_depth_only",
                                    "depth_fraction": fraction,
                                }),
                            )?;
                        }
                    }
                }
            }
            for closed in
                research_tracker.expire(now_ms, risk_config.max_book_age_ms.saturating_mul(3))
            {
                append_jsonl::<OpportunityEvent>(research_path, &closed)?;
            }
        }
    }

    // Same-venue, depth-aware multi-leg cycles are available as a separate,
    // opt-in workload. It is intentionally isolated from the direct scanner so
    // graph expansion cannot delay market-data ingestion.
    if scan_cycles && env::var("ARB_ENABLE_CYCLE_SCAN").ok().as_deref() == Some("1") {
        let venue_books: Vec<Book> = all
            .iter()
            .filter(|b| {
                b.market.venue == changed.market.venue
                    && !assets.is_fiat(&b.market.venue, &b.market.base)
                    && !assets.is_fiat(&b.market.venue, &b.market.quote)
            })
            .cloned()
            .collect();
        let mut venue_fees = BTreeMap::new();
        for b in &venue_books {
            let token_balance = fee_token_balance(fees, treasury, &b.market.venue);
            if let Some(policy) = fees.resolve_taker_research(
                &b.market.venue,
                &b.market.native_symbol,
                now_ms,
                token_balance,
            ) {
                venue_fees.insert(
                    (b.market.venue.clone(), b.market.native_symbol.clone()),
                    policy,
                );
            }
        }
        if !venue_fees.is_empty() {
            for cycle in find_cycles(
                &venue_books,
                &venue_fees,
                rules,
                treasury,
                risk_config.max_book_age_ms,
                now_ms,
                5,
                Decimal::ONE,
                risk_config.min_net_return_pct,
            ) {
                let signature = cycle
                    .conversions
                    .iter()
                    .map(|conversion| {
                        format!(
                            "{}:{}:{:?}:{}>{}",
                            conversion.venue,
                            conversion.symbol,
                            conversion.side,
                            conversion.input_asset,
                            conversion.output_asset
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("|");
                let id = format!("{}|{}|{}", cycle.venue, cycle.start_asset, signature);
                if let Some(event) = cycle_tracker.observe(id, cycle.net_return_pct, now_ms) {
                    append_jsonl(cycle_path, &json!({"event": event, "route": cycle}))?;
                }
            }
        }
    }

    if scan_transfers
        && env::var("ARB_ENABLE_TRANSFER_SCAN").ok().as_deref() == Some("1")
        && !transfer_routes.is_empty()
    {
        let mut all_policies: BTreeMap<(String, String), FeePolicy> = BTreeMap::new();
        for book in &all {
            let token_balance = fee_token_balance(fees, treasury, &book.market.venue);
            if let Some(policy) = fees.resolve_taker_research(
                &book.market.venue,
                &book.market.native_symbol,
                now_ms,
                token_balance,
            ) {
                all_policies.insert(
                    (book.market.venue.clone(), book.market.native_symbol.clone()),
                    policy,
                );
            }
        }
        let routes = find_multi_venue_routes(
            &all,
            &all_policies,
            rules,
            assets,
            transfer_routes,
            treasury,
            risk_config.max_book_age_ms,
            now_ms,
            5,
            decimal_env("ARB_ROUTE_SEED", "1"),
            risk_config.min_net_return_pct,
        );
        for route in routes {
            let signature = route
                .steps
                .iter()
                .map(|step| match step {
                    arb14_exchange_sweep::engine::route::MultiVenueRouteStep::Trade {
                        venue,
                        market,
                        from_asset,
                        to_asset,
                        ..
                    } => format!("T:{venue}:{market}:{from_asset}>{to_asset}"),
                    arb14_exchange_sweep::engine::route::MultiVenueRouteStep::Transfer {
                        transfer,
                    } => format!(
                        "X:{}>{}:{}:{}",
                        transfer.source_venue,
                        transfer.destination_venue,
                        transfer.asset,
                        transfer.network
                    ),
                })
                .collect::<Vec<_>>()
                .join("|");
            let id = format!("{}|{}|{}", route.start_venue, route.start_asset, signature);
            if let Some(event) = multi_tracker.observe(id, route.net_return_pct, now_ms) {
                append_jsonl(multi_venue_path, &json!({"event": event, "route": route}))?;
            }
        }
        for closed in multi_tracker.expire(now_ms, risk_config.max_book_age_ms.saturating_mul(3)) {
            append_jsonl::<OpportunityEvent>(multi_venue_path, &closed)?;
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
    let base = assets
        .canonical_crypto(&book.market.venue, &book.market.base)
        .map(str::to_owned);
    let quote = assets
        .canonical_crypto(&book.market.venue, &book.market.quote)
        .map(str::to_owned);
    let cfg = arb14_exchange_sweep::engine::ripple::RippleConfig {
        shock_threshold_pct: decimal_env("ARB_SHOCK_THRESHOLD_PCT", "0.35"),
        max_book_age_ms: 2_000,
    };
    if let Some(shock) = detector.on_book(book, now_ms, &cfg) {
        append_jsonl(shock_path, &shock)?;
        // Per-market shocks are useful even before cross-exchange identity work
        // is complete. Cross-market propagation is stricter and requires both
        // asset identities to be verified.
        if let (Some(base), Some(quote)) = (base, quote) {
            let fee_rate = fees
                .resolve_taker_research(
                    &book.market.venue,
                    &book.market.native_symbol,
                    now_ms,
                    None,
                )
                .map(|p| p.rate);
            let responses: Vec<RippleResponse> =
                study.ingest(shock, &base, &quote, fee_rate, 60_000);
            for response in responses {
                append_jsonl(response_path, &response)?;
            }
        }
    }
    Ok(())
}

#[tokio::main]
async fn main() -> Result<()> {
    let root = PathBuf::from(env::var("ARB_DATA_DIR").unwrap_or_else(|_| ".".into()));
    // Initial setup can produce a selected market universe. Prefer it when
    // present; otherwise retain the full-catalogue compatibility path.
    let selected_market_path = root.join("data/setup/selected_markets.jsonl");
    let canonical_market_path = root.join("normalized_market_data/markets.jsonl");
    let legacy_market_path = root.join("normalized_market_data/market_eligibility.jsonl");
    let market_path = if selected_market_path.exists() {
        selected_market_path
    } else if canonical_market_path.exists() {
        canonical_market_path
    } else {
        legacy_market_path
    };
    // Keep the exchange-code inventory used for feed filtering separate from
    // the curated, identity-verified registry used for cross-venue comparisons.
    let feed_asset_path = root.join("normalized_market_data/exchange_asset_registry.jsonl");
    let generated_asset_path = root.join("normalized_market_data/verified_asset_registry.jsonl");
    let legacy_asset_path = root.join("asset_registry.jsonl");
    let asset_path = if generated_asset_path.exists() {
        generated_asset_path
    } else {
        legacy_asset_path
    };
    let fee_path = root.join("config/fees.json");
    let assessed_treasury_path = root.join("data/inventory/treasury.json");
    let treasury_path = if assessed_treasury_path.exists() {
        assessed_treasury_path
    } else {
        root.join("config/treasury.json")
    };
    let control_path = root.join("config/trade_control.json");

    let markets = MarketRegistry::load_jsonl(&market_path)
        .with_context(|| format!("market catalogue unavailable at {}; retain the existing normalized JSONL data beside the project", market_path.display()))?;
    let feed_assets = AssetRegistry::load_jsonl(&feed_asset_path).with_context(|| {
        format!(
            "exchange asset inventory unavailable at {}",
            feed_asset_path.display()
        )
    })?;
    let assets = if asset_path.exists() {
        AssetRegistry::load_jsonl(&asset_path).with_context(|| {
            format!(
                "curated identity registry invalid at {}",
                asset_path.display()
            )
        })?
    } else {
        eprintln!("WARNING: no curated asset_registry.jsonl found. Per-market monitoring continues, but cross-exchange identity joins and transfer routes remain disabled until mappings are reviewed.");
        AssetRegistry::default()
    };
    if assets.verified_crypto_count() == 0 {
        eprintln!("WARNING: no verified crypto asset identities are available. Cross-exchange arbitrage routes will be disabled until reviewed mappings or exact contract matches are generated.");
    }
    let fees = if fee_path.exists() {
        FeeRegistry::load(&fee_path)?
    } else {
        FeeRegistry::default()
    };

    // Network metadata is deliberately separate from trading asset identity.
    // It can describe withdrawal/deposit paths, but only a separately verified
    // canonical identity plus matching chain/contract enables a transfer edge.
    let default_metadata = root.join("asset_metadata_20261214_033555.jsonl");
    let nested_metadata = root.join("asset_metadata/asset_metadata_20261214_033555.jsonl");
    let metadata_path = env::var_os("ARB_ASSET_METADATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            if default_metadata.exists() {
                default_metadata
            } else {
                nested_metadata
            }
        });
    let transfer_routes = if metadata_path.exists() {
        let network_registry = AssetNetworkRegistry::load_jsonl(&metadata_path)?;
        let routes = network_registry.verified_transfer_routes(&assets);
        replace_jsonl(
            &root.join("data/transfer/asset_network_inventory.jsonl"),
            &network_registry.records,
        )?;
        replace_jsonl(
            &root.join("data/transfer/verified_transfer_routes.jsonl"),
            &routes,
        )?;
        eprintln!(
            "Asset network metadata loaded: {} records; {} verified transfer routes. Source: {}",
            network_registry.records.len(),
            routes.len(),
            metadata_path.display()
        );
        routes
    } else {
        eprintln!("Asset network metadata not found at {}; set ARB_ASSET_METADATA to enable transfer-network analysis.", metadata_path.display());
        Vec::new()
    };

    let treasury = load_treasury(&treasury_path)?;
    let control = load_trade_control(&control_path);
    let rules = markets.rules_map();

    let risk_config = RiskConfig {
        stop_new_trades: control.stop_new_trades,
        max_book_age_ms: 1_500,
        min_net_return_pct: decimal_env("ARB_MIN_NET_RETURN_PCT", "0.20"),
        max_route_notional: decimal_env("ARB_MAX_ROUTE_NOTIONAL", "0"),
        max_single_venue_exposure: decimal_env("ARB_MAX_SINGLE_VENUE_EXPOSURE", "0"),
    };

    let journal_path = root.join("data/journal/market_events.jsonl");
    let opportunity_path = root.join("data/opportunities/direct.jsonl");
    let direct_research_path = root.join("data/opportunities/direct_research.jsonl");
    let cycle_path = root.join("data/opportunities/cycles.jsonl");
    let multi_venue_path = root.join("data/opportunities/multi_venue.jsonl");
    let shock_path = root.join("data/ripple/shocks.jsonl");
    let response_path = root.join("data/ripple/responses.jsonl");
    let order_path = root.join("data/orders/paper_orders.jsonl");
    let mut journal = EventJournal::open(&journal_path)?;

    // Replay the already-collected REST JSONL through the same BookStore,
    // direct-arbitrage simulator and ripple detector used by live mode.
    let args: Vec<String> = env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("--replay") {
        let replay_name = args.get(1).context(
            "usage: cargo run --release --bin arb_engine -- --replay /path/to/orderbooks.jsonl",
        )?;
        let replay_path = PathBuf::from(replay_name);
        let replay_path = if replay_path.is_absolute() {
            replay_path
        } else {
            root.join(replay_path)
        };
        let mut records: Vec<(Book, Value)> = Vec::new();
        let file = File::open(&replay_path)
            .with_context(|| format!("open replay file {}", replay_path.display()))?;
        for (line_no, line) in BufReader::new(file).lines().enumerate() {
            let line = line?;
            if line.trim().is_empty() {
                continue;
            }
            let value: Value = serde_json::from_str(&line)
                .with_context(|| format!("decode replay line {}", line_no + 1))?;
            let book = if value.get("market").is_some() {
                parse_snapshot_record(&value)
            } else {
                parse_legacy_sweep_record(&value, &markets)
            }
            .with_context(|| format!("parse replay line {}", line_no + 1))?;
            records.push((book, value));
        }
        records.sort_by_key(|(book, _)| book.received_at_ms);
        let mut replay_books = BookStore::default();
        let mut replay_tracker = OpportunityTracker::default();
        let mut replay_research_tracker = OpportunityTracker::default();
        let mut replay_cycle_tracker = OpportunityTracker::default();
        let mut replay_multi_tracker = OpportunityTracker::default();
        let mut replay_ripple = RippleEngine::default();
        let mut replay_study = RippleStudy::default();
        let mut replay_orders = OrderLedger::default();
        let mut replay_paper_liquidity = PaperLiquidityLedger::default();
        if control.mode == ExecutionMode::Paper {
            load_paper_order_ids(&order_path, &mut replay_orders)?;
            load_paper_liquidity(&order_path, &mut replay_paper_liquidity)?;
        }
        let mut replay_treasury = if control.mode == ExecutionMode::Paper {
            load_paper_treasury(&order_path, &treasury)?
        } else {
            treasury.clone()
        };
        let replay_blocked_markets: Arc<RwLock<BTreeSet<(String, String)>>> =
            Arc::new(RwLock::new(BTreeSet::new()));
        let mut accepted = 0usize;
        for (book, value) in records {
            if book.health != BookHealth::Online {
                continue;
            }
            if !markets.eligible(&book.market.venue, &book.market.native_symbol) {
                continue;
            }
            if feed_assets.is_fiat(&book.market.venue, &book.market.base)
                || feed_assets.is_fiat(&book.market.venue, &book.market.quote)
            {
                continue;
            }
            let event = MarketEvent::Snapshot {
                book: book.clone(),
                exchange_ts_ms: timestamp_value(
                    value.get("exchange_timestamp_raw").unwrap_or(&Value::Null),
                ),
                complete: true,
                checksum_valid: true,
                raw_payload: Some(value.clone()),
            };
            let record = journal_event(&event, monotonic_ns())?;
            journal.append(&record)?;
            if replay_books
                .snapshot(book.clone(), None, true, true)
                .is_err()
            {
                continue;
            }
            accepted += 1;
            let now = book.received_at_ms;
            process_ripple(
                &book,
                &assets,
                &fees,
                &mut replay_ripple,
                &mut replay_study,
                &shock_path,
                &response_path,
                now,
            )?;
            append_direct_opportunities(
                &book,
                &replay_books,
                &assets,
                &fees,
                &rules,
                &mut replay_treasury,
                &mut replay_tracker,
                &mut replay_research_tracker,
                &mut replay_cycle_tracker,
                &mut replay_multi_tracker,
                &control,
                &risk_config,
                &mut replay_orders,
                true,
                &mut replay_paper_liquidity,
                &opportunity_path,
                &direct_research_path,
                &cycle_path,
                &order_path,
                &multi_venue_path,
                &transfer_routes,
                &replay_blocked_markets,
                now,
                true,
                true,
                true,
            )?;
        }
        eprintln!("Replay complete: {} valid crypto/crypto books accepted from {}; same live calculation path used.", accepted, replay_path.display());
        return Ok(());
    }

    let fill_history_path = root.join("data/trade_history/fills.jsonl");
    let fee_variance_path = root.join("data/reconciliation/fee_variances.jsonl");
    let cost_feedback_path = root.join("data/reconciliation/cost_feedback.jsonl");
    let blocked_markets: Arc<RwLock<BTreeSet<(String, String)>>> =
        Arc::new(RwLock::new(BTreeSet::new()));
    let account_baselines = load_account_baselines(&root)?;
    let max_inventory_age_ms = inventory_max_age_ms();
    let inventory_valid_until_ms = account_baselines
        .as_ref()
        .and_then(|baselines| {
            baselines
                .iter()
                .map(|baseline| baseline.captured_at_ms)
                .min()
        })
        .map(|captured| captured.saturating_add(max_inventory_age_ms));
    if account_baselines.is_none() {
        eprintln!(
            "WARNING: no account_balances.json found; using legacy venue-level treasury snapshot."
        );
    }
    let shared_treasury = Arc::new(RwLock::new(treasury));
    let _fill_reconciler_task = launch_fill_reconciler(
        fill_history_path,
        fee_variance_path,
        cost_feedback_path,
        fees.clone(),
        markets.clone(),
        blocked_markets.clone(),
        shared_treasury.clone(),
        account_baselines,
        max_inventory_age_ms,
    )?;

    // Notify both analysis tasks immediately after each durable journal batch.
    // The journal remains the recovery/replay source; monitors no longer poll it.
    let (journal_update_tx, journal_update_rx) = watch::channel(0u64);

    let _opportunity_monitor_task = launch_opportunity_monitor(
        journal_path.clone(),
        journal_update_rx.clone(),
        assets.clone(),
        fees.clone(),
        rules.clone(),
        shared_treasury.clone(),
        inventory_valid_until_ms,
        control.clone(),
        risk_config.clone(),
        opportunity_path,
        direct_research_path,
        cycle_path,
        multi_venue_path,
        transfer_routes.clone(),
        order_path,
        blocked_markets.clone(),
    )?;
    let _ripple_monitor_task = launch_ripple_monitor(
        journal_update_rx.clone(),
        journal_path.clone(),
        assets.clone(),
        fees.clone(),
        shock_path,
        response_path,
    )?;

    // Broad discovery uses compact ticker streams. Full depth feeds are
    // deliberately opt-in: depth belongs to candidate verification, not the
    // market-wide discovery layer.
    let (ticker_tx, mut ticker_rx) = mpsc::channel::<TickerQuote>(50_000);
    let ticker_tasks = launch_ccxt_ticker_feeds(&markets, &assets, ticker_tx);
    let min_spread = env::var("ARB_MIN_GROSS_SPREAD_PCT")
        .ok().and_then(|v| Decimal::from_str(&v).ok())
        .filter(|v| *v >= Decimal::ZERO).unwrap_or(Decimal::new(15, 2));
    let max_ticker_age_ms = env::var("ARB_TICKER_MAX_AGE_MS")
        .ok().and_then(|v| v.parse::<i64>().ok())
        .filter(|v| (250..=60_000).contains(v)).unwrap_or(3_000);
    // Quote budgets are currency-specific. Applying (for example) 1,000
    // USDT to a BTC-quoted market would be a dangerously different trade size.
    // Configure as JSON, e.g. {"USDT":"1000","USDC":"1000","USD":"1000"}.
    // Missing or invalid quote currencies are rejected rather than guessed.
    let depth_quote_budgets: BTreeMap<String, Decimal> = env::var("ARB_DEPTH_QUOTE_BUDGETS")
        .ok()
        .and_then(|raw| serde_json::from_str::<BTreeMap<String, String>>(&raw).ok())
        .unwrap_or_default()
        .into_iter()
        .filter_map(|(quote, value)| {
            let amount = Decimal::from_str(&value).ok()?;
            (amount > Decimal::ZERO).then(|| (quote.trim().to_ascii_uppercase(), amount))
        })
        .collect();
    let max_depth_age_ms = env::var("ARB_DEPTH_MAX_AGE_MS")
        .ok().and_then(|v| v.parse::<i64>().ok())
        .filter(|v| (250..=10_000).contains(v)).unwrap_or(2_000);
    let (depth_tx, mut depth_rx) = mpsc::channel::<PriceDifference>(128);
    let depth_fees = fees.clone();
    let depth_markets = markets.clone();
    let depth_treasury = shared_treasury.clone();
    tokio::spawn(async move {
        // One candidate at a time prevents a burst of noisy ticker spreads
        // from creating an unbounded REST request storm. Each candidate's
        // buy and sell books are fetched concurrently.
        while let Some(candidate) = depth_rx.recv().await {
            // Explicit research budgets remain supported. Otherwise derive the
            // test notional from currently available quote inventory at the
            // actual buy venue; never invent a USDC/USDT balance or assume it
            // is interchangeable with another quote asset.
            let quote_code = candidate.buy_market.quote.trim().to_ascii_uppercase();
            let configured_budget = depth_quote_budgets.get(&quote_code).copied();
            let available_budget = depth_treasury.read()
                .ok()
                .map(|treasury| treasury.available(&candidate.buy_venue, &quote_code))
                .unwrap_or(Decimal::ZERO);
            let quote_budget = configured_budget.unwrap_or(available_budget);
            if quote_budget <= Decimal::ZERO {
                eprintln!(
                    "DEPTH_REJECTED pair={}/{} buy={} sell={} quote_code={} reason=no available {} balance at buy venue (configure account inventory or ARB_DEPTH_QUOTE_BUDGETS for an explicit research budget)",
                    candidate.pair.base, candidate.pair.quote,
                    candidate.buy_venue, candidate.sell_venue, quote_code, quote_code
                );
                continue;
            }
            match verify_candidate_depth(candidate.clone(), quote_budget, max_depth_age_ms, &depth_fees, &depth_markets).await {
                Ok(result) => eprintln!(
                    "DEPTH_VERIFIED pair={}/{} buy={} sell={} quote_spent={} base_qty={} quote_received={} net_profit={} net_profit_pct={} buy_fee_confidence={} sell_fee_confidence={} fees_verified={} buy_book_age_ms={} sell_book_age_ms={}",
                    result.candidate.pair.base, result.candidate.pair.quote,
                    result.candidate.buy_venue, result.candidate.sell_venue,
                    result.quote_spent, result.base_quantity, result.quote_received,
                    result.net_profit, result.net_profit_pct,
                    result.buy_fee_confidence, result.sell_fee_confidence, result.fees_verified,
                    result.buy_book_age_ms, result.sell_book_age_ms
                ),
                Err(error) => eprintln!(
                    "DEPTH_REJECTED pair={}/{} buy={} sell={} reason={}",
                    candidate.pair.base, candidate.pair.quote,
                    candidate.buy_venue, candidate.sell_venue, error
                ),
            }
        }
    });
    tokio::spawn(async move {
        let mut prices = PriceIndex::default();
        let mut last_reported: BTreeMap<(PairKey, String, String), Decimal> = BTreeMap::new();
        while let Some(quote) = ticker_rx.recv().await {
            let now = Utc::now().timestamp_millis();
            prices.retain_fresh(now, max_ticker_age_ms);
            if let Err(error) = prices.update(quote, now, max_ticker_age_ms) {
                eprintln!("TICKER_REJECTED {error}");
                continue;
            }
            for candidate in prices.candidates(now, max_ticker_age_ms, min_spread) {
                let key = (candidate.pair.clone(), candidate.buy_venue.clone(), candidate.sell_venue.clone());
                let changed = last_reported.get(&key)
                    .map(|old| (candidate.gross_spread_pct - *old).abs() >= Decimal::new(5, 2))
                    .unwrap_or(true);
                if changed {
                    eprintln!(
                        "PRICE_DIFFERENCE pair={}/{} buy={} ask={} sell={} bid={} gross_spread_pct={}",
                        candidate.pair.base, candidate.pair.quote,
                        candidate.buy_venue, candidate.buy_ask,
                        candidate.sell_venue, candidate.sell_bid,
                        candidate.gross_spread_pct
                    );
                    last_reported.insert(key, candidate.gross_spread_pct);
                    if depth_tx.try_send(candidate.clone()).is_err() {
                        eprintln!("DEPTH_QUEUE_FULL candidate={}/{} buy={} sell={}",
                            candidate.pair.base, candidate.pair.quote,
                            candidate.buy_venue, candidate.sell_venue);
                    }
                }
            }
        }
    });

    // Legacy full-book feeds are retained for controlled testing, but are
    // not started by default. Set ARB_ENABLE_BOOK_FEEDS=1 to opt in.
    let book_feeds_enabled = env::var("ARB_ENABLE_BOOK_FEEDS").as_deref() == Ok("1");
    let (tx, mut rx) = mpsc::channel::<MarketEvent>(100_000);
    let _collector_book_reader = if !book_feeds_enabled {
        let collector_books = root.join("data/live_books.jsonl");
        if collector_books.is_file() {
            Some(launch_collector_book_reader(collector_books, tx.clone())?)
        } else {
            eprintln!("COLLECTOR_BOOK_BRIDGE_DISABLED no data/live_books.jsonl found; scanner will remain ticker-only");
            None
        }
    } else {
        None
    };
    let (ccxt_tasks, native_tasks, ccxt_pro_tasks) = if book_feeds_enabled {
        (
            launch_ccxt_feeds(&markets, &feed_assets, tx.clone()),
            launch_native_feeds(&markets, &feed_assets, tx.clone()),
            launch_ccxt_pro_single_symbol_feeds(&markets, &feed_assets, tx.clone(), false),
        )
    } else {
        eprintln!("BOOK_FEEDS_DISABLED market-wide order books are off; candidate-only REST depth checks are active.");
        (Vec::new(), Vec::new(), Vec::new())
    };
    // Keep the legacy market-event receiver alive in ticker-only mode. Without
    // this sender, rx.recv() would return None and terminate arb_engine even
    // though the independent ticker discovery workers are still running.
    let _keep_market_channel_open = if book_feeds_enabled { None } else { Some(tx.clone()) };
    drop(tx);

    let subscriptions: usize = arb14_exchange_sweep::engine::planned_venues()
        .iter()
        .map(|v| markets.subscriptions_for_venue(v.id, &feed_assets).len())
        .sum();
    eprintln!(
        "ARB engine started: {} market records, {} legacy crypto/crypto subscriptions, {} feed tasks ({} ticker, {} CCXT multi-symbol, {} native plus CCXT Pro single-symbol). Mode={:?}; live order placement is disabled.",
        markets.len(), subscriptions, ticker_tasks.len() + ccxt_tasks.len() + native_tasks.len() + ccxt_pro_tasks.len(),
        ticker_tasks.len(), ccxt_tasks.len(), native_tasks.len() + ccxt_pro_tasks.len(), control.mode
    );
    if assets.len() == 0 {
        eprintln!("WARNING: asset registry is empty. Identity-safe arbitrage requires verified asset mappings.");
    }
    if fees.venues.is_empty() {
        eprintln!("WARNING: fee registry is empty. Unknown fees correctly block profitability calculations.");
    }
    let working_inventory_empty = shared_treasury
        .read()
        .map(|value| value.balances.is_empty())
        .unwrap_or(true);
    if working_inventory_empty {
        eprintln!("INFO: working inventory is empty. Market data and ripple research run; inventory-funded opportunities remain disabled.");
    }

    let counters = Arc::new(EngineCounters::default());
    let status_counters = counters.clone();
    let feed_task_count = ticker_tasks.len() + ccxt_tasks.len() + native_tasks.len() + ccxt_pro_tasks.len();
    let market_count = markets.len();
    let subscription_count = subscriptions;
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(Duration::from_secs(5));
        ticker.tick().await;
        loop {
            ticker.tick().await;
            let elapsed = PROCESS_START
                .get_or_init(Instant::now)
                .elapsed()
                .as_secs();
            let events = status_counters.events.load(Ordering::Relaxed);
            let last_ns = status_counters.last_event_ns.load(Ordering::Relaxed);
            let age = if last_ns == 0 {
                "no market updates received".to_owned()
            } else {
                format!("last update {:.1}s ago", monotonic_ns().saturating_sub(last_ns) as f64 / 1_000_000_000.0)
            };
            eprintln!(
                "STATUS | uptime {}s | markets {} | subscriptions {} | feed tasks launched {} | events {} (snapshots {}, deltas {}, faults {}) | queue {} | {} | live orders DISABLED",
                elapsed,
                market_count,
                subscription_count,
                feed_task_count,
                events,
                status_counters.snapshots.load(Ordering::Relaxed),
                status_counters.deltas.load(Ordering::Relaxed),
                status_counters.faults.load(Ordering::Relaxed),
                status_counters.queue_depth.load(Ordering::Relaxed),
                age
            );
        }
    });

    let mut feed_books = BookStore::default();

    let mut last_journal_prune = std::time::Instant::now();
    while let Some(first) = rx.recv().await {
        // The market journal is a continuous 60-second rolling window.
        // It is pruned by receive timestamp after each ten seconds of activity.
        // Drain the already-queued burst before writing. Timestamps are captured
        // as each event is dequeued, so batching removes per-event disk flushes
        // without adding an artificial wait to feed-latency measurements.
        let mut batch = Vec::with_capacity(128);
        batch.push((first, monotonic_ns()));
        while batch.len() < 128 {
            match rx.try_recv() {
                Ok(event) => batch.push((event, monotonic_ns())),
                Err(_) => break,
            }
        }
        let mut snapshots_in_batch = 0u64;
        let mut deltas_in_batch = 0u64;
        let mut faults_in_batch = 0u64;
        for (event, _) in &batch {
            match event {
                MarketEvent::Snapshot { .. } => snapshots_in_batch += 1,
                MarketEvent::Delta { .. } => deltas_in_batch += 1,
                MarketEvent::Fault { .. } | MarketEvent::MarketFault { .. } => faults_in_batch += 1,
                MarketEvent::Heartbeat { .. } | MarketEvent::PollMetric { .. } => {}
            }
        }
        counters.events.fetch_add(batch.len() as u64, Ordering::Relaxed);
        counters.snapshots.fetch_add(snapshots_in_batch, Ordering::Relaxed);
        counters.deltas.fetch_add(deltas_in_batch, Ordering::Relaxed);
        counters.faults.fetch_add(faults_in_batch, Ordering::Relaxed);
        if snapshots_in_batch + deltas_in_batch > 0 {
            counters.last_event_ns.store(monotonic_ns(), Ordering::Relaxed);
        }
        counters.queue_depth.store(rx.len() as u64, Ordering::Relaxed);

        let journal_events = batch
            .iter()
            .map(|(event, ingest_ns)| journal_event(event, *ingest_ns))
            .collect::<Result<Vec<_>>>()?;
        journal.append_batch(&journal_events)?;
        if last_journal_prune.elapsed() >= Duration::from_secs(10) {
            let cutoff_ms = chrono::Utc::now().timestamp_millis().saturating_sub(60_000);
            journal.retain_since(cutoff_ms)?;
            last_journal_prune = std::time::Instant::now();
        }
        journal_update_tx.send_modify(|version| *version = version.wrapping_add(1));
        for (event, _) in batch {
            match event {
                MarketEvent::Snapshot {
                    book,
                    exchange_ts_ms,
                    complete,
                    checksum_valid,
                    ..
                } => {
                    let venue = book.market.venue.clone();
                    if let Err(error) =
                        feed_books.snapshot(book.clone(), exchange_ts_ms, complete, checksum_valid)
                    {
                        feed_books.mark_venue(&venue, BookHealth::Recovering);
                        eprintln!(
                            "Feed rejected snapshot {venue} {}: {error}",
                            book.market.native_symbol
                        );
                    }
                }
                MarketEvent::Delta {
                    market,
                    exchange_ts_ms,
                    received_at_ms,
                    sequence,
                    previous_sequence,
                    bids,
                    asks,
                    checksum_valid,
                    ..
                } => {
                    if let Err(error) = feed_books.delta(
                        &market,
                        received_at_ms,
                        exchange_ts_ms,
                        sequence,
                        previous_sequence,
                        &bids,
                        &asks,
                        checksum_valid,
                    ) {
                        feed_books.mark_venue(&market.venue, BookHealth::Recovering);
                        eprintln!(
                            "Feed book resync required {} {}: {error}",
                            market.venue, market.native_symbol
                        );
                    }
                }
                MarketEvent::Fault {
                    venue,
                    category,
                    detail,
                    ..
                } => {
                    feed_books.mark_venue(&venue, BookHealth::Degraded);
                    eprintln!("Feed venue fault {venue} [{category}]: {detail}");
                }
                MarketEvent::MarketFault { market, category, detail, .. } => {
                    feed_books.mark_market(&market, BookHealth::Recovering);
                    eprintln!("Feed market fault {} {} [{category}]: {detail}", market.venue, market.native_symbol);
                }
                MarketEvent::Heartbeat { .. } | MarketEvent::PollMetric { .. } => {}
            }
        }
    }

    Ok(())
}

#[cfg(test)]
mod replay_timestamp_tests {
    use super::*;
    #[test]
    fn probe_capture_time_is_advanced_by_request_duration() {
        let value = json!({
            "exchange":"Binance","market":"BTCUSDT","base":"BTC","quote":"USDT",
            "captured_at_utc":"2026-12-12T08:10:16.420620Z","request_elapsed_ms":898,
            "http_status":200,"valid_shape":true,
            "raw_payload":{"bids":[["100","1"]],"asks":[["101","1"]]}
        });
        let book = parse_snapshot_record(&value).unwrap();
        assert_eq!(book.received_at_ms, 1_797_063_017_318);
    }

    #[test]
    fn paper_liquidity_recovery_restores_only_fills_after_latest_reset() {
        let path = std::env::temp_dir().join(format!(
            "arb14-paper-liquidity-{}.jsonl",
            std::process::id()
        ));
        let contents = concat!(
            "{\"buy\":{\"venue\":\"buy\",\"symbol\":\"BTC/USDT\",\"side\":\"buy_base\",\"fills\":[{\"price\":\"100\",\"quantity\":\"1\"}]}}\n",
            "{\"paper_inventory_reset\":true}\n",
            "{\"buy\":{\"venue\":\"buy\",\"symbol\":\"BTC/USDT\",\"side\":\"buy_base\",\"fills\":[{\"price\":\"100\",\"quantity\":\"0.5\"}]}}\n"
        );
        std::fs::write(&path, contents).unwrap();
        let mut ledger = PaperLiquidityLedger::default();
        load_paper_liquidity(&path, &mut ledger).unwrap();
        let _ = std::fs::remove_file(&path);

        let mut book = Book {
            market: MarketKey {
                venue: "buy".into(),
                native_symbol: "BTC/USDT".into(),
                base: "BTC".into(),
                quote: "USDT".into(),
            },
            bids: vec![Level { price: Decimal::new(99, 0), amount: Decimal::ONE }],
            asks: vec![Level { price: Decimal::new(100, 0), amount: Decimal::new(2, 0) }],
            received_at_ms: 1,
            sequence: Some(1),
            health: BookHealth::Online,
        };
        ledger.apply_book(&mut book);
        assert_eq!(book.asks[0].amount, Decimal::new(15, 1));
    }

    #[test]
    fn paper_order_recovery_discards_identifiers_from_before_latest_reset() {
        let path = std::env::temp_dir().join(format!(
            "arb14-paper-reset-{}.jsonl",
            std::process::id()
        ));
        let contents = concat!(
            "{\"buy\":{\"order_id\":\"old-buy\"},\"sell\":{\"order_id\":\"old-sell\"}}\n",
            "{\"paper_inventory_reset\":true}\n",
            "{\"buy\":{\"order_id\":\"new-buy\"},\"sell\":{\"order_id\":\"new-sell\"}}\n"
        );
        std::fs::write(&path, contents).unwrap();
        let mut ledger = OrderLedger::default();
        load_paper_order_ids(&path, &mut ledger).unwrap();
        let _ = std::fs::remove_file(&path);
        assert!(!ledger.has_order_id("old-buy"));
        assert!(!ledger.has_order_id("old-sell"));
        assert!(ledger.has_order_id("new-buy"));
        assert!(ledger.has_order_id("new-sell"));
    }
}


#[cfg(test)]
mod expected_fee_currency_alias_tests {
    use super::*;
    use std::collections::BTreeMap;

    fn fee_record(currency: &str) -> FeeRecord {
        FeeRecord {
            taker_rate: Some("0.01".parse().unwrap()),
            maker_rate: None,
            verified: true,
            confidence: "verified".into(),
            fee_currency: currency.into(),
            account_tier: None,
            source: Some("unit test".into()),
            effective_from_ms: None,
            effective_to_ms: None,
            version: None,
            fee_rounding_increment: None,
            minimum_fee: None,
            third_token: None,
            third_token_per_quote: None,
            market_overrides: BTreeMap::new(),
            volume_tiers: Vec::new(),
        }
    }

    fn fill() -> ObservedFill {
        ObservedFill {
            venue: "venue".into(),
            account: "primary".into(),
            trade_id: "test-trade".into(),
            order_id: "test-order".into(),
            market: "BTC/USDT".into(),
            side: "buy".into(),
            liquidity: "taker".into(),
            quantity: "2".parse().unwrap(),
            price: "100".parse().unwrap(),
            actual_fee: "0".parse().unwrap(),
            actual_fee_currency: "USDT".into(),
            expected_fee: None,
            expected_fee_currency: None,
            expected_fee_confidence: None,
            expected_price: None,
            received_at_ms: 100,
        }
    }

    fn market_registry() -> MarketRegistry {
        let path = std::env::temp_dir().join(format!(
            "arb-fee-alias-market-{}.jsonl",
            std::process::id()
        ));
        std::fs::write(
            &path,
            "{\"exchange\":\"venue\",\"native_symbol\":\"BTC/USDT\",\"base\":\"BTC\",\"quote\":\"USDT\",\"type\":\"spot\",\"status\":\"trading\"}\n",
        ).unwrap();
        let registry = MarketRegistry::load_jsonl(&path).unwrap();
        let _ = std::fs::remove_file(path);
        registry
    }

    #[test]
    fn spent_and_received_aliases_match_fee_calculator_semantics() {
        let markets = market_registry();
        let mut spent_fill = fill();
        let spent_fees = FeeRegistry {
            venues: BTreeMap::from([("venue".into(), fee_record("spent"))]),
            accounts: BTreeMap::new(),
        };
        populate_expected_fill_fee(&mut spent_fill, &spent_fees, &markets);
        assert_eq!(spent_fill.expected_fee, Some("2".parse().unwrap()));
        assert_eq!(spent_fill.expected_fee_currency.as_deref(), Some("USDT"));

        let mut received_fill = fill();
        let received_fees = FeeRegistry {
            venues: BTreeMap::from([("venue".into(), fee_record("received"))]),
            accounts: BTreeMap::new(),
        };
        populate_expected_fill_fee(&mut received_fill, &received_fees, &markets);
        assert_eq!(received_fill.expected_fee, Some("0.02".parse().unwrap()));
        assert_eq!(received_fill.expected_fee_currency.as_deref(), Some("BTC"));
    }
}

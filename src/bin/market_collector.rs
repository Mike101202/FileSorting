use anyhow::{Context, Result};
use arb14_exchange_sweep::engine::{
    assets::AssetRegistry,
    ccxt_feed::launch_ccxt_feeds,
    ccxt_bounce_feed::launch_ccxt_bounce_bridge,
    ccxt_pro_single_feed::launch_ccxt_pro_single_symbol_feeds,
    ccxt_rest_feed::launch_ccxt_rest_feeds,
    feed::{BookStore, MarketEvent},
    journal::{EventJournal, JournalEvent},
    market_registry::MarketRegistry,
    native_feed::launch_native_feeds,
    BookHealth,
};
use serde::Serialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{File, OpenOptions},
    io::{BufRead, BufReader, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};
use tokio::sync::mpsc;

#[cfg(unix)]
static SHUTDOWN_REQUESTED: AtomicBool = AtomicBool::new(false);

#[cfg(unix)]
extern "C" fn request_shutdown(_: libc::c_int) {
    SHUTDOWN_REQUESTED.store(true, Ordering::Relaxed);
}

#[cfg(unix)]
fn install_signal_handlers() {
    unsafe {
        libc::signal(
            libc::SIGINT,
            request_shutdown as *const () as libc::sighandler_t,
        );
        libc::signal(
            libc::SIGTERM,
            request_shutdown as *const () as libc::sighandler_t,
        );
    }
}

#[cfg(not(unix))]
fn install_signal_handlers() {}

#[derive(Default, Serialize, serde::Deserialize, Clone)]
struct PollIntervalStats {
    requests: u64,
    successes: u64,
    failures: u64,
    rate_limited: u64,
    ban_responses: u64,
    latency_total_ms: u128,
    last_latency_ms: Option<u64>,
    min_latency_ms: Option<u64>,
    max_latency_ms: Option<u64>,
}
#[derive(Default, Serialize, serde::Deserialize)]
struct FeedStatus {
    snapshots: u64,
    deltas: u64,
    faults: u64,
    last_event_ms: Option<i64>,
    last_book_ms: Option<i64>,
    last_heartbeat_ms: Option<i64>,
    last_report_ms: Option<i64>,
    last_report_messages: u64,
    last_exchange_latency_ms: Option<i64>,
    latency_samples: u64,
    latency_sum_ms: f64,
    min_exchange_latency_ms: Option<i64>,
    max_exchange_latency_ms: Option<i64>,
    negative_latency_samples: u64,
    last_fault: Option<String>,
    rest_poll_requests: u64,
    rest_poll_successes: u64,
    rest_poll_failures: u64,
    rest_rate_limited: u64,
    rest_ban_responses: u64,
    last_request_latency_ms: Option<u64>,
    request_latency_sum_ms: u128,
    last_poll_interval_ms: Option<u64>,
    last_actual_request_gap_ms: Option<u64>,
    last_poll_market: Option<String>,
    last_poll_error: Option<String>,
    last_report_poll_requests: u64,
    last_report_poll_ms: Option<i64>,
    polling_by_interval: BTreeMap<u64, PollIntervalStats>,
}



/// REST polling is a constrained discovery path, not the collector's
/// subscription universe. Use the saved Explorer coin selection to prioritise
/// only the selected unordered crypto pairs; WebSocket/native feeds remain broad.
fn load_explorer_rest_selection(output_root: &PathBuf) -> BTreeSet<String> {
    let path = output_root.join("setup/explorer_config.json");
    let Ok(bytes) = std::fs::read(path) else { return BTreeSet::new(); };
    let Ok(config) = serde_json::from_slice::<serde_json::Value>(&bytes) else { return BTreeSet::new(); };
    config.get("coins").and_then(serde_json::Value::as_array)
        .into_iter().flatten()
        .filter_map(serde_json::Value::as_str)
        .map(str::to_owned)
        .collect()
}

fn retain_jsonl_window(file: &mut File, path: &Path, key: &str, cutoff_ms: i64, max_bytes: u64) -> Result<u64> {
    file.flush()?;
    let before = file.metadata()?.len();
    let mut reader = BufReader::new(File::open(path)?);
    let mut line = Vec::new();
    let mut eligible_bytes = 0u64;
    loop {
        line.clear();
        if reader.read_until(b'\\n', &mut line)? == 0 { break; }
        if line.last() != Some(&b'\\n') || line.len() <= 1 { continue; }
        let recent = serde_json::from_slice::<serde_json::Value>(&line)
            .ok().and_then(|row| row.get(key).and_then(serde_json::Value::as_i64))
            .is_some_and(|timestamp| timestamp >= cutoff_ms);
        if recent { eligible_bytes = eligible_bytes.saturating_add(line.len() as u64); }
    }
    let mut skip_bytes = eligible_bytes.saturating_sub(max_bytes);
    let mut reader = BufReader::new(File::open(path)?);
    let mut line = Vec::new();
    let mut write_pos = 0u64;
    loop {
        line.clear();
        if reader.read_until(b'\\n', &mut line)? == 0 { break; }
        if line.last() != Some(&b'\\n') || line.len() <= 1 { continue; }
        let recent = serde_json::from_slice::<serde_json::Value>(&line)
            .ok().and_then(|row| row.get(key).and_then(serde_json::Value::as_i64))
            .is_some_and(|timestamp| timestamp >= cutoff_ms);
        if !recent { continue; }
        if skip_bytes > 0 { skip_bytes = skip_bytes.saturating_sub(line.len() as u64); continue; }
        file.seek(SeekFrom::Start(write_pos))?;
        file.write_all(&line)?;
        write_pos = write_pos.saturating_add(line.len() as u64);
    }
    file.set_len(write_pos)?;
    file.seek(SeekFrom::End(0))?;
    file.flush()?;
    Ok(before.saturating_sub(write_pos))
}

fn retention_limit(env_name: &str, default_bytes: u64) -> u64 {
    std::env::var(env_name).ok().and_then(|value| value.parse::<u64>().ok())
        .filter(|bytes| *bytes >= 1024 * 1024).unwrap_or(default_bytes)
}

// Publish a generation change after the rolling-window rewrite completes. The
// engine bridge uses this sidecar to detect truncate-and-regrow races that a
// file-length check alone cannot detect.
fn advance_book_stream_generation(output_root: &PathBuf) -> Result<()> {
    let generation_path = output_root.join("live_books.generation");
    let current = std::fs::read_to_string(&generation_path)
        .ok()
        .and_then(|value| value.trim().parse::<u64>().ok())
        .unwrap_or(0);
    let next = current.saturating_add(1);
    let temporary_path = output_root.join("live_books.generation.tmp");
    std::fs::write(&temporary_path, next.to_string())?;
    std::fs::rename(temporary_path, generation_path)?;
    Ok(())
}

fn flush_pending(
    journal: &mut EventJournal,
    books: &mut std::fs::File,
    pending_events: &mut Vec<JournalEvent>,
    pending_books: &mut Vec<u8>,
) -> Result<()> {
    if !pending_events.is_empty() {
        journal.append_batch(pending_events)?;
        pending_events.clear();
    }
    if !pending_books.is_empty() {
        books.seek(SeekFrom::End(0))?;
        books.write_all(pending_books)?;
        pending_books.clear();
    }
    Ok(())
}

#[tokio::main]
async fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|arg| arg == "--help" || arg == "-h") {
        println!("market_collector [MARKETS_JSONL] [ASSETS_JSONL]\n\nEnvironment:\n  ARB_FEED_DATA_DIR                 output directory (default: data)\n  ARB_EVENT_CHANNEL_CAPACITY        event queue size (default: 50000)\n  ARB_RUN_FOR_SECS                  stop automatically after this many seconds\n  ARB_ENABLE_REST_DISCOVERY=0       opt out of broad REST discovery on ten venues\n  ARB_REST_POLL_INTERVAL_MS_<VENUE> per-request delay, 250..60000 ms (default: 1000)\n  ARB_WS_MAX_MARKETS_<VENUE>        optional per-venue single-symbol WS cap (used only when REST discovery is disabled)");
        return Ok(());
    }
    install_signal_handlers();
    let output_root = std::env::var_os("ARB_FEED_DATA_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("data"));
    let health_dir = output_root.join("feed_health");
    std::fs::create_dir_all(&health_dir)?;
    let market_path = args
        .get(1)
        .map(String::as_str)
        .unwrap_or("normalized_market_data/markets.jsonl");
    let asset_path = args
        .get(2)
        .map(String::as_str)
        .unwrap_or("normalized_market_data/exchange_asset_registry.jsonl");
    let markets = MarketRegistry::load_jsonl(market_path)?;
    let assets = AssetRegistry::load_jsonl(asset_path)?;
    // Keep the WebSocket/native collector universe broad. REST rotates through
    // verified native markets involving any selected Explorer target asset,
    // including that asset's stablecoin and fiat quote markets.
    let collector_filter = BTreeSet::new();
    let explorer_filter = load_explorer_rest_selection(&output_root);
    eprintln!("REST_EXPLORER_SELECTION selected_target_assets={}", explorer_filter.len());
    let active_markets = markets.filtered_for_selected_coins(&assets, &collector_filter);
    eprintln!("MARKET_FEED_UNIVERSE catalogue_markets={} subscribed_markets={}",
        markets.len(), active_markets.len());
    let channel_capacity = std::env::var("ARB_EVENT_CHANNEL_CAPACITY")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .filter(|v| (1_000..=100_000).contains(v))
        .unwrap_or(5_000);
    let (tx, mut rx) = mpsc::channel::<MarketEvent>(channel_capacity);
    let mut tasks = launch_ccxt_feeds(&active_markets, &assets, tx.clone());
    // PaperTrade uses separate persistent public CCXT clients for explicit fresh bounce reads.
    tasks.push(launch_ccxt_bounce_bridge(output_root.clone()));
    tasks.extend(launch_native_feeds(&active_markets, &assets, tx.clone()));
    let rest_enabled = std::env::var("ARB_ENABLE_REST_DISCOVERY")
        .map(|value| matches!(value.trim(), "1" | "true" | "yes"))
        .unwrap_or(true);
    if rest_enabled {
        eprintln!("Broad REST discovery enabled by default: all active spot markets (including crypto/crypto pairs) on the REST venues are rotated through; this is historical research data, not execution-grade streaming. Set ARB_ENABLE_REST_DISCOVERY=0 to use the capped single-symbol WebSocket mode instead.");
        tasks.extend(launch_ccxt_rest_feeds(&assets, &explorer_filter, tx, true));
    } else {
        // Bitfinex is isolated on REST because its CCXT Pro checksum handler
        // panics on otherwise recoverable checksum mismatches.
        tasks.extend(launch_ccxt_rest_feeds(&assets, &explorer_filter, tx.clone(), false));
        tasks.extend(launch_ccxt_pro_single_symbol_feeds(&active_markets, &assets, tx, false));
    }
    let run_for_secs = std::env::var("ARB_RUN_FOR_SECS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .filter(|seconds| *seconds > 0);
    let mut store = BookStore::default();
    let mut journal = EventJournal::open(output_root.join("live_events.jsonl"))?;
    let books_path = output_root.join("live_books.jsonl");
    let health_path = health_dir.join("status.jsonl");
    let mut books = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .open(&books_path)?;
    let mut health = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .open(&health_path)?;
    let mut status: BTreeMap<String, FeedStatus> = BTreeMap::new();
    let polling_summary_path = health_dir.join("polling_summary.json");
    if let Ok(saved) = std::fs::read(&polling_summary_path) {
        if let Ok(summary) = serde_json::from_slice::<BTreeMap<String, BTreeMap<u64, PollIntervalStats>>>(&saved) {
            for (venue, intervals) in summary {
                status.entry(venue).or_default().polling_by_interval = intervals;
            }
        }
    }
    let mut pending_events: Vec<JournalEvent> = Vec::with_capacity(256);
    let mut pending_books: Vec<u8> = Vec::with_capacity(1024 * 1024);
    let mut event_counter: u64 = 0;
    let ingest_started = std::time::Instant::now();
    let mut ticker = tokio::time::interval(std::time::Duration::from_secs(10));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    println!("Live market collector started: {} feed tasks, {} catalogue records, {} asset mappings, event channel capacity {}, output {}",
  tasks.len(),markets.len(),assets.len(),channel_capacity,output_root.display());
    println!(
        "Feed plan: 6 CCXT multiplexed WS venues, 7 native WS venues, and ten additional venues using {}. REST discovery rotates through the full eligible catalogue; see --help for controls.",
        if rest_enabled {
            "low-frequency CCXT REST snapshot polling"
        } else {
            "single-symbol CCXT Pro WebSockets (all selected eligible markets unless explicitly capped)"
        }
    );
    println!("Press Ctrl-C to stop cleanly. Output is monitor-only; no private account keys or order APIs are used.");
    let mut shutdown_poll = tokio::time::interval(Duration::from_millis(200));
    let mut flush_tick = tokio::time::interval(Duration::from_millis(10));
    flush_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    shutdown_poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let run_timer = async move {
        if let Some(seconds) = run_for_secs {
            tokio::time::sleep(Duration::from_secs(seconds)).await;
        } else {
            std::future::pending::<()>().await;
        }
    };
    tokio::pin!(run_timer);
    let mut shutdown_reason = "event channel closed";
    loop {
        tokio::select! {
         _ = shutdown_poll.tick() => {
          // Explorer requests interval cleanup through a marker file. The collector
          // owns these files, so it performs the truncation between event writes.
          let reset_marker = output_root.join("explorer_interval_reset");
          if reset_marker.exists() {
           // Explorer intervals are 60 seconds, but live telemetry is now a
           // continuous rolling window. Flush safely and let timestamp pruning
           // retire old rows instead of wiping the files at every interval.
           flush_pending(&mut journal, &mut books, &mut pending_events, &mut pending_books)?;
           let _ = std::fs::remove_file(&reset_marker);
          }
          #[cfg(unix)]
          if SHUTDOWN_REQUESTED.load(Ordering::Relaxed) {
           shutdown_reason = "SIGINT/SIGTERM";
           break;
          }
         }
         _ = &mut run_timer => {
          shutdown_reason = "ARB_RUN_FOR_SECS elapsed";
          break;
         }
         _=flush_tick.tick()=>{
          flush_pending(&mut journal, &mut books, &mut pending_events, &mut pending_books)?;
         }
         event=rx.recv()=>{
          let Some(event)=event else{break;};
          let (event_type,venue,market,received,sequence,exchange_ts)=match &event{
           MarketEvent::Snapshot{book,exchange_ts_ms,..}=>("book_snapshot",Some(book.market.venue.clone()),Some(book.market.native_symbol.clone()),book.received_at_ms,book.sequence,*exchange_ts_ms),
           MarketEvent::Delta{market,received_at_ms,sequence,exchange_ts_ms,..}=>("book_delta",Some(market.venue.clone()),Some(market.native_symbol.clone()),*received_at_ms,*sequence,*exchange_ts_ms),
           MarketEvent::Heartbeat{venue,received_at_ms}=>("heartbeat",Some(venue.clone()),None,*received_at_ms,None,None),
           MarketEvent::Fault{venue,received_at_ms,..}=>("feed_fault",Some(venue.clone()),None,*received_at_ms,None,None),
           MarketEvent::MarketFault{market,received_at_ms,..}=>("market_fault",Some(market.venue.clone()),Some(market.native_symbol.clone()),*received_at_ms,None,None),
           MarketEvent::PollMetric{venue,market,received_at_ms,..}=>("rest_poll_metric",Some(venue.clone()),Some(market.clone()),*received_at_ms,None,None),
          };
          if let Some(v)=venue.as_deref(){
           let s=status.entry(v.to_string()).or_default();
           s.last_event_ms=Some(received);
           match &event{
            MarketEvent::Snapshot{..}=>{s.snapshots+=1;s.last_book_ms=Some(received);},
            MarketEvent::Delta{..}=>{s.deltas+=1;s.last_book_ms=Some(received);},
            MarketEvent::Fault{category,detail,..}=>{
             s.faults+=1;
             s.last_fault=Some(format!("{category}: {detail}"));
             store.mark_venue(v, BookHealth::Recovering);
            },
            MarketEvent::MarketFault{market,category,detail,..}=>{
             s.faults+=1;
             s.last_fault=Some(format!("{} {} {category}: {detail}",market.venue,market.native_symbol));
             store.mark_market(&market, BookHealth::Recovering);
            },
            MarketEvent::Heartbeat{..}=>s.last_heartbeat_ms=Some(received),
            MarketEvent::PollMetric{interval_ms,actual_request_gap_ms,request_latency_ms,success,status_code,error_category,market,..}=>{
             s.rest_poll_requests=s.rest_poll_requests.saturating_add(1);
             s.last_request_latency_ms=Some(*request_latency_ms);
             s.request_latency_sum_ms=s.request_latency_sum_ms.saturating_add(*request_latency_ms as u128);
             s.last_poll_interval_ms=Some(*interval_ms);
             s.last_actual_request_gap_ms=*actual_request_gap_ms;
             s.last_poll_market=Some(market.clone());
             let interval_stats=s.polling_by_interval.entry(*interval_ms).or_default();
             interval_stats.requests=interval_stats.requests.saturating_add(1);
             interval_stats.last_latency_ms=Some(*request_latency_ms);
             interval_stats.latency_total_ms=interval_stats.latency_total_ms.saturating_add(*request_latency_ms as u128);
             interval_stats.min_latency_ms=Some(interval_stats.min_latency_ms.map_or(*request_latency_ms,|v|v.min(*request_latency_ms)));
             interval_stats.max_latency_ms=Some(interval_stats.max_latency_ms.map_or(*request_latency_ms,|v|v.max(*request_latency_ms)));
             if *success {
              s.rest_poll_successes=s.rest_poll_successes.saturating_add(1);
              interval_stats.successes=interval_stats.successes.saturating_add(1);
              s.last_poll_error=None;
             } else {
              s.rest_poll_failures=s.rest_poll_failures.saturating_add(1);
              interval_stats.failures=interval_stats.failures.saturating_add(1);
              s.last_poll_error=error_category.clone();
              if *status_code==Some(429) || error_category.as_deref()==Some("rate_limited") {
               s.rest_rate_limited=s.rest_rate_limited.saturating_add(1);
               interval_stats.rate_limited=interval_stats.rate_limited.saturating_add(1);
              }
              if *status_code==Some(418) || error_category.as_deref()==Some("ban_or_ip_restriction") {
               s.rest_ban_responses=s.rest_ban_responses.saturating_add(1);
               interval_stats.ban_responses=interval_stats.ban_responses.saturating_add(1);
              }
             }
            },
           }
           if let Some(exchange_time)=exchange_ts{
            let latency=received.saturating_sub(exchange_time);
            s.last_exchange_latency_ms=Some(latency);
            s.latency_samples=s.latency_samples.saturating_add(1);
            s.latency_sum_ms+=latency as f64;
            s.min_exchange_latency_ms=Some(s.min_exchange_latency_ms.map_or(latency,|v|v.min(latency)));
            s.max_exchange_latency_ms=Some(s.max_exchange_latency_ms.map_or(latency,|v|v.max(latency)));
            if latency<0{s.negative_latency_samples=s.negative_latency_samples.saturating_add(1);}
           }
          }
          let payload=serde_json::to_value(&event)?;
          event_counter=event_counter.saturating_add(1);
          pending_events.push(JournalEvent{schema:1,event_id:format!("{}:{}:{}:{}:{}",event_type,venue.as_deref().unwrap_or(""),market.as_deref().unwrap_or(""),received,event_counter),
           event_type:event_type.into(),venue:venue.clone(),market:market.clone(),exchange_ts_ms:exchange_ts,received_ts_ms:received,
           ingest_monotonic_ns:ingest_started.elapsed().as_nanos().min(u64::MAX as u128) as u64,sequence,payload});
          let result=match event{
           MarketEvent::Snapshot{book,exchange_ts_ms,complete,checksum_valid,..}=>{
            let key=book.market.clone();
            let top_bid=book.bids.first().map(|level|level.price);
            let top_ask=book.asks.first().map(|level|level.price);
            let bid_levels=book.bids.len();
            let ask_levels=book.asks.len();
            match store.snapshot(book,exchange_ts_ms,complete,checksum_valid){
             Ok(())=>store.get(&key).cloned(),
             Err(e)=>{
              eprintln!(
               "Rejected snapshot {} {}: {} | top_bid={:?} top_ask={:?} bid_levels={} ask_levels={} exchange_ts_ms={:?}",
               key.venue,key.native_symbol,e,top_bid,top_ask,bid_levels,ask_levels,exchange_ts_ms
              );
              None
             }
            }
           },
           MarketEvent::Delta{market,exchange_ts_ms,received_at_ms,sequence,previous_sequence,bids,asks,checksum_valid,..}=>{
            match store.delta(&market,received_at_ms,exchange_ts_ms,sequence,previous_sequence,&bids,&asks,checksum_valid){
             Ok(())=>store.get(&market).cloned(),Err(e)=>{eprintln!("Invalidated book {} {}: {}",market.venue,market.native_symbol,e);None}
            }
           },
           MarketEvent::MarketFault{market,..}=>{store.mark_market(&market,BookHealth::Recovering);None},
           MarketEvent::Heartbeat{..}|MarketEvent::Fault{..}|MarketEvent::PollMetric{..}=>None,
          };
          if let Some(book)=result{
           serde_json::to_writer(&mut pending_books,&book)?;
           pending_books.push(b'\n');
          }
          // Bound the batch and keep Explorer's live feed latency low. Event
          // order and every accepted event/book are preserved; nothing is dropped.
          if pending_events.len() >= 256 || pending_books.len() >= 1024 * 1024 {
           flush_pending(&mut journal, &mut books, &mut pending_events, &mut pending_books)?;
          }
         }
         _=ticker.tick()=>{
          flush_pending(&mut journal, &mut books, &mut pending_events, &mut pending_books)?;
          
           let cutoff = chrono::Utc::now().timestamp_millis().saturating_sub(60_000);
           // Keep the rolling time window but enforce hard disk ceilings.
           // Under sustained bursts, oldest complete records are dropped first.
           let books_limit = retention_limit("ARB_LIVE_BOOKS_MAX_BYTES", 128 * 1024 * 1024);
           let events_limit = retention_limit("ARB_LIVE_EVENTS_MAX_BYTES", 256 * 1024 * 1024);
           let health_limit = retention_limit("ARB_FEED_HEALTH_MAX_BYTES", 16 * 1024 * 1024);
           let removed_books = retain_jsonl_window(&mut books, &books_path, "received_at_ms", cutoff, books_limit)?;
           let removed_health = retain_jsonl_window(&mut health, &health_path, "captured_at_ms", cutoff, health_limit)?;
           let removed_events = journal.retain_since_with_limit(cutoff, events_limit)?;
           if removed_books > 0 || removed_events > 0 || removed_health > 0 {
               eprintln!("ROLLING_RETENTION removed_books_bytes={removed_books} removed_event_bytes={removed_events} removed_health_bytes={removed_health} limits_bytes={books_limit}/{events_limit}/{health_limit}");
           }
           // Publish only after all rolling files for this cycle have been rewritten.
           advance_book_stream_generation(&output_root)?;

           let retired_books = store.prune_stale(chrono::Utc::now().timestamp_millis(), 300_000);
           if retired_books > 0 {
               eprintln!("BOOK_STORE_PRUNED stale_books={retired_books}");
           }

           // Catalogue-derived starting budget, compared with measured 60-second
           // volume. A 50% burst allowance protects the collector from short spikes.
           let market_count = markets.len().max(1) as u64;
           let coin_count = markets.unique_asset_count().max(1) as u64;
           let catalogue_budget = market_count.saturating_mul(4 * 1024)
               .saturating_add(coin_count.saturating_mul(16 * 1024))
               .saturating_mul(90)
               .clamp(64 * 1024 * 1024, 8 * 1024 * 1024 * 1024);
           let observed_window_bytes = books.metadata()?.len()
               .saturating_add(health.metadata()?.len())
               .saturating_add(journal.file_size()?);
           let dynamic_window_limit = catalogue_budget.max(
               observed_window_bytes.saturating_mul(3).saturating_div(2)
           );
           if observed_window_bytes > catalogue_budget {
               eprintln!("Adaptive 60-second feed budget increased to {dynamic_window_limit} bytes from the catalogue estimate {catalogue_budget} bytes (markets={market_count}, coins={coin_count}; observed window={observed_window_bytes} bytes).");
           }
let now=chrono::Utc::now().timestamp_millis();
          for (venue,s) in &mut status{
           let book_count=store.count_venue(venue);
           let stale_books=store.count_stale_venue(venue,now,2_000);
           let messages=s.snapshots.saturating_add(s.deltas);
           let messages_per_second=s.last_report_ms.map(|last|{
            let elapsed=now.saturating_sub(last).max(1) as f64/1000.0;
            messages.saturating_sub(s.last_report_messages) as f64/elapsed
           });
           s.last_report_ms=Some(now);s.last_report_messages=messages;
           let rest_requests_per_second=s.last_report_poll_ms.map(|last|{
            let elapsed=now.saturating_sub(last).max(1) as f64/1000.0;
            s.rest_poll_requests.saturating_sub(s.last_report_poll_requests) as f64/elapsed
           });
           s.last_report_poll_ms=Some(now);s.last_report_poll_requests=s.rest_poll_requests;
           let row=serde_json::json!({
            "captured_at_ms":now,"venue":venue,"snapshots":s.snapshots,"deltas":s.deltas,
            "faults":s.faults,"last_event_ms":s.last_event_ms,
            "last_book_ms":s.last_book_ms,"seconds_since_last_book":s.last_book_ms.map(|t|now.saturating_sub(t)/1000),
            "last_heartbeat_ms":s.last_heartbeat_ms,"seconds_since_heartbeat":s.last_heartbeat_ms.map(|t|now.saturating_sub(t)/1000),
            "last_exchange_latency_ms":s.last_exchange_latency_ms,
            "mean_exchange_latency_ms":if s.latency_samples>0{Some(s.latency_sum_ms/s.latency_samples as f64)}else{None},
            "min_exchange_latency_ms":s.min_exchange_latency_ms,"max_exchange_latency_ms":s.max_exchange_latency_ms,
            "negative_latency_samples":s.negative_latency_samples,"latency_samples":s.latency_samples,
            "messages_per_second":messages_per_second,
            "event_queue_remaining_capacity":rx.capacity(),"event_queue_capacity":channel_capacity,
            "last_fault":s.last_fault,"validated_books":book_count,"stale_books_over_2s":stale_books,
            "rest_poll_requests":s.rest_poll_requests,"rest_poll_successes":s.rest_poll_successes,
            "rest_poll_failures":s.rest_poll_failures,"rest_rate_limited":s.rest_rate_limited,
            "rest_ban_responses":s.rest_ban_responses,"last_request_latency_ms":s.last_request_latency_ms,
            "mean_request_latency_ms":if s.rest_poll_requests>0{Some(s.request_latency_sum_ms as f64/s.rest_poll_requests as f64)}else{None},
            "last_poll_interval_ms":s.last_poll_interval_ms,"actual_request_gap_ms":s.last_actual_request_gap_ms,
            "last_poll_market":s.last_poll_market,
            "last_poll_error":s.last_poll_error,"rest_requests_per_second":rest_requests_per_second,
            "polling_by_interval":s.polling_by_interval
           });
           serde_json::to_writer(&mut health,&row)?;
           health.write_all(b"\n")?;
          }
          health.flush()?;
          let summary: BTreeMap<String, BTreeMap<u64, PollIntervalStats>> = status.iter()
           .filter(|(_,feed)|!feed.polling_by_interval.is_empty())
           .map(|(venue,feed)|(venue.clone(),feed.polling_by_interval.clone())).collect();
          let summary_tmp=polling_summary_path.with_extension("json.tmp");
          if let Ok(bytes)=serde_json::to_vec_pretty(&summary) {
           if std::fs::write(&summary_tmp,bytes).is_ok() {
            if let Err(error)=std::fs::rename(&summary_tmp,&polling_summary_path) {
             eprintln!("Could not persist polling interval summary: {error}");
             let _=std::fs::remove_file(&summary_tmp);
            }
           }
          }
         }
        }
    }
    println!(
        "Stopping collector ({shutdown_reason}); cancelling {} feed tasks...",
        tasks.len()
    );
    for task in &tasks {
        task.abort();
    }
    for task in tasks.drain(..) {
        let _ = task.await;
    }
    flush_pending(&mut journal, &mut books, &mut pending_events, &mut pending_books)?;
    books.flush()?;
    health.flush()?;
    println!(
        "Collector stopped. Events: {event_counter}. Output: {}",
        output_root.display()
    );
    Ok(())
}

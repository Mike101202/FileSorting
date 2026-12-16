use anyhow::Result;
use arb14_exchange_sweep::engine::{
    assets::AssetRegistry,
    ccxt_feed::launch_ccxt_feeds,
    ccxt_pro_single_feed::launch_ccxt_pro_single_symbol_feeds,
    feed::{BookStore, MarketEvent},
    journal::{EventJournal, JournalEvent},
    market_registry::MarketRegistry,
    native_feed::launch_native_feeds,
    BookHealth,
};
use serde::Serialize;
use std::{collections::BTreeMap, fs::OpenOptions, io::Write, path::PathBuf};
use tokio::sync::mpsc;

#[derive(Default, Serialize)]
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
}

#[tokio::main]
async fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().collect();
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
    let channel_capacity = std::env::var("ARB_EVENT_CHANNEL_CAPACITY")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .filter(|v| (1_000..=500_000).contains(v))
        .unwrap_or(50_000);
    let (tx, mut rx) = mpsc::channel::<MarketEvent>(channel_capacity);
    let mut tasks = launch_ccxt_feeds(&markets, &assets, tx.clone());
    tasks.extend(launch_native_feeds(&markets, &assets, tx.clone()));
    tasks.extend(launch_ccxt_pro_single_symbol_feeds(&markets, &assets, tx));
    let mut store = BookStore::default();
    let mut journal = EventJournal::open(output_root.join("live_events.jsonl"))?;
    let mut books = OpenOptions::new()
        .create(true)
        .append(true)
        .open(output_root.join("live_books.jsonl"))?;
    let mut health = OpenOptions::new()
        .create(true)
        .append(true)
        .open(health_dir.join("status.jsonl"))?;
    let mut status: BTreeMap<String, FeedStatus> = BTreeMap::new();
    let mut event_counter: u64 = 0;
    let ingest_started = std::time::Instant::now();
    let mut ticker = tokio::time::interval(std::time::Duration::from_secs(10));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    println!("Live market collector started: {} feed tasks, {} catalogue records, {} asset mappings, event channel capacity {}, output {}",
  tasks.len(),markets.len(),assets.len(),channel_capacity,output_root.display());
    println!("Feed health: CCXT multiplexed WebSocket feeds cover Binance, Bybit, Bitget, Crypto.com, KuCoin and OKX. Native WebSocket feeds cover Coinbase Exchange, Kraken v2, Gate.io, Bitstamp, CoinJar, BTC Markets and MEXC. CCXT Pro single-symbol WebSocket feeds cover BingX, Bitfinex, Bitrue, Bitvavo, LBank, Phemex, Poloniex, Toobit, Upbit, WhiteBIT and WOO. Single-symbol feeds are bounded by ARB_WS_MAX_MARKETS_<VENUE> (default 5 per venue).");
    loop {
        tokio::select! {
         event=rx.recv()=>{
          let Some(event)=event else{break;};
          let (event_type,venue,market,received,sequence,exchange_ts)=match &event{
           MarketEvent::Snapshot{book,exchange_ts_ms,..}=>("book_snapshot",Some(book.market.venue.clone()),Some(book.market.native_symbol.clone()),book.received_at_ms,book.sequence,*exchange_ts_ms),
           MarketEvent::Delta{market,received_at_ms,sequence,exchange_ts_ms,..}=>("book_delta",Some(market.venue.clone()),Some(market.native_symbol.clone()),*received_at_ms,*sequence,*exchange_ts_ms),
           MarketEvent::Heartbeat{venue,received_at_ms}=>("heartbeat",Some(venue.clone()),None,*received_at_ms,None,None),
           MarketEvent::Fault{venue,received_at_ms,..}=>("feed_fault",Some(venue.clone()),None,*received_at_ms,None,None),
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
            MarketEvent::Heartbeat{..}=>s.last_heartbeat_ms=Some(received),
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
          journal.append(&JournalEvent{schema:1,event_id:format!("{}:{}:{}:{}:{}",event_type,venue.as_deref().unwrap_or(""),market.as_deref().unwrap_or(""),received,event_counter),
           event_type:event_type.into(),venue:venue.clone(),market:market.clone(),exchange_ts_ms:exchange_ts,received_ts_ms:received,
           ingest_monotonic_ns:ingest_started.elapsed().as_nanos().min(u64::MAX as u128) as u64,sequence,payload})?;
          let result=match event{
           MarketEvent::Snapshot{book,exchange_ts_ms,complete,checksum_valid,..}=>{
            let key=book.market.clone();
            match store.snapshot(book,exchange_ts_ms,complete,checksum_valid){
             Ok(())=>store.get(&key).cloned(),Err(e)=>{eprintln!("Rejected snapshot {} {}: {}",key.venue,key.native_symbol,e);None}
            }
           },
           MarketEvent::Delta{market,exchange_ts_ms,received_at_ms,sequence,previous_sequence,bids,asks,checksum_valid,..}=>{
            match store.delta(&market,received_at_ms,exchange_ts_ms,sequence,previous_sequence,&bids,&asks,checksum_valid){
             Ok(())=>store.get(&market).cloned(),Err(e)=>{eprintln!("Invalidated book {} {}: {}",market.venue,market.native_symbol,e);None}
            }
           },
           MarketEvent::Heartbeat{..}|MarketEvent::Fault{..}=>None,
          };
          if let Some(book)=result{
           serde_json::to_writer(&mut books,&book)?;
           books.write_all(b"\n")?;
           books.flush()?;
          }
         }
         _=ticker.tick()=>{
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
            "last_fault":s.last_fault,"validated_books":book_count,"stale_books_over_2s":stale_books
           });
           serde_json::to_writer(&mut health,&row)?;
           health.write_all(b"\n")?;
          }
          health.flush()?;
         }
        }
    }
    drop(tasks);
    Ok(())
}
